//! `windows/proto/src/lib.rs` of the released DLL v1.4.0 (fe5ddf80eddf), cut verbatim for the tests (WIN-PROTO-COMPAT §6.1).
//! Left out: the module list, the version history above `PROTO`, the build identity (`build_hash_for` to `pipe_name`), `Default`, the host's side of a
//! connection (`Accept`, `HostSession`, which a DLL does not have) and the tests.
//! Never edited: a released DLL does not change.
#![allow(dead_code)]

/// The limits of `settings.rs` of v1.4.0 that the checks below read.
pub mod settings {
    pub const SPACE_BEHAVIOR_MAX: u8 = 2;
    pub const CANDIDATE_SIZE_MAX: u8 = 2;
    pub const HALF_PUNCT_ALL_MASK: u32 = 0x07FF_FFFF;
    pub const SHIFT_PUNCT_MAX: u8 = 1;
    pub const CTRL_PUNCT_MODE_MAX: u8 = 2;
    pub const SELECTION_KEYS_MAX: u8 = 1;
}

/// `user_words.rs` of v1.4.0, as far as the code below reads it: the messages, their limits and their checks.
pub mod user_words {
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
    fn plain_chars(s: &[u16]) -> Option<usize> {
        char::decode_utf16(s.iter().copied()).try_fold(0, |n, c| c.is_ok_and(plain).then_some(n + 1))
    }

    pub(crate) fn reading_ok(s: &[u16]) -> bool {
        plain_chars(s).is_some_and(|n| n > 0)
    }

    pub(crate) fn word_ok(s: &[u16]) -> bool {
        plain_chars(s).is_some_and(|n| (WORD_MIN..=WORD_MAX).contains(&n))
    }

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
}

/// `Zeroed` of `wipe.rs`, as far as the code below calls it. It zeroes nothing: what the tests read here is their own.
mod wipe {
    pub trait Wipe {}

    impl<T> Wipe for T {}

    pub struct Zeroed<T>(T);

    impl<T> Zeroed<T> {
        pub fn new(v: T) -> Self {
            Self(v)
        }
        pub fn into_inner(self) -> T {
            self.0
        }
    }

    impl<T> std::ops::Deref for Zeroed<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }

    impl<T> std::ops::DerefMut for Zeroed<T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }
}
use user_words::{Status, UserWord, UserWords};
use wipe::{Wipe, Zeroed};

pub const PROTO: u16 = 20;
/// The most candidates one `Out` may carry (expanded grid up to 5 x 9 = 45; fits well inside `MAX_LEN`).
pub const CAND_MAX: usize = 45;
/// The longest candidate text of an `Out`, in UTF-16 units.
pub const CAND_MAX_UTF16: usize = 64;
/// Maximum Unicode scalars in `InsertSymbol.symbol_utf16` (`WIN-PUNCT-KEYPAD-1` §2.3).
pub const SYMBOL_MAX_SCALARS: usize = 8;
/// Maximum UTF-16 code units in `InsertSymbol.symbol_utf16` (checked before allocation).
pub const SYMBOL_MAX_UTF16: usize = 16;
/// Maximum UTF-8 bytes in `InsertSymbol.symbol_utf16`.
pub const SYMBOL_MAX_UTF8: usize = 32;
/// Maximum UTF-16 code units in `Key.left_context` (checked before allocation).
pub const LEFT_MAX_UTF16: usize = 256;
/// Maximum UTF-16 code units in `Hello.app_id` and `SetApp.app_id` (checked before allocation).
pub const APP_ID_MAX_UTF16: usize = 256;
/// Maximum UTF-16 code units in `Diag.text` (checked before allocation).
pub const DIAG_MAX_UTF16: usize = 16384;
pub const HEADER_LEN: usize = 16;
pub const MAX_LEN: usize = 64 * 1024;

// Client to host.
pub const T_HELLO: u16 = 1;
pub const T_KEY: u16 = 2;
pub const T_RELEASE: u16 = 3;
pub const T_RESET: u16 = 4;
/// "Is the rerank of my composition done?" Only after `Hello`, like every type but `Hello`.
pub const T_POLL: u16 = 5;
/// Pulls the current `ClientConfig` snapshot from the host (W1-05).
pub const T_GET_CONFIG: u16 = 6;
/// Mouse pick of candidate/prediction index `index` (W1 stub, W2/W8 active).
pub const T_PICK: u16 = 7;
/// Switches engine ASCII mode (W1 stub, W3 active).
pub const T_SET_ASCII: u16 = 8;
/// Fetches in-memory diagnostic snapshot (strictly authorized to unpackaged Medium `shanjie-settings.exe`).
pub const T_GET_DIAG: u16 = 9;
/// Clears learned choice memory (authorized to `!app_container && !restricted && integrity >= MEDIUM_RID`; W1 stub returns `ok: false`).
pub const T_CLEAR_LEARNING: u16 = 10;
/// Candidate paging (`delta` must be `-1` or `+1`; W1 stub, W8 active).
pub const T_PAGE: u16 = 11;
/// Taskbar right-click menu action (closed enum `0..=10`; zero strings/paths/URLs on the wire; WIN-W12).
pub const T_MENU_ACTION: u16 = 12;
/// The app of one `ctx` of this connection (`app_id` single-line, at most `APP_ID_MAX_UTF16`; empty: forget it). No answer.
pub const T_SET_APP: u16 = 13;
/// Switches per-context full-width state (`ctx: u64`, `on: bool`, exact 9-byte body; answered by `ServerMsg::Out`).
pub const T_SET_FULL_WIDTH: u16 = 14;
/// Inserts a floating-keypad punctuation/symbol string into the active composition (`ctx: u64`, `symbol_utf16: [u16]`,
/// `allow_learning: bool`; Windows-only, explicitly rejected by `linux/engine/src/serve.rs`; answered by `ServerMsg::Out`).
pub const T_INSERT_SYMBOL: u16 = 15;
/// The four messages about the words the user added (docs/spec/user-words.md §6; for the settings app, as `T_GET_DIAG` is). A page of the list, or with
/// `limit` 0 only what holds for all of it; answered by `T_USER_WORDS`.
pub const T_LIST_USER_WORDS: u16 = 16;
/// The next three are answered by `T_USER_WORDS_DONE`.
pub const T_REMOVE_USER_WORD: u16 = 17;
pub const T_DISCARD_UNREADABLE: u16 = 18;
pub const T_CLEAR_USER_WORDS: u16 = 19;

// Host to client.
pub const T_WELCOME: u16 = 0x81;
pub const T_REFUSE: u16 = 0x82;
pub const T_NOT_READY: u16 = 0x83;
pub const T_BUSY: u16 = 0x84;
pub const T_OUT: u16 = 0x85;
/// Reserved, never sent and never accepted: malformed at both ends.
pub const T_PUSHED: u16 = 0x86;
pub const T_POLLED: u16 = 0x87;
pub const T_CONFIG: u16 = 0x88;
pub const T_DIAG: u16 = 0x89;
pub const T_CLEARED: u16 = 0x8A;
pub const T_USER_WORDS: u16 = 0x8B;
pub const T_USER_WORDS_DONE: u16 = 0x8C;

/// `Refuse` reasons; a later code is only another number.
pub const REFUSE_PROTO: u32 = 1;
pub const REFUSE_LIMIT: u32 = 2;
pub const REFUSE_CLIENT: u32 = 3;

/// `ClientConfig.learning_status_flags` bits.
pub const LEARNING_STATUS_UNAVAILABLE: u8 = 1 << 0;
pub const LEARNING_STATUS_CANNOT_SAVE: u8 = 1 << 1;

/// `ClientConfig.loaded_packs_mask` valid bitmask (`0..=0x1FF`, up to 9 word packs).
pub const LOADED_PACKS_MAX_MASK: u32 = 0x1FF;

/// Per-connection `ClientConfig.app_chat_state` values (WIN-W12 S3).
pub const APP_CHAT_HIDDEN: u8 = 0;
pub const APP_CHAT_FORMAL: u8 = 1;
pub const APP_CHAT_CHAT: u8 = 2;

/// Closed enumeration of taskbar right-click menu actions carried by `T_MENU_ACTION` (WIN-W12 §1.3).
/// Zero strings, paths, URLs, or app names ever cross the wire.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MenuAction {
    SetLayoutStandard = 0,
    SetLayoutEten = 1,
    ToggleDemoteSensitive = 2,
    TogglePrediction = 3,
    ToggleAbbreviation = 4,
    ToggleEnglish = 5,
    ToggleRerank = 6,
    ToggleThisAppChat = 7,
    OpenSettings = 8,
    OpenClearLearning = 9,
    OpenUpdatePage = 10,
    SetLayoutFlypy = 11,
    SetLayoutPinyin = 12,
    ToggleSimplifiedOutput = 13,
}

impl MenuAction {
    pub const MAX: u8 = 13;

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::SetLayoutStandard),
            1 => Some(Self::SetLayoutEten),
            2 => Some(Self::ToggleDemoteSensitive),
            3 => Some(Self::TogglePrediction),
            4 => Some(Self::ToggleAbbreviation),
            5 => Some(Self::ToggleEnglish),
            6 => Some(Self::ToggleRerank),
            7 => Some(Self::ToggleThisAppChat),
            8 => Some(Self::OpenSettings),
            9 => Some(Self::OpenClearLearning),
            10 => Some(Self::OpenUpdatePage),
            11 => Some(Self::SetLayoutFlypy),
            12 => Some(Self::SetLayoutPinyin),
            13 => Some(Self::ToggleSimplifiedOutput),
            _ => None,
        }
    }
}

/// Fixed-width, zero-string, zero-allocation configuration snapshot sent by the host in `Welcome` and `Config` (W1-05).
/// Every field range and reserved bit is strictly validated on decode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClientConfig {
    pub config_gen: u64,
    /// 0 Mac / 1 Microsoft Zhuyin.
    pub key_scheme: u8,
    /// 0 Standard / 1 ETen / 2 Flypy / 3 Pinyin.
    pub layout: u8,
    /// 0 Apple / 1 McBopomofo / 3 Pinyin-Shuangpin (`2` is Linux-only Chewing).
    pub punct_layout: u8,
    /// Effective 27-bit half-width punctuation mask (`0` when `HalfPunct == 0`; high 5 bits must be 0).
    pub half_punct_mask: u32,
    pub english: bool,
    pub shift_toggle: bool,
    /// 0 both / 1 right / 2 left.
    pub shift_side: u8,
    pub cjk_spacing: bool,
    pub prediction: bool,
    pub browser_first_syllable: bool,
    pub abbreviation: bool,
    pub candidate_vertical: bool,
    /// 0 auto / 1 chat / 2 formal.
    pub profile_mode: u8,
    pub diag_log: bool,
    /// 3-bit mask of rerank strengths offered by the loaded small model (`0..=7`).
    pub rerank_levels_mask: u8,
    /// bit0 `unavailable`, bit1 `cannot_save`; high 6 bits must be 0 (`0..=3`).
    pub learning_status_flags: u8,
    /// Whether sensitive-word demotion is enabled (`DemoteSensitive`).
    pub demote_sensitive: bool,
    /// Whether semantic reranking is enabled (`Rerank`).
    pub rerank: bool,
    /// Mask of word packs actually loaded in the live engine (`0..=0x1FF`, 9 packs; 4 bytes LE on the wire since PROTO 17).
    pub loaded_packs_mask: u32,
    /// Per-connection chat/formal toggle state overlaid by the host (`0` hidden, `1` formal, `2` chat).
    pub app_chat_state: u8,
    /// Validated newer version `(major, minor, patch)` from `Update` subkey, or `(0, 0, 0)` when none.
    pub update_avail: (u16, u16, u16),
    /// Candidate window / prediction bar / hint bar size preset (`0` standard 100%, `1` large 115%, `2` extra-large 130%).
    pub candidate_size: u8,
    /// Whether Mac `KeyScheme == 0` enables the 11 MS Zhuyin Ctrl full-width punctuation shortcuts.
    pub ctrl_punct: bool,
    /// Zhuyin plain Space behavior (`0` open candidates / `1` commit at end + space / `2` insert space unit).
    pub space_behavior: u8,
    /// Whether committed output is converted to Simplified Chinese via bundled OpenCC tables (default false).
    pub simplified_output: bool,
    /// Shift+symbol under key scheme 1: `0` as the key scheme has it / `1` the full-width marks (`shanjie_engine_set_shift_punct`).
    pub shift_punct: u8,
    /// The 11 Ctrl+symbol keys: `0` as the key scheme has it / `1` on / `2` off (`shanjie_engine_set_ctrl_punct`).
    pub ctrl_punct_mode: u8,
}

impl ClientConfig {
    /// Whether in-composition ASCII mode (`set_ascii(1)`) and Shift-letter English runs are supported for this config.
    pub const fn ascii_on(&self) -> bool {
        (self.layout == 0 && !self.abbreviation) || self.layout == 2
    }
}

/// `ShanjieKey` of core/include/shanjie.h.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub kind: u32,
    pub ch: u32,
    pub modifiers: u32,
}

#[derive(PartialEq)]
pub enum ClientMsg {
    /// The first message of a connection (its protocol version is the header's). `pid`, `tid` and `app_id` are information, never authority.
    Hello { build_hash: u64, pid: u32, tid: u32, app_id: Vec<u16> },
    /// `ctx` means something only inside the connection that sends it: the host's owner is `(connection, ctx)`.
    Key { ctx: u64, key: Key, allow_learning: bool, left_context: Vec<u16> },
    Release { ctx: u64 },
    /// Sent after the DLL caught a panic.
    Reset { ctx: u64 },
    /// Asks for the result of the rerank of the composition this connection owns in `ctx`.
    Poll { ctx: u64, snap: u64 },
    /// Requests the host's latest `ClientConfig`.
    GetConfig,
    /// Mouse pick of index `index` in the current candidate/prediction list (W2/W8). `allow_learning`: the client's privacy
    /// gate sampled with the click (PROTO 10); it only narrows the host's own learning write.
    Pick { ctx: u64, index: u32, allow_learning: bool },
    /// Switches ASCII mode for `ctx` (W3). `allow_learning` as in `Pick`.
    SetAscii { ctx: u64, on: bool, allow_learning: bool },
    /// Requests the in-memory diagnostic snapshot (strictly authorized).
    GetDiag,
    /// Requests clearing learned choice memory (strictly authorized; W4 backend).
    ClearLearning,
    /// Turns candidate page (`delta` must be `-1` or `+1`; W8).
    Page { ctx: u64, delta: i8 },
    /// Taskbar right-click menu action (`action` must be a valid `MenuAction` `0..=10`; W12).
    MenuAction { action: u8 },
    /// The app `ctx` belongs to (LINUX-C4+C5): information for choosing chat or formal, never authority. No answer.
    SetApp { ctx: u64, app_id: Vec<u16> },
    /// Switches per-context full-width state (`WIN-S1-FW-CAPSHIFT-1`, PROTO 18). Zero learning I/O; answered by `ServerMsg::Out`.
    SetFullWidth { ctx: u64, on: bool },
    /// Inserts a validated punctuation/symbol string into `ctx`'s active composition (`WIN-PUNCT-KEYPAD-1`, PROTO 19).
    /// `allow_learning` narrows learning write authority for any composition-cap overflow commit; Windows-only (Linux rejects it).
    InsertSymbol { ctx: u64, symbol_utf16: Vec<u16>, allow_learning: bool },
    /// Up to `limit` (`0..=user_words::PAGE_MAX`) words from position `offset` on, the one added last first; 0: none, only `UserWords::status`.
    ListUserWords { offset: u32, limit: u16 },
    /// Removes the word at position `index` of the whole list whose `Status::version` is `version`. The word itself is not sent back.
    RemoveUserWord { version: u64, index: u32 },
    /// Deletes for good what the list of that version cannot use: `what` is `user_words::DISCARD_LINES` or `DISCARD_CORRUPT`. No list has version 0:
    /// with it the file is only read again.
    DiscardUnreadable { version: u64, what: u8 },
    /// Deletes all words the user added and their files.
    ClearUserWords,
}

/// The answer to a `Key` (or `Pick` / `SetAscii` / `Page` / `SetFullWidth`).
#[derive(Clone, PartialEq)]
pub struct Out {
    pub config_gen: u64,
    pub ran: bool,
    pub core_error: bool,
    pub took_over: bool,
    pub handled: bool,
    pub pending: bool,
    pub pred_pending: bool,
    pub full_width: bool,
    pub commit: Vec<u16>,
    pub preedit: Vec<u16>,
    pub cursor_utf16: u32,
    pub candidate_selected: i32,
    pub candidate_first: u32,
    pub candidate_total: u32,
    pub candidate_vertical: u8,
    pub candidate_columns: u8,
    pub english_run_utf16_start: u32,
    pub english_run_utf16_len: u32,
    pub active_span_utf16_start: u32,
    pub active_span_utf16_len: u32,
    pub unfinished_span_utf16_start: u32,
    pub unfinished_span_utf16_len: u32,
    /// Which keys pick the numbered cells, so which labels they get (docs/spec/keys-and-composition.md §4.1.6): 0 the digits, 1 `asdfghjkl`.
    pub candidate_keys: u8,
    /// A part of the composition is marked, to be added to the user's words, and `active_span_utf16_*` is that part (docs/spec/keys-and-composition.md §4.1.7).
    pub user_word_marking: bool,
    /// What Enter did with the marked word, in the answer to that key alone: 0 nothing, else one of `user_words::RESULT_*`.
    pub user_word_result: u8,
    pub candidates: Vec<Vec<u16>>,
}

#[derive(PartialEq)]
pub enum ServerMsg {
    Welcome { build_hash: u64, config: ClientConfig },
    /// The layout of this message never changes across protocol versions: it is read whatever the header's version says.
    Refuse { reason: u32 },
    NotReady,
    Busy,
    Out(Out),
    Polled(Polled),
    Config(ClientConfig),
    Diag { clear_gen: u64, empty: bool, text: Vec<u16> },
    Cleared { ok: bool },
    UserWords(UserWords),
    /// What became of a removal, a discard or a clear: `user_words::DONE`, `FAILED`, `UNAVAILABLE` or `STALE`.
    UserWordsDone { code: u8 },
}

/// The answer to a `Poll`. `Idle` with `pending` false and `pred_pending` false is also the fixed answer to anyone who does not own the engine.
#[derive(PartialEq)]
pub struct Polled {
    pub config_gen: u64,
    pub pending: bool,
    pub pred_pending: bool,
    pub what: PollResult,
}

#[derive(PartialEq)]
pub enum PollResult {
    /// Nothing changed and nothing is being computed.
    Idle,
    /// A job of the asker is queued or running, or the engine was busy: ask again.
    Running,
    /// The rerank changed the composition: the whole composition as it is now (`commit` empty), and the number the next `Poll` hands back.
    Snapshot { snap: u64, out: Out },
}

// ---- encoding ----

/// The message being written. `room` is the length of its body, counted beforehand: the text goes into one allocation, zeroed when the message does not
/// come to be.
struct Enc(Zeroed<Vec<u8>>);

/// The bytes of a string on the wire.
const fn text_room(s: &[u16]) -> usize {
    4 + 2 * s.len()
}

/// The bytes of an `Out` on the wire, in the newest layout.
fn out_room(o: &Out) -> usize {
    60 + text_room(&o.commit) + text_room(&o.preedit) + 4 + o.candidates.iter().map(|c| text_room(c)).sum::<usize>()
}

/// The bytes of a `Polled` on the wire.
fn polled_room(p: &Polled) -> usize {
    11 + match &p.what {
        PollResult::Snapshot { out, .. } => 8 + out_room(out),
        PollResult::Idle | PollResult::Running => 0,
    }
}

/// The bytes of a `UserWords` on the wire.
fn user_words_room(u: &UserWords) -> usize {
    21 + u.items.iter().map(|w| 1 + text_room(&w.reading) + text_room(&w.word)).sum::<usize>()
}

/// Enough for every body without text.
const NO_TEXT: usize = 64;

impl Enc {
    fn new(proto: u16, ty: u16, seq: u64, room: usize) -> Self {
        let mut v = Zeroed::new(Vec::with_capacity(HEADER_LEN + room));
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&proto.to_le_bytes());
        v.extend_from_slice(&ty.to_le_bytes());
        v.extend_from_slice(&seq.to_le_bytes());
        Self(v)
    }
    fn u8(&mut self, n: u8) {
        self.0.push(n);
    }
    fn flag(&mut self, b: bool) {
        self.0.push(b as u8);
    }
    fn u16(&mut self, n: u16) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }
    fn u32(&mut self, n: u32) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }
    fn u64(&mut self, n: u64) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }
    fn text(&mut self, s: &[u16]) {
        // A count that does not fit makes the message longer than MAX_LEN, which `finish` refuses.
        self.u32(s.len() as u32);
        for u in s {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn config(&mut self, c: &ClientConfig) {
        self.u64(c.config_gen);
        self.u8(c.key_scheme);
        self.u8(c.layout);
        self.u8(c.punct_layout);
        self.u32(c.half_punct_mask);
        self.flag(c.english);
        self.flag(c.shift_toggle);
        self.u8(c.shift_side);
        self.flag(c.cjk_spacing);
        self.flag(c.prediction);
        self.flag(c.browser_first_syllable);
        self.flag(c.abbreviation);
        self.flag(c.candidate_vertical);
        self.u8(c.profile_mode);
        self.flag(c.diag_log);
        self.u8(c.rerank_levels_mask);
        self.u8(c.learning_status_flags);
        self.flag(c.demote_sensitive);
        self.flag(c.rerank);
        self.u32(c.loaded_packs_mask);
        self.u8(c.app_chat_state);
        self.u16(c.update_avail.0);
        self.u16(c.update_avail.1);
        self.u16(c.update_avail.2);
        self.u8(c.candidate_size);
        self.flag(c.ctrl_punct);
        self.u8(c.space_behavior);
        self.flag(c.simplified_output);
        self.u8(c.shift_punct);
        self.u8(c.ctrl_punct_mode);
    }
    /// `None` when the message would be longer than `MAX_LEN`.
    fn finish(mut self) -> Option<Vec<u8>> {
        let n = self.0.len();
        if n > MAX_LEN {
            return None;
        }
        self.0[..4].copy_from_slice(&(n as u32).to_le_bytes());
        Some(self.0.into_inner())
    }
}

pub fn encode_client(seq: u64, m: &ClientMsg) -> Option<Vec<u8>> {
    let ty = match m {
        ClientMsg::Hello { .. } => T_HELLO,
        ClientMsg::Key { .. } => T_KEY,
        ClientMsg::Release { .. } => T_RELEASE,
        ClientMsg::Reset { .. } => T_RESET,
        ClientMsg::Poll { .. } => T_POLL,
        ClientMsg::GetConfig => T_GET_CONFIG,
        ClientMsg::Pick { .. } => T_PICK,
        ClientMsg::SetAscii { .. } => T_SET_ASCII,
        ClientMsg::GetDiag => T_GET_DIAG,
        ClientMsg::ClearLearning => T_CLEAR_LEARNING,
        ClientMsg::Page { .. } => T_PAGE,
        ClientMsg::MenuAction { .. } => T_MENU_ACTION,
        ClientMsg::SetApp { .. } => T_SET_APP,
        ClientMsg::SetFullWidth { .. } => T_SET_FULL_WIDTH,
        ClientMsg::InsertSymbol { .. } => T_INSERT_SYMBOL,
        ClientMsg::ListUserWords { .. } => T_LIST_USER_WORDS,
        ClientMsg::RemoveUserWord { .. } => T_REMOVE_USER_WORD,
        ClientMsg::DiscardUnreadable { .. } => T_DISCARD_UNREADABLE,
        ClientMsg::ClearUserWords => T_CLEAR_USER_WORDS,
    };
    let room = match m {
        ClientMsg::Hello { app_id: text, .. }
        | ClientMsg::Key { left_context: text, .. }
        | ClientMsg::SetApp { app_id: text, .. }
        | ClientMsg::InsertSymbol { symbol_utf16: text, .. } => NO_TEXT + text_room(text),
        _ => NO_TEXT,
    };
    let mut e = Enc::new(PROTO, ty, seq, room);
    match m {
        ClientMsg::Hello { build_hash, pid, tid, app_id } => {
            e.u64(*build_hash);
            e.u32(*pid);
            e.u32(*tid);
            e.text(app_id);
        }
        ClientMsg::Key { ctx, key, allow_learning, left_context } => {
            e.u64(*ctx);
            e.u32(key.kind);
            e.u32(key.ch);
            e.u32(key.modifiers);
            e.flag(*allow_learning);
            e.text(left_context);
        }
        ClientMsg::Release { ctx } | ClientMsg::Reset { ctx } => e.u64(*ctx),
        ClientMsg::Poll { ctx, snap } => {
            e.u64(*ctx);
            e.u64(*snap);
        }
        ClientMsg::GetConfig | ClientMsg::GetDiag | ClientMsg::ClearLearning | ClientMsg::ClearUserWords => {}
        ClientMsg::Pick { ctx, index, allow_learning } => {
            e.u64(*ctx);
            e.u32(*index);
            e.flag(*allow_learning);
        }
        ClientMsg::SetAscii { ctx, on, allow_learning } => {
            e.u64(*ctx);
            e.flag(*on);
            e.flag(*allow_learning);
        }
        ClientMsg::Page { ctx, delta } => {
            e.u64(*ctx);
            e.u8(*delta as u8);
        }
        ClientMsg::MenuAction { action } => {
            e.u8(*action);
        }
        ClientMsg::SetApp { ctx, app_id } => {
            e.u64(*ctx);
            e.text(app_id);
        }
        ClientMsg::SetFullWidth { ctx, on } => {
            e.u64(*ctx);
            e.flag(*on);
        }
        ClientMsg::InsertSymbol { ctx, symbol_utf16, allow_learning } => {
            e.u64(*ctx);
            e.text(symbol_utf16);
            e.flag(*allow_learning);
        }
        ClientMsg::ListUserWords { offset, limit } => {
            e.u32(*offset);
            e.u16(*limit);
        }
        ClientMsg::RemoveUserWord { version, index } => {
            e.u64(*version);
            e.u32(*index);
        }
        ClientMsg::DiscardUnreadable { version, what } => {
            e.u64(*version);
            e.u8(*what);
        }
    }
    e.finish()
}

fn enc_out(e: &mut Enc, o: &Out) {
    e.u64(o.config_gen);
    e.flag(o.ran);
    e.flag(o.core_error);
    e.flag(o.took_over);
    e.flag(o.handled);
    e.flag(o.pending);
    e.flag(o.pred_pending);
    e.flag(o.full_width);
    e.u32(o.cursor_utf16);
    e.u32(o.candidate_selected as u32);
    e.u32(o.candidate_first);
    e.u32(o.candidate_total);
    e.u8(o.candidate_vertical);
    e.u8(o.candidate_columns);
    e.u32(o.english_run_utf16_start);
    e.u32(o.english_run_utf16_len);
    e.u32(o.active_span_utf16_start);
    e.u32(o.active_span_utf16_len);
    e.u32(o.unfinished_span_utf16_start);
    e.u32(o.unfinished_span_utf16_len);
    e.u8(o.candidate_keys);
    e.flag(o.user_word_marking);
    e.u8(o.user_word_result);
    e.text(&o.commit);
    e.text(&o.preedit);
    e.u32(o.candidates.len() as u32);
    for c in &o.candidates {
        e.text(c);
    }
}

pub fn encode_server(seq: u64, m: &ServerMsg) -> Option<Vec<u8>> {
    let ty = match m {
        ServerMsg::Welcome { .. } => T_WELCOME,
        ServerMsg::Refuse { .. } => T_REFUSE,
        ServerMsg::NotReady => T_NOT_READY,
        ServerMsg::Busy => T_BUSY,
        ServerMsg::Out(_) => T_OUT,
        ServerMsg::Polled(_) => T_POLLED,
        ServerMsg::Config(_) => T_CONFIG,
        ServerMsg::Diag { .. } => T_DIAG,
        ServerMsg::Cleared { .. } => T_CLEARED,
        ServerMsg::UserWords(_) => T_USER_WORDS,
        ServerMsg::UserWordsDone { .. } => T_USER_WORDS_DONE,
    };
    let room = match m {
        ServerMsg::Out(o) => out_room(o),
        ServerMsg::Polled(p) => polled_room(p),
        ServerMsg::Diag { text, .. } => NO_TEXT + text_room(text),
        ServerMsg::UserWords(u) => user_words_room(u),
        _ => NO_TEXT,
    };
    let mut e = Enc::new(PROTO, ty, seq, room);
    match m {
        ServerMsg::Welcome { build_hash, config } => {
            e.u64(*build_hash);
            e.config(config);
        }
        ServerMsg::Refuse { reason } => e.u32(*reason),
        ServerMsg::NotReady | ServerMsg::Busy => {}
        ServerMsg::Out(o) => enc_out(&mut e, o),
        ServerMsg::Polled(p) => {
            e.u8(match p.what {
                PollResult::Idle => 0,
                PollResult::Running => 1,
                PollResult::Snapshot { .. } => 2,
            });
            e.u64(p.config_gen);
            e.flag(p.pending);
            e.flag(p.pred_pending);
            if let PollResult::Snapshot { snap, out } = &p.what {
                e.u64(*snap);
                enc_out(&mut e, out);
            }
        }
        ServerMsg::Config(c) => e.config(c),
        ServerMsg::Diag { clear_gen, empty, text } => {
            e.u64(*clear_gen);
            e.flag(*empty);
            e.text(text);
        }
        ServerMsg::Cleared { ok } => e.flag(*ok),
        ServerMsg::UserWords(UserWords { status, items }) => {
            e.u64(status.version);
            e.u8(status.state);
            e.u8(status.reason);
            e.u32(status.total);
            e.u32(status.unreadable);
            e.flag(status.has_corrupt);
            // Words whose number does not fit take more than MAX_LEN, which `finish` refuses.
            e.u16(items.len() as u16);
            for w in items {
                e.flag(w.unfinished);
                e.text(&w.reading);
                e.text(&w.word);
            }
        }
        ServerMsg::UserWordsDone { code } => e.u8(*code),
    }
    e.finish()
}

// ---- decoding ----

struct Dec<'a>(&'a [u8]);

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    /// A string may not run past what is left.
    fn text(&mut self) -> Option<Vec<u16>> {
        let n = self.u32()? as usize;
        let b = self.take(n.checked_mul(2)?)?;
        Some(b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
    }
    /// Bounded UTF-16 string: refuses counts above `max_utf16` BEFORE allocating.
    fn text_bounded(&mut self, max_utf16: usize) -> Option<Vec<u16>> {
        let n = self.u32()? as usize;
        if n > max_utf16 {
            return None;
        }
        let b = self.take(n.checked_mul(2)?)?;
        Some(b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
    }
    /// A list of at most `max` strings; each takes at least its four count bytes, so a count beyond `max` or beyond that is refused before allocating.
    fn texts(&mut self, max: usize) -> Option<Vec<Vec<u16>>> {
        let n = self.u32()? as usize;
        if n > max || n > self.0.len() / 4 {
            return None;
        }
        (0..n).map(|_| self.text()).collect()
    }
    fn config(&mut self) -> Option<ClientConfig> {
        let config_gen = self.u64()?;
        let key_scheme = self.u8().filter(|&v| v <= 1)?;
        let layout = self.u8().filter(|&v| v <= 3)?;
        let punct_layout = self.u8().filter(|&v| matches!(v, 0 | 1 | 3))?;
        let half_punct_mask = self.u32().filter(|&v| v <= settings::HALF_PUNCT_ALL_MASK)?;
        let english = self.flag()?;
        let shift_toggle = self.flag()?;
        let shift_side = self.u8().filter(|&v| v <= 2)?;
        let cjk_spacing = self.flag()?;
        let prediction = self.flag()?;
        let browser_first_syllable = self.flag()?;
        let abbreviation = self.flag()?;
        let candidate_vertical = self.flag()?;
        let profile_mode = self.u8().filter(|&v| v <= 2)?;
        let diag_log = self.flag()?;
        let rerank_levels_mask = self.u8().filter(|&v| v <= 7)?;
        let learning_status_flags = self.u8().filter(|&v| v <= 3)?;
        let demote_sensitive = self.flag()?;
        let rerank = self.flag()?;
        let loaded_packs_mask = self.u32().filter(|&v| v <= LOADED_PACKS_MAX_MASK)?;
        let app_chat_state = self.u8().filter(|&v| v <= APP_CHAT_CHAT)?;
        let update_avail = (self.u16()?, self.u16()?, self.u16()?);
        let candidate_size = self.u8().filter(|&v| v <= settings::CANDIDATE_SIZE_MAX)?;
        let ctrl_punct = self.flag()?;
        let space_behavior = self.u8().filter(|&v| v <= settings::SPACE_BEHAVIOR_MAX)?;
        let simplified_output = self.flag()?;
        let shift_punct = self.u8().filter(|&v| v <= settings::SHIFT_PUNCT_MAX)?;
        let ctrl_punct_mode = self.u8().filter(|&v| v <= settings::CTRL_PUNCT_MODE_MAX)?;
        Some(ClientConfig {
            config_gen,
            key_scheme,
            layout,
            punct_layout,
            half_punct_mask,
            english,
            shift_toggle,
            shift_side,
            cjk_spacing,
            prediction,
            browser_first_syllable,
            abbreviation,
            candidate_vertical,
            profile_mode,
            diag_log,
            rerank_levels_mask,
            learning_status_flags,
            demote_sensitive,
            rerank,
            loaded_packs_mask,
            app_chat_state,
            update_avail,
            candidate_size,
            ctrl_punct,
            space_behavior,
            simplified_output,
            shift_punct,
            ctrl_punct_mode,
        })
    }
    fn out(&mut self) -> Option<Out> {
        Some(Out {
            config_gen: self.u64()?,
            ran: self.flag()?,
            core_error: self.flag()?,
            took_over: self.flag()?,
            handled: self.flag()?,
            pending: self.flag()?,
            pred_pending: self.flag()?,
            full_width: self.flag()?,
            cursor_utf16: self.u32()?,
            candidate_selected: self.u32()? as i32,
            candidate_first: self.u32()?,
            candidate_total: self.u32()?,
            candidate_vertical: self.u8()?,
            candidate_columns: self.u8()?,
            english_run_utf16_start: self.u32()?,
            english_run_utf16_len: self.u32()?,
            active_span_utf16_start: self.u32()?,
            active_span_utf16_len: self.u32()?,
            unfinished_span_utf16_start: self.u32()?,
            unfinished_span_utf16_len: self.u32()?,
            candidate_keys: self.u8().filter(|k| *k <= settings::SELECTION_KEYS_MAX)?,
            user_word_marking: self.flag()?,
            user_word_result: self.u8().filter(|r| *r <= user_words::RESULT_MAX)?,
            commit: self.text()?,
            preedit: self.text()?,
            candidates: self.texts(CAND_MAX)?,
        })
    }
    fn user_words(&mut self) -> Option<UserWords> {
        let status = Status {
            version: self.u64()?,
            state: self.u8()?,
            reason: self.u8()?,
            total: self.u32()?,
            unreadable: self.u32()?,
            has_corrupt: self.flag()?,
        };
        let n = usize::from(self.u16()?);
        // Before anything is allocated for them.
        if !status.known() || n > usize::from(user_words::PAGE_MAX) || n > self.0.len() / user_words::WORD_ROOM_MIN {
            return None;
        }
        let mut u = Zeroed::new(UserWords { status, items: Vec::with_capacity(n) });
        for _ in 0..n {
            let unfinished = self.flag()?;
            let reading = self.checked_text(user_words::READING_MAX_UTF16, user_words::reading_ok)?;
            let word = self.checked_text(user_words::WORD_MAX_UTF16, user_words::word_ok)?;
            u.items.push(UserWord { unfinished, reading: reading.into_inner(), word: word.into_inner() });
        }
        Some(u.into_inner())
    }
    /// No bytes may be left over; a message that is not taken for them is zeroed.
    fn end<M: Wipe>(&self, seq: u64, m: M) -> Option<(u64, M)> {
        if self.0.is_empty() {
            return Some((seq, m));
        }
        drop(Zeroed::new(m));
        None
    }
    /// A text that is taken only when `ok` says so; one that is not is zeroed.
    fn checked_text(&mut self, max_utf16: usize, ok: impl FnOnce(&[u16]) -> bool) -> Option<Zeroed<Vec<u16>>> {
        let text = Zeroed::new(self.text_bounded(max_utf16)?);
        ok(&text).then_some(text)
    }
}

pub struct Header {
    pub proto: u16,
    pub ty: u16,
    pub seq: u64,
}

/// The length a message announces in its first four bytes, if it is within bounds (16 bytes to 64 KiB). Read these four bytes,
/// check, and only then allocate and read the rest.
pub fn frame_len(prefix: [u8; 4]) -> Option<usize> {
    let n = u32::from_le_bytes(prefix) as usize;
    (HEADER_LEN..=MAX_LEN).contains(&n).then_some(n)
}

/// Reads one whole message with `read`, which fills the buffer it is given or says why not and how many bytes it got. The announced length is checked
/// before the rest is allocated; one out of bounds is the error `bad`. A failure says how many bytes of the message were taken (0: the stream still stands
/// at a message boundary), and zeroes them.
pub fn read_frame(bad: u32, mut read: impl FnMut(&mut [u8]) -> Result<(), (u32, usize)>) -> Result<Vec<u8>, (u32, usize)> {
    let mut prefix = [0u8; 4];
    read(&mut prefix)?;
    let n = frame_len(prefix).ok_or((bad, 4))?;
    let mut f = Zeroed::new(vec![0u8; n]);
    f[..4].copy_from_slice(&prefix);
    read(&mut f[4..]).map_err(|(code, got)| (code, 4 + got))?;
    Ok(f.into_inner())
}

/// The header of one complete message; `len` must equal the number of bytes given.
pub fn header(frame: &[u8]) -> Option<Header> {
    let mut d = Dec(frame);
    let len = d.u32()? as usize;
    if len != frame.len() || !(HEADER_LEN..=MAX_LEN).contains(&len) {
        return None;
    }
    Some(Header { proto: d.u16()?, ty: d.u16()?, seq: d.u64()? })
}

/// The body of a `Hello`, the same in every protocol version. It is read before the caller's token is checked, so there is one reader for all versions.
fn decode_hello(d: &mut Dec) -> Option<ClientMsg> {
    let build_hash = d.u64()?;
    let pid = d.u32()?;
    let tid = d.u32()?;
    let app_id = d.checked_text(APP_ID_MAX_UTF16, line_text_ok)?;
    Some(ClientMsg::Hello { build_hash, pid, tid, app_id: app_id.into_inner() })
}

/// A message to the host: only the client types, only the current protocol version.
pub fn decode_client(frame: &[u8]) -> Option<(u64, ClientMsg)> {
    let h = header(frame)?;
    if h.proto != PROTO {
        return None;
    }
    let mut d = Dec(&frame[HEADER_LEN..]);
    let m = match h.ty {
        T_HELLO => decode_hello(&mut d)?,
        T_KEY => {
            let ctx = d.u64()?;
            let key = Key { kind: d.u32()?, ch: d.u32()?, modifiers: d.u32()? };
            let allow_learning = d.flag()?;
            let left_context = d.checked_text(LEFT_MAX_UTF16, line_text_ok)?;
            ClientMsg::Key { ctx, key, allow_learning, left_context: left_context.into_inner() }
        }
        T_RELEASE => ClientMsg::Release { ctx: d.u64()? },
        T_RESET => ClientMsg::Reset { ctx: d.u64()? },
        T_POLL => ClientMsg::Poll { ctx: d.u64()?, snap: d.u64()? },
        T_GET_CONFIG => ClientMsg::GetConfig,
        T_PICK => ClientMsg::Pick { ctx: d.u64()?, index: d.u32()?, allow_learning: d.flag()? },
        T_SET_ASCII => ClientMsg::SetAscii { ctx: d.u64()?, on: d.flag()?, allow_learning: d.flag()? },
        T_GET_DIAG => ClientMsg::GetDiag,
        T_CLEAR_LEARNING => ClientMsg::ClearLearning,
        T_PAGE => {
            let ctx = d.u64()?;
            let delta = d.u8()? as i8;
            if delta != -1 && delta != 1 {
                return None;
            }
            ClientMsg::Page { ctx, delta }
        }
        T_MENU_ACTION => {
            let action = d.u8()?;
            MenuAction::from_u8(action)?;
            ClientMsg::MenuAction { action }
        }
        T_SET_APP => {
            let ctx = d.u64()?;
            let app_id = d.checked_text(APP_ID_MAX_UTF16, line_text_ok)?;
            ClientMsg::SetApp { ctx, app_id: app_id.into_inner() }
        }
        T_SET_FULL_WIDTH => ClientMsg::SetFullWidth { ctx: d.u64()?, on: d.flag()? },
        T_INSERT_SYMBOL => {
            let ctx = d.u64()?;
            let symbol_utf16 = d.checked_text(SYMBOL_MAX_UTF16, symbol_utf16_ok)?;
            let allow_learning = d.flag()?;
            ClientMsg::InsertSymbol { ctx, symbol_utf16: symbol_utf16.into_inner(), allow_learning }
        }
        T_LIST_USER_WORDS => ClientMsg::ListUserWords { offset: d.u32()?, limit: d.u16().filter(|&n| n <= user_words::PAGE_MAX)? },
        T_REMOVE_USER_WORD => ClientMsg::RemoveUserWord { version: d.u64()?, index: d.u32()? },
        T_DISCARD_UNREADABLE => {
            let version = d.u64()?;
            let what = d.u8().filter(|&w| matches!(w, user_words::DISCARD_LINES | user_words::DISCARD_CORRUPT))?;
            ClientMsg::DiscardUnreadable { version, what }
        }
        T_CLEAR_USER_WORDS => ClientMsg::ClearUserWords,
        _ => return None,
    };
    d.end(h.seq, m)
}

/// A message to the client: only the host types. `Refuse` is read at any protocol version (its layout is frozen); every other type
/// only at the current one. `T_PUSHED` is malformed at both ends.
pub fn decode_server(frame: &[u8]) -> Option<(u64, ServerMsg)> {
    let h = header(frame)?;
    if h.proto != PROTO && h.ty != T_REFUSE {
        return None;
    }
    let mut d = Dec(&frame[HEADER_LEN..]);
    let m = match h.ty {
        T_WELCOME => ServerMsg::Welcome { build_hash: d.u64()?, config: d.config()? },
        T_REFUSE => ServerMsg::Refuse { reason: d.u32()? },
        T_NOT_READY => ServerMsg::NotReady,
        T_BUSY => ServerMsg::Busy,
        T_OUT => ServerMsg::Out(d.out()?),
        T_POLLED => {
            let kind = d.u8()?;
            let config_gen = d.u64()?;
            let pending = d.flag()?;
            let pred_pending = d.flag()?;
            let what = match kind {
                0 => PollResult::Idle,
                1 => PollResult::Running,
                2 => PollResult::Snapshot { snap: d.u64()?, out: d.out()? },
                _ => return None,
            };
            ServerMsg::Polled(Polled { config_gen, pending, pred_pending, what })
        }
        T_CONFIG => ServerMsg::Config(d.config()?),
        T_DIAG => {
            let clear_gen = d.u64()?;
            let empty = d.flag()?;
            let text = d.text_bounded(DIAG_MAX_UTF16)?;
            if (empty && !text.is_empty()) || !diag_text_ok(&text) {
                return None;
            }
            ServerMsg::Diag { clear_gen, empty, text }
        }
        T_CLEARED => ServerMsg::Cleared { ok: d.flag()? },
        T_USER_WORDS => ServerMsg::UserWords(d.user_words()?),
        T_USER_WORDS_DONE => {
            use user_words::{DONE, FAILED, STALE, UNAVAILABLE};
            ServerMsg::UserWordsDone { code: d.u8().filter(|&c| matches!(c, DONE | FAILED | UNAVAILABLE | STALE))? }
        }
        _ => return None,
    };
    d.end(h.seq, m)
}

/// The client's own checks of an `Out`, beyond parsing (WIN-W1 §1.2):
/// - caret within `preedit`, no control characters in `commit` or `preedit`;
/// - `candidate_vertical <= 2`, `candidate_columns` in `{0, 3, 9}`, `candidate_keys <= 1` (its range only: the shells do not read it where no
///   cell is numbered), `candidates.len() <= CAND_MAX`;
/// - `user_word_result <= 7`, and 0 while `user_word_marking`, which needs an `active_span_utf16_len` that is not 0 and no open window (the clients draw
///   the active span as the marked part, and tell the user what Enter does then);
/// - `english_run_utf16_*`, `active_span_utf16_*`, and `unfinished_span_utf16_*` fit within `preedit.len()` using `u64`
///   widened addition (and `unfinished_span_utf16_len == 0` requires `unfinished_span_utf16_start == 0`);
/// - empty candidates: `candidate_selected == -1 && candidate_first == 0 && candidate_total == 0 && candidate_columns == 0`;
/// - passive prediction row (`candidate_selected == -1 && !candidates.is_empty()`):
///   `candidates.len() <= 9 && candidate_first == 0 && candidate_total == candidates.len() as u32 && candidate_columns == 0 && (candidate_vertical == 0 || candidate_vertical == 2) && !preedit.is_empty() && candidates.iter().all(|c| cand_ok(c))`;
/// - open window / entered prediction row (`candidate_selected >= 0`):
///   `0 <= candidate_selected < candidates.len()`, `u64(candidate_first) + candidates.len() <= u64(candidate_total)`, and `cand_ok` on every candidate;
///   `preedit` may be empty (the symbol menu opens without a composition);
/// - any other negative `candidate_selected < -1` is rejected.
pub fn out_ok(o: &Out) -> bool {
    if o.cursor_utf16 as usize > o.preedit.len() || !text_ok(&o.commit) || !text_ok(&o.preedit) {
        return false;
    }
    if o.candidate_vertical > 2 || !matches!(o.candidate_columns, 0 | 3 | 9) || o.candidate_keys > settings::SELECTION_KEYS_MAX {
        return false;
    }
    if o.user_word_result > user_words::RESULT_MAX || (o.user_word_marking && (o.user_word_result != 0 || o.active_span_utf16_len == 0 || o.candidate_selected != -1)) {
        return false;
    }
    let pre_len = o.preedit.len() as u64;
    if u64::from(o.english_run_utf16_start) + u64::from(o.english_run_utf16_len) > pre_len {
        return false;
    }
    if u64::from(o.active_span_utf16_start) + u64::from(o.active_span_utf16_len) > pre_len {
        return false;
    }
    if (o.unfinished_span_utf16_len == 0 && o.unfinished_span_utf16_start != 0)
        || u64::from(o.unfinished_span_utf16_start) + u64::from(o.unfinished_span_utf16_len) > pre_len
    {
        return false;
    }
    let n = o.candidates.len();
    if n > CAND_MAX {
        return false;
    }
    if o.candidates.is_empty() {
        return o.candidate_selected == -1 && o.candidate_first == 0 && o.candidate_total == 0 && o.candidate_columns == 0;
    }
    if o.candidate_selected == -1 {
        return n <= 9
            && o.candidate_first == 0
            && o.candidate_total == n as u32
            && o.candidate_columns == 0
            && (o.candidate_vertical == 0 || o.candidate_vertical == 2)
            && !o.preedit.is_empty()
            && o.candidates.iter().all(|c| cand_ok(c));
    }
    // Any negative number other than -1 fails conversion.
    // Active candidate windows may have an empty preedit (S0 two-level symbol menu, SYMBOL-MENU-1).
    let Ok(sel) = usize::try_from(o.candidate_selected) else { return false };
    sel < n && u64::from(o.candidate_first) + n as u64 <= u64::from(o.candidate_total) && o.candidates.iter().all(|c| cand_ok(c))
}

/// The client's checks of the `Out` inside a `Polled` snapshot, beyond `out_ok` (WIN-W1 §1.2):
/// ran, no core error, no takeover, empty commit, non-empty preedit, no `user_word_result` (it answers a key), and either `candidate_selected == -1`
/// (Standard/ETen passive prediction or closed window) or top-of-page unexpanded candidate bar (Flypy/Pinyin).
pub fn snapshot_ok(o: &Out) -> bool {
    out_ok(o)
        && o.ran
        && !o.core_error
        && !o.took_over
        && o.commit.is_empty()
        && !o.preedit.is_empty()
        && o.user_word_result == 0
        && (o.candidate_selected == -1 || (o.candidate_selected == 0 && o.candidate_first == 0 && o.candidate_columns == 0))
}

/// One candidate text of `out_ok`.
fn cand_ok(c: &[u16]) -> bool {
    !c.is_empty()
        && c.len() <= CAND_MAX_UTF16
        && text_ok(c)
        && char::decode_utf16(c.iter().copied()).all(|c| c.is_ok_and(|c| !matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')))
}

/// Valid UTF-16 with no C0 or C1 control character (U+0000 to U+001F, U+007F to U+009F).
pub fn text_ok(s: &[u16]) -> bool {
    char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| !c.is_control()))
}

/// Unified symbol validation matching `core::engine::Engine::is_valid_insert_symbol` (`WIN-PUNCT-KEYPAD-1` §2.3, `[F5]`):
/// `1..=8` Unicode scalars, `1..=16` UTF-16 code units, `1..=32` UTF-8 bytes, valid UTF-16 (no lone surrogates),
/// rejecting all `c.is_control()` (C0, DEL, C1 `U+0080..=U+009F`), `U+2028`/`U+2029`, and BiDi controls
/// (`U+202A..=U+202E`, `U+2066..=U+2069`).
pub fn symbol_utf16_ok(s: &[u16]) -> bool {
    if s.is_empty() || s.len() > SYMBOL_MAX_UTF16 {
        return false;
    }
    let mut scalars = 0usize;
    let mut utf8_bytes = 0usize;
    for res in char::decode_utf16(s.iter().copied()) {
        let Ok(c) = res else {
            return false;
        };
        scalars += 1;
        utf8_bytes += c.len_utf8();
        if scalars > SYMBOL_MAX_SCALARS || utf8_bytes > SYMBOL_MAX_UTF8 {
            return false;
        }
        if c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
        {
            return false;
        }
    }
    scalars >= 1
}

/// Single-line UTF-16 text: valid UTF-16, no NUL / C0 / C1 controls, and no U+2028 / U+2029 line/paragraph separators.
pub fn line_text_ok(s: &[u16]) -> bool {
    char::decode_utf16(s.iter().copied()).all(|c| c.is_ok_and(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')))
}

/// Diagnostic text: printable ASCII (U+0020 to U+007E) and `'\n'`, nothing else.
pub fn diag_text_ok(s: &[u16]) -> bool {
    s.iter().all(|&u| matches!(u, 0x0A | 0x20..=0x7E))
}
