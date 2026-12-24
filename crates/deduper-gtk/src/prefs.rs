//! Preferences: keeper rules (the order "Recommended" auto select uses), the weekly check, and the
//! fingerprint cache.
use crate::state::App;
use crate::util::home_relative;
use adw::prelude::*;
use deduper_core::fmt_size;
use deduper_core::rules::{default_rules, Rule};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;

pub fn open(app: &Rc<App>) {
    let dlg = adw::PreferencesDialog::new();
    dlg.set_title("Preferences");
    dlg.add(&rules_page(app));
    dlg.add(&general_page(app));
    dlg.present(Some(&app.window));
}

fn rules_page(app: &Rc<App>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder().title("Keeper Rules").icon_name("emblem-ok-symbolic").build();
    let group = adw::PreferencesGroup::builder()
        .title("Which copy to keep")
        .description("Rules are tried from the top. The first rule that tells the copies apart decides; protected files are always kept.")
        .build();
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    group.add(&list);
    let add_group = adw::PreferencesGroup::new();
    let adders = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    adders.set_halign(gtk::Align::Start);
    let add_dd = gtk::DropDown::from_strings(&[
        "Add a rule…",
        "Highest quality",
        "Richest metadata",
        "Oldest",
        "Newest",
        "Shortest path",
        "Name without copy markers",
        "Largest file",
    ]);
    add_dd.set_tooltip_text(Some("Add a rule at the end"));
    let prefer = gtk::Button::with_label("Prefer a Folder…");
    let avoid = gtk::Button::with_label("Avoid a Folder…");
    let reset = gtk::Button::with_label("Reset");
    reset.set_tooltip_text(Some("Back to the recommended rules"));
    for w in [add_dd.upcast_ref::<gtk::Widget>(), prefer.upcast_ref(), avoid.upcast_ref(), reset.upcast_ref()] {
        adders.append(w);
    }
    add_group.add(&adders);
    page.add(&group);
    page.add(&add_group);

    let commit = {
        let app = app.clone();
        Rc::new(move |rules: Vec<Rule>| {
            {
                let mut s = app.state.borrow_mut();
                s.base_rules = rules.clone();
                s.rules = rules;
            }
            app.save_settings();
            if let Some(f) = app.hooks.rules_changed.get() {
                f();
            }
        })
    };
    let fill: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    let f: Rc<dyn Fn()> = {
        let app = app.clone();
        let list = list.clone();
        let commit = commit.clone();
        let fill = fill.clone();
        Rc::new(move || {
            while let Some(c) = list.first_child() {
                list.remove(&c);
            }
            let rules = app.base_rules();
            let n = rules.len();
            for (i, r) in rules.iter().enumerate() {
                let title = match r {
                    Rule::PreferPath(p) => format!("Prefer files in {}", home_relative(std::path::Path::new(p))),
                    Rule::AvoidPath(p) => format!("Avoid keeping files in {}", home_relative(std::path::Path::new(p))),
                    _ => r.label(),
                };
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(&title).as_str()).build();
                let num = gtk::Label::new(Some(&format!("{}", i + 1)));
                num.add_css_class("dim-label");
                num.add_css_class("numeric");
                row.add_prefix(&num);
                let mk = |icon: &str, tip: &str, enabled: bool| {
                    let b = gtk::Button::from_icon_name(icon);
                    b.add_css_class("flat");
                    b.set_valign(gtk::Align::Center);
                    b.set_tooltip_text(Some(tip));
                    b.update_property(&[gtk::accessible::Property::Label(&format!("{}: {}", tip, title))]);
                    b.set_sensitive(enabled);
                    b
                };
                let up = mk("go-up-symbolic", "Move up", i > 0);
                let down = mk("go-down-symbolic", "Move down", i + 1 < n);
                let rm = mk("edit-delete-symbolic", "Remove rule", n > 1);
                for (b, op) in [(&up, 0), (&down, 1), (&rm, 2)] {
                    let app = app.clone();
                    let commit = commit.clone();
                    let fill = fill.clone();
                    b.connect_clicked(move |_| {
                        let mut v = app.base_rules();
                        match op {
                            0 if i > 0 => v.swap(i, i - 1),
                            1 if i + 1 < v.len() => v.swap(i, i + 1),
                            2 if v.len() > 1 => {
                                v.remove(i);
                            }
                            _ => return,
                        }
                        commit(v);
                        let fill = fill.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(f) = fill.borrow().as_ref() {
                                f();
                            }
                        });
                    });
                }
                row.add_suffix(&up);
                row.add_suffix(&down);
                row.add_suffix(&rm);
                list.append(&row);
            }
        })
    };
    *fill.borrow_mut() = Some(f.clone());
    f();
    let push = {
        let app = app.clone();
        let commit = commit.clone();
        let f = f.clone();
        Rc::new(move |r: Rule| {
            let mut v = app.base_rules();
            if v.contains(&r) {
                return;
            }
            // Folder rules go first: they express where the user wants their library.
            if matches!(r, Rule::PreferPath(_) | Rule::AvoidPath(_)) {
                v.insert(0, r);
            } else {
                v.push(r);
            }
            commit(v);
            f();
        })
    };
    {
        let push = push.clone();
        add_dd.connect_selected_notify(move |d| {
            let r = match d.selected() {
                1 => Rule::HighestQuality,
                2 => Rule::RichestMetadata,
                3 => Rule::Oldest,
                4 => Rule::Newest,
                5 => Rule::ShortestPath,
                6 => Rule::NoCopyMarkers,
                7 => Rule::Largest,
                _ => return,
            };
            push(r);
            let d = d.clone();
            glib::idle_add_local_once(move || d.set_selected(0));
        });
    }
    for (b, is_prefer) in [(&prefer, true), (&avoid, false)] {
        let app = app.clone();
        let push = push.clone();
        b.connect_clicked(move |_| {
            let dlg = gtk::FileDialog::builder().title(if is_prefer { "Prefer keeping files in" } else { "Avoid keeping files in" }).modal(true).build();
            let push = push.clone();
            dlg.select_folder(Some(&app.window), gio::Cancellable::NONE, move |res| {
                if let Some(p) = res.ok().and_then(|f| f.path()) {
                    let s = p.to_string_lossy().into_owned();
                    push(if is_prefer { Rule::PreferPath(s) } else { Rule::AvoidPath(s) });
                }
            });
        });
    }
    {
        let commit = commit.clone();
        let f = f.clone();
        reset.connect_clicked(move |_| {
            commit(default_rules());
            f();
        });
    }
    page
}

fn general_page(app: &Rc<App>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder().title("General").icon_name("preferences-system-symbolic").build();

    let check = adw::PreferencesGroup::builder()
        .title("Weekly check")
        .description("Once a week, scan your saved folders in the background (read-only) and send a notification when new duplicates take up more than 50 MB.")
        .build();
    let sw = adw::SwitchRow::builder().title("Check for duplicates every week").build();
    // systemctl runs away from the window's thread: it can stall while the user's session is busy.
    // The switch waits for its answer; `showing` keeps that from counting as a change.
    let showing = Rc::new(Cell::new(false));
    sw.set_sensitive(false);
    if !cfg!(target_os = "linux") {
        sw.set_subtitle("Available on Linux only for now");
    } else if which("systemctl").is_none() {
        sw.set_subtitle("Needs systemd");
    } else {
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(timer_enabled());
        });
        let (sw, showing) = (sw.clone(), showing.clone());
        glib::spawn_future_local(async move {
            if let Ok(on) = rx.recv().await {
                showing.set(true);
                sw.set_active(on);
                showing.set(false);
                sw.set_sensitive(true);
            }
        });
    }
    {
        let app = app.clone();
        sw.connect_active_notify(move |sw| {
            if showing.get() {
                return;
            }
            app.save_settings();
            let on = sw.is_active();
            sw.set_sensitive(false);
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(set_timer(on));
            });
            let (app, sw) = (app.clone(), sw.clone());
            glib::spawn_future_local(async move {
                if let Ok(res) = rx.recv().await {
                    sw.set_sensitive(true);
                    match res {
                        Ok(()) => app.toast(if on { "Weekly check turned on." } else { "Weekly check turned off." }),
                        Err(e) => app.toast(&format!("Could not change the weekly check: {}", e)),
                    }
                }
            });
        });
    }
    check.add(&sw);
    page.add(&check);

    let scanning = adw::PreferencesGroup::builder()
        .title("Scanning")
        .description("Scans always give way to your other work: they run only on processor time nothing else wants, and slow down when the computer runs short of memory.")
        .build();
    let fast = adw::SwitchRow::builder()
        .title("Use all processor cores")
        .subtitle("Faster on a fast drive, but busier. Off, scans use half the cores.")
        .active(app.state.borrow().full_speed)
        .build();
    {
        let app = app.clone();
        fast.connect_active_notify(move |sw| {
            app.state.borrow_mut().full_speed = sw.is_active();
            app.save_settings();
        });
    }
    scanning.add(&fast);
    page.add(&scanning);

    let cache = adw::PreferencesGroup::builder()
        .title("Fingerprint cache")
        .description("Fingerprints of files that have not changed are reused, so later scans are much faster. Clearing it is safe.")
        .build();
    let row = adw::ActionRow::new();
    row.set_title("Cache");
    let path = deduper_core::paths::cache_db();
    let show = {
        let row = row.clone();
        let path = path.clone();
        move || {
            if let Some(p) = &path {
                let (n, b) = deduper_core::cache::stats(p);
                row.set_subtitle(&format!("{} fingerprints · {}", n, fmt_size(b)));
            } else {
                row.set_subtitle("Not available");
            }
        }
    };
    show();
    let clear = gtk::Button::with_label("Clear");
    clear.set_valign(gtk::Align::Center);
    {
        let app = app.clone();
        clear.connect_clicked(move |_| {
            if let Some(p) = &path {
                match deduper_core::cache::clear(p) {
                    Ok(()) => app.toast("Fingerprint cache cleared."),
                    Err(e) => app.toast(&format!("Could not clear the cache: {}", e)),
                }
            }
            show();
        });
    }
    row.add_suffix(&clear);
    cache.add(&row);
    page.add(&cache);
    page
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

fn timer_enabled() -> bool {
    Command::new("systemctl").args(["--user", "is-enabled", "deduper-check.timer"]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Enable or disable the weekly timer. Packages ship the units in /usr/lib/systemd/user; for other
/// installs the units are written to ~/.config/systemd/user, pointing at the `deduper` next to us.
fn set_timer(on: bool) -> Result<(), String> {
    if on {
        let system = ["/usr/lib/systemd/user/deduper-check.timer", "/lib/systemd/user/deduper-check.timer"].iter().any(|p| std::path::Path::new(p).exists());
        if !system {
            let dir = deduper_core::paths::config_dir().and_then(|c| c.parent().map(|p| p.join("systemd/user"))).ok_or("no config folder")?;
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let cli = std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("deduper")))
                .filter(|p| p.exists())
                .or_else(|| which("deduper"))
                .ok_or("the deduper command was not found")?;
            let service = include_str!("../../../data/systemd/deduper-check.service").replace("/usr/bin/deduper", &cli.to_string_lossy());
            std::fs::write(dir.join("deduper-check.service"), service).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("deduper-check.timer"), include_str!("../../../data/systemd/deduper-check.timer")).map_err(|e| e.to_string())?;
            let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
        }
    }
    let args: &[&str] = if on { &["--user", "enable", "--now", "deduper-check.timer"] } else { &["--user", "disable", "--now", "deduper-check.timer"] };
    let out = Command::new("systemctl").args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}
