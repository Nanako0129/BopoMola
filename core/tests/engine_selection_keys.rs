//! `set_selection_keys` (docs/spec/keys-and-composition.md §4.1.6): `asdfghjkl` pick cells 1-9 where the digits do. Every expectation is the digit's own result
//! on an engine without the setting, so the letters cannot drift from the digits. Which keys count as letters is read from `candidate_keys`, the field the
//! shells draw the labels by: a label that does not match what the key does fails here. Output holds input text and has no Debug: compare with `assert!(a == b)`.
use core::digits::DigitTable;
use core::engine::*;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn root() -> PathBuf {
    std::env::var_os("SHANJIE_TEST_ROOT")
        .map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf(), PathBuf::from)
}

struct Shared {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
    table: Arc<DigitTable>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let lm = Lm::load_indexed_for_profile(&root().join("data/lm/bigram.sjlm"), core::lm::LmIdxFrom::Beside, core::lm::Profile::Chat).unwrap();
        let dir = root().join("data/lexicon");
        let (lex, pack_text) = load_lexicon_packs(&dir, None).unwrap();
        let overlay = capping_overlay(&dir, &pack_text).unwrap();
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        let table = load_digit_table(&lex, &dir).expect("digits.tsv");
        Shared { lex, lm: Arc::new(lm), capped, table }
    })
}

/// Written out here, not `core::engine::SELECT_LETTERS`: a change of the order there has to fail.
const LETTERS: &str = "asdfghjkl";

const MENU: &str = "⋯\n※\n常用=，、。．\n括號=（）「」〔〕\n數字=〇一二三\n";

#[derive(Clone, Copy)]
struct Setup {
    layout: Layout,
    scheme: u32,
    vertical: bool,
}

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "layout {} scheme {} vertical {}", self.layout as u32, self.scheme, self.vertical)
    }
}

fn eng(s: Setup, letters: bool) -> Engine {
    let d = shared();
    let mut e = Engine::with_lexicon(d.lex.clone(), s.layout);
    e.set_lm(d.lm.clone(), d.capped.clone());
    e.set_digit_table(Some(d.table.clone()));
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    assert!(e.set_symbol_menu(MENU.as_bytes()));
    e.set_symbol_menu_enabled(true).unwrap();
    assert!(e.set_key_scheme(s.scheme).unwrap().is_some());
    e.set_candidate_vertical(s.vertical).unwrap();
    e.set_vertical_expand(true).unwrap();
    if letters {
        e.set_letter_select(true).unwrap();
    }
    e
}

fn zhuyin() -> Vec<Setup> {
    let mut v = Vec::new();
    for layout in [Layout::Standard, Layout::Eten] {
        for scheme in 0..3 {
            for vertical in [false, true] {
                v.push(Setup { layout, scheme, vertical });
            }
        }
    }
    v
}

/// The digit a letter stands for.
fn digit(c: char) -> Option<char> {
    LETTERS.find(c).map(|i| (b'1' + i as u8) as char)
}

/// Two engines given the same input, `a` with the setting on and `b` without it.
struct Pair {
    a: Engine,
    b: Engine,
    last: Output,
    scheme: u32,
    layout: Layout,
    /// A list with a selection has the letters for labels: the Zhuyin layouts outside the ASCII state.
    labelled: bool,
    picked: usize,
}

impl Pair {
    fn new(s: Setup) -> Pair {
        let mut a = eng(s, true);
        let last = a.set_letter_select(true).unwrap();
        Pair { a, b: eng(s, false), last, scheme: s.scheme, layout: s.layout, labelled: matches!(s.layout, Layout::Standard | Layout::Eten), picked: 0 }
    }

    /// `key` to `a`; to `b` the same key, or its digit when `a`'s labels were the letters and `key` is one of them.
    fn key(&mut self, key: Key, at: &str) -> &Output {
        let mut other = key;
        if self.last.candidate_keys == 1 && key.kind == KeyKind::Char && key.modifiers == 0 {
            if let Some(d) = digit(key.ch) {
                other.ch = d;
                self.picked += 1;
            }
        }
        let mut a = self.a.key(key).unwrap();
        let b = self.b.key(other).unwrap();
        assert!(b.candidate_keys == 0, "{at}: letters labelled with the setting off");
        let labels = std::mem::take(&mut a.candidate_keys);
        assert!(a == b, "{at}: the letter and its digit differ");
        assert!(labels <= 1 && (labels == 1) == (a.selected.is_some() && self.labelled), "{at}: labels without a selection, or a selection without labels");
        a.candidate_keys = labels;
        self.last = a;
        &self.last
    }

    fn typ(&mut self, s: &str, at: &str) {
        for c in s.chars() {
            self.key(if c == ' ' { Key::new(KeyKind::Space) } else { Key::ch(c, 0) }, at);
        }
    }
}

fn hello(l: Layout) -> &'static str {
    if l == Layout::Eten { "ne3hz3" } else { "su3cl3" }
}

/// ㄕˋ, more homophones than three pages.
fn shi(l: Layout) -> &'static str {
    if l == Layout::Eten { "/4" } else { "g4" }
}

/// Every key from every kind of list: the collapsed and the expanded window, both levels of the symbol menu, the entered prediction row.
#[test]
fn each_letter_does_what_its_digit_does_in_every_list() {
    for s in zhuyin() {
        type Reach = fn(&mut Pair, &str, &str);
        let lists: [(&str, Reach); 5] = [
            ("window", |p, w, at| {
                p.typ(w, at);
                p.key(Key::new(KeyKind::Down), at);
            }),
            ("expanded", |p, _, at| {
                p.typ(shi(p.layout), at);
                p.key(Key::new(KeyKind::Down), at);
                // Three columns with Tab in key scheme 1's vertical window, the grid with Down in a horizontal one; else Down only moves.
                p.key(Key::new(if p.last.vertical == 1 && p.scheme == 1 { KeyKind::Tab } else { KeyKind::Down }), at);
                assert!(p.last.columns > 0 || (p.last.vertical == 1 && p.scheme != 1), "{at}: not expanded");
            }),
            ("menu", |p, _, at| {
                p.key(Key::ch('`', 0), at);
            }),
            ("submenu", |p, _, at| {
                p.key(Key::ch('`', 0), at);
                p.key(Key::ch('3', 0), at);
            }),
            ("row", |p, w, at| {
                p.typ(w, at);
                p.key(Key::new(KeyKind::Tab), at);
            }),
        ];
        for (name, reach) in lists {
            for c in LETTERS.chars() {
                let at = format!("{s:?} {name} {c}");
                let mut p = Pair::new(s);
                reach(&mut p, hello(s.layout), &at);
                assert!(p.last.candidate_keys == 1 && p.last.selected.is_some(), "{at}: the list is not open");
                let before = p.last.clone();
                p.key(Key::ch(c, 0), &at);
                assert_eq!(p.picked, 1, "{at}");
                // The digit could leak into the composition on both sides: check the pick itself. A grid is numbered in the selection's row.
                let first = if before.columns > 0 { before.selected.unwrap() / 9 * 9 } else { 0 };
                match before.candidates.get(first + LETTERS.find(c).unwrap()) {
                    Some(_) if name == "menu" && p.last.selected.is_some() => assert!(p.last.candidates != before.candidates, "{at}: no second level"),
                    Some(want) => assert!(p.last.preedit.contains(want.as_str()) && p.last.selected.is_none(), "{at}: not the cell's text"),
                    None => assert!(p.last == before, "{at}: a missing cell changes nothing"),
                }
                p.key(Key::new(KeyKind::Enter), &at);
            }
        }
    }
}

/// Random typing: the letters differ from the digits nowhere, and a letter outside a list is the same Zhuyin key it was.
#[test]
fn random_keys_give_the_same_outputs_as_the_digits() {
    let mut picked = 0;
    for (n, s) in zhuyin().into_iter().enumerate() {
        let mut p = Pair::new(s);
        // Every other setup leaves the prediction row to the shell's background run, as Windows and Linux do.
        for e in [&mut p.a, &mut p.b] {
            e.set_pred_async(n % 2 == 1);
        }
        let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (n as u64 + 1);
        for i in 0..400 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let r = (x >> 20) as usize;
            let at = format!("{s:?} step {i}");
            match x % 16 {
                0..=3 => p.typ(hello(s.layout), &at),
                4 | 5 => p.typ(shi(s.layout), &at),
                6..=8 => {
                    let c = LETTERS.as_bytes()[r % 9] as char;
                    p.key(Key::ch(c, 0), &at);
                }
                9 | 10 => {
                    p.key(Key::new(KeyKind::Down), &at);
                }
                11 => {
                    p.key(Key::ch((b'1' + (r % 9) as u8) as char, 0), &at);
                }
                12 => {
                    p.key(Key::ch(['`', ',', 'G', 'q'][r % 4], if r % 4 == 2 { MOD_SHIFT } else { 0 }), &at);
                }
                _ => {
                    let kinds =
                        [KeyKind::Space, KeyKind::Tab, KeyKind::Left, KeyKind::Right, KeyKind::Up, KeyKind::Esc, KeyKind::Enter, KeyKind::Backspace, KeyKind::Home];
                    p.key(Key::new(kinds[r % kinds.len()]), &at);
                }
            }
        }
        picked += p.picked;
    }
    assert!(picked > 100, "only {picked} letters picked: the walk no longer reaches the lists");
}

#[test]
fn the_digits_keep_picking_and_modifiers_change_nothing() {
    for s in zhuyin() {
        let at = format!("{s:?}");
        for key in [
            Key::ch('2', 0),
            Key { kind: KeyKind::Keypad, ch: '2', modifiers: 0 },
            Key::ch('s', MOD_SHIFT),
            Key::ch('s', MOD_CONTROL),
            Key::ch('s', MOD_OPTION),
            Key::ch('s', MOD_COMMAND),
            Key::ch('s', MOD_CAPSLOCK),
            Key::ch('q', 0),
            Key::ch(';', 0),
        ] {
            let mut p = Pair::new(s);
            p.typ(hello(s.layout), &at);
            p.key(Key::new(KeyKind::Down), &at);
            assert!(p.last.candidate_keys == 1);
            // `Pair::key` sends `b` the same key: only the bare letters are translated.
            p.key(key, &at);
            assert_eq!(p.picked, 0);
        }
    }
}

/// The row shown but not entered has no numbers: a letter there is the Zhuyin key it always was.
#[test]
fn a_passive_prediction_row_leaves_the_letters_to_typing() {
    let s = Setup { layout: Layout::Standard, scheme: 0, vertical: false };
    let mut p = Pair::new(s);
    p.typ("su3cl3", "row");
    assert!(!p.last.candidates.is_empty() && p.last.selected.is_none(), "the passive row is shown");
    assert_eq!(p.last.candidate_keys, 0);
    let before = p.last.preedit.clone();
    let o = p.key(Key::ch('a', 0), "row");
    assert_eq!(o.preedit, format!("{before}ㄇ"));
}

/// An English run's completion row: a letter goes on typing the run until Tab enters the row, then it picks.
#[test]
fn an_english_completion_row_takes_letters_only_once_entered() {
    let s = Setup { layout: Layout::Standard, scheme: 0, vertical: false };
    let mut p = Pair::new(s);
    for (c, m) in [('d', MOD_SHIFT), ('i', 0)] {
        p.key(Key::ch(c, m), "run");
    }
    assert!(!p.last.candidates.is_empty() && p.last.selected.is_none(), "the completion row is shown");
    p.key(Key::ch('s', 0), "run");
    assert_eq!((p.picked, p.last.candidate_keys, p.last.preedit.to_lowercase().as_str()), (0, 0, "dis"));
    assert!(!p.last.candidates.is_empty(), "completions of the longer run");
    p.key(Key::new(KeyKind::Tab), "run");
    assert_eq!(p.last.candidate_keys, 1);
    let want = p.last.candidates[0].clone();
    p.key(Key::ch('a', 0), "run");
    assert!(p.picked == 1 && p.last.preedit.contains(&want));
}

/// Key scheme 1's backtick leader has no window: the letters after it are the leader's.
#[test]
fn the_backtick_leader_keeps_its_letters() {
    for layout in [Layout::Standard, Layout::Eten] {
        for c in LETTERS.chars() {
            let mut p = Pair::new(Setup { layout, scheme: 1, vertical: true });
            for e in [&mut p.a, &mut p.b] {
                e.set_symbol_menu_enabled(false).unwrap();
            }
            p.key(Key::ch('`', 0), "leader");
            assert_eq!((p.last.preedit.as_str(), p.last.candidate_keys), ("`", 0));
            p.key(Key::ch(c, 0), "leader");
            assert_eq!(p.picked, 0);
        }
    }
}

/// English by a tapped Shift: the letters are text, whatever is open.
#[test]
fn the_ascii_state_types_the_letters() {
    for layout in [Layout::Standard, Layout::Eten] {
        let mut p = Pair::new(Setup { layout, scheme: 0, vertical: false });
        p.typ(hello(layout), "ascii");
        p.key(Key::new(KeyKind::Down), "ascii");
        assert_eq!(p.last.candidate_keys, 1);
        p.last = p.a.set_ascii(true).unwrap();
        p.b.set_ascii(true).unwrap();
        p.labelled = false;
        assert_eq!(p.last.candidate_keys, 0);
        for c in LETTERS.chars() {
            p.key(Key::ch(c, 0), "ascii");
            assert_eq!((p.picked, p.last.candidate_keys), (0, 0));
        }
    }
}

/// `pick` and `page` report the labels like a key does, and a row the shell computes in the background is never numbered before it is entered.
#[test]
fn every_other_output_carries_the_labels() {
    let s = Setup { layout: Layout::Standard, scheme: 1, vertical: true };
    let mut e = eng(s, true);
    for c in "su3cl3".chars() {
        e.key(Key::ch(c, 0)).unwrap();
    }
    e.key(Key::new(KeyKind::Down)).unwrap();
    let o = e.page(1).unwrap().expect("a window to page");
    assert!(o.selected.is_some() && o.candidate_keys == 1, "page");
    let o = e.pick(o.first as usize).unwrap().expect("in the list");
    assert!(o.selected.is_none() && o.candidate_keys == 0, "pick");
}

/// In shuangpin and pinyin the list is up while the letters are typed.
#[test]
fn the_other_layouts_ignore_the_setting() {
    for layout in [Layout::Flypy, Layout::Pinyin] {
        for scheme in 0..3 {
            let mut p = Pair::new(Setup { layout, scheme, vertical: true });
            for c in "nihkasdfghjkl1".chars() {
                p.key(Key::ch(c, 0), "typing");
                assert_eq!(p.last.candidate_keys, 0);
            }
        }
    }
}

/// The labels of an open window follow the setting, and nothing else in the snapshot moves; `reset` keeps the setting.
#[test]
fn switching_relabels_an_open_window_and_survives_reset() {
    let s = Setup { layout: Layout::Standard, scheme: 1, vertical: true };
    let mut e = eng(s, false);
    let mut o = None;
    for c in "su3".chars() {
        o = Some(e.key(Key::ch(c, 0)).unwrap());
    }
    assert_eq!(o.unwrap().candidate_keys, 0);
    let open = e.key(Key::new(KeyKind::Down)).unwrap();
    assert!(open.selected == Some(0) && open.candidate_keys == 0);
    let mut on = e.set_letter_select(true).unwrap();
    assert_eq!(on.candidate_keys, 1);
    on.candidate_keys = 0;
    assert!(on == open, "only the labels change");
    let want = open.candidates[1].clone();
    assert!(e.key(Key::ch('s', 0)).unwrap().preedit == want, "`s` picks the second");
    e.reset(ResetMode::Discard);
    for c in "su3".chars() {
        e.key(Key::ch(c, 0)).unwrap();
    }
    assert_eq!(e.key(Key::new(KeyKind::Down)).unwrap().candidate_keys, 1);
    assert_eq!(e.set_letter_select(false).unwrap().candidate_keys, 0);
}
