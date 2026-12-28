//! Pattern input for the pinyin front end (`pinyin/`, docs/spec/pinyin.md §2): each position of the input is a `Unit` that stands for a set of
//! lexicon syllables (a toneless syllable, or an initial-only abbreviation), and the decoder reads a span of positions through every
//! lexicon reading whose syllables match the span's units one by one (`lm::decode_segment_pattern`). Nothing here runs for zhuyin input.
//!
//! Adapted from `alstonhsiao/BopoMola-pinyin` by Alston Hsiao (Apache-2.0).
use crate::Lexicon;
use std::collections::HashMap;

/// Readings of at most this many syllables are indexed; a longer lexicon word cannot be reached through pattern input.
pub const MAX_PATTERN_LEN: usize = 6;

/// The tone marks a lexicon syllable may end with (the first tone has none).
pub const TONE_MARKS: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// At most this many lookup keys (the cartesian product of the units' possible first symbols) are visited per `PatternIndex::matching`
/// call; the keys are enumerated with each unit's first-listed symbol first, so the exact reading of `Unit::AnyOf` units is never cut.
pub const MAX_KEYS: usize = 64;

/// One position of pattern input. Holds user input readings, so `Debug` prints only the variant shape.
#[derive(Clone, PartialEq)]
pub enum Unit {
    /// A complete syllable as toneless Bopomofo (`"ㄒㄧ"`): matches every lexicon syllable equal to it once its tone mark is removed.
    Full(String),
    /// An initial-only abbreviation: matches every lexicon syllable whose first Bopomofo symbol is one of these (`['ㄙ', 'ㄕ']` for `s`).
    Abbr(Vec<char>),
    /// A set of toneless Bopomofo syllables, each with a log10 penalty (0 for the syllable as typed): matches every lexicon syllable
    /// equal to one of them once its tone mark is removed, and a matching reading takes that member's penalty. The pinyin front end uses
    /// it for typo alternatives (`ㄇㄧㄣ` 0, `ㄇㄧㄥ` 1.0) and for an unfinished last syllable (every syllable the typed prefix starts).
    /// List the members best first; members no lexicon syllable has are ignored, and a repeated member keeps its smallest penalty.
    AnyOf(Vec<(String, f64)>),
}

impl std::fmt::Debug for Unit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unit::Full(_) => f.write_str("Unit::Full(..)"),
            Unit::Abbr(v) => write!(f, "Unit::Abbr(len={})", v.len()),
            Unit::AnyOf(v) => write!(f, "Unit::AnyOf(len={})", v.len()),
        }
    }
}

/// Hashable exact key for a `Unit` (uses `f64::to_bits()` for penalties), for composition-scoped span/DP caches.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum UnitKey {
    Full(String),
    Abbr(Vec<char>),
    AnyOf(Vec<(String, u64)>),
}

impl UnitKey {
    pub(crate) fn of(u: &Unit) -> Self {
        match u {
            Unit::Full(s) => Self::Full(s.clone()),
            Unit::Abbr(v) => Self::Abbr(v.clone()),
            Unit::AnyOf(m) => Self::AnyOf(m.iter().map(|(s, p)| (s.clone(), p.to_bits())).collect()),
        }
    }
}

/// `syl` without its trailing tone mark (one of `TONE_MARKS`), if it has one.
pub fn toneless(syl: &str) -> &str {
    syl.strip_suffix(TONE_MARKS).unwrap_or(syl)
}

pub(crate) fn is_bopomofo(c: char) -> bool {
    matches!(c, '\u{3105}'..='\u{3129}')
}

/// The `Unit::AnyOf` penalty sum for a toned Bopomofo `reading` against `units`, or `None` when lengths differ or any position does
/// not match (`Full`: exact toneless syllable, pen 0; `Abbr`: first char in set, pen 0; `AnyOf`: smallest matching member penalty).
pub(crate) fn reading_unit_penalty(reading: &[String], units: &[Unit]) -> Option<f64> {
    if reading.len() != units.len() {
        return None;
    }
    let mut pen = 0.0;
    for (syl, u) in reading.iter().zip(units) {
        match u {
            Unit::Full(t) => {
                if toneless(syl) != t {
                    return None;
                }
            }
            Unit::Abbr(set) => {
                let first = syl.chars().next()?;
                if !set.contains(&first) {
                    return None;
                }
            }
            Unit::AnyOf(members) => {
                let t = toneless(syl);
                let best = members
                    .iter()
                    .filter(|(m, _)| m == t)
                    .map(|(_, p)| *p)
                    .reduce(f64::min)?;
                pen += best;
            }
        }
    }
    Some(pen)
}

const BOPO_BASE: u32 = '\u{3105}' as u32;
const BOPO_END: u32 = '\u{3129}' as u32;

#[inline]
fn sym_id(c: char) -> Option<u8> {
    let u = c as u32;
    (BOPO_BASE..=BOPO_END).contains(&u).then(|| (u - BOPO_BASE) as u8)
}

#[inline]
fn pack_firsts(syms: &[u8]) -> u64 {
    let mut k = syms.len() as u64;
    for &s in syms {
        k = (k << 6) | (s as u64);
    }
    k
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TonelessKey {
    len: u8,
    ids: [u16; MAX_PATTERN_LEN],
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
struct FirstEntry {
    r: u32,
    score: f64,
    tids: [u16; MAX_PATTERN_LEN],
}

/// The lexicon's readings indexed for pattern lookup. Built once per lexicon; immutable afterwards.
#[cfg_attr(test, derive(PartialEq))]
pub struct PatternIndex {
    /// Identity of the `Lexicon` this index was built from; rejects lookups passed a different lexicon.
    lex_id: u64,
    /// Toneless syllable (`toneless(name)` of every `Some` syllable) -> its `(first_sym_id, toneless_id)` (dense from 0, first-seen order).
    toneless_ids: HashMap<String, (u8, u16)>,
    /// Flat CSR by packed first-symbol key (`pack_firsts`): sorted keys, offsets (`len = first_keys.len() + 1`), and contiguous entries
    /// ordered within each bucket by `(score desc, r asc)` with inline toneless ids so filtered scans stay in L1 cache.
    first_keys: Vec<u64>,
    first_offs: Vec<u32>,
    first_entries: Vec<FirstEntry>,
    /// Flat CSR by exact toneless-id sequence (`TonelessKey`): sorted keys, offsets, and contiguous `(r, score)` ordered by `(score desc, r asc)`.
    /// Used for O(log N) direct lookup whenever a query span has no `Unit::Abbr` and few `(tid, pen)` combinations.
    toneless_keys: Vec<TonelessKey>,
    toneless_offs: Vec<u32>,
    toneless_entries: Vec<(u32, f64)>,
}

impl PatternIndex {
    /// Builds the index from `lex`: `syl` and `toneless_ids` from `lex.syl_names()`; flat CSR `by_first` and `by_toneless` from every
    /// reading `r` in `0..lex.n_readings()` with a non-empty `lex.range(r)` (best score `lex.ent(lex.range(r).start).score`) and its
    /// syllable ids `lex.key_of(r)`; skip readings longer than `MAX_PATTERN_LEN` or with a syllable whose `syl` entry is `None`.
    pub fn new(lex: &Lexicon) -> PatternIndex {
        #[cfg(test)]
        lex.table_builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let names = lex.syl_names();
        let mut syl: Vec<Option<(u8, u16)>> = Vec::with_capacity(names.len());
        let mut toneless_ids: HashMap<String, (u8, u16)> = HashMap::new();
        for name in names {
            let entry = name.chars().next().and_then(sym_id).map(|first| {
                let t = toneless(name);
                match toneless_ids.get(t) {
                    Some(&v) => v,
                    None => {
                        let id = u16::try_from(toneless_ids.len()).expect("toneless syllable count fits u16");
                        let v = (first, id);
                        toneless_ids.insert(t.to_string(), v);
                        v
                    }
                }
            });
            syl.push(entry);
        }

        let n_readings = lex.n_readings();
        let mut first_rows: Vec<(u64, FirstEntry)> = Vec::with_capacity(n_readings);
        let mut toneless_rows: Vec<(TonelessKey, u32, f64)> = Vec::with_capacity(n_readings);
        // Read through the load view, not the block cache, which a layout switch would otherwise fill with the lexicon's rows (docs/spec/decoder.md §3.5).
        let lv = lex.startup_view();
        for r in 0..n_readings {
            let range = lv.range(r);
            if range.is_empty() {
                continue;
            }
            let key_ids = lv.key_of(r);
            let len = key_ids.len();
            if len == 0 || len > MAX_PATTERN_LEN {
                continue;
            }
            let mut syms = [0u8; MAX_PATTERN_LEN];
            let mut tids = [0u16; MAX_PATTERN_LEN];
            let mut ok = true;
            for (k, sid) in key_ids.iter().enumerate() {
                match syl.get(sid as usize).copied().flatten() {
                    Some((first, tid)) => {
                        syms[k] = first;
                        tids[k] = tid;
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                continue;
            }
            let score = lv.ent(range.start).score;
            let r32 = r as u32;
            first_rows.push((pack_firsts(&syms[..len]), FirstEntry { r: r32, score, tids }));
            toneless_rows.push((TonelessKey { len: len as u8, ids: tids }, r32, score));
        }
        drop(lv);

        // Sort by (key asc, score desc, r asc) to preserve exact reading-index order on score ties.
        first_rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.score.partial_cmp(&a.1.score).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.1.r.cmp(&b.1.r))
        });
        let mut first_keys: Vec<u64> = Vec::new();
        let mut first_offs: Vec<u32> = Vec::new();
        let mut first_entries: Vec<FirstEntry> = Vec::with_capacity(first_rows.len());
        for (k, e) in first_rows {
            if first_keys.last().copied() != Some(k) {
                first_keys.push(k);
                first_offs.push(first_entries.len() as u32);
            }
            first_entries.push(e);
        }
        first_offs.push(first_entries.len() as u32);

        toneless_rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut toneless_keys: Vec<TonelessKey> = Vec::new();
        let mut toneless_offs: Vec<u32> = Vec::new();
        let mut toneless_entries: Vec<(u32, f64)> = Vec::with_capacity(toneless_rows.len());
        for (k, r, sc) in toneless_rows {
            if toneless_keys.last().copied() != Some(k) {
                toneless_keys.push(k);
                toneless_offs.push(toneless_entries.len() as u32);
            }
            toneless_entries.push((r, sc));
        }
        toneless_offs.push(toneless_entries.len() as u32);

        PatternIndex {
            lex_id: lex.id(),
            toneless_ids,
            first_keys,
            first_offs,
            first_entries,
            toneless_keys,
            toneless_offs,
            toneless_entries,
        }
    }

    /// True when this index was built from `lex`.
    #[inline]
    pub(crate) fn matches_lexicon(&self, lex: &Lexicon) -> bool {
        self.lex_id == lex.id()
    }

    #[inline]
    fn first_bucket(&self, key: u64) -> Option<&[FirstEntry]> {
        let i = self.first_keys.binary_search(&key).ok()?;
        let s = self.first_offs[i] as usize;
        let e = self.first_offs[i + 1] as usize;
        Some(&self.first_entries[s..e])
    }

    #[inline]
    fn toneless_bucket(&self, key: &TonelessKey) -> Option<&[(u32, f64)]> {
        let i = self.toneless_keys.binary_search(key).ok()?;
        let s = self.toneless_offs[i] as usize;
        let e = self.toneless_offs[i + 1] as usize;
        Some(&self.toneless_entries[s..e])
    }

    /// True when some lexicon syllable has this toneless form (`"ㄒㄧ"`); the front end uses it to tell a full syllable from an
    /// abbreviation.
    pub fn has_toneless(&self, toneless: &str) -> bool {
        self.toneless_ids.contains_key(toneless)
    }

    /// The readings matching `units` position by position (a reading of exactly `units.len()` syllables; position `k` matches
    /// `Unit::Full(t)` when the syllable's toneless id equals `t`'s id, `Unit::Abbr(set)` when its first symbol is in `set`,
    /// `Unit::AnyOf(members)` when its toneless id is one of the members'), as reading indices, best first, at most `cap`. Empty when
    /// `units` is empty, longer than `MAX_PATTERN_LEN`, a `Full` unit is no known toneless syllable, an `AnyOf` unit has no known member,
    /// or nothing matches. The order is that of `matching_scored`.
    pub fn matching(&self, lex: &Lexicon, units: &[Unit], cap: usize) -> Vec<usize> {
        self.matching_scored(lex, units, cap).into_iter().map(|(r, _)| r).collect()
    }

    /// The first-symbol lookup keys (non-tolerant exact/abbr combinations first, then tolerant alternatives, at most `MAX_KEYS`)
    /// for `units`, or empty when `units` is empty, longer than `MAX_PATTERN_LEN`, or any position has no valid symbol in this index.
    pub(crate) fn pattern_keys(&self, units: &[Unit]) -> Vec<Vec<char>> {
        let Some((_, firsts)) = self.resolve_units(units) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for_each_key_sym(&firsts, |syms| {
            out.push(syms.iter().map(|&s| char::from_u32(BOPO_BASE + s as u32).unwrap()).collect());
        });
        out
    }

    fn resolve_units(&self, units: &[Unit]) -> Option<(Vec<Option<Vec<(u8, u16, f64)>>>, Vec<Vec<(u8, bool)>>)> {
        let n = units.len();
        if n == 0 || n > MAX_PATTERN_LEN {
            return None;
        }
        let mut want: Vec<Option<Vec<(u8, u16, f64)>>> = Vec::with_capacity(n);
        let mut firsts: Vec<Vec<(u8, bool)>> = Vec::with_capacity(n);
        for u in units {
            let (ids, syms) = match u {
                Unit::Full(t) => {
                    let &(first, tid) = self.toneless_ids.get(t.as_str())?;
                    (Some(vec![(first, tid, 0.0)]), vec![(first, true)])
                }
                Unit::Abbr(set) => {
                    let mut syms: Vec<(u8, bool)> = Vec::with_capacity(set.len());
                    for &c in set {
                        if let Some(s) = sym_id(c) {
                            if !syms.iter().any(|&(x, _)| x == s) {
                                syms.push((s, true));
                            }
                        }
                    }
                    (None, syms)
                }
                Unit::AnyOf(members) => {
                    let mut ids: Vec<(u8, u16, f64)> = Vec::with_capacity(members.len());
                    let mut sym_pens = [(0u8, 0.0f64); 37];
                    let mut sym_len = 0usize;
                    let mut base_pen = f64::INFINITY;
                    for (t, pen) in members {
                        let Some(&(first, tid)) = self.toneless_ids.get(t.as_str()) else {
                            continue;
                        };
                        match ids.iter_mut().find(|(_, id, _)| *id == tid) {
                            Some(m) => m.2 = m.2.min(*pen),
                            None => ids.push((first, tid, *pen)),
                        }
                        if *pen < base_pen {
                            base_pen = *pen;
                        }
                        match sym_pens[..sym_len].iter_mut().find(|(s, _)| *s == first) {
                            Some(sp) => sp.1 = sp.1.min(*pen),
                            None => {
                                sym_pens[sym_len] = (first, *pen);
                                sym_len += 1;
                            }
                        }
                    }
                    let syms: Vec<(u8, bool)> = sym_pens[..sym_len].iter().map(|&(s, p)| (s, p <= base_pen)).collect();
                    (Some(ids), syms)
                }
            };
            if syms.is_empty() {
                return None;
            }
            want.push(ids);
            firsts.push(syms);
        }
        Some((want, firsts))
    }

    /// `matching` with each reading's penalty: (reading index, sum of the penalties of the `AnyOf` members its syllables matched; 0
    /// without `AnyOf` units). Ordered by the reading's best score minus its penalty, descending (stable: ties keep the order of the
    /// lookup keys, then of the index), at most `cap`. Returns empty when `lex` is not the lexicon this index was built from.
    pub fn matching_scored(&self, lex: &Lexicon, units: &[Unit], cap: usize) -> Vec<(usize, f64)> {
        if cap == 0 || !self.matches_lexicon(lex) {
            return Vec::new();
        }
        let Some((want, firsts)) = self.resolve_units(units) else {
            return Vec::new();
        };
        let n = units.len();
        let has_abbr = want.iter().any(Option::is_none);
        let constrained = want.iter().any(Option::is_some);
        // (reading, adjusted score, penalty)
        let mut hits: Vec<(usize, f64, f64)> = Vec::new();
        for_each_key_sym(&firsts, |key_syms| {

            // Fast exact path: when no position is an Abbr and the matching (tid, pen) combinations for this key_syms are <= 16,
            // probe `by_toneless` directly instead of scanning the full `by_first` bucket.
            let mut used_toneless = false;
            if !has_abbr {
                let mut counts = [0usize; MAX_PATTERN_LEN];
                let mut prod = 1usize;
                for k in 0..n {
                    let s = key_syms[k];
                    let c = want[k].as_ref().unwrap().iter().filter(|&&(fs, _, _)| fs == s).count();
                    counts[k] = c;
                    prod = prod.saturating_mul(c);
                }
                if prod == 1 {
                    used_toneless = true;
                    let mut ids = [0u16; MAX_PATTERN_LEN];
                    let mut pen = 0.0;
                    for k in 0..n {
                        let s = key_syms[k];
                        let &(_, tid, p) = want[k].as_ref().unwrap().iter().find(|&&(fs, _, _)| fs == s).unwrap();
                        ids[k] = tid;
                        pen += p;
                    }
                    if let Some(bucket) = self.toneless_bucket(&TonelessKey { len: n as u8, ids }) {
                        for &(r, score) in bucket.iter().take(cap) {
                            hits.push((r as usize, score - pen, pen));
                        }
                    }
                } else if prod > 1 && prod <= 16 {
                    used_toneless = true;
                    // Collect matching toneless buckets, order by (base_score desc, r asc) to reproduce exact `by_first`
                    // scan order, then stable-sort by adjusted score desc and truncate to `cap`.
                    let mut per_pos: [Vec<(u16, f64)>; MAX_PATTERN_LEN] = Default::default();
                    for k in 0..n {
                        let s = key_syms[k];
                        per_pos[k] = want[k]
                            .as_ref()
                            .unwrap()
                            .iter()
                            .filter(|&&(fs, _, _)| fs == s)
                            .map(|&(_, tid, p)| (tid, p))
                            .collect();
                    }
                    let mut sub_digit = [0usize; MAX_PATTERN_LEN];
                    // (r, base_score, adj_score, pen)
                    let mut cand: Vec<(u32, f64, f64, f64)> = Vec::new();
                    'sub: loop {
                        let mut ids = [0u16; MAX_PATTERN_LEN];
                        let mut pen = 0.0;
                        for k in 0..n {
                            let (tid, p) = per_pos[k][sub_digit[k]];
                            ids[k] = tid;
                            pen += p;
                        }
                        if let Some(bucket) = self.toneless_bucket(&TonelessKey { len: n as u8, ids }) {
                            for &(r, score) in bucket.iter().take(cap) {
                                cand.push((r, score, score - pen, pen));
                            }
                        }
                        let mut k = n;
                        loop {
                            if k == 0 {
                                break 'sub;
                            }
                            k -= 1;
                            sub_digit[k] += 1;
                            if sub_digit[k] < per_pos[k].len() {
                                break;
                            }
                            sub_digit[k] = 0;
                        }
                    }
                    if !cand.is_empty() {
                        cand.sort_by(|a, b| {
                            b.1.partial_cmp(&a.1)
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then_with(|| a.0.cmp(&b.0))
                        });
                        cand.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
                        cand.truncate(cap);
                        for (r, _, adj, pen) in cand {
                            hits.push((r as usize, adj, pen));
                        }
                    }
                }
            }

            if !used_toneless {
                if let Some(bucket) = self.first_bucket(pack_firsts(&key_syms[..n])) {
                    let mut local: Vec<(usize, f64, f64)> = Vec::new();
                    let mut floor = f64::NEG_INFINITY;
                    for e in bucket {
                        if local.len() >= cap && e.score <= floor {
                            break;
                        }
                        let pen = if constrained {
                            let mut total = 0.0;
                            let mut matched = true;
                            for k in 0..n {
                                if let Some(ids) = &want[k] {
                                    let got = e.tids[k];
                                    match ids.iter().find(|&&(_, id, _)| id == got) {
                                        Some(&(_, _, p)) => total += p,
                                        None => {
                                            matched = false;
                                            break;
                                        }
                                    }
                                }
                            }
                            if !matched {
                                continue;
                            }
                            total
                        } else {
                            0.0
                        };
                        local.push((e.r as usize, e.score - pen, pen));
                        if local.len() >= cap {
                            local.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                            local.truncate(cap);
                            floor = local[cap - 1].1;
                        }
                    }
                    hits.extend(local);
                }
            }
        });
        hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        hits.truncate(cap);
        hits.into_iter().map(|(r, _, pen)| (r, pen)).collect()
    }
}

/// Visits up to `MAX_KEYS` packed first-symbol slices from `firsts` without heap allocation:
/// pass 1 visits every combination whose positions all use a primary (`bool == true`: exact/abbr/least-penalized)
/// symbol in odometer order; pass 2 fills any remaining quota with combinations using at least one tolerant symbol.
fn for_each_key_sym(firsts: &[Vec<(u8, bool)>], mut visit: impl FnMut(&[u8])) {
    let n = firsts.len();
    let mut visited = 0usize;
    let mut prim_syms = [[0u8; 37]; MAX_PATTERN_LEN];
    let mut prim_len = [0usize; MAX_PATTERN_LEN];
    let mut any_secondary = false;
    let mut all_have_prim = true;
    for k in 0..n {
        let mut pl = 0usize;
        for &(s, is_prim) in &firsts[k] {
            if is_prim {
                prim_syms[k][pl] = s;
                pl += 1;
            } else {
                any_secondary = true;
            }
        }
        prim_len[k] = pl;
        if pl == 0 {
            all_have_prim = false;
        }
    }
    // Pass 1: primary (non-tolerant) combinations only.
    if all_have_prim {
        let mut digit = [0usize; MAX_PATTERN_LEN];
        let mut ks = [0u8; MAX_PATTERN_LEN];
        'prim: loop {
            for k in 0..n {
                ks[k] = prim_syms[k][digit[k]];
            }
            visit(&ks[..n]);
            visited += 1;
            if visited == MAX_KEYS {
                return;
            }
            let mut k = n;
            loop {
                if k == 0 {
                    break 'prim;
                }
                k -= 1;
                digit[k] += 1;
                if digit[k] < prim_len[k] {
                    break;
                }
                digit[k] = 0;
            }
        }
    }
    // Pass 2: tolerant combinations (at least one non-primary position) with remaining budget.
    if any_secondary {
        let mut digit = [0usize; MAX_PATTERN_LEN];
        let mut ks = [0u8; MAX_PATTERN_LEN];
        'all: loop {
            if !(0..n).all(|k| firsts[k][digit[k]].1) {
                for k in 0..n {
                    ks[k] = firsts[k][digit[k]].0;
                }
                visit(&ks[..n]);
                visited += 1;
                if visited == MAX_KEYS {
                    return;
                }
            }
            let mut k = n;
            loop {
                if k == 0 {
                    break 'all;
                }
                k -= 1;
                digit[k] += 1;
                if digit[k] < firsts[k].len() {
                    break;
                }
                digit[k] = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn sample_lex() -> Lexicon {
        Lexicon::parse(concat!(
            "ㄒㄧㄥ-ㄑㄧˊ 星期 -2.0\n",
            "ㄒㄧㄥ-ㄑㄧ 興起 -5.0\n",
            "ㄒㄧㄥˇ-ㄑㄧˇ 醒起 -6.0\n",
            "ㄒㄧˇ-ㄏㄨㄢ 喜歡 -1.5\n",
            "ㄒㄧˇ-ㄏㄨㄢ 喜歡 -4.0\n",
            "ㄒㄧˋ-ㄏㄠˋ 戲號 -3.0\n",
            "ㄒㄧㄥ-ㄏㄨㄛˇ 星火 -2.5\n",
            "ㄕˋ-ㄅㄨˊ-ㄕˋ 是不是 -1.2\n",
            "ㄙ-ㄅㄨˋ-ㄙ 思不思 -3.5\n",
            "ㄕˊ-ㄅㄚ-ㄙㄨㄟˋ 十八歲 -2.2\n",
            "ㄙˋ-ㄅㄞˇ-ㄕˊ 四百十 -2.2\n",
            "ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ 六字詞語測試 -1.8\n",
            "ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ-ㄅㄚ 七字詞語超長測 -0.5\n",
            "a 甲 -0.1\n",
            "ˊ 乙 -0.2\n",
            "ㄒㄧ-a 丙丁 -0.3\n",
        ))
        .unwrap()
    }

    fn reading_syls(lex: &Lexicon, r: usize) -> Vec<String> {
        let names = lex.syl_names();
        lex.key_of(r).iter().map(|id| names[id as usize].clone()).collect()
    }

    fn reading_top_word(lex: &Lexicon, r: usize) -> String {
        let syls = reading_syls(lex, r);
        lex.words_of(&syls)[0].0.to_string()
    }

    #[test]
    fn toneless_strips_one_mark() {
        assert_eq!(toneless("ㄒㄧㄥ"), "ㄒㄧㄥ");
        assert_eq!(toneless("ㄑㄧˊ"), "ㄑㄧ");
        assert_eq!(toneless("ㄉㄜ˙"), "ㄉㄜ");
    }

    #[test]
    fn has_toneless_checks_bopomofo_syllables() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        assert!(idx.has_toneless("ㄒㄧㄥ"));
        assert!(idx.has_toneless("ㄑㄧ"));
        assert!(idx.has_toneless("ㄒㄧ"));
        assert!(idx.has_toneless("ㄏㄨㄢ"));
        assert!(idx.has_toneless("ㄅㄚ"));
        // Toned form is not a toneless key; unknown syllables and non-Bopomofo keys are absent.
        assert!(!idx.has_toneless("ㄑㄧˊ"));
        assert!(!idx.has_toneless("ㄅㄩ"));
        assert!(!idx.has_toneless(""));
        assert!(!idx.has_toneless("a"));
        assert!(!idx.has_toneless("ˊ"));
    }

    #[test]
    fn matching_all_full_units() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        let res = idx.matching(&lex, &[Unit::Full("ㄒㄧㄥ".into()), Unit::Full("ㄑㄧ".into())], 10);
        let words: Vec<String> = res.iter().map(|&r| reading_top_word(&lex, r)).collect();
        assert_eq!(words, ["星期", "興起", "醒起"]);
        // A Full unit matches only the exact toneless syllable, not another syllable with the same initial.
        let res2 = idx.matching(&lex, &[Unit::Full("ㄒㄧ".into()), Unit::Full("ㄏㄨㄢ".into())], 10);
        let words2: Vec<String> = res2.iter().map(|&r| reading_top_word(&lex, r)).collect();
        assert_eq!(words2, ["喜歡"]);
    }

    #[test]
    fn matching_abbr_units_including_two_symbol_sets() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        let units = [
            Unit::Abbr(vec!['ㄙ', 'ㄕ']),
            Unit::Abbr(vec!['ㄅ']),
            Unit::Abbr(vec!['ㄙ', 'ㄕ']),
        ];
        let res = idx.matching(&lex, &units, 10);
        let words: Vec<String> = res.iter().map(|&r| reading_top_word(&lex, r)).collect();
        // Best-score-first across all four keys: -1.2 (是不是), -2.2 (四百十, 十八歲), -3.5 (思不思).
        assert_eq!(words[0], "是不是");
        assert_eq!(words[3], "思不思");
        assert_eq!(words.len(), 4);
        assert!(words.contains(&"四百十".to_string()) && words.contains(&"十八歲".to_string()));
        // Duplicate symbols inside an Abbr set do not produce duplicate readings.
        let dedup = idx.matching(
            &lex,
            &[Unit::Abbr(vec!['ㄕ', 'ㄕ']), Unit::Abbr(vec!['ㄅ']), Unit::Abbr(vec!['ㄕ'])],
            10,
        );
        let dedup_words: Vec<String> = dedup.iter().map(|&r| reading_top_word(&lex, r)).collect();
        assert_eq!(dedup_words, ["是不是"]);
        // Empty Abbr set matches nothing.
        assert!(idx.matching(&lex, &[Unit::Abbr(vec![])], 10).is_empty());
    }

    #[test]
    fn matching_mixed_full_and_abbr() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        let res = idx.matching(&lex, &[Unit::Full("ㄒㄧ".into()), Unit::Abbr(vec!['ㄏ'])], 10);
        let words: Vec<String> = res.iter().map(|&r| reading_top_word(&lex, r)).collect();
        // 喜歡 (-1.5) and 戲號 (-3.0) match; 星火 (ㄒㄧㄥ-ㄏㄨㄛˇ, -2.5) is filtered out by Full("ㄒㄧ").
        assert_eq!(words, ["喜歡", "戲號"]);
    }

    #[test]
    fn matching_best_score_order_and_ties() {
        let lex = Lexicon::parse(concat!(
            "ㄅㄚ-ㄅㄚ 甲乙 -2.0\n",
            "ㄅㄚ-ㄅㄚ 丙丁 -1.0\n",
            "ㄅㄚˊ-ㄅㄚˊ 戊己 -1.0\n",
            "ㄅㄚˇ-ㄅㄚˇ 庚辛 -3.0\n",
            "ㄅㄚˋ-ㄅㄚˋ 壬癸 -0.5\n",
        ))
        .unwrap();
        let idx = PatternIndex::new(&lex);
        let res = idx.matching(&lex, &[Unit::Full("ㄅㄚ".into()), Unit::Full("ㄅㄚ".into())], 10);
        assert_eq!(res.len(), 4);
        // Scores: -0.5 (ㄅㄚˋ-ㄅㄚˋ), -1.0 (ㄅㄚ-ㄅㄚ and ㄅㄚˊ-ㄅㄚˊ, tied -> reading index order), -3.0 (ㄅㄚˇ-ㄅㄚˇ).
        assert_eq!(reading_top_word(&lex, res[0]), "壬癸");
        assert!(res[1] < res[2], "ties within a key keep reading order: {res:?}");
        assert_eq!(reading_top_word(&lex, res[3]), "庚辛");
    }

    #[test]
    fn matching_respects_cap() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        let full_units = [Unit::Full("ㄒㄧㄥ".into()), Unit::Full("ㄑㄧ".into())];
        assert!(idx.matching(&lex, &full_units, 0).is_empty());
        let top1 = idx.matching(&lex, &full_units, 1);
        assert_eq!(top1.iter().map(|&r| reading_top_word(&lex, r)).collect::<Vec<_>>(), ["星期"]);
        let top2 = idx.matching(&lex, &full_units, 2);
        assert_eq!(top2.iter().map(|&r| reading_top_word(&lex, r)).collect::<Vec<_>>(), ["星期", "興起"]);

        // Cap across multiple cartesian keys keeps the global top `cap`.
        let abbr_units = [
            Unit::Abbr(vec!['ㄙ', 'ㄕ']),
            Unit::Abbr(vec!['ㄅ']),
            Unit::Abbr(vec!['ㄙ', 'ㄕ']),
        ];
        let abbr_top2 = idx.matching(&lex, &abbr_units, 2);
        assert_eq!(abbr_top2.len(), 2);
        assert_eq!(reading_top_word(&lex, abbr_top2[0]), "是不是");
        assert!(["四百十", "十八歲"].contains(&reading_top_word(&lex, abbr_top2[1]).as_str()));
    }

    #[test]
    fn matching_empty_unknown_full_and_overlong() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        // Empty units.
        assert!(idx.matching(&lex, &[], 10).is_empty());
        // Full unit that is no known toneless syllable.
        assert!(idx.matching(&lex, &[Unit::Full("ㄅㄩ".into())], 10).is_empty());
        assert!(idx.matching(&lex, &[Unit::Full("ㄒㄧㄥ".into()), Unit::Full("ㄅㄩ".into())], 10).is_empty());
        // Length == MAX_PATTERN_LEN (6) is indexed and found.
        let six: Vec<Unit> = (0..MAX_PATTERN_LEN).map(|_| Unit::Full("ㄅㄚ".into())).collect();
        let res6 = idx.matching(&lex, &six, 10);
        assert_eq!(res6.iter().map(|&r| reading_top_word(&lex, r)).collect::<Vec<_>>(), ["六字詞語測試"]);
        // Length > MAX_PATTERN_LEN (7) is not indexed and returns empty.
        assert!(idx.toneless_keys.iter().all(|k| (k.len as usize) <= MAX_PATTERN_LEN));
        let seven: Vec<Unit> = (0..=MAX_PATTERN_LEN).map(|_| Unit::Full("ㄅㄚ".into())).collect();
        assert!(idx.matching(&lex, &seven, 10).is_empty());
        // Readings containing non-Bopomofo syllables are skipped.
        assert!(idx.matching(&lex, &[Unit::Full("ㄒㄧ".into()), Unit::Abbr(vec!['a'])], 10).is_empty());
    }

    #[test]
    fn matching_any_of_applies_member_penalties() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        let any = |m: &[(&str, f64)]| Unit::AnyOf(m.iter().map(|(t, p)| (t.to_string(), *p)).collect());
        // ㄒㄧ exact, ㄒㄧㄥ as a typo alternative: 喜歡 (-1.5, pen 0) before 星火 (-2.5, pen 1) is out (ㄏㄨㄛ is not ㄏㄨㄢ).
        let units = [any(&[("ㄒㄧ", 0.0), ("ㄒㄧㄥ", 1.0)]), Unit::Abbr(vec!['ㄏ'])];
        let res = idx.matching_scored(&lex, &units, 10);
        let got: Vec<(String, f64)> = res.iter().map(|&(r, p)| (reading_top_word(&lex, r), p)).collect();
        // Adjusted: 喜歡 -1.5, 戲號 -3.0, 星火 -2.5 - 1.0 = -3.5.
        assert_eq!(got, [("喜歡".to_string(), 0.0), ("戲號".to_string(), 0.0), ("星火".to_string(), 1.0)]);
        // Every reading of ㄒㄧㄥ takes the member's penalty; the order among them is unchanged.
        let units = [any(&[("ㄒㄧ", 0.0), ("ㄒㄧㄥ", 3.0)]), any(&[("ㄑㄧ", 0.0)])];
        let words: Vec<String> = idx.matching(&lex, &units, 10).iter().map(|&r| reading_top_word(&lex, r)).collect();
        assert_eq!(words, ["星期", "興起", "醒起"]);
        let res = idx.matching_scored(&lex, &units, 10);
        assert!(res.iter().all(|&(_, p)| p == 3.0));
        // Unknown members are ignored; a set with no known member matches nothing; a repeated member keeps its smallest penalty.
        assert!(idx.matching(&lex, &[any(&[("ㄅㄩ", 0.0)])], 10).is_empty());
        assert!(idx.matching(&lex, &[any(&[])], 10).is_empty());
        let units = [any(&[("ㄅㄩ", 0.0), ("ㄒㄧㄥ", 2.0), ("ㄒㄧㄥ", 0.5)]), Unit::Full("ㄑㄧ".into())];
        let res = idx.matching_scored(&lex, &units, 10);
        assert_eq!(res.len(), 3);
        assert!(res.iter().all(|&(_, p)| p == 0.5));
    }

    #[test]
    fn matching_any_of_across_first_symbols_and_cap() {
        let lex = sample_lex();
        let idx = PatternIndex::new(&lex);
        // ㄙ and ㄕ members (a z/zh-style typo set) reach both buckets; the penalty decides the order.
        let s_or_sh = Unit::AnyOf(vec![("ㄙ".into(), 0.0), ("ㄕ".into(), 1.0)]);
        let units = [s_or_sh.clone(), Unit::Abbr(vec!['ㄅ']), s_or_sh];
        let res = idx.matching_scored(&lex, &units, 10);
        let got: Vec<(String, f64)> = res.iter().map(|&(r, p)| (reading_top_word(&lex, r), p)).collect();
        // 是不是 -1.2 - 2 = -3.2, 思不思 -3.5, 十八歲 does not match (ㄙㄨㄟ is not ㄙ), 四百十 -2.2 - 1 = -3.2.
        assert_eq!(got.len(), 3);
        assert_eq!(got[2], ("思不思".to_string(), 0.0));
        assert!(got[..2].contains(&("是不是".to_string(), 2.0)) && got[..2].contains(&("四百十".to_string(), 1.0)));
        let top1 = idx.matching_scored(&lex, &units, 1);
        assert_eq!(top1.len(), 1);
        // The key product is capped.
        let wide = Unit::AnyOf(vec![("ㄅㄚ".into(), 0.0), ("ㄒㄧ".into(), 0.1), ("ㄕ".into(), 0.1)]);
        let many: Vec<Unit> = (0..MAX_PATTERN_LEN).map(|_| wide.clone()).collect();
        let res = idx.matching(&lex, &many, 10);
        // 3^6 = 729 keys > MAX_KEYS, but the all-first-member key (ㄅ x 6) is visited first.
        assert_eq!(res.iter().map(|&r| reading_top_word(&lex, r)).collect::<Vec<_>>(), ["六字詞語測試"]);
    }

    #[test]
    fn real_lexicon_xingqi_and_shibushi() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        if !dir.join("bopomola-data.txt").exists() && !dir.join("lexicon-core.sjlx").exists() {
            return;
        }
        let lex = crate::engine::load_lexicon(&dir).expect("load real lexicon");
        let idx = PatternIndex::new(&lex);
        let reading_has_word = |r: usize, want: &str| -> bool {
            let names = lex.syl_names();
            let syls: Vec<String> = lex.key_of(r).iter().map(|id| names[id as usize].clone()).collect();
            lex.words_of(&syls).iter().any(|(w, _)| *w == want)
        };

        let xq = idx.matching(&lex, &[Unit::Full("ㄒㄧㄥ".into()), Unit::Full("ㄑㄧ".into())], 32);
        assert!(xq.iter().any(|&r| reading_has_word(r, "星期")), "星期 not found in {xq:?}");

        let sbs = idx.matching(
            &lex,
            &[Unit::Abbr(vec!['ㄕ', 'ㄙ']), Unit::Abbr(vec!['ㄅ']), Unit::Abbr(vec!['ㄕ', 'ㄙ'])],
            128,
        );
        assert!(sbs.iter().any(|&r| reading_has_word(r, "是不是")), "是不是 not found in {sbs:?}");
    }

    #[test]
    fn sym_id_handles_standalone_tones_without_underflow_and_unit_debug_redacts() {
        for tone in TONE_MARKS {
            assert_eq!(sym_id(tone), None, "tone {tone} must not underflow");
        }
        assert_eq!(sym_id('ㄅ'), Some(0));
        assert_eq!(sym_id('ㄩ'), Some(36));
        assert_eq!(sym_id('a'), None);
        let lex = Lexicon::parse("ˇ 聲調 -1.0\nˊ 二聲 -1.0\nㄅㄚ 八 -1.0\n").unwrap();
        let idx = PatternIndex::new(&lex);
        assert!(idx.has_toneless("ㄅㄚ"));
        assert!(!idx.has_toneless("ˇ"));
        // Unit::Debug never leaks readings.
        let full = format!("{:?}", Unit::Full("ㄒㄧㄥ".into()));
        let abbr = format!("{:?}", Unit::Abbr(vec!['ㄙ', 'ㄕ']));
        let any = format!("{:?}", Unit::AnyOf(vec![("ㄇㄧㄣ".into(), 0.0), ("ㄇㄧㄥ".into(), 1.5)]));
        assert!(!full.contains("ㄒㄧㄥ"), "Unit::Full leaked reading: {full}");
        assert!(!abbr.contains('ㄙ') && !abbr.contains('ㄕ'), "Unit::Abbr leaked symbol: {abbr}");
        assert!(!any.contains("ㄇㄧㄣ") && !any.contains("ㄇㄧㄥ"), "Unit::AnyOf leaked reading: {any}");
    }

    #[test]
    fn pattern_index_rejects_mismatched_lexicon() {
        let lex_a = Lexicon::parse("ㄋㄧˇ 你 -1.0\n").unwrap();
        let lex_b = Lexicon::parse("ㄏㄠˇ 好 -1.0\n").unwrap();
        let idx_a = PatternIndex::new(&lex_a);
        assert_eq!(idx_a.matching(&lex_a, &[Unit::Full("ㄋㄧ".into())], 10).len(), 1);
        assert!(idx_a.matching(&lex_b, &[Unit::Full("ㄋㄧ".into())], 10).is_empty());
        assert!(idx_a.matching_scored(&lex_b, &[Unit::Full("ㄋㄧ".into())], 10).is_empty());
    }

    #[test]
    fn exact_and_abbr_keys_precede_tolerant_under_max_keys_cap() {
        // Reproduces s'si'si'si'si'e where total cartesian product is 2 * 2^4 * 5 = 160 > MAX_KEYS (64):
        // the exact key [ㄕ, ㄙ, ㄙ, ㄙ, ㄙ, ㄜ] must be visited before tolerant alternatives consume the 64-key budget.
        let lex = Lexicon::parse(concat!(
            "ㄕˋ-ㄙ-ㄙ-ㄙ-ㄙ-ㄜˋ 目標六字測試 -1.0\n",
            "ㄙ-ㄙ-ㄙ-ㄙ-ㄙ-ㄜ 另一六字測試 -2.0\n",
            "ㄕ 師 -1.0\n",
            "ㄙ 斯 -1.0\n",
            "ㄜ 額 -1.0\n",
            "ㄅㄚ 八 -1.0\n",
            "ㄆㄚ 趴 -1.0\n",
            "ㄇㄚ 媽 -1.0\n",
            "ㄈㄚ 發 -1.0\n",
        ))
        .unwrap();
        let idx = PatternIndex::new(&lex);
        let mid = Unit::AnyOf(vec![("ㄙ".into(), 0.0), ("ㄕ".into(), 2.75)]);
        let tail = Unit::AnyOf(vec![
            ("ㄜ".into(), 0.0),
            ("ㄅㄚ".into(), 2.5),
            ("ㄆㄚ".into(), 2.5),
            ("ㄇㄚ".into(), 2.5),
            ("ㄈㄚ".into(), 2.5),
        ]);
        let units = [Unit::Abbr(vec!['ㄙ', 'ㄕ']), mid.clone(), mid.clone(), mid.clone(), mid, tail];
        let keys = idx.pattern_keys(&units);
        assert_eq!(keys.len(), MAX_KEYS);
        assert!(keys.contains(&vec!['ㄕ', 'ㄙ', 'ㄙ', 'ㄙ', 'ㄙ', 'ㄜ']), "exact abbr+primary key missing from pattern_keys");
        let hits = idx.matching_scored(&lex, &units, 10);
        let words: Vec<String> = hits.iter().map(|&(r, _)| reading_top_word(&lex, r)).collect();
        assert!(words.contains(&"目標六字測試".to_string()), "exact match dropped by MAX_KEYS cap: {words:?}");
    }
}
