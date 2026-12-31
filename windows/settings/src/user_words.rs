//! 自訂詞 in the settings window (docs/spec/user-words.md §6): the count on the page 選字記憶, and the page behind 管理… with the list, the removals that wait
//! their turn, the word that is typed in, the file that is looked at before it is added (docs/spec/windows-tip.md §7), what is asked first, and what is said
//! afterwards. The window only draws it.
//!
//! `Model` belongs to the thread of the window and never waits. What it needs from the input method is a `Job`: the window takes it, runs it on a thread of
//! its own and brings the `Reply` back. Jobs have numbers, and only the reply to the last one is taken. A job that changes something ends by reading the
//! whole list again; nothing is worked out here from the list before.
//!
//! R2: no `Debug` here, and every buffer with a word in it is zeroed when it goes.

use crate::import_io::FileError;
use shanjie_win_proto::settings::Settings;
use shanjie_win_proto::user_words::{
    added_one, import_failure, no_words_yet, row_reason, Button, ImportUserWordsResult, Seen, Status, UserWords, View, DISCARD_CORRUPT, DISCARD_LINES, DONE, FAILED,
    IMPORT_COLS_AUTO, IMPORT_COLS_READING_WORD, IMPORT_COLS_WORD_READING, IMPORT_DONE, IMPORT_FORMAT_AUTO, IMPORT_FORMAT_CSV, IMPORT_FORMAT_TSV, NO_WORDS, PAGE_MAX,
    REASON_NEWER, STATE_READY, UNAVAILABLE,
};
use shanjie_win_proto::wipe::{utf8_of, Zeroed};
use shanjie_win_proto::{ClientMsg, ServerMsg};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---- what the window says besides `View` (docs/spec/user-words.md §6.4) ----

pub(crate) const LOADING: &str = "讀取中…";
pub(crate) const NO_MATCH: &str = "找不到符合的詞。";
const REMOVE_FAILED: &str = "沒有移除，請再試一次。";
const REMOVE_UNAVAILABLE: &str = "沒有移除，自訂詞的檔案現在不能用。";
const REMOVE_CHANGED: &str = "清單剛剛變了，已重新讀取，請再按一次。";
const CLEARED: &str = "已清除自訂詞。";
const CLEAR_FAILED: &str = "自訂詞清除失敗。可能有其他登入工作階段正在使用，或本機檔案無法存取。";
const CLEAR_UNSURE: &str = "不確定有沒有清掉，請再試一次。";
const DELETED: &str = "已刪除。";
const DELETED_OLDER: &str = "已刪除更早的那份。後來壞掉的那份也改名留著，自訂詞可以用了。";
const DELETE_FAILED: &str = "沒有刪掉，請再試一次。";
const DELETE_UNAVAILABLE: &str = "沒有刪掉，自訂詞的檔案現在不能用。";
const DELETE_CHANGED: &str = "清單剛剛變了，已重新讀取，請再確認一次。";
const DELETE_UNSURE: &str = "不確定有沒有刪掉，已重新讀取清單。";
const STILL_UNAVAILABLE: &str = "還是不能用。";

// ---- and about words that are added here (docs/spec/windows-tip.md §7) ----

const TYPE_BOTH: &str = "請輸入詞和它的注音。";
const TYPED_TOO_LONG: &str = "詞或注音太長。";
const ADD_UNSURE: &str = "不確定有沒有加入，已重新讀取清單。";
const NOTHING_NEW: &str = "沒有新的詞可以加入。";
const NO_WORDS_IN_FILE: &str = "檔案裡沒有詞。";
const FILE_NO_ANSWER: &str = "輸入法沒有回應，請再試一次。";
const FILE_NOT_RUNNING: &str = "請先切換到善解輸入法，再回到這裡。";

// ---- asking the input method, away from the window's thread ----

/// Why there is no answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    NotRunning,
    /// It runs, but there was no connection, no answer in time, or one that cannot be read.
    NoAnswer,
}

/// The input method, for one job.
pub(crate) trait Host {
    fn ask(&mut self, m: &ClientMsg) -> Result<Zeroed<ServerMsg>, Missing>;
    /// The file the user picked; the input method has nothing to do with it.
    fn read_file(&mut self, path: &[u16]) -> Result<Zeroed<Vec<u8>>, FileError>;
    /// Deletes the files of the words without it. Only for when it is not running.
    fn clear_files(&mut self) -> bool;
}

type Answer = Result<Zeroed<UserWords>, Missing>;

/// 5,000 words, the most there can be, are 20 pages.
const PAGES: usize = 20;
/// A list that changed between two pages is read again from its beginning; this many times in all.
const TRIES: usize = 3;

fn page(host: &mut impl Host, offset: usize, limit: u16) -> Answer {
    let offset = u32::try_from(offset).map_err(|_| Missing::NoAnswer)?;
    match &mut *host.ask(&ClientMsg::ListUserWords { offset, limit })? {
        ServerMsg::UserWords(u) => Ok(Zeroed::new(std::mem::take(u))),
        _ => Err(Missing::NoAnswer),
    }
}

/// The whole list, all of one version.
fn list(host: &mut impl Host) -> Answer {
    for _ in 0..TRIES {
        let mut all = page(host, 0, PAGE_MAX)?;
        for pages in 1.. {
            let (have, total) = (all.items.len(), all.status.total as usize);
            if have == total {
                return Ok(all);
            }
            let mut next = if pages < PAGES { page(host, have, PAGE_MAX)? } else { return Err(Missing::NoAnswer) };
            if next.status.version != all.status.version {
                break;
            }
            if next.items.is_empty() {
                return Err(Missing::NoAnswer);
            }
            all.status = next.status; // why the file cannot be used changes without the version
            all.items.append(&mut next.items); // moves the words, not their text
        }
    }
    Err(Missing::NoAnswer)
}

/// What a file has in it. Shared by the page and the job that looks at it: zeroed when the last of them lets go of it.
type File = Arc<Zeroed<Vec<u8>>>;

enum Ask {
    /// How many there are and how the file is, without any word.
    Status,
    List,
    Remove { version: u64, index: u32 },
    Discard { version: u64, what: u8 },
    Clear,
    /// Adds the one word of this row.
    Add(Zeroed<Vec<u8>>),
    /// What adding the file at this path would do.
    LookInto(Zeroed<Vec<u16>>, How),
    /// The same for one that was read already.
    LookAgain(File, How),
    Import(File, How),
}

/// How a file is read: `ImportUserWords::format` and `col_order`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct How {
    format: u8,
    col_order: u8,
}

/// Something to ask for; it may take seconds.
pub(crate) struct Job {
    number: u64,
    ask: Ask,
    may_list: bool,
}

/// What came of a job.
pub(crate) struct Reply {
    number: u64,
    /// Of a change; `None`: there was no answer, and nobody knows whether it was made.
    code: Option<u8>,
    /// Of words that were to be added; `None` as for `code`.
    added: Option<ImportUserWordsResult>,
    /// Of a look at a file.
    look: Option<Look>,
    list: Answer,
}

/// What a look at a file came to.
struct Look {
    file: Option<File>,
    found: Result<ImportUserWordsResult, &'static str>,
}

fn import(host: &mut impl Host, file: &[u8], how: How, dry_run: bool) -> Result<ImportUserWordsResult, Missing> {
    let m = ClientMsg::ImportUserWords { format: how.format, col_order: how.col_order, dry_run, data: Zeroed::new(file.to_vec()) };
    match &mut *host.ask(&m)? {
        ServerMsg::ImportUserWordsResult(r) => Ok(std::mem::take(r)),
        _ => Err(Missing::NoAnswer),
    }
}

fn look(host: &mut impl Host, file: File, how: How) -> Look {
    let found = match import(host, &file, how, true) {
        Ok(r) => import_failure(r.code).map_or(Ok(r), Err),
        Err(Missing::NotRunning) => Err(FILE_NOT_RUNNING),
        Err(Missing::NoAnswer) => Err(FILE_NO_ANSWER),
    };
    Look { file: Some(file), found }
}

impl Job {
    pub(crate) fn run(&self, host: &mut impl Host) -> Reply {
        let none = self.unanswered();
        // Not in a program whose memory can end up in a crash report. The page offers none of them there (`Model::can_add`).
        if !self.may_list && matches!(self.ask, Ask::Add(_) | Ask::LookInto(..) | Ask::LookAgain(..) | Ask::Import(..)) {
            return none;
        }
        match &self.ask {
            Ask::LookInto(path, how) => {
                let look = match host.read_file(path) {
                    Ok(file) => look(host, Arc::new(file), *how),
                    Err(e) => Look { file: None, found: Err(e.message()) },
                };
                return Reply { look: Some(look), ..none };
            }
            Ask::LookAgain(file, how) => return Reply { look: Some(look(host, file.clone(), *how)), ..none },
            Ask::Add(row) => {
                let added = import(host, row, How { format: IMPORT_FORMAT_TSV, col_order: IMPORT_COLS_READING_WORD }, false).ok();
                return Reply { added, list: list(host), ..none };
            }
            Ask::Import(file, how) => {
                let added = import(host, file, *how, false).ok();
                return Reply { added, list: list(host), ..none };
            }
            _ => {}
        }
        let change = match self.ask {
            Ask::Remove { version, index } => Some(ClientMsg::RemoveUserWord { version, index }),
            Ask::Discard { version, what } => Some(ClientMsg::DiscardUnreadable { version, what }),
            Ask::Clear => Some(ClientMsg::ClearUserWords),
            _ => None,
        };
        let code = change.and_then(|m| match host.ask(&m) {
            Ok(r) => match *r {
                ServerMsg::UserWordsDone { code } => Some(code),
                _ => None,
            },
            Err(Missing::NotRunning) if matches!(self.ask, Ask::Clear) => Some(if host.clear_files() { DONE } else { FAILED }),
            Err(_) => None,
        });
        // No word may come into a program whose memory can end up in a crash report.
        let words = self.may_list && !matches!(self.ask, Ask::Status);
        Reply { code, list: if words { list(host) } else { page(host, 0, 0) }, ..none }
    }

    /// The reply of a job that could not be run.
    pub(crate) fn unanswered(&self) -> Reply {
        Reply { number: self.number, code: None, added: None, look: None, list: Err(Missing::NoAnswer) }
    }
}

// ---- the window's side ----

/// A word whose removal was asked for: the word itself, not its place, which every change moves.
struct Word {
    reading: Zeroed<Vec<u16>>,
    word: Zeroed<Vec<u16>>,
}

impl Word {
    /// Unit by unit: two spellings of a character that look the same are two words.
    fn place(&self, list: &UserWords) -> Option<usize> {
        list.items.iter().position(|i| i.reading == *self.reading && i.word == *self.word)
    }
}

/// The list on the page.
enum Page {
    Loading,
    List(Zeroed<UserWords>),
    Missing(Missing),
}

/// What a reply is for.
#[derive(Clone, Copy)]
enum Then {
    /// The count of the first level.
    Count,
    /// Whether the list is still the one that is shown.
    Check,
    List,
    /// The first of `queue`; `again` that this is the second time.
    Remove { again: bool },
    Delete(Asked),
    ReadFileAgain,
    Clear,
    /// The word that was typed in.
    Add,
    /// What is in the file; nothing has changed.
    Look,
    Import,
}

/// A file that is looked at before it is added.
struct Importing {
    /// `None` until it is read, or when it cannot be.
    file: Option<File>,
    how: How,
    /// `None` while it is looked at.
    found: Option<Result<ImportUserWordsResult, &'static str>>,
}

/// The dialog over the page while there is a file.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct ImportState {
    pub open: bool,
    pub looking: bool,
    /// How it is read can be chosen.
    pub has_file: bool,
    pub can_confirm: bool,
}

struct Out {
    number: u64,
    then: Then,
}

/// What is asked before it is done.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Clear,
    Lines,
    Corrupt,
    /// The older of two broken files.
    Older,
}

/// A question, with what the list said when it was asked: an answer is about that list, whatever has come in since.
pub(crate) struct Confirm {
    asked: Asked,
    status: Status,
}

impl Confirm {
    pub(crate) fn title(&self) -> Cow<'static, str> {
        match self.asked {
            Asked::Clear => "要清除自訂詞嗎？".into(),
            Asked::Lines => format!("要刪除沒有使用的 {} 行嗎？", self.status.unreadable).into(),
            Asked::Corrupt => "要刪除壞掉的舊檔案嗎？".into(),
            Asked::Older => "要刪除更早壞掉的那份嗎？".into(),
        }
    }

    pub(crate) fn body(&self) -> &'static str {
        match self.asked {
            Asked::Clear if self.status.reason == REASON_NEWER => {
                "這份是較新版本的善解存的。會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。"
            }
            Asked::Clear => "會刪除這個帳號的全部自訂詞，無法復原。選字記憶會留著。",
            Asked::Lines => "它們可能是較新版本的善解寫的，也可能是超過 5,000 個上限的詞。刪除後無法復原。",
            Asked::Corrupt | Asked::Older => "裡面可能還有以前加的詞，刪除後無法復原。",
        }
    }

    pub(crate) fn button(&self) -> &'static str {
        if self.asked == Asked::Clear { "清除" } else { "刪除" }
    }
}

/// Where the keyboard goes after a removal took the button it was on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    /// The button of this row.
    Row(u64),
    Search,
}

/// One step from the rows that are drawn to those that should be, in the layout of `SjUserWordsEdit`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    pub what: u32,
    pub at: u32,
    pub row: u64,
}

pub(crate) const EDIT_CLEAR: u32 = 0;
pub(crate) const EDIT_REMOVE: u32 = 1;
pub(crate) const EDIT_INSERT: u32 = 2;
/// More steps than this and the rows are drawn anew, which is quicker; the list then starts at its top.
const EDITS_MAX: usize = 64;

/// Which clicks of the buttons in the list are the user's wish. A removal moves the next word up under the pointer and takes the keyboard to it, so the
/// second click of a double click, or a key that is held down, would remove that one too. The second click on 管理… may even find a word where that button
/// was. So the presses of the whole window count.
struct Presses {
    /// How long the two clicks of a double click are apart at most, in µs.
    double_us: u64,
    /// The last press of a pointer: µs, and where.
    last: Option<(u64, f64, f64)>,
    /// The press that no click has come of yet.
    now: Option<Press>,
    /// When it ended. Its click comes with the end of it.
    ended: Option<Instant>,
}

/// A click this long after the end of the last press is not of that press: a screen reader made it. Far more than a click takes to arrive; not measured.
const CLICK_COMES_WITHIN: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
enum Press {
    Pointer { again: bool },
    /// On the button of `row`.
    Key { row: u64, again: bool },
}

/// Two presses this close to each other (in the window's units) are at one place. A hand that taps twice moves less, and the buttons of two rows are 40 or
/// more apart.
const SAME_PLACE: f64 = 16.0;

impl Presses {
    fn pointer(&mut self, at_us: u64, x: f64, y: f64) {
        let again = self.last.is_some_and(|(t, x0, y0)| at_us.saturating_sub(t) <= self.double_us && (x - x0).abs() <= SAME_PLACE && (y - y0).abs() <= SAME_PLACE);
        self.last = Some((at_us, x, y));
        (self.now, self.ended) = (Some(Press::Pointer { again }), None);
    }

    fn key(&mut self, row: u64, repeat: bool) {
        // A key that repeats on the button it went down on is still that one press.
        if !(repeat && matches!(self.now, Some(Press::Key { row: r, .. }) if r == row)) {
            self.now = Some(Press::Key { row, again: repeat });
        }
        self.ended = None;
    }

    fn end(&mut self, at: Instant) {
        self.ended.get_or_insert(at);
    }

    /// Whether the click that has come on `row` at `at` counts. One without a press comes from a screen reader, and does.
    fn click(&mut self, row: u64, at: Instant) -> bool {
        let over = self.ended.take().is_some_and(|e| at.saturating_duration_since(e) >= CLICK_COMES_WITHIN);
        match self.now.take().filter(|_| !over) {
            None => true,
            Some(Press::Pointer { again }) => !again,
            Some(Press::Key { row: r, again }) => r == row && !again,
        }
    }
}

pub(crate) struct Model {
    /// Whether words may be shown: this program was left out of the crash reports of Windows.
    may_list: bool,
    /// The last answer; the first level shows it. `None` before the first one.
    seen: Option<Seen>,

    // From here on, of the page behind 管理…; nothing of it is kept when it is left.
    open: bool,
    page: Page,
    /// For each word of `page` a number that it keeps from list to list, so that a row and its button go on belonging to it.
    rows: Vec<u64>,
    last_row: u64,
    search: Zeroed<Vec<u16>>,
    /// The places in `page` that the search leaves, in order.
    shown: Vec<usize>,
    /// The rows as the window has them.
    drawn: Vec<u64>,
    /// The removals asked for, in that order; the first one is being made.
    queue: VecDeque<Word>,
    /// Words whose removal was given up with no list to tell what became of them. The next list tells.
    given_up: Vec<Word>,
    presses: Presses,
    confirm: Option<Confirm>,
    /// When the last one was answered. Its dialog lies over the list, and the presses on it are not told.
    answered: Option<Instant>,
    /// The file the user picked, until it is added or not.
    importing: Option<Importing>,
    /// The word that was typed in is in the list, and the window has not cleared its two boxes yet.
    added: bool,
    /// What came of the last change.
    message: Option<Cow<'static, str>>,
    /// Whether `message` reports an error or validation failure (for semantic UI styling; distinct from `unread`).
    message_is_error: bool,
    /// The last change did not work, or nobody knows: the page is not left over it unread.
    unread: bool,
    /// The user wants to leave the page, but something is still to be sent or answered.
    leaving: bool,
    /// The window came to the front while something was out: the list may have changed after it was read.
    recheck: bool,
    focus: Option<Focus>,
    /// Where the last of `queue` is in the list, or once it is gone, the word that came after it.
    last_at: usize,

    /// The job whose reply is awaited.
    out: Option<Out>,
    last_number: u64,
    /// The same job, until the window has taken it.
    job: Option<Job>,
}

impl Model {
    /// `double_click`: the double click time of the system, in ms.
    pub(crate) fn new(may_list: bool, double_click: u32) -> Model {
        Model {
            may_list,
            seen: None,
            open: false,
            page: Page::Loading,
            rows: Vec::new(),
            last_row: 0,
            search: Zeroed::new(Vec::new()),
            shown: Vec::new(),
            drawn: Vec::new(),
            queue: VecDeque::new(),
            given_up: Vec::new(),
            presses: Presses { double_us: u64::from(double_click) * 1000, last: None, now: None, ended: None },
            confirm: None,
            answered: None,
            importing: None,
            added: false,
            message: None,
            message_is_error: false,
            unread: false,
            leaving: false,
            recheck: false,
            focus: None,
            last_at: 0,
            out: None,
            last_number: 0,
            job: None,
        }
    }

    // ---- what is shown ----

    /// Beside the name on the first level.
    pub(crate) fn summary(&self) -> Cow<'static, str> {
        self.seen.map_or(LOADING.into(), |s| View::of(&s, self.may_list).summary)
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// `None` until the first list is here.
    pub(crate) fn view(&self) -> Option<View> {
        let seen = match &self.page {
            _ if !self.open => return None,
            Page::Loading => return None,
            Page::List(l) => Seen::Status(l.status),
            Page::Missing(why) => missing(*why),
        };
        Some(View::of(&seen, self.may_list))
    }

    /// Whether there is a list, or will be: the search goes with it.
    pub(crate) fn has_list(&self) -> bool {
        self.open && self.may_list && !matches!(self.page, Page::Missing(_))
    }

    /// In place of the rows, when there are none. `settings` are those of now: an empty list says how to add a word with them.
    pub(crate) fn placeholder(&self, settings: impl FnOnce() -> Settings) -> Option<&'static str> {
        match &self.page {
            _ if !self.open => None,
            Page::Loading => Some(LOADING),
            Page::List(l) if l.items.is_empty() => self.view()?.empty.map(|t| if t == NO_WORDS { no_words_yet(&settings()) } else { t }),
            Page::List(_) => self.shown.is_empty().then_some(NO_MATCH),
            Page::Missing(_) => None,
        }
    }

    pub(crate) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Whether the current message reports an error or validation failure (for semantic UI styling).
    pub(crate) fn message_is_error(&self) -> bool {
        self.message.is_some() && self.message_is_error
    }

    /// Whether a word can be typed in, or a file picked.
    pub(crate) fn can_add(&self) -> bool {
        self.may_list && self.importing.is_none() && self.can_change() && self.file_is_ready()
    }

    pub(crate) fn import_state(&self) -> ImportState {
        let Some(i) = &self.importing else { return ImportState::default() };
        ImportState {
            open: true,
            looking: i.found.is_none(),
            has_file: i.file.is_some(),
            can_confirm: self.can_change() && self.file_is_ready() && matches!(&i.found, Some(Ok(r)) if r.can_apply()),
        }
    }

    /// The numbers of the file, or why there are none.
    pub(crate) fn import_summary(&self) -> Option<Cow<'static, str>> {
        Some(match &self.importing.as_ref()?.found {
            None => LOADING.into(),
            Some(Err(why)) => (*why).into(),
            Some(Ok(r)) => format!("新增 {}　重複 {}　無效 {}　超出上限 {}", r.valid_new, r.duplicate, r.invalid, r.over_cap).into(),
        })
    }

    /// Why a file that could be read cannot be added.
    pub(crate) fn import_note(&self) -> Option<Cow<'static, str>> {
        let r = self.found()?;
        match () {
            () if r.over_cap != 0 => Some(format!("自訂詞最多 5,000 個，還差 {} 個位置，所以不會加入任何一個。請先移除幾個，或把檔案分小一點。", r.over_cap).into()),
            () if r.is_empty() => Some(NO_WORDS_IN_FILE.into()),
            () if r.valid_new == 0 => Some(NOTHING_NEW.into()),
            () => None,
        }
    }

    /// A row that is not taken: its number and why, never what it says.
    pub(crate) fn import_row(&self, i: usize) -> Option<String> {
        self.found()?.errors.get(i).map(|(line, reason)| format!("第 {line} 行：{}", row_reason(*reason)))
    }

    /// That there are more of them than are named.
    pub(crate) fn import_more(&self) -> Option<String> {
        let r = self.found()?;
        let more = (r.invalid as usize).checked_sub(r.errors.len()).filter(|n| *n != 0)?;
        Some(format!("另外還有 {more} 行也無效，沒有列出。"))
    }

    fn found(&self) -> Option<&ImportUserWordsResult> {
        self.importing.as_ref()?.found.as_ref()?.as_ref().ok()
    }

    pub(crate) fn confirm(&self) -> Option<&Confirm> {
        self.confirm.as_ref()
    }

    /// Clearing and deleting wait for the removals, and for each other.
    pub(crate) fn can_change(&self) -> bool {
        self.open && self.queue.is_empty() && !self.is_changing()
    }

    pub(crate) fn can_clear(&self) -> bool {
        self.can_change() && self.view().is_some_and(|v| v.can_clear)
    }

    /// The reading and the word of a row, and whether its removal was not finished.
    pub(crate) fn row(&self, row: u64) -> Option<(&[u16], &[u16], bool)> {
        let Page::List(l) = &self.page else { return None };
        let w = l.items.get(self.rows.iter().position(|r| *r == row)?)?;
        Some((&w.reading, &w.word, w.unfinished))
    }

    pub(crate) fn can_remove(&self, row: u64) -> bool {
        self.file_is_ready() && self.row(row).is_some_and(|(reading, word, _)| !self.queue.iter().any(|q| *q.reading == reading && *q.word == word))
    }

    /// The core removes a word only while the file can be used.
    fn file_is_ready(&self) -> bool {
        self.view().is_some_and(|v| v.can_remove)
    }

    fn is_changing(&self) -> bool {
        self.out.as_ref().is_some_and(|o| !matches!(o.then, Then::Count | Then::Check | Then::List | Then::Look))
    }

    /// The steps from the rows the window has to those it should have; it makes all of them.
    pub(crate) fn edits(&mut self) -> Vec<Edit> {
        let want: Vec<u64> = self.shown.iter().map(|i| self.rows[*i]).collect();
        let at: HashMap<u64, usize> = want.iter().enumerate().map(|(i, r)| (*r, i)).collect();
        let (mut out, mut kept, mut last) = (Vec::new(), vec![false; want.len()], None);
        for (i, r) in self.drawn.iter().enumerate() {
            match at.get(r) {
                // Those that keep their order stay where they are.
                Some(&n) if last.is_none_or(|l| n > l) => (kept[n], last) = (true, Some(n)),
                _ => out.push(Edit { what: EDIT_REMOVE, at: i as u32, row: *r }),
            }
        }
        out.reverse(); // from the end, so that the places before stay right
        out.extend(kept.iter().enumerate().filter(|(_, k)| !**k).map(|(i, _)| Edit { what: EDIT_INSERT, at: i as u32, row: want[i] }));
        if out.len() > EDITS_MAX {
            out.clear();
            out.push(Edit { what: EDIT_CLEAR, at: 0, row: 0 });
            out.extend(want.iter().enumerate().map(|(i, r)| Edit { what: EDIT_INSERT, at: i as u32, row: *r }));
        }
        self.drawn = want;
        out
    }

    pub(crate) fn take_focus(&mut self) -> Option<Focus> {
        self.focus.take()
    }

    // ---- what the user does ----

    /// The page 選字記憶 is shown, or came to the front.
    pub(crate) fn count(&mut self) {
        if !self.open {
            self.start(Ask::Status, Then::Count);
        }
    }

    pub(crate) fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.start(Ask::List, Then::List);
        }
    }

    /// The window came to the front: the words may have been changed from elsewhere.
    pub(crate) fn foreground(&mut self) {
        if self.out.is_some() {
            self.recheck = self.open;
        } else if self.open {
            self.check();
        }
    }

    fn check(&mut self) {
        self.recheck = false;
        match self.page {
            Page::List(_) => self.start(Ask::Status, Then::Check),
            _ => self.start(Ask::List, Then::List),
        }
    }

    /// The user wants to leave the page: whether it is left now. If not, what was asked for is finished first: a removal that waits would never be sent, and
    /// nobody would read that a clearing failed. `is_open` then says when it is left; it is not if something did not work.
    pub(crate) fn leave(&mut self) -> bool {
        // With nothing out no answer will come, whatever still waits: only after a panic, and then the window must still close.
        if self.can_change() || self.out.is_none() {
            self.close();
        } else {
            self.leaving = self.open;
        }
        !self.open
    }

    fn close(&mut self) {
        let presses = Presses { now: None, ended: None, ..self.presses };
        *self = Model { seen: self.seen, last_row: self.last_row, last_number: self.last_number, presses, ..Model::new(self.may_list, 0) };
    }

    pub(crate) fn search(&mut self, text: &[u16]) {
        if self.open {
            self.search = Zeroed::new(text.to_vec());
            self.filter();
        }
    }

    /// A pointer went down somewhere in the window, whether this page is open or not.
    pub(crate) fn pointer_down(&mut self, at_us: u64, x: f64, y: f64) {
        self.presses.pointer(at_us, x, y);
        // The second half of a double click on the button of the dialog lands on whatever is under it.
        let double = Duration::from_micros(self.presses.double_us);
        if self.confirm.is_some() || self.answered.is_some_and(|t| t.elapsed() < double) {
            self.presses.now = Some(Press::Pointer { again: true });
        }
    }

    /// Space or Enter went down on the button of a row, or repeats.
    pub(crate) fn key_down(&mut self, row: u64, repeat: bool) {
        self.presses.key(row, repeat);
    }

    /// A pointer or a key went up somewhere in the window.
    pub(crate) fn press_ended(&mut self) {
        self.presses.end(Instant::now());
    }

    /// Whether the page waits for something to be over before it is left.
    pub(crate) fn is_leaving(&self) -> bool {
        self.leaving
    }

    /// The button of a row was clicked: whether its word is going to be removed.
    pub(crate) fn remove(&mut self, row: u64) -> bool {
        if !self.presses.click(row, Instant::now()) || !self.can_remove(row) {
            return false;
        }
        let Some((reading, word, _)) = self.row(row) else { return false };
        let word = Word { reading: Zeroed::new(reading.to_vec()), word: Zeroed::new(word.to_vec()) };
        if !self.leaving {
            self.unsay(); // or the page could go before the user has read what did not work
        }
        self.last_at = self.place(&word).unwrap_or(0);
        self.queue.push_back(word);
        self.advance();
        true
    }

    /// The button of a notice was clicked.
    pub(crate) fn press(&mut self, b: Button) {
        let there = self.view().is_some_and(|v| v.notices.iter().any(|n| n.button == Some(b)));
        if !there || !self.can_change() {
            return;
        }
        match b {
            Button::ListAgain => {
                self.unsay();
                self.page = Page::Loading;
                self.start(Ask::List, Then::List);
            }
            Button::ReadFileAgain => {
                self.unsay();
                self.start(Ask::Discard { version: 0, what: DISCARD_LINES }, Then::ReadFileAgain);
            }
            Button::DiscardLines => self.ask_first(Asked::Lines),
            Button::DiscardCorrupt => self.ask_first(Asked::Corrupt),
            Button::DiscardOlder => self.ask_first(Asked::Older),
        }
    }

    /// 清除自訂詞… was clicked.
    pub(crate) fn clear(&mut self) {
        if self.can_clear() {
            self.ask_first(Asked::Clear);
        }
    }

    fn ask_first(&mut self, asked: Asked) {
        self.confirm = Some(Confirm { asked, status: self.status().unwrap_or_default() });
    }

    /// The answer to `confirm`.
    pub(crate) fn answer(&mut self, yes: bool) {
        let Some(c) = self.confirm.take() else { return };
        self.answered = Some(Instant::now());
        if !yes || !self.can_change() {
            return;
        }
        self.unsay();
        match c.asked {
            Asked::Clear => self.start(Ask::Clear, Then::Clear),
            Asked::Lines => self.start(Ask::Discard { version: c.status.version, what: DISCARD_LINES }, Then::Delete(c.asked)),
            Asked::Corrupt | Asked::Older => self.start(Ask::Discard { version: c.status.version, what: DISCARD_CORRUPT }, Then::Delete(c.asked)),
        }
    }

    /// 加入 was clicked, or Enter pressed, with these two in the boxes. The core says whether they are a word; only what would not be one row is looked at here.
    pub(crate) fn add(&mut self, word: &[u16], reading: &[u16]) {
        if !self.can_add() {
            return;
        }
        self.unsay();
        match row_of(word, reading) {
            Ok(row) => self.start(Ask::Add(row), Then::Add),
            Err(why) => self.tell_error(why),
        }
    }

    /// Whether the window should clear the two boxes now: once, after their word was added.
    pub(crate) fn take_added(&mut self) -> bool {
        std::mem::take(&mut self.added)
    }

    /// A file was picked. Whether it is going to be looked at.
    pub(crate) fn import_file(&mut self, path: &[u16]) -> bool {
        if !self.can_add() {
            return false;
        }
        self.unsay();
        let how = How { format: IMPORT_FORMAT_AUTO, col_order: IMPORT_COLS_AUTO };
        self.importing = Some(Importing { file: None, how, found: None });
        self.start_look(Ask::LookInto(Zeroed::new(path.to_vec()), how));
        true
    }

    /// How the file is to be read was chosen: it is looked at again.
    pub(crate) fn import_how(&mut self, format: u8, col_order: u8) {
        let how = How { format, col_order };
        let known = format <= IMPORT_FORMAT_CSV && col_order <= IMPORT_COLS_WORD_READING;
        let Some(i) = self.importing.as_mut().filter(|i| known && i.how != how) else { return };
        let Some(file) = i.file.clone() else { return };
        (i.how, i.found) = (how, None);
        self.start_look(Ask::LookAgain(file, how));
    }

    /// 確認匯入. Whether it is going to be added; the dialog is over then, and the page keeps nothing of the file.
    pub(crate) fn import_confirm(&mut self) -> bool {
        if !self.import_state().can_confirm {
            return false;
        }
        let Some(Importing { file: Some(file), how, .. }) = self.importing.take() else { return false };
        self.start(Ask::Import(file, how), Then::Import);
        true
    }

    /// The dialog was closed. A job that is looking at the file still has it until it is over, which takes seconds at most.
    pub(crate) fn import_cancel(&mut self) {
        self.importing = None;
        if self.out.take_if(|o| matches!(o.then, Then::Look)).is_some() {
            self.job = None;
            self.advance();
        }
    }

    // ---- jobs ----

    /// A look changes nothing, so no list comes with it: one that was being read is asked for again afterwards.
    fn start_look(&mut self, ask: Ask) {
        self.recheck |= self.out.as_ref().is_some_and(|o| !matches!(o.then, Then::Look));
        self.start(ask, Then::Look);
    }

    /// Whatever only read something is given up for it.
    fn start(&mut self, ask: Ask, then: Then) {
        self.last_number += 1;
        self.out = Some(Out { number: self.last_number, then });
        self.job = Some(Job { number: self.last_number, ask, may_list: self.may_list });
    }

    /// The job to run now, once.
    pub(crate) fn take_job(&mut self) -> Option<Job> {
        self.job.take()
    }

    pub(crate) fn take(&mut self, r: Reply) {
        let Some(out) = self.out.take_if(|o| o.number == r.number) else { return };
        match out.then {
            Then::Count => self.seen = Some(seen(&r.list)),
            Then::Check => match &r.list {
                Ok(now) if self.status() == Some(now.status) => {}
                Ok(_) => self.start(Ask::List, Then::List),
                Err(_) => self.fetched(r.list),
            },
            Then::List => self.fetched(r.list),
            Then::Look => {
                if let Some(i) = &mut self.importing {
                    let look = r.look.unwrap_or(Look { file: None, found: Err(FILE_NO_ANSWER) });
                    // One that was read is kept, whatever became of a later look.
                    i.file = look.file.or(i.file.take());
                    i.found = Some(look.found);
                }
            }
            Then::Add => {
                self.fetched(r.list);
                self.added_word(r.added);
            }
            Then::Import => {
                self.fetched(r.list);
                self.added_file(r.added);
            }
            change => {
                self.fetched(r.list);
                self.changed(change, r.code);
            }
        }
        self.advance();
    }

    fn status(&self) -> Option<Status> {
        match &self.page {
            Page::List(l) => Some(l.status),
            _ => None,
        }
    }

    fn fetched(&mut self, new: Answer) {
        self.seen = Some(seen(&new));
        let old = std::mem::replace(&mut self.page, new.map_or_else(Page::Missing, Page::List));
        let mut known = HashMap::new();
        if let Page::List(l) = &old {
            known.extend(l.items.iter().zip(&self.rows).map(|(w, r)| ((w.unfinished, &w.reading, &w.word), *r)));
        }
        self.rows.clear();
        if let Page::List(l) = &self.page {
            // A row that says something else is another row.
            self.rows.extend(l.items.iter().map(|w| {
                known.remove(&(w.unfinished, &w.reading, &w.word)).unwrap_or_else(|| {
                    self.last_row += 1;
                    self.last_row
                })
            }));
            // By the word, not by the row: one whose removal failed is marked now, and has another row.
            if let Page::List(old) = &old {
                let mut from = old.items.iter().skip(self.last_at);
                self.last_at = from.find_map(|w| l.items.iter().position(|i| i.reading == w.reading && i.word == w.word)).unwrap_or(l.items.len());
            }
            let given_up = std::mem::take(&mut self.given_up);
            let still = given_up.iter().any(|w| w.place(l).is_some());
            // Only a file that can be used tells by its list that a word is gone.
            if !given_up.is_empty() && !self.file_is_ready() {
                self.say(REMOVE_UNAVAILABLE);
            } else if still {
                self.say(REMOVE_FAILED);
            }
        }
        self.filter();
    }

    fn filter(&mut self) {
        self.shown.clear();
        if let Page::List(l) = &self.page {
            let has = |s: &[u16]| self.search.is_empty() || s.windows(self.search.len()).any(|p| p == &self.search[..]);
            self.shown.extend(l.items.iter().enumerate().filter(|(_, w)| has(&w.word) || has(&w.reading)).map(|(i, _)| i));
        }
    }

    /// A change is over and the list after it is here, or did not come. `code` is `None` when nobody knows whether it was made.
    fn changed(&mut self, what: Then, code: Option<u8>) {
        let status = self.status();
        let ready = status.is_some_and(|s| s.state == STATE_READY);
        match what {
            Then::Count | Then::Check | Then::List | Then::Look | Then::Add | Then::Import => {}
            Then::Remove { again } => self.removed(again, code),
            Then::Delete(asked) => match code {
                // The later broken file took the name of the older one: said, or it looks as if nothing was deleted. Only if the words can be used now.
                Some(DONE) => self.tell(if asked == Asked::Older && ready { DELETED_OLDER } else { DELETED }),
                Some(FAILED) => self.say(DELETE_FAILED),
                Some(UNAVAILABLE) => self.say(DELETE_UNAVAILABLE),
                // Both say that the list was read again. Not sent again here: the user agreed to what was there before.
                _ if status.is_none() => self.unread = true,
                Some(_) => self.say(DELETE_CHANGED),
                None => self.say(DELETE_UNSURE),
            },
            Then::ReadFileAgain => {
                if status.is_some() && !ready {
                    self.tell_error(STILL_UNAVAILABLE);
                }
            }
            Then::Clear => match code {
                Some(DONE) => self.tell(CLEARED),
                Some(_) => self.say(CLEAR_FAILED),
                // An empty list alone does not say that the files are gone.
                None if status.is_some_and(|s| ready && s.total == 0 && s.unreadable == 0 && !s.has_corrupt) => self.tell(CLEARED),
                None => self.say(CLEAR_UNSURE),
            },
        }
    }

    fn added_word(&mut self, r: Option<ImportUserWordsResult>) {
        match r {
            Some(r) if r.applied => {
                self.added = true;
                self.tell(added_one(&r));
            }
            Some(r) if r.duplicate != 0 => self.tell(added_one(&r)),
            Some(r) => self.say(added_one(&r)),
            None => self.unsure(),
        }
    }

    fn added_file(&mut self, r: Option<ImportUserWordsResult>) {
        match r {
            Some(r) if r.applied => self.tell(format!("已加入 {} 個詞。", r.valid_new)),
            Some(r) if r.code == IMPORT_DONE => self.tell(NOTHING_NEW),
            Some(r) => self.say(import_failure(r.code).unwrap_or_default()),
            None => self.unsure(),
        }
    }

    /// Nobody knows whether the words were added. Without a list the page says that instead.
    fn unsure(&mut self) {
        if self.status().is_some() {
            self.say(ADD_UNSURE);
        } else {
            self.unread = true;
        }
    }

    /// The removal of the first of `queue` is over.
    fn removed(&mut self, again: bool, code: Option<u8>) {
        let Some(word) = self.queue.pop_front() else { return };
        let (here, ready) = (self.status().is_some(), self.file_is_ready());
        let still = self.place(&word);
        match code {
            Some(DONE) => {}
            Some(FAILED) => self.say(REMOVE_FAILED),
            Some(UNAVAILABLE) => self.say(REMOVE_UNAVAILABLE),
            _ if !here => self.given_up.push(word),
            // Whether it is gone, the list says, but not that of a file that cannot be used: it may be empty for that reason.
            _ if !ready => self.say(REMOVE_UNAVAILABLE),
            _ if still.is_none() => {}
            Some(_) if !again => {
                self.queue.push_front(word);
                return self.send_first(true);
            }
            Some(_) => self.say(REMOVE_CHANGED),
            None => self.say(REMOVE_FAILED),
        }
        if self.queue.is_empty() && here {
            self.hand_on();
        }
    }

    /// The last of `queue` is done: the keyboard goes to the row after it.
    fn hand_on(&mut self) {
        let next = self.shown.iter().find(|i| **i >= self.last_at).or(self.shown.last());
        self.focus = Some(next.map_or(Focus::Search, |i| Focus::Row(self.rows[*i])));
    }

    fn place(&self, w: &Word) -> Option<usize> {
        match &self.page {
            Page::List(l) => w.place(l),
            _ => None,
        }
    }

    /// Sends the removal of the first of `queue`, by its place in the list as it is now. Nothing when it is not there.
    fn send_first(&mut self, again: bool) {
        let at = self.queue.front().and_then(|w| self.place(w));
        if let (Some(at), Some(s)) = (at, self.status()) {
            self.start(Ask::Remove { version: s.version, index: at as u32 }, Then::Remove { again });
        }
    }

    /// Once nothing is out: the next removal, or leaving, or one more look at the list.
    fn advance(&mut self) {
        while self.out.is_none() && !self.queue.is_empty() {
            if self.status().is_none() {
                // Not sent later: that would be a removal nobody expects any more.
                self.given_up.extend(self.queue.drain(..));
            } else if !self.file_is_ready() {
                self.queue.clear();
                self.say(REMOVE_UNAVAILABLE);
            } else {
                self.send_first(false);
                if self.out.is_none() {
                    self.queue.pop_front(); // it is gone already
                    if self.queue.is_empty() {
                        self.hand_on();
                    }
                }
            }
        }
        if self.out.is_some() {
            return;
        }
        if std::mem::take(&mut self.leaving) && !self.unread && self.given_up.is_empty() {
            self.close();
        } else if self.recheck {
            self.check();
        }
    }

    /// Says that something did not work.
    fn say(&mut self, text: impl Into<Cow<'static, str>>) {
        self.message = Some(text.into());
        self.message_is_error = true;
        self.unread = true;
    }

    /// Says what is no reason to stay on the page.
    fn tell(&mut self, text: impl Into<Cow<'static, str>>) {
        self.message = Some(text.into());
        self.message_is_error = false;
    }

    /// Says an error or validation failure that still does not block leaving the page.
    fn tell_error(&mut self, text: impl Into<Cow<'static, str>>) {
        self.message = Some(text.into());
        self.message_is_error = true;
    }

    fn unsay(&mut self) {
        self.message = None;
        self.message_is_error = false;
        self.unread = false;
    }
}

/// More than any word or its reading, in UTF-16 units.
const TYPED_MAX: usize = 256;

/// `s` without space at its ends, and with one space for any other: a line break or a tab in it would make another row, or another column, of it.
pub(crate) fn tidy(s: &[u16]) -> Zeroed<Vec<u16>> {
    let blank = |u: &u16| char::from_u32(u32::from(*u)).is_some_and(|c| c.is_whitespace() || c.is_control());
    let mut out = Zeroed::new(Vec::with_capacity(s.len()));
    for part in s.split(blank).filter(|p| !p.is_empty()) {
        if !out.is_empty() {
            out.push(u16::from(b' '));
        }
        out.extend_from_slice(part);
    }
    out
}

/// What was typed in as the one row of a file: the reading, a tab, the word.
fn row_of(word: &[u16], reading: &[u16]) -> Result<Zeroed<Vec<u8>>, &'static str> {
    if word.len() > TYPED_MAX || reading.len() > TYPED_MAX {
        return Err(TYPED_TOO_LONG);
    }
    let (word, reading) = (tidy(word), tidy(reading));
    let (Some(word), Some(reading)) = (utf8_of(&word), utf8_of(&reading)) else { return Err(TYPE_BOTH) };
    if word.is_empty() || reading.is_empty() {
        return Err(TYPE_BOTH);
    }
    let mut row = Zeroed::new(Vec::with_capacity(reading.len() + 1 + word.len()));
    row.extend_from_slice(&reading);
    row.push(b'\t');
    row.extend_from_slice(&word);
    Ok(row)
}

fn missing(why: Missing) -> Seen {
    match why {
        Missing::NotRunning => Seen::NotRunning,
        Missing::NoAnswer => Seen::NoAnswer,
    }
}

fn seen(a: &Answer) -> Seen {
    match a {
        Ok(l) => Seen::Status(l.status),
        Err(why) => missing(*why),
    }
}

#[cfg(test)]
#[path = "user_words_tests.rs"]
pub(crate) mod tests;
