//! Tidy up page: empty folders, empty files and broken links in the chosen folders. Everything goes
//! to the Trash as one journalled batch, so it can be undone from the toast or from History.
use crate::state::App;
use crate::util::home_relative;
use adw::prelude::*;
use deduper_core::exec::{self, Journal};
use deduper_core::tidy::{self, TidyItem, TidyKind};
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

/// Rows beyond this are acted on but not drawn, so a huge tree stays responsive.
const MAX_ROWS: usize = 3000;

pub fn build(app: &Rc<App>) -> gtk::Widget {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(32);
    page.set_margin_end(32);
    let t = gtk::Label::new(Some("Tidy up"));
    t.set_xalign(0.0);
    t.add_css_class("step-title");
    let sub = gtk::Label::new(Some(
        "Finds empty folders, empty files and broken links in the folders you chose on the first step. Protected folders are skipped. Everything goes to the Trash and can be undone.",
    ));
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.add_css_class("step-sub");

    let kinds = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_hexpand(true);
    flow.set_max_children_per_line(3);
    flow.set_column_spacing(12);
    kinds.append(&flow);
    let k_dirs = gtk::CheckButton::with_label("Empty folders");
    let k_files = gtk::CheckButton::with_label("Empty files");
    let k_links = gtk::CheckButton::with_label("Broken links");
    for k in [&k_dirs, &k_files, &k_links] {
        k.set_active(true);
        flow.append(k);
    }
    let find_b = gtk::Button::with_label("Find");
    find_b.add_css_class("suggested-action");
    find_b.add_css_class("pill");
    find_b.set_valign(gtk::Align::Center);
    kinds.append(&find_b);

    let status = gtk::Label::new(Some("Nothing searched yet."));
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_visible(false);

    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let all_b = gtk::Button::with_label("Select All");
    let none_b = gtk::Button::with_label("Select None");
    let trash_b = gtk::Button::with_label("Move to Trash");
    trash_b.add_css_class("destructive-action");
    trash_b.set_sensitive(false);
    let sp2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sp2.set_hexpand(true);
    bar.append(&all_b);
    bar.append(&none_b);
    bar.append(&sp2);
    bar.append(&trash_b);
    bar.set_visible(false);

    for w in [t.upcast_ref::<gtk::Widget>(), sub.upcast_ref(), kinds.upcast_ref(), status.upcast_ref(), list.upcast_ref(), bar.upcast_ref()] {
        page.append(w);
    }

    // Found items with their checked state; checks for drawn rows.
    let items: Rc<RefCell<Vec<(TidyItem, bool)>>> = Rc::default();
    let checks: Rc<RefCell<Vec<gtk::CheckButton>>> = Rc::default();

    let update_count = {
        let items = items.clone();
        let trash_b = trash_b.clone();
        Rc::new(move || {
            let n = items.borrow().iter().filter(|(_, c)| *c).count();
            trash_b.set_sensitive(n > 0);
            trash_b.set_label(&if n > 0 { format!("Move {} to Trash", n) } else { "Move to Trash".into() });
        })
    };

    let fill = {
        let items = items.clone();
        let checks = checks.clone();
        let list = list.clone();
        let status = status.clone();
        let bar = bar.clone();
        let update_count = update_count.clone();
        Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            checks.borrow_mut().clear();
            let its = items.borrow();
            let (nd, nf, nl) = its.iter().fold((0, 0, 0), |a, (i, _)| match i.kind {
                TidyKind::EmptyFolder => (a.0 + 1, a.1, a.2),
                TidyKind::EmptyFile => (a.0, a.1 + 1, a.2),
                TidyKind::BrokenLink => (a.0, a.1, a.2 + 1),
            });
            status.set_text(&if its.is_empty() {
                "All tidy: nothing found.".to_string()
            } else {
                let mut s = format!("{} empty folders, {} empty files, {} broken links.", nd, nf, nl);
                if its.len() > MAX_ROWS {
                    s.push_str(&format!(" Showing the first {}.", MAX_ROWS));
                }
                s
            });
            list.set_visible(!its.is_empty());
            bar.set_visible(!its.is_empty());
            for (idx, (it, on)) in its.iter().enumerate().take(MAX_ROWS) {
                let mut subtitle = it.kind.label().to_string();
                if let Some(t) = &it.target {
                    subtitle.push_str(&format!(" → {} (missing)", t.display()));
                }
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&home_relative(&it.path)).as_str())
                    .subtitle(glib::markup_escape_text(&subtitle).as_str())
                    .build();
                let c = gtk::CheckButton::new();
                c.set_active(*on);
                c.set_valign(gtk::Align::Center);
                c.update_property(&[gtk::accessible::Property::Label(&format!("Select {}", it.path.display()))]);
                {
                    let items = items.clone();
                    let update_count = update_count.clone();
                    c.connect_toggled(move |c| {
                        if let Some(e) = items.borrow_mut().get_mut(idx) {
                            e.1 = c.is_active();
                        }
                        update_count();
                    });
                }
                row.add_prefix(&c);
                row.set_activatable_widget(Some(&c));
                row.add_suffix(&gtk::Image::from_icon_name(match it.kind {
                    TidyKind::EmptyFolder => "folder-symbolic",
                    TidyKind::EmptyFile => "text-x-generic-symbolic",
                    TidyKind::BrokenLink => "insert-link-symbolic",
                }));
                checks.borrow_mut().push(c);
                list.append(&row);
            }
            drop(its);
            update_count();
        })
    };

    let run_find = {
        let app = app.clone();
        let items = items.clone();
        let fill = fill.clone();
        let status = status.clone();
        let find_b = find_b.clone();
        let (k_dirs, k_files, k_links) = (k_dirs.clone(), k_files.clone(), k_links.clone());
        Rc::new(move || {
            if app.state.borrow().roots.is_empty() {
                app.toast("Add at least one folder on the first step.");
                return;
            }
            let mut opts = app.scan_options();
            opts.min_size = 0;
            let want = (k_dirs.is_active(), k_files.is_active(), k_links.is_active());
            find_b.set_sensitive(false);
            status.set_text("Searching…");
            let (tx, rx) = async_channel::bounded::<Vec<TidyItem>>(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(tidy::find(&opts));
            });
            let items = items.clone();
            let fill = fill.clone();
            let find_b = find_b.clone();
            glib::spawn_future_local(async move {
                if let Ok(found) = rx.recv().await {
                    *items.borrow_mut() = found
                        .into_iter()
                        .filter(|i| match i.kind {
                            TidyKind::EmptyFolder => want.0,
                            TidyKind::EmptyFile => want.1,
                            TidyKind::BrokenLink => want.2,
                        })
                        .map(|i| (i, true))
                        .collect();
                    fill();
                }
                find_b.set_sensitive(true);
            });
        })
    };
    {
        let run_find = run_find.clone();
        find_b.connect_clicked(move |_| run_find());
    }
    for (b, on) in [(&all_b, true), (&none_b, false)] {
        let items = items.clone();
        let checks = checks.clone();
        let update_count = update_count.clone();
        b.connect_clicked(move |_| {
            for e in items.borrow_mut().iter_mut() {
                e.1 = on;
            }
            for c in checks.borrow().iter() {
                c.set_active(on);
            }
            update_count();
        });
    }
    {
        let app = app.clone();
        let items = items.clone();
        let run_find = run_find.clone();
        trash_b.connect_clicked(move |b| {
            let chosen: Vec<TidyItem> = items.borrow().iter().filter(|(_, c)| *c).map(|(i, _)| i.clone()).collect();
            if chosen.is_empty() {
                return;
            }
            b.set_sensitive(false);
            let (tx, rx) = async_channel::bounded::<Result<exec::ExecReport, String>>(1);
            std::thread::spawn(move || {
                let r = Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| tidy::trash(&chosen, &mut j).map_err(|e| e.to_string()));
                let _ = tx.send_blocking(r);
            });
            let app = app.clone();
            let run_find = run_find.clone();
            glib::spawn_future_local(async move {
                let Ok(r) = rx.recv().await else { return };
                match r {
                    Ok(rep) => {
                        let mut msg = format!("Moved {} items to the Trash.", rep.done);
                        if !rep.skipped.is_empty() || !rep.failed.is_empty() {
                            msg.push_str(&format!(" {} were skipped because they changed.", rep.skipped.len() + rep.failed.len()));
                        }
                        let t = adw::Toast::new(&msg);
                        t.set_timeout(10);
                        t.set_button_label(Some("Undo"));
                        let id = rep.batch_id;
                        let app2 = app.clone();
                        let run_find2 = run_find.clone();
                        t.connect_button_clicked(move |_| {
                            // Undo in a worker thread, so a large tidy-up never freezes the window.
                            let (tx, rx) = async_channel::bounded::<Result<exec::UndoReport, String>>(1);
                            std::thread::spawn(move || {
                                let _ = tx.send_blocking(
                                    Journal::open_default().map_err(|e| e.to_string()).and_then(|mut j| exec::undo(&mut j, id).map_err(|e| e.to_string())),
                                );
                            });
                            let (app3, run_find3) = (app2.clone(), run_find2.clone());
                            glib::spawn_future_local(async move {
                                match rx.recv().await {
                                    Ok(Ok(u)) => app3.toast(&format!("Restored {} items.", u.restored)),
                                    Ok(Err(e)) => app3.toast(&format!("Undo failed: {}", e)),
                                    Err(_) => {}
                                }
                                run_find3();
                            });
                        });
                        app.toasts.add_toast(t);
                    }
                    Err(e) => app.toast(&format!("Could not tidy up: {}", e)),
                }
                run_find();
            });
        });
    }
    let clamp = adw::Clamp::builder().maximum_size(860).child(&page).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build().upcast()
}
