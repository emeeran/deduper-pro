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
  deduper apply <REPORT.json> --action <A> [--execute]
                                          Act on a saved report
  deduper undo [--last | <BATCH_ID>]      Undo an action batch
  deduper history                         List past action batches
  deduper empty-old [--days N] [--execute]
                                          Permanently delete moved duplicates older than N days
                                          (default 30) from dupes-found; dry run unless --execute

SCAN OPTIONS:
  --ref <PATH>         Protected folder: matched against, never changed (repeatable)
  --mode <LIST>        exact,photos,music,videos,docs,names or all  (default: exact)
  --min-size <BYTES>   Ignore smaller files (default 1024)
  --exclude <GLOB>     Skip matching paths (repeatable)
  --hidden             Include hidden files
  --no-cache           Do not read or write the fingerprint cache
  --threads <N>        Worker threads (default: all cores)
  --json <FILE|->      Save the full report as JSON
  --quiet              Only print the summary line

ACTION OPTIONS:
  --action <A>         move | trash | delete | hardlink | symlink
  --to <DIR>           Destination for move (default ~/dupes-found)
  --similar            Also act on similar (not byte-identical) groups
  --prefer <PATH>      Keeper rule: prefer files under PATH (repeatable)
  --avoid <PATH>       Keeper rule: avoid keeping files under PATH (repeatable)
  --keep <RULE>        Extra keeper rule first: oldest|newest|shortest|largest|quality
  --execute            Actually change files (otherwise a dry run)

EXIT CODES: 0 no duplicates, 1 duplicates found, 2 error, 3 partial (some files skipped)
";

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
}

fn parse() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or_else(|| HELP.to_string())?;
    let mut a = Args {
        cmd, paths: vec![], refs: vec![], modes: None, min_size: None, excludes: vec![], hidden: false, no_cache: false,
        threads: None, json: None, quiet: false, action: None, to: None, similar: false, prefer: vec![], avoid: vec![],
        keep: None, execute: false, last: false, days: None,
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
            "-h" | "--help" => return Err(HELP.into()),
            s if s.starts_with("--") => return Err(format!("unknown option {}\n\n{}", s, HELP)),
            _ => a.paths.push(x),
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

fn act(r: &ScanResult, a: &Args, action: Action) -> Result<i32, String> {
    let rules = rules_from(a)?;
    let sel = auto_select(r, &rules, a.similar);
    let plan = build_plan(r, &sel, action, false)?;
    for w in &plan.warnings {
        eprintln!("warning: {}", w);
    }
    if plan.ops.is_empty() {
        println!("Nothing to do.");
        return Ok(0);
    }
    if !a.execute {
        println!("\nDRY RUN: {} (add --execute to run)", plan.summary());
        if plan.dest_roots.len() > 1 {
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
            let quiet = a.quiet;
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
            if a.json.as_deref() != Some("-") {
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
            let r: ScanResult = serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let action = action_from(&a)?.ok_or("apply needs --action")?;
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
                println!("\nDRY RUN: would permanently delete {} ({} batches older than {} days). Add --execute to empty them.", fmt_size(total), stale.len(), days);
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
                println!("{:>5}  {}  {:<9} {:>4} files  {:>9}  {}  {}", b.id, b.created, b.action, b.ops_done, fmt_size(b.bytes as u64), b.state, b.dirs.join(", "));
            }
            stale_hint(&j);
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
