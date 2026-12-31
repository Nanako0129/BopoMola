"""Headless fcitx5 E2E for the 善解 addon (LINUX-C5 §2.3 item 2, §3; docs/spec/linux.md §7.8).

Run by e2e.sh inside a private dbus-run-session with a private fcitx5 (dbus, dbusfrontend, bopomola only). The test is an
input method client over D-Bus (org.fcitx.Fcitx.InputMethod1.CreateInputContext, org.fcitx.Fcitx.InputContext1). Checks:
  - no engine yet: the first key passes through within 500 ms and starts the engine; no zombie under fcitx5;
  - hk4g4 Enter commits 測試; Down then 2 then Enter commits the second candidate (and writes learning.tsv);
  - each of the 19 everyday full-width marks commits through its path;
  - Password: every key passes through; Password mid-composition clears it without committing;
  - Sensitive: types and picks without touching learning.tsv;
  - switching to another input method commits what is on screen once, an unfinished syllable included; a field that becomes a
    password field gets nothing; leaving the field commits once;
  - a composition whose engine is gone and what the next key commits come as one commit;
  - the engine killed before a key: the key passes through, fcitx5 lives, typing comes back;
  - LINUX-WAKE-1: the median time from a key to its candidate row is under 20 ms, also after a reconnection (the poll timer alone
    needs at least 30); with the engine gone fcitx5 does not spin on the dead doorbell; reconnections leave no descriptor open;
  - without a doorbell the median is that of the 30 ms poll timer, under 80 ms (its accuracy is 1 ms, not the event loop's 250);
  - the engine stopped (SIGSTOP): every key returns within 500 ms (+ bus slack) and fcitx5 keeps answering; after SIGCONT
    typing comes back;
  - #402: what is typed while the engine is stopped for 1.25 s or 4 s comes out as if it had not been (only the first key waits);
    a context left meanwhile, or one that became a password field, gets none of it, nor does the one that is typed into next.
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
SETTINGS_CONF = os.path.join(os.environ["XDG_CONFIG_HOME"], "bopomola", "settings.conf")
# linux/engine/src/bell.rs, development builds: no connection gets a doorbell while this file is there.
NO_BELL = os.path.join(os.environ["XDG_RUNTIME_DIR"], "bopomola-test-no-bell")
FCITX_CONF = os.path.join(os.environ["XDG_CONFIG_HOME"], "fcitx5", "conf", "bopomola.conf")

NAME = "org.fcitx.Fcitx5"
IM_PATH = "/org/freedesktop/portal/inputmethod"
IM_IFACE = "org.fcitx.Fcitx.InputMethod1"
IC_IFACE = "org.fcitx.Fcitx.InputContext1"
CTRL_PATH = "/controller"
CTRL_IFACE = "org.fcitx.Fcitx.Controller1"

# fcitx5 CapabilityFlag bits (fcitx-utils/capabilityflags.h).
CAP_PREEDIT = 1 << 1
CAP_PASSWORD = 1 << 3
CAP_FORMATTED_PREEDIT = 1 << 4
CAP_SENSITIVE = 1 << 36
CAP_CLIENT_SIDE_PANEL = 1 << 39
BASE_CAPS = CAP_PREEDIT | CAP_FORMATTED_PREEDIT | CAP_CLIENT_SIDE_PANEL
SHIFT = 1
CTRL = 1 << 2
ALT = 1 << 3
REPEAT = 1 << 31

ROWS = [("1234567890-=", 2, "!@#$%^&*()_+"), ("qwertyuiop[]", 16, "QWERTYUIOP{}"), ("asdfghjkl;'`", 30, 'ASDFGHJKL:"~'), ("zxcvbnm,./", 44, "ZXCVBNM<>?")]
KEYS = {}
for plain, first, shifted in ROWS:
    for i, c in enumerate(plain):
        KEYS[c] = (first + i, ord(c), ord(shifted[i]))
SPECIAL = {"Return": (28, 0xFF0D), "KP_Enter": (96, 0xFF8D), "Down": (108, 0xFF54), "Escape": (1, 0xFF1B), "Space": (57, 0x0020)}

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
        self.cand_labels = []
        # The preedit piece by piece, (text, format), in the app or in the panel, and the line under it.
        self.pieces = []
        self.panel_pieces = []
        self.aux = ""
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
            self.pieces = list(v[0])
        elif member == "UpdateClientSideUI":
            # The candidates are the one a(ss) argument (label, text).
            lists = [x for x in v if isinstance(x, list) and x and isinstance(x[0], tuple) and isinstance(x[0][1], str)]
            self.cands = [t for _, t in lists[0]] if lists else []
            self.cand_labels = [lbl for lbl, _ in lists[0]] if lists else []
            # preedit, cursor, auxUp, auxDown, candidates, ...
            self.panel_pieces = list(v[0])
            self.aux = "".join(s for s, _ in v[3])

    def focus_in(self):
        call(self.path, IC_IFACE, "FocusIn")
        pump(0.15)

    def focus_out(self):
        call(self.path, IC_IFACE, "FocusOut")
        pump(0.05)

    def caps(self, extra):
        call(self.path, IC_IFACE, "SetCapability", GLib.Variant("(t)", (BASE_CAPS | extra,)))
        pump(0.1)

    def press(self, key, shift=False, ctrl=False, alt=False):
        """(handled, seconds the D-Bus call took) of one key press (the release follows)."""
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, plain, shifted = KEYS[key]
            sym = shifted if shift else plain
        state = (SHIFT if shift else 0) | (CTRL if ctrl else 0) | (ALT if alt else 0)
        t0 = time.time()
        handled = call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, state, False, 0)), "(b)").unpack()[0]
        took = time.time() - t0
        call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, state, True, 0)), "(b)")
        pump()
        return handled, took

    def raw_key(self, sym, code, state, release, when=0):
        """`when`: the time of the event in ms, on the clock of the app; 0: it does not say."""
        handled = call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, state, release, when)), "(b)").unpack()[0]
        pump()
        return handled

    def type(self, keys):
        return [self.press(k)[0] for k in keys]

    def shift_tap_right(self):
        """Lone right-Shift tap (keysym 0xFFE2, evdev KEY_RIGHTSHIFT 54 -> X keycode 62)."""
        call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (0xFFE2, 54 + 8, 0, False, 0)), "(b)")
        call(self.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (0xFFE2, 54 + 8, SHIFT, True, 0)), "(b)")
        pump(0.05)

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


def get_fcitx_config(uri):
    res = call(CTRL_PATH, CTRL_IFACE, "GetConfig", GLib.Variant("(s)", (uri,)))
    val, desc = res.unpack()
    return val, desc


def set_fcitx_config(uri, mapping):
    body = GLib.Variant("a{sv}", {k: GLib.Variant("s", v) for k, v in mapping.items()})
    call(CTRL_PATH, CTRL_IFACE, "SetConfig", GLib.Variant("(sv)", (uri, body)))


def switch_im(name):
    """Switches the context focused last to `name`; the input method it has then."""
    call(CTRL_PATH, CTRL_IFACE, "SetCurrentIM", GLib.Variant("(s)", (name,)))
    pump(0.2)
    return call(CTRL_PATH, CTRL_IFACE, "CurrentInputMethod", reply="(s)").unpack()[0]


def parse_conf(path):
    out = {}
    try:
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                k, v = line.split("=", 1)
                out[k.strip()] = v.strip()
    except FileNotFoundError:
        return None
    return out


def wait_conf(pred, limit=3.0):
    deadline = time.time() + limit
    last = None
    while time.time() < deadline:
        last = parse_conf(SETTINGS_CONF)
        if last is not None and pred(last):
            return True, last
        time.sleep(0.05)
    return False, last


def config_checks():
    """LINUX-W2-CLEAR-FCITX §4: verify dual-URI GetConfig/SetConfig (addon & inputmethod),
    direct SetConfig before GetConfig, partial RawConfig preservation, 2->1->2 round-trip,
    ExternalOption path, and absence of fcitx5/conf/bopomola.conf."""
    uris = ["fcitx://config/addon/bopomola", "fcitx://config/inputmethod/bopomola"]

    # 1. SetConfig BEFORE any GetConfig (partial RawConfig with only Prediction=False).
    set_fcitx_config(uris[1], {"Prediction": "False"})
    ok_disk, conf = wait_conf(lambda d: d.get("Prediction") == "0")
    check("SetConfig before GetConfig (inputmethod URI) writes Prediction=0 to settings.conf",
          ok_disk and "KeyScheme" not in (conf or {}), repr((ok_disk, conf)))

    # Both URIs reflect the change and preserve defaults of untouched keys.
    for uri in uris:
        val, desc = get_fcitx_config(uri)
        check(f"GetConfig ({uri}) returns expected quick settings and ExternalOption",
              isinstance(val, dict)
              and val.get("KeyScheme") == "Chewing"
              and val.get("Prediction") == "False"
              and val.get("Rerank") == "True"
              and val.get("CandidateVertical") == "True"
              and "/usr/libexec/bopomola/bopomola-settings" in repr(desc),
              repr((val, "/usr/libexec/bopomola/bopomola-settings" in repr(desc))))

    # 2. For BOTH URIs: partial RawConfig does not overwrite other keys, and SetConfig -> GetConfig -> SetConfig (2->1->2) round-trips.
    for uri in uris:
        set_fcitx_config(uri, {"Rerank": "False"})
        ok_p, conf_p = wait_conf(lambda d: d.get("Rerank") == "0" and d.get("Prediction") == "0")
        check(f"partial SetConfig ({uri}) updates Rerank=0 without overwriting Prediction=0",
              ok_p, repr(conf_p))

        # 2 -> 1
        set_fcitx_config(uri, {"KeyScheme": "Microsoft"})
        val1, _ = get_fcitx_config(uri)
        ok_1, conf_1 = wait_conf(lambda d: d.get("KeyScheme") == "1")
        check(f"SetConfig->GetConfig ({uri}) 2->1 updates KeyScheme=1",
              val1.get("KeyScheme") == "Microsoft" and ok_1, repr((val1, conf_1)))

        # 1 -> 2
        set_fcitx_config(uri, {"KeyScheme": "Chewing"})
        val2, _ = get_fcitx_config(uri)
        ok_2, conf_2 = wait_conf(lambda d: d.get("KeyScheme") == "2")
        check(f"SetConfig->GetConfig ({uri}) 1->2 restores KeyScheme=2",
              val2.get("KeyScheme") == "Chewing" and ok_2, repr((val2, conf_2)))

        # Restore Rerank=True and wait for it to reach disk before the external KeyScheme edit:
        # because `KeyScheme=2` was already renamed to disk above, `Rerank=True` runs in a strictly
        # subsequent batch on the single serial writer thread, proving the prior `KeyScheme=2` batch
        # has finished `fsync(dir_fd)` and cleared `in_flight[0]` while `last_sent_.key_scheme` stays 2.
        set_fcitx_config(uri, {"Rerank": "True"})
        ok_rr, conf_rr = wait_conf(lambda d: d.get("Rerank") == "1" and d.get("KeyScheme") == "2")
        check(f"barrier SetConfig ({uri}) restores Rerank=1 after KeyScheme=2", ok_rr, repr(conf_rr))

        # External atomic edit to KeyScheme=1 while cached last_sent_ is 2 and in_flight[0] is None:
        # partial SetConfig {KeyScheme: Chewing} must still refresh from disk and write KeyScheme=2.
        with open(SETTINGS_CONF, "r", encoding="utf-8") as f:
            cur_text = f.read()
        ext_tmp = SETTINGS_CONF + ".ext"
        with open(ext_tmp, "w", encoding="utf-8") as f:
            f.write(cur_text.replace("KeyScheme=2", "KeyScheme=1"))
        os.chmod(ext_tmp, 0o600)
        os.replace(ext_tmp, SETTINGS_CONF)
        set_fcitx_config(uri, {"KeyScheme": "Chewing"})
        ok_ext, conf_ext = wait_conf(lambda d: d.get("KeyScheme") == "2")
        check(f"partial SetConfig ({uri}) after external edit still writes KeyScheme=2",
              ok_ext, repr(conf_ext))

    # Broken content: the window shows the settings in use, and changing one keeps the others and what the window does not show.
    with open(SETTINGS_CONF, "r", encoding="utf-8") as f:
        saved = f.read()
    with open(SETTINGS_CONF, "w", encoding="utf-8") as f:
        f.write("KeyScheme=0\nPrediction=0\nLayout=2\n")
    get_fcitx_config(uris[0])
    with open(SETTINGS_CONF, "a", encoding="utf-8") as f:
        f.write("\0")
    before, _ = get_fcitx_config(uris[0])
    set_fcitx_config(uris[0], {"Rerank": "False"})
    ok_b, conf_b = wait_conf(lambda d: d == {"KeyScheme": "0", "Prediction": "0", "Layout": "2", "Rerank": "0"})
    after, _ = get_fcitx_config(uris[0])
    check("SetConfig over a settings.conf with broken content keeps the settings in use",
          ok_b and after == {**before, "Rerank": "False"} and before.get("KeyScheme") == "Mac" and before.get("Prediction") == "False",
          repr((conf_b, before, after)))
    os.remove(SETTINGS_CONF + ".invalid")
    with open(SETTINGS_CONF, "w", encoding="utf-8") as f:
        f.write(saved)

    # Restore Prediction=True so subsequent typing E2E runs with Linux defaults.
    set_fcitx_config(uris[0], {"Prediction": "True"})
    ok_rest, conf_rest = wait_conf(lambda d: d.get("Prediction") == "1" and d.get("Rerank") == "1" and d.get("KeyScheme") == "2")
    check("config restored to Linux defaults before typing checks", ok_rest, repr(conf_rest))
    check("fcitx5/conf/bopomola.conf does not exist", not os.path.exists(FCITX_CONF), FCITX_CONF)


class KimpanelMock:
    """Minimal mock of org.kde.impanel on the private session bus for testing fcitx5 StatusArea actions."""

    PROP_KEY = "/Fcitx/bopomola-fullwidth"
    SIMPLIFIED_KEY = "/Fcitx/bopomola-simplified"

    def __init__(self):
        self.props = {}
        self.raw_props = {}
        BUS.signal_subscribe(
            None,
            "org.kde.kimpanel.inputmethod",
            "RegisterProperties",
            "/kimpanel",
            None,
            Gio.DBusSignalFlags.NONE,
            self._on_register,
        )
        BUS.signal_subscribe(
            None,
            "org.kde.kimpanel.inputmethod",
            "UpdateProperty",
            "/kimpanel",
            None,
            Gio.DBusSignalFlags.NONE,
            self._on_update,
        )
        r = BUS.call_sync(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            GLib.Variant("(su)", ("org.kde.impanel", 0)),
            GLib.VariantType("(u)"),
            Gio.DBusCallFlags.NONE,
            2000,
            None,
        )
        if r.unpack()[0] not in (1, 4):
            raise RuntimeError(f"RequestName org.kde.impanel failed: {r.unpack()[0]}")
        self.panel_created()

    @staticmethod
    def _parse(entry):
        parts = entry.split(":", 4)
        return parts[0], (parts[1] if len(parts) > 1 else "")

    def _on_register(self, _conn, _sender, _path, _iface, _member, params):
        items = params.unpack()[0]
        new_props = {}
        new_raw = {}
        for item in items:
            key, label = self._parse(item)
            new_props[key] = label
            new_raw[key] = item
        self.props = new_props
        self.raw_props = new_raw

    def _on_update(self, _conn, _sender, _path, _iface, _member, params):
        item = params.unpack()[0]
        key, label = self._parse(item)
        self.props[key] = label
        self.raw_props[key] = item

    def panel_created(self):
        BUS.emit_signal(None, "/org/kde/impanel", "org.kde.impanel", "PanelCreated", None)
        pump(0.15)

    def trigger_key(self, prop_key):
        BUS.emit_signal(
            None,
            "/org/kde/impanel",
            "org.kde.impanel",
            "TriggerProperty",
            GLib.Variant("(s)", (prop_key,)),
        )
        # kimpanel defers TriggerProperty dispatch by ~30 ms; pump generously for the round-trip and UpdateProperty.
        pump(0.2)

    def trigger_full_width(self):
        self.trigger_key(self.PROP_KEY)

    def trigger_simplified(self):
        self.trigger_key(self.SIMPLIFIED_KEY)

    def label(self):
        return self.props.get(self.PROP_KEY)

    def simplified_label(self):
        return self.props.get(self.SIMPLIFIED_KEY)

    def wait_prop(self, prop_key, expected, limit=3.0):
        deadline = time.time() + limit
        while time.time() < deadline:
            if self.props.get(prop_key) == expected:
                return True
            pump(0.05)
        return self.props.get(prop_key) == expected

    def wait_label(self, expected, limit=3.0):
        return self.wait_prop(self.PROP_KEY, expected, limit)

    def wait_simplified_label(self, expected, limit=3.0):
        return self.wait_prop(self.SIMPLIFIED_KEY, expected, limit)


def full_width_checks(panel, c):
    """LINUX-W2-FCITX-FULLWIDTH §3.4: verify kimpanel FullWidth status action, Shift+Space,
    dual-context isolation, TriggerProperty toggle, Password/composing rejection, and KeyScheme hot-reload."""
    c.focus_in()
    panel.panel_created()
    check("FullWidth: default KeyScheme=2 registers 半", panel.wait_label("半"), repr(panel.props))

    # Shift+Space -> 全, Space commits full-width ideographic space U+3000.
    c.commits.clear()
    handled, _ = c.press("Space", shift=True)
    check("FullWidth: Shift+Space toggles to 全", handled and panel.wait_label("全"), repr((handled, panel.props)))
    c.commits.clear()
    handled_sp, _ = c.press("Space")
    check("FullWidth: Space commits U+3000 in full-width mode", handled_sp and c.commits == ["\u3000"], repr((handled_sp, c.commits)))
    c.commits.clear()

    # Dual-context isolation: a second context starts at 半 and does not inherit 全.
    # Headless fcitx5 has no X11/Wayland FocusGroup, so focus out `c` explicitly before focusing `c2`.
    c.focus_out()
    c2 = Client("kate")
    check("FullWidth: second context starts at 半", panel.wait_label("半"), repr(panel.props))
    c2.commits.clear()
    c2.press("Space")
    check("FullWidth: second context Space does not commit U+3000", "\u3000" not in "".join(c2.commits), repr(c2.commits))
    c2.focus_out()
    c.focus_in()
    check("FullWidth: returning focus to first context keeps 全", panel.wait_label("全"), repr(panel.props))

    # TriggerProperty toggles 全 -> 半 -> 全 (wait for panel label before pressing Space so checks are never racy/vacuous).
    panel.trigger_full_width()
    ok_half = panel.wait_label("半")
    c.commits.clear()
    c.press("Space")
    check("FullWidth: TriggerProperty toggles 全 -> 半",
          ok_half and "\u3000" not in "".join(c.commits),
          repr((ok_half, panel.props, c.commits)))
    panel.trigger_full_width()
    ok_full = panel.wait_label("全")
    c.commits.clear()
    handled_tp, _ = c.press("Space")
    check("FullWidth: TriggerProperty toggles 半 -> 全",
          ok_full and handled_tp and c.commits == ["\u3000"],
          repr((ok_full, panel.props, handled_tp, c.commits)))
    c.commits.clear()

    # CAP_PASSWORD rejects TriggerProperty toggle.
    # fcitx5 hides the IM status property while CAP_PASSWORD is active, so flush + pump before
    # clearing CAP_PASSWORD to ensure TriggerProperty ran under CAP_PASSWORD without flipping to 半.
    c.caps(CAP_PASSWORD)
    panel.trigger_full_width()
    BUS.flush_sync(None)
    alive()
    pump(0.35)
    pw_label = panel.label()
    c.caps(0)
    check("FullWidth: CAP_PASSWORD rejects TriggerProperty toggle",
          pw_label != "半" and panel.wait_label("全"),
          repr((pw_label, panel.props)))

    # Composing (h) rejects TriggerProperty toggle without disturbing preedit or committing.
    c.commits.clear()
    c.press("h")
    before_preedit = c.preedit
    c.commits.clear()
    panel.trigger_full_width()
    check("FullWidth: composing rejects TriggerProperty toggle",
          before_preedit != "" and c.preedit == before_preedit and c.commits == [] and panel.wait_label("全"),
          repr((before_preedit, c.preedit, c.commits, panel.props)))
    c.press("Escape")
    c.commits.clear()

    # SetConfig KeyScheme=0 (Mac) hides action; KeyScheme=1 (Microsoft) restores action at 半 with Shift+Space;
    # KeyScheme=2 (Chewing) restores action at 半.
    uri = "fcitx://config/addon/bopomola"
    set_fcitx_config(uri, {"KeyScheme": "Mac"})
    ok_disk0, conf0 = wait_conf(lambda d: d.get("KeyScheme") == "0")
    check("FullWidth: SetConfig KeyScheme=0 hides action",
          ok_disk0 and panel.wait_label(None),
          repr((ok_disk0, conf0, panel.props)))
    # The engine applies KeyScheme=0 after up to two 1 s polls and a rebuild. Were it still to come when the next setting is written,
    # the Shift+Space below would toggle under the old scheme and KeyScheme=0 would clear it again.
    pump(5.0)

    set_fcitx_config(uri, {"KeyScheme": "Microsoft"})
    ok_disk1, conf1 = wait_conf(lambda d: d.get("KeyScheme") == "1")
    check("FullWidth: SetConfig KeyScheme=1 restores action at 半 (not stale 全)",
          ok_disk1 and panel.wait_label("半"),
          repr((ok_disk1, conf1, panel.props)))

    # Wait for engine hot-reload to KeyScheme=1 by polling Shift+Space only while unhandled;
    # if handled_r is True (either toggled immediately or entered PendingKey via filterAndAccept),
    # wait up to 6 s (> 5 s PendingKey lifetime) without re-sending Shift+Space and only retry if still 半.
    reloaded = False
    deadline = time.time() + 15.0
    while time.time() < deadline:
        handled_r, _ = c.press("Space", shift=True)
        if handled_r:
            wait_lim = min(6.0, max(0.5, deadline - time.time()))
            if panel.wait_label("全", limit=wait_lim):
                reloaded = True
                break
            continue
        pump(0.3)
    check("FullWidth: KeyScheme=1 hot-reload restores Shift+Space toggle", reloaded, repr(panel.props))
    if reloaded:
        c.commits.clear()
        handled_fw_sp, _ = c.press("Space")
        check("FullWidth: Space commits U+3000 after KeyScheme=1 hot-reload",
              handled_fw_sp and c.commits == ["\u3000"],
              repr((handled_fw_sp, c.commits)))
        c.press("Space", shift=True)
        check("FullWidth: restored to 半 after reload check", panel.wait_label("半"), repr(panel.props))
    c.commits.clear()

    set_fcitx_config(uri, {"KeyScheme": "Chewing"})
    ok_disk2, conf2 = wait_conf(lambda d: d.get("KeyScheme") == "2")
    check("FullWidth: SetConfig KeyScheme=2 keeps action at 半",
          ok_disk2 and panel.wait_label("半"),
          repr((ok_disk2, conf2, panel.props)))
    pump(2.5)


def write_settings_conf(text):
    os.makedirs(os.path.dirname(SETTINGS_CONF), mode=0o700, exist_ok=True)
    tmp = SETTINGS_CONF + ".e2e"
    with open(tmp, "w", encoding="utf-8") as f:
        f.write(text)
    os.chmod(tmp, 0o600)
    os.replace(tmp, SETTINGS_CONF)


def cjk_spacing_checks(c):
    """LINUX-PARITY-2: verify CjkSpacing=1 hot-reload in kate (mixed commit + right-Shift 'a' -> ' a' + 'b' pass
    + right-Shift 測試 -> ' 測試' + Space no double-space), konsole exclusion, CAP_SENSITIVE suppression & no-leak,
    and CjkSpacing=0 restore."""

    def mixed_commit(cli):
        cli.commits.clear()
        cli.type("hk4g4")
        cli.press("g", shift=True)
        cli.press("p", shift=True)
        cli.press("t", shift=True)
        cli.press("Return")
        got = "".join(cli.commits)
        cli.press("Escape")
        cli.commits.clear()
        return got

    c.focus_in()
    write_settings_conf(
        "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=1\nShiftToggle=1\nShiftSide=0\n"
    )
    deadline = time.time() + 10.0
    got_mixed = mixed_commit(c)
    while time.time() < deadline and got_mixed != "測試 GPT":
        pump(0.25)
        got_mixed = mixed_commit(c)
    check("CjkSpacing=1 hot-reload in kate spaces mixed-English commit (測試 GPT)", got_mixed == "測試 GPT", repr(got_mixed))

    # kate: 測試 + right-Shift + a -> " a" (eaten) + b (pass) + right-Shift + 測試 -> " 測試".
    c.press("Escape")
    c.commits.clear()
    c.type("hk4g4")
    c.press("Return")
    first_zh = list(c.commits)
    c.shift_tap_right()
    c.commits.clear()
    handled_a, _ = c.press("a")
    commit_a = list(c.commits)
    c.commits.clear()
    handled_b, _ = c.press("b")
    commit_b = list(c.commits)
    c.shift_tap_right()
    c.commits.clear()
    c.type("hk4g4")
    c.press("Return")
    second_zh = list(c.commits)
    check("CjkSpacing in kate: 測試 -> RShift -> a commits ' a' (eaten), b passes, RShift -> 測試 commits ' 測試'",
          first_zh == ["測試"] and handled_a is True and commit_a == [" a"]
          and handled_b is False and commit_b == [] and second_zh == [" 測試"],
          repr((first_zh, handled_a, commit_a, handled_b, commit_b, second_zh)))

    # Space in English mode prevents double space.
    c.shift_tap_right()
    c.commits.clear()
    c.press("a")
    c.commits.clear()
    handled_sp, _ = c.press("Space")
    c.shift_tap_right()
    c.commits.clear()
    c.type("hk4g4")
    c.press("Return")
    check("CjkSpacing in kate: Space in English mode prevents double space",
          handled_sp is False and c.commits == ["測試"], repr((handled_sp, c.commits)))
    c.commits.clear()

    # konsole is excluded from both commit and English-mode spacing.
    c.focus_out()
    k = Client("konsole")
    konsole_mixed = mixed_commit(k)
    k.commits.clear()
    k.type("hk4g4")
    k.press("Return")
    k.shift_tap_right()
    k.commits.clear()
    handled_ka, _ = k.press("a")
    commit_ka = list(k.commits)
    k.shift_tap_right()
    k.focus_out()
    check("CjkSpacing: konsole suppresses commit and English spacing",
          konsole_mixed == "測試GPT" and handled_ka is False and commit_ka == [],
          repr((konsole_mixed, handled_ka, commit_ka)))

    # CAP_SENSITIVE suppresses spacing and PrivateOnly -> Normal has no leak (SEC-2).
    c.focus_in()
    c.caps(CAP_SENSITIVE)
    sens_mixed = mixed_commit(c)
    c.shift_tap_right()
    c.commits.clear()
    handled_sa, _ = c.press("a")
    commit_sa = list(c.commits)
    c.caps(0)
    c.shift_tap_right()
    c.commits.clear()
    c.type("hk4g4")
    c.press("Return")
    after_sens = list(c.commits)
    check("CjkSpacing: CAP_SENSITIVE suppresses spacing and PrivateOnly -> Normal has no leak",
          sens_mixed == "測試GPT" and handled_sa is False and commit_sa == [] and after_sens == ["測試"],
          repr((sens_mixed, handled_sa, commit_sa, after_sens)))

    # Restore CjkSpacing=0 and ShiftToggle=0 (Linux defaults).
    write_settings_conf(
        "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"
    )
    deadline = time.time() + 10.0
    restored = mixed_commit(c)
    while time.time() < deadline and restored != "測試GPT":
        pump(0.25)
        restored = mixed_commit(c)
    check("CjkSpacing=0 restored via hot-reload (no space)", restored == "測試GPT", repr(restored))
    c.press("Escape")
    c.commits.clear()


def space_and_ctrl_punct_checks(c):
    """LINUX-PARITY-3: verify CtrlPunct=1/0 (idle Ctrl+, / Ctrl+Shift+; insert into preedit and commit on Return,
    idle plain Ctrl+; stays passthrough for fcitx5 clipboard, mid-composition hk4g4 + Ctrl+; + Return commits 測試；)
    and SpaceBehavior=1/2/0 hot-reload under Linux default KeyScheme=2 + Layout=0."""

    base_conf = "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"

    def ctrl_punct_probe(key, shift=False):
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        handled, _ = c.press(key, shift=shift, ctrl=True)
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
        c.cands.clear()
        c.cand_labels.clear()
        c.type("hk4g4")
        c.press("Space")
        committed_sp = "".join(c.commits)
        pre_sp = c.preedit
        cand_open = c.cand_labels[:1] == ["1"] and bool(c.cands)
        committed_ret = ""
        if with_return:
            c.press("Return")
            committed_ret = "".join(c.commits)
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return committed_sp, pre_sp, cand_open, committed_ret

    c.focus_in()
    write_settings_conf(base_conf + "CtrlPunct=1\nSpaceBehavior=0\n")
    deadline = time.time() + 10.0
    res_comma = ctrl_punct_probe(",")
    while time.time() < deadline and res_comma != (True, "，", "，"):
        pump(0.25)
        res_comma = ctrl_punct_probe(",")
    check("CtrlPunct=1 hot-reload: idle Ctrl+, + Return commits ，",
          res_comma == (True, "，", "，"), repr(res_comma))

    # Idle Ctrl+Shift+; reaches core and commits ： (proves addon.rs:1410 fix).
    res_colon = ctrl_punct_probe(";", shift=True)
    check("CtrlPunct=1: idle Ctrl+Shift+; + Return commits ：",
          res_colon == (True, "：", "："), repr(res_colon))

    # Idle plain Ctrl+; still passes through locally (handled=False) for fcitx5 clipboard.
    c.press("Escape")
    c.commits.clear()
    handled_idle_semi, _ = c.press(";", ctrl=True)
    check("CtrlPunct=1: idle plain Ctrl+; passes through for fcitx5 clipboard",
          handled_idle_semi is False and c.commits == [] and c.preedit == "",
          repr((handled_idle_semi, c.commits, c.preedit)))

    # Mid-composition hk4g4 + Ctrl+; + Return commits 測試；.
    c.press("Escape")
    c.commits.clear()
    c.type("hk4g4")
    handled_mid_semi, _ = c.press(";", ctrl=True)
    pre_mid = c.preedit
    c.press("Return")
    got_mid = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    check("CtrlPunct=1: mid-composition hk4g4 + Ctrl+; + Return commits 測試；",
          handled_mid_semi is True and pre_mid == "測試；" and got_mid == "測試；",
          repr((handled_mid_semi, pre_mid, got_mid)))

    # CtrlPunct=0 + SpaceBehavior=1 hot-reload: hk4g4 + Space commits "測試 " with no candidate window; Ctrl+, passes through.
    write_settings_conf(base_conf + "CtrlPunct=0\nSpaceBehavior=1\n")
    deadline = time.time() + 10.0
    sb1 = hk4g4_space_probe()
    while time.time() < deadline and not (sb1[0] == "測試 " and sb1[1] == "" and not sb1[2]):
        pump(0.25)
        sb1 = hk4g4_space_probe()
    check("SpaceBehavior=1 hot-reload: hk4g4 + Space commits '測試 ' with no candidate window",
          sb1[0] == "測試 " and sb1[1] == "" and not sb1[2], repr(sb1))
    res_off = ctrl_punct_probe(",")
    check("CtrlPunct=0 restored via hot-reload: Ctrl+, passes through",
          res_off == (False, "", ""), repr(res_off))

    # SpaceBehavior=2 hot-reload: hk4g4 + Space keeps preedit "測試 " then Return commits "測試 ".
    write_settings_conf(base_conf + "CtrlPunct=0\nSpaceBehavior=2\n")
    deadline = time.time() + 10.0
    sb2 = hk4g4_space_probe(with_return=True)
    while time.time() < deadline and not (sb2[0] == "" and sb2[1] == "測試 " and not sb2[2] and sb2[3] == "測試 "):
        pump(0.25)
        sb2 = hk4g4_space_probe(with_return=True)
    check("SpaceBehavior=2 hot-reload: hk4g4 + Space keeps preedit '測試 ' then Return commits '測試 '",
          sb2[0] == "" and sb2[1] == "測試 " and not sb2[2] and sb2[3] == "測試 ", repr(sb2))

    # Restore SpaceBehavior=0 (clean Linux defaults): hk4g4 + Space opens candidate window.
    write_settings_conf(base_conf + "CtrlPunct=0\nSpaceBehavior=0\n")
    deadline = time.time() + 10.0
    sb0 = hk4g4_space_probe()
    while time.time() < deadline and not (sb0[0] == "" and sb0[2]):
        pump(0.25)
        sb0 = hk4g4_space_probe()
    check("SpaceBehavior=0 restored via hot-reload: hk4g4 + Space opens candidate window",
          sb0[0] == "" and sb0[2], repr(sb0))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def expanded_labels_checks(c, digits="123456789", key="2", settings=""):
    """The expanded grid (docs/spec/linux.md §7.7) with the selection on its second row: that row has the labels and no other cell has one,
    and `key` sends the candidate its label stands on."""
    base_conf = "KeyScheme=2\nPrediction=1\nRerank=1\nCjkSpacing=0\nShiftToggle=0\n" + settings

    def expand():
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        c.cands.clear()
        c.type("u4")
        c.press("Down")
        c.press("Down")
        return len(c.cands) > 9

    c.focus_in()
    write_settings_conf(base_conf + "CandidateVertical=0\n")
    deadline = time.time() + 10.0
    while not (expand() and c.cand_labels[0] == digits[0]) and time.time() < deadline:
        pump(0.25)
    c.press("Down")
    cands, labels = list(c.cands), list(c.cand_labels)
    check(f"expanded grid: the second row is labelled {digits}", len(cands) >= 18 and labels == [""] * 9 + list(digits) + [""] * (len(cands) - 18), repr(labels))
    c.press(key)
    c.press("Return")
    check(f"expanded grid: {key} sends the candidate it labels", len(cands) >= 18 and c.commits == [cands[9 + 1]], repr((c.commits, cands[:18])))
    write_settings_conf(base_conf + "CandidateVertical=1\n")
    deadline = time.time() + 10.0
    while expand() and time.time() < deadline:
        pump(0.25)
    for _ in range(4):
        c.press("Escape")
    c.commits.clear()


def selection_keys_checks(c):
    """SelectionKeys hot-reload (docs/spec/keys-and-composition.md §4.1.6) under KeyScheme=2: with 1 an open window is labelled
    A S D F G H J K L and `s` picks its second candidate, as `2` does; with 0 the labels are digits and `s` types ㄋ."""

    base_conf = "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"

    def probe(key):
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        c.type("su3")
        c.cand_labels.clear()
        c.press("Down")
        labels = list(c.cand_labels)
        before = c.preedit
        c.press(key)
        got = c.preedit
        for _ in range(4):
            c.press("Escape")
        c.commits.clear()
        return labels, before, got

    def reload_until(value, first):
        write_settings_conf(base_conf + f"SelectionKeys={value}\n")
        deadline = time.time() + 10.0
        seen = probe("s")
        while time.time() < deadline and seen[0][:1] != [first]:
            pump(0.25)
            seen = probe("s")
        return seen

    c.focus_in()
    labels, before, got = reload_until(1, "A")
    _, _, by_digit = probe("2")
    check("SelectionKeys=1 hot-reload: the window is labelled A S D F G H J K L",
          labels != [] and labels == list("ASDFGHJKL")[:len(labels)] + [""] * (len(labels) - 9), repr(labels))
    check("SelectionKeys=1: s picks the second candidate, as 2 does", got not in ("", before) and got == by_digit, repr((before, got, by_digit)))
    expanded_labels_checks(c, "ASDFGHJKL", "s", "SelectionKeys=1\n")
    labels, before, got = reload_until(0, "1")
    check("SelectionKeys=0 restored via hot-reload: labels 1-9 and s types ㄋ",
          labels != [] and labels[:9] == list("123456789")[:len(labels)] and got == before + "ㄋ", repr((labels, before, got)))


def simplified_output_checks(c, panel):
    """LINUX-PARITY-4: verify kimpanel /Fcitx/bopomola-simplified registration, TriggerProperty persistence & hot-reload
    commit conversion (with Traditional preedit/candidates and OpenCC TSPhrases), CAP_PASSWORD rejection, and restore."""

    def hk4g4_commit():
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.type("hk4g4")
        c.press("Return")
        got = "".join(c.commits)
        c.press("Escape")
        c.commits.clear()
        return got

    c.focus_in()
    panel.panel_created()
    check("SimplifiedOutput: /Fcitx/bopomola-simplified registered with 繁",
          panel.wait_simplified_label("繁"), repr(panel.props))

    # TriggerProperty toggles 繁 -> 簡 and persists SimplifiedOutput=1 to settings.conf.
    panel.trigger_simplified()
    ok_lbl_on = panel.wait_simplified_label("簡")
    ok_disk_on, conf_on = wait_conf(lambda d: d.get("SimplifiedOutput") == "1")
    check("SimplifiedOutput: TriggerProperty toggles to 簡 and writes SimplifiedOutput=1",
          ok_lbl_on and ok_disk_on, repr((ok_lbl_on, ok_disk_on, conf_on, panel.props)))

    # Wait for engine hot-reload (<= 10 s slack) so hk4g4 + Return commits 测试.
    deadline = time.time() + 10.0
    got_on = hk4g4_commit()
    while time.time() < deadline and got_on != "测试":
        pump(0.25)
        got_on = hk4g4_commit()
    check("SimplifiedOutput=1 hot-reload: hk4g4 + Return commits 测试", got_on == "测试", repr(got_on))

    # Preedit & candidate list stay Traditional under SimplifiedOutput=1.
    c.press("Escape")
    c.commits.clear()
    c.cands.clear()
    c.type("hk4g4")
    pre_hk = c.preedit
    c.press("Down")
    cands_hk = list(c.cands)
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    check("SimplifiedOutput=1 keeps preedit and candidates Traditional",
          pre_hk == "測試" and bool(cands_hk)
          and any("測" in w or "試" in w for w in cands_hk)
          and all("测" not in w and "试" not in w for w in cands_hk),
          repr((pre_hk, cands_hk[:5])))

    # OpenCC TSPhrases phrase conversion: 反覆 (z03zj4) -> 反复 while preedit stays 反覆.
    c.press("Escape")
    c.commits.clear()
    c.type("z03zj4")
    pre_ff = c.preedit
    c.press("Return")
    got_ff = "".join(c.commits)
    c.press("Escape")
    c.commits.clear()
    check("SimplifiedOutput=1 OpenCC TSPhrases converts 反覆 -> 反复 with Traditional preedit",
          pre_ff == "反覆" and got_ff == "反复", repr((pre_ff, got_ff)))

    # CAP_PASSWORD rejects TriggerProperty without changing settings.conf or flipping back to 繁.
    c.caps(CAP_PASSWORD)
    panel.trigger_simplified()
    BUS.flush_sync(None)
    alive()
    pump(0.35)
    conf_pw = parse_conf(SETTINGS_CONF)
    c.caps(0)
    check("SimplifiedOutput: CAP_PASSWORD rejects TriggerProperty without changing settings.conf",
          (conf_pw or {}).get("SimplifiedOutput") == "1" and panel.wait_simplified_label("簡"),
          repr((conf_pw, panel.props)))

    # TriggerProperty back restores 繁 + SimplifiedOutput=0 + 測試.
    panel.trigger_simplified()
    ok_lbl_off = panel.wait_simplified_label("繁")
    ok_disk_off, conf_off = wait_conf(lambda d: d.get("SimplifiedOutput") == "0")
    deadline = time.time() + 10.0
    got_off = hk4g4_commit()
    while time.time() < deadline and got_off != "測試":
        pump(0.25)
        got_off = hk4g4_commit()
    check("SimplifiedOutput: TriggerProperty restores 繁, SimplifiedOutput=0, and 測試 commit",
          ok_lbl_off and ok_disk_off and got_off == "測試",
          repr((ok_lbl_off, ok_disk_off, conf_off, got_off, panel.props)))

    # Ctrl+Alt+G hotkey (LINUX-PARITY-6): toggle 0 -> 1 (with repeat suppression), preserve composition on 1 -> 0,
    # fail closed on CAP_PASSWORD, and verify clean 繁 / SimplifiedOutput=0 state.
    CTRL_L_CODE, CTRL_L_SYM = 29, 0xFFE3
    ALT_L_CODE, ALT_L_SYM = 56, 0xFFE9
    G_CODE, G_SYM = KEYS["g"][0], ord("g")
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, 0, False)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL, False)
    h_hk1 = c.raw_key(G_SYM, G_CODE, CTRL | ALT, False)
    h_hk_rep = c.raw_key(G_SYM, G_CODE, CTRL | ALT | REPEAT, False)
    c.raw_key(G_SYM, G_CODE, CTRL | ALT, True)
    c.raw_key(ALT_L_SYM, ALT_L_CODE, CTRL, True)
    c.raw_key(CTRL_L_SYM, CTRL_L_CODE, 0, True)
    ok_hk_lbl = panel.wait_simplified_label("簡")
    ok_hk_disk, conf_hk_on = wait_conf(lambda d: d.get("SimplifiedOutput") == "1")
    check("Ctrl+Alt+G hotkey toggles 繁->簡, suppresses repeat, and persists SimplifiedOutput=1",
          h_hk1 is True and h_hk_rep is True and ok_hk_lbl and ok_hk_disk,
          repr((h_hk1, h_hk_rep, ok_hk_lbl, ok_hk_disk, conf_hk_on, panel.props)))

    # Active composition preserved across Ctrl+Alt+G toggle (1 -> 0).
    # Use 2-syllable hk4g4 (測試) so async 1-syllable rerank (冊 -> 測) cannot flip preedit mid-check.
    c.press("Escape")
    c.commits.clear()
    c.type("hk4g4")
    pre_before = c.preedit
    h_hk_mid, _ = c.press("g", ctrl=True, alt=True)
    ok_mid_lbl = panel.wait_simplified_label("繁")
    ok_mid_disk, conf_hk_off = wait_conf(lambda d: d.get("SimplifiedOutput") == "0")
    pre_after = c.preedit
    c.press("Escape")
    c.commits.clear()
    check("Ctrl+Alt+G hotkey preserves active composition and toggles back to 繁 / SimplifiedOutput=0",
          h_hk_mid is True and ok_mid_lbl and ok_mid_disk and pre_before == "測試" and pre_after == "測試",
          repr((h_hk_mid, ok_mid_lbl, ok_mid_disk, pre_before, pre_after, conf_hk_off)))

    # CAP_PASSWORD fails closed on Ctrl+Alt+G without toggling or writing settings.conf.
    c.caps(CAP_PASSWORD)
    h_pw, _ = c.press("g", ctrl=True, alt=True)
    BUS.flush_sync(None)
    alive()
    pump(0.35)
    conf_pw2 = parse_conf(SETTINGS_CONF)
    c.caps(0)
    check("Ctrl+Alt+G hotkey: CAP_PASSWORD passes through without toggling or writing settings.conf",
          h_pw is False and (conf_pw2 or {}).get("SimplifiedOutput") == "0" and panel.wait_simplified_label("繁"),
          repr((h_pw, conf_pw2, panel.props)))
    c.press("Escape")
    c.commits.clear()


def browser_first_syllable_checks(c):
    """LINUX-PARITY-6: verify BrowserFirstSyllable=1 suppresses 1-syllable passive prediction row in google-chrome
    while keeping 2-syllable passive row in google-chrome and 1-syllable passive row in kate, then restores default."""
    base_conf = "KeyScheme=2\nLayout=0\nPrediction=1\nAbbreviation=0\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"

    def passive_row_probe(client, keys, wait_s=0.6):
        client.focus_in()
        client.press("Escape")
        client.press("Escape")
        client.commits.clear()
        client.cands.clear()
        client.cand_labels.clear()
        client.type(keys)
        deadline = time.time() + wait_s
        while time.time() < deadline and not client.cands:
            pump(0.05)
        # The row comes a few ms after the key, before the rerank that may still change the text (LINUX-WAKE-1): let that finish.
        pump(0.4)
        pre = client.preedit
        cands = list(client.cands)
        client.press("Escape")
        client.press("Escape")
        client.commits.clear()
        return pre, cands

    chrome = Client("google-chrome")
    # Confirm non-empty passive prediction row baseline on google-chrome before enabling BrowserFirstSyllable=1.
    pre_base, cands_base = passive_row_probe(chrome, "hk4", wait_s=2.0)
    check("BrowserFirstSyllable=0 baseline: 1-syllable hk4 in google-chrome shows passive prediction row",
          pre_base == "測" and bool(cands_base), repr((pre_base, cands_base[:5])))

    write_settings_conf(base_conf + "BrowserFirstSyllable=1\n")

    # Wait for hot-reload: 1-syllable hk4 on google-chrome hides passive prediction row.
    deadline = time.time() + 10.0
    pre_c1, cands_c1 = passive_row_probe(chrome, "hk4", wait_s=0.8)
    while time.time() < deadline and (pre_c1 != "測" or cands_c1 != []):
        pump(0.25)
        pre_c1, cands_c1 = passive_row_probe(chrome, "hk4", wait_s=0.8)
    check("BrowserFirstSyllable=1: 1-syllable hk4 in google-chrome hides passive prediction row",
          pre_c1 == "測" and cands_c1 == [], repr((pre_c1, cands_c1)))

    # 2-syllable hk4g4 in google-chrome STILL shows passive prediction row.
    pre_c2, cands_c2 = passive_row_probe(chrome, "hk4g4", wait_s=2.0)
    check("BrowserFirstSyllable=1: 2-syllable hk4g4 in google-chrome shows passive prediction row",
          pre_c2 == "測試" and bool(cands_c2), repr((pre_c2, cands_c2[:5])))

    # 1-syllable hk4 in kate STILL shows passive prediction row.
    pre_k1, cands_k1 = passive_row_probe(c, "hk4", wait_s=2.0)
    check("BrowserFirstSyllable=1: 1-syllable hk4 in kate still shows passive prediction row",
          pre_k1 == "測" and bool(cands_k1), repr((pre_k1, cands_k1[:5])))

    # Restore BrowserFirstSyllable=0.
    write_settings_conf(base_conf + "BrowserFirstSyllable=0\n")
    deadline = time.time() + 10.0
    pre_rest, cands_rest = passive_row_probe(chrome, "hk4", wait_s=0.8)
    while time.time() < deadline and not (pre_rest == "測" and bool(cands_rest)):
        pump(0.25)
        pre_rest, cands_rest = passive_row_probe(chrome, "hk4", wait_s=0.8)
    check("BrowserFirstSyllable=0 restored: 1-syllable hk4 in google-chrome shows passive prediction row again",
          pre_rest == "測" and bool(cands_rest), repr((pre_rest, cands_rest[:5])))
    c.focus_in()


def shift_enter_commit_only_checks(c):
    """LINUX-PARITY-5: verify ShiftEnterCommitOnly=0/1 hot-reload (Shift+Return, Shift+KP_Enter, empty passthrough),
    CjkSpacing=1 context preservation, Layout=3 (Hanyu Pinyin), and clean default restore."""

    base_conf = "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"

    def hk4g4_shift_enter(key="Return"):
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.type("hk4g4")
        handled, _ = c.press(key, shift=True)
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
        c.type("hk4g4")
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
        handled, _ = c.press("Return", shift=True)
        got = "".join(c.commits)
        pre_after = c.preedit
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        return pre_before, handled, got, pre_after

    c.focus_in()

    # 1. Default (ShiftEnterCommitOnly=0): hk4g4 + Shift+Return commits 測試 with handled=False.
    res0 = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=0 default: hk4g4 + Shift+Return commits 測試 with handled=False",
          res0 == (False, "測試", ""), repr(res0))

    # 2. Hot-reload ShiftEnterCommitOnly=1: Shift+Return & Shift+KP_Enter consume (handled=True); empty passes through.
    write_settings_conf(base_conf + "ShiftEnterCommitOnly=1\n")
    deadline = time.time() + 10.0
    res1 = hk4g4_shift_enter("Return")
    while time.time() < deadline and res1 != (True, "測試", ""):
        pump(0.25)
        res1 = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=1 hot-reload: hk4g4 + Shift+Return commits 測試 with handled=True",
          res1 == (True, "測試", ""), repr(res1))

    res_kp = hk4g4_shift_enter("KP_Enter")
    check("ShiftEnterCommitOnly=1: hk4g4 + Shift+KP_Enter commits 測試 with handled=True",
          res_kp == (True, "測試", ""), repr(res_kp))

    c.press("Escape")
    c.commits.clear()
    h_empty, _ = c.press("Return", shift=True)
    check("ShiftEnterCommitOnly=1: empty composition Shift+Return passes through",
          h_empty is False and c.commits == [] and c.preedit == "",
          repr((h_empty, c.commits, c.preedit)))

    # 3. CjkSpacing=1 + ShiftEnterCommitOnly=1 preserves Han context into English 'a' -> " a".
    write_settings_conf(
        "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=1\nShiftToggle=1\nShiftSide=0\nShiftEnterCommitOnly=1\n"
    )
    deadline = time.time() + 10.0
    got_mixed = mixed_commit()
    while time.time() < deadline and got_mixed != "測試 GPT":
        pump(0.25)
        got_mixed = mixed_commit()
    check("ShiftEnterCommitOnly=1 + CjkSpacing=1 hot-reloaded in kate", got_mixed == "測試 GPT", repr(got_mixed))
    c.press("Escape")
    c.commits.clear()
    c.type("hk4g4")
    h_se_cjk, _ = c.press("Return", shift=True)
    commit_se = list(c.commits)
    c.shift_tap_right()
    c.commits.clear()
    h_a, _ = c.press("a")
    commit_a = list(c.commits)
    c.shift_tap_right()
    check("ShiftEnterCommitOnly=1 + CjkSpacing=1: hk4g4 + Shift+Return preserves Han spacing into English 'a' -> ' a'",
          h_se_cjk is True and commit_se == ["測試"] and h_a is True and commit_a == [" a"],
          repr((h_se_cjk, commit_se, h_a, commit_a)))

    # 4. Layout=3 (Hanyu Pinyin) + ShiftEnterCommitOnly=1: ni + Shift+Return commits "ni" with handled=True.
    write_settings_conf(base_conf + "Layout=3\nShiftEnterCommitOnly=1\n")
    deadline = time.time() + 15.0
    py1 = pinyin_ni_shift_enter()
    while time.time() < deadline and py1 != ("ni", True, "ni", ""):
        pump(0.35)
        py1 = pinyin_ni_shift_enter()
    check("Layout=3 ShiftEnterCommitOnly=1: ni + Shift+Return commits 'ni' with handled=True",
          py1 == ("ni", True, "ni", ""), repr(py1))
    c.press("Escape")
    c.commits.clear()
    h_py_empty, _ = c.press("Return", shift=True)
    check("Layout=3 ShiftEnterCommitOnly=1: empty Shift+Return passes through",
          h_py_empty is False and c.commits == [], repr((h_py_empty, c.commits)))

    # 5. Restore clean defaults (Layout=0, KeyScheme=2, CjkSpacing=0, ShiftToggle=0, ShiftEnterCommitOnly=0).
    write_settings_conf(base_conf + "Layout=0\nShiftEnterCommitOnly=0\n")
    deadline = time.time() + 15.0
    rest = hk4g4_shift_enter("Return")
    while time.time() < deadline and rest != (False, "測試", ""):
        pump(0.35)
        rest = hk4g4_shift_enter("Return")
    check("ShiftEnterCommitOnly=0 restored via hot-reload (Layout=0, hk4g4 + Shift+Return handled=False)",
          rest == (False, "測試", ""), repr(rest))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def marking_checks(c):
    """docs/spec/linux.md §3.1, §7.7: a marked word stands out in the preedit, the line under it says what Enter does and what came of it, an Enter that is held
    after adding does nothing more; with the setting off (the default) none of it is there."""
    conf = "KeyScheme=2\nPrediction=0\nRerank=0\n"
    words = os.path.join(DATA, "learning", "userwords.tsv")
    hint = "Enter：加入自訂詞"
    left, enter = (0xFF51, 105), (0xFF0D, 28)
    line, high = 1 << 3, 1 << 4
    old = snapshot(SETTINGS_CONF)[0].decode()

    def clean():
        for _ in range(3):
            c.press("Escape")
        c.commits.clear()

    def mark(n):
        clean()
        c.type("su3cl3")
        for _ in range(n):
            c.raw_key(*left, SHIFT, False)
            c.raw_key(*left, SHIFT, True)

    write_settings_conf(conf)
    pump(4.0)
    mark(2)
    check("marking off: the preedit is one underlined piece and nothing is under it", c.pieces == [("你好", line)] and c.aux == "", repr((c.pieces, c.aux)))
    c.press("Return")
    check("marking off: Enter sends the text", c.commits == ["你好"] and not os.path.exists(words), repr(c.commits))

    write_settings_conf(conf + "UserWordMarking=1\n")
    deadline = time.time() + 10
    while time.time() < deadline:
        mark(1)
        if c.aux:
            break
        pump(0.3)
    check("marking on: what is marked stands out, and the line under it says what Enter does",
          c.pieces == [("你", line), ("好", line | high)] and c.aux == hint, repr((c.pieces, c.aux)))
    c.press("Return")
    check("one character is not added", c.commits == [] and c.preedit == "你好" and c.aux == "只能加入 2 到 8 個中文字", repr((c.commits, c.pieces, c.aux)))
    clean()
    c.type("su3cl3")
    c.raw_key(0xFF50, 102, 0, False)
    c.raw_key(0xFF53, 106, SHIFT, False)
    check("the first character alone can be marked", c.pieces == [("你", line | high), ("好", line)], repr(c.pieces))
    mark(2)
    check("the whole preedit can be marked", c.pieces == [("你好", line | high)] and c.aux == hint, repr((c.pieces, c.aux)))
    c.press("Escape")
    check("Escape takes the mark back and leaves the text", c.pieces == [("你好", line)] and c.aux == "" and c.commits == [], repr((c.pieces, c.aux, c.commits)))

    mark(2)
    handled = [c.raw_key(*enter, s, False) for s in (0, 0, REPEAT, 0)]
    # X11: it repeats as going up and down. The two are kept further apart here than a hold is allowed, so it is the time in the event that tells.
    for when in range(5000, 5260, 33):
        c.raw_key(*enter, 0, True, when)
        pump(0.15)
        handled.append(c.raw_key(*enter, 0, False, when))
    check("a held Enter adds the word and does nothing more", handled == [True] * 12 and c.commits == [] and c.pieces == [("你好", line)] and c.aux == "已加入自訂詞",
          repr((handled, c.commits, c.pieces, c.aux)))
    c.raw_key(*enter, 0, True)
    with open(words, encoding="utf-8") as f:
        check("the word is in the file", "你好" in f.read())
    pump(0.1)
    c.press("Return")
    check("the next Enter sends the text and takes the line away", c.commits == ["你好"] and c.aux == "", repr((c.commits, c.aux)))

    # Nobody hears that a change of the settings took the mark back in the core. This one leaves a mark alone, but it ends full width, of which the core hears
    # with the Enter.
    clean()
    c.press("Space", shift=True)
    c.press("Space")
    check("full width is on", c.commits == ["\u3000"], repr(c.commits))
    mark(2)
    write_settings_conf(conf + "UserWordMarking=1\nCjkSpacing=1\n")
    pump(4.0)
    c.press("Return")
    check("a setting that changed took the mark back: its Enter sends nothing and says that the word was not saved",
          c.commits == [] and c.pieces == [("你好", line)] and c.aux == "沒有存好，請再試一次", repr((c.commits, c.pieces, c.aux)))
    c.press("Return")
    check("and the next one sends the text", c.commits == ["你好"] and c.aux == "", repr((c.commits, c.aux)))
    clean()
    check("full width is off after it", not c.press("Space")[0] and c.commits == [], repr(c.commits))

    # The engine goes. The text is sent, as at any time; the Enter that was to add the word is not the app's, and neither are its repeats.
    mark(2)
    kill_engines()
    handled = [c.raw_key(*enter, 0, False) for _ in range(3)]
    check("the engine is gone: Enter on a mark sends the text and nothing goes to the app", handled == [True] * 3 and c.commits == ["你好"] and c.aux == "", repr((handled, c.commits, c.aux)))
    c.raw_key(*enter, 0, True)
    pump(0.12)
    check("the next Enter is the app's", c.raw_key(*enter, 0, False) is False and c.wait_ready())
    c.raw_key(*enter, 0, True)

    # Marked from the left: the cursor is at the end, where a prediction row could come.
    write_settings_conf("KeyScheme=2\nPrediction=1\nRerank=1\nUserWordMarking=1\n")
    pump(4.0)
    clean()
    c.type("su3cl3")
    c.raw_key(0xFF50, 102, 0, False)
    c.raw_key(0xFF57, 107, SHIFT, False)
    c.press("Return")
    pump(0.6)
    check("the result stays: nothing comes after it by itself", c.aux == "已經是自訂詞", repr((c.cands[:3], c.aux)))
    write_settings_conf(conf + "UserWordMarking=1\n")
    pump(4.0)

    c.caps(CAP_SENSITIVE)
    before = snapshot(words)
    mark(2)
    c.press("Return")
    check("nothing is added from a Sensitive field", c.aux == "這裡不能加入自訂詞" and c.preedit == "你好" and snapshot(words) == before, repr((c.aux, c.preedit)))
    c.caps(0)
    mark(2)
    c.caps(CAP_PASSWORD)
    check("into a password field: the preedit and the line go", c.preedit == "" and c.aux == "" and c.commits == [], repr((c.preedit, c.aux, c.commits)))
    c.caps(0)

    # An app that does not show the preedit itself: it is in the panel, and the hint in a line of its own.
    call(c.path, IC_IFACE, "SetCapability", GLib.Variant("(t)", (BASE_CAPS & ~CAP_PREEDIT,)))
    pump(0.1)
    mark(1)
    check("the preedit in the panel: the hint is not part of it", c.panel_pieces == [("你", line), ("好", line | high)] and c.aux == hint, repr((c.panel_pieces, c.aux)))
    clean()
    c.caps(0)
    write_settings_conf(old)
    pump(4.0)
    clean()


def settled(c, keys):
    """Types `keys` into an empty composition and waits for the rerank, which may still change the text; what is on screen then."""
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    c.type(keys)
    pump(0.8)
    return c.preedit


def switch_input_method_checks(c):
    """docs/spec/linux.md §7.2, §7.5: what is on screen is committed once when the user switches to another input method, and never when the
    field becomes a password field, which fcitx5 reports as a switch too."""
    # SetCurrentIM is for the context focused last.
    c.focus_out()
    c.focus_in()

    shown = settled(c, "hk4")
    im = switch_im("keyboard-us")
    check("switched away: what was on screen is committed once",
          im == "keyboard-us" and len(shown) == 1 and c.commits == [shown] and c.preedit == "", repr((im, shown, c.commits, c.preedit)))
    c.focus_out()
    check("switched away, then FocusOut: it is not committed again", c.commits == [shown], repr((shown, c.commits)))
    c.focus_in()
    im = switch_im("bopomola")
    check("switched back: nothing is on screen and nothing is committed", im == "bopomola" and c.preedit == "" and c.commits == [shown],
          repr((im, c.preedit, c.commits)))
    c.commits.clear()
    c.type("g4")
    c.press("Return")
    got = "".join(c.commits)
    check("switched back: what is typed does not follow the old composition", len(got) == 1, repr(got))

    shown = settled(c, "hk4g")
    im = switch_im("keyboard-us")
    check("switched away with an unfinished syllable: it is committed with the rest",
          im == "keyboard-us" and len(shown) == 2 and shown[1] == "ㄕ" and c.commits == [shown] and c.preedit == "", repr((im, shown, c.commits, c.preedit)))
    switch_im("bopomola")

    c.caps(CAP_SENSITIVE)
    shown = settled(c, "hk4")
    im = switch_im("keyboard-us")
    check("switched away in a Sensitive field: it is committed once",
          im == "keyboard-us" and len(shown) == 1 and c.commits == [shown] and c.preedit == "", repr((im, shown, c.commits, c.preedit)))
    switch_im("bopomola")
    c.caps(0)

    # fcitx5 deactivates the input method while the context still has its old flags: a check of those alone would send the text into the field.
    shown = settled(c, "hk4")
    c.caps(CAP_PASSWORD)
    in_password = (list(c.commits), c.preedit)
    c.caps(0)
    check("the field becomes a password field: nothing is committed, then or after it", shown != "" and in_password == ([], "") and c.commits == [],
          repr((shown, in_password, c.commits)))

    # fcitx5 commits it, not the addon.
    shown = settled(c, "hk4")
    c.focus_out()
    pump(0.2)
    check("FocusOut commits what was on screen once", shown != "" and c.commits == [shown], repr((shown, c.commits)))
    c.focus_in()
    c.press("Escape")
    c.commits.clear()


def ended_with_commit_checks(c):
    """docs/spec/linux.md §7.2: the composition of `c` was in an engine that is gone, and another context has connected to the next one. The next key of
    `c` ends the old composition and commits something itself: the app gets one commit. Hanyu Pinyin, where a mark is committed at once."""
    old = snapshot(SETTINGS_CONF)[0].decode()
    c.focus_in()
    write_settings_conf("KeyScheme=2\nPrediction=0\nRerank=0\nLayout=3\n")
    deadline = time.time() + 15.0
    while settled(c, "ni") != "ni" and time.time() < deadline:
        pump(0.35)
    check("ended composition: ni is on screen", c.preedit == "ni" and c.commits == [], repr((c.preedit, c.commits)))
    killed = kill_engines()
    other = Client("kate")
    ready = other.wait_ready(30)
    check("ended composition: another context has a new engine and nothing is committed yet", bool(killed) and ready and c.commits == [],
          repr((killed, ready, c.commits)))
    handled, _ = c.press(",")
    check("ended composition: it and the mark of the next key come as one commit", handled and c.commits == ["ni，"] and c.preedit == "",
          repr((handled, c.commits, c.preedit)))
    other.focus_out()
    write_settings_conf(old)
    deadline = time.time() + 15.0
    while settled(c, "hk4g4") != "測試" and time.time() < deadline:
        pump(0.35)
    check("ended composition: the settings are back", c.preedit == "測試", repr(c.preedit))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()


def symbol_menu_checks(c):
    """SYMBOL-MENU-1 §4(4): verify default KeyScheme=2 S0 symbol menu over socket (` + 3 + 1 + Return, Esc, Ctrl+0),
    SymbolMenu=0 regression (`, Ctrl+0, Ctrl+1), KeyScheme=0 + SymbolMenu=1/0 hot-reload, and clean restore."""

    base_conf = "KeyScheme=2\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\n"

    def backtick_probe():
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.cands.clear()
        handled, _ = c.press("`")
        cands = list(c.cands)
        pre = c.preedit
        c.press("Escape")
        c.press("Escape")
        c.commits.clear()
        c.cands.clear()
        return handled, pre, cands[:3]

    c.focus_in()

    # 1. Default KeyScheme=2 (SymbolMenu unset -> ON): ` opens S0 Level 1 over socket (empty preedit + candidates),
    # 3 -> 1 inserts ， into preedit, Return commits ，; Esc closes Level 2; Ctrl+0 opens Level 1.
    res_def = backtick_probe()
    check("SymbolMenu default (KeyScheme=2): backtick opens S0 Level 1",
          res_def == (True, "", ["⋯", "※", "常用符號"]), repr(res_def))
    c.commits.clear()
    c.cands.clear()
    c.press("`")
    c.press("3")
    lvl2 = list(c.cands)
    c.press("1")
    pre_pick = c.preedit
    cands_after_pick = list(c.cands)
    commits_before_ret = list(c.commits)
    c.press("Return")
    got_pick = list(c.commits)
    c.press("Escape")
    c.commits.clear()
    check("SymbolMenu default (KeyScheme=2): ` -> 3 -> 1 inserts ， and Return commits it",
          lvl2[:2] == ["，", "、"] and pre_pick == "，" and cands_after_pick == [] and commits_before_ret == [] and got_pick == ["，"],
          repr((lvl2[:2], pre_pick, cands_after_pick, commits_before_ret, got_pick)))

    c.cands.clear()
    c.press("`")
    c.press("3")
    c.press("Escape")
    check("SymbolMenu default (KeyScheme=2): Esc at Level 2 closes menu",
          c.cands == [] and c.preedit == "", repr((c.cands, c.preedit)))

    c.cands.clear()
    h_c0, _ = c.press("0", ctrl=True)
    cands_c0 = list(c.cands)
    c.press("Escape")
    c.cands.clear()
    check("SymbolMenu default (KeyScheme=2): Ctrl+0 opens S0 Level 1",
          h_c0 is True and cands_c0[:3] == ["⋯", "※", "常用符號"], repr((h_c0, cands_c0[:3])))

    # 2. Hot-reload SymbolMenu=0 under KeyScheme=2: ` falls back to · (no menu); Ctrl+0 / Ctrl+1 pass through.
    write_settings_conf(base_conf + "SymbolMenu=0\n")
    deadline = time.time() + 10.0
    res_off = backtick_probe()
    while time.time() < deadline and res_off != (True, "·", []):
        pump(0.25)
        res_off = backtick_probe()
    check("SymbolMenu=0 hot-reload (KeyScheme=2): backtick inserts · without opening menu",
          res_off == (True, "·", []), repr(res_off))
    c.cands.clear()
    h_off0, _ = c.press("0", ctrl=True)
    h_off1, _ = c.press("1", ctrl=True)
    check("SymbolMenu=0 (KeyScheme=2): Ctrl+0 and Ctrl+1 pass through",
          h_off0 is False and h_off1 is False and c.cands == [] and c.preedit == "",
          repr((h_off0, h_off1, c.cands, c.preedit)))

    # 3. Hot-reload KeyScheme=0 + SymbolMenu=1: ` opens S0 Level 1 -> 3 -> 1 -> Return commits ，; Ctrl+0/Ctrl+1 pass through.
    write_settings_conf("KeyScheme=0\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\nSymbolMenu=1\n")
    deadline = time.time() + 15.0
    res_s0_on = backtick_probe()
    while time.time() < deadline and res_s0_on != (True, "", ["⋯", "※", "常用符號"]):
        pump(0.35)
        res_s0_on = backtick_probe()
    check("KeyScheme=0 + SymbolMenu=1 hot-reload: backtick opens S0 Level 1",
          res_s0_on == (True, "", ["⋯", "※", "常用符號"]), repr(res_s0_on))
    c.commits.clear()
    c.cands.clear()
    c.press("`")
    c.press("3")
    c.press("1")
    c.press("Return")
    got_s0 = list(c.commits)
    c.press("Escape")
    c.commits.clear()
    c.cands.clear()
    h_s0_c0, _ = c.press("0", ctrl=True)
    h_s0_c1, _ = c.press("1", ctrl=True)
    check("KeyScheme=0 + SymbolMenu=1: ` -> 3 -> 1 -> Return commits ， and Ctrl+0/Ctrl+1 pass through",
          got_s0 == ["，"] and h_s0_c0 is False and h_s0_c1 is False and c.cands == [],
          repr((got_s0, h_s0_c0, h_s0_c1, c.cands)))

    # 4. In-place hot-reload KeyScheme=0 + SymbolMenu=0: backtick inserts · without opening menu.
    write_settings_conf("KeyScheme=0\nPrediction=1\nRerank=1\nCandidateVertical=1\nCjkSpacing=0\nShiftToggle=0\nSymbolMenu=0\n")
    deadline = time.time() + 10.0
    res_s0_off = backtick_probe()
    while time.time() < deadline and res_s0_off != (True, "·", []):
        pump(0.25)
        res_s0_off = backtick_probe()
    check("KeyScheme=0 + SymbolMenu=0 hot-reload: backtick inserts · without opening menu",
          res_s0_off == (True, "·", []), repr(res_s0_off))

    # 5. Restore clean defaults (KeyScheme=2, SymbolMenu unset -> ON).
    write_settings_conf(base_conf)
    deadline = time.time() + 15.0
    res_rest = backtick_probe()
    while time.time() < deadline and res_rest != (True, "", ["⋯", "※", "常用符號"]):
        pump(0.35)
        res_rest = backtick_probe()
    check("SymbolMenu restored via hot-reload (KeyScheme=2 default ON)",
          res_rest == (True, "", ["⋯", "※", "常用符號"]), repr(res_rest))
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    c.cands.clear()


def row_median(c):
    """Median ms from a key to the candidate row it brings, of 20 keys. The time is taken in the signal's callback while the main loop
    sleeps in poll(2)."""
    shown = []
    sub = BUS.signal_subscribe(None, IC_IFACE, "UpdateClientSideUI", c.path, None, Gio.DBusSignalFlags.NONE,
                               lambda *_: shown.append(time.perf_counter()) if c.cands else None)
    ctx = GLib.MainContext.default()
    took = []
    for k in "r u p Space w u 0 Space w u 0 Space f u 4 c p 3 c l".split():
        code, sym = SPECIAL[k] if k in SPECIAL else KEYS[k][:2]
        shown.clear()
        c.cands = []
        t0 = time.perf_counter()
        for release in (False, True):
            call(c.path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, 0, release, 0)), "(b)")
        late = []
        timer = GLib.timeout_add(1000, lambda: (late.append(1), GLib.SOURCE_CONTINUE)[1])
        while not shown and not late:
            ctx.iteration(True)
        GLib.source_remove(timer)
        took.append((shown[0] - t0) * 1000 if shown else 1000.0)
        pump(0.08)
    BUS.signal_unsubscribe(sub)
    c.press("Escape")
    c.press("Escape")
    c.commits.clear()
    median = sorted(took)[len(took) // 2]
    print(f"key to candidate row: median {median:.1f} ms of {len(took)} keys, slowest {max(took):.1f} ms", flush=True)
    return median, took


def cpu_seconds(pid):
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rpartition(")")[2].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def fd_count(pid):
    return len(os.listdir(f"/proc/{pid}/fd"))


def kill_engines():
    """Ends the running engines and waits until they are gone; their pids."""
    pids = engines()
    for p in pids:
        os.kill(p, signal.SIGTERM)
    deadline = time.time() + 5
    while engines() and time.time() < deadline:
        pump(0.1)
    return pids


def stop(pids):
    """Stops the processes, and waits until every thread of them is: on a busy machine one still answers a key for a moment after the signal."""
    for p in pids:
        os.kill(p, signal.SIGSTOP)

    def runs(p):
        for t in os.listdir(f"/proc/{p}/task"):
            with open(f"/proc/{p}/task/{t}/stat") as f:
                if f.read().rpartition(")")[2].split()[0] != "T":
                    return True
        return False

    by = time.time() + 5
    while any(runs(p) for p in pids):
        if time.time() > by:
            raise SystemExit("an engine did not stop in 5 s")
        time.sleep(0.001)


def stopped(pids, seconds, act):
    """Runs `act` with the engines stopped, for `seconds` in all; what it returned."""
    try:
        stop(pids)
        t0 = time.time()
        got = act()
        while time.time() - t0 < seconds:
            pump(0.02)
    finally:
        for p in pids:
            os.kill(p, signal.SIGCONT)
    pump(1.0)
    return got


def composed(c, want, limit=10.0):
    """Whether `want` is what is composed, within `limit`: a Return before the last answer is not sent on, it is eaten."""
    by = time.time() + limit
    while c.preedit != want and time.time() < by:
        pump(0.02)
    return c.preedit == want


def typed_while_stopped_checks(c):
    pids = engines()
    check("keys in a pause: an engine was found to stop", bool(pids), repr(pids))
    for seconds in (1.25, 4.0):
        for round_ in range(3):
            c.press("Escape")
            c.commits.clear()
            keys = stopped(pids, seconds, lambda: [c.press(k) for k in "hk4g4"])
            check(f"stopped for {seconds} s, round {round_}: it is composed when the engine goes on", composed(c, "測試"), repr(c.preedit))
            c.press("Return")
            got = "".join(c.commits)
            check(f"stopped for {seconds} s, round {round_}: what was typed comes out", got == "測試", repr(got))
            check(
                f"stopped for {seconds} s, round {round_}: only the first key waits",
                all(h for h, _ in keys) and keys[0][1] < 0.6 and all(t < 0.2 for _, t in keys[1:]),
                repr([(h, round(t, 3)) for h, t in keys]),
            )

    # The focus goes to another context meanwhile, and that one is typed into.
    other = Client("kate")
    c.focus_in()
    c.commits.clear()

    def leave():
        c.type("hk")
        c.focus_out()
        other.focus_in()

    stopped(pids, 1.25, leave)
    check("left in a pause: the next context gets none of it", other.commits == [] and other.preedit == "", repr((other.commits, other.preedit)))
    typed = other.type("hk4g4")
    check("left in a pause: what the next context types is composed", composed(other, "測試"), repr(other.preedit))
    other.press("Return")
    check("left in a pause: the next context types", all(typed) and "".join(other.commits) == "測試", repr((typed, other.commits)))
    check("left in a pause: nothing is sent to the one that was left", "".join(c.commits) == "", repr(c.commits))

    # Typed into while the engine is still stopped: the focus left the first context, which gave its keys up, so those of the next one go behind them.
    other.focus_out()
    c.focus_in()
    c.commits.clear()
    other.commits.clear()

    def leave_and_type():
        c.type("hk")
        c.focus_out()
        other.focus_in()
        return other.type("hk4g4")

    typed = stopped(pids, 2.0, leave_and_type)
    check("typed into the next context in a pause: it is composed when the engine goes on", composed(other, "測試"), repr(other.preedit))
    other.press("Return")
    check("typed into the next context in a pause: it comes out", all(typed) and "".join(other.commits) == "測試", repr((typed, other.commits)))
    check("typed into the next context in a pause: nothing is sent to the one that was left", "".join(c.commits) == "", repr(c.commits))
    other.focus_out()
    c.focus_in()

    # The field becomes a password field meanwhile.
    c.commits.clear()

    def secret():
        c.type("hk4")
        c.caps(CAP_PASSWORD)

    stopped(pids, 1.25, secret)
    check("a password field in a pause: nothing composed, nothing sent", c.commits == [] and c.preedit == "", repr((c.commits, c.preedit)))
    check("a password field in a pause: its keys are the app's", not c.press("g")[0] and c.commits == [], repr(c.commits))
    c.caps(0)
    check("typing comes back after the pauses", c.wait_ready(30))


def main():
    if not wait_for_fcitx():
        print("FAIL fcitx5 never took its bus name")
        return 1
    panel = KimpanelMock()
    config_checks()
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

    # Each event ends the composition in the core (docs/spec/privacy.md §5.2): what is typed next does not follow it.
    for event in ("FocusOut", "Reset"):
        c.type("hk4")
        had = c.preedit != ""
        call(c.path, IC_IFACE, event)
        c.focus_in()
        c.commits.clear()
        c.type("g4")
        c.press("Return")
        got = "".join(c.commits)
        check(f"{event} mid-composition drops the core's composition", had and len(got) == 1, repr((had, got)))
    c.press("Escape")
    c.commits.clear()
    switch_input_method_checks(c)

    full_width_checks(panel, c)
    cjk_spacing_checks(c)
    space_and_ctrl_punct_checks(c)
    expanded_labels_checks(c)
    selection_keys_checks(c)
    simplified_output_checks(c, panel)
    browser_first_syllable_checks(c)
    shift_enter_commit_only_checks(c)
    symbol_menu_checks(c)
    marking_checks(c)

    # LINUX-WAKE-1: the row comes when its job is done (the doorbell), not at the poll timer (30 ms or later).
    median, took = row_median(c)
    check("the candidate row comes when its job is done, not at the poll timer", median < 20, repr([round(t, 1) for t in took]))

    # The engine killed: the next key passes through and fcitx5 lives; then typing comes back.
    fds = [fd_count(FCITX_PID)]
    pids = kill_engines()
    # Without an engine found, the kill and stop steps below would pass without touching anything.
    check("engine killed: an engine was found to kill", bool(pids), repr(pids))
    # The doorbell of the dead connection is at its end, which is readable for good: fcitx5 must stop watching it.
    before = cpu_seconds(FCITX_PID)
    pump(2.0)
    spent = cpu_seconds(FCITX_PID) - before
    check("engine killed: fcitx5 does not spin on the dead doorbell", spent < 0.2, f"{spent:.2f}s of CPU in 2 s")
    handled, took = c.press("h")
    check("engine killed: the next key passes through within 500 ms", not handled and took < 0.6, f"{handled} {took:.3f}s")
    check("engine killed: fcitx5 is alive", alive() and os.path.exists(f"/proc/{FCITX_PID}"))
    check("engine killed: typing comes back", c.wait_ready(30))
    median, took = row_median(c)
    check("the doorbell of the new connection works too", median < 20, repr([round(t, 1) for t in took]))
    # Four more engines (the addon starts one at most every 10 s): no descriptor is left behind by a reconnection.
    fds.append(fd_count(FCITX_PID))
    back = []
    for _ in range(4):
        back.append(bool(kill_engines()) and c.wait_ready(30))
        pump(0.5)
        fds.append(fd_count(FCITX_PID))
    check("reconnecting leaves no descriptor open in fcitx5", all(back) and len(set(fds)) == 1, repr((back, fds)))

    # The engine stopped: keys cost at most 500 ms each, fcitx5 keeps answering.
    pids = engines()
    check("engine stopped: an engine was found to stop", bool(pids), repr(pids))
    try:
        stop(pids)
        times = [c.press(k)[1] for k in "hk4"]
        check("engine stopped: every key returns within 500 ms", all(t < 0.6 for t in times), repr([round(t, 3) for t in times]))
        check("engine stopped: fcitx5 keeps answering", alive())
    finally:
        for p in pids:
            os.kill(p, signal.SIGCONT)
    c.press("Escape")
    check("engine resumed: typing comes back (after the 10 s breaker)", c.wait_ready(30))
    typed_while_stopped_checks(c)
    ended_with_commit_checks(c)

    # An engine that gives no doorbell (an older one, or one that could not attach it): the row comes at the poll timer. Under 20 ms there would
    # have been a doorbell; at sd-event's default accuracy of 250 ms the median is above 100.
    with open(NO_BELL, "w"):
        pass
    try:
        check("no doorbell: typing comes back with a new engine", bool(kill_engines()) and c.wait_ready(30))
        median, took = row_median(c)
        check("no doorbell: the candidate row comes at the 30 ms poll timer", 20 < median < 80, repr([round(t, 1) for t in took]))
    finally:
        os.remove(NO_BELL)
    check("fcitx5 survived everything", os.path.exists(f"/proc/{FCITX_PID}") and alive())
    check("fcitx5/conf/bopomola.conf still does not exist at end of E2E", not os.path.exists(FCITX_CONF), FCITX_CONF)
    for p in engines():
        os.kill(p, signal.SIGTERM)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
