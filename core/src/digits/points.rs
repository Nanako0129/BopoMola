//! Every place that compares the scores of finished syllables (contract pred-index-2 §6.3, §6.4): what was compared, and what the same scores are with the
//! words added one by one. A finished syllable's sum is within 1e-9 of that, not equal to it, so no comparison may be that close.
use super::*;
use crate::engine::{Engine, Key, KeyKind, ResetMode};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// How far a finished syllable's score may be from the sum of its words.
const EPS: f64 = 1e-9;

/// A score as it would be with the words added one by one, and whether that can differ: its tail is one finished syllable.
#[derive(Clone, Copy, Debug)]
pub(super) struct ByWord {
    score: f64,
    done: bool,
}

impl ByWord {
    /// `units`: the tail, `None` without one; `lpz` its `lp_z`; `whole` its sum word by word; `score` what the score is made of it.
    pub(super) fn of(units: Option<&[Unit]>, lpz: f64, whole: impl Fn(&[Unit]) -> f64, score: impl Fn(f64) -> f64) -> ByWord {
        let done = units.filter(|u| matches!(u, [u] if u.done));
        let recording = POINTS.with(|p| p.borrow().is_some());
        ByWord { score: score(done.filter(|_| recording).map_or(lpz, whole)), done: done.is_some() }
    }
}

#[derive(Debug)]
pub(super) enum Point {
    Choose { splits: Vec<Split>, by_word: Vec<ByWord>, emitted: usize, prev_d: Option<usize>, closing: bool, is_final: bool, pick: usize },
    Late { suffixes: Vec<(usize, f64)>, by_word: Vec<ByWord>, as_typed: Option<(f64, ByWord)>, take: usize, merge: bool },
    Dup { absorbed: (f64, ByWord), kept: (f64, ByWord), wins: bool },
}

thread_local! {
    static POINTS: RefCell<Option<Vec<Point>>> = const { RefCell::new(None) };
}

pub(super) fn push(p: impl FnOnce() -> Point) {
    if POINTS.with(|v| v.borrow().is_some()) {
        let p = p(); // reads `POINTS` itself (`ByWord::of`)
        POINTS.with(|v| v.borrow_mut().as_mut().expect("recording").push(p));
    }
}

/// What was compared since the last call; recording goes on.
fn taken() -> Vec<Point> {
    POINTS.with(|v| v.borrow_mut().replace(Vec::new())).unwrap_or_default()
}

/// One of the places (the letters of contract pred-index-2 §6.3).
#[derive(Default, Debug)]
struct Place {
    /// Comparisons that read a finished syllable's score, both finite.
    n: usize,
    /// Those with at least one side minus infinity: rounding does not reach them.
    infinite: usize,
    least: Option<f64>,
    /// Gaps up to 1e-6, for the record.
    close: Vec<f64>,
}

impl Place {
    /// `a` against `b`, at least one of them of a finished syllable.
    fn see(&mut self, a: f64, b: f64, what: &dyn std::fmt::Debug) {
        if !(a.is_finite() && b.is_finite()) {
            self.infinite += 1;
            return;
        }
        let gap = (a - b).abs();
        assert!(gap > 2.0 * EPS, "finished syllables {gap:e} apart: {what:?}");
        self.n += 1;
        self.least = Some(self.least.map_or(gap, |l| l.min(gap)));
        if gap <= 1e-6 {
            self.close.push(gap);
        }
    }
}

#[derive(Default, Debug)]
struct Places {
    a: Place,
    b: Place,
    d: Place,
    e: Place,
    f: Place,
    /// Calls that ended at the general pick, where no finished syllable may come.
    c: usize,
    /// The largest difference of a finished syllable's score from the sum of its words.
    most: f64,
}

impl Places {
    fn near(&mut self, s: f64, w: ByWord, what: &dyn std::fmt::Debug) {
        if !w.done || s == f64::NEG_INFINITY || w.score == f64::NEG_INFINITY {
            assert_eq!(s.to_bits(), w.score.to_bits(), "not the sum of the words: {what:?}");
            return;
        }
        let d = (s - w.score).abs();
        assert!(d <= EPS, "{d:e} from the sum of the words: {what:?}");
        self.most = self.most.max(d);
    }

    /// The comparisons of `p`: made with the sums of the words the outcomes are the same, no gap is within reach of rounding, and moving the finished
    /// syllables' scores by `EPS` against each other changes nothing.
    fn see(&mut self, p: &Point) {
        match p {
            Point::Choose { splits, by_word, emitted, prev_d, closing, is_final, pick } => {
                splits.iter().zip(by_word).for_each(|(s, &w)| self.near(s.score, w, p));
                let choose = |out: &[Split]| Scorer::choose(out, *emitted, *prev_d, *closing, *is_final);
                let eff = |out: &[Split]| -> Vec<f64> { out.iter().map(|s| s.score + if *is_final && s.t > 0 && emitted + s.m == 0 { THETA } else { 0.0 }).collect() };
                assert_eq!(choose(splits), *pick);
                let (best, digits) = (Scorer::best_tail(splits, &eff(splits)), splits.iter().position(|s| s.t == 0));
                let (true, Some(best), Some(digits)) = (*closing, best, digits) else {
                    assert!(by_word.iter().all(|w| !w.done), "a finished syllable at the general pick: {p:?}");
                    self.c += 1;
                    return;
                };
                let old: Vec<Split> = splits.iter().zip(by_word).map(|(s, w)| Split { score: w.score, ..*s }).collect();
                assert_eq!((Scorer::best_tail(&old, &eff(&old)), choose(&old)), (Some(best), *pick), "{p:?}");
                let e = eff(splits);
                for i in (0..splits.len()).filter(|&i| i != best && splits[i].t > 0 && (by_word[i].done || by_word[best].done)) {
                    self.a.see(e[best], e[i], p);
                }
                if by_word[best].done {
                    self.b.see(splits[digits].score, e[best], p);
                }
                for (of_best, of_rest) in [(EPS, -EPS), (-EPS, EPS), (EPS, EPS), (-EPS, -EPS)] {
                    let moved: Vec<Split> = splits.iter().zip(by_word).enumerate().map(|(i, (s, w))| Split { score: s.score + if !w.done { 0.0 } else if i == best { of_best } else { of_rest }, ..*s }).collect();
                    assert_eq!((Scorer::best_tail(&moved, &eff(&moved)), choose(&moved)), (Some(best), *pick), "{of_best:e} and {of_rest:e}: {p:?}");
                }
            }
            Point::Late { suffixes, by_word, as_typed, take, merge } => {
                suffixes.iter().zip(by_word).for_each(|(s, &w)| self.near(s.1, w, p));
                as_typed.iter().for_each(|&(s, w)| self.near(s, w, p));
                let outcome = |s: &[(usize, f64)], d: Option<f64>| Scorer::best_suffix(s).map(|(take, z)| (take, d.is_none_or(|d| Scorer::rejoins(z, d))));
                let is = Some((*take, *merge));
                assert_eq!(outcome(suffixes, as_typed.map(|x| x.0)), is);
                let old: Vec<(usize, f64)> = suffixes.iter().zip(by_word).map(|(s, w)| (s.0, w.score)).collect();
                assert_eq!(outcome(&old, as_typed.map(|x| x.1.score)), is, "{p:?}");
                let best = suffixes.iter().position(|s| s.0 == *take).unwrap();
                (0..suffixes.len()).filter(|&i| i != best).for_each(|i| self.d.see(suffixes[best].1, suffixes[i].1, p));
                as_typed.iter().for_each(|x| self.e.see(suffixes[best].1, x.0, p));
                for (of_best, of_rest) in [(EPS, -EPS), (-EPS, EPS)] {
                    let moved: Vec<(usize, f64)> = suffixes.iter().enumerate().map(|(i, s)| (s.0, s.1 + if i == best { of_best } else { of_rest })).collect();
                    assert_eq!(outcome(&moved, as_typed.map(|x| x.0 + of_rest)), is, "{of_best:e} and {of_rest:e}: {p:?}");
                }
            }
            Point::Dup { absorbed, kept, wins } => {
                [absorbed, kept].into_iter().for_each(|&(s, w)| self.near(s, w, p));
                assert_eq!((Scorer::rejoins(absorbed.0, kept.0), Scorer::rejoins(absorbed.1.score, kept.1.score)), (*wins, *wins), "{p:?}");
                self.f.see(absorbed.0, kept.0, p);
                for d in [EPS, -EPS] {
                    assert_eq!(Scorer::rejoins(absorbed.0 + d, kept.0 - d), *wins, "{d:e}: {p:?}");
                }
            }
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn engine(mask: u32, profile: Profile) -> Engine {
    let packs = root().join("data/packs");
    let mut e = Engine::new_with_packs(&root().join("data/lexicon"), Layout::Standard, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
    e.load_lm(&root().join("data/lm/bigram.sjlm")).unwrap();
    e.set_english(true).unwrap();
    e.set_prediction(false).unwrap();
    e.set_profile(profile).unwrap();
    e
}

/// Types keycaps after the text `left`: `_` or `␣` is Space, `⏎` Enter, `<` Backspace.
fn types(e: &mut Engine, left: &str, keys: &str) {
    e.reset(ResetMode::Discard);
    e.set_left_context(left);
    for k in keys.chars() {
        let key = match k {
            '_' | '␣' => Key::new(KeyKind::Space),
            '⏎' => Key::new(KeyKind::Enter),
            '<' => Key::new(KeyKind::Backspace),
            k => Key::ch(k, 0),
        };
        e.key(key).unwrap();
    }
}

/// The keycaps of a syllable by column (initial, medial, final) and its closing key.
fn keycaps(syl: &str) -> ([Option<char>; 3], char) {
    let (mut cols, mut tone) = ([None; 3], '_');
    for c in syl.chars() {
        match Layout::Standard.key_of_tone(c) {
            Some(t) => tone = t,
            None => {
                let k = Layout::Standard.key_of_symbol(c).unwrap();
                cols[Layout::Standard.symbol_of(k).unwrap().0] = Some(k);
            }
        }
    }
    (cols, tone)
}

fn straight(syl: &str) -> String {
    let (cols, tone) = keycaps(syl);
    cols.into_iter().flatten().chain([tone]).collect()
}

/// The public sets as (text on the left, keys): the goldens' rows and scripts, and the sentences of `dev302` and `typing76`.
fn public_rows() -> Vec<(String, String)> {
    let read = |p: &str| std::fs::read_to_string(root().join(p)).unwrap();
    let field = |l: &str, name: &str| l.split('\t').find_map(|x| x.strip_prefix(name)).map(str::to_string);
    let mut rows = Vec::new();
    for f in ["digits-score.txt", "digits-reorder.txt"] {
        let text = read(&format!("eval/golden/{f}"));
        rows.extend(text.lines().filter(|l| l.starts_with("## ")).map(|l| (field(l, "left=").unwrap(), field(l, "keys=").unwrap())));
        // The rows of the rejoin test, with a script.
        rows.extend(text.lines().filter_map(|l| Some((field(l, "left=").filter(|_| l.starts_with("L\t"))?.replace('∅', ""), field(l, "script=")?.replace(' ', "")))));
    }
    rows.extend(read("eval/golden/digits-pred.txt").lines().filter(|l| l.starts_with("## ")).map(|l| (field(l, "left=").unwrap(), field(l, "digits=").unwrap())));
    for f in ["dev302.txt", "typing76.txt"] {
        for l in read(&format!("eval/bench/suite-v1/{f}")).lines() {
            let f: Vec<&str> = l.split('|').collect();
            rows.push((f[0].to_string(), f[2].split_whitespace().map(straight).collect()));
        }
    }
    rows
}

/// Made-up rows for what the public ones hardly have: digits before a syllable, keys out of order, the same syllable twice with a stray digit between.
fn made_up_rows() -> Vec<(String, String)> {
    let lex = crate::engine::load_lexicon_packs(&root().join("data/lexicon"), None).unwrap().0;
    let syls: std::collections::BTreeSet<&str> = (0..lex.reading_count()).flat_map(|r| lex.reading_syllables(r)).collect();
    let mut rows = Vec::new();
    for (n, syl) in syls.into_iter().filter(|s| s.chars().all(|c| Layout::Standard.key_of_tone(c).is_some() || Layout::Standard.key_of_symbol(c).is_some())).enumerate() {
        let left = |i: usize| ["", "我", "下午", "的", "他們", "第", "公司"][(n + i) % 7].to_string();
        let ([ini, med, fin], tone) = keycaps(syl);
        let all = straight(syl);
        rows.extend([(left(0), format!("{}{all}", n % 10)), (left(1), format!("20{all}"))]);
        let digit_key = |k: Option<char>| k.filter(|&k| is_alphabet(k));
        // A key of the digit row before the others: one late key, or two.
        for late in [digit_key(ini), digit_key(fin)].into_iter().flatten() {
            let rest: String = [ini, med, fin].into_iter().flatten().filter(|&k| k != late).collect();
            rows.extend([(left(2), format!("{late}{rest}{tone}")), (left(3), format!("3{late}{rest}{tone}"))]);
        }
        if let (Some(a), Some(b), Some(m)) = (digit_key(ini), digit_key(fin), med) {
            rows.extend((0..7).flat_map(|i| [(left(i), format!("{a}{b}{m}{tone}")), (left(i), format!("{b}{a}{m}{tone}"))]));
        }
        // The syllable, its last key once more, the syllable again.
        if let (Some(k), true) = (digit_key(fin), ini.is_some_and(|k| !is_alphabet(k))) {
            rows.push((String::new(), format!("{all}{k}{all}")));
        }
    }
    rows
}

/// Contract pred-index-2 §6.4, in both profiles, without packs and with the default ones: at every place that compares finished syllables the outcome is
/// that of the sums word by word, no two scores are within 2e-9, and moving them 1e-9 against each other changes nothing. Every place is reached.
#[test]
#[cfg_attr(debug_assertions, ignore = "types the public sets four times: the release core job and make test-rust run it")]
fn no_comparison_of_finished_syllables_is_within_reach_of_rounding() {
    let (public, made_up) = (public_rows(), made_up_rows());
    for mask in [0, 29] {
        for profile in [Profile::Chat, Profile::Formal] {
            let mut e = engine(mask, profile);
            for (name, rows) in [("public", &public), ("made up", &made_up)] {
                let mut all = Places::default();
                taken();
                for (left, keys) in rows {
                    types(&mut e, left, keys);
                    taken().iter().for_each(|p| all.see(p));
                }
                println!("finished syllables compared: mask {mask} {profile:?} {name}, {} rows: largest difference {:e}, general pick {}", rows.len(), all.most, all.c);
                for (letter, p) in [("A", &all.a), ("B", &all.b), ("D", &all.d), ("E", &all.e), ("F", &all.f)] {
                    println!("  {letter}: {} finite, smallest gap {:?}, {} with minus infinity, within 1e-6 {:?}", p.n, p.least, p.infinite, p.close);
                    assert!(name == "public" || p.n >= 100, "{letter}: {} comparisons", p.n);
                }
                assert!(all.c > 0 && all.a.n > 0 && all.b.n > 0);
            }
        }
    }
}

/// The five kinds of scoring call: only the closing key's has finished syllables, and it does not end at the general pick (contract pred-index-2 §6.3 C).
#[test]
fn only_a_closing_key_scores_a_finished_syllable() {
    let mut e = engine(0, Profile::Chat);
    for (what, keys) in [("a run's first key", "1"), ("a key of the alphabet", "18"), ("a key outside it", "1u"), ("Backspace", "18<"), ("a tone key", "184"), ("Space", "18_"), ("a number, then a syllable", "2026184")] {
        taken();
        types(&mut e, "下午", keys);
        let points = taken();
        let Some(Point::Choose { by_word, closing, .. }) = points.last() else { panic!("{what}: scored") };
        assert_eq!((*closing, by_word.iter().any(|w| w.done)), (keys.ends_with(['4', '_']), keys.ends_with(['4', '_'])), "{what}");
        let mut all = Places::default();
        points.iter().for_each(|p| all.see(p));
        assert_eq!(all.c, points.len() - usize::from(*closing), "{what}: the others end at the general pick");
    }
}
