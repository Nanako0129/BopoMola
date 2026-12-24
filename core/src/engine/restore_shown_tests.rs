//! docs/spec/keys-and-composition.md §7.1, `restore_shown` alone: what was shown before the key, what the key's last decode has, and what is sent. The
//! shipped-model tests are in `core/tests/engine_cap.rs`.
use super::*;

/// A syllable per character of the words, `x1`, `x2`, ... by its place in `units`; words are split by spaces.
struct Case {
    what: &'static str,
    /// (units, words) before the key and now. A unit that starts with `_punct_` is a mark or a token.
    before: (&'static str, &'static str),
    now: (&'static str, &'static str),
    /// Where the cursor is now.
    cursor: usize,
    /// The word the user fixed: (start, end) in units now.
    user: Option<(usize, usize)>,
    want: &'static str,
}

fn words(units: &str, text: &str) -> (Vec<String>, Vec<(String, usize)>) {
    let units: Vec<String> = units.split(' ').map(String::from).collect();
    let mut at = 0;
    let path = text.split(' ').map(|w| {
        let n = if units[at].starts_with(PUNCT_PREFIX) { 1 } else { w.chars().count() };
        at += n;
        (w.to_string(), n)
    });
    let path: Vec<_> = path.collect();
    assert_eq!(at, units.len(), "premise: {text:?} covers {units:?}");
    (units, path)
}

#[test]
fn what_was_shown_goes_back() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut e = Engine::new(&dir.join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&dir.join("data/lm/bigram.sjlm")).unwrap();
    let cases = [
        Case { what: "a mark at the end", before: ("a b c", "程式 碼"), now: ("a b c _punct_，", "城市 馬 ，"), cursor: 4, user: None, want: "程式 碼 ，" },
        Case { what: "a mark of two characters in front", before: ("_punct_… a b", "…… 程式"), now: ("_punct_… a b _punct_ok", "…… 城市 ok"), cursor: 4, user: None, want: "…… 程式 ok" },
        Case { what: "one word of the new syllable and all of the word before it", before: ("a b", "再 甚"), now: ("a b c", "在 什麼"), cursor: 3, user: None, want: "再 什麼" },
        Case { what: "a word that takes only a part of the one before it", before: ("a b", "程式"), now: ("a b c", "城 市場"), cursor: 3, user: None, want: "程式 場" },
        Case { what: "the same on the right", before: ("b c", "市場"), now: ("a b c", "城市 長"), cursor: 1, user: None, want: "城 市場" },
        Case { what: "a mark inside a word", before: ("a b c", "他 身手"), now: ("a b _punct_， c", "她 深 ， 熟"), cursor: 3, user: None, want: "他 身 ， 手" },
        Case { what: "a syllable among equal ones", before: ("a a a", "他 她 牠"), now: ("a a a a", "它 塌 它 它"), cursor: 2, user: None, want: "他 塌 她 牠" },
        Case { what: "a pick over the end of a shown word", before: ("a b", "很名"), now: ("a b c", "狠 明天"), cursor: 3, user: Some((1, 3)), want: "很 明天" },
        Case { what: "a pick that changes no syllable", before: ("a b", "很名"), now: ("a b", "狠 明"), cursor: 2, user: Some((1, 2)), want: "很 明" },
        Case { what: "two units", before: ("a b", "程式"), now: ("a b _punct_Ab _punct_，", "城市 Ab ，"), cursor: 4, user: None, want: "程式 Ab ，" },
        Case { what: "an unfinished word turned into digits", before: ("a b", "好 吧"), now: ("a _punct_8 _punct_1", "號 8 1"), cursor: 3, user: None, want: "好 8 1" },
        Case { what: "a mixed word the correction had taken apart", before: ("_punct_a b c d", "a 面試 是"), now: ("_punct_a b c d _punct_2", "A 面試 事 2"), cursor: 5, user: None, want: "a 面試 是 2" },
        Case { what: "a mixed word only the correction had", before: ("_punct_p b c", "P 圖 全"), now: ("_punct_p b c _punct_2", "p 圖 權 2"), cursor: 4, user: None, want: "P 圖 全 2" },
        Case { what: "a run in front of a word of two characters, the second put back", before: ("a b", "不道"), now: ("_punct_x a b", "X 不到"), cursor: 1, user: None, want: "x 不道" },
        Case { what: "a run in front of the table's word", before: ("a b", "不到"), now: ("_punct_x a b", "X 不到"), cursor: 1, user: None, want: "X 不到" },
        Case { what: "a token that becomes a part of a mixed word", before: ("_punct_t", "t"), now: ("_punct_t b", "T 恤"), cursor: 2, user: None, want: "T 恤" },
    ];
    for c in cases {
        let (syls, path) = words(c.before.0, c.before.1);
        e.generation = next_generation();
        e.cap = Some(CapSnap { path, syls, generation: e.generation, frozen: Vec::new() });
        let (syls, path) = words(c.now.0, c.now.1);
        e.generation = next_generation();
        e.cursor = c.cursor;
        let text: Vec<&str> = c.now.1.split(' ').collect();
        // A token whose word is not what was typed has the writing of the mixed-word table.
        let mut fixed = |start: usize, end: usize, word: &str, typed: Option<&str>| {
            let mut f = Fixed::frozen(start, end, word.to_string());
            f.frozen = false;
            f.own = typed.filter(|t| *t != word).map(String::from);
            e.fixed.push(f);
        };
        if let Some((a, b)) = c.user {
            fixed(a, b, text[text.len() - 1], None);
        }
        let mut at = 0;
        for (word, n) in &path {
            if syls[at].starts_with(PUNCT_PREFIX) {
                fixed(at, at + 1, word, syls[at].strip_prefix(PUNCT_PREFIX));
            }
            at += n;
        }
        e.path = path.into_iter().map(|(word, syllables)| PathWord { word, lp: -1.0, sinit: false, is_punct: false, delta: 0.0, syllables, mixed: false }).collect();
        e.syls = syls;
        e.display = c.now.1.replace(' ', "");
        e.restore_shown();
        let got: Vec<&str> = e.path.iter().map(|w| w.word.as_str()).collect();
        assert_eq!(got.join(" "), c.want, "{}", c.what);
        assert_eq!(e.path.iter().map(|w| w.syllables).sum::<usize>(), e.syls.len(), "{}: every unit once", c.what);
        assert_eq!(e.display, c.want.replace(' ', ""), "{}", c.what);
        e.clear_all();
    }
}

/// No call leaves what it kept (`CapSnap` holds the text shown): not one that picks nothing, not a setting, not a send. A later `reset` would take it
/// for what is shown.
#[test]
fn no_call_leaves_what_it_kept() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut e = Engine::new(&dir.join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&dir.join("data/lm/bigram.sjlm")).unwrap();
    let ch = |c| Key::ch(c, 0);
    type Call = (&'static str, fn(&mut Engine));
    let calls: [Call; 14] = [
        ("a key", |e| drop(e.key(Key::ch('s', 0)).unwrap())),
        ("a click on nothing", |e| assert!(e.pick(usize::MAX).unwrap().is_none())),
        ("a click on nothing, in the window", |e| {
            e.key(Key::new(KeyKind::Down)).unwrap();
            assert!(e.cands.is_some() && e.pick(usize::MAX).unwrap().is_none(), "premise: an open window");
        }),
        ("a click in the window", |e| {
            e.key(Key::new(KeyKind::Down)).unwrap();
            assert!(e.pick(0).unwrap().is_some());
        }),
        ("a symbol", |e| drop(e.insert_symbol("！").unwrap().unwrap())),
        ("the ASCII state", |e| drop(e.set_ascii(true).unwrap())),
        ("the ASCII state, digits open", |e| {
            e.key(Key::ch('2', 0)).unwrap();
            e.set_ascii(true).unwrap();
        }),
        ("English off, a run open", |e| {
            e.key(Key::ch('A', MOD_SHIFT)).unwrap();
            assert!(!e.run.is_empty(), "premise: a run");
            e.set_english(false).unwrap();
        }),
        ("English off, digits open", |e| {
            e.key(Key::ch('2', 0)).unwrap();
            e.set_english(false).unwrap();
        }),
        ("abbreviations on, a run open", |e| {
            e.key(Key::ch('A', MOD_SHIFT)).unwrap();
            e.set_abbreviation(true).unwrap();
        }),
        ("Enter", |e| drop(e.key(Key::new(KeyKind::Enter)).unwrap())),
        ("Enter, a run open", |e| {
            e.key(Key::ch('A', MOD_SHIFT)).unwrap();
            e.key(Key::new(KeyKind::Enter)).unwrap();
        }),
        ("reset, digits open", |e| {
            e.key(Key::ch('2', 0)).unwrap();
            e.reset(ResetMode::Commit);
        }),
        ("Esc", |e| drop(e.key(Key::new(KeyKind::Esc)).unwrap())),
    ];
    for units in [3, 60] {
        for (what, call) in calls {
            e.reset(ResetMode::Discard);
            e.set_ascii(false).unwrap();
            e.set_abbreviation(false).unwrap();
            e.set_english(true).unwrap();
            for key in std::iter::repeat_n([ch('s'), ch('u'), ch('3')], units).flatten() {
                e.key(key).unwrap();
            }
            assert_eq!(e.syls.len(), units, "premise");
            call(&mut e);
            assert!(e.cap.is_none(), "{what}, {units} units");
        }
    }
}
