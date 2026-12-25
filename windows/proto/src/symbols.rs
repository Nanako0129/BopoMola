//! Bounded parser for `data/lexicon/chewing-symbols.dat` (`WIN-PUNCT-KEYPAD-1` §2.1), matching
//! `core/src/symbols.rs` rule-for-rule (including `[SEC-SM-07]` zero-width/BiDi category-name
//! filtering) so `windows/tip` parses the shipped file without linking `core`.
//!
//! R2: no type here derives `Debug` and nothing here logs.

/// Maximum file size read/parsed (`64 KiB`); any larger input fails closed (`None`).
pub const FILE_MAX: usize = 64 * 1024;
/// Maximum first-level entries parsed (`chewing-symbols.dat` has 22).
pub const MAX_ENTRIES: usize = 64;
/// Maximum symbol cells per category (`chewing-symbols.dat` has at most 209).
pub const MAX_ITEMS: usize = 512;
/// Maximum Unicode scalar count in a category name.
pub const MAX_NAME_CHARS: usize = 16;

/// One parsed line from `chewing-symbols.dat`: a leaf (`items.is_empty()`) or a category.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub items: Vec<String>,
}

/// Raw parsed entries of `chewing-symbols.dat` (1-to-1 with `core::symbols::SymbolMenu`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SymbolMenu {
    pub entries: Vec<Entry>,
}

/// One keypad category tab ready for UTF-16 rendering and insertion (no `Debug`, R2).
#[derive(Clone, PartialEq, Eq)]
pub struct KeypadCategory {
    pub name_utf16: Vec<u16>,
    pub items_utf16: Vec<Vec<u16>>,
}

/// Printable symbol/category character rule matching `core/src/symbols.rs` (`[SEC-SM-07]`):
/// rejects control, whitespace, zero-width, BiDi control, variation selectors, and BOM.
fn symbol(c: char) -> bool {
    !c.is_control()
        && !c.is_whitespace()
        && !matches!(
            c as u32,
            0x061C | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFE00..=0xFE0F | 0xFEFF
        )
}

impl SymbolMenu {
    /// Parses bounded UTF-8 bytes of `chewing-symbols.dat`.
    /// Returns `None` when `bytes.len() > FILE_MAX` or `bytes` is not valid UTF-8.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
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
                    let items: Vec<String> = rest
                        .chars()
                        .filter(|&c| symbol(c))
                        .take(MAX_ITEMS)
                        .map(String::from)
                        .collect();
                    if !items.is_empty() {
                        entries.push(Entry { name: name.to_string(), items });
                    }
                }
            }
        }
        Some(Self { entries })
    }

    /// Organizes parsed entries into keypad category tabs (`WIN-PUNCT-KEYPAD-1` §2.1):
    /// appends top-level leaf entries (`⋯`, `※`) to the end of the first category (`常用符號`,
    /// yielding 32 items as the default first page) and preserves the remaining 19 categories
    /// in original order (20 categories total for the shipped file).
    pub fn to_keypad_categories(&self) -> Vec<KeypadCategory> {
        let mut leaves: Vec<Vec<u16>> = Vec::new();
        let mut cats: Vec<KeypadCategory> = Vec::new();
        for entry in &self.entries {
            if entry.items.is_empty() {
                let u: Vec<u16> = entry.name.encode_utf16().collect();
                if crate::symbol_utf16_ok(&u) {
                    leaves.push(u);
                }
            } else {
                let name_utf16: Vec<u16> = entry.name.encode_utf16().collect();
                let items_utf16: Vec<Vec<u16>> = entry
                    .items
                    .iter()
                    .map(|s| s.encode_utf16().collect::<Vec<u16>>())
                    .filter(|u| crate::symbol_utf16_ok(u))
                    .collect();
                if !name_utf16.is_empty() && !items_utf16.is_empty() {
                    cats.push(KeypadCategory { name_utf16, items_utf16 });
                }
            }
        }
        if !leaves.is_empty() {
            if let Some(first) = cats.first_mut() {
                first.items_utf16.extend(leaves);
            } else {
                cats.push(KeypadCategory {
                    name_utf16: "常用符號".encode_utf16().collect(),
                    items_utf16: leaves,
                });
            }
        }
        cats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_categories_bounds_and_sec_sm_07_filters() {
        let m = SymbolMenu::parse("⋯\n※\n常用=，、。\nbad line\n=x\n空=\n兩個字\nA B\n".as_bytes()).unwrap();
        let names: Vec<&str> = m.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["⋯", "※", "常用"]);
        assert_eq!(m.entries[2].items, ["，", "、", "。"]);
        assert!(m.entries[0].items.is_empty());

        assert!(SymbolMenu::parse(&vec![b'a'; FILE_MAX + 1]).is_none());
        assert!(SymbolMenu::parse(&[0xFF, 0xFE]).is_none());

        let many: String = (0..100).map(|i| format!("{}=ab\n", char::from_u32(0x4E00 + i).unwrap())).collect();
        assert_eq!(SymbolMenu::parse(many.as_bytes()).unwrap().entries.len(), MAX_ENTRIES);

        let long = format!("長={}", "★".repeat(MAX_ITEMS + 50));
        assert_eq!(SymbolMenu::parse(long.as_bytes()).unwrap().entries[0].items.len(), MAX_ITEMS);

        for bad in ['\u{061C}', '\u{200B}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2060}', '\u{2066}', '\u{2069}', '\u{FE00}', '\u{FEFF}'] {
            let line = format!("類{bad}別=★\n");
            assert!(SymbolMenu::parse(line.as_bytes()).unwrap().entries.is_empty());
            let item_line = format!("類={bad}\n");
            assert!(SymbolMenu::parse(item_line.as_bytes()).unwrap().entries.is_empty());
        }
    }

    #[test]
    fn shipped_chewing_symbols_dat_organizes_into_20_categories_1297_symbols() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        let bytes = std::fs::read(&path).expect("read data/lexicon/chewing-symbols.dat");
        let menu = SymbolMenu::parse(&bytes).expect("parse shipped chewing-symbols.dat");
        assert_eq!(menu.entries.len(), 22);
        assert_eq!(menu.entries[0].name, "⋯");
        assert_eq!(menu.entries[1].name, "※");
        assert_eq!(menu.entries[2].name, "常用符號");
        assert_eq!(menu.entries[2].items.len(), 30);

        let cats = menu.to_keypad_categories();
        assert_eq!(cats.len(), 20, "top-level leaves merged into first category leaving 20 tabs");
        assert_eq!(String::from_utf16_lossy(&cats[0].name_utf16), "常用符號");
        assert_eq!(cats[0].items_utf16.len(), 32, "30 common symbols + ⋯ + ※");
        assert_eq!(String::from_utf16_lossy(&cats[0].items_utf16[30]), "⋯");
        assert_eq!(String::from_utf16_lossy(&cats[0].items_utf16[31]), "※");

        let total_symbols: usize = cats.iter().map(|c| c.items_utf16.len()).sum();
        let surrogate_pairs: usize = cats
            .iter()
            .flat_map(|c| c.items_utf16.iter())
            .filter(|u| u.len() == 2)
            .count();
        assert_eq!(total_symbols, 1297);
        assert_eq!(surrogate_pairs, 950);
    }

    fn names(m: &SymbolMenu) -> Vec<&str> {
        m.entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// The Arabic letter mark turns the writing direction like the other BiDi controls.
    #[test]
    fn the_arabic_letter_mark_is_neither_a_name_nor_a_symbol() {
        for line in ["類\u{061C}別=★", "類=\u{061C}", "\u{061C}"] {
            assert!(SymbolMenu::parse(line.as_bytes()).unwrap().entries.is_empty(), "{:?}", line.escape_unicode().to_string());
        }
        assert_eq!(SymbolMenu::parse("類=★\u{061C}☆".as_bytes()).unwrap().entries[0].items, ["★", "☆"]);
    }

    #[test]
    fn line_ends_sizes_and_equal_signs_at_the_edges() {
        for empty in ["", "\n", "\r\n", "\n\n"] {
            assert!(SymbolMenu::parse(empty.as_bytes()).unwrap().entries.is_empty());
        }
        for text in ["常用=，、\n※", "常用=，、\r\n※\r\n"] {
            let m = SymbolMenu::parse(text.as_bytes()).unwrap();
            assert_eq!(names(&m), ["常用", "※"]);
            assert_eq!(m.entries[0].items, ["，", "、"]);
        }
        let mut full = "x=★\n".as_bytes().to_vec();
        full.resize(FILE_MAX, b'\n');
        assert_eq!(names(&SymbolMenu::parse(&full).unwrap()), ["x"], "a file of exactly FILE_MAX bytes");
        full.push(b'\n');
        assert!(SymbolMenu::parse(&full).is_none());
        // A byte order mark makes the first line's name one that is skipped; the rest is read.
        assert_eq!(names(&SymbolMenu::parse("\u{FEFF}常用=，\n括號=（）".as_bytes()).unwrap()), ["括號"]);
        assert_eq!(SymbolMenu::parse(b"a=b=c").unwrap().entries[0].items, ["b", "=", "c"]);
        for (n, taken) in [(MAX_NAME_CHARS, 1), (MAX_NAME_CHARS + 1, 0)] {
            let line = format!("{}=★", "名".repeat(n));
            assert_eq!(SymbolMenu::parse(line.as_bytes()).unwrap().entries.len(), taken, "a name of {n}");
        }
    }

    #[test]
    fn single_symbols_without_a_category_get_one_of_their_own() {
        let cats = SymbolMenu::parse("⋯\n※".as_bytes()).unwrap().to_keypad_categories();
        assert_eq!(cats.len(), 1);
        assert_eq!(String::from_utf16(&cats[0].name_utf16).unwrap(), "常用符號");
        assert_eq!(cats[0].items_utf16, ["⋯", "※"].map(|s| s.encode_utf16().collect::<Vec<_>>()));
        assert!(SymbolMenu::default().to_keypad_categories().is_empty());
    }

    /// Whatever the file holds, the menu keeps its limits and every cell can be inserted.
    #[test]
    fn any_bytes_make_a_menu_within_its_limits() {
        use crate::tests::{Rng, Round};
        const SEED: u64 = 0x9216_D5D9_8979_FB1B;
        const PIECES: [&str; 14] = ["=", "\n", "\r\n", "★", "常", "a", "\u{1F600}", " ", "\u{061C}", "\u{200D}", "\u{FEFF}", "\t", "\u{2028}", "\u{FE0F}"];
        let (mut r, mut at) = (Rng(SEED), Round(SEED, 0));
        let (mut menus, mut cells, mut full) = (0u32, 0usize, 0u32);
        for i in 0..4_000 {
            at.1 = i;
            let mut b: Vec<u8> = Vec::new();
            match r.below(8) {
                0 => b.extend((0..r.below(200)).map(|_| r.next() as u8)),
                // One long category, and many short ones.
                1 => b.extend(format!("長={}", "★☆".repeat(r.below(600))).bytes()),
                2 => (0..r.below(100)).for_each(|n| b.extend(format!("n{n}=★\n").bytes())),
                _ => (0..r.below(300)).for_each(|_| b.extend(PIECES[r.below(PIECES.len())].bytes())),
            }
            if !b.is_empty() && r.below(4) == 0 {
                let i = r.below(b.len());
                b[i] ^= 1 << r.below(8);
            }
            let Some(m) = SymbolMenu::parse(&b) else {
                assert!(std::str::from_utf8(&b).is_err(), "only a file that is not UTF-8, or too long, is refused");
                continue;
            };
            menus += 1;
            assert!(m.entries.len() <= MAX_ENTRIES && m.entries.iter().all(|e| e.items.len() <= MAX_ITEMS && (1..=MAX_NAME_CHARS).contains(&e.name.chars().count())));
            full += u32::from(m.entries.len() == MAX_ENTRIES || m.entries.iter().any(|e| e.items.len() == MAX_ITEMS));
            let cats = m.to_keypad_categories();
            assert!(cats.iter().flat_map(|c| &c.items_utf16).all(|u| crate::symbol_utf16_ok(u)), "every cell can be inserted");
            cells += cats.iter().map(|c| c.items_utf16.len()).sum::<usize>();
        }
        assert!(menus > 2_000 && cells > 20_000 && full > 100, "{menus} menus, {cells} cells, {full} at a limit");
    }
}
