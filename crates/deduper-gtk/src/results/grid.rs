//! Thumbnail grid: the same rows as the list (files only), drawn as cards with a picture, so photo
//! and video groups can be reviewed by eye. Thumbnails are decoded off the main thread (any format
//! the scanner reads: JPEG, PNG, WebP, HEIC/AVIF, RAW previews; a frame for videos), at reduced
//! scale where the format allows, and the most recently shown ones are kept in memory.
use super::{row_of, set_marked, show_preview, video_still, Row, Ui};
use crate::state::App;
use adw::prelude::*;
use deduper_core::{fmt_size, Category};
use gtk::{gdk, glib};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const THUMB: u32 = 176;
/// Thumbnails kept in memory (about 120 KB each): several screens of cards, so scrolling back
/// does not decode again, without growing with the size of the results.
const KEEP: usize = 400;

struct Job {
    idx: usize,
    path: PathBuf,
    cat: Category,
    duration: f32,
}

/// What a worker sends back: `None` when the card was scrolled away before its turn came.
type Done = (usize, Option<Option<(u32, u32, Vec<u8>)>>);

pub struct Thumbs {
    cache: RefCell<HashMap<usize, Option<gdk::Texture>>>,
    /// Cache keys, least recently used first.
    order: RefCell<VecDeque<usize>>,
    /// Queued or being decoded, with what is needed to queue it again.
    pending: RefCell<HashMap<usize, (PathBuf, Category, f32)>>,
    waiting: RefCell<HashMap<usize, Vec<glib::WeakRef<gtk::Picture>>>>,
    /// Files a card is showing now; workers skip jobs for anything else.
    shown: Arc<Mutex<HashSet<usize>>>,
    tx: async_channel::Sender<Job>,
}

impl Thumbs {
    pub fn new() -> Rc<Thumbs> {
        let (tx, rx) = async_channel::unbounded::<Job>();
        let (dtx, drx) = async_channel::unbounded::<Done>();
        let shown: Arc<Mutex<HashSet<usize>>> = Default::default();
        for _ in 0..3 {
            let rx = rx.clone();
            let dtx = dtx.clone();
            let shown = shown.clone();
            std::thread::spawn(move || {
                while let Ok(j) = rx.recv_blocking() {
                    let wanted = shown.lock().map(|s| s.contains(&j.idx)).unwrap_or(true);
                    let _ = dtx.send_blocking((j.idx, wanted.then(|| render(&j))));
                }
            });
        }
        let t = Rc::new(Thumbs { cache: Default::default(), order: Default::default(), pending: Default::default(), waiting: Default::default(), shown, tx });
        let weak = Rc::downgrade(&t);
        glib::spawn_future_local(async move {
            while let Ok((idx, px)) = drx.recv().await {
                let Some(t) = weak.upgrade() else { break };
                let Some(job) = t.pending.borrow_mut().remove(&idx) else { continue };
                let Some(px) = px else {
                    // Skipped, but a card may have come back to it since: queue it again.
                    if t.live_waiters(idx) {
                        t.queue(idx, job);
                    } else {
                        t.waiting.borrow_mut().remove(&idx);
                    }
                    continue;
                };
                let tex = px.map(|(w, h, rgba)| {
                    gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(rgba), w as usize * 4)
                        .upcast::<gdk::Texture>()
                });
                for p in t.waiting.borrow_mut().remove(&idx).unwrap_or_default() {
                    if let Some(p) = p.upgrade() {
                        if p.widget_name() == idx.to_string() {
                            set_thumb(&p, tex.as_ref());
                        }
                    }
                }
                t.remember(idx, tex);
            }
        });
        t
    }

    pub fn clear(&self) {
        self.cache.borrow_mut().clear();
        self.order.borrow_mut().clear();
        self.waiting.borrow_mut().clear();
        if let Ok(mut s) = self.shown.lock() {
            s.clear();
        }
    }

    fn remember(&self, idx: usize, tex: Option<gdk::Texture>) {
        let mut cache = self.cache.borrow_mut();
        let mut order = self.order.borrow_mut();
        if cache.insert(idx, tex).is_some() {
            order.retain(|&i| i != idx);
        }
        order.push_back(idx);
        while order.len() > KEEP {
            if let Some(old) = order.pop_front() {
                cache.remove(&old);
            }
        }
    }

    fn live_waiters(&self, idx: usize) -> bool {
        let name = idx.to_string();
        self.waiting.borrow().get(&idx).is_some_and(|v| v.iter().any(|p| p.upgrade().is_some_and(|p| p.widget_name() == name)))
    }

    fn queue(&self, idx: usize, job: (PathBuf, Category, f32)) {
        let (path, cat, duration) = job.clone();
        self.pending.borrow_mut().insert(idx, job);
        let _ = self.tx.try_send(Job { idx, path, cat, duration });
    }

    /// The card showing `pic` moves to another file (or to none): stop wanting the old one's
    /// thumbnail unless another card still shows it.
    fn release(&self, pic: &gtk::Picture) {
        let Ok(old) = pic.widget_name().parse::<usize>() else { return };
        pic.set_widget_name("");
        if !self.live_waiters(old) {
            self.waiting.borrow_mut().remove(&old);
            if let Ok(mut s) = self.shown.lock() {
                s.remove(&old);
            }
        }
    }

    fn request(&self, pic: &gtk::Picture, idx: usize, path: PathBuf, cat: Category, duration: f32) {
        if pic.widget_name() != idx.to_string() {
            self.release(pic);
        }
        pic.set_widget_name(&idx.to_string());
        let hit = self.cache.borrow().get(&idx).cloned();
        if let Some(t) = hit {
            set_thumb(pic, t.as_ref());
            let mut order = self.order.borrow_mut();
            order.retain(|&i| i != idx);
            order.push_back(idx);
            return;
        }
        pic.set_paintable(None::<&gdk::Paintable>);
        self.waiting.borrow_mut().entry(idx).or_default().push(pic.downgrade());
        if let Ok(mut s) = self.shown.lock() {
            s.insert(idx);
        }
        if !self.pending.borrow().contains_key(&idx) {
            self.queue(idx, (path, cat, duration));
        }
    }
}

fn set_thumb(p: &gtk::Picture, t: Option<&gdk::Texture>) {
    match t {
        Some(t) => p.set_paintable(Some(t)),
        None => p.set_paintable(None::<&gdk::Paintable>),
    }
}

fn render(j: &Job) -> Option<(u32, u32, Vec<u8>)> {
    use deduper_core::similar::photo::decode_small;
    let path = match j.cat {
        Category::Photo => j.path.clone(),
        Category::Video => video_still(&j.path, j.duration)?,
        _ => return None,
    };
    // Twice the card size, so the final resize has detail to work with.
    let (t, _) = decode_small(&path, THUMB * 2, |img, _| img.thumbnail(THUMB, THUMB).to_rgba8()).ok()?;
    Some((t.width(), t.height(), t.into_raw()))
}

pub fn build(app: &Rc<App>, ui: &Rc<Ui>, model: &gtk::SingleSelection) -> gtk::GridView {
    let thumbs = ui.thumbs.clone();
    let factory = gtk::SignalListItemFactory::new();
    {
        let app = app.clone();
        let ui = ui.clone();
        factory.connect_setup(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
            card.add_css_class("grid-card");
            let overlay = gtk::Overlay::new();
            let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            frame.add_css_class("preview-frame");
            frame.set_size_request(THUMB as i32, THUMB as i32 * 3 / 4);
            let pic = gtk::Picture::new();
            pic.set_content_fit(gtk::ContentFit::Contain);
            pic.set_size_request(THUMB as i32, THUMB as i32 * 3 / 4);
            pic.set_can_shrink(true);
            let icon = gtk::Image::new();
            icon.set_pixel_size(48);
            icon.add_css_class("dim-label");
            icon.set_vexpand(true);
            frame.append(&icon);
            frame.append(&pic);
            overlay.set_child(Some(&frame));
            let check = gtk::CheckButton::new();
            check.set_halign(gtk::Align::Start);
            check.set_valign(gtk::Align::Start);
            check.set_margin_start(6);
            check.set_margin_top(6);
            overlay.add_overlay(&check);
            let badge = gtk::Label::new(None);
            badge.set_halign(gtk::Align::End);
            badge.add_css_class("grid-badge");
            badge.set_valign(gtk::Align::Start);
            badge.set_margin_end(8);
            badge.set_margin_top(6);
            overlay.add_overlay(&badge);
            let name = gtk::Label::new(None);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_max_width_chars(20);
            let meta = gtk::Label::new(None);
            meta.add_css_class("caption");
            meta.add_css_class("dim-label");
            card.append(&overlay);
            card.append(&name);
            card.append(&meta);
            item.set_child(Some(&card));
            super::add_group_menu_gestures(&app, &ui, &card, item);
            let item_weak = item.downgrade();
            let app = app.clone();
            let ui = ui.clone();
            check.connect_toggled(move |c| {
                if ui.updating.get() {
                    return;
                }
                let Some(item) = item_weak.upgrade() else { return };
                let Some(Row::File(g, f)) = item.item().and_then(|o| row_of(&o)) else { return };
                if !set_marked(&app, &ui, g, f, c.is_active()) {
                    ui.updating.set(true);
                    c.set_active(false);
                    ui.updating.set(false);
                }
            });
        });
    }
    {
        let app = app.clone();
        let ui = ui.clone();
        factory.connect_bind(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(Row::File(g, f)) = item.item().and_then(|o| row_of(&o)) else { return };
            let card = item.child().and_downcast::<gtk::Box>().unwrap();
            let overlay = card.first_child().and_downcast::<gtk::Overlay>().unwrap();
            let name = overlay.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let meta = name.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let frame = overlay.child().and_downcast::<gtk::Box>().unwrap();
            let icon = frame.first_child().and_downcast::<gtk::Image>().unwrap();
            let pic = icon.next_sibling().and_downcast::<gtk::Picture>().unwrap();
            let check = frame.next_sibling().and_downcast::<gtk::CheckButton>().unwrap();
            let badge = check.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let s = app.state.borrow();
            let Some(r) = &s.result else { return };
            let file = &r.files[f];
            ui.updating.set(true);
            check.set_active(s.sel.marked[f]);
            check.set_sensitive(!file.reference && !super::is_excluded(&s, r, g));
            check.update_property(&[gtk::accessible::Property::Label(&format!("Select {}", file.path.display()))]);
            ui.updating.set(false);
            for c in ["keeper-badge", "protected-badge"] {
                badge.remove_css_class(c);
            }
            if file.reference {
                badge.set_text("PROTECTED");
                badge.add_css_class("protected-badge");
            } else if s.sel.keeper.get(g) == Some(&f) {
                badge.set_text("KEEP");
                badge.add_css_class("keeper-badge");
            } else {
                badge.set_text("");
            }
            name.set_text(&file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            card.set_tooltip_text(Some(&file.path.to_string_lossy()));
            let num = ui.rows.borrow().iter().find_map(|r| if let Row::Header(gi, n) = r { (*gi == g).then_some(*n) } else { None }).unwrap_or(0);
            meta.set_text(&format!("Group {} · {}", num, fmt_size(file.size)));
            icon.set_icon_name(Some(super::category_icon(file.category)));
            let visual = matches!(file.category, Category::Photo | Category::Video) && !deduper_core::cloud::is_cloud_path(&file.path);
            icon.set_visible(!visual);
            pic.set_visible(visual);
            if visual {
                thumbs.request(&pic, f, file.path.clone(), file.category, file.media.duration_s.unwrap_or(0.0));
            } else {
                thumbs.release(&pic);
            }
            // Shade the card itself: restyling the grid's own child widget during a bind trips GTK.
            let odd = *ui.shade.borrow().get(&g).unwrap_or(&false);
            card.remove_css_class(if odd { "group-b" } else { "group-a" });
            card.add_css_class(if odd { "group-a" } else { "group-b" });
        });
    }
    // The model is attached only while the grid is showing (see results.rs).
    let gv = gtk::GridView::new(None::<gtk::SingleSelection>, Some(factory));
    gv.set_max_columns(12);
    gv.set_min_columns(2);
    gv.set_single_click_activate(false);
    gv.update_property(&[gtk::accessible::Property::Label("Duplicate files as thumbnails")]);
    {
        let app = app.clone();
        let ui = ui.clone();
        model.connect_selected_item_notify(move |sel| {
            if let Some(Row::File(g, f)) = sel.selected_item().and_then(|o| row_of(&o)) {
                show_preview(&app, &ui, g, f);
            }
        });
    }
    gv
}
