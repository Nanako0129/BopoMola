//! The row of the prediction list from runs of the reading order (contract pred-index-2 §5): a typed prefix, or finished syllables with a last
//! one that may be open, is one run of the core's entries and one of the layer's. The words the context's row has come from the parts of the
//! row whose words start with a first character some entry of the run has; the others from the bounds, best first, until no bound can reach
//! the last place. The answer is that of the definition, every entry scored and the row sorted, bit for bit.

use super::cuts::Cut;
use super::{compat_in, core_rk, known_order, DigitWordRef, DigitWords, Ent, EntsView, Hit, Index, IndexCore, IndexLayer, LayerSweep, Mode, PrefixTabHead, Query, Row, Span, Syl, Table, TableView, U32StartupView, U32s, Unit};
use crate::lm::row::RowBuf;
use crate::lm::{pow10, Ctx, Lm, PlainCtx, PredExcl, Profile, Scores, Scoring, SideFields};
use crate::digits::{DigitSums, DigitTable};
use crate::english_next::Followers;
use crate::predidx::order::{Bits, Bytes, Found, LoadView, Rec, Sids, Tables, Window, LEN_MOST, UB_BLOCK};
use crate::{LexStartupView, Lexicon, WordBuf};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet};
use std::ops::RangeInclusive;

/// The words of the sentence start kept per prefix: the most any query of the engine asks for.
pub(super) const START_K: usize = crate::engine::PREDICT_SCAN;

/// In a place: it is one of the layer's reading order, not the core's.
pub(super) const IN_LAYER: u32 = 1 << 31;
/// In a place of `over`: the prediction list leaves this reading of the word out (`PredExcl`).
const LEFT_OUT: u32 = 1 << 30;

#[inline]
pub(super) fn bit(b: &[u64], i: u32) -> bool {
    b.get(i as usize / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
}

// ---------- the layer's part ----------

/// What depends on the enabled packs and on the readings the list leaves out, on the heap: the layer's entries in reading order, and the words for
/// which the core's records alone do not answer. Without a layer the first part is empty.
pub(super) struct LayerOrder {
    /// The syllables of the whole lexicon; the numbers are not the core's (`Tables::res`).
    pub(super) sids: Sids,
    /// Reading order -> the layer entry's position; per place the second syllable's number plus one (0: none) and the bounds' codes, on the core's scale.
    pub(super) rx: U32s,
    pub(super) second: Table<u16>,
    ub: Table<[u16; 2]>,
    ub_most: Box<[[u16; 2]]>,
    /// Where the entries of each first syllable start, and their number.
    pub(super) sid_at: Box<[u32]>,
    /// First characters as in the core's tables: the prefixes the layer's entries have, then the syllables.
    prefixes: Vec<Vec<char>>,
    /// Those the core has no entry of, sorted: numbered after the core's (`Index::pid`).
    extra: Vec<Vec<char>>,
    fc_off: Box<[u32]>,
    fc_list: Box<[u16]>,
    /// By model id, the words the layer has an entry of, or replaced a reading of, or the list leaves a reading of out: a bit each, how many come before each
    /// 64, and per such word its live entries, best first: the place (`IN_LAYER`, `LEFT_OUT`) and the score.
    touched: Box<[u64]>,
    rank: Box<[u32]>,
    over_off: Table<u32>,
    over_at: Table<u32>,
    over_lp: Table<f64>,
    sums: Change,
}

/// How the packs change the sums of the units they touch, by unit number (`Index::unit_number`, ascending: the prefixes, then the finished syllables).
#[derive(Default)]
struct Change {
    units: Box<[u32]>,
    delta: Box<[PrefixTabHead]>,
    /// Per unit its classes with the change of Σ emit.
    off: Box<[u32]>,
    class: Box<[u16]>,
    emit: Box<[f64]>,
    /// From the finished syllables' first on (`open` units come before), the part of the change that was taken away: it bounds what the subtraction can
    /// cost (`Ratio`), which only a finished syllable's sum is asked for.
    open: usize,
    gone: Box<[PrefixTabHead]>,
    gone_emit: Box<[f64]>,
}

/// `Change` while it is worked out: every word's part goes straight into the sums of its unit. The words come in one order for all units, so each sum is added
/// up in that order. A list of the parts, sorted by unit, would be several times the size of everything this makes.
struct ChangeSums {
    /// By unit number: its place in `sums` plus one, 0 for a unit no word touched.
    at: Vec<u32>,
    sums: Vec<ChangeOf>,
}

#[derive(Default)]
struct ChangeOf {
    delta: PrefixTabHead,
    gone: PrefixTabHead,
    /// The classes a word brought, ascending: number, the change of Σ emit, the part taken away.
    classes: Vec<(u16, f64, f64)>,
}

impl ChangeSums {
    fn new(units: usize) -> ChangeSums {
        ChangeSums { at: vec![0; units], sums: Vec::new() }
    }

    /// A word joins (`plus`) or leaves the sums of `unit`, with its back-off terms and its class term.
    fn put(&mut self, unit: u32, plus: bool, pb: [f64; 2], class: Option<(usize, f64)>) {
        let at = &mut self.at[unit as usize];
        if *at == 0 {
            self.sums.push(ChangeOf::default());
            *at = self.sums.len() as u32;
        }
        let ChangeOf { delta, gone, classes } = &mut self.sums[*at as usize - 1];
        let mut add = |cw: usize, change: f64, taken: f64| {
            let i = classes.binary_search_by_key(&cw, |c| c.0 as usize).unwrap_or_else(|i| {
                classes.insert(i, (cw as u16, 0.0, 0.0));
                i
            });
            classes[i].1 += change;
            classes[i].2 += taken;
        };
        delta.put(plus, pb, class, &mut |cw, x| add(cw, x, 0.0));
        if !plus {
            gone.put(true, pb, class, &mut |cw, x| add(cw, 0.0, x));
        }
    }

    /// The units from `finished` on are the syllables.
    fn done(mut self, finished: u32) -> Change {
        let units: Vec<u32> = (0..self.at.len() as u32).filter(|&u| self.at[u as usize] != 0).collect();
        let open = units.partition_point(|&u| u < finished);
        // A class whose change came to 0 is left out, but for a syllable some of it was taken from.
        for &u in &units {
            self.sums[self.at[u as usize] as usize - 1].classes.retain(|c| c.1 != 0.0 || u >= finished && c.2 != 0.0);
        }
        let classes = |units: &[u32]| units.iter().map(|&u| self.sums[self.at[u as usize] as usize - 1].classes.len()).sum::<usize>();
        let (n, n_open) = (classes(&units), classes(&units[..open]));
        let (mut delta, mut gone, mut off) = (Vec::with_capacity(units.len()), Vec::with_capacity(units.len() - open), Vec::with_capacity(units.len() + 1));
        let (mut class, mut emit, mut gone_emit) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n - n_open));
        off.push(0);
        for &u in &units {
            let s = std::mem::take(&mut self.sums[self.at[u as usize] as usize - 1]);
            delta.push(s.delta);
            class.extend(s.classes.iter().map(|c| c.0));
            emit.extend(s.classes.iter().map(|c| c.1));
            if u >= finished {
                gone.push(s.gone);
                gone_emit.extend(s.classes.iter().map(|c| c.2));
            }
            off.push(class.len() as u32);
        }
        Change { units: units.into(), delta: delta.into(), off: off.into(), class: class.into(), emit: emit.into(), open, gone: gone.into(), gone_emit: gone_emit.into() }
    }
}

/// The largest bound code of every `UB_BLOCK` entries.
fn block_most(ub: &[[u16; 2]]) -> Box<[[u16; 2]]> {
    ub.chunks(UB_BLOCK).map(|c| c.iter().fold([0; 2], |m: [u16; 2], q| [m[0].max(q[0]), m[1].max(q[1])])).collect()
}

impl Change {
    /// The sections of the sums, their shape and that they are numbers checked: units below `units`, those from `finished` on the syllables, of at
    /// most `words` words each, classes below `classes`.
    fn from_image(s: &crate::packimg::Sections<'_>, finished: u32, units: usize, words: usize, classes: usize) -> Result<Change, crate::packimg::PackImgError> {
        use crate::packimg::{self as f, PackImgError as E};
        let of: Box<[u32]> = s.u32s(f::SUM_UNITS).collect();
        if of.windows(2).any(|w| w[0] >= w[1]) || of.last().is_some_and(|&u| u as usize >= units) {
            return Err(E::SumUnits);
        }
        let open = of.partition_point(|&u| u < finished);
        let (off, cls): (Box<[u32]>, _) = (s.u32s(f::SUM_OFF).collect(), s.bytes(f::SUM_CLS).as_chunks::<16>().0);
        if off.len() != of.len() + 1 || off[0] != 0 || off[of.len()] as usize != cls.len() || off.windows(2).any(|w| w[0] > w[1]) {
            return Err(E::SumOffsets);
        }
        if s.len(f::SUM_DELTA) != of.len() || s.len(f::SUM_GONE) != of.len() - open || s.len(f::SUM_GONE_EMIT) != cls.len() - off[open] as usize {
            return Err(E::SumOffsets);
        }
        // A class is 16 bits with zeros after it.
        let class = |k: u32| crate::le64(&cls[k as usize], 0);
        if (0..cls.len() as u32).any(|k| class(k) >= classes.min(1 << 16) as u64) || off.windows(2).any(|w| (w[0] + 1..w[1]).any(|k| class(k - 1) >= class(k))) {
            return Err(E::SumClass);
        }
        let heads = |i: usize| -> Box<[PrefixTabHead]> { s.bytes(i).as_chunks::<56>().0.iter().map(PrefixTabHead::from_le).collect() };
        let (delta, gone) = (heads(f::SUM_DELTA), heads(f::SUM_GONE));
        let emit: Box<[f64]> = cls.iter().map(|c| f64::from_bits(crate::le64(c, 8))).collect();
        let gone_emit: Box<[f64]> = s.u64s(f::SUM_GONE_EMIT).map(f64::from_bits).collect();
        // A change can take more words away than it brings.
        let magnitude = |h: &PrefixTabHead| h.n.checked_abs().map(|n| PrefixTabHead { n, ..*h });
        if !delta.iter().all(|h| magnitude(h).is_some_and(|h| h.is_sound(words))) || !gone.iter().all(|h| h.is_sound(words)) || !emit.iter().chain(&gone_emit).all(|x| x.is_finite()) {
            return Err(E::SumValue);
        }
        Ok(Change { units: of, delta, class: cls.iter().map(|c| crate::le32(c, 0) as u16).collect(), off, emit, open, gone, gone_emit })
    }

    fn get(&self, unit: usize) -> Option<usize> {
        self.units.binary_search(&(unit as u32)).ok()
    }
    /// The classes of the `i`th unit: number, the change, the part of it taken away (0 for an open unit).
    fn classes(&self, i: usize) -> impl Iterator<Item = (u16, f64, f64)> + '_ {
        let first = self.off[self.open] as usize;
        (self.off[i] as usize..self.off[i + 1] as usize).map(move |k| (self.class[k], self.emit[k], if i < self.open { 0.0 } else { self.gone_emit[k - first] }))
    }
    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.units.len() * 4 + (self.delta.len() + self.gone.len()) * std::mem::size_of::<PrefixTabHead>() + self.off.len() * 4 + self.class.len() * 2 + (self.emit.len() + self.gone_emit.len()) * 8
    }
}

/// The numbers of the units each first syllable is under, for a sweep at load: its prefixes, shortest first, then itself.
pub(super) struct FirstUnits {
    /// The core's syllable numbers -> the whole lexicon's.
    core: Vec<u16>,
    off: Vec<u32>,
    units: Vec<u32>,
}

impl FirstUnits {
    fn of(t: &Tables, sids: &Sids, extra: &[Vec<char>]) -> FirstUnits {
        let finished = (t.res.prefixes.len() + extra.len()) as u32;
        let (mut off, mut units) = (vec![0], Vec::new());
        for s in 0..sids.len() {
            let p = sids.symbols(s);
            // A syllable no entry starts with may have prefixes without a number.
            units.extend((1..=p.len()).filter_map(|j| pid_in(t, extra, &p[..j])));
            units.push(finished + s as u32);
            off.push(units.len() as u32);
        }
        let core = &t.res.sids;
        FirstUnits { core: (0..core.len()).map(|s| sids.find(core.symbols(s), core.tone(s)).expect("the core's syllables are among them") as u16).collect(), off, units }
    }

    /// The units of a syllable of the whole lexicon (`LayerOrder::sids`).
    fn under(&self, sid: u16) -> &[u32] {
        &self.units[self.off[sid as usize] as usize..self.off[sid as usize + 1] as usize]
    }
    /// Those of the core's entry at a place of its reading order.
    fn of_core(&self, t: &Tables, place: u32) -> &[u32] {
        self.under(self.core[t.res.sid_at.partition_point(|&a| a <= place) - 1])
    }
}

/// `Index::pid`.
fn pid_in(t: &Tables, extra: &[Vec<char>], p: &[char]) -> Option<u32> {
    let find = |v: &[Vec<char>]| v.binary_search_by(|k| k.as_slice().cmp(p)).ok();
    find(&t.res.prefixes).or_else(|| Some(t.res.prefixes.len() + find(extra)?)).map(|i| i as u32)
}

/// One live entry of a word in `over`.
#[derive(Clone, Copy)]
struct Over {
    at: u32,
    lp: f64,
}

/// `LayerOrder`'s tables as a load-time sweep reads them.
pub(super) struct OrderSweep<'a> {
    o: &'a LayerOrder,
    rx: U32StartupView<'a>,
    over_off: TableView<'a, u32>,
    over_at: TableView<'a, u32>,
    over_lp: TableView<'a, f64>,
}

impl OrderSweep<'_> {
    /// `LayerOrder::over`.
    fn over(&self, wid: u32) -> Option<impl Iterator<Item = Over> + '_> {
        self.o.over_rank(wid).map(|r| (self.over_off.get(r)..self.over_off.get(r + 1)).map(|i| Over { at: self.over_at.get(i as usize), lp: self.over_lp.get(i as usize) }))
    }
}

/// The layer's readings as the syllable numbers of the whole lexicon.
struct Seqs {
    sids: Vec<u16>,
    at: Vec<u32>,
}

impl Seqs {
    fn new(lv: &LexStartupView<'_>, sids: &Sids, readings: impl Iterator<Item = u32>) -> Seqs {
        let mut s = Seqs { sids: Vec::new(), at: vec![0] };
        for r in readings {
            s.sids.extend(lv.key_of(r as usize).iter().map(|x| sids.of_syllable(x)));
            s.at.push(s.sids.len() as u32);
        }
        s
    }
    #[inline]
    fn of(&self, rd: u32) -> &[u16] {
        &self.sids[self.at[rd as usize] as usize..self.at[rd as usize + 1] as usize]
    }
}

/// Where the entries of each first syllable start in the reading order `order` (each entry's first syllable), and their number.
fn starts_of(firsts: impl DoubleEndedIterator<Item = u16> + ExactSizeIterator, sids: usize) -> Vec<u32> {
    let mut sid_at = vec![firsts.len() as u32; sids + 1];
    for (i, s) in firsts.enumerate().rev() {
        sid_at[s as usize] = i as u32;
    }
    (0..sids).rev().for_each(|s| sid_at[s] = sid_at[s].min(sid_at[s + 1]));
    sid_at
}

/// The first characters of the layer's words by the prefixes and the syllables its entries have: (`prefixes`, `fc_off`, `fc_list`). `entries`: the first
/// syllable and the model's number of each entry's word.
fn first_characters(t: &Tables, sids: &Sids, sid_at: &[u32], entries: impl Iterator<Item = (u16, u32)>) -> (Vec<Vec<char>>, Vec<u32>, Vec<u16>) {
    let mut chars = Bits::new(sids.len(), t.res.char_start.len() - 1);
    for (s, wid) in entries.filter(|e| e.1 != u32::MAX && e.1 >= 2) {
        chars.set(s as usize, t.res.char_start.partition_point(|&s| s <= wid) - 1);
    }
    let prefixes = sids.prefixes(|s| sid_at[s] < sid_at[s + 1]);
    let (mut fc_off, mut fc_list) = (Vec::with_capacity(prefixes.len() + sids.len() + 1), Vec::new());
    fc_off.push(0);
    for g in prefixes.iter().map(|p| sids.starting(p)).chain((0..sids.len()).map(|s| s..s + 1)) {
        fc_list.extend(chars.union(g));
        fc_off.push(fc_list.len() as u32);
    }
    (prefixes, fc_off, fc_list)
}

/// The prefixes the core has no entry of.
fn extra_prefixes(t: &Tables, prefixes: &[Vec<char>]) -> Vec<Vec<char>> {
    prefixes.iter().filter(|p| t.res.prefixes.binary_search(p).is_err()).cloned().collect()
}

/// A bit per word of a list of ascending model ids, and how many come before each 64.
fn marked(vocab: usize, ids: impl Iterator<Item = u32>) -> (Box<[u64]>, Box<[u32]>) {
    let mut touched = vec![0u64; vocab.div_ceil(64)].into_boxed_slice();
    ids.for_each(|w| touched[w as usize / 64] |= 1 << (w % 64));
    let rank = touched.iter().scan(0, |n, w| Some(std::mem::replace(n, *n + w.count_ones()))).collect();
    (touched, rank)
}

/// What the live entries of a word are found in, for the words the core's records do not answer for.
struct LiveOf<'a> {
    t: &'a Tables,
    b: &'a LoadView<'a>,
    cents: EntsView<'a>,
    core_rd: U32StartupView<'a>,
    core_words: u32,
    layer: Option<LayerSweep<'a>>,
    dead: &'a [u64],
    /// The layer's entries' positions -> their places in reading order.
    place: &'a [u32],
    excl: &'a PredExcl,
}

impl LiveOf<'_> {
    /// The words (model id, word), ascending: every one the layer has an entry of, or took one of, or the list leaves a reading of out.
    fn words(&self, lv: &LexStartupView<'_>, sv: &crate::lm::LmStartupView<'_>) -> Vec<(u32, u32)> {
        let ents = self.layer.as_ref().map(|l| l.ents.view());
        let mut words: Vec<(u32, u32)> = words_changed(ents, self.dead, &self.cents).map(|e| (e.wid, e.wix)).collect();
        words.extend(self.excl.words().map(|wix| (sv.word_id(&lv.word_by_wix(wix)).unwrap_or(u32::MAX), wix)));
        words.retain(|w| w.0 != u32::MAX);
        words.sort_unstable();
        words.dedup();
        words
    }

    /// The live entries of the word `wix`, best first: (place, score, `Index::rk`'s sort key).
    fn entries(&self, wix: u32, live: &mut Vec<(u32, f64, u64)>) {
        live.clear();
        let out = |rd: u32| if self.excl.contains(wix, rd) { LEFT_OUT } else { 0 };
        if wix < self.core_words {
            for i in self.t.places(self.b, self.t.word_in(self.b, wix)) {
                let pos = self.t.pos_in(self.b, i);
                if !bit(self.dead, pos) {
                    let e = self.cents.get(pos as usize);
                    live.push((i | out(self.core_rd.get(e.rd as usize)), e.lp, core_rk(e.rd)));
                }
            }
        }
        if let Some(l) = &self.layer {
            for p in l.of_wix(wix) {
                let e = l.ents.view().get(p as usize);
                live.push((self.place[p as usize] | IN_LAYER | out(l.rd_to_lex.get(e.rd as usize)), e.lp, l.rk(e.rd)));
            }
        }
        // The order of the index for entries of one word: of two with one score, the one whose reading sorts first.
        live.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)));
    }
}

/// The layer's entries, and the core's that it took over.
fn words_changed<'a>(ents: Option<EntsView<'a>>, dead: &'a [u64], core: &'a EntsView<'_>) -> impl Iterator<Item = Ent> + 'a {
    let bits = |w: u64| std::iter::successors(Some(w), |b| Some(b & b.wrapping_sub(1))).take_while(|&b| b != 0).map(|b| b.trailing_zeros() as usize);
    ents.into_iter().flat_map(EntsView::iter).chain(dead.iter().enumerate().flat_map(move |(k, &w)| bits(w).map(move |b| core.get(k * 64 + b))))
}

impl LayerOrder {
    pub(super) fn build(core: &IndexCore, layer: Option<&IndexLayer>, lex: &Lexicon, excl: &PredExcl, lm: &Lm) -> LayerOrder {
        let t = &core.order;
        let (lv, sv, b) = (lex.startup_view(), lm.startup_view(), t.load_view());
        let ents_view = core.ents.startup_view();
        let cents = ents_view.view();
        let (ents, syls, rd_to_lex, dead, by_wix): (&[Ent], &[Option<Syl>], &[u32], &[u64], &[(u32, u32)]) = match layer {
            Some(l) => (l.ents.built(), &l.syls, l.rd_to_lex.built(), &l.dead_ents, l.by_wix.built()),
            None => (&[], &[], &[], &[], &[]),
        };
        let sids = Sids::of(core.syls.iter().chain(syls).map(Option::as_ref), u16::MAX as usize - 1).unwrap_or_else(|_| panic!("the packs have too many syllables"));

        // The layer's entries in reading order: as in the core, entries read the same stay in index order.
        let seqs = Seqs::new(&lv, &sids, rd_to_lex.iter().copied());
        let seq = |p: u32| seqs.of(ents[p as usize].rd);
        let mut rx: Box<[u32]> = (0..ents.len() as u32).collect();
        // The first four syllables in one number, 0 for none, settle nearly every comparison.
        let head: Vec<u64> = (0..ents.len() as u32).map(|p| (0..4).fold(0, |k, i| k << 16 | seq(p).get(i).map_or(0, |&s| s as u64 + 1))).collect();
        rx.sort_unstable_by(|&a, &b| head[a as usize].cmp(&head[b as usize]).then_with(|| seq(a).cmp(seq(b))).then(a.cmp(&b)));
        drop(head);
        #[cfg(test)]
        assert!(rx.windows(2).all(|w| (seq(w[0]), w[0]) < (seq(w[1]), w[1])), "the layer's entries by all their syllables");
        let mut place = vec![0u32; rx.len()];
        rx.iter().enumerate().for_each(|(i, &p)| place[p as usize] = i as u32);
        let sid_at = starts_of(rx.iter().map(|&p| seq(p)[0]), sids.len());
        let second = rx.iter().map(|&p| seq(p).get(1).map_or(0, |s| s + 1)).collect();
        let most = sv.class_most();
        let ub: Vec<[u16; 2]> = rx
            .iter()
            .map(|&p| {
                let e = &ents[p as usize];
                let u = sv.unseen_most((e.wid != u32::MAX).then_some(e.wid), e.lp, &most);
                [t.res.scale[0].code(u[0]), t.res.scale[1].code(u[1])]
            })
            .collect();
        let ub_most = block_most(&ub);

        let (prefixes, fc_off, fc_list) = first_characters(t, &sids, &sid_at, ents.iter().enumerate().map(|(p, e)| (seq(p as u32)[0], e.wid)));

        // The words the core's records do not answer for.
        let core_words = core.base.core_word_count() as u32;
        let of = LiveOf { t, b: &b, cents, core_rd: core.rd_to_lex.startup_view(), core_words, layer: layer.map(IndexLayer::sweep), dead, place: &place, excl };
        let words = of.words(&lv, &sv);
        let (touched, rank) = marked(lm.vocab_len(), words.iter().map(|w| w.0));
        let (mut over_off, mut over_at, mut over_lp) = (Vec::with_capacity(words.len() + 1), Vec::new(), Vec::new());
        over_off.push(0);
        let mut live = Vec::new();
        for &(_, wix) in &words {
            of.entries(wix, &mut live);
            over_at.extend(live.iter().map(|x| x.0));
            over_lp.extend(live.iter().map(|x| x.1));
            over_off.push(over_at.len() as u32);
        }
        drop(of);
        // The sums: every word the layer has or took an entry of, with its best entry per unit before and after.
        let extra = extra_prefixes(t, &prefixes);
        let first = FirstUnits::of(t, &sids, &extra);
        let finished = (t.res.prefixes.len() + extra.len()) as u32;
        let mut sums = ChangeSums::new(finished as usize + sids.len());
        let mut of_layer: Vec<u32> = words_changed(Some(EntsView::Native(ents)), dead, &cents).map(|e| e.wix).collect();
        of_layer.sort_unstable();
        of_layer.dedup();
        // Per unit of a word its best score before and after. In which order the units come is all the same: each has its own sums.
        let mut best = Vec::<(u32, [Option<f64>; 2])>::new();
        // Entries come best first, but for the layer's after the core's.
        let better = |v: &mut Vec<(u32, [Option<f64>; 2])>, units: &[u32], when: usize, lp: f64| {
            for &u in units {
                let i = v.iter().position(|x| x.0 == u).unwrap_or_else(|| {
                    v.push((u, [None; 2]));
                    v.len() - 1
                });
                let of = &mut v[i].1[when];
                *of = Some(of.map_or(lp, |x| x.max(lp)));
            }
        };
        #[cfg(test)]
        let joins = change_by_list::joins(&of_layer, &(t, &b, &cents, dead), &(ents, by_wix, core_words), &first, seq, &sv);
        for wix in of_layer {
            best.clear();
            let mut wid = u32::MAX;
            if wix < core_words {
                for i in t.places(&b, t.word_in(&b, wix)) {
                    let pos = t.pos_in(&b, i);
                    let e = cents.get(pos as usize);
                    wid = e.wid;
                    let units = first.of_core(t, i);
                    better(&mut best, units, 0, e.lp);
                    if !bit(dead, pos) {
                        better(&mut best, units, 1, e.lp);
                    }
                }
            }
            for &(_, p) in by_wix[by_wix.partition_point(|x| x.0 < wix)..].iter().take_while(|x| x.0 == wix) {
                wid = ents[p as usize].wid;
                better(&mut best, first.under(seq(p)[0]), 1, ents[p as usize].lp);
            }
            let wid = (wid != u32::MAX).then_some(wid);
            // The same for every unit of the word: its class, and the back-off terms of a score, of which it has few.
            let class = sv.class_emit(wid);
            let mut last = None;
            let mut back = |lp: f64| match last {
                Some((of, pb)) if of == lp.to_bits() => pb,
                _ => last.insert((lp.to_bits(), sv.unigram_back_both(wid, lp))).1,
            };
            for &(u, [old, new]) in &best {
                if old.map(f64::to_bits) != new.map(f64::to_bits) {
                    for (lp, plus) in [old.map(|lp| (lp, false)), new.map(|lp| (lp, true))].into_iter().flatten() {
                        let pb = back(lp);
                        sums.put(u, plus, pb, class);
                    }
                }
            }
        }
        let sums = sums.done(finished);
        #[cfg(test)]
        change_by_list::check(joins, finished, lm.class_slots(), &sums);
        LayerOrder {
            sids,
            rx: U32s::Built(rx.into_vec()),
            second,
            ub: ub.into(),
            ub_most,
            sid_at: sid_at.into(),
            prefixes,
            extra,
            fc_off: fc_off.into(),
            fc_list: fc_list.into(),
            touched,
            rank,
            over_off: over_off.into(),
            over_at: over_at.into(),
            over_lp: over_lp.into(),
            sums,
        }
    }

    /// What `build` makes for the layer `layer`, read from `packs-default.sjpk`: every rule of docs/spec/pack-layer-binary.md §4 on its sections in
    /// reading order. Everything but the values of the bounds and of the sums is worked out here again and compared.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_image(core: &IndexCore, layer: &IndexLayer, lex: &Lexicon, excl: &PredExcl, lm: &Lm, pack: &crate::packimg::PackImage, s: &crate::packimg::Sections<'_>) -> Result<LayerOrder, crate::packimg::PackImgError> {
        use crate::packimg::{self as f, PackImgError as E};
        let t = &core.order;
        let (lv, sv, b) = (lex.startup_view(), lm.startup_view(), t.load_view());
        let ents_view = core.ents.startup_view();
        let sweep = layer.sweep();
        let ents = sweep.ents.view();
        let n = ents.len();
        let sids = Sids::of(core.syls.iter().chain(&layer.syls).map(Option::as_ref), u16::MAX as usize - 1).map_err(|_| E::Limits)?;
        if [f::RX, f::SECOND, f::UB].iter().any(|&i| s.len(i) != n) {
            return Err(E::OrderLen);
        }
        // The reading order: strictly ascending by (syllables, position), as many as there are entries, so every entry once.
        let seqs = Seqs::new(&lv, &sids, (0..layer.rd_to_lex.len()).map(|i| sweep.rd_to_lex.get(i)));
        let mut place = vec![0u32; n];
        let mut firsts = Vec::with_capacity(n);
        let mut last = None::<(&[u16], u32)>;
        for (i, (p, second)) in s.u32s(f::RX).zip(s.u16s(f::SECOND)).enumerate() {
            if p as usize >= n {
                return Err(E::ReadingOrder);
            }
            let seq = seqs.of(ents.get(p as usize).rd);
            if last.is_some_and(|x| x >= (seq, p)) {
                return Err(E::ReadingOrder);
            }
            if second != seq.get(1).map_or(0, |s| s + 1) {
                return Err(E::SecondSyllable);
            }
            last = Some((seq, p));
            place[p as usize] = i as u32;
            firsts.push(seq[0]);
        }
        let sid_at = starts_of(firsts.iter().copied(), sids.len());
        let (prefixes, fc_off, fc_list) = first_characters(t, &sids, &sid_at, ents.iter().map(|e| (seqs.of(e.rd)[0], e.wid)));
        if !s.u32s(f::FC_OFF).eq(fc_off.iter().copied()) || !s.u16s(f::FC_LIST).eq(fc_list.iter().copied()) {
            return Err(E::FirstChars);
        }
        let ub: Vec<[u16; 2]> = s.bytes(f::UB).as_chunks::<4>().0.iter().map(|x| [u16::from_le_bytes([x[0], x[1]]), u16::from_le_bytes([x[2], x[3]])]).collect();

        // The words the core's records do not answer for, each with all its live entries.
        let of = LiveOf { t, b: &b, cents: ents_view.view(), core_rd: core.rd_to_lex.startup_view(), core_words: core.base.core_word_count() as u32, layer: Some(layer.sweep()), dead: &layer.dead_ents, place: &place, excl };
        let words = of.words(&lv, &sv);
        let (mut off, over) = (s.u32s(f::OVER_OFF), s.bytes(f::OVER_ENT).as_chunks::<16>().0);
        if !s.u32s(f::TOUCHED).eq(words.iter().map(|w| w.0)) || off.len() != words.len() + 1 || off.next() != Some(0) {
            return Err(E::Touched);
        }
        let (mut live, mut at) = (Vec::new(), 0usize);
        for (&(_, wix), end) in words.iter().zip(off) {
            of.entries(wix, &mut live);
            let same = |x: &[u8; 16], l: &(u32, f64, u64)| (crate::le32(x, 0), crate::le32(x, 4), crate::le64(x, 8)) == (l.0, 0, l.1.to_bits());
            if end as usize != at + live.len() || end as usize > over.len() || !over[at..end as usize].iter().zip(&live).all(|(x, l)| same(x, l)) {
                return Err(E::Touched);
            }
            at = end as usize;
        }
        if at != over.len() {
            return Err(E::Touched);
        }
        drop(of);
        let (touched, rank) = marked(lm.vocab_len(), words.iter().map(|w| w.0));
        let extra = extra_prefixes(t, &prefixes);
        let finished = t.res.prefixes.len() + extra.len();
        let sums = Change::from_image(s, finished as u32, finished + sids.len(), core.ents.len() + n, lm.class_slots())?;
        let (off, n) = pack.tab(f::RX);
        let (over_at, over_n) = pack.tab(f::OVER_ENT);
        Ok(LayerOrder {
            sids,
            rx: U32s::Mapped { image: pack.image.clone(), off, n },
            // On the heap: an abbreviation looks at it for every entry under its first unit.
            second: s.u16s(f::SECOND).collect(),
            ub_most: block_most(&ub),
            ub: Table::section(pack, f::UB),
            sid_at: sid_at.into(),
            prefixes,
            extra,
            fc_off: fc_off.into(),
            fc_list: fc_list.into(),
            touched,
            rank,
            over_off: Table::section(pack, f::OVER_OFF),
            over_at: Table::Mapped { image: pack.image.clone(), off: over_at, n: over_n, stride: f::ELEM[f::OVER_ENT] },
            over_lp: Table::Mapped { image: pack.image.clone(), off: over_at + 8, n: over_n, stride: f::ELEM[f::OVER_ENT] },
            sums,
        })
    }

    /// The sections of `packs-default.sjpk` `from_image` reads.
    pub(super) fn write_pack_image(&self, out: &mut crate::packimg::Out) {
        use crate::packimg as f;
        out.u32s(f::RX, self.rx.all().iter());
        out.u16s(f::SECOND, self.second.to_vec());
        out.u16s(f::UB, self.ub.to_vec().into_flattened());
        out.u32s(f::FC_OFF, self.fc_off.iter().copied());
        out.u16s(f::FC_LIST, self.fc_list.iter().copied());
        out.u32s(f::TOUCHED, (0..self.touched.len() as u32 * 64).filter(|&w| bit(&self.touched, w)));
        out.u32s(f::OVER_OFF, self.over_off.to_vec());
        for (at, lp) in self.over_at.to_vec().into_iter().zip(self.over_lp.to_vec()) {
            out.u32s(f::OVER_ENT, [at, 0]);
            out.u64s(f::OVER_ENT, [lp.to_bits()]);
        }
        let c = &self.sums;
        out.u32s(f::SUM_UNITS, c.units.iter().copied());
        c.delta.iter().for_each(|h| out.0[f::SUM_DELTA].extend_from_slice(&h.to_le()));
        out.u32s(f::SUM_OFF, c.off.iter().copied());
        for (&cw, x) in c.class.iter().zip(&c.emit) {
            out.u32s(f::SUM_CLS, [cw as u32, 0]);
            out.u64s(f::SUM_CLS, [x.to_bits()]);
        }
        c.gone.iter().for_each(|h| out.0[f::SUM_GONE].extend_from_slice(&h.to_le()));
        out.u64s(f::SUM_GONE_EMIT, c.gone_emit.iter().map(|x| x.to_bits()));
    }

    /// Whether `o` is this field by field (scores and sums bit for bit): the first field that differs.
    pub(super) fn same_as(&self, o: &LayerOrder) -> Result<(), String> {
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let heads = |v: &[PrefixTabHead]| v.iter().map(|h| h.to_le()).collect::<Vec<_>>();
        let (a, c) = (&self.sums, &o.sums);
        let same = [
            ("sids", self.sids == o.sids),
            ("rx", self.rx.all().iter().eq(o.rx.all().iter())),
            ("second", self.second.to_vec() == o.second.to_vec()),
            ("ub", self.ub.to_vec() == o.ub.to_vec()),
            ("ub_most", self.ub_most == o.ub_most),
            ("sid_at", self.sid_at == o.sid_at),
            ("prefixes", self.prefixes == o.prefixes),
            ("extra", self.extra == o.extra),
            ("fc_off", self.fc_off == o.fc_off),
            ("fc_list", self.fc_list == o.fc_list),
            ("touched", self.touched == o.touched),
            ("rank", self.rank == o.rank),
            ("over_off", self.over_off.to_vec() == o.over_off.to_vec()),
            ("over_at", self.over_at.to_vec() == o.over_at.to_vec()),
            ("over_lp", bits(&self.over_lp.to_vec()) == bits(&o.over_lp.to_vec())),
            ("sums units", a.units == c.units && a.open == c.open),
            ("sums delta", heads(&a.delta) == heads(&c.delta)),
            ("sums off", a.off == c.off),
            ("sums class", a.class == c.class),
            ("sums emit", bits(&a.emit) == bits(&c.emit)),
            ("sums gone", heads(&a.gone) == heads(&c.gone)),
            ("sums gone_emit", bits(&a.gone_emit) == bits(&c.gone_emit)),
        ];
        same.iter().find(|x| !x.1).map_or(Ok(()), |x| Err(format!("layer order {}", x.0)))
    }

    /// The first characters under a typed unit.
    fn first_chars(&self, u: &Unit) -> &[u16] {
        let g = if u.done { self.sids.find(&u.chars, u.tone).map(|s| self.prefixes.len() + s) } else { self.prefixes.binary_search_by(|p| p.as_slice().cmp(&u.chars)).ok() };
        g.map_or(&[], |g| self.group_chars(g))
    }
    /// Those of a group: a prefix, or a syllable after them.
    fn group_chars(&self, g: usize) -> &[u16] {
        &self.fc_list[self.fc_off[g] as usize..self.fc_off[g + 1] as usize]
    }

    /// The live entries of the word `wid`, best first; `None` when the core's record answers for it.
    #[inline]
    fn over(&self, wid: u32) -> Option<impl Iterator<Item = Over> + '_> {
        self.over_rank(wid).map(|r| (self.over_off.get(r)..self.over_off.get(r + 1)).map(|i| Over { at: self.over_at.get(i as usize), lp: self.over_lp.get(i as usize) }))
    }
    /// Which of the words in `over` the word `wid` is.
    #[inline]
    fn over_rank(&self, wid: u32) -> Option<usize> {
        let (k, b) = (wid as usize / 64, wid % 64);
        let w = self.touched[k];
        (w >> b & 1 == 1).then(|| self.rank[k] as usize + (w & ((1 << b) - 1)).count_ones() as usize)
    }
    fn sweep(&self) -> OrderSweep<'_> {
        OrderSweep { o: self, rx: self.rx.startup_view(), over_off: self.over_off.startup_view(), over_at: self.over_at.startup_view(), over_lp: self.over_lp.startup_view() }
    }

    /// The bytes of each table on the heap (`core_size`); one in `packs-default.sjpk` is none.
    #[cfg(test)]
    pub(super) fn field_bytes(&self) -> Vec<(&'static str, usize)> {
        let of = std::mem::size_of_val::<[u32]>;
        vec![
            ("layer order", self.rx.heap() + of(&self.sid_at) + self.second.heap()),
            ("layer bounds", self.ub.heap() + self.ub_most.len() * 4),
            ("layer first characters", of(&self.fc_off) + self.fc_list.len() * 2 + self.prefixes.iter().map(|p| 24 + p.capacity() * 4).sum::<usize>()),
            ("layer sums", self.sums.bytes()),
            ("touched words", self.touched.len() * 8 + of(&self.rank) + self.over_off.heap() + self.over_at.heap() + self.over_lp.heap()),
        ]
    }
}

#[cfg(test)]
mod change_by_list;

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
    /// The runs `units` take; `None` when they take no entry.
    fn runs(&self, units: &[Unit]) -> Option<Runs> {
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
                    return o.second.get(i as usize);
                }
                let e = l.ents.get(o.rx.get(i as usize) as usize);
                self.lex.reading_syl_ids(l.rd_to_lex.get(e.rd as usize) as usize).iter().nth(k).map_or(0, |s| o.sids.of_syllable(s) + 1)
            })
        });
        (core.0 < core.1 || layer.0 < layer.1).then_some(Runs { core, layer })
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
            Some(l) if at & IN_LAYER != 0 => Hit(l.ents.get(self.order.rx.get((at & !IN_LAYER) as usize) as usize), true),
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

impl Index {
    /// The order of a tier: (-score, word length, reading, word). `word` reads an entry's word.
    pub(super) fn tier_order<'w>(&self, word: &impl Fn(Hit) -> WordBuf<'w>, a: (f64, Hit), b: (f64, Hit)) -> Ordering {
        b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal).then_with(|| {
            let (x, y) = (a.1, b.1);
            // The numbers of the words are in byte order inside the core's part only.
            let by_word = || if !x.1 && !y.1 { x.0.wix.cmp(&y.0.wix) } else { word(x).cmp(&word(y)) };
            x.0.wlen.cmp(&y.0.wlen).then_with(|| self.rk(x).cmp(&self.rk(y))).then_with(by_word)
        })
    }
}

fn order<'w>(idx: &Index, word: &impl Fn(Hit) -> WordBuf<'w>, a: &Best, b: &Best) -> Ordering {
    idx.tier_order(word, (a.s, a.h), (b.s, b.h))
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
pub(crate) struct RunScratch {
    row: RowBuf,
    rec: Window,
    ub: Window,
    s2: Window,
    ids: Vec<(u32, u32)>,
    queue: BinaryHeap<(u16, u32)>,
    /// The lexicon's numbers of the words of a first tier that is not the context's row.
    words: HashSet<u32>,
}

/// In an item of the queue: a block of entries, by its number, not one entry.
const BLOCK: u32 = 1 << 30;

/// The profile slot whose bounds are bounds of `cfg`'s scores.
fn slot(cfg: Scoring) -> Option<usize> {
    let p = cfg.profile?;
    (cfg.lam.to_bits() == p.lambda().to_bits()).then_some(usize::from(p == Profile::Formal))
}

/// Past this many words asked for, a row is made from every entry (`by_entry`): keeping the best few in order pays for few.
const RUN_K: usize = 1024;

impl Query<'_> {
    /// Whether it asks for the best few of a run.
    fn is_run(&self) -> bool {
        (1..=RUN_K).contains(&self.limit) && Span::of(self.units, self.mode) == Span::Run
    }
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
        let prof = slot(cfg).filter(|_| q.is_run())?;
        let cx = lm.context_of(v);
        let scores = lm.scores(cfg, cx);
        if scores.ctx.back.is_nan() || scores.ctx.back <= 0.0 {
            return None;
        }
        let Some(runs) = self.runs(q.units) else { return Some(Vec::new()) };
        let seen = self.start_row(lm, cfg, cx, prof, q, q.limit).unwrap_or_else(|| self.seen_row(&scores, q, &runs, q.limit, &[], sc));
        let mut out: Row = seen.top.iter().map(|b| (b.h, b.s, 0)).collect();
        if seen.n < q.limit {
            out.extend(self.unseen_words(&scores, prof, q, &runs, q.limit - seen.n, |e| e.wid != u32::MAX && seen.ids.contains(&e.wid), sc).into_iter().map(|b| (b.h, b.s, 1)));
        }
        Some(out)
    }

    /// The best `k` words in the runs that the context's row does not have: `skip` names those it has.
    #[allow(clippy::too_many_arguments)]
    fn unseen_words(&self, scores: &Scores<'_>, prof: usize, q: &Query<'_>, runs: &Runs, k: usize, skip: impl Fn(&Ent) -> bool, sc: &mut RunScratch) -> Vec<Best> {
        // The bounds leave out what the context's weight adds to every score alike.
        let shift = scores.term(scores.ctx.back, 0.0);
        self.other_words(prof, q, runs, k, shift, |e, side| scores.term(scores.unseen(side, pow10(e.lp)), e.lp), skip, sc)
    }

    /// Whether the prediction list leaves this reading of the word out.
    pub(super) fn left_out(&self, h: Hit) -> bool {
        self.excl.has_word(h.0.wix) && self.excl.contains(h.0.wix, self.lex_reading(h) as u32)
    }

    /// The side fields of an entry's word; `None` for a word the model lacks.
    #[inline]
    fn side_of(&self, e: &Ent) -> Option<SideFields> {
        let t = &self.core.order;
        (e.wid != u32::MAX).then(|| t.rec_in(t.bytes(), e.wid).side)
    }

    /// The best `k` words of the first tier at the sentence start, from the table made at load: for one open unit, no length limit, at most `START_K`.
    fn start_row(&self, lm: &Lm, cfg: Scoring, cx: Ctx, prof: usize, q: &Query<'_>, k: usize) -> Option<Seen> {
        let [u] = q.units else { return None };
        if u.done || q.max_chars.is_some() || k > START_K {
            return None;
        }
        let (n, places) = self.starts.get()?.row(cx, self.pid(&u.chars)?, prof)?;
        #[cfg(test)]
        START_ROWS.with(|c| c.set(c.get() + 1));
        let hits = places.iter().map(|&at| (at, self.hit_at(at)));
        let top: Vec<Best> = hits.map(|(at, h)| Best { s: lm.word_by_id(cfg, cx, Some(h.0.wid), h.0.lp), at, h }).take(k).collect();
        let ids = top.iter().map(|b| b.h.0.wid).collect();
        Some(Seen { top, n, ids })
    }

    /// The first tier: the best `k` words of the context's row with an entry in the runs; `skip` are model ids that are not to count, ascending.
    fn seen_row(&self, scores: &Scores<'_>, q: &Query<'_>, runs: &Runs, k: usize, skip: &[u32], sc: &mut RunScratch) -> Seen {
        let t = &self.core.order;
        let word = |h: Hit| self.hword(h);
        let (mut top, mut n, mut ids) = (Top::new(k), 0, Vec::new());
        if scores.ctx.degree() == 0 {
            return Seen { top: top.v, n, ids };
        }
        self.id_runs(&q.units[0], &mut sc.ids);
        sc.rec.reset();
        let window = &mut sc.rec;
        scores.ctx.walk(&sc.ids, &mut sc.row, |wid, count| {
            if !skip.is_empty() && skip.binary_search(&wid).is_ok() {
                return;
            }
            let r = t.rec(window, wid);
            let (at, lp, p10) = if let Some(mut live) = self.order.over(wid) {
                match live.find(|e| e.at & LEFT_OUT == 0 && runs.has(e.at)) {
                    Some(e) => (e.at, e.lp, pow10(e.lp)),
                    None => return,
                }
            } else {
                let found = match r.at.find() {
                    Found::None => None,
                    Found::One(place) => Some((place, r.lp)).filter(|x| runs.has(x.0)),
                    Found::Several(l) => t.several(t.bytes(), l).find(|x| runs.has(x.0)),
                };
                let Some((place, lp)) = found else { return };
                (place, lp, pow10(lp))
            };
            // A word over the length limit is in no tier. The record has the length but for the longest words and those only the packs have.
            if q.max_chars.is_some_and(|most| r.at.length().unwrap_or_else(|| self.hit_at(at).0.wlen as usize) > most) {
                return;
            }
            n += 1;
            if ids.len() < k {
                ids.push(wid);
            }
            let (p, floor) = (scores.seen(count, &r.side, p10), top.floor());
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

    /// The best `k` words in the runs but those `skip` names, for scores that are at most the bound plus `shift`: `score` is asked with an entry
    /// and its side fields (`None`: a word the model lacks).
    #[allow(clippy::too_many_arguments)]
    fn other_words(&self, prof: usize, q: &Query<'_>, runs: &Runs, k: usize, shift: f64, score: impl Fn(&Ent, Option<&SideFields>) -> f64, skip: impl Fn(&Ent) -> bool, sc: &mut RunScratch) -> Vec<Best> {
        let (t, o) = (&self.core.order, &self.order);
        let word = |h: Hit| self.hword(h);
        let mut top = Top::new(k);
        let reach = |code: u16| shift + t.res.scale[prof].value(code);
        sc.ub.reset();
        sc.s2.reset();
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
                    // Too long by what is beside the place: the entry need not be read. (The longest words are only known to be long.)
                    if q.max_chars.is_some_and(|most| part == 0 && t.length_and_second(&mut sc.s2, j).0 > most.min(LEN_MOST as usize)) {
                        continue;
                    }
                    let code = if part != 0 { o.ub.get(j as usize)[prof] } else { t.bound(&mut sc.ub, j, prof) };
                    if reach(code) >= top.floor() {
                        sc.queue.push((code, part | j));
                    }
                }
                continue;
            }
            let h = match &self.layer {
                Some(l) if part != 0 => Hit(l.ents.get(o.rx.get(i as usize) as usize), true),
                l => {
                    let pos = t.pos_in(t.bytes(), i);
                    if l.as_ref().is_some_and(|l| bit(&l.dead_ents, pos)) {
                        continue;
                    }
                    Hit(self.core.ents.get(pos as usize), false)
                }
            };
            let e = &h.0;
            if q.max_chars.is_some_and(|most| e.wlen as usize > most) || skip(e) || self.left_out(h) {
                continue;
            }
            let s = score(e, self.side_of(e).as_ref());
            if s >= top.floor() {
                top.push(self, &word, Best { s, at: part | i, h });
            }
        }
        top.v
    }
}

// ---------- by word: what follows a word ----------

/// A live entry by where it is, with what ranks it: read the entry itself (`Index::hit_of`) for the few that are shown.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spot {
    at: u32,
    pub(crate) lp: f64,
    /// The word's length in characters.
    pub(crate) len: usize,
}

impl Index {
    pub(crate) fn hit_of(&self, s: &Spot) -> Hit {
        self.hit_at(s.at)
    }

    /// The best live entry of the word with the record `r` at a place `takes` accepts, one of the core before one of the layer with the same score; whether
    /// the list leaves its reading out does not matter here. `None` also for a word of another length than `len`.
    fn best_spot(&self, wid: u32, r: &Rec, len: &RangeInclusive<usize>, takes: impl Fn(u32) -> bool) -> Option<Spot> {
        let t = &self.core.order;
        let (at, lp) = if let Some(live) = self.order.over(wid) {
            let mut best = None::<(u32, f64)>;
            for e in live.map(|e| (e.at & !LEFT_OUT, e.lp)).filter(|e| takes(e.0)) {
                match best {
                    None => best = Some(e),
                    Some(b) if b.1.to_bits() != e.1.to_bits() => break,
                    Some(b) if b.0 & IN_LAYER != 0 && e.0 & IN_LAYER == 0 => best = Some(e),
                    Some(_) => {}
                }
            }
            best?
        } else {
            match r.at.find() {
                Found::None => None,
                Found::One(place) => Some((place, r.lp)).filter(|x| takes(x.0)),
                Found::Several(l) => t.several(t.bytes(), l).find(|x| takes(x.0)),
            }?
        };
        // The record has the length but for the longest words, and a word only the packs have has no record of one.
        let n = r.at.length().unwrap_or_else(|| self.hit_at(at).0.wlen as usize);
        len.contains(&n).then_some(Spot { at, lp, len: n })
    }

    /// The best live entry of the word with model id `wid`, with what else the scores read of the word.
    pub(super) fn best_entry(&self, wid: u32, sc: &mut RunScratch) -> Option<(Hit, SideFields)> {
        let r = self.core.order.rec(&mut sc.rec, wid);
        Some((self.hit_of(&self.best_spot(wid, &r, &(0..=usize::MAX), |_| true)?), r.side))
    }

    /// The best live entry, of a length in `len`, of the context's successor `wid` with the count `k` (not 0), and its score (`PlainCtx::word_kept`).
    pub(crate) fn continuation(&self, scores: &Scores<'_>, wid: u32, k: u32, len: &RangeInclusive<usize>, sc: &mut RunScratch) -> Option<(f64, Spot)> {
        let r = self.core.order.rec(&mut sc.rec, wid);
        self.scored_spot(scores, wid, k, &r, len, |_| true)
    }

    fn scored_spot(&self, scores: &Scores<'_>, wid: u32, k: u32, r: &Rec, len: &RangeInclusive<usize>, takes: impl Fn(u32) -> bool) -> Option<(f64, Spot)> {
        let s = self.best_spot(wid, r, len, takes)?;
        Some((scores.term(scores.seen(k, &r.side, pow10(s.lp)), s.lp), s))
    }

    /// The Double Pinyin walk under a first syllable: `f(model id, score, entry)`, by ascending id, for every successor of the context with a count that has
    /// live entries, of a length in `len`, whose first syllable's body (`syl_body`, by the lexicon's syllable id) is one of `bodies` (sorted): the best of them.
    pub(crate) fn seen_under(&self, scores: &Scores<'_>, bodies: &[u32], len: RangeInclusive<usize>, syl_body: impl Fn(usize) -> Option<u32>, sc: &mut RunScratch, mut f: impl FnMut(u32, f64, Spot)) {
        let (t, o) = (&self.core.order, &self.order);
        if scores.ctx.degree() == 0 {
            return;
        }
        // The places the syllables take, and the first characters of their words.
        let (mut places, mut chars) = (Vec::<(u32, u32)>::new(), vec![0u64; t.res.char_start.len().div_ceil(64)]);
        let mut take = |sids: &Sids, sid_at: &[u32], s: usize, part: u32, first: &[u16]| {
            let sid = sids.of_syllable(s as u32) as usize;
            if sid_at[sid] < sid_at[sid + 1] {
                places.push((sid_at[sid] | part, sid_at[sid + 1] | part));
                first.iter().for_each(|&c| chars[c as usize / 64] |= 1 << (c % 64));
            }
        };
        let core = self.core.syls.len();
        for s in 0..self.lex.syl_names().len() {
            if self.syl(s as u32).is_none() || !syl_body(s).is_some_and(|b| bodies.binary_search(&b).is_ok()) {
                continue;
            }
            if s < core {
                take(&t.res.sids, &t.res.sid_at, s, 0, t.group_chars(t.res.prefixes.len() + t.res.sids.of_syllable(s as u32) as usize));
            }
            take(&o.sids, &o.sid_at, s, IN_LAYER, o.group_chars(o.prefixes.len() + o.sids.of_syllable(s as u32) as usize));
        }
        sc.ids.clear();
        for c in (0..t.res.char_start.len() - 1).filter(|&c| bit(&chars, c as u32)) {
            let (s, e) = (t.res.char_start[c], t.res.char_start[c + 1]);
            match sc.ids.last_mut() {
                Some(l) if l.1 == s => l.1 = e,
                _ => sc.ids.push((s, e)),
            }
        }
        sc.rec.reset();
        let window = &mut sc.rec;
        let takes = |at: u32| places.iter().any(|p| p.0 <= at && at < p.1);
        scores.ctx.walk(&sc.ids, &mut sc.row, |wid, k| {
            if k != 0 {
                let r = t.rec(window, wid);
                if let Some((s, spot)) = self.scored_spot(scores, wid, k, &r, &len, takes) {
                    f(wid, s, spot);
                }
            }
        });
    }
}

// ---------- the digit row's sums ----------

/// The sums over the words of one typed unit, the packs' change added: what `lp_z` needs of the words the context has not seen.
pub(crate) struct UnitSums {
    pub(crate) all: f64,
    pub(crate) nocls: f64,
    pub(crate) cls: f64,
    /// (class, Σ emit, the part of it that was taken away), ascending.
    pub(crate) classes: Vec<(u16, f64, f64)>,
    /// `all`, `nocls` and `cls` of the words taken away; zeros for an open unit, whose sums are what they always were.
    pub(crate) gone: [f64; 3],
}

/// How much larger the numbers were that a sum was made from than the sum: everything added or taken away, by size, over the result. Rounding costs at most
/// the size of what went in, so a small ratio bounds the error of the logarithm (contract pred-index-2 §6.2).
pub(crate) struct Ratio;

impl Ratio {
    /// Past this a finished syllable's words are added one by one.
    pub(crate) const MOST: f64 = 100.0;

    /// Whether `total`, made by taking `away` off and nothing else, is good.
    pub(crate) fn holds(total: f64, away: f64) -> bool {
        // Not `>`: a total that is no number, or not above 0, does not hold either.
        total > 0.0 && (total + 2.0 * away) / total <= Ratio::MOST
    }
}

impl Index {
    /// The sums of the unit for the profile slot `prof`; `None`: no word is under it. `classes`: whether the context has a class.
    pub(crate) fn unit_sums(&self, u: &Unit, prof: usize, classes: bool) -> Option<UnitSums> {
        let (t, o) = (&self.core.order, &self.order);
        let g = t.group(u);
        let core = g.map(|g| t.head(g));
        let change = o.sums.get(self.unit_number(u)?);
        let delta = change.map(|i| o.sums.delta[i]);
        if core.map_or(0, |h| h.n) + delta.map_or(0, |h| h.n) <= 0 {
            return None;
        }
        let sum = |f: fn(&PrefixTabHead) -> &[f64; 2]| match (&core, &delta) {
            (Some(a), Some(b)) => f(a)[prof] + f(b)[prof],
            (Some(a), None) | (None, Some(a)) => f(a)[prof],
            (None, None) => 0.0,
        };
        let mut out = UnitSums { all: sum(|h| &h.all), nocls: sum(|h| &h.nocls), cls: sum(|h| &h.cls), classes: Vec::new(), gone: [0.0; 3] };
        if let Some(x) = change.filter(|_| u.done).map(|i| o.sums.gone[i - o.sums.open]) {
            out.gone = [x.all[prof], x.nocls[prof], x.cls[prof]];
        }
        if classes {
            let of_core = g.map_or(Vec::new(), |g| t.classes(g));
            let of_layer: Vec<(u16, f64, f64)> = change.map_or(Vec::new(), |i| o.sums.classes(i).collect());
            let (mut a, mut b) = (of_core.iter().peekable(), of_layer.iter().peekable());
            while let Some(cw) = [a.peek().map(|x| x.0), b.peek().map(|x| x.0)].into_iter().flatten().min() {
                let (x, y) = (a.next_if(|x| x.0 == cw), b.next_if(|x| x.0 == cw));
                let gone = y.map_or(0.0, |y| y.2);
                match (x, y) {
                    (Some(x), Some(y)) => out.classes.push((cw, x.1 + y.1, gone)),
                    (Some(x), None) => out.classes.push((cw, x.1, gone)),
                    (None, Some(y)) => out.classes.push((cw, y.1, gone)),
                    (None, None) => unreachable!("one of them has the class"),
                }
            }
        }
        Some(out)
    }

    /// `f(count, back-off term, the term with the class mixed in)`, by ascending model id, for every word of the context's row with a count and a live
    /// entry under the unit, taken with its best one: the words `lp_z` adds up one by one. A reading the prediction list leaves out counts here.
    pub(crate) fn seen_under_unit(&self, scores: &Scores<'_>, u: &Unit, sc: &mut RunScratch, mut f: impl FnMut(u32, f64, f64)) {
        let t = &self.core.order;
        if scores.ctx.degree() == 0 {
            return;
        }
        let Some(runs) = self.runs(std::slice::from_ref(u)) else { return };
        self.id_runs(u, &mut sc.ids);
        sc.rec.reset();
        let window = &mut sc.rec;
        scores.ctx.walk(&sc.ids, &mut sc.row, |wid, k| {
            if k == 0 {
                return;
            }
            let r = t.rec(window, wid);
            let p10 = if let Some(mut live) = self.order.over(wid) {
                live.find(|e| runs.has(e.at & !LEFT_OUT)).map(|e| pow10(e.lp))
            } else {
                let lp = match r.at.find() {
                    Found::None => None,
                    Found::One(place) => runs.has(place).then_some(r.lp),
                    Found::Several(l) => t.several(t.bytes(), l).find(|x| runs.has(x.0)).map(|x| x.1),
                };
                lp.map(pow10)
            };
            if let Some(p10) = p10 {
                let (pb, mixed) = scores.back_off(&r.side, p10);
                f(k, pb, mixed);
            }
        });
    }

    /// The live entries `units` take, in index order; `cuts`: those already looked for (`ScanScratch::plan`).
    pub(super) fn entries(&self, units: &[Unit], mode: Mode, cuts: &[Cut]) -> Vec<Hit> {
        let mut at = match Span::of(units, mode) {
            Span::Nothing => return Vec::new(),
            Span::Run => self.positions(units),
            Span::Each => match cuts.iter().find(|c| c.is(units, mode)) {
                Some(c) => c.positions.clone(),
                None => self.cuts(vec![(units, mode)]).remove(0).positions,
            },
        };
        at.sort_unstable();
        let (core, layer) = at.split_at(at.partition_point(|p| p & IN_LAYER == 0));
        let of_layer = |p: &u32| self.layer.as_ref().expect("its entry").ents.get((p & !IN_LAYER) as usize);
        self.in_order(core.iter().map(|&p| self.core.ents.get(p as usize)), layer.iter().map(of_layer)).collect()
    }

    /// The positions of the live entries of a run, the layer's marked `IN_LAYER`.
    fn positions(&self, units: &[Unit]) -> Vec<u32> {
        let Some(runs) = self.runs(units) else { return Vec::new() };
        let (t, l) = (&self.core.order, self.layer.as_ref());
        let core = (runs.core.0..runs.core.1).map(|i| t.pos_in(t.bytes(), i)).filter(|&p| !l.is_some_and(|l| bit(&l.dead_ents, p)));
        core.chain((runs.layer.0..runs.layer.1).map(|i| self.order.rx.get(i as usize) | IN_LAYER)).collect()
    }

    /// Zero-allocation lookup of the model id (`wid`) of the first single-character live entry compatible with a
    /// single-unit run (`units.len() == 1`), matching `compat_words(self, units).into_iter().find(|w| w.0.chars().count() == 1).and_then(|w| w.2)`.
    pub(crate) fn first_single_word_id(&self, units: &[Unit]) -> Option<u32> {
        let runs = self.runs(units)?;
        let (t, bytes, l) = (&self.core.order, self.core.order.bytes(), self.layer.as_ref());
        let mut best_core_p: Option<u32> = None;
        for i in runs.core.0..runs.core.1 {
            let p = t.pos_in(bytes, i);
            if l.is_some_and(|l| bit(&l.dead_ents, p)) {
                continue;
            }
            if best_core_p.is_none_or(|b| p < b) && self.core.ents.get(p as usize).wlen == 1 {
                best_core_p = Some(p);
            }
        }
        let mut best_layer_p: Option<u32> = None;
        if let Some(layer) = l {
            for i in runs.layer.0..runs.layer.1 {
                let p = self.order.rx.get(i as usize);
                if best_layer_p.is_none_or(|b| p < b) && layer.ents.get(p as usize).wlen == 1 {
                    best_layer_p = Some(p);
                }
            }
        }
        let core_hit = best_core_p.map(|p| Hit(self.core.ents.get(p as usize), false));
        let layer_hit = best_layer_p.map(|p| Hit(l.expect("layer").ents.get(p as usize), true));
        let best = match (core_hit, layer_hit) {
            (Some(a), Some(b)) => {
                let word = |h: Hit| self.hword(h);
                if self.tier_order(&word, (a.0.lp, a), (b.0.lp, b)) != std::cmp::Ordering::Greater { a } else { b }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        self.hwid(best)
    }

    /// Probe (contract slowkey-0 §1.1): how many live entries the first unit, taken as a prefix, has.
    #[cfg(feature = "pred-probe")]
    pub(crate) fn probe_first_bucket_len(&self, units: &[Unit]) -> usize {
        let Some(u) = units.first().filter(|u| !u.chars.is_empty()) else { return 0 };
        self.positions(&[Unit { chars: u.chars.clone(), done: false, tone: None }]).len()
    }

    /// How many prefixes have a number, and that of one: the core's in order, then those only the packs have.
    pub(crate) fn n_pids(&self) -> usize {
        self.core.order.res.prefixes.len() + self.order.extra.len()
    }
    pub(crate) fn pid(&self, p: &[char]) -> Option<u32> {
        pid_in(&self.core.order, &self.order.extra, p)
    }
    /// How many units have a number, and that of one: a prefix's (`pid`), and after them a finished syllable's.
    pub(crate) fn n_units(&self) -> usize {
        self.n_pids() + self.order.sids.len()
    }
    pub(crate) fn unit_number(&self, u: &Unit) -> Option<usize> {
        if u.done { self.order.sids.find(&u.chars, u.tone).map(|s| self.n_pids() + s) } else { self.pid(&u.chars).map(|p| p as usize) }
    }

    /// For a sweep at load over many words: `WordUnits::of`.
    pub(crate) fn word_units(&self) -> WordUnits<'_> {
        WordUnits { idx: self, b: self.core.order.load_view(), lv: self.lex.startup_view(), layer: self.layer.as_ref().map(IndexLayer::sweep), first: self.first_units() }
    }
    fn first_units(&self) -> FirstUnits {
        FirstUnits::of(&self.core.order, &self.order.sids, &self.order.extra)
    }

    /// Whether a word (`wix`) has a live entry the unit takes.
    pub(crate) fn takes(&self, u: &Unit) -> impl Fn(u32) -> bool + '_ {
        let (runs, unit) = (self.runs(std::slice::from_ref(u)), u.clone());
        let t = &self.core.order;
        move |wix| {
            let Some(runs) = runs else { return false };
            let core = wix < self.core.base.core_word_count() as u32
                && t.places(t.bytes(), t.word_in(t.bytes(), wix)).any(|i| runs.has(i) && !self.layer.as_ref().is_some_and(|l| bit(&l.dead_ents, t.pos_in(t.bytes(), i))));
            core || self.layer.as_ref().is_some_and(|l| l.of_wix(wix).any(|p| compat_in(std::slice::from_ref(&unit), Mode::P, &self.hsyl_ids(Hit(l.ents.get(p as usize), true)), |s| self.syl(s))))
        }
    }

    /// The live core entries of a word, by position; in reading order.
    pub(super) fn core_of_wix(&self, wix: u32) -> impl Iterator<Item = u32> + '_ {
        let t = &self.core.order;
        let word = (wix < self.core.base.core_word_count() as u32).then(|| t.word_in(t.bytes(), wix));
        word.into_iter().flat_map(|w| t.places(t.bytes(), w)).map(|i| t.pos_in(t.bytes(), i)).filter(|&p| !self.layer.as_ref().is_some_and(|l| bit(&l.dead_ents, p)))
    }
}

/// The units a word counts under, read through the views of a load.
pub(crate) struct WordUnits<'a> {
    idx: &'a Index,
    b: LoadView<'a>,
    lv: LexStartupView<'a>,
    layer: Option<LayerSweep<'a>>,
    first: FirstUnits,
}

impl WordUnits<'_> {
    /// The numbers (`Index::unit_number`) of the units that take a live entry of the word `wix`, each once.
    pub(crate) fn of(&self, wix: u32, out: &mut Vec<u32>) {
        out.clear();
        let (idx, t) = (self.idx, &self.idx.core.order);
        let mut push = |units: &[u32]| {
            for &u in units {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        };
        if wix < idx.core.base.core_word_count() as u32 {
            for i in t.places(&self.b, t.word_in(&self.b, wix)) {
                if !idx.layer.as_ref().is_some_and(|l| bit(&l.dead_ents, t.pos_in(&self.b, i))) {
                    push(self.first.of_core(t, i));
                }
            }
        }
        if let Some(l) = &self.layer {
            for p in l.of_wix(wix) {
                let s = self.lv.reading_syl_ids(l.rd_to_lex.get(l.ents.view().get(p as usize).rd as usize) as usize).first().expect("a reading has a syllable");
                push(self.first.under(idx.order.sids.of_syllable(s)));
            }
        }
    }
}

// ---------- after digits, after an English word ----------

/// What the row after digits reads of the count table over an index: which `W` words come first whatever word stands before the digits, and where the
/// entries of the words the table names are in reading order. Made with `DigitSums`, whose word numbers it goes by.
pub(crate) struct AfterDigits {
    /// The `W` rows the lexicon has a word for, by falling probability after digits alone, for each profile slot.
    ranked: [Box<[u32]>; 2],
    /// The first `START_K` words of the bare row at the sentence start: a `W` row, or with `P_ROW` set a `P` row.
    start: [Box<[u32]>; 2],
    /// (place, row) of every live entry the list shows of the `W` words, and of the `P` words of the sentence start, by place.
    w_at: Box<[(u32, u32)]>,
    start_at: Box<[(u32, u32)]>,
    /// What the score of each entry of `w_at` is made of. A key looks at all of them under a prefix, and shows a few.
    w_parts: Box<[WParts]>,
}

/// An entry's word and score, and the back-off probability `Blend::pb` gives it in either profile slot.
struct WParts {
    lp: f64,
    pb: [f64; 2],
    wix: u32,
    wlen: u32,
}

const P_ROW: u32 = 1 << 31;

impl AfterDigits {
    pub(crate) fn build(idx: &Index, lm: &Lm, table: &DigitTable, sums: &DigitSums, words: &DigitWords) -> AfterDigits {
        let (lv, b, ents) = (idx.lex.startup_view(), idx.core.order.load_view(), idx.core.ents.startup_view());
        let ents = ents.view();
        let sv = lm.startup_view();
        // The layer's places by position, and its entries by word.
        let o = &idx.order;
        let (layer, order) = (idx.layer.as_ref().map(IndexLayer::sweep), o.sweep());
        let dead: &[u64] = idx.layer.as_ref().map_or(&[], |l| &l.dead_ents);
        let of_layer = |i: u32| layer.as_ref().expect("its entry").ents.view().get(order.rx.get(i as usize) as usize);
        let mut by_wix: Vec<(u32, u32)> = (0..o.rx.len() as u32).map(|i| (of_layer(i).wix, i)).collect();
        by_wix.sort_unstable();
        let (t, core_words) = (&idx.core.order, idx.core.base.core_word_count() as u32);
        let rd = idx.core.rd_to_lex.startup_view();
        let places = |wix: u32, row: u32, out: &mut Vec<(u32, u32)>| {
            if wix < core_words {
                for i in t.places(&b, t.word_in(&b, wix)) {
                    let pos = t.pos_in(&b, i);
                    if !bit(dead, pos) && !(idx.excl.has_word(wix) && idx.excl.contains(wix, rd.get(ents.get(pos as usize).rd as usize))) {
                        out.push((i, row));
                    }
                }
            }
            for &(_, i) in by_wix[by_wix.partition_point(|x| x.0 < wix)..].iter().take_while(|x| x.0 == wix) {
                if !idx.excl.contains(wix, layer.as_ref().expect("its entry").rd_to_lex.get(of_layer(i).rd as usize)) {
                    out.push((i | IN_LAYER, row));
                }
            }
        };
        let sorted = |rows: &mut dyn Iterator<Item = (Option<u32>, usize)>| -> Box<[(u32, u32)]> {
            let mut v = Vec::new();
            rows.for_each(|(wix, i)| wix.into_iter().for_each(|w| places(w, i as u32, &mut v)));
            v.sort_unstable();
            v.into()
        };
        let w_at = sorted(&mut (0..sums.w_rows()).map(|i| (sums.w_wix(i), i)));
        let start_at = sorted(&mut sums.start_run().map(|i| (sums.p_wix(i), i)));
        let w_parts = w_at
            .iter()
            .map(|&(at, _)| {
                let e = if at & IN_LAYER != 0 { of_layer(at & !IN_LAYER) } else { ents.get(t.pos_in(&b, at) as usize) };
                WParts { lp: e.lp, pb: sv.unigram_back_both((e.wid != u32::MAX).then_some(e.wid), e.lp), wix: e.wix, wlen: e.wlen as u32 }
            })
            .collect();
        drop(lv);
        // The bare row at the sentence start by its definition: every word of its `P` rows, and every other `W` word, ranked by what `bare` gives it. Its
        // thousands of words are read past the block cache, as the whole of a load is.
        let q = table.after("<s>").0;
        let mut own: Vec<u32> = sums.start_run().filter_map(|i| sums.p_wix(i)).collect();
        own.sort_unstable();
        let mut start: [Vec<(f64, u32, String, DigitWordRef<'_>)>; 2] = Default::default();
        let mut offer = |row: u32, w: &str, info: DigitWordRef<'_>, p: [f64; 2]| {
            for (list, p) in start.iter_mut().zip(p) {
                let s = p.log10();
                let at = list.partition_point(|x| known_order((x.0, &x.2, &x.3), (s, w, &info)).is_lt());
                if at < START_K {
                    list.insert(at, (s, row, w.to_owned(), words.get(w).expect("just found")));
                    list.truncate(START_K);
                }
            }
        };
        let mut by_p: [Vec<(f64, u32)>; 2] = Default::default();
        let mut own_w = std::collections::HashMap::new();
        let mut row = 0;
        table.each_w_row(|w, n| {
            if let Some(info) = words.get(w) {
                let pb = sv.unigram_back_both(info.wid(), info.lp());
                for (v, pb) in by_p.iter_mut().zip(pb) {
                    v.push((table.p_after(None, n, 0, pb), row));
                }
                match sums.w_wix(row as usize).filter(|x| own.binary_search(x).is_ok()) {
                    Some(wix) => drop(own_w.insert(wix, n)),
                    None => offer(row, w, info, pb.map(|pb| table.p_after(q, n, 0, pb))),
                }
            }
            row += 1;
        });
        let mut row = 0;
        table.each_p_row(|w, np| {
            if let Some((wix, info)) = sums.start_run().contains(&row).then(|| sums.p_wix(row).zip(words.get(w))).flatten() {
                let nw = own_w.get(&wix).copied().unwrap_or(0);
                offer(row as u32 | P_ROW, w, info, sv.unigram_back_both(info.wid(), info.lp()).map(|pb| table.p_after(q, nw, np, pb)));
            }
            row += 1;
        });
        let start = start.map(|l| l.iter().map(|x| x.1).collect());
        let ranked = by_p.map(|mut v| {
            v.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            v.into_iter().map(|x| x.1).collect()
        });
        AfterDigits { ranked, start, w_at, start_at, w_parts }
    }

    /// The first `limit` of the bare row after `v`: (score, row, word, entry).
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn bare<'a>(&self, lm: &Lm, table: &'a DigitTable, sums: &DigitSums, words: &'a DigitWords, cfg: Scoring, prof: usize, v: &str, limit: usize) -> Vec<(f64, u32, WordBuf<'a>, DigitWordRef<'a>)> {
        let (q, run) = table.after(v);
        let score = |nw: u64, np: u64, info: &DigitWordRef<'_>| table.p_after(q, nw, np, lm.unigram_back(cfg, info.wid(), info.lp())).log10();
        let mut out = Vec::new();
        // The words of the `P` rows of `v`, one by one; those of them that a `W` row has are not looked for again.
        let mut own = Vec::with_capacity(run.len());
        for i in run {
            let Some(wix) = sums.p_wix(i) else { continue };
            let (w, np) = table.p_row(i);
            let Some(info) = words.get(&w) else { continue };
            own.push(wix);
            out.push((score(table.w_count(&w).unwrap_or(0), np, &info), i as u32 | P_ROW, w, info));
        }
        own.sort_unstable();
        // The other `W` words all take the same steps from `p_after(None, ..)`, so they come in the order of `ranked`, but for the last digits.
        let mut best: Vec<f64> = out.iter().map(|x| x.0).collect();
        best.sort_by(|a, b| b.total_cmp(a));
        best.truncate(limit);
        for &row in &self.ranked[prof] {
            if sums.w_wix(row as usize).is_none_or(|w| own.binary_search(&w).is_ok()) {
                continue;
            }
            let (w, nw) = table.w_row(row as usize);
            let Some(info) = words.get(&w) else { continue };
            let s = score(nw, 0, &info);
            if best.len() >= limit && best.last().is_some_and(|&last| s < last - 1e-9) {
                break;
            }
            let at = best.partition_point(|&x| x >= s);
            best.insert(at, s);
            best.truncate(limit);
            out.push((s, row, w, info));
        }
        out.sort_by(|a, b| known_order((a.0, &a.2, &a.3), (b.0, &b.2, &b.3)));
        out.truncate(limit);
        out
    }

    /// The row right after digits (`row_digits_bare_scan`) from the ranks; `None` when `cfg` is no profile's.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bare_row(&self, lm: &Lm, table: &DigitTable, sums: &DigitSums, words: &DigitWords, cfg: Scoring, v: &str, limit: usize) -> Option<Vec<(String, f64, Vec<String>)>> {
        let prof = slot(cfg)?;
        if limit == 0 {
            return Some(Vec::new());
        }
        if v == "<s>" && limit <= START_K {
            let (q, run) = table.after(v);
            return Some(
                self.start[prof]
                    .iter()
                    .take(limit)
                    .filter_map(|&row| {
                        let (w, nw, np) = if row & P_ROW != 0 {
                            let (w, np) = table.p_row((row & !P_ROW) as usize);
                            let nw = table.w_count(&w).unwrap_or(0);
                            (w, nw, np)
                        } else {
                            let (w, nw) = table.w_row(row as usize);
                            (w, nw, 0)
                        };
                        debug_assert!(row & P_ROW == 0 || run.contains(&((row & !P_ROW) as usize)));
                        let info = words.get(&w)?;
                        let p = table.p_after(q, nw, np, lm.unigram_back(cfg, info.wid(), info.lp()));
                        Some((w.to_string(), p.log10(), info.reading()))
                    })
                    .collect(),
            );
        }
        Some(self.bare(lm, table, sums, words, cfg, prof, v, limit).into_iter().map(|(s, _, w, info)| (w.to_string(), s, info.reading())).collect())
    }

    /// Where the entries of `list` in the runs stand in it.
    fn within(list: &[(u32, u32)], runs: &Runs) -> impl Iterator<Item = usize> + use<> {
        let part = |(a, z): (u32, u32), of: u32| list.partition_point(|x| x.0 < a | of)..list.partition_point(|x| x.0 < z | of);
        part(runs.core, 0).chain(part(runs.layer, IN_LAYER))
    }

    /// The resident bytes, by item.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> Vec<(&'static str, usize)> {
        let rows = |v: &[Box<[u32]>; 2]| v.iter().map(|x| x.len() * 4).sum::<usize>();
        vec![("digits: W rows by rank", rows(&self.ranked) + rows(&self.start)), ("digits: places of the W words", self.w_at.len() * 8), ("digits: places of the words after <s>", self.start_at.len() * 8), ("digits: scores of the W words", self.w_parts.len() * std::mem::size_of::<WParts>())]
    }
}

impl Index {
    /// The live entries of the word `wix` that the units of `q` take and the list shows.
    fn entries_of(&self, wix: u32, q: &Query<'_>, runs: &Runs, mut f: impl FnMut(u32, Hit)) {
        let t = &self.core.order;
        if wix < self.core.base.core_word_count() as u32 {
            for i in t.places(t.bytes(), t.word_in(t.bytes(), wix)).filter(|&i| runs.has(i)) {
                let pos = t.pos_in(t.bytes(), i);
                let h = Hit(self.core.ents.get(pos as usize), false);
                if !self.layer.as_ref().is_some_and(|l| bit(&l.dead_ents, pos)) && !self.left_out(h) {
                    f(i, h);
                }
            }
        }
        if let Some(l) = self.layer.as_ref().filter(|_| runs.layer.0 < runs.layer.1) {
            for p in l.of_wix(wix) {
                let h = Hit(l.ents.get(p as usize), true);
                if compat_in(q.units, Mode::P, &self.hsyl_ids(h), |s| self.syl(s)) && !self.left_out(h) {
                    // The place is not looked for: nothing asks a layer entry of this tier for it.
                    f(IN_LAYER, h);
                }
            }
        }
    }

    /// `row_digits` from the runs; `None` for a query that is no run.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn row_digits_run(&self, lm: &Lm, table: &DigitTable, sums: &DigitSums, after: &AfterDigits, cfg: Scoring, v: &str, q: &Query<'_>, sc: &mut RunScratch) -> Option<Row> {
        let prof = slot(cfg).filter(|_| q.is_run())?;
        let Some(runs) = self.runs(q.units) else { return Some(Vec::new()) };
        let (qn, run) = table.after(v);
        let (blend, word) = (lm.blend(cfg), |h: Hit| self.hword(h));
        let term = |p: f64, lp: f64| if p > 0.0 { cfg.lam * p.log10() + (1.0 - cfg.lam) * lp } else { f64::NEG_INFINITY };
        let score = |e: &Ent, side: Option<&SideFields>, nw: u64, np: u64| term(table.p_after(qn, nw, np, blend.pb(side, pow10(e.lp))), e.lp);
        let fits = |e: &Ent| q.max_chars.is_none_or(|most| e.wlen as usize <= most);
        let mut top = Top::new(q.limit);
        sc.words.clear();
        let mut add = |at: u32, h: Hit, nw: u64, np: u64| {
            sc.words.insert(h.0.wix);
            let s = score(&h.0, self.side_of(&h.0).as_ref(), nw, np);
            if s >= top.floor() {
                top.push(self, &word, Best { s, at, h });
            }
        };
        // The words after `v` itself: at the sentence start by place, elsewhere one by one.
        let start = run == sums.start_run() && !run.is_empty();
        let mut own: Vec<(u32, u64)> = Vec::new();
        if start {
            for (at, row) in AfterDigits::within(&after.start_at, &runs).map(|i| after.start_at[i]) {
                let h = self.hit_at(at);
                if fits(&h.0) {
                    let nw = after.w_row_at(at).map_or(0, |i| table.w_row_count(i as usize));
                    add(at, h, nw, table.p_row_count(row as usize));
                }
            }
        } else {
            own.extend(run.filter_map(|i| Some((sums.p_wix(i)?, table.p_row_count(i)))));
            own.sort_unstable();
            for &(wix, np) in &own {
                let mut nw = None;
                self.entries_of(wix, q, &runs, |at, h| {
                    if fits(&h.0) {
                        let nw = *nw.get_or_insert_with(|| table.w_count(&self.hword(h)).unwrap_or(0));
                        add(at, h, nw, np);
                    }
                });
            }
        }
        // The other words after digits.
        for (i, (at, row)) in AfterDigits::within(&after.w_at, &runs).map(|i| (i, after.w_at[i])) {
            let seen = if start {
                after.start_at.binary_search_by_key(&at, |x| x.0).is_ok()
            } else {
                sums.w_wix(row as usize).is_some_and(|w| own.binary_search_by_key(&w, |x| x.0).is_ok())
            };
            if seen {
                continue;
            }
            let w = &after.w_parts[i];
            if q.max_chars.is_none_or(|most| w.wlen as usize <= most) {
                sc.words.insert(w.wix);
                let s = term(table.p_after(qn, table.w_row_count(row as usize), 0, w.pb[prof]), w.lp);
                if s >= top.floor() {
                    top.push(self, &word, Best { s, at, h: self.hit_at(at) });
                }
            }
        }
        let n = sc.words.len();
        let mut out: Row = top.v.iter().map(|b| (b.h, b.s, 0)).collect();
        if n < q.limit {
            // Every word after digits in the runs is in `words`; the others all lose the same.
            let words = std::mem::take(&mut sc.words);
            let shift = cfg.lam * table.p_after(qn, 0, 0, 1.0).log10();
            let rest = self.other_words(prof, q, &runs, q.limit - n, shift, |e, side| score(e, side, 0, 0), |e| words.contains(&e.wix), sc);
            sc.words = words;
            out.extend(rest.into_iter().map(|b| (b.h, b.s, 1)));
        }
        Some(out)
    }

    /// `row_english` from the runs; `None` for a query that is no run or whose scores the bounds do not cover.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn row_english_run(&self, lm: &Lm, f: &Followers, words: &DigitWords, cfg: Scoring, v: &str, q: &Query<'_>, sc: &mut RunScratch) -> Option<Row> {
        let prof = slot(cfg).filter(|_| q.is_run())?;
        let cx = lm.context_of(v);
        let scores = lm.scores(cfg, cx);
        if scores.ctx.back.is_nan() || scores.ctx.back <= 0.0 {
            return None;
        }
        let Some(runs) = self.runs(q.units) else { return Some(Vec::new()) };
        let (blend, word) = (lm.blend(cfg), |h: Hit| self.hword(h));
        // The words of the table's row, one by one.
        let mut top = Top::new(q.limit);
        let (mut mine, mut ids) = (HashSet::new(), Vec::new());
        for w in f.words() {
            let Some(wix) = words.wix(w) else { continue };
            self.entries_of(wix, q, &runs, |at, h| {
                let e = &h.0;
                if q.max_chars.is_some_and(|most| e.wlen as usize > most) {
                    return;
                }
                if mine.insert(wix) && e.wid != u32::MAX {
                    ids.push(e.wid);
                }
                let s = cfg.lam * f.p_w_given_e(w, blend.pb(self.side_of(e).as_ref(), pow10(e.lp))).log10() + (1.0 - cfg.lam) * e.lp;
                if s >= top.floor() {
                    top.push(self, &word, Best { s, at, h });
                }
            });
        }
        ids.sort_unstable();
        let mut out: Row = top.v.iter().map(|b| (b.h, b.s, 0)).collect();
        if mine.len() >= q.limit {
            return Some(out);
        }
        // The words of the context's row without those. The sentence start's table is good for it when enough of its words are left.
        let k = q.limit - mine.len();
        let kept = self.start_row(lm, cfg, cx, prof, q, START_K).and_then(|mut s| {
            let mut both = 0;
            scores.ctx.walk(&ids.iter().map(|&w| (w, w + 1)).collect::<Vec<_>>(), &mut sc.row, |_, _| both += 1);
            s.top.retain(|b| !mine.contains(&b.h.0.wix));
            s.n -= both;
            if s.top.len() < k.min(s.n) {
                return None;
            }
            s.top.truncate(k);
            s.ids = s.top.iter().map(|b| b.h.0.wid).collect();
            Some(s)
        });
        let seen = kept.unwrap_or_else(|| self.seen_row(&scores, q, &runs, k, &ids, sc));
        out.extend(seen.top.iter().map(|b| (b.h, b.s, 1)));
        if seen.n < k {
            let skip = |e: &Ent| mine.contains(&e.wix) || e.wid != u32::MAX && seen.ids.contains(&e.wid);
            out.extend(self.unseen_words(&scores, prof, q, &runs, k - seen.n, skip, sc).into_iter().map(|b| (b.h, b.s, 2)));
        }
        Some(out)
    }
}

impl AfterDigits {
    /// The `W` row of the word whose entry is at `at`.
    fn w_row_at(&self, at: u32) -> Option<u32> {
        self.w_at.binary_search_by_key(&at, |x| x.0).ok().map(|i| self.w_at[i].1)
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
    layer: Option<LayerSweep<'a>>,
    order: OrderSweep<'a>,
    first: FirstUnits,
}

impl<'a, B: Bytes> StartWalk<'a, B> {
    pub(super) fn new(idx: &'a Index, b: &'a B, ents: EntsView<'a>) -> StartWalk<'a, B> {
        StartWalk { idx, b, ents, layer: idx.layer.as_ref().map(IndexLayer::sweep), order: idx.order.sweep(), first: idx.first_units() }
    }

    fn tables(&self) -> &'a Tables {
        &self.idx.core.order
    }

    /// The live entries of the word `wid`, best first: place, score, whether the list leaves the reading out.
    pub(super) fn entries(&self, wid: u32, out: &mut Vec<(u32, f64, bool)>) {
        out.clear();
        if let Some(live) = self.order.over(wid) {
            out.extend(live.map(|e| (e.at & !LEFT_OUT, e.lp, e.at & LEFT_OUT != 0)));
            return;
        }
        let t = self.tables();
        let r = t.rec_in(self.b, wid);
        match r.at.find() {
            Found::None => {}
            Found::One(place) => out.push((place, r.lp, false)),
            Found::Several(l) => out.extend(t.several(self.b, l).map(|(place, lp)| (place, lp, false))),
        }
    }

    /// The numbers of the prefixes of the first syllable of the entry at `at`.
    pub(super) fn pids(&self, at: u32) -> &[u32] {
        let units = if at & IN_LAYER == 0 {
            self.first.of_core(self.tables(), at)
        } else {
            self.first.under(self.idx.order.sid_at.partition_point(|&a| a <= at & !IN_LAYER) as u16 - 1)
        };
        &units[..units.len() - 1]
    }

    fn hit(&self, at: u32) -> Hit {
        match &self.layer {
            Some(l) if at & IN_LAYER != 0 => Hit(l.ents.view().get(self.order.rx.get((at & !IN_LAYER) as usize) as usize), true),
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
