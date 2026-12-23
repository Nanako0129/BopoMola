//! V3 core (docs/spec/prediction.md §2): successor-first prediction candidates for typed zhuyin keys.
//! Port of reference/proto/predict.py (units, compatibility, Index) and predict3.py (reference, order_s);
//! the Python code is ground truth, scores come from `Lm::word` unchanged.

use crate::digits::DigitTable;
use crate::english_next::Followers;
use crate::lm::{CappedLexicon, Ctx, Lm, PlainCtx, Profile, Scoring};
use crate::predidx::Image;
use crate::{KeyIds, Lexicon, WordBuf};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

pub(crate) mod run;

const TONES: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// Fixed-page `u32` array (262,144 elements = 1.00 MiB per page, exact-sized tail page) backed by
/// `AnonBuf<u32>` (`mmap(MAP_PRIVATE | MAP_ANON)` / `munmap` on Unix) so transient startup scratch
/// buffers bypass system malloc deferred-reclaim rings and return 100% of their pages on drop.
pub(crate) struct PagedU32 {
    pages: Vec<crate::mmap::AnonBuf<u32>>,
    #[cfg(test)]
    len: usize,
}

impl PagedU32 {
    pub(crate) const PAGE_SHIFT: usize = 18;
    pub(crate) const PAGE_LEN: usize = 1 << Self::PAGE_SHIFT;
    const PAGE_MASK: usize = Self::PAGE_LEN - 1;

    pub(crate) fn new(len: usize, fill: u32) -> PagedU32 {
        let mut pages = Vec::with_capacity(len.div_ceil(Self::PAGE_LEN));
        let mut rem = len;
        while rem > 0 {
            let n = rem.min(Self::PAGE_LEN);
            let mut page = crate::mmap::AnonBuf::try_new_zeroed(n).expect("PagedU32 anon mmap");
            if fill != 0 {
                page.fill(fill);
            }
            pages.push(page);
            rem -= n;
        }
        PagedU32 { pages, #[cfg(test)] len }
    }

    pub(crate) fn from_iter_len(len: usize, mut iter: impl Iterator<Item = u32>) -> PagedU32 {
        let mut pages = Vec::with_capacity(len.div_ceil(Self::PAGE_LEN));
        let mut rem = len;
        while rem > 0 {
            let n = rem.min(Self::PAGE_LEN);
            let mut page = crate::mmap::AnonBuf::try_new_zeroed(n).expect("PagedU32 anon mmap");
            for slot in page.as_mut_slice() {
                *slot = iter.next().expect("PagedU32 iterator shorter than len");
            }
            pages.push(page);
            rem -= n;
        }
        debug_assert!(iter.next().is_none(), "PagedU32 iterator longer than len");
        PagedU32 { pages, #[cfg(test)] len }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        self.pages[i >> Self::PAGE_SHIFT][i & Self::PAGE_MASK]
    }

    #[inline]
    pub(crate) fn set(&mut self, i: usize, v: u32) {
        self.pages[i >> Self::PAGE_SHIFT][i & Self::PAGE_MASK] = v;
    }

    #[inline]
    pub(crate) fn add_assign(&mut self, i: usize, d: u32) {
        self.pages[i >> Self::PAGE_SHIFT][i & Self::PAGE_MASK] += d;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

/// Fixed-page `f64` array (`131_072` elements = `1.00 MiB` per page, exact-sized tail page) backed
/// by `AnonBuf<f64>` (`mmap(MAP_PRIVATE | MAP_ANON)` / `munmap` on Unix) so transient startup class
/// accumulators bypass system malloc deferred-reclaim rings and return 100% of their pages on drop (`SEC-3A-06`).
pub(crate) struct PagedF64 {
    pages: Vec<crate::mmap::AnonBuf<f64>>,
}

impl PagedF64 {
    const PAGE_SHIFT: usize = 17;
    const PAGE_LEN: usize = 1 << Self::PAGE_SHIFT;
    const PAGE_MASK: usize = Self::PAGE_LEN - 1;

    pub(crate) fn new(len: usize) -> PagedF64 {
        let mut pages = Vec::with_capacity(len.div_ceil(Self::PAGE_LEN));
        let mut rem = len;
        while rem > 0 {
            let n = rem.min(Self::PAGE_LEN);
            pages.push(crate::mmap::AnonBuf::try_new_zeroed(n).expect("PagedF64 anon mmap"));
            rem -= n;
        }
        PagedF64 { pages }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> f64 {
        self.pages[i >> Self::PAGE_SHIFT][i & Self::PAGE_MASK]
    }

    #[inline]
    pub(crate) fn add_assign(&mut self, i: usize, d: f64) {
        self.pages[i >> Self::PAGE_SHIFT][i & Self::PAGE_MASK] += d;
    }
}

const _: () = assert!(PagedF64::PAGE_LEN * std::mem::size_of::<f64>() == (1 << 20));

/// One typed syllable slot: zhuyin characters, whether a tone key closed it, and that tone (None: first tone).
#[derive(Clone, PartialEq)]
pub struct Unit {
    pub chars: Vec<char>,
    pub done: bool,
    pub tone: Option<char>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Prefix reading only.
    P,
    /// Union of the prefix and the abbreviation reading.
    PA,
    /// Evaluation only (`shanjie-eval --abbr A|B --abbr-tone`), never the engine: the abbreviation reading with tones, as the iOS built-in
    /// Zhuyin takes an initial followed by a tone key (ㄅˋ). Exactly one syllable per unit; each unit's symbols are a prefix of its syllable,
    /// and a finished unit (a tone key, first tone `None`) also needs that tone. No prefix reading (no longer words).
    PT,
}

/// predict.py `units_of`: a tone key (space is the first tone) completes the open unit; the next character opens a new one.
pub fn units_of(keys: &str) -> Vec<Unit> {
    let mut out: Vec<Unit> = Vec::new();
    for k in keys.chars() {
        let open = out.last_mut().filter(|u| !u.done);
        if k == ' ' || TONES.contains(&k) {
            if let Some(u) = open {
                (u.done, u.tone) = (true, (k != ' ').then_some(k));
            }
        } else if let Some(u) = open {
            u.chars.push(k);
        } else {
            out.push(Unit { chars: vec![k], done: false, tone: None });
        }
    }
    out
}

/// Golden text of a unit sequence: space-separated `chars/done(0|1)/tone`.
pub fn units_str(units: &[Unit]) -> String {
    let one = |u: &Unit| format!("{}/{}/{}", u.chars.iter().collect::<String>(), u.done as u8, u.tone.map_or(String::new(), String::from));
    units.iter().map(one).collect::<Vec<_>>().join(" ")
}

pub fn parse_units(s: &str) -> Option<Vec<Unit>> {
    s.split(' ')
        .map(|t| {
            let mut p = t.split('/');
            let (c, d, tone) = (p.next()?, p.next()?, p.next()?);
            let done = match d {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            Some(Unit { chars: c.chars().collect(), done, tone: tone.chars().next() })
        })
        .collect()
}

#[derive(PartialEq, Debug)]
pub(crate) struct Syl {
    pub(crate) chars: Vec<char>,
    pub(crate) tone: Option<char>,
}

/// predict.py `parse_syl`; a syllable without zhuyin characters is None.
pub(crate) fn parse_syl(s: &str) -> Option<Syl> {
    let mut chars: Vec<char> = s.chars().collect();
    let tone = if chars.last().is_some_and(|c| TONES.contains(c)) {
        chars.pop()
    } else if chars.first() == Some(&'˙') {
        Some(chars.remove(0))
    } else {
        None
    };
    (!chars.is_empty()).then_some(Syl { chars, tone })
}

/// A completed unit for a typed syllable text such as `ㄋㄧˇ` or `˙ㄅㄚ`; None when it has no zhuyin character.
pub fn unit_of_syllable(s: &str) -> Option<Unit> {
    parse_syl(s).map(|y| Unit { chars: y.chars, done: true, tone: y.tone })
}

fn unit_ok(u: &Unit, s: &Syl) -> bool {
    if u.done {
        s.chars == u.chars && s.tone == u.tone
    } else {
        s.chars.starts_with(&u.chars)
    }
}

/// Whether `predict` in `mode` could return a word read `reading` for `units`: a cheap string test on the first
/// syllable first, then the same compatibility test as the scan (the prefix reading, in `PA` also the abbreviation
/// reading, `compat_prefix` / `compat_abbr`, and in `PT` the toned one-unit-per-syllable reading, `toned_ok` per unit as in `compat_toned`). Never false for a reading
/// `predict` would return.
pub fn reading_matches_in(units: &[Unit], reading: &[String], mode: Mode) -> bool {
    let Some(first) = units.first() else { return false };
    // Runs per learned record and start (up to 50,000 records): compare chars, allocate nothing.
    if reading.len() < units.len()
        || !first.chars.iter().copied().eq(reading[0].trim_start_matches('˙').chars().take(first.chars.len()))
    {
        return false;
    }
    if mode == Mode::PT {
        return reading.len() == units.len() && units.iter().zip(reading).all(|(u, y)| parse_syl(y).is_some_and(|s| toned_ok(u, &s)));
    }
    let Some((_, init)) = units.split_last() else { return false };
    let abbr = mode == Mode::PA && reading.len() == units.len() && units.iter().all(|u| !u.done);
    (abbr || init.iter().all(|u| u.done)) && units.iter().zip(reading).all(|(u, y)| parse_syl(y).is_some_and(|s| unit_ok(u, &s)))
}

/// A syllable's zhuyin characters and tone, looked up by the lexicon's syllable id.
fn syl_in<'a>(core: &'a [Option<Syl>], layer: &'a [Option<Syl>], s: u32) -> Option<&'a Syl> {
    if (s as usize) < core.len() { core[s as usize].as_ref() } else { layer[s as usize - core.len()].as_ref() }
}

/// `syl` is the index's syllable table (`Index::syl`); an index only lists readings without a zhuyin-less syllable, so every slot a reading names is `Some`.
fn compat_prefix<'a>(units: &[Unit], syls: &KeyIds<'_>, syl: impl Fn(u32) -> Option<&'a Syl>) -> bool {
    let Some((_, init)) = units.split_last() else { return false };
    syls.len() >= units.len() && init.iter().all(|u| u.done) && units.iter().zip(syls.iter()).all(|(u, s)| syl(s).is_some_and(|y| unit_ok(u, y)))
}

fn compat_abbr<'a>(units: &[Unit], syls: &KeyIds<'_>, syl: impl Fn(u32) -> Option<&'a Syl>) -> bool {
    !units.is_empty() && syls.len() == units.len() && units.iter().all(|u| !u.done) && units.iter().zip(syls.iter()).all(|(u, s)| syl(s).is_some_and(|y| unit_ok(u, y)))
}

/// `Mode::PT`: one syllable per unit, the unit's symbols a prefix of it, and a finished unit's tone equal to the syllable's.
fn toned_ok(u: &Unit, s: &Syl) -> bool {
    s.chars.starts_with(&u.chars) && (!u.done || s.tone == u.tone)
}

fn compat_toned<'a>(units: &[Unit], syls: &KeyIds<'_>, syl: impl Fn(u32) -> Option<&'a Syl>) -> bool {
    !units.is_empty() && syls.len() == units.len() && units.iter().zip(syls.iter()).all(|(u, s)| syl(s).is_some_and(|y| toned_ok(u, y)))
}

/// Whether a reading with syllables `syls` is one `tiered` lists for `units` in `mode`.
fn compat_in<'a>(units: &[Unit], mode: Mode, syls: &KeyIds<'_>, syl: impl Fn(u32) -> Option<&'a Syl> + Copy) -> bool {
    if mode == Mode::PT {
        compat_toned(units, syls, syl)
    } else {
        compat_prefix(units, syls, syl) || (mode == Mode::PA && compat_abbr(units, syls, syl))
    }
}

/// One lexicon entry of the index, 24 bytes with no padding on 32-bit and 64-bit targets (all fields are full `f64`/`u32`, nothing is packed).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Ent {
    pub(crate) lp: f64,
    /// Id in the language model (u32::MAX: not in it).
    pub(crate) wid: u32,
    /// The word's dense id, `Lexicon::find_wix` (equal for equal words): in the core's part also its sort rank, the core's `by_word` being
    /// sorted by the word's bytes. The layer's words are numbered after the core's and are not in byte order across the two parts.
    pub(crate) wix: u32,
    /// Reading number in the entry's part; a part numbers its readings in the order of their `-`-joined text, so it is also the reading's sort
    /// rank inside the part (`rd_to_lex` maps it back).
    pub(crate) rd: u32,
    pub(crate) wlen: u32,
}
const _: () = assert!(std::mem::size_of::<Ent>() == 24 && std::mem::align_of::<Ent>() == 8);
/// An entry's bytes in `predidx-core.sjpi` (docs/spec/prediction-index-binary.md §3): `lp` (f64 bits), `wid`, `wix`, `rd`, `wlen`, little-endian.
pub(crate) const ENT_BYTES: usize = 24;

impl Ent {
    pub(crate) fn to_le(self) -> [u8; ENT_BYTES] {
        let mut b = [0; ENT_BYTES];
        b[..8].copy_from_slice(&self.lp.to_bits().to_le_bytes());
        for (i, v) in [self.wid, self.wix, self.rd, self.wlen].into_iter().enumerate() {
            b[8 + i * 4..12 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b
    }
    #[inline]
    fn from_le(b: &[u8; ENT_BYTES]) -> Ent {
        let u = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        Ent { lp: f64::from_bits(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])), wid: u(8), wix: u(12), rd: u(16), wlen: u(20) }
    }
}

/// The index order of two entries of one part: (-lp, word length, reading, word). Shared by the build (the sort) and by the check of a mapped file.
pub(crate) fn ent_order(a: &Ent, b: &Ent) -> Ordering {
    b.lp.partial_cmp(&a.lp).unwrap_or(Ordering::Equal).then(a.wlen.cmp(&b.wlen)).then(a.rd.cmp(&b.rd)).then(a.wix.cmp(&b.wix))
}

/// Lock-releasing direct-read chunked iterator over `Ent` entries in a `BlockFile`
/// (bypasses `BlockCache` so full-table sequential sweeps never pollute or fragment the cache).
struct EntsCachedIter<'a> {
    file: &'a crate::block_cache::BlockFile,
    off: usize,
    rem: usize,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

impl<'a> EntsCachedIter<'a> {
    const CHUNK_ENTS: usize = 2730; // 65,520 bytes (~64 KiB)

    fn new(file: &'a crate::block_cache::BlockFile, off: usize, n: usize) -> Self {
        Self { file, off, rem: n, buf: Vec::new(), pos: 0, len: 0 }
    }
}

impl Iterator for EntsCachedIter<'_> {
    type Item = Ent;
    fn next(&mut self) -> Option<Ent> {
        if self.pos == self.len {
            if self.rem == 0 {
                return None;
            }
            let take = self.rem.min(Self::CHUNK_ENTS);
            let bytes = take * ENT_BYTES;
            if self.buf.len() < bytes {
                self.buf.resize(bytes, 0);
            }
            self.file.read_direct_exact_at(self.off, &mut self.buf[..bytes]);
            self.off += bytes;
            self.rem -= take;
            self.pos = 0;
            self.len = take;
        }
        let p = self.pos * ENT_BYTES;
        self.pos += 1;
        let chunk: &[u8; ENT_BYTES] = self.buf[p..p + ENT_BYTES].try_into().unwrap();
        Some(Ent::from_le(chunk))
    }
}

/// Iterator over `EntsView`.
enum EntsViewIter<'a> {
    Native(std::slice::Iter<'a, Ent>),
    Le(std::slice::Iter<'a, [u8; ENT_BYTES]>),
    Cached(EntsCachedIter<'a>),
}

impl Iterator for EntsViewIter<'_> {
    type Item = Ent;
    #[inline]
    fn next(&mut self) -> Option<Ent> {
        match self {
            EntsViewIter::Native(it) => it.next().copied(),
            EntsViewIter::Le(it) => it.next().map(Ent::from_le),
            EntsViewIter::Cached(it) => it.next(),
        }
    }
}

/// Lock-releasing copy-out chunked iterator over little-endian `u32` values in a `BlockFile`.
struct U32CachedIter<'a> {
    file: &'a crate::block_cache::BlockFile,
    off: usize,
    rem: usize,
    buf: [u8; 256],
    pos: usize,
    len: usize,
}

impl<'a> U32CachedIter<'a> {
    fn new(file: &'a crate::block_cache::BlockFile, off: usize, n: usize) -> Self {
        Self { file, off, rem: n, buf: [0u8; 256], pos: 0, len: 0 }
    }
}

impl Iterator for U32CachedIter<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        if self.pos == self.len {
            if self.rem == 0 {
                return None;
            }
            let take = self.rem.min(64);
            let bytes = take * 4;
            self.file.read_exact_at(self.off, &mut self.buf[..bytes]);
            self.off += bytes;
            self.rem -= take;
            self.pos = 0;
            self.len = take;
        }
        let p = self.pos * 4;
        self.pos += 1;
        Some(u32::from_le_bytes([self.buf[p], self.buf[p + 1], self.buf[p + 2], self.buf[p + 3]]))
    }
}

/// Iterator over `U32View`.
enum U32ViewIter<'a> {
    Native(std::slice::Iter<'a, u32>),
    Le(std::slice::Iter<'a, [u8; 4]>),
    Cached(U32CachedIter<'a>),
}

impl Iterator for U32ViewIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            U32ViewIter::Native(it) => it.next().copied(),
            U32ViewIter::Le(it) => it.next().copied().map(u32::from_le_bytes),
            U32ViewIter::Cached(it) => it.next(),
        }
    }
}

/// The entries of the core's part: built on the heap, or the `ents` section of a loaded `predidx-core.sjpi` (`BlockFile` or `Vec<u8>`),
/// each entry decoded little-endian where it is read (no `unsafe`, no reinterpreted slice).
pub(crate) enum Ents {
    Built(Vec<Ent>),
    Mapped { image: Arc<Image>, off: usize, n: usize },
}

impl Ents {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Ents::Built(v) => v.len(),
            Ents::Mapped { n, .. } => *n,
        }
    }
    /// Entry `i`; panics past the end, like a slice.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> Ent {
        self.view().get(i)
    }
    /// Every entry, with where they are found once (`EntsView`).
    #[inline]
    pub(crate) fn view(&self) -> EntsView<'_> {
        match self {
            Ents::Built(v) => EntsView::Native(v),
            Ents::Mapped { image, off, n } => {
                if let Some(b) = image.mapped_bytes() {
                    let byte_end = n.checked_mul(ENT_BYTES).and_then(|d| off.checked_add(d)).expect("entry range overflow");
                    assert!(byte_end <= b.len(), "entry range out of bounds");
                    EntsView::Le(b[*off..byte_end].as_chunks::<ENT_BYTES>().0)
                } else {
                    match &**image {
                        Image::Cached { file, .. } => EntsView::Cached { file, off: *off, n: *n },
                        Image::Owned(_) => unreachable!("Image::Owned always returns Some from mapped_bytes"),
                    }
                }
            }
        }
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = Ent> + '_ {
        self.view().iter()
    }
    #[inline]
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self, Ents::Mapped { .. })
    }
    /// One-shot view for a load-time sweep, like `U32s::startup_view`: a cached file is mapped until the view drops, so the sweep fills no `BlockCache` slot.
    pub(crate) fn startup_view(&self) -> EntsStartupView<'_> {
        let tmp = match self {
            Ents::Mapped { image, .. } => image.temp_map(),
            Ents::Built(_) => None,
        };
        EntsStartupView { src: self, tmp }
    }
}

pub(crate) struct EntsStartupView<'a> {
    src: &'a Ents,
    tmp: Option<crate::mmap::TempMapped>,
}

impl EntsStartupView<'_> {
    pub(crate) fn view(&self) -> EntsView<'_> {
        match (self.src, &self.tmp) {
            (Ents::Mapped { off, n, .. }, Some(t)) => EntsView::Le(t[*off..*off + n * ENT_BYTES].as_chunks::<ENT_BYTES>().0),
            (src, _) => src.view(),
        }
    }
}

/// The entries of an `Ents`: native values, little-endian bytes, or a `BlockFile` range.
#[derive(Clone, Copy)]
pub(crate) enum EntsView<'a> {
    Native(&'a [Ent]),
    Le(&'a [[u8; ENT_BYTES]]),
    Cached { file: &'a crate::block_cache::BlockFile, off: usize, n: usize },
}

impl<'a> EntsView<'a> {
    #[inline]
    pub(crate) fn len(self) -> usize {
        match self {
            EntsView::Native(v) => v.len(),
            EntsView::Le(v) => v.len(),
            EntsView::Cached { n, .. } => n,
        }
    }
    /// Entry `i`; panics past the end, like a slice.
    #[inline]
    pub(crate) fn get(self, i: usize) -> Ent {
        match self {
            EntsView::Native(v) => v[i],
            EntsView::Le(v) => Ent::from_le(&v[i]),
            EntsView::Cached { file, off, n } => {
                assert!(i < n, "entry index out of bounds");
                let b = file.read_array::<ENT_BYTES>(off + i * ENT_BYTES);
                Ent::from_le(&b)
            }
        }
    }
    pub(crate) fn iter(self) -> impl Iterator<Item = Ent> + 'a {
        match self {
            EntsView::Native(v) => EntsViewIter::Native(v.iter()),
            EntsView::Le(v) => EntsViewIter::Le(v.iter()),
            EntsView::Cached { file, off, n } => EntsViewIter::Cached(EntsCachedIter::new(file, off, n)),
        }
    }
}

/// A table of `u32`: built on the heap, or a section of a loaded `predidx-core.sjpi` read little-endian on demand (see `Ents`).
pub(crate) enum U32s {
    Built(Vec<u32>),
    Mapped { image: Arc<Image>, off: usize, n: usize },
}

impl U32s {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            U32s::Built(v) => v.len(),
            U32s::Mapped { n, .. } => *n,
        }
    }
    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        self.view(i, 1).at(0)
    }
    /// The `len` values from `at`; panics past the end, like a slice.
    #[inline]
    pub(crate) fn view(&self, at: usize, len: usize) -> U32View<'_> {
        match self {
            U32s::Built(v) => U32View::Native(&v[at..at + len]),
            U32s::Mapped { image, off, n } => {
                assert!(at.checked_add(len).is_some_and(|e| e <= *n), "a range past the end");
                let byte_off = at.checked_mul(4).and_then(|d| off.checked_add(d)).expect("u32 offset overflow");
                if let Some(b) = image.mapped_bytes() {
                    let byte_end = len.checked_mul(4).and_then(|d| byte_off.checked_add(d)).expect("u32 end overflow");
                    assert!(byte_end <= b.len(), "u32 range out of bounds");
                    U32View::Le(b[byte_off..byte_end].as_chunks::<4>().0)
                } else {
                    match &**image {
                        Image::Cached { file, .. } => U32View::Cached { file, off: byte_off, n: len },
                        Image::Owned(_) => unreachable!("Image::Owned always returns Some from mapped_bytes"),
                    }
                }
            }
        }
    }
    pub(crate) fn all(&self) -> U32View<'_> {
        self.view(0, self.len())
    }
    /// One-shot startup/build view over `U32s` that temporarily maps a file-backed `predidx-core.sjpi`
    /// (falling back to `Owned` bytes or `BlockFile`) and unmaps on `Drop` without polluting `BlockCache`.
    pub(crate) fn startup_view(&self) -> U32StartupView<'_> {
        let tmp = match self {
            U32s::Mapped { image, .. } => image.temp_map(),
            U32s::Built(_) => None,
        };
        U32StartupView { src: self, tmp }
    }
}

pub(crate) struct U32StartupView<'a> {
    src: &'a U32s,
    tmp: Option<crate::mmap::TempMapped>,
}

impl U32StartupView<'_> {
    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        match (self.src, &self.tmp) {
            (U32s::Built(v), _) => v[i],
            (U32s::Mapped { off, .. }, Some(t)) => {
                let at = off + i * 4;
                u32::from_le_bytes([t[at], t[at + 1], t[at + 2], t[at + 3]])
            }
            (U32s::Mapped { image, off, .. }, None) => {
                if let Some(b) = image.owned_bytes() {
                    let at = off + i * 4;
                    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
                } else {
                    self.src.get(i)
                }
            }
        }
    }
}

/// A run of a `U32s`: native values, little-endian bytes, or a `BlockFile` range. Values compare as numbers (never as bytes).
#[derive(Clone, Copy)]
pub(crate) enum U32View<'a> {
    Native(&'a [u32]),
    Le(&'a [[u8; 4]]),
    Cached { file: &'a crate::block_cache::BlockFile, off: usize, n: usize },
}

impl<'a> U32View<'a> {
    #[inline]
    pub(crate) fn len(self) -> usize {
        match self {
            U32View::Native(v) => v.len(),
            U32View::Le(v) => v.len(),
            U32View::Cached { n, .. } => n,
        }
    }
    #[inline]
    pub(crate) fn at(self, i: usize) -> u32 {
        match self {
            U32View::Native(v) => v[i],
            U32View::Le(v) => u32::from_le_bytes(v[i]),
            U32View::Cached { file, off, n } => {
                assert!(i < n, "u32 index out of bounds");
                file.read_u32_le(off + i * 4)
            }
        }
    }
    #[inline]
    pub(crate) fn slice(self, at: usize, len: usize) -> U32View<'a> {
        match self {
            U32View::Native(v) => U32View::Native(&v[at..at + len]),
            U32View::Le(v) => U32View::Le(&v[at..at + len]),
            U32View::Cached { file, off, n } => {
                assert!(at.checked_add(len).is_some_and(|e| e <= n), "u32 slice out of bounds");
                let byte_off = at.checked_mul(4).and_then(|d| off.checked_add(d)).expect("u32 slice offset overflow");
                U32View::Cached { file, off: byte_off, n: len }
            }
        }
    }
    pub(crate) fn iter(self) -> impl Iterator<Item = u32> + 'a {
        match self {
            U32View::Native(v) => U32ViewIter::Native(v.iter()),
            U32View::Le(v) => U32ViewIter::Le(v.iter()),
            U32View::Cached { file, off, n } => U32ViewIter::Cached(U32CachedIter::new(file, off, n)),
        }
    }
}

/// Borrowed view over a `Prefixes` table (or raw little-endian sections over `TempMapped` before unmapping into `BlockFile`).
#[derive(Clone, Copy)]
pub(crate) struct PrefixesView<'a> {
    pub(crate) chars: U32View<'a>,
    pub(crate) tab: U32View<'a>,
    pub(crate) pos: U32View<'a>,
}

impl<'a> PrefixesView<'a> {
    pub(crate) fn len(self) -> usize {
        self.tab.len() / 4
    }
    pub(crate) fn key(self, i: usize) -> U32View<'a> {
        let t = self.tab.slice(i * 4, 4);
        self.chars.slice(t.at(0) as usize, t.at(1) as usize)
    }
    pub(crate) fn bucket(self, i: usize) -> U32View<'a> {
        let t = self.tab.slice(i * 4, 4);
        self.pos.slice(t.at(2) as usize, t.at(3) as usize)
    }
    fn keys(self) -> Vec<Vec<char>> {
        (0..self.len()).map(|i| self.key(i).iter().map(|c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER)).collect()).collect()
    }
}

/// The buckets of the core's part: for every prefix of an entry's first syllable (its zhuyin characters), the positions of the entries that have
/// it, ascending. A flat table sorted by the prefix (its characters as code points), searched by bisection: `chars` holds every key's characters
/// one key after another, `pos` every bucket's positions likewise, and `tab` four numbers per key (where its characters start and how many, where its
/// bucket starts and how long it is). The same three tables are the sections of `predidx-core.sjpi`, so a file's content is unique.
pub(crate) struct Prefixes {
    pub(crate) chars: U32s,
    pub(crate) tab: U32s,
    pub(crate) pos: U32s,
}

impl Prefixes {
    fn from_buckets(map: HashMap<Vec<char>, Vec<u32>>) -> Prefixes {
        let mut keys: Vec<(Vec<char>, Vec<u32>)> = map.into_iter().collect();
        keys.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let (mut chars, mut tab, mut pos) = (Vec::new(), Vec::with_capacity(keys.len() * 4), Vec::with_capacity(keys.iter().map(|k| k.1.len()).sum()));
        for (k, v) in keys {
            tab.extend([chars.len() as u32, k.len() as u32, pos.len() as u32, v.len() as u32]);
            chars.extend(k.iter().map(|&c| c as u32));
            pos.extend(v);
        }
        chars.shrink_to_fit();
        Prefixes { chars: U32s::Built(chars), tab: U32s::Built(tab), pos: U32s::Built(pos) }
    }
    pub(crate) fn view(&self) -> PrefixesView<'_> {
        PrefixesView { chars: self.chars.all(), tab: self.tab.all(), pos: self.pos.all() }
    }
    pub(crate) fn len(&self) -> usize {
        self.tab.len() / 4
    }
    #[inline]
    fn tab_span(&self, i: usize, word_offset: usize) -> (u32, u32) {
        match &self.tab {
            U32s::Built(v) => {
                let p = i * 4 + word_offset;
                (v[p], v[p + 1])
            }
            U32s::Mapped { image, off, n } => {
                let p = i * 4 + word_offset;
                assert!(p + 2 <= *n, "prefix tab index out of bounds");
                let b = image.read_array::<8>(off + p * 4);
                (
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                )
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn fence_heap_bytes(&self) -> usize {
        match &self.tab {
            U32s::Mapped { image, .. } => image.prefix_fence_heap_bytes(),
            U32s::Built(_) => 0,
        }
    }
    /// The characters of key `i` (code points).
    pub(crate) fn key(&self, i: usize) -> U32View<'_> {
        let (start, len) = self.tab_span(i, 0);
        self.chars.view(start as usize, len as usize)
    }
    /// The bucket of key `i`.
    pub(crate) fn bucket(&self, i: usize) -> U32View<'_> {
        let (start, len) = self.tab_span(i, 2);
        self.pos.view(start as usize, len as usize)
    }
    /// The number of the key `p`: a bisection over the sorted keys, comparing code points (the order `Vec<char>` sorts in).
    /// When a 4 KiB fence index is attached (`MemoryFirst`), narrows in RAM first with 0 `BlockCache` locks.
    fn find(&self, p: &[char]) -> Option<usize> {
        let n = self.len();
        if let U32s::Mapped { image, .. } = &self.tab {
            if let Some(fence) = image.prefix_fence() {
                if p.len() <= crate::predidx::MAX_KEY_CHARS {
                    let mut buf = [0u32; crate::predidx::MAX_KEY_CHARS];
                    for (dst, &c) in buf.iter_mut().zip(p.iter()) {
                        *dst = c as u32;
                    }
                    let target = &buf[..p.len()];
                    let (mut lo, mut hi) = match fence.narrow(target) {
                        Ok(idx) => return Some(idx),
                        Err(range) => range,
                    };
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        match self.key(mid).iter().cmp(target.iter().copied()) {
                            Ordering::Less => lo = mid + 1,
                            Ordering::Greater => hi = mid,
                            Ordering::Equal => return Some(mid),
                        }
                    }
                    return None;
                }
            }
        }
        crate::search(n, |i| self.key(i).iter().cmp(p.iter().map(|&c| c as u32))).ok()
    }
    /// The bucket of the prefix `p`, `None` when no entry has it.
    pub(crate) fn get(&self, p: &[char]) -> Option<U32View<'_>> {
        self.find(p).map(|i| self.bucket(i))
    }
    /// Every key, in order.
    #[allow(dead_code)]
    fn keys(&self) -> Vec<Vec<char>> {
        self.view().keys()
    }
}

/// The syllable tables the core's part is built from and a mapped file is checked against: each syllable of the lexicon's core parsed
/// (`None`: no zhuyin character), and its rank among the syllable names by their text.
pub(crate) struct SylTables {
    pub(crate) syls: Vec<Option<Syl>>,
    rank: Vec<u32>,
}

impl SylTables {
    pub(crate) fn new(base: &Lexicon) -> SylTables {
        let names = base.syllables();
        let syls: Vec<Option<Syl>> = names.iter().map(|s| parse_syl(s)).collect();
        let mut by_name: Vec<u32> = (0..names.len() as u32).collect();
        by_name.sort_unstable_by_key(|&i| names[i as usize].as_str());
        let mut rank = vec![0u32; names.len()];
        for (k, &i) in by_name.iter().enumerate() {
            rank[i as usize] = k as u32;
        }
        SylTables { syls, rank }
    }
    /// Whether the index lists reading `r`: every syllable of it has a zhuyin character.
    pub(crate) fn listed_view(&self, base: &crate::LexStartupView<'_>, r: u32) -> bool {
        base.reading_syl_ids(r as usize).iter().all(|s| self.syls.get(s as usize).is_some_and(Option::is_some))
    }
    /// The order the readings are numbered in: joined text compares like the syllable sequence because `-` sorts below every syllable
    /// character, so it is the lexicographic order of the syllables' text ranks (not of their ids).
    pub(crate) fn reading_cmp_view(&self, base: &crate::LexStartupView<'_>, a: u32, b: u32) -> Ordering {
        let ka = base.reading_syl_ids(a as usize);
        let kb = base.reading_syl_ids(b as usize);
        ka.iter()
            .map(|s| self.rank.get(s as usize).copied().unwrap_or(u32::MAX))
            .cmp(kb.iter().map(|s| self.rank.get(s as usize).copied().unwrap_or(u32::MAX)))
    }
    /// The characters of the first syllable of reading `r` (`None`: the reading has no syllable, or one the index does not list).
    pub(crate) fn first_chars_view(&self, base: &crate::LexStartupView<'_>, r: u32) -> Option<&[char]> {
        let s = base.reading_syl_ids(r as usize).first()?;
        self.syls.get(s as usize)?.as_ref().map(|y| &y.chars[..])
    }
}

/// Entries sorted by (-lp, word length, reading, word) and bucketed by every prefix of the first syllable's characters (predict.py `Index`).
fn buckets<'s>(ents: &[Ent], first: impl Fn(&Ent) -> &'s [char]) -> HashMap<Vec<char>, Vec<u32>> {
    let mut by_prefix: HashMap<Vec<char>, Vec<u32>> = HashMap::new();
    for (i, e) in ents.iter().enumerate() {
        let c0 = first(e);
        for j in 1..=c0.len() {
            match by_prefix.get_mut(&c0[..j]) {
                Some(v) => v.push(i as u32),
                None => {
                    by_prefix.insert(c0[..j].to_vec(), vec![i as u32]);
                }
            }
        }
    }
    by_prefix.values_mut().for_each(Vec::shrink_to_fit);
    by_prefix
}

/// The core's part of the index (`CappedCore` holds it): the entries of the lexicon's core, independent of the enabled packs and shared by every
/// index over the same capped core. Lexicon entries sorted by (-lp, word length, reading, word) and bucketed by every prefix of the first syllable's
/// characters (predict.py `Index`). Entries with a syllable that has no zhuyin character are left out. Words and readings are read from the shared
/// lexicon (`base`, the core's view), not copied.
///
/// The three large tables (`ents`, `rd_to_lex`, `by_prefix`) are built here (`new`) or read in place from a mapped `predidx-core.sjpi`
/// (`predidx::load`, docs/spec/prediction-index-binary.md); the rest is built at load time either way.
pub struct IndexCore {
    base: Arc<Lexicon>,
    ents: Ents,
    /// Indexed by the lexicon's syllable id; `None` for a syllable with no zhuyin character (the four bare tones).
    syls: Vec<Option<Syl>>,
    /// Reading number `rd` (text order, readings with a `None` syllable left out) -> the lexicon's reading index.
    rd_to_lex: U32s,
    by_prefix: Prefixes,
    toneless: HashSet<Vec<char>>,
    /// `digit_words` of this part alone, per word set (`Index::digit_words_shared`'s key).
    words: std::sync::Mutex<Vec<((usize, u64, u64), Arc<CompactDigitWords>)>>,
    /// What the sums of `lp_z` over a prefix's words are read from (contract slowkey-1 §1.2).
    lpz: LpzCore,
    /// The tables in reading order (contract pred-index-2): made and checked, not read by any query yet.
    order: crate::predidx::order::Tables,
}

impl IndexCore {
    /// The part of the core of `base` (a lexicon without a layer); `list(base, lm, r)` gives reading `r`'s entries as main caps them (`CappedLexicon::main_list`).
    /// An error: the lexicon or the model has more of something than the tables in reading order hold (`predidx::order::build`).
    pub(crate) fn new(base: Arc<Lexicon>, list: impl Fn(&crate::LexStartupView<'_>, &crate::lm::LmStartupView<'_>, usize) -> Vec<crate::Ent>, lm: &Lm) -> Result<IndexCore, crate::predidx::PredidxError> {
        let t = SylTables::new(&base);
        let lv = base.startup_view();
        let sv = lm.startup_view();
        let mut rd_to_lex: Vec<u32> = (0..base.reading_count() as u32).filter(|&r| t.listed_view(&lv, r)).collect();
        rd_to_lex.sort_unstable_by(|&a, &b| t.reading_cmp_view(&lv, a, b));
        let mut lex_to_rd = vec![u32::MAX; base.reading_count()];
        for (k, &r) in rd_to_lex.iter().enumerate() {
            lex_to_rd[r as usize] = k as u32;
        }
        let mut ents: Vec<Ent> = Vec::with_capacity(base.main_ents());
        for r in 0..base.reading_count() {
            let rd = lex_to_rd[r];
            if rd == u32::MAX {
                continue;
            }
            for e in list(&lv, &sv, r) {
                let word = lv.str_at(e.off, e.len);
                let wix = lv.find_wix(&word).expect("every word of a main reading is in by_word");
                ents.push(Ent { lp: e.score, wid: sv.word_id(&word).unwrap_or(u32::MAX), wix, rd, wlen: word.chars().count() as u32 });
            }
        }
        ents.shrink_to_fit();
        // `wix` order is the word's byte order.
        ents.sort_by(ent_order);
        let by_prefix = Prefixes::from_buckets(buckets(&ents, |e| t.first_chars_view(&lv, rd_to_lex[e.rd as usize]).expect("a listed reading has only zhuyin syllables")));
        let ents_tbl = Ents::Built(ents);
        let rd_tbl = U32s::Built(rd_to_lex);
        let lpz = LpzCore::build_from_with_view(&lv, ents_tbl.view(), &t.syls, rd_tbl.all(), by_prefix.view(), lm, &sv);
        let order = crate::predidx::order::Tables::built(&crate::predidx::order::Src { ents: ents_tbl.view(), rd_to_lex: rd_tbl.all(), syls: &t.syls, base: &lv, lm, sv: &sv })?;
        drop(lv);
        drop(sv);
        Ok(IndexCore::assemble_with_lpz(base, ents_tbl, t.syls, rd_tbl, by_prefix, lpz, order))
    }

    /// Assembles an `IndexCore` from already-computed `lpz` tables without reading any bytes from `ents`, `rd_to_lex`, or `by_prefix`
    /// (used by `predidx::open` after `TempMapped` is unmapped into `BlockFile` so `BlockCache` is not populated during load).
    pub(crate) fn assemble_with_lpz(base: Arc<Lexicon>, ents: Ents, syls: Vec<Option<Syl>>, rd_to_lex: U32s, by_prefix: Prefixes, lpz: LpzCore, order: crate::predidx::order::Tables) -> IndexCore {
        let toneless: HashSet<Vec<char>> = syls.iter().flatten().map(|s| s.chars.clone()).collect();
        IndexCore { base, ents, syls, rd_to_lex, by_prefix, toneless, words: Default::default(), lpz, order }
    }

    /// Whether this index is backed by a `BlockFile` + `BlockCache` `predidx-core.sjpi`.
    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        matches!(&self.ents, Ents::Mapped { image, .. } if image.is_block_cached())
    }

    /// Where the three large tables came from: `mmap` (a file-backed `predidx-core.sjpi` via `BlockFile` + `BlockCache`;
    /// `"mmap"` label preserved for CLI/eval/test compatibility) or `text` (built at load time).
    pub fn source(&self) -> &'static str {
        if matches!(self.ents, Ents::Mapped { .. }) { "mmap" } else { "text" }
    }

    /// Clears cached `CompactDigitWords` entries and frees the backing `Vec` allocation (`CORE-HEAP-SLIM-1` §1.2).
    #[cfg(test)]
    pub(crate) fn clear_words_cache(&self) {
        let mut g = match self.words.lock() {
            Ok(g) => g,
            Err(p) => {
                let g = p.into_inner();
                self.words.clear_poison();
                g
            }
        };
        let _ = std::mem::take(&mut *g);
    }

    #[cfg(test)]
    pub(crate) fn words_cache_keys(&self) -> Vec<(usize, u64, u64)> {
        self.words.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|(k, _)| *k).collect()
    }

    #[cfg(test)]
    pub(crate) fn insert_words_cache_for_test(&self, key: (usize, u64, u64), val: Arc<CompactDigitWords>) {
        let mut cache = self.words.lock().unwrap_or_else(|p| p.into_inner());
        if cache.iter().any(|(k, _)| *k == key) {
            return;
        }
        if cache.len() >= MAX_DIGIT_WORDS_CACHE {
            cache.remove(0);
        }
        cache.push((key, val));
    }

    /// The bounds and sums of the tables in reading order, computed again (`predidx::order::check_derived`).
    pub(crate) fn check_derived(&self, lm: &Lm) -> Result<(), crate::predidx::PredidxError> {
        let (lv, sv, ents) = (self.base.startup_view(), lm.startup_view(), self.ents.startup_view());
        let src = crate::predidx::order::Src { ents: ents.view(), rd_to_lex: self.rd_to_lex.all(), syls: &self.syls, base: &lv, lm, sv: &sv };
        crate::predidx::order::check_derived(&self.order.sections(), &self.order.res, &src)
    }

    /// `check_derived` of other sections than the index's own.
    #[cfg(test)]
    pub(crate) fn check_derived_of(&self, s: &crate::predidx::order::Sections, lm: &Lm) -> Result<(), crate::predidx::PredidxError> {
        let (lv, sv) = (self.base.startup_view(), lm.startup_view());
        let src = crate::predidx::order::Src { ents: self.ents.view(), rd_to_lex: self.rd_to_lex.all(), syls: &self.syls, base: &lv, lm, sv: &sv };
        crate::predidx::order::check_derived(s, &self.order.res, &src)
    }

    /// The prefixes in order, each with its sums and its class sums as `LpzCore` has them.
    #[cfg(test)]
    pub(crate) fn lpz_sums(&self) -> Vec<(Vec<char>, PrefixTabHead, Vec<(u16, f64)>)> {
        let c = &self.lpz;
        self.by_prefix.keys().into_iter().enumerate().map(|(i, k)| (k, c.tabs[i], c.class_slice(i).0.iter().copied().zip(c.class_slice(i).1.iter().copied()).collect())).collect()
    }

    /// The tables in reading order, for `predidx::encode`.
    pub(crate) fn order(&self) -> &crate::predidx::order::Tables {
        &self.order
    }

    /// The three large tables, for `predidx::encode`.
    pub(crate) fn tables(&self) -> (&Ents, &U32s, &Prefixes) {
        (&self.ents, &self.rd_to_lex, &self.by_prefix)
    }

    #[cfg(test)]
    fn word(&self, e: &Ent) -> WordBuf<'_> {
        self.base.word_by_wix(e.wix)
    }

    /// The heap bytes of each field (the step-0 sum of the predidx contract; `core_size` prints it), each with `map` when it is read from a
    /// mapped file instead. A `HashMap`'s share is hashbrown's layout: buckets = the next power of two of capacity·8/7, one control byte each
    /// plus the group's 16. `by_prefix` was a `HashMap<Vec<char>, Vec<u32>>` when step 0 was measured (4.83 MiB with the map's own share);
    /// it is the flat table now, which is what is counted here.
    #[cfg(test)]
    pub(crate) fn field_bytes(&self) -> Vec<(&'static str, usize, &'static str)> {
        fn buckets(cap: usize) -> usize {
            if cap == 0 { 0 } else { (cap * 8 / 7).next_power_of_two().max(4) }
        }
        let u32s = |t: &U32s| match t {
            U32s::Built(v) => (v.capacity() * 4, "heap"),
            U32s::Mapped { n, .. } => (n * 4, "map"),
        };
        let ents = match &self.ents {
            Ents::Built(v) => (v.capacity() * ENT_BYTES, "heap"),
            Ents::Mapped { n, .. } => (n * ENT_BYTES, "map"),
        };
        let (rd, p) = (u32s(&self.rd_to_lex), &self.by_prefix);
        let by_prefix = (u32s(&p.chars).0 + u32s(&p.tab).0 + u32s(&p.pos).0, u32s(&p.pos).1);
        let syls = self.syls.capacity() * std::mem::size_of::<Option<Syl>>() + self.syls.iter().flatten().map(|s| s.chars.capacity() * 4).sum::<usize>();
        let toneless = buckets(self.toneless.capacity()) * (std::mem::size_of::<Vec<char>>() + 1) + 16 + self.toneless.iter().map(|k| k.capacity() * 4).sum::<usize>();
        let cache = self.words.lock().unwrap();
        let words = cache.iter().map(|(_, m)| m.heap_bytes()).sum::<usize>();
        let c = &self.lpz;
        let lpz = c.tabs.len() * std::mem::size_of::<PrefixTabHead>()
            + c.tab_off.len() * 4
            + c.ecw.len() * 2
            + c.ev.len() * 8
            + c.ids.keys().map(|k| k.capacity() * 4 + 24 + 8).sum::<usize>()
            + c.parent.len() * 4
            + c.depth.len() * 2
            + c.leaf_by_wid.len() * 2
            + c.pos_by_wid.len() * 4
            + c.first_by_wix.len() * 4
            + c.chain.len() * 8
            + c.chain_leaf.len() * 2;
        vec![("ents", ents.0, ents.1), ("rd_to_lex", rd.0, rd.1), ("by_prefix", by_prefix.0, by_prefix.1), ("syls", syls, "heap"), ("toneless", toneless, "heap"), ("lpz", lpz, "heap"), ("words", words, "heap")]
    }

    /// Whether `o` is this part field by field (scores and sums bit for bit; the `words` cache, made at run time, aside): the first field
    /// that differs.
    #[cfg(test)]
    pub(crate) fn same_as(&self, o: &IndexCore) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(name.to_string()) }
        }
        let ent = |e: Ent| (e.lp.to_bits(), e.wid, e.wix, e.rd, e.wlen);
        eq("ents.len", self.ents.len(), o.ents.len())?;
        if let Some(i) = self.ents.iter().zip(o.ents.iter()).position(|(a, b)| ent(a) != ent(b)) {
            return Err(format!("ents[{i}]"));
        }
        let all = |t: &U32s| t.all().iter().collect::<Vec<u32>>();
        eq("rd_to_lex", all(&self.rd_to_lex), all(&o.rd_to_lex))?;
        eq("by_prefix.chars", all(&self.by_prefix.chars), all(&o.by_prefix.chars))?;
        eq("by_prefix.tab", all(&self.by_prefix.tab), all(&o.by_prefix.tab))?;
        eq("by_prefix.pos", all(&self.by_prefix.pos), all(&o.by_prefix.pos))?;
        eq("syls", &self.syls, &o.syls)?;
        eq("toneless", &self.toneless, &o.toneless)?;
        let (a, b) = (&self.lpz, &o.lpz);
        eq("lpz.ids", &a.ids, &b.ids)?;
        eq("lpz.parent", &a.parent, &b.parent)?;
        eq("lpz.depth", &a.depth, &b.depth)?;
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<u64>>();
        let tab = |t: &PrefixTabHead| (t.n, bits(&t.all), bits(&t.nocls), bits(&t.cls));
        eq("lpz.tabs", a.tabs.iter().map(tab).collect::<Vec<_>>(), b.tabs.iter().map(tab).collect::<Vec<_>>())?;
        eq("lpz.tab_off", &a.tab_off, &b.tab_off)?;
        eq("lpz.ecw", &a.ecw, &b.ecw)?;
        eq("lpz.ev", bits(&a.ev), bits(&b.ev))?;
        eq("lpz.leaf_by_wid", &a.leaf_by_wid, &b.leaf_by_wid)?;
        eq("lpz.pos_by_wid", &a.pos_by_wid, &b.pos_by_wid)?;
        eq("lpz.first_by_wix", &a.first_by_wix, &b.first_by_wix)?;
        eq("lpz.chain", &a.chain, &b.chain)?;
        eq("lpz.chain_leaf", &a.chain_leaf, &b.chain_leaf)?;
        eq("lpz.fast", a.fast, b.fast)?;
        let (a, b) = (self.order.sections(), o.order.sections());
        eq("order.at", a.at, b.at)?;
        eq("order.bytes", a.bytes, b.bytes)?;
        eq("order.res", &self.order.res, &o.order.res)
    }

    /// Step 0: (entries, readings listed, prefixes, total bucket length).
    #[cfg(test)]
    pub(crate) fn field_counts(&self) -> (usize, usize, usize, usize) {
        (self.ents.len(), self.rd_to_lex.len(), self.by_prefix.len(), self.by_prefix.pos.len())
    }

    /// The syllable ids of the entry's reading.
    #[cfg(test)]
    fn syl_ids(&self, e: &Ent) -> KeyIds<'_> {
        self.base.reading_syl_ids(self.rd_to_lex.get(e.rd as usize) as usize)
    }
}

/// The layer's part of the index: the readings whose entries the lexicon's layer holds (the core readings it replaces and its own), the same
/// 24-byte entries, with `wix` in the one numbering over both parts.
struct IndexLayer {
    ents: Vec<Ent>,
    /// The syllables only the layer has, from the lexicon's id `core.syls.len()` on.
    syls: Vec<Option<Syl>>,
    /// Layer reading number (text order among the layer's readings) -> the lexicon's reading index.
    rd_to_lex: Vec<u32>,
    /// Per layer reading number: how many core reading numbers sort before it (its place among the core's readings).
    ins: Vec<u32>,
    /// One bit per core reading number: the layer replaces that reading, so the core's entries of it are skipped.
    dead: Vec<u64>,
    /// The same per core entry (its position in the core part's `ents`): what a scan of a bucket tests, in the order it walks.
    dead_ents: Vec<u64>,
    /// H4: flattened prefix buckets (`(off, len)` slices into `by_prefix_pos`, replacing 361 separate `Vec<u32>` allocs).
    by_prefix_keys: HashMap<Vec<char>, (u32, u32)>,
    by_prefix_pos: Box<[u32]>,
    toneless: HashSet<Vec<char>>,
    /// The layer's part of the `lp_z` tables and by-word lookups.
    lpz: LayerLpz,
}

/// `Index::rk` of a core reading.
#[inline]
fn core_rk(rd: u32) -> u64 {
    (rd as u64) << 32 | u32::MAX as u64
}

impl IndexLayer {
    /// `Index::rk` of a reading of the layer.
    #[inline]
    fn rk(&self, rd: u32) -> u64 {
        (self.ins[rd as usize] as u64) << 32 | rd as u64
    }

    #[inline]
    fn bucket_slice(&self, prefix: &[char]) -> Option<&[u32]> {
        let &(off, len) = self.by_prefix_keys.get(prefix)?;
        self.by_prefix_pos.get(off as usize..off as usize + len as usize)
    }

    fn new(core: &IndexCore, capped: &CappedLexicon, lm: &Lm) -> IndexLayer {
        let lex = &**capped.base();
        let lv = lex.startup_view();
        let (ncs, names) = (core.syls.len(), lex.syl_names());
        let syls: Vec<Option<Syl>> = names[ncs..].iter().map(|s| parse_syl(s)).collect();
        let syl = |s: u32| syl_in(&core.syls, &syls, s);
        let by_text = |a: &KeyIds<'_>, b: &KeyIds<'_>| a.iter().map(|s| names[s as usize].as_str()).cmp(b.iter().map(|s| names[s as usize].as_str()));
        let mut kept: Vec<usize> = lex.layer_readings().filter(|&r| lv.key_of(r).iter().all(|s| syl(s).is_some())).collect();
        kept.sort_by(|&a, &b| by_text(&lv.key_of(a), &lv.key_of(b)));
        let n_core = core.rd_to_lex.len();
        // Temporarily map `core.rd_to_lex` if file-backed so `gallop` never touches `BlockCache`.
        let rd_view = core.rd_to_lex.startup_view();
        let core_key = |i: usize| lv.reading_syl_ids(rd_view.get(i) as usize);
        let (mut rd_to_lex, mut ents, mut ins, mut dead) = (Vec::new(), Vec::new(), Vec::new(), vec![0u64; n_core.div_ceil(64)]);
        let sv = lm.startup_view();
        let mut lo = 0;
        for (rank, &r) in kept.iter().enumerate() {
            // Its place among the core's readings; a core reading with the same text is the one the layer replaces.
            // The layer's readings are in text order, so each place is at or after the last one.
            let k = lv.key_of(r);
            lo = crate::gallop(lo, n_core, |i| by_text(&core_key(i), &k) == Ordering::Less);
            if lo < n_core && by_text(&core_key(lo), &k) == Ordering::Equal {
                dead[lo / 64] |= 1 << (lo % 64);
            }
            ins.push(lo as u32);
            rd_to_lex.push(r as u32);
            for e in capped.main_list_with_view(&lv, r, &sv) {
                let word = lv.str_at(e.off, e.len);
                ents.push(Ent { lp: e.score, wid: sv.word_id(&word).unwrap_or(u32::MAX), wix: lv.find_wix(&word).expect("an entry's word"), rd: rank as u32, wlen: word.chars().count() as u32 });
            }
        }
        drop(rd_view);
        drop(sv);
        // Equal in score, word length and reading: the word's bytes decide (the `wix` of the layer's words is not in byte order against the core's).
        ents.sort_by(|a, b| b.lp.partial_cmp(&a.lp).unwrap_or(Ordering::Equal).then(a.wlen.cmp(&b.wlen)).then(a.rd.cmp(&b.rd)).then_with(|| lv.word_by_wix(a.wix).cmp(&lv.word_by_wix(b.wix))));
        ents.shrink_to_fit();
        rd_to_lex.shrink_to_fit();
        ins.shrink_to_fit();
        let raw_by_prefix = buckets(&ents, |e| &lv.key_of(rd_to_lex[e.rd as usize] as usize).first().and_then(syl).expect("a listed reading has only zhuyin syllables").chars[..]);
        let total_pos: usize = raw_by_prefix.values().map(Vec::len).sum();
        let mut by_prefix_pos = Vec::with_capacity(total_pos);
        let mut by_prefix_keys: HashMap<Vec<char>, (u32, u32)> = HashMap::with_capacity(raw_by_prefix.len());
        for (k, v) in raw_by_prefix {
            let off = u32::try_from(by_prefix_pos.len()).expect("IndexLayer by_prefix_pos overflow");
            let len = u32::try_from(v.len()).expect("IndexLayer by_prefix bucket overflow");
            by_prefix_pos.extend_from_slice(&v);
            by_prefix_keys.insert(k, (off, len));
        }
        by_prefix_keys.shrink_to_fit();
        let by_prefix_pos = by_prefix_pos.into_boxed_slice();
        let mut dead_ents = vec![0u64; core.ents.len().div_ceil(64)];
        for (i, e) in core.ents.iter().enumerate() {
            dead_ents[i / 64] |= (dead[e.rd as usize / 64] >> (e.rd % 64) & 1) << (i % 64);
        }
        let mut toneless: HashSet<Vec<char>> = syls.iter().flatten().map(|s| s.chars.clone()).collect();
        toneless.shrink_to_fit();
        // `LayerLpz::build` opens its own view: this one's pages (every word of the layer) would add to what it maps.
        drop(lv);
        let lpz = LayerLpz::build(core, lex, &ents, &syls, &rd_to_lex, &dead_ents, lm);
        IndexLayer { ents, syls, rd_to_lex, ins, dead, dead_ents, by_prefix_keys, by_prefix_pos, toneless, lpz }
    }

    /// Whether `o` is this part field by field (scores and sums bit for bit; the buckets by prefix, their places in `by_prefix_pos` following a
    /// map's order): the first field that differs.
    #[cfg(test)]
    fn same_as(&self, o: &IndexLayer) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(format!("layer {name}")) }
        }
        let ents = |l: &IndexLayer| l.ents.iter().map(|e| (e.lp.to_bits(), e.wid, e.wix, e.rd, e.wlen)).collect::<Vec<_>>();
        eq("ents", ents(self), ents(o))?;
        eq("syls", &self.syls, &o.syls)?;
        eq("rd_to_lex", &self.rd_to_lex, &o.rd_to_lex)?;
        eq("ins", &self.ins, &o.ins)?;
        eq("dead", &self.dead, &o.dead)?;
        eq("dead_ents", &self.dead_ents, &o.dead_ents)?;
        eq("by_prefix", self.by_prefix_keys.len(), o.by_prefix_keys.len())?;
        for k in self.by_prefix_keys.keys() {
            eq("by_prefix", self.bucket_slice(k), o.bucket_slice(k))?;
        }
        eq("toneless", &self.toneless, &o.toneless)?;
        let (a, b) = (&self.lpz, &o.lpz);
        eq("lpz.by_wix", &a.by_wix, &b.by_wix)?;
        eq("lpz.by_wid", &a.by_wid, &b.by_wid)?;
        eq("lpz.wid_bits", &a.wid_bits, &b.wid_bits)?;
        eq("lpz.extra", &a.extra, &b.extra)?;
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<u64>>();
        let tab = |t: &PrefixTabHead| (t.n, bits(&t.all), bits(&t.nocls), bits(&t.cls));
        eq("lpz.delta", a.delta.iter().map(tab).collect::<Vec<_>>(), b.delta.iter().map(tab).collect::<Vec<_>>())?;
        eq("lpz.delta_off", &a.delta_off, &b.delta_off)?;
        eq("lpz.ecw", &a.ecw, &b.ecw)?;
        eq("lpz.ev", bits(&a.ev), bits(&b.ev))
    }
}

/// The prediction index of a capped lexicon: the shared core part, the layer's part, and the lexicon (the layered one) whose words and readings
/// both parts read.
pub struct Index {
    core: Arc<IndexCore>,
    layer: Option<IndexLayer>,
    lex: Arc<Lexicon>,
    /// The readings the zhuyin prediction list leaves out (`lm::PredExcl`, the capped core's); `tiered` skips them.
    excl: Arc<crate::lm::PredExcl>,
    /// The layer's entries in reading order, and what the packs change for the core's words (`run`).
    order: run::LayerOrder,
    /// Made when the engine loads a model or switches packs, so no key makes it.
    starts: std::sync::OnceLock<StartTotals>,
}

/// The core part's fields are the index's own for a lexicon without a layer (the tests read them so).
impl std::ops::Deref for Index {
    type Target = IndexCore;
    fn deref(&self) -> &IndexCore {
        &self.core
    }
}

/// An entry of the index (a copy: the core's may be decoded from a mapped file) and whether it is the layer's.
#[derive(Clone, Copy)]
pub(crate) struct Hit(Ent, bool);

/// The better of a word's best core entry and its best layer entry; the core's when they score the same.
fn better(core: Option<Hit>, layer: Option<Hit>) -> Option<Hit> {
    match (core, layer) {
        (Some(c), Some(l)) => Some(if l.0.lp > c.0.lp { l } else { c }),
        (c, l) => c.or(l),
    }
}

/// Bitmask over `LpzCore` full-syllable leaf indices matching a Flypy first-syllable body filter.
pub(crate) struct FirstBodyLeafMask {
    words: Vec<u64>,
}

impl FirstBodyLeafMask {
    #[inline]
    fn contains(&self, leaf: u16) -> bool {
        let i = leaf as usize;
        self.words.get(i / 64).is_some_and(|w| (w >> (i % 64)) & 1 != 0)
    }
}

/// What a one-shot sweep at load reads an entry's word and reading through (`Index::startup_view`): the lexicon and the core's `rd_to_lex`. Each is
/// mapped until the view drops when its file is read through the block cache (docs/spec/decoder.md §3.5), so the sweep fills no slot of it; a table
/// already in memory is borrowed, and a file that cannot be mapped is read through the cache. The function that opens it drops it before it returns.
pub(crate) struct IndexStartupView<'a> {
    lex: crate::LexStartupView<'a>,
    rd_to_lex: U32StartupView<'a>,
}

/// Where an entry is: its position in its part's entries and whether the part is the layer's. 8 bytes where a `Hit` is 32: what a scan
/// keeps of every word it lists (`tiered`), the entry being read again from its place where the order needs it.
#[derive(Clone, Copy)]
struct Pos(u32, bool);

/// Entry positions of one part, in index order: a bucket's list, or every position.
#[derive(Clone, Copy)]
enum Positions<'i> {
    List(U32View<'i>),
    All(usize),
}

impl Positions<'_> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Positions::List(v) => v.len(),
            Positions::All(n) => *n,
        }
    }
    #[inline]
    fn at(&self, k: usize) -> usize {
        match self {
            Positions::List(v) => v.at(k) as usize,
            Positions::All(_) => k,
        }
    }
}

/// Streaming direct-read sliding window over `EntsView::Cached` for monotonically ascending
/// bucket scans (`Merge`), lazily allocated inside `ScanScratch` and density-adaptive
/// (32 KiB for dense buckets, 4 KiB for sparse buckets) so `SpeedFirst` and short `MemoryFirst`
/// buckets allocate 0 B while long sequential scans avoid per-entry `BlockCache` locks and never
/// evict hot model blocks.
struct EntWindow {
    start_idx: usize,
    count: usize,
    chunk_ents: usize,
    buf: Vec<u8>,
}

impl Default for EntWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl EntWindow {
    const MAX_ENTS: usize = 1365; // 32,760 bytes (~32 KiB)
    const SPARSE_ENTS: usize = 170; // 4,080 bytes (~4 KiB)

    fn new() -> Self {
        Self { start_idx: 0, count: 0, chunk_ents: Self::SPARSE_ENTS, buf: Vec::new() }
    }

    fn reset(&mut self, bucket_len: usize, total_ents: usize, use_stream: bool) {
        self.start_idx = 0;
        self.count = 0;
        self.chunk_ents = if bucket_len.saturating_mul(64) >= total_ents {
            Self::MAX_ENTS
        } else {
            Self::SPARSE_ENTS
        };
        if use_stream {
            let need = self.chunk_ents * ENT_BYTES;
            if self.buf.len() < need {
                self.buf.resize(need, 0);
            }
        }
    }

    #[inline]
    fn get_cached(&self, i: usize) -> Option<Ent> {
        if i >= self.start_idx && i - self.start_idx < self.count {
            let p = (i - self.start_idx) * ENT_BYTES;
            let chunk: &[u8; ENT_BYTES] = self.buf[p..p + ENT_BYTES].try_into().unwrap();
            Some(Ent::from_le(chunk))
        } else {
            None
        }
    }

    fn get_or_refill(&mut self, file: &crate::block_cache::BlockFile, base_off: usize, total: usize, i: usize) -> Ent {
        if let Some(e) = self.get_cached(i) {
            return e;
        }
        assert!(i < total, "entry index out of bounds");
        let take = (total - i).min(self.chunk_ents);
        let bytes = take * ENT_BYTES;
        file.read_direct_exact_at(base_off + i * ENT_BYTES, &mut self.buf[..bytes]);
        self.start_idx = i;
        self.count = take;
        let chunk: &[u8; ENT_BYTES] = self.buf[..ENT_BYTES].try_into().unwrap();
        Ent::from_le(chunk)
    }
}

/// Chunked cursor for sequential `Positions::List(U32View::Cached)` reads inside `Merge`,
/// lazily allocated only when reading through `BlockCache` (`MemoryFirst`).
struct PosBuf {
    start: usize,
    len: usize,
    buf: Vec<u32>,
    raw: Vec<u8>,
}

impl Default for PosBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl PosBuf {
    const CHUNK: usize = 1024;

    fn new() -> Self {
        Self { start: 0, len: 0, buf: Vec::new(), raw: Vec::new() }
    }

    #[inline]
    fn reset(&mut self) {
        self.start = 0;
        self.len = 0;
    }

    #[inline]
    fn at(&mut self, a: &Positions<'_>, k: usize, direct: bool) -> usize {
        if let Positions::List(U32View::Cached { file, off, n }) = *a {
            if k >= self.start && k - self.start < self.len {
                return self.buf[k - self.start] as usize;
            }
            assert!(k < n, "u32 view index out of bounds");
            let take = (n - k).min(Self::CHUNK);
            if self.buf.len() < take {
                self.buf.resize(take, 0);
            }
            let bytes = take * 4;
            if self.raw.len() < bytes {
                self.raw.resize(bytes, 0);
            }
            if direct {
                file.read_direct_exact_at(off + k * 4, &mut self.raw[..bytes]);
            } else {
                file.read_exact_at(off + k * 4, &mut self.raw[..bytes]);
            }
            for (dst, c) in self.buf[..take].iter_mut().zip(self.raw[..bytes].chunks_exact(4)) {
                *dst = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            }
            self.start = k;
            self.len = take;
            return self.buf[0] as usize;
        }
        a.at(k)
    }
}

#[derive(Default)]
struct MergeScratch {
    pos_buf: PosBuf,
    ent_win: EntWindow,
}

/// Reusable transient buffers for prediction bucket scans across cuts in one `PredJob`.
/// Holds empty `Vec`s / `None` by default so `SpeedFirst` allocates 0 B for streaming buffers.
#[derive(Default)]
pub(crate) struct ScanScratch {
    seen: HashSet<u32>,
    merge: MergeScratch,
    ahead: Ahead,
    run: run::RunScratch,
}

/// The entries of the two parts' position lists in index order: a merge of two sorted runs, the core's entries of a replaced reading left out.
/// The layer's entries are few and the core's many, so the core's run before the layer's next entry is found by a galloping search and
/// then handed out without a comparison.
struct Merge<'i> {
    idx: &'i Index,
    /// The core's entries, its `rd_to_lex` and the lexicon's keys, each found once for the whole scan.
    ents: EntsView<'i>,
    rds: U32View<'i>,
    keys: crate::Keys<'i>,
    a: Positions<'i>,
    b: Positions<'i>,
    ai: usize,
    bi: usize,
    /// How many of the core's next entries come before the layer's next entry.
    run: usize,
    use_stream: bool,
}

struct MergeAll<'i> {
    merge: Merge<'i>,
    scratch: MergeScratch,
}

impl Iterator for MergeAll<'_> {
    type Item = Hit;
    #[inline]
    fn next(&mut self) -> Option<Hit> {
        self.merge.next_pos(&mut self.scratch).map(|p| self.merge.hit_scan(&mut self.scratch, p))
    }
}

impl<'i> Merge<'i> {
    fn new_with_scratch(idx: &'i Index, a: Positions<'i>, b: Positions<'i>, scratch: &mut MergeScratch) -> Merge<'i> {
        let ents = idx.core.ents.view();
        let use_stream = matches!(ents, EntsView::Cached { .. }) && a.len() > 32;
        scratch.pos_buf.reset();
        scratch.ent_win.reset(a.len(), ents.len(), use_stream);
        Merge {
            idx,
            ents,
            rds: idx.core.rd_to_lex.all(),
            keys: idx.lex.keys(),
            a,
            b,
            ai: 0,
            bi: 0,
            run: 0,
            use_stream,
        }
    }

    /// The entry at `p` during the sequential scan (refills the 32 KiB / 4 KiB direct-read window on `Cached`).
    #[inline]
    fn hit_scan(&self, scratch: &mut MergeScratch, p: Pos) -> Hit {
        match (&self.idx.layer, p.1) {
            (Some(l), true) => Hit(l.ents[p.0 as usize], true),
            _ => {
                if self.use_stream {
                    if let EntsView::Cached { file, off, n } = self.ents {
                        return Hit(scratch.ent_win.get_or_refill(file, off, n, p.0 as usize), false);
                    }
                }
                Hit(self.ents.get(p.0 as usize), false)
            }
        }
    }

    /// The entry at `p` (checks the sliding window first, falling back to `EntsView::get` for post-scan sorts).
    #[inline]
    fn hit(&self, scratch: &MergeScratch, p: Pos) -> Hit {
        match (&self.idx.layer, p.1) {
            (Some(l), true) => Hit(l.ents[p.0 as usize], true),
            _ => {
                if let Some(e) = scratch.ent_win.get_cached(p.0 as usize) {
                    return Hit(e, false);
                }
                Hit(self.ents.get(p.0 as usize), false)
            }
        }
    }

    /// The lexicon's index of the entry's reading (both parts keep the lexicon's numbering of a reading the layer took over).
    #[inline]
    fn lex_r(&self, h: &Hit) -> u32 {
        match (&self.idx.layer, h.1) {
            (Some(l), true) => l.rd_to_lex[h.0.rd as usize],
            _ => self.rds.at(h.0.rd as usize),
        }
    }

    /// The syllable ids of the entry's reading (`Index::hsyl_ids`).
    #[inline]
    fn syl_ids(&self, h: &Hit) -> KeyIds<'i> {
        self.keys.key_of(self.lex_r(h) as usize)
    }

    /// Whether the zhuyin prediction list leaves the entry out (`lm::PredExcl`): one bit test for every word but the few with such a reading.
    #[inline]
    fn excluded(&self, h: &Hit) -> bool {
        let x = &self.idx.excl;
        x.has_word(h.0.wix) && x.contains(h.0.wix, self.lex_r(h))
    }

    /// The place of the next entry, in index order (`hit_scan` / `hit` reads the entry).
    fn next_pos(&mut self, scratch: &mut MergeScratch) -> Option<Pos> {
        let (idx, ents) = (self.idx, self.ents);
        let Some(l) = &idx.layer else {
            let k = self.ai;
            self.ai += 1;
            return (k < self.a.len()).then(|| Pos(scratch.pos_buf.at(&self.a, k, self.use_stream) as u32, false));
        };
        if self.use_stream {
            // Streaming two-pointer merge: every element of `a` is visited sequentially through `pos_buf` +
            // `ent_win`, avoiding galloping's random `BlockCache` probes across 13 MiB `ents` / 4.8 MiB `buckets`.
            let n = self.a.len();
            let m = self.b.len();
            loop {
                while self.ai < n {
                    let i = scratch.pos_buf.at(&self.a, self.ai, true);
                    if l.dead_ents[i / 64] >> (i % 64) & 1 == 0 {
                        break;
                    }
                    self.ai += 1;
                }
                if self.ai >= n {
                    if self.bi < m {
                        let yi = self.b.at(self.bi);
                        self.bi += 1;
                        return Some(Pos(yi as u32, true));
                    }
                    return None;
                }
                let i = scratch.pos_buf.at(&self.a, self.ai, true);
                if self.bi >= m {
                    self.ai += 1;
                    return Some(Pos(i as u32, false));
                }
                let yi = self.b.at(self.bi);
                let y = l.ents[yi];
                let x = self.hit_scan(scratch, Pos(i as u32, false)).0;
                let core_before = y.lp.partial_cmp(&x.lp).unwrap_or(Ordering::Equal)
                    .then(x.wlen.cmp(&y.wlen))
                    .then(if x.rd < l.ins[y.rd as usize] { Ordering::Less } else { Ordering::Greater })
                    == Ordering::Less;
                if core_before {
                    self.ai += 1;
                    return Some(Pos(i as u32, false));
                }
                self.bi += 1;
                return Some(Pos(yi as u32, true));
            }
        }
        loop {
            if self.run == 0 {
                let n = self.a.len();
                if self.bi < self.b.len() {
                    let yi = self.b.at(self.bi);
                    let y = l.ents[yi];
                    // The same order as inside a part; two entries of different parts never share a reading, so the reading decides before the word.
                    let before = |k: usize| {
                        let x = ents.get(self.a.at(k));
                        y.lp.partial_cmp(&x.lp).unwrap_or(Ordering::Equal).then(x.wlen.cmp(&y.wlen)).then(if x.rd < l.ins[y.rd as usize] { Ordering::Less } else { Ordering::Greater }) == Ordering::Less
                    };
                    // Gallop: `lo` is before the layer's entry, `hi` is not (or is the end); then a binary search between them.
                    let mut end = self.ai;
                    if end < n && before(end) {
                        let (mut lo, mut hi, mut step) = (end, end + 1, 1);
                        while hi < n && before(hi) {
                            lo = hi;
                            step *= 2;
                            hi = (hi + step).min(n);
                        }
                        let (mut left, mut right) = (lo + 1, hi);
                        while left < right {
                            let mid = (left + right) / 2;
                            if before(mid) { left = mid + 1 } else { right = mid }
                        }
                        end = left;
                    }
                    self.run = end - self.ai;
                    if self.run == 0 {
                        self.bi += 1;
                        return Some(Pos(yi as u32, true));
                    }
                } else if self.ai < n {
                    self.run = n - self.ai;
                } else {
                    return None;
                }
            }
            let i = scratch.pos_buf.at(&self.a, self.ai, self.use_stream);
            self.ai += 1;
            self.run -= 1;
            if l.dead_ents[i / 64] >> (i % 64) & 1 == 0 {
                return Some(Pos(i as u32, false));
            }
        }
    }
}

impl Index {
    /// Whether both parts of `o` are this index's (`IndexCore::same_as`, `IndexLayer::same_as`): the first field that differs.
    #[cfg(test)]
    pub(crate) fn same_parts(&self, o: &Index) -> Result<(), String> {
        self.core.same_as(&o.core)?;
        match (&self.layer, &o.layer) {
            (None, None) => Ok(()),
            (Some(a), Some(b)) => a.same_as(b),
            _ => Err("layer".into()),
        }
    }

    /// The index of `lex`, built whole (its own core part; `CappedLexicon::predict_index` is the one that shares the core part).
    pub fn new(lex: &CappedLexicon, lm: &Lm) -> Index {
        Index::over(Arc::new(lex.index_core(lm)), lex, lm)
    }

    /// The index of `capped` over the core's part `core` (of the same capped core).
    pub(crate) fn over(core: Arc<IndexCore>, capped: &CappedLexicon, lm: &Lm) -> Index {
        let layer = capped.base().has_layer().then(|| IndexLayer::new(&core, capped, lm));
        let (lex, excl) = (capped.base().clone(), capped.pred_excl().clone());
        let order = run::LayerOrder::build(&core, layer.as_ref(), &lex, &excl, lm);
        Index { core, layer, lex, excl, order, starts: Default::default() }
    }

    /// Whether `chars` equals a syllable in `syls` once its tone is stripped (docs/spec/prediction.md §6).
    pub fn has_toneless_syllable(&self, chars: &[char]) -> bool {
        self.core.toneless.contains(chars) || self.layer.as_ref().is_some_and(|l| l.toneless.contains(chars))
    }

    #[inline]
    fn syl(&self, s: u32) -> Option<&Syl> {
        syl_in(&self.core.syls, self.layer.as_ref().map_or(&[], |l| &l.syls), s)
    }

    #[inline]
    pub(crate) fn hword(&self, h: Hit) -> WordBuf<'_> {
        self.lex.word_by_wix(h.0.wix)
    }

    /// The lexicon's reading of the entry; `core_rd` reads the core's `rd_to_lex`.
    #[inline]
    fn lex_reading(&self, h: Hit, core_rd: impl FnOnce(usize) -> u32) -> usize {
        let r = match (&self.layer, h.1) {
            (Some(l), true) => l.rd_to_lex[h.0.rd as usize],
            _ => core_rd(h.0.rd as usize),
        };
        r as usize
    }

    /// The syllable ids of the entry's reading.
    #[inline]
    fn hsyl_ids(&self, h: Hit) -> KeyIds<'_> {
        self.lex.reading_syl_ids(self.lex_reading(h, |i| self.core.rd_to_lex.get(i)))
    }

    /// `hsyl_ids` for a sweep at load, read through its views.
    #[inline]
    fn hsyl_ids_view<'v>(&self, v: &'v IndexStartupView<'_>, h: Hit) -> KeyIds<'v> {
        v.lex.reading_syl_ids(self.lex_reading(h, |i| v.rd_to_lex.get(i)))
    }

    /// The load-time views of the words and readings this index reads from files (`IndexStartupView`).
    pub(crate) fn startup_view(&self) -> IndexStartupView<'_> {
        IndexStartupView { lex: self.lex.startup_view(), rd_to_lex: self.core.rd_to_lex.startup_view() }
    }

    /// The same of the core's entries, for a sweep that looks them up by position (`word_pids`); a walk over all of them reads past the cache as it is.
    pub(crate) fn ents_startup_view(&self) -> EntsStartupView<'_> {
        self.core.ents.startup_view()
    }

    /// The entry's reading as a sort key over both parts: the place among the core's readings first, a layer reading before the core reading
    /// at its place.
    #[inline]
    fn rk(&self, h: Hit) -> u64 {
        match (&self.layer, h.1) {
            (Some(l), true) => l.rk(h.0.rd),
            _ => core_rk(h.0.rd),
        }
    }

    #[inline]
    pub(crate) fn hlp(&self, h: Hit) -> f64 {
        h.0.lp
    }

    #[inline]
    pub(crate) fn hwlen(&self, h: Hit) -> usize {
        h.0.wlen as usize
    }

    pub(crate) fn reading_names(&self, h: Hit) -> Vec<String> {
        self.names_of(self.hsyl_ids(h))
    }

    fn names_of(&self, ids: KeyIds<'_>) -> Vec<String> {
        ids.iter().map(|s| self.lex.syl_names()[s as usize].clone()).collect()
    }

    /// The positions of the live core entries on the chain that starts at `first` (a word's entries, best first); `more`: the word has several.
    fn live_chain(&self, first: Option<u32>, more: bool) -> impl Iterator<Item = u32> + '_ {
        let dead = |pos: u32| self.layer.as_ref().is_some_and(|l| l.dead_ents[pos as usize / 64] >> (pos % 64) & 1 == 1);
        std::iter::successors(first, move |&pos| if more { self.core.lpz.next(pos) } else { None }).filter(move |&pos| !dead(pos))
    }

    /// The live core entries of the word with model id `wid`, by position, best first.
    fn core_of_wid(&self, wid: u32) -> impl Iterator<Item = u32> + '_ {
        let c = &self.core.lpz;
        let leaf = c.leaf_by_wid.get(wid as usize).copied().filter(|&v| v != LEAF_NONE);
        self.live_chain(leaf.map(|_| c.pos_by_wid[wid as usize]), leaf.is_some_and(|v| v & LEAF_MULTI != 0))
    }

    /// The live core entries of the word `wix`, by position, best first.
    fn core_of_wix(&self, wix: u32) -> impl Iterator<Item = u32> + '_ {
        self.live_chain(self.core.lpz.first_by_wix.get(wix as usize).copied().filter(|&f| f != NO_ENT), true)
    }

    /// The layer's entries of the word with model id `wid`, best first.
    fn layer_of_wid(&self, wid: u32) -> impl Iterator<Item = Hit> + '_ {
        self.layer.iter().filter(move |l| l.lpz.has_wid(wid)).flat_map(move |l| l.lpz.of_wid(wid).map(|i| Hit(l.ents[i as usize], true)))
    }

    /// Precomputes a bitmask of `LpzCore` leaf indices whose syllable body matches sorted `allowed_bodies`.
    /// Returns `None` when `LpzCore::fast` is off (e.g., small indices without fast prefix tables).
    fn first_body_leaf_mask(&self, allowed_bodies: &[u32], syl_body: impl Fn(usize) -> Option<u32>) -> Option<FirstBodyLeafMask> {
        let c = &self.core.lpz;
        if !c.fast {
            return None;
        }
        let mut words = vec![0u64; c.tabs.len().div_ceil(64)];
        for (s, syl) in self.core.syls.iter().enumerate() {
            let Some(syl) = syl.as_ref() else { continue };
            if !syl_body(s).is_some_and(|b| allowed_bodies.binary_search(&b).is_ok()) {
                continue;
            }
            if let Some(&leaf) = c.ids.get(&syl.chars) {
                let i = leaf as usize;
                words[i / 64] |= 1u64 << (i % 64);
            }
        }
        Some(FirstBodyLeafMask { words })
    }

    /// Best live entry for `wid` whose character length is in `min_len..=max_len` and whose first syllable
    /// body belongs to sorted `allowed_first_bodies` (when `Some`). Used by Flypy bigram completions.
    fn best_wid_entry_matching(
        &self,
        wid: u32,
        min_len: usize,
        max_len: usize,
        syl_body: impl Fn(usize) -> Option<u32>,
        allowed_first_bodies: Option<&[u32]>,
        leaf_mask: Option<&FirstBodyLeafMask>,
    ) -> Option<Hit> {
        let c = &self.core.lpz;
        if !c.fast {
            return None;
        }
        let matches = |h: Hit| -> bool {
            let syls = self.hsyl_ids(h);
            if syls.len() != h.0.wlen as usize {
                return false;
            }
            match allowed_first_bodies {
                Some(bodies) => syls
                    .first()
                    .and_then(|s| syl_body(s as usize))
                    .is_some_and(|b| bodies.binary_search(&b).is_ok()),
                None => true,
            }
        };

        // One word, one length: the first live entry decides for all.
        let fits = |h: &Hit| (min_len..=max_len).contains(&(h.0.wlen as usize));
        // A word with one entry is left out by the leaf of its first syllable, without reading the entry.
        let left_out = |v: u16| v & LEAF_MULTI == 0 && leaf_mask.is_some_and(|m| !m.contains(v));
        let core = c.leaf_by_wid.get(wid as usize).filter(|&&v| v != LEAF_NONE && !left_out(v)).and_then(|_| {
            self.core_of_wid(wid).map(|pos| Hit(self.core.ents.get(pos as usize), false)).take_while(fits).find(|&h| matches(h))
        });
        let layer = self.layer_of_wid(wid).take_while(fits).find(|&h| matches(h));
        better(core, layer)
    }

    /// The Double Pinyin walk under a first syllable: `f(model id, count, entry)`, by ascending id, for every successor of the context with a count that has
    /// live entries of `len` characters whose first syllable's body (`syl_body`) is one of `bodies` (sorted): `entry` is the best of them.
    pub(crate) fn seen_under(&self, ctx: &PlainCtx<'_>, bodies: &[u32], len: std::ops::RangeInclusive<usize>, syl_body: impl Fn(usize) -> Option<u32>, f: impl FnMut(u32, u32, Hit)) {
        self.seen_under_scan(ctx, bodies, len, syl_body, f)
    }

    /// `seen_under` over the context's whole row.
    fn seen_under_scan(&self, ctx: &PlainCtx<'_>, bodies: &[u32], len: std::ops::RangeInclusive<usize>, syl_body: impl Fn(usize) -> Option<u32>, mut f: impl FnMut(u32, u32, Hit)) {
        let mask = self.first_body_leaf_mask(bodies, &syl_body);
        for (wid, k) in ctx.seen().filter(|e| e.0 >= 2) {
            if let Some(h) = self.best_wid_entry_matching(wid, *len.start(), *len.end(), &syl_body, Some(bodies), mask.as_ref()) {
                f(wid, k, h);
            }
        }
    }

    /// The best live entry of `len` characters of the word with model id `wid`.
    pub(crate) fn best_of_wid(&self, wid: u32, len: std::ops::RangeInclusive<usize>) -> Option<Hit> {
        self.best_wid_entry_matching(wid, *len.start(), *len.end(), |_| None, None, None)
    }

    /// Best live entry for `wid` in O(1) via `LpzCore::pos_by_wid` and `LayerLpz::of_wid` (0 B extra memory).
    pub(crate) fn primary_wid_entry(&self, wid: u32) -> Option<(String, f64, Vec<String>)> {
        if !self.core.lpz.fast {
            return None;
        }
        let core = self.core_of_wid(wid).next().map(|pos| Hit(self.core.ents.get(pos as usize), false));
        let best = better(core, self.layer_of_wid(wid).next());
        best.map(|h| (self.hword(h).to_string(), h.0.lp, self.reading_names(h)))
    }

    /// Whether `word` has two or more distinct live readings in the index (0 B extra memory).
    pub(crate) fn word_has_multiple_readings(&self, word: &str) -> bool {
        let Some(wix) = self.lex.find_wix(word) else {
            return false;
        };
        let core = self.core_of_wix(wix).map(|pos| self.core.rd_to_lex.get(self.core.ents.get(pos as usize).rd as usize));
        let layer = self.layer.iter().flat_map(|l| l.lpz.of_wix(wix).map(|i| l.rd_to_lex[l.ents[i as usize].rd as usize]));
        let mut rds = core.chain(layer);
        let first = rds.next();
        rds.any(|r| Some(r) != first)
    }

    /// The entries of the bucket of `prefix`, in index order.
    fn bucket_with_scratch<'i>(&'i self, prefix: &[char], scratch: &mut MergeScratch) -> Option<Merge<'i>> {
        let a = self.core.by_prefix.get(prefix);
        let b = self.layer.as_ref().and_then(|l| l.bucket_slice(prefix)).map(U32View::Native);
        let none = U32View::Native(&[]);
        (a.is_some() || b.is_some()).then(|| Merge::new_with_scratch(self, Positions::List(a.unwrap_or(none)), Positions::List(b.unwrap_or(none)), scratch))
    }

    /// Every entry, in index order.
    fn all(&self) -> impl Iterator<Item = Hit> + '_ {
        let mut scratch = MergeScratch::default();
        let merge = Merge::new_with_scratch(
            self,
            Positions::All(self.core.ents.len()),
            Positions::All(self.layer.as_ref().map_or(0, |l| l.ents.len())),
            &mut scratch,
        );
        MergeAll { merge, scratch }
    }
}

// ---------- the per-prefix tables and by-word lookups of `lp_z` (contract slowkey-1) ----------
//
// For a tail that is one unfinished unit, the words `compat_words` returns are the distinct words of the bucket of the unit's characters `p`, each
// with the score of its first (highest-scored) entry in the bucket. A word's entries are sorted by score, so that is the best score of any live entry
// of the word whose first syllable starts with `p`. `lp_z` is a sum over those words; `Scorer::lp_z` reads it as the words the context has seen
// (found one by one from the model's row of the context, or the count table's rows) plus a total over the whole set that is read from the tables
// below (digits.rs `lp_z_split`). The tables hold, per prefix, the pieces of that total that do not depend on the context.

/// `LpzCore::first_by_wix`, `pos_by_wid`: the word has no entry.
const NO_ENT: u32 = u32::MAX;
/// `LpzCore::leaf_by_wid`: the word has no entry in the core part / has more than one (the entry of the lookup is its best, the others are on the chain).
const LEAF_NONE: u16 = 0xFFFF;
const LEAF_MULTI: u16 = 0x8000;

/// Fixed-size scalar sums over the words of one prefix, for the two profiles `[chat or none, formal]`
/// (the Kneser-Ney beta `Lm::unigram_back` blends with differs). Per-class emit sums are stored in flat
/// `tab_off`/`ecw`/`ev` arrays on `LpzCore` and `LayerLpz` (H1/H4, zero per-prefix heap allocations).
#[derive(Default, Clone, Copy)]
pub(crate) struct PrefixTabHead {
    /// Compatible words (signed delta in `LayerLpz`).
    n: i64,
    /// Σ pb of all the words, added in bucket order.
    all: [f64; 2],
    /// The same over the words with no class / with a class, each in bucket order.
    nocls: [f64; 2],
    cls: [f64; 2],
}

impl PrefixTabHead {
    /// `n`, `all`, `nocls`, `cls`: the element of the section `sum_head`.
    pub(crate) fn to_le(self) -> [u8; 56] {
        let mut b = [0; 56];
        b[..8].copy_from_slice(&self.n.to_le_bytes());
        for (at, x) in b[8..].as_chunks_mut::<8>().0.iter_mut().zip(self.all.iter().chain(&self.nocls).chain(&self.cls)) {
            *at = x.to_bits().to_le_bytes();
        }
        b
    }
    pub(crate) fn from_le(b: &[u8; 56]) -> PrefixTabHead {
        let x = |i: usize| f64::from_bits(crate::le64(b, 8 + 8 * i));
        PrefixTabHead { n: crate::le64(b, 0) as i64, all: [x(0), x(1)], nocls: [x(2), x(3)], cls: [x(4), x(5)] }
    }
    /// Finite sums of at most `words` words.
    pub(crate) fn is_sound(&self, words: usize) -> bool {
        (0..=words as i64).contains(&self.n) && self.all.iter().chain(&self.nocls).chain(&self.cls).all(|x| x.is_finite())
    }

    /// One word joins (`plus`) or leaves the prefix: its `pb` for both profiles and its class term. `e` is the per-class `emit` sum the caller keeps.
    #[inline]
    pub(crate) fn put(&mut self, plus: bool, pb: [f64; 2], class: Option<(usize, f64)>, e: &mut impl FnMut(usize, f64)) {
        let s = if plus { 1.0 } else { -1.0 };
        self.n += s as i64;
        for i in 0..2 {
            self.all[i] += s * pb[i];
            match class {
                Some(_) => self.cls[i] += s * pb[i],
                None => self.nocls[i] += s * pb[i],
            }
        }
        if let Some((cw, em)) = class {
            e(cw, s * em);
        }
    }
}

/// Upper bound on cached `CompactDigitWords` entries per `IndexCore` (`CORE-HEAP-SLIM-1` §1.2).
pub(crate) const MAX_DIGIT_WORDS_CACHE: usize = 4;

/// What the core part of the index keeps for `lp_z`: the prefix tables and the lookups of a word's entries by model id and by `wix`.
#[derive(Default)]
pub(crate) struct LpzCore {
    /// Prefix (the characters, as `by_prefix` keys them) -> its number.
    ids: HashMap<Vec<char>, u32>,
    /// The number of the prefix one character shorter (`NO_ENT` for one character), and the length.
    parent: Box<[u32]>,
    depth: Box<[u16]>,
    tabs: Box<[PrefixTabHead]>,
    /// Flat per-prefix CSR offsets into `ecw`/`ev` (`len == tabs.len() + 1` when `fast`, empty when `default()`).
    tab_off: Box<[u32]>,
    ecw: Box<[u16]>,
    ev: Box<[f64]>,
    /// By model id (the successor ids of the model's rows are ascending, so a scan reads these in address order): the number of the full first
    /// syllable of the word's best entry (`LEAF_NONE`: no entry), `LEAF_MULTI` set when the word has more entries, and that entry's position.
    leaf_by_wid: Box<[u16]>,
    pos_by_wid: Box<[u32]>,
    /// By `wix`: the position of the word's best entry (`NO_ENT`: none); `chain` links the entries of a word with several, `(position, the next
    /// position)` sorted by position (the next entry has the same or a lower score).
    first_by_wix: Box<[u32]>,
    chain: Box<[(u32, u32)]>,
    /// By the index of `chain`: the number of the full first syllable of the entry the link leads to (`leaf_by_wid`'s numbering), so walking a
    /// word's chain tests an entry's first syllable without reading its reading (PERKEY-LOOKUP-1 §1.5; 2 bytes a link, about 42 KiB shipped).
    chain_leaf: Box<[u16]>,
    /// False when the prefixes do not fit the lookups' numbers; `Scorer::lp_z` then sums the whole bucket.
    fast: bool,
}

impl LpzCore {
    #[inline]
    fn class_slice(&self, pid: usize) -> (&[u16], &[f64]) {
        let (Some(&s), Some(&e)) = (self.tab_off.get(pid), self.tab_off.get(pid + 1)) else {
            return (&[], &[]);
        };
        let (s, e) = (s as usize, e as usize);
        if s > e || e > self.ecw.len() || e > self.ev.len() {
            return (&[], &[]);
        }
        (&self.ecw[s..e], &self.ev[s..e])
    }

    fn is_prefix(&self, p: u32, leaf: u32) -> bool {
        let (dp, mut dl) = (self.depth[p as usize], self.depth[leaf as usize]);
        if dl < dp {
            return false;
        }
        let mut x = leaf;
        while dl > dp {
            x = self.parent[x as usize];
            dl -= 1;
        }
        x == p
    }

    fn next(&self, pos: u32) -> Option<u32> {
        self.chain.binary_search_by_key(&pos, |c| c.0).ok().map(|i| self.chain[i].1)
    }

    /// `next`, with the first-syllable leaf of the entry it leads to.
    fn next_leaf(&self, pos: u32) -> Option<(u32, u32)> {
        self.chain.binary_search_by_key(&pos, |c| c.0).ok().map(|i| (self.chain[i].1, self.chain_leaf[i] as u32))
    }

    pub(crate) fn build_from_with_view(
        base: &crate::LexStartupView<'_>,
        ents: EntsView<'_>,
        syls: &[Option<Syl>],
        rd_to_lex: U32View<'_>,
        by_prefix: PrefixesView<'_>,
        lm: &Lm,
        sv: &crate::lm::LmStartupView<'_>,
    ) -> LpzCore {
        // Sorted, as the table keeps them.
        let keys = by_prefix.keys();
        if keys.len() >= 0x7FFF || ents.len() >= NO_ENT as usize || keys.iter().any(|k| k.len() > 255) {
            return LpzCore::default();
        }
        let np = keys.len();
        let slots = lm.class_slots();
        let Some(total_dense) = np.checked_mul(slots) else {
            return LpzCore::default();
        };
        let mut ids: HashMap<Vec<char>, u32> = HashMap::with_capacity(np);
        for (i, k) in keys.iter().enumerate() {
            ids.insert(k.clone(), i as u32);
        }
        ids.shrink_to_fit();
        let parent: Box<[u32]> = keys.iter().map(|k| if k.len() > 1 { ids.get(&k[..k.len() - 1]).copied().unwrap_or(NO_ENT) } else { NO_ENT }).collect();
        let depth: Box<[u16]> = keys.iter().map(|k| k.len() as u16).collect();
        // The number of an entry's full first syllable (without tone): every prefix of it is a key of `by_prefix`.
        // `keys.len() < 0x7FFF` above guarantees every valid leaf id fits in `u16` (halving `leaf_of` to ~1.08 MiB < 2 MiB).
        const NO_LEAF: u16 = u16::MAX;
        let syl_leaf: Vec<u16> = syls.iter().map(|y| y.as_ref().and_then(|y| ids.get(&y.chars)).map_or(NO_LEAF, |&i| i as u16)).collect();
        let leaf_of: Vec<u16> = ents
            .iter()
            .map(|e| base.reading_syl_ids(rd_to_lex.at(e.rd as usize) as usize).first().map_or(NO_LEAF, |s| syl_leaf[s as usize]))
            .collect();
        if leaf_of.contains(&NO_LEAF) {
            return LpzCore::default();
        }
        // By word (`last` is transient and paged at 1 MiB/page so dropping it leaves no `Malloc Large (empty)`).
        let nw = ents.iter().map(|e| e.wix as usize + 1).max().unwrap_or(0);
        let (mut first_by_wix, mut last) = (vec![NO_ENT; nw], PagedU32::new(nw, NO_ENT));
        let mut chain: Vec<(u32, u32)> = Vec::new();
        for (pos, e) in ents.iter().enumerate() {
            let w = e.wix as usize;
            if first_by_wix[w] == NO_ENT {
                first_by_wix[w] = pos as u32;
            } else {
                chain.push((last.get(w), pos as u32));
            }
            last.set(w, pos as u32);
        }
        drop(last);
        chain.sort_unstable_by_key(|c| c.0);
        let chain_leaf: Box<[u16]> = chain.iter().map(|c| leaf_of[c.1 as usize]).collect();
        let nid = ents.iter().filter(|e| e.wid != u32::MAX).map(|e| e.wid as usize + 1).max().unwrap_or(0);
        let (mut leaf_by_wid, mut pos_by_wid) = (vec![LEAF_NONE; nid], vec![NO_ENT; nid]);
        for (pos, e) in ents.iter().enumerate().filter(|(_, e)| e.wid != u32::MAX) {
            let w = e.wid as usize;
            if leaf_by_wid[w] == LEAF_NONE {
                (leaf_by_wid[w], pos_by_wid[w]) = (leaf_of[pos], pos as u32);
            } else {
                leaf_by_wid[w] |= LEAF_MULTI;
            }
        }
        let mut me = LpzCore {
            ids,
            parent,
            depth,
            tabs: Box::new([]),
            tab_off: Box::new([]),
            ecw: Box::new([]),
            ev: Box::new([]),
            leaf_by_wid: leaf_by_wid.into_boxed_slice(),
            pos_by_wid: pos_by_wid.into_boxed_slice(),
            first_by_wix: first_by_wix.into_boxed_slice(),
            chain: chain.into_boxed_slice(),
            chain_leaf,
            fast: true,
        };
        // The tables: every entry, in index order, is the first of its word in the bucket of each of its prefixes that no earlier entry of the word
        // has, so each prefix's sums come out in bucket order.
        // H1 (`SEC-3A-06`): single `PagedF64` (1 MiB/page) replaces 430 separate `Vec<f64>` allocations; skipped when `slots == 0`.
        let mut tabs: Vec<PrefixTabHead> = vec![PrefixTabHead::default(); np];
        let mut dense = PagedF64::new(total_dense);
        let (mut anc, mut earlier) = (Vec::new(), Vec::new());
        for (pos, e) in ents.iter().enumerate() {
            let leaf = u32::from(leaf_of[pos]);
            earlier.clear();
            let mut q = me.first_by_wix[e.wix as usize];
            while q != pos as u32 {
                earlier.push(u32::from(leaf_of[q as usize]));
                q = me.next(q).expect("an entry after the first of its word is on the chain");
            }
            anc.clear();
            let mut x = leaf;
            while x != NO_ENT {
                anc.push(x);
                x = me.parent[x as usize];
            }
            let wid = (e.wid != u32::MAX).then_some(e.wid);
            let mut word: Option<([f64; 2], Option<(usize, f64)>)> = None;
            for &pid in anc.iter().rev() {
                if earlier.iter().any(|&l| me.is_prefix(pid, l)) {
                    continue;
                }
                let (pb, class) = *word.get_or_insert_with(|| (sv.unigram_back_both(wid, e.lp), sv.class_emit(wid)));
                let base_idx = (pid as usize) * slots;
                tabs[pid as usize].put(true, pb, class, &mut |cw, v| {
                    if cw < slots {
                        dense.add_assign(base_idx + cw, v);
                    }
                });
            }
        }
        let mut tab_off: Vec<u32> = Vec::with_capacity(np + 1);
        let mut ecw: Vec<u16> = Vec::new();
        let mut ev: Vec<f64> = Vec::new();
        tab_off.push(0);
        for pid in 0..np {
            let base_idx = pid * slots;
            for cw in 0..slots {
                let v = dense.get(base_idx + cw);
                if v != 0.0 {
                    ecw.push(cw as u16);
                    ev.push(v);
                }
            }
            let Ok(off) = u32::try_from(ecw.len()) else {
                return LpzCore::default();
            };
            tab_off.push(off);
        }
        drop(dense);
        me.tabs = tabs.into_boxed_slice();
        me.tab_off = tab_off.into_boxed_slice();
        me.ecw = ecw.into_boxed_slice();
        me.ev = ev.into_boxed_slice();
        me
    }
}

/// The layer's part of the tables: how it changes the core's sums (the words it brings and the words whose core entries it replaces, for every
/// prefix of their entries) and the lookups of its own entries by `wix` and by model id.
#[derive(Default)]
struct LayerLpz {
    /// `(wix, position)` of every entry of the layer, sorted.
    by_wix: Vec<(u32, u32)>,
    /// `(model id, position)` of the layer's entries that have one, sorted; `wid_bits` has a bit per model id up to the largest.
    by_wid: Vec<(u32, u32)>,
    wid_bits: Vec<u64>,
    /// The prefixes of the layer's syllables the core has no bucket of, numbered after the core's.
    extra: HashMap<Vec<char>, u32>,
    /// Indexed by prefix number (the core's, then `extra`'s), with flat class slices (`delta_off`, `ecw`, `ev`; H4).
    delta: Box<[PrefixTabHead]>,
    delta_off: Box<[u32]>,
    ecw: Box<[u16]>,
    ev: Box<[f64]>,
}

impl LayerLpz {
    #[inline]
    fn class_slice(&self, pid: usize) -> (&[u16], &[f64]) {
        let (Some(&s), Some(&e)) = (self.delta_off.get(pid), self.delta_off.get(pid + 1)) else {
            return (&[], &[]);
        };
        let (s, e) = (s as usize, e as usize);
        if s > e || e > self.ecw.len() || e > self.ev.len() {
            return (&[], &[]);
        }
        (&self.ecw[s..e], &self.ev[s..e])
    }

    fn has_wid(&self, wid: u32) -> bool {
        self.wid_bits.get(wid as usize / 64).is_some_and(|b| b >> (wid % 64) & 1 == 1)
    }

    /// The layer's entries (positions) of the word.
    fn of_wix(&self, wix: u32) -> impl Iterator<Item = u32> + '_ {
        let lo = self.by_wix.partition_point(|x| x.0 < wix);
        self.by_wix[lo..].iter().take_while(move |x| x.0 == wix).map(|x| x.1)
    }

    fn of_wid(&self, wid: u32) -> impl Iterator<Item = u32> + '_ {
        let lo = self.by_wid.partition_point(|x| x.0 < wid);
        self.by_wid[lo..].iter().take_while(move |x| x.0 == wid).map(|x| x.1)
    }

    fn build(core: &IndexCore, lex: &Lexicon, ents: &[Ent], syls: &[Option<Syl>], rd_to_lex: &[u32], dead_ents: &[u64], lm: &Lm) -> LayerLpz {
        let c = &core.lpz;
        if !c.fast {
            return LayerLpz::default();
        }
        let n0 = c.tabs.len() as u32;
        let lex = lex.startup_view();
        let syl = |s: u32| syl_in(&core.syls, syls, s);
        let chars_of = |e: &Ent| -> &[char] { &lex.key_of(rd_to_lex[e.rd as usize] as usize).first().and_then(syl).expect("a listed reading has only zhuyin syllables").chars[..] };
        let mut by_wix: Vec<(u32, u32)> = ents.iter().enumerate().map(|(i, e)| (e.wix, i as u32)).collect();
        by_wix.sort_unstable();
        by_wix.shrink_to_fit();
        let mut by_wid: Vec<(u32, u32)> = ents.iter().enumerate().filter(|(_, e)| e.wid != u32::MAX).map(|(i, e)| (e.wid, i as u32)).collect();
        by_wid.sort_unstable();
        by_wid.shrink_to_fit();
        let mut wid_bits = vec![0u64; by_wid.last().map_or(0, |x| x.0 as usize / 64 + 1)];
        for &(w, _) in &by_wid {
            wid_bits[w as usize / 64] |= 1 << (w % 64);
        }
        let core_ents = core.ents.startup_view();
        let core_ents = core_ents.view();
        // The words whose contribution changes: the layer's words and the words of the core entries the layer replaces.
        let mut affected: Vec<u32> = ents.iter().map(|e| e.wix).collect();
        for (k, &word) in dead_ents.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                affected.push(core_ents.get(k * 64 + bits.trailing_zeros() as usize).wix);
                bits &= bits - 1;
            }
        }
        affected.sort_unstable();
        affected.dedup();
        let mut extra: HashMap<Vec<char>, u32> = HashMap::new();
        let mut pid_of = |chars: &[char]| -> u32 {
            match c.ids.get(chars) {
                Some(&p) => p,
                None => {
                    let k = extra.len() as u32;
                    *extra.entry(chars.to_vec()).or_insert(n0 + k)
                }
            }
        };
        let sv = lm.startup_view();
        let rd_view = core.rd_to_lex.startup_view();
        let core_rd_get = |i: usize| rd_view.get(i) as usize;
        let slots = lm.class_slots();
        let mut acc: HashMap<u32, (PrefixTabHead, Vec<f64>)> = HashMap::new();
        let (mut old, mut new): (Vec<(u32, f64)>, Vec<(u32, f64)>) = (Vec::new(), Vec::new());
        let best = |v: &mut Vec<(u32, f64)>, pid: u32, lp: f64| match v.iter_mut().find(|x| x.0 == pid) {
            Some(x) => x.1 = x.1.max(lp),
            None => v.push((pid, lp)),
        };
        for &w in &affected {
            (old.clear(), new.clear());
            let mut wid = None;
            if let Some(&f) = c.first_by_wix.get(w as usize).filter(|&&f| f != NO_ENT) {
                let mut pos = f;
                loop {
                    let e = &core_ents.get(pos as usize);
                    wid = wid.or((e.wid != u32::MAX).then_some(e.wid));
                    let dead = dead_ents[pos as usize / 64] >> (pos % 64) & 1 == 1;
                    let chars = &lex.reading_syl_ids(core_rd_get(e.rd as usize)).first().and_then(|s| core.syls[s as usize].as_ref()).expect("a listed reading has only zhuyin syllables").chars;
                    for j in 1..=chars.len() {
                        let pid = *c.ids.get(&chars[..j]).expect("every prefix of a core entry's first syllable is a bucket");
                        best(&mut old, pid, e.lp);
                        if !dead {
                            best(&mut new, pid, e.lp);
                        }
                    }
                    match c.next(pos) {
                        Some(n) => pos = n,
                        None => break,
                    }
                }
            }
            for i in by_wix.partition_point(|x| x.0 < w)..by_wix.len() {
                if by_wix[i].0 != w {
                    break;
                }
                let e = &ents[by_wix[i].1 as usize];
                wid = wid.or((e.wid != u32::MAX).then_some(e.wid));
                let chars = chars_of(e);
                for j in 1..=chars.len() {
                    let pid = pid_of(&chars[..j]);
                    best(&mut new, pid, e.lp);
                }
            }
            let mut pids: Vec<u32> = old.iter().chain(&new).map(|x| x.0).collect();
            pids.sort_unstable();
            pids.dedup();
            for pid in pids {
                let (o, n) = (old.iter().find(|x| x.0 == pid).map(|x| x.1), new.iter().find(|x| x.0 == pid).map(|x| x.1));
                if o.map(f64::to_bits) == n.map(f64::to_bits) {
                    continue;
                }
                let (tab, dense) = acc.entry(pid).or_insert_with(|| (PrefixTabHead::default(), vec![0.0; slots]));
                let class = sv.class_emit(wid);
                for (lp, plus) in [o.map(|l| (l, false)), n.map(|l| (l, true))].into_iter().flatten() {
                    tab.put(plus, sv.unigram_back_both(wid, lp), class, &mut |cw, v| {
                        if cw < dense.len() {
                            dense[cw] += v;
                        }
                    });
                }
            }
        }
        let total = n0 as usize + extra.len();
        extra.shrink_to_fit();
        let mut delta: Vec<PrefixTabHead> = vec![PrefixTabHead::default(); total];
        let mut delta_off: Vec<u32> = Vec::with_capacity(total + 1);
        let mut ecw: Vec<u16> = Vec::new();
        let mut ev: Vec<f64> = Vec::new();
        delta_off.push(0);
        for pid in 0..total {
            if let Some((tab, dense)) = acc.remove(&(pid as u32)) {
                delta[pid] = tab;
                for (cw, v) in dense.into_iter().enumerate() {
                    if v != 0.0 {
                        ecw.push(cw as u16);
                        ev.push(v);
                    }
                }
            }
            delta_off.push(u32::try_from(ecw.len()).expect("LayerLpz class array overflow"));
        }
        LayerLpz {
            by_wix,
            by_wid,
            wid_bits,
            extra,
            delta: delta.into_boxed_slice(),
            delta_off: delta_off.into_boxed_slice(),
            ecw: ecw.into_boxed_slice(),
            ev: ev.into_boxed_slice(),
        }
    }
}

/// What `Index::prefix_sums` hands out: one prefix's sums for one profile, the layer's part already added.
pub(crate) struct PSums<'a> {
    pub all: f64,
    pub nocls: f64,
    pub cls: f64,
    core_e: (&'a [u16], &'a [f64]),
    layer_e: (&'a [u16], &'a [f64]),
}

impl PSums<'_> {
    /// `f(class, Σ emit)` for every class with a non-zero sum, ascending by class.
    pub fn classes(&self, mut f: impl FnMut(usize, f64)) {
        let (mut i, mut j) = (0, 0);
        loop {
            let (a, b) = (self.core_e.0.get(i), self.layer_e.0.get(j));
            let (cw, v) = match (a, b) {
                (None, None) => return,
                (Some(&c), Some(&d)) if c == d => {
                    (i, j) = (i + 1, j + 1);
                    (c, self.core_e.1[i - 1] + self.layer_e.1[j - 1])
                }
                (Some(&c), Some(&d)) if d < c => {
                    j += 1;
                    (d, self.layer_e.1[j - 1])
                }
                (Some(&c), _) => {
                    i += 1;
                    (c, self.core_e.1[i - 1])
                }
                (None, Some(&d)) => {
                    j += 1;
                    (d, self.layer_e.1[j - 1])
                }
            };
            if v != 0.0 {
                f(cw as usize, v);
            }
        }
    }
}

/// Per prefix number, the sum over the sentence start's seen successors compatible with the prefix that `digits::Scorer::split_total` otherwise adds
/// up key by key, for the profile slots of `Index::prefix_sums` (docs/spec/english-mixed.md §7.3). The sentence start is the one context whose row
/// is walked again and again (192,638 successors), so its walk is done once, by `Index::start_totals`.
pub(crate) struct StartTotals {
    /// The context the totals are of: `Lm::context_of("<s>")`.
    cx: Ctx,
    tot: Box<[[f64; 2]]>,
    /// The best words of the row per prefix; `None` when the prefixes have no numbers, or the row has an edge without a count.
    rows: Option<run::StartRows>,
}

impl StartTotals {
    #[cfg(test)]
    pub(crate) fn same_as(&self, o: &StartTotals) -> bool {
        let rows = match (&self.rows, &o.rows) {
            (Some(a), Some(b)) => a.same_as(b),
            (a, b) => a.is_none() && b.is_none(),
        };
        self.cx == o.cx && self.tot.iter().flatten().map(|x| x.to_bits()).eq(o.tot.iter().flatten().map(|x| x.to_bits())) && rows
    }

    /// The best words after the context `cx` under the prefix numbered `pid`, when `cx` is the sentence start: how many there are, and the places of
    /// at most `run::START_K` (`run::StartRows`).
    fn row(&self, cx: Ctx, pid: u32, prof: usize) -> Option<(usize, &[u32])> {
        self.rows.as_ref().filter(|_| cx == self.cx)?.row(pid, prof)
    }

    /// The total of the prefix numbered `pid` in profile slot `prof`, when `cx` is the sentence start.
    #[inline]
    pub(crate) fn get(&self, cx: Ctx, pid: u32, prof: usize) -> Option<f64> {
        if cx != self.cx {
            return None;
        }
        self.tot.get(pid as usize).map(|t| t[prof])
    }
}

impl Index {
    /// The tables of the sentence start, made the first time.
    pub(crate) fn start_totals(&self, lm: &Lm) -> &StartTotals {
        self.starts.get_or_init(|| self.build_start_totals(lm))
    }

    /// The tables made from the layer, made again after a test has changed the layer by hand.
    #[cfg(test)]
    pub(crate) fn remake_order(&mut self, lm: &Lm) {
        self.order = run::LayerOrder::build(&self.core, self.layer.as_ref(), &self.lex, &self.excl, lm);
        self.starts = Default::default();
    }

    /// Whether `start_totals` has been asked for (tests).
    #[cfg(test)]
    pub(crate) fn has_start_totals(&self) -> bool {
        self.starts.get().is_some()
    }

    /// The sentence start's seen totals, bit for bit what the walk gives: one walk over the row in ascending model id adds every word to each of its
    /// prefixes once, with the score `seen_lp` has for the pair; the same walk keeps the best words of the prediction list per prefix. The sweep reads
    /// the model, the entries and the lexicon through load-time views, not through the block cache the keys use. Empty when the prefixes have no
    /// numbers (`lpz_fast`).
    fn build_start_totals(&self, lm: &Lm) -> StartTotals {
        let cx = lm.context_of("<s>");
        if !self.lpz_fast() {
            return StartTotals { cx, tot: Box::default(), rows: None };
        }
        let mut tot = vec![[0.0f64; 2]; self.n_pids()].into_boxed_slice();
        let ctx = lm.plain_ctx(cx);
        let pcs = ctx.pc_row();
        let sv = lm.startup_view();
        let (b, ents, lv) = (self.core.order.load_view(), self.ents_startup_view(), self.lex.startup_view());
        let word = |h: Hit| lv.word_by_wix(h.0.wix);
        let walk = run::StartWalk::new(self, &b, ents.view());
        let scores = [Profile::Chat, Profile::Formal].map(|p| lm.scores(lm.scoring(p), cx));
        let mut rows = run::StartFill::new(self.n_pids());
        // The word at hand: its live entries, best first; per prefix the score of the first of them, and the first one the list shows.
        let (mut live, mut best, mut shown) = (Vec::new(), Vec::<(u32, f64)>::new(), Vec::<(u32, u32, f64)>::new());
        let mut edges = 0;
        for (wid, k) in sv.seen(&ctx) {
            edges += 1;
            walk.entries(wid, &mut live);
            (best.clear(), shown.clear());
            for &(at, lp, left_out) in &live {
                for &pid in walk.pids(at) {
                    if best.iter().all(|b| b.0 != pid) {
                        best.push((pid, lp));
                    }
                    if !left_out && shown.iter().all(|b| b.0 != pid) {
                        shown.push((pid, at, lp));
                    }
                }
            }
            if best.is_empty() {
                continue;
            }
            let class = pcs.as_ref().and_then(|row| sv.class_emit(Some(wid)).map(|(cw, emit)| (row[cw], emit)));
            for &(pid, lp) in &best {
                let pbs = sv.unigram_back_both(Some(wid), lp);
                for (t, pb) in tot[pid as usize].iter_mut().zip(pbs) {
                    *t += ctx.seen_term(k, pb, class.map_or(pb, |(pc, emit)| ctx.mixed(pb, pc, emit)));
                }
            }
            for &(pid, at, lp) in &shown {
                let p = sv.unigram_back_both(Some(wid), lp).map(|pb| run::seen_p(&ctx, k, pb));
                rows.add(&walk, &word, &scores, pid, at, lp, p);
            }
        }
        StartTotals { cx, tot, rows: (edges == ctx.degree()).then(|| rows.done()) }
    }

    /// Whether the `lp_z` tables could be built (see `LpzCore::fast`).
    pub(crate) fn lpz_fast(&self) -> bool {
        self.core.lpz.fast
    }

    /// Every prefix that has a bucket (tests).
    #[cfg(test)]
    pub(crate) fn prefixes(&self) -> Vec<Vec<char>> {
        let mut v: Vec<Vec<char>> = self.core.by_prefix.keys().into_iter().chain(self.layer.iter().flat_map(|l| l.by_prefix_keys.keys().cloned())).collect();
        v.sort();
        v.dedup();
        v
    }

    /// How many prefixes have a number (the core's and the layer's own).
    pub(crate) fn n_pids(&self) -> usize {
        self.core.lpz.tabs.len() + self.layer.as_ref().map_or(0, |l| l.lpz.extra.len())
    }

    pub(crate) fn pid(&self, p: &[char]) -> Option<u32> {
        self.core.lpz.ids.get(p).copied().or_else(|| self.layer.as_ref().and_then(|l| l.lpz.extra.get(p).copied()))
    }

    /// The sums over the words compatible with the unit `p` for profile slot `prof` (0 chat or none, 1 formal); `None` when there is no such word.
    pub(crate) fn prefix_sums(&self, p: &[char], prof: usize) -> Option<PSums<'_>> {
        let pid = self.pid(p)? as usize;
        let t0 = self.core.lpz.tabs.get(pid);
        let d = self.layer.as_ref().and_then(|l| l.lpz.delta.get(pid));
        if t0.map_or(0, |t| t.n) + d.map_or(0, |t| t.n) <= 0 {
            return None;
        }
        let sum = |f: fn(&PrefixTabHead) -> f64| match (t0, d) {
            (Some(a), Some(b)) => f(a) + f(b),
            (Some(a), None) => f(a),
            (None, Some(b)) => f(b),
            (None, None) => 0.0,
        };
        Some(PSums {
            all: if prof == 0 { sum(|t| t.all[0]) } else { sum(|t| t.all[1]) },
            nocls: if prof == 0 { sum(|t| t.nocls[0]) } else { sum(|t| t.nocls[1]) },
            cls: if prof == 0 { sum(|t| t.cls[0]) } else { sum(|t| t.cls[1]) },
            core_e: self.core.lpz.class_slice(pid),
            layer_e: self.layer.as_ref().map_or((&[][..], &[][..]), |l| l.lpz.class_slice(pid)),
        })
    }

    /// Whether the entry's first syllable starts with `p`, and then its score.
    fn first_syllable_lp(&self, h: Hit, p: &[char]) -> Option<f64> {
        self.hsyl_ids(h).first().and_then(|s| self.syl(s)).is_some_and(|y| y.chars.starts_with(p)).then_some(h.0.lp)
    }

    /// `core_lp` for the prefix numbered `pid` (below `tabs.len()`), when it is already known whether the entry at `first` has a first
    /// syllable starting with it (`first_ok`) and whether more entries follow it on the chain (`multi`): the entries after it are tested by the
    /// leaf the chain keeps for them (`LpzCore::chain_leaf`), so no entry's reading is read.
    fn core_lp_from(&self, first: u32, first_ok: bool, multi: bool, pid: u32) -> Option<f64> {
        let c = &self.core.lpz;
        let dead = |pos: u32| self.layer.as_ref().is_some_and(|l| l.dead_ents[pos as usize / 64] >> (pos % 64) & 1 == 1);
        if !dead(first) && first_ok {
            return Some(self.core.ents.get(first as usize).lp);
        }
        if !multi {
            return None;
        }
        let mut pos = first;
        loop {
            let (next, leaf) = c.next_leaf(pos)?;
            if !dead(next) && c.is_prefix(pid, leaf) {
                return Some(self.core.ents.get(next as usize).lp);
            }
            pos = next;
        }
    }

    /// The best score of the live core entries of the word whose best entry is at `first`, among those whose first syllable starts with `p`.
    fn core_lp(&self, first: u32, p: &[char]) -> Option<f64> {
        self.live_chain(Some(first), true).find_map(|pos| self.first_syllable_lp(Hit(self.core.ents.get(pos as usize), false), p))
    }

    fn layer_lp(&self, l: &IndexLayer, poss: impl Iterator<Item = u32>, p: &[char]) -> Option<f64> {
        // The layer's entries are in index order: the first match is the best.
        poss.filter_map(|i| self.first_syllable_lp(Hit(l.ents[i as usize], true), p)).next()
    }

    /// The score `compat_words` gives the word with model id `wid` for the unit `p` (number `pid`): the best of its live entries whose first
    /// syllable starts with `p`; `None` when it has none.
    pub(crate) fn seen_lp(&self, wid: u32, p: &[char], pid: u32) -> Option<f64> {
        let c = &self.core.lpz;
        let mut best = None;
        if let Some(&v) = c.leaf_by_wid.get(wid as usize).filter(|&&v| v != LEAF_NONE) {
            // Without further entries only the best can match, and its leaf says so.
            // The leaf is the first syllable of the word's best entry, so `is_prefix` is `core_lp`'s syllable test for that entry; with one
            // entry nothing follows it on the chain (PERKEY-LOOKUP-1: the entry's `rd_to_lex`, reading and key are not read).
            let leaf_ok = pid < c.tabs.len() as u32 && c.is_prefix(pid, (v & !LEAF_MULTI) as u32);
            if pid < c.tabs.len() as u32 && (v & LEAF_MULTI != 0 || leaf_ok) {
                best = self.core_lp_from(c.pos_by_wid[wid as usize], leaf_ok, v & LEAF_MULTI != 0, pid);
            }
        }
        if let Some(l) = self.layer.as_ref().filter(|l| l.lpz.has_wid(wid)) {
            if let Some(x) = self.layer_lp(l, l.lpz.of_wid(wid), p) {
                best = Some(best.map_or(x, |b: f64| b.max(x)));
            }
        }
        best
    }

    /// `seen_lp` as it was before PERKEY-LOOKUP-1 (every core entry's first syllable read from its key): what the tests compare it to.
    #[cfg(test)]
    pub(crate) fn seen_lp_reference(&self, wid: u32, p: &[char], pid: u32) -> Option<f64> {
        let c = &self.core.lpz;
        let mut best = None;
        if let Some(&v) = c.leaf_by_wid.get(wid as usize).filter(|&&v| v != LEAF_NONE) {
            if pid < c.tabs.len() as u32 && (v & LEAF_MULTI != 0 || c.is_prefix(pid, (v & !LEAF_MULTI) as u32)) {
                best = self.core_lp(c.pos_by_wid[wid as usize], p);
            }
        }
        if let Some(l) = self.layer.as_ref().filter(|l| l.lpz.has_wid(wid)) {
            if let Some(x) = self.layer_lp(l, l.lpz.of_wid(wid), p) {
                best = Some(best.map_or(x, |b: f64| b.max(x)));
            }
        }
        best
    }

    /// For the tests: the model ids `seen_lp` takes, and whether the core part's `rd_to_lex` is read through the shared cache (the scans then
    /// read ahead through block copies).
    #[cfg(test)]
    pub(crate) fn test_wid_count(&self) -> u32 {
        self.core.lpz.leaf_by_wid.len() as u32
    }
    #[cfg(test)]
    pub(crate) fn test_core_cached(&self) -> bool {
        matches!(self.core.rd_to_lex.all(), U32View::Cached { .. })
    }

    /// Whether `seen_lp` walks a chain for the word `wid` (it has more than one entry in the core, or entries in the layer), not only the best leaf
    /// (contract digits-plain-reuse §1 step 0; feature `pred-probe`).
    #[cfg(feature = "pred-probe")]
    pub(crate) fn probe_seen_walks_chain(&self, wid: u32) -> bool {
        let multi = self.core.lpz.leaf_by_wid.get(wid as usize).is_some_and(|&v| v != LEAF_NONE && v & LEAF_MULTI != 0);
        multi || self.layer.as_ref().is_some_and(|l| l.lpz.has_wid(wid))
    }

    /// Whether the word `wix` has a live entry whose first syllable starts with `p`.
    pub(crate) fn word_compat(&self, wix: u32, p: &[char]) -> bool {
        let core = self.core.lpz.first_by_wix.get(wix as usize).filter(|&&f| f != NO_ENT).and_then(|&f| self.core_lp(f, p));
        core.is_some() || self.layer.as_ref().is_some_and(|l| self.layer_lp(l, l.lpz.of_wix(wix), p).is_some())
    }

    /// The numbers of the prefixes the live entries of the word `wix` have (every prefix of the first syllable's characters), each once, pushed to `out`.
    /// For a sweep over many words at load: `v` and `ents` are the caller's views of this index (`startup_view`, `ents_startup_view`).
    pub(crate) fn word_pids(&self, v: &IndexStartupView<'_>, ents: EntsView<'_>, wix: u32, out: &mut Vec<u32>) {
        let mut push = |this: &Index, h: Hit| {
            if let Some(y) = this.hsyl_ids_view(v, h).first().and_then(|s| this.syl(s)) {
                for j in 1..=y.chars.len() {
                    if let Some(pid) = this.pid(&y.chars[..j]) {
                        if !out.contains(&pid) {
                            out.push(pid);
                        }
                    }
                }
            }
        };
        for pos in self.core_of_wix(wix) {
            push(self, Hit(ents.get(pos as usize), false));
        }
        if let Some(l) = &self.layer {
            for i in l.lpz.of_wix(wix) {
                push(self, Hit(l.ents[i as usize], true));
            }
        }
    }

    /// The resident bytes of each of the 12 `LpzCore` fields on the heap (`CORE-HEAP-SLIM-1` §1.4).
    #[doc(hidden)]
    pub fn lpz_core_field_bytes(&self) -> Vec<(&'static str, usize)> {
        let c = &self.core.lpz;
        // HashMap bucket overhead approximation (hashbrown: next power of two of cap*8/7, min 4).
        let ids_buckets = if c.ids.is_empty() { 0 } else { (c.ids.capacity() * 8 / 7).next_power_of_two().max(4) };
        let ids_bytes = ids_buckets * (std::mem::size_of::<(Vec<char>, u32)>() + 1)
            + if ids_buckets > 0 { 16 } else { 0 }
            + c.ids.keys().map(|k| k.capacity() * std::mem::size_of::<char>()).sum::<usize>();
        vec![
            ("ids", ids_bytes),
            ("parent", c.parent.len() * std::mem::size_of::<u32>()),
            ("depth", c.depth.len() * std::mem::size_of::<u16>()),
            ("tabs", c.tabs.len() * std::mem::size_of::<PrefixTabHead>()),
            ("tab_off", c.tab_off.len() * std::mem::size_of::<u32>()),
            ("ecw", c.ecw.len() * std::mem::size_of::<u16>()),
            ("ev", c.ev.len() * std::mem::size_of::<f64>()),
            ("leaf_by_wid", c.leaf_by_wid.len() * std::mem::size_of::<u16>()),
            ("pos_by_wid", c.pos_by_wid.len() * std::mem::size_of::<u32>()),
            ("first_by_wix", c.first_by_wix.len() * std::mem::size_of::<u32>()),
            ("chain", c.chain.len() * std::mem::size_of::<(u32, u32)>()),
            ("chain_leaf", c.chain_leaf.len() * std::mem::size_of::<u16>()),
        ]
    }

    /// The resident bytes of what this slice adds, item by item (the memory test of contract slowkey-1 §3.5): the core's part and the layer's.
    #[doc(hidden)]
    pub fn lpz_bytes(&self) -> (Vec<(&'static str, usize)>, Vec<(&'static str, usize)>) {
        let c = &self.core.lpz;
        let keys: usize = c.ids.keys().map(|k| k.capacity() * 4 + 24 + 8).sum();
        let core_tabs_bytes = c.tabs.len() * std::mem::size_of::<PrefixTabHead>()
            + c.tab_off.len() * 4
            + c.ecw.len() * 2
            + c.ev.len() * 8;
        let core = vec![
            ("core: prefix tables (sums, class sums)", core_tabs_bytes + keys + c.parent.len() * 4 + c.depth.len() * 2),
            ("core: by model id, leaf of the best entry (u16)", c.leaf_by_wid.len() * 2),
            ("core: by model id, position of the best entry (u32)", c.pos_by_wid.len() * 4),
            ("core: by word, position of the best entry (u32)", c.first_by_wix.len() * 4),
            ("core: by word, chain of further entries", c.chain.len() * 8),
            ("core: by chain link, leaf of the entry it leads to (u16)", c.chain_leaf.len() * 2),
        ];
        let layer = self.layer.as_ref().map_or_else(Vec::new, |l| {
            let l = &l.lpz;
            let delta_bytes = l.delta.len() * std::mem::size_of::<PrefixTabHead>()
                + l.delta_off.len() * 4
                + l.ecw.len() * 2
                + l.ev.len() * 8;
            vec![
                ("layer: prefix tables (differences)", delta_bytes + l.extra.keys().map(|k| k.capacity() * 4 + 24 + 8).sum::<usize>()),
                ("layer: by word", l.by_wix.capacity() * 8),
                ("layer: by model id", l.by_wid.capacity() * 8 + l.wid_bits.capacity() * 8),
            ]
        });
        (core, layer)
    }
}

/// At most this many cuts of the unfinished symbols are queried (docs/spec/prediction.md §6).
pub const ABBR_MAX_CUTS: usize = 64;

/// The column of a Zhuyin symbol: 0 initial, 1 medial (ㄧㄨㄩ), 2 final.
pub fn abbr_column(c: char) -> usize {
    match c {
        'ㄅ'..='ㄙ' => 0,
        'ㄧ' | 'ㄨ' | 'ㄩ' => 1,
        _ => 2,
    }
}

/// Every cut of `symbols` (in typing order) into units that keeps the typing order (docs/spec/prediction.md §6):
/// inside a unit the columns (`abbr_column`) only go strictly forward, so a symbol whose column is not after the
/// one typed before it must open a unit (a forced split), and any other symbol may join the unit or open one.
/// Under R3, when a run between forced splits satisfies `is_syllable`, a cut may either keep the whole run as one
/// unit or split every symbol into its own unit; runs that are not syllables are unrestricted.
/// No cut has more than `max_units` units, and `completed_syls` plus a cut's units never exceeds `max_composition`.
/// Both filters run before truncating to `ABBR_MAX_CUTS`; the flag reports whether a valid cut was truncated there.
/// Order: the cut that joins wherever it may first, then by increasing unit count, a later split before an earlier one.
pub fn abbr_cuts(
    symbols: &[char],
    completed_syls: usize,
    max_units: usize,
    max_composition: usize,
    is_syllable: impl Fn(&[char]) -> bool,
) -> (Vec<Vec<String>>, bool) {
    if symbols.is_empty() {
        return (Vec::new(), false);
    }
    let free = |i: usize| abbr_column(symbols[i]) > abbr_column(symbols[i - 1]);
    let opt: Vec<usize> = (1..symbols.len()).rev().filter(|&i| free(i)).collect();
    let forced = symbols.len() - 1 - opt.len();
    let mut constrained: Vec<(usize, usize)> = Vec::new();
    let mut run_start = 0;
    for i in 1..=symbols.len() {
        if i == symbols.len() || !free(i) {
            if i - run_start >= 3 && is_syllable(&symbols[run_start..i]) {
                constrained.push((run_start, i));
            }
            run_start = i;
        }
    }
    let limit = max_units.min(max_composition.saturating_sub(completed_syls));
    let mut out: Vec<Vec<String>> = Vec::new();
    for j in 0..=opt.len() {
        if forced + 1 + j > limit {
            break;
        }
        let mut pick: Vec<usize> = (0..j).collect();
        loop {
            let ok = constrained.iter().all(|&(a, b)| {
                let s = pick.iter().filter(|&&p| a < opt[p] && opt[p] < b).count();
                s == 0 || s == b - a - 1
            });
            if ok {
                if out.len() == ABBR_MAX_CUTS {
                    return (out, true);
                }
                let mut cut: Vec<String> = Vec::new();
                for (i, &c) in symbols.iter().enumerate() {
                    if i == 0 || !free(i) || pick.iter().any(|&p| opt[p] == i) {
                        cut.push(String::new());
                    }
                    cut.last_mut().expect("the first symbol opens a unit").push(c);
                }
                out.push(cut);
            }
            let Some(t) = (0..j).rev().find(|&t| pick[t] != t + opt.len() - j) else { break };
            pick[t] += 1;
            for u in t + 1..j {
                pick[u] = pick[u - 1] + 1;
            }
        }
    }
    (out, false)
}

/// Candidates of `units` in order S, at most `limit`: (word, score, is a successor of `v`, reading). The reading is the
/// syllable texts of the compatible reading that reached the word's `lp_max` (the one the order uses). `v` is the history word
/// (`lm::history`, maybe `<s>`). Tier one holds the words listed after `v`, tier two the rest; each tier is ordered by
/// (-score, word length, reading, word), where the reading is the smallest compatible one reaching the word's best
/// compatible score. That score (`lp_max`) is the first compatible entry of the word in bucket order.
pub fn predict(idx: &Index, lm: &Lm, cfg: impl Into<Scoring>, v: &str, units: &[Unit], mode: Mode, limit: usize) -> Vec<(String, f64, bool, Vec<String>)> {
    predict_capped(idx, lm, cfg, v, units, mode, limit, None)
}

/// `predict` with an optional upper bound `max_chars` on candidate word length (in Unicode scalar values), skipped during
/// the bucket scan before `limit` applies (docs/spec/prediction.md §3.3, §6).
#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_capped(
    idx: &Index,
    lm: &Lm,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
) -> Vec<(String, f64, bool, Vec<String>)> {
    let mut scratch = ScanScratch::default();
    predict_capped_with_scratch(idx, lm, cfg, v, units, mode, limit, max_chars, &mut scratch)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_capped_with_scratch(
    idx: &Index,
    lm: &Lm,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
    scratch: &mut ScanScratch,
) -> Vec<(String, f64, bool, Vec<String>)> {
    if limit == 0 || units.is_empty() {
        return Vec::new();
    }
    row_general(idx, lm, cfg.into(), v, &Query { units, mode, limit, max_chars }, scratch)
        .into_iter()
        .map(|(h, s, t)| (idx.hword(h).to_string(), s, t == 0, idx.reading_names(h)))
        .collect()
}

// ---------- one entry per kind of query ----------
//
// A `row_*` function answers one kind of query of the prediction row in entries: (entry, score, tier), best first, at most `limit`. Its `_scan` twin goes
// through the bucket of the first unit, or through every word of the set. By-word look-ups are `Index::best_of_wid`, `primary_wid_entry` and `seen_under`;
// the digit row's sums are `digits::Scorer::lp_z` and `digits::lp_z_words` (contract pred-index-2 §7).

/// What a row is asked for.
struct Query<'q> {
    units: &'q [Unit],
    mode: Mode,
    limit: usize,
    /// Longer words are left out before `limit` applies.
    max_chars: Option<usize>,
}

type Row = Vec<(Hit, f64, usize)>;

/// What the digit cache holds for the rows after digits.
pub(crate) type AfterTables<'a> = (&'a crate::digits::DigitSums, &'a run::AfterDigits);

/// The row after the word `v`: its successors (tier 0), then the other words.
fn row_general(idx: &Index, lm: &Lm, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    idx.row_run(lm, cfg, v, q, &mut scratch.run).unwrap_or_else(|| row_general_scan(idx, lm, cfg, v, q, scratch))
}

fn row_general_scan(idx: &Index, lm: &Lm, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    let pctx = std::cell::OnceCell::new();
    let get_pctx = || pctx.get_or_init(|| lm.pred_ctx(v));
    let pre_filter = |Hit(e, _): Hit, max_tier: usize| -> bool {
        if max_tier > 0 {
            return true;
        }
        e.wid != u32::MAX && get_pctx().find_succ(lm, e.wid).is_some()
    };
    let classify = |Hit(e, _): Hit, max_tier: usize| {
        let pctx = get_pctx();
        let wid = (e.wid != u32::MAX).then_some(e.wid);
        let found = wid.and_then(|w| pctx.find_succ(lm, w));
        let tier = usize::from(found.is_none());
        if tier > max_tier {
            return None;
        }
        Some((tier, pctx.word_by_id_found(lm, cfg, wid, found, e.lp)))
    };
    tiered_with_scratch(idx, q.units, q.mode, q.limit, q.max_chars, scratch, pre_filter, classify)
}

/// The row after digits, with units: the words of the digit table's successor layer (tier 0), then the others.
fn row_digits(idx: &Index, lm: &Lm, table: &DigitTable, after: Option<AfterTables<'_>>, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    after.and_then(|(sums, a)| idx.row_digits_run(lm, table, sums, a, cfg, v, q, &mut scratch.run)).unwrap_or_else(|| row_digits_scan(idx, lm, table, cfg, v, q, scratch))
}

fn row_digits_scan(idx: &Index, lm: &Lm, table: &DigitTable, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    let classify = |h: Hit, max_tier: usize| {
        let (e, word) = (h.0, idx.hword(h));
        let tier = !table.is_successor(v, &word) as usize;
        if tier > max_tier {
            return None;
        }
        let p = table.p_w_given_vd(&word, v, lm.unigram_back(cfg, (e.wid != u32::MAX).then_some(e.wid), e.lp));
        Some((tier, if p > 0.0 { cfg.lam * p.log10() + (1.0 - cfg.lam) * e.lp } else { f64::NEG_INFINITY }))
    };
    tiered_with_scratch(idx, q.units, q.mode, q.limit, q.max_chars, scratch, |_, _| true, classify)
}

/// The row right after digits, before any symbol: the successor layer's words the lexicon has. No length limit applies.
fn row_digits_bare(lm: &Lm, table: &DigitTable, after: Option<AfterTables<'_>>, words: &DigitWords, cfg: Scoring, v: &str, limit: usize) -> Vec<(String, f64, Vec<String>)> {
    after.and_then(|(sums, a)| a.bare_row(lm, table, sums, words, cfg, v, limit)).unwrap_or_else(|| row_digits_bare_scan(lm, table, words, cfg, v, limit))
}

fn row_digits_bare_scan(lm: &Lm, table: &DigitTable, words: &DigitWords, cfg: Scoring, v: &str, limit: usize) -> Vec<(String, f64, Vec<String>)> {
    let rows = table.successors(v).filter_map(|w| {
        let info = words.get(&w)?;
        Some((table.p_w_given_vd(&w, v, lm.unigram_back(cfg, info.wid(), info.lp())).log10(), w, info))
    });
    known_row(rows, limit)
}

/// The row behind an English word, with units: the words of its row `f` (tier 0), then the successors of `v` (1), then the others (2).
fn row_english(idx: &Index, lm: &Lm, f: &Followers, words: &DigitWords, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    idx.row_english_run(lm, f, words, cfg, v, q, &mut scratch.run).unwrap_or_else(|| row_english_scan(idx, lm, f, cfg, v, q, scratch))
}

fn row_english_scan(idx: &Index, lm: &Lm, f: &Followers, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    let pctx = std::cell::OnceCell::new();
    let classify = |h: Hit, max_tier: usize| {
        let (e, word) = (h.0, idx.hword(h));
        let wid = (e.wid != u32::MAX).then_some(e.wid);
        if f.contains(&word) {
            Some((0, cfg.lam * f.p_w_given_e(&word, lm.unigram_back(cfg, wid, e.lp)).log10() + (1.0 - cfg.lam) * e.lp))
        } else {
            let pctx = pctx.get_or_init(|| lm.pred_ctx(v));
            let found = wid.and_then(|w| pctx.find_succ(lm, w));
            let tier = 1 + usize::from(found.is_none());
            if tier > max_tier {
                return None;
            }
            Some((tier, pctx.word_by_id_found(lm, cfg, wid, found, e.lp)))
        }
    };
    tiered_with_scratch(idx, q.units, q.mode, q.limit, q.max_chars, scratch, |_, _| true, classify)
}

/// The row right behind an English word, before any symbol: the words of its row `f` that the lexicon has.
fn row_english_bare(lm: &Lm, f: &Followers, words: &DigitWords, cfg: Scoring, limit: usize) -> Vec<(String, f64, Vec<String>)> {
    let rows = f.words().filter_map(|w| {
        let info = words.get(w)?;
        Some((f.p_w_given_e(w, lm.unigram_back(cfg, info.wid(), info.lp())).log10(), w, info))
    });
    known_row(rows, limit)
}

const PREDICT_CHAIN_MIN_TOT: f64 = 10.0;
const PREDICT_CHAIN_PREFILTER: usize = 64;

/// Zero-key next-word prediction after selecting a Chinese word (`PRED-CHAIN-2`, docs/spec/prediction.md §3.4):
/// prefilters `PlainCtx::seen()` with a Top-64 raw-count min-heap, scores via `Index::primary_wid_entry`,
/// `CappedLexicon::best_lp_delta`, `demote`, and `Lm::word3_in`, and resolves canonical readings for the final `limit` hits.
#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_next_word(
    idx: &Index,
    lm: &Lm,
    capped: &CappedLexicon,
    cfg: Scoring,
    demote: bool,
    u: Option<&str>,
    v: &str,
    limit: usize,
) -> Vec<(String, f64, Vec<String>)> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    if limit == 0 {
        return Vec::new();
    }
    let ctx = lm.context_of(v);
    let pc = lm.plain_ctx(ctx);
    if pc.tot < PREDICT_CHAIN_MIN_TOT {
        return Vec::new();
    }
    let mut heap: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::with_capacity(PREDICT_CHAIN_PREFILTER + 1);
    for (wid, count) in pc.seen() {
        if heap.len() < PREDICT_CHAIN_PREFILTER {
            heap.push(Reverse((count, wid)));
        } else if let Some(&Reverse(min)) = heap.peek() {
            if (count, wid) > min {
                heap.pop();
                heap.push(Reverse((count, wid)));
            }
        }
    }
    let uid = u.and_then(|s| lm.word_id(s));
    let vid = lm.word_id(v);
    let mut memo = crate::trigram::TriMemo::default();
    let mut scored: Vec<(f64, String, Vec<String>)> = Vec::with_capacity(heap.len());
    for Reverse((_, wid)) in heap {
        let Some((word, _, fallback_reading)) = idx.primary_wid_entry(wid) else { continue };
        if word.is_empty() || !word.chars().all(crate::learn::is_han) {
            continue;
        }
        let Some((lp, delta)) = capped.best_lp_delta(&fallback_reading, &word) else { continue };
        let score = lm.word3_in(&mut memo, cfg, uid, vid, Some(wid), lp) - if demote { delta } else { 0.0 };
        scored.push((score, word, fallback_reading));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(limit);
    let base = capped.base();
    scored
        .into_iter()
        .map(|(score, word, fallback_reading)| {
            let reading = base.word_info(&word).map_or(fallback_reading, |(syls, _)| syls);
            (word, score, reading)
        })
        .collect()
}

/// The words compatible with `units` (prefix reading, also the abbreviation reading in `Mode::PA`, or in `Mode::PT` only the toned reading with
/// one unit per syllable), one entry per word in bucket order,
/// split into tiers by `classify` (tier, score) from the entry (its word, `Index::hword`, is a walk into the lexicon that only a `classify`
/// that needs it pays), each tier ordered by (-score, word length, reading, word) and cut to `limit`, the tiers
/// in order, at most `limit` in all: (entry, score, tier). When `max_chars` is `Some(mc)`, words longer than `mc` characters are skipped
/// during the scan before `limit`. Shared by `predict`, `predict_digits` and `predict_english`.
#[cfg(test)]
#[allow(dead_code)]
fn tiered<'i>(
    idx: &'i Index,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
    pre_filter: impl Fn(Hit, usize) -> bool,
    classify: impl FnMut(Hit, usize) -> Option<(usize, f64)>,
) -> Vec<(Hit, f64, usize)> {
    let mut scratch = ScanScratch::default();
    tiered_with_scratch(idx, units, mode, limit, max_chars, &mut scratch, pre_filter, classify)
}

#[allow(clippy::too_many_arguments)]
fn tiered_with_scratch<'i>(
    idx: &'i Index,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
    scratch: &mut ScanScratch,
    pre_filter: impl Fn(Hit, usize) -> bool,
    mut classify: impl FnMut(Hit, usize) -> Option<(usize, f64)>,
) -> Vec<(Hit, f64, usize)> {
    if limit == 0 {
        return Vec::new();
    }
    scratch.seen.clear();
    let Some(mut bucket) = units.first().and_then(|u| idx.bucket_with_scratch(u.chars.as_slice(), &mut scratch.merge)) else {
        return Vec::new();
    };
    // A tier keeps each word's score and the place of its entry, not the entry: a bucket lists tens of thousands of words.
    let mut tiers: [Vec<(f64, Pos)>; 3] = Default::default();
    let mut max_tier = 2usize;
    let core_mapped = idx.core.ents.is_mapped();
    // Every entry in `idx.bucket_with_scratch(&units[0].chars, ...)` has first syllable starting with `units[0].chars`,
    // so a single unfinished unit in `Mode::P`/`Mode::PA` is unconditionally compatible without reading `rd_to_lex`.
    let bucket_always_compat = mode != Mode::PT && units.len() == 1 && !units[0].done;
    let syl = |s: u32| idx.syl(s);
    // A long bucket is read ahead (`Ahead`) with the compatibility of its core readings; the same length checks as the scan's below, which
    // come before `pre_filter` (whose answer depends on the scan's order).
    let use_ahead = !bucket_always_compat && bucket.use_stream;
    scratch.ahead.reset();
    let keep = |e: &Ent| {
        let w = e.wlen as usize;
        !(max_chars.is_some_and(|mc| w > mc) || (core_mapped && if mode == Mode::PT { w != units.len() } else { w < units.len() }))
    };
    loop {
        let (p, h) = if use_ahead {
            match scratch.ahead.next(&mut bucket, &mut scratch.merge, idx, units, mode, keep) {
                Some(x) => x,
                None => break,
            }
        } else {
            match bucket.next_pos(&mut scratch.merge) {
                Some(p) => (p, bucket.hit_scan(&mut scratch.merge, p)),
                None => break,
            }
        };
        let e = &h.0;
        if max_chars.is_some_and(|mc| e.wlen as usize > mc) {
            continue;
        }
        if !h.1 && core_mapped {
            if mode == Mode::PT {
                if e.wlen as usize != units.len() {
                    continue;
                }
            } else if (e.wlen as usize) < units.len() {
                continue;
            }
        }
        if !pre_filter(h, max_tier) {
            continue;
        }
        let pre = use_ahead.then(|| scratch.ahead.get()).flatten();
        let ok = if bucket_always_compat {
            true
        } else if let Some((ok, _)) = pre {
            ok
        } else {
            compat_in(units, mode, &bucket.syl_ids(&h), syl)
        };
        // Before the dedupe: a left-out reading must not take the word's place from one of its other readings (docs/spec/prediction.md §2.6).
        let excluded = |bucket: &Merge<'_>| match pre {
            Some((_, r)) => idx.excl.has_word(e.wix) && idx.excl.contains(e.wix, r),
            None => bucket.excluded(&h),
        };
        if ok && !excluded(&bucket) && scratch.seen.insert(e.wix) {
            if let Some((t, s)) = classify(h, max_tier) {
                tiers[t].push((s, p));
                if t == 0 && tiers[0].len() >= limit {
                    max_tier = 0;
                } else if t <= 1 && max_tier > 1 && tiers[0].len() + tiers[1].len() >= limit {
                    max_tier = 1;
                }
            }
        }
    }
    let mut out: Vec<(Hit, f64, usize)> = Vec::new();
    for (t, tier) in tiers.iter_mut().enumerate() {
        // Equal in score, word length and reading: the word's bytes (the `wix` order is the byte order inside the core's part only).
        let order = |a: &(f64, Pos), b: &(f64, Pos)| {
            b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal).then_with(|| {
                let (x, y) = (bucket.hit(&scratch.merge, a.1), bucket.hit(&scratch.merge, b.1));
                x.0.wlen.cmp(&y.0.wlen).then_with(|| idx.rk(x).cmp(&idx.rk(y))).then_with(|| if !x.1 && !y.1 { x.0.wix.cmp(&y.0.wix) } else { idx.hword(x).cmp(&idx.hword(y)) })
            })
        };
        if tier.len() > limit && limit > 0 {
            tier.select_nth_unstable_by(limit - 1, order);
            tier.truncate(limit);
        }
        tier.sort_by(order);
        out.extend(tier.iter().map(|&(s, p)| (bucket.hit(&scratch.merge, p), s, t)));
    }
    out.truncate(limit);
    out
}

#[cfg(feature = "pred-probe")]
impl Index {
    /// Probe (contract slowkey-0 §1.1): how many entries `compat_words` scans for `units`: the entries `bucket` walks for the first unit, that is the
    /// core's part without the readings a pack layer replaced plus the layer's part (0 with no bucket).
    pub(crate) fn probe_first_bucket_len(&self, units: &[Unit]) -> usize {
        let mut ms = MergeScratch::default();
        let Some(mut b) = units.first().and_then(|u| self.bucket_with_scratch(u.chars.as_slice(), &mut ms)) else {
            return 0;
        };
        let mut n = 0usize;
        while b.next_pos(&mut ms).is_some() {
            n += 1;
        }
        n
    }
}

/// Block copies `Ahead` reads through (4 × 4 KiB): the reads run in order through `rd_to_lex`, then through the readings and their keys.
const COMPAT_BLOCKS: usize = 4;

/// Entries a bucket scan reads ahead before going through them (`Ahead`): 2,048 × 40 bytes = 80 KiB, dropped with the scan. Long enough that
/// a stretch's readings share their blocks, short enough to stay a small transient buffer (a bucket holds up to tens of thousands of entries).
const SCAN_AHEAD: usize = 2048;

const _: () = assert!(SCAN_AHEAD <= u16::MAX as usize);

/// A bucket scan's entries read ahead `SCAN_AHEAD` at a time, each stretch resolving the compatibility of core entries `keep` lets through
/// in reading order and scattering `(ok, lex_r)` into `slot_compat` for `O(1)` lookup by slot (no per-entry `binary_search`).
/// Reuses `LocalBlocks` and scratch vectors across stretches and across cuts within one `PredJob`.
struct Ahead {
    buf: Vec<(Pos, Hit)>,
    slot_compat: Vec<Option<(bool, u32)>>,
    at: usize,
    lb: Option<crate::block_cache::LocalBlocks>,
    rd_slots: Vec<(u32, u16)>,
    by_lex: Vec<(u32, u32)>,
    group_res: Vec<(bool, u32)>,
}

impl Default for Ahead {
    fn default() -> Self {
        Self::new()
    }
}

impl Ahead {
    fn new() -> Ahead {
        Ahead {
            buf: Vec::new(),
            slot_compat: Vec::new(),
            at: 0,
            lb: None,
            rd_slots: Vec::new(),
            by_lex: Vec::new(),
            group_res: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.slot_compat.clear();
        self.at = 0;
        self.rd_slots.clear();
        self.by_lex.clear();
        self.group_res.clear();
    }

    /// The scan's next entry, and the compatibility of its stretch.
    fn next(
        &mut self,
        b: &mut Merge<'_>,
        ms: &mut MergeScratch,
        idx: &Index,
        units: &[Unit],
        mode: Mode,
        keep: impl Fn(&Ent) -> bool,
    ) -> Option<(Pos, Hit)> {
        if self.at == self.buf.len() {
            self.reset();
            while self.buf.len() < SCAN_AHEAD {
                let Some(p) = b.next_pos(ms) else { break };
                let h = b.hit_scan(ms, p);
                self.buf.push((p, h));
            }
            if self.buf.is_empty() {
                return None;
            }
            self.slot_compat.resize(self.buf.len(), None);
            for (slot, (_, h)) in self.buf.iter().enumerate() {
                if !h.1 && keep(&h.0) {
                    self.rd_slots.push((h.0.rd, slot as u16));
                }
            }
            if !self.rd_slots.is_empty() {
                if let U32View::Cached { file, off, n } = idx.core.rd_to_lex.all() {
                    self.rd_slots.sort_unstable_by_key(|&(rd, _)| rd);
                    let lb = self.lb.get_or_insert_with(|| crate::block_cache::LocalBlocks::new(COMPAT_BLOCKS));
                    let mut num_groups = 0u32;
                    let mut prev_rd: Option<u32> = None;
                    for &(rd, _) in &self.rd_slots {
                        if prev_rd != Some(rd) {
                            assert!((rd as usize) < n, "u32 index out of bounds");
                            let lex_r = lb.read_u32_le(file, off + rd as usize * 4);
                            self.by_lex.push((lex_r, num_groups));
                            num_groups += 1;
                            prev_rd = Some(rd);
                        }
                    }
                    self.by_lex.sort_unstable_by_key(|&(lex_r, _)| lex_r);
                    let keys = idx.lex.keys();
                    self.group_res.resize(num_groups as usize, (false, 0));
                    for &(lex_r, group_idx) in &self.by_lex {
                        let ok = compat_in(units, mode, &keys.key_of_local(lb, lex_r as usize), |s| idx.syl(s));
                        self.group_res[group_idx as usize] = (ok, lex_r);
                    }
                    let mut group_idx = 0usize;
                    let mut prev_rd = self.rd_slots[0].0;
                    for &(rd, slot) in &self.rd_slots {
                        if rd != prev_rd {
                            group_idx += 1;
                            prev_rd = rd;
                        }
                        self.slot_compat[slot as usize] = Some(self.group_res[group_idx]);
                    }
                }
            }
        }
        self.at += 1;
        Some(self.buf[self.at - 1])
    }

    /// (compatible, lexicon index) of the current core entry, from its stretch in `O(1)`.
    #[inline]
    fn get(&self) -> Option<(bool, u32)> {
        self.slot_compat[self.at - 1]
    }
}

/// The words compatible (prefix reading) with `units`, one entry per word in bucket order: (word, score, model id). The first compatible
/// entry of a word is its best, so the score is the word's best compatible lp (predict3.reference of the Python baseline).
pub fn compat_words<'i>(idx: &'i Index, units: &[Unit]) -> Vec<(WordBuf<'i>, f64, Option<u32>)> {
    let mut scratch = ScanScratch::default();
    compat_words_with_scratch(idx, units, &mut scratch)
}

pub(crate) fn compat_words_with_scratch<'i>(
    idx: &'i Index,
    units: &[Unit],
    scratch: &mut ScanScratch,
) -> Vec<(WordBuf<'i>, f64, Option<u32>)> {
    scratch.seen.clear();
    let Some(mut bucket) = units.first().and_then(|u| idx.bucket_with_scratch(u.chars.as_slice(), &mut scratch.merge)) else {
        return Vec::new();
    };
    let use_ahead = bucket.use_stream;
    scratch.ahead.reset();
    let mut out = Vec::new();
    loop {
        let h = if use_ahead {
            match scratch.ahead.next(&mut bucket, &mut scratch.merge, idx, units, Mode::P, |_| true) {
                Some(x) => x.1,
                None => break,
            }
        } else {
            match bucket.next_pos(&mut scratch.merge) {
                Some(p) => bucket.hit_scan(&mut scratch.merge, p),
                None => break,
            }
        };
        let ok = use_ahead.then(|| scratch.ahead.get()).flatten().map(|x| x.0);
        if ok.unwrap_or_else(|| compat_prefix(units, &bucket.syl_ids(&h), |s| idx.syl(s))) && scratch.seen.insert(h.0.wix) {
            out.push((idx.hword(h), h.0.lp, (h.0.wid != u32::MAX).then_some(h.0.wid)));
        }
    }
    out
}

/// What the row of the digit context needs of a word when no syllable is unfinished: its best entry (`lex.by_word` of the baseline).
#[derive(Clone)]
pub struct DigitWord {
    lp: f64,
    /// The reading's sort key (`Index::rk`).
    rk: u64,
    wlen: u32,
    wid: Option<u32>,
    reading: Vec<String>,
    /// The word's dense id (`Ent::wix`).
    wix: u32,
}

/// Packed fixed-size row inside `CompactDigitWords` (H2, `SEC-3A-05`): zero per-word heap allocations,
/// full `u64` `rk` preserved, syllable IDs stored as `u32` slice in `syl_pool`.
#[derive(Clone, Copy)]
struct CompactDigitRow {
    lp: f64,
    rk: u64,
    word_off: u32,
    syl_off: u32,
    wlen: u32,
    wid: u32,
    wix: u32,
    word_len: u16,
    syl_len: u16,
}

/// Compact sorted-array table replacing `HashMap<String, DigitWord>` for the core / full-index word set (H2, `SEC-3A-05`).
/// Keeps its owning `Arc<Lexicon>` so syllable names resolve safely for both core-only and pack-layered builds.
/// Text-lexicon words exceeding the compact `u16` length/syllable bounds (or `u32` pool offsets) spill into
/// `overflow` (sorted by word bytes; empty / 0 heap bytes on all shipped data).
pub(crate) struct CompactDigitWords {
    lex: Arc<Lexicon>,
    word_arena: Box<str>,
    syl_pool: Box<[u32]>,
    entries: Box<[CompactDigitRow]>,
    overflow: Box<[(Box<str>, DigitWord)]>,
}

impl CompactDigitWords {
    #[inline]
    fn word_of(&self, r: &CompactDigitRow) -> &str {
        let off = r.word_off as usize;
        &self.word_arena[off..off + r.word_len as usize]
    }

    #[inline]
    fn get(&self, w: &str) -> Option<&CompactDigitRow> {
        let wb = w.as_bytes();
        self.entries
            .binary_search_by(|r| self.word_of(r).as_bytes().cmp(wb))
            .ok()
            .map(|i| &self.entries[i])
    }

    #[inline]
    fn get_overflow(&self, w: &str) -> Option<&DigitWord> {
        if self.overflow.is_empty() {
            return None;
        }
        let wb = w.as_bytes();
        self.overflow
            .binary_search_by(|(ow, _)| ow.as_bytes().cmp(wb))
            .ok()
            .map(|i| &self.overflow[i].1)
    }

    #[inline]
    fn get_ref(&self, w: &str) -> Option<DigitWordRef<'_>> {
        if let Some(r) = self.get(w) {
            return Some(DigitWordRef::Core(self, r));
        }
        self.get_overflow(w).map(DigitWordRef::Layer)
    }

    fn reading_of(&self, r: &CompactDigitRow) -> Vec<String> {
        let names = self.lex.syl_names();
        let off = r.syl_off as usize;
        self.syl_pool[off..off + r.syl_len as usize]
            .iter()
            .map(|&s| names[s as usize].clone())
            .collect()
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.word_arena.len()
            + self.syl_pool.len() * std::mem::size_of::<u32>()
            + self.entries.len() * std::mem::size_of::<CompactDigitRow>()
            + self.overflow.len() * std::mem::size_of::<(Box<str>, DigitWord)>()
    }
}

#[derive(Clone, Copy)]
enum DigitWordRef<'a> {
    Core(&'a CompactDigitWords, &'a CompactDigitRow),
    Layer(&'a DigitWord),
}

impl<'a> DigitWordRef<'a> {
    #[inline]
    fn lp(&self) -> f64 {
        match self {
            DigitWordRef::Core(_, r) => r.lp,
            DigitWordRef::Layer(d) => d.lp,
        }
    }
    #[inline]
    fn rk(&self) -> u64 {
        match self {
            DigitWordRef::Core(_, r) => r.rk,
            DigitWordRef::Layer(d) => d.rk,
        }
    }
    #[inline]
    fn wlen(&self) -> u32 {
        match self {
            DigitWordRef::Core(_, r) => r.wlen,
            DigitWordRef::Layer(d) => d.wlen,
        }
    }
    #[inline]
    fn wid(&self) -> Option<u32> {
        match self {
            DigitWordRef::Core(_, r) => (r.wid != u32::MAX).then_some(r.wid),
            DigitWordRef::Layer(d) => d.wid,
        }
    }
    #[inline]
    fn wix(&self) -> u32 {
        match self {
            DigitWordRef::Core(_, r) => r.wix,
            DigitWordRef::Layer(d) => d.wix,
        }
    }
    fn reading(&self) -> Vec<String> {
        match self {
            DigitWordRef::Core(c, r) => c.reading_of(r),
            DigitWordRef::Layer(d) => d.reading.clone(),
        }
    }
}

/// The best entry of each word of a set (docs/spec/english-mixed.md §7.6), built once per index and table: the core part's (shared by every
/// index over the same core) and, over it, the words whose best entry the layer changes.
pub struct DigitWords {
    core: Arc<CompactDigitWords>,
    layer: HashMap<String, DigitWord>,
}

impl DigitWords {
    fn get(&self, w: &str) -> Option<DigitWordRef<'_>> {
        if let Some(d) = self.layer.get(w) {
            return Some(DigitWordRef::Layer(d));
        }
        self.core.get_ref(w)
    }

    /// The dense id (`Ent::wix`) of a word of the set that the lexicon has.
    pub(crate) fn wix(&self, w: &str) -> Option<u32> {
        self.get(w).map(|d| d.wix())
    }

    #[cfg(test)]
    pub(crate) fn core_arc(&self) -> Arc<CompactDigitWords> {
        self.core.clone()
    }

    /// Every field of every word (`rows` leaves out the reading's sort key and the word's number), the core's answers and the layer's apart.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn full_rows(&self) -> [Vec<(String, u64, u64, u32, Option<u32>, u32, Vec<String>)>; 2] {
        let row = |w: &str, d: DigitWordRef<'_>| (w.to_string(), d.lp().to_bits(), d.rk(), d.wlen(), d.wid(), d.wix(), d.reading());
        let c = &*self.core;
        let mut core: Vec<_> = c.entries.iter().map(|r| row(c.word_of(r), DigitWordRef::Core(c, r))).collect();
        core.extend(c.overflow.iter().map(|(w, d)| row(w, DigitWordRef::Layer(d))));
        let mut layer: Vec<_> = self.layer.iter().map(|(w, d)| row(w, DigitWordRef::Layer(d))).collect();
        layer.sort();
        [core, layer]
    }

    /// Every word with its best entry (score bits, word length, model id, reading), sorted by word: what a check compares two builds by.
    #[doc(hidden)]
    pub fn rows(&self) -> Vec<(String, u64, u32, Option<u32>, Vec<String>)> {
        let mut out: Vec<_> = Vec::with_capacity(self.core.entries.len() + self.core.overflow.len() + self.layer.len());
        for r in self.core.entries.iter() {
            let w = self.core.word_of(r);
            if !self.layer.contains_key(w) {
                out.push((
                    w.to_string(),
                    r.lp.to_bits(),
                    r.wlen,
                    (r.wid != u32::MAX).then_some(r.wid),
                    self.core.reading_of(r),
                ));
            }
        }
        for (w, d) in self.core.overflow.iter() {
            if !self.layer.contains_key(w.as_ref()) {
                out.push((w.to_string(), d.lp.to_bits(), d.wlen, d.wid, d.reading.clone()));
            }
        }
        for (w, d) in &self.layer {
            out.push((w.clone(), d.lp.to_bits(), d.wlen, d.wid, d.reading.clone()));
        }
        out.sort();
        out
    }
}

impl Index {
    fn digit_word(&self, v: &IndexStartupView<'_>, h: Hit) -> DigitWord {
        let reading = self.names_of(self.hsyl_ids_view(v, h));
        DigitWord { lp: h.0.lp, rk: self.rk(h), wlen: h.0.wlen, wid: (h.0.wid != u32::MAX).then_some(h.0.wid), reading, wix: h.0.wix }
    }

    /// The first entry in the index order (highest score, then word length, reading, word) of every word in `words` that has one.
    pub fn digit_words<S: Borrow<str> + Eq + Hash>(&self, words: &HashSet<S>) -> DigitWords {
        let mut seen_wix: HashSet<u32> = HashSet::new();
        let mut word_arena = String::new();
        let mut syl_pool: Vec<u32> = Vec::new();
        let mut entries: Vec<CompactDigitRow> = Vec::new();
        let mut overflow: Vec<(Box<str>, DigitWord)> = Vec::new();
        let lv = self.lex.startup_view();
        let rd_view = self.core.rd_to_lex.startup_view();
        let names = self.lex.syl_names();
        for h in self.all() {
            if seen_wix.contains(&h.0.wix) {
                continue;
            }
            let w = lv.word_by_wix(h.0.wix);
            if words.contains(w.as_str()) {
                seen_wix.insert(h.0.wix);
                let r = if h.1 { self.layer.as_ref().unwrap().rd_to_lex[h.0.rd as usize] as usize } else { rd_view.get(h.0.rd as usize) as usize };
                let syl_ids = lv.reading_syl_ids(r);
                let syl_cnt = syl_ids.len();
                if let (Ok(word_off), Ok(word_len), Ok(syl_off), Ok(syl_len)) = (
                    u32::try_from(word_arena.len()),
                    u16::try_from(w.len()),
                    u32::try_from(syl_pool.len()),
                    u16::try_from(syl_cnt),
                ) {
                    word_arena.push_str(&w);
                    syl_pool.extend(syl_ids.iter());
                    entries.push(CompactDigitRow {
                        lp: h.0.lp,
                        rk: self.rk(h),
                        word_off,
                        syl_off,
                        wlen: h.0.wlen,
                        wid: h.0.wid,
                        wix: h.0.wix,
                        word_len,
                        syl_len,
                    });
                } else {
                    let reading: Vec<String> = syl_ids.iter().map(|s| names[s as usize].clone()).collect();
                    overflow.push((
                        w.as_str().into(),
                        DigitWord {
                            lp: h.0.lp,
                            rk: self.rk(h),
                            wlen: h.0.wlen,
                            wid: (h.0.wid != u32::MAX).then_some(h.0.wid),
                            reading,
                            wix: h.0.wix,
                        },
                    ));
                }
            }
        }
        drop(rd_view);
        drop(lv);
        entries.sort_unstable_by(|a, b| {
            let wa = &word_arena[a.word_off as usize..a.word_off as usize + a.word_len as usize];
            let wb = &word_arena[b.word_off as usize..b.word_off as usize + b.word_len as usize];
            wa.as_bytes().cmp(wb.as_bytes())
        });
        overflow.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let core = Arc::new(CompactDigitWords {
            lex: self.lex.clone(),
            word_arena: word_arena.into_boxed_str(),
            syl_pool: syl_pool.into_boxed_slice(),
            entries: entries.into_boxed_slice(),
            overflow: overflow.into_boxed_slice(),
        });
        DigitWords { core, layer: HashMap::new() }
    }

    /// `digit_words`, with the core part's answer kept on the shared core part per word set (its size and an order-free hash of its words), so
    /// an index that differs only in its layer scans the layer's entries alone.
    pub fn digit_words_shared<S: Borrow<str> + Eq + Hash>(&self, words: &HashSet<S>) -> DigitWords {
        self.digit_words_shared_with(words.len(), words.iter().map(Borrow::borrow), |w| words.contains(w))
    }

    /// `digit_words_shared` for a sharded word set: computes the exact same order-free cache key as `digit_words_shared`.
    pub(crate) fn digit_words_shared_sharded(&self, words: &crate::digits::ShardedWords) -> DigitWords {
        self.digit_words_shared_with(words.len(), words.iter(), |w| words.contains(w))
    }

    fn digit_words_shared_with<'a>(&self, len: usize, iter: impl Iterator<Item = &'a str>, contains: impl Fn(&str) -> bool) -> DigitWords {
        use std::hash::Hasher;
        let mix = iter.fold((0u64, 0u64), |(x, sum), w| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            w.hash(&mut h);
            let v = h.finish();
            (x ^ v, sum.wrapping_add(v))
        });
        let key = (len, mix.0, mix.1);
        let cpart = &self.core;
        let v = self.startup_view();
        let lock_words = || match self.core.words.lock() {
            Ok(g) => g,
            Err(p) => {
                let g = p.into_inner();
                self.core.words.clear_poison();
                g
            }
        };
        let core = {
            // SEC-BC-03 / SEC-3A-05: drop `self.core.words` lock before scanning `cpart.ents` so a runtime
            // `BlockFile` I/O panic cannot poison the cache mutex or nest locks across `BlockCache`.
            let hit = {
                let cache = lock_words();
                cache.iter().find(|(k, _)| *k == key).map(|(_, m)| m.clone())
            };
            match hit {
                Some(m) => m,
                None => {
                    let mut seen_wix: HashSet<u32> = HashSet::new();
                    let mut word_arena = String::new();
                    let mut syl_pool: Vec<u32> = Vec::new();
                    let mut entries: Vec<CompactDigitRow> = Vec::new();
                    let mut overflow: Vec<(Box<str>, DigitWord)> = Vec::new();
                    let names = cpart.base.syl_names();
                    for e in cpart.ents.iter() {
                        if seen_wix.contains(&e.wix) {
                            continue;
                        }
                        let w = v.lex.word_by_wix(e.wix);
                        if contains(&w) {
                            seen_wix.insert(e.wix);
                            let syl_ids = v.lex.reading_syl_ids(v.rd_to_lex.get(e.rd as usize) as usize);
                            let syl_cnt = syl_ids.len();
                            let rk = (e.rd as u64) << 32 | u32::MAX as u64;
                            if let (Ok(word_off), Ok(word_len), Ok(syl_off), Ok(syl_len)) = (
                                u32::try_from(word_arena.len()),
                                u16::try_from(w.len()),
                                u32::try_from(syl_pool.len()),
                                u16::try_from(syl_cnt),
                            ) {
                                word_arena.push_str(&w);
                                syl_pool.extend(syl_ids.iter());
                                entries.push(CompactDigitRow {
                                    lp: e.lp,
                                    rk,
                                    word_off,
                                    syl_off,
                                    wlen: e.wlen,
                                    wid: e.wid,
                                    wix: e.wix,
                                    word_len,
                                    syl_len,
                                });
                            } else {
                                let reading: Vec<String> = syl_ids.iter().map(|s| names[s as usize].clone()).collect();
                                overflow.push((
                                    w.as_str().into(),
                                    DigitWord {
                                        lp: e.lp,
                                        rk,
                                        wlen: e.wlen,
                                        wid: (e.wid != u32::MAX).then_some(e.wid),
                                        reading,
                                        wix: e.wix,
                                    },
                                ));
                            }
                        }
                    }
                    entries.sort_unstable_by(|a, b| {
                        let wa = &word_arena[a.word_off as usize..a.word_off as usize + a.word_len as usize];
                        let wb = &word_arena[b.word_off as usize..b.word_off as usize + b.word_len as usize];
                        wa.as_bytes().cmp(wb.as_bytes())
                    });
                    overflow.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                    let m = Arc::new(CompactDigitWords {
                        lex: cpart.base.clone(),
                        word_arena: word_arena.into_boxed_str(),
                        syl_pool: syl_pool.into_boxed_slice(),
                        entries: entries.into_boxed_slice(),
                        overflow: overflow.into_boxed_slice(),
                    });
                    let mut cache = lock_words();
                    match cache.iter().find(|(k, _)| *k == key) {
                        Some((_, existing)) => existing.clone(),
                        None => {
                            if cache.len() >= MAX_DIGIT_WORDS_CACHE {
                                cache.remove(0);
                            }
                            cache.push((key, m.clone()));
                            m
                        }
                    }
                }
            }
        };
        let mut layer: HashMap<String, DigitWord> = HashMap::new();
        if let Some(l) = &self.layer {
            let dead = |rk: u64| l.dead[(rk >> 32) as usize / 64] >> ((rk >> 32) % 64) & 1 == 1;
            let better = |a: &DigitWord, b: &DigitWord| b.lp.partial_cmp(&a.lp).unwrap_or(Ordering::Equal).then(a.wlen.cmp(&b.wlen)).then(a.rk.cmp(&b.rk)) == Ordering::Less;
            let better_ref = |a: DigitWordRef<'_>, b: &DigitWord| b.lp.partial_cmp(&a.lp()).unwrap_or(Ordering::Equal).then(a.wlen().cmp(&b.wlen)).then(a.rk().cmp(&b.rk)) == Ordering::Less;
            // A word whose core answer sits in a replaced reading: the core's next entry of it has to be looked for.
            let mut again: HashMap<WordBuf<'_>, DigitWord> = HashMap::new();
            for &e in &l.ents {
                let (h, w) = (Hit(e, true), v.lex.word_by_wix(e.wix));
                if !contains(&w) || layer.contains_key(w.as_str()) || again.contains_key(w.as_str()) {
                    continue;
                }
                let mine = self.digit_word(&v, h);
                match core.get_ref(&w) {
                    Some(c) if dead(c.rk()) => {
                        again.insert(w, mine);
                    }
                    Some(c) if better_ref(c, &mine) => {}
                    _ => {
                        layer.insert(w.to_string(), mine);
                    }
                }
            }
            if !again.is_empty() {
                let mut found: HashSet<WordBuf<'_>> = HashSet::new();
                // The words looked for, by number: `wix` is equal for equal words over both parts and each of these words is the core's
                // (it has a core answer), so a core entry's word is one of them exactly when its number is. The walk over every core entry
                // then compares numbers; the word is read only for a hit.
                let mut wanted: Vec<u32> = again.values().map(|d| d.wix).collect();
                wanted.sort_unstable();
                let wanted = |e: &Ent| {
                    let hit = wanted.binary_search(&e.wix).is_ok();
                    debug_assert!(hit || !again.contains_key(v.lex.word_by_wix(e.wix).as_str()), "a wanted word is found by its number");
                    hit
                };
                for e in cpart.ents.iter().filter(|e| wanted(e) && l.dead[e.rd as usize / 64] >> (e.rd % 64) & 1 == 0) {
                    let w = v.lex.word_by_wix(e.wix);
                    if let (Some(mine), false) = (again.get(w.as_str()), found.contains(w.as_str())) {
                        found.insert(w.clone());
                        let c = self.digit_word(&v, Hit(e, false));
                        layer.insert(w.to_string(), if better(&c, mine) { c } else { mine.clone() });
                    }
                }
                for (w, mine) in again {
                    layer.entry(w.to_string()).or_insert(mine);
                }
            }
        }
        DigitWords { core, layer }
    }
}

/// The prediction row after digits (docs/spec/english-mixed.md §7.6): (word, score, reading), best first, at most `limit`. `v` is the run's history word,
/// `cfg` the profile's scoring (`Lm::scoring`: its lambda and Kneser-Ney beta; a plain lambda keeps the side file's beta). With units (an unfinished syllable): the candidates of `predict` (compatibility, buckets, dedupe, order),
/// scored `lam * log10 P(w | v, D) + (1 - lam) * lp`, the successor layer (N(v,D->w) > 0 or N(D->w) > 0) first. Without units: the words of
/// the successor layer that the lexicon has, scored `log10 P(w | v, D)` alone, ordered the same way.
pub fn predict_digits(idx: &Index, lm: &Lm, table: &DigitTable, words: &DigitWords, cfg: impl Into<Scoring>, v: &str, units: &[Unit], limit: usize) -> Vec<(String, f64, Vec<String>)> {
    predict_digits_capped(idx, lm, table, words, cfg, v, units, limit, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_digits_capped(
    idx: &Index,
    lm: &Lm,
    table: &DigitTable,
    words: &DigitWords,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    limit: usize,
    max_chars: Option<usize>,
) -> Vec<(String, f64, Vec<String>)> {
    let mut scratch = ScanScratch::default();
    predict_digits_capped_with_scratch(idx, lm, table, None, words, cfg, v, units, limit, max_chars, &mut scratch)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_digits_capped_with_scratch(
    idx: &Index,
    lm: &Lm,
    table: &DigitTable,
    after: Option<AfterTables<'_>>,
    words: &DigitWords,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    limit: usize,
    max_chars: Option<usize>,
    scratch: &mut ScanScratch,
) -> Vec<(String, f64, Vec<String>)> {
    let cfg = cfg.into();
    if units.is_empty() {
        return row_digits_bare(lm, table, after, words, cfg, v, limit);
    }
    row_digits(idx, lm, table, after, cfg, v, &Query { units, mode: Mode::P, limit, max_chars }, scratch).into_iter().map(|(h, s, _)| (idx.hword(h).to_string(), s, idx.reading_names(h))).collect()
}

/// The order of a bare row: (-score, word length, reading, word).
fn known_order(a: (f64, &str, &DigitWordRef<'_>), b: (f64, &str, &DigitWordRef<'_>)) -> Ordering {
    b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal).then(a.2.wlen().cmp(&b.2.wlen())).then(a.2.rk().cmp(&b.2.rk())).then(a.1.cmp(b.1))
}

/// The words of a set that the lexicon has, ordered by (-score, word length, reading, word), at most `limit`: (word, score, reading).
fn known_row<'a, W: Borrow<str>>(rows: impl Iterator<Item = (f64, W, DigitWordRef<'a>)>, limit: usize) -> Vec<(String, f64, Vec<String>)> {
    let mut rows: Vec<_> = rows.collect();
    rows.sort_by(|a, b| known_order((a.0, a.1.borrow(), &a.2), (b.0, b.1.borrow(), &b.2)));
    rows.truncate(limit);
    rows.into_iter().map(|(s, w, info)| (w.borrow().to_string(), s, info.reading())).collect()
}

/// The prediction row behind an English word (docs/spec/english-mixed.md §8): (word, score, reading), best first, at most `limit`. `f` is the
/// word's row of the table, `v` the history word of the text before (`<s>` after English). With units: the words of `f` that are
/// compatible come first, scored `lam * log10 P(w | e) + (1 - lam) * lp`; then the other compatible words as `predict` orders them
/// (successors of `v` first). Without units: the words of `f` that the lexicon has, scored `log10 P(w | e)`.
pub fn predict_english(idx: &Index, lm: &Lm, f: &Followers, words: &DigitWords, cfg: impl Into<Scoring>, v: &str, units: &[Unit], mode: Mode, limit: usize) -> Vec<(String, f64, Vec<String>)> {
    predict_english_capped(idx, lm, f, words, cfg, v, units, mode, limit, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_english_capped(
    idx: &Index,
    lm: &Lm,
    f: &Followers,
    words: &DigitWords,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
) -> Vec<(String, f64, Vec<String>)> {
    let mut scratch = ScanScratch::default();
    predict_english_capped_with_scratch(idx, lm, f, words, cfg, v, units, mode, limit, max_chars, &mut scratch)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_english_capped_with_scratch(
    idx: &Index,
    lm: &Lm,
    f: &Followers,
    words: &DigitWords,
    cfg: impl Into<Scoring>,
    v: &str,
    units: &[Unit],
    mode: Mode,
    limit: usize,
    max_chars: Option<usize>,
    scratch: &mut ScanScratch,
) -> Vec<(String, f64, Vec<String>)> {
    let cfg = cfg.into();
    if units.is_empty() {
        return row_english_bare(lm, f, words, cfg, limit);
    }
    if limit == 0 {
        return Vec::new();
    }
    row_english(idx, lm, f, words, cfg, v, &Query { units, mode, limit, max_chars }, scratch).into_iter().map(|(h, s, _)| (idx.hword(h).to_string(), s, idx.reading_names(h))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
    }

    fn lm() -> Lm {
        Lm::load(&data_root().join("data/lm/bigram.sjlm")).unwrap()
    }

    fn toy(text: &str, lm: &Lm) -> Index {
        let capped = CappedLexicon::new(Arc::new(Lexicon::parse(text).unwrap()), "", lm, None).unwrap();
        Index::new(&capped, lm)
    }

    fn words(idx: &Index) -> Vec<String> {
        idx.ents.iter().map(|e| idx.word(&e).to_string()).collect()
    }

    /// `rd_to_lex` lists readings by the byte order of their `-`-joined text, none of them with a bare-tone syllable, and `ents`,
    /// `by_prefix` and `toneless` hold nothing of the left-out ones.
    fn check_reading_order(idx: &Index) {
        let joined = |r: u32| idx.base.reading_syllables(r as usize).join("-");
        let rds: Vec<u32> = idx.rd_to_lex.all().iter().collect();
        assert!(rds.windows(2).all(|w| joined(w[0]) < joined(w[1])), "rd_to_lex is not in the order of the joined text");
        let kept: HashSet<u32> = rds.iter().copied().collect();
        for r in 0..idx.base.reading_count() as u32 {
            let bare = idx.base.reading_syl_ids(r as usize).iter().any(|s| idx.syls[s as usize].is_none());
            assert_eq!(kept.contains(&r), !bare, "reading {}", joined(r));
        }
        assert!(idx.ents.iter().all(|e| kept.contains(&idx.rd_to_lex.get(e.rd as usize))));
        assert!(idx.ents.iter().all(|e| idx.syl_ids(&e).iter().all(|s| idx.syls[s as usize].is_some())));
        assert!(!idx.toneless.contains(&Vec::new()));
        // The build route: a `Vec`, exactly allocated. (The mapped route's own check is `predidx`'s round trip: a view as long as the section.)
        let Ents::Built(v) = &idx.ents else { panic!("an index built here holds its entries on the heap") };
        assert_eq!(v.capacity(), v.len());
    }

    #[test]
    fn ent_is_24_bytes() {
        assert_eq!(std::mem::size_of::<Ent>(), 24);
        assert_eq!(std::mem::align_of::<Ent>(), 8);
    }

    #[test]
    fn reading_numbers_follow_the_joined_text_and_bare_tones_are_left_out() {
        let lm = lm();
        // "ㄅ" < "ㄅ-ㄚ" < "ㄅㄚ" < "ㄅㄚˋ": the `-` sorts below every syllable character, so a shorter key is not always first;
        // the neutral tone's mark `˙` (U+02D9) leads its syllable and sorts below the zhuyin letters.
        let idx = toy(
            "ㄅㄚˋ 爸 -1.5\nㄅㄚ 把 -1.0\nㄅ-ㄚ 甲乙 -1.0\nㄅ 不 -1.0\nˇ 嗯 -1.0\nㄅ-ˇ 把嗯 -1.0\nˊ-ㄅㄚ 嗯爸 -1.0\n˙ㄅㄚ 吧 -3.0\nㄅㄚ-ㄅㄚ 爸爸 -1.0\n",
            &lm,
        );
        check_reading_order(&idx);
        let order: Vec<String> = idx.rd_to_lex.all().iter().map(|r| idx.base.reading_syllables(r as usize).join("-")).collect();
        assert_eq!(order, ["˙ㄅㄚ", "ㄅ", "ㄅ-ㄚ", "ㄅㄚ", "ㄅㄚ-ㄅㄚ", "ㄅㄚˋ"]);
        let left_out = ["嗯", "把嗯", "嗯爸"];
        assert!(words(&idx).iter().all(|w| !left_out.contains(&w.as_str())));
        let first = idx.by_prefix.get(&['ㄅ']).expect("the bucket of ㄅ");
        assert!(first.len() > 0 && first.iter().all(|i| !left_out.contains(&idx.word(&idx.ents.get(i as usize)).as_str())));
        assert!(!idx.has_toneless_syllable(&['ˇ']) && !idx.has_toneless_syllable(&['ˊ']));
        assert!(idx.has_toneless_syllable(&['ㄅ', 'ㄚ']) && idx.has_toneless_syllable(&['ㄅ']));
    }

    #[test]
    fn a_300_character_word_and_equal_scores_break_ties_by_length_reading_then_word_bytes() {
        let lm = lm();
        let long_reading = vec!["ㄅ"; 300].join("-");
        let long_word = "戊".repeat(300);
        let text = format!("ㄅㄚ 乙 -1.0\nㄅㄚ 甲 -1.0\nㄅㄚ 丙 -1.0\nㄅㄚˋ 丁 -1.0\n{long_reading} {long_word} -1.0\nㄅ 不 -2.0\n");
        let idx = toy(&text, &lm);
        // Same score: shorter word first; then the reading in text order (ㄅㄚ before ㄅㄚˋ, though 丁 sorts below the words of ㄅㄚ);
        // then the word's bytes (丙 U+4E19 < 乙 U+4E59 < 甲 U+7532).
        assert_eq!(words(&idx), ["丙", "乙", "甲", "丁", long_word.as_str(), "不"]);
        assert_eq!(idx.ents.get(4).wlen, 300);
        let order: Vec<String> = compat_words(&idx, &units_of("ㄅ")).into_iter().map(|x| x.0.to_string()).collect();
        assert_eq!(order, ["丙", "乙", "甲", "丁", long_word.as_str(), "不"]);
        check_reading_order(&idx);
    }

    #[test]
    fn the_shipped_lexicon_numbers_readings_in_text_order() {
        let (dir, packs) = (data_root().join("data/lexicon"), data_root().join("data/packs"));
        let mask = 31;
        let (lex, pack_text) = crate::engine::load_lexicon_packs(&dir, Some((&packs, mask))).unwrap();
        let overlay = crate::engine::capping_overlay(&dir, &pack_text).unwrap();
        let demote = crate::lm::Demote::parse(&std::fs::read_to_string(dir.join("demote.tsv")).unwrap()).unwrap();
        let lm = lm();
        let oov = crate::engine::read_packs_detailed(&packs, mask & crate::engine::PACK_OOV).unwrap();
        let capped = CappedLexicon::with_packs(lex, &overlay, &oov, &lm, Some(&demote)).unwrap();
        let idx = Index::new(&capped, &lm);
        check_reading_order(&idx);
        let left_out = idx.base.reading_count() - idx.rd_to_lex.len();
        assert_eq!(left_out, 4, "the four bare-tone readings");
    }

    /// A word whose best core entry is in a reading the layer replaces: `digit_words_shared` walks the core's entries for its next one, by
    /// word number, and gives what `digit_words` gives over the same rows parsed as one text. In a build with debug assertions the walk also
    /// checks that no entry it passes over by number is a word it looks for.
    #[test]
    fn the_digit_words_of_a_replaced_reading_are_found_by_word_number() {
        let lm = lm();
        let (base, pack) = ("ㄅㄚ 八 -3\nㄅㄚˊ 八 -3.5\nㄅㄚˊ 拔 -3\nㄇㄚ 媽 -3\n", "ㄅㄚ\t㐀\t-4\tacg\n");
        let core = Arc::new(Lexicon::parse(base).unwrap());
        let one = Arc::new(Lexicon::parse_with(base, Some(pack)).unwrap());
        let layered = Arc::new(core.with_layer(pack).unwrap());
        let cap = |l: &Arc<Lexicon>| CappedLexicon::with_packs(l.clone(), pack, "", &lm, None).unwrap();
        let (ca, cb) = (cap(&one), cap(&layered));
        let (ia, ib) = (ca.predict_index(&lm), cb.predict_index(&lm));
        let l = ib.layer.as_ref().expect("premise: a layer");
        let ba = ib.core.ents.iter().find(|e| ib.core.word(e) == "八" && e.wlen == 1).expect("premise: 八 in the core");
        assert!(l.dead[ba.rd as usize / 64] >> (ba.rd % 64) & 1 == 1, "premise: the best core entry of 八 is in the replaced reading");
        assert_eq!(ib.core.ents.iter().filter(|e| ib.core.word(e) == "八").count(), 2, "premise: the core has another entry of 八");
        let set: HashSet<&str> = ["八", "拔", "媽", "㐀", "無"].into_iter().collect();
        let (wa, wb) = (ia.digit_words(&set), ib.digit_words_shared(&set));
        assert_eq!(wa.rows().len(), 4);
        assert_eq!(wa.rows(), wb.rows());
    }

    /// The probe counts the entries `compat_words` walks. A pack layer that replaces a reading leaves the core's entries of that reading out and
    /// brings its own in, so the count equals the bucket of the index built from one text.
    #[cfg(feature = "pred-probe")]
    #[test]
    fn the_probe_counts_the_bucket_the_scan_walks_with_a_pack_layer() {
        let lm = lm();
        let (base, overlay, pack) = ("ㄅㄚ 八 -3\nㄇㄚ 媽 -3\n", "ㄅㄚ\t䶵\t-4\twikt\n", "ㄅㄚ\t㐀\t-4\tacg\n");
        let both = format!("{overlay}{pack}");
        let core = Arc::new(Lexicon::parse_with(base, Some(overlay)).unwrap());
        let one = Arc::new(Lexicon::parse_with(base, Some(&both)).unwrap());
        let layered = Arc::new(core.with_layer(pack).unwrap());
        let cap = |l: &Arc<Lexicon>| CappedLexicon::with_packs(l.clone(), &both, "", &lm, None).unwrap();
        let (ca, cb) = (cap(&one), cap(&layered));
        let (ia, ib) = (ca.predict_index(&lm), cb.predict_index(&lm));
        let u = [Unit { chars: vec!['ㄅ'], done: false, tone: None }];
        let n = ia.by_prefix.get(&['ㄅ'][..]).map_or(0, |b| b.len());
        assert_eq!(n, 3, "premise: 八, 䶵 and 㐀 in the one-text bucket");
        assert_eq!(ia.probe_first_bucket_len(&u), n, "one text");
        assert_eq!(ib.probe_first_bucket_len(&u), n, "layered: the core's replaced entries out, the layer's in");
        assert!(compat_words(ib, &u).len() <= ib.probe_first_bucket_len(&u));
    }

    /// `Index::start_totals` against the walk it replaces: `PlainCtx::seen` with `seen_lp` for every prefix, added in the walk's order. Bits of the
    /// totals, not of `lp_z`: its log10 would hide a last-bit difference.
    fn check_start_totals(idx: &Index, lm: &Lm, what: &str) -> Vec<[f64; 2]> {
        use crate::lm::Profile;
        let t = idx.start_totals(lm);
        let cx = lm.context_of("<s>");
        let ctx = lm.plain_ctx(cx);
        let row: Vec<(u32, u32)> = ctx.seen().collect();
        assert!(!row.is_empty(), "premise: the sentence start has successors");
        let prefixes = idx.prefixes();
        assert_eq!(prefixes.len(), idx.n_pids(), "premise: every number has a bucket");
        let mut all = vec![[0.0; 2]; idx.n_pids()];
        for p in &prefixes {
            let pid = idx.pid(p).unwrap();
            let seen: Vec<(u32, u32, f64)> = row.iter().filter_map(|&(w, k)| idx.seen_lp(w, p, pid).map(|lp| (w, k, lp))).collect();
            for (prof, profile) in [(0, Profile::Chat), (1, Profile::Formal)] {
                let mut want = 0.0;
                for &(w, k, lp) in &seen {
                    let pb = lm.unigram_back(lm.scoring(profile), Some(w), lp);
                    want += ctx.kept(k) + ctx.back * (pb - ctx.base(Some(w), pb));
                }
                let got = t.get(cx, pid, prof).expect("a total for every number");
                assert_eq!(got.to_bits(), want.to_bits(), "{what} {p:?} {profile:?}: {got} vs {want} over {} seen words", seen.len());
                all[pid as usize][prof] = got;
            }
        }
        for c in ["", "的", "\u{1}no-such-word"] {
            assert!(t.get(lm.context_of(c), 0, 0).is_none(), "{what}: {c:?} is not the sentence start");
        }
        all
    }

    /// Contract sent-start-memo §5.1 on a small lexicon with the shipped model, so that every word has a class and a place in the sentence start's row: a
    /// word whose replaced (dead) entry scores above its live one, a word the layer scores above the core and one the other way round, a word with
    /// several entries under one prefix, a prefix only the layer has, and a prefix whose core entries are all dead.
    #[test]
    fn start_totals_take_the_best_live_entry_of_each_word_once() {
        let lm = lm();
        let base = "ㄨㄛˇ 我 -1\nㄨㄛˋ 我 -4\nㄋㄧˇ 你 -3\nㄋㄧˊ 你 -2\nㄊㄚ 他 -2\nㄓㄜˋ 這 -2\nㄓㄟˋ 這 -3\nㄅㄨˋ 不 -2\n";
        let pack = "ㄨㄛˊ\t窩\t-3\tacg\nㄊㄚˊ\t他\t-1\tacg\nㄊㄚˇ\t他\t-6\tacg\nㄆㄧㄚ\t你\t-2.5\tacg\nㄓㄜˊ\t這\t-6\tacg\n";
        let core = Arc::new(Lexicon::parse(base).unwrap());
        let layered = Arc::new(core.with_layer(pack).unwrap());
        let capped = CappedLexicon::with_packs(layered, pack, "", &lm, None).unwrap();
        let mut idx = Index::over(Arc::new(capped.index_core(&lm)), &capped, &lm);
        for w in ["我", "你", "他", "這", "不"] {
            let (cw, _) = lm.class_emit(lm.word_id(w)).expect("premise: the word has a class");
            assert!(lm.plain_ctx(lm.context_of("<s>")).pc(cw).is_some(), "premise: so has the sentence start");
        }
        // By hand: here the layer took over every reading of 他 and 這 at the core's score. Their core entries live again, and 他 scores higher in the
        // layer than in the core, 這 lower.
        let (ta, zhe) = (lm.word_id("他").unwrap(), lm.word_id("這").unwrap());
        for pos in (0..idx.core.ents.len()).filter(|&i| [ta, zhe].contains(&idx.core.ents.get(i).wid)) {
            idx.layer.as_mut().unwrap().dead_ents[pos / 64] &= !(1 << (pos % 64));
        }
        for e in idx.layer.as_mut().unwrap().ents.iter_mut() {
            e.lp += if e.wid == ta { 1.0 } else if e.wid == zhe { -1.0 } else { 0.0 };
        }
        idx.remake_order(&lm);
        for (w, c, above) in [(ta, 'ㄊ', true), (zhe, 'ㄓ', false)] {
            let pid = idx.pid(&[c]).unwrap();
            let core = idx.core.ents.iter().filter(|e| e.wid == w).map(|e| e.lp).fold(f64::MIN, f64::max);
            let layer = idx.layer.as_ref().unwrap().ents.iter().filter(|e| e.wid == w).map(|e| e.lp).fold(f64::MIN, f64::max);
            assert!(if above { layer > core } else { layer < core }, "premise: {c}: layer {layer}, core {core}");
            assert_eq!(idx.seen_lp(w, &[c], pid), Some(layer.max(core)));
        }
        check_start_totals(&idx, &lm, "live");
        // Kill entries by hand (a pack replaces whole readings and brings the words back, capped or not; the bits are what every reader goes by).
        let at = |idx: &Index, w: &str, rd: &str| {
            let pos = idx.core.ents.iter().position(|e| idx.core.word(&e) == w && idx.reading_names(Hit(e, false)).join("-") == rd);
            pos.unwrap_or_else(|| panic!("premise: {w} {rd} in the core"))
        };
        let (wo, bu) = (at(&idx, "我", "ㄨㄛˇ"), at(&idx, "不", "ㄅㄨˋ"));
        let p: Vec<char> = "ㄨㄛ".chars().collect();
        let (wid, pid) = (lm.word_id("我").unwrap(), idx.pid(&p).unwrap());
        let before = idx.seen_lp(wid, &p, pid).unwrap();
        for pos in [wo, bu] {
            idx.layer.as_mut().unwrap().dead_ents[pos / 64] |= 1 << (pos % 64);
        }
        idx.remake_order(&lm);
        assert!(idx.seen_lp(wid, &p, pid).unwrap() < before, "premise: the dead entry scored above the live ones");
        let tot = check_start_totals(&idx, &lm, "dead");
        let b = idx.pid(&['ㄅ']).unwrap() as usize;
        assert_eq!(tot[b], [0.0; 2], "every entry under ㄅ is dead");
    }

    /// The same on the shipped bigram model alone, with no class table and no Kneser-Ney file: the terms then have no class part.
    #[test]
    fn start_totals_without_the_side_files() {
        let plain = Lm::parse(&std::fs::read(data_root().join("data/lm/bigram.sjlm")).unwrap()).unwrap();
        assert!(plain.class_slots() == 0 && plain.plain_ctx(plain.context_of("<s>")).pc_row().is_none(), "premise: no classes");
        let core = Arc::new(Lexicon::parse("ㄨㄛˇ 我 -1\nㄋㄧˇ 你 -3\nㄊㄚ 他 -2\nㄊㄚ 她 -2.5\n").unwrap());
        let capped = CappedLexicon::new(Arc::new(core.with_layer("ㄊㄚˊ\t他\t-1\tacg\n").unwrap()), "", &plain, None).unwrap();
        let tot = check_start_totals(capped.predict_index(&plain), &plain, "no side files");
        assert!(tot.iter().any(|t| t[0] != 0.0));
    }

    /// Contract sent-start-memo §5.1, §5.6 on the shipped data: with no pack, with each pack, with the default packs and with all of them, every total is
    /// the walk's bit for bit, and the table is small.
    #[test]
    fn start_totals_are_the_walk_bit_for_bit_on_the_shipped_data() {
        use crate::engine::{capping_overlay, load_lexicon_packs, read_packs_detailed, PACK_ALL, PACK_OOV};
        let (lm, dir, packs) = (lm(), data_root().join("data/lexicon"), data_root().join("data/packs"));
        let masks: Vec<u32> = [0, 29, PACK_ALL].into_iter().chain((0..32).map(|i| 1 << i).filter(|b| PACK_ALL & b != 0)).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while let Some(&mask) = masks.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let (lex, text) = load_lexicon_packs(&dir, (mask != 0).then_some((packs.as_path(), mask))).unwrap();
                        let oov = read_packs_detailed(&packs, mask & PACK_OOV).unwrap();
                        let capped = CappedLexicon::with_packs(lex, &capping_overlay(&dir, &text).unwrap(), &oov, &lm, None).unwrap();
                        let idx = capped.predict_index(&lm);
                        let tot = check_start_totals(idx, &lm, &format!("mask {mask}"));
                        assert!(tot.iter().any(|t| t[0].to_bits() != t[1].to_bits()), "premise: the two profiles differ");
                        assert!(std::mem::size_of_val(&idx.start_totals(&lm).tot[..]) <= 64 << 10, "mask {mask}");
                    }
                });
            }
        });
    }

    /// Contract sent-start-memo §5.6: with the prebuilt files read through the block cache, building the totals leaves the cache alone, with no pack and
    /// with the default ones (the layer's entries also need their readings).
    #[test]
    fn start_totals_do_not_go_through_the_block_cache() {
        use crate::engine::{load_lexicon_packs, AssetMode, LEXICON_BIN_FILE, PREDIDX_BIN_FILE};
        let (root, lm_path) = (data_root(), data_root().join("data/lm/bigram.sjlm"));
        if !in_child("predict::tests::start_totals_do_not_go_through_the_block_cache") {
            return;
        }
        let dir = temp_predscan_dir("starttotals");
        for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap().map(Result::unwrap).filter(|e| e.file_type().unwrap().is_file()) {
            std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
        crate::lexbin::write_atomic(&dir.join(LEXICON_BIN_FILE), &crate::lexbin::build_image(&dir).unwrap()).unwrap();
        crate::lexbin::write_atomic(&dir.join(PREDIDX_BIN_FILE), &crate::predidx::build_image(&dir, &lm_path).unwrap()).unwrap();
        let lm = Lm::load(&lm_path).unwrap();
        let (_, pack) = load_lexicon_packs(&root.join("data/lexicon"), Some((root.join("data/packs").as_path(), 29))).unwrap();
        for (name, pack) in [("no pack", None), ("default packs", Some(pack.as_str()))] {
            let capped = open_synthetic_capped(&dir, &lm, pack, AssetMode::MemoryFirst);
            let idx = capped.predict_index(&lm);
            assert!(idx.test_core_cached() && idx.layer.is_some() == pack.is_some(), "premise: the index is read through the cache");
            crate::block_cache::purge_all();
            let ((_, m0), d0) = (crate::block_cache::stats(), crate::block_cache::direct_reads());
            let t = idx.start_totals(&lm);
            let ((_, m1), d1) = (crate::block_cache::stats(), crate::block_cache::direct_reads());
            println!("start_totals, {name}: {} block-cache misses, {} direct reads", m1 - m0, d1 - d0);
            assert!(t.tot.iter().any(|t| t[0] != 0.0));
            assert!(m1 - m0 <= 16, "{name}: {} misses", m1 - m0);
            check_start_totals(idx, &lm, name); // the totals read through the mappings are the walk's
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paged_u32_cross_page_boundaries() {
        let p = PagedU32::PAGE_LEN;
        for len in [0, 1, p - 1, p, p + 1, 2 * p + 7] {
            let mut a = PagedU32::new(len, 42);
            assert_eq!(a.len(), len);
            let mut idxs: Vec<usize> = [0, 1, p.saturating_sub(1), p, p + 1, len.saturating_sub(1)]
                .into_iter()
                .filter(|&i| i < len)
                .collect();
            idxs.sort_unstable();
            idxs.dedup();
            for &i in &idxs {
                assert_eq!(a.get(i), 42);
                a.set(i, i as u32);
                a.add_assign(i, 7);
                assert_eq!(a.get(i), i as u32 + 7);
            }
            let b = PagedU32::from_iter_len(len, (0..len as u32).map(|x| x.wrapping_mul(3).wrapping_add(1)));
            assert_eq!(b.len(), len);
            for &i in &idxs {
                assert_eq!(b.get(i), (i as u32).wrapping_mul(3).wrapping_add(1));
            }
        }
    }

    #[test]
    fn digit_words_shared_sharded_matches_hashset_and_shares_cache() {
        let lm = lm();
        let (base, pack) = ("ㄅㄚ 八 -3\nㄅㄚˊ 八 -3.5\nㄅㄚˊ 拔 -3\nㄇㄚ 媽 -3\n", "ㄅㄚ\t㐀\t-4\tacg\n");
        let core = Arc::new(Lexicon::parse(base).unwrap());
        let layered = Arc::new(core.with_layer(pack).unwrap());
        let cap = CappedLexicon::with_packs(layered, pack, "", &lm, None).unwrap();
        let idx = cap.predict_index(&lm);
        let list = ["八", "拔", "媽", "㐀", "無", "八"];
        let set: HashSet<&str> = list.iter().copied().collect();
        let mut sharded = crate::digits::ShardedWords::new();
        for w in list {
            sharded.insert(w);
        }
        assert_eq!(sharded.len(), set.len());
        for w in ["八", "拔", "媽", "㐀", "無", "他"] {
            assert_eq!(sharded.contains(w), set.contains(w));
        }
        let ws = idx.digit_words_shared_sharded(&sharded);
        assert_eq!(idx.core.words.lock().unwrap().len(), 1);
        let wh = idx.digit_words_shared(&set);
        assert_eq!(idx.core.words.lock().unwrap().len(), 1, "sharded and HashSet share the exact same cache key");
        assert_eq!(ws.rows(), wh.rows());
    }

    #[test]
    fn index_core_words_scans_unlocked_and_recovers_from_poison() {
        let lm = lm();
        let base = "ㄅㄚ 八 -3\nㄅㄚˊ 拔 -3\nㄇㄚ 媽 -3\n";
        let core = Arc::new(Lexicon::parse(base).unwrap());
        let cap = CappedLexicon::with_packs(core, "", "", &lm, None).unwrap();
        let idx = cap.predict_index(&lm);

        // Verify `self.core.words` is NOT held while scanning `cpart.ents` (SEC-BC-03).
        let words = ["八", "拔"];
        let saw_unlocked = std::cell::Cell::new(false);
        let dw = idx.digit_words_shared_with(words.len(), words.iter().copied(), |w| {
            let unlocked = idx.core.words.try_lock().is_ok();
            assert!(unlocked, "IndexCore::words lock must be dropped before scanning cpart.ents");
            saw_unlocked.set(true);
            words.contains(&w)
        });
        assert!(saw_unlocked.get());
        assert_eq!(dw.rows().len(), 2);

        // Poison `self.core.words` and verify subsequent calls recover and clear poison.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = idx.core.words.lock().unwrap();
            panic!("synthetic words cache poison");
        }));
        assert!(idx.core.words.is_poisoned());
        let set: HashSet<&str> = ["媽"].into_iter().collect();
        let dw2 = idx.digit_words_shared(&set);
        assert!(!idx.core.words.is_poisoned(), "digit_words_shared_with must call clear_poison()");
        assert_eq!(dw2.rows().len(), 1);
    }

    #[test]
    fn predict_lazy_pred_ctx_skips_when_no_candidate_needs_lm() {
        let lm = lm();
        let base = "ㄅㄚ-ㄇㄚ 八媽 -3\nㄅㄚ-ㄅㄚ 八八 -3.5\nㄇㄚ 媽 -3\n";
        let core = Arc::new(Lexicon::parse(base).unwrap());
        let cap = CappedLexicon::with_packs(core, "", "", &lm, None).unwrap();
        let idx = cap.predict_index(&lm);
        let et = crate::english_next::EnglishTable::parse("E\tapi\t10\nW\tapi\t媽\t5\n").unwrap();
        let fol = et.get("api").unwrap();
        let dw = idx.digit_words_shared(&et.all_words());

        let u_empty = [Unit { chars: vec!['ㄆ'], done: false, tone: None }];
        let u_ba = [Unit { chars: vec!['ㄅ', 'ㄚ'], done: false, tone: None }];
        let u_ba_incompat = [
            Unit { chars: vec!['ㄅ', 'ㄚ'], done: true, tone: None },
            Unit { chars: vec!['ㄆ'], done: false, tone: None },
        ];
        let u_ma = [Unit { chars: vec!['ㄇ', 'ㄚ'], done: true, tone: None }];

        // 1. Empty bucket: never calls `lm.pred_ctx`.
        let _ = crate::lm::take_pred_ctx_calls_for_test();
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_empty, Mode::P, 10, None).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 2. Non-empty bucket (`ㄅㄚ` has 2-char words) excluded by `max_chars = Some(1)`: 0 `pred_ctx` calls.
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_ba, Mode::P, 10, Some(1)).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 3. Non-empty bucket (`ㄅㄚ`) where no entry matches the 2nd unit (`ㄆ`): 0 `pred_ctx` calls.
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_ba_incompat, Mode::P, 10, None).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 4. `predict_english_capped`: non-empty bucket excluded by `max_chars` -> 0 `pred_ctx` calls.
        assert!(predict_english_capped(&idx, &lm, fol, &dw, 0.5, "<s>", &u_ba, Mode::P, 10, Some(1)).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 5. `predict_english_capped`: compatible entry (`媽`) is in `fol` -> scored via `fol`, 0 `pred_ctx` calls.
        let eng_rows = predict_english_capped(&idx, &lm, fol, &dw, 0.5, "<s>", &u_ma, Mode::P, 10, None);
        assert_eq!(eng_rows.len(), 1);
        assert_eq!(eng_rows[0].0, "媽");
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 6. Non-empty bucket with compatible entries (`ㄅㄚ`): initializes `pred_ctx` exactly once.
        let rows = predict_capped(&idx, &lm, 0.5, "<s>", &u_ba, Mode::P, 10, None);
        assert_eq!(rows.len(), 2);
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 1);
    }

    /// D8 (docs/spec/prediction.md §2.6): the `(word, reading)` of a `refill` row is left out of the zhuyin prediction list before the
    /// word dedupe, so the word's other readings still list it once; a `refill-pred` row and the homophones of the left-out reading stay.
    #[test]
    fn refill_readings_are_left_out_before_the_word_dedupe() {
        let lm = lm();
        // 北's refill reading scores above its own ㄅㄟˇ, so under ㄅ the scan meets it first.
        let base = "ㄅㄟˇ 北 -6.0\nㄅㄛˋ 北 -2.0\nㄅㄛˋ 播 -4.0\nㄅㄛˋ 薄 -4.5\nㄉㄚˋ 大 -3.0\nㄉㄞˋ 大 -2.5\n";
        let overlay = "ㄅㄛˋ\t北\t-2.0\trefill\nㄉㄞˋ\t大\t-2.5\trefill-pred\n";
        let cap = CappedLexicon::with_packs(Arc::new(Lexicon::parse(base).unwrap()), overlay, "", &lm, None).unwrap();
        let idx = cap.predict_index(&lm);
        let unit = |c: &[char], done: bool, tone: Option<char>| Unit { chars: c.to_vec(), done, tone };
        let readings_of = |rows: &[(String, f64, bool, Vec<String>)], w: &str| rows.iter().filter(|r| r.0 == w).map(|r| r.3.join("-")).collect::<Vec<_>>();
        for mode in [Mode::P, Mode::PA] {
            let run = |u: &[Unit]| predict_capped(idx, &lm, 0.5, "<s>", u, mode, 10, None);
            // A single unfinished unit (the bucket fast path) and a finished toned one.
            let b = run(&[unit(&['ㄅ'], false, None)]);
            assert_eq!(readings_of(&b, "北"), ["ㄅㄟˇ"], "listed once, by the reading that is not left out");
            assert_eq!(readings_of(&b, "播"), ["ㄅㄛˋ"]);
            let bo = run(&[unit(&['ㄅ', 'ㄛ'], true, Some('ˋ'))]);
            assert!(readings_of(&bo, "北").is_empty());
            assert_eq!((readings_of(&bo, "播").len(), readings_of(&bo, "薄").len()), (1, 1), "the reading's other words stay");
            let d = run(&[unit(&['ㄉ'], false, None)]);
            assert_eq!(readings_of(&d, "大"), ["ㄉㄞˋ"], "a refill-pred reading is predicted");
        }
        // With no refill row the index lists the same entries and 北 by its best reading: only the list changes, never the index.
        let plain = CappedLexicon::with_packs(Arc::new(Lexicon::parse(base).unwrap()), "", "", &lm, None).unwrap();
        let pidx = plain.predict_index(&lm);
        assert_eq!(pidx.ents.len(), idx.ents.len());
        let b = predict_capped(pidx, &lm, 0.5, "<s>", &[unit(&['ㄅ'], false, None)], Mode::P, 10, None);
        assert_eq!(readings_of(&b, "北"), ["ㄅㄛˋ"]);
    }

    /// SEC-3A-06: `PagedF64` multi-page indexing across page boundaries and safe empty
    /// `class_slice()` on `LpzCore::default()` (`fast == false`, `slots == 0`) and
    /// `LayerLpz::default()`.
    #[test]
    fn paged_f64_multi_page_and_empty_prefix_tab_guards() {
        let len = PagedF64::PAGE_LEN * 2 + 5;
        let mut p = PagedF64::new(len);
        assert_eq!(p.pages.len(), 3);
        let probes = [0usize, PagedF64::PAGE_LEN - 1, PagedF64::PAGE_LEN, PagedF64::PAGE_LEN + 7, len - 1];
        for &idx in &probes {
            assert_eq!(p.get(idx), 0.0);
            p.add_assign(idx, (idx as f64) + 0.25);
        }
        for &idx in &probes {
            assert_eq!(p.get(idx).to_bits(), ((idx as f64) + 0.25).to_bits());
        }
        // Zero-length `PagedF64` allocates no pages.
        let empty = PagedF64::new(0);
        assert!(empty.pages.is_empty());

        // `LpzCore::default()` (`fast == false`, empty `tab_off`) & `LayerLpz::default()` never panic on `class_slice`.
        let core_empty = LpzCore::default();
        assert!(!core_empty.fast);
        assert!(core_empty.class_slice(0).0.is_empty());
        assert!(core_empty.class_slice(999).0.is_empty());
        let layer_empty = LayerLpz::default();
        assert!(layer_empty.class_slice(0).0.is_empty());
        assert!(layer_empty.class_slice(999).0.is_empty());
    }

    /// SEC-3A-05: `CompactDigitWords` stores `Arc<Lexicon>` matching pack-layer syllables so
    /// pack-only syllables never panic OOB in `Index::digit_words` or `digit_words_shared`,
    /// preserves full `u64` `rk`, and produces identical `rows()`.
    #[test]
    fn compact_digit_words_handles_pack_only_syllables_and_matches_shared() {
        let lm = lm();
        let core = Arc::new(Lexicon::parse("ㄅㄚ 八 -3\nㄇㄚ 媽 -3\n").unwrap());
        // Pack introduces a brand-new syllable `ㄆㄧㄚ` (id >= core.syllables().len()) and overrides `八` under it.
        let pack = "ㄆㄧㄚ\t啪\t-2.5\tacg\nㄆㄧㄚ-ㄅㄚ\t啪八\t-2.0\tacg\n";
        let layered = Arc::new(core.with_layer(pack).unwrap());
        assert!(layered.syllables().len() > core.syllables().len(), "premise: pack adds a new syllable");
        let core_capped = Arc::new(crate::lm::CappedCore::build(&core, "", "", &lm, None, None));
        let capped = CappedLexicon::layered(layered.clone(), core_capped, &lm, None).unwrap();
        let idx = capped.predict_index(&lm);

        let want: HashSet<String> = ["八", "媽", "啪", "啪八"].into_iter().map(String::from).collect();
        let dw_direct = idx.digit_words(&want);
        let dw_shared = idx.digit_words_shared(&want);
        assert_eq!(dw_direct.rows(), dw_shared.rows(), "direct and shared CompactDigitWords must match bit-for-bit");
        assert_eq!(dw_direct.rows().len(), 4);
        assert!(dw_direct.rows().iter().any(|r| r.0 == "啪" && r.4 == ["ㄆㄧㄚ"]));
        assert!(dw_direct.rows().iter().any(|r| r.0 == "啪八" && r.4 == ["ㄆㄧㄚ", "ㄅㄚ"]));
    }

    /// Regression: text-built lexicon words whose UTF-8 byte length exceeds `u16::MAX` (e.g. 16,384
    /// 4-byte characters = 65,536 bytes) spill into `CompactDigitWords::overflow` without panicking
    /// on either `digit_words` or `digit_words_shared`.
    #[test]
    fn compact_digit_words_handles_over_u16_word_via_overflow() {
        let lm = lm();
        let n_chars = 16_384usize;
        let long_syls = std::iter::repeat_n("ㄅ", n_chars).collect::<Vec<_>>().join("-");
        let long_word: String = std::iter::repeat_n('\u{20000}', n_chars).collect();
        assert_eq!(long_word.len(), 65_536);
        let text = format!("ㄅㄚ 八 -3\n{long_syls} {long_word} -4\n");
        let core = Arc::new(Lexicon::parse(&text).unwrap());
        let core_capped = Arc::new(crate::lm::CappedCore::build(&core, "", "", &lm, None, None));
        let capped = CappedLexicon::layered(core.clone(), core_capped, &lm, None).unwrap();
        let idx = capped.predict_index(&lm);

        let want: HashSet<String> = ["八".to_string(), long_word.clone()].into_iter().collect();
        let dw_direct = idx.digit_words(&want);
        let dw_shared = idx.digit_words_shared(&want);
        assert_eq!(dw_direct.rows(), dw_shared.rows());
        assert_eq!(dw_direct.rows().len(), 2);
        assert!(dw_direct.wix("八").is_some());
        assert!(dw_direct.wix(&long_word).is_some());
        assert_eq!(dw_direct.core.entries.len(), 1);
        assert_eq!(dw_direct.core.overflow.len(), 1);
    }

    fn temp_predscan_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("shanjie-predscan-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs `name` alone in a single-threaded child process so process-global `BlockCache` and
    /// `DIRECT_READS` counters cannot be moved by parallel unit tests.
    fn in_child(name: &str) -> bool {
        if std::env::var_os("SHANJIE_PREDSCAN_CHILD").is_some() {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1", "--nocapture"])
            .env("SHANJIE_PREDSCAN_CHILD", "1")
            .output()
            .expect("spawn isolated predict test child");
        print!("{}", String::from_utf8_lossy(&out.stdout));
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        assert!(
            out.status.success(),
            "isolated child {name} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        false
    }

    fn write_synthetic_images(dir: &std::path::Path, text: &str, lm: &Lm) {
        let lex = Lexicon::parse(text).unwrap();
        let mut meta = crate::lexbin::Meta {
            tool: "shanjie lexbin predscan-test".into(),
            neutral_delta_bits: crate::tone3::neutral_delta().to_bits(),
            ..Default::default()
        };
        for (i, file) in crate::lexbin::SOURCES.iter().enumerate().take(crate::lexbin::REQUIRED_SOURCES) {
            let p = dir.join(file);
            let bytes = if i == 0 { text.as_bytes() } else { b"" };
            std::fs::write(&p, bytes).unwrap();
            meta.sources[i] = (bytes.len() as u64, crate::eval::sha256(bytes));
        }
        crate::lexbin::write_atomic(
            &dir.join(crate::engine::LEXICON_BIN_FILE),
            &crate::lexbin::encode(lex.core.to_parts(), &meta),
        )
        .unwrap();
        let base = Arc::new(Lexicon::over(Arc::new(
            crate::lexbin::open(
                &dir.join(crate::engine::LEXICON_BIN_FILE),
                dir,
                true,
                crate::tone3::neutral_delta(),
                false,
                crate::engine::AssetMode::MemoryFirst,
            )
            .unwrap(),
        )));
        let core_capped = crate::lm::CappedCore::build(&base, "", "", lm, None, None);
        let built = core_capped.index_core(base.clone(), lm);
        let bind = crate::predidx::Bind::of(&base, lm);
        crate::lexbin::write_atomic(
            &dir.join(crate::engine::PREDIDX_BIN_FILE),
            &crate::predidx::encode(&core_capped, &built, &bind, crate::predidx::TOOL),
        )
        .unwrap();
    }

    fn open_synthetic_capped(
        dir: &std::path::Path,
        lm: &Lm,
        pack: Option<&str>,
        mode: crate::engine::AssetMode,
    ) -> CappedLexicon {
        let base = Arc::new(Lexicon::over(Arc::new(
            crate::lexbin::open(
                &dir.join(crate::engine::LEXICON_BIN_FILE),
                dir,
                true,
                crate::tone3::neutral_delta(),
                false,
                mode,
            )
            .unwrap(),
        )));
        let core_capped = Arc::new(
            crate::predidx::open_mode(&dir.join(crate::engine::PREDIDX_BIN_FILE), base.clone(), lm, None, mode)
                .unwrap(),
        );
        let lex = match pack {
            Some(p) => Arc::new(base.with_layer(p).unwrap()),
            None => base,
        };
        CappedLexicon::layered(lex, core_capped, lm, None).unwrap()
    }

    fn cjk_word(idx: usize) -> String {
        let c = char::from_u32(0x4E00 + (idx as u32 % 0x4000)).unwrap();
        let d = char::from_u32(0x4E00 + ((idx as u32 / 0x4000) % 0x4000)).unwrap();
        if idx < 0x4000 { c.to_string() } else { format!("{d}{c}") }
    }

    #[test]
    fn speed_first_views_return_le_slices_without_streaming() {
        let lm = lm();
        let mut text = String::new();
        for i in 0..48usize {
            let syl = if i % 2 == 0 { "ㄅㄚ" } else { "ㄅㄛ" };
            text.push_str(&format!("{syl} {} -{:.2}\n", cjk_word(i), 1.0 + i as f64 * 0.05));
        }
        for i in 0..6usize {
            text.push_str(&format!("ㄆㄚ {} -{:.2}\n", cjk_word(500 + i), 1.0 + i as f64 * 0.05));
        }
        let dir = temp_predscan_dir("speedfirst");
        write_synthetic_images(&dir, &text, &lm);

        let spd = open_synthetic_capped(&dir, &lm, None, crate::engine::AssetMode::SpeedFirst);
        let mem = open_synthetic_capped(&dir, &lm, None, crate::engine::AssetMode::MemoryFirst);
        let sidx = spd.predict_index(&lm);
        let midx = mem.predict_index(&lm);

        assert!(sidx.core.ents.is_mapped());
        assert!(matches!(sidx.core.ents.view(), EntsView::Le(_)));
        assert!(matches!(sidx.core.rd_to_lex.all(), U32View::Le(_)));
        assert!(matches!(sidx.core.by_prefix.pos.all(), U32View::Le(_)));

        let mut scratch = ScanScratch::default();
        let bucket = sidx.bucket_with_scratch(&['ㄅ'], &mut scratch.merge).unwrap();
        assert!(!bucket.use_stream, "SpeedFirst must never enable streaming");
        assert!(scratch.merge.ent_win.buf.is_empty());
        assert!(scratch.merge.pos_buf.buf.is_empty());
        assert!(scratch.merge.pos_buf.raw.is_empty());
        assert!(scratch.ahead.lb.is_none());

        let u_ba = [Unit { chars: vec!['ㄅ'], done: false, tone: None }];
        let u_b_full = [Unit { chars: vec!['ㄅ', 'ㄚ'], done: true, tone: None }];
        let u_pa = [Unit { chars: vec!['ㄆ'], done: false, tone: None }];

        for u in [&u_ba[..], &u_b_full[..], &u_pa[..]] {
            let s_pred = predict_capped_with_scratch(sidx, &lm, 0.5, "<s>", u, Mode::P, 20, None, &mut scratch);
            let m_pred = predict_capped(midx, &lm, 0.5, "<s>", u, Mode::P, 20, None);
            assert_eq!(
                s_pred.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2, r.3.clone())).collect::<Vec<_>>(),
                m_pred.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2, r.3.clone())).collect::<Vec<_>>(),
            );
            let s_cw = compat_words_with_scratch(sidx, u, &mut scratch);
            let m_cw = compat_words(midx, u);
            assert_eq!(
                s_cw.iter().map(|r| (r.0.as_str().to_string(), r.1.to_bits(), r.2)).collect::<Vec<_>>(),
                m_cw.iter().map(|r| (r.0.as_str().to_string(), r.1.to_bits(), r.2)).collect::<Vec<_>>(),
            );
        }
        assert!(scratch.merge.ent_win.buf.is_empty(), "SpeedFirst must allocate 0 B for ent_win");
        assert!(scratch.merge.pos_buf.buf.is_empty(), "SpeedFirst must allocate 0 B for pos_buf.buf");
        assert!(scratch.merge.pos_buf.raw.is_empty(), "SpeedFirst must allocate 0 B for pos_buf.raw");
        assert!(scratch.ahead.lb.is_none(), "SpeedFirst must allocate 0 B for ahead.lb");

        drop(spd);
        drop(mem);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn memory_first_short_bucket_skips_ent_window_and_coalesces_positions() {
        if !in_child("predict::tests::memory_first_short_bucket_skips_ent_window_and_coalesces_positions") {
            return;
        }
        let lm = lm();
        let mut text = String::new();
        for i in 0..16usize {
            text.push_str(&format!("ㄆㄚ {} -{:.2}\n", cjk_word(100 + i), 1.0 + i as f64 * 0.05));
        }
        for i in 0..64usize {
            text.push_str(&format!("ㄅㄚ {} -{:.2}\n", cjk_word(200 + i), 1.0 + i as f64 * 0.05));
        }
        let dir = temp_predscan_dir("shortbucket");
        write_synthetic_images(&dir, &text, &lm);

        let mem = open_synthetic_capped(&dir, &lm, None, crate::engine::AssetMode::MemoryFirst);
        let idx = mem.predict_index(&lm);

        crate::block_cache::purge_all();
        let mut scratch = ScanScratch::default();
        let mut bucket = idx.bucket_with_scratch(&['ㄆ'], &mut scratch.merge).unwrap();
        let len = bucket.a.len();
        assert!((2..=32).contains(&len), "premise: short bucket length 2..=32, got {len}");
        assert!(!bucket.use_stream, "short MemoryFirst bucket must not enable streaming");
        assert!(scratch.merge.ent_win.buf.is_empty(), "short bucket must allocate 0 B for ent_win");

        let (h0, m0) = crate::block_cache::stats();
        let mut got = Vec::with_capacity(len);
        while let Some(p) = bucket.next_pos(&mut scratch.merge) {
            got.push(p.0 as usize);
        }
        let (h1, m1) = crate::block_cache::stats();
        let lookups = (h1 - h0) + (m1 - m0);
        let expected: Vec<usize> = (0..len).map(|k| bucket.a.at(k)).collect();
        assert_eq!(got, expected);
        assert!(scratch.merge.ent_win.buf.is_empty(), "ent_win must remain empty after short bucket scan");
        assert!(
            lookups <= 2,
            "short bucket position coalescing expected <= 2 BlockCache lookups, got {lookups} (hits={}, misses={})",
            h1 - h0,
            m1 - m0
        );

        drop(mem);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn memory_first_ahead_multi_stretch_matches_direct_scan_bit_for_bit() {
        let lm = lm();
        let syls = ["ㄅㄚ", "ㄅㄚˊ", "ㄅㄚˇ", "ㄅㄛ", "ㄅㄛˊ", "ㄅㄟ", "ㄅㄠ", "ㄅㄧ"];
        let total = 2 * SCAN_AHEAD + 500;
        let mut text = String::new();
        for i in 0..total {
            let syl = syls[i % syls.len()];
            // Mix 1-char and 2-char words so `keep` (`max_chars = Some(1)`) excludes entries across every stretch.
            let (reading, word) = if i % 5 == 0 {
                (format!("{syl}-ㄇㄚ"), format!("{}媽", cjk_word(i)))
            } else {
                (syl.to_string(), cjk_word(i))
            };
            text.push_str(&format!("{reading} {word} -{:.4}\n", 1.0 + i as f64 * 0.001));
        }
        // Pack layer injects entries interleaved across the bucket under a brand-new reading.
        let mut pack = String::new();
        for i in 0..15usize {
            pack.push_str(&format!("ㄅㄚˋ\t{}\t-{:.4}\tacg\n", cjk_word(10000 + i), 1.05 + i as f64 * 0.3));
        }
        let dir = temp_predscan_dir("aheadmulti");
        write_synthetic_images(&dir, &text, &lm);

        let mem = open_synthetic_capped(&dir, &lm, Some(&pack), crate::engine::AssetMode::MemoryFirst);
        let idx = mem.predict_index(&lm);
        let units = [Unit { chars: vec!['ㄅ', 'ㄚ'], done: false, tone: None }];
        let mode = Mode::P;
        let max_chars = Some(1usize);
        let keep = |e: &Ent| !max_chars.is_some_and(|mc| e.wlen as usize > mc) && (e.wlen as usize) >= units.len();

        let mut scratch = ScanScratch::default();
        let mut ahead = Ahead::new();
        let mut stretches_check = 0usize;
        for pass in 0..2 {
            let mut bucket = idx.bucket_with_scratch(&['ㄅ'], &mut scratch.merge).unwrap();
            assert!(bucket.use_stream, "premise: multi-stretch bucket uses streaming");
            ahead.reset();
            let mut count = 0usize;
            let mut layer_seen = 0usize;
            let mut excluded_seen = 0usize;
            let mut kept_core_seen = 0usize;
            while let Some((p, h)) = ahead.next(&mut bucket, &mut scratch.merge, idx, &units, mode, keep) {
                let got = ahead.get();
                let want = if h.1 {
                    layer_seen += 1;
                    None
                } else if !keep(&h.0) {
                    excluded_seen += 1;
                    None
                } else {
                    kept_core_seen += 1;
                    let lex_r = bucket.lex_r(&h);
                    let ok = compat_in(&units, mode, &bucket.syl_ids(&h), |s| idx.syl(s));
                    Some((ok, lex_r))
                };
                assert_eq!(got, want, "pass={pass} entry={count} p=({}, {}) rd={}", p.0, p.1, h.0.rd);
                count += 1;
            }
            assert!(count > 2 * SCAN_AHEAD, "must span at least 3 stretches, got {count}");
            assert!(layer_seen > 0 && excluded_seen > 0 && kept_core_seen > 0);
            stretches_check += count;
        }
        assert!(stretches_check > 4 * SCAN_AHEAD);

        drop(mem);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pred_scan_scratch_reuse_across_cuts_matches_fresh_calls() {
        if !in_child("predict::tests::pred_scan_scratch_reuse_across_cuts_matches_fresh_calls") {
            return;
        }
        let lm = lm();
        // Build total_ents > 64 * 60 so `ㄆ` (60 entries) is strictly sparse (`len > 32` && `len * 64 < total_ents`)
        // while `ㄅ` (3,900 entries) is dense (`len * 64 >= total_ents`) and `ㄇ` (12 entries) is short (`2..=32`).
        let mut text = String::new();
        for i in 0..3900usize {
            let syl = if i % 2 == 0 { "ㄅㄚ" } else { "ㄅㄛ" };
            let w = cjk_word(i);
            text.push_str(&format!("{syl} {w} -{:.4}\n", 1.0 + i as f64 * 0.001));
        }
        let mut sparse_words = Vec::new();
        for i in 0..60usize {
            let syl = if i % 2 == 0 { "ㄆㄚ" } else { "ㄆㄛ" };
            let w = cjk_word(5000 + i);
            if i < 10 {
                sparse_words.push(w.clone());
            }
            text.push_str(&format!("{syl} {w} -{:.4}\n", 1.0 + i as f64 * 0.01));
        }
        for i in 0..12usize {
            let w = cjk_word(6000 + i);
            text.push_str(&format!("ㄇㄚ {w} -{:.4}\n", 1.0 + i as f64 * 0.05));
        }
        let dir = temp_predscan_dir("scratchreuse");
        write_synthetic_images(&dir, &text, &lm);

        let mem = open_synthetic_capped(&dir, &lm, None, crate::engine::AssetMode::MemoryFirst);
        let idx = mem.predict_index(&lm);
        assert!(idx.core.ents.len() == 3972);
        assert!(3900usize * 64 >= idx.core.ents.len(), "premise: dense bucket");
        assert!(60usize > 32 && 60usize * 64 < idx.core.ents.len(), "premise: sparse bucket");

        let mut d_tsv = String::from("T\t100\nN\t10\nC\t1\t4\n");
        let mut e_tsv = String::from("E\tapi\t100\n");
        for w in sparse_words.iter().take(5) {
            d_tsv.push_str(&format!("W\t{w}\t5\n"));
            e_tsv.push_str(&format!("W\tapi\t{w}\t5\n"));
        }
        let dt = DigitTable::parse(&d_tsv).unwrap();
        let et = crate::english_next::EnglishTable::parse(&e_tsv).unwrap();
        let fol = et.get("api").unwrap();
        let dw_d = idx.digit_words_shared(&dt.all_words());
        let dw_e = idx.digit_words_shared(&et.all_words());

        let u_dense = [Unit { chars: vec!['ㄅ', 'ㄚ'], done: false, tone: None }];
        let u_sparse = [Unit { chars: vec!['ㄆ', 'ㄚ'], done: false, tone: None }];
        let u_short = [Unit { chars: vec!['ㄇ'], done: false, tone: None }];

        // Baseline fresh sparse direct_reads count.
        let dr0 = crate::block_cache::direct_reads();
        let fresh_sparse = predict_capped(idx, &lm, 0.5, "<s>", &u_sparse, Mode::P, 20, None);
        let fresh_sparse_dr = crate::block_cache::direct_reads() - dr0;

        let fresh_dense = predict_capped(idx, &lm, 0.5, "<s>", &u_dense, Mode::P, 20, None);
        let fresh_short = predict_capped(idx, &lm, 0.5, "<s>", &u_short, Mode::P, 20, None);
        let fresh_digits = predict_digits_capped(idx, &lm, &dt, &dw_d, 0.5, "<s>", &u_sparse, 20, None);
        let fresh_eng = predict_english_capped(idx, &lm, fol, &dw_e, 0.5, "<s>", &u_sparse, Mode::P, 20, None);

        let key_gen = |v: &[(String, f64, bool, Vec<String>)]| {
            v.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2, r.3.clone())).collect::<Vec<_>>()
        };
        let key_de = |v: &[(String, f64, Vec<String>)]| {
            v.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2.clone())).collect::<Vec<_>>()
        };

        // Reused ScanScratch: dense -> sparse -> dense -> short -> digits -> english.
        let mut scratch = ScanScratch::default();
        let r_dense1 = predict_capped_with_scratch(idx, &lm, 0.5, "<s>", &u_dense, Mode::P, 20, None, &mut scratch);
        assert_eq!(scratch.merge.ent_win.chunk_ents, EntWindow::MAX_ENTS, "dense cut must use MAX_ENTS");
        assert_eq!(key_gen(&r_dense1), key_gen(&fresh_dense));

        let dr1 = crate::block_cache::direct_reads();
        let r_sparse = predict_capped_with_scratch(idx, &lm, 0.5, "<s>", &u_sparse, Mode::P, 20, None, &mut scratch);
        let reused_sparse_dr = crate::block_cache::direct_reads() - dr1;
        assert_eq!(
            scratch.merge.ent_win.chunk_ents,
            EntWindow::SPARSE_ENTS,
            "sparse cut after dense cut must reset chunk_ents to SPARSE_ENTS"
        );
        assert_eq!(
            reused_sparse_dr, fresh_sparse_dr,
            "sparse cut after dense cut must issue the exact same direct_reads as a fresh sparse cut"
        );
        assert_eq!(key_gen(&r_sparse), key_gen(&fresh_sparse));

        let r_dense2 = predict_capped_with_scratch(idx, &lm, 0.5, "<s>", &u_dense, Mode::P, 20, None, &mut scratch);
        assert_eq!(scratch.merge.ent_win.chunk_ents, EntWindow::MAX_ENTS);
        assert_eq!(key_gen(&r_dense2), key_gen(&fresh_dense));

        let r_short = predict_capped_with_scratch(idx, &lm, 0.5, "<s>", &u_short, Mode::P, 20, None, &mut scratch);
        assert_eq!(key_gen(&r_short), key_gen(&fresh_short));

        let r_digits = predict_digits_capped_with_scratch(idx, &lm, &dt, None, &dw_d, 0.5, "<s>", &u_sparse, 20, None, &mut scratch);
        assert_eq!(key_de(&r_digits), key_de(&fresh_digits));

        let r_eng = predict_english_capped_with_scratch(idx, &lm, fol, &dw_e, 0.5, "<s>", &u_sparse, Mode::P, 20, None, &mut scratch);
        assert_eq!(key_de(&r_eng), key_de(&fresh_eng));

        drop(dw_d);
        drop(dw_e);
        drop(mem);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn memory_first_shipped_probe_counts() {
        let root = data_root();
        let lm_path = root.join("data/lm/bigram.sjlm");
        if !lm_path.is_file() {
            eprintln!("SKIP: data/lm/bigram.sjlm is absent");
            return;
        }
        if !in_child("predict::tests::memory_first_shipped_probe_counts") {
            return;
        }
        let dir = temp_predscan_dir("shippedprobe");
        let lex_dir = dir.join("lex");
        std::fs::create_dir_all(&lex_dir).unwrap();
        for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), lex_dir.join(entry.file_name())).unwrap();
            }
        }
        crate::lexbin::write_atomic(
            &lex_dir.join(crate::engine::LEXICON_BIN_FILE),
            &crate::lexbin::build_image(&lex_dir).unwrap(),
        )
        .unwrap();
        crate::lexbin::write_atomic(
            &lex_dir.join(crate::engine::PREDIDX_BIN_FILE),
            &crate::predidx::build_image(&lex_dir, &lm_path).unwrap(),
        )
        .unwrap();

        let lm = Lm::load(&lm_path).unwrap();
        let mem = open_synthetic_capped(&lex_dir, &lm, None, crate::engine::AssetMode::MemoryFirst);
        let idx = mem.predict_index(&lm);
        let total = idx.core.ents.len();

        // Pick one dense (> 32 && * 64 >= total), one sparse (> 32 && * 64 < total), and one short (2..=32) shipped prefix.
        let mut dense_p: Option<Vec<char>> = None;
        let mut sparse_p: Option<Vec<char>> = None;
        let mut short_p: Option<Vec<char>> = None;
        for i in 0..idx.core.by_prefix.len() {
            let len = idx.core.by_prefix.bucket(i).len();
            let key: Vec<char> = idx.core.by_prefix.key(i).iter().map(|c| char::from_u32(c).unwrap()).collect();
            if dense_p.is_none() && len > 32 && len.saturating_mul(64) >= total {
                dense_p = Some(key);
            } else if sparse_p.is_none() && len > 32 && len.saturating_mul(64) < total {
                sparse_p = Some(key);
            } else if short_p.is_none() && (2..=32).contains(&len) {
                short_p = Some(key);
            }
            if dense_p.is_some() && sparse_p.is_some() && short_p.is_some() {
                break;
            }
        }
        let prefixes = [dense_p.unwrap(), sparse_p.unwrap(), short_p.unwrap()];
        let unit_sets: Vec<Vec<Unit>> = prefixes
            .iter()
            .map(|p| vec![Unit { chars: p.clone(), done: true, tone: None }])
            .collect();

        // Fresh independent calls.
        crate::block_cache::purge_all();
        let (fh0, fm0) = crate::block_cache::stats();
        let fdr0 = crate::block_cache::direct_reads();
        let mut fresh_pred = Vec::new();
        let mut fresh_cw = Vec::new();
        for u in &unit_sets {
            fresh_pred.push(predict_capped(idx, &lm, 0.5, "<s>", u, Mode::P, 20, None));
            fresh_cw.push(compat_words(idx, u).into_iter().map(|(w, s, id)| (w.as_str().to_string(), s.to_bits(), id)).collect::<Vec<_>>());
        }
        let (fh1, fm1) = crate::block_cache::stats();
        let fdr1 = crate::block_cache::direct_reads();
        let (fh, fm, fdr) = (fh1 - fh0, fm1 - fm0, fdr1 - fdr0);

        // Reused ScanScratch calls.
        crate::block_cache::purge_all();
        let (rh0, rm0) = crate::block_cache::stats();
        let rdr0 = crate::block_cache::direct_reads();
        let mut scratch = ScanScratch::default();
        let mut reused_pred = Vec::new();
        let mut reused_cw = Vec::new();
        for u in &unit_sets {
            reused_pred.push(predict_capped_with_scratch(idx, &lm, 0.5, "<s>", u, Mode::P, 20, None, &mut scratch));
            reused_cw.push(compat_words_with_scratch(idx, u, &mut scratch).into_iter().map(|(w, s, id)| (w.as_str().to_string(), s.to_bits(), id)).collect::<Vec<_>>());
        }
        let (rh1, rm1) = crate::block_cache::stats();
        let rdr1 = crate::block_cache::direct_reads();
        let (rh, rm, rdr) = (rh1 - rh0, rm1 - rm0, rdr1 - rdr0);

        for (fp, rp) in fresh_pred.iter().zip(&reused_pred) {
            assert_eq!(
                fp.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2, r.3.clone())).collect::<Vec<_>>(),
                rp.iter().map(|r| (r.0.clone(), r.1.to_bits(), r.2, r.3.clone())).collect::<Vec<_>>(),
            );
        }
        assert_eq!(fresh_cw, reused_cw);

        let line = format!(
            "memory_first_shipped_probe_counts: fresh=(hits={fh}, misses={fm}, direct_reads={fdr}) reused=(hits={rh}, misses={rm}, direct_reads={rdr})"
        );
        println!("{line}");
        eprintln!("{line}");

        assert!(
            rh + rm <= fh + fm,
            "reused lookups {} exceeded fresh {}",
            rh + rm,
            fh + fm
        );
        assert!(
            rdr <= fdr,
            "reused direct_reads {rdr} exceeded fresh {fdr}"
        );

        drop(mem);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
