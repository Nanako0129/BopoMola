//! The words the user added by hand under random typing, picking, adding, removing and clearing (core/src/engine/user_word_ops.rs), in the four
//! layouts: nothing a composition teaches brings a word back that went away while it was open, and being refused an addition tells nothing
//! and changes nothing. The seeds are fixed. The single cases are in core/tests/engine_user_words.rs.

use core::engine::*;
use core::learn_store;
use core::lm::{CappedLexicon, Lm};
use core::user_store::{Refused, FILE};
use core::Lexicon;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const DAY: i64 = 20_000;
const LAYOUTS: [Layout; 4] = [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin];

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as usize % n
    }
    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }
}

/// Reading, Double Pinyin, Pinyin, characters (the first one is what is shown).
const SYLS: [(&str, &str, &str, &str); 8] = [
    ("ㄅㄢˇ", "bj", "ban", "板版闆"),
    ("ㄎㄨㄥ", "ks", "kong", "空崆"),
    ("ㄊㄞˊ", "tl", "tai", "台抬苔"),
    ("ㄐㄧ", "ji", "ji", "雞積機"),
    ("ㄉㄧㄢˋ", "dm", "dian", "電店殿"),
    ("ㄓㄨㄥ", "vs", "zhong", "中鐘"),
    ("ㄒㄧㄣ", "xn", "xin", "心新"),
    ("ㄏㄠˇ", "hk", "hao", "好郝"),
];
/// Words of the lexicon, some inside others: which syllables, the word, its score.
const WORDS: [(&[usize], &str, f64); 8] = [
    (&[2, 3, 4], "台積電", -7.0),
    (&[6, 5], "心中", -2.5),
    (&[6, 5], "新中", -5.0),
    (&[5, 6], "中心", -2.2),
    (&[3, 4], "機電", -4.0),
    (&[4, 5], "電鐘", -6.0),
    (&[1, 5], "空中", -3.0),
    (&[1, 5, 6], "空中心", -8.0),
];

fn in_lexicon(reading: &[String], word: &str) -> bool {
    WORDS.iter().any(|(s, w, _)| *w == word && s.iter().map(|&i| SYLS[i].0).eq(reading.iter().map(String::as_str)))
}

/// A model that knows no word: the lexicon's scores decide.
fn lm() -> Arc<Lm> {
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
}

fn engine(d: &Path, layout: Layout) -> Engine {
    static DATA: OnceLock<(Arc<Lexicon>, Arc<CappedLexicon>, Arc<Lm>)> = OnceLock::new();
    let (lex, capped, lm) = DATA.get_or_init(|| {
        let mut text = String::new();
        for (r, _, _, chars) in SYLS {
            chars.chars().enumerate().for_each(|(i, c)| text += &format!("{r} {c} {}\n", -1.0 - 1.5 * i as f64));
        }
        for (s, w, p) in WORDS {
            text += &format!("{} {w} {p}\n", s.iter().map(|&i| SYLS[i].0).collect::<Vec<_>>().join("-"));
        }
        let (lex, lm) = (Arc::new(Lexicon::parse(&text).unwrap()), lm());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        (lex, capped, lm)
    });
    let mut e = Engine::with_lexicon(lex.clone(), layout);
    e.set_lm(lm.clone(), capped.clone());
    e.set_demote(false).unwrap();
    e.set_today(Some(DAY));
    e.set_learning(true);
    e.learning_open(d).unwrap();
    assert_eq!(e.user_words_open(d), None);
    e
}

fn dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("shanjie-user-random-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir(&d).unwrap();
    d
}

fn keys_of(layout: Layout, syl: usize) -> Vec<Key> {
    let (reading, flypy, pinyin, _) = SYLS[syl];
    match layout {
        Layout::Flypy => flypy.chars().map(|c| Key::ch(c, 0)).collect(),
        Layout::Pinyin => pinyin.chars().map(|c| Key::ch(c, 0)).collect(),
        _ => {
            let toned = reading.chars().any(|c| layout.key_of_tone(c).is_some());
            let keys = reading.chars().map(|c| Key::ch(layout.key_of_tone(c).or_else(|| layout.key_of_symbol(c)).unwrap(), 0));
            keys.chain((!toned).then_some(Key::new(KeyKind::Space))).collect()
        }
    }
}

type Entry = (Vec<String>, String);

/// What is learned, in memory and in both files.
fn learned(e: &Engine, d: &Path) -> Vec<Entry> {
    let mut v: Vec<Entry> = e.learner().records().iter().map(|r| (r.reading.clone(), r.word.clone())).collect();
    for f in [learn_store::FILE, learn_store::PREV] {
        for line in fs::read_to_string(d.join(f)).unwrap_or_default().lines().skip(1) {
            let mut f = line.split('\t').skip(1);
            v.push((f.next().unwrap().split('-').map(String::from).collect(), f.next().unwrap().to_string()));
        }
    }
    v
}

/// Whether a record is the word, or holds it without being a word of the lexicon itself.
fn brings_back((reading, text): &Entry, of: &[String], word: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let holds = || (0..(chars.len() + 1).saturating_sub(of.len())).any(|i| reading[i..i + of.len()] == *of && chars[i..i + of.len()].iter().copied().eq(word.chars()));
    (reading == of && text == word) || (!in_lexicon(of, word) && !in_lexicon(reading, text) && chars.len() == reading.len() && holds())
}

/// One user: six compositions on the same files. In each a word is added that is on the screen or could be, then it goes away before the text is
/// sent. Returns how many longer or equal words were learned although the word was there all the time (every third time it stays).
fn compositions(seed: u64) -> usize {
    let mut g = Rng::new(seed);
    let (layout, d) = (LAYOUTS[g.below(4)], dir());
    let zhuyin = matches!(layout, Layout::Standard | Layout::Eten);
    let mut e = engine(&d, layout);
    e.set_prediction(g.percent(30)).unwrap();
    let mut without = 0;
    for _ in 0..6 {
        e.set_left_context(["我們", "", "在", "好的，"][g.below(4)]);
        let n = 2 + g.below(4);
        let (i, j) = (g.below(8), g.below(8));
        let typed: Vec<usize> = if g.percent(50) { (0..n).map(|k| if k % 2 == 0 { i } else { j }).collect() } else { (0..n).map(|_| g.below(8)).collect() };
        // The word: characters for a stretch of what is typed.
        let from = g.below(n - 1);
        let part = &typed[from..from + 2 + g.below((n - from - 1).min(3))];
        let reading: Vec<String> = part.iter().map(|&i| SYLS[i].0.to_string()).collect();
        let shown = g.percent(40);
        let want: Vec<char> = part.iter().map(|&i| SYLS[i].3.chars().nth(if shown { 0 } else { g.below(SYLS[i].3.chars().count()) }).unwrap()).collect();
        let word: String = want.iter().collect();

        let mut out = None;
        for (j, &syl) in typed.iter().enumerate() {
            for key in keys_of(layout, syl) {
                out = Some(e.key(key).unwrap());
            }
            let items = out.as_ref().unwrap().candidates.len();
            if !zhuyin && j > 0 && items > 1 && g.percent(15) {
                out = e.pick(g.below(items)).unwrap().or(out);
            }
        }
        for _ in 0..g.below(4) {
            if zhuyin {
                let at = g.below(n);
                e.key(Key::new(KeyKind::Home)).unwrap();
                (0..=at).for_each(|_| drop(e.key(Key::new(KeyKind::Right)).unwrap()));
                let o = e.key(Key::new(KeyKind::Space)).unwrap();
                if o.selected.is_some() {
                    let toward = want.get(at.wrapping_sub(from)).filter(|_| g.percent(70)).and_then(|c| o.candidates.iter().position(|x| *x == c.to_string()));
                    e.pick(toward.unwrap_or_else(|| g.below(o.candidates.len()))).unwrap();
                }
                e.key(Key::new(KeyKind::End)).unwrap();
            } else if let Some(o) = out.as_ref().filter(|o| o.candidates.len() > 1) {
                let toward = o.candidates.iter().position(|x| want.iter().any(|c| *x == c.to_string())).filter(|_| g.percent(60));
                out = e.pick(toward.unwrap_or_else(|| g.below(o.candidates.len()))).unwrap().or(out);
            }
        }

        e.user_word_add(&reading.join(" "), &word).unwrap();
        let before = learned(&e, &d);
        let how = g.below(3);
        match how {
            0 => e.user_words_clear().unwrap(),
            1 => e.user_word_remove(&reading.join(" "), &word).unwrap(),
            _ => {}
        }
        if g.percent(25) {
            keys_of(layout, g.below(8)).into_iter().for_each(|key| drop(e.key(key).unwrap()));
        }
        // The first candidate teaches nothing, so Space sends the rest where it does not all go at once.
        (0..7).for_each(|_| drop(e.key(Key::new(if zhuyin { KeyKind::Enter } else { KeyKind::Space })).unwrap()));
        let back: Vec<Entry> = learned(&e, &d).into_iter().filter(|r| brings_back(r, &reading, &word)).collect();
        // Clearing forgets nothing that was learned before, and a word of the lexicon is still there to learn.
        let allowed = |r: &Entry| how == 2 || (how == 0 && (before.contains(r) || in_lexicon(&reading, &word)));
        assert!(back.iter().all(allowed), "seed {seed}, {} {word}, {}", reading.join(" "), ["cleared", "removed", "kept"][how]);
        without += usize::from(how == 2 && back.iter().any(|r| !before.contains(r)));
        e.user_word_remove(&reading.join(" "), &word).unwrap();
        e.reset(ResetMode::Discard);
    }
    drop(e);
    fs::remove_dir_all(&d).unwrap();
    without
}

#[test]
fn nothing_a_composition_teaches_brings_a_removed_word_back() {
    let seeds: Vec<u64> = (1..=160).collect();
    let without: usize = std::thread::scope(|s| {
        let parts: Vec<_> = seeds.chunks(40).map(|part| s.spawn(move || part.iter().map(|&seed| compositions(seed)).sum::<usize>())).collect();
        parts.into_iter().map(|p| p.join().unwrap()).sum()
    });
    assert!(without >= 5, "premise: such compositions do teach it when the word stays: {without}");
}

/// Two engines get the same keys, one of them is asked to add words as well. While nothing may be learned it always gives the same answer, and
/// everything after is as in the one that was not asked.
#[test]
fn a_refused_addition_tells_and_changes_nothing() {
    let mut refused = 0;
    for seed in 1..=60 {
        let mut g = Rng::new(seed);
        let layout = LAYOUTS[g.below(4)];
        let dirs = [dir(), dir()];
        let [mut a, mut b] = dirs.each_ref().map(|d| {
            fs::write(d.join(FILE), "#shanjie-userwords v1\nㄊㄞˊ ㄐㄧ\t台積\nunused\n").unwrap();
            engine(d, layout)
        });
        // From the outputs alone: whether something of the open composition was there while learning was off.
        let (mut on, mut tainted, mut composing) = (true, false, false);
        for step in 0..60 {
            let keys = match g.below(10) {
                0 => {
                    on = !on;
                    a.set_learning(on);
                    b.set_learning(on);
                    tainted |= composing && !on;
                    continue;
                }
                1..=3 => {
                    let (r, w) = [("ㄊㄞˊ ㄐㄧ", "台積"), ("ㄅㄢˇ ㄎㄨㄥ", "板空"), ("x", "not a word"), ("", ""), ("ㄐㄧ ㄐㄧ", "機雞")][g.below(5)];
                    let state = |e: &Engine| (e.user_words_page(0, 9).version, fs::read(dirs[0].join(FILE)).unwrap());
                    let before = state(&a);
                    let got = a.user_word_add(r, w);
                    if !on || tainted {
                        refused += 1;
                        assert!(got == Err(Refused::Gate) && state(&a) == before, "seed {seed}, step {step}");
                    } else {
                        assert!(got != Err(Refused::Gate) && got == b.user_word_add(r, w), "seed {seed}, step {step}");
                    }
                    continue;
                }
                4 => vec![Key::new([KeyKind::Enter, KeyKind::Esc, KeyKind::Left, KeyKind::Backspace, KeyKind::Space][g.below(5)])],
                _ => keys_of(layout, g.below(8)),
            };
            for key in keys {
                let (o, p) = (a.key(key).unwrap(), b.key(key).unwrap());
                assert!(o == p, "seed {seed}, step {step}");
                tainted &= composing;
                composing = !o.preedit.is_empty();
                tainted = composing && (tainted || !on);
            }
        }
        assert!(learned(&a, &dirs[0]) == learned(&b, &dirs[1]), "seed {seed}");
        drop((a, b));
        dirs.iter().for_each(|d| fs::remove_dir_all(d).unwrap());
    }
    assert!(refused > 200, "premise: {refused}");
}
