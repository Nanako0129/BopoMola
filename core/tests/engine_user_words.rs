//! The engine's side of the words the user added by hand (core/src/engine/user_word_ops.rs): who may add, what a removal takes along, and
//! that nothing is taught back. Invented words, tiny lexicons, temporary directories.

use core::engine::*;
use core::learn::NEWWORD;
use core::lm::{CappedLexicon, Lm};
use core::user_store::{Added, Refused, Why, CORRUPT, FILE, TMP};
use core::user_words::{HEADER, MAX_WORDS};
use core::Lexicon;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

const DAY: i64 = 20_000;
const R: &str = "ㄩㄝˋ ㄒㄧㄣ";
const W: &str = "閱心";
const LEARNING: &str = core::learn_store::FILE;
const PREV: &str = core::learn_store::PREV;
/// No word of two characters for `R`, so spelling one out of single characters makes a new word.
const TINY: &str = "ㄩㄝˋ 月 -0.5\nㄩㄝˋ 閱 -4.0\nㄒㄧㄣ 心 -0.5\nㄒㄧㄣ 新 -4.0\nㄓㄨㄥ 中 -0.5\nㄒㄧㄣ-ㄓㄨㄥ 心中 -1.0\nㄒㄧㄣ-ㄓㄨㄥ 新中 -5.0\nㄨˋ 兀 -0.5\n";
const FLYPY: &str = "ㄅㄢˇ 板 -2.0\nㄅㄢˋ 半 -1.0\nㄎㄨㄥ 空 -1.4\nㄎㄨㄥˇ 孔 -2.0\nㄋㄧˇ 你 -1.5\nㄏㄠˇ 好 -1.4\nㄋㄧˇ-ㄏㄠˇ 你好 -1.8\n";
/// 板 and 空 are stronger alone than as a word of the user, so that they stand there one by one and can become a part of a new word.
const SINGLES: &str = "ㄅㄢˇ 板 -0.5\nㄎㄨㄥ 空 -0.5\nㄋㄧˇ 你 -1.5\nㄋㄧˇ 妳 -4.0\n";
const FLYPY_R: &str = "ㄅㄢˇ ㄎㄨㄥ";
const FLYPY_W: &str = "板空";

/// A model that knows no word: the lexicon's scores decide.
fn lm() -> Arc<Lm> {
    static M: OnceLock<Arc<Lm>> = OnceLock::new();
    M.get_or_init(|| {
        let mut b = b"SJLM0001".to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(10u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        [0u64, 0, 6, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(2u32.to_le_bytes());
        [0u32, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [5u64, 4].iter().for_each(|v| b.extend(v.to_le_bytes()));
        [0u32, 2, 3].iter().for_each(|v| b.extend(v.to_le_bytes()));
        b.extend(3u32.to_le_bytes());
        [2u32, 3, 1, 3, 2, 2].iter().for_each(|v| b.extend(v.to_le_bytes()));
        Arc::new(Lm::parse(&b).unwrap())
    })
    .clone()
}

fn engine_of(text: &str, layout: Layout) -> Engine {
    let lex = Arc::new(Lexicon::parse(text).unwrap());
    let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, layout);
    e.set_lm(lm(), capped);
    e.set_demote(false).unwrap();
    e.set_today(Some(DAY));
    e.set_learning(true);
    e
}

fn dir() -> PathBuf {
    scratch("engine-user")
}

/// Both files of `d` open.
fn opened(d: &Path, text: &str, layout: Layout) -> Engine {
    let mut e = engine_of(text, layout);
    e.learning_open(d).unwrap();
    assert_eq!(e.user_words_open(d), None);
    e
}
fn standard(d: &Path) -> Engine {
    opened(d, TINY, Layout::Standard)
}
fn flypy(d: &Path) -> Engine {
    opened(d, FLYPY, Layout::Flypy)
}

fn k(kind: KeyKind) -> Key {
    Key::new(kind)
}
const FORGET: Key = Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND };

fn type_syls(e: &mut Engine, reading: &str) -> Output {
    let l = Layout::Standard;
    let mut o = None;
    for syl in reading.split(' ') {
        let mut toned = false;
        for c in syl.chars() {
            let key = l.key_of_tone(c).inspect(|_| toned = true).or_else(|| l.key_of_symbol(c)).unwrap();
            o = Some(e.key(Key::ch(key, 0)).unwrap());
        }
        if !toned {
            o = Some(e.key(k(KeyKind::Space)).unwrap());
        }
    }
    o.unwrap()
}
/// The candidates for the span ending after syllable `end` of `n`, with `word` highlighted.
fn highlight(e: &mut Engine, n: usize, end: usize, word: &str) {
    for _ in 0..n - end {
        e.key(k(KeyKind::Left)).unwrap();
    }
    let mut o = e.key(k(KeyKind::Space)).unwrap();
    for _ in 0..50 {
        if o.candidates[o.selected.unwrap()] == word {
            return;
        }
        o = e.key(k(KeyKind::Right)).unwrap();
    }
    panic!("no such candidate");
}
fn pick(e: &mut Engine, n: usize, end: usize, word: &str) -> Output {
    highlight(e, n, end, word);
    e.key(k(KeyKind::Enter)).unwrap();
    e.key(k(KeyKind::End)).unwrap()
}
/// 閱心 on the screen, spelled by picking its first character: sent like this, it is learned as a new word.
fn spell(e: &mut Engine) {
    assert_eq!(type_syls(e, R).preedit, "月心");
    assert_eq!(pick(e, 2, 1, "閱").preedit, W);
}
fn typ(e: &mut Engine, s: &str) -> Output {
    s.chars().map(|c| e.key(Key::ch(c, 0)).unwrap()).last().unwrap()
}
/// 板空 on the screen: 板 picked, 空 still open.
fn spell_flypy(e: &mut Engine) {
    let o = typ(e, "bjks");
    assert_eq!(o.preedit, "半空");
    let i = o.candidates.iter().position(|w| w == "板").unwrap();
    assert_eq!(e.pick(i).unwrap().unwrap().preedit, FLYPY_W);
}

fn has_new_word(e: &Engine, word: &str) -> bool {
    e.learner().records().iter().any(|r| r.context == NEWWORD && r.word == word)
}
/// The files of `d` that hold `word` anywhere.
fn files_with(d: &Path, word: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .unwrap()
        .map(|f| f.unwrap())
        .filter(|f| f.file_type().unwrap().is_file() && String::from_utf8_lossy(&fs::read(f.path()).unwrap()).contains(word))
        .map(|f| f.file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}
/// "reading word", with a * when its removal did not finish.
fn list(e: &Engine) -> Vec<String> {
    e.user_words_page(0, 256).items.iter().map(|i| format!("{} {}{}", i.reading, i.word, if i.unfinished { "*" } else { "" })).collect()
}
fn version(e: &Engine) -> u64 {
    e.user_words_page(0, 1).version
}
/// Makes every write of the file whose temporary name is `tmp` fail until it is dropped.
struct Block(PathBuf);
fn block(d: &Path, tmp: &str) -> Block {
    fs::create_dir(d.join(tmp)).unwrap();
    Block(d.join(tmp))
}
impl Drop for Block {
    fn drop(&mut self) {
        fs::remove_dir(&self.0).unwrap();
    }
}

// ---- the gate ----

/// Whether a word is there, is allowed or fits is the user's business: a program where nothing may be learned must not find out.
#[test]
fn the_gate_answers_the_same_for_every_input() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add(R, W).unwrap();
    let full = dir();
    fs::create_dir(&full).unwrap();
    let han = |i: usize| char::from_u32(0x4E00 + i as u32).unwrap();
    let words: String = (0..MAX_WORDS).map(|i| format!("ㄅㄚ ㄅㄚ\t{}{}\n", han(i / 1000), han(i % 1000))).collect();
    fs::write(full.join(FILE), format!("{HEADER}\n{words}")).unwrap();
    let newer = dir();
    fs::create_dir(&newer).unwrap();
    fs::write(newer.join(FILE), "#shanjie-userwords v2\n").unwrap();

    let mut f = standard(&full);
    let mut n = engine_of(TINY, Layout::Standard);
    assert_eq!(n.user_words_open(&newer), Some(Why::Newer));
    let mut closed = engine_of(TINY, Layout::Standard);

    let mut answers = |on: bool| {
        for x in [&mut e, &mut f, &mut n, &mut closed] {
            x.set_learning(on);
        }
        [
            e.user_word_add(R, W),
            e.user_word_add(R, "not a word"),
            e.user_word_add("", ""),
            f.user_word_add(R, "閱新"),
            n.user_word_add(R, W),
            closed.user_word_add(R, W),
        ]
    };
    assert_eq!(answers(false), [Err(Refused::Gate); 6]);
    use Refused::*;
    assert_eq!(answers(true), [Ok(Added::Already), Err(Invalid), Err(Invalid), Err(Full), Err(Unavailable), Err(Unavailable)]);
    assert_eq!(list(&e), [format!("{R} {W}")]);
}

/// Text typed where learning was off must not be added from the same composition once it is on again.
#[test]
fn a_pause_in_the_composition_blocks_adding() {
    let d = dir();
    let mut e = standard(&d);
    // Turned off and on again between two keys.
    type_syls(&mut e, R);
    e.set_learning(false);
    e.set_learning(true);
    assert_eq!(e.user_word_add(R, W), Err(Refused::Gate));
    e.key(k(KeyKind::Enter)).unwrap();
    // Typed while it was off.
    e.set_learning(false);
    type_syls(&mut e, R);
    e.set_learning(true);
    assert_eq!(e.user_word_add(R, W), Err(Refused::Gate));
    e.key(k(KeyKind::Left)).unwrap();
    assert_eq!(e.user_word_add(R, W), Err(Refused::Gate), "as long as that composition is open");
    assert!(!d.join(FILE).exists());
    // The next one.
    e.key(k(KeyKind::Enter)).unwrap();
    type_syls(&mut e, R);
    assert_eq!(e.user_word_add(R, W), Ok(Added::New));
}

/// The mark of a pause goes with the next key, so on an empty composition it can be an old one.
#[test]
fn an_old_pause_does_not_block_an_empty_composition() {
    for keys in [vec![k(KeyKind::Left)], vec![Key::ch('m', 0), k(KeyKind::Backspace)]] {
        let mut e = standard(&dir());
        e.set_learning(false);
        for key in keys {
            e.key(key).unwrap();
        }
        assert_eq!(e.user_word_add(R, W), Err(Refused::Gate), "still off");
        e.set_learning(true);
        assert_eq!(e.user_word_add(R, W), Ok(Added::New));
    }
}

#[test]
fn only_syllables_of_the_lexicon_can_be_added() {
    let mut e = standard(&dir());
    assert_eq!(e.user_word_add("ㄅㄚ ㄒㄧㄣ", "巴心"), Err(Refused::Invalid));
    assert_eq!(e.user_word_add("ㄩㄝˋ-ㄒㄧㄣ", W), Err(Refused::Invalid));
}

// ---- removing ----

#[test]
fn removing_forgets_learning_and_prev() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(has_new_word(&e, W));
    fs::write(d.join(PREV), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t1\t{DAY}\n#\tㄩㄝˋ-ㄒㄧㄣ\t閱新\t1\t{DAY}\n", core::learn_store::HEADER)).unwrap();
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱新").unwrap();
    assert_eq!(files_with(&d, W), [LEARNING, PREV, FILE]);
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty());
    assert_eq!(files_with(&d, "閱新"), [PREV, FILE], "only that word");
    assert!(!has_new_word(&e, W));
    // Not there any more: the learning file is looked after all the same, and it is no error.
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    let again = standard(&d);
    assert!(!has_new_word(&again, W));
    assert_eq!(list(&again), [format!("{R} 閱新")]);
}

/// A completion can be the characters before it and the word, learned as one word: it would bring the word back.
#[test]
fn removing_forgets_the_longer_words_with_it() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let rows = |list: &[(&str, &str, &str)]| {
        let rows: String = list.iter().map(|(c, r, w)| format!("{c}\t{}\t{w}\t1\t{DAY}\n", r.replace(' ', "-"))).collect();
        format!("{}\n{rows}", core::learn_store::HEADER)
    };
    let others = [("我們", "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ", "中月心"), ("我們", "ㄒㄧㄣ ㄩㄝˋ ㄓㄨㄥ", "心閱中"), ("我們", "ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "月新中")];
    let with = [("我們", "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ", "中閱心"), ("我們", "ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中"), ("^en:k", R, "K閱心")];
    fs::write(d.join(LEARNING), rows(&[&others[..], &with].concat())).unwrap();
    // One of them only in the older copy: memory does not know it.
    fs::write(d.join(PREV), rows(&[&others[..], &with, &[("我們", "ㄒㄧㄣ ㄩㄝˋ ㄒㄧㄣ", "心閱心")]].concat())).unwrap();
    let mut e = standard(&d);
    assert_eq!(e.learner().records().len(), others.len() + with.len(), "all of them load");
    e.user_word_add(R, W).unwrap();
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty(), "{:?}", files_with(&d, W));
    assert_eq!(e.learner().records().len(), others.len());
    for (_, _, w) in others {
        assert_eq!(files_with(&d, w), [LEARNING, PREV], "{w}");
    }
    // A word the lexicon has too is a part of others that have nothing to do with the user's.
    e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "新中").unwrap();
    assert_eq!(e.user_word_remove("ㄒㄧㄣ ㄓㄨㄥ", "新中"), Ok(()));
    assert_eq!(files_with(&d, "月新中"), [LEARNING, PREV]);
    assert_eq!(e.learner().records().len(), others.len());
}

/// `台積電` is a word of the lexicon and only happens to hold the user's `台積`: what was learned about it has nothing to do with that word.
const TSMC: &str = "ㄊㄞˊ 台 -0.5\nㄐㄧ 雞 -0.5\nㄐㄧ 積 -3.0\nㄉㄧㄢˋ 電 -0.5\nㄉㄧㄢˋ 店 -1.5\nㄓㄨㄥ 中 -0.5\nㄊㄞˊ-ㄐㄧ-ㄉㄧㄢˋ 台積電 -7.0\n";

#[test]
fn removing_keeps_a_lexicon_word_that_holds_it() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let r = "ㄊㄞˊ-ㄐㄧ-ㄉㄧㄢˋ";
    let rows = format!("{}\n我們\t{r}\t台積電\t1\t{DAY}\n我們\t{r}\t台積店\t1\t{DAY}\n#\tㄊㄞˊ-ㄐㄧ\t台積\t1\t{DAY}\n", core::learn_store::HEADER);
    fs::write(d.join(LEARNING), &rows).unwrap();
    fs::write(d.join(PREV), &rows).unwrap();
    let mut e = opened(&d, TSMC, Layout::Standard);
    assert_eq!(e.learner().records().len(), 3);
    e.user_word_add("ㄊㄞˊ ㄐㄧ", "台積").unwrap();
    assert_eq!(e.user_word_remove("ㄊㄞˊ ㄐㄧ", "台積"), Ok(()));
    let left: Vec<&str> = e.learner().records().iter().map(|r| r.word.as_str()).collect();
    assert_eq!(left, ["台積電"]);
    for f in [LEARNING, PREV] {
        let words: Vec<String> = fs::read_to_string(d.join(f)).unwrap().lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().into()).collect();
        assert_eq!(words, ["台積電"], "{f}");
    }
}

/// The same for a pick that is still waiting to be learned, in each place where picks wait.
#[test]
fn removing_keeps_the_pick_of_a_lexicon_word_that_holds_it() {
    for (layout, keys) in [(Layout::Standard, ""), (Layout::Flypy, "tljidmvs"), (Layout::Pinyin, "taijidianzhong")] {
        for clear in [false, true] {
            let d = dir();
            let mut e = opened(&d, TSMC, layout);
            e.user_word_add("ㄊㄞˊ ㄐㄧ", "台積").unwrap();
            e.set_left_context("我們");
            if keys.is_empty() {
                type_syls(&mut e, "ㄊㄞˊ ㄐㄧ ㄉㄧㄢˋ");
                pick(&mut e, 3, 3, "台積電");
            } else {
                let o = typ(&mut e, keys);
                let i = o.candidates.iter().position(|w| w == "台積電").expect("a candidate");
                assert!(i > 0, "a pick of what is shown teaches nothing");
                e.pick(i).unwrap().unwrap();
            }
            assert_eq!(if clear { e.user_words_clear() } else { e.user_word_remove("ㄊㄞˊ ㄐㄧ", "台積") }, Ok(()));
            assert!(e.learner().is_empty(), "still waiting");
            e.key(k(if keys.is_empty() { KeyKind::Enter } else { KeyKind::Space })).unwrap();
            assert!(e.learner().records().iter().any(|r| r.word == "台積電"), "{keys:?} {clear}");
        }
    }
}

/// So does a longer word that is still in the user's list, in the files and in the composition; nothing else that holds the removed one.
/// Hidden words are still in it: they come back.
#[test]
fn removing_keeps_a_longer_word_that_is_still_in_the_list() {
    const LONG: &str = "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ";
    let text = format!("{TINY}ㄓㄨㄥ 鐘 -4.0\nㄓㄨㄥ-ㄩㄝˋ-ㄒㄧㄣ 中閱新 -1.0\n");
    for (clear, hidden) in [(false, false), (false, true), (true, false)] {
        let d = dir();
        fs::create_dir(&d).unwrap();
        let row = |r: &str, w: &str| format!("我們\t{}\t{w}\t1\t{DAY}\n", r.replace(' ', "-"));
        let rows = format!("{}\n{}{}{}", core::learn_store::HEADER, row(LONG, "鐘月心"), row(R, "月心"), row("ㄒㄧㄣ ㄩㄝˋ ㄒㄧㄣ", "心月心"));
        fs::write(d.join(LEARNING), &rows).unwrap();
        fs::write(d.join(PREV), &rows).unwrap();
        let mut e = opened(&d, &text, Layout::Standard);
        e.user_word_add(LONG, "鐘月心").unwrap();
        e.user_word_add(R, "月心").unwrap();
        e.set_left_context("今天");
        assert_eq!(type_syls(&mut e, LONG).preedit, "中閱新");
        assert_eq!(pick(&mut e, 3, 3, "鐘月心").preedit, "鐘月心");
        e.set_learning_read(!hidden);
        if clear { e.user_words_clear().unwrap() } else { e.user_word_remove(R, "月心").unwrap() }
        if !clear {
            for f in [LEARNING, PREV] {
                let words: Vec<String> = fs::read_to_string(d.join(f)).unwrap().lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().into()).collect();
                assert_eq!(words, ["鐘月心"], "{f}, hidden: {hidden}");
            }
        }
        e.key(k(KeyKind::Enter)).unwrap();
        // With the list gone it is a word like the other.
        assert_eq!(e.learner().records().iter().any(|r| r.context == "今天" && r.word == "鐘月心"), !clear, "hidden: {hidden}");
    }
}

/// The learning file could not be written, and the list is cleared before it can: the clear forgets nothing, so a longer word that the removal was not
/// to take along is still in both files after the write that makes up for it. So is one that came into the list only after the removal. (Where only the
/// new file cannot be made, the older copy is deleted at once, and there is nothing to keep.)
#[cfg(unix)]
#[test]
fn a_longer_word_is_kept_by_a_removal_that_is_written_after_a_clear() {
    use std::os::unix::fs::PermissionsExt;
    const LONG: &str = "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ";
    extern "C" { fn geteuid() -> u32; }
    // SAFETY: takes nothing and only reads the id of this process.
    if unsafe { geteuid() } == 0 {
        return; // root may write anywhere
    }
    for later in ["cleared", "removed too", "added after it"] {
        let d = dir();
        fs::create_dir(&d).unwrap();
        let row = |r: &str, w: &str| format!("我們\t{}\t{w}\t2\t{DAY}\n", r.replace(' ', "-"));
        let rows = format!("{}\n{}{}{}", core::learn_store::HEADER, row(LONG, "鐘閱心"), row(R, W), row("ㄒㄧㄣ ㄩㄝˋ ㄒㄧㄣ", "心閱心"));
        for f in [LEARNING, PREV] {
            fs::write(d.join(f), &rows).unwrap();
        }
        let mut e = standard(&d);
        e.user_word_add(R, W).unwrap();
        if later != "added after it" {
            e.user_word_add(LONG, "鐘閱心").unwrap();
        }
        let mode = |m: u32| fs::set_permissions(&d, fs::Permissions::from_mode(m)).unwrap();
        mode(0o500);
        assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
        if later == "removed too" {
            assert_eq!(e.user_word_remove(LONG, "鐘閱心"), Err(Refused::Failed));
        }
        mode(0o700);
        assert!([LEARNING, PREV].iter().all(|f| fs::read_to_string(d.join(f)).unwrap() == rows), "premise: nothing was written");
        match later {
            "cleared" => e.user_words_clear().unwrap(),
            "added after it" => assert_eq!(e.user_word_add(LONG, "鐘閱心"), Ok(Added::New)),
            _ => {}
        }
        e.set_left_context("今天");
        type_syls(&mut e, "ㄒㄧㄣ");
        pick(&mut e, 1, 1, "新");
        e.key(k(KeyKind::Enter)).unwrap();
        assert_eq!(e.learning_status(), 0, "{later}: written");
        let words = |f: &str| -> Vec<String> { fs::read_to_string(d.join(f)).unwrap_or_default().lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().into()).filter(|w: &String| w != "新").collect() };
        // The one that was not in the list at the removal was forgotten in memory right then; the copy is looked at when it is written.
        assert_eq!(words(LEARNING), if later == "cleared" { vec!["鐘閱心"] } else { vec![] }, "{later}");
        assert_eq!(words(PREV), if later == "removed too" { vec![] } else { vec!["鐘閱心"] }, "{later}");
    }
}

/// The list stores an ordinary character for the one that looks the same; what was learned from the screen can have the other.
#[test]
fn removing_forgets_the_word_in_its_other_spelling() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let shown = "\u{FA0C}心";
    fs::write(d.join(LEARNING), format!("{}\n#\tㄨˋ-ㄒㄧㄣ\t{shown}\t1\t{DAY}\n", core::learn_store::HEADER)).unwrap();
    let mut e = standard(&d);
    assert!(has_new_word(&e, shown));
    e.user_word_add("ㄨˋ ㄒㄧㄣ", shown).unwrap();
    assert_eq!(list(&e), ["ㄨˋ ㄒㄧㄣ \u{5140}心"]);
    assert_eq!(e.user_word_remove("ㄨˋ ㄒㄧㄣ", "\u{5140}心"), Ok(()));
    assert!(files_with(&d, shown).is_empty() && files_with(&d, "\u{5140}心").is_empty() && e.learner().is_empty());
}

/// The two look the same in the list, so nobody could tell that one is left, whatever the lexicon has. A longer word is only looked at when the
/// lexicon does not have this one.
#[test]
fn removing_a_lexicon_word_forgets_its_other_spelling() {
    let (plain, other) = ("\u{5140}心", "\u{FA0C}心");
    for rows in ["ㄨˋ-ㄒㄧㄣ 兀心 -5.0\n", "ㄨˋ-ㄒㄧㄣ 兀心 -5.0\nㄨˋ \u{FA0C} -2.0\nㄨˋ-ㄒㄧㄣ \u{FA0C}心 -5.5\n"] {
        let d = dir();
        fs::create_dir(&d).unwrap();
        let line = |before: &str, r: &str, w: &str| format!("{before}\t{r}\t{w}\t2\t{DAY}\n");
        let text = [line("今天", "ㄨˋ-ㄒㄧㄣ", other), line("我們", "ㄨˋ-ㄒㄧㄣ", other), line("今天", "ㄨˋ-ㄒㄧㄣ", plain), line("今天", "ㄨˋ-ㄒㄧㄣ-ㄓㄨㄥ", &format!("{other}中"))].concat();
        for f in [LEARNING, PREV] {
            fs::write(d.join(f), format!("{}\n{text}", core::learn_store::HEADER)).unwrap();
        }
        let mut e = opened(&d, &format!("{TINY}{rows}"), Layout::Standard);
        assert_eq!(e.learner().records().len(), 4);
        e.user_word_add("ㄨˋ ㄒㄧㄣ", plain).unwrap();
        assert_eq!(e.user_word_remove("ㄨˋ ㄒㄧㄣ", plain), Ok(()));
        let left: Vec<&str> = e.learner().records().iter().map(|r| r.word.as_str()).collect();
        assert_eq!(left, [format!("{other}中")]);
        for f in [LEARNING, PREV] {
            assert_eq!(fs::read_to_string(d.join(f)).unwrap().lines().count(), 2, "{f}");
        }
    }
}

/// A longer word that is still in the list is known in both spellings as well.
#[test]
fn removing_keeps_a_longer_word_of_the_list_in_its_other_spelling() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let longer = "中\u{FA0C}心";
    let text = format!("{}\n今天\tㄓㄨㄥ-ㄨˋ-ㄒㄧㄣ\t{longer}\t2\t{DAY}\n今天\tㄨˋ-ㄒㄧㄣ\t\u{FA0C}心\t2\t{DAY}\n", core::learn_store::HEADER);
    for f in [LEARNING, PREV] {
        fs::write(d.join(f), &text).unwrap();
    }
    let mut e = standard(&d);
    e.user_word_add("ㄨˋ ㄒㄧㄣ", "\u{5140}心").unwrap();
    e.user_word_add("ㄓㄨㄥ ㄨˋ ㄒㄧㄣ", "中\u{5140}心").unwrap();
    assert_eq!(e.user_word_remove("ㄨˋ ㄒㄧㄣ", "\u{5140}心"), Ok(()));
    let words = |f: &str| -> Vec<String> { fs::read_to_string(d.join(f)).unwrap().lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().into()).collect() };
    assert_eq!(e.learner().records().iter().map(|r| r.word.as_str()).collect::<Vec<_>>(), [longer]);
    assert_eq!((words(LEARNING), words(PREV)), (vec![longer.to_string()], vec![longer.to_string()]));
    // It goes with its own word.
    assert_eq!(e.user_word_remove("ㄓㄨㄥ ㄨˋ ㄒㄧㄣ", "中\u{5140}心"), Ok(()));
    assert!(e.learner().is_empty() && files_with(&d, longer).is_empty());
    // To the lexicon the two characters are different ones: its own word stays, the other spelling is not one of its words.
    let d = dir();
    fs::create_dir(&d).unwrap();
    fs::write(d.join(LEARNING), text.replace("今天\tㄨˋ-ㄒㄧㄣ\t\u{FA0C}心", "今天\tㄓㄨㄥ-ㄨˋ-ㄒㄧㄣ\t中\u{5140}心")).unwrap();
    let mut e = opened(&d, &format!("{TINY}ㄓㄨㄥ-ㄨˋ-ㄒㄧㄣ 中\u{5140}心 -5.0\n"), Layout::Standard);
    assert_eq!(e.learner().records().len(), 2);
    e.user_word_add("ㄨˋ ㄒㄧㄣ", "\u{5140}心").unwrap();
    assert_eq!(e.user_word_remove("ㄨˋ ㄒㄧㄣ", "\u{5140}心"), Ok(()));
    assert_eq!(e.learner().records().iter().map(|r| r.word.as_str()).collect::<Vec<_>>(), ["中\u{5140}心"]);
}

/// A word of the list is not learned as a new one by the engine, in the spelling that looks the same neither: that record would outlive the list.
#[test]
fn the_other_spelling_of_a_word_of_the_user_is_not_a_new_word() {
    let other = "\u{FA0C}心";
    for (layout, add) in [(Layout::Standard, false), (Layout::Standard, true), (Layout::Flypy, false), (Layout::Flypy, true)] {
        let mut e = opened(&dir(), &format!("{TINY}ㄨˋ \u{FA0C} -4.0\n"), layout);
        if add {
            e.user_word_add("ㄨˋ ㄒㄧㄣ", "\u{5140}心").unwrap();
        }
        let shown = if layout == Layout::Standard {
            type_syls(&mut e, "ㄨˋ ㄒㄧㄣ");
            let o = pick(&mut e, 2, 1, "\u{FA0C}");
            e.key(k(KeyKind::Enter)).unwrap();
            o.preedit
        } else {
            let o = typ(&mut e, "wuxn");
            let i = o.candidates.iter().position(|w| w == "\u{FA0C}").unwrap();
            let o = e.pick(i).unwrap().unwrap();
            e.key(k(KeyKind::Space)).unwrap();
            o.preedit
        };
        assert_eq!(shown, other, "premise");
        assert_eq!(has_new_word(&e, other), !add, "{} {add}", layout as u8);
    }
}

/// Such a record from before the word was added is left as it is: sending the word is no use of it, and picking another over it does not weaken it.
#[test]
fn a_record_in_the_other_spelling_is_not_used() {
    let other = "\u{FA0C}心";
    for layout in [Layout::Standard, Layout::Flypy] {
        for (add, over) in [(false, false), (true, false), (false, true), (true, true)] {
            let what = format!("{}, added {add}, picked over {over}", layout as u8);
            let d = dir();
            fs::create_dir(&d).unwrap();
            fs::write(d.join(LEARNING), format!("{}\n#\tㄨˋ-ㄒㄧㄣ\t{other}\t40\t{}\n", core::learn_store::HEADER, DAY - 1)).unwrap();
            let mut e = opened(&d, &format!("{TINY}ㄨˋ 物 -3.0\nㄨˋ \u{FA0C} -4.0\nㄨˋ-ㄒㄧㄣ 物心 -6.0\n"), layout);
            if add {
                e.user_word_add("ㄨˋ ㄒㄧㄣ", "\u{5140}心").unwrap();
            }
            let record = |e: &Engine| e.learner().records().iter().filter(|r| r.context == NEWWORD && r.word == other).map(|r| (r.weight.to_bits(), r.day)).collect::<Vec<_>>();
            let was = record(&e);
            assert_eq!(was.len(), 1, "premise, {what}");
            let standard = layout == Layout::Standard;
            let mut o = if standard { type_syls(&mut e, "ㄨˋ ㄒㄧㄣ") } else { typ(&mut e, "wuxn") };
            assert!(o.preedit == other, "premise, {what}: {}", o.preedit);
            if over && standard {
                o = pick(&mut e, 2, 2, "物心");
            } else if over {
                let i = o.candidates.iter().position(|w| w == "物心").unwrap();
                o = e.pick(i).unwrap().unwrap();
            }
            assert!(!over || o.preedit == "物心" || o.commit == "物心", "premise, {what}: {}", o.preedit);
            e.key(k(if standard { KeyKind::Enter } else { KeyKind::Space })).unwrap();
            assert_eq!(record(&e) == was, add, "{what}");
        }
    }
}

#[test]
fn a_failed_forget_keeps_the_row_and_can_be_retried() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    let before = fs::read(d.join(FILE)).unwrap();
    let blocked = block(&d, core::learn_store::TMP);
    for _ in 0..2 {
        assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
        assert!(fs::read(d.join(FILE)).unwrap() == before, "the line is what lets the user try again");
        assert_eq!(list(&e), [format!("{R} {W}*")]);
    }
    assert_eq!(list(&standard_at(&d)), [format!("{R} {W}")], "after a restart it is an ordinary word again");
    drop(blocked);
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty() && list(&e).is_empty());
}
/// An engine on the user words of `d` alone.
fn standard_at(d: &Path) -> Engine {
    let mut e = engine_of(TINY, Layout::Standard);
    assert_eq!(e.user_words_open(d), None);
    e
}

#[test]
fn a_failed_rewrite_keeps_the_row_and_can_be_retried() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱新").unwrap();
    let blocked = block(&d, TMP);
    let shown = version(&e);
    assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
    assert_eq!(list(&e), [format!("{R} 閱新"), format!("{R} {W}*")]);
    assert_ne!(version(&e), shown, "a page fetched before does not have the mark");
    drop(blocked);
    // The mark outlives another change and an edit from outside.
    e.user_word_add(R, "月新").unwrap();
    let text = fs::read_to_string(d.join(FILE)).unwrap();
    fs::write(d.join(FILE), text + "ㄩㄝˋ ㄒㄧㄣ\t月心\n").unwrap();
    e.user_word_add(R, "約心").unwrap();
    assert_eq!(list(&e).iter().filter(|l| l.ends_with('*')).count(), 1);
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert_eq!(list(&e), ["約心", "月心", "月新", "閱新"].map(|w| format!("{R} {w}")));
}

#[test]
fn adding_a_half_removed_word_brings_it_back() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add(R, W).unwrap();
    let blocked = block(&d, TMP);
    assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
    drop(blocked);
    let before = fs::read(d.join(FILE)).unwrap();
    assert_eq!(e.user_word_add(R, W), Ok(Added::New));
    assert_eq!(list(&e), [format!("{R} {W}")]);
    assert!(fs::read(d.join(FILE)).unwrap() == before, "one line, as before");
    assert_eq!(e.user_word_add(R, W), Ok(Added::Already));
}

#[test]
fn a_panic_in_the_middle_can_be_retried() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    e.inject_forget_panic();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.user_word_remove(R, W))).is_err());
    e.reset(ResetMode::Discard); // what the C ABI does then
    assert_eq!(files_with(&d, W), [LEARNING, FILE]);
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty());
}

/// Without a learning file there is nothing to forget on disk, and the word must not become impossible to remove.
#[test]
fn removing_works_without_a_learning_file() {
    let d = dir();
    let mut e = standard_at(&d);
    e.user_word_add(R, W).unwrap();
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty() && !d.join(LEARNING).exists());
    // One from an earlier session that is not open is not touched, and the answer is about the list only.
    fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t1\t{DAY}\n", core::learn_store::HEADER)).unwrap();
    e.user_word_add(R, W).unwrap();
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert_eq!(files_with(&d, W), [LEARNING]);
}

/// The gate is for adding. Taking words away works wherever the settings are open.
#[test]
fn removing_listing_and_clearing_work_while_learning_is_off() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱新").unwrap();
    e.set_learning(false);
    type_syls(&mut e, R);
    assert_eq!(e.user_word_remove(R, W), Ok(()));
    assert!(files_with(&d, W).is_empty());
    assert_eq!(list(&e), [format!("{R} 閱新")]);
    assert_eq!(e.user_words_clear(), Ok(()));
    assert!(list(&e).is_empty() && !d.join(FILE).exists());
}

#[test]
fn a_refused_removal_changes_nothing() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    let learning = fs::read(d.join(LEARNING)).unwrap();
    assert_eq!(e.user_word_remove("ㄩㄝˋ", W), Err(Refused::Invalid));
    fs::write(d.join(FILE), "").unwrap(); // broken while in use
    assert_eq!(e.user_word_remove(R, W), Err(Refused::Unavailable));
    assert!(fs::read(d.join(LEARNING)).unwrap() == learning && has_new_word(&e, W));
    let p = e.user_words_page(0, 10);
    assert_eq!((p.why, p.total, p.items.len()), (Some(Why::Broken), 1, 1), "the words in use are still listed");
    assert!(!p.items[0].unfinished);
}

// ---- in a composition ----

/// The settings can remove a word while it stands in an open composition. Its spelling is a new word waiting to be learned, so without more
/// care the next Enter would write it back. The characters it was spelled with are learned as ever: they are not the word.
#[test]
fn removing_in_a_composition_teaches_nothing() {
    for (r, w, flypy_layout) in [(R, W, false), (FLYPY_R, FLYPY_W, true)] {
        for remove in [false, true] {
            let d = dir();
            let mut e = if flypy_layout { flypy(&d) } else { standard(&d) };
            if flypy_layout { spell_flypy(&mut e) } else { spell(&mut e) }
            if remove {
                e.user_word_add(r, w).unwrap();
                assert_eq!(e.user_word_remove(r, w), Ok(()));
            }
            // What was on the screen is what is sent.
            let o = e.key(k(if flypy_layout { KeyKind::Space } else { KeyKind::Enter })).unwrap();
            assert_eq!(o.commit, w);
            assert_eq!(has_new_word(&e, w), !remove, "{w}: learned when it never was a word of the user");
            assert_eq!(files_with(&d, w).is_empty(), remove, "{w}");
        }
    }
}

#[test]
fn clearing_in_a_composition_teaches_nothing() {
    for (r, w, flypy_layout) in [(R, W, false), (FLYPY_R, FLYPY_W, true)] {
        let d = dir();
        let mut e = if flypy_layout { flypy(&d) } else { standard(&d) };
        if flypy_layout { spell_flypy(&mut e) } else { spell(&mut e) }
        e.user_word_add(r, w).unwrap();
        assert_eq!(e.user_words_clear(), Ok(()));
        let o = e.key(k(if flypy_layout { KeyKind::Space } else { KeyKind::Enter })).unwrap();
        assert_eq!(o.commit, w);
        assert!(files_with(&d, w).is_empty() && e.learner().records().iter().all(|r| r.word.chars().count() == 1), "{w}");
    }
}

/// A pick beside the word makes a new word of all the single characters around it, with the word inside. That one must not be learned either;
/// the character that was picked is, and so is a word of the lexicon that was picked where the word stood.
#[test]
fn removing_in_a_composition_teaches_no_longer_word() {
    let words = |d: &Path| -> Vec<String> {
        let file = fs::read_to_string(d.join(LEARNING)).unwrap_or_default();
        file.lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().to_string()).collect()
    };
    let text = format!("{TINY}ㄓㄨㄥ 鐘 -4.0\n");
    for layout in [Layout::Standard, Layout::Flypy] {
        for how in ["kept", "removed", "cleared", "removed and added again"] {
            let d = dir();
            let (r, w) = if layout == Layout::Standard { (R, "月心") } else { (FLYPY_R, FLYPY_W) };
            let mut e = opened(&d, if layout == Layout::Standard { &text } else { SINGLES }, layout);
            e.user_word_add(r, w).unwrap();
            let (one, longer) = if layout == Layout::Standard {
                assert_eq!(type_syls(&mut e, "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ").preedit, "中月心");
                assert_eq!(pick(&mut e, 3, 1, "鐘").preedit, "鐘月心");
                ("鐘", "鐘月心")
            } else {
                let o = typ(&mut e, "nibjks");
                let o = e.pick(o.candidates.iter().position(|c| c == "妳").unwrap()).unwrap().unwrap();
                assert_eq!(o.preedit, "妳板空");
                ("妳", "妳板空")
            };
            match how {
                "removed" => e.user_word_remove(r, w).unwrap(),
                "cleared" => e.user_words_clear().unwrap(),
                "removed and added again" => {
                    e.user_word_remove(r, w).unwrap();
                    e.user_word_add(r, w).unwrap();
                }
                _ => {}
            }
            assert_eq!(e.key(k(if layout == Layout::Standard { KeyKind::Enter } else { KeyKind::Space })).unwrap().commit, longer);
            let learned = words(&d);
            assert_eq!(learned.iter().any(|x| x == longer), matches!(how, "kept" | "removed and added again"), "{how}: {learned:?}");
            assert!(learned.iter().any(|x| x == one), "{how}: {learned:?}");
            assert!(!matches!(how, "removed" | "cleared") || !learned.iter().any(|x| x.contains(w)), "{how}: {learned:?}");
        }
    }
}

/// The word is out of that composition alone: spelled out in the next one, it is learned as any other, however the first one ended.
#[test]
fn a_removed_word_can_be_learned_from_the_next_composition() {
    for end in [KeyKind::Enter, KeyKind::Esc, KeyKind::Backspace] {
        let mut e = standard(&dir());
        e.user_word_add(R, W).unwrap();
        spell(&mut e);
        e.user_word_remove(R, W).unwrap();
        while !e.key(k(end)).unwrap().preedit.is_empty() {}
        assert!(!has_new_word(&e, W));
        spell(&mut e);
        e.key(k(KeyKind::Enter)).unwrap();
        assert!(has_new_word(&e, W), "{}", end as u8);
    }
}

/// A full composition is sent by itself, whatever the keys: what was removed from it stays out then too.
#[test]
fn a_removed_word_stays_out_when_the_limit_sends() {
    let text = format!("{TINY}ㄓㄨㄥ 鐘 -4.0\nㄋㄧˇ 你 -1.0\nㄏㄠˇ 好 -1.0\nㄋㄧˇ-ㄏㄠˇ 你好 -0.5\n");
    // 鐘月心 with only 鐘 picked.
    let spell = |e: &mut Engine| {
        type_syls(e, "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ");
        (0..3).for_each(|_| drop(e.key(k(KeyKind::Left)).unwrap()));
        let o = e.key(k(KeyKind::Down)).unwrap();
        e.pick(o.candidates.iter().position(|c| c == "鐘").unwrap()).unwrap();
        assert!(e.key(k(KeyKind::End)).unwrap().preedit.ends_with("鐘月心"));
    };
    for (scheme, remove) in [(0, false), (0, true), (1, false), (1, true)] {
        let mut e = opened(&dir(), &text, Layout::Standard);
        e.set_key_scheme(scheme).unwrap();
        e.user_word_add(R, "月心").unwrap();
        spell(&mut e);
        if remove {
            e.user_word_remove(R, "月心").unwrap();
        }
        let mut sent = String::new();
        while sent.is_empty() {
            sent = type_syls(&mut e, "ㄋㄧˇ").commit;
        }
        assert!(sent.starts_with("鐘月心") && sent.chars().count() == 128);
        assert_eq!(e.learner().records().iter().any(|r| r.word.contains("月心")), !remove);
    }
}

/// Two words removed from one composition: each stays out until it is added again.
#[test]
fn every_removed_word_stays_out_for_itself() {
    const LEFT: &str = "ㄓㄨㄥ ㄩㄝˋ";
    let text = format!("{TINY}ㄓㄨㄥ 鐘 -4.0\n");
    for order in [[(R, "月心"), (LEFT, "鐘月")], [(LEFT, "鐘月"), (R, "月心")]] {
        for back in [&order[..0], &order[..1], &order[1..], &order[..]] {
            let mut e = opened(&dir(), &text, Layout::Standard);
            order.iter().for_each(|(r, w)| assert!(e.user_word_add(r, w).is_ok()));
            type_syls(&mut e, "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ");
            assert_eq!(pick(&mut e, 3, 1, "鐘").preedit, "鐘月心");
            order.iter().for_each(|(r, w)| e.user_word_remove(r, w).unwrap());
            back.iter().for_each(|(r, w)| assert!(e.user_word_add(r, w).is_ok()));
            e.key(k(KeyKind::Enter)).unwrap();
            // It holds both.
            assert_eq!(has_new_word(&e, "鐘月心"), back.len() == 2, "{order:?} {back:?}");
        }
    }
}

/// A pick makes what stood there before weaker, but only when the pick itself is learned.
#[test]
fn a_pick_that_is_not_learned_weakens_nothing() {
    const PAIR: &str = "ㄒㄧㄣ ㄓㄨㄥ";
    let text = format!("{TINY}ㄏㄠˇ 好 -1.0\n");
    // Without a left context the key at the pick is another one than at the end.
    for (layout, keys, left) in [(Layout::Standard, "", ""), (Layout::Standard, "", "我們"), (Layout::Flypy, "xnvshk", "我們"), (Layout::Pinyin, "xinzhonghao", "我們")] {
        for how in ["kept", "removed", "removed and added again", "removed and dry-run imported", "removed and imported again"] {
            let mut e = opened(&dir(), &text, layout);
            e.user_word_add(PAIR, "心中").unwrap();
            for word in ["新中", "心中"] {
                e.set_left_context(left);
                if keys.is_empty() {
                    type_syls(&mut e, PAIR);
                    pick(&mut e, 2, 2, word);
                } else {
                    let o = typ(&mut e, keys);
                    e.pick(o.candidates.iter().position(|c| c == word).unwrap()).unwrap();
                }
                if word == "心中" {
                    if how != "kept" { e.user_word_remove(PAIR, word).unwrap(); }
                    if how == "removed and added again" { e.user_word_add(PAIR, word).unwrap(); }
                    if how == "removed and dry-run imported" {
                        let sum = e.user_words_import("ㄒㄧㄣ ㄓㄨㄥ\t心中\n".as_bytes(), 1, 1, true).unwrap();
                        assert!(!sum.applied && sum.valid_new == 1);
                    }
                    if how == "removed and imported again" {
                        let sum = e.user_words_import("ㄒㄧㄣ ㄓㄨㄥ\t心中\n".as_bytes(), 1, 1, false).unwrap();
                        assert!(sum.applied && sum.valid_new == 1);
                    }
                }
                if keys.is_empty() && word == "心中" { type_syls(&mut e, "ㄏㄠˇ"); }
                e.key(k(if keys.is_empty() { KeyKind::Enter } else { KeyKind::Space })).unwrap();
            }
            let still_barred = matches!(how, "removed" | "removed and dry-run imported");
            let weights: Vec<f64> = e.learner().records().iter().filter(|r| r.word == "新中").map(|r| r.weight).collect();
            assert!(!weights.is_empty() && weights.iter().all(|&w| w == if still_barred { 1.0 } else { 0.5 }), "{keys:?} {left:?} {how}: {weights:?}");
            assert_eq!(e.learner().records().iter().any(|r| r.word == "心中"), !still_barred);
        }
    }
}

/// Other words picked where the removed one could have stood: on all of its syllables, and on one of them.
#[test]
fn removing_keeps_the_pick_of_another_word_there() {
    let text = format!("{TINY}ㄩㄝˋ-ㄒㄧㄣ 月薪 -6.0\nㄓㄨㄥ-ㄩㄝˋ 中閱 -6.0\n");
    for (typed, n, word) in [(R, 2, "月薪"), ("ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ", 2, "中閱")] {
        for clear in [false, true] {
            let mut e = opened(&dir(), &text, Layout::Standard);
            e.user_word_add(R, W).unwrap();
            e.set_left_context("我們");
            type_syls(&mut e, typed);
            pick(&mut e, typed.split(' ').count(), n, word);
            if clear { e.user_words_clear().unwrap() } else { e.user_word_remove(R, W).unwrap() }
            e.key(k(KeyKind::Enter)).unwrap();
            assert!(e.learner().records().iter().any(|r| r.word == word && r.context == "我們"), "{word}, {clear}");
            assert!(e.learner().records().iter().all(|r| r.word != W));
        }
    }
}

/// In Double Pinyin a whole sentence can be picked behind a character, with half a syllable still open: its words are part of a longer one.
#[test]
fn removing_reaches_a_picked_sentence() {
    for remove in [false, true] {
        let d = dir();
        let mut e = opened(&d, SINGLES, Layout::Flypy);
        e.user_word_add(FLYPY_R, FLYPY_W).unwrap();
        let o = typ(&mut e, "nibjksb");
        let o = e.pick(o.candidates.iter().position(|c| c == "妳").unwrap()).unwrap().unwrap();
        let i = o.candidates.iter().position(|c| c == FLYPY_W).expect("the rest as one item");
        let o = e.pick(i).unwrap().unwrap();
        assert!(o.preedit.starts_with("妳板空"), "{}", o.preedit);
        if remove {
            e.user_word_remove(FLYPY_R, FLYPY_W).unwrap();
        }
        let o = typ(&mut e, "j");
        assert_eq!(o.preedit, "妳板空板");
        e.key(k(KeyKind::Space)).unwrap();
        let back = files_with(&d, FLYPY_W).iter().any(|f| f == LEARNING);
        assert_eq!(back, !remove, "{:?}", fs::read_to_string(d.join(LEARNING)));
    }
}

/// A clear that could not delete the file leaves the words, and what is on the screen is learned with them as if nobody had tried.
#[cfg(unix)]
#[test]
fn a_clear_that_fails_shows_what_is_left() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: no preconditions, cannot fail.
    extern "C" { fn geteuid() -> u32; }
    if unsafe { geteuid() } == 0 {
        return; // root may delete anything
    }
    let d = dir();
    let mut e = opened(&d, &format!("{TINY}ㄓㄨㄥ 鐘 -4.0\n"), Layout::Standard);
    e.user_word_add(R, "月心").unwrap();
    type_syls(&mut e, "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ");
    assert_eq!(pick(&mut e, 3, 1, "鐘").preedit, "鐘月心");
    fs::set_permissions(&d, fs::Permissions::from_mode(0o500)).unwrap();
    let r = e.user_words_clear();
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r, Err(Refused::Failed));
    assert_eq!(list(&e), [format!("{R} 月心")]);
    assert_eq!(list(&standard_at(&d)), list(&e), "as on disk");
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(has_new_word(&e, "鐘月心"));
    assert_eq!(e.user_words_clear(), Ok(()));
    assert!(list(&e).is_empty() && !d.join(FILE).exists());
}

/// Every character of the word picked and nothing left open, a word before it, and the removal of another word.
#[test]
fn only_picks_inside_the_removed_word_are_dropped() {
    let d = dir();
    let mut e = flypy(&d);
    let o = typ(&mut e, "nihkbjks");
    assert_eq!(o.preedit, "你好半空");
    let i = o.candidates.iter().position(|w| w == "你好").unwrap();
    let o = e.pick(i).unwrap().unwrap();
    let i = o.candidates.iter().position(|w| w == "板").unwrap();
    e.pick(i).unwrap().unwrap();
    e.user_word_add(FLYPY_R, FLYPY_W).unwrap();
    e.user_word_add("ㄎㄨㄥ ㄅㄢˇ", "空板").unwrap();
    assert_eq!(e.user_word_remove("ㄎㄨㄥ ㄅㄢˇ", "空板"), Ok(()));
    e.key(k(KeyKind::Space)).unwrap();
    assert!(e.learner().records().iter().any(|r| r.word.contains("板")), "another word's removal drops nothing of this one");
}

/// A lexicon word goes on being learned after the user words are cleared: it is still there.
#[test]
fn clearing_keeps_the_pick_of_a_lexicon_word() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "新中").unwrap();
    e.set_left_context("我們");
    type_syls(&mut e, "ㄒㄧㄣ ㄓㄨㄥ");
    assert_eq!(pick(&mut e, 2, 2, "新中").preedit, "新中");
    assert_eq!(e.user_words_clear(), Ok(()));
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(e.learner().records().iter().any(|r| r.word == "新中" && r.context == "我們"));
}

/// In Hanyu Pinyin the picks wait in a place of their own.
#[test]
fn removing_drops_a_pinyin_pick() {
    for remove in [false, true] {
        let d = dir();
        let mut e = opened(&d, TINY, Layout::Pinyin);
        e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "新中").unwrap();
        e.set_left_context("我們");
        let o = typ(&mut e, "xinzhongyue");
        let i = o.candidates.iter().position(|w| w == "新中").expect("a candidate");
        e.pick(i).unwrap().unwrap();
        if remove {
            assert_eq!(e.user_word_remove("ㄒㄧㄣ ㄓㄨㄥ", "新中"), Ok(()));
        }
        e.key(k(KeyKind::Space)).unwrap();
        assert_eq!(e.learner().records().iter().any(|r| r.word == "新中"), !remove);
        assert_eq!(files_with(&d, "新中").is_empty(), remove);
    }
}

// ---- ⌘⌫ ----

#[test]
fn command_backspace_takes_a_user_word_out_of_the_file() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "新中").unwrap();
    e.user_word_add(R, W).unwrap();
    type_syls(&mut e, "ㄒㄧㄣ ㄓㄨㄥ");
    highlight(&mut e, 2, 2, "新中");
    assert!(e.key(FORGET).unwrap().handled);
    assert_eq!(list(&e), [format!("{R} {W}")]);
    assert!(files_with(&d, "新中").is_empty());

    let d = dir();
    let mut e = flypy(&d);
    e.user_word_add("ㄋㄧˇ ㄏㄠˇ", "你好").unwrap();
    let o = typ(&mut e, "nihk");
    assert_eq!(o.candidates[o.selected.unwrap()], "你好");
    e.key(FORGET).unwrap();
    assert!(list(&e).is_empty() && files_with(&d, "你好").is_empty());
}

/// The words of the user are hidden, and the lexicon has the same one: what was learned about it goes, as without a list. The word stays in the list and
/// in its file, and once it is seen again the key takes it out. The same with learning on and off.
#[test]
fn command_backspace_leaves_a_hidden_word_in_the_list() {
    for layout in [Layout::Standard, Layout::Flypy] {
        for (learning, row) in [(true, false), (false, false), (true, true), (false, true)] {
            let (reading, word, keys) = if layout == Layout::Standard { ("ㄒㄧㄣ ㄓㄨㄥ", "新中", "") } else { ("ㄋㄧˇ ㄏㄠˇ", "你好", "nihk") };
            let what = format!("{word}, learning {learning}, in the row {row}");
            let d = dir();
            fs::create_dir(&d).unwrap();
            let record = |w: &str| format!("我們\t{}\t{w}\t2\t{DAY}\n", reading.replace(' ', "-"));
            fs::write(d.join(LEARNING), format!("{}\n{}{}", core::learn_store::HEADER, record(word), record("別的"))).unwrap();
            let mut e = opened(&d, if layout == Layout::Standard { TINY } else { FLYPY }, layout);
            e.user_word_add(reading, word).unwrap();
            let file = fs::read(d.join(FILE)).unwrap();
            // The key on the word, in the window or in the row of what is half typed.
            let forget = |e: &mut Engine| {
                e.reset(ResetMode::Discard);
                e.set_left_context("今天");
                if row {
                    let mut o = if keys.is_empty() { type_syls(e, "ㄒㄧㄣ") } else { typ(e, &keys[..3]) };
                    if keys.is_empty() {
                        o = e.key(k(KeyKind::Tab)).unwrap();
                    }
                    for _ in 0..o.total.max(9) {
                        if o.selected.is_some_and(|i| o.candidates[i] == word) {
                            break;
                        }
                        o = e.key(k(KeyKind::Right)).unwrap();
                    }
                    assert!(o.selected.is_some_and(|i| o.candidates[i] == word), "premise, {what}: {:?}", o.candidates);
                } else if keys.is_empty() {
                    type_syls(e, reading);
                    highlight(e, 2, 2, word);
                } else {
                    let o = typ(e, keys);
                    assert_eq!(o.candidates[o.selected.unwrap()], word, "premise, {what}");
                }
                assert!(e.key(FORGET).unwrap().handled);
            };
            e.set_learning(learning);
            e.set_learning_read(false);
            forget(&mut e);
            assert_eq!(list(&e), [format!("{reading} {word}")], "{what}");
            assert!(fs::read(d.join(FILE)).unwrap() == file, "{what}");
            assert_eq!(files_with(&d, word), [FILE], "{what}: what was learned went");
            assert_eq!(e.learner().records().len(), 1, "{what}: and nothing else");
            e.set_learning_read(true);
            forget(&mut e);
            assert!(list(&e).is_empty() && files_with(&d, word).is_empty(), "{what}: seen again");
        }
    }
}

/// Where nothing is learned (a password field, say) a word that is seen can be taken out all the same. That writes no text: the word is gone from the
/// files, and what is sent after it teaches nothing.
#[test]
fn command_backspace_where_nothing_is_learned_only_takes_away() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱新").unwrap();
    e.set_learning(false);
    e.reset(ResetMode::Discard);
    type_syls(&mut e, R);
    highlight(&mut e, 2, 2, W);
    assert!(e.key(FORGET).unwrap().handled);
    assert_eq!(list(&e), [format!("{R} 閱新")]);
    assert!(files_with(&d, W).is_empty());
    e.key(k(KeyKind::Esc)).unwrap();
    assert!(!e.key(k(KeyKind::Enter)).unwrap().commit.is_empty());
    assert!(e.learner().is_empty() && fs::read_to_string(d.join(LEARNING)).unwrap_or_default().lines().count() < 2);
    assert_eq!(e.user_word_add(R, W), Err(Refused::Gate), "nor can it be added there");
}

/// It has always forgotten what was learned, whatever is wrong with the other file.
#[test]
fn command_backspace_still_forgets_when_the_user_file_is_broken() {
    let d = dir();
    let mut e = standard(&d);
    e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "新中").unwrap();
    e.set_left_context("我們");
    type_syls(&mut e, "ㄒㄧㄣ ㄓㄨㄥ");
    pick(&mut e, 2, 2, "新中");
    e.key(k(KeyKind::Enter)).unwrap();
    assert_eq!(files_with(&d, "新中"), [LEARNING, FILE]);
    fs::write(d.join(FILE), "broken").unwrap();
    type_syls(&mut e, "ㄒㄧㄣ ㄓㄨㄥ");
    highlight(&mut e, 2, 2, "新中");
    e.key(FORGET).unwrap();
    assert!(e.learner().is_empty() && files_with(&d, "新中").is_empty());
    assert_eq!(fs::read(d.join(FILE)).unwrap(), b"broken");
}

// ---- the two files ----

#[test]
fn clearing_words_leaves_learning_alone() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    let learning = fs::read(d.join(LEARNING)).unwrap();
    assert_eq!(e.user_words_clear(), Ok(()));
    assert!(list(&e).is_empty() && !d.join(FILE).exists());
    assert!(fs::read(d.join(LEARNING)).unwrap() == learning && has_new_word(&e, W));
}

#[test]
fn clearing_learning_leaves_words_alone() {
    let d = dir();
    let mut e = standard(&d);
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    e.user_word_add(R, W).unwrap();
    let words = fs::read(d.join(FILE)).unwrap();
    e.learning_clear().unwrap();
    assert!(fs::read(d.join(FILE)).unwrap() == words);
    assert_eq!(list(&e), [format!("{R} {W}")]);
}

#[test]
fn one_file_that_cannot_be_opened_leaves_the_other() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    fs::write(d.join(FILE), "#shanjie-userwords v2\n").unwrap();
    let mut e = engine_of(TINY, Layout::Standard);
    e.learning_open(&d).unwrap();
    assert_eq!(e.user_words_open(&d), Some(Why::Newer));
    spell(&mut e);
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(has_new_word(&e, W) && e.learning_status() == 0);
    let p = e.user_words_page(0, 10);
    assert_eq!((p.open, p.why, p.total), (true, Some(Why::Newer), 0));
}

/// The directory could not be used and is put right. Typing, the window, ⌘⌫ and the list do not try it again, which the permissions show that opening
/// takes away; what changes the list does, and then its words are there.
#[test]
fn only_a_change_of_the_list_tries_the_directory_again() {
    let (d, bad) = (dir(), dir());
    fs::create_dir(&d).unwrap();
    fs::write(d.join(FILE), format!("{HEADER}\n{R}\t{W}\n")).unwrap();
    fs::write(&bad, b"no folder").unwrap();
    let mut e = engine_of(TINY, Layout::Standard);
    assert_eq!(e.user_words_open(&bad), Some(Why::Io));
    let shown = version(&e);
    assert_eq!(e.user_words_discard(shown, true, false), Err(Refused::Unavailable));
    fs::remove_file(&bad).unwrap();
    fs::rename(&d, &bad).unwrap();
    #[cfg(unix)]
    let mode = |mode: Option<u32>| {
        use std::os::unix::fs::PermissionsExt;
        if let Some(m) = mode {
            fs::set_permissions(&bad, fs::Permissions::from_mode(m)).unwrap();
        }
        fs::metadata(&bad).unwrap().permissions().mode() & 0o777
    };
    #[cfg(unix)]
    mode(Some(0o755));
    let offered = |e: &mut Engine| {
        type_syls(e, R);
        let o = e.key(k(KeyKind::Space)).unwrap();
        o.candidates.contains(&W.to_string())
    };
    assert!(!offered(&mut e));
    e.key(Key { modifiers: MOD_COMMAND, ..k(KeyKind::Backspace) }).unwrap();
    e.key(k(KeyKind::Esc)).unwrap();
    e.key(k(KeyKind::Enter)).unwrap();
    e.reset(ResetMode::Discard);
    let p = e.user_words_page(0, 10);
    assert_eq!((p.why, p.version, p.total), (Some(Why::Io), shown, 0));
    #[cfg(unix)]
    assert_eq!(mode(None), 0o755, "not opened");
    assert_eq!(e.user_words_discard(shown, true, false), Err(Refused::Stale));
    #[cfg(unix)]
    assert_eq!(mode(None), 0o700, "opened");
    let p = e.user_words_page(0, 10);
    assert_eq!((p.why, p.total), (None, 1));
    assert_ne!(p.version, shown);
    assert!(offered(&mut e));
}

/// Opening takes the place of what was open before, also when the new one cannot be used. The file from before stays as it is.
#[test]
fn opening_again_drops_the_list_from_before() {
    let (d, bad) = (dir(), dir());
    let mut e = standard(&d);
    e.user_word_add(R, W).unwrap();
    let before = fs::read(d.join(FILE)).unwrap();
    let offered = |e: &mut Engine| {
        type_syls(e, R);
        let o = e.key(k(KeyKind::Space)).unwrap();
        e.reset(ResetMode::Discard);
        o.candidates.contains(&W.to_string())
    };
    assert!(offered(&mut e));
    fs::write(&bad, b"no folder").unwrap();
    assert!(e.user_words_open(&bad).is_some());
    assert!(list(&e).is_empty());
    assert!(!offered(&mut e));
    assert!(fs::read(d.join(FILE)).unwrap() == before);
    fs::remove_file(&bad).unwrap();
}

// ---- the list ----

#[test]
fn discard_needs_the_current_version() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let text = format!("{HEADER}\n{R}\t{W}\nunused\n");
    fs::write(d.join(FILE), &text).unwrap();
    fs::write(d.join(CORRUPT), "c").unwrap();
    let mut e = standard(&d);
    let p = e.user_words_page(0, 10);
    assert_eq!((p.total, p.unreadable, p.has_corrupt), (1, 1, true));
    fs::write(d.join(FILE), text.clone() + "another\n").unwrap();
    assert_eq!(e.user_words_discard(p.version, true, true), Err(Refused::Stale));
    assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), text + "another\n");
    let p = e.user_words_page(0, 10);
    assert_eq!((p.unreadable, p.has_corrupt), (2, true));
    assert_eq!(e.user_words_discard(p.version, true, true), Ok(()));
    let p = e.user_words_page(0, 10);
    assert_eq!((p.total, p.unreadable, p.has_corrupt), (1, 0, false));
}

#[test]
fn versions_differ_across_engines() {
    let d = dir();
    let mut a = standard(&d);
    a.user_word_add(R, W).unwrap();
    // As when the layout changes between two pages.
    let mut b = flypy(&d);
    assert_eq!(list(&a), list(&b));
    assert_ne!(version(&a), version(&b));
    assert_eq!(b.user_words_discard(version(&a), true, false), Err(Refused::Stale));
}

#[test]
fn pages_run_from_the_newest_word() {
    let d = dir();
    let mut e = standard(&d);
    let words = ["閱心", "閱新", "月新", "月心", "約心"];
    for w in words {
        e.user_word_add(R, w).unwrap();
    }
    let page = |offset, limit| {
        let p = e.user_words_page(offset, limit);
        assert_eq!((p.open, p.why, p.total, p.version), (true, None, 5, version(&e)));
        p.items.iter().map(|i| i.word.clone()).collect::<Vec<_>>()
    };
    assert_eq!(page(0, 2), ["約心", "月心"]);
    assert_eq!(page(2, 2), ["月新", "閱新"]);
    assert_eq!(page(4, 2), ["閱心"]);
    assert!(page(5, 2).is_empty() && page(usize::MAX, usize::MAX).is_empty() && page(0, 0).is_empty());
}

#[test]
fn without_a_file_there_is_nothing() {
    let mut e = engine_of(TINY, Layout::Standard);
    let p = e.user_words_page(0, 10);
    assert_eq!((p.open, p.why, p.total, p.unreadable, p.has_corrupt, p.items.len()), (false, None, 0, 0, false, 0));
    assert_eq!(e.user_word_add(R, W), Err(Refused::Unavailable));
    assert_eq!(e.user_word_remove(R, W), Err(Refused::Unavailable));
    assert_eq!(e.user_words_clear(), Err(Refused::Unavailable));
    assert_eq!(e.user_words_discard(p.version, true, true), Err(Refused::Unavailable));
}

#[test]
fn import_privacy_gate_matrix_dry_run_and_dedupe() {
    let d = dir();
    fs::create_dir(&d).unwrap();
    let batch = "ㄩㄝˋ ㄒㄧㄣ\t\u{FA0C}心\nㄩㄝˋ ㄒㄧㄣ\t\u{5140}心\n";

    // Full matrix: (learning, learning_read, paused, dry_run, composition_empty)
    for learning in [false, true] {
        for learning_read in [false, true] {
            for paused in [false, true] {
                for dry_run in [false, true] {
                    for comp_empty in [false, true] {
                        let sd = dir();
                        let mut e = standard(&sd);
                        e.set_learning(true);
                        e.set_learning_read(true);
                        if !comp_empty {
                            if paused {
                                // Type a key with learning off so `self.paused` becomes true inside the open composition.
                                e.set_learning(false);
                                type_syls(&mut e, "ㄩㄝˋ");
                                e.set_learning(learning);
                            } else {
                                e.set_learning(learning);
                                type_syls(&mut e, "ㄩㄝˋ");
                            }
                        } else {
                            e.set_learning(learning);
                        }
                        e.set_learning_read(learning_read);
                        let res = e.user_words_import(batch.as_bytes(), 1, 1, dry_run);
                        let should_block = (!comp_empty && (!learning || paused)) || !learning_read;
                        if should_block {
                            assert_eq!(
                                res.err(),
                                Some(Refused::Gate),
                                "learning={learning} read={learning_read} paused={paused} dry={dry_run} empty={comp_empty}"
                            );
                        } else {
                            let sum = res.ok().expect("must succeed when privacy gate allows");
                            assert_eq!(sum.valid_new, 1, "FA0C+5140 must dedupe to 1 new");
                            assert_eq!(sum.duplicate, 1, "FA0C+5140 must report 1 duplicate");
                            assert_eq!(sum.applied, !dry_run);
                        }
                        let _ = fs::remove_dir_all(&sd);
                    }
                }
            }
        }
    }

    // dry_run=1 when unavailable().is_some() (state == 2) returns Unavailable with zero disk I/O.
    let bad = dir();
    fs::create_dir(&bad).unwrap();
    let newer = "#shanjie-userwords v2\n";
    let tmp = bad.join(core::user_store::TMP);
    fs::write(bad.join(FILE), newer).unwrap();
    fs::write(&tmp, b"leftover").unwrap();
    let mut e = engine_of(TINY, Layout::Standard);
    e.set_learning(true);
    e.set_learning_read(true);
    assert_eq!(e.user_words_open(&bad), Some(Why::Newer));
    assert_eq!(e.user_words_import(batch.as_bytes(), 1, 1, true).err(), Some(Refused::Unavailable));
    assert_eq!(fs::read_to_string(bad.join(FILE)).unwrap(), newer);
    assert!(tmp.exists(), "dry_run=1 must not remove leftover .tmp");
    let _ = fs::remove_dir_all(&bad);
    let _ = fs::remove_dir_all(&d);
}
