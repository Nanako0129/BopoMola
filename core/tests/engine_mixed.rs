//! Mixed words (docs/spec/english-mixed.md §5.7): an English token followed by syllables the table `mixed-words.tsv` has as one word
//! (`CP值`) adds that word to the candidate list; choosing it puts one token of the punctuation kind in their place. Real lexicon
//! and model, standard layout, English mixing on, adjacent-key slips off; a small test table except in the check set's test.
//!
//! Key script, whitespace separated: a single character is that keycap, `_` Space, `Enter`, `Esc`, `BS` Backspace, `Left`, `Right`,
//! `Down`, `S-x` with Shift, `Cmd-BS` with Command.
use core::engine::*;
use core::learn::{NEWWORD, PUNCT_PREFIX};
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
const DAY: i64 = 20_000;
const L: Layout = Layout::Standard;

fn keys_of(syl: &str) -> Vec<Key> {
    let mut v = Vec::new();
    let mut toned = false;
    for c in syl.chars() {
        match L.key_of_tone(c) {
            Some(tk) => {
                v.push(Key::ch(tk, 0));
                toned = true;
            }
            None => v.push(Key::ch(L.key_of_symbol(c).expect("symbol has a key"), 0)),
        }
    }
    if !toned {
        v.push(Key::new(KeyKind::Space));
    }
    v
}
fn key_of(tok: &str) -> Key {
    let with = |kind, modifiers| Key { kind, ch: '\0', modifiers };
    match tok {
        "_" => Key::new(KeyKind::Space),
        "Enter" => Key::new(KeyKind::Enter),
        "Esc" => Key::new(KeyKind::Esc),
        "Tab" => Key::new(KeyKind::Tab),
        "BS" => Key::new(KeyKind::Backspace),
        "Delete" => Key::new(KeyKind::Delete),
        "Left" => Key::new(KeyKind::Left),
        "Right" => Key::new(KeyKind::Right),
        "Home" => Key::new(KeyKind::Home),
        "End" => Key::new(KeyKind::End),
        "Down" => Key::new(KeyKind::Down),
        "Up" => Key::new(KeyKind::Up),
        "S-Enter" => with(KeyKind::Enter, MOD_SHIFT),
        "Cmd-BS" => with(KeyKind::Backspace, MOD_COMMAND),
        t if t.starts_with("S-") => Key::ch(t[2..].chars().next().unwrap(), MOD_SHIFT),
        t => {
            assert!(t.chars().count() == 1, "unknown token {t}");
            Key::ch(t.chars().next().unwrap(), 0)
        }
    }
}
/// Sends the script; the last output.
fn run(e: &mut Engine, script: &str) -> Output {
    let mut last = None;
    for tok in script.split_whitespace() {
        last = Some(e.key(key_of(tok)).unwrap());
    }
    last.expect("a script")
}

const TABLE: &str = "# test table\ncp\tㄓˊ\tCP值\t100\nsim\tㄎㄚˇ\tSIM卡\t50\nget\tㄏㄠˇ ㄉㄤˇ\tget好檔\t10\ncp\tㄇㄛ\tCP摸\t5\n";
const FORGET: &str = "Cmd-BS";

/// Production lexicon and model, English mixing on, learning on, fixed clock; no table.
fn plain() -> Engine {
    let s = shared();
    let mut e = Engine::with_lexicon(s.lex.clone(), Layout::Standard);
    e.set_lm(s.lm.clone(), s.capped.clone());
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.set_prediction(false).unwrap();
    e.set_english(true).unwrap();
    e
}
/// The same with the test table.
fn eng() -> Engine {
    let mut e = plain();
    assert!(e.set_mixed_words(TABLE) && e.mixed_words_loaded());
    e
}
fn type_syls(e: &mut Engine, reading: &str) -> Output {
    let mut o = None;
    for s in reading.split(' ') {
        for key in keys_of(s) {
            o = Some(e.key(key).unwrap());
        }
    }
    o.unwrap()
}
/// Every item of the window `o` just opened, in list order (the selection walks the list once).
fn items(e: &mut Engine, o: &Output) -> Vec<String> {
    let mut v = vec![o.candidates[o.selected.unwrap()].clone()];
    for _ in 1..o.total {
        let o = run(e, "Right");
        v.push(o.candidates[o.selected.unwrap()].clone());
    }
    v
}
/// Opens the window with Down and returns its items; the window is closed again.
fn listed(e: &mut Engine) -> Vec<String> {
    let o = run(e, "Down");
    if o.candidates.is_empty() {
        return Vec::new();
    }
    let v = items(e, &o);
    run(e, "Esc");
    v
}
/// Opens the window with Down and moves the selection to `word`.
fn open_on(e: &mut Engine, word: &str) -> Output {
    let mut o = run(e, "Down");
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == word {
            return o;
        }
        o = run(e, "Right");
    }
    panic!("candidate {word} not listed");
}
fn choose(e: &mut Engine, word: &str) -> Output {
    open_on(e, word);
    run(e, "Enter")
}
fn units(e: &Engine) -> Vec<String> {
    e.syllables().to_vec()
}
fn token(text: &str) -> String {
    format!("{PUNCT_PREFIX}{text}")
}
fn records(e: &Engine) -> Vec<(String, String)> {
    e.learner().records().iter().map(|r| (r.context.clone(), r.word.clone())).collect()
}
fn is_empty(e: &mut Engine) -> bool {
    !e.key(Key::new(KeyKind::Left)).unwrap().handled
}

/// The token a revert made (`c p` Space: the syllable is missing) and one syllable: the list is the mixed word, then the list
/// without a table.
#[test]
fn revert_token_then_syllable_lists_the_mixed_word() {
    let mut e = eng();
    run(&mut e, "c p _");
    assert_eq!(units(&e), [token("cp")], "premise: the keys reverted to an English token");
    run(&mut e, "5 6");
    assert_eq!(units(&e), [token("cp"), "ㄓˊ".to_string()]);
    let with = listed(&mut e);
    let mut p = plain();
    run(&mut p, "c p _ 5 6");
    let mut without = listed(&mut p);
    assert!(!without.is_empty() && !without.contains(&"CP值".to_string()), "premise: a list without the table: {without:?}");
    without.insert(0, "CP值".to_string());
    assert_eq!(with, without);
    // Down opens on it: Enter (or 1) takes it.
    let o = run(&mut e, "Down");
    assert!(o.selected == Some(0) && o.candidates[0] == "CP值");
    assert_eq!(run(&mut e, "Enter").preedit, "CP值");
}

/// A token Shift opened, whatever its case: the table is asked in lower case.
#[test]
fn shift_token_then_syllables() {
    for (script, typed) in [("S-s S-i S-m _ d 8 3", "SIM"), ("S-s i m _ d 8 3", "Sim")] {
        let mut e = eng();
        run(&mut e, script);
        assert_eq!(units(&e), [token(typed), "ㄎㄚˇ".to_string()], "{script}");
        let list = listed(&mut e);
        assert_eq!(list.first().map(String::as_str), Some("SIM卡"), "{script}: {list:?}");
    }
}

/// Choosing it: one token in place of the English token and the syllable.
#[test]
fn pick_makes_one_token() {
    let mut e = eng();
    run(&mut e, "c p _ 5 6");
    let o = choose(&mut e, "CP值");
    assert_eq!(units(&e), [token("CP值")]);
    assert!(o.preedit == "CP值" && o.cursor_utf16 == 3 && o.commit.is_empty() && o.candidates.is_empty(), "{} {}", o.preedit, o.cursor_utf16);
    assert_eq!(run(&mut e, "Enter").commit, "CP值");
    assert!(is_empty(&mut e));
}

/// What is typed after it decodes as it does after a punctuation mark.
#[test]
fn pick_then_more_syllables_decode_alone() {
    let mut e = eng();
    run(&mut e, "c p _ 5 6");
    choose(&mut e, "CP值");
    let after = type_syls(&mut e, "ㄏㄣˇ ㄍㄠ").preedit;
    let mut p = plain();
    run(&mut p, "S-,");
    let mark = type_syls(&mut p, "ㄏㄣˇ ㄍㄠ").preedit;
    assert!(after.starts_with("CP值") && mark.starts_with('，'), "{after} {mark}");
    assert_eq!(after["CP值".len()..], mark["，".len()..]);
    assert_eq!(units(&e), [token("CP值"), "ㄏㄣˇ".to_string(), "ㄍㄠ".to_string()]);
}

#[test]
fn pick_is_not_learned() {
    let mut e = eng();
    run(&mut e, "c p _ 5 6");
    let before = records(&e);
    choose(&mut e, "CP值");
    assert_eq!(run(&mut e, "Enter").commit, "CP值");
    assert_eq!(records(&e), before);
}

/// The keys after it are the keys after a punctuation token: it goes whole, Esc clears the composition.
#[test]
fn edit_after_pick() {
    let picked = || {
        let mut e = eng();
        run(&mut e, "c p _ 5 6");
        choose(&mut e, "CP值");
        e
    };
    let mut e = picked();
    assert_eq!(run(&mut e, "BS").preedit, "");
    assert!(is_empty(&mut e));
    let mut e = picked();
    let o = run(&mut e, "Left");
    assert!(o.cursor_utf16 == 0 && o.preedit == "CP值", "the arrow takes it whole");
    assert_eq!(run(&mut e, "Delete").preedit, "");
    assert!(is_empty(&mut e));
    let mut e = picked();
    run(&mut e, "Esc");
    assert!(is_empty(&mut e));
}

/// Down or Space right after it: a window with the writing alone; choosing it changes nothing.
#[test]
fn down_and_space_after_pick() {
    for key in ["Down", "_"] {
        let mut e = eng();
        run(&mut e, "c p _ 5 6");
        choose(&mut e, "CP值");
        let o = run(&mut e, key);
        assert!(o.candidates == ["CP值"] && o.total == 1, "{key}: {:?}", o.candidates);
        let o = run(&mut e, "Enter");
        assert!(o.candidates.is_empty() && o.preedit == "CP值" && o.cursor_utf16 == 3 && o.commit.is_empty(), "{key}");
        assert_eq!(units(&e), [token("CP值")], "{key}");
        let o = run(&mut e, key);
        assert_eq!(o.candidates, ["CP值"], "{key}");
        let o = run(&mut e, "Esc");
        assert!(o.candidates.is_empty() && o.preedit == "CP值", "{key}: Esc closes the window");
    }
}

/// Installing a custom punctuation row keyed on the first character of a multi-char mixed unit
/// preserves the pre-existing first-char lookup on Down while keeping multi-char half-to-full bases skipped.
#[test]
fn down_after_mixed_pick_preserves_first_char_custom_punct_lookup() {
    let mut e = eng();
    assert!(e.set_punctuation("C\t☆\n"));
    run(&mut e, "c p _ 5 6");
    choose(&mut e, "CP值");
    let o = run(&mut e, "Down");
    assert_eq!(o.candidates, ["CP值", "☆"], "Down on multi-char unit should keep first-char custom table lookup");
}

#[test]
fn forget_on_mixed_item_does_nothing() {
    let mut e = eng();
    run(&mut e, "c p _ 5 6");
    let before = records(&e);
    let o = open_on(&mut e, "CP值");
    let o2 = run(&mut e, FORGET);
    assert!(o2.candidates == o.candidates && o2.selected == o.selected && o2.total == o.total);
    assert_eq!(records(&e), before);
    assert_eq!(run(&mut e, "Enter").preedit, "CP值", "the item is still the mixed word");
}

/// A new word of the same list is forgotten: the mixed word is still the first item and is still chosen as one token. The reading
/// ㄏㄠˇ ㄉㄤˇ has no lexicon word, so a new word can be learned on it.
#[test]
fn forgetting_a_new_word_leaves_the_mixed_item() {
    let reading = ["ㄏㄠˇ".to_string(), "ㄉㄤˇ".to_string()];
    assert!(shared().lex.entries(&reading).is_empty(), "premise: no lexicon word on the reading");
    let taught = || {
        let mut e = eng();
        // Teach 好檔: re-pick the characters the decode shows otherwise, Enter.
        let shown: Vec<char> = type_syls(&mut e, "ㄏㄠˇ ㄉㄤˇ").preedit.chars().collect();
        let want: Vec<char> = "好檔".chars().collect();
        assert!(shown != want, "premise: the decode does not show the word by itself");
        for i in 0..2 {
            if run(&mut e, "End").preedit.chars().nth(i) != Some(want[i]) {
                for _ in 0..2 - (i + 1) {
                    run(&mut e, "Left");
                }
                choose_span(&mut e, &want[i].to_string());
                run(&mut e, "End");
            }
        }
        assert_eq!(run(&mut e, "Enter").commit, "好檔");
        assert!(e.learner().records().iter().any(|r| r.context == NEWWORD && r.word == "好檔"), "premise: the new word is learned");
        run(&mut e, "S-g e t _");
        type_syls(&mut e, "ㄏㄠˇ ㄉㄤˇ");
        assert_eq!(units(&e), [token("Get"), "ㄏㄠˇ".to_string(), "ㄉㄤˇ".to_string()]);
        e
    };
    let mut e = taught();
    let list = listed(&mut e);
    assert!(list[0] == "get好檔" && list.contains(&"好檔".to_string()), "premise: the mixed word first, the new word in the list: {list:?}");
    open_on(&mut e, "好檔");
    let o = run(&mut e, FORGET);
    assert!(!o.candidates.is_empty(), "the window stays open");
    assert!(!e.learner().records().iter().any(|r| r.context == NEWWORD && r.word == "好檔"), "the new word is forgotten");
    run(&mut e, "Esc");
    let list = listed(&mut e);
    assert!(list[0] == "get好檔" && !list.contains(&"好檔".to_string()), "{list:?}");
    choose(&mut e, "get好檔");
    assert_eq!(units(&e), [token("get好檔")]);
    // The item after the mixed word is an ordinary pick.
    let mut e = taught();
    let list = listed(&mut e);
    choose(&mut e, &list[1]);
    assert!(units(&e).len() > 1 && e.syllables()[0] == token("Get"), "{:?}", units(&e));
}
/// With the cursor right after the syllable to re-pick: Space opens its window, the single character `word` is chosen.
fn choose_span(e: &mut Engine, word: &str) {
    let mut o = run(e, "_");
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == word {
            run(e, "Enter");
            return;
        }
        o = run(e, "Right");
    }
    panic!("candidate {word} not listed");
}

/// The cursor in the middle, no table, no match: the list is the list without the feature.
#[test]
fn middle_cursor_no_table_and_no_match_are_today() {
    // The cursor not at the end.
    let (mut e, mut p) = (eng(), plain());
    for x in [&mut e, &mut p] {
        run(x, "c p _ 5 6");
        type_syls(x, "ㄋㄧˇ");
        run(x, "Left");
    }
    let (with, without) = (listed(&mut e), listed(&mut p));
    assert!(!with.is_empty() && with == without, "{with:?}");
    // No table.
    let mut p = plain();
    assert!(!p.mixed_words_loaded());
    run(&mut p, "c p _ 5 6");
    assert!(!listed(&mut p).contains(&"CP值".to_string()));
    // A reading the table lacks after the token.
    let (mut e, mut p) = (eng(), plain());
    for x in [&mut e, &mut p] {
        run(x, "c p _");
        type_syls(x, "ㄉㄜ˙");
    }
    let (with, without) = (listed(&mut e), listed(&mut p));
    assert!(!with.is_empty() && with == without, "{with:?}");
    // Two syllables after the token when the table has the first alone: the pair is asked, not its tail.
    let mut e = eng();
    run(&mut e, "c p _ 5 6");
    type_syls(&mut e, "ㄋㄧˇ");
    assert!(!listed(&mut e).contains(&"CP值".to_string()));
}

/// A table with one bad row is not loaded at all, and takes the loaded one with it.
#[test]
fn bad_table_is_not_loaded() {
    let many: String = (0..5001).map(|i| format!("a{i}\tㄓˊ\ta{i}值\t1\n")).collect();
    let bad = [
        "cp\tㄓˊ\tCP值\t100\ncp\tㄓˊ\tCP質\t1\n",  // the same English and reading twice
        "cp\tㄓˊ\tDP值\t100\n",                     // the writing does not start with the English part
        "cp\tㄓˊ\tCP值值\t100\n",                   // more characters than syllables
        "cp\tㄓˊ\tCPa\t100\n",                      // not a Han character
        "4g\tㄎㄚˇ\t4G卡\t100\n",                   // the English part starts with a digit
        "CP\tㄓˊ\tCP值\t100\n",                     // the English part is not lower case
        "abcdefghijklmnopq\tㄓˊ\tabcdefghijklmnopq值\t100\n", // seventeen letters
        "cp\tㄓㄓ\tCP值\t100\n",                    // not a syllable of the lexicon
        "cp\tㄓˊ ㄓˊ ㄓˊ ㄓˊ ㄓˊ\tCP值值值值值\t100\n", // five syllables
        "cp\tㄓˊ\tCP值\t0\n",                       // the count is not positive
        "cp\tㄓˊ\tCP值\n",                          // three fields
        "cp\tㄓˊ\tCP值\t100\thidden\n",             // a fifth field that is not the mark
        "cp\tㄓˊ\tCP值\t100\t\n",                   // an empty fifth field
        "cp\tㄓˊ\tCP值\t100\tnopredict\tx\n",        // six fields
        many.as_str(),                              // over the row limit
    ];
    for t in bad {
        let mut e = eng();
        assert!(!e.set_mixed_words(t) && !e.mixed_words_loaded(), "{}", &t[..t.len().min(40)]);
        run(&mut e, "c p _ 5 6");
        assert!(!listed(&mut e).contains(&"CP值".to_string()));
    }
    let mut e = plain();
    assert!(e.set_mixed_words("# only a comment\n\n") && e.mixed_words_loaded(), "an empty table is a table");
    assert!(e.set_mixed_words("c\tㄓˊ\tC值\t100\nc4\tㄓˊ\tC4值\t1\n") && e.mixed_words().len() == 2, "one letter, and digits after the first letter, are rows");
}

/// The mixed word goes first; the two items of a short word (`ai`, typed in column order: ㄇㄛ) still close the list.
#[test]
fn mixed_item_sits_before_the_short_items() {
    let (mut e, mut p) = (eng(), plain());
    for x in [&mut e, &mut p] {
        run(x, "c p _ a i _");
        assert_eq!(units(x), [token("cp"), "ㄇㄛ".to_string()]);
    }
    let (with, without) = (listed(&mut e), listed(&mut p));
    let n = without.len();
    assert!(n >= 3 && without[n - 2..] == ["ai", "AI"], "premise: the short word's two items close the list: {without:?}");
    let mut want = vec!["CP摸".to_string()];
    want.extend(without.iter().cloned());
    assert_eq!(with, want);
    // Each of the three still does what it is for.
    assert_eq!(choose(&mut e, "CP摸").preedit, "CP摸");
    let mut e = eng();
    run(&mut e, "c p _ a i _");
    // The path no longer takes the mixed word: the token shows what was typed again (docs/spec/english-mixed.md §4.4).
    assert_eq!(choose(&mut e, "AI").preedit, "cpAI");
}

/// The check set: every row of the shipped table, typed with Shift on the first letter, lists its writing first; the check set and
/// the table hold the same rows.
#[test]
fn every_check_set_word_is_listed() {
    let table = std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap();
    let check = std::fs::read_to_string(root().join("eval/dev/mixed-words/words.txt")).unwrap();
    let mut e = plain();
    assert!(e.set_mixed_words(&table), "the shipped table loads");
    let mut rows: Vec<String> = e.mixed_words().into_iter().map(|(en, r, w)| format!("{en}|{}|{w}", r.join(" "))).collect();
    rows.sort();
    let mut lines: Vec<String> = check.lines().map(String::from).collect();
    lines.sort();
    assert!(rows.len() >= 20 && rows == lines, "the check set is the table");
    for line in check.lines() {
        let f: Vec<&str> = line.split('|').collect();
        let (english, reading, writing) = (f[0], f[1], f[2]);
        e.reset(ResetMode::Discard);
        let mut script = format!("S-{}", &english[..1]);
        for c in english[1..].chars() {
            script.push_str(&format!(" {c}"));
        }
        script.push_str(" _");
        run(&mut e, &script);
        let u = units(&e);
        assert!(u.len() == 1 && u[0].strip_prefix(PUNCT_PREFIX).is_some_and(|t| t.eq_ignore_ascii_case(english)), "{line}: premise: one English token, got {u:?}");
        type_syls(&mut e, reading);
        assert_eq!(e.syllables().len(), 1 + reading.split(' ').count(), "{line}: premise: the syllables follow the token");
        let list = listed(&mut e);
        assert_eq!(list.first().map(String::as_str), Some(writing), "{line}: not the first item of {list:?}");
        // docs/spec/english-mixed.md §5.7: and the composition already shows it (the first way of typing: the token, then the reading).
        assert_eq!(run(&mut e, "End").preedit, writing, "{line}: token then reading");
        // The second way: every letter with Shift and the reading right behind, no Space (docs/spec/english-mixed.md §4.3).
        if english.bytes().all(|b| b.is_ascii_lowercase()) {
            e.reset(ResetMode::Discard);
            let caps: Vec<String> = english.chars().map(|c| format!("S-{c}")).collect();
            run(&mut e, &caps.join(" "));
            assert!(units(&e).is_empty(), "{line}: premise: the letters are an open run");
            assert_eq!(type_syls(&mut e, reading).preedit, writing, "{line}: letters then reading");
            assert_eq!(units(&e).len(), 1 + reading.split(' ').count(), "{line}");
        }
    }
}

/// `Engine::new` reads the table from the data folder, as the App and the CLI get it; a folder without it has no table.
#[test]
fn the_table_comes_with_the_data_folder() {
    let e = Engine::new(&root().join("data/lexicon"), Layout::Standard).expect("the data folder loads");
    assert!(e.mixed_words_loaded() && e.mixed_words().len() >= 20);
    let dir = std::env::temp_dir().join(format!("shanjie-mixed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in std::fs::read_dir(root().join("data/lexicon")).unwrap().map(|f| f.unwrap()) {
        if f.file_name() != "mixed-words.tsv" {
            #[cfg(unix)]
            std::os::unix::fs::symlink(f.path(), dir.join(f.file_name())).unwrap();
            #[cfg(windows)]
            std::fs::copy(f.path(), dir.join(f.file_name())).unwrap();
        }
    }
    let e = Engine::new(&dir, Layout::Standard).expect("an engine builds without mixed-words.tsv");
    assert!(!e.mixed_words_loaded());
    // A table with a bad row: the engine builds and has no table.
    std::fs::write(dir.join("mixed-words.tsv"), "cp\tㄓˊ\tDP值\t1\n").unwrap();
    let e = Engine::new(&dir, Layout::Standard).expect("an engine builds with a bad mixed-words.tsv");
    assert!(!e.mixed_words_loaded());
    let _ = std::fs::remove_dir_all(&dir);
}

/// With a prediction row showing when Down is pressed, the mixed word is still the first item: that window carries no row items.
#[test]
fn the_mixed_word_is_first_with_a_prediction_row_showing() {
    let (mut e, mut p) = (eng(), plain());
    e.set_prediction(true).unwrap();
    p.set_prediction(true).unwrap();
    let row = run(&mut p, "c p _ 5 6").candidates;
    let o = run(&mut e, "c p _ 5 6");
    assert!(!row.is_empty() && o.candidates == row && o.selected.is_none(), "premise: the same prediction row is showing: {row:?}");
    let without = listed(&mut p);
    println!("row {row:?}\nwithout {:?}", &without[..without.len().min(12)]);
    assert!(without.len() > row.len() && without[..row.len()] == row[..], "premise: without the table the window starts with the row's items");
    let with = listed(&mut e);
    assert_eq!(with[0], "CP值");
    assert!(with.len() < without.len() + 1, "the row's items are not carried: {} against {}", with.len(), without.len());
    assert_eq!(choose(&mut e, "CP值").preedit, "CP值");
}

/// Key scheme 1 (rule 15d): the window opens with the word the composition shows selected; it goes right after the mixed word.
#[test]
fn key_scheme_1_keeps_the_mixed_word_first() {
    let mut e = eng();
    e.set_key_scheme(1).unwrap();
    let shown = run(&mut e, "c p _ 5 6").preedit;
    let o = run(&mut e, "Down");
    assert!(o.candidates[0] == "CP值" && o.selected == Some(1), "{:?} {:?}", o.candidates, o.selected);
    assert_eq!(format!("CP{}", o.candidates[1]), shown, "the selected item is the one shown");
    assert_eq!(run(&mut e, "Enter").preedit, shown, "Enter on the shown word changes nothing");
}

/// What a re-pick right after the mixed word is learned under (docs/spec/english-mixed.md §5.7): the decode starts a sentence after the
/// token, as after a mark, but the learning context is the text shown, and the mixed word ends in a Han character.
#[test]
fn the_learning_context_after_the_mixed_word() {
    let learned = |after_mixed: bool| {
        let mut e = eng();
        if after_mixed {
            run(&mut e, "c p _ 5 6");
            choose(&mut e, "CP值");
        } else {
            run(&mut e, "S-,");
        }
        let before = records(&e);
        let text = type_syls(&mut e, "ㄕˋ ㄕˊ").preedit;
        let shown: String = text.chars().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect();
        let o = run(&mut e, "_");
        let other = items(&mut e, &o).into_iter().find(|w| *w != shown && w.chars().count() == 2).expect("another word of the two syllables");
        run(&mut e, "Esc");
        choose_span(&mut e, &other);
        run(&mut e, "Enter");
        let new: Vec<(String, String)> = records(&e).into_iter().filter(|r| !before.contains(r)).collect();
        (other, new)
    };
    let (w_mixed, mixed) = learned(true);
    let (w_mark, mark) = learned(false);
    assert_eq!(w_mixed, w_mark, "premise: the same character was picked in both");
    // After a mark the word is learned at the sentence start; after the mixed word, under its last Han character.
    assert!(mark.len() == 1 && mark[0].1 == w_mark && mark[0].0.starts_with('^'), "{mark:?}");
    assert_eq!(mixed, [("值".to_string(), w_mixed)]);
}

// ---- The letter words: the split at the closing key, the automatic mixed word, the run's row (docs/spec/english-mixed.md §4.3, §5.7, docs/spec/prediction.md §3.5) ----

/// A synthetic table: the tests below do not read the shipped rows' counts. `K歌` and `K金` tie on the count; `get不到` has two readings.
const LETTERS: &str = "t\tㄒㄩˋ\tT恤\t5\nt\tㄗˋ\tT字\t3\nk\tㄕㄨ\tK書\t9\nk\tㄍㄜ\tK歌\t7\nk\tㄐㄧㄣ\tK金\t7\nok\tㄅㄥ\tOK繃\t2\ncp\tㄓˊ\tCP值\t100\n\
                       get\tㄅㄨˊ ㄉㄠˋ\tget不到\t50\nget\tㄅㄨˋ ㄉㄠˋ\tget不到\t50\nhold\tㄅㄨˊ ㄓㄨˋ\thold不住\t8\nhold\tㄅㄨˋ ㄓㄨˋ\thold不住\t9\n";
/// The same without the rows a letter word needs (one letter, `ok`): what the table was before them.
const NO_LETTERS: &str = "cp\tㄓˊ\tCP值\t100\nget\tㄅㄨˊ ㄉㄠˋ\tget不到\t50\nget\tㄅㄨˋ ㄉㄠˋ\tget不到\t50\n";
fn letters() -> Engine {
    let mut e = plain();
    assert!(e.set_mixed_words(LETTERS));
    e
}
/// Every output of the script, key by key.
fn outputs(e: &mut Engine, script: &str) -> Vec<Output> {
    script.split_whitespace().map(|t| e.key(key_of(t)).unwrap()).collect()
}
fn same(a: &[Output], b: &[Output]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

/// Shift+K, ㄕㄨ, Space: the run splits at Space into the token `K` and the syllable, and the table's word shows.
#[test]
fn shift_letter_and_a_reading_split_at_space() {
    let mut p = plain();
    run(&mut p, "S-k g j _");
    assert_eq!(units(&p), [token("Kgj")], "premise: without the table the keys are one English token");
    let mut e = letters();
    let o = run(&mut e, "S-k g j _");
    assert_eq!(units(&e), [token("K"), "ㄕㄨ".to_string()]);
    assert!(o.preedit == "K書" && o.commit.is_empty() && e.english_split(), "{}", o.preedit);
    // Same-column keys replace each other, as in the Zhuyin replay: `e k e` is ㄍㄜ.
    let mut e = letters();
    assert_eq!(run(&mut e, "S-k e k e _").preedit, "K歌");
}

/// Shift+T, ㄒㄩˋ: the tone key splits (as it did), and the syllable is 恤, not what the decoder shows by itself.
#[test]
fn shift_letter_and_a_reading_split_at_a_tone_key() {
    let mut p = plain();
    let before = run(&mut p, "S-t v m 4").preedit;
    assert!(units(&p) == [token("T"), "ㄒㄩˋ".to_string()] && before != "T恤", "premise: the split is today's, the word is not: {before}");
    let mut e = letters();
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "T恤");
    assert_eq!(units(&e), [token("T"), "ㄒㄩˋ".to_string()]);
}

/// A tail syllable of one symbol splits at the tone key when the table has the row (`T y 4`); without the row the digit goes on the run.
#[test]
fn a_one_symbol_syllable_splits_with_a_row() {
    let mut p = plain();
    let o = run(&mut p, "S-t y 4");
    assert!(units(&p).is_empty() && o.preedit == "Ty4" && o.english_run_utf16_len == 3, "premise: one symbol does not split");
    let mut e = letters();
    assert_eq!(run(&mut e, "S-t y 4").preedit, "T字");
    assert_eq!(units(&e), [token("T"), "ㄗˋ".to_string()]);
    // The same key with a syllable the table lacks for T is today's.
    let (mut e, mut p) = (letters(), plain());
    assert!(same(&outputs(&mut e, "S-t s 4"), &outputs(&mut p, "S-t s 4")));
}

/// Two letters: `O K 1 /` Space is OK繃.
#[test]
fn two_letters_and_a_reading() {
    let mut p = plain();
    run(&mut p, "S-o S-k 1 / _");
    assert_eq!(units(&p), [token("OK1/")], "premise");
    let mut e = letters();
    assert_eq!(run(&mut e, "S-o S-k 1 / _").preedit, "OK繃");
    assert_eq!(units(&e), [token("OK"), "ㄅㄥ".to_string()]);
}

/// The mixed word is a word of the decoder (docs/spec/decoder.md §4.7), not a fixed one: the syllables typed behind it are decoded with it, and
/// the edge (the best ordinary path over its syllables plus `MIXED_BONUS`) wins or loses against the paths that read those syllables another way.
/// ㄒㄩˋ ㄕˋ is 敘事 to the decoder; behind `T` with the row the path is 恤 and 是 (the result of the shipping `MIXED_BONUS`, 2).
#[test]
fn the_mixed_word_competes_in_the_decoder() {
    let mut p = plain();
    let free = run(&mut p, "S-t v m 4 g 4").preedit;
    assert_eq!(free, "T敘事", "premise: without the table the two syllables are one word");
    let mut e = letters();
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "T恤", "the row alone is the mixed word");
    assert!(e.frozen_words().is_empty(), "nothing is fixed: the word is the decoder's");
    assert_eq!(run(&mut e, "g 4").preedit, "T恤是");
    assert!(e.frozen_words().is_empty());
    assert_eq!(run(&mut e, "2 k 7").preedit, "T恤是的");
    // Backspace and the syllable again: the word again.
    run(&mut e, "BS BS BS");
    assert_eq!(units(&e), [token("T")]);
    assert_eq!(run(&mut e, "v m 4").preedit, "T恤");
    // More of the same: the edge stands (K書是, not K舒適), or a longer ordinary word takes the syllables with what follows (T字 and 褲 are T字褲 either way).
    for (script, shown) in [("S-k g j _ g 4", "K書是"), ("S-t y 4 d j 4", "T字褲")] {
        let mut e = letters();
        assert_eq!(run(&mut e, script).preedit, shown, "{script}");
    }
    // The bonus is the hook's: with a small one the ordinary word wins, and the token then shows what was typed.
    let mut e = letters();
    e.set_mixed_bonus(0.01);
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "T恤", "any bonus above 0 puts the row alone first");
    assert_eq!(run(&mut e, "g 4").preedit, "T敘事");
    // Two rows of the same letters, the longer one's reading starting with the shorter one's: each is an edge over its own syllables.
    let mut e = plain();
    assert!(e.set_mixed_words("cp\tㄓˊ\tCP直\t1\ncp\tㄓˊ ㄑㄧㄢˊ\tCP值錢\t1\n"));
    assert_eq!(run(&mut e, "c p _ 5 6").preedit, "CP直");
    assert_eq!(run(&mut e, "f u 0 6").preedit, "CP值錢");
}

/// The cursor is not part of the rule (docs/spec/decoder.md §4.7): a row's reading right behind the token is the mixed word wherever the cursor is and
/// whatever follows. `K是` with ㄕㄨ put in behind the K is K書是 (K舒適 without the table); behind 你 and before 好, T and ㄒㄩˋ are T恤.
#[test]
fn the_edge_does_not_look_at_the_cursor() {
    let (mut e, mut p) = (letters(), plain());
    for x in [&mut e, &mut p] {
        assert_eq!(run(x, "S-k _ g 4").preedit, "K是", "premise");
        run(x, "Left");
    }
    assert_eq!(run(&mut e, "g j _").preedit, "K書是");
    assert_eq!(units(&e), [token("K"), "ㄕㄨ".to_string(), "ㄕˋ".to_string()]);
    assert_eq!(run(&mut p, "g j _").preedit, "K舒適", "without the table the two syllables are the decoder's");
    let mut e = letters();
    type_syls(&mut e, "ㄋㄧˇ ㄏㄠˇ");
    run(&mut e, "Left");
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "你T恤好");
    // A syllable the table has no row for behind the token is today's, key by key.
    let (mut e, mut p) = (letters(), plain());
    for x in [&mut e, &mut p] {
        type_syls(x, "ㄋㄧˇ ㄏㄠˇ");
        run(x, "Left");
    }
    assert!(same(&outputs(&mut e, "S-t g 4"), &outputs(&mut p, "S-t g 4")));
}

/// The English part's writing follows the path shown (docs/spec/english-mixed.md §4.4): the table's while the path takes the mixed word, what was typed
/// when it does not.
#[test]
fn the_tokens_writing_follows_the_path() {
    let mut e = letters();
    run(&mut e, "c p _");
    assert_eq!(units(&e), [token("cp")], "premise: the keys are an English token, its reading as typed");
    assert_eq!(run(&mut e, "5 6").preedit, "CP值");
    assert_eq!(units(&e), [token("cp"), "ㄓˊ".to_string()], "the reading stays as typed");
    // ㄑㄧㄢˊ behind it: the n-gram decoder keeps the edge (值, then 前), so the writing stays the table's.
    assert_eq!(run(&mut e, "f u 0 6").preedit, "CP值前");
    assert!(run(&mut e, "Enter").commit == "CP值前" && e.frozen_words().is_empty());
    // ㄐㄧㄝ behind it: 直接 takes both syllables, the path has no mixed word, and the token is `cp` again. Backspace leaves 直 as the piece of the
    // word it deleted from (docs/spec/keys-and-composition.md §6.5), a fixed word over the syllable; with the syllable deleted and typed again it is CP值.
    assert_eq!(run(&mut e, "c p _ 5 6").preedit, "CP值");
    assert_eq!(run(&mut e, "r u , _").preedit, "cp直接");
    assert_eq!(run(&mut e, "BS").preedit, "cp直");
    assert_eq!(run(&mut e, "BS 5 6").preedit, "CP值");
    // The Shift letters of the user are written by the table too (`Beta版` for `BETA`).
    let mut e = plain();
    assert!(e.set_mixed_words("beta\tㄅㄢˇ\tBeta版\t1\n"));
    assert_eq!(run(&mut e, "S-b S-e S-t S-a 1 0 3").preedit, "Beta版");
}

/// English words typed with Shift are what they were: every output of `Kevin`, `OK`, `Windows` and Space is the same with the letter rows and with
/// the table without them (the prediction row is off here: with it on, `OK` shows the row of docs/spec/prediction.md §3.5).
#[test]
fn english_words_are_untouched() {
    for script in ["S-k e v i n _", "S-o S-k _", "S-w i n d o w s _", "S-k e v i n _ g j _", "S-o S-k _ _ s u 3"] {
        let (mut e, mut p) = (letters(), plain());
        assert!(p.set_mixed_words(NO_LETTERS));
        assert!(same(&outputs(&mut e, script), &outputs(&mut p, script)), "{script}");
    }
    let mut e = letters();
    run(&mut e, "S-k e v i n _");
    assert_eq!(units(&e), [token("Kevin")]);
}

/// A run typed in the ASCII state does not split, and neither does one in the middle of the composition.
#[test]
fn only_a_shift_run_at_the_end_splits() {
    let mut e = letters();
    e.set_ascii(true).unwrap();
    for c in ['K', 'g', 'j'] {
        e.key(Key::ch(c, 0)).unwrap();
    }
    assert_eq!(run(&mut e, "_").preedit, "Kgj ");
    assert_eq!(units(&e), [token("Kgj"), "_punct_ ".to_string()], "the ASCII state's run stays as typed");
    // The cursor in the middle: the keys are today's.
    let (mut e, mut p) = (letters(), plain());
    for x in [&mut e, &mut p] {
        type_syls(x, "ㄋㄧˇ ㄏㄠˇ");
        run(x, "Left");
    }
    assert!(same(&outputs(&mut e, "S-k g j _"), &outputs(&mut p, "S-k g j _")));
    assert_eq!(units(&e), ["ㄋㄧˇ".to_string(), token("Kgj"), "ㄏㄠˇ".to_string()]);
    // No table: every key is today's (the engine `plain` is the one the premises above read).
    let mut p = plain();
    assert!(!p.mixed_words_loaded());
    assert_eq!(run(&mut p, "c p _ 5 6").preedit, "cp值");
    // English mixing off (key scheme 1 makes the token `T` from Shift+T on a composition): the table's word is no candidate.
    let (mut e, mut p) = (letters(), plain());
    for x in [&mut e, &mut p] {
        x.set_key_scheme(1).unwrap();
        type_syls(x, "ㄋㄧˇ");
        x.set_english(false).unwrap();
    }
    assert!(same(&outputs(&mut e, "S-t v m 4"), &outputs(&mut p, "S-t v m 4")));
    assert_eq!(units(&e), ["ㄋㄧˇ".to_string(), token("T"), "ㄒㄩˋ".to_string()], "premise: the token and the row's reading");
}

/// Keys the table has no row for give the outputs of the engine without a table, key by key.
#[test]
fn without_a_hit_every_key_is_as_without_the_table() {
    for script in ["S-t g j _", "S-k v m 4", "S-z g j _", "c p _ 5 4", "S-g S-e S-t _ 1 j 6 2 k 7", "s u 3 c l 3 S-k BS BS", "S-k g BS j _"] {
        let (mut e, mut p) = (letters(), plain());
        e.set_prediction(false).unwrap();
        assert!(same(&outputs(&mut e, script), &outputs(&mut p, script)), "{script}");
    }
}

/// Choosing another word for the Han part: it is the user's fixed word, the path has no mixed word, and the token shows what was typed. The table's
/// word is back only when the chosen word is deleted and the reading typed again. Choosing the same character keeps the table's writing.
#[test]
fn another_word_stays() {
    let mut e = letters();
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "T恤", "premise");
    let list = listed(&mut e);
    assert!(list[0] == "T恤" && list.len() > 2, "the list is as before: the mixed word first: {list:?}");
    let other = list.iter().find(|w| w.chars().count() == 1 && *w != "恤").unwrap().clone();
    assert_eq!(choose(&mut e, &other).preedit, format!("T{other}"));
    assert_eq!(run(&mut e, "2 k 7").preedit, format!("T{other}的"));
    // The chosen word deleted and the syllable typed again behind the same token: the row's reading stands there, so the mixed word does.
    assert_eq!(run(&mut e, "BS BS v m 4").preedit, "T恤");
    // The English part goes back to what was typed with another word behind it, and stays the table's with the same character chosen.
    let mut e = letters();
    run(&mut e, "c p _ 5 6");
    let list = listed(&mut e);
    let other = list.iter().find(|w| w.chars().count() == 1 && *w != "值").unwrap().clone();
    assert_eq!(choose(&mut e, &other).preedit, format!("cp{other}"));
    assert_eq!(run(&mut e, "2 k 7").preedit, format!("cp{other}的"), "the chosen word stays");
    let mut e = letters();
    run(&mut e, "c p _ 5 6");
    assert_eq!(choose(&mut e, "值").preedit, "CP值");
    assert_eq!(run(&mut e, "2 k 7").preedit, "CP值的");
}

/// A writing chosen for the token from its list before any syllable stands behind it: the token keeps it and no mixed word is a candidate behind it
/// (docs/spec/english-mixed.md §4.4, §5.7). `cp`, `Cp` chosen, then ㄓˊ: `Cp` and what the engine without the table shows behind `cp`.
#[test]
fn a_chosen_writing_stops_the_edge() {
    let mut p = plain();
    let today: String = run(&mut p, "c p _ 5 6").preedit.chars().skip(2).collect();
    let mut e = letters();
    run(&mut e, "c p _");
    assert_eq!(listed(&mut e), ["cp", "Cp", "CP"], "premise: the token's writings");
    assert_eq!(choose(&mut e, "Cp").preedit, "Cp");
    assert_eq!(run(&mut e, "5 6").preedit, format!("Cp{today}"));
    assert_eq!(run(&mut e, "BS 5 6").preedit, format!("Cp{today}"), "and typed again");
    // The writing it already had counts as chosen too.
    let mut e = letters();
    run(&mut e, "c p _");
    assert_eq!(choose(&mut e, "cp").preedit, "cp");
    assert_eq!(run(&mut e, "5 6").preedit, format!("cp{today}"));
    // Control: not chosen, the mixed word.
    let mut e = letters();
    assert_eq!(run(&mut e, "c p _ 5 6").preedit, "CP值");
}

/// The same with the mixed word already shown, and a token whose own text is the table's writing (`T`): choosing `t` in front of `T恤` gives the
/// token that writing. 恤 stays for now as every word outside a pick does (frozen as shown, docs/spec/keys-and-composition.md §6.3); the reading
/// typed again behind the token is the decoder's (續, as without the table), not the mixed word.
#[test]
fn a_chosen_writing_takes_the_mixed_word_away() {
    let mut p = plain();
    assert_eq!(run(&mut p, "S-t v m 4").preedit, "T序", "premise: the decoder's word without the table");
    let mut e = letters();
    assert_eq!(run(&mut e, "S-t v m 4").preedit, "T恤", "premise");
    run(&mut e, "Left");
    assert_eq!(listed(&mut e), ["T", "t"], "premise: the cursor is behind the token, the list is its writings");
    assert_eq!(choose(&mut e, "t").preedit, "t恤");
    assert_eq!(e.frozen_words(), [(1, 2, "恤".to_string())], "the pick froze the word shown outside it");
    assert_eq!(run(&mut e, "End BS v m 4").preedit, "t序");
    // Deleting the token starts over: a new token has its edge.
    assert_eq!(run(&mut e, "BS BS S-t v m 4").preedit, "T恤");
}

/// Backspace takes one unit at a time; with the Han part gone the token shows what was typed.
#[test]
fn backspace_goes_unit_by_unit() {
    let mut e = letters();
    run(&mut e, "S-t v m 4");
    assert_eq!(run(&mut e, "BS").preedit, "T");
    assert_eq!(units(&e), [token("T")]);
    assert_eq!(run(&mut e, "v m 4").preedit, "T恤", "typed again, the word is back");
    run(&mut e, "BS BS");
    assert!(is_empty(&mut e), "a one-letter token goes whole");
    let mut e = letters();
    run(&mut e, "c p _ 5 6");
    let o = run(&mut e, "BS");
    assert!(o.preedit == "cp" && units(&e) == [token("cp")], "no mixed word behind it: the token as typed: {}", o.preedit);
    let o = run(&mut e, "BS");
    assert!(o.preedit == "c" && o.english_run_utf16_len == 1 && units(&e).is_empty(), "reopened as typed: {}", o.preedit);
    assert_eq!(run(&mut e, "p _").preedit, "cp");
    // Two syllables: the first alone is no row, the second completes it; Backspace and the syllable again complete it again.
    let mut e = letters();
    run(&mut e, "S-g e t _");
    let o = type_syls(&mut e, "ㄅㄨˊ");
    assert!(o.preedit.starts_with("Get") && e.frozen_words().is_empty(), "premise: one syllable of two is no row: {}", o.preedit);
    assert_eq!(type_syls(&mut e, "ㄉㄠˋ").preedit, "get不到");
    run(&mut e, "BS");
    assert_eq!(type_syls(&mut e, "ㄉㄠˋ").preedit, "get不到");
    // Arrows take the token whole.
    let o = run(&mut e, "Left Left Left");
    assert!(o.cursor_utf16 == 0 && o.preedit == "get不到");
}

/// The automatic word is never learned.
#[test]
fn the_automatic_word_is_not_learned() {
    let mut e = letters();
    let before = records(&e);
    run(&mut e, "S-k g j _");
    assert_eq!(run(&mut e, "Enter").commit, "K書");
    run(&mut e, "c p _ 5 6 f u 0 6");
    assert!(run(&mut e, "Enter").commit.starts_with("CP值"));
    assert_eq!(records(&e), before);
    // Nor in a commit that learns something else: a re-pick behind the automatic word is recorded, the word is not.
    run(&mut e, "S-k g j _ 2 k 7");
    let text = type_syls(&mut e, "ㄕˋ ㄕˊ").preedit;
    assert!(text.starts_with("K書的"), "premise: the mixed word stands: {text}");
    let shown: String = text.chars().skip(3).collect();
    let o = run(&mut e, "_");
    let other = items(&mut e, &o).into_iter().find(|w| *w != shown && w.chars().count() == 2).expect("another word of the two syllables");
    run(&mut e, "Esc");
    choose_span(&mut e, &other);
    assert_eq!(run(&mut e, "Enter").commit, format!("K書的{other}"));
    let new: Vec<(String, String)> = records(&e).into_iter().filter(|r| !before.contains(r)).collect();
    assert!(new.len() == 1 && new[0].1 == other && !new[0].0.starts_with("^en:"), "premise: the re-pick is learned, nothing under an en key: {new:?}");
}

/// The whole path of the App's engine (`Engine::new`: the digit table is read, so `5 6` goes through the digit layer) gives the same words.
#[test]
fn the_digit_layer_closes_the_syllable_too() {
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    assert!(e.set_mixed_words(LETTERS));
    assert_eq!(run(&mut e, "c p _ 5 6").preedit, "CP值");
    e.reset(ResetMode::Discard);
    assert_eq!(run(&mut e, "S-c S-p 5 6").preedit, "CP值");
    e.reset(ResetMode::Discard);
    assert_eq!(run(&mut e, "S-k g j _").preedit, "K書");
}

// ---- The row of an open English run (docs/spec/prediction.md §3.5) and its learning (docs/spec/learning.md §4.3) ----

/// The row switch on, the English completions off (the test hook): the mixed words of the row alone.
fn row_engine() -> Engine {
    let mut e = letters();
    e.set_prediction(true).unwrap();
    e.set_english_complete(false);
    e
}
/// As the App has it: the shipped table of mixed words, the shipped English table, the row with its completions.
fn app_row_engine() -> Engine {
    let mut e = plain();
    e.set_prediction(true).unwrap();
    assert!(e.set_mixed_words(&std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap()));
    assert!(e.load_auto_english(&root().join("data/lexicon/english.tsv")));
    e
}
fn en_records(e: &Engine) -> Vec<(String, String, String, f64)> {
    e.learner().records().iter().filter(|r| r.context.starts_with("^en:")).map(|r| (r.context.clone(), r.reading.join(" "), r.word.clone(), r.weight)).collect()
}

/// Shift+K: the row is the writings of the K rows, by count, then by writing; the hint's place is the row's (the output has candidates and
/// the run's range).
#[test]
fn the_run_row_lists_the_rows_by_count() {
    let mut p = plain();
    p.set_prediction(true).unwrap();
    p.set_english_complete(false);
    let o = run(&mut p, "S-k");
    assert!(o.candidates.is_empty() && o.english_run_utf16_len == 1, "premise: without the table an open run has no mixed words");
    let mut e = row_engine();
    let o = run(&mut e, "S-k");
    assert_eq!(o.candidates, ["K書", "K歌", "K金"]);
    assert!(o.selected.is_none() && o.total == 3 && o.english_run_utf16_len == 1 && o.preedit == "K");
    // A lower-case letter or a Zhuyin key: the run is no longer the letters alone, the row goes.
    let o = run(&mut e, "e");
    assert!(o.candidates.is_empty() && o.preedit == "Ke" && o.english_run_utf16_len == 2);
    // Backspace to the letters again: the row is back.
    assert_eq!(run(&mut e, "BS").candidates, ["K書", "K歌", "K金"]);
    // Another upper-case letter: the rows of both letters, none here.
    assert!(run(&mut e, "S-t").candidates.is_empty());
    e.reset(ResetMode::Discard);
    assert_eq!(run(&mut e, "S-o S-k").candidates, ["OK繃"]);
}

/// One writing is listed once however many rows have it; choosing it takes the row with the largest count, and of equal counts the
/// smallest reading string.
#[test]
fn one_writing_is_listed_once() {
    let mut e = row_engine();
    let o = run(&mut e, "S-g S-e S-t");
    assert_eq!(o.candidates, ["get不到"]);
    let o = run(&mut e, "Tab Enter");
    assert!(o.preedit == "get不到" && o.commit.is_empty(), "{}", o.preedit);
    assert!("ㄅㄨˊ ㄉㄠˋ" < "ㄅㄨˋ ㄉㄠˋ", "premise: the smaller reading string");
    assert_eq!(units(&e), [token("GET"), "ㄅㄨˊ".to_string(), "ㄉㄠˋ".to_string()]);
    let mut e = row_engine();
    assert_eq!(run(&mut e, "S-h S-o S-l S-d").candidates, ["hold不住"]);
    run(&mut e, "Tab 1");
    assert_eq!(units(&e), [token("HOLD"), "ㄅㄨˋ".to_string(), "ㄓㄨˋ".to_string()], "the row with the larger count");
}

/// A row marked `nopredict` is left out of the run's row and is otherwise a row: the split at the closing key, the automatic word and the list's
/// first item are as without the mark. Of two rows with one writing, the unmarked one is still listed. The shipped table marks `A片`.
#[test]
fn a_nopredict_row_is_not_in_the_run_row() {
    const T: &str = "a\tㄆㄧㄢˋ\tA片\t9\tnopredict\na\tㄎㄚ\tA咖\t5\nget\tㄅㄨˊ ㄉㄠˋ\tget不到\t50\tnopredict\nget\tㄅㄨˋ ㄉㄠˋ\tget不到\t50\n";
    let unmarked = T.replace("\tnopredict", "");
    let make = |t: &str| {
        let mut e = plain();
        e.set_prediction(true).unwrap();
        e.set_english_complete(false);
        assert!(e.set_mixed_words(t) && e.mixed_words().len() == 4);
        e
    };
    assert_eq!(run(&mut make(&unmarked), "S-a").candidates, ["A片", "A咖"], "premise: without the mark the row leads by its count");
    let mut e = make(T);
    assert_eq!(run(&mut e, "S-a").candidates, ["A咖"]);
    let o = run(&mut e, "q u 0 4");
    assert!(o.preedit == "A片" && o.commit.is_empty(), "the automatic word: {}", o.preedit);
    assert_eq!(units(&e), [token("A"), "ㄆㄧㄢˋ".to_string()]);
    assert_eq!(listed(&mut e).first().map(String::as_str), Some("A片"), "the list's first item");
    let mut e = make(T);
    assert_eq!(run(&mut e, "S-g S-e S-t").candidates, ["get不到"]);
    run(&mut e, "Tab Enter");
    assert_eq!(units(&e), [token("GET"), "ㄅㄨˋ".to_string(), "ㄉㄠˋ".to_string()], "the unmarked row's reading");
    // The shipped table, as the App has it.
    let mut e = app_row_engine();
    let o = run(&mut e, "S-a");
    assert!(o.candidates.contains(&"A卡".to_string()) && !o.candidates.contains(&"A片".to_string()), "{:?}", o.candidates);
    assert_eq!(run(&mut e, "q u 0 4").preedit, "A片");
    assert_eq!(listed(&mut e).first().map(String::as_str), Some("A片"));
}

/// docs/spec/prediction.md §3.5: an English word marked `nopredict` in the shipped english.tsv (data/english-nopredict.txt) is no completion,
/// and neither are its writings from the other two lists; unmarked words of the same start are listed as before. The G點 row of the mixed
/// words is marked too: it is not in the row of `G`, and G + ㄉㄧㄢˇ still turns into G點.
#[test]
fn marked_english_words_are_no_completions() {
    let listed_words: Vec<String> = std::fs::read_to_string(root().join("data/english-nopredict.txt"))
        .unwrap()
        .lines()
        .map(|l| l.split('#').next().unwrap().trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let table = std::fs::read_to_string(root().join("data/lexicon/english.tsv")).unwrap();
    let marked: Vec<&str> = table.lines().filter_map(|l| l.strip_prefix("E\t")).filter(|l| l.ends_with("\tnopredict")).map(|l| l.split('\t').next().unwrap()).collect();
    let mut a = listed_words.clone();
    a.sort();
    let mut b: Vec<String> = marked.iter().map(|w| w.to_string()).collect();
    b.sort();
    assert!(!a.is_empty() && a == b, "the marked E rows are exactly the list");
    let mut e = app_row_engine();
    for (keys, banned, kept) in [("S-p o r", "porn", "port"), ("S-f u c", "fuck", "fuc"), ("S-s e x", "sexy", "sex")] {
        e.reset(ResetMode::Discard);
        let o = run(&mut e, keys);
        let lower: Vec<String> = o.candidates.iter().map(|w| w.to_lowercase()).collect();
        assert!(lower.iter().all(|w| !listed_words.contains(w)), "{keys}: a listed word is offered: {:?}", o.candidates);
        assert!(!lower.contains(&banned.to_string()), "{keys}: {banned} is offered");
        assert!(lower.iter().any(|w| w.starts_with(kept)) || lower.is_empty(), "{keys}: the unmarked words of the start stay: {:?}", o.candidates);
    }
    // G點: out of the row of G, still the automatic word.
    e.reset(ResetMode::Discard);
    assert!(!run(&mut e, "S-g").candidates.contains(&"G點".to_string()));
    assert_eq!(run(&mut e, "2 u 0 3").preedit, "G點", "G + ㄉㄧㄢˇ is still the automatic word");
}

/// Choosing the first item (Tab, Enter), another by its digit, or by a click: the token, the row's syllables, the writing shown, nothing sent.
#[test]
fn choosing_from_the_run_row() {
    let mut e = row_engine();
    run(&mut e, "S-k");
    let o = run(&mut e, "Tab");
    assert!(o.selected == Some(0) && o.candidates.len() == 3 && o.preedit == "K");
    let o = run(&mut e, "Enter");
    assert!(o.preedit == "K書" && o.commit.is_empty() && o.english_run_utf16_len == 0 && o.cursor_utf16 == 2, "{}", o.preedit);
    assert_eq!(units(&e), [token("K"), "ㄕㄨ".to_string()]);
    assert!(e.frozen_words().is_empty(), "nothing is fixed: the syllable is decoded as if it had been typed");
    // A syllable typed behind the chosen word is decoded with it (docs/spec/decoder.md §4.7): K書是, as after typing the reading.
    assert_eq!(run(&mut e, "g 4").preedit, "K書是");
    assert_eq!(run(&mut e, "Enter").commit, "K書是");
    run(&mut e, "S-k Tab");
    assert_eq!(run(&mut e, "2").preedit, "K歌");
    assert_eq!(units(&e), [token("K"), "ㄍㄜ".to_string()]);
    e.reset(ResetMode::Discard);
    run(&mut e, "S-k");
    let o = e.pick(2).unwrap().expect("a click on the row");
    assert!(o.preedit == "K金" && o.commit.is_empty());
    // Not choosing: the keys are today's, and the row never changes what they do.
    let (mut e, mut p) = (row_engine(), plain());
    let (a, b) = (outputs(&mut e, "S-k e v i n _"), outputs(&mut p, "S-k e v i n _"));
    assert!(same(&a[1..], &b[1..]) && a[0].preedit == b[0].preedit && a[0].commit == b[0].commit);
}

/// Off, in the ASCII state, or with no row for the letters: every output is today's (no candidates: the shell shows the hint).
#[test]
fn no_run_row_without_its_conditions() {
    let (mut e, mut p) = (letters(), plain());
    assert!(same(&outputs(&mut e, "S-k S-o BS"), &outputs(&mut p, "S-k S-o BS")), "the row switch is off in both");
    let (mut e, mut p) = (row_engine(), plain());
    p.set_prediction(true).unwrap();
    p.set_english_complete(false);
    assert!(same(&outputs(&mut e, "S-z S-z BS"), &outputs(&mut p, "S-z S-z BS")), "no row of the table for Z");
    for x in [&mut e, &mut p] {
        x.reset(ResetMode::Discard);
        x.set_ascii(true).unwrap();
    }
    let (a, b) = (e.key(Key::ch('K', 0)).unwrap(), p.key(Key::ch('K', 0)).unwrap());
    assert!(a == b && a.candidates.is_empty() && a.english_run_utf16_len == 1, "the ASCII state's run");
    // A setting that ends the run takes the row with it.
    let mut e = row_engine();
    assert_eq!(run(&mut e, "S-k").candidates, ["K書", "K歌", "K金"], "premise");
    let o = e.set_english(false).unwrap();
    assert!(o.candidates.is_empty() && o.preedit == "K" && o.english_run_utf16_len == 0 && units(&e) == [token("K")]);
    // The cursor not at the end: no row.
    let mut e = row_engine();
    type_syls(&mut e, "ㄋㄧˇ ㄏㄠˇ");
    assert!(run(&mut e, "Left S-k").candidates.is_empty());
}

/// With learning on, a chosen item that is sent as chosen is recorded under `^en:` + the letters, weight 1; the next row has it first even with
/// the smaller count. Learning off, Esc, a changed word: nothing is recorded. Clearing puts the row back in count order.
#[test]
fn a_chosen_item_is_learned_under_the_en_key() {
    let dir = std::env::temp_dir().join(format!("shanjie-mixed-learn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("learning.tsv");
    let mut e = row_engine();
    e.learning_open(&dir).unwrap();
    let lines = |f: &Path| -> Vec<String> { std::fs::read_to_string(f).map(|t| t.lines().skip(1).map(String::from).collect()).unwrap_or_default() };
    assert!(lines(&file).is_empty() && en_records(&e).is_empty(), "premise: nothing learned yet");
    // Learning off at the pick, or at the commit: nothing.
    e.set_learning(false);
    run(&mut e, "S-k Tab 2");
    assert_eq!(run(&mut e, "Enter").commit, "K歌");
    e.set_learning(true);
    run(&mut e, "S-k Tab 2");
    e.set_learning(false);
    assert_eq!(run(&mut e, "Enter").commit, "K歌");
    e.set_learning(true);
    assert!(lines(&file).is_empty() && en_records(&e).is_empty(), "learning off: the file and the memory are as they were");
    // Esc, a reset, and a word changed before the commit: nothing.
    run(&mut e, "S-k Tab 2 Esc");
    assert!(is_empty(&mut e));
    run(&mut e, "S-k Tab 2");
    e.reset(ResetMode::Commit);
    run(&mut e, "S-k Tab 2");
    let other = listed(&mut e).into_iter().find(|w| w.chars().count() == 1 && w != "歌").unwrap();
    choose(&mut e, &other);
    assert_eq!(run(&mut e, "Enter").commit, format!("K{other}"));
    run(&mut e, "S-k Tab 2 BS");
    assert_eq!(run(&mut e, "Enter").commit, "K");
    // Deleted and typed again: the word stands again, but it is no longer the pick.
    assert_eq!(run(&mut e, "S-k Tab 2 BS e k _").preedit, "K歌");
    assert_eq!(run(&mut e, "Enter").commit, "K歌");
    // The syllable typed behind the pick took the word apart (the hook's small bonus makes it so): the text sent is not the row's writing.
    e.set_mixed_bonus(0.01);
    assert_eq!(run(&mut e, "S-t Tab 1 g 4").preedit, "T敘事");
    assert_eq!(run(&mut e, "Enter").commit, "T敘事");
    e.set_mixed_bonus(core::lm::MIXED_BONUS);
    assert!(lines(&file).is_empty() && en_records(&e).is_empty(), "Esc, reset, another word, a deleted word, a word taken apart: nothing recorded");
    // Chosen and sent.
    assert_eq!(run(&mut e, "S-k").candidates, ["K書", "K歌", "K金"], "premise: the count order");
    run(&mut e, "Tab 2");
    assert_eq!(run(&mut e, "Enter").commit, "K歌");
    assert_eq!(en_records(&e), [("^en:k".to_string(), "ㄍㄜ".to_string(), "K歌".to_string(), 1.0)]);
    assert_eq!(lines(&file), [format!("^en:k\tㄍㄜ\tK歌\t1\t{DAY}")]);
    assert_eq!(records(&e).len(), 1, "nothing else: no global record, nothing halved");
    assert_eq!(run(&mut e, "S-k").candidates, ["K歌", "K書", "K金"], "the learned item first, the smaller count notwithstanding");
    run(&mut e, "Esc");
    // The record is read back by a new engine, and pruning keeps it as it is.
    let mut again = row_engine();
    again.learning_open(&dir).unwrap();
    assert_eq!(en_records(&again), en_records(&e));
    assert_eq!(run(&mut again, "S-k").candidates, ["K歌", "K書", "K金"]);
    // Only this row reads it: typing ㄍㄜ alone decodes, lists and predicts as with no record.
    let mut none = row_engine();
    for script in ["e k _", "e k _ 2 k 7", "e k", "s u 3 e k _"] {
        for x in [&mut e, &mut none] {
            x.reset(ResetMode::Discard);
        }
        assert!(same(&outputs(&mut e, script), &outputs(&mut none, script)), "{script}");
        assert_eq!(listed(&mut e), listed(&mut none), "{script}");
    }
    e.reset(ResetMode::Discard);
    // Clearing forgets it: the count order again.
    e.learning_clear().unwrap();
    assert!(en_records(&e).is_empty());
    assert_eq!(run(&mut e, "S-k").candidates, ["K書", "K歌", "K金"]);
    drop((e, again));
    let _ = std::fs::remove_dir_all(&dir);
}

/// ⌘⌫ on an entered item of the run's row forgets its record like any other.
#[test]
fn forgetting_an_item_of_the_run_row() {
    let mut e = row_engine();
    run(&mut e, "S-k Tab 2 Enter");
    assert_eq!(en_records(&e).len(), 1, "premise: learned");
    let o = run(&mut e, "S-k Tab");
    assert!(o.candidates[0] == "K歌" && o.selected == Some(0));
    let o = e.key(key_of(FORGET)).unwrap();
    assert!(en_records(&e).is_empty());
    assert_eq!(o.candidates, ["K書", "K歌", "K金"]);
}

// ---- The check when the table is built (docs/spec/english-mixed.md §5.7): no English word, typed with Shift, runs into a row ----

/// The words of `words` that, typed with the first letter or every letter in upper case and then Space, come out otherwise with `table` than
/// without one: the split of docs/spec/english-mixed.md §4.3 took them (the engines here are the lexicon alone: the split reads nothing else).
fn collisions(table: &str, words: &[String]) -> Vec<String> {
    let s = shared();
    let make = |t: Option<&str>| {
        let mut e = Engine::with_lexicon(s.lex.clone(), Layout::Standard);
        e.set_prediction(false).unwrap();
        e.set_english(true).unwrap();
        assert!(t.is_none_or(|t| e.set_mixed_words(t)), "the table loads");
        e
    };
    let (mut with, mut without) = (make(Some(table)), make(None));
    let mut hit = Vec::new();
    for w in words {
        let lower = w.to_ascii_lowercase();
        let capital = format!("{}{}", lower[..1].to_ascii_uppercase(), &lower[1..]);
        for form in [capital, lower.to_ascii_uppercase()] {
            let typed = |e: &mut Engine| {
                e.reset(ResetMode::Discard);
                for c in form.chars() {
                    e.key(Key::ch(c.to_ascii_lowercase(), if c.is_ascii_uppercase() { MOD_SHIFT } else { 0 })).unwrap();
                }
                e.key(Key::new(KeyKind::Space)).unwrap();
                e.syllables().to_vec()
            };
            if typed(&mut with) != typed(&mut without) {
                hit.push(form);
            }
        }
    }
    hit
}

#[test]
fn the_table_check_finds_a_word_that_replays_into_a_row() {
    assert_eq!(collisions("k\tㄍㄜ\tK歌\t1\n", &["keke".to_string(), "kevin".to_string()]), ["Keke"], "`Keke` and Space replays to ㄍㄜ");
    assert!(collisions("k\tㄕㄨ\tK書\t1\n", &["keke".to_string()]).is_empty());
}

/// The shipped table against the English words the core knows (the `E` rows of `english.tsv` that start with a letter, and the two lists of official
/// writings), row by row: the (row, word) pairs that run into each other are exactly the list of docs/spec/english-mixed.md §14, and so is whether the
/// word is still to be had (typed with Shift on its first letter and then Space, the window Down opens lists it).
#[test]
fn the_words_that_run_into_shipped_rows_are_the_documented_ones() {
    let read = |p: &str| std::fs::read_to_string(root().join(p)).unwrap();
    let table = read("data/lexicon/mixed-words.tsv");
    let mut words: Vec<String> =
        read("data/lexicon/english.tsv").lines().filter_map(|l| l.strip_prefix("E\t")).map(|l| l.split('\t').next().unwrap().to_string()).collect();
    for p in ["data/english-extra.txt", "data/lexicon/names-english.txt"] {
        words.extend(read(p).lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from));
    }
    words.retain(|w| w.as_bytes()[0].is_ascii_alphabetic() && w.is_ascii());
    assert!(words.len() > 30_000, "premise: the word lists are read ({})", words.len());
    let mut e = Engine::with_lexicon(shared().lex.clone(), Layout::Standard);
    e.set_prediction(false).unwrap();
    e.set_english(true).unwrap();
    assert!(e.set_mixed_words(&table) && e.load_auto_english(&root().join("data/lexicon/english.tsv")));
    let mut got: Vec<String> = Vec::new();
    for row in table.lines().filter(|l| !l.starts_with('#')) {
        let f: Vec<&str> = row.split('\t').collect();
        let first = row.as_bytes()[0];
        let of_letter: Vec<String> = words.iter().filter(|w| w.as_bytes()[0].to_ascii_lowercase() == first).cloned().collect();
        for form in collisions(&format!("{row}\n"), &of_letter) {
            e.reset(ResetMode::Discard);
            for c in form.chars() {
                e.key(Key::ch(c.to_ascii_lowercase(), if c.is_ascii_uppercase() { MOD_SHIFT } else { 0 })).unwrap();
            }
            e.key(Key::new(KeyKind::Space)).unwrap();
            let kept = listed(&mut e).contains(&form);
            got.push(format!("{} {} {}|{form}|{}", f[0], f[1], f[2], if kept { "是" } else { "否" }));
        }
    }
    got.sort();
    // The list of §14: table lines `| `row` | word | 是 or 否 ... |` under the marker line.
    let spec = read("docs/spec/english-mixed.md");
    let part = spec.split("<!-- mixed-collisions -->").nth(1).expect("the marker of the list in docs/spec/english-mixed.md §14");
    let mut want: Vec<String> = part
        .lines()
        .skip(1)
        .take_while(|l| l.trim_start().starts_with('|'))
        .filter(|l| l.contains('`'))
        .map(|l| {
            let c: Vec<&str> = l.trim().trim_matches('|').split('|').map(str::trim).collect();
            format!("{}|{}|{}", c[0].trim_matches('`'), c[1], c[2].chars().next().unwrap())
        })
        .collect();
    want.sort();
    assert!(got.len() >= 6, "premise: the shipped table has rows English words run into");
    assert_eq!(got, want, "the list of docs/spec/english-mixed.md §14 is not what the check finds");
}

/// The English word a split took apart is in the window (docs/spec/english-mixed.md §4.3): behind the mixed word, or first when the row has more
/// syllables to come; choosing it gives the word back as one token that the table leaves alone. The three are shipped rows that English words of
/// `english.tsv` run into: `Karaoke` and Space replays to ㄍㄜ (K歌), `Nh4` closes ㄘˋ with its own `4` (N次), `Cm3` closes ㄩˇ with its `3`
/// (the first syllable of C語言).
#[test]
fn the_word_a_split_took_apart_is_listed() {
    let mut e = app_row_engine();
    e.set_prediction(false).unwrap();
    let o = run(&mut e, "S-k a r a o k e _");
    assert!(o.preedit == "K歌" && units(&e) == [token("K"), "ㄍㄜ".to_string()], "premise: the split took the word: {}", o.preedit);
    let list = listed(&mut e);
    assert!(list[0] == "K歌" && list[1] == "Karaoke", "{:?}", &list[..3]);
    let o = choose(&mut e, "Karaoke");
    assert!(o.preedit == "Karaoke" && o.commit.is_empty() && units(&e) == [token("Karaoke")]);
    let before = records(&e);
    assert_eq!(run(&mut e, "e k _").preedit.chars().take(7).collect::<String>(), "Karaoke");
    assert_eq!(run(&mut e, "Enter").commit.chars().take(7).collect::<String>(), "Karaoke");
    assert_eq!(records(&e), before, "not learned");
    // A tone key closed the run: the key is part of the word.
    let o = run(&mut e, "S-n h 4");
    assert!(o.preedit == "N次" && units(&e) == [token("N"), "ㄘˋ".to_string()], "premise: {}", o.preedit);
    let list = listed(&mut e);
    assert!(list[0] == "N次" && list[1] == "Nh4", "{:?}", &list[..3]);
    assert_eq!(choose(&mut e, "Nh4").preedit, "Nh4");
    assert_eq!(units(&e), [token("Nh4")]);
    e.reset(ResetMode::Discard);
    // The first syllable of a longer row: no mixed word yet, the English word is the first item.
    let o = run(&mut e, "S-c m 3");
    assert!(units(&e) == [token("C"), "ㄩˇ".to_string()] && e.frozen_words().is_empty(), "premise: split, nothing fixed: {}", o.preedit);
    assert_eq!(listed(&mut e)[0], "Cm3");
    // Gone once another syllable is typed, or the cursor has left.
    run(&mut e, "u 0 6");
    assert!(!listed(&mut e).contains(&"Cm3".to_string()));
    e.reset(ResetMode::Discard);
    run(&mut e, "S-k a r a o k e _ Left Right");
    assert!(!listed(&mut e).contains(&"Karaoke".to_string()));
    // Keys that are no English word leave nothing: `Kgj` is none.
    e.reset(ResetMode::Discard);
    run(&mut e, "S-k g j _");
    let list = listed(&mut e);
    assert!(list[0] == "K書" && !list.iter().any(|w| w.eq_ignore_ascii_case("kgj")), "{:?}", &list[..3]);
}

/// English completions (docs/spec/prediction.md §3.5): behind the mixed words of the letters, the English words that start with the run's letters, by
/// count; at least three of the nine places are theirs.
#[test]
fn the_run_row_completes_english_words() {
    let mut e = app_row_engine();
    let table = std::fs::read_to_string(root().join("data/lexicon/mixed-words.tsv")).unwrap();
    let k_rows = table.lines().filter(|l| l.starts_with("k\t")).count();
    let o = run(&mut e, "S-k");
    assert!(k_rows >= 2 && o.candidates.len() == 9 && o.selected.is_none() && o.english_run_utf16_len == 1, "{:?}", o.candidates);
    let (mixed, words) = o.candidates.split_at(k_rows.min(6));
    assert!(mixed.iter().all(|w| w.chars().any(|c| !c.is_ascii())) && words.len() >= 3, "the mixed words first: {:?}", o.candidates);
    assert!(words.iter().all(|w| w.starts_with('K') && w.is_ascii() && w.len() > 1), "then English words of K: {words:?}");
    assert!(words[0] == "Kd" && words[1] == "Kt", "by the count of the E rows (kd 24134, kt 18684): {words:?}");
    // A lower-case letter: the mixed words go, the completions of `Ke` stay; the typed letters are kept as typed.
    let o = run(&mut e, "e");
    assert!(!o.candidates.is_empty() && o.candidates.iter().all(|w| w.starts_with("Ke") && w.len() > 2), "{:?}", o.candidates);
    assert_eq!(o.candidates[0], "Kerr", "the most counted word of `ke` (kerr 8426)");
    assert!(run(&mut e, "v").candidates.contains(&"Kevin".to_string()));
    // `Kar...`: every item starts with what is typed; `Karaoke` is reached.
    e.reset(ResetMode::Discard);
    let o = run(&mut e, "S-k a r");
    assert!(o.candidates.len() >= 3 && o.candidates.iter().all(|w| w.starts_with("Kar")), "{:?}", o.candidates);
    assert!(run(&mut e, "a o").candidates.contains(&"Karaoke".to_string()));
    // Choosing one: the run is that word as an English token; nothing is sent, nothing learned.
    let before = records(&e);
    let o = run(&mut e, "Tab");
    let first = o.candidates[0].clone();
    let o = run(&mut e, "Enter");
    assert!(o.preedit == first && o.commit.is_empty() && o.english_run_utf16_len == 0 && o.candidates.is_empty(), "{}", o.preedit);
    assert_eq!(units(&e), [token(&first)]);
    assert_eq!(run(&mut e, "Enter").commit, first);
    assert_eq!(records(&e), before);
    // A click chooses too; ⌘⌫ on an entered completion forgets nothing and changes nothing.
    run(&mut e, "S-w");
    let o = run(&mut e, "Tab");
    assert!(!o.candidates.is_empty() && o.candidates.iter().all(|w| w.starts_with('W') && w.is_ascii()), "a letter without mixed words lists English only: {:?}", o.candidates);
    let again = e.key(key_of(FORGET)).unwrap();
    assert!(again.candidates == o.candidates && again.selected == o.selected);
    let word = o.candidates[1].clone();
    assert_eq!(e.pick(1).unwrap().unwrap().preedit, word);
    e.reset(ResetMode::Discard);
    // Two upper-case letters first: a word without an official writing is all upper case; one with an official writing keeps it.
    let o = run(&mut e, "S-o S-k");
    let ok_rows = table.lines().filter(|l| l.starts_with("ok\t")).count();
    assert!(o.candidates[..ok_rows].iter().all(|w| w.starts_with("OK") && !w.is_ascii()), "{:?}", o.candidates);
    assert!(o.candidates[ok_rows..].iter().all(|w| w.starts_with("OK") && *w == w.to_ascii_uppercase()) && o.candidates.contains(&"OKAY".to_string()), "{:?}", o.candidates);
    e.reset(ResetMode::Discard);
    assert!(run(&mut e, "S-c h a t g").candidates.contains(&"ChatGPT".to_string()), "the official writing");
    // No completion at all: no row (the shell shows its hint).
    e.reset(ResetMode::Discard);
    let o = run(&mut e, "S-z q x j z");
    assert!(o.candidates.is_empty() && o.english_run_utf16_len == 5);
    // Not in the ASCII state, not with the row off, not with a digit on the run.
    e.reset(ResetMode::Discard);
    assert!(run(&mut e, "S-k 8").candidates.is_empty());
    // A letters-only run opened by a direct mixed-English revert (without Shift) gets English completions too (e.g. `所以nvi` -> `NVIDIA`),
    // while keeping non-official completions in the typed prefix case, Esc Zhuyin replay, and Space settlement intact.
    e.reset(ResetMode::Discard);
    type_syls(&mut e, "ㄙㄨㄛˇ ㄧˇ");
    let o = run(&mut e, "n v i");
    assert_eq!(o.preedit, "所以nvi");
    assert_eq!(o.english_run_utf16_len, 3);
    assert!(o.selected.is_none() && o.candidates.contains(&"NVIDIA".to_string()), "direct revert `所以nvi` lists NVIDIA: {:?}", o.candidates);
    assert!(o.candidates.iter().all(|w| w.is_ascii() && w.to_ascii_lowercase().starts_with("nvi") && w.len() > 3), "{:?}", o.candidates);
    // Picking NVIDIA from the reverted run replaces the run with the official English token without sending.
    let o = run(&mut e, "Tab");
    let nv_idx = o.candidates.iter().position(|w| w == "NVIDIA").expect("NVIDIA in row");
    let o = e.pick(nv_idx).unwrap().unwrap();
    assert!(o.preedit == "所以NVIDIA" && o.commit.is_empty() && o.english_run_utf16_len == 0 && o.candidates.is_empty(), "{}", o.preedit);
    // Passive reverted run still supports Esc Zhuyin replay and digits clear the row.
    e.reset(ResetMode::Discard);
    let o = run(&mut e, "s p e e");
    assert!(o.selected.is_none() && o.candidates.contains(&"speed".to_string()), "direct revert `spee` lists speed: {:?}", o.candidates);
    assert!(run(&mut e, "8").candidates.is_empty(), "a digit on a reverted run clears the row");
    e.reset(ResetMode::Discard);
    let o = run(&mut e, "n v i");
    assert!(o.candidates.contains(&"NVIDIA".to_string()));
    let esc = run(&mut e, "Esc");
    assert!(esc.english_run_utf16_len == 0 && esc.candidates.is_empty(), "Esc still replays reverted run to Zhuyin: {:?}", esc.preedit);
    // Reverted run with prediction off or cursor not at end has no row.
    e.reset(ResetMode::Discard);
    type_syls(&mut e, "ㄋㄧˇ ㄏㄠˇ");
    assert!(run(&mut e, "Left n v i").candidates.is_empty(), "cursor not at end: no row on reverted run");
    e.reset(ResetMode::Discard);
    let mut p = plain();
    for x in [&mut e, &mut p] {
        x.set_prediction(false).unwrap();
    }
    assert!(same(&outputs(&mut e, "S-k e v i n _"), &outputs(&mut p, "S-k e v i n _")), "the row off: today's outputs");
    e.reset(ResetMode::Discard);
    assert!(run(&mut e, "n v i").candidates.is_empty(), "prediction off: no row on reverted run");
    for x in [&mut e, &mut p] {
        x.reset(ResetMode::Discard);
        x.set_prediction(true).unwrap();
        x.set_ascii(true).unwrap();
    }
    let (a, b) = (e.key(Key::ch('K', 0)).unwrap(), p.key(Key::ch('K', 0)).unwrap());
    assert!(a.candidates.is_empty() && a.preedit == b.preedit && a.english_run_utf16_len == 1, "the ASCII state's run has no row");
}

/// The places of the row: nine in all; the English completions get three when the mixed words alone would fill it.
#[test]
fn the_run_row_keeps_three_places_for_english() {
    let rows: String = "書歌金卡車站線路片".chars().zip(["ㄕㄨ", "ㄍㄜ", "ㄐㄧㄣ", "ㄎㄚˇ", "ㄔㄜ", "ㄓㄢˋ", "ㄒㄧㄢˋ", "ㄌㄨˋ", "ㄆㄧㄢˋ"]).enumerate().map(|(i, (c, r))| format!("k\t{r}\tK{c}\t{}\n", 100 - i)).collect();
    let mut e = plain();
    e.set_prediction(true).unwrap();
    assert!(e.set_mixed_words(&rows) && e.load_auto_english(&root().join("data/lexicon/english.tsv")));
    let o = run(&mut e, "S-k");
    assert_eq!(o.candidates[..6], ["K書", "K歌", "K金", "K卡", "K車", "K站"], "six of the nine mixed words");
    assert!(o.candidates.len() == 9 && o.candidates[6..].iter().all(|w| w.is_ascii()), "{:?}", o.candidates);
    e.set_english_complete(false);
    e.reset(ResetMode::Discard);
    assert_eq!(run(&mut e, "S-k").candidates.len(), 9, "without completions all nine are mixed words");
}

/// docs/spec/prediction.md §3.5, the cost of the completions per key: the 200 most counted words of `english.tsv`, each typed with Shift on its first
/// letter, the other letters, Space, then a reset, on the App's engine. Five rounds, in each the completions on and off in turn; the p95 of the key
/// time with them on is not more than 1 ms above the p95 with them off (the medians of the rounds). macOS only: the CI job that measures.
#[cfg(target_os = "macos")]
#[test]
fn timing_english_completions() {
    use std::time::{Duration, Instant};
    let text = std::fs::read_to_string(root().join("data/lexicon/english.tsv")).unwrap();
    let mut words: Vec<(u64, &str)> = text
        .lines()
        .filter_map(|l| l.strip_prefix("E\t"))
        .filter_map(|l| l.split_once('\t'))
        .filter(|(w, _)| w.bytes().all(|b| b.is_ascii_lowercase()))
        .map(|(w, n)| (n.split('\t').next().unwrap().parse().unwrap(), w)) // the count is the third field; a fourth (`nopredict`) may follow
        .collect();
    words.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    words.truncate(200);
    assert_eq!(words.len(), 200);
    let mut e = Engine::new(&root().join("data/lexicon"), Layout::Standard).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    assert!(e.mixed_words_loaded() && e.auto_table_loaded(), "premise: the App's tables");
    let pass = |e: &mut Engine, on: bool| -> (Duration, usize) {
        e.set_english_complete(on);
        let (mut times, mut rows) = (Vec::new(), 0);
        for (_, w) in &words {
            let mut keys: Vec<Key> = w.chars().enumerate().map(|(i, c)| Key::ch(c, if i == 0 { MOD_SHIFT } else { 0 })).collect();
            keys.push(Key::new(KeyKind::Space));
            for k in keys {
                let t = Instant::now();
                let o = e.key(k).unwrap();
                times.push(t.elapsed());
                rows += usize::from(!o.candidates.is_empty() && o.english_run_utf16_len > 0);
            }
            e.reset(ResetMode::Discard);
        }
        times.sort();
        (times[times.len() * 95 / 100], rows)
    };
    pass(&mut e, true); // warm: the word list is built at the first use
    let (mut on, mut off) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        let (t, rows) = pass(&mut e, true);
        assert!(rows > 400, "premise: the keys show rows with the completions on ({rows})");
        on.push(t);
        off.push(pass(&mut e, false).0);
    }
    on.sort();
    off.sort();
    let (on, off) = (on[2], off[2]);
    println!("english completions: key p95 {:.3} ms on, {:.3} ms off", on.as_secs_f64() * 1e3, off.as_secs_f64() * 1e3);
    assert!(on <= off + Duration::from_millis(1), "the completions add more than 1 ms to the key p95");
}

// ---- The mixed word in the decoder, on the engine as the App builds it (docs/spec/decoder.md §4.7, docs/spec/english-mixed.md §14) ----

use core::lm::Profile;
use core::tinylm::RerankLevel;

/// Chat and formal by the three strengths of the semantic correction.
const SETTINGS: [(Profile, RerankLevel); 6] = [
    (Profile::Chat, RerankLevel::Conservative),
    (Profile::Chat, RerankLevel::Standard),
    (Profile::Chat, RerankLevel::Aggressive),
    (Profile::Formal, RerankLevel::Conservative),
    (Profile::Formal, RerankLevel::Standard),
    (Profile::Formal, RerankLevel::Aggressive),
];

/// The shipped lexicon with the App's default packs, the shipped models with the rerank model and the colloquial table, the semantic correction and
/// English mixing on; the shipped table of mixed words (`Engine::new` reads it).
fn app_engine() -> Engine {
    let r = root();
    let mut e = Engine::new_with_packs(&r.join("data/lexicon"), L, Some((&r.join("data/packs"), PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY))).unwrap();
    e.load_lm(&r.join("data/lm/bigram.sjlm")).unwrap();
    e.load_tinylm(&r.join("data/lm/tinylm.sjtl")).unwrap();
    e.set_rerank(true).unwrap();
    e.set_english(true).unwrap();
    assert!(e.mixed_words_loaded());
    e
}

/// One key, then every rerank job the engine makes, run and applied as the shell does; the composition shown afterwards.
fn send(e: &mut Engine, k: Key) -> String {
    let mut shown = e.key(k).unwrap().preedit;
    while let Some(job) = e.take_rerank_job() {
        if let Some(o) = e.apply_rerank(job.run()).unwrap() {
            shown = o.preedit;
        }
    }
    shown
}

/// A new composition: the letters of `english` with Shift (none: no token), then the syllables of `reading`, every job applied.
fn typed(e: &mut Engine, english: &str, reading: &str) -> String {
    e.reset(ResetMode::Discard);
    let mut shown = String::new();
    for c in english.chars() {
        shown = send(e, Key::ch(c.to_ascii_uppercase(), MOD_SHIFT));
    }
    for k in reading.split(' ').flat_map(keys_of) {
        shown = send(e, k);
    }
    shown
}

/// Every row of the shipped table, typed alone (Shift letters, then the reading), is its writing in all six settings: the bonus puts the edge
/// first and the rerank job protects it for that job. The protection is the job's alone: the same readings typed with no token are, in every
/// setting, what the engine without the table shows, and the semantic correction does change some of them.
#[test]
fn every_shipped_row_alone_is_its_writing_in_the_six_settings() {
    let (mut e, mut none) = (app_engine(), app_engine());
    assert!(!none.set_mixed_words("x") && !none.mixed_words_loaded(), "premise: an engine without the table");
    let rows = e.mixed_words();
    assert!(rows.len() >= 84);
    let mut reranked = 0;
    for (profile, level) in SETTINGS {
        for x in [&mut e, &mut none] {
            x.set_profile(profile).unwrap();
            x.set_rerank_level(level).unwrap();
        }
        for (english, reading, writing) in &rows {
            let reading = reading.join(" ");
            assert_eq!(typed(&mut e, english, &reading), *writing, "{profile:?} {level:?}: {english} {reading}");
            let alone = typed(&mut e, "", &reading);
            assert_eq!(alone, typed(&mut none, "", &reading), "{profile:?} {level:?}: {reading} without a token");
            none.set_rerank(false).unwrap();
            reranked += usize::from(alone != typed(&mut none, "", &reading));
            none.set_rerank(true).unwrap();
        }
    }
    assert!(reranked > 0, "premise: without a token the semantic correction replaces the n-gram's first word for some of the readings");
}

/// The scans the bonus was chosen by (docs/spec/english-mixed.md §14), on a fixed part of them: `eval/dev/mixed-words/follow.tsv`, behind every
/// row five words that start with the reading of the row's last character (A: the user means the letters and that word) and twelve characters and
/// eight words that go on after the row's word (B: the user means the row's writing and the follower). Chat, standard strength. The counts of wrong
/// compositions are the measured ones of the shipping `MIXED_BONUS`: more of either fails.
#[test]
fn the_scan_rows_split_no_more_than_measured() {
    // v1.4.0 (Step 29: SJ-LM-8-18M + SJ-SR-11-31M + mixed End::Eos 0.5 + TinyLM omit_eos + mixed-edge GAMMA_SPLIT anti-split):
    // A = 215 <= 225, B = 25 (down from 125 without the EOS + anti-split fix; 0 new curve-fit constants).
    const A_WRONG: usize = 225; // of 420
    const B_WRONG: usize = 25; // of 1,680
    let mut e = app_engine();
    e.set_profile(Profile::Chat).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    let text = std::fs::read_to_string(root().join("eval/dev/mixed-words/follow.tsv")).unwrap();
    let (mut a, mut b, mut n) = (Vec::new(), Vec::new(), [0, 0]);
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        let (scan, english, reading, writing, word, word_reading) = (f[0], f[1], f[2], f[3], f[4], f[5]);
        let k = reading.split(' ').count();
        let han: Vec<char> = writing.chars().skip(english.len()).collect();
        match scan {
            // The follower's first syllable is the row's last: the row's reading, then the rest of the word.
            "A" => {
                let rest: Vec<&str> = word_reading.split(' ').skip(1).collect();
                let shown = typed(&mut e, english, &format!("{reading} {}", rest.join(" ")));
                let letters = shown.chars().take_while(char::is_ascii).count();
                let want: String = han[..k - 1].iter().collect::<String>() + word;
                n[0] += 1;
                if !(shown[..letters].eq_ignore_ascii_case(english) && shown[letters..] == want) {
                    a.push(format!("{english} {word}: {shown}"));
                }
            }
            "B" => {
                let shown = typed(&mut e, english, &format!("{reading} {word_reading}"));
                n[1] += 1;
                if shown != format!("{writing}{word}") {
                    b.push(format!("{writing} {word}: {shown}"));
                }
            }
            other => panic!("scan {other}"),
        }
    }
    assert!(n[0] >= 84 * 4 && n[1] == e.mixed_words().len() * 20, "premise: the file has every row's followers: {n:?}");
    assert!(a.len() <= A_WRONG, "A: {} wrong of {}, measured {A_WRONG}: {a:?}", a.len(), n[0]);
    assert!(b.len() <= B_WRONG, "B: {} wrong of {}, measured {B_WRONG}: {b:?}", b.len(), n[1]);
}

/// What the decoder makes of syllables typed on behind a mixed word, on the App's engine (chat, standard strength; the results of the shipping
/// `MIXED_BONUS`): A and ㄑㄧㄢˊ ㄇㄧㄢˋ are A前面, not A錢 and 面; C and ㄨㄟˋ ㄌㄜ˙ stay C位 and 了. `c p` Space is the token `cp`; with ㄓˊ it is
/// CP值, and with ㄑㄧㄢˊ behind that the n-gram keeps the mixed edge (`CP值前`, as in `the_tokens_writing_follows_the_path`) and the mixed-edge
/// `GAMMA_SPLIT` anti-split margin protects it from TinyLM merging `值` into `值錢` (measured on `SJ-SR-11-31M`: `CP值的` vs `值得` has fused gain
/// `+2.31` while `CP值前` vs `值錢` has `+0.77`, so protecting `CP值的` structurally via `GAMMA_SPLIT = 3.0` keeps `CP值前` too with 0 new constants).
#[test]
fn syllables_behind_a_mixed_word_on_the_apps_engine() {
    let mut e = app_engine();
    e.set_profile(Profile::Chat).unwrap();
    e.set_rerank_level(RerankLevel::Standard).unwrap();
    assert_eq!(typed(&mut e, "a", "ㄑㄧㄢˊ"), "A錢");
    assert_eq!(typed(&mut e, "a", "ㄑㄧㄢˊ ㄇㄧㄢˋ"), "A前面");
    assert_eq!(typed(&mut e, "c", "ㄨㄟˋ ㄌㄜ˙"), "C位了");
    assert_eq!(typed(&mut e, "t", "ㄒㄩˋ ㄕˋ"), "T恤是");
    e.reset(ResetMode::Discard);
    for c in ['c', 'p'] {
        send(&mut e, Key::ch(c, 0));
    }
    send(&mut e, Key::new(KeyKind::Space));
    assert_eq!(units(&e), [token("cp")], "premise: the keys are the token, its reading as typed");
    let mut shown = String::new();
    for k in keys_of("ㄓˊ") {
        shown = send(&mut e, k);
    }
    assert_eq!(shown, "CP值");
    for k in keys_of("ㄑㄧㄢˊ") {
        shown = send(&mut e, k);
    }
    assert_eq!(shown, "CP值前");
    // The text before the composition ends with `T` (docs/spec/english-mixed.md §5.7; the cases are `english_before_the_composition_takes_the_mixed_word`
    // of engine_rerank.rs): ㄒㄩˋ is 恤 and the syllable typed on is decoded with it.
    e.reset(ResetMode::Discard);
    e.set_left_context("T");
    for k in "ㄒㄩˋ ㄕˋ".split(' ').flat_map(keys_of) {
        shown = send(&mut e, k);
    }
    assert_eq!(shown, "恤是");
    // Repeated-typing recurrence guard: typing `T恤是` or `CP值的` twice (so the second pass carries a non-zero
    // context-recurrence `delta = -RECUR_BETA`) must keep both mixed-word compositions identical without regressing.
    for (eng, reading, want) in [("t", "ㄒㄩˋ ㄕˋ", "T恤是"), ("cp", "ㄓˊ ㄉㄜ˙", "CP值的")] {
        let mut r = app_engine();
        r.set_profile(Profile::Chat).unwrap();
        r.set_rerank_level(RerankLevel::Standard).unwrap();
        assert_eq!(typed(&mut r, eng, reading), want, "first pass: {want}");
        r.set_left_context(want);
        assert_eq!(typed(&mut r, eng, reading), want, "second pass with recur left context: {want}");
    }
}

// ---- Open English run Down preserves run_row completions & mixed words (CORE-ISSUE445) ----

#[test]
fn open_english_run_down_reproduces_issue445_and_active_span() {
    let mut e = app_row_engine();
    let row_out = run(&mut e, "S-h a p");
    assert!(row_out.selected.is_none(), "passive row before Down: {:?}", row_out.candidates);
    assert!(row_out.candidates.contains(&"Happy".to_string()), "{:?}", row_out.candidates);
    let expected_row = row_out.candidates.clone();

    let o = run(&mut e, "Down");
    assert_eq!((o.english_run_utf16_start, o.english_run_utf16_len), (0, 0));
    assert_eq!(o.selected, Some(0));
    let all = items(&mut e, &o);
    let mut expected = expected_row.clone();
    expected.extend(["Hap", "hap", "HAP"].into_iter().map(String::from));
    assert_eq!(all, expected);

    // active_span_utf16_* covers "Hap" accurately while moving across both prediction and writing items.
    run(&mut e, "Esc");
    e.reset(ResetMode::Discard);
    run(&mut e, "S-h a p");
    let mut cur = run(&mut e, "Down");
    for idx in 0..cur.total {
        assert_eq!((cur.active_span_utf16_start, cur.active_span_utf16_len), (0, 3), "item {idx}");
        if idx + 1 < cur.total {
            cur = run(&mut e, "Right");
        }
    }

    // With a Chinese prefix before the English run, active_span_utf16_start points at the English token.
    e.reset(ResetMode::Discard);
    let zh = type_syls(&mut e, "ㄋㄧˇ ㄏㄠˇ").preedit;
    let prefix_u16 = zh.encode_utf16().count() as u32;
    run(&mut e, "S-h a p");
    let mut cur = run(&mut e, "Down");
    assert_eq!(cur.selected, Some(0));
    assert_eq!((cur.active_span_utf16_start, cur.active_span_utf16_len), (prefix_u16, 3));
    for _ in 0..expected_row.len() {
        cur = run(&mut e, "Right");
    }
    assert_eq!(cur.candidates[cur.selected.unwrap()], "Hap");
    assert_eq!((cur.active_span_utf16_start, cur.active_span_utf16_len), (prefix_u16, 3));
}

#[test]
fn open_english_run_down_completion_pick_matches_tab_and_reopens_on_bs() {
    let setup = || {
        let mut e = app_row_engine();
        e.set_english_next(Some(Arc::new(
            core::english_next::EnglishTable::parse("E\thappy\t200\nW\thappy\t說\t50\nE\thap\t200\nW\thap\t水\t50\n").unwrap(),
        )));
        e
    };
    let (mut by_down, mut by_tab) = (setup(), setup());
    let before_records = records(&by_down);

    let o_down_open = run(&mut by_down, "S-h a p Down");
    let happy_idx = items(&mut by_down, &o_down_open).iter().position(|w| w == "Happy").unwrap();
    let mut by_down_pick = setup();
    let o_down = run(&mut by_down_pick, &format!("S-h a p Down {}", happy_idx + 1));
    let o_tab = run(&mut by_tab, &format!("S-h a p Tab {}", happy_idx + 1));
    assert_eq!(o_down.preedit, "Happy");
    assert!(o_down == o_tab, "digit pick via Down window must match Tab row");
    assert_eq!(units(&by_down_pick), units(&by_tab));
    assert_eq!(records(&by_down_pick), before_records);

    // Enter on index 0 and mouse pick(0) produce identical state to Tab -> Enter.
    let (mut enter_down, mut enter_tab, mut mouse_down) = (setup(), setup(), setup());
    let o_ed = run(&mut enter_down, "S-h a p Down Enter");
    let o_et = run(&mut enter_tab, "S-h a p Tab Enter");
    run(&mut mouse_down, "S-h a p Down");
    let o_md = mouse_down.pick(0).unwrap().unwrap();
    assert!(o_ed == o_et);
    assert!(o_md == o_et);
    assert_eq!(units(&enter_down), units(&enter_tab));
    assert_eq!(units(&mouse_down), units(&enter_tab));
    assert!(o_ed.commit.is_empty() && o_ed.candidates.is_empty());

    // Subsequent Down on settled token lists writings only (never english-next.tsv).
    assert_eq!(run(&mut by_down_pick, "Down").candidates, ["Happy", "happy", "HAPPY"]);
    assert_eq!(run(&mut by_tab, "Down").candidates, ["Happy", "happy", "HAPPY"]);
    // Backspace reopens the token as an English run ("Happ").
    run(&mut by_down_pick, "Esc");
    run(&mut by_tab, "Esc");
    let bs_down = run(&mut by_down_pick, "BS");
    let bs_tab = run(&mut by_tab, "BS");
    assert!(bs_down == bs_tab);
    assert_eq!(bs_down.preedit, "Happ");
    assert_eq!((bs_down.english_run_utf16_start, bs_down.english_run_utf16_len), (0, 4));
    assert!(bs_down.candidates.contains(&"Happy".to_string()));
}

#[test]
fn open_english_run_down_mixed_word_and_writing_picks() {
    let make = || {
        let mut e = eng();
        e.set_prediction(true).unwrap();
        e.set_english_complete(false);
        e
    };
    // Enter on mixed word matches Tab -> Enter and learns ^en:cp.
    let (mut by_down, mut by_tab) = (make(), make());
    let o_down = run(&mut by_down, "S-c S-p Down Enter");
    let o_tab = run(&mut by_tab, "S-c S-p Tab Enter");
    assert_eq!(o_down.preedit, "CP值");
    assert!(o_down.commit.is_empty() && o_down.candidates.is_empty());
    assert!(o_down == o_tab);
    assert_eq!(units(&by_down), [token("CP"), "ㄓˊ".to_string()]);
    assert_eq!(units(&by_down), units(&by_tab));
    assert_eq!(run(&mut by_down, "Enter").commit, "CP值");
    assert_eq!(en_records(&by_down), [("^en:cp".to_string(), "ㄓˊ".to_string(), "CP值".to_string(), 1.0)]);

    // Digit key and mouse pick choose the second mixed word ("CP摸") and learn it.
    let mut by_digit = make();
    let o = run(&mut by_digit, "S-c S-p Down 2");
    assert_eq!(o.preedit, "CP摸");
    assert_eq!(run(&mut by_digit, "Enter").commit, "CP摸");
    assert_eq!(en_records(&by_digit), [("^en:cp".to_string(), "ㄇㄛ".to_string(), "CP摸".to_string(), 1.0)]);
    let row_again = run(&mut by_digit, "S-c S-p");
    assert_eq!(row_again.candidates[0], "CP摸");
    let down_again = run(&mut by_digit, "Down");
    assert_eq!(down_again.candidates[0], "CP摸");

    let mut by_mouse = make();
    run(&mut by_mouse, "S-c S-p Down");
    let o_pick = by_mouse.pick(1).unwrap().unwrap();
    assert_eq!(o_pick.preedit, "CP摸");
    assert_eq!(units(&by_mouse), [token("CP"), "ㄇㄛ".to_string()]);

    // Choosing a case writing sets mixed.dead and does not learn.
    let mut e = make();
    let before = records(&e);
    let o = run(&mut e, "S-c S-p Down");
    let cp_idx = items(&mut e, &o).iter().position(|w| w == "cp").unwrap();
    let mut e2 = make();
    run(&mut e2, "S-c S-p Down");
    for _ in 0..cp_idx {
        run(&mut e2, "Right");
    }
    assert_eq!(run(&mut e2, "Enter").preedit, "cp");
    let after = run(&mut e2, "5 6");
    assert_ne!(after.preedit, "CP值", "mixed.dead must prevent CP值 edge");
    assert_eq!(units(&e2), [token("CP"), "ㄓˊ".to_string()]);
    assert_eq!(records(&e2), before);

    // Choosing a writing on an English completion run sets the writing and does not learn.
    let mut e = app_row_engine();
    let before = records(&e);
    let o = run(&mut e, "S-h a p Down");
    let hap_idx = items(&mut e, &o).iter().position(|w| w == "HAP").unwrap();
    e.reset(ResetMode::Discard);
    run(&mut e, "S-h a p Down");
    for _ in 0..hap_idx {
        run(&mut e, "Right");
    }
    assert_eq!(run(&mut e, "Enter").preedit, "HAP");
    assert_eq!(records(&e), before);
}

#[test]
fn open_english_run_down_forget_all_four_item_types() {
    let dir = std::env::temp_dir().join(format!("shanjie-issue445-forget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // 1. Highlighting English completion: Cmd-BS is strict no-op.
    let mut e = app_row_engine();
    e.learning_open(&dir).unwrap();
    let o = run(&mut e, "S-h a p Down");
    assert!(o.candidates[0] != "Hap");
    let before_recs = records(&e);
    let after = run(&mut e, FORGET);
    assert!(after == o);
    assert_eq!(records(&e), before_recs);
    run(&mut e, "Esc");
    e.reset(ResetMode::Discard);

    // 2. Highlighting mixed word: forgets ^en: record, keeps window open with writings, moves sel to new index.
    let baseline = run(&mut e, "S-k").candidates;
    assert_eq!(baseline[..3], ["K線", "K歌", "K書"]);
    run(&mut e, "Tab 2 Enter");
    assert_eq!(en_records(&e).len(), 1, "premise: K歌 learned");
    let o = run(&mut e, "S-k Down");
    assert_eq!(o.candidates[0], "K歌");
    assert_eq!(o.selected, Some(0));
    let forgotten = run(&mut e, FORGET);
    assert_eq!(forgotten.candidates[..3], baseline[..3]);
    assert_eq!(forgotten.selected, Some(1), "selection moves to K歌's new count-order index");
    let at_zero = run(&mut e, "Left");
    assert_eq!(at_zero.selected, Some(0));
    let full = items(&mut e, &at_zero);
    assert!(full.starts_with(&baseline[..3]) && full.ends_with(&["K".to_string(), "k".to_string()]), "writings preserved: {full:?}");
    assert!(en_records(&e).is_empty());

    // Reopen from disk to confirm the record was deleted on disk.
    let mut reopened = app_row_engine();
    reopened.learning_open(&dir).unwrap();
    assert!(en_records(&reopened).is_empty());
    assert_eq!(run(&mut reopened, "S-k Down").candidates[..3], baseline[..3]);

    // 3. Highlighting writing item: Cmd-BS is strict no-op.
    e.reset(ResetMode::Discard);
    let mut at_writing = run(&mut e, "S-h a p Down");
    for _ in 1..at_writing.total {
        at_writing = run(&mut e, "Right");
    }
    assert_eq!(at_writing.candidates[at_writing.selected.unwrap()], "HAP");
    assert!(run(&mut e, FORGET) == at_writing);

    // 4. Highlighting reverted-run zh item: Cmd-BS is strict no-op.
    let mut rev = app_row_engine();
    rev.learning_open(&dir).unwrap();
    let mut at_zh = run(&mut rev, "o k Down");
    for _ in 1..at_zh.total {
        at_zh = run(&mut rev, "Right");
    }
    let zh_word = at_zh.candidates[at_zh.selected.unwrap()].clone();
    assert!(!zh_word.is_ascii(), "reverted ok must end with zh item: {:?}", at_zh.candidates);
    assert!(run(&mut rev, FORGET) == at_zh);

    drop((e, reopened, rev));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_english_run_down_forget_clears_matching_pending_mixed_learn_only() {
    let dir = std::env::temp_dir().join(format!("shanjie-issue445-forget-pending-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let mut e = app_row_engine();
    e.learning_open(&dir).unwrap();
    // Teach K歌 first so S-k lists it at index 0.
    run(&mut e, "S-k Tab 2 Enter");
    assert_eq!(en_records(&e).len(), 1);
    assert_eq!(en_records(&e)[0].2, "K歌");

    // In one composition: pick K歌 (pending ^en:k for K歌), K線 (same English prefix, different reading/writing),
    // and CP值 (different English prefix), then forget K歌 via S-k Down Cmd-BS, Esc, and commit with Enter.
    run(&mut e, "S-k Tab Enter"); // picks K歌 (index 0, learned; stays in composition)
    run(&mut e, "S-k Tab 2"); // picks K線 (index 1 while K歌 is learned; stays in composition)
    run(&mut e, "S-c S-p Tab Enter"); // picks CP值 (index 0; stays in composition)
    let o = run(&mut e, "S-k Down");
    assert_eq!(o.candidates[0], "K歌");
    run(&mut e, FORGET);
    run(&mut e, "Esc Enter");

    let recs = en_records(&e);
    let words: Vec<&str> = recs.iter().map(|(_, _, w, _)| w.as_str()).collect();
    assert!(!words.contains(&"K歌"), "forgotten K歌 must not be re-taught on Enter: {recs:?}");
    assert!(words.contains(&"K線"), "other pending mixed word with same English prefix must stay taught: {recs:?}");
    assert!(words.contains(&"CP值"), "other pending mixed word must stay taught: {recs:?}");

    let mut reopened = app_row_engine();
    reopened.learning_open(&dir).unwrap();
    let disk_words: Vec<String> = en_records(&reopened).into_iter().map(|(_, _, w, _)| w).collect();
    assert!(!disk_words.iter().any(|w| w == "K歌"), "K歌 must not persist on disk: {disk_words:?}");
    assert!(disk_words.iter().any(|w| w == "K線"), "K線 must persist on disk: {disk_words:?}");
    assert!(disk_words.iter().any(|w| w == "CP值"), "CP值 must persist on disk: {disk_words:?}");

    drop((e, reopened));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_english_run_down_schemes_layouts_and_tab_matrix() {
    // key_scheme 0, 1, 2 and candidate_forward false/true all prepend run_row and keep selected == Some(0).
    for scheme in [0, 1, 2] {
        for forward in [false, true] {
            let mut e = app_row_engine();
            e.set_key_scheme(scheme).unwrap();
            e.set_candidate_forward(forward).unwrap();
            let row = run(&mut e, "S-h a p").candidates;
            let o = run(&mut e, "Down");
            assert_eq!(o.selected, Some(0), "scheme={scheme} forward={forward}");
            assert!(o.candidates.starts_with(&row[..row.len().min(o.candidates.len())]), "scheme={scheme} forward={forward}: {:?}", o.candidates);
            assert_eq!(o.candidates[0], row[0], "shown_first must not override index 0");
        }
    }

    // Vertical + vertical_expand (scheme 1): Tab expands to 3 columns, Cmd-BS preserves expanded state & reclamps.
    let mut e = app_row_engine();
    e.set_key_scheme(1).unwrap();
    e.set_candidate_vertical(true).unwrap();
    e.set_vertical_expand(true).unwrap();
    let baseline = run(&mut e, "S-k").candidates;
    run(&mut e, "Tab 2 Enter");
    assert_eq!(en_records(&e).len(), 1);
    let o = run(&mut e, "S-k Down");
    assert!(o.vertical != 0 && o.total > 9 && o.candidates[0] == "K歌" && o.selected == Some(0));
    let exp = run(&mut e, "Tab");
    assert_eq!(exp.columns, 3);
    let forgotten = run(&mut e, FORGET);
    assert_eq!(forgotten.columns, 3, "vertical expanded state preserved on Cmd-BS");
    assert_eq!(forgotten.candidates[..3], baseline[..3]);
    assert_eq!(forgotten.selected, Some(1));
    assert!(forgotten.total == o.total);

    // Tab -> Down: horizontal exits entered row and opens merged candidate window; vertical moves inside entered row.
    let mut h = app_row_engine();
    h.set_candidate_vertical(false).unwrap();
    let row = run(&mut h, "S-h a p").candidates;
    assert_eq!(run(&mut h, "Tab").selected, Some(0));
    let o = run(&mut h, "Down");
    assert_eq!(o.english_run_utf16_len, 0);
    assert_eq!(o.selected, Some(0));
    let all = items(&mut h, &o);
    let mut expected = row.clone();
    expected.extend(["Hap", "hap", "HAP"].into_iter().map(String::from));
    assert_eq!(all, expected);

    let mut v = app_row_engine();
    v.set_candidate_vertical(true).unwrap();
    run(&mut v, "S-h a p Tab");
    let o = run(&mut v, "Down");
    assert!(o.english_run_utf16_len > 0, "vertical Tab -> Down stays inside entered row");
    assert_eq!(o.selected, Some(1));
}

#[test]
fn open_english_run_down_exit_backspace_and_settings() {
    // Esc closes window keeping token; subsequent Down opens writings only (never english-next.tsv).
    let mut e = app_row_engine();
    e.set_english_next(Some(Arc::new(
        core::english_next::EnglishTable::parse("E\thap\t200\nW\thap\t說\t50\n").unwrap(),
    )));
    run(&mut e, "S-h a p Down");
    let esc = run(&mut e, "Esc");
    assert!(esc.candidates.is_empty() && esc.preedit == "Hap");
    let reopen = run(&mut e, "Down");
    assert_eq!(reopen.candidates, ["Hap", "hap", "HAP"]);

    // Backspace closes window in scheme 0/2 and scheme 1 horizontal, but is eaten in scheme 1 vertical.
    for (scheme, vert, stays_open) in [(0, false, false), (0, true, false), (2, false, false), (1, false, false), (1, true, true)] {
        let mut e = app_row_engine();
        e.set_key_scheme(scheme).unwrap();
        e.set_candidate_vertical(vert).unwrap();
        run(&mut e, "S-h a p Down");
        let o = run(&mut e, "BS");
        assert_eq!(!o.candidates.is_empty(), stays_open, "scheme={scheme} vert={vert}");
        assert_eq!(o.preedit, "Hap");
    }

    // Settings changes: set_prediction(false), set_profile, set_english(false), set_abbreviation(true) close English-run window.
    let cases: [(&str, fn(&mut Engine) -> Output); 4] = [
        ("set_prediction(false)", |e| e.set_prediction(false).unwrap()),
        ("set_profile(Formal)", |e| e.set_profile(core::lm::Profile::Formal).unwrap()),
        ("set_english(false)", |e| e.set_english(false).unwrap()),
        ("set_abbreviation(true)", |e| e.set_abbreviation(true).unwrap()),
    ];
    for (name, setter) in cases {
        let mut e = app_row_engine();
        run(&mut e, "S-h a p Down");
        let o = setter(&mut e);
        assert!(o.candidates.is_empty() && o.selected.is_none() && o.preedit == "Hap", "{name}: {} {:?}", o.preedit, o.candidates);
    }

    // set_english(false) and set_abbreviation(true) must NOT close plain Chinese or plain English-writings windows.
    for (name, setter) in [
        ("set_english(false)", (|e: &mut Engine| e.set_english(false).unwrap()) as fn(&mut Engine) -> Output),
        ("set_abbreviation(true)", (|e: &mut Engine| e.set_abbreviation(true).unwrap()) as fn(&mut Engine) -> Output),
    ] {
        let mut e = app_row_engine();
        type_syls(&mut e, "ㄋㄧˇ");
        assert!(!run(&mut e, "Down").candidates.is_empty());
        let o = setter(&mut e);
        assert!(!o.candidates.is_empty(), "plain Chinese window stays open on {name}");

        let mut e = app_row_engine();
        run(&mut e, "S-w i n d o w s _ Down");
        let o = setter(&mut e);
        assert_eq!(o.candidates, ["Windows", "windows", "WINDOWS"], "plain writings window stays open on {name}");
    }
}

/// A word with English in it is sent in one piece when its English part is the 128th unit: split off at Space (`K書`) or at a tone key (`T恤`), typed
/// behind other text, and chosen from the run's row, which is learned as it is below the limit.
#[test]
fn a_word_with_english_in_it_stays_whole_at_the_limit() {
    for units in [MAX_SYLLABLES - 2, MAX_SYLLABLES - 1] {
        for (script, word, picked) in [("S-k g j _", "K書", false), ("S-t v m 4", "T恤", false), ("S-k Tab 2", "K歌", true)] {
            let dir = std::env::temp_dir().join(format!("shanjie-mixed-limit-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let mut e = row_engine();
            e.learning_open(&dir).unwrap();
            for _ in 0..units {
                assert!(run(&mut e, "S-,").commit.is_empty(), "premise: {units} units are not sent");
            }
            let o = run(&mut e, script);
            assert_eq!(o.commit, format!("{}{word}", "，".repeat(units)), "{units} units, {script}");
            assert!(o.preedit.is_empty() && is_empty(&mut e), "{units} units, {script}: nothing is left");
            assert_eq!(en_records(&e).len(), usize::from(picked), "{units} units, {script}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn open_english_run_down_limits_and_empty_row() {
    // MAX_SYLLABLES (128): 127 units + open English run + Down commits whole composition without opening window.
    let mut e = app_row_engine();
    for _ in 0..(MAX_SYLLABLES - 1) {
        run(&mut e, "S-,");
    }
    let prefix = "，".repeat(MAX_SYLLABLES - 1);
    run(&mut e, "S-h a p");
    let o = run(&mut e, "Down");
    assert_eq!(o.commit, format!("{prefix}Hap"));
    assert!(o.preedit.is_empty() && o.candidates.is_empty() && o.selected.is_none());

    // Past 31 units under scheme 1, a reverted English run + Down sends nothing and opens the window on the trailing token.
    // (In scheme 1, Shift+letter after units follows rule 2n/K7; direct revert opens an English run after units.)
    let mut e = app_row_engine();
    e.set_key_scheme(1).unwrap();
    for _ in 0..31 {
        run(&mut e, "s u 3");
    }
    let row_out = run(&mut e, "s p e e");
    assert_eq!(row_out.english_run_utf16_len, 4, "premise: reverted English run open at 31 units");
    let row = row_out.candidates;
    assert!(!row.is_empty(), "premise: spee has English completions");
    let o = run(&mut e, "Down");
    assert!(o.commit.is_empty(), "{}", o.commit);
    assert_eq!(o.preedit, format!("{}spee", "你".repeat(31)));
    assert_eq!(o.selected, Some(0));
    assert!(o.candidates.starts_with(&row[..row.len().min(o.candidates.len())]), "{:?}", o.candidates);

    // Empty row (prediction off, ASCII state, or no completions/mixed words) keeps original writings-only window.
    let mut e = app_row_engine();
    e.set_prediction(false).unwrap();
    assert_eq!(run(&mut e, "S-h a p Down").candidates, ["Hap", "hap", "HAP"]);

    let mut e = app_row_engine();
    e.set_ascii(true).unwrap();
    assert_eq!(run(&mut e, "h a p Down").candidates, ["hap", "Hap", "HAP"]);

    let mut e = app_row_engine();
    assert_eq!(run(&mut e, "S-z q x j z Down").candidates, ["Zqxjz", "zqxjz", "ZQXJZ"]);
}
