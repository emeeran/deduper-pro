//! Step 3: review groups, auto-select, preview, and fix. Plus the History page.
use crate::state::App;
use crate::util::{fmt_time_ns, fmt_time_s, home_relative, open, reveal};
use adw::prelude::*;
use deduper_core::exec::{self, Journal};
use deduper_core::plan::{build_plan, Action, Plan};
use deduper_core::rules::{auto_select, set_keeper, Rule, Selection};
use deduper_core::{fmt_size, Category, FileEntry, FolderGroup, Group, MatchKind, ScanResult};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

mod grid;

#[derive(Clone, Copy, Debug)]
enum Row {
    /// (group index, display number)
    Header(usize, usize),
    /// (group index, file index, position in visible group for shading)
    File(usize, usize),
}

/// Cells on screen and how to draw each. The list keeps its row objects across updates and
/// changes what they hold (new objects would make GTK build every row widget again), but GTK
/// draws a cell again only when its object changes, so updates redraw the bound cells here.
#[derive(Default)]
struct Bound(RefCell<std::collections::HashMap<usize, (glib::WeakRef<gtk::ListItem>, Rc<dyn Fn(&gtk::ListItem)>)>>);

impl Bound {
    /// Draw `factory`'s cells with `draw`, keeping track of the ones on screen.
    fn attach(self: &Rc<Self>, factory: &gtk::SignalListItemFactory, draw: impl Fn(&gtk::ListItem) + 'static) {
        let draw: Rc<dyn Fn(&gtk::ListItem)> = Rc::new(draw);
        let me = self.clone();
        factory.connect_bind(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            me.0.borrow_mut().insert(obj.as_ptr() as usize, (item.downgrade(), draw.clone()));
            draw(item);
        });
        let me = self.clone();
        factory.connect_unbind(move |_, obj| {
            me.0.borrow_mut().remove(&(obj.as_ptr() as usize));
        });
    }

    /// Draw again the cells on screen whose row passes `which`.
    fn redraw(&self, which: impl Fn(Row) -> bool) {
        let cells: Vec<(gtk::ListItem, Rc<dyn Fn(&gtk::ListItem)>)> = self.0.borrow().values().filter_map(|(w, d)| Some((w.upgrade()?, d.clone()))).collect();
        for (item, draw) in cells {
            if item.item().and_then(|o| row_of(&o)).is_some_and(&which) {
                draw(&item);
            }
        }
    }
}

struct Ui {
    store: gio::ListStore,
    /// The objects in `store`, in order. Each holds the row shown at its place.
    items: RefCell<Vec<glib::BoxedAnyObject>>,
    rows: RefCell<Vec<Row>>,
    bound: Rc<Bound>,
    /// Keeps only file rows, for the grid.
    files_filter: gtk::CustomFilter,
    /// group index -> (first row, row count)
    ranges: RefCell<std::collections::HashMap<usize, (u32, u32)>>,
    /// Display number of each group, 0 when it is not listed (odd numbers are shaded).
    numbers: RefCell<Vec<u32>>,
    /// Lowercased paths of the result the search last ran over, so typing does not lowercase
    /// every path again on each key. The Weak keeps that result's address from being reused.
    lower_paths: RefCell<(std::sync::Weak<ScanResult>, Vec<Box<str>>)>,
    /// The results the headline was last written for: it depends on them alone, not on the
    /// selection, and takes passes over every group, so a click does not redo it.
    headline_for: RefCell<std::sync::Weak<ScanResult>>,
    updating: Cell<bool>,
    summary: gtk::Label,
    hero: gtk::Label,
    hero_sub: gtk::Label,
    fix_btn: gtk::Button,
    /// Shown while a plan is carried out: stops it after the file in hand.
    stop_btn: gtk::Button,
    /// Cancel flag of the run in progress.
    run_cancel: RefCell<Option<Arc<AtomicBool>>>,
    /// Spins while a plan is prepared or carried out.
    busy: gtk::Spinner,
    body_stack: gtk::Stack,
    preview: Preview,
    selection: gtk::SingleSelection,
    similar_check: gtk::Switch,
    folder_banner: adw::Banner,
    thumbs: Rc<grid::Thumbs>,
    /// "list" or "grid".
    view_stack: gtk::Stack,
    cv: gtk::ColumnView,
    /// Undo snapshot of the last action: the batch id, the results it applies to, and their
    /// groups, duplicate folders and selection before the action. The files list never changes,
    /// so undoing does not need a second copy of the whole scan.
    snapshot: RefCell<Option<Snapshot>>,
}

struct Preview {
    root: gtk::Box,
    media: gtk::Box,
    name: gtk::Label,
    facts: gtk::ListBox,
    keep_btn: gtk::Button,
    compare_btn: gtk::Button,
    open_btn: gtk::Button,
    reveal_btn: gtk::Button,
    current: Cell<Option<(usize, usize)>>,
    /// Bumped whenever the preview changes; a decoded photo is shown only if it still matches.
    photo_gen: Rc<Cell<u64>>,
    /// Photos to decode for the preview, off the window's thread.
    photo_tx: async_channel::Sender<(u64, PathBuf)>,
}

/// Largest side of the preview photo.
const PREVIEW_PX: u32 = 640;

/// One worker decodes preview photos, always the newest request: while the selection moves
/// quickly through a list (or the file sits on a slow network drive), photos already scrolled
/// past are skipped instead of decoded side by side.
fn start_photo_decoder(media: gtk::Box, gen: Rc<Cell<u64>>) -> async_channel::Sender<(u64, PathBuf)> {
    let (tx, rx) = async_channel::unbounded::<(u64, PathBuf)>();
    let (dtx, drx) = async_channel::unbounded::<(u64, Option<(u32, u32, Vec<u8>)>)>();
    std::thread::spawn(move || {
        while let Ok(mut job) = rx.recv_blocking() {
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            let px = deduper_core::similar::photo::decode_small(&job.1, PREVIEW_PX, |img, _| img.thumbnail(PREVIEW_PX, PREVIEW_PX).to_rgba8())
                .ok()
                .map(|(t, _)| (t.width(), t.height(), t.into_raw()));
            if dtx.send_blocking((job.0, px)).is_err() {
                break;
            }
        }
    });
    glib::spawn_future_local(async move {
        while let Ok((g, px)) = drx.recv().await {
            if g != gen.get() {
                continue;
            }
            match px {
                Some((w, h, rgba)) => {
                    let tex =
                        gtk::gdk::MemoryTexture::new(w as i32, h as i32, gtk::gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(rgba), w as usize * 4);
                    let pic = gtk::Picture::for_paintable(&tex);
                    pic.set_content_fit(gtk::ContentFit::Contain);
                    pic.set_vexpand(true);
                    pic.set_size_request(-1, 220);
                    pic.set_hexpand(true);
                    pic.set_can_shrink(true);
                    while let Some(c) = media.first_child() {
                        media.remove(&c);
                    }
                    media.append(&pic);
                }
                None => clear_media(&media, "image-missing-symbolic"),
            }
        }
    });
    tx
}

fn row_of(item: &glib::Object) -> Option<Row> {
    item.downcast_ref::<glib::BoxedAnyObject>().and_then(|b| b.borrow::<Cell<Option<Row>>>().get())
}

/// A list item holding `row`; what it holds changes as the list is updated, and it holds none
/// once it leaves the list (GTK may still draw it until it lets go of its widget).
fn row_obj(row: Row) -> glib::BoxedAnyObject {
    glib::BoxedAnyObject::new(Cell::new(Some(row)))
}

fn category_icon(c: Category) -> &'static str {
    match c {
        Category::Photo => "image-x-generic-symbolic",
        Category::Video => "video-x-generic-symbolic",
        Category::Music => "audio-x-generic-symbolic",
        Category::Ebook => "accessories-dictionary-symbolic",
        Category::Document => "x-office-document-symbolic",
        Category::Other => "text-x-generic-symbolic",
    }
}

fn details(f: &FileEntry) -> String {
    let m = &f.media;
    let mut parts = Vec::new();
    if let (Some(w), Some(h)) = (m.width, m.height) {
        if w > 0 {
            parts.push(format!("{}×{}", w, h));
        }
    }
    if let Some(d) = m.duration_s {
        if d > 0.0 {
            let s = d.round() as u64;
            parts.push(format!("{}:{:02}", s / 60, s % 60));
        }
    }
    if let Some(b) = m.bitrate_kbps {
        if b > 0 {
            parts.push(format!("{} kbps", b));
        }
    }
    if m.lossless == Some(true) && f.category == Category::Music {
        parts.push("lossless".into());
    }
    parts.join(" · ")
}

/// Mark the cell (the widget's parent) with the group's shading class.
fn shade(w: &impl IsA<gtk::Widget>, odd: bool) {
    if let Some(p) = w.parent() {
        p.remove_css_class(if odd { "group-b" } else { "group-a" });
        p.add_css_class(if odd { "group-a" } else { "group-b" });
    }
}

impl Ui {
    fn rebuild(&self, app: &App) {
        let s = app.state.borrow();
        let mut rows = Vec::new();
        let mut ranges = std::collections::HashMap::new();
        let mut numbers = vec![];
        if let Some(r) = &s.result {
            numbers = vec![0; r.groups.len()];
            let q = s.search.to_lowercase();
            let mut lower = self.lower_paths.borrow_mut();
            if !q.is_empty() && !std::ptr::eq(lower.0.as_ptr(), Arc::as_ptr(r)) {
                *lower = (Arc::downgrade(r), r.files.iter().map(|f| f.path.to_string_lossy().to_lowercase().into_boxed_str()).collect());
            }
            let mut n = 0;
            for (gi, g) in r.groups.iter().enumerate() {
                if let Some(c) = s.filter {
                    if g.category != c && !(c == Category::Document && g.category == Category::Ebook && false) {
                        continue;
                    }
                }
                if !q.is_empty() && !g.members.iter().any(|&m| lower.1[m].contains(q.as_str())) {
                    continue;
                }
                n += 1;
                let start = rows.len() as u32;
                rows.push(Row::Header(gi, n));
                if !s.folded.contains(&deduper_core::saved::group_key(g)) {
                    for &m in &g.members {
                        rows.push(Row::File(gi, m));
                    }
                }
                ranges.insert(gi, (start, rows.len() as u32 - start));
                numbers[gi] = n as u32;
            }
        }
        drop(s);
        *self.ranges.borrow_mut() = ranges;
        *self.numbers.borrow_mut() = numbers;
        // The objects already listed take the first rows, so GTK keeps their row widgets; only
        // the end of the list grows or shrinks.
        let mut items = self.items.borrow_mut();
        let (old, keep) = (items.len(), items.len().min(rows.len()));
        for (obj, &row) in items.iter().zip(&rows) {
            obj.borrow::<Cell<Option<Row>>>().set(Some(row));
        }
        // Rows that leave the list may name groups that are gone: they show nothing from now on.
        for obj in &items[keep..] {
            obj.borrow::<Cell<Option<Row>>>().set(None);
        }
        let added: Vec<glib::BoxedAnyObject> = rows[keep..].iter().map(|&r| row_obj(r)).collect();
        items.truncate(keep);
        items.extend(added.iter().cloned());
        drop(items);
        *self.rows.borrow_mut() = rows;
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        self.store.splice(keep as u32, (old - keep) as u32, &added);
        self.files_filter.changed(gtk::FilterChange::Different);
        self.bound.redraw(|_| true);
        if self.store.n_items() > 0 {
            self.cv.scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
        }
        self.update_summary(app);
    }

    /// Display number of group `g` in the list, 0 when it is not listed.
    fn group_number(&self, g: usize) -> u32 {
        self.numbers.borrow().get(g).copied().unwrap_or(0)
    }

    /// Whether group `g` is drawn with the shaded background.
    fn shaded(&self, g: usize) -> bool {
        self.group_number(g) % 2 == 1
    }

    fn refresh_group(&self, gi: usize) {
        self.bound.redraw(|r| matches!(r, Row::Header(g, _) | Row::File(g, _) if g == gi));
    }

    /// Fold or unfold one group in place (the rest of the list and its scroll position stay put).
    fn set_folded(&self, app: &App, g: usize, fold: bool) {
        let key = {
            let mut s = app.state.borrow_mut();
            let Some(r) = s.result.clone() else { return };
            let Some(grp) = r.groups.get(g) else { return };
            let key = deduper_core::saved::group_key(grp);
            if fold == s.folded.contains(&key) {
                return;
            }
            if fold {
                s.folded.insert(key);
            } else {
                s.folded.remove(&key);
            }
            key
        };
        let _ = key;
        let Some(&(start, n)) = self.ranges.borrow().get(&g) else { return };
        let mut new_rows = vec![self.rows.borrow()[start as usize]];
        if !fold {
            let s = app.state.borrow();
            let Some(r) = &s.result else { return };
            new_rows.extend(r.groups[g].members.iter().map(|&m| Row::File(g, m)));
        }
        let new_n = new_rows.len() as u32;
        let objs: Vec<glib::BoxedAnyObject> = new_rows.iter().map(|&r| row_obj(r)).collect();
        for gone in self.items.borrow_mut().splice(start as usize..(start + n) as usize, objs.iter().cloned()) {
            gone.borrow::<Cell<Option<Row>>>().set(None);
        }
        self.rows.borrow_mut().splice(start as usize..(start + n) as usize, new_rows);
        {
            let mut ranges = self.ranges.borrow_mut();
            for v in ranges.values_mut() {
                if v.0 > start {
                    v.0 = v.0 + new_n - n;
                }
            }
            ranges.insert(g, (start, new_n));
        }
        self.store.splice(start, n, &objs);
        self.selection.set_selected(start);
    }

    fn is_folded(&self, app: &App, g: usize) -> bool {
        let s = app.state.borrow();
        s.result.as_ref().and_then(|r| r.groups.get(g)).is_some_and(|grp| s.folded.contains(&deduper_core::saved::group_key(grp)))
    }

    /// Fold every group (true) or unfold them all.
    fn fold_all(&self, app: &App, fold: bool) {
        {
            let mut s = app.state.borrow_mut();
            let keys: Vec<usize> = s.result.as_ref().map(|r| r.groups.iter().map(deduper_core::saved::group_key).collect()).unwrap_or_default();
            if fold {
                s.folded.extend(keys);
            } else {
                s.folded.clear();
            }
        }
        self.rebuild(app);
    }

    fn refresh_all(&self) {
        self.bound.redraw(|_| true);
    }

    fn update_summary(&self, app: &App) {
        let s = app.state.borrow();
        let Some(r) = &s.result else { return };
        let count = s.sel.marked_count();
        let bytes = s.sel.marked_bytes(r);
        self.summary.set_text(&if count == 0 { "No files selected".to_string() } else { format!("{} files selected · {}", count, fmt_size(bytes)) });
        self.fix_btn.set_sensitive(count > 0);
        // Results changed after the headline was written are never taken for the same ones: while
        // a Weak to them exists, Arc::make_mut moves them and the Weak no longer upgrades.
        if self.headline_for.borrow().upgrade().is_some_and(|h| Arc::ptr_eq(&h, r)) {
            return;
        }
        *self.headline_for.borrow_mut() = Arc::downgrade(r);
        let dupes: usize = r.groups.iter().map(|g| g.members.len() - 1).sum();
        if r.groups.is_empty() {
            self.body_stack.set_visible_child_name("empty");
        } else {
            self.body_stack.set_visible_child_name("list");
        }
        self.hero.set_text(&format!("{} can be freed", fmt_size(r.reclaimable())));
        let similar = r.groups.iter().filter(|g| g.kind == MatchKind::Similar).count();
        let mut sub = format!(
            "{} duplicate files in {} groups · {} files scanned in {:.1}s",
            dupes,
            r.groups.len(),
            r.stats.files_seen,
            r.stats.elapsed_ms as f64 / 1000.0
        );
        if similar > 0 {
            sub.push_str(&format!(" · {} similar groups need your review", similar));
        }
        if !r.errors.is_empty() {
            sub.push_str(&format!(" · {} files could not be read", r.errors.len()));
        }
        self.hero_sub.set_text(&sub);
        let folders = r.folders.len();
        let bytes: u64 = r.folders.iter().map(|g| g.bytes * (g.dirs.len() as u64 - 1)).sum();
        self.folder_banner.set_title(&format!(
            "{} duplicate folder{} found: {} in whole copies of folders",
            folders,
            if folders == 1 { "" } else { "s" },
            fmt_size(bytes)
        ));
        self.folder_banner.set_revealed(folders > 0);
    }
}

struct Snapshot {
    batch: i64,
    result: Weak<ScanResult>,
    groups: Vec<Group>,
    folders: Vec<FolderGroup>,
    sel: Selection,
}

pub fn build(app: &Rc<App>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);

    // Header with the headline number.
    let head = gtk::Box::new(gtk::Orientation::Vertical, 2);
    head.set_margin_top(16);
    head.set_margin_start(24);
    head.set_margin_end(24);
    head.set_margin_bottom(8);
    let step = gtk::Label::new(Some("STEP 3 OF 3 · REVIEW AND FIX"));
    step.set_xalign(0.0);
    step.add_css_class("caption-heading");
    step.add_css_class("accent");
    let hero = gtk::Label::new(None);
    hero.set_xalign(0.0);
    hero.add_css_class("hero-number");
    let hero_sub = gtk::Label::new(None);
    hero_sub.set_xalign(0.0);
    hero_sub.set_wrap(true);
    hero_sub.add_css_class("dim-label");
    head.append(&step);
    head.append(&hero);
    head.append(&hero_sub);
    outer.append(&head);

    // Toolbar: auto select, select none, type filter, search.
    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    tools.set_margin_start(24);
    tools.set_margin_end(24);
    tools.set_margin_bottom(8);
    let auto_btn = gtk::MenuButton::new();
    auto_btn.set_child(Some(&adw::ButtonContent::builder().icon_name("object-select-symbolic").label("Auto Select").build()));
    auto_btn.add_css_class("suggested-action");
    let pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    pop_box.set_margin_top(6);
    pop_box.set_margin_bottom(6);
    pop_box.set_margin_start(6);
    pop_box.set_margin_end(6);
    let pop_title = gtk::Label::new(Some("Keep one copy per group:"));
    pop_title.add_css_class("heading");
    pop_title.set_xalign(0.0);
    pop_title.set_margin_bottom(4);
    pop_box.append(&pop_title);
    let similar_check = gtk::Switch::new();
    similar_check.set_valign(gtk::Align::Center);
    similar_check.update_property(&[gtk::accessible::Property::Label("Also select in similar groups")]);
    let similar_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let similar_lbl = gtk::Label::new(Some("Also select in similar groups"));
    similar_lbl.set_hexpand(true);
    similar_lbl.set_xalign(0.0);
    similar_row.set_margin_top(6);
    similar_row.set_margin_start(6);
    similar_row.append(&similar_lbl);
    similar_row.append(&similar_check);
    let popover = gtk::Popover::new();
    let none_btn = gtk::Button::with_label("Select None");
    let filter = gtk::DropDown::from_strings(&["All types", "Documents", "Ebooks", "Photos", "Videos", "Music", "Other"]);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Filter by path"));
    search.set_hexpand(true);
    search.set_halign(gtk::Align::End);
    search.set_width_chars(12);

    // List.
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let selection = gtk::SingleSelection::new(Some(store.clone()));
    selection.set_autoselect(false);
    let cv = gtk::ColumnView::new(Some(selection.clone()));
    cv.set_show_row_separators(false);
    cv.set_reorderable(false);
    cv.add_css_class("data-table");

    // Bottom action bar.
    let action_bar = gtk::ActionBar::new();
    let action_dd = gtk::DropDown::from_strings(&[
        "Move to dupes-found folder",
        "Move to Trash",
        "Delete permanently",
        "Replace with hardlinks",
        "Replace with copy-on-write clones",
    ]);
    action_dd.set_tooltip_text(Some("What to do with the selected files"));
    let dest_btn = gtk::Button::new();
    dest_btn.add_css_class("flat");
    let summary = gtk::Label::new(None);
    summary.add_css_class("action-bar-summary");
    let fix_btn = gtk::Button::with_label("Fix Duplicates");
    fix_btn.add_css_class("suggested-action");
    fix_btn.add_css_class("pill");
    let dest_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dest_wrap.append(&dest_btn);
    action_bar.pack_start(&action_dd);
    action_bar.pack_start(&dest_wrap);
    let busy = gtk::Spinner::new();
    busy.set_visible(false);
    let center = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    center.append(&busy);
    center.append(&summary);
    action_bar.set_center_widget(Some(&center));
    action_bar.pack_end(&fix_btn);
    let stop_btn = gtk::Button::with_label("Stop");
    stop_btn.add_css_class("pill");
    stop_btn.set_tooltip_text(Some("Stop after the file being handled now; files already done stay done and can be undone"));
    stop_btn.set_visible(false);
    action_bar.pack_end(&stop_btn);

    // Preview pane.
    let preview = build_preview();

    let body_stack = gtk::Stack::new();
    let ui = Rc::new(Ui {
        store: store.clone(),
        items: RefCell::new(vec![]),
        rows: RefCell::new(vec![]),
        bound: Rc::default(),
        files_filter: gtk::CustomFilter::new(|o| matches!(row_of(o), Some(Row::File(..)))),
        ranges: RefCell::new(Default::default()),
        numbers: RefCell::new(vec![]),
        lower_paths: RefCell::new((std::sync::Weak::new(), vec![])),
        headline_for: RefCell::new(std::sync::Weak::new()),
        updating: Cell::new(false),
        summary: summary.clone(),
        busy: busy.clone(),
        hero,
        hero_sub,
        fix_btn: fix_btn.clone(),
        stop_btn: stop_btn.clone(),
        run_cancel: RefCell::new(None),
        body_stack: body_stack.clone(),
        preview,
        selection: selection.clone(),
        similar_check: similar_check.clone(),
        folder_banner: adw::Banner::new(""),
        thumbs: grid::Thumbs::new(),
        view_stack: gtk::Stack::new(),
        cv: cv.clone(),
        snapshot: RefCell::new(None),
    });
    {
        let ui = ui.clone();
        stop_btn.connect_clicked(move |b| {
            if let Some(c) = ui.run_cancel.borrow().as_ref() {
                c.store(true, Ordering::Relaxed);
                b.set_sensitive(false);
                b.set_label("Stopping…");
            }
        });
    }

    // Auto select menu entries.
    let entries: Vec<(&str, Option<Rule>)> = vec![
        ("Recommended (quality, then oldest)", None),
        ("Keep the oldest", Some(Rule::Oldest)),
        ("Keep the newest", Some(Rule::Newest)),
        ("Keep the shortest path", Some(Rule::ShortestPath)),
        ("Keep the highest quality", Some(Rule::HighestQuality)),
        ("Keep the largest file", Some(Rule::Largest)),
    ];
    for (label, rule) in entries {
        let b = gtk::Button::with_label(label);
        b.add_css_class("flat");
        if let Some(l) = b.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }
        let app2 = app.clone();
        let ui2 = ui.clone();
        let pop = popover.clone();
        b.connect_clicked(move |_| {
            let mut rules = app2.base_rules();
            if let Some(r) = &rule {
                rules.insert(0, r.clone());
            }
            apply_rules(&app2, &ui2, rules);
            pop.popdown();
        });
        pop_box.append(&b);
    }
    let folder_btn = gtk::Button::with_label("Keep files in a folder…");
    folder_btn.add_css_class("flat");
    if let Some(l) = folder_btn.child().and_downcast::<gtk::Label>() {
        l.set_xalign(0.0);
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        let pop = popover.clone();
        folder_btn.connect_clicked(move |_| {
            pop.popdown();
            let dlg = gtk::FileDialog::builder().title("Prefer keeping files in this folder").modal(true).build();
            let app3 = app2.clone();
            let ui3 = ui2.clone();
            dlg.select_folder(Some(&app2.window), gio::Cancellable::NONE, move |res| {
                if let Ok(f) = res {
                    if let Some(p) = f.path() {
                        let mut rules = app3.base_rules();
                        rules.insert(0, Rule::PreferPath(p.to_string_lossy().into_owned()));
                        apply_rules(&app3, &ui3, rules);
                    }
                }
            });
        });
    }
    pop_box.append(&folder_btn);
    pop_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    pop_box.append(&similar_row);
    let sim_note = gtk::Label::new(Some("Similar files are not identical. Check the preview first."));
    sim_note.add_css_class("caption");
    sim_note.add_css_class("dim-label");
    sim_note.set_wrap(true);
    sim_note.set_max_width_chars(30);
    sim_note.set_xalign(0.0);
    pop_box.append(&sim_note);
    popover.set_child(Some(&pop_box));
    auto_btn.set_popover(Some(&popover));
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        similar_check.connect_active_notify(move |c| {
            if ui2.updating.get() {
                return;
            }
            app2.state.borrow_mut().include_similar = c.is_active();
            let rules = app2.state.borrow().rules.clone();
            apply_rules(&app2, &ui2, rules);
        });
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        none_btn.connect_clicked(move |_| {
            {
                let mut s = app2.state.borrow_mut();
                s.sel.marked.iter_mut().for_each(|m| *m = false);
            }
            ui2.refresh_all();
            ui2.update_summary(&app2);
        });
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        filter.connect_selected_notify(move |d| {
            app2.state.borrow_mut().filter = match d.selected() {
                1 => Some(Category::Document),
                2 => Some(Category::Ebook),
                3 => Some(Category::Photo),
                4 => Some(Category::Video),
                5 => Some(Category::Music),
                6 => Some(Category::Other),
                _ => None,
            };
            ui2.rebuild(&app2);
        });
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        search.connect_search_changed(move |e| {
            app2.state.borrow_mut().search = e.text().to_string();
            ui2.rebuild(&app2);
        });
    }
    ui.folder_banner.set_button_label(Some("Review Folders"));
    ui.folder_banner.set_revealed(false);
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        ui.folder_banner.connect_button_clicked(move |_| open_folders(&app2, &ui2));
    }
    outer.append(&ui.folder_banner);
    tools.append(&auto_btn);
    tools.append(&none_btn);
    tools.append(&filter);
    tools.append(&search);
    let list_t = gtk::ToggleButton::new();
    list_t.set_icon_name("view-list-symbolic");
    list_t.set_tooltip_text(Some("List view"));
    list_t.update_property(&[gtk::accessible::Property::Label("List view")]);
    list_t.set_active(true);
    let grid_t = gtk::ToggleButton::new();
    grid_t.set_icon_name("view-grid-symbolic");
    grid_t.set_tooltip_text(Some("Thumbnail view"));
    grid_t.update_property(&[gtk::accessible::Property::Label("Thumbnail view")]);
    grid_t.set_group(Some(&list_t));
    let views = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    views.add_css_class("linked");
    views.append(&list_t);
    views.append(&grid_t);
    tools.append(&views);
    let fold_btn = gtk::Button::from_icon_name("view-restore-symbolic");
    fold_btn.set_tooltip_text(Some("Collapse all groups (Left and Right fold or unfold the highlighted group)"));
    fold_btn.update_property(&[gtk::accessible::Property::Label("Collapse All Groups")]);
    {
        let (app, ui) = (app.clone(), ui.clone());
        fold_btn.connect_clicked(move |b| {
            let all_folded = {
                let s = app.state.borrow();
                s.result.as_ref().is_some_and(|r| !r.groups.is_empty() && r.groups.iter().all(|g| s.folded.contains(&deduper_core::saved::group_key(g))))
            };
            ui.fold_all(&app, !all_folded);
            let (icon, label, tip) = if all_folded {
                ("view-restore-symbolic", "Collapse All Groups", "Collapse all groups (Left and Right fold or unfold the highlighted group)")
            } else {
                ("view-fullscreen-symbolic", "Expand All Groups", "Expand all groups")
            };
            b.set_icon_name(icon);
            b.set_tooltip_text(Some(tip));
            b.update_property(&[gtk::accessible::Property::Label(label)]);
        });
    }
    tools.append(&fold_btn);
    let save_btn = gtk::Button::from_icon_name("bookmark-new-symbolic");
    save_btn.set_tooltip_text(Some("Save for later (Ctrl+S): keep these results and your selection to finish another time"));
    save_btn.update_property(&[gtk::accessible::Property::Label("Save for Later")]);
    {
        let app = app.clone();
        save_btn.connect_clicked(move |_| save_for_later(&app));
    }
    tools.append(&save_btn);
    tools.append(&export_button(app));
    // On a narrow window the toolbar scrolls sideways instead of forcing the window wider.
    let tools_scroll =
        gtk::ScrolledWindow::builder().child(&tools).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).build();
    tools_scroll.set_propagate_natural_width(false);
    tools_scroll.set_min_content_width(0);
    outer.append(&tools_scroll);

    // Columns.
    add_check_column(app, &ui, &cv);
    add_text_column(app, &ui, &cv, "File", true, 0);
    add_text_column(app, &ui, &cv, "Size", false, 2);
    add_text_column(app, &ui, &cv, "Modified", false, 3);
    add_text_column(app, &ui, &cv, "Details", false, 4);

    let scroll = gtk::ScrolledWindow::builder().child(&cv).vexpand(true).hexpand(true).build();
    // Follows the list only while the grid shows, so a hidden grid costs nothing on each update.
    let files_only = gtk::FilterListModel::new(None::<gio::ListStore>, Some(ui.files_filter.clone()));
    let grid_sel = gtk::SingleSelection::new(Some(files_only.clone()));
    grid_sel.set_autoselect(false);
    let gv = grid::build(app, &ui, &grid_sel);
    let gscroll = gtk::ScrolledWindow::builder().child(&gv).vexpand(true).hexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
    ui.view_stack.add_named(&scroll, Some("list"));
    ui.view_stack.add_named(&gscroll, Some("grid"));
    {
        // A hidden GridView that still follows the model trips GTK assertions on every update, so
        // the grid only gets the model while it is showing.
        let vs = ui.view_stack.clone();
        let gv2 = gv.clone();
        let gs = grid_sel.clone();
        let store2 = store.clone();
        grid_t.connect_toggled(move |t| {
            let on = t.is_active();
            files_only.set_model(on.then_some(&store2));
            gv2.set_model(if on { Some(&gs) } else { None });
            vs.set_visible_child_name(if on { "grid" } else { "list" });
        });
    }
    if std::env::var_os("DEDUPER_GRID").is_some() {
        grid_t.set_active(true);
    }
    install_group_keys(&ui, cv.upcast_ref(), None);
    install_group_keys(&ui, gv.upcast_ref(), Some(grid_sel.clone()));
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&ui.view_stack));
    paned.set_end_child(Some(&ui.preview.root));
    {
        // Narrow windows drop the preview pane, the destination button and the summary text.
        let (pv, dw, sm) = (ui.preview.root.clone(), dest_wrap.clone(), summary.clone());
        app.hooks.narrow.borrow_mut().push(Box::new(move |narrow| {
            pv.set_visible(!narrow);
            dw.set_visible(!narrow);
            sm.set_visible(!narrow);
        }));
    }
    paned.set_resize_end_child(false);
    paned.set_shrink_end_child(false);
    paned.set_wide_handle(true);

    let empty = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("No duplicates found")
        .description("Every file in these folders is unique for this scan type. Try a different scan type or add more folders.")
        .build();
    body_stack.add_named(&paned, Some("list"));
    body_stack.add_named(&empty, Some("empty"));
    body_stack.set_vexpand(true);
    outer.append(&body_stack);
    outer.append(&action_bar);

    install_space_toggle(app, &ui);

    // Preview follows the selected row.
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        let cv2 = cv.clone();
        selection.connect_selected_item_notify(move |sel| {
            if let Some(Row::File(g, f)) = sel.selected_item().and_then(|o| row_of(&o)) {
                // Keep keyboard focus with the list (e.g. when a screen reader selects a row) so
                // Space toggles the highlighted file; never steal it from the search field.
                let typing = gtk::prelude::GtkWindowExt::focus(&app2.window).map(|w| w.is::<gtk::Text>()).unwrap_or(false);
                if !typing && !cv2.has_focus() {
                    cv2.grab_focus();
                }
                show_preview(&app2, &ui2, g, f);
            } else if let Some(Row::Header(g, _)) = sel.selected_item().and_then(|o| row_of(&o)) {
                let k = app2.state.borrow().sel.keeper.get(g).copied();
                if let Some(k) = k {
                    show_preview(&app2, &ui2, g, k);
                }
            }
        });
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        ui.preview.keep_btn.connect_clicked(move |_| {
            if let Some((g, f)) = ui2.preview.current.get() {
                {
                    let mut s = app2.state.borrow_mut();
                    let Some(r) = s.result.clone() else { return };
                    let remark = r.groups[g].members.iter().any(|&m| s.sel.marked[m]);
                    set_keeper(&r, &mut s.sel, g, f, remark);
                }
                ui2.refresh_group(g);
                ui2.update_summary(&app2);
                show_preview(&app2, &ui2, g, f);
            }
        });
    }

    // Action and destination.
    let update_dest = {
        let app2 = app.clone();
        let dest_btn = dest_btn.clone();
        let fix_btn = fix_btn.clone();
        Rc::new(move || {
            let s = app2.state.borrow();
            dest_btn.set_visible(s.action == 0);
            dest_btn.set_child(Some(&adw::ButtonContent::builder().icon_name("folder-symbolic").label(home_relative(&s.dest)).build()));
            dest_btn.set_tooltip_text(Some("Folder that receives moved duplicates. Click to change."));
            if s.action == 2 {
                fix_btn.remove_css_class("suggested-action");
                fix_btn.add_css_class("destructive-action");
            } else {
                fix_btn.remove_css_class("destructive-action");
                fix_btn.add_css_class("suggested-action");
            }
        })
    };
    action_dd.set_selected(app.state.borrow().action);
    update_dest();
    {
        let app2 = app.clone();
        let u = update_dest.clone();
        action_dd.connect_selected_notify(move |d| {
            app2.state.borrow_mut().action = d.selected();
            u();
        });
    }
    {
        let app2 = app.clone();
        let u = update_dest.clone();
        dest_btn.connect_clicked(move |_| {
            let dlg = gtk::FileDialog::builder().title("Move duplicates to").modal(true).build();
            let app3 = app2.clone();
            let u2 = u.clone();
            dlg.select_folder(Some(&app2.window), gio::Cancellable::NONE, move |res| {
                if let Ok(f) = res {
                    if let Some(p) = f.path() {
                        app3.state.borrow_mut().dest = p;
                        u2();
                    }
                }
            });
        });
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        fix_btn.connect_clicked(move |_| confirm_fix(&app2, &ui2));
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        ui.preview.compare_btn.connect_clicked(move |_| {
            if let Some((g, _)) = ui2.preview.current.get() {
                open_compare(&app2, &ui2, g);
            }
        });
    }

    // Window actions for keyboard shortcuts; each only acts while the results page is showing.
    {
        let on_results = {
            let app2 = app.clone();
            move || app2.stack.visible_child_name().as_deref() == Some("results")
        };
        let add = |name: &str, f: Box<dyn Fn()>| {
            let act = gio::SimpleAction::new(name, None);
            act.connect_activate(move |_, _| f());
            app.window.add_action(&act);
        };
        {
            let (app2, ui2, ok) = (app.clone(), ui.clone(), on_results.clone());
            add(
                "compare",
                Box::new(move || {
                    if ok() {
                        if let Some((g, _)) = ui2.preview.current.get() {
                            open_compare(&app2, &ui2, g);
                        } else {
                            app2.toast("Select a file first, then press Ctrl+E to compare its group.");
                        }
                    }
                }),
            );
        }
        {
            let (search, ok) = (search.clone(), on_results.clone());
            add(
                "find",
                Box::new(move || {
                    if ok() {
                        search.grab_focus();
                    }
                }),
            );
        }
        {
            let (app2, ui2, ok) = (app.clone(), ui.clone(), on_results.clone());
            add(
                "auto-select",
                Box::new(move || {
                    let typing = gtk::prelude::GtkWindowExt::focus(&app2.window).map(|w| w.is::<gtk::Text>()).unwrap_or(false);
                    if ok() && !typing {
                        let rules = app2.base_rules();
                        apply_rules(&app2, &ui2, rules);
                    }
                }),
            );
        }
        {
            let (nb, ok) = (none_btn.clone(), on_results.clone());
            add(
                "select-none",
                Box::new(move || {
                    if ok() {
                        nb.emit_clicked();
                    }
                }),
            );
        }
        {
            let (app2, ui2, ok) = (app.clone(), ui.clone(), on_results.clone());
            add(
                "fix",
                Box::new(move || {
                    let typing = gtk::prelude::GtkWindowExt::focus(&app2.window).map(|w| w.is::<gtk::Text>()).unwrap_or(false);
                    if ok() && !typing && ui2.fix_btn.is_sensitive() {
                        confirm_fix(&app2, &ui2);
                    }
                }),
            );
        }
    }

    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        let _ = app.hooks.rules_changed.set(Box::new(move || {
            let rules = app2.base_rules();
            apply_rules(&app2, &ui2, rules);
        }));
    }
    {
        let app2 = app.clone();
        let ui2 = ui.clone();
        let (action_dd2, dest_btn2, update_dest2) = (action_dd.clone(), dest_btn.clone(), update_dest.clone());
        let _ = app.hooks.results_ready.set(Box::new(move || {
            // Cloud results: only moves within the drive, to dupes-found next to the files.
            let is_cloud = app2.state.borrow().result.as_ref().is_some_and(|r| deduper_core::cloud::is_cloud_result(r));
            if is_cloud {
                action_dd2.set_selected(0);
            }
            action_dd2.set_sensitive(!is_cloud);
            update_dest2();
            if is_cloud {
                dest_btn2.set_child(Some(&adw::ButtonContent::builder().icon_name("folder-remote-symbolic").label("dupes-found on the drive").build()));
                dest_btn2
                    .set_tooltip_text(Some("Duplicates move to a dupes-found folder inside each scanned cloud folder, on the server. Nothing is downloaded."));
            }
            dest_btn2.set_sensitive(!is_cloud);
            if is_cloud {
                let errs = app2.state.borrow().result.as_ref().map(|r| r.errors.clone()).unwrap_or_default();
                for (p, e) in errs.iter().take(3) {
                    app2.toast(&format!("{}: {}", p.display(), e));
                }
            }
            ui2.updating.set(true);
            let inc = app2.state.borrow().include_similar;
            ui2.similar_check.set_active(inc);
            ui2.updating.set(false);
            ui2.thumbs.clear();
            ui2.rebuild(&app2);
            clear_preview(&ui2);
            // Notes (missing optional tools, cancelled scan) are shown once.
            let notes = app2.state.borrow().result.as_ref().map(|r| r.notes.clone()).unwrap_or_default();
            for n in notes {
                app2.toast(&n);
            }
        }));
    }
    outer.upcast()
}

/// J / K (or N / P) jump to the next / previous group in the list or the grid.
fn install_group_keys(ui: &Rc<Ui>, view: &gtk::Widget, grid: Option<gtk::SingleSelection>) {
    let keys = gtk::EventControllerKey::new();
    let ui = ui.clone();
    let view2 = view.clone();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if mods.intersects(gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK) {
            return glib::Propagation::Proceed;
        }
        let forward = match key {
            gtk::gdk::Key::j | gtk::gdk::Key::n => true,
            gtk::gdk::Key::k | gtk::gdk::Key::p => false,
            _ => return glib::Propagation::Proceed,
        };
        jump_group(&ui, &view2, grid.as_ref(), forward);
        glib::Propagation::Stop
    });
    view.add_controller(keys);
}

fn jump_group(ui: &Rc<Ui>, view: &gtk::Widget, grid: Option<&gtk::SingleSelection>, forward: bool) {
    let sel = grid.cloned().unwrap_or_else(|| ui.selection.clone());
    let n = sel.n_items();
    if n == 0 {
        return;
    }
    let row_at = |i: u32| sel.item(i).and_then(|o| row_of(&o));
    let group_at = |i: u32| match row_at(i) {
        Some(Row::File(g, _)) | Some(Row::Header(g, _)) => Some(g),
        None => None,
    };
    let is_file = |i: u32| matches!(row_at(i), Some(Row::File(..)));
    let cur = sel.selected();
    let cur = if cur == gtk::INVALID_LIST_POSITION { None } else { Some(cur) };
    let cur_g = cur.and_then(group_at);
    // The first file of a group, or its header when the group is folded.
    let land = |g: usize| (0..n).find(|&i| group_at(i) == Some(g) && is_file(i)).or_else(|| (0..n).find(|&i| group_at(i) == Some(g)));
    let target = if forward {
        let start = cur.map_or(0, |c| c + 1);
        (start..n).find(|&i| cur.is_none() || group_at(i) != cur_g).and_then(group_at).and_then(land)
    } else {
        let start = cur.unwrap_or(0);
        let prev_g = (0..start).rev().map(group_at).find(|g| *g != cur_g).flatten();
        prev_g.and_then(land)
    };
    let Some(t) = target else { return };
    let flags = gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT;
    if let Some(gv) = view.downcast_ref::<gtk::GridView>() {
        gv.scroll_to(t, flags, None);
    } else {
        ui.cv.scroll_to(t, None::<&gtk::ColumnViewColumn>, flags, None);
    }
}

/// Export menu: CSV (spreadsheets), HTML (a report to share) or JSON (the full scan, which
/// `deduper apply` can act on).
fn export_button(app: &Rc<App>) -> gtk::MenuButton {
    let mb = gtk::MenuButton::new();
    mb.set_icon_name("document-save-as-symbolic");
    mb.set_tooltip_text(Some("Export or import the results (CSV, HTML, JSON)"));
    mb.update_property(&[gtk::accessible::Property::Label("Export or Import")]);
    let pop = gtk::Popover::new();
    let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
    for (label, ext) in [("Export as CSV…", "csv"), ("Export as HTML report…", "html"), ("Export as JSON…", "json")] {
        let btn = gtk::Button::with_label(label);
        btn.add_css_class("flat");
        if let Some(l) = btn.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }
        let app = app.clone();
        let pop2 = pop.clone();
        btn.connect_clicked(move |_| {
            pop2.popdown();
            if app.state.borrow().result.is_none() {
                return;
            }
            let dlg = gtk::FileDialog::builder().title("Export results").modal(true).initial_name(format!("deduper-results.{}", ext)).build();
            let app2 = app.clone();
            dlg.save(Some(&app.window), gio::Cancellable::NONE, move |res| {
                let Ok(f) = res else { return };
                let Some(p) = f.path() else { return };
                export_to(&app2, &p, ext);
            });
        });
        b.append(&btn);
    }
    b.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let imp = gtk::Button::with_label("Import from CSV…");
    imp.add_css_class("flat");
    imp.set_tooltip_text(Some("Open results from a CSV exported by Deduper (and maybe edited in a spreadsheet)"));
    if let Some(l) = imp.child().and_downcast::<gtk::Label>() {
        l.set_xalign(0.0);
    }
    {
        let app = app.clone();
        let pop2 = pop.clone();
        imp.connect_clicked(move |_| {
            pop2.popdown();
            import_csv_dialog(&app);
        });
    }
    b.append(&imp);
    pop.set_child(Some(&b));
    mb.set_popover(Some(&pop));
    mb
}

thread_local! {
    /// Folder of the last export or CSV import this session: Import from CSV opens there, so a
    /// sheet just exported (and edited) is right at hand.
    static LAST_EXPORT_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn remember_export_dir(p: &std::path::Path) {
    if let Some(d) = p.parent() {
        LAST_EXPORT_DIR.with(|l| *l.borrow_mut() = Some(d.to_path_buf()));
    }
}

/// "Import from CSV…": pick a CSV and open it as results. Opens in the folder of the last export
/// or import, else the home folder (not the file dialog's default, Recent files, which only lists
/// files saved through a dialog).
pub fn import_csv_dialog(app: &Rc<App>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("CSV files"));
    filter.add_pattern("*.csv");
    filter.add_pattern("*.CSV");
    filter.add_mime_type("text/csv");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let start = LAST_EXPORT_DIR.with(|l| l.borrow().clone()).filter(|d| d.is_dir()).unwrap_or_else(glib::home_dir);
    let dlg = gtk::FileDialog::builder().title("Import results from CSV").modal(true).filters(&filters).initial_folder(&gio::File::for_path(start)).build();
    let app2 = app.clone();
    dlg.open(Some(&app.window), gio::Cancellable::NONE, move |res| {
        if let Ok(f) = res {
            if let Some(p) = f.path() {
                remember_export_dir(&p);
                open_saved(&app2, p, None);
            }
        }
    });
}

pub fn export_to(app: &Rc<App>, p: &std::path::Path, ext: &str) {
    let (r, sel, excluded) = {
        let s = app.state.borrow();
        let Some(r) = s.result.clone() else { return };
        (r, s.sel.clone(), s.excluded.clone())
    };
    // Built and written away from the window's thread: a large report, maybe to a slow drive.
    let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
    let (p, ext) = (p.to_path_buf(), ext.to_string());
    let p2 = p.clone();
    std::thread::spawn(move || {
        let written = match ext.as_str() {
            "csv" => std::fs::write(&p2, deduper_core::report::to_csv_full(&r, Some(&sel), &excluded)).map_err(|e| e.to_string()),
            "html" => std::fs::write(&p2, deduper_core::report::to_html(&r, Some(&sel))).map_err(|e| e.to_string()),
            _ => deduper_core::report::write_json(&*r, &p2),
        };
        let _ = tx.send_blocking(written);
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        match rx.recv().await {
            Ok(Ok(())) => {
                remember_export_dir(&p);
                app.toast(&format!("Exported to {}", home_relative(&p)));
            }
            Ok(Err(e)) => app.toast(&format!("Could not export: {}", e)),
            Err(_) => {}
        }
    });
}

fn is_excluded(s: &crate::state::State, r: &ScanResult, g: usize) -> bool {
    !s.excluded.is_empty() && r.groups.get(g).is_some_and(|grp| s.excluded.contains(&deduper_core::saved::group_key(grp)))
}

/// Leave a group out of selection (auto select, Select All and Fix skip it), or take it back in.
fn set_excluded(app: &Rc<App>, ui: &Rc<Ui>, g: usize, on: bool) {
    {
        let mut s = app.state.borrow_mut();
        let Some(r) = s.result.clone() else { return };
        let Some(grp) = r.groups.get(g) else { return };
        let key = deduper_core::saved::group_key(grp);
        if on {
            s.excluded.insert(key);
            for &m in &grp.members {
                s.sel.marked[m] = false;
            }
        } else {
            s.excluded.remove(&key);
            // Back in: select it the way auto select would.
            if grp.kind == MatchKind::Exact || (s.include_similar && grp.detector != "name") {
                deduper_core::rules::mark_group(&r, &mut s.sel, g);
            }
        }
    }
    ui.refresh_group(g);
    ui.update_summary(app);
    app.toast(if on { "Group excluded from selection. Right-click it to include it again." } else { "Group included in selection again." });
}

/// Right-click (or the Menu key) on a group: exclude or include it, or compare it.
fn show_group_menu(app: &Rc<App>, ui: &Rc<Ui>, parent: &gtk::Widget, g: usize, at: Option<(f64, f64)>) {
    let excluded = {
        let s = app.state.borrow();
        let Some(r) = s.result.clone() else { return };
        is_excluded(&s, &r, g)
    };
    let pop = gtk::Popover::new();
    pop.set_has_arrow(false);
    pop.set_halign(gtk::Align::Start);
    let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let mk = |label: &str| {
        let btn = gtk::Button::with_label(label);
        btn.add_css_class("flat");
        if let Some(l) = btn.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }
        b.append(&btn);
        btn
    };
    let toggle = mk(if excluded { "Include Group in Selection" } else { "Exclude Group from Selection" });
    let compare = mk("Compare Side by Side");
    {
        let (app, ui, pop) = (app.clone(), ui.clone(), pop.clone());
        toggle.connect_clicked(move |_| {
            pop.popdown();
            set_excluded(&app, &ui, g, !excluded);
        });
    }
    {
        let (app, ui, pop) = (app.clone(), ui.clone(), pop.clone());
        compare.connect_clicked(move |_| {
            pop.popdown();
            open_compare(&app, &ui, g);
        });
    }
    pop.set_child(Some(&b));
    pop.set_parent(parent);
    if let Some((x, y)) = at {
        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    }
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
}

/// Right-click and long-press on a list cell or grid card open the group menu.
fn add_group_menu_gestures(app: &Rc<App>, ui: &Rc<Ui>, w: &impl IsA<gtk::Widget>, item: &gtk::ListItem) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    let long = gtk::GestureLongPress::new();
    long.set_touch_only(true);
    for (gesture, is_click) in [(click.upcast::<gtk::Gesture>(), true), (long.upcast::<gtk::Gesture>(), false)] {
        let item_weak = item.downgrade();
        let (app, ui) = (app.clone(), ui.clone());
        let w2 = w.clone().upcast::<gtk::Widget>();
        let open = move |x: f64, y: f64| {
            let Some(item) = item_weak.upgrade() else { return };
            let g = match item.item().and_then(|o| row_of(&o)) {
                Some(Row::File(g, _)) | Some(Row::Header(g, _)) => g,
                None => return,
            };
            show_group_menu(&app, &ui, &w2, g, Some((x, y)));
        };
        if is_click {
            let c = gesture.downcast::<gtk::GestureClick>().unwrap();
            c.connect_pressed(move |c, _, x, y| {
                c.set_state(gtk::EventSequenceState::Claimed);
                open(x, y);
            });
            w.add_controller(c);
        } else {
            let l = gesture.downcast::<gtk::GestureLongPress>().unwrap();
            l.connect_pressed(move |_, x, y| open(x, y));
            w.add_controller(l);
        }
    }
}

/// Save the current review (results, selection, keepers, exclusions) to reopen and act on later.
pub fn save_for_later(app: &Rc<App>) {
    let (r, sel, ex, include_similar) = {
        let s = app.state.borrow();
        let Some(r) = s.result.clone() else {
            drop(s);
            app.toast("Nothing to save yet: run a scan first.");
            return;
        };
        let mut ex: Vec<usize> = s.excluded.iter().copied().collect();
        ex.sort();
        (r, s.sel.clone(), ex, s.include_similar)
    };
    let existing = app.state.borrow().saved_from.clone().filter(|p| p.starts_with(deduper_core::saved::saved_dir().unwrap_or_default()));
    // Written away from the window's thread, from the results the app already holds (no copy).
    let (tx, rx) = async_channel::bounded::<Result<(PathBuf, String), String>>(1);
    std::thread::spawn(move || {
        let title = deduper_core::saved::default_title(&r);
        let rev = deduper_core::saved::ReviewRef::new(&r, &sel, &ex, include_similar, &title);
        let res = match &existing {
            Some(p) => rev.save(p).map(|_| p.clone()),
            None => rev.save_new(),
        };
        let _ = tx.send_blocking(res.map(|p| (p, title.clone())));
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        match rx.recv().await {
            Ok(Ok((p, title))) => {
                app.state.borrow_mut().saved_from = Some(p);
                let t = adw::Toast::new(&format!("Saved \"{}\" for later. Open it from History.", title));
                t.set_timeout(6);
                t.set_button_label(Some("Show"));
                let app2 = app.clone();
                t.connect_button_clicked(move |_| app2.show_history());
                app.toasts.add_toast(t);
                if let Some(f) = app.hooks.history_refresh.get() {
                    f();
                }
            }
            Ok(Err(e)) => app.toast(&format!("Could not save: {}", e)),
            Err(_) => {}
        }
    });
}

/// Open a saved review (or a `deduper scan --json` report), re-checking its files off the main thread.
/// Every file in the review is checked first, which takes a while on a network drive: `button`
/// (the one clicked, if any) and a toast say so until the review shows.
pub fn open_saved(app: &Rc<App>, path: PathBuf, button: Option<&gtk::Button>) {
    if app.opening.replace(true) {
        return;
    }
    let busy = adw::Toast::new("Opening the saved results: checking that the files are still there…");
    busy.set_timeout(0);
    app.toasts.add_toast(busy.clone());
    let button = button.cloned();
    if let Some(b) = &button {
        b.set_label("Opening…");
        b.set_sensitive(false);
    }
    let (tx, rx) = async_channel::bounded::<Result<(deduper_core::saved::SavedReview, deduper_core::saved::Freshness), String>>(1);
    let p2 = path.clone();
    std::thread::spawn(move || {
        let r = deduper_core::saved::load(&p2).map(|mut rev| {
            let fr = rev.refresh();
            (rev, fr)
        });
        let _ = tx.send_blocking(r);
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        let res = rx.recv().await;
        app.opening.set(false);
        busy.dismiss();
        if let Some(b) = &button {
            b.set_label("Open");
            b.set_sensitive(true);
        }
        match res {
            Ok(Ok((rev, fr))) => app.load_review(rev, Some(path), &fr),
            Ok(Err(e)) => app.toast(&format!("Could not open: {}", e)),
            Err(_) => {}
        }
    });
}

/// "Open Saved Results…": pick a file.
pub fn open_saved_dialog(app: &Rc<App>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Deduper results (JSON or CSV)"));
    filter.add_pattern("*.json");
    filter.add_pattern("*.csv");
    filter.add_pattern("*.CSV");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let mut b = gtk::FileDialog::builder().title("Open saved results").modal(true).filters(&filters);
    if let Some(d) = deduper_core::saved::saved_dir().filter(|d| d.is_dir()) {
        b = b.initial_folder(&gio::File::for_path(d));
    }
    let dlg = b.build();
    let app2 = app.clone();
    dlg.open(Some(&app.window), gio::Cancellable::NONE, move |res| {
        if let Ok(f) = res {
            if let Some(p) = f.path() {
                open_saved(&app2, p, None);
            }
        }
    });
}

fn apply_rules(app: &Rc<App>, ui: &Rc<Ui>, rules: Vec<Rule>) {
    {
        let mut s = app.state.borrow_mut();
        let Some(r) = s.result.clone() else { return };
        let mut sel = auto_select(&r, &rules, s.include_similar);
        deduper_core::saved::apply_exclusions(&r, &mut sel, &s.excluded);
        s.sel = sel;
        s.rules = rules;
    }
    ui.refresh_all();
    ui.update_summary(app);
    if let Some((g, f)) = ui.preview.current.get() {
        show_preview(app, ui, g, f);
    }
}

fn add_check_column(app: &Rc<App>, ui: &Rc<Ui>, cv: &gtk::ColumnView) {
    let factory = gtk::SignalListItemFactory::new();
    {
        let app = app.clone();
        let ui = ui.clone();
        factory.connect_setup(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let check = gtk::CheckButton::new();
            let badge = gtk::Label::new(None);
            b.append(&check);
            b.append(&badge);
            // Group headers: fold or unfold the group.
            let fold = gtk::Button::from_icon_name("pan-down-symbolic");
            fold.add_css_class("flat");
            fold.add_css_class("fold-btn");
            fold.set_visible(false);
            b.append(&fold);
            {
                let (app, ui, item_weak) = (app.clone(), ui.clone(), item.downgrade());
                fold.connect_clicked(move |_| {
                    let Some(item) = item_weak.upgrade() else { return };
                    let Some(Row::Header(g, _)) = item.item().and_then(|o| row_of(&o)) else { return };
                    let folded = ui.is_folded(&app, g);
                    ui.set_folded(&app, g, !folded);
                });
            }
            item.set_child(Some(&b));
            add_group_menu_gestures(&app, &ui, &b, item);
            let app = app.clone();
            let ui = ui.clone();
            let item_weak = item.downgrade();
            check.connect_toggled(move |c| {
                if ui.updating.get() {
                    return;
                }
                let Some(item) = item_weak.upgrade() else { return };
                let Some(Row::File(g, f)) = item.item().and_then(|o| row_of(&o)) else { return };
                toggle_file(&app, &ui, c, g, f);
            });
        });
    }
    {
        let app = app.clone();
        let ui = ui.clone();
        ui.bound.clone().attach(&factory, move |item| {
            let b = item.child().and_downcast::<gtk::Box>().unwrap();
            let check = b.first_child().and_downcast::<gtk::CheckButton>().unwrap();
            let badge = check.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let fold = b.last_child().and_downcast::<gtk::Button>().unwrap();
            let Some(row) = item.item().and_then(|o| row_of(&o)) else { return };
            let s = app.state.borrow();
            let Some(r) = &s.result else { return };
            ui.updating.set(true);
            for c in ["keeper-badge", "protected-badge"] {
                badge.remove_css_class(c);
            }
            match row {
                Row::Header(g, n) => {
                    check.set_visible(false);
                    badge.set_text("");
                    let folded = s.folded.contains(&deduper_core::saved::group_key(&r.groups[g]));
                    fold.set_visible(true);
                    fold.set_icon_name(if folded { "pan-end-symbolic" } else { "pan-down-symbolic" });
                    let what = if folded { format!("Expand Group {}", n) } else { format!("Collapse Group {}", n) };
                    fold.set_tooltip_text(Some(&what));
                    fold.update_property(&[gtk::accessible::Property::Label(&what)]);
                    shade(&b, ui.shaded(g));
                }
                Row::File(g, f) => {
                    let file = &r.files[f];
                    fold.set_visible(false);
                    check.set_visible(true);
                    check.set_active(s.sel.marked[f]);
                    // Screen readers (and the end-to-end tests) find each checkbox by its file path.
                    check.update_property(&[gtk::accessible::Property::Label(&format!("Select {}", file.path.display()))]);
                    let excluded = is_excluded(&s, r, g);
                    check.set_sensitive(!file.reference && !excluded);
                    if file.reference {
                        badge.set_text("PROTECTED");
                        badge.add_css_class("protected-badge");
                    } else if s.sel.keeper.get(g) == Some(&f) {
                        badge.set_text("KEEP");
                        badge.add_css_class("keeper-badge");
                    } else {
                        badge.set_text("");
                    }
                    shade(&b, ui.shaded(g));
                }
            }
            ui.updating.set(false);
        });
    }
    let col = gtk::ColumnViewColumn::new(Some(""), Some(factory));
    col.set_fixed_width(116);
    cv.append_column(&col);
}

fn toggle_file(app: &Rc<App>, ui: &Rc<Ui>, c: &gtk::CheckButton, g: usize, f: usize) {
    if !set_marked(app, ui, g, f, c.is_active()) {
        ui.updating.set(true);
        c.set_active(false);
        ui.updating.set(false);
    }
}

/// Mark or unmark one file, enforcing the group rules. Returns false (and explains) when refused.
fn set_marked(app: &Rc<App>, ui: &Rc<Ui>, g: usize, f: usize, want: bool) -> bool {
    let mut keeper_changed = false;
    let refuse: Option<&str> = {
        let mut s = app.state.borrow_mut();
        let Some(r) = s.result.clone() else { return false };
        if want {
            let group = &r.groups[g];
            let others_unmarked: Vec<usize> = group.members.iter().copied().filter(|&m| m != f && !s.sel.marked[m]).collect();
            if r.files[f].reference {
                Some("Files in protected folders are never changed.")
            } else if is_excluded(&s, &r, g) {
                Some("This group is excluded from selection. Right-click it to include it again.")
            } else if others_unmarked.is_empty() {
                Some("Each group keeps at least one copy. Unmark another file first.")
            } else {
                if s.sel.keeper[g] == f {
                    // Hand the keeper role to the best remaining unmarked file.
                    let mut sub = group.clone();
                    sub.members = others_unmarked;
                    s.sel.keeper[g] = deduper_core::rules::choose_keeper(&sub, &r.files, &s.rules);
                    keeper_changed = true;
                }
                s.sel.marked[f] = true;
                None
            }
        } else {
            s.sel.marked[f] = false;
            None
        }
    };
    if let Some(msg) = refuse {
        app.toast(msg);
        return false;
    }
    if keeper_changed {
        // Defer: rebinding rows while a toggle is still being emitted would re-enter it.
        let ui2 = ui.clone();
        glib::idle_add_local_once(move || ui2.refresh_group(g));
    }
    ui.update_summary(app);
    true
}

/// Space toggles the highlighted file, so the list works from the keyboard.
fn install_space_toggle(app: &Rc<App>, ui: &Rc<Ui>) {
    let key = gtk::EventControllerKey::new();
    key.set_propagation_phase(gtk::PropagationPhase::Capture);
    let app2 = app.clone();
    let ui2 = ui.clone();
    key.connect_key_pressed(move |_, keyval, _, mods| {
        // Menu key or Shift+F10: the group menu for the highlighted row.
        let menu_key = keyval == gtk::gdk::Key::Menu || (keyval == gtk::gdk::Key::F10 && mods == gtk::gdk::ModifierType::SHIFT_MASK);
        if menu_key && app2.stack.visible_child_name().as_deref() == Some("results") {
            if let Some(Row::File(g, _) | Row::Header(g, _)) = ui2.selection.selected_item().and_then(|o| row_of(&o)) {
                show_group_menu(&app2, &ui2, ui2.cv.upcast_ref(), g, None);
                return glib::Propagation::Stop;
            }
        }
        // Left folds the highlighted group, Right unfolds it (like a tree).
        if (keyval == gtk::gdk::Key::Left || keyval == gtk::gdk::Key::Right) && mods.is_empty() && app2.stack.visible_child_name().as_deref() == Some("results")
        {
            let typing = gtk::prelude::GtkWindowExt::focus(&app2.window).is_some_and(|w| w.is::<gtk::Text>());
            if !typing {
                if let Some(Row::File(g, _) | Row::Header(g, _)) = ui2.selection.selected_item().and_then(|o| row_of(&o)) {
                    ui2.set_folded(&app2, g, keyval == gtk::gdk::Key::Left);
                    return glib::Propagation::Stop;
                }
            }
        }
        if keyval != gtk::gdk::Key::space || !mods.is_empty() {
            return glib::Propagation::Proceed;
        }
        if app2.stack.visible_child_name().as_deref() != Some("results") {
            return glib::Propagation::Proceed;
        }
        // Leave Space alone in text fields and on focused buttons/checkboxes.
        if let Some(focus) = gtk::prelude::GtkWindowExt::focus(&app2.window) {
            if focus.is::<gtk::Text>() || focus.is::<gtk::Button>() || focus.is::<gtk::CheckButton>() {
                return glib::Propagation::Proceed;
            }
        }
        let Some(Row::File(g, f)) = ui2.selection.selected_item().and_then(|o| row_of(&o)) else {
            return glib::Propagation::Proceed;
        };
        let want = !app2.state.borrow().sel.marked[f];
        set_marked(&app2, &ui2, g, f, want);
        let ui3 = ui2.clone();
        glib::idle_add_local_once(move || ui3.refresh_group(g));
        glib::Propagation::Stop
    });
    app.window.add_controller(key);
}

fn add_text_column(app: &Rc<App>, ui: &Rc<Ui>, cv: &gtk::ColumnView, title: &str, expand: bool, which: u8) {
    let factory = gtk::SignalListItemFactory::new();
    let (app_s, ui_s) = (app.clone(), ui.clone());
    factory.connect_setup(move |_, obj| {
        let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        if which == 0 {
            let img = gtk::Image::new();
            b.append(&img);
        }
        let l = gtk::Label::new(None);
        l.set_xalign(0.0);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if which == 2 {
            l.add_css_class("numeric");
        }
        if which == 0 {
            // Name on top, folder underneath.
            let v = gtk::Box::new(gtk::Orientation::Vertical, 0);
            v.set_hexpand(true);
            let sub = gtk::Label::new(None);
            sub.set_xalign(0.0);
            sub.set_ellipsize(gtk::pango::EllipsizeMode::Start);
            sub.add_css_class("caption");
            sub.add_css_class("dim-label");
            v.append(&l);
            v.append(&sub);
            b.append(&v);
        } else {
            b.append(&l);
        }
        item.set_child(Some(&b));
        add_group_menu_gestures(&app_s, &ui_s, &b, item);
    });
    {
        let app = app.clone();
        let ui = ui.clone();
        ui.bound.clone().attach(&factory, move |item| {
            let b = item.child().and_downcast::<gtk::Box>().unwrap();
            let (l, sub) = if which == 0 {
                let v = b.last_child().and_downcast::<gtk::Box>().unwrap();
                let l = v.first_child().and_downcast::<gtk::Label>().unwrap();
                let sub = l.next_sibling().and_downcast::<gtk::Label>();
                (l, sub)
            } else {
                (b.last_child().and_downcast::<gtk::Label>().unwrap(), None)
            };
            let img = if which == 0 { b.first_child().and_downcast::<gtk::Image>() } else { None };
            let Some(row) = item.item().and_then(|o| row_of(&o)) else { return };
            let s = app.state.borrow();
            let Some(r) = &s.result else { return };
            for c in ["group-header", "similar-badge", "dim-label"] {
                l.remove_css_class(c);
            }
            l.set_tooltip_text(None);
            match row {
                Row::Header(g, n) => {
                    let grp = &r.groups[g];
                    let text = match which {
                        0 if is_excluded(&s, r, g) => format!("Group {} · {} files · {} · excluded from selection", n, grp.members.len(), grp.category.label()),
                        0 if s.folded.contains(&deduper_core::saved::group_key(grp)) => {
                            let marked = grp.members.iter().filter(|&&m| s.sel.marked[m]).count();
                            format!("Group {} · {} files · {} · {} selected", n, grp.members.len(), grp.category.label(), marked)
                        }
                        0 => format!("Group {} · {} files · {}", n, grp.members.len(), grp.category.label()),
                        2 => {
                            let max = grp.members.iter().map(|&m| r.files[m].size).max().unwrap_or(0);
                            format!("{} extra", fmt_size(grp.size_total(&r.files) - max))
                        }
                        4 => match grp.kind {
                            MatchKind::Exact => "Identical".into(),
                            MatchKind::Similar => format!("Similar {}% · {}", grp.score, grp.detector),
                        },
                        _ => String::new(),
                    };
                    l.set_text(&text);
                    if let Some(sub) = &sub {
                        sub.set_visible(false);
                    }
                    l.add_css_class("group-header");
                    if which == 4 && grp.kind == MatchKind::Similar {
                        l.add_css_class("similar-badge");
                    }
                    if let Some(img) = &img {
                        img.set_icon_name(Some(category_icon(grp.category)));
                    }
                    shade(&b, ui.shaded(g));
                }
                Row::File(g, f) => {
                    let file = &r.files[f];
                    let text = match which {
                        0 => file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        1 => file.path.parent().map(home_relative).unwrap_or_default(),
                        2 => fmt_size(file.size),
                        3 => fmt_time_ns(file.mtime_ns).split(' ').next().unwrap_or_default().to_string(),
                        _ => {
                            let grp = &r.groups[g];
                            let mut d = details(file);
                            if grp.kind == MatchKind::Similar {
                                let pos = grp.members.iter().position(|&m| m == f).unwrap_or(0);
                                let set = grp.exact_sets.get(pos).copied().unwrap_or(0);
                                if set != 0 && grp.exact_sets.iter().filter(|&&x| x == set).count() > 1 {
                                    d = if d.is_empty() { "identical copy".into() } else { format!("{} · identical copy", d) };
                                }
                            }
                            d
                        }
                    };
                    l.set_text(&text);
                    if let Some(sub) = &sub {
                        sub.set_visible(true);
                        sub.set_text(&file.path.parent().map(home_relative).unwrap_or_default());
                    }
                    if which == 0 {
                        b.set_tooltip_text(Some(&file.path.to_string_lossy()));
                    }
                    if let Some(img) = &img {
                        img.set_icon_name(Some(category_icon(file.category)));
                        img.set_margin_start(16);
                    }
                    shade(&b, ui.shaded(g));
                }
            }
            if let (Some(img), Row::Header(..)) = (&img, row) {
                img.set_margin_start(0);
            }
        });
    }
    let col = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    col.set_expand(expand);
    col.set_resizable(true);
    if !expand {
        col.set_fixed_width(match which {
            2 => 100,
            3 => 104,
            _ => 170,
        });
    }
    cv.append_column(&col);
}

fn build_preview() -> Preview {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_width_request(290);
    root.set_margin_start(12);
    root.set_margin_end(16);
    root.set_margin_top(4);
    root.set_margin_bottom(12);
    let media = gtk::Box::new(gtk::Orientation::Vertical, 0);
    media.add_css_class("preview-frame");
    media.set_size_request(270, 220);
    let name = gtk::Label::new(Some("Select a file to preview it"));
    name.set_wrap(true);
    name.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    name.add_css_class("heading");
    name.set_xalign(0.0);
    let facts = gtk::ListBox::new();
    facts.add_css_class("boxed-list");
    facts.set_selection_mode(gtk::SelectionMode::None);
    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    btns.set_homogeneous(true);
    let open_btn = gtk::Button::with_label("Open");
    let reveal_btn = gtk::Button::with_label("Show in Folder");
    btns.append(&open_btn);
    btns.append(&reveal_btn);
    let keep_btn = gtk::Button::with_label("Keep This One");
    keep_btn.add_css_class("suggested-action");
    keep_btn.set_tooltip_text(Some("Make this the copy that stays; the others in the group can then be selected"));
    let compare_btn = gtk::Button::new();
    compare_btn.set_child(Some(&adw::ButtonContent::builder().icon_name("view-dual-symbolic").label("Compare Side by Side").build()));
    compare_btn.set_tooltip_text(Some("See every file in this group next to each other (Ctrl+E)"));
    let scroll_inner = gtk::Box::new(gtk::Orientation::Vertical, 10);
    scroll_inner.append(&name);
    scroll_inner.append(&facts);
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&scroll_inner).vexpand(true).build();
    root.append(&media);
    root.append(&scroll);
    root.append(&btns);
    root.append(&compare_btn);
    root.append(&keep_btn);
    for b in [&open_btn, &reveal_btn, &keep_btn, &compare_btn] {
        b.set_sensitive(false);
    }
    let photo_gen = Rc::new(Cell::new(0));
    let photo_tx = start_photo_decoder(media.clone(), photo_gen.clone());
    let p = Preview { root, media, name, facts, keep_btn, compare_btn, open_btn, reveal_btn, current: Cell::new(None), photo_gen, photo_tx };
    p.open_btn.connect_clicked(|b| {
        if let Some(path) = unsafe { b.data::<PathBuf>("path") } {
            open(unsafe { path.as_ref() });
        }
    });
    p.reveal_btn.connect_clicked(|b| {
        if let Some(path) = unsafe { b.data::<PathBuf>("path") } {
            reveal(unsafe { path.as_ref() });
        }
    });
    clear_media(&p.media, "image-x-generic-symbolic");
    p
}

fn clear_media(media: &gtk::Box, icon: &str) {
    while let Some(c) = media.first_child() {
        media.remove(&c);
    }
    let img = gtk::Image::from_icon_name(icon);
    img.set_pixel_size(96);
    img.set_vexpand(true);
    img.add_css_class("dim-label");
    media.append(&img);
}

fn clear_preview(ui: &Ui) {
    ui.preview.current.set(None);
    ui.preview.photo_gen.set(ui.preview.photo_gen.get() + 1);
    ui.preview.name.set_text("Select a file to preview it");
    while let Some(c) = ui.preview.facts.first_child() {
        ui.preview.facts.remove(&c);
    }
    clear_media(&ui.preview.media, "image-x-generic-symbolic");
    for b in [&ui.preview.open_btn, &ui.preview.reveal_btn, &ui.preview.keep_btn, &ui.preview.compare_btn] {
        b.set_sensitive(false);
    }
}

fn show_preview(app: &Rc<App>, ui: &Rc<Ui>, g: usize, f: usize) {
    let s = app.state.borrow();
    let Some(r) = s.result.clone() else { return };
    let file = &r.files[f];
    let p = &ui.preview;
    let same = p.current.get() == Some((g, f));
    p.current.set(Some((g, f)));
    p.name.set_text(&file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    unsafe {
        p.open_btn.set_data("path", file.path.to_path_buf());
        p.reveal_btn.set_data("path", file.path.to_path_buf());
    }
    p.open_btn.set_sensitive(true);
    p.reveal_btn.set_sensitive(true);
    p.compare_btn.set_sensitive(true);
    let is_keeper = s.sel.keeper.get(g) == Some(&f);
    p.keep_btn.set_sensitive(!is_keeper && !file.reference);
    p.keep_btn.set_label(if file.reference {
        "Protected: always kept"
    } else if is_keeper {
        "This copy is kept"
    } else {
        "Keep This One"
    });

    let is_cloud = deduper_core::cloud::is_cloud_path(&file.path.to_path_buf());
    if is_cloud {
        p.open_btn.set_sensitive(false);
        p.reveal_btn.set_sensitive(false);
        p.compare_btn.set_sensitive(false);
    }
    if !same {
        p.photo_gen.set(p.photo_gen.get() + 1);
        while let Some(c) = p.media.first_child() {
            p.media.remove(&c);
        }
        if is_cloud {
            clear_media(&p.media, "folder-remote-symbolic");
        }
        match file.category {
            _ if is_cloud => {}
            Category::Photo => {
                // Decoded in the background: reading a large photo (or any photo on a slow or
                // network drive) here would freeze the window.
                clear_media(&p.media, "image-x-generic-symbolic");
                let _ = p.photo_tx.try_send((p.photo_gen.get(), file.path.to_path_buf()));
            }
            Category::Video => {
                // A still frame from FFmpeg instead of GTK's GStreamer player: GTK aborts the whole
                // process when GStreamer's playbin plugin is missing, and a still keeps memory low.
                clear_media(&p.media, "video-x-generic-symbolic");
                let path = file.path.to_path_buf();
                let dur = file.media.duration_s.unwrap_or(0.0);
                let media = p.media.clone();
                let (tx, rx) = async_channel::bounded::<Option<PathBuf>>(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(video_still(&path, dur));
                });
                let ui2 = ui.clone();
                glib::spawn_future_local(async move {
                    if let Ok(Some(img)) = rx.recv().await {
                        if ui2.preview.current.get() != Some((g, f)) {
                            return;
                        }
                        let pic = gtk::Picture::for_filename(&img);
                        pic.set_content_fit(gtk::ContentFit::Contain);
                        pic.set_vexpand(true);
                        pic.set_hexpand(true);
                        pic.set_can_shrink(true);
                        while let Some(c) = media.first_child() {
                            media.remove(&c);
                        }
                        media.append(&pic);
                    }
                });
            }
            c => clear_media(&p.media, category_icon(c)),
        }
    }

    while let Some(c) = p.facts.first_child() {
        p.facts.remove(&c);
    }
    let grp = &r.groups[g];
    let mut facts: Vec<(&str, String)> = vec![
        (
            "Status",
            if file.reference {
                "Protected (never changed)".into()
            } else if is_keeper {
                "Kept".into()
            } else if s.sel.marked[f] {
                "Selected for removal".into()
            } else {
                "Not selected".into()
            },
        ),
        (
            "Match",
            match grp.kind {
                MatchKind::Exact => "Identical content (BLAKE3 verified)".into(),
                MatchKind::Similar => format!("Similar · {}% ({})", grp.score, grp.detector),
            },
        ),
        ("Folder", file.path.parent().map(|p| p.display().to_string()).unwrap_or_default()),
        ("Size", format!("{} ({} bytes)", fmt_size(file.size), file.size)),
        ("Modified", fmt_time_ns(file.mtime_ns)),
    ];
    let m = &file.media;
    if let (Some(w), Some(h)) = (m.width, m.height) {
        if w > 0 {
            facts.push(("Dimensions", format!("{} × {} ({:.1} MP)", w, h, (w as f64 * h as f64) / 1e6)));
        }
    }
    let d = details(file);
    if !d.is_empty() && file.category != Category::Photo {
        facts.push(("Media", d));
    }
    if let Some(t) = &m.taken {
        facts.push(("Taken", t.clone()));
    }
    if let Some(t) = &m.title {
        facts.push(("Title", t.clone()));
    }
    if let Some(a) = &m.artist {
        facts.push((if file.category == Category::Music { "Artist" } else { "Author" }, a.clone()));
    }
    if file.nlink > 1 {
        facts.push(("Hardlinks", format!("{} names share this data", file.nlink)));
    }
    for (k, v) in facts {
        let row = adw::ActionRow::builder().title(k).subtitle(glib::markup_escape_text(&v).as_str()).build();
        row.add_css_class("property");
        row.set_subtitle_selectable(true);
        p.facts.append(&row);
    }
}

/// Mark every file under `remove_dirs` that has a twin elsewhere, making a copy in `keep_dir` the
/// keeper of each affected group where one exists. Returns how many files were selected.
fn select_folder_copies(app: &Rc<App>, keep_dir: &std::path::Path, remove_dirs: &[PathBuf]) -> usize {
    let mut s = app.state.borrow_mut();
    let Some(r) = s.result.clone() else { return 0 };
    let mut n = 0;
    for (gi, g) in r.groups.iter().enumerate() {
        let in_remove = |m: usize| remove_dirs.iter().any(|d| r.files[m].path.starts_with(d));
        if is_excluded(&s, &r, gi) || !g.members.iter().any(|&m| in_remove(m)) {
            continue;
        }
        let k = s.sel.keeper[gi];
        if in_remove(k) {
            if let Some(&nk) = g.members.iter().find(|&&m| r.files[m].path.starts_with(keep_dir)).or_else(|| g.members.iter().find(|&&m| !in_remove(m))) {
                s.sel.keeper[gi] = nk;
                s.sel.marked[nk] = false;
            } else {
                continue;
            }
        }
        let k = s.sel.keeper[gi];
        for &m in &g.members {
            if m != k && in_remove(m) && !r.files[m].reference && !s.sel.marked[m] {
                s.sel.marked[m] = true;
                n += 1;
            }
        }
    }
    n
}

/// Duplicate folders: pick the folder to keep in each group, then select the copies in the others.
fn open_folders(app: &Rc<App>, ui: &Rc<Ui>) {
    let dialog = adw::Dialog::builder().title("Duplicate Folders").content_width(760).content_height(600).build();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    let page = adw::PreferencesPage::new();
    page.set_description("These folders hold the same files (names and layout may differ). Choose the folder to keep in each group; the copies in the others are then selected for the usual review and Fix step.");
    let folders = app.state.borrow().result.as_ref().map(|r| r.folders.clone()).unwrap_or_default();
    for (gi, fg) in folders.iter().enumerate().take(200) {
        let grp = adw::PreferencesGroup::new();
        grp.set_title(&format!("Group {} · {} files · {} each", gi + 1, fg.files, fmt_size(fg.bytes)));
        let mut first: Option<gtk::CheckButton> = None;
        let choice: Rc<Cell<usize>> = Rc::new(Cell::new(0));
        for (di, d) in fg.dirs.iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&home_relative(d)).as_str())
                .subtitle(glib::markup_escape_text(&d.display().to_string()).as_str())
                .build();
            let radio = gtk::CheckButton::new();
            radio.update_property(&[gtk::accessible::Property::Label(&format!("Keep {}", d.display()))]);
            if let Some(f) = &first {
                radio.set_group(Some(f));
            } else {
                radio.set_active(true);
                first = Some(radio.clone());
            }
            {
                let choice = choice.clone();
                radio.connect_toggled(move |r| {
                    if r.is_active() {
                        choice.set(di);
                    }
                });
            }
            row.add_prefix(&radio);
            row.set_activatable_widget(Some(&radio));
            let open_b = gtk::Button::from_icon_name("folder-open-symbolic");
            open_b.add_css_class("flat");
            open_b.set_valign(gtk::Align::Center);
            open_b.set_tooltip_text(Some("Open folder"));
            {
                let d = d.clone();
                open_b.connect_clicked(move |_| open(&d));
            }
            row.add_suffix(&open_b);
            grp.add(&row);
        }
        let btn = gtk::Button::with_label("Select Copies in the Other Folders");
        btn.add_css_class("pill");
        btn.set_halign(gtk::Align::End);
        btn.set_margin_top(6);
        {
            let (app, ui, dirs, choice) = (app.clone(), ui.clone(), fg.dirs.clone(), choice.clone());
            btn.connect_clicked(move |b| {
                let keep = dirs[choice.get()].clone();
                let others: Vec<PathBuf> = dirs.iter().filter(|d| **d != keep).cloned().collect();
                let n = select_folder_copies(&app, &keep, &others);
                ui.refresh_all();
                ui.update_summary(&app);
                app.toast(&format!(
                    "Selected {} files in {} folder{}. Review them, then press Fix Duplicates.",
                    n,
                    others.len(),
                    if others.len() == 1 { "" } else { "s" }
                ));
                b.set_label("Selected");
                b.set_sensitive(false);
            });
        }
        grp.set_header_suffix(Some(&btn));
        page.add(&grp);
    }
    tv.set_content(Some(&page));
    dialog.set_child(Some(&tv));
    dialog.present(Some(&app.window));
}

/// Side-by-side view of every file in a group: picture, status and the facts that tell copies apart.
fn open_compare(app: &Rc<App>, ui: &Rc<Ui>, g: usize) {
    let dialog = adw::Dialog::builder().title("Compare").content_width(1100).content_height(680).build();
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    tv.add_top_bar(&hb);
    let body = gtk::Grid::builder().column_spacing(14).build();
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    let scroll = gtk::ScrolledWindow::builder()
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&body)
        .vexpand(true)
        .build();
    tv.set_content(Some(&scroll));
    dialog.set_child(Some(&tv));
    let render: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    // Decoded photos by file, kept while the dialog is open so choosing a keeper (which redraws
    // the cards) does not decode them again.
    let stills: Rc<RefCell<HashMap<usize, gtk::gdk::Texture>>> = Rc::default();
    let f: Rc<dyn Fn()> = {
        let (app, ui, body, dialog, render, stills) = (app.clone(), ui.clone(), body.clone(), dialog.clone(), render.clone(), stills.clone());
        Rc::new(move || {
            // The focused widget (the Keep button just clicked) is about to go: let go of it
            // first, or GTK looks it up after it is gone.
            dialog.set_focus(None::<&gtk::Widget>);
            while let Some(c) = body.first_child() {
                body.remove(&c);
            }
            let s = app.state.borrow();
            let Some(r) = s.result.clone() else { return };
            let grp = &r.groups[g];
            dialog.set_title(&match grp.kind {
                MatchKind::Exact => format!("Compare · {} identical files", grp.members.len()),
                MatchKind::Similar => format!("Compare · {} similar files ({}% {})", grp.members.len(), grp.score, grp.detector),
            });
            // Values that differ between members are worth highlighting.
            let sizes: HashSet<u64> = grp.members.iter().map(|&m| r.files[m].size).collect();
            let dims: HashSet<(Option<u32>, Option<u32>)> = grp.members.iter().map(|&m| (r.files[m].media.width, r.files[m].media.height)).collect();
            let best_size = grp.members.iter().map(|&m| r.files[m].size).max().unwrap_or(0);
            let mut to_decode = Vec::new();
            for (col, &m) in grp.members.iter().enumerate() {
                let file = &r.files[m];
                let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
                card.set_width_request(300);
                card.add_css_class("card");
                card.add_css_class("compare-card");
                let media = gtk::Box::new(gtk::Orientation::Vertical, 0);
                media.add_css_class("preview-frame");
                media.set_size_request(300, 240);
                match file.category {
                    Category::Photo => match stills.borrow().get(&m) {
                        Some(tex) => media.append(&still_picture(tex)),
                        None => {
                            clear_media(&media, "image-x-generic-symbolic");
                            to_decode.push((m, file.path.to_path_buf(), media.downgrade()));
                        }
                    },
                    Category::Video => {
                        clear_media(&media, "video-x-generic-symbolic");
                        let (path, dur, media2) = (file.path.to_path_buf(), file.media.duration_s.unwrap_or(0.0), media.clone());
                        let (tx, rx) = async_channel::bounded::<Option<PathBuf>>(1);
                        std::thread::spawn(move || {
                            let _ = tx.send_blocking(video_still(&path, dur));
                        });
                        glib::spawn_future_local(async move {
                            if let Ok(Some(img)) = rx.recv().await {
                                let pic = gtk::Picture::for_filename(&img);
                                pic.set_content_fit(gtk::ContentFit::Contain);
                                pic.set_vexpand(true);
                                pic.set_can_shrink(true);
                                while let Some(c) = media2.first_child() {
                                    media2.remove(&c);
                                }
                                media2.append(&pic);
                            }
                        });
                    }
                    c => clear_media(&media, category_icon(c)),
                }
                card.append(&media);
                let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
                inner.set_margin_start(12);
                inner.set_margin_end(12);
                inner.set_margin_bottom(12);
                let is_keeper = s.sel.keeper.get(g) == Some(&m);
                let (badge, cls) = if file.reference {
                    ("PROTECTED", "protected-badge")
                } else if is_keeper {
                    ("KEEP", "keeper-badge")
                } else if s.sel.marked[m] {
                    ("SELECTED FOR REMOVAL", "similar-badge")
                } else {
                    ("NOT SELECTED", "dim-label")
                };
                let b = gtk::Label::new(Some(badge));
                b.add_css_class(cls);
                b.set_xalign(0.0);
                inner.append(&b);
                let name = gtk::Label::new(Some(&file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                name.add_css_class("heading");
                name.set_xalign(0.0);
                name.set_wrap(true);
                name.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                name.set_selectable(true);
                inner.append(&name);
                let mut facts: Vec<(&str, String, bool)> = vec![
                    ("Folder", home_relative(file.path.parent().unwrap_or(&file.path.to_path_buf())), false),
                    ("Size", fmt_size(file.size), sizes.len() > 1 && file.size == best_size),
                    ("Modified", fmt_time_ns(file.mtime_ns), false),
                ];
                if let (Some(w), Some(h)) = (file.media.width, file.media.height) {
                    if w > 0 {
                        let top = dims.len() > 1
                            && grp
                                .members
                                .iter()
                                .all(|&o| (r.files[o].media.width.unwrap_or(0) as u64 * r.files[o].media.height.unwrap_or(0) as u64) <= w as u64 * h as u64);
                        facts.push(("Dimensions", format!("{} × {}", w, h), top));
                    }
                }
                let d = details(file);
                if !d.is_empty() && file.category != Category::Photo {
                    facts.push(("Media", d, false));
                }
                if let Some(t) = &file.media.taken {
                    facts.push(("Taken", t.clone(), false));
                }
                if let Some(t) = &file.media.title {
                    facts.push(("Title", t.clone(), false));
                }
                if let Some(a) = &file.media.artist {
                    facts.push((if file.category == Category::Music { "Artist" } else { "Author" }, a.clone(), false));
                }
                let grid = gtk::Grid::builder().column_spacing(10).row_spacing(3).build();
                for (i, (k, v, hi)) in facts.into_iter().enumerate() {
                    let kl = gtk::Label::new(Some(k));
                    kl.add_css_class("dim-label");
                    kl.set_xalign(0.0);
                    kl.set_valign(gtk::Align::Start);
                    let vl = gtk::Label::new(Some(&v));
                    vl.set_xalign(0.0);
                    vl.set_wrap(true);
                    vl.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                    vl.set_hexpand(true);
                    vl.set_selectable(true);
                    if hi {
                        vl.add_css_class("keeper-badge");
                        vl.set_tooltip_text(Some("Best in this group"));
                    }
                    grid.attach(&kl, 0, i as i32, 1, 1);
                    grid.attach(&vl, 1, i as i32, 1, 1);
                }
                inner.append(&grid);
                let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
                spacer.set_vexpand(true);
                inner.append(&spacer);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.set_homogeneous(true);
                let open_b = gtk::Button::with_label("Open");
                {
                    let p = file.path.to_path_buf();
                    open_b.connect_clicked(move |_| open(&p));
                }
                let keep_b = gtk::Button::with_label(if file.reference {
                    "Protected"
                } else if is_keeper {
                    "Kept"
                } else {
                    "Keep This One"
                });
                keep_b.set_sensitive(!is_keeper && !file.reference);
                if !is_keeper && !file.reference {
                    keep_b.add_css_class("suggested-action");
                }
                {
                    let (app, ui, render) = (app.clone(), ui.clone(), render.clone());
                    keep_b.connect_clicked(move |_| {
                        {
                            let mut s = app.state.borrow_mut();
                            let Some(r) = s.result.clone() else { return };
                            let remark = r.groups[g].members.iter().any(|&k| s.sel.marked[k]);
                            set_keeper(&r, &mut s.sel, g, m, remark);
                        }
                        ui.refresh_group(g);
                        ui.update_summary(&app);
                        show_preview(&app, &ui, g, m);
                        let render = render.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = render.borrow().as_ref() {
                                f();
                            }
                        });
                    });
                }
                row.append(&open_b);
                row.append(&keep_b);
                inner.append(&row);
                card.append(&inner);
                body.attach(&card, col as i32, 0, 1, 1);
            }
            if !to_decode.is_empty() {
                decode_stills(to_decode, stills.clone());
            }
        })
    };
    *render.borrow_mut() = Some(f.clone());
    f();
    dialog.present(Some(&app.window));
}

/// A compare card's picture.
fn still_picture(tex: &gtk::gdk::Texture) -> gtk::Picture {
    let pic = gtk::Picture::for_paintable(tex);
    pic.set_content_fit(gtk::ContentFit::Contain);
    pic.set_vexpand(true);
    pic.set_can_shrink(true);
    pic
}

/// Decode the compare dialog's photos away from the window's thread, one at a time, and put
/// each into its card and into `stills`. Stops once the cards are gone (the dialog closed).
fn decode_stills(jobs: Vec<(usize, PathBuf, glib::WeakRef<gtk::Box>)>, stills: Rc<RefCell<HashMap<usize, gtk::gdk::Texture>>>) {
    const PX: u32 = 900;
    let paths: Vec<PathBuf> = jobs.iter().map(|j| j.1.clone()).collect();
    let (tx, rx) = async_channel::bounded::<(usize, Option<(u32, u32, Vec<u8>)>)>(1);
    std::thread::spawn(move || {
        for (i, path) in paths.iter().enumerate() {
            let px = deduper_core::similar::photo::decode_small(path, PX, |img, _| img.thumbnail(PX, PX).to_rgba8())
                .ok()
                .map(|(t, _)| (t.width(), t.height(), t.into_raw()));
            if tx.send_blocking((i, px)).is_err() {
                break;
            }
        }
    });
    glib::spawn_future_local(async move {
        while let Ok((i, px)) = rx.recv().await {
            let (m, _, media) = &jobs[i];
            let media = media.upgrade();
            match px {
                Some((w, h, rgba)) => {
                    let tex: gtk::gdk::Texture =
                        gtk::gdk::MemoryTexture::new(w as i32, h as i32, gtk::gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(rgba), w as usize * 4)
                            .upcast();
                    if let Some(media) = &media {
                        while let Some(c) = media.first_child() {
                            media.remove(&c);
                        }
                        media.append(&still_picture(&tex));
                    }
                    stills.borrow_mut().insert(*m, tex);
                }
                None => {
                    if let Some(media) = &media {
                        clear_media(media, "image-missing-symbolic");
                    }
                }
            }
            if jobs.iter().all(|j| j.2.upgrade().is_none()) {
                break;
            }
        }
    });
}

/// Everything the confirmation needs, worked out away from the UI thread.
struct Prepared {
    plan: Plan,
    /// For a permanent delete: the same files moved to the staging folder first (15 s undo).
    staged: Option<Plan>,
    /// (mount point, free bytes, bytes this plan touches there)
    drives: Vec<(PathBuf, u64, u64)>,
}

fn prepare(r: &ScanResult, sel: &Selection, action: Action) -> Result<Prepared, String> {
    let plan = build_plan(r, sel, action, false)?;
    let staged = if plan.action == Action::Delete && !plan.ops.is_empty() {
        build_plan(r, sel, Action::MoveTo(deduper_core::paths::staging_dir()), false).ok().filter(|p| p.ops.len() == plan.ops.len()).map(|mut p| {
            // Keep only the files the delete plan approved.
            let ok: HashSet<usize> = plan.ops.iter().map(|o| o.file).collect();
            p.ops.retain(|o| ok.contains(&o.file));
            p
        })
    } else {
        None
    };
    // Free space per drive, from the device ids the scan recorded (one look-up per drive).
    let mut drives: Vec<(u64, PathBuf, u64)> = Vec::new();
    if !deduper_core::cloud::is_cloud_plan(&plan) {
        for op in &plan.ops {
            let dev = r.files[op.file].dev;
            match drives.iter_mut().find(|d| d.0 == dev) {
                Some(d) => d.2 += op.size,
                None => drives.push((dev, deduper_core::paths::mount_root(&op.src), op.size)),
            }
        }
    }
    let drives = drives.into_iter().filter_map(|(_, root, bytes)| deduper_core::paths::free_space(&root).map(|(free, _)| (root, free, bytes))).collect();
    Ok(Prepared { plan, staged, drives })
}

/// The Fix button: checks and plans in a worker thread (thousands of files on a slow or network
/// drive would otherwise freeze the window), then asks for confirmation.
fn confirm_fix(app: &Rc<App>, ui: &Rc<Ui>) {
    let action = app.action();
    // A shared reference, not a copy: the results hold every scanned file, and a copy of a large
    // scan costs hundreds of megabytes.
    let (r, sel) = {
        let s = app.state.borrow();
        let Some(r) = &s.result else { return };
        (r.clone(), s.sel.clone())
    };
    ui.fix_btn.set_sensitive(false);
    ui.busy.set_visible(true);
    ui.busy.start();
    ui.summary.set_text("Checking the selected files…");
    let (tx, rx) = async_channel::bounded::<Result<Prepared, String>>(1);
    std::thread::spawn(move || {
        let prepared = prepare(&r, &sel, action);
        // Let go before answering, so the results can later be updated in place without a copy.
        drop(r);
        let _ = tx.send_blocking(prepared);
    });
    let (app, ui) = (app.clone(), ui.clone());
    glib::spawn_future_local(async move {
        let Ok(res) = rx.recv().await else { return };
        ui.busy.stop();
        ui.busy.set_visible(false);
        ui.update_summary(&app);
        match res {
            Ok(p) => show_confirm(&app, &ui, p),
            Err(e) => {
                let d = adw::AlertDialog::new(Some("Can't do that safely"), Some(&e));
                d.add_response("ok", "OK");
                d.present(Some(&app.window));
            }
        }
    });
}

fn show_confirm(app: &Rc<App>, ui: &Rc<Ui>, prepared: Prepared) {
    let Prepared { plan, staged, drives } = prepared;
    if plan.ops.is_empty() {
        app.toast("Nothing to do: select the copies you want removed.");
        return;
    }
    let cloud_plan = deduper_core::cloud::is_cloud_plan(&plan);
    let (where_, undo_note) = match &plan.action {
        Action::MoveTo(_) if cloud_plan => (
            format!(
                "They will be moved on the server to {}, keeping their folder layout. Nothing is downloaded.",
                plan.dest_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ),
            "You can undo this from History.",
        ),
        Action::MoveTo(d) if plan.dest_roots.len() > 1 => (
            format!(
                "Each file is moved to a dupes-found folder on its own drive ({}), so nothing is copied between drives. Original folder layout is kept.",
                plan.dest_roots.iter().map(|p| home_relative(p)).collect::<Vec<_>>().join(", ")
            ),
            "You can undo this from History.",
        ),
        Action::MoveTo(d) => (format!("They will be moved to {}, keeping their original folder layout.", d.join(&plan.batch).display()), "You can undo this from History."),
        Action::Trash => ("They will be moved to the Trash.".to_string(), "You can undo this from History or restore from the Trash."),
        Action::Delete => ("They will be deleted permanently after a byte-for-byte check against the copy that stays.".to_string(), "You have 15 seconds to undo; after that it is final."),
        Action::Hardlink => ("Each will be replaced by a hardlink to the copy that stays, freeing the space while keeping every path working.".to_string(), "You can undo this from History."),
        Action::Symlink => ("Each will be replaced by a symlink to the copy that stays.".to_string(), "You can undo this from History."),
        Action::Reflink => (
            "Each will be replaced by a copy-on-write clone of the copy that stays: still a separate file you can edit, but sharing the same disk blocks. Needs btrfs, XFS or bcachefs.".to_string(),
            "You can undo this from History.",
        ),
    };
    let body = format!("{} {} Every file is re-checked just before it is touched; anything that changed since the scan is skipped.", where_, undo_note);
    let d = adw::AlertDialog::new(Some(&format!("{}?", plan.summary())), Some(&body));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    for op in plan.ops.iter().take(8) {
        let l = gtk::Label::new(Some(&home_relative(&op.src)));
        l.set_xalign(0.0);
        l.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        l.add_css_class("caption");
        list.append(&l);
    }
    if plan.ops.len() > 8 {
        let l = gtk::Label::new(Some(&format!("…and {} more", plan.ops.len() - 8)));
        l.set_xalign(0.0);
        l.add_css_class("dim-label");
        l.add_css_class("caption");
        list.append(&l);
    }
    let needs_typing = plan.action == Action::Delete && (plan.ops.len() > 100 || plan.bytes > 10_000_000_000);
    let entry = gtk::Entry::new();
    if needs_typing {
        let l = gtk::Label::new(Some("Type DELETE to confirm"));
        l.set_xalign(0.0);
        l.set_margin_top(8);
        list.append(&l);
        list.append(&entry);
    }
    // Free space on each affected drive, and what this action does to it.
    for (i, (root, free, bytes)) in drives.iter().enumerate() {
        {
            let free = *free;
            let effect = match plan.action {
                Action::MoveTo(_) => "space comes back when dupes-found is emptied".to_string(),
                Action::Trash => "space comes back when the Trash is emptied".to_string(),
                _ => format!("about {} more", fmt_size(*bytes)),
            };
            let l = gtk::Label::new(Some(&format!("{}: {} free now · {}", root.display(), fmt_size(free), effect)));
            l.set_xalign(0.0);
            l.set_wrap(true);
            l.add_css_class("caption");
            l.add_css_class("dim-label");
            if list.first_child().is_some() && i == 0 {
                l.set_margin_top(8);
            }
            list.append(&l);
        }
    }
    for w in &plan.warnings {
        let l = gtk::Label::new(Some(&format!("⚠ {}", w)));
        l.set_xalign(0.0);
        l.set_wrap(true);
        l.set_max_width_chars(60);
        l.add_css_class("caption");
        l.set_margin_top(6);
        list.append(&l);
    }
    d.set_extra_child(Some(&list));
    d.add_response("cancel", "Cancel");
    d.add_response("go", plan.action.verb());
    d.set_response_appearance("go", if plan.action == Action::Delete { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested });
    d.set_default_response(Some("cancel"));
    d.set_close_response("cancel");
    if needs_typing {
        d.set_response_enabled("go", false);
        let d2 = d.clone();
        entry.connect_changed(move |e| d2.set_response_enabled("go", e.text() == "DELETE"));
    }
    let app2 = app.clone();
    let ui2 = ui.clone();
    d.connect_response(None, move |_, resp| {
        if resp != "go" {
            return;
        }
        if plan.action == Action::Delete {
            // Stage first (an atomic move to a hidden folder), delete for good after 15 seconds.
            match &staged {
                Some(p) => run_plan_inner(&app2, &ui2, p.clone(), true),
                None => run_plan(&app2, &ui2, plan.clone()),
            }
        } else {
            run_plan(&app2, &ui2, plan.clone());
        }
    });
    d.present(Some(&app.window));
    if needs_typing {
        entry.grab_focus();
    }
}

fn run_plan(app: &Rc<App>, ui: &Rc<Ui>, plan: Plan) {
    run_plan_inner(app, ui, plan, false)
}

/// `staged_delete`: the plan moves files to the staging folder; they are deleted for good when the
/// toast closes without Undo.
fn run_plan_inner(app: &Rc<App>, ui: &Rc<Ui>, plan: Plan, staged_delete: bool) {
    ui.fix_btn.set_sensitive(false);
    ui.busy.set_visible(true);
    ui.busy.start();
    ui.summary.set_text("Working…");
    let cancel = Arc::new(AtomicBool::new(false));
    *ui.run_cancel.borrow_mut() = Some(cancel.clone());
    ui.stop_btn.set_label("Stop");
    ui.stop_btn.set_sensitive(true);
    ui.stop_btn.set_visible(true);
    let (tx, rx) = async_channel::bounded::<Result<exec::ExecReport, String>>(1);
    let (ptx, prx) = async_channel::bounded::<(usize, usize)>(16);
    let plan2 = plan.clone();
    std::thread::spawn(move || {
        let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| {
            let rep = exec::execute(&plan2, &mut j, &cancel, &|d, t| {
                let _ = ptx.try_send((d, t));
            })
            .map_err(|e| e.to_string())?;
            if staged_delete {
                j.mark_staged(rep.batch_id).map_err(|e| e.to_string())?;
            }
            Ok(rep)
        });
        let _ = tx.send_blocking(r);
    });
    {
        let summary = ui.summary.clone();
        glib::spawn_future_local(async move {
            while let Ok((d, t)) = prx.recv().await {
                summary.set_text(&format!("Working… {} of {}", d, t));
            }
        });
    }
    let app = app.clone();
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let res = rx.recv().await;
        ui.run_cancel.borrow_mut().take();
        ui.stop_btn.set_visible(false);
        let Ok(res) = res else { return };
        ui.busy.stop();
        ui.busy.set_visible(false);
        match res {
            Err(e) => {
                let d = adw::AlertDialog::new(Some("Nothing was changed"), Some(&format!("The action could not start: {}", e)));
                d.add_response("ok", "OK");
                d.present(Some(&app.window));
                ui.update_summary(&app);
            }
            Ok(rep) => {
                let not_done: HashSet<PathBuf> = rep.skipped.iter().chain(rep.failed.iter()).map(|(p, _)| p.clone()).collect();
                // Operations past `reached` were never attempted (the run was stopped).
                let done_files: HashSet<usize> = plan.ops.iter().take(rep.reached).filter(|o| !not_done.contains(&o.src)).map(|o| o.file).collect();
                // Drop acted-on files from the results, in place: nothing else holds the results
                // now, so no copy of the whole scan is made. Undo keeps only the old groups.
                {
                    let mut st = app.state.borrow_mut();
                    let s = &mut *st;
                    if let Some(arc) = s.result.as_mut() {
                        let r = Arc::make_mut(arc);
                        let old_groups = r.groups.clone();
                        let old_folders = r.folders.clone();
                        let old_sel = s.sel.clone();
                        // Keep selection aligned with the surviving groups.
                        let mut keepers = Vec::new();
                        let mut new_groups = Vec::new();
                        for (gi, mut g) in std::mem::take(&mut r.groups).into_iter().enumerate() {
                            let keep: Vec<(usize, u32)> =
                                g.members.iter().zip(g.exact_sets.iter()).filter(|(m, _)| !done_files.contains(m)).map(|(m, e)| (*m, *e)).collect();
                            g.members = keep.iter().map(|x| x.0).collect();
                            g.exact_sets = keep.iter().map(|x| x.1).collect();
                            if g.members.len() >= 2 {
                                keepers.push(s.sel.keeper[gi]);
                                new_groups.push(g);
                            }
                        }
                        for (i, g) in new_groups.iter_mut().enumerate() {
                            g.id = i;
                        }
                        r.groups = new_groups;
                        for &f in &done_files {
                            s.sel.marked[f] = false;
                        }
                        s.sel.keeper = keepers;
                        r.forget_changed_folders(done_files.iter().copied());
                        *ui.snapshot.borrow_mut() =
                            Some(Snapshot { batch: rep.batch_id, result: Arc::downgrade(arc), groups: old_groups, folders: old_folders, sel: old_sel });
                    }
                }
                ui.rebuild(&app);
                clear_preview(&ui);
                let verb = match plan.action {
                    _ if staged_delete => "Deleted",
                    Action::MoveTo(_) => "Moved",
                    Action::Trash => "Moved to Trash",
                    Action::Delete => "Deleted",
                    Action::Hardlink | Action::Symlink => "Linked",
                    Action::Reflink => "Cloned",
                };
                let msg = if rep.cancelled {
                    format!("Stopped: {} {} of {} files · {} freed", verb.to_lowercase(), rep.done, plan.ops.len(), fmt_size(rep.bytes))
                } else {
                    format!("{} {} files · {} freed", verb, rep.done, fmt_size(rep.bytes))
                };
                let toast = adw::Toast::new(&msg);
                toast.set_timeout(if staged_delete { 15 } else { 30 });
                if staged_delete {
                    // The delete becomes final after 15 seconds (our own timer: toast timeouts pause
                    // while the window is in the background) or when the toast is closed, unless
                    // Undo was pressed.
                    let batch = rep.batch_id;
                    let settled = Rc::new(std::cell::Cell::new(false));
                    let (app2, ui2, s2) = (app.clone(), ui.clone(), settled.clone());
                    toast.set_timeout(0);
                    toast.set_button_label(Some("Undo"));
                    toast.connect_button_clicked(move |_| {
                        if !s2.replace(true) {
                            undo_batch(&app2, &ui2, batch);
                        }
                    });
                    let (app3, s3) = (app.clone(), settled.clone());
                    toast.connect_dismissed(move |_| {
                        if !s3.replace(true) {
                            finish_staged(&app3, batch);
                        }
                    });
                    let t2 = toast.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_secs(15), move || {
                        t2.dismiss();
                    });
                } else if plan.action != Action::Delete && rep.done > 0 {
                    toast.set_button_label(Some("Undo"));
                    let app2 = app.clone();
                    let ui2 = ui.clone();
                    let batch = rep.batch_id;
                    toast.connect_button_clicked(move |_| undo_batch(&app2, &ui2, batch));
                }
                app.toasts.add_toast(toast);
                if !rep.skipped.is_empty() || !rep.failed.is_empty() {
                    let mut lines: Vec<String> =
                        rep.skipped.iter().chain(rep.failed.iter()).take(12).map(|(p, why)| format!("• {}: {}", home_relative(p), why)).collect();
                    let extra = rep.skipped.len() + rep.failed.len();
                    if extra > 12 {
                        lines.push(format!("…and {} more", extra - 12));
                    }
                    let d = adw::AlertDialog::new(Some(&format!("{} files were left in place", extra)), Some(&lines.join("\n")));
                    d.add_response("ok", "OK");
                    d.present(Some(&app.window));
                }
            }
        }
    });
}

/// Make a staged delete final (also used at startup for deletes left staged by a closed app).
pub fn finish_staged(app: &Rc<App>, batch: i64) {
    let (tx, rx) = async_channel::bounded::<Result<(usize, u64, Vec<(PathBuf, String)>), String>>(1);
    std::thread::spawn(move || {
        let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| j.finish_staged(batch).map_err(|e| e.to_string()));
        let _ = tx.send_blocking(r);
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        match rx.recv().await {
            Ok(Ok((_, _, kept))) if !kept.is_empty() => app.toast(&format!(
                "{} files were not deleted because the kept copy changed; they are in {}.",
                kept.len(),
                home_relative(&deduper_core::paths::staging_dir())
            )),
            Ok(Err(e)) => app.toast(&format!("Could not finish the delete: {}", e)),
            _ => {}
        }
        if let Some(f) = app.hooks.history_refresh.get() {
            f();
        }
    });
}

/// Finish deletes that were still in their undo window when the app last closed.
pub fn finish_pending_deletes(app: &Rc<App>) {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(Journal::open_default().map(|j| j.staged_batches()).unwrap_or_default());
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        for id in rx.recv().await.unwrap_or_default() {
            finish_staged(&app, id);
        }
    });
}

fn undo_batch(app: &Rc<App>, ui: &Rc<Ui>, batch: i64) {
    let (tx, rx) = async_channel::bounded::<Result<exec::UndoReport, String>>(1);
    std::thread::spawn(move || {
        let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| exec::undo(&mut j, batch).map_err(|e| e.to_string()));
        let _ = tx.send_blocking(r);
    });
    let app = app.clone();
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let Ok(res) = rx.recv().await else { return };
        match res {
            Ok(rep) => {
                let snap = ui.snapshot.borrow_mut().take();
                if let Some(Snapshot { batch: id, result: weak, groups, folders, sel }) = snap {
                    if id == batch && rep.skipped.is_empty() {
                        let mut st = app.state.borrow_mut();
                        let s = &mut *st;
                        // Only onto the same results (not a scan or review opened since).
                        if let Some(arc) = s.result.as_mut() {
                            if weak.upgrade().is_some_and(|w| Arc::ptr_eq(&w, arc)) {
                                drop(weak);
                                let r = Arc::make_mut(arc);
                                r.groups = groups;
                                r.folders = folders;
                                s.sel = sel;
                            }
                        }
                    }
                }
                ui.rebuild(&app);
                if rep.skipped.is_empty() {
                    app.toast(&format!("Restored {} files", rep.restored));
                } else {
                    let lines: Vec<String> = rep.skipped.iter().take(12).map(|(p, w)| format!("• {}: {}", home_relative(p), w)).collect();
                    let d = adw::AlertDialog::new(
                        Some(&format!("Restored {} files; {} could not be restored", rep.restored, rep.skipped.len())),
                        Some(&lines.join("\n")),
                    );
                    d.add_response("ok", "OK");
                    d.present(Some(&app.window));
                }
                if let Some(f) = app.hooks.history_refresh.get() {
                    f();
                }
            }
            Err(e) => app.toast(&format!("Undo failed: {}", e)),
        }
    });
}

pub fn build_history(app: &Rc<App>) -> gtk::Widget {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(32);
    page.set_margin_end(32);
    let t = gtk::Label::new(Some("History"));
    t.set_xalign(0.0);
    t.add_css_class("step-title");
    let sub = gtk::Label::new(Some("Every clean-up is journalled. Moves, Trash and link replacements can be undone; permanent deletes cannot."));
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.add_css_class("step-sub");
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    // Reviews saved for later.
    let saved_title = gtk::Label::new(Some("Saved for later"));
    saved_title.set_xalign(0.0);
    saved_title.add_css_class("heading");
    saved_title.set_margin_top(6);
    let saved_list = gtk::ListBox::new();
    saved_list.add_css_class("boxed-list");
    saved_list.set_selection_mode(gtk::SelectionMode::None);
    let done_title = gtk::Label::new(Some("Clean-ups"));
    done_title.set_xalign(0.0);
    done_title.add_css_class("heading");
    done_title.set_margin_top(6);
    page.append(&t);
    page.append(&sub);
    page.append(&saved_title);
    page.append(&saved_list);
    page.append(&done_title);
    page.append(&list);

    let dummy_ui: Rc<RefCell<Option<Rc<Ui>>>> = Rc::new(RefCell::new(None));
    let fill = {
        let app = app.clone();
        let list = list.clone();
        let _ = dummy_ui;
        move |saved: Vec<deduper_core::saved::SavedInfo>, batches: Vec<exec::BatchInfo>| {
            while let Some(c) = saved_list.first_child() {
                saved_list.remove(&c);
            }
            saved_title.set_visible(!saved.is_empty());
            saved_list.set_visible(!saved.is_empty());
            for sv in saved {
                let subtitle = format!(
                    "Saved {} · {} groups · {} files selected ({}) · {} can be freed",
                    fmt_time_s(sv.saved_at),
                    sv.groups,
                    sv.selected,
                    fmt_size(sv.selected_bytes),
                    fmt_size(sv.reclaimable)
                );
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&sv.title).as_str())
                    .subtitle(glib::markup_escape_text(&subtitle).as_str())
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name("bookmark-new-symbolic"));
                let open_b = gtk::Button::with_label("Open");
                open_b.add_css_class("suggested-action");
                open_b.set_valign(gtk::Align::Center);
                {
                    let app = app.clone();
                    let p = sv.path.to_path_buf();
                    open_b.connect_clicked(move |b| open_saved(&app, p.clone(), Some(b)));
                }
                let del = gtk::Button::from_icon_name("user-trash-symbolic");
                del.add_css_class("flat");
                del.set_valign(gtk::Align::Center);
                del.set_tooltip_text(Some("Forget this saved review (your files are not touched)"));
                del.update_property(&[gtk::accessible::Property::Label(&format!("Forget {}", sv.title))]);
                {
                    let app = app.clone();
                    let p = sv.path.to_path_buf();
                    del.connect_clicked(move |_| {
                        let _ = std::fs::remove_file(&p);
                        if app.state.borrow().saved_from.as_ref() == Some(&p) {
                            app.state.borrow_mut().saved_from = None;
                        }
                        let app2 = app.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = app2.hooks.history_refresh.get() {
                                f();
                            }
                        });
                    });
                }
                row.add_suffix(&open_b);
                row.add_suffix(&del);
                saved_list.append(&row);
            }
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            if batches.is_empty() {
                let row = adw::ActionRow::builder().title("Nothing yet").subtitle("Clean-ups you run will appear here.").build();
                list.append(&row);
            }
            for b in batches {
                let verb = match b.action.as_str() {
                    _ if b.state == "staged" => "Deleting permanently",
                    "move" => "Moved",
                    "trash" => "Moved to Trash",
                    "delete" => "Deleted permanently",
                    "hardlink" => "Replaced with hardlinks",
                    "symlink" => "Replaced with symlinks",
                    "reflink" => "Replaced with copy-on-write clones",
                    "cloud-move" => "Moved on the cloud drive",
                    x => x,
                };
                let title = format!("{} {} files · {}", verb, b.ops_done, fmt_size(b.bytes as u64));
                let mut subtitle = format!("{} · {}", fmt_time_s(b.created), b.state);
                if !b.dirs.is_empty() {
                    let dirs: Vec<String> = b.dirs.iter().map(|d| home_relative(std::path::Path::new(d))).collect();
                    subtitle.push_str(&format!(" · {}", dirs.join(", ")));
                }
                let row = adw::ActionRow::builder().title(title).subtitle(glib::markup_escape_text(&subtitle).as_str()).build();
                row.add_prefix(&gtk::Image::from_icon_name(match b.action.as_str() {
                    "move" => "folder-symbolic",
                    "cloud-move" => "folder-remote-symbolic",
                    "trash" => "user-trash-symbolic",
                    "delete" => "edit-delete-symbolic",
                    _ => "insert-link-symbolic",
                }));
                if let Some(d) = b.dest.clone().filter(|d| !deduper_core::cloud::is_cloud_path(std::path::Path::new(d))) {
                    let open_b = gtk::Button::from_icon_name("folder-open-symbolic");
                    open_b.add_css_class("flat");
                    open_b.set_valign(gtk::Align::Center);
                    open_b.set_tooltip_text(Some("Open the dupes-found folder"));
                    open_b.connect_clicked(move |_| open(std::path::Path::new(&d)));
                    row.add_suffix(&open_b);
                }
                let undoable = b.action != "delete"
                    && matches!(b.state.as_str(), "done" | "partial" | "interrupted" | "partially undone" | "partially emptied")
                    && b.ops_done > 0;
                if undoable {
                    let u = gtk::Button::with_label("Undo");
                    u.set_valign(gtk::Align::Center);
                    let app2 = app.clone();
                    let id = b.id;
                    u.connect_clicked(move |btn| {
                        btn.set_sensitive(false);
                        let (tx, rx) = async_channel::bounded::<Result<exec::UndoReport, String>>(1);
                        std::thread::spawn(move || {
                            let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| exec::undo(&mut j, id).map_err(|e| e.to_string()));
                            let _ = tx.send_blocking(r);
                        });
                        let app3 = app2.clone();
                        glib::spawn_future_local(async move {
                            if let Ok(res) = rx.recv().await {
                                match res {
                                    Ok(rep) if rep.skipped.is_empty() => {
                                        app3.toast(&format!("Restored {} files. Scan again to see them in results.", rep.restored))
                                    }
                                    Ok(rep) => app3.toast(&format!(
                                        "Restored {}; {} could not be restored (a file is already at the original path, or it was removed).",
                                        rep.restored,
                                        rep.skipped.len()
                                    )),
                                    Err(e) => app3.toast(&format!("Undo failed: {}", e)),
                                }
                                if let Some(f) = app3.hooks.history_refresh.get() {
                                    f();
                                }
                            }
                        });
                    });
                    row.add_suffix(&u);
                }
                list.append(&row);
            }
        }
    };
    // Saved reviews and the journal are read off the window's thread (a large review on a slow
    // disk takes a while); only the newest reading is shown.
    let fill = Rc::new(fill);
    let generation = Rc::new(Cell::new(0u64));
    let refresh = move || {
        let n = generation.get() + 1;
        generation.set(n);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let saved = deduper_core::saved::list();
            let batches = Journal::open_default().map(|j| j.batches(100)).unwrap_or_default();
            let _ = tx.send_blocking((saved, batches));
        });
        let (fill, generation) = (fill.clone(), generation.clone());
        glib::spawn_future_local(async move {
            if let Ok((saved, batches)) = rx.recv().await {
                if generation.get() == n {
                    fill(saved, batches);
                }
            }
        });
    };
    refresh();
    let _ = app.hooks.history_refresh.set(Box::new(refresh));
    let clamp = adw::Clamp::builder().maximum_size(860).child(&page).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build().upcast()
}

/// Extract one frame at 10% of the video into the thumbnail cache. None when FFmpeg is missing.
fn video_still(path: &std::path::Path, duration: f32) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let ffmpeg = deduper_core::similar::tools::ffmpeg()?;
    let dir = deduper_core::paths::cache_db()?.parent()?.join("thumbs");
    std::fs::create_dir_all(&dir).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    std::fs::metadata(path).ok()?.modified().ok()?.hash(&mut h);
    let out = dir.join(format!("{:016x}.jpg", h.finish()));
    if out.exists() {
        return Some(out);
    }
    let ok = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin", "-y", "-threads", "1", "-ss", &format!("{:.2}", duration * 0.1), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "scale=480:-2"])
        .arg(&out)
        .status()
        .ok()?
        .success();
    ok.then_some(out)
}

fn snooze_file() -> Option<PathBuf> {
    deduper_core::paths::config_dir().map(|d| d.join("gui.json"))
}

fn snoozed_until() -> i64 {
    snooze_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.split("\"empty_snooze_until\":").nth(1).map(|r| r.trim_matches(|c: char| !c.is_ascii_digit()).to_string()))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn snooze(days: i64) {
    if let Some(p) = snooze_file() {
        let until = glib::DateTime::now_utc().map(|d| d.to_unix()).unwrap_or(0) + days * 86400;
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, format!("{{\"empty_snooze_until\": {}}}\n", until));
    }
}

/// At startup: offer to empty moved duplicates that have sat in dupes-found past the threshold.
pub fn maybe_prompt_empty(app: &Rc<App>) {
    let now = glib::DateTime::now_utc().map(|d| d.to_unix()).unwrap_or(0);
    if snoozed_until() > now {
        return;
    }
    let days = deduper_core::paths::stale_days();
    // Off the window's thread: this looks at every moved file, maybe on a network share.
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(Journal::open_default().map(|j| j.stale_batches(days)).unwrap_or_default());
    });
    let app = app.clone();
    glib::spawn_future_local(async move {
        if let Ok(stale) = rx.recv().await {
            if !stale.is_empty() {
                prompt_empty(&app, stale, days);
            }
        }
    });
}

fn prompt_empty(app: &Rc<App>, stale: Vec<exec::StaleBatch>, days: i64) {
    let files: usize = stale.iter().map(|s| s.files).sum();
    let bytes: u64 = stale.iter().map(|s| s.bytes).sum();
    let d = adw::AlertDialog::new(
        Some("Empty old duplicates?"),
        Some(&format!(
            "{} duplicate files ({}) moved more than {} days ago are still in dupes-found. The copies you kept are not affected. Emptying deletes these duplicates permanently, and only while the kept copy is still there.",
            files,
            fmt_size(bytes),
            days
        )),
    );
    d.add_response("later", "Remind Me Later");
    d.add_response("show", "Show Folder");
    d.add_response("empty", &format!("Empty {}", fmt_size(bytes)));
    d.set_response_appearance("empty", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("later"));
    d.set_close_response("later");
    let first_dir = stale.iter().flat_map(|s| s.info.dirs.first().cloned()).next();
    let ids: Vec<i64> = stale.iter().map(|s| s.info.id).collect();
    let app2 = app.clone();
    d.connect_response(None, move |_, resp| match resp {
        "empty" => {
            let ids = ids.clone();
            let (tx, rx) = async_channel::bounded::<Result<(usize, u64, usize), String>>(1);
            std::thread::spawn(move || {
                let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| {
                    let (mut n, mut b, mut kept) = (0, 0, 0);
                    for id in ids {
                        let (dn, db, k) = j.empty_batch(id).map_err(|e| e.to_string())?;
                        n += dn;
                        b += db;
                        kept += k.len();
                    }
                    Ok((n, b, kept))
                });
                let _ = tx.send_blocking(r);
            });
            let app3 = app2.clone();
            glib::spawn_future_local(async move {
                if let Ok(r) = rx.recv().await {
                    match r {
                        Ok((n, b, 0)) => app3.toast(&format!("Emptied {} old duplicates · {} freed", n, fmt_size(b))),
                        Ok((n, b, k)) => app3.toast(&format!("Emptied {} old duplicates ({} freed); kept {} whose original changed", n, fmt_size(b), k)),
                        Err(e) => app3.toast(&format!("Could not empty dupes-found: {}", e)),
                    }
                    if let Some(f) = app3.hooks.history_refresh.get() {
                        f();
                    }
                }
            });
        }
        "show" => {
            if let Some(dir) = &first_dir {
                open(std::path::Path::new(dir));
            }
            snooze(1);
        }
        _ => snooze(7),
    });
    d.present(Some(&app.window));
}
