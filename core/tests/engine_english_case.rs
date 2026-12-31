//! `set_english_official_case` and `set_english_keep_lower` (docs/spec/english-mixed.md §4.9): whether an English word of the table takes its official
//! writing. With the defaults nothing changes; with the switch off, or for a word of the list, the text stays as typed, and what the keys are taken for
//! stays what it was.
//!
//! In the keys a capital is Shift with the letter.
use core::engine::*;
use core::lm::{CappedLexicon, Lm};
use core::Lexicon;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const STANDARD: Layout = Layout::Standard;
const DOUBLE: Layout = Layout::Flypy;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn read(p: &str) -> String {
    std::fs::read_to_string(root().join(p)).unwrap()
}
struct Parts {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}
fn parts() -> &'static Parts {
    static S: OnceLock<Parts> = OnceLock::new();
    S.get_or_init(|| {
        let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
        let lm = Lm::load(&root().join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm and classes.sjc (see engine_lm.rs)");
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &read("data/lexicon/overlay-add.tsv"), &lm, None).unwrap());
        Parts { lex, lm: Arc::new(lm), capped }
    })
}
/// As the App has it (the shipped tables of mixed and English words), the prediction row on.
fn engine(layout: Layout) -> Engine {
    let s = parts();
    let mut e = Engine::with_lexicon(s.lex.clone(), layout);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(20_000));
    e.set_learning(true);
    e.set_english(true).unwrap();
    e.set_prediction(true).unwrap();
    assert!(e.set_mixed_words(&read("data/lexicon/mixed-words.tsv")));
    assert!(e.load_auto_english(&root().join("data/lexicon/english.tsv")));
    e
}
fn off(layout: Layout) -> Engine {
    let mut e = engine(layout);
    e.set_english_official_case(false).unwrap();
    e
}
fn keeping(layout: Layout, words: &str) -> Engine {
    let mut e = engine(layout);
    keep(&mut e, words);
    e
}
fn keep(e: &mut Engine, words: &str) -> Output {
    e.set_english_keep_lower(words.as_bytes()).unwrap().expect("a list")
}
fn all(e: &mut Engine, keys: &str) -> Vec<Output> {
    let key = |c: char| match c {
        ' ' => Key::new(KeyKind::Space),
        '\n' => Key::new(KeyKind::Enter),
        '\t' => Key::new(KeyKind::Tab),
        '⌫' => Key::new(KeyKind::Backspace),
        '↓' => Key::new(KeyKind::Down),
        '⎋' => Key::new(KeyKind::Esc),
        c if c.is_ascii_uppercase() => Key::ch(c.to_ascii_lowercase(), MOD_SHIFT),
        c => Key::ch(c, 0),
    };
    keys.chars().map(|c| e.key(key(c)).unwrap()).collect()
}
fn press(e: &mut Engine, keys: &str) -> Output {
    all(e, keys).pop().expect("a key")
}
fn first(o: &Output) -> &str {
    o.candidates.first().map_or("", String::as_str)
}

/// Keys of both layouts that reach each place the table is asked.
const SCRIPTS: [(Layout, &str); 32] = [
    (STANDARD, "Chatgpt\n"), (STANDARD, "chatgpt  \n"), (STANDARD, "macos \n"), (STANDARD, "CHATGPT\n"), (STANDARD, "Chatgptsu3\n"), (STANDARD, "Chatg↓\n\n"),
    (STANDARD, "Macos ⌫s\n"), (STANDARD, "Macos ↓2\n"), (STANDARD, "Macos ↓2⌫s\n"), (STANDARD, "Githubs ⌫\n"), (STANDARD, "Kgj \n"), (STANDARD, "ok rust ⌫t\n"),
    (STANDARD, "Chatg⎋su3\n"), (STANDARD, "su3Github cl3\n"), (STANDARD, "cp 56\n"), (STANDARD, "speech ⌫h\n"),
    (DOUBLE, "Chatgpt\n"), (DOUBLE, "chatgpt "), (DOUBLE, "chatgpt\n"), (DOUBLE, "macos "), (DOUBLE, "macos2"), (DOUBLE, "dcchatgpt "), (DOUBLE, "dcmacos "),
    (DOUBLE, "dcgithub2"), (DOUBLE, "Macos ⌫s "), (DOUBLE, "Macos ⌫s\n"), (DOUBLE, "github⌫b "), (DOUBLE, "CPvi \n"), (DOUBLE, "vegecpvi "), (DOUBLE, "chatg "),
    (DOUBLE, "Chatg "), (DOUBLE, "rust "),
];

#[test]
fn the_defaults_change_nothing() {
    for (layout, keys) in SCRIPTS {
        let plain = all(&mut engine(layout), keys);
        let mut e = engine(layout);
        // Away and back, and a list with words the keys do not have.
        for o in [e.set_english_official_case(false).unwrap(), keep(&mut e, "macos,chatgpt,github"), keep(&mut e, "qwxyz"), e.set_english_official_case(true).unwrap()] {
            assert!(o.handled && o.commit.is_empty() && o.preedit.is_empty());
        }
        assert!(all(&mut e, keys) == plain, "{} {keys:?}: a list without its words", layout as u32);
        let mut e = keeping(layout, "macos");
        keep(&mut e, "");
        assert!(all(&mut e, keys) == plain, "{} {keys:?}: the empty list", layout as u32);
    }
}

#[test]
fn a_word_stays_as_typed() {
    // (layout, keys, sent with the table, sent as typed)
    for (layout, keys, table, typed) in [
        (STANDARD, "Chatgpt\n", "ChatGPT", "Chatgpt"),
        (STANDARD, "chatgpt \n", "ChatGPT", "chatgpt"),
        (STANDARD, "macos \n", "macOS", "macos"),
        (STANDARD, "Macos \n", "macOS", "Macos"),
        // In front of a syllable a tone key split off.
        (STANDARD, "Chatgptsu3\n", "ChatGPT你", "Chatgpt你"),
        // Shift within the word: the user's own writing, with or without the setting.
        (STANDARD, "CHATGPT\n", "CHATGPT", "CHATGPT"),
        (DOUBLE, "Chatgpt\n", "ChatGPT", "Chatgpt"),
        (DOUBLE, "CHATGPT\n", "CHATGPT", "CHATGPT"),
        (DOUBLE, "chatgpt ", "ChatGPT", "chatgpt"),
        (DOUBLE, "macos ", "macOS", "macos"),
        (DOUBLE, "dcchatgpt ", "掉ChatGPT", "掉chatgpt"),
        // Read as Chinese before, so also now.
        (DOUBLE, "dcmacos ", "吊馬挫賽", "吊馬挫賽"),
    ] {
        let name = format!("{} {keys:?}", layout as u32);
        assert_eq!(press(&mut engine(layout), keys).commit, table, "{name}");
        assert_eq!(press(&mut off(layout), keys).commit, typed, "{name}: off");
        assert_eq!(press(&mut keeping(layout, "ChatGPT\nmacos"), keys).commit, typed, "{name}: on the list");
        assert_eq!(press(&mut keeping(layout, "git python"), keys).commit, table, "{name}: another list");
    }
    // One word of the list, another not.
    for (layout, keys, sent) in [(STANDARD, "macos  chatgpt \n", "macos ChatGPT"), (DOUBLE, "Macos Chatgpt\n", "MacosChatGPT")] {
        assert_eq!(press(&mut keeping(layout, "macos"), keys).commit, sent);
    }
    // The first letter in lower case (§4.8) and the setting off: the whole word is.
    let mut e = off(STANDARD);
    e.set_english_lower_first(true).unwrap();
    assert_eq!(press(&mut e, "Github\n").commit, "github");
}

#[test]
fn reset_sends_the_run_as_enter_would() {
    for layout in [STANDARD, DOUBLE] {
        for (mut e, want) in [(engine(layout), "macOS"), (off(layout), "Macos"), (keeping(layout, "macos"), "Macos"), (keeping(layout, "git"), "macOS")] {
            press(&mut e, "Macos");
            assert_eq!(e.reset(ResetMode::Commit).commit, want, "{}", layout as u32);
        }
    }
    // Double Pinyin's unconfirmed keys go out as shown.
    let mut e = off(DOUBLE);
    press(&mut e, "dcchatgpt");
    assert_eq!(e.reset(ResetMode::Commit).commit, "掉chatgpt");
}

/// What the keys are taken for is asked of the table and not of the setting: every word of the table, and one in four behind a Chinese
/// syllable, gives the composition it gave, but for the case of its letters.
#[test]
fn what_the_keys_are_taken_for_does_not_change() {
    let words: Vec<String> = ["data/english-extra.txt", "data/lexicon/names-english.txt"]
        .iter()
        .flat_map(|f| read(f).lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_ascii_lowercase).collect::<Vec<_>>())
        .collect();
    assert!(words.len() > 1000);
    std::thread::scope(|s| {
        for part in words.chunks(words.len().div_ceil(4)) {
            s.spawn(move || {
                let mut engines = [engine(DOUBLE), off(DOUBLE)];
                for (i, w) in part.iter().enumerate() {
                    for keys in [w.clone(), format!("dc{w}")].into_iter().take(1 + usize::from(i % 4 == 0)) {
                        // The composition, and the first item, which Space sends.
                        let [on, off] = engines.each_mut().map(|e| {
                            let seen = [press(e, &keys).preedit, press(e, " ").commit];
                            e.reset(ResetMode::Discard);
                            seen.map(|s| s.to_ascii_lowercase())
                        });
                        assert_eq!(on, off, "{keys}");
                    }
                }
            });
        }
    });
}

#[test]
fn the_writing_of_a_mixed_word_is_not_the_settings() {
    for (layout, keys, sent) in [(STANDARD, "cp 56\n", "CP值"), (DOUBLE, "CPvi  ", "CP值")] {
        for mut e in [engine(layout), off(layout), keeping(layout, "cp")] {
            assert_eq!(press(&mut e, keys).commit, sent, "{}", layout as u32);
        }
    }
}

#[test]
fn completions_follow_at_once() {
    for layout in [STANDARD, DOUBLE] {
        let name = layout as u32;
        let mut e = engine(layout);
        assert_eq!(first(&press(&mut e, "Chatg")), "ChatGPT", "{name}");
        assert_eq!(first(&e.set_english_official_case(false).unwrap()), "Chatgpt", "{name}");
        assert_eq!(first(&e.set_english_official_case(true).unwrap()), "ChatGPT", "{name}");
        assert_eq!(first(&keep(&mut e, "chatgpt")), "Chatgpt", "{name}");
        assert_eq!(first(&keep(&mut e, "")), "ChatGPT", "{name}");
        let o = keep(&mut e, "chatgpt");
        assert!(o.handled && o.commit.is_empty() && o.preedit == "Chatg", "{name}");
        // Taken from the row: as listed. A letter taken off it and typed again: as the setting is then.
        assert_eq!(e.pick(0).unwrap().unwrap().preedit, "Chatgpt", "{name}");
        keep(&mut e, "");
        assert_eq!(press(&mut e, "⌫").preedit, "Chatgp", "{name}");
        assert_eq!(press(&mut e, "t\n").commit, "ChatGPT", "{name}");
    }
    // Double Pinyin's own list of the keys, with the item that was chosen in it kept.
    let mut e = engine(DOUBLE);
    assert_eq!(press(&mut e, "github").candidates, ["GitHub", "github"]);
    assert_eq!(e.set_english_official_case(false).unwrap().candidates, ["github"]);
    assert_eq!(e.set_english_official_case(true).unwrap().candidates, ["GitHub", "github"]);
    let picked = press(&mut e, "↓").selected;
    assert_eq!(keep(&mut e, "nanako").selected, picked);
}

/// A window of items the other setting made closes; the token under it stays.
#[test]
fn a_window_of_the_other_writing_closes() {
    let mut e = engine(STANDARD);
    assert_eq!(first(&press(&mut e, "Chatg↓")), "ChatGPT");
    assert_eq!(first(&e.set_english_official_case(true).unwrap()), "ChatGPT", "the same value: the window stays");
    let o = e.set_english_official_case(false).unwrap();
    assert!(o.candidates.is_empty() && o.preedit == "Chatg");

    // The word a split at the closing key took apart (§4.3): with this table the keys of `Chatgpt` are C and ㄔㄣ.
    let split = |mut e: Engine| {
        assert!(e.set_mixed_words("c\tㄔㄣ\tC琛\t10\n"));
        press(&mut e, "Chatgpt ");
        assert!(e.english_split(), "premise: split");
        let o = press(&mut e, "↓");
        (e, o.candidates)
    };
    let (mut e, list) = split(engine(STANDARD));
    assert_eq!(list[..2], ["C琛", "ChatGPT"]);
    let o = e.set_english_official_case(false).unwrap();
    assert!(o.candidates.is_empty(), "closed");
    assert_eq!(press(&mut e, "↓").candidates[..2], ["C琛", "Chatgpt"]);
    assert_eq!(press(&mut e, "2\n").commit, "Chatgpt");
    for (e, want) in [(off(STANDARD), "Chatgpt"), (keeping(STANDARD, "chatgpt"), "Chatgpt"), (keeping(STANDARD, "git"), "ChatGPT")] {
        let (mut e, list) = split(e);
        assert_eq!(list[1], want);
        assert_eq!(press(&mut e, "2\n").commit, want);
    }
}

/// A token keeps its text when the setting changes. Reopened by Backspace it goes on from the keys, never from half of a writing (`macOs`), and ends as
/// the setting is then; a text the user chose stays the user's.
#[test]
fn a_change_between_the_token_and_backspace() {
    type Set = fn(&mut Engine);
    let sets: [(&str, Set, Set); 2] = [
        ("the switch", |e| drop(e.set_english_official_case(false).unwrap()), |e| drop(e.set_english_official_case(true).unwrap())),
        ("the list", |e| drop(keep(e, "macos")), |e| drop(keep(e, ""))),
    ];
    for (layout, word) in [(STANDARD, "Macos"), (STANDARD, "macos"), (DOUBLE, "Macos")] {
        for (name, as_typed, as_table) in sets {
            let name = format!("{} {word} {name}", layout as u32);
            let (keys, cut) = (format!("{word} "), &word[..4]);
            let mut e = engine(layout);
            assert_eq!(press(&mut e, &keys).preedit, "macOS", "{name}");
            as_typed(&mut e);
            assert_eq!(e.reset(ResetMode::Commit).commit, "macOS", "{name}: the token keeps its text");
            // On, then off.
            as_table(&mut e);
            press(&mut e, &keys);
            as_typed(&mut e);
            assert_eq!(press(&mut e, "⌫").preedit, cut, "{name}");
            assert_eq!(press(&mut e, "s ").preedit, word, "{name}");
            // Off, then on.
            as_table(&mut e);
            assert_eq!(press(&mut e, "⌫").preedit, cut, "{name}");
            assert_eq!(press(&mut e, "s ").preedit, "macOS", "{name}");
        }
    }
    // Chosen from the writings, or typed in the ASCII state: no setting changes it.
    let mut e = engine(STANDARD);
    assert_eq!(press(&mut e, "Macos ↓").candidates, ["macOS", "macos", "Macos", "MACOS"]);
    assert_eq!(press(&mut e, "2").preedit, "macos");
    for on in [false, true, true] {
        e.set_english_official_case(on).unwrap();
        assert_eq!(press(&mut e, "⌫").preedit, "maco");
        assert_eq!(press(&mut e, "s ").preedit, "macos");
    }
    for layout in [STANDARD, DOUBLE] {
        let mut e = off(layout);
        e.set_ascii(true).unwrap();
        press(&mut e, "Macos");
        e.set_ascii(false).unwrap();
        e.set_english_official_case(true).unwrap();
        assert_eq!(press(&mut e, "⌫").preedit, "Maco", "{}", layout as u32);
        assert_eq!(press(&mut e, "s\n").commit, "Macos", "{}", layout as u32);
    }
}

#[test]
fn what_is_no_list_changes_nothing() {
    let mut e = keeping(STANDARD, "macos");
    for bad in ["# git", "git hub1", "字", "a\0b", "a\rb", &"a".repeat(33), &" ".repeat(16_385)] {
        assert!(e.set_english_keep_lower(bad.as_bytes()).unwrap().is_none(), "{} bytes", bad.len());
        assert_eq!(press(&mut e, "Macos\n").commit, "Macos", "{} bytes: the list stays", bad.len());
    }
}

/// docs/spec/c-abi.md §5.4: what engines share has neither the switch nor the list. A change of layout keeps both.
#[test]
fn an_engine_of_shared_parts_starts_with_the_defaults() {
    let mut e = Engine::new(&root().join("data/lexicon"), STANDARD).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    keep(&mut e, "macos");
    let mut other = Engine::new_shared(&e.share().unwrap(), STANDARD, None).unwrap();
    other.set_english(true).unwrap();
    assert_eq!(press(&mut other, "Macos\n").commit, "macOS", "no list");
    for layout in [DOUBLE, STANDARD] {
        e.set_layout(layout);
        assert_eq!(press(&mut e, "Macos\n").commit, "Macos");
        assert_eq!(press(&mut e, "Github\n").commit, "GitHub");
    }
    e.set_english_official_case(false).unwrap();
    let mut other = Engine::new_shared(&e.share().unwrap(), DOUBLE, None).unwrap();
    other.set_english(true).unwrap();
    assert_eq!(press(&mut other, "Github\n").commit, "GitHub", "the switch is on");
}

/// docs/spec/privacy.md §6.3: a preference like the switch, not something learned: it holds where nothing learned is read, and shows no word of its own.
#[test]
fn it_holds_where_nothing_learned_is_read() {
    for layout in [STANDARD, DOUBLE] {
        let mut e = keeping(layout, "macos, zyxquv");
        e.set_learning_read(false);
        e.set_learning(false);
        assert_eq!(press(&mut e, "Macos\n").commit, "Macos");
        assert_eq!(press(&mut e, "Github\n").commit, "GitHub");
        e.set_english_official_case(false).unwrap();
        assert_eq!(press(&mut e, "Github\n").commit, "Github");
        for keys in ["Zyx", "zyx", "zyxqu", "Zyxqu ↓"] {
            let o = press(&mut e, keys);
            assert!(!o.candidates.iter().any(|c| c.to_ascii_lowercase().contains("zyxquv")), "{keys}");
            e.reset(ResetMode::Discard);
        }
    }
}

/// Interaction with trailing apostrophe `'` -> `、` (docs/spec/english-mixed.md §4.2, §4.4, §4.9):
/// `finish_run_text` must apply `effective_english_writing` on end_run, tone split, pause split, reset, and Flypy.
#[test]
fn apostrophe_pause_respects_official_case_and_keep_lower() {
    let setup = |mut e: Engine| {
        // Key scheme 0 + punct layout 1 maps plain `'` to `、` on Standard (and scheme 0 on Flypy).
        e.set_key_scheme(0).unwrap();
        e.set_punct_layout(1).unwrap();
        e
    };
    // Standard Zhuyin: end_run, tone split after `'`, Space pause_split, and Commit reset.
    for (keys, want_on, want_kept) in [
        ("Macos'\n", "macOS、", "Macos、"),
        ("Macos'g4\n", "macOS、是", "Macos、是"),
        ("Macos'gj \n", "macOS、書", "Macos、書"),
    ] {
        assert_eq!(press(&mut setup(engine(STANDARD)), keys).commit, want_on, "on {keys:?}");
        assert_eq!(press(&mut setup(keeping(STANDARD, "macos")), keys).commit, want_kept, "kept {keys:?}");
        assert_eq!(press(&mut setup(off(STANDARD)), keys).commit, want_kept, "off {keys:?}");
    }
    for (mut e, want, label) in [
        (setup(engine(STANDARD)), "macOS、", "std reset on"),
        (setup(keeping(STANDARD, "macos")), "Macos、", "std reset kept"),
        (setup(off(STANDARD)), "Macos、", "std reset off"),
        (setup(engine(DOUBLE)), "macOS、", "flypy reset on"),
        (setup(keeping(DOUBLE, "macos")), "Macos、", "flypy reset kept"),
        (setup(off(DOUBLE)), "Macos、", "flypy reset off"),
    ] {
        all(&mut e, "Macos'");
        assert_eq!(e.reset(ResetMode::Commit).commit, want, "{label}");
    }
    // Flypy end_run with trailing `'`.
    assert_eq!(press(&mut setup(engine(DOUBLE)), "Macos'\n").commit, "macOS、");
    assert_eq!(press(&mut setup(keeping(DOUBLE, "macos")), "Macos'\n").commit, "Macos、");
    assert_eq!(press(&mut setup(off(DOUBLE)), "Macos'\n").commit, "Macos、");
}
