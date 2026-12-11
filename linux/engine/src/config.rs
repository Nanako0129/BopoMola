//! Settings (LINUX-C2S §2.3; docs/spec/linux.md §4.1): `$XDG_CONFIG_HOME/bopomola/settings.conf` (`~/.config/...` when unset or
//! not absolute), one `Name=number` per line with the Windows value names (`KeyScheme`, `PunctLayout`, `Rerank`, ...); `#`
//! starts a comment. Values are validated and clamped by the shared `Settings::from_lookup`, except the two key habits, which
//! Linux takes itself (0 to 2, default 2: LINUX-C8). Startup and every hot reload (`reload`) read the file through the same
//! hardened reader ([`read_hardened`]) and [`parse`]; a missing, refused or empty file gives the Linux defaults at startup and
//! keeps the current settings on a reload.

use shanjie_win_proto::settings::{Settings, VAL_KEY_SCHEME, VAL_PUNCT_LAYOUT, VAL_SHIFT_TOGGLE};
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(unix)]
use std::path::Path;

/// The largest file read; a larger one is refused whole, never truncated (every value fits in a few hundred bytes).
pub const FILE_MAX: u64 = 64 * 1024;
/// A longer line is skipped.
pub const LINE_MAX: usize = 256;

/// The Linux defaults of `KeyScheme` and `PunctLayout` (LINUX-C8): libchewing's habits, key scheme 2 with punctuation layout 2. Also what an out-of-range value falls back to.
/// `windows/proto` clamps both to 1 (the Windows registry has no scheme 2), so they are set here after `Settings::from_lookup`, the way `shift_toggle` and `prediction` are below.
const DEFAULT_KEY_HABIT: u8 = 2;

/// Settings from the file's text. Unknown names, lines without `=`, lines longer than [`LINE_MAX`] bytes and non-numeric values
/// (including a value followed by `# comment`) are ignored; a repeated name takes its last value; `+1` reads as 1 (Rust's
/// `u32` parsing); CRLF line ends are handled by `lines()`.
pub fn parse(text: &str) -> Settings {
    let mut vals: HashMap<&str, u32> = HashMap::new();
    for line in text.lines() {
        if line.len() > LINE_MAX {
            continue;
        }
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let Ok(n) = value.trim().parse::<u32>() else { continue };
        vals.insert(name.trim(), n);
    }
    let mut s = Settings::from_lookup(|name: &str| vals.get(name).copied(), std::iter::empty());
    let habit = |name: &str| match vals.get(name) {
        Some(&v) if v <= 2 => v as u8,
        _ => DEFAULT_KEY_HABIT,
    };
    s.key_scheme = habit(VAL_KEY_SCHEME);
    s.punct_layout = habit(VAL_PUNCT_LAYOUT);
    // Linux default for `ShiftToggle` stays off (docs/spec/linux.md §4.1); missing or out-of-range falls back to false.
    s.shift_toggle = matches!(vals.get(VAL_SHIFT_TOGGLE), Some(&1));
    // ponytail: the prediction row (Tab, LINUX-C2) has no UI on IBus yet; with prediction on, Tab would enter a row nobody sees
    // and Down would list its items first. Forced off there, whatever the file says; the fcitx5 addon draws the row (LINUX-C5
    // §2.2 item 6), so `--socket` turns the file's value back on with `prediction_has_ui`.
    if !PREDICTION_UI.load(std::sync::atomic::Ordering::Relaxed) {
        s.prediction = false;
    }
    s
}

static PREDICTION_UI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This process's entry draws the passive prediction row (`--socket`, the fcitx5 addon): `parse` keeps the file's `Prediction`.
/// Called once, before the first `load`.
pub fn prediction_has_ui() {
    PREDICTION_UI.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// `$XDG_CONFIG_HOME/bopomola/settings.conf`, or `$HOME/.config/bopomola/settings.conf`; `None` when neither is usable.
pub fn path() -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .and_then(absolute)
        .or_else(|| std::env::var_os("HOME").and_then(absolute).map(|h| h.join(".config")))?;
    Some(base.join("bopomola").join("settings.conf"))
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

/// Reads the settings file (LINUX-C2S §2.3 item 1): `open(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`, then `fstat` on
/// the descriptor: a regular file owned by the effective uid with one link and at most [`FILE_MAX`] bytes; UTF-8 without NUL;
/// a leading BOM is dropped. Returns the text and the `fstat` stamp taken before the read (the caller compares it with the
/// path's stamp); a file that changed during the read is `Unreadable`.
#[cfg(unix)]
pub fn read_hardened(p: &Path) -> Result<(String, crate::reload::Stamp), Refused> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // std adds O_CLOEXEC; O_NONBLOCK: a FIFO opens at once and is then refused as not a regular file.
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .map_err(|_| Refused::Unreadable)?;
    let md = f.metadata().map_err(|_| Refused::Unreadable)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if !md.is_file() || md.uid() != unsafe { libc::geteuid() } || md.nlink() != 1 {
        return Err(Refused::NotOurs);
    }
    if md.size() > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let before = crate::reload::Stamp::of(&md);
    let mut bytes = Vec::new();
    (&f).take(FILE_MAX + 1).read_to_end(&mut bytes).map_err(|_| Refused::Unreadable)?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(Refused::TooLarge);
    }
    let after = f.metadata().map(|m| crate::reload::Stamp::of(&m)).map_err(|_| Refused::Unreadable)?;
    if after != before {
        return Err(Refused::Unreadable);
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").map(<[u8]>::to_vec).unwrap_or(bytes);
    if bytes.contains(&0) {
        return Err(Refused::NotText);
    }
    String::from_utf8(bytes).map(|s| (s, before)).map_err(|_| Refused::NotText)
}

/// The settings for this run and the stamp of the file that gave them (`None`: the defaults, nothing read). Startup only.
#[cfg(unix)]
pub fn load() -> (Settings, Option<crate::reload::Stamp>) {
    match path().map(|p| read_hardened(&p)) {
        Some(Ok((text, stamp))) => (parse(&text), Some(stamp)),
        _ => (parse(""), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_gives_the_linux_defaults() {
        let s = parse("");
        assert_eq!((s.key_scheme, s.punct_layout, s.prediction, s.shift_toggle), (2, 2, false, false));
        assert!(s.rerank && s.candidate_vertical);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nShiftToggle=1\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, true, false, false, 2));
        // Out of range falls back to the Linux default for Linux-specific values, to the shared default for the rest.
        let s = parse("KeyScheme=7\nPunctLayout=9\nShiftToggle=5\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.shift_toggle, s.rerank_level, s.rerank), (2, 2, false, 1, true));
        // 0 to 2 are taken as written (the shared clamp would turn 2 into the Windows default).
        let s = parse("KeyScheme=2\nPunctLayout=1\n");
        assert_eq!((s.key_scheme, s.punct_layout), (2, 1));
        let s = parse("KeyScheme=0\nPunctLayout=2\n");
        assert_eq!((s.key_scheme, s.punct_layout), (0, 2));
    }

    #[test]
    fn junk_lines_are_ignored_and_prediction_stays_off() {
        let s = parse("garbage\nKeyScheme=x\n=1\nUnknown=1\nPrediction=1\n");
        assert_eq!((s.key_scheme, s.prediction), (2, false));
    }
    #[test]
    fn parse_rules_of_c2s() {
        // A line over 256 bytes is skipped, even when it would parse.
        let long = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX));
        assert_eq!(parse(&long).key_scheme, parse("").key_scheme); // the Linux default (2, LINUX-C8)
        let exact = format!("KeyScheme=1{}\n", " ".repeat(LINE_MAX - "KeyScheme=1".len()));
        assert_eq!(parse(&exact).key_scheme, 1);
        // Last of a repeated name wins; a trailing comment skips the whole line; +1 is 1; CRLF works.
        assert_eq!(parse("KeyScheme=1\nKeyScheme=0\n").key_scheme, 0);
        assert_eq!(parse("KeyScheme=1 # Windows rules\n").key_scheme, parse("").key_scheme);
        assert_eq!(parse("KeyScheme=+1\n").key_scheme, 1);
        assert_eq!(parse("KeyScheme=1\r\nCandidateVertical=0\r\n").key_scheme, 1);
        assert!(!parse("KeyScheme=1\r\nCandidateVertical=0\r\n").candidate_vertical);
    }

    #[cfg(unix)]
    mod hardened {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn tmp() -> PathBuf {
            let d = std::env::temp_dir().join(format!("bopomola-config-{}-{:?}", std::process::id(), std::thread::current().id()));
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
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn a_fifo_does_not_block() {
            let d = tmp();
            let f = d.join("settings.conf");
            let c = std::ffi::CString::new(f.to_str().unwrap()).unwrap();
            // SAFETY: valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert_eq!(read_hardened(&f).err(), Some(Refused::NotOurs));
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}
