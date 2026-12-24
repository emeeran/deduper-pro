//! Deduper desktop app (GTK 4 + libadwaita).
//!
//! Layout: scan-mode sidebar on the left; on the right a three-step flow
//! (choose folders -> scan -> review and fix), plus a history page for undo.
// No console window behind the app on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]
mod cloud;
mod i18n;
mod manual;
mod prefs;
mod results;
mod setup;
mod state;
mod tidy;
mod tour;
mod util;

use adw::prelude::*;
use gtk::{gio, glib};
use state::{App, ScanMode};
use std::rc::Rc;

const APP_ID: &str = "dev.deduper.Deduper";

const CSS: &str = r#"
.step-title { font-size: 1.5em; font-weight: 700; }
.step-sub { opacity: 0.7; }
.hero-number { font-size: 2.2em; font-weight: 800; }
.group-a { background-color: alpha(@accent_bg_color, 0.07); }
.group-b { background-color: transparent; }
.group-header { font-weight: 700; }
.keeper-badge { color: @success_color; font-weight: 700; font-size: 0.85em; }
.fold-btn { min-height: 18px; min-width: 18px; padding: 0 2px; margin: -4px 0; }
.protected-badge { color: @warning_color; font-weight: 700; font-size: 0.85em; }
.similar-badge { color: @accent_color; font-weight: 700; font-size: 0.85em; }
.preview-frame { background-color: alpha(@window_fg_color, 0.04); border-radius: 12px; }
.sidebar-mode { padding: 10px 8px; }
.brand-name { font-size: 1.35em; font-weight: 800; letter-spacing: -0.02em; }
.brand-tag { font-size: 0.72em; font-weight: 700; letter-spacing: 0.14em; opacity: 0.6; }
.compare-card { min-height: 420px; }
.grid-card { padding: 8px; border-radius: 10px; }
.grid-badge { background-color: alpha(@window_bg_color, 0.92); border-radius: 6px; padding: 1px 6px; }
gridview > child { padding: 4px; border-radius: 12px; }
gridview > child:selected { background-color: alpha(@accent_bg_color, 0.18); }
.mode-desc { opacity: 0.7; font-size: 0.9em; }
columnview > listview > row { padding-top: 0; padding-bottom: 0; }
columnview > listview > row > cell { padding-top: 5px; padding-bottom: 5px; }
.action-bar-summary { font-weight: 600; }
.big-button { padding: 10px 36px; font-size: 1.1em; }
"#;

fn main() -> glib::ExitCode {
    // Matches the desktop file name, so docks and the X11 WM_CLASS pick up our icon.
    glib::set_prgname(Some(APP_ID));
    glib::set_application_name("Deduper");
    i18n::init();
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    app.connect_startup(|app| {
        register_icons();
        add_app_actions(app);
        gtk::Window::set_default_icon_name(APP_ID);
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
    });
    app.connect_activate(|app| {
        build_window(app);
    });
    // `deduper-gtk FOLDER...` (and "Find Duplicates" in a file manager) opens with those folders.
    app.connect_open(|app, files, _| {
        let a = build_window(app);
        // A saved review or a results file (JSON or CSV) opens as results.
        if let [f] = files {
            if let Some(p) = f.path().filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("csv")))
            {
                results::open_saved(&a, p, None);
                return;
            }
        }
        let roots: Vec<deduper_core::Root> = files
            .iter()
            .filter_map(|f| f.path())
            .map(|p| if p.is_dir() { p } else { p.parent().map(|d| d.to_path_buf()).unwrap_or(p) })
            .map(|path| deduper_core::Root { path, reference: false })
            .collect();
        if !roots.is_empty() {
            a.set_roots(roots, true);
            a.go_setup();
        }
    });
    app.run()
}

/// App-wide actions. The app owns its D-Bus name (it is not NON_UNIQUE), so the desktop can
/// reach these: the notification's default action and the desktop file's "New Scan" action.
fn add_app_actions(app: &adw::Application) {
    // Clicking the scan-done notification brings back the window whose scan finished. If that
    // window is gone (closed, or the app was started fresh by D-Bus activation), open one.
    let act = gio::SimpleAction::new("activate-window", Some(glib::VariantTy::UINT32));
    {
        let app = app.clone();
        act.connect_activate(move |_, param| match param.and_then(|v| v.get::<u32>()).and_then(|id| app.window_by_id(id)) {
            Some(w) => w.present(),
            None => app.activate(),
        });
    }
    app.add_action(&act);
    // Desktop file action; with DBusActivatable=true it arrives here instead of running Exec.
    let act = gio::SimpleAction::new("new-scan", None);
    {
        let app = app.clone();
        act.connect_activate(move |_, _| {
            build_window(&app);
        });
    }
    app.add_action(&act);
}

/// Load the bundled icon resource (built by build.rs) and add it to the icon theme.
fn register_icons() {
    static ICONS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icons.gresource"));
    if ICONS.is_empty() {
        return;
    }
    if let Ok(res) = gio::Resource::from_data(&glib::Bytes::from_static(ICONS)) {
        gio::resources_register(&res);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path("/dev/deduper/Deduper/icons");
        }
    }
}

fn sidebar_row(icon: &str, title: &str, desc: &str) -> gtk::ListBoxRow {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.add_css_class("sidebar-mode");
    let img = gtk::Image::from_icon_name(icon);
    img.set_pixel_size(24);
    b.append(&img);
    let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let t = gtk::Label::new(Some(title));
    t.set_xalign(0.0);
    t.add_css_class("heading");
    let d = gtk::Label::new(Some(desc));
    d.set_xalign(0.0);
    d.set_wrap(true);
    d.set_max_width_chars(22);
    d.add_css_class("mode-desc");
    v.append(&t);
    v.append(&d);
    b.append(&v);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&b));
    row
}

/// Logo and wordmark at the top of the sidebar.
fn brand_header() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.set_margin_top(16);
    b.set_margin_start(16);
    b.set_margin_end(12);
    b.set_margin_bottom(6);
    let logo = gtk::Image::from_icon_name(APP_ID);
    logo.set_pixel_size(44);
    logo.set_tooltip_text(Some("Deduper"));
    let v = gtk::Box::new(gtk::Orientation::Vertical, 0);
    v.set_valign(gtk::Align::Center);
    let name = gtk::Label::new(Some("Deduper"));
    name.set_xalign(0.0);
    name.add_css_class("brand-name");
    let tag = gtk::Label::new(Some("ONE OF EVERYTHING"));
    tag.set_xalign(0.0);
    tag.add_css_class("brand-tag");
    v.append(&name);
    v.append(&tag);
    b.append(&logo);
    b.append(&v);
    b
}

const SHORTCUTS_UI: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<interface>
  <object class="GtkShortcutsWindow" id="shortcuts">
    <property name="modal">1</property>
    <child>
      <object class="GtkShortcutsSection">
        <property name="section-name">main</property>
        <child>
          <object class="GtkShortcutsGroup">
            <property name="title">Scanning</property>
            <child><object class="GtkShortcutsShortcut"><property name="title">New scan</property><property name="accelerator">&lt;Ctrl&gt;n</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Start scan</property><property name="accelerator">&lt;Ctrl&gt;Return</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">History</property><property name="accelerator">&lt;Ctrl&gt;h</property></object></child>
          </object>
        </child>
        <child>
          <object class="GtkShortcutsGroup">
            <property name="title">Reviewing results</property>
            <child><object class="GtkShortcutsShortcut"><property name="title">Select or unselect the highlighted file</property><property name="accelerator">space</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Compare the group side by side</property><property name="accelerator">&lt;Ctrl&gt;e</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Filter by path</property><property name="accelerator">&lt;Ctrl&gt;f</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Auto select (recommended)</property><property name="accelerator">&lt;Ctrl&gt;a</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Select none</property><property name="accelerator">&lt;Ctrl&gt;&lt;Shift&gt;a</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Fix duplicates</property><property name="accelerator">Delete</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Group menu (exclude from selection, compare)</property><property name="accelerator">Menu</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Save results for later</property><property name="accelerator">&lt;Ctrl&gt;s</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Open saved results</property><property name="accelerator">&lt;Ctrl&gt;o</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Next / previous group</property><property name="accelerator">j k</property></object></child>
          </object>
        </child>
        <child>
          <object class="GtkShortcutsGroup">
            <property name="title">General</property>
            <child><object class="GtkShortcutsShortcut"><property name="title">Keyboard shortcuts</property><property name="accelerator">&lt;Ctrl&gt;question</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">User manual</property><property name="accelerator">F1</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Show or hide the sidebar</property><property name="accelerator">F9</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Preferences</property><property name="accelerator">&lt;Ctrl&gt;comma</property></object></child>
            <child><object class="GtkShortcutsShortcut"><property name="title">Quit</property><property name="accelerator">&lt;Ctrl&gt;q</property></object></child>
          </object>
        </child>
      </object>
    </child>
  </object>
</interface>"#;

fn install_shortcuts(app: &adw::Application, window: &adw::ApplicationWindow, a: &Rc<App>) {
    let add = |name: &str, f: Box<dyn Fn()>| {
        let act = gio::SimpleAction::new(name, None);
        act.connect_activate(move |_, _| f());
        window.add_action(&act);
    };
    {
        let a = a.clone();
        add("new-scan", Box::new(move || a.go_setup()));
    }
    {
        let a = a.clone();
        add("history", Box::new(move || a.show_history()));
    }
    {
        let a = a.clone();
        add(
            "start-scan",
            Box::new(move || {
                if a.stack.visible_child_name().as_deref() == Some("setup") {
                    a.start_scan();
                }
            }),
        );
    }
    {
        let w = window.clone();
        add("quit", Box::new(move || w.close()));
    }
    let builder = gtk::Builder::from_string(SHORTCUTS_UI);
    if let Some(sw) = builder.object::<gtk::ShortcutsWindow>("shortcuts") {
        window.set_help_overlay(Some(&sw));
    }
    for (action, keys) in [
        ("win.new-scan", &["<Ctrl>n"][..]),
        ("win.start-scan", &["<Ctrl>Return"]),
        ("win.history", &["<Ctrl>h"]),
        ("win.quit", &["<Ctrl>q"]),
        ("win.preferences", &["<Ctrl>comma"]),
        ("win.show-help-overlay", &["<Ctrl>question"]),
        ("win.compare", &["<Ctrl>e"]),
        ("win.find", &["<Ctrl>f"]),
        ("win.auto-select", &["<Ctrl>a"]),
        ("win.select-none", &["<Ctrl><Shift>a"]),
        ("win.fix", &["Delete"]),
        ("win.toggle-sidebar", &["F9"]),
        ("win.manual", &["F1"]),
        ("win.save-results", &["<Ctrl>s"]),
        ("win.open-saved", &["<Ctrl>o"]),
    ] {
        app.set_accels_for_action(action, keys);
    }
}

fn build_window(app: &adw::Application) -> Rc<App> {
    let first_run = state::settings_path().is_some_and(|p| !p.exists());
    let (w, h) = state::load_settings().map(|s| (s.width, s.height)).filter(|(w, h)| *w >= 600 && *h >= 400).unwrap_or((1280, 800));
    let window = adw::ApplicationWindow::builder().application(app).title("Deduper").icon_name(APP_ID).default_width(w).default_height(h).build();
    window.set_size_request(360, 400);

    let toasts = adw::ToastOverlay::new();
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);

    let app_state = Rc::new(App::new(window.clone(), stack.clone(), toasts.clone()));

    // Sidebar: scan modes, then history.
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    for m in ScanMode::ALL {
        sidebar.append(&sidebar_row(m.icon(), &i18n::tr(m.title()), &i18n::tr(m.short())));
    }
    let tidy_row = sidebar_row("edit-clear-all-symbolic", &i18n::tr("Tidy up"), &i18n::tr("Empty folders, empty files, broken links"));
    let hist_row = sidebar_row("document-open-recent-symbolic", &i18n::tr("History"), &i18n::tr("Undo past clean-ups"));
    sidebar.append(&tidy_row);
    sidebar.append(&hist_row);
    let side_scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&sidebar).build();
    let side_label = gtk::Label::new(Some(&i18n::tr("SCAN TYPE")));
    side_label.set_xalign(0.0);
    side_label.add_css_class("caption-heading");
    side_label.add_css_class("dim-label");
    side_label.set_margin_start(18);
    side_label.set_margin_top(12);
    side_label.set_margin_bottom(4);
    let side_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    side_box.append(&brand_header());
    side_box.append(&side_label);
    side_box.append(&side_scroll);
    side_scroll.set_vexpand(true);

    stack.add_named(&setup::build(&app_state), Some("setup"));
    stack.add_named(&setup::build_scanning(&app_state), Some("scanning"));
    stack.add_named(&results::build(&app_state), Some("results"));
    stack.add_named(&results::build_history(&app_state), Some("history"));
    stack.add_named(&tidy::build(&app_state), Some("tidy"));

    let split = adw::OverlaySplitView::new();
    // Set while the highlight is moved to match the page, which must not open a page itself.
    let syncing = Rc::new(std::cell::Cell::new(false));

    {
        let a = app_state.clone();
        let hist_row = hist_row.clone();
        let tidy_row = tidy_row.clone();
        let split = split.clone();
        let syncing = syncing.clone();
        sidebar.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            if syncing.get() {
                return;
            }
            if split.is_collapsed() {
                split.set_show_sidebar(false);
            }
            if row == &hist_row {
                a.show_history();
                return;
            }
            if row == &tidy_row {
                if a.state.borrow().cancel.is_none() {
                    a.stack.set_visible_child_name("tidy");
                }
                return;
            }
            let idx = row.index() as usize;
            if let Some(m) = ScanMode::ALL.get(idx) {
                a.set_mode(*m);
            }
        });
    }
    {
        // The highlighted row follows the page, however it was opened (a saved review from
        // History, Ctrl+H): the list reports only changes, so a click on a row left highlighted
        // from another page would do nothing.
        let a = app_state.clone();
        let sidebar = sidebar.clone();
        stack.connect_visible_child_name_notify(move |st| {
            let row = match st.visible_child_name().as_deref() {
                Some("history") => Some(hist_row.clone()),
                Some("tidy") => Some(tidy_row.clone()),
                _ => {
                    let mode = a.state.borrow().mode;
                    ScanMode::ALL.iter().position(|m| *m == mode).and_then(|i| sidebar.row_at_index(i as i32))
                }
            };
            if sidebar.selected_row() != row {
                syncing.set(true);
                sidebar.select_row(row.as_ref());
                syncing.set(false);
            }
        });
    }
    {
        let sidebar = sidebar.clone();
        let _ = app_state.hooks.select_mode.set(Box::new(move |m| {
            let i = ScanMode::ALL.iter().position(|x| *x == m).unwrap_or(0);
            sidebar.select_row(sidebar.row_at_index(i as i32).as_ref());
        }));
    }
    let saved_mode = ScanMode::ALL.iter().position(|m| *m == app_state.state.borrow().mode).unwrap_or(0);
    sidebar.select_row(sidebar.row_at_index(saved_mode as i32).as_ref());

    let header = adw::HeaderBar::new();
    let title = adw::WindowTitle::new("Deduper", "Find and clean duplicate files");
    header.set_title_widget(Some(&title));
    let new_scan = gtk::Button::from_icon_name("view-refresh-symbolic");
    new_scan.set_tooltip_text(Some("New scan"));
    {
        let a = app_state.clone();
        new_scan.connect_clicked(move |_| a.go_setup());
    }
    let side_toggle = gtk::ToggleButton::new();
    side_toggle.set_icon_name("sidebar-show-symbolic");
    side_toggle.set_tooltip_text(Some("Show or hide the sidebar (F9)"));
    side_toggle.update_property(&[gtk::accessible::Property::Label("Sidebar")]);
    split.set_show_sidebar(!app_state.state.borrow().sidebar_hidden);
    split.bind_property("show-sidebar", &side_toggle, "active").bidirectional().sync_create().build();
    {
        // Remember the choice made in a wide window; narrow windows hide the sidebar on their own.
        let a = app_state.clone();
        split.connect_show_sidebar_notify(move |sp| {
            if !sp.is_collapsed() && a.state.borrow().sidebar_hidden == sp.shows_sidebar() {
                a.state.borrow_mut().sidebar_hidden = !sp.shows_sidebar();
                a.save_settings();
            }
        });
    }
    {
        let sp = split.clone();
        let act = gio::SimpleAction::new("toggle-sidebar", None);
        act.connect_activate(move |_, _| sp.set_show_sidebar(!sp.shows_sidebar()));
        window.add_action(&act);
    }
    header.pack_start(&side_toggle);
    header.pack_start(&new_scan);
    let menu = gio::Menu::new();
    let file_section = gio::Menu::new();
    file_section.append(Some(&i18n::tr("Open Saved Results…")), Some("win.open-saved"));
    file_section.append(Some(&i18n::tr("Save Results for Later")), Some("win.save-results"));
    menu.append_section(None, &file_section);
    menu.append(Some(&i18n::tr("Preferences")), Some("win.preferences"));
    menu.append(Some(&i18n::tr("Welcome Tour")), Some("win.tour"));
    menu.append(Some(&i18n::tr("User Manual")), Some("win.manual"));
    menu.append(Some(&i18n::tr("Keyboard Shortcuts")), Some("win.show-help-overlay"));
    menu.append(Some(&i18n::tr("About Deduper")), Some("win.about"));
    let menu_btn = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Main menu").primary(true).build();
    menu_btn.update_property(&[gtk::accessible::Property::Label("Main menu")]);
    header.pack_end(&menu_btn);
    {
        let w = window.clone();
        let act = gio::SimpleAction::new("about", None);
        act.connect_activate(move |_, _| {
            let d = adw::AboutDialog::builder()
                .application_name("Deduper")
                .application_icon(APP_ID)
                .developer_name("Deduper contributors")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("A small, careful duplicate finder for documents, ebooks, photos, videos and music. Nothing is removed without a dry run, and every move can be undone.\n\nDeduper works offline: it never sends your files or anything about them anywhere.")
                .license_type(gtk::License::MitX11)
                .build();
            d.present(Some(&w));
        });
        window.add_action(&act);
    }
    {
        let a = app_state.clone();
        let act = gio::SimpleAction::new("open-saved", None);
        act.connect_activate(move |_, _| results::open_saved_dialog(&a));
        window.add_action(&act);
        let a = app_state.clone();
        let act = gio::SimpleAction::new("save-results", None);
        act.connect_activate(move |_, _| {
            if a.stack.visible_child_name().as_deref() == Some("results") {
                results::save_for_later(&a);
            }
        });
        window.add_action(&act);
    }
    {
        let a = app_state.clone();
        let act = gio::SimpleAction::new("preferences", None);
        act.connect_activate(move |_, _| prefs::open(&a));
        window.add_action(&act);
    }
    {
        let a = app_state.clone();
        let act = gio::SimpleAction::new("tour", None);
        act.connect_activate(move |_, _| tour::open(&a));
        window.add_action(&act);
        let a = app_state.clone();
        let act = gio::SimpleAction::new("manual", None);
        act.connect_activate(move |_, _| manual::open(&a));
        window.add_action(&act);
    }
    install_shortcuts(app, &window, &app_state);
    {
        let a = app_state.clone();
        window.connect_close_request(move |_| {
            a.save_settings();
            glib::Propagation::Proceed
        });
    }

    // Wide windows show the sidebar beside the pages; narrow ones (phones, tiled halves) overlay it.
    split.set_sidebar(Some(&side_box));
    split.set_content(Some(&stack));
    split.set_min_sidebar_width(230.0);
    split.set_max_sidebar_width(280.0);
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 760sp").unwrap());
    bp.add_setter(&split, "collapsed", Some(&true.to_value()));
    {
        let a = app_state.clone();
        bp.connect_apply(move |_| a.hooks.narrow.borrow().iter().for_each(|f| f(true)));
        let a = app_state.clone();
        let sp = split.clone();
        bp.connect_unapply(move |_| {
            sp.set_show_sidebar(!a.state.borrow().sidebar_hidden);
            a.hooks.narrow.borrow().iter().for_each(|f| f(false));
        });
    }
    window.add_breakpoint(bp);
    toasts.set_child(Some(&split));

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&toasts));
    window.set_content(Some(&tv));
    window.present();
    {
        let a = app_state.clone();
        let tour = first_run && std::env::var_os("DEDUPER_AUTOSCAN").is_none() && std::env::var_os("DEDUPER_NO_TOUR").is_none();
        results::finish_pending_deletes(&a);
        glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            if tour {
                tour::open(&a);
            } else {
                results::maybe_prompt_empty(&a);
            }
        });
    }

    if std::env::var_os("DEDUPER_MEASURE").is_some() {
        fn dump(w: &gtk::Widget, depth: usize) {
            let (min, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
            if min > 330 && depth < 30 {
                eprintln!("{}{} min={}", "  ".repeat(depth), w.type_().name(), min);
                let mut c = w.first_child();
                while let Some(ch) = c {
                    dump(&ch, depth + 1);
                    c = ch.next_sibling();
                }
            }
        }
        let st = stack.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            let mut c = st.first_child();
            while let Some(ch) = c {
                dump(&ch, 0);
                c = ch.next_sibling();
            }
        });
    }
    // Debug hook for screenshots: DEDUPER_AUTOSCAN=path1:path2 starts a scan right away.
    if let Ok(paths) = std::env::var("DEDUPER_AUTOSCAN") {
        let mode = std::env::var("DEDUPER_MODE").ok().and_then(|m| m.parse::<usize>().ok()).unwrap_or(0);
        if let Some(r) = sidebar.row_at_index(mode as i32) {
            sidebar.select_row(Some(&r));
        }
        for p in paths.split(':').filter(|p| !p.is_empty()) {
            let protected = p.ends_with("Protected");
            app_state.add_root(p.into(), protected);
        }
        if std::env::var("DEDUPER_AUTOSCAN_START").is_ok() {
            app_state.start_scan();
        }
    }
    app_state
}
