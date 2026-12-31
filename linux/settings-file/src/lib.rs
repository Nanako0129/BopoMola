//! `settings.conf` (docs/spec/linux.md §4.1, §10; LINUX-C2S §2.3, LINUX-C7 §2.3.1, LINUX-C8): the one Rust implementation of
//! its path, its line rule, reading it and writing it, used by the engine (`bopomola-engine`) and the settings program
//! (`bopomola-settings`). `$XDG_CONFIG_HOME/bopomola/settings.conf` (`~/.config/...` when unset or not absolute), one
//! `Name=number` per line with the Windows value names; `#` starts a comment. Values are validated and clamped by the shared
//! `Settings::from_lookup`, except the Linux defaults (`KeyScheme` 0..=2 default 2, `PunctLayout` 0..=3 default 2, `ShiftToggle` default false).
//!
//! R2: nothing here prints, and no error carries a path or the file's content.

use shanjie_win_proto::settings::{self as ws, Settings, VAL_KEY_SCHEME, VAL_PUNCT_LAYOUT, VAL_SHIFT_TOGGLE};
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
pub mod clear;
#[cfg(unix)]
pub mod diag;
#[cfg(unix)]
pub mod import_io;
#[cfg(unix)]
pub mod inspect;
#[cfg(unix)]
pub(crate) mod ipc;
#[cfg(unix)]
pub mod reading_fill;
#[cfg(unix)]
pub mod shuangpin;
#[cfg(unix)]
pub mod status;
#[cfg(all(test, unix))]
pub(crate) mod test_support;
#[cfg(unix)]
pub mod user_words;
#[cfg(all(test, unix))]
#[path = "../../../windows/proto/src/freed.rs"]
mod freed;
#[cfg(unix)]
mod write;
#[cfg(unix)]
pub use write::{open_config_dir_ro, refuse_ids, running_as_root, write_keeping, write_keeping_with, write_reporting, write_with, WriteError};

/// The largest file read; a larger one is refused whole, never truncated (every value fits in a few hundred bytes).
pub const FILE_MAX: u64 = 64 * 1024;
/// A longer line is skipped.
pub const LINE_MAX: usize = 256;
/// The file's name under the `bopomola` folder.
pub const FILE_NAME: &str = "settings.conf";
/// The folder under `XDG_CONFIG_HOME`.
pub const DIR_NAME: &str = "bopomola";
/// Linux setting for `Shift + Enter` commit-only (docs/spec/keys-and-composition.md §7.1; default off).
pub use shanjie_win_proto::settings::VAL_SHIFT_ENTER_COMMIT_ONLY;

/// Linux-only settings parsed from `settings.conf` alongside `shanjie_win_proto::settings::Settings`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct LinuxExtras {
    pub shift_enter_commit_only: bool,
}

/// The Linux defaults of `KeyScheme` and `PunctLayout` (LINUX-C8): libchewing's habits, key scheme 2 with punctuation layout 2.
/// Also what an out-of-range value falls back to. `windows/proto` clamps `KeyScheme` to 1 and refuses `PunctLayout = 2`, so
/// they are set here after `Settings::from_lookup`, the way `shift_toggle` is below.
const DEFAULT_KEY_HABIT: u8 = 2;

/// The file's lines without their ends: split after each `\n`, then drop the `\n` and a `\r` right before it (`str::lines`).
/// The reader and the writer both split with this.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n').map(strip_end)
}

fn strip_end(seg: &str) -> &str {
    match seg.strip_suffix('\n') {
        Some(s) => s.strip_suffix('\r').unwrap_or(s),
        None => seg,
    }
}

/// The engine's rule for one line (without its end): `Some((name, value))` when the line counts, else `None`. Skipped: lines
/// longer than [`LINE_MAX`] bytes, blank lines, `#` comments, lines without `=`, values that are not a `u32` after trimming
/// (so a value followed by `# comment` skips the line); `+1` reads as 1 (Rust's `u32` parsing). The name is trimmed; whether
/// it is a known name is not checked here.
pub fn entry(line: &str) -> Option<(&str, u32)> {
    if line.len() > LINE_MAX {
        return None;
    }
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    let n = value.trim().parse::<u32>().ok()?;
    Some((name.trim(), n))
}

/// Settings and Linux-only extras from the file's text in one pass (unknown names ignored, a repeated name takes its last value,
/// out of range falls back to the default), with the Linux defaults (`KeyScheme` / `PunctLayout` 0..=2 default 2, `ShiftToggle`
/// default false, `ShiftEnterCommitOnly` default false) already applied.
pub fn parse_all(text: &str) -> (Settings, LinuxExtras) {
    let mut vals: HashMap<&str, u32> = HashMap::new();
    for (name, n) in lines(text).filter_map(entry) {
        vals.insert(name, n);
    }
    let mut s = Settings::from_lookup(|name: &str| vals.get(name).copied(), std::iter::empty());
    let clamp_max = |name: &str, max: u32| match vals.get(name) {
        Some(&v) if v <= max => v as u8,
        _ => DEFAULT_KEY_HABIT,
    };
    s.key_scheme = clamp_max(VAL_KEY_SCHEME, 2);
    s.punct_layout = clamp_max(VAL_PUNCT_LAYOUT, 3);
    // SYMBOL-MENU-1 §2.5: unset or out-of-range `SymbolMenu` defaults to `s.key_scheme == 2` (on for Chewing, off for Mac/MS);
    // explicit `0` or `1` always wins.
    s.symbol_menu = match vals.get(ws::VAL_SYMBOL_MENU) {
        Some(&0) => false,
        Some(&1) => true,
        _ => s.key_scheme == 2,
    };
    // `BacktickKey` decides when it is stored (docs/spec/keys-and-composition.md §4.1.5). Without it: `SymbolMenu` 1 is the symbol menu, unset follows the key
    // scheme, and an explicit 0 is `·` under key scheme 2, where following would open the menu the user turned off.
    s.backtick_key = s.backtick_key.or(Some(match vals.get(ws::VAL_SYMBOL_MENU) {
        Some(&1) => 3,
        Some(&0) if s.key_scheme == 2 => 1,
        _ => 0,
    }));
    // Linux default for `ShiftToggle` stays off (docs/spec/linux.md §4.1); missing or out-of-range falls back to false.
    s.shift_toggle = matches!(vals.get(VAL_SHIFT_TOGGLE), Some(&1));
    // Marking a word to add it does not follow the key scheme on Linux (docs/spec/linux.md §4.1): off unless it is turned on.
    s.user_word_marking = if vals.get(ws::VAL_USER_WORD_MARKING) == Some(&1) { 1 } else { 2 };
    // MEM-MODE-SWITCH-1: Linux has no load-mode switch and always loads memory first (docs/spec/linux.md §4.1); an `AssetMode`
    // left in the file reads as 0.
    s.asset_mode = 0;
    let extras = LinuxExtras {
        shift_enter_commit_only: matches!(vals.get(VAL_SHIFT_ENTER_COMMIT_ONLY), Some(&1)),
    };
    (s, extras)
}

/// Settings from the file's text, as the file says (unknown names ignored, a repeated name takes its last value, out of range
/// falls back to the default), with the Linux defaults (`KeyScheme` / `PunctLayout` 0..=2 default 2, `ShiftToggle` default false)
/// already applied. Both `bopomola-engine` and `bopomola-settings` use this directly.
pub fn parse(text: &str) -> Settings {
    parse_all(text).0
}

/// The names the settings file may carry and the largest value of each (`windows/proto/src/settings.rs`, `from_lookup`,
/// plus `KeyScheme` up to 2 and `PunctLayout` up to 3 on Linux per LINUX-C8 and #338). The writer takes nothing else. Bit masks: every value
/// up to the mask is valid.
const RANGES: &[(&str, u32)] = &[
    (ws::VAL_KEY_SCHEME, 2),
    (ws::VAL_LAYOUT, 3),
    (ws::VAL_PUNCT_LAYOUT, 3),
    (ws::VAL_CTRL_PUNCT, 1),
    (ws::VAL_SYMBOL_MENU, 1),
    (ws::VAL_SHIFT_PUNCT, ws::SHIFT_PUNCT_MAX as u32),
    (ws::VAL_CTRL_PUNCT_MODE, ws::CTRL_PUNCT_MODE_MAX as u32),
    (ws::VAL_BACKTICK_KEY, ws::BACKTICK_KEY_MAX as u32),
    (ws::VAL_SHIFT_LETTER, ws::SHIFT_LETTER_MAX as u32),
    (ws::VAL_SPACE_BEHAVIOR, ws::SPACE_BEHAVIOR_MAX as u32),
    (VAL_SHIFT_ENTER_COMMIT_ONLY, 1),
    (ws::VAL_USER_WORD_MARKING, ws::USER_WORD_MARKING_MAX as u32),
    (ws::VAL_HALF_PUNCT, 1),
    (ws::VAL_HALF_PUNCT_MASK, ws::HALF_PUNCT_ALL_MASK),
    (ws::VAL_PROFILE_MODE, 2),
    (ws::VAL_SHUANGPIN_SCHEME, 2),
    (ws::VAL_SHUANGPIN_CUSTOM_GEN, u32::MAX),
    (ws::VAL_CANDIDATE_FORWARD, 1),
    (ws::VAL_SELECTION_KEYS, ws::SELECTION_KEYS_MAX as u32),
    (ws::VAL_PREDICTION, 1),
    (ws::VAL_BROWSER_FIRST_SYLLABLE, 1),
    (ws::VAL_ABBREVIATION, 1),
    (ws::VAL_ENGLISH, 1),
    (ws::VAL_ENGLISH_REVERSAL_GUARD, 1),
    (ws::VAL_ENGLISH_KEY_ORDER, 1),
    (ws::VAL_ENGLISH_OVERWRITE, 1),
    (ws::VAL_ENGLISH_RAW_PREEDIT, 1),
    (ws::VAL_ENGLISH_LOWER_FIRST, 1),
    (ws::VAL_SHIFT_TOGGLE, 1),
    (ws::VAL_SHIFT_SIDE, 2),
    (ws::VAL_CJK_SPACING, 1),
    (ws::VAL_SIMPLIFIED_OUTPUT, 1),
    (ws::VAL_DEMOTE_SENSITIVE, 1),
    (ws::VAL_RERANK, 1),
    (ws::VAL_RERANK_LEVEL, 2),
    (ws::VAL_PACK_ACG, 1),
    (ws::VAL_PACK_QUOTES, 1),
    (ws::VAL_PACK_IT, 1),
    (ws::VAL_PACK_MEME, 1),
    (ws::VAL_PACK_BEAUTY, 1),
    (ws::VAL_PACK_MEDICAL, 1),
    (ws::VAL_PACK_LEGAL, 1),
    (ws::VAL_PACK_ASTRO, 1),
    (ws::VAL_PACK_ACGMEME, 1),
    (ws::VAL_FUZZY_FLAGS, ws::FUZZY_ALL_MASK),
    (ws::VAL_TONE3_SANDHI, 1),
    (ws::VAL_CANDIDATE_VERTICAL, 1),
    (ws::VAL_DIAG_LOG, 1),
];

/// Whether `name=value` is a setting the writer may write: a known name and a value in its range.
pub fn valid(name: &str, value: u32) -> bool {
    RANGES.iter().any(|&(n, max)| n == name && value <= max)
}

/// `text` with `changes` applied (LINUX-C7 §2.3 item 4): every line that counts for the engine ([`entry`]) and names a changed
/// setting becomes `Name=value` with its original line end; every other line stays byte for byte; a changed name not in the
/// file is added at the end, after a line end when the text does not end with one. A name given twice takes its last value.
/// The value in effect of a name that is not in `changes` never changes.
pub fn apply(text: &str, changes: &[(&str, u32)]) -> String {
    let value_of = |name: &str| changes.iter().rev().find(|(n, _)| *n == name).map(|&(_, v)| v);
    let mut out = String::with_capacity(text.len() + 32 * changes.len());
    let mut seen: Vec<&str> = Vec::new();
    for seg in text.split_inclusive('\n') {
        let line = strip_end(seg);
        match entry(line).and_then(|(name, _)| value_of(name).map(|v| (name, v))) {
            Some((name, v)) => {
                out.push_str(&format!("{name}={v}"));
                out.push_str(&seg[line.len()..]);
                if !seen.contains(&name) {
                    seen.push(name);
                }
            }
            None => out.push_str(seg),
        }
    }
    for (i, &(name, _)) in changes.iter().enumerate() {
        if seen.contains(&name) || changes[..i].iter().any(|(n, _)| *n == name) {
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            // A last line that does not count only because its lone `\r` puts it one byte over the limit would count once a `\n`
            // turned that `\r` into part of the line end. With `\r\n` the lone one stays in the line.
            let last = &out[out.rfind('\n').map_or(0, |i| i + 1)..];
            let wakes = entry(last).is_none() && last.strip_suffix('\r').is_some_and(|l| entry(l).is_some());
            out.push_str(if wakes { "\r\n" } else { "\n" });
        }
        out.push_str(&format!("{name}={}\n", value_of(name).unwrap_or_default()));
    }
    out
}

/// `$XDG_CONFIG_HOME/bopomola/settings.conf`, or `$HOME/.config/bopomola/settings.conf`; `None` when neither is usable.
pub fn path() -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .and_then(absolute)
        .or_else(|| std::env::var_os("HOME").and_then(absolute).map(|h| h.join(".config")))?;
    Some(base.join(DIR_NAME).join(FILE_NAME))
}

/// What identifies one version of the file: (device, inode, size, mtime ns, ctime ns).
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

#[cfg(unix)]
impl Stamp {
    pub fn of(md: &std::fs::Metadata) -> Stamp {
        use std::os::unix::fs::MetadataExt;
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        Stamp { dev: md.dev(), ino: md.ino(), size: md.size(), mtime_ns: ns(md.mtime(), md.mtime_nsec()), ctime_ns: ns(md.ctime(), md.ctime_nsec()) }
    }

    /// The path's own stamp, not following a symlink; `Ok(None)` only when it does not exist (`NotFound`). Any other error
    /// (e.g. `EACCES` on a parent folder) is `Err`: the file's state is unknown, not gone.
    pub fn at(p: &Path) -> std::io::Result<Option<Stamp>> {
        match std::fs::symlink_metadata(p) {
            Ok(m) => Ok(Some(Stamp::of(&m))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Why a file was not used. Carries no path or content (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Refused {
    /// Absent, a symlink (`O_NOFOLLOW`) or unreadable.
    Unreadable,
    /// Changed, replaced or deleted while it was read: another program is saving it.
    Changed,
    /// A system call failed for a reason that says nothing about the file and may pass (no free descriptor or memory, an I/O
    /// error): the same file is worth another try.
    Temporary,
    /// Not a regular file, not owned by the effective uid, or more than one link.
    NotOurs,
    /// Larger than [`FILE_MAX`].
    TooLarge,
    /// Not UTF-8, or holds a NUL byte.
    NotText,
}

#[cfg(unix)]
impl Refused {
    fn of_io(e: std::io::Error) -> Refused {
        match e.raw_os_error() {
            Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM | libc::ENOBUFS | libc::EIO | libc::EINTR | libc::EAGAIN | libc::ESTALE | libc::ETIMEDOUT) => Refused::Temporary,
            _ => Refused::Unreadable,
        }
    }
}

/// The settings file as whoever keeps settings of its own sees it. Refused is not the same as absent: the defaults are for an
/// absent file only, and with a refused one the settings in use stay (docs/spec/linux.md §4.1).
#[derive(Clone, PartialEq, Eq)]
pub enum FileState {
    /// No file, or no folder to look in.
    Absent,
    Valid(Settings, LinuxExtras),
    /// There is something, but it cannot be read now or breaks a rule of [`read_hardened`].
    Refused,
}

/// `read` again while the file is being saved by another program, for about 10 ms: ext4 shows the old file without a name for some milliseconds of
/// a rename over it, so reading again at once mostly meets the same.
#[cfg(unix)]
pub(crate) fn settled<T>(read: impl Fn() -> Result<T, Refused>) -> Result<T, Refused> {
    for _ in 0..10 {
        match read() {
            Err(Refused::Changed) => std::thread::sleep(std::time::Duration::from_millis(1)),
            r => return r,
        }
    }
    read()
}

/// Reads `p` (`None`: neither `XDG_CONFIG_HOME` nor `HOME` is usable) into a [`FileState`].
#[cfg(unix)]
pub fn file_state(p: Option<&Path>) -> FileState {
    match state_text(p) {
        Ok(Some(text)) => {
            let (s, extras) = parse_all(&text);
            FileState::Valid(s, extras)
        }
        Ok(None) => FileState::Absent,
        Err(_) => FileState::Refused,
    }
}

/// The text behind [`file_state`], for a program that keeps it ([`write_keeping`]): empty when there is no file, `None` when it is refused.
#[cfg(unix)]
pub fn file_text(p: Option<&Path>) -> Option<String> {
    state_text(p).ok().map(Option::unwrap_or_default)
}

/// `Ok(None)`: no file.
#[cfg(unix)]
fn state_text(p: Option<&Path>) -> Result<Option<String>, Refused> {
    let Some(p) = p else { return Ok(None) };
    match settled(|| read_hardened(p)) {
        Ok((text, _)) => Ok(Some(text)),
        Err(Refused::Unreadable) if matches!(Stamp::at(p), Ok(None)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Shown when the settings window meets a refused file: what is on the screen stays (no path, R2).
pub const REFUSED_MESSAGE: &str = "設定檔讀不到，或不合讀取規則，所以沒有套用。";
/// Shown after a change that had to replace a file whose content the reader refuses: only that change is in the new one.
pub const REPLACED_MESSAGE: &str = "原本的設定檔內容有問題，已改名為 settings.conf.invalid；其他設定回到預設值。";
/// Shown when a change needs the file's present value and the file is refused.
pub const REFUSED_NOT_SAVED_MESSAGE: &str = "設定檔讀不到，或不合讀取規則，沒有存檔。";

impl FileState {
    /// The settings to use, the defaults when there is no file; `None` when the file is refused.
    pub fn settings(self) -> Option<(Settings, LinuxExtras)> {
        match self {
            FileState::Absent => Some(parse_all("")),
            FileState::Valid(s, extras) => Some((s, extras)),
            FileState::Refused => None,
        }
    }
}

/// Reads the settings file (LINUX-C2S §2.3 item 1): `open(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`, then the checks of
/// [`read_open`]. Returns the text and the `fstat` stamp taken before the read (the caller compares it with the path's stamp).
#[cfg(unix)]
pub fn read_hardened(p: &Path) -> Result<(String, Stamp), Refused> {
    use std::os::unix::fs::OpenOptionsExt;
    // std adds O_CLOEXEC; O_NONBLOCK: a FIFO opens at once and is then refused as not a regular file.
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .map_err(Refused::of_io)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    read_open(&f, unsafe { libc::geteuid() })
}

/// The checks on an opened settings file, by descriptor: a regular file owned by `uid` with one link and at most [`FILE_MAX`]
/// bytes; UTF-8 without NUL; leading BOMs are dropped, all of them, so that a rewritten file reads the same as before. A file that changed during the read is `Changed`. The reader and
/// the writer both check with this.
#[cfg(unix)]
pub(crate) fn read_open(f: &std::fs::File, uid: u32) -> Result<(String, Stamp), Refused> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let md = f.metadata().map_err(Refused::of_io)?;
    if md.is_file() && md.nlink() == 0 {
        return Err(Refused::Changed);
    }
    if !md.is_file() || md.uid() != uid || md.nlink() != 1 {
        return Err(Refused::NotOurs);
    }
    if md.size() > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let before = Stamp::of(&md);
    let mut bytes = Vec::new();
    f.take(FILE_MAX + 1).read_to_end(&mut bytes).map_err(Refused::of_io)?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let after = f.metadata().map(|m| Stamp::of(&m)).map_err(Refused::of_io)?;
    if after != before {
        return Err(Refused::Changed);
    }
    let boms = bytes.chunks_exact(3).take_while(|c| *c == b"\xEF\xBB\xBF").count();
    bytes.drain(..3 * boms);
    if bytes.contains(&0) {
        return Err(Refused::NotText);
    }
    String::from_utf8(bytes).map(|s| (s, before)).map_err(|_| Refused::NotText)
}

#[cfg(test)]
mod tests {
    /// MEM-MODE-SWITCH-1: an `AssetMode` from an earlier build (speed first, or anything else) reads as memory first.
    #[test]
    fn an_old_speed_first_value_reads_as_memory_first() {
        for text in ["AssetMode=1\n", "AssetMode=0\n", "AssetMode=7\n", "KeyScheme=1\nAssetMode=1\n", ""] {
            assert_eq!(super::parse(text).asset_mode, 0, "{text:?}");
        }
        assert_eq!(super::parse("KeyScheme=1\nAssetMode=1\n").key_scheme, 1, "the other lines still apply");
    }

    use super::*;

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.candidate_forward, s.ctrl_punct, s.space_behavior), (2, 2, false, false, false, 0));
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nShiftToggle=1\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, true, false, false, 2));
        let s = parse("KeyScheme=7\nPunctLayout=9\nShiftToggle=5\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank_level, s.rerank), (2, 2, false, 1, true));
        // 0 to 2 (KeyScheme) and 0 to 3 (PunctLayout) are taken as written (the shared Windows clamp rejects 2).
        let s = parse("KeyScheme=2\nPunctLayout=1\nShiftToggle=0\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle), (2, 1, false));
        let s = parse("KeyScheme=0\nPunctLayout=2\nLayout=3\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.layout), (0, 2, 3));
        let s = parse("KeyScheme=0\nPunctLayout=3\nLayout=3\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.layout), (0, 3, 3));
        assert_eq!(parse("PunctLayout=4\n").punct_layout, 2);
        // The file's own value: the engine's overrides are the engine's.
        assert!(parse("Prediction=1\n").prediction);
        assert!(!parse("Prediction=0\n").prediction);
        // CandidateForward: 0 -> false, 1 -> true, >= 2 -> false.
        assert!(!parse("CandidateForward=0\n").candidate_forward);
        assert!(parse("CandidateForward=1\n").candidate_forward);
        assert!(!parse("CandidateForward=2\n").candidate_forward);
        assert_eq!(["", "SelectionKeys=0\n", "SelectionKeys=1\n", "SelectionKeys=2\n"].map(|t| parse(t).selection_keys), [0, 0, 1, 0]);
        // CtrlPunct: 0 -> false, 1 -> true, >= 2 -> false.
        assert!(!parse("CtrlPunct=0\n").ctrl_punct);
        assert!(parse("CtrlPunct=1\n").ctrl_punct);
        assert!(!parse("CtrlPunct=2\n").ctrl_punct);
        assert!(!parse("CtrlPunct=99\n").ctrl_punct);
        // SpaceBehavior: 0..=2 -> as written, >= 3 -> 0.
        assert_eq!(parse("SpaceBehavior=0\n").space_behavior, 0);
        assert_eq!(parse("SpaceBehavior=1\n").space_behavior, 1);
        assert_eq!(parse("SpaceBehavior=2\n").space_behavior, 2);
        assert_eq!(parse("SpaceBehavior=3\n").space_behavior, 0);
        assert_eq!(parse("SpaceBehavior=99\n").space_behavior, 0);
        // SimplifiedOutput: default false; 0 -> false, 1 -> true, >= 2 -> false.
        assert!(!parse("").simplified_output);
        assert!(!parse("SimplifiedOutput=0\n").simplified_output);
        assert!(parse("SimplifiedOutput=1\n").simplified_output);
        assert!(!parse("SimplifiedOutput=2\n").simplified_output);
        assert!(!parse("SimplifiedOutput=99\n").simplified_output);
        // ShiftEnterCommitOnly: default false; 0 -> false, 1 -> true, >= 2 -> false, last-wins, CRLF.
        assert!(!parse_all("").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=0\n").1.shift_enter_commit_only);
        assert!(parse_all("ShiftEnterCommitOnly=1\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=2\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=7\n").1.shift_enter_commit_only);
        assert!(!parse_all("ShiftEnterCommitOnly=1\nShiftEnterCommitOnly=0\n").1.shift_enter_commit_only);
        assert!(parse_all("ShiftEnterCommitOnly=0\nShiftEnterCommitOnly=1\n").1.shift_enter_commit_only);
        assert!(parse_all("ShiftEnterCommitOnly=1\r\n").1.shift_enter_commit_only);
        assert!(parse_all("KeyScheme=1\nShiftEnterCommitOnly=1\n").0 == parse("KeyScheme=1\nShiftEnterCommitOnly=1\n"));
    }

    #[test]
    fn the_line_rule() {
        assert_eq!(entry(" KeyScheme = 1 "), Some(("KeyScheme", 1)));
        assert_eq!(entry("KeyScheme=+1"), Some(("KeyScheme", 1)));
        assert_eq!(entry("Unknown=3"), Some(("Unknown", 3)), "known names are the caller's business");
        for skipped in ["", "  ", "# KeyScheme=1", "KeyScheme", "KeyScheme=x", "KeyScheme=1 # c", "=", "KeyScheme=-1"] {
            assert_eq!(entry(skipped), None, "{skipped:?}");
        }
        let exact = format!("KeyScheme=1{}", " ".repeat(LINE_MAX - "KeyScheme=1".len()));
        assert_eq!(entry(&exact), Some(("KeyScheme", 1)));
        assert_eq!(entry(&format!("{exact} ")), None);
        // Line ends: CRLF and LF dropped; a lone final \r stays (trimmed by entry); same as str::lines.
        for t in ["a\nb\r\nc", "a\r\n\r\nb\r", "", "\n", "x"] {
            assert_eq!(lines(t).collect::<Vec<_>>(), t.lines().collect::<Vec<_>>(), "{t:?}");
        }
    }

    #[test]
    fn valid_names_and_ranges() {
        // MEM-MODE-SWITCH-1: no load-mode switch on Linux, so the writer takes no `AssetMode`.
        assert!(!valid(ws::VAL_ASSET_MODE, 0) && !valid(ws::VAL_ASSET_MODE, 1));
        assert!(valid("KeyScheme", 0) && valid("KeyScheme", 1) && valid("KeyScheme", 2) && !valid("KeyScheme", 3));
        assert!(valid("PunctLayout", 0) && valid("PunctLayout", 1) && valid("PunctLayout", 2) && valid("PunctLayout", 3) && !valid("PunctLayout", 4));
        assert!(valid(ws::VAL_CTRL_PUNCT, 0) && valid(ws::VAL_CTRL_PUNCT, 1) && !valid(ws::VAL_CTRL_PUNCT, 2));
        assert!(
            valid(ws::VAL_SPACE_BEHAVIOR, 0)
                && valid(ws::VAL_SPACE_BEHAVIOR, 1)
                && valid(ws::VAL_SPACE_BEHAVIOR, 2)
                && !valid(ws::VAL_SPACE_BEHAVIOR, 3)
        );
        assert!(
            valid(VAL_SHIFT_ENTER_COMMIT_ONLY, 0)
                && valid(VAL_SHIFT_ENTER_COMMIT_ONLY, 1)
                && !valid(VAL_SHIFT_ENTER_COMMIT_ONLY, 2)
        );
        assert!(valid("ShiftToggle", 0) && valid("ShiftToggle", 1) && !valid("ShiftToggle", 2));
        assert!(valid(ws::VAL_CANDIDATE_FORWARD, 0) && valid(ws::VAL_CANDIDATE_FORWARD, 1) && !valid(ws::VAL_CANDIDATE_FORWARD, 2));
        assert!(valid(ws::VAL_SELECTION_KEYS, 0) && valid(ws::VAL_SELECTION_KEYS, 1) && !valid(ws::VAL_SELECTION_KEYS, 2));
        assert!(valid("Layout", 3) && !valid("Layout", 4));
        assert!(valid(ws::VAL_PACK_MEDICAL, 0) && valid(ws::VAL_PACK_MEDICAL, 1) && !valid(ws::VAL_PACK_MEDICAL, 2));
        assert!(valid(ws::VAL_PACK_LEGAL, 0) && valid(ws::VAL_PACK_LEGAL, 1) && !valid(ws::VAL_PACK_LEGAL, 2));
        assert!(valid(ws::VAL_PACK_ASTRO, 0) && valid(ws::VAL_PACK_ASTRO, 1) && !valid(ws::VAL_PACK_ASTRO, 2));
        assert!(valid(ws::VAL_PACK_ACGMEME, 0) && valid(ws::VAL_PACK_ACGMEME, 1) && !valid(ws::VAL_PACK_ACGMEME, 2));
        assert!(valid(ws::VAL_ENGLISH_RAW_PREEDIT, 0) && valid(ws::VAL_ENGLISH_RAW_PREEDIT, 1) && !valid(ws::VAL_ENGLISH_RAW_PREEDIT, 2));
        assert!(valid(ws::VAL_ENGLISH_LOWER_FIRST, 0) && valid(ws::VAL_ENGLISH_LOWER_FIRST, 1) && !valid(ws::VAL_ENGLISH_LOWER_FIRST, 2));
        assert!(valid(ws::VAL_SIMPLIFIED_OUTPUT, 0) && valid(ws::VAL_SIMPLIFIED_OUTPUT, 1) && !valid(ws::VAL_SIMPLIFIED_OUTPUT, 2));
        assert!(valid(ws::VAL_SHUANGPIN_SCHEME, 0) && valid(ws::VAL_SHUANGPIN_SCHEME, 1) && valid(ws::VAL_SHUANGPIN_SCHEME, 2) && !valid(ws::VAL_SHUANGPIN_SCHEME, 3));
        assert!(valid(ws::VAL_SHUANGPIN_CUSTOM_GEN, 0) && valid(ws::VAL_SHUANGPIN_CUSTOM_GEN, 1) && valid(ws::VAL_SHUANGPIN_CUSTOM_GEN, u32::MAX));
        assert!(valid("FuzzyFlags", 63) && !valid("FuzzyFlags", 64));
        assert!(valid("HalfPunctMask", ws::HALF_PUNCT_ALL_MASK) && !valid("HalfPunctMask", ws::HALF_PUNCT_ALL_MASK + 1));
        for bad in ["", "keyscheme", "Bogus", "KeyScheme\n", "Key\nScheme", "KeyScheme=1", "UpdateAutoCheck"] {
            assert!(!valid(bad, 0), "{bad:?}");
        }
        // Every name the shared parser reads is writable, and nothing else.
        let probe = |name: &str| {
            let on = parse_all(&format!("{name}=0\n"));
            let off = parse_all(&format!("{name}=1\n"));
            on != off || parse_all("") != on
        };
        for &(n, _) in RANGES {
            assert!(probe(n), "{n} is not read by parse_all");
        }
    }

    #[test]
    fn apply_keeps_hand_written_lines() {
        // Every counting line of the name changes (the engine takes the last); invalid and other lines stay.
        let t = "KeyScheme=0\n# KeyScheme=0\nKeyScheme = 0\nbad line\nKeyScheme=x\nRerank=1\r\n";
        let out = apply(t, &[("KeyScheme", 1)]);
        assert_eq!(out, "KeyScheme=1\n# KeyScheme=0\nKeyScheme=1\nbad line\nKeyScheme=x\nRerank=1\r\n");
        assert_eq!(parse(&out).key_scheme, 1);
        // CRLF kept on a changed line.
        assert_eq!(apply("Rerank=1\r\n", &[("Rerank", 0)]), "Rerank=0\r\n");
        // New names at the end; a missing final newline first; given twice, the last value, added once.
        assert_eq!(apply("Rerank=0", &[("KeyScheme", 1)]), "Rerank=0\nKeyScheme=1\n");
        assert_eq!(apply("", &[("KeyScheme", 0), ("KeyScheme", 1)]), "KeyScheme=1\n");
        assert_eq!(apply("a\n", &[]), "a\n");
        // A line over the line limit does not count, so it is kept and the name is added.
        let long = format!("KeyScheme=0{}\n", " ".repeat(LINE_MAX));
        assert_eq!(apply(&long, &[("KeyScheme", 1)]), format!("{long}KeyScheme=1\n"));
        // ShiftEnterCommitOnly preserves hand-written comments/lines and CRLF.
        let se = "# note\nShiftEnterCommitOnly=0\r\nKeyScheme=2\n";
        let se_out = apply(se, &[(VAL_SHIFT_ENTER_COMMIT_ONLY, 1)]);
        assert_eq!(se_out, "# note\nShiftEnterCommitOnly=1\r\nKeyScheme=2\n");
        assert!(parse_all(&se_out).1.shift_enter_commit_only);
        assert_eq!(apply("# note\nKeyScheme=2", &[(VAL_SHIFT_ENTER_COMMIT_ONLY, 1)]), "# note\nKeyScheme=2\nShiftEnterCommitOnly=1\n");
    }

    /// docs/spec/keys-and-composition.md §4.1.5: for every key scheme and stored `SymbolMenu`, the core gets what it got before `BacktickKey`; a stored
    /// `BacktickKey` decides alone.
    #[test]
    fn the_backtick_reads_the_older_symbol_menu_and_comes_before_it() {
        for scheme in 0..3u8 {
            for menu in ["", "SymbolMenu=0\n", "SymbolMenu=1\n", "SymbolMenu=7\n"] {
                let text = format!("KeyScheme={scheme}\n{menu}");
                let s = parse(&text);
                assert_eq!(s.symbol_menu_on(), s.symbol_menu, "{text:?}: the menu is on when it was");
                // With the menu off, 0 and 1 are the same backtick under key schemes 0 and 2; under 1 the leader must stay.
                assert!(s.backtick_key_code() == 0 || scheme == 2, "{text:?}");
                for (key, on, code) in [(0, scheme == 2, 0), (1, false, 1), (2, false, 2), (3, true, 0)] {
                    let s = parse(&format!("{text}BacktickKey={key}\n"));
                    assert_eq!((s.backtick_choice(), s.symbol_menu_on(), s.backtick_key_code()), (key, on, code), "{text:?} {key}");
                }
                assert_eq!(parse(&format!("{text}BacktickKey=4\n")).backtick_choice(), s.backtick_choice(), "{text:?}: out of range is no value");
            }
            // Turned off under key scheme 2, then another scheme: the older versions gave that scheme's own backtick.
            assert_eq!(parse(&format!("KeyScheme={scheme}\nSymbolMenu=0\n")).backtick_choice(), u8::from(scheme == 2));
        }
        let s = parse("CtrlPunct=0\nShiftPunct=1\nCtrlPunctMode=2\nShiftLetter=2\n");
        assert_eq!((s.ctrl_punct_choice(), s.shift_punct, s.shift_letter), (2, 1, 2));
        assert_eq!((parse("CtrlPunct=0\n").ctrl_punct_choice(), parse("CtrlPunct=1\n").ctrl_punct_choice()), (0, 1));
    }

    /// Off under every key habit until it is turned on: the one that has it on in Windows is no reason here.
    #[test]
    fn marking_a_word_does_not_follow_the_key_scheme() {
        for habit in ["", "KeyScheme=0\n", "KeyScheme=1\n", "KeyScheme=2\n"] {
            for (line, want) in [("", 2), ("UserWordMarking=0\n", 2), ("UserWordMarking=1\n", 1), ("UserWordMarking=2\n", 2), ("UserWordMarking=3\n", 2)] {
                let s = parse(&format!("{habit}{line}"));
                assert!(s.user_word_marking == want && s.user_word_marking_on() == (want == 1), "{habit:?} {line:?}");
            }
        }
        assert!((0..=2).all(|v| valid(ws::VAL_USER_WORD_MARKING, v)) && !valid(ws::VAL_USER_WORD_MARKING, 3));
        let on = apply("KeyScheme=1\n", &[(ws::VAL_USER_WORD_MARKING, 1)]);
        assert!(on == "KeyScheme=1\nUserWordMarking=1\n" && parse(&on).user_word_marking_on());
        assert!(!parse(&apply(&on, &[(ws::VAL_USER_WORD_MARKING, 2)])).user_word_marking_on());
    }

    #[test]
    fn symbol_menu_defaults_overrides_and_range_validation() {
        // Unset follows KeyScheme == 2 (true on scheme 2, false on schemes 0 and 1).
        assert!(parse("").symbol_menu);
        assert!(parse("KeyScheme=2\n").symbol_menu);
        assert!(!parse("KeyScheme=0\n").symbol_menu);
        assert!(!parse("KeyScheme=1\n").symbol_menu);
        // Explicit 0/1 override every scheme.
        assert!(!parse("KeyScheme=2\nSymbolMenu=0\n").symbol_menu);
        assert!(parse("KeyScheme=0\nSymbolMenu=1\n").symbol_menu);
        assert!(parse("KeyScheme=1\nSymbolMenu=1\n").symbol_menu);
        // Out-of-range values fall back to KeyScheme == 2.
        assert!(parse("KeyScheme=2\nSymbolMenu=2\n").symbol_menu);
        assert!(!parse("KeyScheme=0\nSymbolMenu=2\n").symbol_menu);
        assert!(!parse("KeyScheme=1\nSymbolMenu=99\n").symbol_menu);
        // Writer allowlist accepts 0..=1 and rejects >= 2.
        assert!(valid(ws::VAL_SYMBOL_MENU, 0));
        assert!(valid(ws::VAL_SYMBOL_MENU, 1));
        assert!(!valid(ws::VAL_SYMBOL_MENU, 2));
    }

    #[cfg(unix)]
    mod hardened {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn tmp() -> PathBuf {
            let d = std::env::temp_dir().join(format!("bopomola-sf-read-{}-{:?}", std::process::id(), std::thread::current().id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir(&d).unwrap();
            d
        }

        #[test]
        fn reads_a_plain_file_and_drops_the_bom() {
            let d = tmp();
            let f = d.join("settings.conf");
            std::fs::write(&f, b"\xEF\xBB\xBFKeyScheme=1\n").unwrap();
            let (text, _) = read_hardened(&f).unwrap();
            assert_eq!(parse(&text).key_scheme, 1);
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn refuses_what_it_must() {
            let d = tmp();
            let f = d.join("settings.conf");
            // Too large: refused whole, not truncated.
            std::fs::write(&f, vec![b'#'; FILE_MAX as usize + 1]).unwrap();
            assert_eq!(read_hardened(&f).err(), Some(Refused::TooLarge));
            std::fs::write(&f, vec![b'#'; FILE_MAX as usize]).unwrap();
            assert!(read_hardened(&f).is_ok());
            // NUL and invalid UTF-8.
            std::fs::write(&f, b"KeyScheme=1\n\0").unwrap();
            assert_eq!(read_hardened(&f).err(), Some(Refused::NotText));
            std::fs::write(&f, b"KeyScheme=1\n\xFF").unwrap();
            assert_eq!(read_hardened(&f).err(), Some(Refused::NotText));
            // A symlink is not followed.
            std::fs::write(&f, b"KeyScheme=1\n").unwrap();
            let link = d.join("link.conf");
            std::os::unix::fs::symlink(&f, &link).unwrap();
            assert_eq!(read_hardened(&link).err(), Some(Refused::Unreadable));
            // A second hard link is refused.
            let hard = d.join("hard.conf");
            std::fs::hard_link(&f, &hard).unwrap();
            assert_eq!(read_hardened(&f).err(), Some(Refused::NotOurs));
            std::fs::remove_file(&hard).unwrap();
            assert!(read_hardened(&f).is_ok());
            // A directory, and a missing file.
            assert_eq!(read_hardened(&d).err(), Some(Refused::NotOurs));
            assert_eq!(read_hardened(&d.join("none")).err(), Some(Refused::Unreadable));
            // Permissions alone do not matter (the user's own file).
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_hardened(&f).is_ok());
            // A FIFO opens at once (O_NONBLOCK) and is refused.
            let fifo = d.join("fifo.conf");
            let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert_eq!(read_hardened(&fifo).err(), Some(Refused::NotOurs));
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}

#[cfg(all(test, unix))]
mod hostile_tests {
    use super::*;
    use crate::test_support::{euid, hex, mkfifo, random_changes, random_text, scratch, Rng};
    use std::os::unix::fs::PermissionsExt;

    /// The value each name has for the engine: the last line that counts.
    fn effective(text: &str) -> std::collections::BTreeMap<String, u32> {
        lines(text).filter_map(entry).map(|(n, v)| (n.to_string(), v)).collect()
    }

    /// Writes `bytes` as the settings file of a fresh `XDG_CONFIG_HOME`; returns that folder and the file.
    fn with_conf(tag: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
        let x = scratch(tag);
        std::fs::create_dir(x.join(DIR_NAME)).unwrap();
        let f = x.join(DIR_NAME).join(FILE_NAME);
        std::fs::write(&f, bytes).unwrap();
        (x, f)
    }

    #[test]
    fn numbers_are_plain_decimal_u32_only() {
        for (line, want) in [
            ("K=007", ("K", 7)),
            ("K=4294967295", ("K", u32::MAX)),
            ("K=+0", ("K", 0)),
            ("\u{3000}K\u{A0}=\t1\u{3000}", ("K", 1)),
            ("\u{FEFF}K=1", ("\u{FEFF}K", 1)),
        ] {
            assert_eq!(entry(line), Some(want), "{line:?}");
        }
        for line in ["K=4294967296", "K=-0", "K=+", "K=++1", "K=1_0", "K=1.0", "K=0x1", "K=１", "K=1 2", "K==1", "a=b=1"] {
            assert_eq!(entry(line), None, "{line:?}");
        }
    }

    #[test]
    fn out_of_range_values_read_as_the_default_and_the_mask_keeps_its_known_bits() {
        for &(name, max) in RANGES.iter().filter(|(n, _)| *n != ws::VAL_SHUANGPIN_CUSTOM_GEN) {
            for v in [max + 1, max + 256, u32::MAX] {
                let mut want = parse_all("");
                if name == ws::VAL_HALF_PUNCT_MASK {
                    want.0.half_punct_mask = v & ws::HALF_PUNCT_ALL_MASK;
                }
                assert!(parse_all(&format!("{name}={v}\n")) == want, "{name}={v}");
            }
        }
        // A number over u32 does not count, so the line before it stays in effect; one that is only out of range does.
        assert_eq!(parse("KeyScheme=0\nKeyScheme=4294967296\n").key_scheme, 0);
        assert_eq!(parse("KeyScheme=0\nKeyScheme=7\n").key_scheme, 2);
    }

    #[test]
    fn only_a_newline_ends_a_line() {
        for sep in ["\r", "\u{2028}", "\u{85}", "\x0B"] {
            let text = format!("KeyScheme=1{sep}Rerank=0{sep}");
            assert!(parse_all(&text) == parse_all(""), "{sep:?}");
        }
    }

    #[test]
    fn a_new_name_goes_after_crlf_text_and_an_overflowing_line_stays() {
        assert_eq!(apply("A=1\r\n", &[("KeyScheme", 1)]), "A=1\r\nKeyScheme=1\n");
        assert_eq!(apply("KeyScheme=4294967296\n", &[("KeyScheme", 1)]), "KeyScheme=4294967296\nKeyScheme=1\n");
    }

    #[test]
    fn changing_one_name_does_not_bring_another_line_into_effect() {
        // Two BOMs: the reader and the writer must agree on what the first line is.
        let (x, f) = with_conf("bom2", b"\xEF\xBB\xBF\xEF\xBB\xBFKeyScheme=0\n");
        let before = parse(&read_hardened(&f).unwrap().0).key_scheme;
        write_with(Some(x.as_os_str()), None, euid(), &[("Rerank", 0)]).unwrap();
        let after = parse(&read_hardened(&f).unwrap().0);
        assert_eq!((after.key_scheme, after.rerank), (before, false));
        std::fs::remove_dir_all(&x).unwrap();

        // A last line one byte too long because of a lone carriage return: a newline after it would make it count.
        let line = format!("KeyScheme=0{}\r", " ".repeat(LINE_MAX - "KeyScheme=0".len()));
        assert_eq!(line.len(), LINE_MAX + 1);
        let out = apply(&line, &[("Rerank", 0)]);
        assert!(out.starts_with(&line), "the line keeps its bytes");
        assert_eq!((parse(&line).key_scheme, parse(&out).key_scheme, parse(&out).rerank), (2, 2, false));
        // The line is still over the limit, so the writer refuses the file like any other with such a line.
        let (x, f) = with_conf("cr257", line.as_bytes());
        assert_eq!(write_with(Some(x.as_os_str()), None, euid(), &[("Rerank", 0)]), Err(WriteError::TooLarge));
        assert_eq!(std::fs::read(&f).unwrap(), line.as_bytes());
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn random_edits_change_only_the_names_given() {
        const SEED: u64 = 0x5E77_1465;
        let mut rng = Rng(SEED);
        let (mut replaced, mut added, mut long, mut lone_cr) = (0, 0, 0, 0);
        for round in 0..50_000 {
            let text = random_text(&mut rng);
            let changes = random_changes(&mut rng);
            let at = || format!("seed {SEED:#x} round {round} changes {changes:?} text {}", hex(text.as_bytes()));
            assert_eq!(apply(&text, &[]), text, "{}", at());
            let out = apply(&text, &changes);
            let (before, after) = (effective(&text), effective(&out));
            let last = |name: &str| changes.iter().rev().find(|(n, _)| *n == name).map(|&(_, v)| v);
            for (name, v) in &after {
                assert_eq!(Some(*v), last(name).or(before.get(name).copied()), "{name} {}", at());
            }
            for name in before.keys().map(String::as_str).chain(changes.iter().map(|&(n, _)| n)) {
                assert!(after.contains_key(name), "{name} {}", at());
            }
            assert_eq!(apply(&out, &changes), out, "twice is once: {}", at());
            // Every line that was not changed is still there, in order, byte for byte (the last one may have got a line end).
            let mut rest = out.split_inclusive('\n');
            for seg in text.split_inclusive('\n') {
                if entry(strip_end(seg)).is_some_and(|(n, _)| last(n).is_some()) {
                    replaced += 1;
                    continue;
                }
                let kept = |o: &str| o == seg || (!seg.ends_with('\n') && matches!(o.strip_prefix(seg), Some("\n" | "\r\n")));
                assert!(rest.any(kept), "line lost: {}", at());
            }
            added += changes.iter().filter(|(n, _)| !before.contains_key(*n)).count();
            long += usize::from(lines(&text).any(|l| l.len() > LINE_MAX));
            lone_cr += usize::from(text.ends_with('\r') && !changes.is_empty());
        }
        assert!(replaced > 5_000 && added > 5_000 && long > 5_000 && lone_cr > 3_000, "{replaced} {added} {long} {lone_cr}");
    }

    #[test]
    fn devices_sockets_and_unreadable_files_are_refused() {
        assert_eq!(read_hardened(Path::new("/dev/null")).err(), Some(Refused::NotOurs));
        let (x, f) = with_conf("types", b"KeyScheme=1\n");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o200)).unwrap();
        if euid() != 0 {
            assert_eq!(read_hardened(&f).err(), Some(Refused::Unreadable));
        }
        let s = x.join("s.sock");
        let _l = std::os::unix::net::UnixListener::bind(&s).unwrap();
        assert_eq!(read_hardened(&s).err(), Some(Refused::Unreadable));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_linked_folder_is_read_but_not_written_through() {
        let x = scratch("dirlink");
        let real = x.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join(FILE_NAME), b"KeyScheme=1\n").unwrap();
        std::os::unix::fs::symlink(&real, x.join(DIR_NAME)).unwrap();
        let (text, _) = read_hardened(&x.join(DIR_NAME).join(FILE_NAME)).unwrap();
        assert_eq!(text, "KeyScheme=1\n");
        assert_eq!(write_with(Some(x.as_os_str()), None, euid(), &[("KeyScheme", 0)]), Err(WriteError::UnsafeFolder));
        assert_eq!(std::fs::read(real.join(FILE_NAME)).unwrap(), b"KeyScheme=1\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn byte_order_marks_and_other_encodings() {
        let bom = b"\xEF\xBB\xBF";
        let (x, f) = with_conf("enc", bom);
        assert_eq!(read_hardened(&f).unwrap().0, "");
        let full = [&bom[..], &vec![b'#'; FILE_MAX as usize - bom.len()]].concat();
        std::fs::write(&f, &full).unwrap();
        assert_eq!(read_hardened(&f).unwrap().0.len(), FILE_MAX as usize - bom.len());
        let utf16: Vec<u8> = "\u{FEFF}KeyScheme=1\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for bad in [b"KeyScheme=1\xC0\x80\n".as_slice(), b"\xED\xA0\x80\n", &utf16, &utf16[2..]] {
            std::fs::write(&f, bad).unwrap();
            assert_eq!(read_hardened(&f).err(), Some(Refused::NotText), "{}", hex(bad));
        }
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_file_replaced_after_it_was_opened_has_changed() {
        let (x, f) = with_conf("replaced", b"KeyScheme=1\n");
        let open = std::fs::File::open(&f).unwrap();
        std::fs::write(x.join("next"), b"KeyScheme=0\n").unwrap();
        std::fs::rename(x.join("next"), &f).unwrap();
        assert_eq!(read_open(&open, euid()).err(), Some(Refused::Changed));
        assert_eq!(read_hardened(&f).unwrap().0, "KeyScheme=0\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_read_waits_for_a_save_to_end_but_not_for_ever() {
        let tries = std::cell::Cell::new(0);
        let read = |ends_at: u32, then: Result<u8, Refused>| {
            tries.set(0);
            settled(|| {
                tries.set(tries.get() + 1);
                if tries.get() < ends_at { Err(Refused::Changed) } else { then }
            })
        };
        assert!(read(4, Ok(7)) == Ok(7) && tries.get() == 4);
        assert!(read(1, Err(Refused::Unreadable)) == Err(Refused::Unreadable) && tries.get() == 1, "only a change is waited for");
        assert!(read(u32::MAX, Ok(7)) == Err(Refused::Changed) && tries.get() == 11);
    }

    #[test]
    fn a_write_replaces_a_file_only_for_its_content() {
        let (x, f) = with_conf("replaces", b"KeyScheme=1\n");
        let told = |v| write::write_reporting_with(Some(x.as_os_str()), None, euid(), &[("Prediction", v)]);
        assert_eq!(told(1), Ok(false));
        std::fs::write(&f, b"KeyScheme=0\nRerank=0\n\0").unwrap();
        assert_eq!(told(0), Ok(true));
        assert_eq!(read_hardened(&f).unwrap().0, "Prediction=0\n", "only the change is in it");
        std::fs::hard_link(&f, x.join("hard")).unwrap();
        assert_eq!(told(1), Err(WriteError::NotOurs), "refused, but not replaced");
        std::fs::remove_file(&f).unwrap();
        assert_eq!(told(0), Ok(false), "no file");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_refused_file_is_not_an_absent_one() {
        let (x, f) = with_conf("state", b"KeyScheme=0\nShiftEnterCommitOnly=1\n");
        let state = || file_state(Some(&f));
        assert!(state() == FileState::Valid(parse("KeyScheme=0\nShiftEnterCommitOnly=1\n"), LinuxExtras { shift_enter_commit_only: true }));
        assert_eq!(state().settings().unwrap().0.key_scheme, 0);
        // A second hard link, content that is not text, a symlink, a folder: refused, so there are no settings to show or change.
        std::fs::hard_link(&f, x.join("hard")).unwrap();
        assert!(state() == FileState::Refused && state().settings().is_none());
        std::fs::remove_file(x.join("hard")).unwrap();
        std::fs::write(&f, b"KeyScheme=0\n\0").unwrap();
        assert!(state() == FileState::Refused);
        std::fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink(x.join("gone"), &f).unwrap();
        assert!(state() == FileState::Refused);
        std::fs::remove_file(&f).unwrap();
        std::fs::create_dir(&f).unwrap();
        assert!(state() == FileState::Refused);
        std::fs::remove_dir(&f).unwrap();
        // No file, no folder, no usable base: the defaults.
        assert!(state() == FileState::Absent && state().settings() == Some(parse_all("")));
        assert!(file_state(Some(&x.join("none").join(FILE_NAME))) == FileState::Absent);
        assert!(file_state(None) == FileState::Absent);
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_file_replaced_during_reads_is_never_mixed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let a = format!("KeyScheme=0\n{}", "# a\n".repeat(3_000));
        let b = format!("KeyScheme=1\n{}", "# b\n".repeat(5_000));
        let (x, f) = with_conf("swap", a.as_bytes());
        let stop = AtomicBool::new(false);
        let (mut reads, mut seen) = (0, [0usize; 2]);
        std::thread::scope(|s| {
            s.spawn(|| {
                let tmp = x.join("next");
                for i in 0usize.. {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::fs::write(&tmp, if i % 2 == 0 { &b } else { &a }).unwrap();
                    std::fs::rename(&tmp, &f).unwrap();
                }
            });
            for _ in 0..2_000 {
                // A read that meets the swap is refused; one that succeeds is one whole version.
                if let Ok((text, _)) = read_hardened(&f) {
                    reads += 1;
                    match text {
                        t if t == a => seen[0] += 1,
                        t if t == b => seen[1] += 1,
                        t => {
                            stop.store(true, Ordering::Relaxed);
                            panic!("mixed read of {} bytes", t.len());
                        }
                    }
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
        assert!(reads > 200 && seen[0] > 0 && seen[1] > 0, "{reads} {seen:?}");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn permission_bits_of_the_file_do_not_matter() {
        let (x, f) = with_conf("modes", b"KeyScheme=1\n");
        for mode in [0o400, 0o666, 0o1644, 0o4644] {
            // Some systems refuse the sticky bit on a file to a normal user.
            if std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).is_ok() {
                assert!(read_hardened(&f).is_ok(), "{mode:o}");
            }
        }
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_stamp_tells_unknown_from_absent() {
        let (x, f) = with_conf("stamp", b"");
        assert!(Stamp::at(&f.join("below-a-file")).is_err());
        assert_eq!(Stamp::at(&x.join("none")).unwrap(), None);
        let link = x.join("dangling");
        std::os::unix::fs::symlink(x.join("none"), &link).unwrap();
        assert!(Stamp::at(&link).unwrap().is_some());
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn random_files_never_panic_the_reader() {
        const SEED: u64 = 0xF11E;
        let mut rng = Rng(SEED);
        let (x, f) = with_conf("random", b"");
        let (mut accepted, mut refused) = (0, 0);
        for round in 0..1_000 {
            let bytes = match rng.below(4) {
                0 => {
                    let n = rng.below(70_000);
                    rng.bytes(n)
                }
                1 => {
                    // A text near the size limit, sometimes over it.
                    let n = 65_000 + rng.below(1_100);
                    vec![b'#'; n]
                }
                _ => {
                    let mut t = random_text(&mut rng).into_bytes();
                    if !t.is_empty() && rng.below(3) == 0 {
                        let i = rng.below(t.len());
                        t[i] = rng.next() as u8;
                    }
                    t
                }
            };
            std::fs::write(&f, &bytes).unwrap();
            match read_hardened(&f) {
                Ok((text, _)) => {
                    accepted += 1;
                    assert!(!text.contains('\0') && bytes.len() as u64 <= FILE_MAX && bytes.ends_with(text.as_bytes()), "seed {SEED:#x} round {round}");
                    let _ = parse_all(&text);
                }
                Err(_) => refused += 1,
            }
        }
        assert!(accepted > 300 && refused > 200, "{accepted} {refused}");
        // A FIFO in the same place still returns at once.
        std::fs::remove_file(&f).unwrap();
        mkfifo(&f);
        assert_eq!(read_hardened(&f).err(), Some(Refused::NotOurs));
        std::fs::remove_dir_all(&x).unwrap();
    }
}
