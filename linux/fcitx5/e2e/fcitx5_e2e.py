"""Headless fcitx5 E2E for the 善解 addon (LINUX-C5 §2.3 item 2, §3; docs/spec/linux.md §7.8).

Run by e2e.sh inside a private dbus-run-session with a private fcitx5 (dbus, dbusfrontend, bopomola only). The test is an
input method client over D-Bus (org.fcitx.Fcitx.InputMethod1.CreateInputContext, org.fcitx.Fcitx.InputContext1). Checks:
  - no engine yet: the first key passes through within 500 ms and starts the engine; no zombie under fcitx5;
  - hk4g4 Enter commits 測試; Down then 2 then Enter commits the second candidate (and writes learning.tsv);
  - each of the 19 everyday full-width marks commits through its path;
  - Password: every key passes through; Password mid-composition clears it without committing;
  - Sensitive: types and picks without touching learning.tsv;
  - the engine killed before a key: the key passes through, fcitx5 lives, typing comes back;
  - the engine stopped (SIGSTOP): every key returns within 500 ms (+ bus slack) and fcitx5 keeps answering; after SIGCONT
    typing comes back.
Prints one PASS/FAIL/SKIP line per check, exits 1 on any failure. Signals go only to the engine PIDs this test reads from
/proc (processes whose executable is the engine this run built), never by name.
"""
import os
import signal
import sys
import time

from gi.repository import Gio, GLib

ENGINE = os.environ["ENGINE"]
FCITX_PID = int(os.environ["FCITX_PID"])
DATA = os.path.join(os.environ["XDG_DATA_HOME"], "bopomola")
LEARN_FILE = os.path.join(DATA, "learning", "learning.tsv")

NAME = "org.fcitx.Fcitx5"
IM_PATH = "/org/freedesktop/portal/inputmethod"
IM_IFACE = "org.fcitx.Fcitx.InputMethod1"
IC_IFACE = "org.fcitx.Fcitx.InputContext1"

# fcitx5 CapabilityFlag bits (fcitx-utils/capabilityflags.h).
CAP_PREEDIT = 1 << 1
CAP_PASSWORD = 1 << 3
CAP_FORMATTED_PREEDIT = 1 << 4
CAP_SENSITIVE = 1 << 36
CAP_CLIENT_SIDE_PANEL = 1 << 39
BASE_CAPS = CAP_PREEDIT | CAP_FORMATTED_PREEDIT | CAP_CLIENT_SIDE_PANEL
SHIFT = 1

ROWS = [("1234567890-=", 2, "!@#$%^&*()_+"), ("qwertyuiop[]", 16, "QWERTYUIOP{}"), ("asdfghjkl;'`", 30, 'ASDFGHJKL:"~'), ("zxcvbnm,./", 44, "ZXCVBNM<>?")]
KEYS = {}
for plain, first, shifted in ROWS:
    for i, c in enumerate(plain):
        KEYS[c] = (first + i, ord(c), ord(shifted[i]))
SPECIAL = {"Return": (28, 0xFF0D), "Down": (108, 0xFF54), "Escape": (1, 0xFF1B)}

failures = 0


def check(name, ok, detail=""):
    global failures
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else " " + detail), flush=True)
    failures += 0 if ok else 1


def pump(seconds=0.05):
    end = time.time() + seconds
    ctx = GLib.MainContext.default()
    while time.time() < end:
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.005)


BUS = Gio.bus_get_sync(Gio.BusType.SESSION, None)


def call(path, iface, method, params=None, reply=None, timeout=5000):
    return BUS.call_sync(NAME, path, iface, method, params, GLib.VariantType(reply) if reply else None, Gio.DBusCallFlags.NONE, timeout, None)


def wait_for_fcitx(limit=30):
    deadline = time.time() + limit
    while time.time() < deadline:
        r = BUS.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                          GLib.Variant("(s)", (NAME,)), GLib.VariantType("(b)"), Gio.DBusCallFlags.NONE, 2000, None)
        if r.unpack()[0]:
            return True
        time.sleep(0.1)
    return False


class Client:
    def __init__(self, program):
        r = call(IM_PATH, IM_IFACE, "CreateInputContext", GLib.Variant("(a(ss))", ([("program", program), ("display", "x11:")],)), "(oay)")
        self.path = r.unpack()[0]
        self.commits = []
        self.preedit = ""
        self.cands = []
        BUS.signal_subscribe(None, IC_IFACE, None, self.path, None, Gio.DBusSignalFlags.NONE, self._signal)
        self.caps(0)
        call(self.path, IC_IFACE, "FocusIn")
        pump(0.2)

    def _signal(self, _conn, _sender, _path, _iface, member, params):
        v = params.unpack()
        if member == "CommitString":
            self.commits.append(v[0])
        elif member == "UpdateFormattedPreedit":
            self.preedit = "".join(s for s, _ in v[0])
        elif member == "UpdateClientSideUI":
            # The candidates are the one a(ss) argument (label, text).
            lists = [x for x in v if isinstance(x, list) and x and isinstance(x[0], tuple) and isinstance(x[0][1], str)]
            self.cands = [t for _, t in lists[0]] if lists else []

    def caps(self, extra):
        call(self.path, IC_IFACE, "SetCapability", GLib.Variant("(t)", (BASE_CAPS | extra,)))
        pump(0.1)

    def press(self, key, shift=False):
        """(handled, seconds the D-Bus call took) of one key press (the release follows)."""
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, plain, shifted = KEYS[key]
            sym = shifted if shift else plain
        state = SHIFT if shift else 0
        t0 = time.time()
        handled = call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, state, False, 0)), "(b)").unpack()[0]
        took = time.time() - t0
        call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, state, True, 0)), "(b)")
        pump()
        return handled, took

    def type(self, keys):
        return [self.press(k)[0] for k in keys]

    def wait_ready(self, limit=90):
        deadline = time.time() + limit
        while not self.press("h")[0]:
            if time.time() > deadline:
                return False
            pump(0.2)
        self.press("Escape")
        self.commits.clear()
        return True

    def pick_second(self, keys):
        self.commits.clear()
        self.type(keys)
        self.press("Down")
        shown = list(self.cands)
        if len(shown) >= 2:
            self.press("2")
        self.press("Return")
        got = "".join(self.commits)
        self.press("Escape")
        self.commits.clear()
        return shown, got


def engines():
    """PIDs of running processes started as this run's `<engine> --socket` (the argv the addon's spawn passes).

    Read from /proc/<pid>/cmdline, not /proc/<pid>/exe: the socket entry makes itself not dumpable (PR_SET_DUMPABLE 0), and
    the kernel then refuses readlink of its exe to another process of the same user, so an exe match never finds it."""
    want = ENGINE.encode() + b"\0--socket\0"
    out = []
    for n in os.listdir("/proc"):
        if n.isdigit():
            try:
                with open(f"/proc/{n}/cmdline", "rb") as f:
                    if f.read() == want:
                        out.append(int(n))
            except OSError:
                pass
    return out


def zombies_of(pid):
    out = []
    for n in os.listdir("/proc"):
        if not n.isdigit():
            continue
        try:
            with open(f"/proc/{n}/stat") as f:
                st = f.read()
        except OSError:
            continue
        fields = st[st.rfind(")") + 2:].split()
        if int(fields[1]) == pid and fields[0] == "Z":
            out.append(int(n))
    return out


def snapshot(path):
    try:
        with open(path, "rb") as f:
            return f.read(), os.stat(path).st_mtime_ns
    except FileNotFoundError:
        return None


def alive():
    """fcitx5 answers a D-Bus call within 2 s (any answer, an error reply included; a timeout or a vanished name is not)."""
    try:
        call(IM_PATH, "org.freedesktop.DBus.Peer", "Ping", timeout=2000)
        return True
    except GLib.Error as e:
        return not any(w in str(e) for w in ("Timeout", "NoReply", "ServiceUnknown", "NameHasNoOwner", "Disconnected"))


def main():
    if not wait_for_fcitx():
        print("FAIL fcitx5 never took its bus name")
        return 1
    c = Client("kate")
    check("no engine before the first key", engines() == [], repr(engines()))
    handled, took = c.press("h")
    check("engine absent: the first key passes through within 500 ms", not handled and took < 0.6, f"{handled} {took:.3f}s")
    found = []
    deadline = time.time() + 5
    while not found and time.time() < deadline:
        found = engines()
        pump(0.1)
    check("engine absent: the first key starts the engine", bool(found))
    pump(2.5)
    check("no zombie left under fcitx5", zombies_of(FCITX_PID) == [], repr(zombies_of(FCITX_PID)))
    if not c.wait_ready():
        print("FAIL the engine never handled a key within 90 s")
        return 1

    c.type("hk4g4")
    c.press("Return")
    check("hk4g4 Enter commits 測試", c.commits == ["測試"], repr(c.commits))
    c.commits.clear()

    # (mark, keys, down-index or None): LINUX-C8 (key scheme 2, punctuation layout 2); the index counts the typed mark as 1 (as in the IBus E2E).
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
            shown = list(c.cands)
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

    # Sensitive first (nothing learned yet), then Normal.
    before = snapshot(LEARN_FILE)
    c.caps(CAP_SENSITIVE)
    shown, got = c.pick_second("2u04sl3")
    check("Sensitive: Down 2 Enter commits the second candidate", len(shown) >= 2 and got == shown[1], repr((shown[:2], got)))
    check("Sensitive: learning.tsv untouched", snapshot(LEARN_FILE) == before)
    c.caps(0)
    shown, got = c.pick_second("su3cl3")
    check("Down then 2 then Enter commits the second candidate", len(shown) >= 2 and got == shown[1], repr((shown[:2], got)))
    check("a normal pick writes learning/learning.tsv", snapshot(LEARN_FILE) is not None)

    # Password: every key passes through; Password mid-composition clears it without committing.
    c.caps(CAP_PASSWORD)
    c.commits.clear()
    handled = c.type("hk4g4")
    check("Password: hk4g4 passes through key by key", handled == [False] * 5 and not c.commits, repr((handled, c.commits)))
    c.caps(0)
    c.commits.clear()
    c.type("hk4")
    had = c.preedit != ""
    c.caps(CAP_PASSWORD)
    check("Password mid-composition clears it without committing", had and c.preedit == "" and not c.commits, repr((had, c.preedit != "", c.commits)))
    c.caps(0)
    c.press("Escape")
    c.commits.clear()

    # The engine killed: the next key passes through and fcitx5 lives; then typing comes back.
    pids = engines()
    # Without an engine found, the kill and stop steps below would pass without touching anything.
    check("engine killed: an engine was found to kill", bool(pids), repr(pids))
    for p in pids:
        os.kill(p, signal.SIGTERM)
    deadline = time.time() + 5
    while engines() and time.time() < deadline:
        pump(0.1)
    handled, took = c.press("h")
    check("engine killed: the next key passes through within 500 ms", not handled and took < 0.6, f"{handled} {took:.3f}s")
    check("engine killed: fcitx5 is alive", alive() and os.path.exists(f"/proc/{FCITX_PID}"))
    check("engine killed: typing comes back", c.wait_ready(30))

    # The engine stopped: keys cost at most 500 ms each, fcitx5 keeps answering.
    pids = engines()
    check("engine stopped: an engine was found to stop", bool(pids), repr(pids))
    for p in pids:
        os.kill(p, signal.SIGSTOP)
    try:
        times = [c.press(k)[1] for k in "hk4"]
        check("engine stopped: every key returns within 500 ms", all(t < 0.6 for t in times), repr([round(t, 3) for t in times]))
        check("engine stopped: fcitx5 keeps answering", alive())
    finally:
        for p in pids:
            os.kill(p, signal.SIGCONT)
    c.press("Escape")
    check("engine resumed: typing comes back (after the 10 s breaker)", c.wait_ready(30))
    check("fcitx5 survived everything", os.path.exists(f"/proc/{FCITX_PID}") and alive())
    for p in engines():
        os.kill(p, signal.SIGTERM)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
