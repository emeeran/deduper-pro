#!/usr/bin/env python3
"""End-to-end tests for the `deduper` CLI against a generated media library.

Every test works on a fresh copy of the fixture library inside an isolated HOME,
runs the real release binary, and checks the filesystem afterwards.

Usage: python3 tests/e2e/cli_e2e.py [path/to/deduper]
"""
import hashlib, json, os, shutil, subprocess, sys, tempfile, traceback

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.abspath(sys.argv[1]) if len(sys.argv) > 1 else os.path.join(REPO, "target/release/deduper")
WORK = tempfile.mkdtemp(prefix="deduper-e2e-")
PRISTINE = os.path.join(WORK, "pristine")
LIB = os.path.join(WORK, "lib")
HOME = os.path.join(WORK, "home")

def sh(*args, check=None, env_extra=None):
    env = dict(os.environ, HOME=HOME, XDG_DATA_HOME=os.path.join(HOME, ".local/share"), XDG_CACHE_HOME=os.path.join(HOME, ".cache"))
    env.pop("XDG_CONFIG_HOME", None)
    if env_extra:
        env.update(env_extra)
    p = subprocess.run([BIN, *args], capture_output=True, text=True, env=env)
    if check is not None and p.returncode != check:
        raise AssertionError(f"exit {p.returncode} (wanted {check}) for {args}\nstdout:\n{p.stdout[-3000:]}\nstderr:\n{p.stderr[-3000:]}")
    return p

def fresh():
    """Reset the library and HOME to pristine state."""
    for d in (LIB, HOME):
        shutil.rmtree(d, ignore_errors=True)
    shutil.copytree(PRISTINE, LIB, symlinks=True)
    # Recreate the hardlink and symlink inside the copy (copytree breaks hardlinks).
    os.remove(f"{LIB}/Docs/notes-hardlink.txt"); os.link(f"{LIB}/Docs/notes.txt", f"{LIB}/Docs/notes-hardlink.txt")
    os.remove(f"{LIB}/Docs/report-symlink.txt"); os.symlink(f"{LIB}/Docs/report.txt", f"{LIB}/Docs/report-symlink.txt")
    os.makedirs(HOME)

def snapshot(root):
    """Map relative path -> (sha256, mode) for every regular file; symlinks recorded by target."""
    out = {}
    for d, _, files in os.walk(root):
        for f in files:
            p = os.path.join(d, f)
            rel = os.path.relpath(p, root)
            if os.path.islink(p):
                out[rel] = ("link", os.readlink(p))
            else:
                st = os.stat(p)
                out[rel] = (hashlib.sha256(open(p, "rb").read()).hexdigest(), st.st_mode & 0o7777)
    return out

def rel(p):
    return os.path.relpath(p, LIB)

def report(*modes, refs=True):
    args = ["scan", LIB, "--mode", ",".join(modes), "--json", "-", "-q"]
    if refs:
        args += ["--ref", f"{LIB}/Protected"]
    p = sh(*args)
    assert p.returncode in (0, 1), p.stderr
    r = json.loads(p.stdout)
    groups = []
    for g in r["groups"]:
        groups.append({"kind": g["kind"], "detector": g["detector"], "score": g["score"], "files": sorted(rel(r["files"][m]["path"]) for m in g["members"])})
    return r, groups

def find_group(groups, member):
    for g in groups:
        if member in g["files"]:
            return g
    return None

# ---------------------------------------------------------------- tests

def test_exact_mode_groups():
    fresh()
    _, groups = report("exact")
    want = [
        sorted(["Photos/IMG_0001.jpg", "Backup/Photos/IMG_0001.jpg", "Downloads/IMG_0001 (1).jpg"]),
        sorted(["Photos/IMG_0002.jpg", "Downloads/IMG_0002.jpg", "Protected/IMG_0002.jpg"]),
        sorted(["Docs/report.txt", "Backup/report.txt"]),
    ]
    got = sorted(g["files"] for g in groups)
    assert got == sorted(want), f"exact groups:\n{json.dumps(got, indent=1)}"
    assert all(g["kind"] == "exact" and g["score"] == 100 for g in groups)
    flat = [f for g in groups for f in g["files"]]
    assert "Docs/report-symlink.txt" not in flat, "symlink must not be reported"
    assert "Docs/notes-hardlink.txt" not in flat, "hardlink must not be a duplicate group"

def test_photo_similarity():
    fresh()
    _, groups = report("photos")
    g = find_group(groups, "Photos/IMG_0001.jpg")
    assert g and g["kind"] == "similar", groups
    for f in ["Downloads/IMG_0001_small.jpg", "Backup/Photos/IMG_0001.png", "Backup/Photos/IMG_0001.jpg"]:
        assert f in g["files"], (f, g)
    for f in ["Photos/IMG_0002.jpg", "Photos/IMG_0003.jpg"]:
        assert f not in g["files"], f"{f} wrongly matched IMG_0001"
    assert find_group(groups, "Photos/IMG_0003.jpg") is None, "unrelated photo grouped"

def test_music_similarity():
    fresh()
    _, groups = report("music")
    g = find_group(groups, "Music/Song One.flac")
    assert g and g["detector"] == "audio", groups
    assert sorted(g["files"]) == sorted(["Music/Song One.flac", "Music/MP3/Song One.mp3", "Downloads/track01.mp3"]), g
    assert find_group(groups, "Music/Other Song.flac") is None

def test_video_similarity():
    fresh()
    _, groups = report("videos")
    g = find_group(groups, "Videos/holiday.mp4")
    assert g and sorted(g["files"]) == sorted(["Videos/holiday.mp4", "Downloads/holiday_small.mkv"]), groups
    assert find_group(groups, "Videos/other.mp4") is None

def test_document_similarity():
    fresh()
    _, groups = report("docs")
    g = find_group(groups, "Docs/report.txt")
    assert g and "Downloads/report-final.txt" in g["files"] and "Backup/report.txt" in g["files"], groups
    assert "Docs/notes.txt" not in g["files"]
    b = find_group(groups, "Books/Great Book.epub")
    assert b and "Downloads/great_book_v2.epub" in b["files"], groups

def test_dry_run_changes_nothing():
    fresh()
    before = snapshot(LIB)
    for action in ["move", "trash", "delete", "hardlink"]:
        p = sh("scan", LIB, "--mode", "exact", "--action", action, "-q")
        assert p.returncode == 1 and "DRY RUN" in p.stdout, (action, p.stdout, p.stderr)
    assert snapshot(LIB) == before, "dry run modified the library"
    assert not os.path.exists(os.path.join(HOME, "dupes-found")), "dry run created dupes-found"

def test_move_all_types_then_undo():
    fresh()
    before = snapshot(LIB)
    r, groups = report("all")
    dest = os.path.join(HOME, "dupes-found")
    p = sh("scan", LIB, "--ref", f"{LIB}/Protected", "--mode", "all", "--action", "move", "--similar", "--execute", "-q", check=0)
    after = snapshot(LIB)
    moved = [k for k in before if k not in after]
    assert len(moved) >= 10, f"expected many moves, got {moved}"
    # Every group still has at least one file on disk, and protected files are untouched.
    for g in groups:
        assert any(f in after for f in g["files"]), f"group lost every copy: {g}"
    assert "Protected/IMG_0002.jpg" in after
    # Each moved file sits under dupes-found with identical bytes, and the manifest lists it.
    batches = os.listdir(dest)
    assert len(batches) == 1
    batch = os.path.join(dest, batches[0])
    manifest = [json.loads(l) for l in open(os.path.join(batch, "MANIFEST.jsonl"))]
    assert len(manifest) == len(moved)
    for m in manifest:
        assert hashlib.sha256(open(m["moved_to"], "rb").read()).hexdigest() == before[rel(m["original"])][0]
        assert os.path.exists(m["keeper"]), "keeper missing"
    # Undo restores the library exactly.
    sh("undo", check=0)
    assert snapshot(LIB) == before, "undo did not restore the library exactly"

def test_trash_then_undo():
    fresh()
    before = snapshot(LIB)
    sh("scan", LIB, "--ref", f"{LIB}/Protected", "--action", "trash", "--execute", "-q", check=0)
    trash = os.path.join(HOME, ".local/share/Trash")
    infos = os.listdir(os.path.join(trash, "info"))
    # 2 extra IMG_0001 copies, 2 IMG_0002 copies (the protected one is kept), 1 report.txt copy.
    assert len(infos) == 5, infos
    for i in infos:
        txt = open(os.path.join(trash, "info", i)).read()
        assert txt.startswith("[Trash Info]") and "Path=/" in txt and "DeletionDate=" in txt
    sh("undo", check=0)
    assert snapshot(LIB) == before
    assert os.listdir(os.path.join(trash, "info")) == []

def test_hardlink_then_undo():
    fresh()
    before = snapshot(LIB)
    sh("scan", LIB, "--action", "hardlink", "--execute", "-q", check=0)
    a, b = os.stat(f"{LIB}/Docs/report.txt"), os.stat(f"{LIB}/Backup/report.txt")
    assert a.st_ino == b.st_ino, "files were not hardlinked"
    assert snapshot(LIB) == before, "hardlinking changed visible content"
    sh("undo", check=0)
    a, b = os.stat(f"{LIB}/Docs/report.txt"), os.stat(f"{LIB}/Backup/report.txt")
    assert a.st_ino != b.st_ino, "undo did not split the hardlink"
    assert snapshot(LIB) == before

def test_permanent_delete_exact_only():
    fresh()
    before = snapshot(LIB)
    sh("scan", LIB, "--ref", f"{LIB}/Protected", "--action", "delete", "--execute", "-q", check=0)
    after = snapshot(LIB)
    gone = sorted(k for k in before if k not in after)
    # Keepers: protected IMG_0002, one IMG_0001, one report.txt.
    assert "Protected/IMG_0002.jpg" in after
    assert sum(1 for k in after if k.endswith("IMG_0001.jpg") or k.endswith("IMG_0001 (1).jpg")) == 1, gone
    assert sum(1 for k in ["Docs/report.txt", "Backup/report.txt"] if k in after) == 1
    assert len(gone) == 5, gone
    h = sh("history", check=0).stdout
    assert "delete" in h

def test_similar_cannot_be_deleted_or_linked():
    fresh()
    before = snapshot(LIB)
    for action in ["delete", "hardlink"]:
        p = sh("scan", LIB, "--mode", "photos", "--action", action, "--similar", "--execute", "-q")
        assert p.returncode == 2 and "only looks similar" in p.stderr, (action, p.returncode, p.stderr)
    assert snapshot(LIB) == before

def test_changed_file_is_skipped():
    fresh()
    rep = os.path.join(WORK, "report.json")
    sh("scan", LIB, "--mode", "exact", "--json", rep, "-q", check=1)
    # Simulate the user editing a duplicate after the scan.
    target = f"{LIB}/Backup/report.txt"
    with open(target, "a") as f:
        f.write("\nedited after scan")
    p = sh("apply", rep, "--action", "trash", "--execute")
    assert p.returncode == 3, (p.returncode, p.stdout, p.stderr)
    assert "changed since the scan" in p.stderr, p.stderr
    assert os.path.exists(target) and open(target).read().endswith("edited after scan")

def test_missing_keeper_keeps_copy():
    fresh()
    rep = os.path.join(WORK, "report.json")
    sh("scan", LIB, "--mode", "exact", "--json", rep, "-q", check=1)
    r = json.load(open(rep))
    # Remove every keeper candidate of the report.txt group except one marked copy: the planner keeps
    # Docs/report.txt (shortest path); delete it behind the app's back.
    os.remove(f"{LIB}/Docs/report.txt")
    p = sh("apply", rep, "--action", "delete", "--execute")
    assert os.path.exists(f"{LIB}/Backup/report.txt"), "deleted the only remaining copy"
    assert "keeper is missing" in p.stderr or "gone since the scan" in p.stderr, p.stderr

def test_cache_matches_cold_scan():
    fresh()
    _, cold = report("all")
    _, warm = report("all")
    p = sh("scan", LIB, "--ref", f"{LIB}/Protected", "--mode", "all", "--json", "-", "-q", "--no-cache")
    nocache = sorted(sorted(rel(json.loads(p.stdout)["files"][m]["path"]) for m in g["members"]) for g in json.loads(p.stdout)["groups"])
    assert sorted(g["files"] for g in cold) == sorted(g["files"] for g in warm) == nocache

def test_exit_code_no_duplicates():
    fresh()
    d = os.path.join(WORK, "unique")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    for i in range(5):
        open(os.path.join(d, f"{i}.bin"), "wb").write(os.urandom(5000 + i))
    sh("scan", d, "-q", check=0)

def test_protected_root_only_group_hidden():
    fresh()
    # Only the protected folder has duplicates of itself: nothing to act on.
    os.makedirs(f"{LIB}/Protected/sub", exist_ok=True)
    shutil.copy2(f"{LIB}/Protected/IMG_0002.jpg", f"{LIB}/Protected/sub/again.jpg")
    p = sh("scan", f"{LIB}/Protected", "--ref", f"{LIB}/Protected", "--json", "-", "-q")
    assert json.loads(p.stdout)["groups"] == []

def test_system_paths_refused():
    fresh()
    p = sh("scan", "/etc", "/usr/share/doc", "--action", "trash", "--execute", "-q")
    assert p.returncode in (0, 2), p.stderr
    if p.returncode == 2:
        assert "system folder" in p.stderr, p.stderr

def test_per_drive_moves_then_undo():
    """A library on another filesystem gets its own dupes-found, so moves stay renames."""
    # Needs a second filesystem: DEDUPER_E2E_VOL (an empty writable dir on another drive), or root to mount a tmpfs.
    other = os.environ.get("DEDUPER_E2E_VOL")
    mounted = False
    if not other:
        if os.geteuid() != 0:
            print("      (skipped: set DEDUPER_E2E_VOL or run as root)"); return
        other = tempfile.mkdtemp(prefix="deduper-e2e-vol-", dir="/mnt")
        subprocess.run(["mount", "-t", "tmpfs", "tmpfs", other], check=True)
        mounted = True
    assert os.stat(other).st_dev != os.stat(HOME if os.path.exists(HOME) else WORK).st_dev, "DEDUPER_E2E_VOL is on the same drive"
    fresh()
    try:
        lib2 = os.path.join(other, "lib")
        shutil.copytree(f"{LIB}/Photos", f"{lib2}/Photos")
        shutil.copytree(f"{LIB}/Backup", f"{lib2}/Backup")
        before = snapshot(lib2)
        p = sh("scan", lib2, LIB, "--mode", "exact", "--action", "move", check=1)
        assert f"{other}/dupes-found" in p.stdout, p.stdout
        sh("scan", lib2, LIB, "--mode", "exact", "--action", "move", "--execute", "-q", check=0)
        vol_root = os.path.join(other, "dupes-found")
        # Files from the other drive went to a dupes-found on that drive, not to HOME.
        batch_dirs = os.listdir(vol_root)
        assert len(batch_dirs) == 1, batch_dirs
        man = [json.loads(l) for l in open(os.path.join(vol_root, batch_dirs[0], "MANIFEST.jsonl"))]
        assert man and all(m["original"].startswith(other) for m in man), man
        for m in man:
            assert os.stat(m["moved_to"]).st_dev == os.stat(other).st_dev
        home_root = os.path.join(HOME, "dupes-found")
        if os.path.isdir(home_root):
            for b in os.listdir(home_root):
                for l in open(os.path.join(home_root, b, "MANIFEST.jsonl")):
                    assert not json.loads(l)["original"].startswith(other)
        sh("undo", check=0)
        assert snapshot(lib2) == before, "undo did not restore the second drive"
    finally:
        if mounted:
            subprocess.run(["umount", other]); os.rmdir(other)
        else:
            shutil.rmtree(os.path.join(other, "lib"), ignore_errors=True)
            shutil.rmtree(os.path.join(other, "dupes-found"), ignore_errors=True)

def test_empty_old_batches():
    fresh()
    sh("scan", LIB, "--ref", f"{LIB}/Protected", "--mode", "exact", "--action", "move", "--execute", "-q", check=0)
    dest = os.path.join(HOME, "dupes-found")
    batch = os.path.join(dest, os.listdir(dest)[0])
    man = [json.loads(l) for l in open(os.path.join(batch, "MANIFEST.jsonl"))]
    assert len(man) >= 3
    # Not old yet: nothing to empty.
    sh("empty-old", check=0)
    old = {"DEDUPER_STALE_DAYS": "0"}
    # Dry run lists the batch but changes nothing.
    p = sh("empty-old", env_extra=old, check=1)
    assert all(os.path.exists(m["moved_to"]) for m in man), "dry run deleted files"
    # Break one keeper: delete it, and change another keeper's bytes.
    os.remove(man[0]["keeper"])
    with open(man[1]["keeper"], "ab") as f: f.write(b"changed")
    p = sh("empty-old", "--execute", env_extra=old, check=3)
    assert os.path.exists(man[0]["moved_to"]), "deleted a copy whose keeper is gone"
    assert os.path.exists(man[1]["moved_to"]), "deleted a copy whose keeper changed"
    for m in man[2:]:
        assert not os.path.exists(m["moved_to"]), f"not emptied: {m['moved_to']}"
    h = sh("history", check=0).stdout
    assert "emptied" in h, h
    # The kept copies are still undoable.
    sh("undo", check=0)
    assert os.path.exists(man[0]["original"]) and os.path.exists(man[1]["original"])


# ---------------------------------------------------------------- 0.2.1 features

def test_new_formats():
    fresh()
    d = os.path.join(WORK, "formats")
    shutil.rmtree(d, ignore_errors=True)
    subprocess.run([sys.executable, os.path.join(REPO, "tests/e2e/fixtures/formats.py"), d], check=True, capture_output=True)
    p = sh("scan", d, "--mode", "all", "--json", "-", "-q", "--no-cache")
    r = json.loads(p.stdout)
    groups = [(g["detector"], sorted(os.path.relpath(r["files"][m]["path"], d) for m in g["members"])) for g in r["groups"]]
    def has(det, *names):
        return any(gd == det and all(n in members for n in names) for gd, members in groups)
    assert has("text", "Books/Harbor Lights.mobi", "Books/harbor_lights.epub"), groups
    assert has("text", "Comics/Issue 1.cbz", "Comics/issue1_lowres.cbz"), groups
    assert has("photo", "Camera/DSC_0042.NEF", "Camera/DSC_0042.JPG", "Backup/shot.avif"), groups
    assert has("name", "Names/Quarterly Report.pdf", "Names/Quarterly Report (1).pdf"), groups
    # Acting on similar groups never moves the RAW's own JPEG, and never acts on name-only groups.
    out = sh("scan", d, "--mode", "all", "--action", "move", "--similar", "--no-cache").stdout
    assert "Camera/DSC_0042.JPG ->" not in out and "Camera/DSC_0042.NEF ->" not in out, out
    assert "Names/" not in out.split("DRY RUN")[1], out

def test_duplicate_folders():
    fresh()
    shutil.copytree(f"{LIB}/Docs", f"{LIB}/Backup/Docs copy", symlinks=True)
    r = json.loads(sh("scan", LIB, "--json", "-", "-q", "--no-cache").stdout)
    pairs = [sorted(rel(x) for x in fg["dirs"]) for fg in r.get("folders", [])]
    assert ["Backup/Docs copy", "Docs"] in pairs, pairs
    txt = sh("scan", LIB, "--no-cache").stdout
    assert "duplicate folder" in txt.lower(), txt[-800:]

def test_tidy_then_undo():
    fresh()
    os.makedirs(f"{LIB}/Empty/Nested")
    open(f"{LIB}/Docs/blank.txt", "w").close()
    os.symlink(f"{LIB}/nowhere.txt", f"{LIB}/Docs/dangling")
    dry = sh("tidy", LIB).stdout
    for want in ("Empty folder", "Empty file", "Broken link", "DRY RUN"):
        assert want in dry, dry
    assert "Nested" not in dry, "only the top-most empty folder is listed"
    assert os.path.isdir(f"{LIB}/Empty/Nested")
    sh("tidy", LIB, "--execute", check=0)
    assert not os.path.exists(f"{LIB}/Empty") and not os.path.exists(f"{LIB}/Docs/blank.txt") and not os.path.lexists(f"{LIB}/Docs/dangling")
    sh("undo", check=0)
    assert os.path.isdir(f"{LIB}/Empty/Nested") and os.path.exists(f"{LIB}/Docs/blank.txt") and os.path.islink(f"{LIB}/Docs/dangling")

def test_restore_from_manifest_without_journal():
    fresh()
    before = snapshot(LIB)
    sh("scan", LIB, "--ref", f"{LIB}/Protected", "--action", "move", "--to", f"{HOME}/dupes", "--execute")
    batch = [os.path.join(f"{HOME}/dupes", b) for b in os.listdir(f"{HOME}/dupes")][0]
    assert os.path.exists(f"{batch}/MANIFEST.jsonl")
    shutil.rmtree(f"{HOME}/.local/share/deduper")  # journal gone
    dry = sh("restore", batch, check=0).stdout
    assert "DRY RUN" in dry, dry
    sh("restore", batch, "--execute", check=0)
    assert snapshot(LIB) == before

def test_csv_output():
    fresh()
    p = sh("scan", LIB, "--format", "csv", "--no-cache")
    lines = p.stdout.strip().splitlines()
    assert lines[0].startswith("group,kind,score,detector,path,size"), lines[0]
    assert len(lines) > 2 and all(l.count(",") >= 11 for l in lines[1:]), lines[:3]

def test_config_file_defaults():
    fresh()
    os.makedirs(f"{HOME}/.config/deduper", exist_ok=True)
    open(f"{HOME}/.config/deduper/config.toml", "w").write("exclude = ['Downloads']\nmin_size = 1\n")
    r = json.loads(sh("scan", LIB, "--json", "-", "-q", "--no-cache").stdout)
    assert not any("/Downloads/" in f["path"] for f in r["files"]), "config exclusions ignored"

def test_cache_stats_and_clear():
    fresh()
    sh("scan", LIB, "--mode", "photos")
    st = sh("cache", "stats", check=0).stdout
    n = int(st.split()[0])
    assert n > 0, st
    sh("cache", "clear", check=0)
    assert sh("cache", "stats", check=0).stdout.startswith("0 fingerprints")

def test_completions():
    for shell, marker in (("bash", "complete -F"), ("zsh", "#compdef"), ("fish", "complete -c deduper")):
        assert marker in sh("completions", shell, check=0).stdout, shell

def test_crash_mid_move_then_undo():
    fresh()
    before = snapshot(LIB)
    p = sh("scan", LIB, "--ref", f"{LIB}/Protected", "--action", "move", "--to", f"{HOME}/dupes", "--execute", env_extra={"DEDUPER_TEST_CRASH_AFTER": "1"})
    assert p.returncode < 0, f"expected a simulated crash, got exit {p.returncode}"
    h = sh("history", check=0).stdout
    assert "interrupted" in h, h
    batch_id = h.split()[0]
    sh("undo", batch_id, check=0)
    assert snapshot(LIB) == before, "library not restored after a crash"

def test_reflink_skips_cleanly_without_cow():
    fresh()
    before = snapshot(LIB)
    p = sh("scan", LIB, "--ref", f"{LIB}/Protected", "--action", "reflink", "--execute")
    after = snapshot(LIB)
    fs = subprocess.run(["stat", "-f", "-c", "%T", LIB], capture_output=True, text=True).stdout.strip()
    if fs not in ("btrfs", "xfs", "bcachefs"):
        assert before == after, "files changed on a file system without clones"
        assert "copy-on-write" in p.stdout + p.stderr, p.stdout[-500:]
    else:
        assert {k: v[0] for k, v in before.items()} == {k: v[0] for k, v in after.items()}


def test_cloud_drive_scan_move_and_undo():
    """A cloud drive through rclone (a local-type remote stands in for Google Drive)."""
    if not shutil.which("rclone"):
        print("  (rclone not installed: skipped)")
        return
    fresh()
    conf = os.path.join(HOME, "rclone.conf")
    open(conf, "w").write("[mydrive]\ntype = local\n")
    env = {"RCLONE_CONFIG": conf}
    p = sh("cloud", "list", check=0, env_extra=env)
    assert "mydrive:" in p.stdout, p.stdout
    before = snapshot(LIB)
    remote = f"mydrive:{LIB}"
    p = sh("scan", remote, "--ref", f"mydrive:{LIB}/Protected", "--json", "-", "-q", env_extra=env)
    assert p.returncode == 1, p.stderr
    r = json.loads(p.stdout)
    assert r["groups"] and all(g["kind"] == "exact" for g in r["groups"])
    assert all(f["path"].startswith("mydrive:") and f["remote_hashes"] for f in r["files"])
    assert any("Nothing was downloaded" in n for n in r["notes"]), r["notes"]
    # Same exact groups as a local scan (hardlinks aside: a cloud drive has none, and a local-type
    # remote cannot tell them apart).
    local = json.loads(sh("scan", LIB, "--ref", f"{LIB}/Protected", "--json", "-", "-q").stdout)
    sig = lambda rep: sorted(sorted(rep["files"][m]["path"].split(":", 1)[-1] for m in g["members"]) for g in rep["groups"] if g["kind"] == "exact" and "hardlink" not in str([rep["files"][m]["path"] for m in g["members"]]))
    assert sig(r) == sig(local), (sig(r), sig(local))
    # Only moves within the drive.
    p = sh("scan", remote, "--action", "trash", "--execute", "-q", env_extra=env)
    assert p.returncode == 2 and "dupes-found" in p.stderr, p.stderr
    assert snapshot(LIB) == before
    p = sh("scan", remote, "--ref", f"mydrive:{LIB}/Protected", "--action", "move", "--execute", "-q", check=0, env_extra=env)
    assert "batch" in p.stdout, p.stdout
    moved = [k for k in before if k not in snapshot(LIB)]
    assert moved, "nothing moved"
    assert os.path.isdir(f"{LIB}/dupes-found"), os.listdir(LIB)
    assert not any(k.startswith("Protected/") for k in moved)
    h = sh("history", check=0)
    assert "cloud-move" in h.stdout, h.stdout
    sh("undo", env_extra=env, check=0)
    assert snapshot(LIB) == before, "undo did not restore the drive"
    assert not os.path.exists(f"{LIB}/dupes-found")


def test_apply_a_review_saved_in_the_app():
    """A review saved for later (selection plus an excluded group) is acted on as saved."""
    fresh()
    r, _ = report("exact")
    groups = [g for g in r["groups"] if g["kind"] == "exact"]
    assert len(groups) >= 2
    marked = [False] * len(r["files"])
    keeper = []
    for g in r["groups"]:
        k = g["members"][0]
        keeper.append(k)
        if g["kind"] == "exact":
            for m in g["members"]:
                if m != k and not r["files"][m]["reference"]:
                    marked[m] = True
    ex = groups[0]
    for m in ex["members"]:
        marked[m] = False  # what the app does when a group is excluded
    rev = {"format": "deduper-review", "version": 1, "saved_at": 0, "title": "My review", "result": r,
           "selection": {"marked": marked, "keeper": keeper}, "excluded": [min(ex["members"])], "include_similar": False}
    sdir = os.path.join(HOME, ".local/share/deduper/saved")
    os.makedirs(sdir)
    path = os.path.join(sdir, "review.json")
    json.dump(rev, open(path, "w"))
    p = sh("saved", check=0)
    assert "My review" in p.stdout, p.stdout
    before = snapshot(LIB)
    p = sh("apply", path, "--action", "trash", "--execute", check=0)
    after = snapshot(LIB)
    gone = {k for k in before if k not in after}
    want = {rel(r["files"][i]["path"]) for i, on in enumerate(marked) if on}
    assert gone == want, (gone, want)
    assert all(rel(r["files"][m]["path"]) in after for m in ex["members"]), "the excluded group was touched"
    # Applying the same review again: the trashed files are gone, so nothing is left to do.
    p = sh("apply", path, "--action", "trash", "--execute")
    assert "Nothing to do" in p.stdout and "are gone" in p.stderr, (p.stdout, p.stderr)

def test_apply_an_edited_csv_export():
    """CSV export, edited in a spreadsheet (one group unticked, saved with semicolons), then applied."""
    import csv, io
    fresh()
    p = sh("scan", LIB, "--mode", "exact", "--ref", f"{LIB}/Protected", "--format", "csv", "--no-cache")
    rows = list(csv.DictReader(io.StringIO(p.stdout)))
    assert rows and {"keeper", "selected", "excluded"} <= set(rows[0]), rows[:1]
    sel_groups = sorted({r["group"] for r in rows if r["selected"] == "true"})
    assert len(sel_groups) >= 2, sel_groups
    for r in rows:
        assert not (r["keeper"] == "true" and r["selected"] == "true"), r
        if r["group"] == sel_groups[0]:
            r["selected"] = "false"
    out = io.StringIO()
    w = csv.DictWriter(out, fieldnames=list(rows[0]), delimiter=";")
    w.writeheader(); w.writerows(rows)
    path = os.path.join(HOME, "edited.csv")
    os.makedirs(HOME, exist_ok=True)
    open(path, "w").write(out.getvalue())
    before = snapshot(LIB)
    sh("apply", path, "--action", "trash", "--execute", check=0)
    after = snapshot(LIB)
    gone = {k for k in before if k not in after}
    want = {rel(r["path"]) for r in rows if r["selected"] == "true"}
    assert want and gone == want, (gone, want)
    assert not any(rel(r["path"]) in gone for r in rows if r["group"] == sel_groups[0]), "unticked group was touched"

def test_version_and_help_succeed_and_unknown_options_do_not():
    for args in (["--version"], ["-V"], ["scan", "--version"]):
        assert sh(*args, check=0).stdout.startswith("deduper ")
    for args in (["--help"], ["scan", "--help"]):
        assert "scan" in sh(*args, check=0).stdout
    sh("--bogus", check=2)
    sh("scan", "--bogus", check=2)

# ---------------------------------------------------------------- runner

def main():
    if not os.path.exists(BIN):
        sys.exit(f"binary not found: {BIN} (run cargo build --release)")
    print(f"building fixture library in {PRISTINE} ...", flush=True)
    subprocess.run([os.path.join(REPO, "scripts/make-fixtures.sh"), PRISTINE], check=True, capture_output=True)
    tests = [(n, f) for n, f in globals().items() if n.startswith("test_") and callable(f)]
    failed = 0
    for name, fn in tests:
        try:
            fn()
            print(f"PASS  {name}", flush=True)
        except Exception:
            failed += 1
            print(f"FAIL  {name}\n{traceback.format_exc()}", flush=True)
    print(f"\n{len(tests) - failed}/{len(tests)} CLI end-to-end tests passed")
    if not failed:
        shutil.rmtree(WORK, ignore_errors=True)
    sys.exit(1 if failed else 0)

if __name__ == "__main__":
    main()
