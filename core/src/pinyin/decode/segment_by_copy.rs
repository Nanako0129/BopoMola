//! The segmenter that builds the text of every cut it finds, and the ranking that reads a unit for each of its pieces: the plain versions that
//! `super::segment` and `Frontend::ranked_norm` must equal, the order of the cuts included. Test only. Do not improve them together with the shipped
//! ones; when a rule changes, change both.

use super::*;
use crate::pinyin::segment::{self, MAX_GENERATED};
use std::cell::Cell;

thread_local! {
    /// How many runs `cut_run` below has walked on this thread.
    static WALKS: Cell<usize> = const { Cell::new(0) };
    /// How many cuts the last call of `segmentations_tail` below had before it kept `limit` of them.
    static FOUND: Cell<usize> = const { Cell::new(0) };
}

/// `segmentations`, where the last piece of the whole input may also be a run that `is_tail` accepts (an unfinished syllable while
/// typing, docs/spec/pinyin.md §2); every other piece must satisfy `is_syl`. Same order and limits as `segmentations`.
fn segmentations_tail(input: &str, is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool, limit: usize) -> Vec<Vec<String>> {
    FOUND.with(|f| f.set(0));
    let runs: Vec<&str> = input.split(|c: char| c == '\'' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
    if runs.is_empty() {
        return vec![];
    }
    let never = |_: &str| false;
    let mut per_run: Vec<Vec<Vec<String>>> = Vec::with_capacity(runs.len());
    for (k, run) in runs.iter().enumerate() {
        let tail: &dyn Fn(&str) -> bool = if k + 1 == runs.len() { is_tail } else { &never };
        let cuts = cut_run(run, is_syl, tail);
        if cuts.is_empty() {
            return vec![];
        }
        per_run.push(cuts);
    }
    let mut out: Vec<Vec<String>> = vec![vec![]];
    for cuts in per_run {
        if cuts.len() == 1 {
            let only = &cuts[0];
            for a in &mut out {
                a.extend(only.iter().cloned());
            }
            continue;
        }
        let mut next: Vec<Vec<String>> = Vec::new();
        for a in &out {
            for b in &cuts {
                if next.len() >= MAX_GENERATED {
                    break;
                }
                let mut v = a.clone();
                v.extend(b.iter().cloned());
                next.push(v);
            }
            if next.len() >= MAX_GENERATED {
                break;
            }
        }
        out = next;
    }
    FOUND.with(|f| f.set(out.len()));
    out.sort_by_key(|v| v.len());
    out.truncate(limit);
    out
}

/// Every way to cut one separator-free run into syllables that `is_syl` accepts (the run's last piece: `is_syl` or `is_tail`),
/// longest-first DFS order, at most `MAX_GENERATED`.
fn cut_run(run: &str, is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool) -> Vec<Vec<String>> {
    WALKS.with(|w| w.set(w.get() + 1));
    let n = run.len();
    // Precompute ok_tab[i][l] once so `reach` and `dfs` never re-evaluate `is_syl` / `is_tail`.
    let mut ok_tab = vec![[false; MAX_SYLLABLE + 1]; n];
    for i in 0..n {
        if !run.is_char_boundary(i) {
            continue;
        }
        let max_l = MAX_SYLLABLE.min(n - i);
        for l in 1..=max_l {
            if !run.is_char_boundary(i + l) {
                continue;
            }
            let piece = &run[i..i + l];
            ok_tab[i][l] = is_syl(piece) || (i + l == n && is_tail(piece));
        }
    }

    // reach[i]: the suffix starting at `i` can be fully cut.
    let mut reach = vec![false; n + 1];
    reach[n] = true;
    for i in (0..n).rev() {
        let max_l = MAX_SYLLABLE.min(n - i);
        reach[i] = (1..=max_l).any(|l| reach[i + l] && ok_tab[i][l]);
    }
    if !reach[0] {
        return vec![];
    }

    fn dfs(i: usize, run: &str, reach: &[bool], ok_tab: &[[bool; MAX_SYLLABLE + 1]], cur: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        if out.len() >= MAX_GENERATED {
            return;
        }
        let n = run.len();
        if i == n {
            out.push(cur.clone());
            return;
        }
        for l in (1..=MAX_SYLLABLE.min(n - i)).rev() {
            if reach[i + l] && ok_tab[i][l] {
                cur.push(run[i..i + l].to_string());
                dfs(i + l, run, reach, ok_tab, cur, out);
                cur.pop();
            }
        }
    }

    let mut out = Vec::new();
    let mut cur = Vec::new();
    dfs(0, run, &reach, &ok_tab, &mut cur, &mut out);
    out
}

impl Frontend {
    /// The segmentations of an already-normalized `norm` line, as (pieces, units), best first, at most `SEGMENTATIONS`.
    fn ranked_norm_by_copy(&self, index: &PatternIndex, norm: &str) -> Vec<(Vec<String>, Vec<Unit>)> {
        let partial = self.partial;
        let is_piece = |p: &str| self.read_unit(index, p, false).is_some();
        let is_tail = |p: &str| partial && self.read_unit(index, p, true).is_some();
        let mut ranked: Vec<((usize, usize, usize), Vec<String>, Vec<Unit>)> =
            segmentations_tail(norm, &is_piece, &is_tail, SEGMENTATIONS_RANKED)
                .into_iter()
                .map(|seg| {
                    let n = seg.len();
                    let read_all: Vec<(Unit, Kind)> = seg
                        .iter()
                        .enumerate()
                        .map(|(i, p)| self.read_unit(index, p, partial && i + 1 == n).expect("the segmenter accepted this piece"))
                        .collect();
                    let abbrs = read_all.iter().filter(|(_, k)| *k == Kind::Abbr).count();
                    let partials = read_all.iter().filter(|(_, k)| *k == Kind::Partial).count();
                    let units = read_all.into_iter().map(|(u, _)| u).collect();
                    ((n, abbrs, partials), seg, units)
                })
                .collect();
        ranked.sort_by_key(|(rank, _, _)| *rank);
        // Never pad the beam budget with extra-abbreviation splits (`abbrs > best_abbrs`) or
        // long-sentence combinatorial vowel splits (`ji+a`, `mi+an`, `ha+o`). Same-length
        // ambiguities (`fangan` -> `fang'an` vs `fan'gan`) always have `n == best_n`; short inputs
        // (`best_n <= 4`) also keep `n == best_n + 1` (e.g. `xian` vs `xi'an`).
        if let Some(&((best_n, best_abbrs, _), _, _)) = ranked.first() {
            let max_n = if best_n > 4 { best_n } else { best_n + 1 };
            ranked.retain(|&((n, abbrs, _), _, _)| abbrs <= best_abbrs && n <= max_n);
        }
        let seg_cap = if ranked.first().is_some_and(|&((n, _, _), _, _)| n >= 7) { 2 } else { SEGMENTATIONS };
        ranked.truncate(seg_cap);
        ranked.into_iter().map(|(_, pieces, units)| (pieces, units)).collect()
    }
}

mod tests {
    use super::*;
    use crate::pattern::UnitKey;
    use std::collections::HashSet;

    /// A small generator with a fixed seed.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
        fn of<'a, T>(&mut self, all: &'a [T]) -> &'a T {
            &all[self.below(all.len())]
        }
    }

    /// The answers of the shipped version and of the copy, after checking that each came from its own walk, and that the two walked as many runs.
    fn both<T>(shipped: impl FnOnce() -> T, copy: impl FnOnce() -> T) -> (T, T) {
        let walks = || (segment::WALKS.with(Cell::get), WALKS.with(Cell::get));
        let start = walks();
        let a = shipped();
        let between = walks();
        let b = copy();
        let end = walks();
        assert_eq!(between.1, start.1, "the shipped version ran the copy's walk");
        assert_eq!(end.0, between.0, "the copy ran the shipped version's walk");
        assert_eq!(between.0 - start.0, end.1 - between.1, "runs walked");
        (a, b)
    }

    /// Both versions of `segmentations_tail`; how many cuts there are in all.
    fn compare(input: &str, is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool, limit: usize) -> usize {
        let (a, b) = both(|| segment::segmentations_tail(input, is_syl, is_tail, limit), || segmentations_tail(input, is_syl, is_tail, limit));
        assert!(a == b, "the first {limit} cuts of {} bytes: {} and {}", input.len(), a.len(), b.len());
        FOUND.with(Cell::get)
    }

    #[test]
    fn the_cuts_and_their_order_are_those_of_the_copy() {
        let small: HashSet<&str> =
            ["a", "o", "e", "ta", "de", "ba", "wo", "ni", "an", "xi", "xian", "fan", "gan", "fang", "ge", "hao", "na", "nan", "t", "d", "b", "n", "x", "f", "g", "h", "\u{4f60}"].into();
        let small_tail: HashSet<&str> = ["xia", "ha", "fa", "ti"].into();
        let real = syllables();
        let full: HashSet<&str> = real.iter().map(String::as_str).collect();
        let started: HashSet<&str> = real.iter().flat_map(|s| (1..=s.len()).map(move |n| &s[..n])).collect();
        let parts: Vec<&str> = "ta de ba wo ni xian fangan nan t n x hao ga".split(' ').collect();
        let odd = ["q", "\u{4f60}", "\u{3000}", "''", " ' ", "xia", "ha", "zzz", "\u{e9}"];
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let (mut at_cap, mut several, mut several_at_cap, mut none) = (0, 0, 0, 0);
        for k in 0..20_000 {
            let of_table = k % 4 == 0;
            let n = if k % 32 == 0 { 16 + r.below(24) } else { r.below(9) };
            let mut input = String::new();
            for _ in 0..n {
                match r.below(24) {
                    0 | 1 => input.push('\''),
                    2 if k % 3 == 0 => input.push_str(r.of(&odd)),
                    _ if of_table => input.push_str(r.of(&real)),
                    _ => input.push_str(r.of(&parts)),
                }
            }
            let limit = *r.of(&[1, 2, 8, 64, usize::MAX]);
            let found = if of_table {
                compare(&input, &|p| full.contains(p) || abbr_symbols(p).is_some(), &|p| started.contains(p), limit)
            } else {
                compare(&input, &|p| small.contains(p), &|p| small_tail.contains(p), limit)
            };
            let runs = segment::runs_of(&input).len();
            at_cap += usize::from(found == MAX_GENERATED);
            several += usize::from(runs > 1);
            several_at_cap += usize::from(runs > 1 && found == MAX_GENERATED);
            none += usize::from(found == 0 && runs > 0);
        }
        assert!(at_cap >= 300 && several >= 2_000 && several_at_cap >= 200 && none >= 200, "inputs: {at_cap} at the cap, {several} of several runs, {several_at_cap} both, {none} with letters and no cut");
    }

    /// A line as `Frontend::ranked_norm` gives it, the penalties as bits.
    fn keys(ranked: Vec<(Vec<String>, Vec<Unit>)>) -> Vec<(Vec<String>, Vec<UnitKey>)> {
        ranked.into_iter().map(|(pieces, units)| (pieces, units.iter().map(UnitKey::of).collect())).collect()
    }

    #[test]
    fn the_ranked_segmentations_are_those_of_the_copy() {
        let (index, inventory) = crate::pinyin::decode::tests::index();
        let mut r = Rng(0x2545_f491_4f6c_dd1d);
        let (mut lines, mut two, mut one_piece_more, mut abbreviated, mut unfinished, mut none) = (0, 0, 0, 0, 0, 0);
        for setting in 0..4 {
            // One front end each: a shared cache of units would answer the second version with what the first one read.
            let front = |fuzzy, partial| {
                let mut f = Frontend::new(index, 16, false);
                (f.fuzzy, f.partial) = (fuzzy, partial);
                f
            };
            let (a, b) = (front(setting & 1 == 0, setting & 2 == 0), front(setting & 1 == 0, setting & 2 == 0));
            for k in 0..40 {
                let mut line = String::new();
                while line.len() < 48 {
                    match r.below(14) {
                        0 => line.push('\''),
                        1 | 2 => line.push_str(r.of(&["x", "zh", "n", "g", "s", "y", "w"])),
                        3 | 4 => line.push_str(r.of(&["xian", "fangan", "nanan", "jia", "tiane", "ta", "de", "wo"])),
                        5 if k % 5 == 0 => line.push_str(r.of(&["v", "i", "uu"])),
                        _ => line.push_str(r.of(inventory)),
                    }
                }
                line.truncate(48);
                // The line as it is typed, a letter at a time at first and then a few at a time.
                let mut typed = 1;
                while typed <= line.len() {
                    let norm = normalize(&line[..typed]);
                    let (x, y) = both(|| a.ranked_norm(index, &norm), || b.ranked_norm_by_copy(index, &norm));
                    let (x, y) = (keys(x), keys(y));
                    assert!(x == y, "{} bytes, fuzzy {}, partial {}: {} and {} segmentations", norm.len(), a.fuzzy, a.partial, x.len(), y.len());
                    lines += 1;
                    two += usize::from(y.len() > 1);
                    one_piece_more += usize::from(y.iter().any(|(p, _)| p.len() > y[0].0.len()));
                    abbreviated += usize::from(y.iter().any(|(_, u)| u.iter().any(|u| matches!(u, UnitKey::Abbr(_)))));
                    unfinished += usize::from(y.iter().any(|(p, _)| b.read_unit(index, p.last().unwrap(), false).is_none()));
                    none += usize::from(y.is_empty());
                    typed += if typed < 14 { 1 } else { 1 + r.below(7) };
                }
            }
        }
        assert!(
            lines >= 2_000 && two >= 200 && one_piece_more >= 50 && abbreviated >= 200 && unfinished >= 100 && none >= 50,
            "{lines} lines: {two} with several segmentations, {one_piece_more} with one a piece longer, {abbreviated} with an abbreviation, {unfinished} with an unfinished end, {none} without any"
        );
    }

    /// Of two cuts with as many pieces and abbreviations, the one whose end is a finished syllable is first, also when the other was found first. The
    /// lexicon here lacks `a`: `fanga` is `fang` and the start of `an`, or `fan` and `ga`. With the shipped syllables: `na nan o` before `nan a no`.
    #[test]
    fn an_unfinished_end_ranks_behind_a_finished_one() {
        let lex = crate::Lexicon::parse("\u{3108}\u{3124} \u{65b9} -1.0\n\u{3108}\u{3122} \u{756a} -1.0\n\u{310d}\u{311a} \u{560e} -1.0\n\u{3122} \u{5b89} -1.0\n").unwrap();
        let index = PatternIndex::new(&lex);
        let (a, b) = (Frontend::new(&index, 16, false), Frontend::new(&index, 16, false));
        let (x, y) = both(|| a.ranked_norm(&index, "fanga"), || b.ranked_norm_by_copy(&index, "fanga"));
        let pieces = |r: &[(Vec<String>, Vec<Unit>)]| r.iter().map(|(p, _)| p.join(" ")).collect::<Vec<_>>();
        assert!(pieces(&y)[..2] == ["fan ga", "fang a"], "the first two of {}", y.len());
        assert!(keys(x) == keys(y));
        let (index, _) = crate::pinyin::decode::tests::index();
        let (a, b) = (Frontend::new(index, 16, false), Frontend::new(index, 16, false));
        let (x, y) = both(|| a.ranked_norm(index, "nanano"), || b.ranked_norm_by_copy(index, "nanano"));
        let at = |c: &str| pieces(&y).iter().position(|p| p == c).unwrap_or_else(|| panic!("a cut is missing from {}", y.len()));
        assert!(at("na nan o") < at("nan a no"), "the order of two cuts");
        assert!(keys(x) == keys(y));
    }

    /// The copy builds every cut of a long line of short syllables, and the two still agree on the one that is used.
    #[test]
    fn a_long_line_reaches_the_cap() {
        let (index, _) = crate::pinyin::decode::tests::index();
        let line = "tadebawoni".repeat(4) + "h";
        let (a, b) = (Frontend::new(index, 16, false), Frontend::new(index, 16, false));
        let is_syl = |p: &str| b.read_unit(index, p, false).is_some();
        let is_tail = |p: &str| b.read_unit(index, p, true).is_some();
        assert_eq!(compare(&line, &is_syl, &is_tail, SEGMENTATIONS_RANKED), MAX_GENERATED);
        let (x, y) = both(|| a.ranked_norm(index, &line), || b.ranked_norm_by_copy(index, &line));
        let (x, y) = (keys(x), keys(y));
        assert!(x == y);
        assert_eq!(y[0].0.len(), 21, "one piece a syllable");
    }
}
