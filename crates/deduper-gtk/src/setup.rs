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
    let cloud_btn = gtk::Button::new();
    cloud_btn.add_css_class("flat");
    cloud_btn.set_child(Some(&adw::ButtonContent::builder().icon_name("folder-remote-symbolic").label("Add Cloud Drive…").build()));
    cloud_btn.set_tooltip_text(Some("Google Drive, OneDrive, Dropbox, Box, pCloud, MEGA and more, through rclone"));
    {
        let app = app.clone();
        cloud_btn.connect_clicked(move |_| crate::cloud::open(&app));
    }
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hdr.append(&profiles_button(app));
    hdr.append(&cloud_btn);
    hdr.append(&add_btn);
    folders.set_header_suffix(Some(&hdr));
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
                let row = adw::ActionRow::builder()
                    .title("No folders yet")
                    .subtitle("Add the folders where duplicates might be, like Pictures or Downloads.")
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
                list.append(&row);
            }
            for (i, r) in roots.iter().enumerate() {
                let is_cloud = deduper_core::cloud::is_cloud_path(&r.path);
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&home_relative(&r.path)).as_str())
                    .subtitle(if is_cloud {
                        "Cloud drive · compared by the provider's checksums".to_string()
                    } else {
                        glib::markup_escape_text(&r.path.display().to_string()).to_string()
                    })
                    .build();
                row.set_subtitle_lines(1);
                row.add_prefix(&gtk::Image::from_icon_name(if r.reference {
                    "channel-secure-symbolic"
                } else if is_cloud {
                    "folder-remote-symbolic"
                } else {
                    "folder-symbolic"
                }));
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
    const MIN_SIZES: [u64; 5] = [1, 1024, 100_000, 1_000_000, 10_000_000];
    const MAX_SIZES: [Option<u64>; 5] = [None, Some(100_000_000), Some(1_000_000_000), Some(4_000_000_000), Some(10_000_000_000)];
    let (min0, max0, strict0, hidden0) = {
        let s = app.state.borrow();
        (
            MIN_SIZES.iter().position(|v| *v == s.min_size).unwrap_or(1),
            MAX_SIZES.iter().position(|v| *v == s.max_size).unwrap_or(0),
            s.strictness,
            s.include_hidden,
        )
    };
    let size_row = adw::ComboRow::builder()
        .title("Ignore files smaller than")
        .model(&gtk::StringList::new(&["Any size", "1 KB", "100 KB", "1 MB", "10 MB"]))
        .selected(min0 as u32)
        .build();
    {
        let app = app.clone();
        size_row.connect_selected_notify(move |r| {
            app.state.borrow_mut().min_size = MIN_SIZES[r.selected() as usize % 5];
        });
    }
    let max_row = adw::ComboRow::builder()
        .title("Ignore files larger than")
        .model(&gtk::StringList::new(&["No limit", "100 MB", "1 GB", "4 GB", "10 GB"]))
        .selected(max0 as u32)
        .build();
    {
        let app = app.clone();
        max_row.connect_selected_notify(move |r| {
            app.state.borrow_mut().max_size = MAX_SIZES[r.selected() as usize % 5];
        });
    }
    let strict_row = adw::ComboRow::builder()
        .title("Similarity")
        .subtitle("How alike photos, songs, videos and documents must be")
        .model(&gtk::StringList::new(&["Strict (fewest false matches)", "Balanced", "Loose (finds more, review carefully)"]))
        .selected(strict0)
        .build();
    {
        let app = app.clone();
        strict_row.connect_selected_notify(move |r| app.state.borrow_mut().strictness = r.selected());
    }
    let hidden_row = adw::SwitchRow::builder().title("Include hidden files and folders").active(hidden0).build();
    {
        let app = app.clone();
        hidden_row.connect_active_notify(move |r| app.state.borrow_mut().include_hidden = r.is_active());
    }
    opts.add(&size_row);
    opts.add(&max_row);
    opts.add(&strict_row);
    opts.add(&hidden_row);
    let (exc_row, exc_refresh) = build_excludes(app);
    opts.add(&exc_row);
    page.append(&opts);
    {
        let app = app.clone();
        let (size_row, max_row, strict_row, hidden_row) = (size_row.clone(), max_row.clone(), strict_row.clone(), hidden_row.clone());
        let _ = app.clone().hooks.options_changed.set(Box::new(move || {
            let s = app.state.borrow();
            let (a, b, c, d) = (
                MIN_SIZES.iter().position(|v| *v == s.min_size).unwrap_or(1),
                MAX_SIZES.iter().position(|v| *v == s.max_size).unwrap_or(0),
                s.strictness,
                s.include_hidden,
            );
            drop(s);
            size_row.set_selected(a as u32);
            max_row.set_selected(b as u32);
            strict_row.set_selected(c);
            hidden_row.set_active(d);
            exc_refresh();
        }));
    }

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
    note.set_wrap(true);
    note.set_justify(gtk::Justification::Center);
    page.append(&start);
    page.append(&note);

    {
        let sub = sub.clone();
        let _ = app.hooks.mode_changed.set(Box::new(move |m: ScanMode| {
            sub.set_text(&format!("{}: {}", m.title(), m.long()));
        }));
    }
    let m0 = app.state.borrow().mode;
    sub.set_text(&format!("{}: {}", m0.title(), m0.long()));

    let clamp = adw::Clamp::builder().maximum_size(820).child(&page).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build().upcast()
}

/// "Skip folders and patterns": user exclusions, shown as removable rows plus an entry to add more.
fn build_excludes(app: &Rc<App>) -> (adw::ExpanderRow, Rc<dyn Fn()>) {
    let exp = adw::ExpanderRow::builder().title("Skip folders and patterns").build();
    exp.add_prefix(&gtk::Image::from_icon_name("action-unavailable-symbolic"));
    let entry = adw::EntryRow::builder().title("Add a pattern, e.g. *.tmp or Steam").show_apply_button(true).build();
    let pick = gtk::Button::from_icon_name("folder-open-symbolic");
    pick.add_css_class("flat");
    pick.set_valign(gtk::Align::Center);
    pick.set_tooltip_text(Some("Choose a folder to skip"));
    entry.add_suffix(&pick);
    let rows: Rc<std::cell::RefCell<Vec<adw::ActionRow>>> = Rc::default();
    let refresh: Rc<std::cell::RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    let f: Rc<dyn Fn()> = {
        let app = app.clone();
        let exp = exp.clone();
        let rows = rows.clone();
        let refresh = refresh.clone();
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                exp.remove(&r);
            }
            let list = app.state.borrow().excludes.clone();
            exp.set_subtitle(&if list.is_empty() {
                "Built-in: .git, node_modules, caches, Trash, dupes-found".to_string()
            } else {
                format!("{} of your own, plus the built-in ones", list.len())
            });
            for (i, e) in list.iter().enumerate() {
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(e).as_str()).build();
                let rm = gtk::Button::from_icon_name("edit-delete-symbolic");
                rm.add_css_class("flat");
                rm.set_valign(gtk::Align::Center);
                rm.set_tooltip_text(Some("Stop skipping this"));
                let app = app.clone();
                let refresh = refresh.clone();
                rm.connect_clicked(move |_| {
                    app.state.borrow_mut().excludes.remove(i);
                    let refresh = refresh.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(f) = refresh.borrow().as_ref() {
                            f();
                        }
                    });
                });
                row.add_suffix(&rm);
                exp.add_row(&row);
                rows.borrow_mut().push(row);
            }
        })
    };
    *refresh.borrow_mut() = Some(f.clone());
    let f_out = f.clone();
    exp.add_row(&entry);
    f();
    let add = {
        let app = app.clone();
        let f = f.clone();
        Rc::new(move |v: String| {
            let v = v.trim().to_string();
            if v.is_empty() {
                return;
            }
            {
                let mut s = app.state.borrow_mut();
                if !s.excludes.contains(&v) {
                    s.excludes.push(v);
                }
            }
            f();
            app.save_settings();
        })
    };
    {
        let add = add.clone();
        entry.connect_apply(move |e| {
            add(e.text().to_string());
            e.set_text("");
        });
    }
    {
        let app = app.clone();
        pick.connect_clicked(move |_| {
            let dlg = gtk::FileDialog::builder().title("Skip this folder").modal(true).build();
            let add = add.clone();
            dlg.select_folder(Some(&app.window), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(p) = file.path() {
                        add(p.to_string_lossy().into_owned());
                    }
                }
            });
        });
    }
    (exp, f_out)
}

/// Profiles menu: load a saved setup, save the current one, or delete one.
fn profiles_button(app: &Rc<App>) -> gtk::MenuButton {
    let mb = gtk::MenuButton::new();
    mb.set_child(Some(&adw::ButtonContent::builder().icon_name("bookmark-new-symbolic").label("Profiles").build()));
    mb.add_css_class("flat");
    mb.set_tooltip_text(Some("Saved setups: folders, scan type and options"));
    let pop = gtk::Popover::new();
    let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    b.set_margin_top(6);
    b.set_margin_bottom(6);
    b.set_margin_start(6);
    b.set_margin_end(6);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let name = gtk::Entry::new();
    name.set_placeholder_text(Some("Name, e.g. Photo library"));
    let save = gtk::Button::with_label("Save Current Setup");
    save.add_css_class("suggested-action");
    b.append(&list);
    b.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    b.append(&name);
    b.append(&save);
    pop.set_child(Some(&b));
    mb.set_popover(Some(&pop));
    let fill: Rc<std::cell::RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    let f: Rc<dyn Fn()> = {
        let app = app.clone();
        let list = list.clone();
        let pop = pop.clone();
        let fill = fill.clone();
        Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            let profiles = app.state.borrow().profiles.clone();
            if profiles.is_empty() {
                let l = gtk::Label::new(Some("No profiles yet. Set up folders and options, then save them here."));
                l.set_wrap(true);
                l.set_max_width_chars(28);
                l.add_css_class("dim-label");
                list.append(&l);
            }
            for (i, p) in profiles.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let load = gtk::Button::with_label(&p.name);
                load.add_css_class("flat");
                load.set_hexpand(true);
                load.set_tooltip_text(Some(&format!("{} folders", p.roots.len())));
                if let Some(l) = load.child().and_downcast::<gtk::Label>() {
                    l.set_xalign(0.0);
                }
                {
                    let app = app.clone();
                    let p = p.clone();
                    let pop = pop.clone();
                    load.connect_clicked(move |_| {
                        pop.popdown();
                        let app = app.clone();
                        let p = p.clone();
                        glib::idle_add_local_once(move || {
                            app.load_profile(&p);
                            app.toast(&format!("Loaded profile “{}”", p.name));
                        });
                    });
                }
                let del = gtk::Button::from_icon_name("edit-delete-symbolic");
                del.add_css_class("flat");
                del.set_tooltip_text(Some("Delete this profile"));
                del.update_property(&[gtk::accessible::Property::Label(&format!("Delete profile {}", p.name))]);
                {
                    let app = app.clone();
                    let fill = fill.clone();
                    del.connect_clicked(move |_| {
                        app.state.borrow_mut().profiles.remove(i);
                        app.save_settings();
                        let fill = fill.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = fill.borrow().as_ref() {
                                f();
                            }
                        });
                    });
                }
                row.append(&load);
                row.append(&del);
                list.append(&row);
            }
        })
    };
    *fill.borrow_mut() = Some(f.clone());
    f();
    {
        let app = app.clone();
        let name = name.clone();
        let f = f.clone();
        save.connect_clicked(move |_| {
            let n = name.text().trim().to_string();
            if n.is_empty() {
                name.grab_focus();
                return;
            }
            let p = app.current_profile(&n);
            {
                let mut s = app.state.borrow_mut();
                s.profiles.retain(|x| x.name != n);
                s.profiles.push(p);
            }
            app.save_settings();
            name.set_text("");
            f();
            app.toast(&format!("Saved profile “{}”", n));
        });
    }
    mb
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
    bar.set_width_request(240);
    bar.set_hexpand(true);
    bar.set_halign(gtk::Align::Fill);
    bar.set_halign(gtk::Align::Center);
    let detail = gtk::Label::new(Some(""));
    detail.add_css_class("dim-label");
    detail.add_css_class("numeric");
    let steps = gtk::Label::new(Some("Find files  ›  Group by size  ›  Quick fingerprint  ›  Full hash  ›  Similarity  ›  Results"));
    steps.add_css_class("dim-label");
    steps.add_css_class("caption");
    steps.set_wrap(true);
    steps.set_justify(gtk::Justification::Center);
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
    let pause = gtk::Button::with_label("Pause");
    pause.add_css_class("pill");
    pause.set_tooltip_text(Some("Pause the scan and free the disk for other work"));
    {
        let spinner = spinner.clone();
        let title = title.clone();
        pause.connect_clicked(move |b| {
            let now = !deduper_core::engine::is_paused();
            deduper_core::engine::set_paused(now);
            b.set_label(if now { "Resume" } else { "Pause" });
            title.set_text(if now { "Paused" } else { "Scanning…" });
            if now {
                spinner.stop();
            } else {
                spinner.start();
            }
        });
    }
    {
        // Cancelling a paused scan must let it run to the cancel check.
        let pause = pause.clone();
        cancel.connect_clicked(move |_| {
            deduper_core::engine::set_paused(false);
            pause.set_label("Pause");
        });
    }
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::Center);
    buttons.append(&pause);
    buttons.append(&cancel);
    for w in [
        step.upcast_ref::<gtk::Widget>(),
        spinner.upcast_ref(),
        title.upcast_ref(),
        stage.upcast_ref(),
        bar.upcast_ref(),
        detail.upcast_ref(),
        steps.upcast_ref(),
        buttons.upcast_ref(),
    ] {
        b.append(w);
    }
    {
        let cancel = cancel.clone();
        let pause = pause.clone();
        let title = title.clone();
        let watching = Rc::new(std::cell::Cell::new(false));
        let weak = Rc::downgrade(app);
        let _ = app.hooks.progress.set(Box::new(move |p| {
            cancel.set_sensitive(true);
            if p.done == 0 && p.stage == Stage::Walking && !deduper_core::engine::is_paused() {
                pause.set_label("Pause");
                title.set_text("Scanning…");
            }
            // Workers waiting out a memory shortage send no progress, so look once a second while
            // the scan runs and say why it slowed down.
            if p.done == 0 && p.stage == Stage::Walking && !watching.replace(true) {
                let (app, title, watching) = (weak.clone(), title.clone(), watching.clone());
                glib::timeout_add_seconds_local(1, move || {
                    if !app.upgrade().is_some_and(|a| a.state.borrow().cancel.is_some()) {
                        watching.set(false);
                        return glib::ControlFlow::Break;
                    }
                    if !deduper_core::engine::is_paused() {
                        let want = if deduper_core::engine::is_throttled() { "Scanning slowly: low on memory" } else { "Scanning…" };
                        if title.text() != want {
                            title.set_text(want);
                        }
                    }
                    glib::ControlFlow::Continue
                });
            }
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
