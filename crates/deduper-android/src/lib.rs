//! JNI bridge for the Android app (`android/`, class `dev.deduper.android.Native`).
//!
//! Everything crosses as JSON strings. The scan result and the selection stay here, in one
//! session; the app reads them a group at a time and changes the selection by file index, so a
//! large result is never copied into Java at once. Calls block: the app makes them off its main
//! thread, and polls `progress` while a scan runs.
use deduper_core::exec::{self, Journal};
use deduper_core::model::{Modes, Progress, Root, ScanOptions, ScanResult};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules, set_keeper, Selection};
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

struct Session {
    result: ScanResult,
    sel: Selection,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);

/// What the app asks to scan.
#[derive(Deserialize)]
struct ScanRequest {
    roots: Vec<PathBuf>,
    #[serde(default)]
    photos: bool,
    #[serde(default)]
    music: bool,
    #[serde(default)]
    documents: bool,
}

/// Point the core's folders (cache, journal, settings) into the app's own storage. Call once,
/// before anything else.
pub fn init(files_dir: &str, cache_dir: &str) {
    // SAFETY (set_var): called once at start-up, before the app starts any thread that reads
    // the environment.
    std::env::set_var("HOME", files_dir);
    std::env::set_var("XDG_DATA_HOME", files_dir);
    std::env::set_var("XDG_CONFIG_HOME", format!("{}/config", files_dir));
    std::env::set_var("XDG_CACHE_HOME", cache_dir);
    std::env::set_var("TMPDIR", cache_dir);
}

/// Run a scan (blocking) and keep its result; returns the summary.
pub fn scan(request: &str) -> Result<Value, String> {
    let req: ScanRequest = serde_json::from_str(request).map_err(|e| e.to_string())?;
    let mut opts = ScanOptions::default();
    opts.roots = req.roots.into_iter().map(|path| Root { path, reference: false }).collect();
    // Android's own folders hold app data and thumbnails, not the user's files.
    opts.excludes.extend(["**/Android/data".into(), "**/Android/obb".into(), "**/.thumbnails".into(), "**/dupes-found".into()]);
    opts.modes = Modes { exact: true, photos: req.photos, music: req.music, videos: false, documents: req.documents, names: false };
    opts.cache_path = deduper_core::paths::cache_db();
    // A phone must stay usable (and cool) during a scan.
    opts.low_priority = true;
    opts.gentle = true;
    CANCEL.store(false, Ordering::Relaxed);
    *PROGRESS.lock().unwrap() = None;
    let result = deduper_core::engine::scan(&opts, &CANCEL, &|p| *PROGRESS.lock().unwrap() = Some(p));
    let sel = auto_select(&result, &default_rules(), true);
    let summary = summary(&result, &sel);
    *SESSION.lock().unwrap() = Some(Session { result, sel });
    Ok(summary)
}

fn summary(r: &ScanResult, sel: &Selection) -> Value {
    json!({
        "groups": r.groups.len(),
        "files": r.stats.files_seen,
        "reclaimable": r.reclaimable(),
        "selected": sel.marked_count(),
        "selected_bytes": sel.marked_bytes(r),
        "cancelled": CANCEL.load(Ordering::Relaxed),
    })
}

pub fn progress() -> Value {
    match &*PROGRESS.lock().unwrap() {
        Some(p) => json!({ "stage": format!("{:?}", p.stage), "done": p.done, "total": p.total, "bytes": p.bytes, "files": p.files_seen }),
        None => json!({ "stage": "Starting", "done": 0, "total": 0, "bytes": 0, "files": 0 }),
    }
}

pub fn cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}

fn with_session<T>(f: impl FnOnce(&mut Session) -> Result<T, String>) -> Result<T, String> {
    match SESSION.lock().unwrap().as_mut() {
        Some(s) => f(s),
        None => Err("no scan yet".into()),
    }
}

/// Groups `from..from+count`, each with its files, keeper and marks.
pub fn groups(from: usize, count: usize) -> Result<Value, String> {
    with_session(|s| {
        let r = &s.result;
        let out: Vec<Value> = r
            .groups
            .iter()
            .enumerate()
            .skip(from)
            .take(count)
            .map(|(gi, g)| {
                let files: Vec<Value> = g
                    .members
                    .iter()
                    .map(|&i| {
                        let f = &r.files[i];
                        json!({
                            "index": i,
                            "path": f.path.to_path_buf(),
                            "size": f.size,
                            "mtime": f.mtime_ns / 1_000_000_000,
                            "keeper": s.sel.keeper.get(gi) == Some(&i),
                            "marked": s.sel.marked[i],
                        })
                    })
                    .collect();
                json!({
                    "group": gi,
                    "exact": matches!(g.kind, deduper_core::model::MatchKind::Exact),
                    "score": g.score,
                    "category": format!("{:?}", g.category),
                    "files": files,
                })
            })
            .collect();
        Ok(json!(out))
    })
}

pub fn set_marked(file: usize, marked: bool) -> Result<Value, String> {
    with_session(|s| {
        let f = s.sel.marked.get_mut(file).ok_or("no such file")?;
        // Protected files and keepers are never marked.
        let keeper = s.sel.keeper.contains(&file);
        *f = marked && !keeper && !s.result.files[file].reference;
        Ok(summary(&s.result, &s.sel))
    })
}

pub fn set_group_keeper(group: usize, file: usize) -> Result<Value, String> {
    with_session(|s| {
        if group >= s.result.groups.len() || !s.result.groups[group].members.contains(&file) {
            return Err("no such file in the group".into());
        }
        set_keeper(&s.result, &mut s.sel, group, file, true);
        Ok(summary(&s.result, &s.sel))
    })
}

/// Act on the marked files. `action`: "move" (to `dest`/dupes-found, undoable) or "delete".
/// Returns what was done and the paths that changed, so the app can update the media index.
pub fn apply(action: &str, dest: &str) -> Result<Value, String> {
    with_session(|s| {
        let action = match action {
            "move" => Action::MoveTo(PathBuf::from(dest)),
            "delete" => Action::Delete,
            _ => return Err(format!("unknown action {}", action)),
        };
        let plan = build_plan(&s.result, &s.sel, action, false)?;
        if plan.ops.is_empty() {
            return Ok(json!({ "done": 0, "bytes": 0, "changed": [], "skipped": [], "warnings": plan.warnings }));
        }
        let mut j = Journal::open_default().map_err(|e| e.to_string())?;
        let rep = exec::execute(&plan, &mut j, &AtomicBool::new(false), &|_, _| {}).map_err(|e| e.to_string())?;
        let not_done: std::collections::HashSet<&PathBuf> = rep.skipped.iter().chain(rep.failed.iter()).map(|(p, _)| p).collect();
        let changed: Vec<Value> =
            plan.ops[..rep.reached].iter().filter(|op| !not_done.contains(&op.src)).map(|op| json!({ "src": op.src, "dst": op.dst })).collect();
        // Files that are gone leave the selection, so acting again cannot reach them.
        for op in &plan.ops[..rep.reached] {
            if !not_done.contains(&op.src) {
                s.sel.marked[op.file] = false;
            }
        }
        Ok(json!({
            "batch": rep.batch_id,
            "done": rep.done,
            "bytes": rep.bytes,
            "changed": changed,
            "skipped": rep.skipped.iter().chain(rep.failed.iter()).map(|(p, why)| json!({ "path": p, "why": why })).collect::<Vec<_>>(),
            "warnings": plan.warnings,
        }))
    })
}

/// Past batches, newest first.
pub fn history() -> Result<Value, String> {
    let j = Journal::open_default().map_err(|e| e.to_string())?;
    Ok(json!(j.batches(100)))
}

pub fn undo(batch: i64) -> Result<Value, String> {
    let mut j = Journal::open_default().map_err(|e| e.to_string())?;
    let rep = exec::undo(&mut j, batch).map_err(|e| e.to_string())?;
    Ok(json!(rep))
}

// ---------------------------------------------------------------------------------------------
// JNI entry points: thin wrappers that turn results into JSON text ({"error": ...} on failure).

fn reply(env: &mut JNIEnv, r: Result<Value, String>) -> jstring {
    let v = r.unwrap_or_else(|e| json!({ "error": e }));
    env.new_string(v.to_string()).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn text(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|s| s.into()).unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_init(mut env: JNIEnv, _: JClass, files: JString, cache: JString) {
    let (files, cache) = (text(&mut env, &files), text(&mut env, &cache));
    init(&files, &cache);
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_scan(mut env: JNIEnv, _: JClass, request: JString) -> jstring {
    let request = text(&mut env, &request);
    let r = scan(&request);
    reply(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_progress(mut env: JNIEnv, _: JClass) -> jstring {
    reply(&mut env, Ok(progress()))
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_cancel(_: JNIEnv, _: JClass) {
    cancel();
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_groups(mut env: JNIEnv, _: JClass, from: jint, count: jint) -> jstring {
    let r = groups(from.max(0) as usize, count.max(0) as usize);
    reply(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_setMarked(mut env: JNIEnv, _: JClass, file: jint, marked: jboolean) -> jstring {
    let r = set_marked(file.max(0) as usize, marked != 0);
    reply(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_setKeeper(mut env: JNIEnv, _: JClass, group: jint, file: jint) -> jstring {
    let r = set_group_keeper(group.max(0) as usize, file.max(0) as usize);
    reply(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_apply(mut env: JNIEnv, _: JClass, action: JString, dest: JString) -> jstring {
    let (action, dest) = (text(&mut env, &action), text(&mut env, &dest));
    let r = apply(&action, &dest);
    reply(&mut env, r)
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_history(mut env: JNIEnv, _: JClass) -> jstring {
    reply(&mut env, history())
}

#[no_mangle]
pub extern "system" fn Java_dev_deduper_android_Native_undo(mut env: JNIEnv, _: JClass, batch: jni::sys::jlong) -> jstring {
    let r = undo(batch);
    reply(&mut env, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_select_move_and_undo_through_the_bridge() {
        let t = std::env::temp_dir().join(format!("deduper-android-test-{}", std::process::id()));
        let (files, cache, pics) = (t.join("files"), t.join("cache"), t.join("Pictures"));
        for d in [&files, &cache, &pics] {
            std::fs::create_dir_all(d).unwrap();
        }
        init(files.to_str().unwrap(), cache.to_str().unwrap());
        let blob: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(pics.join("a.bin"), &blob).unwrap();
        std::fs::write(pics.join("a copy.bin"), &blob).unwrap();

        let s = scan(&json!({ "roots": [pics] }).to_string()).unwrap();
        assert_eq!(s["groups"], 1);
        assert_eq!(s["selected"], 1, "the copy is selected, the original kept");
        let g = groups(0, 10).unwrap();
        let marked: Vec<&Value> = g[0]["files"].as_array().unwrap().iter().filter(|f| f["marked"] == true).collect();
        assert!(marked[0]["path"].as_str().unwrap().ends_with("a copy.bin"));

        let rep = apply("move", t.join("dupes-found").to_str().unwrap()).unwrap();
        assert_eq!(rep["done"], 1, "{}", rep);
        assert!(!pics.join("a copy.bin").exists());
        let batch = rep["batch"].as_i64().unwrap();
        assert_eq!(history().unwrap()[0]["id"], batch);
        let u = undo(batch).unwrap();
        assert_eq!(u["restored"], 1, "{}", u);
        assert!(pics.join("a copy.bin").exists());
        std::fs::remove_dir_all(&t).unwrap();
    }
}
