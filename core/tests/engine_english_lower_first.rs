//! `set_english_lower_first` (docs/spec/english-mixed.md §4.8): with it on, the letter of the Shift+letter that opens an English run is lower case, on the
//! screen and in what is sent; the run's keys stay as they were for the mixed-word split and row. Off (the default) nothing changes.
//!
//! Key script as in `engine_mixed.rs`: a single character is that keycap, `_` Space, `S-x` Shift, `C-x` Caps Lock, `Opt-BS` Option+Backspace.
use core::engine::*;
use core::learn::PUNCT_PREFIX;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
struct Shared {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}
fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
        let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm and classes.sjc (see engine_lm.rs)");
        let overlay = std::fs::read_to_string(root().join("data/lexicon/overlay-add.tsv")).unwrap();
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        Shared { lex, lm: Arc::new(lm), capped }
    })
}
/// As the App has it (the shipped tables of mixed and English words), the prediction row on.
fn engine(layout: Layout) -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), layout);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(20_000));
    e.set_learning(true);
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    assert!(e.set_mixed_words(&std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap()));
    assert!(e.load_auto_english(&root().join("data/lexicon/english.tsv")));
    e
}
fn on(layout: Layout) -> Engine {
    let mut e = engine(layout);
    e.set_english_lower_first(true).unwrap();
    e
}
fn key_of(tok: &str) -> Key {
    let with = |kind, modifiers| Key { kind, ch: '\0', modifiers };
    let last = |t: &str| t.chars().last().unwrap();
    match tok {
        "_" => Key::new(KeyKind::Space),
        "Enter" => Key::new(KeyKind::Enter),
        "Esc" => Key::new(KeyKind::Esc),
        "Tab" => Key::new(KeyKind::Tab),
        "BS" => Key::new(KeyKind::Backspace),
        "Left" => Key::new(KeyKind::Left),
        "Right" => Key::new(KeyKind::Right),
        "Down" => Key::new(KeyKind::Down),
        "S-Enter" => with(KeyKind::Enter, MOD_SHIFT),
        "Cmd-BS" => with(KeyKind::Backspace, MOD_COMMAND),
        "Opt-BS" => with(KeyKind::Backspace, MOD_OPTION),
        t if t.starts_with("S-") => Key::ch(last(t), MOD_SHIFT),
        t if t.starts_with("C-") => Key::ch(last(t), MOD_CAPSLOCK),
        t => {
            assert!(t.chars().count() == 1, "unknown token {t}");
            Key::ch(last(t), 0)
        }
    }
}
fn outputs(e: &mut Engine, script: &str) -> Vec<Output> {
    script.split_whitespace().map(|t| e.key(key_of(t)).unwrap()).collect()
}
fn run(e: &mut Engine, script: &str) -> Output {
    outputs(e, script).pop().expect("a script")
}
fn token(text: &str) -> String {
    format!("{PUNCT_PREFIX}{text}")
}

#[test]
fn off_is_the_default_and_changes_nothing() {
    let scripts = [
        "S-b u g _ Enter", "S-g i t h u b _ Enter", "S-a S-p S-i Enter", "S-k g j _ Enter", "S-k Tab Enter Enter", "S-b u BS BS S-c _ _ Enter", "S-w s u 3 Enter",
        "S-k Down Enter Enter", "g S-i t Enter", "S-b u Opt-BS S-c Enter",
    ];
    for (layout, name) in [(Layout::Standard, "standard"), (Layout::Flypy, "double pinyin")] {
        for s in scripts {
            let mut set = engine(layout);
            set.set_english_lower_first(true).unwrap();
            let o = set.set_english_lower_first(false).unwrap();
            assert!(o.handled && o.commit.is_empty() && o.preedit.is_empty());
            assert!(outputs(&mut set, s) == outputs(&mut engine(layout), s), "{name} {s}");
        }
    }
    assert_eq!(run(&mut engine(Layout::Standard), "S-b u g Enter").commit, "Bug");
}

#[test]
fn the_opening_letter_is_lower_case_and_the_writings_stay() {
    for (layout, name) in [(Layout::Standard, "standard"), (Layout::Flypy, "double pinyin")] {
        for (script, shown, sent) in [
            ("S-b u g", "bug", "bug"),
            ("S-a", "a", "a"),
            ("S-g i t h u b", "github", "GitHub"),
            ("S-m a c o s", "macos", "macOS"),
            // The writing the table has starts with a capital: what goes out is the table's, not the lower-cased letter again.
            ("S-n a n a k o", "nanako", "Nanako"),
            // Another upper-case letter in the run: the first is one again.
            ("S-a S-p S-i", "API", "API"),
            ("S-g i t S-h u b", "GitHub", "GitHub"),
        ] {
            for end in ["Enter", "S-Enter"] {
                let mut e = on(layout);
                let o = run(&mut e, script);
                assert_eq!(o.preedit, shown, "{name} {script}");
                assert_eq!((o.english_run_utf16_start, o.english_run_utf16_len), (0, shown.len() as u32), "{name} {script}");
                assert_eq!(run(&mut e, end).commit, sent, "{name} {script} {end}");
            }
            let mut e = on(layout);
            run(&mut e, script);
            let o = e.reset(ResetMode::Commit);
            assert_eq!(o.commit, sent, "{name} {script} reset");
            assert!(o.preedit.is_empty());
        }
        // The first letter follows the others key by key, both ways.
        let mut e = on(layout);
        let shown: Vec<String> = outputs(&mut e, "S-a S-p BS p S-i").into_iter().map(|o| o.preedit).collect();
        assert_eq!(shown, ["a", "AP", "a", "ap", "ApI"], "{name}");
    }
}

/// Every way a run ends: the text on the screen stays the text, and is the text sent.
#[test]
fn what_is_shown_is_what_is_sent_however_the_run_ends() {
    for (end, shown) in [("_", "bug"), ("S-,", "bug，"), ("Left", "bug"), ("Down", "bug"), ("S-/", "bug？")] {
        let mut e = on(Layout::Standard);
        run(&mut e, "S-b u g");
        let o = run(&mut e, end);
        assert_eq!(o.preedit, shown, "{end}");
        assert_eq!(e.syllables()[0], token("bug"), "{end}: the unit is the text too");
        assert_eq!(e.reset(ResetMode::Commit).commit, shown, "{end}");
    }
    // A tone key that splits: the head before the syllable (docs/spec/english-mixed.md §4.3).
    let mut e = on(Layout::Standard);
    assert_eq!(run(&mut e, "S-w s u").preedit, "wsu");
    let o = run(&mut e, "3");
    assert!(o.preedit.starts_with('w') && o.preedit.chars().count() == 2, "{}", o.preedit);
    assert_eq!(e.syllables(), [token("w"), "ㄋㄧˇ".to_string()]);
    assert_eq!(run(&mut e, "Enter").commit, o.preedit);
    // The settings that end a run, and the 33rd character. The run it starts is nobody's Shift+letter.
    let mut e = on(Layout::Standard);
    run(&mut e, "S-b u g");
    assert_eq!(e.set_english(false).unwrap().preedit, "bug");
    let mut e = on(Layout::Standard);
    run(&mut e, "S-b");
    for _ in 1..32 {
        run(&mut e, "u");
    }
    let o = run(&mut e, "S-x");
    assert_eq!(o.preedit, format!("b{}X", "u".repeat(31)));
    assert_eq!((o.english_run_utf16_start, o.english_run_utf16_len), (32, 1));
    // The keys of an unfinished syllable come before the letter: the letter is the one in lower case, wherever it is.
    let mut e = on(Layout::Standard);
    assert_eq!(run(&mut e, "g S-i").preedit, "gi");
    assert_eq!(run(&mut e, "Enter").commit, "gi");
}

#[test]
fn mixed_words_split_and_choose_as_before() {
    for (script, word) in [("S-k g j _", "K書"), ("S-t v m 4", "T恤")] {
        let (mut a, mut b) = (engine(Layout::Standard), on(Layout::Standard));
        let (x, y) = (run(&mut a, script), run(&mut b, script));
        assert!(x.preedit == word && y == x, "{script}: {} {}", x.preedit, y.preedit);
        assert_eq!(b.syllables(), a.syllables(), "{script}");
        assert_eq!(run(&mut b, "Enter").commit, word);
    }
    // The run's row: the mixed words are the same; an English completion goes on from the letter shown.
    let (mut a, mut b) = (engine(Layout::Standard), on(Layout::Standard));
    let (x, y) = (run(&mut a, "S-k"), run(&mut b, "S-k"));
    let han = |o: &Output| o.candidates.iter().filter(|w| !w.is_ascii()).cloned().collect::<Vec<_>>();
    assert!(x.preedit == "K" && y.preedit == "k" && han(&x).contains(&"K書".to_string()) && han(&x) == han(&y), "{:?} {:?}", x.candidates, y.candidates);
    let (x, y) = (run(&mut engine(Layout::Standard), "S-b u i l"), run(&mut on(Layout::Standard), "S-b u i l"));
    assert!(x.candidates.contains(&"Build".to_string()) && y.candidates.contains(&"build".to_string()), "{:?} {:?}", x.candidates, y.candidates);
    assert!(!y.candidates.iter().any(|w| w.starts_with("Buil")), "{:?}", y.candidates);
    // Chosen from the row and from the window Down opens on the run (the token is `k` by then).
    for enter in ["Tab", "Down"] {
        let mut e = on(Layout::Standard);
        let row = run(&mut e, "S-k").candidates;
        let at = row.iter().position(|w| w == "K書").unwrap();
        run(&mut e, enter);
        let o = run(&mut e, &(at + 1).to_string());
        assert_eq!(o.preedit, "K書", "{enter}");
        assert_eq!(run(&mut e, "Enter").commit, "K書", "{enter}");
    }
    // The English word a split took apart (docs/spec/english-mixed.md §4.3) comes back as it was shown.
    let mut e = on(Layout::Standard);
    let o = run(&mut e, "S-k a r a o k e _");
    assert_eq!(o.preedit, "K歌", "premise: the split took the word");
    assert_eq!(run(&mut e, "Down").candidates[..2], ["K歌", "karaoke"]);
    assert_eq!(run(&mut e, "2").preedit, "karaoke");
    // The window's list of writings starts with the text shown; choosing another one is the user's.
    let mut e = on(Layout::Standard);
    let o = run(&mut e, "S-z q x _ Down");
    assert_eq!(o.candidates, ["zqx", "Zqx", "ZQX"]);
    assert_eq!(run(&mut e, "2").preedit, "Zqx");
}

/// The known difference (docs/spec/english-mixed.md §4.8): a token in lower case reopens without its upper-case letter, so its keys no longer split.
#[test]
fn a_reopened_token_does_not_split() {
    let words = [false, true].map(|lower| {
        let mut e = engine(Layout::Standard);
        e.set_english_lower_first(lower).unwrap();
        assert_eq!(run(&mut e, "S-k g _ BS").preedit, if lower { "k" } else { "K" });
        run(&mut e, "g j _").preedit
    });
    assert_eq!(words, ["K書", "kgj"]);
}

/// Forgetting a learned mixed word in the window Down opened rebuilds the rows of the run, whose token is in lower case now.
#[test]
fn forgetting_in_the_window_keeps_the_mixed_rows() {
    let lists = [false, true].map(|lower| {
        let mut e = engine(Layout::Standard);
        e.set_english_lower_first(lower).unwrap();
        let at = run(&mut e, "S-k").candidates.iter().position(|w| w == "K歌").unwrap();
        run(&mut e, "Tab");
        run(&mut e, &(at + 1).to_string());
        assert_eq!(run(&mut e, "Enter").commit, "K歌");
        assert_eq!(run(&mut e, "S-k").candidates[0], "K歌", "premise: learned, {lower}");
        run(&mut e, "Down");
        run(&mut e, "Cmd-BS").candidates.into_iter().filter(|w| !w.is_ascii()).collect::<Vec<_>>()
    });
    assert!(lists[0].contains(&"K書".to_string()) && lists[0] == lists[1], "{lists:?}");
}

/// The mark goes with its letter: a later run that no Shift+letter opened keeps its letters.
#[test]
fn a_later_run_keeps_its_letters() {
    for gone in ["BS BS", "Esc", "Opt-BS"] {
        let mut e = on(Layout::Standard);
        run(&mut e, "S-b u");
        run(&mut e, gone);
        e.set_ascii(true).unwrap();
        assert_eq!(run(&mut e, "Q w").preedit, "Qw", "{gone}");
        assert_eq!(run(&mut e, "Enter").commit, "Qw", "{gone}");
    }
    // A writing picked in the window reopens as it stands (docs/spec/english-mixed.md §5.3).
    let mut e = on(Layout::Standard);
    run(&mut e, "S-z q x _ Down 2");
    assert_eq!(run(&mut e, "BS").preedit, "Zq");
    // So does a word chosen from the run's row: the run that listed it is gone, its mark too.
    let mut e = on(Layout::Standard);
    let at = run(&mut e, "S-g o o g l").candidates.iter().position(|w| w == "Google").expect("the row");
    run(&mut e, "Tab");
    assert_eq!(run(&mut e, &(at + 1).to_string()).preedit, "Google");
    assert_eq!(run(&mut e, "BS").preedit, "Googl");
    // With letters left before the mark the rest of the run is as typed.
    let mut e = on(Layout::Standard);
    assert_eq!(run(&mut e, "g S-i BS S-t").preedit, "gT");
    // The mark of the setting at the opening: a change with the run open is for the next run.
    let mut e = on(Layout::Standard);
    run(&mut e, "S-b u");
    assert_eq!(e.set_english_lower_first(false).unwrap().preedit, "bu");
    assert_eq!(run(&mut e, "g _ S-b").preedit, "bugB");
    assert_eq!(e.set_english_lower_first(true).unwrap().preedit, "bugB");
}

/// Shift alone (the ASCII state), Caps Lock and the other key schemes' own Shift+letter.
#[test]
fn the_ascii_state_caps_lock_and_scheme_1() {
    // Into the ASCII state with the run open: what is shown is its text, and what follows is as typed.
    for (layout, name) in [(Layout::Standard, "standard"), (Layout::Flypy, "double pinyin")] {
        let mut e = on(layout);
        run(&mut e, "S-b u");
        assert_eq!(e.set_ascii(true).unwrap().preedit, "bu", "{name}");
        assert_eq!(run(&mut e, "G").preedit, "buG", "{name}");
        assert_eq!(e.set_ascii(false).unwrap().preedit, "buG", "{name}");
        // Opened in the ASCII state: as typed.
        let mut e = on(layout);
        e.set_ascii(true).unwrap();
        run(&mut e, "a");
        assert_eq!(e.reset(ResetMode::Discard).preedit, "", "{name}");
    }
    // A shell that sends the Shift of a letter along in the ASCII state (fcitx5 does): the letter is as typed there too.
    for (layout, name, han) in [(Layout::Standard, "standard", "s u 3 c l 3"), (Layout::Flypy, "double pinyin", "n i h k")] {
        for before in ["", han] {
            let mut e = on(layout);
            if !before.is_empty() {
                run(&mut e, before);
            }
            e.set_ascii(true).unwrap();
            assert!(run(&mut e, "S-b u g").preedit.ends_with("Bug"), "{name} {before:?}");
        }
    }
    let mut e = on(Layout::Standard);
    let o = run(&mut e, "C-b");
    assert!(!o.handled && o.preedit.is_empty(), "Caps Lock passes through");
    let mut e = on(Layout::Standard);
    e.set_key_scheme(1).unwrap().unwrap();
    assert_eq!(run(&mut e, "S-b u g").preedit, "bug", "scheme 1 opens a run on an empty composition");
    let mut e = on(Layout::Standard);
    e.set_key_scheme(1).unwrap().unwrap();
    let o = run(&mut e, "s u 3 S-b");
    assert!(o.preedit.ends_with('B') && o.english_run_utf16_len == 0, "a unit of its own, not a run: {}", o.preedit);
}

/// Double Pinyin opens its runs elsewhere: on an empty composition and behind syllables.
#[test]
fn flypy_opens_runs_in_two_places() {
    let mut e = on(Layout::Flypy);
    assert_eq!(run(&mut e, "S-b u g _").preedit, "bug");
    assert_eq!(run(&mut e, "Enter").commit, "bug");
    let mut e = on(Layout::Flypy);
    assert_eq!(run(&mut e, "n i h k S-b u g").preedit, "你好bug");
    assert_eq!(run(&mut e, "Enter").commit, "你好bug");
    // The undecoded tail goes on the run first.
    let mut e = on(Layout::Flypy);
    let o = run(&mut e, "n i h k g S-b");
    assert_eq!(o.preedit, "你好gb");
    // The mark goes with its letter: the next one typed in its place is as typed.
    assert_eq!(run(&mut e, "BS S-t").preedit, "你好gT");
    // The mixed words read the letters as typed.
    let mut e = on(Layout::Flypy);
    let row = run(&mut e, "S-t").candidates;
    let at = row.iter().position(|w| w == "T恤").expect("the row");
    run(&mut e, "Tab");
    assert_eq!(run(&mut e, &(at + 1).to_string()).preedit, "T恤");
    for gone in ["BS BS", "Esc", "Opt-BS"] {
        let mut e = on(Layout::Flypy);
        run(&mut e, "n i S-b u");
        run(&mut e, gone);
        e.set_ascii(true).unwrap();
        assert_eq!(run(&mut e, "Q w").preedit, "你Qw", "{gone}");
    }
}
