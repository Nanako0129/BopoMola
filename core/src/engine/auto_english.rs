//! The engine side of "English or Zhuyin at the closing key" (docs/spec/english-mixed.md §16): which closing keys are decision points, the
//! comparison of `crate::english_auto` on the engine's model, what a win of English does (exactly what revert (c) does at the same key),
//! and the Esc right after the token it made at Space. Unreached without the table, a model and the core switch: the engine is then the
//! one of the slice before, bit for bit.

use super::*;
use crate::digits::{is_alphabet, lp_z_words};
use crate::english_auto::{lp_z, takes_english, valid, LIVE_MIN, LIVE_REPLACED, REV_DIGIT_MIN};
use crate::predict::units_of;

/// docs/spec/english-mixed.md §18, of the unfinished syllable: the length of the key record at which it was first plain that the keys are
/// English (0: not yet), and the length at which it is shown so (0: not shown). The second counts only while it is the record's length.
#[derive(Clone, Copy, Default)]
pub(super) struct Live {
    from: usize,
    len: usize,
}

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
        if n.0 == 0 && e.bytes().any(|b| b.is_ascii_digit()) && table.count(&e).is_none_or(|c| c < REV_DIGIT_MIN) {
            return Ok(None); // docs/spec/english-mixed.md §16.1: keys out of order alone do not make a rare word of letters and digits
        }
        let ctx = self.run_ctx(&st);
        let lp_e = table.lp_e(&ctx, &e);
        if lp_e == f64::NEG_INFINITY {
            return Ok(None); // nothing to compare: Zhuyin wins any tie
        }
        let (sum, term) = self.zhuyin_score(&st, &ctx, tone, score);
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
        self.auto_token(e, syl).map(Some)
    }

    /// Space makes the keys `e` one English token, as revert (c) at Space, marked for the Esc that brings back `syl`.
    pub(super) fn auto_token(&mut self, e: String, syl: &str) -> Result<Output, EngineError> {
        self.clear_pend();
        self.run = e.clone();
        self.run_rev = true;
        self.reverted = Some(Revert::Auto);
        let commit = self.end_run()?;
        if self.cursor > 0 {
            self.last_auto = Some((self.cursor - 1, e, syl.to_string()));
        }
        Ok(self.view(true, commit))
    }

    /// (sum, term) of docs/spec/english-mixed.md §16.3 for the syllable `score` closed by `tone`: the log10 sum of P(w | C) over the compatible words,
    /// and the reading term of the best of them.
    fn zhuyin_score(&self, st: &LmState, ctx: &str, tone: usize, score: &str) -> (f64, f64) {
        // The syllable as `Legal::tail_units` hands it to the scorer: its symbols, then the tone mark or a space.
        let units = units_of(&if tone == 0 { format!("{score} ") } else { score.to_string() });
        let (sum, best) = lp_z_words(&st.lm, st.capped.predict_index(&st.lm), st.lm.scoring(self.profile), ctx, &units);
        let term = match (best, st.capped.reading_table().filter(|_| self.reading_decode)) {
            (Some(w), Some(rd)) => rd.term_for_auto(&self.lex, score, &w),
            _ => 0.0,
        };
        (sum, term)
    }

    /// docs/spec/english-mixed.md §18: the unfinished syllable is shown as its keys because they are plainly English.
    pub(super) fn live_shown(&self) -> bool {
        self.live.len > 0 && self.live.len == self.typed.len() && self.shadow_on() && !self.pend_plain
    }

    /// docs/spec/english-mixed.md §18: after a key changed the unfinished syllable. Reads the record with its counts (§16.1) and the
    /// left text, not how the display was before: once some start of the record was plainly English, the record is shown so while a word starts with it.
    pub(super) fn live_update(&mut self) {
        let len = self.typed.len();
        self.live.len = 0;
        if self.live.from > len {
            self.live.from = 0;
        }
        if !self.auto_on || !self.shadow_on() || self.pend_plain || self.drun.is_some() || !self.pend_prev.is_empty() || len >= ENGLISH_RECORD_MAX {
            return;
        }
        if len < LIVE_MIN || !valid(&self.typed) || self.typed.chars().next().is_none_or(is_alphabet) {
            return;
        }
        let (Some(table), Some(st)) = (self.auto_table.clone(), self.lm.clone()) else { return };
        if (self.live.from > 0 && table.has_prefix(&self.typed)) || self.live_plain(&table, &st) {
            self.live.len = len;
            if self.live.from == 0 {
                self.live.from = len;
            }
        }
    }

    /// `LIVE_REPLACED` keys were replaced, two of them by another key; or one was replaced, and the columns are part of no syllable or English beats the syllables of all five tones together, by the
    /// scores, the penalties and the theta of docs/spec/english-mixed.md §16.
    fn live_plain(&self, table: &AutoTable, st: &LmState) -> bool {
        let n_ow = (self.typed.chars().count() - self.shadow_key.iter().flatten().count()) as u32;
        if n_ow == 0 {
            return false;
        }
        if n_ow >= LIVE_REPLACED && n_ow.saturating_sub(self.pend_dup) >= 2 {
            return true; // two of them by another key: a key held down replaces itself again and again
        }
        let base: String = self.pend.iter().flatten().collect();
        let ctx = self.run_ctx(st);
        let mut p = 0.0;
        for (tone, mark) in TONE_MARKS.iter().enumerate() {
            let syl = format!("{base}{mark}");
            if self.lex.entries(std::slice::from_ref(&syl)).iter().any(|(w, _)| w.chars().any(is_han)) {
                let (sum, term) = self.zhuyin_score(st, &ctx, tone, &syl);
                p += 10f64.powf(sum + term);
            }
        }
        let z = lp_z(p.log10(), 0.0, n_ow, self.pend_dup, u32::from(self.pend_rev), &self.auto_params);
        let lp_e = table.lp_e(&ctx, &self.typed);
        (lp_e > f64::NEG_INFINITY && takes_english(lp_e, z, &self.auto_params)) || (p == 0.0 && !self.columns_can_grow())
    }

    /// Whether the lexicon has a syllable, in any tone, with the symbols of the unfinished one in their columns and any in the empty ones.
    fn columns_can_grow(&self) -> bool {
        let filled = self.pend.iter().flatten().count();
        if filled < 2 {
            return true; // one symbol always starts or ends some syllable
        }
        let mut tries = vec![self.pend];
        if let Some(gap) = self.pend.iter().position(Option::is_none) {
            for key in '!'..='~' {
                if let Some((col, sym)) = Layout::Standard.symbol_of(key).filter(|&(col, _)| col == gap) {
                    let mut cols = self.pend;
                    cols[col] = Some(sym);
                    tries.push(cols);
                }
            }
        }
        tries.iter().any(|cols| {
            let base: String = cols.iter().flatten().collect();
            TONE_MARKS.iter().any(|mark| !self.lex.entries(&[format!("{base}{mark}")]).is_empty())
        })
    }

    /// docs/spec/english-mixed.md §18: keys that end what is shown as English: all but the keys of a syllable (Zhuyin, tones, Space), Backspace and Esc.
    pub(super) fn live_closes(&self, k: &Key, m: u32) -> bool {
        match k.kind {
            KeyKind::Space | KeyKind::Backspace | KeyKind::Esc => false,
            KeyKind::Char => m != 0 || (self.layout.symbol_of(k.ch).is_none() && self.layout.tone_of(k.ch).is_none()),
            _ => true,
        }
    }

    /// What is shown as English becomes an open run, as a revert opens one.
    pub(super) fn live_settle(&mut self) -> Result<(), EngineError> {
        let keys = self.unfinished(); // all of what is shown, a held tone key included
        self.revert_to(Revert::Auto, keys, None).map(drop)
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
