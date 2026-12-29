//! The engine side of "English or Zhuyin at the closing key" (docs/spec/english-mixed.md §16): which closing keys are decision points, the
//! comparison of `crate::english_auto` on the engine's model, what a win of English does (exactly what revert (c) does at the same key),
//! and the Esc right after the token it made at Space. Unreached without the table, a model and the core switch: the engine is then the
//! one of the slice before, bit for bit.

use super::*;
use crate::digits::{is_alphabet, lp_z_words};
use crate::english_auto::{lp_z, takes_english, valid};
use crate::predict::units_of;

/// One comparison the engine made, for tests and the measuring tools (no Debug: holds input text, R2).
#[derive(Clone, PartialEq)]
pub struct AutoEvent {
    pub ctx: String,
    pub e: String,
    /// (n_ow, n_dup, n_rev)
    pub n: (u32, u32, u32),
    pub lp_e: f64,
    /// log10 of the sum of P(w | C) over the compatible words, the reading term of the best of them, and lpZ (both and the penalties).
    pub sum: f64,
    pub term: f64,
    pub lp_z: f64,
    pub english: bool,
}

impl Engine {
    /// A known English word followed directly by one *ordered* Zhuyin syllable.
    /// Under the app's default overwrite setting both can still be in `typed`, even
    /// when their last three columns happen to make a different, legal syllable.
    /// A Shift or revert run has the same ambiguity. Never guess inside explicit ASCII.
    pub(super) fn word_tail(&self, tone: usize) -> Option<(String, String)> {
        if !self.auto_on || !self.shadow_on() || self.lm.is_none() || self.ascii || self.run_ascii
            || self.pend_plain || self.late_in.is_some() || self.cursor != self.syls.len()
        {
            return None;
        }
        let table = self.auto_table.as_ref()?;
        let in_run = !self.run.is_empty();
        let keys = if in_run { &self.run } else { &self.typed };
        // A regular syllable, even with its keys out of order, needs no replacements.
        // The capped record may have dropped keys; a double tap is often a correction.
        if keys.len() < 3 || !keys.is_ascii() {
            return None;
        }
        if !in_run {
            let columns = self.shadow_key.iter().flatten().count();
            // One replacement in an otherwise ordered syllable is a normal correction:
            // e.g. t r u , 6 replaces ㄔ with ㄐ. Do not steal "tr" from ㄐㄧㄝˊ.
            if keys.len() == ENGLISH_RECORD_MAX || keys.len() <= columns || (keys.len() == columns + 1 && !self.pend_rev)
                || (keys.len() == 3 && self.pend_dup > 0)
            {
                return None;
            }
        }
        let lower = keys.to_ascii_lowercase();
        let known = |w: &str| english_table().contains_key(w) || table.has(w);
        // Protect a complete word at Space and a complete model name including its last digit.
        let mut whole = lower.clone();
        whole.extend((tone > 0).then(|| TONE_KEYS_STANDARD[tone - 1]));
        if known(&whole) {
            return None;
        }
        // A number on a word does not borrow the word's last letter (Windows8, rust8).
        // Only recover the word before an all-digit first tone if the engine would
        // otherwise finish a Chinese syllable and discard the letters (hello10).
        let stem = lower.trim_end_matches(|c: char| c.is_ascii_digit());
        let numbered = tone == 0 && stem.len() < lower.len() && known(stem);
        let whole_lp = if tone > 0 && known(&lower) { Some(table.lp_word(&lower)) } else { None };
        // Check every possible boundary. The last letter of the word may also be a valid
        // initial, so taking only the longest tail can swallow it or miss the split entirely.
        let mut best = None;
        let mut above = 3;
        let mut ordered = true;
        let mut syl = TONE_MARKS[tone].to_string();
        for (at, ch) in keys.char_indices().rev().take(3) {
            let Some((col, sym)) = Layout::Standard.symbol_of(ch) else { break };
            if at < 2 {
                break;
            }
            ordered &= col < above;
            above = col;
            let (word, tail) = keys.split_at(at);
            if ordered {
                syl.insert(0, sym);
            } else {
                // A known word followed by an unfinished Zhuyin pair can
                // take the late medial too. Leave visible English runs alone.
                if in_run {
                    break;
                }
                let &[a, b, c] = tail.as_bytes() else {
                    continue;
                };
                let Some(base) = self.with_late_medial(a as char, b as char, c as char) else { break };
                syl = base + TONE_MARKS[tone];
            }
            if !word.bytes().all(|b| b.is_ascii_alphabetic()) || (tail.len() == 1 && (tone == 0 || ch.is_ascii_digit())) {
                continue;
            }
            let head = &lower[..at];
            if !known(head) || !self.lex.has_single(&syl) {
                continue;
            }
            // All 26² pairs and many accidental triples occur in the shipped table.
            // Require all caps or a common abbreviation for a short head. A single
            // symbol is particularly weak evidence: W + su3 must not become Ws + u3.
            let freq = table.lp_word(head);
            let min_lp = match (at, tail.len()) {
                (2, 1) => -3.0,
                (2, _) => -4.0,
                (3, _) => -5.0,
                _ => f64::NEG_INFINITY,
            };
            if freq < min_lp && !word.bytes().all(|b| b.is_ascii_uppercase()) {
                continue;
            }
            if numbered {
                // A common head (ok + w8) can itself have a rare extension (okw).
                if at == stem.len() {
                    if in_run || !self.lex.has_single(&self.pending()) {
                        continue;
                    }
                } else if freq <= table.lp_word(stem) + 2.0 {
                    continue;
                }
            }
            // Prefer the more frequent head, with a penalty for borrowing a third letter
            // from a comparable word (Unity + ji, not Unit + yji). Scores are log10.
            let score = freq - tail.len().max(2) as f64;
            if whole_lp.is_some_and(|lp| score <= lp) {
                continue;
            }
            if best.as_ref().is_none_or(|&(_, _, prev)| score > prev) {
                best = Some((at, syl.clone(), score));
            }
        }
        let (at, syl, _) = best?;
        let head = if in_run { self.run_shown()[..at].to_string() } else { keys[..at].to_string() };
        Some((head, syl))
    }

    /// docs/spec/english-mixed.md §16.7: the core switch of the comparison (default on). Off, every key is the key of the engine without it.
    /// Returns the snapshot.
    pub fn set_english_auto(&mut self, on: bool) -> Result<Output, EngineError> {
        self.auto_on = on;
        self.setting_changed();
        self.handled()
    }

    /// Test and tool hook: the table (shared across engines), or none.
    #[doc(hidden)]
    pub fn set_auto_table(&mut self, table: Option<Arc<AutoTable>>) {
        self.auto_table = table;
        self.en_index = None; // the completions' word list is built from the table
    }

    /// Test and tool hook: read `english.tsv` at `path`; false (nothing changes) when it is missing or malformed.
    #[doc(hidden)]
    pub fn load_auto_english(&mut self, path: &Path) -> bool {
        let Some(t) = AutoTable::load(path) else { return false };
        self.auto_table = Some(Arc::new(t));
        self.en_index = None;
        true
    }

    /// Tool hook: whether a table is loaded.
    #[doc(hidden)]
    pub fn auto_table_loaded(&self) -> bool {
        self.auto_table.is_some()
    }

    /// Tool hook (the grid's `--auto-theta`, `--auto-kappa`, `--auto-kappa-dup`): the knobs of this engine, the constants in one nothing has set.
    #[doc(hidden)]
    pub fn set_auto_params(&mut self, p: AutoParams) {
        self.auto_params = p;
    }

    /// Tool hook: (n_ow, n_dup, n_rev) when the latest `key()` closed a syllable at a decision point (whatever the switch and the table say).
    #[doc(hidden)]
    pub fn english_auto_point(&self) -> Option<(u32, u32, u32)> {
        self.auto_point
    }

    /// Tool hook: the comparison the latest `key()` made, if it made one.
    #[doc(hidden)]
    pub fn english_auto_event(&self) -> Option<&AutoEvent> {
        self.auto_event.as_ref()
    }

    /// docs/spec/english-mixed.md §16.1: the counts of the syllable `syl` about to be made from the unfinished one, when its closing key is a decision
    /// point: the lexicon has it with an entry that holds a Han character, and a key was replaced or the reversal guard took one out of column order.
    /// Not a syllable Esc brought back, nor one whose first key the digit layer laid down.
    pub(super) fn auto_point_of(&self, syl: &str) -> Option<(u32, u32, u32)> {
        if !self.shadow_on() || self.pend_plain || self.typed.chars().next().is_none_or(is_alphabet) {
            return None;
        }
        let n_ow = (self.typed.chars().count() - self.shadow_key.iter().flatten().count()) as u32;
        let n = (n_ow, self.pend_dup, u32::from(self.pend_rev));
        let han = self.lex.entries(&[syl.to_string()]).iter().any(|(w, _)| w.chars().any(is_han));
        (han && (n.0 > 0 || n.2 > 0)).then_some(n)
    }

    /// docs/spec/english-mixed.md §16.2, §16.3: at a decision point, English when lpE > lpZ + theta. `Some`: the output of the key as English (Space: one
    /// token, as revert (c) at Space, marked for Esc; a tone key: an open run with the restore point, as revert (c) at a tone key). `None`: Zhuyin, as today.
    /// `score` is the syllable the Zhuyin side is scored as: `syl` itself, or the third tone of an unaccepted syllable (docs/spec/english-mixed.md §16.1).
    pub(super) fn auto_english(&mut self, tone: usize, syl: &str, score: &str, n: (u32, u32, u32)) -> Result<Option<Output>, EngineError> {
        if !self.auto_on {
            return Ok(None);
        }
        let (Some(table), Some(st)) = (self.auto_table.clone(), self.lm.clone()) else { return Ok(None) };
        let mut e = self.typed.clone();
        e.extend((tone > 0).then(|| TONE_KEYS_STANDARD[tone - 1]));
        if !valid(&e) {
            return Ok(None);
        }
        let ctx = self.run_ctx(&st);
        let lp_e = table.lp_e(&ctx, &e);
        if lp_e == f64::NEG_INFINITY {
            return Ok(None); // nothing to compare: Zhuyin wins any tie
        }
        // The syllable as `Legal::tail_units` hands it to the scorer: its symbols, then the tone mark or a space.
        let units = units_of(&if tone == 0 { format!("{score} ") } else { score.to_string() });
        let (sum, best) = lp_z_words(&st.lm, st.capped.predict_index(&st.lm), st.lm.scoring(self.profile), &ctx, &units);
        let term = match (best, st.capped.reading_table().filter(|_| self.reading_decode)) {
            (Some(w), Some(rd)) => rd.term_for_auto(&self.lex, score, &w),
            _ => 0.0,
        };
        let z = lp_z(sum, term, n.0, n.1, n.2, &self.auto_params);
        let english = takes_english(lp_e, z, &self.auto_params);
        self.auto_event = Some(AutoEvent { ctx, e: e.clone(), n, lp_e, sum, term, lp_z: z, english });
        if !english {
            return Ok(None);
        }
        if tone > 0 {
            let point = (self.pend, self.shadow_key, self.typed.clone());
            return self.revert_to(Revert::Auto, e, Some(point)).map(Some);
        }
        self.clear_pend();
        self.open_run(e.clone());
        self.run_rev = true;
        self.reverted = Some(Revert::Auto);
        let commit = self.end_run()?;
        if self.cursor > 0 {
            self.last_auto = Some((self.cursor - 1, e, syl.to_string()));
        }
        Ok(Some(self.view(true, commit)))
    }

    /// docs/spec/english-mixed.md §16.6: Esc right after the token the comparison made at Space. The token goes and the syllable its keys are today
    /// (the Zhuyin replay of the key record and Space) comes in its place by rule 10; its keys are the short-word mark, so Down lists them last.
    pub(super) fn auto_undo(&mut self, i: usize, e: String, syl: String) -> Result<Output, EngineError> {
        self.cursor = i;
        self.remove_syllable(i)?;
        self.pred_dirty = true;
        let o = self.insert_token(syl, None, None)?;
        if self.cursor > 0 {
            self.last_short = Some((self.cursor - 1, e));
        }
        Ok(o)
    }
}
