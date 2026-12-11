"""Socket E2E for `bopomola-engine --socket` (LINUX-C4 §3; docs/spec/linux.md §7.8).

Starts development builds of the engine (`--features dev`) on runtime folders of its own and speaks the windows/proto wire
format to them directly. Checks: a normal key path (hk4g4 Enter commits 測試); every malformed frame and forbidden message is
dropped without an answer and the engine stays up; a frame begun and not finished within 1 s is dropped; the 17th connection
is closed at once; a missing Hello is dropped after 1 s; NotReady while the models load; SetApp chat vs formal changes the
output; learning is written with allow_learning and not without, and a Pick or SetAscii with allow_learning false is not
learned after keys that allowed it (standard, 雙拼 Layout=2 微軟雙拼預設, 漢語拼音 Layout=3); a peer of another uid is closed (sudo -u nobody, else SKIP);
sandboxed peers are closed (bwrap with /.flatpak-info, systemd-run scopes app-flatpak-* and snap.*, else SKIP with the
reason) while a plain bwrap peer is served; the engine's stderr holds no typed text.

usage: socket_e2e.py <bopomola-engine built with --features dev> [repo root holding data/]
Prints one PASS/FAIL/SKIP line per check, exits 1 on any failure. Signals go only to the engine PIDs read from SO_PEERCRED of
this test's own connections.
"""
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time

ENGINE = os.path.abspath(sys.argv[1])
ROOT = os.path.abspath(sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(__file__), "..", "..", ".."))
LINUX = sys.platform.startswith("linux")

with open(os.path.join(ROOT, "windows", "proto", "src", "lib.rs"), encoding="utf-8") as f:
    PROTO = int(re.search(r"pub const PROTO: u16 = (\d+);", f.read()).group(1))

T_HELLO, T_KEY, T_RELEASE, T_POLL, T_GET_CONFIG, T_PICK, T_SET_ASCII = 1, 2, 3, 5, 6, 7, 8
T_GET_DIAG, T_CLEAR_LEARNING, T_MENU_ACTION, T_SET_APP = 9, 10, 12, 13
T_WELCOME, T_REFUSE, T_NOT_READY, T_BUSY, T_OUT = 0x81, 0x82, 0x83, 0x84, 0x85

# Standard layout keycaps of the zhuyin symbols; first tone is the space key (kind 2).
ZHUYIN = dict(zip("ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦˊˇˋ˙",
                  "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-6347"))
KIND_CHAR, KIND_SPACE, KIND_ENTER, KIND_ESC, KIND_DOWN = 1, 2, 3, 6, 10
MOD_SHIFT = 1

failures = 0
started = []  # engine PIDs this test learned through SO_PEERCRED


def check(name, ok, detail=""):
    global failures
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else " " + detail), flush=True)
    failures += 0 if ok else 1


def skip(name, why):
    print(f"SKIP {name} ({why})", flush=True)


def text(s):
    b = s.encode("utf-16-le")
    return struct.pack("<I", len(b) // 2) + b


def frame(ty, seq, body=b"", proto=PROTO):
    return struct.pack("<IHHQ", 16 + len(body), proto, ty, seq) + body


def hello(seq=1, app=""):
    return frame(T_HELLO, seq, struct.pack("<QII", 0, os.getpid(), 0) + text(app))


def key(seq, ctx, kind, ch=0, mods=0, learn=True, left=""):
    return frame(T_KEY, seq, struct.pack("<QIIIB", ctx, kind, ch, mods, 1 if learn else 0) + text(left))


def keys_of(readings):
    """Zhuyin readings (space separated syllables) as (kind, ch) keys."""
    out = []
    for syl in readings.split():
        for c in syl:
            if c in ZHUYIN:
                out.append((KIND_CHAR, ord(ZHUYIN[c])))
        if syl[-1] not in "ˊˇˋ˙":
            out.append((KIND_SPACE, 0))
    return out


def recv_exact(s, n):
    b = b""
    while len(b) < n:
        part = s.recv(n - len(b))
        if not part:
            raise EOFError
        b += part
    return b


def read_msg(s):
    head = recv_exact(s, 16)
    n, proto, ty, seq = struct.unpack("<IHHQ", head)
    return ty, seq, recv_exact(s, n - 16)


def utext(b, i):
    (n,) = struct.unpack_from("<I", b, i)
    i += 4
    return b[i:i + 2 * n].decode("utf-16-le"), i + 2 * n


def parse_out(b):
    """(handled, commit, preedit, selected, candidates) of an Out body."""
    handled = b[11]
    (selected,) = struct.unpack_from("<i", b, 18)
    i = 8 + 6 + 4 * 4 + 2 + 6 * 4
    commit, i = utext(b, i)
    preedit, i = utext(b, i)
    (n,) = struct.unpack_from("<I", b, i)
    i += 4
    cands = []
    for _ in range(n):
        c, i = utext(b, i)
        cands.append(c)
    return handled, commit, preedit, selected, cands


def closed_without_answer(s, within=2.0):
    """The peer closes the connection and sends nothing first."""
    s.settimeout(within)
    try:
        return s.recv(1) == b""
    except (ConnectionResetError, BrokenPipeError):
        return True
    except socket.timeout:
        return False


def peer_pid(s):
    if LINUX:
        return struct.unpack("3i", s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")))[0]
    return struct.unpack("i", s.getsockopt(0, 2, 4))[0]  # SOL_LOCAL, LOCAL_PEERPID


class Engine:
    """One engine on a runtime folder of its own."""

    def __init__(self, name, data_home, extra_env=None, sock_dir=None, settings=None):
        self.run = tempfile.mkdtemp(prefix="bpm-run-", dir="/tmp")
        os.chmod(self.run, 0o700)
        self.sock = os.path.join(sock_dir, "engine.sock") if sock_dir else os.path.join(self.run, "bopomola", "engine.sock")
        self.err = os.path.join(TMP, f"{name}.err")
        config = os.path.join(TMP, "config")
        if settings is not None:
            # A settings file of its own (docs/spec/linux.md §4.1: one Name=number per line, owned by this uid, one link).
            config = os.path.join(TMP, f"config-{name}")
            os.makedirs(os.path.join(config, "bopomola"))
            fd = os.open(os.path.join(config, "bopomola", "settings.conf"), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(settings)
        env = {"HOME": TMP, "XDG_RUNTIME_DIR": self.run, "XDG_DATA_HOME": data_home, "XDG_CONFIG_HOME": config,
               "BOPOMOLA_DATA": ROOT, "LANG": "C.UTF-8"}
        env.update(extra_env or {})
        with open(self.err, "ab") as err:
            # The engine forks once and its parent exits at once: this returns right away.
            subprocess.run([ENGINE, "--socket"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, check=False, timeout=10)
        deadline = time.time() + 10
        while not os.path.exists(self.sock) and time.time() < deadline:
            time.sleep(0.02)
        self.pid = None

    def connect(self):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(self.sock)
        if self.pid is None:
            self.pid = peer_pid(s)
            started.append(self.pid)
        return s

    def session(self, app=None):
        """Connected, greeted, and (when given) with ctx 1 named `app`; None while not ready."""
        s = self.connect()
        s.settimeout(5)
        s.sendall(hello())
        ty, _, _ = read_msg(s)
        if ty != T_WELCOME:
            s.close()
            return None
        if app is not None:
            s.sendall(frame(T_SET_APP, 2, struct.pack("<Q", 1) + text(app)))
        return s

    def wait_ready(self, limit=90):
        deadline = time.time() + limit
        while time.time() < deadline:
            try:
                s = self.session()
            except OSError:
                s = None
            if s:
                return s
            time.sleep(0.2)
        return None

    def stop(self):
        if self.pid:
            try:
                os.kill(self.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            deadline = time.time() + 5
            while time.time() < deadline:
                try:
                    os.kill(self.pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.05)
        shutil.rmtree(self.run, ignore_errors=True)


class Typist:
    """One greeted connection that types into ctx `ctx`."""

    def __init__(self, s, ctx=1, seq=10):
        self.s, self.ctx, self.seq = s, ctx, seq

    def send(self, data):
        self.s.sendall(data)

    def call(self, data):
        self.send(data)
        while True:
            ty, seq, body = read_msg(self.s)
            if seq == self.seq:
                return ty, body

    def key(self, kind, ch=0, learn=True, mods=0):
        self.seq += 1
        ty, body = self.call(key(self.seq, self.ctx, kind, ch, mods=mods, learn=learn))
        return parse_out(body) if ty == T_OUT else None

    def type(self, keys, learn=True):
        last = None
        for kind, ch in keys:
            last = self.key(kind, ch, learn)
        return last

    def sentence(self, readings, learn=True):
        """Types the readings, then Enter; returns the commit."""
        self.type(keys_of(readings), learn)
        o = self.key(KIND_ENTER, 0, learn)
        return o[1] if o else None

    def pick(self, index, learn):
        self.seq += 1
        ty, body = self.call(frame(T_PICK, self.seq, struct.pack("<QIB", self.ctx, index, 1 if learn else 0)))
        return parse_out(body) if ty == T_OUT else None

    def set_ascii(self, on, learn):
        self.seq += 1
        ty, body = self.call(frame(T_SET_ASCII, self.seq, struct.pack("<QBB", self.ctx, 1 if on else 0, 1 if learn else 0)))
        return parse_out(body) if ty == T_OUT else None

    def pick_second(self, readings, learn, pick_learn=None, ascii_learn=None):
        """Types the readings, opens the window, picks the second candidate with `pick_learn` (default `learn`); with
        `ascii_learn` set, a SetAscii on (that flag) and off (`learn`) pair follows; Enter commits. Returns (shown, commit)."""
        self.type(keys_of(readings), learn)
        o = self.key(KIND_DOWN, 0, learn)
        if not o or len(o[4]) < 2:
            return None, None
        o2 = self.pick(1, learn if pick_learn is None else pick_learn)
        if o2 and o2[2] and ascii_learn is not None:
            on, off = self.set_ascii(True, ascii_learn), self.set_ascii(False, learn)
            if not (on and on[2] and off and off[2]):
                return o[4][1], None
        if o2 and o2[2]:
            o2 = self.key(KIND_ENTER, 0, learn)
        return o[4][1], o2[1] if o2 else None

    def pick_whole(self, letters, learn, pick_learn):
        """Layout 2 or 3: types `letters` (allow_learning `learn`) and clicks the first candidate after the top one that
        covers them all (`pick_learn`), which commits. Returns (top, picked, commit)."""
        o = self.type([(KIND_CHAR, ord(c)) for c in letters], learn)
        if not o or len(o[4]) < 2:
            return None, None, None
        whole = max(len(c) for c in o[4])
        i = next((i for i, c in enumerate(o[4]) if i > 0 and len(c) == whole), None)
        if i is None:
            return o[4][0], None, None
        o2 = self.pick(i, pick_learn)
        return o[4][0], o[4][i], o2[1] if o2 else None


def malformed(e):
    def fresh():
        s = e.connect()
        return s

    cases = []
    s = fresh()
    s.sendall(struct.pack("<I", 15))
    cases.append(("length below 16", closed_without_answer(s)))
    s = fresh()
    s.sendall(struct.pack("<I", 64 * 1024 + 1))
    cases.append(("length above 64 KiB", closed_without_answer(s)))
    s = fresh()
    h = hello()
    s.sendall(struct.pack("<I", len(h) - 2) + h[4:])
    cases.append(("length shorter than the frame", closed_without_answer(s)))
    s = fresh()
    s.sendall(key(1, 1, KIND_CHAR, ord("h")))
    cases.append(("Key before Hello", closed_without_answer(s)))
    s = fresh()
    s.sendall(frame(99, 1))
    cases.append(("unknown type first", closed_without_answer(s)))
    for name, data in [("second Hello", hello(2)), ("unknown type", frame(99, 2)), ("ClearLearning", frame(T_CLEAR_LEARNING, 2)),
                       ("MenuAction", frame(T_MENU_ACTION, 2, b"\x03")), ("GetDiag", frame(T_GET_DIAG, 2)),
                       ("left context over 256", key(2, 1, KIND_CHAR, ord("h"), left="字" * 257))]:
        s = fresh()
        s.settimeout(5)
        s.sendall(hello())
        ty, _, _ = read_msg(s)
        s.sendall(data)
        cases.append((name, ty == T_WELCOME and closed_without_answer(s)))
    for name, ok in cases:
        check(f"malformed: {name} is dropped without an answer", ok)


def main():
    global TMP
    TMP = tempfile.mkdtemp(prefix="bpm-sock-e2e-")
    data = os.path.join(TMP, "data")
    os.makedirs(data)
    engines = []
    try:
        e = Engine("main", data)
        engines.append(e)
        check("socket bound before the models load, 0700 folder", os.path.exists(e.sock) and (os.stat(os.path.dirname(e.sock)).st_mode & 0o777) == 0o700)
        if os.path.exists(e.sock):
            check("socket has no group or other bits", os.stat(e.sock).st_mode & 0o077 == 0)
        s = e.wait_ready()
        if not s:
            check("engine becomes ready within 90 s", False)
            return 1
        s.close()

        # Normal path.
        t = Typist(e.session(app="kate"))
        got = t.sentence("ㄘㄜˋ ㄕˋ")
        check("hk4g4 Enter commits 測試", got == "測試", repr(got))
        t.s.close()

        malformed(e)

        # Frame begun, not finished.
        s = e.session()
        s.sendall(b"\x14")
        t0 = time.time()
        ok = closed_without_answer(s, 3)
        took = time.time() - t0
        check("a frame not finished within 1 s is dropped", ok and 0.8 <= took <= 2.0, f"{took:.2f}s")
        # Hello timeout.
        s = e.connect()
        t0 = time.time()
        ok = closed_without_answer(s, 3)
        took = time.time() - t0
        check("no Hello within 1 s: dropped", ok and 0.8 <= took <= 2.0, f"{took:.2f}s")
        # 16 connections, then the 17th.
        held = [e.session() for _ in range(16)]
        s17 = e.connect()
        t0 = time.time()
        check("the 17th connection is closed at once", closed_without_answer(s17, 2) and time.time() - t0 < 0.5 and all(held))
        for h in held:
            h.close()
        time.sleep(0.3)
        t = Typist(e.session(app="kate"))
        check("the engine still serves after all of the above", t.sentence("ㄘㄜˋ ㄕˋ") == "測試")
        t.s.close()

        # SetApp: chat vs formal (dev302 rows 287 and 131 tell the two profiles apart; at least one must differ here).
        rows = ["ㄎㄜˇ ㄧˇ ㄉㄧㄢˋ ㄧ ㄍㄜ˙ ㄙㄢˋ ㄖㄜˋ ㄉㄧㄢˋ", "ㄅㄣˇ ㄕˋ ㄒㄧㄚˋ ㄓㄡ ㄙㄢ ㄏㄨㄟˋ ㄧㄡˇ ㄉㄚˋ ㄩˇ"]
        chat = Typist(e.session(app="org.telegram.desktop"))
        formal = Typist(e.session(app="kate"))
        pairs = [(chat.sentence(r, learn=False), formal.sentence(r, learn=False)) for r in rows]
        check("SetApp(org.telegram.desktop) and SetApp(kate) type differently", any(a and b and a != b for a, b in pairs), repr(pairs))
        chat.s.close()
        formal.s.close()

        # Learning: not with allow_learning false, then yes.
        learn = os.path.join(data, "bopomola", "learning", "learning.tsv")
        before = os.path.exists(learn)
        t = Typist(e.session(app="kate"))
        shown, got = t.pick_second("ㄋㄧˇ ㄏㄠˇ", learn=False)
        check("allow_learning false (Sensitive) picks without writing learning.tsv", shown is not None and got == shown and os.path.exists(learn) == before,
              repr((shown, got, before, os.path.exists(learn))))
        shown, got = t.pick_second("ㄉㄧㄢˋ ㄋㄠˇ", learn=True)
        if LINUX:
            check("allow_learning true writes learning.tsv", shown is not None and got == shown and os.path.exists(learn), repr((shown, got)))
            if os.path.exists(learn):
                check("learning.tsv is 0600", os.stat(learn).st_mode & 0o777 == 0o600, oct(os.stat(learn).st_mode & 0o777))
        else:
            skip("allow_learning true writes learning.tsv", "the learning store opens on Linux only")
        t.s.close()

        revision3_flags(e, data)
        full_width_isolation(e)

        other_uid(data)
        sandbox(e)

        # NotReady while loading (an engine of its own, held back by the development hook).
        d2 = os.path.join(TMP, "data2")
        os.makedirs(d2)
        slow = Engine("slow", d2, {"BOPOMOLA_TEST_LOAD_DELAY_MS": "5000"})
        engines.append(slow)
        s = slow.connect()
        s.settimeout(3)
        s.sendall(hello())
        ty, _, _ = read_msg(s)
        check("NotReady while the models load, then the connection closes", ty == T_NOT_READY and closed_without_answer(s), hex(ty))
    finally:
        for e in engines:
            e.stop()
        err = b"".join(open(os.path.join(TMP, n), "rb").read() for n in os.listdir(TMP) if n.endswith(".err"))
        typed = [w for w in ["測", "試", "你", "電", "誓", "散熱", "大雨", "kate", "telegram"] if w.encode() in err]
        check("engine stderr holds no typed text or app name", not typed, repr(typed))
        shutil.rmtree(TMP, ignore_errors=True)
    return 1 if failures else 0


def file_bytes(path):
    try:
        with open(path, "rb") as f:
            return f.read()
    except FileNotFoundError:
        return None


def revision3_flags(e, data):
    """LINUX-C4C5 revision 3 (b): every key allows learning, the Pick or SetAscii that ends the choice says false: nothing
    is learned (learning.tsv byte for byte, and the next composition ranks as before). Controls with true learn (Linux)."""
    # SetAscii on the standard layout (no reset there: the pick stays pending until Enter, which a false SetAscii must drop).
    learn = os.path.join(data, "bopomola", "learning", "learning.tsv")
    t = Typist(e.session(app="kate"))
    before = file_bytes(learn)
    shown, got = t.pick_second("ㄕˋ ㄧㄢˊ", learn=True, pick_learn=True, ascii_learn=False)
    check("standard: SetAscii{allow_learning=false} drops the pending pick (learning.tsv unchanged)",
          shown is not None and got == shown and file_bytes(learn) == before, repr((shown, got)))
    shown, got = t.pick_second("ㄕˋ ㄧㄢˊ", learn=True, pick_learn=True, ascii_learn=True)
    if LINUX:
        check("control: SetAscii{allow_learning=true} keeps the pick (learning.tsv written)",
              shown is not None and got == shown and file_bytes(learn) not in (None, before), repr((shown, got)))
    else:
        skip("control: SetAscii{allow_learning=true} keeps the pick", "the learning store opens on Linux only")
    t.s.close()

    # Layouts whose click commits at once: 雙拼（微軟雙拼預設）你好 (nihk) and 漢語拼音 誓言 (shiyan).
    for layout, name, letters in [(2, "flypy", "nihk"), (3, "pinyin", "shiyan")]:
        d = os.path.join(TMP, f"data-{name}")
        os.makedirs(d)
        le = Engine(name, d, settings=f"Layout={layout}\nShiftToggle=1\n")
        try:
            s = le.wait_ready()
            if not s:
                check(f"{name} engine becomes ready within 90 s", False)
                continue
            s.close()
            lf = os.path.join(d, "bopomola", "learning", "learning.tsv")
            t = Typist(le.session(app="kate"))
            top, picked, got = t.pick_whole(letters, learn=True, pick_learn=False)
            check(f"Layout={layout}: Pick{{allow_learning=false}} commits without learning", picked is not None and got == picked and file_bytes(lf) is None,
                  repr((top, picked, got)))
            again, _, _ = t.pick_whole(letters, learn=True, pick_learn=False)
            check(f"Layout={layout}: the learner is unchanged (same top candidate next time)", again == top, repr((top, again)))
            if layout == 2:
                # Layout=2 (Flypy) supports in-composition ASCII state: SetAscii(true) retains the confirmed
                # composition until Space commits it, with allow_learning=false keeping learning.tsv untouched.
                t.type([(KIND_CHAR, ord(c)) for c in letters], True)
                o = t.set_ascii(True, False)
                o2 = t.key(KIND_SPACE, 0, True)
                check("Layout=2: SetAscii{allow_learning=false} retains composition and commits without learning",
                      o is not None and o[1] == "" and o[2] != ""
                      and o2 is not None and o2[1] != "" and o2[2] == ""
                      and file_bytes(lf) is None, repr((o, o2)))
            else:
                # The SetAscii toggle (ShiftToggle on) mid-composition commits what is finished, without learning.
                t.type([(KIND_CHAR, ord(c)) for c in letters], True)
                o = t.set_ascii(True, False)
                check(f"Layout={layout}: SetAscii{{allow_learning=false}} mid-composition commits without learning",
                      o is not None and o[1] != "" and o[2] == "" and file_bytes(lf) is None, repr(o))
            t.set_ascii(False, True)
            top, picked, got = t.pick_whole(letters, learn=True, pick_learn=True)
            if LINUX:
                check(f"control: Layout={layout} Pick{{allow_learning=true}} learns", picked is not None and got == picked and file_bytes(lf) is not None,
                      repr((top, picked, got)))
                if layout == 3:
                    # core/tests/pinyin_learn.rs: a learned non-first pick ranks first under the same pinyin.
                    again, _, _ = t.pick_whole(letters, learn=True, pick_learn=False)
                    check("control: Layout=3 the picked word ranks first next time", again == picked, repr((picked, again)))
            else:
                skip(f"control: Layout={layout} Pick{{allow_learning=true}} learns", "the learning store opens on Linux only")
            t.s.close()
        finally:
            le.stop()


def full_width_isolation(e):
    """LINUX-C8: Shift+Space toggles per-context full-width state in --socket without leaking across ctx or connections."""
    s1 = e.session(app="kate")
    s2 = e.session(app="kate")
    t1 = Typist(s1, ctx=1, seq=10)
    t2 = Typist(s1, ctx=2, seq=1000)
    t3 = Typist(s2, ctx=1, seq=10)
    try:
        o = t1.key(KIND_SPACE, 0, mods=MOD_SHIFT)
        check("KeyScheme=2: Shift+Space on ctx=1 is handled", o is not None and o[0] == 1 and o[1] == "" and o[2] == "", repr(o))
        o = t1.key(KIND_SPACE, 0)
        check("KeyScheme=2: Space on full-width ctx=1 commits U+3000", o is not None and o[0] == 1 and o[1] == "\u3000", repr(o))
        o2 = t2.key(KIND_SPACE, 0)
        check("KeyScheme=2: ctx=2 on the same connection stays half-width", o2 is not None and o2[0] == 0 and o2[1] == "", repr(o2))
        o3 = t3.key(KIND_SPACE, 0)
        check("KeyScheme=2: a second connection stays half-width", o3 is not None and o3[0] == 0 and o3[1] == "", repr(o3))
        o = t1.key(KIND_SPACE, 0, mods=MOD_SHIFT)
        check("KeyScheme=2: second Shift+Space on ctx=1 is handled", o is not None and o[0] == 1 and o[1] == "" and o[2] == "", repr(o))
        o = t1.key(KIND_SPACE, 0)
        check("KeyScheme=2: Space on ctx=1 restores half-width", o is not None and o[0] == 0 and o[1] == "", repr(o))
    finally:
        s1.close()
        s2.close()


def other_uid(data):
    """§3: a peer of another uid reaches SO_PEERCRED (the socket in a 0777 folder, opened to all) and is closed."""
    name = "another uid is closed by SO_PEERCRED"
    if os.geteuid() == 0:
        return skip(name, "running as root")
    if not shutil.which("sudo") or subprocess.run(["sudo", "-n", "-u", "nobody", "true"], capture_output=True).returncode != 0:
        return skip(name, "no passwordless sudo -u nobody here")
    d = tempfile.mkdtemp(prefix="bpm-open-", dir="/tmp")
    os.chmod(d, 0o777)
    d3 = os.path.join(TMP, "data3")
    os.makedirs(d3, exist_ok=True)
    e = Engine("open", d3, {"BOPOMOLA_TEST_SOCKET_DIR": d, "BOPOMOLA_TEST_LOAD_DELAY_MS": "60000"}, sock_dir=d)
    try:
        s = e.connect()  # learn the pid for the cleanup; this uid is served
        s.close()
        probe = ("import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.settimeout(3)\n"
                 "try:\n b=s.recv(1)\nexcept ConnectionResetError:\n b=b''\nprint('closed' if b==b'' else 'answered')\n")
        r = subprocess.run(["sudo", "-n", "-u", "nobody", sys.executable, "-c", probe, e.sock], capture_output=True, text=True, timeout=20)
        check(name, r.stdout.strip() == "closed", repr((r.returncode, r.stdout.strip(), r.stderr.strip()[-200:])))
    finally:
        e.stop()
        shutil.rmtree(d, ignore_errors=True)


# The engine may close the socket before the probe writes: a write or read error counts as closed.
PROBE = ("import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.settimeout(3)\n"
         "try:\n s.sendall(bytes.fromhex(sys.argv[2]))\n b=s.recv(16)\nexcept (BrokenPipeError, ConnectionResetError):\n b=b''\n"
         "print('served' if len(b)==16 and b[6]==0x81 else 'closed')\n")


def run_probe(prefix, e):
    try:
        r = subprocess.run(prefix + [sys.executable, "-c", PROBE, e.sock, hello().hex()], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired) as x:
        return None, repr(x)
    return r.stdout.strip(), (r.returncode, r.stderr.strip()[-300:])


def sandbox(e):
    """§3 (a)-(c): sandboxed peers are closed; a plain bwrap peer is served. (d), a peer gone before the check, is the
    Rust unit test socket::tests::a_peer_that_has_ended_is_unknown: from here a closed and an unanswered gone peer look alike."""
    if not LINUX:
        return skip("sandbox peers", "Linux only")
    run = os.path.dirname(os.path.dirname(e.sock))
    if shutil.which("bwrap"):
        info = os.path.join(TMP, "flatpak-info")
        with open(info, "w") as f:
            f.write("[Application]\nname=org.example.Test\n")
        base = ["bwrap", "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
                "--symlink", "usr/bin", "/bin", "--ro-bind", "/etc", "/etc", "--proc", "/proc", "--dev", "/dev", "--bind", run, run]
        plain, why = run_probe(base, e)
        if plain is None or plain == "":
            skip("sandbox (a) bwrap /.flatpak-info", f"bwrap cannot run here: {why}")
        else:
            check("plain bwrap peer (no marker) is served", plain == "served", repr((plain, why)))
            got, why = run_probe(base + ["--ro-bind", info, "/.flatpak-info"], e)
            check("sandbox (a): a peer with /.flatpak-info is closed", got == "closed", repr((got, why)))
    else:
        skip("sandbox (a) bwrap /.flatpak-info", "bwrap is not installed")
    user_systemd = shutil.which("systemd-run") and subprocess.run(["systemctl", "--user", "is-system-running"], capture_output=True).returncode in (0, 1) \
        and subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True).returncode == 0
    for tag, unit in [("(b) app-flatpak- scope", "app-flatpak-bopomolatest-1"), ("(c) snap. scope", "snap.bopomolatest.probe")]:
        if not user_systemd:
            skip(f"sandbox {tag}", "no user systemd instance (systemctl --user) on this machine")
            continue
        got, why = run_probe(["systemd-run", "--user", "--scope", "--quiet", f"--unit={unit}-{os.getpid()}"], e)
        check(f"sandbox {tag}: the peer is closed", got == "closed", repr((got, why)))


if __name__ == "__main__":
    sys.exit(main())
