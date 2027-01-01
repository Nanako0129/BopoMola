//! S3a key engine (docs/spec/keys-and-composition.md §4.1): key events in, preedit / commit / candidates out.
//! R2: no input text in errors or panics; types holding input text do not derive Debug.

use crate::colloquial::{self, Colloquial, ColloquialTable};
use crate::learn::{context_key, is_single, digit_of, last_chars, english_of, english_or_space, is_han, is_space_unit, fine_key, mid_key, local_day, newword_score, next_key, record_key, Learner, Level, Record, EN_PREFIX, NEXT_PREFIX, SENTINEL, NEWWORD, NEWWORD_BREAK, NEWWORD_DIGITS, NEWWORD_MAX, NEWWORD_MIN, NEWWORD_SHADOW, PREV_MIN, PUNCT_PREFIX};
use crate::learn_store::{LearnStore, Opened, StoreError, JOURNAL_MAX};
use crate::user_store::UserStore;
use crate::user_words::Toneless;
use crate::predict::{
    abbr_cuts, predict_capped_with_scratch, predict_digits_capped_with_scratch, predict_english_capped_with_scratch, predict_next_word, reading_matches_in, ScanScratch,
    unit_of_syllable, DigitWords, Mode, Unit,
};
use crate::fuzzy::{FUZZY_ADJACENT, FUZZY_ALL, FUZZY_ONE_SYM, FUZZY_SOUND};
use crate::lm::{decode_segment_fuzzy, decode_segment_fuzzy_cached, decode_segment_pattern_flagged, decode_segment_toneless, decode_segment_toneless_cached, toneless_to_scored, history, pool_order, rerank_pool_among, fuzzy_path, CappedLexicon, DecodedWord, Demote, End, Learn, Lm, Profile, RecurGrams, Scored, ScoredToneless, Scoring, Sinit, SinitLayer, TonelessDecodeCache, WordBoost, WordBoostRow, ZhuyinDecodeCache, LEARN_EPS, PATTERN_READINGS};
use crate::load_derived::{LoadDerived, LoadDerivedError};
use crate::trigram::TriMemo;
use crate::digits::DigitTable;
use crate::english_case::{parse_keep_lower_bulk, KeepLowerSet};
use crate::english_next::EnglishTable;
use crate::mixed::MixedTable;
use crate::symbols::SymbolMenu;
mod auto_english;
pub use auto_english::AutoEvent;
use crate::english_auto::{AutoTable, Params as AutoParams};
mod digit_layer;
#[cfg(test)]
mod kept_clear_tests;
mod layout_switch;
#[cfg(test)]
mod load_cache_tests;
mod marking;
#[cfg(test)]
mod restore_shown_tests;
mod pinyin_mode;
mod space_behavior;
mod stretch_scores;
use space_behavior::is_pref_space_unit;
mod user_word_ops;
use user_word_ops::{keeps, placed_of, placed_of_toneless, user_words_of, Displaced, Forgotten, Known, Lessons, Reach};
pub use marking::MarkedWord;
pub use user_word_ops::{UserWordItem, UserWordsPage};
pub use pinyin_mode::{PINYIN_K, PINYIN_MAX_LETTERS, PINYIN_SENTENCES, PINYIN_WORDS};
#[cfg(feature = "pred-probe")]
pub mod pred_probe;
use stretch_scores::ScoreTray;
use digit_layer::{DRun, DigitAlt, DigitCache, DigitEvent, Late, LateEvent, Reread};
use crate::tinylm::{manual_mask_at, Learning, RerankLevel, TinyLm, TOPK};
use crate::{decode_beam, decode_beam_toneless, Builder, Lexicon, ManualSet, NoLearning, OverlayLayer, VariantOrder, BEAM_S1};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// docs/spec/semantic-rerank.md §6.2: one counter for the whole process, so a job of one engine never matches another engine, nor an engine
/// built later at the same address.
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// A word of a job's path as `PathWord` keeps it: (word, lp, demotion delta, syllables, SINIT marker).
type JobWord = (String, f64, f64, usize, bool, bool);

/// docs/spec/learning.md §7.4: `b` of a path, the weight of the learned sentence-start character it starts with (the literal first character of its
/// text, whatever words the path cuts it into); 0 when it starts with none.
fn sinit_b(path: &[DecodedWord], chars: &[(char, f64)]) -> f64 {
    let first = path.first().and_then(|w| w.0.chars().next());
    first.and_then(|c| chars.iter().find(|x| x.0 == c)).map_or(0.0, |x| x.1)
}

/// What `sinit_swap` did to a pool.
#[derive(Debug, PartialEq, Eq)]
enum Swap {
    /// The lifted n-best has no path without a fuzzy word that starts with a learned character: nothing to put in, the pool is as it was.
    Missing,
    /// The first such path is in the pool already (a path with the same text).
    Kept,
    /// That path was not in the pool: it was added to `best` and replaced the pool's last path.
    In,
}

/// A path of a `Sinit::Lift` decode as the unlifted decode (`Sinit::Off`) would have it: the lifted word back to the lp it has without the lift
/// and the score without what the lift added to it (the word's marker holds both, `DecodedWord`). The marker stays on the word.
fn sinit_unlift<'a>(path: &Scored<'a>) -> Scored<'a> {
    let gain: f64 = path.1.iter().filter_map(|w| w.5).map(|m| m.1).sum();
    (path.0 - gain, path.1.iter().map(|(w, lp, delta, n, fuzzy, mark, mixed)| (w.clone(), mark.map_or(*lp, |m| m.0), *delta, *n, *fuzzy, *mark, *mixed)).collect())
}

fn text_of(path: &[DecodedWord]) -> String {
    path.iter().map(|w| w.0.as_str()).collect()
}

/// docs/spec/learning.md §7.3: makes sure the pool (`rerank_pool_among`'s indices into the unlifted n-best `best`, two paths at least) holds the best path that
/// starts with a learned sentence-start character and has no fuzzy word, found in `lifted`, the n-best of the decode that lifts the learned
/// characters (the lift only finds it; the path comes into `best` unlifted, with the score and the lps of the unlifted decode, `sinit_unlift`).
/// A path outside the pool takes the place of the pool's last path, never of the first: the pool has two paths at least, so its last one is not
/// the n-gram's first.
fn sinit_swap<'a>(best: &mut Vec<Scored<'a>>, lifted: &[Scored<'a>], pool: &mut [usize], chars: &[(char, f64)]) -> Swap {
    match lifted.iter().find(|(_, ws)| !fuzzy_path(ws) && sinit_b(ws, chars) > 0.0) {
        None => Swap::Missing,
        Some((_, ws)) if pool.iter().any(|&i| text_of(&best[i].1) == text_of(ws)) => Swap::Kept,
        Some(path) => {
            best.push(sinit_unlift(path));
            *pool.last_mut().expect("a pool has two paths") = best.len() - 1;
            Swap::In
        }
    }
}

fn sinit_b_toneless(path: &[crate::lm::DecodedTonelessWord<'_>], chars: &[(char, f64)]) -> f64 {
    let first = path.first().and_then(|(w, _)| w.0.chars().next());
    first.and_then(|c| chars.iter().find(|x| x.0 == c)).map_or(0.0, |x| x.1)
}

fn sinit_unlift_toneless<'a>(path: &crate::lm::ScoredToneless<'a>) -> crate::lm::ScoredToneless<'a> {
    let gain: f64 = path.1.iter().filter_map(|(w, _)| w.5).map(|m| m.1).sum();
    (
        path.0 - gain,
        path.1
            .iter()
            .map(|(w, r)| ((w.0.clone(), w.5.map_or(w.1, |m| m.0), w.2, w.3, w.4, w.5, w.6), r.clone()))
            .collect(),
    )
}

fn text_of_toneless(path: &[crate::lm::DecodedTonelessWord<'_>]) -> String {
    path.iter().map(|(w, _)| w.0.as_str()).collect()
}

fn sinit_swap_toneless<'a>(
    best: &mut Vec<crate::lm::ScoredToneless<'a>>,
    lifted: &[crate::lm::ScoredToneless<'a>],
    pool: &mut [usize],
    chars: &[(char, f64)],
) -> Swap {
    match lifted.iter().find(|(_, ws)| !ws.iter().any(|(w, _)| w.4) && sinit_b_toneless(ws, chars) > 0.0) {
        None => Swap::Missing,
        Some((_, ws)) if pool.iter().any(|&i| text_of_toneless(&best[i].1) == text_of_toneless(ws)) => Swap::Kept,
        Some(path) => {
            best.push(sinit_unlift_toneless(path));
            *pool.last_mut().expect("a pool has two paths") = best.len() - 1;
            Swap::In
        }
    }
}

/// docs/spec/decoder.md §7 and docs/spec/semantic-rerank.md §3.1.1: what a job's stretch keeps of its pool `cands` (the decoder's order, after
/// `sinit_swap`) with the n-gram scores `ng`: the manual mask with `cands[0]` (the decoder's first) as the base (`used`, the readings that path used, is
/// asked for only when `manual` has words; `alone`: nothing but punctuation touches the stretch, `tinylm::manual_mask_at`), each candidate's pool weight (`RecurGrams::pool_bonus`; all 0 without `recur`), and `lm::pool_order` of the
/// three (empty: not reordered).
fn pool_lists(cands: &[&str], ng: &[f64], used: impl FnOnce() -> Vec<String>, (manual, alone): (&ManualSet, bool), recur: Option<&RecurGrams>, mixed: Option<&str>) -> (Vec<bool>, Vec<f64>, Vec<usize>) {
    let mut masked = if manual.is_empty() { vec![false; cands.len()] } else { manual_mask_at(&used(), cands, manual, alone) };
    // docs/spec/decoder.md §7: the Han part of a mixed word the decoder's first path took through the edge (it starts the stretch) is protected for this job
    // only, by the rule of `manual_mask`: a candidate that does not hold it there cannot be chosen.
    if let Some(han) = mixed {
        masked.iter_mut().zip(cands).for_each(|(m, c)| *m |= !c.starts_with(han));
    }
    let bonus: Vec<f64> = cands.iter().map(|c| recur.map_or(0.0, |r| r.pool_bonus(c))).collect();
    let order = pool_order(ng, &bonus, &masked).map_or_else(Vec::new, |(o, _)| o);
    (masked, bonus, order)
}

/// docs/spec/decoder.md §7: whether the character beside a stretch makes it part of a sentence (a word picked in the window, a letter, a digit), as
/// punctuation or nothing does not.
fn touches(beside: Option<char>) -> bool {
    beside.is_some_and(char::is_alphanumeric)
}

/// What the sentence-start single-character learning (SINIT, docs/spec/learning.md §7) did in the current decode, counted for the
/// evaluation replay only (`Engine::sinit_stats`): reset with the job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SinitStats {
    /// Stretches sent to the semantic correction that have a rule 10 record for their first syllable under the key the stretch starts with.
    pub stretches: usize,
    /// Of those, the stretches whose pool got a learned path swapped in (docs/spec/learning.md §7.3; the path comes from the lifted decode, unlifted).
    pub swaps: usize,
    /// Of those, the stretches whose lifted n-best has no non-fuzzy path starting with a learned character (nothing to swap in).
    pub missing: usize,
    /// Stretches where the lift brought the n-gram's first-second margin under tau, from tau or more. Always 0 now:
    /// the pool and its scores are the unlifted decode's, so the lift cannot open the gate (kept so the replay's `sinit:` line has its five numbers).
    pub tau_opened: usize,
}

/// One free stretch of a rerank job (docs/spec/semantic-rerank.md §6.1). Owned data only. Every per-candidate list is in the decoder's order
/// (the pool after `sinit_swap`); `order` says how the rerank sees them.
struct Stretch {
    /// Index in `Engine::path` of the stretch's first word.
    at: usize,
    /// The first `TOPK` paths of the n-best: (word, lp, demotion delta, syllables, SINIT marker), as `path` holds them. `paths[0]` is what `path` holds at
    /// `at..at + len` when the job is made; apply checks that it still does (docs/spec/semantic-rerank.md §6.2).
    paths: Vec<Vec<JobWord>>,
    /// Their n-gram scores (the decoder's, without `bonus`).
    ng: Vec<f64>,
    /// docs/spec/semantic-rerank.md §3.1.1: each path's context recurrence weight on the pool (`RecurGrams::pool_bonus` of its text; all 0 when the
    /// term does not apply). Numbers made from the recurrence set when the job is made; the set itself never goes into a job.
    bonus: Vec<f64>,
    /// `lm::pool_order` of `ng`, `bonus` and `masked`: the index in `paths` of the rerank's k-th candidate. Empty: the rerank sees the decoder's order.
    order: Vec<usize>,
    /// `tinylm::manual_mask` of the paths with `paths[0]` as the base (docs/spec/decoder.md §7), made once when the job is made.
    masked: Vec<bool>,
    /// Precomputed `broken_curated_counts` in decoder order (zero at `view[0]`).
    broken_curated: Vec<u16>,
    /// Their SINIT weights `b_i = w / (w + 1)` (docs/spec/learning.md §7.4): the record weight of the sentence-start single character the candidate starts with, else 0,
    /// of the records of `layer`. All 0 for almost every stretch.
    b: Vec<f64>,
    /// The longest layer the stretch has a record under (fine `^>` plus the next three syllables, mid the next two, coarse the next one), so `b` is that layer's
    /// (docs/spec/learning.md §7.4; the layers are never added).
    layer: SinitLayer,
    /// The shown text between the previous stretch of the job (or the composition's start) and this one: fixed words, and the
    /// n-gram text of stretches left out of the job.
    gap: String,
    /// True for an open `End::Eos` stretch with mixed-word edges behind an English token: omits SJTL0007 `[EOS]`
    /// symmetrically with `lm.rs` so mid-sentence function-word followers (`CP值的`, `A型是`, `T恤是`) are not penalized as sentence endings.
    omit_eos: bool,
}

/// PROP-3AB-RERANK-PRED (docs/spec/semantic-rerank.md §6.1): whether `RerankJob::run` is sure to keep the stretch's first path without running the
/// small model and with no side effect: the pool is in the decoder's order (a reordered pool scores `ng + bonus` with another anchor) and
/// `TinyLm::stretch_skips_confident` holds for its scores, SINIT weights and candidates.
fn stretch_is_confident_noop(
    s: &Stretch, model: &TinyLm, params: (f64, f64, f64), colloquial: Option<&Colloquial>, level: RerankLevel,
) -> bool {
    if !s.order.is_empty() {
        return false;
    }
    let char_lens: Vec<usize> = s.paths.iter().map(|p| p.iter().map(|w| w.0.chars().count()).sum()).collect();
    let words: Vec<Vec<&str>> = match colloquial {
        Some(_) => s.paths.iter().map(|p| p.iter().map(|w| w.0.as_str()).collect()).collect(),
        None => Vec::new(),
    };
    model.stretch_skips_confident(&s.ng, &s.b, &char_lens, params, colloquial.map(|co| (co, words.as_slice())), level)
}

/// What the small model has to rerank after one change of the composition (docs/spec/semantic-rerank.md §6.1): only owned data and the model, never
/// a borrow of the engine, so it can run on another thread and outlive the engine. Holds input text, so no `Debug`.
pub struct RerankJob {
    generation: u64,
    model: Arc<TinyLm>,
    /// The profile's (alpha, tau, delta) at the engine's rerank level when the job was made (docs/spec/semantic-rerank.md §7): an own
    /// Copy value, so a later level or profile change never reaches a job already made (it is stale anyway).
    params: (f64, f64, f64),
    /// The colloquial term (docs/spec/semantic-rerank.md §4), decided when the job was made: `Some` only for chat (any
    /// strength) and the small model the term was measured with. `None`: the plain `rerank` with `params`.
    colloquial: Option<Arc<Colloquial>>,
    /// The engine's rerank level when the job was made (docs/spec/semantic-rerank.md §4.4): the colloquial term uses that
    /// level's (alpha, tau, delta), and its fallback the header triple of that level. Copy, like `params`.
    level: RerankLevel,
    /// 1, or the tests' override (`Engine::set_eps_sinit`) when the job was made: the factor on `EPS_SINIT_FINE`, `EPS_SINIT_MID` and `EPS_SINIT_COARSE`, the sizes of the learning term of the fused score.
    eps_sinit: f64,
    /// The engine's left context when the job was made: its Han tail (`Engine::left`), or for a model declaring a left-context length L
    /// the last L characters of `Engine::left_full` (docs/spec/semantic-rerank.md §5.2; nothing longer is copied into a job).
    left: String,
    stretches: Vec<Stretch>,
    /// docs/spec/semantic-rerank.md §2.4: the engine's row-split pool when the job was made (`Engine::set_rerank_pool`; `None`: one thread),
    /// copied here because the job never reads the engine again. `run` puts it in its thread's scope.
    pool: Option<&'static crate::tinylm::rowpool::Pool>,
    /// docs/spec/prediction.md §3.3 step 8: counts this job in `model`'s pending rerank jobs from the moment it is made until it has run (or is
    /// dropped unrun), so the prediction row leaves the model alone meanwhile. Holds no text.
    pending: crate::tinylm::RerankPending,
    /// docs/spec/semantic-rerank.md §6.3: what earlier jobs scored of the same stretches, and where this one puts what it scores. `None` until the call
    /// that made the job ends (`Engine::settle_scores`), and for good where nothing is kept: every stretch is then scored. Holds input text.
    tray: Option<Arc<ScoreTray>>,
}

/// One stretch's choice: index into the job's paths, and that path when it is not the first.
struct Choice {
    at: usize,
    /// The words `path` must still hold at `at..` (the n-gram first path the job was made from).
    expect: Vec<String>,
    pick: usize,
    words: Vec<JobWord>,
    /// The context key the stretch was scored with.
    key: String,
    /// A SINIT learned candidate led the stretch (`b_0 > 0`) and the choice is one with none (`b == 0`): the semantic correction undid the learning.
    overturned: bool,
    /// Evaluation only: for a stretch with a SINIT learned candidate the small model scored, (`ng[0] - ng[i]`, `alpha * (ll[0] - ll[i])`) of the
    /// best-ranked learned candidate `i` (the anchor itself: (0, 0)); `alpha` is the strength's cell when the colloquial term applies, else the header's.
    sinit_diag: Option<(f64, f64)>,
}

/// The output of `RerankJob::run`, for `Engine::apply_rerank`. Holds input text, so no `Debug`.
pub struct RerankResult {
    generation: u64,
    choices: Vec<Choice>,
}

impl RerankJob {
    /// docs/spec/semantic-rerank.md §6.3: `TinyLm::rerank` on every stretch in order; a candidate longer than the model's context keeps the first.
    /// A stretch's context key is `context_key` of the left context and the text before it as it will be shown,
    /// i.e. with the earlier stretches' chosen candidates (one stretch: the n-gram text before it, as before). A model declaring a
    /// left-context length L (SJTL0005) gets the last L characters of that same text instead, not through `context_key`
    /// (`TinyLm::key_for_len`, docs/spec/semantic-rerank.md §5.2).
    ///
    /// docs/spec/semantic-rerank.md §3.1.1: with a non-empty `order` the rerank sees the candidates, words, scores `ng + bonus`, `b` and `masked` in that
    /// order (put together here, once per stretch): the gate, the colloquial term, the fusion, delta and the learning term all take the new first
    /// candidate as the anchor, and the chosen position is mapped back to a `paths` index (a position outside `order` is no choice: the new first).
    /// An error of the small model keeps `paths[0]`, the decoder's first, before any mapping. With an empty `order` every list is the stretch's own.
    ///
    /// The small model's not-transposed products go to the job's row-split pool when it has one (docs/spec/semantic-rerank.md §2.4): the same
    /// bits as on one thread.
    pub fn run(&self) -> RerankResult {
        // docs/spec/prediction.md §3.3 step 8: no longer pending once it has run, on every way out (a panic included). A job may run again
        // (`shanjie_rerank_run`); every run counts itself while it runs, so the first run's release does not let the row take the model.
        struct Ran<'a>(&'a crate::tinylm::RerankPending);
        impl Drop for Ran<'_> {
            fn drop(&mut self) {
                self.0.ran();
            }
        }
        let _active = crate::tinylm::RerankPending::new(&self.model);
        let _ran = Ran(&self.pending);
        crate::tinylm::rowpool::scope(self.pool, || self.run_scoped())
    }

    /// docs/spec/semantic-rerank.md §6.3: a stretch an earlier job scored with the same key and candidates takes those scores; whatever is made of them is
    /// worked out again.
    fn run_scoped(&self) -> RerankResult {
        let kept = self.tray.as_ref().map_or_else(Vec::new, |t| t.items());
        let mut before = self.left.clone();
        let choices = self
            .stretches
            .iter()
            .enumerate()
            .map(|(n, s)| {
                before.push_str(&s.gap);
                let surfaces: Vec<String> = s.paths.iter().map(|p| p.iter().map(|w| w.0.as_str()).collect()).collect();
                // The rerank's view: `paths` indices in the order the rerank sees them, and the lists in that order.
                let view = s.view();
                let ng: Vec<f64> = if s.order.is_empty() { s.ng.clone() } else { view.iter().map(|&i| s.ng[i] + s.bonus[i]).collect() };
                let b: Vec<f64> = view.iter().map(|&i| s.b.get(i).copied().unwrap_or(0.0)).collect();
                let masked: Vec<bool> = view.iter().map(|&i| s.masked.get(i).copied().unwrap_or(false)).collect();
                let broken: Vec<u16> = view.iter().map(|&i| s.broken_curated.get(i).copied().unwrap_or(0)).collect();
                let cands: Vec<&str> = view.iter().map(|&i| surfaces[i].as_str()).collect();
                // The key of a boundary-format model depends on the longest candidate the rerank scores (docs/spec/semantic-rerank.md §5.2).
                let asked = &cands[..cands.len().min(TOPK)];
                let key = self.model.key_for_len(&before, asked.iter().map(|c| c.chars().count()).max().unwrap_or(0));
                let known = kept.get(n).and_then(|x| x.scores(&key, asked, s.omit_eos));
                crate::tinylm::take_fell_back();
                let learn = Learning { layer: s.layer, b: b.clone(), scale: self.eps_sinit };
                let alpha = if self.colloquial.is_some() { colloquial::cell(self.level).0 } else { self.params.0 };
                let planned_epoch = Some(self.pending.epoch());
                let picked = match &self.colloquial {
                    Some(co) => {
                        let words: Vec<Vec<&str>> = view.iter().map(|&i| s.paths[i].iter().map(|w| w.0.as_str()).collect()).collect();
                        self.model.rerank_colloquial_known_eos(&ng, &cands, &words, &key, co, self.level, &masked, &learn, &broken, known, !s.omit_eos, planned_epoch)
                    }
                    None => self.model.rerank_known_eos(&ng, &cands, &key, self.params, &masked, &learn, &broken, known, !s.omit_eos, planned_epoch),
                };
                // (`paths` index, position in the view, the LLs); an error keeps the decoder's first and is no choice of the model.
                let (pick, at, ll) = match picked {
                    Ok((p, ll)) => match view.get(p) {
                        Some(&i) => (i, p, ll),
                        None => (view[0], 0, ll),
                    },
                    Err(_) => (0, 0, None),
                };
                let sinit_diag = ll.as_ref().and_then(|ll| {
                    let i = b.iter().position(|&b| b > 0.0)?;
                    Some((ng[0] - ng[i], alpha * (ll[0] - ll[i])))
                });
                let pick = if pick < s.paths.len() { pick } else { 0 };
                if let Some(t) = &self.tray {
                    let ll = if crate::tinylm::take_fell_back() { None } else { ll.as_deref() };
                    t.keep(n, &key, asked, ll, view.iter().position(|&i| i == pick).unwrap_or(0), s.omit_eos);
                }
                before.push_str(&surfaces[pick]);
                let words = if pick == 0 { Vec::new() } else { s.paths[pick].clone() };
                let expect = s.paths[0].iter().map(|w| w.0.clone()).collect();
                let overturned = b.first().is_some_and(|&b0| b0 > 0.0) && b[at] == 0.0;
                Choice { at: s.at, expect, pick, words, key, overturned, sinit_diag }
            })
            .collect();
        RerankResult { generation: self.generation, choices }
    }

    /// Test hook: every stretch's `lm::pool_order` (indices into the candidates of `candidates()`, the rerank's first candidate first; empty when the
    /// pool is not reordered). Rust only, not in shanjie.h.
    pub fn pool_order(&self) -> Vec<Vec<usize>> {
        self.stretches.iter().map(|s| s.order.clone()).collect()
    }

    /// Test hook: every stretch's context recurrence weight on the pool (`RecurGrams::pool_bonus`), in the candidates' order. Rust only, not in shanjie.h.
    pub fn pool_bonus(&self) -> Vec<Vec<f64>> {
        self.stretches.iter().map(|s| s.bonus.clone()).collect()
    }

    /// Every stretch's candidate texts, in the job's order (the n-gram first, then the rest of the pool): what the small model is asked
    /// to choose among. The tests read it; the job does not change.
    pub fn candidates(&self) -> Vec<Vec<String>> {
        self.stretches.iter().map(|s| s.paths.iter().map(|p| p.iter().map(|w| w.0.as_str()).collect()).collect()).collect()
    }

    /// Every stretch's SINIT weights `b_i`, in the candidates' order (docs/spec/learning.md §7.4); the tests read them, the job does not change.
    pub fn sinit_weights(&self) -> Vec<Vec<f64>> {
        self.stretches.iter().map(|s| s.b.clone()).collect()
    }

    /// Every stretch's n-gram scores of its candidates, in the candidates' order (what the unlifted pool of docs/spec/learning.md §7.2 is tested against); the tests
    /// read them, the job does not change.
    pub fn ng_scores(&self) -> Vec<Vec<f64>> {
        self.stretches.iter().map(|s| s.ng.clone()).collect()
    }

    /// The most characters any candidate of any stretch has (composition-cap: at most `ctx - 3`, so none ends in `TooLong`).
    pub fn max_candidate_chars(&self) -> usize {
        self.stretches.iter().flat_map(|s| &s.paths).map(|p| p.iter().map(|w| w.0.chars().count()).sum()).max().unwrap_or(0)
    }

    /// Test hook (the FFI panic test): the job's left context and every candidate's text, so an injected panic payload carries input text.
    #[cfg(test)]
    pub(crate) fn texts(&self) -> String {
        let cands: String = self.stretches.iter().flat_map(|s| s.paths.iter().flatten().map(|w| w.0.as_str())).collect();
        format!("{}{cands}", self.left)
    }
}

impl RerankResult {
    /// The chosen index of each stretch, in composition order (0 = the n-gram first).
    pub fn picks(&self) -> Vec<usize> {
        self.choices.iter().map(|c| c.pick).collect()
    }

    /// How many stretches the semantic correction took a SINIT learned candidate away from (`Choice::overturned`); the evaluation replay counts it.
    pub fn sinit_overturned(&self) -> usize {
        self.choices.iter().filter(|c| c.overturned).count()
    }

    /// Evaluation only (`shanjie-replay --sinit-stretches`): `Choice::sinit_diag` of every stretch that has one, in composition order.
    pub fn sinit_diag(&self) -> Vec<(f64, f64)> {
        self.choices.iter().filter_map(|c| c.sinit_diag).collect()
    }

    /// The context key each stretch was scored with, in composition order (holds input text: never log it).
    pub fn keys(&self) -> Vec<String> {
        self.choices.iter().map(|c| c.key.clone()).collect()
    }
}

// docs/spec/semantic-rerank.md §6.3: the thread guarantees come from the types themselves, never from an `unsafe impl`.
const _: () = {
    fn send<T: Send>() {}
    fn sync<T: Sync>() {}
    #[allow(dead_code)]
    fn assertions() {
        send::<TinyLm>();
        sync::<TinyLm>();
        send::<RerankJob>();
        send::<RerankResult>();
        // docs/spec/prediction.md §12.1: the prediction row's job runs on another thread, so it holds only what is `Send`.
        send::<PredJob>();
        send::<PredResult>();
    }
};

// ---- docs/spec/prediction.md §12: the prediction row off the key path ----

/// Which part of the row a query feeds (docs/spec/prediction.md §3.1, §3.3): the long starts, the cursor start, one cut of the abbreviation composer's
/// cursor start (the cuts are merged, docs/spec/prediction.md §6), or a position inside a word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PGroup {
    Long,
    Cursor,
    Cut,
    Mid,
    Next,
}

/// docs/spec/prediction.md §3.3 step 8: the items no record weighs keep their places behind the learned ones and are ordered among themselves by the
/// small model's log10 P per character (`scores`, made by the job; stable: equal values keep the order of step 7). A row with an English item
/// (§3.5), fewer than two unlearned items, or an item the job did not score is left as step 7 made it.
fn order_pred_by_model(all: &mut Vec<Pred>, scores: &HashMap<(usize, String), f64>) {
    let learned = all.iter().take_while(|p| p.weight > 0.0).count();
    if all.len() - learned < 2 || all.iter().any(|p| p.key == EN_WORD_KEY || p.key.starts_with(EN_PREFIX)) {
        return;
    }
    let Some(v) = all[learned..].iter().map(|p| scores.get(&(p.start, p.word.clone())).copied()).collect::<Option<Vec<f64>>>() else { return };
    let mut tail: Vec<(f64, Pred)> = v.into_iter().zip(all.drain(learned..)).collect();
    tail.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.extend(tail.into_iter().map(|(_, p)| p));
}

/// docs/spec/prediction.md §3.3 steps 2 to 7 on what the queries returned, each item weighed by `weight` (0 for a start whose gate is shut): the row
/// before step 8. `finish_pred` weighs with the learner; the job (`PredJob::score_hits`) with the weights the plan copied (`PQuery::weights`), the
/// same numbers, to score only the items that end up in the row.
fn assemble_row(qs: &[PQuery], hits: &[Vec<PHit>], weight: &dyn Fn(&PQuery, &PHit) -> f64) -> Vec<Pred> {
    // Step 2: keep the slice-1 window and anything learned; the index counts before step 3 filters.
    let weigh = |q: &PQuery, i: usize, h: &PHit| -> Option<Pred> {
        let weight = weight(q, h);
        (i < PREDICT_MAX || weight > 0.0).then(|| Pred { word: h.word.clone(), reading: h.reading.clone(), start: q.start, key: q.key.clone(), weight, from_next: false })
    };
    let items = |q: &PQuery, hits: &[PHit]| -> Vec<Pred> {
        hits.iter().enumerate().filter_map(|(i, h)| weigh(q, i, h)).filter(|p| p.word != q.shown).collect()
    };
    let (mut long, mut cursor_items, mut mid_items) = (Vec::new(), Vec::new(), Vec::new());
    let mut cuts: HashMap<String, (Pred, &PHit)> = HashMap::new();
    for (q, hits) in qs.iter().zip(hits) {
        match q.group {
            PGroup::Long => long.extend(items(q, hits)),
            PGroup::Cursor => cursor_items.extend(items(q, hits)),
            PGroup::Mid => mid_items.extend(items(q, hits)),
            PGroup::Next => {}
            // docs/spec/prediction.md §6: the abbreviation's cuts merge, a word kept once, a successor-class hit before a plain one, then by score.
            PGroup::Cut => {
                for (i, h) in hits.iter().enumerate() {
                    if let Some(p) = weigh(q, i, h).filter(|p| !p.word.is_empty()) {
                        if cuts.get(&h.word).is_none_or(|o| cut_better(h, o.1)) {
                            cuts.insert(h.word.clone(), (p, h));
                        }
                    }
                }
            }
        }
    }
    let mut mixed: Vec<(Pred, &PHit)> = cuts.into_values().collect();
    mixed.sort_by(|a, b| cut_order(a.1, b.1));
    cursor_items.extend(mixed.into_iter().map(|(p, _)| p));
    // Step 4: L keeps the first position of a word and the largest weight of its copies.
    let mut best: HashMap<String, f64> = HashMap::new();
    for p in &long {
        let w = best.entry(p.word.clone()).or_insert(0.0);
        *w = w.max(p.weight);
    }
    let mut words = HashSet::new();
    long.retain(|p| words.insert(p.word.clone()));
    long.iter_mut().for_each(|p| p.weight = best[&p.word]);
    // Step 5: learned items are exempt from the cap of 3 positions; the order inside head and tail is L's, and the
    // stable sort below puts the learned ones first, so a partition gives the same row as "learned, then L[0..3]".
    let (head, tail): (Vec<_>, Vec<_>) = long.into_iter().enumerate().partition(|(i, p)| p.weight > 0.0 || *i < PREDICT_LONG_CAP);
    let (head, tail) = (head.into_iter().map(|x| x.1), tail.into_iter().map(|x| x.1));
    let mut all: Vec<Pred> = head.chain(cursor_items).chain(tail).chain(mid_items).collect();
    all.sort_by(|a, b| b.weight.total_cmp(&a.weight)); // step 6: stable
    let mut words = HashSet::new();
    all.retain(|p| words.insert(p.word.clone())); // step 7
    all.truncate(PREDICT_MAX);
    all
}

/// PRED-CHAIN-2 (`hybrid_next_first`, docs/spec/prediction.md §3.4): assemble a zero-key continuation row after selecting a Chinese word.
/// Learned items (Next + Long deduplicated by word, max weight wins, ties prefer Next) come first; remaining slots fill with
/// at least `PREDICT_CHAIN_NEXT_MIN` (6) unlearned Next items (ordered by fused TinyLM score when present, else Bigram+Trigram),
/// reserving up to `PREDICT_CHAIN_EXT_CAP` (3) tail slots for unlearned Long extensions from the previous word's start.
fn assemble_chain_row(
    qs: &[PQuery],
    hits: &[Vec<PHit>],
    model: Option<&HashMap<(usize, String), f64>>,
    weight: &dyn Fn(&PQuery, &PHit) -> f64,
) -> Vec<Pred> {
    let Some((next_q, next_hits)) = qs.iter().zip(hits).find(|(q, _)| q.group == PGroup::Next) else {
        return Vec::new();
    };
    let long_pair = qs.iter().zip(hits).find(|(q, _)| q.group == PGroup::Long);

    let mut next_items: Vec<(Pred, f64)> = Vec::new();
    let mut next_pos: HashMap<String, usize> = HashMap::new();
    for h in next_hits {
        if h.word.is_empty() || h.word == next_q.shown {
            continue;
        }
        let w = weight(next_q, h);
        if let Some(&idx) = next_pos.get(&h.word) {
            if w > next_items[idx].0.weight {
                next_items[idx].0.weight = w;
                next_items[idx].0.reading = h.reading.clone();
            }
            continue;
        }
        let idx = next_items.len();
        next_pos.insert(h.word.clone(), idx);
        next_items.push((
            Pred {
                word: h.word.clone(),
                reading: h.reading.clone(),
                start: next_q.start,
                key: next_q.key.clone(),
                weight: w,
                from_next: true,
            },
            h.score,
        ));
    }
    if let Some(ws) = &next_q.weights {
        for (reading, word, _) in ws {
            if word.is_empty() || word == &next_q.shown {
                continue;
            }
            let probe = PHit { word: word.clone(), score: 0.0, is_succ: true, reading: reading.clone() };
            let w = weight(next_q, &probe);
            if w <= 0.0 {
                continue;
            }
            if let Some(&idx) = next_pos.get(word) {
                if w > next_items[idx].0.weight {
                    next_items[idx].0.weight = w;
                    next_items[idx].0.reading = reading.clone();
                }
            } else {
                let idx = next_items.len();
                next_pos.insert(word.clone(), idx);
                next_items.push((
                    Pred {
                        word: word.clone(),
                        reading: reading.clone(),
                        start: next_q.start,
                        key: next_q.key.clone(),
                        weight: w,
                        from_next: true,
                    },
                    f64::NEG_INFINITY,
                ));
            }
        }
    }

    let mut long_learned: Vec<Pred> = Vec::new();
    let mut unlearned_ext: Vec<Pred> = Vec::new();
    if let Some((long_q, long_hits)) = long_pair {
        for (i, h) in long_hits.iter().enumerate() {
            if h.word.is_empty() || h.word == long_q.shown {
                continue;
            }
            let w = weight(long_q, h);
            if i >= PREDICT_MAX && w <= 0.0 {
                continue;
            }
            let p = Pred {
                word: h.word.clone(),
                reading: h.reading.clone(),
                start: long_q.start,
                key: long_q.key.clone(),
                weight: w,
                from_next: false,
            };
            if w > 0.0 {
                long_learned.push(p);
            } else {
                unlearned_ext.push(p);
            }
        }
    }

    let mut learned: Vec<Pred> = Vec::new();
    let mut learned_pos: HashMap<String, usize> = HashMap::new();
    let mut unlearned_next: Vec<(Pred, f64)> = Vec::new();
    for (p, stat) in next_items {
        if p.weight > 0.0 {
            let idx = learned.len();
            learned_pos.insert(p.word.clone(), idx);
            learned.push(p);
        } else {
            unlearned_next.push((p, stat));
        }
    }
    for p in long_learned {
        if let Some(&idx) = learned_pos.get(&p.word) {
            if p.weight > learned[idx].weight {
                learned[idx] = p;
            }
        } else {
            let idx = learned.len();
            learned_pos.insert(p.word.clone(), idx);
            learned.push(p);
        }
    }
    learned.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| b.from_next.cmp(&a.from_next)));
    learned.truncate(PREDICT_MAX);

    let mut out: Vec<Pred> = learned;
    let mut seen: HashSet<String> = out.iter().map(|p| p.word.clone()).collect();
    if out.len() >= PREDICT_MAX {
        return out;
    }

    unlearned_next.retain(|(p, _)| !seen.contains(&p.word));
    if let Some(scores) = model {
        unlearned_next.sort_by(|(a, sa), (b, sb)| {
            let fa = scores.get(&(a.start, a.word.clone())).copied();
            let fb = scores.get(&(b.start, b.word.clone())).copied();
            match (fa, fb) {
                (Some(va), Some(vb)) => vb.total_cmp(&va),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => sb.total_cmp(sa),
            }
        });
    }

    unlearned_ext.retain(|p| !seen.contains(&p.word));

    let rem = PREDICT_MAX - out.len();
    let ext_take = unlearned_ext
        .len()
        .min(PREDICT_CHAIN_EXT_CAP)
        .min(rem.saturating_sub(PREDICT_CHAIN_NEXT_MIN.min(unlearned_next.len())));
    let mut next_rem = rem - ext_take;
    let mut leftover_next: Vec<Pred> = Vec::new();
    for (p, _) in unlearned_next {
        if next_rem > 0 && seen.insert(p.word.clone()) {
            out.push(p);
            next_rem -= 1;
        } else {
            leftover_next.push(p);
        }
    }
    let mut ext_added = 0;
    for p in unlearned_ext {
        if ext_added >= ext_take || out.len() >= PREDICT_MAX {
            break;
        }
        if seen.insert(p.word.clone()) {
            out.push(p);
            ext_added += 1;
        }
    }
    for p in leftover_next {
        if out.len() >= PREDICT_MAX {
            break;
        }
        if seen.insert(p.word.clone()) {
            out.push(p);
        }
    }
    out
}

/// docs/spec/prediction.md §6: of two cuts' hits for one word the one kept: a successor-class hit before a plain one, then the higher score.
fn cut_better(h: &PHit, o: &PHit) -> bool {
    (h.is_succ && !o.is_succ) || (h.is_succ == o.is_succ && h.score > o.score)
}

/// docs/spec/prediction.md §6: the order of the merged cuts: successor-class hits first, then by score, shorter words, reading, word.
fn cut_order(a: &PHit, b: &PHit) -> std::cmp::Ordering {
    b.is_succ
        .cmp(&a.is_succ)
        .then(b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal))
        .then_with(|| a.word.chars().count().cmp(&b.word.chars().count()))
        .then_with(|| a.reading.join("-").cmp(&b.reading.join("-")))
        .then_with(|| a.word.cmp(&b.word))
}

/// What a query calls: the general `predict_capped` (with the history word), the digit context's `predict_digits_capped` (with its history word), or
/// `predict_english_capped` for the English token `word` (its follower list is found again in the job's table) and the history word.
enum PCall {
    General(String),
    Digits(String),
    English(String, String),
    NextWord { u: Option<String>, v: String },
}

/// One start's query: everything `recompute_pred` decided about it on the main thread, up to the call of `predict_*_capped`. Owned data only.
struct PQuery {
    group: PGroup,
    /// `Pred::start` of its items.
    start: usize,
    /// The start's context key (`Pred::key`).
    key: String,
    /// The text the start's span shows now: an item that spells it is no prediction (docs/spec/prediction.md §3.3 step 1). Empty for a cut.
    shown: String,
    /// The left context and the display before the start: what the small model reads in front of an item (docs/spec/prediction.md §3.3 step 8).
    /// Empty when the plan cannot order the row with the model (the same condition as `need_weights` in `plan_pred`).
    before: String,
    /// Whether a record of the learner can match this start (`PREDICT_SCAN` instead of `PREDICT_MAX`); decides whether items are weighed.
    gate: bool,
    /// docs/spec/prediction.md §3.3 step 8: every weight `learned_weight` can give an item of this start, as (reading, word, weight), so the job can
    /// run steps 2 to 7 itself (`assemble_row`). Empty when the gate is shut; `None` when the gate opened without the record scan (`scan_gate` off).
    weights: Option<Vec<(Vec<String>, String, f64)>>,
    call: PCall,
    units: Vec<Unit>,
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
}

/// The queries of one plan, in the order `recompute_pred` runs them: long starts, the cursor start, positions inside words.
struct PredPlan {
    qs: Vec<PQuery>,
    /// docs/spec/prediction.md §3.3 step 8: the small model when the plan decided the row is ordered by it; `None` otherwise.
    model: Option<Arc<TinyLm>>,
    /// docs/spec/privacy.md §5.2: the model's `pred_epoch` when the row was planned; an engine clearing its left text after it moves it on.
    epoch: u64,
}

/// One entry a `predict_*_capped` call returned. `score` and `is_succ` mean something for a general query only: the cuts of the abbreviation composer
/// are merged by them.
struct PHit {
    word: String,
    score: f64,
    is_succ: bool,
    reading: Vec<String>,
}

/// What the prediction row needs from a background thread (docs/spec/prediction.md §12.1): only owned data and `Arc`s, never a borrow of the engine,
/// so it can run on another thread and outlive the engine. Holds input text, so no `Debug`.
pub struct PredJob {
    generation: u64,
    st: LmState,
    cfg: Scoring,
    dtable: Option<Arc<DigitTable>>,
    dcache: Option<Arc<DigitCache>>,
    etable: Option<Arc<EnglishTable>>,
    ecache: Option<Arc<EnWords>>,
    plan: Arc<PredPlan>,
    /// The engine's current `pred_gen`: a job that is already stale skips the small model (docs/spec/prediction.md §12.3).
    live: Arc<std::sync::atomic::AtomicU64>,
    demote: bool,
}

/// The output of `PredJob::run`, for `Engine::apply_pred_job`. Holds input text, so no `Debug`.
pub struct PredResult {
    generation: u64,
    plan: Arc<PredPlan>,
    hits: Vec<Vec<PHit>>,
    /// docs/spec/prediction.md §3.3 step 8: the small model's log10 P per character of every hit, by (start, word); `None` when the plan did not
    /// ask for it, the job was stale before scoring, or the model returned an error.
    model: Option<HashMap<(usize, String), f64>>,
    /// Measurement only: the time of each query's `predict_*_capped` call, for the probe's records.
    #[cfg(feature = "pred-probe")]
    nanos: Vec<u64>,
}

impl PredResult {
    /// Test hook (docs/spec/prediction.md §3.3 step 8): whether the job ran the small model on its hits. Reads only.
    pub fn model_scored(&self) -> bool {
        self.model.is_some()
    }
}

impl PredJob {
    /// docs/spec/prediction.md §12.1: every query's `predict_*_capped`, its entries handed back as they came. Touches no engine; the prediction index was
    /// built when the job was planned, so this never builds it.
    pub fn run(&self) -> PredResult {
        self.run_hooked(&mut |_| {})
    }

    /// Test hook (docs/spec/prediction.md §3.3 step 8): `run`, calling `before_start(i)` before the small model may score the i-th start (in
    /// `score_hits`, before its checks), so a test can plan a rerank job or a newer row between two starts.
    #[doc(hidden)]
    pub fn run_hooked(&self, before_start: &mut dyn FnMut(usize)) -> PredResult {
        let idx = self.st.capped.predict_index(&self.st.lm);
        let lm = &self.st.lm;
        let hit3 = |(word, _, reading): (String, f64, Vec<String>)| PHit { word, score: 0.0, is_succ: false, reading };
        let mut hits = Vec::with_capacity(self.plan.qs.len());
        let mut scratch = ScanScratch::default();
        scratch.plan(idx, self.plan.qs.iter().map(|q| (&q.units[..], q.mode)));
        #[cfg(feature = "pred-probe")]
        let mut nanos = Vec::with_capacity(self.plan.qs.len());
        for q in &self.plan.qs {
            #[cfg(feature = "pred-probe")]
            let started = std::time::Instant::now();
            let h: Vec<PHit> = match &q.call {
                PCall::Digits(dv) => match (self.dtable.as_deref(), self.dcache.as_deref()) {
                    (Some(t), Some(c)) => predict_digits_capped_with_scratch(idx, lm, t, Some((&c.sums, &c.after)), &c.words, self.cfg, dv, &q.units, q.limit, q.max_chars, &mut scratch).into_iter().map(hit3).collect(),
                    _ => Vec::new(),
                },
                PCall::English(word, v) => match (self.etable.as_deref().and_then(|t| t.get(word)), self.ecache.as_deref()) {
                    (Some(f), Some(c)) => predict_english_capped_with_scratch(idx, lm, f, &c.words, self.cfg, v, &q.units, q.mode, q.limit, q.max_chars, &mut scratch).into_iter().map(hit3).collect(),
                    _ => Vec::new(),
                },
                PCall::General(v) => predict_capped_with_scratch(idx, lm, self.cfg, v, &q.units, q.mode, q.limit, q.max_chars, &mut scratch)
                    .into_iter()
                    .map(|(word, score, is_succ, reading)| PHit { word, score, is_succ, reading })
                    .collect(),
                PCall::NextWord { u, v } => predict_next_word(idx, lm, &self.st.capped, self.cfg, self.demote, u.as_deref(), v, q.limit)
                    .into_iter()
                    .map(|(word, score, reading)| PHit { word, score, is_succ: true, reading })
                    .collect(),
            };
            #[cfg(feature = "pred-probe")]
            nanos.push(started.elapsed().as_nanos() as u64);
            hits.push(h);
        }
        let model = self.score_hits(&hits, before_start);
        PredResult { generation: self.generation, plan: self.plan.clone(), hits, model, #[cfg(feature = "pred-probe")] nanos }
    }

    /// docs/spec/prediction.md §3.3 step 8, on this thread: the words each start can put in the row scored once under that start's text, through the
    /// rerank jobs' shared-prefix path (`TinyLm::ll_pred_at`, keyed with `key_for_pred` for the start's longest word, in the epoch the row was planned
    /// in) on this thread in the row's own scratch. A start offers
    /// at most `PREDICT_MAX` words: its query's first ones (the abbreviation's cuts merged first, as step 3 merges them), without the text it shows.
    /// Checked before every start: once the engine has planned a newer row (the result would be dropped anyway) the rest is skipped, so typing fast
    /// spends no inference on stale rows.
    fn score_hits(&self, hits: &[Vec<PHit>], before_start: &mut dyn FnMut(usize)) -> Option<HashMap<(usize, String), f64>> {
        let tl = self.plan.model.as_ref()?;
        if let Some((next_q, next_hits)) = self.plan.qs.iter().zip(hits).find(|(q, _)| q.group == PGroup::Next) {
            let mut learned_words: HashSet<&str> = HashSet::new();
            if let Some(ws) = &next_q.weights {
                for (_, w, wt) in ws.iter().take(PREDICT_MAX) {
                    if *wt > 0.0 && !w.is_empty() {
                        learned_words.insert(w.as_str());
                    }
                }
            }
            if let Some((long_q, long_hits)) = self.plan.qs.iter().zip(hits).find(|(q, _)| q.group == PGroup::Long) {
                if let Some(lw) = &long_q.weights {
                    for h in long_hits {
                        if !h.word.is_empty()
                            && h.word != long_q.shown
                            && lw.iter().any(|(r, w, wt)| *wt > 0.0 && *r == h.reading && *w == h.word)
                        {
                            learned_words.insert(h.word.as_str());
                        }
                    }
                }
            }
            let mut unlearned_next: Vec<&PHit> = Vec::new();
            for h in next_hits {
                if h.word.is_empty() || h.word == next_q.shown || learned_words.contains(h.word.as_str()) {
                    continue;
                }
                if !unlearned_next.iter().any(|x| x.word == h.word) {
                    unlearned_next.push(h);
                    if unlearned_next.len() >= PREDICT_CHAIN_MODEL_K {
                        break;
                    }
                }
            }
            if learned_words.len() >= PREDICT_MAX || unlearned_next.len() < 2 {
                return None;
            }
            before_start(0);
            if self.live.load(std::sync::atomic::Ordering::Relaxed) != self.generation || tl.rerank_pending() {
                return None;
            }
            let words: Vec<&str> = unlearned_next.iter().map(|h| h.word.as_str()).collect();
            let n = words.iter().map(|w| w.chars().count()).max().unwrap_or(1);
            let key = tl.key_for_pred_chain(&next_q.before, n);
            #[cfg(test)]
            crate::tinylm::row_hook::fire(crate::tinylm::row_hook::At::LiveChecked);
            // In the epoch the row was planned in, as below: an engine being freed or a trim moves the epoch without planning a newer row.
            let ll = crate::tinylm::rowpool::scope(None, || tl.ll_pred_at(&words, &key, self.plan.epoch))?.ok()?;
            let mut out = HashMap::with_capacity(words.len());
            for (h, v) in unlearned_next.into_iter().zip(ll) {
                let len = h.word.chars().count().max(1) as f64;
                out.insert((next_q.start, h.word.clone()), (v / len) + CHAIN_BI_BLEND * h.score);
            }
            return Some(out);
        }
        let mut by_start: Vec<(usize, &str, Vec<&str>)> = Vec::new();
        let mut cuts: Vec<&PHit> = Vec::new();
        let mut cut_at: Option<(usize, &str)> = None;
        for (q, h) in self.plan.qs.iter().zip(hits) {
            // Only the first `PREDICT_MAX` hits can be unlearned items of the row (step 2 keeps a later hit only for its weight), and learned items are
            // not reordered, so the rest need no score.
            let first = h.iter().take(PREDICT_MAX).filter(|x| !x.word.is_empty() && x.word != q.shown);
            if q.group == PGroup::Cut {
                cut_at = Some((q.start, q.before.as_str()));
                for x in first {
                    match cuts.iter().position(|o| o.word == x.word) {
                        Some(i) if cut_better(x, cuts[i]) => cuts[i] = x,
                        Some(_) => {}
                        None => cuts.push(x),
                    }
                }
                continue;
            }
            let i = match by_start.iter().position(|(st, ..)| *st == q.start) {
                Some(i) => i,
                None => {
                    by_start.push((q.start, q.before.as_str(), Vec::new()));
                    by_start.len() - 1
                }
            };
            for x in first {
                if !by_start[i].2.contains(&x.word.as_str()) {
                    by_start[i].2.push(x.word.as_str());
                }
            }
        }
        if let Some((st, before)) = cut_at {
            cuts.sort_by(|a, b| cut_order(a, b));
            by_start.push((st, before, cuts.into_iter().take(PREDICT_MAX).map(|x| x.word.as_str()).collect()));
        }
        // Steps 2 to 7 here when every start's weights are known (`PQuery::weights`): only the unlearned items of the row that `finish_pred` will
        // make are scored (each start keeps the key length of every word it offers, so the scores are those of scoring them all), and a row with
        // fewer than two of them, or an English item, runs no model (step 8 would leave it).
        let keep: Option<HashSet<(usize, String)>> = if self.plan.qs.iter().all(|q| q.weights.is_some()) {
            let weight = |q: &PQuery, h: &PHit| {
                q.weights.as_ref().and_then(|t| t.iter().find(|(r, w, _)| *r == h.reading && *w == h.word)).map_or(0.0, |x| x.2)
            };
            let row = assemble_row(&self.plan.qs, hits, &weight);
            let learned = row.iter().take_while(|p| p.weight > 0.0).count();
            if row.len() - learned < 2 || row.iter().any(|p| p.key == EN_WORD_KEY || p.key.starts_with(EN_PREFIX)) {
                return None;
            }
            Some(row.into_iter().skip(learned).map(|p| (p.start, p.word)).collect())
        } else {
            None
        };
        let mut out = HashMap::new();
        let starts = by_start.into_iter().filter_map(|(st, before, words)| {
            let n = words.iter().map(|w| w.chars().count()).max().unwrap_or(1);
            let words: Vec<&str> = match &keep {
                Some(k) => words.into_iter().filter(|w| k.contains(&(st, w.to_string()))).collect(),
                None => words,
            };
            (!words.is_empty()).then_some((st, before, words, n))
        });
        for (i, (st, before, words, n)) in starts.enumerate() {
            before_start(i);
            // A newer row was planned, or a rerank job is planned, waiting or running (it has the model first): the row keeps step 7's order.
            if self.live.load(std::sync::atomic::Ordering::Relaxed) != self.generation || tl.rerank_pending() {
                return None;
            }
            let key = tl.key_for_pred(before, n);
            #[cfg(test)]
            crate::tinylm::row_hook::fire(crate::tinylm::row_hook::At::LiveChecked);
            // On this thread only (no rerank pool) and in the row's own scratch; `None` when another row job holds it, or an engine cleared its left
            // text since the row was planned.
            let ll = crate::tinylm::rowpool::scope(None, || tl.ll_pred_at(&words, &key, self.plan.epoch))?.ok()?;
            for (w, v) in words.into_iter().zip(ll) {
                out.insert((st, w.to_string()), v / w.chars().count().max(1) as f64);
            }
        }
        Some(out)
    }

    /// Test hook (the FFI panic test): every query's context key and shown text, so an injected panic payload carries input text.
    #[cfg(test)]
    pub(crate) fn texts(&self) -> String {
        self.plan.qs.iter().map(|q| format!("{}{}", q.key, q.shown)).collect()
    }
}

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_OPTION: u32 = 4;
pub const MOD_COMMAND: u32 = 8;
pub const MOD_CAPSLOCK: u32 = 16;
/// Most units (syllables, punctuation, English / digit tokens, space units) a composition holds; the one that makes this many sends
/// everything (docs/spec/keys-and-composition.md §8.2). 128 since docs/spec/keys-and-composition.md §5: past the small model's window (`TinyLm::ctx`), the head of a
/// long free stretch is frozen (`cap_refreeze`) so the rerank still sees a stretch that fits.
pub const MAX_SYLLABLES: usize = 128;
pub const PAGE_SIZE: usize = 9;
/// Rows visible in the expanded grid (a-4: five, with a scroll bar).
pub const GRID_ROWS: usize = 5;
/// Columns and page size in the vertical 3-column expanded candidate window (Windows W8, `set_vertical_expand`).
pub const WIN_EXPAND_COLS: usize = 3;
pub const WIN_EXPAND_PAGE: usize = WIN_EXPAND_COLS * PAGE_SIZE;
/// docs/spec/prediction.md §3.1: at most this many items from the long starts (the decoded word starts)
/// go ahead of the cursor start's items; the rest of them follow. Chosen from a measured trade-off:
/// the first key keeps its own candidates, the second syllable still finds the long word.
pub const PREDICT_LONG_CAP: usize = 3;
/// docs/spec/prediction.md §3.1: decoded word starts this many syllables back are long starts too, and the positions
/// inside words this far back are queried last. Five is the chosen value; long names in the ACG pack were measured
/// at 4, 5 and 6.
pub const PREDICT_BACK: usize = 5;
/// Most unfinished units the abbreviation composer holds (docs/spec/prediction.md §6). The longest names in the ACG pack
/// are 10 characters and an abbreviation only helps up to the longest word. At this cap (or completed syllables plus units == 128),
/// with two or more units a key that would open a new unit is eaten with no change; with one unit the usual rules apply (rule 9).
pub const ABBR_MAX_UNITS: usize = 10;
/// Items in the prediction row.
pub const PREDICT_MAX: usize = PAGE_SIZE;
/// Items asked of `predict` for a start that some learned record could match (docs/spec/prediction.md §3.3 step 1).
/// A taught situation's items sit in the first `PREDICT_MAX`, a variant of it up to this far. Any other start asks for
/// `PREDICT_MAX` only, so with an empty learner the row is the slice-1 row bit for bit. The added time of 27 over 9
/// is only measured as part of the whole row with a 50,000-record store, not by itself.
pub const PREDICT_SCAN: usize = 27;
/// Maximum unlearned next-word candidates passed to `TinyLm::ll_pred` in chain mode (`PRED-CHAIN-2`).
const PREDICT_CHAIN_MODEL_K: usize = 16;
/// Minimum slots reserved for next-word candidates before trailing long extensions (`PRED-CHAIN-2`).
const PREDICT_CHAIN_NEXT_MIN: usize = 6;
/// Maximum trailing slots reserved for long extensions from the previous word's start (`PRED-CHAIN-2`).
const PREDICT_CHAIN_EXT_CAP: usize = 3;
/// Blend factor for statistical `Bigram+Trigram` score in chain-mode TinyLM fusion (`PRED-CHAIN-2`).
const CHAIN_BI_BLEND: f64 = 0.4;
/// Most characters an English run holds (docs/spec/english-mixed.md §4.1); the next one ends the run and starts another.
pub const ENGLISH_RUN_MAX: usize = 32;
/// docs/spec/english-mixed.md §2: the key record holds at most this many keys, so the record and the key or tone digit that reverts
/// it never exceed a run.
pub const ENGLISH_RECORD_MAX: usize = ENGLISH_RUN_MAX - 1;
/// docs/spec/english-mixed.md §6: the short words that can be typed in column order and whose one-tone syllable is in the lexicon, so no
/// trigger ever reverts them; the candidate list adds their lower and upper case at its end. Each was checked with `Lexicon::entries`
/// (test `english_short_is_as_documented`). `go`, `cp`, `so`, `to`, `do`, `hi`, `am`, `zi` and `cup` are not here: their syllable is
/// missing, so the space key reverts them.
pub const ENGLISH_SHORT: &[&str] = &["ai", "ui", "up", "co", "hp", "jp", "mp", "mp3", "np", "rm", "xl"];

/// Initial (21), medial (3), final (13) symbols in the layout's column order.
const SYMBOLS: &str = "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ";
const KEYS_STANDARD: &str = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-";
const KEYS_ETEN: &str = "bpmfdtnlvkhg7c,./j;'sexuaorwiqzy890-=";
/// Tone marks for tone 1..5 (tone 1 is unmarked).
const TONE_MARKS: [&str; 5] = ["", "ˊ", "ˇ", "ˋ", "˙"];
const TONE_KEYS_STANDARD: [char; 4] = ['6', '3', '4', '7'];
const TONE_KEYS_ETEN: [char; 4] = ['2', '3', '4', '1'];
/// Shift + key -> punctuation (docs/spec/keys-and-composition.md §8.1). The bracket row follows Apple's Zhuyin
/// (com.apple.inputmethod.TCIM.Zhuyin), measured 2026-10-05 with a key probe that typed each key into
/// its own window: ⇧[ 『, ⇧] 』, ⇧\ ｜, ⇧' “, ⇧= ＋, ⇧` ～.
const SHIFT_PUNCT: [(char, char); 13] = [
    (',', '，'), ('.', '。'), ('/', '？'), ('1', '！'), (';', '：'),
    ('[', '『'), (']', '』'), ('9', '（'), ('0', '）'), ('`', '～'),
    ('\\', '｜'), ('\'', '“'), ('=', '＋'),
];
/// Unshifted key -> punctuation, from the same probe: [ 「, ] 」, \ 、, ' ‘, = ＝, ` ·. Only when the key is
/// neither a Zhuyin nor a tone key in the current layout (Eten uses ' and = for Zhuyin).
const PLAIN_PUNCT: [(char, char); 6] = [('[', '「'), (']', '」'), ('\\', '、'), ('\'', '‘'), ('=', '＝'), ('`', '·')];
/// Punctuation layout 1 (`set_punct_layout`, docs/spec/keys-and-composition.md §8.1): the cells that differ from layout 0, from the McBopomofo lexicon
/// `data/lexicon/bopomola-data.txt` (`_punctuation_Standard_<c>`, else `_punctuation_<c>`, first row; `c` the character the US keyboard gives for the key).
/// A key not listed here is layout 0's. The test `punct_layout_1_cells_are_the_lexicon_rows` reads the file.
const SHIFT_PUNCT_1: [(char, char); 8] = [('\'', '；'), ('2', '＠'), ('3', '＃'), ('4', '＄'), ('5', '％'), ('6', '︿'), ('7', '＆'), ('8', '＊')];
const PLAIN_PUNCT_1: [(char, char); 2] = [('\'', '、'), ('\\', '＼')];
/// Punctuation layout 2 (`set_punct_layout`, docs/spec/keys-and-composition.md §8.1; key scheme 2 only): every cell of libchewing's standard keyboard, one table for
/// the Shift keys and one for the plain keys (the plain backtick opens the symbol menu instead). A key not listed is layout 0's.
const SHIFT_PUNCT_2: [(char, char); 21] = [
    ('`', '～'), ('1', '！'), ('2', '＠'), ('3', '＃'), ('4', '＄'), ('5', '％'), ('6', '︿'), ('7', '＆'), ('8', '＊'), ('9', '（'), ('0', '）'),
    ('-', '—'), ('=', '＋'), ('[', '『'), (']', '』'), ('\\', '｜'), (';', '：'), ('\'', '；'), (',', '，'), ('.', '。'), ('/', '？'),
];
const PLAIN_PUNCT_2: [(char, char); 5] = [('=', '＝'), ('[', '「'), (']', '」'), ('\\', '＼'), ('\'', '、')];
/// Punctuation layout 3 (`set_punct_layout`, docs/spec/keys-and-composition.md §8.1; `Layout::Flypy` and `Layout::Pinyin` under `key_scheme != 1`):
/// every Shift+<symbol> key (21 keys, including two-char `……` U+2026×2 and `——` U+2014×2) and the 5 plain non-comma/period/semicolon/slash marks.
const SHIFT_PUNCT_3: [(char, &str); 21] = [
    ('`', "～"), ('1', "！"), ('2', "＠"), ('3', "＃"), ('4', "＄"), ('5', "％"), ('6', "……"),
    ('7', "＆"), ('8', "＊"), ('9', "（"), ('0', "）"), ('-', "——"), ('=', "＋"), ('[', "『"),
    (']', "』"), ('\\', "｜"), (';', "："), ('\'', "＂"), (',', "《"), ('.', "》"), ('/', "？"),
];
const PLAIN_PUNCT_3: [(char, &str); 5] = [
    ('`', "·"), ('[', "「"), (']', "」"), ('\\', "、"), ('\'', "、"),
];
/// docs/spec/keys-and-composition.md §8.3 (layout 2): the lists `↓` opens on a punctuation mark. Each row is the key character, then the marks of its list; a mark
/// opens the list of the first row that has it among its marks (the key character is not one of them).
const CHEWING_DOWN_ROWS: [&str; 55] = [
    "0ø", "[「『《〈【〔", "]」』》〉】〕", "{｛",
    "}｝", "<，←", ">。→．", "?？¿",
    "!！Ⅰ¡", "@＠Ⅱ⊕⊙㊣﹫", "#＃Ⅲ﹟", "$＄Ⅳ€﹩￠∮￡￥",
    "%％Ⅴ", "^︿Ⅵ﹀︽︾", "&＆Ⅶ﹠", "*＊Ⅷ×※╳﹡☯☆★",
    "(（Ⅸ", ")）Ⅹ", "_-—－―–←→＿￣﹍﹉﹎﹊﹏﹋…‥¯⋯", "+＋±﹢",
    "=＝≒≠≡≦≧﹦", "`』『′‵", "~～", ":：；︰﹕",
    "\"；", "'、＂＇…‥", "\\＼↖↘﹨", "/／÷↗↙∕",
    "|↑↓∣∥｜︳︴", "AÅΑα├╠╟╞", "BΒβ∵", "CΧχ┘╯╝╜╛㏄℃㎝♣©",
    "DΔδ◇◆┤╣╢╡♦", "EΕε┐╮╗╓╕", "FΦψ│║♀", "GΓγ",
    "HΗη♥", "IΙι", "Jφ", "KΚκ㎞㏎",
    "LΛλ㏒㏑", "MΜμ♂ℓ㎎㏕㎜㎡", "NΝν№", "OΟο",
    "PΠπ", "QΘθД┌╭╔╓╒", "RΡρ─═®", "SΣσ∴□■┼╬╪╫∫§♠",
    "TΤτθ△▲▽▼™⊿™", "UΥυμ∪∩", "Vν", "WΩω┬╦╤╥",
    "XΞξ┴╩╧╨", "YΨ", "ZΖζ└╰╚╙╘",
];

/// The `↓` list of `mark` under layout 2: the marks of the first row of `CHEWING_DOWN_ROWS` that has it, in that row's order (the mark itself is put first by the caller).
fn chewing_down_row(mark: char) -> Option<Vec<String>> {
    CHEWING_DOWN_ROWS
        .iter()
        .find(|r| r.chars().skip(1).any(|c| c == mark))
        .map(|r| r.chars().skip(1).map(String::from).collect())
}

/// docs/spec/english-mixed.md §4.8: an English run as it is shown and as it ends. `at` is where the Shift+letter that opened it sits (`None` with the setting off,
/// or for a run nothing or something else opened): that letter in lower case, unless the run holds another upper-case letter (`API` stays).
fn run_as_shown(run: &str, at: Option<usize>) -> Cow<'_, str> {
    match at {
        Some(at) if run.as_bytes().get(at).is_some_and(u8::is_ascii_uppercase) && run.bytes().filter(u8::is_ascii_uppercase).count() == 1 => Cow::Owned(run.to_ascii_lowercase()),
        _ => Cow::Borrowed(run),
    }
}

/// docs/spec/english-mixed.md §4.2: an open English run takes a plain `'` right behind a letter, while it has room.
fn takes_apostrophe(run: &str) -> bool {
    run.len() < ENGLISH_RUN_MAX && run.as_bytes().last().is_some_and(u8::is_ascii_alphabetic)
}

fn truncate_previous_ascii_word(run: &mut String) {
    let separator = |c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '\'';
    let word_end = run.trim_end_matches(separator).len();
    let start = run[..word_end].rfind(separator).map_or(0, |i| i + 1);
    run.truncate(start);
}

/// The full-width form of a printable ASCII character under key scheme 2's full-width state (docs/spec/keys-and-composition.md §4.1.2): U+3000 for the space; the
/// full-width letters, digits and symbols (U+FF01..U+FF5E) for the rest, except the nine marks libchewing writes as its own symbol.
fn full_ascii(c: char) -> char {
    match c {
        ' ' => '\u{3000}',
        '_' => '—',
        '"' => '”',
        '`' => '‵',
        '\'' => '’',
        '[' => '〔',
        ']' => '〕',
        ',' => '，',
        '.' => '。',
        ';' => '；',
        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// Pure Unicode full-width form of a printable ASCII character for key scheme 1
/// (`docs/spec/keys-and-composition.md` §4.1.1): U+3000 for Space and U+FF01..=U+FF5E for `'!'..='~'`.
fn full_ascii_s1(c: char) -> char {
    match c {
        ' ' => '\u{3000}',
        '!'..='~' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// Resolves a keycap + modifier in key scheme 1's idle ASCII full-width state to its pure Unicode
/// full-width character (`full_ascii_s1`). Handles plain, `MOD_SHIFT`, `MOD_CAPSLOCK`, and
/// `MOD_SHIFT | MOD_CAPSLOCK` only; any other modifier returns `None`.
fn idle_ascii_fw_char(ch: char, m: u32) -> Option<char> {
    let ascii = match m {
        0 if ('!'..='~').contains(&ch) => ch,
        MOD_SHIFT => {
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase()
            } else {
                HALF_PUNCT_SHIFT.iter().find(|e| e.keycap == ch)?.ascii
            }
        }
        MOD_CAPSLOCK if ('!'..='~').contains(&ch) => {
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase()
            } else {
                ch
            }
        }
        m if m == (MOD_SHIFT | MOD_CAPSLOCK) => {
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase()
            } else {
                HALF_PUNCT_SHIFT.iter().find(|e| e.keycap == ch)?.ascii
            }
        }
        _ => return None,
    };
    Some(full_ascii_s1(ascii))
}
/// Key scheme 1 rule 1m (docs/spec/keys-and-composition.md §4.1.1): the 6 empirically measured Win11 Microsoft Bopomofo
/// `Ctrl+<symbol>` full-width punctuation keys; all other `Ctrl+<key>` (including `Ctrl+\`) pass through.
const MS_CTRL_PUNCT: [(char, char); 6] = [
    (',', '，'),
    ('.', '。'),
    (';', '；'),
    ('\'', '、'),
    ('[', '【'),
    (']', '】'),
];

/// Key scheme 1 rule 1m (docs/spec/keys-and-composition.md §4.1.1, Win11 25H2 Microsoft Bopomofo empirical measurement 2026-12-07):
/// the 5 full-width `Ctrl+Shift+<symbol>` punctuation keys.
const MS_CTRL_SHIFT_PUNCT: [(char, char); 5] = [
    ('1', '！'),
    ('/', '？'),
    (';', '：'),
    ('[', '｛'),
    (']', '｝'),
];

/// Resolves key scheme 1 rule 1m `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` punctuation (`docs/spec/keys-and-composition.md` §4.1.1).
pub(super) fn ms_ctrl_punct_of(ch: char, m: u32) -> Option<char> {
    if m == MOD_CONTROL {
        MS_CTRL_PUNCT.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
    } else if m == (MOD_CONTROL | MOD_SHIFT) {
        MS_CTRL_SHIFT_PUNCT.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
    } else {
        None
    }
}

/// Key scheme 1 rule 2b (docs/spec/keys-and-composition.md §4.1.1, Win11 25H2 Microsoft Bopomofo empirical measurement 2026-12-08):
/// the 21 plain symbol/digit follow-up keys after the backtick (`` ` ``) leader key.
const MS_BACKTICK_PLAIN: [(char, char); 21] = [
    ('`', '‵'),
    ('1', '１'),
    ('2', '２'),
    ('3', '３'),
    ('4', '４'),
    ('5', '５'),
    ('6', '６'),
    ('7', '７'),
    ('8', '８'),
    ('9', '９'),
    ('0', '０'),
    ('-', '－'),
    ('=', '＝'),
    ('[', '［'),
    (']', '］'),
    ('\\', '＼'),
    (';', '；'),
    ('\'', '、'),
    (',', '，'),
    ('.', '。'),
    ('/', '／'),
];

/// Key scheme 1 rule 2b (docs/spec/keys-and-composition.md §4.1.1, Win11 25H2 Microsoft Bopomofo empirical measurement 2026-12-08):
/// the 21 `Shift+<symbol/digit>` follow-up keys after the backtick (`` ` ``) leader key.
const MS_BACKTICK_SHIFT: [(char, char); 21] = [
    ('`', '～'),
    ('1', '！'),
    ('2', '＠'),
    ('3', '＃'),
    ('4', '＄'),
    ('5', '％'),
    ('6', '︿'),
    ('7', '＆'),
    ('8', '＊'),
    ('9', '（'),
    ('0', '）'),
    ('-', '＿'),
    ('=', '＋'),
    ('[', '｛'),
    (']', '｝'),
    ('\\', '｜'),
    (';', '：'),
    ('\'', '＂'),
    (',', '＜'),
    ('.', '＞'),
    ('/', '？'),
];

fn ms_backtick_of(ch: char, m: u32) -> Option<char> {
    if m == 0 {
        MS_BACKTICK_PLAIN.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
    } else if m == MOD_SHIFT {
        MS_BACKTICK_SHIFT.iter().find(|&&(c, _)| c == ch).map(|&(_, p)| p)
    } else {
        None
    }
}

/// All 27 non-Zhuyin symbol keys controlled by `Engine::set_half_punct` (bits 0..=26).
pub const HALF_PUNCT_ALL_MASK: u32 = (1u32 << 27) - 1;
/// Default 14 half-width punctuation keys when partial half-width punctuation is enabled:
/// bits 0..=8 (`~ ! @ # $ % ^ & *`), 11 (`_`), 12 (`+`), 15 (`|`), 21 (`` ` ``), 22 (`=`).
pub const HALF_PUNCT_DEFAULT_MASK: u32 = 0x0060_99FF;

struct HalfPunctEntry {
    bit: u32,
    keycap: char,
    ascii: char,
    full0: &'static str,
    full1: &'static str,
    full3: &'static str,
    sec: Option<&'static str>,
    sec3: Option<&'static str>,
}

const HALF_PUNCT_SHIFT: [HalfPunctEntry; 21] = [
    HalfPunctEntry { bit: 0,  keycap: '`',  ascii: '~', full0: "～", full1: "～", full3: "～", sec: None,       sec3: None },
    HalfPunctEntry { bit: 1,  keycap: '1',  ascii: '!', full0: "！", full1: "！", full3: "！", sec: None,       sec3: None },
    HalfPunctEntry { bit: 2,  keycap: '2',  ascii: '@', full0: "＠", full1: "＠", full3: "＠", sec: None,       sec3: None },
    HalfPunctEntry { bit: 3,  keycap: '3',  ascii: '#', full0: "＃", full1: "＃", full3: "＃", sec: None,       sec3: None },
    HalfPunctEntry { bit: 4,  keycap: '4',  ascii: '$', full0: "＄", full1: "＄", full3: "＄", sec: None,       sec3: None },
    HalfPunctEntry { bit: 5,  keycap: '5',  ascii: '%', full0: "％", full1: "％", full3: "％", sec: None,       sec3: None },
    HalfPunctEntry { bit: 6,  keycap: '6',  ascii: '^', full0: "＾", full1: "︿", full3: "……", sec: None,       sec3: Some("＾") },
    HalfPunctEntry { bit: 7,  keycap: '7',  ascii: '&', full0: "＆", full1: "＆", full3: "＆", sec: None,       sec3: None },
    HalfPunctEntry { bit: 8,  keycap: '8',  ascii: '*', full0: "＊", full1: "＊", full3: "＊", sec: None,       sec3: None },
    HalfPunctEntry { bit: 9,  keycap: '9',  ascii: '(', full0: "（", full1: "（", full3: "（", sec: None,       sec3: None },
    HalfPunctEntry { bit: 10, keycap: '0',  ascii: ')', full0: "）", full1: "）", full3: "）", sec: None,       sec3: None },
    HalfPunctEntry { bit: 11, keycap: '-',  ascii: '_', full0: "＿", full1: "＿", full3: "——", sec: None,       sec3: Some("＿") },
    HalfPunctEntry { bit: 12, keycap: '=',  ascii: '+', full0: "＋", full1: "＋", full3: "＋", sec: None,       sec3: None },
    HalfPunctEntry { bit: 13, keycap: '[',  ascii: '{', full0: "『", full1: "『", full3: "『", sec: Some("｛"), sec3: Some("｛") },
    HalfPunctEntry { bit: 14, keycap: ']',  ascii: '}', full0: "』", full1: "』", full3: "』", sec: Some("｝"), sec3: Some("｝") },
    HalfPunctEntry { bit: 15, keycap: '\\', ascii: '|', full0: "｜", full1: "｜", full3: "｜", sec: None,       sec3: None },
    HalfPunctEntry { bit: 16, keycap: ';',  ascii: ':', full0: "：", full1: "：", full3: "：", sec: None,       sec3: None },
    HalfPunctEntry { bit: 17, keycap: '\'', ascii: '"', full0: "“",  full1: "；", full3: "＂", sec: None,       sec3: None },
    HalfPunctEntry { bit: 18, keycap: ',',  ascii: '<', full0: "，", full1: "，", full3: "《", sec: Some("＜"), sec3: Some("＜") },
    HalfPunctEntry { bit: 19, keycap: '.',  ascii: '>', full0: "。", full1: "。", full3: "》", sec: Some("＞"), sec3: Some("＞") },
    HalfPunctEntry { bit: 20, keycap: '/',  ascii: '?', full0: "？", full1: "？", full3: "？", sec: None,       sec3: None },
];

const HALF_PUNCT_PLAIN: [HalfPunctEntry; 6] = [
    HalfPunctEntry { bit: 21, keycap: '`',  ascii: '`',  full0: "·",  full1: "·",  full3: "·",  sec: Some("｀"), sec3: Some("｀") },
    HalfPunctEntry { bit: 22, keycap: '=',  ascii: '=',  full0: "＝", full1: "＝", full3: "＝", sec: None,       sec3: None },
    HalfPunctEntry { bit: 23, keycap: '[',  ascii: '[',  full0: "「", full1: "「", full3: "「", sec: Some("［"), sec3: Some("［") },
    HalfPunctEntry { bit: 24, keycap: ']',  ascii: ']',  full0: "」", full1: "」", full3: "」", sec: Some("］"), sec3: Some("］") },
    HalfPunctEntry { bit: 25, keycap: '\\', ascii: '\\', full0: "、", full1: "＼", full3: "、", sec: None,       sec3: None },
    HalfPunctEntry { bit: 26, keycap: '\'', ascii: '\'', full0: "‘",  full1: "、", full3: "、", sec: None,       sec3: None },
];
/// Option + key and Option + Shift + key -> the character rule 1o puts into the composition (docs/spec/keys-and-composition.md §8.1), position by position
/// the keys of `OPTION_KEYS`. Apple's Zhuyin, measured 2026-11-20 in a VM (macOS 26.6.2) with HID-level key events, every cell.
const OPTION_KEYS: &str = "`1234567890-=[]\\;',./";
const OPTION_PLAIN: &str = "｀１２３４５６７８９０—＝「」、；‘，．／";
const OPTION_SHIFT: &str = "～！＠＃＄％＾＆＊（）＿＋『』｜：“《》？";

/// Rule 1o's character for the keycap `ch` (as the shell sends it: US, unshifted), or none for a key outside the rule. Letters give the full-width
/// lower-case letter, with Shift the upper-case one (measured for a and u; the other letters follow the same pattern, not measured).
fn option_char(ch: char, shift: bool) -> Option<char> {
    if ch.is_ascii_lowercase() {
        return char::from_u32(ch as u32 - 'a' as u32 + if shift { 0xFF21 } else { 0xFF41 });
    }
    let i = OPTION_KEYS.chars().position(|c| c == ch)?;
    (if shift { OPTION_SHIFT } else { OPTION_PLAIN }).chars().nth(i)
}

/// docs/spec/keys-and-composition.md §8.3: built-in punctuation alternatives, used until `set_punctuation` succeeds. From
/// data/lexicon/bopomola-data.txt (McBopomofo, MIT): ， `_punctuation_Standard_<` lines 1093-1097;
/// 。 `_punctuation_Standard_>` 1098-1103; ： `_punctuation_:` 1044-1045; 「 `_punctuation_{`
/// 2302-2308 and 」 `_punctuation_}` 2313-2319 (`_punctuation_[`/`]` hold only 「」); 、
/// `_punctuation_\\` 1105-1106. The other marks have no alternatives there. 『』 (now Shift+[ / Shift+])
/// and the quotes ‘“ (plain and Shift+') are ours, so a mark without Apple's table still reaches its
/// pair and the closing quotes ’”.
const DEFAULT_PUNCT: [(char, &[&str]); 10] = [
    ('，', &["〈", "《", "︿", "︽"]),
    ('。', &["．", "〉", "》", "﹀", "︾"]),
    ('：', &["；"]),
    ('「', &["『", "《", "〔", "｛", "〈", "【", "〖"]),
    ('」', &["』", "》", "〕", "｝", "〉", "】", "〗"]),
    ('、', &["＼", "／"]),
    ('『', &["「", "《", "〔", "｛", "〈", "【", "〖"]),
    ('』', &["」", "》", "〕", "｝", "〉", "】", "〗"]),
    ('‘', &["’"]),
    ('“', &["”"]),
];

/// Built-in punctuation alternatives for marks introduced by key scheme 1 (MS Bopomofo)
/// that are not keys of `DEFAULT_PUNCT`. Consulted ONLY when `key_scheme == 1` and
/// `set_punctuation` has not installed a custom table, keeping `key_scheme == 0` untouched.
const MS_DEFAULT_PUNCT: [(char, &[&str]); 7] = [
    ('【', &["「", "『", "（", "《", "〔", "｛", "〈", "〖"]),
    ('】', &["」", "』", "）", "》", "〕", "｝", "〉", "〗"]),
    ('；', &["："]),
    ('｛', &["（", "「", "『", "【", "《", "〔", "〈"]),
    ('｝', &["）", "」", "』", "】", "》", "〕", "〉"]),
    ('［', &["「", "『", "【", "（", "《", "〔", "｛", "〈"]),
    ('］', &["」", "』", "】", "）", "》", "〕", "｝", "〉"]),
];

fn ms_default_punct_for(c: char) -> Option<Vec<String>> {
    MS_DEFAULT_PUNCT
        .iter()
        .find(|&&(k, _)| k == c)
        .map(|&(_, alts)| alts.iter().map(|s| (*s).to_string()).collect())
}
/// docs/spec/keys-and-composition.md §8.3 limits on a table passed to `set_punctuation`.
const PUNCT_TABLE_MAX_BYTES: usize = 64 * 1024;
const PUNCT_TABLE_MAX_LINES: usize = 1000;

/// docs/spec/semantic-rerank.md §5.2: `text` ends, after at most one ASCII space, with 2-32 ASCII letters not preceded by an ASCII letter or
/// digit. Returns the character index where the word starts and the text from there (the word and that space). Only ASCII decides.
fn english_tail(text: &str) -> Option<(usize, String)> {
    let body = text.strip_suffix(' ').unwrap_or(text);
    let n = body.chars().rev().take_while(char::is_ascii_alphabetic).count();
    if !(2..=32).contains(&n) || body.chars().rev().nth(n).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let at = body.chars().count() - n;
    Some((at, text.chars().skip(at).collect()))
}

fn default_punct() -> HashMap<char, Vec<String>> {
    DEFAULT_PUNCT.iter().map(|(k, v)| (*k, v.iter().map(|s| s.to_string()).collect())).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Standard,
    Eten,
    Flypy,
    /// Toneless continuous Hanyu Pinyin (`docs/spec/pinyin.md`).
    Pinyin,
}

impl Layout {
    fn keys(self) -> &'static str {
        match self {
            Layout::Standard => KEYS_STANDARD,
            Layout::Eten => KEYS_ETEN,
            Layout::Flypy | Layout::Pinyin => "",
        }
    }
    fn tone_keys(self) -> &'static [char; 4] {
        match self {
            Layout::Standard => &TONE_KEYS_STANDARD,
            Layout::Eten => &TONE_KEYS_ETEN,
            Layout::Flypy | Layout::Pinyin => &['\0'; 4],
        }
    }
    /// (column 0 initial / 1 medial / 2 final, symbol) of an unshifted key.
    pub fn symbol_of(self, key: char) -> Option<(usize, char)> {
        let i = self.keys().chars().position(|c| c == key)?;
        let sym = SYMBOLS.chars().nth(i)?;
        Some((if i < 21 { 0 } else if i < 24 { 1 } else { 2 }, sym))
    }
    /// Tone index 1..=4 (marks ˊˇˋ˙) of an unshifted key; space is handled by the caller.
    fn tone_of(self, key: char) -> Option<usize> {
        self.tone_keys().iter().position(|&c| c == key).map(|i| i + 1)
    }
    /// Mark (ˊˇˋ˙) of a tone key; `None` for any other key (Space, tone 1, is the caller's).
    pub(crate) fn key_tone_mark(self, key: char) -> Option<char> {
        self.tone_of(key).and_then(|i| TONE_MARKS[i].chars().next())
    }
    /// Inverse of `symbol_of`, for building key presses from a reading.
    pub fn key_of_symbol(self, sym: char) -> Option<char> {
        let i = SYMBOLS.chars().position(|c| c == sym)?;
        self.keys().chars().nth(i)
    }
    /// Key of a tone mark (ˊˇˋ˙); `None` for anything else (tone 1 uses the space bar, and layouts without tone keys return `None`).
    pub fn key_of_tone(self, mark: char) -> Option<char> {
        let i = TONE_MARKS[1..].iter().position(|m| m.chars().next() == Some(mark))?;
        let k = self.tone_keys()[i];
        (k != '\0').then_some(k)
    }
}

/// The fuzzy flags the decoder, the window and the learning guard read (docs/spec/decoder.md §6.1): the Eten layout has no standard
/// keyboard rows, so it never reads the adjacent-key bit; Double Pinyin (`Layout::Flypy`) only applies the four sound pairs (`FUZZY_SOUND`);
/// every other bit, and the standard layout, as set.
pub fn effective_fuzzy_for(layout: Layout, flags: u32) -> u32 {
    match layout {
        Layout::Standard => flags,
        Layout::Eten => flags & !FUZZY_ADJACENT,
        Layout::Flypy => flags & FUZZY_SOUND,
        Layout::Pinyin => 0,
    }
}

/// Which trigger of the direct revert fired (docs/spec/english-mixed.md §3.2; tool hook `Engine::english_reverted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revert {
    /// (a) a key over the symbol already in its column, or a key that would overflow the record.
    Overwrite,
    /// (b) a key in a column before one that is filled.
    Order,
    /// (c) a missing syllable, or Space after overwrites leave only a literal initial.
    Missing,
    /// The closing key of a syllable the lexicon has, read as English by the comparison of docs/spec/english-mixed.md §16.
    Auto,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Char = 1,
    Space,
    Enter,
    Backspace,
    Delete,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Tab,
    /// Only the vertical candidate window takes these (docs/spec/macos-shell.md §8.6.2); the shell sends them
    /// only then. Anywhere else they pass through and change nothing.
    PageUp,
    PageDown,
    /// Right-hand numeric keypad character key (`0`-`9`, `.`, `+`, `-`, `*`, `/`, `=`; `NUMPAD-1`).
    Keypad,
}

impl KeyKind {
    /// ABI code (1..=16) to kind.
    pub fn from_code(code: u32) -> Option<KeyKind> {
        use KeyKind::*;
        [Char, Space, Enter, Backspace, Delete, Esc, Left, Right, Up, Down, Home, End, Tab, PageUp, PageDown, Keypad]
            .get((code as usize).checked_sub(1)?)
            .copied()
    }
}

/// Key event. `ch` is the keycap character without Shift for `Char`, or the keypad character for `Keypad`; ignored for other kinds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub kind: KeyKind,
    pub ch: char,
    pub modifiers: u32,
}

impl Key {
    pub fn new(kind: KeyKind) -> Key {
        Key { kind, ch: '\0', modifiers: 0 }
    }
    pub fn ch(ch: char, modifiers: u32) -> Key {
        Key { kind: KeyKind::Char, ch, modifiers }
    }
    pub fn keypad(ch: char, modifiers: u32) -> Key {
        Key { kind: KeyKind::Keypad, ch, modifiers }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Commit,
    Discard,
    /// The unfinished syllable goes first (every unit of the abbreviation composer, what Esc clears under rule 12), then as `Commit`
    /// (docs/spec/keys-and-composition.md §7.2; the shell's switch to English where the ASCII state cannot keep the composition, §9.2).
    CommitFinished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// Data files missing or unparsable (ABI code 3).
    LoadFailed,
    /// Decode failure; the engine has already reset itself (ABI code 4).
    Internal,
}

/// What the shell needs after one key. Holds input text, so no `Debug`.
#[derive(Clone, PartialEq)]
pub struct Output {
    pub handled: bool,
    pub commit: String,
    pub preedit: String,
    pub cursor_utf16: u32,
    /// Collapsed: the current page, at most `PAGE_SIZE`. Expanded: the visible rows from `top`, at
    /// most `GRID_ROWS * PAGE_SIZE`.
    pub candidates: Vec<String>,
    /// Index within `candidates`; `None` when candidates are closed.
    pub selected: Option<usize>,
    /// 0 = collapsed single row; `PAGE_SIZE` = expanded (each row is one page).
    pub columns: u32,
    /// Position of `candidates[0]` in the whole list (what `Engine::pick` offsets from); 0 when closed.
    pub first: u32,
    /// Length of the whole list; 0 when closed.
    pub total: u32,
    /// docs/spec/macos-shell.md §8.6.2: 0 horizontal (or no candidates), 1 the vertical candidate window (fixed
    /// when it opened), 2 the vertical prediction row, entered or not (it follows the setting on every output, docs/spec/macos-shell.md §8.6.4).
    pub vertical: u32,
    /// docs/spec/english-mixed.md §4.6: the open English run in `preedit`, start and length in UTF-16 code units; both 0 when no run
    /// is open.
    pub english_run_utf16_start: u32,
    pub english_run_utf16_len: u32,
    /// docs/spec/windows-tip.md §3.10, §4.4: the active word/span in `preedit`, start and length in UTF-16 code units; both 0 when composition is empty.
    pub active_span_utf16_start: u32,
    pub active_span_utf16_len: u32,
    /// docs/spec/keys-and-composition.md §4.1.6: what the numbered cells are picked with, for their labels: 0 the digits 1-9 (or nothing to pick), 1 the
    /// letters of `SELECT_LETTERS`.
    pub candidate_keys: u32,
    /// docs/spec/keys-and-composition.md §4.1.7: a part of the composition is marked, and the active span is that part.
    pub user_word_marking: bool,
    /// What Enter did with the marked word, in the output of that key alone.
    pub user_word_result: Option<MarkedWord>,
}

/// docs/spec/keys-and-composition.md §4.1.6: the keys of cells 1-9 with `set_selection_keys(1)`.
pub const SELECT_LETTERS: &str = "asdfghjkl";

/// What `Engine::en_cache` builds: the best entry of every word of the English table, for one (lexicon, model, table).
struct EnWords {
    key: (usize, (u64, usize, usize)),
    words: DigitWords,
}

#[cfg(test)]
thread_local! {
    /// Tests: how often this thread has built the digit row's tables (`digit_env`) and the English table's words (`en_cache`).
    static WORD_TABLES_BUILT: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// One word of the displayed best path.
#[derive(Clone)]
struct PathWord {
    word: String,
    lp: f64,
    /// The decoded word matched a rule 10 record (`DecodedWord.5` is set). Its lp is its own entry's: the pool is the unlifted decode (docs/spec/learning.md §7.2),
    /// so the marker is information about the path, not what the learning guard or `total_score` decide by.
    sinit: bool,
    is_punct: bool,
    delta: f64,
    /// Syllables the word covers (punctuation is 1).
    syllables: usize,
    /// The Han part of a mixed word, put out through the decoder's edge (`DecodedWord.6`, docs/spec/decoder.md §4.7): `lp` is the edge's whole score.
    mixed: bool,
}

/// docs/spec/prediction.md §3.5: the key of an English completion in the row of an open run (no record is ever kept under it).
const EN_WORD_KEY: &str = "^enword";

/// docs/spec/keys-and-composition.md §5.3: the window W (characters) when no small model is loaded, so the head freeze does not depend on one: the shipping
/// model's `ctx` 64 minus 3. With a model loaded W is its `ctx - 3`.
const CAP_WINDOW_NO_MODEL: usize = 61;
/// docs/spec/keys-and-composition.md §5.3: once a free stretch is longer than W the freeze goes on down to W - H characters, so a head that has left the
/// window is not decoded again and only about one key in H decodes twice (measured: with H = 0 almost every key past W froze one more word and
/// decoded twice, 26 ms against 13 to 17 expected).
const CAP_BUFFER: usize = 16;

/// docs/spec/keys-and-composition.md §5.3 step 3: a word that was not frozen before the key is not frozen when it ends less than this many syllables
/// before the longest common prefix of the syllables before and after the key, i.e. right at the edit. Typing in the middle of a long stretch
/// would otherwise freeze the syllable just typed as a single character on the next key (Home, ㄉㄧㄢˋ, ㄋㄠˇ showed 店腦), and a word of
/// several syllables could not form any more. Four is the longest word the typing is likely still completing (`PREDICT_BACK` is five for
/// the prediction row). Words that were already frozen are put back whatever their distance (release-then-refreeze, tests 3 and 4).
const CAP_EDGE: usize = 4;

/// What `cap_snapshot` keeps of the state before a key (docs/spec/keys-and-composition.md §5.3 step 1).
struct CapSnap {
    /// Each word of `path` with the syllables it covers.
    path: Vec<(String, usize)>,
    syls: Vec<String>,
    generation: u64,
    /// The ranges of the frozen words of the composition before the key (the pieces of a Backspace included).
    frozen: Vec<(usize, usize)>,
}

#[derive(Clone)]
struct Fixed {
    start: usize,
    end: usize,
    word: String,
    /// S4: the text the span showed before the candidate pick, when the pick is a pending learn
    /// (chosen while learning was on, not punctuation). Learned at commit if still on and different.
    /// `Some("")` is a prediction pick (docs/spec/learning.md §4.3): nothing was displaced, so nothing halves.
    pre: Option<String>,
    /// The context key a prediction pick is recorded under, fixed when the row was built: re-decoding after the pick can
    /// change the text before the start, so the commit must not recompute it (docs/spec/learning.md §4.3). `None` for candidate picks.
    key: Option<String>,
    /// Fixed by the engine, not a setting (docs/spec/keys-and-composition.md §6.3): the words outside a candidate re-pick or a
    /// prediction pick (docs/spec/keys-and-composition.md §6.3), and the pieces a Backspace leaves of a deleted word (docs/spec/keys-and-composition.md §6.5). Never learned.
    /// Released when a newly typed syllable merges with it into a lexicon word (docs/spec/keys-and-composition.md §6.4; the merged word decodes
    /// freely since docs/spec/keys-and-composition.md §6.4) and when the candidate window's ⌘⌫ forgets an entry in effect over a span it overlaps
    /// (docs/spec/keys-and-composition.md §6.6); the Backspace pieces also when any syllable is typed (`split_off`, docs/spec/keys-and-composition.md §6.5).
    frozen: bool,
    /// A frozen single character a Backspace or Delete left of the word it deleted from (docs/spec/keys-and-composition.md §6.5). Any newly typed
    /// syllable drops all of these before it decodes (docs/spec/keys-and-composition.md §6.5); nothing else does.
    split_off: bool,
    /// The synthetic sentence-start keys the displaced word was shown under when this candidate pick was made, when the
    /// span's context key was `^`: `^>` + the next reading, and for a single character the mid and fine keys the syllables after it
    /// made then (docs/spec/learning.md §7.1). The commit halves the displaced word under each one that is not a key of the commit
    /// (the user may have typed on after the pick). Empty otherwise.
    pick_keys: Vec<String>,
    /// docs/spec/english-mixed.md §3.2 (docs/spec/english-mixed.md §3.3, §5.2): for an English token a revert made, the unfinished syllable (tone 1) the
    /// keys would have made when the lexicon has it, so the token can be turned back into that Chinese syllable. `None` for every other fixed word.
    zh: Option<String>,
    /// docs/spec/learning.md §8.5: the new words (reading, word) of the path this pick displaced, chosen while learning was on;
    /// each is halved at a commit with learning on.
    displaced_new: Vec<(Vec<String>, String)>,
    /// docs/spec/english-mixed.md §5.7: for an English token, the mixed word behind it. Default for every other fixed word.
    mixed: MixedMark,
    /// docs/spec/english-mixed.md §4.4: for an English token that shows the table's writing of the English part (the path shown takes the mixed word behind
    /// it), the text it had before: it comes back when the path no longer takes the mixed word. `None` for every other fixed word.
    own: Option<String>,
    /// docs/spec/english-mixed.md §4.3: for the token a split at the closing key made, when the keys of the run (with the tone key that closed it) are an
    /// English word the core knows: those keys and the syllable the split made. The window lists the word while that syllable alone stands
    /// behind the token with the cursor at the end (`mixed_sweep` drops it otherwise).
    whole: Option<(String, String)>,
    /// Partial half-width punctuation (`set_half_punct`): unit inserted via `half_punct_of`, so `open_candidates` expands it to its full-width alternatives.
    from_half_punct: bool,
    /// Digit token emitted from a main-keyboard digit run (`digit_layer.rs`), eligible for middle-position orphan-neutral recovery (`try_promote_orphan_digits`).
    /// Literal keypad digits and `insert_symbol` tokens keep `false` so explicit numeric input is never converted into Chinese.
    from_digit_run: bool,
    /// docs/spec/prediction.md §3.4: one character of a learned word that had to be fixed character by character: which one, and of how many. While
    /// all of them are there it is no part of a new word (docs/spec/learning.md §8.2).
    piece: Option<(usize, usize)>,
    /// docs/spec/keys-and-composition.md §4.1.7: the score (lp and delta) this word was shown with, or the word this character is of, when it is held beside an
    /// added word and the syllables as typed do not have it: there is no other for it. `None` for every other fixed word.
    shown_lp: Option<(f64, f64)>,
    /// docs/spec/english-mixed.md §5.3: for an English token, its text is one the user chose and not the table's to change: typed in the ASCII state or
    /// picked from a list of writings. `false` for every other fixed word.
    en_verbatim: bool,
}

/// docs/spec/english-mixed.md §5.7: the mixed word behind one English token.
#[derive(Clone, Copy, Default, PartialEq)]
struct MixedMark {
    /// The user chose the token's writing, or the English word a split took apart: the table's word is no candidate behind this token again.
    dead: bool,
    /// The syllables behind the token came from the row of the open English run with learning on (docs/spec/learning.md §4.3), this many: recorded at the
    /// commit when the text shown over the token and them is that row's writing. 0: no such pick.
    picked: usize,
}

impl Fixed {
    /// A word the engine fixed on its own (docs/spec/keys-and-composition.md §6.3): not learned, not a user choice.
    fn frozen(start: usize, end: usize, word: String) -> Self {
        Fixed { start, end, word, pre: None, key: None, pick_keys: Vec::new(), zh: None, frozen: true, split_off: false, displaced_new: Vec::new(), mixed: MixedMark::default(), own: None, whole: None, from_half_punct: false, from_digit_run: false, piece: None, shown_lp: None, en_verbatim: false }
    }
}


/// One item of the prediction row: the word, the compatible reading that scored it, and the syllable index where
/// the word starts.
struct Pred {
    word: String,
    reading: Vec<String>,
    start: usize,
    /// The start's context key (`context_key` of the left context and the display before the start).
    key: String,
    /// Decayed weight of the learned (key, reading, word) record at the start's context (0: not learned).
    weight: f64,
    /// Whether this item came from zero-key next-word prediction (`PGroup::Next`, `PRED-CHAIN-2`).
    from_next: bool,
}

/// docs/spec/keys-and-composition.md §4.1.1 rule 16u: what the first Up press of a run fixed. The run goes on only while the syllables and the cursor are
/// as the last press left them and the character before the cursor is the one it put there; anything else starts a new run.
struct UpRun {
    syls: Vec<String>,
    cursor: usize,
    /// The character shown at the first press, then the single characters of the syllable in §6.1 order.
    base: Vec<String>,
    /// The positions in `base` the next presses take (2, then 1, those that exist); empty: the next press opens the window.
    steps: Vec<usize>,
    /// The character the last press put before the cursor.
    shown: String,
}

struct Cands {
    /// (word, length in syllables)
    list: Vec<(String, usize)>,
    sel: usize,
    expanded: bool,
    /// First visible grid row while expanded; keeps the selected row inside `GRID_ROWS`. Set to the
    /// selected page on expand, so the first row is the page the collapsed bar showed (docs/spec/macos-shell.md §8.4).
    top: usize,
    /// docs/spec/macos-shell.md §8.6.2: the orientation at the moment the window opened. A vertical window
    /// never expands; `first` is the list position of its first visible row.
    vertical: bool,
    first: usize,
    /// docs/spec/keys-and-composition.md §4.3: the window opened under key scheme 1 (`set_key_scheme`), fixed when it opened like `vertical`. A vertical one then
    /// moves by whole pages (`candidate_key_ms`), so `first` is always a multiple of `PAGE_SIZE` (or `WIN_EXPAND_PAGE` when 3-column expanded).
    ms: bool,
    /// Whether vertical 3-column expand (`set_vertical_expand`) was enabled when the window opened.
    win_expand: bool,
    /// docs/spec/english-mixed.md §6: the last two items are the lower and upper case of a short word (`ENGLISH_SHORT`) the syllable at
    /// this position was typed as; choosing one swaps that one syllable for an English token. Judged by the item's index, never by
    /// a length field.
    short: Option<(usize, String)>,
    /// Fuzzy input (docs/spec/decoder.md §6.2): list position -> the lexicon reading of a word that was found
    /// through a tolerant reading. Choosing such a word rewrites the span to that reading. Empty without fuzzy input.
    alt: HashMap<usize, Vec<String>>,
    /// docs/spec/english-mixed.md §3.3, §5.2: the window of an English token that a revert made (docs/spec/english-mixed.md §3.2); its last item is the
    /// Chinese syllable the keys typed, and this is that syllable's reading (the token's reading is replaced by it when it is chosen).
    zh: Option<String>,
    /// A single token replacing several units: the mixed word (§5.7), or the original English spelling of a
    /// syllable, possible digits and an English tail (§3.2). No other item spans the English token and its neighbours.
    combined: Option<(String, usize)>,
    /// docs/spec/prediction.md §5: the prediction row's items the window opened with. They are the first `rows.len()`
    /// entries of `list` (the length field of a list entry cannot mark them). Choosing one whose
    /// reading is longer than or differs from the typed syllables is choosing it from the row; one over exactly those
    /// syllables is a re-pick (`choose`). They go with the window when it closes.
    rows: Vec<Pred>,
    /// docs/spec/english-mixed.md §7.7: the last item is not a lexicon entry but the other reading of digit keys (the digits of a syllable
    /// that just closed, or the syllable of the last digit tokens). Judged by the item's index, never by a length field.
    dalt: Option<DigitAlt>,
    /// contract win-fix-e §3.1: locked starting syllable index for `key_scheme == 1` (`None` uses the legacy cursor-left range).
    anchor_start: Option<usize>,
    /// Key scheme 2 symbol menu (docs/spec/keys-and-composition.md §4.1.2): 1 the first level (its `list` is the entries of `Engine::sym_menu`), 2 the second level (the
    /// symbols of one category), 0 any other window. A symbol menu window takes only the keys of a window (`dispatch_key`), and choosing an item inserts or descends (`choose_symbol`).
    sym: u8,
}

impl Cands {
    fn new(list: Vec<(String, usize)>, vertical: bool, ms: bool, win_expand: bool) -> Cands {
        Cands { list, sel: 0, expanded: false, top: 0, vertical, first: 0, ms, win_expand, short: None, alt: HashMap::new(), zh: None, combined: None, rows: Vec::new(), dalt: None, anchor_start: None, sym: 0 }
    }

    fn scroll(&mut self) {
        let row = self.sel / PAGE_SIZE;
        if row < self.top {
            self.top = row;
        } else if row >= self.top + GRID_ROWS {
            self.top = row + 1 - GRID_ROWS;
        }
    }

    /// After the list changed under an open window (a ⌘⌫ that removed or reordered items), with `sel` already set
    /// inside the new list: keep `first` within what ↑, ↓ and Page Down reach (the last row shows the last item).
    fn reclamped(mut self) -> Self {
        if self.vertical && self.expanded && self.list.len() <= PAGE_SIZE {
            self.expanded = false;
            self.first = 0;
        }
        let page = if self.vertical && self.expanded { WIN_EXPAND_PAGE } else { PAGE_SIZE };
        self.first = self.first.min(self.sel).min(self.list.len().saturating_sub(page));
        if self.sel >= self.first + page {
            self.first = self.sel + 1 - page;
        }
        if self.ms && self.vertical {
            self.first = self.sel / page * page; // whole pages (§4.3)
        }
        self.top = self.top.min(self.list.len().saturating_sub(1) / PAGE_SIZE);
        if !self.vertical && self.expanded {
            self.scroll();
        }
        self
    }

    /// (position of the first output candidate, how many are output).
    fn window(&self) -> (usize, usize) {
        let len = self.list.len();
        if self.vertical {
            let page = if self.expanded { WIN_EXPAND_PAGE } else { PAGE_SIZE };
            (self.first, (len - self.first).min(page))
        } else if self.expanded {
            let first = self.top * PAGE_SIZE;
            (first, (len - first).min(GRID_ROWS * PAGE_SIZE))
        } else {
            let first = self.sel / PAGE_SIZE * PAGE_SIZE;
            (first, (len - first).min(PAGE_SIZE))
        }
    }

    /// Maps a zero-based digit offset `d` (`0..9` for keys `'1'..='9'`) to the candidate list index on the visible page or expanded grid (`docs/spec/keys-and-composition.md` §4.1, §4.3).
    fn digit_index(&self, d: usize) -> Option<usize> {
        let (first, n) = self.window();
        let idx = if self.vertical && self.expanded {
            let col = (self.sel - first) / PAGE_SIZE;
            first + col * PAGE_SIZE + d
        } else if self.expanded {
            self.sel / PAGE_SIZE * PAGE_SIZE + d
        } else {
            first + d
        };
        (idx < first + n).then_some(idx)
    }
}

/// Loaded bigram model and the capped lexicon built from it (decoding only).
#[derive(Clone)]
struct LmState {
    lm: Arc<Lm>,
    capped: Arc<CappedLexicon>,
}

#[cfg(test)]
impl Engine {
    /// The loaded lexicon and model, for tests of the decoder.
    pub(crate) fn lm_parts(&self) -> (&CappedLexicon, &Lm) {
        let st = self.lm.as_ref().expect("a model is loaded");
        (&st.capped, &st.lm)
    }
}

/// docs/spec/english-mixed.md §2: a Zhuyin replay (`Engine::replay`): the syllables completed, then the unfinished syllable's columns,
/// shadow and key record.
#[derive(Default)]
struct Replay {
    done: Vec<String>,
    pend: [Option<char>; 3],
    shadow: [Option<Shadow>; 3],
    typed: String,
    /// docs/spec/english-mixed.md §16.1: the unfinished syllable's counts (`pend_dup`, `pend_rev`), as typing these keys counts them.
    dup: u32,
    rev: bool,
}

/// A shadow entry: the keycap and its arrival rank (see `Engine::shadow_key`).
type Shadow = (char, u8);

/// The columns, the shadow and the key record of an unfinished syllable (`Engine::revert_point`).
type RevertPoint = ([Option<char>; 3], [Option<Shadow>; 3], String);

/// How an engine reads its ten large bundled files (docs/spec/c-abi.md §5.6, MEM-MODE-SWITCH-1, SPEEDFIRST-FULLMAP): `lexicon-core.sjlx`,
/// `tinylm.sjtl` and the eight read through `BlockFile` (the model, its index, classes, Kneser-Ney side file, both trigram tables, the
/// colloquial table and `predidx-core.sjpi`).
/// Fixed when the engine is built and kept on it (and on its `Shared`): every later `load_*` of that engine uses it, and an engine built
/// with `new_shared` has its source's. Changing the mode therefore means building a whole new engine. Both modes give the same scores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum AssetMode {
    /// Read on demand into small reusable buffers (the shipped default of the core; the C ABI's process-wide value starts here).
    #[default]
    MemoryFirst = 0,
    /// Keep the files mapped for the engine's life (checked on that mapping; read without `BlockCache`).
    SpeedFirst = 1,
}

impl AssetMode {
    /// The mode for a C ABI value; `None` outside 0 and 1.
    pub fn from_u32(v: u32) -> Option<AssetMode> {
        match v {
            0 => Some(AssetMode::MemoryFirst),
            1 => Some(AssetMode::SpeedFirst),
            _ => None,
        }
    }
}

/// What an engine hands over to build the next one without reading the model files again (docs/spec/c-abi.md §5.4, `Engine::share`,
/// `Engine::new_shared`): the loaded n-gram model (its `.sjlm` model, `.sjli` index, `classes.sjc`, `kn.sjkn` and the two trigram tables
/// `trigram*.sjt3` inside it are `BlockFile` handles read through the shared 4 KiB `BlockCache`, sharing O(1) FDs), the small model
/// (persistent read-only `mmap::Mapped`), the colloquial table (`BlockFile` + `BlockCache`), the always-on lexicon (`BlockFile` + `BlockCache`) and
/// prediction index (`BlockFile` + `BlockCache`), the reading table, the checked `load-derived.sjld` (its bytes, read once), the digit table and the English
/// follower table, all `Arc`s, plus the data folder. It owns no raw user text,
/// left context, composition, candidates, or learner data, and borrows nothing from the engine, so it outlives it. Model weights and
/// tables never change after creation; `TinyLm` holds only internal inference scratch buffers (`Mutex<Option<Scratch>>`,
/// docs/spec/privacy.md §5.2) and Apple purgeable-slab state.
pub struct Shared {
    data_dir: PathBuf,
    /// The source engine's load mode: an engine built from these parts keeps it.
    asset_mode: AssetMode,
    /// The always-on lexicon (no pack layer, no rerank-protect rows) and its capped entries (with the core's part of the prediction index and
    /// of the legal tails once built): the new engine puts its packs over them as a layer and reads none of the lexicon files again.
    lex_core: Arc<Lexicon>,
    capped_core: Arc<crate::lm::CappedCore>,
    lm: Arc<Lm>,
    tinylm: Option<Arc<TinyLm>>,
    colloquial: Option<Arc<ColloquialTable>>,
    reading: Option<Arc<crate::reading::ReadingDecode>>,
    /// Whether the source engine's reading table is the table of the always-on lexicon alone (`Lexicon::reading_table_is_the_cores`): else it counts rows
    /// of that engine's packs.
    src_reading_is_core: bool,
    digit_table: Option<Arc<DigitTable>>,
    en_table: Option<Arc<EnglishTable>>,
    auto_table: Option<Arc<AutoTable>>,
    /// The table of `word-boost.tsv` alone, as the source engine checked it against the lexicon files (docs/spec/decoder.md §4.8): reused when the
    /// file still holds the bytes it was read from. The pack tables are not kept: each engine reads those of its own packs.
    word_boost: Option<Arc<WordBoost>>,
    /// The checked `load-derived.sjld` of the source engine, if it had one: the new engine does not open the folder's, which an upgrade may have replaced.
    derived: Option<Arc<LoadDerived>>,
}

impl Shared {
    /// The reading table the source engine decodes with (tests).
    pub fn reading_table(&self) -> Option<&Arc<crate::reading::ReadingDecode>> {
        self.reading.as_ref()
    }
}

/// The addresses `Engine::part_ptrs` reports (0 for a part the engine has none of).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartPtrs {
    pub lm: usize,
    pub tinylm: usize,
    pub colloquial: usize,
    pub reading: usize,
    pub digit_table: usize,
    pub en_table: usize,
}

/// R2: holds user input / candidate surfaces, so none of these structs derive Debug.
struct FlypyConfirmed {
    word: String,
    reading: Vec<String>,
    raw: String,
    displaced: Option<Displaced>,
    is_new: bool,
    is_single_key: bool,
    decoded_parts: Vec<FlypyDecodedWord>,
    displaced_new: Vec<(Vec<String>, String)>,
    is_english: bool,
    is_ascii_symbol: bool,
    en_verbatim: bool,
    en_own: Option<String>,
    en_mixed_learn: Option<(String, Vec<String>, String)>,
}

impl FlypyConfirmed {
    fn english(word: String, raw: String, en_verbatim: bool) -> Self {
        Self {
            word,
            reading: Vec::new(),
            raw,
            displaced: None,
            is_new: false,
            is_single_key: false,
            decoded_parts: Vec::new(),
            displaced_new: Vec::new(),
            is_english: true,
            is_ascii_symbol: false,
            en_verbatim,
            en_own: None,
            en_mixed_learn: None,
        }
    }

    fn ascii_symbol(ch: String) -> Self {
        Self {
            word: ch.clone(),
            reading: Vec::new(),
            raw: ch,
            displaced: None,
            is_new: false,
            is_single_key: false,
            decoded_parts: Vec::new(),
            displaced_new: Vec::new(),
            is_english: false,
            is_ascii_symbol: true,
            en_verbatim: false,
            en_own: None,
            en_mixed_learn: None,
        }
    }

    fn is_ascii_token(&self) -> bool {
        self.is_english || self.is_ascii_symbol
    }
}

struct FlypyDecodedWord {
    word: String,
    span_len: usize,
    reading: Vec<String>,
    is_mixed: bool,
}

const FLYPY_TRAILING_HEAD: usize = 5;
const FLYPY_TRAILING_CAP: usize = 18;
const FLYPY_PRED_CAP: usize = 3;
/// Pure-LM log10 floor protecting common single-word Chinese decodes (`錯的` -5.27, `馬克` -4.44, `那麼` -3.60)
/// while allowing obscure overlay/surname entries (`普桑` -6.40, `寺澤` -6.40) to yield to higher-probability English.
const FLYPY_SINGLE_WORD_PROTECT_LP: f64 = -6.1;

#[derive(Clone, Copy)]
struct FlypyCandView {
    vertical: bool,
    ms: bool,
    win_expand: bool,
}

struct FlypyCandMeta {
    reading: Vec<String>,
    span_len: usize,
    key_len: usize,
    is_new: bool,
    is_whole_sentence: bool,
    is_single_key: bool,
    is_completion: bool,
    is_english: bool,
    en_verbatim: bool,
    keep_prefix_mixed: bool,
}

enum FlypyCandPromo {
    None,
    RawKeys,
    Mixed(String, usize),
}

/// What `flypy_english_match` says of some keys.
#[derive(Clone, Copy, Default)]
struct FlypyEnglishMatch {
    /// 2 to `ENGLISH_RUN_MAX` lower-case letters.
    valid: bool,
    /// A word of the table of writings or of `english.tsv`: what the keys are taken for hangs on this and never on the setting (docs/spec/english-mixed.md §4.9).
    known: bool,
    /// The table's writing to show; `None` also when the setting leaves the word as typed.
    writing: Option<&'static str>,
}

struct FlypyRunMixedRow {
    word: String,
    reading: Vec<String>,
    count: u64,
    weight: f64,
    key: String,
}

#[derive(Default)]
struct FlypyState {
    raw_buf: String,
    confirmed: Vec<FlypyConfirmed>,
    decoded: Vec<FlypyDecodedWord>,
    promoted_mixed: Option<(String, usize)>,
    trailing_raw: String,
    preedit_unconfirmed: String,
    cand_meta: Vec<FlypyCandMeta>,
    rerank_readings: Vec<Vec<(String, usize, Vec<String>, bool)>>,
    en_run: String,
    en_run_ascii: bool,
    /// `Engine::run_lower` of `en_run`.
    en_run_lower: Option<usize>,
}

impl FlypyState {
    fn is_empty(&self) -> bool {
        self.raw_buf.is_empty() && self.confirmed.is_empty() && self.en_run.is_empty()
    }
    /// Whether any field holds something of a composition, also one `is_empty` does not look at.
    #[cfg(test)]
    fn holds_text(&self) -> bool {
        let FlypyState { raw_buf, confirmed, decoded, promoted_mixed, trailing_raw, preedit_unconfirmed, cand_meta, rerank_readings, en_run, en_run_ascii: _, en_run_lower } = self;
        !(raw_buf.is_empty() && confirmed.is_empty() && decoded.is_empty() && trailing_raw.is_empty() && preedit_unconfirmed.is_empty())
            || !(cand_meta.is_empty() && rerank_readings.is_empty() && en_run.is_empty())
            || promoted_mixed.is_some()
            || en_run_lower.is_some()
    }
    fn clear(&mut self) {
        self.raw_buf.clear();
        self.confirmed.clear();
        self.decoded.clear();
        self.promoted_mixed = None;
        self.trailing_raw.clear();
        self.preedit_unconfirmed.clear();
        self.cand_meta.clear();
        self.rerank_readings.clear();
        self.en_run.clear();
        self.en_run_ascii = false;
        self.en_run_lower = None;
    }
    /// The texts and lists of an ended composition, with their allocations (`super::wipe`, `release`).
    fn wipe(&mut self) {
        for s in [&mut self.raw_buf, &mut self.trailing_raw, &mut self.preedit_unconfirmed, &mut self.en_run] {
            wipe(s);
        }
        release(&mut self.confirmed);
        release(&mut self.decoded);
        release(&mut self.cand_meta);
        release(&mut self.rerank_readings);
    }
    /// The open English run as shown (`run_as_shown`).
    fn en_run_shown(&self) -> Cow<'_, str> {
        run_as_shown(&self.en_run, self.en_run_lower)
    }
    /// The run goes; its text as shown.
    fn take_en_run_shown(&mut self) -> String {
        let (run, at) = (std::mem::take(&mut self.en_run), self.en_run_lower.take());
        match run_as_shown(&run, at) {
            Cow::Owned(shown) => shown,
            Cow::Borrowed(_) => run,
        }
    }
    /// The run lost letters at its end: the mark goes with its letter.
    fn trim_en_run_lower(&mut self) {
        self.en_run_lower = self.en_run_lower.filter(|&at| at < self.en_run.len());
    }
    fn confirmed_text(&self) -> String {
        let mut s = String::new();
        for c in &self.confirmed {
            s.push_str(&c.word);
        }
        s
    }
    fn confirmed_raw(&self) -> String {
        let mut s = String::new();
        for c in &self.confirmed {
            s.push_str(if c.raw.is_empty() { &c.word } else { &c.raw });
        }
        s
    }
    fn decoded_text(&self) -> String {
        let mut s = String::new();
        for d in &self.decoded {
            s.push_str(&d.word);
        }
        s
    }
}

/// Punctuation leader / candidate popup for `Layout::Flypy` and `Layout::Pinyin` (issue #332).
/// Holds user-facing punctuation surfaces; intentionally does not derive `Debug` (R2).
enum PunctPopup {
    /// Backtick leader active, awaiting a follow-up key, `Enter`, `Esc`, or `Backspace`.
    /// `ms` latches whether the leader opened under key scheme 1 (`ms_backtick_of`) or scheme 0/2 (`flypy_punct_with_origin`).
    Leader { ms: bool },
    /// Punctuation candidate window open for `mark` (appended to `preedit`).
    /// `cands.ms` latches the key scheme it opened under.
    Window { mark: String, cands: Cands },
}

impl PunctPopup {
    /// Returns the suffix appended to `preedit` while this popup is active (`docs/spec/keys-and-composition.md` §2.3).
    fn preedit_suffix(&self) -> &str {
        match self {
            PunctPopup::Leader { .. } => "`",
            PunctPopup::Window { mark, .. } => mark.as_str(),
        }
    }
}

pub struct Engine {
    lex: Arc<Lexicon>,
    /// How this engine reads its large bundled files (`AssetMode`); set when it is built, never changed.
    asset_mode: AssetMode,
    /// Where `new` read the data from; `None` for `with_lexicon` engines (they cannot `load_lm`).
    data_dir: Option<PathBuf>,
    /// Why the last `load_lm` refused the data folder's `predidx-core.sjpi` (`None`: it did not).
    predidx_error: Option<crate::predidx::PredidxError>,
    /// Why this engine does not read its packs' layer, or the model's part of it, from `packs-default.sjpk` (`packimg_error`).
    packimg_error: Option<crate::packimg::PackImgError>,
    /// Why the last `load_lm` refused the model's index file (`None`: it did not).
    lmidx_error: Option<crate::lmidx::LmIdxError>,
    lm: Option<LmState>,
    profile: Profile,
    /// Whether the table applies (default on; `set_demote`).
    demote: bool,
    /// Words of the current best path with the lp each was scored with, whether the word is a
    /// punctuation token, and its demotion delta (LM mode only).
    path: Vec<PathWord>,
    /// Syllable spans `(start, end)` of decoded words and fixed tokens when no LM is loaded (`self.lm.is_none()`); kept separate
    /// from `path` so `new_word_spans`, `path_new_words`, `merged` and `freeze_outside` stay untouched.
    unigram_spans: Vec<(usize, usize)>,
    /// s3e: punctuation mark -> its alternatives (built-in default until `set_punctuation`).
    punct: HashMap<char, Vec<String>>,
    /// True once `set_punctuation` replaced `DEFAULT_PUNCT` with a caller-supplied table.
    punct_custom: bool,
    pub(crate) layout: Layout,
    syls: Vec<String>,
    cursor: usize,
    pend: [Option<char>; 3],
    /// Key scheme 1 (S1 tone key on an incomplete/lexicon-missing syllable): unconverted tone mark (1..=4) shown on `pend` while highlighting the segment.
    pend_tone: Option<usize>,
    /// Rule 2b (key scheme 1, or any with `set_backtick_key(2)`): plain backtick (`` ` ``) leader active, showing underlined `` ` `` at `cursor` until a follow-up symbol, `Enter`, `Esc`, or `Backspace`.
    backtick_leader: bool,
    /// Punctuation leader / candidate window for `Layout::Flypy` and `Layout::Pinyin` (issue #332).
    punct_popup: Option<PunctPopup>,
    /// docs/spec/prediction.md §6: with the abbreviation composer on, the unfinished units before `pend` (the last one),
    /// in typing order. Never empty units; non-empty only while `pend` is.
    pend_prev: Vec<[Option<char>; 3]>,
    fixed: Vec<Fixed>,
    /// Where a pick wrote its reading over the syllables (a word found through a tolerant one), or changed one into an English token or back: the
    /// position and the syllable or token that was typed there, one for each. What comes up when the text is typed again is read from these.
    as_typed: Vec<(usize, String)>,
    display: String,
    cands: Option<Cands>,
    /// V3: the passive prediction row (empty = none) and, once Tab entered it, the selected item.
    pred: Vec<Pred>,
    pred_sel: Option<usize>,
    /// Whether the row is computed at all (default on; `set_prediction`).
    predict_on: bool,
    /// Orientation the next candidate window opens with (default horizontal; `set_candidate_vertical`).
    cand_vertical: bool,
    /// docs/spec/keys-and-composition.md §6.1: under key scheme 0, Space and Down on a composition open the window over the range rule 15d
    /// takes under key scheme 1 (rightward from the cursor, the last unit at the end), with the shown item first (default off; `set_candidate_forward`).
    candidate_forward: bool,
    /// docs/spec/keys-and-composition.md §4.1.1: under key scheme 0, rule 1m's 11 `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` keys put their full-width
    /// mark in as they do under key scheme 1 (`set_ctrl_punct`).
    /// 0 (the default) follows the scheme, 1 on in every scheme, 2 off in every scheme (docs/spec/keys-and-composition.md §4.1.5).
    ctrl_punct: u8,
    /// docs/spec/keys-and-composition.md §4.1.5, the key-habit details; 0 follows the scheme in each. Shift+symbol: 1 full-width.
    shift_punct: u8,
    /// The plain backtick: 1 `·`, 2 the backtick leader. The symbol menu, when on, comes first.
    backtick_key: u8,
    /// Shift+letter in a composition: 1 a letter unit, 2 an English run.
    shift_letter: u8,
    /// docs/spec/keys-and-composition.md §4.1.6: `SELECT_LETTERS` pick like the digits (default off; `set_selection_keys`).
    letter_select: bool,
    /// docs/spec/keys-and-composition.md §4.1.4: what a plain Space does on a composition (0 the rules as they are, 1 commit and a space at the end, 2 a space unit);
    /// every key scheme, the Zhuyin layouts (`set_space_behavior`).
    space_behavior: u8,
    /// docs/spec/keys-and-composition.md §4.1.4: set while the digit layer sends its Space on (the original rules handle that Space).
    space_hold: bool,
    /// Set when `put_english` puts an English token in: tells `finish_syllable_then_pref_space` the close made English, even when the cap committed it.
    space_english: bool,
    /// Key scheme (`set_key_scheme`): 0 the rules of docs/spec/keys-and-composition.md §4.1 (default), 1 the `m` rows. A candidate window keeps the one it opened with (`Cands::ms`).
    key_scheme: u8,
    /// Vertical 3-column expand (`set_vertical_expand`, default false): latched at window open (`Cands::win_expand`).
    vertical_expand: bool,
    /// Whether key scheme 1 has the two keys of the full-width state (`set_full_width_keys`, default true).
    full_width_keys: bool,
    /// Punctuation layout (`set_punct_layout`): 0 Apple Zhuyin's (default), 1 McBopomofo's, 2 libchewing's (used only under key scheme 2),
    /// 3 Pinyin/Shuangpin's (used only under `Layout::Flypy` / `Layout::Pinyin` with `key_scheme != 1`; falls back on Zhuyin layouts to 0 under scheme 0 and 2 under scheme 2).
    punct_layout: u8,
    /// Two-level symbol menu (docs/spec/keys-and-composition.md §4.1.2): opened by `` ` `` (plus `Ctrl+0` / `Ctrl+1` under key scheme 2) when enabled,
    /// read from `chewing-symbols.dat` in the data folder; `None` when the file is missing or unusable (the trigger key is then eaten).
    sym_menu: Option<Arc<SymbolMenu>>,
    /// Explicit override for whether the two-level symbol menu is enabled (`set_symbol_menu_enabled`); `None` defaults to `self.key_scheme == 2`.
    symbol_menu_override: Option<bool>,
    /// The full-width state (`set_full_width`, toggled by `Shift+Space` under key scheme 2; default false). It survives reset and commit like `ascii`, and changes
    /// keys only under key scheme 2 (`fw`).
    full_width: bool,
    /// Partial half-width punctuation mask (`set_half_punct`): bits 0..=26 (`HALF_PUNCT_ALL_MASK`), default 0 (off).
    half_punct_mask: u32,
    /// docs/spec/keys-and-composition.md §4.1.1 rule 16u: the run of Up presses in a composition under key scheme 1, set by each swap. Every key past rule 1 and
    /// 5q that is not Up clears it, and so does the third press (it opens the window); a call that is not a key is caught by `UpRun`'s check.
    up_run: Option<UpRun>,
    marking_on: bool,
    /// Where the marked part of the composition began (`marking`); never the cursor.
    mark: Option<usize>,
    /// Whether a non-advancing symbol opens a new unfinished unit (default off; `set_abbreviation`, docs/spec/prediction.md §6).
    abbr: bool,
    /// Whether each prediction query skips candidates longer than its queried unit count (default off; `set_candidate_length_cap`, docs/spec/prediction.md §3.3).
    cand_len_cap: bool,
    /// Test hook: false queries `PREDICT_SCAN` at every start once the learner has records (no gate).
    scan_gate: bool,
    /// Set by the key rules that recompute the row; `key` recomputes after the rule ran.
    pred_dirty: bool,
    /// Whether the composition is in passive zero-key continuation mode after `apply_pred_at` (`PRED-CHAIN-2`).
    pred_chain: bool,
    /// docs/spec/prediction.md §12: the row is planned on the key path and computed elsewhere (`set_pred_async`, default off).
    pred_async: bool,
    /// docs/spec/prediction.md §3.3 step 8: the small model may order a row planned for another thread (`set_pred_model`, default off).
    pred_model: bool,
    /// docs/spec/prediction.md §12.3: renewed (from the process-wide counter, like `generation`) whenever something the row reads changes or the row is cleared, planned or applied.
    pred_gen: u64,
    /// `pred_gen` shared with the jobs in flight, so a stale job skips the small model (`PredJob::score_hits`).
    pred_live: Arc<std::sync::atomic::AtomicU64>,
    /// docs/spec/prediction.md §12.3: a job was planned for the current `pred_gen` and the row has not been applied, caught up or cleared since. While set, `pred` is empty and `pred_sel` is `None`.
    pred_owed: bool,
    /// The job of the last plan, until `take_pred_job` or the next change.
    pred_job: Option<PredJob>,
    /// How many times a key, a pick or a setting had to compute an owed row itself (docs/spec/prediction.md §12.4); only counted, never read by the engine.
    pred_catch_ups: u64,
    #[cfg(feature = "pred-probe")]
    pred_probe: pred_probe::ProbeCell,
    /// S4: the Han tail (≤ 2 chars) of the text before the insertion point, from `set_left_context`.
    left: String,
    /// docs/spec/semantic-rerank.md §5.2: only what the small model or the English table can use, from the same text: its last L characters
    /// when the loaded small model declares L, else its trailing English word (and one space after it), else empty. Never returned over
    /// the C ABI, written, logged or sent anywhere; cleared with `left` (`clear_all`) and after a rule 22 pass-through.
    left_full: String,
    /// `left_full` holds the last L characters of a longer text (it was cut), so a word starting at its first character may be half
    /// of one.
    left_cut: bool,
    /// The context recurrence set (docs/spec/decoder.md §4.6): the Han pairs of the last `lm::RECUR_CHARS` characters of the
    /// text `set_left_context` was given, rebuilt (not added to) by every call, with the number of scalar values that cut held. This engine's own, passed
    /// to the decoder as an argument: never in a structure engines share (`Lm`, the lexicons), never in a `RerankJob` (a job carries only the pool
    /// weights `RecurGrams::pool_bonus` made from it and the order they give, docs/spec/semantic-rerank.md §3.1.1), never returned over the C ABI,
    /// written, logged or sent anywhere. Cleared with `left` (`clear_left`).
    recur: RecurGrams,
    /// Whether the decoder gets `recur` (default on, the App's behavior). Off only from `set_recur`, an evaluation switch for
    /// `shanjie-replay --no-recur`; not in shanjie.h. Off also turns the pool weight off.
    recur_on: bool,
    /// Whether the rerank jobs get the pool weight of docs/spec/semantic-rerank.md §3.1.1 (default on, the App's behavior). Off only from
    /// `set_pool_recur`, an evaluation switch for `shanjie-replay --no-pool-recur`; not in shanjie.h.
    pool_recur_on: bool,
    /// `set_left_context` ran since the last `key()`: the key that comes next may start a composition with that text. Taken by every `key()`;
    /// a key on an empty composition without it clears the left text first (`key`).
    left_fresh: bool,
    learning: bool,
    /// docs/spec/learning.md §3.2: whether decoding, candidate lists, prediction rows and rerank jobs read `self.learner`
    /// (default true; `set_learning_read`). Turning it off hides learned data without clearing memory or altering write paths.
    learning_read: bool,
    /// docs/spec/learning.md §8.1: learning was off at some point of this composition, so its commit learns no new word. Set by
    /// `set_learning(false)` while composing and by any key handled with learning off; cleared by `clear_all` and by
    /// the first key on an empty composition (`key`).
    paused: bool,
    /// Test hook: false turns new-word B's learning off (S4 alone), the baseline of `measure_newword`.
    newword: bool,
    /// Variant B of new-word learning (`NEWWORD_SUBSPANS`); a test hook switches it for measurement.
    subspans: bool,
    /// ε of the global learning level (docs/spec/learning.md §5.4); a test hook sweeps it.
    eps_global: f64,
    /// SINIT: the factor on the fused score's learning term sizes (`lm::EPS_SINIT_FINE`, `lm::EPS_SINIT_MID`, `lm::EPS_SINIT_COARSE`), 1; `set_eps_sinit` overrides it for the tests.
    eps_sinit: f64,
    /// What SINIT did in the current decode (`sinit_stats`); reset with the job in `invalidate`.
    sinit: SinitStats,
    learner: Learner,
    store: Option<LearnStore>,
    /// The words the user added by hand; `None` until `user_words_open`.
    user: Option<UserStore>,
    /// `user_words::SCORE`; an evaluation hook sweeps it (`set_user_score`).
    user_score: f64,
    /// Words of the user that went away while the composition was open: it must not teach them again (`Lessons`). They go with the composition.
    barred: Vec<Forgotten>,
    /// docs/spec/learning.md §10.4 bit0: the last full rewrite failed. Set by a failed full rewrite; cleared only by a
    /// successful full rewrite or clear. While it is set, `must_rewrite` is set too.
    write_failed: bool,
    /// docs/spec/learning.md §10.3: the next write must be a full rewrite. Set before a forget or clear touches memory and
    /// before every full rewrite; cleared only when a full rewrite's rename (or a clear) succeeds, so
    /// a failure or a panic part way leaves it set.
    must_rewrite: bool,
    /// Faded records gone from memory that the file still has (docs/spec/learning.md §10.3).
    faded: usize,
    /// So many of them went at once that the file is to be kept as `learning.tsv.prev` before it is replaced; stays until that is done.
    keep_owed: bool,
    /// Forgotten since the last full rewrite: never to be copied out of the file, and still to be taken out of the copy.
    forgotten: Vec<Forgotten>,
    /// A clear could not delete every file: the next write deletes the copies, and makes none.
    clear_owed: bool,
    /// docs/spec/learning.md §10.3: day of the last successful full rewrite; `None` after open and after a clear, so the first
    /// write then, and the first write of each day, is a full rewrite.
    last_full: Option<i64>,
    /// docs/spec/learning.md §10.3: lines appended since the last full rewrite.
    appended: usize,
    /// Test-purpose clock (day number); `None` uses the local calendar day.
    today: Option<i64>,
    /// Test-purpose injection: the next learning pass panics (docs/spec/learning.md §13.1).
    learn_panic: bool,
    /// Test-purpose injection: the next ⌘⌫ forget panics after changing memory (docs/spec/learning.md §13.1).
    forget_panic: bool,
    /// S7c-2a: the small character model, from `load_tinylm`; dropped when another n-gram model is loaded (its `.sjtl` names
    /// the n-gram model's hash).
    tinylm: Option<Arc<TinyLm>>,
    /// The colloquial table and the word sets of its k term (`load_colloquial`); independent of the n-gram and the small model.
    /// Whether a job uses it is decided per job in `refresh_lm`.
    colloquial: Option<Arc<Colloquial>>,
    /// Whether the decoder adds the reading term (docs/spec/decoder.md §5; default on, the App's behavior). Off only from
    /// `set_reading_decode`, an evaluation switch for `shanjie-replay --no-reading-decode`; not in shanjie.h.
    reading_decode: bool,
    /// The word-boost table (docs/spec/decoder.md §4.8), read when the engine is built (`word-boost.tsv` and the pack tables of the enabled packs, merged;
    /// `None`: no table, the feature is off) and given to the capped lexicon by every `load_lm`, which does not read the files again.
    word_boost: Option<Arc<WordBoost>>,
    /// `word-boost.tsv`'s table alone, what `share` hands over: a new engine merges the pack tables of its own packs into it.
    word_boost_file: Option<Arc<WordBoost>>,
    /// Where the checks of those tables came from (`boost_source`).
    word_boost_source: &'static str,
    /// The checked `load-derived.sjld` this engine reads, its own or its source's.
    derived: Option<Arc<LoadDerived>>,
    /// Why this engine's `load-derived.sjld` was refused, for its life: no `load_lm` clears it, so none goes on without the file unseen.
    derived_error: Option<LoadDerivedError>,
    /// Evaluation only (`set_word_boost`, `shanjie-replay --no-word-boost` and `--word-boost V`; not in shanjie.h): whether the table applies
    /// (default on) and the value of one use of a row (default `lm::WORD_BOOST`).
    word_boost_on: bool,
    word_boost_value: f64,
    /// Whether rerank jobs are made (default off since S7c-2c, docs/spec/semantic-rerank.md §1.2; `set_rerank`).
    /// `load_tinylm` leaves it as it is.
    rerank_on: bool,
    /// Which (alpha, tau, delta) of the small model the jobs use (docs/spec/semantic-rerank.md §7; default standard;
    /// `set_rerank_level`). Kept across `load_tinylm` and `load_lm`, and remembered without a model; a version 1 or 2 file has only
    /// the standard triple, which every level then gets.
    rerank_level: RerankLevel,
    /// The learning guard (docs/spec/semantic-rerank.md §6.1) (default on, the app's behavior). Off only from `set_learn_guard`, an evaluation
    /// switch for `shanjie-replay --learn-guard` (docs/spec/evaluation.md §4.3); not in shanjie.h.
    learn_guard: bool,
    /// Stretches the guard kept out of the current decode's job (`guard_skips`); reset with the job in `invalidate`.
    guard_skips: usize,
    /// Stretches the fuzzy-sound rule kept out of the current decode's job (`fuzzy_skips`): their n-gram first path has a fuzzy word. Reset
    /// with the job in `invalidate`.
    fuzzy_skips: usize,
    /// docs/spec/semantic-rerank.md §6.2: renewed from `GENERATION` only where decoding changes: every `refresh`, `clear_all`, the model and
    /// decoding settings (`load_lm`, `set_lm`, `load_tinylm`, `load_colloquial`, `set_rerank`, `set_rerank_level`, `set_profile`, `set_demote`,
    /// learning open/clear, the evaluation-only `set_learn_guard`, `set_reading_decode` and `set_recur`).
    generation: u64,
    /// The job of the last refresh, until `take_rerank_job` or the next change.
    rerank_job: Option<RerankJob>,
    /// docs/spec/semantic-rerank.md §2.4: the row-split pool the jobs of this engine use (`set_rerank_pool`, from
    /// `shanjie_engine_set_rerank_threads`); `None` (the default) is one thread. Not shared with engines made from this one's parts.
    rerank_pool: Option<&'static crate::tinylm::rowpool::Pool>,
    /// zhen-mixed: the switch (default off; `set_english`).
    english: bool,
    /// Show an unfinished syllable's raw key record (default off); parsing and key dispatch are unchanged.
    english_raw_preedit: bool,
    /// docs/spec/english-mixed.md §4.8: the letter of the Shift+letter that opens an English run is lower case.
    english_lower_first: bool,
    /// docs/spec/english-mixed.md §4.9: an English word of the table takes its official writing (default on).
    english_official_case: bool,
    /// docs/spec/english-mixed.md §4.9: the words that stay as typed all the same. The user's own list (docs/spec/privacy.md §6.3): only here, never in what
    /// engines share.
    english_keep_lower: KeepLowerSet,
    /// docs/spec/english-mixed.md §2, §3.1: the keycap that put the symbol now in each column of the unfinished syllable, with its arrival rank
    /// (zhen-reapply: with the reversal guard on a key can go into a column before a filled one, so every English text reads the keys in
    /// the order typed, not the column order; a key that replaces a column's key is the newest). Recorded only where `shadow_on`, so it
    /// always matches `pend`; empty (all `None`) otherwise. Cleared with `clear_pend`.
    shadow_key: [Option<Shadow>; 3],
    /// docs/spec/english-mixed.md §2: the key record: every Zhuyin key of the unfinished syllable in the order typed, the keys a later
    /// key replaced in its column included (at most `ENGLISH_RECORD_MAX`). The English text of every revert, Shift+letter and ASCII
    /// run. Recorded and cleared with the shadow; Backspace on the syllable resets it to the shadow's keys.
    typed: String,
    /// §3.2: uninterrupted alphanumeric keys from an empty composition, for a word split by a tone key.
    /// Discard on an edit or overflow. Never used to change a Chinese first choice.
    split_keys: String,
    /// docs/spec/english-mixed.md §1.1, §1.2, §3.2: the triggers of the direct revert (a key over the same column: `set_english_overwrite`; a key out of
    /// column order and a tone key that makes a syllable the lexicon lacks: `set_english_key_order`). Both default on. The
    /// out-of-order trigger (b) fires only while `english_key_order` is on and `english_reversal_guard` is off.
    english_overwrite: bool,
    english_key_order: bool,
    /// docs/spec/english-mixed.md §1.1, §3.2: while on (default), a key in a column before a filled one is never English (trigger (b) does not fire,
    /// whatever `english_key_order` says): `set_english_reversal_guard`.
    english_reversal_guard: bool,
    /// docs/spec/keys-and-composition.md §9.3: the ASCII state (`set_ascii`), default off. A mode like a setting: `reset` and `clear_all` keep it.
    ascii: bool,
    /// Set by a choice from the candidate window (a digit alternative, a row item, a short word's English token) whose unit reached
    /// `MAX_SYLLABLES` and sent everything: the committed text, for the output of the key or pick that made it.
    commit_out: Option<String>,
    /// Whether and how the latest `key()` reverted to the raw keys, and whether it split an English run at a tone key (tool hooks
    /// `english_reverted`, `english_split`); cleared at the start of `key()` and nowhere else.
    reverted: Option<Revert>,
    split: bool,
    /// docs/spec/english-mixed.md §3.3, §4.2: what the unfinished syllable was before the revert (c) at a tone key that opened the
    /// English run (columns, shadow and key record), for the tone moved up; dropped by anything that changes the run. Boxed: `None` does not overwrite
    /// what the field held, so the symbols would stay in the engine's own memory.
    revert_point: Option<Box<RevertPoint>>,
    /// docs/spec/english-mixed.md §6: the position and text of the syllable that was just made from a short word's keys, and what the
    /// current key saw of it (`ls_now`, like `ld_now`). Taken at the start of every `key()`; a key that changes nothing puts it back.
    last_short: Option<(usize, String)>,
    ls_now: Option<(usize, String)>,
    /// docs/spec/english-mixed.md §16: the core switch of the English-or-Zhuyin comparison (default on; nothing happens without the table and a model).
    auto_on: bool,
    auto_table: Option<Arc<AutoTable>>,
    auto_params: AutoParams,
    /// Of the unfinished syllable: keys replaced by the same keycap, whether the reversal guard took a key out of column order, and whether it is
    /// not a decision point at all (Esc brought it back as Zhuyin). They go with the shadow.
    pend_dup: u32,
    pend_rev: bool,
    pend_plain: bool,
    /// The token the comparison made at Space, for the Esc right after it: (position, the keys typed, the syllable they are today). Lives as `last_short` does.
    last_auto: Option<(usize, String, String)>,
    la_now: Option<(usize, String, String)>,
    /// Tool hooks, cleared at every `key()`: (n_ow, n_dup, n_rev) when the key closed a syllable at a decision point; the comparison when one was made.
    auto_point: Option<(u32, u32, u32)>,
    auto_event: Option<AutoEvent>,
    /// Set by the arms of `dispatch` that change nothing (`Engine::nothing`, `mark_noop`), only when the arm runs in the outermost
    /// `dispatch` of the key (`depth` 1); `key()` reads it once, after the key, to give the short-word mark back. The one place that
    /// rule lives (docs/spec/english-mixed.md §6).
    noop: bool,
    /// Set by rule 1o when it eats the key (docs/spec/keys-and-composition.md §4.1): handled, and nothing changes. `key()` reads it once, after the key, to put back
    /// what it took at its top for the key to see (`late`, `last_digits`); the short-word marks come back through `noop`.
    eaten: bool,
    /// How many `dispatch` calls the running key is inside: a key that ends a run or a digit buffer first and then dispatches itself again
    /// calls `dispatch` a second time, and whatever the inner call does nothing about, the key as a whole changed something.
    depth: u32,
    /// Fuzzy input flags (`set_fuzzy`, default 0): bits 0-3 the sound pairs, bit 4 adjacent-key slips, bit 5 one-symbol slips; the decoder reads `effective_fuzzy`.
    fuzzy: u32,
    /// Bit 4 went off, bit 5 being off too, over this composition: what it accepted is read as before until the composition ends (docs/spec/decoder.md §6.4).
    /// Whether a new syllable is accepted goes by `fuzzy`.
    slips_held: bool,
    /// Third-tone and colloquial sandhi (`set_tone3`, default on; docs/spec/decoder.md §6.6): the switch handed to `tone3::positions`, and whether the `colloq` rows are read.
    tone3: bool,
    /// docs/spec/english-mixed.md §4.1: the English run being typed (Shift+letter starts it): letters shown at the cursor, not yet a
    /// unit. Empty = no run. Never together with an unfinished syllable or a window.
    run: String,
    /// docs/spec/english-mixed.md §4.4, §5.3: the run keeps its text as typed whatever ends it. Set for a run typed in the ASCII state
    /// (`set_ascii(1)`; `set_ascii(0)` switches the state off before it ends the run, so the mark is on the run) and for a run
    /// Backspace reopened from a token whose text the table did not write (the user picked it, or typed it in the ASCII state).
    /// False whenever there is no run.
    run_ascii: bool,
    /// docs/spec/english-mixed.md §4.8: the byte position in `run` of the Shift+letter that opened it, when `english_lower_first` was on then. `run` keeps the
    /// letter in upper case (the mixed-word split and row read it); `run_shown` is what is shown and what the run ends as. Never past the run's end.
    run_lower: Option<usize>,
    /// docs/spec/english-mixed.md §3.3, §4.5, §5.3: the run was opened by a revert ((a), (b), (c)), or reopened from a token that has a
    /// Chinese item. Esc replays such a run as Zhuyin and its token carries the Chinese item of its characters. False whenever there
    /// is no run.
    run_rev: bool,
    /// §3.1: first uncommitted unit of a long English continuation. Backspace can cross its
    /// chunk boundaries, but must stop at earlier input or text already sent to the host.
    long_run_start: Option<usize>,
    /// Digits (docs/spec/english-mixed.md §7): the count table (`digits.tsv`, optional), what is built from it and the model once, the run
    /// of digit-alphabet keys being typed, the keys of the syllable that just closed (docs/spec/english-mixed.md §7.7; `ld_now` is what the current key saw), and
    /// the counters and trace of the simulator and the golden test. All idle unless `digits_active`.
    digit_table: Option<Arc<DigitTable>>,
    /// docs/spec/english-mixed.md §5.7: the mixed words (`mixed-words.tsv`, optional). `None`: no item is ever added.
    mixed: Option<Arc<MixedTable>>,
    /// docs/spec/decoder.md §4.7: the bonus of the mixed word's edge: `lm::MIXED_BONUS`, or the evaluation hook's value (`set_mixed_bonus`).
    mixed_bonus: f64,
    /// docs/spec/prediction.md §3.5: the English words the completions of an open run are taken from, in lower case with the count of the `E` row
    /// (`None`: only in the lists of official writings), sorted by the word; built at the first use from the English table (`auto_table`, when one is
    /// loaded) and those lists, dropped when the table changes.
    en_index: Option<Arc<EnIndex>>,
    /// Test hook (`set_english_complete`, default on): whether the row of an open run carries English completions.
    en_complete: bool,
    digit_cache: Option<Arc<DigitCache>>,
    /// English before Chinese (docs/spec/english-mixed.md §8): the count table (`english-next.tsv`, optional) and the best entry of every
    /// word it names, built once per (lexicon, model). Only the prediction row reads them.
    en_table: Option<Arc<EnglishTable>>,
    en_words: Option<Arc<EnWords>>,
    drun: Option<DRun>,
    last_digits: Option<String>,
    ld_now: Option<String>,
    d_shown: usize,
    d_emitted: usize,
    dtrace: Option<Vec<DigitEvent>>,
    /// docs/spec/english-mixed.md §7.4 "待歸鍵": the digit tokens a run just made that the syllable typed next may take back (`digit_layer::Late`). `late_in` is what the
    /// current key saw of `late` (taken at the start of every `key()`, like `ld_now`); the key puts back what it did not use: rule 9 (`late_keep`), or a key
    /// that changed nothing (not handled, nothing committed). Any other key leaves `late` empty.
    late: Option<Late>,
    late_in: Option<Late>,
    /// The two penalties of the column-order reading (`digits::RHO`, `digits::RHO_SYM`); the tool hook `set_reorder_penalty` changes them.
    reorder: (f64, f64),
    /// `digits::RHO_RUN`, or the tool hook's value (`set_digit_run_reorder`). `None`: such a run costs `RHO` like the others and nothing is ever turned back.
    run_reorder: Option<f64>,
    /// docs/spec/english-mixed.md §7.4 "復原": the digit-row syllable that just closed with its keys out of order, while the keys behind it may still show that it was a number.
    /// `reread_in` is what the current key saw of it (taken at the start of every `key()`, like `late_in`); a key that leaves the question open puts it back.
    reread: Option<Reread>,
    reread_in: Option<Reread>,
    /// Opt-in B1 toggle (docs/spec/english-mixed.md §1.1, §7.3; default false): whole-run (`d == 0`) column-reordered closing syllables
    /// score with `penalty = 0.0` (`set_digit_reorder_zhuyin_first`).
    digit_reorder_zhuyin_first: bool,
    /// Penalty of A5 compound-word continuation (`digits::RHO_COMP`); the tool hook `set_rho_comp` changes it.
    rho_comp: f64,
    /// Test and tool hook: the rejoin tests made.
    ltrace: Option<Vec<LateEvent>>,
    /// docs/spec/keys-and-composition.md §5.3 step 3: the syllable ranges ⌘⌫ forgot an entry over in the latest `key()`; the head freeze leaves them alone, so
    /// a forget shows on screen at once. Cleared by `cap_snapshot`.
    forgot: Vec<(usize, usize)>,
    /// docs/spec/keys-and-composition.md §5.3 step 1: the state before the running key or pick, kept while a stretch could pass the window (`cap_snapshot`) and
    /// whenever the call puts a unit in (`keep_shown`, for `restore_shown`); taken by `cap_freeze`, and gone when the call ends.
    cap: Option<CapSnap>,
    /// The free stretches of the latest decode, as `refresh_lm` cut them: `[from, to)` in syllables (fixed words and an open English run
    /// bound them). One definition of a stretch for the rerank job and for `cap_refreeze`.
    free: Vec<(usize, usize)>,
    /// The stretches of the latest decode whose first path is the word of a `whole` protect row, with `alone` at that decode (`resettle`).
    held: Vec<(usize, usize, bool)>,
    /// Test hook (`decodes`): how many times `refresh` decoded the composition.
    decodes: u64,
    /// State of the Double Pinyin (`Layout::Flypy`) frontend.
    flypy: FlypyState,
    /// Active Double Pinyin scheme (default built-in Microsoft Double Pinyin, `scheme_id = 0`).
    shuangpin_scheme: Arc<crate::flypy::ShuangpinScheme>,
    /// Per-engine `FirstKeyBodies` table paired with `shuangpin_scheme.gen()` (built lazily on first lookup / scheme switch).
    shuangpin_fkb: Option<(u64, Arc<crate::flypy::FirstKeyBodies>)>,
    /// The cell of the pattern index for the lexicon this engine decodes with (`pattern_index`), keyed by `Arc<Lexicon>` pointer identity. Filled
    /// by whoever comes first: the thread `set_layout` starts, or a lookup.
    pattern_index: Option<(Arc<Lexicon>, layout_switch::PatternCell)>,
    /// The thread building the table of the layout `set_layout` switched to: one per engine at a time, never waited for by name (a key that needs the
    /// table waits on its cell).
    table_thread: Option<std::thread::JoinHandle<()>>,
    /// State of the toneless continuous Hanyu Pinyin (`Layout::Pinyin`) frontend.
    pinyin: pinyin_mode::PinyinState,
    /// Composition-scoped lossless prefix DP caches for Zhuyin free stretches (cleared on `clear_all` / setting changes).
    zhuyin_caches: Vec<ZhuyinDecodeCache>,
    /// The same for the lifted decode (`Sinit::Lift`) of a stretch with a learned sentence-start character. A second set, because the cache's tag holds
    /// `Sinit`: one cache for both decodes would be dropped twice per key. Cleared and trimmed with `zhuyin_caches`.
    lift_caches: Vec<ZhuyinDecodeCache>,
    /// Test arm: the lifted decode without a cache.
    #[cfg(test)]
    lift_uncached: bool,
    /// Composition-scoped lossless prefix DP cache for Double Pinyin (`Layout::Flypy`).
    flypy_cache: TonelessDecodeCache,
    /// Monotonic counter incremented whenever `self.recur` is rebuilt or cleared.
    recur_gen: u64,
    /// The tray of the newest rerank job that has one (docs/spec/semantic-rerank.md §6.3; `stretch_scores`): the scores the next job can use again.
    tray: Option<Arc<ScoreTray>>,
    /// The composition was decoded since `settle_scores` last ran (`invalidate`).
    scores_stale: bool,
    /// Test arm: no job gets a tray, so every stretch is scored every time.
    #[cfg(test)]
    no_scores: bool,
    /// Test counters of every tray this engine makes.
    #[cfg(test)]
    score_counts: Arc<stretch_scores::tests::Counts>,
}

/// docs/spec/privacy.md §5.2: a model shared with other engines (`ShanjieShared`) outlives this one: the prediction row's kept prefix goes now, and a
/// row job still out does not score.
impl Drop for Engine {
    fn drop(&mut self) {
        self.forget_scores();
        if let Some(m) = &self.tinylm {
            m.forget_pred_prefix();
        }
        wipe(&mut self.left);
        wipe(&mut self.left_full);
    }
}

/// docs/spec/privacy.md §5.2: empties a text after overwriting its whole allocation, which stays with the string: also what Backspace took off its end.
pub(crate) fn wipe(s: &mut String) {
    let mut b = std::mem::take(s).into_bytes();
    wipe_list(&mut b, 0);
    *s = String::from_utf8(b).unwrap_or_default();
}

/// Gives the allocation of an emptied list back. Its elements are gone, but what they were made of is still written there, and an element's empty `Option`
/// can carry letters of another value along.
fn release<T>(v: &mut Vec<T>) {
    if v.is_empty() {
        *v = Vec::new();
    }
}

/// `wipe` for a list of plain values.
pub(crate) fn wipe_list<T: Copy>(v: &mut Vec<T>, blank: T) {
    v.clear();
    v.resize(v.capacity(), blank);
    std::hint::black_box(&mut *v);
    #[cfg(test)]
    WIPED.with(|w| w.set(w.get() + std::mem::size_of_val(v.as_slice())));
    v.clear();
}

#[cfg(test)]
thread_local! {
    /// Bytes `wipe` has set to 0 on this thread.
    static WIPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What is kept of the text across keys, in numbers (docs/spec/privacy.md §5.2), for the tests of the core and the hosts. Never in a shipping build
/// (feature `kept-probe`, scripts/check-kept-probe.sh).
#[cfg(any(test, feature = "kept-probe"))]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptProbe {
    /// `TinyLm::pred_epoch`; 0 without a small model.
    pub epoch: u64,
    /// Tokens of the prediction row's kept prefix.
    pub tokens: usize,
    /// Its token slots that are not zero.
    pub token_slots: usize,
    /// Numbers of its K, V and residual rows that are not zero.
    pub values: usize,
    /// Characters of `left_full`.
    pub left_chars: usize,
    /// Stretches in the engine's tray (`stretch_scores`); `ffi::kept_job_probe` reads a job's.
    pub scores: usize,
    /// Characters of their keys and candidates.
    pub score_chars: usize,
}

/// One word of a pattern-decoded path, keeping the exact toned Bopomofo lexicon reading that won during decoding.
/// Holds input text: no `Debug`.
#[derive(Clone)]
pub(crate) struct PatternWord {
    pub word: String,
    pub lp: f64,
    pub delta: f64,
    pub syllables: usize,
    pub reading: Vec<String>,
}

/// One path returned by `Engine::decode_pattern_paths`. Holds input text: no `Debug`.
pub(crate) struct PatternPath {
    pub text: String,
    pub score: f64,
    /// Words of the path covering the input units, each with its winning toned reading.
    pub words: Vec<PatternWord>,
    /// True when any word along the path received a learned boost.
    pub boosted: bool,
}

/// Base lexicon + overlay from `data_dir` (docs/spec/c-abi.md §8), same as the eval CLI default. The overlay rows are
/// `overlay-add.tsv`, `sandhi-add.tsv` (S2r: MOE-standard 一/不 readings derived from the base, plus rule R6's colloquial 紮 ㄓㄚ), then `names-add.tsv`
/// (the always-on common proper nouns, docs/spec/lexicon-and-packs.md §1.1, §3), in that fixed order; all three are required.
pub fn load_lexicon(data_dir: &Path) -> Result<Arc<Lexicon>, EngineError> {
    load_lexicon_packs(data_dir, None).map(|(lex, _)| lex)
}

/// Pack bits of `Engine::new_with_packs` and `shanjie_engine_new_packs` (docs/spec/lexicon-and-packs.md §4.1, §4.2; `PACK_QUOTES`:
/// docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2; `PACK_IT`: docs/spec/lexicon-and-packs.md §4.1; `PACK_MEME`: docs/spec/lexicon-and-packs.md §9;
/// `PACK_BEAUTY`: docs/spec/lexicon-and-packs.md §8; `PACK_MEDICAL`, `PACK_LEGAL`, `PACK_ASTRO`, `PACK_ACGMEME`: docs/spec/lexicon-and-packs.md §4.1, §12, §13).
pub const PACK_ACG: u32 = 1;
pub const PACK_QUOTES: u32 = 2;
pub const PACK_IT: u32 = 4;
pub const PACK_MEME: u32 = 8;
pub const PACK_BEAUTY: u32 = 16;
pub const PACK_MEDICAL: u32 = 32;
pub const PACK_LEGAL: u32 = 64;
pub const PACK_ASTRO: u32 = 128;
pub const PACK_ACGMEME: u32 = 256;
pub const PACK_ALL: u32 = PACK_ACG | PACK_QUOTES | PACK_IT | PACK_MEME | PACK_BEAUTY | PACK_MEDICAL | PACK_LEGAL | PACK_ASTRO | PACK_ACGMEME;
/// The packs that are on when nobody chose any: the Apps' first settings, the evaluation tools' default, and the packs `packs-default.sjpk` holds
/// (docs/spec/pack-layer-binary.md). `SHANJIE_PACK_DEFAULT` in shanjie.h is this value.
pub const PACK_DEFAULT: u32 = PACK_ACG | PACK_IT | PACK_MEME | PACK_BEAUTY;
/// The packs whose rows `CappedLexicon::with_packs` reads (docs/spec/decoder.md §2.5): rows tagged `lm::PACK_OOV_TAG` are
/// unknown to the model, scored by the pack alone, not capped; the other rows are capped as overlay words, except that a word the model
/// never saw keeps its pack score. Only the anime pack for now; the quotes pack, the IT pack, the meme pack, the beauty pack, the medical pack, the legal pack, the astrology pack, the anime meme quotes pack and a pack added later are capped like any overlay.
pub const PACK_OOV: u32 = PACK_ACG;
/// A pack's overlay file inside the packs directory, in the order the packs are appended.
pub const PACK_FILES: [(u32, &str); 9] = [
    (PACK_ACG, "acg-add.tsv"),
    (PACK_QUOTES, "quotes-add.tsv"),
    (PACK_IT, "it-add.tsv"),
    (PACK_MEME, "meme-add.tsv"),
    (PACK_BEAUTY, "beauty-add.tsv"),
    (PACK_MEDICAL, "medical-add.tsv"),
    (PACK_LEGAL, "legal-add.tsv"),
    (PACK_ASTRO, "astro-add.tsv"),
    (PACK_ACGMEME, "acgmeme-add.tsv"),
];

/// Which input slot a [`LoadError`] came from (pathless, so CLI callers can format the exact path without guessing by basename).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSource {
    DataDir,
    DataDirRoot,
    PackDir,
    ExtraFile,
    LexiconBin,
}

/// Why a lexicon load failed, for messages: the file name that could not be read and its `ErrorKind`, or the lexicon text
/// that did not parse (`file` is the file or directory name without parent directories, `detail` the `Lexicon` parse error).
/// The C ABI and `EngineError` stay as they were; the plain functions map this to `LoadFailed`.
#[derive(Debug)]
pub enum LoadError {
    Read { source: LoadSource, file: String, kind: std::io::ErrorKind },
    Parse { source: LoadSource, file: String, detail: String },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Read { file, kind, .. } => write!(f, "cannot read {file} ({kind:?})"),
            LoadError::Parse { file, detail, .. } => write!(f, "cannot parse the lexicon in {file}: {detail}"),
        }
    }
}

fn load_file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "<dir>".into())
}

fn read_file(p: PathBuf, source: LoadSource) -> Result<String, LoadError> {
    std::fs::read_to_string(&p).map_err(|e| LoadError::Read { source, kind: e.kind(), file: load_file_name(&p) })
}

/// The lines of a file (line ends `\n` or `\r\n` removed, like `str::lines`), read through a 64 KiB buffer.
fn stream_lines(path: PathBuf, source: LoadSource, on_line: impl FnMut(&str)) -> Result<(), LoadError> {
    let f = std::fs::File::open(&path).map_err(|e| LoadError::Read { source, kind: e.kind(), file: load_file_name(&path) })?;
    crate::reading::for_each_line(std::io::BufReader::with_capacity(64 * 1024, f), on_line)
        .map_err(|e| LoadError::Read { source, kind: e.kind(), file: load_file_name(&path) })
}

/// The enabled packs' overlay rows in `dir`, concatenated; a pack whose file is missing contributes
/// nothing (the engine is then identical to one without packs). An unreadable file is a load failure.
pub fn read_packs_detailed(dir: &Path, mask: u32) -> Result<String, LoadError> {
    read_packs_split(dir, mask).map(|(text, _)| text)
}

/// `read_packs_detailed` and the length of its `PACK_OOV` prefix: the `PACK_OOV` packs are read first, so their rows are
/// `text[..len]`, exactly what `read_packs_detailed(dir, mask & PACK_OOV)` returns (the dedupe below never drops a row of the pack read first).
pub fn read_packs_split(dir: &Path, mask: u32) -> Result<(String, usize), LoadError> {
    read_packs_parts(dir, mask).map(|(text, oov_len, _)| (text, oov_len))
}

/// Shared `PACK-DUP` helpers (`read_packs_parts` and `stream_packs_into_layer`):
/// A row's `"{reading}\t{word}"` slice from its four tab-separated fields, without parsing the score;
/// `None` for a row dedupe leaves alone (not four fields, `colloq`, `manual`).
fn pack_row_key(line: &str) -> Option<&str> {
    let mut it = line.split('\t');
    let (Some(r), Some(w), Some(_), Some(tag), None) = (it.next(), it.next(), it.next(), it.next(), it.next()) else {
        return None;
    };
    (tag != crate::tone3::COLLOQ_TAG && tag != crate::MANUAL_TAG).then_some(&line[..r.len() + 1 + w.len()])
}

#[derive(Default)]
struct PackFx(u64);
impl std::hash::Hasher for PackFx {
    fn write(&mut self, b: &[u8]) {
        for c in b.chunks(8) {
            let mut a = [0u8; 8];
            a[..c.len()].copy_from_slice(c);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(a)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}
type PackFxBuild = std::hash::BuildHasherDefault<PackFx>;

fn pack_word_bit(w: &str) -> usize {
    let x = w.bytes().take(8).fold(w.len() as u64, |x, c| x.wrapping_mul(31).wrapping_add(c as u64));
    ((x ^ (x >> 29)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 48) as usize
}

fn pack_key_shard(k: &str) -> usize {
    use std::hash::Hasher;
    let mut h = PackFx::default();
    h.write(k.as_bytes());
    (h.finish() as usize) & 3
}

/// Stream a pack file line by line through a 64 KiB buffer, matching `str::lines()` on the
/// `read_packs_parts` partition (`strip_final_cr` = whether `joined_lf` inserts `\n` after this file).
fn stream_pack_lines<E>(path: &Path, strip_final_cr: bool, mut on_line: impl FnMut(&str) -> Result<(), E>) -> Result<Result<(), E>, LoadError> {
    use std::io::BufRead;
    let f = std::fs::File::open(path).map_err(|e| LoadError::Read { source: LoadSource::PackDir, kind: e.kind(), file: load_file_name(path) })?;
    let mut r = std::io::BufReader::with_capacity(64 * 1024, f);
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.read_line(&mut line).map_err(|e| LoadError::Read { source: LoadSource::PackDir, kind: e.kind(), file: load_file_name(path) })?;
        if n == 0 {
            return Ok(Ok(()));
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        } else if strip_final_cr && line.ends_with('\r') {
            line.pop();
        }
        if let Err(e) = on_line(&line) {
            return Ok(Err(e));
        }
    }
}

/// Stream enabled pack files in `dir` directly into `core.layer_builder()` with 64 KiB buffered reads
/// and 4-shard `PACK-DUP` dedupe, avoiding >2 MiB whole-file / concatenated pack text allocations.
fn stream_packs_into_layer(core: &Lexicon, dir: &Path, mask: u32) -> Result<Result<Lexicon, crate::Error>, LoadError> {
    let mut files: Vec<(bool, PathBuf)> = Vec::new();
    for oov in [true, false] {
        for (bit, name) in PACK_FILES {
            if mask & bit == 0 || (bit & PACK_OOV != 0) != oov {
                continue;
            }
            let p = dir.join(name);
            match std::fs::File::open(&p) {
                Ok(_) => files.push((oov, p)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(LoadError::Read { source: LoadSource::PackDir, kind: e.kind(), file: load_file_name(&p) }),
            }
        }
    }
    if files.is_empty() {
        return Ok(Ok(core.core_view()));
    }
    let same_next_oov = |i: usize| files.get(i + 1).is_some_and(|f| f.0 == files[i].0);
    let mut first: [HashMap<Box<str>, usize, PackFxBuild>; 4] = std::array::from_fn(|_| HashMap::default());
    if files.len() > 1 {
        for i in 1..files.len() {
            let _ = stream_pack_lines::<std::convert::Infallible>(&files[i].1, same_next_oov(i), |l| {
                if let Some(k) = pack_row_key(l) {
                    let s = &mut first[pack_key_shard(k)];
                    if !s.contains_key(k) {
                        s.insert(Box::from(k), i);
                    }
                }
                Ok(())
            })?;
        }
        if first.iter().any(|s| !s.is_empty()) {
            let mut filter = vec![0u64; 1 << 10];
            for shard in &first {
                for k in shard.keys() {
                    if let Some((_, w)) = k.split_once('\t') {
                        let b = pack_word_bit(w);
                        filter[b >> 6] |= 1 << (b & 63);
                    }
                }
            }
            let _ = stream_pack_lines::<std::convert::Infallible>(&files[0].1, same_next_oov(0), |l| {
                let Some(w) = l.split_once('\t').and_then(|(_, rest)| rest.split_once('\t')).map(|(w, _)| w) else { return Ok(()) };
                let b = pack_word_bit(w);
                if filter[b >> 6] & (1 << (b & 63)) == 0 {
                    return Ok(());
                }
                if let Some(k) = pack_row_key(l) {
                    if let Some(v) = first[pack_key_shard(k)].get_mut(k) {
                        *v = 0;
                    }
                }
                Ok(())
            })?;
        }
    }
    let first_empty = first.iter().all(HashMap::is_empty);
    let mut builder = core.layer_builder();
    for (i, (oov, path)) in files.iter().enumerate() {
        let layer = if *oov { OverlayLayer::PackOov } else { OverlayLayer::PackOther };
        let strip_cr = same_next_oov(i);
        if i == 0 || first_empty {
            if let Err(e) = stream_pack_lines(path, strip_cr, |line| builder.feed(line, layer))? {
                return Ok(Err(e));
            }
        } else {
            let mut dropped_here: HashSet<Box<str>, PackFxBuild> = HashSet::default();
            if let Err(e) = stream_pack_lines(path, strip_cr, |line| {
                if let Some(k) = pack_row_key(line) {
                    if first[pack_key_shard(k)].get(k).is_some_and(|&f| f < i)
                        && crate::overlay_row(line).is_some()
                        && !dropped_here.contains(k)
                    {
                        dropped_here.insert(Box::from(k));
                        return Ok(());
                    }
                }
                builder.feed(line, layer)
            })? {
                return Ok(Err(e));
            }
        }
    }
    Ok(builder.finish())
}

/// The enabled packs' files in reading order (`PACK_OOV` first, then `PACK_FILES` order), joined, with a row dropped when its (reading, word)
/// is a row of a pack file read earlier (PACK-DUP, docs/spec/lexicon-and-packs.md §1.1): the pack read first keeps its row, so turning on a later
/// pack never changes an earlier pack's rows. Kept as they are, for the layer to refuse as before: a repeat inside one file (`OverlayDuplicate`),
/// a `colloq` row (`LayerColloqRow`), a `manual` row, and a row that does not parse (`BadOverlayRow`); a row is dropped only when the layer's own
/// `overlay_row` parses it. Also returns the dropped rows' numbers (from 1) over the plain join, ascending, for `pack_row_site`. With no row
/// dropped the text is byte for byte the plain join; with one pack file or none no key table is built.
fn read_packs_parts(dir: &Path, mask: u32) -> Result<(String, usize, Vec<usize>), LoadError> {
    let mut files: Vec<(bool, String)> = Vec::new();
    for oov in [true, false] {
        for (bit, name) in PACK_FILES {
            if mask & bit == 0 || (bit & PACK_OOV != 0) != oov {
                continue;
            }
            match read_file(dir.join(name), LoadSource::PackDir) {
                Ok(t) => files.push((oov, t)),
                Err(LoadError::Read { kind: std::io::ErrorKind::NotFound, .. }) => {}
                Err(e) => return Err(e),
            }
        }
    }
    // A row's (reading, word) from its four fields, without parsing the score; None for a row the dedupe leaves alone (not four fields,
    // `colloq`, `manual`). A row whose score does not parse can still give a key here, but such a row fails the whole load in the layer.
    fn key(line: &str) -> Option<(&str, &str)> {
        let mut it = line.split('\t');
        let (Some(r), Some(w), Some(_), Some(tag), None) = (it.next(), it.next(), it.next(), it.next(), it.next()) else {
            return None;
        };
        (tag != crate::tone3::COLLOQ_TAG && tag != crate::MANUAL_TAG).then_some((r, w))
    }
    // Whether the join inserts a `\n` right after `files[i]` inside the same `with_layer_parts` partition (`PackOov` or `PackOther`):
    // only then does a trailing bare `\r` on the file's last line become `\r\n` and get stripped by `str::lines()` in the layer builder.
    let joined_lf = |i: usize| !files[i].1.is_empty() && !files[i].1.ends_with('\n') && files.get(i + 1).is_some_and(|f| f.0 == files[i].0);
    let file_text = |i: usize| if joined_lf(i) { files[i].1.strip_suffix('\r').unwrap_or(&files[i].1) } else { files[i].1.as_str() };
    // (reading, word) -> the index of the first file it is a row of, built from the files after the first only. The first file (the largest
    // when the animation pack is on: 45,016 rows against about 3,000 in the rest on 2026-12-10) is looked up against this small table and copied
    // whole, never inserted row by row: inserting every one of its rows into a table that size was most of the dedupe's time.
    // A multiply-rotate hasher for `first` (built and probed per row of every file after the first, plus filter hits of file 0) and `dropped_here`:
    // std's default SipHash was a visible part of the lookup cost.
    #[derive(Default)]
    struct Fx(u64);
    impl std::hash::Hasher for Fx {
        fn write(&mut self, b: &[u8]) {
            for c in b.chunks(8) {
                let mut a = [0u8; 8];
                a[..c.len()].copy_from_slice(c);
                self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(a)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
            }
        }
        fn finish(&self) -> u64 {
            self.0
        }
    }
    type FxBuild = std::hash::BuildHasherDefault<Fx>;
    let mut first: HashMap<(&str, &str), usize, FxBuild> = HashMap::default();
    if files.len() > 1 {
        for i in 1..files.len() {
            for l in file_text(i).lines() {
                if let Some(k) = key(l) {
                    first.entry(k).or_insert(i);
                }
            }
        }
        if !first.is_empty() {
            // A 2^16-bit filter over a cheap hash of the word, from the later files' keys: a first-file row whose word misses it (about 95% of
            // them with 3,000 later keys) is passed over after two tab searches, without splitting the row or hashing the key in full.
            fn word_bit(w: &str) -> usize {
                let x = w.bytes().take(8).fold(w.len() as u64, |x, c| x.wrapping_mul(31).wrapping_add(c as u64));
                ((x ^ (x >> 29)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 48) as usize
            }
            let mut filter = vec![0u64; 1 << 10];
            for &(_, w) in first.keys() {
                let b = word_bit(w);
                filter[b >> 6] |= 1 << (b & 63);
            }
            for l in file_text(0).lines() {
                let Some(w) = l.split_once('\t').and_then(|(_, rest)| rest.split_once('\t')).map(|(w, _)| w) else { continue };
                let b = word_bit(w);
                if filter[b >> 6] & (1 << (b & 63)) == 0 {
                    continue;
                }
                if let Some(v) = key(l).and_then(|k| first.get_mut(&k)) {
                    *v = 0;
                }
            }
        }
    }
    let (mut text, mut oov_len, mut dropped) = (String::new(), 0, Vec::new());
    // Rows counted so far, and the files copied whole whose rows are not counted yet: a row number is needed only when a row is dropped,
    // so the large first file is not scanned for line breaks on every build.
    let (mut row, mut uncounted) = (0, Vec::new());
    for (i, (oov, t)) in files.iter().enumerate() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if i == 0 || first.is_empty() {
            text.push_str(t);
            uncounted.push(t.as_str());
        } else {
            // The keys of this file already dropped once: a second row of this file stays for the layer to refuse.
            let mut dropped_here: HashSet<(&str, &str), FxBuild> = HashSet::default();
            let add_lf = joined_lf(i);
            for piece in t.split_inclusive('\n') {
                row += 1;
                // The line as `str::lines` gives it in the layer's partition.
                let line = match piece.strip_suffix('\n') {
                    Some(l) => l.strip_suffix('\r').unwrap_or(l),
                    None if add_lf => piece.strip_suffix('\r').unwrap_or(piece),
                    None => piece,
                };
                if let Some(k) = key(line) {
                    if first.get(&k).is_some_and(|&f| f < i) && crate::overlay_row(line).is_some() && dropped_here.insert(k) {
                        row += uncounted.drain(..).map(|t: &str| t.lines().count()).sum::<usize>();
                        dropped.push(row);
                        continue;
                    }
                }
                text.push_str(piece);
            }
        }
        if *oov && files.get(i + 1).is_none_or(|f| !f.0) {
            oov_len = text.len();
        }
    }
    Ok((text, oov_len, dropped))
}

/// The pack file and the row in it that row `row` (from 1) of the text `read_packs_split` returns is: the files are read in that function's order,
/// so a row's number over the whole text, counted back over the rows the dedupe dropped, counts the lines of the files before it.
fn pack_row_site(dir: &Path, mask: u32, row: usize) -> Option<(&'static str, usize)> {
    let (_, _, dropped) = read_packs_parts(dir, mask).ok()?;
    let mut row = row;
    for d in dropped {
        if d <= row {
            row += 1;
        } else {
            break;
        }
    }
    let mut seen = 0;
    for oov in [true, false] {
        for (bit, name) in PACK_FILES {
            if mask & bit == 0 || (bit & PACK_OOV != 0) != oov {
                continue;
            }
            let n = read_file(dir.join(name), LoadSource::PackDir).map_or(0, |t| t.lines().count());
            if row <= seen + n {
                return Some((name, row - seen));
            }
            seen += n;
        }
    }
    None
}

/// The always-on names layer (docs/spec/lexicon-and-packs.md §3, §1.1): read after `sandhi-add.tsv` into the lexicon
/// and, like `overlay-add.tsv`, into the capping text. Missing is a load failure, as for `overlay-add.tsv`.
pub const NAMES_FILE: &str = "names-add.tsv";

/// `load_lexicon` with the rows of `packs` (`(directory, mask)`, see `read_packs_detailed`) after `names-add.tsv`,
/// plus those rows alone (empty with no pack), for `capping_overlay`. `None` or an empty mask: exactly
/// `load_lexicon`. The engine and the evaluation CLI share this.
pub fn load_lexicon_packs(data_dir: &Path, packs: Option<(&Path, u32)>) -> Result<(Arc<Lexicon>, String), EngineError> {
    load_lexicon_packs_detailed(data_dir, packs).map_err(|_| EngineError::LoadFailed)
}

/// `load_lexicon_packs` with the failing file named (the evaluation CLI prints it).
pub fn load_lexicon_packs_detailed(data_dir: &Path, packs: Option<(&Path, u32)>) -> Result<(Arc<Lexicon>, String), LoadError> {
    load_lexicon_extra_detailed(data_dir, packs, None, true)
}

/// `load_lexicon_packs_detailed` plus the evaluation-only `--extra-overlay` file (docs/spec/lexicon-and-packs.md §3.6):
/// its rows join the lexicon after the packs' rows and come back in the returned text, so `capping_overlay` caps them
/// the same way. `None`: exactly `load_lexicon_packs_detailed`. A missing or unreadable file is a load failure naming it.
/// `names` false (the CLI's evaluation-only `--no-names`) leaves `names-add.tsv` out of the lexicon; the engine always passes true.
pub fn load_lexicon_extra_detailed(data_dir: &Path, packs: Option<(&Path, u32)>, extra_file: Option<&Path>, names: bool) -> Result<(Arc<Lexicon>, String), LoadError> {
    load_lexicon_extra_mode(data_dir, packs, extra_file, names, AssetMode::MemoryFirst)
}

/// `load_lexicon_extra_detailed` reading `lexicon-core.sjlx` as `mode` says (docs/spec/c-abi.md §5.6; the evaluation CLI's `--asset-mode`).
pub fn load_lexicon_extra_mode(data_dir: &Path, packs: Option<(&Path, u32)>, extra_file: Option<&Path>, names: bool, mode: AssetMode) -> Result<(Arc<Lexicon>, String), LoadError> {
    load_lexicon_over(None, data_dir, packs, extra_file, names, mode)
}

/// The variant-order table in the data directory (docs/spec/decoder.md §2.3): `reading<TAB>less-typed<TAB>more-typed<TAB>source` rows.
pub const VARIANT_ORDER_FILE: &str = "variant-order.tsv";


/// The precompiled always-on lexicon in the data directory (docs/spec/lexicon-binary.md): optional; when it is there the core is mapped from it
/// instead of built from the text, and a file that fails any check (or is stale) is a load failure, never the text route.
pub const LEXICON_BIN_FILE: &str = "lexicon-core.sjlx";

/// Evaluation only (`shanjie-eval --lexicon-bin`, `shanjie-replay --lexicon-bin`): the `.sjlx` every lexicon load of this process maps instead
/// of looking in the data directory, its five source files' SHA-256 checked too. `None`: the data directory decides again.
static LEXICON_BIN: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Evaluation only: sets the file of `LEXICON_BIN` (call it before loading the lexicon), like `tone3::set_neutral_delta`.
pub fn set_lexicon_bin(path: Option<PathBuf>) {
    *LEXICON_BIN.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// The precompiled core part of the prediction index and capped scores of the always-on lexicon in the data directory
/// (docs/spec/prediction-index-binary.md): optional; when it is there `load_lm` maps it instead of capping the lexicon and building the
/// tables, and a file that fails any check is a load failure, never the build.
pub const PREDIDX_BIN_FILE: &str = crate::predidx::FILE;

/// Evaluation only (`shanjie-eval --pred-row-dump --predidx-bin`, `shanjie-replay --predidx-bin`): the `.sjpi` every `load_lm` of this process
/// maps instead of looking in the data directory. `None`: the data directory decides again.
static PREDIDX_BIN: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Evaluation only: sets the file of `PREDIDX_BIN` (call it before `load_lm`), like `set_lexicon_bin`.
pub fn set_predidx_bin(path: Option<PathBuf>) {
    *PREDIDX_BIN.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// The reading table and the checks of the boost tables precompiled, in the data directory beside `LEXICON_BIN_FILE` (docs/spec/load-derived-binary.md):
/// optional; without it both are worked out from the text. A file that fails a check fails `load_lm`.
pub const LOAD_DERIVED_BIN_FILE: &str = crate::load_derived::FILE;

/// Evaluation only (`shanjie-replay --load-derived-bin`): the `.sjld` every engine of this process that is built from the files reads instead of looking
/// in the data directory; one that is not there is a refusal. `None`: the data directory decides again.
static LOAD_DERIVED_BIN: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Evaluation only: sets the file of `LOAD_DERIVED_BIN` (call it before an engine is made), like `set_lexicon_bin`.
pub fn set_load_derived_bin(path: Option<PathBuf>) {
    *LOAD_DERIVED_BIN.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// The `load-derived.sjld` of `data_dir` for the always-on lexicon of `lex`: `Ok(None)` only when there is no entry of that name (a dangling link is a
/// file that fails to open).
fn load_load_derived(lex: &Lexicon, data_dir: &Path) -> Result<Option<Arc<LoadDerived>>, LoadDerivedError> {
    let forced = LOAD_DERIVED_BIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let path = forced.clone().unwrap_or_else(|| data_dir.join(LOAD_DERIVED_BIN_FILE));
    if forced.is_none() && matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    LoadDerived::open(&path, lex).map(|d| Some(Arc::new(d)))
}

/// The layer of the default packs precompiled, in the data directory beside the other two files (docs/spec/pack-layer-binary.md). Optional: an
/// engine with other packs does not look at it, and one that refuses it builds the same layer from the packs' files.
pub const PACKIMG_BIN_FILE: &str = crate::packimg::FILE;

/// Evaluation only (`--packimg-bin` of `shanjie-replay` and `shanjie-eval --pred-row-dump`): the `.sjpk` every engine of this process reads its packs from.
/// With one set a refusal, other packs among them, is a load failure (`packimg_refusal` says why). `None`: the data directory decides again.
static PACKIMG_BIN: std::sync::Mutex<(Option<PathBuf>, Option<crate::packimg::PackImgError>)> = std::sync::Mutex::new((None, None));

/// Evaluation only: sets the file of `PACKIMG_BIN` (call it before the engine is made), like `set_lexicon_bin`.
pub fn set_packimg_bin(path: Option<PathBuf>) {
    *PACKIMG_BIN.lock().unwrap_or_else(|e| e.into_inner()) = (path, None);
}

/// Why the last engine of this process refused the file of `set_packimg_bin`.
pub fn packimg_refusal() -> Option<crate::packimg::PackImgError> {
    PACKIMG_BIN.lock().unwrap_or_else(|e| e.into_inner()).1
}

/// Whether a refusal `e` of the pack image fails the load: only of a file that was asked for by name.
fn packimg_refused(e: crate::packimg::PackImgError) -> bool {
    let mut of = PACKIMG_BIN.lock().unwrap_or_else(|e| e.into_inner());
    if of.0.is_some() {
        of.1 = Some(e);
    }
    of.0.is_some()
}

/// Evaluation only (`shanjie-eval --pred-row-dump --lmidx-bin`, `shanjie-replay --lmidx-bin`): the model index file (`.sjli`,
/// docs/spec/models.md §2.4) every `load_lm` of this process maps instead of looking beside the model. `None`: the model's folder decides again.
static LMIDX_BIN: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Evaluation only: sets the file of `LMIDX_BIN` (call it before `load_lm`), like `set_predidx_bin`.
pub fn set_lmidx_bin(path: Option<PathBuf>) {
    *LMIDX_BIN.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// Precompiled sorted binary image of `english.tsv` (`CORE-HEAP-SLIM-1` §1.1).
pub const ENGAUTO_BIN_FILE: &str = crate::english_auto::FILE;

/// Evaluation only (`shanjie-eval --engauto-bin`, `shanjie-replay --engauto-bin`, `english-sim --engauto-bin`):
/// the `.sjea` file every engine build of this process opens instead of looking in the data directory.
static ENGAUTO_BIN: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Evaluation only: sets the file of `ENGAUTO_BIN` (call it before `Engine::new*`), like `set_lexicon_bin`.
pub fn set_engauto_bin(path: Option<PathBuf>) {
    *ENGAUTO_BIN.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// Loads `english-auto.sjea` when present (or forced by `set_engauto_bin`), failing closed on any error;
/// falls back to `english.tsv` only when `english-auto.sjea` does not exist at all (`ErrorKind::NotFound`).
fn load_auto_table_mode(data_dir: &Path, mode: AssetMode) -> Result<Option<Arc<AutoTable>>, EngineError> {
    let forced = ENGAUTO_BIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let path = forced.clone().unwrap_or_else(|| data_dir.join(ENGAUTO_BIN_FILE));
    // `symlink_metadata`: only no entry at all falls back to english.tsv; a dangling link fails closed.
    if forced.is_none() && matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(AutoTable::load(&data_dir.join("english.tsv")).map(Arc::new));
    }
    crate::english_auto::open(&path, data_dir, forced.is_some(), mode)
        .map(|t| Some(Arc::new(t)))
        .map_err(|_| EngineError::LoadFailed)
}

/// The capped core of the always-on lexicon `core` (a lexicon without a layer) for the model `lm`, as `load_lm` gets it, the demote table
/// `demote` resolved against it. With a `predidx-core.sjpi` in the data directory (or the `set_predidx_bin` file) the file is mapped and
/// checked in full (`predidx::open`) and the capped core is the file's: its capped entries read in place, its part of the prediction index
/// already in it, and neither overlay-add.tsv nor names-add.tsv read here. A refusal is `Err(Some(kind))`, never a panic and never the route
/// below instead; a lexicon built from the text with such a file there is refused (`LexiconNotMapped`). No such file (as for the lexicon
/// file, no directory entry at all: a dangling link is a file that fails to open): capped here from those two files
/// (`capped_core_streamed`), the prediction index built on first use; a file that cannot be read is `Err(None)`.
/// Public for the engine tests, which build the engine's capped core without an engine.
#[doc(hidden)]
pub fn load_capped_core(core: &Lexicon, data_dir: &Path, lm: &Lm, demote: Option<&Demote>) -> Result<crate::lm::CappedCore, Option<crate::predidx::PredidxError>> {
    load_capped_core_mode(core, data_dir, lm, demote, AssetMode::MemoryFirst)
}

/// `load_capped_core` in load mode `mode`: with `AssetMode::SpeedFirst` a `predidx-core.sjpi` is mapped whole for the core's life
/// (`predidx::open_mode`, docs/spec/c-abi.md §5.6).
pub(crate) fn load_capped_core_mode(core: &Lexicon, data_dir: &Path, lm: &Lm, demote: Option<&Demote>, mode: AssetMode) -> Result<crate::lm::CappedCore, Option<crate::predidx::PredidxError>> {
    let forced = PREDIDX_BIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let path = forced.clone().unwrap_or_else(|| data_dir.join(PREDIDX_BIN_FILE));
    if forced.is_none() && matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return capped_core_streamed(core, data_dir, lm, demote).map_err(|_| None);
    }
    let mut mapped = crate::predidx::open_mode(&path, Arc::new(core.core_view()), lm, demote, mode).map_err(Some)?;
    let cap = stream_curated_word_bits(&core.core_view(), data_dir, true).map_err(|_| None)?;
    mapped.set_curated(&cap);
    Ok(mapped)
}

/// The digit table of the lexicon `lex` in `data_dir`, as `Engine::new` gets it (docs/spec/english-mixed.md §7.8). With the always-on lexicon
/// mapped from a `lexicon-core.sjlx` the table is the file's, read in place (docs/spec/lexicon-binary.md §5): `digits.tsv` is not read, and a
/// file built without a table (no `digits.tsv`, or one that does not parse) gives none. Otherwise `digits.tsv` of `data_dir`: a missing or
/// malformed table is no table and says nothing. Public for the engine tests, which give the engine's table to engines made without `Engine::new`.
#[doc(hidden)]
pub fn load_digit_table(lex: &Lexicon, data_dir: &Path) -> Option<Arc<DigitTable>> {
    match lex.core_digit_table() {
        Some(mapped) => mapped.map(Arc::new),
        None => std::fs::read_to_string(data_dir.join(crate::lexbin::DIGITS_FILE)).ok().and_then(|t| DigitTable::parse(&t)).map(Arc::new),
    }
}

/// The always-on lexicon of `data_dir` (see `load_lexicon_core_text`): mapped from `LEXICON_BIN_FILE` when the data directory has one (or from
/// the `set_lexicon_bin` file), held against this run's settings and the source files (`lexbin::open`, read as `mode` says); otherwise built
/// from the text (the same in both modes).
fn load_lexicon_core(data_dir: &Path, names: bool, mode: AssetMode) -> Result<Lexicon, LoadError> {
    let forced = LEXICON_BIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let path = forced.clone().unwrap_or_else(|| data_dir.join(LEXICON_BIN_FILE));
    // `symlink_metadata`: only no entry at all means the text route; a dangling link is a file that fails to open.
    if forced.is_none() && matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return load_lexicon_core_text(data_dir, names);
    }
    let source = if forced.is_some() { LoadSource::LexiconBin } else { LoadSource::DataDir };
    let core = crate::lexbin::open(&path, data_dir, names, crate::tone3::neutral_delta(), forced.is_some(), mode).map_err(|e| LoadError::Parse { source, file: load_file_name(&path), detail: e.to_string() })?;
    Ok(Lexicon::over(Arc::new(core)))
}

/// The always-on lexicon of `data_dir` built from the text: the base, then `overlay-add.tsv`, `sandhi-add.tsv` and (`names`) `names-add.tsv`, with the
/// variant-order table applied. No pack row and no rerank-protect row: `load_lexicon_over` puts those over it.
pub(crate) fn load_lexicon_core_text(data_dir: &Path, names: bool) -> Result<Lexicon, LoadError> {
    // Layer by layer, one pass: each file is streamed through a 64 KiB buffer line by line into the builder, so no file's whole text (the 21 MB
    // overlay) is ever held. The files are read in the order of the layers (base, overlay, sandhi, names), so a read error names the first
    // unreadable one; a bad base score or overlay row stops the feeding (the builder's own flags) while the reading goes on.
    let mut b = Builder::default();
    stream_lines(data_dir.join("bopomola-data.txt"), LoadSource::DataDir, |line| b.feed_base_line(line))?;
    b.finish_base();
    let layers = [("overlay-add.tsv", OverlayLayer::Overlay), ("sandhi-add.tsv", OverlayLayer::Sandhi), (NAMES_FILE, OverlayLayer::Names)];
    for (file, layer) in layers.into_iter().filter(|&(_, l)| names || l != OverlayLayer::Names) {
        stream_lines(data_dir.join(file), LoadSource::DataDir, |line| b.feed_overlay_line(line, layer))?;
    }
    // Required like the other data files (docs/spec/decoder.md §2.3): missing, malformed, or naming a spelling the lexicon lacks is a load failure.
    let variants = VariantOrder::parse(&read_file(data_dir.join(VARIANT_ORDER_FILE), LoadSource::DataDir)?).map_err(|e| LoadError::Parse { source: LoadSource::DataDir, file: VARIANT_ORDER_FILE.into(), detail: e.to_string() })?;
    b.finish(Some(&variants), crate::apply_variant_order).map_err(|e| LoadError::Parse { source: LoadSource::DataDirRoot, file: load_file_name(data_dir), detail: e.to_string() })
}

/// `load_lexicon_extra_mode` over an always-on lexicon that is already loaded (`core`: a lexicon without a layer; `None` reads it): the packs' rows and the
/// evaluation-only extra rows become a layer over it (`Lexicon::with_layer_parts`: the `PACK_OOV` prefix of the pack text as `PackOov` rows, the
/// rest as `PackOther`, the extra file as `Extra`), then the rerank-protect rows and each loaded pack's `<pack>-protect.tsv` are checked against the whole. A colloquial row among the packs'
/// rows fails the load, naming the pack file and the row in it (`pack_row_site`).
fn load_lexicon_over(core: Option<&Lexicon>, data_dir: &Path, packs: Option<(&Path, u32)>, extra_file: Option<&Path>, names: bool, mode: AssetMode) -> Result<(Arc<Lexicon>, String), LoadError> {
    let loaded;
    let core = match core {
        Some(c) => c,
        None => {
            loaded = load_lexicon_core(data_dir, names, mode)?;
            &loaded
        }
    };
    crate::lap!("lex_core");
    let (mut extra, oov_len) = match packs {
        Some((dir, mask)) => read_packs_split(dir, mask)?,
        None => (String::new(), 0),
    };
    crate::lap!("lex_read_packs");
    let (oov, rest) = extra.split_at(oov_len);
    // `read_packs_split` puts a line break between two files when the first lacks one: if it is the first byte of `rest`, it ends the last `PackOov` line.
    let rest = rest.strip_prefix('\n').filter(|_| !oov.is_empty() && !oov.ends_with('\n')).unwrap_or(rest);
    let extra_rows = match extra_file {
        Some(f) => read_file(f.to_path_buf(), LoadSource::ExtraFile)?,
        None => String::new(),
    };
    let lex = core.with_layer_parts(&[(oov, OverlayLayer::PackOov), (rest, OverlayLayer::PackOther), (&extra_rows, OverlayLayer::Extra)]).map_err(|e| {
        if let (crate::Error::LayerColloqRow { row }, Some((dir, mask))) = (&e, packs) {
            if let Some((file, k)) = pack_row_site(dir, mask, *row) {
                return LoadError::Parse { source: LoadSource::PackDir, file: file.into(), detail: format!("{e} (row {k} of this pack file)") };
            }
        }
        LoadError::Parse { source: LoadSource::DataDirRoot, file: load_file_name(data_dir), detail: e.to_string() }
    })?;
    crate::lap!("lex_layer");
    if !extra_rows.is_empty() {
        extra = join_overlays(extra, &extra_rows);
    }
    // Required too (docs/spec/lexicon-and-packs.md §2.12): the rerank-protect words join the manual mask; missing or malformed is a load failure.
    let lex = apply_rerank_protect(lex, data_dir, packs)?;
    crate::lap!("lex_protect");
    Ok((Arc::new(lex), extra))
}

/// Apply `rerank-protect.tsv` and each loaded pack's optional `<pack>-protect.tsv` onto `lex`.
fn apply_rerank_protect(lex: Lexicon, data_dir: &Path, packs: Option<(&Path, u32)>) -> Result<Lexicon, LoadError> {
    let protect = read_file(data_dir.join(RERANK_PROTECT_FILE), LoadSource::DataDir)?;
    let mut lex = lex.with_protected(&protect).map_err(|detail| LoadError::Parse { source: LoadSource::DataDir, file: RERANK_PROTECT_FILE.into(), detail })?;
    // Each loaded pack's own protect table (`<pack>-protect.tsv`, docs/spec/lexicon-and-packs.md §2.12), in `PACK_FILES` order: optional like
    // `<pack>-boost.tsv`, read only for a pack whose bit is set and whose `-add.tsv` is there, so with the packs off nothing here runs.
    if let Some((pdir, mask)) = packs {
        for (bit, add_file) in PACK_FILES {
            if mask & bit == 0 || !pdir.join(add_file).is_file() {
                continue;
            }
            let path = pdir.join(add_file.replace("-add.tsv", PACK_PROTECT_SUFFIX));
            let text = match read_file(path.clone(), LoadSource::PackDir) {
                Ok(t) => t,
                Err(LoadError::Read { kind: std::io::ErrorKind::NotFound, .. }) => continue,
                Err(e) => return Err(e),
            };
            // The file name and the row only (docs/spec/privacy.md §4): the pack folder is the caller's path.
            let file = add_file.replace("-add.tsv", PACK_PROTECT_SUFFIX);
            lex = lex.with_protected(&text).map_err(|detail| LoadError::Parse { source: LoadSource::PackDir, file, detail })?;
        }
    }
    Ok(lex)
}

/// The lexicon of `core` with the packs `mask` of `dir` built from their files, for `packimg::build_image`.
pub(crate) fn packs_over(core: &Lexicon, dir: &Path, mask: u32) -> Result<Lexicon, String> {
    stream_packs_into_layer(core, dir, mask).map_err(|e| e.to_string())?.map_err(|e| format!("cannot parse the packs: {e}"))
}

/// Engine-only lexicon load (`Engine::build`): the default packs' layer from `packs-default.sjpk` when the data directory has one that this run can
/// use (docs/spec/pack-layer-binary.md §5), else streams enabled pack files line by line into `LayerBuilder`
/// without allocating the concatenated `extra` text string that `Engine::build` discards. The second value: why the file was not used, for an
/// engine that could have.
fn load_lexicon_engine(core: Option<&Lexicon>, data_dir: &Path, packs: Option<(&Path, u32)>, mode: AssetMode) -> Result<(Arc<Lexicon>, Option<crate::packimg::PackImgError>), LoadError> {
    let loaded;
    let core = match core {
        Some(c) => c,
        None => {
            loaded = load_lexicon_core(data_dir, true, mode)?;
            &loaded
        }
    };
    crate::lap!("lex_core");
    let forced = PACKIMG_BIN.lock().unwrap_or_else(|e| e.into_inner()).0.clone();
    let mut refused = None;
    if packs.is_none() && packimg_refused(crate::packimg::PackImgError::Mask) {
        return Err(LoadError::Parse { source: LoadSource::DataDir, file: PACKIMG_BIN_FILE.into(), detail: crate::packimg::PackImgError::Mask.to_string() });
    }
    if let Some((dir, mask)) = packs.filter(|p| p.1 == PACK_DEFAULT || forced.is_some()) {
        let named = forced.is_some();
        let path = forced.unwrap_or_else(|| data_dir.join(PACKIMG_BIN_FILE));
        // A lexicon made from text can use no file: said without reading one, unless one was named.
        let opened = if core.core_image_hash().is_none() && !named { Err(crate::packimg::PackImgError::LexiconNotMapped) } else { crate::packimg::open_layer(&path, core, dir, mask, mode) };
        match opened {
            Ok(lex) => {
                crate::lap!("lex_packimg");
                return Ok((Arc::new(apply_rerank_protect(lex, data_dir, packs)?), None));
            }
            Err(e) if packimg_refused(e) => return Err(LoadError::Parse { source: LoadSource::DataDir, file: PACKIMG_BIN_FILE.into(), detail: e.to_string() }),
            Err(e) => refused = Some(e),
        }
    }
    let lex_res = match packs {
        Some((dir, mask)) => stream_packs_into_layer(core, dir, mask)?,
        None => Ok(core.core_view()),
    };
    crate::lap!("lex_read_packs");
    let lex = lex_res.map_err(|e| {
        if let (crate::Error::LayerColloqRow { row }, Some((dir, mask))) = (&e, packs) {
            if let Some((file, k)) = pack_row_site(dir, mask, *row) {
                return LoadError::Parse { source: LoadSource::PackDir, file: file.into(), detail: format!("{e} (row {k} of this pack file)") };
            }
        }
        LoadError::Parse { source: LoadSource::DataDirRoot, file: load_file_name(data_dir), detail: e.to_string() }
    })?;
    crate::lap!("lex_layer");
    let lex = apply_rerank_protect(lex, data_dir, packs)?;
    crate::lap!("lex_protect");
    Ok((Arc::new(lex), refused))
}

/// The rerank-protect list in the data directory (docs/spec/lexicon-and-packs.md §2.12): words the rerank may not take out of the n-gram's
/// first choice, with no score change.
pub const RERANK_PROTECT_FILE: &str = "rerank-protect.tsv";

/// A pack's own protect table beside its `-add.tsv` in the packs directory (`medical-protect.tsv`, …; docs/spec/lexicon-and-packs.md §2.12):
/// the same rows and checks as `RERANK_PROTECT_FILE`, read only while that pack is loaded, optional.
pub const PACK_PROTECT_SUFFIX: &str = "-protect.tsv";

/// The text `CappedLexicon::with_packs` takes as its overlay: `overlay-add.tsv` and `names-add.tsv` (read here, as `load_lm` always
/// did for the first), then the packs' rows `load_lexicon_packs` returned (no sandhi rows). Its words are capped at their corpus
/// frequency, except the rows of the `PACK_OOV` packs that `with_packs` takes again as its second text and treats by their tag.
pub fn capping_overlay(data_dir: &Path, layer_rows: &str) -> Result<String, EngineError> {
    capping_overlay_detailed(data_dir, layer_rows).map_err(|_| EngineError::LoadFailed)
}

pub fn capping_overlay_detailed(data_dir: &Path, layer_rows: &str) -> Result<String, LoadError> {
    let overlay = read_file(data_dir.join("overlay-add.tsv"), LoadSource::DataDir)?;
    let overlay = join_overlays(overlay, &read_file(data_dir.join(NAMES_FILE), LoadSource::DataDir)?);
    Ok(if layer_rows.is_empty() { overlay } else { join_overlays(overlay, layer_rows) })
}

/// The words `capping_overlay` would hold (`overlay-add.tsv` then `names-add.tsv`), as a `CapMask` over `lex`'s word index, the files read line by line
/// (line ends removed like `str::lines`) through one reused buffer: the text is never held. The pack words are not in it (`CapMask::or_packs`).
/// A file that is missing or not UTF-8 is a load failure, as in `capping_overlay_detailed`.
pub(crate) fn stream_capping_word_bits(lex: &Lexicon, data_dir: &Path) -> Result<crate::lm::CapMask, EngineError> {
    let lv = lex.startup_view();
    let colloq: HashSet<crate::WordBuf<'_>> = lv.colloq_ranges().flatten().map(|p| lv.word(p)).collect();
    let mut cap = crate::lm::CapMask::new(lex);
    for (file, curated_all) in [("overlay-add.tsv", false), (NAMES_FILE, true)] {
        stream_lines(data_dir.join(file), LoadSource::DataDir, |line| cap.feed_line_view(&lv, &colloq, line, curated_all)).map_err(|_| EngineError::LoadFailed)?;
    }
    Ok(cap)
}

/// Curated-only streaming over `overlay-add.tsv` (`slang`) and optionally `names-add.tsv` (`names`), for mapped `load_capped_core` and `load_curated_mask`.
fn stream_curated_word_bits(core: &Lexicon, data_dir: &Path, names: bool) -> Result<crate::lm::CapMask, LoadError> {
    let lv = core.startup_view();
    let mut cap = crate::lm::CapMask::new(core);
    let mut colloq: Option<HashSet<String>> = None;
    let files: &[(&str, bool)] = if names { &[("overlay-add.tsv", false), (NAMES_FILE, true)] } else { &[("overlay-add.tsv", false)] };
    for &(file, curated_all) in files {
        stream_lines(data_dir.join(file), LoadSource::DataDir, |line| cap.feed_curated_line_view(&lv, &mut colloq, line, curated_all))?;
    }
    Ok(cap)
}

/// Public CLI helper: build the curated anti-split word mask from `data_dir` (`overlay-add.tsv` `slang` rows and, when `names`, `names-add.tsv`).
pub fn load_curated_mask(lex: &Lexicon, data_dir: &Path, names: bool) -> Result<crate::lm::CapMask, LoadError> {
    if lex.has_layer() {
        stream_curated_word_bits(&lex.core_view(), data_dir, names)
    } else {
        stream_curated_word_bits(lex, data_dir, names)
    }
}

/// Precomputes `broken_curated_counts` in the rerank's `view` order (`order` when non-empty, else decoder order)
/// and scatters the counts back into decoder order so `broken_curated[view[0]] == 0`.
pub(super) fn stretch_broken_curated<W: AsRef<str>, P: AsRef<[W]>>(paths: &[P], order: &[usize], capped: &CappedLexicon) -> Vec<u16> {
    if paths.len() < 2 {
        return vec![0; paths.len()];
    }
    if order.is_empty() {
        return crate::tinylm::broken_curated_counts(paths, |w| capped.is_curated(w));
    }
    let view_paths: Vec<&[W]> = order.iter().filter_map(|&i| paths.get(i).map(AsRef::as_ref)).collect();
    let counts = crate::tinylm::broken_curated_counts(&view_paths, |w| capped.is_curated(w));
    let mut out = vec![0u16; paths.len()];
    for (&idx, &c) in order.iter().zip(&counts) {
        if idx < out.len() {
            out[idx] = c;
        }
    }
    out
}

/// Extends `broken_curated` for mixed-word edges (docs/spec/english-mixed.md §14): when the rerank anchor
/// (`view[0]`) takes a leading mixed-word edge (`has_mixed_head[anchor]`), any other candidate that drops
/// that edge (e.g. merging the mixed word's Han character into an ordinary multi-character word like `值得`)
/// pays the existing `GAMMA_SPLIT` anti-split margin (`broken[i] += 1`). Anchor `view[0]` is never penalized.
pub(super) fn add_broken_mixed(broken: &mut [u16], has_mixed_head: &[bool], order: &[usize]) {
    let anchor = order.first().copied().unwrap_or(0);
    if !has_mixed_head.get(anchor).copied().unwrap_or(false) {
        return;
    }
    for (i, b) in broken.iter_mut().enumerate() {
        if i != anchor && !has_mixed_head.get(i).copied().unwrap_or(false) {
            *b = b.saturating_add(1);
        }
    }
}

/// The capped core of `core` (a lexicon without a layer) as `Engine::install_lm` builds it without a `predidx-core.sjpi`
/// (`load_capped_core`), and as `shanjie-eval predidx build` builds the one it writes into that file: the overlay words read from
/// `overlay-add.tsv` and `names-add.tsv` line by line (`stream_capping_word_bits`), the demote table `demote` resolved against it. Public for
/// the tests that compare the mapped capped core with this one.
#[doc(hidden)]
pub fn capped_core_streamed(core: &Lexicon, data_dir: &Path, lm: &Lm, demote: Option<&Demote>) -> Result<crate::lm::CappedCore, EngineError> {
    let cap = stream_capping_word_bits(core, data_dir)?;
    Ok(crate::lm::CappedCore::with_word_masks(core, &cap, lm, demote))
}

/// The reading-decode exemption list in the data directory (docs/spec/decoder.md §5): `syllable<TAB>character` rows whose term is 0.
pub const READING_EXEMPT_FILE: &str = "std-exempt.tsv";

/// The reading table of the decoder (`reading::ReadingDecode`), built from the merged lexicon (`load_lexicon*`'s) and the data directory: the text
/// of `bopomola-data.txt` (the rows the mc estimate counts) and `std-exempt.tsv`. The one function the engine (`load_lm`), the evaluation CLI and the
/// replay call. A missing or unreadable file is a read error naming it, a malformed exemption row a parse error: never a silent table without the exemptions.
pub fn load_reading_decode(lex: &Lexicon, data_dir: &Path) -> Result<crate::reading::ReadingDecode, LoadError> {
    // `bopomola-data.txt` is read twice, line by line (the table, then the mass step), so its 7.5 MB text is never held; a file that is not UTF-8
    // fails the first read whatever the lexicon holds, as the whole-file read did.
    let base = data_dir.join("bopomola-data.txt");
    let open = || std::fs::File::open(&base).map(std::io::BufReader::new).map_err(|e| LoadError::Read { source: LoadSource::DataDir, kind: e.kind(), file: "bopomola-data.txt".into() });
    let fail = |e: std::io::Error| LoadError::Read { source: LoadSource::DataDir, kind: e.kind(), file: "bopomola-data.txt".into() };
    let rd = crate::reading::ReadingDecode::new_from_reader(lex, open()?).map_err(fail)?;
    let exempt = read_file(data_dir.join(READING_EXEMPT_FILE), LoadSource::DataDir)?;
    let rd = rd.with_exempt(&exempt).map_err(|detail| LoadError::Parse { source: LoadSource::DataDir, file: READING_EXEMPT_FILE.into(), detail })?;
    Ok(rd.with_mass_from_reader(lex, open()?).map_err(fail)?.with_syllable_norm(lex))
}

/// The word-boost table in the data directory (docs/spec/decoder.md §4.8): optional; absent leaves the feature off.
pub const WORD_BOOST_FILE: &str = "word-boost.tsv";

/// The tag of the names-layer rows a `school-list` row of the word-boost table may name (docs/spec/lexicon-and-packs.md §3).
const SCHOOL_LIST_TAG: &str = "school-list";

/// The word-boost table of `data_dir` (docs/spec/decoder.md §4.8), the one function the engine (`Engine::new*`) and the evaluation CLI call.
/// `Ok(None)` when the file is not there (the feature is off, the decoder is the one without it). A file that is there must hold: a row that
/// breaks the format (`WordBoost::parse_rows`), a `base` row whose (reading, word) is a row of neither `bopomola-data.txt` nor `overlay-add.tsv`
/// (a `colloq` row does not count), or a `school-list` row whose (reading, word) is not a `school-list` row of `names-add.tsv` is a parse
/// error naming the line; a file that cannot be read is a read error. With `names` false (the CLI's evaluation-only `--no-names`; the engine
/// always passes true) the `school-list` rows are left out unchecked, and the `base` rows are checked and kept as always. The three files
/// are read line by line, only those a row needs (about 45 ms for the shipped base and overlay on the development Mac, measured 2026-12-01;
/// ponytail: it is the read of their 26 MB, a prefilter on the line's start saved 8 ms of it; fold the check into `load_lm`'s own passes
/// over these files if engine creation needs the time back). `reuse`: a table already checked against the same data files (`Shared`); when the file's
/// bytes are the ones it was read from, it is returned and no lexicon file is read.
pub fn load_word_boost(data_dir: &Path, names: bool, reuse: Option<&Arc<WordBoost>>) -> Result<Option<Arc<WordBoost>>, LoadError> {
    Ok(word_boost_tables(data_dir, None, names, reuse, None)?.pop().map(|t| t.table))
}

/// One word-boost table as `word_boost_tables` read it.
pub(crate) struct BoostTable {
    /// Its slot in `load-derived.sjld`.
    pub(crate) slot: usize,
    /// The SHA-256 of its bytes.
    pub(crate) sha: [u8; 32],
    pub(crate) table: Arc<WordBoost>,
    /// `load-derived.sjld` says that every row of these bytes is in the lexicon's files: they were not read.
    from_file: bool,
}

/// `load_word_boost` of the text `text`, whose rows need no look at the lexicon's files when `derived` has these bytes.
fn boost_table(data_dir: &Path, path: &Path, source: LoadSource, slot: usize, rows: Vec<WordBoostRow>, text: &str, label: &str, derived: Option<&LoadDerived>) -> Result<BoostTable, LoadError> {
    let sha = crate::eval::sha256(text.as_bytes());
    let from_file = derived.is_some_and(|d| d.proves_boost(slot, &sha));
    let table = if from_file { WordBoost::labeled(rows, text, label) } else { check_word_boost_rows(data_dir, path, source, rows, text, label)? };
    Ok(BoostTable { slot, sha, table: Arc::new(table), from_file })
}

/// The rows of a word-boost table checked against the layers of `data_dir` (the rules of `load_word_boost`), as the table whose summary mark is `<label>:<sha8 of text>`.
fn check_word_boost_rows(data_dir: &Path, path: &Path, source: LoadSource, rows: Vec<WordBoostRow>, text: &str, label: &str) -> Result<WordBoost, LoadError> {
    let bad = |detail: String| LoadError::Parse { source, file: load_file_name(path), detail };
    // (reading with `-` between the syllables, word) of every row of each layer, and which of them a file of its layer held (a key is in one
    // layer only: `parse_rows` refuses it twice).
    let key = |r: &WordBoostRow| (r.syls.join("-"), r.word.clone());
    let keys = |school: bool| -> Vec<(String, String)> { rows.iter().filter(|r| r.school == school).map(key).collect() };
    let (want, want_school) = (keys(false), keys(true));
    let mut found: HashSet<(String, String)> = HashSet::new();
    // The table is a few dozen rows: a scan of them per line, an allocation only for a hit.
    let mut hit = |want: &[(String, String)], r: &str, w: &str| {
        if want.iter().any(|(wr, ww)| ww == w && wr == r) {
            found.insert((r.to_string(), w.to_string()));
        }
    };
    if !want.is_empty() {
        // As `Builder::feed_base_line` reads the base (three whitespace-separated fields; `#` and `_` lines are no rows).
        stream_lines(data_dir.join("bopomola-data.txt"), LoadSource::DataDir, |line| {
            let mut it = line.split_whitespace();
            if let (Some(r), Some(w), Some(_), None, false) = (it.next(), it.next(), it.next(), it.next(), line.starts_with(['#', '_'])) {
                hit(&want, r, w);
            }
        })?;
        stream_lines(data_dir.join("overlay-add.tsv"), LoadSource::DataDir, |line| {
            let mut it = line.split('\t');
            if let (Some(r), Some(w), Some(_), Some(tag)) = (it.next(), it.next(), it.next(), it.next()) {
                if tag != crate::tone3::COLLOQ_TAG {
                    hit(&want, r, w);
                }
            }
        })?;
    }
    if !want_school.is_empty() {
        stream_lines(data_dir.join(NAMES_FILE), LoadSource::DataDir, |line| {
            let mut it = line.split('\t');
            if let (Some(r), Some(w), Some(_), Some(SCHOOL_LIST_TAG)) = (it.next(), it.next(), it.next(), it.next()) {
                hit(&want_school, r, w);
            }
        })?;
    }
    if let Some(r) = rows.iter().find(|r| !found.contains(&key(r))) {
        let why = if r.school { "a school-list row whose word under this reading is no school-list row of names-add.tsv" } else { "a base row whose word under this reading is in neither bopomola-data.txt nor overlay-add.tsv" };
        return Err(bad(format!("line {}: {why}", r.line)));
    }
    Ok(WordBoost::labeled(rows, text, label))
}

/// The word-boost tables of an engine (docs/spec/decoder.md §4.8, docs/spec/lexicon-and-packs.md §2.13): `word-boost.tsv` of `data_dir` (`load_word_boost`;
/// `reuse` as there) and, for each pack of `packs`' mask whose `-add.tsv` is in the packs directory, in `PACK_FILES` order, `<pack>-boost.tsv` of the packs directory (the pack's name is its file's
/// name without `-add.tsv`). A pack table is optional like `word-boost.tsv`; the same format and checks, except that its layer must be `base` and that
/// no (reading, word) may be in it and in `word-boost.tsv` or an earlier pack table (a parse error naming the pack table's file and line). Returns the
/// `word-boost.tsv` table alone (what `Shared` keeps) and all the tables as one (what the decoder gets); the two are the same table without a pack table.
/// Each pack table is checked against the lexicon files with a pass of its own (about 45 ms, as `load_word_boost`'s).
pub fn load_word_boosts(data_dir: &Path, packs: Option<(&Path, u32)>, names: bool, reuse: Option<&Arc<WordBoost>>) -> Result<(Option<Arc<WordBoost>>, Option<Arc<WordBoost>>), LoadError> {
    word_boost_tables(data_dir, packs, names, reuse, None).map(|t| merge_word_boosts(&t))
}

/// The two results of `load_word_boosts` from its tables.
fn merge_word_boosts(tables: &[BoostTable]) -> (Option<Arc<WordBoost>>, Option<Arc<WordBoost>>) {
    let file = tables.iter().find(|t| t.slot == crate::load_derived::WORD_BOOST_SLOT).map(|t| t.table.clone());
    if tables.len() == usize::from(file.is_some()) {
        return (file.clone(), file);
    }
    (file, Some(Arc::new(WordBoost::merged(tables.iter().map(|t| &*t.table)))))
}

/// Where the checks of `tables` came from (docs/spec/load-derived-binary.md §5): `file`, `text`, `mixed`, or `none` without a table.
fn boost_source(tables: &[BoostTable]) -> &'static str {
    match (tables.iter().any(|t| t.from_file), tables.iter().any(|t| !t.from_file)) {
        (false, false) => "none",
        (true, false) => "file",
        (false, true) => "text",
        (true, true) => "mixed",
    }
}

/// The tables of `load_word_boosts` one by one, `word-boost.tsv` first. The rows of a table whose bytes `derived` has are not looked up again; every other
/// check is made, and a table it does not have is checked as without it.
pub(crate) fn word_boost_tables(data_dir: &Path, packs: Option<(&Path, u32)>, names: bool, reuse: Option<&Arc<WordBoost>>, derived: Option<&LoadDerived>) -> Result<Vec<BoostTable>, LoadError> {
    let path = data_dir.join(WORD_BOOST_FILE);
    let slot = crate::load_derived::WORD_BOOST_SLOT;
    let mut tables: Vec<BoostTable> = Vec::new();
    match read_file(path.clone(), LoadSource::DataDir) {
        Ok(text) => {
            let sha = crate::eval::sha256(text.as_bytes());
            if let Some(wb) = reuse.filter(|wb| wb.sha256() == crate::eval::sha256_hex(text.as_bytes())) {
                tables.push(BoostTable { slot, sha, table: wb.clone(), from_file: derived.is_some_and(|d| d.proves_boost(slot, &sha)) });
            } else {
                let bad = |detail: String| LoadError::Parse { source: LoadSource::DataDir, file: WORD_BOOST_FILE.into(), detail };
                let rows: Vec<WordBoostRow> = WordBoost::parse_rows(&text).map_err(bad)?.into_iter().filter(|r| names || !r.school).collect();
                tables.push(boost_table(data_dir, &path, LoadSource::DataDir, slot, rows, &text, "wb", derived)?);
            }
        }
        Err(LoadError::Read { kind: std::io::ErrorKind::NotFound, .. }) => {}
        Err(e) => return Err(e),
    }
    let Some((pdir, mask)) = packs else { return Ok(tables) };
    let mut seen: HashSet<(Vec<String>, String)> = tables.iter().flat_map(|t| t.table.rows().iter().cloned()).collect();
    for (bit, add_file) in PACK_FILES {
        let (name, path) = (add_file.trim_end_matches("-add.tsv"), pdir.join(add_file.replace("-add.tsv", "-boost.tsv")));
        // Only a pack that is loaded: its bit in the mask and its `-add.tsv` present (a missing pack file contributes nothing, docs/spec/lexicon-and-packs.md §1.1).
        if mask & bit == 0 || !pdir.join(add_file).is_file() {
            continue;
        }
        let text = match read_file(path.clone(), LoadSource::PackDir) {
            Ok(t) => t,
            Err(LoadError::Read { kind: std::io::ErrorKind::NotFound, .. }) => continue,
            Err(e) => return Err(e),
        };
        let bad = |detail: String| LoadError::Parse { source: LoadSource::PackDir, file: load_file_name(&path), detail };
        let rows = WordBoost::parse_rows(&text).map_err(bad)?;
        if let Some(r) = rows.iter().find(|r| r.school) {
            return Err(bad(format!("line {}: a pack's table takes layer base only", r.line)));
        }
        if let Some(r) = rows.iter().find(|r| !seen.insert((r.syls.clone(), r.word.clone()))) {
            return Err(bad(format!("line {}: this word under this reading is in word-boost.tsv or an earlier pack table", r.line)));
        }
        tables.push(boost_table(data_dir, &path, LoadSource::PackDir, crate::load_derived::pack_slot(bit), rows, &text, &format!("pb:{name}"), derived)?);
    }
    Ok(tables)
}

/// The overlay text the lexicon is parsed with: `overlay-add.tsv` then `sandhi-add.tsv`, with a line
/// break between them even if the first lacks a trailing one. Appends in place
/// with an exact reserve: peak RSS of the engine_lm production replay (2026-10-04) was 373 MB before S2r,
/// 390 MB when the 17 MB overlay-add.tsv was copied, 411 MB when push_str grew it by doubling, 375 MB now.
fn join_overlays(mut overlay: String, sandhi: &str) -> String {
    overlay.reserve_exact(sandhi.len() + 1);
    if !overlay.is_empty() && !overlay.ends_with('\n') {
        overlay.push('\n');
    }
    overlay.push_str(sandhi);
    overlay
}

fn trailing_completion_key(seg: &crate::flypy::FlySeg, fkb: &crate::flypy::FirstKeyBodies) -> Option<char> {
    match *seg {
        crate::flypy::FlySeg::Initial { key, .. } | crate::flypy::FlySeg::ZeroStart { key } => Some(key),
        crate::flypy::FlySeg::Raw { first, second: None } if !fkb.get(first).is_empty() => Some(first),
        _ => None,
    }
}

impl Engine {
    pub fn new(data_dir: &Path, layout: Layout) -> Result<Engine, EngineError> {
        Engine::new_with_packs(data_dir, layout, None)
    }

    /// `new` with word packs: `packs` is the packs directory and the `PACK_*` bits to enable (acg-pack
    /// docs/spec/lexicon-and-packs.md §4.1). The pack rows are a layer over the always-on lexicon (`Lexicon::with_layer_exempt`), made here, so a pack is fixed for the engine's life;
    /// the shell switches by building a new engine. Mask 0 / `None`: same as `new`.
    /// An unknown bit is `LoadFailed`.
    pub fn new_with_packs(data_dir: &Path, layout: Layout, packs: Option<(&Path, u32)>) -> Result<Engine, EngineError> {
        Engine::new_with_mode(data_dir, layout, packs, AssetMode::MemoryFirst)
    }

    /// `new_with_packs` with an explicit load mode, kept on the engine for its life (`AssetMode`).
    pub fn new_with_mode(data_dir: &Path, layout: Layout, packs: Option<(&Path, u32)>, mode: AssetMode) -> Result<Engine, EngineError> {
        Engine::build(data_dir, layout, packs, None, mode)
    }

    /// The load mode this engine was built with.
    pub fn asset_mode(&self) -> AssetMode {
        self.asset_mode
    }

    /// `new_with_packs`; with `shared`, the digit table and the English follower table are the loaded ones, not read again.
    fn build(data_dir: &Path, layout: Layout, packs: Option<(&Path, u32)>, shared: Option<&Shared>, mode: AssetMode) -> Result<Engine, EngineError> {
        #[cfg(feature = "phase-timing")]
        crate::phase::lap_reset();
        if packs.is_some_and(|(_, m)| m & !PACK_ALL != 0) {
            return Err(EngineError::LoadFailed);
        }
        let packs = packs.filter(|&(_, m)| m != 0);
        // The packs' text is never concatenated in memory: `load_lexicon_engine` streams enabled packs line by line into the layer.
        let (lex, refused) = load_lexicon_engine(shared.map(|s| &*s.lex_core), data_dir, packs, mode).map_err(|_| EngineError::LoadFailed)?;
        let mut e = Engine::with_lexicon(lex, layout);
        e.asset_mode = mode;
        e.packimg_error = refused;
        crate::lap!("with_lexicon");
        // Required like the other data files, and every row must name an entry of the lexicon (docs/spec/decoder.md §2.4); `load_lm` reads it again to resolve it against the capped lexicon.
        let demote = std::fs::read_to_string(data_dir.join("demote.tsv")).map_err(|_| EngineError::LoadFailed)?;
        if !Demote::parse(&demote).is_some_and(|d| d.check(&e.lex)) {
            return Err(EngineError::LoadFailed);
        }
        crate::lap!("demote_check");
        e.data_dir = Some(data_dir.to_path_buf());
        // Optional (docs/spec/decoder.md §4.8): absent leaves the feature off; a file that is there and breaks a rule is a load failure (a
        // mistyped row must not quietly boost nothing). Read here only: `load_lm` gives the capped lexicon this table.
        // The pack tables (`<pack>-boost.tsv`) of this engine's packs are merged in, read at every build (`Shared` keeps `word-boost.tsv`'s table alone).
        // The precompiled checks and reading table (docs/spec/load-derived-binary.md §5): an engine built from shared parts has its source's and opens no file.
        // A refused file gives this engine nothing: the boost tables are checked from the text here, and every `load_lm` fails.
        match shared {
            Some(s) => e.derived = s.derived.clone(),
            None => match load_load_derived(&e.lex, data_dir) {
                Ok(d) => e.derived = d,
                Err(kind) => e.derived_error = Some(kind),
            },
        }
        crate::lap!("load_derived");
        let tables = word_boost_tables(data_dir, packs, true, shared.and_then(|s| s.word_boost.as_ref()), e.derived.as_deref()).map_err(|_| EngineError::LoadFailed)?;
        e.word_boost_source = boost_source(&tables);
        (e.word_boost_file, e.word_boost) = merge_word_boosts(&tables);
        crate::lap!("word_boost");
        // Optional (docs/spec/keys-and-composition.md §4.1.2): a missing, oversized or unusable file leaves the symbol menu of key scheme 2 empty and says nothing.
        e.sym_menu = SymbolMenu::load(&data_dir.join("chewing-symbols.dat")).map(Arc::new);
        // Optional (docs/spec/english-mixed.md §7.2, §7.8): a missing or malformed table leaves the digit feature off and says nothing.
        // With the always-on lexicon mapped the table is the lexicon file's (`load_digit_table`).
        e.digit_table = match shared {
            Some(s) => s.digit_table.clone(),
            None => load_digit_table(&e.lex, data_dir),
        };
        // Optional (docs/spec/english-mixed.md §16.5, `CORE-HEAP-SLIM-1` §1.1): if `english-auto.sjea` exists (or is forced), it must validate
        // and match `english.tsv` (fail-closed `LoadFailed`); only when absent (`NotFound`) fall back to `english.tsv`.
        e.auto_table = match shared {
            Some(s) => s.auto_table.clone(),
            None => load_auto_table_mode(data_dir, mode)?,
        };
        // Optional (docs/spec/english-mixed.md §5.7): a missing table, or one with a row that breaks a rule, loads nothing and says nothing.
        if let Ok(t) = std::fs::read_to_string(data_dir.join("mixed-words.tsv")) {
            e.set_mixed_words(&t);
        }
        // Optional (docs/spec/english-mixed.md §8): absent leaves the feature off; a file that is there and does not parse is a load failure (a shipping error
        // must not switch the feature off unseen).
        if let Some(s) = shared {
            e.en_table = s.en_table.clone();
            return Ok(e);
        }
        match std::fs::read_to_string(data_dir.join("english-next.tsv")) {
            Ok(t) => e.en_table = Some(Arc::new(EnglishTable::parse(&t).map_err(|_| EngineError::LoadFailed)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(EngineError::LoadFailed), // there but unreadable (not UTF-8, permissions)
        }
        Ok(e)
    }

    /// Where this engine's always-on lexicon came from (docs/spec/lexicon-binary.md §5): `mmap` (a mapped `lexicon-core.sjlx`) or `text`. The
    /// evaluation CLI, the replay and `pack_switch_bench` print it as `lexicon: source=…`; the C ABI does not carry it.
    pub fn lexicon_source(&self) -> &'static str {
        self.lex.core_source()
    }

    /// Where the core part of this engine's prediction index came from (docs/spec/prediction-index-binary.md §5): `mmap` (read on demand
    /// from file-backed `predidx-core.sjpi` via `BlockFile` + `BlockCache`; `"mmap"` label preserved for CLI/eval/test compatibility) or
    /// `text` (built by `load_lm`; also before any `load_lm`). An engine built from shared parts reports its source's.
    /// The evaluation CLI, the replay and `pack_switch_bench` print it as `predidx: source=…`; the C ABI does not carry it.
    pub fn predidx_source(&self) -> &'static str {
        self.lm.as_ref().map_or("text", |st| st.capped.core().index_source())
    }

    /// Where the capped scores of this engine's always-on lexicon came from (docs/spec/prediction-index-binary.md §5): `mmap` (read on demand
    /// from file-backed `predidx-core.sjpi` via `BlockFile` + `BlockCache`; overlay-add.tsv and names-add.tsv were not read to cap it) or
    /// `text` (capped by `load_lm` from those two files; also before any `load_lm`). An engine built from shared parts reports its source's. The replay, the evaluation CLI's
    /// `--pred-row-dump` and `pack_switch_bench` print it as `capped: source=…`; the C ABI does not carry it.
    pub fn capped_source(&self) -> &'static str {
        self.lm.as_ref().map_or("text", |st| st.capped.core().source())
    }

    /// The lexicon this engine decodes with, its packs' layer on it.
    pub(crate) fn lexicon(&self) -> &Arc<Lexicon> {
        &self.lex
    }

    /// Where this engine's reading table came from (docs/spec/load-derived-binary.md §5): `file` (`load-derived.sjld`) or `text` (worked out by `load_lm`);
    /// `none` before any `load_lm`. A table shared with the source engine keeps its own. The tools print it as `reading: source=…`; the C ABI does not
    /// carry it.
    pub fn reading_source(&self) -> &'static str {
        self.lm.as_ref().and_then(|st| st.capped.reading_table()).map_or("none", |rd| rd.source())
    }

    /// Where the checks of this engine's word-boost tables came from: `file` (every table is one `load-derived.sjld` has), `text`, `mixed`, or `none` without
    /// a table. The tools print it as `word-boost: source=…`.
    pub fn word_boost_source(&self) -> &'static str {
        self.word_boost_source
    }

    /// Why `load-derived.sjld` was refused when this engine was built; every `load_lm` of it then fails. For the tools' messages, like `predidx_error`.
    pub fn load_derived_error(&self) -> Option<LoadDerivedError> {
        self.derived_error
    }

    /// How many entries of one-syllable readings have their reading term and model id ready (docs/spec/decoder.md §5); 0 before any `load_lm`, and when the system had no memory for them. The replay
    /// prints it as `one-syllable: entries=…`; the C ABI does not carry it.
    pub fn one_syllable_entries(&self) -> usize {
        self.lm.as_ref().and_then(|st| st.capped.one_syllable()).map_or(0, |t| t.len())
    }

    /// The model and the capped lexicon this engine decodes with.
    #[cfg(test)]
    pub(crate) fn model_parts(&self) -> (Arc<Lm>, Arc<CappedLexicon>) {
        let st = self.lm.as_ref().expect("a model");
        (st.lm.clone(), st.capped.clone())
    }

    /// From here on this engine works out the terms and ids of one-syllable entries at each use, as a lexicon without the table does.
    #[cfg(test)]
    pub(crate) fn forget_one_syllable(&mut self) {
        let st = self.lm.as_mut().expect("a model");
        Arc::get_mut(&mut st.capped).expect("no one else holds the lexicon").forget_one_syllable();
    }

    /// How each of the eight files read through `BlockFile` is backed now (SPEEDFIRST-FULLMAP §2.2): `Some(true)` a whole-file mapping,
    /// `Some(false)` read through `BlockCache`, `None` not loaded. The colloquial table's model is `colloquial.sjlm`.
    #[cfg(test)]
    pub(crate) fn file_backings(&self) -> Vec<(&'static str, Option<bool>)> {
        let mut v = self.lm.as_ref().map(|st| st.lm.file_backings()).unwrap_or_default();
        v.push(("predidx-core.sjpi", self.lm.as_ref().and_then(|st| st.capped.core().image_whole_mapped())));
        v.push(("colloquial.sjlm", self.colloquial.as_ref().and_then(|c| c.table().lm().file_backings()[0].1)));
        v
    }

    /// Where this engine's digit table came from (docs/spec/lexicon-binary.md §5): `mmap` (read in place from a mapped `lexicon-core.sjlx`),
    /// `text` (built from `digits.tsv`, also a table a test or a tool set) or `none` (no table: the digit feature is off). The evaluation
    /// CLI, the replay and `pack_switch_bench` print it as `digits: source=…`; the C ABI does not carry it.
    pub fn digits_source(&self) -> &'static str {
        self.digit_table.as_ref().map_or("none", |t| t.source())
    }

    /// Where this engine's `AutoTable` came from: `"mmap"` (`english-auto.sjea`), `"text"` (`english.tsv`), or `"none"`.
    pub fn english_auto_source(&self) -> &'static str {
        self.auto_table.as_ref().map_or("none", |t| t.source())
    }

    /// Why the last `load_lm` (or the build from shared parts) refused `predidx-core.sjpi`; `None` when it did not fail for that. `load_lm`
    /// itself answers `LoadFailed` as for every other file; this is for the tools' messages.
    pub fn predidx_error(&self) -> Option<crate::predidx::PredidxError> {
        self.predidx_error
    }

    /// Where the layer of this engine's packs is (docs/spec/pack-layer-binary.md §5): `mmap` (all of it read on demand from `packs-default.sjpk`), `mixed`
    /// (the lexicon's layer is, what the model decides was built by `load_lm`; also before any `load_lm`) or `text` (built from the packs' files,
    /// or no packs). The evaluation CLI, the replay and `pack_switch_bench` print it as `packimg: source=…`; the C ABI does not carry it.
    pub fn packimg_source(&self) -> &'static str {
        match (self.lex.pack_image(), &self.lm) {
            (None, _) => "text",
            (Some(_), Some(st)) if st.capped.layer_is_mapped() => "mmap",
            (Some(_), _) => "mixed",
        }
    }

    /// Why `packimg_source` is not `mmap` for an engine with the default packs: the kind of the refusal, `LexiconNotMapped` with a
    /// lexicon made from text, whether there is a file or not, else `Missing` when there is none. `None` with
    /// other packs, which never look for one. The load itself does not fail for it but for `Changed`.
    pub fn packimg_error(&self) -> Option<crate::packimg::PackImgError> {
        self.packimg_error
    }

    /// Where the word offsets and back-off weights of this engine's n-gram model are (docs/spec/models.md §2.4): `mmap` (read on demand from
    /// file-backed `.sjli` via `BlockFile` + `BlockCache`; `"mmap"` label preserved for CLI/eval/test compatibility) or `text` (built on the
    /// heap by `load_lm`; also before any `load_lm`). An engine built from shared parts
    /// reports its source's. The evaluation CLI's `--pred-row-dump`, the replay and `pack_switch_bench` print it as `lmidx: source=…`; the
    /// C ABI does not carry it.
    pub fn lmidx_source(&self) -> &'static str {
        self.lm.as_ref().map_or("text", |st| st.lm.index_source())
    }

    /// Why the last `load_lm` refused the model's index file (`.sjli`); `None` when it did not fail for that. For the tools' messages, like `predidx_error`.
    pub fn lmidx_error(&self) -> Option<crate::lmidx::LmIdxError> {
        self.lmidx_error
    }

    /// The parts of this engine a new engine can reuse (docs/spec/c-abi.md §5.4): only `Arc`s are copied, nothing is read. `None` without a data
    /// folder or an n-gram model (nothing to share). Owns no user input (no left context, composition, learner or candidates).
    pub fn share(&self) -> Option<Shared> {
        let (dir, st) = (self.data_dir.clone()?, self.lm.as_ref()?);
        Some(Shared {
            data_dir: dir,
            asset_mode: self.asset_mode,
            lex_core: Arc::new(self.lex.core_view()),
            capped_core: st.capped.core().clone(),
            lm: st.lm.clone(),
            tinylm: self.tinylm.clone(),
            colloquial: self.colloquial.as_ref().map(|c| c.table().clone()),
            reading: st.capped.reading_table().cloned(),
            src_reading_is_core: self.lex.reading_table_is_the_cores(),
            digit_table: self.digit_table.clone(),
            en_table: self.en_table.clone(),
            auto_table: self.auto_table.clone(),
            word_boost: self.word_boost_file.clone(),
            derived: self.derived.clone(),
        })
    }

    /// `new_with_packs` followed by `load_lm`, `load_tinylm` and `load_colloquial`, with the parts of `shared` in place of what those read
    /// (docs/spec/c-abi.md §5.4). All or nothing: any step failing is `LoadFailed` and no engine is returned. The files the engine builds from
    /// (lexicon and pack rows, `demote.tsv`, `variant-order.tsv`, `rerank-protect.tsv`, `std-exempt.tsv`, `mixed-words.tsv`) are read as
    /// `new_with_packs` and `load_lm` read them. The output equals that of the engine built from the files.
    pub fn new_shared(shared: &Shared, layout: Layout, packs: Option<(&Path, u32)>) -> Result<Engine, EngineError> {
        let mut e = Engine::build(&shared.data_dir, layout, packs, Some(shared), shared.asset_mode)?;
        e.install_lm(shared.lm.clone(), Some(shared))?;
        e.set_tinylm(shared.tinylm.clone());
        if let Some(t) = &shared.colloquial {
            e.data_dir.as_ref().ok_or(EngineError::LoadFailed)?;
            e.colloquial = Some(Arc::new(e.colloquial_on(t.clone())));
        }
        Ok(e)
    }

    /// The identity of each part that `share` hands over, as addresses (0 for none): tests compare them with the source engine's to see what was
    /// shared and what was built again.
    pub fn part_ptrs(&self) -> PartPtrs {
        let addr = |p: Option<*const ()>| p.map_or(0, |p| p as usize);
        PartPtrs {
            lm: addr(self.lm.as_ref().map(|s| Arc::as_ptr(&s.lm).cast())),
            tinylm: addr(self.tinylm.as_ref().map(|t| Arc::as_ptr(t).cast())),
            colloquial: addr(self.colloquial.as_ref().map(|c| Arc::as_ptr(c.table()).cast())),
            reading: addr(self.lm.as_ref().and_then(|s| s.capped.reading_table()).map(|r| Arc::as_ptr(r).cast())),
            digit_table: addr(self.digit_table.as_ref().map(|t| Arc::as_ptr(t).cast())),
            en_table: addr(self.en_table.as_ref().map(|t| Arc::as_ptr(t).cast())),
        }
    }

    /// Share an already-loaded lexicon (tests load the 131 MB file once).
    pub fn with_lexicon(lex: Arc<Lexicon>, layout: Layout) -> Engine {
        Engine {
            lex,
            asset_mode: AssetMode::MemoryFirst,
            data_dir: None,
            predidx_error: None,
            packimg_error: None,
            lmidx_error: None,
            lm: None,
            profile: Profile::Chat,
            demote: true,
            path: Vec::new(),
            unigram_spans: Vec::new(),
            punct: default_punct(),
            punct_custom: false,
            layout,
            syls: Vec::new(),
            cursor: 0,
            pend: [None; 3],
            pend_tone: None,
            backtick_leader: false,
            punct_popup: None,
            pend_prev: Vec::new(),
            fixed: Vec::new(),
            as_typed: Vec::new(),
            display: String::new(),
            cands: None,
            pred: Vec::new(),
            pred_sel: None,
            predict_on: true,
            cand_vertical: false,
            candidate_forward: false,
            ctrl_punct: 0,
            shift_punct: 0,
            backtick_key: 0,
            shift_letter: 0,
            letter_select: false,
            space_behavior: 0,
            space_hold: false,
            space_english: false,
            key_scheme: 0,
            vertical_expand: false,
            full_width_keys: true,
            punct_layout: 0,
            sym_menu: None,
            symbol_menu_override: None,
            full_width: false,
            half_punct_mask: 0,
            up_run: None,
            marking_on: false,
            mark: None,
            abbr: false,
            cand_len_cap: false,
            scan_gate: true,
            pred_dirty: false,
            pred_chain: false,
            pred_async: false,
            pred_model: false,
            pred_gen: next_generation(),
            pred_live: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            pred_owed: false,
            pred_job: None,
            pred_catch_ups: 0,
            #[cfg(feature = "pred-probe")]
            pred_probe: Default::default(),
            left: String::new(),
            left_full: String::new(),
            left_cut: false,
            recur: RecurGrams::default(),
            recur_on: true,
            pool_recur_on: true,
            left_fresh: false,
            learning: false,
            learning_read: true,
            paused: false,
            newword: true,
            subspans: crate::learn::NEWWORD_SUBSPANS,
            eps_global: crate::lm::LEARN_EPS_GLOBAL,
            eps_sinit: 1.0,
            sinit: SinitStats::default(),
            learner: Learner::default(),
            store: None,
            user: None,
            user_score: crate::user_words::SCORE,
            barred: Vec::new(),
            write_failed: false,
            must_rewrite: false,
            faded: 0,
            keep_owed: false,
            forgotten: Vec::new(),
            clear_owed: false,
            last_full: None,
            appended: 0,
            today: None,
            learn_panic: false,
            forget_panic: false,
            tinylm: None,
            rerank_on: false,
            colloquial: None,
            reading_decode: true,
            word_boost: None,
            word_boost_file: None,
            word_boost_source: "none",
            derived: None,
            derived_error: None,
            word_boost_on: true,
            word_boost_value: crate::lm::WORD_BOOST,
            rerank_level: RerankLevel::Standard,
            learn_guard: true,
            guard_skips: 0,
            fuzzy_skips: 0,
            generation: next_generation(),
            rerank_job: None,
            rerank_pool: None,
            english: false,
            english_raw_preedit: false,
            english_lower_first: false,
            english_official_case: true,
            english_keep_lower: KeepLowerSet::default(),
            shadow_key: [None; 3],
            typed: String::new(),
            split_keys: String::new(),
            english_overwrite: true,
            english_key_order: true,
            english_reversal_guard: true,
            ascii: false,
            commit_out: None,
            reverted: None,
            split: false,
            revert_point: None,
            last_short: None,
            ls_now: None,
            auto_on: true,
            auto_table: None,
            auto_params: AutoParams::default(),
            pend_dup: 0,
            pend_rev: false,
            pend_plain: false,
            last_auto: None,
            la_now: None,
            auto_point: None,
            auto_event: None,
            noop: false,
            eaten: false,
            depth: 0,
            fuzzy: 0,
            slips_held: false,
            tone3: true,
            run: String::new(),
            run_ascii: false,
            run_lower: None,
            run_rev: false,
            long_run_start: None,
            digit_table: None,
            mixed: None,
            mixed_bonus: crate::lm::MIXED_BONUS,
            en_index: None,
            en_complete: true,
            digit_cache: None,
            en_table: None,
            en_words: None,
            drun: None,
            last_digits: None,
            ld_now: None,
            d_shown: 0,
            d_emitted: 0,
            dtrace: None,
            late: None,
            late_in: None,
            reorder: (crate::digits::RHO, crate::digits::RHO_SYM),
            run_reorder: Some(crate::digits::RHO_RUN),
            reread: None,
            reread_in: None,
            digit_reorder_zhuyin_first: false,
            rho_comp: crate::digits::RHO_COMP,
            ltrace: None,
            forgot: Vec::new(),
            cap: None,
            free: Vec::new(),
            held: Vec::new(),
            decodes: 0,
            flypy: FlypyState::default(),
            shuangpin_scheme: crate::flypy::ShuangpinScheme::builtin_microsoft(),
            shuangpin_fkb: None,
            pattern_index: None,
            table_thread: None,
            pinyin: pinyin_mode::PinyinState::default(),
            zhuyin_caches: Vec::new(),
            lift_caches: Vec::new(),
            #[cfg(test)]
            lift_uncached: false,
            flypy_cache: TonelessDecodeCache::default(),
            recur_gen: 0,
            tray: None,
            scores_stale: false,
            #[cfg(test)]
            no_scores: false,
            #[cfg(test)]
            score_counts: Arc::default(),
        }
    }

    /// docs/spec/semantic-rerank.md §6.2: called wherever decoding changes (every `refresh`, `clear_all`, a new n-gram or small model,
    /// a new colloquial table, the rerank switch, the rerank level, the profile, the demotion table, learning open / clear, `set_learn_guard`): a job made
    /// before is stale from now on, and its `guard_skips` count goes with it.
    /// `set_learning` is not among them: the flag only decides whether picks are recorded (`pre`), never how the composition
    /// decodes (decoding reads the learner whenever it is non-empty).
    /// Keys that do not re-decode (cursor moves, unfinished symbols, entering the prediction row, pass-through) keep it.
    /// A setting that changes how the composition decodes, what the keys do or what the candidate window lists was set (docs/spec/english-mixed.md §6):
    /// the short-word mark goes. Every such setter calls this; the ones that do NOT, on purpose, are: `set_learning` and
    /// `set_left_context` (the shell calls `set_learning` before every key and `set_left_context` before a key that may start a composition, so they
    /// would clear the mark of the key before), `set_full_width` with the state it already has (the Linux engine calls it before every key too), `set_punctuation`,
    /// `set_newword`, `set_newword_subspans`, `set_scan_gate`, `set_eps_global`, `set_today` and `set_english_next` (they change a table or
    /// a learning knob, not the composition or the short word's items), and the `load_*` functions and `learning_open`/`learning_clear`
    /// (they run when the engine is built, before the first key, and do not recompute the composition). Not `invalidate()` itself:
    /// `refresh()` calls that inside a key.
    fn setting_changed(&mut self) {
        self.mark = None;
        self.split_keys.clear();
        self.last_short = None;
        self.last_auto = None;
    }

    fn invalidate(&mut self) {
        self.scores_stale = true;
        self.generation = next_generation();
        self.rerank_job = None;
        self.guard_skips = 0;
        self.fuzzy_skips = 0;
        self.sinit = SinitStats::default();
    }

    // ---- S7c-2a rerank (docs/spec/semantic-rerank.md §6) ----

    /// docs/spec/semantic-rerank.md §7: the small model at `path` for this engine's n-gram model. Fails (the previous model, or none, stays) when
    /// the file cannot be read or is malformed, when no n-gram model is loaded, when the `.sjtl` was tuned with another n-gram
    /// model, or when its recorded Kneser-Ney side file hash is not the loaded side file's (none for a file tuned without KN;
    /// docs/spec/models.md §3.5, §8.1). A pairing check, not an integrity check of the `.sjtl`. Leaves the rerank switch and the display as
    /// they are.
    pub fn load_tinylm(&mut self, path: &Path) -> Result<(), EngineError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `set_tinylm` clears `left_full`, which the row reads; an owed row is computed first
        self.invalidate();
        let st = self.lm.as_ref().ok_or(EngineError::LoadFailed)?;
        // The engine's load mode (docs/spec/c-abi.md §5.6): streamed (memory first) or kept mapped (speed first); the same checks and scores.
        let model = TinyLm::load_paired_mode(path, &st.lm, self.asset_mode).map_err(|_| EngineError::LoadFailed)?;
        self.set_tinylm(Some(Arc::new(model)));
        Ok(())
    }

    /// Every change of the small model: `left_full` was cut for the model loaded at `set_left_context` (its L, or the English word without
    /// one), so it goes with it; the next composition start sets it again (docs/spec/semantic-rerank.md §5.2). `left` and the recurrence set do not
    /// depend on the model and stay. The kept scores are the old model's: they go first. The old model may live on in other engines: the row's kept prefix
    /// goes too (docs/spec/privacy.md §5.2).
    fn set_tinylm(&mut self, model: Option<Arc<TinyLm>>) {
        self.forget_scores();
        if let Some(old) = &self.tinylm {
            old.forget_pred_prefix();
        }
        self.tinylm = model;
        wipe(&mut self.left_full);
        self.left_cut = false;
    }

    /// The colloquial table at `path` (docs/spec/semantic-rerank.md §4), with the word sets of its k term read off the engine's lexicon
    /// (built from `bopomola-data.txt`, `overlay-add.tsv` and the pack rows this engine was built with; no file is read again). Callable before or
    /// after `load_lm` / `load_tinylm`: the pairing is checked per job. Turns the SR-TW-M first-word estimate on (`Colloquial::unseen_start_unigram`).
    /// Fails (the previous table, or none, stays) when the engine has no data folder or the table file cannot be read or parsed. Drops the pending job.
    pub fn load_colloquial(&mut self, path: &Path) -> Result<(), EngineError> {
        self.invalidate();
        self.data_dir.as_ref().ok_or(EngineError::LoadFailed)?;
        let table = Arc::new(ColloquialTable::load_mode(path, self.asset_mode).map_err(|_| EngineError::LoadFailed)?);
        self.colloquial = Some(Arc::new(self.colloquial_on(table)));
        Ok(())
    }

    /// The colloquial term on a loaded table: the word sets of k read off this engine's lexicon, which holds the pack rows it was built with
    /// (`load_colloquial`, `new_shared`).
    fn colloquial_on(&self, table: Arc<ColloquialTable>) -> Colloquial {
        let mut co = Colloquial::with_table_lexicon(table, self.lex.clone());
        // The shipping setting (docs/spec/semantic-rerank.md §4.4): a first word the table has no `<s>` bigram for is scored by the unigram estimate.
        co.set_unseen_start_unigram(true);
        co
    }

    /// The loaded colloquial table, if any (tests).
    pub fn colloquial(&self) -> Option<&Colloquial> {
        self.colloquial.as_deref()
    }

    /// Whether rerank jobs are made (default off, S7c-2c); recomputes the composition and returns the snapshot like `set_demote`,
    /// so turning it off shows the n-gram result at once. On a decode failure the engine resets itself.
    pub fn set_rerank(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.invalidate();
        self.rerank_on = on;
        self.clear_pred();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// Evaluation only (docs/spec/evaluation.md §4.3, `--learn-guard`): turns the learning guard off so stretches with a learned
    /// boost still go to the small model. The next decode uses it; the pending job is dropped like any decoding change.
    pub fn set_learn_guard(&mut self, on: bool) {
        self.setting_changed();
        self.invalidate();
        self.learn_guard = on;
    }

    /// Evaluation only (`shanjie-replay --no-reading-decode`): with `false` the n-gram decoder does not add the reading term
    /// (docs/spec/decoder.md §5), the arithmetic of a lexicon without it. It reaches the model already loaded and the next
    /// `load_lm`; the pending job is dropped like any decoding change.
    pub fn set_reading_decode(&mut self, on: bool) {
        self.setting_changed();
        self.invalidate();
        self.reading_decode = on;
        if let Some(st) = &self.lm {
            st.capped.set_reading_active(on);
        }
    }

    /// Evaluation only (`shanjie-replay --no-word-boost`, `--word-boost V`; not in shanjie.h): with `on` false the decoder does not add the
    /// word boost (docs/spec/decoder.md §4.8), the arithmetic of an engine whose data directory has no `word-boost.tsv`; `value` replaces
    /// `lm::WORD_BOOST` for one use of a row. It reaches the model already loaded and the next `load_lm`; the pending job is dropped like
    /// any decoding change.
    pub fn set_word_boost(&mut self, on: bool, value: f64) {
        self.setting_changed();
        self.invalidate();
        (self.word_boost_on, self.word_boost_value) = (on, value);
        if let Some(st) = &self.lm {
            st.capped.set_word_boost(on, value);
        }
    }

    /// The summary tag of the word-boost table the decoder uses now (`+wb:<sha8>`, `:b<V>` after it off the default value; empty without a
    /// model, without a table or with it switched off): what `shanjie-replay` prints.
    pub fn word_boost_tag(&self) -> String {
        self.lm.as_ref().and_then(|st| st.capped.word_boost_tag()).unwrap_or_default()
    }

    /// Whether the engine had a word-boost table (`word-boost.tsv` or a pack's) when it was built (tests, `shanjie-replay`).
    pub fn word_boost_loaded(&self) -> bool {
        self.word_boost.is_some()
    }

    /// Evaluation only (`shanjie-replay --no-recur`): with `false` the decoder does not get the context recurrence set (docs/spec/decoder.md §4.6), the arithmetic without the term; the set itself is kept and cleared as before. The pending job is dropped like any decoding change.
    pub fn set_recur(&mut self, on: bool) {
        self.setting_changed();
        self.invalidate();
        self.recur_on = on;
    }

    /// Evaluation only (`shanjie-replay --no-pool-recur`): with `false` the rerank jobs do not get the context recurrence weight on the pool
    /// (docs/spec/semantic-rerank.md §3.1.1), the jobs of the engine before it; the decoder's term (`set_recur`) is unchanged. Not in shanjie.h. The pending
    /// job is dropped like any decoding change.
    pub fn set_pool_recur(&mut self, on: bool) {
        self.setting_changed();
        self.invalidate();
        self.pool_recur_on = on;
    }

    /// The summary tag of the reading table the decoder uses now (`+rd+rx:<sha8>+rm+rn`; empty without a model or with `set_reading_decode(false)`): what
    /// `shanjie-replay` prints, so the tag names the table the engine really loaded.
    pub fn reading_tag(&self) -> String {
        self.lm.as_ref().and_then(|st| st.capped.reading_tag()).unwrap_or_default()
    }

    /// How many stretches the learning guard kept out of the current job: stretches that would have gone to the small model
    /// (rerank on, model loaded, demotion table on, two candidates or more). Counted by each decode; 0 after any change that
    /// drops the job (a commit, Esc, a setting) until the next decode, and 0 with the guard off.
    pub fn guard_skips(&self) -> usize {
        self.guard_skips
    }

    /// How many stretches the fuzzy-sound rule kept out of the current job (docs/spec/decoder.md §6.5): stretches that would have
    /// gone to the small model whose n-gram first path has a fuzzy word (a rescue is shown as the n-gram has it). Counted and reset like
    /// `guard_skips`; always 0 without a fuzzy-sound bit.
    pub fn fuzzy_skips(&self) -> usize {
        self.fuzzy_skips
    }

    /// Rerank strength (docs/spec/semantic-rerank.md §7): which of the model's (alpha, tau, delta) the jobs use. Remembered without a
    /// model and kept by `load_tinylm` / `load_lm`; with a version 1 or 2 file every level uses the standard triple. Recomputes the
    /// composition and returns the snapshot like `set_profile`; on a decode failure the engine resets itself.
    pub fn set_rerank_level(&mut self, level: RerankLevel) -> Result<Output, EngineError> {
        self.setting_changed();
        self.invalidate();
        self.rerank_level = level;
        self.clear_pred();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// The levels the loaded small model offers, as `shanjie_engine_rerank_levels` reports them (bit0 conservative, bit1 standard,
    /// bit2 aggressive): 0 without a model, 2 for a version 1 or 2 file, 7 for a version 3 or 4 file (whatever its values or the profile).
    pub fn rerank_levels(&self) -> u32 {
        match &self.tinylm {
            None => 0,
            Some(m) if m.has_levels() => 7,
            Some(_) => 2,
        }
    }

    /// The longest word a candidate window can list (the bound `window_list` uses). Read-only; the replay tool stops its scan there.
    pub fn max_window_len(&self) -> usize {
        self.lex.max_len.max(NEWWORD_MAX).max(self.read_user().map_or(0, |u| u.words.max_len()))
    }

    /// The job of the last change, if it has one (none without a model, with rerank or demotion off, or with nothing to rerank).
    pub fn take_rerank_job(&mut self) -> Option<RerankJob> {
        self.rerank_job.take()
    }

    /// docs/spec/semantic-rerank.md §2.4: the row-split pool of the jobs made from now on (`None`: one thread). A job already made keeps
    /// the value it was made with. Changes no decoding and no output.
    pub fn set_rerank_pool(&mut self, pool: Option<&'static crate::tinylm::rowpool::Pool>) {
        self.rerank_pool = pool;
    }

    /// The row-split pool of the jobs (`set_rerank_pool`).
    pub fn rerank_pool(&self) -> Option<&'static crate::tinylm::rowpool::Pool> {
        self.rerank_pool
    }

    /// docs/spec/semantic-rerank.md §6.4: puts the chosen paths into the composition and returns the new output. `None` (nothing changes) when the
    /// result is stale (another decode since the job, docs/spec/semantic-rerank.md §6.2), `path` no longer holds the words the job was
    /// made from at every stretch (e.g. the same job's other result was applied), the candidate window is open, the
    /// prediction row is entered, or every stretch kept its first path. Syllables, cursor, fixed words and the candidate window
    /// are not touched; the prediction row is recomputed only when one is showing (a row the key rules cleared stays cleared).
    pub fn apply_rerank(&mut self, r: RerankResult) -> Result<Option<Output>, EngineError> {
        let cands_ok = self.punct_popup.is_none()
            && match self.layout {
                Layout::Flypy => self.flypy.en_run.is_empty() && self.cands.as_ref().is_none_or(|c| c.sel == 0 && c.first == 0 && !c.expanded),
                Layout::Pinyin => self.pinyin.sel == 0 && !self.pinyin.cand_expanded && self.pinyin.has_cands(),
                _ => self.cands.is_none(),
            };
        if r.generation != self.generation || !cands_ok || self.pred_sel.is_some() {
            return Ok(None);
        }
        let holds = |c: &Choice| {
            self.path.get(c.at..c.at + c.expect.len()).is_some_and(|ws| ws.iter().map(|w| &w.word).eq(c.expect.iter()))
        };
        if !r.choices.iter().all(holds) {
            return Ok(None);
        }
        let changes: Vec<Choice> = r.choices.into_iter().filter(|c| c.pick != 0).collect();
        if changes.is_empty() {
            return Ok(None);
        }
        let flypy_pick = self.flypy.rerank_readings.get(changes[0].pick).cloned();
        let pinyin_pick = if self.layout == Layout::Pinyin {
            if self.pinyin.rerank_pool_idx.is_empty() {
                changes[0].pick
            } else {
                match self.pinyin.rerank_pool_idx.get(changes[0].pick) {
                    Some(&idx) => idx,
                    None => return Ok(None),
                }
            }
        } else {
            changes[0].pick
        };
        // docs/spec/prediction.md §12.4: a row still owed is computed from the path as it is now, before the path changes, so the test below (is there a
        // row to recompute) answers as it does without `set_pred_async`.
        self.catch_up_pred();
        // Renew generation once a change is committed so re-applying the same job (even if re-run via C ABI) is always SHANJIE_NO_CHANGE.
        self.generation = next_generation();
        // Right to left, so the earlier ranges still point at their words.
        for c in changes.into_iter().rev() {
            self.path.splice(c.at..c.at + c.expect.len(), c.words.into_iter().map(|(word, lp, delta, syllables, sinit, mixed)| PathWord { word, lp, sinit, is_punct: false, delta, syllables, mixed }));
        }
        if self.layout == Layout::Flypy {
            self.flypy_restore_last_en_own();
            let decoded_text: String = self.path.iter().map(|p| p.word.as_str()).collect();
            self.flypy.decoded = match flypy_pick {
                Some(words_with_r) => words_with_r
                    .into_iter()
                    .map(|(word, span_len, reading, is_mixed)| FlypyDecodedWord { word, span_len, reading, is_mixed })
                    .collect(),
                None => self
                    .path
                    .iter()
                    .map(|p| FlypyDecodedWord { word: p.word.clone(), span_len: p.syllables, reading: Vec::new(), is_mixed: p.mixed })
                    .collect(),
            };
            self.flypy_sync_mixed_casing();
            self.flypy.preedit_unconfirmed = format!("{decoded_text}{}", self.flypy.trailing_raw);
            let view = self.cands.as_ref().map_or(
                FlypyCandView {
                    vertical: self.cand_vertical,
                    ms: self.key_scheme == 1,
                    win_expand: self.vertical_expand,
                },
                |c| FlypyCandView { vertical: c.vertical, ms: c.ms, win_expand: c.win_expand },
            );
            let segs = crate::flypy::segment_with(&self.shuangpin_scheme, &self.flypy.raw_buf);
            let total_span: usize = self.flypy.decoded.iter().map(|w| w.span_len).sum();
            let decoded_n = total_span.min(crate::flypy::valid_prefix_len(&segs));
            let promo = self.rebuild_flypy_cands(&segs, decoded_n, &decoded_text, None, view);
            if let Some((word, new_consumed)) = self.flypy_apply_cand_promo(promo, segs.len()) {
                if new_consumed == 0 {
                    self.flypy.preedit_unconfirmed = self.flypy.raw_buf.clone();
                } else {
                    self.flypy.trailing_raw.clear();
                    self.flypy.preedit_unconfirmed = word;
                }
            }
            return self.handled().map(Some);
        }
        if self.layout == Layout::Pinyin {
            self.pinyin.rerank_pool_idx.clear();
            if pinyin_pick < self.pinyin.rerank_pool.len() {
                self.pinyin.rerank_pool[..=pinyin_pick].rotate_right(1);
                self.pinyin.rebuild_cands();
            }
            return self.handled().map(Some);
        }
        // `refresh_lm` builds the display from exactly the strings of `path`.
        self.display = self.path.iter().map(|p| p.word.as_str()).collect();
        self.mixed_sync(); // docs/spec/english-mixed.md §4.4: the token's writing follows the path the rerank chose
        if !self.pred.is_empty() {
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("rerank_apply");
            self.refresh_pred();
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
        }
        self.handled().map(Some)
    }

    // ---- docs/spec/prediction.md §12: the prediction row off the key path ----

    /// Whether `key`, `pick` and `apply_rerank` leave the prediction row to `take_pred_job`, `PredJob::run` and `apply_pred_job` (default off: the row is
    /// computed inside the call, as it always was). It changes nothing the row has now: a row that is owed stays owed and a job already made stays valid.
    pub fn set_pred_async(&mut self, on: bool) {
        self.pred_async = on;
    }

    /// docs/spec/prediction.md §3.3 step 8: whether a row planned for another thread (`set_pred_async`) may be ordered by the small model (default off:
    /// the row is step 7's, as it always was). A shell turns it on only where it measured the job (the macOS shell). It changes nothing the row has
    /// now: it is read when a row is planned.
    pub fn set_pred_model(&mut self, on: bool) {
        self.pred_model = on;
    }

    /// The job of the last plan, once. `None` when the last row needed none (it is empty, an English run's, or was computed inside the call) or the job was taken.
    pub fn take_pred_job(&mut self) -> Option<PredJob> {
        self.pred_job.take()
    }

    /// docs/spec/prediction.md §12.3: whether the row is owed: planned, and neither applied, computed by a key or setting that needed it, nor cleared since.
    /// While it is, the output carries an empty row. Reads only.
    pub fn pred_pending(&self) -> bool {
        self.pred_owed
    }

    /// How many times a key, a pick or a setting computed an owed row itself (docs/spec/prediction.md §12.4). Reads only.
    pub fn pred_catch_ups(&self) -> u64 {
        self.pred_catch_ups
    }

    /// docs/spec/prediction.md §12.3: puts the row `r` computed into the engine and returns the snapshot with it. `None` (nothing changes) when the row is no
    /// longer owed for this plan: something it reads changed, a key or setting computed or cleared it, or this result was applied already.
    pub fn apply_pred_job(&mut self, r: PredResult) -> Result<Option<Output>, EngineError> {
        if r.generation != self.pred_gen || !self.pred_owed {
            return Ok(None);
        }
        self.pred_owed = false;
        self.pred_job = None;
        self.pred_gen = next_generation();
        self.pred_live.store(self.pred_gen, std::sync::atomic::Ordering::Relaxed);
        self.finish_pred(r);
        self.handled().map(Some)
    }

    // ---- S4 learning (docs/spec/learning.md §1) ----

    /// docs/spec/learning.md §2.1: keep only the last ≤ 2 consecutive Han characters of `text` (none: empty) for decoding, learning and the prediction row's
    /// key. docs/spec/semantic-rerank.md §5.2: `left_full` keeps only what the small model or the English table can use (see the field). The decoder also
    /// reads the recurrence set, the Han pairs of the last `lm::RECUR_CHARS` characters (`recur`), rebuilt here; the text itself is not kept.
    /// The C ABI passes "" for NULL and for text that is not UTF-8, so all three leave every one of them empty. A key that starts a composition on
    /// an empty one without this call first clears them (`key`).
    pub fn set_left_context(&mut self, text: &str) {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: changes `left` and `left_full`, which the row reads and keeps; an owed row is computed first
        // docs/spec/privacy.md §5.2: an emptied left text (a password field, a shell clearing it) takes the prediction row's cache with it.
        if text.is_empty() {
            if let Some(m) = &self.tinylm {
                m.forget_pred_prefix();
            }
        }
        let k = context_key(text);
        wipe(&mut self.left);
        wipe(&mut self.left_full);
        self.left = if k == crate::learn::SENTINEL { String::new() } else { k };
        (self.left_full, self.left_cut) = match self.tinylm.as_ref().and_then(|m| m.left_len()) {
            Some(l) => (last_chars(text, l), text.chars().nth(l).is_some()),
            None => (english_tail(text).map_or_else(String::new, |(_, kept)| kept), false),
        };
        self.recur = RecurGrams::from_text(text);
        self.recur_gen = self.recur_gen.wrapping_add(1);
        self.left_fresh = true;
        self.clear_decode_caches();
    }

    /// Test hook: how many pairs the recurrence set holds (the pairs themselves are never handed out).
    #[doc(hidden)]
    pub fn recur_pairs(&self) -> usize {
        self.recur.len()
    }

    /// Everything kept from the left text goes at once: `left`, `left_full`, `left_cut` and the recurrence set. The one place they are cleared
    /// together (`clear_all`, the rule 22 pass-throughs, a call that leaves the composition empty, a key on an empty composition without a fresh left
    /// text); `set_tinylm` clears only `left_full`.
    fn clear_left(&mut self) {
        wipe(&mut self.left);
        wipe(&mut self.left_full);
        // docs/spec/privacy.md §5.2: the prediction row's kept prefix (`TinyLm::forget_pred_prefix`) goes with the left text.
        if let Some(m) = &self.tinylm {
            m.forget_pred_prefix();
        }
        self.left_cut = false;
        self.recur = RecurGrams::default();
        self.recur_gen = self.recur_gen.wrapping_add(1);
        self.clear_decode_caches();
    }

    /// docs/spec/privacy.md §5.2, the end of a call that sent text (`sent`) or left the composition empty: nothing kept across keys belongs to an open
    /// composition any more. The prediction row's epoch moves on whatever is kept now, because a job that is waiting or running puts its rows back
    /// later. Runs before `refresh_pred` plans the next row, which then belongs to the new epoch. A call that sent nothing and leaves the composition
    /// open changes nothing here, so the next key can reuse the rows.
    ///
    /// An empty composition takes the left text with it, as the next key would (`key_timed`), but not one the shell has just set for the next key
    /// (`left_fresh`: a setting may be sent in between), nor one a candidate window opened on an empty composition still reads.
    ///
    /// The scores of the stretches (docs/spec/semantic-rerank.md §6.3) go the same way, and what is left of them after a call that decoded belongs to the
    /// composition as it is now.
    pub(crate) fn close_call(&mut self, sent: bool) {
        let empty = self.composition_empty();
        if empty {
            self.drop_leftovers();
        }
        if sent || empty {
            self.forget_scores();
        }
        self.settle_scores();
        if empty && !self.left_fresh && self.cands.is_none() {
            self.clear_left();
        } else if sent || empty {
            if let Some(m) = &self.tinylm {
                m.forget_pred_prefix();
            }
        }
    }

    /// `KeptProbe` of this engine and the small model it shares.
    #[cfg(any(test, feature = "kept-probe"))]
    #[doc(hidden)]
    pub fn kept_probe(&self) -> KeptProbe {
        let (tokens, token_slots, values) = self.tinylm.as_ref().map_or((0, 0, 0), |m| m.kept_counts());
        let (scores, score_chars) = self.tray.as_ref().map_or((0, 0), |t| t.held());
        KeptProbe {
            epoch: self.tinylm.as_ref().map_or(0, |m| m.pred_epoch()),
            tokens,
            token_slots,
            values,
            left_chars: self.left_full.chars().count(),
            scores,
            score_chars,
        }
    }

    /// What the decode caches of Zhuyin (the lifted decode's with them), Double Pinyin and Hanyu Pinyin hold, in entries.
    #[cfg(test)]
    fn decode_caches(&self) -> [usize; 3] {
        let zhuyin = self.zhuyin_caches.iter().chain(&self.lift_caches);
        [zhuyin.map(ZhuyinDecodeCache::held).sum(), self.flypy_cache.held(), self.pinyin.held()]
    }

    /// What was worked out for the open composition from its left text, the learning file and the models. The scores of its stretches go first, so that a
    /// failure further on leaves none behind.
    fn clear_decode_caches(&mut self) {
        self.forget_scores();
        self.pinyin.clear_cache();
        self.zhuyin_caches.clear();
        self.lift_caches.clear();
        self.flypy_cache.clear();
    }

    /// Release cached working memory and rebuildable caches without disturbing active
    /// composition, user context, candidate/prediction windows or learner (`SEC-3A-03`, `docs/spec/c-abi.md` §5.4).
    /// With a composition open two things stay (§4.2 there), so that its next closing key costs about what it costs without a
    /// trim: its decode caches, without which that key decodes all of it again, and the block cache, without which it reads its
    /// part of the tables from the files again. The decode caches go with the composition (`clear_left`), the block cache with
    /// the first trim after it. The scores of its stretches go, first of all: the next rerank works them out again.
    /// Pending rerank and row jobs still run and apply, but a row job planned before the call runs the small model for no further
    /// start (`TinyLm::trim_memory` moves the row's epoch on; `docs/spec/c-abi.md` §4.3).
    pub fn trim_memory(&mut self) {
        self.forget_scores();
        let open = !self.composition_empty();
        if !open {
            crate::block_cache::purge_all();
        }
        if let Some(t) = &self.tinylm {
            t.trim_memory();
        }
        if !open {
            // Replace decode caches with `Default::default()` so HashMap/Vec backing allocations are
            // actually returned to the allocator (`SEC-3A-03`).
            self.zhuyin_caches = Vec::new();
            self.lift_caches = Vec::new();
            self.flypy_cache = TonelessDecodeCache::default();
            self.drop_leftovers();
        }
        if !open || self.layout != Layout::Pinyin {
            self.pinyin.trim_caches(self.layout != Layout::Pinyin);
        }
        // Drop rebuildable lazy caches. The digit row's tables and the English follower table's words (`digit_cache`, `en_words`) stay: rebuilding
        // them walks every index entry, which the first digit or, with such a table and the prediction row on, the first key at all would wait for.
        self.en_index = None;
        if self.layout != Layout::Pinyin {
            self.pattern_index = None;
        }
        if self.layout != Layout::Flypy {
            self.shuangpin_fkb = None;
        }
        // When idle, shrink empty composition buffers only (NEVER `.clear()`, and NEVER touch
        // `left*`, `recur`, `cands`, `pred`, `learner`, `store`, `generation`, `pred_gen`,
        // `rerank_job`, `pred_job`, `last_*`, or `late`).
        if self.composition_empty() {
            self.syls.shrink_to_fit();
            self.fixed.shrink_to_fit();
            self.display.shrink_to_fit();
            self.path.shrink_to_fit();
            self.unigram_spans.shrink_to_fit();
            self.run.shrink_to_fit();
            self.forgot.shrink_to_fit();
            self.free.shrink_to_fit();
            self.held.shrink_to_fit();
            self.typed.shrink_to_fit();
            self.split_keys.shrink_to_fit();
        }
    }

    /// The composition shows nothing (the shell's "not composing", `Output::preedit` empty): no unit, no English run, no unfinished symbol and no
    /// open digit buffer (its keys can all show as digits while the other three are empty).
    fn composition_empty(&self) -> bool {
        self.syls.is_empty()
            && self.run.is_empty()
            && self.pending().is_empty()
            && self.drun.is_none()
            && self.flypy.is_empty()
            && self.pinyin.is_empty()
            && self.punct_popup.is_none()
    }

    /// Test hook: how many characters `left_full` holds (docs/spec/semantic-rerank.md §10; the text itself is never handed out).
    #[doc(hidden)]
    pub fn left_full_chars(&self) -> usize {
        self.left_full.chars().count()
    }

    /// The fixed words' pending learns go (docs/spec/learning.md §3, §9.2), also those of the state a digit-row syllable may turn back to (`Reread::fixed`).
    fn drop_pending_learns(&mut self) {
        let kept = self.reread.iter_mut().flat_map(|r| r.fixed.iter_mut());
        self.fixed.iter_mut().chain(kept).for_each(|f| {
            f.pre = None;
            f.displaced_new.clear();
            f.mixed.picked = 0;
        });
    }

    /// docs/spec/learning.md §3: off by default. Turning it off drops pending learns; a span is learned only if the flag was
    /// on both when it was chosen and at commit. It never makes a rerank job stale (docs/spec/semantic-rerank.md §6.2):
    /// the flag does not change decoding, which reads the learner whenever it is non-empty; it only decides
    /// whether picks are recorded. The shell sends it before every key (docs/spec/learning.md §3).
    /// docs/spec/learning.md §8.1: turning it off while composing, or any key handled while it is off (`key`), marks the
    /// composition, so its commit learns no new word even when learning is back on by then (text typed during the pause
    /// is never stored next to a later re-pick). The mark goes when the composition is empty again.
    pub fn set_learning(&mut self, on: bool) {
        self.learning = on;
        if !on {
            self.drop_pending_learns();
            self.flypy.confirmed.iter_mut().for_each(|c| {
                c.displaced = None;
                c.displaced_new.clear();
                c.en_mixed_learn = None;
            });
            self.pinyin.clear_pending();
            if !self.syls.is_empty() || self.pend.iter().any(Option::is_some) || !self.flypy.is_empty() || !self.pinyin.is_empty() {
                self.paused = true;
            }
        }
    }

    /// docs/spec/learning.md §3.2: whether decoding, candidate lists, prediction rows and rerank jobs read `self.learner`
    /// (default true). Calling with the current value is a pure no-op (keeps any pending `RerankJob` and `PredJob`).
    /// Toggling (`true -> false` or `false -> true`) invalidates pending rerank jobs and bumps `pred_gen` / drops any
    /// pending `PredJob` without running `catch_up_pred`. Does not clear `self.learner` or alter write paths.
    pub fn set_learning_read(&mut self, on: bool) {
        if self.learning_read == on {
            return;
        }
        self.learning_read = on;
        self.clear_decode_caches();
        if self.layout == Layout::Pinyin && !self.pinyin.is_empty() {
            self.pinyin_refresh_current();
        }
        self.invalidate();
        self.pred_owed = false;
        self.pred_job = None;
        self.pred_gen = next_generation();
        self.pred_live.store(self.pred_gen, std::sync::atomic::Ordering::Relaxed);
    }

    fn read_learner(&self) -> Option<&Learner> {
        self.learning_read.then_some(&self.learner)
    }

    /// Test hook: whether new-word B learns (default on). Off is S4 alone (docs/spec/learning.md §13.2 baseline).
    pub fn set_newword(&mut self, on: bool) {
        self.newword = on;
    }

    /// Test hook: variant B (`NEWWORD_SUBSPANS`, on by default) on or off.
    pub fn set_newword_subspans(&mut self, on: bool) {
        self.subspans = on;
    }

    /// docs/spec/learning.md §10.2: load `dir/learning.tsv` (memory pruned only; the file is tidied by the first write, which
    /// is always a full rewrite). On error the previous learner and store stay. `must_rewrite` and
    /// bit0 are left as they are: only a successful full rewrite or clear clears them.
    pub fn learning_open(&mut self, dir: &Path) -> Result<Opened, StoreError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: replaces the learner, which the row reads and keeps; an owed row is computed first
        self.invalidate();
        let (store, records, opened) = LearnStore::open(dir)?;
        self.learner = Learner::from_records(records);
        self.faded = self.learner.prune(self.today());
        self.keep_owed = self.much_faded(); // before anything new is learned
        if self.store.as_ref().is_some_and(|old| old.dir() != store.dir()) {
            // What a failed forget or clear owes is owed in the other folder.
            self.forgotten.clear();
            self.clear_owed = false;
        }
        self.clear_decode_caches();
        self.store = Some(store);
        self.last_full = None;
        self.appended = 0;
        Ok(opened)
    }

    /// docs/spec/learning.md §9.2: forget everything: memory, pending learns, files. Memory and pending learns go even when
    /// deleting the files fails. Without a store (no successful `learning_open`) it is an error: there
    /// is no file it could have deleted, and the shell must not show the clear as done.
    pub fn learning_clear(&mut self) -> Result<(), StoreError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: empties the learner, which the row reads and keeps; an owed row is computed first
        self.invalidate();
        if self.store.is_some() {
            self.must_rewrite = true;
            self.clear_owed = true;
        }
        (self.faded, self.keep_owed) = (0, false);
        self.learner.clear();
        self.drop_pending_learns();
        self.flypy.confirmed.iter_mut().for_each(|c| {
            c.displaced = None;
            c.displaced_new.clear();
            c.is_new = false;
            c.en_mixed_learn = None;
        });
        self.pinyin.clear_pending();
        self.clear_decode_caches();
        let store = self.store.as_ref().ok_or(StoreError::Io)?;
        store.clear()?;
        self.clear_owed = false;
        self.forgotten.clear();
        // The next write starts a new file from the header by the day rule, not by finding none.
        self.last_full = None;
        self.appended = 0;
        self.must_rewrite = false;
        self.write_failed = false;
        Ok(())
    }

    /// bit0: the last full rewrite of the learning file failed (docs/spec/learning.md §10.4).
    pub fn learning_status(&self) -> u32 {
        self.write_failed as u32
    }

    pub fn learner(&self) -> &Learner {
        &self.learner
    }

    /// Test hook (docs/spec/prediction.md §3.3 step 1): false turns the "could a record match" gate off.
    pub fn set_scan_gate(&mut self, on: bool) {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `scan_gate` is read by the row's plan, which keeps the row; an owed row is computed first
        self.scan_gate = on;
    }

    /// Test hook (docs/spec/learning.md §5.4): ε of the global level.
    pub fn set_eps_global(&mut self, eps: f64) {
        self.eps_global = eps;
        self.clear_decode_caches();
    }

    /// Tests only (SINIT): the factor on the three sizes of the learning term in the fused score (`lm::EPS_SINIT_FINE` 4, `lm::EPS_SINIT_MID` 4, `lm::EPS_SINIT_COARSE` 2; 1 is the shipping value), to show that the knob acts and that 0 is no record.
    /// Taken by the jobs made after it; it does not drop the pending one.
    pub fn set_eps_sinit(&mut self, eps: f64) {
        self.eps_sinit = eps;
    }

    /// What SINIT did in the current decode (see `SinitStats`); all 0 after any change that drops the job, until the next decode.
    pub fn sinit_stats(&self) -> SinitStats {
        self.sinit
    }

    /// Test-purpose clock: day number to use instead of the local day.
    pub fn set_today(&mut self, day: Option<i64>) {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `today` is read by the row's apply, which keeps the row; an owed row is computed first
        self.today = day;
        self.clear_decode_caches();
    }

    /// Test-purpose injection: the next commit's learning pass panics (docs/spec/learning.md §13.1).
    pub fn inject_learn_panic(&mut self) {
        self.learn_panic = true;
    }

    /// Test-purpose injection: the next ⌘⌫ forget panics right after removing the word from memory,
    /// before the file is rewritten (docs/spec/learning.md §13.1).
    pub fn inject_forget_panic(&mut self) {
        self.forget_panic = true;
    }

    fn today(&self) -> i64 {
        self.today.unwrap_or_else(local_day)
    }

    /// docs/spec/learning.md §10.3 write after a learning commit: append `touched` when allowed, else a full rewrite.
    /// Without a store only memory is pruned (to keep CAPACITY).
    fn persist(&mut self, touched: &[Record]) {
        let today = self.today();
        let Some(store) = &self.store else {
            self.learner.prune(today);
            return;
        };
        let append_ok = !self.must_rewrite && self.last_full == Some(today) && self.appended + touched.len() < JOURNAL_MAX;
        if append_ok && store.append(touched).is_ok() {
            self.appended += touched.len();
            return;
        }
        self.rewrite(false);
    }

    /// docs/spec/learning.md §10.3: at least `PREV_MIN` records, and at least as many as are left, faded since the file was written.
    fn much_faded(&self) -> bool {
        self.faded >= PREV_MIN && self.faded >= self.learner.records().len()
    }

    /// docs/spec/learning.md §10.3 full rewrite: prune, then replace the file. Success clears `must_rewrite` and bit0; a
    /// failure leaves `must_rewrite` set and sets bit0. No-op without a store. When much has faded at once the file is kept as
    /// `learning.tsv.prev` first, without the words forgotten since; if that fails the file stays as it is, except for a forget. What a failed
    /// forget or clear still owes is done here whatever the write is for: the copy before the file, so that a word that is
    /// left anywhere is left in the file, which is read again.
    fn rewrite(&mut self, forgetting: bool) {
        let (today, colloq) = (self.today(), self.colloq_on());
        let Some(store) = &self.store else { return };
        self.must_rewrite = true;
        self.faded += self.learner.prune(today);
        let known = Known::of(&self.lex, colloq, &self.user);
        let gone = |r: &Record| self.forgotten.iter().any(|f| f.covers(&r.reading, &r.word, &known));
        self.keep_owed |= self.much_faded();
        let r = if self.clear_owed {
            let copies = store.clear_copies();
            store.save_forgetting(self.learner.records()).and(copies)
        } else {
            let kept = if self.keep_owed { store.keep_previous(gone) } else { Ok(()) };
            if forgetting || !self.forgotten.is_empty() {
                // The older copy may hold the word as well, whether or not a new one was just made.
                let copy = store.forget_in_previous(gone);
                let saved = store.save_forgetting(self.learner.records());
                if saved.is_ok() {
                    (self.faded, self.keep_owed) = (0, false); // the file is new, whatever the copy still owes
                }
                saved.and(copy)
            } else {
                kept.and_then(|()| store.save(self.learner.records()))
            }
        };
        if r.is_ok() {
            (self.faded, self.keep_owed, self.clear_owed) = (0, false, false);
            self.forgotten.clear();
            self.must_rewrite = false;
            self.write_failed = false;
            self.last_full = Some(today);
            self.appended = 0;
        } else {
            self.write_failed = true;
        }
    }

    /// docs/spec/learning.md §4.1: runs after the commit text is known, inside its own `catch_unwind`: whatever fails here
    /// only costs this learn. `display` is the decoded composition text, without the unfinished symbols that the
    /// commit itself may carry (docs/spec/keys-and-composition.md §4.1 rule 12a): the context keys are offsets into it.
    fn learn_commit(&mut self, display: &str) {
        if !self.learning {
            return;
        }
        let new_on = self.newword && !self.paused;
        self.mixed_sweep(); // a pick whose syllables the commit's own key changed is not recorded
        if !(new_on && self.learner.has_new_words()) && self.fixed.iter().all(|f| f.pre.is_none() && f.displaced_new.is_empty() && f.mixed.picked == 0) {
            return;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if std::mem::take(&mut self.learn_panic) {
                panic!("injected learning panic");
            }
            let (today, colloq) = (self.today(), self.colloq_on());
            let uses = if new_on { self.new_word_uses(today) } else { Vec::new() };
            // docs/spec/learning.md §4.5: a syllable only bit 5 accepted is never in a record, a key or a reading.
            let unk = self.bit5_unknown();
            let u = |i: usize| unk.get(i).copied().unwrap_or(false);
            let plans: Vec<_> = self
                .fixed
                .iter()
                .flat_map(|f| {
                    let Some(pre) = f.pre.as_ref().filter(|p| **p != f.word && !self.is_punct(f.start)) else { return Vec::new() };
                    // A word of the user is in the list under what was typed: its record is no other key than that.
                    if (f.start..f.end).any(u) && !self.is_user_word(&self.syls[f.start..f.end], &f.word) {
                        return Vec::new();
                    }
                    let off: usize = (0..f.start).map(|i| self.token_width(i)).sum();
                    let before: String = display.chars().take(off).collect();
                    let ctx = f.key.clone().unwrap_or_else(|| context_key(&format!("{}{before}", self.left)));
                    // Sentence-start key: at sentence start the key holds the reading of the syllable after the word; a
                    // prediction pick (`f.key` set) was made at the end of the composition, so it is `^>$`.
                    let next = if f.key.is_some() { None } else { self.syls.get(f.end).map(String::as_str) };
                    let ctx = record_key(ctx, next);
                    let sentence_start = f.key.is_none() && ctx.starts_with(NEXT_PREFIX);
                    if sentence_start && u(f.end) {
                        return Vec::new(); // `^>` + a syllable only bit 5 accepted, or `^>$` made of it: neither key is recorded
                    }
                    let reading = self.syls[f.start..f.end].to_vec();
                    // docs/spec/learning.md §7.1: a sentence-start single character is also learned under the mid key (the next two syllables) and the fine key (the next three, or
                    // two and `$` when the composition ends there). A mid or fine key is not made when a syllable it needs is missing, English, a digit or punctuation
                    // (`mid_key`, `fine_key`), so a layer that is not recorded means no longer layer is; English and digits stop the coarse key too (`single_key_ok`),
                    // punctuation does not (`^>_punct_，` is recorded). The displaced word is halved under them too.
                    let (a, b, c) = (self.syls.get(f.end), self.syls.get(f.end + 1), self.syls.get(f.end + 2));
                    let (a, b, c) = (a.map(String::as_str), b.map(String::as_str), c.map(String::as_str));
                    let deeper: Vec<String> = if is_single(&f.word) && f.key.is_none() && ctx.starts_with(NEXT_PREFIX) {
                        let (mid_ok, fine_ok) = (!u(f.end + 1), !u(f.end + 1) && !u(f.end + 2));
                        [mid_ok.then(|| mid_key(a, b)).flatten(), fine_ok.then(|| fine_key(a, b, c)).flatten()].into_iter().flatten().collect()
                    } else {
                        Vec::new()
                    };
                    // The keys the displaced word was scored under at the pick (the coarse one and, for a single character, the mid and fine ones),
                    // those that are not a key of the commit.
                    let at_pick: Vec<String> = f.pick_keys.iter().filter(|k| **k != ctx && !deeper.contains(k)).cloned().collect();
                    let deeper = deeper.into_iter().map(|k| (k, reading.clone(), f.word.clone(), pre.clone(), Vec::new()));
                    [(ctx, reading.clone(), f.word.clone(), pre.clone(), at_pick)].into_iter().chain(deeper).collect::<Vec<_>>()
                })
                .collect();
            // docs/spec/learning.md §4.3: a pick from the row of an open English run, when the text sent over the token and the row's syllables is the row's
            // writing: weight + 1 under `^en:` + the English part.
            let en: Vec<(String, Vec<String>, String)> = self
                .fixed
                .iter()
                .filter(|f| f.mixed.picked > 0)
                .filter_map(|f| {
                    let english = english_of(&self.syls[f.start])?;
                    let reading = self.syls.get(f.end..f.end + f.mixed.picked)?;
                    let word = self.mixed.as_ref()?.get(english, reading)?;
                    // `display` is the text being sent (`self.display` is taken by now): the token's characters, then one per syllable.
                    let off: usize = (0..f.start).map(|i| self.token_width(i)).sum();
                    let sent: String = display.chars().skip(off).take(self.token_width(f.start) + f.mixed.picked).collect();
                    (sent == word).then(|| (format!("{EN_PREFIX}{}", english.to_ascii_lowercase()), reading.to_vec(), word.to_string()))
                })
                .collect();
            // New-word B: learn (docs/spec/learning.md §8.2), halve what re-picks displaced and count the uses (docs/spec/learning.md §8.5, once a day).
            let halves: Vec<(Vec<String>, String)> =
                if self.newword { self.fixed.iter().flat_map(|f| f.displaced_new.clone()).collect() } else { Vec::new() };
            let learns = if new_on { self.new_word_spans() } else { Vec::new() };
            let known = Known::of(&self.lex, colloq, &self.user);
            let mut lessons = Lessons::new(&mut self.learner, &self.barred, known, today);
            for (ctx, reading, word, displaced, at_pick) in &plans {
                if lessons.teach(ctx, reading, word, displaced) {
                    at_pick.iter().for_each(|k| lessons.halve(k, reading, displaced));
                }
            }
            en.iter().for_each(|(key, reading, word)| lessons.teach_en(key, reading, word));
            learns.iter().for_each(|(reading, word)| lessons.learn_new(reading, word));
            halves.iter().for_each(|(reading, word)| lessons.halve_new(reading, word));
            uses.iter().for_each(|(reading, word)| lessons.use_new(reading, word));
            let touched = lessons.touched;
            // Nothing touched (e.g. a single character under a one-character key or at `^>$`, docs/spec/learning.md §5.3, §7.1): no write, unless a full
            // rewrite is pending (a failed forget or rewrite). It is retried only by commits that reach
            // this point: learning on and at least one re-pick or displaced new word, or new-word B learning on
            // (no pause) with any new-word record in the learner (the early return above); other commits leave it
            // pending.
            if !touched.is_empty() || self.must_rewrite {
                self.persist(&touched);
            }
        }));
    }

    /// Whether the lexicon has `word` under `reading`. The new-word gate's one lexicon (docs/spec/learning.md §8.2 item 2) is
    /// `self.lex`, what `load_lexicon_packs` loaded: the base, overlay-add.tsv, sandhi-add.tsv, names-add.tsv and the
    /// packs this engine was built with, at their file scores (before capping and demotion). The new-word rules (docs/spec/learning.md §8.2 items 2 and 5), the shadow
    /// gate, the decoder's "the lexicon has it" check all use it.
    fn in_lexicon(&self, reading: &[String], word: &str) -> bool {
        self.lex.has_with(reading, word, self.colloq_on())
    }

    /// docs/spec/learning.md §8.2 item 2: the reading leaves room for a new word, i.e. no lexicon word under it scores above
    /// `NEWWORD_SHADOW` (no word at all also does).
    fn room_for_new_word(&self, reading: &[String]) -> bool {
        self.lex.entries_with(reading, self.colloq_on()).iter().all(|&(_, score)| score <= NEWWORD_SHADOW)
    }

    /// docs/spec/learning.md §8.2: the runs of single Han characters on the path at commit (split at punctuation, non-Han,
    /// `NEWWORD_BREAK` and a learned word fixed character by character) that hold a character re-picked in the candidate window, are NEWWORD_MIN..=NEWWORD_MAX long,
    /// are not all `NEWWORD_DIGITS`, are not in the lexicon under their reading and whose reading has no lexicon word above
    /// `NEWWORD_SHADOW`: (reading, word) each, plus variant B's sub-spans (docs/spec/learning.md §8.2 item 5).
    fn new_word_spans(&self) -> Vec<(Vec<String>, String)> {
        // A re-pick of one character (docs/spec/learning.md §4.2: chosen in the window, text before it differed); a prediction pick
        // (`Some("")`) is no re-pick.
        let picked: HashSet<usize> = self
            .fixed
            .iter()
            .filter(|f| f.end == f.start + 1 && f.word.chars().count() == 1 && !self.is_punct(f.start))
            .filter(|f| f.pre.as_ref().is_some_and(|p| !p.is_empty() && *p != f.word))
            .map(|f| f.start)
            .collect();
        let mut out = Vec::new();
        if picked.is_empty() {
            return out;
        }
        // docs/spec/learning.md §4.5: a syllable only bit 5 accepted breaks the run, so it is no part of a new word's reading.
        let unk = self.bit5_unknown();
        // So does a learned word that was fixed character by character, as the same word fixed whole does: the user picked the word, not its
        // characters. Not when one of them was re-picked, inserted or deleted since: what is left is then like any other characters.
        let at: HashMap<usize, (usize, usize)> = self.fixed.iter().filter_map(|f| Some((f.start, f.piece?))).collect();
        let pieces: HashSet<usize> =
            at.iter().filter(|&(&s, &(i, n))| s >= i && (0..n).all(|j| at.get(&(s - i + j)) == Some(&(j, n)))).map(|(&s, _)| s).collect();
        let mut run: Vec<(usize, char)> = Vec::new();
        let mut flush = |run: &mut Vec<(usize, char)>| {
            let take = std::mem::take(run);
            if (NEWWORD_MIN..=NEWWORD_MAX).contains(&take.len())
                && take.iter().any(|(s, _)| picked.contains(s))
                && !take.iter().all(|(_, c)| NEWWORD_DIGITS.contains(*c))
            {
                let reading = self.syls[take[0].0..take[take.len() - 1].0 + 1].to_vec();
                let word: String = take.iter().map(|x| x.1).collect();
                if !self.in_lexicon(&reading, &word) && self.room_for_new_word(&reading) {
                    out.push((reading, word));
                    // Variant B: the run's shorter pieces holding a re-pick, where the lexicon has no word at all.
                    for (a, b) in (0..take.len()).flat_map(|a| (a + NEWWORD_MIN..=take.len()).map(move |b| (a, b))) {
                        let sub = &take[a..b];
                        if !self.subspans
                            || sub.len() == take.len()
                            || !sub.iter().any(|(s, _)| picked.contains(s))
                            || sub.iter().all(|(_, c)| NEWWORD_DIGITS.contains(*c))
                        {
                            continue;
                        }
                        let r = self.syls[sub[0].0..sub[sub.len() - 1].0 + 1].to_vec();
                        if self.lex.entries_with(&r, self.colloq_on()).is_empty() {
                            out.push((r, sub.iter().map(|x| x.1).collect()));
                        }
                    }
                }
            }
        };
        for (p, s) in self.path.iter().zip(self.path_starts()) {
            let mut cs = p.word.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) if !p.is_punct && is_han(c) && !NEWWORD_BREAK.contains(c) && !unk.get(s).copied().unwrap_or(false) && !pieces.contains(&s) => run.push((s, c)),
                _ => flush(&mut run),
            }
        }
        flush(&mut run);
        // One commit learns a (reading, word) once, however many runs or sub-spans spell it (e.g. 板空板空 → 板空 twice).
        let mut seen = HashSet::new();
        out.retain(|x| !self.not_new(&x.0, &x.1) && seen.insert(x.clone()));
        out
    }

    /// docs/spec/learning.md §8.5: the new words on the path (not lexicon words under their reading) whose record is not dated
    /// `today` yet: each is "used" once by this commit.
    fn new_word_uses(&self, today: i64) -> Vec<(Vec<String>, String)> {
        if !self.learner.has_new_words() {
            return Vec::new();
        }
        self.path_new_words()
            .into_iter()
            .filter(|(_, _, r, w)| self.learner.new_word_day(r, w).is_some_and(|d| d != today))
            .map(|(_, _, r, w)| (r, w))
            .collect()
    }

    /// The path's tokens that are new words: (start, end, reading, word), with a record and neither in the lexicon nor the user's (`not_new`).
    fn path_new_words(&self) -> Vec<(usize, usize, Vec<String>, String)> {
        if !self.learner.has_new_words() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (p, s) in self.path.iter().zip(self.path_starts()) {
            let (w, n) = (&p.word, p.word.chars().count());
            if p.is_punct || !(NEWWORD_MIN..=NEWWORD_MAX).contains(&n) || s + n > self.syls.len() {
                continue;
            }
            let reading = &self.syls[s..s + n];
            if self.learner.new_word_day(reading, w).is_some() && !self.in_lexicon(reading, w) && !self.not_new(reading, w) {
                out.push((s, s + n, reading.to_vec(), w.clone()));
            }
        }
        out
    }

    /// S2c: read the model at `path` and `data_dir/overlay-add.tsv` and `names-add.tsv` (line by line, as bits of the always-on lexicon's word index), cap the
    /// always-on lexicon (`CappedCore`), then the pack layer over it (`CappedLexicon::layered`; the layer knows its own rows, nothing is read for the packs).
    /// With a `predidx-core.sjpi` in the data folder the capped always-on lexicon is that file's instead and the two overlay files are not read
    /// for it (`load_capped_core`).
    /// Failure leaves the previous state. The composition display is not recomputed;
    /// the next change to it decodes with the new model.
    pub fn load_lm(&mut self, path: &Path) -> Result<(), EngineError> {
        self.predidx_error = None;
        self.lmidx_error = None;
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: a new model changes what the row queries and keeps the row; an owed row is computed first
        self.invalidate();
        if self.data_dir.is_none() || self.derived_error.is_some() {
            return Err(EngineError::LoadFailed);
        }
        // The model is read first, then `install_lm` reads the small files; every failure is the same `LoadFailed` and the state is set at the end only.
        #[cfg(feature = "phase-timing")]
        crate::phase::lap_reset();
        // The engine's main model is the one load that reads the model's index file (docs/spec/models.md §2.4): `<model>.sjli` beside it when
        // there is one (or the `set_lmidx_bin` file), every element checked against the model; the word offsets and the back-off weights
        // are then read in place. A file that fails a check fails the load (`lmidx_error` names it), never the heap tables instead.
        // Only the current profile's trigram table is mapped now; the other one waits for `set_profile` (TRIGRAM-SLIM-2A).
        let forced = LMIDX_BIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let idx = forced.as_deref().map_or(crate::lm::LmIdxFrom::Beside, crate::lm::LmIdxFrom::File);
        let lm = Lm::load_indexed_for_profile_mode(path, idx, self.profile, self.asset_mode).map_err(|e| {
            if let crate::lm::LmError::Index(kind) = e {
                self.lmidx_error = Some(kind);
            }
            EngineError::LoadFailed
        })?;
        crate::lap!("lm_load");
        let r = self.install_lm(Arc::new(lm), None);
        crate::lap!("install_rest");
        r
    }

    /// The part of `load_lm` after the model file: the capped lexicon, the reading term (`shared`: its table when it can be reused, else built),
    /// the prediction index and the caches. Failure leaves the previous state.
    fn install_lm(&mut self, lm: Arc<Lm>, shared: Option<&Shared>) -> Result<(), EngineError> {
        self.invalidate();
        lm.ensure_tri(self.profile).map_err(|_| EngineError::LoadFailed)?;
        let dir = self.data_dir.as_ref().ok_or(EngineError::LoadFailed)?;
        let demote_text = std::fs::read_to_string(dir.join("demote.tsv")).map_err(|_| EngineError::LoadFailed)?;
        let demote = Demote::parse(&demote_text).ok_or(EngineError::LoadFailed)?;
        // The table is already in `self.lex` (`new`); read again here so a file that went missing or bad since then fails the load too.
        VariantOrder::parse(&std::fs::read_to_string(dir.join(VARIANT_ORDER_FILE)).map_err(|_| EngineError::LoadFailed)?).map_err(|_| EngineError::LoadFailed)?;
        crate::lap!("install_files");
        // The always-on part is capped once per model and shared (`Shared`); the packs' layer is capped here. Without a shared one the overlay words
        // are read from overlay-add.tsv and names-add.tsv line by line, as bits of the core's word index (`stream_capping_word_bits`): the text
        // is never held, and neither it nor the demote table is there when the reading table and the prediction index are built below.
        // A shared capped core brings its part of the prediction index along (and where both came from). A new one is the data folder's
        // `predidx-core.sjpi` when there is one, checked in full before anything reads it: the capped entries and the index's tables are then
        // read in place and the two overlay files are not read at all here (docs/spec/prediction-index-binary.md §5).
        self.predidx_error = None;
        let core = match shared.filter(|s| s.lex_core.same_core(&self.lex)) {
            Some(s) => s.capped_core.clone(),
            None => match load_capped_core_mode(&self.lex.core_view(), dir, &lm, Some(&demote), self.asset_mode) {
                Ok(core) => Arc::new(core),
                Err(e) => {
                    self.predidx_error = e;
                    return Err(EngineError::LoadFailed);
                }
            },
        };
        crate::lap!("capped_core");
        // With the lexicon's layer read from `packs-default.sjpk` the rest of it is too, when it was built for this model; else it is made here, over that
        // layer. A file that changed under the engine is no file to go on with, nor is the layer in use.
        let mapped = self.lex.pack_image().is_some().then(|| crate::packimg::load_model(&self.lex, &core, &lm, &demote_text, &demote));
        let capped = match mapped {
            Some(Ok(capped)) => {
                self.packimg_error = None;
                Some(capped)
            }
            Some(Err(e)) => {
                self.packimg_error = Some(e);
                if packimg_refused(e) || e == crate::packimg::PackImgError::Changed {
                    return Err(EngineError::LoadFailed);
                }
                None
            }
            None => None,
        };
        let capped = match capped {
            Some(capped) => capped,
            None => CappedLexicon::layered(self.lex.clone(), core, &lm, Some(&demote)).ok_or(EngineError::LoadFailed)?,
        };
        crate::lap!("capped_layer");
        // The decoder's reading term (docs/spec/decoder.md §5): built from the merged lexicon and the data directory, always, so a missing
        // std-exempt.tsv fails here; `set_reading_decode(false)` only switches it off.
        let reuse = shared.and_then(|s| s.reading.as_ref().filter(|_| s.src_reading_is_core && self.lex.reading_table_is_the_cores()));
        let capped = match reuse {
            // Reusable (docs/spec/decoder.md §5): neither engine's packs change anything the table reads. The exemption list is
            // still read and parsed, so a list gone bad fails the load as it does in `load_reading_decode`.
            Some(rd) => {
                let exempt = read_file(dir.join(READING_EXEMPT_FILE), LoadSource::DataDir).map_err(|_| EngineError::LoadFailed)?;
                crate::reading::parse_exempt(&exempt).map_err(|_| EngineError::LoadFailed)?;
                capped.with_reading(rd.clone())
            }
            None => {
                // The file's table, when this engine has one and it is this lexicon's and this exemption list's; else worked out from the text.
                let file = match self.derived.as_ref().filter(|_| self.lex.reading_table_is_the_cores()) {
                    Some(d) => d.reading(&read_file(dir.join(READING_EXEMPT_FILE), LoadSource::DataDir).map_err(|_| EngineError::LoadFailed)?),
                    None => None,
                };
                capped.with_reading(match file {
                    Some(rd) => rd.map_err(|_| EngineError::LoadFailed)?,
                    None => load_reading_decode(&self.lex, dir).map_err(|_| EngineError::LoadFailed)?,
                })
            }
        };
        crate::lap!("reading");
        capped.set_reading_active(self.reading_decode);
        // The word-boost table read when the engine was built (docs/spec/decoder.md §4.8); the file is not read again here.
        let capped = match &self.word_boost {
            Some(wb) => capped.with_word_boost(wb),
            None => capped,
        };
        capped.set_word_boost(self.word_boost_on, self.word_boost_value);
        // Built now, not at the first key: the index takes hundreds of ms (docs/spec/prediction.md §3.1).
        capped.predict_index(&lm);
        crate::lap!("predict_index");
        // After the index, whose build is where a load's heap is at its highest.
        let capped = capped.with_one_syllable(&lm);
        crate::lap!("one_syllable");
        self.lm = Some(LmState { lm, capped: Arc::new(capped) });
        self.clear_decode_caches();
        self.set_tinylm(None); // Tuned for the previous model
        self.digit_cache = None;
        self.en_words = None;
        self.en_cache();
        crate::lap!("en_cache");
        self.digit_env(); // built now, not at the first digit key (a table loaded and a model: the legal tails and the word readings)
        if let Some(build) = self.layout_table() {
            build();
        }
        if self.layout == Layout::Pinyin {
            self.warm_pinyin();
        }
        Ok(())
    }

    /// docs/spec/keys-and-composition.md §8.3: replace the punctuation alternatives with `table` (lines `mark\talt\talt…`, blank
    /// lines ignored, a repeated mark overrides the earlier line). On any invalid input nothing
    /// changes and `false` is returned. The composition is not recomputed.
    pub fn set_punctuation(&mut self, table: &str) -> bool {
        if table.len() > PUNCT_TABLE_MAX_BYTES {
            return false;
        }
        let lines: Vec<&str> = table.split('\n').filter(|l| !l.is_empty()).collect();
        if lines.is_empty() || lines.len() > PUNCT_TABLE_MAX_LINES {
            return false;
        }
        let mut map = HashMap::new();
        for line in lines {
            let mut fields = line.split('\t');
            let mut key = fields.next().unwrap_or("").chars();
            let (Some(mark), None) = (key.next(), key.next()) else { return false };
            let alts: Vec<String> = fields.map(str::to_string).collect();
            if alts.is_empty() || alts.iter().any(String::is_empty) {
                return false;
            }
            map.insert(mark, alts);
        }
        self.punct = map;
        self.punct_custom = true;
        true
    }

    /// Display chars of token `i`: 1 for a syllable, the fixed word's length for punctuation.
    fn token_width(&self, i: usize) -> usize {
        if !self.is_punct(i) {
            return 1;
        }
        self.fixed.iter().find(|f| f.start == i).map_or(1, |f| f.word.chars().count())
    }

    /// Evaluation and test hook (docs/spec/decoder.md §4.7; Rust only, not in shanjie.h): the bonus of the mixed word's edge instead of `lm::MIXED_BONUS`.
    #[doc(hidden)]
    pub fn set_mixed_bonus(&mut self, bonus: f64) {
        self.invalidate();
        self.mixed_bonus = bonus;
    }
    /// docs/spec/english-mixed.md §5.7: takes `text` as the mixed-words table. A table with any row that breaks a rule is not loaded
    /// and the table before it goes too (the engine is as it is without one). `Engine::new` calls this with `mixed-words.tsv`;
    /// tests call it on `with_lexicon` engines.
    pub fn set_mixed_words(&mut self, text: &str) -> bool {
        self.mixed = MixedTable::parse(text, &self.lex).map(Arc::new);
        self.mixed.is_some()
    }
    pub fn mixed_words_loaded(&self) -> bool {
        self.mixed.is_some()
    }
    /// Every row of the loaded table as (English part, reading, writing): what the check set's test types.
    pub fn mixed_words(&self) -> Vec<(String, Vec<String>, String)> {
        self.mixed.iter().flat_map(|t| t.rows()).map(|(e, r, w)| (e.to_string(), r.to_vec(), w.to_string())).collect()
    }

    /// Test-purpose injection for `with_lexicon` engines: a prebuilt model and its capped lexicon
    /// (built by `CappedLexicon::new` from this engine's lexicon).
    pub fn set_lm(&mut self, lm: Arc<Lm>, capped: Arc<CappedLexicon>) {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: as `load_lm`
        self.setting_changed();
        self.invalidate();
        self.lm = Some(LmState { lm, capped });
        // Told apart by the address of the capped lexicon, which a freed one can hand to the next (`load_lm` and `install_lm` drop them too).
        self.digit_cache = None;
        self.en_words = None;
        self.clear_decode_caches();
        self.set_tinylm(None);
    }

    /// Whether the demotion table applies (default on, remembered even before a model is loaded);
    /// recomputes the composition and returns the snapshot, like `set_profile`. On a decode failure the
    /// engine resets itself.
    pub fn set_demote(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.invalidate();
        self.demote = on;
        self.clear_pred();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// Whether the prediction row is computed (default on, docs/spec/prediction.md §7). Off clears the row (an entered row is left);
    /// on recomputes it, so a row that fits docs/spec/prediction.md §1.2 shows at once. Returns the snapshot.
    pub fn set_prediction(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.predict_on = on;
        if self.layout == Layout::Flypy {
            if !self.flypy.en_run.is_empty() {
                self.recompute_pred();
                return self.handled();
            }
            if !self.flypy.is_empty() {
                return self.refresh_flypy_preserving_selection();
            }
            return self.handled();
        }
        if !on {
            self.drop_units(); // the units' only way out is the row (docs/spec/prediction.md §6)
            self.close_row_window();
            self.clear_pred();
        }
        #[cfg(feature = "pred-probe")]
        let pp = self.pred_probe_begin("set_prediction");
        self.recompute_pred(); // clears first; returns empty while off
        #[cfg(feature = "pred-probe")]
        self.pred_probe_end(pp);
        self.handled()
    }

    /// Orientation of the candidate windows that open from now on (default horizontal; docs/spec/macos-shell.md §8.6.2). A candidate window already open keeps the orientation it opened with. A prediction row has no opening
    /// and follows the setting on every output (docs/spec/macos-shell.md §8.6.4), so a row on screen is re-rendered in the new orientation in
    /// the returned snapshot; with a candidate window open or nothing shown the snapshot equals the output before the call.
    pub fn set_candidate_vertical(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.cand_vertical = on;
        self.handled()
    }

    /// docs/spec/keys-and-composition.md §6.1: the candidate range of Space and Down under key scheme 0 and 2 (default off). On takes rule 15d's range;
    /// key scheme 1 always does. When no window is open, closed-state `active_span_utf16_*` aligns to the decoded word at `min(cursor, len - 1)`
    /// (matching key scheme 1, keeping the last decoded word at sentence end) and updates immediately in the returned snapshot; a window already open
    /// keeps the range and `active_span` it opened with, so its snapshot equals the output before the call.
    pub fn set_candidate_forward(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.candidate_forward = on;
        self.handled()
    }

    /// docs/spec/keys-and-composition.md §4.1.1: rule 1m's 11 `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` keys under key scheme 0 (default off). On, they act
    /// as under key scheme 1, the same code; `Ctrl+\` stays key scheme 0's (rule 2). Key scheme 1 always takes them. Nothing shown changes.
    pub fn set_ctrl_punct(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.ctrl_punct = u8::from(on);
        self.handled()
    }

    /// `set_ctrl_punct` with its third value (docs/spec/keys-and-composition.md §4.1.5): 0 and 1 are its off and on, 2 passes the 11 keys on under every key
    /// scheme, 1 included. Another value changes nothing and gives `Ok(None)` (the C ABI's 2), here and in the three setters below.
    pub fn set_ctrl_punct_mode(&mut self, mode: u32) -> Result<Option<Output>, EngineError> {
        if mode > 2 {
            return Ok(None);
        }
        self.setting_changed();
        self.ctrl_punct = mode as u8;
        self.handled().map(Some)
    }

    /// docs/spec/keys-and-composition.md §4.1.5: what Shift+symbol types under key scheme 1 in the Zhuyin layouts. 0: half-width (rule 2m); 1: as under key
    /// scheme 0 (rule 2). The other schemes and layouts ignore it.
    pub fn set_shift_punct(&mut self, mode: u32) -> Result<Option<Output>, EngineError> {
        if mode > 1 {
            return Ok(None);
        }
        self.setting_changed();
        self.shift_punct = mode as u8;
        self.handled().map(Some)
    }

    /// docs/spec/keys-and-composition.md §4.1.5: the plain backtick in the Zhuyin layouts. 0: the scheme's (the leader under 1, `·` under 0 and 2); 1: `·`;
    /// 2: the leader. An open symbol menu setting comes first. An open leader closes when the new value has none.
    pub fn set_backtick_key(&mut self, mode: u32) -> Result<Option<Output>, EngineError> {
        if mode > 2 {
            return Ok(None);
        }
        self.setting_changed();
        self.backtick_key = mode as u8;
        self.backtick_leader &= self.leader_key_on(self.key_scheme == 1);
        self.handled().map(Some)
    }

    /// docs/spec/keys-and-composition.md §4.1.5: Shift+letter in a composition of the Zhuyin layouts. 0: the scheme's (a letter unit under 1, an English run or
    /// rules 13 and 22 under 0 and 2); 1: a letter unit; 2: an English run, where English mixing can open one.
    pub fn set_shift_letter(&mut self, mode: u32) -> Result<Option<Output>, EngineError> {
        if mode > 2 {
            return Ok(None);
        }
        self.setting_changed();
        self.shift_letter = mode as u8;
        self.handled().map(Some)
    }

    /// Whether rule 1m takes its 11 Ctrl keys, for a key under key scheme 1 (`ms`) or another.
    fn ctrl_punct_on(&self, ms: bool) -> bool {
        self.ctrl_punct == 1 || (ms && self.ctrl_punct == 0)
    }

    /// Rule 2's `Ctrl+\` (`、`): every key scheme but 1, in all four layouts. Not in the ASCII state, where it passes on under rule 1 like rule 1m's 11 Ctrl keys
    /// (docs/spec/keys-and-composition.md §4.1, §9.3).
    fn is_ctrl_backslash(&self, k: Key, ms: bool) -> bool {
        !ms && !self.ascii && k.kind == KeyKind::Char && k.ch == '\\' && k.modifiers == MOD_CONTROL
    }

    /// Whether the plain backtick opens the leader where the symbol menu does not take it.
    fn leader_key_on(&self, ms: bool) -> bool {
        self.backtick_key == 2 || (ms && self.backtick_key == 0)
    }

    /// Whether Shift+letter in a composition is a letter unit. `false`: it is what key schemes 0 and 2 do. The ASCII and the full-width state keep the scheme's own.
    fn shift_letter_is_unit(&self, ms: bool) -> bool {
        match self.shift_letter {
            _ if self.ascii || self.fw() => ms,
            1 => true,
            2 => ms && !self.shadow_on(),
            _ => ms,
        }
    }

    /// Whether Shift+`ch` under key scheme 1 types its rule 2 mark instead of the half-width one: `set_shift_punct(1)`, outside the ASCII and the full-width
    /// state, for a key the mark tables have (Apple's have none for Shift+2 to 8 and Shift+-, which stay half-width).
    fn shift_types_full(&self, ch: char, m: u32) -> bool {
        self.shift_punct == 1 && m == MOD_SHIFT && !self.ascii && !self.fw() && self.punct_of(&SHIFT_PUNCT_2, &SHIFT_PUNCT_1, &SHIFT_PUNCT, ch).is_some()
    }

    /// docs/spec/keys-and-composition.md §4.1.6: whether `asdfghjkl` pick cells 1-9 beside the digits (default off). An open window stays as it is; its labels
    /// follow the setting (`Output::candidate_keys`).
    pub fn set_letter_select(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.letter_select = on;
        self.handled()
    }

    /// docs/spec/keys-and-composition.md §4.1.6: the letters pick right now: the setting is on, the Zhuyin layouts (in the others a letter goes on typing
    /// while the list is shown), not in the ASCII state, and a window is open or the prediction row entered.
    fn letters_pick(&self) -> bool {
        self.letter_select && matches!(self.layout, Layout::Standard | Layout::Eten) && !self.ascii && (self.cands.is_some() || self.pred_sel.is_some())
    }

    /// Whether the two-level symbol menu is enabled (`set_symbol_menu_enabled`), defaulting to `self.key_scheme == 2` when unset.
    pub fn symbol_menu_enabled(&self) -> bool {
        self.symbol_menu_override.unwrap_or(self.key_scheme == 2)
    }

    /// Enables or disables the two-level symbol menu across key schemes (docs/spec/keys-and-composition.md §4.1.2).
    /// Turning it off while a symbol menu window (`c.sym != 0`) is open closes that window immediately.
    pub fn set_symbol_menu_enabled(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.symbol_menu_override = Some(on);
        if !on && self.cands.as_ref().is_some_and(|c| c.sym != 0) {
            self.cands = None;
        }
        self.handled()
    }

    /// The key scheme (docs/spec/keys-and-composition.md §4.1, the `m` rows; default 0): 0 the rules as they are, 1 the Microsoft Zhuyin habits of the Windows text service, 2 the rules of
    /// scheme 0 with libchewing's symbol menu, `Shift+Space` full-width state and (with `set_punct_layout(2)`) punctuation keys (§4.1.2). Any other value changes nothing
    /// and gives `Ok(None)` (the C ABI's 2). Changing `key_scheme` clears an active `PunctPopup::Leader` (and `pend_tone` when switching away from 1, and an open `backtick_leader` when the new scheme's backtick opens none),
    /// while any open candidate window (including `PunctPopup::Window`) stays latched to the scheme it opened with.
    pub fn set_key_scheme(&mut self, scheme: u32) -> Result<Option<Output>, EngineError> {
        if scheme > 2 {
            return Ok(None);
        }
        self.setting_changed();
        // The tone-key hold exists under scheme 1 only and goes with any switch away from it; the leader goes when the new scheme's backtick opens none.
        if scheme != 1 {
            self.pend_tone = None;
        }
        self.backtick_leader &= self.leader_key_on(scheme == 1);
        if matches!(self.punct_popup, Some(PunctPopup::Leader { .. })) && self.key_scheme != scheme as u8 {
            self.punct_popup = None;
        }
        self.key_scheme = scheme as u8;
        if !self.symbol_menu_enabled() && self.cands.as_ref().is_some_and(|c| c.sym != 0) {
            self.cands = None;
        }
        self.handled().map(Some)
    }

    /// Whether a vertical candidate window opened under `key_scheme == 1` expands into 3×9 columns on Tab / Shift+Tab / Right (default false).
    /// Latched on window open (`Cands::win_expand`); an open window keeps the setting it opened with.
    pub fn set_vertical_expand(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.vertical_expand = on;
        self.handled()
    }

    /// Whether, under `key_scheme == 1`, `Shift+Space` toggles the full-width state and `CapsLock+Shift+letter` types a lower-case letter into an open
    /// composition (default true). Off, for a shell that cannot show that state: `Shift+Space` is a `Space` that never commits, and every
    /// `CapsLock` key passes through (docs/spec/keys-and-composition.md §4.1.1). It does not change the state itself, nor what the state does once set.
    pub fn set_full_width_keys(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.full_width_keys = on;
        self.handled()
    }

    /// Advances or rewinds `c`'s page (`delta` = ±1) according to its vertical/horizontal, expanded, and key-scheme flags (`docs/spec/keys-and-composition.md` §4.1, §4.3).
    fn page_cands(c: &mut Cands, delta: i32) {
        let total = c.list.len();
        if total == 0 {
            return;
        }
        if c.vertical && c.expanded {
            let last_first = (total - 1) / WIN_EXPAND_PAGE * WIN_EXPAND_PAGE;
            c.first = if delta == 1 {
                if c.first + WIN_EXPAND_PAGE < total { c.first + WIN_EXPAND_PAGE } else { 0 }
            } else if c.first >= WIN_EXPAND_PAGE {
                c.first - WIN_EXPAND_PAGE
            } else {
                last_first
            };
            c.sel = c.first;
        } else if c.vertical {
            if c.ms {
                let last_first = (total - 1) / PAGE_SIZE * PAGE_SIZE;
                c.first = if delta == 1 {
                    if c.first + PAGE_SIZE < total { c.first + PAGE_SIZE } else { 0 }
                } else if c.first >= PAGE_SIZE {
                    c.first - PAGE_SIZE
                } else {
                    last_first
                };
                c.sel = c.first;
            } else {
                let last_first = total.saturating_sub(PAGE_SIZE);
                if delta == 1 && c.first < last_first {
                    c.first = (c.first + PAGE_SIZE).min(last_first);
                    c.sel = c.sel.max(c.first);
                } else if delta == -1 && c.first > 0 {
                    c.first = c.first.saturating_sub(PAGE_SIZE);
                    c.sel = c.first;
                }
            }
        } else if c.expanded {
            if delta == 1 {
                if (c.top + GRID_ROWS) * PAGE_SIZE < total {
                    c.top += GRID_ROWS;
                    c.sel = c.top * PAGE_SIZE;
                }
            } else {
                c.top = c.top.saturating_sub(GRID_ROWS);
                c.sel = c.top * PAGE_SIZE;
            }
        } else {
            let cur_first = c.sel / PAGE_SIZE * PAGE_SIZE;
            c.sel = if delta == 1 {
                if cur_first + PAGE_SIZE < total { cur_first + PAGE_SIZE } else { cur_first }
            } else {
                cur_first.saturating_sub(PAGE_SIZE)
            };
        }
    }

    /// Cross-orientation page turn for an open candidate window (`delta` is -1 for previous page or 1 for next page; any other value returns `Ok(None)`).
    /// When no candidate window is open (including passive/entered prediction row), state is unchanged and `handled` is `false`.
    pub fn page(&mut self, delta: i32) -> Result<Option<Output>, EngineError> {
        if delta != -1 && delta != 1 {
            return Ok(None);
        }
        match &mut self.punct_popup {
            Some(PunctPopup::Leader { .. }) => return Ok(Some(self.view(false, String::new()))),
            Some(PunctPopup::Window { cands, .. }) => {
                Self::page_cands(cands, delta);
                return Ok(Some(self.view(true, String::new())));
            }
            None => {}
        }
        if self.layout == Layout::Pinyin {
            return Ok(Some(self.pinyin_page(delta)));
        }
        let Some(c) = &mut self.cands else {
            return Ok(Some(self.view(false, String::new())));
        };
        Self::page_cands(c, delta);
        Ok(Some(self.view(true, String::new())))
    }

    /// The punctuation layout (docs/spec/keys-and-composition.md §8.1; default 0): 0 Apple Zhuyin's keys, 1 McBopomofo's (ten cells differ, `SHIFT_PUNCT_1` and
    /// `PLAIN_PUNCT_1`), 2 libchewing's (`SHIFT_PUNCT_2`, `PLAIN_PUNCT_2` and the `↓` lists of `CHEWING_DOWN_ROWS`; read only under key scheme 2, layout 0's otherwise),
    /// 3 Pinyin/Shuangpin's (`SHIFT_PUNCT_3`, `PLAIN_PUNCT_3`; active under `Layout::Flypy` / `Layout::Pinyin` with `key_scheme != 1`, falling back on Zhuyin layouts to 0 under key scheme 0 and 2 under key scheme 2).
    /// Any other value changes nothing and gives `Ok(None)` (the C ABI's 2). The next key reads it; nothing shown changes, so the snapshot equals the output before the call.
    pub fn set_punct_layout(&mut self, layout: u32) -> Result<Option<Output>, EngineError> {
        if layout > 3 {
            return Ok(None);
        }
        self.setting_changed();
        self.punct_layout = layout as u8;
        self.handled().map(Some)
    }

    /// The full-width state (docs/spec/keys-and-composition.md §4.1.1, §4.1.2; default off): the shell sets it before every key, and reads it back (`full_width`) after the key because
    /// `Shift+Space` toggles it under key schemes 1 and 2 on Zhuyin layouts (`layout <= 1`). The next key reads it; nothing shown changes, so the snapshot equals the output before the call.
    pub fn set_full_width(&mut self, on: bool) -> Result<Output, EngineError> {
        // The Linux engine calls this before every key with the state it holds, so only a change clears the short-word mark (`setting_changed`).
        if on != self.full_width {
            self.setting_changed();
        }
        self.full_width = on;
        self.handled()
    }

    pub fn full_width(&self) -> bool {
        self.full_width
    }

    /// Test and tool hook: the symbol menu of key scheme 2 from the bytes of a `chewing-symbols.dat` (docs/spec/keys-and-composition.md §4.1.2); false (the menu is unchanged)
    /// when the bytes are over 64 KiB, not UTF-8 or have no usable line.
    pub fn set_symbol_menu(&mut self, bytes: &[u8]) -> bool {
        match SymbolMenu::parse(bytes).filter(|m| !m.entries.is_empty()) {
            Some(m) => {
                self.sym_menu = Some(Arc::new(m));
                true
            }
            None => false,
        }
    }

    /// Partial half-width punctuation mask (bits 0..=26, `HALF_PUNCT_ALL_MASK`; default 0). Any bit outside `HALF_PUNCT_ALL_MASK`
    /// changes nothing and gives `Ok(None)` (the C ABI's 2). The next key reads it; nothing shown changes, so the snapshot equals
    /// the output before the call.
    pub fn set_half_punct(&mut self, mask: u32) -> Result<Option<Output>, EngineError> {
        if mask & !HALF_PUNCT_ALL_MASK != 0 {
            return Ok(None);
        }
        self.setting_changed();
        self.half_punct_mask = mask;
        self.handled().map(Some)
    }

    /// Whether a non-advancing symbol opens a new unfinished unit (default off, docs/spec/prediction.md §6).
    /// Turning it off with two or more units drops them all (as Esc does); otherwise nothing changes. Returns the snapshot.
    pub fn set_abbreviation(&mut self, on: bool) -> Result<Output, EngineError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `abbr` is read by the row (`digits_active`, the cuts) and the row may stay; an owed row is computed first
        self.setting_changed();
        self.abbr = on;
        if !on {
            self.drop_units();
            self.sync_shadow();
        } else {
            let flushed = self.digit_flush()?; // docs/spec/english-mixed.md §1.1, §11: the buffered digits become tokens
            self.clear_shadow(); // docs/spec/english-mixed.md §1.2: the two are exclusive
            self.close_english_row_window();
            return self.settle_with(flushed);
        }
        self.handled()
    }

    /// Whether each prediction query skips candidates whose character count exceeds the queried unit count (default off;
    /// docs/spec/prediction.md §3.3, §7). Recomputes the prediction row when the composition is non-empty and prediction is
    /// on; otherwise only remembers `on`. Returns the snapshot.
    pub fn set_candidate_length_cap(&mut self, on: bool) -> Result<Output, EngineError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `cand_len_cap` is read by the row and the row may stay; an owed row is computed first
        self.setting_changed();
        self.cand_len_cap = on;
        if self.layout == Layout::Flypy {
            if !self.flypy.raw_buf.is_empty() && self.predict_on {
                return self.refresh_flypy_preserving_selection();
            }
            return self.handled();
        }
        if !self.composition_empty() && self.predict_on {
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("set_candidate_length_cap");
            self.recompute_pred();
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
        }
        self.handled()
    }

    /// docs/spec/english-mixed.md §17: show the raw keys of an unfinished syllable where English mixing records them.
    /// Returns the snapshot without changing parsing, candidates, prediction work or rerank work. Commit sends what is shown.
    pub fn set_english_raw_preedit(&mut self, on: bool) -> Result<Output, EngineError> {
        self.english_raw_preedit = on;
        self.handled()
    }

    /// docs/spec/english-mixed.md §4.8: the letter of the Shift+letter that opens an English run is lower case (default off). A run already open keeps the setting it
    /// opened with, so the snapshot equals the output before the call.
    pub fn set_english_lower_first(&mut self, on: bool) -> Result<Output, EngineError> {
        self.english_lower_first = on;
        self.handled()
    }

    /// docs/spec/english-mixed.md §4.9: whether an English word of the table takes its official writing (default on). Tokens that are there keep their
    /// text; an open run, its row and Double Pinyin's unconfirmed keys follow at once. Returns the snapshot.
    pub fn set_english_official_case(&mut self, on: bool) -> Result<Output, EngineError> {
        self.set_english_case(|e| std::mem::replace(&mut e.english_official_case, on) != on)
    }

    /// docs/spec/english-mixed.md §4.9: the words that stay as typed although the table has them (default none), as `parse_keep_lower_bulk` reads them; the
    /// list before is overwritten. `None`: not a list, nothing changes. The rest as `set_english_official_case`.
    pub fn set_english_keep_lower(&mut self, words: &[u8]) -> Result<Option<Output>, EngineError> {
        let Ok(mut set) = parse_keep_lower_bulk(words) else { return Ok(None) };
        self.set_english_case(|e| {
            std::mem::swap(&mut e.english_keep_lower, &mut set);
            e.english_keep_lower != set
        })
        .map(Some)
    }

    /// `change` sets one of the two and says whether it is another value now: if so, what shows a writing the setting gave is made again.
    fn set_english_case(&mut self, change: impl FnOnce(&mut Self) -> bool) -> Result<Output, EngineError> {
        self.setting_changed();
        let whole = self.whole_item();
        if !change(self) {
            return self.handled();
        }
        if self.layout == Layout::Flypy {
            if !self.flypy.raw_buf.is_empty() {
                return self.refresh_flypy_preserving_selection();
            }
        } else {
            // A window made with the other writing goes, as Esc closes it: `choose` looks these items up again.
            self.close_english_row_window();
            if self.whole_item() != whole {
                self.cands = None;
            }
        }
        if !(self.run.is_empty() && self.flypy.en_run.is_empty()) {
            self.recompute_pred();
        }
        self.handled()
    }

    /// docs/spec/english-mixed.md §4.4, §4.9: `english_writing` under the setting.
    fn effective_english_writing(&self, typed: &str) -> String {
        if self.keeps_as_typed(&typed.to_ascii_lowercase()) { typed.to_string() } else { english_writing(typed) }
    }

    /// The table's writing of the word `lower` under the setting. Only for what is shown: whether something is an English word is asked of the table itself.
    fn effective_english_table_get(&self, lower: &str) -> Option<&'static str> {
        if self.keeps_as_typed(lower) { None } else { english_table().get(lower).copied() }
    }

    fn keeps_as_typed(&self, lower: &str) -> bool {
        !self.english_official_case || self.english_keep_lower.contains(lower)
    }

    /// The open English run as shown (`run_as_shown`).
    fn run_shown(&self) -> Cow<'_, str> {
        run_as_shown(&self.run, self.run_lower)
    }

    /// An English run that no Shift+letter opened starts with `text`.
    fn open_run(&mut self, text: String) {
        self.run = text;
        self.run_lower = None;
        self.long_run_start = None;
    }

    /// The run goes; its text as shown.
    fn take_run_shown(&mut self) -> String {
        self.long_run_start = None;
        let (run, at) = (std::mem::take(&mut self.run), self.run_lower.take());
        match run_as_shown(&run, at) {
            Cow::Owned(shown) => shown,
            Cow::Borrowed(_) => run,
        }
    }

    /// The run lost letters at its end: the mark goes with its letter.
    fn trim_run_lower(&mut self) {
        self.run_lower = self.run_lower.filter(|&at| at < self.run.len());
        if self.run.is_empty() { self.long_run_start = None; }
    }

    /// zhen-mixed (docs/spec/english-mixed.md §1.1): the switch, default off. Takes effect only with the standard layout and the
    /// abbreviation composer off (`shadow_on`). Off clears the shadow and
    /// keeps an open English run as a token. Returns the snapshot.
    pub fn set_english(&mut self, on: bool) -> Result<Output, EngineError> {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: `english` is read by the row (`digits_active`, so `digit_pred_v`) and the row may stay; an owed row is computed first
        self.english = on;
        self.setting_changed();
        if self.layout == Layout::Flypy {
            if !on {
                self.clear_pred();
                if !self.flypy.en_run.is_empty() {
                    self.flypy_end_run();
                }
            }
            if !self.flypy.raw_buf.is_empty() {
                return self.refresh_flypy_preserving_selection();
            }
            return self.handled();
        }
        if !on {
            let flushed = self.digit_flush()?; // docs/spec/english-mixed.md §1.1, §11: the buffered digits become tokens
            self.clear_shadow();
            self.close_english_row_window();
            return self.settle_with(flushed);
        }
        self.sync_shadow();
        self.handled()
    }

    /// Fuzzy input (docs/spec/decoder.md §6): `flags` bits 0-3 are the sound pairs (ㄣ/ㄥ, ㄓ/ㄗ, ㄔ/ㄘ, ㄕ/ㄙ), bit 4 the
    /// adjacent-key slips, bit 5 the one-symbol slips (docs/spec/decoder.md §6); default 0, and 0 changes nothing. Bits 4 and 5 only decide whether
    /// `finish_syllable` accepts a syllable the lexicon lacks; a syllable already accepted is decoded whatever the flags say, except that bit 5 changes
    /// which table reads it: when the flags change so that the table reading an accepted syllable changes (bit 5 turned off, or turned on without
    /// bit 4), every such syllable of the composition (not under a fixed word) is first stored as the lexicon reading it is shown as now, so the
    /// composition keeps its text (but for a few syllables, docs/spec/decoder.md §6.4) and one only the old table knew never has no path. Bit 4 turned off with bit 5 off
    /// stores nothing: the composition is read as before to its end (`slips_held`), and new syllables are refused. Recomputes the composition and returns the
    /// snapshot, like `set_demote`; on a decode failure the engine resets itself. Bits above 5 are ignored here (the C ABI refuses them).
    pub fn set_fuzzy(&mut self, flags: u32) -> Result<Output, EngineError> {
        self.setting_changed();
        self.invalidate();
        let new = flags & FUZZY_ALL;
        let (old_eff, new_eff) = (self.effective_fuzzy(), effective_fuzzy_for(self.layout, new));
        let leaves = old_eff & FUZZY_ONE_SYM != 0 && new_eff & FUZZY_ONE_SYM == 0;
        let enters = (old_eff & FUZZY_ONE_SYM == 0 || old_eff & FUZZY_ADJACENT != 0) && new_eff & FUZZY_ONE_SYM != 0 && new_eff & FUZZY_ADJACENT == 0;
        if (leaves || enters) && self.freeze_unknown_syllables(old_eff) {
            self.cands = None;
        }
        // `old_eff` has the bit while it is held, so another change without bit 4 goes on holding it.
        self.slips_held = !(leaves || enters) && old_eff & FUZZY_ADJACENT != 0 && new_eff & FUZZY_ADJACENT == 0;
        self.fuzzy = new;
        self.keep_typable();
        self.clear_pred();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// The flags the decoder, the window and the learning guard read (`effective_fuzzy_for`), with bit 4 while the composition holds it (`slips_held`).
    fn effective_fuzzy(&self) -> u32 {
        effective_fuzzy_for(self.layout, if self.slips_held { self.fuzzy | FUZZY_ADJACENT } else { self.fuzzy })
    }

    /// The learning guard's positions (docs/spec/learning.md §4.5): the syllables of the composition that stand there only because bit 5
    /// accepted them, i.e. no lexicon syllable, no punctuation or English token, no sandhi or neutral one (the position table marks those unaccepted). Never one
    /// the user chose from the window (that rewrites the syllable to the lexicon reading). All false without bit 5, so with the flags 0 and 16 nothing of learning changes.
    fn bit5_unknown(&self) -> Vec<bool> {
        if self.effective_fuzzy() & FUZZY_ONE_SYM == 0 {
            return vec![false; self.syls.len()];
        }
        let t3 = self.t3();
        (0..self.syls.len()).map(|i| !self.is_punct(i) && !self.lex.has_syllable(&self.syls[i]) && !t3.get(i).is_some_and(|p| p.unaccepted)).collect()
    }

    /// A setting takes readings away: a word that is held under a syllable the lexicon lacks is free again, so that the syllable is rewritten with the
    /// others.
    fn let_go_of_shown(&mut self) {
        self.fixed.retain(|f| f.shown_lp.is_none());
    }

    /// After a setting took readings away: a sound that could not be typed any more is not what will be typed again.
    fn keep_typable(&mut self) {
        use crate::tone3::{neutral_single, unaccepted};
        let (lex, sandhi) = (&self.lex, self.tone3 && self.lm.is_some());
        let taken = |s: &str| lex.has_single(s) || (sandhi && (unaccepted(lex, s) || neutral_single(lex, s))) || self.adjacent_accepts(s, 1) || self.one_sym_accepts(s, 1);
        let kept: Vec<(usize, String)> = self.as_typed.iter().filter(|t| t.1.starts_with(PUNCT_PREFIX) || taken(&t.1)).cloned().collect();
        self.as_typed = kept;
    }

    /// `set_fuzzy`'s rewrite: each syllable of the composition the lexicon lacks (not under a fixed word, no punctuation or English token, no sandhi one) is
    /// stored as the lexicon reading the decode under `old_eff` shows it as (`path_readings_with_fuzzy`); one the path does not cover through a table
    /// (a learned word's) falls back to its first adjacent, then one-symbol, alternative. Returns whether a syllable changed.
    fn freeze_unknown_syllables(&mut self, old_eff: u32) -> bool {
        self.let_go_of_shown();
        let t3 = self.t3();
        let unknown = |i: usize| {
            !self.fixed.iter().any(|f| f.start <= i && i < f.end) && !self.is_punct(i) && !t3.get(i).is_some_and(|x| x.unaccepted) && !self.lex.has_syllable(&self.syls[i])
        };
        let mut edits: Vec<(usize, String)> = Vec::new();
        for (p, s) in self.path.iter().zip(self.path_starts()) {
            if p.is_punct || !(s..s + p.syllables).any(unknown) {
                continue;
            }
            let used = self.lex.path_readings_with_fuzzy(&self.syls[s..s + p.syllables], [(p.word.as_str(), p.syllables)], &t3[s..s + p.syllables], old_eff);
            for i in (s..s + p.syllables).filter(|&i| unknown(i)) {
                let now = &used[i - s];
                if self.lex.has_syllable(now) {
                    edits.push((i, now.clone()));
                } else if let Some(a) = self.lex.adjacent_alts(now).first().or(self.lex.one_sym_alts(now).first()) {
                    edits.push((i, a.to_string()));
                }
            }
        }
        for (i, to) in &edits {
            self.syls[*i] = to.clone();
        }
        !edits.is_empty()
    }

    /// Third-tone and colloquial sandhi (docs/spec/decoder.md §6.6, §8.7, docs/spec/keys-and-composition.md §3.2): on (the default), `finish_syllable` accepts
    /// an unaccepted syllable and a neutral syllable K takes, the decoder and the window read the sandhi and the neutral source, and the `colloq` rows of the
    /// lexicon are read. Off, the position table is empty and those rows are not read; every unaccepted syllable or neutral tail the composition holds (not
    /// under a fixed word) is stored as its third tone Xˇ, as a window pick rewrites a span to the lexicon reading, any other neutral syllable K took as the
    /// best-scoring of X, Xˊ, Xˇ, Xˋ, and a fixed word only the `colloq` rows have is unfixed, so the composition keeps a path. Recomputes the composition and
    /// returns the snapshot, like `set_fuzzy`; on a decode failure the engine resets itself.
    pub fn set_tone3(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        self.invalidate();
        if self.tone3 && !on {
            // A fixed word only the colloquial rows have under its reading (docs/spec/decoder.md §8.7) is no word of the lexicon read with the switch off: unfixed,
            // so its syllables are free like the rest.
            self.reread = None; // its fixed words are from before this
            self.let_go_of_shown();
            let (syls, lex) = (&self.syls, &self.lex);
            self.fixed.retain(|f| {
                let r = &syls[f.start..f.end];
                lex.has(r, &f.word) || !lex.has_with(r, &f.word, true)
            });
            // The rule reads the syllables as typed: an earlier rewrite to Xˇ must not change whether the previous one rose.
            let orig = self.syls.clone();
            for i in 0..self.syls.len() {
                let s = &orig[i];
                let fixed = self.fixed.iter().any(|f| f.start <= i && i < f.end);
                if fixed {
                    continue;
                }
                // The neutral tail the sandhi rule took (after a second tone) is stored as Xˇ, as before K; any other neutral syllable K took as its best alternative.
                let prev_rises = i.checked_sub(1).is_some_and(|j| orig[j].ends_with('ˊ') && !orig[j].starts_with(PUNCT_PREFIX));
                if crate::tone3::unaccepted(&self.lex, s) || (prev_rises && crate::tone3::unaccepted_tail(&self.lex, s)) {
                    if let Some(t) = crate::tone3::third(s) {
                        self.syls[i] = t;
                    }
                } else if let Some(t) = self.neutral_best(s) {
                    self.syls[i] = t;
                }
            }
        }
        self.tone3 = on;
        self.keep_typable();
        self.clear_pred();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// Whether third-tone sandhi is on (`set_tone3`).
    pub fn tone3(&self) -> bool {
        self.tone3
    }

    /// Whether the colloquial rows are read (docs/spec/decoder.md §8.7): the switch on and a model loaded, as the decoder reads them.
    fn colloq_on(&self) -> bool {
        self.tone3 && self.lm.is_some()
    }

    /// K (docs/spec/keys-and-composition.md §3.2 (2)): for ˙X without a one-syllable entry, the one of X, Xˊ, Xˇ, Xˋ whose best one-syllable entry scores
    /// highest (the earlier one on a tie); `None` when `syl` is no such syllable.
    fn neutral_best(&self, syl: &str) -> Option<String> {
        if !crate::tone3::neutral_single(&self.lex, syl) {
            return None;
        }
        self.best_tone(syl)
    }

    /// The one of X, Xˊ, Xˇ, Xˋ whose best one-syllable entry scores highest, the earlier one on a tie; `None` when none has one.
    fn best_tone(&self, syl: &str) -> Option<String> {
        let top = |t: &String| self.lex.entries(std::slice::from_ref(t)).first().map(|e| e.1);
        let mut best: Option<(f64, String)> = None;
        for t in crate::tone3::four(&format!("{}˙", crate::flypy::strip_tone(syl)))? {
            if let Some(sc) = top(&t).filter(|&sc| best.as_ref().is_none_or(|b| sc > b.0)) {
                best = Some((sc, t));
            }
        }
        best.map(|b| b.1)
    }

    /// The position table of the composition (docs/spec/decoder.md §6.6), the one function the evaluation CLI calls too.
    fn t3(&self) -> Vec<crate::tone3::Pos> {
        crate::tone3::positions(&self.syls, &self.lex, self.tone3)
    }

    /// docs/spec/english-mixed.md §1.1, §1.2, §3.2: the switch "a key over a symbol already in its column is English" (rule 9; default on). Only where
    /// `shadow_on`. Nothing is open that the switch could close: an English run is text and stays. Returns the snapshot.
    pub fn set_english_overwrite(&mut self, on: bool) -> Result<Output, EngineError> {
        self.english_overwrite = on;
        self.setting_changed();
        self.handled()
    }

    /// docs/spec/english-mixed.md §11 as docs/spec/english-mixed.md §1.1, §1.2, §3.2 changes it: the key-order switch (default on) covers the keys out of
    /// column order (rule 9) and the tone key that makes a syllable the lexicon lacks (rule 10). Only where `shadow_on`; an English
    /// run is text and stays. Returns the snapshot.
    pub fn set_english_key_order(&mut self, on: bool) -> Result<Output, EngineError> {
        self.english_key_order = on;
        self.setting_changed();
        self.handled()
    }

    /// docs/spec/english-mixed.md §1.1, §3.2: the reversal guard (default on). On, a key in a column before a filled one goes into its column
    /// (Apple Zhuyin), so trigger (b) never fires; (a) overwrite and (c) are untouched. Returns the snapshot.
    pub fn set_english_reversal_guard(&mut self, on: bool) -> Result<Output, EngineError> {
        self.english_reversal_guard = on;
        self.setting_changed();
        self.handled()
    }

    /// docs/spec/english-mixed.md §1.1, §7.3, §12: opt-in toggle (default off) giving whole-run (`d == 0`) column-reordered closing
    /// digit-row syllables zero reorder penalty (`penalty = 0.0`) when `english_reversal_guard` and `digits_active` are on; `d >= 1`
    /// and late rejoin stay unchanged. Returns the snapshot.
    pub fn set_digit_reorder_zhuyin_first(&mut self, on: bool) -> Result<Output, EngineError> {
        self.digit_reorder_zhuyin_first = on;
        self.setting_changed();
        self.handled()
    }

    /// docs/spec/keys-and-composition.md §9.3: the ASCII state of the shell's per-app Shift toggle. `on` ends what the composition has open, in
    /// order: the window or the row (closed, nothing chosen), the digit run (flushed as `set_english(false)` does), the unfinished
    /// syllable (with English mixing on its shadow keys open the English run, as Shift+letter does; with it off, and under key scheme 1, the
    /// syllable is dropped, as Esc drops it). Without a syllable the run opens with the first
    /// character. `off` ends an open run as a token (no space) and the usual rules return. An empty composition only records the
    /// state. Returns the snapshot (`commit` is what a unit that reaches `MAX_SYLLABLES` sent).
    pub fn set_ascii(&mut self, on: bool) -> Result<Output, EngineError> {
        self.setting_changed();
        if self.ascii == on {
            return self.handled();
        }
        self.ascii = on;
        if on {
            // docs/spec/english-mixed.md §4.8: from here the run takes keys as typed, so what is shown becomes its text.
            self.run = self.take_run_shown();
            self.flypy.en_run = self.flypy.take_en_run_shown();
        }
        if self.layout == Layout::Flypy {
            if on {
                self.backtick_leader = false;
                self.punct_popup = None;
                self.cands = None;
                self.clear_pred();
                if !self.flypy.raw_buf.is_empty() {
                    let trailing = self.flypy_confirm_decoded_and_take_trailing();
                    if self.english {
                        for ch in trailing.chars() {
                            self.flypy_run_push(ch);
                        }
                    }
                }
            } else if !self.flypy.en_run.is_empty() {
                self.flypy_end_run();
            }
            return self.handled();
        }
        if self.layout == Layout::Pinyin {
            if on {
                self.punct_popup = None;
                self.pinyin.collapse_cands();
            }
            return self.handled();
        }
        if on {
            self.backtick_leader = false;
            if self.cands.as_ref().is_some_and(|c| c.sym != 0) {
                self.cands = None;
            }
        }
        if !on {
            return self.settle_run();
        }
        // Where the ASCII state is not available (Eten, abbreviation composer) the engine keeps no English run in a composition: only the
        // state is recorded, the composition stays as it is and the ASCII branch of `dispatch_key` does not apply (the shell sends the
        // composition first, docs/spec/keys-and-composition.md §9.2).
        if !self.ascii_on() {
            return self.handled();
        }
        self.cands = None;
        self.clear_pred();
        // Key scheme 1 drops the unfinished syllable, as Microsoft's lone Shift does and rule 2n for Shift+letter (docs/spec/keys-and-composition.md §9.3):
        // digit-row keys that show only one (`drun_is_s1`) too, so their run goes here, before it would make them digits.
        let ms = self.key_scheme == 1;
        if ms && self.drun_is_s1() {
            self.drun = None;
        }
        let (commit, _) = self.digit_flush()?;
        self.cap = None; // a settings call: no key takes it
        if self.pend.iter().any(Option::is_some) {
            // English mixing off: there is no key record, and the unfinished syllable is dropped (docs/spec/keys-and-composition.md §9.3 step 3).
            let mixing = self.shadow_on() && !ms;
            let keep = std::mem::take(&mut self.typed);
            self.clear_pend();
            if mixing {
                self.open_run(keep);
                self.run_ascii = true;
                if self.cursor < self.syls.len() {
                    self.refresh()?;
                }
                self.resettle()?; // a settings call: `cap_after` does not run
            }
        }
        let mut o = self.view(true, String::new());
        o.commit = commit;
        Ok(o)
    }

    /// The syllables of the composition (test and tool hook): what `finish_syllable` stored, or a choice rewrote.
    pub fn syllables(&self) -> &[String] {
        &self.syls
    }

    /// Whether the latest `key()` reverted the unfinished syllable to its raw keys, and which trigger did (tool hook of zhen-revert
    /// docs/spec/english-mixed.md §13.3; the simulator asks after each key and never repeats the rule).
    #[doc(hidden)]
    pub fn english_reverted(&self) -> Option<Revert> {
        self.reverted
    }

    /// Whether the latest `key()` was a tone key that split an English run into an English token and a syllable (tool hook).
    #[doc(hidden)]
    pub fn english_split(&self) -> bool {
        self.split
    }

    /// The shadow in typed order (test and tool hook): the keycaps of the unfinished syllable's symbols.
    #[doc(hidden)]
    pub fn english_shadow(&self) -> String {
        self.shadow_text()
    }

    /// The key record (test and tool hook; docs/spec/english-mixed.md §2): every key of the unfinished syllable in the order typed.
    #[doc(hidden)]
    pub fn english_record(&self) -> &str {
        &self.typed
    }

    /// The Zhuyin replay of `keys` (test hook; docs/spec/english-mixed.md §2): the syllables it completes and the columns left.
    #[doc(hidden)]
    pub fn english_replay(&self, keys: &str) -> Option<(Vec<String>, [Option<char>; 3])> {
        self.replay(keys).map(|r| (r.done, r.pend))
    }

    /// The unfinished syllable's columns, for the typing simulator (tool hook; no letters, no tone).
    #[doc(hidden)]
    pub fn english_columns(&self) -> [Option<char>; 3] {
        self.pend
    }

    /// docs/spec/english-mixed.md §1.2: where the Zhuyin shadow and revert rules run: English mixing on,
    /// standard layout, and the abbreviation composer off.
    fn shadow_on(&self) -> bool {
        self.english && !self.abbr && self.layout == Layout::Standard
    }

    /// docs/spec/keys-and-composition.md §9.3: where the ASCII state is available (`set_ascii(1)` keeps the composition and the ASCII branch of
    /// `dispatch_key`/`dispatch_flypy` applies): the standard layout with the abbreviation composer off, or Flypy (`layout = 2`).
    fn ascii_on(&self) -> bool {
        (!self.abbr && self.layout == Layout::Standard) || self.layout == Layout::Flypy
    }

    fn clear_shadow(&mut self) {
        self.shadow_key = [None; 3];
        self.typed.clear();
        (self.pend_dup, self.pend_rev, self.pend_plain) = (0, false, false);
    }

    /// Where the reverts become possible with a syllable half typed (the switch turned on, the abbreviation composer off), the shadow
    /// catches up with the columns, so that it always matches them (docs/spec/english-mixed.md §2, §3.1): the keycap of a symbol is the one key.
    fn sync_shadow(&mut self) {
        if self.shadow_on() && self.pend_prev.is_empty() {
            for col in 0..3 {
                self.shadow_key[col] = self.pend[col].and_then(|sym| self.layout.key_of_symbol(sym)).map(|k| (k, col as u8));
            }
            self.typed = self.shadow_text(); // docs/spec/english-mixed.md §3.1: the record is what the shadow knows
            (self.pend_dup, self.pend_rev) = (0, false);
        }
    }

    /// The keys of the unfinished syllable in the order typed (zhen-reapply).
    fn shadow_text(&self) -> String {
        let mut keys = self.shadow_key;
        keys.sort_by_key(|e| e.map_or(u16::MAX, |(_, rank)| rank as u16));
        keys.iter().flatten().map(|&(c, _)| c).collect()
    }

    /// `ch` as the entry of column `col`, one after the latest key: a key that replaces a column's key (overwrite off) is the newest,
    /// and the replaced key leaves the record with its symbol.
    fn shadow_entry(shadow: &[Option<Shadow>; 3], ch: char) -> Shadow {
        (ch, shadow.iter().flatten().map(|&(_, r)| r.saturating_add(1)).max().unwrap_or(0))
    }

    /// docs/spec/english-mixed.md §3.1: one Zhuyin key of the unfinished syllable now sits in column `col`.
    fn shadow_push(&mut self, ch: char, col: usize) {
        if self.shadow_on() {
            self.shadow_key[col] = Some(Self::shadow_entry(&self.shadow_key, ch));
            if self.typed.len() < ENGLISH_RECORD_MAX {
                self.typed.push(ch);
            }
        }
    }

    /// docs/spec/english-mixed.md §2 (Zhuyin replay): what `keys` make when typed from nothing with English mixing off: a Zhuyin key
    /// goes into its column (replacing what is there), a tone key completes the syllable when the lexicon has it and is ignored
    /// otherwise (rule 10; no adjacent-key acceptance). The shadow and the key record are those of the syllable left unfinished.
    /// `None`: a character that is neither (an upper-case letter, any other character), or a tone key before any Zhuyin key.
    fn replay(&self, keys: &str) -> Option<Replay> {
        let mut r = Replay::default();
        for ch in keys.chars() {
            if let Some((col, sym)) = Layout::Standard.symbol_of(ch) {
                let later = r.pend[col + 1..].iter().any(Option::is_some);
                r.dup += u32::from(r.shadow[col].is_some_and(|(key, _)| key == ch));
                r.rev |= r.pend[col].is_none() && later && self.english_key_order && self.english_reversal_guard;
                r.shadow[col] = Some(Self::shadow_entry(&r.shadow, ch));
                r.pend[col] = Some(sym);
                if r.typed.len() < ENGLISH_RECORD_MAX {
                    r.typed.push(ch);
                }
                continue;
            }
            let tone = Layout::Standard.tone_of(ch)?;
            let mut syl: String = r.pend.iter().flatten().collect();
            if syl.is_empty() {
                if r.done.is_empty() {
                    return None; // on an empty composition a tone key types its mark (rule 22a): not a replay
                }
                continue; // after a completed syllable a tone key does nothing
            }
            syl.push_str(TONE_MARKS[tone]);
            if !self.lex.entries(std::slice::from_ref(&syl)).is_empty() {
                r = Replay { done: std::mem::take(&mut r.done), ..Replay::default() };
                r.done.push(syl);
            }
        }
        Some(r)
    }

    /// docs/spec/english-mixed.md §2 (Chinese item): the one syllable the replay of `keys` makes (unfinished: with tone 1), when it
    /// makes exactly one and the lexicon has it.
    fn replay_chinese(&self, keys: &str) -> Option<String> {
        let r = self.replay(keys)?;
        let rest: String = r.pend.iter().flatten().collect();
        let syl = match (r.done.as_slice(), rest.is_empty()) {
            ([], false) => rest,
            ([one], true) => one.clone(),
            _ => return None,
        };
        (!self.lex.entries(std::slice::from_ref(&syl)).is_empty()).then_some(syl)
    }

    // (`english_writing` is a free function below the impl: the CLI asks it too.)
    /// The writings of an English word, in the order of the window (docs/spec/english-mixed.md §4.4, §5.2): as it stands, then lower case,
    /// Capitalised, UPPER (no repeat).
    fn english_writings(word: &str) -> Vec<String> {
        let lower = word.to_ascii_lowercase();
        let mut title = lower.clone();
        title[..1].make_ascii_uppercase();
        let mut list: Vec<String> = Vec::new();
        for w in [word.to_string(), lower.clone(), title, lower.to_ascii_uppercase()] {
            if !list.contains(&w) {
                list.push(w);
            }
        }
        list
    }

    /// The one place an English token goes in at the cursor: the unfinished syllable and the shadow go. `zh`: the Chinese syllable a
    /// revert remembers (docs/spec/english-mixed.md §3.2), the last item of the token's writings. `verbatim`: `Fixed::en_verbatim`.
    fn put_english(&mut self, reading: String, word: String, zh: Option<String>, verbatim: bool) -> Result<String, EngineError> {
        self.put_english_inner(reading, word, zh, verbatim, false)
    }

    /// `more`: the caller puts the syllables of the same word behind it at once, so the token does not send (as in `insert_token_inner`).
    fn put_english_inner(&mut self, reading: String, word: String, zh: Option<String>, verbatim: bool, more: bool) -> Result<String, EngineError> {
        self.space_english = true;
        self.clear_pend();
        self.pred_dirty = true;
        let commit = self.insert_token_inner(reading, Some(word), zh, false, false, more)?.commit;
        if verbatim {
            // Right before the cursor, unless the composition went out with it.
            if let Some(f) = self.fixed.iter_mut().find(|f| f.end == self.cursor && f.start + 1 == self.cursor) {
                f.en_verbatim = true;
            }
        }
        Ok(commit)
    }

    /// docs/spec/english-mixed.md §5.3: the English token at `at` goes and an English run opens there, holding its text without the last letter (a
    /// one-letter token just goes). The run opens before the removal, so the decode splits at it (docs/spec/english-mixed.md §4.7).
    fn reopen_token(&mut self, at: usize) -> Result<(), EngineError> {
        let typed = english_of(&self.syls[at]).unwrap_or_default();
        let word = self.fixed.iter().find(|f| f.start == at).map_or(typed, |f| f.word.as_str());
        // docs/spec/english-mixed.md §5.3: a writing the table put there goes back to what was typed, so taking a letter and typing
        // it again ends as the first time did (`ChatGPT` reopens as `Chatgp`, never `ChatGP`). Any other text is one the user chose
        // (picked from the list, or typed in the ASCII state): it reopens as it stands and the table leaves it alone when it ends.
        // docs/spec/english-mixed.md §5.7: so does the writing the mixed-word table put there.
        // §4.9: a token the setting left as typed, or one written before the setting changed, is no choice of the user's either. The first test stays for a
        // chosen text (`en_verbatim`) that is the table's writing all the same: it reopens as any other.
        let by_table = word == english_writing(typed) || self.fixed.iter().any(|f| f.start == at && (!f.en_verbatim || f.own.is_some()));
        let mut letters = if by_table { typed.to_string() } else { word.to_string() };
        letters.pop();
        self.open_run(letters);
        self.run_ascii = (self.ascii || !by_table) && !self.run.is_empty();
        // docs/spec/english-mixed.md §5.3: a token with a Chinese item reopens as a run a revert opened.
        self.run_rev = !self.run.is_empty() && self.fixed.iter().any(|f| f.start == at && f.zh.is_some());
        self.revert_point = None;
        self.cursor = at;
        self.remove_syllable(at)?;
        self.pred_dirty = true;
        Ok(())
    }

    /// The first key of a new syllable: rule 14.
    fn start_syllable(&mut self, ch: char, col: usize, sym: char) {
        self.shadow_push(ch, col);
        self.pend[col] = Some(sym);
        self.pred_dirty = true;
    }

    // ---- docs/spec/english-mixed.md §3.2: the reverts ----

    /// The unfinished syllable goes and an English run holding `text` opens at the cursor (the output shows it with the run's
    /// underline). `point`: what the tone moved up brings back (docs/spec/english-mixed.md §4.2), for (c) at a tone key.
    fn revert_to(&mut self, kind: Revert, text: String, point: Option<RevertPoint>) -> Result<Output, EngineError> {
        self.clear_pend();
        self.open_run(text);
        self.run_rev = true;
        self.revert_point = point.map(Box::new);
        self.reverted = Some(kind);
        self.pred_dirty = true;
        if self.cursor < self.syls.len() {
            self.refresh()?; // the run opened in front of units: they decode apart from it (docs/spec/english-mixed.md §4.7)
        }
        Ok(self.view(true, String::new()))
    }

    /// Rule 9 with a trigger (a) or (b): the Zhuyin key `ch` (symbol `sym` for column `col`) does not go into the columns; the
    /// run is the key record and this key (docs/spec/english-mixed.md §3.2).
    fn revert_keys(&mut self, kind: Revert, ch: char) -> Result<Output, EngineError> {
        let text = format!("{}{ch}", self.typed);
        self.revert_to(kind, text, None)
    }

    /// §3.2: exact E rows only. They start with a letter, so a digit-first record cannot match.
    fn known_english_keys(&self, keys: &str) -> bool {
        self.auto_on && self.lm.is_some() && self.auto_table.as_ref().is_some_and(|t| t.has(keys))
    }

    /// The record of the current syllable forgets the keys a tone already closed. Keep the original
    /// spelling only while it could be one word. An interrupted or overlong word cannot restart mid-input.
    fn track_split_word(&mut self, k: Key, start: bool) {
        if start {
            self.split_keys.clear();
            if !self.shadow_on() || !self.auto_on || self.lm.is_none() || self.auto_table.is_none()
                || !k.ch.is_ascii_lowercase() || self.typed.len() != 1 {
                return;
            }
        } else if self.split_keys.is_empty() {
            return;
        }
        if k.kind == KeyKind::Char && k.modifiers == 0 && k.ch.is_ascii_alphanumeric()
            && self.split_keys.len() < ENGLISH_RECORD_MAX {
            self.split_keys.push(k.ch);
        } else {
            self.split_keys.clear();
        }
    }

    /// Rule 10 with trigger (c): a missing syllable or an overwritten literal initial reverts. Space (`tone` 0) needs only
    /// the mixing switch and ends the run at once, so one token comes out; a tone key needs the key-order switch and leaves the run open
    /// with the digit on it. `None`: not reverted, rule 10 ignores the key as it always did.
    fn revert_missing(&mut self, tone: usize) -> Result<Option<Output>, EngineError> {
        if !self.shadow_on() || (tone > 0 && !self.english_key_order) {
            return Ok(None);
        }
        let mut text = self.typed.clone();
        let point = (self.pend, self.shadow_key, text.clone());
        if tone == 0 {
            self.clear_pend();
            self.open_run(text);
            self.run_rev = true;
            self.reverted = Some(Revert::Missing);
            let commit = self.end_run()?;
            return Ok(Some(self.view(true, commit)));
        }
        text.push(TONE_KEYS_STANDARD[tone - 1]);
        self.revert_to(Revert::Missing, text, Some(point)).map(Some)
    }

    /// docs/spec/english-mixed.md §4.2, §4.3, §4.5: a tone key on the open run. The tail syllable of two or more symbols that the tone makes a
    /// lexicon syllable splits the run: the text before it becomes an English token and the tail a syllable. Anything else puts the
    /// digit on the run.
    fn run_tone(&mut self, c: char, tone: usize) -> Result<Output, EngineError> {
        let chars: Vec<char> = self.run.chars().collect();
        let mut tail: Vec<(usize, char)> = Vec::new();
        let mut above = 3;
        for ch in chars.iter().rev() {
            match Layout::Standard.symbol_of(*ch) {
                Some((col, sym)) if col < above && tail.len() < 3 => {
                    tail.push((col, sym));
                    above = col;
                }
                _ => break,
            }
        }
        let syl: String = tail.iter().rev().map(|&(_, sym)| sym).chain(TONE_MARKS[tone].chars()).collect();
        // docs/spec/english-mixed.md §4.2: right after an apostrophe that types `、`, one key is a tail too (`API'g4`).
        let convert = self.run_apostrophe_is_pause();
        let after_pause = convert && tail.len() == 1 && chars.iter().rev().nth(1) == Some(&'\'');
        if (tail.len() < 2 && !after_pause) || self.lex.entries(std::slice::from_ref(&syl)).is_empty() {
            let commit = self.run_push(c)?;
            return Ok(self.view(true, commit));
        }
        // The tail is found in the keys (an upper-case letter is no Zhuyin key); the head is the text shown before it.
        let mut head = self.take_run_shown();
        head.truncate(chars.len() - tail.len()); // a run is ASCII
        // docs/spec/english-mixed.md §4.4, §5.3: the head is a token in its writing, as typed when the run keeps its text (`end_run`).
        let verbatim = std::mem::take(&mut self.run_ascii);
        let (base, writing, pause) = self.finish_run_text(&head, !verbatim, convert);
        self.run_rev = false;
        self.revert_point = None;
        self.split = true;
        if !base.is_empty() {
            self.put_english_inner(format!("{PUNCT_PREFIX}{base}"), writing, None, verbatim, true)?;
        }
        if pause {
            self.put_pause(true)?;
        }
        self.pred_dirty = true;
        let commit = self.insert_token(syl, None, None)?.commit;
        Ok(self.view(true, commit))
    }

    /// docs/spec/english-mixed.md §4.3 (the split at the closing key): the cursor is at the end, the run is upper-case letters U (1 to 16) and then only
    /// Zhuyin keys typed without Shift, it was not typed in the ASCII state nor opened by a revert, and those keys with the closing key (`tone`: 0 Space, 1 to 4 the tone
    /// keys) replay to exactly one syllable of the lexicon that starts a reading of U in the mixed-word table. Then (U, the syllable).
    fn mixed_split(&self, tone: usize) -> Option<(String, String)> {
        let table = self.mixed.as_ref().filter(|_| self.english && !self.run_ascii && !self.run_rev && self.cursor == self.syls.len())?;
        let n = self.run.bytes().take_while(u8::is_ascii_uppercase).count();
        let (u, keys) = self.run.split_at(n);
        if !(1..=16).contains(&n) || keys.is_empty() || !keys.chars().all(|c| Layout::Standard.symbol_of(c).is_some()) {
            return None;
        }
        let syl = match tone {
            0 => self.replay_chinese(keys)?,
            t => {
                let r = self.replay(&format!("{keys}{}", TONE_KEYS_STANDARD[t - 1]))?;
                let [one] = r.done.as_slice() else { return None };
                r.pend.iter().all(Option::is_none).then(|| one.clone())?
            }
        };
        table.starts(u, &syl).then(|| (u.to_string(), syl))
    }

    /// The split `mixed_split` found: U becomes an English token, the syllable a finished syllable behind it, the run closes; the decoder
    /// then has the table's word behind the token as behind any other (`mixed_edges`).
    fn run_split(&mut self, u: String, syl: String, tone: usize) -> Result<Output, EngineError> {
        // docs/spec/english-mixed.md §4.3: the keys as an English word (a tone key that closed the run is one of them, Space is not).
        let mut keys = self.take_run_shown();
        keys.extend((tone > 0).then(|| TONE_KEYS_STANDARD[tone - 1]));
        let lower = keys.to_ascii_lowercase();
        let word = english_table().contains_key(&lower) || self.auto_table.as_ref().is_some_and(|t| t.has(&lower));
        self.run_rev = false;
        self.revert_point = None;
        self.split = true;
        let writing = self.effective_english_writing(&u);
        self.put_english_inner(format!("{PUNCT_PREFIX}{u}"), writing, None, false, true)?;
        let commit = self.insert_token(syl.clone(), None, None)?.commit;
        if word && self.cursor >= 2 {
            if let Some(f) = self.fixed.iter_mut().find(|f| f.end == self.cursor - 1 && f.start + 1 == self.cursor - 1) {
                f.whole = Some((keys, syl));
            }
        }
        Ok(self.view(true, commit))
    }

    // ---- docs/spec/english-mixed.md §5.7: the mixed word in the decoder ----

    /// The English part the syllables from `a` on stand behind: the English token right before `a`; at the composition's start, with a small
    /// model that declares a left length loaded (only then does `left_full` keep a lone letter), the 1 to 16 ASCII letters and digits the text before
    /// the composition ends with, unless they may be the cut-off tail of a longer word.
    fn mixed_english(&self, a: usize) -> Option<String> {
        if a > 0 {
            return english_of(&self.syls[a - 1]).map(str::to_string);
        }
        self.tinylm.as_ref().and_then(|m| m.left_len())?;
        let n = self.left_full.chars().rev().take_while(char::is_ascii_alphanumeric).count();
        let cut = self.left_cut && n == self.left_full.chars().count();
        ((1..=16).contains(&n) && !cut).then(|| last_chars(&self.left_full, n))
    }

    /// docs/spec/decoder.md §4.7, the one rule of the edge: with English mixing on, the stretch `[a, stop)` stands right behind an English part (`mixed_english`;
    /// not behind a token whose mark is dead) and its first syllables are a reading the table has for it: (how many syllables, the row's Han part), one for
    /// every such row. Only a Han part that can stand as a fixed word (a lexicon word under those syllables, or one single-character entry per
    /// syllable) gives an edge, so a later freeze of the path never holds a word the lexicon cannot score.
    fn mixed_edges<'t>(&self, table: &'t MixedTable, capped: &CappedLexicon, a: usize, stop: usize) -> Vec<(usize, &'t str)> {
        let dead = a > 0 && self.fixed.iter().any(|f| f.end == a && f.start + 1 == a && f.mixed.dead);
        let Some(english) = self.mixed_english(a).filter(|_| self.english && !dead) else { return Vec::new() };
        (1..=crate::mixed::MIXED_MAX_SYLLABLES.min(stop - a))
            .filter_map(|k| {
                let r = &self.syls[a..a + k];
                let han = &table.get(&english, r)?[english.len()..];
                let singles = || han.chars().zip(r).all(|(c, s)| self.lex.has(std::slice::from_ref(s), c.encode_utf8(&mut [0; 4])));
                (capped.best_lp_delta(r, han).is_some() || singles()).then_some((k, han))
            })
            .collect()
    }

    /// docs/spec/english-mixed.md §4.4, after every decode and every applied rerank: an English token shows the table's writing of the English part while the
    /// text shown takes a mixed word behind it, and its own text again when it does not. Taken: the word after the token carries the decoder's marker, or
    /// fixed words stand over exactly a row's syllables and show its Han part (the user chose the same word in the window). `path` and `display` follow.
    fn mixed_sync(&mut self) {
        let Some(table) = self.mixed.clone() else { return };
        let (mut at, mut changed) = (0, false);
        for i in 0..self.path.len() {
            let n = self.path[i].syllables;
            let token = self.fixed.iter().position(|f| self.path[i].is_punct && f.start == at && f.end == at + 1 && !f.mixed.dead);
            if let Some((fi, e)) = token.zip(english_of(&self.syls[at])) {
                let row = |k: usize| table.get(e, self.syls.get(at + 1..at + 1 + k)?);
                let marked = self.path.get(i + 1).filter(|w| w.mixed).and_then(|w| row(w.syllables));
                let fixed = || (1..=crate::mixed::MIXED_MAX_SYLLABLES).filter(|_| self.english).filter_map(row).find(|w| self.fixed_show(at + 1, &w[e.len()..]));
                let writing = marked.or_else(fixed).map(|w| w[..e.len()].to_string());
                let f = &mut self.fixed[fi];
                match writing {
                    Some(w) if w != f.word => {
                        let old = std::mem::replace(&mut f.word, w);
                        f.own.get_or_insert(old);
                    }
                    Some(_) => {}
                    None => {
                        if let Some(own) = f.own.take() {
                            f.word = own;
                        }
                    }
                }
                if self.path[i].word != f.word {
                    self.path[i].word = f.word.clone();
                    changed = true;
                }
            }
            at += n;
        }
        if changed {
            // `refresh_lm` builds the display from exactly the strings of `path`.
            self.display = self.path.iter().map(|p| p.word.as_str()).collect();
        }
    }

    /// Fixed words stand over exactly the syllables from `a` that `han` has characters for, and show `han`.
    fn fixed_show(&self, a: usize, han: &str) -> bool {
        let (end, mut text, mut pos) = (a + han.chars().count(), String::new(), a);
        for f in self.fixed.iter().filter(|f| f.start >= a && f.end <= end) {
            if f.start != pos {
                return false;
            }
            text.push_str(&f.word);
            pos = f.end;
        }
        pos == end && text == han
    }

    /// After every key and pick. docs/spec/learning.md §4.3: a pick from the run's row is no longer one once the syllables behind the token are not that
    /// row's reading (Backspace took one). docs/spec/english-mixed.md §4.3: the English word a split took apart (`Fixed::whole`) is kept only while its one
    /// syllable stands behind the token with the cursor at the end.
    fn mixed_sweep(&mut self) {
        let Some(table) = self.mixed.clone() else { return };
        let (n, at_end) = (self.syls.len(), self.cursor == self.syls.len());
        let syls = &self.syls;
        for f in self.fixed.iter_mut() {
            if f.whole.as_ref().is_some_and(|(_, syl)| !(at_end && f.end + 1 == n && syls[f.end] == *syl)) {
                f.whole = None;
            }
            if f.mixed.picked > 0 && !english_of(&syls[f.start]).zip(syls.get(f.end..f.end + f.mixed.picked)).is_some_and(|(e, r)| table.get(e, r).is_some()) {
                f.mixed.picked = 0;
            }
        }
    }

    /// docs/spec/prediction.md §3.5: the English words completions come from (see the field).
    fn english_index(&mut self) -> Arc<EnIndex> {
        if let Some(i) = &self.en_index {
            return i.clone();
        }
        let i = Arc::new(EnIndex::build(english_table().keys().map(String::as_str), self.auto_table.as_deref()));
        self.en_index = Some(i.clone());
        i
    }

    /// Test hook (docs/spec/prediction.md §3.5): false leaves the English completions out of the row of an open run; the mixed words stay.
    #[doc(hidden)]
    pub fn set_english_complete(&mut self, on: bool) {
        self.en_complete = on;
    }

    /// docs/spec/prediction.md §3.5: the row of an open letters-only English run (opened by Shift or by a revert, never in
    /// the ASCII state), with the cursor at the end. First the mixed words when the run was not opened by a revert and is 1 to 16
    /// upper-case letters U: the writings of the table's rows for U, those with a learned `^en:` record first by weight, the rest
    /// by count, then by writing. Then the English words that start with the run's letters and are longer, by count (those without
    /// one last), then by the word. `PREDICT_MAX` items in all, of which the completions get at least three (or all of them, when fewer).
    fn run_row(&mut self) -> Vec<Pred> {
        let u = self.run.clone();
        let letters = (1..=ENGLISH_RUN_MAX).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_alphabetic());
        if !(letters && self.predict_on && self.english && !self.run_ascii && self.cursor == self.syls.len()) {
            return Vec::new();
        }
        self.run_row_for(&u, &self.run_shown().into_owned(), self.cursor)
    }

    /// Matches an open `en_run` shaped `<UPPER><flypy_syllables>` (e.g. `CPvi`, `Kuu`, `Txu`)
    /// against `mixed-words.tsv` (`k == segs.len()`), ordered by `^en:` weight desc, count desc, writing asc.
    fn flypy_en_run_mixed_rows(&self, u: &str, skip_nopredict: bool) -> (usize, Vec<FlypyRunMixedRow>) {
        let Some(table) = self.mixed.as_deref() else {
            return (0, Vec::new());
        };
        let up_len = u.bytes().take_while(u8::is_ascii_uppercase).count();
        if !(1..=16).contains(&up_len) || up_len >= u.len() {
            return (0, Vec::new());
        }
        let tail = &u[up_len..];
        if tail.len() < 2 || tail.len() % 2 != 0 || !tail.bytes().all(|b| b.is_ascii_lowercase() || b == b';') {
            return (0, Vec::new());
        }
        let segs = crate::flypy::segment_with(&self.shuangpin_scheme, tail);
        if segs.is_empty() || !segs.iter().all(crate::flypy::FlySeg::is_full) {
            return (0, Vec::new());
        }
        let prefix = &u[..up_len];
        let key = format!("{EN_PREFIX}{}", prefix.to_ascii_lowercase());
        let learner = self.read_learner();
        let today = if learner.is_none_or(Learner::is_empty) { 0 } else { self.today() };
        let mut out: Vec<FlypyRunMixedRow> = table
            .match_toneless(prefix, &segs, skip_nopredict)
            .into_iter()
            .filter(|m| m.syl_count == segs.len())
            .map(|m| {
                let weight = learner.map_or(0.0, |l| l.en_weight(&key, m.reading, m.writing, today));
                FlypyRunMixedRow {
                    word: m.writing.to_string(),
                    reading: m.reading.to_vec(),
                    count: m.count,
                    weight,
                    key: key.clone(),
                }
            })
            .collect();
        out.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| b.count.cmp(&a.count)).then_with(|| a.word.cmp(&b.word)));
        (up_len, out)
    }

    fn flypy_run_row(&mut self) -> Vec<Pred> {
        let u = self.flypy.en_run.clone();
        let shift = (1..=ENGLISH_RUN_MAX).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_alphabetic()) && u.as_bytes()[0].is_ascii_uppercase();
        if !(shift && self.predict_on && self.english && !self.flypy.en_run_ascii) {
            return Vec::new();
        }
        let start = self.flypy.confirmed.len();
        let (up_len, mixed_matches) = self.flypy_en_run_mixed_rows(&u, true);
        let mut words = self.run_row_for(&u, &self.flypy.en_run_shown().into_owned(), start);
        if up_len == 0 || mixed_matches.is_empty() {
            return words;
        }
        let mut rows: Vec<Pred> = mixed_matches
            .into_iter()
            .map(|m| Pred {
                word: m.word,
                reading: m.reading,
                start,
                weight: m.weight,
                key: m.key,
                from_next: false,
            })
            .collect();
        words.retain(|w| !rows.iter().any(|r| r.word == w.word));
        rows.truncate(PREDICT_MAX - words.len().min(3));
        words.truncate(PREDICT_MAX - rows.len());
        rows.extend(words);
        rows
    }

    /// `run_row` for the letters `u`, typed at unit `start`; `shown` is the same run as shown, which the completions go on from.
    fn run_row_for(&mut self, u: &str, shown: &str, start: usize) -> Vec<Pred> {
        let mut rows: Vec<Pred> = Vec::new();
        if let Some(table) = self.mixed.as_ref().filter(|_| !self.run_rev && u.len() <= 16 && u.bytes().all(|b| b.is_ascii_uppercase())) {
            let key = format!("{EN_PREFIX}{}", u.to_ascii_lowercase());
            let learner = self.read_learner();
            let today = if learner.is_none_or(Learner::is_empty) { 0 } else { self.today() };
            rows = table
                .of_english(u)
                .into_iter()
                .map(|(w, r, _)| Pred { word: w.to_string(), reading: r.to_vec(), start, weight: learner.map_or(0.0, |l| l.en_weight(&key, r, w, today)), key: key.clone(), from_next: false })
                .collect();
            rows.sort_by(|a, b| b.weight.total_cmp(&a.weight)); // stable: `of_english` gives the count order
        }
        let mut words: Vec<Pred> = Vec::new();
        if self.en_complete {
            let index = self.english_index();
            let lower = u.to_ascii_lowercase();
            let mut hits: Vec<(&str, Option<u64>)> = index.completions(&lower).collect();
            // A count of `None` sorts last: `Some(n)` compares above it.
            let order = |a: &(&str, Option<u64>), b: &(&str, Option<u64>)| b.1.cmp(&a.1).then(a.0.cmp(b.0));
            if hits.len() > PREDICT_MAX {
                hits.select_nth_unstable_by(PREDICT_MAX - 1, order);
                hits.truncate(PREDICT_MAX);
            }
            hits.sort_by(order);
            let caps = u.len() >= 2 && u.bytes().take(2).all(|b| b.is_ascii_uppercase());
            words = hits
                .into_iter()
                .map(|(w, _)| {
                    let word = match self.effective_english_table_get(w) {
                        Some(official) => official.to_string(),
                        None if caps => w.to_ascii_uppercase(),
                        None => format!("{shown}{}", w.get(u.len()..).unwrap_or("")),
                    };
                    Pred { word, reading: Vec::new(), start, weight: 0.0, key: EN_WORD_KEY.to_string(), from_next: false }
                })
                .collect();
        }
        rows.truncate(PREDICT_MAX - words.len().min(3));
        words.truncate(PREDICT_MAX - rows.len());
        rows.extend(words);
        rows
    }

    fn flypy_push_mixed_split(
        &mut self,
        orig_prefix: String,
        en_part: &str,
        han_part: &str,
        reading: Vec<String>,
        han_raw: String,
        en_mixed_learn: Option<(String, Vec<String>, String)>,
    ) {
        let mut tok = FlypyConfirmed::english(en_part.to_string(), orig_prefix.clone(), false);
        if en_part != orig_prefix {
            tok.en_own = Some(orig_prefix);
        }
        self.flypy.confirmed.push(tok);
        if !han_part.is_empty() {
            self.flypy.confirmed.push(FlypyConfirmed {
                word: han_part.to_string(),
                reading,
                raw: han_raw,
                displaced: None,
                is_new: false,
                is_single_key: false,
                decoded_parts: Vec::new(),
                displaced_new: Vec::new(),
                is_english: false,
                is_ascii_symbol: false,
                en_verbatim: false,
                en_own: None,
                en_mixed_learn,
            });
        }
    }

    fn flypy_apply_pred(&mut self, p: Pred) -> Result<Output, EngineError> {
        if self.flypy.en_run.is_empty() {
            return self.handled();
        }
        let u = std::mem::take(&mut self.flypy.en_run);
        self.flypy.en_run_ascii = false;
        self.flypy.en_run_lower = None;
        self.clear_pred();
        if p.key == EN_WORD_KEY {
            self.flypy.confirmed.push(FlypyConfirmed::english(p.word.clone(), p.word, false));
            return self.handled();
        }
        if p.key.starts_with(EN_PREFIX) {
            let en_len = p.key.len().saturating_sub(EN_PREFIX.len()).min(p.word.len());
            if let (Some(en_part), Some(han_part)) = (p.word.get(..en_len), p.word.get(en_len..)) {
                let orig_en = u.get(..en_len).unwrap_or(&u).to_string();
                let en_mixed_learn = self.learning.then(|| (p.key, p.reading.clone(), p.word.clone()));
                let han_raw = u.get(en_len..).unwrap_or("").to_string();
                self.flypy_push_mixed_split(orig_en, en_part, han_part, p.reading, han_raw, en_mixed_learn);
            } else {
                self.flypy.confirmed.push(FlypyConfirmed::english(p.word, u, false));
            }
            return self.handled();
        }
        self.handled()
    }

    /// docs/spec/prediction.md §3.5, §5: an English completion of the run's row is chosen (either from the row directly or
    /// from the candidate window opened by Down on the open run). The run/token becomes the English token of that word;
    /// nothing is sent, nothing is learned.
    fn apply_word_pred(&mut self, p: Pred) -> Result<Output, EngineError> {
        if self.run.is_empty() {
            let tok = p.start;
            if !(tok < self.syls.len() && self.cursor == tok + 1 && english_of(&self.syls[tok]).is_some()) {
                return self.handled();
            }
            // CORE-ISSUE445: chosen from the candidate window after Down ended the run as a token at `tok`.
            self.syls[tok] = format!("{PUNCT_PREFIX}{}", p.word);
            self.fixed.retain(|f| !(f.start < tok + 1 && tok < f.end));
            self.fixed.push(Fixed {
                start: tok,
                end: tok + 1,
                word: p.word,
                pre: None,
                key: None,
                pick_keys: Vec::new(),
                zh: None,
                frozen: false,
                split_off: false,
                displaced_new: Vec::new(),
                mixed: MixedMark::default(),
                own: None,
                whole: None,
                from_half_punct: false,
                from_digit_run: false,
                piece: None,
                shown_lp: None,
                en_verbatim: false,
            });
            self.fixed.sort_by_key(|f| f.start);
            self.space_english = true;
            self.clear_pend();
            self.clear_pred();
            self.pred_dirty = false;
            self.refresh()?;
            return self.handled();
        }
        self.open_run(String::new());
        self.run_rev = false;
        self.revert_point = None;
        self.clear_pred();
        let commit = self.put_english(format!("{PUNCT_PREFIX}{}", p.word), p.word, None, false)?;
        self.pred_dirty = false; // as after any row pick: no row until the next key
        Ok(self.view(true, commit))
    }

    /// docs/spec/prediction.md §3.5, §5: an item of the run's row is chosen (either from the row directly or from the
    /// candidate window opened by Down on the open run). The run closes, U becomes an English token, the row's syllables
    /// go in behind it and are decoded as if they had been typed (docs/spec/decoder.md §4.7); nothing is sent. With
    /// learning on the pick is marked for the commit (docs/spec/learning.md §4.3).
    fn apply_mixed_pred(&mut self, p: Pred) -> Result<Output, EngineError> {
        if self.run.is_empty() {
            let tok = p.start;
            let Some(u) = (tok < self.syls.len() && self.cursor == tok + 1)
                .then(|| english_of(&self.syls[tok]))
                .flatten()
                .map(str::to_string)
            else {
                return self.handled(); // the row is the open run's (or its Down window's): without one there is nothing to choose
            };
            // CORE-ISSUE445: chosen from the candidate window after Down ended the run as a token at `tok`.
            self.fixed.retain(|f| !(f.start < tok + 1 && tok < f.end));
            self.fixed.push(Fixed {
                start: tok,
                end: tok + 1,
                word: u,
                pre: None,
                key: None,
                pick_keys: Vec::new(),
                zh: None,
                frozen: false,
                split_off: false,
                displaced_new: Vec::new(),
                mixed: MixedMark::default(),
                own: None,
                whole: None,
                from_half_punct: false,
                from_digit_run: false,
                piece: None,
                shown_lp: None,
                en_verbatim: false,
            });
            self.fixed.sort_by_key(|f| f.start);
            self.space_english = true;
            self.clear_pend();
            self.clear_pred();
        } else {
            let u = std::mem::take(&mut self.run);
            self.run_lower = None;
            self.run_rev = false;
            self.revert_point = None;
            self.clear_pred();
            self.put_english_inner(format!("{PUNCT_PREFIX}{u}"), u, None, false, true)?;
        }
        let k = p.reading.len();
        for syl in p.reading {
            self.insert_token_inner(syl, None, None, false, false, true)?;
        }
        let token = self.cursor.checked_sub(k + 1);
        if let Some(f) = self.fixed.iter_mut().find(|f| self.learning && Some(f.start) == token && f.end == f.start + 1) {
            f.mixed.picked = k;
        }
        // The whole word is in and marked: only now is a composition at `MAX_SYLLABLES` sent, so the word stays in one piece and is learned.
        let commit = if self.syls.len() >= MAX_SYLLABLES { self.take_commit() } else { String::new() };
        self.pred_dirty = false; // as after any row pick: no row until the next key
        Ok(self.view(true, commit))
    }

    // ---- docs/spec/english-mixed.md §4.1: the English run ----

    /// Ends the run: its text becomes an English token at the cursor (reading `PUNCT_PREFIX` + the text as typed). Returns what the unit
    /// that reaches `MAX_SYLLABLES` sent, if it did. The token of a run a revert opened carries the Chinese item of its characters
    /// (docs/spec/english-mixed.md §3.3).
    fn end_run(&mut self) -> Result<String, EngineError> {
        self.clear_pred(); // docs/spec/prediction.md §3.5: the run's row goes with the run, whoever ends it (a key, a setting)
        let convert = self.run_apostrophe_is_pause();
        let shown = self.take_run_shown();
        // docs/spec/english-mixed.md §4.4: the token shows the word's writing; a run typed in the ASCII state stays as typed.
        let verbatim = std::mem::take(&mut self.run_ascii);
        let (word, writing, pause) = self.finish_run_text(&shown, !verbatim, convert);
        self.revert_point = None;
        let zh = if std::mem::take(&mut self.run_rev) { self.replay_chinese(word) } else { None };
        // With a `、` behind it the token does not send by itself: at `MAX_SYLLABLES` the two go out together.
        let commit = self.put_english_inner(format!("{PUNCT_PREFIX}{word}"), writing, zh, verbatim, pause)?;
        if pause { self.put_pause(false) } else { Ok(commit) }
    }

    /// Whether a plain `'` types `、` with the settings as they are (docs/spec/keys-and-composition.md §8.1). The answer is read from the resolvers that type the
    /// mark, never from a list of settings kept here.
    fn plain_apostrophe_is_pause(&self) -> bool {
        if self.ascii {
            return false;
        }
        match self.layout {
            Layout::Flypy => self.flypy_punct('\'', 0, self.key_scheme == 1, false).as_deref() == Some("、"),
            Layout::Standard => {
                !self.fw()
                    && self.key_scheme != 1
                    && self.half_punct_of('\'', 0, true).is_none()
                    && self.punct_of(&PLAIN_PUNCT_2, &PLAIN_PUNCT_1, &PLAIN_PUNCT, '\'') == Some('、')
            }
            _ => false,
        }
    }

    /// docs/spec/english-mixed.md §4.2: an apostrophe at the end of the open run (Zhuyin or Double Pinyin) is a `、` when the run ends. Not in a run that keeps its
    /// text as typed.
    fn run_apostrophe_is_pause(&self) -> bool {
        let verbatim = if self.layout == Layout::Flypy { self.flypy.en_run_ascii } else { self.run_ascii };
        !verbatim && self.plain_apostrophe_is_pause()
    }

    /// The one place that says what an English run holding `shown` ends as: its text without the apostrophe that is a `、` (the token's reading), the writing of that
    /// text, and whether a `、` follows. `apply_writing`: the word table applies (docs/spec/english-mixed.md §4.4, §4.9); `convert_pause`: `run_apostrophe_is_pause`.
    fn finish_run_text<'a>(&self, shown: &'a str, apply_writing: bool, convert_pause: bool) -> (&'a str, String, bool) {
        let base = shown.strip_suffix('\'').filter(|_| convert_pause);
        let text = base.unwrap_or(shown);
        let writing = if apply_writing { self.effective_english_writing(text) } else { text.to_string() };
        (text, writing, base.is_some())
    }

    /// The `、` an apostrophe at the end of a run becomes: the unit rule 2 makes for the key. `more` as in `insert_token_inner`.
    fn put_pause(&mut self, more: bool) -> Result<String, EngineError> {
        Ok(self.insert_token_inner(format!("{PUNCT_PREFIX}、"), Some("、".to_string()), None, false, false, more)?.commit)
    }

    /// docs/spec/english-mixed.md §4.2: Space on a run whose last apostrophe is a `、` with one first-tone syllable of two or three keys behind it, typed in column
    /// order (`API'gj`): where the apostrophe is, and the syllable. One key (`don't`, `I'm`) is never one.
    fn pause_split(&self) -> Option<(usize, String)> {
        if !self.run_apostrophe_is_pause() {
            return None;
        }
        let at = self.run.rfind('\'').filter(|&at| at > 0)?;
        let keys = &self.run[at + 1..];
        if !(2..=3).contains(&keys.len()) {
            return None;
        }
        let mut syl = String::new();
        let mut above = None;
        for ch in keys.chars() {
            let (col, sym) = Layout::Standard.symbol_of(ch).filter(|&(col, _)| above.is_none_or(|a| a < col))?;
            above = Some(col);
            syl.push(sym);
        }
        (!self.lex.entries(std::slice::from_ref(&syl)).is_empty()).then_some((at, syl))
    }

    /// The split `pause_split` found: the text before the apostrophe becomes an English token, then the `、` and the syllable; Space was its first tone.
    fn run_pause_split(&mut self, at: usize, syl: String) -> Result<Output, EngineError> {
        let shown = self.take_run_shown();
        self.run_rev = false;
        self.revert_point = None;
        self.clear_pred();
        self.split = true;
        let (base, writing, _) = self.finish_run_text(&shown[..at], true, false);
        self.put_english_inner(format!("{PUNCT_PREFIX}{base}"), writing, None, false, true)?;
        self.put_pause(true)?;
        self.pred_dirty = true;
        let commit = self.insert_token(syl, None, None)?.commit;
        Ok(self.view(true, commit))
    }

    /// A character on the run; the 33rd ends it and starts the next one. Returns what ending sent, if it sent anything.
    fn run_push(&mut self, c: char) -> Result<String, EngineError> {
        let mut commit = String::new();
        if self.run.len() == ENGLISH_RUN_MAX {
            let long = self.long_run_start;
            commit = self.end_run()?;
            // end_run can send the entire composition at MAX_SYLLABLES. The new chunk still belongs to
            // the same word: keep its spelling verbatim and replay its own keys for the Chinese item.
            if let Some(start) = long {
                self.long_run_start = Some(if commit.is_empty() { start } else { 0 });
                self.run_ascii = true;
                self.run_rev = true;
            }
        }
        self.run.push(c);
        self.run_ascii |= self.ascii;
        self.revert_point = None; // the run was changed: no tone moved up
        Ok(commit)
    }

    /// A setting that ends English mixing (`set_english(false)`, `set_abbreviation(true)`) keeps the run as a token.
    fn settle_run(&mut self) -> Result<Output, EngineError> {
        let commit = if self.run.is_empty() { String::new() } else { self.end_run()? };
        self.cap = None; // a settings call: no key takes it
        Ok(self.view(true, commit))
    }

    /// Shift+letter with English mixing on: the key record (every key is a Zhuyin key, and a run takes all of them, docs/spec/english-mixed.md §4.2) and
    /// `upper` open a run. An open window closes with it.
    fn start_run(&mut self, upper: char) -> Result<Output, EngineError> {
        let keep = std::mem::take(&mut self.typed);
        self.cands = None;
        self.clear_pend();
        self.open_run(keep);
        let commit = self.run_push(upper)?;
        self.run_lower = (self.english_lower_first && !self.ascii).then(|| self.run.len() - 1); // the ASCII state: as typed
        self.pred_dirty = true; // docs/spec/prediction.md §3.5: the run's own row
        if self.cursor < self.syls.len() {
            self.refresh()?; // the run opened in front of units: they decode apart from it (docs/spec/english-mixed.md §4.7)
        }
        Ok(self.view(true, commit))
    }

    /// A run that closed without becoming a token (Esc, Backspace to empty): the composition decodes as one stretch again, since
    /// the split of docs/spec/english-mixed.md §4.7 holds only while the run is open. Nothing to do while letters are left.
    fn run_closed(&mut self) -> Result<(), EngineError> {
        if self.run.is_empty() && !self.syls.is_empty() {
            self.refresh()?;
        }
        Ok(())
    }

    /// docs/spec/english-mixed.md §4.2 (tone moved up): the run is a revert (c) at a tone key, not changed since, and `ch` is a Zhuyin key of a column that revert left
    /// free; when the columns with `ch` and that tone make a syllable of the lexicon, the Zhuyin comes back with `ch` in its column and the tone closes it. `None`
    /// (nothing done) when any of that is not so. Only with the reversal guard on; the caller checks it.
    fn tone_early(&mut self, ch: char) -> Result<Option<Output>, EngineError> {
        let Some((col, sym)) = Layout::Standard.symbol_of(ch) else { return Ok(None) };
        let Some(point) = &self.revert_point else { return Ok(None) };
        let (pend, shadow, record) = &**point;
        let (pend, shadow) = (*pend, *shadow);
        let Some(tone) = self.run.chars().last().and_then(|c| Layout::Standard.tone_of(c)) else { return Ok(None) };
        if pend[col].is_some() || self.run.chars().count() != record.chars().count() + 1 {
            return Ok(None);
        }
        let mut cols = pend;
        cols[col] = Some(sym);
        let mut syl: String = cols.iter().flatten().collect();
        syl.push_str(TONE_MARKS[tone]);
        if self.lex.entries(std::slice::from_ref(&syl)).is_empty() {
            return Ok(None);
        }
        self.open_run(String::new());
        self.run_ascii = false;
        self.run_rev = false;
        self.revert_point = None;
        (self.pend, self.shadow_key) = (pend, shadow);
        self.typed = self.shadow_text(); // the keys a later key replaced are forgotten: the syllable is read as Zhuyin
        self.shadow_push(ch, col);
        self.pend[col] = Some(sym);
        self.finish_syllable(tone, Vec::new(), false).map(Some)
    }

    /// A key while the run is open (docs/spec/english-mixed.md §4.1, §4.2, §4.3, §4.5): letters and the Zhuyin keys that are not letters
    /// go on it, a tone key goes on it or splits it, Backspace and Esc take it off, Space ends it and is eaten, Down under Standard
    /// layout with a non-empty passive prediction row ends it and opens the merged candidate window (docs/spec/prediction.md §5), and every
    /// other key ends it and is then handled as it would be. Esc on a run a revert opened puts the Zhuyin replay of its characters in its place.
    fn run_key(&mut self, k: Key, old: Vec<Pred>) -> Result<Output, EngineError> {
        let m = k.modifiers;
        if self.english_reversal_guard && k.kind == KeyKind::Char && m == 0 {
            if let Some(o) = self.tone_early(k.ch)? {
                return Ok(o);
            }
        }
        // docs/spec/english-mixed.md §4.3: Space or a tone key that closes a syllable of the mixed-word table behind upper-case letters splits the run.
        let closing = match k.kind {
            KeyKind::Space if m == 0 => Some(0),
            KeyKind::Char if m == 0 => Layout::Standard.tone_of(k.ch),
            _ => None,
        };
        if let Some((t, (u, syl))) = closing.and_then(|t| Some((t, self.mixed_split(t)?))) {
            return self.run_split(u, syl, t);
        }
        if k.kind == KeyKind::Char
            && (m == 0 || m == MOD_SHIFT || (self.key_scheme == 1 && m == (MOD_SHIFT | MOD_CAPSLOCK)))
            && k.ch.is_ascii_alphabetic()
        {
            // docs/spec/english-mixed.md §4.2: Shift+letter behind an apostrophe that types `、` starts the next word (`Mac、Windows`).
            if m == MOD_SHIFT && self.run.ends_with('\'') && self.run_apostrophe_is_pause() {
                return self.end_run_then(k);
            }
            let c = if m == MOD_SHIFT { k.ch.to_ascii_uppercase() } else { k.ch.to_ascii_lowercase() };
            if self.fw() && self.key_scheme == 1 && self.ascii && m == MOD_SHIFT {
                let sent = self.end_run()?;
                let p = self.full_ascii_for_scheme(c);
                let mut o = self.insert_punct(p)?;
                o.commit.insert_str(0, &sent);
                return Ok(o);
            }
            let commit = self.run_push(c)?;
            self.pred_dirty = true; // docs/spec/prediction.md §3.5: the run's row follows its letters
            return Ok(self.view(true, commit));
        }
        if k.kind == KeyKind::Char && m == 0 {
            let (symbol, tone) = (Layout::Standard.symbol_of(k.ch).is_some(), Layout::Standard.tone_of(k.ch));
            // docs/spec/english-mixed.md §4.2: so does a Zhuyin or tone key that is no letter.
            if (symbol || tone.is_some()) && self.run.ends_with('\'') && self.run_apostrophe_is_pause() {
                if tone.is_some() && !(self.digits_active() && self.digit_env().is_some()) {
                    // Rule 16 ignores a tone key behind a finished unit (key_scheme != 1 is guaranteed here);
                    // do not re-dispatch into rule 22a (`ˇ`) if ending the run hit MAX_SYLLABLES and emptied syls.
                    let commit = self.end_run()?;
                    return Ok(self.view(true, commit));
                }
                return self.end_run_then(k);
            }
            if symbol || (self.long_run_start.is_some() && tone.is_some()) {
                let commit = self.run_push(k.ch)?;
                return Ok(self.view(true, commit));
            }
            if let Some(tone) = tone {
                return self.run_tone(k.ch, tone);
            }
            // docs/spec/english-mixed.md §4.2: an apostrophe right behind a letter is part of the word (`don't`); what it is at the end of one, `finish_run_text` says.
            if k.ch == '\'' && !self.ascii && !self.fw() && takes_apostrophe(&self.run) {
                let commit = self.run_push('\'')?;
                return Ok(self.view(true, commit));
            }
        }
        match k.kind {
            KeyKind::Backspace => {
                self.run.pop();
                // At a chunk boundary keep the previous 32 keys active. The very next letter or
                // tone digit still belongs to this word, even after deleting the entire last chunk.
                if self.run.is_empty() && self.long_run_start.is_some_and(|start| start < self.cursor) {
                    let at = self.cursor - 1;
                    if let Some(chunk) = english_of(&self.syls[at]) {
                        self.run.push_str(chunk);
                        self.run_lower = None;
                        self.cursor = at;
                        self.remove_syllable(at)?;
                    }
                }
                self.trim_run_lower();
                self.run_ascii &= !self.run.is_empty();
                self.run_rev &= !self.run.is_empty();
                self.revert_point = None;
                self.pred_dirty = true;
                self.run_closed()?;
                self.handled()
            }
            KeyKind::Esc => {
                let text = std::mem::take(&mut self.run);
                self.long_run_start = None;
                self.run_lower = None;
                self.run_ascii = false;
                self.revert_point = None;
                // docs/spec/english-mixed.md §4.5: a run a revert opened becomes the Zhuyin its characters replay to; any other run just goes.
                let replay = if std::mem::take(&mut self.run_rev) { self.replay(&text) } else { None };
                self.pred_dirty = true;
                let mut commit = String::new();
                if let Some(r) = replay {
                    for syl in r.done {
                        commit.push_str(&self.insert_token(syl, None, None)?.commit); // rule 10
                    }
                    (self.pend, self.shadow_key, self.typed) = (r.pend, r.shadow, r.typed);
                    // docs/spec/english-mixed.md §16.1: Esc asked for the Zhuyin; the closing key of the syllable it left unfinished is not a decision point.
                    self.pend_plain = self.pend.iter().any(Option::is_some);
                }
                self.run_closed()?;
                Ok(self.view(true, commit))
            }
            KeyKind::Space => {
                if m == 0 {
                    if let Some((at, syl)) = self.pause_split() {
                        return self.run_pause_split(at, syl);
                    }
                    // docs/spec/keys-and-composition.md §4.1.4: with the Space preference set, one press ends the run and types the space (or commits).
                    if let Some(r) = self.pref_space_after_run() {
                        return r;
                    }
                }
                let commit = self.end_run()?;
                Ok(self.view(true, commit))
            }
            KeyKind::Down if m == 0 && self.layout == Layout::Standard && !old.is_empty() => {
                self.end_run_open_candidates(old)
            }
            _ => self.end_run_then(k),
        }
    }

    /// CORE-ISSUE445 (docs/spec/prediction.md §5, docs/spec/english-mixed.md §4.2): under Standard layout, Down on an
    /// open English run with a non-empty prediction row ends the run into an English token and opens the candidate
    /// window carrying `[rows..., deduped english_writings..., zh?]` with item 0 selected.
    fn end_run_open_candidates(&mut self, mut rows: Vec<Pred>) -> Result<Output, EngineError> {
        let commit = self.end_run()?;
        self.pred_dirty = false;
        if self.cursor == 0 || english_of(&self.syls[self.cursor - 1]).is_none() {
            return Ok(self.view(true, commit));
        }
        let touching = self.cursor - 1;
        for p in &mut rows {
            p.start = touching;
        }
        self.open_english_run_candidates(touching, rows);
        Ok(self.view(true, commit))
    }

    /// Ends the run, then handles `k` on what is left; what ending sent goes first in this output. Enter that ended a run which
    /// sent everything stops there.
    fn end_run_then(&mut self, k: Key) -> Result<Output, EngineError> {
        let commit = self.end_run()?;
        if k.kind == KeyKind::Enter && !commit.is_empty() && self.syls.is_empty() {
            return Ok(self.view(true, commit));
        }
        // The row is recomputed now, before the key: `pred_dirty` would overwrite the candidates this key may open (Down).
        self.pred_dirty = false;
        #[cfg(feature = "pred-probe")]
        let pp = self.pred_probe_begin("end_run_then");
        self.recompute_pred();
        #[cfg(feature = "pred-probe")]
        self.pred_probe_end(pp);
        let mut o = self.dispatch(k)?;
        o.commit.insert_str(0, &commit);
        Ok(o)
    }

    /// The output of a key or pick that chose a candidate: the commit of the unit that reaches `MAX_SYLLABLES` (a digit alternative, a row item, a short word), or the
    /// plain snapshot.
    fn chosen(&mut self) -> Result<Output, EngineError> {
        match self.commit_out.take() {
            Some(commit) => Ok(self.view(true, commit)),
            None => self.handled(),
        }
    }

    /// What `set_prediction(false)` and `set_abbreviation(false)` do with two or more unfinished units: they go, the row
    /// with them, as with Esc (which goes through `clear_pend`); the composition, fixed words and cursor stay.
    fn drop_units(&mut self) {
        if !self.pend_prev.is_empty() {
            self.clear_pend();
            self.clear_pred();
        }
    }

    /// docs/spec/prediction.md §6: the abbreviation composer's unit rule runs only with the setting on, the row on (it needs a
    /// model to show) and the cursor at the end of the composition.
    fn abbr_composer(&self) -> bool {
        self.abbr && self.predict_on && self.lm.is_some() && self.cursor == self.syls.len()
    }

    fn clear_pend(&mut self) {
        self.pend = [None; 3];
        self.pend_tone = None;
        self.backtick_leader = false;
        self.pend_prev.clear();
        self.clear_shadow();
    }

    /// Switch the profile (default chat; remembered even before a model is loaded), lazily mapping the target
    /// profile's trigram table if deferred (TRIGRAM-SLIM-2A), recompute the composition and return the snapshot.
    /// If lazy trigram loading fails, returns `EngineError::LoadFailed` and leaves the previous profile and
    /// composition untouched. On a decode failure the engine resets itself.
    pub fn set_profile(&mut self, profile: Profile) -> Result<Output, EngineError> {
        if let Some(st) = &self.lm {
            st.lm.ensure_tri(profile).map_err(|_| EngineError::LoadFailed)?;
        }
        self.setting_changed();
        self.invalidate();
        self.profile = profile;
        self.clear_pred();
        self.close_row_window();
        if let Err(e) = self.refresh() {
            self.clear_all();
            return Err(e);
        }
        self.handled()
    }

    /// Whether the loaded LM currently has `profile`'s trigram table mapped/loaded (`false` if no LM, absent, or still deferred).
    pub fn tri_loaded(&self, profile: Profile) -> bool {
        self.lm.as_ref().is_some_and(|st| st.lm.tri_loaded(profile))
    }

    /// Whether the loaded LM still has `profile`'s trigram table deferred (unopened and unmapped).
    pub fn tri_deferred_pending(&self, profile: Profile) -> bool {
        self.lm.as_ref().is_some_and(|st| st.lm.tri_deferred_pending(profile))
    }

    /// How many times the composition was decoded since the engine was made (a test hook: a key that freezes the head of a long stretch
    /// decodes once more than the same key without the freeze).
    pub fn decodes(&self) -> u64 {
        self.decodes
    }

    /// The frozen fixed words as (first syllable, end, word), in composition order (read-only; docs/spec/keys-and-composition.md §5, §6.3).
    pub fn frozen_words(&self) -> Vec<(usize, usize, String)> {
        self.fixed.iter().filter(|f| f.frozen).map(|f| (f.start, f.end, f.word.clone())).collect()
    }

    /// Where each token of the current best path starts (a word or a punctuation mark), from the composition's start.
    /// `recompute_pred` takes its long starts from it (docs/spec/prediction.md §3.1); public so tests can tell a
    /// decoded word's start from a position inside a word.
    pub fn path_starts(&self) -> Vec<usize> {
        let mut pos = 0;
        self.path
            .iter()
            .map(|pw| {
                let s = pos;
                pos += pw.syllables;
                s
            })
            .collect()
    }

    /// Pattern input (`crate::pattern`, docs/spec/pinyin.md §2): the `PatternIndex` of the lexicon this engine decodes with. Built on first use
    /// and kept; rebuilt when the engine's lexicon changed since (compare the `Arc` by pointer). `None` before a language model is loaded.
    pub fn pattern_index(&mut self) -> Option<Arc<crate::pattern::PatternIndex>> {
        let (lex, cell) = self.pattern_cell()?;
        Some(cell.get_or_init(|| Arc::new(crate::pattern::PatternIndex::new(&lex))).clone())
    }

    /// Decodes pattern input in one pass (`lm::decode_segment_pattern_flagged`) with this engine's lexicon, model, profile scoring,
    /// learning (when `set_learning_read` is on), demotion switch and `BEAM_S1`. Returns up to `nbest` paths as `(text, score)`, best first.
    pub fn decode_pattern(&mut self, units: &[crate::pattern::Unit], nbest: usize) -> Result<Vec<(String, f64)>, EngineError> {
        Ok(self.decode_pattern_paths(units, nbest)?.into_iter().map(|p| (p.text, p.score)).collect())
    }

    /// `decode_pattern` with each path's word segmentation `(word, lp, delta, unit_count)` and learned-boost flag.
    pub(crate) fn decode_pattern_paths(&mut self, units: &[crate::pattern::Unit], nbest: usize) -> Result<Vec<PatternPath>, EngineError> {
        self.decode_pattern_paths_impl(units, nbest, None)
    }

    /// `decode_pattern_paths` reusing composition-scoped span & DP cache `cache`.
    pub(crate) fn decode_pattern_paths_cached(
        &mut self,
        units: &[crate::pattern::Unit],
        nbest: usize,
        cache: &mut crate::lm::PatternDecodeCache,
    ) -> Result<Vec<PatternPath>, EngineError> {
        self.decode_pattern_paths_impl(units, nbest, Some(cache))
    }

    fn decode_pattern_paths_impl(
        &mut self,
        units: &[crate::pattern::Unit],
        nbest: usize,
        cache: Option<&mut crate::lm::PatternDecodeCache>,
    ) -> Result<Vec<PatternPath>, EngineError> {
        let index = self.pattern_index().ok_or(EngineError::LoadFailed)?;
        let st = self.lm.as_ref().ok_or(EngineError::LoadFailed)?;
        let cfg = st.lm.scoring(self.profile);
        let prev = history(&self.left, &st.lm);
        let today = self.today();
        let user = self.read_user();
        let learn = ((self.learning_read && !self.learner.is_empty()) || user.is_some()).then_some(Learn {
            learner: &self.learner,
            before: &self.left,
            after: None,
            today,
            eps_global: self.eps_global,
            sinit: Sinit::Off,
            user,
        });
        let best = match cache {
            Some(c) => crate::lm::decode_segment_pattern_cached(&st.capped, &index, units, &st.lm, cfg, prev, crate::BEAM, learn.as_ref(), self.demote, c),
            None => decode_segment_pattern_flagged(&st.capped, &index, units, &st.lm, cfg, prev, End::Eos, crate::BEAM, learn.as_ref(), self.demote),
        }
        .map_err(|_| EngineError::Internal)?;
        Ok(best
            .into_iter()
            .take(nbest)
            .map(|((score, ws), boosted, readings)| {
                let text = text_of(&ws);
                let words = ws
                    .into_iter()
                    .zip(readings)
                    .map(|((w, lp, delta, syllables, ..), reading)| PatternWord {
                        word: w.to_string(),
                        lp,
                        delta,
                        syllables,
                        reading,
                    })
                    .collect();
                PatternPath { text, score, words, boosted }
            })
            .collect())
    }

    /// Read-only view of engine fields needed by `crate::inspect` without widening field visibility.
    pub(crate) fn inspect_ctx(&self) -> Option<crate::inspect::InspectCtx<'_>> {
        let st = self.lm.as_ref()?;
        Some(crate::inspect::InspectCtx {
            lex: &self.lex,
            lm: &st.lm,
            capped: &st.capped,
            profile: self.profile,
            demote: self.demote,
            learning_read: self.learning_read,
            learner: &self.learner,
            eps_global: self.eps_global,
            today: self.today(),
            user: self.read_user(),
        })
    }

    /// Whether the semantic-rerank learning guard is on.
    pub(crate) fn learn_guard_on(&self) -> bool {
        self.learn_guard
    }

    /// The lexicon words of exactly `units`, each once at its best capped score (boosted by learning where the current context hits a record)
    /// minus its reading's `Unit::AnyOf` penalty, best first, at most `max`.
    pub fn pattern_words(&mut self, units: &[crate::pattern::Unit], max: usize) -> Vec<(String, f64)> {
        self.pattern_words_with_readings(units, max)
            .into_iter()
            .map(|(w, sc, _)| (w, sc))
            .collect()
    }

    /// `pattern_words` also returning the winning toned Bopomofo lexicon reading for each word.
    pub(crate) fn pattern_words_with_readings(&mut self, units: &[crate::pattern::Unit], max: usize) -> Vec<(String, f64, Vec<String>)> {
        if max == 0 {
            return Vec::new();
        }
        let Some(index) = self.pattern_index() else {
            return Vec::new();
        };
        let Some(st) = self.lm.as_ref() else {
            return Vec::new();
        };
        let base = st.capped.base();
        let base_readings = index.matching_scored(base, units, PATTERN_READINGS);
        let learner = (self.learning_read && !self.learner.is_empty()).then_some(&self.learner);
        let mut learned_extra: Vec<(usize, f64)> = Vec::new();
        if let Some(learner) = learner {
            let keys = index.pattern_keys(units);
            if !keys.is_empty() {
                for (syls, rpen) in learner.matching_readings(&keys, units) {
                    let ids = base.ids(&syls);
                    let Some(r) = base.find(&ids) else { continue };
                    if !base_readings.iter().any(|&(br, _)| br == r) && !learned_extra.iter().any(|&(lr, _)| lr == r) {
                        learned_extra.push((r, rpen));
                    }
                }
            }
        }
        let user = self.read_user();
        let today = self.today();
        let user_entries = user
            .map(|u| u.pattern_tried(&self.learner, units, today))
            .unwrap_or_default();
        if base_readings.is_empty() && learned_extra.is_empty() && user_entries.is_empty() {
            return Vec::new();
        }
        let ctx_key = learner.map(|_| record_key(context_key(&self.left), None));
        let syl_names = base.syl_names();
        let span_best_for = |rpen: f64| -> Option<f64> {
            learner?;
            base_readings
                .iter()
                .filter(|&&(_, p)| p <= rpen)
                .map(|&(r, _)| st.capped.reading_best(r))
                .reduce(f64::max)
        };
        let mut user_best_by_reading: HashMap<&[String], f64> = HashMap::new();
        for pt in &user_entries {
            if !pt.past {
                user_best_by_reading
                    .entry(pt.reading)
                    .and_modify(|cur| *cur = cur.max(pt.score))
                    .or_insert(pt.score);
            }
        }
        let mut best: HashMap<String, (f64, Vec<String>)> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut consider = |r: usize, rpen: f64, learned_only: bool| {
            let key: Vec<String> = base.key_of(r).iter().map(|id| syl_names[id as usize].clone()).collect();
            let (eps, hits) = match (learner, &ctx_key) {
                (Some(l), Some(ck)) => {
                    if l.has_reading(&key) {
                        let (lv, ws) = l.lookup(ck, &key, today);
                        let eps = if lv == Level::Global { self.eps_global } else { LEARN_EPS };
                        (eps, ws)
                    } else {
                        (0.0, Vec::new())
                    }
                }
                _ => (0.0, Vec::new()),
            };
            if learned_only && (eps <= 0.0 || hits.is_empty()) {
                return;
            }
            let reading_best = st.capped.reading_best(r);
            let user_best = user_best_by_reading.get(key.as_slice()).copied();
            let boost_base = span_best_for(rpen)
                .into_iter()
                .chain(std::iter::once(reading_best))
                .chain(user_best)
                .reduce(f64::max)
                .unwrap_or(reading_best);
            let range = base.range(r);
            let limit = if eps > 0.0 && !hits.is_empty() { range.len() } else { max };
            for p in range.take(limit) {
                let (w, sc0) = st.capped.cent_entry(p);
                let hit = if eps > 0.0 { hits.iter().find(|&&(hw, _)| hw == w).map(|&(_, wt)| wt) } else { None };
                if learned_only && hit.is_none() {
                    continue;
                }
                let lp = match hit {
                    Some(wt) => sc0.max(boost_base + eps * (wt / (wt + 1.0))),
                    None => sc0,
                };
                let sc = lp - rpen;
                match best.get_mut(w.as_str()) {
                    Some(b) => {
                        if sc > b.0 {
                            *b = (sc, key.clone());
                        }
                    }
                    None => {
                        let ws = w.to_string();
                        order.push(ws.clone());
                        best.insert(ws, (sc, key.clone()));
                    }
                }
            }
        };
        for &(r, rpen) in &base_readings {
            consider(r, rpen, false);
        }
        for &(r, rpen) in &learned_extra {
            consider(r, rpen, true);
        }
        for pt in user_entries {
            let (eps, hits) = match (learner, &ctx_key) {
                (Some(l), Some(ck)) if l.has_reading(pt.reading) => {
                    let (lv, ws) = l.lookup(ck, pt.reading, today);
                    let eps = if lv == Level::Global { self.eps_global } else { LEARN_EPS };
                    (eps, ws)
                }
                _ => (0.0, Vec::new()),
            };
            let hit = if eps > 0.0 { hits.iter().find(|&&(hw, _)| hw == pt.word).map(|&(_, wt)| wt) } else { None };
            if pt.past && hit.is_none() {
                continue;
            }
            let lex_best = base.find(&base.ids(pt.reading)).map(|r| st.capped.reading_best(r));
            let boost_base = span_best_for(pt.pen)
                .into_iter()
                .chain(lex_best)
                .chain(user_best_by_reading.get(pt.reading).copied())
                .chain(std::iter::once(pt.score))
                .reduce(f64::max)
                .unwrap_or(pt.score);
            let lp = match hit {
                Some(wt) => pt.score.max(boost_base + eps * (wt / (wt + 1.0))),
                None => pt.score,
            };
            let sc = lp - pt.pen;
            match best.get_mut(pt.word) {
                Some(b) => {
                    if sc > b.0 {
                        *b = (sc, pt.reading.to_vec());
                    }
                }
                None => {
                    let ws = pt.word.to_string();
                    order.push(ws.clone());
                    best.insert(ws, (sc, pt.reading.to_vec()));
                }
            }
        }
        let mut out: Vec<(String, f64, Vec<String>)> = order
            .into_iter()
            .map(|w| {
                let (sc, r) = best.remove(w.as_str()).unwrap();
                (w, sc, r)
            })
            .collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        out.truncate(max);
        out
    }

    /// Synchronous semantic rerank helper for `Frontend::decode` offline callers (interactive `Layout::Pinyin` uses async `RerankJob`).
    pub fn rerank_pattern(&self, cands: &[(String, f64)]) -> Option<usize> {
        if !self.jobs_on() || cands.len() < 2 {
            return None;
        }
        let model = self.tinylm.as_ref()?;
        let n = cands.len().min(TOPK);
        let top = &cands[..n];
        let texts: Vec<&str> = top.iter().map(|(t, _)| t.as_str()).collect();
        let ng: Vec<f64> = top.iter().map(|(_, sc)| *sc).collect();
        let left = if model.left_len().is_some() { self.left_full.as_str() } else { self.left.as_str() };
        let max_len = texts.iter().map(|c| c.chars().count()).max().unwrap_or(0);
        let key = model.key_for_len(left, max_len);
        let masked: &[bool] = &[];
        let learn = Learning::default();
        let colloquial = self.colloquial.as_deref().filter(|_| colloquial::applies(self.profile, model));
        let lex = self.lm.as_ref().map_or(&self.lex, |st| st.capped.base());
        let owned: Vec<Vec<String>> = texts
            .iter()
            .map(|&c| {
                lex.segment_words(c)
                    .map(|ws| ws.into_iter().map(|(w, _)| w).collect())
                    .unwrap_or_else(|| vec![c.to_string()])
            })
            .collect();
        let words: Vec<Vec<&str>> = owned.iter().map(|ws| ws.iter().map(String::as_str).collect()).collect();
        let broken = self
            .lm
            .as_ref()
            .map(|st| crate::tinylm::broken_curated_counts(&words, |w| st.capped.is_curated(w)))
            .unwrap_or_default();
        let picked = match colloquial {
            Some(co) => model.rerank_colloquial_with_broken(&ng, &texts, &words, &key, co, self.rerank_level, masked, &learn, &broken),
            None => {
                let params = model.params(self.profile, self.rerank_level);
                model.rerank_with_broken(&ng, &texts, &key, params, masked, &learn, &broken)
            }
        };
        let pick = match picked {
            Ok((p, _)) if p < n => p,
            _ => 0,
        };
        Some(pick)
    }

    /// Total score of the current best path as `lm.decode` scores one: every word (fixed words with
    /// their capped `lp_F`) adds `word(λ, previous, w, lp) − δ` (δ: the demotion of the entry, 0 when demotion is off), then `eos` of the last word. Punctuation
    /// splits it into sentences (docs/spec/keys-and-composition.md §8.2): the stretch before it closes with `eos`, the next starts from
    /// `<s>`, and the punctuation itself scores nothing. `None` without a model or without words.
    ///
    /// With the trigram level on (`Lm::scoring`: formal with a table, docs/spec/decoder.md §3.4 (a)-(c)) every term carries two history
    /// words, as the decoder starts and joins its stretches: `before` is the word before `prev`. A sentence start (`<s>` history, after punctuation,
    /// or after an English run) is (`<s>`, `<s>`); the first word after a fixed word is (unknown, that word), so it is scored by the bigram alone;
    /// every other word is (the word before the previous one, the previous one). A learned-boosted word is the exception (the learned-boost exception of docs/spec/decoder.md §3.3):
    /// `word_learned`, no table and no Kneser-Ney, as the decoder scores it; it still becomes the history of the next word. The
    /// open English run (`run_cut`) cuts the composition at the cursor the way `refresh_lm` decodes it: the part on the left closes with `eos`
    /// and the part on the right restarts from (`<s>`, `<s>`), like after punctuation. Only the trigram level does this; without it the run is
    /// not a boundary here (the bigram total has never cut there). `total_score` then equals the top decode score of a single stretch, provided the decoder
    /// adds no reading term (docs/spec/decoder.md §5): it is not in `total_score`, so the equality holds after `set_reading_decode(false)` or with a
    /// capped lexicon built without `with_reading`. The context recurrence gain (docs/spec/decoder.md §4.6) rides in the words'
    /// deltas, so it is in `total_score` and not an exception.
    /// Slice A2 (b'): a stretch that starts from an unknown u (after a fixed word, or from the left context) and holds exactly one word closes
    /// with the bigram: its `eos`, or the transition into the next fixed word, takes u as unknown (`close_u`), as `decode_segment_learned` does.
    pub fn total_score(&self) -> Option<f64> {
        let st = self.lm.as_ref()?;
        let cfg = st.lm.scoring(self.profile);
        let mut memo = TriMemo::default();
        // An optional-pack word is unknown to the model here as in the decoder (docs/spec/decoder.md §2.5); `history()` itself is unchanged.
        let id = |s: &str| st.capped.model_id(&st.lm, s);
        let cut = self.run_cut().filter(|_| st.lm.uses_tri(cfg));
        let today = if self.read_user().is_some() { self.today() } else { 0 };
        // docs/spec/decoder.md §4.3: the first sentence starts from the history word of the left context; `open` is whether
        // the current sentence has a word (the history word is not one, and its own eos is not scored).
        let mut prev = history(&self.left, &st.lm);
        // The word before `prev` for the trigram level (docs/spec/decoder.md §3.4 (a)-(c)), as the decoder starts a stretch:
        // `<s>` after `<s>`, unknown after a real word (a left context or a fixed word supplies one word only).
        let mut before = (prev == "<s>").then_some("<s>");
        let mut total = 0.0;
        let (mut any, mut open) = (false, false);
        let mut at = 0;
        let mut stretch_start = 0usize;
        let mut after_cut = false;
        let stretch_omits_eos = |s_start: usize, s_end: usize, was_after_cut: bool| -> bool {
            !was_after_cut
                && s_start < s_end
                && self.mixed.as_deref().is_some_and(|t| !self.mixed_edges(t, &st.capped, s_start, s_end).is_empty())
        };
        let eos_term = |memo: &mut TriMemo, u: Option<u32>, vid: Option<u32>, s_start: usize, s_end: usize, was_after_cut: bool| -> f64 {
            if stretch_omits_eos(s_start, s_end, was_after_cut) {
                st.lm.decode_eos3_mixed_in(memo, cfg, u, vid)
            } else {
                st.lm.decode_eos3_in(memo, cfg, u, vid)
            }
        };
        // (b') whether the stretch started from an unknown u, and how many decoded words it holds so far; a one-word stretch of that kind closes
        // with u unknown.
        let (mut unknown, mut count) = (before.is_none(), 0usize);
        fn close_u<'a>(before: Option<&'a str>, unknown: bool, count: usize) -> Option<&'a str> {
            if unknown && count == 1 { None } else { before }
        }
        for PathWord { word: w, lp, sinit, is_punct, delta, syllables: n, mixed } in &self.path {
            if cut == Some(at) {
                if open {
                    total += eos_term(&mut memo, close_u(before, unknown, count).and_then(id), id(prev), stretch_start, at, after_cut);
                }
                (before, prev, open, unknown, count) = (Some("<s>"), "<s>", false, false, 0);
                stretch_start = at;
                after_cut = true;
            }
            if *is_punct {
                if open {
                    total += eos_term(&mut memo, close_u(before, unknown, count).and_then(id), id(prev), stretch_start, at, after_cut);
                }
                at += 1;
                (before, prev, open, unknown, count) = (Some("<s>"), "<s>", false, false, 0);
                stretch_start = at;
                after_cut = false;
                continue;
            }
            let n = *n;
            // docs/spec/decoder.md §3.3 (the learned-boost exception): a word the learner boosted (lp above its best capped lp under its reading, the test of
            // `boosted`) was scored by the decoder without the Kneser-Ney substitution; score it the same way here.
            // A word that matched a rule 10 record (`sinit`) is not one of those; its lp is its own entry's (docs/spec/learning.md §7.2, the pool is unlifted).
            // A word of the user is one when its row in the lexicon was raised, or when it has none and was picked in this context.
            let own = |s: &[String]| st.capped.best_lp_with(s, w, self.tone3).or_else(|| self.user_lp(s, w, today));
            let learned = !sinit && self.syls.get(at..at + n).and_then(own).is_some_and(|best| *lp > best);
            // A learned word is scored by P2 alone (no Kneser-Ney substitution, no table), as in the decoder.
            // A fixed word is the right neighbour that closes the stretch before it (`End::Next`), so (b') applies to its term.
            let fixed_here = self.fixed.iter().any(|f| f.start == at);
            let u = if fixed_here { close_u(before, unknown, count) } else { before };
            total += if *mixed {
                *lp + delta // docs/spec/decoder.md §4.7: the edge's whole score (its delta is 0)
            } else if learned {
                st.lm.decode_word_learned_by_id(cfg.lam, id(prev), id(w), *lp)
            } else {
                st.lm.decode_word3_in(&mut memo, cfg, u.and_then(id), id(prev), id(w), *lp)
            } - delta;
            // The stretch after a fixed word starts from (unknown, that word); inside a stretch the history is the last two words.
            before = if fixed_here { None } else { Some(prev) };
            (unknown, count) = if fixed_here { (true, 0) } else { (unknown, count + 1) };
            at += n;
            if fixed_here {
                stretch_start = at;
                after_cut = false;
            }
            (prev, any, open) = (w, true, true);
        }
        any.then(|| {
            if open {
                total + eos_term(&mut memo, close_u(before, unknown, count).and_then(id), id(prev), stretch_start, at, after_cut)
            } else {
                total
            }
        })
    }

    /// docs/spec/c-abi.md §1, reset: Commit returns the composition as shown, unfinished symbols included, like Enter (
    /// docs/spec/keys-and-composition.md §7.1; no learning here); CommitFinished drops the unfinished syllable first; all clear everything.
    pub fn reset(&mut self, mode: ResetMode) -> Output {
        if self.layout == Layout::Flypy {
            return self.reset_flypy(mode);
        }
        if self.layout == Layout::Pinyin {
            return self.pinyin_reset(mode);
        }
        let mode = if mode == ResetMode::CommitFinished {
            self.clear_pend();
            ResetMode::Commit
        } else {
            mode
        };
        // docs/spec/english-mixed.md §7.4: the buffered digits are tokens before the composition is sent (Commit); Discard drops them with the rest.
        let digits = if mode == ResetMode::Commit { self.digit_flush().unwrap_or_default().0 } else { String::new() };
        if mode == ResetMode::Commit && !self.run.is_empty() && !self.run_ascii {
            // docs/spec/english-mixed.md §4.4: an open run goes out in its writing, the text Enter would send (Enter ends the run first).
            let convert = self.run_apostrophe_is_pause();
            let shown = self.take_run_shown();
            let (_, mut text, pause) = self.finish_run_text(&shown, true, convert);
            if pause {
                text.push('、');
            }
            self.run = text;
        }
        self.restore_shown();
        let commit = if mode == ResetMode::Commit { digits + &self.shown().0 } else { String::new() };
        self.clear_all();
        self.view(true, commit)
    }

    pub fn key(&mut self, k: Key) -> Result<Output, EngineError> {
        let r = {
            crate::ph!(KEY);
            self.key_timed(k)
        };
        #[cfg(feature = "phase-timing")]
        crate::phase::key_end();
        r
    }

    fn key_timed(&mut self, mut k: Key) -> Result<Output, EngineError> {
        // docs/spec/keys-and-composition.md §4.1.6: a selection letter is its digit from here on, so every window and row takes it by the digit's own rule.
        if k.kind == KeyKind::Char && k.modifiers == 0 && self.letters_pick() {
            if let Some(n) = SELECT_LETTERS.find(k.ch) {
                k.ch = (b'1' + n as u8) as char;
            }
        }
        // The shell reads the left text only before a key that may start a composition (a character key without modifiers or with Shift alone);
        // other keys start one too (Ctrl+\ on an empty composition). An earlier composition's text, perhaps another app's, went when that one ended
        // (`close_call`), except under a window open on an empty composition: a key there without a `set_left_context` since the last key forgets it.
        if !std::mem::take(&mut self.left_fresh) && self.composition_empty() {
            self.clear_left();
        }
        self.pred_dirty = false;
        self.ld_now = self.last_digits.take();
        self.late_in = self.late.take();
        self.reread_in = self.reread.take();
        self.d_emitted = 0;
        self.d_shown = self.drun.as_ref().map_or(0, |r| r.emitted.len() + r.m);
        self.reverted = None; // the one place the tool hooks are cleared; the key sets them again below
        self.split = false;
        self.noop = false;
        self.eaten = false;
        self.depth = 0;
        let short = self.last_short.take();
        self.ls_now = short.clone();
        let auto = self.last_auto.take();
        self.la_now = auto.clone();
        let chain_before = self.pred_chain;
        (self.auto_point, self.auto_event) = (None, None);
        // docs/spec/learning.md §8.1: `paused` marks a composition with a key handled while learning was off. A key on an empty
        // composition starts a new one (however the last one emptied: commit, Esc, Backspace), so the mark goes first.
        let start = self.composition_empty();
        if start {
            self.paused = false;
            self.barred.clear();
        }
        if !self.learning {
            self.paused = true;
        }
        {
            crate::ph!(CAP);
            self.cap_snapshot();
        }
        let mut r = {
            crate::ph!(DISPATCH);
            self.dispatch(k)
        }
        .and_then(|mut o| {
            crate::ph!(CAP);
            self.cap_after(&mut o).map(|()| o)
        });
        // docs/spec/english-mixed.md §7.4: a key the engine passes on untouched (key-and-composition rule 1, rule 5q: not handled, nothing committed) leaves the late
        // tokens as they were, and so does a key rule 1o ate. Rule 9 put them back itself (`late_keep`); every other key lets them go.
        if matches!(&r, Ok(o) if o.commit.is_empty() && (self.eaten || !o.handled)) {
            self.late = self.late.take().or(self.late_in.take());
        }
        // Rule 1o, eaten: the other reading of the syllable that just closed (docs/spec/english-mixed.md §7.7) stays for the next key too.
        if self.eaten && r.is_ok() {
            self.last_digits = self.last_digits.take().or(self.ld_now.take());
        }
        // docs/spec/english-mixed.md §7.4 "復原": a key that changed nothing leaves the record; every other key that did not put it back lets it go.
        let reread = self.reread_in.take();
        if matches!(&r, Ok(o) if o.commit.is_empty() && (self.noop || self.eaten || !o.handled)) {
            self.reread = self.reread.take().or(reread);
        }
        // docs/spec/english-mixed.md §3.2, §6: a key passed on untouched or marked as a no-op
        // (including an Option key eaten by rule 1o) preserves both the spelling and the short-word mark.
        if matches!(&r, Ok(o) if o.commit.is_empty() && (self.noop || !o.handled)) {
            self.last_short = self.last_short.take().or(short);
            self.last_auto = self.last_auto.take().or(auto);
            self.pred_chain = chain_before;
        } else if let Ok(o) = &r {
            if o.commit.is_empty() {
                self.track_split_word(k, start);
            } else {
                self.split_keys.clear();
            }
        }
        self.mixed_sweep();
        if let Ok(o) = &r {
            self.close_call(!o.commit.is_empty());
        }
        match &mut r {
            Err(_) => self.clear_all(),
            Ok(o) if std::mem::take(&mut self.pred_dirty) => {
                crate::ph!(PRED);
                #[cfg(feature = "pred-probe")]
                let pp = self.pred_probe_begin("key");
                self.refresh_pred(); // docs/spec/prediction.md §12.5: the one call site that is the point of `set_pred_async`
                #[cfg(feature = "pred-probe")]
                self.pred_probe_end(pp);
                (o.candidates, o.selected, o.total) = self.pred_view();
                o.vertical = self.pred_vertical();
            }
            Ok(_) => {}
        }
        r
    }

    /// The core's rerank-job condition (docs/spec/semantic-rerank.md §6.1): the small model is loaded, the switch is on and the demotion table is on.
    fn jobs_on(&self) -> bool {
        self.tinylm.is_some() && self.rerank_on && self.demote
    }

    /// docs/spec/keys-and-composition.md §5.3: the window W of characters a free stretch may hold and the buffer under it: the small model's `ctx - 3` (or
    /// `CAP_WINDOW_NO_MODEL`), and `CAP_BUFFER`, except that a window not wider than the buffer (a model with ctx 19 or less; none is made
    /// and none is tested) freezes down to W itself, there being no room for a buffer. `None`: ctx 3 or less, nothing fits any window.
    fn cap_window(&self) -> Option<(usize, usize)> {
        let w = self.tinylm.as_ref().map_or(Some(CAP_WINDOW_NO_MODEL), |m| m.ctx().checked_sub(3)).filter(|&w| w > 0)?;
        Some((w, if w > CAP_BUFFER { CAP_BUFFER } else { 0 }))
    }

    /// docs/spec/keys-and-composition.md §5.3 step 1: the path and the syllables before a key or pick runs (kept in `self.cap`), only when the key could leave a
    /// free stretch longer than W: the characters shown plus the most one key adds (a prediction pick of the longest word, plus two) pass W.
    /// With the rerank on or off, with or without the small model; the n-gram model gives the path. W is far below `MAX_SYLLABLES`, so the key that
    /// reaches that has one too (`restore_shown`).
    fn cap_snapshot(&mut self) {
        self.forgot.clear();
        self.cap = None;
        if self.cap_window().is_some_and(|(w, _)| self.display.chars().count() + self.max_window_len() + 2 > w) {
            self.keep_shown();
        }
    }

    /// The path and the syllables shown now into `self.cap`, unless the key already keeps what it found.
    fn keep_shown(&mut self) {
        if self.cap.is_some() || self.lm.is_none() || self.syls.is_empty() {
            return;
        }
        self.cap = Some(CapSnap {
            path: self.path.iter().map(|w| (w.word.clone(), w.syllables)).collect(),
            syls: self.syls.clone(),
            generation: self.generation,
            frozen: self.fixed.iter().filter(|f| f.frozen).map(|f| (f.start, f.end)).collect(),
        });
    }

    /// docs/spec/keys-and-composition.md §5.3 steps 3 and 4 for the running key: when it decoded (the generation changed) a non-empty composition, freeze the
    /// head of every free stretch longer than W and decode again. Takes the snapshot, so it runs once per key; the two places that rebuild
    /// the prediction row or the window's rows from a decode (the ⌘⌫ forgets) call it right after their own decode, before the rebuild.
    fn cap_freeze(&mut self) -> Result<bool, EngineError> {
        let Some(snap) = self.cap.take().filter(|s| s.generation != self.generation && !self.syls.is_empty()) else { return Ok(false) };
        if !self.cap_refreeze(&snap) {
            return Ok(false);
        }
        self.refresh()?;
        Ok(true)
    }

    /// The part of `key()` and `pick()` after `dispatch`: `cap_freeze`, and when it froze, rebuild `o` from the new state (`view` with the
    /// key's `handled` and `commit`; the caller adds the prediction row).
    fn cap_after(&mut self, o: &mut Output) -> Result<(), EngineError> {
        let frozen = self.cap_freeze()?;
        if self.resettle()? || frozen {
            let commit = std::mem::take(&mut o.commit);
            *o = self.view(o.handled, commit);
        }
        Ok(())
    }

    /// docs/spec/keys-and-composition.md §5.3 step 3. For every free stretch of the latest decode (`self.free`) of more than W characters: from its start, word
    /// by word (the word across the W - H point too), freeze the words of the path shown before the key until W - H (`CAP_BUFFER`) or fewer
    /// characters are left (counted on the new decode, from the syllable after the last frozen word on). Only words that lie wholly in the
    /// longest common prefix of the syllables before and after the key are frozen, and the freeze stops at the first word that is not, that
    /// lies in a range ⌘⌫ forgot, or that was free before the key and ends less than `CAP_EDGE` syllables before that prefix ends (a word
    /// that was frozen before the key is put back at any distance). Returns whether anything froze.
    fn cap_refreeze(&mut self, snap: &CapSnap) -> bool {
        let Some(st) = self.lm.clone() else { return false };
        let Some((w, buffer)) = self.cap_window() else { return false };
        // The alignment guard of `freeze_outside`, for the path as it was shown (a composition typed before a model was set has none).
        if snap.path.iter().map(|p| p.1).sum::<usize>() != snap.syls.len() || self.path.iter().map(|p| p.syllables).sum::<usize>() != self.syls.len() {
            return false;
        }
        let lcp = snap.syls.iter().zip(&self.syls).take_while(|(a, b)| a == b).count();
        // Characters of the new decode per syllable (a word of m syllables and c characters gives each syllable c / m, the rest to the first).
        let mut chars = vec![0usize; self.syls.len()];
        let mut at = 0;
        for p in &self.path {
            let (m, c) = (p.syllables, p.word.chars().count());
            for j in 0..m {
                chars[at + j] = c / m + usize::from(j < c % m);
            }
            at += m;
        }
        // The old path's words with their syllable ranges.
        let mut old = Vec::with_capacity(snap.path.len());
        let mut at = 0;
        for (word, n) in &snap.path {
            old.push((at, at + n, word));
            at += n;
        }
        let mut frozen = Vec::new();
        for &(from, to) in &self.free {
            let mut left: usize = chars[from..to].iter().sum();
            if left <= w {
                continue;
            }
            let mut next = from;
            while left > w - buffer {
                // The old word that starts here and lies in the stretch and the common prefix.
                let Some(&(a, b, word)) = old.iter().find(|o| o.0 == next) else { break };
                let put_back = snap.frozen.contains(&(a, b));
                let fits = b <= to.min(lcp) && (put_back || b + CAP_EDGE <= lcp) && !self.forgot.iter().any(|&(x, y)| a < y && x < b);
                if !fits || (st.capped.best_lp_delta_with(&self.syls[a..b], word, self.tone3).is_none() && !self.is_user_word(&self.syls[a..b], word)) {
                    break;
                }
                frozen.push(Fixed::frozen(a, b, word.clone()));
                next = b;
                left = chars[next..to].iter().sum();
            }
        }
        let any = !frozen.is_empty();
        self.fixed.extend(frozen);
        self.fixed.sort_by_key(|f| f.start);
        any
    }

    /// docs/spec/keys-and-composition.md §7.1: put the text shown before the key (`self.cap`) back into `path` and `display`. A key can make units and send
    /// within one call (Enter ends an English run or the digits first; the unit that reaches `MAX_SYLLABLES`), and the decodes it makes on the way know
    /// nothing of what the semantic correction had chosen. The key's own units, and a word the user picked, are as decoded now; so is a word shown
    /// before that one word of this decode covers whole together with a unit of the key (§6.4). Every other unit shows what it showed: a unit
    /// has its own characters (`token_width`), so this holds for a word no reading accounts for (fuzzy input) and for one a mark cuts, neither of
    /// which can be fixed. The words and their text only: `path` is left for the learning of the commit.
    fn restore_shown(&mut self) {
        let Some(snap) = self.cap.as_ref().filter(|s| s.generation != self.generation) else { return };
        let (was, now) = (snap.syls.len(), self.syls.len());
        if self.lm.is_none() || snap.path.iter().map(|p| p.1).sum::<usize>() != was || self.path.iter().map(|p| p.syllables).sum::<usize>() != now {
            return;
        }
        // The units the key made stand before the cursor: `[head, now - tail)` now, `[head, was - tail)` before the key.
        let tail = snap.syls.iter().rev().zip(self.syls[self.cursor..].iter().rev()).take_while(|(a, b)| a == b).count();
        let head = snap.syls.iter().zip(&self.syls).take_while(|(a, b)| a == b).count().min(was.min(now) - tail);
        // What each unit shows, in words: (from, to, the word). `None` is a unit of the key.
        let mut shown: Vec<Option<(usize, usize, String)>> = vec![None; now];
        let mut at = 0;
        for (word, n) in &snap.path {
            let (a, b) = (at, at + n);
            at = b;
            let to_now = |i: usize| if i < head { Some(i) } else if i >= was - tail { Some(i + now - was) } else { None };
            if b <= head || a >= was - tail {
                let a = to_now(a).unwrap_or(0);
                shown[a..a + n].fill(Some((a, a + n, word.clone())));
            } else if word.chars().count() == *n {
                // The key's units cut the word: a character each.
                for (i, ch) in (a..b).zip(word.chars()) {
                    if let Some(i) = to_now(i) {
                        shown[i] = Some((i, i + 1, ch.to_string()));
                    }
                }
            }
        }
        let mut at = 0;
        for w in &self.path {
            let (a, b) = (at, at + w.syllables);
            at = b;
            let user = !self.is_punct(a) && self.fixed.iter().any(|f| !f.frozen && f.start == a && f.end == b);
            if user || (a < now - tail && head < b) {
                for i in a..b {
                    if shown[i].as_ref().is_some_and(|&(x, y, _)| user || (a <= x && y <= b)) {
                        shown[i] = None;
                    }
                }
            }
        }
        // The writing of an English token goes with the word behind it (docs/spec/english-mixed.md §4.4, §5.7: `t` and 恤 are T恤). Behind a token shown
        // before the key: a unit as decoded now takes its writing along. Behind one the key made: when the characters put back are not the table's word,
        // the token has the text it had without the table.
        let mut at = 0;
        for w in &self.path {
            let (a, b) = (at, at + w.syllables);
            at = b;
            let Some(i) = a.checked_sub(1).filter(|&i| self.is_punct(i)) else { continue };
            if shown[i].is_some() {
                if shown[a].is_none() {
                    shown[i] = None;
                }
            } else if let Some(own) = self.fixed.iter().find(|f| f.start == i).and_then(|f| f.own.as_ref()) {
                let back = |k: usize| shown[k].as_ref().and_then(|(x, _, word)| word.chars().nth(k - x));
                if (a..b).zip(w.word.chars()).any(|(k, now)| back(k).is_some_and(|c| c != now)) {
                    shown[i] = Some((i, i + 1, own.clone()));
                }
            }
        }
        let mut path: Vec<PathWord> = Vec::with_capacity(self.path.len());
        let mut at = 0;
        for w in &self.path {
            let (a, b) = (at, at + w.syllables);
            at = b;
            if shown[a..b].iter().all(Option::is_none) {
                path.push(w.clone());
                continue;
            }
            let chars: Vec<char> = w.word.chars().collect();
            if chars.len() != b - a && shown[a..b].iter().any(Option::is_none) {
                return; // no character of its own for the unit: as decoded
            }
            for i in a..b {
                let (word, n) = match &shown[i] {
                    // A word cut by a pick of the user's: what is left of it, a character each.
                    Some((x, y, word)) if !shown[*x..*y].iter().all(|s| s.as_ref().is_some_and(|s| (s.0, s.1) == (*x, *y))) => (word.chars().nth(i - x).map(String::from), 1),
                    Some((x, y, word)) => (Some(word.clone()).filter(|_| i == *x), y - x),
                    None => (Some(chars[i - a].to_string()), 1),
                };
                if let Some(word) = word {
                    path.push(PathWord { word, lp: 0.0, sinit: false, is_punct: self.is_punct(i), delta: 0.0, syllables: n, mixed: false });
                }
            }
        }
        self.display = path.iter().map(|w| w.word.as_str()).collect();
        self.path = path;
    }

    /// Every place that empties the row comes through here. docs/spec/prediction.md §12.3: it also ends what was owed (the job in the shell's hands goes
    /// stale) and renews `pred_gen`.
    fn clear_pred(&mut self) {
        self.pred_chain = false;
        self.clear_pred_keep_chain();
    }

    /// Private helper exclusively for `plan_pred` so recomputing/catching-up a chain row preserves `self.pred_chain`.
    fn clear_pred_keep_chain(&mut self) {
        self.pred.clear();
        self.pred_sel = None;
        self.pred_owed = false;
        self.pred_job = None;
        self.pred_gen = next_generation();
        self.pred_live.store(self.pred_gen, std::sync::atomic::Ordering::Relaxed);
    }

    /// docs/spec/macos-shell.md §8.6.4: the output value of a prediction row, 2 when the setting is vertical and
    /// there is a row, else 0. Read from the current setting, not fixed at any time: the row has no opening.
    fn pred_vertical(&self) -> u32 {
        if self.cand_vertical && !self.pred.is_empty() { 2 } else { 0 }
    }

    /// The row as output fields (candidates, selected, total); `columns` and `first` stay 0.
    fn pred_view(&self) -> (Vec<String>, Option<usize>, u32) {
        (self.pred.iter().map(|p| p.word.clone()).collect(), self.pred_sel, self.pred.len() as u32)
    }

    /// Test and tool hook (docs/spec/english-mixed.md §8): the table (shared across engines), or none.
    #[doc(hidden)]
    pub fn set_english_next(&mut self, table: Option<Arc<EnglishTable>>) {
        self.en_table = table;
        self.en_words = None; // the cache belongs to the table
        self.en_cache(); // built now, not at the first key (a table and a model)
        self.clear_pred();
        self.pred_dirty = true;
    }

    /// Test and tool hook: read `english-next.tsv` at `path`; an error message (nothing changes) when it is missing or does not parse.
    #[doc(hidden)]
    pub fn load_english_next(&mut self, path: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("english-next table: cannot read file ({:?})", e.kind()))?;
        self.set_english_next(Some(Arc::new(EnglishTable::parse(&text).map_err(|e| e.to_string())?)));
        Ok(())
    }

    /// docs/spec/english-mixed.md §8: the English token the start `s` follows (one space unit may sit between), lower-cased. The units decide, not the
    /// display: a lexicon word that ends in letters (卡拉OK) is no English token.
    fn english_before(&self, s: usize) -> Option<String> {
        // docs/spec/semantic-rerank.md §5.2: at the composition's start, the English word the text before it ends with (not one that may be
        // cut, starting at the first character of a cut `left_full`).
        if s == 0 {
            return english_tail(&self.left_full).filter(|&(at, _)| !(self.left_cut && at == 0)).map(|(_, kept)| kept.trim_end().to_ascii_lowercase());
        }
        let i = if s > 0 && is_space_unit(&self.syls[s - 1]) { s.checked_sub(2)? } else { s.checked_sub(1)? };
        // docs/spec/decoder.md §6.2: 2-32 letters (a Shift+letter, Space run makes a one-letter token; the table has none).
        english_of(&self.syls[i]).filter(|w| (2..=32).contains(&w.len())).map(str::to_ascii_lowercase)
    }

    /// The best entry of every word the table names, built once per (lexicon, model); `None` without a table or a model.
    fn en_cache(&mut self) -> Option<Arc<EnWords>> {
        let (st, table) = (self.lm.clone()?, self.en_table.clone()?);
        let key = (Arc::as_ptr(&st.capped) as usize, st.lm.identity());
        if let Some(c) = self.en_words.clone().filter(|c| c.key == key) {
            return Some(c);
        }
        #[cfg(test)]
        WORD_TABLES_BUILT.with(|c| c.set((c.get().0, c.get().1 + 1)));
        let c = Arc::new(EnWords { key, words: st.capped.predict_index(&st.lm).digit_words_shared(&table.all_words()) });
        self.en_words = Some(c.clone());
        Some(c)
    }

    /// docs/spec/prediction.md §3.1, §3.3: one `predict` per start (decoded word starts, positions inside words,
    /// the cursor), merged and reordered by what was learned. Plan, compute and apply in this call: the way every call site that
    /// stays synchronous gets its row (docs/spec/prediction.md §12.5).
    /// Empty while off, without a model (except open non-ASCII letters-only English runs, which compute `run_row()` without a
    /// model, docs/spec/prediction.md §3.5), when the cursor is not at the end, or when the candidate window is open.
    fn recompute_pred(&mut self) {
        if let Some(job) = self.plan_pred(false) {
            let r = job.run();
            self.finish_pred(r);
        }
    }

    /// The call sites that may leave the row to a background thread (docs/spec/prediction.md §12.5: `key`, `pick`, `apply_rerank`): with `set_pred_async`
    /// the row is planned now and owed until `apply_pred_job`, else it is computed now, as `recompute_pred` does.
    fn refresh_pred(&mut self) {
        if !self.pred_async {
            return self.recompute_pred();
        }
        if let Some(job) = self.plan_pred(true) {
            self.pred_owed = true;
            self.pred_job = Some(job);
        }
    }

    /// docs/spec/prediction.md §12.4: a row that is still owed is computed now, before anything reads it or changes what it reads. `recompute_pred`
    /// clears the owed flag and renews `pred_gen`, so the job in the shell's hands goes stale.
    fn catch_up_pred(&mut self) {
        if !self.pred_owed {
            return;
        }
        self.pred_catch_ups += 1;
        #[cfg(feature = "pred-probe")]
        let pp = self.pred_probe_begin("catch_up");
        self.recompute_pred();
        #[cfg(feature = "pred-probe")]
        self.pred_probe_end(pp);
    }

    /// O(bucket) learned next-word weights under `key` via `Learner::context_records` (`PRED-CHAIN-2`).
    /// Preserves 2-char `Level::LastChar` matching, deduplicates by `word` keeping max weight, and caps at `PREDICT_MAX`. A word that a pick
    /// cannot type (`fixes_whole`, `fixes_by_character`) is left out: another one would show in its place.
    fn chain_learned_weights(&self, key: &str, today: i64) -> Vec<(Vec<String>, String, f64)> {
        let rk = record_key(key.to_string(), None);
        let mut seen_pairs: HashSet<(&[String], &str)> = HashSet::new();
        let mut found: Vec<(&[String], &str, f64)> = Vec::new();
        for r in self.learner.context_records(&rk) {
            if r.word.is_empty() || !r.word.chars().all(is_han) || r.reading.is_empty() {
                continue;
            }
            if !seen_pairs.insert((r.reading.as_slice(), r.word.as_str())) {
                continue;
            }
            let w = self.learned_weight(key, None, &r.reading, &r.word, today);
            if w > 0.0 {
                found.push((r.reading.as_slice(), r.word.as_str(), w));
            }
        }
        found.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(b.1)).then_with(|| a.0.cmp(b.0)));
        // Best first, so the lexicon is asked only until the row is full.
        let mut out: Vec<(Vec<String>, String, f64)> = Vec::new();
        for (rd, word, w) in found {
            if out.len() == PREDICT_MAX {
                break;
            }
            if out.iter().all(|o| o.1 != word) && (self.fixes_whole(rd, word) || self.fixes_by_character(rd, word)) {
                out.push((rd.to_vec(), word.to_string(), w));
            }
        }
        out
    }

    /// Whether `word` stays when it is fixed over `reading`: the lexicon has it (packs and colloquial readings included), it is a new word with
    /// its record, or the user added it. `refresh_lm` unfixes any other.
    fn fixes_whole(&self, reading: &[String], word: &str) -> bool {
        self.read_learner().is_some_and(|l| l.new_word_day(reading, word).is_some()) || self.lex.has_with(reading, word, self.tone3) || self.is_user_word(reading, word)
    }

    /// Whether the lexicon has every character of `word` under its own syllable. A learned word whose pack is off can still be typed so.
    fn fixes_by_character(&self, reading: &[String], word: &str) -> bool {
        word.chars().count() == reading.len()
            && word.chars().zip(reading).all(|(c, r)| self.lex.has_with(std::slice::from_ref(r), c.encode_utf8(&mut [0; 4]), self.tone3))
    }

    /// The left context the small model orders a row by.
    fn model_left(&self) -> &str {
        if self.tinylm.as_ref().is_some_and(|m| m.left_len().is_some()) { &self.left_full } else { &self.left }
    }

    /// docs/spec/prediction.md §12.1, the plan: everything `recompute_pred` does on the main thread, up to the `predict_*_capped` calls. Clears the row
    /// first (as it always did) and returns the queries as a job, or `None` when there is none to run: the row is then final (empty, or an English run's).
    /// `background`: the job goes to another thread (`refresh_pred` with `set_pred_async`), the only case the small model may order the row (§3.3
    /// step 8); a row computed on the key path (`recompute_pred`, `catch_up_pred`) never runs it.
    fn plan_pred(&mut self, background: bool) -> Option<PredJob> {
        self.clear_pred_keep_chain();
        if self.layout == Layout::Pinyin {
            self.pred_chain = false;
            return None;
        }
        if self.layout == Layout::Flypy {
            self.pred_chain = false;
            if self.punct_popup.is_none() && !self.flypy.en_run.is_empty() {
                self.pred = self.flypy_run_row();
            }
            return None;
        }
        if !self.run.is_empty() {
            self.pred_chain = false;
            #[cfg(feature = "pred-probe")]
            let pt = std::time::Instant::now();
            self.pred = self.run_row(); // docs/spec/prediction.md §3.5
            #[cfg(feature = "pred-probe")]
            self.pred_probe_rec(pred_probe::PredKind::RunRow, pt, false, false);
            return None;
        }
        let n = self.syls.len();
        let (Some(st), true) = (self.lm.clone(), self.predict_on && self.cursor == n && self.cands.is_none() && self.run.is_empty() && self.pend_tone.is_none() && !self.backtick_leader) else {
            self.pred_chain = false;
            return None;
        };
        // Built here, on the key path, as before: the job's thread never builds it.
        let idx = st.capped.predict_index(&st.lm);
        let cfg = st.lm.scoring(self.profile);
        // docs/spec/english-mixed.md §7.6: right behind digits (tokens, or buffered keys that show as digits) the cursor start is read in the digit
        // context (v, D); buffered digits are not syllables, so no start in front of them is queried (choosing one would splice over them).
        let (dv, dcache) = match self.digit_pred_v(&st) {
            Some(v) => (Some(v), self.digit_env().map(|e| e.cache)),
            None => (None, None),
        };
        let dtable = self.digit_table.clone();
        // English before Chinese (docs/spec/english-mixed.md §8): the table and the word cache, only with both, a model, and the prediction on.
        let (etable, ecache) = (self.en_table.clone(), self.en_cache());
        let isolated = self.drun.as_ref().is_some_and(|r| r.m >= 1);
        // The unfinished units in order (one without the abbreviation composer); two or more can only read as an abbreviation.
        let pending: Vec<Vec<char>> =
            self.pend_prev.iter().chain([&self.pend]).map(|u| u.iter().flatten().copied().collect::<Vec<_>>()).filter(|u| !u.is_empty()).collect();
        let multi = pending.len() > 1;
        #[cfg(feature = "pred-probe")]
        self.pred_probe_symbols(pending.iter().map(Vec::len).sum());
        let disp: Vec<char> = self.display.chars().collect();
        let learned = self.learning_read && !self.learner.is_empty();
        let today = self.today();
        let need_weights = background && self.pred_async && self.pred_model && self.jobs_on();
        if self.pred_chain {
            let english_here = etable.as_deref().zip(ecache.as_deref()).filter(|_| dv.is_none()).is_some_and(|(t, _)| {
                self.english_before(n).is_some_and(|w| t.get(&w).is_some())
            });
            let valid_last = matches!(self.layout, Layout::Standard | Layout::Eten)
                && !self.syls.is_empty()
                && pending.is_empty()
                && self.drun.is_none()
                && dv.is_none()
                && !english_here
                && self.path.last().is_some_and(|last| !last.is_punct && !last.word.is_empty() && last.word.chars().all(is_han));
            if valid_last {
                let key = context_key(&format!("{}{}", self.left, self.display));
                let next_weights_vec = if learned { self.chain_learned_weights(&key, today) } else { Vec::new() };
                let last = self.path.last().unwrap();
                let v = last.word.clone();
                let u = self.path.len().checked_sub(2).and_then(|i| {
                    let p = &self.path[i];
                    (!p.is_punct && !p.word.is_empty() && p.word.chars().all(is_han)).then(|| p.word.clone())
                });
                let prev_start = n.saturating_sub(last.syllables);

                #[cfg(feature = "pred-probe")]
                self.pred_probe_query();
                let next_before = if need_weights { format!("{}{}", self.model_left(), self.display) } else { String::new() };
                let next_gate = !next_weights_vec.is_empty();
                let next_limit = if need_weights { PREDICT_CHAIN_MODEL_K } else { PREDICT_MAX };
                let mut qs = vec![PQuery {
                    group: PGroup::Next,
                    start: n,
                    key,
                    shown: String::new(),
                    before: next_before,
                    gate: next_gate,
                    weights: Some(next_weights_vec),
                    call: PCall::NextWord { u, v },
                    units: Vec::new(),
                    mode: Mode::P,
                    limit: next_limit,
                    max_chars: None,
                }];

                if prev_start < n && !(prev_start..n).any(|i| self.is_punct(i)) {
                    let units: Vec<Unit> = self.syls[prev_start..n].iter().filter_map(|y| unit_of_syllable(y)).collect();
                    if units.len() == n - prev_start {
                        #[cfg(feature = "pred-probe")]
                        self.pred_probe_query();
                        let off_at = |i: usize| (0..i).map(|j| self.token_width(j)).sum::<usize>().min(disp.len());
                        let before_long: String = disp[..off_at(prev_start)].iter().collect();
                        let long_key = context_key(&format!("{}{before_long}", self.left));
                        let v_prev = history(if long_key == crate::learn::SENTINEL { "" } else { &long_key }, &st.lm).to_string();
                        let shown: String = disp[off_at(prev_start)..off_at(n)].iter().collect();
                        // O(bucket) gate via `context_records` (never `pred_gate`'s full-table scan).
                        let (long_gate, long_weights) = if !learned {
                            (false, Some(Vec::new()))
                        } else if !self.scan_gate {
                            (true, None)
                        } else {
                            let rk = record_key(long_key.clone(), None);
                            let mut seen_pairs: HashSet<(&[String], &str)> = HashSet::new();
                            let mut table: Vec<(Vec<String>, String, f64)> = Vec::new();
                            for r in self.learner.context_records(&rk) {
                                if r.word.is_empty() || r.reading.is_empty() || !reading_matches_in(&units, &r.reading, Mode::P) {
                                    continue;
                                }
                                if !seen_pairs.insert((r.reading.as_slice(), r.word.as_str())) {
                                    continue;
                                }
                                let w = self.learned_weight(&long_key, None, &r.reading, &r.word, today);
                                if w > 0.0 {
                                    table.push((r.reading.clone(), r.word.clone(), w));
                                }
                            }
                            (!table.is_empty(), Some(table))
                        };
                        let long_limit = if long_gate { PREDICT_SCAN } else { PREDICT_MAX };
                        let long_max_chars = self.cand_len_cap.then_some(units.len());
                        qs.push(PQuery {
                            group: PGroup::Long,
                            start: prev_start,
                            key: long_key,
                            shown,
                            before: String::new(),
                            gate: long_gate,
                            weights: long_weights,
                            call: PCall::General(v_prev),
                            units,
                            mode: Mode::P,
                            limit: long_limit,
                            max_chars: long_max_chars,
                        });
                    }
                }

                // In chain mode, only check `PGroup::Next`'s `before` so punctuation/English/digits before `v` do not suppress TinyLM.
                let model = self
                    .tinylm
                    .clone()
                    .filter(|_| need_weights)
                    .filter(|_| qs[0].before.chars().last().is_none_or(is_han));
                self.pred_live.store(self.pred_gen, std::sync::atomic::Ordering::Relaxed);
                return Some(PredJob {
                    generation: self.pred_gen,
                    st,
                    cfg,
                    dtable,
                    dcache,
                    etable,
                    ecache,
                    plan: Arc::new(PredPlan { qs, epoch: model.as_ref().map_or(0, |m| m.pred_epoch()), model }),
                    live: self.pred_live.clone(),
                    demote: self.demote,
                });
            }
            self.pred_chain = false;
        }
        let off = |i: usize| (0..i).map(|j| self.token_width(j)).sum::<usize>().min(disp.len());
        // One unit reads the same in both modes; only two or more can be an abbreviation.
        let mode = if multi { Mode::PA } else { Mode::P };
        // docs/spec/prediction.md §3.1: the last two path tokens' starts, and the start of every earlier one within `PREDICT_BACK`, far to
        // near. Positions inside words within `PREDICT_BACK` come last, except inside a word the user fixed (`frozen == false`):
        // choosing such an item would take the user's choice (and its pending learn) apart. Inside a frozen word a start is
        // fine (docs/spec/prediction.md §3.1): the pick takes the frozen word apart, which is not the user's choice.
        // Two or more units match nothing that holds a complete syllable (docs/spec/prediction.md §6): only the cursor start is queried.
        let starts = if multi || isolated { Vec::new() } else { self.path_starts() };
        let k = starts.len();
        let long_starts: Vec<usize> =
            starts.iter().enumerate().filter(|&(i, &s)| i + 2 >= k || s + PREDICT_BACK >= n).map(|(_, &s)| s).collect();
        let mid: Vec<usize> = (n.saturating_sub(PREDICT_BACK)..if multi || isolated { 0 } else { n })
            .filter(|&p| !long_starts.contains(&p) && !self.fixed.iter().any(|f| !f.frozen && f.start < p && p < f.end))
            .collect();
        // docs/spec/prediction.md §3.3 step 8: the weights are copied into the plan only when the small model may order this row; every other plan
        // (synchronous mode, the hosts without `set_pred_model`, a row computed on the key path) keeps the gate's early exit and copies nothing.
        // docs/spec/semantic-rerank.md §5.2: the text the small model reads in front of an item, as the rerank jobs take it (`left_full` for a model
        // declaring a left length, else `left`).
        // One start's query, made now (the gate reads the learner, which only the main thread changes); `None` where the start gives no row.
        let query = |s: usize, group: PGroup| -> Option<PQuery> {
            #[cfg(feature = "pred-probe")]
            self.pred_probe_query();
            if (s..n).any(|i| self.is_punct(i)) {
                return None;
            }
            let mut units: Vec<Unit> = self.syls[s..n].iter().filter_map(|y| unit_of_syllable(y)).collect();
            if units.len() != n - s {
                return None;
            }
            units.extend(pending.iter().map(|chars| Unit { chars: chars.clone(), done: false, tone: None }));
            let digits_here = s == n && dv.is_some() && dcache.is_some() && dtable.is_some();
            // docs/spec/semantic-rerank.md §5.2: the English word before the composition gives no row of its own on an empty composition
            // (today the same start returns nothing below: no units and no English token).
            if s == 0 && units.is_empty() && !digits_here {
                return None;
            }
            // The digit context goes first (docs/spec/english-mixed.md §8).
            let english = etable.as_deref().zip(ecache.as_deref()).filter(|_| !digits_here).and_then(|(t, _)| {
                let w = self.english_before(s)?;
                t.get(&w)?;
                Some(w)
            });
            if units.is_empty() && !digits_here && english.is_none() {
                return None;
            }
            let before: String = disp[..off(s)].iter().collect();
            let key = context_key(&format!("{}{before}", self.left));
            let v = history(if key == crate::learn::SENTINEL { "" } else { &key }, &st.lm).to_string();
            let shown: String = disp[off(s)..off(n)].iter().collect();
            // A start no record can match scans 9 and weighs nothing: its row is the slice-1 one, cheaper.
            // New-word records are no context record (docs/spec/learning.md §8.3): they never open the wider scan.
            let (gate, weights) = self.pred_gate(learned, &key, &units, mode, today, need_weights);
            let limit = if gate { PREDICT_SCAN } else { PREDICT_MAX };
            let max_chars = self.cand_len_cap.then_some(units.len());
            let call = match english {
                _ if digits_here => PCall::Digits(dv.clone().unwrap_or_default()),
                Some(word) => PCall::English(word, v),
                None => PCall::General(v),
            };
            let before = if need_weights { format!("{}{before}", self.model_left()) } else { String::new() };
            Some(PQuery { group, start: s, key, shown, before, gate, weights, call, units, mode, limit, max_chars })
        };
        // Path starts are strictly increasing (every token is at least one position wide), so no start repeats.
        let mut qs: Vec<PQuery> = long_starts.into_iter().filter_map(|s| query(s, PGroup::Long)).collect();
        if pending.is_empty() && dv.is_none() && etable.is_none() {
            // no cursor start
        } else if self.abbr && !pending.is_empty() {
            let digits_here = dv.is_some() && dcache.is_some() && dtable.is_some();
            let english_here = !digits_here
                && etable.as_deref().zip(ecache.as_deref()).and_then(|(t, _)| self.english_before(n).and_then(|w| t.get(&w))).is_some();
            if digits_here || english_here {
                qs.extend(query(n, PGroup::Cursor));
            } else {
                let symbols: Vec<char> = pending.iter().flatten().copied().collect();
                let (cuts, _) = abbr_cuts(&symbols, n, ABBR_MAX_UNITS, MAX_SYLLABLES, |s| idx.has_toneless_syllable(s));
                if cuts.len() <= 1 {
                    qs.extend(query(n, PGroup::Cursor));
                } else {
                    let before: String = disp[..off(n)].iter().collect();
                    let key = context_key(&format!("{}{before}", self.left));
                    let v = history(if key == crate::learn::SENTINEL { "" } else { &key }, &st.lm).to_string();
                    #[cfg(feature = "pred-probe")]
                    self.pred_probe_query(); // the cursor start, queried once per cut below
                    for cut in &cuts {
                        let units: Vec<Unit> = cut.iter().map(|c| Unit { chars: c.chars().collect(), done: false, tone: None }).collect();
                        let mode_c = if units.len() > 1 { Mode::PA } else { Mode::P };
                        let max_chars = self.cand_len_cap.then_some(units.len());
                        // An abbreviation's cuts (up to `ABBR_MAX_CUTS`) never copy weights: the job scores their items as offered.
                        let (gate, weights) = self.pred_gate(learned, &key, &units, mode_c, today, false);
                        let limit = if gate { PREDICT_SCAN } else { PREDICT_MAX };
                        let before = if need_weights { format!("{}{before}", self.model_left()) } else { String::new() };
                        qs.push(PQuery { group: PGroup::Cut, start: n, key: key.clone(), shown: String::new(), before, gate, weights, call: PCall::General(v.clone()), units, mode: mode_c, limit, max_chars });
                    }
                }
            }
        } else {
            qs.extend(query(n, PGroup::Cursor));
        }
        // docs/spec/prediction.md §3.1: the positions inside words come last, far to near.
        qs.extend(mid.into_iter().filter_map(|s| query(s, PGroup::Mid)));
        if qs.is_empty() {
            return None;
        }
        // docs/spec/prediction.md §3.3 step 8: the small model orders the row only in a job planned for another thread (§12; it must not run on the
        // thread that handles keys) of a shell that turned it on (`set_pred_model`), with the correction on, no query in an English word's or a digit's context, and every start's text empty or ending
        // in Han (after English or a digit the model has no Han context to go on).
        let model = self
            .tinylm
            .clone()
            .filter(|_| background && self.pred_async && self.pred_model && self.jobs_on())
            .filter(|_| !qs.iter().any(|q| matches!(q.call, PCall::English(..) | PCall::Digits(..))))
            .filter(|_| qs.iter().all(|q| q.before.chars().last().is_none_or(is_han)));
        self.pred_live.store(self.pred_gen, std::sync::atomic::Ordering::Relaxed);
        Some(PredJob { generation: self.pred_gen, st, cfg, dtable, dcache, etable, ecache, plan: Arc::new(PredPlan { qs, epoch: model.as_ref().map_or(0, |m| m.pred_epoch()), model }), live: self.pred_live.clone(), demote: self.demote })
    }

    /// docs/spec/prediction.md §3.3 steps 2 and 8, one start's gate: whether a record of the learner can match it (a record outside the new-word and
    /// English contexts whose reading matches the units; every record when `scan_gate` is off). Without `need` (the plan's row is not ordered by the
    /// small model, or the start is an abbreviation's cut) this is the gate as it always was, stopping at the first match, and no weights. With it,
    /// the learner's distinct readings are scanned instead (`Learner::by_reading`, each reading tested once), and the weights are the learner's answer
    /// under the start's key for each matching reading: what `learned_weight` gives an item. `None` for the weights when the gate opened without a scan (`scan_gate` off).
    fn pred_gate(&self, learned: bool, key: &str, units: &[Unit], mode: Mode, today: i64, need: bool) -> (bool, Option<Vec<(Vec<String>, String, f64)>>) {
        let matches = |r: &crate::learn::Record| r.context != NEWWORD && !r.context.starts_with(EN_PREFIX) && reading_matches_in(units, &r.reading, mode);
        if !need {
            return (learned && (!self.scan_gate || self.learner.records().iter().any(matches)), None);
        }
        if !learned {
            return (false, Some(Vec::new()));
        }
        if !self.scan_gate {
            return (true, None);
        }
        // Over the learner's index, each distinct reading once: the same readings as a pass over every record, without testing a reading per record.
        let recs = self.learner.records();
        let readings: Vec<&[String]> = self
            .learner
            .by_reading()
            .filter(|(rd, ix)| reading_matches_in(units, rd, mode) && ix.iter().any(|&i| matches(&recs[i])))
            .map(|(rd, _)| rd)
            .collect();
        if readings.is_empty() {
            return (false, Some(Vec::new()));
        }
        let rk = record_key(key.to_string(), None);
        let mut table = Vec::new();
        for rd in readings {
            let (lv, hits) = self.learner.lookup(&rk, rd, today);
            if lv != Level::Global {
                table.extend(hits.into_iter().map(|(w, x)| (rd.to_vec(), w.to_string(), x)));
            }
        }
        (true, Some(table))
    }

    /// docs/spec/prediction.md §12.1, the apply: steps 2 to 7 of docs/spec/prediction.md §3.3 on what the queries returned, which set `self.pred`.
    /// The row's order is decided here, with the learner (`learned_weight`); the job may have run the same steps on the plan's copy of the weights
    /// (`PQuery::weights`) only to choose what to score.
    fn finish_pred(&mut self, r: PredResult) {
        let today = self.today();
        #[cfg(feature = "pred-probe")]
        for (q, &nanos) in r.plan.qs.iter().zip(&r.nanos) {
            let kind = match q.call {
                PCall::Digits(_) => pred_probe::PredKind::Digits,
                PCall::English(..) => pred_probe::PredKind::English,
                PCall::General(_) => pred_probe::PredKind::General,
                PCall::NextWord { .. } => pred_probe::PredKind::NextWord,
            };
            self.pred_probe_push(kind, nanos, q.gate, q.group == PGroup::Cut || q.mode == Mode::PA);
        }
        let weight = |q: &PQuery, h: &PHit| if q.gate { self.learned_weight(&q.key, None, &h.reading, &h.word, today) } else { 0.0 };
        let all = if r.plan.qs.iter().any(|q| q.group == PGroup::Next) {
            assemble_chain_row(&r.plan.qs, &r.hits, r.model.as_ref(), &weight)
        } else {
            let mut row = assemble_row(&r.plan.qs, &r.hits, &weight);
            if let Some(m) = &r.model {
                order_pred_by_model(&mut row, m);
            }
            row
        };
        self.pred = all;
    }


    /// Weight of `word` for `reading` under context `key` (sentence-start key: `next` is the syllable after the word, `None` for a
    /// predicted word, which ends at the cursor) at the exact or last-character level; the global level
    /// counts 0 (docs/spec/learning.md §5.3: it never overrides what the model is sure of).
    fn learned_weight(&self, key: &str, next: Option<&str>, reading: &[String], word: &str, today: i64) -> f64 {
        if !self.learning_read {
            return 0.0;
        }
        let key = record_key(key.to_string(), next);
        match self.learner.lookup(&key, reading, today) {
            (Level::Global, _) => 0.0,
            (_, hits) => hits.iter().find(|h| h.0 == word).map_or(0.0, |h| h.1),
        }
    }

    /// docs/spec/prediction.md §3.4: replace `syls[start..cursor]` by the item's reading, fix the word over it, move the cursor behind
    /// it. With learning on `pre` is `Some("")` (docs/spec/learning.md §4.3): taught at commit like a re-pick, with nothing displaced.
    fn choose_pred(&mut self, i: usize) -> Result<Output, EngineError> {
        let p = self.pred.swap_remove(i);
        self.apply_pred(p, true)
    }

    /// `choose_pred` for an item already taken out of the row (or out of a window that carried the row, docs/spec/prediction.md §5).
    /// `chain` is `true` only for direct prediction-row picks (`choose_pred`), never for picks from inside the candidate window (`choose`).
    fn apply_pred(&mut self, mut p: Pred, chain: bool) -> Result<Output, EngineError> {
        if self.layout == Layout::Flypy {
            return self.flypy_apply_pred(p);
        }
        if p.key == EN_WORD_KEY {
            return self.apply_word_pred(p);
        }
        if p.key.starts_with(EN_PREFIX) {
            return self.apply_mixed_pred(p);
        }
        let digits = self.digit_pre_pick(&mut p)?;
        let mut o = self.apply_pred_at(p, chain)?;
        o.commit.insert_str(0, &digits);
        Ok(o)
    }

    fn apply_pred_at(&mut self, p: Pred, chain: bool) -> Result<Output, EngineError> {
        let Pred { word, reading, start, key, from_next, .. } = p;
        // Zero-key next-word picks of multi-reading words suppress learning so ambiguous readings are not written without user syllables (PRED-CHAIN-2).
        let suppress_multi = from_next
            && self.lm.as_ref().is_some_and(|st| st.capped.predict_index(&st.lm).word_has_multiple_readings(&word));
        let pre = (self.learning && !suppress_multi).then(String::new);
        self.clear_pred();
        self.clear_pend();
        let (m, end) = (reading.len(), self.cursor);
        // docs/spec/keys-and-composition.md §6.3: a row pick keeps the words outside `[start, end)` as shown, as a window re-pick does.
        // Rows exist only with the cursor at the end, so no index right of it moves.
        let frozen = self.freeze_outside(start, end);
        self.fixed.retain(|f| !(f.start < end && start < f.end));
        self.fixed.extend(frozen);
        self.slips_held &= !self.syls.is_empty(); // as in `insert_token_inner`
        self.syls.splice(start..end, reading);
        let fix = |start: usize, end: usize, word: String, pre: Option<String>, key: Option<String>| Fixed { start, end, word, pre, key, pick_keys: Vec::new(), zh: None, frozen: false, split_off: false, displaced_new: Vec::new(), mixed: MixedMark::default(), own: None, whole: None, from_half_punct: false, from_digit_run: false, piece: None, shown_lp: None, en_verbatim: false };
        if m > 1 && !self.fixes_whole(&self.syls[start..start + m], &word) && self.fixes_by_character(&self.syls[start..start + m], &word) {
            // Fixed whole, it would be unfixed and read again as another word. Nothing is taught: the record is the whole word's.
            self.fixed.extend(word.chars().enumerate().map(|(i, c)| Fixed { piece: Some((i, m)), ..fix(start + i, start + i + 1, c.to_string(), None, None) }));
        } else {
            let key = pre.is_some().then_some(key);
            self.fixed.push(fix(start, start + m, word, pre, key));
        }
        self.fixed.sort_by_key(|f| f.start);
        self.cursor = start + m;
        self.refresh()?;
        if self.syls.len() >= MAX_SYLLABLES {
            let commit = self.take_commit();
            return Ok(self.view(true, commit));
        }
        if chain
            && matches!(self.layout, Layout::Standard | Layout::Eten)
            && !self.syls.is_empty()
            && self.cursor == self.syls.len()
            && self.predict_on
            && self.lm.is_some()
        {
            self.pred_chain = true;
            self.pred_dirty = true;
        }
        self.handled()
    }

    /// A pick reads the syllables from `at` on as `reading`; what was typed there is kept.
    fn read_as(&mut self, at: usize, reading: &[String]) {
        for (i, to) in (at..).zip(reading) {
            let was = std::mem::replace(&mut self.syls[i], to.clone());
            if !self.as_typed.iter().any(|t| t.0 == i) {
                self.as_typed.push((i, was));
            }
        }
    }

    /// `as_typed` after the units `[start, end)` went.
    fn cut_as_typed(&mut self, start: usize, end: usize) {
        self.as_typed.retain(|t| !(start..end).contains(&t.0));
        self.as_typed.iter_mut().filter(|t| t.0 >= end).for_each(|t| t.0 -= end - start);
    }

    /// What `f` finds out by changing the composition and decoding it, which is put back.
    fn trial<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (syls, cursor, fixed, as_typed) = (self.syls.clone(), self.cursor, self.fixed.clone(), self.as_typed.clone());
        let (display, path, free, held) = (self.display.clone(), self.path.clone(), self.free.clone(), self.held.clone());
        let (caches, lifted) = (std::mem::take(&mut self.zhuyin_caches), std::mem::take(&mut self.lift_caches));
        let spans = self.unigram_spans.clone();
        let (generation, job) = (self.generation, self.rerank_job.take());
        let counts = (self.guard_skips, self.fuzzy_skips, self.sinit);
        let (cap, forgot) = (self.cap.take(), std::mem::take(&mut self.forgot));
        let found = f(self);
        (self.syls, self.cursor, self.fixed, self.as_typed) = (syls, cursor, fixed, as_typed);
        (self.display, self.path, self.free, self.held) = (display, path, free, held);
        (self.zhuyin_caches, self.lift_caches, self.unigram_spans) = (caches, lifted, spans);
        (self.generation, self.rerank_job) = (generation, job);
        (self.guard_skips, self.fuzzy_skips, self.sinit) = counts;
        (self.cap, self.forgot) = (cap, forgot);
        found
    }

    /// Also renews the generation (docs/spec/semantic-rerank.md §6.2): a commit or a reset inside one call (the `MAX_SYLLABLES` auto-commit, a commit from
    /// the prediction row) voids the job the refresh before it made.
    fn clear_all(&mut self) {
        self.invalidate();
        self.mark = None;
        self.clear_left();
        self.syls.clear();
        self.slips_held = false;
        self.cursor = 0;
        self.clear_pend();
        self.fixed.clear();
        self.as_typed.clear();
        self.display.clear();
        self.path.clear();
        self.unigram_spans.clear();
        self.cands = None;
        self.open_run(String::new());
        self.run_ascii = false;
        self.run_rev = false;
        self.revert_point = None;
        self.last_short = None;
        self.last_auto = None;
        self.drun = None;
        self.last_digits = None;
        self.late = None;
        self.late_in = None;
        self.reread = None;
        self.reread_in = None;
        self.flypy.clear();
        self.pinyin.clear();
        self.punct_popup = None;
        self.clear_decode_caches();
        self.clear_pred();
        self.paused = false;
        self.drop_leftovers();
    }

    /// What was typed also sits in fields that only an open composition or the key at work reads: the run of Up presses, what the key saw of the last
    /// short word, automatic word, digits and late tokens (a key can send a full composition and then note some), the last automatic decision and the path before the key. The next key resets
    /// them, but none may come, so they go when nothing is open any more (docs/spec/privacy.md §5.2).
    ///
    /// Texts that are kept for the next composition are overwritten in their whole capacity, what Backspace took included; lists and caches give their
    /// allocations back, or are overwritten too where the next key would wait for new ones. `core/tests/ended_composition.rs` searches every live heap block under 1 MiB afterwards (larger ones are tables of the shipped
    /// files), `a_reset_takes_every_field` looks at each field. What stays:
    /// - what was learned, the words the user added, and words that were forgotten but are not out of the file yet;
    /// - jobs handed out and their results, until they are run and dropped; a trim leaves them alone too;
    /// - memory given back to the allocator is not zeroed, nor are the working buffers of the small model (docs/spec/semantic-rerank.md §2.4);
    /// - when a value moves into a field, the bytes it does not use (an empty `Option`, padding) can come along from the stack, with what was there
    ///   before. Seen in `cands`, `reread`, `reread_in` and `flypy_cache`: a key or two or a word of the lexicon, never a sentence or a
    ///   whole syllable.
    fn drop_leftovers(&mut self) {
        self.up_run = None;
        self.ls_now = None;
        self.la_now = None;
        self.ld_now = None;
        self.late_in = None;
        self.auto_event = None;
        self.cap = None;
        self.forgot.clear();
        self.free.clear();
        self.held.clear();
        self.barred.clear();
        // The composition's texts and lists are empty by now, but keep their allocations and what was written there: the texts are overwritten, the lists
        // and the caches, which hold what was typed as numbers, give theirs back (`core/tests/ended_composition.rs` searches all of the heap).
        for s in [&mut self.display, &mut self.typed, &mut self.split_keys, &mut self.run] {
            wipe(s);
        }
        wipe_list(&mut self.pend_prev, [None; 3]);
        release(&mut self.syls);
        release(&mut self.as_typed);
        release(&mut self.fixed);
        release(&mut self.path);
        release(&mut self.unigram_spans);
        release(&mut self.pred);
        release(&mut self.forgot);
        release(&mut self.free);
        release(&mut self.held);
        release(&mut self.barred);
        release(&mut self.zhuyin_caches);
        release(&mut self.lift_caches);
        self.flypy.wipe();
        self.flypy_cache = TonelessDecodeCache::default();
        self.pinyin.wipe();
    }

    fn pending(&self) -> String {
        if self.backtick_leader {
            return "`".to_string();
        }
        let mut s: String = self.pend_prev.iter().chain([&self.pend]).flatten().flatten().collect();
        if let Some(t) = self.pend_tone {
            s.push_str(TONE_MARKS[t]);
        }
        s
    }

    /// Measurement hook (not in the C ABI): the unfinished units in typing order, each one's symbols in initial, medial, final order;
    /// empty with nothing unfinished. Reads only.
    #[doc(hidden)]
    pub fn pending_units(&self) -> Vec<String> {
        self.pend_prev.iter().chain([&self.pend]).map(|u| u.iter().flatten().collect::<String>()).filter(|u| !u.is_empty()).collect()
    }

    /// Measurement hook (not in the C ABI): hands `f` what `recompute_pred` queries with: the prediction index, the model and the
    /// profile's scoring. `None` without a model. Reads only; no second index is built.
    #[doc(hidden)]
    pub fn with_predict_parts<R>(&self, f: impl FnOnce(&crate::predict::Index, &Lm, crate::lm::Scoring) -> R) -> Option<R> {
        let st = self.lm.as_ref()?;
        Some(f(st.capped.predict_index(&st.lm), &st.lm, st.lm.scoring(self.profile)))
    }

    /// §17: a full record is still exact. The next key opens an English run. Esc replay explicitly asks for Zhuyin.
    fn raw_preedit_shown(&self) -> bool {
        self.english_raw_preedit && self.shadow_on() && !self.pend_plain && !self.typed.is_empty()
    }

    /// What sits at the cursor in `shown`: the open English run, the raw keys of the unfinished syllable (raw preedit), or its
    /// Zhuyin. `active_span` measures the unfinished part with this same string.
    fn unfinished(&self) -> String {
        if !self.run.is_empty() {
            self.run_shown().into_owned() // docs/spec/english-mixed.md §4.1: the English run sits at the cursor
        } else if self.raw_preedit_shown() {
            let mut raw = self.typed.clone();
            if let Some(tone) = self.pend_tone {
                raw.push(TONE_KEYS_STANDARD[tone - 1]);
            }
            raw
        } else {
            self.pending()
        }
    }

    /// The unfinished Zhuyin syllable(s), as displayed, in UTF-16 units. An English run is not a syllable, even when `pend` mirrors its suffix.
    /// Read-only; `(0, 0)` without unfinished Zhuyin. The browser's first-syllable rule uses this instead of guessing from raw letters.
    pub fn unfinished_span(&self) -> (u32, u32) {
        if !self.run.is_empty() || self.pending().is_empty() { return (0, 0); }
        let len = self.unfinished().encode_utf16().count() as u32;
        let (_, cursor, _) = self.shown();
        (cursor.saturating_sub(len), len)
    }

    /// The composition as shown: the display text with the unfinished symbols at the cursor, the cursor after
    /// them in UTF-16 code units, and the open English run's (start, length) in UTF-16 code units (0, 0 without a run).
    fn shown(&self) -> (String, u32, (u32, u32)) {
        if self.layout == Layout::Flypy {
            let mut text = self.flypy.confirmed_text();
            let run_start = text.encode_utf16().count() as u32;
            let run = if !self.flypy.en_run.is_empty() {
                text.push_str(&self.flypy.en_run_shown());
                let end_utf16 = text.encode_utf16().count() as u32;
                (run_start, end_utf16 - run_start)
            } else {
                text.push_str(&self.flypy.preedit_unconfirmed);
                (0, 0)
            };
            if let Some(p) = &self.punct_popup {
                text.push_str(p.preedit_suffix());
            }
            let cursor_utf16 = text.encode_utf16().count() as u32;
            return (text, cursor_utf16, run);
        }
        let chars: Vec<char> = self.display.chars().collect();
        // Every path that sends what is shown (Enter, `reset(Commit)`, the token that reaches `MAX_SYLLABLES`) comes through here.
        let unfinished = self.unfinished();
        // A syllable shows as one char (lexicon invariant); a punctuation token as its fixed word,
        // which can be longer (⋯⋯, docs/spec/keys-and-composition.md §8.3). Clamped in case the invariant ever breaks.
        let at = (0..self.cursor).map(|i| self.token_width(i)).sum::<usize>().min(chars.len());
        let mut text: String = chars[..at].iter().collect();
        // docs/spec/english-mixed.md §7.1: the buffered keys that show as digits sit before the unfinished syllable (the tail, mirrored in `pend`).
        if let Some(r) = &self.drun {
            text.extend(&r.buf[..r.m]);
        }
        let run_start = text.encode_utf16().count() as u32;
        text.push_str(&unfinished);
        let cursor_utf16 = text.encode_utf16().count() as u32;
        let run = if self.run.is_empty() { (0, 0) } else { (run_start, cursor_utf16 - run_start) };
        text.extend(chars[at..].iter());
        (text, cursor_utf16, run)
    }

    /// docs/spec/windows-tip.md §3.10, §4.4: active word/span in `preedit` as `(start_utf16, len_utf16)`.
    fn active_span(&self, preedit: &str, cursor_utf16: u32, english_run: (u32, u32)) -> (u32, u32) {
        if preedit.is_empty() {
            return (0, 0);
        }
        if self.layout == Layout::Flypy {
            if let Some(p) = &self.punct_popup {
                let total_utf16 = preedit.encode_utf16().count() as u32;
                let suf_utf16 = p.preedit_suffix().encode_utf16().count() as u32;
                return (total_utf16.saturating_sub(suf_utf16), suf_utf16);
            }
            if english_run.1 > 0 {
                return english_run;
            }
            let total_utf16 = preedit.encode_utf16().count() as u32;
            let conf_utf16 = self.flypy.confirmed_text().encode_utf16().count() as u32;
            let unconf_utf16 = total_utf16.saturating_sub(conf_utf16);
            return if unconf_utf16 > 0 { (conf_utf16, unconf_utf16) } else { (0, total_utf16) };
        }
        let chars: Vec<char> = self.display.chars().collect();
        let total_utf16 = preedit.encode_utf16().count() as u32;
        let utf16_of = |cs: &[char]| -> u32 { cs.iter().map(|c| c.len_utf16() as u32).sum() };
        let token_off = |idx: usize| -> usize {
            (0..idx.min(self.syls.len())).map(|i| self.token_width(i)).sum::<usize>().min(chars.len())
        };
        let at = token_off(self.cursor);
        let before_cursor_utf16 = utf16_of(&chars[..at]);
        let insert_utf16 = cursor_utf16.saturating_sub(before_cursor_utf16);
        let span_utf16 = |s: usize, e: usize| -> (u32, u32) {
            let s = s.min(self.syls.len());
            let e = e.min(self.syls.len());
            if s >= e {
                return (0, 0);
            }
            let off_s = token_off(s);
            let off_e = token_off(e);
            if off_s >= off_e {
                return (0, 0);
            }
            let shift = if s >= self.cursor { insert_utf16 } else { 0 };
            let start = utf16_of(&chars[..off_s]) + shift;
            let len = utf16_of(&chars[off_s..off_e]);
            (start, len)
        };
        let res = if let Some((s, e)) = self.marked() {
            span_utf16(s, e)
        } else if let Some(c) = &self.cands {
            // 2a. Prediction row item
            if c.sel < c.rows.len() {
                let p = &c.rows[c.sel];
                let pend_str = self.unfinished(); // as `shown` puts it at the cursor (raw keys or Zhuyin)
                let pend_utf16 = pend_str.encode_utf16().count() as u32;
                let s = p.start.min(self.cursor).min(self.syls.len());
                let e = self.cursor.min(self.syls.len());
                let off_s = token_off(s);
                let off_e = token_off(e);
                let disp_len = utf16_of(&chars[off_s..off_e]);
                if disp_len == 0 && pend_utf16 == 0 {
                    (0, 0)
                } else {
                    let start = if disp_len == 0 {
                        let drun_utf16 = self.drun.as_ref().map_or(0, |r| {
                            r.buf[..r.m].iter().map(|ch| ch.len_utf16() as u32).sum()
                        });
                        before_cursor_utf16 + drun_utf16
                    } else {
                        utf16_of(&chars[..off_s])
                    };
                    (start, disp_len + pend_utf16)
                }
            } else if let Some(alt) = c.dalt.as_ref().filter(|_| c.sel + 1 == c.list.len() && c.sel >= c.rows.len()) {
                // 2b. Digit alternative item
                let s = match alt {
                    DigitAlt::Syllable { n, .. } => self.cursor.saturating_sub(*n),
                    DigitAlt::Digits(_) => self.cursor.saturating_sub(1),
                };
                span_utf16(s, self.cursor)
            } else if let Some((word, l)) = c.list.get(c.sel) {
                // 2c. Remaining candidate items
                let is_mixed_or_whole = c.combined.as_ref().is_some_and(|m| m.0 == *word && m.1 == *l)
                    || (*l == 2 && self.whole_item().is_some_and(|w| w.0 == *word && w.1 == *l));
                let (s, e) = if is_mixed_or_whole {
                    (self.cursor.saturating_sub(*l), self.cursor)
                } else {
                    self.cand_span(c.anchor_start, *l)
                };
                span_utf16(s, e)
            } else {
                (0, 0)
            }
        } else if english_run.1 > 0 {
            // 3. Open English run
            english_run
        } else if self.pend_tone.is_some() {
            // Key scheme 1 (S1 tone key on an incomplete/lexicon-missing syllable): highlight the entire segment.
            (0, total_utf16)
        } else {
            let pend_str = self.pending();
            if !pend_str.is_empty() {
                // 4. Unfinished syllable(s), measured as `shown` puts them at the cursor (raw keys or Zhuyin)
                let pend_utf16 = self.unfinished().encode_utf16().count() as u32;
                (cursor_utf16.saturating_sub(pend_utf16), pend_utf16)
            } else if let Some(r) = self.drun.as_ref().filter(|r| r.m > 0) {
                // 5. Open digit run (`drun.buf[..r.m]`)
                let drun_utf16: u32 = r.buf[..r.m].iter().map(|ch| ch.len_utf16() as u32).sum();
                (cursor_utf16.saturating_sub(drun_utf16), drun_utf16)
            } else if !self.syls.is_empty() {
                // 6. Decoded segment from `path` (LM) or `unigram_spans` (no LM).
                // Forward-selection modes (`key_scheme == 1` or `candidate_forward`) highlight the word at
                // `min(cursor, len - 1)` (matching `ms_down_anchor`), so pre-selection highlight aligns with
                // the upcoming candidate target instead of jumping across the cursor on `Down` (issue #552).
                let target = if self.key_scheme == 1 || self.candidate_forward {
                    self.cursor.min(self.syls.len() - 1)
                } else if self.cursor == 0 {
                    0
                } else {
                    (self.cursor - 1).min(self.syls.len() - 1)
                };
                self.decoded_span_at(target).map_or((0, 0), |(s, e)| span_utf16(s, e))
            } else {
                (0, 0)
            }
        };
        debug_assert!(res.0 + res.1 <= total_utf16);
        res
    }

    fn decoded_span_at(&self, target: usize) -> Option<(usize, usize)> {
        if self.lm.is_none() {
            return self.unigram_spans.iter().copied().find(|&(start, end)| start <= target && target < end);
        }
        let mut start = 0;
        for word in &self.path {
            let end = start + word.syllables;
            if target < end {
                return Some((start, end));
            }
            start = end;
        }
        None
    }

    /// Projects the visible window slice and pagination metadata of `c` into `Output` fields (`docs/spec/c-abi.md` §3.1).
    fn cands_view(c: &Cands) -> (Vec<String>, Option<usize>, u32, u32, u32, u32) {
        let (first, n) = c.window();
        let list = c.list[first..first + n].iter().map(|(w, _)| w.clone()).collect();
        let columns = if c.expanded {
            if c.vertical { WIN_EXPAND_COLS as u32 } else { PAGE_SIZE as u32 }
        } else {
            0
        };
        (list, Some(c.sel - first), columns, first as u32, c.list.len() as u32, c.vertical as u32)
    }

    fn view(&self, handled: bool, commit: String) -> Output {
        if self.layout == Layout::Pinyin {
            return self.pinyin_view(handled, commit);
        }
        let (preedit, cursor_utf16, (english_run_utf16_start, english_run_utf16_len)) = self.shown();
        let (active_span_utf16_start, active_span_utf16_len) =
            self.active_span(&preedit, cursor_utf16, (english_run_utf16_start, english_run_utf16_len));
        let (candidates, selected, columns, first, total, vertical) = match &self.punct_popup {
            Some(PunctPopup::Leader { .. }) => (Vec::new(), None, 0, 0, 0, 0),
            Some(PunctPopup::Window { cands, .. }) => Self::cands_view(cands),
            None => match &self.cands {
                Some(c) => Self::cands_view(c),
                None => {
                    let (list, sel, total) = self.pred_view();
                    (list, sel, 0, 0, total, self.pred_vertical())
                }
            },
        };
        Output { handled, commit, preedit, cursor_utf16, candidates, selected, columns, first, total, vertical, english_run_utf16_start, english_run_utf16_len, active_span_utf16_start, active_span_utf16_len, candidate_keys: self.letters_pick() as u32, user_word_marking: self.mark.is_some(), user_word_result: None }
    }

    /// docs/spec/english-mixed.md §4.7: where the open English run sits among the units (the cursor), if one is open. The decode treats
    /// it as it does an English token: stretches end and start there, and what follows is not after a Han character.
    fn run_cut(&self) -> Option<usize> {
        (!self.run.is_empty()).then_some(self.cursor)
    }

    /// docs/spec/decoder.md §7: whether the units `start..stop` stand alone in the composition as shown. What counts is the nearest character on each
    /// side that is no space: of a fixed word or token, of free units, or of the English run or the digits still open at the cursor (an unfinished
    /// syllable does not count). A word, a letter or a digit makes the units part of a sentence; punctuation or nothing does not.
    fn alone(&self, start: usize, stop: usize) -> bool {
        // What is open at the cursor, in the order shown; read in place, so no copy of what was typed is made (docs/spec/privacy.md §5.2).
        let mut open = self.drun.iter().flat_map(|d| &d.buf[..d.m]).copied().chain(self.run.chars()).filter(|c| !c.is_whitespace());
        let open = open.next().map(|c| (c, open.last().unwrap_or(c)));
        let first = |s: &str| s.trim_start().chars().next();
        let last = |s: &str| s.trim_end().chars().last();
        let before = || {
            let mut at = start;
            loop {
                if let Some((_, c)) = open.filter(|_| self.cursor == at) {
                    return touches(Some(c));
                }
                match self.fixed.iter().find(|f| f.end == at) {
                    _ if at == 0 => return false,
                    None => return true, // free units
                    Some(f) => match last(&f.word) {
                        None => at = f.start,
                        c => return touches(c),
                    },
                }
            }
        };
        let behind = || {
            let mut at = stop;
            loop {
                if let Some((c, _)) = open.filter(|_| self.cursor == at) {
                    return touches(Some(c));
                }
                match self.fixed.iter().find(|f| f.start == at) {
                    _ if at == self.syls.len() => return false,
                    None => return true,
                    Some(f) => match first(&f.word) {
                        None => at = f.end,
                        c => return touches(c),
                    },
                }
            }
        };
        !before() && !behind()
    }

    /// docs/spec/decoder.md §7: the end of a call. A run or digits that opened, grew or went at the cursor need no decode of their own, but a word
    /// of a `whole` protect row (`held`) may stand alone no longer, or again: then the composition is decoded with that. Returns whether it was.
    fn resettle(&mut self) -> Result<bool, EngineError> {
        let changed = self.held.iter().any(|&(a, b, was)| self.alone(a, b) != was);
        if changed {
            self.refresh()?;
        }
        Ok(changed)
    }

    /// Recompute the display string: free segments decoded top-1, fixed words in between.
    fn refresh(&mut self) -> Result<(), EngineError> {
        if self.layout == Layout::Flypy {
            return self.refresh_flypy_inner(true);
        }
        if self.layout == Layout::Pinyin {
            self.pinyin_refresh_current();
            return Ok(());
        }
        self.decodes += 1;
        self.mark = None;
        // docs/spec/semantic-rerank.md §6.2: every decode is a new generation; its job (if any) is made at the end of `refresh_lm`.
        self.invalidate();
        if let Some(st) = self.lm.clone() {
            self.unigram_spans.clear();
            let counts = (self.guard_skips, self.fuzzy_skips, self.sinit);
            let result = self.refresh_lm(&st);
            if result.is_ok() || !self.respell_unread() {
                return result;
            }
            (self.guard_skips, self.fuzzy_skips, self.sinit) = counts;
            return self.refresh_lm(&st);
        }
        let mut out = String::new();
        let mut spans = Vec::new();
        let mut pos = 0;
        let cut = self.run_cut();
        let seg = |from: usize, to: usize, out: &mut String, spans: &mut Vec<(usize, usize)>| -> Result<(), EngineError> {
            // docs/spec/english-mixed.md §4.7: an open run splits a stretch, as a token does.
            let mid = cut.filter(|&c| from < c && c < to).unwrap_or(to);
            for (a, b) in [(from, mid), (mid, to)] {
                if a < b {
                    let best = decode_beam(&self.lex, &self.syls[a..b], &mut NoLearning, BEAM_S1)
                        .map_err(|_| EngineError::Internal)?;
                    let words = &best.first().ok_or(EngineError::Internal)?.1;
                    let mut p = a;
                    for w in words {
                        out.push_str(w);
                        let len = w.chars().count();
                        spans.push((p, p + len));
                        p += len;
                    }
                }
            }
            Ok(())
        };
        for f in &self.fixed {
            seg(pos, f.start, &mut out, &mut spans)?;
            out.push_str(&f.word);
            spans.push((f.start, f.end));
            pos = f.end;
        }
        seg(pos, self.syls.len(), &mut out, &mut spans)?;
        self.display = out;
        self.unigram_spans = spans;
        Ok(())
    }

    /// A stretch had no path. A word of the user holds the sounds that were typed, also one that the lexicon does not have, or has in longer words only
    /// (docs/spec/user-words.md §2.2). Once the word goes or is taken apart, such a syllable stands for itself, and a setting that was turned off since may
    /// have been the only thing that read it. It is stored as a reading of the lexicon, as `set_tone3` and `set_fuzzy` do with the free ones. False when
    /// there was none.
    fn respell_unread(&mut self) -> bool {
        let (t3, flags) = (self.t3(), self.effective_fuzzy());
        let mut found = false;
        for (i, t3) in t3.iter().enumerate() {
            let s = &self.syls[i];
            let read = !self.lex.has_syllable(s) && self.lex.reads_unknown(s, flags);
            if self.is_punct(i) || self.fixed.iter().any(|f| f.start <= i && i < f.end) || self.lex.has_single(s) || t3.unaccepted || read {
                continue;
            }
            let third = crate::tone3::third(s).filter(|_| crate::tone3::unaccepted(&self.lex, s));
            // The rows above and below come last, and whatever the flags say: bit 5 may have taken over from bit 4 while a word held the syllable.
            let first = |alts: Vec<&str>| alts.first().map(|a| a.to_string());
            let near = || first(self.lex.adjacent_alts(s)).or_else(|| first(self.lex.one_sym_alts(s))).or_else(|| first(self.lex.vertical_alts(s)));
            if let Some(to) = third.or_else(|| self.best_tone(s)).or_else(near) {
                self.syls[i] = to;
                found = true;
            }
        }
        found
    }

    /// The score of a fixed word and what the demotion table takes from it.
    fn fixed_score(&self, st: &LmState, f: &Fixed, today: i64) -> Option<(f64, f64)> {
        // Punctuation has no reading in the lexicon; 0.0 only keeps `path` aligned (docs/spec/keys-and-composition.md §8.2).
        let (r, word) = (&self.syls[f.start..f.end], f.word.as_str());
        if self.is_punct(f.start) {
            Some((0.0, 0.0))
        } else if let Some((lp, delta)) = st.capped.best_lp_delta_with(r, word, self.tone3) {
            Some((lp, if self.demote { delta } else { 0.0 }))
        } else if let Some(lp) = self.user_lp(r, word, today) {
            Some((lp, 0.0))
        } else {
            // A fixed new word scores S(w) of its record, below ACTIVE too (docs/spec/learning.md §8.4).
            let new = self.read_learner().and_then(|l| l.new_word_weight(r, word, today)).map(newword_score);
            new.map(|lp| (lp, 0.0)).or(f.shown_lp)
        }
    }

    /// S2c: each blank stretch is decoded with the bigram model. Its left context is the fixed word on
    /// its left (`<s>` if none); it closes with the transition into the fixed word on its right, or with
    /// the sentence end when there is none. Fixed words score with `lp_F`, the capped score under their reading.
    fn refresh_lm(&mut self, st: &LmState) -> Result<(), EngineError> {
        crate::ph!(REFRESH);
        #[cfg(feature = "phase-timing")]
        crate::phase::decoded();
        let cfg = st.lm.scoring(self.profile);
        let fuzzy = self.effective_fuzzy();
        // The clock (a libc time conversion) is read only when a record could use it.
        let today = if self.learning_read && !self.learner.is_empty() { self.today() } else { 0 };
        let user = user_words_of(&self.user, self.learning_read, self.user_score);
        // docs/spec/learning.md §8.4: a fixed word the lexicon lacks is a new word picked in the window; once its record is
        // gone (forgotten, cleared, or hidden by `set_learning_read(false)`) the span is unfixed and decoded again, never an error.
        if self.fixed.iter().any(|f| f.end - f.start >= NEWWORD_MIN) {
            let (syls, learner, lex, colloq) = (&self.syls, self.learning_read.then_some(&self.learner), &self.lex, self.tone3);
            self.fixed.retain(|f| {
                let r = &syls[f.start..f.end];
                f.shown_lp.is_some()
                    || syls[f.start].starts_with(PUNCT_PREFIX)
                    || learner.is_some_and(|l| l.new_word_day(r, &f.word).is_some())
                    || lex.has_with(r, &f.word, colloq)
                    || user.is_some_and(|u| u.words.is_used(r, &f.word))
            });
        }
        let mut lp_fixed = Vec::with_capacity(self.fixed.len());
        let mut delta_fixed = Vec::with_capacity(self.fixed.len());
        for f in &self.fixed {
            let (lp, delta) = self.fixed_score(st, f, today).ok_or(EngineError::Internal)?;
            lp_fixed.push(lp);
            delta_fixed.push(delta);
        }
        let (mut out, mut path) = (String::new(), Vec::new());
        // docs/spec/semantic-rerank.md §6.1: alpha and tau hold only for the scores with the demotion table on.
        let jobs = self.jobs_on();
        // docs/spec/decoder.md §7: the manual mask needs the readings of the first path only when the lexicon has `manual` words.
        let manual = self.lex.manual().clone();
        // docs/spec/semantic-rerank.md §3.1.1: the pool weight needs the decoder's term too.
        let pool_recur = self.recur_on && self.pool_recur_on;
        let mut stretches = Vec::new();
        // docs/spec/decoder.md §6.6: the position table over the whole composition, sliced per stretch.
        let t3 = self.t3();
        let t3_on = self.tone3.then_some(());
        self.free.clear();
        self.held.clear();
        // Byte offset in `out` after the last stretch put into the job: the text from there on is the next stretch's `gap`.
        let mut job_end = 0;
        // docs/spec/english-mixed.md §4.7: an open English run is a boundary like a token: `cut` is its place among the units, `cut_out` the byte
        // offset in `out` where it sits (the run's letters are not in `out`).
        let (cut, mut cut_out) = (self.run_cut(), None);
        let table = self.mixed.clone();
        let mut stretch_idx = 0usize;
        for gap in 0..=self.fixed.len() {
            let from = if gap == 0 { 0 } else { self.fixed[gap - 1].end };
            let right = self.fixed.get(gap);
            let to = right.map_or(self.syls.len(), |f| f.start);
            if cut == Some(from) {
                cut_out = Some(out.len());
            }
            let mut start = from;
            while start < to {
                // A stretch the run sits inside is decoded in two parts.
                let stop = cut.filter(|&c| start < c && c < to).unwrap_or(to);
                self.free.push((start, stop));
                // The run before the part: what follows is not after a Han character, whatever stands to the left. The run after
                // it: the part ends, and its next neighbour is an English token.
                let (after_run, before_run) = (cut == Some(start), cut == Some(stop));
                // Punctuation is a sentence boundary, as in the counts the model was built from (docs/spec/keys-and-composition.md §8.2).
                // The first stretch (no fixed word on its left) starts from the left context (docs/spec/decoder.md §4.3).
                let prev = match gap.checked_sub(1).map(|g| &self.fixed[g]) {
                    _ if after_run => "<s>",
                    Some(f) if !self.is_punct(f.start) => f.word.as_str(),
                    Some(_) => "<s>",
                    None => history(&self.left, &st.lm),
                };
                let end = match right {
                    _ if before_run => End::Eos,
                    Some(f) if !self.is_punct(f.start) => End::Next { word: &f.word, lp: lp_fixed[gap], delta: delta_fixed[gap] },
                    _ => End::Eos,
                };
                let before = format!("{}{out}{}", self.left, if after_run { self.run_shown() } else { Cow::Borrowed("") });
                let run_next = before_run.then(|| format!("{PUNCT_PREFIX}{}", self.run_shown()));
                let after = run_next.as_deref().or(self.syls.get(stop).map(String::as_str));
                // docs/spec/learning.md §7.2 and §7.3: with a job the pool, its n-gram scores, the anchor and the display before the rerank are the decode that
                // ignores rule 10 records (`Sinit::Off`); the lift only finds the learned path below. Without a job a rule 10 record has no effect (docs/spec/learning.md §7.6):
                // the decode is `Sinit::Off` too.
                let learn = ((self.learning_read && !self.learner.is_empty()) || user.is_some()).then(|| Learn {
                    learner: &self.learner, before: &before, after, today, eps_global: self.eps_global, sinit: Sinit::Off, user,
                });
                let tone3 = t3_on.map(|_| (&t3[start..stop], crate::tone3::DELTA_TONE3));
                // docs/spec/decoder.md §4.7: the mixed words that may start this stretch (none behind an open run: it is no token yet).
                let edges = table.as_deref().filter(|_| !after_run && start == from).map_or_else(Vec::new, |t| self.mixed_edges(t, &st.capped, start, stop));
                let mixed = (!edges.is_empty()).then_some((edges.as_slice(), self.mixed_bonus));
                let sidx = stretch_idx;
                stretch_idx += 1;
                let mut best = {
                    crate::ph!(DECODE);
                    if sidx < 16 {
                        if self.zhuyin_caches.len() <= sidx {
                            self.zhuyin_caches.resize_with(sidx + 1, Default::default);
                        }
                        decode_segment_fuzzy_cached(
                            &st.capped, &self.syls[start..stop], &st.lm, cfg, prev, end, BEAM_S1, learn.as_ref(), self.demote, fuzzy,
                            crate::fuzzy::DELTA_SOUND, self.recur_on.then_some(&self.recur), self.recur_gen, tone3, mixed,
                            &mut self.zhuyin_caches[sidx],
                        )
                    } else {
                        decode_segment_fuzzy(
                            &st.capped, &self.syls[start..stop], &st.lm, cfg, prev, end, BEAM_S1, learn.as_ref(), self.demote, fuzzy,
                            crate::fuzzy::DELTA_SOUND, self.recur_on.then_some(&self.recur), tone3, mixed,
                        )
                    }
                    .map_err(|_| EngineError::Internal)?
                };
                let eligible = jobs && best.len() >= 2;
                let own = if eligible && user.is_some() { self.own_words(placed_of(&best[0].1), &self.syls[start..stop]) } else { Vec::new() };
                // docs/spec/decoder.md §6.5: the pool is the first TOPK paths with no fuzzy word; none when the n-gram first has one.
                let pool = if eligible { rerank_pool_among(&best, TOPK, |i| keeps(&own, || placed_of(&best[i].1))) } else { None };
                self.fuzzy_skips += usize::from(eligible && pool.is_none());
                // A pool of fewer than 2 paths has nothing to choose among: no job, and not the guard's doing, so it is not counted.
                let pool = pool.filter(|p| p.len() >= 2);
                let guarded = pool.is_some() && self.learn_guard && self.boosted(st, start, &best[0].1, &t3, today);
                self.guard_skips += usize::from(guarded);
                let pool = pool.filter(|_| !guarded);
                // docs/spec/learning.md §7.3 and §7.4: the learned sentence-start characters of the stretch, and the pool with a learned path in it.
                let mut pool = pool;
                let (sinit_layer, sinit_chars) = if pool.is_some() { self.sinit_chars(start, stop, &before, after, today) } else { (SinitLayer::Coarse, Vec::new()) };
                if let (Some(pool), Some(ln), false) = (pool.as_mut(), learn.as_ref(), sinit_chars.is_empty()) {
                    self.sinit.stretches += 1;
                    let lift = Learn { sinit: Sinit::Lift, ..*ln };
                    let cached = sidx < 16;
                    #[cfg(test)]
                    let cached = cached && !self.lift_uncached;
                    let mut lifted = if cached {
                        if self.lift_caches.len() <= sidx {
                            self.lift_caches.resize_with(sidx + 1, Default::default);
                        }
                        decode_segment_fuzzy_cached(
                            &st.capped, &self.syls[start..stop], &st.lm, cfg, prev, end, BEAM_S1, Some(&lift), self.demote, fuzzy,
                            crate::fuzzy::DELTA_SOUND, self.recur_on.then_some(&self.recur), self.recur_gen, tone3, mixed,
                            &mut self.lift_caches[sidx],
                        )
                    } else {
                        decode_segment_fuzzy(
                            &st.capped, &self.syls[start..stop], &st.lm, cfg, prev, end, BEAM_S1, Some(&lift), self.demote, fuzzy,
                            crate::fuzzy::DELTA_SOUND, self.recur_on.then_some(&self.recur), tone3, mixed,
                        )
                    }
                    .map_err(|_| EngineError::Internal)?;
                    lifted.retain(|p| keeps(&own, || placed_of(&p.1)));
                    match sinit_swap(&mut best, &lifted, pool, &sinit_chars) {
                        Swap::Missing => self.sinit.missing += 1,
                        Swap::In => self.sinit.swaps += 1,
                        Swap::Kept => {}
                    }
                } else if let Some(c) = self.lift_caches.get_mut(sidx) {
                    *c = Default::default(); // not lifted this time: its columns are not kept for a later key
                }
                let in_job = pool.is_some();
                // docs/spec/english-mixed.md §4.4: the token before a path that takes the mixed word shows the table's writing of the English part (the same
                // bytes in another case), so the text the job and the next stretches see is the text shown; `mixed_sync` then sets the token itself.
                let taken = best[0].1.first().filter(|w| w.6).map(|w| (w.0.clone(), w.3));
                if let (Some((_, k)), Some(t), true) = (&taken, &table, start > 0) {
                    if let Some(w) = english_of(&self.syls[start - 1]).and_then(|e| Some(&t.get(e, &self.syls[start..start + *k])?[..e.len()])) {
                        if let Some(last) = path.last_mut().filter(|p: &&mut PathWord| p.is_punct && out.ends_with(p.word.as_str())) {
                            out.truncate(out.len() - last.word.len());
                            out.push_str(w);
                            last.word = w.to_string();
                        }
                    }
                }
                if let Some(pool) = pool {
                    crate::ph!(POOL);
                    let top: Vec<&Scored> = pool.iter().map(|&i| &best[i]).collect();
                    let mut gap_text = out[job_end..].to_string();
                    if let Some(o) = cut_out.filter(|&o| o >= job_end) {
                        gap_text.insert_str(o - job_end, &self.run_shown()); // the model sees the run between the Chinese on its two sides
                    }
                    // The decoder's order (the pool after `sinit_swap`): the mask with the decoder's first path as the base, each path's pool weight,
                    // and the order they give (docs/spec/decoder.md §7, docs/spec/semantic-rerank.md §3.1.1).
                    let texts: Vec<String> = top.iter().map(|(_, ws)| text_of(ws)).collect();
                    let cands: Vec<&str> = texts.iter().map(String::as_str).collect();
                    let ng: Vec<f64> = top.iter().map(|(score, _)| *score).collect();
                    let used = || self.lex.path_readings_with_fuzzy(&self.syls[start..stop], best[0].1.iter().map(|w| (w.0.as_str(), w.3)), &t3[start..stop], fuzzy);
                    let alone = self.alone(start, stop);
                    if self.lex.manual().has_whole_word(cands[0].chars()) {
                        self.held.push((start, stop, alone));
                    }
                    let (masked, bonus, order) = pool_lists(&cands, &ng, used, (&manual, alone), pool_recur.then_some(&self.recur), taken.as_ref().map(|t| t.0.as_str()));
                    let word_paths: Vec<Vec<&str>> = top.iter().map(|(_, ws)| ws.iter().map(|w| w.0.as_str()).collect()).collect();
                    let mut broken_curated = stretch_broken_curated(&word_paths, &order, &st.capped);
                    let has_mixed_head: Vec<bool> = top.iter().map(|(_, ws)| ws.first().is_some_and(|w| w.6)).collect();
                    add_broken_mixed(&mut broken_curated, &has_mixed_head, &order);
                    stretches.push(Stretch {
                        at: path.len(),
                        paths: top.iter().map(|(_, ws)| ws.iter().map(|(w, lp, delta, l, _, sinit, mixed)| (w.to_string(), *lp, *delta, *l, sinit.is_some(), *mixed)).collect()).collect(),
                        ng,
                        bonus,
                        order,
                        masked,
                        broken_curated,
                        b: top.iter().map(|(_, ws)| sinit_b(ws, &sinit_chars)).collect(),
                        layer: sinit_layer,
                        gap: gap_text,
                        omit_eos: matches!(end, End::Eos) && !edges.is_empty(),
                    });
                }
                for (w, lp, delta, l, _, sinit, mixed) in &best[0].1 {
                    out.push_str(w);
                    path.push(PathWord { word: w.to_string(), lp: *lp, sinit: sinit.is_some(), is_punct: false, delta: *delta, syllables: *l, mixed: *mixed });
                }
                if in_job {
                    job_end = out.len();
                }
                if before_run {
                    cut_out = Some(out.len());
                }
                start = stop;
            }
            if let Some(f) = right {
                // A token that shows the table's writing goes in as its own text; the stretch behind it puts the table's writing back when it takes the mixed word.
                let word = f.own.as_ref().unwrap_or(&f.word);
                out.push_str(word);
                path.push(PathWord { word: word.clone(), lp: lp_fixed[gap], sinit: false, is_punct: self.is_punct(f.start), delta: delta_fixed[gap], syllables: f.end - f.start, mixed: false });
            }
        }
        self.zhuyin_caches.truncate(stretch_idx.min(16));
        self.lift_caches.truncate(stretch_idx.min(16));
        self.display = out;
        self.path = path;
        self.mixed_sync();
        if let (false, Some(model)) = (stretches.is_empty(), &self.tinylm) {
            crate::ph!(JOB);
            // `left_full` holds at most this model's L characters: it is cleared whenever the model changes (`set_tinylm`).
            let left = if model.left_len().is_some() { self.left_full.clone() } else { self.left.clone() };
            let params = model.params(self.profile, self.rerank_level);
            // The conditions of docs/spec/semantic-rerank.md §4: a table is loaded, and `colloquial::applies` (chat, the
            // measured small model; any strength, docs/spec/semantic-rerank.md §4.4).
            let colloquial = self.colloquial.clone().filter(|_| colloquial::applies(self.profile, model));
            // PROP-3AB-RERANK-PRED: a job whose every stretch is a confident no-op is not made (no `RerankPending`, the row may use the model).
            if stretches.iter().all(|s| stretch_is_confident_noop(s, model, params, colloquial.as_deref(), self.rerank_level)) {
                return Ok(());
            }
            self.rerank_job = Some(RerankJob {
                generation: self.generation,
                model: model.clone(),
                params,
                colloquial,
                level: self.rerank_level,
                eps_sinit: self.eps_sinit,
                left,
                stretches,
                pool: self.rerank_pool,
                pending: crate::tinylm::RerankPending::new(model),
                tray: None,
            });
        }
        Ok(())
    }

    /// SINIT (docs/spec/learning.md §7.3, §7.4): the sentence-start single characters the learner holds for the stretch
    /// `start..stop`, each with `b = w / (w + 1)` of its record, and the layer they are from. Only a stretch that starts a sentence (no Han
    /// character before it: the key is `^`) has any, looked up under the first syllable as typed, the keys the decoder reads (`record_key`, `mid_key`, `fine_key`):
    /// the fine key `^>` plus the next three syllables (two and `$` when the composition ends there) when the stretch has three or more syllables, and if it has
    /// any record that is the answer (the fine layer is used for every candidate); else the mid key, the next two syllables; else the coarse key `^>` plus the
    /// syllable after the first one (the next syllable of the stretch, or `after` for a one-syllable stretch). The longest layer that hits is the only one used.
    fn sinit_chars(&self, start: usize, stop: usize, before: &str, after: Option<&str>, today: i64) -> (SinitLayer, Vec<(char, f64)>) {
        if !self.learning_read || self.learner.is_empty() || context_key(before) != SENTINEL {
            return (SinitLayer::Coarse, Vec::new());
        }
        let first = std::slice::from_ref(&self.syls[start]);
        let chars_of = |key: &str| -> Vec<(char, f64)> {
            let (level, hits) = self.learner.lookup(key, first, today);
            if level != Level::Exact {
                return Vec::new();
            }
            hits.into_iter().filter(|(w, _)| is_single(w)).filter_map(|(w, wt)| Some((w.chars().next()?, wt / (wt + 1.0)))).collect()
        };
        if stop - start >= 3 {
            let syl = |i: usize| self.syls.get(start + i).map(String::as_str);
            // The third syllable is the stretch's, or `after` when the stretch ends there: the decoder reads the same one (`decode_segment_fuzzy`).
            let third = if start + 3 < stop { syl(3) } else { after };
            for (layer, key) in [(SinitLayer::Fine, fine_key(syl(1), syl(2), third)), (SinitLayer::Mid, mid_key(syl(1), syl(2)))] {
                let chars = key.map(|k| chars_of(&k)).unwrap_or_default();
                if !chars.is_empty() {
                    return (layer, chars);
                }
            }
        }
        let next = if stop - start >= 2 { Some(self.syls[start + 1].as_str()) } else { after };
        (SinitLayer::Coarse, chars_of(&record_key(SENTINEL.to_string(), next)))
    }

    /// docs/spec/semantic-rerank.md §6.1, the learning guard: whether a word of a stretch's first path (the stretch starts at syllable `from`)
    /// was scored with a learned boost, i.e. with an lp above the best capped lp of that word under its reading (the decoder
    /// raises lp only that way). Such a stretch is not reranked, so a choice the user taught is never undone by the model.
    /// A rule 10 record (SINIT, docs/spec/learning.md §7.2) is no boost here: with a job the stretch is decoded with `Sinit::Off`, so
    /// the first path is the n-gram's without it and its rule 10 character has the lp of its own entry; the learned candidate comes into the pool
    /// from the lifted decode and the learning term in the fused score. The records of the other rules boost as ever and keep the guard.
    /// A word read through the sandhi source (docs/spec/decoder.md §6.6; `t3` is the composition's position table) is compared under the lexicon reading it was
    /// found under, so it is boosted only when learning lifted it there.
    /// A word of the user scores above that row anyway. It is boosted when a pick in this context lifted it above that as well; otherwise the
    /// stretch is reranked, among the paths that keep the word (`keeps`).
    fn boosted(&self, st: &LmState, from: usize, words: &[DecodedWord], t3: &[crate::tone3::Pos], today: i64) -> bool {
        if (!self.learning_read || self.learner.is_empty()) && self.read_user().is_none() {
            return false;
        }
        let mut at = from;
        words.iter().any(|(w, lp, _, n, _, sinit, mixed)| {
            let (lp, n, sinit, mixed) = (*lp, *n, *sinit, *mixed);
            let span = self.syls.get(at..at + n);
            at += n;
            // The Han part of a mixed word (docs/spec/decoder.md §4.7) is the table's, not a taught boost: its lp is the edge's score.
            if mixed {
                return false;
            }
            // A word that matched a rule 10 record (the marker) is not a taught boost, whatever lp it carries: the model may choose against it.
            if sinit.is_some() {
                return false;
            }
            // A span that does not fit cannot happen (one character per syllable); counted as boosted, the safe side.
            // A word read through an adjacent-key syllable (fuzzy input) is not an entry of the typed reading either, but nothing taught
            // it: not boosted, so a stretch with one is reranked whether or not the learner holds a record (the evaluation CLI, which has
            // no learner, reranks it too). (A fuzzy-sound word never gets here: a first path with one is no rerank candidate at all,
            // `rerank_pool`.)
            // A word the capped lexicon lacks under its reading is a learned new word (docs/spec/learning.md §8.4): taught, so boosted.
            let sandhi = |s: &[String]| self.lex.tone3_reading(s, t3.get(at - n..at).unwrap_or(&[]), w.as_str());
            span.is_none_or(|typed| {
                let s = sandhi(typed).unwrap_or_else(|| typed.to_vec());
                !s.iter().any(|x| !self.lex.has_syllable(x))
                    && self.untaught_lp(typed, w.as_str(), st.capped.best_lp_with(&s, w.as_str(), self.tone3), today).is_none_or(|best| lp > best)
            })
        })
    }

    fn handled(&self) -> Result<Output, EngineError> {
        Ok(self.view(true, String::new()))
    }
    fn passthrough(&self, commit: String) -> Result<Output, EngineError> {
        Ok(self.view(false, commit))
    }
    /// Commit the whole composition as shown, unfinished symbols included (docs/spec/keys-and-composition.md §4.1 rule 12a), and clear all state. Learning
    /// sees the decoded text only.
    fn take_commit(&mut self) -> String {
        self.restore_shown();
        let (shown, ..) = self.shown();
        let s = std::mem::take(&mut self.display);
        self.learn_commit(&s);
        self.clear_all();
        shown
    }

    /// Rules 12a, 12b, 19, 19a: Enter commits what is shown; Shift+Enter then passes the key on (Apple Zhuyin, measured 2026-10-09:
    /// it commits and the app gets the line break).
    fn commit_enter(&mut self, m: u32) -> Result<Output, EngineError> {
        let commit = self.take_commit();
        Ok(self.view(m & MOD_SHIFT == 0, commit))
    }

    /// The key changes nothing: the prediction row stays as it was (`old`, taken at the top of `dispatch`) and the short-word mark
    /// (docs/spec/english-mixed.md §6) is given back by `key()`.
    fn nothing(&mut self, old: Vec<Pred>) {
        self.pred = old;
        self.mark_noop();
    }

    /// The key as a whole changed nothing, if this is the outermost `dispatch` of the key. In an inner one (a run or a digit buffer was
    /// ended first, which is a change) the mark is not given back.
    fn mark_noop(&mut self) {
        if self.depth == 1 {
            self.noop = true;
        }
    }

    fn dispatch(&mut self, k: Key) -> Result<Output, EngineError> {
        self.depth += 1;
        let r = match self.layout {
            Layout::Flypy => self.dispatch_flypy(k),
            Layout::Pinyin => self.dispatch_pinyin(k),
            // One level down the key is the rest of another change.
            _ if self.marking_on && self.depth == 1 => self.dispatch_marking(k),
            _ => self.dispatch_key(k),
        };
        self.depth -= 1;
        r
    }

    /// Active Double Pinyin scheme (default built-in Microsoft Double Pinyin, `0`).
    pub fn shuangpin_scheme(&self) -> &Arc<crate::flypy::ShuangpinScheme> {
        &self.shuangpin_scheme
    }

    /// Switches to a built-in Double Pinyin scheme (`0` Microsoft Double Pinyin, `1` GB/T 34947-2017).
    /// On invalid `scheme_id`, preserves the active scheme and composition without modifying state.
    pub fn set_shuangpin_scheme(&mut self, scheme_id: u32) -> Result<Output, crate::flypy::SchemeError> {
        let scheme = crate::flypy::ShuangpinScheme::builtin(scheme_id)?;
        Ok(self.apply_shuangpin_scheme(scheme))
    }

    /// Validates and switches to a custom Double Pinyin scheme from raw bytes (<= 64 KiB).
    /// On invalid input, preserves the active scheme and composition without modifying state.
    pub fn set_shuangpin_custom(&mut self, data: &[u8]) -> Result<Output, crate::flypy::SchemeError> {
        let scheme = Arc::new(crate::flypy::ShuangpinScheme::from_bytes(data)?);
        Ok(self.apply_shuangpin_scheme(scheme))
    }

    fn apply_shuangpin_scheme(&mut self, scheme: Arc<crate::flypy::ShuangpinScheme>) -> Output {
        self.setting_changed();
        self.clear_all();
        let new_fkb = if self.layout == Layout::Flypy || self.shuangpin_fkb.is_some() {
            Some((scheme.gen(), Arc::new(crate::flypy::FirstKeyBodies::build(&self.lex.toneless(), &scheme))))
        } else {
            None
        };
        self.shuangpin_scheme = scheme;
        self.shuangpin_fkb = new_fkb;
        self.view(true, String::new())
    }

    fn flypy_first_key_bodies(&mut self) -> Arc<crate::flypy::FirstKeyBodies> {
        let gen = self.shuangpin_scheme.gen();
        if let Some((cached_gen, ref fkb)) = self.shuangpin_fkb {
            if cached_gen == gen {
                return Arc::clone(fkb);
            }
        }
        let fkb = Arc::new(crate::flypy::FirstKeyBodies::build(&self.lex.toneless(), &self.shuangpin_scheme));
        self.shuangpin_fkb = Some((gen, Arc::clone(&fkb)));
        fkb
    }

    fn flypy_apply_cand_promo(&mut self, promo: FlypyCandPromo, segs_len: usize) -> Option<(String, usize)> {
        match promo {
            FlypyCandPromo::None => {
                self.flypy.promoted_mixed = None;
                None
            }
            FlypyCandPromo::RawKeys => {
                self.flypy.decoded.clear();
                self.flypy.rerank_readings.clear();
                self.path.clear();
                self.flypy_restore_last_en_own();
                self.flypy.promoted_mixed = None;
                Some((String::new(), 0))
            }
            FlypyCandPromo::Mixed(word, key_len) => {
                self.flypy.decoded.clear();
                self.flypy.rerank_readings.clear();
                self.path.clear();
                self.flypy_restore_last_en_own();
                self.flypy.promoted_mixed = Some((word.clone(), key_len));
                Some((word, segs_len))
            }
        }
    }

    fn push_flypy_en_cands(
        items: &[(String, bool)],
        key_len: usize,
        mut seen: Option<&mut HashSet<String>>,
        list: &mut Vec<(String, usize)>,
        meta: &mut Vec<FlypyCandMeta>,
    ) {
        for (word, verbatim) in items {
            if seen.as_deref_mut().is_none_or(|s| s.insert(word.clone())) {
                list.push((word.clone(), 0));
                meta.push(FlypyCandMeta {
                    reading: Vec::new(),
                    span_len: 0,
                    key_len,
                    is_new: false,
                    is_whole_sentence: false,
                    is_single_key: false,
                    is_completion: false,
                    is_english: true,
                    en_verbatim: *verbatim,
                    keep_prefix_mixed: false,
                });
            }
        }
    }

    fn push_flypy_mixed_cands(
        items: &[(String, usize)],
        seen: &mut HashSet<String>,
        list: &mut Vec<(String, usize)>,
        meta: &mut Vec<FlypyCandMeta>,
    ) {
        for (word, key_len) in items {
            if seen.insert(word.clone()) {
                list.push((word.clone(), 0));
                meta.push(FlypyCandMeta {
                    reading: Vec::new(),
                    span_len: 0,
                    key_len: *key_len,
                    is_new: false,
                    is_whole_sentence: false,
                    is_single_key: false,
                    is_completion: false,
                    is_english: false,
                    en_verbatim: false,
                    keep_prefix_mixed: false,
                });
            }
        }
    }
    fn reset_flypy(&mut self, mode: ResetMode) -> Output {
        let en_run = if !self.flypy.en_run.is_empty() {
            let (_, mut text, pause) = self.finish_run_text(&self.flypy.en_run_shown(), !self.flypy.en_run_ascii, self.run_apostrophe_is_pause());
            if pause {
                text.push('、');
            }
            text
        } else {
            String::new()
        };
        let commit = match mode {
            ResetMode::CommitFinished => {
                let mut s = self.flypy.confirmed_text();
                s.push_str(&en_run);
                if !self.flypy.decoded.is_empty() {
                    s.push_str(&self.flypy.decoded_text());
                } else if let Some((word, _)) = &self.flypy.promoted_mixed {
                    s.push_str(word);
                }
                s
            }
            ResetMode::Commit => {
                let mut s = self.flypy.confirmed_text();
                if !self.flypy.en_run.is_empty() {
                    s.push_str(&en_run);
                } else {
                    s.push_str(&self.flypy.preedit_unconfirmed);
                }
                if let Some(p) = &self.punct_popup {
                    s.push_str(p.preedit_suffix());
                }
                s
            }
            ResetMode::Discard => String::new(),
        };
        self.clear_all();
        self.view(true, commit)
    }

    fn flypy_confirm_decoded_and_take_trailing(&mut self) -> String {
        let decoded_spans: usize = self.flypy.decoded.iter().map(|d| d.span_len).sum();
        let consumed_keys = (decoded_spans * 2).min(self.flypy.raw_buf.len());
        if !self.flypy.decoded.is_empty() && consumed_keys > 0 {
            let word = self.flypy.decoded_text();
            let raw: String = self.flypy.raw_buf.drain(..consumed_keys).collect();
            let parts = std::mem::take(&mut self.flypy.decoded);
            let reading = if parts.len() == 1 {
                parts[0].reading.clone()
            } else {
                Vec::new()
            };
            let decoded_parts = if parts.len() > 1 { parts } else { Vec::new() };
            self.flypy.confirmed.push(FlypyConfirmed {
                word,
                reading,
                raw,
                displaced: None,
                is_new: false,
                is_single_key: false,
                decoded_parts,
                displaced_new: Vec::new(),
                is_english: false,
                is_ascii_symbol: false,
                en_verbatim: false,
                en_own: None,
                en_mixed_learn: None,
            });
        } else {
            self.flypy.decoded.clear();
            if let Some((word, key_len)) = self.flypy.promoted_mixed.take() {
                let consumed_keys = key_len.min(self.flypy.raw_buf.len());
                if consumed_keys > 0 {
                    let raw: String = self.flypy.raw_buf.drain(..consumed_keys).collect();
                    self.flypy.confirmed.push(FlypyConfirmed {
                        word,
                        reading: Vec::new(),
                        raw,
                        displaced: None,
                        is_new: false,
                        is_single_key: false,
                        decoded_parts: Vec::new(),
                        displaced_new: Vec::new(),
                        is_english: false,
                        is_ascii_symbol: false,
                        en_verbatim: false,
                        en_own: None,
                        en_mixed_learn: None,
                    });
                }
            }
        }
        let trailing = std::mem::take(&mut self.flypy.raw_buf);
        self.flypy.trailing_raw.clear();
        self.flypy.preedit_unconfirmed.clear();
        self.flypy.cand_meta.clear();
        self.flypy.rerank_readings.clear();
        self.flypy.promoted_mixed = None;
        self.path.clear();
        self.unigram_spans.clear();
        self.cands = None;
        self.invalidate();
        trailing
    }

    fn flypy_end_run(&mut self) {
        self.clear_pred();
        let convert = self.run_apostrophe_is_pause();
        let shown = self.flypy.take_en_run_shown();
        let verbatim = std::mem::take(&mut self.flypy.en_run_ascii);
        if shown.is_empty() {
            return;
        }
        let (raw, word, pause) = self.finish_run_text(&shown, !verbatim, convert);
        self.flypy.confirmed.push(FlypyConfirmed::english(word, raw.to_string(), verbatim));
        if pause {
            self.flypy.confirmed.push(FlypyConfirmed::ascii_symbol("、".to_string()));
        }
    }

    fn flypy_run_push(&mut self, c: char) {
        if self.flypy.en_run.len() == ENGLISH_RUN_MAX {
            self.flypy_end_run();
        }
        self.flypy.en_run.push(c);
        self.flypy.en_run_ascii |= self.ascii;
    }

    /// The Shift+letter that opens a run (docs/spec/english-mixed.md §4.8).
    fn flypy_run_push_first(&mut self, upper: char) {
        self.flypy_run_push(upper);
        self.flypy.en_run_lower = (self.english_lower_first && !self.ascii).then(|| self.flypy.en_run.len() - 1); // the ASCII state: as typed
    }

    fn flypy_restore_last_en_own(&mut self) {
        if let Some(last) = self.flypy.confirmed.last_mut() {
            if let Some(own) = last.en_own.take() {
                last.word = own;
            }
        }
    }

    fn flypy_mixed_english(&self) -> Option<String> {
        if !self.english {
            return None;
        }
        if self.flypy.confirmed.is_empty() {
            return self.mixed_english(0);
        }
        let last = self.flypy.confirmed.last().filter(|c| c.is_english)?;
        let w = last.en_own.as_deref().unwrap_or(&last.word);
        ((1..=16).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| w.to_string())
    }

    fn flypy_sync_mixed_prefix(
        english: bool,
        mixed: Option<&MixedTable>,
        confirmed: &mut [FlypyConfirmed],
        reading: &[String],
        expected_han: Option<&str>,
    ) {
        if !english {
            return;
        }
        let Some(table) = mixed else { return };
        let Some(last) = confirmed.last_mut().filter(|c| c.is_english) else { return };
        let Some(full) = table.get(&last.word, reading) else { return };
        if let Some(han) = expected_han {
            if full.get(last.word.len()..) != Some(han) {
                return;
            }
        }
        let Some(prefix) = full.get(..last.word.len()) else { return };
        if prefix != last.word {
            let old = std::mem::replace(&mut last.word, prefix.to_string());
            last.en_own = Some(old);
        }
    }

    fn flypy_sync_mixed_casing_parts(english: bool, mixed: Option<&MixedTable>, decoded: &[FlypyDecodedWord], confirmed: &mut [FlypyConfirmed]) {
        let Some(first) = decoded.first().filter(|d| d.is_mixed) else { return };
        Self::flypy_sync_mixed_prefix(english, mixed, confirmed, &first.reading, None);
    }

    fn flypy_sync_mixed_casing(&mut self) {
        Self::flypy_sync_mixed_casing_parts(self.english, self.mixed.as_deref(), &self.flypy.decoded, &mut self.flypy.confirmed);
    }

    fn flypy_en_completions(&mut self, prefix: &str, cap: usize) -> Vec<String> {
        let index = self.english_index();
        let mut hits: Vec<(&str, Option<u64>)> = index.completions(prefix).collect();
        let order = |a: &(&str, Option<u64>), b: &(&str, Option<u64>)| b.1.cmp(&a.1).then(a.0.cmp(b.0));
        if cap > 0 && hits.len() > cap {
            hits.select_nth_unstable_by(cap - 1, order);
            hits.truncate(cap);
        }
        hits.sort_by(order);
        hits.into_iter()
            .map(|(w, _)| self.effective_english_table_get(w).unwrap_or(w).to_string())
            .collect()
    }

    /// Classifies a lowercase ASCII slice for Flypy raw-English matching.
    fn flypy_english_match(&self, s: &str) -> FlypyEnglishMatch {
        if !(2..=ENGLISH_RUN_MAX).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_lowercase()) {
            return FlypyEnglishMatch::default();
        }
        let in_table = english_table().contains_key(s);
        let in_auto = s.len() >= 3 && self.auto_table.as_ref().is_some_and(|t| t.has(s));
        FlypyEnglishMatch { valid: true, known: in_table || in_auto, writing: self.effective_english_table_get(s) }
    }

    fn flypy_raw_english_items(&mut self, segs: &[crate::flypy::FlySeg], decoded_n: usize) -> (bool, Vec<(String, bool)>) {
        if !self.english {
            return (false, Vec::new());
        }
        let raw = self.flypy.raw_buf.clone();
        let en = self.flypy_english_match(&raw);
        if !en.valid {
            return (false, Vec::new());
        }
        let has_raw = segs.iter().any(|s| matches!(s, crate::flypy::FlySeg::Raw { .. }));
        if !(has_raw || en.known) {
            return (false, Vec::new());
        }
        let promote = decoded_n == 0 || (has_raw && en.known);
        let mut items: Vec<(String, bool)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(w) = en.writing {
            seen.insert(w.to_string());
            items.push((w.to_string(), false));
        }
        if seen.insert(raw.clone()) {
            items.push((raw.clone(), true));
        }
        if decoded_n == 0 && has_raw && self.predict_on && self.en_complete {
            const RAW_EN_COMPLETE_CAP: usize = 5;
            for word in self.flypy_en_completions(&raw, RAW_EN_COMPLETE_CAP) {
                if seen.insert(word.clone()) {
                    items.push((word, false));
                }
            }
        }
        (promote, items)
    }

    fn flypy_raw_mixed_items(
        &self,
        segs: &[crate::flypy::FlySeg],
        decoded_n: usize,
        trailing_key: Option<char>,
        has_full_lex_word: bool,
    ) -> (bool, Vec<(String, usize)>) {
        if !self.english {
            return (false, Vec::new());
        }
        let Some(table) = self.mixed.as_deref() else {
            return (false, Vec::new());
        };
        let has_raw = segs.iter().any(|s| matches!(s, crate::flypy::FlySeg::Raw { .. }));
        let whole_en_known = self.flypy_english_match(&self.flypy.raw_buf).known;
        let raw_len = self.flypy.raw_buf.len();
        let hits: Vec<(usize, usize, String)> = table
            .match_flypy_raw(&self.shuangpin_scheme, &self.flypy.raw_buf)
            .into_iter()
            .filter(|m| m.en_len >= 2 || (m.en_len == 1 && has_raw && decoded_n == 0))
            .map(|m| (m.en_len, m.key_len, m.writing.to_string()))
            .collect();
        let Some(&(first_en_len, first_key_len, _)) = hits.first() else {
            return (false, Vec::new());
        };
        let promote = !whole_en_known
            && ((has_raw && decoded_n == 0)
                || (first_en_len >= 2
                    && first_key_len == raw_len
                    && (has_raw || trailing_key.is_some() || !has_full_lex_word)));
        let items = hits.into_iter().map(|(_, key_len, writing)| (writing, key_len)).collect();
        (promote, items)
    }

    /// When a valid Flypy Chinese prefix is followed by raw segments forming an English or mixed word
    /// (e.g. `dcgithub`, `dcrust`, `dcchatgpt`, `vegecpvi`), returns the prefix syllable count `k` (`1..=n`).
    fn flypy_trailing_en_split(&self, segs: &[crate::flypy::FlySeg], n: usize) -> Option<usize> {
        if !self.english || n == 0 || !segs.iter().any(|s| matches!(s, crate::flypy::FlySeg::Raw { .. })) {
            return None;
        }
        let whole_mixed = self.mixed.as_deref().is_some_and(|t| {
            t.match_flypy_raw(&self.shuangpin_scheme, &self.flypy.raw_buf)
                .iter()
                .any(|m| m.en_len >= 2 && m.key_len == self.flypy.raw_buf.len())
        });
        if self.flypy_english_match(&self.flypy.raw_buf).known || whole_mixed {
            return None;
        }
        for k in (1..=n).rev() {
            let Some(tail) = self.flypy.raw_buf.get(2 * k..) else { continue };
            let tail_mixed = self
                .mixed
                .as_deref()
                .is_some_and(|t| t.match_flypy_raw(&self.shuangpin_scheme, tail).iter().any(|m| m.en_len >= 2 && m.key_len == tail.len()));
            if self.flypy_english_match(tail).known || tail_mixed {
                return Some(k);
            }
        }
        None
    }

    fn dispatch_flypy_run(&mut self, k: Key, ms: bool, ctrl_bs: bool, old_pred: Vec<Pred>) -> Result<Output, EngineError> {
        let m = k.modifiers;
        let is_char = k.kind == KeyKind::Char;
        let is_keypad = k.kind == KeyKind::Keypad;
        if is_char && (m == 0 || m == MOD_SHIFT) && k.ch.is_ascii_alphabetic() {
            let c = if m == MOD_SHIFT { k.ch.to_ascii_uppercase() } else { k.ch.to_ascii_lowercase() };
            // docs/spec/english-mixed.md §4.2: Shift+letter behind an apostrophe that types `、` starts the next word (`Mac、Windows`).
            if m == MOD_SHIFT && self.flypy.en_run.ends_with('\'') && self.run_apostrophe_is_pause() {
                self.flypy_end_run();
                self.flypy_run_push_first(c);
            } else {
                self.flypy_run_push(c);
            }
            self.pred_dirty = true;
            return self.handled();
        }
        if is_char && m == 0 && k.ch == '\'' && !self.ascii && takes_apostrophe(&self.flypy.en_run) {
            self.flypy_run_push('\'');
            self.pred_dirty = true;
            return self.handled();
        }
        if (is_char || is_keypad) && m == 0 && (k.ch.is_ascii_digit() || k.ch == '-') {
            // Behind such an apostrophe the key sends all in one output, as a mark does: a key taken and then passed on is lost under IMM32 (docs/spec/windows-tip.md §5.4).
            if self.flypy.en_run.ends_with('\'') && self.run_apostrophe_is_pause() {
                let p = if is_keypad && self.fw() { full_ascii(k.ch) } else { k.ch };
                self.flypy_end_run();
                let mut commit = self.flypy.confirmed_text();
                commit.push(p);
                self.learn_flypy_commit();
                self.clear_all();
                return Ok(self.view(true, commit));
            }
            self.flypy_run_push(k.ch);
            self.pred_dirty = true;
            return self.handled();
        }
        match k.kind {
            KeyKind::Backspace if m == 0 => {
                self.flypy.en_run.pop();
                self.flypy.trim_en_run_lower();
                self.flypy.en_run_ascii &= !self.flypy.en_run.is_empty();
                if self.flypy.en_run.is_empty() {
                    self.clear_pred();
                    if self.flypy.is_empty() {
                        self.clear_all();
                    }
                } else {
                    self.pred_dirty = true;
                }
                self.handled()
            }
            KeyKind::Esc if m == 0 => {
                self.flypy.en_run.clear();
                self.flypy.en_run_ascii = false;
                self.flypy.en_run_lower = None;
                self.clear_pred();
                if self.flypy.is_empty() {
                    self.clear_all();
                }
                self.handled()
            }
            KeyKind::Space if m == 0 => {
                if !self.flypy.en_run_ascii && self.english {
                    let u = self.flypy.en_run.clone();
                    let lower = u.to_ascii_lowercase();
                    let is_known_en = english_table().contains_key(&lower) || self.auto_table.as_ref().is_some_and(|t| t.has(&lower));
                    if !is_known_en {
                        let (up_len, mixed_matches) = self.flypy_en_run_mixed_rows(&u, false);
                        if up_len >= 2 {
                            if let Some(rm) = mixed_matches.into_iter().next() {
                                if let (Some(en_part), Some(han_part)) = (rm.word.get(..up_len), rm.word.get(up_len..)) {
                                    let orig_prefix = &u[..up_len];
                                    let tail = &u[up_len..];
                                    self.flypy.en_run.clear();
                                    self.flypy.en_run_ascii = false;
                                    self.flypy.en_run_lower = None;
                                    self.clear_pred();
                                    self.flypy_push_mixed_split(orig_prefix.to_string(), en_part, han_part, rm.reading, tail.to_string(), None);
                                    return self.handled();
                                }
                            }
                        }
                    }
                }
                self.flypy_end_run();
                self.handled()
            }
            KeyKind::Enter if m == 0 || m == MOD_SHIFT => {
                self.flypy_end_run();
                let commit = self.flypy.confirmed_text();
                self.learn_flypy_commit();
                self.clear_all();
                Ok(self.view(m & MOD_SHIFT == 0, commit))
            }
            _ => {
                if is_keypad && m == 0 {
                    let p = if self.fw() { full_ascii(k.ch) } else { k.ch };
                    self.flypy_end_run();
                    let mut commit = self.flypy.confirmed_text();
                    commit.push(p);
                    self.learn_flypy_commit();
                    self.clear_all();
                    return Ok(self.view(true, commit));
                }
                if self.is_flypy_backtick_leader_key(k, ms) {
                    self.flypy_end_run();
                    self.punct_popup = Some(PunctPopup::Leader { ms });
                    return self.handled();
                }
                let punct = if is_char {
                    self.flypy_punct(k.ch, m, ms, ctrl_bs)
                        .or_else(|| if ms { self.ms_punct_of(k.ch, m, true).map(|c| Cow::Owned(c.to_string())) } else { None })
                } else {
                    None
                };
                if let Some(p) = punct {
                    self.flypy_end_run();
                    let mut commit = self.flypy.confirmed_text();
                    commit.push_str(&p);
                    self.learn_flypy_commit();
                    self.clear_all();
                    return Ok(self.view(true, commit));
                }
                self.pred = old_pred;
                self.handled()
            }
        }
    }

    fn flypy_delete_previous_word(&mut self) -> Result<Output, EngineError> {
        self.clear_pred();
        if !self.flypy.en_run.is_empty() {
            truncate_previous_ascii_word(&mut self.flypy.en_run);
            self.flypy.trim_en_run_lower();
            if !self.flypy.en_run.is_empty() {
                self.pred_dirty = true;
                return self.handled();
            }
            self.flypy.en_run_ascii = false;
        } else if !self.flypy.raw_buf.is_empty() {
            let raw_len = self.flypy.raw_buf.len();
            let keep = if let Some((_, end)) = self.flypy.promoted_mixed.as_ref() {
                // The promoted mixed word is shown as one unit, optionally followed by raw keys.
                if *end < raw_len { *end } else { 0 }
            } else if !self.flypy.trailing_raw.is_empty() {
                raw_len - self.flypy.trailing_raw.len()
            } else {
                self.flypy.decoded.last().map_or(0, |word| raw_len.saturating_sub(2 * word.span_len))
            };
            self.flypy.raw_buf.truncate(keep);
        } else {
            while self.flypy.confirmed.last().is_some_and(|last| last.is_ascii_symbol && last.word == " ") {
                self.flypy.confirmed.pop();
            }
            if let Some(last) = self.flypy.confirmed.last_mut().filter(|word| word.decoded_parts.len() > 1) {
                // Starting an English run can confirm several decoded words together.
                let removed = last.decoded_parts.pop().unwrap();
                last.raw.truncate(last.raw.len().saturating_sub(2 * removed.span_len));
                last.word = last.decoded_parts.iter().map(|part| part.word.as_str()).collect();
                last.reading.clear();
                last.displaced = None;
                last.displaced_new.clear();
            } else {
                self.flypy.confirmed.pop();
            }
        }
        if self.flypy.is_empty() {
            self.clear_all();
        } else {
            self.refresh_flypy()?;
        }
        self.handled()
    }

    /// Resolves a Flypy/Pinyin punctuation keycap into `(mark, from_half_punct)` across `Ctrl+\`, `half_punct_of`, and `punct_layout` 0–3 (`docs/spec/keys-and-composition.md` §2.3, §8.1).
    fn flypy_punct_with_origin(&self, ch: char, m: u32, ms: bool, ctrl_bs: bool) -> Option<(Cow<'static, str>, bool)> {
        if ctrl_bs {
            return Some((Cow::Borrowed("、"), false));
        }
        if m == MOD_SHIFT {
            if ms {
                return None;
            }
            if let Some(c) = self.half_punct_of(ch, MOD_SHIFT, true) {
                return Some((Cow::Owned(c.to_string()), true));
            }
            if self.punct_layout == 3 && matches!(self.layout, Layout::Flypy | Layout::Pinyin) {
                return SHIFT_PUNCT_3.iter().find(|&&(k, _)| k == ch).map(|&(_, p)| (Cow::Borrowed(p), false));
            }
            return self
                .punct_of(&SHIFT_PUNCT_2, &SHIFT_PUNCT_1, &SHIFT_PUNCT, ch)
                .map(|c| (Cow::Owned(c.to_string()), false));
        }
        if m == 0 {
            match ch {
                ',' => return Some((Cow::Borrowed("，"), false)),
                '.' => return Some((Cow::Borrowed("。"), false)),
                ';' => return Some((Cow::Borrowed("；"), false)),
                '/' => return Some((Cow::Borrowed("／"), false)),
                '`' | '[' | ']' | '\\' | '\'' if !ms => {
                    if let Some(c) = self.half_punct_of(ch, 0, true) {
                        return Some((Cow::Owned(c.to_string()), true));
                    }
                    if self.punct_layout == 3 && matches!(self.layout, Layout::Flypy | Layout::Pinyin) {
                        return PLAIN_PUNCT_3.iter().find(|&&(k, _)| k == ch).map(|&(_, p)| (Cow::Borrowed(p), false));
                    }
                    return self
                        .punct_of(&PLAIN_PUNCT_2, &PLAIN_PUNCT_1, &PLAIN_PUNCT, ch)
                        .map(|c| (Cow::Owned(c.to_string()), false));
                }
                _ => return None,
            }
        }
        None
    }

    fn flypy_punct(&self, ch: char, m: u32, ms: bool, ctrl_bs: bool) -> Option<Cow<'static, str>> {
        self.flypy_punct_with_origin(ch, m, ms, ctrl_bs).map(|(p, _)| p)
    }

    /// Whether `k` is an unmodified backtick (`` ` ``) that opens `PunctPopup::Leader` in Flypy/Pinyin under scheme `ms` (`docs/spec/keys-and-composition.md` §2.3, §4.1.1 rule 2b).
    pub(super) fn is_flypy_backtick_leader_key(&self, k: Key, ms: bool) -> bool {
        k.kind == KeyKind::Char && k.modifiers == 0 && k.ch == '`' && !self.ascii && (ms || self.half_punct_of('`', 0, true).is_none())
    }

    /// Clears `self.punct_popup` and commits `[composition] + mark` atomically for Flypy/Pinyin, learning any active Chinese composition (`docs/spec/keys-and-composition.md` §2.3, `docs/spec/pinyin.md` §3.3).
    fn commit_punct_popup_choice(&mut self, mark: &str) -> Output {
        self.punct_popup = None;
        if self.layout == Layout::Pinyin {
            let mut st = std::mem::take(&mut self.pinyin);
            if st.is_empty() {
                self.clear_left();
                self.pinyin = st;
                return self.pinyin_view(true, mark.to_string());
            }
            let mut text = Self::pinyin_best_text(&st);
            text.push_str(mark);
            self.pinyin_learn_commit(&mut st);
            self.pinyin_done(&mut st);
            self.pinyin = st;
            return self.pinyin_view(true, text);
        }
        if self.flypy.is_empty() {
            self.clear_left();
            return self.view(true, mark.to_string());
        }
        let mut commit = self.shown().0;
        commit.push_str(mark);
        self.learn_flypy_commit();
        self.clear_all();
        self.view(true, commit)
    }

    /// Handles keys while `PunctPopup` (`Leader` or `Window`) is active for `Layout::Flypy` and `Layout::Pinyin` (`docs/spec/keys-and-composition.md` §2.3, `docs/spec/pinyin.md` §3.3).
    fn dispatch_punct_popup(&mut self, k: Key) -> Result<Output, EngineError> {
        let (is_window, ms, win_vertical) = match &self.punct_popup {
            Some(PunctPopup::Leader { ms }) => (false, *ms, false),
            Some(PunctPopup::Window { cands, .. }) => (true, cands.ms, cands.vertical),
            None => return self.handled(),
        };
        let m = k.modifiers;
        let is_char = k.kind == KeyKind::Char;
        let is_keypad = k.kind == KeyKind::Keypad;

        // PageUp / PageDown work only when a vertical punctuation candidate window is open without modifiers.
        if matches!(k.kind, KeyKind::PageUp | KeyKind::PageDown) {
            if is_window && m == 0 && win_vertical {
                let delta = if k.kind == KeyKind::PageUp { -1 } else { 1 };
                if let Some(PunctPopup::Window { cands, .. }) = &mut self.punct_popup {
                    Self::page_cands(cands, delta);
                }
                return self.handled();
            }
            return self.passthrough(String::new());
        }

        // Cmd+Backspace in an open punctuation window is an eaten no-op (do not touch underlying Chinese candidates).
        if k.kind == KeyKind::Backspace && m & MOD_COMMAND != 0 && is_window {
            return self.handled();
        }

        // Key scheme 1 rule 1m (and scheme 0 with `ctrl_punct`): drop popup and commit composition + mark.
        if self.ctrl_punct_on(ms) && is_char && !self.ascii {
            if let Some(p) = ms_ctrl_punct_of(k.ch, m) {
                let mut buf = [0u8; 4];
                return Ok(self.commit_punct_popup_choice(p.encode_utf8(&mut buf)));
            }
        }

        // Rule 1o: Option / Option+Shift full-width keys are eaten without altering popup state.
        if !self.ascii && is_char && m & !MOD_SHIFT == MOD_OPTION && option_char(k.ch, m & MOD_SHIFT != 0).is_some() {
            self.eaten = true;
            self.mark_noop();
            return self.handled();
        }

        // Rule 1w (key_scheme == 0): Option+Backspace cancels the popup while keeping the underlying composition.
        if self.key_scheme == 0 && !ms && k.kind == KeyKind::Backspace && m == MOD_OPTION {
            self.punct_popup = None;
            return self.handled();
        }

        let ctrl_bs = self.is_ctrl_backslash(k, ms);
        // Rule 1: pass through unsupported modifier combinations.
        if m & (MOD_OPTION | MOD_COMMAND | MOD_CAPSLOCK) != 0 || (m & MOD_CONTROL != 0 && !ctrl_bs) {
            return self.passthrough(String::new());
        }

        // Ctrl+\ under scheme 0/2 commits composition + 、 immediately from both Leader and Window.
        if ctrl_bs {
            return Ok(self.commit_punct_popup_choice("、"));
        }

        if !is_window {
            match k.kind {
                KeyKind::Esc | KeyKind::Backspace => {
                    self.punct_popup = None;
                    return self.handled();
                }
                KeyKind::Enter if m == 0 || m == MOD_SHIFT => {
                    return Ok(self.commit_punct_popup_choice("`"));
                }
                KeyKind::Char => {
                    let resolved = if ms {
                        ms_backtick_of(k.ch, m).map(|p| (Cow::Owned(p.to_string()), false))
                    } else {
                        self.flypy_punct_with_origin(k.ch, m, false, false)
                    };
                    if let Some((mark, from_half_punct)) = resolved {
                        let list = self.punct_candidates_for(&mark, from_half_punct, ms, true);
                        if list.len() > 1 {
                            let cands = Cands::new(
                                list.into_iter().map(|s| (s, 1)).collect(),
                                self.cand_vertical,
                                ms,
                                ms && self.vertical_expand,
                            );
                            self.punct_popup = Some(PunctPopup::Window {
                                mark: mark.into_owned(),
                                cands,
                            });
                            return self.handled();
                        }
                        return Ok(self.commit_punct_popup_choice(&mark));
                    }
                }
                _ => {}
            }
            return self.handled();
        }

        if (is_char || is_keypad) && m == 0 && ('1'..='9').contains(&k.ch) {
            let d = k.ch as usize - '1' as usize;
            let chosen = match &self.punct_popup {
                Some(PunctPopup::Window { cands, .. }) => cands.digit_index(d).map(|idx| cands.list[idx].0.clone()),
                _ => None,
            };
            if let Some(word) = chosen {
                return Ok(self.commit_punct_popup_choice(&word));
            }
            return self.handled();
        }
        if is_char && m == 0 && (k.ch == '-' || k.ch == '=') {
            let delta = if k.ch == '-' { -1 } else { 1 };
            if let Some(PunctPopup::Window { cands, .. }) = &mut self.punct_popup {
                Self::page_cands(cands, delta);
            }
            return self.handled();
        }
        match k.kind {
            KeyKind::Space if m == 0 => {
                if let Some(PunctPopup::Window { cands, .. }) = &self.punct_popup {
                    if let Some((word, _)) = cands.list.get(cands.sel) {
                        let word = word.clone();
                        return Ok(self.commit_punct_popup_choice(&word));
                    }
                }
            }
            KeyKind::Enter => {
                if m == MOD_SHIFT && ms {
                    self.punct_popup = None;
                    return self.handled();
                }
                if let Some(PunctPopup::Window { cands, .. }) = &self.punct_popup {
                    if let Some((word, _)) = cands.list.get(cands.sel) {
                        let word = word.clone();
                        return Ok(self.commit_punct_popup_choice(&word));
                    }
                }
            }
            KeyKind::Esc | KeyKind::Backspace => {
                self.punct_popup = None;
                return self.handled();
            }
            KeyKind::Up | KeyKind::Down | KeyKind::Left | KeyKind::Right | KeyKind::Tab | KeyKind::End => {
                if let Some(PunctPopup::Window { cands, .. }) = &mut self.punct_popup {
                    Self::nav_cands(cands, k);
                }
                return self.handled();
            }
            _ => {}
        }
        self.handled()
    }

    fn dispatch_flypy(&mut self, k: Key) -> Result<Output, EngineError> {
        if self.punct_popup.is_some() {
            return self.dispatch_punct_popup(k);
        }
        let m = k.modifiers;
        let is_char = k.kind == KeyKind::Char;
        let is_keypad = k.kind == KeyKind::Keypad;
        let ms = self.cands.as_ref().map_or(self.key_scheme == 1, |c| c.ms);

        // PageUp / PageDown work when a vertical candidate window is open without modifiers.
        if matches!(k.kind, KeyKind::PageUp | KeyKind::PageDown) && !(m == 0 && self.cands.as_ref().is_some_and(|c| c.vertical)) {
            return self.passthrough(String::new());
        }

        // Cmd+Backspace forgets highlighted prediction-row item while entered (before rule 1).
        if let (KeyKind::Backspace, true, Some(sel)) = (k.kind, m & MOD_COMMAND != 0, self.pred_sel) {
            if self.pred[sel].key == EN_WORD_KEY {
                return self.handled();
            }
            let Pred { word, reading, .. } = &self.pred[sel];
            let (word, reading) = (word.clone(), reading.clone());
            for item in &mut self.flypy.confirmed {
                if item.en_mixed_learn.as_ref().is_some_and(|(_, r, w)| r == &reading && w == &word) {
                    item.en_mixed_learn = None;
                }
            }
            self.forget_entry(&reading, &word);
            self.recompute_pred();
            if !self.pred.is_empty() {
                self.pred_sel = Some(self.pred.iter().position(|p| p.word == word).unwrap_or(0));
            }
            return self.handled();
        }

        // Cmd+Backspace forgets highlighted lexicon/learned candidate while composing.
        if k.kind == KeyKind::Backspace && m & MOD_COMMAND != 0 && self.cands.is_some() {
            self.forget_highlighted()?;
            return self.handled();
        }

        // Key scheme 1 rule 1m: Ctrl+<symbol> and Ctrl+Shift+<symbol> full-width punctuation; under key scheme 0 with `ctrl_punct` too.
        // Not in the ASCII state, as in `dispatch_key` and pinyin mode: the keys pass on. An open English run ends first and is sent with the rest
        // (docs/spec/english-mixed.md §4.2), as the other marks do in `dispatch_flypy_run`.
        if self.ctrl_punct_on(ms) && is_char && !self.ascii {
            if let Some(p) = ms_ctrl_punct_of(k.ch, m) {
                if !self.flypy.en_run.is_empty() {
                    self.flypy_end_run();
                }
                if self.flypy.is_empty() {
                    self.clear_left();
                    return Ok(self.view(true, p.to_string()));
                }
                let mut commit = self.shown().0;
                commit.push(p);
                self.learn_flypy_commit();
                self.clear_all();
                return Ok(self.view(true, commit));
            }
        }

        // Rule 1o: Option / Option+Shift full-width characters outside the ASCII state. An open English run ends first and is sent with the rest, as in rule 1m;
        // with its prediction row entered, and with anything else composed, the key is eaten.
        if !self.ascii && is_char && m & !MOD_SHIFT == MOD_OPTION {
            if let Some(p) = option_char(k.ch, m & MOD_SHIFT != 0) {
                if !self.flypy.en_run.is_empty() && self.cands.is_none() && self.pred_sel.is_none() {
                    self.flypy_end_run();
                    let mut commit = self.shown().0;
                    commit.push(p);
                    self.learn_flypy_commit();
                    self.clear_all();
                    return Ok(self.view(true, commit));
                }
                if !self.flypy.is_empty() {
                    self.eaten = true;
                    return self.handled();
                }
                self.clear_left();
                return Ok(self.view(true, p.to_string()));
            }
        }

        if self.key_scheme == 0 && !ms && k.kind == KeyKind::Backspace && m == MOD_OPTION && !self.flypy.is_empty() {
            return self.flypy_delete_previous_word();
        }
        let ctrl_bs = self.is_ctrl_backslash(k, ms);
        // Rule 1: pass through unsupported modifier combinations.
        if m & (MOD_OPTION | MOD_COMMAND | MOD_CAPSLOCK) != 0 || (m & MOD_CONTROL != 0 && !ctrl_bs) {
            return self.passthrough(String::new());
        }

        // In-composition ASCII state (`set_ascii(1)`).
        if self.ascii && self.ascii_on() {
            // Shift+Space too, as in `dispatch_key` (Shift still held after a capital).
            if k.kind == KeyKind::Space
                && (m == 0 || m == MOD_SHIFT)
                && self.cands.is_none()
                && self.pred_sel.is_none()
                && self.flypy.raw_buf.is_empty()
                && (!self.flypy.en_run.is_empty() || self.flypy.confirmed.last().is_some_and(FlypyConfirmed::is_ascii_token))
            {
                if !self.flypy.en_run.is_empty() {
                    self.flypy_end_run();
                }
                self.clear_pred();
                self.flypy.confirmed.push(FlypyConfirmed::ascii_symbol(" ".to_string()));
                return self.handled();
            }
            if is_char && m == 0 && ('!'..='~').contains(&k.ch) {
                self.cands = None;
                self.clear_pred();
                if self.flypy.en_run.is_empty() && !self.flypy.raw_buf.is_empty() {
                    let trailing = self.flypy_confirm_decoded_and_take_trailing();
                    if self.english {
                        for ch in trailing.chars() {
                            self.flypy_run_push(ch);
                        }
                    }
                }
                if !(k.ch.is_ascii_alphanumeric() || ",.;/-".contains(k.ch)) {
                    if !self.flypy.en_run.is_empty() {
                        self.flypy_end_run();
                    }
                    self.flypy.confirmed.push(FlypyConfirmed::ascii_symbol(k.ch.to_string()));
                    return self.handled();
                }
                self.flypy_run_push(k.ch);
                return self.handled();
            }
            if is_keypad {
                if m == 0 && !self.flypy.is_empty() {
                    self.cands = None;
                    self.clear_pred();
                    if self.flypy.en_run.is_empty() && !self.flypy.raw_buf.is_empty() {
                        let trailing = self.flypy_confirm_decoded_and_take_trailing();
                        if self.english {
                            for ch in trailing.chars() {
                                self.flypy_run_push(ch);
                            }
                        }
                    }
                    if !matches!(k.ch, '0'..='9' | '.' | '/' | '-') {
                        if !self.flypy.en_run.is_empty() {
                            self.flypy_end_run();
                        }
                        self.flypy.confirmed.push(FlypyConfirmed::ascii_symbol(k.ch.to_string()));
                        return self.handled();
                    }
                    self.flypy_run_push(k.ch);
                    return self.handled();
                }
                if m == MOD_SHIFT {
                    if self.cands.is_some() || !self.flypy.is_empty() {
                        return self.handled();
                    }
                    return self.passthrough(String::new());
                }
            }
        }

        // Entered prediction row on an open Shift English run.
        let was_pred_entered = self.pred_sel.is_some();
        if let Some(sel) = self.pred_sel {
            let len = self.pred.len();
            let digit = ((is_char || is_keypad) && m == 0 && ('1'..='9').contains(&k.ch)).then(|| k.ch as usize - '1' as usize);
            match (k.kind, digit) {
                (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                    if d < len {
                        return self.choose_pred(d);
                    }
                    return self.handled();
                }
                (KeyKind::Left, _) => self.pred_sel = Some(sel.saturating_sub(1)),
                (KeyKind::Right, _) => self.pred_sel = Some((sel + 1).min(len - 1)),
                (KeyKind::Up, _) if self.cand_vertical => self.pred_sel = Some(sel.saturating_sub(1)),
                (KeyKind::Down, _) if self.cand_vertical => self.pred_sel = Some((sel + 1).min(len - 1)),
                (KeyKind::Tab, _) if m & MOD_SHIFT == 0 => self.pred_sel = Some((sel + 1).min(len - 1)),
                (KeyKind::Tab, _) | (KeyKind::Esc, _) => self.pred_sel = None,
                (KeyKind::Enter, _) => return self.choose_pred(sel),
                (KeyKind::Space, _) if m == 0 => return self.choose_pred(sel),
                _ => self.pred_sel = None,
            }
            if matches!(k.kind, KeyKind::Left | KeyKind::Right | KeyKind::Tab | KeyKind::Esc)
                || (self.cand_vertical && matches!(k.kind, KeyKind::Up | KeyKind::Down))
            {
                return self.handled();
            }
        }

        let old_pred = std::mem::take(&mut self.pred);
        if !was_pred_entered
            && ((k.kind == KeyKind::Tab && (m == 0 || m == MOD_SHIFT)) || (k.kind == KeyKind::Down && m == 0))
            && !old_pred.is_empty()
            && self.cands.is_none()
        {
            self.pred = old_pred;
            self.pred_sel = Some(0);
            return self.handled();
        }

        if !self.flypy.en_run.is_empty() {
            return self.dispatch_flypy_run(k, ms, ctrl_bs, old_pred);
        }

        if self.flypy.is_empty() {
            if is_char && m == 0 && k.ch.is_ascii_lowercase() {
                self.flypy.raw_buf.push(k.ch);
                self.refresh_flypy()?;
                return self.handled();
            }
            if is_char && m == MOD_SHIFT && k.ch.is_ascii_alphabetic() && self.english {
                self.flypy_run_push_first(k.ch.to_ascii_uppercase());
                self.pred_dirty = true;
                return self.handled();
            }
            if self.is_flypy_backtick_leader_key(k, ms) {
                self.punct_popup = Some(PunctPopup::Leader { ms });
                return self.handled();
            }
            if is_char {
                if let Some(p) = self.flypy_punct(k.ch, m, ms, ctrl_bs) {
                    self.clear_left();
                    return Ok(self.view(true, p.into_owned()));
                }
            }
            return self.passthrough(String::new());
        }

        // Composing state:
        // 0. Shift+<letter> confirms any decoded prefix (and carries undecodable trailing raw) into a new English run.
        if is_char && m == MOD_SHIFT && k.ch.is_ascii_alphabetic() && self.english {
            self.cands = None;
            self.clear_pred();
            let trailing = self.flypy_confirm_decoded_and_take_trailing();
            for ch in trailing.chars() {
                self.flypy_run_push(ch);
            }
            self.flypy_run_push_first(k.ch.to_ascii_uppercase());
            self.pred_dirty = true;
            return self.handled();
        }

        // 1. ASCII lowercase letter (or scheme-valid `';'` on odd key position) appends to buffer (capped at MAX_SYLLABLES * 2 keys).
        if is_char && m == 0 && k.ch.is_ascii_lowercase() {
            let max_keys = MAX_SYLLABLES * 2;
            if self.flypy.raw_buf.len() < max_keys {
                self.flypy.raw_buf.push(k.ch);
                self.refresh_flypy()?;
            }
            return self.handled();
        }
        if is_char && m == 0 && k.ch == ';' && self.flypy.raw_buf.len() % 2 == 1 {
            let max_keys = MAX_SYLLABLES * 2;
            if self.flypy.raw_buf.len() < max_keys {
                let prev = self.flypy.raw_buf.as_bytes()[self.flypy.raw_buf.len() - 1] as char;
                if self.shuangpin_scheme.accepts_semicolon_after(prev) {
                    self.flypy.raw_buf.push(';');
                    self.refresh_flypy()?;
                    return self.handled();
                }
            }
        }

        // 2. Digit 1..=9 (main-row or keypad) picks corresponding item on current candidate page (or eats out-of-range).
        if (is_char || is_keypad) && m == 0 && ('1'..='9').contains(&k.ch) {
            let d = k.ch as usize - '1' as usize;
            if let Some(idx) = self.cands.as_ref().and_then(|c| c.digit_index(d)) {
                return self.flypy_choose(idx);
            }
            return self.handled();
        }
        // 2b. Remaining unmodified keypad keys (`0`, `.`, `+`, `-`, `*`, `/`, `=`) commit best Chinese + literal char atomically.
        if is_keypad && m == 0 {
            let p = if self.fw() { full_ascii(k.ch) } else { k.ch };
            let mut commit = self.shown().0;
            commit.push(p);
            self.learn_flypy_commit();
            self.clear_all();
            return Ok(self.view(true, commit));
        }

        // 3. Plain '-' / '=' and PageUp / PageDown page candidates while composing.
        if ((is_char && m == 0 && (k.ch == '-' || k.ch == '=')) || matches!(k.kind, KeyKind::PageUp | KeyKind::PageDown))
            && m == 0
        {
            if self.cands.is_some() {
                let delta = if k.kind == KeyKind::PageUp || (is_char && k.ch == '-') { -1 } else { 1 };
                if let Some(out) = self.page(delta)? {
                    return Ok(out);
                }
            }
            return self.handled();
        }

        // 4. Space chooses the highlighted candidate, commits a confirmed prefix when the unconfirmed buffer is empty, or eats otherwise (e.g. invalid raw pair).
        if k.kind == KeyKind::Space && m == 0 {
            if let Some(sel) = self.cands.as_ref().map(|c| c.sel) {
                return self.flypy_choose(sel);
            }
            if !self.flypy.confirmed.is_empty() && self.flypy.raw_buf.is_empty() {
                let commit = self.flypy.confirmed_text();
                self.flypy.decoded.clear();
                self.learn_flypy_commit();
                self.clear_all();
                return Ok(self.view(true, commit));
            }
            return self.handled();
        }

        // 5. Enter / Shift+Enter commits finalized composition when ASCII state (`set_ascii(1)`) has no raw buffer
        //    (open `en_run` is handled in `dispatch_flypy_run`); otherwise commits raw ASCII without Chinese learning.
        if k.kind == KeyKind::Enter && (m == 0 || m == MOD_SHIFT) {
            if self.ascii && self.flypy.raw_buf.is_empty() {
                let commit = self.flypy.confirmed_text();
                self.flypy.decoded.clear();
                self.learn_flypy_commit();
                self.clear_all();
                return Ok(self.view(m & MOD_SHIFT == 0, commit));
            }
            let mut raw = self.flypy.confirmed_raw();
            raw.push_str(&self.flypy.raw_buf);
            self.clear_all();
            return Ok(self.view(m & MOD_SHIFT == 0, raw));
        }

        // 6. Esc cancels composition.
        if k.kind == KeyKind::Esc && m == 0 {
            self.clear_all();
            return self.handled();
        }

        // 7. Backspace edits unconfirmed buffer, reopens an English token when mixing/ASCII is on, drops a symbol unit, or pops the last confirmed Chinese prefix back to raw keys.
        if k.kind == KeyKind::Backspace && m == 0 {
            if self.flypy.raw_buf.pop().is_none() {
                if let Some(last) = self.flypy.confirmed.pop() {
                    if last.is_english {
                        if self.english || self.ascii {
                            // docs/spec/english-mixed.md §4.9: as `reopen_token`, whatever the setting is now.
                            let by_table = !last.en_verbatim;
                            let mut letters = if by_table { last.raw } else { last.word };
                            letters.pop();
                            self.flypy.en_run = letters;
                            self.flypy.en_run_lower = None;
                            self.flypy.en_run_ascii = (self.ascii || !by_table) && !self.flypy.en_run.is_empty();
                            if !self.flypy.en_run.is_empty() {
                                self.pred_dirty = true;
                            } else if self.flypy.is_empty() {
                                self.clear_all();
                            }
                            return self.handled();
                        }
                        if self.flypy.is_empty() {
                            self.clear_all();
                        }
                        return self.handled();
                    }
                    if last.is_ascii_symbol {
                        if self.flypy.is_empty() {
                            self.clear_all();
                        }
                        return self.handled();
                    }
                    self.flypy.raw_buf = last.raw;
                }
            }
            if self.flypy.is_empty() {
                self.clear_all();
            } else {
                self.refresh_flypy()?;
            }
            return self.handled();
        }

        // 8. Arrow / Tab candidate navigation.
        if matches!(k.kind, KeyKind::Up | KeyKind::Down | KeyKind::Left | KeyKind::Right | KeyKind::Tab) {
            self.flypy_nav_key(k);
            return self.handled();
        }

        // 9. Punctuation while composing opens backtick leader or commits best shown text + punctuation mark.
        if self.is_flypy_backtick_leader_key(k, ms) {
            self.punct_popup = Some(PunctPopup::Leader { ms });
            return self.handled();
        }
        let punct = if is_char {
            self.flypy_punct(k.ch, m, ms, ctrl_bs)
                .or_else(|| if ms { self.ms_punct_of(k.ch, m, true).map(|c| Cow::Owned(c.to_string())) } else { None })
        } else {
            None
        };
        if let Some(p) = punct {
            let mut commit = self.shown().0;
            commit.push_str(&p);
            self.learn_flypy_commit();
            self.clear_all();
            return Ok(self.view(true, commit));
        }

        // Eat all other keys while composing so Windows `may_eat == true` never loses keys.
        self.handled()
    }

    fn flypy_nav_key(&mut self, k: Key) {
        if let Some(c) = &mut self.cands {
            Self::nav_cands(c, k);
        }
    }

    /// Updates selection and expansion state inside candidate list `c` for arrow and `Tab` keys (`docs/spec/keys-and-composition.md` §4.1, §4.1.1).
    fn nav_cands(c: &mut Cands, k: Key) {
        let len = c.list.len();
        if len == 0 {
            return;
        }
        let (sel, first) = (c.sel, c.first);
        if c.vertical && c.expanded {
            let n = (len - first).min(WIN_EXPAND_PAGE);
            let rel = sel - first;
            let last_first = len.saturating_sub(1) / WIN_EXPAND_PAGE * WIN_EXPAND_PAGE;
            match k.kind {
                KeyKind::Down => {
                    c.sel = (sel + 1) % len;
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
                KeyKind::Up => {
                    c.sel = if sel == 0 { len - 1 } else { sel - 1 };
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
                KeyKind::Right => {
                    let row = rel % PAGE_SIZE;
                    if sel + PAGE_SIZE < first + n {
                        c.sel = sel + PAGE_SIZE;
                    } else {
                        let next_first = if first + WIN_EXPAND_PAGE < len { first + WIN_EXPAND_PAGE } else { 0 };
                        let next_n = (len - next_first).min(WIN_EXPAND_PAGE);
                        c.sel = next_first + row.min(next_n - 1);
                        c.first = next_first;
                    }
                }
                KeyKind::Left => {
                    let row = rel % PAGE_SIZE;
                    let col = rel / PAGE_SIZE;
                    if col > 0 {
                        c.sel = sel - PAGE_SIZE;
                    } else {
                        let prev_first = if first >= WIN_EXPAND_PAGE { first - WIN_EXPAND_PAGE } else { last_first };
                        let prev_n = (len - prev_first).min(WIN_EXPAND_PAGE);
                        let last_col = (prev_n - 1) / PAGE_SIZE;
                        c.sel = prev_first + (last_col * PAGE_SIZE + row).min(prev_n - 1);
                        c.first = prev_first;
                    }
                }
                KeyKind::End if c.ms && k.modifiers == 0 => {
                    c.sel = len - 1;
                    c.first = last_first;
                }
                _ => {}
            }
            return;
        }
        if c.vertical {
            match k.kind {
                KeyKind::Tab | KeyKind::Right if c.win_expand && len > PAGE_SIZE => {
                    c.expanded = true;
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
                KeyKind::Down | KeyKind::Right => {
                    c.sel = if c.ms {
                        if sel + 1 < len { sel + 1 } else { 0 }
                    } else {
                        (sel + 1).min(len - 1)
                    };
                    if c.ms {
                        c.first = c.sel / PAGE_SIZE * PAGE_SIZE;
                    } else if c.sel >= first + PAGE_SIZE {
                        c.first = c.sel + 1 - PAGE_SIZE;
                    }
                }
                KeyKind::Up | KeyKind::Left => {
                    c.sel = if c.ms {
                        if sel > 0 { sel - 1 } else { len.saturating_sub(1) }
                    } else {
                        sel.saturating_sub(1)
                    };
                    if c.ms {
                        c.first = c.sel / PAGE_SIZE * PAGE_SIZE;
                    } else {
                        c.first = first.min(c.sel);
                    }
                }
                KeyKind::End if c.ms && k.modifiers == 0 => {
                    c.sel = len - 1;
                    c.first = (len - 1) / PAGE_SIZE * PAGE_SIZE;
                }
                _ => {}
            }
            return;
        }
        if c.expanded {
            let cols = PAGE_SIZE;
            let (row, col, last_row) = (sel / cols, sel % cols, (len - 1) / cols);
            let below = ((row + 1) * cols + col).min(len - 1);
            match k.kind {
                KeyKind::Down => c.sel = if row == last_row { sel } else { below },
                KeyKind::Up if row == 0 => {
                    c.expanded = false;
                    c.top = 0;
                }
                KeyKind::Up => c.sel = sel - cols,
                KeyKind::Left => c.sel = sel.saturating_sub(1),
                KeyKind::Right | KeyKind::Tab => c.sel = (sel + 1).min(len - 1),
                _ => {}
            }
            if c.expanded {
                c.scroll();
            }
            return;
        }
        match k.kind {
            KeyKind::Up | KeyKind::Left => c.sel = sel.saturating_sub(1),
            KeyKind::Right | KeyKind::Tab => c.sel = (sel + 1).min(len - 1),
            KeyKind::Down => {
                c.expanded = true;
                c.top = sel / PAGE_SIZE;
            }
            _ => {}
        }
    }

    fn rebuild_flypy_cands(
        &mut self,
        segs: &[crate::flypy::FlySeg],
        decoded_n: usize,
        decoded_text: &str,
        lm_en_cmp: Option<(&str, f64)>,
        view: FlypyCandView,
    ) -> FlypyCandPromo {
        self.flypy.cand_meta.clear();
        self.cands = None;
        if decoded_n == 0 {
            return FlypyCandPromo::None;
        }
        let fkb = self.flypy_first_key_bodies();
        let fuzzy = self.effective_fuzzy();
        let colloq = self.colloq_on();
        let today = if self.learning_read && !self.learner.is_empty() { self.today() } else { 0 };
        let new_words = if self.learning_read && self.learner.has_new_words() {
            self.learner.new_word_entries(today, false)
        } else {
            Vec::new()
        };
        // Completion paths only surface active new words (decayed weight >= ACTIVE),
        // while exact_cands retains decaying entries on full readings so Cmd+Backspace can still forget them.
        let active_new_words: Vec<(&[String], &str, f64)> = new_words.iter().copied().filter(|&(_, _, wt)| wt >= crate::learn::ACTIVE).collect();
        let before_confirmed = format!("{}{}", self.left, self.flypy.confirmed_text());
        let user = self.read_user().map(|user| Toneless { user, learner: &self.learner, today });

        let mut list: Vec<(String, usize)> = Vec::new();
        let mut meta: Vec<FlypyCandMeta> = Vec::new();
        let mut seen: HashSet<(String, usize)> = HashSet::new();
        let is_single_lex = self.flypy.decoded.len() == 1;
        let single_reading = if is_single_lex {
            self.flypy.decoded[0].reading.clone()
        } else {
            Vec::new()
        };
        let top_is_mixed = is_single_lex && self.flypy.decoded[0].is_mixed;
        let top_is_new = is_single_lex
            && !top_is_mixed
            && !single_reading.is_empty()
            && !self.in_lexicon(&single_reading, decoded_text)
            && self.learner.new_word_day(&single_reading, decoded_text).is_some();

        let valid_n = crate::flypy::valid_prefix_len(segs);
        let trailing_key = if decoded_n == valid_n && segs.len() == decoded_n + 1 {
            trailing_completion_key(&segs[decoded_n], &fkb)
        } else {
            None
        };
        let pred_active = self.predict_on && !self.cand_len_cap && self.lm.is_some();
        let decoded_info: Vec<crate::flypy::FlypyDecodedSlice<'_>> = self
            .flypy
            .decoded
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let (lp, delta) = self.path.get(i).map_or((0.0, 0.0), |p| (p.lp, p.delta));
                crate::flypy::FlypyDecodedSlice {
                    word: d.word.as_str(),
                    span_len: d.span_len,
                    reading: d.reading.as_slice(),
                    lp,
                    delta,
                }
            })
            .collect();

        let exact_cands = if let Some(st) = self.lm.clone() {
            st.capped.toneless_candidates(
                &segs[..decoded_n],
                None,
                &fkb,
                &st.lm,
                self.profile,
                &before_confirmed,
                self.learning_read.then_some((&self.learner, today, self.eps_global)),
                self.demote,
                fuzzy,
                crate::fuzzy::DELTA_SOUND,
                colloq,
                &new_words,
                user,
            )
        } else {
            self.lex.toneless_candidates(&segs[..decoded_n], trailing_key, &fkb, colloq, fuzzy, &new_words, user)
        };

        let mut best_trailing_comp_score: Option<f64> = None;
        if let Some(tail_key) = trailing_key {
            let completions: Vec<crate::flypy::FlypyCompletion> = if let Some(st) = self.lm.clone() {
                st.capped.flypy_completions(
                    &segs[..decoded_n],
                    Some(tail_key),
                    &fkb,
                    &decoded_info,
                    &st.lm,
                    self.profile,
                    &before_confirmed,
                    self.learning_read.then_some((&self.learner, today, self.eps_global)),
                    self.demote,
                    colloq,
                    &active_new_words,
                    user,
                    pred_active,
                )
            } else {
                self.lex
                    .flypy_trailing_completions(&segs[..decoded_n], tail_key, &fkb, &decoded_info, &exact_cands, colloq, &active_new_words, user)
            };

            let has_lex_exact = completions.iter().any(|c| c.exact_trailing && c.is_lexicon_word);
            best_trailing_comp_score = completions.iter().map(|c| c.score).reduce(f64::max);
            let (mut exact_t, mut long_t): (Vec<_>, Vec<_>) = completions.into_iter().partition(|c| c.exact_trailing);
            exact_t.sort_by(crate::flypy::FlypyCompletion::cmp_rank);
            long_t.sort_by(crate::flypy::FlypyCompletion::cmp_rank);

            let mut ordered_completions: Vec<crate::flypy::FlypyCompletion> = if !pred_active || long_t.is_empty() {
                exact_t
            } else if has_lex_exact {
                let mut merged = Vec::new();
                let mut rest_exact = Vec::new();
                let mut taken_exact = 0usize;
                for c in exact_t {
                    if c.learned_weight > 0.0 || taken_exact < FLYPY_TRAILING_HEAD {
                        if c.learned_weight == 0.0 {
                            taken_exact += 1;
                        }
                        merged.push(c);
                    } else {
                        rest_exact.push(c);
                    }
                }
                let mut taken_long = 0usize;
                for c in long_t {
                    if c.learned_weight > 0.0 {
                        merged.push(c);
                    } else if taken_long < FLYPY_PRED_CAP {
                        taken_long += 1;
                        merged.push(c);
                    }
                }
                merged.extend(rest_exact);
                merged
            } else {
                let mut merged = exact_t;
                merged.extend(long_t);
                merged.sort_by(crate::flypy::FlypyCompletion::cmp_rank);
                merged
            };
            ordered_completions.truncate(FLYPY_TRAILING_CAP);

            for c in ordered_completions {
                if !seen.insert((c.word.clone(), c.span_len)) {
                    continue;
                }
                list.push((c.word, c.span_len));
                meta.push(FlypyCandMeta {
                    reading: c.reading,
                    span_len: c.span_len,
                    key_len: 2 * decoded_n + 1,
                    is_new: c.learned_new,
                    is_whole_sentence: false,
                    is_single_key: false,
                    is_completion: true,
                    is_english: false,
                    en_verbatim: false,
                    keep_prefix_mixed: false,
                });
            }
        }

        if seen.insert((decoded_text.to_string(), decoded_n)) {
            list.push((decoded_text.to_string(), decoded_n));
            meta.push(FlypyCandMeta {
                reading: single_reading,
                span_len: decoded_n,
                key_len: 2 * decoded_n,
                is_new: top_is_new,
                is_whole_sentence: !is_single_lex,
                is_single_key: false,
                is_completion: false,
                is_english: false,
                en_verbatim: false,
                keep_prefix_mixed: false,
            });
        }

        if trailing_key.is_none() && decoded_n == segs.len() && pred_active {
            if let Some(st) = self.lm.clone() {
                let mut completions = st.capped.flypy_completions(
                    &segs[..decoded_n],
                    None,
                    &fkb,
                    &decoded_info,
                    &st.lm,
                    self.profile,
                    &before_confirmed,
                    self.learning_read.then_some((&self.learner, today, self.eps_global)),
                    self.demote,
                    colloq,
                    &active_new_words,
                    user,
                    true,
                );
                completions.sort_by(crate::flypy::FlypyCompletion::cmp_rank);
                let mut unlearned = 0usize;
                for c in completions {
                    if c.word == decoded_text && c.span_len == decoded_n {
                        continue;
                    }
                    if c.learned_weight == 0.0 {
                        if unlearned >= FLYPY_PRED_CAP {
                            continue;
                        }
                        unlearned += 1;
                    }
                    if !seen.insert((c.word.clone(), c.span_len)) {
                        continue;
                    }
                    list.push((c.word, c.span_len));
                    meta.push(FlypyCandMeta {
                        reading: c.reading,
                        span_len: c.span_len,
                        key_len: 2 * decoded_n,
                        is_new: c.learned_new,
                        is_whole_sentence: false,
                        is_single_key: false,
                        is_completion: true,
                        is_english: false,
                        en_verbatim: false,
                        keep_prefix_mixed: false,
                    });
                }
            }
        }

        let has_full_exact_cand = exact_cands.iter().any(|c| c.span_len == decoded_n && !c.learned_new);
        for c in exact_cands {
            if c.span_len > decoded_n || (c.word == decoded_text && c.span_len == decoded_n) {
                continue;
            }
            if !seen.insert((c.word.clone(), c.span_len)) {
                continue;
            }
            list.push((c.word, c.span_len));
            meta.push(FlypyCandMeta {
                reading: c.reading,
                span_len: c.span_len,
                key_len: 2 * c.span_len,
                is_new: c.learned_new,
                is_whole_sentence: false,
                is_single_key: false,
                is_completion: false,
                is_english: false,
                en_verbatim: false,
                keep_prefix_mixed: false,
            });
        }
        let (mut promote_en, en_items) = self.flypy_raw_english_items(segs, decoded_n);
        let has_raw = segs.iter().any(|s| matches!(s, crate::flypy::FlySeg::Raw { .. }));
        if !promote_en
            && !en_items.is_empty()
            && self.auto_on
            && !has_raw
            && decoded_n >= 2
            && !self.flypy.decoded.iter().any(|d| d.is_mixed)
        {
            if let (Some((ctx, lp_zh)), Some(table)) = (lm_en_cmp, &self.auto_table) {
                let protected_single = self.flypy.decoded.len() == 1 && lp_zh >= FLYPY_SINGLE_WORD_PROTECT_LP;
                if !protected_single && table.has(&self.flypy.raw_buf) {
                    let lp_e = table.lp_e(ctx, &self.flypy.raw_buf);
                    let zh_floor = best_trailing_comp_score.map_or(lp_zh, |s| lp_zh.max(s));
                    if lp_e.is_finite() && lp_e > zh_floor {
                        promote_en = true;
                    }
                }
            }
        }

        let has_full_lex_word = is_single_lex || (!has_raw && trailing_key.is_none() && has_full_exact_cand);
        let (promote_mixed, raw_mixed_items) = self.flypy_raw_mixed_items(segs, decoded_n, trailing_key, has_full_lex_word);

        let mut trailing_en_matched = false;
        let mut tail_list: Vec<(String, usize)> = Vec::new();
        let mut tail_meta: Vec<FlypyCandMeta> = Vec::new();
        if self.english && !promote_en && !promote_mixed && decoded_n >= 1 && has_raw {
            if let Some(tail) = self.flypy.raw_buf.get(2 * decoded_n..) {
                let tail_en = self.flypy_english_match(tail);
                let tail_mixed: Vec<String> = self
                    .mixed
                    .as_deref()
                    .map(|t| {
                        t.match_flypy_raw(&self.shuangpin_scheme, tail)
                            .into_iter()
                            .filter(|m| m.en_len >= 2 && m.key_len == tail.len())
                            .map(|m| m.writing.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                if tail_en.valid || !tail_mixed.is_empty() {
                    let prefix_mixed = self.flypy.decoded.first().is_some_and(|d| d.is_mixed);
                    let key_len = self.flypy.raw_buf.len();
                    let mut seen_tail = HashSet::new();
                    let mut push_combined = |w: &str, is_english: bool, verbatim: bool| {
                        if seen_tail.insert(w.to_string()) {
                            tail_list.push((format!("{decoded_text}{w}"), 0));
                            tail_meta.push(FlypyCandMeta {
                                reading: Vec::new(),
                                span_len: 0,
                                key_len,
                                is_new: false,
                                is_whole_sentence: false,
                                is_single_key: false,
                                is_completion: false,
                                is_english,
                                en_verbatim: verbatim,
                                keep_prefix_mixed: prefix_mixed,
                            });
                        }
                    };
                    if tail_en.known || !tail_mixed.is_empty() {
                        trailing_en_matched = true;
                        for w in &tail_mixed {
                            push_combined(w, false, false);
                        }
                        if let Some(w) = tail_en.writing {
                            push_combined(w, true, false);
                        }
                        if tail_en.known {
                            push_combined(tail, true, true);
                        }
                    } else if self.predict_on && self.en_complete && segs[decoded_n..].iter().any(|s| matches!(s, crate::flypy::FlySeg::Raw { .. })) {
                        let tail_owned = tail.to_string();
                        const RAW_TAIL_COMPLETE_CAP: usize = 3;
                        for word in self.flypy_en_completions(&tail_owned, RAW_TAIL_COMPLETE_CAP) {
                            push_combined(&word, true, false);
                        }
                    }
                }
            }
        }

        if !trailing_en_matched && !en_items.is_empty() {
            let insert_at = if promote_en { 0 } else { 1.min(list.len()) };
            let key_len = self.flypy.raw_buf.len();
            let mut en_list = Vec::with_capacity(en_items.len());
            let mut en_meta = Vec::with_capacity(en_items.len());
            Self::push_flypy_en_cands(&en_items, key_len, None, &mut en_list, &mut en_meta);
            list.splice(insert_at..insert_at, en_list);
            meta.splice(insert_at..insert_at, en_meta);
        }
        let mut promo_mixed: Option<(String, usize)> = None;
        if !trailing_en_matched && !promote_en && !raw_mixed_items.is_empty() {
            let insert_at = if promote_mixed { 0 } else { 1.min(list.len()) };
            let mut mixed_list = Vec::with_capacity(raw_mixed_items.len());
            let mut mixed_meta = Vec::with_capacity(raw_mixed_items.len());
            let mut cand_words: HashSet<String> = list.iter().map(|(w, _)| w.clone()).collect();
            Self::push_flypy_mixed_cands(&raw_mixed_items, &mut cand_words, &mut mixed_list, &mut mixed_meta);
            if promote_mixed {
                if let Some(((word, _), cm)) = mixed_list.first().zip(mixed_meta.first()) {
                    if cm.key_len == self.flypy.raw_buf.len() {
                        promo_mixed = Some((word.clone(), cm.key_len));
                    }
                }
            }
            list.splice(insert_at..insert_at, mixed_list);
            meta.splice(insert_at..insert_at, mixed_meta);
        }
        if !tail_list.is_empty() {
            let insert_at = if trailing_en_matched { 0 } else { 1.min(list.len()) };
            list.splice(insert_at..insert_at, tail_list);
            meta.splice(insert_at..insert_at, tail_meta);
        }
        self.flypy.cand_meta = meta;
        self.cands = Some(Cands::new(list, view.vertical, view.ms, view.win_expand));
        if promote_en {
            FlypyCandPromo::RawKeys
        } else if let Some((word, key_len)) = promo_mixed {
            FlypyCandPromo::Mixed(word, key_len)
        } else {
            FlypyCandPromo::None
        }
    }

    fn sinit_chars_flypy(&self, segs: &[crate::flypy::FlySeg], before: &str, today: i64) -> (SinitLayer, Vec<(char, f64)>) {
        if !self.learning_read || self.learner.is_empty() || segs.len() < 2 || context_key(before) != SENTINEL {
            return (SinitLayer::Coarse, Vec::new());
        }
        let colloq = self.colloq_on();
        let tl = self.lex.toneless();
        let mut first_readings: Vec<Vec<String>> = Vec::new();
        let mut seen_r: HashSet<Vec<String>> = HashSet::new();
        for &body in segs[0].bodies() {
            let Some(bid) = tl.body_id(body) else { continue };
            for &sid in tl.find_exact(&[bid]) {
                if sid.is_colloq() && !colloq {
                    continue;
                }
                let r = if sid.is_colloq() {
                    self.lex.colloq_entry(sid.id()).0
                } else {
                    self.lex.reading_key_names(sid.id())
                };
                if r.len() == 1 && seen_r.insert(r.clone()) {
                    first_readings.push(r);
                }
            }
        }
        if first_readings.is_empty() {
            return (SinitLayer::Coarse, Vec::new());
        }

        let mut fine: std::collections::BTreeMap<char, f64> = std::collections::BTreeMap::new();
        let mut mid: std::collections::BTreeMap<char, f64> = std::collections::BTreeMap::new();
        let mut coarse: std::collections::BTreeMap<char, f64> = std::collections::BTreeMap::new();
        let segs_after = &segs[1..];
        let insert_hits = |map: &mut std::collections::BTreeMap<char, f64>, key: &str, first: &[String]| {
            let (level, hits) = self.learner.lookup(key, first, today);
            if level != Level::Exact {
                return;
            }
            for (w, wt) in hits {
                if is_single(w) {
                    if let Some(c) = w.chars().next() {
                        let b = wt / (wt + 1.0);
                        map.entry(c).and_modify(|e| *e = e.max(b)).or_insert(b);
                    }
                }
            }
        };

        for first_r in &first_readings {
            for k in self.learner.sentence_start_contexts(first_r) {
                let Some(rest) = k.strip_prefix(crate::learn::NEXT_PREFIX) else { continue };
                match crate::lm::flypy_sstart_layer(rest, segs_after, None) {
                    Some(SinitLayer::Fine) if segs.len() >= 3 => insert_hits(&mut fine, k, first_r),
                    Some(SinitLayer::Mid) if segs.len() >= 3 => insert_hits(&mut mid, k, first_r),
                    Some(SinitLayer::Coarse) => insert_hits(&mut coarse, k, first_r),
                    _ => {}
                }
            }
        }

        for (layer, map) in [(SinitLayer::Fine, fine), (SinitLayer::Mid, mid), (SinitLayer::Coarse, coarse)] {
            if !map.is_empty() {
                return (layer, map.into_iter().collect());
            }
        }
        (SinitLayer::Coarse, Vec::new())
    }

    fn refresh_flypy(&mut self) -> Result<(), EngineError> {
        self.refresh_flypy_inner(false)
    }

    fn refresh_flypy_preserving_selection(&mut self) -> Result<Output, EngineError> {
        let prev = self
            .cands
            .as_ref()
            .and_then(|c| c.list.get(c.sel).cloned().map(|item| (item, c.expanded, c.top, c.first)));
        if let Err(e) = self.refresh_flypy() {
            self.clear_all();
            return Err(e);
        }
        if let (Some((prev_item, expanded, top, first)), Some(mut next)) = (prev, self.cands.take()) {
            if let Some(pos) = next.list.iter().position(|item| item == &prev_item) {
                next.sel = pos;
                next.expanded = expanded;
                next.top = top;
                next.first = first;
            }
            self.cands = Some(next.reclamped());
        }
        self.handled()
    }

    fn refresh_flypy_inner(&mut self, preserve_open_cands: bool) -> Result<(), EngineError> {
        // When an in-place settings change recalculates while the user moved or expanded the
        // candidate list, keep the open list and highlight intact so host/TIP UI does not desync.
        if preserve_open_cands && self.cands.as_ref().is_some_and(|c| c.sel != 0 || c.first != 0 || c.expanded) {
            self.invalidate();
            return Ok(());
        }
        self.invalidate();
        self.decodes += 1;
        self.path.clear();
        self.unigram_spans.clear();
        self.flypy.decoded.clear();
        self.flypy.promoted_mixed = None;
        self.flypy.trailing_raw.clear();
        self.flypy.preedit_unconfirmed.clear();
        self.flypy.cand_meta.clear();
        self.flypy.rerank_readings.clear();
        self.cands = None;
        self.flypy_restore_last_en_own();

        if self.flypy.raw_buf.is_empty() {
            return Ok(());
        }

        let segs = crate::flypy::segment_with(&self.shuangpin_scheme, &self.flypy.raw_buf);
        let n = crate::flypy::valid_prefix_len(&segs);
        let decode_n = self.flypy_trailing_en_split(&segs, n).unwrap_or(n);

        let incomplete_key = if n == 0 && segs.len() == 1 {
            let fkb = self.flypy_first_key_bodies();
            trailing_completion_key(&segs[0], &fkb)
        } else {
            None
        };

        let fuzzy = self.effective_fuzzy();
        let colloq = self.colloq_on();
        let today = if self.learning_read && !self.learner.is_empty() { self.today() } else { 0 };
        let mixed_table = self.mixed.clone();
        let mixed_en = self.flypy_mixed_english();
        let mut decoded_text = String::new();
        let mut consumed_segs = 0usize;
        let user = user_words_of(&self.user, self.learning_read, self.user_score);

        if n == 0 {
            self.flypy_cache.clear();
        }
        if n > 0 {
            if let Some(st) = self.lm.clone() {
                let before_confirmed = format!("{}{}", self.left, self.flypy.confirmed_text());
                let cfg = st.lm.scoring(self.profile);
                let ctx_k = context_key(&before_confirmed);
                let prev = if ctx_k == crate::learn::SENTINEL { "<s>" } else { history(&ctx_k, &st.lm) };
                let learn = ((self.learning_read && !self.learner.is_empty()) || user.is_some()).then(|| Learn {
                    learner: &self.learner,
                    before: &before_confirmed,
                    after: None,
                    today,
                    eps_global: self.eps_global,
                    sinit: Sinit::Off,
                    user,
                });
                let mut decoded_n = decode_n;
                let mut best_opt = None;
                let mut winning_mixed: Vec<(usize, &str, &[String])> = Vec::new();
                while decoded_n > 0 {
                    let mixed_rows: Vec<(usize, &str, &[String])> = mixed_table
                        .as_ref()
                        .zip(mixed_en.as_deref())
                        .map(|(table, en)| {
                            table
                                .match_toneless(en, &segs[..decoded_n], false)
                                .into_iter()
                                .filter(|m| {
                                    st.capped.best_lp_delta(m.reading, m.han_part).is_some()
                                        || m.han_part.chars().zip(m.reading.iter()).all(|(c, s)| self.lex.has(std::slice::from_ref(s), c.encode_utf8(&mut [0; 4])))
                                })
                                .map(|m| (m.syl_count, m.han_part, m.reading))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mixed_edges = (!mixed_rows.is_empty()).then_some((mixed_rows.as_slice(), self.mixed_bonus));
                    match decode_segment_toneless_cached(
                        &st.capped,
                        &segs[..decoded_n],
                        &st.lm,
                        cfg,
                        prev,
                        End::Eos,
                        BEAM_S1,
                        learn.as_ref(),
                        self.demote,
                        fuzzy,
                        crate::fuzzy::DELTA_SOUND,
                        self.recur_on.then_some(&self.recur),
                        self.recur_gen,
                        self.shuangpin_scheme.gen(),
                        colloq,
                        mixed_edges,
                        &mut self.flypy_cache,
                    ) {
                        Ok(b) => {
                            best_opt = Some(b);
                            winning_mixed = mixed_rows;
                            break;
                        }
                        Err(crate::Error::NoPath { .. }) => {
                            decoded_n -= 1;
                        }
                        Err(_) => return Err(EngineError::Internal),
                    }
                }

                if let Some(mut best) = best_opt {
                    consumed_segs = decoded_n;
                    for ((w, lp, delta, l, _, sinit, mixed), r_span) in &best[0].1 {
                        decoded_text.push_str(w);
                        self.path.push(PathWord {
                            word: (*w).to_string(),
                            lp: *lp,
                            sinit: sinit.is_some(),
                            is_punct: false,
                            delta: *delta,
                            syllables: *l,
                            mixed: *mixed,
                        });
                        self.flypy.decoded.push(FlypyDecodedWord {
                            word: (*w).to_string(),
                            span_len: *l,
                            reading: r_span.clone(),
                            is_mixed: *mixed,
                        });
                    }
                    Self::flypy_sync_mixed_casing_parts(self.english, self.mixed.as_deref(), &self.flypy.decoded, &mut self.flypy.confirmed);
                    let before_confirmed_synced = format!("{}{}", self.left, self.flypy.confirmed_text());

                    // Semantic rerank job for free Flypy segments (`decoded_n >= 2`).
                    if self.jobs_on() && decoded_n >= 2 && best.len() >= 2 {
                        if let Some(model) = &self.tinylm {
                            let scored = toneless_to_scored(&best);
                            let own = if user.is_some() { self.own_words(placed_of_toneless(&best[0].1), &[]) } else { Vec::new() };
                            let pool = rerank_pool_among(&scored, TOPK, |i| keeps(&own, || placed_of_toneless(&best[i].1)));
                            self.fuzzy_skips += usize::from(pool.is_none());
                            let pool = pool.filter(|p| p.len() >= 2);
                            let guarded = pool.is_some()
                                && self.learn_guard
                                && best[0].1.iter().any(|((w, lp, .., mixed), r_span)| {
                                    !*mixed
                                        && !r_span.iter().any(|s| !self.lex.has_syllable(s))
                                        && self.untaught_lp(r_span, w, st.capped.best_lp_with(r_span, w, colloq), today).is_none_or(|b| *lp > b)
                                });
                            self.guard_skips += usize::from(guarded);
                            if let Some(mut pool) = pool.filter(|_| !guarded) {
                                let (sinit_layer, sinit_chars) = self.sinit_chars_flypy(&segs[..decoded_n], &before_confirmed_synced, today);
                                if let (Some(ln), false) = (learn.as_ref(), sinit_chars.is_empty()) {
                                    self.sinit.stretches += 1;
                                    let lift = Learn { sinit: Sinit::Lift, ..*ln };
                                    let lifted_mixed = (!winning_mixed.is_empty()).then_some((winning_mixed.as_slice(), self.mixed_bonus));
                                    let mut lifted = decode_segment_toneless(
                                        &st.capped,
                                        &segs[..decoded_n],
                                        &st.lm,
                                        cfg,
                                        prev,
                                        End::Eos,
                                        BEAM_S1,
                                        Some(&lift),
                                        self.demote,
                                        fuzzy,
                                        crate::fuzzy::DELTA_SOUND,
                                        self.recur_on.then_some(&self.recur),
                                        colloq,
                                        lifted_mixed,
                                    )
                                    .map_err(|_| EngineError::Internal)?;
                                    lifted.retain(|p| keeps(&own, || placed_of_toneless(&p.1)));
                                    match sinit_swap_toneless(&mut best, &lifted, &mut pool, &sinit_chars) {
                                        Swap::Missing => self.sinit.missing += 1,
                                        Swap::In => self.sinit.swaps += 1,
                                        Swap::Kept => {}
                                    }
                                }
                                let top_toneless: Vec<&ScoredToneless<'_>> = pool.iter().map(|&i| &best[i]).collect();
                                let texts: Vec<String> = top_toneless
                                    .iter()
                                    .map(|(_, ws)| ws.iter().map(|((w, ..), _)| w.as_str()).collect())
                                    .collect();
                                let cands_ref: Vec<&str> = texts.iter().map(String::as_str).collect();
                                let ng: Vec<f64> = top_toneless.iter().map(|(sc, _)| *sc).collect();
                                let best0_syls: Vec<String> = best[0].1.iter().flat_map(|(_, r)| r.iter().cloned()).collect();
                                let best0_t3 = crate::tone3::positions(&best0_syls, &self.lex, false);
                                let used = || {
                                    self.lex.path_readings(
                                        &best0_syls,
                                        best[0].1.iter().map(|((w, _, _, l, ..), _)| (w.as_str(), *l)),
                                        &best0_t3,
                                    )
                                };
                                let pool_recur = self.pool_recur_on && self.recur_on && !self.recur.is_empty();
                                let taken = best[0].1.first().filter(|((_, _, _, _, _, _, mixed), _)| *mixed).map(|((w, ..), _)| w.as_str());
                                // The Shuangpin composition: the confirmed words stand before the stretch, syllables left undecoded behind it.
                                let alone = decoded_n == segs.len() && !touches(self.flypy.confirmed_text().trim_end().chars().last());
                                let (masked, bonus, order) = pool_lists(
                                    &cands_ref,
                                    &ng,
                                    used,
                                    (&self.lex.manual, alone),
                                    pool_recur.then_some(&self.recur),
                                    taken,
                                );
                                self.flypy.rerank_readings = top_toneless
                                    .iter()
                                    .map(|(_, ws)| ws.iter().map(|((w, _, _, l, .., mixed), r)| (w.to_string(), *l, r.clone(), *mixed)).collect())
                                    .collect();
                                let paths = top_toneless
                                    .iter()
                                    .map(|(_, ws)| {
                                        ws.iter()
                                            .map(|((w, lp, delta, l, _, sinit, mixed), _)| (w.to_string(), *lp, *delta, *l, sinit.is_some(), *mixed))
                                            .collect()
                                    })
                                    .collect();
                                let raw_left = if model.left_len().is_some() {
                                    format!("{}{}", self.left_full, self.flypy.confirmed_text())
                                } else {
                                    before_confirmed_synced
                                };
                                let job_left = match model.left_len() {
                                    Some(l) => last_chars(&raw_left, l),
                                    None => {
                                        let ck = context_key(&raw_left);
                                        if ck == SENTINEL { String::new() } else { ck }
                                    }
                                };
                                let params = model.params(self.profile, self.rerank_level);
                                let colloquial = self.colloquial.clone().filter(|_| colloquial::applies(self.profile, model));
                                let b = top_toneless.iter().map(|(_, ws)| sinit_b_toneless(ws, &sinit_chars)).collect();
                                let word_paths: Vec<Vec<&str>> = top_toneless.iter().map(|(_, ws)| ws.iter().map(|((w, ..), _)| w.as_str()).collect()).collect();
                                let mut broken_curated = stretch_broken_curated(&word_paths, &order, &st.capped);
                                let has_mixed_head: Vec<bool> =
                                    top_toneless.iter().map(|(_, ws)| ws.first().is_some_and(|((_, _, _, _, _, _, mixed), _)| *mixed)).collect();
                                add_broken_mixed(&mut broken_curated, &has_mixed_head, &order);
                                let stretches = vec![Stretch {
                                    at: 0,
                                    paths,
                                    ng,
                                    bonus,
                                    order,
                                    masked,
                                    broken_curated,
                                    b,
                                    layer: sinit_layer,
                                    gap: String::new(),
                                    omit_eos: !winning_mixed.is_empty(),
                                }];
                                self.rerank_job = Some(RerankJob {
                                    generation: self.generation,
                                    model: model.clone(),
                                    params,
                                    colloquial,
                                    level: self.rerank_level,
                                    eps_sinit: self.eps_sinit,
                                    left: job_left,
                                    stretches,
                                    pool: self.rerank_pool,
                                    pending: crate::tinylm::RerankPending::new(model),
                                    tray: None,
                                });
                            }
                        }
                    }

                    let view = FlypyCandView {
                        vertical: self.cand_vertical,
                        ms: self.key_scheme == 1,
                        win_expand: self.vertical_expand,
                    };
                    let zh_words: Vec<(&str, f64)> = best[0].1.iter().map(|((w, lp, ..), _)| (w.as_str(), *lp)).collect();
                    let zh_lm_lp = st.lm.path_lp(&st.capped, cfg, prev, &zh_words);
                    let promo = self.rebuild_flypy_cands(&segs, decoded_n, &decoded_text, Some((prev, zh_lm_lp)), view);
                    if let Some((word, new_consumed)) = self.flypy_apply_cand_promo(promo, segs.len()) {
                        self.invalidate();
                        decoded_text = word;
                        consumed_segs = new_consumed;
                    }
                }
            } else {
                let mut decoded_n = decode_n;
                let mut best_words: Option<Vec<(String, usize, Vec<String>, bool)>> = None;
                while decoded_n > 0 {
                    if let Some((table, en)) = mixed_table.as_ref().zip(mixed_en.as_deref()) {
                        if let Some(m) = table.match_toneless(en, &segs[..decoded_n], false).first().copied() {
                            if m.syl_count == decoded_n {
                                best_words = Some(vec![(m.han_part.to_string(), m.syl_count, m.reading.to_vec(), true)]);
                                break;
                            }
                            if let Ok(rest) = decode_beam_toneless(&self.lex, &segs[m.syl_count..decoded_n], BEAM_S1, colloq, fuzzy) {
                                let mut words = vec![(m.han_part.to_string(), m.syl_count, m.reading.to_vec(), true)];
                                words.extend(rest[0].1.iter().map(|(w, l, r, _)| (w.clone(), *l, r.clone(), false)));
                                best_words = Some(words);
                                break;
                            }
                        }
                    }
                    match decode_beam_toneless(&self.lex, &segs[..decoded_n], BEAM_S1, colloq, fuzzy) {
                        Ok(b) => {
                            best_words = Some(b[0].1.iter().map(|(w, l, r, _)| (w.clone(), *l, r.clone(), false)).collect());
                            break;
                        }
                        Err(crate::Error::NoPath { .. }) => {
                            decoded_n -= 1;
                        }
                        Err(_) => return Err(EngineError::Internal),
                    }
                }
                if let Some(words) = best_words {
                    consumed_segs = decoded_n;
                    for (w, l, r_span, is_mixed) in words {
                        decoded_text.push_str(&w);
                        self.flypy.decoded.push(FlypyDecodedWord {
                            word: w,
                            span_len: l,
                            reading: r_span,
                            is_mixed,
                        });
                    }
                    self.flypy_sync_mixed_casing();
                    let view = FlypyCandView {
                        vertical: self.cand_vertical,
                        ms: self.key_scheme == 1,
                        win_expand: self.vertical_expand,
                    };
                    let promo = self.rebuild_flypy_cands(&segs, decoded_n, &decoded_text, None, view);
                    if let Some((word, new_consumed)) = self.flypy_apply_cand_promo(promo, segs.len()) {
                        self.invalidate();
                        decoded_text = word;
                        consumed_segs = new_consumed;
                    }
                }
            }
        } else if let Some(key) = incomplete_key {
            let before_confirmed = format!("{}{}", self.left, self.flypy.confirmed_text());
            let mut list: Vec<(String, usize)> = Vec::new();
            let mut meta: Vec<FlypyCandMeta> = Vec::new();
            let fkb = self.flypy_first_key_bodies();
            let cands = if let Some(st) = self.lm.clone() {
                st.capped.toneless_candidates(
                    &[],
                    Some(key),
                    &fkb,
                    &st.lm,
                    self.profile,
                    &before_confirmed,
                    self.learning_read.then_some((&self.learner, today, self.eps_global)),
                    self.demote,
                    0,
                    crate::fuzzy::DELTA_SOUND,
                    colloq,
                    &[],
                    None,
                )
            } else {
                self.lex.toneless_candidates(&[], Some(key), &fkb, colloq, 0, &[], None)
            };
            for c in cands {
                list.push((c.word, c.span_len));
                meta.push(FlypyCandMeta {
                    reading: c.reading,
                    span_len: 1,
                    key_len: 1,
                    is_new: false,
                    is_whole_sentence: false,
                    is_single_key: true,
                    is_completion: false,
                    is_english: false,
                    en_verbatim: false,
                    keep_prefix_mixed: false,
                });
            }
            if !list.is_empty() {
                self.flypy.cand_meta = meta;
                self.cands = Some(Cands::new(list, self.cand_vertical, self.key_scheme == 1, self.vertical_expand));
            }
        }

        let mut promoted_zero_preedit: Option<String> = None;
        if consumed_segs == 0 && incomplete_key.is_none() && self.cands.is_none() {
            let (promote_mixed, raw_mixed_items) = self.flypy_raw_mixed_items(&segs, 0, None, false);
            let (_, en_items) = self.flypy_raw_english_items(&segs, 0);
            if !raw_mixed_items.is_empty() || !en_items.is_empty() {
                let en_key_len = self.flypy.raw_buf.len();
                let mut list = Vec::new();
                let mut meta = Vec::new();
                let mut seen_cand: HashSet<String> = HashSet::new();
                if promote_mixed {
                    if let Some((word, key_len)) = raw_mixed_items.first() {
                        self.flypy.promoted_mixed = Some((word.clone(), *key_len));
                        promoted_zero_preedit = Some(format!("{word}{}", self.flypy.raw_buf.get(*key_len..).unwrap_or("")));
                    }
                    Self::push_flypy_mixed_cands(&raw_mixed_items, &mut seen_cand, &mut list, &mut meta);
                    Self::push_flypy_en_cands(&en_items, en_key_len, Some(&mut seen_cand), &mut list, &mut meta);
                } else {
                    Self::push_flypy_en_cands(&en_items, en_key_len, Some(&mut seen_cand), &mut list, &mut meta);
                    Self::push_flypy_mixed_cands(&raw_mixed_items, &mut seen_cand, &mut list, &mut meta);
                }
                if !list.is_empty() {
                    self.flypy.cand_meta = meta;
                    self.cands = Some(Cands::new(list, self.cand_vertical, self.key_scheme == 1, self.vertical_expand));
                }
            }
        }

        for seg in &segs[consumed_segs..] {
            seg.push_raw_to(&mut self.flypy.trailing_raw);
        }
        self.flypy.preedit_unconfirmed = promoted_zero_preedit.unwrap_or_else(|| format!("{decoded_text}{}", self.flypy.trailing_raw));
        Ok(())
    }

    fn flypy_choose(&mut self, index: usize) -> Result<Output, EngineError> {
        let Some((word, _)) = self.cands.as_ref().and_then(|c| c.list.get(index).cloned()) else {
            return self.handled();
        };
        let Some(meta) = self.flypy.cand_meta.get(index) else {
            return self.handled();
        };
        let reading = meta.reading.clone();
        let span_len = meta.span_len;
        let key_len = meta.key_len.min(self.flypy.raw_buf.len());
        let is_new = meta.is_new;
        let is_whole_sentence = meta.is_whole_sentence;
        let is_single_key = meta.is_single_key;
        let is_completion = meta.is_completion;
        let is_english = meta.is_english;
        let en_verbatim = meta.en_verbatim;
        let keep_prefix_mixed = meta.keep_prefix_mixed;

        if !keep_prefix_mixed {
            self.flypy_restore_last_en_own();
        }

        if is_english {
            let raw: String = self.flypy.raw_buf.drain(..key_len).collect();
            self.flypy.confirmed.push(FlypyConfirmed::english(word, raw, en_verbatim));
        } else {
            // Top unpicked word over `span_len` on screen before this pick (only for real lexicon words when learning is on).
            let displaced = if !self.learning || is_whole_sentence || is_single_key || is_new || reading.is_empty() {
                None
            } else if is_completion {
                let first_zh_idx = self.flypy.cand_meta.iter().position(|m| !m.is_english).unwrap_or(0);
                (index != first_zh_idx).then(|| self.flypy_displaced_completion(index, &reading, &word))
            } else if self.in_lexicon(&reading, &word) || self.is_user_word(&reading, &word) {
                let shown_prefix: String = self.flypy.decoded_text().chars().take(span_len).collect();
                (shown_prefix.chars().count() == span_len && shown_prefix != word).then(|| self.flypy_displaced(shown_prefix, &reading, &word))
            } else {
                None
            };

            // Any learned new word on the decoded path overlapping `0..span_len` that this pick displaces.
            let mut displaced_new: Vec<(Vec<String>, String)> = Vec::new();
            if self.learning && self.learner.has_new_words() && !is_whole_sentence && !is_single_key && !is_completion {
                let mut pos = 0usize;
                for d in &self.flypy.decoded {
                    if pos < span_len
                        && !(pos == 0 && d.span_len == span_len && d.word == word)
                        && !d.reading.is_empty()
                        && self.learner.new_word_day(&d.reading, &d.word).is_some()
                        && !self.in_lexicon(&d.reading, &d.word)
                        && !self.not_new(&d.reading, &d.word)
                    {
                        let entry = (d.reading.clone(), d.word.clone());
                        if !displaced_new.contains(&entry) {
                            displaced_new.push(entry);
                        }
                    }
                    pos += d.span_len;
                    if pos >= span_len {
                        break;
                    }
                }
            }

            let decoded_parts = if is_whole_sentence {
                std::mem::take(&mut self.flypy.decoded)
            } else {
                Vec::new()
            };

            let first_word_and_reading = if !decoded_parts.is_empty() {
                decoded_parts.first().map(|d| (d.word.clone(), d.reading.clone()))
            } else {
                Some((word.clone(), reading.clone()))
            };
            if let Some((fw, fr)) = first_word_and_reading {
                Self::flypy_sync_mixed_prefix(self.english, self.mixed.as_deref(), &mut self.flypy.confirmed, &fr, Some(fw.as_str()));
            }

            let raw: String = self.flypy.raw_buf.drain(..key_len).collect();
            self.flypy.confirmed.push(FlypyConfirmed {
                word,
                reading,
                raw,
                displaced,
                is_new,
                is_single_key,
                decoded_parts,
                displaced_new,
                is_english: false,
                is_ascii_symbol: false,
                en_verbatim: false,
                en_own: None,
                en_mixed_learn: None,
            });
        }

        if self.flypy.raw_buf.is_empty() {
            let commit = self.flypy.confirmed_text();
            self.flypy.decoded.clear();
            self.learn_flypy_commit();
            self.clear_all();
            return Ok(self.view(true, commit));
        }

        self.refresh_flypy()?;
        self.handled()
    }

    fn flypy_new_word_spans(&self) -> Vec<(Vec<String>, String)> {
        let mut flat: Vec<(&str, &[String], bool)> = Vec::new();
        for c in &self.flypy.confirmed {
            if !c.decoded_parts.is_empty() {
                for d in &c.decoded_parts {
                    flat.push((d.word.as_str(), d.reading.as_slice(), false));
                }
            } else {
                let repicked = !c.is_single_key
                    && !c.is_new
                    && c.reading.len() == 1
                    && c.word.chars().count() == 1
                    && c.displaced.as_ref().is_some_and(|d| !d.word.is_empty() && d.word != c.word);
                flat.push((c.word.as_str(), c.reading.as_slice(), repicked));
            }
        }
        for d in &self.flypy.decoded {
            flat.push((d.word.as_str(), d.reading.as_slice(), false));
        }
        if !flat.iter().any(|(_, _, p)| *p) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut run: Vec<(&str, char, bool)> = Vec::new();
        let mut flush = |run: &mut Vec<(&str, char, bool)>| {
            let take = std::mem::take(run);
            if (NEWWORD_MIN..=NEWWORD_MAX).contains(&take.len())
                && take.iter().any(|(_, _, p)| *p)
                && !take.iter().all(|(_, c, _)| NEWWORD_DIGITS.contains(*c))
            {
                let reading: Vec<String> = take.iter().map(|(s, _, _)| (*s).to_string()).collect();
                let word: String = take.iter().map(|(_, c, _)| *c).collect();
                if !self.in_lexicon(&reading, &word) && self.room_for_new_word(&reading) {
                    out.push((reading, word));
                    for (a, b) in (0..take.len()).flat_map(|a| (a + NEWWORD_MIN..=take.len()).map(move |b| (a, b))) {
                        let sub = &take[a..b];
                        if !self.subspans
                            || sub.len() == take.len()
                            || !sub.iter().any(|(_, _, p)| *p)
                            || sub.iter().all(|(_, c, _)| NEWWORD_DIGITS.contains(*c))
                        {
                            continue;
                        }
                        let r: Vec<String> = sub.iter().map(|(s, _, _)| (*s).to_string()).collect();
                        if self.lex.entries_with(&r, self.colloq_on()).is_empty() {
                            out.push((r, sub.iter().map(|(_, c, _)| *c).collect()));
                        }
                    }
                }
            }
        };
        for (w, r, repicked) in flat {
            let mut cs = w.chars();
            match (cs.next(), cs.next(), r) {
                (Some(c), None, [syl]) if !syl.starts_with(PUNCT_PREFIX) && is_han(c) && !NEWWORD_BREAK.contains(c) => {
                    run.push((syl.as_str(), c, repicked));
                }
                _ => flush(&mut run),
            }
        }
        flush(&mut run);
        let mut seen = HashSet::new();
        out.retain(|x| !self.not_new(&x.0, &x.1) && seen.insert(x.clone()));
        out
    }

    fn flypy_new_word_uses(&self, today: i64) -> Vec<(Vec<String>, String)> {
        if !self.learner.has_new_words() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut check = |w: &str, r: &[String]| {
            let n = w.chars().count();
            if (NEWWORD_MIN..=NEWWORD_MAX).contains(&n)
                && r.len() == n
                && !r.iter().any(|s| s.starts_with(PUNCT_PREFIX))
                && self.learner.new_word_day(r, w).is_some_and(|d| d != today)
                && !self.in_lexicon(r, w)
                && !self.not_new(r, w)
                && seen.insert((r.to_vec(), w.to_string()))
            {
                out.push((r.to_vec(), w.to_string()));
            }
        };
        for c in &self.flypy.confirmed {
            if !c.decoded_parts.is_empty() {
                for d in &c.decoded_parts {
                    check(&d.word, &d.reading);
                }
            } else if !c.is_single_key {
                check(&c.word, &c.reading);
            }
        }
        for d in &self.flypy.decoded {
            check(&d.word, &d.reading);
        }
        out
    }

    fn learn_flypy_commit(&mut self) {
        if !self.learning {
            return;
        }
        let new_on = self.newword && !self.paused;
        let (today, colloq) = (self.today(), self.colloq_on());
        let learns = if new_on { self.flypy_new_word_spans() } else { Vec::new() };
        let halves: Vec<(Vec<String>, String)> = if self.newword {
            self.flypy.confirmed.iter().flat_map(|c| c.displaced_new.iter().cloned()).collect()
        } else {
            Vec::new()
        };
        let uses = if new_on && self.learner.has_new_words() {
            self.flypy_new_word_uses(today)
        } else {
            Vec::new()
        };
        let has_teach = self.flypy.confirmed.iter().any(|c| c.displaced.is_some() && !c.reading.is_empty() && !c.is_single_key);
        let has_en_mixed = self.flypy.confirmed.iter().any(|c| c.en_mixed_learn.is_some());
        if !has_teach && !has_en_mixed && learns.is_empty() && halves.is_empty() && uses.is_empty() && !(new_on && self.learner.has_new_words()) {
            return;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if std::mem::take(&mut self.learn_panic) {
                panic!("injected learning panic");
            }
            let known = Known::of(&self.lex, colloq, &self.user);
            let mut lessons = Lessons::new(&mut self.learner, &self.barred, known, today);
            let mut before_text = self.left.clone();
            for (i, c) in self.flypy.confirmed.iter().enumerate() {
                if let Some(displaced) = c.displaced.as_ref().filter(|d| d.word != c.word) {
                    if !c.reading.is_empty() && !c.is_single_key {
                        let base_ctx = context_key(&before_text);
                        let next_syl = if base_ctx == SENTINEL {
                            self.flypy
                                .confirmed
                                .get(i + 1)
                                .and_then(|nx| nx.reading.first().or_else(|| nx.decoded_parts.first().and_then(|d| d.reading.first())))
                                .or_else(|| (i + 1 == self.flypy.confirmed.len()).then(|| self.flypy.decoded.first().and_then(|d| d.reading.first())).flatten())
                                .map(String::as_str)
                        } else {
                            None
                        };
                        let ctx = record_key(base_ctx, next_syl);
                        lessons.teach_over(&ctx, &c.reading, &c.word, displaced);
                    }
                }
                before_text.push_str(&c.word);
            }
            for c in &self.flypy.confirmed {
                if let Some((key, reading, word)) = &c.en_mixed_learn {
                    lessons.teach_en(key, reading, word);
                }
            }
            learns.iter().for_each(|(reading, word)| lessons.learn_new(reading, word));
            halves.iter().for_each(|(reading, word)| lessons.halve_new(reading, word));
            uses.iter().for_each(|(reading, word)| lessons.use_new(reading, word));
            let touched = lessons.touched;
            if !touched.is_empty() || self.must_rewrite {
                self.persist(&touched);
            }
        }));
    }

    fn dispatch_key(&mut self, k: Key) -> Result<Output, EngineError> {
        let m = k.modifiers;
        let is_char = k.kind == KeyKind::Char;
        let is_keypad = k.kind == KeyKind::Keypad;
        // The key scheme in force for this key (docs/spec/keys-and-composition.md §4.1.1): the scheme the open window opened with, else the current setting. Read once, here:
        // a window that closes under rule 8 and lets the key go on does not change it, and a setting changed with a window open does not reach the rows until it closes.
        let ms = self.cands.as_ref().map_or(self.key_scheme == 1, |c| c.ms);
        // docs/spec/macos-shell.md §8.6.2: Page Up / Down mean something only in an open vertical window, without
        // modifiers; anywhere else the key changes nothing (not even the prediction row) and is not handled.
        if matches!(k.kind, KeyKind::PageUp | KeyKind::PageDown) && !(m == 0 && self.cands.as_ref().is_some_and(|c| c.vertical)) {
            return self.passthrough(String::new());
        }
        // Two-level symbol menu (docs/spec/keys-and-composition.md §4.1.2): an open menu takes the keys of a window (the digits 1-9, Space, Enter, Esc, Backspace,
        // the arrows, Page Up / Down). Rule 1 modifiers (`Option`, `Command`, `CapsLock` except scheme-1 Zhuyin `CapsLock+Shift+letter`, and `Ctrl+Keypad`) pass
        // through without closing the menu or triggering `⌘⌫`/`Option`/rule 1m; every other key is eaten with no state change.
        if self.cands.as_ref().is_some_and(|c| c.sym != 0)
            && !(m == 0
                && (matches!(
                    k.kind,
                    KeyKind::Space | KeyKind::Enter | KeyKind::Esc | KeyKind::Backspace | KeyKind::Up | KeyKind::Down | KeyKind::Left | KeyKind::Right | KeyKind::PageUp | KeyKind::PageDown
                ) || ((is_char || is_keypad) && ('1'..='9').contains(&k.ch))))
        {
            let scheme1_caps_shift_letter = self.key_scheme == 1
                && self.full_width_keys
                && matches!(self.layout, Layout::Standard | Layout::Eten)
                && !self.ascii
                && is_char
                && m == (MOD_SHIFT | MOD_CAPSLOCK)
                && k.ch.is_ascii_alphabetic();
            if m & (MOD_OPTION | MOD_COMMAND) != 0
                || (m & MOD_CAPSLOCK != 0 && !scheme1_caps_shift_letter)
                || (is_keypad && (m & MOD_CONTROL != 0))
            {
                return self.passthrough(String::new());
            }
            self.mark_noop();
            return self.handled();
        }
        // docs/spec/prediction.md §4.4: ⌘⌫ while the prediction row is entered forgets the selected item (before rule 1).
        if let (KeyKind::Backspace, true, Some(sel)) = (k.kind, m & MOD_COMMAND != 0, self.pred_sel) {
            if self.pred[sel].key == EN_WORD_KEY {
                return self.handled(); // an English completion is no record: nothing to forget
            }
            let Pred { word, reading, .. } = &self.pred[sel];
            let (word, reading) = (word.clone(), reading.clone());
            self.note_forgot(&reading);
            self.forget_entry(&reading, &word);
            // The free segments decode without the forgotten record; unlike the candidate window's ⌘⌫ no frozen word
            // is freed (docs/spec/keys-and-composition.md §6.6).
            self.refresh()?;
            self.cap_freeze()?; // before the row is built from the decode
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("forget_pred");
            self.recompute_pred();
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
            if !self.pred.is_empty() {
                self.pred_sel = Some(self.pred.iter().position(|p| p.word == word).unwrap_or(0));
            }
            return self.handled();
        }
        // docs/spec/learning.md §9.1: ⌘⌫ with candidates open forgets the highlighted word (before rule 1 passes ⌘ keys on).
        if k.kind == KeyKind::Backspace && m & MOD_COMMAND != 0 && self.cands.is_some() {
            self.forget_highlighted()?;
            return self.handled();
        }
        let ctrl_bs = self.is_ctrl_backslash(k, ms);
        // Key scheme 2: `Ctrl+0` and `Ctrl+1` open the symbol menu like the backtick, so rule 1 does not pass them on (not with an English run or a digit run open: those keep rule 1).
        let menu_ctrl = m == MOD_CONTROL && self.symbol_menu_key(&k) && self.run.is_empty() && self.drun.is_none();
        // Key scheme 1, rule 1m (docs/spec/keys-and-composition.md §4.1.1, step 3): the 6 measured Microsoft Bopomofo
        // `Ctrl+<symbol>` keys and 5 measured `Ctrl+Shift+<symbol>` keys put a full-width mark into the composition,
        // an exception to rule 1 (any unfinished syllable goes, including `drun_is_s1()`, and an open window closes);
        // `Ctrl+\` and all other `Ctrl+<key>` / `Ctrl+Shift+<key>` pass through.
        // An open English run or digit-showing `drun` ends first and the key is handled again on what is left, as for every other mark
        // (docs/spec/english-mixed.md §4.2, §7.4). In the ASCII state the keys pass on as rule 1 says.
        // Key scheme 0 with `ctrl_punct` (docs/spec/keys-and-composition.md §4.1.1) takes the same keys here; `Ctrl+\` stays its rule 2.
        if self.ctrl_punct_on(ms) && is_char && !self.ascii {
            if let Some(p) = ms_ctrl_punct_of(k.ch, m) {
                self.clear_pred(); // first: this rule comes before the entered row's own keys, so the row may still be entered
                if !self.run.is_empty() {
                    return self.end_run_then(k);
                }
                if self.drun.is_some() && !self.drun_is_s1() {
                    return self.drun_boundary(k);
                }
                self.drun = None;
                return self.insert_punct(p);
            }
        }
        // 1o (docs/spec/keys-and-composition.md §4.1, step 3, before rule 1): Option, or Option+Shift, with a key of the main block, outside the ASCII state. Apple's
        // Zhuyin (measured 2026-11-20): the full-width character goes into the composition as rule 2 puts a mark in; behind an unfinished syllable the key does
        // nothing. Here it is also eaten with a window open or the prediction row entered (not measured). Eaten: handled, and every later output is what it
        // would be without the key (`eaten`, `mark_noop`; the row, the Up run and all else are left as rule 1 leaves them).
        // An open English run or digit run ends first and the key is handled again on what is left, as for rule 1m and every other mark
        // (docs/spec/english-mixed.md §4.2, §7.4); digit keys that show an unfinished syllable, alone or behind digits, are in `pend`, so the key is eaten.
        if !self.ascii && is_char && m & !MOD_SHIFT == MOD_OPTION {
            if let Some(p) = option_char(k.ch, m & MOD_SHIFT != 0) {
                if self.pend.iter().any(Option::is_some) || !self.pend_prev.is_empty() || self.backtick_leader || self.cands.is_some() || self.pred_sel.is_some() {
                    self.eaten = true;
                    self.mark_noop();
                    return self.handled();
                }
                self.up_run = None;
                self.clear_pred(); // as rule 2: the row goes, `insert_token` says when it is computed again
                if !self.run.is_empty() {
                    return self.end_run_then(k);
                }
                if self.drun.is_some() {
                    return self.drun_boundary(k);
                }
                return self.insert_punct(p);
            }
        }
        // Rule 1w: keep the App from independently deleting the marked text while the engine still owns it.
        if self.key_scheme == 0 && !ms && k.kind == KeyKind::Backspace && m == MOD_OPTION && !self.composition_empty() {
            return self.delete_previous_word();
        }
        // Key scheme 1 (Zhuyin layouts only): while composing (or with candidates / backtick leader open) in Chinese mode,
        // `CapsLock+Shift+letter` bypasses rule 1 so rule 2n / full-width Shift+letter emits lower-case, `run_key` pushes lower-case,
        // `drun_boundary` settles by screen, and `candidate_key_ms` eats it.
        let ms_caps_shift_letter = ms
            && self.full_width_keys
            && !self.ascii
            && is_char
            && m == (MOD_SHIFT | MOD_CAPSLOCK)
            && k.ch.is_ascii_alphabetic()
            && (!self.composition_empty() || self.cands.is_some() || self.backtick_leader);
        // Key scheme 1 (Zhuyin layouts only): idle ASCII full-width direct commit (empty preedit, no underline, regardless of `ascii_on()`).
        let ms_idle_ascii_fw = ms
            && self.ascii
            && self.fw()
            && self.composition_empty()
            && self.cands.is_none()
            && self.pred_sel.is_none()
            && self.drun.is_none();
        let ms_idle_ascii_fw_char = if ms_idle_ascii_fw && is_char {
            idle_ascii_fw_char(k.ch, m)
        } else {
            None
        };
        // 1: pass through, no state change.
        if m & (MOD_OPTION | MOD_COMMAND) != 0
            || (m & MOD_CAPSLOCK != 0 && !ms_caps_shift_letter && ms_idle_ascii_fw_char.is_none())
            || (m & MOD_CONTROL != 0 && !ctrl_bs && !menu_ctrl)
        {
            return self.passthrough(String::new());
        }
        // Rule 16u: any other key that gets past rules 1 and 5q ends a run of Up presses (the ones above that change the composition, ⌘⌫ and rule 1m's Ctrl+<symbol> keys,
        // fail `UpRun`'s check instead).
        if k.kind != KeyKind::Up {
            self.up_run = None;
        }
        // Key schemes 1 and 2 (Zhuyin layouts), `Shift+Space` (docs/spec/keys-and-composition.md §4.1.1, §4.1.2): with nothing unfinished
        // and no backtick leader, run, row or digit run open it toggles the full-width state, in the ASCII state too; with a window open
        // it is eaten. When a candidate window is open, scheme 1 respects the window's latched `c.ms` (docs/spec/keys-and-composition.md §4.1.1)
        // so a scheme-0 horizontal window still pages on Space even after `set_key_scheme(1)`.
        if ((ms && self.full_width_keys) || self.key_scheme == 2)
            && k.kind == KeyKind::Space
            && m == MOD_SHIFT
            && !self.backtick_leader
            && self.run.is_empty()
            && self.drun.is_none()
            && self.pred_sel.is_none()
            && self.pend.iter().all(Option::is_none)
            && self.pend_prev.is_empty()
        {
            if self.cands.is_none() {
                self.full_width = !self.full_width;
            }
            self.mark_noop();
            return self.handled();
        }
        // Key scheme 1, full-width state, idle ASCII state: commit full-width Space / printable ASCII directly (empty preedit, no underline).
        if ms_idle_ascii_fw {
            if k.kind == KeyKind::Space && m == 0 {
                self.clear_pred();
                self.clear_left();
                return Ok(self.view(true, "\u{3000}".to_string()));
            }
            if let Some(out_c) = ms_idle_ascii_fw_char {
                self.clear_pred();
                self.clear_left();
                return Ok(self.view(true, out_c.to_string()));
            }
        }
        // The Space of the ASCII state; in a composition Shift+Space is one too (Shift still held after a capital). Where Shift+Space is the full-width toggle
        // (key schemes 1 and 2) the rule above has taken it unless a run is open. It never asks the Space preference, which is a plain Space's (§4.1.4).
        let ascii_space = self.ascii && k.kind == KeyKind::Space && (m == 0 || (m == MOD_SHIFT && !self.composition_empty())) && self.ascii_on();
        // Key scheme 2, full-width state, ASCII state: Space with no run open types a full-width space unit (a run open: Space ends it, as below).
        if ascii_space && self.fw() && self.run.is_empty() && self.cands.is_none() && self.pred_sel.is_none() && self.drun.is_none() {
            // docs/spec/keys-and-composition.md §4.1.4: commit mode at the end of a composition commits it and the full-width space.
            if m == 0 && !self.syls.is_empty() && self.space_commits() {
                if let Some(r) = self.pref_space_key() {
                    return r;
                }
            }
            self.clear_pred();
            self.pred_dirty = true;
            return self.insert_token(format!("{PUNCT_PREFIX}\u{3000}"), Some("\u{3000}".to_string()), None);
        }
        // docs/spec/keys-and-composition.md §9.3: in the ASCII state, where it is available (`ascii_on`), a printable ASCII character
        // closes an open window or row without choosing (so `1` is a character, never a pick) and then either goes on the English run as
        // typed (the characters `english_of` accepts: no lower case, no tone key, no revert or split) or, being any other character,
        // settles the open run as a token and goes in as its own half-width punctuation unit, so every English token keeps `english_of`'s
        // invariants.
        // Space with an open run settles the run as a token and types a half-width space unit; with no run open, right after a token unit
        // (English token, space unit, digit token, or a half-width mark of this branch), it types a space unit as rule 16a does after an English token.
        if ascii_space && self.cands.is_none()
            && self.pred_sel.is_none() && self.drun.is_none()
            && (!self.run.is_empty() || (self.cursor > 0 && self.is_ascii_token(self.cursor - 1)))
        {
            // docs/spec/keys-and-composition.md §4.1.4: commit mode at the end commits; compose mode types the same space unit as below.
            let pref = if m != 0 {
                None
            } else if self.run.is_empty() {
                self.pref_space_key()
            } else {
                self.pref_space_after_run()
            };
            if let Some(r) = pref {
                return r;
            }
            let sent = if self.run.is_empty() { String::new() } else { self.end_run()? };
            self.clear_pred();
            self.pred_dirty = true;
            let mut o = self.insert_token(format!("{PUNCT_PREFIX} "), Some(" ".to_string()), None)?;
            o.commit.insert_str(0, &sent);
            return Ok(o);
        }
        if self.ascii && is_char && m == 0 && ('!'..='~').contains(&k.ch) && self.ascii_on() {
            self.cands = None;
            self.clear_pred();
            let opened = self.run.is_empty();
            if opened {
                let typed = std::mem::take(&mut self.typed);
                self.open_run(typed);
                self.run_ascii = !self.run.is_empty();
                self.clear_pend();
            }
            // Key schemes 1 and 2, full-width state (non-empty composition, or scheme 2 idle): every character, a letter or digit too, settles the run and goes in as its own full-width unit.
            let fw = self.fw();
            if fw || !(k.ch.is_ascii_alphanumeric() || ",.;/-".contains(k.ch)) {
                let sent = if self.run.is_empty() { String::new() } else { self.end_run()? };
                let p = if fw { self.full_ascii_for_scheme(k.ch) } else { k.ch };
                let mut o = self.insert_token(format!("{PUNCT_PREFIX}{p}"), Some(p.to_string()), None)?;
                o.commit.insert_str(0, &sent);
                return Ok(o);
            }
            let full = self.run.len() == ENGLISH_RUN_MAX;
            let commit = self.run_push(k.ch)?;
            if (opened || full) && self.cursor < self.syls.len() {
                self.refresh()?; // a run opened in front of units: they decode apart from it (docs/spec/english-mixed.md §4.7), as `start_run` does; so does the 33rd character's
            }
            return Ok(self.view(true, commit));
        }
        // NUMPAD-1: keypad keys in ASCII state with an active composition mirror the ASCII branch above;
        // Shift+Keypad is a no-op while composing/window open and passes through when empty.
        if self.ascii && is_keypad && self.ascii_on() {
            if m == 0 && !self.composition_empty() {
                self.cands = None;
                self.clear_pred();
                let opened = self.run.is_empty();
                if opened {
                    let typed = std::mem::take(&mut self.typed);
                    self.open_run(typed);
                    self.run_ascii = !self.run.is_empty();
                    self.clear_pend();
                }
                let fw = self.fw();
                if fw || !matches!(k.ch, '0'..='9' | '.' | '/' | '-') {
                    let sent = if self.run.is_empty() { String::new() } else { self.end_run()? };
                    let p = if fw { self.full_ascii_for_scheme(k.ch) } else { k.ch };
                    let mut o = self.insert_token(format!("{PUNCT_PREFIX}{p}"), Some(p.to_string()), None)?;
                    o.commit.insert_str(0, &sent);
                    return Ok(o);
                }
                let full = self.run.len() == ENGLISH_RUN_MAX;
                let commit = self.run_push(k.ch)?;
                if (opened || full) && self.cursor < self.syls.len() {
                    self.refresh()?;
                }
                return Ok(self.view(true, commit));
            }
            if m == MOD_SHIFT {
                if self.cands.is_some() || !self.composition_empty() {
                    self.mark_noop();
                    return self.handled();
                }
                return self.passthrough(String::new());
            }
        }
        // docs/spec/keys-and-composition.md §4.1.4: a Space that leaves the entered row goes on under the original rules.
        let row_space = self.pred_sel.is_some() && k.kind == KeyKind::Space;
        // docs/spec/prediction.md §4.2: the entered prediction row, between rules 1 and 2. Any other key leaves it and goes on.
        if let Some(sel) = self.pred_sel {
            let len = self.pred.len();
            let digit = ((is_char || is_keypad) && m == 0 && ('1'..='9').contains(&k.ch)).then(|| k.ch as usize - '1' as usize);
            match (k.kind, digit) {
                (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                    if d < len {
                        return self.choose_pred(d);
                    }
                    return self.handled();
                }
                (KeyKind::Left, _) => self.pred_sel = Some(sel.saturating_sub(1)),
                (KeyKind::Right, _) => self.pred_sel = Some((sel + 1).min(len - 1)),
                // docs/spec/macos-shell.md §8.6.4: in the vertical row Up / Down move like Left / Right, stopping at both ends.
                (KeyKind::Up, _) if self.cand_vertical => self.pred_sel = Some(sel.saturating_sub(1)),
                (KeyKind::Down, _) if self.cand_vertical => self.pred_sel = Some((sel + 1).min(len - 1)),
                (KeyKind::Tab, _) if m & MOD_SHIFT == 0 => self.pred_sel = Some((sel + 1).min(len - 1)),
                (KeyKind::Tab, _) | (KeyKind::Esc, _) => self.pred_sel = None,
                (KeyKind::Enter, _) => return self.choose_pred(sel),
                _ => self.pred_sel = None,
            }
            if matches!(k.kind, KeyKind::Left | KeyKind::Right | KeyKind::Tab | KeyKind::Esc)
                || (self.cand_vertical && matches!(k.kind, KeyKind::Up | KeyKind::Down))
            {
                return self.handled();
            }
            // NUMPAD-1: non-digit keypad key exiting a post-commit (empty composition) entered prediction row must
            // return `handled = true` and clear the stale row so Windows IMM32 never drops a claimed key.
            if is_keypad && self.composition_empty() {
                self.clear_pred();
                return self.handled();
            }
        }
        // docs/spec/prediction.md §12.4 (catch-up point 1): every path from here on reads the row (`old`) or gives it back, so an owed row is computed first,
        // with the state the previous key left. The paths above return before this line and leave the owed row as it is (docs/spec/prediction.md §12.3).
        self.catch_up_pred();
        // Every other change clears the row; the rules below that recompute or keep it say so.
        let old = std::mem::take(&mut self.pred);
        let was_chain = std::mem::take(&mut self.pred_chain);
        if k.kind == KeyKind::Tab && m == 0 && !old.is_empty() && self.cands.is_none() {
            self.pred = old;
            self.pred_sel = Some(0);
            self.pred_chain = was_chain;
            return self.handled();
        }
        // NUMPAD-1: Shift+Keypad preserves passive prediction row and open runs while composing, and passes through when empty.
        if is_keypad && m != 0 {
            if self.cands.is_some() || !self.composition_empty() {
                self.nothing(old);
                return self.handled();
            }
            return self.passthrough(String::new());
        }
        // NUMPAD-1: unmodified keypad key while a digit run or English run is open settles/extends the run cleanly.
        if is_keypad && self.drun.is_some() {
            let (sent, _) = self.digit_end(true)?;
            let p = if self.fw() { self.full_ascii_for_scheme(k.ch) } else { k.ch };
            if !self.syls.is_empty() || !sent.is_empty() {
                let mut o = self.insert_punct(p)?;
                o.commit.insert_str(0, &sent);
                return Ok(o);
            }
            self.clear_pend();
            self.clear_left();
            return Ok(self.view(true, p.to_string()));
        }
        if is_keypad && !self.run.is_empty() {
            // docs/spec/english-mixed.md §4.2: behind an apostrophe that types `、` the key is a mark of its own (`API、1`).
            let after_pause = self.run.ends_with('\'') && self.run_apostrophe_is_pause();
            if matches!(k.ch, '0'..='9' | '.' | '/' | '-') && !self.fw() && !after_pause {
                let full = self.run.len() == ENGLISH_RUN_MAX;
                let commit = self.run_push(k.ch)?;
                self.pred_dirty = true;
                if full && self.cursor < self.syls.len() {
                    self.refresh()?;
                }
                return Ok(self.view(true, commit));
            }
            let sent = self.end_run()?;
            let p = if self.fw() { self.full_ascii_for_scheme(k.ch) } else { k.ch };
            let mut o = self.insert_punct(p)?;
            o.commit.insert_str(0, &sent);
            return Ok(o);
        }
        // docs/spec/english-mixed.md §7.4: an open run of digit-alphabet keys sees the key before anything else (the entered row and the Tab
        // that enters it came first; a window cannot be open while a run is).
        if self.drun.is_some() {
            return self.digit_run_key(k);
        }
        // docs/spec/english-mixed.md §4.1: an open English run sees the key before anything else.
        if !self.run.is_empty() {
            // docs/spec/keys-and-composition.md §4.1.4: the Space that left the entered row ends the run under the original rules too.
            self.space_hold = row_space;
            let r = self.run_key(k, old);
            self.space_hold = false;
            return r;
        }
        if self.backtick_leader {
            debug_assert!(self.leader_key_on(self.key_scheme == 1) && self.cands.is_none() && !self.ascii);
            match k.kind {
                KeyKind::Esc | KeyKind::Backspace => {
                    self.backtick_leader = false;
                    return self.handled();
                }
                KeyKind::Enter => {
                    let first = self.insert_punct('`')?.commit;
                    let rest = self.take_commit();
                    return Ok(self.view(true, first + &rest));
                }
                KeyKind::Char => {
                    if let Some(p) = ms_backtick_of(k.ch, m) {
                        return self.insert_punct(p);
                    }
                }
                _ => {}
            }
            self.nothing(old);
            return self.handled();
        }
        // Key scheme 2 (docs/spec/keys-and-composition.md §4.1.2): `` ` ``, `Ctrl+0` and `Ctrl+1` open the symbol menu.
        if self.symbol_menu_key(&k) {
            return self.open_symbol_menu(old);
        }
        // Rule 2b (docs/spec/keys-and-composition.md §4.1.1; under every scheme with `set_backtick_key(2)`, §4.1.5): plain backtick (`` ` ``) outside ASCII
        // mode opens the backtick leader (dropping any unfinished syllable in S1; eaten no-op in S3, under key scheme 1 whatever the key would do).
        if !self.ascii && is_char && m == 0 && k.ch == '`' && (ms || self.leader_key_on(ms)) {
            if self.cands.is_some() {
                self.mark_noop();
                return self.handled();
            }
            if self.leader_key_on(ms) {
                self.clear_pend();
                self.backtick_leader = true;
                return self.handled();
            }
        }
        // `set_shift_punct(1)`, `set_backtick_key(1)` (docs/spec/keys-and-composition.md §4.1.5): key scheme 1 with no window open goes by rule 2 for these keys.
        let rule_2 = !ms || (self.cands.is_none() && is_char && (self.shift_types_full(k.ch, m) || (m == 0 && k.ch == '`' && !self.ascii)));
        if !rule_2 {
            // Key scheme 1, rule 2m (docs/spec/keys-and-composition.md §4.1.1, step 7): all 21 Shift+<symbol> keys and
            // 5 plain non-Zhuyin/non-tone symbol keys (`[ ] \ ' =`) produce half-width ASCII (or `full_ascii_s1` in the
            // full-width state; half_punct_of and Mac rule 2 do not run). With a window open they are eaten (K24a).
            // Nothing composed: passed on in half-width (K8), or committed directly with empty preedit in full-width.
            // Only an unfinished syllable: it goes and the character is committed, never passed on (K9; IMM32 drops a
            // claimed-then-passed key, docs/spec/windows-tip.md §5.4). Otherwise the character becomes a unit at the cursor (K10, K9a).
            if let Some(c) = self.ms_punct_of(k.ch, m, is_char) {
                let out_c = if self.fw() { self.full_ascii_for_scheme(c) } else { c };
                if self.cands.is_some() {
                    self.mark_noop();
                    return self.handled();
                }
                if !self.syls.is_empty() {
                    return self.insert_punct(out_c);
                }
                if self.pend.iter().any(Option::is_some) {
                    self.clear_pend();
                    self.clear_left(); // the app's text changes under the cursor, as at a rule 22 pass-through
                    return Ok(self.view(true, out_c.to_string()));
                }
                self.clear_left();
                if self.fw() {
                    return Ok(self.view(true, out_c.to_string()));
                }
                return self.passthrough(String::new());
            }
        } else {
            // Partial half-width punctuation (`set_half_punct`): before Mac rule 2 (`punct_of`).
            if let Some(p) = self.half_punct_of(k.ch, m, is_char) {
                return self.insert_half_punct(p);
            }
            // 2: punctuation.
            let punct = if ctrl_bs {
                Some('、')
            } else if is_char && m == MOD_SHIFT {
                self.punct_of(&SHIFT_PUNCT_2, &SHIFT_PUNCT_1, &SHIFT_PUNCT, k.ch)
            } else if is_char && m == 0 && !self.is_zhuyin_or_tone(k.ch) {
                self.punct_of(&PLAIN_PUNCT_2, &PLAIN_PUNCT_1, &PLAIN_PUNCT, k.ch)
            } else {
                None
            };
            if let Some(p) = punct {
                // docs/spec/keys-and-composition.md §8.2: into the composition at the cursor, not committed. Anything unfinished is dropped.
                return self.insert_punct(p);
            }
        }
        let plain = m == 0;
        // Key schemes 1 and 2, full-width state (docs/spec/keys-and-composition.md §4.1.1, §4.1.2): Shift+letter (and under scheme 1 while composing,
        // Caps+Shift+letter -> full-width lower-case; also non-empty ASCII composition in scheme 1) before an English run could open. Nothing composed:
        // it is sent at once; otherwise it becomes a unit at the cursor (an unfinished syllable goes).
        if self.fw() && is_char && (m == MOD_SHIFT || ms_caps_shift_letter) && k.ch.is_ascii_alphabetic() && (!self.ascii || ms) && self.cands.is_none() {
            let ch = if m & MOD_CAPSLOCK != 0 { k.ch.to_ascii_lowercase() } else { k.ch.to_ascii_uppercase() };
            let p = self.full_ascii_for_scheme(ch);
            if !self.syls.is_empty() {
                return self.insert_punct(p);
            }
            self.clear_pend();
            self.clear_left();
            return Ok(self.view(true, p.to_string()));
        }
        // Key scheme 1, K3, K3a and K7 (before step 8, with no window open; with one, K24 eats the key in `candidate_key_ms`): Shift+letter
        // (or Caps+Shift+letter while composing, emitting lower-case). Only an unfinished syllable: it goes and the letter is committed (K3).
        // Otherwise the letter becomes a half-width unit at the cursor (K3a after the unfinished syllable went, K7). Nothing composed: the rules below (rule 22, or an English run).
        // docs/spec/keys-and-composition.md §4.1.5: `set_shift_letter` gives the letter unit to the other schemes too (an open window closes first, as for an
        // English run), or leaves the key to the English run below. Caps+Shift+letter stays key scheme 1's.
        let letter_unit = ms_caps_shift_letter || (m == MOD_SHIFT && self.shift_letter_is_unit(ms));
        if letter_unit && !ms && is_char && k.ch.is_ascii_alphabetic() {
            self.cands = None;
        }
        if letter_unit && is_char && k.ch.is_ascii_alphabetic() && self.cands.is_none() {
            let letter = if m & MOD_CAPSLOCK != 0 { k.ch.to_ascii_lowercase() } else { k.ch.to_ascii_uppercase() };
            if !self.syls.is_empty() {
                return self.insert_punct(letter);
            }
            if self.pend.iter().any(Option::is_some) {
                self.clear_pend();
                self.clear_left();
                return Ok(self.view(true, letter.to_string()));
            }
        }
        // docs/spec/english-mixed.md §4.1: Shift+letter starts an English run (the letter in upper case, from the keycap and Shift). Not in a vertical window
        // that opened under key scheme 1: rule 8m eats the key there, English mixing on or off (`candidate_key_ms`).
        let ms_window = self.cands.as_ref().is_some_and(|c| c.ms && c.vertical);
        if is_char && m == MOD_SHIFT && k.ch.is_ascii_alphabetic() && self.shadow_on() && !ms_window {
            return self.start_run(k.ch.to_ascii_uppercase());
        }
        let zy = if is_char && plain { self.layout.symbol_of(k.ch) } else { None };
        // NUMPAD-1: under key scheme 1 (`c.ms`), non-digit keypad keys (`0`, `.`, `+`, `-`, `*`, `/`, `=`) are eaten
        // while a candidate window is open (matching `ms_punct_of`), regardless of `c.vertical`.
        if is_keypad && !('1'..='9').contains(&k.ch) && self.cands.as_ref().is_some_and(|c| c.ms) {
            self.mark_noop();
            return self.handled();
        }
        // 3-8: candidates open.
        if self.cands.is_some() && self.candidate_key(k)? {
            return self.chosen();
        }
        // NUMPAD-1: remaining unmodified keypad keys (no open window, or window just closed under schemes 0/2).
        if is_keypad {
            let p = if self.fw() { self.full_ascii_for_scheme(k.ch) } else { k.ch };
            if !self.syls.is_empty() {
                return self.insert_punct(p);
            }
            if self.pend.iter().any(Option::is_some) || !self.pend_prev.is_empty() {
                self.clear_pend();
                self.clear_left();
                return Ok(self.view(true, p.to_string()));
            }
            self.clear_left();
            return self.passthrough(String::new());
        }
        // docs/spec/english-mixed.md §7.4: a digit-alphabet key with nothing unfinished opens a run.
        if let Some(o) = self.digit_start(k)? {
            return Ok(o);
        }
        let tone = match k.kind {
            KeyKind::Space => Some(0),
            KeyKind::Char if plain => self.layout.tone_of(k.ch),
            _ => None,
        };
        let has_pending = self.pend.iter().any(Option::is_some);
        if has_pending {
            // 9-13
            // §3.1: the last slot of a run is for the key that would overrun the record. Switch before
            // shadow_push could discard it. Esc explicitly requested Zhuyin and keeps its replay rules.
            if self.shadow_on() && !self.pend_plain && self.typed.len() == ENGLISH_RECORD_MAX
                && (zy.is_some() || tone.is_some_and(|t| t > 0)) {
                self.run_ascii = true;
                let out = self.revert_keys(Revert::Overwrite, k.ch)?;
                self.long_run_start = Some(self.cursor);
                return Ok(out);
            }
            if let Some((col, sym)) = zy {
                // docs/spec/english-mixed.md §3.2: a key over a symbol of its column (a), or in a column before one that is filled (b), is English.
                if self.shadow_on() {
                    let occupied = self.pend[col].is_some();
                    let later = self.pend[col + 1..].iter().any(Option::is_some);
                    if occupied && self.english_overwrite {
                        return self.revert_keys(Revert::Overwrite, k.ch);
                    }
                    if !occupied && later && self.english_key_order && !self.english_reversal_guard {
                        return self.revert_keys(Revert::Order, k.ch);
                    }
                }
                // docs/spec/prediction.md §6: a symbol whose column does not strictly advance opens a new unit; at the cap with
                // two or more units, such a key is eaten without changing the composition or row.
                if self.abbr_composer() && self.pend[col..].iter().any(Option::is_some) {
                    let units = self.pend_prev.len() + 1;
                    if units < ABBR_MAX_UNITS && self.syls.len() + units < MAX_SYLLABLES {
                        self.pend_tone = None;
                        self.pend_prev.push(std::mem::take(&mut self.pend));
                    } else if !self.pend_prev.is_empty() {
                        self.nothing(old);
                        return self.handled();
                    }
                }
                self.late_keep(col, k.ch);
                self.reread_keep();
                self.pend_tone = None;
                if self.shadow_on() {
                    // docs/spec/english-mixed.md §16.1: what the closing key's comparison counts.
                    let later = self.pend[col + 1..].iter().any(Option::is_some);
                    self.pend_dup += u32::from(self.shadow_key[col].is_some_and(|(key, _)| key == k.ch));
                    self.pend_rev |= self.pend[col].is_none() && later && self.english_key_order && self.english_reversal_guard;
                }
                self.shadow_push(k.ch, col);
                self.pend[col] = Some(sym);
                self.pred_dirty = true;
            } else if let Some(t) = tone {
                if self.pend_prev.is_empty() {
                    if t == 0 && plain && self.space_behavior != 0 && !row_space && !self.space_hold {
                        return self.finish_syllable_then_pref_space(old); // docs/spec/keys-and-composition.md §4.1.4
                    }
                    return self.finish_syllable(t, old, true);
                }
                self.nothing(old); // two or more units: tone and space do nothing (docs/spec/prediction.md §6)
            } else if k.kind == KeyKind::Backspace {
                if self.pend_tone.take().is_some() {
                    self.pred_dirty = true;
                    return self.handled();
                }
                // docs/spec/english-mixed.md §17: with the raw keys shown, Backspace takes the last key shown; what is left is the Zhuyin
                // replay of the other keys, as if only they had been typed (columns, shadow, record and the §16.1 counts).
                if self.raw_preedit_shown() && self.pend_prev.is_empty() {
                    let mut keys = self.typed.clone();
                    keys.pop();
                    if let Some(r) = self.replay(&keys).filter(|r| r.done.is_empty()) {
                        (self.pend, self.shadow_key, self.typed, self.pend_dup, self.pend_rev) = (r.pend, r.shadow, r.typed, r.dup, r.rev);
                        if self.pend.iter().all(Option::is_none) {
                            self.clear_shadow(); // the syllable is gone
                        }
                        self.pred_dirty = true;
                        return self.handled();
                    }
                }
                // Row 11: the last symbol in display order (final, then medial, then initial), as Apple Zhuyin and
                // McBopomofo do (measured 2026-10-06: ㄉㄨㄟ, ㄅ replaces ㄉ, then Backspace gives ㄅㄨ, then ㄅ).
                if let Some(col) = (0..3).rev().find(|&c| self.pend[c].is_some()) {
                    self.pend[col] = None;
                    self.shadow_key[col] = None; // docs/spec/english-mixed.md §3.1: the column's key goes with its symbol
                    self.typed = self.shadow_text(); // and the record forgets the replaced keys: Backspace is mending Zhuyin
                    (self.pend_dup, self.pend_rev) = (0, false); // docs/spec/english-mixed.md §16.1: and the counts with them
                }
                if self.pend.iter().all(Option::is_none) {
                    self.pend_prev.pop().into_iter().for_each(|u| self.pend = u); // an emptied unit goes
                    if self.pend.iter().all(Option::is_none) {
                        self.clear_shadow(); // the syllable is gone
                    }
                }
                self.pred_dirty = true;
            } else if k.kind == KeyKind::Esc {
                self.clear_pend();
            } else if k.kind == KeyKind::Enter && ms {
                self.nothing(old); // K1, K2: Enter and Shift+Enter do nothing
            } else if k.kind == KeyKind::Enter {
                return self.commit_enter(m); // 12a, 12b
            } else if k.kind == KeyKind::Down && self.pend_prev.is_empty() && self.pend_tone.is_none() {
                // docs/spec/prediction.md §5: one unfinished syllable has no lexicon candidates; the window lists the row
                // (an empty row opens nothing, so the key is ignored as before).
                self.open_with_rows(old);
            } else {
                self.nothing(old); // the key does nothing
            }
            return self.handled();
        }
        // 14
        if let Some((col, sym)) = zy {
            self.start_syllable(k.ch, col, sym);
            return self.handled();
        }
        if self.syls.is_empty() {
            // Key scheme 2, full-width state: Space on an empty composition sends the full-width space.
            if self.fw() && k.kind == KeyKind::Space && !self.ascii {
                self.clear_left();
                return Ok(self.view(true, "\u{3000}".to_string()));
            }
            // 22a: a tone key on an empty composition types its mark
            // (ˊ ˇ ˋ ˙) as Apple Zhuyin does, instead of passing the digit on. Unlike Apple, which
            // commits the mark at once, it goes into the composition like punctuation (s3d), so
            // Backspace can still take it back and Enter sends it with the sentence (user's choice).
            if let (KeyKind::Char, Some(t)) = (k.kind, tone) {
                let mark = TONE_MARKS[t];
                return self.insert_token(format!("{PUNCT_PREFIX}{mark}"), Some(mark.to_string()), None);
            }
            // docs/spec/semantic-rerank.md §5.2: the composition stays empty, and the app's text changes under the cursor.
            self.clear_left();
            return self.passthrough(String::new()); // 22
        }
        let n = self.syls.len();
        match k.kind {
            // docs/spec/keys-and-composition.md §4.1.4: the Space preference comes before rules 15 and 16a, and its commit at the end before rule 15m
            // (a space unit under key scheme 1 is rule 15m's own; a modified Space keeps the rules).
            KeyKind::Space if m == 0 && !row_space && !self.space_hold && (self.space_commits() || (self.space_behavior != 0 && !ms)) => {
                return self.pref_space_key().unwrap_or_else(|| self.handled());
            }
            // docs/spec/english-mixed.md §5.4 (English mixing on): Space right after an English token or a space unit types a space
            // (U+3000 in key scheme 1's full-width state).
            KeyKind::Space if self.cursor > 0 && self.breaks_with_space(self.cursor - 1) => {
                self.pred_dirty = true; // docs/spec/english-mixed.md §8: the row behind English reaches the space unit (empty without the table, as before)
                let sp = if ms && self.fw() { "\u{3000}" } else { " " };
                return self.insert_token(format!("{PUNCT_PREFIX}{sp}"), Some(sp.to_string()), None);
            }
            // Key scheme 1, K5: Space types a space unit (U+3000 in full-width state, half-width otherwise); only Down opens the window.
            KeyKind::Space if ms => return self.insert_punct(if self.fw() { '\u{3000}' } else { ' ' }),
            // In front of one (cursor 0) Space opens nothing: the writings list opens with Down only.
            KeyKind::Space if self.cursor == 0 && self.breaks_with_space(0) => self.nothing(old),
            // Key scheme 1, rule 15d: Down opens the window anchored by cursor (`ms_down_anchor`) with the item shown over its span first.
            // Key scheme 0 with `candidate_forward` (docs/spec/keys-and-composition.md §6.1): Space and Down open that same window; the keys
            // inside it stay scheme 0's (`Cands::ms` is false).
            KeyKind::Down if ms => {
                self.open_candidates_with_anchor(Vec::new(), self.ms_down_anchor(), None);
                self.shown_first();
            }
            KeyKind::Space | KeyKind::Down if self.candidate_forward => {
                self.open_candidates_with_anchor(Vec::new(), self.ms_down_anchor(), None);
                self.shown_first();
            }
            KeyKind::Space | KeyKind::Down => self.open_candidates_with_anchor(if was_chain { Vec::new() } else { old }, None, None),
            // Key scheme 1, rule 16u: Up swaps the character before the cursor.
            KeyKind::Up if ms => return self.up_swap(old),
            KeyKind::Up => self.nothing(old),
            KeyKind::Char if tone.is_some() => {
                // Key scheme 1, K25: a tone key types its mark as a unit, as rule 22a does on an empty composition.
                if let (1, Some(t)) = (u8::from(ms), tone) {
                    return self.insert_punct(TONE_MARKS[t].chars().next().unwrap_or(' '));
                }
                self.nothing(old)
            }
            // Key scheme 1, K6: Tab and Shift+Tab do nothing.
            KeyKind::Tab if ms => self.nothing(old),
            KeyKind::Right | KeyKind::End if self.cursor == n => self.nothing(old), // nothing moves
            KeyKind::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyKind::Right => self.cursor = (self.cursor + 1).min(n),
            KeyKind::Home => self.cursor = 0,
            KeyKind::End => self.cursor = n,
            // docs/spec/english-mixed.md §5.3 (English mixing on): the unit before the cursor is an English token. It goes and its
            // text without the last letter becomes an English run there (a one-letter token just goes).
            KeyKind::Backspace if self.cursor > 0 && self.shadow_on() && english_of(&self.syls[self.cursor - 1]).is_some() => {
                self.reopen_token(self.cursor - 1)?;
            }
            KeyKind::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.remove_syllable(self.cursor)?;
            }
            KeyKind::Delete if self.cursor < n => self.remove_syllable(self.cursor)?,
            KeyKind::Backspace | KeyKind::Delete => self.nothing(old),
            // Key scheme 1, K19: Shift+Enter sends the composition and the key is handled, so the app gets no line break.
            KeyKind::Enter if ms => {
                let commit = self.take_commit();
                return Ok(self.view(true, commit));
            }
            KeyKind::Enter => return self.commit_enter(m), // 19, 19a
            KeyKind::Esc => {
                // docs/spec/english-mixed.md §16.6: right after the token the comparison made at Space, Esc is the syllable those keys are today.
                if let Some((i, e, syl)) = self.la_now.take().filter(|(i, e, _)| self.syls.get(*i).and_then(|r| english_of(r)) == Some(e.as_str())) {
                    if self.cursor == i + 1 {
                        return self.auto_undo(i, e, syl);
                    }
                    // docs/spec/keys-and-composition.md §4.1.4: the preference put a space unit after the token in the same press (compose mode, or commit
                    // mode away from the end); Esc takes both back.
                    if self.cursor == i + 2 && self.space_behavior != 0 && self.syls.get(i + 1).is_some_and(|r| is_pref_space_unit(r)) {
                        self.cursor = i + 1;
                        self.remove_syllable(i + 1)?;
                        return self.auto_undo(i, e, syl);
                    }
                }
                self.clear_all()
            }
            _ => {
                let commit = self.take_commit(); // 21
                return self.passthrough(commit);
            }
        }
        self.handled()
    }

    /// Rules 3-8 (docs/spec/keys-and-composition.md §4.1, §4.3). `Ok(true)` = consumed; `Ok(false)` = candidates closed, key
    /// continues at rule 9.
    fn candidate_key(&mut self, k: Key) -> Result<bool, EngineError> {
        if self.cands.as_ref().is_some_and(|c| c.ms && c.vertical) {
            return self.candidate_key_ms(k);
        }
        let Some(c) = &mut self.cands else { return Ok(false) };
        let (len, sel, cols) = (c.list.len(), c.sel, PAGE_SIZE);
        let digit = (matches!(k.kind, KeyKind::Char | KeyKind::Keypad) && k.modifiers == 0 && ('1'..='9').contains(&k.ch))
            .then(|| k.ch as usize - '1' as usize);
        if c.vertical {
            // docs/spec/macos-shell.md §8.6.2: `first` is the first visible row, nine rows (fewer at the end).
            let first = c.first;
            let last_first = len.saturating_sub(PAGE_SIZE); // the first row that still shows the last candidate in the ninth
            match (k.kind, digit) {
                (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                    if first + d < len {
                        self.choose(first + d)?;
                    }
                }
                (KeyKind::Down | KeyKind::Right | KeyKind::Space, _) => {
                    c.sel = (sel + 1).min(len - 1);
                    if c.sel >= first + PAGE_SIZE {
                        c.first = c.sel + 1 - PAGE_SIZE;
                    }
                }
                (KeyKind::Up | KeyKind::Left, _) => {
                    c.sel = sel.saturating_sub(1);
                    c.first = first.min(c.sel);
                }
                (KeyKind::PageDown, _) if first < last_first => {
                    c.first = (first + PAGE_SIZE).min(last_first);
                    // The selection goes to the new first row but never backwards: when the move was clamped the new first
                    // row can be above the selection (10 items, selection on 8: it stays on 8).
                    c.sel = sel.max(c.first);
                }
                (KeyKind::PageUp, _) if first > 0 => {
                    c.first = first.saturating_sub(PAGE_SIZE);
                    c.sel = c.first;
                }
                (KeyKind::PageDown | KeyKind::PageUp, _) => {}
                (KeyKind::Enter, _) => self.choose(sel)?,
                (KeyKind::Esc | KeyKind::Backspace, _) => self.cands = None,
                _ => {
                    self.cands = None;
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if c.expanded {
            let (row, col, last_row) = (sel / cols, sel % cols, (len - 1) / cols);
            // Next row, same column; a short last row ends at its last candidate.
            let below = ((row + 1) * cols + col).min(len - 1);
            match (k.kind, digit) {
                (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                    let idx = row * cols + d;
                    if idx < len {
                        self.choose(idx)?;
                    }
                }
                (KeyKind::Down, _) => c.sel = if row == last_row { sel } else { below },
                (KeyKind::Space, _) => c.sel = if row == last_row { col } else { below },
                // Absolute row 0 collapses; any other row moves up, and `scroll` brings the top row
                // up when the selection leaves it (docs/spec/macos-shell.md §8.4).
                (KeyKind::Up, _) if row == 0 => {
                    c.expanded = false;
                    c.top = 0;
                }
                (KeyKind::Up, _) => c.sel = sel - cols,
                (KeyKind::Left, _) => c.sel = sel.saturating_sub(1),
                (KeyKind::Right, _) => c.sel = (sel + 1).min(len - 1),
                (KeyKind::Enter, _) => self.choose(sel)?,
                (KeyKind::Esc | KeyKind::Backspace, _) => self.cands = None,
                _ => {
                    self.cands = None;
                    return Ok(false);
                }
            }
            if let Some(c) = &mut self.cands {
                if c.expanded {
                    c.scroll();
                }
            }
            return Ok(true);
        }
        let page_start = sel / PAGE_SIZE * PAGE_SIZE;
        let next_page = (page_start + PAGE_SIZE < len).then_some(page_start + PAGE_SIZE);
        match (k.kind, digit) {
            (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                let idx = page_start + d;
                if idx < len {
                    self.choose(idx)?;
                }
            }
            // Left/right move the selection; down
            // expands into the grid, as in the system Zhuyin (docs/spec/keys-and-composition.md §4.3 b-4).
            (KeyKind::Up | KeyKind::Left, _) => c.sel = sel.saturating_sub(1),
            (KeyKind::Right, _) => c.sel = (sel + 1).min(len - 1),
            (KeyKind::Down, _) => {
                c.expanded = true;
                c.top = sel / PAGE_SIZE;
            }
            (KeyKind::Space, _) => c.sel = next_page.unwrap_or(0),
            (KeyKind::Enter, _) => self.choose(sel)?,
            (KeyKind::Esc | KeyKind::Backspace, _) => self.cands = None,
            _ => {
                self.cands = None;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Key scheme 1's rules 3-8 (docs/spec/keys-and-composition.md §4.1, K12-K17 and K21-K24) for a vertical window that opened under it: the visible range is a whole
    /// page, so `first` stays a multiple of `PAGE_SIZE` and `sel` inside `first..first + PAGE_SIZE`. No key that reaches here closes the window and goes on (rule 8): each is
    /// consumed, and the ones without a row (Backspace, Tab, Right, Left, Home, Delete, a Zhuyin key, Shift+letter, Caps+Shift+letter) change nothing. Always `Ok(true)`. Under `key_scheme == 1`,
    /// symbol keys (rule 2m) and the 6 `Ctrl+<symbol>` keys (rule 1m) never get here: steps 3 and 7 handle them before `candidate_key_ms` (`Ctrl+\` passes through at rule 1).
    fn candidate_key_ms(&mut self, k: Key) -> Result<bool, EngineError> {
        let Some(c) = &mut self.cands else { return Ok(false) };
        let (len, sel, first) = (c.list.len(), c.sel, c.first);
        let digit = (matches!(k.kind, KeyKind::Char | KeyKind::Keypad) && k.modifiers == 0 && ('1'..='9').contains(&k.ch))
            .then(|| k.ch as usize - '1' as usize);
        if c.expanded {
            let total = len;
            let n = (total - first).min(WIN_EXPAND_PAGE);
            let rel = sel - first;
            let last_first = total.saturating_sub(1) / WIN_EXPAND_PAGE * WIN_EXPAND_PAGE;
            match (k.kind, digit) {
                (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                    let col = rel / PAGE_SIZE;
                    let idx = first + col * PAGE_SIZE + d;
                    if idx < first + n {
                        self.choose(idx)?;
                    }
                }
                (KeyKind::Down, _) => {
                    c.sel = (sel + 1) % total;
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
                (KeyKind::Up, _) => {
                    c.sel = if sel == 0 { total - 1 } else { sel - 1 };
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
                (KeyKind::Right, _) => {
                    let row = rel % PAGE_SIZE;
                    if sel + PAGE_SIZE < first + n {
                        c.sel = sel + PAGE_SIZE;
                    } else {
                        let next_first = if first + WIN_EXPAND_PAGE < total { first + WIN_EXPAND_PAGE } else { 0 };
                        let next_n = (total - next_first).min(WIN_EXPAND_PAGE);
                        c.sel = next_first + row.min(next_n - 1);
                        c.first = next_first;
                    }
                }
                (KeyKind::Left, _) => {
                    let row = rel % PAGE_SIZE;
                    let col = rel / PAGE_SIZE;
                    if col > 0 {
                        c.sel = sel - PAGE_SIZE;
                    } else {
                        let prev_first = if first >= WIN_EXPAND_PAGE { first - WIN_EXPAND_PAGE } else { last_first };
                        let prev_n = (total - prev_first).min(WIN_EXPAND_PAGE);
                        let last_col = (prev_n - 1) / PAGE_SIZE;
                        c.sel = prev_first + (last_col * PAGE_SIZE + row).min(prev_n - 1);
                        c.first = prev_first;
                    }
                }
                (KeyKind::Space | KeyKind::PageDown, _) => {
                    c.first = if first + WIN_EXPAND_PAGE < total { first + WIN_EXPAND_PAGE } else { 0 };
                    c.sel = c.first;
                }
                (KeyKind::PageUp, _) => {
                    c.first = if first >= WIN_EXPAND_PAGE { first - WIN_EXPAND_PAGE } else { last_first };
                    c.sel = c.first;
                }
                (KeyKind::End, _) => {
                    c.first = last_first;
                    c.sel = total - 1;
                }
                (KeyKind::Enter, _) if k.modifiers & MOD_SHIFT != 0 => self.cands = None,
                (KeyKind::Enter, _) => self.choose(sel)?,
                (KeyKind::Esc, _) => self.cands = None,
                _ => {}
            }
            return Ok(true);
        }
        let last_first = len.saturating_sub(1) / PAGE_SIZE * PAGE_SIZE;
        match (k.kind, digit) {
            (KeyKind::Tab | KeyKind::Right, _) if c.win_expand => {
                if len > PAGE_SIZE {
                    c.expanded = true;
                    c.first = (c.sel / WIN_EXPAND_PAGE) * WIN_EXPAND_PAGE;
                }
            }
            (KeyKind::Char | KeyKind::Keypad, Some(d)) => {
                if first + d < len {
                    self.choose(first + d)?;
                }
            }
            // K16: the next one, across the page; after the last one the first.
            (KeyKind::Down, _) => {
                c.sel = if sel + 1 < len { sel + 1 } else { 0 };
                c.first = c.sel / PAGE_SIZE * PAGE_SIZE;
            }
            // K13: the previous one, across the page; before the first one the last.
            (KeyKind::Up, _) => {
                c.sel = if sel > 0 { sel - 1 } else { len.saturating_sub(1) };
                c.first = c.sel / PAGE_SIZE * PAGE_SIZE;
            }
            // K14: the next page, its first row selected; after the last page the first.
            (KeyKind::Space | KeyKind::PageDown, _) => {
                c.first = if first < last_first { first + PAGE_SIZE } else { 0 };
                c.sel = c.first;
            }
            // K15: the previous page, its first row selected; before the first page the last.
            (KeyKind::PageUp, _) => {
                c.first = if first > 0 { first - PAGE_SIZE } else { last_first };
                c.sel = c.first;
            }
            // K22: the last page, its last row selected.
            (KeyKind::End, _) => {
                c.sel = len.saturating_sub(1);
                c.first = last_first;
            }
            // K23: Shift+Enter closes the window and chooses nothing.
            (KeyKind::Enter, _) if k.modifiers & MOD_SHIFT != 0 => self.cands = None,
            (KeyKind::Enter, _) => self.choose(sel)?,
            (KeyKind::Esc, _) => self.cands = None,
            _ => {}
        }
        Ok(true)
    }

    fn is_zhuyin_or_tone(&self, ch: char) -> bool {
        self.layout.symbol_of(ch).is_some() || self.layout.tone_of(ch).is_some()
    }

    /// Punctuation layout 3 (docs/spec/keys-and-composition.md §8.1): Pinyin / Shuangpin punctuation keys,
    /// active only under `Layout::Flypy` / `Layout::Pinyin` when `key_scheme != 1`.
    fn pinyin_punct_layout_with(&self, ms: bool) -> bool {
        self.punct_layout == 3
            && !ms
            && matches!(self.layout, Layout::Flypy | Layout::Pinyin)
    }

    /// Key scheme 2 with punctuation layout 2, or with layout 3 on Zhuyin layouts (fallback to scheme 2's default):
    /// libchewing's punctuation keys and `↓` lists.
    fn chewing_layout(&self) -> bool {
        self.key_scheme == 2
            && (self.punct_layout == 2
                || (self.punct_layout == 3 && !matches!(self.layout, Layout::Flypy | Layout::Pinyin)))
    }

    /// Full-width form of a printable ASCII character for the active key scheme:
    /// scheme 1 uses pure Unicode full-width (`full_ascii_s1`); scheme 2 keeps `full_ascii`.
    fn full_ascii_for_scheme(&self, c: char) -> char {
        if self.key_scheme == 1 { full_ascii_s1(c) } else { full_ascii(c) }
    }

    /// The full-width state in force: under key scheme 2 (preserved across layouts, including Flypy/Pinyin keypad),
    /// or under key scheme 1 on Zhuyin layouts (`Standard` / `Eten`).
    fn fw(&self) -> bool {
        self.full_width
            && (self.key_scheme == 2
                || (self.key_scheme == 1 && matches!(self.layout, Layout::Standard | Layout::Eten)))
    }

    /// The keys that open the two-level symbol menu (docs/spec/keys-and-composition.md §4.1.2):
    /// plain backtick (`` ` ``) on Zhuyin layouts outside the ASCII state when enabled, plus `Ctrl+0` and `Ctrl+1` under key scheme 2.
    fn symbol_menu_key(&self, k: &Key) -> bool {
        if !self.symbol_menu_enabled()
            || self.ascii
            || !matches!(self.layout, Layout::Standard | Layout::Eten)
            || k.kind != KeyKind::Char
        {
            return false;
        }
        if self.key_scheme == 2 {
            (k.modifiers == 0 && k.ch == '`') || (k.modifiers == MOD_CONTROL && matches!(k.ch, '0' | '1'))
        } else {
            k.modifiers == 0 && k.ch == '`'
        }
    }

    /// Opens the first level of the symbol menu when nothing is unfinished and no window is open; otherwise (an unfinished syllable, a window open, no menu file) the key is
    /// eaten and changes nothing.
    fn open_symbol_menu(&mut self, old: Vec<Pred>) -> Result<Output, EngineError> {
        let Some(menu) = self.sym_menu.clone().filter(|_| self.cands.is_none() && self.pend.iter().all(Option::is_none) && self.pend_prev.is_empty()) else {
            self.nothing(old);
            return self.handled();
        };
        let mut c = Cands::new(menu.entries.iter().map(|e| (e.name.clone(), 1)).collect(), self.cand_vertical, false, self.vertical_expand);
        c.sym = 1;
        self.pred_sel = None;
        self.cands = Some(c);
        self.handled()
    }

    /// Choosing item `idx` of a symbol menu window (`c`, already taken from `self.cands`): a category opens its symbols as the second level; a leaf or a second-level symbol is
    /// inserted at the cursor as a punctuation unit (reading `PUNCT_PREFIX` + the symbol, so it is never learned), not sent.
    fn choose_symbol(&mut self, c: &Cands, idx: usize) -> Result<(), EngineError> {
        let Some((word, _)) = c.list.get(idx) else { return Ok(()) };
        if c.sym == 1 {
            let items = self.sym_menu.as_ref().and_then(|m| m.entries.get(idx)).map(|e| e.items.clone()).unwrap_or_default();
            if !items.is_empty() {
                let mut next = Cands::new(items.into_iter().map(|s| (s, 1)).collect(), c.vertical, false, c.win_expand);
                next.sym = 2;
                self.cands = Some(next);
                return Ok(());
            }
        }
        let word = word.clone();
        let commit = self.insert_token(format!("{PUNCT_PREFIX}{word}"), Some(word), None)?.commit;
        if !commit.is_empty() {
            self.commit_out = Some(commit);
        }
        Ok(())
    }

    /// Key scheme 1 rule 2m: all 21 Shift+<symbol> keys and 5 plain non-Zhuyin/non-tone symbol keys (`[ ] \ ' =`) produce half-width ASCII.
    /// Plain backtick (`` ` ``) is handled by rule 2b (leader key) instead.
    pub(super) fn ms_punct_of(&self, ch: char, m: u32, is_char: bool) -> Option<char> {
        if !is_char {
            return None;
        }
        if m == MOD_SHIFT {
            HALF_PUNCT_SHIFT.iter().find(|e| e.keycap == ch).map(|e| e.ascii)
        } else if m == 0 && ch != '`' && !self.is_zhuyin_or_tone(ch) {
            HALF_PUNCT_PLAIN.iter().find(|e| e.keycap == ch).map(|e| e.ascii)
        } else {
            None
        }
    }

    /// Partial half-width punctuation (`set_half_punct`): returns the half-width ASCII mark when the key's bit is set.
    /// Guarded against the ASCII state and against Zhuyin/tone keys (so ETen's `'` and `=` stay Zhuyin).
    fn half_punct_of(&self, ch: char, m: u32, is_char: bool) -> Option<char> {
        if self.half_punct_mask == 0 || self.ascii || !is_char {
            return None;
        }
        let table: &[HalfPunctEntry] = if m == MOD_SHIFT {
            &HALF_PUNCT_SHIFT
        } else if m == 0 && !self.is_zhuyin_or_tone(ch) {
            &HALF_PUNCT_PLAIN
        } else {
            return None;
        };
        let entry = table.iter().find(|e| e.keycap == ch)?;
        ((self.half_punct_mask & (1u32 << entry.bit)) != 0).then_some(entry.ascii)
    }

    /// Full-width base (and optional secondary mark) for an ASCII character inserted via `set_half_punct`.
    #[cfg(test)]
    fn half_punct_full(&self, ch: char) -> Option<(&'static str, Option<&'static str>)> {
        self.half_punct_full_with(ch, self.key_scheme == 1)
    }

    /// Like `half_punct_full`, using the latched `ms` scheme so an open `PunctPopup::Leader` stays consistent across `key_scheme` changes.
    fn half_punct_full_with(&self, ch: char, ms: bool) -> Option<(&'static str, Option<&'static str>)> {
        HALF_PUNCT_SHIFT
            .iter()
            .chain(HALF_PUNCT_PLAIN.iter())
            .find(|e| e.ascii == ch)
            .map(|e| {
                if self.pinyin_punct_layout_with(ms) {
                    (e.full3, e.sec3)
                } else if !ms && self.chewing_layout() && e.ascii == '_' {
                    ("—", e.sec)
                } else if self.punct_layout == 1 || (!ms && self.chewing_layout()) {
                    (e.full1, e.sec)
                } else {
                    (e.full0, e.sec)
                }
            })
    }

    /// Rule 2's table: the key's cell in punctuation layout 2 (`two`, under key scheme 2) or 1 (`one`) when that layout is chosen and has the key, else layout 0's (`base`).
    fn punct_of(&self, two: &[(char, char)], one: &[(char, char)], base: &[(char, char)], ch: char) -> Option<char> {
        let find = |t: &[(char, char)]| t.iter().find(|(c, _)| *c == ch).map(|(_, p)| *p);
        self.chewing_layout()
            .then(|| find(two))
            .flatten()
            .or_else(|| (self.punct_layout == 1).then(|| find(one)).flatten())
            .or_else(|| find(base))
    }

    /// Rule 2's insertion, also the key scheme 1 rows that put a character into the composition: anything unfinished goes, an open window closes, and `p` becomes a
    /// one-character fixed unit at the cursor (docs/spec/keys-and-composition.md §8.2; a half-width one is what `set_ascii` makes).
    fn insert_punct(&mut self, p: char) -> Result<Output, EngineError> {
        self.clear_pend();
        self.cands = None;
        self.insert_token(format!("{PUNCT_PREFIX}{p}"), Some(p.to_string()), None)
    }

    /// Rule 2 insertion for a mark from `set_half_punct`: marks the `Fixed` unit with `from_half_punct = true` so `Down` offers full-width alternatives.
    fn insert_half_punct(&mut self, p: char) -> Result<Output, EngineError> {
        self.clear_pend();
        self.cands = None;
        self.insert_token_inner(format!("{PUNCT_PREFIX}{p}"), Some(p.to_string()), None, true, false, false)
    }

    /// Unified symbol validation shared with `windows/proto` (`WIN-PUNCT-KEYPAD-1` §2.3, `[F5]`):
    /// 1..=8 Unicode scalars, 1..=16 UTF-16 code units, 1..=32 UTF-8 bytes, rejecting all Unicode
    /// control characters (C0, DEL, C1 `U+0080..=U+009F`), `U+2028`/`U+2029`, and BiDi controls
    /// (`U+202A..=U+202E`, `U+2066..=U+2069`).
    pub fn is_valid_insert_symbol(sym: &str) -> bool {
        if sym.is_empty() || sym.len() > 32 {
            return false;
        }
        let mut scalars = 0usize;
        let mut utf16 = 0usize;
        for c in sym.chars() {
            scalars += 1;
            utf16 += c.len_utf16();
            if scalars > 8 || utf16 > 16 {
                return false;
            }
            if c.is_control()
                || matches!(
                    c,
                    '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
            {
                return false;
            }
        }
        scalars >= 1
    }

    /// Inserts a pre-validated punctuation/symbol string directly into the composition (or commits it
    /// directly when idle) without learning the symbol itself (`WIN-PUNCT-KEYPAD-1` §2.3, `[F5]`):
    /// - Returns `Ok(None)` when `sym` fails `is_valid_insert_symbol` (state unchanged).
    /// - Clears any pending/owed prediction state before dispatching.
    /// - `Layout::Standard | Layout::Eten`: settles any open `drun` by screen (preserving visible
    ///   digits `r.buf[..r.m]`) or open English `run`, drops unfinished Zhuyin tails, and either
    ///   commits `{sent}{sym}` when `syls` is empty (clearing left context) or inserts a
    ///   `PUNCT_PREFIX`-tagged punctuation token at the cursor (prepending overflow `sent` if any)
    ///   and runs `cap_after` + `mixed_sweep`.
    /// - `Layout::Flypy | Layout::Pinyin`: commits `[composition] + sym` atomically via
    ///   `commit_punct_popup_choice`, never writing into empty `self.syls`.
    pub fn insert_symbol(&mut self, sym: &str) -> Result<Option<Output>, EngineError> {
        if !Self::is_valid_insert_symbol(sym) {
            return Ok(None);
        }
        self.clear_pred();
        self.pred_dirty = false;
        if matches!(self.layout, Layout::Flypy | Layout::Pinyin) {
            if !self.flypy.en_run.is_empty() {
                self.flypy_end_run(); // an open English run ends as it does before any other mark
            }
            return Ok(Some(self.commit_punct_popup_choice(sym)));
        }
        self.cap_snapshot();
        self.punct_popup = None;
        self.cands = None;
        self.up_run = None;
        self.last_digits = None;
        self.split_keys.clear();
        self.last_short = None;
        self.last_auto = None;
        self.late = None;
        self.reread = None;
        let sent = if self.drun.is_some() {
            let (sent, _) = self.digit_end(true)?;
            self.pred_dirty = false;
            sent
        } else if !self.run.is_empty() {
            let sent = self.end_run()?;
            self.pred_dirty = false;
            sent
        } else {
            String::new()
        };
        self.clear_pend();
        if self.syls.is_empty() {
            self.clear_left();
            return Ok(Some(self.view(true, format!("{sent}{sym}"))));
        }
        let mut o = match self.insert_token(format!("{PUNCT_PREFIX}{sym}"), Some(sym.to_string()), None) {
            Ok(o) => o,
            Err(e) => {
                self.clear_all();
                return Err(e);
            }
        };
        if !sent.is_empty() {
            o.commit.insert_str(0, &sent);
        }
        if let Err(e) = self.cap_after(&mut o) {
            self.clear_all();
            return Err(e);
        }
        self.mixed_sweep();
        Ok(Some(o))
    }

    /// docs/spec/keys-and-composition.md §4.3 mouse pick: `index` is a position in the last output's `candidates`: the candidate window's, or, with
    /// the window closed, the V3 prediction row's (entered or not). `Ok(None)` when there is neither or `index` is
    /// outside that output (state unchanged).
    pub fn pick(&mut self, index: usize) -> Result<Option<Output>, EngineError> {
        match &self.punct_popup {
            Some(PunctPopup::Leader { .. }) => return Ok(None),
            Some(PunctPopup::Window { cands, .. }) => {
                let (first, n) = cands.window();
                if index >= n {
                    return Ok(None);
                }
                let chosen = cands.list[first + index].0.clone();
                let o = self.commit_punct_popup_choice(&chosen);
                self.close_call(!o.commit.is_empty());
                return Ok(Some(o));
            }
            None => {}
        }
        if self.layout == Layout::Pinyin {
            let o = self.pinyin_click(index);
            if let Some(o) = &o {
                self.close_call(!o.commit.is_empty());
            }
            return Ok(o);
        }
        let Some(c) = &self.cands else {
            // docs/spec/prediction.md §12.4 (catch-up point 2): with the window closed the click reads the row, so an owed row is computed first.
            let owed = self.pred_owed;
            self.catch_up_pred();
            // docs/spec/prediction.md §1.1: a click on the prediction row selects at once, entered or not.
            if index >= self.pred.len() {
                // Nothing to pick; but when the catch-up just made the row, the output the click came from is out of date: send the new one (§12.4).
                return if owed { self.handled().map(Some) } else { Ok(None) };
            }
            self.last_digits = None; // docs/spec/english-mixed.md §7.7: the next state-changing key clears the other reading of the syllable that closed
            self.reread = None;
            self.split_keys.clear();
            self.last_short = None;
            self.last_auto = None;
            self.pred_dirty = false;
            self.cap_snapshot(); // only now that the click picks something: nothing else takes it
            let mut r = self.choose_pred(index).and_then(|mut o| self.cap_after(&mut o).map(|()| o));
            self.mixed_sweep();
            if let Ok(o) = &r {
                self.close_call(!o.commit.is_empty());
            }
            if r.is_err() {
                self.clear_all();
            } else if std::mem::take(&mut self.pred_dirty) {
                #[cfg(feature = "pred-probe")]
                let pp = self.pred_probe_begin("pick");
                self.refresh_pred();
                #[cfg(feature = "pred-probe")]
                self.pred_probe_end(pp);
                if let Ok(o) = &mut r {
                    (o.candidates, o.selected, o.total) = self.pred_view();
                    o.vertical = self.pred_vertical();
                }
            }
            return r.map(Some);
        };
        let (first, n) = c.window();
        if index >= n {
            return Ok(None);
        }
        if self.layout == Layout::Flypy {
            let o = self.flypy_choose(first + index)?;
            self.close_call(!o.commit.is_empty());
            return Ok(Some(o));
        }
        self.pred_dirty = false;
        self.cap_snapshot();
        // The frozen head (composition-cap) is part of the pick, before the row is recomputed from the path.
        let mut r = self.choose(first + index).and_then(|()| self.chosen()).and_then(|mut o| self.cap_after(&mut o).map(|()| o));
        self.mixed_sweep();
        if let Ok(o) = &r {
            self.close_call(!o.commit.is_empty());
        }
        if r.is_err() {
            self.clear_all();
        } else if std::mem::take(&mut self.pred_dirty) {
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("pick");
            self.refresh_pred(); // an item that changed the composition without a key: a short word's English token, a row item, a digit alternative
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
            if let Ok(o) = &mut r {
                (o.candidates, o.selected, o.total) = self.pred_view();
                o.vertical = self.pred_vertical();
            }
        }
        r.map(Some)
    }

    /// docs/spec/keys-and-composition.md §3.1: complete the pending syllable with tone 0..=4 (0 = space = tone 1).
    /// `auto`: the key is rule 10's own closing key (not the digit layer's tail, not the tone moved up), so it may be a decision point of
    /// docs/spec/english-mixed.md §16.
    fn finish_syllable(&mut self, tone: usize, old: Vec<Pred>, mut auto: bool) -> Result<Output, EngineError> {
        if let Some(l) = self.late_in.take() {
            auto &= !self.late_merge(l, tone)?; // docs/spec/english-mixed.md §7.4; a syllable that took late keys back is the digit layer's
        }
        let mut syl: String = self.pend.iter().flatten().collect();
        // tone index 1..=4 -> marks[1..=4]; space (0) -> unmarked tone 1
        syl.push_str(TONE_MARKS[tone]);
        let entries = self.lex.entries(std::slice::from_ref(&syl));
        let missing = entries.is_empty();
        // §3.2 (c), #469: a literal initial has no Han reading to score in §16. Keep it on the token's list.
        // Letters alone (bearer) need no table. With digits (f1, b2b), check the whole record.
        let literal_initial = auto && tone == 0 && self.shadow_on() && !self.pend_plain
            && matches!(self.pend, [Some(_), None, None])
            && matches!(entries.as_slice(), [(word, _)] if word.as_str() == syl);
        let overwritten_initial = literal_initial && self.typed.len() > 1
            && (self.typed.bytes().all(|b| b.is_ascii_alphabetic()) || self.known_english_keys(&self.typed));
        drop(entries);
        // docs/spec/keys-and-composition.md §3.2 (2): an unaccepted syllable (or an unaccepted neutral tail right after a second tone) is accepted as typed
        // and goes on as a syllable of the lexicon, scored as its third tone (`score`) wherever a score is read here.
        let sandhi = if missing { self.tone3_accepts(&syl) } else { None };
        let known = !missing || sandhi.is_some();
        if overwritten_initial || (!known && !self.adjacent_accepts(&syl, tone) && !self.one_sym_accepts(&syl, tone)) {
            // docs/spec/english-mixed.md §3.4: the adjacent-key rule above had its turn; what it did not take reverts (c).
            if let Some(o) = self.revert_missing(tone)? {
                // An earlier tone may have closed the first syllable (mp3fs) and a digit run may
                // follow it (m61a1). Offer the exact whole spelling on Down without rewriting Chinese.
                if overwritten_initial && self.cursor == self.syls.len() && self.cursor >= 2
                    && !self.is_punct(0) && self.syls[1..self.cursor - 1].iter().all(|s| digit_of(s).is_some())
                    && self.known_english_keys(&self.split_keys) {
                    self.last_short = Some((0, self.split_keys.clone()));
                }
                return Ok(o);
            }
            if self.key_scheme == 1 && tone > 0 && self.pend_prev.is_empty() {
                self.clear_pred();
                self.pend_tone = Some(tone);
                return self.handled();
            }
            self.nothing(old); // A syllable the lexicon lacks changes nothing
            return self.handled();
        }
        // docs/spec/english-mixed.md §16: a syllable the lexicon has, typed with a replaced key or a key out of column order, is English when the comparison says so.
        let score = sandhi.unwrap_or_else(|| syl.clone());
        if auto && known {
            self.auto_point = self.auto_point_of(&score);
            if let Some(n) = self.auto_point {
                if let Some(o) = self.auto_english(tone, &syl, &score, n)? {
                    return Ok(o);
                }
            }
        }
        // docs/spec/english-mixed.md §6: the keys of a short word (in the lexicon, so no revert), or of a syllable some key of which
        // replaced another (the record is not the shadow), that the candidate list adds the English of.
        let short = (known && self.shadow_on()).then(|| {
            let mut keys = self.typed.clone();
            keys.extend((tone > 0).then(|| TONE_KEYS_STANDARD[tone - 1]));
            (self.typed != self.shadow_text(), keys)
        });
        self.clear_pend();
        self.pred_dirty = true;
        self.reread_at_syllable()?;
        self.try_promote_orphan_digits(&syl);
        let o = self.insert_token(syl, None, None)?;
        if let Some((_, word)) = short.filter(|(over, w)| *over || ENGLISH_SHORT.contains(&w.as_str())
            || (literal_initial && w.len() == 1 && self.known_english_keys(w))).filter(|_| self.cursor > 0) {
            self.last_short = Some((self.cursor - 1, word));
        }
        Ok(o)
    }

    /// Middle-position orphan neutral-tone recovery (e.g. `前` + `1 0 7` + `ㄊㄧㄢ` -> `前半天`, while `前107名` stays digits):
    /// when `2..=3` unpicked digit tokens immediately before `cursor` end with `7`, are preceded by a Han syllable,
    /// spell an orphan neutral-tone syllable `mid_syl` with `tone3::neutral_single`, and `[preceding 1..=2 Han syls, mid_syl, next_syl]`
    /// forms an exact lexicon word, replace those digit tokens with `mid_syl` before inserting `next_syl`.
    fn try_promote_orphan_digits(&mut self, next_syl: &str) {
        if !self.digits_active() || !self.tone3 || self.lm.is_none() || self.cursor < 3 {
            return;
        }
        if digit_of(&self.syls[self.cursor - 1]) != Some('7') {
            return;
        }
        let Some(env) = self.digit_env() else {
            return;
        };
        let legal = &env.cache.legal;
        for len in [3usize, 2usize] {
            if self.cursor <= len {
                continue;
            }
            let start = self.cursor - len;
            if self.is_punct(start - 1) {
                continue;
            }
            let mut dkeys = Vec::with_capacity(len);
            let mut all_unpicked_digits = true;
            for i in start..self.cursor {
                let Some(d) = digit_of(&self.syls[i]) else {
                    all_unpicked_digits = false;
                    break;
                };
                if !self.fixed.iter().any(|f| f.start == i && f.end == i + 1 && f.from_digit_run && f.pre.is_none() && f.own.is_none() && !f.frozen) {
                    all_unpicked_digits = false;
                    break;
                }
                dkeys.push(d);
            }
            if !all_unpicked_digits {
                continue;
            }
            let units = legal.tail_units(&dkeys).or_else(|| self.english_reversal_guard.then(|| legal.tail_units_in_columns(&dkeys)).flatten());
            let Some(units) = units else { continue };
            if units.len() != 1 || !units[0].done || units[0].tone != Some('˙') {
                continue;
            }
            let mid_syl: String = units[0].chars.iter().chain(units[0].tone.iter()).collect();
            if self.lex.has_single(&mid_syl) || !self.lex.has_syllable(&mid_syl) || !crate::tone3::neutral_single(&self.lex, &mid_syl) {
                continue;
            }
            let mut matched = false;
            for k in 1..=start.min(2) {
                let prefix = &self.syls[start - k..start];
                if prefix.iter().any(|s| s.starts_with('_')) {
                    break;
                }
                let mut key: Vec<String> = Vec::with_capacity(k + 2);
                key.extend_from_slice(prefix);
                key.push(mid_syl.clone());
                key.push(next_syl.to_string());
                if !self.lex.entries(&key).is_empty() {
                    matched = true;
                    break;
                }
            }
            if !matched {
                continue;
            }
            // Replace the `len` digit tokens at `start..self.cursor` with the single syllable `mid_syl`.
            let end = self.cursor;
            let shrink = len - 1;
            self.syls.splice(start..end, std::iter::once(mid_syl));
            self.cut_as_typed(start, end);
            self.as_typed.iter_mut().filter(|t| t.0 >= start).for_each(|t| t.0 += 1);
            self.fixed.retain_mut(|f| {
                if f.end <= start {
                    true
                } else if f.start >= end {
                    f.start -= shrink;
                    f.end -= shrink;
                    f.key = None;
                    true
                } else {
                    false
                }
            });
            self.cursor = start + 1;
            return;
        }
    }

    /// Sandhi (docs/spec/keys-and-composition.md §3.2 (2), docs/spec/decoder.md §6.6): with the switch on and a model loaded, an unaccepted syllable, or an
    /// unaccepted neutral tail right after a second-tone syllable, is accepted: `Some(Xˇ)`, the reading it is scored as. So is, after any syllable of the
    /// composition, a neutral syllable without a one-syllable entry one of whose four tones has one (K): `Some` of the best-scoring of them. `None`: not this rule's.
    fn tone3_accepts(&self, syl: &str) -> Option<String> {
        if !self.tone3 || self.lm.is_none() {
            return None;
        }
        let prev_rises = self.cursor.checked_sub(1).and_then(|i| self.syls.get(i)).is_some_and(|p| p.ends_with('ˊ') && !p.starts_with(PUNCT_PREFIX));
        let ok = crate::tone3::unaccepted(&self.lex, syl) || (prev_rises && crate::tone3::unaccepted_tail(&self.lex, syl));
        if ok {
            return crate::tone3::third(syl);
        }
        // K (docs/spec/keys-and-composition.md §3.2 (2)): a neutral syllable without a one-syllable entry, after some syllable of the composition (punctuation
        // and English tokens are none), when one of X, Xˊ, Xˇ, Xˋ has an entry: scored as the best of them.
        let after_syllable = self.syls[..self.cursor.min(self.syls.len())].iter().any(|p| !p.starts_with(PUNCT_PREFIX));
        after_syllable.then(|| self.neutral_best(syl)).flatten()
    }

    /// Fuzzy input, bit 4 (docs/spec/decoder.md §6.2): a syllable the lexicon lacks is accepted when it has a lexicon
    /// syllable it may have been mistyped from. Needs a language model (the bigram decoder reads the alternatives; `decode_beam`
    /// does not) and the standard layout (the neighbour table is that layout's keyboard). Through the rows above and below Space does not take what
    /// `space_leaves_to_english` says, as with bit 5; the same-row neighbours take it as ever.
    fn adjacent_accepts(&self, syl: &str, tone: usize) -> bool {
        // An accepted syllable always decodes: the adjacent-key table lists only syllables with a one-syllable entry (`Lexicon::tol`),
        // so a non-empty alternative list always has a reading the decoder can read the syllable alone through.
        self.fuzzy & FUZZY_ADJACENT != 0
            && self.lm.is_some()
            && self.layout == Layout::Standard
            && !self.lex.has_syllable(syl)
            && (!self.lex.adjacent_alts(syl).is_empty() || (!self.space_leaves_to_english(tone) && !self.lex.vertical_alts(syl).is_empty()))
    }

    /// With English mixing on, a syllable finished by Space (`tone` 0) at least one of whose columns was overwritten while typing (`line`, `steam`, `wifi`,
    /// `meeting`) is left to the English revert (`revert_missing`) by the wider slip rules.
    fn space_leaves_to_english(&self, tone: usize) -> bool {
        self.shadow_on() && tone == 0 && self.typed != self.shadow_text()
    }

    /// Fuzzy input, bit 5 (docs/spec/keys-and-composition.md §3.3): a syllable the lexicon lacks is accepted when one symbol of some lexicon syllable,
    /// replaced by another of its column, shows it. Needs a language model; both layouts (no keyboard row is read). With English mixing on, Space does not
    /// take a syllable at least one of whose columns was overwritten while typing (`line`, `steam`, `wifi`): that reverts to English (`revert_missing`).
    /// A tone key does, as a syllable the lexicon lacks always did.
    fn one_sym_accepts(&self, syl: &str, tone: usize) -> bool {
        self.fuzzy & FUZZY_ONE_SYM != 0
            && self.lm.is_some()
            && !self.lex.has_syllable(syl)
            && !self.lex.one_sym_alts(syl).is_empty()
            && !self.space_leaves_to_english(tone)
    }

    /// Insert one token (a syllable, or punctuation with its fixed word) at the cursor, shift the
    /// fixed words on its right, recompute; at MAX_SYLLABLES tokens commit everything (docs/spec/keys-and-composition.md §8.2).
    fn insert_token(&mut self, reading: String, fixed_word: Option<String>, zh: Option<String>) -> Result<Output, EngineError> {
        self.insert_token_inner(reading, fixed_word, zh, false, false, false)
    }

    /// `more`: the caller puts another one behind it at once (the digits of one run, the syllables of a word with English in it), so this one does not send.
    fn insert_token_inner(&mut self, reading: String, fixed_word: Option<String>, zh: Option<String>, from_half_punct: bool, from_digit_run: bool, more: bool) -> Result<Output, EngineError> {
        self.keep_shown(); // the call may send further on, whoever made it: a key, a setting, `reset`
        // docs/spec/keys-and-composition.md §6.5: a newly typed syllable frees the pieces a deletion split off, before anything decodes.
        // Punctuation, English tokens and spaces are not syllables and leave them.
        if fixed_word.is_none() {
            self.fixed.retain(|f| !f.split_off);
        }
        let c = self.cursor;
        // docs/spec/keys-and-composition.md §6.4: a frozen word the insertion cuts is kept per syllable (shifted below like the rest).
        let pieces = self.split_frozen(|f| f.start < c && c < f.end);
        self.fixed.retain_mut(|f| {
            if f.end <= c {
                true
            } else if f.start >= c {
                f.start += 1;
                f.end += 1;
                f.key = None; // the user changed the text before it: record under the key at the commit (docs/spec/learning.md §4.3)
                true
            } else {
                false
            }
        });
        let excluded: Vec<usize> = pieces.iter().map(|&s| if s >= c { s + 1 } else { s }).collect();
        self.slips_held &= !self.syls.is_empty(); // Backspace may have emptied the last composition
        self.syls.insert(c, reading);
        self.as_typed.iter_mut().filter(|t| t.0 >= c).for_each(|t| t.0 += 1);
        if let Some(word) = fixed_word {
            self.fixed.push(Fixed { start: c, end: c + 1, word, pre: None, key: None, pick_keys: Vec::new(), zh, frozen: false, split_off: false, displaced_new: Vec::new(), mixed: MixedMark::default(), own: None, whole: None, from_half_punct, from_digit_run, piece: None, shown_lp: None, en_verbatim: false });
            self.fixed.sort_by_key(|f| f.start);
        }
        self.cursor += 1;
        self.release_frozen(c, &excluded)?;
        if self.syls.len() >= MAX_SYLLABLES && !more {
            let commit = self.take_commit();
            return Ok(self.view(true, commit));
        }
        self.handled()
    }

    /// docs/spec/keys-and-composition.md §6.4: after a syllable was inserted at `c`, decode (and set `display`/`path`). A
    /// frozen neighbour (left one ending at `c`, right one starting at `c + 1`; not punctuation, not a piece split off
    /// by this insertion, whose post-shift start is in `excluded`) stays fixed unless a word of the decode without it
    /// covers all its syllables plus the new one. docs/spec/keys-and-composition.md §6.4: a released neighbour and the new syllable stay free (a later
    /// syllable can still rewrite them).
    fn release_frozen(&mut self, c: usize, excluded: &[usize]) -> Result<(), EngineError> {
        let is_cand = |s: &Self, f: &Fixed| {
            f.frozen && !s.is_punct(f.start) && !s.is_punct(c) && !excluded.contains(&f.start) && (f.end == c || f.start == c + 1)
        };
        let (cands, rest): (Vec<Fixed>, Vec<Fixed>) = std::mem::take(&mut self.fixed).into_iter().partition(|f| is_cand(self, f));
        self.fixed = rest;
        self.refresh()?; // tentative decode (the only one when there is no candidate)
        let (mut released, mut kept): (Vec<Fixed>, Vec<Fixed>) = cands.into_iter().partition(|f| self.merged(f, c));
        // At most two candidates, so at most two more decodes: put back what does not merge, then recheck (7.4).
        for _ in 0..2 {
            if kept.is_empty() {
                break;
            }
            self.fixed.append(&mut kept);
            self.fixed.sort_by_key(|f| f.start);
            self.refresh()?;
            let (still, lost): (Vec<Fixed>, Vec<Fixed>) = released.into_iter().partition(|f| self.merged(f, c));
            released = still;
            kept = lost;
        }
        Ok(())
    }

    /// docs/spec/keys-and-composition.md §6.4: a word of the current path covers all of `f`'s syllables plus the new one at `c`.
    fn merged(&self, f: &Fixed, c: usize) -> bool {
        let (from, to) = if f.end == c { (f.start, c + 1) } else { (c, f.end) };
        let mut pos = 0;
        self.path.iter().any(|w| {
            let (a, b) = (pos, pos + w.syllables);
            pos = b;
            a <= from && to <= b
        })
    }

    /// docs/spec/keys-and-composition.md §6.4 and §6.5: replace each frozen word `cut` selects by its syllables as single-character frozen words, in
    /// place (before the edit's shift), where the word has one character per syllable and the syllable has that character
    /// as an entry; the rest is left to the decoder. Returns the pieces' starts.
    fn split_frozen(&mut self, cut: impl Fn(&Fixed) -> bool) -> Vec<usize> {
        let mut starts = Vec::new();
        for f in std::mem::take(&mut self.fixed) {
            if !(f.frozen && cut(&f)) {
                self.fixed.push(f);
                continue;
            }
            for p in self.pieces(f.start, f.end, &f.word) {
                starts.push(p.start);
                self.fixed.push(p);
            }
        }
        self.fixed.sort_by_key(|f| f.start);
        starts
    }

    /// The single-character frozen words of `word` over `[start, end)` (one character per syllable, and the character an
    /// entry for its syllable); the rest of the word is left to the decoder.
    fn pieces(&self, start: usize, end: usize, word: &str) -> Vec<Fixed> {
        let Some(st) = &self.lm else { return Vec::new() };
        if word.chars().count() != end - start {
            return Vec::new();
        }
        (start..end)
            .zip(word.chars())
            .filter(|&(i, ch)| st.capped.best_lp_delta(&self.syls[i..=i], &ch.to_string()).is_some())
            .map(|(i, ch)| Fixed::frozen(i, i + 1, ch.to_string()))
            .collect()
    }

    fn delete_previous_word(&mut self) -> Result<Output, EngineError> {
        self.cands = None;
        self.clear_pred();
        self.up_run = None;
        if !self.run.is_empty() {
            truncate_previous_ascii_word(&mut self.run);
            self.trim_run_lower();
            self.run_ascii &= !self.run.is_empty();
            self.run_rev &= !self.run.is_empty();
            self.revert_point = None;
            self.run_closed()?;
            self.pred_dirty = !self.run.is_empty();
        } else if let Some(mut run) = self.drun.take() {
            self.clear_pend();
            self.d_shown = 0;
            if run.m < run.buf.len() {
                // Drop the unfinished Zhuyin tail and keep any digits visible before it.
                run.buf.truncate(run.m);
                if !run.buf.is_empty() || !run.emitted.is_empty() {
                    self.d_shown = run.emitted.len() + run.m;
                    self.drun = Some(run);
                    self.pred_dirty = true;
                }
            } else if !run.emitted.is_empty() {
                let end = self.cursor;
                // A long digit run may have already sent its oldest tokens to the App.
                self.cursor = end.saturating_sub(run.emitted.len());
                if self.cursor < end {
                    self.remove_syllables(self.cursor, end)?;
                }
            }
        } else if let Some(previous) = self.pend_prev.pop() {
            // Abbreviation mode can have several unfinished units. Keep all but the last one.
            self.pend = previous;
            self.pend_tone = None;
            self.pred_dirty = true; // Multiple remaining units can only be converted through the row.
        } else if !self.pending().is_empty() {
            self.clear_pend();
        } else if self.cursor > 0 {
            let end = self.cursor;
            let start = self.syls[..end].iter().rposition(|reading| !is_space_unit(reading)).map_or(0, |target| {
                self.decoded_span_at(target).map_or(target, |(start, _)| start)
            });
            self.cursor = start;
            self.remove_syllables(start, end)?;
        }
        self.handled()
    }

    fn remove_syllable(&mut self, i: usize) -> Result<(), EngineError> {
        self.remove_syllables(i, i + 1)
    }

    fn remove_syllables(&mut self, start: usize, end: usize) -> Result<(), EngineError> {
        // §6.5: freeze the surviving pieces of a split word, and discard the pending learn for the original word.
        let mut survivors = Vec::new();
        if self.path.iter().map(|p| p.syllables).sum::<usize>() == self.syls.len() {
            let mut p = 0;
            for w in &self.path {
                let q = p + w.syllables;
                if p < end && start < q && (p < start || end < q) {
                    survivors.extend(self.pieces(p, q, &w.word).into_iter().filter(|f| f.start < start || f.start >= end));
                }
                p = q;
            }
        }
        self.syls.drain(start..end);
        self.cut_as_typed(start, end);
        let removed = end - start;
        self.fixed.retain_mut(|f| {
            if f.end <= start {
                true
            } else if f.start >= end {
                f.start -= removed;
                f.end -= removed;
                f.key = None; // the user changed the text before it (docs/spec/learning.md §4.3)
                true
            } else {
                false
            }
        });
        for mut piece in survivors {
            piece.split_off = true;
            if piece.start >= end {
                piece.start -= removed;
                piece.end -= removed;
            }
            self.fixed.push(piece);
        }
        self.fixed.sort_by_key(|f| f.start);
        self.refresh()
    }

    /// docs/spec/english-mixed.md §5.4: whether unit `i` is an English token or a space unit, the two a Space after it types a space for.
    /// docs/spec/english-mixed.md §7.4 adds the digit-string token (and a space unit), when the digit feature is on.
    fn breaks_with_space(&self, i: usize) -> bool {
        (self.shadow_on() && english_or_space(&self.syls[i])) || (self.digits_active() && (digit_of(&self.syls[i]).is_some() || is_space_unit(&self.syls[i])))
    }

    /// Shift-toggle: whether unit `i` is one a Space types a space after in the ASCII state: an English token, a space unit, a digit
    /// token, or a half-width ASCII mark that branch made (not the full-width marks of the Shift keys).
    fn is_ascii_token(&self, i: usize) -> bool {
        let r = &self.syls[i];
        english_or_space(r) || digit_of(r).is_some() || r.strip_prefix(PUNCT_PREFIX).is_some_and(|t| t.len() == 1 && t.as_bytes()[0].is_ascii_graphic())
    }

    fn is_punct(&self, i: usize) -> bool {
        self.syls[i].starts_with(PUNCT_PREFIX)
    }

    /// Collects deduplicated punctuation candidates for `typed` across `half_punct_full`, `CHEWING_DOWN_ROWS`, custom/`DEFAULT_PUNCT`, and scheme-1 `MS_DEFAULT_PUNCT` (`docs/spec/keys-and-composition.md` §8.3).
    /// `strict_single_char` is `true` for the Flypy/Pinyin punctuation popup (so multi-char marks like `……` skip single-char table lookups)
    /// and `false` for existing Zhuyin Down-key lookup on multi-char units (preserving first-char lookup while still skipping multi-char `half_full` bases).
    fn punct_candidates_for(&self, typed: &str, from_half_punct: bool, ms: bool, strict_single_char: bool) -> Vec<String> {
        let single_char = |s: &str| -> Option<char> {
            let mut it = s.chars();
            match (it.next(), it.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };
        let half_full = if from_half_punct && !ms {
            single_char(typed).and_then(|c| self.half_punct_full_with(c, ms))
        } else {
            None
        };
        let alts_key = match half_full {
            Some((f, _)) => single_char(f),
            None if strict_single_char => single_char(typed),
            None => typed.chars().next(),
        };
        let alts = alts_key
            .and_then(|c| {
                if ms && c.is_ascii() {
                    return None;
                }
                // Key scheme 2 with layout 2: libchewing's list for the mark (docs/spec/keys-and-composition.md §8.3), unless a table was installed with `set_punctuation`;
                // a mark it has no row for takes the usual table below.
                (!ms && self.chewing_layout() && !self.punct_custom)
                    .then(|| chewing_down_row(c))
                    .flatten()
                    .or_else(|| self.punct.get(&c).cloned())
                    .or_else(|| (ms && !self.punct_custom).then(|| ms_default_punct_for(c)).flatten())
            })
            .unwrap_or_default();
        let full_items: Vec<String> = half_full
            .into_iter()
            .flat_map(|(f, sec)| std::iter::once(f.to_string()).chain(sec.map(str::to_string)))
            .collect();
        let mut listed = HashSet::new();
        let mut out = Vec::new();
        for w in std::iter::once(typed.to_string()).chain(full_items).chain(alts) {
            if listed.insert(w.clone()) {
                out.push(w);
            }
        }
        out
    }

    /// docs/spec/keys-and-composition.md §6.1 candidate range: readings ending at the cursor (or starting at 0 when the cursor is 0)
    /// when `anchor_start` is `None`, or starting at `start` rightward when `anchor_start` is `Some(start)` (`key_scheme == 1`).
    /// Punctuation bounds the run; an empty run lists nothing, so space and down are ignored.
    ///
    /// docs/spec/prediction.md §5: `rows` is the prediction row shown before this key; the lexicon window lists its items first.
    fn open_candidates_with_anchor(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {
        let a = self.cursor;
        let avail = self.avail_for(anchor_start);
        let mut list = Vec::new();
        // docs/spec/keys-and-composition.md §8.3: right after punctuation (or punctuation first at cursor 0), list the typed mark,
        // then its alternatives.
        let touching = anchor_start.unwrap_or_else(|| if a == 0 { 0 } else { a - 1 });
        if avail == 0 && touching < self.syls.len() && self.is_punct(touching) {
            if is_space_unit(&self.syls[touching]) {
                return; // docs/spec/english-mixed.md §5.4: a space unit has no list
            }
            if let Some(word) = english_of(&self.syls[touching]) {
                // docs/spec/english-mixed.md §5.2: right after an English token, its writings starting from the text it has now;
                // the punctuation table is not asked. A token a revert made adds the Chinese item of the syllable it remembers.
                let f = self.fixed.iter().find(|f| f.start == touching);
                let mut list: Vec<(String, usize)> = Self::english_writings(f.map_or(word, |f| f.word.as_str())).into_iter().map(|w| (w, 1)).collect();
                let zh = f.and_then(|f| f.zh.clone());
                let zh = zh.and_then(|syl| self.lex.entries(std::slice::from_ref(&syl)).first().map(|(w, _)| (w.to_string(), syl)));
                let mut c = Cands::new(Vec::new(), self.cand_vertical, self.key_scheme == 1, self.vertical_expand);
                if touching > 0 && touching + 1 == self.cursor && self.cursor == self.syls.len() {
                    if let Some((0, keys)) = self.ls_now.take() {
                        c.combined = Some((keys, self.cursor));
                        list.extend(c.combined.clone());
                    }
                }
                if let Some((word, syl)) = zh {
                    list.push((word, 1));
                    c.zh = Some(syl);
                }
                c.list = list;
                c.anchor_start = anchor_start;
                self.cands = Some(c);
                return;
            }
            if let Some(d) = digit_of(&self.syls[touching]) {
                // docs/spec/english-mixed.md §7.4 (Down): the row of the digit context first, then the digit and its full-width form, then (docs/spec/english-mixed.md §7.7)
                // the syllable the last digit tokens could have been. The punctuation table is not asked.
                let mut list: Vec<(String, usize)> = rows.iter().map(|p| (p.word.clone(), p.reading.len())).collect();
                list.push((d.to_string(), 1));
                list.push((digit_layer::full_width(d).to_string(), 1));
                let mut c = Cands::new(Vec::new(), self.cand_vertical, self.key_scheme == 1, self.vertical_expand);
                if anchor_start.is_none() || self.cursor == self.syls.len() {
                    if let Some((n, syl, word)) = self.digit_syllable_alt(touching + 1) {
                        list.push((word, 1));
                        c.dalt = Some(DigitAlt::Syllable { n, syl });
                    }
                }
                c.list = list;
                c.rows = rows;
                c.anchor_start = anchor_start;
                self.cands = Some(c);
                return;
            }
            let typed = &self.syls[touching][PUNCT_PREFIX.len()..];
            let ms = self.key_scheme == 1;
            let from_half_punct = !ms
                && self.fixed.iter().any(|f| f.start == touching && f.end == touching + 1 && f.from_half_punct);
            for w in self.punct_candidates_for(typed, from_half_punct, ms, false) {
                list.push((w, 1));
            }
            let mut c = Cands::new(list, self.cand_vertical, ms, self.vertical_expand);
            c.anchor_start = anchor_start;
            self.cands = Some(c);
            return;
        }
        let mut rows = rows;
        rows.retain(|p| p.start < self.cursor);
        self.open_with_rows_for(rows, anchor_start, max_l_cap);
    }

    fn ms_down_anchor(&self) -> Option<usize> {
        if self.syls.is_empty() {
            None
        } else if self.cursor < self.syls.len() {
            Some(self.cursor)
        } else {
            Some(self.syls.len() - 1)
        }
    }

    /// The length of the run of syllables that touches the cursor and holds no punctuation (docs/spec/keys-and-composition.md §6.1).
    fn avail(&self) -> usize {
        if self.cursor == 0 {
            (0..self.syls.len()).take_while(|&i| !self.is_punct(i)).count()
        } else {
            (0..self.cursor).rev().take_while(|&i| !self.is_punct(i)).count()
        }
    }

    fn avail_for(&self, anchor_start: Option<usize>) -> usize {
        match anchor_start {
            None => self.avail(),
            Some(start) => (start..self.syls.len()).take_while(|&i| !self.is_punct(i)).count(),
        }
    }

    fn cand_span(&self, anchor_start: Option<usize>, l: usize) -> (usize, usize) {
        match anchor_start {
            Some(s) => (s, s.saturating_add(l).min(self.syls.len())),
            None => {
                if self.cursor == 0 {
                    (0, l.min(self.syls.len()))
                } else {
                    (self.cursor.saturating_sub(l), self.cursor)
                }
            }
        }
    }

    /// docs/spec/prediction.md §5: the window's list: the row's items in their order (with the user's words put among them), then (without an
    /// unfinished syllable, which has no lexicon candidates) the lexicon's entries for the syllables before the cursor, longest
    /// first, minus the words already listed.
    fn window_list_for(&self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) -> (Vec<(String, usize)>, HashMap<usize, Vec<String>>, Vec<Pred>, Option<(String, usize)>) {
        // docs/spec/english-mixed.md §5.7: the mixed word is the first item of the list; the window then carries no row items (they are
        // told apart by being the first `rows.len()` entries), and no lexicon word has its text.
        let mixed = self.mixed_item();
        // docs/spec/english-mixed.md §4.3: the English word a split took apart follows it (or is first), told apart like the mixed word.
        let whole = self.whole_item();
        let mut rows = if mixed.is_some() || whole.is_some() { Vec::new() } else { rows };
        let unfinished = self.pend.iter().any(Option::is_some);
        let max_cap = max_l_cap.unwrap_or(usize::MAX).min(self.avail_for(anchor_start));
        if !unfinished && anchor_start.is_none() {
            self.user_words_into_row(&mut rows, max_cap);
        }
        let mut seen: HashSet<String> = rows.iter().map(|p| p.word.clone()).collect();
        let mut list: Vec<(String, usize)> = rows.iter().map(|p| (p.word.clone(), p.reading.len())).collect();
        list.extend(mixed.clone());
        list.extend(whole);
        if unfinished {
            self.variant_move_for(&mut list, &mut rows, anchor_start);
            return (list, HashMap::new(), rows, None);
        }
        let learner = self.read_learner();
        let today = if learner.is_some_and(Learner::has_new_words) { self.today() } else { 0 };
        let user = self.read_user().map(|u| u.words);
        for l in (1..=self.max_window_len().min(max_cap)).rev() {
            let (from, to) = self.cand_span(anchor_start, l);
            let key = &self.syls[from..to];
            // The words the user added come first among the same length, the newest one at the top.
            for w in user.into_iter().flat_map(|u| u.words(key)) {
                if seen.insert(w.to_string()) {
                    list.push((w.to_string(), l));
                }
            }
            let lexicon = self.lex.entries_with(key, self.colloq_on());
            // docs/spec/learning.md §8.4: new words first among the same length, so ⌘⌫ reaches them (any weight: a record
            // under ACTIVE is still on disk); one the lexicon has is listed where the lexicon puts it.
            let new = if (NEWWORD_MIN..=NEWWORD_MAX).contains(&l) {
                learner.map_or_else(Vec::new, |lr| lr.new_words_all(key, today))
            } else {
                Vec::new()
            };
            for w in new {
                if !lexicon.iter().any(|(x, _)| *x == w) && seen.insert(w.to_string()) {
                    list.push((w.to_string(), l));
                }
            }
            for (w, _) in lexicon {
                if seen.insert(w.to_string()) {
                    list.push((w.to_string(), l));
                }
            }
        }
        self.variant_move_for(&mut list, &mut rows, anchor_start);
        // Fuzzy input (docs/spec/decoder.md §6.2): after every exact word, the words found through one tolerant
        // syllable, longer readings first, each reading's by score. Nothing is added with the flags 0 and only known syllables.
        // Third-tone sandhi (docs/spec/decoder.md §6.6): the sandhi words of the same span after them, from the composition's position table.
        let mut alt = HashMap::new();
        let t3 = self.t3();
        for l in (1..=self.lex.max_len.min(max_cap)).rev() {
            let (from, to) = self.cand_span(anchor_start, l);
            let key = &self.syls[from..to];
            for (w, reading) in self.lex.tolerant_words(key, self.effective_fuzzy(), &t3[from..to]) {
                if seen.insert(w.to_string()) {
                    alt.insert(list.len(), reading);
                    list.push((w.to_string(), l));
                }
            }
        }
        (list, alt, rows, mixed)
    }

    /// docs/spec/english-mixed.md §5.7: with the cursor at the end and no unfinished syllable, an English token and then the syllables
    /// up to the cursor that the table has as one word: that word and its length (the token and the syllables). Only the readings as
    /// typed are looked up.
    fn mixed_item(&self) -> Option<(String, usize)> {
        let (a, k) = (self.cursor, self.avail());
        if a != self.syls.len() || k == 0 || a <= k || self.pend.iter().any(Option::is_some) {
            return None;
        }
        let english = english_of(&self.syls[a - k - 1])?;
        self.mixed.as_ref()?.get(english, &self.syls[a - k..a]).map(|w| (w.to_string(), k + 1))
    }

    /// docs/spec/english-mixed.md §4.3: with the cursor at the end and nothing unfinished, right behind the token and the one syllable a split at the
    /// closing key made of an English word: that word in its writing, and its length (the token and the syllable).
    fn whole_item(&self) -> Option<(String, usize)> {
        let a = self.cursor;
        if a != self.syls.len() || a < 2 || self.pend.iter().any(Option::is_some) {
            return None;
        }
        let (keys, syl) = self.fixed.iter().find(|f| f.start == a - 2 && f.end == a - 1)?.whole.as_ref()?;
        (self.syls[a - 1] == *syl).then(|| (self.effective_english_writing(keys), 2))
    }

    /// Variant order (docs/spec/decoder.md §2.3): under one reading, a less-typed spelling that the window lists before its
    /// more-typed one moves to just behind it, so the prediction row's order cannot put it first. `list[..rows.len()]` stays the row: two row
    /// items reorder in `rows` the same way; a row item over exactly the typed syllables (`choose` takes it as the lexicon's candidate) leaves
    /// `rows` for the move; any other row item stays where it is. A less-typed spelling the user taught (a row item with a learned weight,
    /// the one place learning orders the window) stays where it is too: the table never overrides learning (docs/spec/decoder.md §2.3).
    /// Runs on the exact items only (the fuzzy ones are added after it).
    fn variant_move_for(&self, list: &mut Vec<(String, usize)>, rows: &mut Vec<Pred>, anchor_start: Option<usize>) {
        let a = self.cursor;
        for v in self.lex.variant_rows() {
            let reading_at = |i: usize, list: &[(String, usize)], rows: &[Pred]| -> Option<Vec<String>> {
                match rows.get(i) {
                    Some(p) => Some(p.reading.clone()),
                    None => {
                        let l = list[i].1;
                        let (from, to) = self.cand_span(anchor_start, l);
                        (to - from == l).then(|| self.syls[from..to].to_vec())
                    }
                }
            };
            let find = |w: &str, list: &[(String, usize)], rows: &[Pred]| (0..list.len()).find(|&i| list[i].0 == w && reading_at(i, list, rows).is_some_and(|r| r == v.reading));
            let (Some(il), Some(im)) = (find(&v.less, list, rows), find(&v.more, list, rows)) else { continue };
            if il < im && !rows.get(il).is_some_and(|p| p.weight > 0.0) && !self.is_user_word(&v.reading, &v.less) {
                if il < rows.len() {
                    if im < rows.len() {
                        let p = rows.remove(il);
                        rows.insert(im, p);
                    } else if rows[il].reading[..] == self.syls[rows[il].start..a] {
                        rows.remove(il);
                    } else {
                        continue;
                    }
                }
                let item = list.remove(il);
                list.insert(im, item);
            }
        }
    }

    /// docs/spec/prediction.md §5: a window that carries row items closes (as Esc) when the row's inputs change under it
    /// (prediction off, another profile); its items' keys and filter were made for the old decoding.
    fn close_row_window(&mut self) {
        if self.cands.as_ref().is_some_and(|c| !c.rows.is_empty()) {
            self.cands = None;
        }
    }

    /// Close an open candidate window carrying English-run row items when English mixing turns off or abbreviation turns on.
    fn close_english_row_window(&mut self) {
        if self.cands.as_ref().is_some_and(|c| c.rows.iter().any(|p| p.key == EN_WORD_KEY || p.key.starts_with(EN_PREFIX))) {
            self.cands = None;
        }
    }

    /// CORE-ISSUE445: assemble `[rows..., deduped english_writings..., zh?]` for the English token at `touching`.
    fn english_run_cand_list(&self, touching: usize, rows: &[Pred]) -> Option<(Vec<(String, usize)>, Option<String>)> {
        let raw_word = self.syls.get(touching).and_then(|s| english_of(s))?;
        let f = self.fixed.iter().find(|f| f.start == touching);
        let mut list: Vec<(String, usize)> = rows.iter().map(|p| (p.word.clone(), 1)).collect();
        for w in Self::english_writings(f.map_or(raw_word, |f| f.word.as_str())) {
            if !list.iter().any(|(existing, _)| *existing == w) {
                list.push((w, 1));
            }
        }
        let zh = f
            .and_then(|f| f.zh.clone())
            .and_then(|syl| self.lex.entries(std::slice::from_ref(&syl)).first().map(|(w, _)| (w.to_string(), syl)));
        let zh_syl = if let Some((word, syl)) = zh {
            list.push((word, 1));
            Some(syl)
        } else {
            None
        };
        Some((list, zh_syl))
    }

    fn open_english_run_candidates(&mut self, touching: usize, rows: Vec<Pred>) {
        let Some((list, zh)) = self.english_run_cand_list(touching, &rows) else { return };
        let mut c = Cands::new(list, self.cand_vertical, self.key_scheme == 1, self.vertical_expand);
        c.rows = rows;
        c.zh = zh;
        self.cands = Some(c);
    }

    /// Opens the window on `window_list_for`; an empty list opens nothing (and the row is gone, as before the prediction row).
    fn open_with_rows(&mut self, rows: Vec<Pred>) {
        self.open_with_rows_for(rows, None, None);
    }

    fn open_with_rows_for(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {
        let (mut list, alt, rows, mixed) = self.window_list_for(rows, anchor_start, max_l_cap);
        let at_end = anchor_start.is_none() || self.cursor == self.syls.len();
        // docs/spec/english-mixed.md §7.7: right after a syllable the digit keys closed, its digits are the last item.
        let digits = self.ld_now.take().filter(|_| at_end && !list.is_empty());
        if let Some(keys) = &digits {
            list.push((keys.clone(), 1));
        }
        // docs/spec/english-mixed.md §6: right after the syllable made from a short word's keys, that word's lower and upper case close the
        // list. Only the one syllable at position `i`, whatever range the window lists.
        let short = self.ls_now.take().filter(|(i, _)| at_end && self.cursor == i + 1 && !list.is_empty() && digits.is_none());
        if let Some((_, word)) = &short {
            list.push((word.to_ascii_lowercase(), 1));
            list.push((word.to_ascii_uppercase(), 1));
        }
        if !list.is_empty() {
            let mut c = Cands::new(list, self.cand_vertical, self.key_scheme == 1, self.vertical_expand);
            c.alt = alt;
            c.rows = rows;
            c.combined = mixed;
            c.dalt = digits.map(DigitAlt::Digits);
            c.short = short;
            c.anchor_start = anchor_start;
            self.cands = Some(c);
        }
    }

    /// Key scheme 1, rule 15d (docs/spec/keys-and-composition.md §4.1.1): in the window just opened, the first lexicon item whose text is what the composition shows
    /// over its span moves to the front of the lexicon items, the others keep their order, and it is selected. The prediction row's items (none on Windows,
    /// which turns the row off) stay first, and the items tied to the end of the list (a short word's two cases, a digit alternative) and to their positions
    /// (fuzzy readings) keep working: `alt` is renumbered and the tail is never moved.
    fn shown_first(&mut self) {
        let Some(c) = self.cands.as_ref() else { return };
        let tail = if c.short.is_some() { 2 } else { usize::from(c.dalt.is_some()) };
        let whole_idx = c.rows.len() + usize::from(c.combined.is_some() && c.combined.as_ref() == c.list.first());
        let has_whole = self.whole_item().is_some_and(|w| c.list.get(whole_idx) == Some(&w));
        // The mixed word (docs/spec/english-mixed.md §5.7) and split-whole English word (§4.3) stay first: the shown word goes right after them.
        let lo = whole_idx + usize::from(has_whole);
        let hi = c.list.len().saturating_sub(tail);
        let found = (lo..hi).find(|&i| {
            let (w, l) = &c.list[i];
            let (s, e) = self.cand_span(c.anchor_start, *l);
            e <= self.syls.len() && s < e && self.span_text(s, e) == *w
        });
        let Some(j) = found else { return };
        let Some(c) = self.cands.as_mut() else { return };
        let item = c.list.remove(j);
        c.list.insert(lo, item);
        c.alt = std::mem::take(&mut c.alt).into_iter().map(|(k, r)| (if k == j { lo } else if (lo..j).contains(&k) { k + 1 } else { k }, r)).collect();
        c.sel = lo;
        c.first = lo / PAGE_SIZE * PAGE_SIZE;
    }

    /// Key scheme 1, rule 16u (docs/spec/keys-and-composition.md §4.1.1): Up in a composition (no unfinished syllable, no window). The first press of a run takes
    /// the character shown before the cursor and the single characters of that syllable (§6.1, lexicon order) and puts the shown one first; the presses
    /// then choose the third item and the second (as choosing a one-syllable word, `choose`: the rest of the composition freezes, and a re-pick of the
    /// span keeps the first pick's `pre`, so the commit teaches the last character only), and the press after them opens the window with the shown item first
    /// (rule 15d). A list of two skips the third item, a list of one opens the window at once. Rule 16 (nothing changes) when the cursor is at 0, the
    /// syllable before it is punctuation, a space, an English or digit token, its list is empty or the shown character is not in it.
    fn up_swap(&mut self, old: Vec<Pred>) -> Result<Output, EngineError> {
        let a = self.cursor;
        let shown_now = if a > 0 { self.span_text(a - 1, a) } else { String::new() };
        let run = self.up_run.take().filter(|r| r.syls == self.syls && r.cursor == a && r.shown == shown_now);
        let mut run = match run {
            Some(r) => r,
            None => {
                if a == 0 || self.is_punct(a - 1) {
                    self.nothing(old);
                    return self.handled();
                }
                let mut singles: Vec<String> = Vec::new();
                for (w, _) in self.lex.entries(&self.syls[a - 1..a]) {
                    if !singles.iter().any(|x| x == w) {
                        singles.push(w.to_string());
                    }
                }
                if !singles.contains(&shown_now) {
                    self.nothing(old);
                    return self.handled();
                }
                let mut base = vec![shown_now.clone()];
                base.extend(singles.into_iter().filter(|w| *w != shown_now));
                let steps = [2, 1].into_iter().filter(|&i| i < base.len()).collect();
                UpRun { syls: self.syls.clone(), cursor: a, base, steps, shown: shown_now }
            }
        };
        if run.steps.is_empty() {
            self.open_candidates_with_anchor(Vec::new(), Some(a - 1), Some(1));
            self.shown_first();
            return self.handled();
        }
        let i = run.steps.remove(0);
        self.cands = Some(Cands::new(vec![(run.base[i].clone(), 1)], self.cand_vertical, true, false));
        self.choose(0)?;
        run.syls.clone_from(&self.syls);
        run.cursor = self.cursor;
        run.shown = self.span_text(a - 1, a);
        self.up_run = Some(run);
        self.chosen()
    }

    /// docs/spec/learning.md §4.2: what to remember as the text before this pick, `None` for punctuation. Re-picking the
    /// exact span of an earlier pick keeps that pick's original text.
    fn pre_pick(&self, start: usize, end: usize) -> Option<String> {
        if self.is_punct(start) {
            return None;
        }
        if let Some(f) = self.fixed.iter().find(|f| f.start == start && f.end == end && f.pre.as_ref().is_some_and(|p| !p.is_empty())) {
            return f.pre.clone();
        }
        Some(self.span_text(start, end))
    }

    /// The text shown now over the syllables [start, end).
    fn span_text(&self, start: usize, end: usize) -> String {
        let off: usize = (0..start).map(|i| self.token_width(i)).sum();
        let len: usize = (start..end).map(|i| self.token_width(i)).sum();
        self.display.chars().skip(off).take(len).collect()
    }

    /// The sentence-start synthetic keys (`^>` + `syls[end]`, `^>$` at the end) the span [start, end) is shown under now, when
    /// the context key before it is `^`; empty for any other context. For a single character (`single`) also the mid and fine keys
    /// of docs/spec/learning.md §7.1, built from the syllables after it as the commit builds them (`mid_key`, `fine_key`: `$` when the composition ends there).
    fn pick_keys(&self, start: usize, end: usize, single: bool) -> Vec<String> {
        let off: usize = (0..start).map(|i| self.token_width(i)).sum();
        let before: String = self.display.chars().take(off).collect();
        let ctx = context_key(&format!("{}{before}", self.left));
        if ctx != crate::learn::SENTINEL {
            return Vec::new();
        }
        let syl = |i: usize| self.syls.get(i).map(String::as_str);
        let (a, b, c) = (syl(end), syl(end + 1), syl(end + 2));
        // docs/spec/learning.md §4.5: no key names a syllable only bit 5 accepted.
        let unk = self.bit5_unknown();
        let u = |i: usize| unk.get(i).copied().unwrap_or(false);
        if u(end) {
            return Vec::new();
        }
        let deeper = if single { vec![(!u(end + 1)).then(|| mid_key(a, b)).flatten(), (!u(end + 1) && !u(end + 2)).then(|| fine_key(a, b, c)).flatten()] } else { Vec::new() };
        std::iter::once(next_key(a)).chain(deeper.into_iter().flatten()).collect()
    }

    /// docs/spec/learning.md §9.1: drop the highlighted candidate's records for its reading (all keys), then re-decode.
    /// With a store the file is always fully rewritten (docs/spec/learning.md §10.3): a record pruned from memory on load can
    /// still be in the file, so "memory changed" says nothing about the file. `must_rewrite` is set
    /// first, so a panic or failure part way makes the next write a full rewrite too.
    fn forget_highlighted(&mut self) -> Result<(), EngineError> {
        let Some(c) = self.cands.as_ref() else { return Ok(()) };
        let Some((word, l)) = c.list.get(c.sel).cloned() else { return Ok(()) };
        if self.layout == Layout::Flypy {
            let Some(meta) = self.flypy.cand_meta.get(c.sel) else { return Ok(()) };
            if meta.is_whole_sentence || meta.is_single_key || meta.is_english || meta.reading.is_empty() {
                return Ok(());
            }
            let reading = meta.reading.clone();
            for item in &mut self.flypy.confirmed {
                if item.word == word && item.reading == reading {
                    item.displaced = None;
                    item.is_new = false;
                }
            }
            if reading.len() >= NEWWORD_MIN && self.flypy.confirmed.len() >= reading.len() {
                let rlen = reading.len();
                for win_start in 0..=self.flypy.confirmed.len() - rlen {
                    let matches = self.flypy.confirmed[win_start..win_start + rlen]
                        .iter()
                        .all(|item| item.reading.len() == 1)
                        && self.flypy.confirmed[win_start..win_start + rlen]
                            .iter()
                            .map(|item| item.reading[0].as_str())
                            .eq(reading.iter().map(String::as_str));
                    if matches {
                        for item in &mut self.flypy.confirmed[win_start..win_start + rlen] {
                            item.displaced = None;
                        }
                    }
                }
            }
            self.forget_entry(&reading, &word);
            self.refresh_flypy()?;
            return Ok(());
        }
        if c.short.is_some() && c.sel + 2 >= c.list.len() {
            return Ok(()); // a short word's English item (docs/spec/english-mixed.md §6) has nothing to forget
        }
        if c.sel < c.rows.len() {
            if c.rows[c.sel].key == EN_WORD_KEY {
                return Ok(()); // an English completion has no record: nothing to forget (docs/spec/prediction.md §3.5)
            }
            // docs/spec/prediction.md §5: a row item forgets as in the entered row (docs/spec/prediction.md §4.4): re-decode, recompute the row
            // (its keys and its "not the shown word" filter follow the new decoding), then the window stays open on the
            // rebuilt list, selected on the same word if it is still there.
            let reading = c.rows[c.sel].reading.clone();
            let is_en_mixed = c.rows[c.sel].key.starts_with(EN_PREFIX);
            self.note_forgot(&reading);
            self.forget_entry(&reading, &word);
            self.refresh()?;
            self.cap_freeze()?; // before the rows are built from the decode
            let Some(mut c) = self.cands.take() else { return Ok(()) };
            if is_en_mixed && self.cursor > 0 {
                if let Some(raw) = english_of(&self.syls[self.cursor - 1]).map(str::to_string) {
                    let touching = self.cursor - 1;
                    // Rows of the mixed-word table come only from a run of upper-case letters; its token can show one in lower case (docs/spec/english-mixed.md §4.8).
                    let new_rows = self.run_row_for(&raw.to_ascii_uppercase(), &raw, touching);
                    if let Some((list, zh)) = self.english_run_cand_list(touching, &new_rows) {
                        c.rows = new_rows;
                        c.list = list;
                        c.zh = zh;
                        c.sel = c.list.iter().position(|(w, _)| *w == word).unwrap_or(0);
                        self.cands = Some(c.reclamped());
                    }
                    return Ok(());
                }
            }
            // docs/spec/english-mixed.md §7.7: the items the window had behind the row that are not the lexicon's (the other reading of the digit keys,
            // and after digit tokens the digit and its full-width form) stay its last items; `dalt` still says what the last one is.
            let after_digit_token = self.avail() == 0 && self.cursor > 0 && digit_of(&self.syls[self.cursor - 1]).is_some();
            let kept: Vec<(String, usize)> = match &c.dalt {
                _ if after_digit_token => c.list[c.rows.len()..].to_vec(),
                _ if c.short.is_some() => c.list[c.list.len() - 2..].to_vec(),
                Some(_) => c.list[c.list.len() - 1..].to_vec(),
                None => Vec::new(),
            };
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("forget_window");
            self.recompute_pred();
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
            c.rows = std::mem::take(&mut self.pred);
            c.rows.retain(|p| p.word != word);
            if self.pend.iter().all(Option::is_none) && !after_digit_token {
                c.rows.retain(|p| p.start < self.cursor);
            }
            (c.list, c.alt, c.rows, c.combined) = self.window_list_for(std::mem::take(&mut c.rows), c.anchor_start, None);
            c.list.extend(kept);
            if c.list.is_empty() {
                return Ok(()); // closed, as by Esc
            }
            c.sel = c.list.iter().position(|(w, _)| *w == word).unwrap_or(0);
            self.cands = Some(c.reclamped());
            return Ok(());
        }
        if c.combined.as_ref() == Some(&(word.clone(), l)) || (l == 2 && self.whole_item() == Some((word.clone(), l))) {
            return Ok(());
        }
        let (start, end) = self.cand_span(c.anchor_start, l);
        if start >= end || self.is_punct(start) {
            return Ok(());
        }
        // A word found through a tolerant syllable is recorded under its lexicon reading (fuzzy input, docs/spec/decoder.md §6.2).
        let reading = c.alt.get(&c.sel).cloned().unwrap_or_else(|| self.syls[start..end].to_vec());
        // docs/spec/keys-and-composition.md §6.5: the frozen words over this span decode again only when the forgotten entry is in
        // effect here (exact or last-character level under this span's context; the global level adds nothing).
        let off: usize = (0..start).map(|i| self.token_width(i)).sum();
        let shown_before: String = self.display.chars().take(off).collect();
        let key = context_key(&format!("{}{shown_before}", self.left));
        // Under the sentence-start key the record also holds the syllable after the word, as in the decoder.
        let in_effect = self.learned_weight(&key, self.syls.get(end).map(String::as_str), &reading, &word, self.today()) > 0.0 || self.is_user_word(&reading, &word);
        self.forgot.push((start, end));
        self.forget_entry(&reading, &word);
        if in_effect {
            self.fixed.retain(|f| !(f.frozen && f.start < end && start < f.end));
        }
        self.refresh()?;
        // docs/spec/learning.md §8.6: a forgotten new word is no longer a candidate, so it leaves the open window (a lexicon
        // word stays: only its learned weight went). The window stays on the item that took its place.
        if self.in_lexicon(&reading, &word) {
            return Ok(());
        }
        let Some(mut c) = self.cands.take() else { return Ok(()) };
        // `alt` is keyed by list position: the items behind a removed one move up, and so do their readings.
        let mut alt = std::mem::take(&mut c.alt);
        let mut shifted = HashMap::new();
        let mut kept = 0;
        for (i, (w, n)) in std::mem::take(&mut c.list).into_iter().enumerate() {
            let reading = alt.remove(&i);
            if !(w == word && n == l) {
                shifted.extend(reading.map(|r| (kept, r)));
                c.list.push((w, n));
                kept += 1;
            }
        }
        c.alt = shifted;
        if c.list.is_empty() {
            return Ok(()); // closed, as by Esc
        }
        c.sel = c.sel.min(c.list.len() - 1);
        self.cands = Some(c.reclamped());
        Ok(())
    }

    /// docs/spec/keys-and-composition.md §5.3 step 3: every place `reading` stands in the composition, for the head freeze to leave alone this key.
    fn note_forgot(&mut self, reading: &[String]) {
        let n = reading.len();
        let spots: Vec<(usize, usize)> = (0..(self.syls.len() + 1).saturating_sub(n)).filter(|&p| self.syls[p..p + n] == *reading).map(|p| (p, p + n)).collect();
        self.forgot.extend(spots);
    }

    /// The records of (reading, word) go, then the file is rewritten. False when it is still in the file. `forget_entry` is what ⌘⌫ calls;
    /// it drops the pending learns first (`drop_learns_of`).
    fn forget_learned(&mut self, reading: &[String], word: &str) -> bool {
        if self.store.is_some() {
            self.must_rewrite = true;
            self.forgotten.push(Forgotten { reading: reading.to_vec(), word: word.to_string(), reach: Reach::Record, spared: Vec::new() });
        }
        self.learner.forget(reading, word);
        if std::mem::take(&mut self.forget_panic) {
            panic!("injected forget panic");
        }
        self.rewrite(true);
        self.store.is_none() || !self.write_failed
    }

    /// The pending learns of (reading, word) in `fixed` go.
    fn drop_learns_of(&mut self, reading: &[String], word: &str) {
        // A pending learn of the same word would teach it again at the next commit and append it
        // back (docs/spec/learning.md §9.1), as learning_clear's pending-learn drop prevents for clear.
        // docs/spec/learning.md §8.6: forgetting a new word also drops the pending re-pick of every fixed span overlapping any
        // place this reading occurs, or the re-picked character on screen would teach the word again at the Enter.
        let new = self.learner.new_word_day(reading, word).is_some() || !self.in_lexicon(reading, word);
        let syls = &self.syls;
        let n = reading.len();
        let spots: Vec<usize> = if new { (0..(syls.len() + 1).saturating_sub(n)).filter(|&p| syls[p..p + n] == *reading).collect() } else { Vec::new() };
        let mixed = self.mixed.as_deref();
        for f in self.fixed.iter_mut() {
            if (f.word == word && syls[f.start..f.end] == *reading) || spots.iter().any(|&p| f.start < p + n && p < f.end) {
                f.pre = None;
            }
            // docs/spec/learning.md §9.1: forgetting a mixed word also clears matching pending `^en:` learns in the same composition.
            if f.mixed.picked > 0
                && syls.get(f.end..f.end + f.mixed.picked) == Some(reading)
                && syls.get(f.start).and_then(|s| english_of(s)).and_then(|e| mixed?.get(e, reading)) == Some(word)
            {
                f.mixed.picked = 0;
            }
        }
    }

    /// docs/spec/keys-and-composition.md §6.3: from the path displayed before a pick over `[start, end)`, the words outside it (whole ones that the typed
    /// reading has, and the outside syllables of a word the range cuts, when that syllable has the shown character as a single-character
    /// entry) as frozen fixed words. Without a model there is no path and nothing freezes.
    fn freeze_outside(&self, start: usize, end: usize) -> Vec<Fixed> {
        let Some(st) = &self.lm else { return Vec::new() };
        if self.path.iter().map(|p| p.syllables).sum::<usize>() != self.syls.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut p = 0;
        for PathWord { word, syllables: len, .. } in &self.path {
            let q = p + len;
            if q <= start || p >= end {
                // A word the typed reading does not have (one read through a tolerant syllable: fuzzy input, docs/spec/decoder.md §6.2) cannot be
                // fixed: `refresh_lm` scores a fixed word under the reading it stands over. As `pieces` and `cap_refreeze` do, it is
                // left to the decoder. (A punctuation token, a learned new word and every lexicon word pass, as ever.)
                let held = || self.is_punct(p) || st.capped.best_lp_delta_with(&self.syls[p..q], word, self.tone3).is_some() || (self.learning_read && self.learner.new_word_day(&self.syls[p..q], word).is_some()) || self.is_user_word(&self.syls[p..q], word);
                if !self.fixed.iter().any(|f| f.start == p && f.end == q) && held() {
                    out.push(Fixed::frozen(p, q, word.clone()));
                }
            } else if word.chars().count() == *len {
                // A word with another character count than syllables has no per-syllable characters: left to the decoder.
                for (i, ch) in (p..q).zip(word.chars()).filter(|(i, _)| !(start..end).contains(i)) {
                    let ch = ch.to_string();
                    if st.capped.best_lp_delta(&self.syls[i..=i], &ch).is_some() {
                        out.push(Fixed::frozen(i, i + 1, ch));
                    }
                }
            }
            p = q;
        }
        out
    }

    /// Fix candidate `idx` over its range, close candidates, recompute.
    fn choose(&mut self, idx: usize) -> Result<(), EngineError> {
        let Some(mut c) = self.cands.take() else { return Ok(()) };
        if c.sym != 0 {
            return self.choose_symbol(&c, idx);
        }
        // docs/spec/english-mixed.md §6: the last two items swap the one syllable they are for for an English token, nothing else.
        if let Some((i, _)) = c.short.take().filter(|_| idx + 2 >= c.list.len()) {
            let word = c.list[idx].0.clone();
            let typed = self.as_typed.iter().find(|t| t.0 == i).map_or_else(|| self.syls[i].clone(), |t| t.1.clone());
            self.cursor = i;
            self.remove_syllable(i)?;
            let commit = self.put_english(format!("{PUNCT_PREFIX}{word}"), word, None, true)?;
            if commit.is_empty() {
                self.as_typed.push((i, typed));
            } else {
                self.commit_out = Some(commit);
            }
            return Ok(());
        }
        if let Some(alt) = c.dalt.take().filter(|_| idx + 1 == c.list.len() && idx >= c.rows.len()) {
            let word = c.list[idx].0.clone();
            let commit = self.choose_digit_alt(alt, word)?;
            if !commit.is_empty() {
                self.commit_out = Some(commit);
            }
            return Ok(());
        }
        // docs/spec/prediction.md §5: a row item over exactly the typed syllables before the cursor is
        // the lexicon's candidate for that span and falls through to the re-pick below (`list[idx]` is the same word and
        // length); one whose reading is longer or differs (it completes an unfinished unit or an abbreviation, or runs past the
        // typed syllables) is chosen from the row, and the commit of a unit that reaches `MAX_SYLLABLES` waits in `commit_out` for `chosen`, as an English
        // item's does.
        if c.rows.get(idx).is_some_and(|p| p.reading[..] != self.syls[p.start..self.cursor]) {
            let o = self.apply_pred(c.rows.swap_remove(idx), false)?;
            if !o.commit.is_empty() {
                self.commit_out = Some(o.commit);
            }
            return Ok(());
        }
        let Some((word, l)) = c.list.get(idx).cloned() else { return Ok(()) };
        // docs/spec/english-mixed.md §5.7: the mixed word takes the place of the English token and its syllables as one token of the
        // punctuation kind (reading `PUNCT_PREFIX` + the writing, fixed to the writing): not a re-pick, nothing is learned.
        // docs/spec/english-mixed.md §4.3: the English word the split took apart goes back in as one English token; the table leaves it alone.
        if idx >= c.rows.len() && l == 2 && c.combined.as_ref() != Some(&(word.clone(), l)) && self.whole_item() == Some((word.clone(), l)) {
            let start = self.cursor - l;
            let keys = self.fixed.iter().find(|f| f.start == start).and_then(|f| f.whole.clone()).map_or(word.clone(), |w| w.0);
            for i in (start..self.cursor).rev() {
                self.remove_syllable(i)?;
            }
            self.cursor = start;
            let commit = self.put_english(format!("{PUNCT_PREFIX}{keys}"), word, None, false)?;
            if self.cursor > 0 {
                if let Some(f) = self.fixed.iter_mut().find(|f| f.end == self.cursor && f.start + 1 == self.cursor) {
                    f.mixed.dead = true;
                }
            }
            if !commit.is_empty() {
                self.commit_out = Some(commit);
            }
            return Ok(());
        }
        if idx >= c.rows.len() && c.combined.as_ref() == Some(&(word.clone(), l)) && l <= self.cursor {
            let start = self.cursor - l;
            for i in (start..self.cursor).rev() {
                self.remove_syllable(i)?;
            }
            self.cursor = start;
            self.pred_dirty = true;
            let commit = self.insert_token(format!("{PUNCT_PREFIX}{word}"), Some(word), None)?.commit;
            if !commit.is_empty() {
                self.commit_out = Some(commit);
            }
            return Ok(());
        }
        let (start, end) = self.cand_span(c.anchor_start, l);
        if start >= end {
            return Ok(());
        }
        // New words of the path as shown, under the readings of their records: read before the span is rewritten below (docs/spec/learning.md §8.5, bookkeeping).
        let path_new = if self.learning { self.path_new_words() } else { Vec::new() };
        // A word found through a tolerant syllable: the span becomes its lexicon reading, as `choose_pred` replaces the span by the
        // item's reading, so refresh, `best_lp_delta` and learning read the lexicon reading (fuzzy input, docs/spec/decoder.md §6.2).
        if let Some(reading) = c.alt.get(&idx) {
            self.read_as(start, reading);
        }
        // Choosing again the word a prediction pick fixed over this exact span keeps that pending learn (docs/spec/learning.md §4.3).
        let again = self.fixed.iter().find(|f| f.start == start && f.end == end && f.word == word && f.pre.as_deref() == Some(""));
        let (mut pre, key) = match again {
            Some(f) if self.learning => (f.pre.clone(), f.key.clone()),
            _ => (self.learning.then(|| self.pre_pick(start, end)).flatten(), None),
        };
        let frozen = self.freeze_outside(start, end);
        // docs/spec/learning.md §8.4: picking a new word is no S4 teach (it is counted as used at the commit, docs/spec/learning.md §8.5).
        // One of the user is: it has no other way back over a word picked in the same context. Not when it was removed with the window open.
        if !self.is_punct(start) && !self.in_lexicon(&self.syls[start..end], &word) && !self.is_user_word(&self.syls[start..end], &word) {
            pre = None;
        }
        // docs/spec/learning.md §8.5: new words of the path this pick overlaps are halved at the commit. The earlier picks this one replaces
        // (every one it overlaps: the retain below drops them) hand on what they displaced, except the word chosen now
        // over this span (chosen back, not away). A pick that keeps the text shown over the span (S4's pre == word)
        // displaces nothing more.
        let mut displaced_new: Vec<(Vec<String>, String)> = Vec::new();
        if self.learning {
            let reading = &self.syls[start..end];
            for x in self.fixed.iter().filter(|f| f.start < end && start < f.end).flat_map(|f| &f.displaced_new) {
                if !(x.0 == reading && x.1 == word) && !displaced_new.contains(x) {
                    displaced_new.push(x.clone());
                }
            }
            if self.span_text(start, end) != word {
                for (s, e, r, w) in path_new {
                    if s < end && start < e && !displaced_new.contains(&(r.clone(), w.clone())) {
                        displaced_new.push((r, w));
                    }
                }
            }
        }
        // Re-picking the span of an earlier pick keeps that pick's keys along with its displaced text.
        let pick_keys = match self.fixed.iter().find(|f| f.start == start && f.end == end && f.pre.as_ref().is_some_and(|p| !p.is_empty())) {
            Some(f) if self.learning => f.pick_keys.clone(),
            _ if self.learning && pre.is_some() => self.pick_keys(start, end, is_single(&word)),
            _ => Vec::new(),
        };
        // docs/spec/english-mixed.md §3.3, §5.2: another writing of an English token keeps the syllable it remembers; the Chinese item (the
        // last one of a window that has `zh`) turns the token back into that syllable, fixed to the word.
        let (mut zh, mut mixed, mut en_verbatim) = (None, MixedMark::default(), false);
        if end == start + 1 && english_of(&self.syls[start]).is_some() {
            en_verbatim = true;
            zh = self.fixed.iter().find(|f| f.start == start).and_then(|f| f.zh.clone());
            // docs/spec/english-mixed.md §4.4, §5.7: a writing the user chose for the token stays, whichever it is (the one it had too) and whether or not
            // the table had written the token: no mixed word is a candidate behind this token again.
            mixed = MixedMark { dead: true, picked: 0 };
            if let Some(syl) = c.zh.filter(|_| idx + 1 == c.list.len()) {
                self.read_as(start, &[syl]);
                zh = None;
                en_verbatim = false; // no English token any more
            }
        }
        let from_half_punct = end == start + 1
            && self.is_punct(start)
            && self.fixed.iter().any(|f| f.start == start && f.end == end && f.from_half_punct);
        self.fixed.retain(|f| !(f.start < end && start < f.end));
        self.fixed.extend(frozen);
        // A candidate pick changes the text before every fixed word to its right: their prediction keys no longer
        // describe what the user sees, so those records fall back to the key at the commit (docs/spec/learning.md §4.3).
        for f in self.fixed.iter_mut().filter(|f| f.start >= end) {
            f.key = None;
        }
        self.fixed.push(Fixed { start, end, word, pre, key, pick_keys, zh, frozen: false, split_off: false, displaced_new, mixed, own: None, whole: None, from_half_punct, from_digit_run: false, piece: None, shown_lp: None, en_verbatim });
        self.fixed.sort_by_key(|f| f.start);
        self.refresh()?;
        if c.anchor_start.is_some() {
            self.cursor = end.min(self.syls.len());
        }
        Ok(())
    }
}

#[cfg(test)]
mod up_run_tests {
    use super::*;

    /// docs/spec/keys-and-composition.md §4.1.1 rule 16u: after a call that is not a key, the next Up goes on with the run only if the syllables, the cursor
    /// and the character before the cursor are what the last press left. Each case changes one of the three in the stored run (as a call that rewrote the
    /// composition would, with no key in between to clear it) and presses Up twice: a new run swaps on both presses, a run that went on would open the window
    /// on the second.
    #[test]
    fn a_changed_composition_starts_a_new_run() {
        let text: String = (0..30).map(|i| format!("ㄋㄧˇ {} -1.0\n", char::from_u32(0x4E00 + i).unwrap())).collect();
        let lex = Arc::new(Lexicon::parse(&text).unwrap());
        let l: Vec<String> = lex.entries(&["ㄋㄧˇ".to_string()]).into_iter().map(|(w, _)| w.to_string()).collect();
        let up = |e: &mut Engine| e.key(Key::new(KeyKind::Up)).unwrap();
        type Change = fn(&mut UpRun);
        let changes: [(&str, Change); 4] = [
            ("nothing", |_| {}),
            ("syllables", |r| r.syls.push("ㄋㄧˇ".to_string())),
            ("cursor", |r| r.cursor += 1),
            ("shown", |r| r.shown = "x".to_string()),
        ];
        for (name, change) in changes {
            let mut e = Engine::with_lexicon(lex.clone(), Layout::Standard);
            e.set_candidate_vertical(true).unwrap();
            e.set_key_scheme(1).unwrap();
            for c in ['s', 'u', '3'] {
                e.key(Key::ch(c, 0)).unwrap();
            }
            assert_eq!(up(&mut e).preedit, l[2], "{name}: the 1st press");
            change(e.up_run.as_mut().expect("a run after the 1st press"));
            assert_eq!(up(&mut e).preedit, l[1], "{name}: [l0, l1, l2][1] or [l2, l0, l1][2]");
            let o = up(&mut e);
            if name == "nothing" {
                assert!(o.selected == Some(0) && o.candidates.first() == Some(&l[1]), "nothing changed: the run goes on, the 3rd press opens");
            } else {
                assert!(o.selected.is_none() && o.preedit == l[0], "{name}: a new run, its 2nd press swaps to [l2, l0, l1][1]");
            }
        }
    }
}

#[cfg(test)]
mod variant_move_tests {
    use super::*;

    /// docs/spec/decoder.md §2.3: two row items under one reading, the less-typed one first. Untaught, the window step moves
    /// it behind the common one (rows follow); taught (a learned weight), it stays where learning put it.
    #[test]
    fn a_taught_less_typed_row_item_keeps_its_place() {
        let v = crate::VariantOrder::parse("ㄕ\t溼\t濕\tx\n").unwrap();
        let lex = Lexicon::parse_with_variants("ㄕ 濕 -1.0\nㄕ 溼 -2.0\n", None, Some(&v)).unwrap();
        let e = Engine::with_lexicon(Arc::new(lex), Layout::Standard);
        let pred = |w: &str, weight: f64| Pred { word: w.to_string(), reading: vec!["ㄕ".to_string()], start: 0, key: String::new(), weight, from_next: false };
        for (weight, want) in [(0.0, ["濕", "溼"]), (1.0, ["溼", "濕"])] {
            let mut rows = vec![pred("溼", weight), pred("濕", 0.0)];
            let mut list: Vec<(String, usize)> = rows.iter().map(|p| (p.word.clone(), 1)).collect();
            e.variant_move_for(&mut list, &mut rows, None);
            assert_eq!(list.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), want, "weight {weight}: the list");
            assert_eq!(rows.iter().map(|p| p.word.as_str()).collect::<Vec<_>>(), want, "weight {weight}: rows follow the list");
        }
    }
}

/// docs/spec/english-mixed.md §6, the one rule for the short-word mark: only a key that changed nothing as a whole gives it back. A key that
/// ends an English run (or a digit buffer) and then dispatches itself again has changed something, whatever the second call does nothing
/// about. The mark and a run never meet in typing (a run opens with a key that takes the mark), so the state is set by hand.
#[cfg(test)]
mod short_mark_tests {
    use super::*;

    fn engine() -> Engine {
        let mut e = Engine::with_lexicon(Arc::new(Lexicon::parse("ㄅㄚ 爸 -1.0\n").unwrap()), Layout::Standard);
        e.set_english(true).unwrap();
        e
    }

    #[test]
    fn a_key_that_ends_a_run_and_then_does_nothing_keeps_the_mark_taken() {
        let mut e = engine();
        e.key(Key::ch('w', MOD_SHIFT)).unwrap(); // the run `W`
        e.last_short = Some((0, "ai".to_string()));
        let o = e.key(Key::new(KeyKind::Up)).unwrap(); // ends the run (a token), then Up does nothing in the inner dispatch
        assert!(o.handled && e.syls.len() == 1, "premise: the run became a token");
        assert!(e.last_short.is_none(), "the key changed something: the mark is not given back");
        // The same Up on a composition with no run changes nothing: the mark is given back.
        e.last_short = Some((0, "ai".to_string()));
        e.key(Key::new(KeyKind::Up)).unwrap();
        assert!(e.last_short.is_some(), "a key that changed nothing gives the mark back");
    }

    #[test]
    fn the_up_key_of_an_open_digit_buffer_follows_the_same_rule() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.set_english(true).unwrap();
        e.key(Key::ch('1', 0)).unwrap();
        assert!(e.drun.is_some(), "premise: a digit buffer is open");
        e.last_short = Some((0, "ai".to_string()));
        e.key(Key::new(KeyKind::Up)).unwrap();
        assert!(e.drun.is_some() && e.last_short.is_some(), "Up in the buffer changes nothing: the mark stays");
    }
}

#[cfg(test)]
mod sinit_tests {
    use super::*;

    /// A path of one-character words `text`; `fuzzy` marks its last word as a fuzzy-sound one. `score` is its (unlifted) score.
    fn scored(text: &'static str, score: f64, fuzzy: bool) -> Scored<'static> {
        let n = text.chars().count();
        (score, text.char_indices().enumerate().map(|(i, (at, c))| (crate::WordBuf::Borrowed(&text[at..at + c.len_utf8()]), 0.0, 0.0, 1, fuzzy && i + 1 == n, None, false)).collect())
    }
    fn path(text: &'static str, fuzzy: bool) -> Scored<'static> {
        scored(text, 0.0, fuzzy)
    }
    fn named(prefix: &str, i: usize) -> &'static str {
        Box::leak(format!("{prefix}{i}").into_boxed_str())
    }
    const LEARNED: [(char, f64); 1] = [('照', 0.5)];

    /// docs/spec/learning.md §7.4: `b` is the weight of the learned character the path's text starts with, however the path cuts its words.
    #[test]
    fn b_is_the_weight_of_the_first_character() {
        assert_eq!(sinit_b(&path("照建議", false).1, &LEARNED), 0.5);
        assert_eq!(sinit_b(&path("趙建議", false).1, &LEARNED), 0.0);
        assert_eq!(sinit_b(&path("建議照", false).1, &LEARNED), 0.0, "only the first character counts");
        assert_eq!(sinit_b(&[(crate::WordBuf::Borrowed("照建"), 0.0, 0.0, 2, false, None, false), (crate::WordBuf::Borrowed("議"), 0.0, 0.0, 1, false, None, false)], &LEARNED), 0.5, "inside a two-character word");
        assert_eq!(sinit_b(&[], &LEARNED), 0.0);
        assert_eq!(sinit_b(&path("照", false).1, &[]), 0.0);
    }

    /// docs/spec/learning.md §7.3 and §13.4: the best learned path of the lifted n-best that is not in the pool (compared by its text) comes into
    /// `best` as the unlifted path (lp0 of the lifted word, the unlifted score) and replaces the pool's last path, never the first; one already in the
    /// pool changes nothing; none in the lifted n-best (or only a fuzzy one) leaves the pool as it was.
    #[test]
    fn a_learned_path_outside_the_pool_takes_the_last_place() {
        let mut best: Vec<Scored> = (0..10).map(|i| path(named("趙", i), false)).collect();
        let mut pool: Vec<usize> = (0..8).collect();
        // The lifted n-best: its best learned path carries the lifted lp 0.0 and a score 2.0 above its unlifted -7.5 (lp0 -5.0 and the gain 2.0 in the marker).
        let mut learned = scored("照9", -5.5, false);
        learned.1[0] = (crate::WordBuf::Borrowed("照"), 0.0, 0.0, 1, false, Some((-5.0, 2.0)), false);
        let lifted = vec![path("趙0", false), learned.clone(), scored("照10", -9.0, false)];
        assert_eq!(sinit_swap(&mut best, &lifted, &mut pool, &LEARNED), Swap::In);
        assert_eq!(pool, [0, 1, 2, 3, 4, 5, 6, 10], "the best learned path, in the last place; the first is where it was");
        assert_eq!(best.len(), 11, "the learned path is appended to the unlifted n-best");
        assert_eq!((best[10].0, best[10].1[0].1, best[10].1[0].5), (-7.5, -5.0, Some((-5.0, 2.0))), "its score is the unlifted one and the lifted word has its own lp again");
        assert_eq!(sinit_swap(&mut best, &lifted, &mut pool, &LEARNED), Swap::Kept, "now it is in the pool");
        assert_eq!(best.len(), 11);
        // a path of the same text in the unlifted pool is the learned path already
        let mut small = vec![0, 1];
        let mut two = vec![path("趙", false), path("照", false)];
        assert_eq!(sinit_swap(&mut two, &[path("趙", false), path("照", false)], &mut small, &LEARNED), Swap::Kept);
        let mut one = vec![path("趙", false), path("趙趙", false)];
        assert_eq!(sinit_swap(&mut one, &[path("趙", false)], &mut vec![0, 1], &LEARNED), Swap::Missing);
        let mut pool: Vec<usize> = (0..8).collect();
        let mut best: Vec<Scored> = (0..10).map(|i| path(named("趙", i), false)).collect();
        let none: Vec<Scored> = (0..10).map(|i| path(named("趙", i), false)).collect();
        assert_eq!(sinit_swap(&mut best, &none, &mut pool, &LEARNED), Swap::Missing);
        assert_eq!(pool, (0..8).collect::<Vec<_>>(), "no learned path in the lifted n-best: the pool is unchanged");
        let mut fuzzy_only: Vec<Scored> = (0..9).map(|i| path(named("趙", i), false)).collect();
        fuzzy_only.push(path("照9", true));
        assert_eq!(sinit_swap(&mut best, &fuzzy_only, &mut pool, &LEARNED), Swap::Missing, "a learned path with a fuzzy word is not a candidate");
        assert_eq!(pool, (0..8).collect::<Vec<_>>());
        assert_eq!(best.len(), 10);
    }

    /// The keys of a reading, syllables separated by spaces.
    fn keys_of(reading: &str) -> Vec<Vec<Key>> {
        let l = Layout::Standard;
        let syllable = |s: &str| {
            let mut v: Vec<Key> = s.chars().map(|c| Key::ch(l.key_of_tone(c).or_else(|| l.key_of_symbol(c)).unwrap(), 0)).collect();
            if !s.chars().any(|c| l.key_of_tone(c).is_some()) {
                v.push(Key::new(KeyKind::Space));
            }
            v
        };
        reading.split(' ').map(syllable).collect()
    }

    /// Everything the lifted decode can change, scores by their bits.
    fn seen(e: &Engine) -> String {
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let path: Vec<_> = e.path.iter().map(|w| (&w.word, w.lp.to_bits(), w.delta.to_bits(), w.syllables, w.sinit, w.mixed)).collect();
        let job: Vec<_> = e.rerank_job.iter().flat_map(|j| &j.stretches).map(|s| {
            let paths: Vec<Vec<_>> = s.paths.iter().map(|p| p.iter().map(|w| (&w.0, w.1.to_bits(), w.2.to_bits(), w.3, w.4, w.5)).collect()).collect();
            (s.at, paths, bits(&s.ng), bits(&s.bonus), &s.order, &s.masked, bits(&s.b), s.layer, &s.gap)
        }).collect();
        format!("{:?} {path:?} {job:?} {:?}", e.display, e.sinit)
    }

    /// The lifted decode with its own prefix caches gives what it gives with the caches emptied before every key and what the uncached decode gives,
    /// through typing, deleting, edits in the middle, re-picks, learning, another learning file, the same model set again and other settings, one stretch and two.
    #[test]
    fn the_lifted_decode_with_its_caches_is_the_uncached_one() {
        const DAY: i64 = 20_000;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tmp = std::env::temp_dir().join(format!("shanjie-lift-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // Two learning files with another character for the same first syllable; the first has a record in each layer.
        let file = |name: &str, records: &[(&str, &str)]| {
            let mut learner = Learner::default();
            let rows: Vec<_> = records.iter().flat_map(|(key, word)| learner.teach(key, &["ㄓㄠˋ".into()], word, "", DAY)).collect();
            assert_eq!(rows.len(), records.len(), "premise: every record is taken");
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            LearnStore::open(&dir).unwrap().0.save(&rows).unwrap();
            dir
        };
        let a = [("^>ㄐㄧㄢˋ", "罩"), ("^>ㄐㄧㄢˋ\u{1f}ㄧˋ", "兆"), ("^>ㄐㄧㄢˋ\u{1f}ㄧˋ\u{1f}ㄨㄛˇ", "照")];
        let b = [("^>ㄐㄧㄢˋ", "召")];

        let mut first = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        first.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        first.load_tinylm(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let shared = first.share().unwrap();
        let mut arms: Vec<Engine> = (0..3).map(|_| Engine::new_shared(&shared, Layout::Standard, None).unwrap()).collect();
        for (i, e) in arms.iter_mut().enumerate() {
            e.set_rerank(true).unwrap();
            e.set_prediction(false).unwrap();
            e.set_today(Some(DAY));
            e.set_learning(true);
            e.learning_open(&file(&format!("a{i}"), &a)).unwrap();
        }
        arms[2].lift_uncached = true;
        let (mut stretches, mut reused) = (0, 0);
        let mut step = |label: &str, act: &mut dyn FnMut(usize, &mut Engine)| {
            crate::lm::take_lift_cols_reused_for_test();
            act(0, &mut arms[0]);
            reused += crate::lm::take_lift_cols_reused_for_test();
            stretches += arms[0].sinit.stretches;
            arms[1].lift_caches.clear();
            act(1, &mut arms[1]);
            act(2, &mut arms[2]);
            let want = seen(&arms[2]);
            assert_eq!(seen(&arms[1]), want, "emptied before each key: {label}");
            assert_eq!(seen(&arms[0]), want, "cached: {label}");
            (arms[0].lift_caches.len(), arms[0].free.len())
        };
        let kind = |k: KeyKind| move |_: usize, e: &mut Engine| drop(e.key(Key::new(k)).unwrap());
        const LONG: &str = "ㄓㄠˋ ㄐㄧㄢˋ ㄧˋ ㄨㄛˇ ㄇㄣ˙ ㄐㄧㄣ ㄊㄧㄢ ㄑㄩˋ";
        macro_rules! type_in {
            ($reading:expr) => {
                for key in keys_of($reading).concat() {
                    step($reading, &mut |_, e| drop(e.key(key).unwrap()));
                }
            };
        }

        // Another learning file while composing: the learner is replaced in place, so only the clearing keeps the old file's columns out.
        type_in!(LONG);
        step("another file", &mut |i, e| drop(e.learning_open(&file(&format!("b{i}"), &b)).unwrap()));
        type_in!("ㄍㄨㄥ");
        for _ in 0..5 {
            step("Backspace", &mut kind(KeyKind::Backspace));
        }
        step("back to the first file", &mut |i, e| drop(e.learning_open(&tmp.join(format!("a{i}"))).unwrap()));
        type_in!("ㄐㄧㄣ ㄊㄧㄢ");

        // The same models set again, then other settings.
        step("set_lm", &mut |_, e| {
            let (lm, capped, tiny) = (e.lm.as_ref().unwrap().lm.clone(), e.lm.as_ref().unwrap().capped.clone(), e.tinylm.clone());
            e.set_lm(lm, capped);
            e.set_tinylm(tiny);
            e.set_rerank(true).unwrap();
        });
        type_in!("ㄑㄩˋ");
        step("formal", &mut |_, e| drop(e.set_profile(Profile::Formal).unwrap()));
        type_in!("ㄍㄨㄥ");
        step("chat", &mut |_, e| drop(e.set_profile(Profile::Chat).unwrap()));

        // An edit in the middle, then a re-pick taken back, one kept, and learned at the commit.
        for _ in 0..3 {
            step("Left", &mut kind(KeyKind::Left));
        }
        step("Backspace in the middle", &mut kind(KeyKind::Backspace));
        type_in!("ㄧㄝˇ");
        step("End", &mut kind(KeyKind::End));
        for pick in [false, true] {
            for _ in 0..2 {
                step("Left", &mut kind(KeyKind::Left));
            }
            step("open", &mut kind(KeyKind::Space));
            step("Down", &mut kind(KeyKind::Down));
            step("choose", &mut kind(if pick { KeyKind::Enter } else { KeyKind::Esc }));
            step("End", &mut kind(KeyKind::End));
        }
        type_in!("ㄌㄜ˙");
        step("commit", &mut kind(KeyKind::Enter));

        // Two stretches, each with a learned first character, then one again.
        type_in!("ㄓㄠˋ ㄐㄧㄢˋ ㄧˋ ㄨㄛˇ ㄇㄣ˙");
        let comma = Key::ch(',', MOD_SHIFT);
        step("comma", &mut |_, e| drop(e.key(comma).unwrap()));
        type_in!(LONG);
        let (caches, free) = step("End", &mut kind(KeyKind::End));
        assert_eq!((caches, free), (2, 2), "premise: two stretches with a lifted decode each");
        for _ in 0..9 {
            let (caches, free) = step("Backspace", &mut kind(KeyKind::Backspace));
            assert!(caches <= free, "a stretch that went away takes its cache with it: {caches} caches, {free} stretches");
        }
        type_in!("ㄐㄧㄣ ㄊㄧㄢ");
        // docs/spec/c-abi.md §4.2: a trim leaves an open composition these caches too, and gives them back when nothing is open.
        step("a trim with the composition open", &mut |i, e| if i == 0 {
            let held = e.lift_caches[0].held();
            assert!(held > 0, "premise: columns to keep");
            e.trim_memory();
            assert_eq!(e.lift_caches[0].held(), held, "they stay for the next key");
        });
        type_in!("ㄑㄩˋ");
        assert!(stretches > 40 && reused > 40, "premise: the lifted decode ran ({stretches}) and reused columns ({reused})");

        let first = &mut arms[0];
        let kept = std::mem::take(&mut first.lift_caches);
        first.key(Key::new(KeyKind::Esc)).unwrap();
        first.lift_caches = kept; // no way out of a composition leaves any behind
        assert!(first.composition_empty() && first.lift_caches[0].held() > 0, "premise: a cache to give back, nothing open");
        first.trim_memory();
        assert_eq!(first.lift_caches.capacity(), 0, "trim_memory gives the caches back");
        // A stretch that is no longer lifted keeps no columns: here the records are gone.
        for key in keys_of(LONG).concat() {
            first.key(key).unwrap();
        }
        assert!(!first.lift_caches[0].is_empty(), "premise: the stretch was lifted");
        first.learner.clear();
        first.key(Key::new(KeyKind::Backspace)).unwrap();
        assert!(first.lift_caches.iter().all(|c| c.is_empty()), "not lifted any more: no columns kept");
        drop(arms); // each engine holds its learning folder open; Windows does not delete an open one
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

/// docs/spec/prediction.md §3.5: the English words the completions of an open run come from, sorted by the word, in one arena. A `String`
/// per word cost about 56 bytes a word, and building it through a map of cloned words left more behind: with the 200,000-word table the
/// footprint after typing English grew 21.9 MiB (ENGLISH-LEX-200K §3.6, AWS EC2 mac2); here an entry is 16 bytes and the words are not cloned.
pub(crate) struct EnIndex {
    arena: String,
    /// (offset in `arena`, length, whether the word has an `E` row, its count): no `E` row = only in the lists of official writings.
    items: Vec<(u32, u16, bool, u64)>,
}

impl EnIndex {
    /// The words of the lists of official writings (no count) and the `E` rows of `table` that start with a letter (their count; a word in
    /// both takes the count), less every word the table marks `nopredict`.
    pub(crate) fn build<'a>(writings: impl Iterator<Item = &'a str>, table: Option<&'a AutoTable>) -> EnIndex {
        let mut raw_arena = String::new();
        let mut raw: Vec<(u32, u16, bool, u64)> = Vec::new();
        for w in writings {
            let off = u32::try_from(raw_arena.len()).expect("the English completion words fit in 4 GiB");
            let len = u16::try_from(w.len()).expect("an English word is shorter than 64 KiB");
            raw_arena.push_str(w);
            raw.push((off, len, false, 0));
        }
        let mut mark_arena = String::new();
        let mut marked: Vec<(u32, u16)> = Vec::new();
        if let Some(t) = table {
            t.for_each_word(|w, n| {
                if !w.as_bytes()[0].is_ascii_alphabetic() {
                    return;
                }
                let off = u32::try_from(raw_arena.len()).expect("the English completion words fit in 4 GiB");
                let len = u16::try_from(w.len()).expect("an English word is shorter than 64 KiB");
                raw_arena.push_str(w);
                raw.push((off, len, true, n));
            });
            // A word marked `nopredict` is no completion, from any of the three sources (it is still typed and decided as before).
            t.for_each_no_predict(|w| {
                let off = u32::try_from(mark_arena.len()).expect("the English nopredict words fit in 4 GiB");
                let len = u16::try_from(w.len()).expect("an English word is shorter than 64 KiB");
                mark_arena.push_str(w);
                marked.push((off, len));
            });
        }
        #[inline]
        fn slice_of(a: &str, off: u32, len: u16) -> &str {
            &a[off as usize..off as usize + len as usize]
        }
        marked.sort_unstable_by(|a, b| slice_of(&mark_arena, a.0, a.1).cmp(slice_of(&mark_arena, b.0, b.1)));
        // By the word, and within one word the count first, so that `dedup` keeps it.
        raw.sort_unstable_by(|a, b| {
            slice_of(&raw_arena, a.0, a.1)
                .cmp(slice_of(&raw_arena, b.0, b.1))
                .then(b.2.cmp(&a.2))
                .then(b.3.cmp(&a.3))
        });
        raw.dedup_by(|b, a| slice_of(&raw_arena, a.0, a.1) == slice_of(&raw_arena, b.0, b.1));
        raw.retain(|&(off, len, _, _)| {
            let w = slice_of(&raw_arena, off, len);
            marked.binary_search_by(|m| slice_of(&mark_arena, m.0, m.1).cmp(w)).is_err()
        });
        drop(marked);
        drop(mark_arena);
        let mut arena = String::with_capacity(raw.iter().map(|&(_, len, _, _)| len as usize).sum());
        let mut items = Vec::with_capacity(raw.len());
        for (ro, len, has, n) in raw {
            let off = u32::try_from(arena.len()).expect("the English completion words fit in 4 GiB");
            arena.push_str(slice_of(&raw_arena, ro, len));
            items.push((off, len, has, n));
        }
        EnIndex { arena, items }
    }

    fn get(&self, i: usize) -> (&str, Option<u64>) {
        let (off, len, has, n) = self.items[i];
        (&self.arena[off as usize..off as usize + len as usize], has.then_some(n))
    }

    /// The words that start with `lower` and are longer than it, in the order of the words, with their counts.
    pub(crate) fn completions<'s>(&'s self, lower: &'s str) -> impl Iterator<Item = (&'s str, Option<u64>)> + 's {
        let from = self.items.partition_point(|&(off, len, ..)| &self.arena[off as usize..off as usize + len as usize] < lower);
        (from..self.items.len()).map(|i| self.get(i)).take_while(move |(w, _)| w.starts_with(lower)).filter(move |(w, _)| w.len() > lower.len())
    }
}

#[cfg(test)]
mod en_index_tests {
    use super::*;

    /// The index as it was built before EnIndex (a map of cloned words, sorted into a Vec of Strings): the oracle.
    fn by_map(table: &AutoTable) -> Vec<(String, Option<u64>)> {
        let mut words: HashMap<String, Option<u64>> = english_table().keys().map(|w| (w.clone(), None)).collect();
        table.for_each_word(|w, n| {
            if w.as_bytes()[0].is_ascii_alphabetic() {
                words.insert(w.to_string(), Some(n));
            }
        });
        table.for_each_no_predict(|w| {
            words.remove(w);
        });
        let mut v: Vec<(String, Option<u64>)> = words.into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn the_arena_index_lists_what_the_map_of_strings_listed() {
        let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon/english.tsv")).unwrap();
        let table = AutoTable::parse(&text).expect("the shipped english.tsv parses");
        let old = by_map(&table);
        let new = EnIndex::build(english_table().keys().map(String::as_str), Some(&table));
        let all: Vec<(String, Option<u64>)> = (0..new.items.len()).map(|i| new.get(i)).map(|(w, n)| (w.to_string(), n)).collect();
        assert!(all.len() > 100_000, "the shipped table is large: {}", all.len());
        assert!(all == old, "the same words and counts in the same order");
        let mut prefixes: Vec<String> = (b'a'..=b'z').map(|c| (c as char).to_string()).collect();
        prefixes.extend(b"amsz".iter().flat_map(|&c| (b'a'..=b'z').map(move |d| format!("{}{}", c as char, d as char))));
        for p in prefixes {
            let want: Vec<(&str, Option<u64>)> = old.iter().filter(|(w, _)| w.starts_with(&p) && w.len() > p.len()).map(|(w, n)| (w.as_str(), *n)).collect();
            assert_eq!(new.completions(&p).collect::<Vec<_>>(), want, "prefix {p}");
        }

        // Also compare EnIndex built from `english-auto.sjea` (both AssetModes) against Heap.
        let lex_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        let tmp = std::env::temp_dir().join(format!("shanjie-enidx-sjea-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sjea = tmp.join(crate::english_auto::FILE);
        let img = crate::english_auto::build_image(&lex_dir).unwrap();
        std::fs::write(&sjea, &img).unwrap();
        for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
            let ft = crate::english_auto::open(&sjea, &lex_dir, true, mode).unwrap();
            let got_idx = EnIndex::build(english_table().keys().map(String::as_str), Some(&ft));
            assert_eq!(got_idx.arena, new.arena, "{mode:?} EnIndex arena");
            assert_eq!(got_idx.items, new.items, "{mode:?} EnIndex items");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn en_index_from_unsorted_sjea_matches_heap() {
        let unsorted = concat!(
            "T\t500\nN\t50\nA\t10\n",
            "D\t用\t1\t5\nD\t中\t2\t9\n",
            "E\tzebra\t2\tnopredict\nE\talpha\t10\nE\tmiddle\t5\nE\tapi\t3\tnopredict\n",
            "G\t^^a\t2\nL\t5\t4\n",
        );
        let tmp = std::env::temp_dir().join(format!("shanjie-enidx-unsorted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("english.tsv"), unsorted).unwrap();
        let img = crate::english_auto::build_image(&tmp).unwrap();
        let sjea = tmp.join(crate::english_auto::FILE);
        std::fs::write(&sjea, &img).unwrap();
        let heap = AutoTable::parse(unsorted).unwrap();
        let writings = ["api", "app", "apple", "middle", "zebra"];
        let want = EnIndex::build(writings.iter().copied(), Some(&heap));
        for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
            let ft = crate::english_auto::open(&sjea, &tmp, true, mode).unwrap();
            let got = EnIndex::build(writings.iter().copied(), Some(&ft));
            assert_eq!(got.arena, want.arena, "{mode:?} arena");
            assert_eq!(got.items, want.items, "{mode:?} items");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn auto_table_engine_load_four_scenarios() {
        let lex_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        let tmp = std::env::temp_dir().join(format!("shanjie-engauto-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // Copy small required data files into temp dir; symlink the rest except english.tsv/english-auto.sjea.
        for ent in std::fs::read_dir(&lex_dir).unwrap() {
            let ent = ent.unwrap();
            let name = ent.file_name();
            if name == crate::english_auto::FILE || name == "english.tsv" {
                continue;
            }
            let dst = tmp.join(&name);
            #[cfg(unix)]
            std::os::unix::fs::symlink(ent.path(), dst).unwrap();
            #[cfg(not(unix))]
            std::fs::copy(ent.path(), dst).unwrap();
        }
        let tsv_bytes = std::fs::read(lex_dir.join("english.tsv")).unwrap();
        std::fs::write(tmp.join("english.tsv"), &tsv_bytes).unwrap();

        // (a) .sjea missing -> falls back to english.tsv text load.
        let e = Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst).unwrap();
        assert_eq!(e.english_auto_source(), "text");

        // (b) .sjea dangling symlink -> LoadFailed.
        let sjea_path = tmp.join(crate::english_auto::FILE);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.join("does-not-exist.sjea"), &sjea_path).unwrap();
            assert!(matches!(Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst), Err(EngineError::LoadFailed)));
            std::fs::remove_file(&sjea_path).unwrap();
        }

        // (c) .sjea corrupt / bad hash -> LoadFailed.
        let mut img = crate::english_auto::build_image(&tmp).unwrap();
        let valid_img = img.clone();
        img[crate::english_auto::HASH_AT] ^= 0xFF;
        std::fs::write(&sjea_path, &img).unwrap();
        assert!(matches!(Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst), Err(EngineError::LoadFailed)));

        // Valid .sjea -> mmap source in both modes.
        std::fs::write(&sjea_path, &valid_img).unwrap();
        let e_mem = Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst).unwrap();
        assert_eq!(e_mem.english_auto_source(), "mmap");
        let e_spd = Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::SpeedFirst).unwrap();
        assert_eq!(e_spd.english_auto_source(), "mmap");
        drop((e_mem, e_spd));

        // (d1) Stale: english.tsv wrong size -> LoadFailed.
        std::fs::write(tmp.join("english.tsv"), b"T\t1\nN\t1\n").unwrap();
        assert!(matches!(Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst), Err(EngineError::LoadFailed)));

        // (d2) Stale: english.tsv missing -> LoadFailed.
        std::fs::remove_file(tmp.join("english.tsv")).unwrap();
        assert!(matches!(Engine::new_with_mode(&tmp, Layout::Standard, None, AssetMode::MemoryFirst), Err(EngineError::LoadFailed)));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// docs/spec/english-mixed.md §4.4: the table of official writings, lower case -> the line. Two files, both compiled in: products,
/// brands and abbreviations (`data/english-extra.txt`) and the English writings of the names layer
/// (`data/lexicon/names-english.txt`, docs/spec/lexicon-and-packs.md §3). A lower case in both is an error like one twice in a file.
fn english_table() -> &'static HashMap<String, &'static str> {
    static TABLE: std::sync::OnceLock<HashMap<String, &'static str>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| english_table_of(&ENGLISH_FILES).expect("data/english-extra.txt and data/lexicon/names-english.txt"))
}
const ENGLISH_FILES: [&str; 2] = [include_str!("../../data/english-extra.txt"), include_str!("../../data/lexicon/names-english.txt")];

/// The table's rules: a line is `[A-Za-z]{3,32}` with an upper case letter (an all lower case line would change nothing), `#` lines and
/// blank lines are skipped, and no two lines share a lower case.
fn english_table_of(texts: &[&'static str]) -> Result<HashMap<String, &'static str>, String> {
    let mut table = HashMap::new();
    for line in texts.iter().flat_map(|t| t.lines()).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let ok = (3..=32).contains(&line.len()) && line.bytes().all(|b| b.is_ascii_alphabetic()) && line.bytes().any(|b| b.is_ascii_uppercase());
        if !ok || table.insert(line.to_ascii_lowercase(), line).is_some() {
            return Err(format!("bad or repeated line: {line}"));
        }
    }
    Ok(table)
}

/// docs/spec/english-mixed.md §4.4: how an English word typed as `typed` is written. All lower case, or with only its first letter
/// upper case, and in the table: the table's line. Anything else the user typed with Shift on purpose: as typed.
pub fn english_writing(typed: &str) -> String {
    let lower = typed.to_ascii_lowercase();
    let plain = typed.is_ascii() && typed.get(1..).is_some_and(|rest| rest == &lower[1..]);
    match english_table().get(&lower).filter(|_| plain) {
        Some(w) => w.to_string(),
        None => typed.to_string(),
    }
}

#[cfg(test)]
mod english_table_tests {
    use super::*;

    #[test]
    fn the_table_loads_and_writes() {
        assert!(english_table().len() > 200);
        // Both files are in it.
        for (typed, want) in [("nanako", "Nanako"), ("Cablate", "CabLate"), ("CABLATE", "CABLATE"), ("chatgpt", "ChatGPT"), ("Chatgpt", "ChatGPT"), ("CHATGPT", "CHATGPT"), ("cHatgpt", "cHatgpt"), ("ChatGPT", "ChatGPT"),
            ("macos", "macOS"), ("Macos", "macOS"), ("rust", "rust"), ("Rust", "Rust"), ("http", "http"), ("https", "https"), ("HTTP", "HTTP"), ("ssh", "ssh"), ("docker", "docker"), ("terraform", "terraform"), ("neovim", "neovim"), ("ollama", "ollama"),
            ("", ""), ("a", "a"), ("gta6", "gta6")] {
            assert_eq!(english_writing(typed), want, "{typed}");
        }
    }

    #[test]
    fn a_bad_table_is_refused() {
        assert!(english_table_of(&["# c\n\nChatGPT\nGitHub\n"]).is_ok());
        for bad in ["ChatGPT\nchatGPT\n", "npm\n", "AI\n", "GPT4\n", "Wi-Fi\n"] {
            assert!(english_table_of(&[bad]).is_err(), "{bad}");
            assert!(english_table_of(&["GitHub\n", bad]).is_err(), "{bad} in the second file");
        }
        // The same lower case in both files.
        assert!(english_table_of(&["ChatGPT\n", "Nanako\n"]).is_ok());
        assert!(english_table_of(&["ChatGPT\nNanako\n", "NaNaKo\n"]).is_err());
        // The shipped files, one at a time: each is well formed alone, and each adds lines the other lacks.
        let (a, b) = (english_table_of(&ENGLISH_FILES[..1]).unwrap(), english_table_of(&ENGLISH_FILES[1..]).unwrap());
        assert!(a.len() > 200 && b.len() >= 5 && a.len() + b.len() == english_table().len());
    }
}

/// The two measurement hooks, on the real lexicon and model (data/lm/bigram.sjlm; fails loudly without it, never skips).
#[cfg(test)]
mod measure_hook_tests {
    use super::*;
    use crate::predict::predict;

    fn engine() -> Engine {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).expect("data/lm/bigram.sjlm and classes.sjc are required");
        e.set_abbreviation(true).unwrap();
        e
    }
    fn typ(e: &mut Engine, symbols: &str) {
        for c in symbols.chars() {
            e.key(Key::ch(Layout::Standard.key_of_symbol(c).unwrap(), 0)).unwrap();
        }
    }

    /// The units the abbreviation composer really makes (docs/spec/prediction.md §6): a symbol whose column advances joins the last
    /// unit, and a symbol in the same or an earlier column opens the next unit.
    #[test]
    fn pending_units_are_the_composers_units() {
        let mut e = engine();
        assert!(e.pending_units().is_empty(), "nothing unfinished");
        for (keys, want) in [("ㄧㄍ", vec!["ㄧ", "ㄍ"]), ("ㄧㄑㄧ", vec!["ㄧ", "ㄑㄧ"]), ("ㄉㄚㄢ", vec!["ㄉㄚ", "ㄢ"]), ("ㄒㄧㄢ", vec!["ㄒㄧㄢ"]), ("ㄋㄔ", vec!["ㄋ", "ㄔ"])] {
            e.reset(ResetMode::Discard);
            typ(&mut e, keys);
            assert_eq!(e.pending_units(), want, "{keys}");
        }
        e.reset(ResetMode::Discard);
        assert!(e.pending_units().is_empty(), "after a reset");
    }

    /// After `reset` and `set_left_context` only the cursor start is queried, so for a single-cut input the row is one `predict` call of the hook's parts.
    #[test]
    fn predict_parts_give_the_engines_own_row() {
        let mut e = engine();
        let left = "我想喝一杯";
        for (keys, units, mode) in [("ㄋㄔ", vec!["ㄋ", "ㄔ"], Mode::PA), ("ㄋ", vec!["ㄋ"], Mode::P)] {
            e.reset(ResetMode::Discard);
            e.set_left_context(left);
            typ(&mut e, keys);
            let own: Vec<(String, Vec<String>)> = e.pred.iter().map(|p| (p.word.clone(), p.reading.clone())).collect();
            assert!(!own.is_empty(), "{keys}: the engine shows a row");
            let units: Vec<Unit> = units.iter().map(|u| Unit { chars: u.chars().collect(), done: false, tone: None }).collect();
            let got = e
                .with_predict_parts(|idx, lm, cfg| {
                    assert_eq!(cfg, lm.scoring(Profile::Chat));
                    predict(idx, lm, cfg, history(&context_key(left), lm), &units, mode, 9)
                })
                .unwrap();
            assert_eq!(got.into_iter().map(|(w, _, _, r)| (w, r)).collect::<Vec<_>>(), own, "{keys}");
        }
        let bare = Engine::with_lexicon(Arc::new(Lexicon::parse("ㄅㄚ 爸 -1.0\n").unwrap()), Layout::Standard);
        assert!(bare.with_predict_parts(|_, _, _| ()).is_none(), "no model, no parts");
    }
}

/// The fields of `Shared`, listed with their types: it holds the loaded model and tables and the data folder, never the left context, a composition,
/// the learner or the choice memory, nor raw user text (except what the inference scratch of `Arc<TinyLm>` keeps between keys, token ids
/// included, until the left text is cleared: docs/spec/privacy.md §5.2). The pattern names every field, so adding one stops compiling here until the
/// list (and docs/spec/privacy.md) is read again.
#[cfg(test)]
mod shared_fields {
    use super::*;

    #[test]
    fn shared_holds_only_models_tables_and_the_data_folder() {
        fn fields(s: Shared) {
            let Shared { data_dir, asset_mode, lex_core, capped_core, lm, tinylm, colloquial, reading, src_reading_is_core, digit_table, en_table, auto_table, word_boost, derived } = s;
            // The source engine's load mode: a setting, no user input.
            let _: AssetMode = asset_mode;
            let _: Option<Arc<AutoTable>> = auto_table;
            // The word-boost table: the rows of the data folder's word-boost.tsv and that file's hash, no user input.
            let _: Option<Arc<WordBoost>> = word_boost;
            // The data folder's load-derived.sjld as it was checked: numbers of the lexicon and hashes of the folder's files, no user input.
            let _: Option<Arc<LoadDerived>> = derived;
            // The always-on lexicon and its capped entries: built from the data folder's files, no user input.
            let _: (Arc<Lexicon>, Arc<crate::lm::CappedCore>) = (lex_core, capped_core);
            let _: (PathBuf, Arc<Lm>, Option<Arc<TinyLm>>, Option<Arc<ColloquialTable>>) = (data_dir, lm, tinylm, colloquial);
            let _: (Option<Arc<crate::reading::ReadingDecode>>, bool, Option<Arc<DigitTable>>, Option<Arc<EnglishTable>>) = (reading, src_reading_is_core, digit_table, en_table);
        }
        let _ = fields;
    }
}

/// docs/spec/semantic-rerank.md §3.1.1 on `RerankJob::run`: hand-made stretches (one-word paths, given n-gram scores and SINIT weights, the context
/// recurrence set of a ≥ 32-character context holding the pairs named) on the toy small model of eval/golden/tinylm-tiny; the stretch lists are made by
/// `pool_lists`, the function `refresh_lm` makes them with.
#[cfg(test)]
mod pool_recur_tests {
    use super::*;
    use crate::lm::EPS_SINIT_FINE;

    fn toy() -> Arc<TinyLm> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl");
        Arc::new(TinyLm::parse(&std::fs::read(p).unwrap()).unwrap())
    }
    /// The recurrence set of `pairs` behind 32 ASCII letters: a context of at least `POOL_RECUR_MIN_CHARS` scalar values.
    fn grams(pairs: &str) -> RecurGrams {
        RecurGrams::from_text(&format!("{}{pairs}", "a".repeat(32)))
    }
    /// The toy model's LL of each text under the empty key (what a job with no left text scores with).
    fn ll(texts: &[&str]) -> Vec<f64> {
        toy().ll_many(&texts.iter().map(|t| ("", *t)).collect::<Vec<_>>()).unwrap()
    }
    #[allow(clippy::too_many_arguments)]
    fn stretch(texts: &[&str], ng: &[f64], b: &[f64], layer: SinitLayer, used: &[&str], manual: &ManualSet, g: Option<&RecurGrams>) -> Stretch {
        let (masked, bonus, order) = pool_lists(texts, ng, || used.iter().map(|s| s.to_string()).collect(), (manual, true), g, None);
        Stretch {
            at: 0,
            paths: texts.iter().map(|t| vec![(t.to_string(), 0.0, 0.0, t.chars().count(), false, false)]).collect(),
            ng: ng.to_vec(),
            bonus,
            order,
            masked,
            broken_curated: Vec::new(),
            b: b.to_vec(),
            layer,
            gap: String::new(),
            omit_eos: false,
        }
    }
    /// docs/spec/decoder.md §7: the Han part of a mixed word the decoder's first path took protects itself for the one job: the candidates that do not
    /// start with it are masked (so is one that holds it elsewhere), and without it (`None`: the same texts with no English part before them) none is.
    #[test]
    fn the_mixed_word_masks_for_its_job_only() {
        let (cands, ng, manual) = (["恤是", "敘事", "續恤", "恤事"], [0.0, -1.0, -2.0, -3.0], ManualSet::default());
        assert_eq!(pool_lists(&cands, &ng, Vec::new, (&manual, true), None, Some("恤")).0, [false, true, true, false]);
        assert_eq!(pool_lists(&cands, &ng, Vec::new, (&manual, true), None, None).0, [false; 4]);
    }
    fn job(s: Stretch, params: (f64, f64, f64)) -> RerankJob {
        let model = toy();
        RerankJob {
            generation: 1,
            pending: crate::tinylm::RerankPending::new(&model),
            tray: None,
            model,
            params,
            colloquial: None,
            level: RerankLevel::Standard,
            eps_sinit: 1.0,
            left: String::new(),
            stretches: vec![s],
            pool: None,
        }
    }
    fn none() -> ManualSet {
        ManualSet::default()
    }

    /// The pool 我們, 你好, 我好 (n-gram -1, -2, -3) with 你好 recurring: 你好 gains 2 and leads. The accessors keep the decoder's order; `pool_order` is
    /// the permutation. When sure (margin 1 against tau 0.5) the rerank keeps its first, 你好 (paths index 1); never sure, the candidate whose fused score
    /// wins by delta is chosen and mapped back to its paths index.
    #[test]
    fn a_reordered_pool_keeps_its_first_when_sure_and_takes_a_winner_by_delta() {
        let texts = ["我們", "你好", "我好"];
        let g = grams("你好");
        let make = |params| job(stretch(&texts, &[-1.0, -2.0, -3.0], &[0.0; 3], SinitLayer::Coarse, &[], &none(), Some(&g)), params);
        let j = make((0.0, 0.5, 0.0));
        assert_eq!(j.pool_order(), [vec![1, 0, 2]]);
        assert_eq!(j.pool_bonus(), [vec![0.0, 2.0, 0.0]]);
        assert_eq!(j.ng_scores(), [vec![-1.0, -2.0, -3.0]], "the decoder's scores, in its order");
        assert_eq!(j.candidates(), [texts.map(String::from).to_vec()]);
        assert_eq!(j.sinit_weights(), [vec![0.0; 3]]);
        assert_eq!(j.run().picks(), [1], "sure: the reordered first, not paths[0]");
        // Never sure: 我好 (paths 2) wins when its LL is the highest of the three and alpha makes the gain larger than every n-gram gap.
        let l = ll(&texts);
        assert!(l[2] > l[0] && l[2] > l[1], "premise: the toy model likes 我好 best {l:?}");
        let alpha = 10.0 / (l[2] - l[0].max(l[1]));
        assert_eq!(make((alpha, f64::INFINITY, 1.0)).run().picks(), [2], "by delta, mapped back to its paths index");
        // A delta it does not reach: the reordered first, 你好.
        let gain = (-3.0 + alpha * l[2]) - (0.0 + alpha * l[1]);
        assert_eq!(make((alpha, f64::INFINITY, gain + 1.0)).run().picks(), [1]);
        // Without the set nothing is reordered: the same job picks among the decoder's order (sure keeps paths[0]).
        let plain = job(stretch(&texts, &[-1.0, -2.0, -3.0], &[0.0; 3], SinitLayer::Coarse, &[], &none(), None), (0.0, 0.5, 0.0));
        assert_eq!((plain.pool_order(), plain.pool_bonus(), plain.run().picks()), (vec![vec![]], vec![vec![0.0; 3]], vec![0]));
    }

    /// The mask is the decoder's, permuted with the order: 我們好 (holds the manual word 我們), 我都好 (does not: masked), 我們他 (holds it, gains 2 from
    /// 們他 and leads). Without the manual word the toy model's favourite 我都好 is chosen; with it, it never is.
    #[test]
    fn the_mask_follows_the_order() {
        let texts = ["我們好", "我都好", "我們他"];
        let used = ["ㄨㄛˇ", "ㄇㄣ˙", "ㄏㄠˇ"];
        let manual = ManualSet::from_pairs([("我們", "ㄨㄛˇ-ㄇㄣ˙")]);
        let g = grams("們他");
        let l = ll(&texts);
        assert!(l[1] > l[0] && l[1] > l[2], "premise: the toy model likes 我都好 best {l:?}");
        let alpha = 10.0 / (l[1] - l[0].max(l[2]));
        let run = |manual: &ManualSet| {
            let j = job(stretch(&texts, &[-1.0, -1.5, -2.0], &[0.0; 3], SinitLayer::Coarse, &used, manual, Some(&g)), (alpha, f64::INFINITY, 0.0));
            (j.pool_order(), j.run().picks())
        };
        assert_eq!(run(&none()), (vec![vec![2, 0, 1]], vec![1]), "premise: unmasked, 我都好 wins");
        let (order, picks) = run(&manual);
        assert_eq!(order, [vec![2, 0, 1]]);
        assert_ne!(picks, [1], "the masked candidate is never chosen after the reorder");
    }

    /// The learning term takes the reordered first as the anchor: 照甲 (learned, b 0.5), 趙甲, 兆甲 with 趙甲 recurring (it leads, b 0). Sure (margin 1.5
    /// against tau 1), so only a taught candidate may replace it: 照甲 is taught relative to the anchor (term EPS_SINIT_FINE * 0.5 = 2) and wins
    /// (-1 + 2 against 0.5); the anchor did not hold the learning, so nothing is overturned; `sinit_diag` reads the reordered lists.
    #[test]
    fn the_learning_term_follows_the_order() {
        let texts = ["照甲", "趙甲", "兆甲"];
        assert_eq!(EPS_SINIT_FINE * 0.5, 2.0);
        let g = grams("趙甲");
        let j = job(stretch(&texts, &[-1.0, -1.5, -5.0], &[0.5, 0.0, 0.0], SinitLayer::Fine, &[], &none(), Some(&g)), (0.0, 1.0, 0.0));
        assert_eq!(j.pool_order(), [vec![1, 0, 2]]);
        assert_eq!(j.sinit_weights(), [vec![0.5, 0.0, 0.0]], "the decoder's order");
        let r = j.run();
        assert_eq!(r.picks(), [0]);
        assert_eq!(r.sinit_overturned(), 0);
        let d = r.sinit_diag();
        assert!(d.len() == 1 && (d[0].0 - 1.5).abs() < 1e-12 && d[0].1 == 0.0, "(ng'[0] - ng'[1], alpha * ...) of the learned candidate at position 1: {d:?}");
    }

    /// A learned path `sinit_swap` put last (你好, b 0.5) leads after the reorder (你好 recurring). Sure: it is kept (paths index 2), nothing overturned,
    /// `sinit_diag` is its own (0, 0). Never sure with alpha favouring 我好 (paths[0], b 0; the coarse layer adds no term): 我好 is chosen and the
    /// learned anchor is overturned.
    #[test]
    fn a_swapped_in_learned_path_that_leads_is_the_anchor() {
        let texts = ["我好", "他去", "你好"];
        let g = grams("你好");
        let make = |params| job(stretch(&texts, &[-1.0, -2.0, -2.5], &[0.0, 0.0, 0.5], SinitLayer::Coarse, &[], &none(), Some(&g)), params);
        let j = make((0.0, 0.4, 0.0));
        assert_eq!(j.pool_order(), [vec![2, 0, 1]]);
        let r = j.run();
        assert_eq!((r.picks(), r.sinit_overturned(), r.sinit_diag()), (vec![2], 0, vec![(0.0, 0.0)]));
        let l = ll(&texts);
        assert!(l[0] != l[2], "premise: the toy model tells 我好 from 你好 {l:?}");
        let alpha = 10.0 / (l[0] - l[2]);
        assert!((-1.0 + alpha * l[0]) > (-2.0 + alpha * l[1]), "premise: 我好 beats 他去 too");
        let r = make((alpha, f64::INFINITY, 0.0)).run();
        assert_eq!((r.picks(), r.sinit_overturned()), (vec![0], 1));
        let d = r.sinit_diag();
        assert!(d.len() == 1 && d[0].0 == 0.0 && d[0].1 == 0.0, "the anchor is the learned candidate: {d:?}");
    }

    /// A small model error (a candidate over its context: `TooLong`) keeps paths[0], the decoder's first, even when the pool was reordered.
    #[test]
    fn a_small_model_error_keeps_the_decoders_first() {
        let long = "丙".repeat(toy().ctx() + 1);
        let texts = ["甲乙", long.as_str()];
        let j = job(stretch(&texts, &[-1.0, -2.0], &[0.0; 2], SinitLayer::Coarse, &[], &none(), Some(&grams("丙丙"))), (0.0, f64::INFINITY, 0.0));
        assert_eq!(j.pool_order(), [vec![1, 0]], "premise: the long candidate leads");
        assert_eq!(j.run().picks(), [0]);
    }

    /// The decoder's first 我們好 holds the manual word 我們; 我都好 does not and would lead on its recurring 我都: the pool is not reordered, and the job
    /// chooses as the job without the set does.
    #[test]
    fn the_weight_never_puts_a_masked_candidate_first() {
        let texts = ["我們好", "我都好", "我們他"];
        let used = ["ㄨㄛˇ", "ㄇㄣ˙", "ㄏㄠˇ"];
        let manual = ManualSet::from_pairs([("我們", "ㄨㄛˇ-ㄇㄣ˙")]);
        let g = grams("我都");
        let ng = [-1.0, -1.5, -2.0];
        let unmasked = job(stretch(&texts, &ng, &[0.0; 3], SinitLayer::Coarse, &used, &none(), Some(&g)), (0.5, 2.0, 0.0));
        assert_eq!(unmasked.pool_order(), [vec![1, 0, 2]], "premise: without the manual word 我都好 would lead");
        for params in [(0.5, 2.0, 0.0), (5.0, f64::INFINITY, 0.0), (-5.0, f64::INFINITY, 0.0)] {
            let with = job(stretch(&texts, &ng, &[0.0; 3], SinitLayer::Coarse, &used, &manual, Some(&g)), params);
            let without = job(stretch(&texts, &ng, &[0.0; 3], SinitLayer::Coarse, &used, &manual, None), params);
            assert_eq!(with.pool_order(), [Vec::<usize>::new()]);
            assert_eq!(with.run().picks(), without.run().picks(), "{params:?}");
        }
    }

    /// Two stretches: the first one's choice is the second one's key (`context_key` of the text before it). Stretch 1 is 我們 / 你好 (n-gram -1, -2; 你好
    /// recurs and leads with the weight), stretch 2 is 人去 / 的嗎 (no recurring pair, tied n-gram scores). Never sure, alpha 1, delta 0: with the weight
    /// stretch 1 keeps 你好 (paths 1), its key 你好 makes the toy model prefer 人去 (paths 0); without it stretch 1 keeps 我們 (paths 0) and the key 我們
    /// makes it prefer 的嗎 (paths 1). `apply_rerank` splices the paths indices right to left into an engine whose path holds the decoder's first words.
    #[test]
    fn the_first_stretchs_reordered_choice_is_the_second_ones_key() {
        let toy = toy();
        let ll = |k: &str, t: &str| toy.ll_many(&[(k, t)]).unwrap()[0];
        assert!(ll("我們", "的嗎") > ll("我們", "人去") && ll("你好", "人去") > ll("你好", "的嗎"), "premise: the key flips the toy model's choice");
        let run = |g: Option<&RecurGrams>| {
            let mut e = Engine::with_lexicon(Arc::new(Lexicon::parse("ㄅㄚ 爸 -1.0\n").unwrap()), Layout::Standard);
            let word = |w: &str| PathWord { word: w.to_string(), lp: 0.0, sinit: false, is_punct: false, delta: 0.0, syllables: 2, mixed: false };
            e.path = vec![word("我們"), word("人去")];
            e.display = "我們人去".to_string();
            let mut s1 = stretch(&["我們", "你好"], &[-1.0, -2.0], &[0.0; 2], SinitLayer::Coarse, &[], &none(), g);
            let mut s2 = stretch(&["人去", "的嗎"], &[-1.0, -1.0], &[0.0; 2], SinitLayer::Coarse, &[], &none(), g);
            (s1.at, s2.at) = (0, 1);
            let mut j = job(s1, (1.0, f64::INFINITY, 0.0));
            j.stretches.push(s2);
            j.generation = e.generation;
            let (orders, r) = (j.pool_order(), j.run());
            let (picks, keys) = (r.picks(), r.keys());
            let shown = e.apply_rerank(r).unwrap().map(|o| o.preedit);
            (orders, picks, keys, shown, e.display.clone())
        };
        let g = grams("你好");
        let (orders, picks, keys, shown, display) = run(Some(&g));
        assert_eq!(orders, [vec![1, 0], vec![]], "only stretch 1 is reordered");
        assert_eq!((picks, keys), (vec![1, 0], vec![SENTINEL.to_string(), "你好".to_string()]));
        assert_eq!((shown.as_deref(), display.as_str()), (Some("你好人去"), "你好人去"));
        let (orders, picks, keys, shown, display) = run(None);
        assert_eq!(orders, [Vec::<usize>::new(), vec![]]);
        assert_eq!((picks, keys), (vec![0, 1], vec![SENTINEL.to_string(), "我們".to_string()]), "premise: without the weight both stretches choose otherwise");
        assert_eq!((shown.as_deref(), display.as_str()), (Some("我們的嗎"), "我們的嗎"));
    }

    /// docs/spec/privacy.md §5.2: the context recurrence set never goes into a rerank job, only the numbers made from it (`Stretch::bonus`, `order`). The
    /// patterns name every field of `RerankJob` and `Stretch` with its type, so adding a field (a `RecurGrams`, a pointer to one, its length) stops compiling
    /// here until this list and the privacy rule are read again.
    #[test]
    fn a_job_holds_no_recurrence_set() {
        fn job_fields(j: RerankJob) {
            // `pool` is a reference to the process's thread pool (docs/spec/semantic-rerank.md §2.4): it holds no text of any kind.
            let RerankJob { generation, model, params, colloquial, level, eps_sinit, left, stretches, pool, pending, tray } = j;
            let _: (
                u64,
                Arc<TinyLm>,
                (f64, f64, f64),
                Option<Arc<Colloquial>>,
                RerankLevel,
                f64,
                String,
                Vec<Stretch>,
                Option<&'static crate::tinylm::rowpool::Pool>,
            ) = (generation, model, params, colloquial, level, eps_sinit, left, stretches, pool);
            // `pending` counts the job in its model; it holds the model and a flag, no text.
            let _: crate::tinylm::RerankPending = pending;
            // `tray` holds the keys and candidates of earlier jobs of the same composition, no pair of the recurrence set.
            let _: Option<Arc<ScoreTray>> = tray;
        }
        fn stretch_fields(s: Stretch) {
            let Stretch { at, paths, ng, bonus, order, masked, broken_curated, b, layer, gap, omit_eos } = s;
            let _: (usize, Vec<Vec<JobWord>>, Vec<f64>, Vec<f64>, Vec<usize>, Vec<bool>, Vec<u16>, Vec<f64>, SinitLayer, String, bool) =
                (at, paths, ng, bonus, order, masked, broken_curated, b, layer, gap, omit_eos);
        }
        let _ = (job_fields, stretch_fields);
    }

    /// The mask's base is the decoder's first D (我們他去, holds the manual word 我們), not the reordered first R (我們你好, holds 我們 and the manual word
    /// 你好, which D does not): D is not masked, and when D's fused score beats R's by delta D is chosen. A mask made with R as the base (the exploration
    /// patch's) masks D, so this test fails for it.
    #[test]
    fn the_mask_is_made_with_the_decoders_first() {
        let (d, r) = ("我們他去", "我們你好");
        let used = ["ㄨㄛˇ", "ㄇㄣ˙", "ㄋㄧˇ", "ㄏㄠˇ"];
        let manual = ManualSet::from_pairs([("我們", "ㄨㄛˇ-ㄇㄣ˙"), ("你好", "ㄋㄧˇ-ㄏㄠˇ")]);
        let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(crate::tinylm::manual_mask(&strs(&used), &[r, d], &manual), [false, true], "premise: with R as the base D is masked");
        let l = ll(&[d, r]);
        assert!(l[0] != l[1], "premise: the toy model tells D from R {l:?}");
        // R leads by 1 after its gain of 2; D's fused score beats it by 9 >= delta 0.5.
        let alpha = 10.0 / (l[0] - l[1]);
        let j = job(stretch(&[d, r], &[-1.0, -2.0], &[0.0; 2], SinitLayer::Coarse, &used, &manual, Some(&grams("你好"))), (alpha, f64::INFINITY, 0.5));
        assert_eq!(j.pool_order(), [vec![1, 0]]);
        assert_eq!(j.stretches[0].masked, [false, false], "D is not masked");
        assert_eq!(j.run().picks(), [0], "D is chosen");
    }

    /// When `pool_order` reorders the pool so `view[0]` (paths[1]) becomes the rerank anchor, `stretch_broken_curated`
    /// computes `broken_curated_counts` using `view[0]`'s word segmentation as the anchor (`broken_curated[view[0]] == 0`)
    /// and penalizes `paths[0]` if `paths[0]` splits a curated span present in `view[0]`.
    #[test]
    fn broken_curated_uses_reordered_view0_as_anchor() {
        let mut lm_bytes = b"SJLM0001".to_vec();
        lm_bytes.extend(4u32.to_le_bytes());
        lm_bytes.extend(10u64.to_le_bytes());
        lm_bytes.extend(4u64.to_le_bytes());
        lm_bytes.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            lm_bytes.extend((w.len() as u16).to_le_bytes());
            lm_bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            lm_bytes.extend(u.to_le_bytes());
        }
        lm_bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            lm_bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            lm_bytes.extend(o.to_le_bytes());
        }
        lm_bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            lm_bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        let lm = Lm::parse(&lm_bytes).unwrap();
        let lex = Arc::new(
            Lexicon::parse("ㄋㄧˇ 你 -2.0\nㄏㄠˇ 好 -2.0\nㄋㄧˇ-ㄏㄠˇ 你好 -2.0\nㄨㄛˇ 我 -2.0\nㄨㄛˇ-ㄏㄠˇ 我好 -2.0\n").unwrap(),
        );
        let mut cap = crate::lm::CapMask::new(&lex);
        let colloq: HashSet<&str> = HashSet::new();
        cap.feed_line(&lex, &colloq, "ㄋㄧˇ-ㄏㄠˇ\t你好\t-2.0\tslang", false);
        cap.feed_line(&lex, &colloq, "ㄨㄛˇ-ㄏㄠˇ\t我好\t-2.0\tslang", false);
        let core = Arc::new(crate::lm::CappedCore::with_word_masks(&lex, &cap, &lm, None));
        let capped = CappedLexicon::layered(lex, core, &lm, None).unwrap();

        let l = ll(&["你好", "我好"]);
        assert!((l[0] - l[1]).abs() > 0.05, "premise: toy model clearly distinguishes 你好 and 我好 {l:?}");
        // Pick `split_surf` (higher LL, paths[0], segmented as 2 single chars) and `cur_word` (lower LL, paths[1], curated 2-char word).
        let (split_words, split_surf, cur_words, cur_surf) = if l[0] > l[1] {
            (["你", "好"], "你好", "我好", "我好")
        } else {
            (["我", "好"], "我好", "你好", "你好")
        };
        let (ll_split, ll_cur) = (l[0].max(l[1]), l[0].min(l[1]));
        let ng = [-1.0, -2.0];
        let g = grams(cur_surf);
        let (_, bonus, order) = pool_lists(&[split_surf, cur_surf], &ng, Vec::new, (&none(), true), Some(&g), None);
        assert_eq!(order, vec![1, 0], "premise: {cur_surf} (paths[1]) leads after pool_order");

        let word_paths = vec![split_words.to_vec(), vec![cur_words]];
        let bc = stretch_broken_curated(&word_paths, &order, &capped);
        assert_eq!(bc, vec![1, 0], "decoder-order broken_curated: view[0]=paths[1] has 0, paths[0] splits {cur_words} so 1");

        // Choose alpha so split_surf beats cur_surf by ~1.0 without GAMMA_SPLIT (gain 2.0 > ng' gap 1.0),
        // but loses by ~2.0 once GAMMA_SPLIT = 3.0 is subtracted (2.0 - 1.0 - 3.0 = -2.0 < 0).
        let alpha = 2.0 / (ll_split - ll_cur);
        let mut s_no_pen = stretch(&[split_surf, cur_surf], &ng, &[0.0, 0.0], SinitLayer::Coarse, &[], &none(), Some(&g));
        s_no_pen.paths = vec![
            split_words.iter().map(|&w| (w.into(), 0.0, 0.0, 1, false, false)).collect(),
            vec![(cur_words.into(), 0.0, 0.0, 2, false, false)],
        ];
        assert_eq!(s_no_pen.bonus, bonus);
        assert_eq!(job(s_no_pen, (alpha, f64::INFINITY, 0.0)).run().picks(), [0], "premise: without penalty, paths[0] overturns view[0]");

        let mut s_with_pen = stretch(&[split_surf, cur_surf], &ng, &[0.0, 0.0], SinitLayer::Coarse, &[], &none(), Some(&g));
        s_with_pen.paths = vec![
            split_words.iter().map(|&w| (w.into(), 0.0, 0.0, 1, false, false)).collect(),
            vec![(cur_words.into(), 0.0, 0.0, 2, false, false)],
        ];
        s_with_pen.broken_curated = bc;
        assert_eq!(job(s_with_pen, (alpha, f64::INFINITY, 0.0)).run().picks(), [1], "with broken_curated, view[0] (paths[1]) is protected");
    }
}

/// ITEM-G2 step 1 (contract item-g-lexicon-mmap §3.3): the bytes of every `Core` field of the shipped core, and whether the engine of
/// `pack_switch_bench memory` (mask 29, the models, the rerank on) has built the fuzzy tables. Prints only.
#[cfg(test)]
mod core_size {
    use super::*;

    fn map_bytes<V>(m: &HashMap<String, V>) -> usize {
        // hashbrown: buckets = next power of two of len·8/7 (at least 4), one control byte each plus 16; the keys' heap bytes.
        let buckets = if m.is_empty() { 0 } else { (m.capacity() * 8 / 7).next_power_of_two().max(4) };
        buckets * (std::mem::size_of::<(String, V)>() + 1) + 16 + m.keys().map(|k| k.capacity()).sum::<usize>()
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "loads the models")]
    fn the_core_fields_of_the_shipped_data() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let (dir, packs, lm) = (root.join("data/lexicon"), root.join("data/packs"), root.join("data/lm"));
        let mut e = Engine::new_with_packs(&dir, Layout::Standard, Some((&packs, 29))).unwrap();
        e.load_lm(&lm.join("bigram.sjlm")).unwrap();
        e.load_tinylm(&lm.join("tinylm.sjtl")).unwrap();
        if lm.join("colloquial.sjlm").is_file() {
            e.load_colloquial(&lm.join("colloquial.sjlm")).unwrap();
        }
        e.set_rerank(true).unwrap();
        let c = &*e.lex.core;
        let names = |v: &[String]| v.len() * 24 + v.iter().map(|s| s.capacity()).sum::<usize>();
        let manual = c.manual.iter().map(|(w, r)| 48 + w.len() * 4 + r.len() * 24 + r.iter().map(|s| s.len()).sum::<usize>()).sum::<usize>();
        let variants = c.variants.len() * std::mem::size_of::<(usize, crate::VariantRow)>()
            + c.variants.iter().map(|(_, v)| v.reading.len() * 24 + v.reading.iter().map(|s| s.capacity()).sum::<usize>() + v.less.capacity() + v.more.capacity()).sum::<usize>();
        let rows: Vec<(&str, usize, &str)> = vec![
            // len × size_of of the builder's tables (`Reading` 12 B, `Ent` 16 B, exactly allocated: `assert_allocated_exactly`), now the image's sections.
            ("words", c.words.n, "map"),
            ("by_word", c.by_word.n * 4, "map"),
            ("readings", c.readings.n * std::mem::size_of::<crate::Reading>(), "map"),
            ("ents", c.ents.n * std::mem::size_of::<crate::Ent>(), "map"),
            ("colloq", c.colloq.n * std::mem::size_of::<crate::Reading>(), "map"),
            ("overlay_bits", c.overlay_bits.n * 8, "map"),
            ("key_pool", c.key_pool.n * 4, if c.is_mapped() { "map" } else { "heap" }),
            ("syl_names", names(&c.syl_names), "heap"),
            ("syl_ids (estimate)", map_bytes(&c.syl_ids), "heap"),
            ("colloq_syls (estimate)", map_bytes(&c.colloq_syls), "heap"),
            ("manual", manual, "heap"),
            ("variants", variants, "heap"),
            ("overlay_extra", c.overlay_extra.len() * 16 + c.overlay_extra.iter().map(|s| s.len()).sum::<usize>(), "heap"),
        ];
        let mib = |b: usize| b as f64 / (1 << 20) as f64;
        for (name, b, kind) in &rows {
            println!("core-size: {name} {b} B {:.2} MiB {kind}", mib(*b));
        }
        let sum = |k: &str| rows.iter().filter(|r| r.2 == k).map(|r| r.1).sum::<usize>();
        println!("core-size: mappable {} B {:.2} MiB, heap {} B {:.2} MiB, all {:.2} MiB", sum("map"), mib(sum("map")), sum("heap"), mib(sum("heap")), mib(sum("map") + sum("heap")));
        println!("core-size: counts readings {} ents {} main_ents {} by_word {} key_pool {} syl_names {} colloq {} colloq_syls {} words {} manual {} variants {} overlay_extra {} image {}", c.readings.n, c.ents.n, c.main_ents, c.by_word.n, c.key_pool.n, c.syl_names.len(), c.colloq.n, c.colloq_syls.len(), c.words.n, c.manual.len(), c.variants.len(), c.overlay_extra.len(), c.image().len());
        // Invariant 18's self-check: whether every main entry has one character per syllable (then the check holds them to it).
        let one_per = (0..c.n_readings()).all(|r| c.range(r).all(|p| c.word(p).chars().count() == c.reading(r).key_len as usize));
        let longest = (0..c.main_ents).map(|p| c.ent(p).len).max().unwrap_or(0);
        println!("core-size: every main entry one character per syllable {one_per}, longest main word {longest} B");
        println!("core-size: tol built on the memory path (mask 29) {}", e.lex.tol.get().is_some());
    }

    /// Types the first 20 typable rows of eval/dev/user-reported.txt, each sent with Enter.
    fn type_20_sentences(e: &mut Engine, root: &std::path::Path) {
        let rows = std::fs::read_to_string(root.join("eval/dev/user-reported.txt")).unwrap();
        let typable = |row: &&str| row.rsplit('|').next().unwrap().chars().all(|c| c == ' ' || Layout::Standard.key_of_symbol(c).is_some() || Layout::Standard.key_of_tone(c).is_some());
        let rows: Vec<&str> = rows.lines().filter(typable).take(20).collect();
        assert_eq!(rows.len(), 20);
        for row in rows {
            for syl in row.rsplit('|').next().unwrap().split(' ') {
                let tone = syl.chars().find(|c| "ˊˇˋ˙".contains(*c));
                for c in syl.chars().filter(|c| !"ˊˇˋ˙".contains(*c)) {
                    e.key(Key::ch(Layout::Standard.key_of_symbol(c).unwrap(), 0)).unwrap();
                }
                e.key(tone.map_or(Key::new(KeyKind::Space), |t| Key::ch(Layout::Standard.key_of_tone(t).unwrap(), 0))).unwrap();
            }
            e.key(Key::new(KeyKind::Enter)).unwrap();
        }
    }

    /// Step 0 of the capped-core mapping (docs/spec/prediction-index-binary.md §9): the bytes of every field of the capped core of the shipped
    /// data and of the core's part of the digits layer's legal tails after 20 typed sentences, the `CapMask` `load_lm` builds to cap it (built
    /// again here: it is dropped when the cap is done), and how many capped scores are not finite.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "loads the models")]
    fn the_capped_core_fields_of_the_shipped_data() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let (dir, packs, lm) = (root.join("data/lexicon"), root.join("data/packs"), root.join("data/lm"));
        let mut e = Engine::new_with_packs(&dir, Layout::Standard, Some((&packs, 29))).unwrap();
        e.load_lm(&lm.join("bigram.sjlm")).unwrap();
        type_20_sentences(&mut e, &root);
        let st = e.lm.as_ref().unwrap();
        let mib = |b: usize| b as f64 / (1 << 20) as f64;
        let (rows, n, not_finite) = st.capped.core().field_bytes();
        for (name, b, kind) in &rows {
            println!("capped-core-size: {name} {b} B {:.2} MiB {kind}", mib(*b));
        }
        let cap = stream_capping_word_bits(&e.lex.core_view(), &dir).unwrap();
        let extra = cap.extra.capacity() * 25 + cap.extra.iter().map(|s| s.capacity()).sum::<usize>();
        println!("capped-core-size: CapMask.bits {} B {:.2} MiB heap (load time only)", cap.bits.capacity() * 8, mib(cap.bits.capacity() * 8));
        println!("capped-core-size: CapMask.extra {extra} B {:.2} MiB heap (load time only; {} words)", mib(extra), cap.extra.len());
        println!("capped-core-size: counts ents {n} scores not finite {not_finite} (lexicon {}, capped {})", e.lexicon_source(), e.capped_source());
        assert_eq!(not_finite, 0, "a capped score that is NaN or infinite");
    }

    /// Step 0 of mapping the digit table and the model's two built tables (MAP-3 §1): after 20 typed sentences on the engine of
    /// `pack_switch_bench memory` (mask 29, the models, the rerank on), the bytes of `voff` and `ctx_back` of the main model and of the
    /// colloquial table's, of every section of the digit table and of the English-or-Zhuyin table, and of the English follower table when the
    /// data has one; and how many back-off weights are NaN or infinite (none: the mapped file compares them by their bits).
    #[test]
    #[cfg_attr(debug_assertions, ignore = "loads the models")]
    fn the_digit_table_and_model_index_fields_of_the_shipped_data() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let (dir, packs, lm) = (root.join("data/lexicon"), root.join("data/packs"), root.join("data/lm"));
        let mut e = Engine::new_with_packs(&dir, Layout::Standard, Some((&packs, 29))).unwrap();
        e.load_lm(&lm.join("bigram.sjlm")).unwrap();
        e.load_tinylm(&lm.join("tinylm.sjtl")).unwrap();
        if lm.join("colloquial.sjlm").is_file() {
            e.load_colloquial(&lm.join("colloquial.sjlm")).unwrap();
        }
        e.set_rerank(true).unwrap();
        type_20_sentences(&mut e, &root);
        let mib = |b: usize| b as f64 / (1 << 20) as f64;
        let mut not_finite = 0;
        let mut both = 0;
        let mut models = vec![("bigram.sjlm", &*e.lm.as_ref().unwrap().lm)];
        if let Some(co) = e.colloquial.as_ref() {
            models.push(("colloquial.sjlm", co.table().lm()));
        }
        for (file, m) in models {
            let (rows, bad) = m.index_bytes();
            for (name, b) in rows {
                println!("map3-size: {file} {name} {b} B {:.2} MiB heap", mib(b));
            }
            let sum = rows.iter().map(|r| r.1).sum::<usize>();
            println!("map3-size: {file} voff+ctx_back {sum} B {:.2} MiB on the heap (index source {}); ctx_back not finite {bad}", mib(sum), m.index_source());
            not_finite += bad;
            if file == "bigram.sjlm" {
                both += sum;
            }
        }
        let table = |name: &str, rows: Option<(&'static str, Vec<(&'static str, usize, usize)>)>| {
            let Some((kind, rows)) = rows else {
                println!("map3-size: {name} not loaded");
                return 0;
            };
            for (sec, b, n) in &rows {
                println!("map3-size: {name} {sec} {b} B {:.2} MiB {kind} ({n} elements)", mib(*b));
            }
            let sum = rows.iter().map(|r| r.1).sum::<usize>();
            println!("map3-size: {name} all sections {sum} B {:.2} MiB ({kind})", mib(sum));
            sum
        };
        let digits = table("digits.tsv", e.digit_table.as_ref().map(|t| (if t.source() == "mmap" { "mmap" } else { "heap" }, t.field_bytes())));
        table("english.tsv", e.auto_table.as_ref().map(|t| ("heap", t.field_bytes())));
        if let Some(t) = e.auto_table.as_ref() {
            println!("map3-size: english.tsv source={}", t.source());
        }
        match e.en_table.as_ref().map(|t| t.heap_bytes()) {
            Some((b, words, rows)) => println!("map3-size: english-next.tsv (estimate) {b} B {:.2} MiB heap ({words} English words, {rows} rows)", mib(b)),
            None => println!("map3-size: english-next.tsv not loaded (no such file in the data folder: {})", !dir.join("english-next.tsv").exists()),
        }
        println!("map3-size: digit table + the main model's voff and ctx_back {} B {:.2} MiB (lexicon {}, capped {})", digits + both, mib(digits + both), e.lexicon_source(), e.capped_source());
        assert_eq!(not_finite, 0, "a back-off weight that is NaN or infinite");
    }

    /// Step 0 of the predidx contract: the bytes of every field of the core's part of the prediction index on the shipped data, the `words`
    /// cache after 20 typed sentences, and how many (reading, word) pairs the always-on lexicon holds more than once.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "loads the models")]
    fn the_index_core_fields_of_the_shipped_data() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let (dir, packs, lm) = (root.join("data/lexicon"), root.join("data/packs"), root.join("data/lm"));
        let mut e = Engine::new_with_packs(&dir, Layout::Standard, Some((&packs, 29))).unwrap();
        e.load_lm(&lm.join("bigram.sjlm")).unwrap();
        type_20_sentences(&mut e, &root);
        let st = e.lm.as_ref().unwrap();
        let idx = st.capped.predict_index(&st.lm);
        let mib = |b: usize| b as f64 / (1 << 20) as f64;
        let fields = idx.field_bytes();
        for (name, b, _) in &fields {
            println!("index-core-size: {name} {b} B {:.2} MiB", mib(*b));
        }
        let mapped: usize = fields.iter().filter(|f| ["ents", "rd_to_lex"].contains(&f.0)).map(|f| f.1).sum();
        let (ents, rds, prefixes) = idx.field_counts();
        println!("index-core-size: ents+rd_to_lex {mapped} B {:.2} MiB; counts ents {ents} rd_to_lex {rds} prefixes {prefixes}", mib(mapped));
        for (part, rows) in ["core", "layer"].into_iter().zip(idx.order_bytes()) {
            for (name, b) in &rows {
                println!("reading-order-size: {part}, {name} {b} B {:.2} MiB", mib(*b));
            }
            let sum: usize = rows.iter().map(|x| x.1).sum();
            println!("reading-order-size: {part} {sum} B {:.2} MiB on the heap", mib(sum));
            assert!(part == "layer" || sum <= 400 << 10, "contract pred-index-2: the core's part keeps at most 0.4 MiB");
        }
        let c = &*e.lex.core;
        let mut dup = 0usize;
        for r in 0..c.n_readings() {
            let mut w: Vec<crate::WordBuf<'_>> = c.range(r).map(|p| c.word(p)).collect();
            let n = w.len();
            w.sort_unstable();
            w.dedup();
            dup += n - w.len();
        }
        println!("index-core-size: (reading, word) pairs listed more than once in the always-on lexicon {dup} (source {})", e.lexicon_source());
    }

    #[test]
    fn flypy_apply_rerank_syncs_candidates_and_space_commits_reranked_text() {
        let mut lm_bytes = b"SJLM0001".to_vec();
        lm_bytes.extend(4u32.to_le_bytes());
        lm_bytes.extend(10u64.to_le_bytes());
        lm_bytes.extend(4u64.to_le_bytes());
        lm_bytes.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            lm_bytes.extend((w.len() as u16).to_le_bytes());
            lm_bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            lm_bytes.extend(u.to_le_bytes());
        }
        lm_bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            lm_bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            lm_bytes.extend(o.to_le_bytes());
        }
        lm_bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            lm_bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        let lm = Arc::new(Lm::parse(&lm_bytes).unwrap());

        let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.8
ㄋㄧˋ-ㄏㄠˋ 匿號 -2.5
";
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        let mut e = Engine::with_lexicon(lex, Layout::Flypy);
        e.set_lm(lm, capped);
        e.set_demote(false).unwrap();

        for ch in ['n', 'i', 'h', 'k'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        assert_eq!(e.shown().0, "你好");

        // Simulate partial cand_meta[0].span_len < total_span to confirm unconditional candidate sync.
        e.flypy.cand_meta[0].is_whole_sentence = false;
        e.flypy.cand_meta[0].span_len = 1;

        let res = RerankResult {
            generation: e.generation,
            choices: vec![Choice {
                at: 0,
                expect: vec!["你好".to_string()],
                pick: 1,
                words: vec![("匿號".to_string(), -2.5, 0.0, 2, false, false)],
                overturned: false,
                sinit_diag: None,
                key: String::new(),
            }],
        };
        let applied = e.apply_rerank(res).unwrap().expect("rerank applies on page 0 item 0");
        assert_eq!(applied.preedit, "匿號");
        assert_eq!(applied.selected, Some(0));
        assert_eq!(applied.candidates.first().map(String::as_str), Some("匿號"));
        assert_eq!(applied.candidates.iter().filter(|w| w.as_str() == "匿號").count(), 1);
        assert!(applied.candidates[1..].iter().any(|w| w == "你好"));

        let committed = e.key(Key::new(KeyKind::Space)).unwrap();
        assert_eq!(committed.commit, "匿號");
        assert!(committed.preedit.is_empty());
    }

    #[test]
    fn flypy_rerank_respects_demote_flag() {
        let mut lm_bytes = b"SJLM0001".to_vec();
        lm_bytes.extend(4u32.to_le_bytes());
        lm_bytes.extend(10u64.to_le_bytes());
        lm_bytes.extend(4u64.to_le_bytes());
        lm_bytes.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            lm_bytes.extend((w.len() as u16).to_le_bytes());
            lm_bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            lm_bytes.extend(u.to_le_bytes());
        }
        lm_bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            lm_bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            lm_bytes.extend(o.to_le_bytes());
        }
        lm_bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            lm_bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        let lm = Arc::new(Lm::parse(&lm_bytes).unwrap());
        let lex_text = "\
ㄋㄧˇ 你 -1.5
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.8
ㄋㄧˋ-ㄏㄠˋ 匿號 -2.5
";
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        let toy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl");
        let tinylm = Arc::new(TinyLm::parse(&std::fs::read(toy_path).unwrap()).unwrap());

        let mut e = Engine::with_lexicon(lex, Layout::Flypy);
        e.set_lm(lm, capped);
        e.tinylm = Some(tinylm);
        e.set_rerank(true).unwrap();

        e.set_demote(false).unwrap();
        for ch in ['n', 'i', 'h', 'k'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        assert!(e.take_rerank_job().is_none(), "demotion off must suppress Flypy rerank job");

        e.set_demote(true).unwrap();
        assert!(e.take_rerank_job().is_some(), "demotion on creates Flypy rerank job");
    }

    #[test]
    fn flypy_rerank_applies_two_pass_sinit_learning() {
        let mut lm_bytes = b"SJLM0001".to_vec();
        lm_bytes.extend(4u32.to_le_bytes());
        lm_bytes.extend(10u64.to_le_bytes());
        lm_bytes.extend(4u64.to_le_bytes());
        lm_bytes.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            lm_bytes.extend((w.len() as u16).to_le_bytes());
            lm_bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            lm_bytes.extend(u.to_le_bytes());
        }
        lm_bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            lm_bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            lm_bytes.extend(o.to_le_bytes());
        }
        lm_bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            lm_bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        let lm = Arc::new(Lm::parse(&lm_bytes).unwrap());
        // Enough 1-syllable alternatives for ㄋㄧ + ㄏㄠ so the SINIT single char "霓" falls outside
        // the unlifted TOPK pool and must be swapped in by the second pass.
        let lex_text = "\
ㄋㄧˇ 你 -1.0
ㄋㄧˋ 逆 -1.1
ㄋㄧˊ 尼 -1.2
ㄋㄧ 妮 -1.3
ㄋㄧˇ 擬 -1.4
ㄋㄧˋ 匿 -1.5
ㄋㄧˊ 泥 -1.6
ㄋㄧˇ 妳 -1.7
ㄋㄧˋ 膩 -1.8
ㄋㄧˊ 霓 -4.5
ㄏㄠˇ 好 -1.0
ㄇㄚ 嗎 -1.0
";
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        let toy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl");
        let tinylm = Arc::new(TinyLm::parse(&std::fs::read(toy_path).unwrap()).unwrap());

        let mut e = Engine::with_lexicon(lex, Layout::Flypy);
        e.set_lm(lm, capped);
        e.tinylm = Some(tinylm);
        e.set_rerank(true).unwrap();
        e.set_demote(true).unwrap();
        e.set_learning(true);
        e.set_today(Some(100));

        // Teach sentence-start single char "霓" under fine (`^>ㄏㄠˇ\u{1f}ㄇㄚ\u{1f}$`),
        // mid (`^>ㄏㄠˇ\u{1f}ㄇㄚ`), and coarse (`^>ㄏㄠˇ`) keys.
        let coarse = crate::learn::record_key("^".to_string(), Some("ㄏㄠˇ"));
        assert_eq!(e.learner.teach(&coarse, &["ㄋㄧˊ".into()], "霓", "你", 100).len(), 1);
        let mid = crate::learn::mid_key(Some("ㄏㄠˇ"), Some("ㄇㄚ")).unwrap();
        assert_eq!(e.learner.teach(&mid, &["ㄋㄧˊ".into()], "霓", "你", 100).len(), 1);
        let fine = crate::learn::fine_key(Some("ㄏㄠˇ"), Some("ㄇㄚ"), None).unwrap();
        assert_eq!(e.learner.teach(&fine, &["ㄋㄧˊ".into()], "霓", "你", 100).len(), 1);

        for ch in ['n', 'i', 'h', 'k', 'm', 'a'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        let stats = e.sinit_stats();
        assert_eq!(stats.stretches, 1);
        assert_eq!(stats.swaps, 1);
        let job = e.take_rerank_job().expect("Flypy SINIT rerank job created");
        assert_eq!(job.stretches[0].layer, SinitLayer::Fine);
        let cands = job.candidates();
        assert_ne!(cands[0][0], "霓好嗎", "pool[0] stays the unlifted n-gram first");
        let idx = cands[0].iter().position(|w| w == "霓好嗎").expect("learned path swapped into pool");
        let weights = job.sinit_weights();
        assert!(weights[0][idx] > 0.0, "swapped candidate gets non-zero SINIT weight b");
    }

    /// A trial puts back every field it changes, the generation included: else a correction in the shell's hands would be thrown away.
    #[test]
    fn a_trial_puts_everything_back() {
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
        let lm = Arc::new(Lm::parse(&b).unwrap());
        let lex = Arc::new(Lexicon::parse("ㄋㄧˇ 你 -2.5\nㄋㄧˇ 擬 -2.6\nㄏㄠˇ 好 -2.5\nㄏㄠˇ 郝 -2.6\nㄋㄧˇ-ㄏㄠˇ 你好 -3.0\nㄋㄧˇ-ㄏㄠˇ 擬好 -3.1\n").unwrap());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        let toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl");
        let mut e = Engine::with_lexicon(lex, Layout::Standard);
        e.set_lm(lm, capped);
        e.tinylm = Some(Arc::new(TinyLm::parse(&std::fs::read(toy).unwrap()).unwrap()));
        e.set_rerank(true).unwrap();
        e.set_demote(true).unwrap();
        for n in [1, 40] {
            e.reset(ResetMode::Discard);
            "su3cl3".repeat(n).chars().for_each(|c| drop(e.key(Key::ch(c, 0)).unwrap()));
            assert_eq!((e.rerank_job.is_some(), e.zhuyin_caches.is_empty()), (true, false), "premise: {n}");
            // Not what a trial leaves there.
            (e.guard_skips, e.fuzzy_skips, e.sinit.stretches, e.forgot, e.as_typed) = (7, 8, 9, vec![(0, 1)], vec![(0, "ㄋㄧˊ".to_string())]);
            let state = |e: &Engine| {
                let fixed: Vec<_> = e.fixed.iter().map(|f| (f.start, f.end, f.word.clone(), f.frozen)).collect();
                let path: Vec<_> = e.path.iter().map(|p| (p.word.clone(), p.lp.to_bits(), p.syllables)).collect();
                let job = e.rerank_job.as_ref().map(|j| (j.generation, j.candidates()));
                // The kept decode itself, not one like it: the next key goes on from there.
                ((e.syls.clone(), e.as_typed.clone()), e.cursor, fixed, path, (e.display.clone(), e.free.clone(), e.forgot.clone()), (e.generation, job, e.zhuyin_caches.as_ptr(), e.lift_caches.len()), (e.guard_skips, e.fuzzy_skips, e.sinit))
            };
            let before = state(&e);
            let decodes = e.decodes;
            let found = e.trial(|e| {
                e.cap_snapshot();
                e.fixed.retain(|f| f.frozen);
                e.as_typed.clear();
                e.syls.push("ㄋㄧˇ".to_string());
                e.cursor = e.syls.len();
                e.refresh().unwrap();
                (e.lift_caches.resize_with(3, Default::default), e.display.clone()).1
            });
            assert!(found.ends_with("你") && e.decodes > decodes, "the trial decodes, and is counted: {n}");
            assert!(state(&e) == before, "after {n}");
        }
    }

    #[test]
    fn pinyin_async_rerank_promotes_index_ge_4_and_preserves_sentence_data_and_guards() {
        let mut lm_bytes = b"SJLM0001".to_vec();
        lm_bytes.extend(4u32.to_le_bytes());
        lm_bytes.extend(10u64.to_le_bytes());
        lm_bytes.extend(4u64.to_le_bytes());
        lm_bytes.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            lm_bytes.extend((w.len() as u16).to_le_bytes());
            lm_bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            lm_bytes.extend(u.to_le_bytes());
        }
        lm_bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            lm_bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            lm_bytes.extend(o.to_le_bytes());
        }
        lm_bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            lm_bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            lm_bytes.extend(c.to_le_bytes());
        }
        let lm = Arc::new(Lm::parse(&lm_bytes).unwrap());
        let lex_text = "\
ㄋㄧˇ-ㄏㄠˇ 你好 -1.0
ㄋㄧˇ-ㄏㄠˇ 擬好 -1.2
ㄋㄧˋ-ㄏㄠˋ 匿號 -1.4
ㄋㄧˊ-ㄏㄠˊ 泥嚎 -1.6
ㄋㄧˇ-ㄏㄠˊ 你豪 -1.8
ㄋㄧˊ-ㄏㄠˇ 妮好 -2.0
ㄋㄧˊ-ㄏㄠˇ 霓好 -2.2
ㄋㄧˇ 你 -2.5
ㄏㄠˇ 好 -2.5
";
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = Arc::new(CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap());
        let toy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl");
        let tinylm = Arc::new(TinyLm::parse(&std::fs::read(toy_path).unwrap()).unwrap());

        let mut e = Engine::with_lexicon(lex, Layout::Pinyin);
        e.set_lm(lm, capped);
        e.tinylm = Some(tinylm);
        e.set_rerank(true).unwrap();
        e.set_demote(true).unwrap();
        e.set_learning(true);
        e.set_today(Some(20_000));

        for ch in ['n', 'i', 'h', 'a', 'o'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        assert!(e.pinyin.rerank_pool.len() >= 6, "expected >= 6 candidates in rerank_pool, got {}", e.pinyin.rerank_pool.len());
        let job = e.take_rerank_job().expect("Pinyin async RerankJob created");
        let gen = job.generation;
        let expect: Vec<String> = e.path.iter().map(|p| p.word.clone()).collect();
        let target_idx = 5usize; // >= PINYIN_SENTENCES (4)
        let target_text = e.pinyin.rerank_pool[target_idx].0.clone();
        let target_words: Vec<JobWord> = e.pinyin.rerank_pool[target_idx]
            .1
            .words
            .iter()
            .map(|pw| (pw.word.clone(), pw.lp, pw.delta, pw.syllables, false, false))
            .collect();

        // Expanded horizontal grid at sel == 0 rejects apply_rerank cleanly.
        e.key(Key::new(KeyKind::Down)).unwrap();
        assert!(e.pinyin.cand_expanded && e.pinyin.sel == 0);
        let expanded_res = RerankResult {
            generation: gen,
            choices: vec![Choice { at: 0, expect: expect.clone(), pick: target_idx, words: target_words.clone(), overturned: false, sinit_diag: None, key: String::new() }],
        };
        assert!(e.apply_rerank(expanded_res).unwrap().is_none(), "expanded grid must reject apply_rerank");

        // Collapse via Up at row 0, then verify moved selection (sel == 1) also rejects apply_rerank cleanly.
        e.key(Key::new(KeyKind::Up)).unwrap();
        assert!(!e.pinyin.cand_expanded && e.pinyin.sel == 0);
        e.key(Key::new(KeyKind::Right)).unwrap();
        assert!(!e.pinyin.cand_expanded && e.pinyin.sel == 1);
        let moved_res = RerankResult {
            generation: gen,
            choices: vec![Choice { at: 0, expect: expect.clone(), pick: target_idx, words: target_words.clone(), overturned: false, sinit_diag: None, key: String::new() }],
        };
        assert!(e.apply_rerank(moved_res).unwrap().is_none(), "moved selection must reject apply_rerank");

        // Stale generation rejects apply_rerank cleanly.
        e.key(Key::new(KeyKind::Left)).unwrap();
        let stale_res = RerankResult {
            generation: gen.wrapping_sub(1),
            choices: vec![Choice { at: 0, expect: expect.clone(), pick: target_idx, words: target_words.clone(), overturned: false, sinit_diag: None, key: String::new() }],
        };
        assert!(e.apply_rerank(stale_res).unwrap().is_none(), "stale generation must reject apply_rerank");

        // Valid apply_rerank promoting index 5 (>= 4) puts it at candidates[0], dedupes, and preserves SentenceData for learning diff.
        let ok_res = RerankResult {
            generation: gen,
            choices: vec![Choice { at: 0, expect: expect.clone(), pick: target_idx, words: target_words.clone(), overturned: false, sinit_diag: None, key: String::new() }],
        };
        let out = e.apply_rerank(ok_res).unwrap().expect("valid apply_rerank returns updated Output");
        assert_eq!(out.candidates[0], target_text);
        let uniq: HashSet<&String> = out.candidates.iter().collect();
        assert_eq!(uniq.len(), out.candidates.len(), "candidates must stay duplicate-free after rerank");

        // Re-applying a second result with the same generation must return None without re-rotating rerank_pool or mutating path.
        let dup_res = RerankResult {
            generation: gen,
            choices: vec![Choice { at: 0, expect, pick: target_idx, words: target_words, overturned: false, sinit_diag: None, key: String::new() }],
        };
        assert!(e.apply_rerank(dup_res).unwrap().is_none(), "duplicate apply_rerank must be SHANJIE_NO_CHANGE");
        assert_eq!(e.pinyin.rerank_pool[0].0, target_text, "duplicate apply_rerank must not re-rotate rerank_pool");

        // Picking sentence #2 after rerank diffs against promoted sentence #0 using its preserved SentenceData.
        let picked_second = out.candidates[1].clone();
        let commit = e.key(Key::ch('2', 0)).unwrap();
        assert_eq!(commit.commit, picked_second);
        assert!(
            e.learner().records().iter().any(|r| r.word == picked_second),
            "learning diff must succeed after promoting index >= 4"
        );

        // Learning guard suppresses RerankJob and increments guard_skips when boosted path is top-1.
        let skips_before = e.guard_skips();
        e.set_learn_guard(true);
        for ch in ['n', 'i', 'h', 'a', 'o'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        assert!(e.take_rerank_job().is_none(), "learn_guard must suppress RerankJob when learned path leads");
        assert!(e.guard_skips() > skips_before, "guard_skips must increment");

        // Typing a key yielding no multi-candidate sentences (or backspacing empty) invalidates any prior RerankJob.
        e.key(Key::new(KeyKind::Esc)).unwrap();
        e.set_learn_guard(false);
        for ch in ['n', 'i', 'h', 'a', 'o'] {
            e.key(Key::ch(ch, 0)).unwrap();
        }
        // Append unsegmentable letters -> < 2 sentences -> prior job invalidated.
        e.key(Key::ch('q', 0)).unwrap();
        e.key(Key::ch('q', 0)).unwrap();
        assert!(e.take_rerank_job().is_none(), "key yielding < 2 sentences must invalidate prior RerankJob");
    }

    #[test]
    fn key_of_tone_returns_none_for_layouts_without_tone_keys() {
        for mark in ['ˊ', 'ˇ', 'ˋ', '˙'] {
            assert!(Layout::Standard.key_of_tone(mark).is_some());
            assert!(Layout::Eten.key_of_tone(mark).is_some());
            assert_eq!(Layout::Flypy.key_of_tone(mark), None);
            assert_eq!(Layout::Pinyin.key_of_tone(mark), None);
        }
        assert_eq!(Layout::Standard.key_of_tone('ˇ'), Some('3'));
        assert_eq!(Layout::Standard.key_of_tone('x'), None);
    }
}

#[cfg(test)]
mod chewing_rows_tests {
    use super::*;

    /// docs/spec/keys-and-composition.md §8.3 (layout 2): the 55 rows, by their key character, in libchewing's order.
    #[test]
    fn the_table_has_55_rows_in_order_and_each_mark_finds_its_first_row() {
        let keys: Vec<char> = "0[]{}<>?!@#$%^&*()_+=`~:\"'\\/|".chars().chain('A'..='Z').collect();
        assert_eq!(CHEWING_DOWN_ROWS.len(), 55);
        assert_eq!(keys.len(), 55);
        for (row, key) in CHEWING_DOWN_ROWS.iter().zip(&keys) {
            assert_eq!(row.chars().next(), Some(*key), "{row}");
            assert!(row.chars().count() >= 2, "{row}: a key and at least one mark");
        }
        for (i, row) in CHEWING_DOWN_ROWS.iter().enumerate() {
            for mark in row.chars().skip(1) {
                let got = chewing_down_row(mark).expect("every mark of a row finds a row");
                let first = CHEWING_DOWN_ROWS.iter().position(|r| r.chars().skip(1).any(|c| c == mark)).unwrap();
                assert!(first <= i, "{mark}");
                assert_eq!(got.concat(), CHEWING_DOWN_ROWS[first].chars().skip(1).collect::<String>(), "{mark}");
            }
        }
        // The cases the research table calls out: 『 lists the `[` row, ； the `:` row, ｜ the `|` row, and a mark in no row has none.
        assert_eq!(chewing_down_row('『').unwrap().concat(), "「『《〈【〔");
        assert_eq!(chewing_down_row('；').unwrap().concat(), "：；︰﹕");
        assert_eq!(chewing_down_row('｜').unwrap().concat(), "↑↓∣∥｜︳︴");
        assert!(chewing_down_row('Ω').is_some() && chewing_down_row(' ').is_none() && chewing_down_row('0').is_none());
    }

    #[test]
    fn layout_2_cells_are_complete_for_the_standard_keyboard() {
        // 21 shifted symbol keys and 5 plain ones (the backtick is the menu), every cell a distinct key.
        assert_eq!(SHIFT_PUNCT_2.len(), 21);
        let mut keys: Vec<char> = SHIFT_PUNCT_2.iter().map(|&(c, _)| c).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 21);
        // Every shifted cell the layout 0 and 1 tables have is a cell of layout 2 (so the fall-back to them is never reached for a shifted key).
        for t in [&SHIFT_PUNCT[..], &SHIFT_PUNCT_1[..]] {
            assert!(t.iter().all(|&(c, _)| SHIFT_PUNCT_2.iter().any(|&(c2, _)| c2 == c)));
        }
        assert_eq!(full_ascii('a'), 'ａ');
        assert_eq!(full_ascii(' '), '\u{3000}');
        assert_eq!(full_ascii('~'), '～');
    }
}

#[cfg(test)]
mod map_reads_tests {
    use super::*;

    #[test]
    fn load_lm_clears_predidx_and_lmidx_errors_before_early_return() {
        let dir = std::env::temp_dir().join(format!("shanjie-load-lm-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lex_dir = dir.join("lex");
        let lm_dir = dir.join("lm");
        std::fs::create_dir_all(&lex_dir).unwrap();
        std::fs::create_dir_all(&lm_dir).unwrap();
        for (f, t) in [
            ("bopomola-data.txt", "ㄅㄚ 八 -2.0\n"),
            ("overlay-add.tsv", ""),
            ("sandhi-add.tsv", ""),
            ("names-add.tsv", ""),
            ("variant-order.tsv", ""),
            ("rerank-protect.tsv", ""),
            ("demote.tsv", ""),
        ] {
            std::fs::write(lex_dir.join(f), t).unwrap();
        }
        let sjlx = crate::lexbin::build_image(&lex_dir).unwrap();
        crate::lexbin::write_atomic(&lex_dir.join(LEXICON_BIN_FILE), &sjlx).unwrap();
        // Minimal valid bigram.sjlm (V = 3: "<s>", "</s>", "八") and matching classes.sjc.
        let mut lm_bytes = Vec::new();
        lm_bytes.extend_from_slice(b"SJLM0001");
        lm_bytes.extend_from_slice(&3u32.to_le_bytes());
        lm_bytes.extend_from_slice(&10u64.to_le_bytes());
        lm_bytes.extend_from_slice(&1u64.to_le_bytes());
        lm_bytes.extend_from_slice(&0.75f64.to_le_bytes());
        for s in ["<s>", "</s>", "八"] {
            lm_bytes.extend_from_slice(&(s.len() as u16).to_le_bytes());
            lm_bytes.extend_from_slice(s.as_bytes());
        }
        for c in [0u64, 0, 10] {
            lm_bytes.extend_from_slice(&c.to_le_bytes());
        }
        lm_bytes.extend_from_slice(&0u32.to_le_bytes()); // C = 0
        lm_bytes.extend_from_slice(&0u32.to_le_bytes()); // off[0] = 0
        lm_bytes.extend_from_slice(&0u32.to_le_bytes()); // E = 0
        let lm_path = lm_dir.join("bigram.sjlm");
        std::fs::write(&lm_path, &lm_bytes).unwrap();
        let mut cls = Vec::new();
        cls.extend_from_slice(b"SJCL0001");
        cls.extend_from_slice(&crate::eval::sha256(&lm_bytes));
        cls.extend_from_slice(&1u32.to_le_bytes()); // K = 1
        cls.extend_from_slice(&0.5f64.to_le_bytes()); // mu
        cls.extend_from_slice(&3u32.to_le_bytes()); // V = 3
        for cid in [u16::MAX, u16::MAX, 0] {
            cls.extend_from_slice(&cid.to_le_bytes());
        }
        for emit in [1.0f64, 1.0, 1.0] {
            cls.extend_from_slice(&emit.to_le_bytes());
        }
        for _ in 0..4 * 4 {
            cls.extend_from_slice(&0.25f64.to_le_bytes());
        }
        std::fs::write(lm_dir.join("classes.sjc"), &cls).unwrap();

        let mut e = Engine::new(&lex_dir, Layout::Standard).unwrap();
        // 1) Set predidx_error via a corrupt predidx-core.sjpi, then fail early in Lm::load_indexed_for_profile via bad .sjli.
        std::fs::write(lex_dir.join(PREDIDX_BIN_FILE), b"bad").unwrap();
        assert!(e.load_lm(&lm_path).is_err());
        assert_eq!(e.predidx_error(), Some(crate::predidx::PredidxError::Size));
        assert_eq!(e.lmidx_error(), None);

        std::fs::write(lm_dir.join("bigram.sjli"), b"bad").unwrap();
        assert!(e.load_lm(&lm_path).is_err());
        assert_eq!(e.predidx_error(), None, "predidx_error must be cleared before early return in Lm::load_indexed_for_profile");
        assert_eq!(e.lmidx_error(), Some(crate::lmidx::LmIdxError::Size));

        // 2) Fail early on missing model file (LmError::Io, not Index): lmidx_error must be cleared.
        assert!(e.load_lm(&lm_dir.join("missing.sjlm")).is_err());
        assert_eq!(e.predidx_error(), None);
        assert_eq!(e.lmidx_error(), None, "lmidx_error must be cleared before early return on missing model");

        // 3) Re-set predidx_error, then call load_lm on an engine with data_dir == None (early return at top of load_lm).
        let mut e_nodir = Engine::with_lexicon(e.lex.clone(), Layout::Standard);
        e_nodir.predidx_error = Some(crate::predidx::PredidxError::Hash);
        e_nodir.lmidx_error = Some(crate::lmidx::LmIdxError::Magic);
        assert!(e_nodir.load_lm(&lm_path).is_err());
        assert_eq!(e_nodir.predidx_error(), None);
        assert_eq!(e_nodir.lmidx_error(), None);

        // Release `BlockFile` handles (`FILE_SHARE_READ`) before removing the temp dir on Windows.
        drop(e_nodir);
        drop(e);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_error_display_omits_parent_directories() {
        let dir = std::env::temp_dir().join(format!("shanjie-loaderr-{}", std::process::id()));
        let parent_marker = "shanjie-secret-parent";
        let nested = dir.join(parent_marker).join("lexicon");
        std::fs::create_dir_all(&nested).unwrap();
        let Err(err_read) = load_lexicon_packs_detailed(&nested, None) else {
            panic!("expected LoadError");
        };
        let s_read = err_read.to_string();
        assert!(s_read.contains("bopomola-data.txt") && !s_read.contains(parent_marker) && !s_read.contains(std::path::MAIN_SEPARATOR), "{s_read}");

        let err_parse = LoadError::Parse { source: LoadSource::DataDirRoot, file: load_file_name(&nested), detail: "bad".into() };
        let s_parse = err_parse.to_string();
        assert!(s_parse.contains("lexicon") && !s_parse.contains(parent_marker) && !s_parse.contains(std::path::MAIN_SEPARATOR), "{s_parse}");

        // A `..`-terminated path has `Path::file_name() == None`; fallback must stay pathless.
        let dotdot = nested.join("..");
        let err_dotdot = LoadError::Parse { source: LoadSource::DataDirRoot, file: load_file_name(&dotdot), detail: "bad".into() };
        let s_dotdot = err_dotdot.to_string();
        assert!(s_dotdot.contains("<dir>") && !s_dotdot.contains(parent_marker) && !s_dotdot.contains(std::path::MAIN_SEPARATOR), "{s_dotdot}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stream_packs_into_layer_matches_read_packs_parts_on_edge_cases() {
        let dir = std::env::temp_dir().join(format!("shanjie-streampack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let core = Lexicon::parse("ㄅㄚ 八 -3.0\nㄇㄚ 媽 -3.0\n").unwrap();
        let compare = |pdir: &Path, mask: u32| {
            let (text, oov_len) = read_packs_split(pdir, mask).unwrap();
            let (oov, rest) = text.split_at(oov_len);
            let rest = rest.strip_prefix('\n').filter(|_| !oov.is_empty() && !oov.ends_with('\n')).unwrap_or(rest);
            let r_ref = core.with_layer_parts(&[(oov, OverlayLayer::PackOov), (rest, OverlayLayer::PackOther)]);
            let r_str = stream_packs_into_layer(&core, pdir, mask).unwrap();
            match (r_ref, r_str) {
                (Ok(a), Ok(b)) => {
                    assert_eq!(a.layer_stats(), b.layer_stats(), "mask={mask}");
                    for (r, w) in [("ㄅㄚ-ㄇㄚ", "八媽"), ("ㄅㄚ-ㄅㄚ", "八八"), ("ㄇㄚ-ㄇㄚ", "媽媽"), ("ㄅㄚ-ㄇㄚ", "媽八")] {
                        let key: Vec<String> = r.split('-').map(String::from).collect();
                        assert_eq!(a.entries(&key), b.entries(&key), "entries {r} mask={mask}");
                        assert_eq!(a.is_overlay_only(w), b.is_overlay_only(w), "overlay_only {w} mask={mask}");
                    }
                }
                (Err(ea), Err(eb)) => assert_eq!(ea.to_string(), eb.to_string(), "err mask={mask}"),
                (a, b) => panic!("mismatch mask={mask}: ref={} stream={}", a.is_ok(), b.is_ok()),
            }
        };

        // 1) Multi-pack PACK-DUP across PACK_OOV (acg) and PackOther (it, meme) + joined_lf trailing CR across partitions.
        let p1 = dir.join("case1");
        std::fs::create_dir_all(&p1).unwrap();
        // acg ends with bare '\r' and is the last PackOov file (different partition from it) -> kept as '\r' in both paths.
        std::fs::write(p1.join("acg-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-4.0\tacg-oov\nㄅㄚ-ㄅㄚ\t八八\t-4.5\tacg\n").unwrap();
        // it duplicates (ㄅㄚ-ㄇㄚ, 八媽) from acg (dropped!) and ends with bare '\r' before meme (same PackOther partition -> stripped!).
        std::fs::write(p1.join("it-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-1.0\tit\nㄇㄚ-ㄇㄚ\t媽媽\t-3.5\tit\r").unwrap();
        std::fs::write(p1.join("meme-add.tsv"), "ㄇㄚ-ㄇㄚ\t媽媽\t-2.0\tmeme\nㄅㄚ-ㄇㄚ\t媽八\t-5.0\tmeme\n").unwrap();
        compare(&p1, PACK_ACG | PACK_IT | PACK_MEME);
        compare(&p1, PACK_IT | PACK_MEME);

        // 2) Same-partition trailing CR followed by an empty file (joined_lf strips CR).
        let p2 = dir.join("case2");
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::write(p2.join("it-add.tsv"), "ㄇㄚ-ㄇㄚ\t媽媽\t-3.5\tit\r").unwrap();
        std::fs::write(p2.join("meme-add.tsv"), "").unwrap();
        compare(&p2, PACK_IT | PACK_MEME);

        // 3) Different-partition trailing CR (PackOov -> PackOther) is NOT stripped -> BadOverlayRow in both.
        let p3 = dir.join("case3");
        std::fs::create_dir_all(&p3).unwrap();
        std::fs::write(p3.join("acg-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-4.0\tacg\r").unwrap();
        std::fs::write(p3.join("it-add.tsv"), "ㄇㄚ-ㄇㄚ\t媽媽\t-3.5\tit\n").unwrap();
        compare(&p3, PACK_ACG | PACK_IT);

        // 4) Intra-file OverlayDuplicate still rejected even when the key was also in an earlier pack.
        let p4 = dir.join("case4");
        std::fs::create_dir_all(&p4).unwrap();
        std::fs::write(p4.join("acg-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-4.0\tacg\n").unwrap();
        std::fs::write(p4.join("it-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-3.0\tit\nㄅㄚ-ㄇㄚ\t八媽\t-2.0\tit\n").unwrap();
        compare(&p4, PACK_ACG | PACK_IT);

        // 5) OverlayDuplicate precedes BadOverlayRow.
        let p5 = dir.join("case5");
        std::fs::create_dir_all(&p5).unwrap();
        std::fs::write(p5.join("it-add.tsv"), "ㄇㄚ-ㄇㄚ\t媽媽\t-3.0\tit\nㄇㄚ-ㄇㄚ\t媽媽\t-2.0\tit\nbad row\n").unwrap();
        compare(&p5, PACK_IT);

        // 6) LayerColloqRow rejected with identical 1-based row number and pack_row_site attribution.
        let p6 = dir.join("case6");
        std::fs::create_dir_all(&p6).unwrap();
        std::fs::write(p6.join("acg-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-4.0\tacg\n").unwrap();
        std::fs::write(p6.join("it-add.tsv"), "ㄅㄚ-ㄇㄚ\t八媽\t-3.0\tit\nㄇㄚ-ㄇㄚ\t媽媽\t-3.0\tcolloq\n").unwrap();
        compare(&p6, PACK_ACG | PACK_IT);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// SEC-3A-03: `Engine::trim_memory` releases `TinyLm::Scratch` and rebuildable lazy
    /// caches, and, when nothing is open, `BlockCache` and the decode caches, and shrinks empty idle buffers — while strictly preserving
    /// active composition, `left*`, `recur`, `cands`, `pred`, `learner`, `generation`, `pred_gen`,
    /// pending `rerank_job`/`pred_job`, and active `drun`.
    /// docs/spec/privacy.md §5.2: an emptied left text (`set_left_context("")`) and a cleared one (`clear_left`, as on send, Esc or reset) forget the
    /// prediction row's cache and move the epoch on, so a row job planned before neither scores nor keeps its text; a non-empty left text keeps it.
    #[test]
    fn an_emptied_or_cleared_left_text_forgets_the_rows_cache() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut e = Engine::new(&root.join("data/lexicon"), Layout::Standard).unwrap();
        e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
        e.load_tinylm(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let tl = e.tinylm.clone().expect("premise: the model");
        #[cfg(target_vendor = "apple")]
        if tl.d < crate::tinylm::APPLE_PREFIX_KV_MIN_D {
            return;
        }
        let fill = |tl: &TinyLm| {
            tl.ll_pred(&["天氣", "我們"], &tl.key_for_pred("今天下午我們一起去", 2)).unwrap().unwrap();
            assert!(tl.pred_kept_len() > 0, "premise: the row's cache holds a prefix");
        };
        fill(&tl);
        e.set_left_context("昨天看到的");
        assert!(tl.pred_kept_len() > 0, "a non-empty left text keeps the cache");
        let planned = tl.pred_epoch();
        e.set_left_context("");
        assert_eq!(tl.pred_kept_len(), 0, "an emptied left text forgets the cache");
        assert_ne!(tl.pred_epoch(), planned, "and moves the epoch on");
        fill(&tl);
        e.clear_left();
        assert_eq!(tl.pred_kept_len(), 0, "a cleared left text forgets the cache");
        fill(&tl);
        let planned = tl.pred_epoch();
        drop(e);
        assert_eq!(tl.pred_kept_len(), 0, "a dropped engine leaves nothing in a model it shared");
        assert_ne!(tl.pred_epoch(), planned, "and its row jobs still out do not score");
    }

    /// Contract sent-start-memo §3.1: loading a model builds the sentence start's totals, so no key does: in an engine built from the files, with and
    /// without packs, and in one built from another engine's parts.
    #[test]
    fn loading_builds_the_sentence_start_totals() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let built = |e: &Engine| e.lm.as_ref().unwrap().capped.has_start_totals();
        let packs = root.join("data/packs");
        let load = |packs: Option<(&Path, u32)>| {
            let mut e = Engine::new_with_packs(&root.join("data/lexicon"), Layout::Standard, packs).unwrap();
            e.load_lm(&root.join("data/lm/bigram.sjlm")).unwrap();
            e
        };
        let e = load(None);
        assert!(built(&e), "load_lm");
        assert!(built(&load(Some((&packs, 29)))), "load_lm with the default packs");
        let shared = e.share().unwrap();
        assert!(built(&Engine::new_shared(&shared, Layout::Standard, Some((&packs, 29))).unwrap()), "new_shared");
    }

    #[test]
    fn words_cache_fifo_limit_and_trim_memory_releases_arc_safely() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let lex_dir = root.join("data/lexicon");
        let lm_dir = root.join("data/lm");

        // 1) Engine built with `set_lm` where `IndexCore` is not initialized yet: `trim_memory()` is a no-op
        //    and MUST NOT trigger lazy prediction-index initialization.
        let lex = load_lexicon(&lex_dir).unwrap();
        let lm = Arc::new(Lm::load(&lm_dir.join("bigram.sjlm")).unwrap());
        let overlay = std::fs::read_to_string(lex_dir.join("overlay-add.tsv")).unwrap();
        let capped = Arc::new(CappedLexicon::new(lex.clone(), &overlay, &lm, None).unwrap());
        let mut e_lazy = Engine::with_lexicon(lex, Layout::Standard);
        e_lazy.set_lm(lm.clone(), capped.clone());
        assert!(capped.core().index().is_none(), "premise: IndexCore uninitialized");
        e_lazy.trim_memory();
        assert!(capped.core().index().is_none(), "trim_memory must not initialize IndexCore");

        // 2) FIFO eviction cap (`MAX_DIGIT_WORDS_CACHE = 4`) after inserting 6 distinct keys.
        let mut e1 = Engine::new(&lex_dir, Layout::Standard).unwrap();
        e1.load_lm(&lm_dir.join("bigram.sjlm")).unwrap();
        let st1 = e1.lm.as_ref().unwrap();
        let idx_core = st1.capped.core().index().expect("premise: IndexCore initialized").clone();
        let base_words = e1.digit_cache.as_ref().expect("premise: digit_cache populated").words.core_arc();
        idx_core.clear_words_cache();
        for i in 1..=6u64 {
            idx_core.insert_words_cache_for_test((i as usize, i, i), base_words.clone());
        }
        let keys = idx_core.words_cache_keys();
        assert_eq!(keys.len(), crate::predict::MAX_DIGIT_WORDS_CACHE);
        assert_eq!(keys, [(3, 3, 3), (4, 4, 4), (5, 5, 5), (6, 6, 6)]);

        // 3) `trim_memory()` keeps `digit_cache`, `en_words` and `IndexCore.words`; a new model drops all three, so `Weak::strong_count() == 0`.
        drop(base_words);
        e1.set_english_next(Some(Arc::new(EnglishTable::parse("E\tapp\t1\nW\tapp\t一\t1\n").unwrap())));
        e1.digit_cache = None;
        let _ = e1.digit_env();
        let weak_words = Arc::downgrade(&e1.digit_cache.as_ref().unwrap().words.core_arc());
        assert!(weak_words.strong_count() >= 1);
        let (digits, english, keys) = (e1.digit_cache.clone().unwrap(), e1.en_words.clone().unwrap(), idx_core.words_cache_keys());
        e1.trim_memory();
        assert!(e1.digit_cache.as_ref().is_some_and(|c| Arc::ptr_eq(c, &digits)));
        assert!(e1.en_words.as_ref().is_some_and(|c| Arc::ptr_eq(c, &english)));
        assert_eq!(idx_core.words_cache_keys(), keys);
        drop((digits, english, idx_core));
        e1.load_lm(&lm_dir.join("bigram.sjlm")).unwrap();
        assert_eq!(weak_words.strong_count(), 0, "CompactDigitWords must actually drop with the model it was built for");

        // 4) Holding a cloned Arc (as a live PredJob does) across `trim_memory()` and across a new model keeps it valid without panicking.
        let held = e1.digit_cache.clone().unwrap();
        let weak_held = Arc::downgrade(&held.words.core_arc());
        e1.trim_memory();
        assert!(held.words.wix("一").is_some());
        e1.load_lm(&lm_dir.join("bigram.sjlm")).unwrap();
        assert_eq!(weak_held.strong_count(), 1);
        assert!(held.words.wix("一").is_some());
        drop(held);
        assert_eq!(weak_held.strong_count(), 0);

        // 5) Shared second engine holding its own `digit_cache` stays intact when engine 1 calls `trim_memory()`, and so does engine 1's.
        let shared = e1.share().unwrap();
        let mut e2 = Engine::new_shared(&shared, Layout::Standard, None).unwrap();
        let _ = e1.digit_env();
        let _ = e2.digit_env();
        let weak_e2 = Arc::downgrade(&e2.digit_cache.as_ref().unwrap().words.core_arc());
        e1.trim_memory();
        assert!(e1.digit_cache.is_some());
        assert!(e2.digit_cache.is_some());
        assert!(weak_e2.strong_count() >= 1);
        assert!(e2.digit_cache.as_ref().unwrap().words.wix("一").is_some());
    }

    #[test]
    fn trim_memory_preserves_composition_context_drun_and_pending_jobs_while_releasing_caches() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let lex_dir = root.join("data/lexicon");
        let lm_dir = root.join("data/lm");
        let mut e = Engine::new(&lex_dir, Layout::Standard).unwrap();
        e.load_lm(&lm_dir.join("bigram.sjlm")).unwrap();
        let tl_path = lm_dir.join("tinylm.sjtl");
        if tl_path.is_file() {
            e.load_tinylm(&tl_path).unwrap();
            e.set_rerank(true).unwrap();
        }
        e.set_english(true).unwrap();
        e.set_pred_async(true);

        // 1) Set left context, populate lazy caches (pattern_index, shuangpin_fkb, en_index), and
        //    compose a sentence so zhuyin_caches, cands, generation, pred_gen, rerank_job, pred_job are live.
        e.set_left_context("昨天看到的反映讓人在意，");
        let _ = e.pattern_index();
        assert!(e.pattern_index.is_some(), "premise: pattern_index populated");

        let mut last_preedit = String::new();
        for ch in ['s', 'u', '3', 'c', 'l', '3'] {
            last_preedit = e.key(Key::ch(ch, 0)).unwrap().preedit;
        }
        assert_eq!(last_preedit, "你好", "premise: composing 你好");
        // Type one unfinished symbol to plan an async pred_job while keeping composition active.
        let _ = e.key(Key::ch('s', 0)).unwrap();
        let snap_display = e.display.clone();
        let snap_syls = e.syls.clone();
        let snap_left = e.left.clone();
        let snap_left_full = e.left_full.clone();
        let snap_recur_len = e.recur.len();
        let snap_gen = e.generation;
        let snap_pred_gen = e.pred_gen;
        let snap_has_rerank_job = e.rerank_job.is_some();
        let snap_has_pred_job = e.pred_job.is_some();
        let snap_pred_owed = e.pred_owed;

        // If TinyLm is present, run one rerank so its Scratch is populated before trim.
        if let Some(t) = &e.tinylm {
            let _ = t.rerank(&[-1.0, -2.0], &["你好", "泥好"], "", t.alpha_tau_delta(Profile::Chat), &[], &Default::default());
            assert!(t.has_scratch(), "premise: TinyLm Scratch populated before trim");
        }

        e.trim_memory();

        // Caches released:
        assert!(e.decode_caches()[0] > 0, "the open composition's decode caches stay (kept_clear_tests.rs)");
        assert!(e.pattern_index.is_none(), "inactive Pinyin pattern_index must be dropped");
        assert!(e.shuangpin_fkb.is_none(), "inactive Flypy shuangpin_fkb must be dropped");
        assert!(e.en_index.is_none(), "en_index must be dropped");
        if let Some(t) = &e.tinylm {
            assert!(!t.has_scratch(), "TinyLm Scratch must be reclaimed by Engine::trim_memory");
        }

        // User state strictly preserved (SEC-3A-03):
        assert_eq!(e.display, snap_display, "display preserved");
        assert_eq!(e.syls, snap_syls, "syls preserved");
        assert_eq!(e.left, snap_left, "left context preserved");
        assert_eq!(e.left_full, snap_left_full, "left_full preserved");
        assert_eq!(e.recur.len(), snap_recur_len, "recur preserved");
        assert_eq!(e.generation, snap_gen, "generation preserved");
        assert_eq!(e.pred_gen, snap_pred_gen, "pred_gen preserved");
        assert_eq!(e.rerank_job.is_some(), snap_has_rerank_job, "rerank_job preserved");
        assert_eq!(e.pred_job.is_some(), snap_has_pred_job, "pred_job preserved");
        assert_eq!(e.pred_owed, snap_pred_owed, "pred_owed preserved");

        // Deleting the unfinished symbol and pressing Enter commits intact composition.
        let _ = e.key(Key::new(KeyKind::Backspace)).unwrap();
        let committed = e.key(Key::new(KeyKind::Enter)).unwrap();
        assert_eq!(committed.commit, "你好", "composition must commit cleanly after trim_memory");

        // 2) Active digit run (`drun.is_some()`): `trim_memory` preserves `drun` and commits cleanly.
        e.set_pred_async(false);
        let _ = e.key(Key::ch('1', 0)).unwrap();
        let _ = e.key(Key::ch('2', 0)).unwrap();
        let _ = e.key(Key::ch('u', 0)).unwrap();
        if e.drun.is_some() {
            let drun_m = e.drun.as_ref().unwrap().m;
            e.trim_memory();
            assert!(e.drun.is_some(), "active drun must be preserved across trim_memory");
            assert_eq!(e.drun.as_ref().unwrap().m, drun_m);
        }
        let _ = e.reset(ResetMode::Discard);

        // 3) Idle trim shrinks empty composition buffers without clearing left context or crashing.
        assert!(e.composition_empty());
        e.set_left_context("保存前文");
        e.trim_memory();
        assert_eq!(e.left, "前文", "idle trim_memory must never clear left context");
        assert_eq!(e.left_full, "保存前文", "idle trim_memory must never clear left_full context");
        assert!(e.composition_empty());
        assert_eq!(e.syls.capacity(), 0);
        assert_eq!(e.display.capacity(), 0);
    }
}

#[cfg(test)]
mod raw_backspace_tests {
    use super::*;

    fn engine(key_order: bool, guard: bool) -> Engine {
        let lex = Lexicon::parse("ㄋㄧˇ 你 -1\nㄍㄜ 歌 -1\nㄇㄛ 摸 -1\n").unwrap();
        let mut e = Engine::with_lexicon(Arc::new(lex), Layout::Standard);
        e.set_english(true).unwrap();
        e.set_english_overwrite(false).unwrap();
        e.set_english_key_order(key_order).unwrap();
        e.set_english_reversal_guard(guard).unwrap();
        e.set_english_raw_preedit(true).unwrap();
        e
    }

    fn typed(key_order: bool, guard: bool, keys: &str) -> Engine {
        let mut e = engine(key_order, guard);
        for c in keys.chars() {
            e.key(Key::ch(c, 0)).unwrap();
        }
        e
    }

    type State = ([Option<char>; 3], [Option<Shadow>; 3], String, u32, bool, bool);
    fn state(e: &Engine) -> State {
        (e.pend, e.shadow_key, e.typed.clone(), e.pend_dup, e.pend_rev, e.pend_plain)
    }

    /// docs/spec/english-mixed.md §17: each Backspace on the raw keys leaves the state typing the keys before it makes: columns, shadow
    /// with its ranks, record and the §16.1 counts (`pend_dup` from a key over its own key, `pend_rev` from a key before a filled column
    /// with the reversal guard on).
    #[test]
    fn backspace_on_raw_keys_is_typing_the_keys_before_it() {
        let mut checked = 0;
        for (key_order, guard) in [(false, false), (true, true), (true, false)] {
            for script in ["swift", "hello", "git", "eke", "sss", "usus", "ukus"] {
                let mut e = typed(key_order, guard, script);
                if !e.raw_preedit_shown() {
                    continue; // the keys reverted to English on the way (key order without the guard)
                }
                checked += 1;
                for n in (0..script.len()).rev() {
                    e.key(Key::new(KeyKind::Backspace)).unwrap();
                    let want = typed(key_order, guard, &script[..n]);
                    assert!(state(&e) == state(&want), "{script:?} cut to {n}, key order {key_order}, guard {guard}");
                    assert!(e.shown() == want.shown());
                }
                assert!(e.pend.iter().all(Option::is_none) && e.typed.is_empty());
            }
        }
        assert!(checked >= 18, "premise: the scripts stay unfinished syllables ({checked})");
        // The counts are really rebuilt, not reset: `sss` counts two repeats, `usus` a reversal with the guard on.
        let mut e = typed(false, false, "ssss");
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert!(e.pend_dup == 2);
        let mut e = typed(true, true, "usuu");
        e.key(Key::new(KeyKind::Backspace)).unwrap();
        assert!(e.pend_rev && e.typed == "usu");
    }
}

#[cfg(test)]
mod punct_layout_3_tests {
    use super::*;
    use std::sync::Arc;

    fn tiny_lex() -> Arc<Lexicon> {
        Arc::new(Lexicon::parse("ㄋㄧˇ 你 -1.0\n").unwrap())
    }

    #[test]
    fn half_punct_full_handles_layout_3_and_zhuyin_fallbacks() {
        for layout in [Layout::Flypy, Layout::Pinyin] {
            for scheme in [0u32, 2] {
                let mut e = Engine::with_lexicon(tiny_lex(), layout);
                e.set_key_scheme(scheme).unwrap();
                e.set_punct_layout(3).unwrap();
                assert_eq!(e.half_punct_full('^'), Some(("……", Some("＾"))));
                assert_eq!(e.half_punct_full('_'), Some(("——", Some("＿"))));
                assert_eq!(e.half_punct_full('<'), Some(("《", Some("＜"))));
                assert_eq!(e.half_punct_full('>'), Some(("》", Some("＞"))));
                assert_eq!(e.half_punct_full('"'), Some(("＂", None)));
                assert_eq!(e.half_punct_full('\\'), Some(("、", None)));
                assert_eq!(e.half_punct_full('\''), Some(("、", None)));
                assert_eq!(e.half_punct_full('`'), Some(("·", Some("｀"))));
                assert_eq!(e.half_punct_full('='), Some(("＝", None)));
            }
        }

        // Key scheme 0 + Zhuyin layout + punct_layout 3 falls back to layout 0.
        for layout in [Layout::Standard, Layout::Eten] {
            let mut e = Engine::with_lexicon(tiny_lex(), layout);
            e.set_key_scheme(0).unwrap();
            e.set_punct_layout(3).unwrap();
            assert_eq!(e.half_punct_full('^'), Some(("＾", None)));
            assert_eq!(e.half_punct_full('_'), Some(("＿", None)));
            assert_eq!(e.half_punct_full('<'), Some(("，", Some("＜"))));
            assert_eq!(e.half_punct_full('>'), Some(("。", Some("＞"))));
            assert_eq!(e.half_punct_full('"'), Some(("“", None)));
            assert_eq!(e.half_punct_full('\\'), Some(("、", None)));
            assert_eq!(e.half_punct_full('\''), Some(("‘", None)));
        }

        // Key scheme 2 + Zhuyin layout + punct_layout 3 falls back to layout 2 (Chewing).
        for layout in [Layout::Standard, Layout::Eten] {
            let mut e = Engine::with_lexicon(tiny_lex(), layout);
            e.set_key_scheme(2).unwrap();
            e.set_punct_layout(3).unwrap();
            assert!(e.chewing_layout());
            assert_eq!(e.half_punct_full('^'), Some(("︿", None)));
            assert_eq!(e.half_punct_full('_'), Some(("—", None)));
            assert_eq!(e.half_punct_full('"'), Some(("；", None)));
            assert_eq!(e.half_punct_full('\\'), Some(("＼", None)));
            assert_eq!(e.half_punct_full('\''), Some(("、", None)));
        }
    }

    #[test]
    fn assemble_chain_row_ranks_tinylm_scored_before_unscored() {
        let q = PQuery {
            group: PGroup::Next,
            start: 2,
            key: "明天".to_string(),
            shown: String::new(),
            before: "我想明天".to_string(),
            gate: false,
            weights: Some(Vec::new()),
            call: PCall::NextWord { u: None, v: "明天".to_string() },
            units: Vec::new(),
            mode: Mode::P,
            limit: 16,
            max_chars: None,
        };
        let hits = vec![vec![
            PHit { word: "無分高統計".to_string(), score: -0.1, is_succ: true, reading: vec!["ㄨˊ".into()] },
            PHit { word: "有分低".to_string(), score: -2.0, is_succ: true, reading: vec!["ㄧㄡˇ".into()] },
            PHit { word: "有分高".to_string(), score: -1.0, is_succ: true, reading: vec!["ㄧㄡˇ".into()] },
            PHit { word: "無分低統計".to_string(), score: -3.0, is_succ: true, reading: vec!["ㄨˊ".into()] },
        ]];
        let mut scores = HashMap::new();
        scores.insert((2usize, "有分低".to_string()), -5.0);
        scores.insert((2usize, "有分高".to_string()), -2.5);
        let row = assemble_chain_row(&[q], &hits, Some(&scores), &|_, _| 0.0);
        let words: Vec<&str> = row.iter().map(|p| p.word.as_str()).collect();
        assert_eq!(words, ["有分高", "有分低", "無分高統計", "無分低統計"]);
    }
}
