//! deduper: command-line front end. Dry run by default; --execute changes files.
use deduper_core::exec::{self, Journal};
use deduper_core::plan::{build_plan, Action};
use deduper_core::rules::{auto_select, default_rules, Rule};
use deduper_core::{engine, fmt_size, MatchKind, Modes, Root, ScanOptions, ScanResult};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const HELP: &str = "deduper - find and remove duplicate files safely

USAGE:
  deduper scan <PATH>... [options]        Find duplicates (never changes files)
  deduper scan <PATH>... --action <A> [--execute]
                                          Find, auto-select and act (dry run unless --execute)
  deduper apply <FILE.json> --action <A> [--execute]
                                          Act on a saved report (--json) or a review saved in
                                          the app (uses its selection and excluded groups)
  deduper saved                           List reviews saved in the app for later
  deduper undo [--last | <BATCH_ID>]      Undo an action batch
  deduper history                         List past action batches
  deduper empty-old [--days N] [--execute]
                                          Permanently delete moved duplicates older than N days
                                          (default 30) from dupes-found; dry run unless --execute
  deduper tidy <PATH>... [--execute]      Find empty folders, empty files and broken links;
                                          with --execute move them to the Trash (undoable)
  deduper restore <BATCH_FOLDER> [--execute]
                                          Put files back using a batch's MANIFEST.jsonl (works
                                          even without the journal)
  deduper cloud [list]                    Cloud drives set up in rclone (scan them as NAME:folder)
  deduper cloud connect <NAME> <TYPE>     Sign in to a new drive: drive (Google Drive), onedrive,
                                          dropbox, box, pcloud, mega (opens your browser)
  deduper cache [stats|clear]             Fingerprint cache size, or empty it
  deduper scheduled-check                 Scan the app's saved folders and notify when there is
                                          new duplicate space (used by the weekly timer)
  deduper completions <bash|zsh|fish>     Print a shell completion script
  deduper --version

SCAN OPTIONS:
  --ref <PATH>         Protected folder: matched against, never changed (repeatable)
  --mode <LIST>        exact,photos,music,videos,docs,names or all  (default: exact)
  --min-size <BYTES>   Ignore smaller files (default 1024)
  --exclude <GLOB>     Skip matching paths (repeatable)
  --hidden             Include hidden files
  --no-cache           Do not read or write the fingerprint cache
  --threads <N>        Worker threads (default: all cores)
  --json <FILE|->      Save the full report as JSON
  --format <F>         Output: text (default), csv (one row per file in a group), json
  --quiet              Only print the summary line

ACTION OPTIONS:
  --action <A>         move | trash | delete | hardlink | symlink | reflink
  --to <DIR>           Destination for move (default ~/dupes-found)
  --similar            Also act on similar (not byte-identical) groups
  --prefer <PATH>      Keeper rule: prefer files under PATH (repeatable)
  --avoid <PATH>       Keeper rule: avoid keeping files under PATH (repeatable)
  --keep <RULE>        Extra keeper rule first: oldest|newest|shortest|largest|quality
  --execute            Actually change files (otherwise a dry run)

CLOUD DRIVES: any rclone remote works as a PATH, e.g. deduper scan gdrive:Photos --ref gdrive:Library.
  Files are compared by the checksums the provider keeps (nothing is downloaded); exact copies
  only. --action move moves them to dupes-found/ inside the scanned folder on the same drive
  (server side, undoable); other actions are refused.

CONFIG: ~/.config/deduper/config.toml sets defaults, for example
  mode = 'exact,photos'   min_size = 4096   exclude = ['*.tmp', 'Steam']
  ref = ['~/Pictures/Library']   action = 'move'   to = '~/dupes-found'   keep = 'oldest'
Command-line options win over the file.

EXIT CODES: 0 no duplicates, 1 duplicates found, 2 error, 3 partial (some files skipped)
";

/// Defaults from ~/.config/deduper/config.toml.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Config {
    mode: Option<String>,
    min_size: Option<u64>,
    exclude: Vec<String>,
    #[serde(rename = "ref")]
    refs: Vec<String>,
    hidden: Option<bool>,
    threads: Option<usize>,
    action: Option<String>,
    to: Option<String>,
    keep: Option<String>,
    similar: Option<bool>,
}

fn expand(p: &str) -> String {
    match (p.strip_prefix("~/"), deduper_core::paths::home()) {
        (Some(rest), Some(h)) => h.join(rest).to_string_lossy().into_owned(),
        _ => p.to_string(),
    }
}

fn load_config() -> Result<Config, String> {
    let Some(dir) = deduper_core::paths::config_dir() else { return Ok(Config::default()) };
    let path = dir.join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {}", path.display(), e)),
        Err(_) => Ok(Config::default()),
    }
}

struct Args {
    cmd: String,
    paths: Vec<String>,
    refs: Vec<String>,
    modes: Option<String>,
    min_size: Option<u64>,
    excludes: Vec<String>,
    hidden: bool,
    no_cache: bool,
    threads: Option<usize>,
    json: Option<String>,
    quiet: bool,
    action: Option<String>,
    to: Option<String>,
    similar: bool,
    prefer: Vec<String>,
    avoid: Vec<String>,
    keep: Option<String>,
    execute: bool,
    last: bool,
    days: Option<i64>,
    format: Option<String>,
}

fn parse() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or_else(|| HELP.to_string())?;
    if cmd == "-V" || cmd == "--version" {
        return Err(format!("deduper {}", env!("CARGO_PKG_VERSION")));
    }
    let mut a = Args {
        cmd,
        paths: vec![],
        refs: vec![],
        modes: None,
        min_size: None,
        excludes: vec![],
        hidden: false,
        no_cache: false,
        threads: None,
        json: None,
        quiet: false,
        action: None,
        to: None,
        similar: false,
        prefer: vec![],
        avoid: vec![],
        keep: None,
        execute: false,
        last: false,
        days: None,
        format: None,
    };
    while let Some(x) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{} needs a value", name));
        match x.as_str() {
            "--ref" => a.refs.push(val("--ref")?),
            "--mode" => a.modes = Some(val("--mode")?),
            "--min-size" => a.min_size = Some(val("--min-size")?.parse().map_err(|_| "bad --min-size")?),
            "--exclude" => a.excludes.push(val("--exclude")?),
            "--hidden" => a.hidden = true,
            "--no-cache" => a.no_cache = true,
            "--threads" => a.threads = Some(val("--threads")?.parse().map_err(|_| "bad --threads")?),
            "--json" => a.json = Some(val("--json")?),
            "--quiet" | "-q" => a.quiet = true,
            "--action" => a.action = Some(val("--action")?),
            "--to" => a.to = Some(val("--to")?),
            "--similar" => a.similar = true,
            "--prefer" => a.prefer.push(val("--prefer")?),
            "--avoid" => a.avoid.push(val("--avoid")?),
            "--keep" => a.keep = Some(val("--keep")?),
            "--execute" => a.execute = true,
            "--last" => a.last = true,
            "--days" => a.days = Some(val("--days")?.parse().map_err(|_| "bad --days")?),
            "--format" => a.format = Some(val("--format")?),
            "-V" | "--version" => return Err(format!("deduper {}", env!("CARGO_PKG_VERSION"))),
            "-h" | "--help" => return Err(HELP.into()),
            s if s.starts_with("--") => return Err(format!("unknown option {}\n\n{}", s, HELP)),
            _ => a.paths.push(x),
        }
    }
    // Fill gaps from the config file (command-line options win).
    if matches!(a.cmd.as_str(), "scan" | "apply" | "tidy") {
        let c = load_config()?;
        if a.modes.is_none() {
            a.modes = c.mode;
        }
        if a.min_size.is_none() {
            a.min_size = c.min_size;
        }
        a.excludes.extend(c.exclude.iter().map(|e| expand(e)));
        if a.refs.is_empty() {
            a.refs = c.refs.iter().map(|r| expand(r)).collect();
        }
        a.hidden |= c.hidden.unwrap_or(false);
        if a.threads.is_none() {
            a.threads = c.threads;
        }
        if a.to.is_none() {
            a.to = c.to.map(|t| expand(&t));
        }
        if a.keep.is_none() {
            a.keep = c.keep;
        }
        a.similar |= c.similar.unwrap_or(false);
        if a.action.is_none() && a.execute {
            a.action = c.action;
        }
    }
    Ok(a)
}

fn rules_from(a: &Args) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    for p in &a.prefer {
        rules.push(Rule::PreferPath(abs(p)));
    }
    for p in &a.avoid {
        rules.push(Rule::AvoidPath(abs(p)));
    }
    if let Some(k) = &a.keep {
        rules.push(match k.as_str() {
            "oldest" => Rule::Oldest,
            "newest" => Rule::Newest,
            "shortest" => Rule::ShortestPath,
            "largest" => Rule::Largest,
            "quality" => Rule::HighestQuality,
            _ => return Err(format!("unknown --keep rule {}", k)),
        });
    }
    rules.extend(default_rules());
    Ok(rules)
}

fn abs(p: &str) -> String {
    std::fs::canonicalize(p).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string())
}

fn action_from(a: &Args) -> Result<Option<Action>, String> {
    Ok(match a.action.as_deref() {
        None => None,
        Some("move") => Some(Action::MoveTo(a.to.as_ref().map(PathBuf::from).unwrap_or_else(deduper_core::paths::default_dupes_dir))),
        Some("trash") => Some(Action::Trash),
        Some("delete") => Some(Action::Delete),
        Some("hardlink") => Some(Action::Hardlink),
        Some("reflink") => Some(Action::Reflink),
        Some("symlink") => Some(Action::Symlink),
        Some(x) => return Err(format!("unknown action {}", x)),
    })
}

fn print_groups(r: &ScanResult, quiet: bool) {
    if !quiet {
        for (gi, g) in r.groups.iter().enumerate().take(200) {
            let kind = match g.kind {
                MatchKind::Exact => "identical".to_string(),
                MatchKind::Similar => format!("similar {}% ({})", g.score, g.detector),
            };
            println!("\nGroup {} · {} · {}", gi + 1, kind, fmt_size(r.files[g.members[0]].size));
            for &m in &g.members {
                let f = &r.files[m];
                println!("  {}{}", if f.reference { "[protected] " } else { "" }, f.path.display());
            }
        }
        if r.groups.len() > 200 {
            println!("\n... and {} more groups (use --json for all)", r.groups.len() - 200);
        }
        if !r.folders.is_empty() {
            println!("\nDuplicate folders (same contents):");
            for (i, g) in r.folders.iter().enumerate().take(50) {
                println!("\nFolder group {} · {} files · {} each", i + 1, g.files, fmt_size(g.bytes));
                for d in &g.dirs {
                    println!("  {}/", d.display());
                }
            }
        }
        for n in &r.notes {
            eprintln!("note: {}", n);
        }
        if !r.errors.is_empty() {
            eprintln!("\n{} files could not be read or analyzed (see --json for details)", r.errors.len());
        }
    }
    let dupes: usize = r.groups.iter().map(|g| g.members.len() - 1).sum();
    println!(
        "\n{} files scanned ({}) in {:.1}s · {} groups · {} duplicate files · {} reclaimable",
        r.stats.files_seen,
        fmt_size(r.stats.bytes_seen),
        r.stats.elapsed_ms as f64 / 1000.0,
        r.groups.len(),
        dupes,
        fmt_size(r.reclaimable())
    );
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// "2026-11-26 14:05" in local time.
fn local_time(secs: i64) -> String {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes into our zeroed struct and reads the time value we pass.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return secs.to_string();
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

fn print_csv(r: &ScanResult) {
    println!("group,kind,score,detector,path,size,mtime_ns,protected,width,height,duration_s,bitrate_kbps");
    for (gi, g) in r.groups.iter().enumerate() {
        for &m in &g.members {
            let f = &r.files[m];
            println!(
                "{},{},{},{},{},{},{},{},{},{},{},{}",
                gi + 1,
                match g.kind {
                    MatchKind::Exact => "identical",
                    MatchKind::Similar => "similar",
                },
                g.score,
                g.detector,
                csv_field(&f.path.to_string_lossy()),
                f.size,
                f.mtime_ns,
                f.reference,
                f.media.width.map(|v| v.to_string()).unwrap_or_default(),
                f.media.height.map(|v| v.to_string()).unwrap_or_default(),
                f.media.duration_s.map(|v| format!("{:.1}", v)).unwrap_or_default(),
                f.media.bitrate_kbps.map(|v| v.to_string()).unwrap_or_default(),
            );
        }
    }
}

const BASH_COMPLETION: &str = r#"_deduper() {
    local cur prev cmds opts
    cur="${COMP_WORDS[COMP_CWORD]}"; prev="${COMP_WORDS[COMP_CWORD-1]}"
    cmds="scan apply undo history empty-old tidy restore saved cloud cache scheduled-check completions help"
    opts="--ref --mode --min-size --exclude --hidden --no-cache --threads --json --format --quiet --action --to --similar --prefer --avoid --keep --execute --last --days --version --help"
    case "$prev" in
        --mode) COMPREPLY=($(compgen -W "exact photos music videos docs names all" -- "$cur")); return;;
        --action) COMPREPLY=($(compgen -W "move trash delete hardlink symlink reflink" -- "$cur")); return;;
        --keep) COMPREPLY=($(compgen -W "oldest newest shortest largest quality" -- "$cur")); return;;
        --format) COMPREPLY=($(compgen -W "text csv json" -- "$cur")); return;;
        cache) COMPREPLY=($(compgen -W "stats clear" -- "$cur")); return;;
        cloud) COMPREPLY=($(compgen -W "list connect" -- "$cur")); return;;
        completions) COMPREPLY=($(compgen -W "bash zsh fish" -- "$cur")); return;;
        --ref|--to|--prefer|--avoid|--json) COMPREPLY=($(compgen -d -- "$cur")); return;;
    esac
    if [ "$COMP_CWORD" -eq 1 ]; then COMPREPLY=($(compgen -W "$cmds" -- "$cur")); return; fi
    if [[ "$cur" == -* ]]; then COMPREPLY=($(compgen -W "$opts" -- "$cur")); else COMPREPLY=($(compgen -d -- "$cur")); fi
}
complete -F _deduper deduper
"#;

const ZSH_COMPLETION: &str = r#"#compdef deduper
_deduper() {
  local -a cmds
  cmds=(scan apply undo history empty-old tidy restore saved cloud cache scheduled-check completions help)
  _arguments -C \
    '1:command:($cmds)' \
    '--ref[protected folder]:folder:_files -/' \
    '--mode[scan modes]:mode:(exact photos music videos docs names all)' \
    '--min-size[ignore smaller files]:bytes:' \
    '--exclude[skip paths]:glob:' \
    '--hidden[include hidden files]' \
    '--no-cache[do not use the cache]' \
    '--threads[worker threads]:n:' \
    '--json[save report]:file:_files' \
    '--format[output format]:format:(text csv json)' \
    '--quiet[summary only]' \
    '--action[action]:action:(move trash delete hardlink symlink reflink)' \
    '--to[destination]:folder:_files -/' \
    '--similar[act on similar groups]' \
    '--prefer[keep files under]:folder:_files -/' \
    '--avoid[avoid keeping files under]:folder:_files -/' \
    '--keep[keeper rule]:rule:(oldest newest shortest largest quality)' \
    '--execute[change files]' \
    '--days[age in days]:days:' \
    '*:folder:_files -/'
}
_deduper "$@"
"#;

const FISH_COMPLETION: &str = r#"complete -c deduper -f
complete -c deduper -n __fish_use_subcommand -a "scan apply undo history empty-old tidy restore saved cloud cache scheduled-check completions help"
complete -c deduper -l ref -r -a "(__fish_complete_directories)" -d "Protected folder"
complete -c deduper -l mode -x -a "exact photos music videos docs names all" -d "Scan modes"
complete -c deduper -l min-size -x -d "Ignore smaller files"
complete -c deduper -l exclude -x -d "Skip matching paths"
complete -c deduper -l hidden -d "Include hidden files"
complete -c deduper -l no-cache -d "Do not use the cache"
complete -c deduper -l threads -x -d "Worker threads"
complete -c deduper -l json -r -d "Save the report as JSON"
complete -c deduper -l format -x -a "text csv json" -d "Output format"
complete -c deduper -l quiet -d "Summary only"
complete -c deduper -l action -x -a "move trash delete hardlink symlink reflink" -d "What to do"
complete -c deduper -l to -r -a "(__fish_complete_directories)" -d "Destination for move"
complete -c deduper -l similar -d "Also act on similar groups"
complete -c deduper -l prefer -r -a "(__fish_complete_directories)" -d "Prefer keeping files here"
complete -c deduper -l avoid -r -a "(__fish_complete_directories)" -d "Avoid keeping files here"
complete -c deduper -l keep -x -a "oldest newest shortest largest quality" -d "Keeper rule"
complete -c deduper -l execute -d "Actually change files"
complete -c deduper -l days -x -d "Age in days"
complete -c deduper -n "__fish_seen_subcommand_from cache" -a "stats clear"
complete -c deduper -n "__fish_seen_subcommand_from completions" -a "bash zsh fish"
complete -c deduper -n "__fish_seen_subcommand_from scan tidy" -a "(__fish_complete_directories)"
"#;

/// Scan the folders saved by the desktop app; notify when reclaimable space grew since last time.
fn scheduled_check() -> Result<i32, String> {
    let cfg = deduper_core::paths::config_dir().ok_or("no config dir")?.join("settings.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).map_err(|_| "the desktop app has no saved folders yet")?).map_err(|e| e.to_string())?;
    let mut opts = ScanOptions::default();
    for r in v["roots"].as_array().cloned().unwrap_or_default() {
        if let (Some(p), Some(prot)) = (r[0].as_str(), r[1].as_bool()) {
            opts.roots.push(Root { path: p.into(), reference: prot });
        }
    }
    if opts.roots.is_empty() {
        return Err("no folders saved in the desktop app".into());
    }
    for e in v["excludes"].as_array().cloned().unwrap_or_default() {
        if let Some(e) = e.as_str() {
            opts.excludes.push(e.to_string());
        }
    }
    if let Some(m) = v["min_size"].as_u64() {
        opts.min_size = m.max(1);
    }
    opts.low_priority = true;
    let cancel = AtomicBool::new(false);
    let r = engine::scan(&opts, &cancel, &|_| {});
    let now = r.reclaimable();
    let state = deduper_core::paths::data_home().ok_or("no data dir")?.join("deduper").join("last-check.json");
    let before = std::fs::read_to_string(&state)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["reclaimable"].as_u64())
        .unwrap_or(0);
    let _ = std::fs::create_dir_all(state.parent().unwrap());
    let _ = std::fs::write(&state, serde_json::json!({ "reclaimable": now, "groups": r.groups.len() }).to_string());
    println!("{} groups · {} reclaimable (last check: {})", r.groups.len(), fmt_size(now), fmt_size(before));
    if now > before + 50 * 1024 * 1024 {
        if let Some(ns) = deduper_core::similar::tools::notify_send() {
            let _ = std::process::Command::new(ns)
                .args(["--app-name=Deduper", "--icon=dev.deduper.Deduper", "Duplicates are piling up"])
                .arg(format!("{} could be freed in your folders. Open Deduper to review.", fmt_size(now)))
                .status();
        }
    }
    Ok(0)
}

/// Move files back to where a batch's MANIFEST.jsonl says they came from.
fn restore(dir: &str, execute: bool) -> Result<i32, String> {
    let man = PathBuf::from(dir).join("MANIFEST.jsonl");
    let text = std::fs::read_to_string(&man).map_err(|e| format!("{}: {}", man.display(), e))?;
    let (mut ok, mut skipped) = (0, 0);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let (Some(orig), Some(moved)) = (v["original"].as_str(), v["moved_to"].as_str()) else { continue };
        let (orig, moved) = (PathBuf::from(orig), PathBuf::from(moved));
        if !moved.exists() {
            eprintln!("  skip {}: no longer in dupes-found", orig.display());
            skipped += 1;
            continue;
        }
        if orig.symlink_metadata().is_ok() {
            eprintln!("  skip {}: something already exists there", orig.display());
            skipped += 1;
            continue;
        }
        if !execute {
            println!("  {} -> {}", moved.display(), orig.display());
            ok += 1;
            continue;
        }
        if let Some(p) = orig.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        match exec::move_file(&moved, &orig) {
            Ok(()) => ok += 1,
            Err(e) => {
                eprintln!("  failed {}: {}", orig.display(), e);
                skipped += 1;
            }
        }
    }
    if execute {
        println!("Restored {} files ({} skipped).", ok, skipped);
    } else {
        println!("\nDRY RUN: would restore {} files ({} skipped). Add --execute to restore.", ok, skipped);
    }
    Ok(if skipped > 0 { 3 } else { 0 })
}

fn act(r: &ScanResult, a: &Args, action: Action) -> Result<i32, String> {
    let rules = rules_from(a)?;
    let sel = auto_select(r, &rules, a.similar);
    act_on(r, &sel, a, action)
}

fn act_on(r: &ScanResult, sel: &deduper_core::rules::Selection, a: &Args, action: Action) -> Result<i32, String> {
    let plan = build_plan(r, sel, action, false)?;
    for w in &plan.warnings {
        eprintln!("warning: {}", w);
    }
    if plan.ops.is_empty() {
        println!("Nothing to do.");
        return Ok(0);
    }
    if !a.execute {
        println!("\nDRY RUN: {} (add --execute to run)", plan.summary());
        if plan.dest_roots.len() > 1 || deduper_core::cloud::is_cloud_plan(&plan) {
            println!("Duplicates stay on their own drive: {}", plan.dest_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
        }
        for op in plan.ops.iter().take(50) {
            match &op.dst {
                Some(d) => println!("  {} -> {}", op.src.display(), d.display()),
                None => println!("  {}  (keeping {})", op.src.display(), op.keeper.display()),
            }
        }
        if plan.ops.len() > 50 {
            println!("  ... and {} more", plan.ops.len() - 50);
        }
        return Ok(1);
    }
    let mut j = Journal::open_default().map_err(|e| e.to_string())?;
    let cancel = AtomicBool::new(false);
    let rep = exec::execute(&plan, &mut j, &cancel, &|_, _| {}).map_err(|e| e.to_string())?;
    println!("{}: {} files, {} (batch {}). Undo with: deduper undo {}", plan.action.verb(), rep.done, fmt_size(rep.bytes), rep.batch_id, rep.batch_id);
    for (p, why) in rep.skipped.iter().chain(rep.failed.iter()) {
        eprintln!("  skipped {}: {}", p.display(), why);
    }
    Ok(if rep.skipped.is_empty() && rep.failed.is_empty() { 0 } else { 3 })
}

/// Remind about moved duplicates that have sat in dupes-found past the stale threshold.
fn stale_hint(j: &Journal) {
    let days = deduper_core::paths::stale_days();
    let stale = j.stale_batches(days);
    if !stale.is_empty() {
        let total: u64 = stale.iter().map(|s| s.bytes).sum();
        eprintln!("note: {} in dupes-found is older than {} days. Review and empty it with: deduper empty-old", fmt_size(total), days);
    }
}

fn run() -> Result<i32, String> {
    let a = parse()?;
    match a.cmd.as_str() {
        "scan" => {
            if a.paths.is_empty() {
                return Err("scan needs at least one PATH".into());
            }
            let mut opts = ScanOptions::default();
            opts.roots = a.paths.iter().map(|p| Root { path: p.into(), reference: false }).collect();
            opts.roots.extend(a.refs.iter().map(|p| Root { path: p.into(), reference: true }));
            if let Some(m) = &a.modes {
                let mut modes = Modes { exact: false, ..Default::default() };
                for x in m.split(',') {
                    match x.trim() {
                        "exact" => modes.exact = true,
                        "photos" | "image" | "images" => modes.photos = true,
                        "music" | "audio" => modes.music = true,
                        "videos" | "video" => modes.videos = true,
                        "docs" | "documents" | "ebooks" => modes.documents = true,
                        "names" => modes.names = true,
                        "all" => modes = Modes { exact: true, photos: true, music: true, videos: true, documents: true, names: true },
                        o => return Err(format!("unknown mode {}", o)),
                    }
                }
                opts.modes = modes;
            }
            if let Some(s) = a.min_size {
                opts.min_size = s;
            }
            opts.excludes.extend(a.excludes.iter().cloned());
            opts.include_hidden = a.hidden;
            opts.threads = a.threads;
            if a.no_cache {
                opts.cache_path = None;
            }
            let action = action_from(&a)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let quiet = a.quiet || a.format.is_some();
            let r = engine::scan(&opts, &cancel, &move |p| {
                if !quiet && p.stage != deduper_core::Stage::Done {
                    eprint!("\r\x1b[K{} {} / {}", p.stage.label(), p.done, p.total);
                }
            });
            if !quiet {
                eprint!("\r\x1b[K");
            }
            if let Some(j) = &a.json {
                let s = serde_json::to_string_pretty(&r).map_err(|e| e.to_string())?;
                if j == "-" {
                    println!("{}", s);
                } else {
                    std::fs::write(j, s).map_err(|e| e.to_string())?;
                }
            }
            if a.format.as_deref() == Some("json") && a.json.is_none() {
                println!("{}", serde_json::to_string_pretty(&r).map_err(|e| e.to_string())?);
            } else if a.format.as_deref() == Some("csv") {
                print_csv(&r);
            } else if a.json.as_deref() != Some("-") {
                print_groups(&r, a.quiet);
                if !a.quiet {
                    if let Ok(j) = Journal::open_default() {
                        stale_hint(&j);
                    }
                }
            }
            match action {
                Some(act_) => act(&r, &a, act_),
                None => Ok(if r.groups.is_empty() { 0 } else { 1 }),
            }
        }
        "apply" => {
            let path = a.paths.first().ok_or("apply needs a report file")?;
            let action = action_from(&a)?.ok_or("apply needs --action")?;
            let txt = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            if txt.contains(deduper_core::saved::FORMAT) {
                // A review saved in the app: act on its selection (re-checked against the disk),
                // unless keeper rules were given on the command line.
                let mut rev = deduper_core::saved::load(std::path::Path::new(path))?;
                let fr = rev.refresh();
                if !fr.is_clean() {
                    eprintln!(
                        "note: since it was saved, {} files are gone and {} changed; those are left alone ({} groups excluded, {} removed).",
                        fr.gone, fr.changed, fr.groups_excluded, fr.groups_dropped
                    );
                }
                if a.prefer.is_empty() && a.avoid.is_empty() && a.keep.is_none() && !a.similar {
                    return act_on(&rev.result, &rev.selection, &a, action);
                }
                let mut sel = auto_select(&rev.result, &rules_from(&a)?, a.similar);
                deduper_core::saved::apply_exclusions(&rev.result, &mut sel, &rev.excluded.iter().copied().collect());
                return act_on(&rev.result, &sel, &a, action);
            }
            let r: ScanResult = serde_json::from_str(&txt).map_err(|e| e.to_string())?;
            act(&r, &a, action)
        }
        "undo" => {
            let mut j = Journal::open_default().map_err(|e| e.to_string())?;
            let id = match a.paths.first() {
                Some(id) => id.parse().map_err(|_| "batch id must be a number")?,
                None => j.last_undoable().ok_or("nothing to undo")?,
            };
            let _ = a.last;
            let rep = exec::undo(&mut j, id).map_err(|e| e.to_string())?;
            println!("Restored {} files from batch {}.", rep.restored, id);
            for (p, why) in &rep.skipped {
                eprintln!("  not restored {}: {}", p.display(), why);
            }
            Ok(if rep.skipped.is_empty() { 0 } else { 3 })
        }
        "empty-old" => {
            let mut j = Journal::open_default().map_err(|e| e.to_string())?;
            let days = a.days.unwrap_or_else(deduper_core::paths::stale_days);
            let stale = j.stale_batches(days);
            if stale.is_empty() {
                println!("Nothing in dupes-found is older than {} days.", days);
                return Ok(0);
            }
            let total: u64 = stale.iter().map(|s| s.bytes).sum();
            for s in &stale {
                println!("  batch {:>4}  {:>5} files  {:>9}  {}", s.info.id, s.files, fmt_size(s.bytes), s.info.dirs.join(", "));
            }
            if !a.execute {
                println!(
                    "\nDRY RUN: would permanently delete {} ({} batches older than {} days). Add --execute to empty them.",
                    fmt_size(total),
                    stale.len(),
                    days
                );
                return Ok(1);
            }
            let mut code = 0;
            for s in &stale {
                let (n, bytes, kept) = j.empty_batch(s.info.id).map_err(|e| e.to_string())?;
                println!("Emptied batch {}: {} files, {} freed", s.info.id, n, fmt_size(bytes));
                for (p, why) in kept {
                    eprintln!("  kept {}: {}", p.display(), why);
                    code = 3;
                }
            }
            Ok(code)
        }
        "history" => {
            let j = Journal::open_default().map_err(|e| e.to_string())?;
            for b in j.batches(50) {
                println!(
                    "{:>5}  {}  {:<9} {:>4} files  {:>9}  {}  {}",
                    b.id,
                    local_time(b.created),
                    b.action,
                    b.ops_done,
                    fmt_size(b.bytes as u64),
                    b.state,
                    b.dirs.join(", ")
                );
            }
            stale_hint(&j);
            Ok(0)
        }
        "tidy" => {
            if a.paths.is_empty() {
                return Err("tidy needs at least one PATH".into());
            }
            let mut opts = ScanOptions::default();
            opts.roots = a.paths.iter().map(|p| Root { path: abs(p).into(), reference: false }).collect();
            opts.excludes.extend(a.excludes.iter().cloned());
            opts.include_hidden = a.hidden;
            let items = deduper_core::tidy::find(&opts);
            for it in &items {
                match &it.target {
                    Some(t) => println!("  {:<13} {} -> {}", it.kind.label(), it.path.display(), t.display()),
                    None => println!("  {:<13} {}", it.kind.label(), it.path.display()),
                }
            }
            if items.is_empty() {
                println!("Nothing to tidy.");
                return Ok(0);
            }
            if !a.execute {
                println!("\nDRY RUN: {} items would move to the Trash. Add --execute to do it.", items.len());
                return Ok(1);
            }
            let mut j = Journal::open_default().map_err(|e| e.to_string())?;
            let rep = deduper_core::tidy::trash(&items, &mut j).map_err(|e| e.to_string())?;
            println!("Moved {} items to the Trash (batch {}). Undo with: deduper undo {}", rep.done, rep.batch_id, rep.batch_id);
            for (p, why) in rep.skipped.iter().chain(rep.failed.iter()) {
                eprintln!("  not moved {}: {}", p.display(), why);
            }
            Ok(if rep.skipped.is_empty() && rep.failed.is_empty() { 0 } else { 3 })
        }
        "cloud" => match a.paths.first().map(|s| s.as_str()).unwrap_or("list") {
            "list" => {
                let rs = deduper_core::cloud::remotes()?;
                if rs.is_empty() {
                    println!("No cloud drives yet. Connect one with: deduper cloud connect gdrive drive");
                }
                for r in rs {
                    println!("{}:\t{}", r.name, r.label());
                }
                Ok(0)
            }
            "connect" => {
                let (Some(name), Some(kind)) = (a.paths.get(1), a.paths.get(2)) else {
                    return Err("usage: deduper cloud connect <NAME> <TYPE>  (TYPE: drive, onedrive, dropbox, box, pcloud, mega)".into());
                };
                if !deduper_core::cloud::supports(kind) {
                    return Err(format!("This rclone has no \"{}\" backend. Install rclone from rclone.org for it.", kind));
                }
                println!("A browser window opens to sign in. Come back here when it says Success.");
                deduper_core::cloud::connect(name, kind)?;
                println!("Connected. Scan it with: deduper scan {}:", name);
                Ok(0)
            }
            o => Err(format!("unknown cloud command {} (list or connect)", o)),
        },
        "saved" => {
            let list = deduper_core::saved::list();
            if list.is_empty() {
                println!("No saved results. Save a review in the app with Save for Later (Ctrl+S).");
            }
            for i in &list {
                println!(
                    "{}  {:<30} {:>4} groups  {:>5} selected ({})  {}",
                    local_time(i.saved_at),
                    i.title,
                    i.groups,
                    i.selected,
                    fmt_size(i.selected_bytes),
                    i.path.display()
                );
            }
            Ok(0)
        }
        "restore" => restore(a.paths.first().ok_or("restore needs a batch folder (the one holding MANIFEST.jsonl)")?, a.execute),
        "cache" => {
            let path = deduper_core::paths::cache_db().ok_or("no cache dir")?;
            match a.paths.first().map(|s| s.as_str()).unwrap_or("stats") {
                "stats" => {
                    let (rows, bytes) = deduper_core::cache::stats(&path);
                    println!("{} fingerprints · {} · {}", rows, fmt_size(bytes), path.display());
                    Ok(0)
                }
                "clear" => {
                    deduper_core::cache::clear(&path).map_err(|e| e.to_string())?;
                    println!("Fingerprint cache emptied. The next scan reads files again.");
                    Ok(0)
                }
                o => Err(format!("unknown cache command {} (stats or clear)", o)),
            }
        }
        "scheduled-check" => scheduled_check(),
        "completions" => {
            match a.paths.first().map(|s| s.as_str()) {
                Some("bash") => print!("{}", BASH_COMPLETION),
                Some("zsh") => print!("{}", ZSH_COMPLETION),
                Some("fish") => print!("{}", FISH_COMPLETION),
                _ => return Err("completions needs bash, zsh or fish".into()),
            }
            Ok(0)
        }
        "-V" | "--version" | "version" => {
            println!("deduper {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            print!("{}", HELP);
            Ok(0)
        }
        o => Err(format!("unknown command {}\n\n{}", o, HELP)),
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(2);
        }
    }
}
