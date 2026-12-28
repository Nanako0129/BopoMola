//! The word-pack layer of the default packs precompiled (docs/spec/pack-layer-binary.md): `packs-default.sjpk`, magic `SJPK0001`, format
//! version 1, little-endian. `encode` writes the tables an engine keeps on the heap for the packs of `engine::PACK_DEFAULT`: the layer of the
//! lexicon, its capped entries, its part of the prediction index and the reading order of that part. Loading is in two steps, as the engine
//! is: `open_layer` when it is built (the lexicon and the packs' files are known), `load_model` when a model is loaded. Each checks the
//! binding to what this run loaded and then every structural rule, every time. A file that is refused changes nothing but memory: the caller
//! builds the same tables with `LayerBuilder` instead. Nothing here panics or loops on any bytes. R2: errors carry a kind only.

use crate::block_cache::BlockFile;
use crate::engine::{AssetMode, PACK_DEFAULT, PACK_FILES};
use crate::lm::{CappedCore, CappedLexicon, Demote, Lm};
use crate::predidx::Image;
use crate::{bit, gallop, key_at, key_hash, le32, le64, lexbin, Ent, Layer, LayerBig, LayerTables, Lexicon, Reading, Tab, FILTER_BITS, ROW_EXEMPT, ROW_FORCED, ROW_PACK};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub const MAGIC: &[u8; 8] = b"SJPK0001";
pub const VERSION: u32 = 1;
/// The file's name in the lexicon's data folder, beside `lexicon-core.sjlx` and `predidx-core.sjpi`.
pub const FILE: &str = "packs-default.sjpk";
/// The builder's version string in the header (no date or host: two builds of one commit are the same bytes).
pub const TOOL: &str = concat!("shanjie packimg ", env!("CARGO_PKG_VERSION"));
/// The version of the derivation. Add one when anything that decides the tables' content for given inputs changes: the file format; how the
/// packs are read (`engine::stream_packs_into_layer`: order and the drop of repeated rows; `PACK_FILES`, `PACK_OOV`); `LayerBuilder`;
/// `CappedLexicon::cap_layer` and `main_list_with_view`; `IndexLayer::new`; `run::LayerOrder::build`. What the capping and the sums are
/// computed with is `predidx::DERIVE_VERSION`'s, which the header holds too. The test `the_fixed_input_builds_the_pinned_image` fails when
/// the content changes and this does not. A new engine that meets an older file builds the tables itself, so no package version depends on it.
pub const DERIVE_VERSION: u32 = 1;
/// The largest file accepted, 32 MiB: at least twice the shipped file.
pub const MAX_FILE: u64 = 32 << 20;
/// The most entries a layer may have: places leave the two top bits of a `u32` to `run::IN_LAYER` and `LEFT_OUT`.
const MAX_ENTS: usize = 1 << 24;

const TOOL_AT: usize = 16;
const TOOL_MAX: usize = 64;
const DERIVE_AT: usize = 80;
const PRED_DERIVE_AT: usize = 84;
const MASK_AT: usize = 88;
const MAX_LEN_AT: usize = 92;
const FLAGS_AT: usize = 96;
const ZERO_AT: usize = 100;
const LEX_HASH_AT: usize = 112;
const PRED_HASH_AT: usize = 144;
const LM_HASH_AT: usize = 176;
const KN_HASH_AT: usize = 208;
const CLASS_HASH_AT: usize = 240;
const DEMOTE_HASH_AT: usize = 272;
/// `Lm::scoring_bits`.
const PARAMS_AT: usize = 304;
/// One slot per `PACK_FILES`, in its order: the pack's bit, the file's size, its SHA-256; zeros for a pack that is not in the mask.
const PACKS_AT: usize = 336;
const PACK_SLOT: usize = 40;
const SEGS_AT: usize = PACKS_AT + PACK_FILES.len() * PACK_SLOT;
pub(crate) const HASH_AT: usize = SEGS_AT + NSEG * 16;
pub(crate) const HEADER_LEN: usize = HASH_AT + 32;
const _: () = assert!(SEGS_AT == 696 && HASH_AT == 1256 && HEADER_LEN == 1288);

// The sections, in their fixed order. Those below `MODEL` depend on the lexicon and the packs alone.
pub(crate) const ENTS: usize = 0;
pub(crate) const SRC: usize = 1;
pub(crate) const FLAGS: usize = 2;
pub(crate) const WORDS: usize = 3;
pub(crate) const KEY_POOL: usize = 4;
pub(crate) const READINGS: usize = 5;
pub(crate) const OVER: usize = 6;
pub(crate) const BY_WORD: usize = 7;
pub(crate) const WORD_OVERLAY_BITS: usize = 8;
pub(crate) const WORD_PACK_BITS: usize = 9;
pub(crate) const SYL_NAMES: usize = 10;
pub(crate) const HIT: usize = 11;
pub(crate) const CAPPED_ENTS: usize = 12;
pub(crate) const CAPPED_OVERLAY_BITS: usize = 13;
pub(crate) const CAPPED_PACK_BITS: usize = 14;
pub(crate) const FORCED: usize = 15;
pub(crate) const IDX_ENTS: usize = 16;
pub(crate) const IDX_RD_TO_LEX: usize = 17;
pub(crate) const IDX_INS: usize = 18;
pub(crate) const IDX_BY_WIX: usize = 19;
pub(crate) const RX: usize = 20;
pub(crate) const SECOND: usize = 21;
pub(crate) const UB: usize = 22;
pub(crate) const FC_OFF: usize = 23;
pub(crate) const FC_LIST: usize = 24;
pub(crate) const TOUCHED: usize = 25;
pub(crate) const OVER_OFF: usize = 26;
pub(crate) const OVER_ENT: usize = 27;
pub(crate) const SUM_UNITS: usize = 28;
pub(crate) const SUM_DELTA: usize = 29;
pub(crate) const SUM_OFF: usize = 30;
pub(crate) const SUM_CLS: usize = 31;
pub(crate) const SUM_GONE: usize = 32;
pub(crate) const SUM_GONE_EMIT: usize = 33;
pub(crate) const EXCL_SHA: usize = 34;
pub(crate) const NSEG: usize = 35;
/// The size of one element of each section.
pub(crate) const ELEM: [usize; NSEG] = [16, 4, 1, 1, 4, 12, 12, 4, 8, 8, 1, 8, 16, 8, 8, 8, 24, 4, 4, 8, 4, 2, 4, 4, 2, 4, 4, 16, 4, 56, 4, 16, 56, 8, 32];

/// Why a file was refused: one kind per rule of docs/spec/pack-layer-binary.md §4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackImgError {
    /// There is no such file.
    Missing,
    /// The file cannot be opened (a dangling link too), is not a regular file, or the mapping failed.
    Io,
    /// Shorter than the header or longer than `MAX_FILE`.
    Size,
    Magic,
    Version,
    /// The tool string, a flag or a reserved field has a value no builder writes.
    Header,
    /// A section not where the fixed layout puts it, a length that is no whole number of elements, a nonzero padding byte, bytes after the
    /// last section.
    Layout,
    /// The content hash.
    Hash,
    /// Built by another version of the derivation.
    DeriveVersion,
    /// Built for other packs, or asked for with other packs.
    Mask,
    /// A hash the header must have is all zeros.
    ZeroHash,
    /// This run's always-on lexicon was built from the text: nothing to hold the file against.
    LexiconNotMapped,
    /// Built from another `lexicon-core.sjlx`.
    LexHash,
    /// A pack's file is not there, or is not the one the file was built from.
    PackFile,
    /// More entries, bytes or syllables than the tables can number.
    Limits,
    SylNames,
    /// `over`: not strictly ascending core readings, or an empty one.
    Over,
    /// `key_pool`, `readings`: keys that do not tile the pool, have a length or a syllable out of range, do not ascend or are a core reading's.
    Keys,
    /// `over` and `readings`: the ranges do not tile the entries, or one is empty.
    Ranges,
    /// `src`: not the core entries of the replaced reading, each once and as they are.
    Src,
    /// `flags`: an unknown bit, a bit of a copied entry, or rows of one word that differ.
    Flags,
    /// `ents`: a string or a score out of range, or a reading not best first.
    Entry,
    ByWordRange,
    ByWordOrder,
    /// `by_word`: a word of the layer's that is not there, or one that does not belong there.
    ByWordMissing,
    ByWordWinner,
    /// `word_overlay_bits`, `word_pack_bits`.
    WordBits,
    Hit,
    /// The header's longest reading or its flag of one-syllable rows.
    Summary,
    /// This run has no `predidx-core.sjpi`: nothing to hold the model's sections against.
    PredidxNotMapped,
    /// Built from another `predidx-core.sjpi`.
    PredidxHash,
    LmHash,
    KnHash,
    ClassHash,
    Params,
    /// Built with another demotion table.
    DemoteHash,
    /// This run leaves other readings out of the prediction list.
    ExclHash,
    /// This run caps with an unseen ceiling.
    UnseenCeil,
    CappedEnts,
    CappedBits,
    Forced,
    /// A row of this run's demotion table names no entry.
    Demote,
    /// `idx_rd_to_lex`, `idx_ins`.
    IndexReadings,
    IndexEnts,
    IndexByWix,
    /// `rx`, `second` or `ub` does not have one element per entry.
    OrderLen,
    ReadingOrder,
    SecondSyllable,
    FirstChars,
    /// `touched`, `over_off`, `over_ent`.
    Touched,
    SumUnits,
    SumOffsets,
    SumClass,
    SumValue,
    /// The file is not the one the layer was read from: it was rewritten in place while the engine used it.
    Changed,
}

impl std::fmt::Display for PackImgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad {FILE} ({self:?})")
    }
}
impl std::error::Error for PackImgError {}

use PackImgError as E;
pub(crate) type R<T> = Result<T, PackImgError>;
pub(crate) type Segs = [(usize, usize); NSEG];

/// A checked file: its bytes, where its sections are, and the content hash that was computed when its layer was read.
pub(crate) struct PackImage {
    pub(crate) image: Arc<Image>,
    segs: Segs,
    hash: [u8; 32],
}

impl PackImage {
    /// Where section `i` starts and how many elements it has.
    pub(crate) fn tab(&self, i: usize) -> (usize, usize) {
        (self.segs[i].0, self.segs[i].1 / ELEM[i])
    }
}

/// The sections of an image under check.
#[derive(Clone, Copy)]
pub(crate) struct Sections<'a> {
    b: &'a [u8],
    segs: &'a Segs,
}

impl<'a> Sections<'a> {
    pub(crate) fn bytes(&self, i: usize) -> &'a [u8] {
        &self.b[self.segs[i].0..self.segs[i].0 + self.segs[i].1]
    }
    pub(crate) fn len(&self, i: usize) -> usize {
        self.segs[i].1 / ELEM[i]
    }
    pub(crate) fn u32s(&self, i: usize) -> impl ExactSizeIterator<Item = u32> + Clone + 'a {
        self.bytes(i).as_chunks::<4>().0.iter().map(|x| u32::from_le_bytes(*x))
    }
    pub(crate) fn u16s(&self, i: usize) -> impl ExactSizeIterator<Item = u16> + Clone + 'a {
        self.bytes(i).as_chunks::<2>().0.iter().map(|x| u16::from_le_bytes(*x))
    }
    pub(crate) fn u64s(&self, i: usize) -> impl ExactSizeIterator<Item = u64> + Clone + 'a {
        self.bytes(i).as_chunks::<8>().0.iter().map(|x| u64::from_le_bytes(*x))
    }
    /// The bits of section `i`, one per element of `n`: `words` 64-bit words, none set past the last element.
    pub(crate) fn bits(&self, i: usize, n: usize, words: usize, bad: PackImgError) -> R<Vec<u64>> {
        let v: Vec<u64> = self.u64s(i).collect();
        if v.len() != words || (n..words * 64).any(|k| v[k / 64] >> (k % 64) & 1 == 1) {
            return Err(bad);
        }
        Ok(v)
    }
}

/// What the layer's sections are held against besides the lexicon.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct PackSource {
    bit: u32,
    size: u32,
    sha: [u8; 32],
}

/// What the model's sections are bound to, taken from what this run loaded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ModelBind {
    /// The content hash of the `predidx-core.sjpi` the capped core was read from.
    predidx: Option<[u8; 32]>,
    of_lm: crate::predidx::Bind,
    demote: [u8; 32],
    excl: [u8; 32],
}

impl ModelBind {
    pub(crate) fn of(base: &Lexicon, core: &CappedCore, lm: &Lm, demote: &str) -> ModelBind {
        ModelBind { predidx: core.image_hash(), of_lm: crate::predidx::Bind::of(base, lm), demote: crate::eval::sha256(demote.as_bytes()), excl: core.pred_excl().sha256() }
    }
}

// ---------- the container ----------

fn align8(x: u64) -> Option<u64> {
    x.checked_add(7).map(|v| v & !7)
}

/// The content hash: SHA-256 of the whole image with its hash field read as zeros.
pub(crate) fn content_hash(b: &[u8]) -> [u8; 32] {
    crate::eval::sha256_zeroed(b, HASH_AT..HASH_AT + 32)
}

/// The header's bounds and the fixed layout: each section starts where the one before ends, rounded up to 8, the padding is zeros, the last
/// section ends the file. Every offset and length is added in 64 bits with overflow checked before it becomes a `usize`.
pub(crate) fn container(b: &[u8]) -> R<Segs> {
    if b.len() < 12 || b.len() as u64 > MAX_FILE {
        return Err(E::Size);
    }
    if &b[..8] != MAGIC {
        return Err(E::Magic);
    }
    if le32(b, 8) != VERSION {
        return Err(E::Version);
    }
    if b.len() < HEADER_LEN {
        return Err(E::Size);
    }
    let tool_len = le32(b, 12) as usize;
    if tool_len > TOOL_MAX || !b[TOOL_AT..TOOL_AT + tool_len].iter().all(|c| c.is_ascii_graphic() || *c == b' ') || b[TOOL_AT + tool_len..TOOL_AT + TOOL_MAX].iter().any(|&c| c != 0) {
        return Err(E::Header);
    }
    if le32(b, FLAGS_AT) > 1 || b[ZERO_AT..LEX_HASH_AT].iter().any(|&c| c != 0) {
        return Err(E::Header);
    }
    let mut segs = [(0usize, 0usize); NSEG];
    let mut expect = HEADER_LEN as u64;
    for (i, seg) in segs.iter_mut().enumerate() {
        let (off, len) = (le64(b, SEGS_AT + i * 16), le64(b, SEGS_AT + i * 16 + 8));
        if off != expect || len % ELEM[i] as u64 != 0 {
            return Err(E::Layout);
        }
        let end = off.checked_add(len).ok_or(E::Layout)?;
        let next = if i + 1 == NSEG { end } else { align8(end).ok_or(E::Layout)? };
        if next > b.len() as u64 {
            return Err(E::Layout);
        }
        // Within the file's length now, which is a `usize`.
        if b[end as usize..next as usize].iter().any(|&c| c != 0) {
            return Err(E::Layout);
        }
        *seg = (off as usize, len as usize);
        expect = next;
    }
    if expect != b.len() as u64 {
        return Err(E::Layout);
    }
    Ok(segs)
}

fn hash_field(b: &[u8], at: usize) -> [u8; 32] {
    b[at..at + 32].try_into().expect("a field of the header")
}

/// The binding of the layer's sections: the derivation, the packs, the lexicon file.
fn check_layer_bind(b: &[u8], core: &Lexicon, mask: u32, sources: &dyn Fn(&[PackSource]) -> R<()>) -> R<()> {
    if le32(b, DERIVE_AT) != DERIVE_VERSION || le32(b, PRED_DERIVE_AT) != crate::predidx::DERIVE_VERSION {
        return Err(E::DeriveVersion);
    }
    if le32(b, MASK_AT) != PACK_DEFAULT || mask != PACK_DEFAULT {
        return Err(E::Mask);
    }
    if [LEX_HASH_AT, PRED_HASH_AT, LM_HASH_AT, DEMOTE_HASH_AT].iter().any(|&at| hash_field(b, at) == [0; 32]) {
        return Err(E::ZeroHash);
    }
    let lex = core.core_image_hash().ok_or(E::LexiconNotMapped)?;
    if hash_field(b, LEX_HASH_AT) != lex {
        return Err(E::LexHash);
    }
    let slots: Vec<PackSource> = (0..PACK_FILES.len()).map(|i| PACKS_AT + i * PACK_SLOT).map(|at| PackSource { bit: le32(b, at), size: le32(b, at + 4), sha: hash_field(b, at + 8) }).collect();
    for (slot, (bit, _)) in slots.iter().zip(PACK_FILES) {
        if if mask & bit != 0 { slot.bit != bit } else { *slot != PackSource::default() } {
            return Err(E::PackFile);
        }
    }
    sources(&slots)
}

/// The packs' files in `dir` as the header records them (`PACK_FILES`'s order). With `want`, a file whose size differs is not read.
fn pack_sources(dir: &Path, mask: u32, want: Option<&[PackSource]>) -> R<Vec<PackSource>> {
    use std::io::Read;
    let mut out = Vec::with_capacity(PACK_FILES.len());
    for (i, (bit, name)) in PACK_FILES.into_iter().enumerate() {
        if mask & bit == 0 {
            out.push(PackSource::default());
            continue;
        }
        let lexbin::OpenSource::File(mut f, meta) = lexbin::open_source(&dir.join(name)) else { return Err(E::PackFile) };
        let size = u32::try_from(meta.len()).map_err(|_| E::PackFile)?;
        if want.is_some_and(|w| w[i].size != size) {
            return Err(E::PackFile);
        }
        let (mut sha, mut buf, mut left) = (crate::eval::Sha256::new(), vec![0u8; 64 * 1024], size as usize);
        while left > 0 {
            let take = left.min(buf.len());
            f.read_exact(&mut buf[..take]).map_err(|_| E::PackFile)?;
            sha.update(&buf[..take]);
            left -= take;
        }
        // Longer than it was a moment ago: not the file whose size was compared.
        if f.read(&mut buf[..1]).map_err(|_| E::PackFile)? != 0 {
            return Err(E::PackFile);
        }
        out.push(PackSource { bit, size, sha: sha.finish() });
    }
    Ok(out)
}

/// The binding of the model's sections, one kind per field.
fn check_model_bind(b: &[u8], excl: &[u8], bind: &ModelBind) -> R<()> {
    let field = |at: usize| hash_field(b, at);
    if field(PRED_HASH_AT) != bind.predidx.ok_or(E::PredidxNotMapped)? {
        return Err(E::PredidxHash);
    }
    if field(LM_HASH_AT) != bind.of_lm.lm_hash {
        return Err(E::LmHash);
    }
    if field(KN_HASH_AT) != bind.of_lm.kn_hash {
        return Err(E::KnHash);
    }
    if field(CLASS_HASH_AT) != bind.of_lm.class_hash {
        return Err(E::ClassHash);
    }
    if (0..4).any(|i| le64(b, PARAMS_AT + 8 * i) != bind.of_lm.params[i]) {
        return Err(E::Params);
    }
    if field(DEMOTE_HASH_AT) != bind.demote {
        return Err(E::DemoteHash);
    }
    if excl != bind.excl {
        return Err(E::ExclHash);
    }
    Ok(())
}

// ---------- the layer ----------

/// The layer's large tables in an image, and the small tables that narrow a search of them to a block or two.
pub(crate) struct LayerImage {
    pub(crate) pack: Arc<PackImage>,
    pub(crate) tabs: LayerTabs,
    /// `first_syl[s]..first_syl[s + 1]` are the readings that start with syllable `s`.
    pub(crate) first_syl: Box<[u32]>,
    /// One bit per `word_hash` of a word of `by_word`: a word that misses here is not in it. Most words asked for are not.
    pub(crate) word_filter: Vec<u64>,
    /// The first eight bytes of every `FENCE`th word of `by_word`.
    pub(crate) fence: Box<[u64]>,
}

impl LayerImage {
    /// The layer's own readings that start with the syllable `s`.
    #[inline]
    pub(crate) fn starting_with(&self, s: u32) -> Option<std::ops::Range<usize>> {
        let s = s as usize;
        Some(*self.first_syl.get(s)? as usize..*self.first_syl.get(s.checked_add(1)?)? as usize)
    }
    /// The places of `by_word` the word `w` can be at; `None` when it is not there.
    #[inline]
    pub(crate) fn places_of(&self, w: &str) -> Option<std::ops::Range<usize>> {
        bit(&self.word_filter, word_hash(w)).then(|| fenced(&self.fence, crate::be64_prefix(w.as_bytes()), self.tabs.by_word.n))
    }
}

/// Where the layer's large tables are in the image.
#[derive(Clone, Copy)]
pub(crate) struct LayerTabs {
    pub(crate) ents: Tab,
    pub(crate) src: Tab,
    pub(crate) flags: Tab,
    pub(crate) words: Tab,
    pub(crate) key_pool: Tab,
    pub(crate) readings: Tab,
    pub(crate) by_word: Tab,
}

pub(crate) const FENCE: usize = 64;

/// FNV-1a over the bytes, folded to `FILTER_BITS`.
pub(crate) fn word_hash(w: &str) -> usize {
    let h = w.bytes().fold(0xcbf29ce484222325u64, |h, c| (h ^ c as u64).wrapping_mul(0x100000001b3));
    (h ^ (h >> 29)) as usize % FILTER_BITS
}

/// The places of `by_word` a word with the first eight bytes `key` can be at: all the words that have them.
pub(crate) fn fenced(fence: &[u64], key: u64, n: usize) -> std::ops::Range<usize> {
    fence.partition_point(|&f| f < key).saturating_sub(1) * FENCE..(fence.partition_point(|&f| f <= key) * FENCE).min(n)
}

/// A layer whose sections passed every check, before it is given the image to read them from.
struct Checked {
    layer: Layer,
    max_len: usize,
    first_syl: Box<[u32]>,
    word_filter: Vec<u64>,
    fence: Box<[u64]>,
    segs: Segs,
    hash: [u8; 32],
}

impl Checked {
    /// The lexicon of `core` with this layer, read from `image`: the bytes that were checked.
    fn over(self, core: &Lexicon, image: Arc<Image>) -> Lexicon {
        let pack = Arc::new(PackImage { image, segs: self.segs, hash: self.hash });
        let tab = |i: usize| {
            let (off, n) = pack.tab(i);
            Tab { off, n }
        };
        let tabs = LayerTabs { ents: tab(ENTS), src: tab(SRC), flags: tab(FLAGS), words: tab(WORDS), key_pool: tab(KEY_POOL), readings: tab(READINGS), by_word: tab(BY_WORD) };
        let big = LayerBig::Image(LayerImage { tabs, pack, first_syl: self.first_syl, word_filter: self.word_filter, fence: self.fence });
        core.with_checked_layer(Layer { big, ..self.layer }, self.max_len)
    }
}

/// The checks of the layer's sections against the lexicon's core `lex`, and the layer's tables that stay on the heap. O(entries + words) with
/// a search per row, and one walk over the core's readings for the words both parts have.
fn check_layer(b: &[u8], segs: Segs, hash: [u8; 32], lex: &Lexicon) -> R<Checked> {
    let s = Sections { b, segs: &segs };
    let core = &lex.core;
    let cv = core.startup_view();
    let (n, nw, nk, nr) = (s.len(ENTS), s.len(BY_WORD), s.len(KEY_POOL), s.len(READINGS));
    let (core_n, cw) = (core.n_ents(), core.pool_len());
    let words = std::str::from_utf8(s.bytes(WORDS)).map_err(|_| E::Entry)?;
    let fits = |a: usize, b: usize| (a as u64) + (b as u64) < u32::MAX as u64;
    if n == 0 || n >= MAX_ENTS || !fits(core_n, n) || !fits(cw, words.len()) || !fits(core.n_words(), nw) || !fits(core.n_readings(), nr) {
        return Err(E::Limits);
    }
    if s.len(SRC) != n {
        return Err(E::Src);
    }
    if s.len(FLAGS) != n {
        return Err(E::Flags);
    }

    // The syllables: counted before any is kept.
    let names = std::str::from_utf8(s.bytes(SYL_NAMES)).map_err(|_| E::SylNames)?;
    let count = if names.is_empty() { 0 } else { names.bytes().filter(|&c| c == b'\n').count() + 1 };
    let syls = core.syl_names.len() + count;
    if syls > lexbin::MAX_SYLS {
        return Err(E::Limits);
    }
    let mut syl_ids: HashMap<String, u32> = HashMap::with_capacity(count);
    for (i, name) in names.split('\n').take(count).enumerate() {
        if !lexbin::name_ok(name) || core.syl_ids.contains_key(name) || syl_ids.insert(name.to_string(), (core.syl_names.len() + i) as u32).is_some() {
            return Err(E::SylNames);
        }
    }
    let syl_names: Vec<String> = if count == 0 { Vec::new() } else { core.syl_names.iter().cloned().chain(names.split('\n').map(String::from)).collect() };

    // The replaced readings, then the layer's own: their entries tile the table.
    let mut at = 0u64;
    let mut over: Vec<(u32, u32, u32)> = Vec::with_capacity(s.len(OVER));
    let mut over_bits = vec![0u64; core.n_readings().div_ceil(64)];
    for x in s.bytes(OVER).as_chunks::<12>().0 {
        let (r, start, k) = (le32(x, 0), le32(x, 4), le32(x, 8));
        if r as usize >= core.n_readings() || over.last().is_some_and(|p| p.0 >= r) || k == 0 {
            return Err(E::Over);
        }
        if start as u64 != at || at + k as u64 > n as u64 {
            return Err(E::Ranges);
        }
        at += k as u64;
        over.push((r, start, k));
        over_bits[r as usize / 64] |= 1 << (r % 64);
    }
    let readings = Tab { off: segs[READINGS].0, n: nr };
    let key_pool = Tab { off: segs[KEY_POOL].0, n: nk };
    let reading = |i: usize| crate::reading_at(b, readings, i);
    let mut max_len = core.max_len;
    let mut filter = vec![0u64; FILTER_BITS / 64];
    let mut first_syl = vec![0u32; syls + 1];
    let (mut key_at_pos, mut rp, mut filled) = (0u64, 0usize, 0usize);
    let mut prev: Option<Reading> = None;
    let mut ids: Vec<u32> = Vec::new();
    for i in 0..nr {
        let x = reading(i);
        if x.key_len == 0 || x.key_len as usize > lexbin::MAX_KEY_LEN || x.key_off as u64 != key_at_pos || key_at_pos + x.key_len as u64 > nk as u64 {
            return Err(E::Keys);
        }
        key_at_pos += x.key_len as u64;
        let key = key_at(b, key_pool, &x);
        if key.iter().any(|k| k as usize >= syls) || prev.is_some_and(|p| key_at(b, key_pool, &p) >= key) {
            return Err(E::Keys);
        }
        ids.clear();
        ids.extend(key.iter());
        // Both lists ascend, so each is looked for from where the last one was.
        rp = gallop(rp, core.n_readings(), |c| cv.key_of(&cv.reading(c)).cmp_ids(&ids).is_lt());
        if rp < core.n_readings() && cv.key_of(&cv.reading(rp)).cmp_ids(&ids).is_eq() {
            return Err(E::Keys);
        }
        if if i == 0 { x.start as u64 != at } else { prev.is_some_and(|p| p.start >= x.start) } || x.start as usize >= n {
            return Err(E::Ranges);
        }
        let h = key_hash(&ids);
        filter[h / 64] |= 1 << (h % 64);
        max_len = max_len.max(ids.len());
        while filled <= ids[0] as usize {
            first_syl[filled] = i as u32;
            filled += 1;
        }
        prev = Some(x);
    }
    first_syl[filled..].fill(nr as u32);
    if key_at_pos != nk as u64 {
        return Err(E::Keys);
    }
    if nr == 0 && at != n as u64 {
        return Err(E::Ranges);
    }

    // The entries, reading by reading. A copy is the core's entry as it is, and a replaced reading holds all of them, each once.
    let ent = |q: usize| {
        let x = &s.bytes(ENTS)[q * 16..q * 16 + 16];
        Ent { off: le32(x, 0), len: le32(x, 4), score: f64::from_bits(le64(x, 8)) }
    };
    let src = |q: usize| le32(s.bytes(SRC), q * 4);
    let flags = s.bytes(FLAGS);
    let own = |i: usize| reading(i).start as usize..if i + 1 < nr { reading(i + 1).start as usize } else { n };
    let mut single = false;
    let mut copied: Vec<u32> = Vec::new();
    let groups = over.iter().map(|o| (Some(o.0 as usize), o.1 as usize..(o.1 + o.2) as usize)).chain((0..nr).map(|i| (None, own(i))));
    let mut own_at = 0;
    for (r, range) in groups {
        copied.clear();
        let one = match r {
            Some(r) => cv.reading(r).key_len == 1,
            None => {
                own_at += 1;
                reading(own_at - 1).key_len == 1
            }
        };
        let of_core = r.map_or(0..0, |r| cv.range(r));
        let mut best = f64::INFINITY;
        for q in range {
            let (e, from) = (ent(q), src(q));
            // Not `>`: a score that is no number is refused too.
            if !e.score.is_finite() || !(e.score <= best) {
                return Err(E::Entry);
            }
            best = e.score;
            if from == u32::MAX {
                let end = e.off as u64 + e.len as u64;
                if (e.off as usize) < cw || e.len == 0 || e.len as usize > lexbin::MAX_WORD_BYTES || end > (cw + words.len()) as u64 || !words.is_char_boundary(e.off as usize - cw) || !words.is_char_boundary(end as usize - cw) {
                    return Err(E::Entry);
                }
                if flags[q] & !(ROW_EXEMPT | ROW_FORCED | ROW_PACK) != 0 || flags[q] & ROW_PACK == 0 {
                    return Err(E::Flags);
                }
                single |= one;
            } else {
                if !of_core.contains(&(from as usize)) {
                    return Err(E::Src);
                }
                let c = cv.ent(from as usize);
                if (c.off, c.len, c.score.to_bits()) != (e.off, e.len, e.score.to_bits()) {
                    return Err(E::Src);
                }
                if flags[q] != 0 {
                    return Err(E::Flags);
                }
                copied.push(from);
            }
        }
        // Each of the core's entries once: none twice, none left out.
        copied.sort_unstable();
        if copied.len() != of_core.len() || copied.windows(2).any(|w| w[0] == w[1]) {
            return Err(E::Src);
        }
    }

    // `by_word`: in range, ascending, exactly the words the layer decides, each with its winner.
    let str_of = |e: &Ent| -> &str { &words[e.off as usize - cw..e.off as usize - cw + e.len as usize] };
    let by_word = |j: usize| le32(s.bytes(BY_WORD), j * 4) as usize;
    let word = |p: usize| if p < core_n { cv.word(p) } else if src(p - core_n) == u32::MAX { crate::WordBuf::Borrowed(str_of(&ent(p - core_n))) } else { cv.word(src(p - core_n) as usize) };
    let mut word_filter = vec![0u64; FILTER_BITS / 64];
    let mut fence = Vec::with_capacity(nw.div_ceil(FENCE));
    if (0..nw).any(|j| by_word(j) >= core_n + n) {
        return Err(E::ByWordRange);
    }
    for j in 0..nw {
        let w = word(by_word(j));
        if j > 0 && word(by_word(j - 1)).as_bytes() >= w.as_bytes() || w.as_bytes().contains(&0) {
            return Err(E::ByWordOrder);
        }
        let h = word_hash(&w);
        word_filter[h / 64] |= 1 << (h % 64);
        if j % FENCE == 0 {
            fence.push(crate::be64_prefix(w.as_bytes()));
        }
    }
    let place = |w: &str| {
        let r = fenced(&fence, crate::be64_prefix(w.as_bytes()), nw);
        crate::search_range(r.start, r.end, |j| word(by_word(j)).as_str().cmp(w)).ok()
    };
    // Per word of a row: its flags, and the best of its entries (score, pool offset, position), a tie going to the first in the pool.
    let mut row_flags = vec![0u8; nw];
    let mut won: Vec<Option<(f64, u32, usize)>> = vec![None; nw];
    let better = |won: &mut Option<(f64, u32, usize)>, e: &Ent, p: usize| {
        if won.is_none_or(|b| e.score > b.0 || e.score == b.0 && e.off < b.1) {
            *won = Some((e.score, e.off, p));
        }
    };
    for q in (0..n).filter(|&q| src(q) == u32::MAX) {
        let e = ent(q);
        let j = place(str_of(&e)).ok_or(E::ByWordMissing)?;
        if row_flags[j] != 0 && row_flags[j] != flags[q] {
            return Err(E::Flags);
        }
        row_flags[j] = flags[q];
        better(&mut won[j], &e, core_n + q);
    }
    // The words of rows the core has too: exactly those of `hit`.
    let (mut hit, mut hits, mut cp) = (HashMap::new(), HashMap::<String, usize>::new(), 0usize);
    let mut in_core = vec![false; nw];
    let mut listed = s.bytes(HIT).as_chunks::<8>().0.iter().map(|x| (le32(x, 0) as usize, le32(x, 4)));
    for j in (0..nw).filter(|&j| row_flags[j] != 0) {
        let w = word(by_word(j));
        cp = gallop(cp, core.n_words(), |i| cv.cmp_word_bytes(cv.by_word_at(i) as usize, w.as_bytes()).is_lt());
        if cp < core.n_words() && cv.cmp_word_bytes(cv.by_word_at(cp) as usize, w.as_bytes()).is_eq() {
            if listed.next() != Some((j, row_flags[j] as u32)) {
                return Err(E::Hit);
            }
            in_core[j] = true;
            hit.insert(w.to_string(), row_flags[j]);
            hits.insert(w.into_string(), j);
        }
    }
    if listed.next().is_some() {
        return Err(E::Hit);
    }
    // The core's words the layer's table answers for: a copied winner, or a word of both parts.
    let mut over_words = vec![0u64; core.n_words().div_ceil(64)];
    let mut expect = vec![usize::MAX; nw];
    for q in (0..n).filter(|&q| src(q) != u32::MAX) {
        let (e, from) = (ent(q), src(q));
        let w = cv.word(from as usize);
        let i = cv.word_index(&w).map_err(|_| E::Src)?;
        over_words[i / 64] |= 1 << (i % 64);
        if let Some(&j) = hits.get(w.as_str()) {
            better(&mut won[j], &e, core_n + q);
        } else if cv.by_word_at(i) == from {
            expect[place(&w).ok_or(E::ByWordMissing)?] = core_n + q;
        }
    }
    if !hits.is_empty() {
        let wanted: HashSet<&str> = hits.keys().map(String::as_str).collect();
        cv.scan_main_readings_for_words(&wanted, |r, p, e, w| {
            if !bit(&over_bits, r) {
                better(&mut won[hits[w]], &e, p);
            }
        });
    }
    let (mut overlay, mut pack) = (vec![0u64; nw / 64 + 1], vec![0u64; nw / 64 + 1]);
    for j in 0..nw {
        let want = won[j].map_or(expect[j], |x| x.2);
        if want == usize::MAX {
            return Err(E::ByWordMissing);
        }
        if by_word(j) != want {
            return Err(E::ByWordWinner);
        }
        let row = row_flags[j] & ROW_PACK != 0;
        pack[j / 64] |= (row as u64) << (j % 64);
        let only = if !row { cv.is_overlay_only(&word(want)) } else { !in_core[j] || !cv.in_base(&word(want)) };
        overlay[j / 64] |= (only as u64) << (j % 64);
    }
    if !s.u64s(WORD_OVERLAY_BITS).eq(overlay.iter().copied()) || !s.u64s(WORD_PACK_BITS).eq(pack.iter().copied()) {
        return Err(E::WordBits);
    }
    if le32(b, MAX_LEN_AT) as usize != max_len || (le32(b, FLAGS_AT) == 1) != single {
        return Err(E::Summary);
    }
    let layer = Layer { syl_ids, syl_names, big: LayerBig::Built(LayerTables::default()), over, over_bits, overlay_bits: overlay, pack_bits: pack, hit, single, over_words, filter };
    Ok(Checked { layer, max_len, first_syl: first_syl.into(), word_filter, fence: fence.into(), segs, hash })
}

/// The layer in the image `b` for the lexicon `core` (one without a layer): the header's bounds, the content hash, the binding, then every
/// structural rule, in this order.
fn check_lexicon_part(b: &[u8], core: &Lexicon, mask: u32, sources: &dyn Fn(&[PackSource]) -> R<()>) -> R<Checked> {
    let segs = container(b)?;
    let hash = content_hash(b);
    if hash_field(b, HASH_AT) != hash {
        return Err(E::Hash);
    }
    check_layer_bind(b, core, mask, sources)?;
    check_layer(b, segs, hash, core)
}

/// The lexicon of `core` with the layer of the packs `mask` of `packs_dir` read from the file at `path`, as `mode` says (docs/spec/c-abi.md
/// §5.6). The file is opened once and mapped read-only while it is checked; after that memory first reads the same open file through the
/// block cache, and speed first keeps the mapping. A refusal is an error: the caller builds the layer from the packs' files.
pub(crate) fn open_layer(path: &Path, core: &Lexicon, packs_dir: &Path, mask: u32, mode: AssetMode) -> R<Lexicon> {
    // Only no entry at all is a missing file; a dangling link is one that fails to open.
    if matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Err(E::Missing);
    }
    let map_err = |e| match e {
        crate::mmap::MapError::Io => E::Io,
        crate::mmap::MapError::Empty | crate::mmap::MapError::TooLarge => E::Size,
    };
    let sources = |want: &[PackSource]| if pack_sources(packs_dir, mask, Some(want))? == want { Ok(()) } else { Err(E::PackFile) };
    if mode == AssetMode::SpeedFirst {
        // SAFETY: as for `predidx::open_mode`: the file must not be truncated or rewritten in place while the mapping lives (the lexicon's
        // life in this mode); a page past a new end is a SIGBUS, this mode's stated posture (docs/spec/models.md §2.2). Files are replaced
        // whole, by rename.
        let staged = unsafe { crate::mmap::StagedMapped::open_bounded(path, Some(MAX_FILE)) }.map_err(map_err)?;
        let checked = check_lexicon_part(&staged, core, mask, &sources)?;
        return Ok(checked.over(core, Arc::new(Image::Cached { file: BlockFile::from_mapped(staged.seal()) })));
    }
    let (file, len) = crate::mmap::open_regular_file(path, Some(MAX_FILE)).map_err(map_err)?;
    // SAFETY: as for `predidx::open_mode`: the file must not be rewritten in place or truncated while `TempMapped` is alive; the shipped copy
    // is replaced with the whole package, by rename, and `lexbin::write_atomic` (the only writer here) renames a new file over it. `temp` is
    // declared after `file`, so an early return unmaps before it closes.
    let temp = unsafe { crate::mmap::TempMapped::from_open_file(&file, len) }.map_err(map_err)?;
    let checked = check_lexicon_part(&temp, core, mask, &sources)?;
    drop(temp);
    Ok(checked.over(core, Arc::new(Image::Cached { file: BlockFile::from_open_file(Arc::new(file), len) })))
}

// ---------- the model's part ----------

/// The capped lexicon of `base` over `core` for the model `lm`, with its part of the prediction index in it, from the file `base`'s layer was
/// read from; `demote_text` is the text of this run's demotion table and `demote` its rows. `Err(Changed)`: the file is not the one the layer
/// came from any more, so the layer in use cannot be trusted either. Every other error: the caller makes the same tables over the layer.
pub(crate) fn load_model(base: &Arc<Lexicon>, core: &Arc<CappedCore>, lm: &Lm, demote_text: &str, demote: &Demote) -> R<CappedLexicon> {
    let pack = base.pack_image().ok_or(E::Missing)?.clone();
    if let Image::Cached { file } = &*pack.image {
        if file.mapped_slice().is_none() && file.file_ref().metadata().map_or(true, |m| m.len() != file.len() as u64) {
            return Err(E::Changed);
        }
    }
    let temp = pack.image.temp_map();
    let b: &[u8] = match (&temp, pack.image.mapped_bytes()) {
        (Some(t), _) => t,
        (None, Some(b)) => b,
        (None, None) => return Err(E::Io),
    };
    if container(b) != Ok(pack.segs) || content_hash(b) != pack.hash || hash_field(b, HASH_AT) != pack.hash {
        return Err(E::Changed);
    }
    let s = Sections { b, segs: &pack.segs };
    check_model_bind(b, s.bytes(EXCL_SHA), &ModelBind::of(base, core, lm, demote_text))?;
    CappedLexicon::from_pack_image(base.clone(), core.clone(), lm, demote, &pack, &s)
}

// ---------- writing ----------

/// The bytes of the sections, filled in by their owners.
pub(crate) struct Out(pub(crate) Vec<Vec<u8>>);

impl Out {
    pub(crate) fn u32s(&mut self, i: usize, v: impl IntoIterator<Item = u32>) {
        v.into_iter().for_each(|x| self.0[i].extend_from_slice(&x.to_le_bytes()));
    }
    pub(crate) fn u16s(&mut self, i: usize, v: impl IntoIterator<Item = u16>) {
        v.into_iter().for_each(|x| self.0[i].extend_from_slice(&x.to_le_bytes()));
    }
    pub(crate) fn u64s(&mut self, i: usize, v: impl IntoIterator<Item = u64>) {
        v.into_iter().for_each(|x| self.0[i].extend_from_slice(&x.to_le_bytes()));
    }
    /// Entries of 16 bytes: offset, length, the score's bits.
    pub(crate) fn ents(&mut self, i: usize, v: impl IntoIterator<Item = Ent>) {
        for e in v {
            self.u32s(i, [e.off, e.len]);
            self.u64s(i, [e.score.to_bits()]);
        }
    }
}

/// The image of the layer of `capped`'s lexicon and of everything made from it, bound to `sources` and `bind`. The same tables, binding and
/// tool give the same bytes.
fn encode(capped: &CappedLexicon, lm: &Lm, sources: &[PackSource], bind: &ModelBind, tool: &str) -> Result<Vec<u8>, String> {
    let lex = capped.base();
    let l = lex.layer.as_ref().ok_or("the packs hold no row")?;
    let LayerBig::Built(t) = &l.big else { return Err("the layer is read from a file already".into()) };
    if **lex.manual() != lex.core.manual {
        return Err("a pack has a manual row, which the file does not hold".into());
    }
    let mut out = Out(vec![Vec::new(); NSEG]);
    out.ents(ENTS, t.ents.iter().copied());
    out.u32s(SRC, t.src.iter().copied());
    out.0[FLAGS].extend_from_slice(&t.flags);
    out.0[WORDS].extend_from_slice(t.words.as_bytes());
    out.0[KEY_POOL].extend_from_slice(t.key_pool.as_flattened());
    out.u32s(READINGS, t.readings.iter().flat_map(|r| [r.key_off, r.key_len, r.start]));
    out.u32s(OVER, l.over.iter().flat_map(|o| [o.0, o.1, o.2]));
    out.u32s(BY_WORD, t.by_word.iter().copied());
    out.u64s(WORD_OVERLAY_BITS, l.overlay_bits.iter().copied());
    out.u64s(WORD_PACK_BITS, l.pack_bits.iter().copied());
    if !l.syl_names.is_empty() {
        out.0[SYL_NAMES] = l.syl_names[lex.core.syl_names.len()..].join("\n").into_bytes();
    }
    let mut hit = Vec::with_capacity(l.hit.len());
    for (w, &f) in &l.hit {
        hit.push((l.view().word_place(w, |p| lex.word(p)).ok_or("a word of both parts is in no table")? as u32, f as u32));
    }
    hit.sort_unstable();
    out.u32s(HIT, hit.into_iter().flat_map(|x| [x.0, x.1]));
    capped.write_pack_image(&mut out);
    capped.predict_index(lm).write_pack_image(&mut out);
    out.0[EXCL_SHA].extend_from_slice(&bind.excl);

    let total = out.0.iter().fold(HEADER_LEN, |at, x| at.next_multiple_of(8) + x.len());
    let mut b = vec![0u8; HEADER_LEN];
    b.reserve_exact(total - HEADER_LEN);
    b[..8].copy_from_slice(MAGIC);
    let tool = &tool.as_bytes()[..tool.len().min(TOOL_MAX)];
    b[TOOL_AT..TOOL_AT + tool.len()].copy_from_slice(tool);
    for (at, x) in [(8, VERSION), (12, tool.len() as u32), (DERIVE_AT, DERIVE_VERSION), (PRED_DERIVE_AT, crate::predidx::DERIVE_VERSION), (MASK_AT, PACK_DEFAULT), (MAX_LEN_AT, lex.max_len as u32), (FLAGS_AT, l.single as u32)] {
        b[at..at + 4].copy_from_slice(&x.to_le_bytes());
    }
    let (lex_hash, pred_hash) = (bind.of_lm.lex_hash.ok_or("the lexicon is not read from lexicon-core.sjlx")?, bind.predidx.ok_or("the index is not read from predidx-core.sjpi")?);
    for (at, h) in [(LEX_HASH_AT, lex_hash), (PRED_HASH_AT, pred_hash), (LM_HASH_AT, bind.of_lm.lm_hash), (KN_HASH_AT, bind.of_lm.kn_hash), (CLASS_HASH_AT, bind.of_lm.class_hash), (DEMOTE_HASH_AT, bind.demote)] {
        b[at..at + 32].copy_from_slice(&h);
    }
    for (i, x) in bind.of_lm.params.iter().enumerate() {
        b[PARAMS_AT + 8 * i..PARAMS_AT + 8 * i + 8].copy_from_slice(&x.to_le_bytes());
    }
    for (i, p) in sources.iter().enumerate() {
        let at = PACKS_AT + i * PACK_SLOT;
        b[at..at + 4].copy_from_slice(&p.bit.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&p.size.to_le_bytes());
        b[at + 8..at + 40].copy_from_slice(&p.sha);
    }
    for (i, x) in out.0.iter().enumerate() {
        b.resize(b.len().next_multiple_of(8), 0);
        let off = b.len() as u64;
        b[SEGS_AT + i * 16..SEGS_AT + i * 16 + 8].copy_from_slice(&off.to_le_bytes());
        b[SEGS_AT + i * 16 + 8..SEGS_AT + i * 16 + 16].copy_from_slice(&(x.len() as u64).to_le_bytes());
        b.extend_from_slice(x);
    }
    debug_assert_eq!(b.len(), total, "the image is exactly the length computed up front");
    let hash = content_hash(&b);
    b[HASH_AT..HASH_AT + 32].copy_from_slice(&hash);
    Ok(b)
}

/// The image for the lexicon folder `data_dir` (with its `lexicon-core.sjlx` and `predidx-core.sjpi`), the packs' folder and the model at
/// `lm_path`, made by the engine's own code; it is read back through the reader and compared with the tables it was made from, field by field
/// and bit by bit, before it is returned.
pub fn build_image(data_dir: &Path, packs_dir: &Path, lm_path: &Path) -> Result<Vec<u8>, String> {
    let lm = Lm::load(lm_path).map_err(|e| format!("cannot load the model: {e}"))?;
    build_image_with(data_dir, packs_dir, &lm, TOOL)
}

/// `build_image` with the model loaded and the header's tool string given (a test pins the bytes of a fixed input).
pub(crate) fn build_image_with(data_dir: &Path, packs_dir: &Path, lm: &Lm, tool: &str) -> Result<Vec<u8>, String> {
    for f in [crate::engine::LEXICON_BIN_FILE, crate::predidx::FILE] {
        if matches!(std::fs::symlink_metadata(data_dir.join(f)), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            return Err(format!("no {f} in the lexicon folder: build it first"));
        }
    }
    let core = lexbin::open(&data_dir.join(crate::engine::LEXICON_BIN_FILE), data_dir, true, crate::tone3::neutral_delta(), true, AssetMode::MemoryFirst).map_err(|e| format!("{}: {e}", crate::engine::LEXICON_BIN_FILE))?;
    let core = Lexicon::over(Arc::new(core));
    // Hashed before and after the rows are read: the rows are those of the hashes.
    let sources = pack_sources(packs_dir, PACK_DEFAULT, None).map_err(|_| "a file of the default packs is missing or cannot be read")?;
    let built = Arc::new(crate::engine::packs_over(&core, packs_dir, PACK_DEFAULT)?);
    if pack_sources(packs_dir, PACK_DEFAULT, None).as_ref() != Ok(&sources) {
        return Err("a pack file changed while it was read".into());
    }
    let demote_text = std::fs::read_to_string(data_dir.join("demote.tsv")).map_err(|e| format!("cannot read demote.tsv ({:?})", e.kind()))?;
    let demote = Demote::parse(&demote_text).ok_or("cannot parse demote.tsv")?;
    let capped_core = crate::engine::load_capped_core(&core, data_dir, lm, Some(&demote)).map_err(|e| e.map_or("cannot read the capped lexicon".to_string(), |e| e.to_string()))?;
    let capped_core = Arc::new(capped_core);
    let bind = ModelBind::of(&core, &capped_core, lm, &demote_text);
    let want = CappedLexicon::layered(built, capped_core.clone(), lm, Some(&demote)).ok_or("a row of demote.tsv names no entry")?;
    let image = encode(&want, lm, &sources, &bind, tool)?;
    let refused = |e: PackImgError| format!("the built image fails its own checks: {e}");
    let same = |w: &[PackSource]| if *w == sources[..] { Ok(()) } else { Err(E::PackFile) };
    let read = check_lexicon_part(&image, &core, PACK_DEFAULT, &same).map_err(refused)?.over(&core, Arc::new(Image::Owned(image.clone())));
    let got = load_model(&Arc::new(read), &capped_core, lm, &demote_text, &demote).map_err(refused)?;
    want.same_layer(&got, lm).map_err(|f| format!("the built image does not give back the table {f}"))?;
    Ok(image)
}

/// Every table of the layer of `a` is that of `b`, read one by one, scores bit for bit: the first that differs.
pub(crate) fn same_lexicon_layer(a: &Lexicon, b: &Lexicon) -> Result<(), String> {
    let (Some(x), Some(y)) = (&a.layer, &b.layer) else { return Err("layer".into()) };
    let (v, w) = (x.view(), y.view());
    let eq = |name: &str, same: bool| if same { Ok(()) } else { Err(name.to_string()) };
    eq("max_len", a.max_len == b.max_len)?;
    eq("manual", a.manual() == b.manual())?;
    eq("syl_ids", x.syl_ids == y.syl_ids)?;
    eq("syl_names", x.syl_names == y.syl_names)?;
    eq("over", x.over == y.over)?;
    eq("over_bits", x.over_bits == y.over_bits)?;
    eq("overlay_bits", x.overlay_bits == y.overlay_bits)?;
    eq("pack_bits", x.pack_bits == y.pack_bits)?;
    eq("hit", x.hit == y.hit)?;
    eq("single", x.single == y.single)?;
    eq("over_words", x.over_words == y.over_words)?;
    eq("filter", x.filter == y.filter)?;
    eq("counts", (v.n_ents(), v.n_readings(), v.n_words()) == (w.n_ents(), w.n_readings(), w.n_words()))?;
    let ent = |e: Ent| (e.off, e.len, e.score.to_bits());
    eq("ents", (0..v.n_ents()).all(|q| ent(v.ent(q)) == ent(w.ent(q))))?;
    eq("src", (0..v.n_ents()).all(|q| v.src(q) == w.src(q)))?;
    eq("flags", (0..v.n_ents()).all(|q| v.flags(q) == w.flags(q)))?;
    eq("words", (0..v.n_ents()).all(|q| a.word(a.core_ents() + q) == b.word(b.core_ents() + q)))?;
    eq("readings", (0..v.n_readings()).all(|i| v.key(i) == w.key(i) && v.own_range(i) == w.own_range(i)))?;
    eq("by_word", (0..v.n_words()).all(|j| v.by_word(j) == w.by_word(j)))
}

#[cfg(test)]
pub(crate) mod tests;
