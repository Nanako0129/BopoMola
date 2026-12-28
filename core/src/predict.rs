//! V3 core (docs/spec/prediction.md §2): successor-first prediction candidates for typed zhuyin keys.
//! Port of reference/proto/predict.py (units, compatibility, Index) and predict3.py (reference, order_s);
//! the Python code is ground truth, scores come from `Lm::word` unchanged.

use crate::digits::DigitTable;
use crate::english_next::Followers;
#[cfg(test)]
use crate::lm::PlainCtx;
use crate::lm::{pow10, CappedLexicon, Ctx, Lm, Profile, Scoring};
use crate::predidx::Image;
use crate::{KeyIds, Lexicon, WordBuf};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

mod cuts;
pub(crate) mod run;
#[cfg(test)]
pub(crate) mod scan;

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

/// Whether a reading with syllables `syls` is one the queries take for `units` in `mode`.
fn compat_in<'a>(units: &[Unit], mode: Mode, syls: &KeyIds<'_>, syl: impl Fn(u32) -> Option<&'a Syl> + Copy) -> bool {
    if mode == Mode::PT {
        compat_toned(units, syls, syl)
    } else {
        compat_prefix(units, syls, syl) || (mode == Mode::PA && compat_abbr(units, syls, syl))
    }
}

/// Where the entries a query takes are in the reading order: those `compat_in` answers yes for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Span {
    /// One run of each part: finished syllables, and a last one that may be open.
    Run,
    /// One syllable per unit, all under the first unit (`Mode::PA` with open units only, `Mode::PT`).
    Each,
    Nothing,
}

impl Span {
    fn of(units: &[Unit], mode: Mode) -> Span {
        let Some((last, init)) = units.split_last().filter(|_| !units[0].chars.is_empty()) else { return Span::Nothing };
        if mode == Mode::PT {
            Span::Each
        } else if init.iter().all(|u| u.done) {
            // In `Mode::PA` too: no abbreviation has a finished unit, and one open unit reads the same.
            Span::Run
        } else if mode == Mode::PA && !last.done && init.iter().all(|u| !u.done) {
            Span::Each
        } else {
            Span::Nothing
        }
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
    /// The entries of a table on the heap.
    pub(crate) fn built(&self) -> &[Ent] {
        let Ents::Built(v) = self else { panic!("a table made here") };
        v
    }
    #[cfg(test)]
    pub(crate) fn built_mut(&mut self) -> &mut Vec<Ent> {
        let Ents::Built(v) = self else { panic!("a table made here") };
        v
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
    /// Its bytes on the heap.
    #[cfg(test)]
    pub(crate) fn heap(&self) -> usize {
        if let U32s::Built(v) = self { v.len() * 4 } else { 0 }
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
    /// The values of a table on the heap.
    pub(crate) fn built(&self) -> &[u32] {
        let U32s::Built(v) = self else { panic!("a table made here") };
        v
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
    pub(crate) fn iter(self) -> impl Iterator<Item = u32> + 'a {
        match self {
            U32View::Native(v) => U32ViewIter::Native(v.iter()),
            U32View::Le(v) => U32ViewIter::Le(v.iter()),
            U32View::Cached { file, off, n } => U32ViewIter::Cached(U32CachedIter::new(file, off, n)),
        }
    }
}

/// An element of a `Table`: `BYTES` little-endian bytes in a file, at most 8.
pub(crate) trait Elem: Copy {
    const BYTES: usize;
    fn of_le(b: &[u8]) -> Self;
}

impl Elem for u16 {
    const BYTES: usize = 2;
    #[inline]
    fn of_le(b: &[u8]) -> u16 {
        u16::from_le_bytes([b[0], b[1]])
    }
}
impl Elem for [u16; 2] {
    const BYTES: usize = 4;
    #[inline]
    fn of_le(b: &[u8]) -> [u16; 2] {
        [u16::of_le(b), u16::of_le(&b[2..])]
    }
}
impl Elem for u32 {
    const BYTES: usize = 4;
    #[inline]
    fn of_le(b: &[u8]) -> u32 {
        crate::le32(b, 0)
    }
}
impl Elem for (u32, u32) {
    const BYTES: usize = 8;
    #[inline]
    fn of_le(b: &[u8]) -> (u32, u32) {
        (crate::le32(b, 0), crate::le32(b, 4))
    }
}
impl Elem for f64 {
    const BYTES: usize = 8;
    #[inline]
    fn of_le(b: &[u8]) -> f64 {
        f64::from_bits(crate::le64(b, 0))
    }
}

/// A table of small fixed-size elements of the layer's part, read by index (`IndexLayer`, `run::LayerOrder`): on the heap, or in a checked
/// `packs-default.sjpk`, element `i` at `off + i * stride`.
pub(crate) enum Table<T> {
    Built(Box<[T]>),
    Mapped { image: Arc<Image>, off: usize, n: usize, stride: usize },
}

impl<T: Elem> Table<T> {
    /// The section `i` of the image, whose elements are exactly `T`'s bytes.
    fn section(pack: &crate::packimg::PackImage, i: usize) -> Table<T> {
        let (off, n) = pack.tab(i);
        Table::Mapped { image: pack.image.clone(), off, n, stride: T::BYTES }
    }
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Table::Built(v) => v.len(),
            Table::Mapped { n, .. } => *n,
        }
    }
    /// Element `i`; panics past the end, like a slice.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> T {
        self.get_with_map(i, None)
    }
    #[inline]
    fn get_with_map(&self, i: usize, map: Option<&[u8]>) -> T {
        match self {
            Table::Built(v) => v[i],
            Table::Mapped { image, off, n, stride } => {
                assert!(i < *n, "a table index out of bounds");
                let at = off + i * stride;
                match map.or_else(|| image.mapped_bytes()) {
                    Some(b) => T::of_le(&b[at..at + T::BYTES]),
                    None => {
                        let mut b = [0u8; 8];
                        image.read_exact_at(at, &mut b[..T::BYTES]);
                        T::of_le(&b[..T::BYTES])
                    }
                }
            }
        }
    }
    /// The elements of a table on the heap.
    pub(crate) fn built(&self) -> &[T] {
        let Table::Built(v) = self else { panic!("a table made here") };
        v
    }
    /// Its bytes on the heap.
    #[cfg(test)]
    pub(crate) fn heap(&self) -> usize {
        if let Table::Built(v) = self { std::mem::size_of_val::<[T]>(v) } else { 0 }
    }
    pub(crate) fn startup_view(&self) -> TableView<'_, T> {
        let tmp = match self {
            Table::Built(_) => None,
            Table::Mapped { image, .. } => image.temp_map(),
        };
        TableView { src: self, tmp }
    }
    pub(crate) fn to_vec(&self) -> Vec<T> {
        let v = self.startup_view();
        (0..self.len()).map(|i| v.get(i)).collect()
    }
}

impl<T> From<Vec<T>> for Table<T> {
    fn from(v: Vec<T>) -> Self {
        Table::Built(v.into())
    }
}
impl<T> FromIterator<T> for Table<T> {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        Table::Built(it.into_iter().collect())
    }
}

/// One-shot view of a `Table` for a load-time sweep, like `U32s::startup_view`.
pub(crate) struct TableView<'a, T> {
    src: &'a Table<T>,
    tmp: Option<crate::mmap::TempMapped>,
}

impl<T: Elem> TableView<'_, T> {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.src.len()
    }
    #[inline]
    pub(crate) fn get(&self, i: usize) -> T {
        self.src.get_with_map(i, self.tmp.as_deref())
    }
}

/// The positions of the word `wix` in a `by_wix` table of `n` elements read by `get`.
#[inline]
fn places_of_wix(n: usize, wix: u32, get: impl Fn(usize) -> (u32, u32)) -> impl Iterator<Item = u32> {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if get(m).0 < wix { lo = m + 1 } else { hi = m }
    }
    (lo..n).map(get).take_while(move |x| x.0 == wix).map(|x| x.1)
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
}

/// The core's part of the index (`CappedCore` holds it): the entries of the lexicon's core, independent of the enabled packs and shared by every
/// index over the same capped core. Lexicon entries sorted by (-lp, word length, reading, word)
/// (predict.py `Index`), and found by what is typed through the same entries in reading order (`order`). Entries with a syllable that has no zhuyin character are left out. Words and readings are read from the shared
/// lexicon (`base`, the core's view), not copied.
///
/// The large tables (`ents`, `rd_to_lex`, `order`) are built here (`new`) or read in place from a mapped `predidx-core.sjpi`
/// (`predidx::load`, docs/spec/prediction-index-binary.md); the rest is built at load time either way.
pub struct IndexCore {
    base: Arc<Lexicon>,
    ents: Ents,
    /// Indexed by the lexicon's syllable id; `None` for a syllable with no zhuyin character (the four bare tones).
    syls: Vec<Option<Syl>>,
    /// Reading number `rd` (text order, readings with a `None` syllable left out) -> the lexicon's reading index.
    rd_to_lex: U32s,
    toneless: HashSet<Vec<char>>,
    /// `digit_words` of this part alone, per word set (`Index::digit_words_shared`'s key).
    words: std::sync::Mutex<Vec<((usize, u64, u64), Arc<CompactDigitWords>)>>,
    /// The tables in reading order: what a query takes is a run of them (`run`).
    order: crate::predidx::order::Tables,
    /// By model id, the positions of the word's entries in index order: offsets, then the positions.
    #[cfg(test)]
    by_wid: std::sync::OnceLock<(Vec<u32>, Vec<u32>)>,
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
        let ents_tbl = Ents::Built(ents);
        let rd_tbl = U32s::Built(rd_to_lex);
        let order = crate::predidx::order::Tables::built(&crate::predidx::order::Src { ents: ents_tbl.view(), rd_to_lex: rd_tbl.all(), syls: &t.syls, base: &lv, lm, sv: &sv })?;
        drop(lv);
        drop(sv);
        Ok(IndexCore::assemble(base, ents_tbl, t.syls, rd_tbl, order))
    }

    /// An `IndexCore` of tables already made, without reading any bytes of `ents` or `rd_to_lex`
    /// (used by `predidx::open` after `TempMapped` is unmapped into `BlockFile` so `BlockCache` is not populated during load).
    pub(crate) fn assemble(base: Arc<Lexicon>, ents: Ents, syls: Vec<Option<Syl>>, rd_to_lex: U32s, order: crate::predidx::order::Tables) -> IndexCore {
        let toneless: HashSet<Vec<char>> = syls.iter().flatten().map(|s| s.chars.clone()).collect();
        IndexCore { base, ents, syls, rd_to_lex, toneless, words: Default::default(), order,
            #[cfg(test)]
            by_wid: Default::default(),
        }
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

    /// The prefixes in order, each with its sums and its class sums as their definition has them: over the first entry of every word under the prefix,
    /// in index order.
    #[cfg(test)]
    pub(crate) fn sums_by_bucket(&self, lm: &Lm) -> Vec<(Vec<char>, PrefixTabHead, Vec<(u16, f64)>)> {
        let mut buckets: std::collections::BTreeMap<Vec<char>, Vec<Ent>> = Default::default();
        for e in self.ents.iter() {
            let chars = &self.syl_ids(&e).first().and_then(|s| self.syls[s as usize].as_ref()).expect("a listed reading has only zhuyin syllables").chars;
            (1..=chars.len()).for_each(|j| buckets.entry(chars[..j].to_vec()).or_default().push(e));
        }
        let of = |(key, bucket): (Vec<char>, Vec<Ent>)| {
            let (mut head, mut classes, mut seen) = (PrefixTabHead::default(), vec![0.0; lm.class_slots()], HashSet::new());
            for e in bucket.iter().filter(|e| seen.insert(e.wix)) {
                let wid = (e.wid != u32::MAX).then_some(e.wid);
                head.put(true, lm.unigram_back_both(wid, e.lp), lm.class_emit(wid), &mut |cw, v| classes[cw] += v);
            }
            (key, head, classes.into_iter().enumerate().filter(|x| x.1 != 0.0).map(|(cw, x)| (cw as u16, x)).collect())
        };
        buckets.into_iter().map(of).collect()
    }

    /// `by_wid` of one word.
    #[cfg(test)]
    fn positions_of_wid(&self, wid: u32) -> &[u32] {
        let (off, pos) = self.by_wid.get_or_init(|| {
            let mut of: Vec<(u32, u32)> = self.ents.iter().enumerate().filter(|(_, e)| e.wid != u32::MAX).map(|(i, e)| (e.wid, i as u32)).collect();
            of.sort_unstable();
            let n = of.last().map_or(0, |x| x.0 + 1);
            ((0..=n).map(|w| of.partition_point(|x| x.0 < w) as u32).collect(), of.into_iter().map(|x| x.1).collect())
        });
        match off.get(wid as usize..wid as usize + 2) {
            Some(r) => &pos[r[0] as usize..r[1] as usize],
            None => &[],
        }
    }

    /// The tables in reading order, for `predidx::encode`.
    pub(crate) fn order(&self) -> &crate::predidx::order::Tables {
        &self.order
    }

    /// The entries and the readings' numbers, for `predidx::encode`.
    pub(crate) fn tables(&self) -> (&Ents, &U32s) {
        (&self.ents, &self.rd_to_lex)
    }

    #[cfg(test)]
    fn word(&self, e: &Ent) -> WordBuf<'_> {
        self.base.word_by_wix(e.wix)
    }

    /// The heap bytes of each field (the step-0 sum of the predidx contract; `core_size` prints it), each with `map` when it is read from a
    /// mapped file instead. A `HashMap`'s share is hashbrown's layout: buckets = the next power of two of capacity·8/7, one control byte each
    /// plus the group's 16.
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
        let rd = u32s(&self.rd_to_lex);
        let syls = self.syls.capacity() * std::mem::size_of::<Option<Syl>>() + self.syls.iter().flatten().map(|s| s.chars.capacity() * 4).sum::<usize>();
        let toneless = buckets(self.toneless.capacity()) * (std::mem::size_of::<Vec<char>>() + 1) + 16 + self.toneless.iter().map(|k| k.capacity() * 4).sum::<usize>();
        let cache = self.words.lock().unwrap();
        let words = cache.iter().map(|(_, m)| m.heap_bytes()).sum::<usize>();
        vec![("ents", ents.0, ents.1), ("rd_to_lex", rd.0, rd.1), ("syls", syls, "heap"), ("toneless", toneless, "heap"), ("order", self.order.res.field_bytes().iter().map(|x| x.1).sum(), "heap"), ("words", words, "heap")]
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
        eq("syls", &self.syls, &o.syls)?;
        eq("toneless", &self.toneless, &o.toneless)?;
        let (a, b) = (self.order.sections(), o.order.sections());
        eq("order.at", a.at, b.at)?;
        eq("order.bytes", a.bytes, b.bytes)?;
        eq("order.res", &self.order.res, &o.order.res)
    }

    /// Step 0: (entries, readings listed, prefixes).
    #[cfg(test)]
    pub(crate) fn field_counts(&self) -> (usize, usize, usize) {
        (self.ents.len(), self.rd_to_lex.len(), self.order.res.prefixes.len())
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
    ents: Ents,
    /// The syllables only the layer has, from the lexicon's id `core.syls.len()` on.
    syls: Vec<Option<Syl>>,
    /// Layer reading number (text order among the layer's readings) -> the lexicon's reading index.
    rd_to_lex: U32s,
    /// Per layer reading number: how many core reading numbers sort before it (its place among the core's readings).
    ins: U32s,
    /// One bit per core reading number: the layer replaces that reading, so the core's entries of it are skipped.
    dead: Vec<u64>,
    /// The same per core entry (its position in the core part's `ents`): what a query tests of the core's entries.
    dead_ents: Vec<u64>,
    toneless: HashSet<Vec<char>>,
    /// `(wix, position)` of every entry, sorted.
    by_wix: Table<(u32, u32)>,
}

/// The layer's tables as a load-time sweep reads them (`IndexStartupView`, `run::WordUnits`).
struct LayerSweep<'a> {
    ents: EntsStartupView<'a>,
    rd_to_lex: U32StartupView<'a>,
    ins: U32StartupView<'a>,
    by_wix: TableView<'a, (u32, u32)>,
}

impl LayerSweep<'_> {
    /// `IndexLayer::of_wix`.
    fn of_wix(&self, wix: u32) -> impl Iterator<Item = u32> + '_ {
        places_of_wix(self.by_wix.len(), wix, |i| self.by_wix.get(i))
    }
    /// `IndexLayer::rk`.
    fn rk(&self, rd: u32) -> u64 {
        layer_rk(self.ins.get(rd as usize), rd)
    }
}

/// `Index::rk` of a core reading.
#[inline]
fn core_rk(rd: u32) -> u64 {
    (rd as u64) << 32 | u32::MAX as u64
}

/// `Index::rk` of the layer's reading `rd`, which has `ins` readings of the core before it.
#[inline]
fn layer_rk(ins: u32, rd: u32) -> u64 {
    (ins as u64) << 32 | rd as u64
}

/// The index order of two entries of the layer: score, word length, reading, then the word's bytes (the `wix` of the layer's words is not in byte
/// order against the core's).
fn layer_ent_order(lv: &crate::LexStartupView<'_>, a: &Ent, b: &Ent) -> Ordering {
    b.lp.partial_cmp(&a.lp).unwrap_or(Ordering::Equal).then(a.wlen.cmp(&b.wlen)).then(a.rd.cmp(&b.rd)).then_with(|| lv.word_by_wix(a.wix).cmp(&lv.word_by_wix(b.wix)))
}

impl IndexLayer {
    /// `Index::rk` of a reading of the layer.
    #[inline]
    fn rk(&self, rd: u32) -> u64 {
        layer_rk(self.ins.get(rd as usize), rd)
    }

    fn sweep(&self) -> LayerSweep<'_> {
        LayerSweep { ents: self.ents.startup_view(), rd_to_lex: self.rd_to_lex.startup_view(), ins: self.ins.startup_view(), by_wix: self.by_wix.startup_view() }
    }

    fn new(core: &IndexCore, capped: &CappedLexicon, lm: &Lm) -> IndexLayer {
        let lex = &**capped.base();
        let lv = lex.startup_view();
        let (syls, rank) = IndexLayer::syllables(core, lex);
        let syl = |s: u32| syl_in(&core.syls, &syls, s);
        let by_text = |a: &KeyIds<'_>, b: &KeyIds<'_>| a.iter().map(|s| rank[s as usize]).cmp(b.iter().map(|s| rank[s as usize]));
        let mut kept: Vec<usize> = lex.layer_readings().filter(|&r| lv.key_of(r).iter().all(|s| syl(s).is_some())).collect();
        kept.sort_by(|&a, &b| by_text(&lv.key_of(a), &lv.key_of(b)));
        #[cfg(test)]
        {
            let names = lex.syl_names();
            let text = |r: usize| lv.key_of(r).iter().map(|s| names[s as usize].as_str()).collect::<Vec<_>>();
            assert!(kept.windows(2).all(|w| text(w[0]) <= text(w[1])), "the layer's readings by the names of their syllables");
        }
        let n_core = core.rd_to_lex.len();
        // Temporarily map `core.rd_to_lex` if file-backed so `gallop` never touches `BlockCache`.
        let rd_view = core.rd_to_lex.startup_view();
        let core_key = |i: usize| lv.reading_syl_ids(rd_view.get(i) as usize);
        let (mut rd_to_lex, mut ents, mut ins, mut dead) = (Vec::new(), Vec::new(), Vec::new(), vec![0u64; n_core.div_ceil(64)]);
        let sv = lm.startup_view();
        let mut lo = 0;
        for (rd, &r) in kept.iter().enumerate() {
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
                ents.push(Ent { lp: e.score, wid: sv.word_id(&word).unwrap_or(u32::MAX), wix: lv.find_wix(&word).expect("an entry's word"), rd: rd as u32, wlen: word.chars().count() as u32 });
            }
        }
        drop(rd_view);
        drop(sv);
        ents.sort_by(|a, b| layer_ent_order(&lv, a, b));
        ents.shrink_to_fit();
        rd_to_lex.shrink_to_fit();
        ins.shrink_to_fit();
        let (dead_ents, toneless) = IndexLayer::derived(core, &dead, &syls);
        let mut by_wix: Vec<(u32, u32)> = ents.iter().enumerate().map(|(i, e)| (e.wix, i as u32)).collect();
        by_wix.sort_unstable();
        IndexLayer { ents: Ents::Built(ents), syls, rd_to_lex: U32s::Built(rd_to_lex), ins: U32s::Built(ins), dead, dead_ents, toneless, by_wix: by_wix.into() }
    }

    /// The syllables only the layer has, and the place of every syllable of the lexicon among their names by text: no two have one name, so readings
    /// compare by these places as they do by the text.
    fn syllables(core: &IndexCore, lex: &Lexicon) -> (Vec<Option<Syl>>, Vec<u32>) {
        let names = lex.syl_names();
        let syls = names[core.syls.len()..].iter().map(|s| parse_syl(s)).collect();
        let mut by_name: Vec<u32> = (0..names.len() as u32).collect();
        by_name.sort_unstable_by_key(|&i| names[i as usize].as_str());
        let mut rank = vec![0u32; names.len()];
        by_name.iter().enumerate().for_each(|(k, &i)| rank[i as usize] = k as u32);
        (syls, rank)
    }

    /// `dead_ents` and `toneless`.
    fn derived(core: &IndexCore, dead: &[u64], syls: &[Option<Syl>]) -> (Vec<u64>, HashSet<Vec<char>>) {
        let mut dead_ents = vec![0u64; core.ents.len().div_ceil(64)];
        for (i, e) in core.ents.iter().enumerate() {
            dead_ents[i / 64] |= (dead[e.rd as usize / 64] >> (e.rd % 64) & 1) << (i % 64);
        }
        let mut toneless: HashSet<Vec<char>> = syls.iter().flatten().map(|s| s.chars.clone()).collect();
        toneless.shrink_to_fit();
        (dead_ents, toneless)
    }

    /// The part `new` makes, its large tables read from `packs-default.sjpk`: every rule of docs/spec/pack-layer-binary.md §4 on its four sections,
    /// against the lexicon `lex` (its layer checked before) and the model. O(entries + readings) with a search of the model per word.
    fn from_image(core: &IndexCore, lex: &Lexicon, lm: &Lm, pack: &crate::packimg::PackImage, s: &crate::packimg::Sections<'_>) -> Result<IndexLayer, crate::packimg::PackImgError> {
        use crate::packimg::{self as f, PackImgError as E};
        let (lv, sv) = (lex.startup_view(), lm.startup_view());
        let (syls, rank) = IndexLayer::syllables(core, lex);
        let by_text = |a: &KeyIds<'_>, b: &KeyIds<'_>| a.iter().map(|s| rank[s as usize]).cmp(b.iter().map(|s| rank[s as usize]));
        let listed = |r: usize| lv.key_of(r).iter().all(|s| syl_in(&core.syls, &syls, s).is_some());
        // The readings: the layer's that can be listed, by their text, each with its place among the core's.
        let (n_core, rd_view) = (core.rd_to_lex.len(), core.rd_to_lex.startup_view());
        let core_key = |i: usize| lv.reading_syl_ids(rd_view.get(i) as usize);
        let readings: Vec<usize> = s.u32s(f::IDX_RD_TO_LEX).map(|r| r as usize).collect();
        if s.len(f::IDX_INS) != readings.len() || readings.len() != lex.layer_readings().filter(|&r| listed(r)).count() {
            return Err(E::IndexReadings);
        }
        let mut dead = vec![0u64; n_core.div_ceil(64)];
        for (k, (&r, at)) in readings.iter().zip(s.u32s(f::IDX_INS)).enumerate() {
            let at = at as usize;
            if r >= lex.n_readings() || !lex.in_layer(r) || !listed(r) || at > n_core {
                return Err(E::IndexReadings);
            }
            let key = lv.key_of(r);
            if k > 0 && by_text(&lv.key_of(readings[k - 1]), &key) != Ordering::Less || at > 0 && by_text(&core_key(at - 1), &key) != Ordering::Less {
                return Err(E::IndexReadings);
            }
            match (at < n_core).then(|| by_text(&core_key(at), &key)) {
                Some(Ordering::Less) => return Err(E::IndexReadings),
                Some(Ordering::Equal) => dead[at / 64] |= 1 << (at % 64),
                _ => {}
            }
        }
        drop(rd_view);
        // The entries: their fields in range, the order of the index, the model's number of each word.
        let ents = EntsView::Le(s.bytes(f::IDX_ENTS).as_chunks::<ENT_BYTES>().0);
        let n_words = lex.core_word_count() + lex.layer_words();
        if ents.iter().any(|e| e.wix as usize >= n_words || e.rd as usize >= readings.len() || !e.lp.is_finite()) {
            return Err(E::IndexEnts);
        }
        let mut words: Vec<(u32, u32, u32)> = ents.iter().map(|e| (e.wix, 0, 0)).collect();
        words.sort_unstable();
        words.dedup();
        for x in &mut words {
            let w = lv.word_by_wix(x.0);
            (x.1, x.2) = (sv.word_id(&w).unwrap_or(u32::MAX), w.chars().count() as u32);
        }
        let mut ends = vec![0u32; readings.len() + 1];
        let mut prev = None::<Ent>;
        for e in ents.iter() {
            let x = words[words.binary_search_by_key(&e.wix, |x| x.0).expect("a word of the entries")];
            if (e.wid, e.wlen) != (x.1, x.2) || prev.is_some_and(|p| layer_ent_order(&lv, &p, &e) == Ordering::Greater) {
                return Err(E::IndexEnts);
            }
            ends[e.rd as usize + 1] += 1;
            prev = Some(e);
        }
        drop(words);
        // Per reading the words of the lexicon under it, each as often.
        (1..ends.len()).for_each(|i| ends[i] += ends[i - 1]);
        let (starts, mut at, mut of_rd) = (ends.clone(), ends, vec![0u32; ents.len()]);
        for e in ents.iter() {
            of_rd[at[e.rd as usize] as usize] = e.wix;
            at[e.rd as usize] += 1;
        }
        let (mut got, mut want) = (Vec::<WordBuf<'_>>::new(), Vec::<WordBuf<'_>>::new());
        for (k, &r) in readings.iter().enumerate() {
            (got.clear(), want.clear());
            got.extend(of_rd[starts[k] as usize..starts[k + 1] as usize].iter().map(|&w| lv.word_by_wix(w)));
            want.extend(lv.range(r).map(|p| lv.word(p)));
            if got != want {
                (got.sort_unstable(), want.sort_unstable());
                if got != want {
                    return Err(E::IndexEnts);
                }
            }
        }
        // Pairs that ascend strictly and each say the word of their entry are the entries' own, each once.
        let by_wix = s.bytes(f::IDX_BY_WIX).as_chunks::<8>().0;
        let pair = |i: usize| <(u32, u32)>::of_le(&by_wix[i]);
        if by_wix.len() != ents.len() || (0..by_wix.len()).any(|i| pair(i).1 as usize >= ents.len() || ents.get(pair(i).1 as usize).wix != pair(i).0 || i > 0 && pair(i - 1) >= pair(i)) {
            return Err(E::IndexByWix);
        }
        let (dead_ents, toneless) = IndexLayer::derived(core, &dead, &syls);
        let u32s = |i: usize| {
            let (off, n) = pack.tab(i);
            U32s::Mapped { image: pack.image.clone(), off, n }
        };
        let (off, n) = pack.tab(f::IDX_ENTS);
        Ok(IndexLayer { ents: Ents::Mapped { image: pack.image.clone(), off, n }, syls, rd_to_lex: u32s(f::IDX_RD_TO_LEX), ins: u32s(f::IDX_INS), dead, dead_ents, toneless, by_wix: Table::section(pack, f::IDX_BY_WIX) })
    }

    /// The layer's entries of a word, by position.
    fn of_wix(&self, wix: u32) -> impl Iterator<Item = u32> + '_ {
        places_of_wix(self.by_wix.len(), wix, |i| self.by_wix.get(i))
    }

    /// Whether `o` is this part field by field (scores bit for bit): the first field that differs.
    fn same_as(&self, o: &IndexLayer) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(format!("layer {name}")) }
        }
        let ents = |l: &IndexLayer| l.ents.iter().map(|e| (e.lp.to_bits(), e.wid, e.wix, e.rd, e.wlen)).collect::<Vec<_>>();
        eq("ents", ents(self), ents(o))?;
        eq("syls", &self.syls, &o.syls)?;
        let all = |t: &U32s| t.all().iter().collect::<Vec<u32>>();
        eq("rd_to_lex", all(&self.rd_to_lex), all(&o.rd_to_lex))?;
        eq("ins", all(&self.ins), all(&o.ins))?;
        eq("dead", &self.dead, &o.dead)?;
        eq("dead_ents", &self.dead_ents, &o.dead_ents)?;
        eq("toneless", &self.toneless, &o.toneless)?;
        eq("by_wix", self.by_wix.to_vec(), o.by_wix.to_vec())
    }
}

/// The prediction index of a capped lexicon: the shared core part, the layer's part, and the lexicon (the layered one) whose words and readings
/// both parts read.
pub struct Index {
    core: Arc<IndexCore>,
    layer: Option<IndexLayer>,
    lex: Arc<Lexicon>,
    /// The readings the zhuyin prediction list leaves out (`lm::PredExcl`, the capped core's); every query skips them.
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
#[cfg(test)]
fn better(core: Option<Hit>, layer: Option<Hit>) -> Option<Hit> {
    match (core, layer) {
        (Some(c), Some(l)) => Some(if l.0.lp > c.0.lp { l } else { c }),
        (c, l) => c.or(l),
    }
}

/// What a one-shot sweep at load reads an entry's word and reading through (`Index::startup_view`): the lexicon and the core's `rd_to_lex`. Each is
/// mapped until the view drops when its file is read through the block cache (docs/spec/decoder.md §3.5), so the sweep fills no slot of it; a table
/// already in memory is borrowed, and a file that cannot be mapped is read through the cache. The function that opens it drops it before it returns.
pub(crate) struct IndexStartupView<'a> {
    lex: crate::LexStartupView<'a>,
    rd_to_lex: U32StartupView<'a>,
    layer: Option<LayerSweep<'a>>,
}

/// The buffers of one `PredJob`'s queries, kept from one to the next, and what its abbreviations take (`plan`).
#[derive(Default)]
pub(crate) struct ScanScratch {
    run: run::RunScratch,
    cuts: Vec<cuts::Cut>,
}

impl ScanScratch {
    /// Looks up the entries of all the abbreviations among a job's queries at once, those with the same first unit in one pass over its entries: a key
    /// may be read in 64 ways (`abbr_cuts`). A query left out here looks for itself.
    pub(crate) fn plan<'q>(&mut self, idx: &Index, queries: impl Iterator<Item = (&'q [Unit], Mode)>) {
        self.cuts = idx.cuts(queries.filter(|q| Span::of(q.0, q.1) == Span::Each).collect());
    }
}

impl Index {
    /// Whether both parts of `o` are this index's (`IndexCore::same_as`, `IndexLayer::same_as`): the first field that differs.
    #[cfg(test)]
    pub(crate) fn same_parts(&self, o: &Index) -> Result<(), String> {
        self.core.same_as(&o.core)?;
        self.same_layer(o)
    }

    /// Whether the packs' part and what it changes are the same in `o` (scores and sums bit for bit): the first field that differs.
    pub(crate) fn same_layer(&self, o: &Index) -> Result<(), String> {
        match (&self.layer, &o.layer) {
            (None, None) => {}
            (Some(a), Some(b)) => a.same_as(b)?,
            _ => return Err("layer".into()),
        }
        if self.excl != o.excl {
            return Err("excl".into());
        }
        self.order.same_as(&o.order)
    }

    /// The sections of `packs-default.sjpk` that hold the packs' part (`packimg::encode`).
    pub(crate) fn write_pack_image(&self, out: &mut crate::packimg::Out) {
        use crate::packimg as f;
        let l = self.layer.as_ref().expect("an index with a layer");
        l.ents.iter().for_each(|e| out.0[f::IDX_ENTS].extend_from_slice(&e.to_le()));
        out.u32s(f::IDX_RD_TO_LEX, l.rd_to_lex.all().iter());
        out.u32s(f::IDX_INS, l.ins.all().iter());
        out.u32s(f::IDX_BY_WIX, l.by_wix.to_vec().into_iter().flat_map(|x| [x.0, x.1]));
        self.order.write_pack_image(out);
    }

    /// `over` with the packs' part read from `packs-default.sjpk`, whose sections `s` are checked here (docs/spec/pack-layer-binary.md §4).
    pub(crate) fn from_pack_image(core: Arc<IndexCore>, lex: Arc<Lexicon>, excl: Arc<crate::lm::PredExcl>, lm: &Lm, pack: &crate::packimg::PackImage, s: &crate::packimg::Sections<'_>) -> Result<Index, crate::packimg::PackImgError> {
        let layer = IndexLayer::from_image(&core, &lex, lm, pack, s)?;
        let order = run::LayerOrder::from_image(&core, &layer, &lex, &excl, lm, pack, s)?;
        Ok(Index { core, layer: Some(layer), lex, excl, order, starts: Default::default() })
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

    /// The lexicon's reading of the entry.
    #[inline]
    fn lex_reading(&self, h: Hit) -> usize {
        let of = match (&self.layer, h.1) {
            (Some(l), true) => &l.rd_to_lex,
            _ => &self.core.rd_to_lex,
        };
        of.get(h.0.rd as usize) as usize
    }

    /// The syllable ids of the entry's reading.
    #[inline]
    fn hsyl_ids(&self, h: Hit) -> KeyIds<'_> {
        self.lex.reading_syl_ids(self.lex_reading(h))
    }

    /// `hsyl_ids` for a sweep at load, read through its views.
    #[inline]
    fn hsyl_ids_view<'v>(&self, v: &'v IndexStartupView<'_>, h: Hit) -> KeyIds<'v> {
        let of = match (&v.layer, h.1) {
            (Some(l), true) => &l.rd_to_lex,
            _ => &v.rd_to_lex,
        };
        v.lex.reading_syl_ids(of.get(h.0.rd as usize) as usize)
    }

    /// The load-time views of the words and readings this index reads from files (`IndexStartupView`).
    pub(crate) fn startup_view(&self) -> IndexStartupView<'_> {
        IndexStartupView { lex: self.lex.startup_view(), rd_to_lex: self.core.rd_to_lex.startup_view(), layer: self.layer.as_ref().map(IndexLayer::sweep) }
    }

    /// The same of the core's entries, for a sweep that looks them up by position; a walk over all of them reads past the cache as it is.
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
    pub(crate) fn hwid(&self, h: Hit) -> Option<u32> {
        (h.0.wid != u32::MAX).then_some(h.0.wid)
    }

    pub(crate) fn reading_names(&self, h: Hit) -> Vec<String> {
        self.names_of(self.hsyl_ids(h))
    }

    fn names_of(&self, ids: KeyIds<'_>) -> Vec<String> {
        ids.iter().map(|s| self.lex.syl_names()[s as usize].clone()).collect()
    }

    /// The live entries of the word with model id `wid`: the core's, then the layer's, each in index order.
    #[cfg(test)]
    fn live_of_wid(&self, wid: u32) -> [Vec<Hit>; 2] {
        let live = |&&p: &&u32| self.layer.as_ref().is_none_or(|l| l.dead_ents[p as usize / 64] >> (p % 64) & 1 == 0);
        let core = self.core.positions_of_wid(wid).iter().filter(live).map(|&p| Hit(self.core.ents.get(p as usize), false)).collect();
        let word = self.core.positions_of_wid(wid).first().map(|&p| self.core.ents.get(p as usize).wix);
        // A word only the layer has is not looked for by its number: there are few of them.
        let of = |l: &IndexLayer| match word {
            Some(wix) => l.of_wix(wix).map(|p| Hit(l.ents.get(p as usize), true)).collect(),
            None => l.ents.iter().filter(|e| e.wid == wid).map(|e| Hit(e, true)).collect(),
        };
        [core, self.layer.as_ref().map_or(Vec::new(), of)]
    }

    /// The best live entry of the word `wid` with a length in `len` whose first syllable's body (`syl_body`) is one of `bodies` (sorted; `None`: any).
    #[cfg(test)]
    fn best_wid_entry_matching(&self, wid: u32, len: &std::ops::RangeInclusive<usize>, syl_body: impl Fn(usize) -> Option<u32>, bodies: Option<&[u32]>) -> Option<Hit> {
        let matches = |h: &&Hit| len.contains(&(h.0.wlen as usize)) && bodies.is_none_or(|b| self.hsyl_ids(**h).first().and_then(|s| syl_body(s as usize)).is_some_and(|x| b.binary_search(&x).is_ok()));
        let [core, layer] = self.live_of_wid(wid).map(|v| v.iter().find(matches).copied());
        better(core, layer)
    }

    /// The scan `run::Index::seen_under` replaces: `f(model id, count, entry)`, by ascending id, for every successor of the context with a count that has live
    /// entries of `len` characters whose first syllable's body (`syl_body`) is one of `bodies` (sorted): `entry` is the best of them.
    #[cfg(test)]
    fn seen_under_scan(&self, ctx: &PlainCtx<'_>, bodies: &[u32], len: std::ops::RangeInclusive<usize>, syl_body: impl Fn(usize) -> Option<u32>, mut f: impl FnMut(u32, u32, Hit)) {
        for (wid, k) in ctx.seen().filter(|e| e.0 >= 2) {
            if let Some(h) = self.best_wid_entry_matching(wid, &len, &syl_body, Some(bodies)) {
                f(wid, k, h);
            }
        }
    }

    /// The best live entry of `len` characters of the word with model id `wid`.
    #[cfg(test)]
    pub(crate) fn best_of_wid(&self, wid: u32, len: std::ops::RangeInclusive<usize>) -> Option<Hit> {
        self.best_wid_entry_matching(wid, &len, |_| None, None)
    }

    /// Whether `word` has two or more distinct live readings in the index (0 B extra memory).
    pub(crate) fn word_has_multiple_readings(&self, word: &str) -> bool {
        let Some(wix) = self.lex.find_wix(word) else {
            return false;
        };
        let core = self.core_of_wix(wix).map(|pos| self.core.rd_to_lex.get(self.core.ents.get(pos as usize).rd as usize));
        let layer = self.layer.iter().flat_map(|l| l.of_wix(wix).map(|i| l.rd_to_lex.get(l.ents.get(i as usize).rd as usize)));
        let mut rds = core.chain(layer);
        let first = rds.next();
        rds.any(|r| Some(r) != first)
    }

    /// Entries of the core and of the layer, each part's in index order, as one list in that order.
    fn in_order<'a>(&'a self, core: impl Iterator<Item = Ent> + 'a, layer: impl Iterator<Item = Ent> + 'a) -> impl Iterator<Item = Hit> + 'a {
        let (mut core, mut layer) = (core.peekable(), layer.peekable());
        // As inside a part; two entries of different parts never share a reading, so the reading decides before the word.
        let before = move |x: &Ent, y: &Ent| {
            let l = self.layer.as_ref().expect("it has the entry");
            y.lp.partial_cmp(&x.lp).unwrap_or(Ordering::Equal).then(x.wlen.cmp(&y.wlen)).then_with(|| core_rk(x.rd).cmp(&l.rk(y.rd))) == Ordering::Less
        };
        std::iter::from_fn(move || {
            let of_core = match (core.peek(), layer.peek()) {
                (Some(x), Some(y)) => before(x, y),
                (x, _) => x.is_some(),
            };
            if of_core { core.next().map(|e| Hit(e, false)) } else { layer.next().map(|e| Hit(e, true)) }
        })
    }

    /// Every entry, in index order.
    fn all(&self) -> impl Iterator<Item = Hit> + '_ {
        let live = |i: usize| self.layer.as_ref().is_none_or(|l| l.dead_ents[i / 64] >> (i % 64) & 1 == 0);
        self.in_order(self.core.ents.iter().enumerate().filter(move |x| live(x.0)).map(|x| x.1), self.layer.iter().flat_map(|l| l.ents.iter()))
    }
}

// ---------- the sums of `lp_z` (contract slowkey-1) ----------
//
// For a tail that is one unit, the words `compat_words` returns are the distinct words of the entries the unit takes, each with the score of its first
// (highest-scored) entry among them. `lp_z` is a sum over those words; `Scorer::lp_z` reads it as the words the context has seen (found one by one from
// the model's row of the context, or the count table's rows) plus a total over the whole set (`Index::unit_sums`): these are the pieces of that total
// that do not depend on the context, the core's in the index file (`sum_head`, `sum_off`, `sum_cls`), what the packs change in `run::Change`.

/// The sums over the words of one unit, for the two profiles `[chat or none, formal]` (the Kneser-Ney beta `Lm::unigram_back` blends with differs). Σ emit
/// per class is stored beside it.
#[derive(Default, Clone, Copy)]
pub(crate) struct PrefixTabHead {
    /// Compatible words (a difference in `run::Change`).
    n: i64,
    /// Σ pb of all the words, added in index order.
    all: [f64; 2],
    /// The same over the words with no class / with a class, each in index order.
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

/// Per prefix number, the sum over the sentence start's seen successors compatible with the prefix that `digits::Scorer::lp_z_run` otherwise adds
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

    /// The index of `capped` as if its packs took over the readings `gone` and brought no word of them back. No pack does that: the layer copies the
    /// words of a reading it changes.
    #[cfg(test)]
    pub(crate) fn without_readings(capped: &CappedLexicon, lm: &Lm, gone: &[&str]) -> Index {
        let mut idx = Index::over(Arc::new(capped.index_core(lm)), capped, lm);
        let taken = |idx: &Index, h: Hit| gone.contains(&idx.reading_names(h).join("-").as_str());
        let dead: Vec<usize> = (0..idx.core.ents.len()).filter(|&i| taken(&idx, Hit(idx.core.ents.get(i), false))).collect();
        let l = idx.layer.as_mut().expect("packs");
        dead.iter().for_each(|i| l.dead_ents[i / 64] |= 1 << (i % 64));
        idx.remake_order(lm);
        idx
    }

    /// Whether `start_totals` has been asked for (tests).
    #[cfg(test)]
    pub(crate) fn has_start_totals(&self) -> bool {
        self.starts.get().is_some()
    }

    /// The sentence start's seen totals, bit for bit what the walk gives: one walk over the row in ascending model id adds every word to each of its
    /// prefixes once, with the score `seen_lp` has for the pair; the same walk keeps the best words of the prediction list per prefix. The sweep reads
    /// the model, the entries and the lexicon through load-time views, not through the block cache the keys use.
    fn build_start_totals(&self, lm: &Lm) -> StartTotals {
        let cx = lm.context_of("<s>");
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

    /// Every prefix of the first syllable of an entry (tests).
    #[cfg(test)]
    pub(crate) fn prefixes(&self) -> Vec<Vec<char>> {
        let first = |h: Hit| self.hsyl_ids(h).first().and_then(|s| self.syl(s)).expect("a listed reading has only zhuyin syllables").chars.clone();
        let syls: HashSet<Vec<char>> = self.core.ents.iter().map(|e| Hit(e, false)).chain(self.layer.iter().flat_map(|l| l.ents.iter().map(|e| Hit(e, true)))).map(first).collect();
        let mut v: Vec<Vec<char>> = syls.iter().flat_map(|s| (1..=s.len()).map(|j| s[..j].to_vec())).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The core's first entry, read from where the entries are (tests).
    #[cfg(test)]
    pub(crate) fn test_first_entry(&self) -> f64 {
        self.core.ents.get(0).lp
    }

    #[cfg(test)]
    pub(crate) fn test_core_cached(&self) -> bool {
        matches!(self.core.rd_to_lex.all(), U32View::Cached { .. })
    }

    /// The score `compat_words` gives the word with model id `wid` for the unit `p`: the best of its live entries whose first syllable starts with `p`.
    #[cfg(test)]
    pub(crate) fn seen_lp(&self, wid: u32, p: &[char]) -> Option<f64> {
        let starts = |h: &&Hit| self.hsyl_ids(**h).first().and_then(|s| self.syl(s)).is_some_and(|y| y.chars.starts_with(p));
        let [core, layer] = self.live_of_wid(wid).map(|v| v.iter().find(starts).map(|h| h.0.lp));
        core.into_iter().chain(layer).reduce(f64::max)
    }

    /// The bytes on the heap of what the queries read (contract pred-index-2 §8): the core's part, the layer's (a table in `packs-default.sjpk` is none).
    #[cfg(test)]
    pub(crate) fn order_bytes(&self) -> [Vec<(&'static str, usize)>; 2] {
        let by_wix = self.layer.as_ref().map_or(0, |l| l.by_wix.heap());
        [self.core.order.res.field_bytes(), self.order.field_bytes().into_iter().chain([("layer entries by word", by_wix)]).collect()]
    }

    /// Every syllable as a finished unit.
    #[cfg(test)]
    pub(crate) fn syllable_units(&self) -> Vec<Unit> {
        self.core.syls.iter().chain(self.layer.iter().flat_map(|l| &l.syls)).flatten().map(|y| Unit { chars: y.chars.clone(), done: true, tone: y.tone }).collect()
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
/// compatible score. That score (`lp_max`) is the first compatible entry of the word in index order.
pub fn predict(idx: &Index, lm: &Lm, cfg: impl Into<Scoring>, v: &str, units: &[Unit], mode: Mode, limit: usize) -> Vec<(String, f64, bool, Vec<String>)> {
    predict_capped(idx, lm, cfg, v, units, mode, limit, None)
}

/// `predict` with an optional upper bound `max_chars` on candidate word length (in Unicode scalar values), skipped during
/// the query before `limit` applies (docs/spec/prediction.md §3.3, §6).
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
// A `row_*` function answers one kind of query of the prediction row in entries: (entry, score, tier), best first, at most `limit`. The answer comes from the
// best few of a run (`run`) where the query is one; `by_entry` goes through every entry it takes, for the queries that are none (`cuts`). By-word look-ups are `Index::continuation`, `best_entry` and `seen_under`;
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
    idx.row_run(lm, cfg, v, q, &mut scratch.run).unwrap_or_else(|| by_entry(idx, q, scratch, score_general(lm, cfg, v)))
}

/// The tier and the score of an entry in `row_general`; `None` when it is past the tier `last`.
fn score_general<'a>(lm: &'a Lm, cfg: Scoring, v: &'a str) -> impl FnMut(Hit, usize) -> Option<(usize, f64)> + 'a {
    let pctx = std::cell::OnceCell::new();
    move |Hit(e, _), last| {
        let pctx = pctx.get_or_init(|| lm.pred_ctx(v));
        let wid = (e.wid != u32::MAX).then_some(e.wid);
        let found = wid.and_then(|w| pctx.find_succ(lm, w));
        let tier = usize::from(found.is_none());
        (tier <= last).then(|| (tier, pctx.word_by_id_found(lm, cfg, wid, found, e.lp)))
    }
}

/// The row after digits, with units: the words of the digit table's successor layer (tier 0), then the others.
fn row_digits(idx: &Index, lm: &Lm, table: &DigitTable, after: Option<AfterTables<'_>>, cfg: Scoring, v: &str, q: &Query<'_>, scratch: &mut ScanScratch) -> Row {
    let run = after.and_then(|(sums, a)| idx.row_digits_run(lm, table, sums, a, cfg, v, q, &mut scratch.run));
    run.unwrap_or_else(|| by_entry(idx, q, scratch, score_digits(idx, lm, table, cfg, v)))
}

fn score_digits<'a>(idx: &'a Index, lm: &'a Lm, table: &'a DigitTable, cfg: Scoring, v: &'a str) -> impl FnMut(Hit, usize) -> Option<(usize, f64)> + 'a {
    move |h, last| {
        let (e, word) = (h.0, idx.hword(h));
        let tier = usize::from(!table.is_successor(v, &word));
        if tier > last {
            return None;
        }
        let p = table.p_w_given_vd(&word, v, lm.unigram_back(cfg, idx.hwid(h), e.lp));
        Some((tier, if p > 0.0 { cfg.lam * p.log10() + (1.0 - cfg.lam) * e.lp } else { f64::NEG_INFINITY }))
    }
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
    idx.row_english_run(lm, f, words, cfg, v, q, &mut scratch.run).unwrap_or_else(|| by_entry(idx, q, scratch, score_english(idx, lm, f, cfg, v)))
}

fn score_english<'a>(idx: &'a Index, lm: &'a Lm, f: &'a Followers, cfg: Scoring, v: &'a str) -> impl FnMut(Hit, usize) -> Option<(usize, f64)> + 'a {
    let mut after_v = score_general(lm, cfg, v);
    move |h, last| {
        let (e, word) = (h.0, idx.hword(h));
        if f.contains(&word) {
            return Some((0, cfg.lam * f.p_w_given_e(&word, lm.unigram_back(cfg, idx.hwid(h), e.lp)).log10() + (1.0 - cfg.lam) * e.lp));
        }
        let (tier, s) = after_v(h, last.checked_sub(1)?)?;
        Some((1 + tier, s))
    }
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
/// prefilters `PlainCtx::seen()` with a Top-64 raw-count min-heap, scores via `Index::best_entry`,
/// `CappedLexicon::best_lp_delta`, `demote`, and `Scores::seen` with the trigram (`Lm::word_after`), and resolves canonical readings for the final `limit` hits.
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
    let scores = lm.scores(cfg, ctx);
    if scores.ctx.tot < PREDICT_CHAIN_MIN_TOT {
        return Vec::new();
    }
    let mut heap: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::with_capacity(PREDICT_CHAIN_PREFILTER + 1);
    for (wid, count) in scores.ctx.seen() {
        if heap.len() < PREDICT_CHAIN_PREFILTER {
            heap.push(Reverse((count, wid)));
        } else if let Some(&Reverse(min)) = heap.peek() {
            if (count, wid) > min {
                heap.pop();
                heap.push(Reverse((count, wid)));
            }
        }
    }
    let after = lm.word_after(cfg, u.and_then(|s| lm.word_id(s)), lm.word_id(v));
    let mut scratch = run::RunScratch::default();
    let mut scored: Vec<(f64, String, Vec<String>)> = Vec::with_capacity(heap.len());
    for Reverse((count, wid)) in heap {
        // The edges of the row start at `</s>`, which is no word.
        let Some((h, side)) = idx.best_entry(wid, &mut scratch) else { continue };
        let (word, fallback_reading) = (idx.hword(h).to_string(), idx.reading_names(h));
        if word.is_empty() || !word.chars().all(crate::learn::is_han) {
            continue;
        }
        let Some((lp, delta)) = capped.best_lp_delta(&fallback_reading, &word) else { continue };
        let score = scores.term(after(wid, scores.seen(count, &side, pow10(lp))), lp) - if demote { delta } else { 0.0 };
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

/// The words `q` takes, one entry per word (its first in index order that the list does not leave out), split into tiers by `classify` (tier, score) from the
/// entry (its word, `Index::hword`, is a walk into the lexicon that only a `classify` that needs it pays), each tier ordered by (-score, word length,
/// reading, word) and cut to `limit`, the tiers in order, at most `limit` in all: (entry, score, tier). `classify` is also given the last tier that can still
/// be in the row and may answer `None` past it.
fn by_entry(idx: &Index, q: &Query<'_>, scratch: &mut ScanScratch, mut classify: impl FnMut(Hit, usize) -> Option<(usize, f64)>) -> Row {
    if q.limit == 0 {
        return Vec::new();
    }
    let mut tiers: [Vec<(f64, Hit)>; 3] = Default::default();
    let (mut seen, mut last) = (HashSet::new(), 2);
    for h in idx.entries(q.units, q.mode, &scratch.cuts) {
        // Before the dedupe: a left-out reading must not take the word's place from one of its other readings (docs/spec/prediction.md §2.6).
        if q.max_chars.is_some_and(|most| h.0.wlen as usize > most) || idx.left_out(h) || !seen.insert(h.0.wix) {
            continue;
        }
        if let Some((t, s)) = classify(h, last) {
            tiers[t].push((s, h));
            if t == 0 && tiers[0].len() >= q.limit {
                last = 0;
            } else if t <= 1 && last > 1 && tiers[0].len() + tiers[1].len() >= q.limit {
                last = 1;
            }
        }
    }
    let word = |h: Hit| idx.hword(h);
    let mut out: Row = Vec::new();
    for (t, mut tier) in tiers.into_iter().enumerate() {
        let order = |a: &(f64, Hit), b: &(f64, Hit)| idx.tier_order(&word, *a, *b);
        if tier.len() > q.limit {
            tier.select_nth_unstable_by(q.limit - 1, order);
            tier.truncate(q.limit);
        }
        tier.sort_by(order);
        out.extend(tier.into_iter().map(|(s, h)| (h, s, t)));
    }
    out.truncate(q.limit);
    out
}

/// The words compatible (prefix reading) with `units`, one entry per word in index order: (word, score, model id). The first compatible
/// entry of a word is its best, so the score is the word's best compatible lp (predict3.reference of the Python baseline).
pub fn compat_words<'i>(idx: &'i Index, units: &[Unit]) -> Vec<(WordBuf<'i>, f64, Option<u32>)> {
    let mut seen = HashSet::new();
    let first = idx.entries(units, Mode::P, &[]).into_iter().filter(|h| seen.insert(h.0.wix));
    first.map(|h| (idx.hword(h), idx.hlp(h), idx.hwid(h))).collect()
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
        let rk = match (&v.layer, h.1) {
            (Some(l), true) => l.rk(h.0.rd),
            _ => core_rk(h.0.rd),
        };
        DigitWord { lp: h.0.lp, rk, wlen: h.0.wlen, wid: (h.0.wid != u32::MAX).then_some(h.0.wid), reading, wix: h.0.wix }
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
                let r = if h.1 { self.lex_reading(h) } else { rd_view.get(h.0.rd as usize) as usize };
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
            for e in l.ents.iter() {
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
/// `cfg` the profile's scoring (`Lm::scoring`: its lambda and Kneser-Ney beta; a plain lambda keeps the side file's beta). With units (an unfinished syllable): the candidates of `predict` (compatibility, dedupe, order),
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

    /// `rd_to_lex` lists readings by the byte order of their `-`-joined text, none of them with a bare-tone syllable, and `ents` and
    /// `toneless` hold nothing of the left-out ones.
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
        let first = compat_words(&idx, &units_of("ㄅ"));
        assert!(!first.is_empty() && first.iter().all(|w| !left_out.contains(&w.0.as_str())));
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
        assert_eq!(prefixes.len(), idx.n_pids(), "premise: every number has a prefix");
        let mut all = vec![[0.0; 2]; idx.n_pids()];
        // Per word its live entries' first syllables and scores: the score of a word for a prefix is that of the best of them the prefix takes (`seen_lp`).
        let mut layer_only: HashMap<u32, Vec<Hit>> = HashMap::new();
        for e in idx.layer.iter().flat_map(|l| l.ents.iter()) {
            layer_only.entry(e.wid).or_default().push(Hit(e, true));
        }
        let first = |h: &Hit| (idx.hsyl_ids(*h).first().and_then(|s| idx.syl(s)).expect("a listed reading has only zhuyin syllables").chars.clone(), h.0.lp);
        let live = |w: u32| -> Vec<(Vec<char>, f64)> {
            let core = idx.core.positions_of_wid(w).iter().filter(|&&p| idx.layer.as_ref().is_none_or(|l| l.dead_ents[p as usize / 64] >> (p % 64) & 1 == 0));
            core.map(|&p| first(&Hit(idx.core.ents.get(p as usize), false))).chain(layer_only.get(&w).into_iter().flatten().map(first)).collect()
        };
        let row: Vec<(u32, u32, Vec<(Vec<char>, f64)>)> = row.into_iter().map(|(w, k)| (w, k, live(w))).collect();
        for p in &prefixes {
            let pid = idx.pid(p).unwrap();
            let best = |of: &[(Vec<char>, f64)]| of.iter().filter(|x| x.0.starts_with(p)).map(|x| x.1).reduce(f64::max);
            let seen: Vec<(u32, u32, f64)> = row.iter().filter_map(|(w, k, of)| best(of).map(|lp| (*w, *k, lp))).collect();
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
        for e in idx.layer.as_mut().unwrap().ents.built_mut() {
            e.lp += if e.wid == ta { 1.0 } else if e.wid == zhe { -1.0 } else { 0.0 };
        }
        idx.remake_order(&lm);
        for (w, c, above) in [(ta, 'ㄊ', true), (zhe, 'ㄓ', false)] {
            let core = idx.core.ents.iter().filter(|e| e.wid == w).map(|e| e.lp).fold(f64::MIN, f64::max);
            let layer = idx.layer.as_ref().unwrap().ents.iter().filter(|e| e.wid == w).map(|e| e.lp).fold(f64::MIN, f64::max);
            assert!(if above { layer > core } else { layer < core }, "premise: {c}: layer {layer}, core {core}");
            assert_eq!(idx.seen_lp(w, &[c]), Some(layer.max(core)));
        }
        check_start_totals(&idx, &lm, "live");
        // Kill entries by hand (a pack replaces whole readings and brings the words back, capped or not; the bits are what every reader goes by).
        let at = |idx: &Index, w: &str, rd: &str| {
            let pos = idx.core.ents.iter().position(|e| idx.core.word(&e) == w && idx.reading_names(Hit(e, false)).join("-") == rd);
            pos.unwrap_or_else(|| panic!("premise: {w} {rd} in the core"))
        };
        let (wo, bu) = (at(&idx, "我", "ㄨㄛˇ"), at(&idx, "不", "ㄅㄨˋ"));
        let p: Vec<char> = "ㄨㄛ".chars().collect();
        let wid = lm.word_id("我").unwrap();
        let before = idx.seen_lp(wid, &p).unwrap();
        for pos in [wo, bu] {
            idx.layer.as_mut().unwrap().dead_ents[pos / 64] |= 1 << (pos % 64);
        }
        idx.remake_order(&lm);
        assert!(idx.seen_lp(wid, &p).unwrap() < before, "premise: the dead entry scored above the live ones");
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
                        assert!(tot.iter().all(|t| t[0].to_bits() == t[1].to_bits()), "premise: unified v1.4.0 profiles share λ=0.75 and β=1.0");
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

        // 1. No entry: never calls `lm.pred_ctx`.
        let _ = crate::lm::take_pred_ctx_calls_for_test();
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_empty, Mode::P, 10, None).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 2. Entries (`ㄅㄚ` has 2-char words) excluded by `max_chars = Some(1)`: 0 `pred_ctx` calls.
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_ba, Mode::P, 10, Some(1)).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 3. Entries (`ㄅㄚ`) where no entry matches the 2nd unit (`ㄆ`): 0 `pred_ctx` calls.
        assert!(predict_capped(&idx, &lm, 0.5, "<s>", &u_ba_incompat, Mode::P, 10, None).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 4. `predict_english_capped`: entries excluded by `max_chars` -> 0 `pred_ctx` calls.
        assert!(predict_english_capped(&idx, &lm, fol, &dw, 0.5, "<s>", &u_ba, Mode::P, 10, Some(1)).is_empty());
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 5. `predict_english_capped`: compatible entry (`媽`) is in `fol` -> scored via `fol`, 0 `pred_ctx` calls.
        let eng_rows = predict_english_capped(&idx, &lm, fol, &dw, 0.5, "<s>", &u_ma, Mode::P, 10, None);
        assert_eq!(eng_rows.len(), 1);
        assert_eq!(eng_rows[0].0, "媽");
        assert_eq!(crate::lm::take_pred_ctx_calls_for_test(), 0);

        // 6. Compatible entries (`ㄅㄚ`): initializes `pred_ctx` exactly once.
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
            // A single unfinished unit (a run) and a finished toned one.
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

    /// SEC-3A-06: `PagedF64` multi-page indexing across page boundaries.
    #[test]
    fn paged_f64_over_several_pages() {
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
}
