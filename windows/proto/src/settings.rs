//! Shared HKCU settings schema for the Windows host and settings app (WIN-W1 §1.1).
//!
//! Pure Rust, no platform code, so every clamping and sanitization rule is tested on every platform.
//! Every numeric value under `HKCU\<IDS.settings_key>` is a `REG_DWORD`; missing, wrong-type or
//! out-of-range values fall back safely to their defaults and never crash the resident host.
//!
//! R2: `Settings` holds per-app profile names (`app_profiles`), so it intentionally does not derive `Debug`.

use crate::ClientConfig;
use std::collections::BTreeMap;

// ---- Registry value names (single source of truth for host and settings UI) ----

// General page
pub const VAL_KEY_SCHEME: &str = "KeyScheme";
pub const VAL_LAYOUT: &str = "Layout";
pub const VAL_PUNCT_LAYOUT: &str = "PunctLayout";
pub const VAL_CTRL_PUNCT: &str = "CtrlPunct";
pub const VAL_SYMBOL_MENU: &str = "SymbolMenu";
/// The key-habit details (docs/spec/keys-and-composition.md §4.1.5): each sets one key apart from `KeyScheme`; 0 follows it.
/// `CtrlPunctMode` and `BacktickKey` come before the older on/off values `CtrlPunct` and `SymbolMenu` when they are stored.
pub const VAL_SHIFT_PUNCT: &str = "ShiftPunct";
pub const VAL_CTRL_PUNCT_MODE: &str = "CtrlPunctMode";
pub const VAL_BACKTICK_KEY: &str = "BacktickKey";
pub const VAL_SHIFT_LETTER: &str = "ShiftLetter";
/// 0 follow / 1 full-width (`shanjie_engine_set_shift_punct`); also the range of `ClientConfig.shift_punct`.
pub const SHIFT_PUNCT_MAX: u8 = 1;
/// 0 follow / 1 on / 2 off (`shanjie_engine_set_ctrl_punct`); also the range of `ClientConfig.ctrl_punct_mode`.
pub const CTRL_PUNCT_MODE_MAX: u8 = 2;
/// 0 follow / 1 `·` / 2 the leader / 3 the symbol menu.
pub const BACKTICK_KEY_MAX: u8 = 3;
/// 0 follow / 1 a letter in the composition / 2 an English run.
pub const SHIFT_LETTER_MAX: u8 = 2;
pub const VAL_SPACE_BEHAVIOR: &str = "SpaceBehavior";
/// Highest valid `SpaceBehavior` (`0` open candidates / `1` commit at end + space / `2` insert space unit).
pub const SPACE_BEHAVIOR_MAX: u8 = 2;
pub const VAL_SHIFT_ENTER_COMMIT_ONLY: &str = "ShiftEnterCommitOnly";
/// Marking a word in the composition to add it (docs/spec/keys-and-composition.md §4.1.7).
pub const VAL_USER_WORD_MARKING: &str = "UserWordMarking";
/// 0 follow `KeyScheme` / 1 on / 2 off.
pub const USER_WORD_MARKING_MAX: u8 = 2;
pub const VAL_HALF_PUNCT: &str = "HalfPunct";
pub const VAL_HALF_PUNCT_MASK: &str = "HalfPunctMask";
pub const VAL_PROFILE_MODE: &str = "ProfileMode";
pub const SUBKEY_APP_PROFILES: &str = "AppProfiles";
/// Double Pinyin scheme (SHUANGPIN-SCHEME-2): `0` Microsoft (default), `1` GB/T 34947-2017, `2` the imported custom scheme.
pub const VAL_SHUANGPIN_SCHEME: &str = "ShuangpinScheme";
/// Monotonic generation of the imported custom scheme (`u32`, default `0`): bumped by every successful import so the host re-reads the file.
pub const VAL_SHUANGPIN_CUSTOM_GEN: &str = "ShuangpinCustomGen";
/// `REG_SZ` display name (sanitized basename) of the imported custom scheme. Read and written ONLY by `shanjie-settings.exe`: never part of
/// `Settings`, `ClientConfig`, the host, the text service, or any log (R2).
pub const VAL_SHUANGPIN_CUSTOM_NAME: &str = "ShuangpinCustomName";
/// Highest valid `ShuangpinScheme` (`2` = custom).
pub const SHUANGPIN_SCHEME_MAX: u8 = 2;

// Candidates page
pub const VAL_CANDIDATE_FORWARD: &str = "CandidateForward";
pub const VAL_SELECTION_KEYS: &str = "SelectionKeys";
/// 0 the digits / 1 also `asdfghjkl` (`shanjie_engine_set_selection_keys`); also the range of `Out.candidate_keys`.
pub const SELECTION_KEYS_MAX: u8 = 1;
pub const VAL_PREDICTION: &str = "Prediction";
pub const VAL_BROWSER_FIRST_SYLLABLE: &str = "BrowserFirstSyllable";
pub const VAL_ABBREVIATION: &str = "Abbreviation";
pub const VAL_ENGLISH: &str = "English";
pub const VAL_ENGLISH_REVERSAL_GUARD: &str = "EnglishReversalGuard";
pub const VAL_ENGLISH_KEY_ORDER: &str = "EnglishKeyOrder";
pub const VAL_ENGLISH_OVERWRITE: &str = "EnglishOverwrite";
pub const VAL_ENGLISH_RAW_PREEDIT: &str = "EnglishRawPreedit";
pub const VAL_ENGLISH_LOWER_FIRST: &str = "EnglishLowerFirst";
pub const VAL_SHIFT_TOGGLE: &str = "ShiftToggle";
pub const VAL_SHIFT_SIDE: &str = "ShiftSide";
pub const VAL_CJK_SPACING: &str = "CjkSpacing";
pub const VAL_SIMPLIFIED_OUTPUT: &str = "SimplifiedOutput";
pub const VAL_DEMOTE_SENSITIVE: &str = "DemoteSensitive";
pub const VAL_RERANK: &str = "Rerank";
pub const VAL_RERANK_LEVEL: &str = "RerankLevel";

// Word packs (Candidates page)
pub const VAL_PACK_ACG: &str = "PackAcg";
pub const VAL_PACK_QUOTES: &str = "PackQuotes";
pub const VAL_PACK_IT: &str = "PackIt";
pub const VAL_PACK_MEME: &str = "PackMeme";
pub const VAL_PACK_BEAUTY: &str = "PackBeauty";
pub const VAL_PACK_MEDICAL: &str = "PackMedical";
pub const VAL_PACK_LEGAL: &str = "PackLegal";
pub const VAL_PACK_ASTRO: &str = "PackAstro";
pub const VAL_PACK_ACGMEME: &str = "PackAcgmeme";

// Fuzzy input (Candidates page)
pub const VAL_FUZZY_FLAGS: &str = "FuzzyFlags";
pub const VAL_TONE3_SANDHI: &str = "Tone3Sandhi";

// Appearance page
pub const VAL_CANDIDATE_VERTICAL: &str = "CandidateVertical";
pub const VAL_CANDIDATE_SIZE: &str = "CandidateSize";
/// Highest valid `CandidateSize` preset (`0` standard / `1` large / `2` extra-large).
pub const CANDIDATE_SIZE_MAX: u8 = 2;

// Diagnostics page
pub const VAL_DIAG_LOG: &str = "DiagLog";

// Loading mode (MEM-MODE-SWITCH-1; docs/spec/c-abi.md §5.6): 0 memory first (`SHANJIE_ASSET_MEMORY_FIRST`), 1 speed first
// (`SHANJIE_ASSET_SPEED_FIRST`). On Windows (registry DWORD) a missing or out-of-range value loads as 0. Linux shares this
// name but has no switch: its settings file always reads `AssetMode` as 0, whatever is stored (docs/spec/linux.md §4.1).
pub const VAL_ASSET_MODE: &str = "AssetMode";
/// Highest valid `AssetMode`.
pub const ASSET_MODE_MAX: u8 = 1;

// Update subkey (reserved for W9; NEVER stores any URL)
pub const SUBKEY_UPDATE: &str = "Update";
pub const VAL_UPDATE_AUTO_CHECK: &str = "UpdateAutoCheck";
pub const VAL_UPDATE_NOTIFY: &str = "UpdateNotify";
pub const VAL_UPDATE_LAST_CHECK: &str = "UpdateLastCheck";
pub const VAL_UPDATE_STATUS: &str = "UpdateStatus";
pub const VAL_UPDATE_AVAILABLE_VERSION: &str = "UpdateAvailableVersion";
pub const VAL_UPDATE_CHECKED_BY_VERSION: &str = "UpdateCheckedByVersion";
pub const VAL_UPDATE_CHECK_INTERVAL: &str = "UpdateCheckInterval";
pub const VAL_UPDATE_LAST_NOTIFIED_VERSION: &str = "UpdateLastNotifiedVersion";
pub const VAL_UPDATE_LAST_NOTIFIED_UNIX: &str = "UpdateLastNotifiedUnix";

/// Default automatic update check interval in seconds (daily = 86,400 s).
pub const UPDATE_CHECK_INTERVAL_DEFAULT_SECS: u32 = 86_400;
/// Closed set of permitted automatic update check interval presets (hourly to monthly).
pub const UPDATE_CHECK_INTERVAL_PRESETS: [u32; 6] = [3_600, 21_600, 86_400, 259_200, 604_800, 2_592_000];

/// Returns `true` iff `secs` is one of the six closed update-check interval presets.
pub const fn is_valid_update_check_interval(secs: u32) -> bool {
    matches!(secs, 3_600 | 21_600 | 86_400 | 259_200 | 604_800 | 2_592_000)
}

/// Normalizes an optional stored `UpdateCheckInterval` DWORD to the closed preset set, falling back to daily (`86_400`).
pub const fn normalize_update_check_interval(v: Option<u32>) -> u32 {
    match v {
        Some(secs) if is_valid_update_check_interval(secs) => secs,
        _ => UPDATE_CHECK_INTERVAL_DEFAULT_SECS,
    }
}

// ---- Constants & bitmasks ----

/// Default 14-key half-width punctuation mask (`SHANJIE_HALF_PUNCT_DEFAULT_MASK` in `shanjie.h`).
pub const HALF_PUNCT_DEFAULT_MASK: u32 = 0x0060_99FF;
/// All 27 non-Zhuyin symbol keys (`SHANJIE_HALF_PUNCT_ALL_MASK` in `shanjie.h`).
pub const HALF_PUNCT_ALL_MASK: u32 = 0x07FF_FFFF;
/// 6-bit fuzzy flags mask (`0..=63`).
pub const FUZZY_ALL_MASK: u32 = 0x3F;

pub const PACK_ACG: u32 = 1;
pub const PACK_QUOTES: u32 = 2;
pub const PACK_IT: u32 = 4;
pub const PACK_MEME: u32 = 8;
pub const PACK_BEAUTY: u32 = 16;
pub const PACK_MEDICAL: u32 = 32;
pub const PACK_LEGAL: u32 = 64;
pub const PACK_ASTRO: u32 = 128;
pub const PACK_ACGMEME: u32 = 256;
/// Packs shipped in the W1 MSI (`SHANJIE_PACK_ACG | SHANJIE_PACK_IT`). W6 expanded this to `0x1F`; v1.2.0 expanded to `0x7F` (7 packs); PACK-ASTRO expands to `0xFF` (8 packs); MEME9-S3 expands to `0x1FF` (9 packs).
pub const W1_PACKS_MASK: u32 = PACK_ACG | PACK_IT;

/// Maximum number of `AppProfiles` entries loaded from HKCU.
pub const APP_PROFILES_MAX: usize = 256;
/// Maximum ASCII length of an `AppProfiles` executable basename.
pub const APP_PROFILE_NAME_MAX: usize = 128;

/// All 27 half-width punctuation bits with their labels, matching macOS `HalfPunctCatalog`.
pub const HALF_PUNCT_ITEMS: [(u8, &str); 27] = [
    // 程式與指令
    (21, "`（·）"),
    (0, "~（Shift+` ～）"),
    (1, "!（Shift+1 ！）"),
    (2, "@（Shift+2）"),
    (3, "#（Shift+3）"),
    (4, "$（Shift+4）"),
    (5, "%（Shift+5）"),
    (6, "^（Shift+6）"),
    (7, "&（Shift+7）"),
    (8, "*（Shift+8）"),
    (11, "_（Shift+-）"),
    (12, "+（Shift+= ＋）"),
    (22, "=（＝）"),
    (15, "|（Shift+\\ ｜）"),
    // 括號與引號
    (9, "(（Shift+9 （）"),
    (10, ")（Shift+0 ））"),
    (23, "[（「）"),
    (24, "]（」）"),
    (13, "{（Shift+[ 『）"),
    (14, "}（Shift+] 』）"),
    (26, "'（‘／、）"),
    (17, "\"（Shift+' “／；／＂）"),
    (25, "\\（、／＼）"),
    // 中文句讀鍵位
    (18, "<（Shift+, ，／《）"),
    (19, ">（Shift+. 。／》）"),
    (20, "?（Shift+/ ？）"),
    (16, ":（Shift+; ：）"),
];

/// Validated, clamped settings read from `HKCU\<IDS.settings_key>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    // General
    /// 0 Mac / 1 Microsoft Zhuyin (default 1).
    pub key_scheme: u8,
    /// 0 Standard / 1 ETen / 2 Flypy / 3 Pinyin (default 0).
    pub layout: u8,
    /// 0 Apple / 1 McBopomofo / 3 Pinyin-Shuangpin (default 0; 2 is Linux-only Chewing).
    pub punct_layout: u8,
    /// The stored `CtrlPunct`, from before `CtrlPunctMode` (default false). Read `ctrl_punct_choice`, not this.
    pub ctrl_punct: bool,
    /// `CtrlPunctMode` as stored; `None` when absent or out of range. Read `ctrl_punct_choice`.
    pub ctrl_punct_mode: Option<u8>,
    /// `BacktickKey` as stored; `None` when absent or out of range. Read `backtick_choice`, `symbol_menu_on` and `backtick_key_code`. Not in `ClientConfig`.
    pub backtick_key: Option<u8>,
    /// What Shift+symbol types under key scheme 1: 0 follow / 1 full-width (default 0).
    pub shift_punct: u8,
    /// Shift+letter in a composition: 0 follow / 1 a letter / 2 an English run (default 0). Not in `ClientConfig`.
    pub shift_letter: u8,
    /// The stored `SymbolMenu`, from before `BacktickKey` (default false on Windows, by key scheme on Linux). Read `symbol_menu_on`, not this.
    pub symbol_menu: bool,
    /// Zhuyin plain Space behavior (`0` open candidates / `1` commit at end + space / `2` insert space unit, default 0).
    pub space_behavior: u8,
    /// Whether `Shift+Enter` commits active composition without forwarding the key to the app (default false). Not in `ClientConfig`.
    pub shift_enter_commit_only: bool,
    /// Marking a word in the composition to add it: 0 follow / 1 on / 2 off (default 0; Linux 2). Read `user_word_marking_on`. Not in `ClientConfig`: the
    /// clients go by `Out.user_word_marking`.
    pub user_word_marking: u8,
    /// Half-width punctuation toggle (default false; W1 stored-only in engine).
    pub half_punct: bool,
    /// 27-bit half-width punctuation mask (default `HALF_PUNCT_DEFAULT_MASK`).
    pub half_punct_mask: u32,
    /// 0 auto / 1 chat / 2 formal (default 0; W1 stored-only in engine).
    pub profile_mode: u8,
    /// Per-app profile overrides (`lowercase exe basename` -> `0` chat / `1` formal), capped at 256 entries.
    pub app_profiles: BTreeMap<String, u8>,
    /// Double Pinyin scheme `0` Microsoft / `1` GB / `2` custom (default 0; an out-of-range DWORD loads as 0). Not in `ClientConfig`.
    pub shuangpin_scheme: u8,
    /// Generation of the imported custom scheme (default 0). Not in `ClientConfig`.
    pub shuangpin_custom_gen: u32,

    // Candidates
    pub candidate_forward: bool,
    /// The keys that pick a numbered candidate: 0 the digits / 1 also `asdfghjkl` (default 0). Not in `ClientConfig`: the labels follow `Out.candidate_keys`.
    pub selection_keys: u8,
    pub prediction: bool,
    pub browser_first_syllable: bool,
    pub abbreviation: bool,
    pub english: bool,
    pub english_reversal_guard: bool,
    pub english_key_order: bool,
    pub english_overwrite: bool,
    pub english_raw_preedit: bool,
    /// The letter of the Shift+letter that opens an English run is lower case (docs/spec/english-mixed.md §4.8). Not in `ClientConfig`.
    pub english_lower_first: bool,
    pub shift_toggle: bool,
    /// 0 both / 1 right / 2 left (default 0).
    pub shift_side: u8,
    pub cjk_spacing: bool,
    pub simplified_output: bool,
    pub demote_sensitive: bool,
    pub rerank: bool,
    /// 0 conservative / 1 standard / 2 aggressive (default 1).
    pub rerank_level: u8,

    // Word packs
    pub pack_acg: bool,
    pub pack_quotes: bool,
    pub pack_it: bool,
    pub pack_meme: bool,
    pub pack_beauty: bool,
    pub pack_medical: bool,
    pub pack_legal: bool,
    pub pack_astro: bool,
    pub pack_acgmeme: bool,

    // Fuzzy input
    /// 6-bit mask `0..=63` (default 0).
    pub fuzzy_flags: u32,
    pub tone3_sandhi: bool,

    // Appearance
    /// 0 horizontal / 1 vertical (Windows default true).
    pub candidate_vertical: bool,
    /// 0 standard (100%) / 1 large (115%) / 2 extra-large (130%) (default 0).
    pub candidate_size: u8,

    // Diagnostics
    pub diag_log: bool,

    // Loading mode
    /// 0 memory first / 1 speed first (default 0); changing it rebuilds the engine (`docs/spec/c-abi.md` §5.6).
    pub asset_mode: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            key_scheme: 1,
            layout: 0,
            punct_layout: 0,
            ctrl_punct: false,
            ctrl_punct_mode: None,
            backtick_key: None,
            shift_punct: 0,
            shift_letter: 0,
            symbol_menu: false,
            space_behavior: 0,
            shift_enter_commit_only: false,
            user_word_marking: 0,
            half_punct: false,
            half_punct_mask: HALF_PUNCT_DEFAULT_MASK,
            profile_mode: 0,
            app_profiles: BTreeMap::new(),
            shuangpin_scheme: 0,
            shuangpin_custom_gen: 0,
            candidate_forward: false,
            selection_keys: 0,
            prediction: true,
            browser_first_syllable: false,
            abbreviation: false,
            english: true,
            english_reversal_guard: true,
            english_key_order: true,
            english_overwrite: false,
            english_raw_preedit: false,
            english_lower_first: false,
            shift_toggle: true,
            shift_side: 0,
            cjk_spacing: false,
            simplified_output: false,
            demote_sensitive: true,
            rerank: true,
            rerank_level: 1,
            pack_acg: true,
            pack_quotes: false,
            pack_it: true,
            pack_meme: true,
            pack_beauty: true,
            pack_medical: false,
            pack_legal: false,
            pack_astro: false,
            pack_acgmeme: false,
            fuzzy_flags: 0,
            tone3_sandhi: true,
            candidate_vertical: true,
            candidate_size: 0,
            diag_log: true,
            asset_mode: 0,
        }
    }
}

pub fn clamp_bool(v: Option<u32>, default: bool) -> bool {
    match v {
        Some(0) => false,
        Some(1) => true,
        _ => default,
    }
}

/// `v` when it is a value up to `max`.
pub fn stored_enum(v: Option<u32>, max: u8) -> Option<u8> {
    v.and_then(|x| u8::try_from(x).ok()).filter(|x| *x <= max)
}

/// Whether the everyday full-width marks can all be typed (docs/spec/keys-and-composition.md §4.1.5): under key scheme 1 in the Zhuyin layouts that takes
/// the Ctrl keys or the backtick leader. The settings pages refuse a choice that leaves neither, and `Settings::backtick_in_force` does not act on one
/// that another way stored (the layout in the language bar's menu, the key scheme in fcitx5's). The symbol menu does not count.
pub fn marks_reachable(key_scheme: u8, layout: u8, ctrl_punct_choice: u8, backtick_choice: u8) -> bool {
    key_scheme != 1 || layout > 1 || ctrl_punct_choice != 2 || matches!(backtick_choice, 0 | 2)
}

pub fn clamp_enum(v: Option<u32>, max: u8, default: u8) -> u8 {
    match v {
        Some(x) if x <= u32::from(max) => x as u8,
        _ => default,
    }
}

/// Clamps Windows `PunctLayout` values (`0` Apple, `1` McBopomofo, `3` Pinyin-Shuangpin; `2` is Linux-only Chewing).
pub fn clamp_win_punct_layout(v: Option<u32>, default: u8) -> u8 {
    match v {
        Some(0) => 0,
        Some(1) => 1,
        Some(3) => 3,
        _ => default,
    }
}

pub fn clamp_half_punct_mask(v: Option<u32>) -> u32 {
    match v {
        Some(x) => x & HALF_PUNCT_ALL_MASK,
        None => HALF_PUNCT_DEFAULT_MASK,
    }
}

pub fn clamp_fuzzy_flags(v: Option<u32>) -> u32 {
    match v {
        Some(x) if x <= FUZZY_ALL_MASK => x,
        _ => 0,
    }
}

/// Validates and lowercases an `AppProfiles` exe basename: non-empty, ASCII `[A-Za-z0-9._-]`,
/// at most `APP_PROFILE_NAME_MAX` (128) bytes, and not `.` or `..`.
pub fn sanitize_app_profile_name(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > APP_PROFILE_NAME_MAX || raw == "." || raw == ".." {
        return None;
    }
    if !raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

/// Most Unicode scalars kept in a custom Double Pinyin display name.
pub const SHUANGPIN_NAME_MAX_CHARS: usize = 64;
/// Most UTF-8 bytes kept in a custom Double Pinyin display name.
pub const SHUANGPIN_NAME_MAX_BYTES: usize = 128;

/// Characters a custom Double Pinyin display name never keeps: NUL and C0/C1 controls, DEL, BiDi controls, line and paragraph
/// separators, zero-width characters, word joiners, the soft hyphen, the Mongolian vowel separator, deprecated format characters, interlinear annotation
/// marks, BOM and Tag characters (SEC-06).
fn is_hidden_name_char(c: char) -> bool {
    matches!(c as u32,
        0x00..=0x1F | 0x7F | 0x80..=0x9F
        | 0x061C | 0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069
        | 0x2028..=0x2029
        | 0x200B..=0x200D | 0x2060..=0x2064 | 0x00AD | 0x180E | 0x206A..=0x206F | 0xFFF9..=0xFFFB
        | 0xFEFF | 0xE0000..=0xE007F)
}

/// Display name of an imported custom Double Pinyin scheme from a file's basename (SHUANGPIN-SCHEME-2, SEC-06), in this order:
/// 1. any `\`, `/` or `:` refuses the whole name (never split at `:`: no ADS suffix or path prefix survives);
/// 2. hidden characters ([`is_hidden_name_char`]) are removed;
/// 3. `trim()`; empty, `.` or `..` refuses;
/// 4. cut at a scalar boundary to at most 64 scalars and 128 UTF-8 bytes;
/// 5. `trim_end()`; empty, `.` or `..` refuses.
pub fn sanitize_shuangpin_custom_name(raw_basename: &str) -> Option<String> {
    if raw_basename.contains(['\\', '/', ':']) {
        return None;
    }
    let visible: String = raw_basename.chars().filter(|&c| !is_hidden_name_char(c)).collect();
    let trimmed = visible.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let mut out = String::new();
    for c in trimmed.chars().take(SHUANGPIN_NAME_MAX_CHARS) {
        if out.len() + c.len_utf8() > SHUANGPIN_NAME_MAX_BYTES {
            break;
        }
        out.push(c);
    }
    let out = out.trim_end();
    (!out.is_empty() && out != "." && out != "..").then(|| out.to_owned())
}

/// The text of a registry value whose type was checked to be `REG_SZ`: `buf` is what it was read into, `cb` the byte count that read gave. The count
/// must be even, not 0 and fit `buf`; trailing NULs go (there may be none), and an embedded NUL or an unpaired surrogate refuses the value.
pub fn decode_reg_sz(buf: &[u16], cb: usize) -> Option<String> {
    if cb == 0 || cb % 2 != 0 {
        return None;
    }
    let mut text = buf.get(..cb / 2)?;
    while let [rest @ .., 0] = text {
        text = rest;
    }
    if text.contains(&0) {
        return None;
    }
    String::from_utf16(text).ok()
}

/// Whether updates are checked for automatically, from the Win32 code and the data of reading `UpdateAutoCheck` as a `REG_DWORD`. Nothing stored (no
/// such value or key) means on, the default. Every other failure means off, a wrong type or a registry link included: the user may have switched it
/// off, and a check connects to the network. The host's scheduler and the settings program both decide by this.
pub const fn update_auto_check(rc: u32, data: u32) -> bool {
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;
    match rc {
        ERROR_SUCCESS => data != 0,
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => true,
        _ => false,
    }
}

impl Settings {
    /// Rule 1m's 11 Ctrl keys: 0 follow the key scheme / 1 on / 2 off (`shanjie_engine_set_ctrl_punct`). Without `CtrlPunctMode`, `CtrlPunct` 1 is on and 0
    /// follows: key scheme 1 had the keys whatever `CtrlPunct` said.
    pub fn ctrl_punct_choice(&self) -> u8 {
        self.ctrl_punct_mode.unwrap_or(u8::from(self.ctrl_punct)).min(CTRL_PUNCT_MODE_MAX)
    }

    /// The backtick as the settings pages show it, `BacktickKey`'s values. Without one, `SymbolMenu` 1 is the symbol menu and anything else follows.
    pub fn backtick_choice(&self) -> u8 {
        self.backtick_key.unwrap_or(if self.symbol_menu { 3 } else { 0 }).min(BACKTICK_KEY_MAX)
    }

    /// The backtick as it acts: `backtick_choice`, or following the key scheme where that choice would leave the everyday marks without a key
    /// (`marks_reachable`). The stored choice stays, and acts again once the layout, the key scheme or the Ctrl keys allow it.
    fn backtick_in_force(&self) -> u8 {
        let choice = self.backtick_choice();
        if marks_reachable(self.key_scheme, self.layout, self.ctrl_punct_choice(), choice) { choice } else { 0 }
    }

    /// Whether the core's symbol menu is on (`shanjie_engine_set_symbol_menu`): chosen, or followed under key scheme 2.
    pub fn symbol_menu_on(&self) -> bool {
        match self.backtick_in_force() {
            0 => self.key_scheme == 2,
            c => c == 3,
        }
    }

    /// `shanjie_engine_set_backtick_key`'s value: what the backtick does where the symbol menu is off.
    pub fn backtick_key_code(&self) -> u8 {
        match self.backtick_in_force() {
            c @ (1 | 2) => c,
            _ => 0,
        }
    }

    /// Whether Shift with the arrows marks a word (`shanjie_engine_set_user_word_marking`): chosen, or followed, which is on under key scheme 1, whose
    /// input method has it. The Zhuyin layouts only; the core ignores it in the others.
    pub fn user_word_marking_on(&self) -> bool {
        match self.user_word_marking {
            1 => true,
            2 => false,
            _ => self.key_scheme == 1,
        }
    }

    /// The values to store for a `CtrlPunctMode` choice: `CtrlPunct` too, for a version from before it.
    pub fn ctrl_punct_writes(choice: u8) -> [(&'static str, u32); 2] {
        [(VAL_CTRL_PUNCT_MODE, u32::from(choice)), (VAL_CTRL_PUNCT, u32::from(choice == 1))]
    }

    /// The values to store for a `BacktickKey` choice under `key_scheme`: `SymbolMenu` too, for a version from before it.
    pub fn backtick_writes(choice: u8, key_scheme: u8) -> [(&'static str, u32); 2] {
        [(VAL_BACKTICK_KEY, u32::from(choice)), (VAL_SYMBOL_MENU, u32::from(choice == 3 || (choice == 0 && key_scheme == 2)))]
    }

    /// The built-in scheme a non-custom setting selects (`1` GB, anything else Microsoft): the fail-closed fallback when the custom
    /// scheme cannot be read or loaded is always Microsoft (`0`).
    pub fn shuangpin_builtin(&self) -> u32 {
        u32::from(self.shuangpin_scheme == 1)
    }

    /// Whether the Double Pinyin scheme the engine must load changed: the scheme, or the custom file's generation while custom stays selected.
    pub fn affects_shuangpin(&self, other: &Self) -> bool {
        self.shuangpin_scheme != other.shuangpin_scheme
            || (self.shuangpin_scheme == 2 && other.shuangpin_scheme == 2 && self.shuangpin_custom_gen != other.shuangpin_custom_gen)
    }

    /// Parses and clamps all settings from a key-value lookup (missing / wrong-type values are `None`)
    /// and an iterator of raw `(value_name, dword)` pairs from `AppProfiles`.
    pub fn from_lookup<I>(get: impl Fn(&str) -> Option<u32>, raw_profiles: I) -> Self
    where
        I: IntoIterator<Item = (String, u32)>,
    {
        let def = Self::default();
        let mut app_profiles = BTreeMap::new();
        for (name, val) in raw_profiles {
            if val > 1 {
                continue;
            }
            let Some(clean) = sanitize_app_profile_name(&name) else { continue };
            if !app_profiles.contains_key(&clean) && app_profiles.len() >= APP_PROFILES_MAX {
                continue;
            }
            app_profiles.insert(clean, val as u8);
        }
        Self {
            key_scheme: clamp_enum(get(VAL_KEY_SCHEME), 1, def.key_scheme),
            layout: clamp_enum(get(VAL_LAYOUT), 3, def.layout),
            punct_layout: clamp_win_punct_layout(get(VAL_PUNCT_LAYOUT), def.punct_layout),
            ctrl_punct: clamp_bool(get(VAL_CTRL_PUNCT), def.ctrl_punct),
            ctrl_punct_mode: stored_enum(get(VAL_CTRL_PUNCT_MODE), CTRL_PUNCT_MODE_MAX),
            backtick_key: stored_enum(get(VAL_BACKTICK_KEY), BACKTICK_KEY_MAX),
            shift_punct: clamp_enum(get(VAL_SHIFT_PUNCT), SHIFT_PUNCT_MAX, def.shift_punct),
            shift_letter: clamp_enum(get(VAL_SHIFT_LETTER), SHIFT_LETTER_MAX, def.shift_letter),
            symbol_menu: clamp_bool(get(VAL_SYMBOL_MENU), def.symbol_menu),
            space_behavior: clamp_enum(get(VAL_SPACE_BEHAVIOR), SPACE_BEHAVIOR_MAX, def.space_behavior),
            shift_enter_commit_only: clamp_bool(get(VAL_SHIFT_ENTER_COMMIT_ONLY), def.shift_enter_commit_only),
            user_word_marking: clamp_enum(get(VAL_USER_WORD_MARKING), USER_WORD_MARKING_MAX, def.user_word_marking),
            half_punct: clamp_bool(get(VAL_HALF_PUNCT), def.half_punct),
            half_punct_mask: clamp_half_punct_mask(get(VAL_HALF_PUNCT_MASK)),
            profile_mode: clamp_enum(get(VAL_PROFILE_MODE), 2, def.profile_mode),
            app_profiles,
            shuangpin_scheme: clamp_enum(get(VAL_SHUANGPIN_SCHEME), SHUANGPIN_SCHEME_MAX, def.shuangpin_scheme),
            shuangpin_custom_gen: get(VAL_SHUANGPIN_CUSTOM_GEN).unwrap_or(def.shuangpin_custom_gen),
            candidate_forward: clamp_bool(get(VAL_CANDIDATE_FORWARD), def.candidate_forward),
            selection_keys: clamp_enum(get(VAL_SELECTION_KEYS), SELECTION_KEYS_MAX, def.selection_keys),
            prediction: clamp_bool(get(VAL_PREDICTION), def.prediction),
            browser_first_syllable: clamp_bool(get(VAL_BROWSER_FIRST_SYLLABLE), def.browser_first_syllable),
            abbreviation: clamp_bool(get(VAL_ABBREVIATION), def.abbreviation),
            english: clamp_bool(get(VAL_ENGLISH), def.english),
            english_reversal_guard: clamp_bool(get(VAL_ENGLISH_REVERSAL_GUARD), def.english_reversal_guard),
            english_key_order: clamp_bool(get(VAL_ENGLISH_KEY_ORDER), def.english_key_order),
            english_overwrite: clamp_bool(get(VAL_ENGLISH_OVERWRITE), def.english_overwrite),
            english_raw_preedit: clamp_bool(get(VAL_ENGLISH_RAW_PREEDIT), def.english_raw_preedit),
            english_lower_first: clamp_bool(get(VAL_ENGLISH_LOWER_FIRST), def.english_lower_first),
            shift_toggle: clamp_bool(get(VAL_SHIFT_TOGGLE), def.shift_toggle),
            shift_side: clamp_enum(get(VAL_SHIFT_SIDE), 2, def.shift_side),
            cjk_spacing: clamp_bool(get(VAL_CJK_SPACING), def.cjk_spacing),
            simplified_output: clamp_bool(get(VAL_SIMPLIFIED_OUTPUT), def.simplified_output),
            demote_sensitive: clamp_bool(get(VAL_DEMOTE_SENSITIVE), def.demote_sensitive),
            rerank: clamp_bool(get(VAL_RERANK), def.rerank),
            rerank_level: clamp_enum(get(VAL_RERANK_LEVEL), 2, def.rerank_level),
            pack_acg: clamp_bool(get(VAL_PACK_ACG), def.pack_acg),
            pack_quotes: clamp_bool(get(VAL_PACK_QUOTES), def.pack_quotes),
            pack_it: clamp_bool(get(VAL_PACK_IT), def.pack_it),
            pack_meme: clamp_bool(get(VAL_PACK_MEME), def.pack_meme),
            pack_beauty: clamp_bool(get(VAL_PACK_BEAUTY), def.pack_beauty),
            pack_medical: clamp_bool(get(VAL_PACK_MEDICAL), def.pack_medical),
            pack_legal: clamp_bool(get(VAL_PACK_LEGAL), def.pack_legal),
            pack_astro: clamp_bool(get(VAL_PACK_ASTRO), def.pack_astro),
            pack_acgmeme: clamp_bool(get(VAL_PACK_ACGMEME), def.pack_acgmeme),
            fuzzy_flags: clamp_fuzzy_flags(get(VAL_FUZZY_FLAGS)),
            tone3_sandhi: clamp_bool(get(VAL_TONE3_SANDHI), def.tone3_sandhi),
            candidate_vertical: clamp_bool(get(VAL_CANDIDATE_VERTICAL), def.candidate_vertical),
            candidate_size: clamp_enum(get(VAL_CANDIDATE_SIZE), CANDIDATE_SIZE_MAX, def.candidate_size),
            diag_log: clamp_bool(get(VAL_DIAG_LOG), def.diag_log),
            asset_mode: clamp_enum(get(VAL_ASSET_MODE), ASSET_MODE_MAX, def.asset_mode),
        }
    }

    /// Full 9-bit pack mask (`SHANJIE_PACK_*`).
    pub fn packs_mask(&self) -> u32 {
        (u32::from(self.pack_acg) * PACK_ACG)
            | (u32::from(self.pack_quotes) * PACK_QUOTES)
            | (u32::from(self.pack_it) * PACK_IT)
            | (u32::from(self.pack_meme) * PACK_MEME)
            | (u32::from(self.pack_beauty) * PACK_BEAUTY)
            | (u32::from(self.pack_medical) * PACK_MEDICAL)
            | (u32::from(self.pack_legal) * PACK_LEGAL)
            | (u32::from(self.pack_astro) * PACK_ASTRO)
            | (u32::from(self.pack_acgmeme) * PACK_ACGMEME)
    }

    /// Copies the nine `pack_*` flags from `other` (the single place a failed rebuild restores the pack state it kept).
    pub fn copy_pack_flags_from(&mut self, other: &Self) {
        self.pack_acg = other.pack_acg;
        self.pack_quotes = other.pack_quotes;
        self.pack_it = other.pack_it;
        self.pack_meme = other.pack_meme;
        self.pack_beauty = other.pack_beauty;
        self.pack_medical = other.pack_medical;
        self.pack_legal = other.pack_legal;
        self.pack_astro = other.pack_astro;
        self.pack_acgmeme = other.pack_acgmeme;
    }

    /// W1-active pack mask: restricted to the packs currently shipped in the MSI (`ACG | IT = 0x5`).
    pub fn w1_packs_mask(&self) -> u32 {
        self.packs_mask() & W1_PACKS_MASK
    }

    /// Effective 27-bit half-width punctuation mask (`0` when `half_punct` is off).
    pub fn effective_half_punct_mask(&self) -> u32 {
        if self.half_punct {
            self.half_punct_mask & HALF_PUNCT_ALL_MASK
        } else {
            0
        }
    }

    /// Projects settings into the fixed-width, zero-string wire `ClientConfig`.
    pub fn to_client_config(&self, config_gen: u64, rerank_levels_mask: u8, learning_status_flags: u8) -> ClientConfig {
        ClientConfig {
            config_gen,
            key_scheme: self.key_scheme.min(1),
            layout: self.layout.min(3),
            punct_layout: match self.punct_layout {
                0 | 1 | 3 => self.punct_layout,
                _ => 0,
            },
            half_punct_mask: self.effective_half_punct_mask(),
            english: self.english,
            shift_toggle: self.shift_toggle,
            shift_side: self.shift_side.min(2),
            cjk_spacing: self.cjk_spacing,
            prediction: self.prediction,
            browser_first_syllable: self.browser_first_syllable,
            abbreviation: self.abbreviation,
            candidate_vertical: self.candidate_vertical,
            profile_mode: self.profile_mode.min(2),
            diag_log: self.diag_log,
            rerank_levels_mask: rerank_levels_mask & 0x07,
            learning_status_flags: learning_status_flags & 0x03,
            demote_sensitive: self.demote_sensitive,
            rerank: self.rerank,
            loaded_packs_mask: 0,
            app_chat_state: crate::APP_CHAT_HIDDEN,
            update_avail: (0, 0, 0),
            candidate_size: self.candidate_size.min(CANDIDATE_SIZE_MAX),
            ctrl_punct: self.ctrl_punct_choice() == 1,
            space_behavior: self.space_behavior.min(SPACE_BEHAVIOR_MAX),
            simplified_output: self.simplified_output,
            shift_punct: self.shift_punct.min(SHIFT_PUNCT_MAX),
            ctrl_punct_mode: self.ctrl_punct_choice(),
        }
    }

    /// Whether any field carried by `ClientConfig` changed.
    pub fn affects_client_config(&self, other: &Self) -> bool {
        self.to_client_config(0, 0, 0) != other.to_client_config(0, 0, 0)
    }

    /// Whether any W1-active in-place engine setter changed (`KeyScheme`, `DemoteSensitive`, `Rerank`, `RerankLevel`).
    pub fn affects_w1_engine_setter(&self, other: &Self) -> bool {
        self.key_scheme != other.key_scheme
            || self.demote_sensitive != other.demote_sensitive
            || self.rerank != other.rerank
            || self.rerank_level != other.rerank_level
    }

    /// Whether any W1-active pack bit changed (triggers `ShanjieShared` background rebuild).
    pub fn affects_w1_packs(&self, other: &Self) -> bool {
        self.w1_packs_mask() != other.w1_packs_mask()
    }

    /// Whether any W1-relevant behavior (engine setter, W1 packs, `ClientConfig`, or diagnostics) changed.
    pub fn affects_w1_anything(&self, other: &Self) -> bool {
        self.affects_w1_engine_setter(other) || self.affects_w1_packs(other) || self.affects_client_config(other) || self.diag_log != other.diag_log
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn defaults_match_contract() {
        let s = Settings::default();
        assert_eq!(s.key_scheme, 1);
        assert_eq!(s.layout, 0);
        assert_eq!(s.punct_layout, 0);
        assert!(!s.ctrl_punct);
        assert!(!s.symbol_menu);
        assert_eq!(s.space_behavior, 0);
        assert!(!s.shift_enter_commit_only);
        assert!(!s.half_punct);
        assert_eq!(s.half_punct_mask, 0x0060_99FF);
        assert_eq!(s.profile_mode, 0);
        assert!(s.app_profiles.is_empty());
        assert!(!s.candidate_forward);
        assert_eq!(s.selection_keys, 0);
        assert!(s.user_word_marking == 0 && s.user_word_marking_on(), "it follows, and the default key habit has it");
        assert!(s.prediction);
        assert!(!s.browser_first_syllable);
        assert!(!s.abbreviation);
        assert!(s.english);
        assert!(s.english_reversal_guard);
        assert!(s.english_key_order);
        assert!(!s.english_overwrite);
        assert!(!s.english_raw_preedit);
        assert!(!s.english_lower_first);
        assert!(s.shift_toggle);
        assert_eq!(s.shift_side, 0);
        assert!(!s.cjk_spacing);
        assert!(!s.simplified_output);
        assert!(s.demote_sensitive);
        assert!(s.rerank);
        assert_eq!(s.rerank_level, 1);
        assert!(s.pack_acg && !s.pack_quotes && s.pack_it && s.pack_meme && s.pack_beauty && !s.pack_medical && !s.pack_legal && !s.pack_astro);
        assert_eq!(s.packs_mask(), PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY);
        assert_eq!(s.packs_mask(), 29);
        assert_eq!(s.w1_packs_mask(), 0x5);
        assert_eq!(s.fuzzy_flags, 0);
        assert!(s.tone3_sandhi);
        assert!(s.candidate_vertical);
        assert_eq!(s.candidate_size, 0);
        assert!(s.diag_log);
        assert_eq!(s.asset_mode, 0);
    }

    /// MEM-MODE-SWITCH-1: `AssetMode` loads 0 and 1 as written; a missing value or anything above 1 loads as 0 (memory first).
    #[test]
    fn asset_mode_loads_0_and_1_and_clamps_the_rest_to_memory_first() {
        for (v, want) in [(Some(0u32), 0u8), (Some(1), 1), (Some(2), 0), (Some(u32::MAX), 0), (None, 0)] {
            let s = Settings::from_lookup(|k| if k == VAL_ASSET_MODE { v } else { None }, std::iter::empty());
            assert_eq!(s.asset_mode, want, "AssetMode {v:?}");
        }
    }

    /// LINUX-C8: key scheme 2 and punctuation layout 2 exist only on Linux (`linux/engine/src/config.rs` sets them itself). A registry value of 2 is out of range here, so Windows
    /// loads the defaults (1 and 0), and the `ClientConfig` the text service reads never carries a 2. Punctuation layout 3 (Pinyin/Shuangpin) is valid on Windows too.
    #[test]
    fn registry_key_scheme_2_and_punct_layout_2_load_as_the_windows_defaults() {
        let mut m = HashMap::new();
        m.insert(VAL_KEY_SCHEME, 2u32);
        m.insert(VAL_PUNCT_LAYOUT, 2u32);
        let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
        assert_eq!((s.key_scheme, s.punct_layout), (1, 0));
        let c = s.to_client_config(1, 0, 0);
        assert_eq!((c.key_scheme, c.punct_layout), (1, 0));
        // 0, 1, and 3 still load as written and project to ClientConfig.
        for (ks, pl) in [(0u32, 1u32), (0, 3), (1, 3)] {
            m.insert(VAL_KEY_SCHEME, ks);
            m.insert(VAL_PUNCT_LAYOUT, pl);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!((s.key_scheme, s.punct_layout), (ks as u8, pl as u8));
            let c = s.to_client_config(1, 0, 0);
            assert_eq!((c.key_scheme, c.punct_layout), (ks as u8, pl as u8));
        }
        // 4 and invalid values fall back to default 0.
        m.insert(VAL_PUNCT_LAYOUT, 4);
        assert_eq!(Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty()).punct_layout, 0);
        let mut bad_s = Settings::default();
        bad_s.punct_layout = 2;
        assert_eq!(bad_s.to_client_config(1, 0, 0).punct_layout, 0);
        bad_s.punct_layout = 4;
        assert_eq!(bad_s.to_client_config(1, 0, 0).punct_layout, 0);
    }

    #[test]
    fn out_of_range_dwords_clamp_safely_to_defaults() {
        let mut m = HashMap::new();
        m.insert(VAL_KEY_SCHEME, 99u32);
        m.insert(VAL_LAYOUT, 4);
        m.insert(VAL_PUNCT_LAYOUT, u32::MAX);
        m.insert(VAL_HALF_PUNCT, 2);
        m.insert(VAL_HALF_PUNCT_MASK, 0xFFFF_FFFF);
        m.insert(VAL_PROFILE_MODE, 3);
        m.insert(VAL_CANDIDATE_FORWARD, 2);
        m.insert(VAL_PREDICTION, 2);
        m.insert(VAL_SHIFT_TOGGLE, 2);
        m.insert(VAL_SHIFT_SIDE, 3);
        m.insert("LegacyUnusedToggle", 1);
        m.insert(VAL_RERANK, 5);
        m.insert(VAL_RERANK_LEVEL, 3);
        m.insert(VAL_FUZZY_FLAGS, 64);
        m.insert(VAL_TONE3_SANDHI, 2);
        m.insert(VAL_CANDIDATE_VERTICAL, 2);
        m.insert(VAL_CANDIDATE_SIZE, 3);
        m.insert(VAL_DIAG_LOG, 7);

        let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
        let def = Settings::default();
        assert_eq!(s.key_scheme, def.key_scheme);
        assert_eq!(s.layout, def.layout);
        assert_eq!(s.punct_layout, def.punct_layout);
        assert_eq!(s.half_punct, def.half_punct);
        assert_eq!(s.half_punct_mask, HALF_PUNCT_ALL_MASK);
        assert_eq!(s.profile_mode, def.profile_mode);
        assert_eq!(s.candidate_forward, def.candidate_forward);
        assert_eq!(s.prediction, def.prediction);
        assert_eq!(s.shift_toggle, def.shift_toggle);
        assert_eq!(s.shift_side, def.shift_side);
        assert_eq!(s.rerank, def.rerank);
        assert_eq!(s.rerank_level, def.rerank_level);
        assert_eq!(s.fuzzy_flags, 0);
        assert_eq!(s.tone3_sandhi, def.tone3_sandhi);
        assert_eq!(s.candidate_vertical, def.candidate_vertical);
        assert_eq!(s.candidate_size, def.candidate_size);
        assert_eq!(s.diag_log, def.diag_log);

        // Effective half_punct_mask is 0 while half_punct is off, and masked to 27 bits when on.
        assert_eq!(s.to_client_config(1, 7, 1).half_punct_mask, 0);
        let mut on = s.clone();
        on.half_punct = true;
        assert_eq!(on.to_client_config(1, 7, 1).half_punct_mask, HALF_PUNCT_ALL_MASK);

        // Layout accepts 0..=3 (3 = Pinyin) and projects cleanly to ClientConfig; out-of-range clamps.
        for layout in 0u32..=3 {
            let mut lm = HashMap::new();
            lm.insert(VAL_LAYOUT, layout);
            let ls = Settings::from_lookup(|k| lm.get(k).copied(), std::iter::empty());
            assert_eq!(ls.layout, layout as u8);
            assert_eq!(ls.to_client_config(1, 0, 0).layout, layout as u8);
        }
        let mut s_oob_layout = Settings::default();
        s_oob_layout.layout = 9;
        assert_eq!(s_oob_layout.to_client_config(1, 0, 0).layout, 3);
    }

    #[test]
    fn app_profiles_sanitizes_and_caps_at_256() {
        let mut raw = vec![
            ("Notepad.EXE".to_string(), 0u32),
            ("code-insiders_1.exe".to_string(), 1),
            ("bad/path.exe".to_string(), 0),
            ("bad\\path.exe".to_string(), 0),
            ("has space.exe".to_string(), 0),
            ("".to_string(), 0),
            (".".to_string(), 0),
            ("..".to_string(), 0),
            ("bad_value.exe".to_string(), 2),
            ("a".repeat(129), 0),
            ("a".repeat(128), 1),
            ("中文.exe".to_string(), 0),
        ];
        for i in 0..300 {
            raw.push((format!("app{i:03}.exe"), (i % 2) as u32));
        }
        let s = Settings::from_lookup(|_| None, raw);
        assert_eq!(s.app_profiles.len(), APP_PROFILES_MAX);
        assert_eq!(s.app_profiles.get("notepad.exe"), Some(&0));
        assert_eq!(s.app_profiles.get("code-insiders_1.exe"), Some(&1));
        assert_eq!(s.app_profiles.get(&"a".repeat(128)), Some(&1));
        assert!(!s.app_profiles.contains_key("bad/path.exe"));
        assert!(!s.app_profiles.contains_key("bad_value.exe"));
    }

    #[test]
    fn half_punct_catalog_covers_all_27_unique_bits() {
        let mut mask = 0u32;
        for (bit, _) in HALF_PUNCT_ITEMS {
            assert!(bit < 27);
            assert_eq!(mask & (1 << bit), 0, "duplicate bit {bit}");
            mask |= 1 << bit;
        }
        assert_eq!(mask, HALF_PUNCT_ALL_MASK);
    }

    #[test]
    fn shift_toggle_and_side_parse_clamp_project_and_affect_client_config() {
        let def = Settings::default();
        assert!(def.shift_toggle);
        assert_eq!(def.shift_side, 0);

        // Absent HKCU ShiftToggle -> default true; out-of-range (>= 2) clamps back to default true.
        let s_none = Settings::from_lookup(|_| None, std::iter::empty());
        assert!(s_none.shift_toggle);
        assert_eq!(s_none.shift_side, 0);
        assert!(!s_none.affects_client_config(&def));

        let mut m_oob_toggle = HashMap::new();
        m_oob_toggle.insert(VAL_SHIFT_TOGGLE, 2u32);
        let s_oob_toggle = Settings::from_lookup(|k| m_oob_toggle.get(k).copied(), std::iter::empty());
        assert!(s_oob_toggle.shift_toggle);
        assert!(!s_oob_toggle.affects_client_config(&def));

        // Explicit HKCU ShiftToggle = 0 stays false and differs from default ClientConfig.
        for side in 0u32..=2 {
            let mut m = HashMap::new();
            m.insert(VAL_SHIFT_TOGGLE, 0u32);
            m.insert(VAL_SHIFT_SIDE, side);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert!(!s.shift_toggle);
            assert_eq!(s.shift_side, side as u8);

            let cc = s.to_client_config(1, 0, 0);
            assert!(!cc.shift_toggle);
            assert_eq!(cc.shift_side, side as u8);
            assert!(s.affects_client_config(&def));
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }

        // Explicit HKCU ShiftToggle = 1 stays true across all ShiftSide values (0..=2).
        for side in 0u32..=2 {
            let mut m = HashMap::new();
            m.insert(VAL_SHIFT_TOGGLE, 1u32);
            m.insert(VAL_SHIFT_SIDE, side);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert!(s.shift_toggle);
            assert_eq!(s.shift_side, side as u8);

            let cc = s.to_client_config(1, 0, 0);
            assert!(cc.shift_toggle);
            assert_eq!(cc.shift_side, side as u8);
            assert_eq!(s.affects_client_config(&def), side != 0);
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }

        // Changing only shift_side affects ClientConfig, and out-of-range shift_side clamps in to_client_config too.
        let mut s1 = Settings::default();
        s1.shift_side = 1;
        assert!(s1.affects_client_config(&def));
        let mut s_oob = Settings::default();
        s_oob.shift_side = 9;
        assert_eq!(s_oob.to_client_config(1, 0, 0).shift_side, 2);
    }

    #[test]
    fn candidate_forward_parses_clamps_and_does_not_affect_client_config() {
        let def = Settings::default();
        assert!(!def.candidate_forward);

        // None -> false
        let s_none = Settings::from_lookup(|_| None, std::iter::empty());
        assert!(!s_none.candidate_forward);

        // Some(0) -> false, Some(1) -> true, Some(2) -> false (clamps to default)
        for (raw, want) in [(0u32, false), (1, true), (2, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_CANDIDATE_FORWARD, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.candidate_forward, want, "raw={raw}");
            assert!(!s.affects_client_config(&def));
        }
    }

    #[test]
    fn user_word_marking_follows_the_key_scheme_unless_it_is_chosen() {
        for (raw, want) in [(None, 0u8), (Some(0u32), 0), (Some(1), 1), (Some(2), 2), (Some(3), 0), (Some(256), 0), (Some(u32::MAX), 0)] {
            for key_scheme in 0..=2 {
                let mut s = Settings::from_lookup(|k| raw.filter(|_| k == VAL_USER_WORD_MARKING), std::iter::empty());
                s.key_scheme = key_scheme;
                assert_eq!(s.user_word_marking, want, "raw={raw:?}");
                assert_eq!(s.user_word_marking_on(), want == 1 || (want == 0 && key_scheme == 1), "raw={raw:?} key_scheme={key_scheme}");
                let def = Settings { key_scheme, ..Settings::default() };
                assert!(!s.affects_client_config(&def) && !s.affects_w1_engine_setter(&def) && !s.affects_w1_packs(&def));
            }
        }
    }

    #[test]
    fn selection_keys_parses_clamps_and_does_not_affect_client_config() {
        let def = Settings::default();
        assert_eq!(Settings::from_lookup(|_| None, std::iter::empty()).selection_keys, 0);
        for (raw, want) in [(0u32, 0u8), (1, 1), (2, 0), (256, 0), (257, 0), (u32::MAX, 0)] {
            let s = Settings::from_lookup(|k| (k == VAL_SELECTION_KEYS).then_some(raw), std::iter::empty());
            assert_eq!(s.selection_keys, want, "raw={raw}");
            assert!(!s.affects_client_config(&def) && !s.affects_w1_engine_setter(&def) && !s.affects_w1_packs(&def));
        }
    }

    #[test]
    fn english_raw_preedit_parses_clamps_and_does_not_affect_client_config() {
        let def = Settings::default();
        assert!(!def.english_raw_preedit);
        let s_none = Settings::from_lookup(|_| None, std::iter::empty());
        assert!(!s_none.english_raw_preedit);
        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_ENGLISH_RAW_PREEDIT, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.english_raw_preedit, want, "raw={raw}");
            assert!(!s.affects_client_config(&def));
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }
    }

    #[test]
    fn english_lower_first_parses_clamps_and_does_not_affect_client_config() {
        let def = Settings::default();
        assert!(!Settings::from_lookup(|_| None, std::iter::empty()).english_lower_first);
        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let s = Settings::from_lookup(|k| (k == VAL_ENGLISH_LOWER_FIRST).then_some(raw), std::iter::empty());
            assert_eq!(s.english_lower_first, want, "raw={raw}");
            assert!(!s.affects_client_config(&def) && !s.affects_w1_engine_setter(&def) && !s.affects_w1_packs(&def));
        }
    }

    #[test]
    fn candidate_size_parses_clamps_projects_and_affects_client_config() {
        let def = Settings::default();
        assert_eq!(def.candidate_size, 0);
        assert_eq!(def.to_client_config(1, 0, 0).candidate_size, 0);

        for raw in 0u32..=2 {
            let mut m = HashMap::new();
            m.insert(VAL_CANDIDATE_SIZE, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.candidate_size, raw as u8);
            assert_eq!(s.to_client_config(1, 0, 0).candidate_size, raw as u8);
            assert_eq!(s.affects_client_config(&def), raw != 0);
            assert_eq!(s.affects_w1_anything(&def), raw != 0);
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }
        for bad in [3u32, 99, u32::MAX] {
            let mut m = HashMap::new();
            m.insert(VAL_CANDIDATE_SIZE, bad);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.candidate_size, 0, "bad={bad} falls back to 0");
        }
        let mut oob = Settings::default();
        oob.candidate_size = 9;
        assert_eq!(oob.to_client_config(1, 0, 0).candidate_size, CANDIDATE_SIZE_MAX);
    }

    #[test]
    fn medical_and_legal_packs_parse_clamp_and_mask() {
        let def = Settings::default();
        assert_eq!(def.packs_mask(), 29);

        // Absent -> default false, mask 29.
        let s_none = Settings::from_lookup(|_| None, std::iter::empty());
        assert!(!s_none.pack_medical && !s_none.pack_legal && !s_none.pack_astro);
        assert_eq!(s_none.packs_mask(), 29);

        // 0 -> false, 1 -> true, out-of-range (2, u32::MAX) -> default false via clamp_bool.
        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_PACK_MEDICAL, raw);
            m.insert(VAL_PACK_LEGAL, raw);
            m.insert(VAL_PACK_ASTRO, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.pack_medical, want, "medical raw={raw}");
            assert_eq!(s.pack_legal, want, "legal raw={raw}");
            assert_eq!(s.pack_astro, want, "astro raw={raw}");
            let expected_mask = if want { 29 | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO } else { 29 };
            assert_eq!(s.packs_mask(), expected_mask, "raw={raw}");
        }

        // All 9 packs enabled -> 0x1FF (511).
        let mut all = HashMap::new();
        for key in [
            VAL_PACK_ACG,
            VAL_PACK_QUOTES,
            VAL_PACK_IT,
            VAL_PACK_MEME,
            VAL_PACK_BEAUTY,
            VAL_PACK_MEDICAL,
            VAL_PACK_LEGAL,
            VAL_PACK_ASTRO,
            VAL_PACK_ACGMEME,
        ] {
            all.insert(key, 1u32);
        }
        let s_all = Settings::from_lookup(|k| all.get(k).copied(), std::iter::empty());
        assert!(s_all.pack_acg && s_all.pack_quotes && s_all.pack_it && s_all.pack_meme && s_all.pack_beauty && s_all.pack_medical && s_all.pack_legal && s_all.pack_astro && s_all.pack_acgmeme);
        assert_eq!(s_all.packs_mask(), 0x1FF);
        assert_eq!(s_all.packs_mask(), 511);
    }

    /// MEME9-S3: `PackAcgmeme` defaults off (mask stays 29), parses with `clamp_bool` like the other eight packs, and sets bit 256.
    #[test]
    fn acgmeme_pack_parses_clamps_and_sets_bit_256() {
        assert_eq!(PACK_ACGMEME, 256);
        assert_eq!(VAL_PACK_ACGMEME, "PackAcgmeme");
        let def = Settings::default();
        assert!(!def.pack_acgmeme);
        assert_eq!(def.packs_mask(), 29);
        // 0 -> false, 1 -> true, any other raw (42, 2, u32::MAX) -> the default (false) via clamp_bool.
        for (raw, want) in [(0u32, false), (1, true), (42, false), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_PACK_ACGMEME, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.pack_acgmeme, want, "acgmeme raw={raw}");
            assert_eq!(s.packs_mask(), if want { 29 | PACK_ACGMEME } else { 29 }, "raw={raw}");
        }
    }

    /// MEME9-S3: `copy_pack_flags_from` copies all nine pack flags and nothing else.
    #[test]
    fn copy_pack_flags_from_copies_all_nine_flags() {
        let mut all = HashMap::new();
        for key in [
            VAL_PACK_ACG,
            VAL_PACK_QUOTES,
            VAL_PACK_IT,
            VAL_PACK_MEME,
            VAL_PACK_BEAUTY,
            VAL_PACK_MEDICAL,
            VAL_PACK_LEGAL,
            VAL_PACK_ASTRO,
            VAL_PACK_ACGMEME,
        ] {
            all.insert(key, 1u32);
        }
        let on = Settings::from_lookup(|k| all.get(k).copied(), std::iter::empty());
        let mut none = HashMap::new();
        for key in all.keys() {
            none.insert(*key, 0u32);
        }
        let off = Settings::from_lookup(|k| none.get(k).copied(), std::iter::empty());
        assert_eq!((on.packs_mask(), off.packs_mask()), (0x1FF, 0));
        let mut a = off.clone();
        a.layout = 1;
        a.copy_pack_flags_from(&on);
        assert_eq!(a.packs_mask(), 0x1FF, "off -> on copies every bit");
        assert_eq!(a.layout, 1, "non-pack fields are untouched");
        let mut b = on.clone();
        b.copy_pack_flags_from(&off);
        assert_eq!(b.packs_mask(), 0, "on -> off copies every bit");
        // Each single bit round-trips through the copy.
        for bit in 0..9 {
            let mut one = HashMap::new();
            for (i, key) in [VAL_PACK_ACG, VAL_PACK_QUOTES, VAL_PACK_IT, VAL_PACK_MEME, VAL_PACK_BEAUTY, VAL_PACK_MEDICAL, VAL_PACK_LEGAL, VAL_PACK_ASTRO, VAL_PACK_ACGMEME].iter().enumerate() {
                one.insert(*key, u32::from(i == bit));
            }
            let src = Settings::from_lookup(|k| one.get(k).copied(), std::iter::empty());
            let mut dst = off.clone();
            dst.copy_pack_flags_from(&src);
            assert_eq!(dst.packs_mask(), 1 << bit, "bit {bit}");
        }
    }

    #[test]
    fn shuangpin_scheme_and_gen_parse_clamp_and_stay_out_of_client_config() {
        let def = Settings::default();
        assert_eq!((def.shuangpin_scheme, def.shuangpin_custom_gen), (0, 0));
        for (raw, want) in [(0u32, 0u8), (1, 1), (2, 2), (3, 0), (u32::MAX, 0)] {
            let mut m = HashMap::new();
            m.insert(VAL_SHUANGPIN_SCHEME, raw);
            m.insert(VAL_SHUANGPIN_CUSTOM_GEN, 7);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.shuangpin_scheme, want, "raw={raw}");
            assert_eq!(s.shuangpin_custom_gen, 7);
            assert!(!s.affects_client_config(&def), "the scheme never reaches ClientConfig");
            // Fail-closed built-in: only `1` selects GB; custom and anything else fall back to Microsoft.
            assert_eq!(s.shuangpin_builtin(), u32::from(want == 1));
        }
        let mut a = Settings::default();
        let mut b = Settings::default();
        assert!(!a.affects_shuangpin(&b));
        b.shuangpin_custom_gen = 5;
        assert!(!a.affects_shuangpin(&b), "a generation change outside the custom scheme reloads nothing");
        a.shuangpin_scheme = 2;
        b.shuangpin_scheme = 2;
        assert!(a.affects_shuangpin(&b), "a new custom file while custom stays selected reloads");
        b.shuangpin_custom_gen = 0;
        assert!(!a.affects_shuangpin(&b));
        b.shuangpin_scheme = 1;
        assert!(a.affects_shuangpin(&b));
    }

    #[test]
    fn shuangpin_custom_name_sanitizer_follows_the_sec06_order() {
        assert_eq!(sanitize_shuangpin_custom_name("微軟雙拼.json").as_deref(), Some("微軟雙拼.json"));
        assert_eq!(sanitize_shuangpin_custom_name("  a b.yaml \t").as_deref(), Some("a b.yaml"));
        // Separators refuse the whole name (no split at `:`, so no ADS or path survives).
        for bad in ["a.json:stream", "C:\\a\\b.json", "a/b.json", "\\\\server\\share\\a.json", ":"] {
            assert_eq!(sanitize_shuangpin_custom_name(bad), None, "{bad:?}");
        }
        // Hidden characters go first, then trim: what is left must not be empty, `.` or `..`.
        for bad in ["\u{202E}..\u{202C}", "\u{200B}  ", "", " ", ".", "\u{FEFF}.", "\u{E0041}\u{2066}", "\u{0}\u{7F}\u{85}", "\u{2028}..\u{2029}"] {
            assert_eq!(sanitize_shuangpin_custom_name(bad), None, "{bad:?}");
        }
        assert_eq!(sanitize_shuangpin_custom_name("a\u{202E}b\u{200D}c\u{0}d\u{1F}e.json").as_deref(), Some("abcde.json"));
        // 65 CJK characters: 3 bytes each, so the 128-byte cap stops at 42 (126 bytes).
        let long: String = "雙".repeat(65);
        let cut = sanitize_shuangpin_custom_name(&long).unwrap();
        assert_eq!((cut.chars().count(), cut.len()), (42, 126));
        // 65 ASCII characters: the 64-scalar cap.
        assert_eq!(sanitize_shuangpin_custom_name(&"a".repeat(65)).unwrap().len(), 64);
        // A cut that ends in spaces is trimmed again.
        let spaced = format!("{}{}", "a".repeat(63), "  b");
        assert_eq!(sanitize_shuangpin_custom_name(&spaced).as_deref(), Some("a".repeat(63).as_str()));
        // Unpaired surrogates never reach the sanitizer: the caller converts strictly (`String::from_utf16`).
        assert!(String::from_utf16(&[0x61, 0xD800, 0x62]).ok().and_then(|s| sanitize_shuangpin_custom_name(&s)).is_none());
    }

    /// docs/spec/keys-and-composition.md §4.1.5: without the new values nothing a user has changes; a stored one decides alone; what is written for an
    /// earlier version is what it does there.
    #[test]
    fn the_key_habit_details_read_the_older_values_and_come_before_them() {
        let of = |vals: &[(&str, u32)]| Settings::from_lookup(|k| vals.iter().find(|(n, _)| *n == k).map(|v| v.1), std::iter::empty());
        let got = |s: &Settings| (s.ctrl_punct_choice(), s.symbol_menu_on(), s.backtick_key_code(), s.shift_punct, s.shift_letter);
        for scheme in [0u32, 1] {
            let old = |vals: &[(&str, u32)]| got(&of(&[&[(VAL_KEY_SCHEME, scheme)][..], vals].concat()));
            assert_eq!(old(&[]), (0, false, 0, 0, 0));
            assert_eq!(old(&[(VAL_CTRL_PUNCT, 0), (VAL_SYMBOL_MENU, 0)]), (0, false, 0, 0, 0), "CtrlPunct 0 is not off: key scheme 1 has the keys");
            assert_eq!(old(&[(VAL_CTRL_PUNCT, 1), (VAL_SYMBOL_MENU, 1)]), (1, true, 0, 0, 0));
            for older in [&[][..], &[(VAL_CTRL_PUNCT, 0), (VAL_SYMBOL_MENU, 0)], &[(VAL_CTRL_PUNCT, 1), (VAL_SYMBOL_MENU, 1)]] {
                for (mode, want) in [(0, 0), (1, 1), (2, 2)] {
                    assert_eq!(old(&[older, &[(VAL_CTRL_PUNCT_MODE, mode)]].concat()).0, want, "CtrlPunctMode {mode} decides alone");
                }
                for (key, menu, code) in [(0, false, 0), (1, false, 1), (2, false, 2), (3, true, 0)] {
                    let g = old(&[older, &[(VAL_BACKTICK_KEY, key)]].concat());
                    assert_eq!((g.1, g.2), (menu, code), "BacktickKey {key} decides alone");
                }
                let bad = &[(VAL_CTRL_PUNCT_MODE, 3), (VAL_BACKTICK_KEY, 4), (VAL_SHIFT_PUNCT, 2), (VAL_SHIFT_LETTER, u32::MAX)];
                assert_eq!(old(&[older, bad].concat()), old(older), "a value out of range is no value");
            }
            for choice in 0..=CTRL_PUNCT_MODE_MAX {
                let writes = Settings::ctrl_punct_writes(choice);
                assert_eq!(of(&writes).ctrl_punct_choice(), choice);
                assert_eq!(of(&writes[1..]).ctrl_punct_choice() == 1, choice == 1, "an earlier version has it on or as its key scheme says");
            }
            for choice in 0..=BACKTICK_KEY_MAX {
                let writes = Settings::backtick_writes(choice, scheme as u8);
                assert_eq!(of(&writes).backtick_choice(), choice);
                assert_eq!(of(&writes[1..]).symbol_menu_on(), choice == 3);
            }
        }
        assert_eq!(got(&of(&[(VAL_SHIFT_PUNCT, 1), (VAL_SHIFT_LETTER, 2)])), (0, false, 0, 1, 2));
        // What a DLL decides by is on the wire; the other two act where it takes every key anyway.
        for (vals, wire) in [
            (&[][..], (0, 0, false)),
            (&[(VAL_CTRL_PUNCT, 1)], (0, 1, true)),
            (&[(VAL_CTRL_PUNCT, 1), (VAL_CTRL_PUNCT_MODE, 2)], (0, 2, false)),
            (&[(VAL_CTRL_PUNCT_MODE, 1), (VAL_SHIFT_PUNCT, 1)], (1, 1, true)),
            (&[(VAL_BACKTICK_KEY, 2), (VAL_SHIFT_LETTER, 1)], (0, 0, false)),
        ] {
            let c = of(vals).to_client_config(1, 0, 0);
            assert_eq!((c.shift_punct, c.ctrl_punct_mode, c.ctrl_punct), wire, "{vals:?}");
            assert_eq!(of(vals).affects_client_config(&Settings::default()), wire != (0, 0, false));
        }
        for (scheme, layout, ctrl, backtick, want) in [(1, 0, 2, 1, false), (1, 1, 2, 3, false), (1, 0, 2, 0, true), (1, 0, 2, 2, true), (1, 0, 0, 1, true), (1, 0, 1, 3, true), (1, 2, 2, 1, true), (0, 0, 2, 1, true), (2, 0, 2, 1, true)] {
            assert_eq!(marks_reachable(scheme, layout, ctrl, backtick), want, "{scheme} {layout} {ctrl} {backtick}");
            // Stored all the same (the layout or the key scheme changed elsewhere), the backtick follows the key scheme, and the choice stays.
            let s = Settings { key_scheme: scheme, layout, ctrl_punct_mode: Some(ctrl), backtick_key: Some(backtick), ..Settings::default() };
            let acts = if want { backtick } else { 0 };
            assert_eq!((s.symbol_menu_on(), s.backtick_key_code()), (acts == 3 || (acts == 0 && scheme == 2), if acts == 3 { 0 } else { acts }));
            assert_eq!(s.backtick_choice(), backtick);
        }
    }

    #[test]
    fn ctrl_punct_and_space_behavior_parse_clamp_and_project_to_client_config() {
        let def = Settings::default();
        assert!(!def.ctrl_punct);
        assert_eq!(def.space_behavior, 0);
        assert!(!def.to_client_config(1, 0, 0).ctrl_punct);
        assert_eq!(def.to_client_config(1, 0, 0).space_behavior, 0);

        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_CTRL_PUNCT, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.ctrl_punct, want, "ctrl_punct raw={raw}");
            assert_eq!(s.to_client_config(1, 0, 0).ctrl_punct, want);
            assert_eq!(s.affects_client_config(&def), want);
        }

        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_SYMBOL_MENU, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.symbol_menu, want, "symbol_menu raw={raw}");
            assert!(!s.affects_client_config(&def), "symbol_menu is not in ClientConfig (no field of the wire)");
        }

        for raw in 0u32..=u32::from(SPACE_BEHAVIOR_MAX) {
            let mut m = HashMap::new();
            m.insert(VAL_SPACE_BEHAVIOR, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.space_behavior, raw as u8);
            assert_eq!(s.to_client_config(1, 0, 0).space_behavior, raw as u8);
            assert_eq!(s.affects_client_config(&def), raw != 0);
        }

        for bad in [3u32, 99, u32::MAX] {
            let mut m = HashMap::new();
            m.insert(VAL_SPACE_BEHAVIOR, bad);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.space_behavior, 0, "bad space_behavior={bad} falls back to 0");
        }

        let mut oob = Settings::default();
        oob.space_behavior = 9;
        assert_eq!(oob.to_client_config(1, 0, 0).space_behavior, SPACE_BEHAVIOR_MAX);
    }

    #[test]
    fn simplified_output_parses_clamps_projects_and_affects_client_config() {
        let def = Settings::default();
        assert!(!def.simplified_output);
        assert!(!def.to_client_config(1, 0, 0).simplified_output);

        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_SIMPLIFIED_OUTPUT, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.simplified_output, want, "simplified_output raw={raw}");
            assert_eq!(s.to_client_config(1, 0, 0).simplified_output, want);
            assert_eq!(s.affects_client_config(&def), want);
            assert_eq!(s.affects_w1_anything(&def), want);
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }
    }

    #[test]
    fn shift_enter_commit_only_parses_clamps_and_stays_out_of_client_config() {
        let def = Settings::default();
        assert!(!def.shift_enter_commit_only);

        let s_none = Settings::from_lookup(|_| None, std::iter::empty());
        assert!(!s_none.shift_enter_commit_only);
        assert!(!s_none.affects_client_config(&def));

        for (raw, want) in [(0u32, false), (1, true), (2, false), (u32::MAX, false)] {
            let mut m = HashMap::new();
            m.insert(VAL_SHIFT_ENTER_COMMIT_ONLY, raw);
            let s = Settings::from_lookup(|k| m.get(k).copied(), std::iter::empty());
            assert_eq!(s.shift_enter_commit_only, want, "shift_enter_commit_only raw={raw}");
            assert!(!s.affects_client_config(&def));
            assert!(!s.affects_w1_engine_setter(&def));
            assert!(!s.affects_w1_packs(&def));
        }
    }

    #[test]
    fn app_profiles_merge_names_that_differ_in_case_and_update_at_the_cap() {
        let row = |n: &str, v: u32| (n.to_owned(), v);
        let s = Settings::from_lookup(|_| None, [row("A.exe", 0), row("a.EXE", 1)]);
        assert_eq!(s.app_profiles, BTreeMap::from([("a.exe".to_owned(), 1)]));

        let mut rows: Vec<(String, u32)> = (0..APP_PROFILES_MAX).map(|i| (format!("app{i:03}.exe"), 0)).collect();
        rows.extend([row("APP000.exe", 1), row("new.exe", 1)]);
        let s = Settings::from_lookup(|_| None, rows);
        assert_eq!(s.app_profiles.len(), APP_PROFILES_MAX);
        assert_eq!(s.app_profiles.get("app000.exe"), Some(&1), "a name already there is updated");
        assert!(!s.app_profiles.contains_key("new.exe"), "a new one past the cap is not taken");
    }

    #[test]
    fn app_profile_names_with_a_nul_or_a_look_alike_are_refused() {
        for bad in ["a\0.exe", "a\u{FFFD}.exe", "\u{212A}.exe", "a.exe "] {
            assert_eq!(sanitize_app_profile_name(bad), None, "{bad:?}");
        }
        // Only `.` and `..` are special; three dots are a legal file name.
        assert_eq!(sanitize_app_profile_name("...").as_deref(), Some("..."));
    }

    /// Characters nobody sees in a file name do not stay in the display name.
    #[test]
    fn custom_name_drops_soft_hyphens_and_other_invisible_format_characters() {
        let hidden = ['\u{00AD}', '\u{180E}', '\u{206A}', '\u{206F}', '\u{FFF9}', '\u{FFFA}', '\u{FFFB}'];
        for c in hidden {
            assert_eq!(sanitize_shuangpin_custom_name(&format!("a{c}b.json")).as_deref(), Some("ab.json"), "U+{:04X}", c as u32);
            assert_eq!(sanitize_shuangpin_custom_name(&c.to_string()), None, "U+{:04X} alone", c as u32);
        }
        // Their neighbours are visible or none of ours.
        assert_eq!(sanitize_shuangpin_custom_name("®\u{180F}\u{FFFC}a").as_deref(), Some("®\u{180F}\u{FFFC}a"));
    }

    #[test]
    fn custom_name_is_cut_at_64_scalars_or_128_bytes_between_characters() {
        let kept = |s: &str| sanitize_shuangpin_custom_name(s).unwrap();
        let same = |s: String| assert_eq!(kept(&s), s);
        same("é".repeat(64)); // 128 bytes
        same("\u{1F600}".repeat(32)); // 128 bytes
        same(format!("{}\u{1F600}", "a".repeat(63))); // 64 scalars
        assert_eq!(kept(&"中".repeat(43)), "中".repeat(42)); // 129 bytes
        assert_eq!(kept(&"\u{1F600}".repeat(33)), "\u{1F600}".repeat(32));
        assert_eq!(kept(&"a".repeat(65)), "a".repeat(64));
    }

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// What the settings program and the host take out of the bytes of a `REG_SZ`.
    #[test]
    fn reg_sz_takes_whole_text_and_refuses_nuls_inside_and_odd_or_wrong_lengths() {
        let whole = |s: &[u16]| decode_reg_sz(s, s.len() * 2);
        assert_eq!(whole(&units("1.2.3")).as_deref(), Some("1.2.3"), "a missing NUL is no error");
        assert_eq!(whole(&units("1.2.3\0")).as_deref(), Some("1.2.3"));
        assert_eq!(whole(&units("1.2.3\0\0\0")).as_deref(), Some("1.2.3"));
        assert_eq!(whole(&units("\0")).as_deref(), Some(""));
        assert_eq!(whole(&units("a\0b\0")), None, "a NUL inside");
        assert_eq!(whole(&[0x61, 0xD800]), None, "a lone surrogate");
        // The value changed between the two reads: only the bytes the second one gave count, and they must fit.
        let old = units("1.2.3\0");
        assert_eq!(decode_reg_sz(&old, 6).as_deref(), Some("1.2"));
        for cb in [0usize, 5, 11, 13, 14, usize::MAX] {
            assert_eq!(decode_reg_sz(&old, cb), None, "{cb} bytes");
        }
    }

    /// `UpdateAutoCheck` is on when nothing was ever stored. Anything else that is not a readable DWORD is off: no connection the user may have switched off.
    #[test]
    fn auto_check_is_on_only_for_a_missing_value_or_a_nonzero_dword() {
        const NOT_FOUND: [u32; 2] = [2, 3];
        const OTHER: [u32; 6] = [5, 6, 234, 1018, 1630, u32::MAX];
        for rc in NOT_FOUND {
            assert!(update_auto_check(rc, 0), "error {rc}");
        }
        for rc in OTHER {
            assert!(!update_auto_check(rc, 0) && !update_auto_check(rc, 1), "error {rc}");
        }
        assert!(!update_auto_check(0, 0));
        assert!(update_auto_check(0, 1) && update_auto_check(0, u32::MAX));
    }

    use crate::tests::{Rng, Round};

    const NAMES: [&str; 22] = [
        "a", "B", "é", "中", "\u{1F600}", ".", "..", " ", "\u{3000}", "\\", "/", ":", "-", "_", "\0", "\u{85}", "\u{202E}", "\u{200B}", "\u{180E}", "\u{00AD}", "\u{FEFF}", "\u{E0041}",
    ];

    fn random_name(r: &mut Rng, max: usize) -> String {
        // Half of them of harmless characters only, so that long names get through.
        let n = if r.below(2) == 0 { 7 } else { NAMES.len() };
        (0..r.below(max)).map(|_| NAMES[r.below(n)]).collect()
    }

    /// Whatever the registry holds, the settings are in range and the DLL takes the `ClientConfig` made of them.
    #[test]
    fn any_registry_content_makes_a_config_the_client_takes() {
        const SEED: u64 = 0xC0AC_29B7_C97C_50DD;
        const VALUES: [u32; 9] = [0, 1, 2, 3, 4, 63, 64, 0x07FF_FFFF, 0x0800_0000];
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let mut full = 0;
        for i in 0..3_000 {
            at.1 = i;
            let values: Vec<Option<u32>> = (0..64).map(|_| match r.below(4) {
                0 => None,
                1 => Some(r.next() as u32),
                _ => Some(VALUES[r.below(VALUES.len())]),
            }).collect();
            // Every name gets a value of its own, the same each time it is asked for.
            let get = |k: &str| values[k.bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % values.len()];
            let rows = r.below(400);
            let profiles: Vec<(String, u32)> = (0..rows).map(|n| (if r.below(8) == 0 { random_name(&mut r, 150) } else { format!("App{n}.exe") }, r.below(3) as u32)).collect();
            let s = Settings::from_lookup(get, profiles);

            assert!(s.key_scheme <= 1 && s.layout <= 3 && matches!(s.punct_layout, 0 | 1 | 3) && s.space_behavior <= SPACE_BEHAVIOR_MAX && s.half_punct_mask <= HALF_PUNCT_ALL_MASK);
            assert!(s.profile_mode <= 2 && s.shuangpin_scheme <= SHUANGPIN_SCHEME_MAX && s.shift_side <= 2 && s.rerank_level <= 2 && s.fuzzy_flags <= FUZZY_ALL_MASK);
            assert!(s.candidate_size <= CANDIDATE_SIZE_MAX && s.asset_mode <= ASSET_MODE_MAX && s.app_profiles.len() <= APP_PROFILES_MAX);
            assert!(s.app_profiles.iter().all(|(n, v)| *v <= 1 && sanitize_app_profile_name(n).as_ref() == Some(n)));
            full += u32::from(s.app_profiles.len() > 200);

            let c = s.to_client_config(r.next(), r.next() as u8, r.next() as u8);
            let f = crate::encode_server(1, &crate::ServerMsg::Config(c)).expect("a config fits");
            assert!(matches!(crate::decode_server(&f), Some((1, crate::ServerMsg::Config(got))) if got == c), "the client takes the config");
        }
        assert!(full > 100, "{full} long lists");
    }

    /// Cleaning a clean name changes nothing, and a clean name is short and holds no path or control character.
    #[test]
    fn cleaned_names_stay_as_they_are() {
        const SEED: u64 = 0x3F84_D5B5_B547_0917;
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let (mut apps, mut names, mut cut) = (0, 0, 0);
        for i in 0..40_000 {
            at.1 = i;
            let raw = random_name(&mut r, 160);
            if let Some(n) = sanitize_shuangpin_custom_name(&raw) {
                assert_eq!(sanitize_shuangpin_custom_name(&n).as_ref(), Some(&n));
                assert!(n.chars().count() <= SHUANGPIN_NAME_MAX_CHARS && n.len() <= SHUANGPIN_NAME_MAX_BYTES);
                assert!(!n.contains(['\\', '/', ':']) && !n.chars().any(is_hidden_name_char));
                names += 1;
                cut += u32::from(raw.chars().count() > SHUANGPIN_NAME_MAX_CHARS);
            }
            let raw: String = (0..r.below(140)).map(|_| if r.below(300) == 0 { NAMES[r.below(NAMES.len())] } else { ["a", "Z", "0", ".", "_", "-"][r.below(6)] }).collect();
            if let Some(n) = sanitize_app_profile_name(&raw) {
                assert_eq!(sanitize_app_profile_name(&n).as_ref(), Some(&n));
                assert!(n.len() <= APP_PROFILE_NAME_MAX && !n.contains(['\\', '/', ':']) && !n.chars().any(char::is_control));
                apps += 1;
            }
        }
        assert!(apps > 10_000 && names > 10_000 && cut > 2_000, "{apps} apps, {names} names, {cut} of them cut");
    }

    #[test]
    fn update_check_interval_accepts_only_closed_presets_and_falls_back_to_daily() {
        assert_eq!(UPDATE_CHECK_INTERVAL_DEFAULT_SECS, 86_400);
        assert_eq!(UPDATE_CHECK_INTERVAL_PRESETS, [3_600, 21_600, 86_400, 259_200, 604_800, 2_592_000]);
        for secs in UPDATE_CHECK_INTERVAL_PRESETS {
            assert!(is_valid_update_check_interval(secs), "preset {secs} must be valid");
            assert_eq!(normalize_update_check_interval(Some(secs)), secs);
        }
        assert_eq!(normalize_update_check_interval(None), UPDATE_CHECK_INTERVAL_DEFAULT_SECS);
        for bad in [0, 1, 60, 3_599, 3_601, 21_599, 86_399, 86_401, 2_592_001, u32::MAX] {
            assert!(!is_valid_update_check_interval(bad), "non-preset {bad} must be rejected");
            assert_eq!(normalize_update_check_interval(Some(bad)), UPDATE_CHECK_INTERVAL_DEFAULT_SECS);
        }
    }
}
