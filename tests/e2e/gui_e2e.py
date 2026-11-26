#!/usr/bin/env python3
"""End-to-end test of the desktop app, driven like a user.

Widgets are located through the accessibility tree (AT-SPI) by their visible text, then clicked
with real pointer events (xdotool). Results are checked both on screen and on disk.

Run via tests/e2e/run_gui.sh (needs Xvfb, D-Bus, at-spi2-core, python3-pyatspi, xdotool).
Env: DEDUPER_GTK (binary), E2E_LIB (fixture library copy), E2E_HOME, E2E_SHOTS (screenshot dir).
"""
import hashlib, json, os, re, subprocess, sys, time, traceback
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
    subprocess.run(["import", "-window", "root", "-crop", "1280x800+0+0", path], check=False)
    return path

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
            if role and n.getRoleName() != role:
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

def click(node):
    """Activate a widget the way assistive technology does: a button's click action, a checkbox's
    toggle, or selecting the list row that contains a label. (GTK 4 reports widget positions
    relative to their parent, so pointer coordinates from AT-SPI are not reliable.)"""
    if node.getRoleName() == "check box" and not _actions(node)[1]:
        # GTK 4's CheckButton exposes no AT-SPI action. Do what a keyboard user does in the
        # results list: highlight the file's row, then press Space.
        row = node
        while row is not None and row.getRoleName() != "table row":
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
        role = n.getRoleName()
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
    raise AssertionError(f"don't know how to activate {node.getRoleName()} {node.name!r}")

def sensitive(node):
    return node.getState().contains(pyatspi.STATE_SENSITIVE)

def checked(node):
    return node.getState().contains(pyatspi.STATE_CHECKED)

def text_of(regex):
    return wait_for("label", regex=regex).name

# ------------------------------------------------------------------ scenario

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
        check("default auto-select marks only the 2 identical copies", find_all("label", "2 files selected · 417.3 KB"))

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
