//! Step 1 (choose folders and options) and step 2 (scanning).
use crate::state::{App, ScanMode};
use crate::util::home_relative;
use adw::prelude::*;
use deduper_core::{fmt_size, Stage};
use gtk::{gio, glib};
use std::rc::Rc;

fn step_header(step: &str, title: &str, sub: &gtk::Label) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let s = gtk::Label::new(Some(step));
    s.set_xalign(0.0);
    s.add_css_class("caption-heading");
    s.add_css_class("accent");
    let t = gtk::Label::new(Some(title));
    t.set_xalign(0.0);
    t.add_css_class("step-title");
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.add_css_class("step-sub");
    b.append(&s);
    b.append(&t);
    b.append(sub);
    b
}

pub fn build(app: &Rc<App>) -> gtk::Widget {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 18);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(32);
    page.set_margin_end(32);

    let sub = gtk::Label::new(None);
    let title_box = step_header("STEP 1 OF 3", "Choose what to scan", &sub);
    page.append(&title_box);

    // Folders.
    let folders = adw::PreferencesGroup::new();
    folders.set_title("Folders to scan");
    folders.set_description(Some("Protected folders are compared against but never changed. Use them for your main library."));
    let add_btn = gtk::Button::with_label("Add Folder…");
    add_btn.add_css_class("flat");
    add_btn.set_icon_name("folder-new-symbolic");
    let add_content = adw::ButtonContent::builder().icon_name("list-add-symbolic").label("Add Folder…").build();
    add_btn.set_child(Some(&add_content));
    folders.set_header_suffix(Some(&add_btn));
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    folders.add(&list);

    let refresh: Rc<dyn Fn()> = {
        let app = app.clone();
        let list = list.clone();
        Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            let roots = app.state.borrow().roots.clone();
            if roots.is_empty() {
                let row = adw::ActionRow::builder().title("No folders yet").subtitle("Add the folders where duplicates might be, like Pictures or Downloads.").build();
                row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
                list.append(&row);
            }
            for (i, r) in roots.iter().enumerate() {
                let row = adw::ActionRow::builder().title(home_relative(&r.path)).subtitle(r.path.display().to_string()).build();
                row.set_subtitle_lines(1);
                row.add_prefix(&gtk::Image::from_icon_name(if r.reference { "channel-secure-symbolic" } else { "folder-symbolic" }));
                let protect_lbl = gtk::Label::new(Some("Protected"));
                protect_lbl.add_css_class("dim-label");
                let sw = gtk::Switch::new();
                sw.set_valign(gtk::Align::Center);
                sw.set_active(r.reference);
                sw.set_tooltip_text(Some("Protected: never move or delete files from this folder"));
                {
                    let app = app.clone();
                    sw.connect_active_notify(move |sw| {
                        if let Some(r) = app.state.borrow_mut().roots.get_mut(i) {
                            r.reference = sw.is_active();
                        }
                        // Re-render after the signal returns so the emitting widget is not destroyed mid-signal.
                        let app = app.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = app.hooks.roots_changed.get() {
                                f();
                            }
                        });
                    });
                }
                let rm = gtk::Button::from_icon_name("user-trash-symbolic");
                rm.add_css_class("flat");
                rm.set_valign(gtk::Align::Center);
                rm.set_tooltip_text(Some("Remove from list (does not touch files)"));
                {
                    let app = app.clone();
                    rm.connect_clicked(move |_| {
                        app.state.borrow_mut().roots.remove(i);
                        // Re-render after the signal returns so the emitting widget is not destroyed mid-signal.
                        let app = app.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = app.hooks.roots_changed.get() {
                                f();
                            }
                        });
                    });
                }
                row.add_suffix(&protect_lbl);
                row.add_suffix(&sw);
                row.add_suffix(&rm);
                list.append(&row);
            }
        })
    };
    refresh();
    {
        let r = refresh.clone();
        let _ = app.hooks.roots_changed.set(Box::new(move || r()));
    }
    {
        let app = app.clone();
        add_btn.connect_clicked(move |_| {
            let dlg = gtk::FileDialog::builder().title("Add folders to scan").modal(true).build();
            let app2 = app.clone();
            dlg.select_multiple_folders(Some(&app.window), gio::Cancellable::NONE, move |res| {
                if let Ok(model) = res {
                    for i in 0..model.n_items() {
                        if let Some(f) = model.item(i).and_downcast::<gio::File>() {
                            if let Some(p) = f.path() {
                                app2.add_root(p, false);
                            }
                        }
                    }
                }
            });
        });
    }
    page.append(&folders);

    // Options.
    let opts = adw::PreferencesGroup::new();
    opts.set_title("Options");
    let size_row = adw::ComboRow::builder().title("Ignore files smaller than").model(&gtk::StringList::new(&["Any size", "1 KB", "100 KB", "1 MB", "10 MB"])).selected(1).build();
    {
        let app = app.clone();
        size_row.connect_selected_notify(move |r| {
            app.state.borrow_mut().min_size = [1, 1024, 100_000, 1_000_000, 10_000_000][r.selected() as usize % 5];
        });
    }
    let strict_row = adw::ComboRow::builder()
        .title("Similarity")
        .subtitle("How alike photos, songs, videos and documents must be")
        .model(&gtk::StringList::new(&["Strict (fewest false matches)", "Balanced", "Loose (finds more, review carefully)"]))
        .selected(1)
        .build();
    {
        let app = app.clone();
        strict_row.connect_selected_notify(move |r| app.state.borrow_mut().strictness = r.selected());
    }
    let hidden_row = adw::SwitchRow::builder().title("Include hidden files and folders").build();
    {
        let app = app.clone();
        hidden_row.connect_active_notify(move |r| app.state.borrow_mut().include_hidden = r.is_active());
    }
    opts.add(&size_row);
    opts.add(&strict_row);
    opts.add(&hidden_row);
    page.append(&opts);

    // Start.
    let start = gtk::Button::with_label("Start Scan");
    start.add_css_class("suggested-action");
    start.add_css_class("pill");
    start.add_css_class("big-button");
    start.set_halign(gtk::Align::Center);
    {
        let app = app.clone();
        start.connect_clicked(move |_| app.start_scan());
    }
    let note = gtk::Label::new(Some("Scanning only reads files. Nothing is changed until you review the results and confirm."));
    note.add_css_class("dim-label");
    note.add_css_class("caption");
    page.append(&start);
    page.append(&note);

    {
        let sub = sub.clone();
        let _ = app.hooks.mode_changed.set(Box::new(move |m: ScanMode| {
            sub.set_text(&format!("{}: {}", m.title(), m.long()));
        }));
    }
    sub.set_text(&format!("{}: {}", ScanMode::Exact.title(), ScanMode::Exact.long()));

    let clamp = adw::Clamp::builder().maximum_size(820).child(&page).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build().upcast()
}

pub fn build_scanning(app: &Rc<App>) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 14);
    b.set_valign(gtk::Align::Center);
    b.set_margin_start(48);
    b.set_margin_end(48);
    let step = gtk::Label::new(Some("STEP 2 OF 3"));
    step.add_css_class("caption-heading");
    step.add_css_class("accent");
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(48, 48);
    spinner.start();
    let title = gtk::Label::new(Some("Scanning…"));
    title.add_css_class("step-title");
    let stage = gtk::Label::new(Some("Finding files"));
    stage.add_css_class("title-4");
    let bar = gtk::ProgressBar::new();
    bar.set_width_request(420);
    bar.set_halign(gtk::Align::Center);
    let detail = gtk::Label::new(Some(""));
    detail.add_css_class("dim-label");
    detail.add_css_class("numeric");
    let steps = gtk::Label::new(Some("Find files  ›  Group by size  ›  Quick fingerprint  ›  Full hash  ›  Similarity  ›  Results"));
    steps.add_css_class("dim-label");
    steps.add_css_class("caption");
    let cancel = gtk::Button::with_label("Cancel");
    cancel.add_css_class("pill");
    cancel.set_halign(gtk::Align::Center);
    {
        let app = app.clone();
        cancel.connect_clicked(move |b| {
            b.set_sensitive(false);
            app.cancel_scan();
        });
    }
    for w in [step.upcast_ref::<gtk::Widget>(), spinner.upcast_ref(), title.upcast_ref(), stage.upcast_ref(), bar.upcast_ref(), detail.upcast_ref(), steps.upcast_ref(), cancel.upcast_ref()] {
        b.append(w);
    }
    {
        let cancel = cancel.clone();
        let _ = app.hooks.progress.set(Box::new(move |p| {
            cancel.set_sensitive(true);
            stage.set_text(p.stage.label());
            match p.stage {
                Stage::Walking => {
                    bar.pulse();
                    detail.set_text(&format!("{} files found · {}", p.done, fmt_size(p.bytes)));
                }
                Stage::FullHash => {
                    bar.set_fraction(if p.total > 0 { p.done as f64 / p.total as f64 } else { 0.0 });
                    detail.set_text(&format!("{} of {} hashed", fmt_size(p.done), fmt_size(p.total)));
                }
                Stage::Done => bar.set_fraction(1.0),
                _ if p.total > 0 => {
                    bar.set_fraction(p.done as f64 / p.total as f64);
                    detail.set_text(&format!("{} of {} files", p.done, p.total));
                }
                _ => bar.pulse(),
            }
        }));
    }
    b.upcast()
}
