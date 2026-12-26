//! Marking a word and adding it (docs/spec/keys-and-composition.md §4.1.7, docs/spec/linux.md §3.1, §7.4): the addon's client, and the real engine in a process of
//! its own with its own folders. In front of some engines sits a [`Front`], which holds the answers back as a slow engine would. `MARK_RUNS` sets how many
//! random runs each pair of engines gets.

use super::{key_of, peer_pid, ALONE, ESCAPE, RETURN};
use bopomola_fcitx5_client::addon::{self, Client, Ctx};
use shanjie_win_proto::user_words::MARKING_HINT;
use shanjie_win_proto::{self as proto, ClientMsg, Out, ServerMsg};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const SHIFT: u32 = 1 << 0;
const REPEAT: u32 = 1 << 31;
const BACKSPACE: (u32, u32) = (0xff08, 14 + 8);
const DELETE: (u32, u32) = (0xffff, 111 + 8);
const LEFT: (u32, u32) = (0xff51, 105 + 8);
const RIGHT: (u32, u32) = (0xff53, 106 + 8);
const HOME: (u32, u32) = (0xff50, 102 + 8);
const END: (u32, u32) = (0xff57, 107 + 8);

struct Rng(u64);

impl Rng {
    /// splitmix64.
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// One engine, gone with its folders at the end.
struct Engine {
    dir: PathBuf,
    pid: i32,
}

impl Engine {
    /// `None`: `BOPOMOLA_TEST_ENGINE` and `BOPOMOLA_DATA` are not both set. Nothing works in the background: what is typed alone decides the text.
    fn start(name: &str, settings: &str) -> Option<Engine> {
        let (engine, models) = (std::env::var_os("BOPOMOLA_TEST_ENGINE")?, std::env::var_os("BOPOMOLA_DATA")?);
        let dir = PathBuf::from(format!("/tmp/bpm-mark-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["", "data", "config", "config/bopomola"] {
            std::fs::create_dir(dir.join(d)).unwrap();
            std::fs::set_permissions(dir.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let file = dir.join("config/bopomola/settings.conf");
        std::fs::write(&file, format!("Prediction=0\nRerank=0\n{settings}")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let folders = [("HOME", dir.clone()), ("XDG_RUNTIME_DIR", dir.clone()), ("XDG_DATA_HOME", dir.join("data")), ("XDG_CONFIG_HOME", dir.join("config"))];
        // It forks once, and what was started here ends at once. What stays must not hold the output of this test open.
        let mut start = std::process::Command::new(engine);
        start.arg("--socket").env_clear().envs(folders).env("BOPOMOLA_DATA", models);
        let started = start.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(started.success());
        let mut e = Engine { dir, pid: 0 };
        let until = Instant::now() + Duration::from_secs(90);
        while e.pid == 0 {
            assert!(Instant::now() < until, "the engine never listened");
            std::thread::sleep(Duration::from_millis(20));
            e.pid = UnixStream::connect(e.sock()).ok().and_then(|s| peer_pid(&s)).unwrap_or(0);
        }
        let mut a = App::new(&e, None);
        while a.down(key_of('h'), 0) & addon::EAT == 0 {
            assert!(Instant::now() < until, "the engine never answered a key");
            std::thread::sleep(Duration::from_millis(100));
        }
        Some(e)
    }

    fn sock(&self) -> PathBuf {
        self.dir.join("bopomola/engine.sock")
    }

    /// The file of the user's words; `None` when there is none.
    fn words(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join("data/bopomola/learning/userwords.tsv")).ok()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.pid > 0 {
            // SAFETY: the engine this test started.
            unsafe { libc::kill(self.pid, libc::SIGTERM) };
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Passes on what the client and the engine say to each other, and holds the answers back: all of them while `hold`, or now and then for longer than the
/// 500 ms a key waits.
struct Front {
    sock: PathBuf,
    client: Mutex<Option<UnixStream>>,
    /// Keys passed on, and answers given to the client.
    keys: AtomicU32,
    answers: AtomicU32,
    hold: AtomicBool,
}

fn read_frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut h = [0u8; 4];
    s.read_exact(&mut h).ok()?;
    let mut f = vec![0u8; proto::frame_len(h)?];
    f[..4].copy_from_slice(&h);
    s.read_exact(&mut f[4..]).ok()?;
    Some(f)
}

/// Whether there is something to read, or nothing will come any more.
fn readable(s: &UnixStream, wait_ms: i32) -> bool {
    let mut p = libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut p, 1, wait_ms) > 0 }
}

impl Front {
    /// For one connection.
    fn new(e: &Engine, mut pauses: Option<Rng>) -> Arc<Front> {
        let front = Arc::new(Front { sock: e.dir.join("front.sock"), client: Mutex::default(), keys: AtomicU32::new(0), answers: AtomicU32::new(0), hold: AtomicBool::new(false) });
        let _ = std::fs::remove_file(&front.sock);
        let l = UnixListener::bind(&front.sock).unwrap();
        let (me, engine) = (front.clone(), e.sock());
        std::thread::spawn(move || {
            let Ok((client, _)) = l.accept() else { return };
            let mut to_engine = UnixStream::connect(engine).unwrap();
            let (mut from_engine, mut to_client) = (to_engine.try_clone().unwrap(), client.try_clone().unwrap());
            *me.client.lock().unwrap() = Some(client);
            let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
            std::thread::spawn(move || {
                while let Some(f) = read_frame(&mut from_engine) {
                    let now = Instant::now();
                    let is_out = matches!(proto::decode_server(&f), Some((_, ServerMsg::Out(_))));
                    let wait = pauses.as_mut().filter(|_| is_out).map_or(0, |r| if r.below(12) == 0 { 600 + r.below(900) as u64 } else { 0 });
                    if tx.send((now + Duration::from_millis(wait), f)).is_err() {
                        break;
                    }
                }
            });
            let held = me.clone();
            std::thread::spawn(move || {
                for (at, f) in rx {
                    std::thread::sleep(at.saturating_duration_since(Instant::now()));
                    while held.hold.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if to_client.write_all(&f).is_err() {
                        break;
                    }
                    held.answers.fetch_add(1, Ordering::SeqCst);
                }
            });
            let from_client = me.client.lock().unwrap().as_ref().unwrap().try_clone().unwrap();
            loop {
                readable(&from_client, -1);
                let mut g = me.client.lock().unwrap();
                let Some(f) = g.as_mut().and_then(read_frame) else {
                    *g = None;
                    let _ = to_engine.shutdown(std::net::Shutdown::Both);
                    break;
                };
                if matches!(proto::decode_client(&f), Some((_, ClientMsg::Key { .. }))) {
                    me.keys.fetch_add(1, Ordering::SeqCst);
                }
                to_engine.write_all(&f).unwrap();
            }
        });
        front
    }

    /// How many keys the client has sent.
    fn keys(&self) -> u32 {
        while self.client.lock().unwrap().as_ref().is_some_and(|s| readable(s, 0)) {
            std::thread::yield_now();
        }
        self.keys.load(Ordering::SeqCst)
    }
}

/// What came up on the way.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    /// Answers with a mark.
    marks: u32,
    /// Enters on a mark that added a word, or found it there.
    added: u32,
    /// Enters on a mark that did not.
    refused: u32,
    /// Enters that were held after that.
    held: u32,
    /// Keys on a mark, or that may begin one, typed again because they were eaten in a pause.
    again: u32,
}

impl std::ops::AddAssign for Seen {
    fn add_assign(&mut self, o: Self) {
        self.marks += o.marks;
        self.added += o.added;
        self.refused += o.refused;
        self.held += o.held;
        self.again += o.again;
    }
}

/// The text field and the addon in front of it, as linux/fcitx5/src/bopomola.cpp applies the answers.
struct App {
    c: Client,
    x: Ctx,
    front: Option<Arc<Front>>,
    caps: u64,
    /// The frontend says when a key went up or down, on this clock, or `Some` of the same time again and again (0: it says nothing).
    since: Instant,
    time: Option<u32>,
    /// What is in the field for good: what the engine sent, and the characters of the keys that were left to the app.
    text: String,
    preedit: String,
    /// What is marked of `preedit`.
    marked: String,
    seen: Seen,
}

impl App {
    fn new(e: &Engine, front: Option<Arc<Front>>) -> App {
        let sock = front.as_ref().map_or_else(|| e.sock(), |f| f.sock.clone());
        let mut c = Client::new_with_xdg(Some(sock), PathBuf::from("/nonexistent/bopomola-engine"), true, e.dir.join("config"));
        let x = c.new_ctx();
        App { c, x, front, caps: 0, since: Instant::now(), time: None, text: String::new(), preedit: String::new(), marked: String::new(), seen: Seen::default() }
    }

    fn apply(&mut self, (flags, o): (u32, Option<Out>)) -> u32 {
        if flags & addon::END != 0 {
            self.text += &std::mem::take(&mut self.preedit);
        }
        if flags & (addon::END | addon::CLEAR) != 0 {
            self.preedit.clear();
            self.marked.clear();
        }
        if let Some(o) = o {
            assert!(proto::out_ok(&o));
            self.text += &String::from_utf16(&o.commit).unwrap();
            self.preedit = String::from_utf16(&o.preedit).unwrap();
            let (from, len) = (o.active_span_utf16_start as usize, o.active_span_utf16_len as usize);
            self.marked = if o.user_word_marking { String::from_utf16(&o.preedit[from..from + len]).unwrap() } else { String::new() };
            self.seen.marks += u32::from(o.user_word_marking);
            self.seen.added += u32::from(matches!(o.user_word_result, 1 | 2));
            self.seen.refused += u32::from(o.user_word_result > 2);
        }
        assert_eq!(self.x.hint() == MARKING_HINT, !self.marked.is_empty(), "the hint is there with the mark");
        flags
    }

    fn time(&self) -> u32 {
        self.time.unwrap_or_else(|| 1 + self.since.elapsed().as_millis() as u32)
    }

    fn down(&mut self, k: (u32, u32), states: u32) -> u32 {
        let time = self.time();
        let r = self.c.key_at(&mut self.x, k.0, k.1, states, false, time, self.caps, b"kate");
        let flags = self.apply(r);
        if self.front.is_none() && flags & addon::POLL != 0 {
            // Nothing holds the answers back, but the machine is slow.
            self.settle();
        }
        flags
    }

    fn up_at_once(&mut self, k: (u32, u32), states: u32) {
        let time = self.time();
        let r = self.c.key_at(&mut self.x, k.0, k.1, states, true, time, self.caps, b"kate");
        assert_eq!(self.apply(r) & addon::EAT, 0);
    }

    /// A finger lets go: it needs a while to press the same key again.
    fn up(&mut self, k: (u32, u32), states: u32) {
        self.up_at_once(k, states);
        if k == RETURN {
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    /// X11: a held key repeats as going up and down, and the frontend gives both the same time.
    fn up_and_down(&mut self, k: (u32, u32)) -> u32 {
        self.time = Some(self.time());
        self.up_at_once(k, 0);
        let flags = self.down(k, 0);
        self.time = None;
        flags
    }

    /// One key, let go of again. Whether it was eaten.
    fn press(&mut self, k: (u32, u32), states: u32) -> bool {
        let flags = self.down(k, states);
        self.up(k, states);
        flags & addon::EAT != 0
    }

    fn keys(&mut self, keys: &str) {
        for c in keys.chars() {
            assert!(self.press(cap(c), 0), "{c}");
        }
    }

    /// Everything on its way arrives.
    fn settle(&mut self) {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            std::thread::sleep(Duration::from_millis(5));
            let r = self.c.tick(&mut self.x);
            if self.apply(r) & addon::POLL == 0 {
                return;
            }
            assert!(Instant::now() < until, "the engine never came to rest");
        }
    }

    /// `down` of a key someone typing pressed: a character the engine does not take goes into the field.
    fn typed(&mut self, p: Press) {
        let flags = if p.up_first { self.up_and_down(p.key) } else { self.down(p.key, p.states) };
        assert_eq!(flags & addon::END, 0, "{p:?} gave the composition up");
        if flags & addon::EAT == 0 {
            assert!(!p.repeats && p.states == 0 && self.preedit.is_empty(), "{p:?}");
            self.text.push(char::from_u32(p.key.0).filter(|c| c.is_ascii_graphic() || *c == ' ').unwrap_or_else(|| panic!("{p:?} went to the app")));
        }
    }

    /// The field loses the focus.
    fn leave(&mut self) {
        self.c.release(&mut self.x);
        self.apply((addon::CLEAR, None));
    }
}

fn cap(c: char) -> (u32, u32) {
    if c == ' ' { (0x20, 57 + 8) } else { key_of(c) }
}

/// Runs `f` with an engine that has these settings, or says that it does not.
fn with_engine(name: &str, settings: &str, f: impl FnOnce(&Engine)) {
    let _some = ALONE.read().unwrap_or_else(|e| e.into_inner());
    match Engine::start(name, settings) {
        Some(e) => f(&e),
        None => eprintln!("SKIP marks::{name}: BOPOMOLA_TEST_ENGINE and BOPOMOLA_DATA are not both set"),
    }
}

/// 你好, marked whole.
fn mark(a: &mut App) {
    a.keys("su3cl3");
    assert!(a.press(LEFT, SHIFT) && a.press(LEFT, SHIFT));
    assert_eq!((a.preedit.as_str(), a.marked.as_str(), a.x.hint()), ("你好", "你好", "Enter：加入自訂詞"));
}

#[test]
fn a_word_is_marked_and_added() {
    // `ShiftEnterCommitOnly`: Shift+Enter on a mark is the core's all the same.
    with_engine("add", "UserWordMarking=1\nShiftEnterCommitOnly=1\n", |e| {
        let mut a = App::new(e, None);
        mark(&mut a);
        for repeat in [0, 0, 0, REPEAT] {
            assert!(a.down(RETURN, repeat) & addon::EAT != 0);
            assert_eq!((a.text.as_str(), a.preedit.as_str(), a.marked.as_str(), a.x.hint()), ("", "你好", "", "已加入自訂詞"));
        }
        // X11: it repeats as going up and down. The frontend says so, or says when.
        a.up(RETURN, REPEAT);
        assert!(a.down(RETURN, REPEAT) & addon::EAT != 0 && a.text.is_empty());
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(33));
            assert!(a.up_and_down(RETURN) & addon::EAT != 0);
            assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("", "你好", "已加入自訂詞"));
        }
        a.up(RETURN, 0);
        assert_eq!(a.x.hint(), "已加入自訂詞");
        assert!(e.words().unwrap().contains("你好"));
        // Another press: it sends the text, and goes on in the app while it is held.
        assert!(a.down(RETURN, 0) & addon::EAT != 0);
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("你好", "", ""));
        assert!(a.down(RETURN, 0) & addon::EAT == 0);
        a.up(RETURN, 0);

        mark(&mut a);
        assert!(a.press(RETURN, SHIFT));
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("你好", "你好", "已經是自訂詞"));
        assert!(a.press(RETURN, SHIFT), "with nothing marked it only sends the text");
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("你好你好", "", ""));

        // The frontend says nothing at all: only how soon it comes tells. (Once more when this test was not that soon itself.)
        let sent = a.text.clone();
        loop {
            mark(&mut a);
            a.time = Some(0);
            assert!(a.down(RETURN, 0) & addon::EAT != 0);
            let up = Instant::now();
            a.up_at_once(RETURN, 0);
            a.down(RETURN, 0);
            a.time = None;
            if up.elapsed() < Duration::from_millis(10) {
                assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), (sent.as_str(), "你好", "已經是自訂詞"));
                break;
            }
            a.leave();
            a.text.clone_from(&sent);
        }
        a.leave();

        // Esc takes the mark back and leaves the text; Backspace and Delete take all that is marked.
        mark(&mut a);
        assert!(a.press(ESCAPE, 0));
        assert_eq!((a.preedit.as_str(), a.marked.as_str(), a.x.hint()), ("你好", "", ""));
        a.leave();
        for key in [BACKSPACE, DELETE] {
            mark(&mut a);
            assert!(a.press(key, 0));
            assert_eq!((a.preedit.as_str(), a.x.hint()), ("", ""));
        }

        // One character is no word.
        a.keys("su3cl3");
        assert!(a.press(LEFT, SHIFT));
        assert_eq!(a.marked, "好");
        assert!(a.press(RETURN, 0));
        assert_eq!((a.preedit.as_str(), a.x.hint()), ("你好", "只能加入 2 到 8 個中文字"));
        a.leave();
        assert_eq!((a.text.as_str(), a.x.hint()), ("你好你好", ""), "nothing else was sent, and the hint is gone");

        // The field loses the focus while Enter is held, and it goes up elsewhere: the next one is not a repeat.
        mark(&mut a);
        assert!(a.down(RETURN, 0) & addon::EAT != 0);
        a.leave();
        assert_eq!(a.down(RETURN, 0) & addon::EAT, 0);
    });
}

/// docs/spec/privacy.md §5.
#[test]
fn nothing_is_added_from_a_private_field() {
    with_engine("private", "UserWordMarking=1\n", |e| {
        let mut a = App::new(e, None);
        for private_from_the_start in [true, false] {
            a.caps = if private_from_the_start { addon::CAP_SENSITIVE } else { 0 };
            mark(&mut a);
            a.caps = addon::CAP_SENSITIVE;
            assert!(a.press(RETURN, 0));
            assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("", "你好", "這裡不能加入自訂詞"));
            assert!(!e.words().unwrap_or_default().contains("你好"));
            a.leave();
        }
        // Into a password field with a mark: all of it goes.
        a.caps = 0;
        mark(&mut a);
        a.caps = addon::CAP_PASSWORD;
        assert_eq!(a.down(RETURN, 0), addon::CLEAR);
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("", "", ""));
    });
}

/// With an answer still to come a key never gives the composition up: Enter, Esc and the cursor keys are eaten and can be pressed again.
#[test]
fn a_pause_gives_no_mark_up() {
    with_engine("pause", "UserWordMarking=1\n", |e| {
        let front = Front::new(e, None);
        let mut a = App::new(e, Some(front.clone()));
        let hold = |on: bool| front.hold.store(on, Ordering::SeqCst);
        // Esc behind the key that begins a mark.
        a.keys("su3cl3");
        a.settle();
        hold(true);
        assert!(a.press(LEFT, SHIFT) && a.marked.is_empty());
        let sent = front.keys();
        assert!(a.press(ESCAPE, 0) && a.press(ESCAPE, 0));
        assert_eq!((front.keys(), a.text.as_str(), a.preedit.as_str()), (sent, "", "你好"));
        hold(false);
        a.settle();
        assert_eq!((a.preedit.as_str(), a.marked.as_str(), a.x.hint()), ("你好", "好", MARKING_HINT));
        // Behind one that makes it longer.
        hold(true);
        assert!(a.press(LEFT, SHIFT) && a.press(ESCAPE, 0));
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.marked.as_str()), ("", "你好", "好"));
        hold(false);
        a.settle();
        assert_eq!((a.preedit.as_str(), a.marked.as_str()), ("你好", "你好"));

        // The answer to an Enter comes while it is held: none of its repeats sends the text.
        hold(true);
        let sent = front.keys() + 1;
        for _ in 0..3 {
            assert!(a.down(RETURN, 0) & addon::EAT != 0 && a.up_and_down(RETURN) & addon::EAT != 0);
        }
        assert_eq!((front.keys(), a.x.hint()), (sent, MARKING_HINT));
        let answers = front.answers.load(Ordering::SeqCst);
        hold(false);
        while front.answers.load(Ordering::SeqCst) == answers {
            std::thread::sleep(Duration::from_millis(1));
        }
        // The first of these repeats comes before the timer takes the answer.
        for hint in [MARKING_HINT, "已加入自訂詞"] {
            for up_first in [true, false, true] {
                assert!(if up_first { a.up_and_down(RETURN) } else { a.down(RETURN, 0) } & addon::EAT != 0);
                assert_eq!((front.keys(), a.text.as_str(), a.preedit.as_str(), a.x.hint()), (sent, "", "你好", hint));
            }
            a.settle();
        }
        a.up(RETURN, 0);
        assert!(a.press(RETURN, 0));
        a.settle();
        assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("你好", "", ""));

        // Enter is held behind the key that begins a mark, and is not sent. The repeat that finds the mark there is, and it is the last one.
        a.keys("su3cl3");
        a.settle();
        hold(true);
        let (sent, answers) = (front.keys(), front.answers.load(Ordering::SeqCst));
        assert!(a.press(LEFT, SHIFT) && a.down(RETURN, 0) & addon::EAT != 0 && a.x.hint().is_empty());
        assert_eq!(front.keys(), sent + 1);
        hold(false);
        while front.answers.load(Ordering::SeqCst) == answers {
            std::thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..3 {
            assert!(a.down(RETURN, 0) & addon::EAT != 0);
            a.settle();
            assert_eq!((front.keys(), a.text.as_str(), a.preedit.as_str(), a.x.hint()), (sent + 2, "你好", "你好", "只能加入 2 到 8 個中文字"));
        }
        a.up(RETURN, 0);
        a.leave();

        // Backspace takes all that is marked, and a key in flight may have ended the mark: it waits. A letter does not.
        mark(&mut a);
        hold(true);
        let sent = front.keys();
        a.keys("su");
        assert!(a.press(BACKSPACE, 0));
        assert_eq!(front.keys(), sent + 2);
        hold(false);
        a.settle();
        assert_eq!((a.marked.as_str(), a.x.hint()), ("", ""));
        a.leave();

        // The engine goes: the text stays in the field, and nothing says that Enter would add it.
        mark(&mut a);
        front.client.lock().unwrap().as_ref().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
        assert!(a.down(cap('s'), 0) & addon::END != 0);
        assert_eq!((a.text.as_str(), a.x.hint()), ("你好你好", ""));
    });
}

/// The text is sent when the engine goes, as it is without a mark. The Enter that was to add the word is not the app's, and nor is any of its repeats.
#[test]
fn with_the_engine_gone_an_enter_on_a_mark_does_not_reach_the_app() {
    with_engine("gone", "UserWordMarking=1\n", |e| {
        for (marked, sent) in [(true, false), (true, true), (false, false)] {
            let front = Front::new(e, None);
            let mut a = App::new(e, Some(front.clone()));
            let gone = || front.client.lock().unwrap().as_ref().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
            if marked {
                mark(&mut a);
            } else {
                a.keys("su3cl3");
            }
            if sent {
                // It is on its way when the engine goes, and the timer finds out.
                front.hold.store(true, Ordering::SeqCst);
                assert!(a.down(RETURN, 0) & addon::EAT != 0 && a.preedit == "你好");
                gone();
                a.settle();
            } else {
                gone();
                let flags = a.down(RETURN, 0);
                assert_eq!((flags & addon::END != 0, flags & addon::EAT != 0), (true, marked));
            }
            assert_eq!((a.text.as_str(), a.preedit.as_str(), a.x.hint()), ("你好", "", ""));
            assert_eq!([a.down(RETURN, 0), a.down(RETURN, REPEAT), a.up_and_down(RETURN)].map(|f| f & addon::EAT != 0), [marked; 3]);
            a.up(RETURN, 0);
            assert_eq!(a.down(RETURN, 0) & addon::EAT, 0, "another press is the app's");
        }
    });
}

/// A key someone typing presses, and whether it repeats the one before.
#[derive(Clone, Copy, Debug)]
struct Press {
    key: (u32, u32),
    states: u32,
    repeats: bool,
    /// It repeats as going up and down.
    up_first: bool,
}

fn plainly(key: (u32, u32)) -> Press {
    Press { key, states: 0, repeats: false, up_first: false }
}

/// About `n` keys typed into `a`, with a word marked again and again, and Enter (held now and then), Esc, Backspace, Delete and the cursor keys pressed on it.
fn type_with_marks(a: &mut App, layout: u8, r: &mut Rng, n: usize) -> Vec<Press> {
    let syllables = if layout == 1 { ["ne3", "hz3", "xo3", "/4", "da4", "te8 "] } else { ["su3", "cl3", "ji3", "g4", "284", "wu0 "] };
    let cursor = [LEFT, LEFT, LEFT, RIGHT, HOME, END];
    let mut typed = Vec::new();
    while typed.len() < n {
        let marked = !a.marked.is_empty();
        let what = if marked && r.below(3) != 0 { [13, 13, 13, 13, 15, 16, 17][r.below(7)] } else { r.below(20) };
        let next: Vec<Press> = match what {
            8..=12 => (0..1 + r.below(5)).map(|_| Press { states: SHIFT, ..plainly(cursor[r.below(6)]) }).collect(),
            // With Shift and no mark it sends the text and starts a new line in the app, which a late answer cannot do any more.
            13 => vec![Press { states: if marked && r.below(3) == 0 { SHIFT } else { 0 }, ..plainly(RETURN) }],
            14 | 15 => vec![plainly(ESCAPE)],
            16 => vec![plainly(BACKSPACE)],
            17 => vec![plainly(DELETE)],
            18 => vec![plainly(cursor[r.below(6)])],
            19 => {
                let any = "abcdefghijklmnopqrstuvwxyz1234567890,./;-";
                vec![plainly(cap(any.chars().nth(r.below(any.len())).unwrap()))]
            }
            _ => syllables[r.below(6)].chars().map(|c| plainly(cap(c))).collect(),
        };
        for p in next {
            // With nothing composed these are the app's, and it does with them what it likes.
            if a.preedit.is_empty() && p.key.0 >= 0xff00 {
                break;
            }
            let results = a.seen.added + a.seen.refused;
            typed.push(p);
            a.typed(p);
            if a.seen.added + a.seen.refused > results {
                // Only an Enter on a mark repeats here: the repeats of one that sent the text are the app's.
                for _ in 0..r.below(5) {
                    let how = r.below(3);
                    let p = Press { repeats: true, states: [0, REPEAT, 0][how], up_first: how == 2, ..p };
                    typed.push(p);
                    a.typed(p);
                    a.seen.held += 1;
                }
            }
            a.up(p.key, 0);
        }
    }
    typed
}

/// The same keys again, in front of an engine that pauses. A key that was eaten in a pause, and was not sent, is pressed again later.
fn type_again(a: &mut App, typed: &[Press], r: &mut Rng) {
    let front = a.front.clone().unwrap();
    for (i, p) in typed.iter().enumerate() {
        for tries in 0.. {
            assert!(tries < 100, "{p:?} is never sent");
            let sent = front.keys();
            let may_be_marked = !a.marked.is_empty() || p.states == SHIFT;
            a.typed(*p);
            // Every key that is looked at with nothing on its way is sent.
            if p.repeats || front.keys() != sent {
                break;
            }
            a.up(p.key, 0);
            a.seen.again += u32::from(may_be_marked);
            a.settle();
        }
        if !typed.get(i + 1).is_some_and(|p| p.repeats) {
            a.up(p.key, 0);
        }
        std::thread::sleep(Duration::from_millis(r.below(10) as u64));
        if r.below(3) == 0 {
            let r = a.c.tick(&mut a.x);
            a.apply(r);
        }
    }
    a.settle();
}

#[test]
fn a_pause_changes_nothing_about_a_mark() {
    let _some = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let runs: usize = std::env::var("MARK_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    // Two engines for each, which go through all the runs: what they remember of one is there in the next.
    let pairs: Vec<_> = [(2, 0), (1, 1), (0, 0)]
        .into_iter()
        .map(|(scheme, layout)| {
            std::thread::spawn(move || {
                let settings = format!("UserWordMarking=1\nKeyScheme={scheme}\nLayout={layout}\n");
                let name = |which: &str| format!("{which}-{scheme}");
                let (Some(plain), Some(paused)) = (Engine::start(&name("plain"), &settings), Engine::start(&name("paused"), &settings)) else {
                    eprintln!("SKIP a_pause_changes_nothing_about_a_mark: BOPOMOLA_TEST_ENGINE and BOPOMOLA_DATA are not both set");
                    return None;
                };
                let mut seen = Seen::default();
                for run in 0..runs {
                    let seed = (scheme as u64) << 32 | run as u64;
                    let mut r = Rng(seed);
                    let mut a = App::new(&plain, None);
                    let typed = type_with_marks(&mut a, layout, &mut r, 100);
                    let mut b = App::new(&paused, Some(Front::new(&paused, Some(Rng(!seed)))));
                    type_again(&mut b, &typed, &mut r);
                    let state = |a: &App, e: &Engine| (a.text.clone(), a.preedit.clone(), a.marked.clone(), e.words());
                    assert_eq!(state(&b, &paused), state(&a, &plain), "seed {seed:#x}, keys {typed:x?}");
                    seen += Seen { again: b.seen.again, ..a.seen };
                    a.leave();
                    b.leave();
                }
                Some(seen)
            })
        })
        .collect();
    // All of them, before one that failed ends the test: their engines go with them.
    let done: Vec<_> = pairs.into_iter().map(|p| p.join()).collect();
    let Some(seen) = done.into_iter().map(|p| p.unwrap()).collect::<Option<Vec<Seen>>>() else { return };
    println!("{runs} runs of each: {seen:?}");
    let mut all = Seen::default();
    seen.into_iter().for_each(|s| all += s);
    let Seen { marks, added, refused, held, again } = all;
    assert!([marks, added, refused, held, again].iter().all(|&n| n > 0), "{runs} runs: {all:?}");
}

/// As it is until it is turned on. Every hint, and every key that is held back, comes from an answer with one of the two fields.
#[test]
fn with_the_setting_off_nothing_is_marked_and_no_enter_is_held_back() {
    for (i, setting) in ["", "UserWordMarking=2\n"].iter().enumerate() {
        with_engine(&format!("off{i}"), &format!("KeyScheme=1\n{setting}"), |e| {
            let mut a = App::new(e, None);
            let mut r = Rng(7);
            for _ in 0..200 {
                a.keys(["su3", "cl3", "ji3", "g4"][r.below(4)]);
                for _ in 0..r.below(4) {
                    assert!(a.press([LEFT, HOME, END, RIGHT][r.below(4)], SHIFT));
                    assert!(a.marked.is_empty() && a.x.hint().is_empty());
                }
                if r.below(3) == 0 {
                    assert!(a.down(RETURN, 0) & addon::EAT != 0 && a.preedit.is_empty());
                    assert!(a.down(RETURN, REPEAT) & addon::EAT == 0, "the app's");
                    a.up(RETURN, 0);
                }
                assert!(a.x.hint().is_empty());
            }
            assert!(a.seen.marks + a.seen.added + a.seen.refused == 0 && !e.words().unwrap_or_default().contains('\t'));
        });
    }
}
