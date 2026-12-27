//! The two values the decoders ask of every entry of a one-syllable reading, worked out once when a model is loaded (docs/spec/decoder.md §5): its
//! reading term (`ReadingDecode::term`) and its word's model id (`CappedLexicon::model_id`). Both depend on the lexicon, the packs and the model
//! alone, and both take a search of a whole word list by string, which one key can need for thousands of characters.
use crate::lm::LmStartupView;
use crate::mmap::AnonBuf;
use crate::reading::ReadingDecode;
use crate::{LexStartupView, WordBuf};

/// In `OneSyllable::ids`: the word has no model id.
const NO_ID: u32 = u32::MAX;

/// Built by `CappedLexicon::with_one_syllable` for the one `CappedLexicon` that owns it, and read by entry position. Positions are the capped lexicon's:
/// inside a reading its entries stand in the order of their capped scores, which need not be the order of the plain lexicon.
pub(crate) struct OneSyllable {
    /// Every one-syllable reading: its first entry position, how many entries it has, and the place of the first of them in the numbering that `terms`
    /// and `ids` use. By position.
    at: Vec<(u32, u32, u32)>,
    /// (place, term) of the terms that are not +0.0, by place. Nearly every term is.
    terms: Vec<(u32, f64)>,
    /// The model id by place, or `NO_ID`. Outside the heap: a block of this size that stays there takes a hole the load left, and what a key later asks for
    /// then grows the heap by several times the size of the table.
    ids: AnonBuf<u32>,
}

#[cfg(test)]
impl PartialEq for OneSyllable {
    fn eq(&self, other: &OneSyllable) -> bool {
        self.at == other.at && self.terms == other.terms && self.ids[..] == other.ids[..]
    }
}

impl OneSyllable {
    /// `word_at` gives the word at a position of the capped lexicon; the readings, the scores a term is made of and the words' best scores are those of the
    /// plain one, `lv`. `forced`: the words the decoders give no model id (`CappedLexicon::is_pack`).
    /// `None` when the system has no memory for the ids; the decoders then work the values out.
    pub(crate) fn build<'l>(
        lv: &LexStartupView<'l>,
        mv: &LmStartupView<'_>,
        rd: &ReadingDecode,
        word_at: impl Fn(usize) -> WordBuf<'l>,
        forced: impl Fn(&str) -> bool,
    ) -> Option<OneSyllable> {
        let model_id = |w: &str| if forced(w) { NO_ID } else { mv.word_id(w).unwrap_or(NO_ID) };
        let readings = lv.single_readings();
        let n: usize = readings.iter().map(|(_, range)| range.len()).sum();
        let mut at = Vec::with_capacity(readings.len());
        let mut ids = AnonBuf::<u32>::try_new_zeroed(n)?;
        // The single characters: (character, place, its score under this reading). A character's score is its first row's, as `Lexicon::syllable_score` has it.
        let mut chars: Vec<(char, u32, f64)> = Vec::with_capacity(n);
        let mut scores: Vec<(char, f64)> = Vec::new();
        let mut place = 0usize;
        for (_, range) in &readings {
            at.push((range.start as u32, range.len() as u32, place as u32));
            scores.clear();
            for p in range.clone() {
                let (w, score) = lv.entry(p);
                if let Some(c) = only_char(&w).filter(|c| scores.iter().all(|(seen, _)| seen != c)) {
                    scores.push((c, score));
                }
            }
            for p in range.clone() {
                let w = word_at(p);
                match only_char(&w) {
                    Some(c) => {
                        let score = scores.iter().find(|(seen, _)| *seen == c).expect("capping keeps the entries of a reading").1;
                        chars.push((c, place as u32, score));
                    }
                    // Its term is 0 (`ReadingDecode::term`).
                    None => ids[place] = model_id(&w),
                }
                place += 1;
            }
        }
        // Each character's best score and model id are looked up once, for all its readings.
        chars.sort_unstable_by_key(|&(c, place, _)| (c, place));
        let lex = lv.lex();
        let mut terms = Vec::new();
        let mut buf = [0u8; 4];
        for same in chars.chunk_by(|a, b| a.0 == b.0) {
            let w: &str = same[0].0.encode_utf8(&mut buf);
            let (best, id) = (lv.best_word_score(w), model_id(w));
            for &(_, place, score) in same {
                // The readings were numbered in this order.
                let reading = at.partition_point(|&(_, _, first)| first <= place) - 1;
                let term = rd.term_of(lex, &lex.syl_names()[readings[reading].0 as usize], w, score, best);
                if term.to_bits() != 0.0f64.to_bits() {
                    terms.push((place, term));
                }
                ids[place as usize] = id;
            }
        }
        terms.sort_unstable_by_key(|&(place, _)| place);
        terms.shrink_to_fit();
        at.sort_unstable();
        Some(OneSyllable { at, terms, ids })
    }

    /// How many entries it holds.
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    fn place(&self, pos: usize) -> Option<usize> {
        let i = self.at.partition_point(|&(from, _, _)| from as usize <= pos);
        let &(from, n, first) = self.at.get(i.checked_sub(1)?)?;
        let k = pos - from as usize;
        (k < n as usize).then(|| first as usize + k)
    }

    /// The reading term of the entry at `pos`; `None` when that is not an entry of a one-syllable reading.
    pub(crate) fn term(&self, pos: usize) -> Option<f64> {
        let place = self.place(pos)? as u32;
        Some(self.terms.binary_search_by_key(&place, |&(p, _)| p).map_or(0.0, |i| self.terms[i].1))
    }

    /// The model id of the word of the entry at `pos` (`Some(None)`: it has none); `None` when that is not an entry of a one-syllable reading.
    pub(crate) fn id(&self, pos: usize) -> Option<Option<u32>> {
        let id = self.ids[self.place(pos)?];
        Some((id != NO_ID).then_some(id))
    }
}

/// The character of a one-character word.
fn only_char(w: &str) -> Option<char> {
    let mut cs = w.chars();
    cs.next().filter(|_| cs.next().is_none())
}

#[cfg(test)]
thread_local! {
    /// How many uses `check_use` has compared on this thread.
    static CHECKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Unit tests: the decoders work out again every value they take from the table (`CappedLexicon::term_at`, `model_id_at`), and `same` says whether it is
/// the same. Always on in those builds; a test that relies on it asserts that the count went up.
#[cfg(test)]
pub(crate) fn check_use(same: bool, what: &str) {
    assert!(same, "the {what} read from the table is not the one worked out at its use");
    CHECKED.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
mod tests;
