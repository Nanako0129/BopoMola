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
pub(crate) mod ipc;
#[cfg(unix)]
pub mod shuangpin;
#[cfg(unix)]
pub mod status;
#[cfg(unix)]
mod write;
#[cfg(unix)]
pub use write::{open_config_dir_ro, refuse_ids, running_as_root, write, write_with, WriteError};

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
/// file is added at the end, after a `\n` when the text does not end with one. A name given twice takes its last value.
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
            out.push('\n');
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
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Absent, a symlink (`O_NOFOLLOW`), unreadable, or changed while it was read.
    Unreadable,
    /// Not a regular file, not owned by the effective uid, or more than one link.
    NotOurs,
    /// Larger than [`FILE_MAX`].
    TooLarge,
    /// Not UTF-8, or holds a NUL byte.
    NotText,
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
        .map_err(|_| Refused::Unreadable)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    read_open(&f, unsafe { libc::geteuid() })
}

/// The checks on an opened settings file, by descriptor: a regular file owned by `uid` with one link and at most [`FILE_MAX`]
/// bytes; UTF-8 without NUL; a leading BOM is dropped. A file that changed during the read is `Unreadable`. The reader and
/// the writer both check with this.
#[cfg(unix)]
pub(crate) fn read_open(f: &std::fs::File, uid: u32) -> Result<(String, Stamp), Refused> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let md = f.metadata().map_err(|_| Refused::Unreadable)?;
    if !md.is_file() || md.uid() != uid || md.nlink() != 1 {
        return Err(Refused::NotOurs);
    }
    if md.size() > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let before = Stamp::of(&md);
    let mut bytes = Vec::new();
    f.take(FILE_MAX + 1).read_to_end(&mut bytes).map_err(|_| Refused::Unreadable)?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let after = f.metadata().map(|m| Stamp::of(&m)).map_err(|_| Refused::Unreadable)?;
    if after != before {
        return Err(Refused::Unreadable);
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").map(<[u8]>::to_vec).unwrap_or(bytes);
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
