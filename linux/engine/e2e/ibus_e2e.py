"""Headless IBus key E2E for bopomola-engine (LINUX-C1 §2.2 item 11, docs/spec/linux.md §6).

Run by e2e.sh inside a private dbus-run-session with a private ibus-daemon; never touches the desktop's IBus.
Checks: hk4g4 + Enter commits 測試; Down then 2 picks the second candidate and Enter commits it; each of the 19 everyday
full-width marks commits exactly through its path (key_scheme 0, McBopomofo punctuation layout, Linux table);
$XDG_DATA_HOME/bopomola is never created (learning stays off). Prints one PASS/FAIL line per check, exits 1 on any failure.
Typed text appears only in this test's own output (fixed public strings), never from the engine.
"""
import os
import sys
import time

import gi

gi.require_version("IBus", "1.0")
from gi.repository import GLib, IBus  # noqa: E402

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
SPECIAL = {"Return": (28, 0xFF0D), "Down": (108, 0xFF54), "Escape": (1, 0xFF1B), "space": (57, 0x20)}

commits = []
table = []


def pump(seconds=0.05):
    end = time.time() + seconds
    ctx = GLib.MainContext.default()
    while time.time() < end:
        while ctx.pending():
            ctx.iteration(False)
        time.sleep(0.005)


def press(ic, key, shift=False):
    if key in SPECIAL:
        code, sym = SPECIAL[key]
    else:
        code, plain, shifted = KEYS[key]
        sym = shifted if shift else plain
    state = SHIFT if shift else 0
    handled = ic.process_key_event(sym, code, state)
    ic.process_key_event(sym, code, state | RELEASE)
    pump()
    return handled


def type_seq(ic, seq):
    """seq: list of (key, shift)."""
    for k, s in seq:
        press(ic, k, s)


def main():
    IBus.init()
    bus = IBus.Bus()
    if not bus.is_connected():
        print("FAIL no IBus bus")
        return 1
    ic = bus.create_input_context("bopomola-e2e")
    caps = IBus.Capabilite.PREEDIT_TEXT | IBus.Capabilite.FOCUS | IBus.Capabilite.LOOKUP_TABLE
    ic.set_capabilities(caps)
    ic.connect("commit-text", lambda _ic, t: commits.append(t.get_text()))

    def on_table(_ic, t, visible):
        table[:] = [t.get_candidate(i).get_text() for i in range(t.get_number_of_candidates())] if visible else []

    ic.connect("update-lookup-table", on_table)
    ic.connect("hide-lookup-table", lambda _ic: table.clear())
    ic.focus_in()
    ic.set_engine("bopomola")
    pump(0.5)

    # Wait for the models: until then the engine passes keys through.
    deadline = time.time() + 60
    while not press(ic, "h"):
        if time.time() > deadline:
            print("FAIL engine never handled a key within 60 s")
            return 1
        time.sleep(0.5)
    press(ic, "Escape")
    commits.clear()

    failures = 0

    def check(name, ok, detail=""):
        nonlocal failures
        print(("PASS " if ok else "FAIL ") + name + ("" if ok else " " + detail))
        failures += 0 if ok else 1

    hk4g4 = [("h", False), ("k", False), ("4", False), ("g", False), ("4", False)]
    type_seq(ic, hk4g4 + [("Return", False)])
    check("hk4g4 Enter commits 測試", commits == ["測試"], repr(commits))
    commits.clear()

    type_seq(ic, hk4g4 + [("Down", False)])
    shown = list(table)
    ok = len(shown) >= 2
    check("Down opens candidates", ok, repr(shown))
    if ok:
        press(ic, "2")
        press(ic, "Return")
        got = "".join(commits)
        check("pick 2 then Enter commits the second candidate", got == shown[1], repr((shown[1], got)))
    press(ic, "Escape")
    commits.clear()

    # (mark, keys, down-index or None): LINUX-C1 §2.2 item 6; the index counts the typed mark as 1.
    marks = [
        ("，", [(",", True)], None), ("。", [(".", True)], None), ("、", [("'", False)], None),
        ("；", [("'", True)], None), ("：", [(";", True)], None), ("？", [("/", True)], None),
        ("！", [("1", True)], None), ("「", [("[", False)], None), ("」", [("]", False)], None),
        ("『", [("[", True)], None), ("』", [("]", True)], None), ("（", [("9", True)], None),
        ("）", [("0", True)], None), ("【", [("[", False)], 7), ("】", [("]", False)], 7),
        ("《", [("[", False)], 3), ("》", [("]", False)], 3), ("—", [("'", False)], 5),
        ("…", [(".", True)], 9),
    ]
    for mark, keys, idx in marks:
        commits.clear()
        type_seq(ic, keys)
        if idx is not None:
            press(ic, "Down")
            shown = list(table)
            if len(shown) < idx or shown[idx - 1] != mark:
                check(f"mark {mark}", False, f"candidate {idx} is not the mark: {shown!r}")
                press(ic, "Escape")
                press(ic, "Escape")
                continue
            press(ic, str(idx))
        press(ic, "Return")
        check(f"mark {mark}", commits == [mark], repr(commits))
        press(ic, "Escape")

    learn = os.path.join(os.environ.get("XDG_DATA_HOME", ""), "bopomola")
    check("no learning folder", not os.path.exists(learn), learn)
    print(f"RESULT {'PASS' if failures == 0 else 'FAIL'} failures={failures}")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
