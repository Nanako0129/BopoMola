//! The words the user added by hand, as they are decoded, listed and picked in the standard layout (core/src/user_words.rs `User`,
//! core/src/lm.rs). What is added and removed, and what goes along, is in core/tests/engine_user_words.rs; that nothing changes without a
//! word is in core/tests/engine_user_words_same.rs. Invented words. The tests with the real data need data/lm/bigram.sjlm.

use core::engine::*;
use core::learn::{Record, NEWWORD};
use core::lm::{decode_segment_fuzzy, history, CappedLexicon, End, Learn, Lm, Profile, Sinit, LEARN_EPS_GLOBAL};
use core::tinylm::TOPK;
use core::user_store::{Refused, UserStore, FILE, TMP};
use core::user_words::{User, UserWords, DECODE_PER_READING, HEADER, SCORE};
use core::{Lexicon, OverlayLayer, VariantOrder, BEAM_S1};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::scratch;

const DAY: i64 = 20_000;
const L: Layout = Layout::Standard;
const R: &str = "ㄩㄝˋ ㄒㄧㄣ";
const W: &str = "閱心";
/// 月薪 is the word of the lexicon for `R`, stronger than the two characters.
const LEX: &str = "ㄩㄝˋ 月 -4.0\nㄩㄝˋ 閱 -4.5\nㄒㄧㄣ 心 -4.0\nㄒㄧㄣ 薪 -4.5\nㄓㄨㄥ 中 -3.0\nㄨㄛˇ 我 -2.0\nㄩㄝˋ-ㄒㄧㄣ 月薪 -5.28\n";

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

/// The real lexicon and model, with its side file.
struct Real {
    lex: Arc<Lexicon>,
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}
fn real() -> &'static Real {
    static S: OnceLock<Real> = OnceLock::new();
    S.get_or_init(|| {
        let lex = load_lexicon(&root().join("data/lexicon")).unwrap();
        let mut lm = Lm::load(&root().join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm and classes.sjc (see engine_lm.rs)");
        lm.add_kn(&fs::read(root().join("data/lm/kn.sjkn")).unwrap()).unwrap();
        let overlay = fs::read_to_string(root().join("data/lexicon/overlay-add.tsv")).unwrap();
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        Real { lex, lm: Arc::new(lm), capped }
    })
}

fn dir() -> PathBuf {
    let d = scratch("user-decode");
    fs::create_dir(&d).unwrap();
    d
}

fn open(mut e: Engine, d: &Path) -> Engine {
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.set_prediction(false).unwrap(); // the window lists the row's items before its own
    e.learning_open(d).unwrap();
    assert_eq!(e.user_words_open(d), None);
    e
}
fn on(lex: Arc<Lexicon>, d: &Path) -> Engine {
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, L);
    e.set_lm(no_model(), capped);
    open(e, d)
}
fn tiny(text: &str, d: &Path) -> Engine {
    on(Arc::new(Lexicon::parse(text).unwrap()), d)
}
fn real_engine(d: &Path) -> Engine {
    let r = real();
    let mut e = Engine::with_lexicon(r.lex.clone(), L);
    e.set_lm(r.lm.clone(), r.capped.clone());
    open(e, d)
}
/// An engine with `W` added.
fn with_word(d: &Path) -> Engine {
    let mut e = tiny(LEX, d);
    e.user_word_add(R, W).unwrap();
    e
}

fn syls(reading: &str) -> Vec<String> {
    reading.split(' ').map(String::from).collect()
}
fn k(kind: KeyKind) -> Key {
    Key::new(kind)
}
const FORGET: Key = Key { kind: KeyKind::Backspace, ch: '\0', modifiers: MOD_COMMAND };

fn keys_of(reading: &str) -> Vec<Key> {
    let mut v = Vec::new();
    for syl in reading.split(' ') {
        if syl == "，" {
            v.push(Key::ch(',', MOD_SHIFT));
            continue;
        }
        let mut toned = false;
        for c in syl.chars() {
            let key = L.key_of_tone(c).inspect(|_| toned = true).or_else(|| L.key_of_symbol(c)).unwrap();
            v.push(Key::ch(key, 0));
        }
        if !toned {
            v.push(k(KeyKind::Space));
        }
    }
    v
}
fn type_syls(e: &mut Engine, reading: &str) -> Output {
    keys_of(reading).into_iter().map(|key| e.key(key).unwrap()).last().unwrap()
}
fn shown(e: &mut Engine, before: &str, reading: &str) -> String {
    e.reset(ResetMode::Discard);
    e.set_left_context(before);
    type_syls(e, reading).preedit
}
/// The whole list of the window for the span ending at the cursor, which is closed again.
fn listed(e: &mut Engine) -> Vec<String> {
    let mut o = e.key(k(KeyKind::Space)).unwrap();
    let total = o.total as usize;
    let mut v: Vec<String> = Vec::new();
    while v.len() < total {
        let first = o.first as usize;
        v.truncate(first);
        v.extend(o.candidates.iter().cloned());
        for _ in 0..o.candidates.len() - o.selected.unwrap() {
            o = e.key(k(KeyKind::Right)).unwrap();
        }
    }
    e.key(k(KeyKind::Esc)).unwrap();
    v
}
fn pick(e: &mut Engine, word: &str) -> Output {
    let mut o = e.key(k(KeyKind::Space)).unwrap();
    for _ in 0..6000 {
        if o.candidates[o.selected.unwrap()] == word {
            e.key(k(KeyKind::Enter)).unwrap();
            return e.key(k(KeyKind::End)).unwrap();
        }
        o = e.key(k(KeyKind::Right)).unwrap();
    }
    panic!("no such candidate");
}
/// `reading` after `before`, `word` picked over all of it, sent.
fn teach(e: &mut Engine, before: &str, reading: &str, word: &str) {
    shown(e, before, reading);
    assert_eq!(pick(e, word).preedit, word);
    assert_eq!(e.key(k(KeyKind::Enter)).unwrap().commit, word);
}
fn block(d: &Path) -> PathBuf {
    fs::create_dir(d.join(TMP)).unwrap();
    d.join(TMP)
}

// ---- decoding ----

#[test]
fn a_word_under_a_strong_homophone_is_first() {
    let d = dir();
    let mut e = tiny(LEX, &d);
    assert_eq!(shown(&mut e, "", R), "月薪", "the lexicon's word, before");
    e.user_word_add(R, W).unwrap();
    assert_eq!(shown(&mut e, "", R), W);
    assert_eq!(shown(&mut e, "", "ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ"), "我閱心中");
    // With the real words and the real model, alone and in a sentence.
    let mut e = real_engine(&dir());
    assert_eq!(shown(&mut e, "", R), "月薪");
    e.user_word_add(R, W).unwrap();
    assert_eq!(shown(&mut e, "", R), W);
    let o = shown(&mut e, "", "ㄨㄛˇ ㄉㄜ˙ ㄩㄝˋ ㄒㄧㄣ");
    assert!(o.ends_with(W), "{o}");
}

/// The other keyboard, and Microsoft's keys on the first one.
#[test]
fn the_other_zhuyin_layouts_have_them_too() {
    for (layout, scheme) in [(Layout::Eten, 0), (L, 1)] {
        let mut e = open(Engine::with_lexicon(Arc::new(Lexicon::parse(LEX).unwrap()), layout), &dir());
        e.set_lm(no_model(), Arc::new(CappedLexicon::new(Arc::new(Lexicon::parse(LEX).unwrap()), "", &no_model(), None).unwrap()));
        e.set_key_scheme(scheme).unwrap();
        let mut typed = |add: bool| {
            if add {
                e.user_word_add(R, W).unwrap();
            }
            e.reset(ResetMode::Discard);
            for c in "ㄩㄝˋㄒㄧㄣ".chars() {
                e.key(Key::ch(layout.key_of_tone(c).or_else(|| layout.key_of_symbol(c)).unwrap(), 0)).unwrap();
            }
            let o = e.key(k(KeyKind::Space)).unwrap();
            // Microsoft's window is for what starts at the cursor.
            if scheme == 1 {
                e.key(k(KeyKind::Home)).unwrap();
            }
            (o.preedit, e.key(k(KeyKind::Down)).unwrap().candidates)
        };
        assert_eq!(typed(false).0, "月薪");
        let (text, list) = typed(true);
        assert_eq!((text.as_str(), list.iter().position(|w| w == W)), (W, Some(0)), "scheme {scheme}: {list:?}");
    }
}

/// Both ways, as often as the user changes their mind; elsewhere nothing changes.
#[test]
fn the_last_pick_in_a_context_wins() {
    let d = dir();
    let mut e = with_word(&d);
    for _ in 0..3 {
        teach(&mut e, "我們", R, "月薪");
        assert_eq!(shown(&mut e, "我們", R), "月薪");
        assert_eq!(shown(&mut e, "今天", R), W);
        teach(&mut e, "我們", R, W);
        assert_eq!(shown(&mut e, "我們", R), W);
        assert_eq!(shown(&mut e, "今天", R), W);
    }
    // A word the lexicon has goes the same way.
    e.user_word_remove(R, W).unwrap();
    e.user_word_add(R, "月薪").unwrap();
    teach(&mut e, "你們", "ㄩㄝˋ ㄒㄧㄣ", "月薪");
    assert_eq!(shown(&mut e, "你們", R), "月薪");
}

/// Nothing learned, and learning turned off since.
#[test]
fn works_with_an_empty_learner() {
    let mut e = with_word(&dir());
    e.set_learning(false);
    assert!(e.learner().is_empty());
    assert_eq!(shown(&mut e, "我們", R), W);
    assert_eq!(e.total_score().map(f64::to_bits), {
        e.set_learning(true);
        shown(&mut e, "我們", R);
        e.total_score().map(f64::to_bits)
    });
}

#[test]
fn a_lexicon_word_below_the_top_twelve_is_raised() {
    let mut text = LEX.to_string();
    let words: Vec<String> = (0..14).map(|i| format!("{}心", char::from_u32(0x4E00 + i).unwrap())).collect();
    for (i, w) in words.iter().enumerate() {
        text += &format!("ㄩㄝˋ-ㄒㄧㄣ {w} {}\n", -5.3 - i as f64 / 10.0);
    }
    let last = &words[13];
    let mut e = tiny(&text, &dir());
    assert_eq!(shown(&mut e, "", R), "月薪");
    e.user_word_add(R, last).unwrap();
    assert_eq!(shown(&mut e, "", R), *last);
    let list = listed(&mut e);
    assert_eq!((&list[0], list.iter().filter(|w| *w == last).count()), (last, 1));
}

/// The table that holds a word of the lexicon down is not for one the user asked for.
#[test]
fn a_demoted_word_is_not_held_down() {
    let lex = Arc::new(Lexicon::parse(LEX).unwrap());
    let demote = core::lm::Demote::parse("ㄩㄝˋ-ㄒㄧㄣ\t月薪\t9\tx\tx\n").unwrap();
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), Some(&demote)).unwrap());
    let mut e = Engine::with_lexicon(lex, L);
    e.set_lm(no_model(), capped);
    let mut e = open(e, &dir());
    assert_eq!(shown(&mut e, "", R), "月心", "premise: held down");
    e.user_word_add(R, "月薪").unwrap();
    assert_eq!(shown(&mut e, "", R), "月薪");
}

/// ⌘⌫ shows its result at once, so what was decoded with the word must not be used again. A row of the lexicon is still found after that,
/// with the score it had.
#[test]
fn command_backspace_decodes_without_the_word() {
    let text = format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 閱薪 -7.0\n");
    let mut e = tiny(&text, &dir());
    e.user_word_add(R, "閱薪").unwrap();
    assert_eq!(shown(&mut e, "", &format!("{R} ㄓㄨㄥ {R}")), "閱薪中閱薪");
    e.key(k(KeyKind::Space)).unwrap();
    assert_eq!(e.key(FORGET).unwrap().preedit, "月薪中月薪");
    // Also where the word stands frozen by a pick somewhere else.
    e.user_word_add(R, "閱薪").unwrap();
    shown(&mut e, "", &format!("ㄓㄨㄥ {R}"));
    e.key(k(KeyKind::Home)).unwrap();
    e.key(k(KeyKind::Right)).unwrap();
    assert_eq!(pick(&mut e, "中").preedit, "中閱薪");
    e.key(k(KeyKind::Space)).unwrap();
    assert_eq!(e.key(FORGET).unwrap().preedit, "中月薪");
}

/// The longest word of this lexicon has two syllables.
#[test]
fn five_to_eight_characters() {
    let mut e = tiny(LEX, &dir());
    for n in [5, 6, 7, 8] {
        let reading = ["ㄩㄝˋ", "ㄒㄧㄣ", "ㄓㄨㄥ", "ㄨㄛˇ", "ㄩㄝˋ", "ㄒㄧㄣ", "ㄓㄨㄥ", "ㄨㄛˇ"][..n].join(" ");
        let word: String = "閱心中我閱心中我".chars().take(n).collect();
        e.user_word_add(&reading, &word).unwrap();
        assert_eq!(shown(&mut e, "", &reading), word);
        assert_eq!(listed(&mut e)[0], word);
        assert_eq!(e.max_window_len(), n);
        e.user_word_remove(&reading, &word).unwrap();
        assert_ne!(shown(&mut e, "", &reading), word);
    }
}

#[test]
fn two_words_under_one_reading_newest_first() {
    let mut e = with_word(&dir());
    e.user_word_add(R, "閱薪").unwrap();
    assert_eq!(shown(&mut e, "", R), "閱薪");
    assert_eq!(listed(&mut e)[..3], ["閱薪", W, "月薪"]);
}

/// The two scores the engine has for a path must be one: it corrects by comparing them. `case` says what the word is to the lexicon.
#[test]
fn total_score_matches_the_decoder() {
    let r = real();
    // The colloquial rows: words the lexicon has under a reading only with the switch on.
    let (colloq_reading, colloq) = r.lex.colloq_rows().into_iter().find(|(k, w)| k.len() == 3 && !r.lex.has(k, w)).expect("a colloquial row of three syllables");
    let cases: [(&str, String, String, f64); 4] = [
        ("the lexicon lacks it", R.into(), W.into(), SCORE),
        ("the lexicon has it, below the score", R.into(), "月薪".into(), SCORE),
        ("the lexicon has it, above the score", "ㄨㄛˇ ㄇㄣ˙".into(), "我們".into(), -9.0),
        ("only a colloquial row", colloq_reading.join(" "), colloq, SCORE),
    ];
    for (case, reading, word, score) in &cases {
        for picked in [false, true] {
            let d = dir();
            let mut e = real_engine(&d);
            e.set_recur(false);
            e.set_reading_decode(false);
            e.set_user_score(*score);
            e.user_word_add(reading, word).unwrap();
            if picked {
                // Another word first, so that this one is a pick.
                shown(&mut e, "今天", reading);
                let other = listed(&mut e).into_iter().find(|w| w != word && w.chars().count() == word.chars().count());
                if let Some(other) = other {
                    teach(&mut e, "今天", reading, &other);
                }
                teach(&mut e, "今天", reading, word);
            }
            for before in ["", "今天"] {
                for sentence in [reading.clone(), format!("{reading} ㄏㄣˇ ㄏㄠˇ"), format!("ㄨㄛˇ {reading}")] {
                    let text = shown(&mut e, before, &sentence);
                    let at = syls(&sentence);
                    let store = UserStore::open(&d);
                    let learn = Learn {
                        learner: e.learner(),
                        before,
                        after: None,
                        today: DAY,
                        eps_global: LEARN_EPS_GLOBAL,
                        sinit: Sinit::Off,
                        user: Some(User { words: store.words(), score: *score }),
                    };
                    let t3 = core::tone3::positions(&at, &r.lex, true);
                    let cfg = r.lm.scoring(Profile::Chat);
                    let nb = decode_segment_fuzzy(
                        &r.capped, &at, &r.lm, cfg, history(before, &r.lm), End::Eos, BEAM_S1, Some(&learn), true, 0, core::fuzzy::DELTA_SOUND, None,
                        Some((&t3, core::tone3::DELTA_TONE3)), None,
                    )
                    .unwrap();
                    let best: String = nb[0].1.iter().map(|w| w.0.as_str()).collect();
                    assert_eq!(text, best, "{case}, {picked}");
                    if before.is_empty() || picked {
                        assert!(text.contains(word.as_str()), "{case}, {picked}: {text}");
                    }
                    let total = e.total_score().unwrap();
                    assert!((total - nb[0].0).abs() < 1e-9, "{case}, {picked}, {sentence}: {total} is not {}", nb[0].0);
                }
            }
        }
    }
}

/// The same with the word picked in the window and text in front of it and behind it. A picked word has the score its row has in the lexicon, one
/// that has no row that of the user's words; the text in front is closed with it, and the text behind it starts from it.
#[test]
fn total_score_matches_the_decoder_around_a_picked_word() {
    let r = real();
    let (front, behind) = ("ㄨㄛˇ ㄇㄣ˙", "ㄏㄣˇ ㄏㄠˇ");
    // It was learned by itself a half-life ago: at half its weight (4.0) that is still more than `SCORE` (-1.5).
    let learned = Record { context: NEWWORD.into(), reading: syls(R), word: W.into(), weight: 8.0, day: DAY - core::learn::HALF_LIFE_DAYS as i64 };
    for (case, word, record) in [("the lexicon lacks it", W, None), ("the lexicon has it, below the score", "月薪", None), ("learned by itself as well", W, Some(learned))] {
        let d = dir();
        if let Some(r) = &record {
            fs::write(d.join(core::learn_store::FILE), format!("{}\n{}\t{}\t{}\t{}\t{}\n", core::learn_store::HEADER, r.context, r.reading.join("-"), r.word, r.weight, r.day)).unwrap();
        }
        let mut e = real_engine(&d);
        e.set_recur(false);
        e.set_reading_decode(false);
        e.user_word_add(R, word).unwrap();
        let store = UserStore::open(&d);
        let user = User { words: store.words(), score: SCORE };
        let lp = r.capped.best_lp_with(&syls(R), word, true).unwrap_or_else(|| user.score_of(e.learner(), &syls(R), word, DAY));
        assert_eq!(lp > SCORE, record.is_some(), "premise: {case}: {lp}");
        for before in ["", "今天"] {
            shown(&mut e, before, R);
            assert_eq!(pick(&mut e, word).preedit, word);
            e.key(k(KeyKind::Home)).unwrap();
            type_syls(&mut e, front);
            let decoded = |text: &str, before: &str, prev: &str, end: End, after: Option<&str>| {
                let learn = Learn { learner: e.learner(), before, after, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user: Some(user) };
                let nb = decode_segment_fuzzy(
                    &r.capped, &syls(text), &r.lm, r.lm.scoring(Profile::Chat), prev, end, BEAM_S1, Some(&learn), true, 0, core::fuzzy::DELTA_SOUND, None, None, None,
                )
                .unwrap();
                (nb[0].1.iter().map(|w| w.0.as_str()).collect::<String>(), nb[0].0)
            };
            let (first, of_first) = decoded(front, before, history(before, &r.lm), End::Next { word, lp, delta: 0.0 }, Some("ㄩㄝˋ"));
            let (then, of_then) = decoded(behind, &format!("{before}{first}{word}"), word, End::Eos, None);
            e.key(k(KeyKind::End)).unwrap();
            assert_eq!(type_syls(&mut e, behind).preedit, format!("{first}{word}{then}"), "{case}");
            let total = e.total_score().unwrap();
            assert!((total - of_first - of_then).abs() < 1e-9, "{case}, after {before:?}: {total} is not {of_first} and {of_then}");
        }
    }
}

/// What learning adds starts from the score of the user's word when that is the best of the reading, or the only one.
#[test]
fn one_pick_is_three_above_the_word() {
    let capped = |text: &str| CappedLexicon::new(Arc::new(Lexicon::parse(text).unwrap()), "", &no_model(), None).unwrap();
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n").as_bytes()).ok().unwrap();
    let mut learner = core::learn::Learner::default();
    learner.teach("我們", &syls(R), W, "月薪", DAY);
    for text in [LEX.to_string(), LEX.replace("ㄩㄝˋ-ㄒㄧㄣ 月薪 -5.28\n", "")] {
        let capped = capped(&text);
        for (before, want) in [("我們", SCORE + core::lm::LEARN_EPS * 0.5), ("今天", SCORE)] {
            let learn = Learn { learner: &learner, before, after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user: Some(User { words: &words, score: SCORE }) };
            let nb = decode_segment_fuzzy(&capped, &syls(R), &no_model(), 0.5, "<s>", End::Eos, 64, Some(&learn), true, 0, 0.0, None, None, None).unwrap();
            let own = nb[0].1.first().unwrap();
            assert!(own.0.as_str() == W && (own.1 - want).abs() < 1e-12, "{before}: {}", own.1);
        }
    }
}

/// The engine may have learned the word by itself, before it was added.
#[test]
fn a_word_also_learned_takes_the_higher_score() {
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n").as_bytes()).ok().unwrap();
    let user = User { words: &words, score: SCORE };
    let at = |weight: f64| {
        let learner = core::learn::Learner::from_records(vec![Record { context: NEWWORD.into(), reading: syls(R), word: W.into(), weight, day: DAY }]);
        user.tried(&learner, &syls(R), DAY)[0].1
    };
    assert_eq!(at(0.4), SCORE, "a weak one does not take it down");
    assert!((at(9.0) - -1.2).abs() < 1e-12);
    // In the engine it is one entry, listed once, and it is not learned by itself any more.
    let d = dir();
    fs::write(d.join(core::learn_store::FILE), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t2\t{}\n", core::learn_store::HEADER, DAY - 1)).unwrap();
    let mut e = with_word(&d);
    assert_eq!(shown(&mut e, "", R), W);
    assert_eq!(listed(&mut e).iter().filter(|w| *w == W).count(), 1);
    e.key(k(KeyKind::Enter)).unwrap();
    assert_eq!(e.learner().new_word_day(&syls(R), W), Some(DAY - 1), "not counted as a use");
}

/// Spelled out of single characters it would be learned as a new word; the user's list has it already.
#[test]
fn a_word_of_the_user_is_not_learned_as_a_new_one() {
    for add in [false, true] {
        // No word of two characters, so that the engine learns one.
        let mut e = tiny(&LEX.replace("ㄩㄝˋ-ㄒㄧㄣ 月薪 -5.28\n", ""), &dir());
        if add {
            e.user_word_add(R, W).unwrap();
            e.set_learning_read(false); // or it is simply there
        }
        shown(&mut e, "", R);
        e.key(k(KeyKind::Left)).unwrap();
        assert_eq!(pick(&mut e, "閱").preedit, W);
        e.key(k(KeyKind::Enter)).unwrap();
        assert_eq!(e.learner().new_word_day(&syls(R), W).is_some(), !add);
    }
}

// ---- many words of one reading ----

/// `n` words of two characters under `R`, the oldest first, then the engine on them.
fn crowded(n: usize, d: &Path) -> (Vec<String>, Engine) {
    let words: Vec<String> = (0..n).map(|i| format!("{}{}", char::from_u32(0x5000 + i as u32 / 100).unwrap(), char::from_u32(0x5100 + i as u32 % 100).unwrap())).collect();
    let lines: String = words.iter().map(|w| format!("{R}\t{w}\n")).collect();
    fs::write(d.join(FILE), format!("{HEADER}\n{lines}")).unwrap();
    let e = tiny(LEX, d);
    (words, e)
}

/// The decoder tries the newest ones; the window has them all, and what was picked comes back where it was picked, whatever its place.
#[test]
fn a_picked_word_is_not_lost_among_many() {
    let (words, mut e) = crowded(DECODE_PER_READING + 20, &dir());
    let oldest = &words[0];
    assert_eq!(shown(&mut e, "我們", R), *words.last().unwrap());
    let list = listed(&mut e);
    assert!(words.iter().rev().eq(list[..words.len()].iter()), "all of them, the newest first");
    teach(&mut e, "我們", R, oldest);
    assert_eq!(shown(&mut e, "我們", R), *oldest);
    assert_eq!(shown(&mut e, "今天", R), *words.last().unwrap(), "only there");
    // One the engine also learned by itself is tried in any context, as without the file.
    let learner = core::learn::Learner::from_records(vec![Record { context: NEWWORD.into(), reading: syls(R), word: oldest.clone(), weight: 9.0, day: DAY }]);
    let text: String = words.iter().map(|w| format!("{R}\t{w}\n")).collect();
    let list = UserWords::parse(format!("{HEADER}\n{text}").as_bytes()).ok().unwrap();
    let tried = User { words: &list, score: SCORE }.tried(&learner, &syls(R), DAY);
    assert_eq!(tried.len(), DECODE_PER_READING + 1);
    assert!(tried[DECODE_PER_READING].0 == oldest && !tried[DECODE_PER_READING].2);
}

// ---- the prediction row after a pick ----

const ROW: &str = "ㄨㄛˇ-ㄇㄣ˙ 我們 -1.0\nㄇㄣ˙ 們 -2.0\n";

/// 我們 picked from its row, and the row after that, computed inside the call or elsewhere (`set_pred_async`).
fn after_we(e: &mut Engine) -> Output {
    let settled = |e: &mut Engine, o: Output| match e.take_pred_job() {
        Some(job) => e.apply_pred_job(job.run()).unwrap().unwrap(),
        None => o,
    };
    e.set_prediction(true).unwrap();
    type_syls(e, "ㄨㄛˇ");
    let o = e.key(Key::ch(L.key_of_symbol('ㄇ').unwrap(), 0)).unwrap();
    let o = settled(e, o);
    let i = o.candidates.iter().position(|w| w == "我們").expect("the row has it");
    let o = e.pick(i).unwrap().unwrap();
    settled(e, o)
}
fn row(e: &mut Engine) -> Vec<String> {
    e.reset(ResetMode::Discard);
    e.set_left_context("");
    after_we(e).candidates
}
/// What is on the screen after picking each item of that row, without 我們.
fn picked_from_row(e: &mut Engine) -> Vec<String> {
    let mut got = Vec::new();
    for i in 0..row(e).len() {
        row(e);
        got.push(e.pick(i).unwrap().unwrap().preedit.strip_prefix("我們").unwrap().to_string());
    }
    got
}
/// Learned after 我們, the heaviest first.
fn write_learned(d: &Path, words: &[(&str, &str)]) {
    write_learned_after(d, &words.iter().map(|&(r, w)| ("我們", r, w)).collect::<Vec<_>>());
}
fn write_learned_after(d: &Path, words: &[(&str, &str, &str)]) {
    let lines: String = words.iter().enumerate().map(|(i, (before, r, w))| format!("{before}\t{}\t{w}\t{}\t{DAY}\n", r.replace(' ', "-"), 90 - i)).collect();
    fs::write(d.join(core::learn_store::FILE), format!("{}\n{lines}", core::learn_store::HEADER)).unwrap();
}

/// Double Pinyin learns a completion with the characters before it as one word, which the lexicon does not have. What the row lists is what a pick
/// gives, whether the user has the word it ends in or not; one with a character that has not that sound is not listed. Both ways to compute the row.
#[test]
fn what_the_row_lists_is_what_a_pick_gives() {
    let text = format!("{LEX}{ROW}");
    let composed = [("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中"), ("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "月薪中"), ("ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ", "中月心"), ("ㄓㄨㄥ ㄩㄝˋ", "中心"), ("ㄓㄨㄥ", "中")];
    for background in [false, true] {
        let d = dir();
        write_learned(&d, &composed);
        let mut e = tiny(&text, &d);
        e.set_pred_async(background);
        for own in [false, true] {
            if own {
                e.user_word_add(R, W).unwrap();
            }
            assert_eq!(row(&mut e)[..4], ["閱心中", "月薪中", "中月心", "中"], "{background} {own}");
            assert_eq!(picked_from_row(&mut e), row(&mut e), "{background} {own}");
        }
    }
}

/// A removed word is not listed, also when the removal did not get through: what was learned about it goes first.
#[test]
fn a_removed_word_is_not_in_the_row() {
    let d = dir();
    let mut e = tiny(&format!("{LEX}{ROW}"), &d);
    e.user_word_add(R, W).unwrap();
    write_learned(&d, &[(R, W), ("ㄓㄨㄥ", "中")]);
    e.learning_open(&d).unwrap();
    assert_eq!(row(&mut e)[..2], [W, "中"]);
    let blocked = block(&d);
    assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
    assert_eq!(e.user_words_page(0, 9).items.len(), 1, "premise: still in the list");
    assert_eq!(row(&mut e)[0], "中");
    assert!(!row(&mut e).contains(&W.to_string()));
    fs::remove_dir(blocked).unwrap();
    e.user_word_remove(R, W).unwrap();
    assert!(!row(&mut e).contains(&W.to_string()));
}

/// The same as typed in Double Pinyin with the real words and model, for one that the decoder makes of its sounds and one that it does not.
#[test]
fn what_double_pinyin_learned_is_listed() {
    let d = dir();
    let r = real();
    let mut e = Engine::with_lexicon(r.lex.clone(), Layout::Flypy);
    e.set_lm(r.lm.clone(), r.capped.clone());
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.learning_open(&d).unwrap();
    let composed = ["他最近開始", "他的做的事"];
    for (keys, word) in ["tazvjn", "tadezo"].into_iter().zip(composed) {
        e.reset(ResetMode::Discard);
        e.set_left_context("我們");
        let o = keys.chars().map(|c| e.key(Key::ch(c, 0)).unwrap()).last().unwrap();
        let i = (1..o.candidates.len()).max_by_key(|&i| o.candidates[i].chars().count()).unwrap();
        assert_eq!(e.pick(i).unwrap().unwrap().commit, word);
        assert!(e.learner().records().iter().any(|r| r.word == word), "premise: learned as one");
    }
    let mut e = real_engine(&d);
    let listed = row(&mut e);
    assert!(composed.iter().all(|w| listed.iter().any(|x| x == w)), "{listed:?}");
    assert_eq!(picked_from_row(&mut e)[..2], listed[..2]);
    assert_eq!(listed[..2], composed);
}

/// The words of the user are cleared and what was learned stays: they are still listed, and picked they are what the row says. The same when the
/// file cannot be read at all.
#[test]
fn a_cleared_word_that_was_learned_stays_in_the_row() {
    let text = format!("{LEX}{ROW}");
    let d = dir();
    let mut e = tiny(&text, &d);
    e.user_word_add(R, W).unwrap();
    write_learned(&d, &[(R, W), (R, "月薪")]);
    e.learning_open(&d).unwrap();
    for cleared in [false, true] {
        if cleared {
            e.user_words_clear().unwrap();
        }
        assert_eq!(row(&mut e)[..2], [W, "月薪"], "{cleared}");
        assert_eq!(picked_from_row(&mut e), row(&mut e), "{cleared}");
    }
    fs::write(d.join(FILE), "#shanjie-userwords v2\n").unwrap();
    let mut e = tiny_without_check(&text, &d);
    assert_eq!(row(&mut e)[..2], [W, "月薪"]);
}

/// A word of the user picked from the row is fixed as one word, as one of the lexicon is, and so it is learned: one that had to be fixed character
/// by character would teach nothing.
#[test]
fn a_word_of_the_user_picked_from_the_row_is_learned() {
    let weight = |e: &Engine| e.learner().records().iter().find(|r| r.context == "我們" && r.word == W).map(|r| r.weight);
    let d = dir();
    write_learned(&d, &[(R, W)]);
    let mut e = tiny(&format!("{LEX}{ROW}"), &d);
    e.user_word_add(R, W).unwrap();
    assert_eq!(weight(&e), Some(90.0), "premise");
    let i = row(&mut e).iter().position(|w| w == W).expect("the row has it");
    assert_eq!(e.pick(i).unwrap().unwrap().preedit, format!("我們{W}"));
    assert_eq!(e.path_starts(), [0, 2], "one word");
    assert_eq!(e.key(k(KeyKind::Enter)).unwrap().commit, format!("我們{W}"));
    assert_eq!(weight(&e), Some(91.0));
}

/// Where the composition is long the pick freezes its front as well, and Microsoft's scheme sends it: the row still lists what a pick gives.
#[test]
fn the_row_after_a_long_text_lists_only_words_that_can_be_had() {
    let text = format!("{LEX}{ROW}");
    let composed = [("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中"), ("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "月薪中"), ("ㄨㄛˇ ㄓㄨㄥ", "我中"), (R, "月薪")];
    let mut lists = Vec::new();
    for scheme in [0, 1] {
        for n in [3, 26, 27, 28, 29, 56, 57, 58, 59, 60, 70, 120] {
            if scheme == 1 && n > 29 {
                continue;
            }
            let d = dir();
            write_learned(&d, &composed);
            let mut e = tiny(&text, &d);
            e.set_key_scheme(scheme).unwrap();
            let start = |e: &mut Engine| {
                e.reset(ResetMode::Discard);
                e.set_left_context("");
                (0..n).for_each(|i| drop(type_syls(e, ["ㄓㄨㄥ", "ㄨㄛˇ", "ㄩㄝˋ"][i % 3])));
                after_we(e)
            };
            let shown = start(&mut e);
            for (i, w) in shown.candidates.iter().enumerate() {
                start(&mut e);
                let o = e.pick(i).unwrap().unwrap();
                assert_eq!(format!("{}{}", o.commit, o.preedit), format!("{}{w}", shown.preedit), "scheme {scheme}, {n} before");
            }
            lists.push((scheme, n, ["閱心中", "月薪中", "我中"].map(|w| shown.candidates.iter().any(|x| x == w))));
        }
    }
    for (scheme, n, has) in lists {
        assert_eq!(has, [true; 3], "scheme {scheme}, {n} before");
    }
}

fn tiny_without_check(text: &str, d: &Path) -> Engine {
    let lex = Arc::new(Lexicon::parse(text).unwrap());
    let capped = Arc::new(CappedLexicon::new(lex.clone(), "", &no_model(), None).unwrap());
    let mut e = Engine::with_lexicon(lex, L);
    e.set_lm(no_model(), capped);
    e.set_today(Some(DAY));
    e.learning_open(d).unwrap();
    assert!(e.user_words_open(d).is_some());
    e
}

// ---- what is kept from one key to the next ----

fn state(e: &Engine, o: &Output) -> (String, Vec<String>, Option<u64>) {
    (o.preedit.clone(), o.candidates.clone(), e.total_score().map(f64::to_bits))
}

/// Words come and go in the middle of a composition. From the next key on everything is as if it had been typed after that.
#[test]
fn cached_decode_equals_a_fresh_one() {
    let sentence = "ㄨㄛˇ ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ ㄨㄛˇ ㄓㄨㄥ";
    let keys = keys_of(sentence);
    type Change = fn(&mut Engine, &Path);
    let changes: [(&str, Change); 5] = [
        ("added", |e, _| assert!(e.user_word_add(R, W).is_ok())),
        ("removed", |e, _| assert!(e.user_word_remove(R, W).is_ok())),
        ("edited outside and read again", |e, d| {
            fs::write(d.join(FILE), format!("{HEADER}\nㄓㄨㄥ ㄩㄝˋ\t中閱\n")).unwrap();
            assert!(e.user_word_add(R, "閱薪").is_ok());
        }),
        ("removal failed", |e, d| {
            let blocked = block(d);
            assert_eq!(e.user_word_remove(R, "閱薪"), Err(Refused::Failed));
            fs::remove_dir(blocked).unwrap();
        }),
        ("cleared", |e, _| assert!(e.user_words_clear().is_ok())),
    ];
    for at in [3, 8, 13, 20] {
        let d = dir();
        let mut e = tiny(LEX, &d);
        for (what, change) in changes {
            e.reset(ResetMode::Discard);
            e.set_left_context("我們");
            for &key in &keys[..at] {
                e.key(key).unwrap();
            }
            change(&mut e, &d);
            // Another engine, which typed nothing before. The mark of the failed removal is not in the file.
            let mut fresh = tiny(LEX, &d);
            if what == "removal failed" {
                let blocked = block(&d);
                assert!(fresh.user_word_remove(R, "閱薪").is_err());
                fs::remove_dir(blocked).unwrap();
            }
            fresh.set_left_context("我們");
            for &key in &keys[..at] {
                fresh.key(key).unwrap();
            }
            for (i, &key) in keys.iter().enumerate().skip(at) {
                let (a, b) = (e.key(key).unwrap(), fresh.key(key).unwrap());
                if key.kind == KeyKind::Space || matches!(key.ch, '3' | '4') {
                    assert!(state(&e, &a) == state(&fresh, &b), "{what}, changed at key {at}, key {i}: {} and {}", a.preedit, b.preedit);
                }
            }
        }
    }
}

// ---- fixed words ----

#[test]
fn a_fixed_user_word_stays_fixed() {
    let mut e = with_word(&dir());
    e.user_word_add(R, "閱薪").unwrap();
    assert_eq!(shown(&mut e, "", R), "閱薪");
    assert_eq!(pick(&mut e, W).preedit, W);
    // Typing on, moving about and deleting behind it.
    assert_eq!(type_syls(&mut e, "ㄓㄨㄥ ㄨㄛˇ").preedit, "閱心中我");
    e.key(k(KeyKind::Backspace)).unwrap();
    assert_eq!(e.key(k(KeyKind::End)).unwrap().preedit, "閱心中");
    // Freezing the text outside a pick keeps it too.
    assert_eq!(pick(&mut e, "中").preedit, "閱心中");
    assert_eq!(e.key(k(KeyKind::Enter)).unwrap().commit, "閱心中");
}

/// Also shown only, then frozen by a pick somewhere else.
#[test]
fn a_shown_user_word_is_frozen_by_a_pick_outside() {
    let mut e = with_word(&dir());
    let text = format!("{R} ㄓㄨㄥ");
    assert_eq!(shown(&mut e, "", &text), "閱心中");
    pick(&mut e, "中");
    e.user_word_add(R, "閱薪").unwrap();
    assert_eq!(type_syls(&mut e, "ㄨㄛˇ").preedit, "閱心中我", "not the newer word");
}

/// The word stands picked in the composition while the settings take it away, or try to.
#[test]
fn removing_a_fixed_word_is_no_internal_error() {
    for how in ["removed", "cleared", "not finished"] {
        let d = dir();
        let mut e = with_word(&d);
        teach(&mut e, "我們", R, "月薪");
        shown(&mut e, "我們", R);
        assert_eq!(pick(&mut e, W).preedit, W);
        match how {
            "removed" => e.user_word_remove(R, W).unwrap(),
            "cleared" => e.user_words_clear().unwrap(),
            _ => {
                block(&d);
                assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
            }
        }
        assert_eq!(type_syls(&mut e, "ㄓㄨㄥ").preedit, "月薪中", "{how}");
        assert_eq!(e.key(k(KeyKind::Enter)).unwrap().commit, "月薪中", "{how}");
        assert!(e.learner().records().iter().all(|r| r.word != W), "{how}");
    }
}

#[test]
fn the_head_freeze_keeps_a_user_word() {
    let r = real();
    let d = dir();
    let mut e = Engine::with_lexicon(r.lex.clone(), L);
    e.set_lm(r.lm.clone(), r.capped.clone());
    let mut e = open(e, &d);
    e.user_word_add(R, W).unwrap();
    // Past 61 characters the front stops being decoded; nothing there may change any more.
    let mut o = type_syls(&mut e, &format!("ㄨㄛˇ ㄉㄜ˙ {R}"));
    let head = o.preedit.clone();
    assert!(head.ends_with(W), "{head}");
    for _ in 0..11 {
        o = type_syls(&mut e, "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ");
        assert!(o.preedit.starts_with(&head), "{}", o.preedit);
    }
    // A newer word of the reading would show in a part that is still decoded.
    e.user_word_add(R, "閱薪").unwrap();
    let o = type_syls(&mut e, R);
    assert!(o.preedit.starts_with(&head) && o.preedit.ends_with("閱薪"), "{}", o.preedit);
    // Its place is frozen as a word: taking the word away frees it.
    e.user_word_remove(R, W).unwrap();
    assert!(!type_syls(&mut e, "ㄓㄨㄥ").preedit.contains(W));
}

// ---- the correction ----

/// The real words, model and small model.
fn correcting(d: &Path) -> Engine {
    let r = real();
    let mut e = Engine::with_lexicon(r.lex.clone(), L);
    e.set_lm(r.lm.clone(), r.capped.clone());
    e.load_tinylm(&root().join("data/lm/tinylm.sjtl")).unwrap();
    e.set_rerank(true).unwrap();
    open(e, d)
}
/// (before, reading) of public development rows.
fn some_rows(n: usize) -> Vec<(String, String)> {
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    rows.into_iter().filter_map(|r| Some((r.ctx, r.reading?))).filter(|r| r.1.iter().all(|s| !s.starts_with('_'))).map(|r| (r.0, r.1.join(" "))).take(n).collect()
}
/// Whether `text` has `word` from its character `at` on.
fn stands(text: &str, at: usize, word: &str) -> bool {
    text.chars().skip(at).take(word.chars().count()).eq(word.chars())
}

const OTHER: (&str, &str) = ("ㄇㄥˋ ㄧ", "夢依");
const COMPANY: (&str, &str) = ("ㄍㄨㄥ ㄙ", "公司");

/// What `typed` shows and what the small model may make of it, here and on another thread. `own`, words of the user by their places in the text,
/// stay where they are shown: in every candidate of the stretch they are in, and in the text that is corrected.
struct Corrected {
    /// Of `own`, those that are shown in a stretch that has candidates.
    words: usize,
    /// The candidates of every stretch.
    candidates: Vec<usize>,
    changed: bool,
}
fn corrected(e: &mut Engine, own: &[(usize, &str)], typed: impl Fn(&mut Engine) -> String) -> Corrected {
    let n_gram = typed(e);
    let own: Vec<_> = own.iter().filter(|&&(i, w)| stands(&n_gram, i, w)).collect();
    let mut done = Corrected { words: 0, candidates: Vec::new(), changed: false };
    let Some(job) = e.take_rerank_job() else { return done };
    let candidates = job.candidates();
    let mut from = 0;
    for stretch in &candidates {
        while !stands(&n_gram, from, &stretch[0]) {
            from += 1;
        }
        let to = from + stretch[0].chars().count();
        for &&(i, w) in own.iter().filter(|o| (from..to).contains(&o.0)) {
            assert!(stretch.iter().all(|text| stands(text, i - from, w)), "{w} in {n_gram}: {stretch:?}");
            done.words += 1;
        }
        from = to;
        done.candidates.push(stretch.len());
    }
    let after = e.apply_rerank(job.run()).unwrap().map(|o| o.preedit);
    if let Some(text) = &after {
        done.changed = true;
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
    done
}

/// `texts` of every row (its number of syllables, its reading), with `added` in the list: the candidates of every stretch, the texts that were
/// changed, and the words that were at stake.
type Texts<'a> = &'a dyn Fn(usize, &str) -> Vec<(String, Vec<(usize, &'static str)>)>;
fn corrected_rows(profile: Profile, added: &[(&str, &str)], rows: usize, texts: Texts) -> (Vec<usize>, usize, usize) {
    let mut e = correcting(&dir());
    e.set_profile(profile).unwrap();
    for (reading, word) in added {
        e.user_word_add(reading, word).unwrap();
    }
    let (mut candidates, mut changed, mut words) = (Vec::new(), 0, 0);
    for (before, row) in some_rows(rows) {
        for (text, own) in texts(syls(&row).len(), &row) {
            let c = corrected(&mut e, &own, |e| shown(e, &before, &text));
            candidates.extend(c.candidates);
            changed += usize::from(c.changed);
            words += c.words;
        }
    }
    (candidates, changed, words)
}

/// Text beside the words of the user is corrected and the words are not: none of the candidates is without one of them at its place.
#[test]
fn the_correction_keeps_the_words_of_the_user() {
    for (profile, rows, at_least) in [(Profile::Chat, 40, (50, 5, 80)), (Profile::Formal, 12, (15, 1, 20))] {
        // One the lexicon lacks, another one, and one it has below the score, two of them together in some of the texts.
        let (candidates, changed, words) = corrected_rows(profile, &[(R, W), OTHER, COMPANY], rows, &|n, row| {
            vec![
                (format!("{R} {row}"), vec![(0, W)]),
                (format!("{row} {}", OTHER.0), vec![(n, OTHER.1)]),
                (format!("{} {row} {R}", COMPANY.0), vec![(0, COMPANY.1), (n + 2, W)]),
            ]
        });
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
            let c = corrected(&mut e, &[(at, word)], |e| shown(e, "", &text));
            assert_eq!((c.words, c.candidates), (1, vec![TOPK]), "{text}");
        }
    }
}

/// A mark ends a stretch, and so does a character that was picked by hand. The word behind it is in another stretch than the first, one that does
/// not start where the text does.
#[test]
fn the_correction_keeps_the_words_of_the_user_in_every_stretch() {
    let (candidates, _, words) = corrected_rows(Profile::Chat, &[(R, W)], 8, &|n, row| vec![(format!("{row} ， {R} {row}"), vec![(n + 1, W)])]);
    assert!(words > 4, "premise: {candidates:?}, {words}");
    let mut e = correcting(&dir());
    e.user_word_add(R, W).unwrap();
    let mut words = 0;
    for (before, row) in some_rows(8) {
        let c = corrected(&mut e, &[(1, W)], |e| {
            assert_ne!(shown(e, &before, "ㄊㄚ"), "她");
            assert_eq!(pick(e, "她").preedit, "她");
            type_syls(e, &format!("{R} {row}")).preedit
        });
        words += c.words;
    }
    assert!(words > 4, "premise: {words}");
}

/// The same characters at another place are not the word that was there. With one candidate left there is nothing to correct.
#[test]
fn the_correction_keeps_a_word_of_the_user_where_it_is() {
    let mut e = correcting(&dir());
    let (syl, word) = ("ㄒㄧㄣ", "欣新");
    e.user_word_add(&format!("{syl} {syl}"), word).unwrap();
    let text = shown(&mut e, "", &[syl; 3].join(" "));
    let at = if text.starts_with(word) { 0 } else { 1 };
    assert!(text.contains(word), "{text}");
    let texts = e.take_rerank_job().expect("a job").candidates().concat();
    assert!(texts.len() > 1 && texts.iter().all(|t| stands(t, at, word)), "{texts:?}");
    shown(&mut e, "", &[syl; 2].join(" "));
    assert!(e.take_rerank_job().is_none());
    assert_eq!((e.guard_skips(), e.fuzzy_skips()), (0, 0), "not because it was kept out");
}

/// What a pick taught is kept as before: the whole stretch stays out, in the context it was picked in.
#[test]
fn a_taught_word_of_the_user_keeps_the_correction_out() {
    for (word, other) in [(W, "月薪"), ("月薪", W)] {
        let mut e = correcting(&dir());
        e.user_word_add(R, "月薪").unwrap();
        e.user_word_add(R, W).unwrap();
        teach(&mut e, "今天", R, other);
        teach(&mut e, "今天", R, word);
        let sentence = format!("{R} ㄏㄣˇ ㄏㄠˇ");
        assert!(shown(&mut e, "今天", &sentence).starts_with(word));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_none()), (1, true), "{word}");
        assert!(shown(&mut e, "我們", &sentence).starts_with(W));
        assert_eq!(e.guard_skips(), 0, "{word}");
        // Wherever it stands in the stretch.
        assert_eq!(shown(&mut e, "", &format!("ㄐㄧㄣ ㄊㄧㄢ {sentence}")), format!("今天{word}很好"));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_none()), (1, true), "{word}");
    }
}

/// What the engine learned by itself is no pick: the text beside the word is corrected as ever, also when the record lifts the word.
#[test]
fn a_word_of_the_user_that_was_learned_too_is_corrected_around() {
    for weight in [0.4, 2.0, 9.0] {
        let d = dir();
        fs::write(d.join(core::learn_store::FILE), format!("{}\n#\tㄩㄝˋ-ㄒㄧㄣ\t{W}\t{weight}\t{DAY}\n", core::learn_store::HEADER)).unwrap();
        let mut e = correcting(&d);
        e.user_word_add(R, W).unwrap();
        assert!(shown(&mut e, "今天", &format!("{R} ㄊㄚ ㄏㄣˇ ㄏㄠˇ")).starts_with(W));
        assert_eq!((e.guard_skips(), e.take_rerank_job().is_some()), (0, true), "{weight}");
    }
}

/// The path that starts with a character learned at the start of a sentence is put among the candidates only when it keeps the words too.
#[test]
fn a_learned_first_character_does_not_take_a_word_of_the_user_apart() {
    let d = dir();
    let (ur, uw) = ("ㄩㄝˋ ㄌㄧㄡˋ", "閱六");
    fs::write(d.join(core::learn_store::FILE), format!("{}\n^>ㄌㄧㄡˋ\tㄩㄝˋ\t越\t9\t{DAY}\n^>ㄩㄝˋ\tㄊㄚ\t她\t9\t{DAY}\n", core::learn_store::HEADER)).unwrap();
    let mut e = correcting(&d);
    let candidates = |e: &mut Engine, text: &str| {
        shown(e, "", text);
        e.take_rerank_job().expect("a job").candidates().concat()
    };
    let (inside, before) = (format!("{ur} ㄊㄚ ㄏㄣˇ ㄏㄠˇ"), format!("ㄊㄚ {ur} ㄊㄚ ㄏㄣˇ ㄏㄠˇ"));
    let starts = |texts: &[String], c: char| texts.iter().any(|t| t.starts_with(c));
    let c_in = candidates(&mut e, &inside);
    let c_bf = candidates(&mut e, &before);
    assert!(starts(&c_in, '越') && starts(&c_bf, '她'), "premise: in={c_in:?} bf={c_bf:?}");
    e.user_word_add(ur, uw).unwrap();
    let texts = candidates(&mut e, &inside);
    assert!(texts.iter().all(|t| stands(t, 0, uw)), "{texts:?}");
    assert_eq!((e.sinit_stats().stretches, e.sinit_stats().missing), (1, 1));
    let texts = candidates(&mut e, &before);
    assert!(texts.iter().all(|t| stands(t, 1, uw)) && starts(&texts, '她'), "{texts:?}");
}

/// A correction that was on its way when the list changed is not applied, whatever the change was.
#[test]
fn a_correction_from_before_the_list_changed_is_dropped() {
    let d = dir();
    let mut e = correcting(&d);
    e.user_word_add(R, W).unwrap();
    // A row that the correction changes.
    let start = |e: &mut Engine| {
        some_rows(40).into_iter().map(|(before, row)| (before, format!("{R} {row}"))).find(|(before, text)| {
            let n_gram = shown(e, before, text);
            let done = e.take_rerank_job().and_then(|j| e.apply_rerank(j.run()).unwrap());
            done.is_some_and(|o| o.preedit != n_gram && o.preedit.starts_with(W))
        })
    };
    let (before, text) = start(&mut e).expect("a row that is corrected");
    // The window at the first word, and closed again.
    let window = |e: &mut Engine, forget: bool| {
        e.key(k(KeyKind::Home)).unwrap();
        let mut o = e.key(k(KeyKind::Space)).unwrap();
        while o.candidates[o.selected.unwrap()] != W {
            o = e.key(k(KeyKind::Right)).unwrap();
        }
        if forget {
            e.key(FORGET).unwrap();
        }
        e.key(k(KeyKind::Esc)).unwrap();
    };
    shown(&mut e, &before, &text);
    let result = e.take_rerank_job().unwrap().run();
    window(&mut e, false);
    assert!(e.apply_rerank(result).unwrap().is_some(), "premise: the keys alone drop nothing");
    type Change<'a> = &'a dyn Fn(&mut Engine, &Path);
    let changes: [(&str, Change); 7] = [
        ("removed with keys", &|e, _| window(e, true)),
        ("removed", &|e, _| e.user_word_remove(R, W).unwrap()),
        ("its removal failed", &|e, d| {
            let blocked = block(d);
            assert_eq!(e.user_word_remove(R, W), Err(Refused::Failed));
            fs::remove_dir(blocked).unwrap();
        }),
        ("cleared", &|e, _| e.user_words_clear().unwrap()),
        ("hidden", &|e, _| e.set_learning_read(false)),
        ("another one added", &|e, _| {
            e.user_word_add(R, "約信").unwrap();
        }),
        ("the file opened again", &|e, d| assert_eq!(e.user_words_open(d), None)),
    ];
    for (what, change) in changes {
        let n_gram = shown(&mut e, &before, &text);
        assert!(n_gram.starts_with(W), "{what}");
        let result = e.take_rerank_job().unwrap().run();
        change(&mut e, &d);
        assert!(e.apply_rerank(result).unwrap().is_none(), "{what}");
        assert!(e.take_rerank_job().is_none_or(|j| j.candidates().iter().flatten().all(|t| !t.contains(W))), "{what}");
        e.set_learning_read(true);
        e.user_words_clear().unwrap();
        e.user_word_add(R, W).unwrap();
    }
}

// ---- hidden, removed, cleared ----

#[test]
fn reading_off_hides_user_words() {
    let mut e = with_word(&dir());
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ ㄨㄛˇ ㄩㄝˋ", "閱心中我月").unwrap();
    let before = tiny(LEX, &dir()).max_window_len();
    shown(&mut e, "我們", R);
    pick(&mut e, W);
    e.set_learning_read(false);
    assert_eq!(type_syls(&mut e, "ㄓㄨㄥ").preedit, "月薪中", "a fixed word goes too");
    shown(&mut e, "我們", R);
    assert!(!listed(&mut e).contains(&W.to_string()));
    assert_eq!(e.max_window_len(), before);
    e.set_learning_read(true);
    assert_eq!(shown(&mut e, "我們", R), W);
}

/// Every place a word can come from, for one that was removed and for one whose removal did not finish.
#[test]
fn a_removed_word_is_nowhere() {
    let text = format!("{LEX}ㄨㄛˇ-ㄇㄣ˙ 我們 -1.0\nㄇㄣ˙ 們 -2.0\n");
    for finished in [true, false] {
        let d = dir();
        let mut e = tiny(&text, &d);
        e.user_word_add(R, W).unwrap();
        teach(&mut e, "我們", R, "月薪");
        teach(&mut e, "我們", R, W);
        teach(&mut e, "", R, W);
        assert_eq!(shown(&mut e, "我們", R), W);
        let blocked = (!finished).then(|| block(&d));
        assert_eq!(e.user_word_remove(R, W), if finished { Ok(()) } else { Err(Refused::Failed) });
        assert!(e.learner().records().iter().all(|r| r.word != W));
        for before in ["", "我們", "今天"] {
            assert_ne!(shown(&mut e, before, R), W, "decoded");
            assert!(!listed(&mut e).contains(&W.to_string()), "listed");
            assert!(!shown(&mut e, before, &format!("ㄨㄛˇ {R} ㄓㄨㄥ")).contains(W), "in a sentence");
        }
        e.reset(ResetMode::Discard);
        e.set_prediction(true).unwrap();
        e.set_left_context("");
        type_syls(&mut e, "ㄨㄛˇ");
        let o = e.key(Key::ch(L.key_of_symbol('ㄇ').unwrap(), 0)).unwrap();
        let i = o.candidates.iter().position(|w| w == "我們").unwrap();
        assert!(!e.pick(i).unwrap().unwrap().candidates.iter().any(|w| w == W), "in the row");
        if let Some(b) = blocked {
            // Taken back, it is all there again, except for what was learned.
            fs::remove_dir(b).unwrap();
            e.user_word_add(R, W).unwrap();
            assert_eq!(shown(&mut e, "今天", R), W);
        }
    }
}

/// From the window: picked, then taken away in the settings, then sent.
#[test]
fn picking_then_removing_teaches_nothing() {
    for clear in [false, true] {
        let d = dir();
        let mut e = with_word(&d);
        e.user_word_add(R, "閱薪").unwrap();
        shown(&mut e, "我們", R);
        pick(&mut e, W);
        if clear { e.user_words_clear().unwrap() } else { e.user_word_remove(R, W).unwrap() }
        assert_eq!(e.key(k(KeyKind::Enter)).unwrap().commit, W, "what was on the screen");
        assert!(e.learner().is_empty(), "{clear}");
        assert!(!d.join(core::learn_store::FILE).exists() || !fs::read_to_string(d.join(core::learn_store::FILE)).unwrap().contains(W));
    }
}

/// The window, or the row, was open and still shows the word after the settings removed it.
#[test]
fn a_window_from_before_brings_nothing_back() {
    let d = dir();
    let mut e = with_word(&d);
    e.user_word_add(R, "閱薪").unwrap();
    shown(&mut e, "我們", R);
    let o = e.key(k(KeyKind::Space)).unwrap();
    let i = o.candidates.iter().position(|w| w == W).unwrap();
    e.user_word_remove(R, W).unwrap();
    let o = e.pick(i).unwrap().unwrap();
    assert_eq!(o.preedit, "閱薪", "it is not a word any more");
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(e.learner().records().iter().all(|r| r.word != W));

    let text = format!("{LEX}ㄨㄛˇ-ㄇㄣ˙ 我們 -1.0\nㄇㄣ˙ 們 -2.0\n");
    let mut e = tiny(&text, &dir());
    e.user_word_add(R, W).unwrap();
    teach(&mut e, "我們", R, "月薪");
    teach(&mut e, "我們", R, W);
    e.set_prediction(true).unwrap();
    e.set_left_context("");
    type_syls(&mut e, "ㄨㄛˇ");
    let o = e.key(Key::ch(L.key_of_symbol('ㄇ').unwrap(), 0)).unwrap();
    let o = e.pick(o.candidates.iter().position(|w| w == "我們").unwrap()).unwrap().unwrap();
    let i = o.candidates.iter().position(|w| w == W).unwrap();
    e.user_word_remove(R, W).unwrap();
    e.pick(i).unwrap();
    e.key(k(KeyKind::Enter)).unwrap();
    assert!(e.learner().records().iter().all(|r| r.word != W));
}

// ---- the window ----

#[test]
fn window_lists_user_words_first_and_once() {
    let text = format!("{LEX}ㄒㄧㄣ-ㄓㄨㄥ 心中 -3.0\nㄒㄧㄣ-ㄓㄨㄥ 薪中 -6.0\nㄩㄝˋ-ㄒㄧㄣ-ㄓㄨㄥ 月薪中 -9.0\n");
    let mut e = tiny(&text, &dir());
    e.user_word_add(R, W).unwrap();
    e.user_word_add("ㄒㄧㄣ ㄓㄨㄥ", "薪中").unwrap();
    e.user_word_add("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中").unwrap();
    shown(&mut e, "", "ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ");
    assert_eq!(listed(&mut e), ["閱心中", "月薪中", "薪中", "心中", "中"], "longest first, then the user's");
    // ⌘⌫ reaches it there.
    let o = e.key(k(KeyKind::Space)).unwrap();
    assert_eq!(o.candidates[o.selected.unwrap()], "閱心中");
    let o = e.key(FORGET).unwrap();
    assert!(!o.candidates.contains(&"閱心中".to_string()));
    assert_eq!(e.user_words_page(0, 9).total, 2);
}

/// A spelling the table moves behind another one stays in front when the user added it.
#[test]
fn the_variant_order_does_not_move_a_user_word() {
    let v = VariantOrder::parse("ㄩㄝˋ-ㄒㄧㄣ\t閱心\t月薪\tx\n").unwrap();
    let lex = Lexicon::parse_layers(&format!("{LEX}ㄩㄝˋ-ㄒㄧㄣ 閱心 -5.0\n"), &[("", OverlayLayer::Overlay)], Some(&v)).unwrap();
    let mut e = on(Arc::new(lex), &dir());
    shown(&mut e, "", R);
    let list = listed(&mut e);
    assert_eq!(list[..2], ["月薪", W], "premise: moved");
    e.user_word_add(R, W).unwrap();
    for row in [false, true] {
        e.set_prediction(row).unwrap();
        assert_eq!(shown(&mut e, "", R), W);
        assert_eq!(listed(&mut e)[..2], [W, "月薪"]);
    }
}

/// `LEX` with words that go on from `R`, and one more that is `R`.
fn with_a_row() -> String {
    format!("{LEX}ㄓㄨㄥ 鐘 -4.0\nㄩㄝˋ-ㄒㄧㄣ 月心 -5.6\nㄩㄝˋ-ㄒㄧㄣ-ㄓㄨㄥ 月薪中 -5.0\nㄒㄧㄣ-ㄓㄨㄥ 心中 -3.0\nㄒㄧㄣ-ㄒㄧㄣ 心心 -5.0\n")
}
/// The row of `reading` as it stands while typing, then the whole window over it, which is open at the end.
fn row_and_window(e: &mut Engine, reading: &str) -> (Vec<String>, Vec<String>) {
    e.set_prediction(true).unwrap();
    e.reset(ResetMode::Discard);
    e.set_left_context("");
    let row = type_syls(e, reading).candidates;
    let window = listed(e);
    e.reset(ResetMode::Discard);
    type_syls(e, reading);
    e.key(k(KeyKind::Down)).unwrap();
    (row, window)
}

/// The window opens with the items of the prediction row, which does not list the words of the user: they go among those items, longer ones first and
/// each before the first item that starts no earlier.
#[test]
fn over_a_row_the_window_has_the_words_of_the_user_on_top() {
    let mut e = tiny(&with_a_row(), &dir());
    let three = "ㄓㄨㄥ ㄩㄝˋ ㄒㄧㄣ";
    for (r, w) in [(R, W), (R, "閱薪"), (three, "鐘月心")] {
        e.user_word_add(r, w).unwrap();
    }
    let (row, window) = row_and_window(&mut e, R);
    assert_eq!(row, ["月薪中", "月薪", "月心", "心中", "心", "心心"], "what is on the screen while typing has none of them");
    assert_eq!(window, ["閱薪", W, "月薪中", "月薪", "月心", "心中", "心", "心心", "薪"]);
    let (row, window) = row_and_window(&mut e, three);
    assert_eq!(row, ["月薪中", "月薪", "心中", "薪", "心心"]);
    assert_eq!(window, ["鐘月心", "閱薪", W, "月薪中", "月薪", "心中", "薪", "心心", "月心", "心"]);
    // A syllable that is not finished has no words: the row alone, as ever.
    let (row, window) = row_and_window(&mut e, R);
    assert_eq!(window.len(), row.len() + 3);
    e.reset(ResetMode::Discard);
    type_syls(&mut e, R);
    let row = e.key(Key::ch(L.key_of_symbol('ㄓ').unwrap(), 0)).unwrap().candidates;
    let window = e.key(k(KeyKind::Down)).unwrap();
    assert_eq!((window.candidates.len(), &window.candidates), (window.total as usize, &row));
    assert!(row.contains(&"月薪中".to_string()) && row.iter().all(|x| x != W && x != "閱薪"), "{row:?}");
}

/// With the real words, where the row can fill the first page.
#[test]
fn over_a_row_a_word_of_the_user_is_on_the_first_page() {
    let mut full = 0;
    for (r, w) in [(R, W), ("ㄓㄨㄥ ㄍㄨㄛˊ", "忠國"), ("ㄕˋ ㄐㄧㄝˋ", "士介"), ("ㄨㄤˊ ㄒㄧㄠˇ ㄇㄧㄥˊ", "王曉茗"), ("ㄍㄨㄥ ㄙ", "宮司")] {
        for (scheme, vertical, space) in [(0, false, false), (0, true, false), (0, false, true), (2, false, false), (2, true, false)] {
            for before in ["", "ㄐㄧㄣ ㄊㄧㄢ "] {
                let what = format!("{w}, {scheme}, {vertical}, {space}, {before}");
                let mut e = real_engine(&dir());
                e.set_prediction(true).unwrap();
                e.set_key_scheme(scheme).unwrap();
                e.set_candidate_vertical(vertical).unwrap();
                e.user_word_add(r, w).unwrap();
                let typed = type_syls(&mut e, &format!("{before}{r}"));
                let row = typed.candidates;
                assert!(!row.is_empty() && !row.contains(&w.to_string()), "{what}: {row:?}");
                full += usize::from(row.len() == PAGE_SIZE);
                let o = e.key(k(if space { KeyKind::Space } else { KeyKind::Down })).unwrap();
                assert_eq!((o.candidates[0].as_str(), o.selected), (w, Some(0)), "{what}");
                assert_eq!(o.candidates[1..], row[..o.candidates.len() - 1], "{what}: and the row behind it");
                let o = e.key(Key::ch('1', 0)).unwrap();
                assert!(o.preedit.ends_with(w), "{what}: {}", o.preedit);
                e.key(k(KeyKind::Enter)).unwrap();
                let taught = e.learner().records().iter().any(|x| x.word == w);
                assert!(taught || typed.preedit.ends_with(w), "{what}: a pick like any other");
            }
        }
    }
    assert!(full > 20, "{full}");
    // The second habit opens on the syllable at the cursor and without the row.
    let mut e = real_engine(&dir());
    e.set_prediction(true).unwrap();
    e.set_key_scheme(1).unwrap();
    e.user_word_add("ㄓㄨㄥ ㄍㄨㄛˊ", "忠國").unwrap();
    type_syls(&mut e, "ㄓㄨㄥ ㄍㄨㄛˊ");
    e.key(k(KeyKind::Home)).unwrap();
    let o = e.key(k(KeyKind::Down)).unwrap();
    assert_eq!(o.candidates[..2], ["中國", "忠國"], "what is shown, then the user's");
}

/// What was picked here before comes first, then the words of the user.
#[test]
fn over_a_row_what_was_learned_stays_first() {
    let mut e = tiny(&with_a_row(), &dir());
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱薪").unwrap();
    teach(&mut e, "", R, "月心");
    teach(&mut e, "", R, W);
    let (row, window) = row_and_window(&mut e, R);
    assert_eq!(row[..2], ["月心", "月薪中"]);
    assert_eq!(window[..4], ["月心", "閱薪", W, "月薪中"]);
    // Also when it is itself one of them, and not the newest.
    let d = dir();
    write_learned(&d, &[(R, "月薪"), (R, "月心")]);
    let mut e = tiny(&with_a_row(), &d);
    e.user_word_add(R, "月心").unwrap();
    e.user_word_add(R, "閱薪").unwrap();
    e.set_prediction(true).unwrap();
    e.set_left_context("我們");
    let o = type_syls(&mut e, R);
    assert_eq!((o.preedit.as_str(), o.candidates[0].as_str()), ("月薪", "月心"), "premise: learned, and not what is shown");
    let window = listed(&mut e);
    assert_eq!(window[..2], ["月心", "閱薪"]);
    assert_eq!(window.iter().filter(|w| *w == "月心").count(), 1);
}

/// The same text can also be how a syllable goes on: there is one item, and it is the word for what was typed.
#[test]
fn over_a_row_a_word_is_listed_once() {
    let twice = "ㄒㄧㄣ ㄒㄧㄣ";
    let mut e = tiny(&with_a_row().replace("心心 -5.0", "心心 -9.0"), &dir());
    let (row, _) = row_and_window(&mut e, twice);
    assert!(row.contains(&"心心".to_string()), "premise: {row:?}");
    e.user_word_add(twice, "心心").unwrap();
    let (_, window) = row_and_window(&mut e, twice);
    assert_eq!(window.iter().filter(|w| *w == "心心").count(), 1, "{window:?}");
    assert_eq!(window[0], "心心");
    assert_eq!(e.key(Key::ch('1', 0)).unwrap().preedit, "心心");
}

/// ⌘⌫ makes the window again.
#[test]
fn over_a_row_forgetting_keeps_the_other_words_on_top() {
    let mut e = tiny(&with_a_row(), &dir());
    e.user_word_add(R, W).unwrap();
    e.user_word_add(R, "閱薪").unwrap();
    row_and_window(&mut e, R);
    e.key(k(KeyKind::Right)).unwrap();
    let o = e.key(k(KeyKind::Right)).unwrap();
    assert_eq!(o.candidates[o.selected.unwrap()], "月薪中");
    let o = e.key(FORGET).unwrap();
    assert_eq!(o.candidates[..3], ["閱薪", W, "月薪"], "the item of the row went");
    let o = e.key(FORGET).unwrap();
    assert_eq!((o.preedit.as_str(), &o.candidates[..2]), (W, &[W.to_string(), "月薪中".to_string()][..]));
    let o = e.key(FORGET).unwrap();
    assert_eq!(o.preedit, "月薪");
    assert!(!o.candidates.iter().any(|w| w == W || w == "閱薪") && e.user_words_page(0, 9).total == 0, "{:?}", o.candidates);
}

/// The items that belong to the end of the window stay there: the case of a short English word, and the digits a syllable was typed with.
#[test]
fn over_a_row_the_last_items_stay_last() {
    for (r, w, tail) in [("ㄨㄛˇ ㄇㄛ", "我摸", &["ai", "AI"][..]), ("ㄨㄛˇ ㄓㄢˋ", "我站", &["504"][..])] {
        let mut e = real_engine(&dir());
        e.set_prediction(true).unwrap();
        e.set_english(true).unwrap();
        e.set_digit_table(Some(load_digit_table(&real().lex, &root().join("data/lexicon")).unwrap()));
        let without = {
            type_syls(&mut e, r);
            listed(&mut e)
        };
        e.user_word_add(r, w).unwrap();
        e.reset(ResetMode::Discard);
        type_syls(&mut e, r);
        let with = listed(&mut e);
        assert_eq!((with[0].as_str(), &with[1..]), (w, &without[..]), "{w}");
        assert!(with[with.len() - tail.len()..] == *tail, "{w}: {:?}", with.last());
        e.reset(ResetMode::Discard);
        type_syls(&mut e, r);
        e.key(k(KeyKind::Down)).unwrap();
        let mut o = e.key(FORGET).unwrap();
        assert_eq!(o.total as usize, without.len(), "{w}: made again");
        for _ in 1..o.total {
            o = e.key(k(KeyKind::Right)).unwrap();
        }
        assert!(o.candidates.ends_with(&tail.iter().map(|t| t.to_string()).collect::<Vec<_>>()), "{w}: {:?}", o.candidates);
    }
}

#[test]
fn without_a_model_user_words_are_candidates() {
    let d = dir();
    let e = Engine::with_lexicon(Arc::new(Lexicon::parse(LEX).unwrap()), L);
    let mut e = open(e, &d);
    e.user_word_add(R, W).unwrap();
    shown(&mut e, "", R);
    assert_eq!(listed(&mut e)[0], W);
    assert_eq!(pick(&mut e, W).preedit, W);
    assert_eq!(type_syls(&mut e, "ㄓㄨㄥ").preedit, "閱心中");
}

/// Hanyu Pinyin reads user words and respects `set_learning_read(false)`.
#[test]
fn pinyin_is_unchanged() {
    let run = |add: bool, read: bool| {
        let d = dir();
        let mut e = open(Engine::with_lexicon(real().lex.clone(), Layout::Pinyin), &d);
        e.set_lm(real().lm.clone(), real().capped.clone());
        if add {
            e.user_word_add(R, W).unwrap();
        }
        e.set_learning_read(read);
        "woyuexinhenhao".chars().map(|c| e.key(Key::ch(c, 0)).unwrap()).collect::<Vec<_>>()
    };
    let plain = run(false, true);
    let with_user = run(true, true);
    let hidden = run(true, false);
    assert!(with_user != plain, "Pinyin must surface user words when learning_read is on");
    assert!(with_user.last().unwrap().candidates.iter().any(|c| c.contains(W)), "expected {W} in Pinyin candidates");
    assert!(hidden == plain, "Pinyin must hide user words when learning_read is off");
}

/// A new word the engine learned is hidden by the main rows of the lexicon only, with words of the user or without: a colloquial row of the same
/// text changes nothing.
#[test]
fn a_learned_word_follows_the_colloquial_switch_as_before() {
    let r = real();
    let (reading, word) = r.lex.colloq_rows().into_iter().find(|(k, w)| k.len() == 3 && !r.lex.has(k, w)).unwrap();
    let learner = core::learn::Learner::from_records(vec![Record { context: NEWWORD.into(), reading: reading.clone(), word: word.clone(), weight: 20.0, day: DAY }]);
    let words = UserWords::parse(format!("{HEADER}\n{R}\t{W}\n").as_bytes()).ok().unwrap();
    let t3 = core::tone3::positions(&reading, &r.lex, true);
    let mut scores = Vec::new();
    for user in [None, Some(User { words: &words, score: SCORE })] {
        let learn = Learn { learner: &learner, before: "", after: None, today: DAY, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user };
        let nb = decode_segment_fuzzy(
            &r.capped, &reading, &r.lm, r.lm.scoring(Profile::Chat), "<s>", End::Eos, BEAM_S1, Some(&learn), true, 0, core::fuzzy::DELTA_SOUND, None,
            Some((&t3, core::tone3::DELTA_TONE3)), None,
        )
        .unwrap();
        let (score, own) = nb.iter().map(|(s, ws)| (s, &ws[0])).find(|(_, w)| w.0.as_str() == word).unwrap();
        assert!(own.1 > -1.2, "the new word's score, not the row's");
        scores.push(score.to_bits());
    }
    assert_eq!(scores[0], scores[1]);
}

// ---- the score, measured by hand ----

/// `SHANJIE_ROWS`: only that many rows, to see that a measurement runs.
fn row_limit() -> usize {
    std::env::var("SHANJIE_ROWS").ok().and_then(|n| n.parse().ok()).unwrap_or(usize::MAX)
}

/// Made-up names, shops, teams and forms of the kind a user adds.
const ADDED: &str = "閱心 夢依 晴嵐 拾光屋 青禾堂 墨語齋 星野坊 霧島隊 沐風社 禾日食堂 雲間書房 小樹屋 阿福師 陳霖宇 林沐恩 黃芷瑄 吳承曄 許願池隊 藍莓組 跨域組 產測組 資安週 週會板 需求單 派工單 版更日 冒煙測 回歸測 竹北廠 南科廠 會簽單 請購單 入庫單 良率表 晨會稿 週報檔 值班表 交班本 大群組 晨跑團";
/// Around them, with the reading of the frame.
const FRAMES: [(&str, &str, &str, &str); 5] = [
    ("", "", "", ""),
    ("我覺得", "ㄨㄛˇ ㄐㄩㄝˊ ㄉㄜ˙", "很好", "ㄏㄣˇ ㄏㄠˇ"),
    ("明天要去", "ㄇㄧㄥˊ ㄊㄧㄢ ㄧㄠˋ ㄑㄩˋ", "", ""),
    ("", "", "的東西", "ㄉㄜ˙ ㄉㄨㄥ ㄒㄧ"),
    ("先問一下", "ㄒㄧㄢ ㄨㄣˋ ㄧ ㄒㄧㄚˋ", "再說", "ㄗㄞˋ ㄕㄨㄛ"),
];

/// Words of the lexicon that another one with the same reading beats, for the user to add: every so many readings of two syllables, the second
/// word of it.
fn second_homophones(lex: &Lexicon, n: usize) -> Vec<(String, String)> {
    let mut readings: Vec<String> = fs::read_to_string(root().join("data/lexicon/bopomola-data.txt"))
        .unwrap()
        .lines()
        .filter_map(|l| Some(l.split(' ').next()?.to_string()))
        .filter(|r| r.matches('-').count() == 1 && r.chars().all(|c| c == '-' || ('\u{3100}'..='\u{312F}').contains(&c) || "ˇˋˊ˙".contains(c)))
        .collect();
    readings.sort();
    readings.dedup();
    let all: Vec<(String, String)> = readings
        .iter()
        .filter_map(|r| {
            let list = lex.entries(&r.split('-').map(String::from).collect::<Vec<_>>());
            let (first, second) = (list.first()?, list.get(1)?);
            // Both in use, neither far behind.
            (first.1 > -5.5 && second.1 > -6.5 && second.0.chars().count() == 2).then(|| (r.replace('-', " "), second.0.to_string()))
        })
        .collect();
    let step = (all.len() / n).max(1);
    all.into_iter().step_by(step).take(n).collect()
}

/// What `user_words::SCORE` costs and brings, on the public development rows. Numbers only.
/// - shown: how often an added word is what comes up, alone and in each frame; the same for words of the lexicon that lose to a homophone.
/// - in sentences: added words put between two words of the rows: how often the word is what comes up there, and how often all of the
///   sentence is right.
/// - broken: rows that were right and are wrong with all of `ADDED` in the list (nobody typed one of them there); the same with all of the
///   second homophones, where a row may well mean the first one.
/// - intruding: for every two syllables of a row that lie across two words, a word added under just that reading, one at a time: how often it
///   takes the place of the row's text. The rows hold no such word, so each of these is a mistake.
#[test]
#[ignore = "measurement: --release --nocapture"]
fn measure_score() {
    let r = real();
    let rows: Vec<(String, String, Vec<String>)> = ["existing", "homophones", "user-typing", "user-reported"]
        .iter()
        .flat_map(|f| core::eval::parse_rows(&fs::read_to_string(root().join(format!("eval/dev/{f}.txt"))).unwrap()).unwrap())
        .filter_map(|x| Some((x.ctx, x.sent, x.reading?)))
        .filter(|(_, s, rd)| s.chars().count() == rd.len())
        .take(row_limit())
        .collect();
    let added: Vec<(String, String)> = ADDED.split(' ').filter_map(|w| Some((r.lex.to_syllables(w)?.join(" "), w.to_string()))).filter(|(rd, w)| !r.lex.has(&syls(rd), w)).collect();
    let second = second_homophones(&r.lex, 200);
    println!("{} rows, {} added words the lexicon lacks, {} it has", rows.len(), added.len(), second.len());
    let run = |profile: Profile, score: f64| -> String {
        let data = root().join("data");
        let d = dir();
        let mut e = Engine::new(&data.join("lexicon"), L).unwrap();
        e.set_profile(profile).unwrap();
        e.load_lm(&data.join("lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&data.join("lm/tinylm.sjtl")).unwrap();
        e.set_prediction(false).unwrap();
        e.set_learning(true);
        assert_eq!(e.user_words_open(&d), None);
        // As the App shows it once the correction came in.
        let text = |e: &mut Engine, before: &str, reading: &str| {
            let o = shown(e, before, reading);
            match e.take_rerank_job() {
                Some(job) => e.apply_rerank(job.run()).unwrap().map_or(o, |x| x.preedit),
                None => o,
            }
        };
        let right: Vec<&(String, String, Vec<String>)> = rows.iter().filter(|(c, s, rd)| text(&mut e, c, &rd.join(" ")) == *s).collect();
        // The boundaries between the words of a row, in characters.
        let cuts = |s: &str| -> Vec<usize> {
            let words = r.lex.segment_words(s).unwrap_or_default();
            words.iter().scan(0, |at, (w, _)| { *at += w.chars().count(); Some(*at) }).take(words.len().saturating_sub(1)).collect()
        };
        e.set_user_score(score);
        let framed = |e: &mut Engine, (rd, w): &(String, String)| {
            FRAMES.map(|(a, ra, b, rb)| {
                let reading = [ra, rd, rb].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(" ");
                usize::from(text(e, "", &reading) == format!("{a}{w}{b}"))
            })
        };
        let sum = |a: [usize; 5], b: [usize; 5]| std::array::from_fn(|i| a[i] + b[i]);
        added.iter().for_each(|(rd, w)| assert!(e.user_word_add(rd, w).is_ok()));
        let hits = added.iter().fold([0; 5], |n, x| sum(n, framed(&mut e, x)));
        let (mut put, mut hit, mut whole) = (0, 0, 0);
        for (i, (rd, w)) in added.iter().enumerate() {
            for (ctx, s, reading) in right.iter().skip(i % 7).step_by(7) {
                let cuts = cuts(s);
                let Some(&at) = cuts.get(cuts.len() / 2) else { continue };
                let chars: Vec<char> = s.chars().collect();
                let want: String = chars[..at].iter().chain(w.chars().collect::<Vec<_>>().iter()).chain(&chars[at..]).collect();
                let typed = [reading[..at].join(" "), rd.clone(), reading[at..].join(" ")].join(" ");
                let got = text(&mut e, ctx, &typed);
                put += 1;
                hit += usize::from(got.chars().skip(at).take(w.chars().count()).eq(w.chars()));
                whole += usize::from(got == want);
            }
        }
        let broken = right.iter().filter(|(c, s, rd)| text(&mut e, c, &rd.join(" ")) != *s).count();
        e.reset(ResetMode::Discard);
        e.user_words_clear().unwrap();
        second.iter().for_each(|(rd, w)| assert!(e.user_word_add(rd, w).is_ok()));
        let lifted = second.iter().fold([0; 5], |n, x| sum(n, framed(&mut e, x)));
        let broken_by_second = right.iter().filter(|(c, s, rd)| text(&mut e, c, &rd.join(" ")) != *s).count();
        e.reset(ResetMode::Discard);
        e.user_words_clear().unwrap();
        let (mut tried, mut taken) = (0, 0);
        for (c, s, rd) in &right {
            let chars: Vec<char> = s.chars().collect();
            for at in cuts(s) {
                // The most common other characters of the two syllables.
                let other = |i: usize| r.lex.entries(&rd[i..=i]).iter().map(|x| x.0.to_string()).find(|x| x.chars().next() != Some(chars[i]) && x.chars().count() == 1);
                let (Some(x), Some(y)) = (other(at - 1), other(at)) else { continue };
                let word = format!("{x}{y}");
                if e.user_word_add(&rd[at - 1..=at].join(" "), &word).is_err() {
                    continue;
                }
                tried += 1;
                taken += usize::from(text(&mut e, c, &rd.join(" ")).contains(&word));
                e.reset(ResetMode::Discard);
                e.user_words_clear().unwrap();
            }
        }
        let name = if profile == Profile::Chat { "chat" } else { "formal" };
        format!(
            "{name} {score}: shown {hits:?} of {}, second homophones {lifted:?} of {}, in sentences {hit} (all right {whole}) of {put}, broken {broken} (by the second homophones {broken_by_second}) of {}, intruding {taken} of {tried}",
            added.len(), second.len(), right.len()
        )
    };
    std::thread::scope(|s| {
        let runs: Vec<_> = [Profile::Chat, Profile::Formal].into_iter().flat_map(|p| [-3.0, -2.33, -2.0, -1.5, -1.0].map(|score| (p, score))).map(|(p, score)| s.spawn(move || run(p, score))).collect();
        runs.into_iter().for_each(|h| println!("{}", h.join().unwrap()));
    });
}

// ---- latency, run by hand ----

fn p95(mut v: Vec<std::time::Duration>) -> std::time::Duration {
    v.sort();
    v[v.len() * 95 / 100]
}

/// Per-key time with 0 and with 5,000 words of the user, on the same keys in turns, in the standard layout and in Double Pinyin. The limits
/// (2026-12-25): 0 words nothing, 5,000 words at most 1 ms more at p95.
#[test]
#[ignore = "latency: run on an idle machine, --release --nocapture"]
fn perf_five_thousand_user_words_per_key() {
    use core::user_words::MAX_WORDS;
    let r = real();
    let rows: Vec<(String, Vec<String>)> = ["existing", "homophones"]
        .iter()
        .flat_map(|f| core::eval::parse_rows(&fs::read_to_string(root().join(format!("eval/dev/{f}.txt"))).unwrap()).unwrap())
        .filter_map(|x| Some((x.ctx, x.reading?)))
        .take(row_limit())
        .collect();
    let han = |i: usize| char::from_u32(0x4E00 + i as u32).unwrap();
    let mut pairs: std::collections::HashMap<&str, [char; 2]> = std::collections::HashMap::new();
    let scheme = core::flypy::ShuangpinScheme::builtin_microsoft();
    scheme.iter_pairs().for_each(|((a, b), bodies)| pairs.extend(bodies.iter().map(|&body| (body, [a, b]))));
    let typed = |layout: Layout, syl: &str| -> Vec<Key> {
        if layout == L {
            return keys_of(syl);
        }
        pairs.get(core::flypy::strip_tone(syl)).into_iter().flatten().map(|&c| Key::ch(c, 0)).collect()
    };
    // Readings the rows type: pieces of 2 (or 8) syllables, each with as many made-up words as it takes.
    let pieces = |n: usize| -> Vec<String> {
        let mut v: Vec<String> = rows.iter().flat_map(|(_, s)| s.windows(n).map(|w| w.join(" ")).collect::<Vec<_>>()).filter(|p| !p.contains('_')).collect();
        v.sort();
        v.dedup();
        v
    };
    let file = |readings: &[String], n: usize| -> String {
        let lines: String = (0..MAX_WORDS).map(|i| format!("{}\t{}{}{}\n", readings[i % readings.len()], han(i / 1000), han(i % 1000), "中".repeat(n - 2))).collect();
        format!("{HEADER}\n{lines}")
    };
    // The same readings, spelled with characters that are read like that, the more common ones first: what somebody would add.
    let spelled = |readings: &[String]| -> String {
        let chars = |s: &str| -> Vec<String> { r.lex.entries(&[s.to_string()]).iter().map(|e| e.0.to_string()).filter(|w| w.chars().count() == 1).take(6).collect() };
        let words: Vec<Vec<String>> = readings.iter().map(|p| {
            let (a, b) = p.split_once(' ').unwrap();
            let (a, b) = (chars(a), chars(b));
            let mut v: Vec<(usize, String)> = (0..a.len() * b.len()).map(|i| (i / b.len() + i % b.len(), format!("{}{}", a[i / b.len()], b[i % b.len()]))).collect();
            v.retain(|w| !r.lex.has(&syls(p), &w.1));
            v.sort();
            v.into_iter().map(|w| w.1).collect()
        }).collect();
        let lines: Vec<String> = (0..36).flat_map(|i| readings.iter().zip(&words).filter_map(move |(p, w)| Some(format!("{p}\t{}\n", w.get(i)?)))).take(MAX_WORDS).collect();
        format!("{HEADER}\n{}", lines.concat())
    };
    // The prediction row reads the character before the cursor, and has more to go through after a rare one, whoever put it there.
    let cases = [("common characters", spelled(&pieces(2))), ("rare characters", file(&pieces(2), 2)), ("one reading", file(&["ㄨㄛˇ ㄇㄣ˙".to_string()], 2)), ("eight syllables", file(&pieces(8), 8)), ("no word, file not opened", String::new()), ("no word, file empty", format!("{HEADER}\n"))];
    for (layout, (name, text)) in [L, Layout::Flypy].into_iter().flat_map(|l| cases.clone().map(|c| (l, c))) {
        let d = dir();
        let mut e = [(); 2].map(|()| {
            let mut e = Engine::with_lexicon(r.lex.clone(), layout);
            e.set_lm(r.lm.clone(), r.capped.clone());
            e.set_today(Some(DAY));
            e.set_learning(true);
            e
        });
        if !text.is_empty() {
            fs::write(d.join(FILE), &text).unwrap();
            assert_eq!(e[1].user_words_open(&d), None);
        }
        let words = e[1].user_words_page(0, 1).total;
        let mut t = [Vec::new(), Vec::new()];
        for round in 0..3 {
            for (ctx, s) in rows.iter().chain(std::iter::once(&(String::new(), syls("ㄨㄛˇ ㄇㄣ˙ ㄨㄛˇ ㄇㄣ˙ ㄨㄛˇ ㄇㄣ˙")))) {
                for i in if round % 2 == 0 { [0, 1] } else { [1, 0] } {
                    e[i].set_left_context(ctx);
                    for key in s.iter().flat_map(|x| typed(layout, x)) {
                        let t0 = std::time::Instant::now();
                        e[i].key(key).unwrap();
                        t[i].push(t0.elapsed());
                    }
                    e[i].reset(ResetMode::Discard);
                }
            }
        }
        let [a, b] = t;
        let mean = |t: &[std::time::Duration]| t.iter().sum::<std::time::Duration>() / t.len() as u32;
        println!(
            "{}, {name}: {words} words, p95 {:?} against {:?} without, mean {:?} against {:?}, {} keys each",
            if layout == L { "standard" } else { "double pinyin" }, p95(b.clone()), p95(a.clone()), mean(&b), mean(&a), a.len()
        );
    }
}

/// What `rare characters` above is to be compared with: no word of the user, and the rarest character of the lexicon picked for every syllable.
#[test]
#[ignore = "latency: run on an idle machine, --release --nocapture"]
fn perf_rare_characters_of_the_lexicon_per_key() {
    let r = real();
    let rows = core::eval::parse_rows(&fs::read_to_string(root().join("eval/dev/existing.txt")).unwrap()).unwrap();
    let rows: Vec<(String, Vec<String>)> = rows.into_iter().filter_map(|x| Some((x.ctx, x.reading?))).filter(|x| x.1.iter().all(|s| !s.contains('_'))).take(row_limit()).collect();
    let mut e = Engine::with_lexicon(r.lex.clone(), L);
    e.set_lm(r.lm.clone(), r.capped.clone());
    e.set_today(Some(DAY));
    for rare in [false, true] {
        let mut t = Vec::new();
        for (ctx, s) in &rows {
            e.set_left_context(ctx);
            for syl in s {
                for key in keys_of(syl) {
                    let t0 = std::time::Instant::now();
                    e.key(key).unwrap();
                    t.push(t0.elapsed());
                }
                let chars = r.lex.entries(std::slice::from_ref(syl));
                if let Some(c) = chars.iter().rev().find(|c| c.0.chars().count() == 1).filter(|_| rare) {
                    pick(&mut e, &c.0);
                }
            }
            e.reset(ResetMode::Discard);
        }
        println!("standard, {}: p95 {:?}, mean {:?}, {} keys", if rare { "rarest characters picked" } else { "as typed" }, p95(t.clone()), t.iter().sum::<std::time::Duration>() / t.len() as u32, t.len());
    }
}
