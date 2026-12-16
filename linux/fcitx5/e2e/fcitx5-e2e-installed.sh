#!/bin/bash
# Headless fcitx5 E2E on the installed packages (LINUX-C9a2 §3.4; docs/spec/linux.md §7.8, §9), run as an ordinary user by
# packaging/linux/install-test.sh. Unlike e2e.sh it points nothing at a checkout: FCITX_ADDON_DIRS and XDG_DATA_DIRS are unset so
# system fcitx5 loads /usr/lib*/fcitx5/libbopomola.so and /usr/share/fcitx5/{addon,inputmethod}/bopomola.conf, and
# BOPOMOLA_DATA=/nonexistent (ignored by a release build) proves the engine loads /usr/share/bopomola/data.
# Checks: hk4g4 + Enter commits 測試; /proc/<pid>/cmdline is exact; $XDG_RUNTIME_DIR/bopomola is 0700 and engine.sock has no
# group/other bits; PR_SET_DUMPABLE=0; fcitx5 stderr leaks no typed text (R2); trap terminates the double-forked --socket engine
# so engine.lock is released before subsequent checks.
# usage: fcitx5-e2e-installed.sh [want_version]    Needs: fcitx5 (with dbusfrontend), dbus-run-session, python3 with gi.
set -euo pipefail

[ "$(id -u)" != 0 ] || { echo "FAIL run as an ordinary user, not root"; exit 2; }

WANT_VERSION="${1:-}"
ADDON_CONF=/usr/share/fcitx5/addon/bopomola.conf
IM_CONF=/usr/share/fcitx5/inputmethod/bopomola.conf
[ -f "$ADDON_CONF" ] || { echo "FAIL missing $ADDON_CONF"; exit 1; }
[ -f "$IM_CONF" ] || { echo "FAIL missing $IM_CONF"; exit 1; }
if grep -qE '@[A-Za-z_]+@' "$ADDON_CONF" || { [ "$WANT_VERSION" != "0.0.0" ] && grep -qE '^Version=0\.0\.0$' "$ADDON_CONF"; }; then
  echo "FAIL $ADDON_CONF still has placeholder version"
  exit 1
fi
SO="$(find /usr/lib /usr/lib64 -path '*/fcitx5/libbopomola.so' -print -quit 2>/dev/null || true)"
[ -n "$SO" ] || { echo "FAIL installed libbopomola.so not found under /usr/lib*"; exit 1; }
FRONTEND="$(find /usr/lib /usr/lib64 -path '*/fcitx5/libdbusfrontend.so' -print -quit 2>/dev/null || true)"
[ -n "$FRONTEND" ] || { echo "FAIL installed fcitx5 libdbusfrontend.so not found"; exit 1; }

T="$(mktemp -d)"
mkdir -p "$T/config/fcitx5" "$T/run"
chmod 700 "$T/run"

kill_socket_engines() {
  python3 - "$T" <<'PY' || true
import os, signal, socket, struct, sys, time

t_dir = sys.argv[1]
pid_file = os.path.join(t_dir, "engine.pid")
sock_path = os.path.join(t_dir, "run", "bopomola", "engine.sock")
want = b"/usr/libexec/bopomola/bopomola-engine\0--socket\0"
me = os.getuid()

def is_target_engine(pid):
    if pid <= 1:
        return False
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            if f.read() != want:
                return False
        with open(f"/proc/{pid}/status", "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if line.startswith("Uid:"):
                    parts = line.split()
                    return len(parts) >= 3 and int(parts[1]) == me and int(parts[2]) == me
    except OSError:
        return False
    return False

def probe_socket_pid():
    if not os.path.exists(sock_path):
        return None
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(2.0)
            s.connect(sock_path)
            cred = s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("=iII"))
            pid, uid, _gid = struct.unpack("=iII", cred)
    except OSError:
        return None
    if uid != me or not is_target_engine(pid):
        return None
    return pid

pid = None
try:
    with open(pid_file, "r", encoding="utf-8") as f:
        raw = f.read().strip()
    if raw.isdigit():
        cand = int(raw)
        if cand > 1:
            pid = cand
except OSError:
    pass

if pid is None or not is_target_engine(pid):
    pid = probe_socket_pid()

if pid is None or not is_target_engine(pid):
    sys.exit(0)

try:
    os.kill(pid, signal.SIGTERM)
except OSError:
    pass
deadline = time.time() + 5.0
while is_target_engine(pid) and time.time() < deadline:
    time.sleep(0.05)
if is_target_engine(pid):
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        pass
    deadline = time.time() + 2.0
    while is_target_engine(pid) and time.time() < deadline:
        time.sleep(0.05)
PY
}

cleanup_outer() {
  kill_socket_engines
  rm -rf "$T"
}
trap cleanup_outer EXIT

cat > "$T/config/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=bopomola

[Groups/0/Items/0]
Name=bopomola
Layout=

[GroupOrder]
0=Default
PROFILE

cat > "$T/test_installed.py" <<'PY'
import os
import socket
import stat
import struct
import sys
import time
from gi.repository import Gio, GLib

ENGINE = "/usr/libexec/bopomola/bopomola-engine"
FCITX_PID = int(os.environ["FCITX_PID"])
RUN_DIR = os.path.join(os.environ["XDG_RUNTIME_DIR"], "bopomola")
SOCK_PATH = os.path.join(RUN_DIR, "engine.sock")
ENGINE_PID_FILE = os.path.join(os.environ["T"], "engine.pid")
DATA_DIR = os.path.join(os.environ["XDG_DATA_HOME"], "bopomola")
LOCK_FILE = os.path.join(DATA_DIR, "engine.lock")

NAME = "org.fcitx.Fcitx5"
IM_PATH = "/org/freedesktop/portal/inputmethod"
IM_IFACE = "org.fcitx.Fcitx.InputMethod1"
IC_IFACE = "org.fcitx.Fcitx.InputContext1"

CAP_PREEDIT = 1 << 1
CAP_FORMATTED_PREEDIT = 1 << 4
CAP_CLIENT_SIDE_PANEL = 1 << 39
BASE_CAPS = CAP_PREEDIT | CAP_FORMATTED_PREEDIT | CAP_CLIENT_SIDE_PANEL

ROWS = [
    ("1234567890-=", 2),
    ("qwertyuiop[]", 16),
    ("asdfghjkl;'`", 30),
    ("zxcvbnm,./", 44),
]
KEYS = {}
for plain, first in ROWS:
    for i, c in enumerate(plain):
        KEYS[c] = (first + i, ord(c))
SPECIAL = {"Return": (28, 0xFF0D), "Escape": (1, 0xFF1B)}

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
    return BUS.call_sync(
        NAME, path, iface, method, params,
        GLib.VariantType(reply) if reply else None,
        Gio.DBusCallFlags.NONE, timeout, None,
    )


def wait_for_fcitx(limit=30):
    deadline = time.time() + limit
    while time.time() < deadline:
        r = BUS.call_sync(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
            GLib.Variant("(s)", (NAME,)), GLib.VariantType("(b)"), Gio.DBusCallFlags.NONE, 2000, None,
        )
        if r.unpack()[0]:
            return True
        time.sleep(0.1)
    return False


def is_target_engine(pid):
    if pid <= 1:
        return False
    want = ENGINE.encode() + b"\0--socket\0"
    me = os.getuid()
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            if f.read() != want:
                return False
        with open(f"/proc/{pid}/status", "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if line.startswith("Uid:"):
                    parts = line.split()
                    return len(parts) >= 3 and int(parts[1]) == me and int(parts[2]) == me
    except OSError:
        return False
    return False


def probe_socket_engine():
    me = os.getuid()
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(2.0)
            s.connect(SOCK_PATH)
            cred = s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("=iII"))
            pid, uid, _gid = struct.unpack("=iII", cred)
    except OSError:
        return None
    if uid != me or not is_target_engine(pid):
        return None
    return pid


def environ_unreadable(pid):
    try:
        with open(f"/proc/{pid}/environ", "rb"):
            return False
    except PermissionError:
        return True


def main():
    if not wait_for_fcitx():
        print("FAIL fcitx5 never took its bus name", flush=True)
        return 1

    r = call(IM_PATH, IM_IFACE, "CreateInputContext", GLib.Variant("(a(ss))", ([("program", "installed-test"), ("display", "x11:")],)), "(oay)")
    path = r.unpack()[0]
    commits = []

    def on_signal(_conn, _sender, _path, _iface, member, params):
        if member == "CommitString":
            commits.append(params.unpack()[0])

    BUS.signal_subscribe(None, IC_IFACE, None, path, None, Gio.DBusSignalFlags.NONE, on_signal)
    call(path, IC_IFACE, "SetCapability", GLib.Variant("(t)", (BASE_CAPS,)))
    call(path, IC_IFACE, "FocusIn")
    pump(0.2)

    def press(key):
        if key in SPECIAL:
            code, sym = SPECIAL[key]
        else:
            code, sym = KEYS[key]
        handled = call(path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, 0, False, 0)), "(b)").unpack()[0]
        call(path, IC_IFACE, "ProcessKeyEvent", GLib.Variant("(uuubu)", (sym, code + 8, 0, True, 0)), "(b)")
        pump()
        return handled

    deadline = time.time() + 90
    while not press("h"):
        if time.time() > deadline:
            print("FAIL fcitx5 addon engine never handled a key within 90 s", flush=True)
            return 1
        pump(0.2)
    ep_init = probe_socket_engine()
    if ep_init is not None:
        with open(ENGINE_PID_FILE, "w", encoding="utf-8") as f:
            f.write(f"{ep_init}\n")
    press("Escape")
    commits.clear()

    for k in "hk4g4":
        press(k)
    press("Return")
    check("fcitx5 installed: hk4g4 Enter commits 測試", commits == ["測試"], repr(commits))

    ep = probe_socket_engine()
    check(
        "fcitx5 installed: engine.sock peer is /usr/libexec/bopomola/bopomola-engine --socket owned by tester",
        ep is not None,
        repr(ep),
    )
    if ep is not None:
        with open(ENGINE_PID_FILE, "w", encoding="utf-8") as f:
            f.write(f"{ep}\n")
        check(
            "fcitx5 installed: engine has PR_SET_DUMPABLE=0 (/proc/<pid>/environ unreadable; fcitx5 readable)",
            environ_unreadable(ep) and not environ_unreadable(FCITX_PID),
            repr((ep, environ_unreadable(ep), FCITX_PID, environ_unreadable(FCITX_PID))),
        )

    me = os.getuid()
    run_st = os.lstat(RUN_DIR) if os.path.exists(RUN_DIR) else None
    sock_st = os.lstat(SOCK_PATH) if os.path.exists(SOCK_PATH) else None
    check(
        "fcitx5 installed: $XDG_RUNTIME_DIR/bopomola is 0700 and engine.sock has no group/other bits",
        run_st is not None and stat.S_ISDIR(run_st.st_mode) and run_st.st_uid == me and (run_st.st_mode & 0o777) == 0o700
        and sock_st is not None and stat.S_ISSOCK(sock_st.st_mode) and sock_st.st_uid == me and (sock_st.st_mode & 0o077) == 0,
        repr((run_st, sock_st)),
    )

    data_st = os.lstat(DATA_DIR) if os.path.exists(DATA_DIR) else None
    lock_st = os.lstat(LOCK_FILE) if os.path.exists(LOCK_FILE) else None
    check(
        "fcitx5 installed: XDG_DATA_HOME/bopomola 0700 and engine.lock 0600 owned by tester",
        data_st is not None and stat.S_ISDIR(data_st.st_mode) and data_st.st_uid == me and (data_st.st_mode & 0o777) == 0o700
        and lock_st is not None and stat.S_ISREG(lock_st.st_mode) and lock_st.st_uid == me and (lock_st.st_mode & 0o777) == 0o600,
        repr((data_st, lock_st)),
    )

    print(f"RESULT {'PASS' if failures == 0 else 'FAIL'} failures={failures}", flush=True)
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
PY

cat > "$T/inner.sh" <<'INNER'
set -euo pipefail
fcitx5 --disable=all --enable=keyboard,dbus,dbusfrontend,bopomola 2>> "$T/fcitx5.err" &
FCITX=$!
cleanup_inner() { kill "$FCITX" 2>/dev/null || true; wait "$FCITX" 2>/dev/null || true; }
trap cleanup_inner EXIT
FCITX_PID=$FCITX python3 "$T/test_installed.py"
INNER

unset FCITX_ADDON_DIRS XDG_DATA_DIRS
case "${XDG_DATA_HOME:-}" in /*) ;; *) XDG_DATA_HOME="$HOME/.local/share" ;; esac
mkdir -p "$XDG_DATA_HOME"
export XDG_DATA_HOME XDG_CONFIG_HOME="$T/config" XDG_RUNTIME_DIR="$T/run" BOPOMOLA_DATA=/nonexistent T

rc=0
dbus-run-session -- bash "$T/inner.sh" || rc=$?
if grep -q -e '測' -e '試' "$T/fcitx5.err" 2>/dev/null; then
  echo "FAIL fcitx5 stderr leaked typed text (R2)"
  rc=1
fi
if [ "$rc" != 0 ]; then
  echo "--- fcitx5 stderr (last 40 lines)"
  tail -40 "$T/fcitx5.err" 2>/dev/null || true
fi
exit "$rc"
