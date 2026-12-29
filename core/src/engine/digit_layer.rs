//! The engine side of digits in the composition (docs/spec/english-mixed.md §7.1, §7.4, §7.7): the run of digit-alphabet keys, its
//! buffer of at most four keys, how the scoring of `crate::digits` is turned into tokens, an unfinished syllable and the display.
//! Every key of a run goes through `Engine::digit_run_key` (hooked in `dispatch` before everything but the entered row and Tab); a
//! key that opens a run through `digit_start`. Unreached unless `digits_active`: the engine is then the one of the slice before.
//!
//! The buffer's tail (the keys that read as the unfinished syllable) is mirrored in `pend` (and the shadow), so everything that reads
//! the unfinished syllable (the preedit, the prediction row) sees it as it sees any other; the keys that read as digits are only in
//! `DRun::buf` and in the preedit until they are flushed to tokens.

use super::*;
use crate::digits::{is_alphabet, is_digit_run_syllable, CompCtx, Decision, DigitSums, Legal, Scorer, COMP_MAX_PD, MAX_BUF, MAX_COMP_PREFIX_CHARS};
use crate::predict::run::AfterDigits;
use crate::predict::DigitWords;

/// A run of digit-alphabet keys (docs/spec/english-mixed.md §7.1 "串").
pub(super) struct DRun {
    /// The history word of the text before the run (`lm::history(context_key(..))`, `<s>` for none), fixed when the run starts.
    pub ctx: String,
    /// Keys already tokens in the composition (they are digits).
    pub emitted: Vec<char>,
    /// Keys not yet tokens, at most `MAX_BUF`. A rejoined reading also holds its
    /// medial in typing order, so raw preedit and Backspace keep the actual keys.
    pub buf: Vec<char>,
    /// How many of the buffered keys show as digits (the rest are the tail).
    pub m: usize,
    /// The model's choice before a provisional Zhuyin preview. Keep it for the next
    /// comparison and for explicit numeric actions (Enter or Down on e.g. 10).
    scored_m: usize,
    /// Number of digits to restore if a fourth symbol disproves the reading.
    /// A rejoined buffer never goes through the digit-only scorer.
    rejoined: Option<usize>,
}

/// The digit tokens a run just made, right before the cursor, that the syllable typed behind them may take back at its closing key
/// (docs/spec/english-mixed.md §7.4 "待歸鍵"). Lives for one key.
pub(super) struct Late {
    /// The keys of those tokens in typed order (the last is next to the cursor): at most two, each in a column of its own.
    pub keys: Vec<char>,
    /// The run's digit keys before them (already tokens, or made by the same key).
    pub before: Vec<char>,
    /// The run's context.
    pub ctx: String,
    /// True when `before` is empty, `keys` has a single digit-row key, and the following syllable later typed that exact same key again
    /// (docs/spec/english-mixed.md §7.4, issue #382): eligible for same-syllable duplicate absorption at the closing key.
    pub dup: bool,
}

/// A syllable read from a whole run of two digit keys and a tone key typed out of column order (`8 1 7` as ㄅㄚ˙), while the keys right behind it may still
/// show that the run was a number (docs/spec/english-mixed.md §7.4 "復原").
pub(super) struct Reread {
    /// The three keys, in typed order.
    pub keys: Vec<char>,
    /// The run's context.
    pub ctx: String,
    /// The syllable they made, and the unit it is.
    pub syl: String,
    pub at: usize,
    /// The fixed words just before the syllable went in: putting it in, or taking it out as a deletion does, can free or fix words around it.
    pub(super) fixed: Vec<Fixed>,
}

/// The most units one key can add behind a `Reread` syllable, the two the digits add to it included (a buffer, the flushed key, the syllable): with fewer
/// free units than this nothing is turned back, so turning back never sends the composition.
const REREAD_ROOM: usize = 8;

/// The free units `RHO_RUN` asks for: the syllable, a whole buffer behind it, and `REREAD_ROOM`. With fewer the run costs `RHO`, so near the unit cap
/// (`MAX_SYLLABLES`) a number whose first three keys read as a syllable stays a number.
const RUN_ROOM: usize = 1 + MAX_BUF + REREAD_ROOM;

/// One rejoin test the engine made at a closing key, for the golden test of the inputs (test and tool hook): what it handed to `Scorer::late_decision` and got back.
#[derive(Clone, PartialEq)] // no Debug: holds input text (R2)
pub struct LateEvent {
    pub ctx: String,
    pub before: String,
    pub keys: String,
    pub pend: String,
    pub closing: char,
    pub rho: f64,
    pub rho_sym: f64,
    pub result: (Option<usize>, bool, Option<f64>, Option<f64>),
}

/// What is built once per (lexicon, model): the legal tails and the best entry of every word the table can name.
pub(super) struct DigitCache {
    key: (usize, (u64, usize, usize)),
    pub legal: Legal,
    pub words: DigitWords,
    /// What the digit-context `lp_z` reads of the table over this index (contract slowkey-1 §1.2).
    pub sums: DigitSums,
    /// What the prediction row after digits reads of it.
    pub after: AfterDigits,
}

/// The other reading of the digit keys that a window can end with (docs/spec/english-mixed.md §7.7).
pub(super) enum DigitAlt {
    /// The syllable that just closed has these digit keys instead.
    Digits(String),
    /// The last `n` digit tokens could have been this syllable.
    Syllable { n: usize, syl: String },
}

/// One scoring call, for the golden test of the scores (test and tool hook).
#[derive(Clone, PartialEq)] // no Debug: holds input text (R2)
pub struct DigitEvent {
    pub ctx: String,
    pub buf: String,
    pub flush: usize,
    pub splits: Vec<(usize, usize, f64)>,
    pub choice: Option<(usize, usize)>,
}

pub(super) fn full_width(d: char) -> char {
    match d {
        '0'..='9' => char::from_u32('０' as u32 + (d as u32 - '0' as u32)).unwrap_or(d),
        '.' => '．',
        '/' => '／',
        '-' => '－',
        _ => d,
    }
}

/// Everything a scoring call needs, owned (so the engine can be changed while it is held).
pub(super) struct DigitEnv {
    pub st: LmState,
    pub table: Arc<DigitTable>,
    pub cache: Arc<DigitCache>,
    pub profile: Profile,
    /// `Some((rho, rho_sym, rho_run))` while the reversal guard is on: the tails read in column order and the rejoin of late keys (docs/spec/english-mixed.md §7.3, §7.4).
    pub reorder: Option<(f64, f64, f64)>,
}

impl DigitEnv {
    pub fn scorer(&self) -> Scorer<'_> {
        Scorer { table: &self.table, lm: &self.st.lm, idx: self.st.capped.predict_index(&self.st.lm), legal: &self.cache.legal, sums: &self.cache.sums, starts: Some(self.st.capped.start_totals(&self.st.lm)), cfg: self.st.lm.scoring(self.profile), scratch: Default::default() }
    }

    /// A complete initial + final can lose to the probability of a *longer* number until
    /// Space supplies the tone. Keep it phonetic in the preedit and prediction row unless
    /// numbers predominate here (e.g. 第). The next key still scores the original buffer.
    fn preview_digits(&self, run: &DRun, dec: &Decision) -> usize {
        if run.scored_m == 2 && run.emitted.is_empty() && run.buf.len() == 2 && run.buf.iter().all(char::is_ascii_digit)
            && dec.splits.iter().any(|s| s.m == 0 && s.t == 2 && s.score.is_finite())
            && self.table.p_d_given(&run.ctx) < COMP_MAX_PD
        {
            return 0;
        }
        run.scored_m
    }
}

fn token_reading(k: char) -> String {
    format!("{PUNCT_PREFIX}{k}")
}

impl Engine {
    /// S1 shortcuts can discard an unfinished reading. A provisional preview must
    /// keep a number's shortcut handling, so Ctrl+punctuation cannot erase it.
    pub(super) fn drun_is_s1(&self) -> bool {
        self.drun.as_ref().is_some_and(|r| r.emitted.is_empty() && r.scored_m == 0 && self.pend.iter().any(Option::is_some))
    }

    /// docs/spec/english-mixed.md §1.2: the shared English-mixing switch, no abbreviation composer, the standard layout, and the two things the
    /// scores need (the table and a model). Without them every key is the key of the slice before.
    pub(super) fn digits_active(&self) -> bool {
        self.english && !self.abbr && self.layout == Layout::Standard && self.digit_table.is_some() && self.lm.is_some()
    }

    /// Test and tool hook: the table (shared across engines), or none.
    #[doc(hidden)]
    pub fn set_digit_table(&mut self, table: Option<Arc<DigitTable>>) {
        self.catch_up_pred(); // docs/spec/prediction.md §12.4: the digit table is read by the row (`digits_active`, the digit queries) and the row stays; an owed row is computed first
        self.digit_table = table;
        self.digit_cache = None;
    }

    /// Test and tool hook: read `digits.tsv` at `path`; false (nothing changes) when it is missing or malformed.
    #[doc(hidden)]
    pub fn load_digits(&mut self, path: &Path) -> bool {
        let Some(t) = std::fs::read_to_string(path).ok().and_then(|t| DigitTable::parse(&t)) else { return false };
        self.set_digit_table(Some(Arc::new(t)));
        true
    }

    /// Test hook: the readings of the composition's units (`_punct_2` for a digit token).
    #[doc(hidden)]
    pub fn digits_syls(&self) -> Vec<String> {
        self.syls.clone()
    }

    /// Simulator hook: digit keys of the run after the latest `key()` that show as digits (the run's keys, flushed ones included;
    /// the run that key ended counts as it ended). 0 when no run was touched. Cleared at the start of every `key()`.
    #[doc(hidden)]
    pub fn digits_shown(&self) -> usize {
        self.d_shown
    }

    /// Simulator hook: the symbols of the open run's buffered keys in typing order (the keys the person typed for the unfinished
    /// syllable, whichever way they are shown); `None` without a run.
    #[doc(hidden)]
    pub fn digits_typed(&self) -> Option<Vec<char>> {
        self.drun.as_ref().map(|r| r.buf.iter().filter_map(|&k| Layout::Standard.symbol_of(k).map(|x| x.1)).collect())
    }

    /// Simulator hook: digit tokens that the latest `key()` put into the composition. Cleared at the start of every `key()`.
    #[doc(hidden)]
    pub fn digits_emitted(&self) -> usize {
        self.d_emitted
    }

    /// Golden-test hook: record (and take) the scoring calls.
    #[doc(hidden)]
    pub fn set_digits_trace(&mut self, on: bool) {
        self.dtrace = on.then(Vec::new);
    }

    #[doc(hidden)]
    pub fn take_digits_trace(&mut self) -> Vec<DigitEvent> {
        self.dtrace.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Test and tool hook: record (and take) the rejoin tests of the late tokens (what the engine handed to `Scorer::late_decision`, and what came back).
    #[doc(hidden)]
    pub fn set_late_trace(&mut self, on: bool) {
        self.ltrace = on.then(Vec::new);
    }

    #[doc(hidden)]
    pub fn take_late_trace(&mut self) -> Vec<LateEvent> {
        self.ltrace.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Test hook: the keys of the late tokens the latest `key()` left (docs/spec/english-mixed.md §7.4), typed order; empty when there are none.
    #[doc(hidden)]
    pub fn late_keys(&self) -> String {
        self.late.as_ref().map(|l| l.keys.iter().collect()).unwrap_or_default()
    }

    /// Test and tool hook: `Scorer::late_decision` on the engine's model, table and lexicon (the golden test calls it with the golden's inputs).
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn late_decision(&mut self, ctx: &str, before: &str, keys: &str, pend: &str, closing: char, rho: f64, rho_sym: f64) -> Option<(Option<usize>, bool, Option<f64>, Option<f64>)> {
        let denv = self.digit_env()?;
        let (b, k, p): (Vec<char>, Vec<char>, Vec<char>) = (before.chars().collect(), keys.chars().collect(), pend.chars().collect());
        Some(denv.scorer().late_decision(ctx, &b, &k, &p, closing, rho, rho_sym))
    }

    /// Tool hook (the reversal-digits measurement's `--rho`): the two penalties of `decide`'s column-order reading and of the rejoin test, which are the constants
    /// `digits::RHO` and `digits::RHO_SYM` in an engine nothing has set.
    #[doc(hidden)]
    pub fn set_reorder_penalty(&mut self, rho: f64, rho_sym: f64) {
        self.reorder = (rho, rho_sym);
    }

    /// Tool hook (`--rho-run`): the penalty of a whole run of two digit keys and a tone key typed out of column order, `digits::RHO_RUN` in an engine nothing has
    /// set. `None`: such a run costs the first penalty of `set_reorder_penalty` and is never turned back into digits (the engine before DIGIT-RUN-REORDER-1).
    #[doc(hidden)]
    pub fn set_digit_run_reorder(&mut self, rho_run: Option<f64>) {
        self.run_reorder = rho_run;
        self.reread = None;
    }

    /// Tool hook (`--rho-comp`): overrides `digits::RHO_COMP` for A5 compound-word continuation on this engine.
    #[doc(hidden)]
    pub fn set_rho_comp(&mut self, rho_comp: f64) {
        self.rho_comp = rho_comp;
    }

    /// Preceding Han prefix extraction for A5 compound continuation (`CompCtx`; only built when B1 `digit_reorder_zhuyin_first` is on): returns `(trailing_han, han_units_match)` when `text_before(cursor)`
    /// ends with `1..=MAX_COMP_PREFIX_CHARS` Han characters, or `None` when no Han character precedes the cursor.
    fn comp_prefix_match(&self) -> Option<(Vec<char>, [bool; MAX_COMP_PREFIX_CHARS])> {
        let chars: Vec<char> = self.display.chars().collect();
        let at = (0..self.cursor).map(|i| self.token_width(i)).sum::<usize>().min(chars.len());
        let prefix_text = self.text_before(self.cursor);
        let mut trailing_han: Vec<char> = prefix_text.chars().rev().take_while(|&c| is_han(c)).take(MAX_COMP_PREFIX_CHARS).collect();
        if trailing_han.is_empty() {
            return None;
        }
        trailing_han.reverse();
        let mut han_units_match = [false; MAX_COMP_PREFIX_CHARS];
        let len = trailing_han.len();
        for k in 1..=len {
            if self.cursor >= k && at >= k && (self.cursor - k..self.cursor).all(|i| !self.is_punct(i)) && chars[at - k..at] == trailing_han[len - k..] {
                han_units_match[k - 1] = true;
            }
        }
        Some((trailing_han, han_units_match))
    }

    /// The table, the model and what is built from them (once per lexicon and model); `None` when the feature has no data.
    pub(super) fn digit_env(&mut self) -> Option<DigitEnv> {
        let (st, table) = (self.lm.clone()?, self.digit_table.clone()?);
        let key = (Arc::as_ptr(&st.capped) as usize, st.lm.identity());
        let rho_run = self.run_reorder.filter(|_| self.has_room(RUN_ROOM)).unwrap_or(self.reorder.0);
        let reorder = self.english_reversal_guard.then_some((self.reorder.0, self.reorder.1, rho_run));
        if let Some(c) = self.digit_cache.clone().filter(|c| c.key == key) {
            return Some(DigitEnv { st, table, cache: c, profile: self.profile, reorder });
        }
        #[cfg(test)]
        WORD_TABLES_BUILT.with(|c| c.set((c.get().0 + 1, c.get().1)));
        let idx = st.capped.predict_index(&st.lm);
        crate::lap!("digit_idx");
        let legal = st.capped.legal();
        crate::lap!("digit_legal");
        let words = idx.digit_words_shared_sharded(&table.all_words_sharded());
        crate::lap!("digit_words");
        let sums = DigitSums::build(&table, idx, &words);
        crate::lap!("digit_sums");
        let after = AfterDigits::build(idx, &st.lm, &table, &sums, &words);
        crate::lap!("digit_after");
        st.capped.start_totals(&st.lm);
        crate::lap!("digit_starts");
        let cache = Arc::new(DigitCache { key, legal, words, sums, after });
        self.digit_cache = Some(cache.clone());
        Some(DigitEnv { st, table, cache, profile: self.profile, reorder })
    }

    /// The text before the cursor as the context sees it: the left context and the display up to the cursor.
    fn text_before(&self, units: usize) -> String {
        let chars: Vec<char> = self.display.chars().collect();
        let at = (0..units).map(|i| self.token_width(i)).sum::<usize>().min(chars.len());
        format!("{}{}", self.left, chars[..at].iter().collect::<String>())
    }

    /// `lm::history(context_key(text))` as an owned string (`<s>` for none).
    fn history_of(&self, st: &LmState, text: &str) -> String {
        let key = context_key(text);
        history(if key == crate::learn::SENTINEL { "" } else { &key }, &st.lm).to_string()
    }

    /// The run's context when it starts at the cursor.
    pub(super) fn run_ctx(&self, st: &LmState) -> String {
        self.history_of(st, &self.text_before(self.cursor))
    }

    /// docs/spec/english-mixed.md §7.6: the history word `v` of the digit context at the cursor start, or `None` when the text before the cursor does not
    /// end in digits. An open run says so by its own counts and its `ctx`; without one, the digit tokens left of the cursor do, with the
    /// text before the first of them as the context.
    pub(super) fn digit_pred_v(&self, st: &LmState) -> Option<String> {
        if !self.digits_active() {
            return None;
        }
        if let Some(r) = &self.drun {
            return (r.emitted.len() + r.m >= 1).then(|| r.ctx.clone());
        }
        let group = (0..self.cursor).rev().take_while(|&i| digit_of(&self.syls[i]).is_some()).count();
        (group > 0).then(|| self.history_of(st, &self.text_before(self.cursor - group)))
    }

    /// The keys as digit tokens at the cursor, one unit each; they go out together, so a number typed in front of other text stays whole when it
    /// reaches `MAX_SYLLABLES`. Returns what was sent then. The previous key's tail is not part
    /// of that commit (`take_commit` sends what `shown` shows, unfinished symbols included): it is dropped first, and every caller sets
    /// the tail it wants after this call (`set_pend_from`, `clear_pend`, or `apply_pred_at` which clears it).
    fn emit_tokens(&mut self, keys: &[char]) -> Result<String, EngineError> {
        if !keys.is_empty() {
            self.clear_pend();
        }
        let mut commit = String::new();
        for (i, &k) in keys.iter().enumerate() {
            self.d_emitted += 1;
            commit.push_str(&self.insert_token_inner(token_reading(k), Some(k.to_string()), None, false, true, i + 1 < keys.len())?.commit);
        }
        Ok(commit)
    }

    /// The unfinished syllable is the keys `tail` (mirrored in the columns and the shadow); none clears it.
    fn set_pend_from(&mut self, tail: &[char]) {
        self.clear_pend();
        for &k in tail {
            if let Some((col, sym)) = Layout::Standard.symbol_of(k) {
                self.shadow_push(k, col);
                self.pend[col] = Some(sym);
            }
        }
    }

    fn trace(&mut self, run: &DRun, flush: usize, dec: &Decision) {
        #[cfg(feature = "pred-probe")]
        self.pred_probe_decide(&dec.probe);
        if let Some(t) = &mut self.dtrace {
            t.push(DigitEvent {
                ctx: run.ctx.clone(),
                buf: run.buf.iter().collect(),
                flush,
                splits: dec.splits.iter().map(|s| (s.m, s.t, s.score)).collect(),
                choice: dec.pick.map(|i| (dec.splits[i].m, dec.splits[i].t)),
            });
        }
    }

    /// (m, t) of the pick; with no legal split at all (not reachable for a key of the alphabet) every key is a digit.
    fn picked(dec: &Decision, n: usize) -> (usize, usize) {
        dec.pick.map_or((n, 0), |i| (dec.splits[i].m, dec.splits[i].t))
    }

    /// A slash inside an explicit date is not ㄥ. Check the full run,
    /// including keys that have already left the four-key buffer. A lone
    /// digit before the slash is ambiguous (2 / 3 is 等), so leave it alone.
    fn numeric_pick(run: &DRun, dec: &Decision) -> (usize, usize) {
        let pick = Self::picked(dec, run.buf.len());
        let len = run.emitted.len() + run.buf.len();
        if pick.1 == 0 || !(3..=10).contains(&len) || !run.buf.contains(&'/') {
            return pick;
        }
        let keys: String = run.emitted.iter().chain(&run.buf).collect();
        let mut parts = keys.split('/');
        let first = parts.next().unwrap_or_default();
        let month = match first.len() {
            4 if first.bytes().all(|b| b.is_ascii_digit()) => parts.next().unwrap_or_default(),
            2 => first,
            _ => return pick,
        };
        let Some(day) = parts.next() else { return pick };
        let field = |s: &str, max: u8| s.len() <= 2 && s.parse::<u8>().is_ok_and(|n| (1..=max).contains(&n));
        if parts.next().is_none() && field(month, 12) && (day.is_empty() || day == "0" || field(day, 31)) {
            (run.buf.len(), 0)
        } else {
            pick
        }
    }

    /// The buffered keys become tokens and the run ends (a setting that ends English mixing, `reset(Commit)`, a boundary key). Returns what a
    /// unit that reaches `MAX_SYLLABLES` sent and whether there was a run.
    pub(super) fn digit_flush(&mut self) -> Result<(String, bool), EngineError> {
        self.digit_end(false)
    }

    /// `digit_flush`, or (`by_screen`, docs/spec/english-mixed.md §7.5) keep the scored tail as an
    /// unfinished syllable. A provisional preview still allows Down/Enter to take the number.
    pub(super) fn digit_end(&mut self, by_screen: bool) -> Result<(String, bool), EngineError> {
        self.last_digits = None; // docs/spec/english-mixed.md §7.7: the other reading of a syllable that closed goes with a setting that ends the feature
        self.reread = None;
        let Some(run) = self.drun.take() else { return Ok((String::new(), false)) };
        if run.rejoined.is_some() {
            // The complete reading is already in pend. Leave it there for Down,
            // Enter and changes of settings, just like an in-order syllable.
            return Ok((String::new(), true));
        }
        let m = if by_screen { run.scored_m.min(run.buf.len()) } else { run.buf.len() };
        let commit = self.emit_tokens(&run.buf[..m])?;
        self.d_shown = run.emitted.len() + m;
        self.set_pend_from(&run.buf[m..]);
        self.pred_dirty = true;
        Ok((commit, true))
    }

    /// `set_english(false)` and `set_abbreviation(true)`: the flushed digits first in the commit, the row recomputed for what stands now.
    pub(super) fn settle_with(&mut self, (commit, had_run): (String, bool)) -> Result<Output, EngineError> {
        if had_run {
            #[cfg(feature = "pred-probe")]
            let pp = self.pred_probe_begin("settle_with");
            self.recompute_pred();
            #[cfg(feature = "pred-probe")]
            self.pred_probe_end(pp);
        }
        let mut o = self.settle_run()?;
        o.commit.insert_str(0, &commit);
        Ok(o)
    }

    /// `digit_start_body`, timed (feature `pred-probe`).
    #[cfg(feature = "pred-probe")]
    pub(super) fn digit_start(&mut self, k: Key) -> Result<Option<Output>, EngineError> {
        let t = self.pred_probe_digit_begin("start");
        let r = self.digit_start_body(k);
        self.pred_probe_digit_end(t);
        r
    }

    #[cfg(not(feature = "pred-probe"))]
    pub(super) fn digit_start(&mut self, k: Key) -> Result<Option<Output>, EngineError> {
        self.digit_start_body(k)
    }

    /// A key that opens a run (hook 2 of `dispatch`): a key of the alphabet with no unfinished syllable and no window. `None`: not ours.
    fn digit_start_body(&mut self, k: Key) -> Result<Option<Output>, EngineError> {
        if !(self.digits_active() && k.kind == KeyKind::Char && k.modifiers == 0 && is_alphabet(k.ch)) {
            return Ok(None);
        }
        if self.pend.iter().any(Option::is_some) || !self.pend_prev.is_empty() || self.cands.is_some() || !self.run.is_empty() {
            return Ok(None);
        }
        let Some(env) = self.digit_env() else { return Ok(None) };
        let ctx = self.run_ctx(&env.st);
        let c = k.ch;
        self.pred_dirty = true;
        if Layout::Standard.key_tone_mark(c).is_some() {
            // A tone key cannot be a tail alone: a digit token that opens the run (replaces rule 22a and rule 16's eating).
            let mut run = DRun { ctx, emitted: Vec::new(), buf: Vec::new(), m: 0, scored_m: 0, rejoined: None };
            self.reread_into(&mut run, &[c])?;
            let commit = self.emit_tokens(&[c])?;
            run.emitted.push(c);
            self.d_shown = run.emitted.len();
            self.drun = Some(run);
            return Ok(Some(self.view(true, commit)));
        }
        let mut run = DRun { ctx, emitted: Vec::new(), buf: vec![c], m: 0, scored_m: 0, rejoined: None };
        let dec = env.scorer().decide(&run.ctx, &run.emitted, &run.buf, None, None, false, true, env.reorder, None, false);
        self.trace(&run, 0, &dec);
        run.scored_m = Self::picked(&dec, 1).0;
        run.m = run.scored_m;
        self.set_pend_from(&run.buf[run.m..]);
        self.d_shown = run.m;
        self.drun = Some(run);
        self.reread_keep();
        Ok(Some(self.view(true, String::new())))
    }

    /// `digit_run_key_body`, timed (feature `pred-probe`).
    #[cfg(feature = "pred-probe")]
    pub(super) fn digit_run_key(&mut self, k: Key) -> Result<Output, EngineError> {
        let t = self.pred_probe_digit_begin("run");
        let r = self.digit_run_key_body(k);
        self.pred_probe_digit_end(t);
        r
    }

    #[cfg(not(feature = "pred-probe"))]
    pub(super) fn digit_run_key(&mut self, k: Key) -> Result<Output, EngineError> {
        self.digit_run_key_body(k)
    }

    /// Hook 1 of `dispatch`: every key while a run is open (docs/spec/english-mixed.md §7.4).
    fn digit_run_key_body(&mut self, k: Key) -> Result<Output, EngineError> {
        let c = (k.kind == KeyKind::Char && k.modifiers == 0).then_some(k.ch);
        // Up, Esc and boundary keys (in particular Down, which rebuilds the
        // prediction row) keep the same path as any other unfinished reading.
        if matches!(k.kind, KeyKind::Backspace | KeyKind::Space) || c.is_some() {
            if let Some(n) = self.drun.as_ref().and_then(|r| r.rejoined) {
                return self.rejoined_key(k, n);
            }
        }
        match (k.kind, c) {
            (KeyKind::Char, Some(c)) if is_alphabet(c) => self.drun_alphabet(c),
            (KeyKind::Space, _) => self.drun_space(k),
            (KeyKind::Char, Some(c)) if Layout::Standard.symbol_of(c).is_some() => self.drun_tail_key(c),
            (KeyKind::Backspace, _) => self.drun_backspace(k),
            // Not in docs/spec/english-mixed.md §7.4's list of boundary keys, so as today: behind an unfinished syllable the key does nothing.
            (KeyKind::Up, _) => {
                self.pred_dirty = true; // the row was taken at the top of `dispatch`
                self.mark_noop(); // changes nothing: the short-word mark stays, by the same rule as every other arm that does nothing
                self.handled()
            }
            (KeyKind::Esc, _) => {
                // Same as rule 12: the buffer and the tail go, the tokens stay.
                self.drun = None;
                self.clear_pend();
                self.pred_dirty = true;
                self.handled()
            }
            _ => self.drun_boundary(k),
        }
    }

    /// Standard layout, e.g. 2 0 j = ㄉ ㄢ ㄨ. Only fill a missing medial,
    /// never reorder an arbitrary run of digits or replace an occupied column.
    pub(super) fn with_late_medial(&self, a: char, b: char, c: char) -> Option<String> {
        if !self.english_reversal_guard {
            return None;
        }
        let (0, initial) = Layout::Standard.symbol_of(a)? else { return None };
        let (2, final_) = Layout::Standard.symbol_of(b)? else { return None };
        let (1, medial) = Layout::Standard.symbol_of(c)? else { return None };
        Some([initial, medial, final_].into_iter().collect())
    }

    fn rejoined_key(&mut self, k: Key, split: usize) -> Result<Output, EngineError> {
        let Some(mut run) = self.drun.take() else { return self.handled() };
        if k.kind == KeyKind::Backspace {
            run.rejoined = None;
            self.drun = Some(run);
            return self.drun_backspace(k);
        }
        // Only keep the new reading if it takes this tone. A further symbol
        // can disprove the boundary (20 j i 3 = 20我), as can an absent tone.
        // Preserve the established digit + ㄧˋ (億) interpretation of 20 u 4.
        let tone = if k.kind == KeyKind::Space { Some(0) } else { Layout::Standard.tone_of(k.ch) };
        if let Some(t) = tone {
            let reading = self.pending() + TONE_MARKS[t];
            let amount = split == 2 && run.buf[..split].iter().all(char::is_ascii_digit) && run.buf[2] == 'u' && TONE_MARKS[t] == "ˋ";
            if !amount && (self.lex.has_single(&reading) || self.tone3_accepts(&reading).is_some()) {
                return self.dispatch(k);
            }
        }
        let (digits, tail) = run.buf.split_at(split);
        let commit = self.emit_tokens(digits)?;
        self.d_shown = split;
        self.set_pend_from(tail);
        self.note_late(&run, digits, tail);
        self.late_in = self.late.take();
        let mut out = self.dispatch(k)?;
        out.commit.insert_str(0, &commit);
        Ok(out)
    }

    /// A key of the alphabet: it joins the buffer (the oldest key leaves it as a token when there are five) and the splits are scored again.
    fn drun_alphabet(&mut self, c: char) -> Result<Output, EngineError> {
        let (Some(env), Some(mut run)) = (self.digit_env(), self.drun.take()) else { return self.handled() };
        let mut prev_d = run.emitted.len() + run.scored_m;
        run.buf.push(c);
        let mut flushed = Vec::new();
        while run.buf.len() > MAX_BUF {
            flushed.push(run.buf.remove(0));
        }
        run.emitted.extend(&flushed);
        let commit = self.emit_tokens(&flushed)?;
        prev_d += self.reread_into(&mut run, &flushed)?;
        let tone = Layout::Standard.key_tone_mark(c).is_some();
        let zhuyin_first_d0 = self.digit_reorder_zhuyin_first && self.english_reversal_guard;
        let want_a5 = zhuyin_first_d0 && run.emitted.is_empty() && tone;
        let want_orphan = self.tone3 && run.emitted.is_empty() && c == '7';
        let comp_match = (want_a5 || want_orphan).then(|| self.comp_prefix_match()).flatten();
        let comp = comp_match.map(|(trailing_han, han_units_match)| CompCtx {
            capped: &env.st.capped,
            trailing_han,
            cursor_syls: &self.syls[..self.cursor],
            han_units_match,
            rho_comp: self.rho_comp,
            allow_a5_comp: want_a5,
            allow_orphan_neutral: want_orphan,
        });
        let dec = env.scorer().decide(&run.ctx, &run.emitted, &run.buf, None, Some(prev_d), tone, true, env.reorder, comp.as_ref(), zhuyin_first_d0);
        self.trace(&run, flushed.len(), &dec);
        let (m, t) = Self::numeric_pick(&run, &dec);
        if tone && t > 0 {
            // The tail is a complete syllable: the run ends, the syllable is made as rule 10 makes it.
            let tone_no = Layout::Standard.tone_of(c).unwrap_or(0);
            let tail = run.buf[m..run.buf.len() - 1].to_vec();
            // docs/spec/english-mixed.md §7.4 "復原": the whole run became a syllable its keys do not spell in order.
            let reread = (self.run_reorder.is_some() && run.emitted.is_empty() && m == 0 && is_digit_run_syllable(&run.buf) && env.cache.legal.tail_units(&run.buf).is_none())
                .then(|| (run.buf.clone(), run.ctx.clone(), self.fixed.clone()));
            let o = self.drun_finish(run, m, &tail, tone_no, commit)?;
            if let (Some((keys, ctx, fixed)), true, Some(at)) = (reread, o.commit.is_empty(), self.cursor.checked_sub(1)) {
                self.reread = Some(Reread { keys, ctx, syl: self.syls[at].clone(), at, fixed });
            }
            return Ok(o);
        }
        if tone {
            let certain = run.buf.clone(); // no split has a tone key inside its tail, so these keys are digits for good
            self.reread_into(&mut run, &certain)?;
        }
        run.scored_m = m;
        run.m = if tone { m } else { env.preview_digits(&run, &dec) };
        self.set_pend_from(&run.buf[run.m..]);
        self.d_shown = run.emitted.len() + run.m;
        self.drun = Some(run);
        self.reread_keep();
        self.pred_dirty = true;
        Ok(self.view(true, commit))
    }

    /// The tail of the pick closes a syllable (`tone_no` 0: Space): the first `m` buffered keys become tokens, the syllable is made, the run ends.
    fn drun_finish(&mut self, run: DRun, m: usize, symbols: &[char], tone_no: usize, mut commit: String) -> Result<Output, EngineError> {
        commit.push_str(&self.emit_tokens(&run.buf[..m])?);
        self.d_shown = run.emitted.len() + m;
        self.set_pend_from(symbols);
        let tail_keys: String = run.buf[m..].iter().collect();
        let mut o = self.finish_syllable(tone_no, Vec::new(), false)?;
        // docs/spec/english-mixed.md §7.7: the keys stay available as the other reading of this syllable, unless the syllable went out with a `MAX_SYLLABLES`-unit commit.
        if o.commit.is_empty() || self.cursor > 0 {
            self.last_digits = Some(tail_keys);
        }
        o.commit.insert_str(0, &commit);
        Ok(o)
    }

    fn drun_space(&mut self, k: Key) -> Result<Output, EngineError> {
        let (Some(env), Some(run)) = (self.digit_env(), self.drun.take()) else { return self.handled() };
        let prev_d = run.emitted.len() + run.scored_m;
        let zhuyin_first_d0 = self.digit_reorder_zhuyin_first && self.english_reversal_guard;
        let comp_match = (zhuyin_first_d0 && run.emitted.is_empty()).then(|| self.comp_prefix_match()).flatten();
        let comp = comp_match.map(|(trailing_han, han_units_match)| CompCtx {
            capped: &env.st.capped,
            trailing_han,
            cursor_syls: &self.syls[..self.cursor],
            han_units_match,
            rho_comp: self.rho_comp,
            allow_a5_comp: true,
            allow_orphan_neutral: false,
        });
        let dec = env.scorer().decide(&run.ctx, &run.emitted, &run.buf, Some(' '), Some(prev_d), true, true, env.reorder, comp.as_ref(), zhuyin_first_d0);
        self.trace(&run, 0, &dec);
        let (m, t) = Self::numeric_pick(&run, &dec);
        if t > 0 {
            let tail = run.buf[m..].to_vec();
            return self.drun_finish(run, m, &tail, 0, String::new());
        }
        // The digits win: the buffer becomes tokens and the Space is sent again (it types a space after digits).
        let commit = self.emit_tokens(&run.buf)?;
        self.reread_restore(&run.buf)?;
        self.d_shown = run.emitted.len() + run.buf.len();
        self.clear_pend();
        // docs/spec/keys-and-composition.md §4.1.4: the run's own Space, so the Space preference does not take it.
        self.space_hold = true;
        let o = self.dispatch(k);
        self.space_hold = false;
        let mut o = o?;
        o.commit.insert_str(0, &commit);
        Ok(o)
    }

    /// A Zhuyin key that is not in the alphabet can only be in the tail: the best legal tail ends the run; none: every key is a digit and the key
    /// opens a syllable of its own (rule 14).
    fn drun_tail_key(&mut self, c: char) -> Result<Output, EngineError> {
        let (Some(env), Some(run)) = (self.digit_env(), self.drun.take()) else { return self.handled() };
        let prev_d = run.emitted.len() + run.scored_m;
        let dec = env.scorer().decide(&run.ctx, &run.emitted, &run.buf, Some(c), Some(prev_d), false, true, env.reorder, None, false);
        self.trace(&run, 0, &dec);
        self.pred_dirty = true;
        // Only extend a pair already shown as Zhuyin. If even one digit
        // was visible (02, 第20, 120), keep the original numeric decision.
        if run.m == 0 && run.emitted.is_empty() && run.buf.len() == 2 && self.reread_in.is_none() {
            if let Some(base) = self.with_late_medial(run.buf[0], run.buf[1], c) {
                if TONE_MARKS.iter().any(|mark| self.lex.has_single(&format!("{base}{mark}"))) {
                    let mut run = run;
                    run.rejoined = Some(Self::picked(&dec, 2).0);
                    run.scored_m = 0;
                    run.buf.push(c);
                    self.set_pend_from(&run.buf);
                    self.drun = Some(run);
                    self.d_shown = 0;
                    return self.handled();
                }
            }
        }
        let Some(pick) = dec.pick else {
            let commit = self.emit_tokens(&run.buf)?;
            self.d_shown = run.emitted.len() + run.buf.len();
            self.clear_pend();
            if let Some((col, sym)) = Layout::Standard.symbol_of(c) {
                self.start_syllable(c, col, sym);
            }
            self.note_late(&run, &run.buf, &[c]);
            self.reread_behind_late(&run, &run.buf)?;
            return Ok(self.view(true, commit));
        };
        let m = dec.splits[pick].m;
        let commit = self.emit_tokens(&run.buf[..m])?;
        self.d_shown = run.emitted.len() + m;
        let tail: Vec<char> = run.buf[m..].iter().copied().chain([c]).collect();
        self.set_pend_from(&tail);
        self.note_late(&run, &run.buf[..m], &tail);
        self.reread_behind_late(&run, &run.buf[..m])?;
        Ok(self.view(true, commit))
    }

    /// docs/spec/english-mixed.md §7.4 "待歸鍵": a run ended by a key outside the alphabet made digit tokens of `emit` (the buffered keys that show as digits, or all
    /// of them), and the syllable now being typed is `tail`. Remember the last two of `emit` at most, nearest the cursor first taken, as long as each sits in a
    /// column of its own that `tail` and the keys already taken leave free: the next key may find them to be the front of that syllable. Only with the
    /// reversal guard on (a digit-alphabet key is then a candidate for the syllable's column order).
    fn note_late(&mut self, run: &DRun, emit: &[char], tail: &[char]) {
        if !self.english_reversal_guard {
            return;
        }
        let col = |k: char| Layout::Standard.symbol_of(k).map(|x| x.0);
        let mut used: Vec<usize> = tail.iter().filter_map(|&k| col(k)).collect();
        let mut n = 0;
        for &k in emit.iter().rev().take(2) {
            match col(k) {
                Some(c) if !used.contains(&c) => {
                    used.push(c);
                    n += 1;
                }
                _ => break,
            }
        }
        if n > 0 {
            let cut = emit.len() - n;
            self.late = Some(Late { keys: emit[cut..].to_vec(), before: run.emitted.iter().chain(&emit[..cut]).copied().collect(), ctx: run.ctx.clone(), dup: false });
        }
    }

    /// docs/spec/english-mixed.md §7.4 "復原": the keys `certain`, right behind the `Reread` syllable, are digits for good. When one of them is 0-9 (a mark alone also follows a
    /// syllable: `吧...`), the syllable was a number too: the composition goes back to what it was before the syllable, and its three keys and the tokens
    /// behind it go in as digit tokens, as if the syllable had never been read. The unfinished syllable is not touched. Returns the record when that happened.
    fn reread_restore(&mut self, certain: &[char]) -> Result<Option<Reread>, EngineError> {
        if !certain.iter().any(char::is_ascii_digit) {
            return Ok(None);
        }
        let Some(mut r) = self.reread_in.take() else { return Ok(None) };
        let end = self.cursor;
        let ok = self.english_reversal_guard
            && self.digits_active()
            && r.at < end
            && self.syls[r.at] == r.syl
            && self.syls[r.at + 1..end].iter().all(|u| digit_of(u).is_some())
            && self.has_room(REREAD_ROOM);
        if !ok {
            return Ok(None);
        }
        let behind: Vec<char> = self.syls[r.at + 1..end].iter().filter_map(|u| digit_of(u)).collect();
        self.syls.drain(r.at..end);
        self.cut_as_typed(r.at, end);
        self.fixed = std::mem::take(&mut r.fixed);
        self.cursor = r.at;
        self.d_emitted += r.keys.len(); // `behind` was counted when it became tokens
        for &k in r.keys.iter().chain(&behind) {
            self.insert_token_inner(token_reading(k), Some(k.to_string()), None, false, true, false)?;
        }
        self.pred_dirty = true;
        Ok(Some(r))
    }

    /// Whether `n` more units stay below the count that sends the composition.
    fn has_room(&self, n: usize) -> bool {
        self.syls.len() + n < MAX_SYLLABLES
    }

    /// `reread_restore` while `run` stays open: the keys that came back are the front of the run. Returns how many they are.
    fn reread_into(&mut self, run: &mut DRun, certain: &[char]) -> Result<usize, EngineError> {
        let Some(r) = self.reread_restore(certain)? else { return Ok(0) };
        let n = r.keys.len();
        run.emitted.splice(0..0, r.keys);
        run.ctx = r.ctx;
        Ok(n)
    }

    /// `reread_restore` after `run` ended at a key outside the alphabet that made tokens of `emit`: the late ones among them are not certain yet (`note_late` has
    /// run), and what stays late gets the front and the context the whole number has.
    fn reread_behind_late(&mut self, run: &DRun, emit: &[char]) -> Result<(), EngineError> {
        let certain: Vec<char> = match &self.late {
            Some(l) => l.before.clone(),
            None => run.emitted.iter().chain(emit).copied().collect(),
        };
        if let Some(r) = self.reread_restore(&certain)? {
            if let Some(l) = &mut self.late {
                l.before.splice(0..0, r.keys);
                l.ctx = r.ctx;
            }
        }
        self.reread_keep();
        Ok(())
    }

    /// The syllable behind the digits closed (`finish_syllable`, before it is put in): no token between it and the `Reread` syllable can rejoin anything.
    pub(super) fn reread_at_syllable(&mut self) -> Result<(), EngineError> {
        let Some(at) = self.reread_in.as_ref().map(|r| r.at) else { return Ok(()) };
        let certain: Vec<char> = self.syls.get(at + 1..self.cursor).unwrap_or_default().iter().filter_map(|u| digit_of(u)).collect();
        self.reread_restore(&certain).map(|_| ())
    }

    /// The current key leaves the question open: the record stays for the next one, as long as something (a run or tokens) follows the syllable.
    pub(super) fn reread_keep(&mut self) {
        let open = self.drun.is_some();
        self.reread = self.reread_in.take().filter(|r| open || self.cursor > r.at + 1);
    }

    /// A symbol key `ch` goes into column `col` of the syllable behind the late tokens (rule 9, before it is put in):
    /// - If `before` is empty and there is a single late key equal to `ch` (same exact keycap), keep it marked `dup = true` for the
    ///   same-syllable duplicate check at the closing key (docs/spec/english-mixed.md §7.4, issue #382). If another key later overwrites
    ///   that same column with a different keycap, drop it into `before` as a digit for good.
    /// - Otherwise, a late key of column `col`, and the ones before it, are digits for good (they move to `before`); the others stay late.
    pub(super) fn late_keep(&mut self, col: usize, ch: char) {
        if let Some(mut l) = self.late_in.take() {
            if l.before.is_empty() && l.keys.len() == 1 && l.keys[0] == ch {
                l.dup = true;
                self.late = Some(l);
                return;
            }
            if let Some(i) = l.keys.iter().rposition(|&k| Layout::Standard.symbol_of(k).map(|x| x.0) == Some(col)) {
                let gone: Vec<char> = l.keys.drain(..=i).collect();
                l.before.extend(gone);
                l.dup = false;
            }
            if !l.keys.is_empty() {
                self.late = Some(l);
            }
        }
    }

    /// At the closing key (`tone` 0 is Space) of the syllable typed behind late tokens (docs/spec/english-mixed.md §7.4): if the tokens are still right before the cursor
    /// (not sent in a `MAX_SYLLABLES` commit, no `pend_prev`), `Scorer::late_decision` says whether the last `take` of them rejoin the syllable; then
    /// those tokens go and their keys are put back in the columns, and the caller makes the syllable as it makes any.
    /// When `l.dup` is set (single stray duplicate digit key), `Scorer::late_dup_decision` decides whether to absorb that single token when the
    /// completed syllable matches the syllable immediately before the token.
    pub(super) fn late_merge(&mut self, l: Late, tone: usize) -> Result<bool, EngineError> {
        let k = l.keys.len();
        if !(self.english_reversal_guard && self.digits_active()) || !self.pend_prev.is_empty() || self.cursor < k {
            return Ok(false);
        }
        if !(0..k).all(|i| digit_of(&self.syls[self.cursor - k + i]) == Some(l.keys[i])) {
            return Ok(false);
        }
        let Some(env) = self.digit_env() else { return Ok(false) };
        let closing = if tone == 0 { ' ' } else { TONE_KEYS_STANDARD[tone - 1] };
        let pend_keys: Vec<char> = self.pend.iter().flatten().filter_map(|&s| Layout::Standard.key_of_symbol(s)).collect();
        if l.dup {
            if !l.before.is_empty() || k != 1 || self.cursor < 2 {
                return Ok(false);
            }
            let mut cur_syl: String = self.pend.iter().flatten().collect();
            cur_syl.push_str(TONE_MARKS[tone]);
            if self.syls[self.cursor - 2] != cur_syl {
                return Ok(false);
            }
            // Localized RHO_DUP_REPEAT (9.5) when >=2 consecutive identical syllables immediately precede the stray digit token
            // (e.g. `哈哈哈+[8]c8_`, where MAX_CONTEXT=2 caps history at `"哈哈"` with margin 9.67), while keeping global RHO_DUP (10.5)
            // for single-repetition cases (`發+8發` 9.77, `家+8家` 9.94) and preserving `發發+8發` (8.65) / `家家+8家` (6.40) as digits.
            let rho_dup = if self.cursor >= 3 && self.syls[self.cursor - 3] == cur_syl {
                crate::digits::RHO_DUP_REPEAT
            } else {
                crate::digits::RHO_DUP
            };
            let (wins, _, _) = env.scorer().late_dup_decision(&l.ctx, l.keys[0], &pend_keys, closing, rho_dup);
            if !wins {
                return Ok(false);
            }
            self.cursor -= 1;
            self.remove_syllable(self.cursor)?;
            return Ok(true);
        }
        let (rho, rho_sym) = self.reorder;
        let result = env.scorer().late_decision(&l.ctx, &l.before, &l.keys, &pend_keys, closing, rho, rho_sym);
        if let Some(t) = &mut self.ltrace {
            t.push(LateEvent { ctx: l.ctx.clone(), before: l.before.iter().collect(), keys: l.keys.iter().collect(), pend: pend_keys.iter().collect(), closing, rho, rho_sym, result });
        }
        let (Some(take), true, _, _) = result else { return Ok(false) };
        for _ in 0..take {
            self.cursor -= 1;
            self.remove_syllable(self.cursor)?;
        }
        for &key in &l.keys[k - take..] {
            if let Some((col, sym)) = Layout::Standard.symbol_of(key) {
                self.shadow_push(key, col); // ranked newest though typed first (docs/spec/english-mixed.md §14): it only orders the letters of a later revert to English
                self.pend[col] = Some(sym);
            }
        }
        Ok(true)
    }

    /// Backspace takes the last buffered key and scores again; with nothing buffered the run ends and the key is the ordinary one (rules 11, 18).
    fn drun_backspace(&mut self, k: Key) -> Result<Output, EngineError> {
        let (Some(env), Some(mut run)) = (self.digit_env(), self.drun.take()) else { return self.handled() };
        if run.buf.is_empty() {
            self.clear_pend();
            return self.dispatch(k);
        }
        run.buf.pop();
        if run.buf.is_empty() {
            run.scored_m = 0;
            run.m = 0;
            self.clear_pend();
        } else {
            // Only the display is scored again: no tail may close a syllable (that is a key's job).
            let dec = env.scorer().decide(&run.ctx, &run.emitted, &run.buf, None, None, false, false, None, None, false);
            self.trace(&run, 0, &dec);
            run.scored_m = Self::numeric_pick(&run, &dec).0;
            run.m = env.preview_digits(&run, &dec);
            self.set_pend_from(&run.buf[run.m..]);
        }
        self.d_shown = run.emitted.len() + run.m;
        if !(run.buf.is_empty() && run.emitted.is_empty()) {
            self.drun = Some(run);
        }
        self.pred_dirty = true;
        self.handled()
    }

    /// Whether a character key ends a run that is an unfinished syllable as the screen shows it: the key acts by one of key scheme 1's rows for an unfinished
    /// syllable (docs/spec/keys-and-composition.md §4.1.1, S1), under that scheme or by a key-habit detail (§4.1.5).
    fn s1_key_by_screen(&self, k: Key) -> bool {
        let (ms, m) = (self.key_scheme == 1, k.modifiers);
        if k.ch.is_ascii_alphabetic() && m & MOD_SHIFT != 0 {
            // In the full-width state the letter goes by that state's row, before the detail is asked.
            return if m == MOD_SHIFT && !self.fw() { self.shift_letter_is_unit(ms) } else { ms && (m == MOD_SHIFT || m == (MOD_SHIFT | MOD_CAPSLOCK)) };
        }
        if m == 0 && k.ch == '`' {
            return if self.symbol_menu_key(&k) { ms } else { self.leader_key_on(ms) };
        }
        ms && self.ms_punct_of(k.ch, m, true).is_some() && !self.shift_types_full(k.ch, m)
    }

    /// Any other key ends the run: the buffer becomes tokens (a tail without a tone is not a word, so its keys are digits), the row is
    /// recomputed for them (a window opened by this key lists it), and the key is handled as it would be. Down, Enter and Shift+Enter
    /// (docs/spec/english-mixed.md §7.5) end it as the screen shows it instead: the tail that shows as Zhuyin stays an unfinished syllable.
    fn drun_boundary(&mut self, k: Key) -> Result<Output, EngineError> {
        let by_screen = matches!(k.kind, KeyKind::Down | KeyKind::Enter)
            || (k.kind == KeyKind::Char && self.drun_is_s1() && self.s1_key_by_screen(k));
        let certain = (!by_screen).then(|| self.drun.as_ref().map(|r| r.buf.clone())).flatten().unwrap_or_default();
        let (commit, _) = self.digit_end(by_screen)?;
        self.reread_restore(&certain)?;
        self.reread_in = None;
        let tail = self.pend.iter().any(Option::is_some);
        if k.kind == KeyKind::Enter && !commit.is_empty() && self.syls.is_empty() && !tail {
            return Ok(self.view(true, commit)); // Enter that sent everything stops there (a unit that reaches `MAX_SYLLABLES` can leave tokens in a new composition)
        }
        self.pred_dirty = false;
        #[cfg(feature = "pred-probe")]
        let pp = self.pred_probe_begin("drun_boundary");
        self.recompute_pred();
        #[cfg(feature = "pred-probe")]
        self.pred_probe_end(pp);
        let mut o = self.dispatch(k)?;
        o.commit.insert_str(0, &commit);
        Ok(o)
    }

    /// A row item is chosen while a run is open (docs/spec/english-mixed.md §7.6): the buffered keys that show as digits become tokens (the item starts
    /// behind them), the tail is consumed like `pend`. Returns what a unit that reaches `MAX_SYLLABLES` sent.
    pub(super) fn digit_pre_pick(&mut self, p: &mut Pred) -> Result<String, EngineError> {
        let Some(run) = self.drun.take() else { return Ok(String::new()) };
        let mut commit = String::new();
        if run.m > 0 {
            commit = self.emit_tokens(&run.buf[..run.m])?;
            p.start = self.cursor; // only the cursor start is queried while digits are buffered
            // The item was keyed under the word before the buffered digits; behind digit tokens that is SENTINEL (the digits are not
            // Han), which is how `recompute_pred` keys an item once they are tokens.
            p.key = context_key(&self.text_before(self.cursor));
        }
        self.d_shown = run.emitted.len() + run.m;
        Ok(commit)
    }

    /// docs/spec/english-mixed.md §7.7, the second form: the longest syllable (at most four keys, the last a tone key) that the digit tokens ending at
    /// `end` could be, as (tokens, syllable, its first word).
    pub(super) fn digit_syllable_alt(&mut self, end: usize) -> Option<(usize, String, String)> {
        let env = self.digit_env()?;
        let keys: Vec<char> = (0..end).rev().map_while(|i| digit_of(&self.syls[i])).take(MAX_BUF).collect::<Vec<_>>().into_iter().rev().collect();
        for n in (2..=keys.len()).rev() {
            let tail = &keys[keys.len() - n..];
            let (body, last) = (&tail[..n - 1], tail[n - 1]);
            let Some(mark) = Layout::Standard.key_tone_mark(last) else { continue };
            let typed_syl = body
                .iter()
                .map(|&k| Layout::Standard.symbol_of(k).map(|x| x.1))
                .collect::<Option<String>>()
                .map(|mut s| {
                    s.push(mark);
                    s
                })
                .filter(|s| env.cache.legal.has_han_syllable(s));
            let syl = typed_syl.or_else(|| {
                self.english_reversal_guard
                    .then(|| env.cache.legal.tail_units_in_columns(tail))
                    .flatten()
                    .filter(|u| u.len() == 1)
                    .map(|u| u[0].chars.iter().chain(u[0].tone.iter()).collect::<String>())
                    .filter(|s| env.cache.legal.has_han_syllable(s))
            });
            if let Some(syl) = syl {
                // docs/spec/english-mixed.md §7.7: the entry that continues the text before the tokens. A word of the lexicon that the
                // last one or two Han characters and the entry make (its last syllable `syl`) wins, by the entry's in-word score
                // (`12點` then `0 1 4` gives 半 of 點半, not ㄅㄢˋ's first entry 辦); otherwise the bigram with the history word.
                let before = self.text_before(end - n);
                let han: Vec<char> = before.chars().rev().take_while(|&c| is_han(c)).take(MAX_COMP_PREFIX_CHARS).collect::<Vec<_>>().into_iter().rev().collect();
                let in_word = |w: &str| {
                    (1..=han.len()).rev().find_map(|k| {
                        let prefix: String = han[han.len() - k..].iter().collect();
                        let (syls, comp_lp) = self.lex.word_info(&format!("{prefix}{w}"))?;
                        (syls.last() == Some(&syl)).then_some(comp_lp - self.lex.best_word_score(&prefix)?)
                    })
                };
                let v = self.history_of(&env.st, &before);
                let lam = env.st.lm.scoring(self.profile).lam;
                let entries = self.lex.entries(std::slice::from_ref(&syl));
                let best = |score: &dyn Fn(&str, f64) -> Option<f64>| {
                    entries.iter().filter_map(|(w, lp)| Some((score(w, *lp)?, w.as_str()))).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, w)| w.to_string())
                };
                let word = best(&|w, _| in_word(w)).or_else(|| best(&|w, lp| Some(env.st.lm.word(lam, &v, w, lp))))?;
                return Some((n, syl, word));
            }
        }
        None
    }

    /// The last item of a window (docs/spec/english-mixed.md §7.7) was chosen. Returns what a unit that reaches `MAX_SYLLABLES` sent.
    pub(super) fn choose_digit_alt(&mut self, alt: DigitAlt, word: String) -> Result<String, EngineError> {
        self.pred_dirty = true;
        match alt {
            DigitAlt::Digits(keys) => {
                // The syllable before the cursor goes, its digit keys come in its place one unit each.
                self.cursor = self.cursor.saturating_sub(1);
                self.remove_syllable(self.cursor)?;
                let keys: Vec<char> = keys.chars().collect();
                self.emit_tokens(&keys)
            }
            DigitAlt::Syllable { n, syl } => {
                for _ in 0..n {
                    self.cursor = self.cursor.saturating_sub(1);
                    self.remove_syllable(self.cursor)?;
                }
                // Like the Chinese item of an English token's list: the word is fixed, nothing is learned.
                Ok(self.insert_token(syl, Some(word), None)?.commit)
            }
        }
    }
}
