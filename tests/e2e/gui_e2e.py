#!/usr/bin/env python3
"""End-to-end test of the desktop app, driven like a user.

Widgets are located through the accessibility tree (AT-SPI) by their visible text, then clicked
with real pointer events (xdotool). Results are checked both on screen and on disk.

Run via tests/e2e/run_gui.sh (needs Xvfb, D-Bus, at-spi2-core, python3-pyatspi, xdotool).
Env: DEDUPER_GTK (binary), E2E_LIB (fixture library copy), E2E_HOME, E2E_SHOTS (screenshot dir).
"""
import hashlib, json, os, re, shutil, subprocess, sys, time, traceback
import pyatspi

BIN = os.environ["DEDUPER_GTK"]
LIB = os.environ["E2E_LIB"]
HOME = os.environ["E2E_HOME"]
SHOTS = os.environ.get("E2E_SHOTS", "/tmp")
os.makedirs(SHOTS, exist_ok=True)
STEP = [0]

def log(msg):
    print(msg, flush=True)

def shot(name):
    STEP[0] += 1
    path = os.path.join(SHOTS, f"{STEP[0]:02d}-{name}.png")
    # Screenshots need ImageMagick's `import`; without it the test runs without them.
    if shutil.which("import"):
        subprocess.run(["import", "-window", "root", "-crop", "1280x800+0+0", path], check=False)
    return path

def fkey(name):
    """Press and release a function key. xdotool 3.2016 sends function keys with Alt held when the
    keymap gives them a Ctrl+Alt level (switching consoles), so send the bare key code through
    XTest instead."""
    import ctypes
    x11, xtst = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XStringToKeysym.restype = ctypes.c_ulong
    dpy = ctypes.c_void_p(x11.XOpenDisplay(None))
    code = x11.XKeysymToKeycode(dpy, ctypes.c_ulong(x11.XStringToKeysym(name.encode())))
    for down in (1, 0):
        xtst.XTestFakeKeyEvent(dpy, code, down, 0)
    x11.XFlush(dpy)
    x11.XCloseDisplay(dpy)

def snapshot(root):
    out = {}
    for d, _, files in os.walk(root):
        for f in files:
            p = os.path.join(d, f)
            if os.path.islink(p):
                out[os.path.relpath(p, root)] = ("link", os.readlink(p))
            else:
                out[os.path.relpath(p, root)] = hashlib.sha256(open(p, "rb").read()).hexdigest()
    return out

def app_root(timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        desk = pyatspi.Registry.getDesktop(0)
        for a in desk:
            if a is not None and a.name in ("deduper-gtk", "Deduper", "dev.deduper.Deduper"):
                return a
        time.sleep(0.3)
    raise AssertionError("app did not appear on the accessibility bus")

def walk(n, depth=0):
    if n is None or depth > 60:
        return
    yield n
    try:
        kids = list(n)
    except Exception:
        return
    for c in kids:
        yield from walk(c, depth + 1)

# Newer AT-SPI names some roles differently; the test uses the older names.
ROLE_ALIASES = {"button": "push button", "switch": "check box"}

def role_of(n):
    r = n.getRoleName()
    return ROLE_ALIASES.get(r, r)

def showing(n):
    try:
        st = n.getState()
        return st.contains(pyatspi.STATE_SHOWING) and st.contains(pyatspi.STATE_VISIBLE)
    except Exception:
        return False

def find_all(role=None, name=None, regex=None, visible=True):
    out = []
    for n in walk(app_root()):
        try:
            if role and role_of(n) != role:
                continue
            nm = n.name or ""
            if name is not None and nm != name:
                continue
            if regex is not None and not re.search(regex, nm):
                continue
            if visible and not showing(n):
                continue
            out.append(n)
        except Exception:
            continue
    return out

def wait_for(role=None, name=None, regex=None, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        r = find_all(role, name, regex)
        if r:
            return r[0]
        time.sleep(0.3)
    raise AssertionError(f"timed out waiting for {role} {name or regex!r}")

def gone(role=None, name=None, regex=None, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        if not find_all(role, name, regex):
            return
        time.sleep(0.3)
    raise AssertionError(f"still visible: {role} {name or regex!r}")

def _actions(node):
    try:
        a = node.queryAction()
        return a, [a.getName(i) for i in range(a.nActions)]
    except Exception:
        return None, []

def window(title, timeout=15):
    """The app's window (a dialog) called `title`."""
    end = time.time() + timeout
    while time.time() < end:
        for n in walk(app_root()):
            try:
                if n.name == title and role_of(n) not in ("label", "heading") and n.childCount:
                    return n
            except Exception:
                continue
        time.sleep(0.3)
    raise AssertionError(f"window {title!r} did not open")

def label_text(n):
    """A node's name, or failing that its text (GtkInscription, used for file names in the file
    dialog, exposes its text only through the Text interface)."""
    if n.name:
        return n.name
    try:
        t = n.queryText()
        return t.getText(0, t.characterCount)
    except Exception:
        return ""

def dump_tree(root, fname):
    with open(os.path.join(SHOTS, fname), "w") as fh:
        def rec(n, d):
            if n is None or d > 40:
                return
            try:
                fh.write(f"{'  ' * d}{role_of(n)} {label_text(n)!r} showing={showing(n)}\n")
                for c in n:
                    rec(c, d + 1)
            except Exception as e:
                fh.write(f"{'  ' * d}<error {e}>\n")
        rec(root, 0)

def find_in(root, role, name, timeout=15):
    """Like wait_for, but only inside `root`, and matching a node's text as well as its name."""
    end = time.time() + timeout
    while time.time() < end:
        for n in walk(root):
            try:
                if role_of(n) == role and label_text(n) == name and showing(n):
                    return n
            except Exception:
                continue
        time.sleep(0.3)
    dump_tree(root, "tree-" + re.sub(r"\W+", "-", root.name or "window") + ".txt")
    raise AssertionError(f"timed out waiting for {role} {name!r} in {root.name!r}")

def click(node):
    """Activate a widget the way assistive technology does: a button's click action, a checkbox's
    toggle, or selecting the list row that contains a label. (GTK 4 reports widget positions
    relative to their parent, so pointer coordinates from AT-SPI are not reliable.)"""
    if role_of(node) == "check box" and not _actions(node)[1]:
        # GTK 4's CheckButton exposes no AT-SPI action. Do what a keyboard user does in the
        # results list: highlight the file's row, then press Space.
        row = node
        while row is not None and role_of(row) != "table row":
            row = row.parent
        row.parent.querySelection().selectChild(row.getIndexInParent())
        time.sleep(0.5)
        subprocess.run(["xdotool", "key", "space"], check=True)
        time.sleep(0.7)
        return
    n = node
    for _ in range(8):
        if n is None:
            break
        a, names = _actions(n)
        for want in ("click", "toggle", "activate", "press"):
            if want in names:
                a.doAction(names.index(want))
                time.sleep(0.7)
                return
        role = role_of(n)
        if role in ("list item", "table row", "tree item", "menu item"):
            parent = n.parent
            try:
                sel = parent.querySelection()
                sel.selectChild(n.getIndexInParent())
                time.sleep(0.7)
                return
            except Exception:
                pass
        n = n.parent
    raise AssertionError(f"don't know how to activate {role_of(node)} {node.name!r}")

def sensitive(node):
    return node.getState().contains(pyatspi.STATE_SENSITIVE)

def checked(node):
    return node.getState().contains(pyatspi.STATE_CHECKED)

def text_of(regex):
    return wait_for("label", regex=regex).name

# ------------------------------------------------------------------ scenario

class SkipToCloud(Exception):
    pass

def main():
    before = snapshot(LIB)
    env = dict(os.environ, HOME=HOME, XDG_DATA_HOME=f"{HOME}/.local/share", XDG_CACHE_HOME=f"{HOME}/.cache",
               XDG_CONFIG_HOME=f"{HOME}/.config", DEDUPER_AUTOSCAN=f"{LIB}:{LIB}/Protected")
    proc = subprocess.Popen([BIN], env=env, stdout=open(f"{SHOTS}/app.log", "w"), stderr=subprocess.STDOUT)
    checks = []
    def check(desc, cond):
        checks.append((desc, bool(cond)))
        log(("  ok    " if cond else "  FAIL  ") + desc)
        if not cond:
            shot("failure")
            raise AssertionError(desc)
    try:
        if os.environ.get("E2E_ONLY") in ("cloud", "late"):
            raise SkipToCloud()
        app_root()
        wait_for("push button", "Start Scan")
        log("step 1: setup page")
        check("both folders are listed", find_all("list item", LIB) and find_all("list item", f"{LIB}/Protected"))
        switches = find_all("check box", "Protected: never move or delete files from this folder")
        check("Protected switch is off for the library and on for Protected", len(switches) == 2 and not checked(switches[0]) and checked(switches[1]))
        click(wait_for("label", "Deep scan"))
        check("choosing Deep scan updates the description", find_all("label", regex=r"^Deep scan: Runs every detector"))
        shot("setup")

        log("step 2: scan")
        click(wait_for("push button", "Start Scan"))
        hero = text_of(r"can be freed$")
        shot("results")
        check(f"headline shows reclaimable space ({hero})", re.match(r"^3\.0 MB can be freed$", hero))
        sub = text_of(r"duplicate files in")
        check(f"summary counts 12 duplicates in 6 groups ({sub})", sub.startswith("12 duplicate files in 6 groups"))
        check("5 similar groups flagged for review", "5 similar groups need your review" in sub)
        check("protected copy is badged", find_all("label", "PROTECTED"))
        picked = text_of(r"selected")
        # Two of the three copies of IMG_0002.jpg (the third is protected). Its size depends on the
        # FFmpeg that made the fixtures.
        want = f"2 files selected · {2 * os.path.getsize(f'{LIB}/Photos/IMG_0002.jpg') / 1000:.1f} KB"
        check(f"default auto-select marks only the 2 identical copies ({picked})", picked == want)

        log("step 3: selection controls")
        click(wait_for("push button", "Select None"))
        check("Select None clears the selection", find_all("label", "No files selected"))
        check("Fix Duplicates is disabled with nothing selected", not sensitive(wait_for("push button", "Fix Duplicates")))

        # Try to mark every copy of the first music group: the last one must be refused.
        music = [f"Select {LIB}/Downloads/track01.mp3", f"Select {LIB}/Music/MP3/Song One.mp3", f"Select {LIB}/Music/Song One.flac"]
        for name in music:
            click(wait_for("check box", name))
        boxes = [wait_for("check box", n) for n in music]
        states = [checked(b) for b in boxes]
        check(f"cannot select every copy in a group (states {states})", states.count(True) == 2 and states.count(False) == 1)
        check("a toast explains why", wait_for("label", regex=r"Each group keeps at least one copy", timeout=5))
        protected_box = wait_for("check box", f"Select {LIB}/Protected/IMG_0002.jpg")
        check("protected file's checkbox is disabled", not sensitive(protected_box))
        click(wait_for("push button", "Select None"))

        click(wait_for("toggle button", regex=r"^Auto Select$|^$") if find_all("toggle button", "Auto Select") else wait_for(regex=r"^Auto Select$"))
        click(wait_for("check box", "Also select in similar groups"))
        time.sleep(0.5)
        sel = text_of(r"files selected")
        check(f"including similar groups selects every extra copy ({sel})", sel.startswith("12 files selected"))
        subprocess.run(["xdotool", "key", "Escape"])
        time.sleep(0.5)

        log("step 3b: thumbnail view")
        click(wait_for("toggle button", "Thumbnail view"))
        time.sleep(1.5)
        check("thumbnail view shows the files as a grid", wait_for(name="Duplicate files as thumbnails", timeout=5)
              and find_all("check box", f"Select {LIB}/Downloads/IMG_0002.jpg"))
        shot("grid")
        click(wait_for("toggle button", "List view"))
        time.sleep(0.8)

        log("step 4: preview")
        click(wait_for("label", "IMG_0001_small.jpg"))
        check("preview shows file details", wait_for("label", regex=r"^Similar · \d+% \(photo\)$", timeout=5))
        check("preview offers Keep This One", wait_for("push button", "Keep This One"))
        shot("preview")

        log("step 4b: compare side by side")
        click(wait_for("push button", regex=r"^Compare Side by Side$"))
        title = wait_for("label", regex=r"^Compare · \d+ similar files", timeout=10)
        shot("compare")
        check(f"compare dialog opens for the group ({title.name})", title)
        check("compare shows a card per file with a Keep button", len(find_all("push button", "Keep This One")) >= 2 and find_all("label", "KEEP"))
        subprocess.run(["xdotool", "key", "Escape"])
        time.sleep(0.8)
        check("compare dialog closes with Escape", not find_all("label", regex=r"^Compare · "))

        log("step 5: fix (move to dupes-found)")
        click(wait_for("push button", "Fix Duplicates"))
        dlg_title = wait_for("label", regex=r"^Move 12 files \(.*\)\?$")
        shot("confirm")
        check(f"confirmation states the plan ({dlg_title.name})", dlg_title)
        click(wait_for("push button", "Move"))
        toast = wait_for("label", regex=r"^Moved 12 files · .* freed$", timeout=30)
        shot("moved")
        check(f"toast reports the result ({toast.name})", toast)
        after = snapshot(LIB)
        moved = [k for k in before if k not in after]
        check(f"12 files left the library ({len(moved)})", len(moved) == 12)
        check("protected file untouched", "Protected/IMG_0002.jpg" in after)
        dupes = os.path.join(HOME, "dupes-found")
        batch = os.path.join(dupes, os.listdir(dupes)[0])
        manifest = [json.loads(l) for l in open(os.path.join(batch, "MANIFEST.jsonl"))]
        check("manifest lists every moved file with matching bytes",
              len(manifest) == 12 and all(hashlib.sha256(open(m["moved_to"], "rb").read()).hexdigest() == before[os.path.relpath(m["original"], LIB)] for m in manifest))
        groups_ok = True
        for m in manifest:
            if not os.path.exists(m["keeper"]):
                groups_ok = False
        check("every keeper still exists", groups_ok)
        check("results now show nothing left to fix", find_all("label", regex=r"^0 B can be freed$") or find_all("label", "No duplicates found"))

        log("step 6: undo from the toast")
        click(wait_for("push button", "Undo"))
        wait_for("label", regex=r"^Restored 12 files$", timeout=30)
        shot("undone")
        check("library restored byte for byte", snapshot(LIB) == before)
        check("results restored to the pre-fix view", find_all("label", regex=r"^3\.0 MB can be freed$"))

        log("step 7: history")
        click(wait_for("label", "History"))
        row = wait_for("label", regex=r"^Moved 12 files · ", timeout=10)
        check(f"history lists the batch ({row.name})", row)
        check("batch is marked undone", find_all("label", regex=r"· undone ·"))
        shot("history")

        log("step 8: safety refusal in the UI")
        click(wait_for("label", "Deep scan"))
        click(wait_for("push button", "Start Scan"))
        text_of(r"can be freed$")
        # Choose "Delete permanently" from the action menu with similar groups selected.
        click(wait_for("toggle button", "Move to dupes-found folder"))
        time.sleep(0.5)
        click(wait_for("label", "Delete permanently"))
        subprocess.run(["xdotool", "key", "Return"])
        time.sleep(0.5)
        check("action menu now reads Delete permanently", wait_for("toggle button", "Delete permanently", timeout=5))
        click(wait_for("push button", "Fix Duplicates"))
        refusal = wait_for("label", "Can't do that safely", timeout=10)
        shot("refusal")
        check("permanent delete of similar files is refused", refusal)
        click(wait_for("push button", "OK"))
        check("refusal changed nothing", snapshot(LIB) == before)

        log("step 8b: permanent delete has a 15-second undo")
        target = f"{LIB}/Downloads/IMG_0002.jpg"
        def delete_one():
            click(wait_for("push button", "Select None"))
            click(wait_for("check box", f"Select {target}"))
            click(wait_for("push button", "Fix Duplicates"))
            wait_for("label", regex=r"^Permanently delete 1 files", timeout=10)
            check("confirm dialog shows free space on the drive", find_all("label", regex=r"free now"))
            click(wait_for("push button", "Permanently delete"))
            return wait_for("label", regex=r"^Deleted 1 files", timeout=20)
        delete_one()
        check("file is gone during the undo window", not os.path.exists(target))
        click(wait_for("push button", "Undo"))
        wait_for("label", regex=r"^Restored 1 files$", timeout=20)
        check("Undo within 15 seconds brings it back", os.path.exists(target) and snapshot(LIB) == before)
        delete_one()
        time.sleep(18)
        check("after the undo window the staged file is deleted for good",
              not os.path.exists(target) and not any(f for _, _, f in os.walk(f"{HOME}/.local/share/deduper/pending-delete")))
        click(wait_for("label", "History"))
        check("history records the permanent delete", wait_for("label", regex=r"^Deleted permanently 1 files", timeout=10))

        log("step 9: startup prompt to empty old duplicates")
        proc.terminate(); proc.wait(10)
        cli = os.path.join(os.path.dirname(BIN), "deduper")
        subprocess.run([cli, "scan", LIB, "--ref", f"{LIB}/Protected", "--action", "move", "--execute", "-q"], env=env, check=True)
        dest = f"{HOME}/dupes-found"
        man = [m for b in os.listdir(dest) for m in map(json.loads, open(f"{dest}/{b}/MANIFEST.jsonl")) if os.path.exists(m["moved_to"])]
        env2 = {k: v for k, v in env.items() if not k.startswith("DEDUPER_AUTOSCAN")}
        env2["DEDUPER_STALE_DAYS"] = "0"
        def launch():
            return subprocess.Popen([BIN], env=env2, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
        proc = launch()
        app_root()
        check("settings remembered: settings.json written", os.path.exists(f"{HOME}/.config/deduper/settings.json"))
        dlg = wait_for("label", "Empty old duplicates?", timeout=15)
        shot("empty-prompt")
        check(f"prompt appears for {len(man)} old moved duplicates", dlg and find_all("label", regex=rf"^{len(man)} duplicate files \("))
        click(wait_for("push button", "Remind Me Later"))
        check("Remind Me Later leaves dupes-found alone", all(os.path.exists(m["moved_to"]) for m in man))
        proc.terminate(); proc.wait(10)
        proc = launch()
        app_root(); time.sleep(2.5)
        check("snoozed prompt stays hidden on the next start", not find_all("label", "Empty old duplicates?"))
        check("folders are remembered across restarts", find_all("list item", LIB) and find_all("list item", f"{LIB}/Protected"))
        check("scan type is remembered (Deep scan)", find_all("label", regex=r"^Deep scan: Runs every detector"))
        proc.terminate(); proc.wait(10)
        os.remove(f"{HOME}/.config/deduper/gui.json")
        proc = launch()
        app_root()
        wait_for("label", "Empty old duplicates?", timeout=15)
        click(wait_for("push button", regex=r"^Empty "))
        toast = wait_for("label", regex=rf"^Emptied {len(man)} old duplicates", timeout=20)
        shot("emptied")
        check(f"toast confirms emptying ({toast.name})", toast)
        check("moved duplicates are deleted", not any(os.path.exists(m["moved_to"]) for m in man))
        check("every kept copy is still in the library", all(os.path.exists(m["keeper"]) for m in man))

        log("step 10: tidy up")
        os.makedirs(f"{LIB}/EmptyDir/Inner")
        click(wait_for("label", "Tidy up"))
        click(wait_for("push button", "Find"))
        check("tidy lists the empty folder", wait_for("label", f"{LIB}/EmptyDir", timeout=20))
        shot("tidy")
        click(wait_for("push button", regex=r"^Move \d+ to Trash$"))
        wait_for("label", regex=r"^Moved \d+ items to the Trash", timeout=20)
        check("empty folder moved to the Trash", not os.path.exists(f"{LIB}/EmptyDir"))
        click(wait_for("push button", "Undo"))
        wait_for("label", regex=r"^Restored \d+ items", timeout=20)
        check("Undo puts the empty folder back", os.path.isdir(f"{LIB}/EmptyDir/Inner"))

        log("step 11: preferences")
        subprocess.run(["xdotool", "key", "ctrl+comma"])
        check("Preferences open on the keeper rules", wait_for("label", "Which copy to keep", timeout=10) and find_all("label", "Highest quality"))
        shot("preferences")
        subprocess.run(["xdotool", "key", "Escape"])
        time.sleep(0.8)

        log("step 12: duplicate folders")
        proc.terminate(); proc.wait(10)
        shutil.copytree(f"{LIB}/Docs", f"{LIB}/Docs Backup", symlinks=True)
        env3 = dict(env2, DEDUPER_AUTOSCAN=f"{LIB}:{LIB}/Protected", DEDUPER_AUTOSCAN_START="1", DEDUPER_MODE="0")
        proc = subprocess.Popen([BIN], env=env3, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
        app_root()
        banner = wait_for("label", regex=r"duplicate folders? found", timeout=60)
        check(f"banner reports duplicate folders ({banner.name})", banner)
        click(wait_for("push button", "Review Folders"))
        check("review dialog lists both folders", wait_for("label", f"{LIB}/Docs Backup", timeout=10) and find_all("label", f"{LIB}/Docs"))
        shot("folders")
        subprocess.run(["xdotool", "key", "Escape"])

        log("step 13: welcome tour on first launch")
        proc.terminate(); proc.wait(10)
        home2 = f"{HOME}-fresh"
        os.makedirs(home2, exist_ok=True)
        env4 = {k: v for k, v in env2.items() if not k.startswith("DEDUPER_AUTOSCAN")}
        env4.update(HOME=home2, XDG_CONFIG_HOME=f"{home2}/.config", XDG_DATA_HOME=f"{home2}/.local/share", XDG_CACHE_HOME=f"{home2}/.cache")
        proc = subprocess.Popen([BIN], env=env4, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
        app_root()
        check("first launch shows the welcome tour", wait_for("label", "Welcome to Deduper", timeout=15))
        shot("tour")
        for _ in range(3):
            click(wait_for("push button", "Next"))
            time.sleep(0.6)
        click(wait_for("push button", "Get Started"))
        time.sleep(1)
        check("Get Started closes the tour and saves settings", not find_all("label", "Welcome to Deduper") and os.path.exists(f"{home2}/.config/deduper/settings.json"))

    except SkipToCloud:
        pass
    except Exception:
        traceback.print_exc()
        shot("exception")
        checks.append(("scenario completed", False))
        proc.terminate()
        passed = sum(1 for _, ok in checks if ok)
        log(f"\n{passed}/{len(checks)} GUI end-to-end checks passed")
        sys.exit(1)
    try:
        log("step 14: cloud drive (an rclone remote; a local-type one stands in for Google Drive)")
        proc.terminate(); proc.wait(10)
        if shutil.which("rclone"):
            cl = f"{HOME}-cloud"
            os.makedirs(f"{cl}/Photos", exist_ok=True)
            os.makedirs(f"{cl}/Backup/old", exist_ok=True)
            photo = bytes((i * 31 + 7) % 256 for i in range(48_000))
            for p in ("Photos/beach.jpg", "Backup/beach (1).jpg", "Backup/old/beach.jpg"):
                open(f"{cl}/{p}", "wb").write(photo)
            open(f"{cl}/Backup/notes.txt", "wb").write(b"unique " * 400)
            conf = f"{HOME}-rclone.conf"
            open(conf, "w").write("[testcloud]\ntype = local\n")
            cloud_before = snapshot(cl)
            env5 = {k: v for k, v in env.items() if not k.startswith("DEDUPER_AUTOSCAN")}
            env5.update(RCLONE_CONFIG=conf, DEDUPER_NO_TOUR="1")
            proc = subprocess.Popen([BIN], env=env5, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
            app_root()
            click(wait_for("push button", regex=r"^Add Cloud Drive"))
            check("cloud dialog lists the rclone drives", wait_for("label", "testcloud (local)", timeout=15))
            check("cloud dialog offers Google Drive sign-in", find_all("label", "Connect a drive"))
            shot("cloud-dialog")
            # The folder entry has focus when the dialog opens.
            time.sleep(0.5)
            subprocess.run(["xdotool", "type", "--delay", "5", cl], check=True)
            time.sleep(0.3)
            click(wait_for("push button", "testcloud (local)"))
            check("the drive folder is in the scan list", wait_for("list item", f"testcloud:{cl}", timeout=10))
            click(wait_for("push button", "Start Scan"))
            try:
                asked = wait_for("label", "Scan cloud drives or this computer?", timeout=2)
            except AssertionError:
                asked = None
            if asked or not os.environ.get("E2E_ONLY"):
                check("mixed list asks which kind to scan", asked)
                click(wait_for("push button", "Cloud Drives"))
            hero = text_of(r"can be freed$")
            check(f"cloud results show the reclaimable space ({hero})", re.match(r"^96\.0 KB can be freed$", hero))
            check("results say nothing was downloaded", wait_for("label", regex=r"Nothing was downloaded", timeout=10))
            dd = wait_for("toggle button", "Move to dupes-found folder")
            check("only the on-drive move is offered", not sensitive(dd) or not sensitive(dd.parent))
            shot("cloud-results")
            click(wait_for("push button", "Fix Duplicates"))
            check("confirmation says the move happens on the server",
                  wait_for("label", regex=r"^Move 2 files", timeout=10) and find_all("label", regex=r"moved on the server"))
            click(wait_for("push button", "Move"))
            wait_for("label", regex=r"^Moved 2 files", timeout=30)
            found = [os.path.relpath(os.path.join(d, f), cl) for d, _, fs in os.walk(f"{cl}/dupes-found") for f in fs]
            check(f"two copies moved into dupes-found on the drive ({len(found)} files)",
                  sum(1 for f in found if f.endswith(".jpg")) == 2 and os.path.exists(f"{cl}/Photos/beach.jpg"))
            click(wait_for("push button", "Undo"))
            wait_for("label", regex=r"^Restored 2 files$", timeout=30)
            check("undo puts the cloud files back byte for byte", snapshot(cl) == cloud_before)
            click(wait_for("label", "History"))
            check("history lists the cloud batch", wait_for("label", regex=r"^Moved on the cloud drive 2 files", timeout=10))
            shot("cloud-history")
        else:
            log("  (rclone not installed: cloud step skipped)")

        log("step 15: collapsible sidebar, excluding a group, saving results for later")
        proc.terminate(); proc.wait(10)
        env6 = {k: v for k, v in env.items() if not k.startswith("DEDUPER_AUTOSCAN")}
        env6.update(DEDUPER_AUTOSCAN=f"{LIB}:{LIB}/Protected", DEDUPER_AUTOSCAN_START="1", DEDUPER_MODE="0", DEDUPER_NO_TOUR="1")
        proc = subprocess.Popen([BIN], env=env6, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
        app_root()
        try:
            # The drive from step 14 is still in the list: scan this computer.
            click(wait_for("push button", "This Computer", timeout=6))
        except AssertionError:
            pass
        text_of(r"can be freed$")
        side = wait_for("toggle button", "Sidebar")
        click(side)
        time.sleep(0.8)
        check("the sidebar toggle hides the scan types", not checked(wait_for("toggle button", "Sidebar")))
        shot("sidebar-hidden")
        before_sel = text_of(r"files selected|No files selected")
        n_before = int(before_sel.split()[0]) if before_sel[0].isdigit() else 0
        click(wait_for("label", regex=r"^Group 1 · "))
        subprocess.run(["xdotool", "key", "Menu"], check=True)
        click(wait_for("push button", "Exclude Group from Selection", timeout=10))
        time.sleep(0.8)
        check("the group is marked excluded", wait_for("label", regex=r"^Group 1 · .* · excluded from selection$", timeout=10))
        after_sel = text_of(r"files selected|No files selected")
        n_after = int(after_sel.split()[0]) if after_sel[0].isdigit() else 0
        check(f"its files left the selection ({n_before} -> {n_after})", n_after < n_before)
        shot("group-excluded")
        subprocess.run(["xdotool", "key", "ctrl+s"], check=True)
        check("Save for Later confirms", wait_for("label", regex=r"^Saved .* for later", timeout=10))
        sdir = f"{HOME}/.local/share/deduper/saved"
        saved_files = [f for f in os.listdir(sdir) if f.endswith(".json")] if os.path.isdir(sdir) else []
        rev = json.load(open(f"{sdir}/{saved_files[0]}")) if saved_files else {}
        check("the review is saved with the exclusion and the selection",
              len(saved_files) == 1 and len(rev.get("excluded", [])) == 1 and sum(rev["selection"]["marked"]) == n_after)
        proc.terminate(); proc.wait(10)
        env7 = {k: v for k, v in env6.items() if not k.startswith("DEDUPER_AUTOSCAN")}
        proc = subprocess.Popen([BIN], env=env7, stdout=open(f"{SHOTS}/app.log", "a"), stderr=subprocess.STDOUT)
        app_root()
        wait_for("push button", "Start Scan")
        time.sleep(0.5)
        check("the hidden sidebar is remembered", not checked(wait_for("toggle button", "Sidebar"))
              and json.load(open(f"{HOME}/.config/deduper/settings.json")).get("sidebar_hidden") is True)
        click(wait_for("toggle button", "Sidebar"))
        time.sleep(0.8)
        click(wait_for("label", "History"))
        check("History lists the saved review", wait_for("label", "Saved for later", timeout=10))
        shot("saved-list")
        click(wait_for("push button", "Open"))
        check("the saved review opens with its exclusion", wait_for("label", regex=r"· excluded from selection$", timeout=20))
        check("and its selection", find_all("label", regex=rf"^{n_after} files selected") if n_after else find_all("label", "No files selected"))
        shot("saved-opened")
        # The History row is still highlighted here: clicking it must open History again.
        click(wait_for("label", "History"))
        check("History opens again from a saved review", wait_for("label", "Saved for later", timeout=10))
        click(wait_for("push button", "Open"))
        wait_for("label", regex=r"· excluded from selection$", timeout=20)

        log("step 16: User Manual, CSV export and import")
        fkey("F10")
        time.sleep(0.8)
        # GTK 4.14 menu items have no accessible names, so walk the menu with the keyboard:
        # the fifth item is User Manual, right after Welcome Tour.
        items = [n for a in pyatspi.Registry.getDesktop(0) for n in walk(a) if role_of(n) == "menu item"]
        check(f"the main menu has 7 items ({len(items)})", len(items) == 7)
        for _ in range(4):  # the first item is highlighted when the menu opens
            subprocess.run(["xdotool", "key", "Down"], check=True)
            time.sleep(0.15)
        shot("menu")
        subprocess.run(["xdotool", "key", "Return"], check=True)
        check("its fifth item, below Welcome Tour, opens the User Manual", wait_for("label", "Getting started", timeout=10))
        subprocess.run(["xdotool", "key", "Escape"], check=True)
        gone("label", "Saving, exporting and importing", timeout=10)
        time.sleep(1.5)
        fkey("F1")
        check("F1 opens the User Manual", wait_for("label", "Getting started", timeout=10) and find_all("label", "Saving, exporting and importing"))
        shot("manual")
        time.sleep(0.5)
        subprocess.run(["xdotool", "type", "--delay", "20", "rclone"], check=True)
        time.sleep(1.0)
        check("searching the manual narrows the chapters", find_all("label", "Cloud drives") and not find_all("label", "Keyboard shortcuts"))
        shot("manual-search")
        subprocess.run(["xdotool", "key", "Escape"], check=True)  # clears the search
        time.sleep(0.3)
        subprocess.run(["xdotool", "key", "Escape"], check=True)  # closes the dialog
        gone("label", "Saving, exporting and importing", timeout=10)
        csv_path = f"{HOME}/exported.csv"
        click(wait_for("toggle button", "Export or Import"))
        click(wait_for("push button", "Export as CSV…", timeout=10))
        time.sleep(1.5)
        subprocess.run(["xdotool", "key", "ctrl+a"], check=True)
        subprocess.run(["xdotool", "type", "--delay", "10", csv_path], check=True)
        time.sleep(0.5)
        subprocess.run(["xdotool", "key", "Return"], check=True)
        end = time.time() + 10
        while time.time() < end and not os.path.exists(csv_path):
            time.sleep(0.3)
        import csv as _csv
        rows = list(_csv.DictReader(open(csv_path))) if os.path.exists(csv_path) else []
        check("Export as CSV writes the selection, keepers and the excluded group",
              rows and sum(r["selected"] == "true" for r in rows) == n_after and any(r["excluded"] == "true" for r in rows)
              and all(not (r["keeper"] == "true" and r["selected"] == "true") for r in rows))
        # Edit it like a spreadsheet would: untick one selected file.
        first = next((r for r in rows if r["selected"] == "true"), None)
        if first:
            first["selected"] = "false"
        edited = f"{HOME}/edited.csv"
        with open(edited, "w", newline="") as fh:
            w = _csv.DictWriter(fh, fieldnames=list(rows[0]))
            w.writeheader(); w.writerows(rows)
        click(wait_for("toggle button", "Export or Import"))
        click(wait_for("push button", "Import from CSV…", timeout=10))
        # Pick the file in the dialog through AT-SPI, not the keyboard: Xvfb has no window manager,
        # so typed keys go to whichever window is under the pointer, which may not be this dialog.
        dlg = window("Import results from CSV")
        click(find_in(dlg, "label", os.path.basename(edited)))
        click(find_in(dlg, "push button", "Open"))
        want = n_after - 1
        check(f"Import from CSV opens the edited sheet with its selection ({want})",
              wait_for("label", regex=rf"^{want} files? selected" if want else r"^No files selected", timeout=20))
        check("and the excluded group", find_all("label", regex=r"· excluded from selection$"))
        shot("csv-imported")

        log("step 17: folding groups")
        def file_boxes():
            return len(find_all("check box", regex=r"^Select /"))
        n_files = file_boxes()
        click(wait_for("push button", "Collapse Group 2", timeout=10))
        time.sleep(0.8)
        folded_label = find_all("label", regex=r"^Group 2 · \d+ files · .* · \d+ selected$")
        check(f"the arrow folds group 2 to its header ({n_files} -> {file_boxes()} files shown)", file_boxes() < n_files and folded_label)
        shot("group-folded")
        subprocess.run(["xdotool", "key", "Right"], check=True)
        time.sleep(0.8)
        check("Right unfolds it again", file_boxes() == n_files and find_all("push button", "Collapse Group 2"))
        subprocess.run(["xdotool", "key", "Left"], check=True)
        time.sleep(0.8)
        check("Left folds the highlighted group", file_boxes() < n_files)
        click(wait_for("push button", "Collapse All Groups"))
        time.sleep(0.8)
        check("Collapse All Groups leaves only the headers", file_boxes() == 0 and find_all("push button", "Expand All Groups"))
        shot("all-folded")
        click(wait_for("push button", "Expand All Groups"))
        time.sleep(0.8)
        check("Expand All Groups shows every file again", file_boxes() == n_files)
        check("folding never changes the selection", find_all("label", regex=rf"^{want} files? selected" if want else r"^No files selected"))
    except Exception:
        traceback.print_exc()
        shot("exception")
        checks.append(("scenario completed", False))
    finally:
        proc.terminate()
    passed = sum(1 for _, ok in checks if ok)
    log(f"\n{passed}/{len(checks)} GUI end-to-end checks passed")
    sys.exit(0 if passed == len(checks) else 1)

if __name__ == "__main__":
    main()
