//! Unified auxiliary trigger-word candidate tables (Issue #425 emoji/kaomoji + Issue #316 punctuation names).
//!
//! R2 (docs/spec/privacy.md): types holding trigger words or auxiliary candidates never derive `Debug`,
//! and load/parse failures degrade silently to an empty table without logging paths or content.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::Path;

/// Auxiliary trigger-word bitmask flags (C ABI `SHANJIE_TRIGGER_*`).
pub const TRIGGER_EMOJI: u32 = 1;
pub const TRIGGER_PUNCT: u32 = 2;
pub const TRIGGER_KAOMOJI: u32 = 4;
pub const TRIGGER_ALL: u32 = TRIGGER_EMOJI | TRIGGER_PUNCT | TRIGGER_KAOMOJI;
/// Default active trigger mask (maintainer decision A2: emoji + punct on, kaomoji off).
pub const TRIGGER_DEFAULT: u32 = TRIGGER_EMOJI | TRIGGER_PUNCT;

/// Hard load-time bounds (SEC-3).
pub const TRIGGER_FILE_MAX: usize = 512 * 1024;
pub const TRIGGER_MAX_ENTRIES: usize = 4096;
pub const TRIGGER_MAX_PER_KEY: usize = 4;
pub const TRIGGER_KEY_MAX_UTF16: usize = 32;
pub const TRIGGER_VAL_MAX_UTF16: usize = 24;

/// Runtime anti-flood limits when expanding a candidate list.
pub const TRIGGER_SCAN_LIMIT: usize = 9;
pub const TRIGGER_MAX_PER_WINDOW: usize = 12;

pub const EMOJI_FILE: &str = "trigger-emoji.tsv";
pub const PUNCT_FILE: &str = "trigger-punct.tsv";
pub const KAOMOJI_FILE: &str = "trigger-kaomoji.tsv";

#[cfg(target_vendor = "apple")]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
const O_NONBLOCK: i32 = 0o4000;

/// Kind of auxiliary trigger candidate. Pure enum (no text content).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Punct,
    Emoji,
    Kaomoji,
}

/// One trigger-word -> auxiliary candidates map. No `Debug` per R2.
#[derive(Clone, Default)]
pub struct TriggerTable {
    map: HashMap<String, Vec<String>>,
}

/// Immutable bundle of all three optional trigger-word tables (shared via `Arc` in `Shared`).
/// No `Debug` per R2.
#[derive(Clone, Default)]
pub struct TriggerTables {
    pub emoji: TriggerTable,
    pub punct: TriggerTable,
    pub kaomoji: TriggerTable,
}

/// Whether `c` is a forbidden control, invisible, or BiDi spoofing character (SEC-6).
/// Matches `windows/proto` `cand_ok` plus `is_hidden_name_char` and Unicode Tags.
pub fn is_forbidden_char(c: char) -> bool {
    let cp = c as u32;
    c.is_control()
        || cp == 0x061C
        || (0x200B..=0x200C).contains(&cp)
        || (0x200E..=0x200F).contains(&cp)
        || (0x2028..=0x2029).contains(&cp)
        || (0x202A..=0x202E).contains(&cp)
        || (0x2060..=0x2064).contains(&cp)
        || (0x2066..=0x2069).contains(&cp)
        || cp == 0xFEFF
        || (0xE0000..=0xE007F).contains(&cp)
}

/// Whether a comment line is free of forbidden control/BiDi/invisible characters.
fn is_clean_comment(line: &str) -> bool {
    !line.chars().any(is_forbidden_char)
}

/// Whether a trigger key or auxiliary value passes full SEC-6 hygiene and UTF-16 length cap.
pub fn is_clean_text(s: &str, max_utf16: usize) -> bool {
    if s.is_empty() || s.chars().all(char::is_whitespace) {
        return false;
    }
    if s.encode_utf16().count() > max_utf16 {
        return false;
    }
    let mut prev_zwj = false;
    let mut count = 0usize;
    let mut first = '\0';
    let mut last = '\0';
    for c in s.chars() {
        if is_forbidden_char(c) {
            return false;
        }
        if count == 0 {
            first = c;
        }
        if c == '\u{200D}' {
            if prev_zwj {
                return false;
            }
            prev_zwj = true;
        } else {
            prev_zwj = false;
        }
        last = c;
        count += 1;
    }
    if first == '\u{200D}' || last == '\u{200D}' {
        return false;
    }
    if count == 1 && (first == '\u{200D}' || first == '\u{FE0F}') {
        return false;
    }
    true
}

fn open_bounded_regular(path: &Path) -> Option<File> {
    #[cfg(any(target_vendor = "apple", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(path).ok()?
    };
    #[cfg(not(any(target_vendor = "apple", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
    let f = OpenOptions::new().read(true).open(path).ok()?;

    let md = f.metadata().ok()?;
    if !md.is_file() || md.len() as usize > TRIGGER_FILE_MAX {
        return None;
    }
    Some(f)
}

impl TriggerTable {
    pub fn parse(raw: &str) -> Option<TriggerTable> {
        if raw.len() > TRIGGER_FILE_MAX || raw.contains('\r') || raw.contains('\0') {
            return None;
        }
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for line in raw.split('\n') {
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                if !is_clean_comment(line) {
                    return None;
                }
                continue;
            }
            let mut cols = line.split('\t');
            let key = cols.next()?;
            if !is_clean_text(key, TRIGGER_KEY_MAX_UTF16) || map.contains_key(key) {
                return None;
            }
            let mut vals = Vec::new();
            let mut seen = HashSet::new();
            for v in cols {
                if vals.len() >= TRIGGER_MAX_PER_KEY || !is_clean_text(v, TRIGGER_VAL_MAX_UTF16) || !seen.insert(v) {
                    return None;
                }
                vals.push(v.to_string());
            }
            if vals.is_empty() || map.len() >= TRIGGER_MAX_ENTRIES {
                return None;
            }
            map.insert(key.to_string(), vals);
        }
        Some(TriggerTable { map })
    }

    pub fn load_file(path: &Path) -> TriggerTable {
        let Some(f) = open_bounded_regular(path) else {
            return TriggerTable::default();
        };
        let mut bytes = Vec::new();
        if f.take(TRIGGER_FILE_MAX as u64 + 1).read_to_end(&mut bytes).is_err() {
            return TriggerTable::default();
        }
        if bytes.len() > TRIGGER_FILE_MAX {
            return TriggerTable::default();
        }
        let Ok(raw) = std::str::from_utf8(&bytes) else {
            return TriggerTable::default();
        };
        Self::parse(raw).unwrap_or_default()
    }

    pub fn get(&self, word: &str) -> &[String] {
        self.map.get(word).map_or(&[], Vec::as_slice)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

impl TriggerTables {
    pub fn load_dir(data_dir: &Path) -> TriggerTables {
        TriggerTables {
            emoji: TriggerTable::load_file(&data_dir.join(EMOJI_FILE)),
            punct: TriggerTable::load_file(&data_dir.join(PUNCT_FILE)),
            kaomoji: TriggerTable::load_file(&data_dir.join(KAOMOJI_FILE)),
        }
    }

    pub fn is_empty_for(&self, mask: u32) -> bool {
        (mask & TRIGGER_EMOJI == 0 || self.emoji.is_empty())
            && (mask & TRIGGER_PUNCT == 0 || self.punct.is_empty())
            && (mask & TRIGGER_KAOMOJI == 0 || self.kaomoji.is_empty())
    }

    /// Look up auxiliary candidates for `word` under active `mask` in canonical order:
    /// `PUNCT` (Issue #316) -> `EMOJI` (Issue #425) -> `KAOMOJI` (Issue #425).
    pub fn lookup<'a>(&'a self, mask: u32, word: &str) -> Vec<(TriggerKind, &'a str)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let sources: [(u32, TriggerKind, &TriggerTable); 3] = [
            (TRIGGER_PUNCT, TriggerKind::Punct, &self.punct),
            (TRIGGER_EMOJI, TriggerKind::Emoji, &self.emoji),
            (TRIGGER_KAOMOJI, TriggerKind::Kaomoji, &self.kaomoji),
        ];
        for (bit, kind, table) in sources {
            if mask & bit == 0 {
                continue;
            }
            for v in table.get(word) {
                if seen.insert(v.as_str()) {
                    out.push((kind, v.as_str()));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_and_canonical_order() {
        let tables = TriggerTables {
            punct: TriggerTable::parse("# comment\n問號\t？\n逗號\t，\n").unwrap(),
            emoji: TriggerTable::parse("問號\t❓\n笑死\t🤣\t😂\n").unwrap(),
            kaomoji: TriggerTable::parse("問號\t(・_・?)\n笑死\t(≧▽≦)\n").unwrap(),
        };
        let q = tables.lookup(TRIGGER_ALL, "問號");
        assert!(q == vec![(TriggerKind::Punct, "？"), (TriggerKind::Emoji, "❓"), (TriggerKind::Kaomoji, "(・_・?)")]);
        let x = tables.lookup(TRIGGER_EMOJI | TRIGGER_KAOMOJI, "笑死");
        assert!(x == vec![(TriggerKind::Emoji, "🤣"), (TriggerKind::Emoji, "😂"), (TriggerKind::Kaomoji, "(≧▽≦)")]);
    }

    #[test]
    fn parse_rejects_malformed_oversized_and_forbidden() {
        // Oversized file
        let big = "a\tb\n".repeat(TRIGGER_FILE_MAX / 4 + 2);
        assert!(TriggerTable::parse(&big).is_none());

        // Exceeds max entries
        let mut many = String::new();
        for i in 0..=TRIGGER_MAX_ENTRIES {
            many.push_str(&format!("k{i}\tv\n"));
        }
        assert!(TriggerTable::parse(&many).is_none());

        // Exceeds max per key
        assert!(TriggerTable::parse("笑死\ta\tb\tc\td\te\n").is_none());

        // Duplicate key
        assert!(TriggerTable::parse("笑死\t🤣\n笑死\t😂\n").is_none());

        // CR, NUL, BiDi, invisible, Unicode Tags, lone ZWJ, lone VS16
        assert!(TriggerTable::parse("笑死\t🤣\r\n").is_none());
        assert!(TriggerTable::parse("笑死\t🤣\0\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{202E}🤣\n").is_none());
        assert!(TriggerTable::parse("# bad \u{202E} comment\n笑死\t🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{061C}🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{200E}🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{200B}🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{FEFF}🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{E0001}\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{200D}\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{FE0F}\n").is_none());
        assert!(TriggerTable::parse("笑死\t\u{200D}🤣\n").is_none());
        assert!(TriggerTable::parse("笑死\t🤣\u{200D}\n").is_none());
        assert!(TriggerTable::parse("笑死\t🤣\u{200D}\u{200D}😂\n").is_none());
        assert!(TriggerTable::parse("笑死\t   \n").is_none());
        assert!(TriggerTable::parse("笑死\t1234567890123456789012345\n").is_none());

        // Valid ZWJ emoji and VS16 emoji pass
        assert!(TriggerTable::parse("愛心\t❤️\t❤️‍🔥\n").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn load_file_rejects_fifo_and_bad_utf8_without_blocking() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("shanjie-trig-fifo-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("trigger-emoji.tsv");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        let tbl = TriggerTable::load_file(&fifo);
        assert!(tbl.is_empty());

        let bad_utf8 = dir.join("bad.tsv");
        std::fs::write(&bad_utf8, [0xFF, 0xFE, b'\t', b'a', b'\n']).unwrap();
        assert!(TriggerTable::load_file(&bad_utf8).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
