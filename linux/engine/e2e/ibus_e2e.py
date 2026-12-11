"""Headless IBus E2E for bopomola-engine (LINUX-C1 §2.2 item 11, LINUX-C2S §3; docs/spec/linux.md §6).

Run by e2e.sh inside a private dbus-run-session with two private ibus-daemons (A, and B for the second-engine check) that share
one XDG_DATA_HOME; never touches the desktop's IBus. The engine binary is a development build (`--features dev`).
Checks, in order:
  C1: hk4g4 + Enter commits 測試; Down then 2 picks the second candidate; each of the 19 everyday full-width marks commits
  exactly through its path (key_scheme 2 and punctuation layout 2, the Linux defaults, LINUX-C8: libchewing's keys and Down
  lists); C8: the backtick symbol menu (first level, second level, insert); Shift+Space turns Space into the full-width space
  and back.
  C2S: the IBus privacy numbers match the installed typelib; Normal: a picked second candidate is learned (learning.tsv 0600,
  learning/ 0700, engine.lock 0600); PASSWORD, PIN and (IBus >= 1.5.34) HIDDEN_TEXT pass every key through; turning PASSWORD on
  mid-composition clears it without committing; PRIVATE types and picks as usual without touching learning.tsv; PRIVATE half way
  then Normal then Enter does not learn either (sticky); a second engine on daemon B with the same XDG_DATA_HOME creates nothing
  and leaves learning.tsv alone; supervisor and worker are not dumpable (/proc/<pid> owned by root); the settings file is
  hot-reloaded within 4 s (candidate orientation, Shift+, output) and learning still writes the same learning.tsv after a
  rebuild (pack change); after kill -KILL of the worker a new one appears within 3 s and typing works again within 15 s; the
  5th kill within 60 s ends the supervisor.
  C2: the passive prediction row (first label the Tab glyph, other labels empty, cursor not visible) appears without a further key
  and is not hidden while it is pending; Tab enters it (labels 1-9, cursor visible) and a pick commits; a background rerank updates
  the preedit without Enter; InputMode (中) and FullWidth (半) are registered together in one PropList under KeyScheme=2 (and
  re-registered without FullWidth under KeyScheme=1) and follow PropertyActivate / Shift+Space; a lone right Shift (ShiftToggle=1,
  ShiftSide=1, written to the settings file and hot-reloaded) switches (empty composition: every key goes to the app;
  mid-composition: the composition stays and Shift+h, Shift+1 add `H!`); Shift+letter and the left Shift do not; a switch
  with a passive row showing hides it and later keys stay with the app; at PASSWORD neither a tap nor PropertyActivate switches;
  a daemon older than 1.5.33 gets underline attributes only.
With --installed (run by e2e-installed.sh on the installed packages, LINUX-C9a §2.4 item 4): one private daemon, a release
build, no second daemon and no DAEMON_PID; only hk4g4 + Enter commits 測試, then the learning base the engine opened at load sits in
this account's XDG_DATA_HOME (bopomola/ 0700 and engine.lock 0600, owned by this account). Nothing is picked, so nothing is learned.
Prints one PASS/FAIL/SKIP line per check, exits 1 on any failure. Typed text appears only in this test's own output (fixed public
strings), never from the engine. Signals go only to the worker PIDs this test read from the supervisor's children.
"""
import os
import re
import signal
import subprocess
import sys
import time

import gi

gi.require_version("IBus", "1.0")
from gi.repository import Gio, GLib, IBus  # noqa: E402

SHIFT = IBus.ModifierType.SHIFT_MASK
RELEASE = IBus.ModifierType.RELEASE_MASK

# US keycap -> (evdev code, unshifted keysym, shifted keysym)
ROWS = [
    ("1234567890-=", 2, "!@#$%^&*()_+"),
    ("qwertyuiop[]", 16, "QWERTYUIOP{}"),
    ("asdfghjkl;'`", 30, 'ASDFGHJKL:"~'),
    ("zxcvbnm,./", 44, "ZXCVBNM<>?"),
]
KEYS = {}
for plain, first, shifted in ROWS:
    for i, c in enumerate(plain):
        KEYS[c] = (first + i, ord(c), ord(shifted[i]))
KEYS["\\"] = (43, ord("\\"), ord("|"))
SPECIAL = {
    "Return": (28, 0xFF0D), "Down": (108, 0xFF54), "Escape": (1, 0xFF1B), "space": (57, 0x20),
    "Tab": (15, 0xFF09), "Page_Down": (109, 0xFF56),
}
SHIFT_KEYS = {"L": (42, 0xFFE1), "R": (54, 0xFFE2)}
TAB_GLYPH = "\u21e5"

# docs/spec/windows-tip.md §5.11 item 12 (a public row of eval/dev/user-reported.txt, ㄋㄧˇ ㄗㄞˋ ㄒㄧㄢˇ ㄕˋ ㄧ ㄘˋ): typed on the standard
# layout, the n-gram shows the first text, the semantic rerank changes it to the second.
RERANK_KEYS = "s u 3 y 9 4 v u 0 3 g 4 u space h 4".split()
RERANK_NGRAM, RERANK_TEXT = "你在顯示一次", "你再顯示一次"

DATA = os.path.join(os.environ.get("XDG_DATA_HOME", ""), "bopomola")
LEARN_DIR = os.path.join(DATA, "learning")
LEARN_FILE = os.path.join(LEARN_DIR, "learning.tsv")
LOCK_FILE = os.path.join(DATA, "engine.lock")
SETTINGS = os.path.join(os.environ.get("XDG_CONFIG_HOME", ""), "bopomola", "settings.conf")

HK4G4 = "hk4g4"  # 測試
NIHAO = "su3cl3"  # 你好
DIANNAO = "2u04sl3"  # 電腦


def pump(seconds=0.05):
    end = time.time() + seconds
    ctx = GLib.MainContext.default()
    while time.time() < end:
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.005)


class Client:
    def __init__(self, name):
        self.commits = []
        self.table = []
        self.orientation = None
        self.preedit = ""
        # LINUX-C2: every lookup-table signal in arrival order, ("table", visible, candidates, labels, cursor_visible) or ("hide",);
        # the preedit texts; the InputMode signals seen on the bus; the attribute types seen on a visible preedit (1 underline, 4 hint).
        self.events = []
        self.preedits = []
        self.mode_updates = []
        self.mode_registers = []
        self.attr_types = set()
        self.bus = IBus.Bus()
        if not self.bus.is_connected():
            raise SystemExit("FAIL no IBus bus")
        self.ic = self.bus.create_input_context(name)
        caps = IBus.Capabilite.PREEDIT_TEXT | IBus.Capabilite.FOCUS | IBus.Capabilite.LOOKUP_TABLE
        self.ic.set_capabilities(caps)
        self.ic.connect("commit-text", lambda _ic, t: self.commits.append(t.get_text()))
        self.ic.connect("update-lookup-table", self._on_table)
        self.ic.connect("hide-lookup-table", self._on_hide)
        self.ic.connect("update-preedit-text", self._on_preedit)
        self.ic.connect("hide-preedit-text", lambda _ic: self._set_preedit(""))
        # ibus-daemon does not hand an engine's property signals to the input context (only to a panel, and there is none here), so
        # listen on the bus itself, before the engine is selected: the daemon routes a signal to the match rules clients added.
        conn = self.bus.get_connection()
        for member in ("RegisterProperties", "UpdateProperty"):
            conn.signal_subscribe(None, "org.freedesktop.IBus.Engine", member, None, None, Gio.DBusSignalFlags.NONE, self._on_prop)
        self.ic.focus_in()
        self.ic.set_engine("bopomola")
        pump(0.5)
        # IBus >= 1.5.31 enables use-global-engine by default even under --config=disable, so set_engine on the input context alone
        # leaves GlobalEngine unset and does not spawn the engine until the global engine is set.
        if self.bus.get_global_engine() is None:
            self.bus.set_global_engine("bopomola")
            pump(0.5)

    def _on_prop(self, _conn, _sender, _path, _iface, name, params, *_):
        (self.mode_registers if name == "RegisterProperties" else self.mode_updates).append(params.print_(False))

    def _on_hide(self, _ic):
        self.events.append(("hide",))
        self.table.clear()

    def _on_table(self, _ic, t, visible):
        n = t.get_number_of_candidates()
        cands = [t.get_candidate(i).get_text() for i in range(n)]
        labels = [(t.get_label(i).get_text() if t.get_label(i) is not None else None) for i in range(n)]
        self.events.append(("table", bool(visible), cands, labels, bool(t.is_cursor_visible())))
        self.table[:] = cands if visible else []
        self.orientation = t.get_orientation()

    def _set_preedit(self, s):
        self.preedit = s

    def _on_preedit(self, _ic, t, _cursor, visible):
        self.preedit = t.get_text() if visible else ""
        self.preedits.append(self.preedit)
        attrs = t.get_attributes()
        i = 0
        while visible and attrs is not None and attrs.get(i) is not None:
            self.attr_types.add(int(attrs.get(i).get_attr_type()))
            i += 1

    def press(self, key, shift=False):
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, plain, shifted = KEYS[key]
            sym = shifted if shift else plain
        state = SHIFT if shift else 0
        handled = self.ic.process_key_event(sym, code, state)
        self.ic.process_key_event(sym, code, state | RELEASE)
        pump()
        return handled

    def type(self, keys):
        return [self.press(k) for k in keys]

    def shift_event(self, side, release):
        code, sym = SHIFT_KEYS[side]
        self.ic.process_key_event(sym, code, (SHIFT | RELEASE) if release else 0)
        pump()

    def shift_tap(self, side):
        self.shift_event(side, False)
        self.shift_event(side, True)

    def visible_row(self):
        """The lookup table now on screen, or None when it is hidden (or nothing was ever sent)."""
        for ev in reversed(self.events):
            return None if ev[0] == "hide" else (ev if ev[1] else None)
        return None

    def last_prop(self, key):
        for u in reversed(self.mode_updates):
            if f"'{key}'" in u:
                return u
        return ""

    def last_mode(self):
        return self.last_prop("InputMode")

    def content(self, purpose, hints):
        self.ic.set_content_type(purpose, hints)
        pump(0.3)

    def wait_ready(self, limit=60):
        """Until the models load the engine passes keys through."""
        deadline = time.time() + limit
        while not self.press("h"):
            if time.time() > deadline:
                return False
            time.sleep(0.2)
        self.press("Escape")
        self.commits.clear()
        return True

    def pick_other(self, keys):
        """Types `keys`, opens candidates, picks the first one that differs from the composition, Enter.
        Returns (shown, composition, committed, picked): `picked` is the text of the candidate it chose (None when there was none).
        With the prediction row on, the list starts with the row's items; any same-length candidate that differs from the
        composition is a dictionary reselection (docs/spec/prediction.md §5), so the choice does not depend on how many there are."""
        self.commits.clear()
        self.type(keys)
        self.press("Down")
        shown = list(self.table)
        current = self.preedit
        idx = next((i for i, w in enumerate(shown[:9]) if w != current and len(w) == len(current)), None)
        if idx is not None:
            self.press(str(idx + 1))
        self.press("Return")
        got = "".join(self.commits)
        self.press("Escape")
        self.commits.clear()
        return shown, current, got, (shown[idx] if idx is not None else None)


failures = 0


def check(name, ok, detail=""):
    global failures
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else " " + detail), flush=True)
    failures += 0 if ok else 1


def skip(name, why):
    print(f"SKIP {name} ({why})", flush=True)


def snapshot(path):
    try:
        st = os.stat(path)
        with open(path, "rb") as f:
            return (f.read(), st.st_mtime_ns, st.st_ino)
    except FileNotFoundError:
        return None


def tree(path):
    out = []
    for root, dirs, files in os.walk(path):
        for n in sorted(dirs + files):
            p = os.path.join(root, n)
            st = os.lstat(p)
            out.append((p, st.st_size, st.st_mtime_ns))
    return sorted(out)


def mode(path):
    return os.stat(path).st_mode & 0o777


def children(pid):
    """PIDs whose parent is `pid` (from /proc/<n>/stat; no name matching)."""
    kids = []
    for n in os.listdir("/proc"):
        if not n.isdigit():
            continue
        try:
            with open(f"/proc/{n}/stat") as f:
                stat = f.read()
        except OSError:
            continue
        fields = stat[stat.rfind(")") + 2:].split()
        if int(fields[1]) == pid:
            kids.append(int(n))
    return kids


def ended(pid):
    """Gone, or a zombie its parent has not reaped yet."""
    try:
        with open(f"/proc/{pid}/stat") as f:
            stat = f.read()
    except OSError:
        return True
    return stat[stat.rfind(")") + 2:].split()[0] == "Z"


def wait_for(cond, limit, step=0.1):
    deadline = time.time() + limit
    while time.time() < deadline:
        v = cond()
        if v:
            return v
        pump(step)
    return cond()


def write_settings(text):
    os.makedirs(os.path.dirname(SETTINGS), exist_ok=True)
    tmp = SETTINGS + ".tmp"
    with open(tmp, "w") as f:
        f.write(text)
    os.replace(tmp, SETTINGS)


PASSED_THROUGH = "<passed through>"


def shift_comma(c):
    """What Shift+, does with an empty composition: the committed text, or PASSED_THROUGH when the engine does not take the key
    (KeyScheme=1, rule 2m S0: the app gets the half-width < itself)."""
    c.commits.clear()
    if not c.press(",", shift=True):
        c.commits.clear()
        return PASSED_THROUGH
    c.press("Return")
    got = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    return got


def bracket_list(c):
    """The candidates `[` then Down lists with an empty composition: libchewing's row under key scheme 2 with punctuation layout 2
    (【 fifth), the Windows table's 「 row otherwise (【 seventh)."""
    return down_list(c, "[")


def down_list(c, key, shift=False):
    """The candidates the punctuation `key` then Down lists with an empty composition."""
    c.commits.clear()
    c.press(key, shift=shift)
    c.press("Down")
    got = list(c.table)
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    return got


def hk4g4_commit(c):
    """What hk4g4 + Enter commits now (測試 under the standard layout), leaving the composition empty."""
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    got = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    return got


def second_engine():
    """Daemon B's client (run as a subprocess with IBUS_ADDRESS pointing at daemon B)."""
    c = Client("bopomola-e2e-second")
    if not c.wait_ready(90):
        check("second engine loads", False, "never handled a key within 90 s")
        return 1
    before_tree, before = tree(DATA), snapshot(LEARN_FILE)
    shown, _current, got, picked = c.pick_other(NIHAO)
    check("second engine types and picks", picked is not None and got == picked, repr((shown[:3], got)))
    check("second engine leaves learning.tsv alone", snapshot(LEARN_FILE) == before)
    check("second engine creates and changes nothing", tree(DATA) == before_tree)
    return 0 if failures == 0 else 1



def installed():
    """The installed-package check (--installed): the C1 commit and where the engine keeps its per-user files."""
    c = Client("bopomola-e2e-installed")
    if not c.wait_ready(90):
        print("FAIL engine never handled a key within 90 s")
        return 1
    c.type(HK4G4)
    c.press("Return")
    check("hk4g4 Enter commits 測試", c.commits == ["測試"], repr(c.commits))
    c.press("Escape")
    c.commits.clear()
    # The engine takes the learning lock at load (learnlock.rs), before it handles any key: the base exists by now.
    owner = [os.stat(p).st_uid for p in (DATA, LOCK_FILE)] if os.path.exists(LOCK_FILE) else None
    check("the engine's per-user files are bopomola/ 0700 and engine.lock 0600 in XDG_DATA_HOME, owned by this account",
          owner == [os.getuid()] * 2 and (mode(DATA), mode(LOCK_FILE)) == (0o700, 0o600),
          repr((DATA, owner, oct(mode(DATA)) if os.path.isdir(DATA) else None)))
    print(f"RESULT {'PASS' if failures == 0 else 'FAIL'} failures={failures}")
    return 0 if failures == 0 else 1


def ibus_version():
    """The installed IBus version. The typelib has no get_*_version functions (AttributeError on ubuntu-24.04 CI), so try the
    MAJOR_VERSION/MINOR_VERSION/MICRO_VERSION constants of ibusversion.h, else parse `/usr/bin/ibus version` ("IBus 1.5.29")."""
    try:
        return (int(IBus.MAJOR_VERSION), int(IBus.MINOR_VERSION), int(IBus.MICRO_VERSION))
    except AttributeError:
        out = subprocess.run(["/usr/bin/ibus", "version"], capture_output=True, text=True, timeout=10, check=True).stdout
        m = re.search(r"(\d+)\.(\d+)\.(\d+)", out)
        if not m:
            raise SystemExit("cannot read the IBus version from %r" % out)
        return tuple(int(x) for x in m.groups())


def is_passive(ev):
    """A lookup-table event that is the passive prediction row: the Tab glyph first, empty labels after, no visible cursor."""
    return ev is not None and ev[3][:1] == [TAB_GLYPH] and all(l == "" for l in ev[3][1:]) and not ev[4]


def c2_steps(c, version):
    """LINUX-C2: prediction row, background results, InputMode, single Shift, preedit attributes (docs/spec/linux.md §2.2-§2.5)."""
    hk4g4 = list(HK4G4)

    def settle():
        """Back to nothing composed, nothing on screen, quiet (the mode is put back by the step that changed it)."""
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        pump(0.3)

    def mode_is(symbol):
        return wait_for(lambda: f"'{symbol}'" in c.last_mode(), 3)

    # Single Shift is a setting (default off): turn it on through the settings file; the hot reload applies it (rebuilding back to
    # default PunctLayout=2 after the C8 PunctLayout=1 check, so allow the 15 s rebuild budget). Probe with a tap until the switch
    # happens (a tap that arrives before the reload does nothing), then tap back.
    write_settings("ShiftToggle=1\nShiftSide=1\n")
    t0 = time.time()
    on = False
    while time.time() - t0 < 15 and not on:
        n = len(c.mode_updates)
        c.shift_tap("R")
        on = wait_for(lambda: any("'InputMode'" in u for u in c.mode_updates[n:]), 1.0)
    check("ShiftToggle=1 from the hot-reloaded settings file: a right Shift tap switches", on, "no UpdateProperty in 15 s")
    if on and "'英'" in c.last_mode():
        c.shift_tap("R")
        mode_is("中")
    settle()

    # InputMode and FullWidth: registered together under KeyScheme=2 after Enable/FocusIn.
    check("InputMode (中) and FullWidth (半) registered together under KeyScheme=2",
          any("'InputMode'" in r and "'中'" in r and "'FullWidth'" in r and "'半'" in r for r in c.mode_registers),
          repr(c.mode_registers[:2]))

    # Passive prediction row: shown by the timer, no further key, and not hidden while it is pending.
    c.type(hk4g4[:-1])
    pump(0.4)
    n0 = len(c.events)
    c.press("4")  # the key that completes 試: its answer has no row yet, the background prediction is pending
    appeared = wait_for(lambda: is_passive(c.visible_row()), 5)
    row = c.visible_row()
    check("passive prediction row appears without another key", appeared, repr(c.events[n0:]))
    first = c.events[n0] if len(c.events) > n0 else None
    check("no HideLookupTable while the prediction is pending", first is not None and first[0] == "table" and first[1], repr(c.events[n0:n0 + 2]))
    if row:
        check("passive row: first label is the Tab glyph, the others empty, cursor not visible", is_passive(row), repr(row[3:]))
        check("passive row: one label per item", len(row[2]) >= 1 and len(row[3]) == len(row[2]), repr(row[2:4]))
    first_item = row[2][0] if row else ""
    c.press("Tab")
    entered = c.visible_row()
    labels_ok = entered is not None and entered[4] and entered[3] == [str(i + 1) for i in range(len(entered[2]))]
    check("Tab enters the row: labels 1-9 and a visible cursor", labels_ok, repr(entered))
    if entered:
        check("entered row keeps the same first item", entered[2][:1] == [first_item], repr((first_item, entered[2][:1])))
    c.commits.clear()
    c.press("1")
    c.press("Return")
    got = "".join(c.commits)
    check("picking the first item then Enter commits the composition with it", len(c.commits) == 1 and first_item in got, repr((first_item, c.commits)))
    settle()

    # Background rerank reaches the screen without Enter.
    del c.preedits[:]
    for k in RERANK_KEYS:
        c.press(k)
    check("the n-gram's text shows first", RERANK_NGRAM in c.preedits, repr(c.preedits[-3:]))
    reranked = wait_for(lambda: bool(c.preedits) and c.preedits[-1] == RERANK_TEXT, 5)
    check("the reranked text replaces it without Enter", reranked and c.commits == [], repr((c.preedits[-3:], c.commits)))
    settle()

    # Chinese/English through the property (PropertyActivate), nothing composed.
    n_upd = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    ok = wait_for(lambda: len(c.mode_updates) > n_upd and "'英'" in c.last_mode(), 3)
    check("InputMode symbol becomes 英 after a switch", ok, repr(c.mode_updates[n_upd:]))
    check("English with nothing composed: every key goes to the app", [c.press("h"), c.press("k")] == [False, False])
    n_upd = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    ok = wait_for(lambda: len(c.mode_updates) > n_upd and "'中'" in c.last_mode(), 3)
    check("InputMode symbol returns to 中", ok, repr(c.mode_updates[n_upd:]))
    check("Chinese again: the zhuyin keys are the engine's", c.press("h") is True)
    settle()

    # Lone right Shift, nothing composed.
    n_upd = len(c.mode_updates)
    c.shift_tap("R")
    ok = wait_for(lambda: len(c.mode_updates) > n_upd and "'英'" in c.last_mode(), 3)
    check("a lone right Shift switches to English (symbol 英)", ok, repr(c.mode_updates[n_upd:]))
    check("after it, hk go to the app", [c.press("h"), c.press("k")] == [False, False])
    c.shift_tap("R")
    check("a second tap switches back", mode_is("中") and c.press("h") is True, repr(c.last_mode()))
    settle()

    # ShiftSide=1: the left Shift does not switch, and neither does Shift+letter (or Shift held over a letter).
    n_upd = len(c.mode_updates)
    c.shift_tap("L")
    pump(0.2)
    check("the left Shift does not switch when only the right one is chosen", len(c.mode_updates) == n_upd and c.press("h") is True)
    settle()
    c.shift_event("R", False)
    c.press("h", shift=True)
    c.shift_event("R", True)
    pump(0.2)
    check("Shift+letter does not switch", len(c.mode_updates) == n_upd)
    settle()

    # Lone right Shift mid-composition: the composition stays, the next characters are English in the same composition.
    c.type("hk4")
    pump(0.3)
    before = c.preedit
    c.shift_tap("R")
    check("mid-composition tap switches", mode_is("英"), repr(c.last_mode()))
    check("the composition is kept", bool(before) and c.preedit == before, repr((before, c.preedit)))
    handled = [c.press("h", shift=True), c.press("1", shift=True)]
    check("Shift+h and Shift+1 are the engine's in English", handled == [True, True], repr(handled))
    check("the preedit ends with H!", c.preedit.startswith(before[:1]) and c.preedit.endswith("H!"), repr(c.preedit))
    c.commits.clear()
    c.press("Return")
    check("Enter commits it as one composition", len(c.commits) == 1 and c.commits[0].endswith("H!"), repr(c.commits))
    c.shift_tap("R")
    check("back to Chinese", mode_is("中"), repr(c.last_mode()))
    settle()

    # A switch while a passive row shows (mid-composition): hidden before the next key, no lookup table update after it;
    # once the composition is committed, later keys go to the app.
    c.type("hk4")
    shown_row = wait_for(lambda: is_passive(c.visible_row()), 5)
    check("a passive row shows while a syllable is composed", shown_row, repr(c.events[-2:]))
    n_ev = len(c.events)
    c.shift_tap("R")
    hidden = wait_for(lambda: any(e[0] == "hide" or not e[1] for e in c.events[n_ev:]), 3)
    check("the switch hides the row before the next key", hidden, repr(c.events[n_ev:]))
    n_ev = len(c.events)
    pump(0.3)
    check("no lookup table update after the switch", not any(e[0] == "table" for e in c.events[n_ev:]), repr(c.events[n_ev:]))
    c.press("Return")
    n_ev = len(c.events)
    check("after committing in English, keys go to the app", [c.press("h"), c.press("k")] == [False, False])
    pump(0.3)
    check("no lookup table update after it", not any(e[0] == "table" for e in c.events[n_ev:]), repr(c.events[n_ev:]))
    c.shift_tap("R")
    mode_is("中")
    settle()

    # The privacy gate covers the new paths: at PASSWORD neither a tap nor PropertyActivate switches or reaches the core.
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    n_upd = len(c.mode_updates)
    c.shift_tap("R")
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    pump(0.5)
    check("PASSWORD: a Shift tap and PropertyActivate switch nothing", len(c.mode_updates) == n_upd, repr(c.mode_updates[n_upd:]))
    c.content(0, 0)
    check("after PASSWORD the mode is still Chinese and the engine types", c.press("h") is True)
    settle()

    # IBUS_ATTR_TYPE_HINT only for a daemon of 1.5.33 or later (the entry reads `/usr/bin/ibus version` the same way); CI's is 1.5.29.
    if version >= (1, 5, 33):
        check("attributes: underline and hint on IBus %d.%d.%d" % version, {1, 4} <= c.attr_types, repr(c.attr_types))
    else:
        check("attributes: the underline only on IBus %d.%d.%d" % version, c.attr_types == {1}, repr(c.attr_types))


def main():
    IBus.init()
    if "--second" in sys.argv:
        return second_engine()
    if "--installed" in sys.argv:
        return installed()
    version = ibus_version()
    print("IBus %d.%d.%d" % version, flush=True)
    check("IBus purpose and hint numbers match privacy.rs",
          (int(IBus.InputPurpose.PASSWORD), int(IBus.InputPurpose.PIN), int(IBus.InputHints.PRIVATE)) == (8, 9, 2048))
    hidden = getattr(IBus.InputHints, "HIDDEN_TEXT", None)
    if hidden is not None:
        check("IBus HIDDEN_TEXT matches privacy.rs", int(hidden) == 4096, repr(int(hidden)))

    c = Client("bopomola-e2e")
    if not c.wait_ready():
        print("FAIL engine never handled a key within 60 s")
        return 1

    # C1: plain commit, then the marks (no learning of 測試 happens before the restart check).
    c.type(HK4G4)
    c.press("Return")
    check("hk4g4 Enter commits 測試", c.commits == ["測試"], repr(c.commits))
    c.commits.clear()

    # (mark, keys, down-index or None): LINUX-C8 (key scheme 2, punctuation layout 2); the index counts the typed mark as 1.
    marks = [
        ("，", [(",", True)], None), ("。", [(".", True)], None), ("、", [("'", False)], None),
        ("；", [("'", True)], None), ("：", [(";", True)], None), ("？", [("/", True)], None),
        ("！", [("1", True)], None), ("「", [("[", False)], None), ("」", [("]", False)], None),
        ("『", [("[", True)], None), ("』", [("]", True)], None), ("（", [("9", True)], None),
        ("）", [("0", True)], None), ("【", [("[", False)], 5), ("】", [("]", False)], 5),
        ("《", [("[", False)], 3), ("》", [("]", False)], 3), ("—", [("-", True)], None),
        ("…", [("'", False)], 4),
    ]
    for mark, keys, idx in marks:
        c.commits.clear()
        for k, s in keys:
            c.press(k, s)
        if idx is not None:
            c.press("Down")
            shown = list(c.table)
            if len(shown) < idx or shown[idx - 1] != mark:
                check(f"mark {mark}", False, f"candidate {idx} is not the mark: {shown!r}")
                c.press("Escape")
                c.press("Escape")
                continue
            c.press(str(idx))
        c.press("Return")
        check(f"mark {mark}", c.commits == [mark], repr(c.commits))
        c.press("Escape")
    c.commits.clear()

    # LINUX-C8 §3: the backtick opens the symbol menu; 常用符號 (third entry) opens its symbols; the first one is inserted at the cursor, not sent.
    c.commits.clear()
    c.press("`")
    first = list(c.table)
    ok = first[:3] == ["⋯", "※", "常用符號"]
    check("backtick opens the symbol menu (first level)", ok, repr(first))
    if ok:
        c.press("3")
        second = list(c.table)
        check("choosing 常用符號 opens its symbols", second[:2] == ["，", "、"], repr(second))
        c.press("1")
        check("the symbol is inserted, not sent, and the menu closes", c.commits == [] and c.table == [], repr((c.commits, c.table)))
        c.press("Return")
        check("Enter sends the inserted symbol", c.commits == ["，"], repr(c.commits))
    c.press("Escape")
    c.commits.clear()
    # Esc at the second level closes the whole menu.
    c.press("`")
    c.press("3")
    c.press("Escape")
    check("Esc at the second level closes the menu", c.table == [], repr(c.table))
    c.commits.clear()

    # Shift+Space toggles the full-width state: Space on an empty composition then sends U+3000, and back; PropertyActivate("FullWidth") works too.
    n_upd = len(c.mode_updates)
    handled = c.press("space", shift=True)
    fw_on = wait_for(lambda: any("'FullWidth'" in u and "'全'" in u for u in c.mode_updates[n_upd:]), 3)
    check("Shift+Space is handled and updates FullWidth to 全", handled and fw_on, repr((handled, c.mode_updates[n_upd:])))
    c.press("space")
    check("Space after Shift+Space is the full-width space", c.commits == ["\u3000"], repr(c.commits))
    c.commits.clear()
    n_upd = len(c.mode_updates)
    c.press("space", shift=True)
    fw_off = wait_for(lambda: any("'FullWidth'" in u and "'半'" in u for u in c.mode_updates[n_upd:]), 3)
    handled = c.press("space")
    check("Shift+Space again: Space goes to the app and FullWidth returns to 半", not handled and c.commits == [] and fw_off,
          repr((handled, c.commits, c.mode_updates[n_upd:])))
    c.commits.clear()
    n_upd = len(c.mode_updates)
    c.ic.property_activate("FullWidth", int(IBus.PropState.CHECKED))
    ok = wait_for(lambda: any("'FullWidth'" in u and "'全'" in u for u in c.mode_updates[n_upd:]), 3)
    c.press("space")
    check("PropertyActivate FullWidth turns full-width space on", ok and c.commits == ["\u3000"], repr((ok, c.commits)))
    c.commits.clear()
    n_upd = len(c.mode_updates)
    c.ic.property_activate("FullWidth", int(IBus.PropState.UNCHECKED))
    ok = wait_for(lambda: any("'FullWidth'" in u and "'半'" in u for u in c.mode_updates[n_upd:]), 3)
    handled = c.press("space")
    check("PropertyActivate FullWidth turns full-width space off", ok and not handled and c.commits == [], repr((ok, handled, c.commits)))
    c.commits.clear()

    # Normal: a picked second candidate is learned.
    shown, _current, got, picked = c.pick_other(NIHAO)
    check("Down then a pick then Enter commits the picked candidate", picked is not None and got == picked, repr((shown[:3], got)))
    learned = snapshot(LEARN_FILE) is not None
    check("Normal pick writes learning/learning.tsv", learned, LEARN_FILE)
    if learned:
        check("learning.tsv 0600, learning/ 0700, engine.lock 0600",
              (mode(LEARN_FILE), mode(LEARN_DIR), mode(LOCK_FILE)) == (0o600, 0o700, 0o600),
              repr((oct(mode(LEARN_FILE)), oct(mode(LEARN_DIR)), oct(mode(LOCK_FILE)))))

    # PasswordOrPin: every key passes through.
    fields = [("PASSWORD", int(IBus.InputPurpose.PASSWORD), 0), ("PIN", int(IBus.InputPurpose.PIN), 0)]
    if hidden is not None and version >= (1, 5, 34):
        fields.append(("HIDDEN_TEXT", 0, int(hidden)))
    else:
        skip("HIDDEN_TEXT passes keys through", "IBus %d.%d.%d is older than 1.5.34" % version)
    for name, purpose, hints in fields:
        c.content(purpose, hints)
        c.commits.clear()
        handled = c.type(HK4G4)
        check(f"{name}: hk4g4 passes through key by key", handled == [False] * 5 and not c.commits, repr((handled, c.commits)))
        c.content(0, 0)

    # PASSWORD mid-composition: the composition is cleared, nothing is committed.
    c.commits.clear()
    c.type("hk4")
    had = c.preedit != ""
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    check("PASSWORD mid-composition clears it without committing", had and c.preedit == "" and not c.commits,
          repr((had, c.preedit != "", c.commits)))
    c.content(0, 0)
    c.press("Escape")
    c.commits.clear()

    # PRIVATE: types and picks as usual; learning.tsv is untouched.
    private = int(IBus.InputHints.PRIVATE)
    before = snapshot(LEARN_FILE)
    c.content(0, private)
    shown, _current, got, picked = c.pick_other(HK4G4)
    check("PRIVATE: hk4g4, a pick, Enter commits the picked candidate", picked is not None and got == picked,
          repr((shown[:3], got)))
    check("PRIVATE: learning.tsv bytes and mtime unchanged", snapshot(LEARN_FILE) == before)
    # PRIVATE half way, then Normal, then Enter: still not learned (the composition stays private).
    c.commits.clear()
    c.type(HK4G4)
    c.press("Down")
    if len(c.table) >= 2:
        c.press("2")
    c.content(0, 0)
    c.press("Return")
    check("PRIVATE then Normal then Enter commits", bool(c.commits), repr(c.commits))
    check("PRIVATE then Normal then Enter: learning.tsv unchanged", snapshot(LEARN_FILE) == before)
    c.press("Escape")
    c.commits.clear()

    # A second engine (daemon B, same XDG_DATA_HOME) runs without a store.
    env = dict(os.environ, IBUS_ADDRESS=os.environ["IBUS_ADDRESS2"])
    rc = subprocess.run([sys.executable, os.path.abspath(__file__), "--second"], env=env, timeout=180).returncode
    check("second engine without a store", rc == 0, f"rc={rc}")

    # Not dumpable: /proc/<pid> belongs to root.
    daemon = int(os.environ["DAEMON_PID"])
    sups = children(daemon)
    check("one supervisor under daemon A", len(sups) == 1, repr(sups))
    if len(sups) != 1:
        return 1
    sup = sups[0]
    workers = children(sup)
    check("one worker under the supervisor", len(workers) == 1, repr(workers))
    if len(workers) != 1:
        return 1
    worker = workers[0]
    def unreadable(pid):
        try:
            with open(f"/proc/{pid}/environ", "rb"):
                return False
        except PermissionError:
            return True
    owners = [os.stat(f"/proc/{n}").st_uid for n in (sup, worker)]
    check("supervisor and worker not dumpable (/proc/<pid>/environ unreadable by this account; readable for the daemon)",
          unreadable(sup) and unreadable(worker) and not unreadable(daemon),
          "owners %r, unreadable sup/worker/daemon %r" % (owners, [unreadable(sup), unreadable(worker), unreadable(daemon)]))

    # Hot reload of an in-place setting (CandidateVertical) within 4 s.
    c.type(HK4G4)
    c.press("Down")
    vertical_before = c.orientation
    c.press("Escape")
    c.press("Escape")
    comma_before = shift_comma(c)
    bracket_before = bracket_list(c)
    check("defaults: vertical candidates, Shift+, gives ，, [ then Down lists libchewing's row (【 fifth)",
          vertical_before == 1 and comma_before == "，" and bracket_before[4:5] == ["【"],
          repr((vertical_before, comma_before, bracket_before)))
    t0 = time.time()
    write_settings("CandidateVertical=0\n")
    took = None
    while time.time() - t0 < 6:
        probe = time.time()
        c.type(HK4G4)
        c.press("Down")
        horizontal = c.orientation
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        if horizontal == 0:
            took = probe - t0
            break
        pump(0.05)
    print("hot reload seen after %s s" % ("%.2f" % took if took is not None else "> 6"), flush=True)
    took = took if took is not None else 99
    check("hot reload within 4 s: candidates are horizontal (CandidateVertical=0)", took < 4, "took %.1f s" % took)
    # KeyScheme into or out of 2 rebuilds the engine (the Windows punctuation table goes in only when an engine is built), so it
    # gets the layout rebuild's 15 s below.
    def wait_register(n_reg, pred, limit=3):
        deadline = time.time() + limit
        while time.time() < deadline:
            if any(pred(r) for r in c.mode_registers[n_reg:]):
                return True
            c.press("Escape")
            pump(0.1)
        return any(pred(r) for r in c.mode_registers[n_reg:])

    n_reg = len(c.mode_registers)
    write_settings("KeyScheme=1\nCandidateVertical=0\n")
    t0 = time.time()
    while time.time() - t0 < 15 and shift_comma(c) != PASSED_THROUGH:
        pump(0.5)
    check("hot reload to KeyScheme=1 within 15 s: Shift+, passes through", time.time() - t0 < 15)
    check("KeyScheme=1 registers InputMode without FullWidth",
          wait_register(n_reg, lambda r: "'InputMode'" in r and "'FullWidth'" not in r),
          repr(c.mode_registers[n_reg:]))
    n_reg = len(c.mode_registers)
    write_settings("KeyScheme=2\n")  # back to the Linux default key scheme (LINUX-C8); an empty file would keep the current settings
    t0 = time.time()
    while time.time() - t0 < 15 and shift_comma(c) != "，":
        pump(0.5)
    check("hot reload back to the default key scheme within 15 s", time.time() - t0 < 15)
    check("KeyScheme=2 registers both InputMode and FullWidth",
          wait_register(n_reg, lambda r: "'InputMode'" in r and "'FullWidth'" in r),
          repr(c.mode_registers[n_reg:]))

    # A rebuild keeps writing the same learning.tsv. The layout is a rebuild-only setting (a failed rebuild keeps the old layout),
    # so switching to Eten (Layout=1) and back, each observed through what hk4g4 + Enter commits, proves two rebuilds finished.
    write_settings("KeyScheme=0\nLayout=1\n")
    t0 = time.time()
    eten = False
    while time.time() - t0 < 15:
        got = hk4g4_commit(c)
        if got not in ("", "測試"):
            eten = True
            break
        pump(0.5)
    write_settings("KeyScheme=0\nLayout=0\n")
    t0 = time.time()
    while time.time() - t0 < 15 and hk4g4_commit(c) != "測試":
        pump(0.5)
    standard = time.time() - t0 < 15
    check("rebuild to Eten and back to standard within 15 s each", eten and standard, repr((eten, standard)))
    before = snapshot(LEARN_FILE)
    shown, current, got, _picked = c.pick_other(NIHAO)
    after = snapshot(LEARN_FILE)
    stray = [os.path.join(r, f) for r, _, fs in os.walk(os.environ.get("T", "/nonexistent")) for f in fs if f == "learning.tsv"]
    check("after a rebuild learning still writes learning/learning.tsv",
          len(shown) >= 2 and got != current and after is not None and after != before and stray == [LEARN_FILE]
          and mode(LEARN_FILE) == 0o600,
          repr((shown[:3], current, got, after != before, stray)))
    # Started under KeyScheme=0 (the Windows table installed), a reload to 2 lists libchewing's row like a fresh start under 2.
    bracket0 = bracket_list(c)
    check("KeyScheme=0: [ then Down lists the Windows table's row (【 seventh)", bracket0[6:7] == ["【"], repr(bracket0))
    write_settings("KeyScheme=2\n")
    t0 = time.time()
    bracket2 = bracket_list(c)
    while time.time() - t0 < 15 and bracket2[4:5] != ["【"]:
        pump(0.5)
        bracket2 = bracket_list(c)
    check("hot reload from KeyScheme=0 to 2 within 15 s: [ then Down lists libchewing's row (【 fifth)", bracket2[4:5] == ["【"],
          repr(bracket2))
    # Key scheme 2 with punctuation layout 1: the Windows table again, so … has its way (Shift+. then Down).
    write_settings("PunctLayout=1\n")
    t0 = time.time()
    period = down_list(c, ".", shift=True)
    while time.time() - t0 < 15 and not (period[:3] == ["。", "．", "〉"] and "…" in period):
        pump(0.5)
        period = down_list(c, ".", shift=True)
    check("PunctLayout=1 under key scheme 2 within 15 s: Shift+. then Down lists the Windows table's 。 row with …",
          period[:3] == ["。", "．", "〉"] and "…" in period, repr(period))

    c2_steps(c, version)

    # Restart: kill -KILL the worker; a new one within 3 s; typing again within 15 s.
    killed_at = time.time()
    os.kill(worker, signal.SIGKILL)
    new = wait_for(lambda: [w for w in children(sup) if w != worker], 3)
    check("a new worker within 3 s", len(new) == 1, repr(new))
    if len(new) != 1:
        return 1
    worker = new[0]
    t0 = time.time()
    back = False
    while time.time() - t0 < 15:
        if c.press("h"):
            back = True
            break
        time.sleep(0.2)
    c.press("Escape")
    c.commits.clear()
    check("typing works again within 15 s", back, "%.1f s" % (time.time() - t0))
    c.type(HK4G4)
    c.press("Return")
    check("after the restart hk4g4 Enter commits 測試", c.commits == ["測試"], repr(c.commits))
    c.commits.clear()

    # The 5th kill within 60 s ends the supervisor.
    for n in range(2, 6):
        os.kill(worker, signal.SIGKILL)
        if n < 5:
            new = wait_for(lambda: [w for w in children(sup) if w != worker], 6)
            if len(new) != 1:
                check(f"worker {n} restarted", False, repr(new))
                return 1
            worker = new[0]
    gone = wait_for(lambda: ended(sup), 5)
    check("5 kills within 60 s: the supervisor ends and no worker is left",
          gone and time.time() - killed_at < 60 and not children(sup),
          "%.1f s since the first kill" % (time.time() - killed_at))

    print(f"RESULT {'PASS' if failures == 0 else 'FAIL'} failures={failures}")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
