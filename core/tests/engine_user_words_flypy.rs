//! Words the user added by hand in Double Pinyin: the decoder, the candidate window and its completions, and what picking teaches.
//! Here a word competes with all that sound the same without tones.

use core::engine::*;
use core::flypy::{segment, strip_tone, FirstKeyBodies, FlypyDecodedSlice, ShuangpinScheme};
use core::learn::{Learner, Record, NEWWORD};
use core::lm::{decode_segment_fuzzy, decode_segment_toneless, CappedLexicon, End, Learn, Lm, Profile, Sinit, LEARN_EPS_GLOBAL};
use core::tinylm::TOPK;
use core::user_store::{Refused, FILE, TMP};
use core::user_words::{Toneless, User, UserWords, DECODE_PER_READING, HEADER, SCORE};
use core::Lexicon;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

const DAY: i64 = 20_000;
const LEARNING: &str = core::learn_store::FILE;
const PREV: &str = core::learn_store::PREV;
const R: &str = "ㄩㄝˋ ㄒㄧㄣ";
const W: &str = "閱心";
/// The same keys as `R`.
const OTHER: &str = "ㄩㄝ ㄒㄧㄣˋ";
/// 月薪 is the word of the lexicon for `R`, 約信 the one for `OTHER`. Both are so low that one pick lifts them above the score of a user's word only
/// when it starts from there.
const LEX: &str = "ㄩㄝˋ 月 -4.0\nㄩㄝˋ 閱 -4.5\nㄩㄝ 約 -4.2\nㄒㄧㄣ 心 -4.0\nㄒㄧㄣ 薪 -4.5\nㄒㄧㄣˋ 信 -4.2\nㄓㄨㄥ 中 -3.0\nㄨㄛˇ 我 -2.0\nㄩㄝˋ-ㄒㄧㄣ 月薪 -5.6\nㄩㄝ-ㄒㄧㄣˋ 約信 -5.8\n";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
/// A model that knows no word: the lexicon's scores decide.
fn no_model() -> Arc<Lm> {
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
/// A model that has seen the second of each pair after the first, and nothing else. `</s>`: the end of the sentence.
fn model_of(pairs: &[(&str, &str)]) -> Arc<Lm> {
    let mut words: Vec<&str> = pairs.iter().flat_map(|p| [p.0, p.1]).filter(|w| *w != "</s>").collect();
    words.sort_unstable();
    words.dedup();
    words.splice(0..0, ["<s>", "</s>"]);
    let id = |w: &str| words.iter().position(|x| *x == w).unwrap() as u32;
    let mut seen: Vec<(u32, u32)> = pairs.iter().map(|p| (id(p.0), id(p.1))).collect();
    seen.sort_unstable();
    let mut firsts: Vec<u32> = seen.iter().map(|p| p.0).collect();
    firsts.dedup();
    let mut b = b"SJLM0001".to_vec();
    b.extend((words.len() as u32).to_le_bytes());
    b.extend((10 * (words.len() as u64 - 2)).to_le_bytes());
    b.extend(4u64.to_le_bytes());
    b.extend(0.75f64.to_le_bytes());
    for w in &words {
        b.extend((w.len() as u16).to_le_bytes());
        b.extend(w.as_bytes());
    }
    (0..words.len()).for_each(|i| b.extend((if i < 2 { 0u64 } else { 10 }).to_le_bytes()));
    b.extend((firsts.len() as u32).to_le_bytes());
    firsts.iter().for_each(|f| b.extend(f.to_le_bytes()));
    firsts.iter().for_each(|f| b.extend((2 * seen.iter().filter(|p| p.0 == *f).count() as u64).to_le_bytes()));
    b.extend(0u32.to_le_bytes());
    firsts.iter().for_each(|f| b.extend((seen.iter().filter(|p| p.0 <= *f).count() as u32).to_le_bytes()));
    b.extend((seen.len() as u32).to_le_bytes());
    seen.iter().for_each(|p| b.extend(p.1.to_le_bytes()));
    seen.iter().for_each(|_| b.extend(2u32.to_le_bytes()));
    Arc::new(Lm::parse(&b).unwrap())
}
fn dir() -> PathBuf {
    let d = scratch("user-flypy");
    fs::create_dir(&d).unwrap();
    d
}
/// `d` with both files open and nothing on that adds other items.
fn open(mut e: Engine, d: &Path) -> Engine {
    e.set_prediction(false).unwrap();
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.learning_open(d).unwrap();
    assert_eq!(e.user_words_open(d), None);
    e
}
fn tiny(text: &str, d: &Path) -> Engine {
    tiny_with(text, no_model(), d)
}
fn tiny_with(text: &str, lm: Arc<Lm>, d: &Path) -> Engine {
    let lex = Arc::new(Lexicon::parse(text).unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &lm, None).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(lm, capped);
    open(e, d)
}
fn with_word(d: &Path) -> Engine {
    let mut e = tiny(LEX, d);
    e.user_word_add(R, W).unwrap();
    e
}
/// As in the App, without the words of the user open.
fn real(d: &Path) -> Engine {
    let data = root().join("data");
    let mut e = Engine::new(&data.join("lexicon"), Layout::Flypy).unwrap();
    e.load_lm(&data.join("lm/bigram.sjlm")).unwrap();
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.learning_open(d).unwrap();
    e
}

fn syls(reading: &str) -> Vec<String> {
    reading.split(' ').map(String::from).collect()
}
fn k(kind: KeyKind) -> Key {
    Key::new(kind)
}
const FORGET: Key = Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND };
/// The keys of a reading in Microsoft's scheme.
fn keys(reading: &str) -> String {
    let scheme = ShuangpinScheme::builtin_microsoft();
    let pair = |syl: &str| scheme.iter_pairs().filter(|(_, b)| b.contains(&strip_tone(syl))).map(|((a, b), _)| format!("{a}{b}")).min().unwrap();
    reading.split(' ').map(pair).collect()
}
fn typ(e: &mut Engine, s: &str) -> Output {
    s.chars().map(|c| e.key(Key::ch(c, 0)).unwrap()).last().unwrap()
}
/// Letters as they are, a reading as its keys.
fn shown(e: &mut Engine, before: &str, text: &str) -> Output {
    e.reset(ResetMode::Discard);
    e.set_left_context(before);
    let text = if text.is_ascii() { text.to_string() } else { keys(text) };
    typ(e, &text)
}
fn at(o: &Output, word: &str) -> usize {
    o.candidates.iter().position(|w| w == word).unwrap_or_else(|| panic!("{word} is not in {:?}", o.candidates))
}
fn has(o: &Output, word: &str) -> bool {
    o.candidates.iter().any(|w| w == word)
}
/// The whole list for `text`.
fn listed(e: &mut Engine, before: &str, text: &str) -> Vec<String> {
    let mut o = shown(e, before, text);
    let total = o.total as usize;
    let mut v: Vec<String> = Vec::new();
    while v.len() < total {
        v.truncate(o.first as usize);
        v.extend(o.candidates.iter().cloned());
        for _ in 0..o.candidates.len() - o.selected.unwrap() {
            o = e.key(k(KeyKind::Right)).unwrap();
        }
    }
    e.reset(ResetMode::Discard);
    v
}
/// The item is highlighted and the key pressed: it can be on a later page.
fn on(e: &mut Engine, before: &str, text: &str, word: &str, key: Key) -> Output {
    let mut o = shown(e, before, text);
    for _ in 0..o.total {
        if o.candidates[o.selected.unwrap()] == word {
            return e.key(key).unwrap();
        }
        o = e.key(k(KeyKind::Right)).unwrap();
    }
    panic!("{word} is not in {:?}", o.candidates);
}
/// `word` picked for all of `text`, which sends it.
fn teach(e: &mut Engine, before: &str, text: &str, word: &str) {
    assert_eq!(on(e, before, text, word, k(KeyKind::Space)).commit, word);
}
/// Picked in two contexts, which counts in every other one from now on; as shipped that adds nothing (`LEARN_EPS_GLOBAL`), here as much as in the
/// context itself. Unlike a pick of the context at hand it does not decide the order of the completions by itself, so their scores show.
fn teach_everywhere(e: &mut Engine, text: &str, word: &str) {
    e.set_eps_global(6.0);
    for before in ["我們", "你好"] {
        teach(e, before, text, word);
    }
}
fn knows(e: &Engine, word: &str) -> bool {
    e.learner().records().iter().any(|r| r.word == word)
}
/// The word column of a learning file.
fn words_in(d: &Path, file: &str) -> Vec<String> {
    fs::read_to_string(d.join(file)).unwrap_or_default().lines().skip(1).map(|l| l.split('\t').nth(2).unwrap().to_string()).collect()
}

// ---- decoding ----

#[test]
fn a_word_under_a_strong_homophone_is_first() {
    let mut e = tiny(LEX, &dir());
    assert_eq!(shown(&mut e, "", R).preedit, "月薪", "the lexicon's word, before");
    e.user_word_add(R, W).unwrap();
    assert_eq!(shown(&mut e, "", R).preedit, W);
    assert_eq!(shown(&mut e, "", "ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ").preedit, "我閱心中");
    // With the real words and the real model, alone and in a sentence.
    let d = dir();
    let mut e = real(&d);
    e.user_words_open(&d);
    assert_ne!(shown(&mut e, "", R).preedit, W);
    e.user_word_add(R, W).unwrap();
    assert_eq!(shown(&mut e, "", R).preedit, W);
    let o = shown(&mut e, "", "ㄨㄛˇ ㄉㄜ˙ ㄩㄝˋ ㄒㄧㄣ").preedit;
    assert!(o.ends_with(W), "{o}");
}

/// Both ways, as often as the user changes their mind; elsewhere nothing changes.
#[test]
fn the_last_pick_in_a_context_wins() {
    let mut e = with_word(&dir());
    for (before, other) in [("我們", "月薪"), ("你好", "約信")] {
        for _ in 0..3 {
            for word in [other, W] {
                teach(&mut e, before, R, word);
                assert_eq!(shown(&mut e, before, R).preedit, word);
                assert_eq!(shown(&mut e, "今天", R).preedit, W);
            }
        }
    }
    // A word the lexicon has goes the same way, against a better one of the lexicon and a newer one of the user.
    e.user_word_remove(R, W).unwrap();
    e.user_word_add(OTHER, "約信").unwrap();
    for (before, other) in [("大家", "月薪"), ("今天", "約薪")] {
        for _ in 0..3 {
            for word in [other, "約信"] {
                teach(&mut e, before, R, word);
                assert_eq!(shown(&mut e, before, R).preedit, word, "{before}");
            }
        }
        e.user_word_add(OTHER, "約薪").unwrap();
    }
}

/// How a word is come by: as all that is typed, with more behind it, as a completion, and as one with a character or two before it.
const WAYS: [&str; 5] = ["whole", "partial", "completion", "with a character before", "with two characters before"];

/// `word` picked in one of `WAYS`, and the text sent.
fn pick_in(e: &mut Engine, way: &str, before: &str, word: &str) {
    let (text, word) = typed_in(way, word);
    let mut o = on(e, before, &text, &word, k(KeyKind::Space));
    while o.commit.is_empty() {
        o = e.key(k(KeyKind::Space)).unwrap();
    }
    assert!(o.commit.starts_with(&word), "{way}: {}", o.commit);
}
fn typed_in(way: &str, word: &str) -> (String, String) {
    match way {
        "whole" => (keys(R), word.to_string()),
        "partial" => (keys(&format!("{R} ㄓㄨㄥ")), word.to_string()),
        "completion" => (keys(R)[..3].to_string(), word.to_string()),
        "with a character before" => (keys(&format!("ㄨㄛˇ {R}"))[..5].to_string(), format!("我{word}")),
        _ => (keys(&format!("ㄨㄛˇ ㄨㄛˇ {R}"))[..7].to_string(), format!("我我{word}")),
    }
}
/// Whether the word stands first.
fn first_in(e: &mut Engine, way: &str, before: &str, word: &str) -> bool {
    let (text, word) = typed_in(way, word);
    let o = shown(e, before, &text);
    if way == "whole" || way == "partial" { o.preedit.starts_with(&word) } else { o.candidates[0] == word }
}

/// Without tones two words for the same keys can have two readings, and what is learned about one is not found with the reading of the other.
/// Still the one that was picked last in a context is the one that comes up there, after one pick and whichever the model likes better.
#[test]
fn a_pick_goes_above_a_word_with_other_tones() {
    // After two picks of the same strength the one the model knows as the end of a sentence is ahead.
    let lm = model_of(&[("約信", "</s>"), ("月薪", "</s>"), ("約心", "</s>")]);
    // The user may add a word that the lexicon has as well.
    for (own, other, reading) in [(W, "約信", None), (W, "月薪", None), (W, "約心", Some(OTHER)), (W, "悅心", Some(R)), ("月薪", "約信", None), ("月薪", "約心", Some(OTHER))] {
        for way in WAYS {
            let fresh = || {
                let mut e = tiny_with(LEX, lm.clone(), &dir());
                e.user_word_add(R, own).unwrap();
                if let Some(r) = reading {
                    e.user_word_add(r, other).unwrap();
                }
                e
            };
            let mut e = fresh();
            // The other one first; then each takes the place of the other.
            pick_in(&mut e, way, "我們", other);
            for (n, word) in [own, other, own, other, own].into_iter().enumerate() {
                pick_in(&mut e, way, "我們", word);
                assert!(first_in(&mut e, way, "我們", word), "{way}: {word} of {own} and {other}, pick {n}");
            }
            // What was picked after a text counts after another one with the same last character, but not where the user picked something else.
            for (here, there) in [(own, other), (other, own)] {
                let mut e = fresh();
                // Picked twice, so that it is the stronger one.
                for word in [there, here, there, here] {
                    pick_in(&mut e, way, "我們", word);
                }
                assert!(first_in(&mut e, way, "你們", here), "{way}: {here} counts in the other text");
                pick_in(&mut e, way, "你們", there);
                assert!(first_in(&mut e, way, "你們", there), "{way}: {there}, with {here} picked in the other text");
                assert!(first_in(&mut e, way, "我們", here), "{way}: {here}, with {there} picked in the other text");
            }
        }
    }
    // The real words and the real model: names.
    let d = dir();
    let mut e = real(&d);
    e.user_words_open(&d);
    for (reading, name, others) in [("ㄐㄧㄚ ㄏㄠˋ", "嘉皓", ["家豪", "架好"]), ("ㄕ ㄏㄢˊ", "詩菡", ["是喊", "石漢"]), ("ㄧˋ ㄐㄩㄣ", "奕鈞", ["疑菌", "一軍"])] {
        e.user_word_add(reading, name).unwrap();
        for before in ["我和", "今天", ""] {
            for other in others {
                if !has(&shown(&mut e, before, reading), other) {
                    continue;
                }
                for word in [other, name, other, name] {
                    if shown(&mut e, before, reading).preedit != word {
                        teach(&mut e, before, reading, word);
                    }
                    assert_eq!(shown(&mut e, before, reading).preedit, word, "after {before:?}");
                }
            }
        }
    }
}

/// The weights of what is known about `word` in `before`.
fn weight(e: &Engine, before: &str, word: &str) -> Option<f64> {
    e.learner().records().iter().find(|r| r.context == before && r.word == word).map(|r| r.weight)
}

/// Between two words that are not the user's everything is as it was: their tones keep them apart, in what a pick takes from the other and in where it
/// counts. Also when the user has a word for the same keys.
#[test]
fn words_of_the_lexicon_are_learned_apart() {
    let lm = model_of(&[("約信", "</s>"), ("月薪", "</s>")]);
    let ends = |own: bool, way: &str| {
        let mut e = tiny_with(LEX, lm.clone(), &dir());
        if own {
            e.user_word_add(R, W).unwrap();
        }
        // Listed, but not what a pick takes the place of.
        e.set_user_score(-20.0);
        let mut seen = Vec::new();
        for (before, word) in [("我們", "約信"), ("我們", "月薪"), ("你們", "月薪"), ("他們", "約信"), ("你們", "約信"), ("我們", "約信")] {
            pick_in(&mut e, way, before, word);
            for before in ["我們", "你們", "他們"] {
                let o = shown(&mut e, before, &typed_in(way, word).0);
                let mut order = o.candidates.clone();
                order.retain(|w| w != W);
                seen.push((order, weight(&e, before, "月薪"), weight(&e, before, "約信")));
            }
        }
        seen
    };
    for way in ["whole", "completion"] {
        let (with, without) = (ends(true, way), ends(false, way));
        assert_eq!(with, without, "{way}");
        assert_eq!((with[3].1, with[3].2), (Some(1.0), Some(1.0)), "{way}: neither takes anything from the other");
    }
}

/// So is a word of the lexicon that ends in one of the user's.
#[test]
fn words_of_the_lexicon_that_end_in_a_word_of_the_user_are_learned_apart() {
    let lex = format!("{LEX}ㄨㄛˇ-ㄩㄝˋ-ㄒㄧㄣ 我月薪 -5.6\nㄨㄛˇ-ㄩㄝ-ㄒㄧㄣˋ 我約信 -5.8\n");
    let whole = keys(&format!("ㄨㄛˇ {R}"));
    for text in [&whole[..], &whole[..5]] {
        let seen = [false, true].map(|own| {
            let mut e = tiny(&lex, &dir());
            if own {
                e.user_word_add(R, "月薪").unwrap();
            }
            // Not what is shown first.
            e.set_user_score(-20.0);
            let mut seen = Vec::new();
            for (before, word) in [("我們", "我約信"), ("我們", "我月薪"), ("你們", "我月薪"), ("你們", "我約信"), ("我們", "我約信")] {
                teach(&mut e, before, text, word);
                for before in ["我們", "你們", "他們"] {
                    let o = shown(&mut e, before, text);
                    seen.push((o.preedit, o.candidates, weight(&e, before, "我月薪"), weight(&e, before, "我約信")));
                }
            }
            seen
        });
        assert!(seen[0] == seen[1], "{text}: {seen:?}");
        assert_eq!((seen[0][3].2, seen[0][3].3), (Some(1.0), Some(1.0)), "{text}: neither takes anything from the other");
    }
}

/// The word of the user was picked as a completion with a character before it, and then something else with all of the keys typed.
#[test]
fn a_pick_in_full_weakens_a_completion_with_characters_before_it() {
    let mut e = tiny(&format!("{LEX}ㄨㄛˇ-ㄩㄝ-ㄒㄧㄣˋ 我約信 -8.0\n"), &dir());
    e.user_word_add(R, W).unwrap();
    let whole = keys(&format!("ㄨㄛˇ {R}"));
    teach(&mut e, "我們", &whole[..5], "我約信");
    teach(&mut e, "我們", &whole[..5], "我閱心");
    let known = |e: &Engine| (weight(e, "我們", "我閱心"), weight(e, "我們", "我約信"));
    assert_eq!(known(&e), (Some(1.0), Some(0.5)));
    assert_eq!(shown(&mut e, "我們", &whole).preedit, "我閱心", "premise");
    teach(&mut e, "我們", &whole, "我約信");
    assert_eq!(known(&e), (Some(0.5), Some(1.5)));
    assert_eq!(shown(&mut e, "我們", &whole[..5]).candidates[0], "我約信");
}

/// A pick weakens what stood in its place, also when that was the start of a longer word. One that is not learned in the end takes nothing away
/// either: when it was taken back, or its word was removed before the text was sent.
#[test]
fn a_pick_that_does_not_count_weakens_nothing() {
    let text = keys(&format!("{R} ㄓㄨㄥ"));
    for (what, other_after, own_after) in
        [("sent", 0.5, Some(1.0)), ("a longer word", 0.5, Some(1.0)), ("taken back", 1.0, None), ("removed", 1.0, None), ("not learning", 1.0, None)]
    {
        let longer = if what == "a longer word" { "ㄩㄝ-ㄒㄧㄣˋ-ㄓㄨㄥ 約信中 -0.5\n" } else { "" };
        let mut e = tiny(&format!("{LEX}{longer}"), &dir());
        e.user_word_add(R, W).unwrap();
        teach(&mut e, "我們", R, "約信");
        assert_eq!(weight(&e, "我們", "約信"), Some(1.0));
        assert_eq!(shown(&mut e, "我們", &text).preedit, "約信中", "premise");
        assert!(on(&mut e, "我們", &text, W, k(KeyKind::Space)).commit.is_empty(), "premise: more is there");
        match what {
            "taken back" => {
                while !e.key(k(KeyKind::Backspace)).unwrap().preedit.is_empty() {}
                assert!(shown(&mut e, "我們", &text).preedit.starts_with("約信"));
            }
            "removed" => e.user_word_remove(R, W).unwrap(),
            "not learning" => {
                e.set_learning(false);
                e.set_learning(true);
            }
            _ => {}
        }
        while e.key(k(KeyKind::Space)).unwrap().commit.is_empty() {}
        assert_eq!((weight(&e, "我們", "約信"), weight(&e, "我們", W)), (Some(other_after), own_after), "{what}");
    }
    // Of the completions it is the first one that sounds the same, not one before it that only starts with the same keys.
    let mut e = tiny(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄤˋ 月象 -0.9\nㄩㄝˋ-ㄒㄧㄤˋ 月像 -1.0\n"), &dir());
    e.user_word_add(R, W).unwrap();
    teach(&mut e, "我們", R, "約信");
    teach(&mut e, "我們", "ㄩㄝˋ ㄒㄧㄤˋ", "月像");
    let o = shown(&mut e, "我們", &keys(R)[..3]);
    assert_eq!(o.candidates[..2], ["月像", "約信"], "premise");
    teach(&mut e, "我們", &keys(R)[..3], W);
    assert_eq!([weight(&e, "我們", "月像"), weight(&e, "我們", "約信"), weight(&e, "我們", W)], [Some(1.0), Some(0.5), Some(1.0)]);
}

/// A pick starts from the best score of all that sound the same: the user's word, one of the lexicon with other tones. The same in the decoder and
/// for a completion, whose place shows its score when the record is from another context.
#[test]
fn a_pick_starts_from_the_best_of_the_sound() {
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n").as_bytes()).ok().unwrap();
    for (picked, reading) in [(W, R), ("月薪", R), ("約信", OTHER)] {
        let mut learner = Learner::default();
        learner.teach("我們", &syls(reading), picked, "別的", DAY);
        for text in [LEX.to_string(), LEX.replace("ㄩㄝˋ-ㄒㄧㄣ 月薪 -5.6\nㄩㄝ-ㄒㄧㄣˋ 約信 -5.8\n", "")] {
            if !text.contains(picked) && picked != W {
                continue;
            }
            let capped = CappedLexicon::new(Arc::new(Lexicon::parse(&text).unwrap()), "", &no_model(), None).unwrap();
            for score in [SCORE, -20.0] {
                let best = if score == SCORE { SCORE } else { -5.6 };
                if best == -5.6 && !text.contains("月薪") {
                    continue;
                }
                let user = Some(User { words: &words, score });
                let learn = Learn { learner: &learner, before: "我們", after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user };
                let nb = decode_segment_toneless(&capped, &segment(&keys(R)), &no_model(), 0.5, "<s>", End::Eos, 64, Some(&learn), true, 0, 0.0, None, true, None).unwrap();
                let own = &nb[0].1[0].0;
                assert!(own.0.as_str() == picked && (own.1 - (best + core::lm::LEARN_EPS * 0.5)).abs() < 1e-12, "{picked}: {} {}", own.0.as_str(), own.1);
            }
        }
    }
    for (picked, others) in [("約信", [W, "月薪"]), ("月薪", [W, "約信"]), (W, ["月心", "月薪"])] {
        let mut e = with_word(&dir());
        e.user_word_add(R, "月心").unwrap();
        teach_everywhere(&mut e, R, picked);
        // Half of the second syllable, then all of it.
        let half = keys(R)[..3].to_string();
        for text in [&half, &keys(R)] {
            let o = shown(&mut e, "今天", text);
            assert!(others.iter().all(|w| at(&o, picked) < at(&o, w)), "{text}: {:?}", o.candidates);
        }
    }
    // Where a word of the lexicon is the best, a pick of the user's starts from there.
    let mut e = tiny(&format!("{LEX}ㄓㄨㄥ-ㄒㄧㄣ 中心 -1.0\nㄓㄨㄥ 忠 -4.0\n"), &dir());
    e.set_prediction(true).unwrap();
    e.user_word_add("ㄓㄨㄥ ㄒㄧㄣ", "忠心").unwrap();
    teach_everywhere(&mut e, "ㄓㄨㄥ ㄒㄧㄣ", "忠心");
    e.set_eps_global(2.0);
    for n in [2, 3] {
        let o = shown(&mut e, "今天", &keys("ㄓㄨㄥ ㄒㄧㄣ")[..n]);
        assert!(at(&o, "忠心") < at(&o, "中心"), "{n}: {:?}", o.candidates);
    }
}

/// A word is worth the same wherever it is scored: by this decoder and the one for Zhuyin, in the window, and as a completion of either kind. With
/// the real model, which scores a word of the lexicon that was raised in another way than one that was not.
#[test]
fn a_word_has_one_score() {
    let data = root().join("data");
    let lex = load_lexicon(&data.join("lexicon")).unwrap();
    // Without the trigrams, which the window looks up in another way at the start of a text.
    let mut lm = Lm::parse(&fs::read(data.join("lm/bigram.sjlm")).unwrap()).unwrap();
    lm.add_kn(&fs::read(data.join("lm/kn.sjkn")).unwrap()).unwrap();
    let overlay = fs::read_to_string(data.join("lexicon/overlay-add.tsv")).unwrap();
    let capped = CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap();
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n{R}\t月薪\n").as_bytes()).ok().unwrap();
    let learner = Learner::default();
    let (typed, all) = (segment(&keys(R)), syls(R));
    let fkb = FirstKeyBodies::build(&lex.toneless(), &ShuangpinScheme::builtin_microsoft());
    let cfg = lm.scoring(Profile::Chat);
    for word in ["月薪", W] {
        let mut ends = Vec::new();
        for score in [None, Some(SCORE)] {
            let user = score.map(|score| User { words: &words, score });
            let learn = Learn { learner: &learner, before: "", after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user };
            let zhuyin = decode_segment_fuzzy(&capped, &all, &lm, cfg, "<s>", End::Eos, 999, Some(&learn), true, 0, 0.0, None, None, None).unwrap();
            let Some(zhuyin) = zhuyin.iter().find(|p| p.1.len() == 1 && p.1[0].0.as_str() == word).map(|p| p.0) else {
                assert!(word == W && user.is_none());
                continue;
            };
            let here = decode_segment_toneless(&capped, &typed, &lm, cfg, "<s>", End::Eos, 999, Some(&learn), true, 0, 0.0, None, true, None).unwrap();
            let here = here.iter().find(|p| p.1.len() == 1 && p.1[0].0 .0.as_str() == word).unwrap().0;
            assert_eq!(here.to_bits(), zhuyin.to_bits(), "{word}");
            let user = user.map(|user| Toneless { user, learner: &learner, today: DAY });
            let window = capped.toneless_candidates(&typed, None, &fkb, &lm, Profile::Chat, "", None, true, 0, 0.0, true, &[], user);
            let first = [FlypyDecodedSlice { word: "月", span_len: 1, reading: &all[..1], lp: -4.0, delta: 0.0 }];
            let half = capped.flypy_completions(&typed[..1], Some('x'), &fkb, &first, &lm, Profile::Chat, "", None, true, true, &[], user, false);
            let longer = capped.flypy_completions(&typed[..1], None, &fkb, &first, &lm, Profile::Chat, "", None, true, true, &[], user, true);
            let mut scores = vec![window.iter().find(|c| c.word == word && c.span_len == 2).unwrap().score];
            scores.push(half.iter().find(|c| c.word == word).unwrap().score);
            // Without the user's word it is not among the few that are looked at.
            scores.extend(longer.iter().find(|c| c.word == word).map(|c| c.score));
            assert!(scores.len() == 3 || user.is_none());
            assert!(scores.iter().all(|s| (s - scores[0]).abs() < 1e-12), "{word}: {scores:?}");
            ends.push(here - scores[0]);
        }
        // What the end of the text adds is the same whatever the word scores.
        assert!(ends.iter().all(|e| (e - ends[0]).abs() < 1e-9), "{word}: {ends:?}");
    }
}

/// Nothing learned, and learning turned off since.
#[test]
fn works_with_an_empty_learner() {
    let mut e = with_word(&dir());
    e.set_learning(false);
    assert!(e.learner().is_empty());
    assert_eq!(shown(&mut e, "我們", R).preedit, W);
}

/// A decode takes the first 24 of all that sound the same.
#[test]
fn a_lexicon_word_below_the_first_ones_is_raised() {
    let words: Vec<String> = (0..30).map(|i| format!("{}心", char::from_u32(0x4E00 + i).unwrap())).collect();
    let rows: String = words.iter().enumerate().map(|(i, w)| format!("ㄩㄝˋ-ㄒㄧㄣ {w} {}\n", -5.7 - i as f64 / 100.0)).collect();
    let mut e = tiny(&format!("{LEX}{rows}"), &dir());
    let last = &words[29];
    assert_eq!(shown(&mut e, "", R).preedit, "月薪");
    e.user_word_add(R, last).unwrap();
    assert_eq!(shown(&mut e, "", R).preedit, *last);
    let list = listed(&mut e, "", R);
    assert_eq!((&list[0], list.iter().filter(|w| *w == last).count()), (last, 1));
    assert!(at(&shown(&mut e, "", &keys(R)[..3]), last) < 1, "as a completion");
}

#[test]
fn a_better_word_of_the_lexicon_is_not_brought_down() {
    let mut e = tiny(&format!("{LEX}ㄓㄨㄥ-ㄒㄧㄣ 中心 -1.0\nㄓㄨㄥ-ㄒㄧㄣ 忠心 -2.0\n"), &dir());
    e.user_word_add("ㄓㄨㄥ ㄒㄧㄣ", "中心").unwrap();
    assert_eq!(shown(&mut e, "", "ㄓㄨㄥ ㄒㄧㄣ").preedit, "中心");
    assert_eq!(at(&shown(&mut e, "", &keys("ㄓㄨㄥ ㄒㄧㄣ")[..3]), "中心"), 0, "as a completion");
}

/// The table that holds a word of the lexicon down is not for one the user asked for.
#[test]
fn a_demoted_word_is_not_held_down() {
    let lex = Arc::new(Lexicon::parse(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 閱薪 -7.0\n")).unwrap());
    let demote = core::lm::Demote::parse("ㄩㄝˋ-ㄒㄧㄣ\t月薪\t9\tx\tx\nㄩㄝ-ㄒㄧㄣˋ\t約信\t9\tx\tx\n").unwrap();
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), Some(&demote)).unwrap());
    let mut e = Engine::with_lexicon(lex, Layout::Flypy);
    e.set_lm(no_model(), capped);
    let mut e = open(e, &dir());
    let half = keys(R)[..3].to_string();
    assert_eq!(shown(&mut e, "", R).preedit, "閱薪", "premise: held down");
    assert!(at(&shown(&mut e, "", &half), "月薪") > 0, "premise");
    e.user_word_add(R, "月薪").unwrap();
    assert_eq!(shown(&mut e, "", R).preedit, "月薪");
    assert_eq!(at(&shown(&mut e, "", &half), "月薪"), 0);
}

/// The longest word of this lexicon has two syllables.
#[test]
fn five_to_eight_characters() {
    let mut e = tiny(LEX, &dir());
    e.set_prediction(true).unwrap();
    for n in [5, 6, 7, 8] {
        let reading = ["ㄩㄝˋ", "ㄒㄧㄣ", "ㄓㄨㄥ", "ㄨㄛˇ", "ㄩㄝˋ", "ㄒㄧㄣ", "ㄓㄨㄥ", "ㄨㄛˇ"][..n].join(" ");
        let word: String = "閱心中我閱心中我".chars().take(n).collect();
        e.user_word_add(&reading, &word).unwrap();
        assert_eq!(shown(&mut e, "", &reading).preedit, word);
        assert_eq!(listed(&mut e, "", &reading)[0], word);
        let long = keys(&reading);
        // While it is typed: the last syllable half there, the one before it, two missing. And with more behind it.
        for missing in [1, 3, 4] {
            assert!(has(&shown(&mut e, "", &long[..long.len() - missing]), &word), "{missing}");
        }
        assert!(listed(&mut e, "", &(long.clone() + &keys("ㄓㄨㄥ"))).contains(&word));
        e.user_word_remove(&reading, &word).unwrap();
        assert_ne!(shown(&mut e, "", &reading).preedit, word);
        assert!(!has(&shown(&mut e, "", &long[..long.len() - 1]), &word));
    }
}

/// The list goes by score (docs/spec/user-words.md §4.3). With the real words that puts a word of the user first among those as long as it, apart from
/// a homophone that is very common in the context, and then it is the second.
#[test]
fn a_word_is_among_the_first_two_of_its_length() {
    let mut e = real(&dir());
    assert_eq!(e.user_words_open(&dir()), None);
    let words = [
        (R, W), ("ㄓㄨㄥ ㄍㄨㄛˊ", "忠國"), ("ㄕˋ ㄐㄧㄝˋ", "士介"), ("ㄐㄧㄥ ㄐㄧˋ", "經紀"), ("ㄒㄧ ㄨㄤˋ", "西望"), ("ㄓ ㄉㄠˋ", "之道"), ("ㄅㄨˋ ㄊㄨㄥˊ", "部童"), ("ㄉㄧˋ ㄧ", "地醫"),
        ("ㄍㄨㄥ ㄙ", "宮司"), ("ㄨㄤˊ ㄒㄧㄠˇ ㄇㄧㄥˊ", "王曉茗"), ("ㄕˊ ㄍㄨㄤ ㄨ", "拾光屋"), ("ㄏㄨㄟˋ ㄑㄧㄢ ㄉㄢ", "會簽單"), ("ㄧˋ ㄒㄧㄤˋ", "意象"), ("ㄧㄢˊ ㄐㄧㄡˋ", "言就"),
    ];
    let mut places = [0; 2];
    for (r, w) in words {
        e.user_word_add(r, w).unwrap();
        for before in ["", "我覺得", "明天要去"] {
            let list = listed(&mut e, before, r);
            let at = list.iter().filter(|x| x.chars().count() == w.chars().count()).position(|x| x == w).unwrap();
            assert!(at < 2, "{before}{w}: {at} in {list:?}");
            places[at] += 1;
        }
        e.user_words_clear().unwrap();
    }
    assert!(places[0] >= 30 && places[1] > 0, "{places:?}");
}

#[test]
fn two_words_under_the_same_keys_newest_first() {
    let mut e = with_word(&dir());
    e.user_word_add(OTHER, "約薪").unwrap();
    assert_eq!(shown(&mut e, "", R).preedit, "約薪");
    assert_eq!(listed(&mut e, "", R)[..2], ["約薪", W]);
    e.user_word_add(R, "閱薪").unwrap();
    assert_eq!(listed(&mut e, "", R)[..3], ["閱薪", "約薪", W]);
    // Of the lexicon as well or not.
    let mut e = tiny(LEX, &dir());
    for (reading, word) in [(R, "月薪"), (OTHER, "約薪"), (OTHER, "約信"), (R, W)] {
        e.user_word_add(reading, word).unwrap();
        assert_eq!(shown(&mut e, "", R).preedit, word);
    }
    assert_eq!(listed(&mut e, "", R)[..4], [W, "約信", "約薪", "月薪"]);
}

/// The engine may have learned the word by itself, before it was added.
#[test]
fn a_word_also_learned_takes_the_higher_score() {
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n").as_bytes()).ok().unwrap();
    let capped = CappedLexicon::new(Arc::new(Lexicon::parse(LEX).unwrap()), "", &no_model(), None).unwrap();
    // What was learned two weeks ago counts half.
    for (weight, day, want) in [(0.4, DAY, SCORE), (9.0, DAY, -1.2), (9.0, DAY - 14, -1.0 - 2.0 / 5.5)] {
        let learner = Learner::from_records(vec![Record { context: NEWWORD.into(), reading: syls(R), word: W.into(), weight, day }]);
        let learn = Learn { learner: &learner, before: "", after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user: Some(User { words: &words, score: SCORE }) };
        let nb = decode_segment_toneless(&capped, &segment(&keys(R)), &no_model(), 0.5, "<s>", End::Eos, 64, Some(&learn), true, 0, 0.0, None, true, None).unwrap();
        let own = &nb[0].1[0].0;
        assert!(own.0.as_str() == W && (own.1 - want).abs() < 1e-12, "{}", own.1);
    }
    // The window sees the same day: today the word stands below 月心 (-1.3), which it was above when it was learned.
    let d = dir();
    fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t2\t{}\n", core::learn_store::HEADER, DAY - 14)).unwrap();
    let mut e = tiny(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 月心 -1.3\nㄩㄝˋ-ㄒㄧㄣ 閱薪 -1.0\n"), &d);
    e.user_word_add(R, W).unwrap();
    for text in [&keys(R)[..], &keys(R)[..3]] {
        assert_eq!(shown(&mut e, "", text).candidates[..3], ["閱薪", "月心", W], "{text}");
    }
    // In the engine it is one entry, listed once, and it is not learned by itself any more: neither used nor given up.
    for (how, word) in [("sent", W), ("another one picked", "月薪")] {
        let d = dir();
        fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t2\t{}\n", core::learn_store::HEADER, DAY - 1)).unwrap();
        let mut e = with_word(&d);
        e.set_prediction(true).unwrap();
        for text in [&keys(R)[..], &keys(R)[..3], &keys(R)[..2]] {
            assert_eq!(listed(&mut e, "", text).iter().filter(|w| *w == W).count(), 1, "{text}");
        }
        teach(&mut e, "我們", R, word);
        let r = e.learner().records().iter().find(|r| r.context == NEWWORD).unwrap();
        assert_eq!((r.day, r.weight), (DAY - 1, 2.0), "{how}");
        // From the completions too it is picked as a word of the user.
        teach(&mut e, "今天", &keys(R)[..2], W);
        assert!(e.learner().records().iter().any(|r| r.context == "今天" && r.word == W));
    }
    // Four ends of a sentence are offered: it takes one place of them.
    let d = dir();
    fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t2\t{}\n", core::learn_store::HEADER, DAY - 1)).unwrap();
    let mut e = tiny(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 閱薪 -7.0\n"), &d);
    e.user_word_add(R, W).unwrap();
    let o = shown(&mut e, "", &(keys("ㄨㄛˇ") + &keys(R)[..3]));
    assert_eq!(o.candidates[..4], ["我閱心", "我月薪", "我約信", "我閱薪"]);
}

/// Spelled out of single characters it would be learned as a new word; the user's list has it already.
#[test]
fn a_word_of_the_user_is_not_learned_as_a_new_one() {
    for add in [false, true] {
        let mut e = tiny(&LEX.replace("ㄩㄝˋ-ㄒㄧㄣ 月薪 -5.6\nㄩㄝ-ㄒㄧㄣˋ 約信 -5.8\n", ""), &dir());
        if add {
            e.user_word_add(R, W).unwrap();
            e.set_learning_read(false); // or it is simply there
        }
        let o = shown(&mut e, "", R);
        e.pick(at(&o, "閱")).unwrap();
        assert_eq!(e.key(k(KeyKind::Space)).unwrap().commit, W);
        assert_eq!(e.learner().new_word_day(&syls(R), W).is_some(), !add);
    }
}

/// The decoder tries the newest ones of all that sound the same; the window has them all, and what was picked comes back where it was picked,
/// whatever its place.
#[test]
fn a_picked_word_is_not_lost_among_many() {
    let words: Vec<String> = (0..DECODE_PER_READING + 20).map(|i| format!("{}{}", char::from_u32(0x5000 + i as u32 / 100).unwrap(), char::from_u32(0x5100 + i as u32 % 100).unwrap())).collect();
    let lines: String = words.iter().enumerate().map(|(i, w)| format!("{}\t{w}\n", [R, OTHER][i % 2])).collect();
    let (d, newest) = (dir(), words.last().unwrap());
    fs::write(d.join(FILE), format!("{HEADER}\n{lines}")).unwrap();
    let mut e = tiny(LEX, &d);
    assert_eq!(shown(&mut e, "我們", R).preedit, *newest);
    let list = listed(&mut e, "", R);
    assert!(words.iter().rev().eq(list[..words.len()].iter()), "all of them, the newest first: {list:?}");
    for (oldest, before) in words.iter().zip(["我們", "你好"]) {
        teach(&mut e, before, R, oldest);
        assert_eq!(shown(&mut e, before, R).preedit, *oldest);
        assert_eq!(shown(&mut e, "今天", R).preedit, *newest, "only there");
        assert_eq!(at(&shown(&mut e, before, &keys(R)[..3]), oldest), 0, "as a completion");
        e.set_prediction(true).unwrap();
        assert_eq!(at(&shown(&mut e, before, &keys(R)[..2]), oldest), 1);
        assert!(!has(&shown(&mut e, "今天", &keys(R)[..2]), oldest));
        e.set_prediction(false).unwrap();
    }
    // One the engine also learned by itself is completed in any context.
    let d = dir();
    fs::write(d.join(FILE), format!("{HEADER}\n{lines}")).unwrap();
    fs::write(d.join(LEARNING), format!("{}\n#\t{}\t{}\t2\t{DAY}\n", core::learn_store::HEADER, R.replace(' ', "-"), words[0])).unwrap();
    assert!(has(&shown(&mut tiny(LEX, &d), "今天", &keys(R)[..3]), &words[0]));
    // A decode takes no more than the limit, and past it one the engine also learned by itself, and one that was picked in this context.
    let record = |context: &str, reading: &str, word: &String, weight: f64| Record { context: context.into(), reading: syls(reading), word: word.clone(), weight, day: DAY };
    let learner = Learner::from_records(vec![record(NEWWORD, R, &words[0], 0.5), record("我們", OTHER, &words[1], 1.0)]);
    let list = UserWords::parse(format!("{HEADER}\n{lines}").as_bytes()).ok().unwrap();
    let capped = CappedLexicon::new(Arc::new(Lexicon::parse(LEX).unwrap()), "", &no_model(), None).unwrap();
    for (before, picked) in [("今天", false), ("我們", true)] {
        let learn = Learn { learner: &learner, before, after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user: Some(User { words: &list, score: SCORE }) };
        let nb = decode_segment_toneless(&capped, &segment(&keys(R)), &no_model(), 0.5, "<s>", End::Eos, 999, Some(&learn), true, 0, 0.0, None, true, None).unwrap();
        let tried: Vec<&str> = nb.iter().map(|p| p.1[0].0 .0.as_str()).filter(|w| words.iter().any(|x| x == w)).collect();
        assert_eq!(tried.len(), DECODE_PER_READING + 1 + usize::from(picked), "{before}");
        assert!(tried.contains(&words[0].as_str()) && tried.contains(&words[1].as_str()) == picked, "{before}");
        // As a word of the user, which is more here than what the engine gives it.
        let own = nb.iter().find(|p| p.1[0].0 .0 == words[0].as_str()).unwrap().1[0].0 .1;
        assert!(own == SCORE && core::learn::newword_score(0.5) < SCORE, "{before}: {own}");
    }
}

/// Newer words under the half-typed keys, as many as are looked at, push out the one that sounds like a picked word. The completion of the picked word
/// stays in front of them all the same, on its own and behind other characters: it starts from the score it has when it is typed in full.
#[test]
fn a_picked_completion_stays_in_front_of_many_newer_words() {
    let lex = format!("{LEX}ㄒㄧㄤˋ 像 -4.0\n");
    for newer in [1, DECODE_PER_READING - 1, DECODE_PER_READING, DECODE_PER_READING + 9] {
        let mut e = tiny(&lex, &dir());
        e.user_word_add(R, W).unwrap();
        // Picked in other contexts, so that its place shows its score.
        teach_everywhere(&mut e, R, "月薪");
        for i in 0..newer {
            e.user_word_add("ㄩㄝˋ ㄒㄧㄤˋ", &format!("月{}", char::from_u32(0x5000 + i as u32).unwrap())).unwrap();
        }
        for lead in ["", "我"] {
            let text = keys(if lead.is_empty() { R } else { "ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ" });
            let list = listed(&mut e, "今天", &text[..text.len() - 1]);
            let at = |word: &str| list.iter().position(|w| *w == format!("{lead}{word}"));
            let others = (0..newer).filter_map(|i| at(&format!("月{}", char::from_u32(0x5000 + i as u32).unwrap())));
            let (picked, best) = (at("月薪"), others.min());
            assert!(best.is_some() && picked.is_some_and(|p| Some(p) < best), "{newer}, {lead}: {picked:?} {best:?} {list:?}");
        }
    }
}

/// Two syllables under one pair of keys: the word is found under either.
#[test]
fn a_pair_of_keys_with_two_syllables_finds_both() {
    let scheme = r#"{"format":"shanjie.shuangpin.v1","initials":{"x":"ㄒ"},"zero_starts":["y"],"pairs":{"yy":["ㄩ","ㄩㄝ"],"xx":["ㄒㄧㄣ","ㄒㄧㄥ"]}}"#;
    let mut e = tiny(&format!("{LEX}ㄩˋ 玉 -4.0\nㄒㄧㄥ 星 -4.0\nㄩˋ-ㄒㄧㄥ 玉星 -5.6\n"), &dir());
    e.set_shuangpin_custom(scheme.as_bytes()).unwrap();
    assert_eq!(shown(&mut e, "", "yyxx").preedit, "玉星");
    e.user_word_add(R, W).unwrap();
    assert_eq!(shown(&mut e, "", "yyxx").preedit, W);
    assert_eq!(at(&shown(&mut e, "", "yyx"), W), 0);
    // It does not sound like that one, so the pick starts from its own.
    e.user_word_add("ㄩˋ ㄒㄧㄣ", "玉心").unwrap();
    assert_eq!(shown(&mut e, "", "yyxx").preedit, "玉心", "the lexicon has no word with these two");
    teach_everywhere(&mut e, "yyxx", "玉星");
    assert_ne!(shown(&mut e, "今天", "yyxx").preedit, "玉星");
}

/// Typed another way that only the tolerance forgives, the word is not found, and it does not count for what is.
#[test]
fn a_tolerated_reading_leaves_them_out() {
    let mut e = tiny(&format!("{LEX}ㄒㄧㄥ 星 -9.0\n"), &dir());
    e.set_fuzzy(63).unwrap();
    let near = "ㄩㄝˋ ㄒㄧㄥ";
    assert_eq!(shown(&mut e, "", near).preedit, "月薪", "premise: found by the tolerance");
    e.user_word_add(R, W).unwrap();
    assert!(!listed(&mut e, "", near).contains(&W.to_string()));
    e.user_word_add(near, "月星").unwrap();
    assert_eq!(shown(&mut e, "", near).preedit, "月星");
    // A pick there lifts 月薪 from its own score, not from that of the user's word.
    teach_everywhere(&mut e, near, "月薪");
    assert_eq!(shown(&mut e, "今天", near).preedit, "月星");
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

/// Words come and go in the middle of a composition. From the next key on everything is as if it had been typed after that.
#[test]
fn cached_decode_equals_a_fresh_one() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let words = [(R, W), (R, "月薪"), (OTHER, "約薪"), ("ㄒㄧㄣ ㄓㄨㄥ", "薪中"), ("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ ㄨㄛˇ ㄩㄝˋ", "閱心中我月")];
    let pairs = ["ㄩㄝˋ", "ㄒㄧㄣ", "ㄓㄨㄥ", "ㄨㄛˇ"].map(keys);
    let mut with_a_word = 0;
    for round in 0..40 {
        let d = dir();
        let mut e = tiny(LEX, &d);
        e.set_prediction(round % 2 == 0).unwrap();
        if round % 3 == 0 {
            teach(&mut e, "我們", R, "約信");
        }
        e.set_left_context("我們");
        let mut typed = String::new();
        for _ in 0..12 {
            let (r, w) = words[rng.below(words.len())];
            match rng.below(4) {
                0 => drop(e.user_word_add(r, w).unwrap()),
                1 => drop(e.user_word_remove(r, w)),
                _ => {}
            }
            let pair = &pairs[rng.below(pairs.len())];
            typed += pair;
            let o = typ(&mut e, pair);
            // The same words, and nothing kept.
            let mut fresh = tiny(LEX, &dir());
            fresh.set_prediction(round % 2 == 0).unwrap();
            if round % 3 == 0 {
                teach(&mut fresh, "我們", R, "約信");
            }
            for i in e.user_words_page(0, 256).items.iter().rev() {
                fresh.user_word_add(&i.reading, &i.word).unwrap();
            }
            fresh.set_left_context("我們");
            let want = typ(&mut fresh, &typed);
            assert!(o == want, "{typed}: {} {:?} is not {} {:?}", o.preedit, o.candidates, want.preedit, want.candidates);
            assert_eq!(e.total_score().map(f64::to_bits), fresh.total_score().map(f64::to_bits));
            with_a_word += usize::from(e.user_words_page(0, 256).items.iter().any(|i| o.preedit.contains(&i.word)));
        }
    }
    assert!(with_a_word > 80, "{with_a_word}");
}

// As in engine_user_words_decode.rs, where also a list that changes meanwhile is tested.

fn correcting(d: &Path) -> Engine {
    let mut e = real(d);
    e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
    e.set_rerank(true).unwrap();
    assert_eq!(e.user_words_open(d), None);
    e
}
/// Whether `text` has `word` from its character `at` on.
fn stands(text: &str, at: usize, word: &str) -> bool {
    text.chars().skip(at).take(word.chars().count()).eq(word.chars())
}

/// (before, reading) of public development rows.
fn some_rows(n: usize) -> Vec<(String, String)> {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    rows.into_iter().filter_map(|r| Some((r.ctx, r.reading?))).filter(|r| r.1.iter().all(|s| !s.starts_with('_'))).map(|r| (r.0, r.1.join(" "))).take(n).collect()
}
/// What `typed` shows and what the small model may make of it, here and on another thread; the text starts with `picked` characters that were
/// picked and are not in the job. `own`, words of the user by their places, stay where they are shown: in every candidate, and in the text that is
/// corrected. How many of them are shown, how many candidates there are, and whether the text was changed.
fn corrected(e: &mut Engine, picked: usize, own: &[(usize, &str)], typed: impl Fn(&mut Engine) -> String) -> (usize, usize, bool) {
    let n_gram = typed(e);
    let own: Vec<_> = own.iter().filter(|&&(i, w)| stands(&n_gram, i, w)).collect();
    let Some(job) = e.take_rerank_job() else { return (own.len(), 0, false) };
    let candidates = job.candidates();
    for &&(i, w) in &own {
        assert!(candidates.iter().flatten().all(|text| stands(text, i - picked, w)), "{w} in {n_gram}: {candidates:?}");
    }
    let after = e.apply_rerank(job.run()).unwrap().map(|o| o.preedit);
    if let Some(text) = &after {
        assert!(*text != n_gram && own.iter().all(|&&(i, w)| stands(text, i, w)), "{n_gram} became {text}");
    }
    // The same when the row and the correction are computed on another thread.
    e.set_pred_async(true);
    typed(e);
    let there = e.take_rerank_job().unwrap();
    assert!(there.candidates() == candidates, "{n_gram}");
    let result = std::thread::spawn(move || there.run()).join().unwrap();
    assert!(e.apply_rerank(result).unwrap().map(|o| o.preedit) == after, "{n_gram}");
    e.set_pred_async(false);
    (own.len(), candidates.concat().len(), after.is_some())
}

#[test]
fn the_correction_keeps_the_words_of_the_user() {
    for (profile, rows, at_least) in [(Profile::Chat, 40, (50, 5, 150)), (Profile::Formal, 12, (15, 1, 40))] {
        let mut e = correcting(&dir());
        e.set_profile(profile).unwrap();
        // One the lexicon lacks, another one, and one it has below the score.
        let (dream, company) = (("ㄇㄥˋ ㄧ", "夢依"), ("ㄍㄨㄥ ㄙ", "公司"));
        for (reading, word) in [(R, W), dream, company] {
            e.user_word_add(reading, word).unwrap();
        }
        let (mut words, mut candidates, mut changed) = (0, Vec::new(), 0);
        for (before, row) in some_rows(rows) {
            let n = syls(&row).len();
            for (text, own) in [
                (format!("{R} {row}"), vec![(0, W)]),
                (format!("{row} {}", dream.0), vec![(n, dream.1)]),
                (format!("{} {row} {R}", company.0), vec![(0, company.1), (n + 2, W)]),
            ] {
                let (w, c, a) = corrected(&mut e, 0, &own, |e| shown(e, &before, &text).preedit);
                words += w;
                candidates.extend((c > 0).then_some(c));
                changed += usize::from(a);
            }
        }
        assert!(candidates.len() > at_least.0 && changed > at_least.1 && words > at_least.2, "premise: {}, {changed}, {words}", candidates.len());
        // The words cost no candidates.
        assert!(candidates.iter().filter(|&&n| n == TOPK).count() > at_least.0, "{candidates:?}");
    }
}

/// The lexicon has the same sounds in words that are much used, and the texts are so short that there are few other ways to write the rest: without
/// care some of the candidates lack the word.
#[test]
fn the_correction_keeps_long_words_of_the_user() {
    let mut e = correcting(&dir());
    for (reading, word) in [("ㄨㄛˇ ㄇㄣ˙ ㄉㄜ˙", "我門的"), ("ㄊㄞˊ ㄅㄟˇ ㄕˋ ㄓㄤˇ", "台北市掌")] {
        e.user_word_add(reading, word).unwrap();
        for (text, at) in [(format!("{reading} ㄊㄚ ㄏㄣˇ ㄏㄠˇ"), 0), (format!("ㄊㄚ ㄏㄣˇ ㄏㄠˇ {reading}"), 3)] {
            let (words, candidates, _) = corrected(&mut e, 0, &[(at, word)], |e| shown(e, "", &text).preedit);
            assert_eq!((words, candidates), (1, TOPK), "{text}");
        }
    }
}

/// The first words were picked, which takes them out of what is decoded; the rest is typed behind them.
#[test]
fn the_correction_keeps_the_words_of_the_user_behind_a_pick() {
    let mut e = correcting(&dir());
    e.user_word_add(R, W).unwrap();
    for rest in ["ㄏㄣˇ ㄏㄠˇ", "ㄗㄞˋ ㄓㄜˋ ㄌㄧˇ"] {
        let (words, candidates, _) = corrected(&mut e, 2, &[(2, W)], |e| {
            let o = on(e, "", &format!("ㄊㄚ ㄇㄣ˙ {R}"), "她們", k(KeyKind::Space));
            assert_eq!((o.commit.as_str(), o.preedit.as_str()), ("", "她們閱心"));
            typ(e, &keys(rest)).preedit
        });
        assert_eq!((words, candidates), (1, TOPK), "{rest}");
    }
}

/// The words and the readings the engine goes on with are those of the text it shows, not of the one it decoded first.
#[test]
fn what_was_corrected_is_what_is_sent_and_learned() {
    let mut e = correcting(&dir());
    let fix = |e: &mut Engine| e.take_rerank_job().and_then(|j| e.apply_rerank(j.run()).unwrap()).map(|o| o.preedit);
    let mut sent = 0;
    for (before, row) in some_rows(40) {
        shown(&mut e, &before, &row);
        if let Some(text) = fix(&mut e) {
            assert_eq!(e.reset(ResetMode::CommitFinished).commit, text);
            sent += 1;
        }
    }
    assert!(sent > 0, "premise");
    // At the start of a sentence a pick is learned with the reading of the syllable behind it: here one that only the corrected text has.
    let o = on(&mut e, "", "ㄊㄚ ㄇㄣ˙ ㄅㄧㄢ ㄧˋ ㄕ ㄅㄞˋ ㄌㄜ˙", "她們", k(KeyKind::Space));
    assert_eq!((o.preedit.as_str(), fix(&mut e).as_deref()), ("她們便宜失敗了", Some("她們編譯失敗了")), "premise");
    assert_eq!(e.key(k(KeyKind::Space)).unwrap().commit, "她們編譯失敗了");
    let learned: Vec<_> = e.learner().records().iter().filter(|r| r.word == "她們").map(|r| r.context.as_str()).collect();
    assert_eq!(learned, ["^>ㄅㄧㄢ"]);
}

#[test]
fn the_correction_keeps_a_word_of_the_user_where_it_is() {
    let mut e = correcting(&dir());
    let (syl, word) = ("ㄒㄧㄣ", "欣新");
    e.user_word_add(&format!("{syl} {syl}"), word).unwrap();
    let text = shown(&mut e, "", &[syl; 3].join(" ")).preedit;
    let at = if text.starts_with(word) { 0 } else { 1 };
    assert!(text.contains(word), "{text}");
    let texts = e.take_rerank_job().expect("a job").candidates().concat();
    assert!(texts.len() > 1 && texts.iter().all(|t| stands(t, at, word)), "{texts:?}");
    shown(&mut e, "", &[syl; 2].join(" "));
    assert!(e.take_rerank_job().is_none());
    assert_eq!((e.guard_skips(), e.fuzzy_skips()), (0, 0), "one candidate is left, it was not kept out");
}

#[test]
fn a_taught_word_of_the_user_keeps_the_correction_out() {
    for (word, other) in [(W, "月薪"), ("月薪", W)] {
        let mut e = correcting(&dir());
        e.user_word_add(R, "月薪").unwrap();
        e.user_word_add(R, W).unwrap();
        teach(&mut e, "今天", R, other);
        teach(&mut e, "今天", R, word);
        let sentence = format!("{R} ㄏㄣˇ ㄏㄠˇ");
        assert!(shown(&mut e, "今天", &sentence).preedit.starts_with(word));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_none()), (1, true), "{word}");
        assert!(shown(&mut e, "我們", &sentence).preedit.starts_with(W));
        assert_eq!(e.guard_skips(), 0, "{word}");
        // Wherever it stands in the text.
        assert_eq!(shown(&mut e, "", &format!("ㄐㄧㄣ ㄊㄧㄢ {sentence}")).preedit, format!("今天{word}很好"));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_none()), (1, true), "{word}");
    }
}

/// What the engine learned by itself is no pick: the text beside the word is corrected as ever, also when the record lifts the word.
#[test]
fn a_word_of_the_user_that_was_learned_too_is_corrected_around() {
    for weight in [0.4, 2.0, 9.0] {
        let d = dir();
        fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t{weight}\t{DAY}\n", core::learn_store::HEADER)).unwrap();
        let mut e = correcting(&d);
        e.user_word_add(R, W).unwrap();
        assert!(shown(&mut e, "今天", &format!("{R} ㄊㄚ ㄏㄣˇ ㄏㄠˇ")).preedit.starts_with(W));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_some()), (0, true), "{weight}");
    }
}

#[test]
fn a_learned_first_character_does_not_take_a_word_of_the_user_apart() {
    let d = dir();
    fs::write(d.join(LEARNING), format!("{}\n^>ㄒㄧㄣ\tㄩㄝˋ\t粵\t9\t{DAY}\n^>ㄩㄝˋ\tㄨㄛˋ\t沃\t9\t{DAY}\n", core::learn_store::HEADER)).unwrap();
    let mut e = correcting(&d);
    let candidates = |e: &mut Engine, text: &str| {
        shown(e, "", text);
        e.take_rerank_job().expect("a job").candidates().concat()
    };
    let (inside, before) = (format!("{R} ㄊㄚ ㄏㄣˇ ㄏㄠˇ"), format!("ㄨㄛˇ {R} ㄊㄚ ㄏㄣˇ ㄏㄠˇ"));
    let starts = |texts: &[String], c: char| texts.iter().any(|t| t.starts_with(c));
    assert!(starts(&candidates(&mut e, &inside), '粵') && starts(&candidates(&mut e, &before), '沃'), "premise");
    e.user_word_add(R, W).unwrap();
    let texts = candidates(&mut e, &inside);
    assert!(texts.iter().all(|t| stands(t, 0, W)), "{texts:?}");
    assert_eq!((e.sinit_stats().stretches, e.sinit_stats().missing), (1, 1));
    let texts = candidates(&mut e, &before);
    assert!(texts.iter().all(|t| stands(t, 1, W)) && starts(&texts, '沃'), "{texts:?}");
}

// ---- hidden, removed, cleared ----

#[test]
fn reading_off_hides_user_words() {
    let mut e = with_word(&dir());
    teach(&mut e, "我們", R, "月薪");
    teach(&mut e, "我們", R, W);
    e.set_prediction(true).unwrap();
    e.set_learning_read(false);
    for text in [&keys(R)[..], &keys(R)[..3], &keys(R)[..2]] {
        assert!(!listed(&mut e, "我們", text).contains(&W.to_string()), "{text}");
    }
    assert_eq!(shown(&mut e, "我們", R).preedit, "月薪");
    e.set_learning_read(true);
    assert_eq!(shown(&mut e, "我們", R).preedit, W);
    // A pick does not ask for them either: 約信 is the lexicon's then, and takes nothing from a word with other tones.
    let mut e = tiny(LEX, &dir());
    e.user_word_add(OTHER, "約信").unwrap();
    teach(&mut e, "我們", R, "月薪");
    e.set_learning_read(false);
    teach(&mut e, "我們", R, "約信");
    assert_eq!((weight(&e, "我們", "月薪"), weight(&e, "我們", "約信")), (Some(1.0), Some(1.0)));
}

/// Every place a word can come from, for one that was removed and for one whose removal did not finish.
#[test]
fn a_removed_word_is_nowhere() {
    for finished in [true, false] {
        let d = dir();
        let mut e = with_word(&d);
        e.set_prediction(true).unwrap();
        for before in ["我們", ""] {
            teach(&mut e, before, R, "月薪");
            teach(&mut e, before, R, W);
        }
        if !finished {
            fs::create_dir(d.join(TMP)).unwrap();
        }
        assert_eq!(e.user_word_remove(R, W), if finished { Ok(()) } else { Err(Refused::Failed) });
        assert!(!knows(&e, W));
        let sentence = keys(&format!("ㄨㄛˇ {R} ㄓㄨㄥ"));
        for before in ["", "我們", "今天"] {
            for n in 1..=sentence.len() {
                let o = shown(&mut e, before, &sentence[..n]);
                assert!(!o.preedit.contains(W) && !o.candidates.iter().any(|w| w.contains(W)), "{before} {}: {} {:?}", &sentence[..n], o.preedit, o.candidates);
            }
            for text in [&keys(R)[..], &keys(R)[..3], &keys(R)[..2]] {
                assert!(!listed(&mut e, before, text).contains(&W.to_string()), "{before} {text}");
            }
        }
        if !finished {
            // Taken back, it is all there again, except for what was learned.
            fs::remove_dir(d.join(TMP)).unwrap();
            e.user_word_add(R, W).unwrap();
            assert_eq!(shown(&mut e, "今天", R).preedit, W);
        }
    }
}

/// ⌘⌫ on the word in the window, for all that was typed, for a part of it, and as a completion. The result shows at once.
#[test]
fn command_backspace_takes_the_word_out() {
    let all = keys(R);
    for (text, rest) in [(all.clone(), "月薪"), (all.clone() + &keys("ㄓㄨㄥ"), "月薪中"), (all[..3].to_string(), "月x"), (all[..2].to_string(), "月")] {
        let mut e = with_word(&dir());
        e.set_prediction(true).unwrap();
        let o = on(&mut e, "", &text, W, FORGET);
        assert_eq!(o.preedit, rest);
        assert!(!has(&o, W) && e.user_words_page(0, 9).total == 0, "{text}");
    }
}

/// From the window: picked with more to come, then taken away in the settings, then sent.
#[test]
fn picking_then_removing_teaches_nothing() {
    let text = keys(R) + &keys("ㄓㄨㄥ");
    for how in ["kept", "removed", "cleared"] {
        let d = dir();
        let mut e = with_word(&d);
        e.user_word_add(R, "閱薪").unwrap();
        let o = shown(&mut e, "我們", &text);
        assert_eq!(o.preedit, "閱薪中");
        assert_eq!(e.pick(at(&o, W)).unwrap().unwrap().preedit, "閱心中");
        match how {
            "removed" => e.user_word_remove(R, W).unwrap(),
            "cleared" => e.user_words_clear().unwrap(),
            _ => {}
        }
        assert_eq!(e.key(k(KeyKind::Space)).unwrap().commit, "閱心中", "what was on the screen");
        assert_eq!(knows(&e, W), how == "kept");
        assert_eq!(words_in(&d, LEARNING).iter().any(|w| w == W), how == "kept");
    }
}

/// The window was open and still shows the word after the settings removed it: for all that was typed, for a part, as a completion, and as the
/// end of a longer one. What is picked is sent as it was shown, and not learned.
#[test]
fn a_window_from_before_brings_nothing_back() {
    let all = keys(R);
    let we = keys("ㄨㄛˇ");
    for (text, item) in [(all.clone(), W), (all.clone() + &keys("ㄓㄨㄥ"), W), (all[..3].to_string(), W), (we + &all[..3], "我閱心")] {
        for how in ["kept", "removed", "cleared"] {
            let mut e = with_word(&dir());
            // Another one stands first: a pick of what comes first anyway is no choice.
            e.user_word_add(R, "月心").unwrap();
            let o = shown(&mut e, "我們", &text);
            let i = at(&o, item);
            match how {
                "removed" => e.user_word_remove(R, W).unwrap(),
                "cleared" => e.user_words_clear().unwrap(),
                _ => {}
            }
            let o = e.pick(i).unwrap().unwrap();
            let sent = if o.commit.is_empty() { e.key(k(KeyKind::Space)).unwrap().commit } else { o.commit };
            assert!(sent.starts_with(item), "{sent}");
            assert_eq!(e.learner().records().iter().any(|r| r.word.contains(W)), how == "kept", "{text} {how}");
        }
    }
}

/// 我閱心 stays in the list when 閱心 goes, and what was picked of it in the text that is still open is learned.
#[test]
fn a_longer_word_in_the_list_keeps_its_pick() {
    for listed in [false, true] {
        let mut e = with_word(&dir());
        e.user_word_add("ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ", "我閱心").unwrap();
        e.user_word_add("ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ", "我月心").unwrap();
        let o = shown(&mut e, "今天", &format!("ㄨㄛˇ {R} ㄓㄨㄥ"));
        assert!(o.preedit.starts_with("我月心"));
        e.pick(at(&o, "我閱心")).unwrap();
        e.user_word_remove(R, W).unwrap();
        if !listed {
            e.user_word_remove("ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ", "我閱心").unwrap();
        }
        e.key(k(KeyKind::Space)).unwrap();
        assert_eq!(knows(&e, "我閱心"), listed);
    }
}

// ---- the window and its completions ----

#[test]
fn completions_offer_user_words() {
    let (all, we) = (keys(R), keys("ㄨㄛˇ"));
    for word in [W, "月薪"] {
        let mut e = tiny(LEX, &dir());
        let places = |e: &mut Engine| {
            let mut v = Vec::new();
            for (predict, text, item) in [
                (false, all[..3].to_string(), word.to_string()),
                (false, we.clone() + &all[..3], format!("我{word}")),
                (true, all[..2].to_string(), word.to_string()),
            ] {
                e.set_prediction(predict).unwrap();
                v.push(shown(e, "", &text).candidates.iter().position(|w| *w == item));
            }
            v
        };
        let before = places(&mut e);
        assert_eq!(before.iter().any(Option::is_some), word != W);
        e.user_word_add(R, word).unwrap();
        // First of those that go on; the text as it stands comes first where no key waits.
        assert_eq!(places(&mut e), [Some(0), Some(0), Some(1)], "{word}, before {before:?}");
        // What is picked is what is sent, and it is learned.
        assert_eq!(on(&mut e, "我們", &all[..2], word, k(KeyKind::Space)).commit, word);
        teach(&mut e, "今天", R, if word == W { "月薪" } else { "約信" });
        teach(&mut e, "今天", R, word);
        assert!(e.learner().records().iter().any(|r| r.word == word && r.context == "今天"));
    }
    // The word learned by itself before stays one item, under the user's score.
    let mut e = with_word(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中").unwrap();
    e.set_prediction(true).unwrap();
    let o = shown(&mut e, "", R);
    assert_eq!(o.candidates[..2], [W, "閱心中"], "one that goes on");
    // While a syllable is not finished, the words that end with it come first, however low they are.
    let mut e = tiny(&LEX.replace("ㄩㄝ-ㄒㄧㄣˋ 約信 -5.8\n", ""), &dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中").unwrap();
    e.set_prediction(true).unwrap();
    assert_eq!(shown(&mut e, "", &keys(R)[..3]).candidates[..2], ["月薪", "閱心中"]);
    // The same text can also be put together from what is shown and a word the model knows after it, and score more: what is shown was picked here
    // before. The user's reading is still the one that counts.
    let model = model_of(&[(W, "中信")]);
    for own in [false, true] {
        let mut e = tiny_with(&format!("{LEX}ㄓㄨㄥ-ㄒㄧㄣˋ 中信 -1.0\n"), model.clone(), &dir());
        e.user_word_add(R, W).unwrap();
        if own {
            e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ ㄒㄧㄣ", "閱心中信").unwrap();
        }
        e.set_prediction(true).unwrap();
        for word in ["月薪", W, "閱心中信"] {
            teach(&mut e, "我們", &keys(R), word);
        }
        let reading = &e.learner().records().iter().find(|r| r.word == "閱心中信").unwrap().reading;
        assert_eq!(reading[3], if own { "ㄒㄧㄣ" } else { "ㄒㄧㄣˋ" });
    }
}

/// A pick in the context at hand puts the word first among the completions, one that is not the newest too.
#[test]
fn a_picked_word_comes_first_in_the_completions() {
    let mut e = with_word(&dir());
    e.set_prediction(true).unwrap();
    e.user_word_add(R, "閱薪").unwrap();
    for word in [W, "閱薪", "約信", W] {
        teach(&mut e, "我們", R, word);
        for (text, place) in [(&keys(R)[..3], 0), (&keys(R)[..2], 1)] {
            assert_eq!(at(&shown(&mut e, "我們", text), word), place, "{text}");
        }
    }
}

/// What someone composed out of a completion comes back as one, without being a word of anybody's: the text decoded so far and a word of the
/// lexicon after it.
#[test]
fn learned_combinations_stay_in_the_completions() {
    let mut seen = Vec::new();
    for file in ["not opened", "empty"] {
        let d = dir();
        let mut e = real(&d);
        if file == "empty" {
            fs::write(d.join(FILE), format!("{HEADER}\n")).unwrap();
            assert_eq!(e.user_words_open(&d), None);
        }
        let o = shown(&mut e, "我們", "nih");
        assert_eq!(e.pick(at(&o, "你還")).unwrap().unwrap().commit, "你還", "{file}");
        let o = shown(&mut e, "我們", "ni");
        assert!(at(&o, "你還") > 0, "{file}");
        seen.push(o.candidates);
    }
    assert_eq!(seen[0], seen[1]);
}

/// After a clear a learned word stays among the completions only while it can be put together from what was decoded and a word of the lexicon.
#[test]
fn a_cleared_word_is_a_completion_only_as_a_combination() {
    for (reading, word, stays) in [(R, "月心", true), (R, W, false)] {
        let mut e = tiny(LEX, &dir());
        e.set_prediction(true).unwrap();
        e.user_word_add(reading, word).unwrap();
        teach(&mut e, "我們", reading, "月薪");
        teach(&mut e, "我們", reading, word);
        e.user_words_clear().unwrap();
        assert!(knows(&e, word));
        for text in [&keys(reading)[..2], &keys(reading)[..3]] {
            let o = shown(&mut e, "我們", text);
            assert_eq!(has(&o, word), stays, "{text}: {:?}", o.candidates);
            if stays {
                assert_eq!(e.pick(at(&o, word)).unwrap().unwrap().commit, word);
            }
        }
    }
}

/// What was picked is learned as one, the text before the word with it. It goes with the word, from the file and its older copy; what was put
/// together in the same place without it stays.
#[test]
fn a_completion_with_a_user_word_goes_with_it() {
    let d = dir();
    let mut e = with_word(&d);
    // It stands first; what comes first anyway teaches nothing.
    e.user_word_add(R, "月心").unwrap();
    let half = keys("ㄨㄛˇ") + &keys(R)[..3];
    teach(&mut e, "今天", &half, "我閱心");
    teach(&mut e, "今天", &half, "我月薪");
    e.reset(ResetMode::Discard);
    fs::copy(d.join(LEARNING), d.join(PREV)).unwrap();
    assert_eq!(words_in(&d, PREV), ["我閱心", "我閱心", "我月薪"], "premise: learned, then weakened by the other one");
    assert!(has(&shown(&mut e, "今天", &half), "我閱心"));
    e.reset(ResetMode::Discard);
    e.user_word_remove(R, W).unwrap();
    assert_eq!((words_in(&d, LEARNING), words_in(&d, PREV)), (vec!["我月薪".to_string()], vec!["我月薪".to_string()]));
    let o = shown(&mut e, "今天", &half);
    assert!(!has(&o, "我閱心") && has(&o, "我月薪"), "{:?}", o.candidates);
}

#[test]
fn without_a_model_user_words_are_candidates() {
    for word in [W, "約信"] {
        let mut e = open(Engine::with_lexicon(Arc::new(Lexicon::parse(LEX).unwrap()), Layout::Flypy), &dir());
        e.user_word_add(if word == W { R } else { OTHER }, word).unwrap();
        let list = listed(&mut e, "", R);
        assert_eq!(list.iter().position(|w| w == word), Some(1), "after the text as it stands: {list:?}");
        assert_eq!(list.iter().filter(|w| *w == word).count(), 1);
        assert_eq!(at(&shown(&mut e, "", &keys(R)[..3]), word), 0);
        assert_eq!(at(&shown(&mut e, "", &(keys("ㄨㄛˇ") + &keys(R)[..3])), &format!("我{word}")), 0);
        let o = shown(&mut e, "", &(keys(R) + &keys("ㄓㄨㄥ")));
        assert_eq!(e.pick(at(&o, word)).unwrap().unwrap().preedit, format!("{word}中"));
        e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中").unwrap();
        assert!(listed(&mut e, "", &(keys(R) + &keys("ㄓㄨㄥ"))).contains(&"閱心中".to_string()), "longer than any of the lexicon");
    }
    // Learned by itself as well: one item, picked as a word of the user, for all of the keys and with one missing.
    let d = dir();
    fs::write(d.join(LEARNING), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t2\t{}\n", core::learn_store::HEADER, DAY - 1)).unwrap();
    // A better word stands before it: what comes first anyway teaches nothing.
    let lex = Lexicon::parse(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 閱薪 -1.0\n")).unwrap();
    let mut e = open(Engine::with_lexicon(Arc::new(lex), Layout::Flypy), &d);
    e.user_word_add(R, W).unwrap();
    for (before, text) in [("今天", keys(R)), ("大家", keys(R)[..3].to_string())] {
        assert_eq!(listed(&mut e, before, &text).iter().filter(|w| *w == W).count(), 1);
        teach(&mut e, before, &text, W);
        assert!(e.learner().records().iter().any(|r| r.context == before && r.word == W), "{before}");
    }
}
