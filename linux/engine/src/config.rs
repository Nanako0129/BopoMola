//! Settings, read once at startup (LINUX-C1 §2.2 item 5; docs/spec/linux.md §4.1): `$XDG_CONFIG_HOME/bopomola/settings.conf`
//! (`~/.config/...` when unset or not absolute), one `Name=number` per line with the Windows value names (`KeyScheme`,
//! `PunctLayout`, `Rerank`, ...); `#` starts a comment. Values are validated and clamped by the shared `Settings::from_lookup`.
//! A missing, unreadable or empty file gives the Linux defaults. Hot reload is LINUX-C2.

use shanjie_win_proto::settings::{Settings, VAL_KEY_SCHEME, VAL_PUNCT_LAYOUT};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Bytes read at most; a larger file is read up to here (every value fits in a few hundred bytes).
pub const FILE_MAX: u64 = 64 * 1024;

/// Linux defaults that differ from the Windows ones: Mac rules (key_scheme 0) with the McBopomofo punctuation layout
/// (LINUX-C1 §2.2 item 6). Also what an out-of-range value of these two falls back to.
fn linux_default(name: &str) -> Option<u32> {
    match name {
        VAL_KEY_SCHEME => Some(0),
        VAL_PUNCT_LAYOUT => Some(1),
        _ => None,
    }
}

/// Settings from the file's text. Unknown names, lines without `=` and non-numeric values are ignored.
pub fn parse(text: &str) -> Settings {
    let mut vals: HashMap<&str, u32> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let Ok(n) = value.trim().parse::<u32>() else { continue };
        vals.insert(name.trim(), n);
    }
    let get = |name: &str| match (vals.get(name).copied(), linux_default(name)) {
        (Some(v), Some(d)) => Some(if v <= 1 { v } else { d }),
        (v, d) => v.or(d),
    };
    let mut s = Settings::from_lookup(get, std::iter::empty());
    // ponytail: the prediction row (Tab, LINUX-C2) has no UI yet; with prediction on, Tab would enter a row nobody sees and
    // Down would list its items first. Forced off until that slice, whatever the file says.
    s.prediction = false;
    s
}

/// `$XDG_CONFIG_HOME/bopomola/settings.conf`, or `$HOME/.config/bopomola/settings.conf`; `None` when neither is usable.
pub fn path() -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .and_then(absolute)
        .or_else(|| std::env::var_os("HOME").and_then(absolute).map(|h| h.join(".config")))?;
    Some(base.join("bopomola").join("settings.conf"))
}

fn read_capped(p: &Path) -> Option<String> {
    use std::io::Read;
    let mut s = String::new();
    std::fs::File::open(p).ok()?.take(FILE_MAX).read_to_string(&mut s).ok()?;
    Some(s)
}

/// The settings for this run: the file if it can be read as UTF-8, else the defaults. Called once at startup.
pub fn load() -> Settings {
    parse(&path().and_then(|p| read_capped(&p)).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_gives_the_linux_defaults() {
        let s = parse("");
        assert_eq!((s.key_scheme, s.punct_layout, s.prediction), (0, 1, false));
        assert!(s.rerank && s.candidate_vertical);
    }

    #[test]
    fn values_are_read_and_clamped() {
        let s = parse("# comment\nKeyScheme = 1\nPunctLayout=0\nRerank=0\nCandidateVertical=0\nRerankLevel=2\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.rerank, s.candidate_vertical, s.rerank_level), (1, 0, false, false, 2));
        // Out of range falls back to the Linux default for the two Linux-specific values, to the shared default for the rest.
        let s = parse("KeyScheme=7\nPunctLayout=9\nRerankLevel=9\nRerank=5\n");
        assert_eq!((s.key_scheme, s.punct_layout, s.rerank_level, s.rerank), (0, 1, 1, true));
    }

    #[test]
    fn junk_lines_are_ignored_and_prediction_stays_off() {
        let s = parse("garbage\nKeyScheme=x\n=1\nUnknown=1\nPrediction=1\n");
        assert_eq!((s.key_scheme, s.prediction), (0, false));
    }
}
