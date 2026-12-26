//! The words the user added, as the settings program shows them, without the widgets (docs/spec/user-words.md §6, docs/spec/linux.md §10.3):
//!
//! - [`Job`]: what is asked of the engines, over their sockets and on a thread of its own.
//! - [`Model`]: what the pages show and what a press does. It gives out a [`Job`] and takes its [`Done`] back; only the last one given out counts. After
//!   every change, answered or not, the whole list is asked for again: nothing is worked out here from the list before.
//! - [`Presses`]: which presses of a key or of the mouse reach the rows of the list; [`Buttons`]: which button is whose; [`Subpage`]: when the page can be shown.
//!
//! R2: the words are text of the user. What holds them has no `Debug` and is zeroed when it goes away, and nothing here prints.

use crate::clear::clear_user_words_offline;
use crate::ipc::{self, HelloReply, SocketIdentity, SOCKETS, SOCKET_DEADLINE};
use crate::running_as_root;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::{
    no_words_yet, Button, Seen, Status, UserWords, View, DISCARD_CORRUPT, DISCARD_LINES, DONE, FAILED, NO_WORDS, PAGE_MAX, REASON_NEWER, STALE, STATE_CLOSED,
    STATE_READY, UNAVAILABLE,
};
use shanjie_win_proto::wipe::{utf16_of, Zeroed};
use shanjie_win_proto::{ClientMsg, ServerMsg};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The texts of docs/spec/user-words.md §6.4 (those of §6.3 are in `shanjie_win_proto::user_words`).
pub mod text {
    pub const TITLE: &str = "自訂詞";
    pub const MANAGE: &str = "管理…";
    pub const LOADING: &str = "讀取中…";
    pub const SEARCH: &str = "搜尋詞或注音";
    pub const UNFINISHED: &str = "還沒移除完，請再按一次移除";
    pub const NO_MATCH: &str = "找不到符合的詞。";
    pub const PINYIN_NOTE: &str = "漢語拼音排列還不能使用自訂詞。";
    pub const REMOVE_NOTE: &str = "移除一個詞，也會忘掉選字記憶裡學到的這個詞。選字記憶還記著你改選的字前面一兩個字，那裡可能留著它；要全部清掉，請再清除選字記憶。";
    pub const CLEAR: &str = "清除自訂詞…";

    pub(super) const CLEAR_TITLE: &str = "要清除自訂詞嗎？";
    pub(super) const CLEAR_BODY: &str = "會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。";
    pub(super) const CLEAR_BODY_NEWER: &str = "這份是較新版本的善解存的。會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。";
    pub(super) const LINES_BODY: &str = "它們可能是較新版本的善解寫的，也可能是超過 5,000 個上限的詞。刪除後無法復原。";
    pub(super) const CORRUPT_TITLE: &str = "要刪除壞掉的舊檔案嗎？";
    pub(super) const OLDER_TITLE: &str = "要刪除更早壞掉的那份嗎？";
    pub(super) const CORRUPT_BODY: &str = "裡面可能還有以前加的詞，刪除後無法復原。";

    pub(super) const REMOVE_FAILED: &str = "沒有移除，請再試一次。";
    pub(super) const REMOVE_UNAVAILABLE: &str = "沒有移除，自訂詞的檔案現在不能用。";
    pub(super) const REMOVE_STALE: &str = "清單剛剛變了，已重新讀取，請再按一次。";
    pub(super) const CLEARED: &str = "已清除自訂詞。";
    pub(super) const CLEAR_FAILED: &str = "有檔案沒有刪掉，請再試一次。";
    pub(super) const CLEAR_UNSURE: &str = "不確定有沒有清掉，請再試一次。";
    pub(super) const DELETED: &str = "已刪除。";
    pub(super) const DELETED_OLDER: &str = "已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。";
    pub(super) const DELETE_FAILED: &str = "沒有刪掉，請再試一次。";
    pub(super) const DELETE_UNAVAILABLE: &str = "沒有刪掉，自訂詞的檔案現在不能用。";
    pub(super) const DELETE_STALE: &str = "清單剛剛變了，已重新讀取，請再確認一次。";
    pub(super) const DELETE_UNSURE: &str = "不確定有沒有刪掉，已重新讀取清單。";
    pub(super) const STILL_UNAVAILABLE: &str = "還是不能用。";
}

/// Keeps the words out of a core file and away from a program that collects crashes (docs/spec/linux.md §10.1). One byte is too little for a file, and to
/// the kernel it means that no collector is started; with 0 one still is, and where the hard limit is 0 already this fails and one is. Not `PR_SET_DUMPABLE`: the engines would no longer see that this program is not
/// in a sandbox.
pub fn no_core_file() -> bool {
    let none = libc::rlimit { rlim_cur: 1, rlim_max: 1 };
    // SAFETY: a valid rlimit.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) == 0 }
}

// ---- asking the engines ----

/// The list is fetched from its beginning when it changed between two pages, this many times in a row.
const TRIES: usize = 3;
/// 20 pages of 256 words: more than the 5,000 a list can have.
const PAGES_MAX: usize = 20;

/// Where the engines and the user's files are looked for.
#[derive(Clone)]
pub struct Env {
    runtime_dir: Option<OsString>,
    data_home: Option<OsString>,
    home: Option<OsString>,
    uid: u32,
    root: bool,
    /// For one engine to answer.
    wait: Duration,
}

impl Env {
    pub fn new(runtime_dir: Option<&OsStr>, data_home: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Env {
        let [runtime_dir, data_home, home] = [runtime_dir, data_home, home].map(|v| v.map(OsStr::to_owned));
        Env { runtime_dir, data_home, home, uid, root: running_as_root(), wait: SOCKET_DEADLINE }
    }

    /// `XDG_RUNTIME_DIR`, `XDG_DATA_HOME`, `HOME` and the effective user.
    pub fn of_process() -> Env {
        let [runtime_dir, data_home, home] = ["XDG_RUNTIME_DIR", "XDG_DATA_HOME", "HOME"].map(std::env::var_os);
        // SAFETY: geteuid has no preconditions and cannot fail.
        Self::new(runtime_dir.as_deref(), data_home.as_deref(), home.as_deref(), unsafe { libc::geteuid() })
    }

    /// Sends `m` to the engine at socket `idx`, if that is still the one that is `meant`. One connection takes one message (docs/spec/linux.md §7.3).
    fn ask(&self, idx: usize, meant: Option<SocketIdentity>, m: &ClientMsg) -> Result<(SocketIdentity, Zeroed<ServerMsg>), Miss> {
        if self.root {
            return Err(Miss::Unsafe);
        }
        let live = ipc::connect_socket(self.runtime_dir.as_deref(), self.uid, self.wait, idx).map_err(|_| Miss::Unsafe)?.ok_or(Miss::Gone)?;
        if meant.is_some_and(|id| id != live.ident) {
            return Err(Miss::Gone);
        }
        let fd = live.fd.as_raw_fd();
        let Ok(HelloReply::Welcome(_)) = ipc::hello(fd, live.deadline) else { return Err(Miss::NotAsked) };
        let answer = ipc::send_and_recv(fd, 2, m, live.deadline).map_err(|_| Miss::NoAnswer)?;
        Ok((live.ident, Zeroed::new(answer)))
    }

    fn page(&self, idx: usize, meant: Option<SocketIdentity>, offset: u32, limit: u16) -> Result<(Engine, Zeroed<UserWords>), Miss> {
        let (id, mut answer) = self.ask(idx, meant, &ClientMsg::ListUserWords { offset, limit })?;
        match &mut *answer {
            ServerMsg::UserWords(w) if w.items.len() <= usize::from(limit) => Ok((Engine { idx, id }, Zeroed::new(std::mem::take(w)))),
            _ => Err(Miss::NoAnswer),
        }
    }

    /// Asks both engines for the first page. Only the one that got the lock has opened the file, so that one's answer stands whatever the other said.
    fn first(&self, limit: u16) -> First {
        let (mut holder, mut closed, mut missed) = (None, None, false);
        for idx in 0..SOCKETS.len() {
            match self.page(idx, None, 0, limit) {
                Ok((_, w)) if w.status.state == STATE_CLOSED => closed = Some(w.status),
                Ok((engine, w)) => holder = holder.or(Some((engine, w))),
                Err(Miss::Unsafe) => return First::NoAnswer,
                Err(Miss::Gone) => {}
                Err(Miss::NotAsked | Miss::NoAnswer) => missed = true,
            }
        }
        match (holder, closed) {
            (Some((engine, w)), _) => First::Holder(engine, w),
            (None, _) if missed => First::NoAnswer,
            (None, Some(status)) => First::Closed(status),
            (None, None) => First::NotRunning,
        }
    }

    /// The whole list, every page of the same engine and the same version.
    fn list(&self) -> Answer {
        for _ in 0..TRIES {
            let (engine, mut all) = match self.first(PAGE_MAX) {
                First::Holder(engine, w) => (engine, w),
                First::Closed(status) => return Answer::List(None, Zeroed::new(UserWords { status, items: Vec::new() })),
                First::NotRunning => return Answer::NotRunning,
                First::NoAnswer => return Answer::NoAnswer,
            };
            loop {
                let (have, total) = (all.items.len(), all.status.total as usize);
                if have == total {
                    return Answer::List(Some(engine), all);
                }
                if have > total || have >= PAGES_MAX * usize::from(PAGE_MAX) {
                    return Answer::NoAnswer;
                }
                match self.page(engine.idx, Some(engine.id), have as u32, PAGE_MAX) {
                    Ok((_, p)) if p.status.version != all.status.version => break,
                    Ok((_, p)) if p.items.is_empty() => return Answer::NoAnswer,
                    Ok((_, mut p)) => {
                        all.status = p.status; // the reason can change without the version
                        all.items.append(&mut p.items);
                    }
                    // Another engine has another list.
                    Err(Miss::Gone) => break,
                    Err(_) => return Answer::NoAnswer,
                }
            }
        }
        Answer::NoAnswer
    }

    /// The code of a change, `None` when it is not known whether it was made.
    fn change(&self, c: Change) -> Option<u8> {
        let (engine, m) = match c {
            Change::Remove { engine, version, index } => (engine, ClientMsg::RemoveUserWord { version, index }),
            Change::Discard { engine, version, what } => (engine, ClientMsg::DiscardUnreadable { version, what }),
            Change::Clear => return self.clear(),
        };
        match self.ask(engine.idx, Some(engine.id), &m) {
            Ok((_, a)) => done_code(&a),
            // Whichever engine is there now, its list is not of that version.
            Err(Miss::Gone) => Some(STALE),
            Err(_) => None,
        }
    }

    /// By the engine that has the file. The files are deleted here only when no engine lives; one that cannot be asked is a failure.
    fn clear(&self) -> Option<u8> {
        match self.first(0) {
            First::Holder(engine, _) => match self.ask(engine.idx, Some(engine.id), &ClientMsg::ClearUserWords) {
                Ok((_, a)) => done_code(&a),
                Err(Miss::NoAnswer) => None,
                Err(_) => Some(FAILED),
            },
            First::Closed(_) => Some(UNAVAILABLE),
            First::NoAnswer => Some(FAILED),
            First::NotRunning => {
                let gone = clear_user_words_offline(self.data_home.as_deref(), self.home.as_deref(), self.uid);
                Some(if gone.is_ok() { DONE } else { FAILED })
            }
        }
    }
}

fn done_code(a: &ServerMsg) -> Option<u8> {
    match *a {
        ServerMsg::UserWordsDone { code } => Some(code),
        _ => None,
    }
}

/// Why an engine did not answer.
#[derive(Clone, Copy)]
enum Miss {
    /// None listens there, or not the one that was meant. Nothing was sent.
    Gone,
    /// The runtime folder, the socket or the program behind it did not pass the checks of `ipc`.
    Unsafe,
    /// It did not get as far as the message: still loading, or another version.
    NotAsked,
    /// The message was sent, and no answer that can be read came back. It may have been done.
    NoAnswer,
}

/// One running engine: its socket and the process behind it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Engine {
    idx: usize,
    id: SocketIdentity,
}

enum First {
    Holder(Engine, Zeroed<UserWords>),
    /// The engines that run have not opened the file.
    Closed(Status),
    NotRunning,
    NoAnswer,
}

/// What came of asking for the whole list.
enum Answer {
    /// No engine when none has opened the file.
    List(Option<Engine>, Zeroed<UserWords>),
    NotRunning,
    NoAnswer,
}

#[derive(Clone, Copy)]
enum Change {
    Remove { engine: Engine, version: u64, index: u32 },
    Discard { engine: Engine, version: u64, what: u8 },
    Clear,
}

/// Something to ask the engines: `run` blocks for up to some seconds.
pub struct Job {
    id: u64,
    what: What,
}

enum What {
    /// Only how many words there are.
    Count,
    /// The list, unless all is as in this status.
    Look(Status),
    List,
    /// The change, then the list.
    Change(Change),
}

/// What came of a `Job`, for `Model::finished`.
pub struct Done {
    id: u64,
    got: Got,
}

enum Got {
    Count(Seen),
    Same,
    List(Answer),
    Changed(Option<u8>, Answer),
}

impl Job {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn run(self, env: &Env) -> Done {
        let got = match self.what {
            What::Count => Got::Count(match env.first(0) {
                First::Holder(_, w) => Seen::Status(w.status),
                First::Closed(status) => Seen::Status(status),
                First::NotRunning => Seen::NotRunning,
                First::NoAnswer => Seen::NoAnswer,
            }),
            What::Look(known) => match env.first(0) {
                First::Holder(_, w) if w.status == known => Got::Same,
                First::Closed(status) if status == known => Got::Same,
                First::NotRunning => Got::List(Answer::NotRunning),
                First::NoAnswer => Got::List(Answer::NoAnswer),
                First::Holder(..) | First::Closed(_) => Got::List(env.list()),
            },
            What::List => Got::List(env.list()),
            What::Change(c) => {
                let code = env.change(c);
                Got::Changed(code, env.list())
            }
        };
        Done { id: self.id, got }
    }
}

impl Done {
    /// For a job whose thread ended without an answer.
    pub fn lost(id: u64) -> Done {
        Done { id, got: Got::Changed(None, Answer::NoAnswer) }
    }
}

// ---- the list ----

/// A word of the list, shared by whoever shows or removes it. Two are equal when both the reading and the word are, unit by unit: two spellings of one
/// character are two words. No two words of a list are equal.
#[derive(Clone)]
pub struct Word(Rc<Entry>);

struct Entry {
    unfinished: bool,
    reading: Zeroed<Vec<u16>>,
    word: Zeroed<Vec<u16>>,
}

impl PartialEq for Word {
    fn eq(&self, other: &Word) -> bool {
        self.0.reading == other.0.reading && self.0.word == other.0.word
    }
}

impl Word {
    pub fn word(&self) -> Zeroed<String> {
        shown(&self.0.word)
    }

    pub fn reading(&self) -> Zeroed<String> {
        shown(&self.0.reading)
    }

    /// Its removal failed part way.
    pub fn unfinished(&self) -> bool {
        self.0.unfinished
    }

    /// The accessible name of its remove button.
    pub fn remove_label(&self) -> Zeroed<String> {
        let word = self.word();
        let mut s = String::with_capacity("移除 ".len() + word.len());
        s.push_str("移除 ");
        s.push_str(&word);
        Zeroed::new(s)
    }

    /// `query` is not empty.
    fn has(&self, query: &[u16]) -> bool {
        [&self.0.word, &self.0.reading].iter().any(|s| s.windows(query.len()).any(|w| w == query))
    }

    fn looks_like(&self, other: &Word) -> bool {
        self == other && self.0.unfinished == other.0.unfinished
    }
}

/// The messages are checked to be UTF-16 when they are taken.
fn shown(s: &[u16]) -> Zeroed<String> {
    let mut out = String::with_capacity(s.len() * 3);
    out.extend(char::decode_utf16(s.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    Zeroed::new(out)
}

/// The rows to replace so that `old` becomes `new`: from which row on, how many go, how many of `new` come. The rows before and after are not touched, and the
/// list stays at the place it is scrolled to.
pub fn changed_rows(old: &[Word], new: &[Word]) -> (usize, usize, usize) {
    let same = |(a, b): &(&Word, &Word)| a.looks_like(b);
    let head = old.iter().zip(new).take_while(same).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(same).count();
    (head, old.len() - head - tail, new.len() - head - tail)
}

struct List {
    engine: Option<Engine>,
    status: Status,
    words: Vec<Word>,
}

impl List {
    fn new(engine: Option<Engine>, w: Zeroed<UserWords>) -> List {
        let UserWords { status, items } = w.into_inner();
        // The buffers move, no text is copied.
        let words = items.into_iter().map(|w| Word(Rc::new(Entry { unfinished: w.unfinished, reading: Zeroed::new(w.reading), word: Zeroed::new(w.word) })));
        List { engine, status, words: words.collect() }
    }

    fn place(&self, w: &Word) -> Option<usize> {
        self.words.iter().position(|x| x == w)
    }

    /// None of the files is left, as far as the list tells.
    fn clean(&self) -> bool {
        let Status { version: _, state, reason: _, total, unreadable, has_corrupt } = self.status;
        state == STATE_READY && total == 0 && unreadable == 0 && !has_corrupt
    }
}

enum Page {
    /// The first list is on its way.
    Loading,
    List(List),
    NotRunning,
    NoAnswer,
}

// ---- the pages ----

/// What the user is asked before something is deleted for good. It holds what was on screen when it was asked: the list may be fetched again behind it, and
/// the engine then refuses the older version.
#[derive(Clone)]
pub struct Question {
    about: About,
    engine: Option<Engine>,
    status: Status,
}

#[derive(Clone, Copy, PartialEq)]
enum About {
    Clear,
    Lines,
    Corrupt,
    /// The older of two broken files.
    Older,
}

impl Question {
    pub fn title(&self) -> Cow<'static, str> {
        match self.about {
            About::Clear => text::CLEAR_TITLE.into(),
            About::Lines => format!("要刪除沒有使用的 {} 行嗎？", self.status.unreadable).into(),
            About::Corrupt => text::CORRUPT_TITLE.into(),
            About::Older => text::OLDER_TITLE.into(),
        }
    }

    pub fn body(&self) -> &'static str {
        match self.about {
            About::Clear if self.status.reason == REASON_NEWER => text::CLEAR_BODY_NEWER,
            About::Clear => text::CLEAR_BODY,
            About::Lines => text::LINES_BODY,
            About::Corrupt | About::Older => text::CORRUPT_BODY,
        }
    }

    pub fn yes(&self) -> &'static str {
        if self.about == About::Clear { "清除" } else { "刪除" }
    }
}

/// What the button of a notice does.
pub enum Pressed {
    Nothing,
    Start(Job),
    Ask(Question),
}

/// Where the keyboard goes after a removal took the button it was on.
pub enum Focus {
    Row(Word),
    Search,
}

/// Where the keyboard is.
pub enum Keyboard {
    /// Anywhere in the row of this word.
    Row(Word),
    Elsewhere,
    Nowhere,
}

/// Where the user goes from the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    /// Back to the first level.
    Back,
    /// The window closes.
    Close,
}

/// The change under way.
#[derive(Clone, Copy)]
enum Step {
    /// Of the first word that waits. `again`: sent a second time.
    Remove { again: bool },
    Discard { older: bool },
    ReadAgain,
    Clear,
}

/// Both levels of the page. Every method that can lead to a question to the engines gives back a `Job` to run.
#[derive(Default)]
pub struct Model {
    /// The second level is shown. The words are held only then.
    open: bool,
    /// For the first level; `None`: not asked yet.
    seen: Option<Seen>,
    page: Option<Page>,
    /// What is searched for, `None` for nothing.
    query: Option<Zeroed<Vec<u16>>>,
    /// The job whose answer is taken; the answers of others are not.
    out: Option<u64>,
    last: u64,
    /// The window came to the front while a job was out: look once more.
    again: bool,
    step: Option<Step>,
    /// The words whose removal was asked for, in that order; the first one is being removed. They are the words themselves, not their places, which change
    /// with every removal.
    removing: VecDeque<Word>,
    /// Words whose removal was given up with no list to tell what became of them. The next list tells.
    given_up: Vec<Word>,
    said: Option<&'static str>,
    /// Something did not work, and the page has not been left alone since.
    unread: bool,
    /// The user wants to go, and something that was asked for is not done yet.
    leaving: Option<Exit>,
    left: Option<Exit>,
    /// After the removal of this word.
    focus: Option<(Word, Focus)>,
    /// Where the last of `removing` is in the list, or once it is gone, the word that came after it.
    last_at: usize,
}

impl Model {
    // What the pages show.

    /// Beside the name, on the first level.
    pub fn summary(&self) -> Cow<'static, str> {
        self.seen.map_or(text::LOADING.into(), |s| View::of(&s, true).summary)
    }

    /// The notices and what can be pressed; `None` while the first list is on its way.
    pub fn view(&self) -> Option<View> {
        let seen = match self.page.as_ref()? {
            Page::Loading => return None,
            Page::List(l) => Seen::Status(l.status),
            Page::NotRunning => Seen::NotRunning,
            Page::NoAnswer => Seen::NoAnswer,
        };
        Some(View::of(&seen, true))
    }

    /// The words that fit the search, in the order of the list.
    pub fn rows(&self) -> Vec<Word> {
        self.places().map(|(_, w)| w.clone()).collect()
    }

    fn places(&self) -> impl DoubleEndedIterator<Item = (usize, &Word)> {
        self.list().into_iter().flat_map(|l| l.words.iter().enumerate()).filter(|(_, w)| self.query.as_ref().is_none_or(|q| w.has(q)))
    }

    fn list(&self) -> Option<&List> {
        match &self.page {
            Some(Page::List(l)) => Some(l),
            _ => None,
        }
    }

    /// Whether there is a list, or one to come.
    pub fn has_list(&self) -> bool {
        matches!(self.page, Some(Page::Loading | Page::List(_)))
    }

    /// In place of the rows, when there are none. An empty list says how to add a word with these `settings`.
    pub fn placeholder(&self, settings: &Settings) -> Option<&'static str> {
        let Some(list) = self.list() else { return matches!(self.page, Some(Page::Loading)).then_some(text::LOADING) };
        if list.words.is_empty() {
            return View::of(&Seen::Status(list.status), true).empty.map(|t| if t == NO_WORDS { no_words_yet(settings) } else { t });
        }
        self.places().next().is_none().then_some(text::NO_MATCH)
    }

    /// What came of the last change.
    pub fn said(&self) -> Option<&'static str> {
        self.said
    }

    /// The user wants to go and something is still to be done first.
    pub fn is_leaving(&self) -> bool {
        self.leaving.is_some()
    }

    pub fn can_remove(&self, w: &Word) -> bool {
        self.leaving.is_none() && self.usable() && !self.removing.contains(w)
    }

    fn usable(&self) -> bool {
        self.view().is_some_and(|v| v.can_remove)
    }

    /// Clearing and deleting wait for the removals, and so not while the page is only there for what was asked for.
    pub fn can_change(&self) -> bool {
        self.open && !self.busy()
    }

    pub fn can_clear(&self) -> bool {
        self.can_change() && self.view().is_some_and(|v| v.can_clear)
    }

    /// Something was asked for that has no result yet.
    fn busy(&self) -> bool {
        self.step.is_some() || !self.removing.is_empty()
    }

    // What the user does.

    /// The window came to the front, or the program starts: the words may have changed elsewhere.
    pub fn activated(&mut self) -> Option<Job> {
        if self.out.is_some() {
            self.again = true;
            return None;
        }
        self.start(match &self.page {
            None => What::Count,
            Some(Page::List(l)) => What::Look(l.status),
            Some(_) => What::List,
        })
    }

    /// Shows the second level.
    pub fn open(&mut self) -> Option<Job> {
        if self.open {
            return None;
        }
        self.open = true;
        self.fetch()
    }

    fn fetch(&mut self) -> Option<Job> {
        self.page = Some(Page::Loading);
        self.start(What::List)
    }

    /// Goes back, or closes the window: `take_left` says when. What was asked for is finished first: a removal that waits would never be sent, and nobody
    /// would read that a deletion failed.
    pub fn leave(&mut self, to: Exit) -> Option<Job> {
        if !self.busy() {
            return self.go(to);
        }
        if self.leaving != Some(Exit::Close) {
            self.leaving = Some(to);
        }
        None
    }

    /// Everything about the list goes, and what is still on its way is not taken.
    fn go(&mut self, to: Exit) -> Option<Job> {
        *self = Model { seen: self.seen, last: self.last, left: Some(to), ..Model::default() };
        if to == Exit::Back { self.start(What::Count) } else { None }
    }

    /// The user has left the list, once.
    pub fn take_left(&mut self) -> Option<Exit> {
        self.left.take()
    }

    /// Where the keyboard is to go after a removal, once. Only from the row of that word: a user who went on while the answer was on its way presses Enter
    /// for what is there, and not for the word the keyboard would be taken to.
    pub fn take_focus(&mut self, now: &Keyboard) -> Option<Focus> {
        let (of, to) = self.focus.take()?;
        let goes = match now {
            Keyboard::Row(w) => *w == of,
            Keyboard::Elsewhere => false,
            Keyboard::Nowhere => true,
        };
        goes.then_some(to)
    }

    pub fn search(&mut self, query: &str) {
        if self.open {
            self.query = (!query.is_empty()).then(|| Zeroed::new(utf16_of(query)));
        }
    }

    pub fn remove(&mut self, w: &Word) -> Option<Job> {
        if !self.can_remove(w) {
            return None;
        }
        // Not in the list: the button of a list that is no longer there.
        self.last_at = self.place(w)?;
        self.unsay();
        self.removing.push_back(w.clone());
        self.advance()
    }

    /// The button of a notice.
    pub fn press(&mut self, b: Button) -> Pressed {
        if !self.can_change() {
            return Pressed::Nothing;
        }
        let about = match b {
            Button::DiscardLines => About::Lines,
            Button::DiscardCorrupt => About::Corrupt,
            Button::DiscardOlder => About::Older,
            Button::ListAgain => {
                self.unsay();
                return self.fetch().map_or(Pressed::Nothing, Pressed::Start);
            }
            Button::ReadFileAgain => {
                let Some(engine) = self.list().and_then(|l| l.engine) else { return Pressed::Nothing };
                self.unsay();
                // No list has version 0, so the engine reads the file again and deletes nothing: `STALE` says that it can be read. Only about the lines: about
                // the broken file it says so whether the file can be read or not.
                let c = Change::Discard { engine, version: 0, what: DISCARD_LINES };
                return self.change(c, Step::ReadAgain).map_or(Pressed::Nothing, Pressed::Start);
            }
        };
        Pressed::Ask(self.question(about))
    }

    /// Before clearing.
    pub fn ask_clear(&self) -> Option<Question> {
        self.can_clear().then(|| self.question(About::Clear))
    }

    fn question(&self, about: About) -> Question {
        let (engine, status) = self.list().map_or((None, Status::default()), |l| (l.engine, l.status));
        Question { about, engine, status }
    }

    /// Yes to `q`: about the list that was on screen when it was asked, whatever is there now.
    pub fn accept(&mut self, q: &Question) -> Option<Job> {
        if !self.can_change() {
            return None;
        }
        let (c, step) = match (q.about, q.engine) {
            (About::Clear, _) => (Change::Clear, Step::Clear),
            (about, Some(engine)) => {
                let what = if about == About::Lines { DISCARD_LINES } else { DISCARD_CORRUPT };
                (Change::Discard { engine, version: q.status.version, what }, Step::Discard { older: about == About::Older })
            }
            (_, None) => return None,
        };
        self.unsay();
        self.change(c, step)
    }

    fn say(&mut self, what: &'static str) {
        self.said = Some(what);
    }

    /// `say` for what did not work: the page is not left before the user could read it.
    fn fail(&mut self, what: &'static str) {
        self.say(what);
        self.unread = true;
    }

    fn unsay(&mut self) {
        self.said = None;
        self.unread = false;
    }

    // Jobs.

    fn start(&mut self, what: What) -> Option<Job> {
        self.last += 1;
        self.out = Some(self.last);
        Some(Job { id: self.last, what })
    }

    /// A list on its way is given up; another one comes after the change.
    fn change(&mut self, c: Change, step: Step) -> Option<Job> {
        self.step = Some(step);
        self.start(What::Change(c))
    }

    /// Takes what came of a job, and gives the next one.
    pub fn finished(&mut self, d: Done) -> Option<Job> {
        if self.out != Some(d.id) {
            return None;
        }
        self.out = None;
        let step = self.step.take();
        let code = match d.got {
            Got::Same => None,
            Got::Count(seen) => {
                self.seen = Some(seen);
                None
            }
            Got::List(a) => {
                self.take(a);
                None
            }
            Got::Changed(code, a) => {
                self.take(a);
                code
            }
        };
        step.and_then(|s| self.stepped(s, code)).or_else(|| self.advance()).or_else(|| if std::mem::take(&mut self.again) { self.activated() } else { None })
    }

    fn take(&mut self, a: Answer) {
        let (seen, page) = match a {
            Answer::List(engine, w) => (Seen::Status(w.status), Page::List(List::new(engine, w))),
            Answer::NotRunning => (Seen::NotRunning, Page::NotRunning),
            Answer::NoAnswer => (Seen::NoAnswer, Page::NoAnswer),
        };
        self.seen = Some(seen);
        if !self.open {
            return;
        }
        let list = matches!(page, Page::List(_));
        let old = self.page.replace(page);
        if let (Some(Page::List(old)), Some(new)) = (old, self.list()) {
            self.last_at = old.words.iter().skip(self.last_at).find_map(|w| new.place(w)).unwrap_or(new.words.len());
        }
        if list {
            let given_up = std::mem::take(&mut self.given_up);
            if !given_up.is_empty() && !self.usable() {
                self.fail(text::REMOVE_UNAVAILABLE);
            } else if given_up.iter().any(|w| self.place(w).is_some()) {
                self.fail(text::REMOVE_FAILED);
            }
        }
    }

    fn place(&self, w: &Word) -> Option<usize> {
        self.list()?.place(w)
    }

    /// What came of a change, now that the list after it is here (or did not come).
    fn stepped(&mut self, step: Step, code: Option<u8>) -> Option<Job> {
        let list = self.list().is_some();
        let ready = self.list().is_some_and(|l| l.status.state == STATE_READY);
        match step {
            Step::Remove { again } => return self.removed(again, code),
            Step::Clear => match code {
                Some(DONE) => self.say(text::CLEARED),
                // An empty list alone does not say that the files are gone.
                None if self.list().is_some_and(List::clean) => self.say(text::CLEARED),
                None => self.fail(text::CLEAR_UNSURE),
                Some(_) => self.fail(text::CLEAR_FAILED),
            },
            Step::Discard { older } => match code {
                // The later broken file took the name of the older one: said, or it looks as if nothing was deleted. Only if the list can be used now.
                Some(DONE) => self.say(if older && ready { text::DELETED_OLDER } else { text::DELETED }),
                Some(UNAVAILABLE) => self.fail(text::DELETE_UNAVAILABLE),
                // Both say that the list was read again. Not sent again here: the user agreed to what was there before.
                Some(STALE) if list => self.fail(text::DELETE_STALE),
                None if list => self.fail(text::DELETE_UNSURE),
                Some(STALE) | None => self.unread = true,
                Some(_) => self.fail(text::DELETE_FAILED),
            },
            Step::ReadAgain => {
                if list && !ready && matches!(code, Some(UNAVAILABLE | FAILED)) {
                    self.say(text::STILL_UNAVAILABLE);
                }
            }
        }
        None
    }

    fn removed(&mut self, again: bool, code: Option<u8>) -> Option<Job> {
        let w = self.removing.front()?.clone();
        let still = self.place(&w);
        if let (Some(STALE), false, Some(now), true) = (code, again, still, self.usable()) {
            return self.send_removal(now, true);
        }
        self.removing.pop_front();
        let list = self.list().is_some();
        // Without an answer that it was done, the list says whether it is gone.
        match code {
            Some(DONE) => {}
            Some(UNAVAILABLE) => self.fail(text::REMOVE_UNAVAILABLE),
            Some(STALE) | None if !list => self.give_up([w.clone()]),
            // The words are not all in a list of a file that cannot be used: that it is not there does not say that it is gone.
            Some(STALE) | None if !self.usable() => self.fail(text::REMOVE_UNAVAILABLE),
            Some(STALE) | None if still.is_none() => {}
            Some(STALE) => self.fail(text::REMOVE_STALE),
            _ => self.fail(text::REMOVE_FAILED),
        }
        if self.removing.is_empty() && list {
            self.hand_on(w);
        }
        None
    }

    /// `of` was the last word to go: from its row the keyboard goes to the one after it.
    fn hand_on(&mut self, of: Word) {
        let next = self.places().find(|(i, _)| *i >= self.last_at).or_else(|| self.places().next_back());
        self.focus = Some((of, next.map_or(Focus::Search, |(_, w)| Focus::Row(w.clone()))));
    }

    fn give_up(&mut self, words: impl IntoIterator<Item = Word>) {
        self.given_up.extend(words);
        self.unread |= !self.given_up.is_empty();
    }

    /// Sends the next removal, once nothing else is out. With none left, the user who wants to go goes, unless something did not work.
    fn advance(&mut self) -> Option<Job> {
        if !self.open || self.out.is_some() {
            return None;
        }
        while self.list().is_some() {
            let Some(w) = self.removing.front() else { break };
            if !self.usable() {
                self.removing.clear();
                self.fail(text::REMOVE_UNAVAILABLE);
                break;
            }
            // Its place in the list as it is now, not as it was when it was pressed.
            if let Some(at) = self.place(w) {
                return self.send_removal(at, false);
            }
            // It is gone already.
            if let (Some(w), true) = (self.removing.pop_front(), self.removing.is_empty()) {
                self.hand_on(w);
            }
        }
        let waiting = std::mem::take(&mut self.removing);
        self.give_up(waiting);
        match self.leaving.take() {
            Some(to) if !self.unread => self.go(to),
            _ => None,
        }
    }

    fn send_removal(&mut self, at: usize, again: bool) -> Option<Job> {
        let l = self.list()?;
        let c = Change::Remove { engine: l.engine?, version: l.status.version, index: at as u32 };
        self.change(c, Step::Remove { again })
    }
}

// ---- presses ----

/// Which presses reach the rows of the list. A removal puts the next word where the removed one was, under the pointer and the keyboard: the second press of a
/// double click, or a key that is held down, would remove that one too. A confirmation lies over the list, and what began on it would go on in the list.
#[derive(Default)]
pub struct Presses {
    /// The keys that are down, and where the keyboard was when they were pressed.
    keys: Vec<(u32, On)>,
    click: Option<(Click, On)>,
    /// A confirmation is open.
    asking: bool,
    /// When the last one was closed.
    answered: Option<Instant>,
}

/// What a press is on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum On {
    List,
    /// The window of a confirmation.
    Dialog,
    /// The rest of the settings window.
    Elsewhere,
}

/// A press of a mouse button, or a touch.
#[derive(Clone, Copy)]
pub struct Click {
    /// In milliseconds, by the clock of the events. Not that of the program, and it may be long ago.
    pub time: u32,
    /// When the program comes to it.
    pub at: Instant,
    pub x: f64,
    pub y: f64,
}

/// What the desktop takes for a double click.
#[derive(Clone, Copy)]
pub struct DoubleClick {
    /// In milliseconds.
    pub time: u32,
    pub distance: f64,
}

impl Presses {
    /// The key `code`, one that presses the button it is on, went down, or is held and repeats. Whether to let it through. A repeat never presses anything
    /// in the list or in a confirmation, and one that began there does nothing elsewhere either: the keyboard moves on after a removal and after an answer.
    pub fn key_down(&mut self, code: u32, on: On) -> bool {
        if let Some(&(_, began)) = self.keys.iter().find(|(c, _)| *c == code) {
            return began == On::Elsewhere && on == On::Elsewhere;
        }
        self.keys.push((code, on));
        true
    }

    pub fn key_up(&mut self, code: u32) {
        self.keys.retain(|(c, _)| *c != code);
    }

    /// The keyboard went to another window, and that one is told when the keys go up. Not called for a confirmation, which tells of them here. A key pressed in
    /// the list or on a confirmation is still taken for held: the window also loses the keyboard for a moment when a confirmation closes.
    pub fn keyboard_left(&mut self) {
        self.keys.retain(|(_, began)| *began != On::Elsewhere);
    }

    pub fn asked(&mut self) {
        self.asking = true;
    }

    /// The confirmation was closed, with whatever answer.
    pub fn answered(&mut self, at: Instant) {
        self.asking = false;
        self.answered = Some(at);
    }

    /// Whether to let a click through. Not in the list, if it is the second of a double click, wherever the first one was, or if a confirmation is open or was
    /// closed within that time.
    pub fn click(&mut self, now: Click, on: On, double: DoubleClick) -> bool {
        let second = self.click.replace((now, on)).is_some_and(|(l, was)| {
            // The places in two windows cannot be compared.
            let near = (now.x - l.x).abs() <= double.distance && (now.y - l.y).abs() <= double.distance;
            now.time.wrapping_sub(l.time) <= double.time && (near || was == On::Dialog)
        });
        let closed = self.answered.is_some_and(|t| now.at.saturating_duration_since(t) <= Duration::from_millis(double.time.into()));
        on != On::List || !(second || self.asking || closed)
    }
}

// ---- the widgets of the list ----

/// The remove buttons there are now, each with its word. GTK may make the new button of a word before it drops the old one, so there can be two for a while.
#[derive(Default)]
pub struct Buttons<B>(Vec<(Word, B)>);

impl<B: Clone> Buttons<B> {
    pub fn came(&mut self, of: Word, b: B) {
        self.0.push((of, b));
    }

    /// Those that `is` finds are dropped. Not by the word: its new button would go with the old one, and never work again.
    pub fn gone(&mut self, is: impl Fn(&B) -> bool) {
        self.0.retain(|(_, b)| !is(b));
    }

    /// The newer one, if there are two.
    pub fn of(&self, w: &Word) -> Option<B> {
        self.0.iter().rev().find(|(x, _)| x == w).map(|(_, b)| b.clone())
    }

    pub fn word(&self, is: impl Fn(&B) -> bool) -> Option<Word> {
        self.0.iter().find(|(_, b)| is(b)).map(|(w, _)| w.clone())
    }

    pub fn all(&self) -> Vec<(Word, B)> {
        self.0.clone()
    }
}

/// When the page of the list can be shown. A page that was left stays on the window until it has slid out, and `AdwPreferencesWindow` must not be given another
/// one before that: it takes the old one off then and the new one with it, while that is being shown, and the program crashes (seen with libadwaita 1.5; 1.1
/// has the same code).
#[derive(Default)]
pub struct Subpage {
    leaving: bool,
    /// Asked for while the old one was leaving.
    wanted: bool,
}

impl Subpage {
    /// Whether to show the page now. If not, `left` says when.
    pub fn open(&mut self) -> bool {
        self.wanted |= self.leaving;
        !self.leaving
    }

    /// The page is about to be closed. It may be off the window before the call that closes it is back.
    pub fn close(&mut self) {
        self.leaving = true;
    }

    /// The page is off the window. Whether it was asked for again meanwhile.
    pub fn left(&mut self) -> bool {
        self.leaving = false;
        std::mem::take(&mut self.wanted)
    }
}

#[cfg(test)]
#[path = "user_words_tests.rs"]
mod tests;
