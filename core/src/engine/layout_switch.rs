//! Switching the keyboard layout of an engine in place (docs/spec/c-abi.md §4.2, §5.2): the models, the lexicon, the packs, the settings and the learner
//! stay as they are, and everything typed so far goes. The engine is then the one built with the new layout and the same settings and learning file,
//! output for output (`tests`).
//!
//! Two layouts look their input up in a table made from the lexicon: Double Pinyin (`Lexicon::toneless`) and Hanyu Pinyin (`Engine::pattern_index`).
//! Loading a model builds the table of the engine's layout on the spot. A switch gives the old layout's table up and leaves the new one's to a
//! thread; both sit in a cell that is filled once, by that thread or by the first key that needs the table, whichever comes first, and the other one
//! waits. So a key never reads a table of the wrong layout or lexicon, only a finished one.

use super::*;
use crate::pattern::PatternIndex;
use std::sync::OnceLock;
use std::thread::JoinHandle;

/// The cell of an engine's pattern index (`Engine::pattern_index`).
pub(super) type PatternCell = Arc<OnceLock<Arc<PatternIndex>>>;

/// Building one table: holds the lexicon and the cell, nothing of the engine, so it may run on any thread and outlive the engine.
pub(super) type TableBuild = Box<dyn FnOnce() + Send>;

/// Every field of `Engine`, by what a layout switch does with it. A new field does not compile until it is in one of the three lists.
macro_rules! engine_fields {
    (kept: $($kept:ident)*; cleared: $($cleared:ident)*; switched: $($switched:ident)*;) => {
        #[allow(dead_code)]
        fn every_field_is_listed(e: &Engine) {
            let Engine {
                $($kept: _,)*
                $($cleared: _,)*
                $($switched: _,)*
                #[cfg(feature = "pred-probe")]
                pred_probe: _, // kept: a measurement
                #[cfg(test)]
                lift_uncached: _, // kept: a test arm
                #[cfg(test)]
                no_scores: _, // kept: a test arm
                #[cfg(test)]
                score_counts: _, // kept: a test's counters
            } = e;
        }

        /// The fields a switch has to reset, each with the way to keep its value from being reset (`tests`).
        #[cfg(test)]
        pub(super) const RESET_FIELDS: &[(&str, fn(&mut Engine, &mut Engine))] = &[
            $((stringify!($cleared), |a, b| std::mem::swap(&mut a.$cleared, &mut b.$cleared)),)*
            $((stringify!($switched), |a, b| std::mem::swap(&mut a.$switched, &mut b.$switched)),)*
        ];
    };
}

engine_fields! {
    // The same in every layout, or a setting's plain value that is read against the layout each time it is used (`effective_fuzzy`, `shadow_on`,
    // `ascii_on`, `digits_active`, `letters_pick`, the punctuation layouts): nothing here was worked out from the layout.
    kept:
        lex asset_mode data_dir predidx_error packimg_error lmidx_error lm profile demote punct punct_custom predict_on cand_vertical candidate_forward ctrl_punct
        shift_punct backtick_key shift_letter space_behavior key_scheme vertical_expand punct_layout sym_menu symbol_menu_override letter_select full_width half_punct_mask abbr cand_len_cap scan_gate
        pred_async pred_model pred_catch_ups recur_on pool_recur_on learning learning_read newword subspans eps_global eps_sinit learner store user user_score
        marking_on write_failed must_rewrite faded keep_owed forgotten clear_owed last_full appended today learn_panic forget_panic tinylm colloquial
        reading_decode word_boost word_boost_file word_boost_source derived derived_error word_boost_on word_boost_value rerank_on rerank_level learn_guard rerank_pool english
        english_raw_preedit english_overwrite english_key_order english_reversal_guard english_lower_first english_official_case english_keep_lower ascii auto_on auto_table auto_params fuzzy tone3 digit_table mixed mixed_bonus en_index en_complete
        digit_cache en_table en_words dtrace reorder run_reorder digit_reorder_zhuyin_first rho_comp ltrace decodes shuangpin_scheme
        table_thread full_width_keys;
    // `clear_all` resets it (`pinyin` but for its `front`).
    cleared:
        path unigram_spans syls slips_held cursor pend pend_tone backtick_leader punct_popup pend_prev fixed as_typed mark display cands pred pred_sel pred_chain pred_gen
        pred_live pred_owed pred_job left left_full left_cut recur recur_gen paused sinit guard_skips fuzzy_skips generation rerank_job shadow_key
        typed split_keys revert_point last_short pend_dup pend_rev pend_plain last_auto run run_lower run_ascii run_rev long_run_start drun last_digits late late_in reread reread_in
        flypy pinyin zhuyin_caches lift_caches flypy_cache barred tray;
    // `clear_all` leaves it, or drops it only with the rest of a composition's leftovers (`drop_leftovers`): `set_layout` resets it itself.
    switched:
        layout shuangpin_fkb pattern_index up_run left_fresh commit_out ls_now la_now ld_now forgot cap free held scores_stale pred_dirty space_hold
        space_english reverted split auto_point auto_event noop eaten depth d_shown d_emitted;
}

impl Engine {
    /// docs/spec/c-abi.md §4.2: switches the keyboard layout in place. The same layout: nothing changes, the composition included, and the current
    /// snapshot comes back. Another one: the composition, the candidates, the prediction row, the left text and the jobs in flight are dropped as a
    /// scheme switch drops them; the settings, the models and what was learned stay. Never waits for the new layout's table.
    pub fn set_layout(&mut self, layout: Layout) -> Output {
        self.set_layout_with(layout, |build| std::thread::Builder::new().name("shanjie-layout-table".into()).spawn(build).ok())
    }

    /// `set_layout` with the way to start a thread: the tests hold the build, or fail to start it.
    fn set_layout_with(&mut self, layout: Layout, spawn: impl FnOnce(TableBuild) -> Option<JoinHandle<()>>) -> Output {
        if layout == self.layout {
            return self.view(true, String::new());
        }
        self.setting_changed();
        self.clear_all();
        // What `clear_all` leaves, because the next key resets it or never reads it. All of it goes here, so that no key has to be relied on.
        self.left_fresh = false;
        self.commit_out = None;
        self.forgot = Vec::new();
        self.free = Vec::new();
        self.held = Vec::new();
        self.scores_stale = false;
        self.pred_dirty = false;
        self.space_hold = false;
        self.space_english = false;
        self.reverted = None;
        self.split = false;
        self.auto_point = None;
        self.noop = false;
        self.eaten = false;
        self.depth = 0;
        self.d_shown = 0;
        self.d_emitted = 0;
        // The memory only the old layout used: its table and the decode caches, which `clear_all` empties but does not give back.
        self.zhuyin_caches = Vec::new();
        self.lift_caches = Vec::new();
        self.flypy_cache = TonelessDecodeCache::default();
        self.pinyin.trim_caches(true);
        match self.layout {
            Layout::Flypy => {
                self.shuangpin_fkb = None;
                self.lex.drop_toneless();
            }
            Layout::Pinyin => self.pattern_index = None,
            Layout::Standard | Layout::Eten => {}
        }
        self.layout = layout;
        // One thread at a time: while an earlier one still works, the first key builds the table itself.
        if self.table_thread.as_ref().is_none_or(|t| t.is_finished()) {
            self.table_thread = self.layout_table().and_then(spawn);
        }
        self.view(true, String::new())
    }

    /// What building the table of the engine's layout takes; `None` when the layout has none, it is there already, or there is no model yet to
    /// build it for (`install_lm` builds it then).
    pub(super) fn layout_table(&mut self) -> Option<TableBuild> {
        match self.layout {
            Layout::Flypy => {
                let (lex, cell) = (self.lex.clone(), self.lex.toneless_cell());
                cell.get().is_none().then(|| -> TableBuild {
                    Box::new(move || {
                        cell.get_or_init(|| crate::flypy::TonelessIndex::build(&lex));
                    })
                })
            }
            Layout::Pinyin => {
                let (lex, cell) = self.pattern_cell()?;
                cell.get().is_none().then(|| -> TableBuild {
                    Box::new(move || {
                        cell.get_or_init(|| Arc::new(PatternIndex::new(&lex)));
                    })
                })
            }
            Layout::Standard | Layout::Eten => None,
        }
    }

    /// The lexicon this engine decodes with and the cell of its pattern index: the one there is, or a new empty one when the lexicon changed since.
    /// `None` before a language model is loaded.
    pub(super) fn pattern_cell(&mut self) -> Option<(Arc<Lexicon>, PatternCell)> {
        let base = self.lm.as_ref()?.capped.base();
        if !self.pattern_index.as_ref().is_some_and(|(lex, _)| Arc::ptr_eq(lex, base)) {
            self.pattern_index = Some((base.clone(), PatternCell::default()));
        }
        self.pattern_index.clone()
    }
}

#[cfg(test)]
pub(super) mod tests;
