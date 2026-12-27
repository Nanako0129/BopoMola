//! Cutting a continuous pinyin string into syllables.

/// The longest pinyin syllable, in letters (`zhuang`, `shuang`, `chuang`).
pub const MAX_SYLLABLE: usize = 6;

/// At most this many complete segmentations are generated before sorting (guards against exponential input).
pub const MAX_GENERATED: usize = 2000;

/// Every way to cut `input` into syllables that `is_syl` accepts, best first, at most `limit` of them.
///
/// - `input` is lowercase ASCII letters with optional `'` and space characters; both `'` and space are forced boundaries and never part of a
///   syllable (`"xi'an"` can only be `["xi", "an"]`). Leading, trailing and repeated separators are ignored.
/// - A syllable is a run of 1..=`MAX_SYLLABLE` letters with `is_syl(run)` true.
/// - Order: fewer syllables first; among the same count, the cut found first by a depth-first search that tries the **longest** syllable at each
///   position first (so `"xian"` gives `["xian"]` before `["xi", "an"]`, and `"fangan"` gives `["fang", "an"]` before `["fan", "gan"]`).
/// - Generate at most `MAX_GENERATED` complete cuts (in that DFS order), then stable-sort by syllable count and keep `limit`.
/// - Prune positions from which the end cannot be reached (compute reachability right to left first) so the search does not explode on
///   long unsegmentable input.
/// - An empty input, an input with no separator-free letters, or one that cannot be fully cut returns an empty vector.
pub fn segmentations(input: &str, is_syl: &dyn Fn(&str) -> bool, limit: usize) -> Vec<Vec<String>> {
    segmentations_tail(input, is_syl, &|_| false, limit)
}

/// `segmentations`, where the last piece of the whole input may also be a run that `is_tail` accepts (an unfinished syllable while
/// typing, docs/spec/pinyin.md §2); every other piece must satisfy `is_syl`. Same order and limits as `segmentations`.
pub fn segmentations_tail(input: &str, is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool, limit: usize) -> Vec<Vec<String>> {
    let runs = runs_of(input);
    let cuts = cuts_tail(&runs, is_syl, is_tail);
    cuts.fewest_first(limit).into_iter().map(|q| pieces_of(&runs, cuts.get(q)).map(str::to_string).collect()).collect()
}

/// The separator-free runs of `input`, in order; none of them is empty.
pub(super) fn runs_of(input: &str) -> Vec<&str> {
    input.split(|c: char| c == '\'' || c.is_whitespace()).filter(|s| !s.is_empty()).collect()
}

/// The pieces of one cut of `runs`; `lens` are their lengths in bytes (`Cuts::get`).
pub(super) fn pieces_of<'s>(runs: &'s [&'s str], lens: &'s [u8]) -> impl Iterator<Item = &'s str> + 's {
    let (mut run, mut at) = (0usize, 0usize);
    lens.iter().map(move |&l| {
        if at == runs[run].len() {
            (run, at) = (run + 1, 0);
        }
        at += usize::from(l);
        &runs[run][at - usize::from(l)..at]
    })
}

/// Cuts of a line, each as the lengths in bytes of its pieces, all in one buffer: a line has up to `MAX_GENERATED` of them and only a few become text.
/// Holds the shape of the input: no `Debug`.
#[derive(Default)]
pub(super) struct Cuts {
    lens: Vec<u8>,
    /// Where each cut ends in `lens`.
    ends: Vec<usize>,
}

// A piece's length is kept in one byte, and no piece is longer than `MAX_SYLLABLE`.
const _: () = assert!(MAX_SYLLABLE <= u8::MAX as usize);

impl Cuts {
    fn len(&self) -> usize {
        self.ends.len()
    }

    /// The lengths of cut `q`'s pieces.
    pub(super) fn get(&self, q: usize) -> &[u8] {
        let from = q.checked_sub(1).map_or(0, |p| self.ends[p]);
        &self.lens[from..self.ends[q]]
    }

    /// The cut whose pieces were just added to `lens` is complete.
    fn close(&mut self) {
        self.ends.push(self.lens.len());
    }

    /// At most `limit` cuts, fewer pieces first, those of the same count in the order they were found.
    pub(super) fn fewest_first(&self, limit: usize) -> Vec<usize> {
        let mut order: Vec<(usize, usize)> = (0..self.len()).map(|q| (self.get(q).len(), q)).collect();
        order.sort_unstable(); // no two are equal
        order.truncate(limit);
        order.into_iter().map(|(_, q)| q).collect()
    }
}

/// The cuts of a line's `runs`, at most `MAX_GENERATED`: a cut of every run, the last run's changing fastest. None when a run cannot be cut.
pub(super) fn cuts_tail(runs: &[&str], is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool) -> Cuts {
    let never = |_: &str| false;
    let mut per_run: Vec<Cuts> = Vec::with_capacity(runs.len());
    for (k, run) in runs.iter().enumerate() {
        let tail: &dyn Fn(&str) -> bool = if k + 1 == runs.len() { is_tail } else { &never };
        let cuts = cut_run(run, is_syl, tail);
        if cuts.len() == 0 {
            return cuts;
        }
        per_run.push(cuts);
    }
    if per_run.len() < 2 {
        return per_run.pop().unwrap_or_default();
    }
    let mut out = Cuts::default();
    let mut pick = vec![0usize; per_run.len()];
    while out.len() < MAX_GENERATED {
        for (cuts, &q) in per_run.iter().zip(&pick) {
            out.lens.extend_from_slice(cuts.get(q));
        }
        out.close();
        let Some(k) = (0..per_run.len()).rev().find(|&k| pick[k] + 1 < per_run[k].len()) else { break };
        pick[k] += 1;
        pick[k + 1..].fill(0);
    }
    out
}

/// Every way to cut one separator-free run into syllables that `is_syl` accepts (the run's last piece: `is_syl` or `is_tail`),
/// longest-first DFS order, at most `MAX_GENERATED`.
fn cut_run(run: &str, is_syl: &dyn Fn(&str) -> bool, is_tail: &dyn Fn(&str) -> bool) -> Cuts {
    #[cfg(test)]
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
    let mut out = Cuts::default();
    if !reach[0] {
        return out;
    }

    fn dfs(i: usize, reach: &[bool], ok_tab: &[[bool; MAX_SYLLABLE + 1]], cur: &mut Vec<u8>, out: &mut Cuts) {
        if out.len() >= MAX_GENERATED {
            return;
        }
        let n = ok_tab.len();
        if i == n {
            out.lens.extend_from_slice(cur);
            out.close();
            return;
        }
        for l in (1..=MAX_SYLLABLE.min(n - i)).rev() {
            if reach[i + l] && ok_tab[i][l] {
                cur.push(l as u8);
                dfs(i + l, reach, ok_tab, cur, out);
                cur.pop();
            }
        }
    }

    dfs(0, &reach, &ok_tab, &mut Vec::new(), &mut out);
    out
}

// Tests: how many runs `cut_run` has walked on this thread.
#[cfg(test)]
thread_local! { pub(super) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
mod tests {
    use super::*;

    /// A small syllable set standing in for real pinyin.
    fn syl(s: &str) -> bool {
        [
            "xi", "an", "xian", "fang", "fan", "gan", "a", "ni", "hao", "wo", "men", "zhong", "guo", "ren", "e", "n", "ge", "na", "nan",
            "ji", "jin", "tian", "ti", "ia", "i",
        ]
        .contains(&s)
    }

    fn seg(s: &str, limit: usize) -> Vec<Vec<&'static str>> {
        segmentations(s, &syl, limit).into_iter().map(|v| v.into_iter().map(|x| &*Box::leak(x.into_boxed_str())).collect()).collect()
    }

    #[test]
    fn longest_first_and_fewest_syllables() {
        assert_eq!(seg("xian", 10)[0], vec!["xian"]);
        assert!(seg("xian", 10).contains(&vec!["xi", "an"]));
        assert_eq!(seg("fangan", 10)[0], vec!["fang", "an"]);
        assert_eq!(seg("fangan", 10)[1], vec!["fan", "gan"]);
        assert_eq!(seg("nihao", 10)[0], vec!["ni", "hao"]);
        assert_eq!(seg("womenzhongguoren", 10)[0], vec!["wo", "men", "zhong", "guo", "ren"]);
    }

    #[test]
    fn separators_force_boundaries() {
        assert_eq!(seg("xi'an", 10)[0], vec!["xi", "an"]);
        assert!(!seg("xi'an", 10).contains(&vec!["xian"]));
        assert_eq!(seg("ni hao", 10)[0], vec!["ni", "hao"]);
        assert_eq!(seg("  ni''hao ", 10), seg("ni hao", 10));
    }

    #[test]
    fn limit_and_sorting() {
        let all = seg("jintian", 100);
        for w in all.windows(2) {
            assert!(w[0].len() <= w[1].len());
        }
        assert_eq!(all[0], vec!["jin", "tian"]);
        assert_eq!(seg("jintian", 1).len(), 1);
    }

    /// The walk tries pieces of at most `MAX_SYLLABLE` letters and keeps a length in one byte: a syllable or an abbreviation longer than that would
    /// never be found, and nothing else would say so.
    #[test]
    fn every_syllable_and_abbreviation_fits_a_piece() {
        use crate::pinyin::{abbr::abbr_symbols, zhuyin::syllables};
        let all = syllables();
        assert!(all.len() > 400, "the syllable table is there ({})", all.len());
        let longest = all.iter().map(String::len).max().unwrap();
        assert!(longest <= MAX_SYLLABLE, "a syllable of {longest} letters");
        // The abbreviations, found by asking for every string of up to four letters: they are one or two letters long.
        let mut words = vec![String::new()];
        let mut of_length = [0usize; 5];
        for n in of_length.iter_mut().skip(1) {
            words = words.iter().flat_map(|w| ('a'..='z').map(move |c| format!("{w}{c}"))).collect();
            *n = words.iter().filter(|w| abbr_symbols(w).is_some()).count();
        }
        assert_eq!(of_length, [0, 20, 3, 0, 0], "abbreviations by length");
    }

    #[test]
    fn nothing_to_cut() {
        assert!(seg("", 10).is_empty());
        assert!(seg("' '", 10).is_empty());
        assert!(seg("xyz", 10).is_empty());
        assert!(seg("nihaoq", 10).is_empty());
    }

    #[test]
    fn tail_piece_only_at_the_end() {
        let tail = |p: &str| ["zho", "zhon", "xia"].contains(&p);
        let seg_t = |s: &str| segmentations_tail(s, &syl, &tail, 10);
        assert_eq!(seg_t("womenzhon")[0], vec!["wo", "men", "zhon"]);
        assert!(seg("womenzhon", 10).is_empty());
        // Not accepted in the middle, nor at the end of an earlier run.
        assert!(seg_t("zhonguo").is_empty());
        assert!(seg_t("zhon guo").is_empty());
        assert_eq!(seg_t("guo zhon")[0], vec!["guo", "zhon"]);
        // A complete syllable still cuts as before.
        assert_eq!(seg_t("nihao"), seg("nihao", 10));
    }

    #[test]
    fn long_unsegmentable_input_is_fast() {
        let s = "a".repeat(60) + "q";
        assert!(seg(&s, 10).is_empty());
        let t = "nanan".repeat(12);
        assert!(!seg(&t, 5).is_empty());
    }

    #[test]
    fn unicode_whitespace_and_non_ascii_and_long_unique_runs() {
        assert_eq!(seg("ni\u{3000}hao", 10), seg("ni hao", 10));
        assert_eq!(seg("ni\thao\nwo", 10), seg("ni hao wo", 10));
        assert!(seg("ni你hao", 10).is_empty());
        // 1,000 space-separated unique-cut runs append in-place in linear time without quadratic cloning.
        let many = vec!["hao"; 1000].join(" ");
        let got = seg(&many, 10);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].len(), 1000);
    }
}
