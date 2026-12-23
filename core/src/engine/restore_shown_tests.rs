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
    ];
    for c in cases {
        let (syls, path) = words(c.before.0, c.before.1);
        e.generation = next_generation();
        e.cap = Some(CapSnap { path, syls, generation: e.generation, frozen: Vec::new() });
        let (syls, path) = words(c.now.0, c.now.1);
        e.generation = next_generation();
        e.cursor = c.cursor;
        let text: Vec<&str> = c.now.1.split(' ').collect();
        let mut fixed = |start: usize, end: usize, word: &str| {
            let mut f = Fixed::frozen(start, end, word.to_string());
            f.frozen = false;
            e.fixed.push(f);
        };
        if let Some((a, b)) = c.user {
            fixed(a, b, text[text.len() - 1]);
        }
        let mut at = 0;
        for (word, n) in &path {
            if syls[at].starts_with(PUNCT_PREFIX) {
                fixed(at, at + 1, word);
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
