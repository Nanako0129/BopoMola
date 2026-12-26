//! A pinyin line in, candidates out, through an engine's own lexicon and models (`Engine::decode_pattern`, `pattern_words`,
//! `rerank_pattern`). Adapted from `alstonhsiao/BopoMola-pinyin` by Alston Hsiao (Apache-2.0).
use super::abbr::abbr_symbols;
use super::segment::{cuts_tail, pieces_of, runs_of, MAX_SYLLABLE};
use super::tolerant::{completions, typo_variants};
use super::zhuyin::{syllables, to_zhuyin};
use crate::engine::Engine;
use crate::pattern::{PatternIndex, Unit, MAX_PATTERN_LEN};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Segmentations tried per line.
pub const SEGMENTATIONS: usize = 8;
/// Segmentations generated before they are ranked and cut to `SEGMENTATIONS`.
pub const SEGMENTATIONS_RANKED: usize = 64;

/// One candidate decoded from a segmentation of the input. Holds input text: no `Debug`.
pub struct Decoded {
    /// The engine's n-gram path score (`Engine::decode_pattern`), before reranking.
    pub score: f64,
    /// The decoded text.
    pub text: String,
    /// The pinyin pieces of the segmentation that produced this candidate.
    pub reading: Vec<String>,
}

/// A lexicon word that can be picked for the start of the input. Holds input text: no `Debug`.
pub struct PrefixWord {
    pub word: String,
    /// The word's capped lexicon score (`Engine::pattern_words`).
    pub score: f64,
    /// Bytes of the normalized line (`normalize`) the word covers, from its start: the pieces it spans plus the separators before them.
    /// The rest of the input is `normalize(line)[letters..]`.
    pub letters: usize,
}

/// One candidate decoded from a segmentation of the input, with word segmentation and learned-boost flag
/// for pinyin-mode learning (`engine/pinyin_mode.rs`). Holds input text: no `Debug`.
pub(crate) struct DecodedPath {
    pub score: f64,
    pub text: String,
    pub reading: Vec<String>,
    /// Words of the path, each carrying its winning toned Bopomofo lexicon reading.
    pub words: Vec<crate::engine::PatternWord>,
    /// Byte spans `(start, end)` in `normalize(line)` for each piece in `reading`.
    pub byte_spans: Vec<(usize, usize)>,
    pub boosted: bool,
}

/// A lexicon word for the start of the input together with its winning toned Bopomofo lexicon reading.
/// Holds input text: no `Debug`.
#[derive(Clone)]
pub(crate) struct PrefixWordReading {
    pub word: String,
    pub score: f64,
    pub letters: usize,
    pub reading: Vec<String>,
}

/// Byte spans `(start, end)` of each piece in `norm` (walking `norm`, skipping `'` and whitespace before each piece).
pub(crate) fn piece_byte_spans(norm: &str, pieces: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(pieces.len());
    let mut pos = 0usize;
    for piece in pieces {
        let rest = norm[pos..].trim_start_matches(|c: char| c == '\'' || c.is_whitespace());
        let start = norm.len() - rest.len();
        let end = start + piece.len();
        out.push((start, end));
        pos = end;
    }
    out
}

/// The pinyin front end's settings and the syllable inventory of one lexicon. Holds no engine: every call takes the engine to decode with,
/// so the engine may own its front end (pinyin mode) or the front end may sit next to an engine (the `pinyin` crate's `Decoder`).
pub struct Frontend {
    /// N-best paths decoded per segmentation (`Engine::decode_pattern`).
    pub k: usize,
    /// Move the small model's choice to the front (`Engine::rerank_pattern`; nothing happens where the engine makes no rerank jobs).
    pub rerank: bool,
    /// Read every complete syllable through its typo alternatives too (`tolerant::typo_variants`). On by default.
    pub fuzzy: bool,
    /// Let the last piece of the line be an unfinished syllable (`tolerant::completions`). On by default.
    pub partial: bool,
    /// Every pinyin spelling with a lexicon syllable (`zhuyin::syllables` filtered by the pattern index), for `completions`.
    inventory: Vec<String>,
    /// Cache of `(piece_len, piece_bytes, fuzzy, tail) -> unit_of(...)` across the keys of one composition: the pieces overlap, so together they spell
    /// what was typed, and they go with it (`forget_pieces`).
    unit_cache: RefCell<HashMap<(u8, [u8; MAX_SYLLABLE], bool, bool), Option<(Unit, Kind)>>>,
}

/// What a piece of a segmentation was read as, for ranking segmentations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A complete syllable (possibly with typo alternatives, or, last in the line, longer syllables it starts).
    Full,
    /// An unfinished last syllable that is no complete one.
    Partial,
    /// An initial-only abbreviation.
    Abbr,
}

/// The unit for one piece: a complete syllable (`Unit::Full`, or `Unit::AnyOf` with its typo alternatives when `fuzzy`, plus with
/// `tail` the syllables it starts, `completions`), an unfinished last syllable (`tail` only: `Unit::AnyOf` of its completions), or an
/// abbreviation (`Unit::Abbr`). Members are toneless Bopomofo the index knows, each once at its lowest penalty, the typed syllable first.
/// `None` when the piece is none of these.
fn unit_of(index: &PatternIndex, inventory: &[String], piece: &str, fuzzy: bool, tail: bool) -> Option<(Unit, Kind)> {
    let add = |members: &mut Vec<(String, f64)>, py: &str, pen: f64| {
        if let Some(z) = to_zhuyin(py).filter(|z| index.has_toneless(z)) {
            match members.iter_mut().find(|(m, _)| *m == z) {
                Some(m) => m.1 = m.1.min(pen),
                None => members.push((z, pen)),
            }
        }
    };
    let mut members: Vec<(String, f64)> = Vec::new();
    add(&mut members, piece, 0.0);
    let exact = !members.is_empty();
    if exact && fuzzy {
        for (py, pen) in typo_variants(piece) {
            add(&mut members, &py, pen);
        }
    }
    if tail {
        for (py, pen) in completions(piece, inventory, exact) {
            add(&mut members, &py, pen);
        }
    }
    match (members.len(), exact) {
        (0, _) => abbr_symbols(piece).map(|set| (Unit::Abbr(set), Kind::Abbr)),
        (1, true) => Some((Unit::Full(members.remove(0).0), Kind::Full)),
        (_, true) => Some((Unit::AnyOf(members), Kind::Full)),
        (_, false) => Some((Unit::AnyOf(members), Kind::Partial)),
    }
}

/// Trim, lowercase, `ü` -> `v`, keep only a-z, `'` and whitespace.
pub fn normalize(line: &str) -> String {
    let line = line.trim().to_lowercase().replace('ü', "v");
    line.chars().filter(|c| c.is_ascii_lowercase() || *c == '\'' || c.is_whitespace()).collect()
}

impl Frontend {
    /// A front end for the lexicon `index` was built from: the inventory is every `zhuyin::syllables` spelling whose toneless Bopomofo
    /// the index has. `fuzzy` and `partial` start on.
    pub fn new(index: &PatternIndex, k: usize, rerank: bool) -> Frontend {
        let inventory = syllables().into_iter().filter(|py| to_zhuyin(py).is_some_and(|z| index.has_toneless(&z))).collect();
        Frontend { k, rerank, fuzzy: true, partial: true, inventory, unit_cache: RefCell::new(HashMap::new()) }
    }

    /// Drops the pieces read so far and gives their memory back.
    pub(crate) fn forget_pieces(&mut self) {
        self.unit_cache = RefCell::default();
    }

    /// How many pieces are kept.
    #[cfg(test)]
    pub(crate) fn pieces(&self) -> usize {
        self.unit_cache.borrow().len()
    }

    fn read_unit(&self, index: &PatternIndex, p: &str, tail: bool) -> Option<(Unit, Kind)> {
        self.with_unit(index, p, tail, Option::clone)
    }

    /// `f` of the unit of one piece (`unit_of`), from `unit_cache` or put there.
    fn with_unit<T>(&self, index: &PatternIndex, p: &str, tail: bool, f: impl FnOnce(&Option<(Unit, Kind)>) -> T) -> T {
        const UNIT_CACHE_CAP: usize = 4096;
        let bytes = p.as_bytes();
        if bytes.len() > MAX_SYLLABLE {
            return f(&None);
        }
        let mut buf = [0u8; MAX_SYLLABLE];
        buf[..bytes.len()].copy_from_slice(bytes);
        let key = (bytes.len() as u8, buf, self.fuzzy, tail);
        if let Some(hit) = self.unit_cache.borrow().get(&key) {
            return f(hit);
        }
        let got = unit_of(index, &self.inventory, p, self.fuzzy, tail);
        let mut cache = self.unit_cache.borrow_mut();
        if cache.len() >= UNIT_CACHE_CAP {
            cache.retain(|_, v| v.is_some());
            if cache.len() >= UNIT_CACHE_CAP {
                cache.clear();
            }
        }
        f(cache.entry(key).insert_entry(got).get())
    }

    /// True when `piece` is accepted as a complete syllable or abbreviation (`tail == false`), not an unfinished tail only.
    pub(crate) fn is_finished_piece(&self, index: &PatternIndex, piece: &str) -> bool {
        self.read_unit(index, piece, false).is_some()
    }

    /// True when `piece` is accepted as an unfinished trailing piece (`tail == true`).
    pub(crate) fn is_tail_piece(&self, index: &PatternIndex, piece: &str) -> bool {
        self.partial && self.read_unit(index, piece, true).is_some()
    }

    /// What `read_unit` reads `p` as, without a copy of the unit.
    fn kind(&self, index: &PatternIndex, p: &str, tail: bool) -> Option<Kind> {
        self.with_unit(index, p, tail, |got| got.as_ref().map(|(_, kind)| *kind))
    }

    /// The segmentations of an already-normalized `norm` line, as (pieces, units), best first, at most `SEGMENTATIONS`.
    pub(crate) fn ranked_norm(&self, index: &PatternIndex, norm: &str) -> Vec<(Vec<String>, Vec<Unit>)> {
        let partial = self.partial;
        let is_piece = |p: &str| self.kind(index, p, false).is_some();
        let is_tail = |p: &str| partial && self.kind(index, p, true).is_some();
        let runs = runs_of(norm);
        let cuts = cuts_tail(&runs, &is_piece, &is_tail);
        // The cuts share most of their pieces: each (start, length) is read once. The piece that ends the line is the only one read as a tail.
        let end: usize = runs.iter().map(|run| run.len()).sum();
        let mut kinds: Vec<[Option<Kind>; MAX_SYLLABLE + 1]> = vec![[None; MAX_SYLLABLE + 1]; end];
        let mut ranked: Vec<((usize, usize, usize), usize)> = cuts
            .fewest_first(SEGMENTATIONS_RANKED)
            .into_iter()
            .map(|q| {
                let (mut at, mut abbrs, mut partials) = (0usize, 0usize, 0usize);
                for p in pieces_of(&runs, cuts.get(q)) {
                    let next = at + p.len();
                    let kind = *kinds[at][p.len()].get_or_insert_with(|| self.kind(index, p, partial && next == end).expect("the segmenter accepted this piece"));
                    abbrs += usize::from(kind == Kind::Abbr);
                    partials += usize::from(kind == Kind::Partial);
                    at = next;
                }
                ((cuts.get(q).len(), abbrs, partials), q)
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        // Never pad the beam budget with extra-abbreviation splits (`abbrs > best_abbrs`) or
        // long-sentence combinatorial vowel splits (`ji+a`, `mi+an`, `ha+o`). Same-length
        // ambiguities (`fangan` -> `fang'an` vs `fan'gan`) always have `n == best_n`; short inputs
        // (`best_n <= 4`) also keep `n == best_n + 1` (e.g. `xian` vs `xi'an`).
        if let Some(&((best_n, best_abbrs, _), _)) = ranked.first() {
            let max_n = if best_n > 4 { best_n } else { best_n + 1 };
            ranked.retain(|&((n, abbrs, _), _)| abbrs <= best_abbrs && n <= max_n);
        }
        let seg_cap = if ranked.first().is_some_and(|&((n, _, _), _)| n >= 7) { 2 } else { SEGMENTATIONS };
        ranked.truncate(seg_cap);
        ranked
            .into_iter()
            .map(|((n, _, _), q)| {
                pieces_of(&runs, cuts.get(q))
                    .enumerate()
                    .map(|(i, p)| (p.to_string(), self.read_unit(index, p, partial && i + 1 == n).expect("the segmenter accepted this piece").0))
                    .unzip()
            })
            .collect()
    }

    /// The candidates for a whole line, best first: for each of `self.ranked_norm(line)` call `e.decode_pattern_paths(&units, self.k)`
    /// (skipping errors); pool every path, keep each text once at its best score, sorted by score descending (stable; boosted paths win
    /// exact ties). When `self.rerank` is on and the top path is not protected by the learning guard (`e.learn_guard_on() && pool[0].boosted`),
    /// call `e.rerank_pattern` and move the chosen candidate to the front (keeping the rest in order). Empty when nothing segments or decodes.
    pub fn decode(&self, e: &mut Engine, line: &str) -> Vec<Decoded> {
        self.decode_paths(e, line)
            .into_iter()
            .map(|p| Decoded { score: p.score, text: p.text, reading: p.reading })
            .collect()
    }

    /// `decode` keeping each path's units, word segmentation, piece byte spans and boosted flag (for `engine/pinyin_mode.rs`).
    pub(crate) fn decode_paths(&self, e: &mut Engine, line: &str) -> Vec<DecodedPath> {
        let Some(index) = e.pattern_index() else {
            return Vec::new();
        };
        let norm = normalize(line);
        let ranked = self.ranked_norm(&index, &norm);
        self.decode_paths_from_ranked(e, &norm, &ranked)
    }

    pub(crate) fn decode_paths_from_ranked(&self, e: &mut Engine, norm: &str, ranked: &[(Vec<String>, Vec<Unit>)]) -> Vec<DecodedPath> {
        self.decode_paths_from_ranked_impl(e, norm, ranked, None)
    }

    pub(crate) fn decode_paths_from_ranked_cached(
        &self,
        e: &mut Engine,
        norm: &str,
        ranked: &[(Vec<String>, Vec<Unit>)],
        cache: &mut crate::lm::PatternDecodeCache,
    ) -> Vec<DecodedPath> {
        self.decode_paths_from_ranked_impl(e, norm, ranked, Some(cache))
    }

    fn decode_paths_from_ranked_impl(
        &self,
        e: &mut Engine,
        norm: &str,
        ranked: &[(Vec<String>, Vec<Unit>)],
        mut cache: Option<&mut crate::lm::PatternDecodeCache>,
    ) -> Vec<DecodedPath> {
        let mut pool: Vec<DecodedPath> = Vec::new();
        for (pieces, units) in ranked {
            let paths = match cache.as_deref_mut() {
                Some(c) => e.decode_pattern_paths_cached(units, self.k, c),
                None => e.decode_pattern_paths(units, self.k),
            };
            let Ok(paths) = paths else {
                continue;
            };
            let byte_spans = piece_byte_spans(norm, pieces);
            for p in paths {
                pool.push(DecodedPath {
                    score: p.score,
                    text: p.text,
                    reading: pieces.clone(),
                    words: p.words,
                    byte_spans: byte_spans.clone(),
                    boosted: p.boosted,
                });
            }
        }
        pool.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.boosted.cmp(&a.boosted))
        });
        let mut seen: HashSet<String> = HashSet::new();
        pool.retain(|p| seen.insert(p.text.clone()));
        if self.rerank && !(e.learn_guard_on() && pool.first().is_some_and(|p| p.boosted)) {
            let cands: Vec<(String, f64)> = pool.iter().map(|p| (p.text.clone(), p.score)).collect();
            if let Some(idx) = e.rerank_pattern(&cands) {
                if idx < pool.len() {
                    pool[..=idx].rotate_right(1);
                }
            }
        }
        pool
    }

    /// Lexicon words for the start of `line`, at most `max`, from the best segmentation (`self.ranked(line)[0]`; none -> empty):
    /// for `n` from `min(MAX_PATTERN_LEN, units.len())` down to 1 (longest words first): take `e.pattern_words(&units[..n], max)`
    /// and append those whose `word` is not already in the result, with `letters` = the byte offset in `normalize(line)` just after the
    /// `n`th piece (walk the normalized line: before each piece skip `'` and whitespace, then advance by the piece's length). Stop once
    /// the result has `max` words.
    pub fn prefix_words(&self, e: &mut Engine, line: &str, max: usize) -> Vec<PrefixWord> {
        self.prefix_words_with_readings(e, line, max)
            .into_iter()
            .map(|w| PrefixWord { word: w.word, score: w.score, letters: w.letters })
            .collect()
    }

    /// `prefix_words` also returning each word's winning toned Bopomofo lexicon reading (for `engine/pinyin_mode.rs`).
    pub(crate) fn prefix_words_with_readings(&self, e: &mut Engine, line: &str, max: usize) -> Vec<PrefixWordReading> {
        let Some(index) = e.pattern_index() else {
            return Vec::new();
        };
        let norm = normalize(line);
        let ranked = self.ranked_norm(&index, &norm);
        let Some((pieces, units)) = ranked.first() else { return Vec::new() };
        self.prefix_words_from_best(e, &norm, pieces, units, max)
    }

    pub(crate) fn prefix_words_from_best(
        &self,
        e: &mut Engine,
        norm: &str,
        pieces: &[String],
        units: &[Unit],
        max: usize,
    ) -> Vec<PrefixWordReading> {
        let byte_spans = piece_byte_spans(norm, pieces);
        let mut out: Vec<PrefixWordReading> = Vec::new();
        for n in (1..=MAX_PATTERN_LEN.min(units.len())).rev() {
            let words = e.pattern_words_with_readings(&units[..n], max);
            if words.is_empty() {
                continue;
            }
            let letters = byte_spans[n - 1].1;
            for (word, score, reading) in words {
                if out.len() >= max {
                    return out;
                }
                if out.iter().any(|w| w.word == word) {
                    continue;
                }
                out.push(PrefixWordReading { word, score, letters, reading });
            }
        }
        out
    }
}

#[cfg(test)]
mod segment_by_copy;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinyin::tolerant::{DELTA_EXTEND, DELTA_NG, DELTA_PARTIAL};
    use std::path::Path;
    use std::sync::OnceLock;

    pub(super) fn index() -> &'static (PatternIndex, Vec<String>) {
        static I: OnceLock<(PatternIndex, Vec<String>)> = OnceLock::new();
        I.get_or_init(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
            let lex = crate::engine::load_lexicon(&dir).expect("lexicon");
            let index = PatternIndex::new(&lex);
            let inventory = Frontend::new(&index, 1, false).inventory;
            (index, inventory)
        })
    }

    fn unit(piece: &str, fuzzy: bool, tail: bool) -> Option<(Unit, Kind)> {
        let (index, inventory) = index();
        unit_of(index, inventory, piece, fuzzy, tail)
    }

    #[test]
    fn complete_syllables_and_typos() {
        assert_eq!(unit("min", false, false), Some((Unit::Full("ㄇㄧㄣ".into()), Kind::Full)));
        assert_eq!(
            unit("min", true, false),
            Some((Unit::AnyOf(vec![("ㄇㄧㄣ".into(), 0.0), ("ㄇㄧㄥ".into(), DELTA_NG)]), Kind::Full))
        );
        // No rule applies: still a plain `Full`.
        assert_eq!(unit("guo", true, false), Some((Unit::Full("ㄍㄨㄛ".into()), Kind::Full)));
        // Abbreviations are never fuzzy or unfinished.
        assert_eq!(unit("x", true, true), Some((Unit::Abbr(vec!['ㄒ']), Kind::Abbr)));
        assert_eq!(unit("zh", true, true), Some((Unit::Abbr(vec!['ㄓ']), Kind::Abbr)));
    }

    #[test]
    fn unfinished_last_syllable() {
        // Only the last piece may be unfinished.
        assert_eq!(unit("zhon", true, false), None);
        assert_eq!(unit("zhon", true, true), Some((Unit::AnyOf(vec![("ㄓㄨㄥ".into(), DELTA_PARTIAL)]), Kind::Partial)));
        // A complete syllable that starts longer ones: itself first at no penalty, then its completions.
        let Some((Unit::AnyOf(m), Kind::Full)) = unit("qi", false, true) else { panic!("qi as the last piece") };
        assert_eq!(m[0], ("ㄑㄧ".to_string(), 0.0));
        assert!(m.contains(&("ㄑㄧㄥ".to_string(), DELTA_EXTEND)) && m.contains(&("ㄑㄧㄢ".to_string(), DELTA_EXTEND)));
        // `min` is both a typo of `ming` and its prefix: the smaller penalty wins.
        let Some((Unit::AnyOf(m), _)) = unit("min", true, true) else { panic!("min as the last piece") };
        assert!(m.contains(&("ㄇㄧㄥ".to_string(), DELTA_NG.min(DELTA_EXTEND))));
        assert_eq!(m.iter().filter(|(z, _)| z == "ㄇㄧㄥ").count(), 1);
    }

    #[test]
    fn unit_cache_stays_bounded_on_invalid_substrings() {
        let (idx, _) = index();
        let front = Frontend::new(idx, 8, false);
        // Feed > 4,500 distinct invalid 4-letter substrings across repeated lookups.
        let mut count = 0usize;
        'outer: for a in b'q'..=b'z' {
            for b in b'q'..=b'z' {
                for c in b'q'..=b'z' {
                    for d in b'q'..=b'z' {
                        let s = [a, b, c, d];
                        let p = std::str::from_utf8(&s).unwrap();
                        assert!(front.read_unit(idx, p, false).is_none());
                        count += 1;
                        if count >= 4600 {
                            break 'outer;
                        }
                    }
                }
            }
        }
        assert!(front.unit_cache.borrow().len() <= 4096, "unit_cache grew unbounded: {}", front.unit_cache.borrow().len());
    }
}
