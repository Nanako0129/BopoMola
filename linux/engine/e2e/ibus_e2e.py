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
  C2: the passive prediction row (first label the Tab glyph, other labels blank, cursor not visible) appears without a further key
  and is not hidden while it is pending; Tab enters it (labels 1-9, cursor visible) and a pick commits; a background rerank updates
  the preedit without Enter; InputMode (中) and FullWidth (半) are registered together in one PropList under KeyScheme=2 (and
  re-registered without FullWidth under KeyScheme=1) and follow PropertyActivate / Shift+Space; a lone right Shift (ShiftToggle=1,
  ShiftSide=1, written to the settings file and hot-reloaded) switches (empty composition: every key goes to the app;
  mid-composition: the composition stays and Shift+h, Shift+1 add `H!`); Shift+letter and the left Shift do not; a switch
  with a passive row showing hides it and later keys stay with the app; at PASSWORD neither a tap nor PropertyActivate switches;
  a daemon older than 1.5.33 gets underline attributes only.
  LINUX-WAKE-1: with the rerank off, the median time from a key to its prediction row is under 12 ms (without the wake-up most rows wait for the timer's 15).
With --installed (run by e2e-installed.sh on the installed packages, LINUX-C9a §2.4 item 4): one private daemon, a release
build, no second daemon and no DAEMON_PID; only hk4g4 + Enter commits 測試, then the learning base the engine opened at load sits in
this account's XDG_DATA_HOME (bopomola/ 0700 and engine.lock 0600, owned by this account). Nothing is picked, so nothing is learned.
Prints one PASS/FAIL/SKIP line per check, exits 1 on any failure. Typed text appears only in this test's own output (fixed public
strings), never from the engine. Signals go only to the worker PIDs this test read from the supervisor's children.
"""
import fcntl
import os
import pwd
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time

import gi

gi.require_version("IBus", "1.0")
from gi.repository import Gio, GLib, IBus  # noqa: E402

SHIFT = IBus.ModifierType.SHIFT_MASK
CTRL = IBus.ModifierType.CONTROL_MASK
ALT = IBus.ModifierType.MOD1_MASK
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
    "Return": (28, 0xFF0D), "KP_Enter": (96, 0xFF8D), "Down": (108, 0xFF54), "Escape": (1, 0xFF1B),
    "space": (57, 0x20), "Tab": (15, 0xFF09), "Page_Down": (109, 0xFF56), "Right": (106, 0xFF53),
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
FANFU = "z03zj4"  # 反覆 (TSPhrases.txt: 反覆 -> 反复; TSCharacters.txt alone maps 覆 -> 覆)


def pump(seconds=0.05):
    end = time.time() + seconds
    ctx = GLib.MainContext.default()
    while time.time() < end:
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.005)


class Client:
    def __init__(self, name, settle_s=0.5):
        self.commits = []
        self.table = []
        self.orientation = None
        self.cursor = None
        self.preedit = ""
        # LINUX-C2: every lookup-table signal in arrival order, ("table", visible, candidates, labels, cursor_visible) or ("hide",);
        # the preedit texts; the InputMode signals seen on the bus; the attribute types seen on a visible preedit (1 underline, 4 hint).
        self.events = []
        self.preedits = []
        self.mode_updates = []
        self.mode_registers = []
        self.attr_types = set()
        # The attributes of the last visible preedit, (type, value, start, end), and every change of the auxiliary text ("": hidden).
        self.attrs = []
        self.aux = []
        self.bus = IBus.Bus()
        if not self.bus.is_connected():
            raise SystemExit("FAIL no IBus bus")
        self.ic = self.bus.create_input_context(name)
        caps = IBus.Capabilite.PREEDIT_TEXT | IBus.Capabilite.FOCUS | IBus.Capabilite.LOOKUP_TABLE | IBus.Capabilite.AUXILIARY_TEXT
        self.ic.set_capabilities(caps)
        self.ic.connect("commit-text", lambda _ic, t: self.commits.append(t.get_text()))
        self.ic.connect("update-lookup-table", self._on_table)
        self.ic.connect("hide-lookup-table", self._on_hide)
        self.ic.connect("update-preedit-text", self._on_preedit)
        self.ic.connect("hide-preedit-text", lambda _ic: self._set_preedit(""))
        self.ic.connect("update-auxiliary-text", lambda _ic, t, visible: self.aux.append(t.get_text() if visible else ""))
        self.ic.connect("hide-auxiliary-text", lambda _ic: self.aux.append(""))
        # ibus-daemon does not hand an engine's property signals to the input context (only to a panel, and there is none here), so
        # listen on the bus itself, before the engine is selected: the daemon routes a signal to the match rules clients added.
        conn = self.bus.get_connection()
        for member in ("RegisterProperties", "UpdateProperty"):
            conn.signal_subscribe(None, "org.freedesktop.IBus.Engine", member, None, None, Gio.DBusSignalFlags.NONE, self._on_prop)
        self.ic.focus_in()
        self.ic.set_engine("bopomola")
        pump(settle_s)
        # IBus >= 1.5.31 enables use-global-engine by default even under --config=disable, so set_engine on the input context alone
        # leaves GlobalEngine unset and does not spawn the engine until the global engine is set.
        if self.bus.get_global_engine() is None:
            self.bus.set_global_engine("bopomola")
            pump(settle_s)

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
        self.cursor = t.get_cursor_pos()

    def _set_preedit(self, s):
        self.preedit = s

    def _on_preedit(self, _ic, t, _cursor, visible):
        self.preedit = t.get_text() if visible else ""
        self.preedits.append(self.preedit)
        attrs = t.get_attributes()
        i = 0
        self.attrs = []
        while visible and attrs is not None and attrs.get(i) is not None:
            a = attrs.get(i)
            self.attr_types.add(int(a.get_attr_type()))
            self.attrs.append((int(a.get_attr_type()), a.get_value(), a.get_start_index(), a.get_end_index()))
            i += 1

    def press(self, key, shift=False, ctrl=False, alt=False):
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, plain, shifted = KEYS[key]
            sym = shifted if shift else plain
        state = (SHIFT if shift else 0) | (CTRL if ctrl else 0) | (ALT if alt else 0)
        handled = self.ic.process_key_event(sym, code, state)
        self.ic.process_key_event(sym, code, state | RELEASE)
        pump()
        return handled

    def raw_key(self, sym, code, state):
        handled = self.ic.process_key_event(sym, code, state)
        pump()
        return handled

    def up_and_down(self, sym, code):
        """X11: a held key repeats as going up and down. One right behind the other, as they come from there; whether the second one was eaten."""
        handled = []
        for state in (RELEASE, 0):
            self.ic.process_key_event_async(sym, code, state, -1, None, lambda ic, res: handled.append(ic.process_key_event_async_finish(res)))
        wait_for(lambda: len(handled) == 2, 5)
        pump()
        return handled[1]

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
        """Wait until models finish loading (probe key produces non-empty preedit, not just NotReady buffering)."""
        deadline = time.time() + limit
        while True:
            self.preedit = ""
            handled = self.press("h")
            if handled and self.preedit != "":
                self.press("Escape")
                self.commits.clear()
                return True
            self.press("Escape")
            self.commits.clear()
            if time.time() > deadline:
                return False
            time.sleep(0.2)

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
    """A lookup-table event that is the passive prediction row: the Tab glyph first, blank labels after, no visible cursor. Blank is one
    space: GNOME Shell draws a label of its own for an empty one."""
    return ev is not None and ev[3][:1] == [TAB_GLYPH] and all(l == " " for l in ev[3][1:]) and not ev[4]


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
        check("passive row: first label is the Tab glyph, the others blank, cursor not visible", is_passive(row), repr(row[3:]))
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
    # The first answer to a key may show another character until the rerank of it is in.
    ok = wait_for(lambda: c.preedit.startswith(before[:1]) and c.preedit.endswith("H!"), 3)
    check("the preedit ends with H!", ok, repr((before, c.preedit)))
    c.commits.clear()
    c.press("Return")
    check("Enter commits it as one composition", c.commits == [before[:1] + "H!"], repr((before, c.commits)))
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


def stale_click_steps(address):
    """A click on a passive prediction row that is only kept until its replacement comes picks nothing (docs/spec/prediction.md §12.6).
    On an engine object of its own, called directly: a click has no path through IBus.InputContext. The click is sent right behind the key, without
    waiting for the key's answer, so it is there before the new row however fast that comes. A key counts when a passive row was on screen
    before it and nothing was shown or hidden from then until the click was answered."""
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    conn = Gio.DBusConnection.new_for_address_sync(address, flags, None, None)
    name, iface = "org.freedesktop.IBus.Bopomola", "org.freedesktop.IBus.Engine"
    log = []

    def call(path, i, method, args=None, reply=None):
        return conn.call_sync(name, path, i, method, args, reply, Gio.DBusCallFlags.NONE, 2000, None)

    path = call("/org/freedesktop/IBus/Factory", "org.freedesktop.IBus.Factory", "CreateEngine",
                GLib.Variant("(s)", ("bopomola",)), GLib.VariantType("(o)")).unpack()[0]
    conn.signal_subscribe(None, iface, None, path, None, Gio.DBusSignalFlags.NONE,
                          lambda _c, _s, _p, _i, member, params, *_: log.append((member, params)))
    call(path, iface, "FocusIn")
    call(path, iface, "Enable")

    def passive_on_screen():
        last = next(((m, p) for m, p in reversed(log) if m in ("UpdateLookupTable", "HideLookupTable")), None)
        return last is not None and last[0] == "UpdateLookupTable" and TAB_GLYPH in str(last[1])

    def press(key):
        code, sym = SPECIAL[key] if key in SPECIAL else KEYS[key][:2]
        for state in (0, RELEASE):
            call(path, iface, "ProcessKeyEvent", GLib.Variant("(uuu)", (sym, code, state)), GLib.VariantType("(b)"))

    def click():
        call(path, iface, "CandidateClicked", GLib.Variant("(uuu)", (0, 1, 0)))

    def press_and_click(key):
        """What came until the key was answered, and from then until the click was; None when the click was answered first (the engine need not
        take two calls in turn). The answers go into the log like the signals, in the order the engine sent them."""
        code, sym = KEYS[key][:2]
        n0 = len(log)

        def send(mark, method, args, reply):
            def answered(c, res):
                c.call_finish(res)
                log.append((mark, None))
            conn.call(name, path, iface, method, GLib.Variant("(uuu)", args), reply, Gio.DBusCallFlags.NONE, 2000, None, answered)

        send("key answered", "ProcessKeyEvent", (sym, code, 0), GLib.VariantType("(b)"))
        send("click answered", "CandidateClicked", (0, 1, 0), None)
        deadline = time.time() + 2
        marks = ("key answered", "click answered")
        while len([m for m, _p in log[n0:] if m in marks]) < 2 and time.time() < deadline:
            pump(0.001)
        seen = [m for m, _p in log[n0:]]
        missing = [m for m in marks if m not in seen]
        if missing:
            raise RuntimeError("no answer within 2 s: not " + " and not ".join(missing))
        k, c = (seen.index(m) for m in marks)
        call(path, iface, "ProcessKeyEvent", GLib.Variant("(uuu)", (sym, code, RELEASE)), GLib.VariantType("(b)"))
        return (seen[:k], seen[k + 1:c]) if k < c else None

    held, wrong, fresh = 0, [], False
    for _ in range(4):
        for key in list(HK4G4) * 2:
            before = passive_on_screen()
            answers = press_and_click(key)
            if before and answers and not any("LookupTable" in m for m in answers[0] + answers[1]):
                held += 1
                if any(m in ("CommitText", "UpdatePreeditText") for m in answers[1]):
                    wrong.append((key, *answers))
            pump(0.3)
        # A row that is not being replaced still takes the click.
        if passive_on_screen():
            n0 = len(log)
            click()
            pump(0.1)
            fresh = fresh or any(m == "UpdatePreeditText" for m, _p in log[n0:])
        press("Escape")
        press("Escape")
        pump(0.1)
    check("a click on a row being replaced picks nothing", held > 0 and not wrong, repr((held, wrong)))
    check("a click on a row that stays is taken", fresh)
    call(path, "org.freedesktop.IBus.Service", "Destroy")
    conn.close_sync(None)


def row_wake_steps(c):
    """LINUX-WAKE-1: the prediction row comes when its job is done, not at the timer's next 15 ms (docs/spec/linux.md §2.2). The rerank is
    off, so nothing but the finished prediction can wake the timer. Without the wake-up a prediction that is not done when the timer
    first asks, right after the key, waits for the next ask 15 ms later; with it the median is a few ms. Times are taken in the signal's callback while the main loop sleeps in poll(2)."""
    # Off once the sentence the rerank changes keeps the n-gram's text (the settings file is hot-reloaded).
    write_settings("KeyScheme=2\nRerank=0\n")
    deadline, off = time.time() + 15, False
    while time.time() < deadline and not off:
        c.type(RERANK_KEYS)
        pump(0.6)
        off = c.preedit == RERANK_NGRAM
        c.press("Escape")
        c.press("Escape")
        pump(0.2)
    check("Rerank=0 from the hot-reloaded settings file", off, repr(c.preedit))

    shown = []
    handler = c.ic.connect("update-lookup-table", lambda _ic, _t, visible: shown.append(time.perf_counter()) if visible else None)
    ctx = GLib.MainContext.default()
    took = []
    for k in "r u p space w u 0 space w u 0 space f u 4 c p 3 c l".split():
        code, sym = SPECIAL[k] if k in SPECIAL else KEYS[k][:2]
        shown.clear()
        t0 = time.perf_counter()
        c.ic.process_key_event(sym, code, 0)
        c.ic.process_key_event(sym, code, RELEASE)
        late = []
        timer = GLib.timeout_add(1000, lambda: (late.append(1), GLib.SOURCE_CONTINUE)[1])
        while not shown and not late:
            ctx.iteration(True)
        GLib.source_remove(timer)
        took.append((shown[0] - t0) * 1000 if shown else 1000.0)
        pump(0.08)
    c.ic.disconnect(handler)
    median = sorted(took)[len(took) // 2]
    print(f"key to prediction row: median {median:.1f} ms of {len(took)} keys, slowest {max(took):.1f} ms", flush=True)
    check("the prediction row comes when its job is done, not at the next 15 ms", median < 12, repr([round(t, 1) for t in took]))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    write_settings("KeyScheme=2\nRerank=1\n")
    pump(0.3)


def cjk_spacing_steps(c):
    """LINUX-PARITY-2: verify CjkSpacing=1 hot-reload, mixed-English & English-mode spacing,
    SEC-3 (Return release, >20 ms tick wait, ShiftToggle=0 bare Shift_L+'A'), Space no double-space,
    PURPOSE_TERMINAL and HINT_PRIVATE suppression, PrivateOnly -> Normal no-leak, rule 21 in one CommitText, and CjkSpacing=0 restore."""

    def mixed_commit():
        c.commits.clear()
        c.type(HK4G4)
        c.press("g", shift=True)
        c.press("p", shift=True)
        c.press("t", shift=True)
        c.press("Return")
        got = "".join(c.commits)
        c.press("Escape")
        c.commits.clear()
        return got

    def toggle_mode_prop(want_symbol):
        n_upd = len(c.mode_updates)
        c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
        return wait_for(lambda: len(c.mode_updates) > n_upd and f"'{want_symbol}'" in c.last_mode(), 3)

    check("IBus InputPurpose.TERMINAL matches cjk_spacing.rs", int(IBus.InputPurpose.TERMINAL) == 10,
          repr(int(IBus.InputPurpose.TERMINAL)))

    # Hot-reload CjkSpacing=1 (in-place, <= 4 s; allow 6 s slack).
    write_settings("CjkSpacing=1\nShiftToggle=1\nShiftSide=1\n")
    t0 = time.time()
    got_mixed = mixed_commit()
    while time.time() - t0 < 6 and got_mixed != "測試 GPT":
        pump(0.25)
        got_mixed = mixed_commit()
    check("CjkSpacing=1 hot-reload spaces mixed-English commit (測試 GPT)", got_mixed == "測試 GPT", repr(got_mixed))

    # SEC-3: Return press+release + >20 ms tick wait + right-Shift tap + 'a' -> " a", 'b' passes, right-Shift + 測試 -> " 測試".
    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")  # sends Return press AND Return release
    first_commit = list(c.commits)
    pump(0.05)  # > 20 ms tick wait (15 ms timer snapshots must preserve Han)
    c.shift_tap("R")
    wait_for(lambda: "'英'" in c.last_mode(), 3)
    c.commits.clear()
    handled_a = c.press("a")
    commit_a = list(c.commits)
    c.commits.clear()
    handled_b = c.press("b")
    commit_b = list(c.commits)
    c.shift_tap("R")
    wait_for(lambda: "'中'" in c.last_mode(), 3)
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    commit_zh = list(c.commits)
    check("CjkSpacing: Return release + >20 ms tick + Shift-tap + a commits ' a', b passes, next Chinese commits ' 測試'",
          first_commit == ["測試"] and handled_a is True and commit_a == [" a"]
          and handled_b is False and commit_b == [] and commit_zh == [" 測試"],
          repr((first_commit, handled_a, commit_a, handled_b, commit_b, commit_zh)))

    # Space in English mode sets Other -> next Chinese commit has NO double space.
    c.shift_tap("R")
    wait_for(lambda: "'英'" in c.last_mode(), 3)
    c.commits.clear()
    c.press("a")
    c.commits.clear()
    handled_sp = c.press("space")
    c.shift_tap("R")
    wait_for(lambda: "'中'" in c.last_mode(), 3)
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    check("CjkSpacing: Space in English mode prevents double space before Chinese",
          handled_sp is False and c.commits == ["測試"], repr((handled_sp, c.commits)))

    # SEC-3: ShiftToggle=0 -> bare Shift_L press before 'A' must NOT wipe Han.
    write_settings("CjkSpacing=1\nShiftToggle=0\n")
    t0 = time.time()
    shift_off = False
    while time.time() - t0 < 6:
        n_upd = len(c.mode_updates)
        c.shift_tap("R")
        if not wait_for(lambda: any("'InputMode'" in u for u in c.mode_updates[n_upd:]), 0.3):
            shift_off = True
            break
        if "'英'" in c.last_mode():
            toggle_mode_prop("中")
    check("CjkSpacing: ShiftToggle=0 hot-reloaded", shift_off)
    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    pump(0.05)
    ok_en = toggle_mode_prop("英")
    c.commits.clear()
    c.shift_event("L", False)
    handled_cap_a = c.press("a", shift=True)
    commit_cap_a = list(c.commits)
    c.shift_event("L", True)
    ok_zh = toggle_mode_prop("中")
    check("CjkSpacing (ShiftToggle=0): bare Shift_L + 'A' after Chinese commits ' A'",
          ok_en and ok_zh and handled_cap_a is True and commit_cap_a == [" A"],
          repr((ok_en, ok_zh, handled_cap_a, commit_cap_a)))

    # PURPOSE_TERMINAL (10) suppresses both commit spacing and English-mode spacing.
    c.content(int(IBus.InputPurpose.TERMINAL), 0)
    term_mixed = mixed_commit()
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    toggle_mode_prop("英")
    c.commits.clear()
    handled_term_a = c.press("a")
    commit_term_a = list(c.commits)
    toggle_mode_prop("中")
    c.content(0, 0)
    check("CjkSpacing: PURPOSE_TERMINAL suppresses commit and English spacing",
          term_mixed == "測試GPT" and handled_term_a is False and commit_term_a == [],
          repr((term_mixed, handled_term_a, commit_term_a)))

    # HINT_PRIVATE suppresses spacing AND PrivateOnly -> Normal leaks nothing (SEC-2).
    c.content(0, int(IBus.InputHints.PRIVATE))
    priv_mixed = mixed_commit()
    toggle_mode_prop("英")
    c.commits.clear()
    handled_priv_a = c.press("a")
    commit_priv_a = list(c.commits)
    c.content(0, 0)
    toggle_mode_prop("中")
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    after_priv = list(c.commits)
    check("CjkSpacing: HINT_PRIVATE suppresses spacing and PrivateOnly -> Normal has no leak",
          priv_mixed == "測試GPT" and handled_priv_a is False and commit_priv_a == [] and after_priv == ["測試"],
          repr((priv_mixed, handled_priv_a, commit_priv_a, after_priv)))

    # Rule 21 (docs/spec/linux.md §4): with English=0, Shift+A sends the composition and is not the core's, so the entry puts " A" behind it.
    # One key, one CommitText: under text-input-v3 a second one may replace the first.
    def rule_21():
        for _ in range(3):
            c.press("Escape")
        c.commits.clear()
        c.type(HK4G4)
        handled = c.press("a", shift=True)
        got = list(c.commits)
        c.commits.clear()
        return handled, got

    write_settings("CjkSpacing=1\nEnglish=0\n")
    t0 = time.time()
    res_21 = rule_21()
    while time.time() - t0 < 6 and res_21 != (True, ["測試 A"]):
        pump(0.25)
        res_21 = rule_21()
    check("CjkSpacing: rule 21 sends the composition and ' A' in exactly one CommitText", res_21 == (True, ["測試 A"]), repr(res_21))

    # Restore CjkSpacing=0.
    write_settings("CjkSpacing=0\n")
    t0 = time.time()
    restored = mixed_commit()
    while time.time() - t0 < 6 and restored != "測試GPT":
        pump(0.25)
        restored = mixed_commit()
    check("CjkSpacing=0 restored via hot-reload (no space)", restored == "測試GPT", repr(restored))
    c.press("Escape")
    c.commits.clear()


def space_and_ctrl_punct_steps(c):
    """LINUX-PARITY-3: verify CtrlPunct=1/0 (rule-1m inserts into preedit under Zhuyin Layout=0 and commits on Return)
    and SpaceBehavior=1/2/0 hot-reload under Linux default KeyScheme=2 + Layout=0."""

    def ctrl_punct_probe(key, shift=False):
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        handled = c.press(key, shift=shift, ctrl=True)
        if not handled:
            c.commits.clear()
            return False, "", ""
        pre_before = c.preedit
        c.press("Return")
        got = "".join(c.commits)
        c.press("Escape")
        c.commits.clear()
        return True, pre_before, got

    def hk4g4_space_probe(with_return=False):
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        n_ev = len(c.events)
        c.type(HK4G4)
        c.press("space")
        committed_sp = "".join(c.commits)
        pre_sp = c.preedit
        cand_open = any(e[0] == "table" and e[1] and e[4] for e in c.events[n_ev:])
        committed_ret = ""
        if with_return:
            c.press("Return")
            committed_ret = "".join(c.commits)
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return committed_sp, pre_sp, cand_open, committed_ret

    # CtrlPunct=1 hot-reload (in-place, <= 4 s; allow 6 s slack).
    write_settings("CtrlPunct=1\nSpaceBehavior=0\n")
    t0 = time.time()
    res_comma = ctrl_punct_probe(",")
    while time.time() - t0 < 6 and res_comma != (True, "，", "，"):
        pump(0.25)
        res_comma = ctrl_punct_probe(",")
    check("CtrlPunct=1 hot-reload: Ctrl+, inserts ， into preedit and Return commits ，",
          res_comma == (True, "，", "，"), repr(res_comma))
    res_semi = ctrl_punct_probe(";")
    check("CtrlPunct=1: Ctrl+; + Return commits ；", res_semi == (True, "；", "；"), repr(res_semi))
    res_colon = ctrl_punct_probe(";", shift=True)
    check("CtrlPunct=1: Ctrl+Shift+; + Return commits ：", res_colon == (True, "：", "："), repr(res_colon))
    res_excl = ctrl_punct_probe("1", shift=True)
    check("CtrlPunct=1: Ctrl+Shift+1 + Return commits ！", res_excl == (True, "！", "！"), repr(res_excl))
    # An open English run ends and the mark goes in behind it (docs/spec/keys-and-composition.md §4.1.1, rule 1m).
    c.press("h", shift=True)
    c.type("ello")
    pre_run = c.preedit
    handled_run = c.press(",", ctrl=True)
    pre_mark = c.preedit
    c.press("Return")
    res_run = (pre_run, handled_run, pre_mark, "".join(c.commits))
    c.commits.clear()
    check("CtrlPunct=1: Ctrl+, behind the open English run Hello + Return commits Hello，",
          res_run == ("Hello", True, "Hello，", "Hello，"), repr(res_run))

    # CtrlPunct=0 + SpaceBehavior=1 hot-reload: Ctrl+, passes through; hk4g4 + Space commits "測試 " with no candidate window.
    write_settings("CtrlPunct=0\nSpaceBehavior=1\n")
    t0 = time.time()
    sb1 = hk4g4_space_probe()
    while time.time() - t0 < 6 and not (sb1[0] == "測試 " and sb1[1] == "" and not sb1[2]):
        pump(0.25)
        sb1 = hk4g4_space_probe()
    check("SpaceBehavior=1 hot-reload: hk4g4 + Space commits '測試 ' with no candidate window",
          sb1[0] == "測試 " and sb1[1] == "" and not sb1[2], repr(sb1))
    res_off = ctrl_punct_probe(",")
    check("CtrlPunct=0 restored via hot-reload: Ctrl+, passes through",
          res_off == (False, "", ""), repr(res_off))

    # SpaceBehavior=2 hot-reload: hk4g4 + Space keeps preedit "測試 " (no candidate window), Return commits "測試 ".
    write_settings("CtrlPunct=0\nSpaceBehavior=2\n")
    t0 = time.time()
    sb2 = hk4g4_space_probe(with_return=True)
    while time.time() - t0 < 6 and not (sb2[0] == "" and sb2[1] == "測試 " and not sb2[2] and sb2[3] == "測試 "):
        pump(0.25)
        sb2 = hk4g4_space_probe(with_return=True)
    check("SpaceBehavior=2 hot-reload: hk4g4 + Space keeps preedit '測試 ' then Return commits '測試 '",
          sb2[0] == "" and sb2[1] == "測試 " and not sb2[2] and sb2[3] == "測試 ", repr(sb2))

    # Restore SpaceBehavior=0 (clean Linux defaults): hk4g4 + Space opens candidate window.
    write_settings("CtrlPunct=0\nSpaceBehavior=0\n")
    t0 = time.time()
    sb0 = hk4g4_space_probe()
    while time.time() - t0 < 6 and not (sb0[0] == "" and sb0[2]):
        pump(0.25)
        sb0 = hk4g4_space_probe()
    check("SpaceBehavior=0 restored via hot-reload: hk4g4 + Space opens candidate window",
          sb0[0] == "" and sb0[2], repr(sb0))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def expanded_labels_steps(c, digits="123456789", key="2", settings="", vertical=False):
    """An expanded window (docs/spec/linux.md §4) with the selection on its second row, or in the second of the three columns of a vertical one: the table is
    that row alone, all of it labelled, the auxiliary text says which row it is, `key` sends the candidate its label stands on, and a click picks the
    cell that is clicked in the whole window, or nothing past the row."""
    name, unit = ("expanded columns", "欄") if vertical else ("expanded grid", "排")
    # Only the key habit 1 opens three columns.
    conf = ("KeyScheme=1\nCandidateVertical=1\n" if vertical else "CandidateVertical=0\n") + settings
    iface = "org.freedesktop.IBus.Engine"
    conn = c.bus.get_connection()
    # The engine object that sent the last table: a click has no path through IBus.InputContext, so it is sent to the object itself.
    sender = []
    sub = conn.signal_subscribe(None, iface, "UpdateLookupTable", None, None, Gio.DBusSignalFlags.NONE,
                                lambda _c, _s, path, *_: sender.append(path))

    def click(index):
        conn.call_sync("org.freedesktop.IBus.Bopomola", sender[-1], iface, "CandidateClicked", GLib.Variant("(uuu)", (index, 1, 0)),
                       None, Gio.DBusCallFlags.NONE, 2000, None)
        pump(0.3)

    def note(row):
        """The number of rows that the auxiliary text gives with `row`; 0 when it says something else."""
        m = re.fullmatch(rf"第 {row}／(\d+) {unit}", c.aux[-1]) if c.aux else None
        return int(m[1]) if m else 0

    def expand():
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        c.aux.clear()
        c.type("u4")
        c.press("Down")
        c.press("Tab" if vertical else "Down")
        return c.visible_row()

    def second_row():
        """The first row and the second one, each as it was on screen alone."""
        one = expand()
        c.press("Right" if vertical else "Down")
        two = c.visible_row()
        return (one[2] if one else []), (two[2] if two else []), (two[3] if two else [])

    write_settings(conf)
    t0 = time.time()
    row = expand()
    # A changed key habit rebuilds the engine.
    while time.time() - t0 < (15 if vertical else 6) and not (row and note(1) and row[3][0] == digits[0]):
        pump(0.25)
        row = expand()
    first, cands, labels = second_row()
    check(f"{name}: the table is the second row alone, labelled {digits}",
          len(first) == len(cands) == 9 and first != cands and labels == list(digits) and c.cursor < 9 and c.orientation == int(vertical),
          repr((first, cands, labels, c.cursor, c.orientation)))
    rows = note(2)
    check(f"{name}: the auxiliary text counts the rows of the whole list, once for each row",
          rows >= 2 and c.aux == [f"第 1／{rows} {unit}", f"第 2／{rows} {unit}"], repr(c.aux))
    c.press(key)
    check(f"{name}: the auxiliary text goes with the window", c.aux[-1:] == [""], repr(c.aux))
    c.press("Return")
    check(f"{name}: {key} sends the candidate it labels", len(cands) == 9 and c.commits == [cands[1]], repr((c.commits, cands)))

    first, cands, _ = second_row()
    n_ev, n_aux, before = len(c.events), len(c.aux), c.preedit
    full = len(first) == len(cands) == 9 and bool(sender)
    if full:
        click(9)
    row = c.visible_row()
    check(f"{name}: a click past the row picks nothing",
          full and row is not None and row[2] == cands and (len(c.events), len(c.aux), c.preedit, c.commits) == (n_ev, n_aux, before, []),
          repr((c.events[n_ev:], c.aux[n_aux:], before, c.preedit, c.commits)))
    if full:
        click(2)
    c.press("Return")
    check(f"{name}: a click on the third cell picks the third of the second row",
          full and first[2] != cands[2] and c.commits == [cands[2]], repr((c.commits, first, cands)))
    conn.signal_unsubscribe(sub)

    write_settings(settings)
    t0 = time.time()
    if vertical:
        # Back to key habit 2, which is a rebuild too: [ then Down lists libchewing's row again.
        while time.time() - t0 < 15 and bracket_list(c)[4:5] != ["【"]:
            pump(0.5)
    else:
        while time.time() - t0 < 6 and c.orientation != 1:
            pump(0.25)
            expand()
    for _ in range(4):
        c.press("Escape")
    c.commits.clear()


def selection_keys_steps(c):
    """SelectionKeys hot-reload (docs/spec/keys-and-composition.md §4.1.6) under the Linux defaults: with 1 an open window is labelled
    A S D F G H J K L and `s` picks its second candidate, as `2` does; with 0 the labels are digits and `s` types ㄋ."""

    def probe(key):
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        c.type("su3")
        c.press("Down")
        row = c.visible_row()
        before = c.preedit
        c.press(key)
        got = c.preedit
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        return (row[3] if row else None), before, got

    def reload_until(value, first):
        write_settings(f"SelectionKeys={value}\n")
        t0 = time.time()
        seen = probe("s")
        while time.time() - t0 < 6 and not (seen[0] and seen[0][0] == first):
            pump(0.25)
            seen = probe("s")
        return seen

    labels, before, got = reload_until(1, "A")
    _, _, by_digit = probe("2")
    check("SelectionKeys=1 hot-reload: the window is labelled A S D F G H J K L",
          labels == list("ASDFGHJKL")[:len(labels or [])] + [" "] * (len(labels or []) - 9), repr(labels))
    check("SelectionKeys=1: s picks the second candidate, as 2 does", got not in ("", before) and got == by_digit, repr((before, got, by_digit)))
    expanded_labels_steps(c, "ASDFGHJKL", "s", "SelectionKeys=1\n")
    labels, before, got = reload_until(0, "1")
    check("SelectionKeys=0 restored via hot-reload: labels 1-9 and s types ㄋ",
          labels is not None and labels[:9] == list("123456789")[:len(labels)] and got == before + "ㄋ", repr((labels, before, got)))


def simplified_output_steps(c):
    """LINUX-PARITY-4: verify SimplifiedOutput property registration, hot-reload commit-only OpenCC conversion
    (character + TSPhrases phrase + Traditional preedit/candidates/learning), CjkSpacing + SimplifiedOutput,
    non-blocking PropertyActivate persistence, PASSWORD rejection, and restore."""

    def mixed_commit():
        c.commits.clear()
        c.type(HK4G4)
        c.press("g", shift=True)
        c.press("p", shift=True)
        c.press("t", shift=True)
        c.press("Return")
        got = "".join(c.commits)
        c.press("Escape")
        c.commits.clear()
        return got

    def read_settings_text():
        try:
            with open(SETTINGS, encoding="utf-8") as f:
                return f.read()
        except FileNotFoundError:
            return ""

    # 1. SimplifiedOutput property registered in RegisterProperties (default 繁).
    check("SimplifiedOutput (繁) registered in RegisterProperties",
          any("'SimplifiedOutput'" in r and "'繁'" in r for r in c.mode_registers),
          repr(c.mode_registers[-2:]))

    # 2. SimplifiedOutput=1 hot-reload converts hk4g4 + Return commit to 测试 while preedit & candidates stay Traditional.
    write_settings("SimplifiedOutput=1\n")
    t0 = time.time()
    got_hk = hk4g4_commit(c)
    while time.time() - t0 < 6 and got_hk != "测试":
        pump(0.25)
        got_hk = hk4g4_commit(c)
    check("SimplifiedOutput=1 hot-reload converts hk4g4 + Return commit to 测试", got_hk == "测试", repr(got_hk))

    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    pre_hk = c.preedit
    c.press("Down")
    cands_hk = list(c.table)
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    check("SimplifiedOutput=1 keeps hk4g4 preedit and candidates Traditional",
          pre_hk == "測試" and bool(cands_hk)
          and any("測" in w or "試" in w for w in cands_hk)
          and all("测" not in w and "试" not in w for w in cands_hk),
          repr((pre_hk, cands_hk[:5])))

    # 3. OpenCC TSPhrases phrase conversion: 反覆 (z03zj4) -> 反复 while preedit & candidates stay Traditional.
    c.press("Escape")
    c.commits.clear()
    c.type(FANFU)
    pre_ff = c.preedit
    c.press("Down")
    cands_ff = list(c.table)
    c.press("Escape")
    c.press("Return")
    commit_ff = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    check("SimplifiedOutput=1 OpenCC TSPhrases converts 反覆 -> 反复 while preedit/candidates stay Traditional",
          pre_ff == "反覆" and bool(cands_ff)
          and any("覆" in w or "復" in w for w in cands_ff)
          and all("复" not in w for w in cands_ff)
          and commit_ff == "反复",
          repr((pre_ff, cands_ff[:5], commit_ff)))

    # 4. Learning memory stays Traditional when picking 反復 under SimplifiedOutput=1 (commits 反复, learns 反復).
    # Under Prediction=1, Page 1 may hold prediction items before lexicon candidates, so page forward if needed.
    c.commits.clear()
    c.type(FANFU)
    c.press("Down")
    shown_ff = list(c.table)
    for _ in range(4):
        if "反復" in shown_ff[:9]:
            break
        c.press("Page_Down")
        shown_ff = list(c.table)
    idx_ff = shown_ff[:9].index("反復") if "反復" in shown_ff[:9] else None
    if idx_ff is not None:
        c.press(str(idx_ff + 1))
    c.press("Return")
    got_pick_ff = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    learn_bytes = open(LEARN_FILE, "rb").read() if os.path.exists(LEARN_FILE) else b""
    check("SimplifiedOutput=1 keeps learning.tsv Traditional on candidate pick",
          idx_ff is not None and got_pick_ff == "反复"
          and "反復".encode("utf-8") in learn_bytes
          and "反复".encode("utf-8") not in learn_bytes,
          repr((shown_ff[:5], idx_ff, got_pick_ff)))

    # 5. CjkSpacing=1 + SimplifiedOutput=1 commits spaced simplified text (测试 GPT).
    write_settings("CjkSpacing=1\nSimplifiedOutput=1\n")
    t0 = time.time()
    got_mixed = mixed_commit()
    while time.time() - t0 < 6 and got_mixed != "测试 GPT":
        pump(0.25)
        got_mixed = mixed_commit()
    check("CjkSpacing=1 + SimplifiedOutput=1 commits spaced simplified text (测试 GPT)",
          got_mixed == "测试 GPT", repr(got_mixed))

    # 6. PropertyActivate("SimplifiedOutput", UNCHECKED) toggles off asynchronously, emits UpdateProperty (繁), persists, takes effect.
    n_upd = len(c.mode_updates)
    t_act = time.time()
    c.ic.property_activate("SimplifiedOutput", int(IBus.PropState.UNCHECKED))
    act_off_took = time.time() - t_act
    upd_off = wait_for(lambda: any("'SimplifiedOutput'" in u and "'繁'" in u for u in c.mode_updates[n_upd:]), 3)
    conf_off = read_settings_text()
    hk_off = hk4g4_commit(c)
    check("PropertyActivate(SimplifiedOutput, 0) non-blocking, updates to 繁, persists SimplifiedOutput=0, commits 測試",
          act_off_took < 0.5 and upd_off and "SimplifiedOutput=0" in conf_off and hk_off == "測試",
          repr((round(act_off_took, 3), upd_off, conf_off, hk_off)))

    # 7. PropertyActivate("SimplifiedOutput", CHECKED) toggles on asynchronously, emits UpdateProperty (簡), persists, takes effect.
    n_upd = len(c.mode_updates)
    t_act = time.time()
    c.ic.property_activate("SimplifiedOutput", int(IBus.PropState.CHECKED))
    act_on_took = time.time() - t_act
    upd_on = wait_for(lambda: any("'SimplifiedOutput'" in u and "'簡'" in u for u in c.mode_updates[n_upd:]), 3)
    conf_on = read_settings_text()
    hk_on = hk4g4_commit(c)
    check("PropertyActivate(SimplifiedOutput, 1) non-blocking, updates to 簡, persists SimplifiedOutput=1, commits 测试",
          act_on_took < 0.5 and upd_on and "SimplifiedOutput=1" in conf_on and hk_on == "测试",
          repr((round(act_on_took, 3), upd_on, conf_on, hk_on)))

    # 7b. The content of settings.conf is broken (a NUL): the toggle keeps every other setting in use, twice in a row.
    kept = []
    for state, label, value in ((IBus.PropState.UNCHECKED, "繁", 0), (IBus.PropState.CHECKED, "簡", 1)):
        write_settings("KeyScheme=0\n\0")
        n_upd = len(c.mode_updates)
        c.ic.property_activate("SimplifiedOutput", int(state))
        updated = wait_for(lambda: any("'SimplifiedOutput'" in u and f"'{label}'" in u for u in c.mode_updates[n_upd:]), 3)
        kept.append((bool(updated), read_settings_text() == f"CjkSpacing=1\nSimplifiedOutput={value}\n"))
    check("PropertyActivate(SimplifiedOutput) over a settings.conf with broken content keeps the settings in use",
          kept == [(True, True)] * 2, repr((kept, read_settings_text())))

    # 8. PASSWORD rejects PropertyActivate("SimplifiedOutput") without mutating settings.conf or emitting UpdateProperty.
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    before_conf = snapshot(SETTINGS)
    n_upd = len(c.mode_updates)
    c.ic.property_activate("SimplifiedOutput", int(IBus.PropState.UNCHECKED))
    pump(0.5)
    check("PASSWORD rejects PropertyActivate(SimplifiedOutput) without mutating settings.conf",
          snapshot(SETTINGS) == before_conf and not any("'SimplifiedOutput'" in u for u in c.mode_updates[n_upd:]),
          repr((snapshot(SETTINGS) == before_conf, c.mode_updates[n_upd:])))
    c.content(0, 0)

    # 9. Ctrl+Alt+G hotkey (LINUX-PARITY-6): toggle 0 -> 1, repeat suppression, composition & CjkSpacing preservation,
    # English mode, PASSWORD passthrough + held-latch reset, and restore to 0 / 繁 / 測試.
    write_settings("CjkSpacing=0\nSimplifiedOutput=0\n")
    t0 = time.time()
    restored = hk4g4_commit(c)
    while time.time() - t0 < 6 and restored != "測試":
        pump(0.25)
        restored = hk4g4_commit(c)
    check("SimplifiedOutput=0 restored via hot-reload (hk4g4 commits 測試)", restored == "測試", repr(restored))

    # 9a. Ctrl+Alt+G toggles 0 -> 1 (UpdateProperty 簡, persists SimplifiedOutput=1, commits 测试), repeat does not double-toggle.
    CTRL_L_CODE, CTRL_L_SYM = 29, 0xFFE3
    ALT_L_CODE, ALT_L_SYM = 56, 0xFFE9
    G_CODE, G_SYM = KEYS["g"][0], ord("g")
    n_upd = len(c.mode_updates)
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, 0)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL)
    h_g1 = c.raw_key(G_SYM, G_CODE, CTRL | ALT)
    h_g_rep = c.raw_key(G_SYM, G_CODE, CTRL | ALT)
    c.raw_key(G_SYM, G_CODE, CTRL | ALT | RELEASE)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL | RELEASE)
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, RELEASE)
    upd_hk_on = wait_for(lambda: any("'SimplifiedOutput'" in u and "'簡'" in u for u in c.mode_updates[n_upd:]), 3)
    conf_hk_on = read_settings_text()
    hk_hk_on = hk4g4_commit(c)
    check("Ctrl+Alt+G toggles SimplifiedOutput 0->1, suppresses repeat, emits 簡, persists, and commits 测试",
          h_g1 is True and h_g_rep is True and upd_hk_on and "SimplifiedOutput=1" in conf_hk_on and hk_hk_on == "测试",
          repr((h_g1, h_g_rep, upd_hk_on, conf_hk_on, hk_hk_on)))

    # 9b. Preserves active composition across Ctrl+Alt+G toggle (1 -> 0).
    # Use 2-syllable HK4G4 (測試) so async 1-syllable rerank (冊 -> 測) cannot flip preedit mid-check.
    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    pre_before = c.preedit
    n_upd = len(c.mode_updates)
    h_mid = c.press("g", ctrl=True, alt=True)
    upd_mid = wait_for(lambda: any("'SimplifiedOutput'" in u and "'繁'" in u for u in c.mode_updates[n_upd:]), 3)
    pre_after = c.preedit
    c.press("Escape")
    c.commits.clear()
    check("Ctrl+Alt+G preserves active composition while toggling back to 繁",
          h_mid is True and upd_mid and pre_before == "測試" and pre_after == "測試",
          repr((h_mid, upd_mid, pre_before, pre_after)))

    # 9c. Preserves CjkSpacing last_char_kind across physical Control_L -> Alt_L -> g, and works in English mode.
    write_settings("CjkSpacing=1\nSimplifiedOutput=0\n")
    t0 = time.time()
    got_cjk = mixed_commit()
    while time.time() - t0 < 6 and got_cjk != "測試 GPT":
        pump(0.25)
        got_cjk = mixed_commit()
    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    c.press("Return")
    n_upd = len(c.mode_updates)
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, 0)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL)
    h_cjk_g = c.raw_key(G_SYM, G_CODE, CTRL | ALT)
    c.raw_key(G_SYM, G_CODE, CTRL | ALT | RELEASE)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL | RELEASE)
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, RELEASE)
    upd_cjk_on = wait_for(lambda: any("'SimplifiedOutput'" in u and "'簡'" in u for u in c.mode_updates[n_upd:]), 3)
    n_mode = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    en_ok = wait_for(lambda: len(c.mode_updates) > n_mode and "'英'" in c.last_mode(), 3)
    c.commits.clear()
    h_en_a = c.press("a")
    en_a_commits = list(c.commits)
    # In English mode, Ctrl+Alt+G toggles back to 繁 (1 -> 0).
    n_upd = len(c.mode_updates)
    h_en_g = c.press("g", ctrl=True, alt=True)
    upd_en_off = wait_for(lambda: any("'SimplifiedOutput'" in u and "'繁'" in u for u in c.mode_updates[n_upd:]), 3)
    n_mode = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    zh_ok = wait_for(lambda: len(c.mode_updates) > n_mode and "'中'" in c.last_mode(), 3)
    check("Ctrl+Alt+G preserves CjkSpacing Han context across Control_L->Alt_L->g and works in English mode",
          h_cjk_g is True and upd_cjk_on and en_ok and zh_ok
          and h_en_a is True and en_a_commits == [" a"] and h_en_g is True and upd_en_off,
          repr((h_cjk_g, upd_cjk_on, en_ok, zh_ok, h_en_a, en_a_commits, h_en_g, upd_en_off)))

    # 9d. PASSWORD ignores Ctrl+Alt+G without persisting and clears any held latch.
    n_upd_pre = len(c.mode_updates)
    c.raw_key(G_SYM, G_CODE, CTRL | ALT)  # toggles 0 -> 1 and leaves held latch active (no release yet)
    pre_pw_settled = wait_for(
        lambda: any("'SimplifiedOutput'" in u and "'簡'" in u for u in c.mode_updates[n_upd_pre:])
        and "SimplifiedOutput=1" in read_settings_text(),
        3,
    )
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    before_pw_conf = snapshot(SETTINGS)
    n_upd = len(c.mode_updates)
    h_pw_g = c.raw_key(G_SYM, G_CODE, CTRL | ALT)
    pump(0.4)
    pw_unchanged = snapshot(SETTINGS) == before_pw_conf and not any("'SimplifiedOutput'" in u for u in c.mode_updates[n_upd:])
    c.content(0, 0)
    # Because PASSWORD cleared held latch, pressing Ctrl+Alt+G again (without prior release) toggles back 1 -> 0.
    n_upd = len(c.mode_updates)
    h_after_pw = c.press("g", ctrl=True, alt=True)
    upd_restored = wait_for(lambda: any("'SimplifiedOutput'" in u and "'繁'" in u for u in c.mode_updates[n_upd:]), 3)
    conf_restored = read_settings_text()
    hk_restored = hk4g4_commit(c)
    check("Ctrl+Alt+G: PASSWORD passes through, clears held latch, and next Ctrl+Alt+G restores 繁/0/測試",
          pre_pw_settled and h_pw_g is False and pw_unchanged and h_after_pw is True and upd_restored
          and "SimplifiedOutput=0" in conf_restored and hk_restored == "測試",
          repr((pre_pw_settled, h_pw_g, pw_unchanged, h_after_pw, upd_restored, conf_restored, hk_restored)))

    # Restore clean defaults (CjkSpacing=0, SimplifiedOutput=0).
    write_settings("CjkSpacing=0\nSimplifiedOutput=0\n")
    t0 = time.time()
    restored2 = mixed_commit()
    while time.time() - t0 < 6 and restored2 != "測試GPT":
        pump(0.25)
        restored2 = mixed_commit()
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def shift_enter_commit_only_steps(c):
    """LINUX-PARITY-5: verify ShiftEnterCommitOnly=0/1 hot-reload (Shift+Return, Shift+KP_Enter, empty passthrough),
    CjkSpacing=1 context preservation, Layout=3 (Hanyu Pinyin) 0 vs 1, PASSWORD passthrough, and clean restore."""

    def hk4g4_shift_enter(key="Return"):
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.type(HK4G4)
        handled = c.press(key, shift=True)
        got = "".join(c.commits)
        pre = c.preedit
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return handled, got, pre

    def mixed_commit():
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.type(HK4G4)
        c.press("g", shift=True)
        c.press("p", shift=True)
        c.press("t", shift=True)
        c.press("Return")
        got = "".join(c.commits)
        c.press("Escape")
        c.commits.clear()
        return got

    def pinyin_ni_shift_enter():
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.type("ni")
        pre_before = c.preedit
        handled = c.press("Return", shift=True)
        got = "".join(c.commits)
        pre_after = c.preedit
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return pre_before, handled, got, pre_after

    def toggle_mode_prop(want_symbol):
        n_upd = len(c.mode_updates)
        c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
        return wait_for(lambda: len(c.mode_updates) > n_upd and f"'{want_symbol}'" in c.last_mode(), 3)

    # 1. Default (ShiftEnterCommitOnly=0): hk4g4 + Shift+Return commits 測試 with handled=False.
    res0 = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=0 default: hk4g4 + Shift+Return commits 測試 with handled=False",
          res0 == (False, "測試", ""), repr(res0))

    # 2. Hot-reload ONLY ShiftEnterCommitOnly=1: Shift+Return & Shift+KP_Enter consume (handled=True); empty passes through.
    write_settings("ShiftEnterCommitOnly=1\n")
    t0 = time.time()
    res1 = hk4g4_shift_enter("Return")
    while time.time() - t0 < 6 and res1 != (True, "測試", ""):
        pump(0.25)
        res1 = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=1 hot-reload: hk4g4 + Shift+Return commits 測試 with handled=True",
          res1 == (True, "測試", ""), repr(res1))

    res_kp = hk4g4_shift_enter("KP_Enter")
    check("ShiftEnterCommitOnly=1: hk4g4 + Shift+KP_Enter commits 測試 with handled=True",
          res_kp == (True, "測試", ""), repr(res_kp))

    c.press("Escape")
    c.commits.clear()
    h_empty = c.press("Return", shift=True)
    check("ShiftEnterCommitOnly=1: empty composition Shift+Return passes through",
          h_empty is False and c.commits == [] and c.preedit == "",
          repr((h_empty, c.commits, c.preedit)))

    # 3. CjkSpacing=1 + ShiftEnterCommitOnly=1 preserves Han context into English 'a' -> " a".
    write_settings("CjkSpacing=1\nShiftEnterCommitOnly=1\n")
    t0 = time.time()
    got_mixed = mixed_commit()
    while time.time() - t0 < 6 and got_mixed != "測試 GPT":
        pump(0.25)
        got_mixed = mixed_commit()
    check("ShiftEnterCommitOnly=1 + CjkSpacing=1 hot-reloaded", got_mixed == "測試 GPT", repr(got_mixed))
    c.press("Escape")
    c.commits.clear()
    c.type(HK4G4)
    h_se_cjk = c.press("Return", shift=True)
    commit_se = list(c.commits)
    pump(0.05)
    ok_en = toggle_mode_prop("英")
    c.commits.clear()
    h_a = c.press("a")
    commit_a = list(c.commits)
    ok_zh = toggle_mode_prop("中")
    check("ShiftEnterCommitOnly=1 + CjkSpacing=1: hk4g4 + Shift+Return preserves Han spacing into English 'a' -> ' a'",
          h_se_cjk is True and commit_se == ["測試"] and ok_en and ok_zh and h_a is True and commit_a == [" a"],
          repr((h_se_cjk, commit_se, ok_en, ok_zh, h_a, commit_a)))

    # 4. Layout=3 (Hanyu Pinyin): ShiftEnterCommitOnly=0 keeps preedit; ShiftEnterCommitOnly=1 commits "ni".
    write_settings("Layout=3\nCjkSpacing=0\nShiftEnterCommitOnly=0\n")
    t0 = time.time()
    py0 = pinyin_ni_shift_enter()
    while time.time() - t0 < 15 and py0 != ("ni", True, "", "ni"):
        pump(0.35)
        py0 = pinyin_ni_shift_enter()
    check("Layout=3 ShiftEnterCommitOnly=0: ni + Shift+Return preserves preedit 'ni' (handled=True, no commit)",
          py0 == ("ni", True, "", "ni"), repr(py0))

    write_settings("Layout=3\nCjkSpacing=0\nShiftEnterCommitOnly=1\n")
    t0 = time.time()
    py1 = pinyin_ni_shift_enter()
    while time.time() - t0 < 6 and py1 != ("ni", True, "ni", ""):
        pump(0.25)
        py1 = pinyin_ni_shift_enter()
    check("Layout=3 ShiftEnterCommitOnly=1: ni + Shift+Return commits 'ni' with handled=True",
          py1 == ("ni", True, "ni", ""), repr(py1))

    # 5. PASSWORD purpose: Shift+Return passes through untouched.
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    c.commits.clear()
    h_pw = c.press("Return", shift=True)
    pw_commits = list(c.commits)
    c.content(0, 0)
    check("ShiftEnterCommitOnly=1: PASSWORD purpose passes Shift+Return through untouched",
          h_pw is False and pw_commits == [], repr((h_pw, pw_commits)))

    # 6. Restore clean defaults (Layout=0, KeyScheme=2, CjkSpacing=0, ShiftEnterCommitOnly=0).
    write_settings("Layout=0\nKeyScheme=2\nCjkSpacing=0\nShiftEnterCommitOnly=0\n")
    t0 = time.time()
    rest = hk4g4_shift_enter("Return")
    while time.time() - t0 < 15 and rest != (False, "測試", ""):
        pump(0.35)
        rest = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=0 restored via hot-reload (Layout=0, hk4g4 + Shift+Return handled=False)",
          rest == (False, "測試", ""), repr(rest))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def marking_steps(c):
    """docs/spec/linux.md §3.1: a marked word stands out in the preedit, the auxiliary text says what Enter does and what came of it, an Enter that is held
    after adding does nothing more; with the setting off (the default) none of it is there."""
    conf = "KeyScheme=2\nPrediction=0\nRerank=0\n"
    words = os.path.join(LEARN_DIR, "userwords.tsv")
    hint = "Enter：加入自訂詞"
    left, enter = (0xFF51, 105), (0xFF0D, 28)
    highlights = ibus_version() >= (1, 5, 33)
    old = snapshot(SETTINGS)

    def attrs(start, end):
        """Of 你好 with `start` to `end` marked."""
        # The underlines, 1 single and 2 double, and to a daemon that highlights the hints too: 1 the preedit, 2 the selection.
        return [(kind, v, a, b) for kind in ([1, 4] if highlights else [1]) for v, a, b in ((1, 0, start), (2, start, end), (1, end, 2)) if a < b]

    def clean():
        for _ in range(3):
            c.press("Escape")
        c.commits.clear()
        c.aux.clear()

    def mark(n):
        clean()
        c.type(NIHAO)
        for _ in range(n):
            c.raw_key(*left, SHIFT)
            c.raw_key(*left, SHIFT | RELEASE)

    write_settings(conf)
    pump(4.0)
    mark(2)
    check("marking off: the preedit is as it was and there is no auxiliary text",
          c.preedit == "你好" and c.aux == [] and all(a[:2] != (1, 2) for a in c.attrs) and (highlights or c.attrs == [(1, 1, 0, 2)]), repr((c.attrs, c.aux)))
    handled = [c.raw_key(*enter, 0) for _ in range(3)]
    c.raw_key(*enter, RELEASE)
    check("marking off: Enter sends the text, and is the app's while it is held",
          handled == [True, False, False] and c.commits == ["你好"] and c.aux == [] and not os.path.exists(words), repr((handled, c.commits, c.aux)))

    write_settings(conf + "UserWordMarking=1\n")
    on = wait_for(lambda: mark(1) or c.aux, 10)
    check("marking on: what is marked stands out, and the auxiliary text says what Enter does", on == [hint] and c.attrs == attrs(1, 2), repr((c.attrs, c.aux)))
    c.press("Return")
    check("one character is not added", c.commits == [] and c.preedit == "你好" and c.aux == [hint, "只能加入 2 到 8 個中文字"], repr((c.commits, c.preedit, c.aux)))
    # With Alt it is the app's: the core never sees it, and the result goes all the same.
    c.press("a", alt=True)
    check("any key takes the result away", c.aux[-1] == "" and c.preedit == "你好", repr((c.aux, c.preedit)))
    clean()
    c.type(NIHAO)
    c.raw_key(0xFF50, 102, 0)
    c.raw_key(0xFF53, 106, SHIFT)
    check("the first character alone can be marked", c.attrs == attrs(0, 1), repr(c.attrs))
    mark(2)
    check("the whole preedit can be marked", c.attrs == attrs(0, 2) and c.aux == [hint], repr((c.attrs, c.aux)))
    c.press("Escape")
    check("Escape takes the mark back and leaves the text",
          c.preedit == "你好" and c.commits == [] and c.aux == [hint, ""] and all(a[:2] != (1, 2) for a in c.attrs), repr((c.preedit, c.commits, c.attrs, c.aux)))

    # The panel's full width is a setting of the core, and a change of those takes a mark back.
    for state in (IBus.PropState.CHECKED, IBus.PropState.UNCHECKED):
        mark(2)
        c.ic.property_activate("FullWidth", state)
        pump(0.2)
        check("full width in the panel takes the mark back at once", c.aux == [hint, ""] and c.preedit == "你好" and all(a[:2] != (1, 2) for a in c.attrs), repr((c.preedit, c.attrs, c.aux)))
        c.press("Return")
        check("and Enter sends the text", c.commits == ["你好"] and not os.path.exists(words), repr(c.commits))
    # Nobody hears that a change of the settings took it back in the core.
    mark(2)
    write_settings(conf + "UserWordMarking=1\nFuzzyFlags=1\n")
    pump(4.0)
    c.press("Return")
    check("a setting that changed took the mark back: its Enter sends nothing and says that the word was not saved",
          c.commits == [] and c.preedit == "你好" and c.aux == [hint, "沒有存好，請再試一次"] and all(a[:2] != (1, 2) for a in c.attrs) and not os.path.exists(words),
          repr((c.commits, c.preedit, c.attrs, c.aux)))
    pump(0.1)
    c.press("Return")
    check("and the next one sends the text", c.commits == ["你好"] and c.aux[-1] == "", repr((c.commits, c.aux)))

    mark(2)
    handled = [c.raw_key(*enter, 0) for _ in range(4)]
    c.shift_tap("L")
    handled += [c.up_and_down(*enter) for _ in range(20)]
    check("a held Enter adds the word and does nothing more",
          handled == [True] * 24 and c.commits == [] and c.preedit == "你好" and c.aux == [hint, "已加入自訂詞"], repr((handled, c.commits, c.preedit, c.aux)))
    c.raw_key(*enter, RELEASE)
    check("the word is in the file, and the result stays until the next key", "你好" in snapshot(words)[0].decode() and c.aux[-1] == "已加入自訂詞", repr(c.aux))
    pump(0.1)
    c.press("Return")
    check("the next Enter sends the text and takes the result away", c.commits == ["你好"] and c.aux[-1] == "", repr((c.commits, c.aux)))

    # Marked from the left: the cursor is at the end, where a prediction row could come.
    write_settings("KeyScheme=2\nPrediction=1\nRerank=1\nUserWordMarking=1\n")
    pump(4.0)
    clean()
    c.type(NIHAO)
    c.raw_key(0xFF50, 102, 0)
    c.raw_key(0xFF57, 107, SHIFT)
    c.press("Return")
    pump(0.6)
    check("the result stays: nothing comes after it by itself", c.aux == [hint, "已經是自訂詞"], repr((c.visible_row(), c.aux)))
    write_settings(conf + "UserWordMarking=1\n")
    pump(4.0)

    c.content(IBus.InputPurpose.FREE_FORM, IBus.InputHints.PRIVATE)
    before = snapshot(words)
    mark(2)
    c.press("Return")
    check("nothing is added from a PRIVATE field", c.aux == [hint, "這裡不能加入自訂詞"] and c.preedit == "你好" and snapshot(words) == before, repr((c.aux, c.preedit)))
    c.content(IBus.InputPurpose.FREE_FORM, IBus.InputHints.NONE)
    mark(2)
    c.content(IBus.InputPurpose.PASSWORD, IBus.InputHints.NONE)
    check("into a password field: the preedit and the auxiliary text go", c.preedit == "" and c.aux[-1] == "" and c.commits == [], repr((c.preedit, c.aux, c.commits)))
    c.content(IBus.InputPurpose.FREE_FORM, IBus.InputHints.NONE)
    mark(2)
    c.ic.focus_out()
    pump(0.2)
    check("the focus goes: the auxiliary text goes too", c.aux[-1] == "", repr(c.aux))
    c.ic.focus_in()
    pump(0.2)
    clean()
    if old:
        write_settings(old[0].decode())
    else:
        os.remove(SETTINGS)
    pump(4.0)
    clean()


def symbol_menu_steps(c):
    """SYMBOL-MENU-1 §4(4): verify default KeyScheme=2 (` and Ctrl+0), SymbolMenu=0 regression (`, Ctrl+0, Ctrl+1),
    KeyScheme=0 + SymbolMenu=1/0 hot-reload (` opens menu while Ctrl+0/Ctrl+1 pass through), and clean restore."""

    def backtick_probe():
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        handled = c.press("`")
        table = list(c.table)
        pre = c.preedit
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return handled, pre, table[:3]

    # 1. Default KeyScheme=2 (SymbolMenu unset -> ON): ` and Ctrl+0 open S0 Level 1.
    res_def = backtick_probe()
    check("SymbolMenu default (KeyScheme=2): backtick opens S0 Level 1",
          res_def == (True, "", ["⋯", "※", "常用符號"]), repr(res_def))
    c.press("Escape")
    c.commits.clear()
    h_c0 = c.press("0", ctrl=True)
    tbl_c0 = list(c.table)
    c.press("Escape")
    check("SymbolMenu default (KeyScheme=2): Ctrl+0 opens S0 Level 1",
          h_c0 is True and tbl_c0[:3] == ["⋯", "※", "常用符號"], repr((h_c0, tbl_c0[:3])))

    # 2. Hot-reload SymbolMenu=0 under KeyScheme=2: ` falls back to · (no menu); Ctrl+0 / Ctrl+1 pass through.
    write_settings("KeyScheme=2\nSymbolMenu=0\n")
    t0 = time.time()
    res_off = backtick_probe()
    while time.time() - t0 < 6 and res_off != (True, "·", []):
        pump(0.25)
        res_off = backtick_probe()
    check("SymbolMenu=0 hot-reload (KeyScheme=2): backtick inserts · without opening menu",
          res_off == (True, "·", []), repr(res_off))
    c.press("Escape")
    c.commits.clear()
    h_off0 = c.press("0", ctrl=True)
    h_off1 = c.press("1", ctrl=True)
    check("SymbolMenu=0 (KeyScheme=2): Ctrl+0 and Ctrl+1 pass through",
          h_off0 is False and h_off1 is False and c.table == [] and c.preedit == "",
          repr((h_off0, h_off1, c.table, c.preedit)))

    # 3. Hot-reload KeyScheme=0 + SymbolMenu=1: ` opens S0 Level 1 -> 3 -> 1 -> Return commits ，; Ctrl+0/Ctrl+1 pass through.
    write_settings("KeyScheme=0\nSymbolMenu=1\n")
    t0 = time.time()
    res_s0_on = backtick_probe()
    while time.time() - t0 < 15 and res_s0_on != (True, "", ["⋯", "※", "常用符號"]):
        pump(0.35)
        res_s0_on = backtick_probe()
    check("KeyScheme=0 + SymbolMenu=1 hot-reload: backtick opens S0 Level 1",
          res_s0_on == (True, "", ["⋯", "※", "常用符號"]), repr(res_s0_on))
    c.press("Escape")
    c.commits.clear()
    c.press("`")
    c.press("3")
    lvl2 = list(c.table)
    c.press("1")
    pre_pick = c.preedit
    c.press("Return")
    got_pick = list(c.commits)
    c.press("Escape")
    c.commits.clear()
    check("KeyScheme=0 + SymbolMenu=1: ` -> 3 -> 1 -> Return commits ，",
          lvl2[:2] == ["，", "、"] and pre_pick == "，" and got_pick == ["，"],
          repr((lvl2[:2], pre_pick, got_pick)))
    h_s0_c0 = c.press("0", ctrl=True)
    h_s0_c1 = c.press("1", ctrl=True)
    check("KeyScheme=0 + SymbolMenu=1: Ctrl+0 and Ctrl+1 pass through",
          h_s0_c0 is False and h_s0_c1 is False and c.table == [],
          repr((h_s0_c0, h_s0_c1, c.table)))

    # 4. In-place hot-reload KeyScheme=0 + SymbolMenu=0: backtick inserts · without opening menu.
    write_settings("KeyScheme=0\nSymbolMenu=0\n")
    t0 = time.time()
    res_s0_off = backtick_probe()
    while time.time() - t0 < 6 and res_s0_off != (True, "·", []):
        pump(0.25)
        res_s0_off = backtick_probe()
    check("KeyScheme=0 + SymbolMenu=0 hot-reload: backtick inserts · without opening menu",
          res_s0_off == (True, "·", []), repr(res_s0_off))

    # 5. Restore default KeyScheme=2 (SymbolMenu unset -> ON).
    write_settings("KeyScheme=2\n")
    t0 = time.time()
    res_rest = backtick_probe()
    while time.time() - t0 < 15 and res_rest != (True, "", ["⋯", "※", "常用符號"]):
        pump(0.35)
        res_rest = backtick_probe()
    check("SymbolMenu restored via hot-reload (KeyScheme=2 default ON)",
          res_rest == (True, "", ["⋯", "※", "常用符號"]), repr(res_rest))
    c.press("Escape")
    c.commits.clear()


def busy_check():
    """Subprocess check: a worker whose ibus.sock.lock is busy still serves IBus normally."""
    c = Client("bopomola-e2e-busy")
    if not c.wait_ready(90):
        check("worker with Fail::Busy loads and handles keys", False, "never handled a key within 90 s")
        return 1
    got = hk4g4_commit(c)
    check("worker with Fail::Busy commits 測試", got == "測試", repr(got))
    return 0 if failures == 0 else 1


def ibus_ctrl_socket_steps(c):
    """LINUX-W2-CLEAR-FCITX §4: verify ibus.sock permissions, NotReady, ClearLearning, silent drop of
    non-control messages, ~2 s idle timeout, clean/bus-join-fail unlink, and Fail::Busy fallback."""
    root = os.environ["BOPOMOLA_DATA"]
    with open(os.path.join(root, "windows", "proto", "src", "lib.rs"), encoding="utf-8") as f:
        proto = int(re.search(r"pub const PROTO: u16 = (\d+);", f.read()).group(1))

    T_HELLO, T_KEY, T_GET_CONFIG, T_GET_DIAG, T_CLEAR_LEARNING = 1, 2, 6, 9, 10
    T_IMPORT_USER_WORDS, T_INSPECT_READING = 20, 21
    T_WELCOME, T_NOT_READY, T_DIAG, T_CLEARED = 0x81, 0x83, 0x89, 0x8A
    T_IMPORT_USER_WORDS_RESULT, T_INSPECT_READING_RESULT = 0x8D, 0x8E
    MAX_LEN = 64 * 1024
    MAX_IMPORT_FRAME_LEN = 1_048_576 + 64

    def frame(ty, seq, body=b""):
        return struct.pack("<IHHQ", 16 + len(body), proto, ty, seq) + body

    def hello(seq=1):
        return frame(T_HELLO, seq, struct.pack("<QIII", 0, os.getpid(), 0, 0))

    def recv_exact(s, n):
        buf = b""
        while len(buf) < n:
            part = s.recv(n - len(buf))
            if not part:
                raise EOFError
            buf += part
        return buf

    def read_msg(s):
        head = recv_exact(s, 16)
        n, _p, ty, seq = struct.unpack("<IHHQ", head)
        return ty, seq, recv_exact(s, n - 16)

    def closed_without_answer(s, within=2.0):
        s.settimeout(within)
        try:
            return s.recv(1) == b""
        except (ConnectionResetError, BrokenPipeError):
            return True
        except socket.timeout:
            return False

    def connect_ctrl(path):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(5.0)
        s.connect(path)
        return s

    ctrl_sock = os.path.join(os.environ["XDG_RUNTIME_DIR"], "bopomola", "ibus.sock")
    check("ibus.sock exists with mode 0700", os.path.exists(ctrl_sock) and mode(ctrl_sock) == 0o700,
          repr((os.path.exists(ctrl_sock), oct(mode(ctrl_sock)) if os.path.exists(ctrl_sock) else None)))

    # The protocols the Windows host takes from released DLLs are refused here: Refuse 1 in this version's own, then the end.
    for old in (12, 17, 18, 19, 20):
        s = connect_ctrl(ctrl_sock)
        try:
            f = hello(3)
            s.sendall(f[:4] + struct.pack("<H", old) + f[6:])
            try:
                head = struct.unpack("<IHHQ", recv_exact(s, 16))
                got = (head, struct.unpack("<I", recv_exact(s, 4))[0], closed_without_answer(s))
            except (EOFError, OSError) as why:
                got = repr(why)
            check(f"ibus.sock refuses protocol {old}", got == ((20, proto, 0x82, 3), 1, True), repr(got))
        finally:
            s.close()

    # Key and GetConfig on ibus.sock are silently dropped after Hello.
    for label, payload in [
        ("Key", frame(T_KEY, 2, struct.pack("<QIIIBI", 1, 1, ord("h"), 0, 1, 0))),
        ("GetConfig", frame(T_GET_CONFIG, 2)),
    ]:
        s = connect_ctrl(ctrl_sock)
        try:
            s.sendall(hello())
            ty, seq, _ = read_msg(s)
            s.sendall(payload)
            check(f"ibus.sock silently drops {label}", ty == T_WELCOME and seq == 1 and closed_without_answer(s),
                  repr((hex(ty), seq)))
        finally:
            s.close()

    # Hello followed by silence closes at ~2 s deadline.
    s = connect_ctrl(ctrl_sock)
    try:
        t0 = time.time()
        s.sendall(hello())
        ty, seq, _ = read_msg(s)
        closed = closed_without_answer(s, 4.0)
        took = time.time() - t0
        check("ibus.sock closes idle connection after ~2 s", ty == T_WELCOME and seq == 1 and closed and 1.5 <= took <= 3.5,
              f"{hex(ty)} closed={closed} took={took:.2f}s")
    finally:
        s.close()

    # ibus.sock GetDiag (LINUX-PARITY-6, SEC-04, PV-01): idle PropertyActivate("InputMode") records event=ascii.
    n_mode = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    en_diag = wait_for(lambda: len(c.mode_updates) > n_mode and "'英'" in c.last_mode(), 3)
    n_mode = len(c.mode_updates)
    c.ic.property_activate("InputMode", IBus.PropState.UNCHECKED)
    zh_diag = wait_for(lambda: len(c.mode_updates) > n_mode and "'中'" in c.last_mode(), 3)
    s = connect_ctrl(ctrl_sock)
    try:
        s.sendall(hello())
        ty_w, seq_w, _ = read_msg(s)
        s.sendall(frame(T_GET_DIAG, 2))
        ty_d, seq_d, body_d = read_msg(s)
        closed_d = closed_without_answer(s, 1.0)
        diag_ok = False
        diag_text = ""
        if ty_d == T_DIAG and seq_d == 2 and len(body_d) >= 13:
            _cgen, empty_b = struct.unpack_from("<QB", body_d, 0)
            (n_u16,) = struct.unpack_from("<I", body_d, 9)
            diag_text = body_d[13:13 + 2 * n_u16].decode("utf-16-le")
            diag_line_re = re.compile(
                r"^(?:t=\d+ event=ascii tag=(?:ascii_on|ascii_off)"
                r"|t=\d+ event=settings_reload gen=\d+ scheme=[012] rerank=[01] packs=\d+ rebuild_ok=[01]"
                r"|t=\d+ event=opencc_load ok=0)$"
            )
            printable = bool(diag_text) and diag_text.endswith("\n") and all(ch == "\n" or (0x20 <= ord(ch) <= 0x7E) for ch in diag_text)
            diag_lines = diag_text.splitlines()
            grammar_ok = len(diag_lines) >= 2 and diag_lines[0] == "shanjie-host diag" and all(diag_line_re.match(ln) for ln in diag_lines[1:])
            diag_ok = (
                empty_b == 0
                and printable
                and grammar_ok
                and "event=ascii" in diag_text
                and "測" not in diag_text
                and "試" not in diag_text
                and "hk4" not in diag_text
            )
        check("ibus.sock GetDiag returns printable ASCII event=ascii after idle InputMode toggle with zero typed text",
              en_diag and zh_diag and ty_w == T_WELCOME and seq_w == 1 and diag_ok and closed_d,
              repr((en_diag, zh_diag, hex(ty_w), hex(ty_d), seq_d, closed_d, diag_text[:200])))
    finally:
        s.close()

    # The words the user added (docs/spec/user-words.md §6): one message on a connection, and only from the mount namespace of the engine.
    path = os.path.join(os.path.dirname(LEARN_FILE), "userwords.tsv")
    with open(os.open(path, os.O_WRONLY | os.O_CREAT, 0o600), "w", encoding="utf-8") as f:
        f.write("#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n")
    again, ask, clear = frame(18, 2, struct.pack("<QB", 0, 1)), frame(16, 2, struct.pack("<IH", 0, 256)), frame(19, 2)

    def import_msg(data, fmt=0, cols=0, dry_run=True):
        return frame(T_IMPORT_USER_WORDS, 2, struct.pack("<BBBI", fmt, cols, 1 if dry_run else 0, len(data)) + data)

    def inspect_msg(query, left=""):
        q, l = query.encode("utf-8"), left.encode("utf-8")
        return frame(T_INSPECT_READING, 2, struct.pack("<I", len(q)) + q + struct.pack("<I", len(l)) + l)

    def parse_import_res(b):
        code, vn, dup, inv, over, app, n = struct.unpack_from("<BIIIIBH", b, 0)
        errs = [struct.unpack_from("<II", b, 20 + 8 * i) for i in range(n)]
        return code, vn, dup, inv, over, app, errs

    def one_message(m):
        s = connect_ctrl(ctrl_sock)
        try:
            s.sendall(hello())
            read_msg(s)
            s.sendall(m)
            ty, _, body = read_msg(s)
            return ty, body, closed_without_answer(s, 1.0)
        except (EOFError, OSError) as why:
            return repr(why)
        finally:
            s.close()

    read = one_message(again)
    check("ibus.sock reads the file again and closes", read == (0x8C, b"\x08", True), repr(read))
    got = one_message(ask)
    word = b"".join(struct.pack("<I", len(t)) + t.encode("utf-16-le") for t in ("ㄩㄝˋ ㄒㄧㄣ", "閱心"))
    check("ibus.sock ListUserWords returns the words and closes",
          got[0] == 0x8B and got[1][8:] == struct.pack("<BBIIBH", 1, 0, 1, 0, 0, 1) + b"\0" + word and got[2] is True, repr((got[0], len(got[1]))))

    # > 64 KiB cap enforcement on ibus.sock: non-import and > MAX_IMPORT_FRAME_LEN closed; > 64 KiB ImportUserWords succeeds.
    for label, raw_head in [
        ("ibus.sock T_KEY > 64 KiB", struct.pack("<IHHQ", MAX_LEN + 1, proto, T_KEY, 2)),
        ("ibus.sock T_IMPORT_USER_WORDS > MAX_IMPORT_FRAME_LEN", struct.pack("<IHHQ", MAX_IMPORT_FRAME_LEN + 1, proto, T_IMPORT_USER_WORDS, 2)),
    ]:
        s = connect_ctrl(ctrl_sock)
        try:
            s.sendall(hello())
            read_msg(s)
            s.sendall(raw_head)
            check(f"{label} is dropped", closed_without_answer(s, 1.0))
        finally:
            s.close()
    big_tsv = ("ㄩㄝˋ ㄒㄧㄣ\t閱心\n" * 3500).encode("utf-8")
    got_big = one_message(import_msg(big_tsv, 1, 1, True))
    check("ibus.sock > 64 KiB ImportUserWords dry-run succeeds and closes",
          isinstance(got_big, tuple) and got_big[0] == T_IMPORT_USER_WORDS_RESULT
          and parse_import_res(got_big[1]) == (0, 0, 3500, 0, 0, 0, []) and got_big[2] is True, repr(got_big))

    # Manual add + CSV dry-run + atomic commit on ibus.sock.
    got_add = one_message(import_msg("ㄩㄝˋ ㄒㄧㄣ\t閱新".encode("utf-8"), 1, 1, False))
    check("ibus.sock manual single-word add applies and closes",
          isinstance(got_add, tuple) and got_add[0] == T_IMPORT_USER_WORDS_RESULT
          and parse_import_res(got_add[1]) == (0, 1, 0, 0, 0, 1, []) and got_add[2] is True, repr(got_add))
    csv_bytes = "word,reading\n閱明,ㄩㄝˋ ㄇㄧㄥˊ\n壞詞,bad\n".encode("utf-8")
    before_dry = open(path, "rb").read()
    got_dry = one_message(import_msg(csv_bytes, 0, 0, True))
    check("ibus.sock CSV dry-run reports counts without mutating file",
          isinstance(got_dry, tuple) and got_dry[0] == T_IMPORT_USER_WORDS_RESULT
          and parse_import_res(got_dry[1]) == (0, 1, 0, 1, 0, 0, [(3, 5)]) and got_dry[2] is True
          and open(path, "rb").read() == before_dry, repr(got_dry))
    got_com = one_message(import_msg(csv_bytes, 0, 0, False))
    check("ibus.sock CSV atomic commit applies and closes",
          isinstance(got_com, tuple) and got_com[0] == T_IMPORT_USER_WORDS_RESULT
          and parse_import_res(got_com[1]) == (0, 1, 0, 1, 0, 1, [(3, 5)]) and got_com[2] is True, repr(got_com))

    # Privacy gate 5 (IMPORT_NOT_NOW) during HINT_PRIVATE composition on IBus; privacy::Gate::sample returns
    # (write=False, read=True) for Level::PrivateOnly, so InspectReading keeps code=0, learned_byte=1.
    c.content(0, int(IBus.InputHints.PRIVATE))
    c.press("h")
    got_priv = one_message(import_msg("ㄩㄝˋ ㄒㄧㄣ\t閱星".encode("utf-8"), 1, 1, True))
    got_ins_priv = one_message(inspect_msg("ㄩㄝˋ ㄒㄧㄣ"))
    c.press("Escape")
    c.content(0, 0)
    c.commits.clear()
    check("ibus.sock privacy gate returns IMPORT_NOT_NOW (5) and InspectReading keeps learned_byte=1 under HINT_PRIVATE",
          isinstance(got_priv, tuple) and got_priv[0] == T_IMPORT_USER_WORDS_RESULT
          and parse_import_res(got_priv[1]) == (5, 0, 0, 0, 0, 0, [])
          and isinstance(got_ins_priv, tuple) and got_ins_priv[0] == T_INSPECT_READING_RESULT
          and got_ins_priv[1][:2] == b"\x00\x01", repr((got_priv, got_ins_priv)))

    # Homophone inspector on ibus.sock after leaving private field: code=0, learning_read=1, includes added user word.
    got_ins = one_message(inspect_msg("ㄩㄝˋ ㄒㄧㄣ", "前"))
    ins_ok = False
    if isinstance(got_ins, tuple) and got_ins[0] == T_INSPECT_READING_RESULT and got_ins[2] is True:
        b = got_ins[1]
        code_i, learned_i, _trunc_i, n_g = struct.unpack_from("<BBBH", b, 0)
        ins_ok = code_i == 0 and learned_i == 1 and n_g >= 1 and "閱新".encode("utf-16-le") in b
    check("ibus.sock InspectReading returns ranked candidates with learning_read=1 and closes", ins_ok,
          repr((got_ins[0], got_ins[1][:5], got_ins[2]) if isinstance(got_ins, tuple) else got_ins))

    probe = ("import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.settimeout(3)\ns.connect(sys.argv[1])\ns.sendall(bytes.fromhex(sys.argv[2]))\n"
             "a=s.recv(4096)\ns.sendall(bytes.fromhex(sys.argv[3]))\n"
             "try:\n b=s.recv(16)\nexcept ConnectionResetError:\n b=b''\nprint(hex(a[6]), hex(b[6]) if b else 'closed')\n")
    other = ["sudo", "-n", "unshare", "--mount", "sudo", "-n", "-u", pwd.getpwuid(os.getuid()).pw_name]
    if not shutil.which("sudo") or subprocess.run(other + ["true"], capture_output=True).returncode != 0:
        print("SKIP ibus.sock and a peer with mounts of its own (no passwordless sudo to make a mount namespace)", flush=True)
    else:
        for prefix, m, want in [
            ([], ask, "0x81 0x8b"),
            (other, ask, "0x81 closed"),
            (other, clear, "0x81 closed"),
            (other, import_msg("ㄩㄝˋ ㄒㄧㄣ\t閱星".encode("utf-8"), 1, 1, True), "0x81 closed"),
            (other, inspect_msg("ㄩㄝˋ ㄒㄧㄣ"), "0x81 closed"),
        ]:
            r = subprocess.run(prefix + [sys.executable, "-c", probe, ctrl_sock, hello().hex(), m.hex()], capture_output=True, text=True, timeout=30)
            check(f"ibus.sock and a peer {'with mounts of its own' if prefix else 'of the same mounts'}: {want}", r.stdout.strip() == want and os.path.exists(path),
                  repr((r.stdout.strip(), r.stderr.strip()[-200:])))
    got = one_message(clear)
    check("ibus.sock ClearUserWords deletes the file and closes", got == (0x8C, b"\0", True) and not os.path.exists(path), repr(got))

    # ClearLearning clears in-memory learning and removes learning.tsv, then immediately closes the connection.
    def top_preedit(keys):
        c.press("Escape")
        c.commits.clear()
        c.type(keys)
        got = c.preedit
        c.press("Escape")
        c.commits.clear()
        return got

    orig_hk4g4 = top_preedit(HK4G4)
    shown, _cur, committed, picked = c.pick_other(HK4G4)
    if picked is not None and committed == picked:
        # Pick again if needed so the learned candidate ranks first in memory.
        for _ in range(4):
            if top_preedit(HK4G4) == picked:
                break
            c.pick_other(HK4G4)
    learned_before = top_preedit(HK4G4)
    has_file_before = os.path.exists(LEARN_FILE)

    s = connect_ctrl(ctrl_sock)
    try:
        s.sendall(hello())
        ty_w, seq_w, _ = read_msg(s)
        s.sendall(frame(T_CLEAR_LEARNING, 2))
        ty_c, seq_c, body_c = read_msg(s)
        closed = closed_without_answer(s, 1.0)
        check("ibus.sock ClearLearning returns Cleared{ok: true}, removes learning.tsv, and closes immediately",
              has_file_before and ty_w == T_WELCOME and seq_w == 1 and ty_c == T_CLEARED and seq_c == 2
              and body_c == b"\x01" and closed and not os.path.exists(LEARN_FILE),
              repr((has_file_before, hex(ty_w), hex(ty_c), body_c, closed, os.path.exists(LEARN_FILE))))
    finally:
        s.close()

    after_clear = top_preedit(HK4G4)
    check("ibus.sock ClearLearning clears in-memory learned choice",
          bool(orig_hk4g4) and picked is not None and learned_before == picked and after_clear == orig_hk4g4,
          repr((orig_hk4g4, picked, learned_before, after_clear, shown[:5])))

    # Standalone worker tests: umask(0o022) -> 0700 + NotReady + normal-exit unlink; bus-join return 4 unlink; Fail::Busy.
    engine_bin = os.environ.get("ENGINE")
    tmp_root = os.environ["T"]
    if not engine_bin:
        check("ENGINE exported by e2e.sh for ibus.sock lifecycle tests", False)
        return

    # 1. umask(0o022), NotReady before load, and normal exit unlinks ibus.sock.
    run_nr = os.path.join(tmp_root, "run-nr")
    data_nr = os.path.join(tmp_root, "data-nr")
    cfg_nr = os.path.join(tmp_root, "cfg-nr")
    for d in (run_nr, data_nr, cfg_nr):
        os.makedirs(d, mode=0o700, exist_ok=True)
        os.chmod(d, 0o700)
    nr_bus = os.path.join(tmp_root, "nr-ibus.sock")
    nr_addr = f"unix:path={nr_bus}"
    nr_daemon = subprocess.Popen(
        ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", f"--address={nr_addr}"],
        env=dict(os.environ, IBUS_ADDRESS=nr_addr, XDG_RUNTIME_DIR=run_nr),
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    nr_worker = None
    try:
        deadline = time.time() + 10
        while not os.path.exists(nr_bus) and time.time() < deadline:
            time.sleep(0.05)
        check("nr_daemon created isolated bus socket", os.path.exists(nr_bus), nr_bus)
        w_env = dict(
            os.environ,
            IBUS_ADDRESS=nr_addr,
            XDG_RUNTIME_DIR=run_nr,
            XDG_DATA_HOME=data_nr,
            XDG_CONFIG_HOME=cfg_nr,
            BOPOMOLA_TEST_LOAD_DELAY_MS="3000",
        )
        nr_worker = subprocess.Popen(
            [engine_bin, "--ibus-worker"],
            env=w_env,
            preexec_fn=lambda: os.umask(0o022),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        nr_sock = os.path.join(run_nr, "bopomola", "ibus.sock")
        deadline = time.time() + 5
        while not os.path.exists(nr_sock) and time.time() < deadline:
            time.sleep(0.05)
        check("ibus.sock created 0700 even under parent umask(0o022)",
              os.path.exists(nr_sock) and mode(nr_sock) == 0o700,
              repr((os.path.exists(nr_sock), oct(mode(nr_sock)) if os.path.exists(nr_sock) else None)))
        if os.path.exists(nr_sock):
            s = connect_ctrl(nr_sock)
            try:
                s.sendall(hello())
                ty, seq, _ = read_msg(s)
                check("ibus.sock returns NotReady before model load",
                      ty == T_NOT_READY and seq == 1 and closed_without_answer(s),
                      repr((hex(ty), seq)))
            finally:
                s.close()
        else:
            check("ibus.sock returns NotReady before model load", False, "ibus.sock missing")
        # Wait until nr_worker has joined nr_daemon's bus so terminating nr_daemon hits the clean EOF exit (rc == 0)
        # rather than racing with zbus::Builder::build() (which exits 4).
        bus_joined = False
        nr_conn = None
        try:
            nr_conn = Gio.DBusConnection.new_for_address_sync(
                nr_addr,
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
                None,
                None,
            )
            join_deadline = time.time() + 5
            while time.time() < join_deadline:
                owned = nr_conn.call_sync(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "NameHasOwner",
                    GLib.Variant("(s)", ("org.freedesktop.IBus.Bopomola",)),
                    GLib.VariantType("(b)"),
                    Gio.DBusCallFlags.NONE,
                    1000,
                    None,
                ).unpack()[0]
                if owned:
                    bus_joined = True
                    break
                time.sleep(0.05)
        except Exception:
            bus_joined = False
        finally:
            if nr_conn is not None:
                try:
                    nr_conn.close_sync(None)
                except Exception:
                    pass
        nr_daemon.terminate()
        nr_daemon.wait(timeout=5)
        rc_w = nr_worker.wait(timeout=10)
        check("clean worker exit unlinks ibus.sock", bus_joined and rc_w == 0 and not os.path.exists(nr_sock),
              repr((bus_joined, rc_w, os.path.exists(nr_sock))))
    finally:
        for p in (nr_worker, nr_daemon):
            if p is not None and p.poll() is None:
                p.kill()
                p.wait()

    # 2. Bus-join failure (return 4) unlinks ibus.sock via RAII guard.
    run_bf = os.path.join(tmp_root, "run-bf")
    os.makedirs(run_bf, mode=0o700, exist_ok=True)
    os.chmod(run_bf, 0o700)
    bf_env = dict(os.environ, IBUS_ADDRESS=f"unix:path={tmp_root}/missing-ibus.sock", XDG_RUNTIME_DIR=run_bf)
    bf = subprocess.run([engine_bin, "--ibus-worker"], env=bf_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15)
    bf_lock = os.path.join(run_bf, "bopomola", "ibus.sock.lock")
    bf_sock = os.path.join(run_bf, "bopomola", "ibus.sock")
    check("bus-join failure (exit 4) binds and unlinks ibus.sock via RAII guard",
          bf.returncode == 4 and os.path.exists(bf_lock) and not os.path.exists(bf_sock),
          repr((bf.returncode, os.path.exists(bf_lock), os.path.exists(bf_sock))))

    # 3. Second worker hitting Fail::Busy on ibus.sock.lock logs and still serves IBus normally.
    run_busy = os.path.join(tmp_root, "run-busy")
    busy_bdir = os.path.join(run_busy, "bopomola")
    os.makedirs(busy_bdir, mode=0o700, exist_ok=True)
    os.chmod(run_busy, 0o700)
    os.chmod(busy_bdir, 0o700)
    lock_fd = os.open(os.path.join(busy_bdir, "ibus.sock.lock"), os.O_RDWR | os.O_CREAT, 0o600)
    fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    busy_bus = os.path.join(tmp_root, "busy-ibus.sock")
    busy_addr = f"unix:path={busy_bus}"
    busy_err = os.path.join(tmp_root, "busy.err")
    busy_daemon = None
    try:
        with open(busy_err, "wb") as errf:
            busy_daemon = subprocess.Popen(
                ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", "--verbose", f"--address={busy_addr}"],
                env=dict(os.environ, IBUS_ADDRESS=busy_addr, XDG_RUNTIME_DIR=run_busy),
                stdout=subprocess.DEVNULL, stderr=errf,
            )
        deadline = time.time() + 10
        while not os.path.exists(busy_bus) and time.time() < deadline:
            time.sleep(0.05)
        rc_b = subprocess.run(
            [sys.executable, os.path.abspath(__file__), "--busy-check"],
            env=dict(os.environ, IBUS_ADDRESS=busy_addr, XDG_RUNTIME_DIR=run_busy),
            timeout=120,
        ).returncode
        busy_daemon.terminate()
        busy_daemon.wait(timeout=5)
        err_text = open(busy_err, "rb").read()
        check("Fail::Busy worker logs busy message and continues serving IBus",
              rc_b == 0 and b"another engine serves the socket" in err_text,
              repr((rc_b, b"another engine serves the socket" in err_text)))
    finally:
        if busy_daemon is not None and busy_daemon.poll() is None:
            busy_daemon.kill()
            busy_daemon.wait()
        os.close(lock_fd)


def _wait_bus_name(conn, name, limit=5.0):
    deadline = time.time() + limit
    while time.time() < deadline:
        try:
            owned = conn.call_sync(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                GLib.Variant("(s)", (name,)),
                GLib.VariantType("(b)"),
                Gio.DBusCallFlags.NONE,
                1000,
                None,
            ).unpack()[0]
            if owned:
                return True
        except Exception:
            pass
        time.sleep(0.03)
    return False


def _unpack_ibus_text(params):
    v = params.unpack()
    while isinstance(v, tuple) and len(v) == 1:
        v = v[0]
    if isinstance(v, tuple) and len(v) >= 3 and v[0] == "IBusText":
        return v[2]
    return None


def _ready_ms_from_stderr(path, restarted=None):
    try:
        text = open(path, "r", encoding="utf-8", errors="replace").read()
    except OSError:
        return []
    pat = r"bopomola-engine: ready ms=(\d+) restarted=([01])"
    out = []
    for m in re.finditer(pat, text):
        ms, r = int(m.group(1)), int(m.group(2))
        if restarted is None or r == restarted:
            out.append(ms)
    return out


def _stderr_has_typed_text(path):
    try:
        data = open(path, "rb").read()
    except OSError:
        return False
    return any(tok in data for tok in ("測".encode(), "試".encode(), "你".encode(), "電".encode()))


# Production BUF_TTL is 5 s (notready_buf.rs, SEC-09; covered at exact 5000/5001 ms boundaries in unit tests).
# On noisy GitHub Actions runners, real model loading after BOPOMOLA_TEST_LOAD_DELAY_MS can approach or exceed 5 s
# (observed ready ms=5097..5926 with 300/1000 ms delays), which would expire buffered sequences before replay.
# The dev-only BOPOMOLA_TEST_BUF_TTL_MS override keeps E2E replay tests deterministic without weakening production BUF_TTL.
NOTREADY_TEST_TTL_MS = "15000"


def _note_ttl_gap(name, t_first, t_done, ttl_ms=None):
    """Prints, not asserts, the first-buffered-key-to-commit time: an upper bound of the TTL gap (it adds replay and polling)."""
    if ttl_ms is None:
        ttl_ms = int(os.environ.get("BOPOMOLA_TEST_BUF_TTL_MS", "5000"))
    print(f"INFO {name}: first buffered key to commit {t_done - t_first:.2f} s (TTL {ttl_ms / 1000.0:g} s; prod 5 s)", flush=True)


def notready_replay_client():
    """Subprocess check (§3.2 item 1): NotReady buffering & async replay with BOPOMOLA_TEST_LOAD_DELAY_MS=300."""
    c = Client("bopomola-e2e-nr-replay", settle_s=0.15)
    _wait_bus_name(c.bus.get_connection(), "org.freedesktop.IBus.Bopomola", 5.0)
    pump(0.1)
    c.commits.clear()
    c.preedit = ""
    handled_seq = []
    preedit_seq = []
    commits_during = []
    # The first key comes >= 0.1 s after the bus join; dev-only BOPOMOLA_TEST_BUF_TTL_MS=15000 absorbs slow CI runner loads.
    t_first = time.monotonic()
    for k in list(HK4G4) + ["Return"]:
        handled_seq.append(c.press(k))
        preedit_seq.append(c.preedit)
        commits_during.append(list(c.commits))
    buffered_ok = handled_seq == [True] * 6 and all(p == "" for p in preedit_seq) and all(cm == [] for cm in commits_during)
    check("NotReady buffering: hk4g4 + Return all return handled=True with empty preedit and zero premature commits",
          buffered_ok, repr((handled_seq, preedit_seq, commits_during)))
    replayed = wait_for(lambda: c.commits == ["測試"], 20)
    _note_ttl_gap("NotReady async replay", t_first, time.monotonic())
    check("NotReady async replay: 測試 commits once models finish loading", replayed, repr(c.commits))
    return 0 if failures == 0 else 1


def notready_password_client():
    """Subprocess check (§3.2 item 2): PasswordOrPin gate passes keys through during NotReady with zero replay."""
    stderr_path = os.environ["NR_STDERR"]
    c = Client("bopomola-e2e-nr-pw", settle_s=0.15)
    _wait_bus_name(c.bus.get_connection(), "org.freedesktop.IBus.Bopomola", 5.0)
    pump(0.1)
    c.content(int(IBus.InputPurpose.PASSWORD), 0)
    c.commits.clear()
    c.preedit = ""
    handled = c.type(HK4G4)
    check("NotReady + PASSWORD: hk4g4 passes through key by key (handled=False)",
          handled == [False] * 5 and c.preedit == "" and c.commits == [],
          repr((handled, c.preedit, c.commits)))
    loaded = wait_for(lambda: bool(_ready_ms_from_stderr(stderr_path, restarted=0)), 15)
    pump(0.5)
    check("NotReady + PASSWORD: zero replay after models finish loading",
          loaded and c.commits == [] and c.preedit == "",
          repr((loaded, c.commits, c.preedit)))
    c.content(0, 0)
    got = hk4g4_commit(c)
    check("NotReady + PASSWORD: normal typing works after leaving password field", got == "測試", repr(got))
    return 0 if failures == 0 else 1


def notready_sigkill_client():
    """Subprocess check (§3.2 item 5): delayed-load supervised SIGKILL buffers 'h' during NotReady and commits 測試."""
    daemon = int(os.environ["DAEMON_PID"])
    stderr_path = os.environ["NR_STDERR"]
    c = Client("bopomola-e2e-sigkill-delay")
    if not c.wait_ready(30):
        check("delayed SIGKILL: initial worker ready", False, "timeout")
        return 1
    got0 = hk4g4_commit(c)
    check("delayed SIGKILL: initial hk4g4 commits 測試", got0 == "測試", repr(got0))
    sups = children(daemon)
    workers = children(sups[0]) if len(sups) == 1 else []
    check("delayed SIGKILL: found supervisor and worker", len(sups) == 1 and len(workers) == 1, repr((sups, workers)))
    if len(sups) != 1 or len(workers) != 1:
        return 1
    sup, old_worker = sups[0], workers[0]
    c.commits.clear()
    c.preedit = ""
    t_kill = time.monotonic()
    os.kill(old_worker, signal.SIGKILL)
    new = wait_for(lambda: [w for w in children(sup) if w != old_worker], 5)
    check("delayed SIGKILL: new worker spawned within 5 s", len(new) == 1, repr(new))
    if len(new) != 1:
        return 1
    # Do NOT call wait_ready(): poll 'h' until reselect attaches the new engine while !engine::ready().
    # Dev-only BOPOMOLA_TEST_BUF_TTL_MS=15000 keeps this deterministic even when runner load exceeds 5 s.
    deadline = time.time() + 5
    h_handled = False
    t_first = None
    while time.time() < deadline:
        c.preedit = ""
        t_first = time.monotonic()
        if c.press("h"):
            h_handled = True
            break
        time.sleep(0.02)
    check("delayed SIGKILL: 'h' buffered during NotReady (handled=True, preedit=='')",
          h_handled and c.preedit == "", repr((h_handled, c.preedit)))
    # Immediately type the remaining k4g4 + Return (continuing the buffered 'h').
    rest_handled = c.type("k4g4")
    ret_handled = c.press("Return")
    check("delayed SIGKILL: remaining k4g4 + Return handled",
          rest_handled == [True] * 4 and ret_handled is True, repr((rest_handled, ret_handled)))
    replayed = wait_for(lambda: c.commits == ["測試"] and bool(_ready_ms_from_stderr(stderr_path, restarted=1)), 20)
    _note_ttl_gap("delayed SIGKILL", t_first, time.monotonic())
    elapsed_s = time.monotonic() - t_kill
    ready_ms = _ready_ms_from_stderr(stderr_path, restarted=1)
    check("delayed SIGKILL: commits 測試 after restarted worker loads (elapsed >= 0.3 s)",
          replayed and bool(ready_ms) and elapsed_s >= 0.3,
          repr((replayed, c.commits, ready_ms, round(elapsed_s, 3))))
    return 0 if failures == 0 else 1


def notready_buf_steps():
    """LINUX-M6-ISSUE-348 (§3.2 items 1-5): NotReady buffering, PasswordOrPin gate, invalidation,
    direct D-Bus 20-object ReplayRegistry cap + Service::destroy race, and delayed supervised SIGKILL."""
    engine_bin = os.environ.get("ENGINE")
    tmp_root = os.environ["T"]
    if not engine_bin:
        check("ENGINE exported by e2e.sh for NotReady buffer tests", False)
        return

    def mk_dirs(tag):
        base = os.path.join(tmp_root, tag)
        run_d = os.path.join(base, "r")
        data_d = os.path.join(base, "d")
        cfg_d = os.path.join(base, "c")
        for d in (base, run_d, data_d, cfg_d):
            os.makedirs(d, mode=0o700, exist_ok=True)
            os.chmod(d, 0o700)
        bus = os.path.join(base, "i.sock")
        err = os.path.join(base, "err.log")
        return run_d, data_d, cfg_d, bus, f"unix:path={bus}", err

    def wait_sock(path, limit=10.0):
        deadline = time.time() + limit
        while not os.path.exists(path) and time.time() < deadline:
            time.sleep(0.05)
        return os.path.exists(path)

    # 1. NotReady buffering & async replay (BOPOMOLA_TEST_LOAD_DELAY_MS=300; dev-only TTL override).
    run_d, data_d, cfg_d, bus, addr, err = mk_dirs("nr1")
    d_env = dict(
        os.environ,
        IBUS_ADDRESS=addr,
        XDG_RUNTIME_DIR=run_d,
        XDG_DATA_HOME=data_d,
        XDG_CONFIG_HOME=cfg_d,
        BOPOMOLA_TEST_LOAD_DELAY_MS="300",
        BOPOMOLA_TEST_BUF_TTL_MS=NOTREADY_TEST_TTL_MS,
    )
    daemon = None
    try:
        with open(err, "wb") as errf:
            daemon = subprocess.Popen(
                ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", "--verbose", f"--address={addr}"],
                env=d_env, stdout=subprocess.DEVNULL, stderr=errf,
            )
        if not wait_sock(bus):
            check("nr1 daemon started", False, bus)
        else:
            t_spawn = time.monotonic()
            rc = subprocess.run([sys.executable, os.path.abspath(__file__), "--notready-replay"], env=d_env, timeout=60).returncode
            elapsed_s = time.monotonic() - t_spawn
            daemon.terminate()
            daemon.wait(timeout=5)
            ready_ms = _ready_ms_from_stderr(err, restarted=0)
            check("NotReady buffering & async replay subprocess passed with elapsed >= 0.3 s and R2 clean",
                  rc == 0 and bool(ready_ms) and elapsed_s >= 0.3 and not _stderr_has_typed_text(err),
                  repr((rc, ready_ms, round(elapsed_s, 3), _stderr_has_typed_text(err))))
    finally:
        if daemon is not None and daemon.poll() is None:
            daemon.kill()
            daemon.wait()

    # 2. NotReady + PasswordOrPin gate (BOPOMOLA_TEST_LOAD_DELAY_MS=2500; keys pass through, nothing is buffered, no TTL gap).
    run_d, data_d, cfg_d, bus, addr, err = mk_dirs("nr2")
    d_env = dict(
        os.environ,
        IBUS_ADDRESS=addr,
        XDG_RUNTIME_DIR=run_d,
        XDG_DATA_HOME=data_d,
        XDG_CONFIG_HOME=cfg_d,
        BOPOMOLA_TEST_LOAD_DELAY_MS="2500",
        NR_STDERR=err,
    )
    daemon = None
    try:
        with open(err, "wb") as errf:
            daemon = subprocess.Popen(
                ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", "--verbose", f"--address={addr}"],
                env=d_env, stdout=subprocess.DEVNULL, stderr=errf,
            )
        if not wait_sock(bus):
            check("nr2 daemon started", False, bus)
        else:
            rc = subprocess.run([sys.executable, os.path.abspath(__file__), "--notready-password"], env=d_env, timeout=60).returncode
            daemon.terminate()
            daemon.wait(timeout=5)
            check("NotReady + PasswordOrPin subprocess passed with R2 clean",
                  rc == 0 and not _stderr_has_typed_text(err), repr((rc, _stderr_has_typed_text(err))))
    finally:
        if daemon is not None and daemon.poll() is None:
            daemon.kill()
            daemon.wait()

    # Helper for direct Gio.DBusConnection tests (items 3 & 4).
    def dbus_press(conn, path, key, state=0):
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, plain, _ = KEYS[key]
            sym = plain
        handled = conn.call_sync(
            "org.freedesktop.IBus.Bopomola", path, "org.freedesktop.IBus.Engine", "ProcessKeyEvent",
            GLib.Variant("(uuu)", (sym, code, state)), GLib.VariantType("(b)"),
            Gio.DBusCallFlags.NONE, 2000, None,
        ).unpack()[0]
        conn.call_sync(
            "org.freedesktop.IBus.Bopomola", path, "org.freedesktop.IBus.Engine", "ProcessKeyEvent",
            GLib.Variant("(uuu)", (sym, code, state | RELEASE)), GLib.VariantType("(b)"),
            Gio.DBusCallFlags.NONE, 2000, None,
        )
        return handled

    def dbus_raw_press(conn, path, sym, code, state):
        return conn.call_sync(
            "org.freedesktop.IBus.Bopomola", path, "org.freedesktop.IBus.Engine", "ProcessKeyEvent",
            GLib.Variant("(uuu)", (sym, code, state)), GLib.VariantType("(b)"),
            Gio.DBusCallFlags.NONE, 2000, None,
        ).unpack()[0]

    def dbus_call_empty(conn, path, iface, method):
        conn.call_sync(
            "org.freedesktop.IBus.Bopomola", path, iface, method,
            None, None, Gio.DBusCallFlags.NONE, 2000, None,
        )

    # 3. NotReady invalidation (SEC-05): FocusOut / Enable / SetContentType / Ctrl+c / Ctrl+Alt+G / bare Alt_L
    # tested independently on 6 separate engine objects + 1 positive control object; an 8th gets two compositions in one replay.
    run_d, data_d, cfg_d, bus, addr, err = mk_dirs("nr3")
    w_env = dict(
        os.environ,
        IBUS_ADDRESS=addr,
        XDG_RUNTIME_DIR=run_d,
        XDG_DATA_HOME=data_d,
        XDG_CONFIG_HOME=cfg_d,
        BOPOMOLA_TEST_LOAD_DELAY_MS="1000",
        BOPOMOLA_TEST_BUF_TTL_MS=NOTREADY_TEST_TTL_MS,
    )
    daemon = worker = conn = None
    try:
        daemon = subprocess.Popen(
            ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", f"--address={addr}"],
            env=dict(os.environ, IBUS_ADDRESS=addr, XDG_RUNTIME_DIR=run_d),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        assert wait_sock(bus), "nr3 daemon socket missing"
        t_spawn = time.monotonic()
        with open(err, "wb") as errf:
            worker = subprocess.Popen([engine_bin, "--ibus-worker"], env=w_env, stdout=subprocess.DEVNULL, stderr=errf)
        conn = Gio.DBusConnection.new_for_address_sync(
            addr,
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None, None,
        )
        joined = _wait_bus_name(conn, "org.freedesktop.IBus.Bopomola", 5.0)
        sig_log = {}
        commits_by_path = {}

        def on_sig_inv(_conn, _sender, path, _iface, member, params, *_):
            sig_log.setdefault(path, []).append(member)
            if member == "CommitText":
                txt = _unpack_ibus_text(params)
                if txt is not None:
                    commits_by_path.setdefault(path, []).append(txt)

        for member in ("CommitText", "UpdatePreeditText", "UpdateLookupTable", "HidePreeditText", "HideLookupTable"):
            conn.signal_subscribe(None, "org.freedesktop.IBus.Engine", member, None, None, Gio.DBusSignalFlags.NONE, on_sig_inv)

        paths = []
        for _ in range(8):
            p = conn.call_sync(
                "org.freedesktop.IBus.Bopomola", "/org/freedesktop/IBus/Factory",
                "org.freedesktop.IBus.Factory", "CreateEngine",
                GLib.Variant("(s)", ("bopomola",)), GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE, 2000, None,
            ).unpack()[0]
            paths.append(p)
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Engine", "FocusIn")
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Engine", "Enable")

        # Buffer hk4 on objects 0..5, then apply each distinct invalidation trigger independently.
        buf_ok = []
        for p in paths[:6]:
            buf_ok.append([dbus_press(conn, p, k) for k in "hk4"])
        dbus_call_empty(conn, paths[0], "org.freedesktop.IBus.Engine", "FocusOut")
        dbus_call_empty(conn, paths[1], "org.freedesktop.IBus.Engine", "Enable")
        conn.call_sync(
            "org.freedesktop.IBus.Bopomola", paths[2], "org.freedesktop.DBus.Properties", "Set",
            GLib.Variant("(ssv)", ("org.freedesktop.IBus.Engine", "ContentType", GLib.Variant("(uu)", (0, 2048)))),
            None, Gio.DBusCallFlags.NONE, 2000, None,
        )
        inv_ctrl_c = dbus_press(conn, paths[3], "c", state=CTRL)
        inv_ctrl_alt_g = dbus_press(conn, paths[4], "g", state=CTRL | ALT)
        inv_alt_l = dbus_raw_press(conn, paths[5], 0xFFE9, 56, 0)
        pump(0.05)
        for p in paths[:6]:
            sig_log[p] = []
            commits_by_path[p] = []

        # Positive control (object 6): hk4g4 + Return without invalidation.
        t_first = time.monotonic()
        ctrl_handled = [dbus_press(conn, paths[6], k) for k in list(HK4G4) + ["Return"]]
        # Two Enters in one replay (object 7).
        twice_handled = [dbus_press(conn, paths[7], k) for k in (list(HK4G4) + ["Return"]) * 2]

        ctrl_committed = wait_for(lambda: commits_by_path.get(paths[6]) == ["測試"], 20)
        _note_ttl_gap("NotReady invalidation control", t_first, time.monotonic(), int(NOTREADY_TEST_TTL_MS))
        elapsed_s = time.monotonic() - t_spawn
        wait_for(lambda: commits_by_path.get(paths[7]), 5)
        pump(0.5)
        leaked = {i: sig_log.get(paths[i], []) for i in range(6) if sig_log.get(paths[i])}
        ready_ms = _ready_ms_from_stderr(err, restarted=0)
        check("NotReady invalidation (FocusOut/Enable/SetContentType/Ctrl+c/Ctrl+Alt+G/bare Alt_L): zero replay while positive control commits 測試",
              joined and all(b == [True, True, True] for b in buf_ok)
              and inv_ctrl_c is False and inv_ctrl_alt_g is False and inv_alt_l is False
              and ctrl_handled == [True] * 6 and ctrl_committed and not leaked
              and bool(ready_ms) and elapsed_s >= 1.0 and not _stderr_has_typed_text(err),
              repr((joined, buf_ok, inv_ctrl_c, inv_ctrl_alt_g, inv_alt_l, ctrl_handled, ctrl_committed, leaked, ready_ms, round(elapsed_s, 3))))

        # docs/spec/linux.md §4: one replay, one CommitText; under text-input-v3 a second one may replace the first.
        check("NotReady replay of hk4g4 Return hk4g4 Return: exactly one CommitText with both texts",
              twice_handled == [True] * 12 and commits_by_path.get(paths[7]) == ["測試測試"], repr((twice_handled, commits_by_path.get(paths[7]))))

        # The models are loaded now: each event ends the composition in the core (docs/spec/privacy.md §5.2), so what is typed next does not follow it.
        p = paths[6]
        for event in ("FocusOut", "Disable", "Reset"):
            typed = [dbus_press(conn, p, k) for k in "hk4"]
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Engine", event)
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Engine", "FocusIn")
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Engine", "Enable")
            pump(0.05)
            commits_by_path[p] = []
            for k in ["g", "4", "Return"]:
                dbus_press(conn, p, k)
            wait_for(lambda: commits_by_path.get(p), 5)
            got = "".join(commits_by_path.get(p, []))
            check(f"{event} mid-composition drops the core's composition", typed == [True] * 3 and len(got) == 1, repr((typed, got)))
    finally:
        if conn is not None:
            try:
                conn.close_sync(None)
            except Exception:
                pass
        for p in (worker, daemon):
            if p is not None and p.poll() is None:
                p.kill()
                p.wait()

    # 4. Direct D-Bus 20-object ReplayRegistry cap (16) & Service::destroy race (SEC-01, SEC-02).
    run_d, data_d, cfg_d, bus, addr, err = mk_dirs("nr4")
    w_env = dict(
        os.environ,
        IBUS_ADDRESS=addr,
        XDG_RUNTIME_DIR=run_d,
        XDG_DATA_HOME=data_d,
        XDG_CONFIG_HOME=cfg_d,
        BOPOMOLA_TEST_LOAD_DELAY_MS="1000",
        BOPOMOLA_TEST_BUF_TTL_MS=NOTREADY_TEST_TTL_MS,
    )
    daemon = worker = conn = None
    try:
        daemon = subprocess.Popen(
            ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", f"--address={addr}"],
            env=dict(os.environ, IBUS_ADDRESS=addr, XDG_RUNTIME_DIR=run_d),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        assert wait_sock(bus), "nr4 daemon socket missing"
        t_spawn = time.monotonic()
        with open(err, "wb") as errf:
            worker = subprocess.Popen([engine_bin, "--ibus-worker"], env=w_env, stdout=subprocess.DEVNULL, stderr=errf)
        conn = Gio.DBusConnection.new_for_address_sync(
            addr,
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None, None,
        )
        joined = _wait_bus_name(conn, "org.freedesktop.IBus.Bopomola", 5.0)
        all_sigs = {}
        commits_by_path = {}
        commit_order = []
        destroyed_paths = set()
        post_destroy_sigs = {}

        def on_sig_20(_conn, _sender, path, _iface, member, params, *_):
            all_sigs.setdefault(path, []).append(member)
            if path in destroyed_paths:
                post_destroy_sigs.setdefault(path, []).append(member)
            if member == "CommitText":
                txt = _unpack_ibus_text(params)
                if txt is not None:
                    commits_by_path.setdefault(path, []).append(txt)
                    commit_order.append(path)

        for member in ("CommitText", "UpdatePreeditText", "UpdateLookupTable", "HidePreeditText", "HideLookupTable"):
            conn.signal_subscribe(None, "org.freedesktop.IBus.Engine", member, None, None, Gio.DBusSignalFlags.NONE, on_sig_20)

        paths = []
        for _ in range(20):
            p = conn.call_sync(
                "org.freedesktop.IBus.Bopomola", "/org/freedesktop/IBus/Factory",
                "org.freedesktop.IBus.Factory", "CreateEngine",
                GLib.Variant("(s)", ("bopomola",)), GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE, 2000, None,
            ).unpack()[0]
            paths.append(p)

        t_first = time.monotonic()
        handled_matrix = []
        for p in paths:
            handled_matrix.append([dbus_press(conn, p, k) for k in list(HK4G4) + ["Return"]])

        # Destroy objects 1..4 (indices 0..3) before models finish loading.
        for p in paths[:4]:
            dbus_call_empty(conn, p, "org.freedesktop.IBus.Service", "Destroy")
            destroyed_paths.add(p)

        surviving = paths[4:16]
        all_replayed = wait_for(lambda: all(commits_by_path.get(p) == ["測試"] for p in surviving), 20)
        _note_ttl_gap("direct D-Bus sequential drain", t_first, time.monotonic(), int(NOTREADY_TEST_TTL_MS))
        elapsed_s = time.monotonic() - t_spawn
        pump(0.5)

        cap_1_16_ok = all(row == [True] * 6 for row in handled_matrix[:16])
        cap_17_20_full = all(row == [False] * 6 for row in handled_matrix[16:])
        destroyed_clean = all(not post_destroy_sigs.get(p) for p in paths[:4])
        overflow_clean = all(not commits_by_path.get(p) and not all_sigs.get(p) for p in paths[16:])
        order_ok = commit_order == surviving
        alive = worker.poll() is None
        ready_ms = _ready_ms_from_stderr(err, restarted=0)

        check("direct D-Bus 20-object cap: objects 1-16 buffered (True) and 17-20 hit Full (False)",
              joined and cap_1_16_ok and cap_17_20_full,
              repr((joined, handled_matrix[:2], handled_matrix[15:18])))
        check("direct D-Bus Service::destroy: destroyed objects 1-4 emit zero post-Destroy signals",
              destroyed_clean, repr(post_destroy_sigs))
        check("direct D-Bus sequential drain: surviving objects 5-16 commit 測試 in order, 17-20 silent, worker alive",
              all_replayed and order_ok and overflow_clean and alive and bool(ready_ms) and elapsed_s >= 1.0 and not _stderr_has_typed_text(err),
              repr((all_replayed, order_ok, commit_order, {p: commits_by_path.get(p) for p in surviving}, overflow_clean, alive, ready_ms, round(elapsed_s, 3))))
    finally:
        if conn is not None:
            try:
                conn.close_sync(None)
            except Exception:
                pass
        for p in (worker, daemon):
            if p is not None and p.poll() is None:
                p.kill()
                p.wait()

    # 5. Dedicated delayed-load supervised SIGKILL test (BOPOMOLA_TEST_LOAD_DELAY_MS=300, SEC-08).
    run_d, data_d, cfg_d, bus, addr, err = mk_dirs("nr5")
    d_env = dict(
        os.environ,
        IBUS_ADDRESS=addr,
        XDG_RUNTIME_DIR=run_d,
        XDG_DATA_HOME=data_d,
        XDG_CONFIG_HOME=cfg_d,
        BOPOMOLA_TEST_LOAD_DELAY_MS="300",
        BOPOMOLA_TEST_BUF_TTL_MS=NOTREADY_TEST_TTL_MS,
        NR_STDERR=err,
    )
    daemon = None
    try:
        with open(err, "wb") as errf:
            daemon = subprocess.Popen(
                ["ibus-daemon", "--single", "--panel=disable", "--config=disable", "--cache=none", "--verbose", f"--address={addr}"],
                env=d_env, stdout=subprocess.DEVNULL, stderr=errf,
            )
        if not wait_sock(bus):
            check("nr5 daemon started", False, bus)
        else:
            c_env = dict(d_env, DAEMON_PID=str(daemon.pid))
            rc = subprocess.run([sys.executable, os.path.abspath(__file__), "--notready-sigkill"], env=c_env, timeout=90).returncode
            daemon.terminate()
            daemon.wait(timeout=5)
            check("delayed-load supervised SIGKILL subprocess passed with R2 clean",
                  rc == 0 and not _stderr_has_typed_text(err), repr((rc, _stderr_has_typed_text(err))))
    finally:
        if daemon is not None and daemon.poll() is None:
            daemon.kill()
            daemon.wait()


def main():
    IBus.init()
    if "--second" in sys.argv:
        return second_engine()
    if "--busy-check" in sys.argv:
        return busy_check()
    if "--installed" in sys.argv:
        return installed()
    if "--notready-replay" in sys.argv:
        return notready_replay_client()
    if "--notready-password" in sys.argv:
        return notready_password_client()
    if "--notready-sigkill" in sys.argv:
        return notready_sigkill_client()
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
    write_settings("KeyScheme=0\nCandidateVertical=0\n")
    t0 = time.time()
    while time.time() - t0 < 15 and not wait_register(n_reg, lambda r: "'InputMode'" in r and "'FullWidth'" not in r, limit=0.6):
        pump(0.2)
    check("KeyScheme=0 registers InputMode without FullWidth",
          wait_register(n_reg, lambda r: "'InputMode'" in r and "'FullWidth'" not in r, limit=1),
          repr(c.mode_registers[n_reg:]))
    n_reg = len(c.mode_registers)
    write_settings("KeyScheme=1\nCandidateVertical=0\n")
    t0 = time.time()
    while time.time() - t0 < 15 and shift_comma(c) != PASSED_THROUGH:
        pump(0.5)
    check("hot reload to KeyScheme=1 within 15 s: Shift+, passes through", time.time() - t0 < 15)
    check("KeyScheme=1 registers both InputMode and FullWidth",
          wait_register(n_reg, lambda r: "'InputMode'" in r and "'FullWidth'" in r),
          repr(c.mode_registers[n_reg:]))
    n_reg = len(c.mode_registers)
    write_settings("KeyScheme=2\n")  # back to the Linux default key scheme (LINUX-C8); an empty file would keep the current settings
    t0 = time.time()
    while time.time() - t0 < 15 and shift_comma(c) != "，":
        pump(0.5)
    check("hot reload back to the default key scheme within 15 s", time.time() - t0 < 15)
    check("KeyScheme=2 keeps both InputMode and FullWidth",
          all("'FullWidth'" in r for r in c.mode_registers[n_reg:]),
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
    stale_click_steps(IBus.get_address())
    cjk_spacing_steps(c)
    space_and_ctrl_punct_steps(c)
    expanded_labels_steps(c)
    expanded_labels_steps(c, vertical=True)
    selection_keys_steps(c)
    simplified_output_steps(c)
    shift_enter_commit_only_steps(c)
    symbol_menu_steps(c)
    marking_steps(c)
    row_wake_steps(c)
    ibus_ctrl_socket_steps(c)
    notready_buf_steps()

    # Restart: kill -KILL the worker; a new one within 3 s; typing again within 15 s.
    killed_at = time.time()
    os.kill(worker, signal.SIGKILL)
    new = wait_for(lambda: [w for w in children(sup) if w != worker], 3)
    check("a new worker within 3 s", len(new) == 1, repr(new))
    if len(new) != 1:
        return 1
    worker = new[0]
    t0 = time.time()
    back = c.wait_ready(15)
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
