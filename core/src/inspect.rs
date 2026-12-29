//! Read-only homophone rank / score / rule / learning inspector (`#631`/`#632`).
//!
//! R2 (docs/spec/privacy.md):
//! - Zero `unsafe`.
//! - Zero `Debug` derives on any struct holding readings or candidate words.
//! - Reports matched learning tier strictly as `CTX_*` enum (`0..=4`), NEVER raw `Record::context`.
//! - When `learning_read == false`, short-circuits ALL `Learner` and `UserWords` lookups for both
//!   Han-word reading resolution and candidate assembly/scoring/flags.
//! - Excludes `EN_PREFIX`, `UserWords::suspended`, and records decayed below `PRUNE_FLOOR`.

use crate::engine::Engine;
use crate::learn::{context_key, is_single, newword_score, record_key, Level, NEXT_PREFIX, SENTINEL};
use crate::lm::{history, LEARN_EPS};
use crate::pattern::is_bopomofo;
use std::collections::HashSet;

pub const INSPECT_MAX_QUERY_BYTES: usize = 128;
pub const INSPECT_MAX_LEFT_BYTES: usize = 64;
pub const INSPECT_MAX_GROUPS: usize = 16;
pub const INSPECT_MAX_CANDIDATES: usize = 512;

// Candidate primary source layer (matches `SHANJIE_SRC_*` in `shanjie.h`).
pub const SRC_BASE: u32 = 0;
pub const SRC_OVERLAY: u32 = 1;
pub const SRC_PACK: u32 = 2;
pub const SRC_USER_WORD: u32 = 3;
pub const SRC_NEW_WORD: u32 = 4;

// Matched learning context tier (matches `SHANJIE_CTX_*` in `shanjie.h`; NEVER raw `Record::context`).
pub const CTX_NONE: u32 = 0;
pub const CTX_EXACT: u32 = 1;
pub const CTX_LAST_CHAR: u32 = 2;
pub const CTX_GLOBAL: u32 = 3;
pub const CTX_NEW_WORD: u32 = 4;

// Active scoring / ranking rule bitflags (matches `SHANJIE_RULE_*` in `shanjie.h`).
pub const RULE_BOOST: u32 = 1 << 0;
pub const RULE_DEMOTE: u32 = 1 << 1;
pub const RULE_VARIANT_ORDER: u32 = 1 << 2;
pub const RULE_USER_WORD: u32 = 1 << 3;
pub const RULE_CONTEXT_LEARN: u32 = 1 << 4;
pub const RULE_GLOBAL_LEARN: u32 = 1 << 5;
pub const RULE_DECAYED: u32 = 1 << 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InspectError {
    NoLm,
}

/// One ordered homophone candidate. Holds candidate text: no `Debug` (R2).
pub struct InspectCandidate {
    pub word: String,
    pub rank: u32,
    pub source: u32,
    pub rule_flags: u32,
    pub context_match: u32,
    pub base_score: f64,
    pub effective_score: f64,
    pub learned_weight: f64,
    pub last_used_day: i64,
}

/// One resolved reading and its ordered homophone candidates. Holds reading/word text: no `Debug` (R2).
pub struct InspectGroup {
    pub reading: String,
    pub candidates: Vec<InspectCandidate>,
}

/// Result of `Engine::inspect_reading`. Holds reading/word text: no `Debug` (R2).
pub struct InspectResult {
    pub groups: Vec<InspectGroup>,
}

/// Read-only snapshot of engine references for `Engine::inspect_reading`.
pub(crate) struct InspectCtx<'a> {
    pub lex: &'a crate::Lexicon,
    pub lm: &'a crate::lm::Lm,
    pub capped: &'a crate::lm::CappedLexicon,
    pub profile: crate::lm::Profile,
    pub demote: bool,
    pub learning_read: bool,
    pub learner: &'a crate::learn::Learner,
    pub eps_global: f64,
    pub today: i64,
    pub user: Option<crate::user_words::User<'a>>,
}

impl Engine {
    /// Read-only inspection of homophone ranking, source layers, rule flags, decayed learning weights,
    /// and last-used day for a Zhuyin reading or Han word query under `left_ctx`.
    /// Mutates zero engine state (`&self`).
    pub fn inspect_reading(&self, query: &str, left_ctx: &str) -> Result<InspectResult, InspectError> {
        let ctx = self.inspect_ctx().ok_or(InspectError::NoLm)?;
        let today = ctx.today;
        let readings = resolve_inspect_readings(&ctx, query, today);
        if readings.is_empty() {
            return Ok(InspectResult { groups: Vec::new() });
        }
        let raw_ck = context_key(left_ctx);
        let ctx_key = record_key(raw_ck.clone(), None);
        let start_word = history(if raw_ck == SENTINEL { "" } else { raw_ck.as_str() }, ctx.lm);
        let cfg = ctx.lm.scoring(ctx.profile);
        let boost = ctx.capped.inspect_boost_now();
        let user = ctx.user;

        let mut groups = Vec::with_capacity(readings.len());
        for reading in readings {
            let lex_r = ctx.lex.find(&ctx.lex.ids(&reading));
            let range = lex_r.map(|r| ctx.lex.range(r)).unwrap_or(0..0);
            let dl = if ctx.demote && !range.is_empty() {
                ctx.capped.inspect_deltas_in(&range)
            } else {
                &[]
            };
            let reading_best = if range.is_empty() { 0.0 } else { ctx.capped.cent_entry(range.start).1 };
            let variant_less: HashSet<&str> = match lex_r {
                Some(r) => ctx
                    .lex
                    .variants()
                    .iter()
                    .filter(|(vr, _)| *vr == r)
                    .map(|(_, v)| v.less.as_str())
                    .collect(),
                None => HashSet::new(),
            };

            let user_list: Vec<(&str, f64)> = user
                .map(|u| {
                    u.words
                        .words(&reading)
                        .map(|w| (w, u.score_of(ctx.learner, &reading, w, today)))
                        .collect()
                })
                .unwrap_or_default();
            let user_best = user_list.iter().map(|&(_, s)| s).reduce(f64::max);
            let best = match user_best {
                Some(u) if range.is_empty() => u,
                Some(u) => reading_best.max(u),
                None => reading_best,
            };

            let (lv, l_hits) = if ctx.learning_read && !ctx.learner.is_empty() {
                ctx.learner.lookup_detailed(&ctx_key, &reading, today)
            } else {
                (Level::Global, Vec::new())
            };
            let eps = if lv == Level::Global { ctx.eps_global } else { LEARN_EPS };
            let nw_hits = if ctx.learning_read && ctx.learner.has_new_words() {
                ctx.learner.new_words_detailed(&reading, today)
            } else {
                Vec::new()
            };

            let sentence_start = ctx_key.starts_with(NEXT_PREFIX);
            let mut seen_words: HashSet<String> = HashSet::new();
            let mut cands: Vec<InspectCandidate> = Vec::new();

            // Pre-index uncapped Lexicon scores by word so `base_score` stays matched even when `CappedLexicon` reorders `range`.
            let mut raw_scores: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
            for q in range.clone() {
                let w = ctx.lex.word(q);
                let s = ctx.lex.ent(q).score;
                raw_scores
                    .entry(w.as_str().to_string())
                    .and_modify(|cur| {
                        if s > *cur {
                            *cur = s;
                        }
                    })
                    .or_insert(s);
            }

            // 1. Lexicon entries for this reading in `CappedLexicon`'s re-sorted order (matches `deltas_in`, `boost_now`, `OneSyllable`).
            for p in range.clone() {
                let (word_buf, capped_score, is_base, is_layer) = ctx.capped.cent_entry_info(p);
                let word = word_buf.as_str();
                if !seen_words.insert(word.to_string()) {
                    continue;
                }
                let raw_score = raw_scores.get(word).copied().unwrap_or(capped_score);
                let source = if is_base {
                    SRC_BASE
                } else if is_layer && ctx.lex.is_pack_word(word) {
                    SRC_PACK
                } else {
                    SRC_OVERLAY
                };
                let mut rule_flags = 0u32;
                if variant_less.contains(word) {
                    rule_flags |= RULE_VARIANT_ORDER;
                }

                let user_hit = user_list.iter().find(|&&(uw, _)| uw == word).map(|&(_, s)| s);
                let (raised, mut lp, demoted) = if let Some(uscore) = user_hit {
                    rule_flags |= RULE_USER_WORD;
                    let r = uscore > capped_score;
                    let d = dl.iter().find(|&&(q, _)| q == p).map_or(0.0, |x| x.1).min(0.0);
                    (r, if r { uscore } else { capped_score }, d)
                } else {
                    let d = dl.iter().find(|&&(q, _)| q == p).map_or(0.0, |x| x.1);
                    (false, capped_score, d)
                };
                if demoted > 0.0 {
                    rule_flags |= RULE_DEMOTE;
                }
                let mut delta = demoted;
                if let Some((pos, v)) = boost {
                    if pos.binary_search(&p).is_ok() {
                        delta -= v;
                        rule_flags |= RULE_BOOST;
                    }
                }
                let rd_term = if reading.len() == 1 {
                    ctx.capped.inspect_term_at(p, &reading[0], word)
                } else {
                    0.0
                };

                let mut context_match = CTX_NONE;
                let mut learned_weight = 0.0;
                let mut last_used_day = 0i64;
                let mut learned_boost = false;
                let rule10 = sentence_start && is_single(word);
                if !rule10 {
                    if let Some(&(_, dw, sw, day)) = l_hits.iter().find(|h| h.0 == word) {
                        context_match = match lv {
                            Level::Exact => CTX_EXACT,
                            Level::LastChar => CTX_LAST_CHAR,
                            Level::Global => CTX_GLOBAL,
                        };
                        if sw > dw {
                            rule_flags |= RULE_DECAYED;
                        }
                        learned_weight = dw;
                        last_used_day = day;
                        if eps > 0.0 {
                            let boosted = best + eps * (dw / (dw + 1.0));
                            if boosted > lp {
                                lp = boosted;
                                learned_boost = true;
                                rule_flags |= match lv {
                                    Level::Global => RULE_GLOBAL_LEARN,
                                    Level::Exact | Level::LastChar => RULE_CONTEXT_LEARN,
                                };
                            }
                        }
                    }
                }
                let prob_boosted = raised || learned_boost;
                let term = ctx.capped.inspect_word_term(ctx.lm, cfg, start_word, Some(p), word, lp, prob_boosted);
                let effective_score = (term - delta) + if prob_boosted { 0.0 } else { rd_term };
                cands.push(InspectCandidate {
                    word: word.to_string(),
                    rank: 0,
                    source,
                    rule_flags,
                    context_match,
                    base_score: raw_score,
                    effective_score,
                    learned_weight,
                    last_used_day,
                });
            }

            // 2. User words absent from the lexicon under this reading (already gated by `learning_read` and excluding `suspended`).
            for (uw, uscore) in user_list {
                if !seen_words.insert(uw.to_string()) {
                    continue;
                }
                let mut rule_flags = RULE_USER_WORD;
                let mut context_match = CTX_NONE;
                let mut learned_weight = 0.0;
                let mut last_used_day = 0i64;
                let mut lp = uscore;
                let mut learned_boost = false;

                if let Some(&(_, dw, sw, day)) = l_hits.iter().find(|h| h.0 == uw) {
                    context_match = match lv {
                        Level::Exact => CTX_EXACT,
                        Level::LastChar => CTX_LAST_CHAR,
                        Level::Global => CTX_GLOBAL,
                    };
                    if sw > dw {
                        rule_flags |= RULE_DECAYED;
                    }
                    learned_weight = dw;
                    last_used_day = day;
                    if eps > 0.0 {
                        let boosted = best + eps * (dw / (dw + 1.0));
                        if boosted > lp {
                            lp = boosted;
                            learned_boost = true;
                            rule_flags |= match lv {
                                Level::Global => RULE_GLOBAL_LEARN,
                                Level::Exact | Level::LastChar => RULE_CONTEXT_LEARN,
                            };
                        }
                    }
                } else if let Some(&(_, dw, sw, day)) = nw_hits.iter().find(|h| h.0 == uw) {
                    context_match = CTX_NEW_WORD;
                    if sw > dw {
                        rule_flags |= RULE_DECAYED;
                    }
                    learned_weight = dw;
                    last_used_day = day;
                }
                let effective_score = ctx.capped.inspect_word_term(ctx.lm, cfg, start_word, None, uw, lp, learned_boost);
                cands.push(InspectCandidate {
                    word: uw.to_string(),
                    rank: 0,
                    source: SRC_USER_WORD,
                    rule_flags,
                    context_match,
                    base_score: uscore,
                    effective_score,
                    learned_weight,
                    last_used_day,
                });
            }

            // 3. Learned new words absent from both lexicon and user words (already gated by `learning_read` and `>= PRUNE_FLOOR`).
            for (nw, dw, sw, day) in nw_hits {
                if !seen_words.insert(nw.to_string()) {
                    continue;
                }
                let mut rule_flags = 0u32;
                if sw > dw {
                    rule_flags |= RULE_DECAYED;
                }
                let lp = newword_score(dw);
                let effective_score = ctx.capped.inspect_word_term(ctx.lm, cfg, start_word, None, nw, lp, false);
                cands.push(InspectCandidate {
                    word: nw.to_string(),
                    rank: 0,
                    source: SRC_NEW_WORD,
                    rule_flags,
                    context_match: CTX_NEW_WORD,
                    base_score: lp,
                    effective_score,
                    learned_weight: dw,
                    last_used_day: day,
                });
            }

            cands.sort_by(|a, b| {
                b.effective_score
                    .partial_cmp(&a.effective_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            cands.truncate(INSPECT_MAX_CANDIDATES);
            for (idx, c) in cands.iter_mut().enumerate() {
                c.rank = (idx + 1) as u32;
            }
            groups.push(InspectGroup {
                reading: reading.join(" "),
                candidates: cands,
            });
        }

        Ok(InspectResult { groups })
    }
}

fn resolve_inspect_readings(ctx: &InspectCtx<'_>, query: &str, today: i64) -> Vec<Vec<String>> {
    let q = query.trim_matches(' ');
    if q.is_empty() {
        return Vec::new();
    }
    if q.chars().any(is_bopomofo) {
        let parts: Vec<String> = q.split(' ').filter(|s| !s.is_empty()).map(String::from).collect();
        if parts.is_empty() || !parts.iter().all(|s| s.chars().any(is_bopomofo)) {
            return Vec::new();
        }
        return vec![parts];
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    // O(1) Lexicon::by_word primary winner (no linear scan).
    if let Some((reading, _)) = ctx.lex.word_info(q) {
        out.push(reading);
    }
    // Short-circuit ALL UserWords and Learner lookups when `learning_read == false`.
    if ctx.learning_read {
        if let Some(u) = ctx.user {
            for r in u.words.readings_of_word(q) {
                if out.len() >= INSPECT_MAX_GROUPS {
                    break;
                }
                if !out.iter().any(|existing| existing.as_slice() == r) {
                    out.push(r.to_vec());
                }
            }
        }
        if !ctx.learner.is_empty() && out.len() < INSPECT_MAX_GROUPS {
            for r in ctx.learner.readings_of_word(q, today) {
                if out.len() >= INSPECT_MAX_GROUPS {
                    break;
                }
                if !out.iter().any(|existing| existing.as_slice() == r) {
                    out.push(r.to_vec());
                }
            }
        }
    }
    out
}
