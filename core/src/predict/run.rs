//! The row of the prediction list from runs of the reading order (contract pred-index-2 §5): a typed prefix, or finished syllables with a last
//! one that may be open, is one run of the core's entries and one of the layer's. The words the context's row has come from the parts of the
//! row whose words start with a first character some entry of the run has; the others from the bounds, best first, until no bound can reach
//! the last place. The answer is `row_general_scan`'s, bit for bit.

use super::{core_rk, Ent, EntsView, Hit, Index, IndexCore, IndexLayer, Mode, Query, Row, Syl, Unit};
use crate::lm::row::RowBuf;
use crate::lm::{pow10, Ctx, Lm, PlainCtx, PredExcl, Profile, Scores, Scoring};
use crate::predidx::order::{Bits, Bytes, Found, Sids, Tables, Window, UB_BLOCK};
use crate::{Lexicon, WordBuf};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// The words of the sentence start kept per prefix: the most any query of the engine asks for.
pub(super) const START_K: usize = crate::engine::PREDICT_SCAN;

/// In a place: it is one of the layer's reading order, not the core's.
const IN_LAYER: u32 = 1 << 31;
/// In a place of `over`: the prediction list leaves this reading of the word out (`PredExcl`).
const LEFT_OUT: u32 = 1 << 30;

#[inline]
fn bit(b: &[u64], i: u32) -> bool {
    b.get(i as usize / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
}

// ---------- the layer's part ----------

/// What depends on the enabled packs and on the readings the list leaves out, on the heap: the layer's entries in reading order, and the words for
/// which the core's records alone do not answer. Without a layer the first part is empty.
pub(super) struct LayerOrder {
    /// The syllables of the whole lexicon; the numbers are not the core's (`Tables::res`).
    sids: Sids,
    /// Reading order -> the layer entry's position; per place the second syllable's number plus one (0: none) and the bounds' codes, on the core's scale.
    rx: Box<[u32]>,
    second: Box<[u16]>,
    ub: Box<[[u16; 2]]>,
    ub_most: Box<[[u16; 2]]>,
    /// Where the entries of each first syllable start, and their number.
    sid_at: Box<[u32]>,
    /// First characters as in the core's tables: the prefixes the layer's entries have, then the syllables.
    prefixes: Vec<Vec<char>>,
    fc_off: Box<[u32]>,
    fc_list: Box<[u16]>,
    /// By model id, the words the layer has an entry of, or replaced a reading of, or the list leaves a reading of out: a bit each, how many come before each
    /// 64, and per such word its live entries, best first: the place (`IN_LAYER`, `LEFT_OUT`) and the score.
    touched: Box<[u64]>,
    rank: Box<[u32]>,
    over_off: Box<[u32]>,
    over_at: Box<[u32]>,
    over_lp: Box<[f64]>,
}

/// One live entry of a word in `over`.
#[derive(Clone, Copy)]
struct Over {
    at: u32,
    lp: f64,
}

impl LayerOrder {
    pub(super) fn build(core: &IndexCore, layer: Option<&IndexLayer>, lex: &Lexicon, excl: &PredExcl, lm: &Lm) -> LayerOrder {
        let t = &core.order;
        let (lv, sv, b) = (lex.startup_view(), lm.startup_view(), t.load_view());
        let ents_view = core.ents.startup_view();
        let cents = ents_view.view();
        let (ents, syls, rd_to_lex, dead): (&[Ent], &[Option<Syl>], &[u32], &[u64]) = match layer {
            Some(l) => (&l.ents, &l.syls, &l.rd_to_lex, &l.dead_ents),
            None => (&[], &[], &[], &[]),
        };
        let sids = Sids::of(core.syls.iter().chain(syls).map(Option::as_ref), u16::MAX as usize - 1).unwrap_or_else(|_| panic!("the packs have too many syllables"));

        // The layer's entries in reading order: as in the core, entries read the same stay in index order.
        let (mut seqs, mut seq_at) = (Vec::<u16>::new(), vec![0u32]);
        for &r in rd_to_lex {
            seqs.extend(lv.key_of(r as usize).iter().map(|s| sids.of_syllable(s)));
            seq_at.push(seqs.len() as u32);
        }
        let seq = |p: u32| {
            let rd = ents[p as usize].rd as usize;
            &seqs[seq_at[rd] as usize..seq_at[rd + 1] as usize]
        };
        let mut rx: Box<[u32]> = (0..ents.len() as u32).collect();
        rx.sort_unstable_by(|&a, &b| seq(a).cmp(seq(b)).then(a.cmp(&b)));
        let mut place = vec![0u32; rx.len()];
        let mut sid_at = vec![rx.len() as u32; sids.len() + 1];
        for (i, &p) in rx.iter().enumerate().rev() {
            place[p as usize] = i as u32;
            sid_at[seq(p)[0] as usize] = i as u32;
        }
        (0..sids.len()).rev().for_each(|s| sid_at[s] = sid_at[s].min(sid_at[s + 1]));
        let second = rx.iter().map(|&p| seq(p).get(1).map_or(0, |s| s + 1)).collect();
        let most = sv.class_most();
        let ub: Box<[[u16; 2]]> = rx
            .iter()
            .map(|&p| {
                let e = &ents[p as usize];
                let u = sv.unseen_most((e.wid != u32::MAX).then_some(e.wid), e.lp, &most);
                [t.res.scale[0].code(u[0]), t.res.scale[1].code(u[1])]
            })
            .collect();
        let ub_most = ub.chunks(UB_BLOCK).map(|c| c.iter().fold([0; 2], |m: [u16; 2], q| [m[0].max(q[0]), m[1].max(q[1])])).collect();

        // The first characters.
        let mut chars = Bits::new(sids.len(), t.res.char_start.len() - 1);
        for (p, e) in ents.iter().enumerate().filter(|(_, e)| e.wid != u32::MAX && e.wid >= 2) {
            chars.set(seq(p as u32)[0] as usize, t.res.char_start.partition_point(|&s| s <= e.wid) - 1);
        }
        let prefixes = sids.prefixes(|s| sid_at[s] < sid_at[s + 1]);
        let (mut fc_off, mut fc_list) = (Vec::with_capacity(prefixes.len() + sids.len() + 1), Vec::new());
        fc_off.push(0);
        for g in prefixes.iter().map(|p| sids.starting(p)).chain((0..sids.len()).map(|s| s..s + 1)) {
            fc_list.extend(chars.union(g));
            fc_off.push(fc_list.len() as u32);
        }

        // The words the core's records do not answer for.
        let mut touched = vec![0u64; lm.vocab_len().div_ceil(64)].into_boxed_slice();
        let mut words: Vec<(u32, u32)> = ents.iter().map(|e| (e.wid, e.wix)).collect();
        for (k, &w) in dead.iter().enumerate() {
            let mut b = w;
            while b != 0 {
                let e = cents.get(k * 64 + b.trailing_zeros() as usize);
                words.push((e.wid, e.wix));
                b &= b - 1;
            }
        }
        words.extend(excl.words().map(|wix| (sv.word_id(&lv.word_by_wix(wix)).unwrap_or(u32::MAX), wix)));
        words.retain(|w| w.0 != u32::MAX);
        words.sort_unstable();
        words.dedup();
        words.iter().for_each(|w| touched[w.0 as usize / 64] |= 1 << (w.0 % 64));
        let mut rank = Vec::with_capacity(touched.len());
        let mut n = 0;
        for w in &touched {
            rank.push(n);
            n += w.count_ones();
        }
        let mut by_wix: Vec<(u32, u32)> = ents.iter().enumerate().map(|(p, e)| (e.wix, p as u32)).collect();
        by_wix.sort_unstable();
        let (mut over_off, mut over_at, mut over_lp) = (Vec::with_capacity(words.len() + 1), Vec::new(), Vec::new());
        over_off.push(0);
        // (place, score, `Index::rk`'s sort key).
        let (core_words, mut live) = (core.base.core_word_count() as u32, Vec::<(u32, f64, u64)>::new());
        let rd_view = core.rd_to_lex.startup_view();
        for &(_, wix) in &words {
            live.clear();
            if wix < core_words {
                for i in t.places(&b, t.word_in(&b, wix)) {
                    let pos = t.pos_in(&b, i);
                    if !bit(dead, pos) {
                        let e = cents.get(pos as usize);
                        let out = excl.contains(wix, rd_view.get(e.rd as usize));
                        live.push((i | if out { LEFT_OUT } else { 0 }, e.lp, core_rk(e.rd)));
                    }
                }
            }
            for &(_, p) in by_wix[by_wix.partition_point(|x| x.0 < wix)..].iter().take_while(|x| x.0 == wix) {
                let e = &ents[p as usize];
                let out = excl.contains(wix, rd_to_lex[e.rd as usize]);
                live.push((place[p as usize] | IN_LAYER | if out { LEFT_OUT } else { 0 }, e.lp, layer.expect("its entry").rk(e.rd)));
            }
            // The order of the index for entries of one word: of two with one score, the one whose reading sorts first.
            live.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)));
            over_at.extend(live.iter().map(|x| x.0));
            over_lp.extend(live.iter().map(|x| x.1));
            over_off.push(over_at.len() as u32);
        }
        LayerOrder {
            sids,
            rx,
            second,
            ub,
            ub_most,
            sid_at: sid_at.into(),
            prefixes,
            fc_off: fc_off.into(),
            fc_list: fc_list.into(),
            touched,
            rank: rank.into(),
            over_off: over_off.into(),
            over_at: over_at.into(),
            over_lp: over_lp.into(),
        }
    }

    /// The first characters under a typed unit.
    fn first_chars(&self, u: &Unit) -> &[u16] {
        let g = if u.done { self.sids.find(&u.chars, u.tone).map(|s| self.prefixes.len() + s) } else { self.prefixes.binary_search_by(|p| p.as_slice().cmp(&u.chars)).ok() };
        g.map_or(&[], |g| &self.fc_list[self.fc_off[g] as usize..self.fc_off[g + 1] as usize])
    }

    /// The live entries of the word `wid`, best first; `None` when the core's record answers for it.
    #[inline]
    fn over(&self, wid: u32) -> Option<impl Iterator<Item = Over> + '_> {
        let (k, b) = (wid as usize / 64, wid % 64);
        let w = self.touched[k];
        (w >> b & 1 == 1).then(|| {
            let r = self.rank[k] as usize + (w & ((1 << b) - 1)).count_ones() as usize;
            let of = self.over_off[r] as usize..self.over_off[r + 1] as usize;
            self.over_at[of.clone()].iter().zip(&self.over_lp[of]).map(|(&at, &lp)| Over { at, lp })
        })
    }

    /// The bytes of each table (`core_size`).
    #[cfg(test)]
    pub(super) fn field_bytes(&self) -> Vec<(&'static str, usize)> {
        let of = std::mem::size_of_val::<[u32]>;
        vec![
            ("layer order", of(&self.rx) + of(&self.sid_at) + self.second.len() * 2),
            ("layer bounds", (self.ub.len() + self.ub_most.len()) * 4),
            ("layer first characters", of(&self.fc_off) + self.fc_list.len() * 2 + self.prefixes.iter().map(|p| 24 + p.capacity() * 4).sum::<usize>()),
            ("touched words", self.touched.len() * 8 + of(&self.rank) + of(&self.over_off) + of(&self.over_at) + self.over_lp.len() * 8),
        ]
    }
}

// ---------- the runs ----------

/// A run of each part's reading order.
#[derive(Clone, Copy, Debug)]
struct Runs {
    core: (u32, u32),
    layer: (u32, u32),
}

impl Runs {
    #[inline]
    fn has(&self, at: u32) -> bool {
        let (r, i) = if at & IN_LAYER != 0 { (self.layer, at & !IN_LAYER) } else { (self.core, at) };
        r.0 <= i && i < r.1
    }
}

/// The first place in `a..z` that `below` does not hold for; it holds for a run from `a` on.
fn point(mut a: u32, mut z: u32, below: impl Fn(u32) -> bool) -> u32 {
    while a < z {
        let m = a + (z - a) / 2;
        if below(m) {
            a = m + 1;
        } else {
            z = m;
        }
    }
    a
}

/// The run of one part that `units` take, every one but the last finished: `sid_at` and `sids` are the part's, `syl_at(place, k)` the number of the k-th
/// syllable (from 1) of the entry there plus one, 0 for a shorter reading.
fn run_of(units: &[Unit], sids: &Sids, sid_at: &[u32], syl_at: impl Fn(u32, usize) -> u16) -> (u32, u32) {
    let s = sids.taken_by(&units[0]);
    let (mut a, mut z) = (sid_at[s.start], sid_at[s.end]);
    for (k, u) in units.iter().enumerate().skip(1) {
        let s = sids.taken_by(u);
        if a >= z || s.is_empty() {
            return (a, a);
        }
        let (lo, hi) = (s.start as u16 + 1, s.end as u16 + 1);
        a = point(a, z, |i| syl_at(i, k) < lo);
        z = point(a, z, |i| syl_at(i, k) < hi);
    }
    (a, z)
}

impl Index {
    fn runs(&self, units: &[Unit]) -> Runs {
        let (t, o) = (&self.core.order, &self.order);
        let core = run_of(units, &t.res.sids, &t.res.sid_at, |i, k| {
            if k == 1 {
                return t.second(i);
            }
            let e = self.core.ents.get(t.pos_in(t.bytes(), i) as usize);
            let r = self.core.rd_to_lex.get(e.rd as usize);
            self.lex.reading_syl_ids(r as usize).iter().nth(k).map_or(0, |s| t.res.sids.of_syllable(s) + 1)
        });
        let layer = self.layer.as_ref().map_or((0, 0), |l| {
            run_of(units, &o.sids, &o.sid_at, |i, k| {
                if k == 1 {
                    return o.second[i as usize];
                }
                let e = &l.ents[o.rx[i as usize] as usize];
                self.lex.reading_syl_ids(l.rd_to_lex[e.rd as usize] as usize).iter().nth(k).map_or(0, |s| o.sids.of_syllable(s) + 1)
            })
        });
        Runs { core, layer }
    }

    /// The runs of model ids whose first character some entry under `u` has, neighbours joined.
    fn id_runs(&self, u: &Unit, out: &mut Vec<(u32, u32)>) {
        out.clear();
        let start = &self.core.order.res.char_start;
        let (mut a, mut b) = (self.core.order.first_chars(u), self.order.first_chars(u));
        while let Some(c) = [a.first(), b.first()].into_iter().flatten().min().copied() {
            a = a.strip_prefix(&[c]).unwrap_or(a);
            b = b.strip_prefix(&[c]).unwrap_or(b);
            let (s, e) = (start[c as usize], start[c as usize + 1]);
            match out.last_mut() {
                Some(l) if l.1 == s => l.1 = e,
                _ => out.push((s, e)),
            }
        }
    }

    /// The entry at a place of either part's reading order.
    fn hit_at(&self, at: u32) -> Hit {
        match &self.layer {
            Some(l) if at & IN_LAYER != 0 => Hit(l.ents[self.order.rx[(at & !IN_LAYER) as usize] as usize], true),
            _ => Hit(self.core.ents.get(self.core.order.pos_in(self.core.order.bytes(), at) as usize), false),
        }
    }
}

// ---------- the best few ----------

/// An entry in the running for a row: its score, its place and the entry.
#[derive(Clone, Copy)]
struct Best {
    s: f64,
    at: u32,
    h: Hit,
}

/// The order of a tier: (-score, word length, reading, word). `word` reads an entry's word.
fn order<'w>(idx: &Index, word: &impl Fn(Hit) -> WordBuf<'w>, a: &Best, b: &Best) -> Ordering {
    b.s.partial_cmp(&a.s).unwrap_or(Ordering::Equal).then_with(|| {
        let (x, y) = (a.h, b.h);
        let by_word = || if !x.1 && !y.1 { x.0.wix.cmp(&y.0.wix) } else { word(x).cmp(&word(y)) };
        x.0.wlen.cmp(&y.0.wlen).then_with(|| idx.rk(x).cmp(&idx.rk(y))).then_with(by_word)
    })
}

/// The best `k` entries of a tier, each word once.
struct Top {
    k: usize,
    v: Vec<Best>,
}

impl Top {
    fn new(k: usize) -> Top {
        Top { k, v: Vec::with_capacity(k.min(64) + 1) }
    }
    /// What a score must reach to enter; an equal one may.
    #[inline]
    fn floor(&self) -> f64 {
        if self.v.len() < self.k { f64::NEG_INFINITY } else { self.v[self.k - 1].s }
    }
    fn push<'w>(&mut self, idx: &Index, word: &impl Fn(Hit) -> WordBuf<'w>, new: Best) {
        // Another reading of a word already here: the better of the two stays.
        if let Some(j) = self.v.iter().position(|x| x.h.0.wix == new.h.0.wix) {
            if order(idx, word, &new, &self.v[j]) != Ordering::Less {
                return;
            }
            self.v.remove(j);
        }
        let at = self.v.partition_point(|x| order(idx, word, x, &new) == Ordering::Less);
        if at < self.k {
            self.v.insert(at, new);
            self.v.truncate(self.k);
        }
    }
}

// ---------- the row ----------

/// The buffers of a query, kept by the caller from one to the next. Nothing in them outlives a query: each starts by clearing them.
#[derive(Default)]
pub(super) struct RunScratch {
    row: RowBuf,
    rec: Window,
    ub: Window,
    ids: Vec<(u32, u32)>,
    queue: BinaryHeap<(u16, u32)>,
}

/// In an item of the queue: a block of entries, by its number, not one entry.
const BLOCK: u32 = 1 << 30;

/// The profile slot whose bounds are bounds of `cfg`'s scores.
fn slot(cfg: Scoring) -> Option<usize> {
    let p = cfg.profile?;
    (cfg.lam.to_bits() == p.lambda().to_bits()).then_some(usize::from(p == Profile::Formal))
}

/// The row's words of the first tier: the best `limit`, how many there are, and the ids of the first `limit` met.
struct Seen {
    top: Vec<Best>,
    n: usize,
    ids: Vec<u32>,
}

impl Index {
    /// `row_general` from the runs; `None` for a query that is no run or whose scores the bounds do not cover: abbreviations, `Mode::PT`, a lambda
    /// that is no profile's, a back-off weight that is not positive.
    pub(super) fn row_run(&self, lm: &Lm, cfg: Scoring, v: &str, q: &Query<'_>, sc: &mut RunScratch) -> Option<Row> {
        let (last, init) = q.units.split_last()?;
        // One open unit reads the same in `Mode::PA` as in `Mode::P`.
        let abbreviated = q.mode == Mode::PA && !init.is_empty() && !last.done;
        if q.mode == Mode::PT || q.limit == 0 || abbreviated || !init.iter().all(|u| u.done) || q.units.iter().any(|u| u.chars.is_empty()) {
            return None;
        }
        let prof = slot(cfg)?;
        let cx = lm.context_of(v);
        let scores = lm.scores(cfg, cx);
        if scores.ctx.back.is_nan() || scores.ctx.back <= 0.0 {
            return None;
        }
        let runs = self.runs(q.units);
        if runs.core.0 >= runs.core.1 && runs.layer.0 >= runs.layer.1 {
            return Some(Vec::new());
        }
        let seen = self.start_row(lm, cfg, cx, prof, q).unwrap_or_else(|| self.seen_row(&scores, q, &runs, sc));
        let mut out: Row = seen.top.iter().map(|b| (b.h, b.s, 0)).collect();
        if seen.n < q.limit {
            let rest = self.other_words(&scores, prof, q, &runs, q.limit - seen.n, &seen.ids, sc);
            out.extend(rest.into_iter().map(|b| (b.h, b.s, 1)));
        }
        Some(out)
    }

    /// The first tier at the sentence start, from the table made at load: for one open unit, no length limit, at most `START_K` words.
    fn start_row(&self, lm: &Lm, cfg: Scoring, cx: Ctx, prof: usize, q: &Query<'_>) -> Option<Seen> {
        let [u] = q.units else { return None };
        if u.done || q.max_chars.is_some() || q.limit > START_K {
            return None;
        }
        let (n, places) = self.starts.get()?.row(cx, self.pid(&u.chars)?, prof)?;
        #[cfg(test)]
        START_ROWS.with(|c| c.set(c.get() + 1));
        let hits = places.iter().map(|&at| (at, self.hit_at(at)));
        let top: Vec<Best> = hits.map(|(at, h)| Best { s: lm.word_by_id(cfg, cx, Some(h.0.wid), h.0.lp), at, h }).take(q.limit).collect();
        let ids = top.iter().map(|b| b.h.0.wid).collect();
        Some(Seen { top, n, ids })
    }

    /// The first tier: the words of the context's row with an entry in the runs.
    fn seen_row(&self, scores: &Scores<'_>, q: &Query<'_>, runs: &Runs, sc: &mut RunScratch) -> Seen {
        let t = &self.core.order;
        let word = |h: Hit| self.hword(h);
        let (mut top, mut n, mut ids) = (Top::new(q.limit), 0, Vec::new());
        if scores.ctx.degree() == 0 {
            return Seen { top: top.v, n, ids };
        }
        self.id_runs(&q.units[0], &mut sc.ids);
        sc.rec.reset();
        let window = &mut sc.rec;
        scores.ctx.walk(&sc.ids, &mut sc.row, |wid, k| {
            let r = t.rec(window, wid);
            let (at, lp, p10) = if let Some(mut live) = self.order.over(wid) {
                match live.find(|e| e.at & LEFT_OUT == 0 && runs.has(e.at)) {
                    Some(e) => (e.at, e.lp, pow10(e.lp)),
                    None => return,
                }
            } else {
                let found = match r.at.find() {
                    Found::None => None,
                    Found::One(place) => Some((place, r.code)).filter(|x| runs.has(x.0)),
                    Found::Several(l) => t.several(t.bytes(), l).find(|x| runs.has(x.0)),
                };
                let Some((place, code)) = found else { return };
                (place, t.res.scores[code as usize], t.res.p10[code as usize])
            };
            // A word over the length limit is in no tier.
            if q.max_chars.is_some_and(|most| self.hit_at(at).0.wlen as usize > most) {
                return;
            }
            n += 1;
            if ids.len() < q.limit {
                ids.push(wid);
            }
            let (p, floor) = (scores.seen(k, &r.side, p10), top.floor());
            if scores.term_most(p, lp) < floor {
                return;
            }
            let s = scores.term(p, lp);
            if s >= floor {
                top.push(self, &word, Best { s, at, h: self.hit_at(at) });
            }
        });
        Seen { top: top.v, n, ids }
    }

    /// The second tier: the best `k` words in the runs that the row does not have; `ids` are those it has.
    #[allow(clippy::too_many_arguments)]
    fn other_words(&self, scores: &Scores<'_>, prof: usize, q: &Query<'_>, runs: &Runs, k: usize, ids: &[u32], sc: &mut RunScratch) -> Vec<Best> {
        let (t, o) = (&self.core.order, &self.order);
        let word = |h: Hit| self.hword(h);
        let mut top = Top::new(k);
        // The bounds leave out what the context's weight adds to every score alike.
        let shift = scores.term(scores.ctx.back, 0.0);
        let reach = |code: u16| shift + t.res.scale[prof].value(code);
        sc.ub.reset();
        sc.queue.clear();
        for (r, most, part) in [(runs.core, &t.res.ub_most, 0), (runs.layer, &o.ub_most, IN_LAYER)] {
            if r.0 < r.1 {
                let (a, z) = (r.0 as usize / UB_BLOCK, (r.1 as usize - 1) / UB_BLOCK);
                sc.queue.extend((a..=z).map(|g| (most[g][prof], part | BLOCK | g as u32)));
            }
        }
        while let Some((code, item)) = sc.queue.pop() {
            // Only a bound strictly below the last place ends the search: an equal score still has its place by length, reading and word.
            if reach(code) < top.floor() {
                break;
            }
            let (part, i) = (item & IN_LAYER, item & !(IN_LAYER | BLOCK));
            if item & BLOCK != 0 {
                let r = if part != 0 { runs.layer } else { runs.core };
                for j in (i * UB_BLOCK as u32).max(r.0)..((i + 1) * UB_BLOCK as u32).min(r.1) {
                    let code = if part != 0 { o.ub[j as usize][prof] } else { t.bound(&mut sc.ub, j, prof) };
                    if reach(code) >= top.floor() {
                        sc.queue.push((code, part | j));
                    }
                }
                continue;
            }
            let h = match &self.layer {
                Some(l) if part != 0 => Hit(l.ents[o.rx[i as usize] as usize], true),
                l => {
                    let pos = t.pos_in(t.bytes(), i);
                    if l.as_ref().is_some_and(|l| bit(&l.dead_ents, pos)) {
                        continue;
                    }
                    Hit(self.core.ents.get(pos as usize), false)
                }
            };
            let e = &h.0;
            if q.max_chars.is_some_and(|most| e.wlen as usize > most) || e.wid != u32::MAX && ids.contains(&e.wid) {
                continue;
            }
            if self.excl.has_word(e.wix) && self.excl.contains(e.wix, self.lex_reading(h, |i| self.core.rd_to_lex.get(i)) as u32) {
                continue;
            }
            let side = (e.wid != u32::MAX).then(|| t.rec_in(t.bytes(), e.wid).side);
            let s = scores.term(scores.unseen(side.as_ref(), pow10(e.lp)), e.lp);
            if s >= top.floor() {
                top.push(self, &word, Best { s, at: part | i, h });
            }
        }
        top.v
    }
}

#[cfg(test)]
thread_local! {
    /// How many rows came from the sentence start's table.
    pub(super) static START_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// ---------- the sentence start ----------

/// The first tier at the sentence start for every prefix, whose row is 192,638 edges long: how many words it has, and the places of the best
/// `START_K` in either profile. Made in the one walk that adds up `StartTotals`.
pub(super) struct StartRows {
    n: Box<[u32]>,
    /// Per prefix number `START_K` places for the first profile slot, then for the second.
    places: Box<[u32]>,
}

impl StartRows {
    pub(super) fn row(&self, pid: u32, prof: usize) -> Option<(usize, &[u32])> {
        let n = *self.n.get(pid as usize)? as usize;
        let at = (2 * pid as usize + prof) * START_K;
        Some((n, &self.places[at..at + n.min(START_K)]))
    }
    #[cfg(test)]
    pub(super) fn same_as(&self, o: &StartRows) -> bool {
        (0..self.n.len().max(o.n.len()) as u32).all(|p| (0..2).all(|k| self.row(p, k) == o.row(p, k)))
    }
}

/// Reads of the walk over the sentence start's row, through the views of a load.
pub(super) struct StartWalk<'a, B: Bytes> {
    pub(super) idx: &'a Index,
    pub(super) b: &'a B,
    pub(super) ents: EntsView<'a>,
    /// Per syllable number of the core and of the whole lexicon: the numbers of its prefixes (`Index::pid`), shortest first.
    core_pids: Vec<Vec<u32>>,
    layer_pids: Vec<Vec<u32>>,
}

impl<'a, B: Bytes> StartWalk<'a, B> {
    pub(super) fn new(idx: &'a Index, b: &'a B, ents: EntsView<'a>) -> StartWalk<'a, B> {
        let pids = |sids: &Sids, at: &[u32]| (0..sids.len()).map(|s| (1..=if at[s] < at[s + 1] { sids.symbols(s).len() } else { 0 }).map(|j| idx.pid(&sids.symbols(s)[..j]).expect("a prefix of an entry has a number")).collect()).collect();
        StartWalk { idx, b, ents, core_pids: pids(&idx.core.order.res.sids, &idx.core.order.res.sid_at), layer_pids: pids(&idx.order.sids, &idx.order.sid_at) }
    }

    fn tables(&self) -> &'a Tables {
        &self.idx.core.order
    }

    /// The live entries of the word `wid`, best first: place, score, whether the list leaves the reading out.
    pub(super) fn entries(&self, wid: u32, out: &mut Vec<(u32, f64, bool)>) {
        out.clear();
        if let Some(live) = self.idx.order.over(wid) {
            out.extend(live.map(|e| (e.at & !LEFT_OUT, e.lp, e.at & LEFT_OUT != 0)));
            return;
        }
        let t = self.tables();
        let r = t.rec_in(self.b, wid);
        let score = |code: u16| t.res.scores[code as usize];
        match r.at.find() {
            Found::None => {}
            Found::One(place) => out.push((place, score(r.code), false)),
            Found::Several(l) => out.extend(t.several(self.b, l).map(|(place, code)| (place, score(code), false))),
        }
    }

    /// The numbers of the prefixes of the first syllable of the entry at `at`.
    pub(super) fn pids(&self, at: u32) -> &[u32] {
        let (sid_at, pids, i) = if at & IN_LAYER != 0 { (&self.idx.order.sid_at, &self.layer_pids, at & !IN_LAYER) } else { (&self.tables().res.sid_at, &self.core_pids, at) };
        &pids[sid_at.partition_point(|&a| a <= i) - 1]
    }

    fn hit(&self, at: u32) -> Hit {
        match &self.idx.layer {
            Some(l) if at & IN_LAYER != 0 => Hit(l.ents[self.idx.order.rx[(at & !IN_LAYER) as usize] as usize], true),
            _ => Hit(self.ents.get(self.tables().pos_in(self.b, at) as usize), false),
        }
    }
}

/// `StartRows` being filled.
pub(super) struct StartFill {
    n: Vec<u32>,
    /// `2 * START_K` a prefix, in one allocation; `len` says how many of each half are there.
    best: Vec<Best>,
    len: Vec<u8>,
}

impl StartFill {
    pub(super) fn new(prefixes: usize) -> StartFill {
        const { assert!(START_K <= u8::MAX as usize) };
        let none = Best { s: f64::NEG_INFINITY, at: 0, h: Hit(Ent { lp: 0.0, wid: u32::MAX, wix: u32::MAX, rd: 0, wlen: 0 }, false) };
        StartFill { n: vec![0; prefixes], best: vec![none; prefixes * 2 * START_K], len: vec![0; prefixes * 2] }
    }

    /// The word joins the prefix `pid` with the entry at `at`; `p` are its probabilities for the two profiles.
    pub(super) fn add<'w, B: Bytes>(&mut self, w: &StartWalk<'_, B>, word: &impl Fn(Hit) -> WordBuf<'w>, scores: &[Scores<'_>; 2], pid: u32, at: u32, lp: f64, p: [f64; 2]) {
        self.n[pid as usize] += 1;
        let mut hit = None;
        for (prof, p) in p.into_iter().enumerate() {
            let slot = 2 * pid as usize + prof;
            let (len, v) = (self.len[slot] as usize, &mut self.best[slot * START_K..(slot + 1) * START_K]);
            let floor = if len < START_K { f64::NEG_INFINITY } else { v[START_K - 1].s };
            if scores[prof].term_most(p, lp) < floor {
                continue;
            }
            let s = scores[prof].term(p, lp);
            if s < floor {
                continue;
            }
            let new = Best { s, at, h: *hit.get_or_insert_with(|| w.hit(at)) };
            // The walk gives each word once.
            let to = v[..len].partition_point(|x| order(w.idx, word, x, &new) == Ordering::Less);
            if to < START_K {
                let end = (len + 1).min(START_K);
                v.copy_within(to..end - 1, to + 1);
                v[to] = new;
                self.len[slot] = end as u8;
            }
        }
    }

    pub(super) fn done(self) -> StartRows {
        StartRows { n: self.n.into(), places: self.best.iter().map(|b| b.at).collect() }
    }
}

/// The probability of a counted successor for a profile's back-off term `pb`, as `Scores::seen` gives it.
#[inline]
pub(super) fn seen_p(ctx: &PlainCtx<'_>, k: u32, pb: f64) -> f64 {
    ctx.kept(k) + ctx.back * pb
}

#[cfg(test)]
mod tests;
