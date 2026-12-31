"""Socket E2E for `bopomola-engine --socket` (LINUX-C4 §3; docs/spec/linux.md §7.8).

Starts development builds of the engine (`--features dev`) on runtime folders of its own and speaks the windows/proto wire
format to them directly. Checks: a normal key path (hk4g4 Enter commits 測試); every malformed frame and forbidden message is
dropped without an answer and the engine stays up; a Hello of protocol 12, 17, 18 or 19 is refused; a frame begun and not finished within 1 s is dropped; the 17th connection
is closed at once; a missing Hello is dropped after 1 s; NotReady while the models load; SetApp chat vs formal changes the
output; learning is written with allow_learning and not without, and a Pick or SetAscii with allow_learning false is not
learned after keys that allowed it (standard, 雙拼 Layout=2 微軟雙拼預設, 漢語拼音 Layout=3); a peer of another uid is closed (sudo -u nobody, else SKIP);
a peer whose first thread has ended is closed;
sandboxed peers are closed (/.flatpak-info through bwrap and through sudo with a root of its own, systemd-run scopes app-flatpak-*, and snap.* with a root of its own, else SKIP
with the reason) while a plain bwrap peer and one that only inherited a snap.* scope are served; the words the user added are listed, removed, discarded and
cleared, but not for a peer whose mount namespace is another one or cannot be read, which types as before; the engine's stderr holds no typed text.

usage: socket_e2e.py <bopomola-engine built with --features dev> [repo root holding data/]
Prints one PASS/FAIL/SKIP line per check, exits 1 on any failure. Signals go only to the engine PIDs read from SO_PEERCRED of
this test's own connections.
"""
import os
import pty
import pwd
import re
import select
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

T_HELLO, T_KEY, T_RELEASE, T_RESET, T_POLL, T_GET_CONFIG, T_PICK, T_SET_ASCII = 1, 2, 3, 4, 5, 6, 7, 8
T_GET_DIAG, T_CLEAR_LEARNING, T_PAGE, T_MENU_ACTION, T_SET_APP, T_SET_FULL_WIDTH = 9, 10, 11, 12, 13, 14
T_LIST_USER_WORDS, T_REMOVE_USER_WORD, T_DISCARD_UNREADABLE, T_CLEAR_USER_WORDS = 16, 17, 18, 19
T_IMPORT_USER_WORDS, T_INSPECT_READING = 20, 21
T_WELCOME, T_REFUSE, T_NOT_READY, T_BUSY, T_OUT, T_CONFIG, T_DIAG, T_CLEARED = 0x81, 0x82, 0x83, 0x84, 0x85, 0x88, 0x89, 0x8A
T_USER_WORDS, T_USER_WORDS_DONE, T_IMPORT_USER_WORDS_RESULT, T_INSPECT_READING_RESULT = 0x8B, 0x8C, 0x8D, 0x8E
MAX_LEN = 64 * 1024
MAX_IMPORT_FRAME_LEN = 1_048_576 + 64

# Standard layout keycaps of the zhuyin symbols; first tone is the space key (kind 2).
ZHUYIN = dict(zip("ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦˊˇˋ˙",
                  "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-6347"))
KIND_CHAR, KIND_SPACE, KIND_ENTER, KIND_ESC, KIND_LEFT, KIND_RIGHT, KIND_DOWN, KIND_TAB = 1, 2, 3, 6, 7, 8, 10, 13
MOD_SHIFT, MOD_CONTROL, MOD_CAPS = 1, 2, 16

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


# The engine's build hash, learned from its first Welcome: a client of another build gets fewer windows (docs/spec/linux.md §7.4).
BUILD = 0


def hello(seq=1, app="", build=None):
    return frame(T_HELLO, seq, struct.pack("<QII", BUILD if build is None else build, os.getpid(), 0) + text(app))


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
    (selected,) = struct.unpack_from("<i", b, 19)
    i = 8 + 7 + 4 * 4 + 2 + 6 * 4 + 3  # the last bytes are candidate_keys, user_word_marking and user_word_result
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


# eval/dev/acgmeme/examples.txt row 3: first only with the acgmeme pack (bit 256) under the App's default packs.
ACGMEME_QUOTE_READING = "ㄌㄧㄡˊ ㄓㄜ˙ ㄖㄣˊ ㄌㄟˋ ㄉㄜ˙ ㄒㄧㄝˇ ㄇㄚ"


class Engine:
    """One engine on a runtime folder of its own."""

    def __init__(self, name, data_home, extra_env=None, sock_dir=None, settings=None, hung_up=False):
        self.run = tempfile.mkdtemp(prefix="bpm-run-", dir="/tmp")
        os.chmod(self.run, 0o700)
        self.sock = os.path.join(sock_dir, "engine.sock") if sock_dir else os.path.join(self.run, "bopomola", "engine.sock")
        self.err = os.path.join(TMP, f"{name}.err")
        config = os.path.join(TMP, "config")
        self.config = config
        if settings is not None:
            # A settings file of its own (docs/spec/linux.md §4.1: one Name=number per line, owned by this uid, one link).
            config = os.path.join(TMP, f"config-{name}")
            self.config = config
            os.makedirs(os.path.join(config, "bopomola"))
            os.chmod(os.path.join(config, "bopomola"), 0o700)
            fd = os.open(os.path.join(config, "bopomola", "settings.conf"), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(settings)
        env = {"HOME": TMP, "XDG_RUNTIME_DIR": self.run, "XDG_DATA_HOME": data_home, "XDG_CONFIG_HOME": config,
               "BOPOMOLA_DATA": ROOT, "LANG": "C.UTF-8"}
        env.update(extra_env or {})
        # With `hung_up` stderr is a terminal that is closed right after the start, as after `fcitx5 -rd`: every write to it fails.
        master, err = pty.openpty() if hung_up else (None, None)
        with os.fdopen(err, "wb", buffering=0) if hung_up else open(self.err, "ab") as err:
            # The engine forks once and its parent exits at once: this returns right away.
            subprocess.run([ENGINE, "--socket"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, check=False, timeout=10)
        if hung_up:
            os.close(master)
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

    def session(self, app=None, build=None):
        """Connected, greeted, and (when given) with ctx 1 named `app`; None while not ready. A client of the engine's own build unless `build` is given."""
        global BUILD
        s = self.connect()
        s.settimeout(5)
        s.sendall(hello(build=build))
        ty, _, body = read_msg(s)
        if ty != T_WELCOME:
            s.close()
            return None
        (theirs,) = struct.unpack_from("<Q", body, 0)
        if build is None and theirs != BUILD:
            BUILD = theirs
            s.close()
            return self.session(app)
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
        self.last_cursor = None
        self.last_keys = None

    def _out(self, ty, body):
        if ty != T_OUT:
            self.last_cursor = self.last_keys = None
            return None
        # `Out.cursor_utf16` is u32 at byte offset 15 (PROTO 18: after `Out.full_width` at offset 14).
        (self.last_cursor,) = struct.unpack_from("<I", body, 15)
        # `Out.candidate_keys` is the third byte before the commit's length.
        self.last_keys = body[57]
        return parse_out(body)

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
        return self._out(ty, body)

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
        return self._out(ty, body)

    def page(self, delta):
        self.seq += 1
        ty, body = self.call(frame(T_PAGE, self.seq, struct.pack("<Qb", self.ctx, delta)))
        return self._out(ty, body)

    def set_ascii(self, on, learn):
        self.seq += 1
        ty, body = self.call(frame(T_SET_ASCII, self.seq, struct.pack("<QBB", self.ctx, 1 if on else 0, 1 if learn else 0)))
        return self._out(ty, body)

    def get_config(self):
        """Returns (config_gen, layout, loaded_packs_mask) from T_GET_CONFIG (PROTO 20: exactly 46 body bytes, u32 LE mask at 29)."""
        self.seq += 1
        ty, body = self.call(frame(T_GET_CONFIG, self.seq))
        if ty != T_CONFIG or len(body) != 46:
            return None
        (gen,) = struct.unpack_from("<Q", body, 0)
        (packs,) = struct.unpack_from("<I", body, 29)
        return gen, body[9], packs

    def get_diag(self):
        """Returns (clear_gen, empty, text) from T_GET_DIAG."""
        self.seq += 1
        ty, body = self.call(frame(T_GET_DIAG, self.seq))
        if ty != T_DIAG or len(body) < 13:
            return None
        (clear_gen, empty_b) = struct.unpack_from("<QB", body, 0)
        if empty_b not in (0, 1):
            return None
        diag_text, _ = utext(body, 9)
        return clear_gen, empty_b == 1, diag_text

    def type_letters_commit(self, letters, learn=False):
        """Layout 2/3: types raw ASCII letters then Space to commit the top Chinese candidate; returns (candidates, commit)."""
        o = self.type([(KIND_CHAR, ord(c)) for c in letters], learn)
        cands = o[4] if o else []
        o2 = self.key(KIND_SPACE, 0, learn)
        if o2 and o2[2]:
            self.key(KIND_ESC, 0, learn)
        return cands, (o2[1] if o2 else None)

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


def bell_session(e, app="kate"):
    """A greeted connection that asked for what comes with the Welcome's first bytes: (socket, [descriptors as sockets])."""
    s = e.connect()
    s.settimeout(5)
    s.sendall(hello())
    head, fds, _, _ = socket.recv_fds(s, 16, 8)
    head += recv_exact(s, 16 - len(head))
    n, _, ty, _ = struct.unpack("<IHHQ", head)
    recv_exact(s, n - 16)
    s.sendall(frame(T_SET_APP, 2, struct.pack("<Q", 1) + text(app)))
    return s, ty, [socket.socket(fileno=fd) for fd in fds]


def rings(bell, within):
    """The bytes a bell has within `within` seconds: None when none came, b"" when its other end is closed."""
    ready, _, _ = select.select([bell], [], [], within)
    return bell.recv(4096) if ready else None


def bell_checks():
    """LINUX-WAKE-1 (docs/spec/linux.md §7.3): the doorbell rings for each kind of finished job, on its own connection only."""
    if not LINUX:
        return skip("doorbell", "macOS may discard a socket in flight whose sender closed its copy")
    for name, settings, readings in (("prediction", "Rerank=0\n", "ㄋㄧˇ"), ("rerank", "Prediction=0\n", "ㄋㄧˇ ㄗㄞˋ ㄒㄧㄢˇ ㄕˋ ㄧ ㄘˋ")):
        d = os.path.join(TMP, f"data-bell-{name}")
        os.makedirs(d)
        e = Engine(f"bell-{name}", d, settings=settings)
        try:
            ready = e.wait_ready()
            if not ready:
                check(f"doorbell ({name}): the engine loads", False)
                continue
            ready.close()
            s, ty, bells = bell_session(e)
            other, _, other_bells = bell_session(e)
            check(f"doorbell ({name}): one socket comes with the Welcome", ty == T_WELCOME and len(bells) == 1 and len(other_bells) == 1,
                  repr((hex(ty), len(bells), len(other_bells))))
            if len(bells) != 1 or len(other_bells) != 1:
                continue
            check(f"doorbell ({name}): silent before any key", rings(bells[0], 0.2) is None)
            t = Typist(s)
            t.type(keys_of(readings))
            got = rings(bells[0], 5)
            check(f"doorbell ({name}): rings when the job is done, with zeros only", bool(got) and set(got) == {0}, repr(got))
            check(f"doorbell ({name}): another connection's stays silent", rings(other_bells[0], 0.5) is None)
            s.close()
            end = b"x"
            deadline = time.time() + 3
            while end != b"" and time.time() < deadline:  # None: nothing came yet
                end = rings(bells[0], max(0.0, deadline - time.time()))
            check(f"doorbell ({name}): ends with its connection", end == b"", repr(end))
            check(f"doorbell ({name}): the other connection's lives on", rings(other_bells[0], 0.2) is None)
            for x in (other, *bells, *other_bells):
                x.close()
        finally:
            e.stop()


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
    for name, data in [("second Hello", hello(2)), ("unknown type", frame(99, 2)),
                       ("MenuAction", frame(T_MENU_ACTION, 2, b"\x03")),
                       ("left context over 256", key(2, 1, KIND_CHAR, ord("h"), left="字" * 257))]:
        s = fresh()
        s.settimeout(5)
        s.sendall(hello())
        ty, _, _ = read_msg(s)
        s.sendall(data)
        cases.append((name, ty == T_WELCOME and closed_without_answer(s)))
    for name, ok in cases:
        check(f"malformed: {name} is dropped without an answer", ok)


def old_protocols(e):
    """The protocols the Windows host takes from released DLLs are refused here: Refuse 1 in this version's own, then the end."""
    for old in (12, 17, 18, 19, 20):
        s = e.connect()
        s.settimeout(5)
        s.sendall(frame(T_HELLO, 3, struct.pack("<QII", 0, os.getpid(), 0) + text(""), proto=old))
        try:
            head = struct.unpack("<IHHQ", recv_exact(s, 16))
            got = (head, struct.unpack("<I", recv_exact(s, 4))[0], closed_without_answer(s))
        except (EOFError, OSError) as why:
            got = repr(why)
        s.close()
        check(f"protocol {old} is refused", got == ((20, PROTO, T_REFUSE, 3), 1, True), repr(got))


def another_build(e):
    """An addon of another build hash shows no window over an empty composition, so the engine opens no symbol menu for it
    (on by default under key scheme 2); the engine's own build has it."""
    for name, build, menu in (("own", None, True), ("another", BUILD ^ 1, False)):
        t = Typist(e.session(app="kate", build=build))
        o = t.key(KIND_CHAR, ord("`"))
        check(f"{name} build: the symbol menu {'opens' if menu else 'stays closed'}", bool(o) and (o[3] >= 0 and o[2] == "") == menu, repr(o))
        t.key(KIND_ESC)
        got = t.sentence("ㄘㄜˋ ㄕˋ")
        check(f"{name} build: the letters after it are typed", bool(got) and got.endswith("測試"), repr(got))
        t.s.close()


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
        old_protocols(e)
        another_build(e)

        # Release and Reset end the composition in the core (docs/spec/privacy.md §5.2): what is typed next does not follow it.
        t = Typist(e.session(app="kate"))
        for name, ty in (("Release", T_RELEASE), ("Reset", T_RESET)):
            o = t.type(keys_of("ㄘㄜˋ"))
            had = bool(o and o[2])
            t.send(frame(ty, 0, struct.pack("<Q", t.ctx)))
            got = t.sentence("ㄕˋ")
            check(f"{name} drops the composition", had and bool(got) and len(got) == 1, repr((had, got)))
        t.s.close()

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

        # SetApp: chat (org.telegram.desktop) and formal (kate) are both accepted; in v1.4.0 S1_UF unifies chat/formal
        # scoring and trigram.sjt3, so both sessions must decode dev302 row 31 with the unified trigram table (`戰事`, not `戰士`).
        chat = Typist(e.session(app="org.telegram.desktop"))
        formal = Typist(e.session(app="kate"))
        r31 = "ㄅㄧㄢ ㄐㄧㄥˋ ㄉㄜ˙ ㄓㄢˋ ㄕˋ ㄩㄝˋ ㄌㄞˊ ㄩㄝˋ ㄐㄧㄣˇ ㄓㄤ"
        got_chat = chat.sentence(r31, learn=False)
        got_formal = formal.sentence(r31, learn=False)
        check("SetApp(org.telegram.desktop) and SetApp(kate) both decode with unified trigram", got_chat == "邊境的戰事越來越緊張" and got_formal == "邊境的戰事越來越緊張", repr((got_chat, got_formal)))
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
        clear_learning_checks(e, data)
        user_words_checks()
        full_width_isolation(e)
        parity_w2_checks()
        candidate_forward_checks()
        expanded_labels_checks()
        selection_keys_checks()
        shift_enter_commit_only_checks()
        diag_checks()
        bell_checks()

        other_uid(data)
        sandbox(e)

        hung = os.path.join(TMP, "data-hung-up")
        os.makedirs(hung)
        hung_up_terminal(hung)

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
        typed = [w for w in ["測", "試", "閱", "ㄩㄝ", "你", "好", "電", "誓", "散熱", "大雨", "病歷", "罪刑", "kate", "telegram", "shuangpin-custom"] if w.encode() in err]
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


def clear_learning_checks(e, data):
    """LINUX-W2-CLEAR-FCITX: ClearLearning clears store-holding engine (ok: true, removes learning.tsv)
    and returns ok: false in memory-only mode."""
    learn = os.path.join(data, "bopomola", "learning", "learning.tsv")
    s = e.session()
    try:
        s.sendall(frame(T_CLEAR_LEARNING, 2))
        ty, seq, body = read_msg(s)
        if LINUX:
            check("ClearLearning on store-holding engine returns Cleared{ok: true} and removes learning.tsv",
                  ty == T_CLEARED and seq == 2 and body == b"\x01" and not os.path.exists(learn),
                  repr((hex(ty), seq, body, os.path.exists(learn))))
        else:
            check("ClearLearning in memory-only mode (macOS) returns Cleared{ok: false}",
                  ty == T_CLEARED and seq == 2 and body == b"\x00",
                  repr((hex(ty), seq, body)))
            skip("ClearLearning removes learning.tsv", "the learning store opens on Linux only")
    finally:
        s.close()

    if LINUX:
        # Second --socket engine sharing `data` while `e` holds engine.lock enters memory-only mode.
        mem = Engine("mem-clear", data)
        try:
            sm = mem.wait_ready()
            if not sm:
                check("memory-only engine becomes ready within 90 s", False)
                return
            try:
                sm.sendall(frame(T_GET_CONFIG, 2))
                ty_c, seq_c, body_c = read_msg(sm)
                # learning_status_flags is at byte offset 26 in ClientConfig (bit 0 = LEARNING_STATUS_UNAVAILABLE).
                unavailable = ty_c == T_CONFIG and seq_c == 2 and len(body_c) == 46 and (body_c[26] & 1) != 0
                sm.sendall(frame(T_CLEAR_LEARNING, 3))
                ty_r, seq_r, body_r = read_msg(sm)
                check("ClearLearning on memory-only engine returns Cleared{ok: false}",
                      unavailable and ty_r == T_CLEARED and seq_r == 3 and body_r == b"\x00",
                      repr((unavailable, hex(ty_r), seq_r, body_r)))
            finally:
                sm.close()
        finally:
            mem.stop()


def list_words(seq, offset=0, limit=256):
    return frame(T_LIST_USER_WORDS, seq, struct.pack("<IH", offset, limit))


def import_words(seq, data, fmt=0, cols=0, dry_run=True):
    return frame(T_IMPORT_USER_WORDS, seq, struct.pack("<BBBI", fmt, cols, 1 if dry_run else 0, len(data)) + data)


def parse_import_result(b):
    """(code, valid_new, duplicate, invalid, over_cap, applied, [(line, reason)]) of ImportUserWordsResult."""
    code, valid_new, duplicate, invalid, over_cap, applied, n = struct.unpack_from("<BIIIIBH", b, 0)
    errs = [struct.unpack_from("<II", b, 20 + 8 * i) for i in range(n)]
    return code, valid_new, duplicate, invalid, over_cap, applied, errs


def inspect_reading(seq, query, left=""):
    q, l = query.encode("utf-8"), left.encode("utf-8")
    return frame(T_INSPECT_READING, seq, struct.pack("<I", len(q)) + q + struct.pack("<I", len(l)) + l)


def parse_inspect_result(b):
    """(code, learned_byte, truncated, [(reading, [(word, rank, source, rules, ctx, base, eff, weight, day)])])."""
    code, learned, truncated, n_groups = struct.unpack_from("<BBBH", b, 0)
    groups, i = [], 5
    for _ in range(n_groups):
        reading, i = utext(b, i)
        (n_cands,) = struct.unpack_from("<H", b, i)
        i += 2
        cands = []
        for _ in range(n_cands):
            word, i = utext(b, i)
            rank, source, rules, ctx, base, eff, weight, day = struct.unpack_from("<IBIBdddq", b, i)
            i += 42
            cands.append((word, rank, source, rules, ctx, base, eff, weight, day))
        groups.append((reading, cands))
    return code, learned, truncated, groups


def parse_words(b):
    """(version, (state, reason, total, unreadable, has_corrupt), [(unfinished, reading, word)]) of a UserWords body."""
    version, state, reason, total, unreadable, corrupt, n = struct.unpack_from("<QBBIIBH", b, 0)
    items, i = [], 21
    for _ in range(n):
        unfinished = b[i]
        reading, i = utext(b, i + 1)
        word, i = utext(b, i)
        items.append((unfinished, reading, word))
    return version, (state, reason, total, unreadable, corrupt), items


# For each message a connection of its own that says Hello, types one key and sends the message: what came back for the key and for the message. With
# "hide" its /proc entries are closed to everyone after the Hello, when the engine has let it in already.
WORDS_PROBE = ("import ctypes,socket,struct,sys\n"
               "def read(s):\n"
               " b=b''\n"
               " try:\n"
               "  while len(b)<16 or len(b)<struct.unpack_from('<I',b)[0]:\n"
               "   p=s.recv(65536)\n"
               "   if not p: return 'closed'\n"
               "   b+=p\n"
               " except ConnectionResetError: return 'closed'\n"
               " except socket.timeout: return 'silent'\n"
               " return hex(b[6])\n"
               "sock,hide,hello,key,*rest=sys.argv[1:]\n"
               "for m in rest:\n"
               " s=socket.socket(socket.AF_UNIX)\n s.settimeout(3)\n s.connect(sock)\n"
               " s.sendall(bytes.fromhex(hello))\n a=read(s)\n"
               " if hide=='hide': ctypes.CDLL(None).prctl(4,0,0,0,0)\n"
               " s.sendall(bytes.fromhex(key))\n b=read(s)\n s.sendall(bytes.fromhex(m))\n print(a,b,read(s))\n"
               " if hide=='hide': ctypes.CDLL(None).prctl(4,1,0,0,0)\n")


def words_probe(prefix, hide, sock, messages):
    """The lines of WORDS_PROBE, run behind `prefix`."""
    argv = prefix + [sys.executable, "-c", WORDS_PROBE, sock, "hide" if hide else "-", hello().hex(), key(2, 1, KIND_ESC).hex()] + [m.hex() for m in messages]
    r = subprocess.run(argv, capture_output=True, text=True, timeout=30)
    return r.stdout.split("\n")[:-1], r.stderr.strip()[-300:]


def user_words_checks():
    """docs/spec/user-words.md §6: the four messages on an engine with a file of words, and who may send them."""
    if not LINUX:
        return skip("the words the user added", "the learning folder opens on Linux only")
    home = os.path.join(TMP, "data-words")
    folder = os.path.join(home, "bopomola", "learning")
    for d in (home, os.path.join(home, "bopomola"), folder):
        os.mkdir(d, 0o700)
    path, head = os.path.join(folder, "userwords.tsv"), "#shanjie-userwords v1\n"
    one, two, junk = "ㄩㄝˋ ㄒㄧㄣ\t閱心\n", "ㄩㄝˋ ㄒㄧㄣ\t閱薪\n", "not a word\n"
    with open(path, "w", encoding="utf-8") as f:
        f.write(head + one + two + junk)
    e = Engine("words", home)
    mem = None
    try:
        s = e.wait_ready()
        if not s:
            return check("the engine with a file of words becomes ready within 90 s", False)

        def ask(m, conn=None):
            (conn or s).sendall(m)
            return read_msg(conn or s)

        def on_disk():
            return {n: file_bytes(os.path.join(folder, n)) for n in sorted(os.listdir(folder))}

        def change(ty, body):
            got = ask(frame(ty, 9, body))
            return got[2][0] if got[0] == T_USER_WORDS_DONE and got[1] == 9 and len(got[2]) == 1 else repr(got)

        ty, seq, body = ask(list_words(2))
        version, state, items = parse_words(body) if ty == T_USER_WORDS else (0, ty, [])
        check("ListUserWords gives the words, the one added last first, and what else is in the file",
              seq == 2 and state == (1, 0, 2, 1, 0) and items == [(0, "ㄩㄝˋ ㄒㄧㄣ", "閱薪"), (0, "ㄩㄝˋ ㄒㄧㄣ", "閱心")], repr((seq, state, len(items))))
        for what, m in [("limit 0", list_words(3, limit=0)), ("an offset past the end", list_words(3, offset=0xFFFFFFFF))]:
            ty, seq, body = ask(m)
            check(f"ListUserWords with {what} gives the state and no word", ty == T_USER_WORDS and parse_words(body) == (version, state, []), hex(ty))

        six = [list_words(3), frame(T_REMOVE_USER_WORD, 3, struct.pack("<QI", version, 0)),
               frame(T_DISCARD_UNREADABLE, 3, struct.pack("<QB", version, 1)), frame(T_CLEAR_USER_WORDS, 3),
               import_words(3, "ㄩㄝˋ ㄒㄧㄣ\t閱新\n".encode("utf-8"), 1, 1, True),
               inspect_reading(3, "ㄩㄝˋ ㄒㄧㄣ")]
        before = on_disk()
        got, why = words_probe([], False, e.sock, six[:1])
        check("control: another program of this account gets the list", got == ["0x81 0x85 0x8b"], repr((got, why)))
        other = ["sudo", "-n", "unshare", "--mount", "sudo", "-n", "-u", pwd.getpwuid(os.getuid()).pw_name]
        if not shutil.which("sudo") or subprocess.run(other + ["true"], capture_output=True).returncode != 0:
            skip("a peer with mounts of its own", "no passwordless sudo to make a mount namespace")
        else:
            got, why = words_probe(other, False, e.sock, six)
            check("a peer with mounts of its own types, and is closed at each of the six user-words/inspect messages", got == ["0x81 0x85 closed"] * 6, repr((got, why)))
        got, why = words_probe([], True, e.sock, six)
        check("so is a peer whose mount namespace cannot be read", got == ["0x81 0x85 closed"] * 6, repr((got, why)))
        ty, _, body = ask(list_words(4))
        check("neither changes the list or a file", ty == T_USER_WORDS and parse_words(body) == (version, state, items) and on_disk() == before)
        s2 = e.session()
        s2.sendall(frame(T_LIST_USER_WORDS, 2, struct.pack("<IH", 0, 257)))
        check("ListUserWords with a limit of 257 is dropped", closed_without_answer(s2))
        s2.close()

        # > 64 KiB frame cap enforcement: non-import and > MAX_IMPORT_FRAME_LEN are dropped; > 64 KiB ImportUserWords succeeds for same-mount peer.
        for label, raw_head in [
            ("post-Hello T_KEY > 64 KiB", struct.pack("<IHHQ", MAX_LEN + 1, PROTO, T_KEY, 2)),
            ("post-Hello T_IMPORT_USER_WORDS > MAX_IMPORT_FRAME_LEN", struct.pack("<IHHQ", MAX_IMPORT_FRAME_LEN + 1, PROTO, T_IMPORT_USER_WORDS, 2)),
        ]:
            sc = e.session()
            sc.sendall(raw_head)
            check(f"{label} is dropped before allocating", closed_without_answer(sc))
            sc.close()
        big_tsv = ("ㄩㄝˋ ㄒㄧㄣ\t閱心\n" * 3500).encode("utf-8")
        assert len(big_tsv) > MAX_LEN
        ty_big, seq_big, body_big = ask(import_words(10, big_tsv, 1, 1, True))
        big_res = parse_import_result(body_big) if ty_big == T_IMPORT_USER_WORDS_RESULT else None
        check("post-Hello > 64 KiB ImportUserWords dry-run succeeds for same-mount peer",
              ty_big == T_IMPORT_USER_WORDS_RESULT and seq_big == 10 and big_res == (0, 0, 3500, 0, 0, 0, []), repr((hex(ty_big), seq_big, big_res)))

        # Non-shares_mounts peer sending > 64 KiB ImportUserWords header is dropped without allocating.
        big_hdr_probe = struct.pack("<IHHQ", MAX_LEN + 128, PROTO, T_IMPORT_USER_WORDS, 3)
        got_big, why_big = words_probe([], True, e.sock, [big_hdr_probe])
        check("non-shares_mounts peer sending > 64 KiB ImportUserWords header is closed", got_big == ["0x81 0x85 closed"], repr((got_big, why_big)))

        # Manual single-word add (1-row TSV, dry_run=False).
        ty_add, seq_add, body_add = ask(import_words(11, "ㄩㄝˋ ㄒㄧㄣ\t閱新".encode("utf-8"), 1, 1, False))
        add_res = parse_import_result(body_add) if ty_add == T_IMPORT_USER_WORDS_RESULT else None
        ty_l, _, body_l = ask(list_words(12))
        _, _, items_after_add = parse_words(body_l) if ty_l == T_USER_WORDS else (0, None, [])
        check("manual single-word add applies and updates ListUserWords",
              ty_add == T_IMPORT_USER_WORDS_RESULT and seq_add == 11 and add_res == (0, 1, 0, 0, 0, 1, [])
              and (0, "ㄩㄝˋ ㄒㄧㄣ", "閱新") in items_after_add, repr((add_res, items_after_add)))

        # CSV dry-run + atomic commit.
        csv_data = "word,reading\n閱明,ㄩㄝˋ ㄇㄧㄥˊ\n閱新,ㄩㄝˋ ㄒㄧㄣ\n壞詞,bad\n".encode("utf-8")
        disk_before_dry = on_disk()
        ty_dry, seq_dry, body_dry = ask(import_words(13, csv_data, 0, 0, True))
        dry_res = parse_import_result(body_dry) if ty_dry == T_IMPORT_USER_WORDS_RESULT else None
        check("CSV dry-run reports counts and row error without mutating userwords.tsv",
              ty_dry == T_IMPORT_USER_WORDS_RESULT and seq_dry == 13
              and dry_res == (0, 1, 1, 1, 0, 0, [(4, 5)]) and on_disk() == disk_before_dry, repr(dry_res))
        ty_com, seq_com, body_com = ask(import_words(14, csv_data, 0, 0, False))
        com_res = parse_import_result(body_com) if ty_com == T_IMPORT_USER_WORDS_RESULT else None
        ty_l2, _, body_l2 = ask(list_words(15))
        _, _, items_after_com = parse_words(body_l2) if ty_l2 == T_USER_WORDS else (0, None, [])
        check("CSV atomic commit adds valid new row",
              ty_com == T_IMPORT_USER_WORDS_RESULT and seq_com == 14
              and com_res == (0, 1, 1, 1, 0, 1, [(4, 5)]) and (0, "ㄩㄝˋ ㄇㄧㄥˊ", "閱明") in items_after_com,
              repr((com_res, items_after_com)))

        # Privacy gate 5 (IMPORT_NOT_NOW) while composing with learn=False; Linux serve.rs keeps LearnAuth.read=True
        # so InspectReading returns code=0 with learned_byte=1 on the lock holder.
        sp = e.session()
        sp.sendall(key(2, 99, KIND_CHAR, ord("h"), learn=False))
        read_msg(sp)
        ty_priv, _, body_priv = ask(import_words(16, "ㄩㄝˋ ㄒㄧㄣ\t閱星".encode("utf-8"), 1, 1, True))
        priv_res = parse_import_result(body_priv) if ty_priv == T_IMPORT_USER_WORDS_RESULT else None
        ty_ip, _, body_ip = ask(inspect_reading(17, "ㄩㄝˋ ㄒㄧㄣ"))
        ip_res = parse_inspect_result(body_ip) if ty_ip == T_INSPECT_READING_RESULT else None
        sp.sendall(frame(T_RELEASE, 3, struct.pack("<Q", 99)))
        sp.close()
        time.sleep(0.05)
        check("privacy gate returns IMPORT_NOT_NOW (5) and InspectReading keeps learned_byte=1 during learn=False composition",
              priv_res == (5, 0, 0, 0, 0, 0, []) and ip_res is not None and ip_res[0] == 0 and ip_res[1] == 1,
              repr((priv_res, ip_res[:3] if ip_res else None)))

        # Homophone inspector after private composition released: returns user word with source=3 and learning_read=1.
        ty_ins, seq_ins, body_ins = ask(inspect_reading(18, "ㄩㄝˋ ㄒㄧㄣ", "前"))
        ins_res = parse_inspect_result(body_ins) if ty_ins == T_INSPECT_READING_RESULT else None
        found_user_word = bool(ins_res and ins_res[0] == 0 and ins_res[1] == 1 and any(
            c[0] == "閱新" and c[2] == 3 and c[1] >= 1 for _, cands in ins_res[3] for c in cands
        ))
        check("InspectReading returns ranked candidates including added user word with source=3",
              ty_ins == T_INSPECT_READING_RESULT and seq_ins == 18 and found_user_word,
              repr(ins_res[:3] if ins_res else hex(ty_ins)))

        # Restore initial 2-word + junk file state before existing Remove/Discard/Clear checks.
        change(T_CLEAR_USER_WORDS, b"")
        with open(path, "w", encoding="utf-8") as f:
            f.write(head + one + two + junk)
        change(T_DISCARD_UNREADABLE, struct.pack("<QB", 0, 1))
        ty, _, body = ask(list_words(19))
        version, state, items = parse_words(body)
        before = on_disk()

        # An engine without the lock of the folder has not opened the file.
        mem = Engine("mem-words", home)
        sm = mem.wait_ready()
        if sm:
            got = [ask(m, sm) for m in six[:4]]
            check("an engine that does not hold the files has no list, and says so to every change",
                  parse_words(got[0][2]) == (0, (0, 0, 0, 0, 0), []) and [(g[0], g[2]) for g in got[1:]] == [(T_USER_WORDS_DONE, b"\x07")] * 3 and on_disk() == before,
                  repr([(hex(g[0]), g[1]) for g in got]))
            ty_mi, _, body_mi = ask(six[4], sm)
            mem_imp = parse_import_result(body_mi) if ty_mi == T_IMPORT_USER_WORDS_RESULT else None
            ty_mq, _, body_mq = ask(six[5], sm)
            mem_ins = parse_inspect_result(body_mq) if ty_mq == T_INSPECT_READING_RESULT else None
            check("memory-only engine returns IMPORT_UNAVAILABLE (7) and InspectReading learned_byte=2 (learning_unavailable)",
                  mem_imp == (7, 0, 0, 0, 0, 0, []) and mem_ins is not None and mem_ins[0] == 0 and mem_ins[1] == 2,
                  repr((mem_imp, mem_ins[:3] if mem_ins else None)))
            sm.close()
        else:
            check("memory-only engine becomes ready within 90 s", False)

        check("RemoveUserWord takes the word at that place", change(T_REMOVE_USER_WORD, struct.pack("<QI", version, 1)) == 0
              and file_bytes(path) == (head + two + junk).encode())
        check("the list that was shown before is refused with 8", change(T_REMOVE_USER_WORD, struct.pack("<QI", version, 0)) == 8
              and change(T_DISCARD_UNREADABLE, struct.pack("<QB", version, 1)) == 8 and file_bytes(path) == (head + two + junk).encode())
        version = parse_words(ask(list_words(5))[2])[0]
        check("DiscardUnreadable deletes the line that is not a word", change(T_DISCARD_UNREADABLE, struct.pack("<QB", version, 1)) == 0
              and file_bytes(path) == (head + two).encode())
        check("ClearUserWords deletes the file", change(T_CLEAR_USER_WORDS, b"") == 0 and not os.path.exists(path)
              and parse_words(ask(list_words(6))[2])[1] == (1, 0, 0, 0, 0))
        s.close()
    finally:
        e.stop()
        if mem:
            mem.stop()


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


def write_atomic(path, data, mode=0o600):
    """Atomically writes `data` (bytes or str) to `path` with `mode` so the 2-poll Stamp watcher sees a new inode."""
    raw = data.encode("utf-8") if isinstance(data, str) else data
    tmp = f"{path}.tmp.{os.getpid()}.{time.time_ns()}"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(raw)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def wait_until(pred, limit=10.0, step=0.35):
    deadline = time.time() + limit
    last = None
    while time.time() < deadline:
        ok, last = pred()
        if ok:
            return True, last
        time.sleep(step)
    return False, last


def parity_w2_checks():
    """LINUX-W2-PARITY: real-engine E2E for Shuangpin schemes 0/1/2, rebuild retention, fail-closed .dat, PackMedical,
    PackLegal, and EnglishRawPreedit."""
    # Custom scheme mapping q; -> ㄅㄧㄥ (whereas Microsoft maps q; -> ㄑㄧㄥ).
    custom_json = '{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ","h":"ㄏ","q":"ㄅ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"],"hk":["ㄏㄠ"],"q;":["ㄅㄧㄥ"]}}'
    bing_chars = set("並兵冰病併秉餅柄丙屏")
    qing_chars = set("請清輕青情晴頃慶親")

    # 1. Shuangpin engine: starts on ShuangpinScheme=2 with MISSING .dat -> must fail closed to Microsoft (0).
    d_sp = os.path.join(TMP, "data-w2-sp")
    os.makedirs(d_sp)
    sp = Engine("w2-sp", d_sp, settings="Layout=2\nShuangpinScheme=2\n")
    try:
        s = sp.wait_ready()
        if not s:
            check("w2-sp engine becomes ready within 90 s", False)
            return
        t = Typist(s)
        conf_path = os.path.join(sp.config, "bopomola", "settings.conf")
        dat_path = os.path.join(sp.config, "bopomola", "shuangpin-custom.dat")

        _, got = t.type_letters_commit("nihk")
        _, q_miss = t.type_letters_commit("q;")
        check("Layout=2 ShuangpinScheme=2 missing .dat fails closed to Microsoft (nihk->你好, q;->ㄑㄧㄥ)",
              got == "你好" and bool(q_miss) and q_miss[0] in qing_chars, repr((got, q_miss)))

        # Hot-reload to Scheme=1 (GB/T 34947-2017: ao=c, so nihc->你好 and nihk!=你好).
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=1\n")
        ok, got = wait_until(lambda: (lambda c: (c == "你好", c))(t.type_letters_commit("nihc")[1]))
        _, nihk_gb = t.type_letters_commit("nihk")
        check("Layout=2 ShuangpinScheme=1 (GB) hot-reloads and decodes nihc->你好 (nihk!=你好)",
              ok and nihk_gb != "你好", repr((got, nihk_gb)))

        # Hot-reload back from Scheme=1 (GB) to explicit Scheme=0 (Microsoft), waiting for config_gen bump.
        gen_before_ms = t.get_config()[0]
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=0\n")
        ok_ms_gen, cfg_ms = wait_until(lambda: (lambda c: (c is not None and c[0] > gen_before_ms, c))(t.get_config()))
        _, nihk_ms = t.type_letters_commit("nihk")
        _, q_ms = t.type_letters_commit("q;")
        check("Layout=2 ShuangpinScheme=0 (Microsoft) hot-reloads from GB (nihk->你好, q;->ㄑㄧㄥ)",
              ok_ms_gen and nihk_ms == "你好" and bool(q_ms) and q_ms[0] in qing_chars,
              repr((cfg_ms, nihk_ms, q_ms)))

        # Hot-reload to Scheme=2 with valid custom .dat (q; -> ㄅㄧㄥ).
        write_atomic(dat_path, custom_json, 0o600)
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=2\nShuangpinCustomGen=1\n")
        ok, q_custom = wait_until(lambda: (lambda c: (bool(c) and c[0] in bing_chars, c))(t.type_letters_commit("q;")[1]))
        check("Layout=2 ShuangpinScheme=2 valid custom .dat hot-reloads (q;->ㄅㄧㄥ)", ok, repr(q_custom))

        # Rebuild under ShuangpinScheme=2 triggered by PackMedical=1 must retain the custom keymap.
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=2\nShuangpinCustomGen=1\nPackMedical=1\n")
        ok_rb, cfg = wait_until(lambda: (lambda c: (c is not None and (c[2] & 32) != 0, c))(t.get_config()))
        _, q_after_rb = t.type_letters_commit("q;")
        check("Layout=2 ShuangpinScheme=2 rebuild (PackMedical=1) retains custom scheme (q;->ㄅㄧㄥ)",
              ok_rb and bool(q_after_rb) and q_after_rb[0] in bing_chars, repr((cfg, q_after_rb)))

        # Fail-closed on corrupt .dat (bumped gen -> falls back to Microsoft without crashing).
        write_atomic(dat_path, "{not a valid shuangpin scheme", 0o600)
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=2\nShuangpinCustomGen=2\nPackMedical=1\n")
        ok_corrupt, q_corrupt = wait_until(lambda: (lambda c: (bool(c) and c[0] in qing_chars, c))(t.type_letters_commit("q;")[1]))
        _, nihk_corrupt = t.type_letters_commit("nihk")
        check("Layout=2 ShuangpinScheme=2 corrupt .dat fails closed to Microsoft (q;->ㄑㄧㄥ, nihk->你好)",
              ok_corrupt and nihk_corrupt == "你好", repr((q_corrupt, nihk_corrupt)))

        # Fail-closed on symlink .dat pointing to a valid scheme (must refuse symlink and stay on Microsoft).
        gen_before = t.get_config()[0]
        outside = os.path.join(TMP, "outside-valid.dat")
        write_atomic(outside, custom_json, 0o600)
        os.unlink(dat_path)
        os.symlink(outside, dat_path)
        write_atomic(conf_path, "Layout=2\nShuangpinScheme=2\nShuangpinCustomGen=3\nPackMedical=1\n")
        ok_sym_gen, cfg_sym = wait_until(lambda: (lambda c: (c is not None and c[0] > gen_before, c))(t.get_config()))
        _, q_sym = t.type_letters_commit("q;")
        check("Layout=2 ShuangpinScheme=2 symlink .dat fails closed to Microsoft (q;->ㄑㄧㄥ)",
              ok_sym_gen and bool(q_sym) and q_sym[0] in qing_chars, repr((cfg_sym, q_sym)))

        t.s.close()
    finally:
        sp.stop()

    # 2. PackMedical=1, PackLegal=1, PackAstro=1, PackAcgmeme=1, and EnglishRawPreedit=1 on standard layout engine.
    d_pk = os.path.join(TMP, "data-w2-packs")
    os.makedirs(d_pk)
    pk = Engine("w2-packs", d_pk, settings="PackMedical=1\nPackLegal=1\nPackAstro=1\nPackAcgmeme=1\nEnglishRawPreedit=1\n")
    try:
        s = pk.wait_ready()
        if not s:
            check("w2-packs engine becomes ready within 90 s", False)
            return
        t = Typist(s)
        conf_path = os.path.join(pk.config, "bopomola", "settings.conf")
        cfg = t.get_config()
        check("PackMedical=1, PackLegal=1, PackAstro=1, PackAcgmeme=1 load bits 32, 64, 128, 256 in ClientConfig.loaded_packs_mask",
              cfg is not None and (cfg[2] & 32) != 0 and (cfg[2] & 64) != 0 and (cfg[2] & 128) != 0 and (cfg[2] & 256) != 0, repr(cfg))

        # Verify actual medical, legal, and astro pack words decode on the engine.
        med_out = t.sentence("ㄅㄧㄥˋ ㄌㄧˋ ㄓㄞ ㄧㄠˋ", learn=False)
        leg_out = t.sentence("ㄗㄨㄟˋ ㄒㄧㄥˊ ㄈㄚˇ ㄉㄧㄥˋ", learn=False)
        ast_out = t.sentence("ㄉㄚˋ ㄚ ㄦˇ ㄎㄜˋ ㄋㄚˋ", learn=False)
        check("PackMedical=1 decodes medical pack term 病歷摘要", med_out == "病歷摘要", repr(med_out))
        check("PackLegal=1 decodes legal pack term 罪刑法定", leg_out == "罪刑法定", repr(leg_out))
        check("PackAstro=1 decodes astro pack term 大阿爾克那", ast_out == "大阿爾克那", repr(ast_out))
        acg_out = t.sentence(ACGMEME_QUOTE_READING, learn=False)
        check("PackAcgmeme=1 decodes acgmeme pack quote 流著人類的血嗎", acg_out == "流著人類的血嗎", repr(acg_out))

        # EnglishRawPreedit=1 shows raw ASCII keycap 'h' instead of zhuyin 'ㄘ' for an incomplete syllable.
        o_raw = t.key(KIND_CHAR, ord("h"), learn=False)
        t.key(KIND_ESC, 0, learn=False)
        check("EnglishRawPreedit=1 shows raw keycap 'h' in preedit for unfinished syllable",
              o_raw is not None and o_raw[2] == "h", repr(o_raw))

        # Hot-reload off: PackMedical=0, PackLegal=0, PackAstro=0, PackAcgmeme=0, EnglishRawPreedit=0.
        write_atomic(conf_path, "PackMedical=0\nPackLegal=0\nPackAstro=0\nPackAcgmeme=0\nEnglishRawPreedit=0\n")
        ok_off, cfg_off = wait_until(lambda: (lambda c: (c is not None and (c[2] & (32 | 64 | 128 | 256)) == 0, c))(t.get_config()))
        o_bopo = t.key(KIND_CHAR, ord("h"), learn=False)
        t.key(KIND_ESC, 0, learn=False)
        check("Hot-reload PackMedical=0 PackLegal=0 PackAstro=0 PackAcgmeme=0 EnglishRawPreedit=0 clears pack bits and restores zhuyin preedit 'ㄘ'",
              ok_off and o_bopo is not None and o_bopo[2] == "ㄘ", repr((cfg_off, o_bopo)))
        acg_off = t.sentence(ACGMEME_QUOTE_READING, learn=False)
        check("Hot-reload PackAcgmeme=0 no longer decodes the acgmeme quote 流著人類的血嗎", acg_off is not None and len(acg_off) == 7 and acg_off != "流著人類的血嗎", repr(acg_off))
        t.s.close()
    finally:
        pk.stop()


def label_cell(o, slot):
    """The cell of the answer `o` where the front ends draw label number `slot` (0 is the first; docs/spec/linux.md §4, §7.7)."""
    return o[3] // 9 * 9 + slot


def expanded_labels_checks():
    """An expanded list in a real engine, the grid and the three columns: on the second row, `2` sends the candidate its label stands on, and
    so does `s` with SelectionKeys=1."""
    for scheme, vertical, expand, onward in ((2, 0, KIND_DOWN, KIND_DOWN), (1, 1, KIND_TAB, KIND_RIGHT)):
        name = f"KeyScheme={scheme} CandidateVertical={vertical}, expanded"
        data = os.path.join(TMP, f"data-el{vertical}")
        os.makedirs(data)
        el = Engine(f"el{vertical}", data, settings=f"KeyScheme={scheme}\nCandidateVertical={vertical}\nSelectionKeys=1\n")
        try:
            s = el.wait_ready()
            if not s:
                check(f"{name}: the engine becomes ready within 90 s", False)
                continue
            t = Typist(s)
            for pick in "2s":
                t.type(keys_of("ㄧˋ"), learn=False)
                t.key(KIND_DOWN, 0, learn=False)
                o = t.key(expand, 0, learn=False)
                for _ in range(12):
                    if o is None or o[3] >= 9:
                        break
                    o = t.key(onward, 0, learn=False)
                ok = o is not None and 9 <= o[3] < 18 < len(o[4]) and t.last_keys == 1
                check(f"{name}: the selection is on the second row", ok, repr(o))
                if not ok:
                    break
                want = o[4][label_cell(o, 1)]
                t.key(KIND_CHAR, ord(pick), learn=False)
                sent = t.key(KIND_ENTER, 0, learn=False)
                check(f"{name}: {pick} sends the candidate it labels", sent is not None and sent[1] == want != "", repr((want, sent, o)))
            t.s.close()
        finally:
            el.stop()


def selection_keys_checks():
    """SelectionKeys (docs/spec/keys-and-composition.md §4.1.6) in a real engine, hot-reloaded: with 1 the answer of an open window says
    the letters pick (`candidate_keys`) and `s` does what `2` does; with 0 it says the digits, and `s` types ㄋ."""
    d_sk = os.path.join(TMP, "data-sk")
    os.makedirs(d_sk)
    sk = Engine("sk", d_sk, settings="")
    try:
        s = sk.wait_ready()
        if not s:
            check("sk engine becomes ready within 90 s", False)
            return
        t = Typist(s)
        conf_path = os.path.join(sk.config, "bopomola", "settings.conf")

        def probe(ch):
            """(labels without a window, the window, its labels, the answer to `ch` in it, its labels) over ㄋㄧˇ."""
            t.type(keys_of("ㄋㄧˇ"), learn=False)
            closed = t.last_keys
            win = t.key(KIND_DOWN, 0, learn=False)
            open_keys = t.last_keys
            o = t.key(KIND_CHAR, ord(ch), learn=False)
            after = t.last_keys
            for _ in range(4):
                t.key(KIND_ESC, 0, learn=False)
            return closed, win, open_keys, o, after

        for value in (0, 1, 0):
            if value or "SelectionKeys" in open(conf_path, encoding="utf-8").read():
                gen = t.get_config()[0]
                write_atomic(conf_path, f"SelectionKeys={value}\n")
                ok, cfg = wait_until(lambda: (lambda c: (c is not None and c[0] > gen, c))(t.get_config()), limit=15.0)
                check(f"SelectionKeys={value} hot-reloads", ok, repr(cfg))
            closed, win, open_keys, o, after = probe("s")
            opened = win is not None and win[3] == 0 and len(win[4]) >= 2
            check(f"SelectionKeys={value}: an open window says which keys pick, a closed one says 0", opened and (closed, open_keys, after) == (0, value, 0),
                  repr((win, closed, open_keys, after)))
            by_digit = probe("2")[3]
            if value:
                check("SelectionKeys=1: s picks the second candidate, as 2 does", opened and o == by_digit and o[2] != win[2], repr((win, o, by_digit)))
            else:
                check("SelectionKeys=0: s types ㄋ behind the composition", opened and o is not None and o[2] == win[2] + "ㄋ" and by_digit[2] != win[2],
                      repr((win, o, by_digit)))
        t.s.close()
    finally:
        sk.stop()


def candidate_forward_checks():
    """LINUX-PARITY-1: real-engine E2E for CandidateForward across KeyScheme 2 (default), 0 (Mac), 1 (MS), and Layout=2."""
    def clear_comp(t):
        for _ in range(3):
            o = t.key(KIND_ESC, 0, learn=False)
            if o is not None and o[2] == "" and not o[4]:
                break

    def open_window(t, back, opener):
        t.type(keys_of("ㄋㄧˇ ㄏㄠˇ"), learn=False)
        for _ in range(back):
            t.key(KIND_LEFT, 0, learn=False)
        return t.key(opener, 0, learn=False)

    def reload_conf(t, conf_path, content, extra_pred=None):
        gen_before = t.get_config()[0]
        write_atomic(conf_path, content)
        return wait_until(
            lambda: (lambda c: (c is not None and c[0] > gen_before and (extra_pred is None or extra_pred(c)), c))(t.get_config()),
            limit=15.0,
        )

    d_cf = os.path.join(TMP, "data-cf")
    os.makedirs(d_cf)
    cf = Engine("cf", d_cf, settings="")
    try:
        s = cf.wait_ready()
        if not s:
            check("cf engine becomes ready within 90 s", False)
            return
        t = Typist(s)
        conf_path = os.path.join(cf.config, "bopomola", "settings.conf")
        try:
            # 1. Cold-start default (KeyScheme=2, Layout=0, CandidateForward=0): targets left of cursor.
            for opener_name, opener in [("Space", KIND_SPACE), ("Down", KIND_DOWN)]:
                o = open_window(t, 1, opener)
                clear_comp(t)
                check(f"KeyScheme=2 default CandidateForward=0 {opener_name} at 你｜好 targets 你",
                      o is not None and o[3] == 0 and bool(o[4]) and o[4][0] == "你" and "好" not in o[4], repr(o))
            o_end = open_window(t, 0, KIND_SPACE)
            clear_comp(t)
            check("KeyScheme=2 default CandidateForward=0 Space at 你好｜ lists multi-char candidates, not single-char 好",
                  o_end is not None and o_end[3] == 0 and bool(o_end[4]) and len(o_end[4][0]) >= 2 and o_end[4][0] != "好",
                  repr(o_end))

            # 2. Hot-reload CandidateForward=1 under KeyScheme=2: Space & Down target 好 at 你｜好 (pick moves cursor to 2) and at 你好｜.
            ok_on, cfg_on = reload_conf(t, conf_path, "CandidateForward=1\n")
            check("KeyScheme=2 hot-reload CandidateForward=1 bumps config_gen", ok_on, repr(cfg_on))
            for opener_name, opener in [("Space", KIND_SPACE), ("Down", KIND_DOWN)]:
                o = open_window(t, 1, opener)
                cur_open = t.last_cursor
                p = t.pick(1, learn=False)
                cur_pick = t.last_cursor
                clear_comp(t)
                check(f"KeyScheme=2 CandidateForward=1 {opener_name} at 你｜好 targets 好 and pick moves cursor to 2",
                      o is not None and o[3] == 0 and len(o[4]) >= 2 and o[4][0] == "好" and "你" not in o[4]
                      and cur_open == 1 and p is not None and len(p[2]) == 2 and cur_pick == 2,
                      repr((o, cur_open, p, cur_pick)))
            for opener_name, opener in [("Space", KIND_SPACE), ("Down", KIND_DOWN)]:
                o = open_window(t, 0, opener)
                clear_comp(t)
                check(f"KeyScheme=2 CandidateForward=1 {opener_name} at 你好｜ targets last char 好",
                      o is not None and o[3] == 0 and bool(o[4]) and o[4][0] == "好" and "你好" not in o[4] and "妳好" not in o[4], repr(o))

            # 3. Hot-reload CandidateForward=0 under KeyScheme=2 restores left-of-cursor selection.
            ok_off, cfg_off = reload_conf(t, conf_path, "CandidateForward=0\n")
            for opener_name, opener in [("Space", KIND_SPACE), ("Down", KIND_DOWN)]:
                o = open_window(t, 1, opener)
                clear_comp(t)
                check(f"KeyScheme=2 hot-reload CandidateForward=0 {opener_name} at 你｜好 restores 你",
                      ok_off and o is not None and o[3] == 0 and bool(o[4]) and o[4][0] == "你" and "好" not in o[4],
                      repr((cfg_off, o)))

            # 4. KeyScheme=0 (Mac) + CandidateForward=1: Space & Down at 你｜好 target 好 and pick moves cursor to 2.
            ok_mac, cfg_mac = reload_conf(t, conf_path, "KeyScheme=0\nCandidateForward=1\n")
            for opener_name, opener in [("Space", KIND_SPACE), ("Down", KIND_DOWN)]:
                o = open_window(t, 1, opener)
                p = t.pick(1, learn=False)
                cur_pick = t.last_cursor
                clear_comp(t)
                check(f"KeyScheme=0 CandidateForward=1 {opener_name} at 你｜好 targets 好 and pick moves cursor to 2",
                      ok_mac and o is not None and o[3] == 0 and len(o[4]) >= 2 and o[4][0] == "好" and "你" not in o[4]
                      and p is not None and len(p[2]) == 2 and cur_pick == 2,
                      repr((cfg_mac, o, p, cur_pick)))

            # 5. KeyScheme=1 (MS): Down targets 好 regardless of CandidateForward (0 or 1), Space still inserts half-width space.
            ok_ms0, cfg_ms0 = reload_conf(t, conf_path, "KeyScheme=1\nCandidateForward=0\n")
            o_ms0 = open_window(t, 1, KIND_DOWN)
            clear_comp(t)
            ok_ms1, cfg_ms1 = reload_conf(t, conf_path, "KeyScheme=1\nCandidateForward=1\n")
            o_ms1 = open_window(t, 1, KIND_DOWN)
            clear_comp(t)
            o_ms1_sp = open_window(t, 1, KIND_SPACE)
            clear_comp(t)
            check("KeyScheme=1 Down targets 好 regardless of CandidateForward and Space inserts space",
                  ok_ms0 and o_ms0 is not None and o_ms0[3] == 0 and bool(o_ms0[4]) and o_ms0[4][0] == "好"
                  and ok_ms1 and o_ms1 is not None and o_ms1[3] == 0 and bool(o_ms1[4]) and o_ms1[4][0] == "好"
                  and o_ms1_sp is not None and o_ms1_sp[3] < 0 and o_ms1_sp[2] == "你 好",
                  repr((cfg_ms0, o_ms0, cfg_ms1, o_ms1, o_ms1_sp)))

            # 6. Layout=2 (Shuangpin) + CandidateForward=1: unaffected (nihk -> 你好).
            ok_sp, cfg_sp = reload_conf(t, conf_path, "KeyScheme=2\nLayout=2\nCandidateForward=1\n", extra_pred=lambda c: c[1] == 2)
            _, got_sp = t.type_letters_commit("nihk", learn=False)
            check("Layout=2 CandidateForward=1 is unaffected (nihk->你好)",
                  ok_sp and got_sp == "你好", repr((cfg_sp, got_sp)))
        finally:
            t.s.close()
    finally:
        cf.stop()


def shift_enter_commit_only_checks():
    """LINUX-PARITY-5: real-engine --socket E2E for ShiftEnterCommitOnly across Zhuyin (KeyScheme=2/1),
    modifiers, empty passthrough, multi-context SEC-01 & rc==2 SEC-02 soundness, Hanyu Pinyin (Layout=3), and restore."""
    def clear_comp(t):
        for _ in range(3):
            o = t.key(KIND_ESC, 0, learn=False)
            if o is not None and o[2] == "" and not o[4]:
                break

    def hk4g4_shift_enter(t):
        clear_comp(t)
        t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
        o = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
        if o is None or o[2] != "":
            clear_comp(t)
        return o

    def pinyin_ni_shift_enter(t):
        clear_comp(t)
        t.type([(KIND_CHAR, ord("n")), (KIND_CHAR, ord("i"))], learn=False)
        o = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
        if o is None or o[2] != "":
            clear_comp(t)
        return o

    def reload_conf(t, conf_path, content, extra_pred=None):
        gen_before = t.get_config()[0]
        write_atomic(conf_path, content)
        return wait_until(
            lambda: (lambda c: (c is not None and c[0] > gen_before and (extra_pred is None or extra_pred(c)), c))(t.get_config()),
            limit=15.0,
        )

    d_se = os.path.join(TMP, "data-se")
    os.makedirs(d_se)
    se = Engine("se", d_se, settings="")
    try:
        s = se.wait_ready()
        if not s:
            check("se engine becomes ready within 90 s", False)
            return
        t = Typist(s, ctx=1, seq=10)
        t2 = Typist(s, ctx=2, seq=50000)
        conf_path = os.path.join(se.config, "bopomola", "settings.conf")
        try:
            # 1. Default (ShiftEnterCommitOnly=0, Layout=0): hk4g4 + Shift+Enter -> handled=False, commit="測試".
            o0 = hk4g4_shift_enter(t)
            check("ShiftEnterCommitOnly=0 default: hk4g4 + Shift+Enter commits 測試 with handled=False",
                  o0 is not None and o0[0] == 0 and o0[1] == "測試" and o0[2] == "", repr(o0))

            # 2. Hot-reload ONLY ShiftEnterCommitOnly=1 (no Settings field changed).
            write_atomic(conf_path, "ShiftEnterCommitOnly=1\n")
            ok_on, o1 = wait_until(
                lambda: (lambda o: (o is not None and o[0] == 1 and o[1] == "測試" and o[2] == "", o))(hk4g4_shift_enter(t)),
                limit=10.0,
            )
            check("ShiftEnterCommitOnly=1 hot-reload (only setting changed): hk4g4 + Shift+Enter commits 測試 with handled=True",
                  ok_on, repr(o1))

            # 3. Empty composition Shift+Enter passes through untouched.
            o_empty = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            check("ShiftEnterCommitOnly=1: empty composition Shift+Enter passes through (handled=False)",
                  o_empty is not None and o_empty[0] == 0 and o_empty[1] == "" and o_empty[2] == "", repr(o_empty))

            # 4. Candidate window open under KeyScheme=2: Shift+Enter picks without corrupting behavior.
            clear_comp(t)
            t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
            o_down = t.key(KIND_DOWN, 0, learn=False)
            o_cand_se = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            clear_comp(t)
            check("ShiftEnterCommitOnly=1 KeyScheme=2: candidate window Shift+Enter picks cleanly (no commit, window closes)",
                  o_down is not None and o_down[3] >= 0 and bool(o_down[4])
                  and o_cand_se is not None and o_cand_se[0] == 1 and o_cand_se[1] == ""
                  and o_cand_se[2] != "" and o_cand_se[3] < 0,
                  repr((o_down, o_cand_se)))

            # 5. CapsLock+Shift+Enter and Ctrl+Shift+Enter are not hijacked.
            for mod_name, mod_bits in [("CapsLock+Shift+Enter", MOD_SHIFT | MOD_CAPS), ("Ctrl+Shift+Enter", MOD_SHIFT | MOD_CONTROL)]:
                clear_comp(t)
                t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
                o_mod = t.key(KIND_ENTER, 0, learn=False, mods=mod_bits)
                clear_comp(t)
                check(f"ShiftEnterCommitOnly=1: {mod_name} is not hijacked (handled=False, preedit intact)",
                      o_mod is not None and o_mod[0] == 0 and o_mod[1] == "" and o_mod[2] == "測試", repr(o_mod))

            # 6. Multi-context (SEC-01) and owner rc==2 Pick (SEC-02) preserve composing_ctx=Some(1).
            clear_comp(t)
            t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
            o_other_pick = t2.pick(0, learn=False)
            o_other_page = t2.page(1)
            o_other_ascii = t2.set_ascii(True, learn=False)
            # First out-of-range Pick may catch up owed prediction; second is guaranteed rc==2 (core_error, preedit=[]).
            _ = t.pick(999, learn=False)
            o_rc2 = t.pick(999, learn=False)
            o_after_sec = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            clear_comp(t)
            check("ShiftEnterCommitOnly=1 SEC-01/SEC-02: non-owner Pick/Page/SetAscii and owner rc==2 Pick preserve composing_ctx",
                  o_other_pick is not None and o_other_pick[2] == ""
                  and o_other_page is not None and o_other_page[2] == ""
                  and o_other_ascii is not None and o_other_ascii[2] == ""
                  and o_rc2 is not None and o_rc2[0] == 0 and o_rc2[2] == ""
                  and o_after_sec is not None and o_after_sec[0] == 1 and o_after_sec[1] == "測試" and o_after_sec[2] == "",
                  repr((o_other_pick, o_other_page, o_other_ascii, o_rc2, o_after_sec)))

            # 7. Candidate window open under KeyScheme=1 (K23): closes candidate window without picking (preedit preserved).
            ok_ks1, cfg_ks1 = reload_conf(t, conf_path, "KeyScheme=1\nShiftEnterCommitOnly=1\n")
            clear_comp(t)
            t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
            o_down_ms = t.key(KIND_DOWN, 0, learn=False)
            o_k23 = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            clear_comp(t)
            check("ShiftEnterCommitOnly=1 KeyScheme=1 (K23): candidate window Shift+Enter closes window without picking",
                  ok_ks1 and o_down_ms is not None and o_down_ms[3] >= 0
                  and o_k23 is not None and o_k23[0] == 1 and o_k23[1] == "" and o_k23[2] == "測試" and o_k23[3] < 0,
                  repr((cfg_ks1, o_down_ms, o_k23)))

            # 8. Layout=3 (Hanyu Pinyin): ShiftEnterCommitOnly=0 preserves preedit; ShiftEnterCommitOnly=1 commits "ni".
            ok_py0, cfg_py0 = reload_conf(t, conf_path, "Layout=3\nKeyScheme=2\nShiftEnterCommitOnly=0\n", extra_pred=lambda c: c[1] == 3)
            clear_comp(t)
            t.type([(KIND_CHAR, ord("n")), (KIND_CHAR, ord("i"))], learn=False)
            o_py0 = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            clear_comp(t)
            check("Layout=3 ShiftEnterCommitOnly=0: ni + Shift+Enter keeps preedit intact (handled=True, commit='')",
                  ok_py0 and o_py0 is not None and o_py0[0] == 1 and o_py0[1] == "" and o_py0[2] != "",
                  repr((cfg_py0, o_py0)))

            write_atomic(conf_path, "Layout=3\nKeyScheme=2\nShiftEnterCommitOnly=1\n")
            ok_py1, o_py1 = wait_until(
                lambda: (lambda o: (o is not None and o[0] == 1 and o[1] == "ni" and o[2] == "", o))(pinyin_ni_shift_enter(t)),
                limit=10.0,
            )
            check("Layout=3 ShiftEnterCommitOnly=1: ni + Shift+Enter commits 'ni' with handled=True",
                  ok_py1, repr(o_py1))
            o_py_empty = t.key(KIND_ENTER, 0, learn=False, mods=MOD_SHIFT)
            check("Layout=3 ShiftEnterCommitOnly=1: empty Shift+Enter passes through (handled=False)",
                  o_py_empty is not None and o_py_empty[0] == 0 and o_py_empty[1] == "" and o_py_empty[2] == "",
                  repr(o_py_empty))

            # 9. Restore Layout=0, KeyScheme=2, ShiftEnterCommitOnly=0.
            ok_rest, cfg_rest = reload_conf(t, conf_path, "Layout=0\nKeyScheme=2\nShiftEnterCommitOnly=0\n", extra_pred=lambda c: c[1] == 0)
            o_rest = hk4g4_shift_enter(t)
            check("Restore Layout=0 KeyScheme=2 ShiftEnterCommitOnly=0: hk4g4 + Shift+Enter returns handled=False",
                  ok_rest and o_rest is not None and o_rest[0] == 0 and o_rest[1] == "測試" and o_rest[2] == "",
                  repr((cfg_rest, o_rest)))
        finally:
            t.s.close()
    finally:
        se.stop()


def diag_checks():
    """LINUX-PARITY-6: real-engine --socket E2E for T_GET_DIAG (initial empty, non-owner SetAscii ignored,
    owner SetAscii + settings_reload recorded R2-cleanly, DiagLog=0/1 clear_gen bumps)."""
    diag_line_re = re.compile(
        r"^(?:t=\d+ event=ascii tag=(?:ascii_on|ascii_off)"
        r"|t=\d+ event=settings_reload gen=\d+ scheme=[012] rerank=[01] packs=\d+ rebuild_ok=[01]"
        r"|t=\d+ event=opencc_load ok=0)$"
    )

    def valid_linux_diag_text(s):
        if not s or not s.endswith("\n"):
            return False
        if not all(ch == "\n" or (0x20 <= ord(ch) <= 0x7E) for ch in s):
            return False
        lines = s.splitlines()
        return len(lines) >= 2 and lines[0] == "shanjie-host diag" and all(diag_line_re.match(ln) for ln in lines[1:])

    d_dg = os.path.join(TMP, "data-diag")
    os.makedirs(d_dg)
    dg = Engine("diag", d_dg, settings="DiagLog=1\n")
    try:
        s = dg.wait_ready()
        if not s:
            check("diag engine becomes ready within 90 s", False)
            return
        t = Typist(s, ctx=1, seq=10)
        t2 = Typist(s, ctx=2, seq=2000)
        conf_path = os.path.join(dg.config, "bopomola", "settings.conf")
        try:
            # 1. Initial DiagLog=1 has empty buffer.
            d0 = t.get_diag()
            check("T_GET_DIAG initial DiagLog=1 returns empty=True",
                  d0 is not None and d0[1] is True and d0[2] == "", repr(d0))
            if d0 is None:
                return
            g0 = d0[0]

            # 2. Non-owner SetAscii does not record event=ascii (SEC-04).
            t.type(keys_of("ㄘㄜˋ ㄕˋ"), learn=False)
            _ = t2.set_ascii(True, learn=False)
            d_nonowner = t.get_diag()
            check("T_GET_DIAG: non-owner SetAscii does not record event=ascii",
                  d_nonowner is not None and d_nonowner[1] is True and d_nonowner[2] == "", repr(d_nonowner))

            # 3. Owner SetAscii records event=ascii R2-cleanly with zero typed text.
            _ = t.set_ascii(True, learn=False)
            _ = t.set_ascii(False, learn=False)
            _ = t.key(KIND_ENTER, 0, learn=False)
            d_ascii = t.get_diag()
            check("T_GET_DIAG: owner SetAscii records printable ASCII event=ascii with zero typed text",
                  d_ascii is not None and d_ascii[0] == g0 and d_ascii[1] is False
                  and valid_linux_diag_text(d_ascii[2])
                  and "event=ascii" in d_ascii[2] and "tag=ascii_on" in d_ascii[2] and "tag=ascii_off" in d_ascii[2]
                  and "測" not in d_ascii[2] and "試" not in d_ascii[2] and "hk4" not in d_ascii[2],
                  repr(d_ascii))

            # 4. Settings reload records event=settings_reload R2-cleanly.
            write_atomic(conf_path, "DiagLog=1\nPrediction=0\n")
            ok_rel, d_rel = wait_until(
                lambda: (lambda d: (d is not None and d[1] is False and "event=settings_reload" in d[2], d))(t.get_diag()),
                limit=10.0,
            )
            check("T_GET_DIAG: settings reload records printable ASCII event=settings_reload with zero typed text",
                  ok_rel and valid_linux_diag_text(d_rel[2])
                  and "測" not in d_rel[2] and "試" not in d_rel[2] and "hk4" not in d_rel[2],
                  repr(d_rel))

            # 5. Toggling DiagLog=0 clears buffer and bumps clear_gen.
            write_atomic(conf_path, "DiagLog=0\nPrediction=0\n")
            ok_off, d_off = wait_until(
                lambda: (lambda d: (d is not None and d[0] > g0 and d[1] is True and d[2] == "", d))(t.get_diag()),
                limit=10.0,
            )
            check("T_GET_DIAG: DiagLog=0 clears buffer and bumps clear_gen", ok_off, repr(d_off))
            if not ok_off:
                return
            g1 = d_off[0]

            # 6. Toggling DiagLog=1 bumps clear_gen again.
            write_atomic(conf_path, "DiagLog=1\nPrediction=0\n")
            ok_on, d_on = wait_until(
                lambda: (lambda d: (d is not None and d[0] > g1, d))(t.get_diag()),
                limit=10.0,
            )
            check("T_GET_DIAG: DiagLog=1 bumps clear_gen again", ok_on, repr(d_on))
        finally:
            t.s.close()
    finally:
        dg.stop()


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


# PROBE from a second thread, after the first one has ended: /proc/<pid>/root of such a process shows nothing.
LEADERLESS = ("import ctypes,os,platform,sys,threading,time\ncode=sys.argv.pop(1)\n"
              "def rest():\n for _ in range(500):\n  if 'State:\\tZ' in open('/proc/%d/status'%os.getpid()).read(): break\n  time.sleep(0.01)\n"
              " else: os._exit(3)\n exec(code,{})\n sys.stdout.flush()\n os._exit(0)\n"
              "threading.Thread(target=rest).start()\nctypes.CDLL(None).syscall(60 if platform.machine()=='x86_64' else 93, 0)\n")


# PROBE after its root folder, which it owns, has been closed to everyone: looking into it fails with something else than "not found".
CLOSED_ROOT = "import os,socket,sys\nd,sys.argv[1]=os.path.split(sys.argv[1])\nos.chdir(d)\nos.chmod('/',0)\n" + PROBE


def run_probe(prefix, e, code=(PROBE,)):
    try:
        r = subprocess.run(prefix + [sys.executable, "-c", *code, e.sock, hello().hex()], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired) as x:
        return None, repr(x)
    return r.stdout.strip(), (r.returncode, r.stderr.strip()[-300:])


# Runs a command as uid:gid ($1) in a tmpfs root that holds the folders of the real one: a strict snap runs in the root of its base.
OTHER_ROOT = ('set -e; u=$1; shift; mount -t tmpfs none /mnt; for p in /*; do n=/mnt$p; [ "$p" = /mnt ] || if [ -L "$p" ]; then cp -P "$p" "$n"; '
              'elif [ -d "$p" ]; then mkdir "$n"; mount --rbind "$p" "$n"; fi; done; exec chroot --userspec="$u" /mnt "$@"')


def hung_up_terminal(data):
    """The engine lives on when nobody can read its stderr: it loads, and refusing a program costs that program alone. The refused one is a
    peer that has ended before the engine looks at it."""
    if not LINUX:
        return skip("engine without a terminal", "Linux only")
    e = Engine("hung-up", data, hung_up=True)
    try:
        s = e.wait_ready(60)
        check("an engine whose terminal is closed loads", s is not None)
        if not s:
            return
        s.close()
        os.kill(e.pid, signal.SIGSTOP)
        subprocess.run([sys.executable, "-c", "import socket, sys; socket.socket(socket.AF_UNIX).connect(sys.argv[1])", e.sock], check=True, timeout=10)
        os.kill(e.pid, signal.SIGCONT)
        time.sleep(0.5)
        s = e.wait_ready(10)
        check("it serves the next program after it refused one", s is not None)
        if s:
            s.close()
    finally:
        e.stop()


def sandbox(e):
    """§3 (a)-(c): sandboxed peers are closed, and one whose first thread has ended, which cannot be checked; a plain bwrap peer is served, and so is one in a Snap scope with the engine's own root (what a
    program started from the terminal of a classic snap looks like, with mounts of its own on newer snapd; a strict snap has another root). (d), a peer gone before the check, is the
    Rust unit test socket::tests::a_peer_that_has_ended_is_unknown: from here a closed and an unanswered gone peer look alike."""
    if not LINUX:
        return skip("sandbox peers", "Linux only")
    got, why = run_probe([], e, (LEADERLESS, PROBE))
    check("a peer whose first thread has ended cannot be checked and is closed", got == "closed", repr((got, why)))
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
    # The same without bwrap, which many machines do not let make a user namespace.
    for tag, script, want, *code in [("a root of its own without /.flatpak-info", OTHER_ROOT, "served"),
                              ("(a) a root of its own with /.flatpak-info", OTHER_ROOT.replace("exec chroot", ": > /mnt/.flatpak-info; exec chroot"), "closed"),
                              ("(a) a root of its own whose /.flatpak-info is a link to nothing", OTHER_ROOT.replace("exec chroot", "ln -s /none /mnt/.flatpak-info; exec chroot"), "closed"),
                              ("a root of its own that cannot be searched for /.flatpak-info", OTHER_ROOT.replace("exec chroot", 'chown "$u" /mnt; exec chroot'), "closed", CLOSED_ROOT)]:
        prefix = ["sudo", "-n", "unshare", "--mount", "sh", "-c", script, "sh", f"{os.getuid()}:{os.getgid()}"]
        if not shutil.which("sudo") or subprocess.run(prefix + ["true"], capture_output=True).returncode != 0:
            skip(f"sandbox {tag}", "no passwordless sudo to make a root folder")
            continue
        got, why = run_probe(prefix, e, code or (PROBE,))
        check(f"sandbox {tag}: the peer is {want}", got == want, repr((got, why)))
    user_systemd = shutil.which("systemd-run") and subprocess.run(["systemctl", "--user", "is-system-running"], capture_output=True).returncode in (0, 1) \
        and subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True).returncode == 0
    user = pwd.getpwuid(os.getuid()).pw_name
    try:
        with open("/sys/module/apparmor/parameters/enabled") as f:
            apparmor = f.read().strip() == "Y"
    except OSError:
        apparmor = False
    own_mounts = ["sudo", "-n", "unshare", "--mount", "sudo", "-n", "-u", user]
    own_root = ["sudo", "-n", "unshare", "--mount", "sh", "-c", OTHER_ROOT, "sh", f"{os.getuid()}:{os.getgid()}"]
    for tag, unit, inner, want in [
        ("(b) app-flatpak- scope", "app-flatpak-bopomolatest-1", [], "closed"),
        ("(c) snap. scope with a root of its own", "snap.bopomolatest.strict", own_root, "closed"),
        ("(c) snap. scope with mounts of its own and the engine's root", "snap.bopomolatest.parallel", own_mounts, "served"),
        ("(c) snap. scope with the engine's mounts", "snap.bopomolatest.classic", [], "served"),
    ]:
        if not user_systemd:
            skip(f"sandbox {tag}", "no user systemd instance (systemctl --user) on this machine")
            continue
        if inner and subprocess.run(inner + ["true"], capture_output=True).returncode != 0:
            skip(f"sandbox {tag}", "no passwordless sudo to make a mount namespace")
            continue
        if unit.endswith(".parallel") and not apparmor:
            skip(f"sandbox {tag}", "no AppArmor on this machine: a peer without a label is refused")
            continue
        got, why = run_probe(["systemd-run", "--user", "--scope", "--quiet", f"--unit={unit}-{os.getpid()}"] + inner, e)
        check(f"sandbox {tag}: the peer is {want}", got == want, repr((got, why)))


if __name__ == "__main__":
    sys.exit(main())
