//! Shared application state and the actions that move between pages.
use adw::prelude::*;
use deduper_core::plan::Action;
use deduper_core::rules::{default_rules, Rule, Selection};
use deduper_core::{engine, Category, Modes, Progress, Root, ScanOptions, ScanResult, Stage, Thresholds};
use gtk::{gio, glib};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanMode {
    Exact,
    Photos,
    Music,
    Videos,
    Documents,
    Deep,
}

impl ScanMode {
    pub const ALL: [ScanMode; 6] = [ScanMode::Exact, ScanMode::Photos, ScanMode::Music, ScanMode::Videos, ScanMode::Documents, ScanMode::Deep];
    pub fn icon(self) -> &'static str {
        match self {
            ScanMode::Exact => "edit-copy-symbolic",
            ScanMode::Photos => "image-x-generic-symbolic",
            ScanMode::Music => "audio-x-generic-symbolic",
            ScanMode::Videos => "video-x-generic-symbolic",
            ScanMode::Documents => "x-office-document-symbolic",
            ScanMode::Deep => "system-search-symbolic",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            ScanMode::Exact => crate::i18n::n_("Identical files"),
            ScanMode::Photos => crate::i18n::n_("Photos"),
            ScanMode::Music => crate::i18n::n_("Music"),
            ScanMode::Videos => crate::i18n::n_("Videos"),
            ScanMode::Documents => crate::i18n::n_("Documents & ebooks"),
            ScanMode::Deep => crate::i18n::n_("Deep scan"),
        }
    }
    pub fn short(self) -> &'static str {
        match self {
            ScanMode::Exact => crate::i18n::n_("Byte-for-byte copies of any file"),
            ScanMode::Photos => crate::i18n::n_("Copies, resized and re-saved photos"),
            ScanMode::Music => crate::i18n::n_("Same song in any format or bitrate"),
            ScanMode::Videos => crate::i18n::n_("Copies and re-encoded videos"),
            ScanMode::Documents => crate::i18n::n_("Same text as PDF, EPUB, DOCX…"),
            ScanMode::Deep => crate::i18n::n_("Everything above in one pass"),
        }
    }
    pub fn long(self) -> &'static str {
        match self {
            ScanMode::Exact => "Finds files whose contents are exactly the same, whatever their names. Fast: files with a unique size are never even opened, and only possible matches get a full BLAKE3 hash.",
            ScanMode::Photos => "Finds identical photos plus visually similar ones: resized, re-compressed or converted copies (JPEG, PNG, WebP, TIFF). Similar matches are shown for review and never selected automatically.",
            ScanMode::Music => "Finds identical tracks plus the same recording in another format or bitrate, using acoustic fingerprints (Chromaprint) and tags.",
            ScanMode::Videos => "Finds identical videos plus re-encoded or resized copies by comparing ten frames and the duration. Needs FFmpeg.",
            ScanMode::Documents => "Finds identical documents plus the same text in another format or edition: PDF, DOCX, ODT, TXT, EPUB. Ebooks with the same ISBN are matched too.",
            ScanMode::Deep => "Runs every detector over every file type. Slowest, most thorough.",
        }
    }
    pub fn options(self, base: &mut ScanOptions) {
        let (modes, cats): (Modes, Vec<Category>) = match self {
            ScanMode::Exact => (Modes::default(), vec![]),
            ScanMode::Photos => (Modes { photos: true, ..Default::default() }, vec![Category::Photo]),
            ScanMode::Music => (Modes { music: true, ..Default::default() }, vec![Category::Music]),
            ScanMode::Videos => (Modes { videos: true, ..Default::default() }, vec![Category::Video]),
            ScanMode::Documents => (Modes { documents: true, ..Default::default() }, vec![Category::Document, Category::Ebook]),
            ScanMode::Deep => (Modes { exact: true, photos: true, music: true, videos: true, documents: true, names: true }, vec![]),
        };
        base.modes = modes;
        base.categories = cats;
    }
}

pub struct State {
    pub mode: ScanMode,
    pub roots: Vec<Root>,
    pub min_size: u64,
    pub include_hidden: bool,
    pub strictness: u32, // 0 strict, 1 normal, 2 loose
    pub result: Option<Arc<ScanResult>>,
    pub sel: Selection,
    pub rules: Vec<Rule>,
    pub include_similar: bool,
    /// Files already acted on in this session (hidden from results).
    pub removed: HashSet<usize>,
    pub dest: PathBuf,
    pub action: u32, // 0 move, 1 trash, 2 delete, 3 hardlink, 4 reflink
    pub cancel: Option<Arc<AtomicBool>>,
    pub filter: Option<Category>,
    pub search: String,
    /// User exclusions (glob patterns or folders), on top of the built-in ones.
    pub excludes: Vec<String>,
    pub max_size: Option<u64>,
    /// The user's keeper rules (Preferences); "Recommended" auto select uses these.
    pub base_rules: Vec<Rule>,
    pub profiles: Vec<Profile>,
    /// Folders saved before the app was opened on other folders (from a file manager), so
    /// that one-off folders do not replace the remembered setup.
    pub saved_roots: Option<Vec<Root>>,
    /// The user hid the scan-type sidebar (wide windows; narrow ones always overlay it).
    pub sidebar_hidden: bool,
    /// Scan with every core instead of half of them (Preferences).
    pub full_speed: bool,
    /// Groups left out of selection (by deduper_core::saved::group_key).
    pub excluded: HashSet<usize>,
    /// Groups folded in the results list (by deduper_core::saved::group_key).
    pub folded: HashSet<usize>,
    /// The saved review these results came from (Save for Later writes back to it).
    pub saved_from: Option<PathBuf>,
}

/// A named setup: folders, scan type and options.
#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub roots: Vec<(PathBuf, bool)>,
    pub mode: usize,
    pub min_size: u64,
    pub max_size: Option<u64>,
    pub strictness: u32,
    pub include_hidden: bool,
    pub excludes: Vec<String>,
}

/// What is remembered between launches (~/.config/deduper/settings.json).
#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub roots: Vec<(PathBuf, bool)>,
    pub mode: usize,
    pub min_size: u64,
    pub max_size: Option<u64>,
    pub strictness: u32,
    pub include_hidden: bool,
    pub include_similar: bool,
    pub action: u32,
    pub dest: Option<PathBuf>,
    pub excludes: Vec<String>,
    pub width: i32,
    pub height: i32,
    pub rules: Option<Vec<Rule>>,
    pub profiles: Vec<Profile>,
    pub view_grid: bool,
    pub sidebar_hidden: bool,
    pub full_speed: bool,
}

pub fn settings_path() -> Option<PathBuf> {
    deduper_core::paths::config_dir().map(|d| d.join("settings.json"))
}

pub fn load_settings() -> Option<Settings> {
    let txt = std::fs::read_to_string(settings_path()?).ok()?;
    serde_json::from_str(&txt).ok()
}

/// Hooks other pages install so state changes can refresh them.
#[derive(Default)]
pub struct Hooks {
    pub roots_changed: OnceCell<Box<dyn Fn()>>,
    pub mode_changed: OnceCell<Box<dyn Fn(ScanMode)>>,
    pub progress: OnceCell<Box<dyn Fn(&Progress)>>,
    pub results_ready: OnceCell<Box<dyn Fn()>>,
    pub history_refresh: OnceCell<Box<dyn Fn()>>,
    /// Setup page re-reads sizes, strictness, hidden and exclusions from the state.
    pub options_changed: OnceCell<Box<dyn Fn()>>,
    /// Sidebar selects a scan type (and with it the mode).
    pub select_mode: OnceCell<Box<dyn Fn(ScanMode)>>,
    /// Results re-run auto select after the keeper rules changed.
    pub rules_changed: OnceCell<Box<dyn Fn()>>,
    /// Called with true when the window gets narrow (phone, tiled half) and false when wide.
    pub narrow: RefCell<Vec<Box<dyn Fn(bool)>>>,
}

pub struct App {
    pub window: adw::ApplicationWindow,
    pub stack: gtk::Stack,
    pub toasts: adw::ToastOverlay,
    pub state: RefCell<State>,
    pub hooks: Hooks,
    /// A saved review is being read and checked; a second click must not start another reading.
    pub opening: Cell<bool>,
}

impl App {
    pub fn new(window: adw::ApplicationWindow, stack: gtk::Stack, toasts: adw::ToastOverlay) -> Self {
        let saved = load_settings();
        let mut roots = Vec::new();
        if let Some(st) = &saved {
            roots = st.roots.iter().map(|(p, r)| Root { path: p.clone(), reference: *r }).collect();
        } else if let Some(h) = deduper_core::paths::home() {
            for d in ["Pictures", "Music", "Videos", "Documents", "Downloads"] {
                let p = h.join(d);
                if p.is_dir() {
                    roots.push(Root { path: p, reference: false });
                }
            }
        }
        let app = App {
            opening: Cell::new(false),
            window,
            stack,
            toasts,
            state: RefCell::new(State {
                mode: ScanMode::Exact,
                roots,
                min_size: 1024,
                include_hidden: false,
                strictness: 1,
                result: None,
                sel: Selection::default(),
                rules: default_rules(),
                include_similar: false,
                removed: HashSet::new(),
                dest: deduper_core::paths::default_dupes_dir(),
                action: 0,
                cancel: None,
                filter: None,
                search: String::new(),
                excludes: Vec::new(),
                max_size: None,
                base_rules: default_rules(),
                profiles: Vec::new(),
                saved_roots: None,
                sidebar_hidden: false,
                full_speed: false,
                excluded: HashSet::new(),
                folded: HashSet::new(),
                saved_from: None,
            }),
            hooks: Hooks::default(),
        };
        if let Some(st) = saved {
            let mut s = app.state.borrow_mut();
            s.mode = ScanMode::ALL.get(st.mode).copied().unwrap_or(ScanMode::Exact);
            if st.min_size > 0 {
                s.min_size = st.min_size;
            }
            s.max_size = st.max_size;
            s.strictness = st.strictness.min(2);
            s.include_hidden = st.include_hidden;
            s.include_similar = st.include_similar;
            s.action = st.action.min(4);
            if let Some(d) = st.dest {
                s.dest = d;
            }
            s.excludes = st.excludes;
            if let Some(r) = st.rules.filter(|r| !r.is_empty()) {
                s.base_rules = r.clone();
                s.rules = r;
            }
            s.profiles = st.profiles;
            s.sidebar_hidden = st.sidebar_hidden;
            s.full_speed = st.full_speed;
        }
        app
    }

    /// Write the current setup to disk (atomically, via a temp file).
    pub fn save_settings(&self) {
        let Some(path) = settings_path() else { return };
        let s = self.state.borrow();
        let roots = s.saved_roots.as_ref().unwrap_or(&s.roots);
        let st = Settings {
            rules: (s.base_rules != default_rules()).then(|| s.base_rules.clone()),
            profiles: s.profiles.clone(),
            view_grid: false,
            sidebar_hidden: s.sidebar_hidden,
            full_speed: s.full_speed,
            roots: roots.iter().map(|r| (r.path.to_path_buf(), r.reference)).collect(),
            mode: ScanMode::ALL.iter().position(|m| *m == s.mode).unwrap_or(0),
            min_size: s.min_size,
            max_size: s.max_size,
            strictness: s.strictness,
            include_hidden: s.include_hidden,
            include_similar: s.include_similar,
            action: s.action,
            dest: Some(s.dest.clone()),
            excludes: s.excludes.clone(),
            width: self.window.default_width(),
            height: self.window.default_height(),
        };
        drop(s);
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let tmp = path.with_extension("json.tmp");
        if let Ok(txt) = serde_json::to_string_pretty(&st) {
            if std::fs::write(&tmp, txt).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn base_rules(&self) -> Vec<Rule> {
        self.state.borrow().base_rules.clone()
    }

    /// Replace the folder list (opening from a file manager, or loading a profile).
    pub fn set_roots(&self, roots: Vec<Root>, one_off: bool) {
        {
            let mut s = self.state.borrow_mut();
            if one_off && s.saved_roots.is_none() {
                s.saved_roots = Some(s.roots.clone());
            }
            if !one_off {
                s.saved_roots = None;
            }
            s.roots = roots;
        }
        if let Some(f) = self.hooks.roots_changed.get() {
            f();
        }
    }

    pub fn current_profile(&self, name: &str) -> Profile {
        let s = self.state.borrow();
        Profile {
            name: name.to_string(),
            roots: s.roots.iter().map(|r| (r.path.to_path_buf(), r.reference)).collect(),
            mode: ScanMode::ALL.iter().position(|m| *m == s.mode).unwrap_or(0),
            min_size: s.min_size,
            max_size: s.max_size,
            strictness: s.strictness,
            include_hidden: s.include_hidden,
            excludes: s.excludes.clone(),
        }
    }

    pub fn load_profile(&self, p: &Profile) {
        {
            let mut s = self.state.borrow_mut();
            s.min_size = p.min_size.max(1);
            s.max_size = p.max_size;
            s.strictness = p.strictness.min(2);
            s.include_hidden = p.include_hidden;
            s.excludes = p.excludes.clone();
        }
        self.set_roots(p.roots.iter().map(|(path, r)| Root { path: path.clone(), reference: *r }).collect(), false);
        if let Some(f) = self.hooks.options_changed.get() {
            f();
        }
        let m = ScanMode::ALL.get(p.mode).copied().unwrap_or(ScanMode::Exact);
        if let Some(f) = self.hooks.select_mode.get() {
            f(m);
        } else {
            self.set_mode(m);
        }
        self.save_settings();
    }

    pub fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(5);
        self.toasts.add_toast(t);
    }

    pub fn set_mode(&self, m: ScanMode) {
        self.state.borrow_mut().mode = m;
        if let Some(f) = self.hooks.mode_changed.get() {
            f(m);
        }
        let page = self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default();
        if page == "history" || page == "tidy" {
            self.go_setup();
        }
    }

    pub fn go_setup(&self) {
        if self.state.borrow().cancel.is_some() {
            self.stack.set_visible_child_name("scanning");
            return;
        }
        self.stack.set_visible_child_name("setup");
    }

    pub fn show_history(&self) {
        if let Some(f) = self.hooks.history_refresh.get() {
            f();
        }
        self.stack.set_visible_child_name("history");
    }

    pub fn add_root(&self, path: PathBuf, reference: bool) {
        {
            let mut s = self.state.borrow_mut();
            if s.roots.iter().any(|r| r.path == path) {
                return;
            }
            s.roots.push(Root { path, reference });
        }
        if let Some(f) = self.hooks.roots_changed.get() {
            f();
        }
    }

    pub fn action(&self) -> Action {
        let s = self.state.borrow();
        match s.action {
            1 => Action::Trash,
            2 => Action::Delete,
            3 => Action::Hardlink,
            4 => Action::Reflink,
            _ => Action::MoveTo(s.dest.clone()),
        }
    }

    /// Scan options from the current setup (folders, sizes, exclusions, mode, strictness).
    pub fn scan_options(&self) -> ScanOptions {
        {
            let s = self.state.borrow();
            let mut o = ScanOptions::default();
            o.roots = s.roots.clone();
            o.min_size = s.min_size;
            o.max_size = s.max_size;
            o.low_priority = true;
            o.gentle = !s.full_speed;
            for e in &s.excludes {
                let e = e.trim();
                if e.is_empty() {
                    continue;
                }
                // A plain folder path skips that folder and everything under it.
                if e.starts_with('/') && !e.contains('*') {
                    o.excludes.push(e.trim_end_matches('/').to_string());
                    o.excludes.push(format!("{}/**", e.trim_end_matches('/')));
                } else {
                    o.excludes.push(e.to_string());
                }
            }
            o.include_hidden = s.include_hidden;
            s.mode.options(&mut o);
            o.thresholds = match s.strictness {
                0 => Thresholds {
                    photo_phash: 3,
                    photo_dhash: 6,
                    photo_detail: 40,
                    audio_similarity: 0.92,
                    doc_jaccard: 0.9,
                    video_frames: 9,
                    ..Default::default()
                },
                2 => Thresholds {
                    photo_phash: 10,
                    photo_dhash: 14,
                    photo_detail: 70,
                    audio_similarity: 0.75,
                    doc_jaccard: 0.7,
                    video_frames: 7,
                    ..Default::default()
                },
                _ => Thresholds::default(),
            };
            // Never scan the dupes-found folder itself.
            o.excludes.push(s.dest.to_string_lossy().into_owned());
            o.excludes.push(deduper_core::paths::staging_dir().to_string_lossy().into_owned());
            o
        }
    }

    pub fn start_scan(self: &Rc<Self>) {
        if self.state.borrow().roots.is_empty() {
            self.toast("Add at least one folder to scan.");
            return;
        }
        let opts = self.scan_options();
        let cloud = opts.roots.iter().filter(|r| deduper_core::cloud::is_cloud_path(&r.path)).count();
        if cloud > 0 && cloud < opts.roots.len() {
            // Cloud drives are compared by provider checksums, local folders by content: one kind per scan.
            let d = adw::AlertDialog::new(
                Some("Scan cloud drives or this computer?"),
                Some("Cloud drives and folders on this computer are scanned separately. Your list stays as it is."),
            );
            d.add_response("cancel", "Cancel");
            d.add_response("local", "This Computer");
            d.add_response("cloud", "Cloud Drives");
            d.set_response_appearance("cloud", adw::ResponseAppearance::Suggested);
            d.set_default_response(Some("cloud"));
            d.set_close_response("cancel");
            let app = self.clone();
            d.connect_response(None, move |_, resp| {
                if resp != "cancel" {
                    app.start_scan_with(Some(resp == "cloud"));
                }
            });
            d.present(Some(&self.window));
            return;
        }
        self.run_scan(opts);
    }

    /// Scan only the cloud drives (Some(true)) or only local folders (Some(false)) of the list.
    pub fn start_scan_with(self: &Rc<Self>, cloud: Option<bool>) {
        let mut opts = self.scan_options();
        if let Some(c) = cloud {
            opts.roots.retain(|r| deduper_core::cloud::is_cloud_path(&r.path) == c);
        }
        self.run_scan(opts);
    }

    fn run_scan(self: &Rc<Self>, opts: ScanOptions) {
        self.save_settings();
        let cancel = Arc::new(AtomicBool::new(false));
        self.state.borrow_mut().cancel = Some(cancel.clone());
        self.stack.set_visible_child_name("scanning");

        let (ptx, prx) = async_channel::bounded::<Progress>(64);
        let (rtx, rrx) = async_channel::bounded::<ScanResult>(1);
        std::thread::spawn(move || {
            let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
            let r = engine::scan(&opts, &cancel, &|p| {
                // Throttle to ~20 updates a second; always pass stage changes through.
                let mut l = last.lock().unwrap();
                if l.elapsed().as_millis() >= 50 || p.stage == Stage::Done || p.done == 0 {
                    *l = std::time::Instant::now();
                    let _ = ptx.try_send(p);
                }
            });
            let _ = rtx.send_blocking(r);
        });
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(p) = prx.recv().await {
                if let Some(f) = app.hooks.progress.get() {
                    f(&p);
                }
            }
        });
        let app = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(r) = rrx.recv().await {
                app.finish_scan(r);
            }
        });
    }

    pub fn cancel_scan(&self) {
        if let Some(c) = &self.state.borrow().cancel {
            c.store(true, Ordering::Relaxed);
        }
    }

    fn finish_scan(&self, r: ScanResult) {
        {
            let mut s = self.state.borrow_mut();
            s.cancel = None;
            s.removed.clear();
            let sel = deduper_core::rules::auto_select(&r, &s.rules, s.include_similar);
            s.sel = sel;
            s.excluded.clear();
            s.folded.clear();
            s.saved_from = None;
            s.result = Some(Arc::new(r));
            s.filter = None;
            s.search.clear();
        }
        if let Some(f) = self.hooks.results_ready.get() {
            f();
        }
        self.stack.set_visible_child_name("results");
        self.notify_done();
    }

    /// Show a saved review (already re-checked against the disk) as the current results.
    pub fn load_review(&self, rev: deduper_core::saved::SavedReview, path: Option<PathBuf>, fr: &deduper_core::saved::Freshness) {
        if self.state.borrow().cancel.is_some() {
            self.toast("Wait for the scan to finish first.");
            return;
        }
        {
            let mut s = self.state.borrow_mut();
            s.removed.clear();
            s.sel = rev.selection;
            s.excluded = rev.excluded.into_iter().collect();
            s.folded.clear();
            s.include_similar = rev.include_similar;
            s.result = Some(Arc::new(rev.result));
            s.filter = None;
            s.search.clear();
            s.saved_from = path;
        }
        if let Some(f) = self.hooks.results_ready.get() {
            f();
        }
        self.stack.set_visible_child_name("results");
        if !fr.is_clean() {
            let mut parts = Vec::new();
            if fr.gone > 0 {
                parts.push(format!("{} files are gone", fr.gone));
            }
            if fr.changed > 0 {
                parts.push(format!("{} changed", fr.changed));
            }
            let mut msg = format!("Since this was saved, {}. They were left out", parts.join(" and "));
            if fr.groups_excluded > 0 {
                msg.push_str(&format!(", and {} groups whose kept copy changed are excluded", fr.groups_excluded));
            }
            msg.push('.');
            self.toast(&msg);
        }
    }

    /// Desktop notification when a scan ends while the window is in the background.
    fn notify_done(&self) {
        if self.window.is_active() {
            return;
        }
        let Some(gapp) = self.window.application() else { return };
        let s = self.state.borrow();
        let Some(r) = &s.result else { return };
        let body = if r.groups.is_empty() {
            "No duplicates found.".to_string()
        } else {
            format!("{} can be freed in {} groups. Review them before anything is changed.", deduper_core::fmt_size(r.reclaimable()), r.groups.len())
        };
        let n = gio::Notification::new("Scan finished");
        n.set_body(Some(&body));
        n.set_icon(&gio::ThemedIcon::new("dev.deduper.Deduper"));
        n.set_default_action_and_target_value("app.activate-window", Some(&self.window.id().to_variant()));
        gapp.send_notification(Some("scan-done"), &n);
    }
}
