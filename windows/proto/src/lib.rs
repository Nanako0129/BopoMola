//! The wire format between the shanjie TSF client (the DLL), the settings app, and the resident host (docs/spec/windows-tip.md §5.3).
//!
//! Fixed width, little endian, no self-describing serialisation. Every message is `u32 len` (the whole message, these four bytes
//! included), `u16 proto`, `u16 type`, `u64 seq`, then the body of its type. A string is a `u32` count of UTF-16 units and the units;
//! a boolean is one byte, 0 or 1.
//!
//! The parsing rules of both ends live here: the length is checked before anything is allocated (`frame_len`), types are
//! white-listed per direction, a string may not run past the body or exceed its per-field UTF-16 cap (`text_bounded`), a body may
//! not have bytes left over, and a host connection starts with exactly one `Hello` (`HostSession`). Every failure is `None` or
//! `Accept::Drop`: the caller drops the connection without an answer. `out_ok` holds the client's extra checks of an `Out`,
//! `snapshot_ok` those of the `Out` a `Polled` carries. `compat` holds the formats of released DLLs the host still speaks.
//!
//! R2: the messages carry typed text, app identifiers and diagnostic snapshots, so nothing here derives `Debug`
//! (no sensitive text reaches a log through `{:?}`).

pub mod compat;
#[cfg(test)]
mod compat_tests;
#[cfg(test)]
mod freed;
#[cfg(test)]
mod frozen;
pub mod ids;
pub mod inspect;
pub mod reading_keys;
pub mod settings;
pub mod sha256;
pub mod symbols;
pub mod user_words;
pub mod winres;
pub mod wipe;

/// Embedded build version from `SHANJIE_VERSION` (WIN-W9 §1.3).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AppVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub text: &'static str,
}

impl AppVersion {
    pub const fn tuple(self) -> (u16, u16, u16) {
        (self.major, self.minor, self.patch)
    }
}

include!(concat!(env!("OUT_DIR"), "/version.rs"));

use compat::{decode_client_as, OldWire, WireVer};
use inspect::{InspectCandidate, InspectGroup, InspectReadingResult};
use user_words::{ImportUserWordsResult, Status, UserWord, UserWords};
use wipe::{Wipe, Zeroed};

/// 2: `Out` carries `candidate_first` and `candidate_total` and `candidates` is filled.
/// 3: `Welcome` carries `key_scheme`.
/// 4: semantic rerank (`Out.pending`, `Poll` / `Polled`, `T_PUSHED` malformed).
/// 5 (WIN-W1..W9): fixed-width `ClientConfig` in `Welcome` and `T_CONFIG`, `T_GET_CONFIG`, `T_PICK`, `T_SET_ASCII`,
/// `T_GET_DIAG` / `T_DIAG`, `T_CLEAR_LEARNING` / `T_CLEARED`, `T_PAGE`, `Hello.app_id`, `Key.allow_learning` / `left_context`,
/// `CAND_MAX = 45`, and extended `Out` / `Polled` fields.
/// 6 (WIN-W12): extends `ClientConfig` with 5 fixed-width, zero-string fields (`demote_sensitive`, `rerank`, `loaded_packs_mask`,
/// `app_chat_state`, `update_avail`) and adds `T_MENU_ACTION (0x0C / 12)` (`ClientMsg::MenuAction { action: u8 }`, closed enum `0..=10`),
/// while preserving `T_PAGE (0x0B / 11)`. A PROTO 5 host answers a PROTO 6 `Hello` with `Refuse { 1 }`, and vice versa.
/// 7 (WIN-SHIFT-TOGGLE): extends `ClientConfig` to 22 fixed-width fields (`shift_toggle`, `shift_side` after `english`).
/// A PROTO 6 host answers a PROTO 7 `Hello` with `Refuse { 1 }`, and vice versa.
/// 8 (FLYPY): extends `ClientConfig.layout` to `0..=2` (`2` = 小鶴雙拼) and `MenuAction` to `0..=11` (`11` = `SetLayoutFlypy`).
/// A PROTO 7 host answers a PROTO 8 `Hello` with `Refuse { 1 }`, and vice versa.
/// 9 (PINYIN): extends `ClientConfig.layout` to `0..=3` (`3` = 漢語拼音) and `MenuAction` to `0..=12` (`12` = `SetLayoutPinyin`).
/// A PROTO 8 host answers a PROTO 9 `Hello` with `Refuse { 1 }`, and vice versa.
/// 10 (LINUX-C4+C5): adds the client message `T_SET_APP (0x0D / 13)` (`ClientMsg::SetApp { ctx, app_id }`, no answer), so one
/// connection serving many apps (the fcitx5 addon) names the app of each `ctx`; the Windows host never receives it and drops a
/// connection that sends it. `Pick` and `SetAscii` gain a trailing `allow_learning` byte (the client's privacy gate sampled with
/// the click or the toggle, like `Key.allow_learning`): the host's learning write for them is its own gate AND this flag, so it
/// only narrows. A PROTO 9 host answers a PROTO 10 `Hello` with `Refuse { 1 }`.
/// 11 (WIN-CAND-SIZE): appends `candidate_size: u8` (`0..=2`, default `0`) to the end of `ClientConfig` (body offset 37,
/// after `update_avail`), preserving `learning_status_flags` at offset 26 and all existing bool offsets. A PROTO 10 host
/// answers a PROTO 11 `Hello` with `Refuse { 1 }`, and vice versa.
/// 12 (WIN-RAW-PREEDIT / v1.2.0 unified wire bump): widens `LOADED_PACKS_MAX_MASK` from `0x1F` (5 packs) to `0x7F`
/// (7 packs; `ClientConfig` stays 23 fields / 38 bytes), and appends `unfinished_span_utf16_start: u32` and
/// `unfinished_span_utf16_len: u32` after `active_span_utf16_len` in `Out` (fixed header 48 -> 56 bytes). A PROTO 11 host
/// answers a PROTO 12 `Hello` with `Refuse { 1 }`, and vice versa.
/// 13 (PACK-ASTRO): widens `LOADED_PACKS_MAX_MASK` from `0x7F` (7 packs) to `0xFF` (8 packs; `ClientConfig` stays 23 fields / 38 bytes).
/// A PROTO 12 host answers a PROTO 13 `Hello` with `Refuse { 1 }`, and vice versa.
/// 14 (#338 Pinyin/Shuangpin punctuation layout): extends `ClientConfig.punct_layout` domain from `{0, 1}` to `{0, 1, 3}`
/// (`3` = 拼音／雙拼; `2` remains rejected on Windows wire; `ClientConfig` stays 23 fields / 38 bytes). A PROTO 13 host
/// answers a PROTO 14 `Hello` with `Refuse { 1 }`, and vice versa.
/// 15 (WIN-PARITY-1): appends `ctrl_punct: bool` (offset 38) and `space_behavior: u8` (`0..=2`, offset 39) to the tail
/// of `ClientConfig` (25 fields / 40 body bytes, preserving offsets 9, 26, 29 and `candidate_size` at 37). A PROTO 14 host
/// answers a PROTO 15 `Hello` with `Refuse { 1 }`, and vice versa.
/// 16 (WIN-PARITY-2): appends `simplified_output: bool` (offset 40) to the tail of `ClientConfig` (26 fields / 41 body bytes,
/// preserving offsets 9, 26, 29, 37, 38, 39) and adds `MenuAction::ToggleSimplifiedOutput = 13` (`MenuAction::MAX = 13`).
/// A PROTO 15 host answers a PROTO 16 `Hello` with `Refuse { 1 }`, and vice versa.
/// 17 (MEME9-S3): widens `ClientConfig.loaded_packs_mask` from 1 byte `u8` to 4 bytes `u32` LE at body offset 29 and widens
/// `LOADED_PACKS_MAX_MASK` to `0x1FF` (9 packs); every later field moves by 3 (`app_chat_state` 33, `update_avail` 34..40,
/// `candidate_size` 40, `ctrl_punct` 41, `space_behavior` 42, `simplified_output` 43; 26 fields / 44 body bytes).
/// A PROTO 16 host answers a PROTO 17 `Hello` with `Refuse { 1 }`, and vice versa.
/// 18 (WIN-S1-FW-CAPSHIFT-1): appends `full_width: bool` (1 byte, strict `0 | 1`) immediately after `pred_pending` in `Out`
/// (fixed header 56 -> 57 bytes) and adds `T_SET_FULL_WIDTH (0x0E / 14)` (`ClientMsg::SetFullWidth { ctx: u64, on: bool }`,
/// exact 9-byte body, answered by `ServerMsg::Out(Out)`). A PROTO 17 host answers a PROTO 18 `Hello` with `Refuse { 1 }`,
/// and vice versa.
/// 19 (WIN-PUNCT-KEYPAD-1): adds `T_INSERT_SYMBOL (0x0F / 15)` (`ClientMsg::InsertSymbol { ctx: u64, symbol_utf16: Vec<u16>, allow_learning: bool }`,
/// answered by `ServerMsg::Out(Out)` on Windows; Linux `linux/engine/src/serve.rs` explicitly rejects `T_INSERT_SYMBOL` and drops the connection).
/// A PROTO 18 host answers a PROTO 19 `Hello` with `Refuse { 1 }`, and vice versa.
/// 20 (#322): appends `shift_punct: u8` (`0..=1`, offset 44) and `ctrl_punct_mode: u8` (`0..=2`, offset 45) to the tail of `ClientConfig`
/// (28 fields / 46 body bytes; every earlier offset stays), and `candidate_keys: u8` (`0..=1`, #477) to the end of the fixed header of `Out`,
/// after `unfinished_span_utf16_len` (offset 57; 57 -> 58 bytes), and `user_word_marking: bool` (strict `0 | 1`, offset 58) and `user_word_result: u8`
/// (`0..=7`, offset 59) after that (#496; 58 -> 60 bytes). It also has the messages about the words the user added (#496): `T_LIST_USER_WORDS`,
/// `T_REMOVE_USER_WORD`, `T_DISCARD_UNREADABLE` and `T_CLEAR_USER_WORDS`, answered by `T_USER_WORDS` or `T_USER_WORDS_DONE`. The Windows host still speaks 19 to the DLLs of 1.3.2 (`compat::OLD_WIRES`); a host
/// without that row (Linux) and a PROTO 19 host answer the other's `Hello` with `Refuse { 1 }`.
/// 21 (S1S6-UI-WIN; #496, #631, #632): adds two messages of the settings app and their answers: `T_IMPORT_USER_WORDS (0x14 / 20)`, answered by
/// `T_IMPORT_USER_WORDS_RESULT (0x8D)`, and `T_INSPECT_READING (0x15 / 21)`, answered by `T_INSPECT_READING_RESULT (0x8E)`. `ClientConfig` (46 bytes),
/// `Out` (60 bytes before its texts) and every other message stay as they are. An import is the one message that may be longer than `MAX_LEN`
/// (`MAX_IMPORT_FRAME_LEN`, `read_frame_allowing_import`). The Windows host still speaks 20 to the DLLs of 1.4.0 (`compat::OLD_WIRES`); a host
/// without that row (Linux) and a PROTO 20 host answer the other's `Hello` with `Refuse { 1 }`.
pub const PROTO: u16 = 21;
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
/// The longest `ImportUserWords`: a file of `user_words::IMPORT_MAX_BYTES`, the header and the fields beside it. No other message may pass `MAX_LEN`.
pub const MAX_IMPORT_FRAME_LEN: usize = user_words::IMPORT_MAX_BYTES + 64;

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
/// Rows of a file, or one word the user typed, to look at or to add to the words of the user; for the settings app, as those before. Answered by
/// `T_IMPORT_USER_WORDS_RESULT`.
pub const T_IMPORT_USER_WORDS: u16 = 20;
/// How the words of one reading are ranked, read-only; for the settings app. Answered by `T_INSPECT_READING_RESULT`.
pub const T_INSPECT_READING: u16 = 21;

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
pub const T_IMPORT_USER_WORDS_RESULT: u16 = 0x8D;
pub const T_INSPECT_READING_RESULT: u16 = 0x8E;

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

/// Computes the FNV-1a build hash from an optional `SHANJIE_BUILD_ID` and a fallback
/// version string (`APP_VERSION_STR`). Empty `SHANJIE_BUILD_ID` falls back to `version`.
pub const fn build_hash_for(build_id: Option<&str>, version: &str) -> u64 {
    match build_id {
        Some(s) if !s.is_empty() => fnv1a(s.as_bytes()),
        _ => fnv1a(version.as_bytes()),
    }
}

/// Identifies a build. Compared, never a reason to refuse: FNV-1a of `SHANJIE_BUILD_ID` when the
/// build sets a non-empty value, else of `APP_VERSION_STR` (parsed from `SHANJIE_VERSION`).
pub const BUILD_HASH: u64 = build_hash_for(option_env!("SHANJIE_BUILD_ID"), APP_VERSION_STR);

const fn fnv1a(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut i = 0;
    while i < b.len() {
        h ^= b[i] as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    h
}

/// `\\.\pipe\<ids::IDS.pipe_prefix><user SID>-<session id>`, `shanjie-dev-` in the development build and `shanjie-` in the release build (§5.2).
/// No protocol version in the name: two ends of different versions still meet, so the host can answer `Refuse { 1 }`.
pub fn pipe_name(user_sid: &str, session: u32) -> String {
    format!(r"\\.\pipe\{}{user_sid}-{session}", ids::IDS.pipe_prefix)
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

impl Default for ClientConfig {
    fn default() -> Self {
        settings::Settings::default().to_client_config(0, 0, LEARNING_STATUS_UNAVAILABLE)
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
    /// The first message of a connection (its protocol version is the header's). `pid`, `tid` and `app_id` are information, never authority:
    /// `tid` only picks the thread to ring within the process that the system names for the pipe.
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
    /// `data` is a file of words as the user has it, 1 to `user_words::IMPORT_MAX_BYTES` bytes that the core reads; `format` is one of
    /// `user_words::IMPORT_FORMAT_*`, `col_order` one of `user_words::IMPORT_COLS_*`. With `dry_run` nothing is changed, and the answer says what would be.
    ImportUserWords { format: u8, col_order: u8, dry_run: bool, data: Zeroed<Vec<u8>> },
    /// `query` is a Zhuyin reading or a word, `left_ctx` the text before it (may be empty): UTF-8 without a NUL, at most `inspect::QUERY_MAX` and
    /// `inspect::LEFT_MAX` bytes.
    InspectReading { query: Vec<u8>, left_ctx: Vec<u8> },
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
    ImportUserWordsResult(ImportUserWordsResult),
    InspectReadingResult(InspectReadingResult),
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

/// The bytes of an `ImportUserWordsResult` on the wire.
fn import_result_room(r: &ImportUserWordsResult) -> usize {
    20 + 8 * r.errors.len()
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
    fn bytes(&mut self, b: &[u8]) {
        // As in `text`: a count that does not fit makes a message `finish` refuses.
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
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
    fn finish(self) -> Option<Vec<u8>> {
        self.finish_within(MAX_LEN)
    }
    fn finish_within(mut self, max: usize) -> Option<Vec<u8>> {
        let n = self.0.len();
        if n > max {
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
        ClientMsg::ImportUserWords { .. } => T_IMPORT_USER_WORDS,
        ClientMsg::InspectReading { .. } => T_INSPECT_READING,
    };
    let room = match m {
        ClientMsg::Hello { app_id: text, .. }
        | ClientMsg::Key { left_context: text, .. }
        | ClientMsg::SetApp { app_id: text, .. }
        | ClientMsg::InsertSymbol { symbol_utf16: text, .. } => NO_TEXT + text_room(text),
        ClientMsg::ImportUserWords { data, .. } => NO_TEXT + data.len(),
        ClientMsg::InspectReading { query, left_ctx } => NO_TEXT + query.len() + left_ctx.len(),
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
        ClientMsg::ImportUserWords { format, col_order, dry_run, data } => {
            e.u8(*format);
            e.u8(*col_order);
            e.flag(*dry_run);
            e.bytes(data);
            return e.finish_within(MAX_IMPORT_FRAME_LEN);
        }
        ClientMsg::InspectReading { query, left_ctx } => {
            e.bytes(query);
            e.bytes(left_ctx);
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
        ServerMsg::ImportUserWordsResult(_) => T_IMPORT_USER_WORDS_RESULT,
        ServerMsg::InspectReadingResult(_) => T_INSPECT_READING_RESULT,
    };
    let room = match m {
        ServerMsg::Out(o) => out_room(o),
        ServerMsg::Polled(p) => polled_room(p),
        ServerMsg::Diag { text, .. } => NO_TEXT + text_room(text),
        ServerMsg::UserWords(u) => user_words_room(u),
        ServerMsg::ImportUserWordsResult(r) => import_result_room(r),
        ServerMsg::InspectReadingResult(r) => r.room(),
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
        ServerMsg::ImportUserWordsResult(r) => {
            e.u8(r.code);
            e.u32(r.valid_new);
            e.u32(r.duplicate);
            e.u32(r.invalid);
            e.u32(r.over_cap);
            e.flag(r.applied);
            e.u16(r.errors.len() as u16);
            for (line, reason) in &r.errors {
                e.u32(*line);
                e.u32(*reason);
            }
        }
        ServerMsg::InspectReadingResult(r) => {
            e.u8(r.code);
            e.u8(r.learned_byte());
            e.flag(r.truncated);
            // As for the words above: what the two counts cannot hold does not fit in MAX_LEN either.
            e.u16(r.groups.len() as u16);
            for g in &r.groups {
                e.text(&g.reading);
                e.u16(g.candidates.len() as u16);
                for c in &g.candidates {
                    e.text(&c.word);
                    e.u32(c.rank);
                    e.u8(c.source);
                    e.u32(c.rule_flags);
                    e.u8(c.context_match);
                    e.u64(c.base_score.to_bits());
                    e.u64(c.effective_score.to_bits());
                    e.u64(c.learned_weight.to_bits());
                    e.u64(c.last_used_day as u64);
                }
            }
        }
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
    /// A number, not one of the values that are none.
    fn finite(&mut self) -> Option<f64> {
        Some(f64::from_bits(self.u64()?)).filter(|n| n.is_finite())
    }
    /// Bytes behind their count, still in the message: refuses counts above `max` before anyone copies them.
    fn bytes_bounded(&mut self, max: usize) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        if n > max {
            return None;
        }
        self.take(n)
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
    fn import_result(&mut self) -> Option<ImportUserWordsResult> {
        let mut r = ImportUserWordsResult {
            code: self.u8()?,
            valid_new: self.u32()?,
            duplicate: self.u32()?,
            invalid: self.u32()?,
            over_cap: self.u32()?,
            applied: self.flag()?,
            errors: Vec::new(),
        };
        let n = usize::from(self.u16()?);
        // Before anything is allocated for them.
        if n > user_words::IMPORT_ERRORS_MAX || n > self.0.len() / 8 {
            return None;
        }
        r.errors = (0..n).map(|_| Some((self.u32()?, self.u32()?))).collect::<Option<_>>()?;
        r.known().then_some(r)
    }
    fn inspect_result(&mut self) -> Option<InspectReadingResult> {
        let code = self.u8().filter(|&c| inspect::code_ok(c))?;
        let (learning_read, learning_unavailable) = InspectReadingResult::learned_of(self.u8()?)?;
        let truncated = self.flag()?;
        let n = usize::from(self.u16()?);
        // Before anything is allocated for them; a failure has nothing else to say.
        if n > inspect::GROUPS_MAX || n > self.0.len() / inspect::GROUP_ROOM || (code != inspect::DONE && (n != 0 || truncated)) {
            return None;
        }
        let mut r = Zeroed::new(InspectReadingResult { code, learning_read, learning_unavailable, truncated, groups: Vec::with_capacity(n) });
        let mut left = inspect::CANDS_MAX;
        for _ in 0..n {
            let reading = self.checked_text(inspect::READING_MAX_UTF16, inspect::reading_ok)?;
            let n = usize::from(self.u16()?);
            if n > left || n > self.0.len() / inspect::CAND_ROOM {
                return None;
            }
            left -= n;
            r.groups.push(InspectGroup { reading: reading.into_inner(), candidates: Vec::with_capacity(n) });
            for _ in 0..n {
                let c = self.inspect_candidate()?;
                r.groups.last_mut()?.candidates.push(c);
            }
        }
        Some(r.into_inner())
    }
    fn inspect_candidate(&mut self) -> Option<InspectCandidate> {
        let word = self.checked_text(inspect::WORD_MAX_UTF16, inspect::word_ok)?;
        let mut c = InspectCandidate {
            word: Vec::new(),
            rank: self.u32().filter(|&r| r != 0)?,
            source: self.u8().filter(|&s| s <= inspect::SRC_MAX)?,
            rule_flags: self.u32().filter(|&f| f & !inspect::RULES_MASK == 0)?,
            context_match: self.u8().filter(|&c| c <= inspect::CTX_MAX)?,
            base_score: self.finite()?,
            effective_score: self.finite()?,
            learned_weight: self.finite()?,
            last_used_day: self.u64()? as i64,
        };
        c.word = word.into_inner();
        Some(c)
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
pub fn read_frame(bad: u32, read: impl FnMut(&mut [u8]) -> Result<(), (u32, usize)>) -> Result<Vec<u8>, (u32, usize)> {
    read_frame_allowing_import(false, bad, read)
}

/// `read_frame` for the host. With `allow_import`, which only a client that may send one gets (docs/spec/windows-tip.md §5.5), a message that announces more
/// than `MAX_LEN` is taken up to `MAX_IMPORT_FRAME_LEN` when its header says that it is an `ImportUserWords` of this protocol. The header is read, and
/// nothing is allocated, before that is known: any other message that long costs its sender the connection after at most `HEADER_LEN` bytes.
pub fn read_frame_allowing_import(allow_import: bool, bad: u32, mut read: impl FnMut(&mut [u8]) -> Result<(), (u32, usize)>) -> Result<Vec<u8>, (u32, usize)> {
    let mut head = [0u8; HEADER_LEN];
    read(&mut head[..4])?;
    let n = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let mut have = 4;
    if frame_len([head[0], head[1], head[2], head[3]]).is_none() {
        if !allow_import || !(MAX_LEN + 1..=MAX_IMPORT_FRAME_LEN).contains(&n) {
            return Err((bad, have));
        }
        read(&mut head[have..]).map_err(|(code, got)| (code, have + got))?;
        have = HEADER_LEN;
        if !may_be_long(u16::from_le_bytes([head[4], head[5]]), u16::from_le_bytes([head[6], head[7]])) {
            return Err((bad, have));
        }
    }
    let mut f = Zeroed::new(vec![0u8; n]);
    f[..have].copy_from_slice(&head[..have]);
    read(&mut f[have..]).map_err(|(code, got)| (code, have + got))?;
    Ok(f.into_inner())
}

/// Whether a message to the host with this header may be longer than `MAX_LEN`.
const fn may_be_long(proto: u16, ty: u16) -> bool {
    proto == PROTO && ty == T_IMPORT_USER_WORDS
}

/// The header of one complete message; `len` must equal the number of bytes given.
pub fn header(frame: &[u8]) -> Option<Header> {
    header_within(frame, MAX_LEN)
}

/// `header` of a message to the host: the one that may be longer than `MAX_LEN` is.
fn client_header(frame: &[u8]) -> Option<Header> {
    let h = header_within(frame, MAX_IMPORT_FRAME_LEN)?;
    (frame.len() <= MAX_LEN || may_be_long(h.proto, h.ty)).then_some(h)
}

fn header_within(frame: &[u8], max: usize) -> Option<Header> {
    let mut d = Dec(frame);
    let len = d.u32()? as usize;
    if len != frame.len() || !(HEADER_LEN..=max).contains(&len) {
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
    let h = client_header(frame)?;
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
        T_IMPORT_USER_WORDS => {
            let format = d.u8().filter(|&f| f <= user_words::IMPORT_FORMAT_CSV)?;
            let col_order = d.u8().filter(|&c| c <= user_words::IMPORT_COLS_WORD_READING)?;
            let dry_run = d.flag()?;
            let data = d.bytes_bounded(user_words::IMPORT_MAX_BYTES).filter(|b| !b.is_empty())?;
            ClientMsg::ImportUserWords { format, col_order, dry_run, data: Zeroed::new(data.to_vec()) }
        }
        T_INSPECT_READING => {
            let (query, left_ctx) = (d.bytes_bounded(inspect::QUERY_MAX)?, d.bytes_bounded(inspect::LEFT_MAX)?);
            if !inspect::asked_ok(query, left_ctx) {
                return None;
            }
            ClientMsg::InspectReading { query: query.to_vec(), left_ctx: left_ctx.to_vec() }
        }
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
        T_IMPORT_USER_WORDS_RESULT => ServerMsg::ImportUserWordsResult(d.import_result()?),
        T_INSPECT_READING_RESULT => ServerMsg::InspectReadingResult(d.inspect_result()?),
        _ => return None,
    };
    d.end(h.seq, m)
}

/// What the host does with one message of a connection.
pub enum Accept {
    Msg(u64, ClientMsg),
    /// The first message is a `Hello` of a protocol version this host does not speak: answer `Refuse { 1 }` (with this seq), then drop the connection.
    VersionMismatch(u64),
    /// Drop the connection without an answer.
    Drop,
}

/// The host's side of one connection: the first message is a `Hello`, there is exactly one, and its protocol version is the connection's to the end.
/// `default()` takes only the current version; `accepting` also takes old ones. Whoever takes a message out of it zeroes its text (`wipe::Zeroed`).
#[derive(Default)]
pub struct HostSession {
    old: &'static [OldWire],
    ver: Option<WireVer>,
}

impl HostSession {
    /// A connection that may also speak the protocols in `old` (WIN-PROTO-COMPAT §4.1).
    pub const fn accepting(old: &'static [OldWire]) -> Self {
        Self { old, ver: None }
    }

    /// The protocol of the connection, which every answer to it must be written in (`compat::to_wire`). Before an accepted `Hello` it is this
    /// build's own, the one `Refuse { 1 }` carries.
    pub fn version(&self) -> WireVer {
        self.ver.unwrap_or(WireVer::V21)
    }

    /// Whether the version of the connection lets it write learned choices (`OldWire::learn_write`). It is one condition more, never a grant: this
    /// build's own version always has it, an old one what its row says, and one without a row does not.
    pub fn learn_write(&self) -> bool {
        let ver = self.version();
        !ver.is_old() || self.old.iter().any(|w| w.ver == ver && w.learn_write)
    }

    pub fn accept(&mut self, frame: &[u8]) -> Accept {
        let Some(h) = client_header(frame) else { return Accept::Drop };
        let ver = match self.ver {
            Some(ver) => ver,
            None if h.ty != T_HELLO => return Accept::Drop,
            None if h.proto == PROTO => WireVer::V21,
            None => match self.old.iter().find(|w| w.proto == h.proto) {
                Some(w) => w.ver,
                None => return Accept::VersionMismatch(h.seq),
            },
        };
        match decode_client_as(ver, frame) {
            Some((_, m @ ClientMsg::Hello { .. })) if self.ver.is_some() => {
                drop(Zeroed::new(m));
                Accept::Drop
            }
            Some((seq, m)) => {
                self.ver = Some(ver);
                Accept::Msg(seq, m)
            }
            None => Accept::Drop,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn cfg() -> ClientConfig {
        ClientConfig {
            config_gen: 7,
            key_scheme: 1,
            layout: 0,
            punct_layout: 1,
            half_punct_mask: settings::HALF_PUNCT_DEFAULT_MASK,
            english: true,
            shift_toggle: true,
            shift_side: 2,
            cjk_spacing: true,
            prediction: true,
            browser_first_syllable: true,
            abbreviation: false,
            candidate_vertical: true,
            profile_mode: 2,
            diag_log: true,
            rerank_levels_mask: 7,
            learning_status_flags: 1,
            demote_sensitive: true,
            rerank: true,
            loaded_packs_mask: 0x1D,
            app_chat_state: APP_CHAT_CHAT,
            update_avail: (1, 2, 3),
            candidate_size: 1,
            ctrl_punct: true,
            space_behavior: 1,
            simplified_output: true,
            shift_punct: 1,
            ctrl_punct_mode: 2,
        }
    }

    fn out() -> Out {
        Out {
            config_gen: 3,
            ran: true,
            core_error: false,
            took_over: true,
            handled: true,
            pending: true,
            pred_pending: false,
            full_width: false,
            commit: w("你好"),
            preedit: w("ㄋㄧ"),
            cursor_utf16: 2,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: vec![],
        }
    }

    /// An `Out` with a candidate window open: `n` candidates of one character each, the second selected, the window at `first` of `total`.
    fn open_out(n: usize, first: u32, total: u32) -> Out {
        let mut o = out();
        o.candidates = (0..n).map(|i| vec![0x4e00 + i as u16]).collect();
        o.candidate_selected = 1.min(n as i32 - 1);
        o.candidate_first = first;
        o.candidate_total = total;
        o.candidate_vertical = 1;
        o
    }

    fn clients() -> Vec<ClientMsg> {
        vec![
            ClientMsg::Hello { build_hash: BUILD_HASH, pid: 1234, tid: 5678, app_id: w("notepad.exe") },
            ClientMsg::Key { ctx: u64::MAX, key: Key { kind: 1, ch: 's' as u32, modifiers: 1 | 2 | 16 }, allow_learning: true, left_context: w("前面文字") },
            ClientMsg::Release { ctx: 7 },
            ClientMsg::Reset { ctx: 0 },
            ClientMsg::Poll { ctx: u64::MAX - 1, snap: 0 },
            ClientMsg::Poll { ctx: 3, snap: u64::MAX },
            ClientMsg::GetConfig,
            ClientMsg::Pick { ctx: 9, index: 2, allow_learning: true },
            ClientMsg::Pick { ctx: 9, index: 2, allow_learning: false },
            ClientMsg::SetAscii { ctx: 9, on: true, allow_learning: true },
            ClientMsg::SetAscii { ctx: 9, on: false, allow_learning: false },
            ClientMsg::GetDiag,
            ClientMsg::ClearLearning,
            ClientMsg::Page { ctx: 9, delta: -1 },
            ClientMsg::Page { ctx: 9, delta: 1 },
            ClientMsg::MenuAction { action: MenuAction::SetLayoutStandard as u8 },
            ClientMsg::MenuAction { action: MenuAction::ToggleThisAppChat as u8 },
            ClientMsg::MenuAction { action: MenuAction::OpenUpdatePage as u8 },
            ClientMsg::MenuAction { action: MenuAction::ToggleSimplifiedOutput as u8 },
            ClientMsg::SetApp { ctx: 9, app_id: w("org.telegram.desktop") },
            ClientMsg::SetApp { ctx: u64::MAX, app_id: vec![] },
            ClientMsg::SetFullWidth { ctx: 9, on: true },
            ClientMsg::SetFullWidth { ctx: 9, on: false },
            ClientMsg::InsertSymbol { ctx: 9, symbol_utf16: w("，"), allow_learning: true },
            ClientMsg::InsertSymbol { ctx: 9, symbol_utf16: w("😀"), allow_learning: false },
            ClientMsg::ListUserWords { offset: 256, limit: 256 },
            ClientMsg::ListUserWords { offset: 0, limit: 0 },
            ClientMsg::RemoveUserWord { version: u64::MAX, index: 3 },
            ClientMsg::DiscardUnreadable { version: 7, what: user_words::DISCARD_LINES },
            ClientMsg::DiscardUnreadable { version: 0, what: user_words::DISCARD_CORRUPT },
            ClientMsg::ClearUserWords,
            ClientMsg::ImportUserWords { format: user_words::IMPORT_FORMAT_CSV, col_order: user_words::IMPORT_COLS_WORD_READING, dry_run: true, data: "意義,ㄧˋ ㄧˋ\n".as_bytes().to_vec().into() },
            ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run: false, data: vec![0xFF].into() },
            ClientMsg::InspectReading { query: "ㄧˋ".as_bytes().to_vec(), left_ctx: vec![] },
            ClientMsg::InspectReading { query: "意義".as_bytes().to_vec(), left_ctx: "有".as_bytes().to_vec() },
        ]
    }

    fn snapshot() -> Out {
        Out { took_over: false, commit: vec![], preedit: w("我等一下再過去"), cursor_utf16: 7, ..out() }
    }

    fn servers() -> Vec<ServerMsg> {
        let mut with_candidates = out();
        with_candidates.candidates = vec![w("你"), w("尼"), w("妳")];
        with_candidates.candidate_selected = 2;
        with_candidates.candidate_first = 9;
        with_candidates.candidate_total = 30;
        with_candidates.candidate_vertical = 1;
        vec![
            ServerMsg::Welcome { build_hash: 42, config: cfg() },
            ServerMsg::Refuse { reason: REFUSE_LIMIT },
            ServerMsg::NotReady,
            ServerMsg::Busy,
            ServerMsg::Out(out()),
            ServerMsg::Out(with_candidates),
            ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Idle }),
            ServerMsg::Polled(Polled { config_gen: 2, pending: true, pred_pending: false, what: PollResult::Idle }),
            ServerMsg::Polled(Polled { config_gen: 3, pending: true, pred_pending: true, what: PollResult::Running }),
            ServerMsg::Polled(Polled { config_gen: 4, pending: true, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: snapshot() } }),
            ServerMsg::Polled(Polled { config_gen: 5, pending: false, pred_pending: true, what: PollResult::Snapshot { snap: u64::MAX, out: snapshot() } }),
            ServerMsg::Config(cfg()),
            ServerMsg::Diag { clear_gen: 3, empty: true, text: vec![] },
            ServerMsg::Diag { clear_gen: 4, empty: false, text: w("line1\nline2\n") },
            ServerMsg::Cleared { ok: false },
            ServerMsg::Cleared { ok: true },
            ServerMsg::UserWords(UserWords::default()),
            ServerMsg::UserWords(UserWords {
                status: Status { version: u64::MAX, state: 1, reason: 0, total: 2, unreadable: 1, has_corrupt: true },
                items: vec![
                    UserWord { unfinished: false, reading: w("ㄩㄝˋ ㄒㄧㄣ"), word: w("閱心") },
                    UserWord { unfinished: true, reading: w("ㄐㄧˊ ㄍㄜ˙"), word: w("𠮷個") },
                ],
            }),
            ServerMsg::UserWordsDone { code: user_words::DONE },
            ServerMsg::UserWordsDone { code: user_words::STALE },
            ServerMsg::ImportUserWordsResult(ImportUserWordsResult { code: 0, valid_new: 3, duplicate: 1, invalid: 70, over_cap: 2, applied: false, errors: vec![(1, 4), (9, 5)] }),
            ServerMsg::ImportUserWordsResult(ImportUserWordsResult::failed(user_words::IMPORT_NOT_NOW)),
            ServerMsg::InspectReadingResult(InspectReadingResult::failed(inspect::NO_MODEL, true)),
            ServerMsg::InspectReadingResult(InspectReadingResult {
                code: 0,
                learning_read: false,
                learning_unavailable: true,
                truncated: true,
                groups: vec![InspectGroup {
                    reading: w("ㄧˋ"),
                    candidates: vec![InspectCandidate {
                        word: w("意"),
                        rank: 1,
                        source: 0,
                        rule_flags: 0,
                        context_match: 0,
                        base_score: -3.5,
                        effective_score: -3.25,
                        learned_weight: 0.0,
                        last_used_day: 0,
                    }],
                }],
            }),
        ]
    }

    fn set_proto(frame: &mut [u8], p: u16) {
        frame[4..6].copy_from_slice(&p.to_le_bytes());
    }

    #[test]
    fn every_type_round_trips() {
        for (i, m) in clients().iter().enumerate() {
            let f = encode_client(i as u64 + 9, m).unwrap();
            assert!(frame_len(f[..4].try_into().unwrap()) == Some(f.len()));
            let (seq, back) = decode_client(&f).expect("client message decodes");
            assert!(seq == i as u64 + 9 && back == *m, "client message {i}");
        }
        for (i, m) in servers().iter().enumerate() {
            let f = encode_server(i as u64, m).unwrap();
            let (seq, back) = decode_server(&f).expect("server message decodes");
            assert!(seq == i as u64 && back == *m, "server message {i}");
        }
    }

    #[test]
    fn length_bounds_are_checked_before_anything_else() {
        assert!(frame_len(15u32.to_le_bytes()).is_none());
        assert!(frame_len(16u32.to_le_bytes()) == Some(16));
        assert!(frame_len((64 * 1024u32).to_le_bytes()) == Some(65536));
        assert!(frame_len((64 * 1024 + 1u32).to_le_bytes()).is_none());
        assert!(frame_len(u32::MAX.to_le_bytes()).is_none());
        let mut f = encode_client(1, &ClientMsg::Release { ctx: 1 }).unwrap();
        f.push(0);
        assert!(header(&f).is_none() && decode_client(&f).is_none());
        let mut big = out();
        big.commit = vec![0x4f60; 33 * 1024];
        assert!(encode_server(1, &ServerMsg::Out(big)).is_none());
    }

    #[test]
    fn truncated_or_padded_bodies_are_refused() {
        for m in clients() {
            let f = encode_client(1, &m).unwrap();
            for cut in HEADER_LEN..f.len() {
                let mut g = f[..cut].to_vec();
                g[..4].copy_from_slice(&(cut as u32).to_le_bytes());
                assert!(decode_client(&g).is_none(), "truncated client body refused");
            }
            let mut g = f.clone();
            g.push(0);
            let n = g.len() as u32;
            g[..4].copy_from_slice(&n.to_le_bytes());
            assert!(decode_client(&g).is_none(), "trailing byte refused");
        }
        for m in servers() {
            let f = encode_server(1, &m).unwrap();
            for cut in HEADER_LEN..f.len() {
                let mut g = f[..cut].to_vec();
                g[..4].copy_from_slice(&(cut as u32).to_le_bytes());
                assert!(decode_server(&g).is_none(), "truncated server body refused");
            }
            let mut g = f.clone();
            g.push(0);
            let n = g.len() as u32;
            g[..4].copy_from_slice(&n.to_le_bytes());
            assert!(decode_server(&g).is_none(), "trailing byte refused");
        }
    }

    #[test]
    fn types_are_white_listed_per_direction() {
        for m in servers() {
            assert!(decode_client(&encode_server(1, &m).unwrap()).is_none());
        }
        for m in clients() {
            assert!(decode_server(&encode_client(1, &m).unwrap()).is_none());
        }
        let mut f = encode_client(1, &ClientMsg::Reset { ctx: 1 }).unwrap();
        f[6..8].copy_from_slice(&99u16.to_le_bytes());
        assert!(decode_client(&f).is_none());
    }

    #[test]
    fn proto_21_version_and_refuse_and_pushed() {
        assert!(PROTO == 21);
        // Frozen Refuse layout: header + u32.
        let f = encode_server(7, &ServerMsg::Refuse { reason: REFUSE_PROTO }).unwrap();
        let mut want = vec![20, 0, 0, 0, 21, 0, 0x82, 0];
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        assert!(f == want);
        // Earlier (4..=20) and later (22) PROTO Hello gets VersionMismatch (Refuse { 1 }), and a PROTO 21 client reads their Refuse { 1 }.
        for old_proto in (4u16..=20u16).chain([22u16]) {
            let mut hello = encode_client(9, &ClientMsg::Hello { build_hash: 1, pid: 2, tid: 3, app_id: vec![] }).unwrap();
            set_proto(&mut hello, old_proto);
            assert!(matches!(HostSession::default().accept(&hello), Accept::VersionMismatch(9)));
            let mut refuse = f.clone();
            set_proto(&mut refuse, old_proto);
            assert!(decode_server(&refuse) == Some((7, ServerMsg::Refuse { reason: REFUSE_PROTO })));
        }
        // T_PUSHED rejected at both ends.
        for body in [&[][..], &[1, 2, 3][..]] {
            let mut f = encode_server(1, &ServerMsg::Busy).unwrap();
            f[6..8].copy_from_slice(&T_PUSHED.to_le_bytes());
            f.extend_from_slice(body);
            let n = f.len() as u32;
            f[..4].copy_from_slice(&n.to_le_bytes());
            assert!(header(&f).is_some() && decode_server(&f).is_none());
            assert!(decode_client(&f).is_none());
        }
    }

    /// WIN-PUNCT-KEYPAD-1 (§2.3, `[F2]`, `[F5]`): `T_INSERT_SYMBOL` strict validation for `allow_learning`,
    /// surrogate pairs, length bounds, lone surrogates, C0/DEL/C1 controls, U+2028/U+2029, and BiDi controls.
    #[test]
    fn proto_19_insert_symbol_strict_validation() {
        assert_eq!(T_INSERT_SYMBOL, 0x0F);
        for allow_learning in [false, true] {
            for sym in ["，", "😀", "⋯", "😀😀😀😀😀😀😀😀"] {
                let m = ClientMsg::InsertSymbol {
                    ctx: 0x0102_0304_0506_0708,
                    symbol_utf16: w(sym),
                    allow_learning,
                };
                let f = encode_client(19, &m).unwrap();
                assert_eq!(header(&f).unwrap().ty, T_INSERT_SYMBOL);
                assert!(decode_client(&f) == Some((19, m)));
                // Flag values 2..=255 rejected.
                let mut bad_flag = f.clone();
                *bad_flag.last_mut().unwrap() = 2;
                assert!(decode_client(&bad_flag).is_none(), "InsertSymbol flag=2 refused");
            }
        }
        // Reject empty, > 8 scalars, > 16 UTF-16 units, lone surrogates, C0, DEL, C1 (U+0085), U+2028/U+2029, BiDi (U+202E, U+2066).
        let bad_syms: Vec<Vec<u16>> = vec![
            vec![],
            w("123456789"),
            vec![0xD83D, 0xDE00].repeat(9),
            vec![0xD800],
            vec![0xDC00],
            vec![0xD83D, 0x0041],
            vec![0x0000],
            w("\n"),
            vec![0x007F],
            vec![0x0085],
            vec![0x009F],
            vec![0x2028],
            vec![0x2029],
            vec![0x202A],
            vec![0x202E],
            vec![0x2066],
            vec![0x2069],
        ];
        for bad in bad_syms {
            assert!(!symbol_utf16_ok(&bad), "symbol_utf16_ok must reject invalid input");
            let f = encode_client(
                20,
                &ClientMsg::InsertSymbol { ctx: 1, symbol_utf16: bad, allow_learning: false },
            )
            .unwrap();
            assert!(decode_client(&f).is_none(), "decode_client must reject invalid InsertSymbol");
        }
    }

    /// WIN-S1-FW-CAPSHIFT-1 (SEC-06): `T_SET_FULL_WIDTH` exact 9-byte body with strict `0 | 1` flag,
    /// and `Out.full_width` strict `0 | 1` flag immediately after `pred_pending` (body offset 14).
    #[test]
    fn proto_18_set_full_width_and_out_full_width_strict_validation() {
        assert_eq!(T_SET_FULL_WIDTH, 14);
        for on in [false, true] {
            let m = ClientMsg::SetFullWidth { ctx: 0x0102_0304_0506_0708, on };
            let f = encode_client(11, &m).unwrap();
            assert_eq!(f.len(), HEADER_LEN + 9, "T_SET_FULL_WIDTH body is exactly 9 bytes");
            assert_eq!(header(&f).unwrap().ty, T_SET_FULL_WIDTH);
            assert_eq!(f[HEADER_LEN + 8], u8::from(on));
            assert!(decode_client(&f) == Some((11, m)));

            // Truncated (0..9 bytes) rejected.
            for cut in HEADER_LEN..f.len() {
                let mut g = f[..cut].to_vec();
                let n = g.len() as u32;
                g[..4].copy_from_slice(&n.to_le_bytes());
                assert!(decode_client(&g).is_none(), "truncated T_SET_FULL_WIDTH ({cut}) refused");
            }
            // Trailing byte rejected.
            let mut long = f.clone();
            long.push(0);
            let n = long.len() as u32;
            long[..4].copy_from_slice(&n.to_le_bytes());
            assert!(decode_client(&long).is_none(), "trailing byte on T_SET_FULL_WIDTH refused");
            // Flag values 2..=255 rejected.
            for bad_flag in 2u8..=255u8 {
                let mut bad = f.clone();
                bad[HEADER_LEN + 8] = bad_flag;
                assert!(decode_client(&bad).is_none(), "T_SET_FULL_WIDTH flag={bad_flag} refused");
            }
        }

        // Out.full_width round-trip for both false and true, and flag 2..=255 rejected (offset 14 after config_gen[8] + 6 flags).
        for fw in [false, true] {
            let mut o = out();
            o.full_width = fw;
            let f = encode_server(12, &ServerMsg::Out(o.clone())).unwrap();
            assert_eq!(f[HEADER_LEN + 14], u8::from(fw), "Out.full_width sits at body offset 14");
            assert!(decode_server(&f) == Some((12, ServerMsg::Out(o))));
            if fw {
                for bad_flag in 2u8..=255u8 {
                    let mut bad = f.clone();
                    bad[HEADER_LEN + 14] = bad_flag;
                    assert!(decode_server(&bad).is_none(), "Out.full_width flag={bad_flag} refused");
                }
            }
        }
    }

    /// #496: `Out.user_word_marking` and `Out.user_word_result` are the last two bytes of the fixed header, at body offsets 58 and 59. A value out of range
    /// is refused when it is read; what cannot go together is refused by `out_ok`, and a snapshot has no result.
    #[test]
    fn out_carries_the_mark_and_its_result_at_the_end_of_its_fixed_header() {
        let marked = Out { user_word_marking: true, active_span_utf16_len: 1, took_over: false, commit: vec![], ..out() };
        let said = |result| Out { user_word_result: result, ..out() };
        let snapshot = |out| ServerMsg::Polled(Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out } });
        for (m, at) in [(ServerMsg::Out(marked.clone()), 58), (snapshot(marked.clone()), 19 + 58)] {
            let f = encode_server(12, &m).unwrap();
            assert_eq!(f[HEADER_LEN + at..][..2], [1, 0], "at body offset {at}");
            assert!(decode_server(&f) == Some((12, m)));
            for v in 0..=u8::MAX {
                for (offset, max) in [(at, 1), (at + 1, 7)] {
                    let mut g = f.clone();
                    g[HEADER_LEN + offset] = v;
                    assert_eq!(decode_server(&g).is_some(), v <= max, "{v} at {offset}");
                }
            }
        }
        for result in 0..=u8::MAX {
            let o = said(result);
            assert_eq!(out_ok(&o), result <= 7, "result {result}");
            assert_eq!(snapshot_ok(&Out { took_over: false, commit: vec![], ..o.clone() }), result == 0, "result {result} in a snapshot");
            if result <= 7 {
                let f = encode_server(12, &ServerMsg::Out(o.clone())).unwrap();
                assert!(f[HEADER_LEN + 59] == result && decode_server(&f) == Some((12, ServerMsg::Out(o))));
            }
            assert_eq!(out_ok(&Out { user_word_result: result, ..marked.clone() }), result == 0, "marked, with result {result}");
        }
        assert!(out_ok(&marked) && snapshot_ok(&marked));
        let row = Out { candidates: vec![w("他")], candidate_total: 1, ..marked.clone() };
        assert!(out_ok(&row) && snapshot_ok(&row), "a prediction row may be there beside the mark");
        assert!(!out_ok(&Out { active_span_utf16_len: 0, ..marked.clone() }), "nothing is marked");
        assert!(!out_ok(&Out { user_word_marking: true, active_span_utf16_len: 1, ..open_out(9, 0, 9) }), "a mark and a window");
    }

    /// #477: `Out.candidate_keys` is one byte at body offset 57 of the fixed header, in an `Out` and in a snapshot; 0 and 1 round-trip and
    /// anything else is refused when it is read and by `out_ok`.
    #[test]
    fn out_carries_candidate_keys_in_its_fixed_header() {
        for keys in 0u8..=settings::SELECTION_KEYS_MAX {
            let mut o = open_out(9, 0, 9);
            o.candidate_keys = keys;
            assert!(out_ok(&o), "candidate_keys={keys}");
            let snap = Out { took_over: false, commit: vec![], candidate_selected: 0, ..o.clone() };
            let polled = Polled { config_gen: 1, pending: false, pred_pending: false, what: PollResult::Snapshot { snap: 1, out: snap } };
            // The snapshot's `Out` starts after its own 19 bytes.
            for (m, at) in [(ServerMsg::Out(o), 57), (ServerMsg::Polled(polled), 19 + 57)] {
                let f = encode_server(12, &m).unwrap();
                assert_eq!(f[HEADER_LEN + at], keys, "candidate_keys sits at body offset {at}");
                assert!(decode_server(&f) == Some((12, m)));
                for v in 0..=u8::MAX {
                    let mut g = f.clone();
                    g[HEADER_LEN + at] = v;
                    assert_eq!(decode_server(&g).is_some(), v <= 1, "candidate_keys={v}");
                }
            }
        }
        for bad in 2..=u8::MAX {
            assert!(!out_ok(&Out { candidate_keys: bad, ..open_out(9, 0, 9) }), "candidate_keys={bad}");
        }
    }

    /// LINUX-C4C5 revision 3 (a): `Pick` and `SetAscii` end with the `allow_learning` byte; both values round-trip, the byte
    /// is strictly 0 or 1, and a body one byte short (the PROTO 9 layout) or one byte long is refused.
    #[test]
    fn pick_and_set_ascii_carry_allow_learning() {
        for allow_learning in [false, true] {
            for (m, body) in [
                (ClientMsg::Pick { ctx: 3, index: 1, allow_learning }, 8 + 4 + 1),
                (ClientMsg::SetAscii { ctx: 3, on: true, allow_learning }, 8 + 1 + 1),
            ] {
                let f = encode_client(5, &m).unwrap();
                assert_eq!(f.len(), HEADER_LEN + body);
                assert_eq!(f[f.len() - 1], u8::from(allow_learning));
                assert!(decode_client(&f) == Some((5, m)));
                let mut short = f[..f.len() - 1].to_vec();
                let n = short.len() as u32;
                short[..4].copy_from_slice(&n.to_le_bytes());
                assert!(decode_client(&short).is_none(), "a body without the flag is refused");
                let mut long = f.clone();
                long.push(u8::from(allow_learning));
                let n = long.len() as u32;
                long[..4].copy_from_slice(&n.to_le_bytes());
                assert!(decode_client(&long).is_none(), "a body with a byte more is refused");
                let mut two = f.clone();
                *two.last_mut().unwrap() = 2;
                assert!(decode_client(&two).is_none(), "the flag is 0 or 1");
            }
        }
    }

    #[test]
    fn page_and_menu_action_tags_are_distinct_and_menu_action_is_closed_enum() {
        assert_eq!(T_PAGE, 0x0B);
        assert_eq!(T_MENU_ACTION, 0x0C);
        assert_ne!(T_PAGE, T_MENU_ACTION);

        // T_PAGE and T_MENU_ACTION round-trip independently without colliding.
        let fp = encode_client(10, &ClientMsg::Page { ctx: 42, delta: -1 }).unwrap();
        assert_eq!(header(&fp).unwrap().ty, T_PAGE);
        assert!(decode_client(&fp) == Some((10, ClientMsg::Page { ctx: 42, delta: -1 })));

        for action in 0..=MenuAction::MAX {
            assert!(MenuAction::from_u8(action).is_some(), "valid MenuAction {action}");
            let fm = encode_client(100 + u64::from(action), &ClientMsg::MenuAction { action }).unwrap();
            assert_eq!(header(&fm).unwrap().ty, T_MENU_ACTION);
            assert_eq!(fm.len(), HEADER_LEN + 1);
            assert!(decode_client(&fm) == Some((100 + u64::from(action), ClientMsg::MenuAction { action })));
        }
        for bad in (MenuAction::MAX + 1)..=u8::MAX {
            assert!(MenuAction::from_u8(bad).is_none(), "invalid MenuAction {bad}");
            let fm = encode_client(200, &ClientMsg::MenuAction { action: bad }).unwrap();
            assert!(decode_client(&fm).is_none(), "unknown MenuAction {bad} must be rejected at decode");
        }
    }

    #[test]
    fn client_config_rejects_every_out_of_range_field() {
        let base = cfg();
        assert!(decode_server(&encode_server(1, &ServerMsg::Config(base)).unwrap()).is_some());
        let mut flypy_cfg = base;
        flypy_cfg.layout = 2;
        assert!(decode_server(&encode_server(1, &ServerMsg::Config(flypy_cfg)).unwrap()).is_some());
        let mut pinyin_cfg = base;
        pinyin_cfg.layout = 3;
        assert!(decode_server(&encode_server(1, &ServerMsg::Config(pinyin_cfg)).unwrap()).is_some());
        for pl in [0u8, 1, 3] {
            let mut pl_cfg = base;
            pl_cfg.punct_layout = pl;
            let frame = encode_server(1, &ServerMsg::Config(pl_cfg)).unwrap();
            assert!(decode_server(&frame) == Some((1, ServerMsg::Config(pl_cfg))));
        }
        for sz in 0u8..=settings::CANDIDATE_SIZE_MAX {
            let mut sz_cfg = base;
            sz_cfg.candidate_size = sz;
            let frame = encode_server(1, &ServerMsg::Config(sz_cfg)).unwrap();
            assert_eq!(frame.len(), HEADER_LEN + 46, "ClientConfig body length since PROTO 20 is 46 bytes");
            assert_eq!(frame[HEADER_LEN + 40], sz, "candidate_size sits at body offset 40");
            assert!(decode_server(&frame) == Some((1, ServerMsg::Config(sz_cfg))));
        }
        for cp in [false, true] {
            for sb in 0u8..=settings::SPACE_BEHAVIOR_MAX {
                for so in [false, true] {
                    let mut c = base;
                    c.ctrl_punct = cp;
                    c.space_behavior = sb;
                    c.simplified_output = so;
                    let frame = encode_server(1, &ServerMsg::Config(c)).unwrap();
                    assert_eq!(frame.len(), HEADER_LEN + 46, "ClientConfig body length since PROTO 20 is 46 bytes");
                    assert_eq!(frame[HEADER_LEN + 41], u8::from(cp), "ctrl_punct sits at body offset 41");
                    assert_eq!(frame[HEADER_LEN + 42], sb, "space_behavior sits at body offset 42");
                    assert_eq!(frame[HEADER_LEN + 43], u8::from(so), "simplified_output sits at body offset 43");
                    assert!(decode_server(&frame) == Some((1, ServerMsg::Config(c))));
                }
            }
        }
        for sp in 0u8..=settings::SHIFT_PUNCT_MAX {
            for cm in 0u8..=settings::CTRL_PUNCT_MODE_MAX {
                let c = ClientConfig { shift_punct: sp, ctrl_punct_mode: cm, ..base };
                for (frame, m) in [ServerMsg::Config(c), ServerMsg::Welcome { build_hash: 1, config: c }].map(|m| (encode_server(1, &m).unwrap(), m)) {
                    assert_eq!(frame[frame.len() - 2..], [sp, cm], "shift_punct and ctrl_punct_mode end the body, in this order");
                    assert!(decode_server(&frame) == Some((1, m)));
                }
            }
        }
        // PROTO 17 widens loaded_packs_mask to a u32 holding 9 pack bits (0x000..=0x1FF).
        for mask in [0x00u32, 0x1F, 0x20, 0x40, 0x7F, 0x80, 0xFF, 0x100, 0x1FF] {
            let mut m_cfg = base;
            m_cfg.loaded_packs_mask = mask;
            let frame = encode_server(1, &ServerMsg::Config(m_cfg)).unwrap();
            assert!(decode_server(&frame) == Some((1, ServerMsg::Config(m_cfg))));
            let fw = encode_server(1, &ServerMsg::Welcome { build_hash: 1, config: m_cfg }).unwrap();
            assert!(decode_server(&fw) == Some((1, ServerMsg::Welcome { build_hash: 1, config: m_cfg })));
        }
        let bad: [fn(&mut ClientConfig); 25] = [
            |c| c.key_scheme = 2,
            |c| c.layout = 4,
            |c| c.punct_layout = 2,
            |c| c.punct_layout = 4,
            |c| c.punct_layout = 0xFF,
            |c| c.half_punct_mask = 0x0800_0000,
            |c| c.shift_side = 3,
            |c| c.profile_mode = 3,
            |c| c.rerank_levels_mask = 8,
            |c| c.learning_status_flags = 4,
            |c| c.learning_status_flags = 0x80,
            |c| c.app_chat_state = 3,
            |c| c.app_chat_state = 0xFF,
            |c| c.candidate_size = 3,
            |c| c.candidate_size = 0xFF,
            |c| c.space_behavior = 3,
            |c| c.space_behavior = 0xFF,
            |c| c.loaded_packs_mask = 0x200,
            |c| c.loaded_packs_mask = 0x3FF,
            |c| c.loaded_packs_mask = 0x8000_0000,
            |c| c.loaded_packs_mask = u32::MAX,
            |c| c.shift_punct = 2,
            |c| c.shift_punct = 0xFF,
            |c| c.ctrl_punct_mode = 3,
            |c| c.ctrl_punct_mode = 0xFF,
        ];
        for (i, mutate) in bad.iter().enumerate() {
            let mut c = base;
            mutate(&mut c);
            let f = encode_server(1, &ServerMsg::Config(c)).unwrap();
            assert!(decode_server(&f).is_none(), "bad ClientConfig {i}");
            let fw = encode_server(1, &ServerMsg::Welcome { build_hash: 1, config: c }).unwrap();
            assert!(decode_server(&fw).is_none(), "bad Welcome ClientConfig {i}");
        }
        // Invalid bool bytes in ClientConfig (english, shift_toggle, cjk_spacing, prediction, browser_first_syllable, abbreviation, candidate_vertical, diag_log, demote_sensitive, rerank, ctrl_punct, simplified_output).
        for offset in [15usize, 16, 18, 19, 20, 21, 22, 24, 27, 28, 41, 43] {
            let mut f = encode_server(1, &ServerMsg::Config(base)).unwrap();
            f[HEADER_LEN + offset] = 2;
            assert!(decode_server(&f).is_none(), "invalid bool at body offset {offset} in ClientConfig");
        }
    }

    #[test]
    fn bounded_strings_and_page_delta_and_diag_checks() {
        // Hello app_id > 256 or control char / lone surrogate rejected.
        let big_app = encode_client(1, &ClientMsg::Hello { build_hash: 1, pid: 1, tid: 1, app_id: vec![b'a' as u16; APP_ID_MAX_UTF16 + 1] }).unwrap();
        assert!(decode_client(&big_app).is_none(), "app_id > 256");
        for bad in [vec![0u16], vec![0xD800u16], w("a\nb"), w("a\u{2028}b"), w("a\u{2029}b")] {
            let f = encode_client(1, &ClientMsg::Hello { build_hash: 1, pid: 1, tid: 1, app_id: bad.clone() }).unwrap();
            assert!(decode_client(&f).is_none(), "bad app_id");
            let fk = encode_client(1, &ClientMsg::Key { ctx: 1, key: Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, allow_learning: false, left_context: bad.clone() }).unwrap();
            assert!(decode_client(&fk).is_none(), "bad left_context");
            let fa = encode_client(1, &ClientMsg::SetApp { ctx: 1, app_id: bad }).unwrap();
            assert!(decode_client(&fa).is_none(), "bad SetApp app_id");
        }
        let big_set_app = encode_client(1, &ClientMsg::SetApp { ctx: 1, app_id: vec![b'a' as u16; APP_ID_MAX_UTF16 + 1] }).unwrap();
        assert!(decode_client(&big_set_app).is_none(), "SetApp app_id > 256");
        let max_set_app = encode_client(1, &ClientMsg::SetApp { ctx: 1, app_id: vec![b'a' as u16; APP_ID_MAX_UTF16] }).unwrap();
        assert!(decode_client(&max_set_app).is_some(), "SetApp app_id == 256");
        assert_eq!(T_SET_APP, 0x0D);
        let big_left = encode_client(1, &ClientMsg::Key { ctx: 1, key: Key { kind: 1, ch: 'a' as u32, modifiers: 0 }, allow_learning: false, left_context: vec![0x4e00; LEFT_MAX_UTF16 + 1] }).unwrap();
        assert!(decode_client(&big_left).is_none(), "left_context > 256");
        // Page delta only -1 or +1.
        for bad_delta in [0i8, 2, -2, 127, -128] {
            let f = encode_client(1, &ClientMsg::Page { ctx: 1, delta: bad_delta }).unwrap();
            assert!(decode_client(&f).is_none(), "bad page delta {bad_delta}");
        }
        // Diag: empty=true with non-empty text, control char other than \n, lone surrogate, > 16384 rejected.
        let f_empty_nonempty = encode_server(1, &ServerMsg::Diag { clear_gen: 1, empty: true, text: w("x") }).unwrap();
        assert!(decode_server(&f_empty_nonempty).is_none(), "empty=true with text");
        let f_bad_ctrl = encode_server(1, &ServerMsg::Diag { clear_gen: 1, empty: false, text: w("ok\r\n") }).unwrap();
        assert!(decode_server(&f_bad_ctrl).is_none(), "CR control in diag");
        let f_surr = encode_server(1, &ServerMsg::Diag { clear_gen: 1, empty: false, text: vec![0xD800] }).unwrap();
        assert!(decode_server(&f_surr).is_none(), "lone surrogate in diag");
        let f_big = encode_server(1, &ServerMsg::Diag { clear_gen: 1, empty: false, text: vec![b'a' as u16; DIAG_MAX_UTF16 + 1] }).unwrap();
        assert!(decode_server(&f_big).is_none(), "diag > 16384");
    }

    #[test]
    fn cand_max_45_and_out_ok_strict_checks() {
        // 45 candidates allowed, 46 refused at decode.
        let f45 = encode_server(1, &ServerMsg::Out(open_out(CAND_MAX, 0, 100))).unwrap();
        assert!(decode_server(&f45).is_some());
        let mut o46 = open_out(CAND_MAX + 1, 0, 100);
        o46.candidate_selected = 0;
        let f46 = encode_server(1, &ServerMsg::Out(o46)).unwrap();
        assert!(decode_server(&f46).is_none(), "46 candidates refused at decode");

        // u32::MAX overflow and zero-len non-zero-start checks on english_run_utf16_*, active_span_utf16_*, and unfinished_span_utf16_*.
        let mut o = out();
        o.english_run_utf16_start = u32::MAX;
        o.english_run_utf16_len = 2;
        assert!(!out_ok(&o), "english_run u32 overflow refused");
        let mut o = out();
        o.active_span_utf16_start = u32::MAX;
        o.active_span_utf16_len = 2;
        assert!(!out_ok(&o), "active_span u32 overflow refused");
        let mut o = out();
        o.unfinished_span_utf16_start = u32::MAX;
        o.unfinished_span_utf16_len = 0;
        assert!(!out_ok(&o), "unfinished_span len==0 with non-zero start refused");
        let mut o = out();
        o.unfinished_span_utf16_start = 1;
        o.unfinished_span_utf16_len = 0;
        assert!(!out_ok(&o), "unfinished_span len==0 with start=1 refused");
        let mut o = out();
        o.unfinished_span_utf16_start = u32::MAX;
        o.unfinished_span_utf16_len = 1;
        assert!(!out_ok(&o), "unfinished_span u32 overflow refused");
        let mut o = out();
        o.unfinished_span_utf16_start = o.preedit.len() as u32;
        o.unfinished_span_utf16_len = 1;
        assert!(!out_ok(&o), "unfinished_span past end of preedit refused");
        let mut o = out();
        o.unfinished_span_utf16_start = 0;
        o.unfinished_span_utf16_len = o.preedit.len() as u32;
        assert!(out_ok(&o), "valid unfinished_span covering full preedit accepted");
        let f_unf = encode_server(1, &ServerMsg::Out(o.clone())).unwrap();
        assert!(decode_server(&f_unf) == Some((1, ServerMsg::Out(o))));

        // Empty candidates requires candidate_columns == 0.
        let mut o = out();
        o.candidate_columns = 9;
        assert!(!out_ok(&o), "empty candidates with columns != 0 refused");

        // Invalid candidate_vertical / candidate_columns.
        let mut o = out();
        o.candidate_vertical = 3;
        assert!(!out_ok(&o));
        let mut o = open_out(3, 0, 3);
        o.candidate_columns = 4;
        assert!(!out_ok(&o));
        o.candidate_columns = 3;
        assert!(out_ok(&o));
        o.candidate_columns = 9;
        assert!(out_ok(&o));

        // Passive prediction row checks (candidate_selected == -1 && !candidates.is_empty()).
        let mut pred = out();
        pred.candidates = vec![w("你好"), w("你們")];
        pred.candidate_selected = -1;
        pred.candidate_first = 0;
        pred.candidate_total = 2;
        pred.candidate_columns = 0;
        pred.candidate_vertical = 2;
        assert!(out_ok(&pred));
        pred.candidate_vertical = 0;
        assert!(out_ok(&pred));
        // Passive prediction row rejects candidate_vertical == 1.
        pred.candidate_vertical = 1;
        assert!(!out_ok(&pred), "passive pred row cannot have candidate_vertical == 1");
        // Passive prediction row rejects bad candidate string via cand_ok.
        let mut pred_bad = pred.clone();
        pred_bad.candidate_vertical = 2;
        pred_bad.candidates[0] = w("壞\u{202E}");
        assert!(!out_ok(&pred_bad), "passive pred row runs cand_ok");
        pred_bad.candidates[0] = vec![];
        assert!(!out_ok(&pred_bad), "passive pred row rejects empty candidate");
        // Passive prediction row rejects > 9 items, first != 0, total != len, columns != 0, empty preedit.
        let mut pred10 = out();
        pred10.candidates = (0..10).map(|i| vec![0x4e00 + i as u16]).collect();
        pred10.candidate_total = 10;
        assert!(!out_ok(&pred10), "passive pred row > 9");
        let mut pred_col = pred.clone();
        pred_col.candidate_vertical = 0;
        pred_col.candidate_columns = 3;
        assert!(!out_ok(&pred_col), "passive pred row columns != 0");
        let mut pred_empty_preedit = pred.clone();
        pred_empty_preedit.preedit.clear();
        pred_empty_preedit.cursor_utf16 = 0;
        pred_empty_preedit.candidate_vertical = 2;
        assert!(!out_ok(&pred_empty_preedit), "passive pred row still rejects empty preedit");

        // S0 symbol menu (empty preedit with active candidate window, candidate_selected >= 0):
        // accepted by out_ok and wire round-trip, still rejected by snapshot_ok (which is async rerank/pred only).
        let mut s0_sym = open_out(9, 0, 18);
        s0_sym.preedit.clear();
        s0_sym.cursor_utf16 = 0;
        s0_sym.candidate_selected = 0;
        assert!(out_ok(&s0_sym), "S0 symbol menu Out passes out_ok");
        assert!(!snapshot_ok(&s0_sym), "Polled snapshot_ok still requires non-empty preedit");
        let f_s0 = encode_server(1, &ServerMsg::Out(s0_sym.clone())).unwrap();
        assert!(decode_server(&f_s0) == Some((1, ServerMsg::Out(s0_sym))));
        // snapshot_ok allows passive prediction row.
        let mut snap_pred = snapshot();
        snap_pred.candidates = vec![w("明天")];
        snap_pred.candidate_total = 1;
        snap_pred.candidate_vertical = 2;
        assert!(snapshot_ok(&snap_pred));

        // snapshot_ok allows Flypy top-of-page unexpanded candidate bar, and rejects shifted selection / page / grid.
        let mut snap_flypy = snapshot();
        snap_flypy.candidates = vec![w("你好"), w("擬好")];
        snap_flypy.candidate_selected = 0;
        snap_flypy.candidate_first = 0;
        snap_flypy.candidate_total = 2;
        snap_flypy.candidate_vertical = 1;
        snap_flypy.candidate_columns = 0;
        assert!(snapshot_ok(&snap_flypy));
        for bad_sel in [1, -2] {
            let mut s = snap_flypy.clone();
            s.candidate_selected = bad_sel;
            assert!(!snapshot_ok(&s), "snapshot_ok must reject candidate_selected={bad_sel}");
        }
        let mut bad_first = snap_flypy.clone();
        bad_first.candidate_first = 1;
        bad_first.candidate_total = 3;
        assert!(!snapshot_ok(&bad_first), "snapshot_ok must reject candidate_first != 0");
        let mut bad_cols = snap_flypy.clone();
        bad_cols.candidate_columns = 3;
        assert!(!snapshot_ok(&bad_cols), "snapshot_ok must reject expanded candidate_columns != 0");
    }

    #[test]
    fn host_session_requires_single_hello_first() {
        let hello = encode_client(1, &clients().remove(0)).unwrap();
        let get_cfg = encode_client(2, &ClientMsg::GetConfig).unwrap();
        let mut s = HostSession::default();
        assert!(matches!(s.accept(&get_cfg), Accept::Drop), "GetConfig before Hello drops");
        let mut s = HostSession::default();
        assert!(matches!(s.accept(&hello), Accept::Msg(1, ClientMsg::Hello { .. })));
        assert!(matches!(s.accept(&get_cfg), Accept::Msg(2, ClientMsg::GetConfig)));
        assert!(matches!(s.accept(&hello), Accept::Drop), "second Hello drops");
    }

    #[test]
    fn the_pipe_name_has_no_version() {
        let prefix = if cfg!(feature = "release-ids") { "shanjie-" } else { "shanjie-dev-" };
        assert!(pipe_name("S-1-5-21-1-2-3-1001", 1) == format!(r"\\.\pipe\{prefix}S-1-5-21-1-2-3-1001-1"));
    }

    #[test]
    fn proto_21_accepts_all_9_pack_bits_and_refuses_proto_20_hello() {
        assert_eq!(PROTO, 21);
        assert_eq!(LOADED_PACKS_MAX_MASK, 0x1FF);
        for mask in [0x100u32, 0x1FF] {
            let mut cfg = cfg();
            cfg.loaded_packs_mask = mask;
            let wire = encode_server(9, &ServerMsg::Config(cfg)).unwrap();
            assert!(decode_server(&wire) == Some((9, ServerMsg::Config(cfg))));
        }
        for p in [17u16, 18, 19, 20, 22] {
            let mut hello = encode_client(1, &ClientMsg::Hello { build_hash: BUILD_HASH, pid: 1, tid: 2, app_id: w("a.exe") }).unwrap();
            hello[4..6].copy_from_slice(&p.to_le_bytes());
            assert!(matches!(HostSession::default().accept(&hello), Accept::VersionMismatch(1)), "PROTO {p} Hello is refused");
        }
    }

    /// `ClientConfig` byte layout since PROTO 20. `loaded_packs_mask` is a u32 LE at 29..33 (MEME9-S3), `shift_punct` and `ctrl_punct_mode` are the last two
    /// of exactly 46 bytes, and a 44-byte body (PROTO 17 to 19) or one of 41, 43, 45 or 47 bytes is refused for both `Config` and `Welcome`.
    #[test]
    fn proto_20_client_config_offsets_and_exact_length() {
        let mut c = cfg();
        c.config_gen = 0x0102_0304_0506_0708;
        c.learning_status_flags = 3;
        c.loaded_packs_mask = 0x1A5;
        c.app_chat_state = APP_CHAT_CHAT;
        c.update_avail = (0x0A0B, 0x0C0D, 0x0E0F);
        c.candidate_size = 2;
        c.ctrl_punct = true;
        c.space_behavior = 2;
        c.simplified_output = true;
        c.shift_punct = 1;
        c.ctrl_punct_mode = 2;
        let f = encode_server(1, &ServerMsg::Config(c)).unwrap();
        assert_eq!(f.len(), HEADER_LEN + 46);
        let b = &f[HEADER_LEN..];
        assert_eq!(&b[0..8], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(b[26], 3, "learning_status_flags stays at 26");
        assert_eq!(&b[29..33], &0x1A5u32.to_le_bytes(), "loaded_packs_mask u32 LE at 29..33");
        assert_eq!(b[33], APP_CHAT_CHAT, "app_chat_state at 33");
        assert_eq!(&b[34..40], &[0x0B, 0x0A, 0x0D, 0x0C, 0x0F, 0x0E], "update_avail at 34..40");
        assert_eq!(b[40], 2, "candidate_size at 40");
        assert_eq!(b[41], 1, "ctrl_punct at 41");
        assert_eq!(b[42], 2, "space_behavior at 42");
        assert_eq!(b[43], 1, "simplified_output at 43");
        assert_eq!(b[44], 1, "shift_punct at 44");
        assert_eq!(b[45], 2, "ctrl_punct_mode at 45");
        assert!(decode_server(&f) == Some((1, ServerMsg::Config(c))));
        let welcome = encode_server(1, &ServerMsg::Welcome { build_hash: 5, config: c }).unwrap();
        let wb_start = welcome.len() - 46;
        assert_eq!(&welcome[wb_start..], b, "Welcome carries the same 46-byte ClientConfig after build_hash");
        for frame in [f.clone(), welcome.clone()] {
            for len in [41usize, 43, 44, 45, 47] {
                let cut = frame.len() - 46 + len;
                let mut g = frame[..cut.min(frame.len())].to_vec();
                g.resize(cut, 0);
                let n = g.len() as u32;
                g[..4].copy_from_slice(&n.to_le_bytes());
                assert!(decode_server(&g).is_none(), "a {len}-byte ClientConfig body is refused");
            }
        }
        // A high byte of the u32 mask set on the wire is refused (no silent truncation to the low byte).
        for (i, v) in [(30usize, 0x02u8), (31, 0x01), (32, 0x80)] {
            let mut g = f.clone();
            g[HEADER_LEN + 29..HEADER_LEN + 33].copy_from_slice(&0u32.to_le_bytes());
            g[HEADER_LEN + i] = v;
            assert!(decode_server(&g).is_none(), "mask byte {i} = {v:#x} is refused");
        }
    }

    pub(crate) struct Rng(pub u64);
    impl Rng {
        pub(crate) fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        pub(crate) fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn decode_all(f: &[u8]) {
        let _ = header(f);
        let _ = decode_client(f);
        let _ = decode_server(f);
        let _ = HostSession::default().accept(f);
        match decode_server(f) {
            Some((_, ServerMsg::Out(o))) | Some((_, ServerMsg::Polled(Polled { what: PollResult::Snapshot { out: o, .. }, .. }))) => {
                let _ = out_ok(&o);
                let _ = snapshot_ok(&o);
            }
            _ => {}
        }
        if f.len() >= 4 {
            let _ = frame_len(f[..4].try_into().unwrap());
        }
    }

    #[test]
    fn build_hash_for_distinguishes_versions_and_handles_empty_build_id() {
        let zero = fnv1a(b"0.0.0");
        let h_121 = build_hash_for(None, "1.2.1");
        let h_122 = build_hash_for(None, "1.2.2");
        assert_ne!(h_121, h_122);
        assert_ne!(h_121, zero);
        assert_ne!(h_122, zero);

        // Empty SHANJIE_BUILD_ID falls back to version instead of hashing "".
        assert_eq!(build_hash_for(Some(""), "1.2.1"), h_121);
        assert_eq!(build_hash_for(Some(""), "1.2.2"), h_122);
        assert_ne!(build_hash_for(Some(""), "1.2.2"), fnv1a(b""));

        // Non-empty SHANJIE_BUILD_ID overrides version and distinguishes commit SHAs.
        let h_sha1 = build_hash_for(Some("v1.3.0-aaaa1111"), "1.3.0");
        let h_sha2 = build_hash_for(Some("v1.3.0-bbbb2222"), "1.3.0");
        assert_ne!(h_sha1, build_hash_for(None, "1.3.0"));
        assert_ne!(h_sha1, h_sha2);
    }

    #[test]
    fn build_hash_observed_matches_compiled_env() {
        // Printed for external multi-build env-var verification (non-tautological check across
        // distinct SHANJIE_VERSION / SHANJIE_BUILD_ID invocations).
        println!("BUILD_HASH_OBSERVED version={APP_VERSION_STR} hash={BUILD_HASH:#018x}");
        assert_eq!(BUILD_HASH, build_hash_for(option_env!("SHANJIE_BUILD_ID"), APP_VERSION_STR));
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let valid: Vec<Vec<u8>> = clients().iter().map(|m| encode_client(1, m).unwrap()).chain(servers().iter().map(|m| encode_server(1, m).unwrap())).collect();
        for _ in 0..200_000 {
            let mut f: Vec<u8> = match r.below(3) {
                0 => (0..r.below(80)).map(|_| r.next() as u8).collect(),
                1 => {
                    let mut f = valid[r.below(valid.len())].clone();
                    for _ in 0..1 + r.below(4) {
                        let i = r.below(f.len());
                        f[i] = r.next() as u8;
                    }
                    f
                }
                _ => {
                    let mut f = valid[r.below(valid.len())][..HEADER_LEN].to_vec();
                    f.extend((0..r.below(64)).map(|_| r.next() as u8));
                    f
                }
            };
            if r.below(2) == 0 && f.len() >= 4 {
                let n = f.len() as u32;
                f[..4].copy_from_slice(&n.to_le_bytes());
            }
            decode_all(&f);
        }
    }

    /// Names the seed and the round of a random test that fails, also when the code under test panics.
    pub(crate) struct Round(pub u64, pub u32);
    impl Drop for Round {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("seed {:#x}, round {}", self.0, self.1);
            }
        }
    }

    /// A count larger than what is left of the message, or than the list may hold, is refused; the largest ones do not wrap around.
    #[test]
    fn an_out_that_announces_more_text_than_it_carries_is_refused() {
        let empty = Out {
            commit: vec![],
            preedit: vec![],
            cursor_utf16: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidates: vec![],
            ..out()
        };
        let f = encode_server(1, &ServerMsg::Out(empty)).unwrap();
        assert_eq!(f.len(), HEADER_LEN + 72);
        assert!(decode_server(&f).is_some());
        for at in [60usize, 64, 68] {
            for n in [1u32, 0x8000_0000, 0x8000_0001, u32::MAX] {
                let mut g = f.clone();
                g[HEADER_LEN + at..HEADER_LEN + at + 4].copy_from_slice(&n.to_le_bytes());
                assert!(decode_server(&g).is_none(), "count {n:#x} at body offset {at}");
            }
        }
        // One candidate more than the list may hold, all of them there (empty strings, four bytes each).
        for (n, ok) in [(CAND_MAX, true), (CAND_MAX + 1, false)] {
            let mut g = f.clone();
            g[HEADER_LEN + 68..HEADER_LEN + 72].copy_from_slice(&(n as u32).to_le_bytes());
            g.resize(g.len() + 4 * n, 0);
            let len = g.len() as u32;
            g[..4].copy_from_slice(&len.to_le_bytes());
            assert_eq!(decode_server(&g).is_some(), ok, "{n} candidates");
        }
    }

    #[test]
    fn a_refuse_is_read_whatever_its_version_but_only_whole() {
        let f = encode_server(7, &ServerMsg::Refuse { reason: REFUSE_LIMIT }).unwrap();
        for p in [0u16, 18, 20, 21, u16::MAX] {
            let mut g = f.clone();
            set_proto(&mut g, p);
            assert!(matches!(decode_server(&g), Some((7, ServerMsg::Refuse { reason: REFUSE_LIMIT }))), "PROTO {p}");
            for len in [f.len() - 1, f.len() + 1] {
                let mut h = g.clone();
                h.resize(len, 0);
                h[..4].copy_from_slice(&(len as u32).to_le_bytes());
                assert!(decode_server(&h).is_none(), "PROTO {p}, {len} bytes");
            }
        }
    }

    /// `Diag.text` is printable ASCII and `\n`, nothing else (docs/spec/windows-tip.md §5.3).
    #[test]
    fn diag_text_is_printable_ascii_and_line_feeds_only() {
        let frame = |text: Vec<u16>| encode_server(1, &ServerMsg::Diag { clear_gen: 1, empty: false, text }).unwrap();
        for bad in ["é", "中", "\u{202E}", "\u{2028}", "a\u{1F600}b", "\r", "\t", "\u{7F}", "\0"] {
            assert!(decode_server(&frame(w(bad))).is_none(), "{:?}", bad.escape_unicode().to_string());
        }
        for u in 0..=u16::MAX {
            assert_eq!(diag_text_ok(&[u]), u == 0x0A || (0x20..=0x7E).contains(&u), "U+{u:04X}");
        }
        assert!(decode_server(&frame(w(" ~\nt=1 event=ascii tag=ascii_on\n"))).is_some());
    }

    #[test]
    fn header_wants_the_whole_message_and_no_more() {
        let frame = |len: usize, announced: u32| {
            let mut f = vec![0u8; len];
            f[..4].copy_from_slice(&announced.to_le_bytes());
            f
        };
        let whole = frame(HEADER_LEN, HEADER_LEN as u32);
        for n in 0..HEADER_LEN {
            assert!(header(&whole[..n]).is_none(), "{n} bytes");
        }
        assert!(header(&whole).is_some());
        for announced in [0u32, 15, 17, u32::MAX] {
            assert!(header(&frame(HEADER_LEN, announced)).is_none(), "announces {announced}");
        }
        assert!(header(&frame(MAX_LEN, MAX_LEN as u32)).is_some());
        assert!(header(&frame(MAX_LEN + 1, MAX_LEN as u32 + 1)).is_none());
    }

    #[test]
    fn read_frame_reads_nothing_after_a_length_out_of_bounds() {
        for n in [0u32, 15, MAX_LEN as u32 + 1, u32::MAX] {
            let mut calls = 0;
            let got = read_frame(13, |b| {
                calls += 1;
                b.copy_from_slice(&n.to_le_bytes());
                Ok(())
            });
            assert_eq!((got, calls), (Err((13, 4)), 1), "announces {n}");
        }
        let f = encode_client(1, &ClientMsg::GetConfig).unwrap();
        assert_eq!(f.len(), HEADER_LEN);
        let mut at = 0;
        let got = read_frame(13, |b| {
            b.copy_from_slice(&f[at..at + b.len()]);
            at += b.len();
            Ok(())
        });
        assert_eq!(got, Ok(f.clone()));
    }

    /// The protocol is looked at before the body: a `Hello` of an unknown version is answered whatever it holds, one of this version must be whole.
    #[test]
    fn a_first_hello_without_a_body_is_a_version_mismatch_or_dropped() {
        let hello = |p: u16| {
            let mut f = encode_client(5, &ClientMsg::GetConfig).unwrap();
            set_proto(&mut f, p);
            f[6..8].copy_from_slice(&T_HELLO.to_le_bytes());
            f
        };
        let mut s = HostSession::accepting(&compat::OLD_WIRES);
        assert!(matches!(s.accept(&hello(16)), Accept::VersionMismatch(5)));
        assert!(s.version() == WireVer::V21);
        let mut s = HostSession::accepting(&compat::OLD_WIRES);
        assert!(matches!(s.accept(&hello(PROTO)), Accept::Drop));
        assert!(s.version() == WireVer::V21);
    }

    /// However the bytes of a message arrive, the same message comes out; one that breaks off says how many bytes came.
    #[test]
    fn read_frame_does_not_depend_on_how_the_bytes_arrive() {
        const SEED: u64 = 0xA409_3822_299F_31D0;
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let (mut whole, mut cut_off) = (0, 0);
        for i in 0..20_000 {
            at.1 = i;
            let mut f: Vec<u8> = (0..HEADER_LEN + r.below(200)).map(|_| r.next() as u8).collect();
            let n = f.len();
            f[..4].copy_from_slice(&(n as u32).to_le_bytes());
            let cut = if r.below(2) == 0 { n } else { r.below(n) };
            let mut pos = 0;
            let got = read_frame(13, |b| {
                let mut filled = 0;
                while filled < b.len() {
                    if pos == cut {
                        return Err((109, filled));
                    }
                    let k = (1 + r.below(9)).min(b.len() - filled).min(cut - pos);
                    b[filled..filled + k].copy_from_slice(&f[pos..pos + k]);
                    filled += k;
                    pos += k;
                }
                Ok(())
            });
            if cut == n {
                assert_eq!(got, Ok(f));
                whole += 1;
            } else {
                assert_eq!(got, Err((109, cut)));
                cut_off += 1;
            }
        }
        assert!(whole > 5_000 && cut_off > 5_000, "{whole} whole, {cut_off} cut off");
    }

    fn import(data: Vec<u8>) -> ClientMsg {
        ClientMsg::ImportUserWords { format: 0, col_order: 0, dry_run: true, data: data.into() }
    }

    /// The reader the host uses, on a pipe that gives the bytes of `f`; and how many of them were read.
    fn read_from(allow_import: bool, f: &[u8]) -> (Result<Vec<u8>, (u32, usize)>, usize) {
        let mut at = 0;
        let got = read_frame_allowing_import(allow_import, 13, |b| {
            let n = b.len().min(f.len() - at);
            b[..n].copy_from_slice(&f[at..at + n]);
            at += n;
            if n == b.len() {
                Ok(())
            } else {
                Err((109, n))
            }
        });
        (got, at)
    }

    /// A file of 1 MiB, the longest there is, goes through whole; one byte more is no message.
    #[test]
    fn the_longest_file_round_trips() {
        let max = user_words::IMPORT_MAX_BYTES;
        let m = import((0..max).map(|i| i as u8).collect());
        let f = encode_client(5, &m).expect("the longest file fits");
        assert!(f.len() == HEADER_LEN + 7 + max && f.len() <= MAX_IMPORT_FRAME_LEN);
        let (got, read) = read_from(true, &f);
        assert!(got.as_ref() == Ok(&f) && read == f.len());
        assert!(decode_client(&f) == Some((5, m)));
        let mut s = HostSession::default();
        assert!(matches!(s.accept(&encode_client(1, &clients().remove(0)).unwrap()), Accept::Msg(..)));
        assert!(matches!(s.accept(&f), Accept::Msg(5, ClientMsg::ImportUserWords { .. })));
        assert!(matches!(HostSession::default().accept(&f), Accept::Drop), "never before the Hello");
        // More bytes than a file may have, in a message that is not too long.
        let longer = encode_client(5, &import(vec![b'a'; max + 1])).expect("within the length of a message");
        assert!(decode_client(&longer).is_none());
        assert!(encode_client(5, &import(vec![b'a'; max + 64])).is_none(), "nor is a longer one written");
        assert!(decode_client(&encode_client(5, &import(vec![])).unwrap()).is_none(), "an empty file is no file");
        // The header alone is as strict as before for everyone else.
        assert!(header(&f).is_none() && decode_server(&f).is_none());
    }

    /// Over 64 KiB, only an import of this protocol from a client that may send one is read. Anything else ends after 16 bytes at most, and before
    /// anything of that size is allocated.
    #[test]
    fn a_long_message_is_read_only_for_an_import_that_is_allowed() {
        let long = encode_client(5, &import(vec![b'a'; MAX_LEN])).unwrap();
        let with = |proto: u16, ty: u16, len: usize| {
            let mut f = long.clone();
            f[..4].copy_from_slice(&(len as u32).to_le_bytes());
            f[4..6].copy_from_slice(&proto.to_le_bytes());
            f[6..8].copy_from_slice(&ty.to_le_bytes());
            f
        };
        let refused_after = |allow: bool, f: &[u8], bytes: usize, what: &str| {
            let _w = freed::Watch::new(&["善解"]);
            let (got, read) = read_from(allow, f);
            let largest = freed::largest();
            assert_eq!((got, read), (Err((13, bytes)), bytes), "{what}");
            assert!(largest < 1024, "{what}: {largest} bytes asked for");
        };
        assert!(read_from(true, &long).0.is_ok_and(|f| f == long));
        refused_after(false, &long, 4, "an import that is not allowed");
        for proto in (0..=40).chain([u16::MAX]).filter(|p| *p != PROTO) {
            refused_after(true, &with(proto, T_IMPORT_USER_WORDS, long.len()), HEADER_LEN, "an import of another protocol");
        }
        for ty in (0..=0x100).chain([u16::MAX]).filter(|t| *t != T_IMPORT_USER_WORDS) {
            refused_after(true, &with(PROTO, ty, long.len()), HEADER_LEN, "another message");
        }
        for len in [MAX_IMPORT_FRAME_LEN + 1, u32::MAX as usize] {
            refused_after(true, &with(PROTO, T_IMPORT_USER_WORDS, len), 4, "longer than any import");
        }
        for len in [0, HEADER_LEN - 1] {
            refused_after(true, &with(PROTO, T_IMPORT_USER_WORDS, len), 4, "shorter than a header");
        }
        // To the byte: 64 KiB is any message, one more is an import.
        for allow in [false, true] {
            let f = with(PROTO, T_KEY, MAX_LEN);
            assert!(read_from(allow, &f[..MAX_LEN]).0.is_ok_and(|got| got == f[..MAX_LEN]));
        }
        refused_after(true, &with(PROTO, T_KEY, MAX_LEN + 1), HEADER_LEN, "one byte past the length of any message");
        // What gets past the reader some other way: the decoder has the same rule, for this version and for the old ones.
        let mut key = with(PROTO, T_KEY, long.len());
        assert!(decode_client(&key).is_none());
        for w in &compat::OLD_WIRES {
            set_proto(&mut key, w.proto);
            assert!(decode_client_as(w.ver, &key).is_none() && decode_client_as(w.ver, &with(w.proto, T_IMPORT_USER_WORDS, long.len())).is_none());
        }
    }

    /// An import that breaks off says how much of it came, wherever that was, and leaves nothing of it behind.
    #[test]
    fn an_import_that_breaks_off_is_zeroed() {
        let f = encode_client(5, &import("善解,ㄕㄢˋ ㄐㄧㄝˇ\n".repeat(3_000).into_bytes())).unwrap();
        assert!(f.len() > MAX_LEN);
        let _w = freed::Watch::new(&["善解"]);
        for cut in [0, 3, 4, 5, 15, 16, 17, 200, MAX_LEN, f.len() - 1] {
            assert_eq!(read_from(true, &f[..cut]).0, Err((109, cut)));
            assert_eq!(freed::seen(), 0, "cut after {cut}");
        }
    }

    #[test]
    fn the_fields_of_an_import_and_of_its_answer_are_checked() {
        let f = encode_client(1, &import(b"a".to_vec())).unwrap();
        for v in 0..=u8::MAX {
            for (at, max) in [(0, user_words::IMPORT_FORMAT_CSV), (1, user_words::IMPORT_COLS_WORD_READING), (2, 1)] {
                let mut g = f.clone();
                g[HEADER_LEN + at] = v;
                assert_eq!(decode_client(&g).is_some(), v <= max, "{v} at {at}");
            }
        }
        let good = || ImportUserWordsResult { code: 0, valid_new: 5, duplicate: 1, invalid: 70, over_cap: 5, applied: false, errors: vec![(1, 1); user_words::IMPORT_ERRORS_MAX] };
        let taken = |r: ImportUserWordsResult| {
            let m = ServerMsg::ImportUserWordsResult(r);
            decode_server(&encode_server(1, &m).unwrap()).is_some_and(|(_, got)| got == m)
        };
        assert!(taken(good()));
        assert!(!taken(ImportUserWordsResult { errors: vec![(1, 1); user_words::IMPORT_ERRORS_MAX + 1], ..good() }), "65 rows");
        assert!(!taken(ImportUserWordsResult { invalid: 63, ..good() }), "more rows than were refused");
        assert!(!taken(ImportUserWordsResult { over_cap: 6, ..good() }), "more than there are");
        for (line, reason, ok) in [(1, 5, true), (u32::MAX, 1, true), (0, 1, false), (1, 0, false), (1, 6, false), (1, u32::MAX, false)] {
            assert_eq!(taken(ImportUserWordsResult { errors: vec![(line, reason)], ..good() }), ok, "line {line}, reason {reason}");
        }
        for code in 0..=u8::MAX {
            assert_eq!(taken(ImportUserWordsResult::failed(code)), matches!(code, 0 | 2..=7), "code {code}");
            assert_eq!(taken(ImportUserWordsResult { code, valid_new: 1, ..Default::default() }), code == 0, "a failure has no numbers: {code}");
            assert_eq!(taken(ImportUserWordsResult { code, applied: true, ..Default::default() }), code == 0, "nor changed anything: {code}");
        }
    }

    /// Whatever 16-bit units a symbol has: valid UTF-16 or refused, and never more than its limits.
    #[test]
    fn symbol_utf16_ok_takes_only_whole_short_text() {
        const SEED: u64 = 0x082E_FA98_EC4E_6C89;
        const EDGES: [u16; 14] = [0x41, 0x4E00, 0xFF0C, 0xD83D, 0xDE00, 0xD800, 0xDFFF, 0x00, 0x7F, 0x85, 0x2028, 0x202E, 0x2066, 0x3000];
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let mut taken = 0;
        for i in 0..100_000 {
            at.1 = i;
            let s: Vec<u16> = (0..r.below(20)).map(|_| if r.below(8) == 0 { r.next() as u16 } else { EDGES[r.below(if i % 2 == 0 { 3 } else { EDGES.len() })] }).collect();
            if symbol_utf16_ok(&s) {
                let text = String::from_utf16(&s).expect("valid UTF-16");
                assert!((1..=SYMBOL_MAX_SCALARS).contains(&text.chars().count()) && text.len() <= SYMBOL_MAX_UTF8 && s.len() <= SYMBOL_MAX_UTF16 && line_text_ok(&s));
                taken += 1;
            }
        }
        assert!(taken > 10_000, "{taken} taken");
    }
}
