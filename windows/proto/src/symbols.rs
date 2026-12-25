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

/// The character keys of a keypad board, top row first: every slot of a page is one of them, in this order.
/// `` ` `` is left out: it pins the keypad.
pub const KEYPAD_ROWS: [&str; 4] = ["1234567890-=", "QWERTYUIOP[]\\", "ASDFGHJKL;'", "ZXCVBNM,./"];
/// Number of keys in [`KEYPAD_ROWS`], and so of slots in a page.
pub const KEYPAD_SLOTS: usize = 46;

/// One board of a keypad tab: what each key types (`None`: the key has no symbol on this page). No `Debug`, R2.
#[derive(Clone, PartialEq, Eq)]
pub struct KeypadPage {
    /// `KEYPAD_SLOTS` entries in the order of [`KEYPAD_ROWS`].
    pub slots: Vec<Option<Vec<u16>>>,
}

/// One keypad category tab ready for UTF-16 rendering and insertion (no `Debug`, R2). `pages` is never empty.
#[derive(Clone, PartialEq, Eq)]
pub struct KeypadCategory {
    pub name_utf16: Vec<u16>,
    pub pages: Vec<KeypadPage>,
}

/// How a tab gets its pages.
enum Fill {
    /// One page written out, one string per row of [`KEYPAD_ROWS`]; a space leaves the key empty.
    Board([&'static str; 4]),
    /// The symbols of these file categories in file order, from the first key on, over as many pages as they need.
    Seq(&'static [&'static str]),
}

struct TabSpec {
    name: &'static str,
    /// The file categories this tab stands for. A symbol of them that no page shows is added on a page at the end of the tab.
    owns: &'static [&'static str],
    fills: &'static [Fill],
}

/// The file category whose symbols, with the file's top-level symbols, the first tab stands for.
const COMMON: &str = "常用符號";

/// The keypad tabs (docs/spec/windows-tip.md §3.16). The names on the left of `=` in `chewing-symbols.dat` are the keys; the file is
/// shared with the core's symbol menu on every platform, so it is not edited for this.
const TABS: [TabSpec; 12] = [
    TabSpec {
        name: "常用",
        owns: &[COMMON],
        // By the mark on the key cap where there is one: `1` ！, `,` ，, `/` ？, `[` 「.
        fills: &[Fill::Board([
            "！＠＃＄％⋯＆＊（）—～",
            "‘’“”〝〞‵′〃※「」、",
            "《》〈〉【】『』·；：",
            "．×‧‥˙﹐﹒，。？",
        ])],
    },
    TabSpec {
        name: "括號",
        owns: &["左右括號", "上下括號"],
        // The vertical form is one row below the horizontal one, on the key with the same number in its row.
        fills: &[Fill::Board([
            "（）「」『』〔〕【】《》",
            "︵︶﹁﹂﹃﹄︹︺︻︼︽︾",
            "〈〉｛｝﹙﹚﹛﹜﹝﹞",
            "︿﹀︷︸",
        ])],
    },
    TabSpec {
        name: "數學",
        owns: &["數學符號", "希臘字母"],
        // Greek letters by sound or shape, as on a Greek keyboard: `A` α, `P` π, `W` stays empty and `V` is ω.
        fills: &[
            Fill::Seq(&["數學符號"]),
            Fill::Board(["", "  ερτυθιοπ", "ασδφγηξκλ", "ζχψωβνμ"]),
            Fill::Board(["", "  ΕΡΤΥΘΙΟΠ", "ΑΣΔΦΓΗΞΚΛ", "ΖΧΨΩΒΝΜ"]),
        ],
    },
    TabSpec { name: "圖形", owns: &["特殊圖形", "Unicode"], fills: &[Fill::Seq(&["特殊圖形", "Unicode"])] },
    TabSpec {
        name: "框線",
        owns: &["單線框", "雙線框", "線段", "填色方塊"],
        fills: &[Fill::Seq(&["單線框", "雙線框"]), Fill::Seq(&["線段"]), Fill::Seq(&["填色方塊"])],
    },
    TabSpec { name: "表情", owns: &["表情與情緒"], fills: &[Fill::Seq(&["表情與情緒"])] },
    TabSpec { name: "人物", owns: &["人物與身體"], fills: &[Fill::Seq(&["人物與身體"])] },
    TabSpec { name: "自然", owns: &["動物、大自然", "天象與天氣"], fills: &[Fill::Seq(&["動物、大自然", "天象與天氣"])] },
    TabSpec { name: "飲食", owns: &["飲食"], fills: &[Fill::Seq(&["飲食"])] },
    TabSpec { name: "活動", owns: &["節慶與活動", "時間"], fills: &[Fill::Seq(&["節慶與活動", "時間"])] },
    TabSpec { name: "物品", owns: &["物品"], fills: &[Fill::Seq(&["物品"])] },
    TabSpec { name: "標誌", owns: &["符號與標示"], fills: &[Fill::Seq(&["符號與標示"])] },
];

fn utf16_symbol(s: &str) -> Option<Vec<u16>> {
    let u: Vec<u16> = s.encode_utf16().collect();
    crate::symbol_utf16_ok(&u).then_some(u)
}

/// `symbols` over as many pages as they need, from the first key of each on.
fn seq_pages(symbols: &[&str]) -> Vec<KeypadPage> {
    let units: Vec<Vec<u16>> = symbols.iter().filter_map(|s| utf16_symbol(s)).collect();
    units
        .chunks(KEYPAD_SLOTS)
        .map(|c| {
            let mut slots: Vec<Option<Vec<u16>>> = c.iter().cloned().map(Some).collect();
            slots.resize(KEYPAD_SLOTS, None);
            KeypadPage { slots }
        })
        .collect()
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

    /// The keypad tabs with their boards ([`TABS`]). Every symbol of the file is on some page: a symbol a written-out board lacks goes on
    /// a page at the end of its tab, and a category [`TABS`] does not know becomes a tab of its own at the end. A symbol the
    /// file lacks is not shown, and neither is a page or tab left empty.
    pub fn to_keypad_categories(&self) -> Vec<KeypadCategory> {
        use std::collections::HashSet;
        let leaves: Vec<&str> = self.entries.iter().filter(|e| e.items.is_empty()).map(|e| e.name.as_str()).collect();
        let items = |name: &str| -> Vec<&str> {
            self.entries.iter().filter(|e| e.name == name).flat_map(|e| e.items.iter().map(String::as_str)).collect()
        };
        let common: HashSet<&str> = items(COMMON).into_iter().chain(leaves.iter().copied()).collect();
        let in_file: HashSet<&str> =
            self.entries.iter().flat_map(|e| e.items.iter().map(String::as_str)).chain(leaves.iter().copied()).collect();
        let mut shown: HashSet<&str> = HashSet::new();
        let mut tabs: Vec<(&TabSpec, Vec<KeypadPage>)> = Vec::new();
        for spec in &TABS {
            let mut pages = Vec::new();
            let mut in_tab: HashSet<&str> = HashSet::new();
            for fill in spec.fills {
                match fill {
                    Fill::Board(rows) => {
                        let mut slots = Vec::with_capacity(KEYPAD_SLOTS);
                        for (keys, row) in KEYPAD_ROWS.iter().zip(rows) {
                            let mut marks = row.chars();
                            for _ in keys.chars() {
                                let mark = marks.next().and_then(|c| in_file.get(c.encode_utf8(&mut [0; 4]) as &str).copied());
                                slots.push(mark.and_then(|m| {
                                    shown.insert(m);
                                    utf16_symbol(m)
                                }));
                            }
                        }
                        if slots.iter().any(Option::is_some) {
                            pages.push(KeypadPage { slots });
                        }
                    }
                    Fill::Seq(names) => {
                        // What the first tab stands for (※) is not repeated, nor what an earlier category of this tab has (═).
                        let list: Vec<&str> =
                            names.iter().flat_map(|n| items(n)).filter(|s| !common.contains(s) && in_tab.insert(s)).collect();
                        shown.extend(list.iter().copied());
                        pages.extend(seq_pages(&list));
                    }
                }
            }
            tabs.push((spec, pages));
        }
        let mut cats = Vec::new();
        for (spec, mut pages) in tabs {
            let own = spec.owns.iter().flat_map(|n| items(n)).chain(leaves.iter().copied().filter(|_| spec.owns.contains(&COMMON)));
            let rest: Vec<&str> = own.filter(|s| shown.insert(s)).collect();
            pages.extend(seq_pages(&rest));
            if !pages.is_empty() {
                cats.push(KeypadCategory { name_utf16: spec.name.encode_utf16().collect(), pages });
            }
        }
        for entry in &self.entries {
            if !entry.items.is_empty() && !TABS.iter().any(|t| t.owns.contains(&entry.name.as_str())) {
                let list: Vec<&str> = entry.items.iter().map(String::as_str).collect();
                let pages = seq_pages(&list);
                if !pages.is_empty() {
                    cats.push(KeypadCategory { name_utf16: entry.name.encode_utf16().collect(), pages });
                }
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

    /// The symbol a key types on a page, as text.
    fn at(page: &KeypadPage, key: char) -> Option<String> {
        let i = KEYPAD_ROWS.concat().chars().position(|k| k == key).expect("a board key");
        page.slots[i].as_deref().map(String::from_utf16_lossy)
    }
    fn texts(cats: &[KeypadCategory]) -> Vec<String> {
        cats.iter().flat_map(|c| &c.pages).flat_map(|p| p.slots.iter().flatten()).map(|u| String::from_utf16_lossy(u)).collect()
    }
    fn names(cats: &[KeypadCategory]) -> Vec<String> {
        cats.iter().map(|c| String::from_utf16_lossy(&c.name_utf16)).collect()
    }

    #[test]
    fn shipped_chewing_symbols_dat_fills_12_tabs_and_loses_nothing() {
        use std::collections::BTreeSet;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        let bytes = std::fs::read(&path).expect("read data/lexicon/chewing-symbols.dat");
        let menu = SymbolMenu::parse(&bytes).expect("parse shipped chewing-symbols.dat");
        assert_eq!(menu.entries.len(), 22);
        assert_eq!(KEYPAD_ROWS.concat().chars().count(), KEYPAD_SLOTS);

        let cats = menu.to_keypad_categories();
        assert_eq!(names(&cats), ["常用", "括號", "數學", "圖形", "框線", "表情", "人物", "自然", "飲食", "活動", "物品", "標誌"]);
        // Symbols on each page. No tab ends in a page of leftovers: the written-out boards hold everything their categories have.
        let counts: Vec<Vec<usize>> =
            cats.iter().map(|c| c.pages.iter().map(|p| p.slots.iter().flatten().count()).collect()).collect();
        let want: [&[usize]; 12] = [
            &[46], &[38], &[31, 24, 24], &[46], &[45, 27, 21], &[46, 46, 46, 4], &[46, 46, 38], &[46, 46, 46, 22], &[46, 46, 35],
            &[46, 46, 6], &[46, 46, 46, 46, 25], &[46, 46, 46],
        ];
        assert_eq!(counts, want);
        assert!(cats.iter().flat_map(|c| &c.pages).all(|p| p.slots.len() == KEYPAD_SLOTS));

        let file: BTreeSet<String> = menu
            .entries
            .iter()
            .flat_map(|e| if e.items.is_empty() { vec![e.name.clone()] } else { e.items.clone() })
            .collect();
        let shown = texts(&cats);
        assert_eq!(file.len(), 1292);
        assert_eq!(shown.iter().cloned().collect::<BTreeSet<_>>(), file, "every symbol of the file, and only those");
        // Within a tab no symbol is there twice.
        for c in &cats {
            let t = texts(std::slice::from_ref(c));
            assert_eq!(t.iter().collect::<BTreeSet<_>>().len(), t.len(), "{}", String::from_utf16_lossy(&c.name_utf16));
        }

        let common = &cats[0].pages[0];
        for (key, mark) in [('1', "！"), ('0', "）"), ('6', "⋯"), ('[', "「"), ('\\', "、"), (',', "，"), ('.', "。"), ('/', "？"), ('Q', "‘")] {
            assert_eq!(at(common, key).as_deref(), Some(mark), "{key}");
        }
        let brackets = &cats[1].pages[0];
        for (h, v, marks) in [('1', 'Q', ("（", "︵")), ('4', 'R', ("」", "﹂")), ('=', ']', ("》", "︾"))] {
            assert_eq!((at(brackets, h).unwrap().as_str(), at(brackets, v).unwrap().as_str()), marks);
        }
        assert_eq!(at(brackets, '/'), None);
        // Greek letters are on the key of their sound or shape, the capital on the next page.
        let pairs: Vec<char> = "AαBβGγDδEεZζHηUθIιKκLλMμNνJξOοPπRρSσTτYυFφXχCψVω".chars().collect();
        assert_eq!(pairs.len(), 48);
        for p in pairs.chunks(2) {
            assert_eq!(at(&cats[2].pages[1], p[0]), Some(p[1].to_string()));
            assert_eq!(at(&cats[2].pages[2], p[0]), Some(p[1].to_uppercase().to_string()));
        }
        assert_eq!(at(&cats[2].pages[1], 'Q'), None);
    }

    #[test]
    fn a_changed_file_still_shows_every_symbol() {
        // A new symbol in a written-out category, a new top-level symbol and a category no tab knows; most categories are absent.
        let menu = SymbolMenu::parse("★\n常用符號=，☆\n左右括號=（）\n新類=甲乙\n".as_bytes()).unwrap();
        let cats = menu.to_keypad_categories();
        assert_eq!(names(&cats), ["常用", "括號", "新類"]);
        assert_eq!(cats[0].pages.len(), 2, "the board, then the page of what it lacks");
        assert_eq!(at(&cats[0].pages[0], ',').as_deref(), Some("，"));
        assert_eq!(at(&cats[0].pages[0], '1'), None, "a symbol the file lacks is not shown");
        assert_eq!((at(&cats[0].pages[1], '1').as_deref(), at(&cats[0].pages[1], '2').as_deref()), (Some("☆"), Some("★")));
        assert_eq!(at(&cats[2].pages[0], '2').as_deref(), Some("乙"));
        assert!(SymbolMenu::default().to_keypad_categories().is_empty());
    }

    fn entry_names(m: &SymbolMenu) -> Vec<&str> {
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
            assert_eq!(entry_names(&m), ["常用", "※"]);
            assert_eq!(m.entries[0].items, ["，", "、"]);
        }
        let mut full = "x=★\n".as_bytes().to_vec();
        full.resize(FILE_MAX, b'\n');
        assert_eq!(entry_names(&SymbolMenu::parse(&full).unwrap()), ["x"], "a file of exactly FILE_MAX bytes");
        full.push(b'\n');
        assert!(SymbolMenu::parse(&full).is_none());
        // A byte order mark makes the first line's name one that is skipped; the rest is read.
        assert_eq!(entry_names(&SymbolMenu::parse("\u{FEFF}常用=，\n括號=（）".as_bytes()).unwrap()), ["括號"]);
        assert_eq!(SymbolMenu::parse(b"a=b=c").unwrap().entries[0].items, ["b", "=", "c"]);
        for (n, taken) in [(MAX_NAME_CHARS, 1), (MAX_NAME_CHARS + 1, 0)] {
            let line = format!("{}=★", "名".repeat(n));
            assert_eq!(SymbolMenu::parse(line.as_bytes()).unwrap().entries.len(), taken, "a name of {n}");
        }
    }

    #[test]
    fn single_symbols_without_a_category_go_to_the_common_tab() {
        let cats = SymbolMenu::parse("⋯\n※".as_bytes()).unwrap().to_keypad_categories();
        assert_eq!(names(&cats), ["常用"]);
        let mut shown = texts(&cats);
        shown.sort();
        assert_eq!(shown, ["※", "⋯"]);
        assert!(SymbolMenu::default().to_keypad_categories().is_empty());
    }

    /// Whatever the file holds, the menu keeps its limits, every cell can be inserted and every symbol that can be is on some page.
    #[test]
    fn any_bytes_make_a_menu_within_its_limits() {
        use crate::tests::{Rng, Round};
        use std::collections::BTreeSet;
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
            for p in cats.iter().flat_map(|c| &c.pages) {
                assert!(p.slots.len() == KEYPAD_SLOTS && p.slots.iter().any(Option::is_some), "a page has a slot for each key and is not empty");
                assert!(p.slots.iter().flatten().all(|u| crate::symbol_utf16_ok(u)), "every cell can be inserted");
            }
            assert!(cats.iter().all(|c| !c.pages.is_empty()), "no tab is empty");
            let shown = texts(&cats);
            cells += shown.len();
            let file = m.entries.iter().flat_map(|e| if e.items.is_empty() { std::slice::from_ref(&e.name) } else { &e.items });
            let want: BTreeSet<&String> = file.filter(|s| utf16_symbol(s).is_some()).collect();
            assert!(shown.iter().collect::<BTreeSet<_>>() == want, "every symbol of the file, and only those");
        }
        assert!(menus > 2_000 && cells > 20_000 && full > 100, "{menus} menus, {cells} cells, {full} at a limit");
    }
}
