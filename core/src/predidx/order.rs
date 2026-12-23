//! The sections of `predidx-core.sjpi` in reading order, from `rec` on (docs/spec/prediction-index-binary.md §3).
//!
//! The reading order is the entries by the syllables of their readings, the syllables by symbols and then by tone (`Sids`); entries read the
//! same are in index order. What a typed prefix or a finished syllable asks for is one run of it. `build` derives the sections from the
//! index's tables, the lexicon and the model; `check` holds them against the same three at every load; `check_derived` recomputes, when a file
//! is made, the two things `check` leaves to the content hash (the bounds and the sums). A run without a file builds the same bytes in memory,
//! so there is one reader (`Tables`).

use super::{Image, PredidxError as E, R};
use crate::block_cache::BLOCK_SIZE;
use crate::lm::{Lm, LmStartupView, SideFields};
use crate::predict::{Ent, EntsView, PagedF64, PrefixTabHead, Syl, U32View, Unit};
use crate::{le32, le64};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

// ---------- the format ----------

/// The sections, in their order in the file.
pub(crate) const REC: usize = 0;
pub(crate) const MULTI_OFF: usize = 1;
pub(crate) const MULTI: usize = 2;
pub(crate) const WORD_AT: usize = 3;
pub(crate) const RX: usize = 4;
pub(crate) const UB: usize = 5;
pub(crate) const S2: usize = 6;
pub(crate) const SUM_HEAD: usize = 7;
pub(crate) const SUM_OFF: usize = 8;
pub(crate) const SUM_CLS: usize = 9;
pub(crate) const FC_OFF: usize = 10;
pub(crate) const FC_LIST: usize = 11;
pub(crate) const CHAR_START: usize = 12;
pub(crate) const SCORES: usize = 13;
pub(crate) const N_SEC: usize = 14;
/// The size of one element of each.
pub(crate) const ELEM: [usize; N_SEC] = [20, 4, 8, 4, 4, 4, 2, 56, 4, 10, 4, 2, 4, 8];

/// The most syllables: a syllable's number plus one has 11 bits in `s2`.
const MAX_SIDS: usize = 2047;
/// The most first characters and the most distinct scores: their numbers have 16 bits.
const MAX_U16: usize = 65_535;
/// Lengths are held in 5 bits; this one means "31 or longer".
pub(crate) const LEN_MOST: u32 = 31;
/// The entries one maximum of the bounds covers (`Resident::ub_most`).
pub(crate) const UB_BLOCK: usize = 64;

/// Where the entries of a word are: the first field of `rec` (by model id) and the element of `word_at` (by the lexicon's word number).
/// `NONE`, or bits 0–25 the place of its one entry in reading order, or, with bit 31 set, the number of its list in `multi_off`; bits 26–30
/// the word's length. Every field of `NONE` looks like a list of a long word: compare with it first (`find`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct At(pub(crate) u32);

/// `At`, taken apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Found {
    None,
    One(u32),
    Several(u32),
}

impl At {
    pub(crate) const NONE: At = At(u32::MAX);
    const LOW: u32 = (1 << 26) - 1;
    const SEVERAL: u32 = 1 << 31;

    fn new(at: Found, len: u32) -> At {
        let len = len.min(LEN_MOST) << 26;
        match at {
            Found::None => At::NONE,
            Found::One(place) => At(place | len),
            Found::Several(list) => At(list | len | At::SEVERAL),
        }
    }
    #[inline]
    pub(crate) fn find(self) -> Found {
        if self == At::NONE {
            Found::None
        } else if self.0 & At::SEVERAL == 0 {
            Found::One(self.0 & At::LOW)
        } else {
            Found::Several(self.0 & At::LOW)
        }
    }
    #[inline]
    fn len(self) -> u32 {
        self.0 >> 26 & LEN_MOST
    }
    /// The word's length; `None` for one of 31 characters or more, and for `NONE`.
    #[inline]
    pub(crate) fn length(self) -> Option<usize> {
        Some(self.len()).filter(|&n| n != LEN_MOST).map(|n| n as usize)
    }
}

/// One element of `rec`, by model id: everything the score of a word needs, so that it is one read. `code` is the word's score in `scores`
/// (0 and without meaning for a word with several entries: each element of `multi` has its own).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Rec {
    pub(crate) at: At,
    pub(crate) code: u16,
    pub(crate) side: SideFields,
}

impl Rec {
    fn to_le(self) -> [u8; 20] {
        let mut b = [0; 20];
        b[..4].copy_from_slice(&self.at.0.to_le_bytes());
        b[4..8].copy_from_slice(&self.side.np1.to_le_bytes());
        b[8..10].copy_from_slice(&self.code.to_le_bytes());
        b[10..12].copy_from_slice(&self.side.class.to_le_bytes());
        b[12..].copy_from_slice(&self.side.emit.to_bits().to_le_bytes());
        b
    }
    #[inline]
    pub(crate) fn from_le(b: &[u8; 20]) -> Rec {
        Rec { at: At(le32(b, 0)), code: le16(b, 8), side: SideFields { np1: le32(b, 4), class: le16(b, 10), emit: f64::from_bits(le64(b, 12)) } }
    }
}

/// The scale of the bounds of one profile: a code `q` stands for `lo + q * step`, which is at least the bound it was made from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Scale {
    pub(crate) lo: f64,
    pub(crate) step: f64,
}

impl Scale {
    /// The scale of bounds between the least and the largest finite value of `us`.
    fn of(us: impl Iterator<Item = f64>) -> Scale {
        let (lo, hi) = us.filter(|u| u.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), u| (a.min(u), b.max(u)));
        if lo > hi {
            return Scale { lo: 0.0, step: 1.0 };
        }
        Scale { lo, step: ((hi - lo) / 65_000.0).max(1e-9) }
    }
    /// Rounded up, and one more: the roundings of the division and of `value` never make it less than `u`.
    pub(crate) fn code(&self, u: f64) -> u16 {
        // A bound of minus infinity (a score whose probability is 0) becomes 0; there are at most 65,002 codes.
        (((u - self.lo) / self.step).ceil() + 1.0).clamp(0.0, MAX_U16 as f64) as u16
    }
    /// The largest code stands for no bound at all: the entries the scale was made from never have it, a pack's may.
    #[inline]
    pub(crate) fn value(&self, q: u16) -> f64 {
        if q == u16::MAX { f64::INFINITY } else { self.lo + q as f64 * self.step }
    }
}

#[inline]
fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn s2_of(second: Option<u16>, len: u32) -> u16 {
    second.map_or(0, |s| s + 1) | (len.min(LEN_MOST) as u16) << 11
}

/// The sections one after the other, each starting at a multiple of 8 (zeros between), `at` their (offset, length), and the header's scales.
#[derive(Clone)]
pub(crate) struct Sections {
    pub(crate) bytes: Vec<u8>,
    pub(crate) at: [(usize, usize); N_SEC],
    pub(crate) scale: [Scale; 2],
}

// ---------- the syllables ----------

/// The distinct syllables of the lexicon's core, by symbols and then by tone (none first): a syllable's number is its place here. Two names
/// of one syllable (`˙ㄅㄚ`, `ㄅㄚ˙`) share it.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Sids {
    /// The symbols of all, one after the other; per syllable where its run starts, how many there are, and the tone.
    symbols: Box<[char]>,
    keys: Box<[(u32, u32, Option<char>)]>,
    /// By the lexicon's syllable id; `NO_SID` for a syllable without a zhuyin character, which no entry of the index has.
    of_syl: Box<[u16]>,
}

const NO_SID: u16 = u16::MAX;

impl Sids {
    fn new(syls: &[Option<Syl>]) -> R<Sids> {
        Sids::of(syls.iter().map(Option::as_ref), MAX_SIDS)
    }
    /// The numbers of the syllables `syls`, at most `most` of them.
    pub(crate) fn of<'s>(syls: impl Iterator<Item = Option<&'s Syl>> + Clone, most: usize) -> R<Sids> {
        let mut sorted: Vec<(&[char], Option<char>)> = syls.clone().flatten().map(|y| (&y.chars[..], y.tone)).collect();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() > most {
            return Err(E::Limits);
        }
        let mut symbols = Vec::with_capacity(sorted.iter().map(|k| k.0.len()).sum());
        let mut keys = Vec::with_capacity(sorted.len());
        for (chars, tone) in &sorted {
            keys.push((symbols.len() as u32, chars.len() as u32, *tone));
            symbols.extend_from_slice(chars);
        }
        let of_syl = syls.map(|y| y.map_or(NO_SID, |y| sorted.binary_search(&(&y.chars, y.tone)).expect("a syllable of the list") as u16)).collect();
        Ok(Sids { symbols: symbols.into(), keys: keys.into(), of_syl })
    }
    #[inline]
    pub(crate) fn symbols(&self, sid: usize) -> &[char] {
        let (at, len, _) = self.keys[sid];
        &self.symbols[at as usize..(at + len) as usize]
    }
    #[inline]
    pub(crate) fn tone(&self, sid: usize) -> Option<char> {
        self.keys[sid].2
    }
    /// The number of the lexicon's syllable `s`, which has a zhuyin character.
    #[inline]
    pub(crate) fn of_syllable(&self, s: u32) -> u16 {
        self.of_syl[s as usize]
    }
    /// The first number `below` does not hold for; it holds for a run from the first on.
    fn point(&self, from: usize, below: impl Fn(usize) -> bool) -> usize {
        let (mut a, mut z) = (from, self.len());
        while a < z {
            let m = (a + z) / 2;
            if below(m) {
                a = m + 1;
            } else {
                z = m;
            }
        }
        a
    }
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }
    #[cfg(test)]
    fn bytes(&self) -> usize {
        use std::mem::size_of_val;
        size_of_val(&*self.symbols) + size_of_val(&*self.keys) + size_of_val(&*self.of_syl)
    }
    pub(crate) fn find(&self, chars: &[char], tone: Option<char>) -> Option<usize> {
        let i = self.point(0, |s| (self.symbols(s), self.keys[s].2) < (chars, tone));
        (i < self.len() && (self.symbols(i), self.keys[i].2) == (chars, tone)).then_some(i)
    }
    /// The run of syllables whose symbols start with `chars`.
    pub(crate) fn starting(&self, chars: &[char]) -> std::ops::Range<usize> {
        let lo = self.point(0, |s| self.symbols(s) < chars);
        lo..self.point(lo, |s| self.symbols(s).starts_with(chars))
    }
    /// The syllables a typed unit takes.
    pub(crate) fn taken_by(&self, u: &Unit) -> std::ops::Range<usize> {
        if u.done {
            self.find(&u.chars, u.tone).map_or(0..0, |s| s..s + 1)
        } else {
            self.starting(&u.chars)
        }
    }
    /// The prefixes of the syllables `used` names, sorted: the first groups of the sums and of the first characters, the syllables being the rest.
    pub(crate) fn prefixes(&self, used: impl Fn(usize) -> bool) -> Vec<Vec<char>> {
        let mut out: Vec<Vec<char>> = (0..self.len()).filter(|&s| used(s)).flat_map(|s| (1..=self.symbols(s).len()).map(move |j| self.symbols(s)[..j].to_vec())).collect();
        out.sort_unstable();
        out.dedup();
        out.shrink_to_fit();
        out
    }
}

/// A set of first characters per group, as bits.
pub(crate) struct Bits {
    words: usize,
    bits: Vec<u64>,
}

impl Bits {
    pub(crate) fn new(groups: usize, chars: usize) -> Bits {
        let words = chars.div_ceil(64);
        Bits { words, bits: vec![0; groups * words] }
    }
    #[inline]
    pub(crate) fn set(&mut self, group: usize, c: usize) {
        self.bits[group * self.words + c / 64] |= 1 << (c % 64);
    }
    /// The characters any of `groups` has, ascending.
    pub(crate) fn union(&self, groups: std::ops::Range<usize>) -> impl Iterator<Item = u16> + '_ {
        (0..self.words).flat_map(move |k| {
            let mut b = groups.clone().fold(0, |a, g| a | self.bits[g * self.words + k]);
            std::iter::from_fn(move || {
                (b != 0).then(|| {
                    let c = k * 64 + b.trailing_zeros() as usize;
                    b &= b - 1;
                    c as u16
                })
            })
        })
    }
}

// ---------- what the sections are made from ----------

/// The index's tables, the lexicon and the model, through their load-time views.
#[derive(Clone, Copy)]
pub(crate) struct Src<'a> {
    pub(crate) ents: EntsView<'a>,
    pub(crate) rd_to_lex: U32View<'a>,
    pub(crate) syls: &'a [Option<Syl>],
    pub(crate) base: &'a crate::LexStartupView<'a>,
    pub(crate) lm: &'a Lm,
    pub(crate) sv: &'a LmStartupView<'a>,
}

impl Src<'_> {
    /// The syllables of the reading `rd` of the index into `out`.
    fn seq(&self, sids: &Sids, rd: u32, out: &mut Vec<u16>) {
        out.clear();
        out.extend(self.base.reading_syl_ids(self.rd_to_lex.at(rd as usize) as usize).iter().map(|s| sids.of_syl[s as usize]));
    }
}

/// Per group (the prefixes, then the syllables) the sums over its words, each word once with its best entry there, added in index order:
/// what `lp_z` needs of the words the context has not seen. `word` gives a word's back-off terms and its class term.
fn sums(src: &Src<'_>, first_sid: &[u16], anc: &[Vec<u16>], np: usize, earlier: &Several, word: impl Fn(Option<u32>, f64) -> ([f64; 2], Option<(usize, f64)>)) -> (Vec<PrefixTabHead>, Vec<Vec<(u16, f64)>>) {
    let (ng, k3) = (np + anc.len(), src.lm.class_slots());
    let mut heads = vec![PrefixTabHead::default(); ng];
    let mut dense = PagedF64::new(ng * k3);
    for (pos, e) in src.ents.iter().enumerate() {
        let s = first_sid[pos] as usize;
        let before: Vec<usize> = earlier.of(e.wix).iter().take_while(|&&p| p < pos as u32).map(|&p| first_sid[p as usize] as usize).collect();
        if before.contains(&s) {
            // An earlier entry of the word has the same syllable, and with it every prefix.
            continue;
        }
        let (pb, class) = word((e.wid != u32::MAX).then_some(e.wid), e.lp);
        let mut put = |g: usize| heads[g].put(true, pb, class, &mut |cw, x| dense.add_assign(g * k3 + cw, x));
        put(np + s);
        anc[s].iter().filter(|p| !before.iter().any(|&b| anc[b].contains(p))).for_each(|&p| put(p as usize));
    }
    let classes = (0..ng).map(|g| (0..k3).map(|cw| (cw as u16, dense.get(g * k3 + cw))).filter(|c| c.1 != 0.0).collect()).collect();
    (heads, classes)
}

/// The entries of each word, by the lexicon's word number: positions in index order, so the best one is first.
struct Several {
    first: Vec<u32>,
    more: HashMap<u32, Vec<u32>>,
}

impl Several {
    fn new(ents: EntsView<'_>, words: usize) -> Several {
        let mut me = Several { first: vec![u32::MAX; words], more: HashMap::new() };
        for (pos, e) in ents.iter().enumerate() {
            let first = &mut me.first[e.wix as usize];
            if *first == u32::MAX {
                *first = pos as u32;
            } else {
                me.more.entry(e.wix).or_insert_with(|| vec![*first]).push(pos as u32);
            }
        }
        me
    }
    fn of(&self, wix: u32) -> &[u32] {
        match self.more.get(&wix) {
            Some(l) => l,
            None if self.first[wix as usize] == u32::MAX => &[],
            None => std::slice::from_ref(&self.first[wix as usize]),
        }
    }
}

/// The numbers of the prefixes of every syllable, shortest first (empty for a syllable no entry starts with).
fn ancestors(sids: &Sids, prefixes: &[Vec<char>], used: impl Fn(usize) -> bool) -> Vec<Vec<u16>> {
    let number = |p: &[char]| prefixes.binary_search_by(|x| x.as_slice().cmp(p)).expect("a prefix of a syllable in use") as u16;
    (0..sids.len()).map(|s| (1..=if used(s) { sids.symbols(s).len() } else { 0 }).map(|j| number(&sids.symbols(s)[..j])).collect()).collect()
}

/// The sections of an index. `Limits`: more syllables, first characters, scores or entries than their fields hold.
pub(crate) fn build(src: &Src<'_>) -> R<Sections> {
    let (n, nw, v) = (src.ents.len(), src.base.core_word_count(), src.lm.vocab_len());
    if n >= At::LOW as usize {
        return Err(E::Limits);
    }
    let sids = Sids::new(src.syls)?;
    // The readings by their syllables: `rank` is the same for two readings of the same syllables.
    let nr = src.rd_to_lex.len();
    let (mut seqs, mut seq_at, mut seq) = (Vec::<u16>::new(), vec![0usize], Vec::new());
    for rd in 0..nr as u32 {
        src.seq(&sids, rd, &mut seq);
        seqs.extend(&seq);
        seq_at.push(seqs.len());
    }
    let seq_of = |rd: u32| &seqs[seq_at[rd as usize]..seq_at[rd as usize + 1]];
    let mut order: Vec<u32> = (0..nr as u32).collect();
    order.sort_by(|&a, &b| seq_of(a).cmp(seq_of(b)));
    let mut rank = vec![0u32; nr];
    for w in order.windows(2) {
        rank[w[1] as usize] = rank[w[0] as usize] + u32::from(seq_of(w[0]) != seq_of(w[1]));
    }
    // The entries of a rank stay in index order.
    let mut next = vec![0u32; nr + 1];
    src.ents.iter().for_each(|e| next[rank[e.rd as usize] as usize + 1] += 1);
    (1..=nr).for_each(|r| next[r] += next[r - 1]);
    let (mut rx, mut place, mut s2, mut first_sid) = (vec![0u32; n], vec![0u32; n], vec![0u16; n], vec![0u16; n]);
    for (pos, e) in src.ents.iter().enumerate() {
        let (q, i) = (seq_of(e.rd), &mut next[rank[e.rd as usize] as usize]);
        (rx[*i as usize], place[pos], s2[*i as usize], first_sid[pos]) = (pos as u32, *i, s2_of(q.get(1).copied(), e.wlen), q[0]);
        *i += 1;
    }
    drop((seqs, seq_at, order, rank, next));
    // The distinct scores.
    let mut scores: Vec<f64> = src.ents.iter().map(|e| e.lp).collect();
    scores.sort_unstable_by(f64::total_cmp);
    scores.dedup_by_key(|x| x.to_bits());
    if scores.len() > MAX_U16 {
        return Err(E::Limits);
    }
    let code = |lp: f64| scores.binary_search_by(|x| x.total_cmp(&lp)).expect("a score of the list") as u16;
    // The words, the lists of those with several entries in the order of the lexicon's words.
    let words = Several::new(src.ents, nw);
    let (mut word_at, mut multi_off, mut multi) = (vec![At::NONE; nw], vec![0u32], Vec::<(u32, u16)>::new());
    let mut at_id = vec![(At::NONE, 0u16); v];
    if src.lm.has_kn() && (0..v).any(|id| src.sv.side_fields(id as u32).np1 == u32::MAX) {
        return Err(E::Limits);
    }
    for wix in 0..nw as u32 {
        let l = words.of(wix);
        let Some(&best) = l.first() else { continue };
        let e = src.ents.get(best as usize);
        let (found, c) = if l.len() == 1 {
            (Found::One(place[best as usize]), code(e.lp))
        } else {
            multi.extend(l.iter().map(|&p| (place[p as usize], code(src.ents.get(p as usize).lp))));
            multi_off.push(multi.len() as u32);
            (Found::Several(multi_off.len() as u32 - 2), 0)
        };
        let at = At::new(found, e.wlen);
        word_at[wix as usize] = at;
        if e.wid != u32::MAX {
            at_id[e.wid as usize] = (at, c);
        }
    }
    // The bounds.
    let pc_most = src.sv.class_most();
    let bounds: Vec<[f64; 2]> = rx.iter().map(|&pos| src.ents.get(pos as usize)).map(|e| src.sv.unseen_most((e.wid != u32::MAX).then_some(e.wid), e.lp, &pc_most)).collect();
    let scale = [0, 1].map(|k| Scale::of(bounds.iter().map(|u| u[k])));
    // The first characters of the model's words, whose ids are in the order of their bytes.
    let (mut char_start, mut group_of, mut last) = (vec![2u32], vec![0u16; v], None);
    for (id, group) in group_of.iter_mut().enumerate().skip(2) {
        let c = src.sv.first_char(id);
        if last.is_some_and(|l| l != c) {
            char_start.push(id as u32);
        }
        last = Some(c);
        *group = u16::try_from(char_start.len() - 1).ok().filter(|&g| (g as usize) < MAX_U16).ok_or(E::Limits)?;
    }
    if last.is_some() {
        char_start.push(v as u32);
    }
    // The groups.
    let mut used = vec![false; sids.len()];
    first_sid.iter().for_each(|&s| used[s as usize] = true);
    let prefixes = sids.prefixes(|s| used[s]);
    let anc = ancestors(&sids, &prefixes, |s| used[s]);
    let mut chars = Bits::new(sids.len(), char_start.len());
    for (e, &s) in src.ents.iter().zip(&first_sid).filter(|(e, _)| e.wid != u32::MAX) {
        chars.set(s as usize, group_of[e.wid as usize] as usize);
    }
    let (heads, classes) = sums(src, &first_sid, &anc, prefixes.len(), &words, |w, lp| (src.sv.unigram_back_both(w, lp), src.sv.class_emit(w)));

    let mut out = Out { bytes: Vec::with_capacity(v * ELEM[REC] + n * 10 + nw * 4 + (3 << 20)), at: [(0, 0); N_SEC], next: 0 };
    out.section(REC, at_id.iter().enumerate().flat_map(|(id, &(at, code))| Rec { at, code, side: src.sv.side_fields(id as u32) }.to_le()));
    out.section(MULTI_OFF, multi_off.iter().flat_map(|x| x.to_le_bytes()));
    out.section(MULTI, multi.iter().flat_map(|&(place, code)| (u64::from(code) << 32 | u64::from(place)).to_le_bytes()));
    out.section(WORD_AT, word_at.iter().flat_map(|a| a.0.to_le_bytes()));
    out.section(RX, rx.iter().flat_map(|x| x.to_le_bytes()));
    out.section(UB, bounds.iter().flat_map(|u| [0, 1].map(|k| scale[k].code(u[k]).to_le_bytes())).flatten());
    out.section(S2, s2.iter().flat_map(|x| x.to_le_bytes()));
    out.section(SUM_HEAD, heads.iter().flat_map(|h| h.to_le()));
    let ends = |lens: &mut dyn Iterator<Item = usize>| -> Vec<u32> { std::iter::once(0).chain(lens.scan(0, |a, l| { *a += l as u32; Some(*a) })).collect() };
    out.section(SUM_OFF, ends(&mut classes.iter().map(Vec::len)).iter().flat_map(|x| x.to_le_bytes()));
    out.section(SUM_CLS, classes.iter().flatten().flat_map(|&(cw, x)| cw.to_le_bytes().into_iter().chain(x.to_bits().to_le_bytes())));
    let lists: Vec<Vec<u16>> = prefixes.iter().map(|p| chars.union(sids.starting(p)).collect()).chain((0..sids.len()).map(|s| chars.union(s..s + 1).collect())).collect();
    out.section(FC_OFF, ends(&mut lists.iter().map(Vec::len)).iter().flat_map(|x| x.to_le_bytes()));
    out.section(FC_LIST, lists.iter().flatten().flat_map(|x| x.to_le_bytes()));
    out.section(CHAR_START, char_start.iter().flat_map(|x| x.to_le_bytes()));
    out.section(SCORES, scores.iter().flat_map(|x| x.to_bits().to_le_bytes()));
    Ok(Sections { bytes: out.bytes, at: out.at, scale })
}

/// The sections being written.
struct Out {
    bytes: Vec<u8>,
    at: [(usize, usize); N_SEC],
    next: usize,
}

impl Out {
    fn section(&mut self, i: usize, b: impl Iterator<Item = u8>) {
        assert_eq!(i, self.next, "the sections are written in their order");
        self.next += 1;
        let off = self.bytes.len().next_multiple_of(8);
        self.bytes.resize(off, 0);
        self.bytes.extend(b);
        self.at[i] = (off, self.bytes.len() - off);
    }
}

// ---------- the checks ----------

/// What stays in memory of the sections, besides the handle they are read through.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Resident {
    pub(crate) sids: Sids,
    /// Where the entries of each first syllable start in reading order, and their number.
    pub(crate) sid_at: Box<[u32]>,
    /// The groups before the syllables', sorted.
    pub(crate) prefixes: Vec<Vec<char>>,
    pub(crate) fc_off: Box<[u32]>,
    pub(crate) fc_list: Box<[u16]>,
    pub(crate) char_start: Box<[u32]>,
    /// The distinct scores, and 10 to their power.
    pub(crate) scores: Box<[f64]>,
    pub(crate) p10: Box<[f64]>,
    /// The largest bound code of every `UB_BLOCK` entries in reading order.
    pub(crate) ub_most: Box<[[u16; 2]]>,
    pub(crate) scale: [Scale; 2],
}

impl Resident {
    /// The bytes of each table on the heap (`core_size`).
    #[cfg(test)]
    pub(crate) fn field_bytes(&self) -> Vec<(&'static str, usize)> {
        use std::mem::size_of_val;
        vec![
            ("syllables", self.sids.bytes() + size_of_val(&*self.sid_at)),
            ("prefixes", self.prefixes.iter().map(|p| 24 + p.capacity() * 4).sum()),
            ("first characters", size_of_val(&*self.fc_off) + size_of_val(&*self.fc_list) + size_of_val(&*self.char_start)),
            ("scores", size_of_val(&*self.scores) + size_of_val(&*self.p10)),
            ("block bounds", size_of_val(&*self.ub_most)),
        ]
    }
}

/// Offsets that start at 0, never fall and end at `end`.
fn check_offsets(off: &[u32], n: usize, end: usize, bad: E) -> R<()> {
    if off.len() != n + 1 || off[0] != 0 || off[n] as usize != end || off.windows(2).any(|w| w[0] > w[1]) {
        return Err(bad);
    }
    Ok(())
}

/// The sections in `b` (at `at`, their lengths whole numbers of elements) against the index's tables, which are checked before, the lexicon and
/// the model: docs/spec/prediction-index-binary.md §4. Everything but the values of the bounds and of the sums is compared with what it says
/// it is, so nothing read from sections that pass is out of range or missing. O(entries + words) with one walk of the reading order.
pub(crate) fn check(b: &[u8], at: &[(usize, usize); N_SEC], scale: [Scale; 2], src: &Src<'_>) -> R<Resident> {
    let sec = |i: usize| &b[at[i].0..at[i].0 + at[i].1];
    let u32s = |i: usize| -> Box<[u32]> { sec(i).as_chunks::<4>().0.iter().map(|x| u32::from_le_bytes(*x)).collect() };
    let u32_at = |s: &[u8], i: usize| le32(s, 4 * i);
    let (n, nw, v) = (src.ents.len(), src.base.core_word_count(), src.lm.vocab_len());
    let sids = Sids::new(src.syls)?;
    let count = |i: usize| at[i].1 / ELEM[i];
    if [(REC, v), (WORD_AT, nw), (RX, n), (UB, n), (S2, n)].iter().any(|&(i, want)| count(i) != want) {
        return Err(E::OrderLen);
    }
    if scale.iter().any(|s| !s.lo.is_finite() || !s.step.is_finite() || s.step <= 0.0) {
        return Err(E::BoundScale);
    }
    let scores: Box<[f64]> = sec(SCORES).as_chunks::<8>().0.iter().map(|x| f64::from_le_bytes(*x)).collect();
    if scores.len() > MAX_U16 || scores.iter().any(|x| !x.is_finite()) || scores.windows(2).any(|w| w[0].total_cmp(&w[1]) != Ordering::Less) {
        return Err(E::Scores);
    }
    // The first characters: the groups tile the ids from 2 up. The model's words are strictly ascending by bytes (`Lm::parse`), so a group whose
    // first and last word start with one character holds nothing else.
    let char_start = u32s(CHAR_START);
    let (groups, ascending) = (char_start.len().wrapping_sub(1), char_start.windows(2).all(|w| w[0] < w[1]));
    if char_start.first() != Some(&2) || char_start.last().map(|&z| z as usize) != Some(v.max(2)) || !ascending || groups > MAX_U16 {
        return Err(E::CharStart);
    }
    let (mut group_of, mut before) = (vec![0u16; v], None);
    for (g, w) in char_start.windows(2).enumerate() {
        let c = src.sv.first_char(w[0] as usize);
        if before == Some(c) || src.sv.first_char(w[1] as usize - 1) != c {
            return Err(E::CharStart);
        }
        before = Some(c);
        group_of[w[0] as usize..w[1] as usize].fill(g as u16);
    }

    // The reading order: strictly ascending by (syllables, position), as many as there are entries, so every entry once.
    let (rx, s2) = (sec(RX), sec(S2));
    let mut chars = Bits::new(sids.len(), groups);
    let mut sid_at = vec![u32::MAX; sids.len() + 1];
    let (mut last, mut seq, mut seq_before) = (None::<(u32, u32)>, Vec::new(), Vec::new());
    for i in 0..n {
        let pos = u32_at(rx, i);
        if pos as usize >= n {
            return Err(E::OrderRange);
        }
        let e = src.ents.get(pos as usize);
        let mut same = last.is_some_and(|(rd, _)| rd == e.rd);
        if !same {
            std::mem::swap(&mut seq, &mut seq_before);
            src.seq(&sids, e.rd, &mut seq);
            same = last.is_some() && match seq_before.cmp(&seq) {
                Ordering::Less => false,
                Ordering::Equal => true,
                Ordering::Greater => return Err(E::ReadingOrder),
            };
        }
        if same && last.is_some_and(|(_, p)| p >= pos) {
            return Err(E::ReadingOrder);
        }
        last = Some((e.rd, pos));
        if le16(s2, 2 * i) != s2_of(seq.get(1).copied(), e.wlen) {
            return Err(E::SecondSyllable);
        }
        let s = seq[0] as usize;
        if sid_at[s] == u32::MAX {
            sid_at[s] = i as u32;
        }
        if e.wid != u32::MAX {
            chars.set(s, group_of[e.wid as usize] as usize);
        }
    }
    drop(group_of);
    let used: Vec<bool> = sid_at.iter().map(|&a| a != u32::MAX).collect();
    let prefixes = sids.prefixes(|s| used[s]);
    sid_at[sids.len()] = n as u32;
    (0..sids.len()).rev().for_each(|s| sid_at[s] = sid_at[s].min(sid_at[s + 1]));

    check_words(&sec, src, &scores)?;

    // The groups' first characters: exactly those of the entries.
    let ng = prefixes.len() + sids.len();
    let (fc_off, fc_list) = (u32s(FC_OFF), sec(FC_LIST).as_chunks::<2>().0.iter().map(|x| u16::from_le_bytes(*x)).collect::<Box<[u16]>>());
    check_offsets(&fc_off, ng, fc_list.len(), E::FirstChars)?;
    for g in 0..ng {
        let of = if g < prefixes.len() { sids.starting(&prefixes[g]) } else { g - prefixes.len()..g - prefixes.len() + 1 };
        if !chars.union(of).eq(fc_list[fc_off[g] as usize..fc_off[g + 1] as usize].iter().copied()) {
            return Err(E::FirstChars);
        }
    }
    // The sums: their shape, and numbers.
    let (heads, off, classes) = (sec(SUM_HEAD).as_chunks::<56>().0, u32s(SUM_OFF), sec(SUM_CLS).as_chunks::<10>().0);
    check_offsets(&off, ng, classes.len(), E::SumOffsets)?;
    if heads.len() != ng {
        return Err(E::SumOffsets);
    }
    let class = |c: &[u8; 10]| (le16(c, 0), f64::from_bits(le64(c, 2)));
    let ascending = |c: &[[u8; 10]]| c.windows(2).all(|w| class(&w[0]).0 < class(&w[1]).0) && c.last().is_none_or(|x| (class(x).0 as usize) < src.lm.class_slots());
    if !(0..ng).all(|g| ascending(&classes[off[g] as usize..off[g + 1] as usize])) {
        return Err(E::SumClass);
    }
    if !heads.iter().all(|h| PrefixTabHead::from_le(h).is_sound(n)) || !classes.iter().all(|c| class(c).1.is_finite()) {
        return Err(E::SumValue);
    }
    let codes = sec(UB).as_chunks::<4>().0;
    let ub_most = codes.chunks(UB_BLOCK).map(|c| c.iter().fold([0; 2], |m: [u16; 2], q| [m[0].max(le16(q, 0)), m[1].max(le16(q, 2))])).collect();
    let p10 = scores.iter().map(|&lp| crate::lm::pow10(lp)).collect();
    Ok(Resident { sids, sid_at: sid_at.into_boxed_slice(), prefixes, fc_off, fc_list, char_start, scores, p10, ub_most, scale })
}

/// `word_at`, `multi_off`, `multi` and `rec` (the reading order checked before). Every word names its own entries, a list's best first, and the
/// numbers add up to the entries there are: so every entry is where its word says, once. A record names what the lexicon's word of that model
/// id names, and holds the values the side files have.
fn check_words<'b>(sec: &impl Fn(usize) -> &'b [u8], src: &Src<'_>, scores: &[f64]) -> R<()> {
    let (n, nw, v) = (src.ents.len(), src.base.core_word_count(), src.lm.vocab_len());
    let (rec, word_at, rx, multi) = (sec(REC).as_chunks::<20>().0, sec(WORD_AT), sec(RX), sec(MULTI).as_chunks::<8>().0);
    let off: Vec<u32> = sec(MULTI_OFF).as_chunks::<4>().0.iter().map(|x| u32::from_le_bytes(*x)).collect();
    if off.is_empty() {
        return Err(E::WordLists);
    }
    check_offsets(&off, off.len() - 1, multi.len(), E::WordLists)?;
    // The entry at `place`, when it is one of the word `wix` whose length is `at`'s.
    let entry = |place: u32, wix: usize, at: At| -> R<(u32, Ent)> {
        if place as usize >= n {
            return Err(E::WordAt);
        }
        let pos = le32(rx, 4 * place as usize);
        let e = src.ents.get(pos as usize);
        if e.wix as usize != wix || e.wlen.min(LEN_MOST) != at.len() {
            return Err(E::WordAt);
        }
        Ok((pos, e))
    };
    let scored = |code: u16, e: &Ent| scores.get(code as usize).is_some_and(|x| x.to_bits() == e.lp.to_bits());
    let (mut lists, mut entries, mut with_id) = (0usize, 0usize, 0usize);
    for wix in 0..nw {
        let at = At(le32(word_at, 4 * wix));
        let e = match at.find() {
            Found::None => continue,
            Found::One(place) => {
                entries += 1;
                entry(place, wix, at)?.1
            }
            Found::Several(k) => {
                // The lists are numbered in the order of the words, none left out.
                if k as usize != lists || lists + 1 >= off.len() {
                    return Err(E::WordLists);
                }
                let list = &multi[off[lists] as usize..off[lists + 1] as usize];
                lists += 1;
                entries += list.len();
                let mut best = None::<(u32, Ent)>;
                let mut last = None;
                for x in list {
                    let (place, code, pad) = (le32(x, 0), le16(x, 4), le16(x, 6));
                    let (pos, e) = entry(place, wix, at)?;
                    if last.is_some_and(|p| p >= pos) || pad != 0 {
                        return Err(E::WordLists);
                    }
                    if !scored(code, &e) {
                        return Err(E::EntryScore);
                    }
                    last = Some(pos);
                    best.get_or_insert((pos, e));
                }
                match best {
                    Some((_, e)) if list.len() > 1 => e,
                    _ => return Err(E::WordLists),
                }
            }
        };
        if e.wid != u32::MAX {
            let r = Rec::from_le(&rec[e.wid as usize]);
            if r.at != at {
                return Err(E::RecordAt);
            }
            if if matches!(at.find(), Found::One(_)) { !scored(r.code, &e) } else { r.code != 0 } {
                return Err(E::EntryScore);
            }
            with_id += 1;
        }
    }
    if entries != n || lists + 1 != off.len() {
        return Err(E::WordLists);
    }
    let mut named = 0;
    for (id, r) in rec.iter().enumerate().take(v) {
        let r = Rec::from_le(r);
        if !r.side.same_bits(&src.sv.side_fields(id as u32)) {
            return Err(E::RecordSide);
        }
        match r.at {
            At::NONE if r.code != 0 => return Err(E::EntryScore),
            At::NONE => {}
            _ => named += 1,
        }
    }
    // Every word of the lexicon with an id has its record above; a record more names a word the lexicon does not have.
    if named != with_id { Err(E::RecordAt) } else { Ok(()) }
}

/// The bounds and the sums of sections that passed `check`, computed again through the scoring code the engine runs (`Lm::unigram_back`), not
/// through the load-time copy of its formula that `build` uses. Run when a file is made.
pub(crate) fn check_derived(s: &Sections, res: &Resident, src: &Src<'_>) -> R<()> {
    let sec = |i: usize| &s.bytes[s.at[i].0..s.at[i].0 + s.at[i].1];
    let word = |w: Option<u32>, lp: f64| (src.lm.unigram_back_both(w, lp), src.lm.class_emit(w));
    let pc_most = src.sv.class_most();
    let n = src.ents.len();
    let mut first_sid = vec![0u16; n];
    for sid in 0..res.sids.len() {
        for i in res.sid_at[sid]..res.sid_at[sid + 1] {
            first_sid[le32(sec(RX), 4 * i as usize) as usize] = sid as u16;
        }
    }
    for i in 0..n {
        let e = src.ents.get(le32(sec(RX), 4 * i) as usize);
        let (pb, class) = word((e.wid != u32::MAX).then_some(e.wid), e.lp);
        let most = src.lm.unseen_most_of(pb, class, e.lp, &pc_most);
        for (k, u) in most.into_iter().enumerate() {
            let q = le16(sec(UB), 4 * i + 2 * k);
            if res.scale[k].value(q) < u || res.scale[k].code(u) != q {
                return Err(E::BoundValue);
            }
        }
    }
    let used = |sid: usize| res.sid_at[sid] < res.sid_at[sid + 1];
    let anc = ancestors(&res.sids, &res.prefixes, used);
    let (heads, classes) = sums(src, &first_sid, &anc, res.prefixes.len(), &Several::new(src.ents, src.base.core_word_count()), word);
    let (heads, classes): (Vec<u8>, Vec<u8>) = (heads.iter().flat_map(|h| h.to_le()).collect(), classes.iter().flatten().flat_map(|&(cw, x)| cw.to_le_bytes().into_iter().chain(x.to_bits().to_le_bytes())).collect());
    if heads != sec(SUM_HEAD) || classes != sec(SUM_CLS) { Err(E::SumValue) } else { Ok(()) }
}

#[cfg(test)]
pub(super) mod tests;

// ---------- the reader ----------

/// The checked sections of an index: read in place from its file (or from the bytes built in memory), with what stays resident.
pub(crate) struct Tables {
    img: Arc<Image>,
    at: [(usize, usize); N_SEC],
    pub(crate) res: Resident,
}

/// Bytes of the index file: through the block cache (or the whole mapping, or memory), or through a mapping that goes with a load's view.
pub(crate) trait Bytes {
    fn arr<const N: usize>(&self, off: usize) -> [u8; N];
}

impl Bytes for Image {
    #[inline]
    fn arr<const N: usize>(&self, off: usize) -> [u8; N] {
        self.read_array::<N>(off)
    }
}

/// The tables for a sweep at load, which must not go through the block cache.
pub(crate) struct LoadView<'a> {
    img: &'a Image,
    map: Option<crate::mmap::TempMapped>,
}

impl Bytes for LoadView<'_> {
    #[inline]
    fn arr<const N: usize>(&self, off: usize) -> [u8; N] {
        match &self.map {
            Some(b) => b[off..off + N].try_into().expect("N bytes"),
            None => self.img.read_array::<N>(off),
        }
    }
}

/// A window on the file that one query's reads of neighbouring elements share: a block is copied in at the second read in a row from it, a
/// lone read copies only its own bytes. It holds bytes of one file: `reset` it before a query.
#[derive(Default)]
pub(crate) struct Window {
    at: usize,
    len: usize,
    /// The number of the block of the last read outside the window, plus one.
    last: usize,
    buf: Vec<u8>,
}

impl Window {
    pub(crate) fn reset(&mut self) {
        (self.len, self.last) = (0, 0);
    }
    #[inline]
    fn arr<const N: usize>(&mut self, img: &Image, off: usize) -> [u8; N] {
        if let Some(b) = img.mapped_bytes() {
            return b[off..off + N].try_into().expect("N bytes");
        }
        if off < self.at || off + N > self.at + self.len {
            let block = off / BLOCK_SIZE + 1;
            if block != self.last {
                self.last = block;
                return img.read_array::<N>(off);
            }
            self.fill(img, off, N);
        }
        self.buf[off - self.at..off - self.at + N].try_into().expect("N bytes")
    }
    #[cold]
    #[inline(never)]
    fn fill(&mut self, img: &Image, off: usize, n: usize) {
        let Image::Cached { file, .. } = img else { unreachable!("bytes in memory are read in place") };
        let start = off / BLOCK_SIZE * BLOCK_SIZE;
        let end = (off + n).next_multiple_of(BLOCK_SIZE).min(file.len());
        if self.buf.len() < end - start {
            self.buf.resize(2 * BLOCK_SIZE, 0);
        }
        // Not valid until the bytes are there: a read that fails unwinds from here.
        self.len = 0;
        file.read_exact_at(start, &mut self.buf[..end - start]);
        (self.at, self.len) = (start, end - start);
    }
}

impl Tables {
    pub(crate) fn load_view(&self) -> LoadView<'_> {
        LoadView { img: &self.img, map: self.img.temp_map() }
    }

    /// The table's own bytes, for the look-ups that take a `Bytes`.
    #[inline]
    pub(crate) fn bytes(&self) -> &Image {
        &self.img
    }

    /// The record of the word with model id `id`.
    #[inline]
    pub(crate) fn rec(&self, w: &mut Window, id: u32) -> Rec {
        Rec::from_le(&w.arr(&self.img, self.at[REC].0 + 20 * id as usize))
    }
    #[inline]
    pub(crate) fn rec_in(&self, b: &impl Bytes, id: u32) -> Rec {
        Rec::from_le(&b.arr(self.at[REC].0 + 20 * id as usize))
    }

    /// Where the entries of the lexicon's word `wix` are.
    #[inline]
    pub(crate) fn word_in(&self, b: &impl Bytes, wix: u32) -> At {
        At(u32::from_le_bytes(b.arr(self.at[WORD_AT].0 + 4 * wix as usize)))
    }

    /// The list `k` of a word with several entries: (place, score number), best first.
    pub(crate) fn several<'b>(&'b self, b: &'b impl Bytes, k: u32) -> impl Iterator<Item = (u32, u16)> + 'b {
        let ends: [u8; 8] = b.arr(self.at[MULTI_OFF].0 + 4 * k as usize);
        (le32(&ends, 0)..le32(&ends, 4)).map(move |j| {
            let x: [u8; 8] = b.arr(self.at[MULTI].0 + 8 * j as usize);
            (le32(&x, 0), le16(&x, 4))
        })
    }

    /// The places of a word's entries, best first.
    pub(crate) fn places<'b>(&'b self, b: &'b impl Bytes, at: At) -> impl Iterator<Item = u32> + 'b {
        let (one, k) = match at.find() {
            Found::None => (None, None),
            Found::One(place) => (Some(place), None),
            Found::Several(k) => (None, Some(k)),
        };
        one.into_iter().chain(k.into_iter().flat_map(move |k| self.several(b, k).map(|x| x.0)))
    }

    /// The position in index order of the entry at `place` of the reading order.
    #[inline]
    pub(crate) fn pos_in(&self, b: &impl Bytes, place: u32) -> u32 {
        u32::from_le_bytes(b.arr(self.at[RX].0 + 4 * place as usize))
    }

    /// The number of the second syllable of the entry at `place`, plus one (0: a reading of one syllable).
    #[inline]
    pub(crate) fn second(&self, place: u32) -> u16 {
        u16::from_le_bytes(self.img.read_array(self.at[S2].0 + 2 * place as usize)) & 0x7FF
    }

    /// The length of the word at `place` (`LEN_MOST`: that or longer) and `second`.
    #[inline]
    pub(crate) fn length_and_second(&self, w: &mut Window, place: u32) -> (usize, u16) {
        let x = u16::from_le_bytes(w.arr(&self.img, self.at[S2].0 + 2 * place as usize));
        ((x >> 11) as usize, x & 0x7FF)
    }

    /// The bound code of the entry at `place` for the profile slot `prof`.
    #[inline]
    pub(crate) fn bound(&self, w: &mut Window, place: u32, prof: usize) -> u16 {
        u16::from_le_bytes(w.arr(&self.img, self.at[UB].0 + 4 * place as usize + 2 * prof))
    }

    /// The group of a typed unit: a prefix, or a syllable after them.
    pub(crate) fn group(&self, u: &Unit) -> Option<usize> {
        let r = &self.res;
        if u.done { r.sids.find(&u.chars, u.tone).map(|s| r.prefixes.len() + s) } else { r.prefixes.binary_search_by(|p| p.as_slice().cmp(&u.chars)).ok() }
    }

    /// The sums of a group, and those of its classes.
    pub(crate) fn head(&self, group: usize) -> PrefixTabHead {
        PrefixTabHead::from_le(&self.img.read_array(self.at[SUM_HEAD].0 + 56 * group))
    }
    pub(crate) fn classes(&self, group: usize) -> Vec<(u16, f64)> {
        let ends: [u8; 8] = self.img.read_array(self.at[SUM_OFF].0 + 4 * group);
        let (a, z) = (le32(&ends, 0) as usize, le32(&ends, 4) as usize);
        let mut b = vec![0; 10 * (z - a)];
        self.img.read_exact_at(self.at[SUM_CLS].0 + 10 * a, &mut b);
        b.as_chunks::<10>().0.iter().map(|x| (le16(x, 0), f64::from_bits(le64(x, 2)))).collect()
    }

    /// The first characters under a typed unit, as numbers into `Resident::char_start`.
    pub(crate) fn first_chars(&self, u: &Unit) -> &[u16] {
        self.group(u).map_or(&[], |g| self.group_chars(g))
    }
    pub(crate) fn group_chars(&self, group: usize) -> &[u16] {
        let r = &self.res;
        &r.fc_list[r.fc_off[group] as usize..r.fc_off[group + 1] as usize]
    }

    pub(crate) fn new(img: Arc<Image>, at: [(usize, usize); N_SEC], res: Resident) -> Tables {
        Tables { img, at, res }
    }

    /// The sections built and checked in memory, for a run without the file.
    pub(crate) fn built(src: &Src<'_>) -> R<Tables> {
        let s = build(src)?;
        let res = check(&s.bytes, &s.at, s.scale, src)?;
        Ok(Tables { img: Arc::new(Image::Owned(s.bytes)), at: s.at, res })
    }

    /// The sections' bytes, as `build` lays them out.
    pub(crate) fn sections(&self) -> Sections {
        let mut out = Out { bytes: Vec::new(), at: [(0, 0); N_SEC], next: 0 };
        for (i, &(off, len)) in self.at.iter().enumerate() {
            let mut b = vec![0; len];
            self.img.read_exact_at(off, &mut b);
            out.section(i, b.into_iter());
        }
        Sections { bytes: out.bytes, at: out.at, scale: self.res.scale }
    }
}
