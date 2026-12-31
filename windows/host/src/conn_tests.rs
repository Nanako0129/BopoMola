//! One connection of the host (`conn::run`), of every protocol version, with a client at the other end of a pair of channels instead of the pipe.
//! WIN-PROTO-COMPAT §5 (S1, S2, S4, S5, S6) and §6.1. Runs on every platform; the token of the client is what the test says it is.
use crate::conn::{self, Client, Door, Port, Who};
use crate::core_watch::{self, Call};
use crate::engine::{self, probe, Owner};
use crate::freed::{self, Watch};
use crate::frozen::{v12, v17, v18, v19, v20};
use crate::profile::AppIdentity;
use crate::startup::MEDIUM_RID;
use crate::testkit::{check, chr, fail, installed, kind, parse_keys, quiet, repo_root, restore_test_baseline, w, Need, DOWN, ENTER, ESC, ONE_AT_A_TIME};
use crate::{diag, startup};
use shanjie_win_proto::compat::{OldWire, WireVer, OLD_WIRES};
use shanjie_win_proto::settings::{self, Settings};
use shanjie_win_proto::inspect::InspectReadingResult;
use shanjie_win_proto::user_words::{ImportUserWordsResult, UserWords};
use shanjie_win_proto::wipe::Zeroed;
use shanjie_win_proto::{self as proto, ClientMsg, Key, MenuAction, PROTO};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const OLD: [WireVer; 5] = [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20];
pub const ALL: [WireVer; 6] = [WireVer::V12, WireVer::V17, WireVer::V18, WireVer::V19, WireVer::V20, WireVer::V21];

// ---- the world around a connection ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Token {
    pub app_container: bool,
    pub restricted: bool,
    pub elevated: bool,
    pub integrity: u32,
}

/// The token of an ordinary desktop app.
pub const DESKTOP: Token = Token { app_container: false, restricted: false, elevated: false, integrity: MEDIUM_RID };

/// What the test sets up around a connection.
#[derive(Clone)]
pub struct Plan {
    /// `None`: the token cannot be read, and the client is refused.
    pub token: Option<Token>,
    /// Counts against the limit of connections; every connection is a client of its own without it.
    pub pid: Option<u32>,
    pub settings_app: bool,
    /// The settings can be stored.
    pub stores: bool,
    pub old: &'static [OldWire],
    /// Texts whose traces in freed memory are counted while the connection runs.
    pub marks: &'static [&'static str],
    /// The n-th message to the client (from 0) meets a panic, or a client that is gone.
    pub panics_at: Option<usize>,
    pub gone_at: Option<usize>,
    /// A copy of every message to the client is thrown away as it is: the watch has to see it.
    pub leaks: bool,
}

impl Default for Plan {
    fn default() -> Plan {
        Plan { token: Some(DESKTOP), pid: None, settings_app: false, stores: true, old: &OLD_WIRES, marks: &[], panics_at: None, gone_at: None, leaks: false }
    }
}

/// What the connection did to the world outside the engine.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Did {
    pub stored: Vec<(String, u32)>,
    pub opened: Vec<Option<&'static str>>,
    pub profiles: u32,
}

/// The host's end of the channels.
struct Near {
    rx: Receiver<Vec<u8>>,
    tx: Sender<Vec<u8>>,
    /// What came in and is not read yet, from the second field on.
    left: (Zeroed<Vec<u8>>, usize),
    plan: Plan,
    written: usize,
    did: Arc<Mutex<Did>>,
}

impl Near {
    fn did(&self) -> MutexGuard<'_, Did> {
        self.did.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Port for Near {
    fn read_frame(&mut self, within: Option<Duration>, allow_import: bool) -> Option<Vec<u8>> {
        let (rx, (left, at)) = (&self.rx, &mut self.left);
        proto::read_frame_allowing_import(allow_import, 1, |b| {
            for i in 0..b.len() {
                while *at == left.len() {
                    // Bytes of a message come one chunk at a time, as the client wrote them.
                    *left = Zeroed::new(rx.recv_timeout(within.unwrap_or(Duration::from_secs(300))).map_err(|_| (2, i))?);
                    *at = 0;
                }
                b[i] = left[*at];
                *at += 1;
            }
            Ok(())
        })
        .ok()
    }

    fn write(&mut self, frame: &[u8]) -> bool {
        let n = self.written;
        self.written += 1;
        if self.plan.panics_at == Some(n) {
            // Without the panic hook, which would print.
            std::panic::resume_unwind(Box::new(()));
        }
        if self.plan.leaks {
            // Seen by `black_box`: a copy nobody looks at is not made at all in some builds.
            drop(std::hint::black_box(frame.to_vec()));
        }
        self.plan.gone_at != Some(n) && self.tx.send(frame.to_vec()).is_ok()
    }

    fn linger(&mut self) {}

    fn check_client(&mut self) -> Option<Client> {
        static NEXT: AtomicU64 = AtomicU64::new(1 << 20);
        let t = self.plan.token?;
        let pid = self.plan.pid.unwrap_or_else(|| NEXT.fetch_add(1, Ordering::SeqCst) as u32);
        let who = if t.app_container { Who::AppContainer(pid.to_le_bytes().to_vec()) } else { Who::Pid(pid) };
        let chat = startup::may_toggle_app_chat(t.app_container, t.restricted, t.elevated, t.integrity);
        let verified_app_chat = chat.then(|| AppIdentity::from_name("notepad.exe"));
        Some(Client { who, app_container: t.app_container, restricted: t.restricted, integrity: t.integrity, elevated: t.elevated, pid: Some(pid), verified_app_chat })
    }

    fn is_settings_app(&self, _: &Client) -> bool {
        self.plan.settings_app
    }

    fn process_name(&self, _: &Client) -> String {
        "notepad.exe".to_owned()
    }

    fn open_settings(&mut self, arg: Option<&'static str>) {
        self.did().opened.push(arg);
    }

    fn write_setting(&mut self, name: &str, value: u32) -> bool {
        self.did().stored.push((name.to_owned(), value));
        self.plan.stores
    }

    fn toggle_app_profile(&mut self, _: &Client) -> Option<BTreeMap<String, u8>> {
        self.did().profiles += 1;
        None
    }
}

/// What a client of any version reads in an answer.
#[derive(Clone, PartialEq, Default)]
pub struct Text {
    pub handled: bool,
    pub core_error: bool,
    pub took_over: bool,
    /// `None`: the version does not know it.
    pub full_width: Option<bool>,
    pub commit: Vec<u16>,
    pub preedit: Vec<u16>,
    pub selected: i32,
    pub candidates: Vec<Vec<u16>>,
}

#[derive(Clone, PartialEq)]
pub enum Got {
    /// The build hash of the host.
    Welcome(u64),
    Config { prediction: bool, english: bool, abbreviation: bool },
    Out(Text),
    Snapshot(u64, Text),
    Idle,
    Running,
    Busy,
    NotReady,
    Refuse(u32),
    Diag,
    Cleared(bool),
    UserWords(UserWords),
    UserWordsDone(u8),
    Import(ImportUserWordsResult),
    Inspect(InspectReadingResult),
}

macro_rules! reader {
    ($name:ident, $($v:ident)::+, |$o:ident| $fw:expr $(, $more:pat => $got:expr)*) => {
        fn $name(frame: &[u8]) -> Option<(u64, Got)> {
            use $($v)::+ as v;
            let text = |$o: v::Out| {
                check(v::out_ok(&$o), "an answer the DLL takes");
                Text {
                    handled: $o.handled,
                    core_error: $o.core_error,
                    took_over: $o.took_over,
                    full_width: $fw,
                    commit: $o.commit,
                    preedit: $o.preedit,
                    selected: $o.candidate_selected,
                    candidates: $o.candidates,
                }
            };
            let (seq, m) = v::decode_server(frame)?;
            let got = match m {
                v::ServerMsg::Welcome { build_hash, .. } => Got::Welcome(build_hash),
                v::ServerMsg::Refuse { reason } => Got::Refuse(reason),
                v::ServerMsg::NotReady => Got::NotReady,
                v::ServerMsg::Busy => Got::Busy,
                v::ServerMsg::Out(o) => Got::Out(text(o)),
                v::ServerMsg::Polled(p) => match p.what {
                    v::PollResult::Idle => Got::Idle,
                    v::PollResult::Running => Got::Running,
                    v::PollResult::Snapshot { snap, out } => Got::Snapshot(snap, text(out)),
                },
                v::ServerMsg::Config(c) => Got::Config { prediction: c.prediction, english: c.english, abbreviation: c.abbreviation },
                v::ServerMsg::Diag { .. } => Got::Diag,
                v::ServerMsg::Cleared { ok } => Got::Cleared(ok),
                $($more => $got,)*
            };
            Some((seq, got))
        }
    };
}

reader!(read_v12, v12, |_o| None);
reader!(read_v17, v17, |_o| None);
reader!(read_v18, v18, |o| Some(o.full_width));
reader!(read_v19, v19, |o| Some(o.full_width));
// The answers of 1.4.0 that only its settings app asks for: a DLL gets none.
reader!(read_v20, v20, |o| Some(o.full_width), v20::ServerMsg::UserWords(_) | v20::ServerMsg::UserWordsDone { .. } => return None);
reader!(
    read_v21,
    shanjie_win_proto,
    |o| Some(o.full_width),
    proto::ServerMsg::UserWords(u) => Got::UserWords(u),
    proto::ServerMsg::UserWordsDone { code } => Got::UserWordsDone(code),
    proto::ServerMsg::ImportUserWordsResult(r) => Got::Import(r),
    proto::ServerMsg::InspectReadingResult(r) => Got::Inspect(r)
);

pub fn proto_of(frame: &[u8]) -> u16 {
    proto::header(frame).need("a whole message").proto
}

/// The client's end: an app with a DLL of `ver`.
pub struct App {
    pub ver: WireVer,
    pub conn: u64,
    seq: u64,
    tx: Option<Sender<Vec<u8>>>,
    rx: Receiver<Vec<u8>>,
    host: Option<JoinHandle<usize>>,
    pub did: Arc<Mutex<Did>>,
    /// The largest block the host asked for, once the connection is over.
    pub largest: Arc<AtomicUsize>,
}

impl App {
    /// A connection that has said nothing yet.
    pub fn dial(ver: WireVer, plan: Plan) -> App {
        static NEXT: AtomicU64 = AtomicU64::new(1 << 42);
        let conn = NEXT.fetch_add(1, Ordering::SeqCst);
        let ((tx, near_rx), (near_tx, rx)) = (channel(), channel());
        let did = Arc::new(Mutex::new(Did::default()));
        let theirs = did.clone();
        let largest = Arc::new(AtomicUsize::new(0));
        let most = largest.clone();
        let host = std::thread::spawn(move || {
            let old = plan.old;
            let marks = plan.marks;
            let mut port = Near { rx: near_rx, tx: near_tx, left: (Zeroed::new(vec![]), 0), plan, written: 0, did: theirs };
            let _w = (!marks.is_empty()).then(|| Watch::new(marks));
            conn::run_accepting(&mut port, conn, old);
            let seen = if marks.is_empty() { 0 } else { freed::seen() };
            most.store(freed::largest(), Ordering::SeqCst);
            // The client is told of the end only now, with everything of the connection cleaned up.
            drop(port);
            seen
        });
        App { ver, conn, seq: 0, tx: Some(tx), rx, host: Some(host), did, largest }
    }

    /// A welcomed connection.
    pub fn open(ver: WireVer, plan: Plan) -> App {
        let mut a = App::dial(ver, plan);
        check(matches!(a.hello(), Some(Got::Welcome(h)) if h == proto::BUILD_HASH), "the host welcomes the client with its own build hash");
        a
    }

    pub fn new(ver: WireVer) -> App {
        App::open(ver, Plan::default())
    }

    pub fn me(&self) -> Owner {
        Owner { conn: self.conn, ctx: 1 }
    }

    /// `m` as this DLL writes it (the client messages have one layout in all versions).
    pub fn frame(&mut self, m: &ClientMsg) -> Vec<u8> {
        self.seq += 1;
        let mut f = proto::encode_client(self.seq, m).need("a message that can be sent");
        f[4..6].copy_from_slice(&self.ver.proto().to_le_bytes());
        f
    }

    pub fn raw(&mut self, bytes: Vec<u8>) {
        // A host that has closed does not read it.
        let _ = self.tx.as_ref().need("the client's end is open").send(bytes);
    }

    pub fn hello(&mut self) -> Option<Got> {
        self.hello_from("notepad.exe")
    }

    /// A released DLL is of another build; the one of this protocol is of the host's own.
    pub fn hello_from(&mut self, app: &str) -> Option<Got> {
        let build_hash = if self.ver.is_old() { 7 } else { proto::BUILD_HASH };
        self.call(&ClientMsg::Hello { build_hash, pid: 1, tid: 2, app_id: w(app) })
    }

    /// The next answer as it came; `None`: the host ended the connection.
    pub fn answer(&mut self) -> Option<Vec<u8>> {
        match self.rx.recv_timeout(Duration::from_secs(60)) {
            Ok(f) => Some(f),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => fail("the host answers or ends the connection"),
        }
    }

    pub fn read(&self, f: &[u8]) -> Got {
        check(proto_of(f) == self.ver.proto(), "every answer carries the protocol of the connection");
        let read = match self.ver {
            WireVer::V12 => read_v12,
            WireVer::V17 => read_v17,
            WireVer::V18 => read_v18,
            WireVer::V19 => read_v19,
            WireVer::V20 => read_v20,
            WireVer::V21 => read_v21,
        };
        let (seq, got) = read(f).need("an answer the DLL can read");
        check(seq == self.seq, "the answer carries the number of the question");
        got
    }

    pub fn call_frame(&mut self, m: &ClientMsg) -> Option<Vec<u8>> {
        let f = self.frame(m);
        self.raw(f);
        self.answer()
    }

    pub fn call(&mut self, m: &ClientMsg) -> Option<Got> {
        self.call_frame(m).map(|f| self.read(&f))
    }

    pub fn out(&mut self, m: &ClientMsg) -> Text {
        match self.call(m) {
            Some(Got::Out(t)) => t,
            _ => fail("the host answers with an Out"),
        }
    }

    pub fn press(&mut self, key: Key) -> Text {
        self.out(&ClientMsg::Key { ctx: 1, key, allow_learning: true, left_context: vec![] })
    }

    /// Types the keys; the last answer.
    pub fn keys(&mut self, keys: &str) -> Text {
        parse_keys(keys).into_iter().map(|k| self.press(k)).last().need("a key")
    }

    pub fn did(&self) -> Did {
        self.did.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Closes the client's end and waits for the host's: how many freed blocks held a mark.
    pub fn close(mut self) -> usize {
        self.tx = None;
        self.host.take().need("the connection").join().need("the connection ends")
    }

    /// Whether the host ended the connection, without an answer.
    pub fn is_over(&mut self) -> bool {
        self.answer().is_none()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(h) = self.host.take() {
            let _ = h.join();
        }
    }
}

// ---- one test at a time on the one engine ----

pub struct Session(#[allow(dead_code)] MutexGuard<'static, ()>);

pub fn session(s: &Settings) -> Session {
    let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    installed();
    quiet();
    settle();
    // Empty: the tests count lines in the export, and older ones drop out of a full log.
    diag::init(true);
    engine::apply_settings_in_place(s);
    core_watch::learning();
    Session(one)
}

impl Drop for Session {
    fn drop(&mut self) {
        probe::FAIL_OWNER_SETTINGS.store(false, Ordering::SeqCst);
        probe::SPOIL_ANSWER.store(false, Ordering::SeqCst);
        probe::set_ready(true);
        if let Some(o) = probe::owner() {
            engine::release(o);
        }
        restore_test_baseline();
    }
}

pub fn settle() {
    let until = Instant::now() + Duration::from_secs(60);
    while !probe::idle() || !probe::pred_idle() {
        check(Instant::now() < until, "the job threads come to rest");
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn plain() -> Settings {
    Settings { rerank: false, prediction: false, ..Settings::default() }
}

#[test]
fn the_door_counts_connections_before_they_say_anything() {
    let door = Door::new();
    let desktop = |pid: u32| door.enter(Some(pid), || false);
    let boxed = |pid: u32| door.enter(Some(pid), || true);

    // One process, whatever its connections do, and no other is affected.
    let mut one: Vec<_> = (0..8).map(|_| desktop(1).expect("below the limit of a process")).collect();
    assert!(desktop(1).is_none(), "the ninth connection of one process");
    let two = desktop(2).expect("another process");
    one.pop();
    one.push(desktop(1).expect("a closed connection gives its place back"));
    assert!(desktop(1).is_none());
    drop((one, two));

    // Many sandboxed processes together leave 16 of the 64 instances alone.
    let many: Vec<_> = (100..200).flat_map(|pid| (0..8).map_while(|_| boxed(pid)).collect::<Vec<_>>()).collect();
    assert_eq!(many.len(), 48);
    assert!(boxed(300).is_none());
    let apps: Vec<_> = (400..416).map(|pid| desktop(pid).expect("a desktop app gets in")).collect();
    drop(many);
    assert!(boxed(300).is_some(), "the places are given back");
    drop(apps);

    // Processes that could not be told apart count as one.
    let unknown: Vec<_> = (0..20).map_while(|_| door.enter(None, || true)).collect();
    assert_eq!(unknown.len(), 8);
    drop(unknown);

    // The system is not asked about a process that is over its limit anyway.
    let full: Vec<_> = (0..8).map(|_| desktop(1).unwrap()).collect();
    assert!(door.enter(Some(1), || panic!("asked")).is_none());
    drop(full);
    let again: Vec<_> = (100..200).filter_map(|pid| boxed(pid)).collect();
    assert_eq!(again.len(), 48, "nothing is left counted");
}

/// The rate limit of the menu's writes, over.
fn after_the_limit() {
    std::thread::sleep(Duration::from_millis(170));
}

const YOU_GOOD: &str = "s u 3 c l 3";

// ---- §4.1: every answer is in the protocol of the connection ----

/// `App::read` checks the number in the header and reads with the frozen decoder of that version.
#[test]
fn every_answer_carries_the_protocol_of_the_connection() {
    let _s = session(&Settings { prediction: true, ..plain() });
    for ver in ALL {
        let mut a = App::new(ver);
        check(matches!(a.call(&ClientMsg::GetConfig), Some(Got::Config { .. })), "Config");
        check(a.keys(YOU_GOOD).preedit == w("你好"), "Out");
        let until = Instant::now() + Duration::from_secs(30);
        let (snap, t) = loop {
            check(Instant::now() < until, "the prediction arrives");
            match a.call(&ClientMsg::Poll { ctx: 1, snap: 0 }) {
                Some(Got::Snapshot(id, t)) => break (id, t),
                Some(Got::Running | Got::Idle) => std::thread::sleep(Duration::from_millis(5)),
                _ => fail("the host answers the poll"),
            }
        };
        check(t.preedit == w("你好") && t.selected == -1 && !t.candidates.is_empty(), "Polled, with the prediction row");
        check(matches!(a.call(&ClientMsg::Poll { ctx: 1, snap }), Some(Got::Idle | Got::Running)), "Polled, once taken");
        {
            let _busy = probe::hold();
            check(a.call(&ClientMsg::Key { ctx: 1, key: chr('s'), allow_learning: false, left_context: vec![] }) == Some(Got::Busy), "Busy");
        }
        check(matches!(a.call(&ClientMsg::MenuAction { action: 0 }), Some(Got::Config { .. })), "Config, to the menu");
        after_the_limit();

        check(App::dial(ver, Plan { token: None, ..Plan::default() }).hello() == Some(Got::Refuse(proto::REFUSE_CLIENT)), "Refuse 3");
        let four = Plan { pid: Some(9), ..Plan::default() };
        let held: Vec<App> = (0..4).map(|_| App::open(ver, four.clone())).collect();
        check(App::dial(ver, four.clone()).hello() == Some(Got::Refuse(proto::REFUSE_LIMIT)), "Refuse 2");
        drop(held);
        check(matches!(App::dial(ver, four).hello(), Some(Got::Welcome(_))), "a place given back");
        probe::set_ready(false);
        check(App::dial(ver, Plan::default()).hello() == Some(Got::NotReady), "NotReady");
        probe::set_ready(true);
    }
}

/// `Refuse 1` is what it was: in this build's own protocol, whatever the client's.
#[test]
fn an_unknown_protocol_is_refused_as_before() {
    let _s = session(&plain());
    for p in (0u16..=30).chain([u16::MAX]).filter(|p| ![12, 17, 18, 19, 20, 21].contains(p)) {
        let mut a = App::dial(WireVer::V21, Plan::default());
        let mut f = a.frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("notepad.exe") });
        f[4..6].copy_from_slice(&p.to_le_bytes());
        a.raw(f);
        let f = a.answer().need("an answer");
        check(proto_of(&f) == PROTO && proto::decode_server(&f) == Some((1, proto::ServerMsg::Refuse { reason: proto::REFUSE_PROTO })), "Refuse 1");
        check(a.is_over(), "and the end");
    }
    // Without the list this is every old version.
    for ver in OLD {
        let mut a = App::dial(ver, Plan { old: &[], ..Plan::default() });
        let f = a.call_frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: vec![] }).need("an answer");
        check(proto::decode_server(&f) == Some((1, proto::ServerMsg::Refuse { reason: proto::REFUSE_PROTO })), "Refuse 1 without the list");
    }
}

// ---- S2 ----

#[test]
fn a_connection_that_changes_its_protocol_is_ended() {
    let _s = session(&plain());
    for ver in ALL {
        for other in (0u16..=22).filter(|p| *p != ver.proto()) {
            let mut a = App::new(ver);
            check(a.keys("s u 3").preedit == w("你"), "a composition");
            core_watch::learning();
            let mut f = a.frame(&ClientMsg::Key { ctx: 1, key: kind(ENTER), allow_learning: true, left_context: vec![] });
            f[4..6].copy_from_slice(&other.to_le_bytes());
            a.raw(f);
            check(a.is_over(), "another protocol number ends the connection");
            let calls = core_watch::learning();
            check(calls.iter().all(|c| c.what != "key" && !c.write), &format!("the key is not typed: {calls:?}"));
            check(probe::owner().is_none(), "and the composition is gone");
        }
        for again in ALL {
            let mut a = App::new(ver);
            let mut f = a.frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: vec![] });
            f[4..6].copy_from_slice(&again.proto().to_le_bytes());
            a.raw(f);
            check(a.is_over(), "a second Hello ends the connection");
        }
    }
}

// ---- S1 ----

const TOKENS: [Token; 8] = [
    DESKTOP,
    Token { elevated: true, ..DESKTOP },
    Token { elevated: true, integrity: 0x3000, ..DESKTOP },
    Token { integrity: 0x3000, ..DESKTOP },
    Token { integrity: 0x1000, ..DESKTOP },
    Token { app_container: true, integrity: 0x1000, ..DESKTOP },
    Token { restricted: true, ..DESKTOP },
    Token { app_container: true, restricted: true, ..DESKTOP },
];

/// What a client with a token gets, right by right.
#[derive(PartialEq, Debug)]
struct Rights {
    /// Learning (write, read) of Key, Pick, Page and SetAscii, with the client's own consent and without.
    consenting: Vec<Call>,
    refusing: Vec<Call>,
    left_context: bool,
    /// The menu is served, and what it stored.
    menu: Option<Vec<(String, u32)>>,
    app_profile: bool,
    connections: u32,
    /// Only the current version may ask.
    diag: bool,
    clear: bool,
    /// Which of the messages about the words the user added, and how words are ranked, are answered (`of_the_settings_app`).
    words: Vec<bool>,
}

/// One of each message about the words the user added; none of them does anything without a list.
pub const ABOUT_WORDS: [ClientMsg; 4] = [
    ClientMsg::ListUserWords { offset: 0, limit: 256 },
    ClientMsg::RemoveUserWord { version: 0, index: 0 },
    ClientMsg::DiscardUnreadable { version: 0, what: 1 },
    ClientMsg::ClearUserWords,
];

/// `ABOUT_WORDS`, a look at a file and a question about a reading: what the settings app alone may send. None of them does anything without a list.
pub fn of_the_settings_app() -> Vec<ClientMsg> {
    let mut all = Vec::from(ABOUT_WORDS);
    all.push(ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run: true, data: "ㄧˋ ㄧˋ\t意義\n".as_bytes().to_vec().into() });
    all.push(ClientMsg::InspectReading { query: "ㄧˋ".as_bytes().to_vec(), left_ctx: vec![] });
    all
}

fn learning_calls(a: &mut App, allow_learning: bool, left_context: &str) -> Vec<Call> {
    core_watch::learning();
    let key = |key: Key, text: &str| ClientMsg::Key { ctx: 1, key, allow_learning, left_context: w(text) };
    for k in parse_keys("esc esc esc") {
        a.out(&key(k, ""));
    }
    a.out(&key(chr('u'), left_context));
    a.out(&key(chr('4'), ""));
    check(a.out(&key(kind(DOWN), "")).selected == 0, "the window opens");
    core_watch::learning();
    a.out(&key(kind(DOWN), ""));
    a.out(&ClientMsg::Page { ctx: 1, delta: 1 });
    a.out(&ClientMsg::Pick { ctx: 1, index: 1, allow_learning });
    a.out(&ClientMsg::SetAscii { ctx: 1, on: true, allow_learning });
    let calls = core_watch::learning();
    a.out(&ClientMsg::SetAscii { ctx: 1, on: false, allow_learning });
    calls
}

fn rights(ver: WireVer, token: Token) -> Rights {
    let plan = Plan { token: Some(token), settings_app: true, ..Plan::default() };
    let mut a = App::open(ver, plan.clone());
    let consenting = learning_calls(&mut a, true, "前文");
    let left_context = probe::LAST_LEFT_CTX_LEN.load(Ordering::SeqCst) == "前文".len();
    let refusing = learning_calls(&mut a, false, "");
    after_the_limit();
    // SetLayoutStandard: always stored, and it changes nothing here.
    let menu = a.call(&ClientMsg::MenuAction { action: 0 }).map(|_| a.did().stored);
    let mut a = App::open(ver, plan.clone());
    after_the_limit();
    a.call(&ClientMsg::MenuAction { action: MenuAction::ToggleThisAppChat as u8 });
    let app_profile = a.did().profiles == 1;
    let diag = App::open(ver, plan.clone()).call(&ClientMsg::GetDiag) == Some(Got::Diag);
    let clear = matches!(App::open(ver, plan.clone()).call(&ClientMsg::ClearLearning), Some(Got::Cleared(_)));
    let words = of_the_settings_app().iter().map(|m| App::open(ver, plan.clone()).call(m).is_some()).collect();
    let one = Plan { pid: Some(77), ..plan };
    let mut held = Vec::new();
    loop {
        let mut b = App::dial(ver, one.clone());
        match b.hello() {
            Some(Got::Welcome(_)) => held.push(b),
            Some(Got::Refuse(proto::REFUSE_LIMIT)) => break,
            _ => fail("welcomed or over the limit"),
        }
    }
    Rights { consenting, refusing, left_context, menu, app_profile, connections: held.len() as u32, diag, clear, words }
}

/// Choosing an old protocol gives a client nothing its token does not: cell by cell what a current connection gets, less what an old DLL never asks for.
#[test]
fn an_old_protocol_gives_no_right_the_current_one_does_not() {
    let _s = session(&plain());
    for token in TOKENS {
        let current = rights(WireVer::V21, token);
        let calls = |write, read| ["key", "page", "pick", "ascii"].map(|what| Call { what, write, read }).to_vec();
        let (app_container, restricted, elevated, integrity) = (token.app_container, token.restricted, token.elevated, token.integrity);
        let write = startup::may_learn_write(app_container, restricted, elevated, integrity);
        let read = startup::may_learn_read(app_container, restricted, integrity);
        check(current.consenting == calls(write, read), &format!("{token:?}: learning as the token allows: {:?}", current.consenting));
        check(current.refusing == calls(false, read), &format!("{token:?}: learning as the client allows: {:?}", current.refusing));
        check(current.left_context == (token == DESKTOP), &format!("{token:?}: the left context"));
        check(current.menu.is_some() == startup::may_menu_action(app_container, restricted, integrity), &format!("{token:?}: the menu"));
        check(current.app_profile == startup::may_toggle_app_chat(app_container, restricted, elevated, integrity), &format!("{token:?}: the app's profile"));
        check(current.diag == (token == DESKTOP) && current.clear == startup::may_clear_learning(app_container, restricted, integrity), &format!("{token:?}: diag, clear"));
        check(current.words == [token == DESKTOP; 6], &format!("{token:?}: the words the user added: {:?}", current.words));
        check(current.connections == 4, &format!("{token:?}: the limit"));
        for ver in OLD {
            let old = rights(ver, token);
            check(!old.diag && !old.clear && old.words == [false; 6], &format!("{ver:?} {token:?}: never the diagnostics, the clearing nor the words"));
            let same = Rights { diag: current.diag, clear: current.clear, words: current.words.clone(), ..old };
            check(same == current, &format!("{ver:?} {token:?}: {same:?}, now {current:?}"));
        }
    }
}

// ---- S4 ----

/// What a message could have changed.
fn traces(a: &App) -> (Vec<Call>, Did, Vec<u8>, u64) {
    (core_watch::learning(), a.did(), format!("{:?}", probe::owner().map(|o| (o.conn, o.ctx))).into_bytes(), engine::config_gen())
}

fn message(ver: WireVer, ty: u16, body: &[u8]) -> Vec<u8> {
    let mut f = ((16 + body.len()) as u32).to_le_bytes().to_vec();
    f.extend_from_slice(&ver.proto().to_le_bytes());
    f.extend_from_slice(&ty.to_le_bytes());
    f.extend_from_slice(&77u64.to_le_bytes());
    f.extend_from_slice(body);
    f
}

/// Every type and value an old version does not take ends the connection, answers nothing and does nothing; the client has every right a client can have.
#[test]
fn what_an_old_version_does_not_take_ends_the_connection_and_does_nothing() {
    let _s = session(&plain());
    let mut new = App::new(WireVer::V21);
    check(new.keys("s u 3").preedit == w("你"), "somebody else's composition");
    core_watch::learning();
    let ctx = 1u64.to_le_bytes();
    for ver in OLD {
        let takes: &[u16] = match ver {
            WireVer::V19 | WireVer::V20 => &[2, 3, 4, 5, 6, 7, 8, 11, 12, 14, 15],
            WireVer::V18 => &[2, 3, 4, 5, 6, 7, 8, 11, 12, 14],
            _ => &[2, 3, 4, 5, 6, 7, 8, 11, 12],
        };
        let mut refused: Vec<(String, Vec<u8>)> = Vec::new();
        let real = [
            ClientMsg::GetDiag,
            ClientMsg::ClearLearning,
            ClientMsg::SetApp { ctx: 1, app_id: w("notepad.exe") },
            ClientMsg::SetFullWidth { ctx: 1, on: true },
            ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("，"), allow_learning: true },
        ];
        for m in real.iter().chain(&of_the_settings_app()) {
            let mut f = proto::encode_client(77, m).need("a message");
            f[4..6].copy_from_slice(&ver.proto().to_le_bytes());
            let ty = u16::from_le_bytes([f[6], f[7]]);
            if !takes.contains(&ty) {
                refused.push((format!("type {ty}"), f));
            }
        }
        for ty in (0u16..=0x90).chain([0x100, 0x7FFF, 0xFFFF]).filter(|t| !takes.contains(t)) {
            for body in [&[][..], &ctx[..], &[&ctx[..], &[1]].concat()[..], &[&ctx[..], &[1, 0, 0, 0, 0]].concat()[..]] {
                refused.push((format!("type {ty}, {} bytes", body.len()), message(ver, ty, body)));
            }
        }
        // The values out of range of the types it takes.
        let last_action = if ver == WireVer::V12 { 12 } else { 13 };
        for action in last_action + 1..=u8::MAX {
            refused.push((format!("menu action {action}"), message(ver, 12, &[action])));
        }
        for delta in (0..=u8::MAX).filter(|d| ![1, 0xFF].contains(d)) {
            refused.push((format!("page {delta}"), message(ver, 11, &[&ctx[..], &[delta]].concat())));
        }
        for flag in 2..=u8::MAX {
            refused.push((format!("ascii {flag}"), message(ver, 8, &[&ctx[..], &[flag, 1]].concat())));
            refused.push((format!("ascii learning {flag}"), message(ver, 8, &[&ctx[..], &[1, flag]].concat())));
            if takes.contains(&14) {
                refused.push((format!("full width {flag}"), message(ver, 14, &[&ctx[..], &[flag]].concat())));
            }
            if takes.contains(&15) {
                refused.push((format!("symbol learning {flag}"), message(ver, 15, &[&ctx[..], &[1, 0, 0, 0, 0x0C, 0xFF, flag]].concat())));
            }
        }
        if takes.contains(&15) {
            for (what, symbol) in [("no symbol", vec![]), ("9 characters", w("123456789")), ("a line break", w("a\nb")), ("a direction override", vec![0x202E])] {
                let units: Vec<u8> = symbol.iter().flat_map(|u| u.to_le_bytes()).collect();
                refused.push((what.to_owned(), message(ver, 15, &[&ctx[..], &(symbol.len() as u32).to_le_bytes(), &units, &[1]].concat())));
            }
        }
        for (what, f) in refused {
            let mut a = App::open(ver, Plan { settings_app: true, ..Plan::default() });
            let before = traces(&a);
            a.raw(f);
            check(a.is_over(), &format!("{ver:?}: {what} ends the connection"));
            check(traces(&a) == before, &format!("{ver:?}: {what} does nothing"));
        }
    }
    check(new.keys("c l 3").preedit == w("你好"), "the other composition goes on");
}

// ---- S5 ----

static NO_WRITE: [OldWire; 5] = [
    OldWire { learn_write: false, ..OLD_WIRES[0] },
    OldWire { learn_write: false, ..OLD_WIRES[1] },
    OldWire { learn_write: false, ..OLD_WIRES[2] },
    OldWire { learn_write: false, ..OLD_WIRES[3] },
    OldWire { learn_write: false, ..OLD_WIRES[4] },
];

/// With its switch off, no message of an old connection writes a learned choice; reading, and the current version, are as before.
#[test]
fn the_learning_switch_of_a_version_stops_every_message_that_writes() {
    let _s = session(&plain());
    for ver in ALL {
        for (old, write) in [(&OLD_WIRES, true), (&NO_WRITE, !ver.is_old())] {
            let mut a = App::open(ver, Plan { old, ..Plan::default() });
            let want = ["key", "page", "pick", "ascii"].map(|what| Call { what, write, read: true });
            check(learning_calls(&mut a, true, "") == want, &format!("{ver:?}, learning {write}"));
            let mut doors = vec!["key", "page", "pick", "set_ascii"];
            if matches!(ver, WireVer::V19 | WireVer::V20 | WireVer::V21) {
                a.keys("esc esc esc s u 3");
                check(a.out(&ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("，"), allow_learning: true }).preedit == w("你，"), "a symbol of the keypad");
                doors.push("insert_symbol");
            }
            // Each message by itself, whatever the key that began the composition was allowed.
            let asked = probe::asked_by(a.conn);
            for what in doors {
                check(asked.iter().any(|a| a.0 == what), what);
            }
            check(asked.iter().all(|a| a.1 == write), &format!("{ver:?}, learning {write}: {asked:?}"));
        }
    }
}

/// The same down to the file: the words of `mouse_pick_private_only_never_learns_while_authorized_pick_does`, over a connection.
#[test]
fn the_learning_switch_keeps_the_file_as_it_was() {
    let _s = session(&plain());
    let dir = std::env::temp_dir().join(format!("shanjie-compat-learning-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).need("a folder of its own");
    let e = engine::load_with_settings(repo_root(), &plain()).need("an engine");
    // SAFETY: nobody else has `e` yet.
    let user_dir = unsafe { engine::open_user_files_raw(e, &dir) }.need("a learning store");
    engine::install_with_learning(e, &plain(), Some(user_dir));
    let learned = || std::fs::read_to_string(dir.join("learning.tsv")).unwrap_or_default().lines().filter(|l| l.starts_with("#\t")).count();
    let teach = |a: &mut App| {
        a.keys("q / 6 c j i 3 u 4 down");
        a.out(&ClientMsg::Page { ctx: 1, delta: 1 });
        a.out(&ClientMsg::Page { ctx: 1, delta: -1 });
        a.out(&ClientMsg::Pick { ctx: 1, index: 1, allow_learning: true });
        check(!a.press(kind(ENTER)).commit.is_empty(), "the text is sent");
    };
    for ver in OLD {
        teach(&mut App::open(ver, Plan { old: &NO_WRITE, ..Plan::default() }));
        check(learned() == 0, &format!("{ver:?}: nothing is written with the switch off"));
    }
    teach(&mut App::new(WireVer::V12));
    let written = learned();
    // The engine, and with it the file, goes before the folder.
    engine::install(engine::load(repo_root(), 0, true).need("an engine"), 0, true);
    let _ = std::fs::remove_dir_all(&dir);
    check(written > 0, "and with it on the same keys are learned");
}

// ---- S6 ----

const SECRET: &[&str] = &["測試", "测试", "前文甲乙", "——", "HiddenApp7", "hiddenapp7"];

fn watched() -> Plan {
    Plan { marks: SECRET, ..Plan::default() }
}

/// Everything a connection can carry that holds text, up to an open composition. The old versions skip what they cannot send.
fn say_everything(a: &mut App) {
    check(a.hello_from("HiddenApp7.exe").is_some(), "welcomed");
    let left = |s: &str, key: Key| ClientMsg::Key { ctx: 1, key, allow_learning: false, left_context: w(s) };
    a.out(&left("前文甲乙  ", chr('h')));
    check(a.keys("k 4 g 4").preedit == w("測試"), "a composition");
    let until = Instant::now() + Duration::from_secs(30);
    let mut snaps = 0;
    while snaps < 2 {
        check(Instant::now() < until, "a snapshot");
        // The same number twice: the host hands out its kept copy the second time.
        match a.call(&ClientMsg::Poll { ctx: 1, snap: 0 }) {
            Some(Got::Snapshot(_, t)) => {
                check(t.preedit == w("測試"), "of the composition");
                snaps += 1;
            }
            Some(_) => std::thread::sleep(Duration::from_millis(5)),
            None => fail("the poll is answered"),
        }
    }
    let shown = a.keys("home down");
    check(shown.candidates.iter().any(|c| *c == w("測試")), "a candidate that is the whole word");
    a.out(&ClientMsg::Page { ctx: 1, delta: 1 });
    a.out(&ClientMsg::Page { ctx: 1, delta: -1 });
    a.out(&ClientMsg::Pick { ctx: 1, index: 0, allow_learning: false });
    if matches!(a.ver, WireVer::V19 | WireVer::V20 | WireVer::V21) {
        a.out(&ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("——"), allow_learning: false });
        // Letters take fewer bytes than an estimate of the length from UTF-8 allows for: a buffer that is not sized first grows with the text in it.
        let m = ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("abcdefgh"), allow_learning: false };
        check(a.out(&m).preedit == w("測試——abcdefgh"), "a composition with letters");
        a.keys("bksp bksp");
    }
    if matches!(a.ver, WireVer::V18 | WireVer::V19 | WireVer::V20 | WireVer::V21) {
        a.out(&ClientMsg::SetFullWidth { ctx: 1, on: true });
        a.out(&ClientMsg::SetFullWidth { ctx: 1, on: false });
    }
    a.out(&ClientMsg::SetAscii { ctx: 1, on: true, allow_learning: false });
    a.out(&ClientMsg::SetAscii { ctx: 1, on: false, allow_learning: false });
    a.keys("esc esc esc h k 4 g 4");
}

/// With the prediction row and the simplified output on.
fn texts_session() -> (Session, Option<engine::SimplifiedPin>) {
    engine::init_data_dir(repo_root());
    (session(&Settings { prediction: true, simplified_output: true, ..plain() }), engine::preload_simplified(true))
}

/// Way out 1: everything succeeds, to the end of the connection.
#[test]
fn a_connection_that_succeeds_leaves_no_text_behind() {
    let _s = texts_session();
    for ver in ALL {
        let mut a = App::dial(ver, watched());
        say_everything(&mut a);
        check(a.press(kind(ENTER)).commit == w("测试"), "sent, simplified");
        a.keys("h k 4 g 4");
        // Closed with a composition open.
        let seen = a.close();
        check(seen == 0, &format!("{ver:?}: {seen} freed blocks with text"));
    }
    // The watch does see what is thrown away as it is.
    let mut a = App::dial(WireVer::V21, Plan { leaks: true, ..watched() });
    say_everything(&mut a);
    check(a.close() > 0, "the watch works");
}

/// The same for the snapshot of a rerank (those of `say_everything` are the prediction row's).
#[test]
fn a_reranked_composition_leaves_no_text_behind() {
    let _s = session(&Settings { rerank: true, ..plain() });
    for ver in ALL {
        let mut a = App::dial(ver, Plan { marks: &["這個程"], ..Plan::default() });
        check(a.hello().is_some(), "welcomed");
        // The sentence of `rerank_tests`.
        check(a.keys("5 6 v u / 6 5 k 4 e k 7 t / 6 g 4").preedit == w("執行這個城市"), "the text before the rerank");
        let until = Instant::now() + Duration::from_secs(60);
        let mut snaps = 0;
        while snaps < 2 {
            check(Instant::now() < until, "a snapshot");
            match a.call(&ClientMsg::Poll { ctx: 1, snap: 0 }) {
                Some(Got::Snapshot(_, t)) => {
                    check(t.preedit == w("執行這個程式"), "of the rerank");
                    snaps += 1;
                }
                Some(_) => std::thread::sleep(Duration::from_millis(5)),
                None => fail("the poll is answered"),
            }
        }
        check(a.close() == 0, &format!("{ver:?}: no freed block with text"));
    }
}

/// Way out 2: a message that does not decode, at each of its texts.
#[test]
fn a_message_that_does_not_decode_leaves_no_text_behind() {
    let _s = texts_session();
    for ver in ALL {
        let mut cases = vec![ClientMsg::Key { ctx: 1, key: chr('h'), allow_learning: false, left_context: w("前文甲乙") }];
        if matches!(ver, WireVer::V19 | WireVer::V20 | WireVer::V21) {
            cases.push(ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: w("——"), allow_learning: false });
        }
        for m in cases {
            let mut a = App::dial(ver, watched());
            say_everything(&mut a);
            let mut f = a.frame(&m);
            // One byte more than the message has.
            f.push(1);
            let n = f.len() as u32;
            f[..4].copy_from_slice(&n.to_le_bytes());
            a.raw(f);
            check(a.is_over(), "the connection ends");
            check(a.close() == 0, &format!("{ver:?}: no freed block with text"));
        }
        let mut a = App::dial(ver, watched());
        let mut f = a.frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("HiddenApp7.exe") });
        f.push(1);
        let n = f.len() as u32;
        f[..4].copy_from_slice(&n.to_le_bytes());
        a.raw(f);
        check(a.is_over() && a.close() == 0, &format!("{ver:?}: a Hello that does not decode"));
    }
}

/// Way out 3: refused, before the welcome and after it.
#[test]
fn a_refused_client_leaves_no_text_behind() {
    let _s = texts_session();
    for ver in ALL {
        let refused = |plan: Plan, want: Got| {
            let mut a = App::dial(ver, plan);
            check(a.hello_from("HiddenApp7.exe") == Some(want), "refused");
            check(a.close() == 0, &format!("{ver:?}: no freed block with text"));
        };
        refused(Plan { token: None, ..watched() }, Got::Refuse(proto::REFUSE_CLIENT));
        probe::set_ready(false);
        refused(watched(), Got::NotReady);
        probe::set_ready(true);
        // An unknown protocol, and an old one that is not on the list.
        for (old, p) in [(&OLD_WIRES[..], 16), (&OLD_WIRES[..], 99), (&[], ver.proto())] {
            if p == PROTO {
                continue;
            }
            let mut a = App::dial(ver, Plan { old, ..watched() });
            let mut f = a.frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("HiddenApp7.exe") });
            f[4..6].copy_from_slice(&p.to_le_bytes());
            a.raw(f);
            check(a.answer().is_some() && a.close() == 0, &format!("{ver:?}: refused for its protocol"));
        }
        // Messages with text it may not send, or not in this protocol.
        let last = [
            ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("HiddenApp7.exe") },
            ClientMsg::SetApp { ctx: 1, app_id: w("HiddenApp7.exe") },
            ClientMsg::Key { ctx: 1, key: chr('h'), allow_learning: false, left_context: w("前文甲乙") },
        ];
        for (i, m) in last.iter().enumerate() {
            let mut a = App::dial(ver, watched());
            say_everything(&mut a);
            let mut f = a.frame(m);
            if i == 2 {
                f[4..6].copy_from_slice(&16u16.to_le_bytes());
            }
            a.raw(f);
            check(a.is_over() && a.close() == 0, &format!("{ver:?}: refused message {i}"));
        }
    }
}

/// Way out 4: the client goes away: with a message half sent, and before it read the answer.
#[test]
fn a_broken_connection_leaves_no_text_behind() {
    let _s = texts_session();
    for ver in ALL {
        let whole = App::dial(ver, Plan::default()).frame(&ClientMsg::Key { ctx: 1, key: chr('h'), allow_learning: false, left_context: w("前文甲乙前文甲乙") });
        for cut in [1, 4, 20, whole.len() - 1] {
            let mut a = App::dial(ver, watched());
            say_everything(&mut a);
            // In two pieces, and then nothing.
            a.raw(whole[..cut / 2].to_vec());
            a.raw(whole[cut / 2..cut].to_vec());
            check(a.close() == 0, &format!("{ver:?}: cut after {cut} bytes"));
        }
        for n in 0..8 {
            let mut a = App::dial(ver, Plan { gone_at: Some(n), ..watched() });
            // Hello, then the keys of the composition; the n-th answer finds nobody.
            a.hello_from("HiddenApp7.exe");
            for (i, k) in parse_keys("h k 4 g 4 down enter").into_iter().enumerate() {
                let left_context = if i == 0 { w("前文甲乙") } else { vec![] };
                a.call(&ClientMsg::Key { ctx: 1, key: k, allow_learning: false, left_context });
            }
            check(a.close() == 0, &format!("{ver:?}: gone at answer {n}"));
        }
    }
}

/// Way out 5: a panic in the middle of an answer. The host goes on, and keeps nothing of the connection.
#[test]
fn a_panic_leaves_no_text_behind() {
    let _s = texts_session();
    for ver in ALL {
        for n in 0..8 {
            let mut a = App::dial(ver, Plan { panics_at: Some(n), ..watched() });
            a.hello_from("HiddenApp7.exe");
            for (i, k) in parse_keys("h k 4 g 4 down enter").into_iter().enumerate() {
                let left_context = if i == 0 { w("前文甲乙") } else { vec![] };
                a.call(&ClientMsg::Key { ctx: 1, key: k, allow_learning: false, left_context });
            }
            check(a.is_over(), "the connection ends");
            check(probe::owner().is_none(), "and the engine is free");
            check(crate::bell::target_of(a.me().conn).is_none(), "and nothing is rung for it");
            check(a.close() == 0, &format!("{ver:?}: panic at answer {n}"));
        }
        check(App::new(ver).keys("s u 3").preedit == w("你"), "the host still answers");
    }
}

/// The process is the system's answer about the pipe, not the `pid` of the `Hello` (1 here); only the thread is the client's word.
#[test]
fn a_connection_can_be_rung_from_its_hello_to_its_end() {
    let _s = session(&plain());
    for ver in ALL {
        let mut a = App::open(ver, Plan { pid: Some(4_321), ..Plan::default() });
        a.keys("s");
        let conn = a.me().conn;
        check(crate::bell::target_of(conn) == Some(crate::bell::Target { pid: 4_321, tid: 2 }), "the thread that said Hello");
        a.close();
        check(crate::bell::target_of(conn).is_none(), "forgotten with the connection");
    }
    let mut refused = App::dial(WireVer::V20, Plan { token: None, ..Plan::default() });
    refused.hello();
    check(crate::bell::target_of(refused.me().conn).is_none(), "a refused client is not noted");
}

// ---- §4.3a: the menu of an old DLL ----

fn on_off() -> [bool; 3] {
    let c = engine::client_config();
    [c.prediction, c.english, c.abbreviation]
}

#[test]
fn a_toggle_from_an_old_dll_means_on() {
    let _s = session(&plain());
    let toggles = [
        (MenuAction::TogglePrediction, settings::VAL_PREDICTION),
        (MenuAction::ToggleEnglish, settings::VAL_ENGLISH),
        (MenuAction::ToggleAbbreviation, settings::VAL_ABBREVIATION),
    ];
    for ver in ALL {
        for (i, (action, name)) in toggles.into_iter().enumerate() {
            for on in [false, true] {
                let mut s = plain();
                // The abbreviation needs the prediction (`menu_action_precondition_ok`).
                s.prediction = i == 2 || on;
                s.english = on;
                s.abbreviation = on;
                engine::apply_settings_in_place(&s);
                let before = on_off();
                check(before[i] == on, "the setting as it was");
                let mut a = App::new(ver);
                after_the_limit();
                let Some(Got::Config { prediction, english, abbreviation }) = a.call(&ClientMsg::MenuAction { action: action as u8 }) else { fail("a Config") };
                let want = ver.is_old() || !on;
                let mut after = before;
                after[i] = want;
                check(on_off() == after, &format!("{ver:?} {name}: {on} becomes {want}, and nothing else changes"));
                check([prediction, english, abbreviation] == after, "the answer says so");
                let stored = if want == on { vec![] } else { vec![(name.to_owned(), u32::from(want))] };
                check(a.did().stored == stored, "what is on already is not written again");
            }
        }
    }
}

/// The conditions, the limit and the token are those of the current version.
#[test]
fn a_toggle_from_an_old_dll_passes_the_same_checks() {
    let _s = session(&plain());
    for ver in OLD {
        let off = Settings { prediction: false, english: false, abbreviation: false, ..plain() };
        engine::apply_settings_in_place(&off);
        let mut a = App::new(ver);
        after_the_limit();
        a.call(&ClientMsg::MenuAction { action: MenuAction::ToggleAbbreviation as u8 });
        check(on_off() == [false; 3] && a.did() == Did::default(), "no abbreviation without the prediction");

        a.call(&ClientMsg::MenuAction { action: MenuAction::ToggleEnglish as u8 });
        a.call(&ClientMsg::MenuAction { action: MenuAction::TogglePrediction as u8 });
        check(on_off() == [false, true, false], "the second within 150 ms does nothing");

        after_the_limit();
        let mut a = App::open(ver, Plan { stores: false, ..Plan::default() });
        a.call(&ClientMsg::MenuAction { action: MenuAction::TogglePrediction as u8 });
        check(on_off() == [false, true, false], "what cannot be stored does not change");

        for token in TOKENS.into_iter().filter(|t| !startup::may_menu_action(t.app_container, t.restricted, t.integrity)) {
            after_the_limit();
            let mut a = App::open(ver, Plan { token: Some(token), ..Plan::default() });
            check(a.call(&ClientMsg::MenuAction { action: MenuAction::TogglePrediction as u8 }).is_none(), "no answer for a client without the right");
            check(on_off() == [false, true, false] && a.did() == Did::default(), "and nothing done");
        }
        // The layouts with no English in a composition.
        after_the_limit();
        engine::apply_settings_in_place(&Settings { layout: 1, english: false, ..plain() });
        let layout = engine::client_config().layout;
        probe::set_test_layout_abbr(1, false);
        let mut a = App::new(ver);
        a.call(&ClientMsg::MenuAction { action: MenuAction::ToggleEnglish as u8 });
        check(!on_off()[1] && a.did() == Did::default(), "no English on ETen");
        probe::set_test_layout_abbr(layout, false);
    }
}

/// 1.2.x has no "simplified output" in its menu: 13 ends the connection and changes nothing. The later ones have it.
#[test]
fn an_action_the_menu_of_1_2_does_not_have_ends_the_connection() {
    let _s = session(&plain());
    for ver in ALL {
        let mut a = App::new(ver);
        after_the_limit();
        let before = engine::client_config();
        let answer = a.call(&ClientMsg::MenuAction { action: 13 });
        if ver == WireVer::V12 {
            check(answer.is_none() && a.did() == Did::default() && engine::client_config() == before, "V12: ended, nothing changed");
        } else {
            check(matches!(answer, Some(Got::Config { .. })) && a.did().stored.len() == 1, "answered");
        }
        engine::apply_settings_in_place(&plain());
    }
}

// ---- §4.3b: the full-width state ----

#[test]
fn the_full_width_state_is_kept_only_for_a_dll_that_shows_it() {
    let _s = session(&plain());
    let shift_space = Key { modifiers: 1, ..kind(2) };
    for ver in ALL {
        let shows = matches!(ver, WireVer::V18 | WireVer::V19 | WireVer::V20 | WireVer::V21);
        let mut a = App::new(ver);
        let on = a.press(shift_space);
        let next = a.press(kind(2));
        if shows {
            check(on.full_width == Some(true), "V18 and later are told");
            check(next.handled && next.commit == w("\u{3000}") && next.full_width == Some(true), "and the next space is full-width");
            check(a.press(shift_space).full_width == Some(false), "until it is switched back");
        } else {
            check(!on.handled && on.commit.is_empty(), &format!("{ver:?}: Shift+Space is the app's, as a space"));
            check(!next.handled && next.commit.is_empty(), &format!("{ver:?}: the next key is half-width"));
        }
        // In a composition as well, whatever comes between.
        let before = a.keys("s u 3").preedit;
        let spaced = a.press(shift_space);
        let want = if shows { before } else { [before, w(" ")].concat() };
        check(spaced.handled && spaced.commit.is_empty() && spaced.preedit == want, &format!("{ver:?}: the space goes into the composition of a DLL that has no such state"));
        a.out(&ClientMsg::SetAscii { ctx: 1, on: true, allow_learning: false });
        a.out(&ClientMsg::SetAscii { ctx: 1, on: false, allow_learning: false });
        a.keys("esc esc esc");
        let after = a.press(kind(2));
        check(after.handled == shows, &format!("{ver:?}: after a composition"));
    }
}

// ---- §4.3: the last check ----

fn unsent(proto: u16) -> usize {
    let (_, _, text) = diag::export();
    let text = String::from_utf16_lossy(&text);
    text.lines().filter(|l| l.contains(&format!("event=answer_not_sent proto={proto} "))).count()
}

/// An answer the DLL could not take is not sent, nothing is sent in its place, and the engine keeps nothing of the connection.
#[test]
fn an_answer_an_old_dll_cannot_take_ends_its_connection() {
    let _s = session(&plain());
    for ver in OLD {
        let before = unsent(ver.proto());
        let mut a = App::new(ver);
        a.keys("s u 3");
        probe::SPOIL_ANSWER.store(true, Ordering::SeqCst);
        check(a.call(&ClientMsg::Key { ctx: 1, key: chr('c'), allow_learning: true, left_context: vec![] }).is_none(), "no byte, and the end");
        check(probe::owner().is_none() && !probe::ctx_allow_learning(), "the engine is free");
        check(unsent(ver.proto()) == before + 1, "it is counted");
        // The next connection of the same DLL works.
        check(App::new(ver).keys(YOU_GOOD).preedit == w("你好"), "the next connection types");
    }
}

/// `Hello.build_hash` decides, for the whole connection, whether the core opens a menu over an empty composition: a DLL of another build would not show it.
#[test]
fn the_build_in_the_hello_decides_whether_the_symbol_menu_opens() {
    let _s = session(&Settings { symbol_menu: true, ..plain() });
    for (build_hash, menu) in [(proto::BUILD_HASH, true), (proto::BUILD_HASH ^ 1, false), (proto::BUILD_HASH, true)] {
        let mut a = App::dial(WireVer::V21, Plan::default());
        let welcome = a.call(&ClientMsg::Hello { build_hash, pid: 1, tid: 2, app_id: w("notepad.exe") });
        check(matches!(welcome, Some(Got::Welcome(h)) if h == proto::BUILD_HASH), "another build is welcome");
        for _ in 0..2 {
            let t = a.press(chr('`'));
            check((t.selected >= 0 && t.preedit.is_empty() && !t.candidates.is_empty()) == menu, "the menu opens for the DLL that shows it");
            check(menu || (t.selected < 0 && t.candidates.is_empty()), "and there is no window without it");
            a.press(kind(ESC));
            check(a.keys(YOU_GOOD).preedit == w("你好"), "the letters after it are typed");
            for _ in 0..3 {
                a.press(kind(ESC));
            }
        }
    }
}

/// The end of one connection is nothing to another: its ownership and its composition stay.
#[test]
fn the_end_of_an_old_connection_leaves_the_others_alone() {
    let _s = session(&plain());
    let mut new = App::new(WireVer::V21);
    check(new.keys("s u 3").preedit == w("你"), "a composition");
    // No old `Welcome` can name a fifth layout.
    probe::set_test_layout_abbr(4, false);
    for ver in OLD {
        let before = unsent(ver.proto());
        let mut a = App::dial(ver, Plan::default());
        check(a.hello().is_none(), "a Welcome that cannot be sent ends the connection");
        check(unsent(ver.proto()) == before + 1, "it is counted");
        check(probe::owner() == Some(new.me()), "the owner stays");
    }
    probe::set_test_layout_abbr(0, false);
    let t = new.keys("c l 3");
    check(t.preedit == w("你好") && !t.took_over, "the composition goes on");
}

/// The same with the `Config` a welcomed connection asks for.
#[test]
fn a_config_an_old_dll_cannot_take_ends_its_connection() {
    let _s = session(&plain());
    for ver in OLD {
        let mut a = App::new(ver);
        let mut new = App::new(WireVer::V21);
        check(new.keys("s u 3").preedit == w("你"), "a composition");
        probe::set_test_layout_abbr(4, false);
        check(a.call(&ClientMsg::GetConfig).is_none(), "ended");
        probe::set_test_layout_abbr(0, false);
        check(probe::owner() == Some(new.me()) && new.keys("c l 3").preedit == w("你好"), "the other composition goes on");
    }
}

// ---- §4.3.1: the settings of the owner do not apply ----

#[test]
fn settings_that_do_not_apply_are_a_core_error_and_the_next_key_works() {
    let _s = session(&plain());
    for ver in OLD {
        let mut a = App::new(ver);
        probe::FAIL_OWNER_SETTINGS.store(true, Ordering::SeqCst);
        let t = a.press(chr('s'));
        check(t.core_error && !t.handled && t.preedit.is_empty(), "a core error, sent as such");
        check(probe::owner().is_none(), "nobody owns the engine");
        check(a.keys(YOU_GOOD).preedit == w("你好"), "the next key takes over and applies them");
        check(!a.press(kind(ESC)).core_error, "and it stays so");
    }
}

/// A client that connects and says nothing, or stops in the middle of its `Hello`, is let go after a second, without an answer.
#[test]
fn a_client_that_does_not_say_hello_is_let_go() {
    for sent in [0usize, 3] {
        let mut a = App::dial(WireVer::V19, Plan::default());
        let start = Instant::now();
        let hello = a.frame(&ClientMsg::Hello { build_hash: 7, pid: 1, tid: 2, app_id: w("notepad.exe") });
        if sent > 0 {
            a.raw(hello[..sent].to_vec());
        }
        check(a.is_over(), "no answer");
        let took = start.elapsed();
        check(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "about a second");
    }
}
