//! Engines made up by the test, over real sockets (`Env`), and the pages with a made-up core behind them (`Model`).

use super::*;
use crate::clear::clear_learning_with;
use crate::freed::{self, Watch};
use crate::test_support::{euid, mkfifo, scratch, Rng};
use shanjie_win_proto::user_words::{UserWord, REASON_BROKE, REASON_BROKEN_TWICE, REASON_IO, REASON_OWNER, STATE_UNAVAILABLE};
use shanjie_win_proto::{self as proto, ClientConfig};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// What the core does with the file, as docs/spec/user-words.md §3 and §6 have it.
#[derive(Clone)]
struct Core {
    status: Status,
    /// Newest first: reading, word, unfinished.
    words: Vec<(String, String, bool)>,
    /// Answers the next changes, in this order, in place of what it would do.
    codes: VecDeque<u8>,
    /// The file cannot be read now, and the list is empty: the words are still in it.
    hidden: bool,
}

impl Core {
    fn new(words: &[&str]) -> Core {
        let words: Vec<_> = words.iter().map(|w| ("ㄧ ㄧ".to_owned(), (*w).to_owned(), false)).collect();
        Core { status: Status { version: 100, state: STATE_READY, total: words.len() as u32, ..Status::default() }, words, codes: VecDeque::new(), hidden: false }
    }

    fn many(n: usize) -> Core {
        Core::new(&(0..n).map(nth).collect::<Vec<_>>().iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn changed(&mut self) {
        self.status.version += 1;
        self.status.total = self.words.len() as u32;
    }

    fn add(&mut self, word: &str) {
        self.words.insert(0, ("ㄧ ㄧ".to_owned(), word.to_owned(), false));
        self.changed();
    }

    fn drop_word(&mut self, word: &str) {
        self.words.retain(|x| x.1 != word);
        self.changed();
    }

    fn items(&self, offset: usize, limit: usize) -> Vec<UserWord> {
        self.words.iter().skip(offset).take(if self.hidden { 0 } else { limit }).map(|(r, x, unfinished)| UserWord { unfinished: *unfinished, reading: w(r), word: w(x) }).collect()
    }

    /// The status the list has.
    fn told(&self) -> Status {
        if self.hidden { Status { state: STATE_UNAVAILABLE, reason: REASON_IO, total: 0, ..self.status } } else { self.status }
    }

    fn names(&self) -> Vec<String> {
        self.words.iter().map(|x| x.1.clone()).collect()
    }

    fn answer(&mut self, m: &ClientMsg) -> ServerMsg {
        let done = |code| ServerMsg::UserWordsDone { code };
        if let ClientMsg::ListUserWords { offset, limit } = *m {
            return ServerMsg::UserWords(UserWords { status: self.told(), items: self.items(offset as usize, limit.into()) });
        }
        if let Some(code) = self.codes.pop_front() {
            // The core stops part way and marks the word (`a_removal_that_stops_part_way_is_finished_by_the_next` of the host).
            if let (FAILED, ClientMsg::RemoveUserWord { version, index }) = (code, m) {
                if *version == self.status.version {
                    self.words[*index as usize].2 = true;
                }
            }
            return done(code);
        }
        match *m {
            _ if self.hidden || self.status.state == STATE_CLOSED => done(UNAVAILABLE),
            ClientMsg::ClearUserWords => {
                self.words.clear();
                self.changed();
                self.status = Status { state: STATE_READY, reason: 0, unreadable: 0, has_corrupt: false, ..self.status };
                done(DONE)
            }
            ClientMsg::DiscardUnreadable { version, .. } if self.status.state == STATE_READY && version != self.status.version => done(STALE),
            ClientMsg::DiscardUnreadable { what, .. } => {
                if self.status.state != STATE_READY && !(what == DISCARD_CORRUPT && self.status.reason == REASON_BROKEN_TWICE) {
                    return done(UNAVAILABLE);
                }
                match what {
                    DISCARD_LINES => self.status.unreadable = 0,
                    // The later one takes the name of the older.
                    _ => self.status.has_corrupt = self.status.state != STATE_READY,
                }
                self.status = Status { state: STATE_READY, reason: 0, ..self.status };
                self.changed();
                done(DONE)
            }
            ClientMsg::RemoveUserWord { version, index } => {
                if version != self.status.version || index as usize >= self.words.len() {
                    return done(STALE);
                }
                if self.status.state != STATE_READY {
                    return done(UNAVAILABLE);
                }
                self.words.remove(index as usize);
                self.changed();
                done(DONE)
            }
            _ => panic!("not a message about the words"),
        }
    }
}

/// Different words for different numbers.
fn nth(i: usize) -> String {
    format!("詞{}", char::from_u32(0x4E00 + i as u32).unwrap())
}

// ---- over sockets ----

enum Reply {
    Say(ServerMsg),
    /// With another number than the question.
    OtherNumber(ServerMsg),
    Bytes(Vec<u8>),
    Close,
    Hang,
}

type Script = Box<dyn FnMut(&ClientMsg) -> Reply + Send>;

#[derive(Clone, Copy, PartialEq)]
enum Greeting {
    Welcome,
    NotReady,
    Close,
}

/// An engine: greets, takes one message, answers with what the script says and closes the connection. Each connection has a thread, as in the engine.
struct Fake {
    path: PathBuf,
    asked: Arc<Mutex<Vec<ClientMsg>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Never waited for in full, however busy the machine is.
const WAIT: Duration = Duration::from_secs(20);
/// For an engine that does not answer.
const SHORT: Duration = Duration::from_millis(400);

impl Fake {
    fn new(rt: &Path, name: &str, greeting: Greeting, script: impl FnMut(&ClientMsg) -> Reply + Send + 'static) -> Fake {
        let dir = rt.join("bopomola");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join(name);
        // Bound beside it and moved there: one that takes the place of another is a file of its own.
        let new = dir.join(format!("{name}.new"));
        let listener = UnixListener::bind(&new).unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&new, &path).unwrap();
        let (asked, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let thread = std::thread::spawn({
            let (asked, stop, script) = (asked.clone(), stop.clone(), Arc::new(Mutex::new(script)));
            move || {
                for s in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let (asked, script) = (asked.clone(), script.clone());
                    std::thread::spawn(move || serve(s.unwrap(), greeting, &asked, &script));
                }
            }
        });
        Fake { path, asked, stop, thread: Some(thread) }
    }

    fn core(rt: &Path, name: &str, core: &Arc<Mutex<Core>>) -> Fake {
        let core = core.clone();
        Self::new(rt, name, Greeting::Welcome, move |m| Reply::Say(core.lock().unwrap().answer(m)))
    }

    /// The messages since the last time, less the greetings.
    fn asked(&self) -> Vec<ClientMsg> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the thread. One whose socket was replaced stays asleep until the tests end.
        let woken = UnixStream::connect(&self.path).is_ok();
        if std::fs::remove_file(&self.path).is_ok() && woken {
            let _ = self.thread.take().unwrap().join();
        }
    }
}

fn frame(s: &mut UnixStream) -> Option<(u64, ClientMsg)> {
    let mut head = [0u8; 4];
    s.read_exact(&mut head).ok()?;
    let n = u32::from_le_bytes(head) as usize;
    if !(proto::HEADER_LEN..=proto::MAX_IMPORT_FRAME_LEN).contains(&n) {
        return None;
    }
    let mut f = Zeroed::new(vec![0u8; n]);
    f[..4].copy_from_slice(&head);
    s.read_exact(&mut f[4..]).ok()?;
    proto::decode_client(&f)
}

fn serve(mut s: UnixStream, greeting: Greeting, asked: &Mutex<Vec<ClientMsg>>, script: &Mutex<impl FnMut(&ClientMsg) -> Reply>) {
    let Some((seq, hello)) = frame(&mut s) else { return };
    assert!(matches!(hello, ClientMsg::Hello { .. }));
    let hello = match greeting {
        Greeting::Welcome => ServerMsg::Welcome { build_hash: 0, config: ClientConfig::default() },
        Greeting::NotReady => ServerMsg::NotReady,
        Greeting::Close => return,
    };
    let _ = s.write_all(&proto::encode_server(seq, &hello).unwrap());
    let Some((seq, m)) = frame(&mut s) else { return };
    // Noted before it is answered: the test looks once it has the answer.
    let reply = {
        let mut script = script.lock().unwrap();
        let reply = script(&m);
        asked.lock().unwrap().push(m);
        reply
    };
    let _ = match reply {
        Reply::Say(a) => s.write_all(&proto::encode_server(seq, &a).unwrap()),
        Reply::OtherNumber(a) => s.write_all(&proto::encode_server(seq + 1, &a).unwrap()),
        Reply::Bytes(b) => s.write_all(&b),
        Reply::Close => Ok(()),
        // Until the other side gives up.
        Reply::Hang => s.read(&mut [0]).map(|_| ()),
    };
}

fn at(rt: &Path) -> Env {
    Env { wait: WAIT, ..Env::new(Some(rt.as_os_str()), Some(rt.join("data").as_os_str()), None, euid()) }
}

/// `at`, for an engine that may be silent.
fn soon(rt: &Path) -> Env {
    Env { wait: SHORT, ..at(rt) }
}

fn page_at(offset: u32) -> ClientMsg {
    ClientMsg::ListUserWords { offset, limit: PAGE_MAX }
}

const STATUS_ONLY: ClientMsg = ClientMsg::ListUserWords { offset: 0, limit: 0 };

/// The words of an answer, `None` when it is not a list.
fn listed(a: &Answer) -> Option<Vec<String>> {
    match a {
        Answer::List(_, w) => Some(w.items.iter().map(|x| String::from_utf16(&x.word).unwrap()).collect()),
        _ => None,
    }
}

fn shared(core: Core) -> Arc<Mutex<Core>> {
    Arc::new(Mutex::new(core))
}

fn got(what: What, place: &Env) -> Got {
    Job { id: 1, what }.run(place).got
}

#[test]
fn the_list_is_fetched_page_by_page() {
    let rt = scratch("uw-pages");
    for n in [0usize, 1, 255, 256, 257, 600, 5_000] {
        let core = shared(Core::many(n));
        let e = Fake::core(&rt, "engine.sock", &core);
        let a = at(&rt).list();
        assert!(listed(&a).is_some_and(|l| l == core.lock().unwrap().names()), "{n} words");
        let want: Vec<ClientMsg> = (0..n.div_ceil(256).max(1)).map(|i| page_at(256 * i as u32)).collect();
        assert!(e.asked() == want, "{n} words");
    }
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn a_list_that_changes_between_its_pages_is_fetched_again() {
    let rt = scratch("uw-ver");
    for (changes, ok) in [(1, true), (2, true), (3, false)] {
        let core = shared(Core::many(300));
        let mut left = changes;
        let e = Fake::new(&rt, "engine.sock", Greeting::Welcome, {
            let core = core.clone();
            move |m| {
                let mut c = core.lock().unwrap();
                let a = c.answer(m);
                // After its first page.
                if left > 0 && *m == page_at(0) {
                    left -= 1;
                    c.add(&format!("新{left}詞"));
                }
                Reply::Say(a)
            }
        });
        let a = at(&rt).list();
        assert!(listed(&a) == ok.then(|| core.lock().unwrap().names()), "{changes} changes");
        let firsts = e.asked().iter().filter(|m| **m == page_at(0)).count();
        assert_eq!(firsts, (changes + 1).min(3), "{changes} changes");
    }
    std::fs::remove_dir_all(&rt).unwrap();
}

/// Why the file cannot be used can change without the version, so the last page says how things are.
#[test]
fn the_last_page_says_how_the_file_is() {
    let rt = scratch("uw-last");
    let mut c = Core::many(300);
    let e = Fake::new(&rt, "ibus.sock", Greeting::Welcome, move |m| {
        let a = c.answer(m);
        c.status = Status { state: STATE_UNAVAILABLE, reason: REASON_BROKE, ..c.status };
        Reply::Say(a)
    });
    let Answer::List(_, l) = at(&rt).list() else { panic!("a list") };
    assert!(l.status.reason == REASON_BROKE && l.items.len() == 300 && e.asked().len() == 2);
    drop(e);
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn a_list_that_cannot_be_is_given_up() {
    let rt = scratch("uw-lie");
    let page = |total: u32, n: usize| {
        let (status, core) = (Status { total, ..Core::new(&[]).status }, Core::many(n));
        move |_: &ClientMsg| Reply::Say(ServerMsg::UserWords(UserWords { status, items: core.items(0, 256) }))
    };
    for (what, script, asked) in [
        ("no words, and there are some", page(5, 0), 2),
        ("more words than there are", page(5, 7), 1),
        ("a list without an end", page(u32::MAX, 256), 20),
    ] {
        let e = Fake::new(&rt, "engine.sock", Greeting::Welcome, script);
        assert!(matches!(at(&rt).list(), Answer::NoAnswer), "{what}");
        assert_eq!(e.asked().len(), asked, "{what}");
    }
    let e = Fake::new(&rt, "engine.sock", Greeting::Welcome, page(1, 1));
    assert!(matches!(at(&rt).first(0), First::NoAnswer), "words where none were asked for");
    drop(e);
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn an_engine_that_does_not_answer_is_not_an_empty_list() {
    let rt = scratch("uw-miss");
    let good = || ServerMsg::UserWords(UserWords { status: Core::new(&["甲乙"]).status, items: Core::new(&["甲乙"]).items(0, 9) });
    let whole = proto::encode_server(2, &good()).unwrap();
    let half = whole[..whole.len() / 2].to_vec();
    let cases: Vec<(&str, Greeting, Script)> = vec![
        ("still loading", Greeting::NotReady, Box::new(|_| panic!("asked"))),
        ("closed at the greeting", Greeting::Close, Box::new(|_| panic!("asked"))),
        ("closed", Greeting::Welcome, Box::new(|_| Reply::Close)),
        ("silent", Greeting::Welcome, Box::new(|_| Reply::Hang)),
        ("another answer", Greeting::Welcome, Box::new(|_| Reply::Say(ServerMsg::Cleared { ok: true }))),
        ("another number", Greeting::Welcome, Box::new(move |_| Reply::OtherNumber(good()))),
        ("half an answer", Greeting::Welcome, Box::new(move |_| Reply::Bytes(half.clone()))),
    ];
    let here = at(&rt);
    for (what, greeting, script) in cases {
        let _e = Fake::new(&rt, "engine.sock", greeting, script);
        let here = if what == "silent" { soon(&rt) } else { at(&rt) };
        assert!(matches!(here.list(), Answer::NoAnswer), "{what}");
        assert!(matches!(got(What::Count, &here), Got::Count(Seen::NoAnswer)), "{what}");
        assert!(matches!(got(What::Look(Status::default()), &here), Got::List(Answer::NoAnswer)), "{what}");
    }
    // On the second page.
    let mut c = Core::many(300);
    let e = Fake::new(&rt, "engine.sock", Greeting::Welcome, move |m| if *m == page_at(0) { Reply::Say(c.answer(m)) } else { Reply::Close });
    assert!(matches!(here.list(), Answer::NoAnswer) && e.asked().len() == 2);
    drop(e);
    // Nobody is there: a socket that a process left behind, then no folder, then no XDG_RUNTIME_DIR.
    let left_behind = rt.join("bopomola/ibus.sock");
    drop(UnixListener::bind(&left_behind).unwrap());
    std::fs::set_permissions(&left_behind, std::fs::Permissions::from_mode(0o700)).unwrap();
    for _ in 0..2 {
        assert!(matches!(here.list(), Answer::NotRunning));
        assert!(matches!(got(What::Count, &here), Got::Count(Seen::NotRunning)));
        assert!(matches!(got(What::Look(Status::default()), &here), Got::List(Answer::NotRunning)));
        let _ = std::fs::remove_dir_all(rt.join("bopomola"));
    }
    assert!(matches!(Env { runtime_dir: None, ..at(&rt) }.list(), Answer::NotRunning));
    std::fs::remove_dir_all(&rt).unwrap();
}

/// docs/spec/linux.md §10.3: the engine that has the file is the one that is asked, and the other never hides it.
#[test]
fn of_two_engines_the_one_with_the_file_counts() {
    let rt = scratch("uw-two");
    let here = at(&rt);
    let closed = || shared(Core { status: Status::default(), ..Core::new(&[]) });
    for (holder, other) in [("ibus.sock", "engine.sock"), ("engine.sock", "ibus.sock")] {
        let core = shared(Core::many(300));
        let h = Fake::core(&rt, holder, &core);
        let o = Fake::core(&rt, other, &closed());
        let Answer::List(Some(engine), l) = here.list() else { panic!("a list") };
        assert!(l.items.len() == 300 && SOCKETS[engine.idx] == holder);
        // Both for the first page, one for the rest.
        assert!(h.asked() == [page_at(0), page_at(256)] && o.asked() == [page_at(0)]);
        assert_eq!(here.change(Change::Remove { engine, version: l.status.version, index: 7 }), Some(DONE));
        assert_eq!(here.change(Change::Discard { engine, version: 0, what: DISCARD_LINES }), Some(STALE));
        assert_eq!(here.change(Change::Clear), Some(DONE));
        let changes = [
            ClientMsg::RemoveUserWord { version: 100, index: 7 },
            ClientMsg::DiscardUnreadable { version: 0, what: 1 },
            STATUS_ONLY,
            ClientMsg::ClearUserWords,
        ];
        assert!(h.asked() == changes && core.lock().unwrap().words.is_empty());
        assert!(o.asked() == [STATUS_ONLY], "the other one gets no change");

        // One that has something wrong with it does not hide the list.
        drop(o);
        for greeting in [Greeting::NotReady, Greeting::Close, Greeting::Welcome] {
            let _o = Fake::new(&rt, other, greeting, |_| Reply::Hang);
            // Slow enough for the one that answers.
            let here = Env { wait: SHORT * 3, ..at(&rt) };
            assert!(matches!(here.list(), Answer::List(Some(_), _)));
        }
        drop(h);
        // But without the one that has the file, nobody knows.
        let _h = Fake::core(&rt, holder, &closed());
        let o = Fake::new(&rt, other, Greeting::NotReady, |_| Reply::Close);
        assert!(matches!(here.list(), Answer::NoAnswer));
        drop(o);
        let _o = Fake::core(&rt, other, &closed());
        let Answer::List(None, l) = here.list() else { panic!("no engine has the file") };
        assert!(l.status.state == STATE_CLOSED && l.items.is_empty());
        assert!(matches!(got(What::Look(l.status), &here), Got::Same));
        assert_eq!(here.change(Change::Clear), Some(UNAVAILABLE));
    }
    // Something that is not a socket of the user's is not passed over.
    let _h = Fake::core(&rt, "ibus.sock", &shared(Core::new(&["甲乙"])));
    assert!(matches!(here.list(), Answer::List(..)));
    std::os::unix::fs::symlink(rt.join("bopomola/ibus.sock"), rt.join("bopomola/engine.sock")).unwrap();
    assert!(matches!(here.list(), Answer::NoAnswer));
    assert_eq!(here.change(Change::Clear), Some(FAILED));
    std::fs::remove_dir_all(&rt).unwrap();
}

/// The engine is another one after a restart: its list is fetched from the beginning, and it gets no change meant for the one before.
#[test]
fn an_engine_that_took_the_place_of_another_is_another() {
    let rt = scratch("uw-again");
    let here = at(&rt);
    let new = shared(Core { status: Status { version: 9_000, ..Core::many(280).status }, ..Core::many(280) });
    let second = Arc::new(Mutex::new(None));
    let first = Fake::new(&rt, "engine.sock", Greeting::Welcome, {
        let (rt, new, second, mut old) = (rt.clone(), new.clone(), second.clone(), Core::many(300));
        move |m| {
            second.lock().unwrap().get_or_insert_with(|| Fake::core(&rt, "engine.sock", &new));
            Reply::Say(old.answer(m))
        }
    });
    let Answer::List(Some(engine), l) = here.list() else { panic!("a list") };
    assert!(l.status.version == 9_000 && l.items.len() == 280);
    assert!(first.asked() == [page_at(0)]);
    let e = second.lock().unwrap().take().unwrap();
    assert!(e.asked() == [page_at(0), page_at(256)]);

    let third = shared(Core { status: l.status, ..Core::many(280) });
    let t = Fake::core(&rt, "engine.sock", &third);
    assert_eq!(here.change(Change::Remove { engine, version: 9_000, index: 0 }), Some(STALE), "even with the same version");
    assert_eq!(here.change(Change::Discard { engine, version: 9_000, what: DISCARD_LINES }), Some(STALE));
    assert!(t.asked().is_empty() && third.lock().unwrap().words.len() == 280);
    // Clearing is not about a list: it goes to the engine that is there.
    assert_eq!(here.change(Change::Clear), Some(DONE));
    drop((t, e, first));
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn a_change_without_an_answer_is_not_known() {
    let rt = scratch("uw-unsure");
    let here = at(&rt);
    let status = Core::new(&["甲乙"]).status;
    for hang in [false, true] {
        let _e = Fake::new(&rt, "ibus.sock", Greeting::Welcome, move |m| match m {
            ClientMsg::ListUserWords { .. } => Reply::Say(ServerMsg::UserWords(UserWords { status, items: Vec::new() })),
            _ if hang => Reply::Hang,
            _ => Reply::Close,
        });
        let First::Holder(engine, _) = here.first(0) else { panic!("an engine") };
        for c in [Change::Clear, Change::Remove { engine, version: 100, index: 0 }, Change::Discard { engine, version: 100, what: DISCARD_CORRUPT }] {
            assert_eq!(if hang { Env { wait: SHORT * 2, ..at(&rt) }.change(c) } else { here.change(c) }, None);
        }
    }
    std::fs::remove_dir_all(&rt).unwrap();
}

/// Back in front: one message when nothing changed, else the whole list. Not only the version counts: a file that cannot be read keeps it.
#[test]
fn a_look_fetches_the_list_only_when_something_changed() {
    let rt = scratch("uw-look");
    let here = at(&rt);
    let core = shared(Core::new(&["甲乙", "丙丁"]));
    let e = Fake::core(&rt, "engine.sock", &core);
    let known = core.lock().unwrap().status;
    assert!(matches!(got(What::Look(known), &here), Got::Same) && e.asked() == [STATUS_ONLY]);
    let unavailable = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..known };
    for (known, now) in [
        (known, Status { version: 101, ..known }),
        (known, unavailable),
        (unavailable, Status { reason: REASON_OWNER, ..unavailable }),
        (known, Status { unreadable: 1, ..known }),
        (known, Status { has_corrupt: true, ..known }),
    ] {
        core.lock().unwrap().status = now;
        assert!(matches!(got(What::Look(known), &here), Got::List(Answer::List(_, l)) if l.status == now && l.items.len() == 2));
        assert!(e.asked() == [STATUS_ONLY, page_at(0)]);
    }
    drop(e);
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn nothing_is_asked_or_deleted_as_root() {
    let rt = scratch("uw-root");
    let files = tree(&rt);
    let e = Fake::core(&rt, "engine.sock", &shared(Core::new(&["甲乙"])));
    let root = Env { root: true, ..at(&rt) };
    assert!(matches!(root.list(), Answer::NoAnswer) && root.change(Change::Clear) == Some(FAILED) && e.asked().is_empty());
    drop(e);
    assert_eq!((root.change(Change::Clear), left(&files)), (Some(FAILED), ALL.len()));
    std::fs::remove_dir_all(&rt).unwrap();
}

// ---- without an engine ----

const WORDS: [&str; 3] = ["userwords.tsv", "userwords.tsv.tmp", "userwords.tsv.corrupt"];
const ALL: [&str; 8] =
    ["userwords.tsv", "userwords.tsv.tmp", "userwords.tsv.corrupt", "learning.tsv", "learning.tsv.tmp", "learning.tsv.corrupt", "learning.tsv.prev", "other"];

/// `data/bopomola/learning` with every file, each with its name in it; returns that folder.
fn tree(rt: &Path) -> PathBuf {
    let dir = rt.join("data/bopomola/learning");
    std::fs::create_dir_all(&dir).unwrap();
    for d in [&dir, &rt.join("data/bopomola")] {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    for f in ALL {
        std::fs::write(dir.join(f), f).unwrap();
    }
    dir
}

/// How many of the files are there as they were.
fn left(dir: &Path) -> usize {
    ALL.iter().filter(|f| std::fs::read(dir.join(f)).is_ok_and(|b| b == f.as_bytes())).count()
}

#[test]
fn without_an_engine_exactly_the_three_files_go() {
    let rt = scratch("uw-off");
    let dir = tree(&rt);
    assert_eq!(at(&rt).change(Change::Clear), Some(DONE));
    assert!(WORDS.iter().all(|f| !dir.join(f).exists()) && left(&dir) == ALL.len() - 3);
    assert_eq!(at(&rt).change(Change::Clear), Some(DONE), "once more");
    // And the other way round.
    for f in WORDS {
        std::fs::write(dir.join(f), f).unwrap();
    }
    clear_learning_with(None, Some(rt.join("data").as_os_str()), None, euid()).unwrap();
    assert!(WORDS.iter().all(|f| dir.join(f).exists()) && left(&dir) == WORDS.len() + 1);
    // Nothing there: nothing is made.
    std::fs::remove_dir_all(rt.join("data")).unwrap();
    assert_eq!(at(&rt).change(Change::Clear), Some(DONE));
    assert!(!rt.join("data").exists());
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn files_that_are_not_only_the_users_are_not_deleted() {
    // Somebody has the lock.
    let rt = scratch("uw-lock");
    let dir = tree(&rt);
    let lock = std::fs::File::create(rt.join("data/bopomola/engine.lock")).unwrap();
    // SAFETY: a descriptor of this test.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    assert_eq!((at(&rt).change(Change::Clear), left(&dir)), (Some(FAILED), ALL.len()));
    drop(lock);
    let other = Env { uid: euid() + 1, runtime_dir: None, ..at(&rt) };
    assert_eq!((other.change(Change::Clear), left(&dir)), (Some(FAILED), ALL.len()), "the files of another account");
    std::fs::rename(&dir, rt.join("real")).unwrap();
    std::os::unix::fs::symlink(rt.join("real"), &dir).unwrap();
    assert_eq!((at(&rt).change(Change::Clear), left(&dir)), (Some(FAILED), ALL.len()), "the folder is a link");
    std::fs::remove_dir_all(&rt).unwrap();
    for f in WORDS {
        for how in ["symlink", "hard link", "fifo", "folder"] {
            let rt = scratch("uw-odd");
            let dir = tree(&rt);
            std::fs::remove_file(dir.join(f)).unwrap();
            std::fs::write(rt.join("target"), b"keep").unwrap();
            match how {
                "symlink" => std::os::unix::fs::symlink(rt.join("target"), dir.join(f)).unwrap(),
                "hard link" => std::fs::hard_link(rt.join("target"), dir.join(f)).unwrap(),
                "fifo" => mkfifo(&dir.join(f)),
                _ => std::fs::create_dir(dir.join(f)).unwrap(),
            }
            assert_eq!(at(&rt).change(Change::Clear), Some(FAILED), "{f}, {how}");
            assert!(std::fs::read(rt.join("target")).unwrap() == b"keep" && std::fs::symlink_metadata(dir.join(f)).is_ok(), "{f}, {how}");
            // Read last: a pipe has nobody to write to it.
            std::fs::remove_dir(dir.join(f)).or_else(|_| std::fs::remove_file(dir.join(f))).unwrap();
            assert_eq!(left(&dir), ALL.len() - 1, "{f}, {how}");
            std::fs::remove_dir_all(&rt).unwrap();
        }
    }
}

/// An engine that lives and cannot be asked has the files: they are not deleted behind its back.
#[test]
fn an_engine_that_fails_is_not_taken_for_none() {
    let rt = scratch("uw-on");
    let dir = tree(&rt);
    let status = Core::new(&["甲乙"]).status;
    let listing = move |m: &ClientMsg, then: Reply| match m {
        ClientMsg::ListUserWords { .. } => Reply::Say(ServerMsg::UserWords(UserWords { status, items: Vec::new() })),
        _ => then,
    };
    let said = |code| Reply::Say(ServerMsg::UserWordsDone { code });
    let cases: Vec<(&str, Option<u8>, Greeting, Script)> = vec![
        ("still loading", Some(FAILED), Greeting::NotReady, Box::new(|_| panic!("asked"))),
        ("closed at the greeting", Some(FAILED), Greeting::Close, Box::new(|_| panic!("asked"))),
        ("closed before the answer", Some(FAILED), Greeting::Welcome, Box::new(|_| Reply::Close)),
        ("silent", Some(FAILED), Greeting::Welcome, Box::new(|_| Reply::Hang)),
        ("closed at the clearing", None, Greeting::Welcome, Box::new(move |m| listing(m, Reply::Close))),
        ("could not", Some(FAILED), Greeting::Welcome, Box::new(move |m| listing(m, said(FAILED)))),
        ("done by the engine", Some(DONE), Greeting::Welcome, Box::new(move |m| listing(m, said(DONE)))),
    ];
    for (what, code, greeting, script) in cases {
        let _e = Fake::new(&rt, "engine.sock", greeting, script);
        let here = if what == "silent" { soon(&rt) } else { at(&rt) };
        assert_eq!((here.change(Change::Clear), left(&dir)), (code, ALL.len()), "{what}");
    }
    // The folder is open to others, or something else has the name of the socket.
    std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((at(&rt).change(Change::Clear), left(&dir)), (Some(FAILED), ALL.len()));
    std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(rt.join("bopomola/engine.sock"), b"").unwrap();
    assert_eq!((at(&rt).change(Change::Clear), left(&dir)), (Some(FAILED), ALL.len()));
    std::fs::remove_dir_all(&rt).unwrap();
}

// ---- what is held is zeroed ----

#[test]
fn the_words_do_not_stay_in_freed_memory() {
    const MARK: &str = "閱心閱心";
    let rt = scratch("uw-zero");
    let here = at(&rt);
    let core = shared(Core::new(&["甲乙", MARK, "丙丁"]));
    let e = Fake::core(&rt, "engine.sock", &core);
    let _w = Watch::new(&[MARK]);
    drop(here.list());
    assert_eq!(freed::seen(), 0, "the frame and the list");
    let mut m = Model::default();
    let list = m.open().unwrap().run(&here);
    assert!(m.finished(list).is_none());
    m.search(MARK);
    let rows = m.rows();
    assert!(rows.len() == 1 && rows[0].word().as_str() == MARK && rows[0].remove_label().ends_with(MARK));
    let gone = m.remove(&rows[0]).unwrap().run(&here);
    assert!(m.finished(gone).is_none() && m.rows().is_empty());
    assert!(m.leave(Exit::Back).is_some());
    drop(rows);
    assert_eq!(freed::seen(), 0, "the page and its rows");
    drop(e);
    // An answer that is not taken.
    core.lock().unwrap().add(MARK);
    let e = Fake::new(&rt, "engine.sock", Greeting::Welcome, move |m| Reply::OtherNumber(core.lock().unwrap().answer(m)));
    assert!(matches!(here.list(), Answer::NoAnswer));
    assert_eq!(freed::seen(), 0, "an answer to something else");
    drop(MARK.to_owned());
    assert_eq!(freed::seen(), 1, "the watch works");
    drop(e);
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn a_core_file_is_ruled_out() {
    assert!(no_core_file());
    let mut now = libc::rlimit { rlim_cur: 9, rlim_max: 9 };
    // SAFETY: a valid out pointer.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut now) }, 0);
    assert_eq!((now.rlim_cur, now.rlim_max), (1, 1), "0 would leave the program that collects crashes");
}

// ---- the pages ----

const HERE: Engine = Engine { idx: 0, id: SocketIdentity { dev: 1, ino: 2, peer_pid: Some(3) } };

/// What stands between the pages and the core.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Line {
    Good,
    /// No answer to the change, which was made or not; the list comes or not.
    NoCode { made: bool, list: bool },
    /// The answer comes, the list does not.
    NoList,
    NotRunning,
}

/// Does what `Job::run` does, on a core of the test.
fn run(job: Job, core: &mut Core, line: Line) -> Done {
    let list = |c: &Core| match line {
        Line::Good | Line::NoCode { list: true, .. } => {
            Answer::List((c.status.state != STATE_CLOSED).then_some(HERE), UserWords { status: c.told(), items: c.items(0, 9_999) }.into())
        }
        Line::NoCode { .. } | Line::NoList => Answer::NoAnswer,
        Line::NotRunning => Answer::NotRunning,
    };
    let got = match job.what {
        What::Count => Got::Count(match list(core) {
            Answer::List(..) => Seen::Status(core.told()),
            Answer::NotRunning => Seen::NotRunning,
            Answer::NoAnswer => Seen::NoAnswer,
        }),
        What::Look(known) if matches!(list(core), Answer::List(..)) && core.told() == known => Got::Same,
        What::Look(_) | What::List => Got::List(list(core)),
        What::Change(c) => {
            let m = match c {
                Change::Remove { version, index, .. } => ClientMsg::RemoveUserWord { version, index },
                Change::Discard { version, what, .. } => ClientMsg::DiscardUnreadable { version, what },
                Change::Clear => ClientMsg::ClearUserWords,
            };
            let code = match line {
                Line::NoCode { made: false, .. } => None,
                Line::NoCode { .. } => {
                    core.answer(&m);
                    None
                }
                Line::Good | Line::NoList => done_code(&core.answer(&m)),
                Line::NotRunning => Some(if matches!(c, Change::Clear) { DONE } else { STALE }),
            };
            Got::Changed(code, list(core))
        }
        What::Add(_) | What::LookInto(..) | What::LookAgain(..) | What::Import(..) => unreachable!("covered by real-socket import tests"),
    };
    Done { id: job.id, got }
}

/// The pages, their core, and the job that is out.
struct Desk {
    m: Model,
    core: Core,
    line: Line,
    job: Option<Job>,
    sent: Vec<String>,
}

impl Desk {
    fn opened(core: Core) -> Desk {
        let mut d = Desk { m: Model::default(), core, line: Line::Good, job: None, sent: Vec::new() };
        let job = d.m.open();
        d.out(job);
        d.settle();
        d
    }

    fn out(&mut self, job: Option<Job>) {
        let Some(job) = job else { return };
        if let What::Change(c) = &job.what {
            self.sent.push(match *c {
                Change::Remove { version, index, .. } => format!("remove {index} of {version}"),
                Change::Discard { version, what, .. } => format!("discard {what} of {version}"),
                Change::Clear => "clear".to_owned(),
            });
        }
        self.job = Some(job);
    }

    /// Answers the job that is out. False: there was none.
    fn step(&mut self) -> bool {
        let Some(job) = self.job.take() else { return false };
        let done = run(job, &mut self.core, self.line);
        let next = self.m.finished(done);
        self.out(next);
        true
    }

    fn settle(&mut self) {
        while self.step() {}
    }

    fn word(&self, name: &str) -> Word {
        self.m.rows().into_iter().find(|x| x.word().as_str() == name).unwrap_or_else(|| panic!("{name} is on screen"))
    }

    fn remove(&mut self, name: &str) {
        let word = self.word(name);
        self.remove_word(&word);
    }

    fn remove_word(&mut self, word: &Word) {
        let job = self.m.remove(word);
        self.out(job);
    }

    fn press(&mut self, b: Button) -> Option<Question> {
        match self.m.press(b) {
            Pressed::Nothing => None,
            Pressed::Start(job) => {
                self.out(Some(job));
                None
            }
            Pressed::Ask(q) => Some(q),
        }
    }

    fn accept(&mut self, q: &Question) {
        let job = self.m.accept(q);
        self.out(job);
    }

    fn leave(&mut self, to: Exit) {
        let job = self.m.leave(to);
        self.out(job);
    }

    fn activated(&mut self) {
        let job = self.m.activated();
        self.out(job);
    }

    /// The changes that were sent since the last time.
    fn sent(&mut self) -> Vec<String> {
        std::mem::take(&mut self.sent)
    }

    fn rows(&self) -> Vec<String> {
        self.m.rows().iter().map(|w| w.word().to_string()).collect()
    }

    /// From nowhere: the button that was pressed cannot have the keyboard any more.
    fn focus(&mut self) -> Option<String> {
        self.focus_from(&Keyboard::Nowhere)
    }

    fn focus_from(&mut self, now: &Keyboard) -> Option<String> {
        self.m.take_focus(now).map(|f| match f {
            Focus::Row(w) => w.word().to_string(),
            Focus::Search => "search".to_owned(),
        })
    }
}

#[test]
fn removals_pressed_together_take_the_right_words() {
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙", "丁丁"]));
    let (a, b) = (d.word("甲甲"), d.word("丙丙"));
    d.remove("甲甲");
    assert!(!d.m.can_remove(&a) && d.m.can_remove(&b));
    d.remove("甲甲");
    d.remove("丙丙");
    assert!(!d.m.can_remove(&b) && d.m.remove(&b).is_none(), "asked for already");
    assert_eq!(d.sent(), ["remove 0 of 100"], "one at a time");
    d.step();
    // Not place 2 any more, and of the new version.
    assert_eq!(d.sent(), ["remove 1 of 101"]);
    d.settle();
    assert!(d.sent().is_empty() && d.core.names() == ["乙乙", "丁丁"] && d.rows() == ["乙乙", "丁丁"]);
    assert!(d.m.said().is_none(), "nothing is said about what worked");
}

#[test]
fn a_removal_after_a_search_takes_the_word_that_is_shown() {
    let mut core = Core::new(&["甲甲", "乙丙", "丙乙"]);
    core.words[2].0 = "ㄅㄧㄥˇ ㄧˇ".to_owned();
    let mut d = Desk::opened(core);
    let all = ["甲甲", "乙丙", "丙乙"];
    for (query, want) in [("丙", &all[1..]), ("丙乙", &all[2..]), ("ㄧˇ", &all[2..]), ("ㄧ ㄧ", &all[..2]), ("x", &[]), ("", &all)] {
        d.m.search(query);
        assert_eq!(d.rows(), want, "{query}");
        assert_eq!(d.m.placeholder(&Settings::default()), want.is_empty().then_some("找不到符合的詞。"));
    }
    d.m.search("丙");
    let first = d.m.rows()[0].clone();
    d.remove_word(&first);
    assert_eq!(d.sent(), ["remove 1 of 100"]);
    d.settle();
    assert!(d.core.names() == ["甲甲", "丙乙"] && d.rows() == ["丙乙"], "the search stays");
}

#[test]
fn words_are_told_apart_unit_by_unit() {
    // Two that look the same, and one word with two readings.
    let mut core = Core::new(&["\u{F900}甲", "\u{8C48}甲", "\u{8C48}甲"]);
    core.words[2].0 = "ㄐ ㄐ".to_owned();
    let mut d = Desk::opened(core);
    let rows = d.m.rows();
    assert!(rows[0] != rows[1] && rows[1] != rows[2]);
    d.remove_word(&rows[2]);
    assert!(d.m.can_remove(&rows[0]) && d.m.can_remove(&rows[1]));
    assert_eq!(d.sent(), ["remove 2 of 100"]);
    d.settle();
    d.m.search("\u{F900}");
    assert_eq!(d.m.rows().len(), 1);
}

/// A button is of its word: pressed after other words came or went, it removes that word or nothing.
#[test]
fn a_button_from_an_older_list_removes_its_own_word() {
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙"]));
    let (a, b) = (d.word("甲甲"), d.word("乙乙"));
    d.core.add("新新");
    d.core.drop_word("乙乙");
    d.activated();
    d.settle();
    assert_eq!(d.rows(), ["新新", "甲甲", "丙丙"]);
    d.remove_word(&a);
    assert_eq!(d.sent(), ["remove 1 of 102"]);
    d.settle();
    d.remove_word(&b);
    d.settle();
    assert!(d.sent().is_empty() && d.core.names() == ["新新", "丙丙"]);
    assert!(d.m.can_change() && d.m.can_remove(&d.word("丙丙")), "nothing is left waiting");
}

#[test]
fn a_removal_from_an_older_list_is_sent_once_more() {
    // The word is still there, at another place.
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙"]));
    d.remove("乙乙");
    d.core.add("新新");
    d.step();
    assert_eq!(d.sent(), ["remove 1 of 100", "remove 2 of 101"]);
    d.settle();
    assert!(d.core.names() == ["新新", "甲甲"] && d.m.said().is_none());
    // Changed again before the second time.
    d.remove("甲甲");
    d.core.add("二二");
    d.step();
    d.core.add("三三");
    d.settle();
    assert_eq!(d.sent(), ["remove 1 of 102", "remove 2 of 103"]);
    assert_eq!(d.core.names(), ["三三", "二二", "新新", "甲甲"]);
    assert_eq!(d.m.said(), Some("清單剛剛變了，已重新讀取，請再按一次。"));
    // It works the next time, and what was said goes.
    d.remove("甲甲");
    assert!(d.m.said().is_none());
    d.settle();
    assert_eq!(d.core.names(), ["三三", "二二", "新新"]);
    // Gone in the meantime.
    d.sent();
    d.remove("二二");
    d.core.drop_word("二二");
    d.settle();
    assert!(d.sent().len() == 1 && d.m.said().is_none() && d.core.names() == ["三三", "新新"]);
}

#[test]
fn a_word_that_waits_and_is_gone_is_not_sent() {
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙"]));
    for x in ["甲甲", "乙乙", "丙丙"] {
        d.remove(x);
    }
    d.core.drop_word("乙乙");
    d.settle();
    // The first one was of the older version, and sent again.
    assert_eq!(d.sent(), ["remove 0 of 100", "remove 0 of 101", "remove 0 of 102"]);
    assert!(d.core.words.is_empty() && d.m.said().is_none());
}

#[test]
fn a_removal_that_did_not_work_is_said() {
    let two = || Core::new(&["甲甲", "乙乙"]);
    for (code, said) in [(FAILED, "沒有移除，請再試一次。"), (UNAVAILABLE, "沒有移除，自訂詞的檔案現在不能用。")] {
        let mut d = Desk::opened(two());
        d.core.codes.push_back(code);
        d.remove("甲甲");
        d.settle();
        assert!(d.sent().len() == 1 && d.m.said() == Some(said) && d.m.can_remove(&d.word("甲甲")), "{code}");
    }
    // No answer: the list says what became of it.
    for (made, said) in [(true, None), (false, Some("沒有移除，請再試一次。"))] {
        let mut d = Desk::opened(two());
        d.line = Line::NoCode { made, list: true };
        d.remove("甲甲");
        d.settle();
        assert!(d.sent().len() == 1 && d.m.said() == said, "not sent again by itself");
    }
    // A list of a file that cannot be used, or that no engine has open, does not say that the word is gone because it is not there.
    for (state, reason) in [(STATE_UNAVAILABLE, REASON_IO), (STATE_CLOSED, 0)] {
        for lost in [Line::NoCode { made: false, list: true }, Line::NoCode { made: false, list: false }] {
            let mut d = Desk::opened(two());
            d.line = lost;
            d.remove("甲甲");
            d.leave(Exit::Back);
            d.core = Core { status: Status { state, reason, ..Status::default() }, ..Core::new(&[]) };
            d.settle();
            assert!(d.m.take_left().is_none() && !d.m.is_leaving(), "nobody knows, so the page stays");
            d.line = Line::Good;
            d.activated();
            d.settle();
            assert!(d.m.said() == Some("沒有移除，自訂詞的檔案現在不能用。") && d.sent().len() == 1);
        }
    }
    // The file cannot be used any more: the ones that wait are not sent.
    let mut d = Desk::opened(two());
    d.core.codes.push_back(FAILED);
    d.remove("甲甲");
    d.remove("乙乙");
    d.core.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..d.core.status };
    d.settle();
    assert!(d.sent().len() == 1 && d.m.said() == Some("沒有移除，自訂詞的檔案現在不能用。"));
    assert!(!d.m.can_remove(&d.word("甲甲")) && d.m.can_change(), "nothing is left waiting");
    // Half done: it stays, and says so.
    let mut core = two();
    core.words[0].2 = true;
    let d = Desk::opened(core);
    assert!(d.word("甲甲").unfinished() && !d.word("乙乙").unfinished() && d.m.can_remove(&d.word("甲甲")));
}

/// No answer and no list: what waits is not sent later, and it is said as soon as a list tells.
#[test]
fn removals_that_were_given_up_are_said() {
    for made in [false, true] {
        let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙"]));
        d.line = Line::NoCode { made, list: false };
        d.remove("甲甲");
        d.remove("乙乙");
        d.settle();
        assert!(d.sent().len() == 1 && d.m.said().is_none() && d.m.rows().is_empty() && !d.m.has_list());
        assert!(d.m.view().is_some_and(|v| v.notices[0].text == "讀不到自訂詞。"));
        d.line = Line::Good;
        assert!(d.press(Button::ListAgain).is_none());
        d.settle();
        assert_eq!(d.m.said(), Some("沒有移除，請再試一次。"));
        assert!(d.sent().is_empty() && d.core.names().contains(&"乙乙".to_owned()) && d.m.can_remove(&d.word("乙乙")));
        // Once.
        d.remove("乙乙");
        d.settle();
        assert!(d.m.said().is_none() && !d.core.names().contains(&"乙乙".to_owned()));
    }
    // It was done after all: nothing to say.
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙"]));
    d.line = Line::NoCode { made: true, list: false };
    d.remove("甲甲");
    d.settle();
    d.line = Line::Good;
    d.activated();
    d.settle();
    assert!(d.m.said().is_none() && d.rows() == ["乙乙"]);
    // The file cannot be used by then.
    d.line = Line::NoCode { made: false, list: false };
    d.remove("乙乙");
    d.settle();
    d.line = Line::Good;
    d.core.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..d.core.status };
    d.activated();
    d.settle();
    assert_eq!(d.m.said(), Some("沒有移除，自訂詞的檔案現在不能用。"));
    // The engine ended between the list and the press.
    let mut d = Desk::opened(Core::new(&["甲甲"]));
    d.line = Line::NotRunning;
    d.remove("甲甲");
    d.settle();
    d.line = Line::Good;
    d.activated();
    d.settle();
    assert_eq!(d.m.said(), Some("沒有移除，請再試一次。"));
}

#[test]
fn the_keyboard_goes_to_the_next_row() {
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙", "丁丁", "戊戊"]));
    assert!(d.focus().is_none(), "not before a removal");
    d.remove("乙乙");
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("丙丙"));
    assert!(d.focus().is_none(), "once");
    d.remove("戊戊");
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("丁丁"), "the one before, at the end");
    for x in ["丙丙", "丁丁"] {
        d.remove(x);
    }
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("甲甲"));
    d.core.codes.push_back(FAILED);
    d.remove("甲甲");
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("甲甲"), "it is still there");
    d.remove("甲甲");
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("search"));
    // Only among the rows on screen, and after the last of several.
    let mut d = Desk::opened(Core::new(&["甲一", "乙乙", "甲二", "丙丙", "甲三"]));
    d.m.search("甲");
    d.remove("甲一");
    d.remove("甲二");
    d.step();
    assert!(d.focus().is_none());
    d.settle();
    assert_eq!(d.focus().as_deref(), Some("甲三"));
    // The last of several is gone before its turn: from its row the keyboard goes on all the same.
    let mut d = Desk::opened(Core::new(&["甲甲", "乙乙", "丙丙", "丁丁"]));
    d.remove("乙乙");
    d.remove("丙丙");
    let now = Keyboard::Row(d.word("丙丙"));
    d.core.words.remove(2);
    (d.core.status.version, d.core.status.total) = (101, 3);
    d.settle();
    assert_eq!((d.rows(), d.focus_from(&now).as_deref()), (vec!["甲甲".to_owned(), "丁丁".to_owned()], Some("丁丁")));
    // Also when it was far from the one before it, and when no removal was sent at all.
    let mut d = Desk::opened(Core::many(8));
    d.remove(&nth(1));
    d.remove(&nth(6));
    let now = Keyboard::Row(d.word(&nth(6)));
    d.core.drop_word(&nth(6));
    d.settle();
    assert_eq!(d.focus_from(&now), Some(nth(7)));
    for (x, next) in [(5, 7), (0, 2)] {
        d.activated();
        d.remove(&nth(x));
        d.core.drop_word(&nth(x));
        d.sent();
        d.settle();
        assert!(d.sent().is_empty());
        assert_eq!(d.focus(), Some(nth(next)));
    }
}

/// Whatever goes or comes elsewhere meanwhile: from the last word that was pressed to the first one after it that is still there, or else to the last row.
#[test]
fn the_keyboard_goes_to_the_next_row_in_any_order() {
    let (mut went, mut unsent) = (0, 0);
    for round in 0..20_000u64 {
        let mut rng = Rng(0xF0C5 + round);
        let mut next = 8;
        let mut d = Desk::opened(Core::many(next));
        // Every word there ever was, as the list has them.
        let mut order = d.rows();
        let (mut last, mut gone_elsewhere) = (String::new(), HashSet::new());
        for _ in 0..30 {
            match rng.below(8) {
                0..=2 if !d.rows().is_empty() => {
                    let b = rng.pick(&d.m.rows()).clone();
                    if d.m.can_remove(&b) {
                        last = b.word().to_string();
                        d.remove_word(&b);
                    }
                }
                3 if !d.core.words.is_empty() => {
                    let x = rng.pick(&d.core.names()).clone();
                    d.core.drop_word(&x);
                    gone_elsewhere.insert(x);
                }
                4 => {
                    d.core.add(&nth(next));
                    order.insert(0, nth(next));
                    next += 1;
                }
                5 => d.activated(),
                n => {
                    if n == 6 {
                        d.core.codes.push_back(FAILED);
                    }
                    d.step();
                    d.core.codes.clear();
                }
            }
            if let Some(to) = d.focus() {
                let rows = d.rows();
                let at = order.iter().position(|x| *x == last).unwrap();
                let want = order[at..].iter().find(|x| rows.contains(x)).or(rows.last()).map_or("search", |x| x.as_str());
                assert_eq!(to, want, "round {round}: after {last}, in {rows:?}");
                went += 1;
                unsent += u32::from(gone_elsewhere.contains(&last));
            }
        }
    }
    assert!(went > 10_000 && unsent > 2_000, "{went} {unsent}");
}

#[test]
fn what_is_said_after_clearing() {
    let clean = Status { state: STATE_READY, version: 7, ..Status::default() };
    let yes = "已清除自訂詞。";
    let failed = "有檔案沒有刪掉，請再試一次。";
    let unsure = "不確定有沒有清掉，請再試一次。";
    let mut d = Desk::opened(Core::new(&["甲甲"]));
    let q = d.m.ask_clear().unwrap();
    d.accept(&q);
    assert!(!d.m.can_clear() && !d.m.can_change());
    d.settle();
    assert!(d.sent() == ["clear"] && d.m.said() == Some(yes) && d.core.words.is_empty() && d.m.can_clear());
    let (no_code, nothing) = (Line::NoCode { made: false, list: true }, Line::NoCode { made: false, list: false });
    for (code, line, after, said) in [
        (Some(FAILED), Line::Good, clean, failed),
        (Some(UNAVAILABLE), Line::Good, clean, failed),
        (Some(DONE), Line::NoList, clean, yes),
        (Some(DONE), Line::NotRunning, clean, yes),
        // No answer: an empty list is not enough.
        (None, no_code, clean, yes),
        (None, no_code, Status { has_corrupt: true, ..clean }, unsure),
        (None, no_code, Status { unreadable: 1, ..clean }, unsure),
        (None, no_code, Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..clean }, unsure),
        (None, no_code, Status { total: 1, ..clean }, unsure),
        (None, nothing, clean, unsure),
    ] {
        let mut d = Desk::opened(Core::new(&["甲甲"]));
        let q = d.m.ask_clear().unwrap();
        d.accept(&q);
        d.core.codes.extend(code);
        (d.line, d.core.status) = (line, after);
        d.settle();
        assert_eq!(d.m.said(), Some(said), "{code:?} {line:?}");
    }
    // Without the input method, and without knowing what is there.
    for (line, notice) in [(Line::NotRunning, "請先切換到善解輸入法"), (Line::NoList, "讀不到自訂詞。")] {
        let mut d = Desk::opened(Core::new(&[]));
        d.line = line;
        d.activated();
        d.settle();
        assert!(d.m.view().is_some_and(|v| v.notices[0].text.starts_with(notice)));
        assert!(d.m.can_clear() && !d.m.has_list() && d.m.placeholder(&Settings::default()).is_none());
        let q = d.m.ask_clear().unwrap();
        d.accept(&q);
        d.settle();
        assert!(d.sent() == ["clear"] && d.m.said() == Some(yes));
    }
}

#[test]
fn what_is_said_after_a_deletion() {
    let start = || {
        let mut c = Core::new(&["甲甲"]);
        c.status = Status { unreadable: 3, has_corrupt: true, ..c.status };
        c
    };
    let failed = "沒有刪掉，請再試一次。";
    for button in [Button::DiscardLines, Button::DiscardCorrupt] {
        let what = if button == Button::DiscardLines { 1 } else { 2 };
        for (code, line, said) in [
            (None, Line::Good, Some("已刪除。")),
            (Some(FAILED), Line::Good, Some(failed)),
            (Some(UNAVAILABLE), Line::Good, Some("沒有刪掉，自訂詞的檔案現在不能用。")),
            (Some(STALE), Line::Good, Some("清單剛剛變了，已重新讀取，請再確認一次。")),
            (None, Line::NoCode { made: false, list: true }, Some("不確定有沒有刪掉，已重新讀取清單。")),
            // These two would say that the list was read again.
            (Some(STALE), Line::NoList, None),
            (None, Line::NoCode { made: true, list: false }, None),
            (Some(FAILED), Line::NoList, Some(failed)),
        ] {
            let mut d = Desk::opened(start());
            let q = d.press(button).unwrap();
            assert!(d.sent().is_empty(), "not before the user agrees");
            d.accept(&q);
            d.core.codes.extend(code);
            d.line = line;
            d.settle();
            assert_eq!(d.sent(), [format!("discard {what} of 100")], "once, also when the list changed");
            assert_eq!(d.m.said(), said, "{code:?} {line:?}");
        }
    }
    // The older of two broken files; the later one takes its name.
    let twice = || {
        let mut c = Core::new(&[]);
        c.status = Status { state: STATE_UNAVAILABLE, reason: REASON_BROKEN_TWICE, has_corrupt: true, ..c.status };
        c
    };
    let mut d = Desk::opened(twice());
    let q = d.press(Button::DiscardOlder).unwrap();
    d.accept(&q);
    d.settle();
    assert!(d.core.status.has_corrupt && d.sent() == ["discard 2 of 100"]);
    assert_eq!(d.m.said(), Some("已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。"));
    // It could not be renamed: the core says the same, and the notices why it is of no use.
    let mut d = Desk::opened(twice());
    let q = d.press(Button::DiscardOlder).unwrap();
    d.core.codes.push_back(DONE);
    d.accept(&q);
    d.settle();
    assert_eq!(d.m.said(), Some("已刪除。"));
}

#[test]
fn trying_again() {
    let mut core = Core::new(&["甲甲"]);
    core.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..core.status };
    let mut d = Desk::opened(core);
    assert!(d.press(Button::ReadFileAgain).is_none() && d.sent() == ["discard 1 of 0"]);
    d.core.status.reason = REASON_OWNER;
    d.settle();
    assert_eq!(d.m.said(), Some("還是不能用。"));
    assert!(d.m.view().unwrap().notices[0].text.contains("屬於另一個帳號"), "the list was fetched again");
    // It can be read now.
    d.press(Button::ReadFileAgain);
    d.core.status = Status { state: STATE_READY, reason: 0, version: 101, ..d.core.status };
    d.settle();
    assert!(d.m.said().is_none() && d.m.view().unwrap().can_remove && d.sent() == ["discard 1 of 0"]);
    // The list itself.
    d.line = Line::NoList;
    d.core.changed();
    d.activated();
    d.settle();
    d.line = Line::Good;
    d.press(Button::ListAgain);
    assert!(d.m.placeholder(&Settings::default()) == Some("讀取中…") && d.m.view().is_none() && !d.m.can_clear());
    d.settle();
    assert!(d.sent().is_empty() && d.rows() == ["甲甲"]);
}

/// The question holds what was on screen when it was asked (docs/spec/user-words.md §6.4).
#[test]
fn a_question_is_about_the_list_it_was_asked_for() {
    let mut core = Core::new(&["甲甲"]);
    core.status = Status { unreadable: 3, has_corrupt: true, ..core.status };
    for (button, what, title) in [(Button::DiscardLines, 1, "要刪除沒有使用的 3 行嗎？"), (Button::DiscardCorrupt, 2, "要刪除壞掉的舊檔案嗎？")] {
        let mut d = Desk::opened(core.clone());
        let q = d.press(button).unwrap();
        d.core.status.unreadable = 12;
        d.core.changed();
        d.activated();
        d.settle();
        assert!(d.m.view().unwrap().notices[0].text.contains(" 12 "));
        assert_eq!(q.title(), title);
        d.accept(&q);
        assert_eq!(d.sent(), [format!("discard {what} of 100")]);
        d.settle();
        assert_eq!((d.core.status.unreadable, d.m.said()), (12, Some("清單剛剛變了，已重新讀取，請再確認一次。")));
    }
}

#[test]
fn nothing_else_is_asked_for_while_words_are_removed() {
    let mut core = Core::new(&["甲甲", "乙乙"]);
    core.status = Status { unreadable: 3, has_corrupt: true, ..core.status };
    let mut d = Desk::opened(core);
    let q = d.press(Button::DiscardLines).unwrap();
    d.remove("甲甲");
    d.remove("乙乙");
    for _ in 0..2 {
        assert!(!d.m.can_change() && !d.m.can_clear() && d.m.ask_clear().is_none() && d.m.accept(&q).is_none());
        assert!(d.press(Button::DiscardLines).is_none() && d.press(Button::ListAgain).is_none());
        d.step();
    }
    assert!(d.m.can_change() && d.m.can_clear() && d.sent().len() == 2);
    // A list on its way is given up for a change, and its answer is not taken.
    d.activated();
    let look = d.job.take().unwrap();
    let old = run(look, &mut d.core, Line::NoList);
    d.accept(&q);
    assert!(d.m.finished(old).is_none() && !d.m.can_change() && d.m.has_list());
    d.settle();
    assert!(d.sent() == ["discard 1 of 100"] && d.m.can_change());
}

#[test]
fn coming_to_the_front_looks_for_changes() {
    let mut m = Model::default();
    assert_eq!(m.summary(), "讀取中…");
    let job = m.activated().unwrap();
    assert!(matches!(job.what, What::Count) && m.activated().is_none(), "one at a time");
    let mut core = Core::new(&["甲甲"]);
    let next = m.finished(run(job, &mut core, Line::Good)).unwrap();
    assert!(m.summary() == "1 個" && matches!(next.what, What::Count), "and once more, for what came in between");
    core.add("乙乙");
    assert!(m.finished(run(next, &mut core, Line::Good)).is_none() && m.summary() == "2 個");
    assert!(m.rows().is_empty() && m.view().is_none(), "no words without the second level");
    for line in [Line::NotRunning, Line::NoList] {
        let job = m.activated().unwrap();
        assert!(m.finished(run(job, &mut core, line)).is_none() && m.summary() == "讀不到");
    }

    let mut d = Desk::opened(core);
    assert_eq!(d.m.summary(), "2 個");
    d.m.search("甲");
    let before = d.m.rows();
    let job = d.m.activated().unwrap();
    assert!(matches!(job.what, What::Look(s) if s == d.core.status));
    d.out(Some(job));
    d.settle();
    assert!(Rc::ptr_eq(&before[0].0, &d.m.rows()[0].0), "the same list");
    // In the middle of a change: afterwards.
    d.remove("甲甲");
    assert!(d.m.activated().is_none());
    d.step();
    assert!(matches!(d.job, Some(Job { what: What::Look(_), .. })));
    d.settle();
    assert_eq!(d.m.summary(), "1 個");
    // Without a list, the whole of it.
    d.line = Line::NotRunning;
    d.activated();
    d.settle();
    let job = d.m.activated().unwrap();
    assert!(matches!(job.what, What::List));
}

/// What was asked for has its result before the page goes, and a result that is not good is read first.
#[test]
fn leaving_waits_for_what_was_asked_for() {
    type Ask = fn(&mut Desk) -> Option<Question>;
    let asks: [Ask; 3] = [|d| d.m.ask_clear(), |d| d.press(Button::DiscardLines), |d| d.press(Button::DiscardCorrupt)];
    let core = || {
        let mut c = Core::new(&["甲甲", "乙乙", "丙丙"]);
        c.status = Status { unreadable: 3, has_corrupt: true, ..c.status };
        c
    };
    for to in [Exit::Back, Exit::Close] {
        // Nothing under way.
        let mut d = Desk::opened(core());
        d.leave(to);
        assert_eq!(d.m.take_left(), Some(to));
        assert!(d.m.take_left().is_none() && d.m.rows().is_empty() && !d.m.is_leaving());

        // Two removals.
        let mut d = Desk::opened(core());
        d.remove("甲甲");
        d.remove("乙乙");
        d.leave(to);
        assert!(d.m.take_left().is_none() && d.m.is_leaving() && !d.m.can_change());
        let last = d.word("丙丙");
        assert!(!d.m.can_remove(&last) && d.m.remove(&last).is_none(), "nothing more is taken on");
        d.step();
        assert!(d.m.take_left().is_none());
        d.step();
        assert!(d.m.take_left() == Some(to) && d.core.names() == ["丙丙"]);

        // One of them did not work: the page stays and says so. Then it goes.
        let mut d = Desk::opened(core());
        d.core.codes.push_back(FAILED);
        d.remove("甲甲");
        d.remove("乙乙");
        d.leave(to);
        d.settle();
        assert!(d.m.take_left().is_none() && !d.m.is_leaving() && d.m.said().is_some() && d.core.names() == ["甲甲", "丙丙"]);
        d.leave(to);
        assert_eq!(d.m.take_left(), Some(to));

        for ask in asks {
            for (code, line, goes) in [
                (None, Line::Good, true),
                (Some(FAILED), Line::Good, false),
                (Some(UNAVAILABLE), Line::Good, false),
                (None, Line::NoCode { made: false, list: true }, false),
                (None, Line::NoCode { made: true, list: false }, false),
                (Some(DONE), Line::NoList, true),
            ] {
                let mut d = Desk::opened(core());
                let q = ask(&mut d).unwrap();
                d.accept(&q);
                d.core.codes.extend(code);
                d.line = line;
                d.leave(to);
                assert!(d.m.take_left().is_none(), "no result yet");
                d.settle();
                assert_eq!(d.m.take_left(), goes.then_some(to), "{code:?} {line:?}");
                assert!(!d.m.is_leaving());
            }
        }
    }
    // The list changed under the question: the user has to agree again.
    let mut d = Desk::opened(core());
    let q = d.press(Button::DiscardLines).unwrap();
    d.accept(&q);
    d.core.changed();
    d.leave(Exit::Back);
    d.settle();
    assert!(d.m.take_left().is_none() && d.m.said().is_some());
    // A list that did not come: removals nobody knows about.
    let mut d = Desk::opened(core());
    d.remove("甲甲");
    d.leave(Exit::Back);
    d.line = Line::NoCode { made: false, list: false };
    d.settle();
    assert!(d.m.take_left().is_none() && !d.m.is_leaving());
    // The window is closed while the page waits to go back: it closes, whichever came first.
    for order in [[Exit::Back, Exit::Close], [Exit::Close, Exit::Back]] {
        let mut d = Desk::opened(core());
        d.remove("甲甲");
        order.into_iter().for_each(|to| d.leave(to));
        d.settle();
        assert_eq!(d.m.take_left(), Some(Exit::Close));
    }
}

/// What the user presses after going on is meant for what has the keyboard then.
#[test]
fn the_keyboard_is_not_taken_from_where_the_user_went() {
    let all = ["甲甲", "乙乙", "丙丙", "丁丁"];
    let from = |now: &dyn Fn(&Desk) -> Keyboard| {
        let mut d = Desk::opened(Core::new(&all));
        d.remove("乙乙");
        // Before the answer.
        let now = now(&d);
        d.settle();
        let to = d.focus_from(&now);
        assert!(d.focus().is_none(), "once");
        to
    };
    let row = |name: &'static str| move |d: &Desk| Keyboard::Row(d.word(name));
    assert_eq!(from(&row("乙乙")).as_deref(), Some("丙丙"), "still in the row that goes");
    assert_eq!(from(&|_| Keyboard::Nowhere).as_deref(), Some("丙丙"));
    for name in ["甲甲", "丙丙", "丁丁"] {
        assert!(from(&row(name)).is_none(), "{name}");
    }
    assert!(from(&|_| Keyboard::Elsewhere).is_none());
    // Of two that were pressed the last one counts.
    let mut d = Desk::opened(Core::new(&all));
    d.remove("乙乙");
    d.remove("甲甲");
    let now = Keyboard::Row(d.word("甲甲"));
    d.settle();
    assert_eq!(d.focus_from(&now).as_deref(), Some("丙丙"));
    // It could not be removed: back to its button, but not from elsewhere.
    for (name, want) in [("丙丙", Some("丙丙")), ("丁丁", None)] {
        d.core.codes.push_back(FAILED);
        d.remove("丙丙");
        let now = Keyboard::Row(d.word(name));
        d.settle();
        assert_eq!(d.focus_from(&now).as_deref(), want);
    }
}

/// Late answers and presses do nothing once the page is left.
#[test]
fn nothing_happens_after_the_page_was_left() {
    let mut core = Core::new(&["甲甲", "乙乙"]);
    core.status = Status { unreadable: 3, has_corrupt: true, ..core.status };
    let mut d = Desk::opened(core);
    let (word, lines, clear) = (d.word("甲甲"), d.press(Button::DiscardLines).unwrap(), d.m.ask_clear().unwrap());
    let other = Rc::downgrade(&d.word("乙乙").0);
    d.activated();
    let late = d.job.take().unwrap();
    d.core.changed();
    let late = run(late, &mut d.core, Line::Good);
    assert!(matches!(late.got, Got::List(_)));
    d.leave(Exit::Back);
    assert!(other.upgrade().is_none(), "the words are gone at once");
    let count = d.job.take().unwrap();
    assert!(matches!(count.what, What::Count));
    let pressed = |m: &mut Model| {
        assert!(m.remove(&word).is_none() && !m.can_remove(&word) && m.accept(&lines).is_none() && m.accept(&clear).is_none() && m.ask_clear().is_none());
        for b in [Button::DiscardLines, Button::DiscardCorrupt, Button::DiscardOlder, Button::ReadFileAgain, Button::ListAgain] {
            assert!(matches!(m.press(b), Pressed::Nothing));
        }
        m.search("甲");
        assert!(m.rows().is_empty() && m.said().is_none() && m.view().is_none() && !m.has_list() && m.placeholder(&Settings::default()).is_none() && m.take_focus(&Keyboard::Nowhere).is_none());
    };
    pressed(&mut d.m);
    assert!(d.m.finished(late).is_none());
    pressed(&mut d.m);
    let done = run(count, &mut d.core, Line::Good);
    assert!(d.m.finished(done).is_none());
    pressed(&mut d.m);
    assert_eq!(d.m.summary(), "2 個，有檔案壞了");
    // Opened again: nothing of before.
    let job = d.m.open();
    assert!(d.m.open().is_none() && d.m.placeholder(&Settings::default()) == Some("讀取中…"));
    d.out(job);
    d.settle();
    assert!(d.sent().is_empty() && d.rows() == ["甲甲", "乙乙"] && d.m.said().is_none());
    // A job whose thread ended early is one without an answer.
    d.remove("甲甲");
    let id = d.job.take().unwrap().id();
    assert!(d.m.finished(Done::lost(id)).is_none() && !d.m.has_list() && d.m.can_change());
}

/// Any order of presses, changes elsewhere, lost answers and leavings: only words that were pressed are removed, a removal that is dropped is said, and in
/// the end nothing is left waiting.
#[test]
fn in_any_order_only_pressed_words_are_removed() {
    const SEED: u64 = 0x5EED_0000;
    let (mut removed, mut said, mut left) = (0, 0, 0);
    for round in 0..6_000u64 {
        let mut rng = Rng(SEED + round);
        let mut next = 6;
        let mut d = Desk::opened(Core::many(next));
        let mut pressed: HashSet<String> = HashSet::new();
        // Of those, the ones that are neither gone nor said not to be.
        let mut open: HashSet<String> = HashSet::new();
        let mut buttons = d.m.rows();
        let kept = |m: &Model, open: &mut HashSet<String>| {
            open.retain(|x| m.removing.iter().chain(&m.given_up).any(|r| r.word().as_str() == x));
        };
        for step in 0..60 {
            let at = || format!("seed {SEED:#x} round {round} step {step}");
            match rng.below(12) {
                0..=3 if !buttons.is_empty() => {
                    let b = rng.pick(&buttons).clone();
                    if d.m.can_remove(&b) {
                        pressed.insert(b.word().to_string());
                        open.insert(b.word().to_string());
                    }
                    d.remove_word(&b);
                }
                4 => {
                    d.core.add(&nth(next));
                    next += 1;
                }
                5 if !d.core.words.is_empty() => {
                    let gone = rng.pick(&d.core.names()).clone();
                    d.core.drop_word(&gone);
                }
                6 => {
                    d.core.hidden = !d.core.hidden && rng.below(3) == 0;
                    d.activated();
                }
                // The rows on screen are drawn again; until then they are those of before.
                7 => buttons = d.m.rows(),
                8 if rng.below(3) == 0 => {
                    if !d.m.busy() {
                        // Left with the page saying that there is no list.
                        open.retain(|x| !d.m.given_up.iter().any(|r| r.word().as_str() == x));
                    }
                    d.leave(if rng.below(2) == 0 { Exit::Back } else { Exit::Close });
                }
                _ => {}
            }
            if rng.below(3) == 0 {
                let before = d.core.names();
                d.line = match rng.below(8) {
                    0 => Line::NoCode { made: rng.below(2) == 0, list: rng.below(2) == 0 },
                    1 => Line::NoList,
                    _ => Line::Good,
                };
                d.core.codes.clear();
                if rng.below(10) == 0 {
                    d.core.codes.push_back(FAILED);
                }
                let change = matches!(d.job, Some(Job { what: What::Change(_), .. }));
                d.step();
                let after = d.core.names();
                for gone in before.iter().filter(|x| !after.contains(x)) {
                    assert!(change && pressed.contains(gone), "{}: a word that was not pressed", at());
                    removed += 1;
                }
                assert!(before.len() - after.len() <= 1, "{}", at());
            }
            open.retain(|x| d.core.names().contains(x));
            if d.m.said().is_some() {
                said += 1;
                kept(&d.m, &mut open);
            }
            if d.m.take_left().is_some() {
                left += 1;
                assert!(open.is_empty(), "{}: left without a word about a removal", at());
                buttons.clear();
                let job = d.m.open();
                d.out(job);
            }
        }
        d.line = Line::Good;
        d.core.codes.clear();
        d.core.hidden = false;
        d.settle();
        d.activated();
        d.settle();
        open.retain(|x| d.core.names().contains(x));
        if d.m.said().is_some() {
            kept(&d.m, &mut open);
        }
        assert!(open.is_empty(), "seed {SEED:#x} round {round}: a removal was dropped without a word");
        assert!(!d.m.busy() && !d.m.is_leaving() && d.job.is_none(), "seed {SEED:#x} round {round}: something is left waiting");
        assert!(d.rows() == d.core.names() || d.m.take_left().is_some(), "seed {SEED:#x} round {round}: the list is old");
    }
    assert!(removed > 5_000 && said > 5_000 && left > 1_000, "{removed} {said} {left}");
}

#[test]
fn only_the_rows_that_changed_are_replaced() {
    let mut rng = Rng(0x0D1F);
    let word = |i: usize, unfinished: bool| Word(Rc::new(Entry { unfinished, reading: w("ㄧ").into(), word: w(&i.to_string()).into() }));
    let abc: Vec<Word> = (0..5).map(|i| word(i, false)).collect();
    let without = |i: usize| abc.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x.clone()).collect::<Vec<_>>();
    assert_eq!(changed_rows(&abc, &abc), (5, 0, 0));
    assert_eq!(changed_rows(&abc, &without(2)), (2, 1, 0));
    assert_eq!(changed_rows(&without(0), &abc), (0, 0, 1));
    assert_eq!(changed_rows(&abc, &[]), (0, 5, 0));
    let mut half = abc.clone();
    half[3] = word(3, true);
    assert_eq!(changed_rows(&abc, &half), (3, 1, 1), "the row says something else");
    for _ in 0..5_000 {
        let some = |rng: &mut Rng| (0..rng.below(7)).map(|_| word(rng.below(3), rng.below(4) == 0)).collect::<Vec<_>>();
        let (old, new) = (some(&mut rng), some(&mut rng));
        let (from, go, come) = changed_rows(&old, &new);
        let mut now = old.clone();
        now.splice(from..from + go, new[from..from + come].iter().cloned());
        assert!(now.len() == new.len() && now.iter().zip(&new).all(|(a, b)| a.looks_like(b)));
    }
}

#[test]
fn a_held_key_or_a_double_click_removes_one_word() {
    let mut p = Presses::default();
    assert!(p.key_down(SPACE, On::List));
    for on in [On::List, On::Elsewhere, On::Dialog, On::List] {
        assert!(!p.key_down(SPACE, on), "held: neither the next word nor the search box");
    }
    p.key_up(SPACE);
    assert!(p.key_down(SPACE, On::List), "pressed again");
    // Another key in between does not make it a press of its own.
    assert!(p.key_down(RETURN, On::List) && !p.key_down(SPACE, On::List));
    p.key_up(RETURN);
    assert!(!p.key_down(SPACE, On::List));
    p.key_up(SPACE);
    // Held since before the list was shown: not in the list, elsewhere as ever.
    assert!(p.key_down(SPACE, On::Elsewhere) && p.key_down(SPACE, On::Elsewhere) && !p.key_down(SPACE, On::List) && p.key_down(SPACE, On::Elsewhere));

    let start = Instant::now();
    let mut p = Presses::default();
    let mut click = |time: u32, x: f64, y: f64, on| p.click(Click { time, at: start, x, y }, on, DOUBLE);
    assert!(click(1_000, 10.0, 10.0, On::List));
    assert!(!click(1_200, 12.0, 14.0, On::List), "the second of a double click");
    assert!(!click(1_600, 10.0, 10.0, On::List), "and the third");
    assert!(click(2_001, 10.0, 10.0, On::List), "a click of its own");
    assert!(click(2_100, 10.0, 60.0, On::List) && click(2_200, 60.0, 60.0, On::List), "another row, another column");
    assert!(click(2_300, 60.0, 60.0, On::Elsewhere), "outside the list");
    assert!(!click(2_400, 60.0, 60.0, On::List), "on the button that opened the list, then in the list");
    // The clock of the events starts over.
    assert!(click(u32::MAX - 100, 0.0, 0.0, On::List) && !click(50, 0.0, 0.0, On::List) && click(500, 0.0, 0.0, On::List));
}

const SPACE: u32 = 65;
const RETURN: u32 = 36;
const DOUBLE: DoubleClick = DoubleClick { time: 400, distance: 5.0 };

/// The window of the confirmation lies over the list, and is another one.
#[test]
fn what_began_on_a_confirmation_does_not_go_on_in_the_list() {
    let start = Instant::now();
    // `time`: of the event; `at`: when the program comes to it.
    let click = |p: &mut Presses, time: u32, at: u64, (x, y), on| p.click(Click { time, at: start + Duration::from_millis(at), x, y }, on, DOUBLE);
    let (button, row) = ((200.0, 100.0), (560.0, 330.0));
    let closed = |at: u64| {
        let mut p = Presses::default();
        p.asked();
        assert!(!click(&mut p, 0, 0, row, On::List) && click(&mut p, 500, 500, row, On::Elsewhere), "under an open one");
        assert!(click(&mut p, 1_000, 1_000, button, On::Dialog) && click(&mut p, 1_100, 1_100, button, On::Dialog), "its own buttons take every click");
        p.answered(start + Duration::from_millis(at));
        p
    };
    // The second of a double click on its button: another place, as another window counts.
    assert!(!click(&mut closed(1_200), 1_300, 1_300, row, On::List));
    // Also when the program comes to it late, and that is all there is to tell by.
    assert!(!click(&mut closed(1_200), 1_500, 1_700, row, On::List));
    assert!(click(&mut closed(1_200), 1_501, 1_700, row, On::List));
    // The button was held for long: the time of a double click after the window closed counts too.
    assert!(!click(&mut closed(3_000), 3_400, 3_400, row, On::List));
    assert!(click(&mut closed(3_000), 3_401, 3_401, row, On::List), "a click of its own");
    let mut p = closed(3_000);
    assert!(click(&mut p, 3_100, 3_100, row, On::Elsewhere), "only the words are kept from it");
    assert!(!click(&mut p, 3_401, 3_401, row, On::List), "the second one at that place");
    // Not a key or a screen reader, which is no click.
    assert!(closed(3_000).key_down(SPACE, On::List));

    // The key that answered is held, and the window under it has the keyboard again.
    let mut p = Presses::default();
    assert!(p.key_down(RETURN, On::Dialog));
    p.answered(start);
    p.keyboard_left();
    for on in [On::Elsewhere, On::List, On::Dialog] {
        assert!(!p.key_down(RETURN, on), "it answers, and does nothing else");
    }
    p.key_up(RETURN);
    assert!(p.key_down(RETURN, On::List));
    // The one that opened it does not answer it.
    assert!(p.key_down(SPACE, On::Elsewhere) && !p.key_down(SPACE, On::Dialog));
    p.key_up(SPACE);
    assert!(p.key_down(SPACE, On::Dialog));
}

/// A key that went up where this program is not told.
#[test]
fn a_key_released_in_another_window_is_not_taken_for_held() {
    let mut p = Presses::default();
    assert!(p.key_down(SPACE, On::Elsewhere) && p.key_down(RETURN, On::List));
    p.keyboard_left();
    assert!(p.key_down(SPACE, On::List));
    assert!(!p.key_down(RETURN, On::List), "one that was pressed on a word might still be held");
}

#[test]
fn an_old_button_does_not_take_the_new_one_of_its_word_with_it() {
    let words = Desk::opened(Core::new(&["甲甲", "乙乙"])).m.rows();
    let mut b = Buttons::default();
    b.came(words[0].clone(), 1);
    b.came(words[1].clone(), 2);
    b.came(words[0].clone(), 3);
    assert!(b.of(&words[0]) == Some(3) && b.of(&words[1]) == Some(2), "the newer one");
    assert!(b.word(|b| *b == 1).as_ref() == Some(&words[0]) && b.word(|b| *b == 4).is_none());
    b.gone(|b| *b == 1);
    assert_eq!(b.all().iter().map(|(_, b)| *b).collect::<Vec<_>>(), [2, 3]);
    assert!(b.of(&words[0]) == Some(3) && b.word(|b| *b == 1).is_none());
    b.gone(|b| *b == 3);
    assert!(b.of(&words[0]).is_none() && b.of(&words[1]) == Some(2));
}

#[test]
fn the_page_is_opened_again_when_the_old_one_is_off_the_window() {
    let mut s = Subpage::default();
    assert!(s.open());
    s.close();
    assert!(!s.left(), "nobody asked for it");
    assert!(s.open());
    s.close();
    assert!(!s.open() && !s.open(), "not beside the one that is leaving");
    assert!(s.left(), "now");
    assert!(s.open());
    // Off the window without having been closed, with the window itself: not again.
    assert!(!s.left());
}

#[test]
fn subpage_slot_defers_cross_subpage_open_until_old_page_leaves() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Kind {
        UserWords,
        Inspect,
    }
    let mut slot = SubpageSlot::<Kind>::default();
    assert!(slot.open(Kind::UserWords));
    // Cannot open another subpage while UserWords is active.
    assert!(!slot.open(Kind::Inspect));
    // UserWords starts sliding out; clicking Inspect defers it rather than presenting immediately.
    slot.close(Kind::UserWords);
    assert!(!slot.open(Kind::Inspect));
    // Spurious `left` for the non-leaving kind changes nothing.
    assert_eq!(slot.left(Kind::Inspect), None);
    // When UserWords finishes leaving, Inspect is returned as the deferred target.
    assert_eq!(slot.left(Kind::UserWords), Some(Kind::Inspect));
    assert!(slot.open(Kind::Inspect));
    // Reverse direction: Inspect closes, UserWords requested during slide-out opens after Inspect leaves.
    slot.close(Kind::Inspect);
    assert!(!slot.open(Kind::UserWords));
    assert_eq!(slot.left(Kind::Inspect), Some(Kind::UserWords));
    assert!(slot.open(Kind::UserWords));
    // Same-page rapid re-open and latest-click-wins while leaving.
    slot.close(Kind::UserWords);
    assert!(!slot.open(Kind::UserWords));
    assert!(!slot.open(Kind::Inspect));
    assert_eq!(slot.left(Kind::UserWords), Some(Kind::Inspect));
    // Direct window close without `close()` clears active without returning a deferred open.
    assert!(slot.open(Kind::Inspect));
    assert_eq!(slot.left(Kind::Inspect), None);
    assert!(slot.open(Kind::UserWords));
}

#[test]
fn inspect_prefers_user_words_holder_even_when_learning_unavailable() {
    use shanjie_win_proto::inspect::{InspectCandidate, InspectGroup, InspectReadingResult, CTX_NONE, DONE, SRC_BASE};

    fn spawn_inspect_mock(path: PathBuf, user_words_state: u8, tag: &'static str) -> (Arc<AtomicBool>, JoinHandle<()>) {
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let Some((seq, msg)) = read_client_msg(&mut s) else { continue };
                        let mut cfg = ClientConfig::default();
                        // Both sockets report learning unavailable (e.g., lock holder failed learning_open).
                        cfg.learning_status_flags = proto::LEARNING_STATUS_UNAVAILABLE;
                        if matches!(msg, ClientMsg::Hello { .. }) {
                            write_server_msg(&mut s, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: cfg });
                        } else {
                            continue;
                        }
                        let Some((seq2, msg2)) = read_client_msg(&mut s) else { continue };
                        let reply = match msg2 {
                            ClientMsg::ListUserWords { .. } => ServerMsg::UserWords(UserWords {
                                status: Status { state: user_words_state, ..Status::default() },
                                items: Vec::new(),
                            }),
                            ClientMsg::InspectReading { .. } => ServerMsg::InspectReadingResult(InspectReadingResult {
                                code: DONE,
                                learning_read: true,
                                learning_unavailable: true,
                                truncated: false,
                                groups: vec![InspectGroup {
                                    reading: w(tag),
                                    candidates: vec![InspectCandidate {
                                        word: w(tag),
                                        rank: 1,
                                        source: SRC_BASE,
                                        rule_flags: 0,
                                        context_match: CTX_NONE,
                                        base_score: -1.0,
                                        effective_score: -1.0,
                                        learned_weight: 0.0,
                                        last_used_day: 0,
                                    }],
                                }],
                            }),
                            _ => continue,
                        };
                        write_server_msg(&mut s, seq2, &reply);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (stop, handle)
    }

    fn read_client_msg(s: &mut UnixStream) -> Option<(u64, ClientMsg)> {
        let mut len_b = [0u8; 4];
        s.read_exact(&mut len_b).ok()?;
        let len = u32::from_le_bytes(len_b) as usize;
        let mut buf = vec![0u8; len];
        buf[..4].copy_from_slice(&len_b);
        s.read_exact(&mut buf[4..]).ok()?;
        proto::decode_client(&buf)
    }

    fn write_server_msg(s: &mut UnixStream, seq: u64, m: &ServerMsg) {
        let f = proto::encode_server(seq, m).unwrap();
        let _ = s.write_all(&f);
    }

    // 1. ibus.sock (index 0) is STATE_CLOSED; engine.sock (index 1) holds user words (STATE_READY),
    //    even though BOTH report LEARNING_STATUS_UNAVAILABLE. `inspect` must choose engine.sock.
    let dir = scratch("inspect-holder");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock_dir = dir.join("bopomola");
    std::fs::create_dir_all(&sock_dir).unwrap();
    std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (s0, h0) = spawn_inspect_mock(sock_dir.join("ibus.sock"), STATE_CLOSED, "from-ibus");
    let (s1, h1) = spawn_inspect_mock(sock_dir.join("engine.sock"), STATE_READY, "from-holder");
    let env = Env::new(Some(dir.as_os_str()), None, None, euid());
    let res = env.inspect("測試".as_bytes(), b"").expect("inspect succeeds");
    assert_eq!(res.groups[0].reading, w("from-holder"));
    s0.store(true, Ordering::Relaxed);
    s1.store(true, Ordering::Relaxed);
    let _ = h0.join();
    let _ = h1.join();
    let _ = std::fs::remove_dir_all(&dir);

    // 2. When NO socket holds the lock (only STATE_CLOSED reachable), fallback still answers.
    let dir2 = scratch("inspect-fallback");
    std::fs::set_permissions(&dir2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock_dir2 = dir2.join("bopomola");
    std::fs::create_dir_all(&sock_dir2).unwrap();
    std::fs::set_permissions(&sock_dir2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (s2, h2) = spawn_inspect_mock(sock_dir2.join("ibus.sock"), STATE_CLOSED, "from-fallback");
    let env2 = Env::new(Some(dir2.as_os_str()), None, None, euid());
    let res2 = env2.inspect("測試".as_bytes(), b"").expect("fallback succeeds");
    assert_eq!(res2.groups[0].reading, w("from-fallback"));
    s2.store(true, Ordering::Relaxed);
    let _ = h2.join();
    let _ = std::fs::remove_dir_all(&dir2);
}

// ---- the texts ----

const SPEC: &str = include_str!("../../../docs/spec/user-words.md");

/// The rows of the tables of §6.4.
fn spec_rows() -> Vec<Vec<&'static str>> {
    let (_, rest) = SPEC.split_once("\n### 6.4 ").expect("§6.4");
    let (part, _) = rest.split_once("\n## 7.").expect("§7");
    part.lines().filter(|l| l.starts_with("| ")).map(|l| l.trim_matches('|').split('|').map(str::trim).collect()).collect()
}

#[test]
fn the_texts_are_those_of_the_spec() {
    let rows = spec_rows();
    let cell = |name: &str, n: usize| {
        let found: Vec<&Vec<&str>> = rows.iter().filter(|r| r[0].starts_with(name)).collect();
        assert_eq!(found.len(), 1, "one row {name}");
        found[0][n]
    };
    for (name, text) in [
        ("名稱、第二層的標題", text::TITLE),
        ("還沒收到回應", text::LOADING),
        ("搜尋框", text::SEARCH),
        ("移除做到一半的那一列", text::UNFINISHED),
        ("搜尋不到", text::NO_MATCH),
        ("說明旁的 ⓘ", text::REMOVE_NOTE),
        ("清除的按鈕", text::CLEAR),
        ("移除失敗（碼 3）", text::REMOVE_FAILED),
        ("移除時檔案不能用（碼 7）", text::REMOVE_UNAVAILABLE),
        ("移除時清單變過（碼 8）", text::REMOVE_STALE),
        ("清除成功", text::CLEARED),
        ("清除失敗（碼 3、7）", text::CLEAR_FAILED),
        ("清除沒收到回應", text::CLEAR_UNSURE),
        ("刪除行、刪除舊檔案成功", text::DELETED),
        ("刪除更早的那份成功", text::DELETED_OLDER),
        ("刪除行、刪除舊檔案失敗（碼 3）", text::DELETE_FAILED),
        ("刪除行、刪除舊檔案時檔案不能用（碼 7）", text::DELETE_UNAVAILABLE),
        ("刪除行、刪除舊檔案時清單變過（碼 8）", text::DELETE_STALE),
        ("刪除行、刪除舊檔案沒收到回應", text::DELETE_UNSURE),
        ("重試之後檔案仍不能用", text::STILL_UNAVAILABLE),
    ] {
        assert_eq!(cell(name, 1), text, "{name}");
    }
    assert!(SPEC.contains(&format!("第一層只有名稱、§6.3 的數量與「{}」", text::MANAGE)));
    let label = Desk::opened(Core::new(&["閱心"])).word("閱心").remove_label();
    assert_eq!(cell("每一列的移除", 1), format!("{}（那一列的詞）", *label));

    // The four questions.
    let status = Status { unreadable: 12, ..Status::default() };
    for (name, about) in [
        ("清除自訂詞", About::Clear),
        ("刪除沒使用的行", About::Lines),
        ("刪除舊檔案", About::Corrupt),
        ("刪除更早的那份（原因 4）", About::Older),
    ] {
        let q = Question { about, engine: None, status };
        assert_eq!(cell(name, 1).replace(" m ", " 12 "), q.title(), "{name}");
        let body = if cell(name, 2) == "同上" { cell("刪除舊檔案", 2) } else { cell(name, 2) };
        assert_eq!((body, cell(name, 3)), (q.body(), &*format!("{}／取消", q.yes())), "{name}");
        // Only clearing the file of a later version says so first.
        for reason in 0..=6 {
            let q = Question { status: Status { state: 2, reason, ..status }, ..q.clone() };
            let prefix = "這份是較新版本的善解存的。";
            assert!(SPEC.contains(&format!("那時的內文前面加「{prefix}」")));
            let want = if about == About::Clear && reason == REASON_NEWER { format!("{prefix}{body}") } else { body.to_owned() };
            assert_eq!(q.body(), want, "{name} {reason}");
        }
    }
}

/// Every status on the page: the text beside the name, what stands in place of the words and what can be pressed are those of `View`, which the test of
/// `windows/proto` compares with the table of docs/spec/user-words.md §6.3.
#[test]
fn every_status_is_shown_as_the_table_has_it() {
    let (mut seen, mut ways) = (0, 0);
    for state in 0..=2u8 {
        for reason in if state == 2 { 1..=6u8 } else { 0..=0 } {
            for (n, unreadable, has_corrupt) in [(0, 0, false), (2, 0, false), (0, 3, false), (2, 3, true), (0, 0, true)] {
                if state == 0 && (n, unreadable, has_corrupt) != (0, 0, false) {
                    continue;
                }
                let mut core = Core::many(n);
                core.status = Status { state, reason, unreadable, has_corrupt, ..core.status };
                let mut d = Desk::opened(core);
                let v = View::of(&Seen::Status(d.core.status), true);
                assert!(d.m.view() == Some(v.clone()) && d.m.summary() == v.summary && d.m.rows().len() == n);
                // An empty list says how to add a word with the settings of the moment.
                for (layout, user_word_marking, add) in [
                    (0, 1, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Enter 加入。"),
                    (1, 2, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；打開「圈選加詞」後，組字時也能圈選加入。"),
                    (2, 1, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案（雙拼與漢語拼音不能圈選加詞）。"),
                    (3, 2, "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案（雙拼與漢語拼音不能圈選加詞）。"),
                ] {
                    let want = v.empty.filter(|_| n == 0).map(|t| if t == "還沒有自訂詞。" { add } else { t });
                    assert_eq!(d.m.placeholder(&Settings { layout, user_word_marking, ..Settings::default() }), want);
                    ways += usize::from(want == Some(add));
                }
                assert!(d.m.rows().iter().all(|r| d.m.can_remove(r) == (state == 1)));
                let clears = state != 0 && reason != REASON_OWNER;
                assert_eq!((d.m.can_clear(), d.m.ask_clear().is_some()), (clears, clears));
                // Every button leads somewhere.
                for b in v.notices.iter().filter_map(|x| x.button) {
                    let q = d.press(b);
                    assert_eq!(q.is_some(), matches!(b, Button::DiscardLines | Button::DiscardCorrupt | Button::DiscardOlder));
                    assert_eq!(d.job.is_some(), q.is_none());
                    d.settle();
                }
                seen += 1;
            }
        }
    }
    assert_eq!((seen, ways), (1 + 5 + 6 * 5, 4));
}

#[test]
fn manual_add_preview_commit_cancel_and_dual_socket_holder_routing() {
    use shanjie_win_proto::user_words::{
        IMPORT_COLS_AUTO, IMPORT_COLS_READING_WORD, IMPORT_COLS_WORD_READING, IMPORT_FORMAT_AUTO, IMPORT_FORMAT_CSV, IMPORT_FORMAT_TSV,
        IMPORT_FULL, IMPORT_NOT_NOW, ROW_BAD_READING, ROW_BAD_WORD,
    };

    let rt = scratch("import-dual");

    // Two engines: ibus.sock has STATE_CLOSED (no engine.lock), engine.sock holds the file (STATE_READY).
    let core_holder = Arc::new(Mutex::new(Core::new(&["既有"])));
    let import_calls_ibus = Arc::new(Mutex::new(0usize));
    let import_calls_eng = Arc::new(Mutex::new(Vec::<(u8, u8, bool)>::new()));
    let next_import_reply: Arc<Mutex<VecDeque<Reply>>> = Arc::new(Mutex::new(VecDeque::new()));

    let ibus_calls_c = import_calls_ibus.clone();
    let _ibus = Fake::new(
        &rt,
        "ibus.sock",
        Greeting::Welcome,
        move |m| match m {
            ClientMsg::ListUserWords { .. } => Reply::Say(ServerMsg::UserWords(UserWords {
                status: Status { state: STATE_CLOSED, ..Status::default() },
                items: Vec::new(),
            })),
            ClientMsg::ImportUserWords { .. } => {
                *ibus_calls_c.lock().unwrap() += 1;
                Reply::Say(ServerMsg::ImportUserWordsResult(ImportUserWordsResult::failed(IMPORT_UNAVAILABLE)))
            }
            _ => Reply::Close,
        },
    );

    let holder_c = core_holder.clone();
    let eng_calls_c = import_calls_eng.clone();
    let next_c = next_import_reply.clone();
    let _eng = Fake::new(
        &rt,
        "engine.sock",
        Greeting::Welcome,
        move |m| match m {
            ClientMsg::ImportUserWords { format, col_order, dry_run, data } => {
                eng_calls_c.lock().unwrap().push((*format, *col_order, *dry_run));
                if let Some(r) = next_c.lock().unwrap().pop_front() {
                    return r;
                }
                let text = std::str::from_utf8(data).unwrap_or("");
                if !*dry_run && text == "ㄩㄝˋ ㄒㄧㄣ\t閱心" {
                    holder_c.lock().unwrap().add("閱心");
                    return Reply::Say(ServerMsg::ImportUserWordsResult(ImportUserWordsResult {
                        code: 0,
                        valid_new: 1,
                        duplicate: 0,
                        invalid: 0,
                        over_cap: 0,
                        applied: true,
                        errors: Vec::new(),
                    }));
                }
                Reply::Say(ServerMsg::ImportUserWordsResult(ImportUserWordsResult {
                    code: 0,
                    valid_new: 2,
                    duplicate: 1,
                    invalid: 1,
                    over_cap: 0,
                    applied: !*dry_run,
                    errors: vec![(3, ROW_BAD_READING)],
                }))
            }
            other => Reply::Say(holder_c.lock().unwrap().answer(other)),
        },
    );

    let env = Env { runtime_dir: Some(rt.as_os_str().to_owned()), data_home: None, home: None, uid: euid(), root: false, wait: WAIT };
    let mut m = Model::default();
    let job = m.open().unwrap();
    assert!(m.finished(job.run(&env)).is_none());
    assert!(m.can_add());

    // Manual single-word add: empty/blank rejected locally.
    assert!(m.add_one("  ", "ㄩㄝˋ ㄒㄧㄣ").is_none());
    assert_eq!(m.said(), Some(text::TYPE_BOTH));

    // Manual single-word add routes to First::Holder (engine.sock, NOT ibus.sock) as 1-row TSV.
    let job = m.add_one(" 閱心 ", " ㄩㄝˋ\tㄒㄧㄣ\n").unwrap();
    assert!(!m.can_change(), "mutating add serializes via busy()");
    assert!(m.finished(job.run(&env)).is_none());
    assert_eq!(*import_calls_ibus.lock().unwrap(), 0);
    assert!(m.take_added());
    assert!(!m.take_added());
    assert_eq!(m.said(), Some("已加入自訂詞。"));
    assert_eq!(m.rows().len(), 2);

    // Comment/header row (rc=0, valid_new=0, duplicate=0, invalid=0) -> invalid input message.
    next_import_reply.lock().unwrap().push_back(Reply::Say(ServerMsg::ImportUserWordsResult(ImportUserWordsResult::default())));
    let job = m.add_one("#comment", "讀音").unwrap();
    assert!(m.finished(job.run(&env)).is_none());
    assert_eq!(m.said(), Some("請輸入詞和它的注音。"));

    // Privacy gate (5), capacity full (6), and bad word row error (4).
    for (res, want) in [
        (ImportUserWordsResult::failed(IMPORT_NOT_NOW), "現在不能加入自訂詞。請先把正在打的字送出或清掉，再試一次。"),
        (ImportUserWordsResult::failed(IMPORT_FULL), "自訂詞已滿，請先移除幾個。"),
        (
            ImportUserWordsResult { code: 0, valid_new: 0, duplicate: 0, invalid: 1, over_cap: 0, applied: false, errors: vec![(1, ROW_BAD_WORD)] },
            "詞要是 2 到 8 個中文字。",
        ),
    ] {
        next_import_reply.lock().unwrap().push_back(Reply::Say(ServerMsg::ImportUserWordsResult(res)));
        let job = m.add_one("閱心", "ㄩㄝˋ ㄒㄧㄣ").unwrap();
        assert!(m.finished(job.run(&env)).is_none());
        assert_eq!(m.said(), Some(want));
    }

    // NoAnswer on dry_run=false still unconditionally re-fetches env.list()!
    core_holder.lock().unwrap().add("遠端新增");
    next_import_reply.lock().unwrap().push_back(Reply::Close);
    let job = m.add_one("閱心", "ㄩㄝˋ ㄒㄧㄣ").unwrap();
    assert!(m.finished(job.run(&env)).is_none());
    assert_eq!(m.said(), Some(text::ADD_UNSURE));
    assert_eq!(m.rows().len(), 3, "env.list() unconditionally recovered after NoAnswer");

    // CSV/TSV batch import: preview -> re-preview -> cancel (wipes buffer) -> preview -> over_cap disables confirm -> confirm commits and wipes buffer.
    let file_path = rt.join("batch.tsv");
    std::fs::write(&file_path, "ㄩㄝˋ ㄒㄧㄣ\t閱心\n").unwrap();
    let job = m.import_file(file_path.clone()).unwrap();
    assert!(m.import_state().open && m.import_state().looking && !m.import_state().can_confirm);
    assert!(m.finished(job.run(&env)).is_none());
    let st = m.import_state();
    assert!(st.open && !st.looking && st.has_file && st.can_confirm);
    assert_eq!(m.import_summary().as_deref(), Some("新增 2　重複 1　無效 1　超出上限 0"));
    assert_eq!(m.import_errors(), vec!["第 3 行：注音和詞對不起來"]);

    // Re-preview with CSV + WORD_READING.
    next_import_reply.lock().unwrap().push_back(Reply::Say(ServerMsg::ImportUserWordsResult(ImportUserWordsResult {
        code: 0,
        valid_new: 5,
        duplicate: 0,
        invalid: 0,
        over_cap: 2,
        applied: false,
        errors: Vec::new(),
    })));
    let job = m.import_how(IMPORT_FORMAT_CSV, IMPORT_COLS_WORD_READING).unwrap();
    assert!(m.finished(job.run(&env)).is_none());
    assert!(!m.import_state().can_confirm, "over_cap > 0 disables confirm");
    assert!(m.import_note().unwrap().contains("還差 2 個位置"));
    assert!(m.import_confirm().is_none());

    // Cancel wipes buffer.
    assert!(m.import_cancel().is_none());
    assert!(!m.import_state().open);

    // Re-open, preview, confirm -> commits and wipes buffer.
    let _w = Watch::new(&["機密自訂詞"]);
    let secret_file = rt.join("secret.tsv");
    std::fs::write(&secret_file, "ㄐㄧ ㄇㄧˋ\t機密自訂詞\n").unwrap();
    let job = m.import_file(secret_file).unwrap();
    assert!(m.finished(job.run(&env)).is_none());
    let job = m.import_confirm().unwrap();
    assert!(!m.import_state().open, "raw file dropped from Model on confirm");
    assert!(m.finished(job.run(&env)).is_none());
    assert_eq!(m.said(), Some("已加入 2 個詞。"));
    // Verify call formats recorded on engine.sock (holder).
    let calls = import_calls_eng.lock().unwrap().clone();
    assert!(calls.iter().any(|&(f, c, dry)| f == IMPORT_FORMAT_AUTO && c == IMPORT_COLS_AUTO && dry));
    assert!(calls.iter().any(|&(f, c, dry)| f == IMPORT_FORMAT_CSV && c == IMPORT_COLS_WORD_READING && dry));
    assert!(calls.iter().any(|&(f, c, dry)| f == IMPORT_FORMAT_TSV && c == IMPORT_COLS_READING_WORD && !dry));
    drop(_ibus);
    drop(_eng);
    drop(import_calls_eng);
    assert_eq!(freed::seen(), 0);
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn lost_jobs_for_add_import_and_preview_surface_errors_and_block_silent_leave() {
    use crate::inspect::{InspectReply, Inspector};
    use crate::reading_fill::{Fill, FillReply};

    // InspectReply::lost and FillReply::lost regression checks (matching Done::lost).
    let mut ins = Inspector::new();
    let j = ins.ask("閱心", "").unwrap();
    assert!(ins.take(InspectReply::lost(j.id())));
    assert_eq!(ins.message(), Some(crate::inspect::text::NO_ANSWER));

    let mut fill = Fill::new();
    fill.seen("閱心", "", false);
    let fj = fill.ask().unwrap();
    assert!(!fill.take(FillReply::lost(fj.id())));

    // Done::lost on LookInto (preview) clears `looking`, sets FILE_NO_ANSWER, and keeps the list page intact.
    let mut d = Desk::opened(Core::new(&["閱心"]));
    let look_job = d.m.import_file(PathBuf::from("/nonexistent/batch.tsv")).unwrap();
    assert!(d.m.import_state().open && d.m.import_state().looking);
    assert!(d.m.finished(Done::lost(look_job.id())).is_none());
    let st = d.m.import_state();
    assert!(st.open && !st.looking && !st.can_confirm);
    assert_eq!(d.m.import_summary().as_deref(), Some(text::FILE_NO_ANSWER));
    assert!(d.m.has_list(), "lost preview job must not clobber the underlying word list");
    assert!(d.m.import_cancel().is_none());

    // Done::lost on Add marks unread so pending leave(Exit::Back) does not silently close.
    let add_job = d.m.add_one("閱新", "ㄩㄝˋ ㄒㄧㄣ").unwrap();
    assert!(d.m.leave(Exit::Back).is_none());
    assert!(d.m.is_leaving());
    assert!(d.m.finished(Done::lost(add_job.id())).is_none());
    assert!(d.m.take_left().is_none(), "lost Add must keep page open so user sees failure/NoAnswer");
    assert!(!d.m.is_leaving());

    // Done::lost on Import also marks unread so pending leave(Exit::Close) does not silently close.
    let mut d2 = Desk::opened(Core::new(&["閱心"]));
    let rt = scratch("lost-import");
    let p = rt.join("one.tsv");
    std::fs::write(&p, "ㄩㄝˋ ㄒㄧㄣ\t閱新\n").unwrap();
    let preview_job = d2.m.import_file(p).unwrap();
    let fake_preview = Done {
        id: preview_job.id(),
        got: Got::Preview(LookResult {
            file: Some(Arc::new(Zeroed::new(b"a\tb\n".to_vec()))),
            found: Ok(ImportUserWordsResult {
                code: 0,
                valid_new: 1,
                duplicate: 0,
                invalid: 0,
                over_cap: 0,
                applied: false,
                errors: Vec::new(),
            }),
        }),
    };
    assert!(d2.m.finished(fake_preview).is_none());
    let imp_job = d2.m.import_confirm().unwrap();
    assert!(d2.m.leave(Exit::Close).is_none());
    assert!(d2.m.finished(Done::lost(imp_job.id())).is_none());
    assert!(d2.m.take_left().is_none(), "lost Import must not silently close window");
    std::fs::remove_dir_all(&rt).unwrap();
}

#[test]
fn said_is_error_distinguishes_errors_from_success_and_preserves_leave() {
    let mut d = Desk::opened(Core::new(&["甲甲"]));
    assert!(!d.m.said_is_error());

    // Local validation failure marks `said_is_error` without setting `unread` (leaving stays immediate).
    assert!(d.m.add_one("  ", "ㄐㄧㄚˇ").is_none());
    assert_eq!(d.m.said(), Some(text::TYPE_BOTH));
    assert!(d.m.said_is_error());
    assert!(!d.m.unread, "validation error must not set unread");

    assert!(d.m.add_one(&"a".repeat(TYPED_MAX_BYTES + 1), "ㄐㄧㄚˇ").is_none());
    assert_eq!(d.m.said(), Some(text::TYPED_TOO_LONG));
    assert!(d.m.said_is_error());
    assert!(!d.m.unread);

    // Operational failure (`fail`) sets both `said_is_error` and `unread`.
    d.core.codes.push_back(FAILED);
    d.remove("甲甲");
    d.settle();
    assert_eq!(d.m.said(), Some(text::REMOVE_FAILED));
    assert!(d.m.said_is_error());
    assert!(d.m.unread);

    // Success (`say`) clears `said_is_error`.
    let q = d.m.ask_clear().unwrap();
    d.accept(&q);
    d.settle();
    assert_eq!(d.m.said(), Some(text::CLEARED));
    assert!(!d.m.said_is_error());
    assert!(!d.m.unread);

    // `ReadFileAgain` returning `STILL_UNAVAILABLE` sets `said_is_error` without blocking an in-flight `leave`.
    let mut unavail = Core::new(&[]);
    unavail.status = Status { state: STATE_UNAVAILABLE, reason: REASON_IO, ..unavail.status };
    let mut d2 = Desk::opened(unavail.clone());
    assert!(d2.press(Button::ReadFileAgain).is_none());
    d2.core.codes.push_back(UNAVAILABLE);
    d2.settle();
    assert_eq!(d2.m.said(), Some(text::STILL_UNAVAILABLE));
    assert!(d2.m.said_is_error());
    assert!(!d2.m.unread, "STILL_UNAVAILABLE must not set unread");

    // In-flight `leave(Exit::Back)` before `ReadFileAgain` finishes still completes cleanly.
    let mut d3 = Desk::opened(unavail);
    assert!(d3.press(Button::ReadFileAgain).is_none());
    d3.leave(Exit::Back);
    assert!(d3.m.is_leaving());
    d3.core.codes.push_back(UNAVAILABLE);
    d3.settle();
    assert_eq!(d3.m.take_left(), Some(Exit::Back), "in-flight leave must not be blocked by STILL_UNAVAILABLE");
    assert!(!d3.m.said_is_error(), "leaving resets model state");
}
