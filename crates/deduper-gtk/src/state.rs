//! Shared application state and the actions that move between pages.
use deduper_core::plan::Action;
use deduper_core::rules::{default_rules, Rule, Selection};
use deduper_core::{engine, Category, Modes, Progress, Root, ScanOptions, ScanResult, Stage, Thresholds};
use gtk::glib;
use std::cell::{OnceCell, RefCell};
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
            ScanMode::Exact => "Identical files",
            ScanMode::Photos => "Photos",
            ScanMode::Music => "Music",
            ScanMode::Videos => "Videos",
            ScanMode::Documents => "Documents & ebooks",
            ScanMode::Deep => "Deep scan",
        }
    }
    pub fn short(self) -> &'static str {
        match self {
            ScanMode::Exact => "Byte-for-byte copies of any file",
            ScanMode::Photos => "Copies, resized and re-saved photos",
            ScanMode::Music => "Same song in any format or bitrate",
            ScanMode::Videos => "Copies and re-encoded videos",
            ScanMode::Documents => "Same text as PDF, EPUB, DOCX…",
            ScanMode::Deep => "Everything above in one pass",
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
            ScanMode::Deep => (Modes { exact: true, photos: true, music: true, videos: true, documents: true }, vec![]),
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
    pub result: Option<Rc<ScanResult>>,
    pub sel: Selection,
    pub rules: Vec<Rule>,
    pub include_similar: bool,
    /// Files already acted on in this session (hidden from results).
    pub removed: HashSet<usize>,
    pub dest: PathBuf,
    pub action: u32, // 0 move, 1 trash, 2 delete, 3 hardlink
    pub cancel: Option<Arc<AtomicBool>>,
    pub filter: Option<Category>,
    pub search: String,
}

/// Hooks other pages install so state changes can refresh them.
#[derive(Default)]
pub struct Hooks {
    pub roots_changed: OnceCell<Box<dyn Fn()>>,
    pub mode_changed: OnceCell<Box<dyn Fn(ScanMode)>>,
    pub progress: OnceCell<Box<dyn Fn(&Progress)>>,
    pub results_ready: OnceCell<Box<dyn Fn()>>,
    pub history_refresh: OnceCell<Box<dyn Fn()>>,
}

pub struct App {
    pub window: adw::ApplicationWindow,
    pub stack: gtk::Stack,
    pub toasts: adw::ToastOverlay,
    pub state: RefCell<State>,
    pub hooks: Hooks,
}

impl App {
    pub fn new(window: adw::ApplicationWindow, stack: gtk::Stack, toasts: adw::ToastOverlay) -> Self {
        let mut roots = Vec::new();
        if let Some(h) = deduper_core::paths::home() {
            for d in ["Pictures", "Music", "Videos", "Documents", "Downloads"] {
                let p = h.join(d);
                if p.is_dir() {
                    roots.push(Root { path: p, reference: false });
                }
            }
        }
        App {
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
            }),
            hooks: Hooks::default(),
        }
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
        if page == "history" {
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
            _ => Action::MoveTo(s.dest.clone()),
        }
    }

    pub fn start_scan(self: &Rc<Self>) {
        let opts = {
            let s = self.state.borrow();
            if s.roots.is_empty() {
                drop(s);
                self.toast("Add at least one folder to scan.");
                return;
            }
            let mut o = ScanOptions::default();
            o.roots = s.roots.clone();
            o.min_size = s.min_size;
            o.include_hidden = s.include_hidden;
            s.mode.options(&mut o);
            o.thresholds = match s.strictness {
                0 => Thresholds { photo_phash: 3, photo_dhash: 6, audio_similarity: 0.92, doc_jaccard: 0.95, video_frames: 9, ..Default::default() },
                2 => Thresholds { photo_phash: 10, photo_dhash: 14, audio_similarity: 0.75, doc_jaccard: 0.8, video_frames: 7, ..Default::default() },
                _ => Thresholds::default(),
            };
            // Never scan the dupes-found folder itself.
            o.excludes.push(s.dest.to_string_lossy().into_owned());
            o
        };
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
            s.result = Some(Rc::new(r));
            s.filter = None;
            s.search.clear();
        }
        if let Some(f) = self.hooks.results_ready.get() {
            f();
        }
        self.stack.set_visible_child_name("results");
    }
}
