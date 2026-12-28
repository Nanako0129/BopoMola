//! Data-driven Double Pinyin (`Layout::Flypy`, C ABI `layout = 2`) phonology engine,
//! built-in Microsoft Double Pinyin (`0`) and GB/T 34947-2017 (`1`) schemes, clean-room
//! multi-format custom scheme import, greedy 2-key segmentation, scheme-independent
//! `TonelessIndex`, and per-engine `FirstKeyBodies`.
//!
//! R2 (docs/spec/privacy.md): `FlySeg`, `FlypyDecodedSlice`, `FlypyCompletion`, and
//! `ShuangpinScheme` never derive `Debug` or format user keystrokes into errors/logs.

mod import_ini;
mod import_json;
mod import_rime;
mod pikevm;
pub mod pinyin_table;
mod scheme;

pub use scheme::{
    SchemeError, ShuangpinScheme, MAX_BODIES_PER_PAIR, MAX_PAIRS, SCHEME_ID_GB, SCHEME_ID_MICROSOFT,
    SCHEME_MAX_BYTES, SCHEME_MAX_LINES, SCHEME_MAX_LINE_BYTES,
};

use std::collections::HashMap;

use crate::{fuzzy, Lexicon};

/// Maximum body-ID combinations expanded in any single `TonelessIndex` span / trailing / fuzzy loop.
pub const MAX_COMBOS: usize = 256;

/// Mandarin Bopomofo tone marks stripped to obtain a toneless syllable body.
const TONE_MARKS: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// Strips Mandarin tone marks from a lexicon syllable (e.g. `"ㄏㄠˇ"` -> `"ㄏㄠ"`).
#[inline]
pub fn strip_tone(syl: &str) -> &str {
    syl.trim_matches(TONE_MARKS)
}

/// One parsed element of an unconfirmed Double Pinyin buffer.
/// R2: holds user keystrokes, so never derives `Debug`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FlySeg {
    /// Complete 2-key Double Pinyin syllable, e.g. `ni` -> `["ㄋㄧ"]` or `oe` -> `["ㄜ", "ㄝ"]`.
    Full {
        first: char,
        second: char,
        bodies: [&'static str; MAX_BODIES_PER_PAIR],
        body_len: u8,
    },
    /// Trailing single consonant key waiting for its final (`n` -> `"ㄋ"`).
    Initial { key: char, initial: &'static str },
    /// Trailing single zero-initial key (e.g. `o`, `y`, `w` in Microsoft; `a`, `y`, `w` in GB/T) waiting for its second key.
    ZeroStart { key: char },
    /// Invalid pair or trailing key that does not form a valid syllable under the active scheme.
    Raw { first: char, second: Option<char> },
}

impl FlySeg {
    /// Number of ASCII keys consumed by this segment (1 or 2).
    #[inline]
    pub fn len_keys(&self) -> usize {
        match self {
            Self::Full { .. } | Self::Raw { second: Some(_), .. } => 2,
            Self::Initial { .. } | Self::ZeroStart { .. } | Self::Raw { second: None, .. } => 1,
        }
    }

    #[inline]
    pub fn first_key(&self) -> char {
        match *self {
            Self::Full { first, .. } | Self::Raw { first, .. } => first,
            Self::Initial { key, .. } | Self::ZeroStart { key } => key,
        }
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full { .. })
    }

    #[inline]
    pub fn bodies(&self) -> &[&'static str] {
        match self {
            Self::Full { bodies, body_len, .. } => &bodies[..*body_len as usize],
            _ => &[],
        }
    }

    pub fn push_raw_to(&self, out: &mut String) {
        match *self {
            Self::Full { first, second, .. } => {
                out.push(first);
                out.push(second);
            }
            Self::Initial { key, .. } | Self::ZeroStart { key } => out.push(key),
            Self::Raw { first, second } => {
                out.push(first);
                if let Some(s) = second {
                    out.push(s);
                }
            }
        }
    }
}

/// Greedy left-to-right 2-key Double Pinyin segmentation using `scheme`.
pub fn segment_with(scheme: &ShuangpinScheme, buf: &str) -> Vec<FlySeg> {
    let chars: Vec<char> = buf.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut out = Vec::with_capacity(chars.len().div_ceil(2));
    let mut i = 0;
    while i < chars.len() {
        let a = chars[i];
        if i + 1 < chars.len() {
            let b = chars[i + 1];
            if let Some(slice) = scheme.parse_syllable(a, b) {
                let mut bodies = ["", ""];
                let len = slice.len().min(MAX_BODIES_PER_PAIR);
                bodies[..len].copy_from_slice(&slice[..len]);
                out.push(FlySeg::Full { first: a, second: b, bodies, body_len: len as u8 });
            } else {
                out.push(FlySeg::Raw { first: a, second: Some(b) });
            }
            i += 2;
        } else {
            if let Some(initial) = scheme.initial_bopo(a) {
                out.push(FlySeg::Initial { key: a, initial });
            } else if scheme.is_zero_start(a) {
                out.push(FlySeg::ZeroStart { key: a });
            } else {
                out.push(FlySeg::Raw { first: a, second: None });
            }
            i += 1;
        }
    }
    out
}

/// Convenience helper segmenting with the default built-in Microsoft Double Pinyin scheme (`0`).
pub fn segment(buf: &str) -> Vec<FlySeg> {
    segment_with(&ShuangpinScheme::builtin_microsoft(), buf)
}

/// Leading count of complete 2-key syllables before any incomplete or invalid segment.
pub fn valid_prefix_len(segs: &[FlySeg]) -> usize {
    segs.iter().take_while(|s| s.is_full()).count()
}

/// Per-engine table mapping each first key `'a'..='z'` to every sorted lexicon `body_id`
/// reachable via `scheme.parse_syllable(key, second)` across all 27 second keys (`'a'..='z'` + `';'`).
pub struct FirstKeyBodies {
    keys: [Vec<u32>; 26],
}

impl FirstKeyBodies {
    /// Builds the per-engine `FirstKeyBodies` table for `(tl, scheme)`.
    pub fn build(tl: &TonelessIndex, scheme: &ShuangpinScheme) -> Self {
        let keys = std::array::from_fn(|idx| {
            let first = (b'a' + idx as u8) as char;
            let mut ids = Vec::new();
            for second in ('a'..='z').chain(std::iter::once(';')) {
                if let Some(bodies) = scheme.parse_syllable(first, second) {
                    for &b in bodies {
                        if let Some(id) = tl.body_id(b) {
                            ids.push(id);
                        }
                    }
                }
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        });
        Self { keys }
    }

    #[inline]
    pub fn get(&self, key: char) -> &[u32] {
        let lower = key.to_ascii_lowercase();
        if !lower.is_ascii_lowercase() {
            return &[];
        }
        &self.keys[(lower as u8 - b'a') as usize]
    }
}

/// Compact reading reference inside `TonelessIndex`: bit 31 separates colloquial readings
/// from standard core/layer readings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TonelessSourceId(u32);

const COLLOQ_FLAG: u32 = 1 << 31;

impl TonelessSourceId {
    #[inline]
    pub fn new(id: usize, colloq: bool) -> Self {
        debug_assert!(id < COLLOQ_FLAG as usize);
        Self((id as u32) | if colloq { COLLOQ_FLAG } else { 0 })
    }
    #[inline]
    pub fn id(self) -> usize {
        (self.0 & !COLLOQ_FLAG) as usize
    }
    #[inline]
    pub fn is_colloq(self) -> bool {
        (self.0 & COLLOQ_FLAG) != 0
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Bucket {
    key_off: u32,
    key_len: u32,
    reading_off: u32,
    reading_len: u32,
}

/// One reading while the index is built: where its body ids are.
struct Row {
    off: u32,
    len: u32,
    sid: TonelessSourceId,
}

/// Lazy, scheme-independent CSR index mapping toneless Bopomofo body sequences to every matching
/// toned `Lexicon` reading (plus fuzzy-sound body equivalents). Shared safely across engines
/// using different Double Pinyin schemes via `Arc<Lexicon>`.
#[cfg_attr(test, derive(PartialEq))]
pub struct TonelessIndex {
    body_names: Vec<String>,
    body_map: HashMap<String, u32>,
    syl_to_body: Vec<u32>,
    key_pool: Vec<u32>,
    buckets: Vec<Bucket>,
    readings: Vec<TonelessSourceId>,
    max_std_len: usize,
    max_any_len: usize,
    /// Per fuzzy-sound mask `1..16`, lists the other lexicon `body_id`s equivalent under `FUZZY_PAIRS`.
    fuzzy_alts: [HashMap<u32, Vec<u32>>; 16],
}

fn fuzzy_canonical(body: &str, mask: u32) -> String {
    let mut out = String::with_capacity(body.len());
    for c in body.chars() {
        let mapped = (0..4)
            .find(|&bit| mask & (1 << bit) != 0 && fuzzy::FUZZY_PAIRS[bit].1 == c)
            .map_or(c, |bit| fuzzy::FUZZY_PAIRS[bit].0);
        out.push(mapped);
    }
    out
}

impl TonelessIndex {
    const MAX_COMBO_PROBES: usize = MAX_COMBOS * 32;

    /// Builds the scheme-independent toneless index from `lex`. Called once lazily on first lookup.
    pub fn build(lex: &Lexicon) -> Self {
        #[cfg(test)]
        lex.table_builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut body_names: Vec<String> = Vec::new();
        let mut body_map: HashMap<String, u32> = HashMap::new();
        let mut intern_body = |b: &str| -> u32 {
            if let Some(&id) = body_map.get(b) {
                return id;
            }
            let id = u32::try_from(body_names.len()).expect("toneless body count fits u32");
            body_names.push(b.to_string());
            body_map.insert(b.to_string(), id);
            id
        };

        let syl_names = lex.syl_names();
        let mut syl_to_body = Vec::with_capacity(syl_names.len());
        for s in syl_names {
            syl_to_body.push(intern_body(strip_tone(s)));
        }
        // Every reading's body ids in one list, and a row for where each reading's are; the rows are then sorted by them. A map with two vectors per key
        // would do the same with a million small objects, whose pages the allocator keeps resident after they are freed: tens of MiB for as long as the
        // process lives, from the first time an engine switches to Double Pinyin.
        // Read through the load view, not the block cache, which a layout switch would otherwise fill with the lexicon's keys (docs/spec/decoder.md §3.5).
        let lv = lex.startup_view();
        let (n_readings, n_colloq) = (lex.n_readings(), lex.n_colloq());
        // Room for four syllables a colloquial reading: few are longer.
        let mut ids: Vec<u32> = Vec::with_capacity((0..n_readings).map(|r| lv.key_of(r).len()).sum::<usize>() + 4 * n_colloq);
        let mut rows: Vec<Row> = Vec::with_capacity(n_readings + n_colloq);
        let row = |ids: &[u32], from: usize, sid: TonelessSourceId| Row {
            off: u32::try_from(from).expect("toneless key pool fits u32"),
            len: u32::try_from(ids.len() - from).expect("reading length fits u32"),
            sid,
        };
        for r in 0..n_readings {
            let from = ids.len();
            ids.extend(lv.key_of(r).iter().map(|sid| syl_to_body[sid as usize]));
            rows.push(row(&ids, from, TonelessSourceId::new(r, false)));
        }
        drop(lv);
        let mut max_colloq_len = 0usize;
        for c in 0..n_colloq {
            let (syls, _) = lex.colloq_entry(c);
            max_colloq_len = max_colloq_len.max(syls.len());
            let from = ids.len();
            ids.extend(syls.iter().map(|s| intern_body(strip_tone(s))));
            rows.push(row(&ids, from, TonelessSourceId::new(c, true)));
        }
        let max_std_len = lex.max_len;
        let max_any_len = max_std_len.max(max_colloq_len);
        let key = |r: &Row| &ids[r.off as usize..][..r.len as usize];
        // The readings of one key by their numbers, the colloquial ones (the high bit) last.
        rows.sort_unstable_by(|a, b| key(a).cmp(key(b)).then_with(|| a.sid.0.cmp(&b.sid.0)));

        // Counted first, so that nothing below grows.
        let starts = |i: usize| i == 0 || key(&rows[i - 1]) != key(&rows[i]);
        let (n_keys, n_ids) = (0..rows.len()).filter(|&i| starts(i)).fold((0, 0), |(n, ids), i| (n + 1, ids + rows[i].len as usize));
        let mut key_pool: Vec<u32> = Vec::with_capacity(n_ids);
        let mut buckets: Vec<Bucket> = Vec::with_capacity(n_keys);
        let mut readings: Vec<TonelessSourceId> = Vec::with_capacity(rows.len());
        for (i, r) in rows.iter().enumerate() {
            if starts(i) {
                buckets.push(Bucket { key_off: key_pool.len() as u32, key_len: r.len, reading_off: i as u32, reading_len: 0 });
                key_pool.extend_from_slice(key(r));
            }
            buckets.last_mut().expect("the first row starts a key").reading_len += 1;
            readings.push(r.sid);
        }

        let mut fuzzy_alts: [HashMap<u32, Vec<u32>>; 16] = std::array::from_fn(|_| HashMap::new());
        for (mask_idx, table) in fuzzy_alts.iter_mut().enumerate().skip(1) {
            let mask = mask_idx as u32;
            let mut classes: HashMap<String, Vec<u32>> = HashMap::new();
            for (id, name) in body_names.iter().enumerate() {
                classes.entry(fuzzy_canonical(name, mask)).or_default().push(id as u32);
            }
            for members in classes.into_values() {
                if members.len() < 2 {
                    continue;
                }
                for &id in &members {
                    let alts: Vec<u32> = members.iter().copied().filter(|&m| m != id).collect();
                    table.insert(id, alts);
                }
            }
        }

        TonelessIndex {
            body_names,
            body_map,
            syl_to_body,
            key_pool,
            buckets,
            readings,
            max_std_len,
            max_any_len,
            fuzzy_alts,
        }
    }

    /// The build before the flat list, a map from key to readings: what `build` must equal, field by field (`tests`).
    #[cfg(test)]
    fn build_grouped(lex: &Lexicon) -> Self {
        let mut body_names: Vec<String> = Vec::new();
        let mut body_map: HashMap<String, u32> = HashMap::new();
        let mut intern_body = |b: &str| -> u32 {
            if let Some(&id) = body_map.get(b) {
                return id;
            }
            let id = u32::try_from(body_names.len()).expect("toneless body count fits u32");
            body_names.push(b.to_string());
            body_map.insert(b.to_string(), id);
            id
        };

        let syl_names = lex.syl_names();
        let mut syl_to_body = Vec::with_capacity(syl_names.len());
        for s in syl_names {
            syl_to_body.push(intern_body(strip_tone(s)));
        }
        let n_colloq = lex.n_colloq();
        let mut colloq_keys: Vec<(Vec<u32>, TonelessSourceId)> = Vec::with_capacity(n_colloq);
        let mut max_colloq_len = 0usize;
        for c in 0..n_colloq {
            let (syls, _) = lex.colloq_entry(c);
            max_colloq_len = max_colloq_len.max(syls.len());
            let mut body_ids = Vec::with_capacity(syls.len());
            for s in &syls {
                body_ids.push(intern_body(strip_tone(s)));
            }
            colloq_keys.push((body_ids, TonelessSourceId::new(c, true)));
        }
        let max_std_len = lex.max_len;
        let max_any_len = max_std_len.max(max_colloq_len);

        let n_readings = lex.n_readings();
        let mut grouped: std::collections::BTreeMap<Vec<u32>, Vec<TonelessSourceId>> = std::collections::BTreeMap::new();
        for r in 0..n_readings {
            let mut body_ids = Vec::with_capacity(lex.key_of(r).len());
            for sid in lex.key_of(r).iter() {
                body_ids.push(syl_to_body[sid as usize]);
            }
            grouped.entry(body_ids).or_default().push(TonelessSourceId::new(r, false));
        }
        for (body_ids, sid) in colloq_keys {
            grouped.entry(body_ids).or_default().push(sid);
        }

        let mut key_pool = Vec::new();
        let mut buckets = Vec::with_capacity(grouped.len());
        let mut readings = Vec::new();
        for (k, rids) in grouped {
            let key_off = u32::try_from(key_pool.len()).expect("toneless key pool fits u32");
            let key_len = u32::try_from(k.len()).expect("reading length fits u32");
            key_pool.extend_from_slice(&k);
            let reading_off = u32::try_from(readings.len()).expect("toneless reading list fits u32");
            let reading_len = u32::try_from(rids.len()).expect("toneless bucket count fits u32");
            readings.extend_from_slice(&rids);
            buckets.push(Bucket { key_off, key_len, reading_off, reading_len });
        }

        let mut fuzzy_alts: [HashMap<u32, Vec<u32>>; 16] = std::array::from_fn(|_| HashMap::new());
        for (mask_idx, table) in fuzzy_alts.iter_mut().enumerate().skip(1) {
            let mask = mask_idx as u32;
            let mut classes: HashMap<String, Vec<u32>> = HashMap::new();
            for (id, name) in body_names.iter().enumerate() {
                classes.entry(fuzzy_canonical(name, mask)).or_default().push(id as u32);
            }
            for members in classes.into_values() {
                if members.len() < 2 {
                    continue;
                }
                for &id in &members {
                    let alts: Vec<u32> = members.iter().copied().filter(|&m| m != id).collect();
                    table.insert(id, alts);
                }
            }
        }

        TonelessIndex {
            body_names,
            body_map,
            syl_to_body,
            key_pool,
            buckets,
            readings,
            max_std_len,
            max_any_len,
            fuzzy_alts,
        }
    }

    #[inline]
    pub fn max_len(&self, colloq: bool) -> usize {
        if colloq {
            self.max_any_len
        } else {
            self.max_std_len
        }
    }

    #[inline]
    pub fn body_id(&self, body: &str) -> Option<u32> {
        self.body_map.get(body).copied()
    }

    #[inline]
    pub fn body_name(&self, id: u32) -> &str {
        &self.body_names[id as usize]
    }

    #[inline]
    pub fn syl_body(&self, syl_id: usize) -> Option<u32> {
        self.syl_to_body.get(syl_id).copied()
    }

    #[inline]
    fn bucket_key(&self, b: &Bucket) -> &[u32] {
        let s = b.key_off as usize;
        &self.key_pool[s..s + b.key_len as usize]
    }

    /// Iterates every indexed bucket whose key begins with `prefix`, in sorted key order.
    pub fn find_prefix_buckets<'a>(&'a self, prefix: &'a [u32]) -> impl Iterator<Item = (&'a [u32], &'a [TonelessSourceId])> {
        let i = if prefix.is_empty() {
            0
        } else {
            self.buckets.partition_point(|b| self.bucket_key(b) < prefix)
        };
        self.buckets[i..].iter().map_while(move |b| {
            let key = self.bucket_key(b);
            key.starts_with(prefix).then(|| {
                let s = b.reading_off as usize;
                (key, &self.readings[s..s + b.reading_len as usize])
            })
        })
    }

    /// Returns whether any indexed bucket key begins with `prefix`.
    pub fn has_prefix(&self, prefix: &[u32]) -> bool {
        if prefix.is_empty() {
            return !self.buckets.is_empty();
        }
        let i = self.buckets.partition_point(|b| self.bucket_key(b) < prefix);
        self.buckets.get(i).is_some_and(|b| self.bucket_key(b).starts_with(prefix))
    }

    /// Returns every lexicon reading matching the toneless `body_ids` sequence.
    pub fn find_exact(&self, body_ids: &[u32]) -> &[TonelessSourceId] {
        let Ok(i) = self.buckets.binary_search_by(|b| self.bucket_key(b).cmp(body_ids)) else {
            return &[];
        };
        let b = &self.buckets[i];
        let s = b.reading_off as usize;
        &self.readings[s..s + b.reading_len as usize]
    }

    /// Fuzzy-sound body alternatives of `body_id` under bits 0..3 (`fuzzy::FUZZY_SOUND`).
    #[inline]
    pub fn fuzzy_body_alts(&self, body_id: u32, sound_mask: u32) -> &[u32] {
        let idx = (sound_mask & fuzzy::FUZZY_SOUND) as usize;
        if idx == 0 {
            return &[];
        }
        self.fuzzy_alts[idx].get(&body_id).map_or(&[], Vec::as_slice)
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs_combos(
        &self,
        per_seg: &[Vec<u32>],
        step: usize,
        lo: usize,
        hi: usize,
        exact_last: bool,
        scratch: &mut Vec<u32>,
        out: &mut Vec<Vec<u32>>,
        probes: &mut usize,
    ) {
        if out.len() >= MAX_COMBOS || *probes >= Self::MAX_COMBO_PROBES || lo >= hi {
            return;
        }
        let start = if self.buckets[lo].key_len as usize == step {
            lo + 1
        } else {
            lo
        };
        if start >= hi {
            return;
        }
        let last = per_seg.len() - 1;
        for &id in &per_seg[step] {
            if out.len() >= MAX_COMBOS || *probes >= Self::MAX_COMBO_PROBES {
                break;
            }
            *probes += 1;
            let sub_lo = start + self.buckets[start..hi].partition_point(|b| self.bucket_key(b)[step] < id);
            let sub_hi = sub_lo + self.buckets[sub_lo..hi].partition_point(|b| self.bucket_key(b)[step] <= id);
            if sub_lo >= sub_hi {
                continue;
            }
            scratch.push(id);
            if step == last {
                if !exact_last || self.buckets[sub_lo].key_len as usize == per_seg.len() {
                    out.push(scratch.clone());
                }
            } else {
                self.dfs_combos(per_seg, step + 1, sub_lo, sub_hi, exact_last, scratch, out, probes);
            }
            scratch.pop();
        }
    }

    fn segs_to_body_ids(&self, segs: &[FlySeg], extra_cap: usize) -> Option<Vec<Vec<u32>>> {
        let mut per_seg: Vec<Vec<u32>> = Vec::with_capacity(segs.len() + extra_cap);
        for seg in segs {
            let bodies = seg.bodies();
            let mut ids = Vec::with_capacity(bodies.len());
            for &b in bodies {
                if let Some(id) = self.body_id(b) {
                    ids.push(id);
                }
            }
            if ids.is_empty() {
                return None;
            }
            per_seg.push(ids);
        }
        Some(per_seg)
    }

    fn span_combos_with(&self, segs: &[FlySeg], exact_last: bool) -> Vec<Vec<u32>> {
        if segs.is_empty() || u32::try_from(segs.len()).is_err() {
            return Vec::new();
        }
        let Some(per_seg) = self.segs_to_body_ids(segs, 0) else {
            return Vec::new();
        };
        if per_seg.iter().all(|v| v.len() == 1) {
            let single: Vec<u32> = per_seg.into_iter().map(|v| v[0]).collect();
            let keep = if exact_last { !self.find_exact(&single).is_empty() } else { self.has_prefix(&single) };
            return if keep { vec![single] } else { Vec::new() };
        }
        let mut out = Vec::new();
        let mut scratch = Vec::with_capacity(segs.len());
        let mut probes = 0usize;
        self.dfs_combos(&per_seg, 0, 0, self.buckets.len(), exact_last, &mut scratch, &mut out, &mut probes);
        out
    }

    /// Converts a sequence of `Full` Flypy segments into every indexed lexicon `body_id` combination
    /// (capped at `MAX_COMBOS = 256`), pruning incompatible prefixes before capping matches.
    pub fn span_body_combos(&self, segs: &[FlySeg]) -> Vec<Vec<u32>> {
        self.span_combos_with(segs, true)
    }

    /// Converts a sequence of `Full` Flypy segments into every `body_id` prefix present in the index
    /// (capped at `MAX_COMBOS = 256`, allowing prefixes that only exist inside longer multi-syllable words).
    pub fn span_prefix_combos(&self, segs: &[FlySeg]) -> Vec<Vec<u32>> {
        self.span_combos_with(segs, false)
    }

    fn span_trailing_combos_with(&self, segs: &[FlySeg], tail_key: char, fkb: &FirstKeyBodies, exact_last: bool) -> Vec<Vec<u32>> {
        let tail_bodies = fkb.get(tail_key);
        if tail_bodies.is_empty() || u32::try_from(segs.len() + 1).is_err() {
            return Vec::new();
        }
        let Some(mut per_seg) = self.segs_to_body_ids(segs, 1) else {
            return Vec::new();
        };
        per_seg.push(tail_bodies.to_vec());
        let mut out = Vec::new();
        let mut scratch = Vec::with_capacity(per_seg.len());
        let mut probes = 0usize;
        self.dfs_combos(&per_seg, 0, 0, self.buckets.len(), exact_last, &mut scratch, &mut out, &mut probes);
        out
    }

    /// Returns indexed exact `(segs.len() + 1)`-syllable `body_id` sequences ending in a syllable reachable from `tail_key`.
    pub fn span_trailing_exact_combos(&self, segs: &[FlySeg], tail_key: char, fkb: &FirstKeyBodies) -> Vec<Vec<u32>> {
        self.span_trailing_combos_with(segs, tail_key, fkb, true)
    }

    /// Returns indexed prefix `body_id` sequences matching `segs` followed by a syllable reachable from `tail_key`.
    pub fn span_trailing_prefix_combos(&self, segs: &[FlySeg], tail_key: char, fkb: &FirstKeyBodies) -> Vec<Vec<u32>> {
        self.span_trailing_combos_with(segs, tail_key, fkb, false)
    }

    /// Returns whether `reading` has exact length `segs.len() + 1`, matches `segs`, and its final syllable is reachable from `tail_key`.
    pub fn reading_matches_segs_and_tail(&self, reading: &[String], segs: &[FlySeg], tail_key: char, fkb: &FirstKeyBodies) -> bool {
        reading.len() == segs.len() + 1
            && reading_matches_segs(&reading[..segs.len()], segs)
            && self
                .body_id(strip_tone(&reading[segs.len()]))
                .is_some_and(|b| fkb.get(tail_key).binary_search(&b).is_ok())
    }

    /// Returns whether `reading` is strictly longer than `segs` (plus optional `tail_key`) and shares that prefix.
    pub fn reading_has_prefix_segs(&self, reading: &[String], segs: &[FlySeg], tail_key: Option<char>, fkb: &FirstKeyBodies) -> bool {
        let min_len = segs.len() + usize::from(tail_key.is_some());
        if reading.len() <= min_len || !reading_matches_segs(&reading[..segs.len()], segs) {
            return false;
        }
        match tail_key {
            Some(k) => self
                .body_id(strip_tone(&reading[segs.len()]))
                .is_some_and(|b| fkb.get(k).binary_search(&b).is_ok()),
            None => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs_fuzzy_combos(
        &self,
        per_seg: &[(Vec<u32>, Vec<u32>)],
        step: usize,
        lo: usize,
        hi: usize,
        last_fuzzy_pos: usize,
        used: bool,
        scratch: &mut Vec<u32>,
        out: &mut Vec<Vec<u32>>,
        probes: &mut usize,
    ) {
        if out.len() >= MAX_COMBOS || *probes >= Self::MAX_COMBO_PROBES || lo >= hi {
            return;
        }
        let start = if self.buckets[lo].key_len as usize == step {
            lo + 1
        } else {
            lo
        };
        if start >= hi {
            return;
        }
        let last = per_seg.len() - 1;
        let (exact_ids, fuzzy_ids) = &per_seg[step];
        let branches: [(&[u32], bool); 2] = [
            if used || step < last_fuzzy_pos { (exact_ids.as_slice(), used) } else { (&[], used) },
            if !used { (fuzzy_ids.as_slice(), true) } else { (&[], true) },
        ];
        for (ids, next_used) in branches {
            for &id in ids {
                if out.len() >= MAX_COMBOS || *probes >= Self::MAX_COMBO_PROBES {
                    return;
                }
                *probes += 1;
                let sub_lo = start + self.buckets[start..hi].partition_point(|b| self.bucket_key(b)[step] < id);
                let sub_hi = sub_lo + self.buckets[sub_lo..hi].partition_point(|b| self.bucket_key(b)[step] <= id);
                if sub_lo >= sub_hi {
                    continue;
                }
                scratch.push(id);
                if step == last {
                    if self.buckets[sub_lo].key_len as usize == per_seg.len() {
                        out.push(scratch.clone());
                    }
                } else {
                    self.dfs_fuzzy_combos(per_seg, step + 1, sub_lo, sub_hi, last_fuzzy_pos, next_used, scratch, out, probes);
                }
                scratch.pop();
            }
        }
    }

    /// One-syllable-at-a-time fuzzy-sound variants of `segs` present in the index (capped at `MAX_COMBOS = 256`),
    /// pruning unindexed prefixes at each step without truncating prefixes before matching later fuzzy syllables.
    pub fn span_fuzzy_indexed(&self, segs: &[FlySeg], sound_mask: u32) -> Vec<Vec<u32>> {
        let mask = sound_mask & fuzzy::FUZZY_SOUND;
        if mask == 0 || segs.is_empty() || u32::try_from(segs.len()).is_err() {
            return Vec::new();
        }
        let mut per_seg: Vec<(Vec<u32>, Vec<u32>)> = Vec::with_capacity(segs.len());
        for seg in segs {
            let mut exact_ids = Vec::with_capacity(seg.bodies().len());
            for &b in seg.bodies() {
                if let Some(id) = self.body_id(b) {
                    exact_ids.push(id);
                }
            }
            if exact_ids.is_empty() {
                return Vec::new();
            }
            exact_ids.sort_unstable();
            exact_ids.dedup();
            let mut fuzzy_ids = Vec::new();
            for &eid in &exact_ids {
                for &alt in self.fuzzy_body_alts(eid, mask) {
                    if !exact_ids.contains(&alt) {
                        fuzzy_ids.push(alt);
                    }
                }
            }
            fuzzy_ids.sort_unstable();
            fuzzy_ids.dedup();
            per_seg.push((exact_ids, fuzzy_ids));
        }
        let Some(last_fuzzy_pos) = per_seg.iter().rposition(|(_, f)| !f.is_empty()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut scratch = Vec::with_capacity(segs.len());
        let mut probes = 0usize;
        self.dfs_fuzzy_combos(&per_seg, 0, 0, self.buckets.len(), last_fuzzy_pos, false, &mut scratch, &mut out, &mut probes);
        out.sort_unstable();
        out
    }

    /// One-syllable-at-a-time fuzzy-sound variants of `exact_combo` (capped at `MAX_COMBOS = 256`).
    pub fn span_fuzzy_combos(&self, exact_combo: &[u32], sound_mask: u32) -> Vec<Vec<u32>> {
        let mask = sound_mask & fuzzy::FUZZY_SOUND;
        if mask == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        'expand: for pos in 0..exact_combo.len() {
            for &alt in self.fuzzy_body_alts(exact_combo[pos], mask) {
                if out.len() >= MAX_COMBOS {
                    break 'expand;
                }
                let mut v = exact_combo.to_vec();
                v[pos] = alt;
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }

    /// Converts a toned reading (`&[String]`) to toneless `body_id`s if every syllable is indexed.
    pub fn reading_bodies(&self, reading: &[String]) -> Option<Vec<u32>> {
        reading.iter().map(|s| self.body_id(strip_tone(s))).collect()
    }
}

/// Returns whether a toned reading matches every segment in `segs` (ignoring tone).
pub fn reading_matches_segs(reading: &[String], segs: &[FlySeg]) -> bool {
    reading.len() == segs.len() && reading.iter().zip(segs).all(|(syl, seg)| seg.bodies().contains(&strip_tone(syl)))
}

/// One candidate item surfaced by Flypy candidate list builders (`Lexicon` or `CappedLexicon`).
#[derive(Clone, PartialEq)]
pub struct TonelessCand {
    pub word: String,
    pub span_len: usize,
    pub reading: Vec<String>,
    pub score: f64,
    pub learned_new: bool,
}

/// Borrowed view of a decoded Flypy word passed to candidate completion builders.
/// R2: holds user candidate surfaces/readings, so never derives `Debug`.
pub struct FlypyDecodedSlice<'a> {
    pub word: &'a str,
    pub span_len: usize,
    pub reading: &'a [String],
    pub lp: f64,
    pub delta: f64,
}

/// One trailing-key or phrase-prefix completion candidate for Double Pinyin (`Layout::Flypy`).
/// R2: holds user candidate surfaces/readings, so never derives `Debug`.
#[derive(Clone)]
pub struct FlypyCompletion {
    pub word: String,
    pub span_len: usize,
    pub reading: Vec<String>,
    pub score: f64,
    pub learned_weight: f64,
    pub learned_new: bool,
    pub exact_trailing: bool,
    pub is_lexicon_word: bool,
}

impl FlypyCompletion {
    /// Display priority: learned entries first (by weight), then descending score, shorter span, and byte order.
    pub fn cmp_rank(&self, other: &Self) -> std::cmp::Ordering {
        (other.learned_weight > 0.0)
            .cmp(&(self.learned_weight > 0.0))
            .then_with(|| other.learned_weight.total_cmp(&self.learned_weight))
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| self.span_len.cmp(&other.span_len))
            .then_with(|| self.word.cmp(&other.word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lexicon;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn repo_lexicon() -> Option<std::sync::Arc<Lexicon>> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        if !dir.join("bopomola-data.txt").exists() {
            return None;
        }
        Some(crate::engine::load_lexicon(&dir).expect("data/lexicon should load when bopomola-data.txt exists"))
    }

    /// `build` against the build with a map, field by field.
    fn assert_as_grouped(lex: &Lexicon, what: &str) {
        let (new, old) = (TonelessIndex::build(lex), TonelessIndex::build_grouped(lex));
        let TonelessIndex { body_names, body_map, syl_to_body, key_pool, buckets, readings, max_std_len, max_any_len, fuzzy_alts } = &new;
        assert!(*body_names == old.body_names && *body_map == old.body_map && *syl_to_body == old.syl_to_body, "{what}: the bodies");
        assert!(*key_pool == old.key_pool && *buckets == old.buckets, "{what}: the keys");
        assert!(*readings == old.readings, "{what}: the readings of each key");
        assert!((*max_std_len, *max_any_len) == (old.max_std_len, old.max_any_len) && *fuzzy_alts == old.fuzzy_alts, "{what}: the lengths and the fuzzy bodies");
        assert!(buckets.iter().map(|b| b.reading_len as usize).sum::<usize>() == lex.n_readings() + lex.n_colloq(), "{what}: every reading once");
    }

    #[test]
    fn the_flat_build_equals_the_grouped_one() {
        for (text, what) in [
            ("ㄋㄧˇ 你 -1.0\n", "one reading"),
            ("ㄋㄧˇ 你 -1.0\nㄋㄧˊ 尼 -2.0\nㄋㄧˇ-ㄏㄠˇ 你好 -1.0\nㄋㄧˋ 逆 -3.0\nㄏㄠˇ 好 -1.0\nㄋㄧ 妮 -4.0\n", "one body under several tones, and a key that starts another"),
            ("ㄕ 詩 -1.0\nㄙ 思 -1.0\nㄕㄣ 身 -1.0\nㄕㄥ 生 -1.0\nㄙㄣ 森 -1.0\nㄙㄥ 僧 -1.0\n", "fuzzy bodies"),
        ] {
            assert_as_grouped(&Lexicon::parse(text).unwrap(), what);
        }
        let Some(core) = repo_lexicon() else { return };
        assert!(core.n_colloq() > 0, "the colloquial readings are part of the comparison");
        assert_as_grouped(&core, "the shipped lexicon alone");
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data");
        // The packs that are on by default, all of them, and three masks drawn once.
        for mask in [29, crate::engine::PACK_ALL, 0b1_0100_0110, 0b0_1010_1001, 0b0_0010_0010] {
            let (lex, _) = crate::engine::load_lexicon_packs(&dir.join("lexicon"), Some((&dir.join("packs"), mask))).unwrap();
            assert!(lex.n_readings() > core.n_readings(), "the packs of mask {mask} add readings");
            assert_as_grouped(&lex, &format!("packs {mask}"));
        }
    }

    #[test]
    fn strip_tone_handles_all_marks() {
        assert_eq!(strip_tone("ㄋㄧˇ"), "ㄋㄧ");
        assert_eq!(strip_tone("ㄏㄠˇ"), "ㄏㄠ");
        assert_eq!(strip_tone("ㄇㄚ˙"), "ㄇㄚ");
        assert_eq!(strip_tone("˙ㄇㄚ"), "ㄇㄚ");
        assert_eq!(strip_tone("ㄓ"), "ㄓ");
        assert_eq!(strip_tone("ㄌㄞˊ"), "ㄌㄞ");
        assert_eq!(strip_tone("ㄨㄛˋ"), "ㄨㄛ");
    }

    /// `user_words::Toneless` looks a word up once for each, and would find it twice.
    #[test]
    fn a_pair_has_no_syllable_twice() {
        let twice = vec![(('l', 'r'), "ㄌㄨㄢ"), (('l', 'r'), "ㄌㄩㄢ"), (('l', 'r'), "ㄌㄨㄢ")];
        let s = ShuangpinScheme::finalize(twice, [('l', "ㄌ")].into(), BTreeSet::new()).unwrap();
        assert_eq!(s.parse_syllable('l', 'r'), Some(["ㄌㄨㄢ", "ㄌㄩㄢ"].as_slice()));
        for s in [ShuangpinScheme::builtin_microsoft(), ShuangpinScheme::builtin_gb()] {
            assert!(s.iter_pairs().all(|(_, bodies)| bodies.iter().collect::<BTreeSet<_>>().len() == bodies.len()));
        }
    }

    #[test]
    fn builtin_microsoft_and_gb_cover_all_414_canonical_syllables() {
        let ms = ShuangpinScheme::builtin_microsoft();
        let gb = ShuangpinScheme::builtin_gb();

        assert_eq!(ms.unique_body_count(), 414);
        assert_eq!(ms.pair_count(), 422);
        assert_eq!(ms.max_bodies_per_pair(), 2);
        assert_eq!(ms.parse_syllable('b', ';'), Some(["ㄅㄧㄥ"].as_slice()));
        assert_eq!(ms.parse_syllable('o', 'e'), Some(["ㄜ", "ㄝ"].as_slice()));
        assert_eq!(ms.parse_syllable('l', 'r'), Some(["ㄌㄨㄢ", "ㄌㄩㄢ"].as_slice()));
        assert!(ms.is_zero_start('o') && ms.is_zero_start('y') && ms.is_zero_start('w'));
        assert!(!ms.is_zero_start('a'));

        assert_eq!(gb.unique_body_count(), 414);
        assert_eq!(gb.pair_count(), 412);
        assert_eq!(gb.max_bodies_per_pair(), 2);
        assert_eq!(gb.parse_syllable('b', ';'), None);
        assert_eq!(gb.parse_syllable('b', 'j'), Some(["ㄅㄧㄥ"].as_slice()));
        assert_eq!(gb.parse_syllable('a', 'e'), Some(["ㄜ", "ㄝ"].as_slice()));
        assert_eq!(gb.parse_syllable('l', 'w'), Some(["ㄌㄨㄢ", "ㄌㄩㄢ"].as_slice()));
        assert!(gb.is_zero_start('a') && gb.is_zero_start('y') && gb.is_zero_start('w'));
        assert!(!gb.is_zero_start('o'));

        // Verify I ∩ Z = ∅ for both built-in schemes.
        for s in [&ms, &gb] {
            for c in 'a'..='z' {
                assert!(!(s.initial_bopo(c).is_some() && s.is_zero_start(c)), "I ∩ Z violation on {c}");
            }
        }
        // Verify Microsoft's 10 compat aliases.
        for ((a, b), body) in [
            (('n', 't'), "ㄋㄩㄝ"),
            (('l', 't'), "ㄌㄩㄝ"),
            (('j', 'v'), "ㄐㄩㄝ"),
            (('q', 'v'), "ㄑㄩㄝ"),
            (('x', 'v'), "ㄒㄩㄝ"),
            (('y', 'v'), "ㄩㄝ"),
            (('j', 'y'), "ㄐㄩ"),
            (('q', 'y'), "ㄑㄩ"),
            (('x', 'y'), "ㄒㄩ"),
            (('y', 'y'), "ㄩ"),
        ] {
            assert_eq!(ms.parse_syllable(a, b), Some([body].as_slice()));
        }
    }

    #[test]
    fn segment_microsoft_and_gb_edge_cases() {
        let ms = ShuangpinScheme::builtin_microsoft();
        let segs = segment_with(&ms, "nihk");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].bodies(), &["ㄋㄧ"]);
        assert_eq!(segs[1].bodies(), &["ㄏㄠ"]);

        // Semicolon second key in Microsoft: b; -> ㄅㄧㄥ
        let semi = segment_with(&ms, "b;");
        assert_eq!(semi.len(), 1);
        assert_eq!(semi[0].bodies(), &["ㄅㄧㄥ"]);

        let partial = segment_with(&ms, "jnT");
        assert_eq!(partial.len(), 2);
        assert_eq!(partial[0].bodies(), &["ㄐㄧㄣ"]);
        assert!(matches!(partial[1], FlySeg::Initial { key: 't', initial: "ㄊ" }));

        let zero = segment_with(&ms, "o");
        assert_eq!(zero.len(), 1);
        assert!(matches!(zero[0], FlySeg::ZeroStart { key: 'o' }));

        let invalid = segment_with(&ms, "fq");
        assert_eq!(invalid.len(), 1);
        assert!(matches!(invalid[0], FlySeg::Raw { first: 'f', second: Some('q') }));
        assert_eq!(valid_prefix_len(&invalid), 0);

        let mixed = segment_with(&ms, "nifq");
        assert_eq!(valid_prefix_len(&mixed), 1);

        // Dual readings in Microsoft: oe -> [ㄜ, ㄝ], lr -> [ㄌㄨㄢ, ㄌㄩㄢ]
        let dual = segment_with(&ms, "oelr");
        assert_eq!(dual[0].bodies(), &["ㄜ", "ㄝ"]);
        assert_eq!(dual[1].bodies(), &["ㄌㄨㄢ", "ㄌㄩㄢ"]);

        // GB/T 34947-2017: nihc -> 你好 (c=ao in GB/T), ae -> [ㄜ, ㄝ], lw -> [ㄌㄨㄢ, ㄌㄩㄢ], b; -> Raw
        let gb = ShuangpinScheme::builtin_gb();
        let gb_segs = segment_with(&gb, "aelwb;");
        assert_eq!(gb_segs[0].bodies(), &["ㄜ", "ㄝ"]);
        assert_eq!(gb_segs[1].bodies(), &["ㄌㄨㄢ", "ㄌㄩㄢ"]);
        assert!(matches!(gb_segs[2], FlySeg::Raw { first: 'b', second: Some(';') }));
    }

    #[test]
    fn small_lexicon_toneless_index_first_key_bodies_includes_semicolon() {
        let text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˋ 逆 -3.0
ㄋㄧˇ-ㄏㄠˇ 你好 -2.0
ㄋㄧˋ-ㄏㄠˋ 匿號 -5.5
ㄅㄧㄥ 冰 -1.2
ㄓㄨㄥ 中 -1.0
ㄗㄨㄥ 宗 -2.0
ㄈㄣ 分 -1.8
ㄈㄥ 風 -1.9
";
        let lex = Lexicon::parse(text).unwrap();
        let idx = TonelessIndex::build(&lex);
        let ms = ShuangpinScheme::builtin_microsoft();
        let fkb = FirstKeyBodies::build(&idx, &ms);

        let ni = idx.body_id("ㄋㄧ").unwrap();
        let hao = idx.body_id("ㄏㄠ").unwrap();
        let bing = idx.body_id("ㄅㄧㄥ").unwrap();
        assert_eq!(idx.find_exact(&[ni, hao]).len(), 2);

        let combos = idx.span_body_combos(&segment_with(&ms, "nihk"));
        assert_eq!(combos, vec![vec![ni, hao]]);

        // FirstKeyBodies for 'b' in Microsoft MUST include ㄅㄧㄥ (reachable via `b;`).
        assert!(fkb.get('b').contains(&bing));
        assert!(fkb.get('n').contains(&ni));

        // Fuzzy pairs: bit 0 = ㄣ/ㄥ, bit 1 = ㄓ/ㄗ
        let fen = idx.body_id("ㄈㄣ").unwrap();
        let feng = idx.body_id("ㄈㄥ").unwrap();
        assert_eq!(idx.fuzzy_body_alts(fen, 1 << 0), &[feng]);
        assert_eq!(idx.fuzzy_body_alts(fen, 1 << 1), &[] as &[u32]);

        let zhong = idx.body_id("ㄓㄨㄥ").unwrap();
        let zong = idx.body_id("ㄗㄨㄥ").unwrap();
        assert_eq!(idx.fuzzy_body_alts(zhong, 1 << 1), &[zong]);
    }

    #[test]
    fn builtin_tables_cover_data_lexicon_mandarin_syllables() {
        let Some(lex) = repo_lexicon() else {
            return;
        };
        let lex_bodies: BTreeSet<&str> = lex.syl_names().iter().map(|s| strip_tone(s)).collect();
        let bare_zhuyin: BTreeSet<&str> = ["", "ㄅ", "ㄆ", "ㄇ", "ㄈ", "ㄉ", "ㄊ", "ㄋ", "ㄌ", "ㄍ", "ㄎ", "ㄏ", "ㄐ", "ㄑ", "ㄒ", "ㄧㄜ", "ㄉㄣ", "ㄋㄨㄟ", "ㄌㄛ", "ㄍㄨㄜ"]
            .into_iter()
            .collect();

        let idx = TonelessIndex::build(&lex);
        for scheme in [ShuangpinScheme::builtin_microsoft(), ShuangpinScheme::builtin_gb()] {
            let table_bodies: BTreeSet<&str> = scheme.iter_pairs().flat_map(|(_, bs)| bs.iter().copied()).collect();
            let uncovered: Vec<&str> = lex_bodies.difference(&table_bodies).copied().collect();
            for b in uncovered {
                assert!(bare_zhuyin.contains(b), "unexpected uncovered lexicon syllable body: {b}");
            }
            let fkb = FirstKeyBodies::build(&idx, &scheme);
            let b_bodies = fkb.get('b');
            assert!(!b_bodies.is_empty());
            assert!(b_bodies.iter().all(|&id| idx.body_name(id) != "ㄅ"));
        }
    }

    #[test]
    fn span_body_combos_and_fuzzy_prune_unindexed_prefixes() {
        let long_reading = vec!["ㄚ"; 25].join("-");
        let long_word = "測".repeat(25);
        let text = format!(
            "\
ㄜˋ 餓 -1.0
ㄝ 耶 -2.0
{long_reading} {long_word} -5.0
ㄓㄨㄥ-ㄍㄨㄛˇ 中國 -1.2
ㄗㄨㄥ 宗 -1.5
ㄍㄨㄛˇ 果 -1.4
"
        );
        let lex = Lexicon::parse(&text).unwrap();
        assert_eq!(lex.max_len, 25);
        let idx = TonelessIndex::build(&lex);
        let ms = ShuangpinScheme::builtin_microsoft();

        let e25 = segment_with(&ms, &"oe".repeat(25));
        assert!(idx.span_body_combos(&e25).is_empty());
        assert!(idx.span_fuzzy_indexed(&e25, fuzzy::FUZZY_SOUND).is_empty());

        let zhong = idx.body_id("ㄓㄨㄥ").unwrap();
        let guo = idx.body_id("ㄍㄨㄛ").unwrap();
        let zsgo = segment_with(&ms, "zsgo");
        assert!(idx.span_body_combos(&zsgo).is_empty());
        assert_eq!(idx.span_fuzzy_indexed(&zsgo, 1 << 1), vec![vec![zhong, guo]]);
    }

    #[test]
    fn toneless_index_handles_reading_longer_than_255_syllables() {
        let long_reading = vec!["ㄚ"; 256].join("-");
        let long_word = "測".repeat(256);
        let text = format!("ㄋㄧˇ 你 -1.5\n{long_reading} {long_word} -5.0\n");
        let lex = Lexicon::parse(&text).unwrap();
        assert_eq!(lex.max_len, 256);
        let idx = TonelessIndex::build(&lex);
        let ms = ShuangpinScheme::builtin_microsoft();
        let ni = idx.body_id("ㄋㄧ").unwrap();
        let a = idx.body_id("ㄚ").unwrap();
        assert_eq!(idx.span_body_combos(&segment_with(&ms, "ni")), vec![vec![ni]]);
        assert_eq!(idx.span_body_combos(&segment_with(&ms, &"oa".repeat(256))), vec![vec![a; 256]]);
    }

    #[test]
    fn prefix_and_trailing_index_helpers_cover_unindexed_prefixes_and_tails() {
        let text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˇ-ㄏㄠˇ 你好 -2.0
ㄋㄧˇ-ㄏㄠˇ-ㄇㄚ 你好嗎 -3.0
ㄇㄟˊ 沒 -1.5
ㄇㄟˊ-ㄍㄨㄢ-ㄒㄧˋ 沒關係 -2.5
ㄨㄛˇ 我 -1.4
ㄨㄛˇ-ㄧㄠˋ 我要 -2.2
ㄨㄛˇ-ㄞˋ 我愛 -2.4
";
        let lex = Lexicon::parse(text).unwrap();
        let idx = TonelessIndex::build(&lex);
        let ms = ShuangpinScheme::builtin_microsoft();
        let fkb = FirstKeyBodies::build(&idx, &ms);

        // `mzgr` ("ㄇㄟ-ㄍㄨㄢ") in Microsoft Double Pinyin has no exact 2-syllable entry.
        let mzgr = segment_with(&ms, "mzgr");
        assert!(idx.span_body_combos(&mzgr).is_empty());
        let pcombos = idx.span_prefix_combos(&mzgr);
        assert_eq!(pcombos.len(), 1);
        let prefix_hits: Vec<Vec<u32>> = idx.find_prefix_buckets(&pcombos[0]).map(|(k, _)| k.to_vec()).collect();
        assert_eq!(prefix_hits.len(), 1);

        // Trailing exact & prefix combos for Initial ('h') and ZeroStart ('y', 'o').
        let ni = segment_with(&ms, "ni");
        let nih_exact = idx.span_trailing_exact_combos(&ni, 'h', &fkb);
        assert_eq!(nih_exact.len(), 1);
        assert_eq!(idx.find_exact(&nih_exact[0]).len(), 1);
        let nih_pref = idx.span_trailing_prefix_combos(&ni, 'h', &fkb);
        assert_eq!(nih_pref.len(), 1);
        assert_eq!(idx.find_prefix_buckets(&nih_pref[0]).count(), 2);

        let wo = segment_with(&ms, "wo");
        assert_eq!(idx.span_trailing_exact_combos(&wo, 'y', &fkb).len(), 1);
        assert_eq!(idx.span_trailing_exact_combos(&wo, 'o', &fkb).len(), 1);

        let r_nihk = vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into()];
        let r_nihkma = vec!["ㄋㄧˇ".into(), "ㄏㄠˇ".into(), "ㄇㄚ".into()];
        assert!(idx.reading_matches_segs_and_tail(&r_nihk, &ni, 'h', &fkb));
        assert!(!idx.reading_matches_segs_and_tail(&r_nihkma, &ni, 'h', &fkb));
        assert!(!idx.reading_matches_segs_and_tail(&r_nihk, &ni, 't', &fkb));
        assert!(idx.reading_has_prefix_segs(&r_nihkma, &ni, Some('h'), &fkb));
        assert!(!idx.reading_has_prefix_segs(&r_nihk, &ni, Some('h'), &fkb));
        assert!(idx.reading_has_prefix_segs(&r_nihk, &ni, None, &fkb));
        assert!(idx.reading_has_prefix_segs(&r_nihkma, &ni, None, &fkb));
    }

    #[test]
    fn pikevm_handles_adversarial_redos_patterns_within_step_budget() {
        let input = "aaaaaaaaaaaaaaaa"; // MAX_SYL_BYTES = 16
        let pat1 = format!("{}b", "a?".repeat(31)); // 63 bytes <= 64
        let mut scratch = pikevm::PikeVmScratch::new();
        let mut steps = 0usize;
        let re1 = pikevm::PikeRegex::compile(&pat1, &mut scratch, &mut steps, import_rime::MAX_ALGEBRA_STEPS).unwrap();
        assert!(!re1.is_match(input, &mut scratch, &mut steps, import_rime::MAX_ALGEBRA_STEPS).unwrap());
        assert!(steps <= 10_000, "a?x31+b steps {steps} exceeded linear PikeVM budget");

        let mut steps2 = 0usize;
        let re2 = pikevm::PikeRegex::compile("(a|a)*b", &mut scratch, &mut steps2, import_rime::MAX_ALGEBRA_STEPS).unwrap();
        assert!(!re2.is_match(input, &mut scratch, &mut steps2, import_rime::MAX_ALGEBRA_STEPS).unwrap());
        assert!(steps2 <= 2_000, "(a|a)*b steps {steps2} exceeded linear PikeVM budget");
    }

    #[test]
    fn exact_query_prunes_incompatible_prefixes_before_capping() {
        let ms = ShuangpinScheme::builtin_microsoft();
        // 256 prefixes of `lr`×9 followed by `ni`, plus 1 (the 257th in DFS order) followed by `hk`.
        let mut lines = String::new();
        for mask in 0u16..512 {
            let mut syls = Vec::with_capacity(10);
            for bit in 0..9 {
                syls.push(if (mask >> (8 - bit)) & 1 == 0 { "ㄌㄨㄢ" } else { "ㄌㄩㄢ" });
            }
            if mask < 256 {
                syls.push("ㄋㄧˇ");
                lines.push_str(&format!("{} {}\n", syls.join("-"), format!("{} -2.0", "甲".repeat(10))));
            } else if mask == 256 {
                syls.push("ㄏㄠˇ");
                lines.push_str(&format!("{} {} -1.0\n", syls.join("-"), "標".repeat(10)));
            }
        }
        let lex = Lexicon::parse(&lines).unwrap();
        let idx = TonelessIndex::build(&lex);
        let segs = segment_with(&ms, &"lr".repeat(9).chars().chain("hk".chars()).collect::<String>());
        let combos = idx.span_body_combos(&segs);
        assert_eq!(combos.len(), 1, "257th prefix matching `hk` must not be dropped by step-8 truncation");
        assert_eq!(idx.find_exact(&combos[0]).len(), 1);
    }

    #[test]
    fn fuzzy_query_finds_match_beyond_256_prefixes() {
        let ms = ShuangpinScheme::builtin_microsoft();
        let mut lines = String::from("ㄗㄨㄥ 宗 -1.5\n");
        for mask in 0u16..512 {
            let mut syls = Vec::with_capacity(10);
            for bit in 0..9 {
                syls.push(if (mask >> (8 - bit)) & 1 == 0 { "ㄌㄨㄢ" } else { "ㄌㄩㄢ" });
            }
            if mask < 256 {
                syls.push("ㄋㄧˇ");
                lines.push_str(&format!("{} {} -2.0\n", syls.join("-"), "甲".repeat(10)));
            } else if mask == 256 {
                syls.push("ㄓㄨㄥ");
                lines.push_str(&format!("{} {} -1.0\n", syls.join("-"), "標".repeat(10)));
            }
        }
        let lex = Lexicon::parse(&lines).unwrap();
        let idx = TonelessIndex::build(&lex);
        let zhong = idx.body_id("ㄓㄨㄥ").unwrap();
        let segs = segment_with(&ms, &"lr".repeat(9).chars().chain("zs".chars()).collect::<String>());
        let fcombos = idx.span_fuzzy_indexed(&segs, 1 << 1);
        assert_eq!(fcombos.len(), 1, "257th prefix matching fuzzy last syllable must not be dropped");
        assert_eq!(fcombos[0].last().copied(), Some(zhong));
    }

    #[test]
    fn trailing_queries_find_match_beyond_256_prefixes() {
        let ms = ShuangpinScheme::builtin_microsoft();
        let mut lines = String::new();
        for mask in 0u16..512 {
            let mut syls = Vec::with_capacity(11);
            for bit in 0..9 {
                syls.push(if (mask >> (8 - bit)) & 1 == 0 { "ㄌㄨㄢ" } else { "ㄌㄩㄢ" });
            }
            if mask < 256 {
                syls.push("ㄋㄧˇ");
                lines.push_str(&format!("{} {} -2.0\n", syls.join("-"), "甲".repeat(10)));
                syls.push("ㄚ");
                lines.push_str(&format!("{} {} -2.5\n", syls.join("-"), "乙".repeat(11)));
            } else if mask == 256 {
                syls.push("ㄏㄠˇ");
                lines.push_str(&format!("{} {} -1.0\n", syls.join("-"), "標".repeat(10)));
                syls.push("ㄚ");
                lines.push_str(&format!("{} {} -1.5\n", syls.join("-"), "長".repeat(11)));
            }
        }
        let lex = Lexicon::parse(&lines).unwrap();
        let idx = TonelessIndex::build(&lex);
        let fkb = FirstKeyBodies::build(&idx, &ms);
        let hao = idx.body_id("ㄏㄠ").unwrap();
        let segs = segment_with(&ms, &"lr".repeat(9));

        let exact = idx.span_trailing_exact_combos(&segs, 'h', &fkb);
        assert_eq!(exact.len(), 1, "257th prefix matching trailing exact `h` must be found");
        assert_eq!(exact[0].last().copied(), Some(hao));

        let pref = idx.span_trailing_prefix_combos(&segs, 'h', &fkb);
        assert_eq!(pref.len(), 1, "257th prefix matching trailing prefix `h` must be found");
        assert_eq!(pref[0].last().copied(), Some(hao));
    }

    #[test]
    fn toneless_index_handles_65536_readings_in_one_bucket_and_65537_bodies() {
        // #8: 65,535 and 65,536 distinct toned readings mapping to one toneless 7-syllable bucket (`5^7 = 78,125`).
        let tones = ["ㄚ", "ㄚˊ", "ㄚˇ", "ㄚˋ", "ㄚ˙"];
        let mut text_65535 = String::with_capacity(65536 * 32);
        for idx in 0..65_536usize {
            let mut n = idx;
            let mut syls = [""; 7];
            for pos in (0..7).rev() {
                syls[pos] = tones[n % 5];
                n /= 5;
            }
            let row = format!("{}-{}-{}-{}-{}-{}-{} 測試詞語七字組 -1.0\n", syls[0], syls[1], syls[2], syls[3], syls[4], syls[5], syls[6]);
            if idx < 65_535 {
                text_65535.push_str(&row);
            } else {
                let lex_65535 = Lexicon::parse(&text_65535).unwrap();
                let tl_65535 = TonelessIndex::build(&lex_65535);
                let a = tl_65535.body_id("ㄚ").unwrap();
                assert_eq!(tl_65535.find_exact(&[a; 7]).len(), 65_535);
                text_65535.push_str(&row);
            }
        }
        let lex_65536 = Lexicon::parse(&text_65535).unwrap();
        let tl_65536 = TonelessIndex::build(&lex_65536);
        let a = tl_65536.body_id("ㄚ").unwrap();
        assert_eq!(tl_65536.find_exact(&[a; 7]).len(), 65_536);

        // #7: > 65,536 distinct toneless bodies across base + layer must index without panicking.
        let base = Lexicon::parse("ㄋㄧˇ 你 -1.0\n").unwrap();
        let mut layer_rows = String::with_capacity(65_537 * 16);
        for i in 0..65_537usize {
            layer_rows.push_str(&format!("b{i}\t詞\t-1.0\tlayer\n"));
        }
        let layered = base.with_layer_parts(&[(&layer_rows, crate::OverlayLayer::Extra)]).unwrap();
        let tl_wide = TonelessIndex::build(&layered);
        assert!(tl_wide.body_id("b65536").is_some());
    }
}
