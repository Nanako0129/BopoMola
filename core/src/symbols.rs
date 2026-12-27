//! The two-level symbol menu (docs/spec/keys-and-composition.md §4.1.2): opened by `` ` `` (plus `Ctrl+0` / `Ctrl+1` under key scheme 2) when enabled,
//! read from `chewing-symbols.dat` in the data folder (libchewing-data `misc/symbols.dat`, CC BY 4.0, LICENSES/data.md).
//! A line without `=` is a leaf (one symbol); a line `name=symbols` is a category whose symbols are the second level, one candidate each.
//! Loading is bounded and quiet: a file over `FILE_MAX` bytes or not UTF-8 gives an empty menu, a line that breaks a rule is skipped, and an
//! empty menu means the trigger key is eaten and nothing opens (as when the file is absent). R2: nothing here logs.

/// Bytes read at most; a larger file is not read at all.
pub const FILE_MAX: usize = 64 * 1024;
/// Entries on the first level, and symbols in one category. The shipped file has 22 and at most 209.
pub const MAX_ENTRIES: usize = 64;
pub const MAX_ITEMS: usize = 512;
/// Characters of a category name.
pub const MAX_NAME_CHARS: usize = 16;

/// One first-level entry: a leaf (`items` empty, `name` is the symbol) or a category (`name`, then its symbols).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub items: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolMenu {
    pub entries: Vec<Entry>,
}

/// A printable cell: not control, whitespace, zero-width, BiDi control, variation selector or BOM.
fn symbol(c: char) -> bool {
    !c.is_control()
        && !c.is_whitespace()
        && !matches!(
            c as u32,
            0x061C | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFE00..=0xFE0F | 0xFEFF
        )
}

impl SymbolMenu {
    /// `None` when the bytes are over `FILE_MAX` or not UTF-8; otherwise the menu of the lines that pass (possibly empty).
    pub fn parse(bytes: &[u8]) -> Option<SymbolMenu> {
        if bytes.len() > FILE_MAX {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let mut entries = Vec::new();
        for line in text.split('\n') {
            if entries.len() >= MAX_ENTRIES {
                break;
            }
            let line = line.strip_suffix('\r').unwrap_or(line);
            match line.split_once('=') {
                None => {
                    let mut cs = line.chars();
                    if let (Some(c), None) = (cs.next(), cs.next()) {
                        if symbol(c) {
                            entries.push(Entry { name: c.to_string(), items: Vec::new() });
                        }
                    }
                }
                Some((name, rest)) => {
                    let n = name.chars().count();
                    if n == 0 || n > MAX_NAME_CHARS || name.chars().any(|c| !symbol(c)) {
                        continue;
                    }
                    let items: Vec<String> = rest.chars().filter(|&c| symbol(c)).take(MAX_ITEMS).map(String::from).collect();
                    if !items.is_empty() {
                        entries.push(Entry { name: name.to_string(), items });
                    }
                }
            }
        }
        Some(SymbolMenu { entries })
    }

    /// The shipped file, read from `path`; `None` when it is missing, unreadable or has no usable line.
    pub fn load(path: &std::path::Path) -> Option<SymbolMenu> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path).ok()?.take(FILE_MAX as u64 + 1).read_to_end(&mut bytes).ok()?;
        SymbolMenu::parse(&bytes).filter(|m| !m.entries.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_categories_and_skipped_lines() {
        let m = SymbolMenu::parse("⋯\n※\n常用=，、。\nbad line\n=x\n空=\n兩個字\nA B\n".as_bytes()).unwrap();
        let names: Vec<&str> = m.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["⋯", "※", "常用"]);
        assert_eq!(m.entries[2].items, ["，", "、", "。"]);
        assert!(m.entries[0].items.is_empty());
    }

    #[test]
    fn crlf_and_blank_lines_are_tolerated() {
        let m = SymbolMenu::parse("※\r\n\r\n括號=（）\r\n".as_bytes()).unwrap();
        assert_eq!(m.entries.len(), 2);
        assert_eq!(m.entries[1].items, ["（", "）"]);
    }

    #[test]
    fn bounds() {
        assert!(SymbolMenu::parse(&vec![b'a'; FILE_MAX + 1]).is_none());
        assert!(SymbolMenu::parse(&[0xFF, 0xFE]).is_none());
        let many: String = (0..100).map(|i| format!("{}=ab\n", char::from_u32(0x4E00 + i).unwrap())).collect();
        assert_eq!(SymbolMenu::parse(many.as_bytes()).unwrap().entries.len(), MAX_ENTRIES);
        let long = format!("長={}", "★".repeat(MAX_ITEMS + 50));
        assert_eq!(SymbolMenu::parse(long.as_bytes()).unwrap().entries[0].items.len(), MAX_ITEMS);
        assert!(SymbolMenu::parse("x=\u{200D}\n".as_bytes()).unwrap().entries.is_empty());
        // SEC-SM-07: category names and items reject zero-width and BiDi control characters.
        for bad in ['\u{061C}', '\u{200B}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2060}', '\u{2066}', '\u{2069}', '\u{FE00}', '\u{FEFF}'] {
            let line = format!("類{bad}別=★\n");
            assert!(SymbolMenu::parse(line.as_bytes()).unwrap().entries.is_empty(), "category name with U+{:04X} must be rejected", bad as u32);
            let item_line = format!("類={bad}\n");
            assert!(SymbolMenu::parse(item_line.as_bytes()).unwrap().entries.is_empty(), "symbol item U+{:04X} must be rejected", bad as u32);
        }
    }

    #[test]
    fn the_shipped_file_loads_with_its_22_entries() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon/chewing-symbols.dat");
        let m = SymbolMenu::load(&p).expect("data/lexicon/chewing-symbols.dat loads");
        assert_eq!(m.entries.len(), 22);
        assert_eq!(m.entries[0].name, "⋯");
        assert_eq!(m.entries[2].name, "常用符號");
        assert_eq!(m.entries[2].items.len(), 30);
        assert!(m.entries.iter().skip(2).all(|e| !e.items.is_empty()));
    }
}
