//! The words the user added (docs/spec/user-words.md §6): what the messages about them carry, what the settings page says about them, and what is said
//! while a word is marked and added (docs/spec/keys-and-composition.md §4.1.7). Windows and Linux share the texts; they are those of the tables in the
//! spec, which the tests read.
//!
//! R2: the list and its size are text of the user, so nothing here derives `Debug`.

use std::borrow::Cow;

/// The most words in one `UserWords`, and the highest `ListUserWords::limit`.
pub const PAGE_MAX: u16 = 256;

/// `DiscardUnreadable::what`: the lines that are not used.
pub const DISCARD_LINES: u8 = 1;
/// `DiscardUnreadable::what`: the broken file that was set aside.
pub const DISCARD_CORRUPT: u8 = 2;

/// `UserWordsDone::code`, the numbers of the core (docs/spec/c-abi.md §4.1). `FAILED` also stands for every code of the core that is not here.
pub const DONE: u8 = 0;
pub const FAILED: u8 = 3;
/// The file cannot be used now; nothing was done.
pub const UNAVAILABLE: u8 = 7;
/// The list is not the one of that version any more; nothing was done.
pub const STALE: u8 = 8;

/// `Status::state`: this process has not opened the file.
pub const STATE_CLOSED: u8 = 0;
pub const STATE_READY: u8 = 1;
/// The file can be neither read nor written, `Status::reason` says why.
pub const STATE_UNAVAILABLE: u8 = 2;

/// `Status::reason`, as `ShanjieUserWords` of core/include/shanjie.h has it. Not a plain file, or a file with a second name.
pub const REASON_LINK: u8 = 1;
pub const REASON_OWNER: u8 = 2;
/// A later version wrote it.
pub const REASON_NEWER: u8 = 3;
/// Broken when it was opened, and an earlier broken one is still kept.
pub const REASON_BROKEN_TWICE: u8 = 4;
pub const REASON_IO: u8 = 5;
/// It broke while it was in use.
pub const REASON_BROKE: u8 = 6;

/// What holds for the whole list. The version changes with every change of the words, but not with the other fields: two lists are the same when all of
/// this is.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    /// 0: there is no list.
    pub version: u64,
    pub state: u8,
    /// 0 unless `state` is `STATE_UNAVAILABLE`.
    pub reason: u8,
    /// Words in the list; the file may have gone wrong after they were read.
    pub total: u32,
    /// Lines of the file that are kept and not used.
    pub unreadable: u32,
    /// Whether a broken file that was set aside is still there.
    pub has_corrupt: bool,
}

impl Status {
    /// Whether the state is one that is known, with a reason exactly when it needs one.
    pub(crate) fn known(&self) -> bool {
        self.state <= STATE_UNAVAILABLE && self.reason <= REASON_BROKE && (self.state == STATE_UNAVAILABLE) == (self.reason != 0)
    }
}

/// One word of the list.
#[derive(Clone, PartialEq)]
pub struct UserWord {
    /// Its removal failed part way: it is not used any more, and removing it again finishes the job.
    pub unfinished: bool,
    /// Its syllables with their tones, separated by one space.
    pub reading: Vec<u16>,
    pub word: Vec<u16>,
}

/// The answer to `ListUserWords`: a part of the list, the word added last first. Pages with the same version belong together.
#[derive(Clone, PartialEq, Default)]
pub struct UserWords {
    pub status: Status,
    pub items: Vec<UserWord>,
}

/// Eight syllables of four symbols (one is the tone), and the spaces between them.
pub const READING_MAX_UTF16: usize = 8 * 4 + 7;
/// Characters of a word.
const WORD_MIN: usize = 2;
const WORD_MAX: usize = 8;
pub const WORD_MAX_UTF16: usize = 2 * WORD_MAX;
/// The fewest bytes a word takes in a page: the flag, a reading of one unit, a word of `WORD_MIN`.
pub(crate) const WORD_ROOM_MIN: usize = 1 + (4 + 2) + (4 + 2 * WORD_MIN);

/// Nothing that breaks a line or is not seen. This is not the core's rule (Han characters and Zhuyin) and must never be narrower than it: one word that is
/// refused here takes the whole list with it.
fn plain(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// The number of characters of `s`, `None` when one of them is not `plain` or `s` is not UTF-16.
pub(crate) fn plain_chars(s: &[u16]) -> Option<usize> {
    char::decode_utf16(s.iter().copied()).try_fold(0, |n, c| c.is_ok_and(plain).then_some(n + 1))
}

pub(crate) fn reading_ok(s: &[u16]) -> bool {
    plain_chars(s).is_some_and(|n| n > 0)
}

pub(crate) fn word_ok(s: &[u16]) -> bool {
    plain_chars(s).is_some_and(|n| (WORD_MIN..=WORD_MAX).contains(&n))
}

// ---- adding words from the settings app (docs/spec/windows-tip.md §7) ----

/// The most bytes of `ImportUserWords::data`: the longest file the core reads.
pub const IMPORT_MAX_BYTES: usize = 1_048_576;

/// `ImportUserWords::format` (`SHANJIE_IMPORT_FORMAT_*` of core/include/shanjie.h).
pub const IMPORT_FORMAT_AUTO: u8 = 0;
pub const IMPORT_FORMAT_TSV: u8 = 1;
pub const IMPORT_FORMAT_CSV: u8 = 2;

/// `ImportUserWords::col_order` (`SHANJIE_IMPORT_COLS_*`).
pub const IMPORT_COLS_AUTO: u8 = 0;
pub const IMPORT_COLS_READING_WORD: u8 = 1;
pub const IMPORT_COLS_WORD_READING: u8 = 2;

/// `ImportUserWordsResult::code`, the numbers of the core (docs/spec/c-abi.md §4.1).
pub const IMPORT_DONE: u8 = 0;
/// Not UTF-8, or with a NUL.
pub const IMPORT_INVALID: u8 = 2;
/// The file could not be written.
pub const IMPORT_FAILED: u8 = 3;
/// Also for every code of the core that is not here.
pub const IMPORT_INTERNAL: u8 = 4;
/// Nothing may be learned now: someone is typing where it may not.
pub const IMPORT_NOT_NOW: u8 = 5;
pub const IMPORT_FULL: u8 = 6;
pub const IMPORT_UNAVAILABLE: u8 = 7;

/// Why a row is not taken (`SHANJIE_IMPORT_ERR_*`).
pub const ROW_TOO_LONG: u32 = 1;
pub const ROW_BAD_QUOTE: u32 = 2;
pub const ROW_COLUMNS: u32 = 3;
pub const ROW_BAD_WORD: u32 = 4;
pub const ROW_BAD_READING: u32 = 5;

/// The most rows an answer names.
pub const IMPORT_ERRORS_MAX: usize = 64;

/// The answer to `ImportUserWords`: numbers only, never what a row says. Without `IMPORT_DONE` everything else is 0.
#[derive(Clone, PartialEq, Default)]
pub struct ImportUserWordsResult {
    pub code: u8,
    /// Words that are not in the list yet.
    pub valid_new: u32,
    pub duplicate: u32,
    pub invalid: u32,
    /// How many of `valid_new` the list has no room for.
    pub over_cap: u32,
    /// Whether the list was changed.
    pub applied: bool,
    /// The first rows that are not taken: the number of the line, and `ROW_*`.
    pub errors: Vec<(u32, u32)>,
}

impl ImportUserWordsResult {
    /// An answer that says only why there is none.
    pub fn failed(code: u8) -> Self {
        Self { code, ..Self::default() }
    }

    /// Whether every number is one the core can give.
    pub(crate) fn known(&self) -> bool {
        match self.code {
            IMPORT_DONE => {
                self.over_cap <= self.valid_new
                    && self.errors.len() <= self.invalid as usize
                    && self.errors.iter().all(|&(line, reason)| line != 0 && (ROW_TOO_LONG..=ROW_BAD_READING).contains(&reason))
            }
            IMPORT_INVALID | IMPORT_FAILED | IMPORT_INTERNAL | IMPORT_NOT_NOW | IMPORT_FULL | IMPORT_UNAVAILABLE => *self == Self::failed(self.code),
            _ => false,
        }
    }

    /// Whether there was nothing in it: only empty lines, comments and a header.
    pub fn is_empty(&self) -> bool {
        self.code == IMPORT_DONE && self.valid_new == 0 && self.duplicate == 0 && self.invalid == 0
    }

    /// Whether the rows that are taken can be added now. All of them or none: the core does not cut a file short.
    pub fn can_apply(&self) -> bool {
        self.code == IMPORT_DONE && self.valid_new != 0 && self.over_cap == 0
    }
}

/// Why nothing was added; `None` for `IMPORT_DONE`, whose numbers say what happened.
pub const fn import_failure(code: u8) -> Option<&'static str> {
    Some(match code {
        IMPORT_DONE => return None,
        IMPORT_INVALID => "讀不懂這個檔案。請存成 UTF-8 編碼的 CSV 或 TSV 檔。",
        IMPORT_FAILED => "沒有存好，請檢查磁碟空間與資料夾權限，再試一次。",
        IMPORT_NOT_NOW => "現在不能加入自訂詞。請先把正在打的字送出或清掉，再試一次。",
        IMPORT_FULL => "自訂詞已滿，請先移除幾個。",
        IMPORT_UNAVAILABLE => "自訂詞現在無法使用。",
        _ => "沒有加入，請再試一次。",
    })
}

/// Why one row is not taken.
pub const fn row_reason(reason: u32) -> &'static str {
    match reason {
        ROW_TOO_LONG => "這一行太長",
        ROW_BAD_QUOTE => "引號不成對",
        ROW_COLUMNS => "要剛好有詞和注音兩欄",
        ROW_BAD_WORD => "詞要是 2 到 8 個中文字",
        ROW_BAD_READING => "注音和詞對不起來",
        _ => "讀不懂這一行",
    }
}

/// What is said after one word the user typed was sent as a row of its own.
pub fn added_one(r: &ImportUserWordsResult) -> &'static str {
    match r.code {
        IMPORT_DONE => {}
        // Not a file: it is what was typed that the core does not read.
        IMPORT_INVALID => return "請輸入詞和它的注音。",
        code => return import_failure(code).unwrap_or(""),
    }
    match r.errors.first() {
        _ if r.over_cap != 0 => "自訂詞已滿，請先移除幾個。",
        _ if r.applied => "已加入自訂詞。",
        _ if r.duplicate != 0 => "已經是自訂詞。",
        Some(&(_, ROW_BAD_WORD)) => "詞要是 2 到 8 個中文字。",
        Some(&(_, ROW_BAD_READING)) => "注音要和詞的每個字對上，每個音節用空格分開，並標上聲調。",
        Some(&(_, ROW_TOO_LONG)) => "詞或注音太長。",
        // A row of no words: a comment, or the name of a column.
        _ => "請輸入詞和它的注音。",
    }
}

// ---- marking a word in the composition (docs/spec/keys-and-composition.md §4.1.7) ----

/// `Out::user_word_result`, the numbers of the core (`SHANJIE_WORD_*` of core/include/shanjie.h).
pub const RESULT_ADDED: u8 = 1;
pub const RESULT_ALREADY: u8 = 2;
/// Not 2 to 8 Han characters.
pub const RESULT_INVALID: u8 = 3;
/// Nothing may be learned from this text.
pub const RESULT_NOT_HERE: u8 = 4;
/// The file could not be written. The host says it too, to an Enter on a mark that the core no longer had.
pub const RESULT_FAILED: u8 = 5;
pub const RESULT_FULL: u8 = 6;
pub const RESULT_UNAVAILABLE: u8 = 7;
pub const RESULT_MAX: u8 = RESULT_UNAVAILABLE;

/// What is said beside the composition while a part of it is marked: the highlight alone does not tell, since the word the cursor is in has one too.
pub const MARKING_HINT: &str = "Enter：加入自訂詞";

/// What is said once Enter was pressed on it. Never with the word itself.
pub const fn result_hint(result: u8) -> Option<&'static str> {
    Some(match result {
        RESULT_ADDED => "已加入自訂詞",
        RESULT_ALREADY => "已經是自訂詞",
        RESULT_INVALID => "只能加入 2 到 8 個中文字",
        RESULT_NOT_HERE => "這裡不能加入自訂詞",
        RESULT_FAILED => "沒有存好，請再試一次",
        RESULT_FULL => "自訂詞已滿，請先移除幾個",
        RESULT_UNAVAILABLE => "自訂詞現在無法使用",
        _ => return None,
    })
}

// ---- what the settings page says (docs/spec/user-words.md §6.3) ----

/// In place of the list when it has no words and nothing is wrong. The settings page says `no_words_yet` there, which begins with it.
pub const NO_WORDS: &str = "還沒有自訂詞。";

/// `NO_WORDS`, and how to add one with the settings as they are.
pub fn no_words_yet(s: &crate::settings::Settings) -> &'static str {
    match s.layout {
        0 | 1 if s.user_word_marking_on() => "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；組字時也能按住 Shift 用 ← → 圈選，再按 Enter 加入。",
        0 | 1 => "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案；打開「圈選加詞」後，組字時也能圈選加入。",
        // Their composition has no cursor.
        _ => "還沒有自訂詞。請在上面輸入詞和注音，或匯入檔案（雙拼與漢語拼音不能圈選加詞）。",
    }
}

/// What the settings app knows about the list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The input method has answered.
    Status(Status),
    NotRunning,
    /// No connection, no answer in time, or one that cannot be read (`NotReady` and `Busy` too).
    NoAnswer,
}

/// The button of a notice.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// `DISCARD_LINES`, once the user has confirmed it.
    DiscardLines,
    /// `DISCARD_CORRUPT`, once the user has confirmed it.
    DiscardCorrupt,
    /// The same message where it also makes the list usable again.
    DiscardOlder,
    /// `DiscardUnreadable` with version 0, which only reads the file again; then the list is asked for again, whatever the answer is. Always with
    /// `DISCARD_LINES`: only then does `STALE` say that the file can be read.
    ReadFileAgain,
    /// Asks for the list again.
    ListAgain,
}

impl Button {
    pub const fn label(self) -> &'static str {
        match self {
            Self::DiscardLines => "刪除這些行…",
            Self::DiscardCorrupt => "刪除舊檔案…",
            Self::DiscardOlder => "刪除更早的那份…",
            Self::ReadFileAgain | Self::ListAgain => "重試",
        }
    }
}

/// Something above the list that the user should know.
#[derive(Clone, PartialEq)]
pub struct Notice {
    pub text: Cow<'static, str>,
    pub button: Option<Button>,
}

fn notice(text: impl Into<Cow<'static, str>>, button: Option<Button>) -> Notice {
    Notice { text: text.into(), button }
}

/// What both levels of the page show.
#[derive(Clone, PartialEq)]
pub struct View {
    /// Beside the name, on the first level.
    pub summary: Cow<'static, str>,
    /// From top to bottom.
    pub notices: Vec<Notice>,
    /// What stands in place of the list when it has no words; `None`: no list is shown.
    pub empty: Option<&'static str>,
    pub can_remove: bool,
    /// For the button that clears everything. Without the input method it does so by itself.
    pub can_clear: bool,
}

impl View {
    /// `may_list`: whether the words may be shown. Not where Windows could not be told to leave the program out of its crash reports.
    pub fn of(seen: &Seen, may_list: bool) -> View {
        let mut v = match seen {
            Seen::Status(s) => Self::of_status(s),
            Seen::NotRunning => Self::unread("請先切換到善解輸入法，再回到這裡。", None),
            Seen::NoAnswer => Self::unread("讀不到自訂詞。", Some(Button::ListAgain)),
        };
        if !may_list {
            v.notices = vec![notice("Windows 無法把這個程式排除在當機報告之外，所以不顯示清單。", None)];
            v.empty = None;
            v.can_remove = false;
        }
        v
    }

    fn unread(why: &'static str, button: Option<Button>) -> View {
        View { summary: "讀不到".into(), notices: vec![notice(why, button)], empty: None, can_remove: false, can_clear: true }
    }

    fn of_status(s: &Status) -> View {
        let ready = s.state == STATE_READY;
        let n = s.total;
        let summary = match (s.state, n) {
            (STATE_READY, _) if s.has_corrupt => format!("{n} 個，有檔案壞了").into(),
            (STATE_READY, _) => format!("{n} 個").into(),
            // The words that are still in memory. Without any, never "0": they are in a file that cannot be read.
            (STATE_UNAVAILABLE, 1..) => format!("{n} 個，檔案有問題").into(),
            _ => "無法使用".into(),
        };
        let mut notices = Vec::new();
        if !ready {
            notices.push(Self::why_not(s));
        }
        // While the file cannot be used the core refuses both deletions, but for the older of two broken files.
        if s.unreadable > 0 {
            notices.push(notice(format!("有 {} 行沒有使用。", s.unreadable), ready.then_some(Button::DiscardLines)));
        }
        // Reasons 4 and 6 have said it.
        if s.has_corrupt && !matches!(s.reason, REASON_BROKEN_TWICE | REASON_BROKE) {
            notices.push(notice("之前的檔案壞了，已改名成 userwords.tsv.corrupt 留著，裡面的詞沒有載入。", ready.then_some(Button::DiscardCorrupt)));
        }
        View {
            summary,
            empty: Some(if notices.is_empty() { NO_WORDS } else { "清單是空的。" }),
            notices,
            can_remove: ready,
            // A file of another account is never deleted.
            can_clear: s.state != STATE_CLOSED && s.reason != REASON_OWNER,
        }
    }

    fn why_not(s: &Status) -> Notice {
        let (text, button) = match (s.reason, s.has_corrupt) {
            (REASON_LINK, _) => ("自訂詞的檔案不是一般檔案，善解不讀也不寫。", Button::ReadFileAgain),
            (REASON_OWNER, _) => ("自訂詞的檔案屬於另一個帳號，善解不讀也不寫，也刪不掉。要先把那個檔案移走。", Button::ReadFileAgain),
            (REASON_NEWER, _) => ("自訂詞是較新版本的善解存的，這個版本讀不了。更新善解後就能用。", Button::ReadFileAgain),
            (REASON_BROKEN_TWICE, _) => {
                ("自訂詞的檔案壞了，而且還留著一份更早壞掉的檔案。刪除更早的那份，就能重新開始。", Button::DiscardOlder)
            }
            (REASON_IO, _) => ("讀寫自訂詞的檔案時失敗。請檢查磁碟空間與資料夾權限。", Button::ReadFileAgain),
            (REASON_BROKE, _) if s.total == 0 => ("自訂詞的檔案在使用中壞了。", Button::ReadFileAgain),
            (REASON_BROKE, false) => (
                "自訂詞的檔案在使用中壞了。下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，壞掉的檔案會改名留著，清單會是空的；需要的詞請先記下來。",
                Button::ReadFileAgain,
            ),
            (REASON_BROKE, true) => (
                "自訂詞的檔案在使用中壞了。下面的詞現在還能用，但不能移除。善解重新啟動，或換鍵盤排列、詞包之後，自訂詞會無法使用，要刪除更早壞掉的那份才能重新開始；需要的詞請先記下來。",
                Button::ReadFileAgain,
            ),
            _ => return notice("自訂詞現在無法使用。可能有另一個登入工作階段正在使用善解。", None),
        };
        notice(text, Some(button))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freed::{self, Watch};
    use crate::wipe::Zeroed;
    use crate::{decode_client, decode_server, encode_client, encode_server, ClientMsg, ServerMsg, HEADER_LEN, MAX_LEN, T_USER_WORDS};
    use std::collections::{HashMap, HashSet};

    const READY: Status = Status { version: 5, state: STATE_READY, reason: 0, total: 1, unreadable: 0, has_corrupt: false };

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn word(reading: Vec<u16>, word: Vec<u16>) -> UserWord {
        UserWord { unfinished: false, reading, word }
    }

    fn page(status: Status, items: Vec<UserWord>) -> ServerMsg {
        ServerMsg::UserWords(UserWords { status, items })
    }

    fn taken(m: &ServerMsg) -> bool {
        match decode_server(&encode_server(1, m).unwrap()) {
            Some((_, got)) => {
                assert!(got == *m, "what is taken is what was sent");
                true
            }
            None => false,
        }
    }

    #[test]
    fn the_longest_page_fits_in_a_message() {
        let longest = word(w(&["ㄓㄨㄤˋ"; 8].join(" ")), w(&"𠮷".repeat(8)));
        assert!(longest.reading.len() == READING_MAX_UTF16 && longest.word.len() == WORD_MAX_UTF16);
        let m = page(Status { total: 5_000, ..READY }, vec![longest; usize::from(PAGE_MAX)]);
        let f = encode_server(1, &m).unwrap();
        assert!(f.len() == HEADER_LEN + 21 + 256 * 119 && f.len() < MAX_LEN / 2, "{}", f.len());
        assert!(taken(&m));
    }

    #[test]
    fn a_request_out_of_range_is_refused() {
        let taken = |m: &ClientMsg| decode_client(&encode_client(1, m).unwrap()).is_some_and(|(_, got)| got == *m);
        for limit in [0, 1, 255, 256, 257, 32_768, u16::MAX] {
            assert_eq!(taken(&ClientMsg::ListUserWords { offset: u32::MAX, limit }), limit <= 256, "limit {limit}");
        }
        for what in 0..=u8::MAX {
            assert_eq!(taken(&ClientMsg::DiscardUnreadable { version: 0, what }), matches!(what, 1 | 2), "what {what}");
        }
        for m in [
            ClientMsg::ListUserWords { offset: 0, limit: 0 },
            ClientMsg::RemoveUserWord { version: 0, index: 0 },
            ClientMsg::DiscardUnreadable { version: 0, what: 1 },
            ClientMsg::ClearUserWords,
        ] {
            let f = encode_client(1, &m).unwrap();
            for len in [f.len() - 1, f.len() + 1] {
                let mut g = f.clone();
                g.resize(len, 0);
                g[..4].copy_from_slice(&(len as u32).to_le_bytes());
                assert!(decode_client(&g).is_none(), "a byte more or less");
            }
        }
    }

    #[test]
    fn a_code_or_a_state_that_does_not_exist_is_refused() {
        for code in 0..=u8::MAX {
            assert_eq!(taken(&ServerMsg::UserWordsDone { code }), matches!(code, 0 | 3 | 7 | 8), "code {code}");
        }
        for state in 0..=4 {
            for reason in 0..=8 {
                let ok = if state == 2 { (1..=6).contains(&reason) } else { state < 2 && reason == 0 };
                assert_eq!(taken(&page(Status { state, reason, ..READY }, vec![])), ok, "state {state}, reason {reason}");
            }
        }
    }

    /// Position of `count` in the body, and of the flag of the first word.
    const COUNT_AT: usize = HEADER_LEN + 19;
    const FLAG_AT: usize = COUNT_AT + 2;

    #[test]
    fn a_count_that_cannot_be_is_refused_before_anything_is_allocated() {
        let shortest = word(w("ㄧ"), w("一一"));
        let many = |n: usize| encode_server(1, &page(READY, vec![shortest.clone(); n])).unwrap();
        assert!(decode_server(&many(256)).is_some());
        // Every byte of it is there.
        assert!(decode_server(&many(257)).is_none(), "a page of 257 words");
        let mut f = many(1);
        assert_eq!(f.len(), COUNT_AT + 2 + WORD_ROOM_MIN);
        for n in [2u16, 256, 257, u16::MAX] {
            f[COUNT_AT..COUNT_AT + 2].copy_from_slice(&n.to_le_bytes());
            let _w = Watch::new(&["一一"]);
            assert!(decode_server(&f).is_none(), "{n} words in the bytes of one");
            assert_eq!(freed::largest(), 0, "{n} words in the bytes of one: nothing is allocated");
        }
    }

    #[test]
    fn a_word_the_core_never_gives_is_refused() {
        let (reading, name) = ("ㄩㄝˋ ㄒㄧㄣ", "閱心");
        let ok = |r: Vec<u16>, n: Vec<u16>| {
            // One that is not good spoils the page, wherever it stands.
            let good = || word(w(reading), w(name));
            let alone = taken(&page(READY, vec![word(r.clone(), n.clone())]));
            assert_eq!(alone, taken(&page(READY, vec![good(), word(r.clone(), n.clone()), good()])));
            alone
        };
        assert!(ok(w(reading), w(name)));
        for (n, good) in [("", false), ("閱", false), ("閱心", true), ("𠮷", false), ("𠮷𠮷", true), ("一二三四五六七八", true), ("一二三四五六七八九", false)] {
            assert_eq!(ok(w(reading), w(n)), good, "{} characters", n.chars().count());
        }
        assert!(ok(w(reading), w(&"𠮷".repeat(8))) && !ok(w(reading), w(&"𠮷".repeat(9))));
        for (len, good) in [(0, false), (1, true), (39, true), (40, false)] {
            assert_eq!(ok(vec![0x3105; len], w(name)), good, "a reading of {len} units");
        }
        let hidden = [0u16, 0x0A, 0x0D, 0x1F, 0x7F, 0x85, 0x9F, 0x61C, 0x200B, 0x200F, 0x2028, 0x2029, 0x202A, 0x202E, 0x2060, 0x2066, 0x2069, 0xFEFF];
        for bad in hidden.into_iter().chain([0xD800, 0xDC00]) {
            for at in 0..3 {
                let with = |s: &str| {
                    let mut s = w(s);
                    s.insert(at, bad);
                    s
                };
                assert!(!ok(with(reading), w(name)) && !ok(w(reading), with(name)), "U+{bad:04X} at {at}");
            }
        }
        // Beside them, and what a later core may take.
        for good in [0x20u16, 0x7E, 0xA0, 0x61B, 0x61D, 0x200A, 0x2010, 0x2027, 0x202F, 0x205F, 0x206A, 0xFEFE, 0xFF00] {
            assert!(ok(vec![good; 3], vec![good; 3]), "U+{good:04X}");
        }
        let mut f = encode_server(1, &page(READY, vec![word(w(reading), w(name))])).unwrap();
        for flag in 0..=u8::MAX {
            f[FLAG_AT] = flag;
            assert_eq!(decode_server(&f).is_some(), flag <= 1, "flags {flag}");
        }
    }

    /// A page that is not taken leaves no text behind, however far it was read.
    #[test]
    fn a_page_that_is_not_taken_is_zeroed() {
        let mark = "閱心";
        let good = || word(w(mark), w(mark));
        let mut frames = vec![
            encode_server(1, &page(READY, vec![good(), word(w("閱心\n"), w(mark))])).unwrap(),
            encode_server(1, &page(READY, vec![good(), word(w(mark), w("閱心\n"))])).unwrap(),
        ];
        let whole = encode_server(1, &page(READY, vec![good(), good()])).unwrap();
        for len in [whole.len() + 1, whole.len() - 1, whole.len() - 5] {
            let mut f = whole.clone();
            f.resize(len, 0);
            f[..4].copy_from_slice(&(len as u32).to_le_bytes());
            frames.push(f);
        }
        let _w = Watch::new(&[mark]);
        for (i, f) in frames.iter().enumerate() {
            assert!(crate::header(f).is_some_and(|h| h.ty == T_USER_WORDS) && decode_server(f).is_none(), "frame {i}");
            assert_eq!(freed::seen(), 0, "frame {i}");
        }
        drop(decode_server(&whole).map(|(_, m)| Zeroed::new(m)).unwrap());
        assert_eq!(freed::seen(), 0, "one that is taken");
        drop(decode_server(&whole).unwrap());
        assert_eq!(freed::seen(), 4, "the watch works");
    }

    // ---- §6.3 ----

    const SPEC: &str = include_str!("../../../docs/spec/user-words.md");

    /// The rows of the table after `<!-- view:name -->`, less its head.
    fn table(name: &str) -> Vec<Vec<&'static str>> {
        let (_, rest) = SPEC.split_once(&format!("<!-- view:{name} -->")).expect("the table is in the spec");
        let rows = rest.lines().skip(1).take_while(|l| l.starts_with('|')).skip(2);
        rows.map(|l| l.trim_end().trim_start_matches('|').strip_suffix('|').unwrap().split('|').map(|c| c.trim().trim_matches('`')).collect()).collect()
    }

    /// What stands in place of a list that has no words yet, for every layout and key habit, chosen or followed.
    #[test]
    fn the_empty_list_says_how_to_add_a_word() {
        use crate::settings::Settings;
        let rows = table("empty");
        let text = |layout: &str, marking: &str| rows.iter().find(|r| r[0] == layout && r[1] == marking).unwrap()[2];
        assert_eq!(rows.len(), 3);
        for layout in 0..=3 {
            for key_scheme in 0..=2 {
                for (user_word_marking, on) in [(0, key_scheme == 1), (1, true), (2, false)] {
                    let got = no_words_yet(&Settings { layout, key_scheme, user_word_marking, ..Settings::default() });
                    let want = if layout > 1 { text("雙拼、漢語拼音", "都一樣") } else { text("標準、倚天", if on { "開" } else { "關" }) };
                    assert_eq!(got, want, "layout {layout}, key scheme {key_scheme}, marking {user_word_marking}");
                    assert!(got.starts_with(NO_WORDS));
                }
            }
        }
    }

    /// The hints are those of docs/spec/keys-and-composition.md §4.1.7, one for every result of the core and none else.
    #[test]
    fn the_hints_are_those_of_the_spec() {
        let keys = include_str!("../../../docs/spec/keys-and-composition.md");
        let section = keys.split_once("### 4.1.7 ").unwrap().1.split_once("### 4.2 ").unwrap().0;
        for result in 0..=u8::MAX {
            let row = section.lines().find(|l| l.starts_with(&format!("| {result} | `")));
            let want = row.map(|l| l.trim_end_matches(['|', ' ']).rsplit_once("| ").unwrap().1);
            assert_eq!(result_hint(result), want, "result {result}");
            assert_eq!(want.is_some(), (1..=RESULT_MAX).contains(&result));
        }
        assert!(section.contains(&format!("「{MARKING_HINT}」")));
    }

    /// What the tables say of one case.
    struct Row {
        summary: String,
        notices: Vec<(String, bool)>,
        buttons: &'static str,
        can_remove: bool,
        can_clear: bool,
    }

    /// `cells` are those from the first level on; `k`: which of the alternatives.
    fn row(cells: &[&'static str], k: usize, n: u32, m: u32) -> Row {
        let texts: HashMap<&str, &str> = table("notices").into_iter().map(|r| (r[0], r[1])).collect();
        let notices = cells[1].split('、').filter(|c| !c.is_empty()).map(|c| {
            let id = one(c, k);
            let plain = id.trim_end_matches('′');
            assert!(texts.contains_key(id) && (plain == id || texts[id].starts_with(&format!("同 {plain}，沒有按鈕"))), "{id}");
            (texts[plain].replace(" m ", &format!(" {m} ")), plain != id)
        });
        let can = |c: &'static str| match one(c, k) {
            "能" => true,
            "不能" => false,
            other => panic!("{other}"),
        };
        Row {
            summary: cells[0].replace("n 個", &format!("{n} 個")),
            notices: notices.collect(),
            buttons: cells[2],
            can_remove: can(cells[3]),
            can_clear: can(cells[4]),
        }
    }

    /// The alternative `k` of a cell, or its only one.
    fn one(cell: &'static str, k: usize) -> &'static str {
        let all: Vec<&str> = cell.split('／').collect();
        if all.len() == 1 { all[0] } else { all[k] }
    }

    fn compare(seen: Seen, want: &Row, empty: Option<&str>, what: &str) {
        let v = View::of(&seen, true);
        assert_eq!(v.summary, want.summary, "{what}");
        assert_eq!(v.notices.iter().map(|n| &*n.text).collect::<Vec<_>>(), want.notices.iter().map(|n| &*n.0).collect::<Vec<_>>(), "{what}");
        let buttons: Vec<_> = v.notices.iter().filter_map(|n| n.button).map(Button::label).collect();
        assert_eq!(buttons.join("、"), want.buttons, "{what}");
        assert!(v.notices.iter().zip(&want.notices).all(|(n, (_, bare))| !bare || n.button.is_none()), "{what}");
        assert_eq!((v.can_remove, v.can_clear, v.empty), (want.can_remove, want.can_clear, empty), "{what}");
        // Where the program could not be left out of the crash reports.
        let texts = table("notices");
        let d3 = texts.iter().find(|r| r[0] == "D3").unwrap()[1];
        let bare = View::of(&seen, false);
        assert!(bare.notices.len() == 1 && bare.notices[0].text == d3 && bare.notices[0].button.is_none(), "{what}");
        assert!(bare.summary == v.summary && !bare.can_remove && bare.can_clear == v.can_clear && bare.empty.is_none(), "{what}");
    }

    /// The tables of docs/spec/user-words.md §6.3, cell by cell. They have every status the core gives.
    #[test]
    fn the_view_is_what_the_spec_says() {
        let mut cases = HashSet::new();
        for r in table("states") {
            assert_eq!(r.len(), 10);
            let (reasons, corrupt): (Vec<_>, Vec<_>) = (r[1].split('／').collect(), r[4].split('／').collect());
            for k in 0..reasons.len().max(corrupt.len()) {
                for n in if r[2] == "n" { &[1u32, 3, 5_000][..] } else { &[0] } {
                    for m in if r[3] == "m" { &[1u32, 12][..] } else { &[0] } {
                        let has_corrupt = match one(r[4], k) {
                            "有" => true,
                            "無" => false,
                            other => panic!("{other}"),
                        };
                        let s = Status { version: 9, state: r[0].parse().unwrap(), reason: one(r[1], k).parse().unwrap(), total: *n, unreadable: *m, has_corrupt };
                        assert!(s.known() && (r[2] == "n" || r[2] == "0") && (r[3] == "m" || r[3] == "0"));
                        let want = row(&r[5..], k, *n, *m);
                        let empty = if want.notices.is_empty() { "還沒有自訂詞。" } else { "清單是空的。" };
                        assert!(SPEC.contains(&format!("「{empty}」")));
                        compare(Seen::Status(s), &want, Some(empty), &format!("state {} reason {} n {n} m {m} corrupt {has_corrupt}", s.state, s.reason));
                        cases.insert((s.state, s.reason, *n > 0, *m > 0, has_corrupt));
                    }
                }
            }
        }
        // Eight with the file in use, one without, eight for each of five reasons, one with two broken files.
        assert_eq!(cases.len(), 8 + 1 + 5 * 8 + 1);
        let unread = table("unread");
        assert_eq!(unread.len(), 2);
        for (r, seen) in unread.iter().zip([Seen::NotRunning, Seen::NoAnswer]) {
            compare(seen, &row(&r[1..], 0, 0, 0), None, r[0]);
        }
    }
}
