//! S0 core: port of reference/proto/ime.py (lexicon, to_syllables, beam decode, learners).
//! R2 (docs/spec/privacy.md): errors carry a kind and a length only, never input text.

mod block_cache;
#[cfg(feature = "block-cache-probe")]
#[doc(hidden)]
pub mod block_cache_probe {
    pub fn purge_all() {
        crate::block_cache::purge_all();
    }
    pub fn resident_bytes() -> usize {
        crate::block_cache::resident_bytes()
    }
    pub fn cap_bytes() -> usize {
        crate::block_cache::cap_bytes()
    }
    pub fn stats() -> (u64, u64) {
        crate::block_cache::stats()
    }
    pub fn direct_reads() -> u64 {
        crate::block_cache::direct_reads()
    }
}
pub mod colloquial;
pub mod digits;
pub mod engine;
pub mod english_auto;
pub mod english_case;
pub mod english_next;
pub mod eval;
pub mod ffi;
pub mod flypy;
pub mod fuzzy;
pub mod inspect;
pub mod learn;
pub mod learn_store;
pub mod lexbin;
pub mod lm;
pub mod lmidx;
pub mod load_derived;
pub mod mixed;
mod mmap;
mod one_syllable;
pub mod pattern;
#[cfg(feature = "phase-timing")]
pub mod phase;
pub mod pinyin;
pub mod predict;
pub mod packimg;
pub mod predidx;
pub mod reading;
mod sha256_hw;
pub mod symbols;
pub mod tinylm;
pub mod tone3;
mod trigram;
pub mod user_store;
pub mod user_words;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

pub const BEAM: usize = 32;
pub const PER_KEY: usize = 12;
/// S1 candidate path (docs/spec/decoder.md §4.1): 64 candidates need a beam of at least 64. S0 BEAM stays for `unigram`/golden.
pub const BEAM_S1: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    BadScore { token_len: usize },
    EmptyLexicon,
    NoPath { len: usize },
    MissingSeparator { line_len: usize },
    BadOverlayRow { line_len: usize },
    OverlayDuplicate { word_len: usize },
    BadVariants { line: usize },
    BadForms { line: usize },
    BadFormsExtra { line: usize },
    BadAccept { line: usize },
    AcceptMismatch { row: usize },
    BadVariantOrder { line: usize },
    /// A row tagged `tone3::COLLOQ_TAG` in the rows of a pack layer (row number from 1, over all the layer's rows): the core holds those rows.
    LayerColloqRow { row: usize },
    /// The always-on lexicon built from the text exceeds a cap of its `SJLX0001` image (docs/spec/lexicon-binary.md §4.3: the syllable names,
    /// the manual, variant or `overlay_extra` rows, a manual or variant row's length): the kind of the cap.
    LexiconCap(lexbin::LexbinError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadScore { token_len } => write!(f, "bad score (token length {token_len})"),
            Error::EmptyLexicon => write!(f, "empty lexicon"),
            Error::NoPath { len } => write!(f, "no decode path (input length {len})"),
            Error::MissingSeparator { line_len } => {
                write!(f, "missing separator (line length {line_len})")
            }
            Error::BadOverlayRow { line_len } => write!(f, "bad overlay row (line length {line_len})"),
            Error::OverlayDuplicate { word_len } => {
                write!(f, "overlay duplicates a base entry (word length {word_len})")
            }
            Error::BadVariants { line } => write!(f, "bad variants table (line {line})"),
            Error::BadForms { line } => write!(f, "bad forms table (line {line})"),
            Error::BadFormsExtra { line } => write!(f, "bad forms-extra table (line {line})"),
            Error::BadAccept { line } => write!(f, "bad accept file (line {line})"),
            Error::AcceptMismatch { row } => write!(f, "accept file does not match the rows (row {row})"),
            Error::BadVariantOrder { line } => write!(f, "bad variant-order table (line {line})"),
            Error::LayerColloqRow { row } => write!(f, "a colloquial row in the pack rows (row {row}): the packs may not hold them"),
            Error::LexiconCap(e) => write!(f, "the always-on lexicon exceeds a cap of lexicon-core.sjlx ({e:?})"),
        }
    }
}
impl std::error::Error for Error {}

/// `ph!(ID)`: time the rest of the enclosing block as phase `ID` (core/src/phase.rs); nothing without the `phase-timing` feature.
macro_rules! ph {
    ($id:ident) => {
        #[cfg(feature = "phase-timing")]
        let _ph = crate::phase::span(crate::phase::$id);
    };
}
/// `lap!("name")`: a startup lap (core/src/phase.rs).
macro_rules! lap {
    ($n:expr) => {
        #[cfg(feature = "phase-timing")]
        crate::phase::lap($n);
    };
}
pub(crate) use lap;
pub(crate) use ph;

pub type Syls = Vec<String>;

/// The lexicon as its users see it: the always-on rows (`Core`: the base, the overlay, the sandhi and the names layers), read-only and shared
/// between engines, and over it the rows of the enabled packs (`Layer`), looked up at query time. A lexicon parsed from text alone has no layer.
/// Positions: a reading index below `core.readings.len()` is a core reading, one from there on a reading only the layer has; an entry position
/// below `core.ents.len()` is a core entry, one from there on a layer entry. A core reading the layer replaces (`Layer::over`) keeps its index
/// and answers with the layer's entries.
static NEXT_LEXICON_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Lexicon {
    id: u64,
    pub max_len: usize,
    core: Arc<Core>,
    layer: Option<Layer>,
    /// The overlay rows tagged `manual` (the core's, then the layer's) and the rerank-protect rows (`with_protected`; docs/spec/decoder.md §7),
    /// shared with every rerank job of an engine built on this lexicon.
    manual: Arc<ManualSet>,
    /// Fuzzy input tables (docs/spec/decoder.md §6.2), built once, at the first lookup that needs them (`tol`): a
    /// lexicon that is only ever read without fuzzy input never builds them.
    tol: OnceLock<fuzzy::Tolerance>,
    /// The slips into the row above or below, apart from `tol`: built when bit 4 first meets an unknown syllable, or by `Engine::respell_unread` as its last resort (`vertical`).
    vertical: OnceLock<fuzzy::Vertical>,
    /// Lazy scheme-independent toneless Bopomofo index for Double Pinyin (`flypy`), built once on first lookup, on whichever thread asks first.
    /// In a cell of its own so that an engine leaving Double Pinyin can give it up (`drop_toneless`, docs/spec/c-abi.md §4.2).
    toneless: Mutex<TonelessCell>,
    /// How many lookup tables (toneless or pattern index) were built from this lexicon, for the tests of the layout switch.
    #[cfg(test)]
    pub(crate) table_builds: std::sync::atomic::AtomicUsize,
}

/// The cell of a lexicon's toneless index: empty until the first lookup, or the thread `Engine::set_layout` starts, builds it.
pub(crate) type TonelessCell = Arc<OnceLock<flypy::TonelessIndex>>;

/// A built toneless index (`Lexicon::toneless`). It keeps the index alive while it is used, whatever the lexicon's cell holds by then.
pub struct TonelessRef(TonelessCell);

impl std::ops::Deref for TonelessRef {
    type Target = flypy::TonelessIndex;
    fn deref(&self) -> &flypy::TonelessIndex {
        self.0.get().expect("Lexicon::toneless built it")
    }
}

/// A core's tables as the builder makes them (layout in docs/spec/lexicon-and-packs.md §1.3): syllables are interned ids; readings are sorted
/// id sequences with contiguous entry ranges; words live in one string pool. `Core::from_parts` writes them into one `SJLX0001` image
/// (docs/spec/lexicon-binary.md) and reads the core from it; `Core::to_parts` decodes them back.
struct CoreParts {
    max_len: usize,
    syl_ids: HashMap<String, u32>,
    syl_names: Vec<String>,
    key_pool: Vec<u32>,
    readings: Vec<Reading>,
    ents: Vec<Ent>,
    words: String,
    /// Entry positions of each distinct word's by_word winner, sorted by word bytes.
    by_word: Vec<u32>,
    /// The overlay rows tagged `manual`, as parsed.
    manual: ManualSet,
    /// The variant-order rows (docs/spec/decoder.md §2.3) the lexicon was built with, each with its reading index, in the table's row order
    /// (the order `lm.rs` applies them and `variant_rows` lists them); empty without a table.
    variants: Vec<(usize, VariantRow)>,
    /// The colloquial rows (overlay rows tagged `tone3::COLLOQ_TAG`; docs/spec/decoder.md §8.7), kept apart from everything above: their readings sorted like
    /// `readings` (keys in `key_pool`, entries in `ents[main_ents..]`), and the syllables only they use, numbered after `syl_names`. Nothing but
    /// `colloq_range` finds them, so a lexicon read without it is the lexicon without these rows (the switch off, `Engine::set_tone3`).
    colloq: Vec<Reading>,
    colloq_syls: HashMap<String, u32>,
    main_ents: usize,
    /// Bit `wi` is set when the `wi`-th word of `by_word` came in through overlay-add.tsv or an enabled pack and bopomola-data.txt lacks it
    /// (`is_overlay_only`; the colloquial term's k, docs/spec/semantic-rerank.md §4). Sandhi, names and `--extra-overlay` rows do not set it.
    /// A core is built from the always-on files, so only overlay-add.tsv rows (and the packs' rows of a lexicon parsed from one text) set it here.
    overlay_bits: Vec<u64>,
    /// The words of that kind that sit in no `by_word` entry: colloquial-tagged rows the lexicon dropped (their word does not have one
    /// character per syllable). Sorted; empty for the shipped data.
    overlay_extra: Box<[Box<str>]>,
    /// Length of the string pool after the base rows (the rows before the overlay): an entry whose string starts below it is a base row.
    base_pool: u32,
    /// The digit table's eight sections (`digits::DigitTable::sections`), all empty for none: what `lexbin build` adds from `digits.tsv`. The
    /// lexicon's own text gives none (the engine reads `digits.tsv` itself on the text route).
    digits: [Vec<u8>; digits::NSEC],
}

/// The bytes a core reads its large tables from: one `SJLX0001` image (docs/spec/lexicon-binary.md), built in memory from the text
/// (`Core::from_parts`), read on demand through the global `BlockCache` from `lexicon-core.sjlx` (`lexbin::open`, memory first), or that
/// file kept mapped (`OwnedBytes::Map`, speed first; docs/spec/c-abi.md §5.6).
enum CoreBytes {
    Owned(OwnedBytes),
    Cached(block_cache::BlockFile),
}

/// The bytes of an in-place core: on the heap (the text route, tests) or the persistent read-only mapping of `lexicon-core.sjlx` that
/// `lexbin::open` keeps in speed-first mode (docs/spec/c-abi.md §5.6). Both read zero-copy as `&[u8]`.
pub(crate) enum OwnedBytes {
    Heap(Box<[u8]>),
    Map(mmap::Mapped),
}

impl std::ops::Deref for OwnedBytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            OwnedBytes::Heap(b) => b,
            OwnedBytes::Map(m) => m,
        }
    }
}

impl From<Box<[u8]>> for OwnedBytes {
    fn from(b: Box<[u8]>) -> Self {
        OwnedBytes::Heap(b)
    }
}

/// A word string returned from the lexicon or digit table: borrowed zero-copy when backed by an in-memory buffer or layer,
/// stack-inlined (up to 64 UTF-8 bytes) for common words read through `BlockFile`, or heap-boxed for longer validated words.
#[derive(Clone)]
pub enum WordBuf<'a> {
    Borrowed(&'a str),
    Inline { buf: [u8; 64], len: u8 },
    Owned(Box<str>),
}

impl<'a> WordBuf<'a> {
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            WordBuf::Borrowed(s) => s,
            WordBuf::Inline { buf, len } => {
                let n = *len as usize;
                if n > buf.len() {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                std::str::from_utf8(&buf[..n]).unwrap_or_else(|_| panic!("{}", block_cache::IO_PANIC_MSG))
            }
            WordBuf::Owned(s) => s,
        }
    }

    #[inline]
    pub fn into_string(self) -> String {
        String::from(self)
    }

    /// Copy `s` into an owned `WordBuf<'static>` (stack-inline for `<= 64` bytes, heap-boxed
    /// otherwise; zero heap allocation for virtually all CJK lexicon words).
    #[inline]
    pub(crate) fn from_str_owned(s: &str) -> WordBuf<'static> {
        let bytes = s.as_bytes();
        if bytes.len() <= 64 {
            let mut buf = [0u8; 64];
            buf[..bytes.len()].copy_from_slice(bytes);
            WordBuf::Inline { buf, len: bytes.len() as u8 }
        } else {
            WordBuf::Owned(s.to_owned().into_boxed_str())
        }
    }
}

impl std::ops::Deref for WordBuf<'_> {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for WordBuf<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for WordBuf<'_> {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for WordBuf<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for WordBuf<'_> {}

impl PartialEq<str> for WordBuf<'_> {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for WordBuf<'_> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<WordBuf<'_>> for str {
    #[inline]
    fn eq(&self, other: &WordBuf<'_>) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<WordBuf<'_>> for &str {
    #[inline]
    fn eq(&self, other: &WordBuf<'_>) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<String> for WordBuf<'_> {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<&String> for WordBuf<'_> {
    #[inline]
    fn eq(&self, other: &&String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<WordBuf<'_>> for String {
    #[inline]
    fn eq(&self, other: &WordBuf<'_>) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<WordBuf<'_>> for &String {
    #[inline]
    fn eq(&self, other: &WordBuf<'_>) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialOrd for WordBuf<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WordBuf<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl std::hash::Hash for WordBuf<'_> {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl fmt::Display for WordBuf<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for WordBuf<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<'a> From<&'a str> for WordBuf<'a> {
    #[inline]
    fn from(s: &'a str) -> Self {
        WordBuf::Borrowed(s)
    }
}

impl From<WordBuf<'_>> for String {
    #[inline]
    fn from(w: WordBuf<'_>) -> Self {
        w.as_str().to_owned()
    }
}

/// Reads a UTF-8 word from `bf` within section `[base_off, base_off + sec_len)` enforcing `len <= max_bytes`
/// before any heap allocation, failing closed with `IO_PANIC_MSG` on overflow, out-of-bounds, I/O error, or invalid UTF-8.
pub(crate) fn read_word_buf_from_block_file(
    bf: &block_cache::BlockFile,
    base_off: usize,
    sec_len: usize,
    off: u32,
    len: u32,
    max_bytes: usize,
) -> WordBuf<'static> {
    let off = off as usize;
    let len = len as usize;
    let end = off.checked_add(len).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    if len > max_bytes || end > sec_len {
        panic!("{}", block_cache::IO_PANIC_MSG);
    }
    let abs = base_off.checked_add(off).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    if len == 0 {
        return WordBuf::Borrowed("");
    }
    if len <= 64 {
        let mut buf = [0u8; 64];
        bf.read_exact_at(abs, &mut buf[..len]);
        if std::str::from_utf8(&buf[..len]).is_err() {
            panic!("{}", block_cache::IO_PANIC_MSG);
        }
        WordBuf::Inline { buf, len: len as u8 }
    } else {
        let mut buf = vec![0u8; len];
        bf.read_exact_at(abs, &mut buf);
        let s = String::from_utf8(buf).unwrap_or_else(|_| panic!("{}", block_cache::IO_PANIC_MSG));
        WordBuf::Owned(s.into_boxed_str())
    }
}

/// Where a table read in place sits in the image: its first byte and how many elements it has.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Tab {
    off: usize,
    n: usize,
}

/// The always-on lexicon, read-only and shared (`CoreParts` is what it holds). The large tables (`readings`, `ents`, the string pool `words`,
/// `by_word`, `colloq`, `overlay_bits`, the key pool) stay in the image and each element is decoded little-endian where it is read; the syllable
/// tables and the small tables are decoded to the heap when the core is made (docs/spec/lexicon-binary.md §5).
struct Core {
    bytes: CoreBytes,
    max_len: usize,
    syl_ids: HashMap<String, u32>,
    syl_names: Vec<String>,
    key_pool: Tab,
    readings: Tab,
    ents: Tab,
    words: Tab,
    by_word: Tab,
    manual: ManualSet,
    variants: Vec<(usize, VariantRow)>,
    colloq: Tab,
    colloq_syls: HashMap<String, u32>,
    main_ents: usize,
    overlay_bits: Tab,
    overlay_extra: Box<[Box<str>]>,
    base_pool: u32,
    /// Where the digit table's eight sections sit in the image (docs/spec/lexicon-binary.md §4.4); all empty for an image without a table.
    /// `digits::DigitTable::of_core` reads them in place.
    digits: digits::Secs,
    /// The digit table's `Head` computed once during `CoreView::validate` (`digits::check`), cached so `DigitTable::of_core` needs no
    /// second scan of `SEC_W`/`SEC_P_INNER` on the sealed mapping.
    digits_head: Option<digits::Head>,
    /// Every-4-KiB-page fence indices for the digit table (`MemoryFirst` file-backed cores only), kept outside `Head`
    /// so `Head` stays `Copy + PartialEq`.
    digits_fences: Option<Box<digits::DigitFences>>,
    /// The image's header fields that are not tables (docs/spec/lexicon-binary.md §2).
    meta: lexbin::Meta,
    /// Content SHA-256 captured from the `lexicon-core.sjlx` header during `lexbin::open`; `None` for in-memory (`CoreBytes::Owned`) cores.
    image_hash: Option<[u8; 32]>,
    /// L1-resident directory (`syl_names.len() + 1` entries, ~5.7 KiB): `first_syl_off[s]..first_syl_off[s + 1]`
    /// is the exact contiguous range in `SEG_READINGS` whose first syllable ID is `s`.
    first_syl_off: Box<[u32]>,
    /// L1-resident fence keys (`by_word.n.div_ceil(256)` entries, ~12–16 KiB): right-zero-padded big-endian
    /// first 8 bytes of every 256th word in `SEG_BY_WORD` (populated only when `words` has no NUL byte).
    by_word_fence: Box<[u64]>,
}

/// The key of a reading: its syllable ids, either borrowed from an in-memory/layer pool (`Slice`), stack-inlined up to 16 ids (`Inline`),
/// or heap-boxed up to `lexbin::MAX_KEY_LEN` ids (`Heap`) when read through `BlockFile`. Two keys compare and hash by their logical `u32`
/// syllable id sequence regardless of backing variant.
#[derive(Clone, Debug)]
pub(crate) enum KeyIds<'a> {
    Slice(&'a [[u8; 4]]),
    Inline { buf: [u32; 16], len: u8 },
    Heap(Box<[u32]>),
}

#[derive(Clone)]
pub(crate) struct KeyIdsIter<'a> {
    key: &'a KeyIds<'a>,
    lo: usize,
    hi: usize,
}

impl Iterator for KeyIdsIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.lo >= self.hi {
            return None;
        }
        let i = self.lo;
        self.lo += 1;
        Some(self.key.get_unchecked_idx(i))
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.hi - self.lo;
        (n, Some(n))
    }
}

impl DoubleEndedIterator for KeyIdsIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<u32> {
        if self.lo >= self.hi {
            return None;
        }
        self.hi -= 1;
        Some(self.key.get_unchecked_idx(self.hi))
    }
}

impl ExactSizeIterator for KeyIdsIter<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.hi - self.lo
    }
}

impl<'a> KeyIds<'a> {
    /// The key in `bytes` (4 per id; a tail shorter than 4 is not read).
    fn of(bytes: &'a [u8]) -> KeyIds<'a> {
        KeyIds::Slice(bytes.as_chunks::<4>().0)
    }
    #[inline]
    fn get_unchecked_idx(&self, i: usize) -> u32 {
        match self {
            KeyIds::Slice(s) => u32::from_le_bytes(s[i]),
            KeyIds::Inline { buf, .. } => buf[i],
            KeyIds::Heap(s) => s[i],
        }
    }
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            KeyIds::Slice(s) => s.len(),
            KeyIds::Inline { len, .. } => (*len as usize).min(16),
            KeyIds::Heap(s) => s.len(),
        }
    }
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub(crate) fn first(&self) -> Option<u32> {
        match self {
            KeyIds::Slice(s) => s.first().map(|b| u32::from_le_bytes(*b)),
            KeyIds::Inline { buf, len } => (*len > 0).then(|| buf[0]),
            KeyIds::Heap(s) => s.first().copied(),
        }
    }
    #[inline]
    pub(crate) fn iter(&self) -> KeyIdsIter<'_> {
        KeyIdsIter { key: self, lo: 0, hi: self.len() }
    }
    #[inline]
    pub(crate) fn cmp_ids(&self, ids: &[u32]) -> std::cmp::Ordering {
        self.iter().cmp(ids.iter().copied())
    }
}

impl PartialEq for KeyIds<'_> {
    fn eq(&self, o: &Self) -> bool {
        self.iter().eq(o.iter())
    }
}
impl Eq for KeyIds<'_> {}
impl PartialOrd for KeyIds<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for KeyIds<'_> {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.iter().cmp(o.iter())
    }
}
impl std::hash::Hash for KeyIds<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for id in self.iter() {
            id.hash(state);
        }
    }
}

/// `slice::binary_search_by` over the indices `0..n` (a table read in place is no slice). The keys it is used on are unique, so the answer is
/// the one `binary_search_by` gives.
#[inline]
fn search(n: usize, cmp: impl Fn(usize) -> std::cmp::Ordering) -> Result<usize, usize> {
    search_range(0, n, cmp)
}

#[inline]
fn search_range(mut lo: usize, mut hi: usize, cmp: impl Fn(usize) -> std::cmp::Ordering) -> Result<usize, usize> {
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        match cmp(m) {
            std::cmp::Ordering::Less => lo = m + 1,
            std::cmp::Ordering::Greater => hi = m,
            std::cmp::Ordering::Equal => return Ok(m),
        }
    }
    Err(lo)
}

/// Big-endian first 8 bytes of `bytes` (zero-padded on the right). Monotonically non-decreasing
/// over lexicographically sorted byte slices that contain no `0u8` byte.
#[inline]
fn be64_prefix(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_be_bytes(buf)
}

/// `slice::partition_point` over the indices `0..n`.
fn partition(n: usize, pred: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if pred(m) { lo = m + 1 } else { hi = m }
    }
    lo
}

/// Reading `i` of the table `t` of the image `b`.
#[inline]
fn reading_at(b: &[u8], t: Tab, i: usize) -> Reading {
    let at = t.off + i * 12;
    Reading { key_off: le32(b, at), key_len: le32(b, at + 4), start: le32(b, at + 8) }
}

#[inline]
fn reading_at_cached(bf: &block_cache::BlockFile, t: Tab, i: usize) -> Reading {
    if i >= t.n {
        panic!("{}", block_cache::IO_PANIC_MSG);
    }
    let at = i.checked_mul(12).and_then(|d| t.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    let mut raw = [0u8; 12];
    bf.read_exact_at(at, &mut raw);
    Reading {
        key_off: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        key_len: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
        start: u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
    }
}

/// The key of `r`, read in place from the key pool of the image `b`; empty for a range outside the pool (a validated image has none).
#[inline]
fn key_at<'a>(b: &'a [u8], key_pool: Tab, r: &Reading) -> KeyIds<'a> {
    let (off, len) = (r.key_off as usize, r.key_len as usize);
    if off.checked_add(len).is_none_or(|end| end > key_pool.n) {
        return KeyIds::Slice(&[]);
    }
    KeyIds::of(b.get(key_pool.off + off * 4..key_pool.off + (off + len) * 4).unwrap_or(&[]))
}

#[inline]
fn key_at_cached(bf: &block_cache::BlockFile, key_pool: Tab, r: &Reading) -> KeyIds<'static> {
    let (off, len) = (r.key_off as usize, r.key_len as usize);
    let end = off.checked_add(len).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    if len > lexbin::MAX_KEY_LEN || end > key_pool.n {
        panic!("{}", block_cache::IO_PANIC_MSG);
    }
    let byte_off = off.checked_mul(4).and_then(|d| key_pool.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    let byte_len = len.checked_mul(4).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
    if len <= 16 {
        let mut raw = [0u8; 64];
        bf.read_exact_at(byte_off, &mut raw[..byte_len]);
        let mut buf = [0u32; 16];
        for i in 0..len {
            let b = i * 4;
            buf[i] = u32::from_le_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]);
        }
        KeyIds::Inline { buf, len: len as u8 }
    } else {
        let mut raw = vec![0u8; byte_len];
        bf.read_exact_at(byte_off, &mut raw);
        let ids: Vec<u32> = raw.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        KeyIds::Heap(ids.into_boxed_slice())
    }
}

/// The keys of a lexicon's readings (`Lexicon::keys`), with where they are (the image's backing, the two tables, the layer) found once: a scan
/// that reads a key per entry (`predict::tiered`) pays for the walk from the lexicon to its image once, not at every entry.
#[derive(Clone, Copy)]
pub(crate) struct Keys<'a> {
    bytes: &'a CoreBytes,
    readings: Tab,
    key_pool: Tab,
    layer: Option<LayerView<'a>>,
}

impl<'a> Keys<'a> {
    /// The key of reading `r` (`Lexicon::key_of`).
    #[inline]
    pub(crate) fn key_of(&self, r: usize) -> KeyIds<'a> {
        if r < self.readings.n {
            match self.bytes {
                CoreBytes::Owned(b) => key_at(b, self.key_pool, &reading_at(b, self.readings, r)),
                CoreBytes::Cached(bf) => key_at_cached(bf, self.key_pool, &reading_at_cached(bf, self.readings, r)),
            }
        } else {
            self.layer.expect("a layer reading index").key(r - self.readings.n)
        }
    }
}

/// Little-endian reads; a range past the end reads as zeros (a validated image never asks for one).
#[inline]
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b.get(at..at + 4).and_then(|s| s.try_into().ok()).unwrap_or([0; 4]))
}
#[inline]
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b.get(at..at + 8).and_then(|s| s.try_into().ok()).unwrap_or([0; 8]))
}

/// The rows of the enabled packs over a `Core` (docs/spec/lexicon-and-packs.md §1.1): every reading whose entry list differs from the core's
/// (it holds a pack row, or a core entry there has the string of a pack word, which the cap then treats differently) is kept whole here, sorted as
/// the lexicon built from one text sorts it. Nothing in the core is copied but the entries of those readings. The evaluation CLI's
/// `--extra-overlay` rows join the packs' rows here.
struct Layer {
    /// The syllables only the packs have (ids continue the core's `syl_names`; the colloquial syllables of the core are a separate number
    /// space, `Core::colloq_syls`), and every syllable name (the core's, then these) when there is one.
    syl_ids: HashMap<String, u32>,
    syl_names: Vec<String>,
    /// The large tables; read through `LayerView` only.
    big: LayerBig,
    /// The core readings this layer replaces: (core reading index, start in `ents`, entry count), sorted by reading index; their entries come first in `ents`.
    over: Vec<(u32, u32, u32)>,
    /// One bit per core reading: it is in `over`.
    over_bits: Vec<u64>,
    /// One bit per word of `by_word` (the layer's own table): `is_overlay_only` of the word (the colloquial term's k).
    overlay_bits: Vec<u64>,
    /// One bit per word of `by_word` (the layer's own table): `f & ROW_PACK != 0` (pack rows, excluding `--extra-overlay`).
    pack_bits: Vec<u64>,
    /// The words of the layer's rows that the core has too (rare: the pack builders keep their words out of every always-on layer), each
    /// with its `flags`.
    hit: HashMap<String, u8>,
    /// Whether a row reads one syllable (the reading table then cannot be the core's).
    single: bool,
    /// One bit per index of the core's `by_word`: this layer's `by_word` has that word (so a core word the layer leaves alone is answered by
    /// the core's table alone, at the cost of this bit).
    over_words: Vec<u64>,
    /// A filter over the keys of `readings` (one bit per `key_hash`, `FILTER_BITS` bits): a span that is no core reading and misses here is no
    /// reading at all, without the search. Most spans the decoder tries are no reading.
    filter: Vec<u64>,
}

/// The large tables of a layer as `LayerBuilder` makes them.
#[derive(Default)]
struct LayerTables {
    /// The keys of `readings`, each id as its 4 little-endian bytes (what `KeyIds` reads, like the core's pool).
    key_pool: Vec<[u8; 4]>,
    /// The readings only the packs have, sorted by syllable ids; `start` is an offset into `ents`.
    readings: Vec<Reading>,
    /// Entries of `over`'s readings, then of `readings`. `off` below the core's pool length points into the core's pool, else into `words`.
    ents: Vec<Ent>,
    /// Per entry of `ents`: the core entry position it copies, `u32::MAX` for a pack row.
    src: Vec<u32>,
    words: String,
    /// by_word winners (entry positions in the view's numbering) of every word whose winner the layer decides, sorted by word bytes.
    by_word: Vec<u32>,
    /// Per entry of `ents` that is a layer row (0 for a copy): what the cap needs to know of the row's word (docs/spec/decoder.md §2.5),
    /// by string, so every row of a word carries the same bits: `ROW_EXEMPT` (a row of the word is of the packs whose unseen words keep their
    /// score), `ROW_FORCED` (a row of the word of those packs is tagged `lm::PACK_OOV_TAG`; the tag means nothing on any other row, as in
    /// `CappedLexicon::with_packs`) and `ROW_PACK` (a row of the word is a pack row, as opposed to an `--extra-overlay` row).
    flags: Vec<u8>,
    /// Sorted `(off, len)` keys of layer entries that came from non-pack rows (`--extra-overlay`), empty when no extra overlay is loaded.
    extra_entries: Vec<(u32, u32)>,
}

/// Where a layer's large tables are.
enum LayerBig {
    Built(LayerTables),
    /// In a checked `packs-default.sjpk` (docs/spec/pack-layer-binary.md), each element decoded little-endian where it is read.
    Image(packimg::LayerImage),
}

/// What a `LayerView` reads the large tables from: the heap, the bytes of an image, or its file through the block cache.
#[derive(Clone, Copy)]
enum BigRef<'a> {
    Built(&'a LayerTables),
    Bytes(&'a packimg::LayerImage, &'a [u8]),
    File(&'a packimg::LayerImage, &'a block_cache::BlockFile),
}

/// A layer with where its large tables are read from: every read of them goes through here, by index (entries, readings and `by_word` places of
/// the layer alone, string offsets from the start of its own pool). An index past the end panics, as in a slice.
#[derive(Clone, Copy)]
struct LayerView<'a> {
    l: &'a Layer,
    big: BigRef<'a>,
}

impl Layer {
    #[inline]
    fn view(&self) -> LayerView<'_> {
        self.view_with(None)
    }
    /// `view`, an image read from the transient mapping `map` of it when there is one.
    #[inline]
    fn view_with<'a>(&'a self, map: Option<&'a [u8]>) -> LayerView<'a> {
        let big = match &self.big {
            LayerBig::Built(t) => BigRef::Built(t),
            LayerBig::Image(m) => match (map.or_else(|| m.pack.image.mapped_bytes()), &*m.pack.image) {
                (Some(b), _) => BigRef::Bytes(m, b),
                (None, predidx::Image::Owned(b)) => BigRef::Bytes(m, b),
                (None, predidx::Image::Cached { file }) => BigRef::File(m, file),
            },
        };
        LayerView { l: self, big }
    }
}

/// The `N` bytes of element `i` of the table `t` (elements of `N` bytes).
#[inline]
fn elem<const N: usize>(b: &[u8], t: Tab, i: usize) -> [u8; N] {
    assert!(i < t.n, "a table index out of bounds");
    let at = t.off + i * N;
    b[at..at + N].try_into().expect("N bytes")
}
#[inline]
fn elem_cached<const N: usize>(bf: &block_cache::BlockFile, t: Tab, i: usize) -> [u8; N] {
    assert!(i < t.n, "{}", block_cache::IO_PANIC_MSG);
    bf.read_array::<N>(t.off + i * N)
}

impl<'a> LayerView<'a> {
    #[inline]
    fn n_ents(self) -> usize {
        match self.big {
            BigRef::Built(t) => t.ents.len(),
            BigRef::Bytes(m, _) | BigRef::File(m, _) => m.tabs.ents.n,
        }
    }
    #[inline]
    fn n_readings(self) -> usize {
        match self.big {
            BigRef::Built(t) => t.readings.len(),
            BigRef::Bytes(m, _) | BigRef::File(m, _) => m.tabs.readings.n,
        }
    }
    /// How many words `by_word` has.
    #[inline]
    fn n_words(self) -> usize {
        match self.big {
            BigRef::Built(t) => t.by_word.len(),
            BigRef::Bytes(m, _) | BigRef::File(m, _) => m.tabs.by_word.n,
        }
    }
    #[inline]
    fn ent(self, q: usize) -> Ent {
        let b: [u8; 16] = match self.big {
            BigRef::Built(t) => return t.ents[q],
            BigRef::Bytes(m, b) => elem(b, m.tabs.ents, q),
            BigRef::File(m, f) => elem_cached(f, m.tabs.ents, q),
        };
        Ent { off: le32(&b, 0), len: le32(&b, 4), score: f64::from_bits(le64(&b, 8)) }
    }
    #[inline]
    fn src(self, q: usize) -> u32 {
        match self.big {
            BigRef::Built(t) => t.src[q],
            BigRef::Bytes(m, b) => u32::from_le_bytes(elem(b, m.tabs.src, q)),
            BigRef::File(m, f) => u32::from_le_bytes(elem_cached(f, m.tabs.src, q)),
        }
    }
    #[inline]
    fn flags(self, q: usize) -> u8 {
        match self.big {
            BigRef::Built(t) => t.flags[q],
            BigRef::Bytes(m, b) => elem::<1>(b, m.tabs.flags, q)[0],
            BigRef::File(m, f) => elem_cached::<1>(f, m.tabs.flags, q)[0],
        }
    }
    #[inline]
    fn by_word(self, j: usize) -> u32 {
        match self.big {
            BigRef::Built(t) => t.by_word[j],
            BigRef::Bytes(m, b) => u32::from_le_bytes(elem(b, m.tabs.by_word, j)),
            BigRef::File(m, f) => u32::from_le_bytes(elem_cached(f, m.tabs.by_word, j)),
        }
    }
    /// The string at `off` of the layer's own pool.
    #[inline]
    fn str_at(self, off: u32, len: u32) -> WordBuf<'a> {
        let range = off as usize..off as usize + len as usize;
        match self.big {
            BigRef::Built(t) => WordBuf::Borrowed(&t.words[range]),
            BigRef::Bytes(m, b) => {
                assert!(range.end <= m.tabs.words.n, "a string past the layer's pool");
                let at = m.tabs.words.off;
                WordBuf::Borrowed(std::str::from_utf8(&b[at + range.start..at + range.end]).unwrap_or_else(|_| panic!("{}", block_cache::IO_PANIC_MSG)))
            }
            BigRef::File(m, f) => read_word_buf_from_block_file(f, m.tabs.words.off, m.tabs.words.n, off, len, lexbin::MAX_WORD_BYTES),
        }
    }
    /// The layer's own reading `i`.
    #[inline]
    fn reading(self, i: usize) -> Reading {
        let b: [u8; 12] = match self.big {
            BigRef::Built(t) => return t.readings[i],
            BigRef::Bytes(m, b) => elem(b, m.tabs.readings, i),
            BigRef::File(m, f) => elem_cached(f, m.tabs.readings, i),
        };
        Reading { key_off: le32(&b, 0), key_len: le32(&b, 4), start: le32(&b, 8) }
    }
    /// The key of the layer's own reading `i`.
    #[inline]
    fn key(self, i: usize) -> KeyIds<'a> {
        let x = self.reading(i);
        match self.big {
            BigRef::Built(t) => KeyIds::Slice(&t.key_pool[x.key_off as usize..(x.key_off + x.key_len) as usize]),
            BigRef::Bytes(m, b) => key_at(b, m.tabs.key_pool, &x),
            BigRef::File(m, f) => key_at_cached(f, m.tabs.key_pool, &x),
        }
    }
    /// Where the entries of the layer's own reading `i` start.
    #[inline]
    fn start(self, i: usize) -> usize {
        self.reading(i).start as usize
    }
    /// The entries of the layer's own reading `i`.
    #[inline]
    fn own_range(self, i: usize) -> std::ops::Range<usize> {
        self.start(i)..if i + 1 < self.n_readings() { self.start(i + 1) } else { self.n_ents() }
    }
    /// The entries of the core reading `r` when the layer replaces it.
    #[inline]
    fn over_range(self, r: usize) -> Option<std::ops::Range<usize>> {
        bit(&self.l.over_bits, r).then(|| {
            let (_, s, k) = self.l.over[self.l.over.binary_search_by_key(&(r as u32), |o| o.0).expect("a replaced reading")];
            s as usize..(s + k) as usize
        })
    }
    /// The layer's own reading with the key `ids`.
    fn find(self, ids: &[u32]) -> Option<usize> {
        if !bit(&self.l.filter, key_hash(ids)) {
            return None;
        }
        // On an image the first syllable narrows the search to a few readings.
        let range = match self.big {
            BigRef::Built(_) => 0..self.n_readings(),
            BigRef::Bytes(m, _) | BigRef::File(m, _) => m.starting_with(*ids.first()?)?,
        };
        search_range(range.start, range.end, |i| self.key(i).cmp_ids(ids)).ok()
    }
    /// The place in `by_word` of `w`; `word` gives the string of an entry position in the lexicon's numbering. On an image the word filter
    /// settles nearly every word that is not there, and the fence leaves the others a few steps.
    fn word_place<'w>(self, w: &str, word: impl Fn(usize) -> WordBuf<'w>) -> Option<usize> {
        let range = match self.big {
            BigRef::Built(_) => 0..self.n_words(),
            BigRef::Bytes(m, _) | BigRef::File(m, _) => m.places_of(w)?,
        };
        search_range(range.start, range.end, |j| word(self.by_word(j) as usize).as_str().cmp(w)).ok()
    }
}

pub(crate) const ROW_EXEMPT: u8 = 1;
pub(crate) const ROW_FORCED: u8 = 2;
pub(crate) const ROW_PACK: u8 = 4;

const FILTER_BITS: usize = 1 << 19;

/// The first index in `lo..n` where `less` is false (`less` is true on a prefix), found by doubling steps from `lo` and a binary search in
/// the last step: for walking a sorted table alongside sorted lookups, where the next answer is near the last one.
pub(crate) fn gallop(lo: usize, n: usize, less: impl Fn(usize) -> bool) -> usize {
    let (mut a, mut b, mut step) = (lo, lo, 1);
    while b < n && less(b) {
        a = b + 1;
        b += step;
        step *= 2;
    }
    b = b.min(n);
    while a < b {
        let m = (a + b) / 2;
        if less(m) { a = m + 1 } else { b = m }
    }
    a
}

/// FNV-1a over the syllable ids, folded to `FILTER_BITS`.
fn key_hash(ids: &[u32]) -> usize {
    let mut h: u64 = 0xcbf29ce484222325;
    for &i in ids {
        h = (h ^ i as u64).wrapping_mul(0x100000001b3);
    }
    (h ^ (h >> 29)) as usize % FILTER_BITS
}

/// The words added by hand (`manual` rows of overlay-add.tsv) and the rerank-protect words (`Lexicon::with_protected`) as (word, reading):
/// the small model's rerank must not take one out of the n-gram's first choice (`tinylm::manual_mask`). Built where the lexicon is loaded
/// (`Lexicon::parse_with`, then `engine::load_lexicon_extra_mode` adds the protect rows), so the engine and the evaluation CLI share it.
/// A row whose word does not have one character per syllable is not kept (the lexicon guarantees it for the shipped rows).
/// `whole` holds the protect rows marked `whole` (docs/spec/decoder.md §7): protected only when the word is typed alone.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ManualSet {
    words: Vec<(Vec<char>, Vec<String>)>,
    whole: Vec<(Vec<char>, Vec<String>)>,
}

impl ManualSet {
    /// A set of (word, reading with `-` between the syllables) pairs; for tests.
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> ManualSet {
        let mut set = ManualSet::default();
        pairs.into_iter().for_each(|(w, r)| set.push(w, r));
        set
    }

    fn pair(word: &str, reading: &str) -> Option<(Vec<char>, Vec<String>)> {
        let chars: Vec<char> = word.chars().collect();
        let syls: Vec<String> = reading.split('-').map(String::from).collect();
        (chars.len() == syls.len()).then_some((chars, syls))
    }

    fn push(&mut self, word: &str, reading: &str) {
        self.words.extend(Self::pair(word, reading));
    }

    /// No word of either kind.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.whole.is_empty()
    }

    /// How many words of both kinds.
    pub fn len(&self) -> usize {
        self.words.len() + self.whole.len()
    }

    /// Whether `word` under `syls` is a row marked `whole`.
    pub fn has_whole(&self, word: &[char], syls: &[String]) -> bool {
        self.whole.iter().any(|(w, r)| w == word && r == syls)
    }

    /// Whether `word` is marked `whole` under any reading.
    pub(crate) fn has_whole_word(&self, word: impl Iterator<Item = char> + Clone) -> bool {
        self.whole.iter().any(|(w, _)| w.iter().copied().eq(word.clone()))
    }

    /// The (word, syllables) pairs protected wherever the first choice holds them (not the `whole` rows).
    pub fn iter(&self) -> impl Iterator<Item = (&[char], &[String])> {
        self.words.iter().map(|(w, r)| (w.as_slice(), r.as_slice()))
    }
}

/// One row of `data/lexicon/variant-order.tsv` (docs/spec/decoder.md §2.3): under `reading`, the lexicon score of `less` (the
/// spelling people type less) is at most that of `more` minus `VARIANT_GAP`. Mirrored by `load_variant_order` in reference/proto/ime.py.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantRow {
    pub reading: Vec<String>,
    pub less: String,
    pub more: String,
}

/// The gap the variant-order rows keep between the two spellings' scores.
pub const VARIANT_GAP: f64 = 0.01;

/// The parsed variant-order table. `parse` is as strict as the Python loader: 4 fields without surrounding whitespace, a (reading, less)
/// key only once, less != more, no `more` that is another row's `less` (no chains). That both spellings exist under the reading is
/// checked where the table meets a lexicon (`Lexicon::parse_with_variants`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VariantOrder {
    rows: Vec<(usize, VariantRow)>,
}

impl VariantOrder {
    /// `Err(BadVariantOrder { line })` names the first bad line (1-based).
    pub fn parse(text: &str) -> Result<VariantOrder, Error> {
        let mut rows: Vec<(usize, VariantRow)> = Vec::new();
        for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.is_empty() && !l.starts_with('#')) {
            let bad = Error::BadVariantOrder { line: i + 1 };
            let f: Vec<&str> = line.split('\t').collect();
            let [reading, less, more, source] = f[..] else { return Err(bad) };
            let edge = |s: &str| s.is_empty() || s.starts_with(lm::DEMOTE_EDGE) || s.ends_with(lm::DEMOTE_EDGE);
            if [reading, less, more, source].into_iter().any(edge) || less == more || rows.iter().any(|(_, r)| r.reading.join("-") == reading && r.less == less) {
                return Err(bad);
            }
            rows.push((i + 1, VariantRow { reading: reading.split('-').map(String::from).collect(), less: less.to_string(), more: more.to_string() }));
        }
        for (line, r) in &rows {
            if rows.iter().any(|(_, o)| o.less == r.more) {
                return Err(Error::BadVariantOrder { line: *line });
            }
        }
        Ok(VariantOrder { rows })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    key_off: u32,
    key_len: u32,
    start: u32,
}

#[derive(Clone, Copy, Debug)]
struct Ent {
    off: u32,
    len: u32,
    score: f64,
}

/// File-order row while parsing: an `Ent` plus where its reading ids sit in the key pool.
struct Raw {
    ent: Ent,
    key_off: u32,
    key_len: u32,
}

/// Where an overlay row comes from (`Builder::feed_overlay`, and the parts of a layer, `Lexicon::with_layer_parts`): only `Overlay`, `PackOov`
/// and `PackOther` rows count for `Lexicon::is_overlay_only`. `PackOov` is a row of an enabled `PACK_OOV` pack (the text `engine::read_packs_split`
/// reads first), `PackOther` one of any other pack.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayLayer {
    Overlay,
    Sandhi,
    Names,
    PackOov,
    PackOther,
    Extra,
}

const SRC_BASE: u8 = 1;
const SRC_OVL_PACK: u8 = 2;

/// Streaming lexicon builder: `feed_base` once, `feed_overlay` per layer in file order (each text can be dropped right after), then `finish`.
/// Feeding the layers one by one is the same as feeding their concatenation.
#[derive(Default)]
pub(crate) struct Builder {
    syl_ids: HashMap<String, u32>,
    syl_names: Vec<String>,
    key_pool: Vec<u32>,
    raw: Vec<Raw>,
    words: String,
    /// `SRC_*` flags of each row of `raw`.
    src: Vec<u8>,
    base_n: usize,
    /// Length of `words` after the base rows (`finish_base`): a row whose string starts below it is a base row (`Core::base_pool`).
    base_pool: u32,
    /// The base score error, reported first (`parse` returned it before reading any overlay row).
    bad_base: Option<Error>,
    /// A bad overlay row stops reading the overlay (later layers too) but is reported only if no earlier row is a duplicate.
    bad_row: Option<Error>,
    manual: ManualSet,
    /// The colloquial rows (reading, word, score, counts for `is_overlay_only`) in file order, put in after everything else (`finish`).
    colloq: Vec<(String, String, f64, bool)>,
}

impl Builder {
    fn push(&mut self, reading: &str, word: &str, score: f64, src: u8) {
        let key_off = self.key_pool.len() as u32;
        for s in reading.split('-') {
            let id = match self.syl_ids.get(s) {
                Some(&i) => i,
                None => {
                    let i = self.syl_names.len() as u32;
                    self.syl_names.push(s.to_string());
                    self.syl_ids.insert(s.to_string(), i);
                    i
                }
            };
            self.key_pool.push(id);
        }
        let ent = Ent { off: self.words.len() as u32, len: word.len() as u32, score };
        self.words.push_str(word);
        self.raw.push(Raw { ent, key_off, key_len: self.key_pool.len() as u32 - key_off });
        self.src.push(src);
    }

    pub(crate) fn feed_base_line(&mut self, line: &str) {
        if self.bad_base.is_some() || matches!(line.chars().next(), Some('#') | Some('_')) {
            return;
        }
        let mut it = line.split_whitespace();
        let (Some(reading), Some(word), Some(score), None) = (it.next(), it.next(), it.next(), it.next()) else {
            return;
        };
        if word.chars().count() != reading.split('-').count() {
            return;
        }
        // A score that is not a finite number (`parse` takes `NaN` and `inf`) is refused like any other bad score: the image check refuses
        // it too (docs/spec/lexicon-binary.md §4, invariant 16), and a NaN is no total order for the sorts below.
        let Some(score) = score.parse::<f64>().ok().filter(|s| s.is_finite()) else {
            self.bad_base = Some(Error::BadScore { token_len: score.chars().count() });
            return;
        };
        self.push(reading, word, score, SRC_BASE);
    }

    pub(crate) fn finish_base(&mut self) {
        self.base_n = self.raw.len();
        self.base_pool = self.words.len() as u32;
    }

    /// The rows of bopomola-data.txt (`reading word score`, whitespace separated; `#` / `_` lines, other field counts and rows without one
    /// syllable per character are skipped).
    pub(crate) fn feed_base(&mut self, text: &str) {
        for line in text.lines() {
            self.feed_base_line(line);
            if self.bad_base.is_some() {
                break;
            }
        }
        self.finish_base();
    }

    /// One row `reading\tword\tscore\ttag` of a layer; nothing once a bad base score or a bad overlay row has been seen.
    pub(crate) fn feed_overlay_line(&mut self, line: &str, layer: OverlayLayer) {
        if self.bad_base.is_some() || self.bad_row.is_some() {
            return;
        }
        let counts = matches!(layer, OverlayLayer::Overlay | OverlayLayer::PackOov | OverlayLayer::PackOther);
        // The rows carry `tone3::DELTA_NEUTRAL`; the evaluation CLI's `--neutral-delta` moves them with the constant (0.0 otherwise).
        let shift = tone3::DELTA_NEUTRAL - tone3::neutral_delta();
        match overlay_row(line) {
            Some((r, w, s, tag)) if tag == tone3::COLLOQ_TAG => self.colloq.push((r.to_string(), w.to_string(), s + shift, counts)),
            Some((r, w, s, tag)) => {
                self.push(r, w, s, if counts { SRC_OVL_PACK } else { 0 });
                if tag == MANUAL_TAG {
                    self.manual.push(w, r);
                }
            }
            None => self.bad_row = Some(Error::BadOverlayRow { line_len: line.chars().count() }),
        }
    }

    /// Overlay rows of one layer, appended in file order.
    pub(crate) fn feed_overlay(&mut self, text: &str, layer: OverlayLayer) {
        for line in text.lines() {
            self.feed_overlay_line(line, layer);
        }
    }
}

/// (reading, word, score, tag) of an overlay row. The pack text's cross-pack dedupe (`engine::read_packs_split`) parses with this too, so it and
/// the layer agree on what one row is.
pub(crate) fn overlay_row(line: &str) -> Option<(&str, &str, f64, &str)> {
    let mut it = line.split('\t');
    let (Some(r), Some(w), Some(s), Some(tag), None) = (it.next(), it.next(), it.next(), it.next(), it.next()) else {
        return None;
    };
    // A score that is not a finite number makes the row a bad row (as in `Builder::feed_base_line`).
    Some((r, w, s.parse::<f64>().ok().filter(|s| s.is_finite())?, tag))
}

/// The tag of the rows `ManualSet` collects (tools/build_overlay.py puts overlay-manual.tsv in with it).
pub(crate) const MANUAL_TAG: &str = "manual";

impl Lexicon {
    pub fn parse(text: &str) -> Result<Lexicon, Error> {
        Self::parse_with(text, None)
    }

    /// Parsed from one text in layers, each with the kind of its rows (which of them count for `is_overlay_only`): the lexicon the pack layer is
    /// compared with in the tests (`parse_with_variants` takes every overlay row as an `OverlayLayer::Overlay` row).
    #[doc(hidden)]
    pub fn parse_layers(base: &str, layers: &[(&str, OverlayLayer)], variants: Option<&VariantOrder>) -> Result<Lexicon, Error> {
        let mut b = Builder::default();
        b.feed_base(base);
        for &(text, layer) in layers {
            b.feed_overlay(text, layer);
        }
        b.finish(variants, apply_variant_order)
    }

    /// Base parse, then overlay rows `reading\tword\tscore\ttag` appended in file order, then one stable sort.
    pub fn parse_with(text: &str, overlay: Option<&str>) -> Result<Lexicon, Error> {
        Self::parse_with_variants(text, overlay, None)
    }

    /// `parse_with`, then the variant-order rows (docs/spec/decoder.md §2.3): before sorting, under each row's reading the score of
    /// `less` becomes min(its score, `more`'s score - `VARIANT_GAP`). A row naming a spelling the lexicon lacks under that reading is an error.
    pub fn parse_with_variants(text: &str, overlay: Option<&str>, variants: Option<&VariantOrder>) -> Result<Lexicon, Error> {
        Self::parse_applying(text, overlay, variants, apply_variant_order)
    }

    /// `parse_with_variants` with the variant-order step given, so a test can build the lexicon with the step as it was written before.
    fn parse_applying(text: &str, overlay: Option<&str>, variants: Option<&VariantOrder>, apply: ApplyVariants) -> Result<Lexicon, Error> {
        let mut b = Builder::default();
        b.feed_base(text);
        b.feed_overlay(overlay.unwrap_or(""), OverlayLayer::Overlay);
        b.finish(variants, apply)
    }
}

/// The variant-order step of `Builder::finish`: the rows of the table applied to the file-order rows (`raw`) in table order.
type ApplyVariants = fn(&mut [Raw], &str, &[u32], &HashMap<String, u32>, &[(usize, VariantRow)]) -> Result<(), Error>;

fn apply_variant_order(raw: &mut [Raw], words: &str, key_pool: &[u32], syl_ids: &HashMap<String, u32>, var_rows: &[(usize, VariantRow)]) -> Result<(), Error> {
    // One pass over the rows collects, per distinct reading a variant row names, the rows under it (file order); the rows are then
    // applied in table order, reading the scores as the earlier rows left them. (An unknown syllable is reported when its row's turn comes.)
    let var_ids: Vec<Option<Vec<u32>>> = var_rows.iter().map(|(_, v)| v.reading.iter().map(|s| syl_ids.get(s).copied()).collect()).collect();
    let mut bucket_of: HashMap<&[u32], usize> = HashMap::new();
    for ids in var_ids.iter().flatten() {
        let next = bucket_of.len();
        bucket_of.entry(ids.as_slice()).or_insert(next);
    }
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); bucket_of.len()];
    if !bucket_of.is_empty() {
        for (f, r) in raw.iter().enumerate() {
            if let Some(&bi) = bucket_of.get(&key_pool[r.key_off as usize..(r.key_off + r.key_len) as usize]) {
                buckets[bi].push(f);
            }
        }
    }
    for ((line, v), ids) in var_rows.iter().zip(&var_ids) {
        let bad = Error::BadVariantOrder { line: *line };
        let Some(ids) = ids else { return Err(bad) };
        let rows = &buckets[bucket_of[ids.as_slice()]];
        let at = |w: &str| -> Vec<usize> {
            rows.iter()
                .copied()
                .filter(|&f| {
                    let r = &raw[f];
                    r.ent.len as usize == w.len() && &words[r.ent.off as usize..(r.ent.off + r.ent.len) as usize] == w
                })
                .collect()
        };
        let (less, more) = (at(&v.less), at(&v.more));
        let top = more.iter().map(|&f| raw[f].ent.score).fold(f64::NEG_INFINITY, f64::max);
        if less.is_empty() || more.is_empty() {
            return Err(bad);
        }
        for f in less {
            raw[f].ent.score = raw[f].ent.score.min(top - VARIANT_GAP);
        }
    }
    Ok(())
}

/// The step as it was before the one-pass rewrite (every variant row scanned all rows twice), kept for the test that builds both ways.
#[cfg(test)]
fn apply_variant_order_scanning(raw: &mut [Raw], words: &str, key_pool: &[u32], syl_ids: &HashMap<String, u32>, var_rows: &[(usize, VariantRow)]) -> Result<(), Error> {
    let n = raw.len();
    for (line, v) in var_rows {
        let bad = Error::BadVariantOrder { line: *line };
        let ids: Vec<u32> = v.reading.iter().map(|s| syl_ids.get(s).copied().ok_or(bad.clone())).collect::<Result<_, _>>()?;
        let at = |w: &str| -> Vec<usize> {
            (0..n)
                .filter(|&f| {
                    let r = &raw[f];
                    r.ent.len as usize == w.len()
                        && &words[r.ent.off as usize..(r.ent.off + r.ent.len) as usize] == w
                        && key_pool[r.key_off as usize..(r.key_off + r.key_len) as usize] == ids[..]
                })
                .collect()
        };
        let (less, more) = (at(&v.less), at(&v.more));
        let top = more.iter().map(|&f| raw[f].ent.score).fold(f64::NEG_INFINITY, f64::max);
        if less.is_empty() || more.is_empty() {
            return Err(bad);
        }
        for f in less {
            raw[f].ent.score = raw[f].ent.score.min(top - VARIANT_GAP);
        }
    }
    Ok(())
}

impl Builder {
    pub(crate) fn finish(self, variants: Option<&VariantOrder>, apply: ApplyVariants) -> Result<Lexicon, Error> {
        let Builder { syl_ids, syl_names, key_pool, mut raw, words, src, base_n, base_pool, bad_base, bad_row, manual, colloq: colloq_rows } = self;
        if let Some(e) = bad_base {
            return Err(e);
        }
        let n = raw.len();
        // What the colloquial rows will add (the rows whose word has one character per syllable, the readings they sit under), so `ents`,
        // `words`, `fkeys` and `colloq` are allocated once at their final size instead of growing past it.
        let (colloq_ents, colloq_word_bytes, colloq_fkeys, colloq_readings) = {
            let (mut cnt, mut wbytes, mut fklen, mut rc) = (0usize, 0usize, 0usize, 0usize);
            let mut seen: HashSet<&str> = HashSet::new();
            for (r, w, _, _) in &colloq_rows {
                let klen = r.split('-').count();
                if w.chars().count() == klen {
                    cnt += 1;
                    wbytes += w.len();
                    if seen.insert(r.as_str()) {
                        rc += 1;
                        fklen += klen;
                    }
                }
            }
            (cnt, wbytes, fklen, rc)
        };
        // Variant order, on the file-order rows, before by_word and the per-reading sort read the scores.
        apply(&mut raw, &words, &key_pool, &syl_ids, variants.map_or(&[][..], |v| &v.rows[..]))?;
        let key = |f: u32| {
            let r = &raw[f as usize];
            &key_pool[r.key_off as usize..(r.key_off + r.key_len) as usize]
        };
        let word = |f: u32| {
            let e = &raw[f as usize].ent;
            &words[e.off as usize..(e.off + e.len) as usize]
        };
        // by_word: per distinct word, the first row in file order holding the maximum (strict `>` replaces).
        let mut widx: Vec<u32> = (0..n as u32).collect();
        widx.sort_by(|&a, &b| word(a).cmp(word(b)));
        let nw = (0..n).filter(|&i| i == 0 || word(widx[i]) != word(widx[i - 1])).count();
        let mut winners: Vec<u32> = Vec::with_capacity(nw);
        // Per distinct word (`by_word` index `wi`): the bit of `overlay_only` (some overlay or pack row, no base row) and of "has a base row".
        let mut overlay_bits = vec![0u64; nw / 64 + 1];
        let mut base_bits = vec![0u64; nw / 64 + 1];
        let mut i = 0;
        while i < n {
            let mut cur = widx[i];
            let mut flags = src[cur as usize];
            let mut j = i + 1;
            while j < n && word(widx[j]) == word(cur) {
                flags |= src[widx[j] as usize];
                if raw[widx[j] as usize].ent.score > raw[cur as usize].ent.score {
                    cur = widx[j];
                }
                j += 1;
            }
            let wi = winners.len();
            if flags & SRC_BASE != 0 {
                base_bits[wi >> 6] |= 1 << (wi & 63);
            } else if flags & SRC_OVL_PACK != 0 {
                overlay_bits[wi >> 6] |= 1 << (wi & 63);
            }
            winners.push(cur);
            i = j;
        }
        drop(widx);
        drop(src);

        // Group rows by reading (stable: file order kept inside a group).
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_by(|&a, &b| key(a).cmp(key(b)));
        let mut dup: Option<u32> = None;
        let (reading_count, main_fkeys) = {
            let (mut rc, mut fk) = (0usize, 0usize);
            for p in 0..n {
                if p == 0 || key(order[p]) != key(order[p - 1]) {
                    rc += 1;
                    fk += key(order[p]).len();
                }
            }
            (rc, fk)
        };
        let mut readings: Vec<Reading> = Vec::with_capacity(reading_count);
        let mut fkeys: Vec<u32> = Vec::with_capacity(main_fkeys + colloq_fkeys);
        let mut max_len = 0;
        let mut s = 0;
        while s < n {
            let mut e = s + 1;
            while e < n && key(order[e]) == key(order[s]) {
                e += 1;
            }
            // An overlay row repeating any earlier row of the same reading (base or overlay) is a duplicate.
            for p in s..e {
                let f = order[p];
                if f as usize >= base_n && (s..p).any(|q| word(order[q]) == word(f)) {
                    dup = Some(dup.map_or(f, |d| d.min(f)));
                    break;
                }
            }
            order[s..e].sort_by(|&a, &b| {
                raw[b as usize].ent.score.partial_cmp(&raw[a as usize].ent.score).unwrap_or(std::cmp::Ordering::Equal)
            });
            let k = key(order[s]);
            readings.push(Reading { key_off: fkeys.len() as u32, key_len: k.len() as u32, start: s as u32 });
            fkeys.extend_from_slice(k);
            max_len = max_len.max(k.len());
            s = e;
        }
        drop(key_pool);
        if let Some(f) = dup {
            return Err(Error::OverlayDuplicate { word_len: word(f).chars().count() });
        }
        if let Some(e) = bad_row {
            return Err(e);
        }
        if n == 0 {
            return Err(Error::EmptyLexicon);
        }
        let mut pos = vec![0u32; n];
        for (p, &f) in order.iter().enumerate() {
            pos[f as usize] = p as u32;
        }
        let by_word: Vec<u32> = winners.iter().map(|&f| pos[f as usize]).collect();
        drop(winners);
        drop(pos);
        let mut ents: Vec<Ent> = Vec::with_capacity(n + colloq_ents);
        ents.extend(order.iter().map(|&f| raw[f as usize].ent));
        drop(order);
        drop(raw);
        let main_ents = ents.len();
        overlay_bits.truncate(by_word.len() / 64 + 1);
        // The colloquial-tagged rows of overlay-add.tsv and the packs count for `overlay_only` too, unless the base has the word.
        let mut overlay_extra: Vec<Box<str>> = Vec::new();
        {
            let at = |p: u32| {
                let e = &ents[p as usize];
                &words[e.off as usize..(e.off + e.len) as usize]
            };
            for (_, w, _, _) in colloq_rows.iter().filter(|r| r.3) {
                match by_word.binary_search_by(|&p| at(p).cmp(w.as_str())) {
                    Ok(wi) => {
                        if base_bits[wi >> 6] >> (wi & 63) & 1 == 0 {
                            overlay_bits[wi >> 6] |= 1 << (wi & 63);
                        }
                    }
                    Err(_) => overlay_extra.push(w.as_str().into()),
                }
            }
        }
        drop(base_bits);
        overlay_extra.sort();
        overlay_extra.dedup();
        let (mut fkeys, mut words) = (fkeys, words);
        words.reserve_exact(colloq_word_bytes);
        // The colloquial rows: their own syllable numbers after the lexicon's, their readings sorted by key (file order kept under one), best score first.
        let mut colloq_syls: HashMap<String, u32> = HashMap::new();
        let mut rows: Vec<(Vec<u32>, Ent)> = Vec::with_capacity(colloq_ents);
        for (reading, word, score) in colloq_rows.iter().map(|(r, w, s, _)| (r.as_str(), w.as_str(), *s)) {
            let mut key = Vec::new();
            for s in reading.split('-') {
                let next = (syl_names.len() + colloq_syls.len()) as u32;
                key.push(syl_ids.get(s).copied().unwrap_or_else(|| *colloq_syls.entry(s.to_string()).or_insert(next)));
            }
            if word.chars().count() != key.len() {
                continue;
            }
            rows.push((key, Ent { off: words.len() as u32, len: word.len() as u32, score }));
            words.push_str(word);
        }
        drop(colloq_rows);
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.score.partial_cmp(&a.1.score).unwrap_or(std::cmp::Ordering::Equal)));
        let mut colloq: Vec<Reading> = Vec::with_capacity(colloq_readings);
        for (i, (key, ent)) in rows.iter().enumerate() {
            if i == 0 || rows[i - 1].0 != *key {
                colloq.push(Reading { key_off: fkeys.len() as u32, key_len: key.len() as u32, start: ents.len() as u32 });
                fkeys.extend_from_slice(key);
            }
            ents.push(*ent);
        }
        drop(rows);
        let mut core = CoreParts { max_len, syl_ids, syl_names, key_pool: fkeys, readings, ents, words, by_word, manual, variants: Vec::new(), colloq, colloq_syls, main_ents, overlay_bits, overlay_extra: overlay_extra.into_boxed_slice(), base_pool, digits: Default::default() };
        core.variants = variants.map_or(&[][..], |v| &v.rows[..]).iter().filter_map(|(_, v)| Some((core.find(&core.ids(&v.reading))?, v.clone()))).collect();
        Ok(Lexicon::over(Arc::new(Core::from_parts(core)?)))
    }
}

impl CoreParts {
    fn key_of(&self, r: &Reading) -> &[u32] {
        &self.key_pool[r.key_off as usize..(r.key_off + r.key_len) as usize]
    }
    fn ids(&self, syls: &[String]) -> Vec<u32> {
        syls.iter().map(|s| self.syl_ids.get(s).copied().unwrap_or(u32::MAX)).collect()
    }
    fn find(&self, ids: &[u32]) -> Option<usize> {
        self.readings.binary_search_by(|r| self.key_of(r).cmp(ids)).ok()
    }
}

impl Core {
    /// The core of `parts`, its tables written into one in-memory image (the text route; no file, no hash checked). The tables are consumed
    /// while the image is written (`encode_unhashed`). Text past a cap that `lexbin::decode` counts (or an image past `MAX_FILE`, `LexiconCap(Size)`
    /// from `container`) is an error. The text route never runs `Core::validate`: the invariants only it checks (a reading of over 64
    /// syllables, a syllable name over 32 bytes or with a control character) are enforced by `lexbin build` and by loading a file.
    fn from_parts(parts: CoreParts) -> Result<Core, Error> {
        let max_len = parts.max_len;
        let image = lexbin::encode_unhashed(parts, &lexbin::Meta::default());
        let mut core = lexbin::decode(CoreBytes::Owned(image.into_boxed_slice().into())).map_err(Error::LexiconCap)?;
        core.build_lookup_dirs_owned();
        debug_assert_eq!(core.max_len, max_len, "the decoded max_len is the builder's");
        Ok(core)
    }
    const BY_WORD_STRIDE: usize = 256;

    /// Build `first_syl_off` and `by_word_fence` when backed by `CoreBytes::Owned`.
    fn build_lookup_dirs_owned(&mut self) {
        let (fso, bwf) = match &self.bytes {
            CoreBytes::Owned(b) => self.compute_lookup_dirs(b),
            CoreBytes::Cached(_) => return,
        };
        self.first_syl_off = fso;
        self.by_word_fence = bwf;
    }

    /// Build tiny L1-resident directory arrays (`first_syl_off` ~5.7 KiB, `by_word_fence` ~12–16 KiB)
    /// over already-validated image bytes `b` so `Core::find` and `Core::word_index` narrow every
    /// binary search to 1–2 contiguous 4 KiB blocks instead of spanning the whole file.
    pub(crate) fn build_lookup_dirs(&mut self, b: &[u8]) {
        let (fso, bwf) = self.compute_lookup_dirs(b);
        self.first_syl_off = fso;
        self.by_word_fence = bwf;
    }

    fn compute_lookup_dirs(&self, b: &[u8]) -> (Box<[u32]>, Box<[u64]>) {
        // 1) `first_syl_off`: `first_syl_off[s]..first_syl_off[s + 1]` is the contiguous range of
        //    `SEG_READINGS` whose first syllable ID is `s`.
        let s = self.syl_names.len();
        let first_syl_off = if s > 0 && self.readings.n > 0 && self.readings.n <= u32::MAX as usize {
            let mut dir = vec![0u32; s + 1];
            let mut cur = 0usize;
            let mut prev_s0 = 0usize;
            let mut ok = true;
            for i in 0..self.readings.n {
                let r = reading_at(b, self.readings, i);
                if r.key_len == 0 || (r.key_off as usize).checked_add(r.key_len as usize).is_none_or(|e| e > self.key_pool.n) {
                    ok = false;
                    break;
                }
                let s0 = le32(b, self.key_pool.off + (r.key_off as usize) * 4) as usize;
                if s0 >= s || (i > 0 && s0 < prev_s0) {
                    ok = false;
                    break;
                }
                while cur <= s0 {
                    dir[cur] = i as u32;
                    cur += 1;
                }
                prev_s0 = s0;
            }
            if ok {
                while cur <= s {
                    dir[cur] = self.readings.n as u32;
                    cur += 1;
                }
                dir.into_boxed_slice()
            } else {
                Box::new([])
            }
        } else {
            Box::new([])
        };

        // 2) `by_word_fence`: right-zero-padded big-endian first 8 bytes of every 256th word in
        //    `SEG_BY_WORD`. Monotonicity requires no word in `words` to contain `0u8`.
        let nw = self.by_word.n;
        let words_slice = b.get(self.words.off..self.words.off + self.words.n);
        let by_word_fence = if nw > 0 && words_slice.is_some_and(|ws| !ws.contains(&0u8)) {
            let nf = nw.div_ceil(Self::BY_WORD_STRIDE);
            let mut fence = Vec::with_capacity(nf);
            let mut prev = 0u64;
            let mut ok = true;
            for k in 0..nf {
                let idx = k * Self::BY_WORD_STRIDE;
                let p = le32(b, self.by_word.off + idx * 4) as usize;
                if p >= self.ents.n {
                    ok = false;
                    break;
                }
                let at = self.ents.off + p * 16;
                let off = le32(b, at) as usize;
                let len = le32(b, at + 4) as usize;
                let Some(end) = off.checked_add(len) else {
                    ok = false;
                    break;
                };
                if end > self.words.n {
                    ok = false;
                    break;
                }
                let wbytes = &b[self.words.off + off..self.words.off + end];
                let f = be64_prefix(wbytes);
                if k > 0 && f < prev {
                    ok = false;
                    break;
                }
                prev = f;
                fence.push(f);
            }
            if ok { fence.into_boxed_slice() } else { Box::new([]) }
        } else {
            Box::new([])
        };
        (first_syl_off, by_word_fence)
    }

    /// Transient non-`Send`/non-`Sync` direct read-only view (`TempMapped` when `CoreBytes::Cached`,
    /// unmapped immediately on `Drop`) for one-shot startup/build sweeps (mirrors `Lm::startup_view`).
    pub(crate) fn startup_view(&self) -> CoreStartupView<'_> {
        let bytes = match &self.bytes {
            CoreBytes::Owned(b) => Some(CoreSliceOrTemp::Borrowed(b)),
            CoreBytes::Cached(bf) => crate::mmap::TempMapped::from_block_file(bf).map(CoreSliceOrTemp::Temp),
        };
        CoreStartupView { core: self, bytes }
    }
    /// Whether the image is backed by a `lexicon-core.sjlx` file (`lexicon: source=mmap`) rather than built from the text in memory.
    fn is_mapped(&self) -> bool {
        // Speed first keeps the file mapped (`OwnedBytes::Map`): backed by the file too.
        matches!(self.bytes, CoreBytes::Cached(_) | CoreBytes::Owned(OwnedBytes::Map(_)))
    }
    /// Whether the image is read on demand through `BlockFile`/`BlockCache` (no persistent `mmap` VMA).
    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        matches!(self.bytes, CoreBytes::Cached(_))
    }
    fn n_readings(&self) -> usize {
        self.readings.n
    }
    fn n_ents(&self) -> usize {
        self.ents.n
    }
    fn n_words(&self) -> usize {
        self.by_word.n
    }
    fn n_colloq(&self) -> usize {
        self.colloq.n
    }
    fn pool_len(&self) -> usize {
        self.words.n
    }
    #[inline]
    fn reading_in(&self, t: Tab, i: usize) -> Reading {
        match &self.bytes {
            CoreBytes::Owned(b) => reading_at(b, t, i),
            CoreBytes::Cached(bf) => reading_at_cached(bf, t, i),
        }
    }
    #[inline]
    fn reading(&self, i: usize) -> Reading {
        self.reading_in(self.readings, i)
    }
    #[inline]
    fn colloq_reading(&self, i: usize) -> Reading {
        self.reading_in(self.colloq, i)
    }
    #[inline]
    fn ent(&self, p: usize) -> Ent {
        match &self.bytes {
            CoreBytes::Owned(b) => {
                let at = self.ents.off + p * 16;
                Ent { off: le32(b, at), len: le32(b, at + 4), score: f64::from_bits(le64(b, at + 8)) }
            }
            CoreBytes::Cached(bf) => {
                if p >= self.ents.n {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                let at = p.checked_mul(16).and_then(|d| self.ents.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                let raw = bf.read_array::<16>(at);
                Ent {
                    off: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                    len: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
                    score: f64::from_bits(u64::from_le_bytes([raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]])),
                }
            }
        }
    }
    #[inline]
    fn by_word_at(&self, i: usize) -> u32 {
        match &self.bytes {
            CoreBytes::Owned(b) => le32(b, self.by_word.off + i * 4),
            CoreBytes::Cached(bf) => {
                if i >= self.by_word.n {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                let at = i.checked_mul(4).and_then(|d| self.by_word.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                bf.read_u32_le(at)
            }
        }
    }
    /// The string of the pool at (`off`, `len`), checked as UTF-8; fails closed with `IO_PANIC_MSG` on cached images.
    #[inline]
    fn pool_str(&self, off: u32, len: u32) -> WordBuf<'_> {
        match &self.bytes {
            CoreBytes::Owned(b) => {
                let (off, len) = (off as usize, len as usize);
                if off.checked_add(len).is_none_or(|end| end > self.words.n) {
                    return WordBuf::Borrowed("");
                }
                let slice = b.get(self.words.off + off..self.words.off + off + len).unwrap_or(&[]);
                WordBuf::Borrowed(std::str::from_utf8(slice).unwrap_or(""))
            }
            CoreBytes::Cached(bf) => read_word_buf_from_block_file(bf, self.words.off, self.words.n, off, len, lexbin::MAX_WORD_BYTES),
        }
    }
    #[inline]
    fn cmp_pool_bytes(&self, off: u32, len: u32, target: &[u8]) -> std::cmp::Ordering {
        match &self.bytes {
            CoreBytes::Owned(b) => {
                let (off, len) = (off as usize, len as usize);
                let slice = if off.checked_add(len).is_none_or(|end| end > self.words.n) {
                    &[][..]
                } else {
                    b.get(self.words.off + off..self.words.off + off + len).unwrap_or(&[])
                };
                slice.cmp(target)
            }
            CoreBytes::Cached(bf) => {
                let (off, len) = (off as usize, len as usize);
                let end = off.checked_add(len).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                if len > lexbin::MAX_WORD_BYTES || end > self.words.n {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                let abs = self.words.off.checked_add(off).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                bf.cmp_bytes_at(abs, len, target)
            }
        }
    }
    #[inline]
    fn cmp_word_bytes(&self, p: usize, target: &[u8]) -> std::cmp::Ordering {
        let e = self.ent(p);
        self.cmp_pool_bytes(e.off, e.len, target)
    }
    #[inline]
    fn word(&self, p: usize) -> WordBuf<'_> {
        let e = self.ent(p);
        self.pool_str(e.off, e.len)
    }
    /// The key of `r`, read in place from the image's key pool; fails closed on cached images.
    #[inline]
    fn key_of(&self, r: &Reading) -> KeyIds<'_> {
        match &self.bytes {
            CoreBytes::Owned(b) => key_at(b, self.key_pool, r),
            CoreBytes::Cached(bf) => key_at_cached(bf, self.key_pool, r),
        }
    }
    fn ids(&self, syls: &[String]) -> Vec<u32> {
        syls.iter().map(|s| self.syl_ids.get(s).copied().unwrap_or(u32::MAX)).collect()
    }
    fn find(&self, ids: &[u32]) -> Option<usize> {
        if ids.is_empty() {
            return None;
        }
        if !self.first_syl_off.is_empty() {
            let s0 = ids[0] as usize;
            if s0 >= self.syl_names.len() {
                return None;
            }
            let lo = self.first_syl_off[s0] as usize;
            let hi = self.first_syl_off[s0 + 1] as usize;
            return search_range(lo, hi, |i| self.key_of(&self.reading(i)).cmp_ids(ids)).ok();
        }
        search(self.readings.n, |i| self.key_of(&self.reading(i)).cmp_ids(ids)).ok()
    }
    #[inline]
    fn range_in_tab(&self, tab: Tab, r: usize, total_ents: usize) -> std::ops::Range<usize> {
        match &self.bytes {
            CoreBytes::Owned(b) => {
                let start = reading_at(b, tab, r).start as usize;
                let end = if r + 1 < tab.n { reading_at(b, tab, r + 1).start as usize } else { total_ents };
                start..end
            }
            CoreBytes::Cached(bf) => {
                if r >= tab.n {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                let (start, end) = if r + 1 < tab.n {
                    // Single 16-byte BlockCache read covers `r.start` (bytes 0..4) and `(r+1).start` (bytes 12..16).
                    let at = r
                        .checked_mul(12)
                        .and_then(|d| d.checked_add(8))
                        .and_then(|d| tab.off.checked_add(d))
                        .unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                    let raw = bf.read_array::<16>(at);
                    let s = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
                    let e = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
                    (s, e)
                } else {
                    let at = r
                        .checked_mul(12)
                        .and_then(|d| d.checked_add(8))
                        .and_then(|d| tab.off.checked_add(d))
                        .unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                    (bf.read_u32_le(at) as usize, total_ents)
                };
                if start > end || end > total_ents {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                start..end
            }
        }
    }
    fn range(&self, r: usize) -> std::ops::Range<usize> {
        self.range_in_tab(self.readings, r, self.main_ents)
    }
    /// The entry range of colloquial reading `i`.
    fn colloq_range_of(&self, i: usize) -> std::ops::Range<usize> {
        self.range_in_tab(self.colloq, i, self.ents.n)
    }
    /// The `by_word` index of `w`.
    fn word_index(&self, w: &str) -> Result<usize, usize> {
        let bytes = w.as_bytes();
        if !self.by_word_fence.is_empty() && !bytes.contains(&0u8) {
            let key = be64_prefix(bytes);
            let lo = self.by_word_fence.partition_point(|&f| f < key).saturating_sub(1) * Self::BY_WORD_STRIDE;
            let hi = (self.by_word_fence.partition_point(|&f| f <= key) * Self::BY_WORD_STRIDE).min(self.by_word.n);
            return search_range(lo, hi, |i| self.cmp_word_bytes(self.by_word_at(i) as usize, bytes));
        }
        search(self.by_word.n, |i| self.cmp_word_bytes(self.by_word_at(i) as usize, bytes))
    }
    fn winner(&self, w: &str) -> Option<usize> {
        self.word_index(w).ok().map(|i| self.by_word_at(i) as usize)
    }
    fn overlay_bit(&self, wi: usize) -> bool {
        match &self.bytes {
            CoreBytes::Owned(b) => le64(b, self.overlay_bits.off + wi / 64 * 8) >> (wi % 64) & 1 == 1,
            CoreBytes::Cached(bf) => {
                let word_idx = wi / 64;
                if word_idx >= self.overlay_bits.n {
                    panic!("{}", block_cache::IO_PANIC_MSG);
                }
                let at = word_idx.checked_mul(8).and_then(|d| self.overlay_bits.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                (bf.read_u64_le(at) >> (wi % 64)) & 1 == 1
            }
        }
    }
    /// Bulk scan of main readings for entries whose word is in `wanted`. Uses chunked `read_direct_exact_at`
    /// on `CoreBytes::Cached` (filtering by byte length before reading words) so `BlockCache` stays unpolluted (`SEC-3A-08`).
    fn scan_main_readings_for_words<'w>(
        &self,
        wanted: &HashSet<&'w str>,
        mut on_hit: impl FnMut(usize, usize, Ent, &'w str),
    ) {
        if wanted.is_empty() || self.readings.n == 0 || self.main_ents == 0 {
            return;
        }
        let mut min_len = usize::MAX;
        let mut max_len = 0usize;
        let mut len_mask = 0u64;
        let mut has_gt64 = false;
        for &w in wanted {
            let l = w.len();
            min_len = min_len.min(l);
            max_len = max_len.max(l);
            if l > 0 && l <= 64 {
                len_mask |= 1u64 << (l - 1);
            } else if l > 64 {
                has_gt64 = true;
            }
        }
        let len_may_match = |l: usize| -> bool {
            if l < min_len || l > max_len {
                return false;
            }
            if l == 0 {
                true
            } else if l <= 64 {
                (len_mask >> (l - 1)) & 1 == 1
            } else {
                has_gt64
            }
        };
        match &self.bytes {
            CoreBytes::Owned(_) => {
                for r in 0..self.readings.n {
                    for p in self.range(r) {
                        let e = self.ent(p);
                        if len_may_match(e.len as usize) {
                            let wbuf = self.pool_str(e.off, e.len);
                            if let Some(&w) = wanted.get(&*wbuf) {
                                on_hit(r, p, e, w);
                            }
                        }
                    }
                }
            }
            CoreBytes::Cached(bf) => {
                const R_CHUNK: usize = 512;
                const E_CHUNK: usize = 4096;
                let mut r_buf = vec![0u8; R_CHUNK * 12];
                let mut r_base = 0usize;
                let mut r_cnt = 0usize;
                let mut e_buf = vec![0u8; E_CHUNK * 16];
                let mut e_base = 0usize;
                let mut e_cnt = 0usize;
                let mut w_buf = [0u8; lexbin::MAX_WORD_BYTES];

                let mut read_r_start = |idx: usize| -> usize {
                    if idx >= self.readings.n {
                        panic!("{}", block_cache::IO_PANIC_MSG);
                    }
                    if idx < r_base || idx >= r_base + r_cnt {
                        r_base = idx;
                        r_cnt = (self.readings.n - r_base).min(R_CHUNK);
                        let off = r_base.checked_mul(12).and_then(|d| self.readings.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                        let bytes = r_cnt.checked_mul(12).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                        bf.read_direct_exact_at(off, &mut r_buf[..bytes]);
                    }
                    let local = (idx - r_base) * 12;
                    u32::from_le_bytes([r_buf[local + 8], r_buf[local + 9], r_buf[local + 10], r_buf[local + 11]]) as usize
                };

                let mut next_start = read_r_start(0);
                for r in 0..self.readings.n {
                    let start = next_start;
                    let end = if r + 1 < self.readings.n {
                        next_start = read_r_start(r + 1);
                        next_start
                    } else {
                        self.main_ents
                    };
                    if start > end || end > self.main_ents || end > self.ents.n {
                        panic!("{}", block_cache::IO_PANIC_MSG);
                    }
                    for p in start..end {
                        if p < e_base || p >= e_base + e_cnt {
                            e_base = p;
                            e_cnt = (self.main_ents - e_base).min(E_CHUNK);
                            let off = e_base.checked_mul(16).and_then(|d| self.ents.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                            let bytes = e_cnt.checked_mul(16).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                            bf.read_direct_exact_at(off, &mut e_buf[..bytes]);
                        }
                        let local = (p - e_base) * 16;
                        let e = Ent {
                            off: u32::from_le_bytes([e_buf[local], e_buf[local + 1], e_buf[local + 2], e_buf[local + 3]]),
                            len: u32::from_le_bytes([e_buf[local + 4], e_buf[local + 5], e_buf[local + 6], e_buf[local + 7]]),
                            score: f64::from_bits(u64::from_le_bytes([
                                e_buf[local + 8], e_buf[local + 9], e_buf[local + 10], e_buf[local + 11],
                                e_buf[local + 12], e_buf[local + 13], e_buf[local + 14], e_buf[local + 15],
                            ])),
                        };
                        let elen = e.len as usize;
                        if elen > lexbin::MAX_WORD_BYTES {
                            panic!("{}", block_cache::IO_PANIC_MSG);
                        }
                        if len_may_match(elen) {
                            let wend = (e.off as usize).checked_add(elen).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                            if wend > self.words.n {
                                panic!("{}", block_cache::IO_PANIC_MSG);
                            }
                            let abs = self.words.off.checked_add(e.off as usize).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                            bf.read_direct_exact_at(abs, &mut w_buf[..elen]);
                            let s = std::str::from_utf8(&w_buf[..elen]).unwrap_or_else(|_| panic!("{}", block_cache::IO_PANIC_MSG));
                            if let Some(&w) = wanted.get(s) {
                                on_hit(r, p, e, w);
                            }
                        }
                    }
                }
            }
        }
    }
    /// Whether a base row (a row of the first text, before any overlay) has `w`. The scan over the entries (a word whose winning row is an overlay
    /// row may still have a base row) is the rare path: it is taken for a word a pack and the core both have.
    fn in_base(&self, w: &str) -> bool {
        match self.winner(w) {
            None => false,
            Some(p) if self.ent(p).off < self.base_pool => true,
            Some(_) => match &self.bytes {
                CoreBytes::Owned(_) => (0..self.main_ents)
                    .map(|p| self.ent(p))
                    .any(|e| e.off < self.base_pool && e.len as usize == w.len() && self.cmp_pool_bytes(e.off, e.len, w.as_bytes()).is_eq()),
                CoreBytes::Cached(bf) => {
                    const E_CHUNK: usize = 4096;
                    let wlen = w.len();
                    if wlen > lexbin::MAX_WORD_BYTES {
                        return false;
                    }
                    let mut e_buf = vec![0u8; E_CHUNK * 16];
                    let mut w_buf = [0u8; lexbin::MAX_WORD_BYTES];
                    let mut p = 0usize;
                    while p < self.main_ents {
                        let cnt = (self.main_ents - p).min(E_CHUNK);
                        if p + cnt > self.ents.n {
                            panic!("{}", block_cache::IO_PANIC_MSG);
                        }
                        let off = p.checked_mul(16).and_then(|d| self.ents.off.checked_add(d)).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                        let bytes = cnt.checked_mul(16).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                        bf.read_direct_exact_at(off, &mut e_buf[..bytes]);
                        for i in 0..cnt {
                            let local = i * 16;
                            let eoff = u32::from_le_bytes([e_buf[local], e_buf[local + 1], e_buf[local + 2], e_buf[local + 3]]);
                            let elen = u32::from_le_bytes([e_buf[local + 4], e_buf[local + 5], e_buf[local + 6], e_buf[local + 7]]) as usize;
                            if eoff < self.base_pool && elen == wlen {
                                let wend = (eoff as usize).checked_add(elen).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                                if wend > self.words.n {
                                    panic!("{}", block_cache::IO_PANIC_MSG);
                                }
                                let abs = self.words.off.checked_add(eoff as usize).unwrap_or_else(|| panic!("{}", block_cache::IO_PANIC_MSG));
                                bf.read_direct_exact_at(abs, &mut w_buf[..elen]);
                                if &w_buf[..elen] == w.as_bytes() {
                                    return true;
                                }
                            }
                        }
                        p += cnt;
                    }
                    false
                }
            },
        }
    }
    /// `Lexicon::is_overlay_only` for the core alone.
    fn is_overlay_only(&self, w: &str) -> bool {
        match self.word_index(w) {
            Ok(wi) => self.overlay_bit(wi),
            Err(_) => self.overlay_extra.binary_search_by(|x| (**x).cmp(w)).is_ok(),
        }
    }
}

enum CoreSliceOrTemp<'a> {
    Borrowed(&'a [u8]),
    Temp(crate::mmap::TempMapped),
}

impl CoreSliceOrTemp<'_> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            CoreSliceOrTemp::Borrowed(s) => s,
            CoreSliceOrTemp::Temp(t) => t,
        }
    }
}

/// Non-`Send`, non-`Sync` transient direct view over `Core`'s backing bytes (`TempMapped` when
/// `CoreBytes::Cached`, unmapped immediately on `Drop`; falls back to `Core` methods if `TempMapped`
/// fails). Mirrors `LmStartupView`.
pub(crate) struct CoreStartupView<'a> {
    core: &'a Core,
    bytes: Option<CoreSliceOrTemp<'a>>,
}

impl<'a> CoreStartupView<'a> {
    #[inline]
    fn slice(&self) -> Option<&[u8]> {
        self.bytes.as_ref().map(CoreSliceOrTemp::as_slice)
    }
    #[inline]
    fn reading(&self, i: usize) -> Reading {
        match self.slice() {
            Some(b) => reading_at(b, self.core.readings, i),
            None => self.core.reading(i),
        }
    }
    #[inline]
    fn ent(&self, p: usize) -> Ent {
        match self.slice() {
            Some(b) => {
                let at = self.core.ents.off + p * 16;
                Ent { off: le32(b, at), len: le32(b, at + 4), score: f64::from_bits(le64(b, at + 8)) }
            }
            None => self.core.ent(p),
        }
    }
    #[inline]
    fn by_word_at(&self, i: usize) -> u32 {
        match self.slice() {
            Some(b) => le32(b, self.core.by_word.off + i * 4),
            None => self.core.by_word_at(i),
        }
    }
    #[inline]
    fn pool_str(&self, off: u32, len: u32) -> WordBuf<'_> {
        match self.slice() {
            Some(b) => {
                let (off, len) = (off as usize, len as usize);
                if off.checked_add(len).is_none_or(|end| end > self.core.words.n) {
                    return WordBuf::Borrowed("");
                }
                let slice = b.get(self.core.words.off + off..self.core.words.off + off + len).unwrap_or(&[]);
                WordBuf::Borrowed(std::str::from_utf8(slice).unwrap_or(""))
            }
            None => self.core.pool_str(off, len),
        }
    }
    #[inline]
    fn cmp_pool_bytes(&self, off: u32, len: u32, target: &[u8]) -> std::cmp::Ordering {
        match self.slice() {
            Some(b) => {
                let (off, len) = (off as usize, len as usize);
                let slice = if off.checked_add(len).is_none_or(|end| end > self.core.words.n) {
                    &[][..]
                } else {
                    b.get(self.core.words.off + off..self.core.words.off + off + len).unwrap_or(&[])
                };
                slice.cmp(target)
            }
            None => self.core.cmp_pool_bytes(off, len, target),
        }
    }
    #[inline]
    fn cmp_word_bytes(&self, p: usize, target: &[u8]) -> std::cmp::Ordering {
        let e = self.ent(p);
        self.cmp_pool_bytes(e.off, e.len, target)
    }
    #[inline]
    fn word(&self, p: usize) -> WordBuf<'_> {
        let e = self.ent(p);
        self.pool_str(e.off, e.len)
    }
    #[inline]
    fn key_of(&self, r: &Reading) -> KeyIds<'_> {
        match self.slice() {
            Some(b) => key_at(b, self.core.key_pool, r),
            None => self.core.key_of(r),
        }
    }
    #[inline]
    fn find(&self, ids: &[u32]) -> Option<usize> {
        if ids.is_empty() {
            return None;
        }
        if !self.core.first_syl_off.is_empty() {
            let s0 = ids[0] as usize;
            if s0 >= self.core.syl_names.len() {
                return None;
            }
            let lo = self.core.first_syl_off[s0] as usize;
            let hi = self.core.first_syl_off[s0 + 1] as usize;
            return search_range(lo, hi, |i| self.key_of(&self.reading(i)).cmp_ids(ids)).ok();
        }
        search(self.core.readings.n, |i| self.key_of(&self.reading(i)).cmp_ids(ids)).ok()
    }
    #[inline]
    fn range(&self, r: usize) -> std::ops::Range<usize> {
        match self.slice() {
            Some(b) => {
                let start = reading_at(b, self.core.readings, r).start as usize;
                let end = if r + 1 < self.core.readings.n { reading_at(b, self.core.readings, r + 1).start as usize } else { self.core.main_ents };
                start..end
            }
            None => self.core.range(r),
        }
    }
    #[inline]
    fn colloq_range_of(&self, i: usize) -> std::ops::Range<usize> {
        match self.slice() {
            Some(b) => {
                let start = reading_at(b, self.core.colloq, i).start as usize;
                let end = if i + 1 < self.core.colloq.n { reading_at(b, self.core.colloq, i + 1).start as usize } else { self.core.ents.n };
                start..end
            }
            None => self.core.colloq_range_of(i),
        }
    }
    #[inline]
    fn word_index(&self, w: &str) -> Result<usize, usize> {
        let bytes = w.as_bytes();
        if !self.core.by_word_fence.is_empty() && !bytes.contains(&0u8) {
            let key = be64_prefix(bytes);
            let lo = self.core.by_word_fence.partition_point(|&f| f < key).saturating_sub(1) * Core::BY_WORD_STRIDE;
            let hi = (self.core.by_word_fence.partition_point(|&f| f <= key) * Core::BY_WORD_STRIDE).min(self.core.by_word.n);
            return search_range(lo, hi, |i| self.cmp_word_bytes(self.by_word_at(i) as usize, bytes));
        }
        search(self.core.by_word.n, |i| self.cmp_word_bytes(self.by_word_at(i) as usize, bytes))
    }
    #[inline]
    fn winner(&self, w: &str) -> Option<usize> {
        self.word_index(w).ok().map(|i| self.by_word_at(i) as usize)
    }
    #[inline]
    fn overlay_bit(&self, wi: usize) -> bool {
        match self.slice() {
            Some(b) => le64(b, self.core.overlay_bits.off + wi / 64 * 8) >> (wi % 64) & 1 == 1,
            None => self.core.overlay_bit(wi),
        }
    }
    fn is_overlay_only(&self, w: &str) -> bool {
        match self.word_index(w) {
            Ok(wi) => self.overlay_bit(wi),
            Err(_) => self.core.overlay_extra.binary_search_by(|x| (**x).cmp(w)).is_ok(),
        }
    }
    fn in_base(&self, w: &str) -> bool {
        match self.slice() {
            Some(_) => match self.winner(w) {
                None => false,
                Some(p) if self.ent(p).off < self.core.base_pool => true,
                Some(_) => (0..self.core.main_ents)
                    .map(|p| self.ent(p))
                    .any(|e| e.off < self.core.base_pool && e.len as usize == w.len() && self.cmp_pool_bytes(e.off, e.len, w.as_bytes()).is_eq()),
            },
            None => self.core.in_base(w),
        }
    }
    fn scan_main_readings_for_words<'w>(
        &self,
        wanted: &HashSet<&'w str>,
        mut on_hit: impl FnMut(usize, usize, Ent, &'w str),
    ) {
        if self.slice().is_none() {
            self.core.scan_main_readings_for_words(wanted, on_hit);
            return;
        }
        if wanted.is_empty() || self.core.readings.n == 0 || self.core.main_ents == 0 {
            return;
        }
        let mut min_len = usize::MAX;
        let mut max_len = 0usize;
        let mut len_mask = 0u64;
        let mut has_gt64 = false;
        for &w in wanted {
            let l = w.len();
            min_len = min_len.min(l);
            max_len = max_len.max(l);
            if l > 0 && l <= 64 {
                len_mask |= 1u64 << (l - 1);
            } else if l > 64 {
                has_gt64 = true;
            }
        }
        for r in 0..self.core.readings.n {
            for p in self.range(r) {
                let e = self.ent(p);
                let l = e.len as usize;
                let may = l >= min_len && l <= max_len && (l == 0 || if l <= 64 { (len_mask >> (l - 1)) & 1 == 1 } else { has_gt64 });
                if may {
                    let wbuf = self.pool_str(e.off, e.len);
                    if let Some(&w) = wanted.get(&*wbuf) {
                        on_hit(r, p, e, w);
                    }
                }
            }
        }
    }
}

/// Non-`Send`, non-`Sync` transient direct view over a `Lexicon` (holding `CoreStartupView<'a>`).
pub(crate) struct LexStartupView<'a> {
    lex: &'a Lexicon,
    core: CoreStartupView<'a>,
    /// A transient mapping of the layer's image, so that a sweep at load fills no `BlockCache` slot; `None` when there is none to map.
    layer: Option<mmap::TempMapped>,
}

impl<'a> LexStartupView<'a> {
    /// The layer, its large tables read through this view.
    #[inline]
    fn lay(&self) -> Option<LayerView<'_>> {
        self.lex.layer.as_ref().map(|l| l.view_with(self.layer.as_deref()))
    }
    /// How many entries the layer holds.
    pub(crate) fn layer_len(&self) -> usize {
        self.lay().map_or(0, LayerView::n_ents)
    }
    /// The layer's entry `i` (file score; each reading best first).
    #[inline]
    pub(crate) fn layer_ent(&self, i: usize) -> Ent {
        self.lay().expect("a layer").ent(i)
    }
    /// The core position the layer's entry `i` copies (`u32::MAX`: a pack row).
    #[inline]
    pub(crate) fn layer_src(&self, i: usize) -> u32 {
        self.lay().expect("a layer").src(i)
    }
    /// Of the layer's entry `i` (`word`), what the cap needs of it: whether its word is a word of a layer row, and the `ROW_*` bits of that word.
    /// A copied core entry gets them only when a layer row has its string.
    pub(crate) fn layer_cap_class(&self, i: usize, word: &str) -> (bool, u8) {
        let l = self.lay().expect("a layer");
        if l.src(i) == u32::MAX { (true, l.flags(i)) } else { l.l.hit.get(word).map_or((false, 0), |&f| (true, f)) }
    }
    #[inline]
    pub(crate) fn lex(&self) -> &'a Lexicon {
        self.lex
    }
    #[inline]
    pub(crate) fn n_readings(&self) -> usize {
        self.lex.n_readings()
    }
    #[inline]
    pub(crate) fn reading_count(&self) -> usize {
        self.lex.reading_count()
    }
    #[inline]
    pub(crate) fn core_ents(&self) -> usize {
        self.lex.core_ents()
    }
    #[inline]
    pub(crate) fn core_word_count(&self) -> usize {
        self.lex.core_word_count()
    }
    #[inline]
    pub(crate) fn core_ent(&self, p: usize) -> Ent {
        self.core.ent(p)
    }
    #[inline]
    pub(crate) fn ent(&self, p: usize) -> Ent {
        let n = self.lex.core.n_ents();
        if p < n {
            self.core.ent(p)
        } else {
            self.lay().expect("a layer entry position").ent(p - n)
        }
    }
    #[inline]
    pub(crate) fn str_at(&self, off: u32, len: u32) -> WordBuf<'_> {
        if len == 0 {
            return WordBuf::Borrowed("");
        }
        let cw = self.lex.core.pool_len() as u32;
        if off < cw {
            self.core.pool_str(off, len)
        } else {
            self.lay().expect("a layer string offset").str_at(off - cw, len)
        }
    }
    #[inline]
    pub(crate) fn word(&self, p: usize) -> WordBuf<'_> {
        let e = self.ent(p);
        self.str_at(e.off, e.len)
    }
    #[inline]
    pub(crate) fn entry(&self, p: usize) -> (WordBuf<'_>, f64) {
        let e = self.ent(p);
        (self.str_at(e.off, e.len), e.score)
    }
    #[inline]
    pub(crate) fn key_of(&self, r: usize) -> KeyIds<'_> {
        let nr = self.lex.core.n_readings();
        if r < nr {
            self.core.key_of(&self.core.reading(r))
        } else {
            self.lay().expect("a layer reading").key(r - nr)
        }
    }
    #[inline]
    pub(crate) fn reading_syl_ids(&self, r: usize) -> KeyIds<'_> {
        self.key_of(r)
    }
    #[inline]
    pub(crate) fn range(&self, r: usize) -> std::ops::Range<usize> {
        let c = &self.lex.core;
        let of_layer = self.lay().and_then(|l| if r >= c.n_readings() { Some(l.own_range(r - c.n_readings())) } else { l.over_range(r) });
        of_layer.map_or_else(|| self.core.range(r), |x| c.n_ents() + x.start..c.n_ents() + x.end)
    }
    #[inline]
    pub(crate) fn colloq_ranges(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        (0..self.lex.core.n_colloq()).map(move |i| self.core.colloq_range_of(i))
    }
    #[inline]
    pub(crate) fn core_word_index(&self, w: &str) -> Result<usize, usize> {
        self.core.word_index(w)
    }
    #[inline]
    pub(crate) fn find_wix(&self, w: &str) -> Option<u32> {
        let c = &self.lex.core;
        if let Ok(i) = self.core.word_index(w) {
            return Some(i as u32);
        }
        self.lay()?.word_place(w, |p| self.word(p)).map(|i| (c.n_words() + i) as u32)
    }
    #[inline]
    pub(crate) fn word_by_wix(&self, wix: u32) -> WordBuf<'_> {
        let (c, wix) = (&self.lex.core, wix as usize);
        match self.lay() {
            Some(l) if wix >= c.n_words() => self.word(l.by_word(wix - c.n_words()) as usize),
            _ => self.core.word(self.core.by_word_at(wix) as usize),
        }
    }
    #[inline]
    pub(crate) fn find(&self, ids: &[u32]) -> Option<usize> {
        let c = &self.lex.core;
        if let Some(r) = self.core.find(ids) {
            return Some(r);
        }
        self.lay()?.find(ids).map(|i| c.n_readings() + i)
    }
    #[inline]
    pub(crate) fn winner(&self, w: &str) -> Option<usize> {
        match self.core.word_index(w) {
            Ok(i) => {
                let mine = self.lay().filter(|l| bit(&l.l.over_words, i)).and_then(|l| Some(l.by_word(l.word_place(w, |p| self.word(p))?)));
                Some(mine.unwrap_or_else(|| self.core.by_word_at(i)) as usize)
            }
            Err(_) => {
                let l = self.lay()?;
                l.word_place(w, |p| self.word(p)).map(|j| l.by_word(j) as usize)
            }
        }
    }
    #[inline]
    pub(crate) fn syllable_score(&self, syl: &str, word: &str) -> Option<f64> {
        let r = self.find(&[self.lex.syl_id(syl)?])?;
        for p in self.range(r) {
            let e = self.ent(p);
            if self.str_at(e.off, e.len).as_str() == word {
                return Some(e.score);
            }
        }
        None
    }
    #[inline]
    pub(crate) fn best_word_score(&self, word: &str) -> Option<f64> {
        self.winner(word).map(|p| self.ent(p).score)
    }
    /// `Lexicon::has` for the rows a load checks (rerank-protect.tsv, demote.tsv).
    pub(crate) fn has(&self, key: &[String], word: &str) -> bool {
        self.find(&self.lex.ids(key)).is_some_and(|r| self.range(r).any(|p| self.word(p) == word))
    }
    /// `Lexicon::has_word`, for the same rows.
    pub(crate) fn has_word(&self, word: &str) -> bool {
        self.winner(word).is_some()
    }
    pub(crate) fn single_readings(&self) -> Vec<(u32, std::ops::Range<usize>)> {
        let c = &self.lex.core;
        let mut out = Vec::new();
        if !c.first_syl_off.is_empty() {
            for s in 0..c.syl_names.len() {
                let lo = c.first_syl_off[s] as usize;
                let hi = c.first_syl_off[s + 1] as usize;
                if lo < hi && self.core.reading(lo).key_len == 1 {
                    out.push((s as u32, self.range(lo)));
                }
            }
            for r in c.n_readings()..self.lex.n_readings() {
                let k = self.key_of(r);
                if k.len() == 1 {
                    if let Some(s) = k.first() {
                        out.push((s, self.range(r)));
                    }
                }
            }
        } else {
            for r in 0..self.lex.n_readings() {
                let k = self.key_of(r);
                if k.len() == 1 {
                    if let Some(s) = k.first() {
                        out.push((s, self.range(r)));
                    }
                }
            }
        }
        out
    }
}

fn bit(bits: &[u64], p: usize) -> bool {
    bits[p / 64] >> (p % 64) & 1 == 1
}

impl Lexicon {
    /// The lexicon of a core alone (no layer).
    pub(crate) fn over(core: Arc<Core>) -> Lexicon {
        Lexicon {
            id: NEXT_LEXICON_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            max_len: core.max_len,
            manual: Arc::new(core.manual.clone()),
            core,
            layer: None,
            tol: OnceLock::new(),
            vertical: OnceLock::new(),
            toneless: Mutex::default(),
            #[cfg(test)]
            table_builds: Default::default(),
        }
    }

    /// The lexicon of this one's core with the layer `layer`, the longest reading of both being `max_len` syllables (`packimg`, which has checked them
    /// against the core).
    fn with_checked_layer(&self, layer: Layer, max_len: usize) -> Lexicon {
        Lexicon { max_len, layer: Some(layer), ..Lexicon::over(self.core.clone()) }
    }

    /// The image this lexicon's layer is read from; `None` without a layer or for one made from the packs' files.
    pub(crate) fn pack_image(&self) -> Option<&Arc<packimg::PackImage>> {
        match &self.layer.as_ref()?.big {
            LayerBig::Image(m) => Some(&m.pack),
            LayerBig::Built(_) => None,
        }
    }

    /// Unique instance identity of this lexicon (used by `PatternIndex` to reject lookups against another lexicon).
    #[inline]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// This lexicon without its layer (the same core, shared; no rerank-protect rows).
    pub fn core_view(&self) -> Lexicon {
        Lexicon::over(self.core.clone())
    }

    /// Whether `other` is built on the same core (the same allocation).
    pub fn same_core(&self, other: &Lexicon) -> bool {
        Arc::ptr_eq(&self.core, &other.core)
    }

    /// This lexicon's core with the rows of `text` over it as a layer (the enabled packs' rows, then the evaluation-only extra rows: the
    /// text that follows names-add.tsv when the lexicon is parsed from one text). Any layer `self` has is left out; an empty `text` gives the
    /// core alone. The result reads exactly as `parse_with_variants` on the core's text followed by `text` does, errors included
    /// (`OverlayDuplicate` before `BadOverlayRow`). The rerank-protect rows are not carried over (`with_protected` runs on the result).
    pub fn with_layer(&self, text: &str) -> Result<Lexicon, Error> {
        self.with_layer_exempt(text, 0)
    }

    /// `with_layer`, where the first `exempt` bytes of `text` are the rows of the packs the cap exempts (`engine::PACK_OOV`, read first): the
    /// layer remembers which words those are and which are forced, so the capped lexicon and the colloquial word set are built from the
    /// layer alone and nobody keeps the text. Every row of `text` is a pack row.
    pub fn with_layer_exempt(&self, text: &str, exempt: usize) -> Result<Lexicon, Error> {
        // `line` is a slice of `text`, so its address gives its offset.
        let mut b = LayerBuilder::new(self);
        for l in text.lines() {
            let kind = if (l.as_ptr() as usize - text.as_ptr() as usize) < exempt { OverlayLayer::PackOov } else { OverlayLayer::PackOther };
            b.feed(l, kind)?;
        }
        b.finish()
    }

    /// The layer of the texts of `parts`, in this order, each with the kind of its rows (`PackOov`, `PackOther`, and `Extra` for the evaluation
    /// CLI's `--extra-overlay` rows, which are overlay words to the cap but not pack rows).
    pub(crate) fn with_layer_parts(&self, parts: &[(&str, OverlayLayer)]) -> Result<Lexicon, Error> {
        let mut b = LayerBuilder::new(self);
        for &(t, k) in parts {
            for l in t.lines() {
                b.feed(l, k)?;
            }
        }
        b.finish()
    }

    /// Streaming builder for a layer over `self` (used by `engine` to feed pack files line by line without holding concatenated pack text).
    pub(crate) fn layer_builder(&self) -> LayerBuilder<'_> {
        LayerBuilder::new(self)
    }
}

/// Incremental builder for a lexicon layer (`Lexicon::with_layer_exempt`, `with_layer_parts`, and the engine's streaming pack loader).
/// Preserves exact `OverlayDuplicate`-before-`BadOverlayRow` precedence, immediate `LayerColloqRow { row }` (1-based), and 0-row `core_view()`.
pub(crate) struct LayerBuilder<'a> {
    lex: &'a Lexicon,
    at: usize,
    layer: Option<(Layer, LayerTables)>,
    rows: Vec<(u32, u32, Ent)>,
    keys: Vec<u32>,
    row_flags: Vec<u8>,
    bad_row: Option<Error>,
    manual: Option<ManualSet>,
    new_names: Vec<String>,
}

impl<'a> LayerBuilder<'a> {
    fn new(lex: &'a Lexicon) -> LayerBuilder<'a> {
        LayerBuilder { lex, at: 0, layer: None, rows: Vec::new(), keys: Vec::new(), row_flags: Vec::new(), bad_row: None, manual: None, new_names: Vec::new() }
    }

    pub(crate) fn feed(&mut self, line: &str, kind: OverlayLayer) -> Result<(), Error> {
        let at = self.at;
        self.at += 1;
        if self.bad_row.is_some() {
            return Ok(());
        }
        let core = &self.lex.core;
        let cw = core.pool_len() as u32;
        let (l, t) = self.layer.get_or_insert_with(|| {
            let l = Layer {
                syl_ids: HashMap::new(),
                syl_names: Vec::new(),
                big: LayerBig::Built(LayerTables::default()),
                over: Vec::new(),
                over_bits: vec![0; core.n_readings().div_ceil(64)],
                overlay_bits: Vec::new(),
                pack_bits: Vec::new(),
                hit: HashMap::new(),
                single: false,
                over_words: vec![0; core.n_words().div_ceil(64)],
                filter: vec![0; FILTER_BITS / 64],
            };
            (l, LayerTables::default())
        });
        let Some((r, w, score, tag)) = overlay_row(line) else {
            self.bad_row = Some(Error::BadOverlayRow { line_len: line.chars().count() });
            return Ok(());
        };
        // A colloquial row (docs/spec/lexicon-and-packs.md §1.5) belongs to the core: the layer does not hold them.
        if tag == tone3::COLLOQ_TAG {
            return Err(Error::LayerColloqRow { row: at + 1 });
        }
        let key_off = self.keys.len() as u32;
        for syl in r.split('-') {
            let id = match core.syl_ids.get(syl).or_else(|| l.syl_ids.get(syl)) {
                Some(&i) => i,
                None => {
                    let i = (core.syl_names.len() + self.new_names.len()) as u32;
                    l.syl_ids.insert(syl.to_string(), i);
                    self.new_names.push(syl.to_string());
                    i
                }
            };
            self.keys.push(id);
        }
        let off = cw + t.words.len() as u32;
        let len = w.len() as u32;
        self.rows.push((key_off, self.keys.len() as u32 - key_off, Ent { off, len, score }));
        let rf = match kind {
            OverlayLayer::PackOov => ROW_PACK | ROW_EXEMPT | if tag == lm::PACK_OOV_TAG { ROW_FORCED } else { 0 },
            OverlayLayer::PackOther => ROW_PACK,
            _ => {
                t.extra_entries.push((off, len));
                0
            }
        };
        self.row_flags.push(rf);
        l.single |= self.keys.len() as u32 - key_off == 1;
        t.words.push_str(w);
        if tag == MANUAL_TAG {
            self.manual.get_or_insert_with(|| core.manual.clone()).push(w, r);
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Lexicon, Error> {
        let Some((mut l, mut t)) = self.layer else {
            return Ok(self.lex.core_view());
        };
        let core = &self.lex.core;
        let cv = core.startup_view();
        let (n, cw) = (core.n_ents(), core.pool_len() as u32);
        let (rows, keys, row_flags, bad_row, new_names) = (self.rows, self.keys, self.row_flags, self.bad_row, self.new_names);
        let manual = self.manual.unwrap_or_else(|| core.manual.clone());
        let key = |i: u32| {
            let r = &rows[i as usize];
            &keys[r.0 as usize..(r.0 + r.1) as usize]
        };
        let lwords = std::mem::take(&mut t.words);
        let lword_at = |e: &Ent| -> &str {
            if e.len == 0 { "" } else { &lwords[(e.off - cw) as usize..(e.off - cw + e.len) as usize] }
        };
        let str_at = |e: &Ent| -> WordBuf<'_> {
            if e.off < cw || e.len == 0 {
                cv.pool_str(e.off, e.len)
            } else {
                WordBuf::Borrowed(&lwords[(e.off - cw) as usize..(e.off - cw + e.len) as usize])
            }
        };
        // Rows grouped by reading (stable: file order inside a group); a group is a core reading the layer replaces, or a reading of its own.
        let mut order: Vec<u32> = (0..rows.len() as u32).collect();
        order.sort_by(|&a, &b| key(a).cmp(key(b)));
        let mut over: std::collections::BTreeMap<usize, Vec<u32>> = std::collections::BTreeMap::new();
        let mut fresh: Vec<&[u32]> = Vec::new();
        // The groups come in the order of the core's readings, so each is looked for from where the last one was found (`gallop`).
        let (mut s, mut rp) = (0, 0);
        while s < order.len() {
            let mut e = s + 1;
            while e < order.len() && key(order[e]) == key(order[s]) {
                e += 1;
            }
            let k = key(order[s]);
            rp = gallop(rp, core.n_readings(), |i| cv.key_of(&cv.reading(i)).cmp_ids(k).is_lt());
            if rp < core.n_readings() && cv.key_of(&cv.reading(rp)).cmp_ids(k).is_eq() {
                over.insert(rp, order[s..e].to_vec());
            } else {
                fresh.push(&order[s..e]);
            }
            s = e;
        }
        // The rows by word (stable: file order inside a word), as runs of one word each; the core's by_word is walked alongside.
        let word = |i: u32| lword_at(&rows[i as usize].2);
        let mut by_w: Vec<u32> = (0..rows.len() as u32).collect();
        by_w.sort_by(|&a, &b| word(a).cmp(word(b)));
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut s = 0;
        while s < by_w.len() {
            let mut e = s + 1;
            while e < by_w.len() && word(by_w[e]) == word(by_w[s]) {
                e += 1;
            }
            runs.push((s, e));
            s = e;
        }
        // A pack word the core has too: the cap goes by string, so every core reading that holds it is the layer's as well (docs/spec/lexicon-and-packs.md §1.4).
        let mut hit: HashSet<&str> = HashSet::new();
        let mut wp = 0;
        for &(s, _) in &runs {
            let w = word(by_w[s]);
            wp = gallop(wp, core.n_words(), |i| cv.cmp_word_bytes(cv.by_word_at(i) as usize, w.as_bytes()).is_lt());
            if wp < core.n_words() && cv.cmp_word_bytes(cv.by_word_at(wp) as usize, w.as_bytes()).is_eq() {
                hit.insert(w);
            }
        }
        if !hit.is_empty() {
            cv.scan_main_readings_for_words(&hit, |r, _, _, _| {
                over.entry(r).or_default();
            });
        }
        // The first pack row (file order) that repeats an earlier row of its reading.
        let mut dup: Option<u32> = None;
        let mut row_pos = vec![0u32; rows.len()];
        let by_score = |a: &(Ent, u32, u32), b: &(Ent, u32, u32)| b.0.score.partial_cmp(&a.0.score).unwrap_or(std::cmp::Ordering::Equal);
        // One reading's rows in file order, (entry, core position or MAX, row or MAX): checked for a repeat, then the stable sort the lexicon gives
        // every reading. The variant-order step has nothing to redo: both spellings of a row are core rows of its reading, and a layer row with
        // the same (reading, word) is a repeat, so the core's scores stand.
        let mut put = |t: &mut LayerTables, mut list: Vec<(Ent, u32, u32)>, dup: &mut Option<u32>| {
            for q in 0..list.len() {
                let f = list[q].2;
                if f != u32::MAX && list[..q].iter().any(|x| str_at(&x.0) == str_at(&list[q].0)) {
                    *dup = Some(dup.map_or(f, |d| d.min(f)));
                    break;
                }
            }
            list.sort_by(by_score);
            for (e, src, row) in list {
                if row != u32::MAX {
                    row_pos[row as usize] = (n + t.ents.len()) as u32;
                }
                t.ents.push(e);
                t.src.push(src);
            }
        };
        for (&r, packed) in &over {
            let mut list: Vec<(Ent, u32, u32)> = cv.range(r).map(|p| (cv.ent(p), p as u32, u32::MAX)).collect();
            // Back to file order (the pool grows in file order), what the one-text parse sorts from. The entries are already best first, so
            // only a score that is not a number can make the stable sort below answer differently without this.
            list.sort_by_key(|x| x.0.off);
            list.extend(packed.iter().map(|&i| (rows[i as usize].2, u32::MAX, i)));
            let start = t.ents.len() as u32;
            put(&mut t, list, &mut dup);
            l.over.push((r as u32, start, t.ents.len() as u32 - start));
            l.over_bits[r / 64] |= 1 << (r % 64);
        }
        let mut max_len = core.max_len;
        for g in fresh {
            let k = key(g[0]);
            t.readings.push(Reading { key_off: t.key_pool.len() as u32, key_len: k.len() as u32, start: t.ents.len() as u32 });
            t.key_pool.extend(k.iter().map(|i| i.to_le_bytes()));
            let h = key_hash(k);
            l.filter[h / 64] |= 1 << (h % 64);
            max_len = max_len.max(k.len());
            put(&mut t, g.iter().map(|&i| (rows[i as usize].2, u32::MAX, i)).collect(), &mut dup);
        }
        drop(put);
        if let Some(f) = dup {
            return Err(Error::OverlayDuplicate { word_len: str_at(&rows[f as usize].2).chars().count() });
        }
        if let Some(e) = bad_row {
            return Err(e);
        }
        // The cap's bits per word (every row of a word carries them), and by_word. A word the core has too is worked out over all its entries;
        // any other pack word over its own rows (the first maximum in file order); a copied core winner keeps winning from its new position.
        t.flags = vec![0; t.ents.len()];
        let score_of = |i: u32| t.ents[row_pos[i as usize] as usize - n].score;
        let mut pack_winners: Vec<u32> = Vec::new(); // in word order, as the runs are
        for &(s, e) in &runs {
            let (w, f) = (word(by_w[s]), by_w[s..e].iter().fold(0, |f, &i| f | row_flags[i as usize]));
            by_w[s..e].iter().for_each(|&i| t.flags[row_pos[i as usize] as usize - n] = f);
            if hit.contains(w) {
                l.hit.insert(w.to_string(), f);
            } else {
                let best = by_w[s + 1..e].iter().fold(by_w[s], |b, &i| if score_of(i) > score_of(b) { i } else { b });
                pack_winners.push(row_pos[best as usize]);
            }
        }
        let redo = hit;
        // The core's words the layer's table answers for: a copied core winner, or a word of both parts. Each has its bit in `over_words`
        // (set for every copied entry's word: `winner` falls back to the core's table when the layer has no row for it).
        let mut others: Vec<u32> = Vec::new();
        let mut over_words = std::mem::take(&mut l.over_words);
        for (i, &src) in t.src.iter().enumerate().filter(|(_, &s)| s != u32::MAX) {
            let w = cv.word(src as usize);
            let at = cv.word_index(&w).expect("a core entry's word");
            over_words[at / 64] |= 1 << (at % 64);
            if cv.by_word_at(at) == src && !redo.contains(&*w) {
                others.push((n + i) as u32);
            }
        }
        for w in &redo {
            let at = cv.word_index(w).expect("a word of both parts");
            over_words[at / 64] |= 1 << (at % 64);
        }
        l.over_words = over_words;
        if !redo.is_empty() {
            // (pool offset, score, position): the first maximum in file order wins.
            let mut all: HashMap<&str, Vec<(u32, f64, u32)>> = HashMap::new();
            cv.scan_main_readings_for_words(&redo, |r, p, e, w| {
                if !bit(&l.over_bits, r) {
                    all.entry(w).or_default().push((e.off, e.score, p as u32));
                }
            });
            for (i, e) in t.ents.iter().enumerate() {
                if let Some(&w) = redo.get(&*str_at(e)) {
                    all.entry(w).or_default().push((e.off, e.score, (n + i) as u32));
                }
            }
            for v in all.values_mut() {
                v.sort_by_key(|x| x.0);
                let mut cur = v[0];
                for x in &v[1..] {
                    if x.1 > cur.1 {
                        cur = *x;
                    }
                }
                others.push(cur.2);
            }
        }
        // One table sorted by word: the pack words' winners are in order already, the others are few; no word is in both lists.
        let at = |p: u32| if (p as usize) < n { cv.word(p as usize) } else { str_at(&t.ents[p as usize - n]) };
        others.sort_by(|&a, &b| at(a).cmp(&at(b)));
        let mut winners: Vec<u32> = Vec::with_capacity(pack_winners.len() + others.len());
        let (mut a, mut b) = (pack_winners.iter().copied().peekable(), others.iter().copied().peekable());
        while let (Some(&x), Some(&y)) = (a.peek(), b.peek()) {
            winners.push(if at(x) < at(y) { a.next() } else { b.next() }.unwrap());
        }
        winners.extend(a);
        winners.extend(b);
        // `is_overlay_only` of each word of the table (the colloquial term's k): a word with a pack row counts unless the core has a base row of it;
        // any other word (a copy of a core winner, or a word of `--extra-overlay` rows alone) is as the core has it.
        let mut obits = vec![0u64; winners.len() / 64 + 1];
        let mut pbits = vec![0u64; winners.len() / 64 + 1];
        for (j, &p) in winners.iter().enumerate() {
            let w = at(p);
            let f = if p as usize >= n && t.src[p as usize - n] == u32::MAX { t.flags[p as usize - n] } else { l.hit.get(&*w).copied().unwrap_or(0) };
            if f & ROW_PACK != 0 {
                pbits[j / 64] |= 1 << (j % 64);
            }
            if if f & ROW_PACK != 0 { !cv.in_base(&w) } else { cv.is_overlay_only(&w) } {
                obits[j / 64] |= 1 << (j % 64);
            }
        }
        drop(cv);
        l.overlay_bits = obits;
        l.pack_bits = pbits;
        t.by_word = winners;
        t.words = lwords;
        if !new_names.is_empty() {
            l.syl_names = core.syl_names.iter().cloned().chain(new_names).collect();
        }
        // H4: release doubling slack on all immutable layer buffers.
        t.ents.shrink_to_fit();
        t.src.shrink_to_fit();
        t.words.shrink_to_fit();
        t.readings.shrink_to_fit();
        t.key_pool.shrink_to_fit();
        l.over.shrink_to_fit();
        t.by_word.shrink_to_fit();
        t.flags.shrink_to_fit();
        t.extra_entries.sort_unstable();
        t.extra_entries.shrink_to_fit();
        l.hit.shrink_to_fit();
        l.syl_names.shrink_to_fit();
        l.syl_ids.shrink_to_fit();
        l.big = LayerBig::Built(t);
        Ok(Lexicon {
            id: NEXT_LEXICON_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            max_len,
            core: self.lex.core.clone(),
            layer: Some(l),
            manual: Arc::new(manual),
            tol: OnceLock::new(),
            vertical: OnceLock::new(),
            toneless: Mutex::default(),
            #[cfg(test)]
            table_builds: Default::default(),
        })
    }
}

impl Lexicon {
    /// How many entries the layer holds (0 without one), and of them how many are copies of core entries.
    pub fn layer_stats(&self) -> (usize, usize, usize, usize) {
        self.lay().map_or((0, 0, 0, 0), |l| (l.n_ents(), (0..l.n_ents()).filter(|&q| l.src(q) != u32::MAX).count(), l.l.over.len(), l.n_readings()))
    }

    /// The variant-order rows this lexicon was built with (empty without a table).
    pub fn variant_rows(&self) -> impl Iterator<Item = &VariantRow> {
        self.core.variants.iter().map(|(_, v)| v)
    }

    /// The variant-order rows with their reading index.
    pub(crate) fn variants(&self) -> &[(usize, VariantRow)] {
        &self.core.variants
    }

    /// The `manual` words of the overlay this lexicon was built with, plus the rerank-protect words `with_protected` added (empty without
    /// either).
    pub fn manual(&self) -> &Arc<ManualSet> {
        &self.manual
    }

    /// The rerank-protect rows (`data/lexicon/rerank-protect.tsv`, docs/spec/lexicon-and-packs.md §2.12) join the set `manual()` returns,
    /// so the rerank mask (`tinylm::manual_mask`) protects them like the manual words; no score and no entry changes, and a base word is
    /// allowed. Rows are `word<TAB>reading<TAB>note` with the syllables space-separated, and an optional fourth field `whole` (protected only when
    /// the word is typed alone, `tinylm::manual_mask_at`); `#` lines and blank lines are skipped. A row that is not these fields, not all Han characters, not one character per syllable, or whose (reading, word) is in no layer of this lexicon is
    /// an error naming the line: a mistyped protect word must not quietly protect nothing.
    pub fn with_protected(mut self, text: &str) -> Result<Lexicon, String> {
        let lv = self.startup_view();
        let mut rows = Vec::new();
        for (i, l) in text.lines().enumerate() {
            if l.trim().is_empty() || l.starts_with('#') {
                continue;
            }
            let n = i + 1;
            let f: Vec<&str> = l.split('\t').collect();
            let (w, reading, whole) = match f[..] {
                [w, reading, _] => (w, reading, false),
                [w, reading, _, "whole"] => (w, reading, true),
                _ => return Err(format!("line {n}: expected word<TAB>reading<TAB>note, or a fourth field `whole`")),
            };
            let syls: Syls = reading.split(' ').filter(|s| !s.is_empty()).map(String::from).collect();
            if w.is_empty() || !w.chars().all(learn::is_han) {
                return Err(format!("line {n}: the word is not all Han characters"));
            }
            if w.chars().count() != syls.len() {
                return Err(format!("line {n}: the word's length differs from its syllable count"));
            }
            if !lv.has(&syls, w) {
                return Err(format!("line {n}: the lexicon has no entry for this word under this reading"));
            }
            rows.push((w.to_string(), syls.join("-"), whole));
        }
        drop(lv);
        let manual = Arc::make_mut(&mut self.manual);
        for (w, r, whole) in &rows {
            if *whole {
                manual.whole.extend(ManualSet::pair(w, r));
            } else {
                manual.push(w, r);
            }
        }
        Ok(self)
    }

    // The seam between the core and the layer: everything below reads the lexicon through these.

    /// How many entry positions the core has: positions from here on are the layer's.
    pub(crate) fn core_ents(&self) -> usize {
        self.core.n_ents()
    }
    #[inline]
    fn lay(&self) -> Option<LayerView<'_>> {
        self.layer.as_ref().map(Layer::view)
    }
    /// How many distinct words of the layer's rows the core has too (the pack builders keep it at 0).
    pub fn layer_shared_words(&self) -> usize {
        self.layer.as_ref().map_or(0, |l| l.hit.len())
    }
    /// Whether a row of the layer reads one syllable.
    pub fn layer_has_single(&self) -> bool {
        self.layer.as_ref().is_some_and(|l| l.single)
    }
    /// Whether the reading table (docs/spec/decoder.md §5) worked out from the core alone is the table of this lexicon. The table reads the rows of
    /// one-syllable readings and, for a character it finds there, the character's best score under any reading. A row of the layer changes the first when
    /// it reads one syllable, and the second when its word is one character that the core has too, however many syllables the row reads. A character only
    /// the layer has is under no one-syllable reading, so the table never asks for it.
    pub fn reading_table_is_the_cores(&self) -> bool {
        let one_char = |w: &String| w.chars().nth(1).is_none();
        self.layer.as_ref().is_none_or(|l| !l.single && !l.hit.keys().any(one_char))
    }
    /// The core's entry at position `p` (`p < core_ents()`; file score, each reading best first), decoded from the image.
    #[cfg(test)]
    pub(crate) fn core_ent(&self, p: usize) -> Ent {
        self.core.ent(p)
    }
    /// Where this lexicon's core came from: `mmap` (a mapped `lexicon-core.sjlx`) or `text` (built from the text files).
    pub fn core_source(&self) -> &'static str {
        if self.core.is_mapped() { "mmap" } else { "text" }
    }
    /// The digit table of a core mapped from a `lexicon-core.sjlx` (docs/spec/lexicon-binary.md §5): `Some(table)` read in place from the file
    /// (`Some(None)`: the file holds no table, so the digit feature is off), `None` for a core built from the text (the caller reads
    /// `digits.tsv` itself).
    pub(crate) fn core_digit_table(&self) -> Option<Option<digits::DigitTable>> {
        self.core.is_mapped().then(|| digits::DigitTable::of_core(self.core.clone()))
    }
    /// How many syllables the core numbers (the packs' own come after them).
    pub(crate) fn core_syl_count(&self) -> usize {
        self.core.syl_names.len()
    }
    /// The content hash in the header of the `lexicon-core.sjlx` this lexicon's core was opened from; `None` for a core built from the text
    /// (its in-memory image has no hash). What `predidx-core.sjpi` is bound to.
    pub(crate) fn core_image_hash(&self) -> Option<[u8; 32]> {
        self.core.image_hash
    }
    /// The reading indices whose entries are the layer's: the core readings it replaces, then its own.
    pub(crate) fn layer_readings(&self) -> impl Iterator<Item = usize> + '_ {
        let rc = self.core.n_readings();
        self.lay().into_iter().flat_map(move |l| l.l.over.iter().map(|o| o.0 as usize).chain(rc..rc + l.n_readings()))
    }
    /// Whether the layer holds the entries of reading `r`.
    pub(crate) fn in_layer(&self, r: usize) -> bool {
        self.layer.as_ref().is_some_and(|l| r >= self.core.n_readings() || bit(&l.over_bits, r))
    }
    pub(crate) fn has_layer(&self) -> bool {
        self.layer.is_some()
    }
    fn ent(&self, p: usize) -> Ent {
        let n = self.core.n_ents();
        if p < n { self.core.ent(p) } else { self.lay().expect("a layer entry position").ent(p - n) }
    }
    /// The string at a pool offset: the core's pool, or the layer's past its end.
    pub(crate) fn str_at(&self, off: u32, len: u32) -> WordBuf<'_> {
        if len == 0 {
            return WordBuf::Borrowed("");
        }
        let cw = self.core.pool_len() as u32;
        if off < cw {
            self.core.pool_str(off, len)
        } else {
            self.lay().expect("a layer string offset").str_at(off - cw, len)
        }
    }
    fn word(&self, p: usize) -> WordBuf<'_> {
        let e = self.ent(p);
        self.str_at(e.off, e.len)
    }
    pub(crate) fn n_readings(&self) -> usize {
        self.core.n_readings() + self.lay().map_or(0, LayerView::n_readings)
    }
    #[inline]
    pub(crate) fn key_of(&self, r: usize) -> KeyIds<'_> {
        self.keys().key_of(r)
    }
    /// The keys of this lexicon's readings, for a loop that reads many (`Keys`).
    #[inline]
    pub(crate) fn keys(&self) -> Keys<'_> {
        Keys { bytes: &self.core.bytes, readings: self.core.readings, key_pool: self.core.key_pool, layer: self.lay() }
    }
    pub(crate) fn syl_names(&self) -> &[String] {
        match &self.layer {
            Some(l) if !l.syl_names.is_empty() => &l.syl_names,
            _ => &self.core.syl_names,
        }
    }
    /// Syllable ids; unknown syllables map to u32::MAX, which no reading contains.
    pub(crate) fn ids(&self, syls: &[String]) -> Vec<u32> {
        syls.iter().map(|s| self.syl_id(s).unwrap_or(u32::MAX)).collect()
    }
    pub(crate) fn find(&self, ids: &[u32]) -> Option<usize> {
        if let Some(r) = self.core.find(ids) {
            return Some(r);
        }
        self.lay()?.find(ids).map(|i| self.core.n_readings() + i)
    }
    pub(crate) fn range(&self, r: usize) -> std::ops::Range<usize> {
        let c = &self.core;
        let of_layer = self.lay().and_then(|l| if r >= c.n_readings() { Some(l.own_range(r - c.n_readings())) } else { l.over_range(r) });
        of_layer.map_or_else(|| c.range(r), |x| c.n_ents() + x.start..c.n_ents() + x.end)
    }
    /// The entry positions of the colloquial rows under the typed reading `syls` (docs/spec/decoder.md §8.7); `None` when it has none. The one way to them:
    /// the caller is who knows the switch (`Engine::set_tone3`, `--no-tone3`).
    pub(crate) fn colloq_range(&self, syls: &[String]) -> Option<std::ops::Range<usize>> {
        if self.core.n_colloq() == 0 {
            return None;
        }
        let c = &self.core;
        // The core's own two syllable numberings: a syllable that only a pack has is no syllable of a colloquial row.
        let ids: Vec<u32> = syls.iter().map(|s| c.syl_ids.get(s).or_else(|| c.colloq_syls.get(s)).copied().unwrap_or(u32::MAX)).collect();
        let i = search(c.n_colloq(), |i| c.key_of(&c.colloq_reading(i)).cmp_ids(&ids)).ok()?;
        Some(c.colloq_range_of(i))
    }
    /// Lazy scheme-independent toneless index for Double Pinyin (`Layout::Flypy`), built once on first lookup. A lookup while another thread
    /// builds it waits for that one.
    pub fn toneless(&self) -> TonelessRef {
        let cell = self.toneless_cell();
        cell.get_or_init(|| flypy::TonelessIndex::build(self));
        TonelessRef(cell)
    }
    /// The cell itself, for building the index on another thread.
    pub(crate) fn toneless_cell(&self) -> TonelessCell {
        self.toneless.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    /// Gives the toneless index up: it is freed once nobody reads it, and the next lookup builds it again (the same index, so an engine sharing
    /// this lexicon only pays the time).
    pub(crate) fn drop_toneless(&self) {
        let _freed_after_the_lock = std::mem::take(&mut *self.toneless.lock().unwrap_or_else(PoisonError::into_inner));
    }
    pub(crate) fn reading_key_names(&self, r: usize) -> Vec<String> {
        let names = self.syl_names();
        self.key_of(r).iter().map(|s| names[s as usize].clone()).collect()
    }
    pub(crate) fn n_colloq(&self) -> usize {
        self.core.n_colloq()
    }
    pub(crate) fn colloq_entry(&self, i: usize) -> (Vec<String>, std::ops::Range<usize>) {
        let c = &self.core;
        let name = |s: u32| {
            c.syl_names
                .get(s as usize)
                .cloned()
                .or_else(|| c.colloq_syls.iter().find(|&(_, &id)| id == s).map(|(n, _)| n.clone()))
                .expect("a colloquial syllable")
        };
        let key = c.key_of(&c.colloq_reading(i)).iter().map(name).collect();
        (key, c.colloq_range_of(i))
    }
    #[inline]
    pub(crate) fn source_range(&self, sid: flypy::TonelessSourceId) -> std::ops::Range<usize> {
        if sid.is_colloq() {
            self.core.colloq_range_of(sid.id())
        } else {
            self.range(sid.id())
        }
    }
    #[inline]
    pub(crate) fn source_reading(&self, sid: flypy::TonelessSourceId) -> Vec<String> {
        if sid.is_colloq() {
            self.colloq_entry(sid.id()).0
        } else {
            self.reading_key_names(sid.id())
        }
    }
    /// Whether `w` came in through overlay-add.tsv or an enabled pack and bopomola-data.txt lacks it: the words the colloquial term's k counts
    /// (`colloquial::Colloquial::k`). Sandhi, names and `--extra-overlay` rows do not count. The layer's own table first, then the core's.
    pub fn is_overlay_only(&self, w: &str) -> bool {
        if let Some(l) = self.lay() {
            if let Some(j) = l.word_place(w, |p| self.word(p)) {
                return bit(&l.l.overlay_bits, j);
            }
        }
        self.core.is_overlay_only(w)
    }
    /// The colloquial rows as (the syllables of the reading, the word), by the readings' text; the pack-layer tests compare them (by the syllables' text, the
    /// two syllable numberings of the colloquial readings being the core's own) and keep the packs' words off them.
    #[doc(hidden)]
    pub fn colloq_rows(&self) -> Vec<(Vec<String>, String)> {
        let c = &self.core;
        let name = |s: u32| c.syl_names.get(s as usize).cloned().or_else(|| c.colloq_syls.iter().find(|&(_, &i)| i == s).map(|(n, _)| n.clone())).expect("a colloquial syllable");
        let mut rows: Vec<(Vec<String>, String)> = self.colloq_ranges().enumerate().flat_map(|(i, range)| {
            let key: Vec<String> = c.key_of(&c.colloq_reading(i)).iter().map(name).collect();
            range.map(move |p| (key.clone(), self.word(p).to_string()))
        }).collect();
        // By the readings' text (the readings are in the order of their syllable numbers, which differ by design); a reading's own rows keep their order.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }
    /// The entry ranges of all colloquial readings (for `CappedLexicon`, which caps their words like any other).
    pub(crate) fn colloq_ranges(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        let c = &self.core;
        (0..c.n_colloq()).map(move |i| c.colloq_range_of(i))
    }
    /// `entries` with the colloquial rows of `key` too when `colloq` (the switch on), in one list, best first (a tie keeps the plain entry first).
    pub fn entries_with(&self, key: &[String], colloq: bool) -> Vec<(WordBuf<'_>, f64)> {
        let mut out = self.entries(key);
        if let Some(r) = self.colloq_range(key).filter(|_| colloq) {
            out.extend(r.map(|p| (self.word(p), self.ent(p).score)));
            out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        }
        out
    }
    /// `has` with the colloquial rows of `key` too when `colloq`.
    pub fn has_with(&self, key: &[String], word: &str, colloq: bool) -> bool {
        self.has(key, word) || (colloq && self.colloq_range(key).is_some_and(|r| r.into_iter().any(|p| self.word(p) == word)))
    }
    fn reading_entries(&self, r: usize) -> impl Iterator<Item = (WordBuf<'_>, f64)> {
        self.range(r).map(|p| (self.word(p), self.ent(p).score))
    }
    /// Pattern/pinyin lookup: entries `(word, file score)` of the exact reading `syls`, best first; empty when absent.
    pub fn words_of(&self, syls: &[String]) -> Vec<(WordBuf<'_>, f64)> {
        self.find(&self.ids(syls)).map(|r| self.reading_entries(r).collect()).unwrap_or_default()
    }
    /// Pattern/pinyin lookup: calls `f` once for every reading of the lexicon with its syllables and the file score of its best entry.
    pub fn each_reading(&self, mut f: impl FnMut(&[&str], f64)) {
        let names = self.syl_names();
        let mut syls: Vec<&str> = Vec::new();
        for r in 0..self.n_readings() {
            let Some(p) = self.range(r).next() else { continue };
            syls.clear();
            syls.extend(self.key_of(r).iter().map(|i| names[i as usize].as_str()));
            f(&syls, self.ent(p).score);
        }
    }
    /// Entry position of the by_word winner.
    fn winner(&self, w: &str) -> Option<usize> {
        let c = &self.core;
        let mine = |l: LayerView<'_>| l.word_place(w, |p| self.word(p)).map(|j| l.by_word(j) as usize);
        match (c.word_index(w), self.lay()) {
            // The bit is set for every copied core entry's word; the layer's table has it only when a copy (or a row) is the winner.
            (Ok(i), Some(l)) if bit(&l.l.over_words, i) => mine(l).or(Some(c.by_word_at(i) as usize)),
            (Ok(i), _) => Some(c.by_word_at(i) as usize),
            (Err(_), l) => l.and_then(mine),
        }
    }
    pub(crate) fn core_find_wix(&self, w: &str) -> Option<u32> {
        self.core.word_index(w).ok().map(|i| i as u32)
    }
    /// Whether a string pool offset `off` came from the base lexicon pool (as opposed to overlay, names, sandhi, colloquial, or pack layers).
    /// Valid for both core entries and core entries copied into a pack layer (whose offsets remain `< core.base_pool`).
    #[inline]
    pub(crate) fn is_base_pool_off(&self, off: u32) -> bool {
        off < self.core.base_pool
    }
    /// Whether a string pool entry `(off, len)` came from a pack row (`OverlayLayer::PackOov` / `OverlayLayer::PackOther`)
    /// rather than a core entry or an `--extra-overlay` row.
    #[inline]
    pub(crate) fn is_pack_pool_entry(&self, off: u32, len: u32) -> bool {
        if off < self.core.pool_len() as u32 {
            return false;
        }
        match self.lay() {
            None => false,
            Some(l) => match l.big {
                BigRef::Built(t) => t.extra_entries.binary_search(&(off, len)).is_err(),
                // Precompiled `packs-default.sjpk` images contain pack rows only (no `--extra-overlay`).
                BigRef::Bytes(_, _) | BigRef::File(_, _) => true,
            },
        }
    }
    /// Whether `word` has a pack row (`ROW_PACK`) in this lexicon's layer (excludes `--extra-overlay`).
    pub fn is_pack_word(&self, word: &str) -> bool {
        self.lay().is_some_and(|l| l.word_place(word, |p| self.word(p)).is_some_and(|j| bit(&l.l.pack_bits, j)))
    }
    /// Read-only accessors of the prediction index (`predict::Index`), which shares this lexicon's words and readings.
    /// The `by_word` index of `w`, one numbering over both parts: the core's words first (their rank among the distinct words by bytes), then the
    /// layer's own words (the layer's `by_word` index after the core's count). A dense number per distinct word, equal for equal words.
    pub(crate) fn find_wix(&self, w: &str) -> Option<u32> {
        let c = &self.core;
        if let Ok(i) = c.word_index(w) {
            return Some(i as u32);
        }
        self.lay()?.word_place(w, |p| self.word(p)).map(|i| (c.n_words() + i) as u32)
    }
    pub(crate) fn word_by_wix(&self, wix: u32) -> WordBuf<'_> {
        let (c, wix) = (&self.core, wix as usize);
        match self.lay() {
            Some(l) if wix >= c.n_words() => self.word(l.by_word(wix - c.n_words()) as usize),
            _ => c.word(c.by_word_at(wix) as usize),
        }
    }
    #[inline]
    pub(crate) fn reading_syl_ids(&self, r: usize) -> KeyIds<'_> {
        self.key_of(r)
    }
    /// The number of distinct words of the core (the length of the core's word bits, `CapMask`).
    pub(crate) fn core_word_count(&self) -> usize {
        self.core.n_words()
    }
    /// How many words the layer's table has: their numbers follow the core's.
    pub(crate) fn layer_words(&self) -> usize {
        self.lay().map_or(0, LayerView::n_words)
    }
    pub(crate) fn main_ents(&self) -> usize {
        self.core.main_ents
    }
    fn reading_of(&self, p: usize) -> usize {
        let (c, n) = (&self.core, self.core.n_ents());
        if p < n {
            return partition(c.n_readings(), |i| c.reading(i).start as usize <= p) - 1;
        }
        let (l, q) = (self.lay().expect("a layer entry position"), p - n);
        if q < if l.n_readings() > 0 { l.start(0) } else { l.n_ents() } {
            l.l.over[l.l.over.partition_point(|o| o.1 as usize <= q) - 1].0 as usize
        } else {
            c.n_readings() + partition(l.n_readings(), |i| l.start(i) <= q) - 1
        }
    }
    /// The one-syllable readings: (syllable id, entry positions).
    /// Transient non-`Send`/non-`Sync` direct view over this lexicon's core (`TempMapped` when
    /// `CoreBytes::Cached`, unmapped immediately on `Drop`) for one-shot startup/build sweeps.
    pub(crate) fn startup_view(&self) -> LexStartupView<'_> {
        LexStartupView { lex: self, core: self.core.startup_view(), layer: self.pack_image().and_then(|p| p.image.temp_map()) }
    }

    pub(crate) fn single_readings(&self) -> Vec<(u32, std::ops::Range<usize>)> {
        let lv = self.startup_view();
        lv.single_readings()
    }
    /// The word and the file score of the entry at `p`.
    pub(crate) fn entry(&self, p: usize) -> (WordBuf<'_>, f64) {
        (self.word(p), self.ent(p).score)
    }

    /// The tolerance tables, built on first use. An adjacent-key alternative must have a one-syllable entry (the interned syllables
    /// include the packs', and a pack word may be the only place a syllable stands): the decoder reads an unknown syllable alone through
    /// its alternatives' one-syllable entries, so an alternative without one could leave a composition no path covers.
    fn tol(&self) -> &fuzzy::Tolerance {
        self.tol.get_or_init(|| fuzzy::Tolerance::build(self.syl_names(), &self.single_ids()))
    }

    /// The table of slips into the row above or below, built on first use; its alternatives have a one-syllable entry, as `tol`'s.
    fn vertical(&self) -> &fuzzy::Vertical {
        self.vertical.get_or_init(|| fuzzy::Vertical::build(self.syl_names(), &self.single_ids(), self.tol()))
    }

    /// The ids of the syllables with a one-syllable entry.
    fn single_ids(&self) -> HashSet<u32> {
        self.single_readings().into_iter().map(|(s, _)| s).collect()
    }

    /// Whether `syl` is a syllable of some reading (an interned one; `ids` maps any other to `u32::MAX`).
    pub fn has_syllable(&self, syl: &str) -> bool {
        self.syl_id(syl).is_some()
    }

    /// The interned id of `syl`, `None` for a syllable of no reading (the core's, then the layer's).
    pub fn syl_id(&self, syl: &str) -> Option<u32> {
        self.core.syl_ids.get(syl).or_else(|| self.layer.as_ref().and_then(|l| l.syl_ids.get(syl))).copied()
    }

    /// Whether the lexicon has a one-syllable entry under `syl`: what `finish_syllable` calls "the lexicon has this syllable".
    pub fn has_single(&self, syl: &str) -> bool {
        self.syl_id(syl).is_some_and(|id| self.find(&[id]).is_some())
    }

    /// Every interned syllable (any reading of any entry).
    pub fn syllables(&self) -> &[String] {
        self.syl_names()
    }

    /// Fuzzy sound (bits 0-3 of `flags`): the other lexicon syllables that read as `syl` once the enabled pairs are merged,
    /// sorted by name. Empty for a syllable the lexicon does not have.
    pub fn sound_alts(&self, syl: &str, flags: u32) -> Vec<&str> {
        let Some(id) = self.syl_id(syl) else { return Vec::new() };
        self.tol().sound(id, flags).iter().map(|&i| self.syl_names()[i as usize].as_str()).collect()
    }

    /// Adjacent key: the lexicon syllables that show as `shown` when one key of them is typed as a left/right neighbour in the
    /// same keyboard row (standard layout, composer columns applied), sorted by name.
    pub fn adjacent_alts(&self, shown: &str) -> Vec<&str> {
        self.tol().adjacent(shown).iter().map(|&i| self.syl_names()[i as usize].as_str()).collect()
    }

    /// Adjacent key, the rows above and below: the lexicon syllables that show as the unknown `shown` when one key of them is typed as a neighbour in the row
    /// above or below, without those `adjacent_alts` gives, sorted by name. Empty for a syllable the lexicon has.
    pub fn vertical_alts(&self, shown: &str) -> Vec<&str> {
        self.vertical().get(shown).iter().map(|&i| self.syl_names()[i as usize].as_str()).collect()
    }

    /// One symbol (bit 5): the lexicon syllables that show as the unknown `shown` when one symbol of them is replaced by another of its column
    /// (docs/spec/decoder.md §6.2), sorted by name. Empty for a syllable the lexicon has.
    pub fn one_sym_alts(&self, shown: &str) -> Vec<&str> {
        self.tol().one_sym(shown).iter().map(|&i| self.syl_names()[i as usize].as_str()).collect()
    }

    /// The lexicon syllables an unknown syllable `syl` is read through in the `nth` source of `flags` (docs/spec/decoder.md §6.3, `fuzzy::Slip::layers`),
    /// without those an earlier source gives. Empty past the last source.
    fn unknown_alts(&self, syl: &str, flags: u32, nth: usize) -> Vec<u32> {
        let table = |slip: fuzzy::Slip| match slip {
            fuzzy::Slip::Row => self.tol().adjacent(syl),
            fuzzy::Slip::Vertical => self.vertical().get(syl),
            fuzzy::Slip::OneSym => self.tol().one_sym(syl),
        };
        let layers = fuzzy::Slip::layers(flags);
        let Some(&slip) = layers.get(nth) else { return Vec::new() };
        table(slip).iter().copied().filter(|a| !layers[..nth].iter().any(|&before| table(before).contains(a))).collect()
    }

    /// Whether some source of `flags` reads the unknown syllable `syl`.
    pub(crate) fn reads_unknown(&self, syl: &str, flags: u32) -> bool {
        (0..fuzzy::Slip::layers(flags).len()).any(|nth| !self.unknown_alts(syl, flags, nth).is_empty())
    }

    /// The readings (syllable ids) of the words a span may be tolerantly read as: exactly one syllable replaced. A span with an
    /// unknown syllable (id `u32::MAX`) replaces that syllable by its alternatives in the `nth` source (`unknown_alts`; none when it has two or more
    /// unknown ones); a span of known syllables replaces each syllable by its fuzzy-sound alternatives (`flags` bits 0-3).
    /// Order: position, then alternative name. The exact reading itself is never among them.
    ///
    /// `t3` is the span's slice of the sandhi position table (docs/spec/decoder.md §6.6; empty for none): an unknown syllable the table marks unaccepted (or an
    /// unaccepted tail) was accepted by the sandhi rule, not as a slip, so it has no adjacent reading here, whatever the adjacent bit says: it is read as Xˇ only.
    pub(crate) fn tolerant_readings(&self, ids: &[u32], syls: &[String], flags: u32, t3: &[tone3::Pos], nth: usize) -> Vec<Vec<u32>> {
        let mut out = Vec::new();
        let mut put = |j: usize, alts: &[u32]| {
            for &a in alts {
                let mut r = ids.to_vec();
                r[j] = a;
                out.push(r);
            }
        };
        let unknown: Vec<usize> = (0..ids.len()).filter(|&j| ids[j] == u32::MAX).collect();
        match unknown[..] {
            [j] if t3.get(j).is_some_and(|p| p.unaccepted) => {}
            [j] => put(j, &self.unknown_alts(&syls[j], flags, nth)),
            [] if flags & fuzzy::FUZZY_SOUND != 0 && nth == 0 => (0..ids.len()).for_each(|j| put(j, self.tol().sound(ids[j], flags))),
            _ => {}
        }
        out
    }

    /// The one place the words of a span's tolerant readings are chosen, for the decoder (`CappedLexicon::sources`) and the candidate
    /// window (`tolerant_words`) alike. Returns the tolerant readings that are lexicon readings, as (reading index, syllable ids), and
    /// the words found through them: not words of the typed reading, each at its best score over the readings (an earlier reading wins
    /// a tie), best first, at most `per_reading` taken from each reading's entries (after the typed reading's words are left out) and
    /// `total` kept. A word is (text, score, entry position, index into the readings). `entry` gives an entry position's word and score
    /// (the decoder's capped ones, or the lexicon's own). Nothing is looked up when the flags and the span allow no tolerant reading.
    pub(crate) fn tolerant_pick<'a>(
        &self,
        ids: &[u32],
        syls: &[String],
        flags: u32,
        t3: &[tone3::Pos],
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        if flags & fuzzy::FUZZY_SOUND == 0 && !ids.contains(&u32::MAX) {
            return (Vec::new(), Vec::new());
        }
        self.pick(self.tolerant_readings(ids, syls, flags, t3, 0), ids, per_reading, total, entry, &HashSet::new())
    }

    /// A later source (`nth` from 1, `fuzzy::Slip::layers`) of a span with an unknown syllable: the words of its readings the earlier sources do not hold,
    /// without the words `taken` (those found through the earlier ones). Nothing past the last source.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tolerant_pick_extra<'a>(
        &self,
        ids: &[u32],
        syls: &[String],
        flags: u32,
        t3: &[tone3::Pos],
        nth: usize,
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
        taken: &HashSet<WordBuf<'a>>,
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        if !ids.contains(&u32::MAX) || nth >= fuzzy::Slip::layers(flags).len() {
            return (Vec::new(), Vec::new());
        }
        self.pick(self.tolerant_readings(ids, syls, flags, t3, nth), ids, per_reading, total, entry, taken)
    }

    /// The sandhi source of a span (docs/spec/decoder.md §6.6): `tolerant_pick` over the readings `tone3::readings` gives for the span's slice `t3` of the
    /// position table, instead of the fuzzy ones. Nothing is looked up when the span has no replacement.
    pub(crate) fn tone3_pick<'a>(
        &self,
        ids: &[u32],
        t3: &[tone3::Pos],
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        if !t3.iter().any(|p| p.alt.is_some()) {
            return (Vec::new(), Vec::new());
        }
        self.pick(tone3::readings(ids, t3), ids, per_reading, total, entry, &HashSet::new())
    }

    /// K (docs/spec/decoder.md §6.6): the one-syllable words of a neutral syllable's alternatives (`tone3::singles`), without the words in `taken` (those
    /// `tone3_pick` found under Xˇ, which keep their source and penalty). Nothing for a span of two or more syllables.
    pub(crate) fn single_pick<'a>(
        &self,
        ids: &[u32],
        t3: &[tone3::Pos],
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
        taken: &HashSet<WordBuf<'a>>,
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        let cands = tone3::singles(t3);
        if ids.len() != 1 || cands.is_empty() {
            return (Vec::new(), Vec::new());
        }
        self.pick(cands, ids, per_reading, total, entry, taken)
    }

    /// The neutral source (docs/spec/decoder.md §6.6): the multi-syllable words of `tone3::neutral_readings`, not words of the typed reading.
    pub(crate) fn neutral_pick<'a>(
        &self,
        ids: &[u32],
        t3: &[tone3::Pos],
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        let cands = tone3::neutral_readings(ids, t3);
        if cands.is_empty() {
            return (Vec::new(), Vec::new());
        }
        self.pick(cands, ids, per_reading, total, entry, &HashSet::new())
    }

    /// The pick of `tolerant_pick` over the candidate readings `cands` (syllable ids; those that are no lexicon reading are dropped).
    fn pick<'a>(
        &self,
        cands: Vec<Vec<u32>>,
        ids: &[u32],
        per_reading: usize,
        total: usize,
        entry: impl Fn(usize) -> (WordBuf<'a>, f64),
        taken: &HashSet<WordBuf<'a>>,
    ) -> (Vec<(usize, Vec<u32>)>, Vec<(WordBuf<'a>, f64, usize, usize)>) {
        let readings: Vec<(usize, Vec<u32>)> = cands.into_iter().filter_map(|k| self.find(&k).map(|r| (r, k))).collect();
        let mut exact: HashSet<WordBuf<'a>> = self.find(ids).into_iter().flat_map(|r| self.range(r)).map(|p| entry(p).0).collect();
        exact.extend(taken.iter().cloned());
        let mut best: HashMap<WordBuf<'a>, (f64, usize, usize)> = HashMap::new();
        let mut order: Vec<WordBuf<'a>> = Vec::new();
        for (a, (r, _)) in readings.iter().enumerate() {
            for p in self.range(*r).filter(|&p| !exact.contains(entry(p).0.as_str())).take(per_reading) {
                let (w, sc) = entry(p);
                match best.get(w.as_str()) {
                    Some(&(b, _, _)) if b >= sc => {}
                    Some(_) => {
                        best.insert(w, (sc, p, a));
                    }
                    None => {
                        order.push(w.clone());
                        best.insert(w, (sc, p, a));
                    }
                }
            }
        }
        let mut words: Vec<(WordBuf<'a>, f64, usize, usize)> = order.into_iter().map(|w| {
            let (sc, p, a) = best[w.as_str()];
            (w, sc, p, a)
        }).collect();
        words.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        words.truncate(total);
        (readings, words)
    }

    /// Fuzzy input, candidate window: the words of the tolerant readings of `key` (see `tolerant_readings`) that are not words of
    /// the typed reading, each at its best score, best first, with the lexicon reading each was found under. The same choice as the
    /// decoder's (`tolerant_pick`), without the decoder's cap per reading: the window lists them all.
    /// The words of the sandhi source (`tone3_pick`, docs/spec/decoder.md §6.6) come after them, those not listed already: `t3` is the position table's slice
    /// for `key` (empty, or all empty positions, adds nothing).
    pub(crate) fn tolerant_words(&self, key: &[String], flags: u32, t3: &[tone3::Pos]) -> Vec<(WordBuf<'_>, Vec<String>)> {
        let ids = self.ids(key);
        let entry = |p: usize| self.entry(p);
        let name = |r: &[u32]| r.iter().map(|&i| self.syl_names()[i as usize].clone()).collect::<Vec<String>>();
        let (readings, words) = self.tolerant_pick(&ids, key, flags, t3, usize::MAX, usize::MAX, entry);
        let mut out: Vec<(WordBuf<'_>, Vec<String>)> = words.into_iter().map(|(w, _, _, a)| (w, name(&readings[a].1))).collect();
        // The later sources of an unknown syllable, each listing what those before it do not hold (docs/spec/decoder.md §6.4).
        for nth in 1..fuzzy::Slip::layers(flags).len() {
            let taken: HashSet<WordBuf<'_>> = out.iter().map(|w| w.0.clone()).collect();
            let (readings, words) = self.tolerant_pick_extra(&ids, key, flags, t3, nth, usize::MAX, usize::MAX, entry, &taken);
            out.extend(words.into_iter().map(|(w, _, _, a)| (w, name(&readings[a].1))));
        }
        let (readings, words) = self.tone3_pick(&ids, t3, usize::MAX, usize::MAX, entry);
        let taken: HashSet<WordBuf<'_>> = words.iter().map(|w| w.0.clone()).collect();
        // Then K's one-syllable words and the neutral source's, the order the decoder reads them in.
        for (readings, words) in [(readings, words), self.single_pick(&ids, t3, usize::MAX, usize::MAX, entry, &taken), self.neutral_pick(&ids, t3, usize::MAX, usize::MAX, entry)] {
            for (w, _, _, a) in words {
                if !out.iter().any(|(x, _)| *x == w) {
                    out.push((w, name(&readings[a].1)));
                }
            }
        }
        out
    }

    /// The readings a decoded path used over the typed syllables `syls`: `words` are its (word, syllable count) in order. A word read through an
    /// adjacent-key alternative of an unknown syllable (`tolerant_words`) is given under the lexicon reading it was found under, every other word under
    /// the typed syllables. What `tinylm::manual_mask` matches the manual words against, so a manual word the n-gram's first choice holds through a
    /// tolerated reading is protected too (docs/spec/decoder.md §7). `syls` itself when the words do not cover it.
    ///
    /// `t3` is the position table of `syls` (`tone3::positions`, docs/spec/decoder.md §6.6): a word read through the sandhi source is given under the lexicon
    /// reading it was found under too. An empty `t3` (or all empty positions) is the table of the switch off.
    pub fn path_readings<'a>(&self, syls: &[String], words: impl IntoIterator<Item = (&'a str, usize)>, t3: &[tone3::Pos]) -> Vec<String> {
        self.path_readings_with_fuzzy(syls, words, t3, 0)
    }

    /// `path_readings` with the flags the path was decoded under (docs/spec/decoder.md §7): bit 5 reads an unknown syllable through the
    /// one-symbol table, bit 4 through the same row and the rows above and below, both bits through all. The sound bits (0-3) are masked out, so they never reach the readings (and the manual-word mask).
    pub fn path_readings_with_fuzzy<'a>(&self, syls: &[String], words: impl IntoIterator<Item = (&'a str, usize)>, t3: &[tone3::Pos], flags: u32) -> Vec<String> {
        let flags = flags & (fuzzy::FUZZY_ADJACENT | fuzzy::FUZZY_ONE_SYM);
        let mut out: Vec<String> = Vec::with_capacity(syls.len());
        for (w, l) in words {
            let at = out.len();
            let Some(span) = syls.get(at..at + l) else { return syls.to_vec() };
            // `tolerant_words` with the table: the adjacent readings of an unknown syllable that is no unaccepted one, then the sandhi readings.
            let tolerated = self.tolerant_words(span, flags, t3.get(at..at + l).unwrap_or(&[])).into_iter().find(|(tw, _)| *tw == w);
            match tolerated {
                Some((_, reading)) => out.extend(reading),
                None => out.extend_from_slice(span),
            }
        }
        if out.len() == syls.len() { out } else { syls.to_vec() }
    }

    /// The lexicon reading `word` was found under through the sandhi source of `span` (`t3` its slice of the position table): `None` when the typed reading
    /// has the word, or no sandhi reading of the span has it. The first such reading in subset order.
    pub fn tone3_reading(&self, span: &[String], t3: &[tone3::Pos], word: &str) -> Option<Vec<String>> {
        if self.has(span, word) {
            return None;
        }
        let ids = self.ids(span);
        // The sandhi readings, then K's (a one-syllable span) and the neutral source's, as `tolerant_words` lists them.
        tone3::readings(&ids, t3)
            .into_iter()
            .chain(tone3::singles(t3).into_iter().filter(|_| ids.len() == 1))
            .chain(tone3::neutral_readings(&ids, t3))
            .find(|k| self.find(k).is_some_and(|r| self.range(r).any(|p| self.word(p) == word)))
            .map(|k| k.iter().map(|&i| self.syl_names()[i as usize].clone()).collect())
    }

    /// How many readings; `reading_syllables(r)` lists them, the core's first (sorted by syllable ids), then the readings only the layer has.
    /// Nothing may depend on that order (docs/spec/lexicon-and-packs.md §1.3).
    pub fn reading_count(&self) -> usize {
        self.n_readings()
    }
    /// The syllables of reading `r` (`0..reading_count()`), for the exhaustive clean-typing test of docs/spec/english-mixed.md §13.1.
    #[doc(hidden)]
    pub fn reading_syllables(&self, r: usize) -> Vec<&str> {
        self.key_of(r).iter().map(|i| self.syl_names()[i as usize].as_str()).collect()
    }
    /// Sorted (word, score) list of one reading; empty when the reading is unknown.
    pub fn entries(&self, key: &[String]) -> Vec<(WordBuf<'_>, f64)> {
        self.find(&self.ids(key)).map(|r| self.reading_entries(r).collect()).unwrap_or_default()
    }
    /// Whether `word` is an entry of the reading `key`: the one lexicon-membership test of new-word B (the engine's
    /// rules and refresh, and the decoder's "the lexicon has it" filter), so the three cannot drift apart.
    pub fn has(&self, key: &[String], word: &str) -> bool {
        self.find(&self.ids(key)).is_some_and(|r| self.range(r).any(|p| self.word(p) == word))
    }
    /// Whether any reading has `word`.
    pub fn has_word(&self, word: &str) -> bool {
        self.winner(word).is_some()
    }
    /// by_word[word]: the winning reading and score.
    pub fn word_info(&self, word: &str) -> Option<(Syls, f64)> {
        let p = self.winner(word)?;
        Some((self.key_of(self.reading_of(p)).iter().map(|i| self.syl_names()[i as usize].clone()).collect(), self.ent(p).score))
    }

    /// Score of the row (`syl`, `word`) of the one-syllable reading `syl`: the largest over duplicate rows (a reading's entries are sorted
    /// best first), before any demotion or learning; `None` when the lexicon has no such row. The reading term's s(r, w) (`reading::ReadingDecode`).
    pub fn syllable_score(&self, syl: &str, word: &str) -> Option<f64> {
        let r = self.find(&[self.syl_id(syl)?])?;
        self.reading_entries(r).find(|(w, _)| w == word).map(|(_, s)| s)
    }

    /// The highest score of `word` under any of its readings (the by_word winner's), `None` for a word the lexicon lacks. The reading
    /// term's max over r' of s(r', w).
    pub fn best_word_score(&self, word: &str) -> Option<f64> {
        self.winner(word).map(|p| self.ent(p).score)
    }

    /// Best word segmentation as (start, end) char spans; strict `>` keeps the first best.
    fn segment_spans(&self, chars: &[char]) -> Option<Vec<(usize, usize)>> {
        let n = chars.len();
        let mut best = vec![(f64::NEG_INFINITY, 0usize); n + 1];
        best[0] = (0.0, 0);
        for i in 1..=n {
            for l in 1..=self.max_len.min(i) {
                let w: String = chars[i - l..i].iter().collect();
                if let Some(p) = self.winner(&w) {
                    let ws = self.ent(p).score;
                    if best[i - l].0 > f64::NEG_INFINITY {
                        let s = best[i - l].0 + ws;
                        if s > best[i].0 {
                            best[i] = (s, i - l);
                        }
                    }
                }
            }
        }
        if best[n].0 == f64::NEG_INFINITY {
            return None;
        }
        let (mut out, mut i) = (Vec::new(), n);
        while i > 0 {
            let j = best[i].1;
            out.push((j, i));
            i = j;
        }
        out.reverse();
        Some(out)
    }

    pub fn to_syllables(&self, text: &str) -> Option<Syls> {
        let chars: Vec<char> = text.chars().collect();
        let spans = self.segment_spans(&chars)?;
        let mut out = Vec::new();
        for (j, i) in spans {
            let w: String = chars[j..i].iter().collect();
            out.extend(self.word_info(&w).unwrap().0);
        }
        Some(out)
    }

    /// Words of the answer sentence with their readings (eval.py segment_words).
    pub fn segment_words(&self, text: &str) -> Option<Vec<(String, Syls)>> {
        let syls = self.to_syllables(text)?;
        let chars: Vec<char> = text.chars().collect();
        let mut pos = 0;
        Some(
            self.segment_spans(&chars)?
                .into_iter()
                .map(|(j, i)| {
                    let w: String = chars[j..i].iter().collect();
                    let r = (w, syls[pos..pos + (i - j)].to_vec());
                    pos += i - j;
                    r
                })
                .collect(),
        )
    }

    fn best_score(&self, key: &[String]) -> f64 {
        let r = self.find(&self.ids(key)).expect("reading missing");
        self.ent(self.range(r).start).score
    }
    /// dict(by_reading[key])[word]: last duplicate wins.
    fn word_score(&self, key: &[String], word: &str) -> f64 {
        let r = self.find(&self.ids(key)).expect("reading missing");
        self.range(r)
            .rev()
            .find(|&p| self.word(p) == word)
            .map(|p| self.ent(p).score)
            .expect("learner word missing from reading")
    }
}

pub trait Learner {
    fn bonus(&mut self, _prev: &str, _key: &[String], _word: &str) -> f64 {
        0.0
    }
    fn observe(&mut self, _prev: &str, _syls: &[String], _right: &str) {}
}

pub struct NoLearning;
impl Learner for NoLearning {}

pub struct GlobalBoost<'a> {
    lex: &'a Lexicon,
    top: HashMap<Syls, String>,
}
impl<'a> GlobalBoost<'a> {
    pub fn new(lex: &'a Lexicon) -> Self {
        GlobalBoost { lex, top: HashMap::new() }
    }
}
impl Learner for GlobalBoost<'_> {
    fn bonus(&mut self, _prev: &str, key: &[String], word: &str) -> f64 {
        if self.top.get(key).map(String::as_str) != Some(word) {
            return 0.0;
        }
        self.lex.best_score(key) - self.lex.word_score(key, word) + 0.01
    }
    fn observe(&mut self, _prev: &str, syls: &[String], right: &str) {
        self.top.insert(syls.to_vec(), right.to_string());
    }
}

pub struct ContextKeyed<'a> {
    lex: &'a Lexicon,
    mem: HashMap<(String, Syls), String>,
}
impl<'a> ContextKeyed<'a> {
    pub fn new(lex: &'a Lexicon) -> Self {
        ContextKeyed { lex, mem: HashMap::new() }
    }
}
impl Learner for ContextKeyed<'_> {
    fn bonus(&mut self, prev: &str, key: &[String], word: &str) -> f64 {
        if self.mem.get(&(prev.to_string(), key.to_vec())).map(String::as_str) != Some(word) {
            return 0.0;
        }
        self.lex.best_score(key) - self.lex.word_score(key, word) + 0.01
    }
    fn observe(&mut self, prev: &str, syls: &[String], right: &str) {
        self.mem.insert((prev.to_string(), syls.to_vec()), right.to_string());
    }
}

pub struct Promotion<'a> {
    base: GlobalBoost<'a>,
    count: HashMap<(Syls, String), u32>,
}
impl<'a> Promotion<'a> {
    const TEMP_BONUS: f64 = 0.5;
    const PROMOTE_AT: u32 = 3;
    pub fn new(lex: &'a Lexicon) -> Self {
        Promotion { base: GlobalBoost::new(lex), count: HashMap::new() }
    }
}
impl Learner for Promotion<'_> {
    fn bonus(&mut self, prev: &str, key: &[String], word: &str) -> f64 {
        let c = self.count.get(&(key.to_vec(), word.to_string())).copied().unwrap_or(0);
        if c >= Self::PROMOTE_AT {
            // Side effect kept from the prototype: bonus() itself promotes.
            self.base.top.insert(key.to_vec(), word.to_string());
            return self.base.bonus(prev, key, word);
        }
        if c > 0 { Self::TEMP_BONUS } else { 0.0 }
    }
    fn observe(&mut self, _prev: &str, syls: &[String], right: &str) {
        *self.count.entry((syls.to_vec(), right.to_string())).or_insert(0) += 1;
    }
}

/// Beam N-best, best first. Each hypothesis is (score, words).
pub fn decode(
    lex: &Lexicon,
    syls: &[String],
    learner: &mut dyn Learner,
) -> Result<Vec<(f64, Vec<String>)>, Error> {
    decode_beam(lex, syls, learner, BEAM)
}

pub fn decode_beam(
    lex: &Lexicon,
    syls: &[String],
    learner: &mut dyn Learner,
    beam: usize,
) -> Result<Vec<(f64, Vec<String>)>, Error> {
    let n = syls.len();
    let ids = lex.ids(syls);
    // hyps[i]: (score, surface, words)
    let mut hyps: Vec<Vec<(f64, String, Vec<String>)>> = vec![Vec::new(); n + 1];
    hyps[0].push((0.0, String::new(), Vec::new()));
    for i in 1..=n {
        // Insertion-ordered map: index by surface, replacement keeps the slot (Python dict).
        let mut cand: Vec<(f64, String, Vec<String>)> = Vec::new();
        let mut idx: HashMap<String, usize> = HashMap::new();
        for l in 1..=lex.max_len.min(i) {
            let key = &syls[i - l..i];
            let Some(r) = lex.find(&ids[i - l..i]) else { continue };
            if hyps[i - l].is_empty() {
                continue;
            }
            for (word, lp) in lex.reading_entries(r).take(PER_KEY) {
                for (s, surf, ws) in &hyps[i - l] {
                    let prev = ws.last().map(String::as_str).unwrap_or("<s>");
                    let sc = (s + lp) + learner.bonus(prev, key, &word);
                    let surface = format!("{surf}{word}");
                    match idx.get(&surface) {
                        Some(&p) if !(sc > cand[p].0) => {}
                        found => {
                            let mut nw = ws.clone();
                            nw.push(word.to_string());
                            match found {
                                Some(&p) => cand[p] = (sc, surface, nw),
                                None => {
                                    idx.insert(surface.clone(), cand.len());
                                    cand.push((sc, surface, nw));
                                }
                            }
                        }
                    }
                }
            }
        }
        // Stable descending sort == heapq.nlargest tie behavior.
        cand.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        cand.truncate(beam);
        hyps[i] = cand;
    }
    let out = std::mem::take(&mut hyps[n]);
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    Ok(out.into_iter().map(|(s, _, w)| (s, w)).collect())
}

/// Unigram beam decoder over complete Flypy (`Full`) segments (used when no LM is loaded).
/// Each item in a winning path carries `(word, span_len, toned_reading, is_fuzzy_sound)`.
pub fn decode_beam_toneless(
    lex: &Lexicon,
    segs: &[flypy::FlySeg],
    beam: usize,
    colloq: bool,
    fuzzy: u32,
) -> Result<Vec<(f64, Vec<(String, usize, Vec<String>, bool)>)>, Error> {
    let n = segs.len();
    if n == 0 {
        return Err(Error::NoPath { len: 0 });
    }
    let tl = lex.toneless();
    let sound_mask = fuzzy & fuzzy::FUZZY_SOUND;
    let mut hyps: Vec<Vec<(f64, String, Vec<(WordBuf<'_>, usize, flypy::TonelessSourceId, bool)>)>> = vec![Vec::new(); n + 1];
    hyps[0].push((0.0, String::new(), Vec::new()));
    let mut scratch = String::new();

    for i in 1..=n {
        let mut cand: Vec<(f64, String, Vec<(WordBuf<'_>, usize, flypy::TonelessSourceId, bool)>)> = Vec::new();
        let mut idx: HashMap<String, usize> = HashMap::new();
        for l in 1..=tl.max_len(colloq).min(i) {
            if hyps[i - l].is_empty() {
                continue;
            }
            let span_segs = &segs[i - l..i];
            let combos = tl.span_body_combos(span_segs);
            let fuzzy_combos = if sound_mask != 0 {
                tl.span_fuzzy_indexed(span_segs, sound_mask)
            } else {
                Vec::new()
            };
            if combos.is_empty() && fuzzy_combos.is_empty() {
                continue;
            }
            let mut exact_best: HashMap<WordBuf<'_>, (f64, flypy::TonelessSourceId, usize)> = HashMap::new();
            let mut exact_seq = 0usize;
            let norm_zero = |sc: f64| if sc == 0.0 { 0.0 } else { sc };
            let cmp_cand = |a: &(WordBuf<'_>, f64, flypy::TonelessSourceId, bool, usize),
                            b: &(WordBuf<'_>, f64, flypy::TonelessSourceId, bool, usize)| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or_else(|| b.1.total_cmp(&a.1))
                    .then_with(|| a.4.cmp(&b.4))
            };

            for combo in &combos {
                for &sid in tl.find_exact(combo) {
                    if sid.is_colloq() && !colloq {
                        continue;
                    }
                    let range = lex.source_range(sid);
                    for p in range.take(PER_KEY) {
                        let word = lex.word(p);
                        let sc = norm_zero(lex.ent(p).score);
                        match exact_best.get_mut(word.as_str()) {
                            Some(entry) => {
                                if sc > entry.0 {
                                    entry.0 = sc;
                                    entry.1 = sid;
                                    entry.2 = exact_seq;
                                    exact_seq += 1;
                                }
                            }
                            None => {
                                exact_best.insert(word, (sc, sid, exact_seq));
                                exact_seq += 1;
                            }
                        }
                    }
                }
            }
            let mut exact_list: Vec<(WordBuf<'_>, f64, flypy::TonelessSourceId, bool, usize)> = exact_best
                .into_iter()
                .map(|(word, (sc, sid, seq))| (word, sc, sid, false, seq))
                .collect();
            exact_list.sort_by(cmp_cand);
            exact_list.truncate(PER_KEY * 2);
            let exact_words: HashSet<WordBuf<'_>> = exact_list.iter().map(|(w, ..)| w.clone()).collect();

            let mut fuzzy_list: Vec<(WordBuf<'_>, f64, flypy::TonelessSourceId, bool, usize)> = Vec::new();
            if !fuzzy_combos.is_empty() {
                let mut f_best: HashMap<WordBuf<'_>, (f64, flypy::TonelessSourceId, usize)> = HashMap::new();
                for fcombo in &fuzzy_combos {
                    for &sid in tl.find_exact(fcombo) {
                        if sid.is_colloq() {
                            continue;
                        }
                        let range = lex.range(sid.id());
                        for p in range.take(PER_KEY) {
                            let word = lex.word(p);
                            if exact_words.contains(word.as_str()) {
                                continue;
                            }
                            let ent = lex.ent(p);
                            let sc = norm_zero(ent.score - fuzzy::DELTA_SOUND);
                            // Tie order is the winning row's place in the lexicon (the word pool grows in load order),
                            // not the walk order over reading buckets; a score tie between readings keeps the earlier row.
                            let at = ent.off as usize;
                            match f_best.get_mut(word.as_str()) {
                                Some(entry) => {
                                    if sc > entry.0 || (sc == entry.0 && at < entry.2) {
                                        *entry = (sc, sid, at);
                                    }
                                }
                                None => {
                                    f_best.insert(word, (sc, sid, at));
                                }
                            }
                        }
                    }
                }
                fuzzy_list = f_best.into_iter().map(|(word, (sc, sid, seq))| (word, sc, sid, true, seq)).collect();
                fuzzy_list.sort_by(cmp_cand);
                fuzzy_list.truncate(PER_KEY);
            }

            for (word, lp, sid, sound, _) in exact_list.into_iter().chain(fuzzy_list) {
                for (s, surf, ws) in &hyps[i - l] {
                    let sc = s + lp;
                    scratch.clear();
                    scratch.push_str(surf);
                    scratch.push_str(&word);
                    match idx.get(scratch.as_str()) {
                        Some(&p) if !(sc > cand[p].0) => {}
                        found => {
                            let mut nw = Vec::with_capacity(ws.len() + 1);
                            nw.extend_from_slice(ws);
                            nw.push((word.clone(), l, sid, sound));
                            let surface = scratch.clone();
                            match found {
                                Some(&p) => cand[p] = (sc, surface, nw),
                                None => {
                                    idx.insert(surface.clone(), cand.len());
                                    cand.push((sc, surface, nw));
                                }
                            }
                        }
                    }
                }
            }
        }
        cand.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        cand.truncate(beam);
        hyps[i] = cand;
    }
    let out = std::mem::take(&mut hyps[n]);
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    Ok(out
        .into_iter()
        .map(|(s, _, ws)| (s, ws.into_iter().map(|(w, l, sid, f)| (w.to_string(), l, lex.source_reading(sid), f)).collect()))
        .collect())
}

impl Lexicon {
    /// The words of the user among `items`: raised there, or added. One the engine learned by itself as well is picked as a word of the user.
    fn add_toneless_user_words(mine: Vec<user_words::Typed<'_>>, items: &mut Vec<flypy::TonelessCand>) {
        for t in mine {
            match items.iter_mut().find(|c| c.word == t.word && c.reading == t.reading) {
                Some(c) => (c.score, c.learned_new) = (c.score.max(t.score), false),
                None => items.push(flypy::TonelessCand { word: t.word.to_string(), span_len: t.reading.len(), reading: t.reading.to_vec(), score: t.score, learned_new: false }),
            }
        }
    }

    fn collect_toneless_bucket(&self, tl: &flypy::TonelessIndex, key: &[u32], span_len: usize, colloq: bool, cap: Option<usize>, items: &mut Vec<flypy::TonelessCand>) {
        for &sid in tl.find_exact(key) {
            if sid.is_colloq() && !colloq {
                continue;
            }
            let reading = self.source_reading(sid);
            let range = self.source_range(sid);
            for p in range.take(cap.unwrap_or(usize::MAX)) {
                items.push(flypy::TonelessCand {
                    word: self.word(p).to_string(),
                    span_len,
                    reading: reading.clone(),
                    score: self.ent(p).score,
                    learned_new: false,
                });
            }
        }
    }

    /// Trailing-key completions for Double Pinyin without a loaded language model:
    /// exact `(n + 1)`-syllable lexicon/new-word matches plus multi-word tail-lexicon re-segmentations.
    #[allow(clippy::too_many_arguments)]
    pub fn flypy_trailing_completions(
        &self,
        segs: &[flypy::FlySeg],
        tail_key: char,
        fkb: &flypy::FirstKeyBodies,
        decoded: &[flypy::FlypyDecodedSlice<'_>],
        exact_cands: &[flypy::TonelessCand],
        colloq: bool,
        new_words: &[(&[String], &str, f64)],
        user: Option<user_words::Toneless<'_>>,
    ) -> Vec<flypy::FlypyCompletion> {
        let mut out_comp: Vec<flypy::FlypyCompletion> = exact_cands
            .iter()
            .filter(|c| c.span_len == segs.len() + 1)
            .map(|c| flypy::FlypyCompletion {
                word: c.word.clone(),
                span_len: c.span_len,
                reading: c.reading.clone(),
                score: c.score,
                learned_weight: 0.0,
                learned_new: c.learned_new,
                exact_trailing: true,
                is_lexicon_word: true,
            })
            .collect();
        if decoded.len() < 2 || decoded.iter().any(|d| d.reading.is_empty()) {
            return out_comp;
        }
        let n = segs.len();
        let k = decoded.len();
        let tail_start = n.saturating_sub(decoded[k - 1].span_len);
        if tail_start == 0 || tail_start >= n {
            return out_comp;
        }
        let tail_prefix_text: String = decoded[..k - 1].iter().map(|d| d.word).collect();
        let tail_prefix_reading: Vec<String> = decoded[..k - 1].iter().flat_map(|d| d.reading.iter().cloned()).collect();
        let tail_cands = self.toneless_candidates(&segs[tail_start..n], Some(tail_key), fkb, colloq, 0, new_words, user);
        let target_tail_len = (n - tail_start) + 1;
        for c in tail_cands.into_iter().filter(|c| c.span_len == target_tail_len).take(4) {
            let full_word = format!("{tail_prefix_text}{}", c.word);
            if !out_comp.iter().any(|e| e.word == full_word) {
                let mut full_reading = tail_prefix_reading.clone();
                full_reading.extend(c.reading);
                out_comp.push(flypy::FlypyCompletion {
                    word: full_word,
                    span_len: full_reading.len(),
                    reading: full_reading,
                    score: c.score,
                    learned_weight: 0.0,
                    learned_new: false,
                    exact_trailing: true,
                    is_lexicon_word: true,
                });
            }
        }
        out_comp
    }

    /// Unigram candidate list for Double Pinyin without a loaded LM: longer spans first (`l = n..=1`),
    /// or single-key / trailing `(n + 1)`-syllable matches (`incomplete_key`).
    pub fn toneless_candidates(
        &self,
        segs: &[flypy::FlySeg],
        incomplete_key: Option<char>,
        fkb: &flypy::FirstKeyBodies,
        colloq: bool,
        fuzzy: u32,
        new_words: &[(&[String], &str, f64)],
        user: Option<user_words::Toneless<'_>>,
    ) -> Vec<flypy::TonelessCand> {
        let tl = self.toneless();
        let sound_mask = fuzzy & fuzzy::FUZZY_SOUND;
        let mut out = Vec::new();
        let mut seen: HashSet<(String, usize)> = HashSet::new();

        if let Some(key) = incomplete_key {
            let target_len = segs.len() + 1;
            let mut trailing_items = Vec::new();
            if segs.is_empty() {
                for &bid in fkb.get(key) {
                    self.collect_toneless_bucket(&tl, &[bid], 1, colloq, Some(PER_KEY), &mut trailing_items);
                }
            } else {
                if target_len <= tl.max_len(colloq) {
                    for combo in tl.span_trailing_exact_combos(segs, key, fkb) {
                        self.collect_toneless_bucket(&tl, &combo, target_len, colloq, Some(PER_KEY), &mut trailing_items);
                    }
                }
                for &(reading, word, wt) in new_words {
                    if wt >= crate::learn::ACTIVE && tl.reading_matches_segs_and_tail(reading, segs, key, fkb) && !self.has_with(reading, word, colloq) {
                        trailing_items.push(flypy::TonelessCand {
                            word: word.to_string(),
                            span_len: target_len,
                            reading: reading.to_vec(),
                            score: crate::learn::newword_score(wt),
                            learned_new: true,
                        });
                    }
                }
                if let Some(u) = user {
                    Self::add_toneless_user_words(u.with_tail(segs, key, &tl, fkb), &mut trailing_items);
                }
            }
            trailing_items.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            for c in trailing_items {
                if seen.insert((c.word.clone(), c.span_len)) {
                    out.push(c);
                }
            }
            if segs.is_empty() {
                return out;
            }
        }

        let n = segs.len();
        let max_l = tl.max_len(colloq).max(new_words.iter().map(|(r, ..)| r.len()).max().unwrap_or(0)).max(user.map_or(0, |u| u.user.words.max_len()));
        for l in (1..=n.min(max_l)).rev() {
            let span_segs = &segs[..l];
            let mut span_items: Vec<flypy::TonelessCand> = Vec::new();
            for combo in &tl.span_body_combos(span_segs) {
                self.collect_toneless_bucket(&tl, combo, l, colloq, None, &mut span_items);
            }
            for &(reading, word, wt) in new_words {
                if flypy::reading_matches_segs(reading, span_segs) && !self.has_with(reading, word, colloq) {
                    span_items.push(flypy::TonelessCand {
                        word: word.to_string(),
                        span_len: l,
                        reading: reading.to_vec(),
                        score: crate::learn::newword_score(wt),
                        learned_new: true,
                    });
                }
            }
            if let Some(u) = user {
                Self::add_toneless_user_words(u.listed(span_segs), &mut span_items);
            }
            if sound_mask != 0 {
                let exact_words: HashSet<&str> = span_items.iter().map(|c| c.word.as_str()).collect();
                let mut f_items = Vec::new();
                for fcombo in tl.span_fuzzy_indexed(span_segs, sound_mask) {
                    for &sid in tl.find_exact(&fcombo) {
                        if sid.is_colloq() {
                            continue;
                        }
                        let mut reading_opt: Option<Vec<String>> = None;
                        for p in self.range(sid.id()) {
                            let w = self.word(p);
                            if !exact_words.contains(w.as_str()) {
                                let reading = reading_opt.get_or_insert_with(|| self.reading_key_names(sid.id()));
                                f_items.push(flypy::TonelessCand {
                                    word: w.to_string(),
                                    span_len: l,
                                    reading: reading.clone(),
                                    score: self.ent(p).score - fuzzy::DELTA_SOUND,
                                    learned_new: false,
                                });
                            }
                        }
                    }
                }
                span_items.extend(f_items);
            }
            span_items.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            for c in span_items {
                if seen.insert((c.word.clone(), c.span_len)) {
                    out.push(c);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fullmap_tests;
