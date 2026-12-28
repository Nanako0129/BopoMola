//! The toneless decoder with a full copy of the path for every candidate of a column (`toneless_span_items`, `decode_segment_toneless_impl`): the plain
//! version that the shipped one must equal, bit for bit, the order of equal scores included. Test only. Do not improve it together with the shipped one;
//! when the scoring changes, change both.

use super::*;

thread_local! {
    /// How many columns the beam cut, and how many of them between two paths of the same score.
    static CUT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct TonelessItem<'a> {
    pos: Option<usize>,
    extra: bool,
    pen: f64,
    sound: bool,
    /// A word of the user, by its position in their list. In the lexicon (`pos`) or not, such a word is not demoted, and picking it counts.
    user: Option<usize>,
    /// `lp0` is above the score of the lexicon's row (`None` in `pos`: never).
    raised: bool,
    word: crate::WordBuf<'a>,
    lp0: f64,
    best: f64,
    r_span: Vec<String>,
    range: std::ops::Range<usize>,
}

impl TonelessItem<'_> {
    /// What the demotion table takes from its row, for a word of the user nothing.
    fn demoted(&self, dl: &[(usize, f64)]) -> f64 {
        let d = self.pos.and_then(|q| dl.iter().find(|&&(x, _)| x == q)).map_or(0.0, |x| x.1);
        if self.user.is_some() { d.min(0.0) } else { d }
    }
}

#[allow(clippy::too_many_arguments)]
fn toneless_span_items<'a, 'f>(
    lex: &'a CappedLexicon,
    combos: Vec<Vec<u32>>,
    span_segs: &[crate::flypy::FlySeg],
    l: usize,
    learn: Option<&Learner>,
    fresh_entries: &[(&[String], &'f str, f64)],
    mine: &[Typed<'f>],
    fuzzy: u32,
    delta_sound: f64,
    colloq: bool,
    cap_exact: Option<usize>,
) -> Vec<TonelessItem<'f>>
where
    'a: 'f,
{
    let base = &*lex.base;
    let tl = base.toneless();
    let sound_mask = fuzzy & crate::fuzzy::FUZZY_SOUND;
    let mut out: Vec<TonelessItem<'f>> = Vec::new();
    let mut exact_words: HashSet<crate::WordBuf<'f>> = HashSet::new();
    // The words of the user that were typed: those the lexicon has under the same tones are lifted there (with whether that raises them), the others
    // are items of their own. As in the Zhuyin decoder.
    let (mut lifted, mut added) = (Vec::new(), Vec::new());
    for t in mine {
        match lex.best_lp_with(t.reading, t.word, colloq) {
            // Past the limit the lexicon's own rule finds it where it was picked.
            Some(_) if t.past => {}
            Some(own) => lifted.push((t, t.score > own)),
            None => added.push(t),
        }
    }
    let sounds = |r: &[String], combo: &[u32]| r.iter().zip(combo).all(|(s, &b)| tl.body_id(crate::flypy::strip_tone(s)) == Some(b));
    // A pick in some context goes above every word it was picked from, which without tones are those of all readings that sound the same.
    let user_best = |combo: &[u32]| lifted.iter().map(|x| x.0).chain(added.iter().copied()).filter(|t| sounds(t.reading, combo)).map(|t| t.score).reduce(f64::max);
    let lift = |word: &str, r: &[String]| lifted.iter().find(|x| x.0.word == word && x.0.reading == r);
    let mut bests: Vec<f64> = Vec::new();

    for combo in &combos {
        let sids = tl.find_exact(combo);
        let mut best = f64::NEG_INFINITY;
        let mut any_non_colloq = false;
        let mut raw_exact: Vec<(usize, Vec<String>, std::ops::Range<usize>, bool)> = Vec::new();

        for &sid in sids {
            if sid.is_colloq() && !colloq {
                continue;
            }
            let (r_span, range) = if sid.is_colloq() {
                base.colloq_entry(sid.id())
            } else {
                (base.reading_key_names(sid.id()), base.range(sid.id()))
            };
            if !range.is_empty() && !sid.is_colloq() {
                best = best.max(lex.cent(range.start).score);
                any_non_colloq = true;
            }
            raw_exact.push((sid.id(), r_span, range, sid.is_colloq()));
        }
        if !any_non_colloq {
            best = raw_exact
                .iter()
                .filter_map(|(_, _, r, _)| (!r.is_empty()).then(|| lex.cent(r.start).score))
                .max_by(f64::total_cmp)
                .unwrap_or(0.0);
        }
        best = match user_best(combo) {
            Some(u) if raw_exact.is_empty() => u,
            Some(u) => best.max(u),
            None => best,
        };
        bests.push(best);

        let per_key = if l == 1 { PER_KEY_SINGLE } else { PER_KEY };
        let mut pooled: Vec<(usize, f64, Vec<String>, std::ops::Range<usize>, bool)> = Vec::new();
        for (_, r_span, range, is_colloq) in &raw_exact {
            if *is_colloq {
                continue;
            }
            let r_iter = if cap_exact.is_some() { range.clone().take(per_key) } else { range.clone().take(usize::MAX) };
            for p in r_iter {
                pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), false));
            }
        }
        pooled.sort_by(|a, b| b.1.total_cmp(&a.1));
        if let Some(cap) = cap_exact {
            pooled.truncate(cap);
        }
        for (_, r_span, range, is_colloq) in &raw_exact {
            if !*is_colloq {
                continue;
            }
            for p in range.clone().take(PER_KEY) {
                pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), true));
            }
        }
        // The ones below the limits.
        for (_, r_span, range, is_colloq) in raw_exact.iter().filter(|x| lifted.iter().any(|t| t.0.reading == x.1)) {
            for p in range.clone().filter(|&p| lift(&lex.word_of(&lex.cent(p)), r_span).is_some()) {
                if !pooled.iter().any(|x| x.0 == p) {
                    pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), *is_colloq));
                }
            }
        }

        let mut seen_pair: HashSet<(crate::WordBuf<'f>, Vec<String>)> = HashSet::new();
        for (p, lp0, r_span, range, is_colloq) in pooled {
            let word = lex.word_of(&lex.cent(p));
            if seen_pair.insert((word.clone(), r_span.clone())) {
                if !is_colloq {
                    exact_words.insert(word.clone());
                }
                let lift = lift(&word, &r_span);
                out.push(TonelessItem {
                    pos: Some(p),
                    extra: false,
                    pen: 0.0,
                    sound: false,
                    user: lift.map(|x| x.0.at),
                    raised: lift.is_some_and(|x| x.1),
                    word,
                    lp0: lift.filter(|x| x.1).map_or(lp0, |x| x.0.score),
                    best,
                    r_span,
                    range,
                });
            }
        }

        if let Some(ln) = learn {
            for (_, r_span, range, is_colloq) in &raw_exact {
                if *is_colloq || !ln.has_reading(r_span) {
                    continue;
                }
                let words = ln.words_of(r_span);
                for p in range.clone() {
                    let e = lex.cent(p);
                    let w = lex.word_of(&e);
                    if words.binary_search(&w.as_str()).is_ok() && seen_pair.insert((w.clone(), r_span.clone())) {
                        exact_words.insert(w.clone());
                        out.push(TonelessItem {
                            pos: Some(p),
                            extra: true,
                            pen: 0.0,
                            sound: false,
                            user: None,
                            raised: false,
                            word: w,
                            lp0: e.score,
                            best,
                            r_span: r_span.clone(),
                            range: range.clone(),
                        });
                    }
                }
            }
        }
    }

    for &t in &added {
        let of_combo = combos.iter().zip(&bests).find(|(c, _)| sounds(t.reading, c)).map(|(_, &b)| b);
        // No word of the lexicon sounds like it: `combos` can lack such a one.
        let best = of_combo.or_else(|| user_best(&tl.reading_bodies(t.reading)?)).unwrap_or(t.score);
        out.push(TonelessItem {
            pos: None,
            extra: t.past,
            pen: 0.0,
            sound: false,
            user: Some(t.at),
            raised: false,
            word: crate::WordBuf::Borrowed(t.word),
            lp0: t.score,
            best,
            r_span: t.reading.to_vec(),
            range: 0..0,
        });
    }

    // Of words that are as strong, the user's go first, the one added last before the others.
    if !mine.is_empty() {
        out.sort_by_key(|i| std::cmp::Reverse(i.user));
    }

    if (NEWWORD_MIN..=NEWWORD_MAX).contains(&l) {
        for &(reading, word, wt) in fresh_entries {
            if crate::flypy::reading_matches_segs(reading, span_segs) && !base.has_with(reading, word, colloq) {
                out.push(TonelessItem {
                    pos: None,
                    extra: false,
                    pen: 0.0,
                    sound: false,
                    user: None,
                    raised: false,
                    word: crate::WordBuf::Borrowed(word),
                    lp0: newword_score(wt),
                    best: 0.0,
                    r_span: reading.to_vec(),
                    range: 0..0,
                });
            }
        }
    }

    if sound_mask != 0 {
        let mut f_best: HashMap<crate::WordBuf<'f>, (usize, f64, Vec<String>, std::ops::Range<usize>)> = HashMap::new();
        for fcombo in tl.span_fuzzy_indexed(span_segs, sound_mask) {
            for &sid in tl.find_exact(&fcombo) {
                if sid.is_colloq() {
                    continue;
                }
                let (r_span, range) = (base.reading_key_names(sid.id()), base.range(sid.id()));
                let r_iter = match cap_exact {
                    Some(_) => range.clone().take(PER_KEY),
                    None => range.clone().take(usize::MAX),
                };
                for p in r_iter {
                    let e = lex.cent(p);
                    let w = lex.word_of(&e);
                    if exact_words.contains(w.as_str()) {
                        continue;
                    }
                    let lp0 = e.score;
                    let replace = f_best.get(w.as_str()).is_none_or(|e| lp0 > e.1);
                    if replace {
                        f_best.insert(w, (p, lp0, r_span.clone(), range.clone()));
                    }
                }
            }
        }
        let mut fuzzy_list: Vec<_> = f_best.into_iter().collect();
        fuzzy_list.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1).then_with(|| a.0.cmp(&b.0)));
        if let Some(cap) = cap_exact {
            fuzzy_list.truncate(cap);
        }
        for (word, (p, lp0, r_span, range)) in fuzzy_list {
            let r_best = if range.is_empty() { 0.0 } else { lex.cent(range.start).score };
            out.push(TonelessItem {
                pos: Some(p),
                extra: false,
                pen: delta_sound,
                sound: true,
                user: None,
                raised: false,
                word,
                lp0,
                best: r_best,
                r_span,
                range,
            });
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn decode_segment_toneless_impl<'a>(
    lex: &'a CappedLexicon,
    segs: &[crate::flypy::FlySeg],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    colloq: bool,
    mixed: Option<TonelessMixedEdges<'_, 'a>>,
    mut toneless_cache: Option<(&mut TonelessDecodeCache, u64, u64)>,
) -> Result<Vec<ScoredToneless<'a>>, Error> {
    let recur = recur.filter(|r| !r.is_empty());
    let boost = lex.boost_now();
    let base = &*lex.base;
    let tl = base.toneless();
    let fresh_on = learn.filter(|ln| ln.learner.has_new_words());
    let fresh_entries: Vec<(&[String], &str, f64)> = fresh_on.map(|ln| ln.learner.new_word_entries(ln.today, true)).unwrap_or_default();
    let base_max = tl.max_len(colloq);
    let max_l = if fresh_on.is_some() { base_max.max(NEWWORD_MAX) } else { base_max };
    let user = learn.and_then(|ln| Some(Toneless { user: ln.user?, learner: ln.learner, today: ln.today }));
    let max_l = user.map_or(max_l, |u| max_l.max(u.user.words.max_len()));
    let cfg: Scoring = scoring.into();
    let lam = cfg.lam;
    let tri_on = lm.tri_table(cfg).is_some();
    let mut memo = TriMemo::default();
    let n = segs.len();
    let reading_active = lex.reading.is_some() && lex.reading_active.load(std::sync::atomic::Ordering::Relaxed);
    let reading = lex.reading.as_ref().filter(|_| reading_active);
    let start_id = lex.model_id(lm, start);
    let start_prev = if start == "<s>" { start_id } else { None };
    let before_tail: String = {
        let t: Vec<char> = learn.map_or("", |l| l.before).chars().rev().take(crate::learn::MAX_CONTEXT).collect();
        t.into_iter().rev().collect()
    };

    let mut hyps: Vec<Vec<TonelessHyp<'a>>> = (0..=n).map(|_| Vec::new()).collect();
    hyps[0].push(TonelessHyp {
        score: 0.0,
        surface: String::new(),
        words: Vec::new(),
        prev: start_prev,
        last: start_id,
        ctx: lm.ctx_of(start_id),
        tri: lm.tri_of(cfg, start_prev, start_id, &mut memo),
    });

    let use_tcache = mixed.is_none() && toneless_cache.is_some();
    let mut reuse_k = 0usize;
    let mut tcache_open = use_tcache;
    if use_tcache {
        if let Some((cache, recur_gen, scheme_gen)) = toneless_cache.as_mut() {
            let recur_gen = *recur_gen;
            let scheme_gen = *scheme_gen;
            let tag = TonelessCacheTag {
                capped_ptr: lex as *const CappedLexicon as usize,
                lex_ptr: Arc::as_ptr(&lex.base) as usize,
                lm_ptr: lm as *const Lm as usize,
                scheme_gen,
                lam_bits: lam.to_bits(),
                profile: cfg.profile,
                start: start.to_string(),
                beam,
                demote,
                boost: boost.map(|(p, v)| (p.as_ptr() as usize, p.len(), v.to_bits())),
                reading_active,
                fuzzy,
                delta_sound_bits: delta_sound.to_bits(),
                recur: recur.map(|r| (r.len(), recur_gen)),
                colloq,
                learn_present: learn.is_some(),
                before_tail: before_tail.clone(),
                learn_today: learn.map_or(0, |l| l.today),
                learn_eps_bits: learn.map_or(0, |l| l.eps_global.to_bits()),
                learn_gen: learn.map_or(0, |l| l.learner.gen()),
                sinit: learn.map_or(Sinit::Off, |l| l.sinit),
                user: user.map_or((0, 0), |u| (u.user.words.gen(), u.user.score.to_bits())),
            };
            let cur_after = learn.and_then(|l| l.after);
            if cache.tag.as_ref() == Some(&tag) {
                let old_n = cache.segs.len();
                let mut k = 0usize;
                let lim = old_n.min(n);
                while k < lim && cache.segs[k] == segs[k] {
                    k += 1;
                }
                let after_same = cache.after.as_deref() == cur_after;
                let max_col = k.min(cache.cols.len()).min(cache.lookahead.len());
                let mut safe_k = 0usize;
                while safe_k < max_col {
                    let col = safe_k + 1;
                    let d = cache.lookahead[safe_k] as usize;
                    let ok = (0..d).all(|off| {
                        let p = col + off;
                        p < k || (p >= old_n && p >= n && after_same)
                    });
                    if ok {
                        safe_k = col;
                    } else {
                        break;
                    }
                }
                reuse_k = safe_k;
                if reuse_k > 0 {
                    let start_col = if reuse_k == n { n } else { (reuse_k + 1).saturating_sub(max_l) }.max(1);
                    let mut all_there = true;
                    if start_col <= reuse_k {
                        for (dst_slot, src_col) in hyps[start_col..=reuse_k].iter_mut().zip(&cache.cols[start_col - 1..reuse_k]) {
                            let mut dst = Vec::with_capacity(src_col.len());
                            for ch in src_col {
                                let mut words = Vec::with_capacity(ch.words.len());
                                for (from, lp, delta, l, sound, sinit_mark, r_arc) in &ch.words {
                                    let w = match *from {
                                        WordFrom::Lexicon(pos) => Some(lex.word_of(&lex.cent(pos))),
                                        WordFrom::User(at) => user.and_then(|u| u.user.words.word_at(at)).map(crate::WordBuf::Borrowed),
                                        WordFrom::Elsewhere => None,
                                    };
                                    let Some(w) = w else {
                                        all_there = false;
                                        continue;
                                    };
                                    words.push(((w, *lp, *delta, *l, *sound, *sinit_mark, false), *from, Arc::clone(r_arc)));
                                }
                                dst.push(TonelessHyp {
                                    score: ch.score,
                                    surface: ch.surface.clone(),
                                    words,
                                    prev: ch.prev,
                                    last: ch.last,
                                    ctx: ch.ctx,
                                    tri: ch.tri,
                                });
                            }
                            *dst_slot = dst;
                        }
                    }
                    // The tag says that the list is the one of then, so that does not happen; without a word a path would be wrong.
                    if !all_there {
                        hyps[1..=reuse_k].iter_mut().for_each(Vec::clear);
                        reuse_k = 0;
                    }
                }
                cache.cols.truncate(reuse_k);
                cache.lookahead.truncate(reuse_k);
                cache.after = cur_after.map(str::to_string);
            } else {
                cache.clear();
                cache.tag = Some(tag);
                cache.after = cur_after.map(str::to_string);
            }
        }
    }

    enum TCandSlot {
        One(usize),
        Many(Vec<usize>),
    }
    impl TCandSlot {
        #[inline]
        fn find(&self, cand: &[TonelessHyp<'_>], tri_on: bool, start: &str, before: &str, word: &str) -> Option<usize> {
            let matches = |q: usize| {
                let ws = &cand[q].words;
                let w_last = ws.last().map_or("", |x| (x.0).0.as_str());
                let w_before = if tri_on {
                    if ws.len() >= 2 { (ws[ws.len() - 2].0).0.as_str() } else { start }
                } else {
                    ""
                };
                w_before == before && w_last == word
            };
            match self {
                Self::One(q) => matches(*q).then_some(*q),
                Self::Many(v) => v.iter().copied().find(|&q| matches(q)),
            }
        }
        #[inline]
        fn push(&mut self, q: usize) {
            match self {
                Self::One(p) => *self = Self::Many(vec![*p, q]),
                Self::Many(v) => v.push(q),
            }
        }
    }

    let mut scratch = String::new();
    for i in (reuse_k + 1)..=n {
        let mut col_lookahead: u8 = 0;
        let mut cand: Vec<TonelessHyp<'a>> = Vec::new();
        let mut idx: HashMap<String, TCandSlot> = HashMap::new();
        for l in 1..=max_l.min(i) {
            if hyps[i - l].is_empty() {
                continue;
            }
            let span_segs = &segs[i - l..i];
            let per_key = if l == 1 { PER_KEY_SINGLE } else { PER_KEY };
            let items = toneless_span_items(
                lex,
                tl.span_body_combos(span_segs),
                span_segs,
                l,
                learn.map(|ln| ln.learner),
                &fresh_entries,
                &user.map_or_else(Vec::new, |u| u.tried(span_segs)),
                fuzzy,
                delta_sound,
                colloq,
                Some(per_key * 2),
            );
            if items.is_empty() {
                continue;
            }
            for item in items {
                let p = item.pos;
                let dl = if demote && p.is_some() { lex.deltas_in(&item.range) } else { &[] };
                let (wid, pb0) = (lex.model_id(lm, &item.word), pow10(item.lp0));
                let (in_word, first) = recur.map_or((0, None), |r| (r.hits(&item.word), item.word.chars().next()));
                let delta = item.demoted(dl) + item.pen;
                let delta = match (boost, p) {
                    (Some((pos, v)), Some(q)) if pos.binary_search(&q).is_ok() => delta - v,
                    _ => delta,
                };
                let rd_term = match (reading, p, l) {
                    (Some(rd), Some(_), 1) => rd.term(base, &item.r_span[0], &item.word),
                    _ => 0.0,
                };
                let from = p.map_or_else(|| item.user.map_or(WordFrom::Elsewhere, WordFrom::User), WordFrom::Lexicon);
                let has_read_learn = learn.filter(|_| (p.is_some() || item.user.is_some()) && learn.is_some_and(|ln| ln.learner.has_reading(&item.r_span)));
                let segs_after = &segs[i..];
                let mut r_arc: Option<Arc<[String]>> = None;

                for h in &hyps[i - l] {
                    let (mut lp, mut pb, mut was_boosted, mut sinit_mark) = (item.lp0, pb0, item.raised, None);
                    if let Some(ln) = has_read_learn {
                        let ctx_key = context_key(&format!("{before_tail}{}", h.surface));
                        if ctx_key == crate::learn::SENTINEL {
                            col_lookahead = 3;
                            let sstart_ctxs = ln.learner.sentence_start_contexts(&item.r_span);
                            let mut coarse_hits: Vec<(&str, f64)> = Vec::new();
                            let mut fine_hits: Vec<(&str, f64)> = Vec::new();
                            let mut best_lv = Level::Global;
                            if i == n {
                                let k = record_key(ctx_key, ln.after);
                                let (lv, ws) = ln.learner.lookup(&k, &item.r_span, ln.today);
                                best_lv = lv;
                                coarse_hits = ws;
                            } else {
                                for k in sstart_ctxs {
                                    let rest = &k[NEXT_PREFIX.len()..];
                                    match flypy_sstart_layer(rest, segs_after, ln.after) {
                                        Some(SinitLayer::Coarse) => {
                                            let (lv, ws) = ln.learner.lookup(k, &item.r_span, ln.today);
                                            if lv == Level::Exact {
                                                best_lv = Level::Exact;
                                                coarse_hits.extend(ws);
                                            }
                                        }
                                        Some(SinitLayer::Mid | SinitLayer::Fine) if l == 1 && is_single(&item.word) => {
                                            let (lv, ws) = ln.learner.lookup(k, &item.r_span, ln.today);
                                            if lv == Level::Exact {
                                                fine_hits.extend(ws);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if coarse_hits.is_empty() {
                                    let (lv, ws) = ln.learner.lookup(crate::learn::GLOBAL, &item.r_span, ln.today);
                                    best_lv = lv;
                                    coarse_hits = ws;
                                }
                            }
                            let rule10 = is_single(&item.word);
                            let r10_hit = rule10
                                && (coarse_hits.iter().any(|(w, _)| *w == item.word) || fine_hits.iter().any(|(w, _)| *w == item.word));
                            let eps = if best_lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                            match coarse_hits.iter().filter(|(w, _)| *w == item.word).max_by(|a, b| a.1.total_cmp(&b.1)) {
                                _ if r10_hit && ln.sinit == Sinit::Off => {
                                    if item.extra {
                                        continue;
                                    }
                                }
                                _ if r10_hit && ln.sinit == Sinit::Lift => {
                                    if item.best > lp {
                                        lp = item.best;
                                        pb = pow10(lp);
                                    }
                                    sinit_mark = Some((item.lp0, 0.0));
                                }
                                Some(&(_, w)) if eps > 0.0 => {
                                    let boosted = item.best + eps * (w / (w + 1.0));
                                    if boosted > lp {
                                        lp = boosted;
                                        pb = pow10(lp);
                                        was_boosted = true;
                                    }
                                }
                                _ if item.extra => continue,
                                _ => {}
                            }
                        } else {
                            let (lv, ws) = ln.learner.lookup(&ctx_key, &item.r_span, ln.today);
                            let eps = if lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                            let hit = ws.iter().find(|(w, _)| *w == item.word);
                            match hit.filter(|_| !lex.gives_way(user, lv, &ctx_key, &item.r_span, &item.word, colloq)) {
                                Some(&(_, w)) if eps > 0.0 => {
                                    let boosted = item.best + eps * (w / (w + 1.0));
                                    if boosted > lp {
                                        lp = boosted;
                                        pb = pow10(lp);
                                        was_boosted = true;
                                    }
                                }
                                _ if item.extra => continue,
                                _ => {}
                            }
                        }
                    } else if item.extra {
                        continue;
                    }

                    let prob = if was_boosted { lm.prob_learned(h.ctx, wid, pb) } else { lm.prob_tri(cfg, h.tri, h.ctx, wid, pb) };
                    let term = decode_word_term(lam, prob, lp);
                    if let Some(m) = sinit_mark.as_mut() {
                        if lp > item.lp0 {
                            m.1 = term - decode_word_term(lam, lm.prob_tri(cfg, h.tri, h.ctx, wid, pb0), item.lp0);
                        }
                    }
                    let delta = match (recur, first, h.surface.chars().next_back()) {
                        (Some(r), Some(f), Some(last_ch)) => delta - RECUR_BETA * (in_word + usize::from(r.pairs.contains(&(last_ch, f)))) as f64,
                        (Some(_), ..) => delta - RECUR_BETA * in_word as f64,
                        _ => delta,
                    };
                    let sc = h.score + (term - delta) + if was_boosted { 0.0 } else { rd_term };
                    let before = if tri_on { h.words.last().map_or(start, |w| (w.0).0.as_str()) } else { "" };
                    scratch.clear();
                    scratch.push_str(&h.surface);
                    scratch.push_str(&item.word);
                    let found = idx.get(scratch.as_str()).and_then(|s| s.find(&cand, tri_on, start, before, &item.word));
                    match found {
                        Some(q) if !(sc > cand[q].score) => {}
                        found => {
                            let arc = r_arc.get_or_insert_with(|| Arc::<[String]>::from(item.r_span.as_slice()));
                            let mut words = h.words.clone();
                            words.push(((item.word.clone(), lp, delta, l, item.sound, sinit_mark, false), from, Arc::clone(arc)));
                            let surface = scratch.clone();
                            if found.is_none() {
                                let q = cand.len();
                                match idx.get_mut(scratch.as_str()) {
                                    Some(slot) => slot.push(q),
                                    None => {
                                        idx.insert(surface.clone(), TCandSlot::One(q));
                                    }
                                }
                            }
                            let nh = TonelessHyp { score: sc, surface, words, prev: h.last, last: wid, ctx: lm.ctx_of(None), tri: None };
                            match found {
                                Some(q) => cand[q] = nh,
                                None => cand.push(nh),
                            }
                        }
                    }
                }
            }
        }
        for &(_, han, r_span) in mixed.iter().flat_map(|m| m.0).filter(|e| e.0 == i) {
            let Some(s) = cand.iter().filter(|h| h.words.first().is_some_and(|w| !w.0.6)).map(|h| h.score).max_by(f64::total_cmp) else {
                continue;
            };
            let sc = s + mixed.map_or(0.0, |m| m.1);
            let nh = TonelessHyp {
                score: sc,
                surface: han.to_string(),
                words: vec![((crate::WordBuf::Borrowed(han), sc, 0.0, i, false, None, true), WordFrom::Elsewhere, Arc::<[String]>::from(r_span))],
                prev: start_id,
                last: lex.model_id(lm, han),
                ctx: lm.ctx_of(None),
                tri: None,
            };
            let before = if tri_on { start } else { "" };
            match idx.get(han).and_then(|s| s.find(&cand, tri_on, start, before, han)) {
                Some(q) if !(sc > cand[q].score) => {}
                Some(q) => cand[q] = nh,
                None => {
                    let q = cand.len();
                    match idx.get_mut(han) {
                        Some(slot) => slot.push(q),
                        None => {
                            idx.insert(han.to_string(), TCandSlot::One(q));
                        }
                    }
                    cand.push(nh);
                }
            }
        }
        cand.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        if beam > 0 && cand.len() > beam {
            CUT.set(CUT.get() + 1);
            TIED.set(TIED.get() + usize::from(cand[beam - 1].score == cand[beam].score));
        }
        cand.truncate(beam);
        for h in &mut cand {
            h.ctx = lm.ctx_of(h.last);
            h.tri = lm.tri_of(cfg, h.prev, h.last, &mut memo);
        }
        if tcache_open {
            if let Some((cache, _, _)) = toneless_cache.as_mut() {
                if cand.iter().all(|h| h.words.iter().all(|w| !matches!(w.1, WordFrom::Elsewhere))) {
                    let cached_col: Vec<CachedTonelessHyp> = cand
                        .iter()
                        .map(|h| CachedTonelessHyp {
                            score: h.score,
                            surface: h.surface.clone(),
                            words: h
                                .words
                                .iter()
                                .map(|((_, lp, delta, l, sound, sinit_mark, _), from, r_arc)| {
                                    (*from, *lp, *delta, *l, *sound, *sinit_mark, Arc::clone(r_arc))
                                })
                                .collect(),
                            prev: h.prev,
                            last: h.last,
                            ctx: h.ctx,
                            tri: h.tri,
                        })
                        .collect();
                    cache.cols.push(cached_col);
                    cache.lookahead.push(col_lookahead);
                } else {
                    tcache_open = false;
                }
            }
        }
        hyps[i] = cand;
    }
    if use_tcache {
        if let Some((cache, _, _)) = toneless_cache.as_mut() {
            cache.segs.clear();
            cache.segs.extend_from_slice(segs);
        }
    }

    let last = std::mem::take(&mut hyps[n]);
    let closing = match end {
        End::Eos => None,
        End::Next { word, lp, delta } => Some((lex.model_id(lm, word), pow10(lp), lp, delta)),
    };
    let has_mixed = mixed.is_some_and(|m| !m.0.is_empty());
    let mut out: Vec<(f64, Vec<DecodedTonelessWord<'a>>, String)> = last
        .into_iter()
        .map(|h| {
            let tri = if start != "<s>" && h.words.len() == 1 { None } else { h.tri };
            let term = match closing {
                None => {
                    let p = lm.prob_tri(cfg, tri, h.ctx, Some(1), lm.p_eos);
                    if has_mixed { 0.5 * p.max(1e-300).log10() } else { decode_eos_term(lam, p) }
                }
                Some((wid, pb, lp, delta)) => decode_word_term(lam, lm.prob_tri(cfg, tri, h.ctx, wid, pb), lp) - delta,
            };
            let words = h.words.into_iter().map(|(dw, _, r_arc)| (dw, r_arc.to_vec())).collect();
            (h.score + term, words, h.surface)
        })
        .collect();
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen: HashSet<String> = HashSet::new();
    Ok(out.into_iter().filter_map(|(sc, ws, s)| seen.insert(s).then_some((sc, ws))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flypy::FlySeg;
    use crate::user_words::{Toneless, User, UserWords};
    use crate::OverlayLayer;

    /// Lexicons of the first test and walks of the second.
    const LEXICONS: u64 = if cfg!(debug_assertions) { 200 } else { 3_000 };
    const WALKS: u64 = 300;

    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Rng {
            Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
        }
        fn next(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % n
        }
        fn of<'x, T>(&mut self, v: &'x [T]) -> &'x T {
            &v[self.next(v.len())]
        }
        fn one_in(&mut self, n: usize) -> bool {
            self.next(n) == 0
        }
    }

    /// What a test compared: decodes, those of them scored with a trigram table and with a reading table, paths kept in a cache, and items of a span
    /// listed without a cap; and the words of the user on the paths kept.
    #[derive(Default)]
    struct Compared {
        decodes: usize,
        with_tri: usize,
        with_reading: usize,
        cached: usize,
        items: usize,
        own: usize,
    }

    impl std::fmt::Display for Compared {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let Compared { decodes, with_tri, with_reading, cached, items, own } = self;
            write!(f, "{decodes} decodes ({with_tri} with a trigram table, {with_reading} with a reading table), {items} items and {cached} cached paths with {own} words of the user compared; ")?;
            write!(f, "{} columns cut, {} of them between equal scores", CUT.get(), TIED.get())
        }
    }

    /// Everything of a result, scores by their bits.
    fn bits(r: &Result<Vec<ScoredToneless<'_>>, Error>) -> String {
        let Ok(paths) = r else { return format!("{:?}", r.as_ref().err()) };
        let mut s = String::new();
        for (sc, words) in paths {
            s += &format!("[{:016x}", sc.to_bits());
            for ((w, lp, delta, l, sound, sinit, mixed), reading) in words {
                let sinit = sinit.map(|(a, b)| (a.to_bits(), b.to_bits()));
                s += &format!(" {}/{:016x}/{:016x}/{l}/{sound}/{sinit:?}/{mixed}/{}", w.as_str(), lp.to_bits(), delta.to_bits(), reading.join("-"));
            }
            s += "]\n";
        }
        s
    }

    /// Everything a cache keeps, the scores by their bits, against another one. Returns how many paths that was.
    fn assert_same_cache(a: &TonelessDecodeCache, b: &TonelessDecodeCache, what: &str) -> usize {
        assert!(a.tag == b.tag && a.after == b.after && a.segs == b.segs, "{what}: what the cache is for");
        assert!(a.lookahead == b.lookahead, "{what}: how far the columns looked");
        assert_eq!(a.cols.len(), b.cols.len(), "{what}: the columns kept");
        for (c, (a, b)) in a.cols.iter().zip(&b.cols).enumerate() {
            assert_eq!(a.len(), b.len(), "{what}: the paths kept of column {c}");
            for (q, (a, b)) in a.iter().zip(b).enumerate() {
                let what = format!("{what}: path {q} of column {c}");
                assert!(a.score.to_bits() == b.score.to_bits() && a.surface == b.surface, "{what}: score or text");
                assert!((a.prev, a.last) == (b.prev, b.last) && a.ctx == b.ctx && a.tri == b.tri, "{what}: what the next word sees");
                let words = |h: &CachedTonelessHyp| -> Vec<_> {
                    let bits = |(x, y): (f64, f64)| (x.to_bits(), y.to_bits());
                    h.words.iter().map(|(pos, lp, delta, l, sound, sinit, r)| (*pos, bits((*lp, *delta)), *l, *sound, sinit.map(bits), Arc::clone(r))).collect()
                };
                assert!(words(a) == words(b), "{what}: the words");
            }
        }
        a.cols.iter().map(Vec::len).sum()
    }

    /// The items of the first `l` segments as the candidate window lists them, without a cap (the decoder's are capped). Returns how many there were.
    fn assert_same_items(lex: &CappedLexicon, segs: &[FlySeg], l: usize, (learner, own): (&Learner, &UserWords), fuzzy: u32, colloq: bool, what: &str) -> usize {
        let fresh = learner.new_word_entries(20_000, true);
        let user = Toneless { user: User { words: own, score: crate::user_words::SCORE }, learner, today: 20_000 };
        let mine = user.listed(&segs[..l]);
        let combos = || lex.base.toneless().span_body_combos(&segs[..l]);
        let old = super::toneless_span_items(lex, combos(), &segs[..l], l, Some(learner), &fresh, &mine, fuzzy, 1.0, colloq, None);
        let new = super::super::toneless_span_items(lex, combos(), &segs[..l], l, Some(learner), &fresh, &mine, fuzzy, 1.0, colloq, None);
        assert_eq!(new.len(), old.len(), "{what}: the items of {l} segments");
        for (n, (a, b)) in new.iter().zip(&old).enumerate() {
            let same = (a.pos, a.user, a.raised, a.extra, a.sound, &a.range) == (b.pos, b.user, b.raised, b.extra, b.sound, &b.range) && a.word.as_str() == b.word.as_str() && a.r_span[..] == b.r_span[..];
            let scores = [(a.pen, b.pen), (a.lp0, b.lp0), (a.best, b.best)].iter().all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same && scores, "{what}: item {n} of {l} segments");
        }
        new.len()
    }

    /// One composition: the segments after each of a few edits, decoded by both, with and without a cache of its own.
    #[allow(clippy::too_many_arguments)]
    fn walk(rng: &mut Rng, lex: &CappedLexicon, lm: &Lm, codes: &[String], han: &[String], rows: &[(Vec<String>, String)], (learner, own): (&Learner, &UserWords), compared: &mut Compared, what: &str) {
        let today = 20_000;
        let seg = |c: &String| crate::flypy::segment(c).remove(0);
        let mut segs: Vec<FlySeg> = Vec::new();
        let (mut new_cache, mut old_cache) = (TonelessDecodeCache::default(), TonelessDecodeCache::default());
        let beam = *rng.of(&[1, 1, 2, 3, 8, 12, crate::BEAM_S1]);
        let scoring = match rng.next(4) {
            0 => Scoring::from(0.0),
            1 => Scoring::from(0.5),
            2 => lm.scoring(Profile::Chat),
            _ => lm.scoring(Profile::Formal),
        };
        let (demote, fuzzy, colloq) = (!rng.one_in(4), if rng.one_in(2) { 0 } else { rng.next(16) as u32 }, rng.one_in(2));
        let start = if rng.one_in(3) { rng.of(han).clone() } else { "<s>".to_string() };
        let before = if rng.one_in(2) { String::new() } else { format!("{}{}", rng.of(han), rng.of(han)) };
        let after = rng.one_in(4).then(|| rng.of(rows).0[0].clone());
        let sinit = if rng.one_in(2) { Sinit::Off } else { Sinit::Lift };
        let user = rng.one_in(2).then(|| User { words: own, score: *rng.of(&[-1.0, -1.5, crate::user_words::SCORE]) });
        let learn = (!rng.one_in(3)).then(|| Learn { learner, before: &before, after: after.as_deref(), today, eps_global: *rng.of(&[0.0, 1.0]), sinit, user });
        let text: String = (0..6).map(|_| rng.of(han).as_str()).collect();
        let recur = rng.one_in(2).then(|| RecurGrams::from_text(&text));
        let end_word = rng.of(han).clone();
        let end = rng.one_in(3).then_some((end_word.as_str(), -2.0, 0.25));
        for step in 0..12 {
            match rng.next(6) {
                0 if !segs.is_empty() => drop(segs.pop()),
                1 if !segs.is_empty() => {
                    let at = rng.next(segs.len());
                    segs[at] = seg(rng.of(codes));
                }
                _ => segs.push(seg(rng.of(codes))),
            }
            if segs.is_empty() {
                continue;
            }
            // A mixed word's edge over the first syllables; its text can be that of an ordinary path.
            let edge: Vec<(usize, &str, &[String])> = (0..if rng.one_in(3) { 1 + rng.next(2) } else { 0 })
                .map(|_| rng.of(rows))
                .filter(|r| r.0.len() <= segs.len())
                .map(|r| (r.0.len(), r.1.as_str(), r.0.as_slice()))
                .collect();
            let bonus = *rng.of(&[0.0, MIXED_BONUS]);
            let mixed = (!edge.is_empty()).then_some((edge.as_slice(), bonus));
            let end = || end.map_or(End::Eos, |(word, lp, delta)| End::Next { word, lp, delta });
            let old = super::decode_segment_toneless_impl(lex, &segs, lm, scoring, &start, end(), beam, learn.as_ref(), demote, fuzzy, 1.0, recur.as_ref(), colloq, mixed, None);
            let new = super::super::decode_segment_toneless_impl(lex, &segs, lm, scoring, &start, end(), beam, learn.as_ref(), demote, fuzzy, 1.0, recur.as_ref(), colloq, mixed, None);
            let old = bits(&old);
            assert!(bits(&new) == old, "{what}, step {step}, beam {beam}: no cache");
            let old_c = super::decode_segment_toneless_impl(lex, &segs, lm, scoring, &start, end(), beam, learn.as_ref(), demote, fuzzy, 1.0, recur.as_ref(), colloq, mixed, Some((&mut old_cache, 1, 1)));
            let new_c = super::super::decode_segment_toneless_impl(lex, &segs, lm, scoring, &start, end(), beam, learn.as_ref(), demote, fuzzy, 1.0, recur.as_ref(), colloq, mixed, Some((&mut new_cache, 1, 1)));
            assert!(bits(&old_c) == old, "{what}, step {step}, beam {beam}: the old one's cache");
            assert!(bits(&new_c) == old, "{what}, step {step}, beam {beam}: with a cache");
            compared.own += new_cache.cols.iter().flatten().flat_map(|h| &h.words).filter(|w| matches!(w.0, WordFrom::User(_))).count();
            compared.cached += assert_same_cache(&new_cache, &old_cache, &format!("{what}, step {step}, beam {beam}"));
            compared.decodes += 1;
            compared.with_tri += usize::from(lm.uses_tri(scoring));
            compared.with_reading += usize::from(lex.reading.is_some());
            compared.items += assert_same_items(lex, &segs, 1 + step % segs.len().min(3), (learner, own), fuzzy, colloq, &format!("{what}, step {step}"));
        }
    }

    /// Words for the user to have added: some that the lexicon has too, others made of its characters, and now and then more of one reading than a decode
    /// tries (`DECODE_PER_READING`).
    /// `crowd`: words of one or two readings that sound the same, more than any limit lets through, of which many are added.
    fn add(rng: &mut Rng, rows: &[(Vec<String>, String)], han: &[String], crowd: &[(Vec<String>, String)]) -> UserWords {
        let mut file = format!("{}\n", crate::user_words::HEADER);
        let (few, many) = (rng.next(30), if rng.one_in(8) { 60 } else { 0 });
        let one = rng.of(rows).0.clone();
        for n in 0..few + many {
            let (a, b) = (rng.of(rows).clone(), rng.of(rows).clone());
            let two = |rng: &mut Rng| -> String { (0..2).map(|_| *rng.of(&['甲', '乙', '丙'])).collect() };
            let (reading, word) = match rng.next(6) {
                _ if n >= few => ([one.clone(), one.clone()].concat(), (0..2 * one.len()).map(|_| *rng.of(&['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛'])).collect()),
                0 => a,
                1 => ([a.0, b.0].concat(), a.1 + &b.1),
                2 => ([a.0.clone(), b.0].concat(), format!("{}{}", rng.of(han), a.1)),
                // Any two syllables, which are typed one after the other more often than two words are.
                _ => (vec![rng.of(&a.0).clone(), rng.of(&b.0).clone()], two(rng)),
            };
            file += &format!("{}\t{word}\n", reading.join(" "));
        }
        for _ in 0..if crowd.is_empty() { 0 } else { 60 } {
            let (reading, word) = rng.of(crowd);
            file += &format!("{}\t{word}\n", reading.join(" "));
        }
        // Those that are no word (one character, too long, not Han) are left out here.
        UserWords::parse(file.as_bytes()).ok().unwrap()
    }

    fn teach(rng: &mut Rng, rows: &[(Vec<String>, String)], han: &[String], crowd: &[(Vec<String>, String)]) -> Learner {
        let mut l = Learner::default();
        // Picked after one another, as they are typed.
        for _ in 0..if crowd.is_empty() { 0 } else { 60 } {
            let (reading, word) = rng.of(crowd);
            l.teach(&context_key(&rng.of(crowd).1), reading, word, "", 20_000 - rng.next(3) as i64);
        }
        for _ in 0..rng.next(12) {
            let (reading, word) = rng.of(rows).clone();
            let other = rng.of(rows).1.clone();
            let context = match rng.next(4) {
                0 => format!("{NEXT_PREFIX}{}", rng.of(rows).0[0]),
                1 => format!("{NEXT_PREFIX}{}\u{1f}{}\u{1f}{}", rng.of(rows).0[0], rng.of(rows).0[0], rng.of(rows).0[0]),
                _ => context_key(&format!("{}{}", rng.of(han), rng.of(han))),
            };
            l.teach(&context, &reading, &word, &other, 20_000 - rng.next(3) as i64);
            if rng.one_in(3) {
                let (a, b) = (rng.of(rows).clone(), rng.of(rows).clone());
                let reading = [a.0, b.0].concat();
                if (NEWWORD_MIN..=NEWWORD_MAX).contains(&reading.len()) {
                    l.learn_new(&reading, &format!("{}{}", a.1, b.1), 20_000);
                }
            }
        }
        l
    }

    /// Small lexicons of few words and few scores, so that equal texts and equal scores are everywhere.
    #[test]
    fn a_small_record_per_path_decodes_as_a_copy_per_path_in_random_small_lexicons() {
        // The vocabulary is <s>, </s>, a, b. Every second lexicon gets the model with a trigram table for each profile and has more words of a and b, which the
        // table's contexts are made of: only with a table does the word before the last one keep two paths apart.
        let tiny = super::super::tests::tiny();
        let plain = Lm::parse(&tiny).unwrap();
        let mut with_tri = Lm::parse(&tiny).unwrap();
        let chat: &[((u32, u32), u64, &[(u32, u32)])] = &[
            ((0, 0), 6, &[(2, 3), (3, 2)]),
            ((0, 2), 5, &[(2, 1), (3, 3)]),
            ((0, 3), 4, &[(1, 1), (2, 2)]),
            ((2, 2), 4, &[(2, 2), (3, 1)]),
            ((2, 3), 5, &[(1, 1), (2, 3)]),
            ((3, 2), 6, &[(2, 2), (3, 3)]),
            ((3, 3), 3, &[(2, 2)]),
        ];
        with_tri.add_tri_for(Profile::Chat, test_tri(&tiny, 0.75, chat)).unwrap();
        with_tri.add_tri_for(Profile::Formal, test_tri(&tiny, 0.75, &chat[2..])).unwrap();
        let codes: Vec<String> = ["ni", "hk", "ma", "vs", "zs", "ui", "si"].map(String::from).to_vec();
        let bodies = ["ㄋㄧ", "ㄏㄠ", "ㄇㄚ", "ㄓㄨㄥ", "ㄗㄨㄥ", "ㄕ", "ㄙ"];
        let hans = [["甲", "乙", "丙", "a", "b"], ["a", "b", "甲", "乙", "丙"]].map(|h| h.map(String::from).to_vec());
        (TIED.set(0), CUT.set(0));
        let mut compared = Compared::default();
        for seed in 1..=LEXICONS {
            let (lm, han) = if seed % 2 == 0 { (&with_tri, &hans[1]) } else { (&plain, &hans[0]) };
            let mut rng = Rng::new(seed);
            let rng = &mut rng;
            let mut rows: Vec<(Vec<String>, String)> = Vec::new();
            let (mut base, mut talk, mut demoted) = (String::new(), String::new(), String::new());
            let kinds = 1 + rng.next(4);
            for _ in 0..8 + rng.next(40) {
                let l = *rng.of(&[1, 1, 1, 2, 2, 3]);
                let reading: Vec<String> = (0..l).map(|_| format!("{}{}", rng.of(&bodies), rng.of(&["", "ˊ", "ˇ", "ˋ"]))).collect();
                let word: String = (0..l).map(|_| han[rng.next(han.len().min(1 + kinds))].as_str()).collect();
                if rows.contains(&(reading.clone(), word.clone())) {
                    continue;
                }
                let score = -1.0 - 0.5 * rng.next(kinds) as f64;
                if !base.is_empty() && rng.one_in(8) {
                    talk += &format!("{}\t{word}\t{score}\tcolloq\n", reading.join("-"));
                } else {
                    base += &format!("{} {word} {score}\n", reading.join("-"));
                    if rng.one_in(4) {
                        demoted += &format!("{}\t{word}\t{}\ttest\ttest\n", reading.join("-"), rng.of(&["0.5", "1.0", "1.5"]));
                    }
                }
                rows.push((reading, word));
            }
            // Every fourth lexicon has a crowd: more words of one reading than `PER_KEY`, in the lexicon as well as in the colloquial rows, some with another
            // tone, and some also read with the sound that is taken for the first one (ㄓ and ㄗ, ㄕ and ㄙ). Its keys are typed most of the time.
            let (mut crowd, mut codes) = (Vec::new(), codes.clone());
            if seed % 4 < 1 {
                let (a, b) = (3 + rng.next(4), rng.next(bodies.len()));
                let like_a = [4, 3, 6, 5][a - 3];
                let chars = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛"];
                for word in chars.iter().flat_map(|x| chars.iter().map(move |y| format!("{x}{y}"))) {
                    let reading = vec![format!("{}{}", bodies[a], rng.of(&["ˊ", "ˊ", "ˊ", "ˇ"])), bodies[b].to_string()];
                    let score = -1.0 - 0.5 * rng.next(kinds + 3) as f64;
                    match rng.next(3) {
                        _ if rows.contains(&(reading.clone(), word.clone())) => {}
                        0 => base += &format!("{} {word} {score}\n", reading.join("-")),
                        1 => talk += &format!("{}\t{word}\t{score}\tcolloq\n", reading.join("-")),
                        _ => {}
                    }
                    if rng.one_in(3) {
                        base += &format!("{}{}-{} {word} {score}\n", bodies[like_a], rng.of(&["ˊ", "ˋ"]), bodies[b]);
                    }
                    crowd.push((reading, word));
                }
                codes.extend((0..codes.len()).flat_map(|_| [codes[a].clone(), codes[b].clone()]).collect::<Vec<_>>());
            }
            let dem = Demote::parse(&demoted).unwrap();
            // Every third lexicon comes with the table of how common a character's readings are.
            let mut capped = if seed % 3 == 0 {
                let (lex, reading) = crate::reading::test_support::built(&base, Some(&talk), "");
                CappedLexicon::new(Arc::new(lex), "", lm, Some(&dem)).unwrap().with_reading(reading)
            } else {
                let lex = Lexicon::parse_layers(&base, &[(&talk, OverlayLayer::Extra)], None).unwrap();
                CappedLexicon::new(Arc::new(lex), "", lm, Some(&dem)).unwrap()
            };
            if rng.one_in(3) {
                let boosted = (0..3).map(|_| rng.of(&rows).clone()).map(|(syls, word)| WordBoostRow { line: 1, word, syls, school: false });
                capped = capped.with_word_boost(&WordBoost::new(boosted.collect::<Vec<_>>(), ""));
                capped.set_word_boost(true, 0.5);
            }
            for n in 0..4 {
                let learner = teach(rng, &rows, han, &crowd);
                let own = add(rng, &rows, han, &crowd);
                walk(rng, &capped, lm, &codes, han, &rows, (&learner, &own), &mut compared, &format!("lexicon {seed}, walk {n}"));
            }
        }
        println!("{compared}");
        // A lexicon gives about 90 cut columns, 36 of them between equal scores, 88 items, and 520 cached paths with 49 words of the user, with 200 lexicons as with
        // 3,000: half of that must be there.
        let n = LEXICONS as usize;
        assert!(CUT.get() > 45 * n && TIED.get() > 18 * n, "the beam cuts, also between equal scores");
        assert!(compared.cached > 260 * n && compared.own > 24 * n, "the caches held paths, and words of the user on them");
        assert!(compared.with_tri > 5 * n, "the trigram table was in use, so the word before the last one is part of a path's key");
        assert!(compared.with_reading > 5 * n && compared.items > 44 * n, "a reading table was in use, and spans had items");
    }

    /// Scores that are no numbers are sorted without a panic: a positive NaN, as here, comes first (which sign a sum gives is up to the processor), then the
    /// numbers from the best down, equal ones in the order of the steps. The shipped lexicon gives no such score; one with a word at 400 and one at -400 does.
    #[test]
    fn a_column_with_scores_that_are_no_numbers_is_sorted_without_a_panic() {
        let lm = Lm::parse(&super::super::tests::tiny()).unwrap();
        let start = TonelessHyp { score: 0.0, surface: String::new(), words: Vec::new(), prev: None, last: None, ctx: lm.ctx_of(None), tri: None };
        let hyps = vec![vec![start]];
        for seed in 1..=200 {
            let mut rng = Rng::new(seed);
            let scores: Vec<f64> = (0..200).map(|_| *rng.of(&[f64::NAN, f64::NEG_INFINITY, -1.0, -1.5, -2.0, -2.5, 0.0])).collect();
            let word = |i: usize| TonelessWord { word: crate::WordBuf::Owned(i.to_string().into()), wid: None, from: WordFrom::Elsewhere, l: 1, sound: false, mixed: false, reading: Vec::new().into() };
            let step = |(i, &score): (usize, &f64)| TonelessStep { score, lp: 0.0, delta: 0.0, sinit_mark: None, parent: 0, word: i as u32 };
            let col = TonelessColumn { at: 1, steps: scores.iter().enumerate().map(step).collect(), words: (0..scores.len()).map(word).collect() };
            let got: Vec<usize> = col.best(&hyps, scores.len(), &lm, Scoring::from(0.5), &mut TriMemo::default()).iter().map(|h| h.surface.parse().unwrap()).collect();
            let rank = |i: usize| (!scores[i].is_nan(), if scores[i].is_nan() { 0.0 } else { -scores[i] }, i);
            assert_eq!(got.len(), scores.len());
            assert!(got.windows(2).all(|w| rank(w[0]).partial_cmp(&rank(w[1])) == Some(std::cmp::Ordering::Less)), "seed {seed}: {got:?}");
        }
    }

    /// The shipped lexicon with the default packs and the shipped model: random syllables and real words.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "the real model and many decodes: release build only")]
    fn a_small_record_per_path_decodes_as_a_copy_per_path_in_the_shipped_lexicon() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let (dir, lm_dir) = (root.join("data/lexicon"), root.join("data/lm"));
        if !dir.join("bopomola-data.txt").exists() || !lm_dir.join("bigram.sjlm").exists() {
            println!("skipping the comparison in the shipped lexicon: no data/lm/bigram.sjlm");
            return;
        }
        let mut e = crate::engine::Engine::new_with_packs(&dir, crate::engine::Layout::Flypy, Some((&root.join("data/packs"), 29))).unwrap();
        e.load_lm(&lm_dir.join("bigram.sjlm")).unwrap();
        let (capped, lm) = e.lm_parts();
        let mut code_of: HashMap<String, String> = HashMap::new();
        for a in 'a'..='z' {
            for b in 'a'..='z' {
                let c = format!("{a}{b}");
                let segs = crate::flypy::segment(&c);
                if crate::flypy::valid_prefix_len(&segs) == 1 && segs.len() == 1 {
                    segs[0].bodies().iter().for_each(|x| drop(code_of.insert(x.to_string(), c.clone())));
                }
            }
        }
        assert!(code_of.len() > 300);
        let base = capped.base.clone();
        let mut all: Vec<String> = code_of.values().cloned().collect();
        all.sort();
        (TIED.set(0), CUT.set(0));
        let mut compared = Compared::default();
        for seed in 1..=WALKS {
            let mut rng = Rng::new(seed ^ 0x5eed);
            let rng = &mut rng;
            // Real words: what they are read as gives the syllables, so that long words and their parts meet.
            let mut rows: Vec<(Vec<String>, String)> = Vec::new();
            while rows.len() < 6 {
                let r = rng.next(base.n_readings());
                let (reading, range) = (base.reading_key_names(r), base.range(r));
                if reading.len() <= 4 && reading.iter().all(|s| code_of.contains_key(crate::flypy::strip_tone(s))) {
                    rows.push((reading, capped.word_of(&capped.cent(range.start + rng.next(range.len().min(3)))).to_string()));
                }
            }
            let mut codes: Vec<String> = rows.iter().flat_map(|r| &r.0).map(|s| code_of[crate::flypy::strip_tone(s)].clone()).collect();
            if rng.one_in(3) {
                codes.extend((0..4).map(|_| rng.of(&all).clone()));
            }
            let han: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
            let learner = teach(rng, &rows, &han, &[]);
            let own = add(rng, &rows, &han, &[]);
            walk(rng, capped, lm, &codes, &han, &rows, (&learner, &own), &mut compared, &format!("walk {seed}"));
        }
        println!("{compared}");
        assert!(CUT.get() > 10_000 && compared.cached > 65_000 && compared.own > 1_000, "the beam cuts, and the caches held paths and words of the user on them");
    }
}
