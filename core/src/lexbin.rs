//! The always-on lexicon precompiled (docs/spec/lexicon-binary.md): `lexicon-core.sjlx`, magic `SJLX0001`, format version 2, little-endian.
//! `encode` writes a core's tables (`CoreParts`) into one image; `decode` reads a core from an image (the header, the fixed layout, the heap
//! tables); `parse` is the loader's order: the header's bounds, the content hash, then `Core::validate`, every time. The engine maps the file
//! read-only (`open`) and reads the large tables in place. Version 2 carries the digit table of `digits.tsv` too (eight more sections,
//! `digits::DigitTable` reads them in place), an optional source: a file built without it holds no table. R2: errors carry a kind (and the
//! name of a data file) only.

use crate::{key_at, le32, le64, reading_at, search, Core, CoreBytes, CoreParts, Ent, KeyIds, ManualSet, Reading, Tab, VariantRow};
use std::collections::HashMap;
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"SJLX0001";
/// 2: the digit table joined the file (a sixth source, the optional-source bits, eight more sections, a longer header). A file of version
/// 1 is refused (`Version`).
pub const VERSION: u32 = 2;
/// The builder's version string in the header (no date or host: two builds of one commit are the same bytes).
pub const TOOL: &str = concat!("shanjie lexbin ", env!("CARGO_PKG_VERSION"));
/// Invariant 1: the largest file accepted, 128 MiB: at least twice the shipped file (docs/spec/lexicon-binary.md §4).
pub const MAX_FILE: u64 = 128 << 20;
/// The source files whose size and SHA-256 the header records, in this order: five the lexicon needs, then the optional ones.
pub const SOURCES: [&str; 6] = ["bopomola-data.txt", "overlay-add.tsv", "sandhi-add.tsv", "names-add.tsv", "variant-order.tsv", DIGITS_FILE];
/// The first `REQUIRED_SOURCES` of `SOURCES` must be there to build or load; each one after has a bit in the header (`SRC_PRESENT_AT`; bit
/// `i - REQUIRED_SOURCES` for source `i`) saying whether the file was there when the image was built.
pub const REQUIRED_SOURCES: usize = 5;
/// The digit table's text (docs/spec/english-mixed.md §7.2): optional, as in a data folder without a `lexicon-core.sjlx`.
pub const DIGITS_FILE: &str = "digits.tsv";
const SRC_DIGITS: usize = 5;
/// The bits of `SRC_PRESENT_AT` this version uses.
const SRC_PRESENT_MASK: u64 = 1;
/// Invariants 25-27: the most `overlay_extra` words, variant rows and manual rows accepted (the shipped data had 0, 35 and 38 when this format was made).
pub const MAX_OVERLAY_EXTRA: usize = 4096;
pub const MAX_VARIANTS: usize = 4096;
pub const MAX_MANUAL: usize = 4096;
/// Invariants 5, 9: the longest syllable name (bytes) and reading key (syllables).
pub const MAX_SYL_BYTES: usize = 32;
pub const MAX_KEY_LEN: usize = 64;
/// Invariants 5-7: the most syllable names, `syl_names` and the colloquial ones together (the shipped data had 1,417 + 2 when this cap was set).
/// Counted while decoding, so neither the names nor the maps built from them (nor the fuzzy tables built from those) grow past it.
pub const MAX_SYLS: usize = 8192;
/// Invariant 26: the longest `less` or `more` word string of a variant row, `MAX_KEY_LEN` characters of 4 bytes (256 bytes; the shipped data's
/// longest was 21). Checked while decoding. A manual word is held to `MAX_KEY_LEN` characters (`chars().count()`), a manual or variant reading
/// to `MAX_KEY_LEN` syllables (`syls_of`), both before the string is split; neither needs a byte cap, since a string is at most its section.
pub const MAX_WORD_BYTES: usize = MAX_KEY_LEN * 4;

pub(crate) const HEADER_LEN: usize = 720;
const TOOL_AT: usize = 16;
const TOOL_MAX: usize = 64;
const SOURCES_AT: usize = 80;
const SRC_PRESENT_AT: usize = 320;
const NAMES_AT: usize = 328;
const DELTA_AT: usize = 336;
const BASE_POOL_AT: usize = 344;
const SEGS_AT: usize = 352;
pub(crate) const HASH_AT: usize = 688;
// The source table ends where the optional-source bits start, the section table where the hash field starts, and the hash field ends the header.
const _: () = assert!(SOURCES_AT + SOURCES.len() * 40 == SRC_PRESENT_AT && SEGS_AT + NSEG * 16 == HASH_AT && HASH_AT + 32 == HEADER_LEN);

/// The sections, in their fixed order, with the size of one element (1 for a byte string or a list of length-prefixed strings).
pub(crate) const SEG_SYL_NAMES: usize = 0;
pub(crate) const SEG_COLLOQ_NAMES: usize = 1;
pub(crate) const SEG_KEY_POOL: usize = 2;
pub(crate) const SEG_READINGS: usize = 3;
pub(crate) const SEG_ENTS: usize = 4;
pub(crate) const SEG_WORDS: usize = 5;
pub(crate) const SEG_BY_WORD: usize = 6;
pub(crate) const SEG_MANUAL: usize = 7;
pub(crate) const SEG_VARIANTS: usize = 8;
pub(crate) const SEG_COLLOQ: usize = 9;
pub(crate) const SEG_MAIN_ENTS: usize = 10;
pub(crate) const SEG_OVERLAY_BITS: usize = 11;
pub(crate) const SEG_OVERLAY_EXTRA: usize = 12;
/// The digit table's eight sections (`digits::ELEM`: meta, arena, `d`, `w`, `q`, `p_outer`, `p_inner`, `c`), all empty for no table.
pub(crate) const SEG_DIGITS: usize = 13;
pub(crate) const NSEG: usize = SEG_DIGITS + crate::digits::NSEC;
pub(crate) const ELEM: [usize; NSEG] = {
    let mut e = [1; NSEG];
    let lex = [1, 1, 4, 12, 16, 1, 4, 1, 1, 12, 8, 8, 1];
    let mut i = 0;
    while i < NSEG {
        e[i] = if i < SEG_DIGITS { lex[i] } else { crate::digits::ELEM[i - SEG_DIGITS] };
        i += 1;
    }
    e
};

/// The header fields that are not tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) tool: String,
    /// (size in bytes, SHA-256) of each of `SOURCES`; zeros for an image built in memory from text, and for an optional source that was not there.
    pub(crate) sources: [(u64, [u8; 32]); 6],
    /// The optional-source bits: bit 0 set when `digits.tsv` was there when the image was built.
    pub(crate) src_present: u64,
    /// Whether `names-add.tsv` is in the core.
    pub(crate) names: bool,
    /// The bits of the third-tone colloquial rows' neutral delta (`tone3::neutral_delta`) the core was built with.
    pub(crate) neutral_delta_bits: u64,
}

impl Default for Meta {
    fn default() -> Meta {
        Meta { tool: TOOL.to_string(), sources: [(0, [0; 32]); 6], src_present: 0, names: true, neutral_delta_bits: crate::tone3::DELTA_NEUTRAL.to_bits() }
    }
}

/// Why an image or its file was refused: one kind per check of docs/spec/lexicon-binary.md §4 (the invariant numbers in the comments).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexbinError {
    /// The file cannot be opened, is not a regular file, or the mapping failed.
    Io,
    /// 1: shorter than the header or longer than `MAX_FILE`.
    Size,
    /// 1
    Magic,
    /// 1
    Version,
    /// 2: the tool string, the names flag, the neutral delta, or a reserved byte.
    Header,
    /// 3: a section not where the fixed layout puts it, a length that is no whole number of elements, a nonzero padding byte, bytes after the last section.
    Layout,
    /// 4
    Hash,
    /// 5
    SylNames,
    /// 6
    ColloqSyls,
    /// 7
    SylCount,
    /// 8
    KeyIds,
    /// 9
    KeyLen,
    /// 10
    KeyPool,
    /// 11
    KeyOrder,
    /// 13 (and the `main_ents` section: one value)
    Readings,
    /// 14
    Colloq,
    /// 15
    PoolUtf8,
    /// 16
    Entry,
    /// 17
    ScoreOrder,
    /// 18
    WordLen,
    /// 19
    BasePool,
    /// 20
    ByWordRange,
    /// 21
    ByWordOrder,
    /// 22
    ByWordMissing,
    /// 23
    ByWordWinner,
    /// 24
    OverlayBits,
    /// 25
    OverlayExtra,
    /// 26
    Variants,
    /// 27
    Manual,
    /// 28: an optional-source bit this version does not use, or an optional source marked absent with a size or a hash.
    SrcPresent,
    /// 29: a digit meta section that is neither empty nor 13 values, another digit section with bytes when it is empty, or a table in a
    /// file whose `digits.tsv` is marked absent.
    DigitPresence,
    /// 30: the digit arena is not UTF-8.
    DigitArena,
    /// 31: a digit key past the arena, off a character boundary at either end, or longer than 65,535 bytes; or the keys' lengths adding up
    /// to more than the arena.
    DigitSpan,
    /// 32: a digit key or `C` character with a tab or a line feed (the text cannot hold one).
    DigitKey,
    /// 33: `d`, `w`, `q` or `p_outer` not strictly ascending by key.
    DigitOrder,
    /// 34: the runs of `p_outer` do not tile `p_inner` in order (an overlap, a gap, an empty run, a run past the end, rows left over).
    DigitRuns,
    /// 35: a run of `p_inner` not strictly ascending by key.
    DigitRunOrder,
    /// 36: a `C` value that is no Unicode scalar value, or the values not strictly ascending.
    DigitChar,
    /// 37: `t`, `nd` or the sum of the `C` counts is 0, or the `L` count of length 0 is not.
    DigitCounts,
    /// 38: the `W`, `L`, `C` or `P` counts do not sum within 64 bits.
    DigitOverflow,
    /// Loading: the size of this data file differs from the header's, or the file is there and the header says it was not, or the other way
    /// round (the file is stale).
    Stale(&'static str),
    /// `--lexicon-bin`: the SHA-256 of this data file differs from the header's.
    SourceHash(&'static str),
    /// Loading: the header's build settings (names, neutral delta) differ from this run's.
    Settings,
}

impl std::fmt::Display for LexbinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LexbinError::Stale(file) => write!(f, "lexicon-core.sjlx is stale: {file} is not the file it was built from (its size, or whether it is there)"),
            LexbinError::SourceHash(file) => write!(f, "lexicon-core.sjlx was not built from this {file} (SHA-256 differs)"),
            LexbinError::Settings => write!(f, "lexicon-core.sjlx was built with other settings (names layer or neutral delta)"),
            e => write!(f, "bad lexicon-core.sjlx ({e:?})"),
        }
    }
}
impl std::error::Error for LexbinError {}

type R<T> = Result<T, LexbinError>;

fn align8(x: u64) -> Option<u64> {
    x.checked_add(7).map(|v| v & !7)
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// The image of `parts` with the header `meta`, its content hash filled in (a file's image). The same parts and meta give the same bytes.
pub(crate) fn encode(parts: CoreParts, meta: &Meta) -> Vec<u8> {
    let mut out = encode_unhashed(parts, meta);
    let hash = content_hash(&out);
    out[HASH_AT..HASH_AT + 32].copy_from_slice(&hash);
    out
}

/// The bytes of `r` joined with `-`.
fn joined_len(r: &[String]) -> usize {
    r.iter().map(String::len).sum::<usize>() + r.len().saturating_sub(1)
}

/// `encode` with the hash field left zero: the image a core built from the text keeps in memory (`Core::from_parts`). Nothing reads it from a
/// file, so there is no damage for a hash to catch, and the text route does not pay for hashing it. The image is allocated once at its final
/// length and each table of `parts` is dropped as soon as its section is written, so the tables and the image are never both held whole.
pub(crate) fn encode_unhashed(parts: CoreParts, meta: &Meta) -> Vec<u8> {
    let CoreParts { max_len: _, syl_ids, syl_names, key_pool, readings, ents, words, by_word, manual, variants, colloq, colloq_syls, main_ents, overlay_bits, overlay_extra, base_pool, digits } = parts;
    drop(syl_ids);
    let mut colloq_names: Vec<(String, u32)> = colloq_syls.into_iter().collect();
    colloq_names.sort_by_key(|&(_, i)| i);
    let manual = manual.words;
    let mut lens = [0usize; NSEG];
    for (i, d) in digits.iter().enumerate() {
        lens[SEG_DIGITS + i] = d.len();
    }
    let lex_lens: [usize; SEG_DIGITS] = [
        syl_names.iter().map(|n| 4 + n.len()).sum(),
        colloq_names.iter().map(|(n, _)| 4 + n.len()).sum(),
        key_pool.len() * 4,
        readings.len() * 12,
        ents.len() * 16,
        words.len(),
        by_word.len() * 4,
        manual.iter().map(|(w, r)| 8 + w.iter().map(|c| c.len_utf8()).sum::<usize>() + joined_len(r)).sum(),
        variants.iter().map(|(_, v)| 16 + joined_len(&v.reading) + v.less.len() + v.more.len()).sum(),
        colloq.len() * 12,
        8,
        overlay_bits.len() * 8,
        overlay_extra.iter().map(|w| 4 + w.len()).sum(),
    ];
    lens[..SEG_DIGITS].copy_from_slice(&lex_lens);
    let total = lens.iter().fold(HEADER_LEN, |at, len| at.next_multiple_of(8) + len);
    let mut out = Vec::with_capacity(total);
    out.resize(HEADER_LEN, 0);
    out[..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    let tool = &meta.tool.as_bytes()[..meta.tool.len().min(TOOL_MAX)];
    out[12..16].copy_from_slice(&(tool.len() as u32).to_le_bytes());
    out[TOOL_AT..TOOL_AT + tool.len()].copy_from_slice(tool);
    for (i, (size, sha)) in meta.sources.iter().enumerate() {
        let at = SOURCES_AT + i * 40;
        out[at..at + 8].copy_from_slice(&size.to_le_bytes());
        out[at + 8..at + 40].copy_from_slice(sha);
    }
    out[SRC_PRESENT_AT..SRC_PRESENT_AT + 8].copy_from_slice(&meta.src_present.to_le_bytes());
    out[NAMES_AT..NAMES_AT + 4].copy_from_slice(&(meta.names as u32).to_le_bytes());
    out[DELTA_AT..DELTA_AT + 8].copy_from_slice(&meta.neutral_delta_bits.to_le_bytes());
    out[BASE_POOL_AT..BASE_POOL_AT + 4].copy_from_slice(&base_pool.to_le_bytes());
    // Section `i` starts here: the padding to 8, its (offset, length) in the header.
    let begin = |out: &mut Vec<u8>, i: usize| {
        let off = out.len().next_multiple_of(8);
        out.resize(off, 0);
        out[SEGS_AT + i * 16..SEGS_AT + i * 16 + 8].copy_from_slice(&(off as u64).to_le_bytes());
        out[SEGS_AT + i * 16 + 8..SEGS_AT + i * 16 + 16].copy_from_slice(&(lens[i] as u64).to_le_bytes());
    };
    let reading = |out: &mut Vec<u8>, r: &Reading| [r.key_off, r.key_len, r.start].iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    begin(&mut out, SEG_SYL_NAMES);
    syl_names.iter().for_each(|n| put_str(&mut out, n));
    drop(syl_names);
    begin(&mut out, SEG_COLLOQ_NAMES);
    colloq_names.iter().for_each(|(n, _)| put_str(&mut out, n));
    drop(colloq_names);
    begin(&mut out, SEG_KEY_POOL);
    key_pool.iter().for_each(|k| out.extend_from_slice(&k.to_le_bytes()));
    drop(key_pool);
    begin(&mut out, SEG_READINGS);
    readings.iter().for_each(|r| reading(&mut out, r));
    drop(readings);
    begin(&mut out, SEG_ENTS);
    for e in &ents {
        out.extend_from_slice(&e.off.to_le_bytes());
        out.extend_from_slice(&e.len.to_le_bytes());
        out.extend_from_slice(&e.score.to_bits().to_le_bytes());
    }
    drop(ents);
    begin(&mut out, SEG_WORDS);
    out.extend_from_slice(words.as_bytes());
    drop(words);
    begin(&mut out, SEG_BY_WORD);
    by_word.iter().for_each(|k| out.extend_from_slice(&k.to_le_bytes()));
    drop(by_word);
    begin(&mut out, SEG_MANUAL);
    for (w, r) in &manual {
        put_str(&mut out, &w.iter().collect::<String>());
        put_str(&mut out, &r.join("-"));
    }
    drop(manual);
    begin(&mut out, SEG_VARIANTS);
    for (ri, v) in &variants {
        out.extend_from_slice(&(*ri as u32).to_le_bytes());
        put_str(&mut out, &v.reading.join("-"));
        put_str(&mut out, &v.less);
        put_str(&mut out, &v.more);
    }
    drop(variants);
    begin(&mut out, SEG_COLLOQ);
    colloq.iter().for_each(|r| reading(&mut out, r));
    drop(colloq);
    begin(&mut out, SEG_MAIN_ENTS);
    out.extend_from_slice(&(main_ents as u64).to_le_bytes());
    begin(&mut out, SEG_OVERLAY_BITS);
    overlay_bits.iter().for_each(|k| out.extend_from_slice(&k.to_le_bytes()));
    drop(overlay_bits);
    begin(&mut out, SEG_OVERLAY_EXTRA);
    overlay_extra.iter().for_each(|w| put_str(&mut out, w));
    drop(overlay_extra);
    for (i, d) in digits.iter().enumerate() {
        begin(&mut out, SEG_DIGITS + i);
        out.extend_from_slice(d);
    }
    debug_assert_eq!((out.len(), out.capacity()), (total, total), "the image is exactly the length computed up front");
    out
}

/// The content hash: SHA-256 of the whole image with its hash field read as zeros.
pub(crate) fn content_hash(b: &[u8]) -> [u8; 32] {
    crate::eval::sha256_zeroed(b, HASH_AT..HASH_AT + 32)
}

/// Invariants 1-3 on an image: the length, the magic and version, the header fields, and the fixed layout. The sections as (offset, length).
pub(crate) fn container(b: &[u8]) -> R<[(usize, usize); NSEG]> {
    // The magic and the version are read before the header's length is asked for: a file of version 1, whose header is shorter, is
    // `Version` however small it is.
    if b.len() < 12 || b.len() as u64 > MAX_FILE {
        return Err(LexbinError::Size);
    }
    if &b[..8] != MAGIC {
        return Err(LexbinError::Magic);
    }
    if le32(b, 8) != VERSION {
        return Err(LexbinError::Version);
    }
    if b.len() < HEADER_LEN {
        return Err(LexbinError::Size);
    }
    let tool_len = le32(b, 12) as usize;
    let delta = f64::from_bits(le64(b, DELTA_AT));
    let header_ok = tool_len <= TOOL_MAX
        && b[TOOL_AT..TOOL_AT + tool_len].iter().all(|c| c.is_ascii_graphic() || *c == b' ')
        && b[TOOL_AT + tool_len..TOOL_AT + TOOL_MAX].iter().all(|&c| c == 0)
        && le32(b, NAMES_AT) <= 1
        && le32(b, NAMES_AT + 4) == 0
        && delta.is_finite()
        && delta >= 0.0
        && le32(b, BASE_POOL_AT + 4) == 0;
    if !header_ok {
        return Err(LexbinError::Header);
    }
    // The optional sources: only the bits this version knows, and a source marked absent has neither a size nor a hash.
    let present = le64(b, SRC_PRESENT_AT);
    let absent_clean = (REQUIRED_SOURCES..SOURCES.len()).all(|i| present >> (i - REQUIRED_SOURCES) & 1 == 1 || b[SOURCES_AT + i * 40..SOURCES_AT + (i + 1) * 40].iter().all(|&c| c == 0));
    if present & !SRC_PRESENT_MASK != 0 || !absent_clean {
        return Err(LexbinError::SrcPresent);
    }
    let bad = LexbinError::Layout;
    let mut segs = [(0usize, 0usize); NSEG];
    let mut expect = align8(HEADER_LEN as u64).ok_or(bad)?;
    for (i, seg) in segs.iter_mut().enumerate() {
        let (off, len) = (le64(b, SEGS_AT + i * 16), le64(b, SEGS_AT + i * 16 + 8));
        if off != expect || len % ELEM[i] as u64 != 0 {
            return Err(bad);
        }
        let end = off.checked_add(len).ok_or(bad)?;
        let next = if i + 1 == NSEG { end } else { align8(end).ok_or(bad)? };
        if next > b.len() as u64 {
            return Err(bad);
        }
        let (off, len, end, next) = (usize::try_from(off).map_err(|_| bad)?, usize::try_from(len).map_err(|_| bad)?, usize::try_from(end).map_err(|_| bad)?, usize::try_from(next).map_err(|_| bad)?);
        if b[end..next].iter().any(|&c| c != 0) {
            return Err(bad);
        }
        *seg = (off, len);
        expect = next as u64;
    }
    if expect != b.len() as u64 || segs[SEG_MAIN_ENTS].1 != 8 {
        return Err(bad);
    }
    Ok(segs)
}

/// One length-prefixed string at `*at` of `b`, at most `max_len` bytes; `*at` moves past it. Anything else (past the end, longer, not UTF-8)
/// is `err`, and nothing is allocated for a string that is refused.
fn one_str(b: &[u8], at: &mut usize, err: LexbinError, max_len: usize) -> R<String> {
    let len = b.get(*at..*at + 4).map(|_| le32(b, *at) as usize).ok_or(err)?;
    let s = b.get(*at + 4..).and_then(|r| r.get(..len)).filter(|_| len <= max_len).ok_or(err)?;
    *at += 4 + len;
    Ok(std::str::from_utf8(s).map_err(|_| err)?.to_string())
}

/// The length-prefixed strings of a section; anything that is not a whole number of them, not UTF-8, more than `max` of them or one longer than
/// `max_len` bytes is `err` (the caps hold before anything is allocated for the strings past them).
fn strings(b: &[u8], err: LexbinError, max: usize, max_len: usize) -> R<Vec<String>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < b.len() {
        if out.len() >= max {
            return Err(err);
        }
        out.push(one_str(b, &mut at, err, max_len)?);
    }
    Ok(out)
}

/// A reading string of a manual or variant row split into its syllables: at most `MAX_KEY_LEN` of them (counted before splitting).
fn syls_of(r: &str, err: LexbinError) -> R<Vec<String>> {
    if r.bytes().filter(|&c| c == b'-').count() >= MAX_KEY_LEN {
        return Err(err);
    }
    Ok(r.split('-').map(String::from).collect())
}

/// Borrowed view over a `Core` and its image bytes, sharing one validation implementation between `Core::validate` (which reads
/// `self.b()`) and `lexbin::open` (which validates against `&StagedMapped` before calling `staged.seal()`).
struct CoreView<'a> {
    core: &'a Core,
    b: &'a [u8],
}

impl<'a> CoreView<'a> {
    #[inline]
    fn reading(&self, i: usize) -> Reading {
        reading_at(self.b, self.core.readings, i)
    }
    #[inline]
    fn colloq_reading(&self, i: usize) -> Reading {
        reading_at(self.b, self.core.colloq, i)
    }
    #[inline]
    fn ent(&self, p: usize) -> Ent {
        let at = self.core.ents.off + p * 16;
        Ent { off: le32(self.b, at), len: le32(self.b, at + 4), score: f64::from_bits(le64(self.b, at + 8)) }
    }
    #[inline]
    fn by_word_at(&self, i: usize) -> u32 {
        le32(self.b, self.core.by_word.off + i * 4)
    }
    #[inline]
    fn pool_bytes(&self, off: u32, len: u32) -> &'a [u8] {
        let (off, len) = (off as usize, len as usize);
        if off + len > self.core.words.n {
            return &[];
        }
        self.b.get(self.core.words.off + off..self.core.words.off + off + len).unwrap_or(&[])
    }
    #[inline]
    fn pool_str(&self, off: u32, len: u32) -> &'a str {
        std::str::from_utf8(self.pool_bytes(off, len)).unwrap_or("")
    }
    #[inline]
    fn word_bytes(&self, p: usize) -> &'a [u8] {
        let e = self.ent(p);
        self.pool_bytes(e.off, e.len)
    }
    #[inline]
    fn word(&self, p: usize) -> &'a str {
        let e = self.ent(p);
        self.pool_str(e.off, e.len)
    }
    #[inline]
    fn key_of(&self, r: &Reading) -> KeyIds<'a> {
        key_at(self.b, self.core.key_pool, r)
    }
    fn find(&self, ids: &[u32]) -> Option<usize> {
        search(self.core.readings.n, |i| self.key_of(&self.reading(i)).cmp_ids(ids)).ok()
    }
    fn range(&self, r: usize) -> std::ops::Range<usize> {
        let end = if r + 1 < self.core.readings.n { self.reading(r + 1).start as usize } else { self.core.main_ents };
        self.reading(r).start as usize..end
    }
    fn colloq_range_of(&self, i: usize) -> std::ops::Range<usize> {
        let end = if i + 1 < self.core.colloq.n { self.colloq_reading(i + 1).start as usize } else { self.core.ents.n };
        self.colloq_reading(i).start as usize..end
    }
    fn word_index(&self, w: &str) -> Result<usize, usize> {
        search(self.core.by_word.n, |i| self.word_bytes(self.by_word_at(i) as usize).cmp(w.as_bytes()))
    }

    fn all_entries(&self, mut wanted: Vec<(usize, String)>) -> bool {
        wanted.sort_unstable();
        wanted.chunk_by(|a, b| a.0 == b.0).all(|run| {
            let words: std::collections::HashSet<&str> = self.range(run[0].0).map(|p| self.word(p)).collect();
            run.iter().all(|(_, w)| words.contains(w.as_str()))
        })
    }

    /// Invariants 22 and 23, entry by entry: the word of every main entry is in `by_word`, whose entry for it is the word's winner. Called with
    /// 16 (the entries' spans), 20 and 21 (`by_word` is in range, its words strictly ascending) already checked.
    fn check_entries_by_word(&self) -> R<()> {
        #[cfg(test)]
        if by_word_search::forced() {
            return self.search_every_entry();
        }
        let core = self.core;
        // One bit per entry: `by_word` names it. Each word is in `by_word` once, so a search for the word of a named entry finds the place that
        // names it, and an entry is no better than itself: both invariants hold for it without the search. Most entries are named (a word with one
        // reading has one entry). Sized by the entry section's length, never by a count read in the image.
        let mut named = vec![0u64; core.ents.n.div_ceil(64)];
        for i in 0..core.by_word.n {
            let p = self.by_word_at(i) as usize;
            named[p / 64] |= 1 << (p % 64);
        }
        for p in (0..core.main_ents).filter(|p| named[p / 64] >> (p % 64) & 1 == 0) {
            #[cfg(test)]
            by_word_search::searched();
            let Ok(i) = self.word_index(self.word(p)) else { return Err(LexbinError::ByWordMissing) };
            // The winner: the highest score of the word, a tie going to the row first in the file (the smallest pool offset).
            let (e, x) = (self.ent(p), self.ent(self.by_word_at(i) as usize));
            if e.score > x.score || (e.score == x.score && e.off < x.off) {
                return Err(LexbinError::ByWordWinner);
            }
        }
        Ok(())
    }

    fn validate_variants(&self) -> R<()> {
        let bad = Err(LexbinError::Variants);
        let v = &self.core.variants;
        if v.len() > MAX_VARIANTS {
            return bad;
        }
        for (ri, row) in v {
            if *ri >= self.core.readings.n || row.less == row.more || self.key_of(&self.reading(*ri)).cmp_ids(&self.core.ids(&row.reading)).is_ne() {
                return bad;
            }
        }
        if !self.all_entries(v.iter().flat_map(|(ri, r)| [(*ri, r.less.clone()), (*ri, r.more.clone())]).collect()) {
            return bad;
        }
        let mut keys: Vec<(usize, &str)> = v.iter().map(|(ri, r)| (*ri, r.less.as_str())).collect();
        keys.sort_unstable();
        if keys.windows(2).any(|p| p[0] == p[1]) {
            return bad;
        }
        let mut less: Vec<&str> = v.iter().map(|(_, r)| r.less.as_str()).collect();
        less.sort_unstable();
        if v.iter().any(|(_, r)| less.binary_search(&r.more.as_str()).is_ok()) {
            return bad;
        }
        Ok(())
    }

    fn validate(&self, build_fences: bool) -> R<(Option<crate::digits::Head>, Option<crate::digits::DigitFences>)> {
        use LexbinError as E;
        let b = self.b;
        let core = self.core;
        container(b)?;
        // B: syllables.
        let s = core.syl_names.len();
        if s == 0 || !core.syl_names.iter().all(|n| name_ok(n)) || core.syl_ids.len() != s {
            return Err(E::SylNames);
        }
        // A repeated colloquial name makes the map shorter than the section, and the last name's number (S + its index) is then S + c or
        // more: the range check below refuses it.
        let c = core.colloq_syls.len();
        if !core.colloq_syls.keys().all(|n| name_ok(n) && !core.syl_ids.contains_key(n)) || !core.colloq_syls.values().all(|&i| (i as usize) >= s && (i as usize) < s + c) {
            return Err(E::ColloqSyls);
        }
        if (s as u64) + (c as u64) >= u32::MAX as u64 {
            return Err(E::SylCount);
        }
        // C: keys and readings (main readings, then colloquial ones: they tile the key pool in that order).
        let mut key_at_pos: u64 = 0;
        let mut walk = |n: usize, at: &dyn Fn(usize) -> Reading, max_id: usize| -> R<()> {
            let mut prev: Option<Reading> = None;
            for i in 0..n {
                let r = at(i);
                if r.key_len == 0 || r.key_len as usize > MAX_KEY_LEN {
                    return Err(E::KeyLen);
                }
                if r.key_off as u64 != key_at_pos || key_at_pos + r.key_len as u64 > core.key_pool.n as u64 {
                    return Err(E::KeyPool);
                }
                key_at_pos += r.key_len as u64;
                let key = self.key_of(&r);
                if key.iter().any(|k| k as usize >= max_id) {
                    return Err(E::KeyIds);
                }
                if prev.is_some_and(|p| self.key_of(&p) >= key) {
                    return Err(E::KeyOrder);
                }
                prev = Some(r);
            }
            Ok(())
        };
        walk(core.readings.n, &|i| self.reading(i), s)?;
        walk(core.colloq.n, &|i| self.colloq_reading(i), s + c)?;
        if key_at_pos != core.key_pool.n as u64 {
            return Err(E::KeyPool);
        }
        let n = core.ents.n;
        let starts_ok = |cnt: usize, at: &dyn Fn(usize) -> Reading, first: usize, end: usize| {
            cnt > 0 && at(0).start as usize == first && (1..cnt).all(|i| at(i).start > at(i - 1).start) && (at(cnt - 1).start as usize) < end
        };
        if core.main_ents > n || !starts_ok(core.readings.n, &|i| self.reading(i), 0, core.main_ents) {
            return Err(E::Readings);
        }
        if if core.colloq.n == 0 { core.main_ents != n } else { !starts_ok(core.colloq.n, &|i| self.colloq_reading(i), core.main_ents, n) } {
            return Err(E::Colloq);
        }
        // D: entries and strings.
        let pool = b.get(core.words.off..core.words.off + core.words.n).unwrap_or(&[]);
        let Ok(pool) = std::str::from_utf8(pool) else { return Err(E::PoolUtf8) };
        for p in 0..n {
            let e = self.ent(p);
            let end = e.off as u64 + e.len as u64;
            if e.len == 0 || end > pool.len() as u64 || !pool.is_char_boundary(e.off as usize) || !pool.is_char_boundary(end as usize) || !e.score.is_finite() {
                return Err(E::Entry);
            }
        }
        // Invariant 18: one character per syllable, the colloquial rows and (the shipped data's self-check holds for them too) the main entries.
        let ranges = (0..core.readings.n).map(|r| (self.range(r), self.reading(r).key_len)).chain((0..core.colloq.n).map(|i| (self.colloq_range_of(i), self.colloq_reading(i).key_len)));
        for (range, klen) in ranges {
            if range.clone().skip(1).any(|p| self.ent(p).score > self.ent(p - 1).score) {
                return Err(E::ScoreOrder);
            }
            if range.into_iter().any(|p| self.word(p).chars().count() != klen as usize) {
                return Err(E::WordLen);
            }
        }
        if core.base_pool as usize > pool.len() {
            return Err(E::BasePool);
        }
        // E: by_word.
        let w = core.by_word.n;
        if (0..w).any(|i| self.by_word_at(i) as usize >= core.main_ents) {
            return Err(E::ByWordRange);
        }
        if (1..w).any(|i| self.word_bytes(self.by_word_at(i - 1) as usize) >= self.word_bytes(self.by_word_at(i) as usize)) {
            return Err(E::ByWordOrder);
        }
        self.check_entries_by_word()?;
        // F: bits, extra words, variant rows, manual rows.
        if core.overlay_bits.n != w / 64 + 1 || le64(b, core.overlay_bits.off + w / 64 * 8) >> (w % 64) != 0 {
            return Err(E::OverlayBits);
        }
        let x = &core.overlay_extra;
        if x.len() > MAX_OVERLAY_EXTRA || x.iter().any(|s| s.is_empty() || self.word_index(s).is_ok()) || x.windows(2).any(|p| p[0] >= p[1]) {
            return Err(E::OverlayExtra);
        }
        self.validate_variants()?;
        let m = &core.manual.words;
        if m.len() > MAX_MANUAL {
            return Err(E::Manual);
        }
        let mut wanted = Vec::with_capacity(m.len());
        for (wd, r) in m {
            let ri = self.find(&core.ids(r)).filter(|_| wd.len() == r.len() && r.iter().all(|s| core.syl_ids.contains_key(s))).ok_or(E::Manual)?;
            wanted.push((ri, wd.iter().collect::<String>()));
        }
        if !self.all_entries(wanted) {
            return Err(E::Manual);
        }
        // G: the digit table (invariants 29-38, `digits::check_with_fences`), and no table in a file whose `digits.tsv` is marked absent.
        let (head, fences) = match crate::digits::check_with_fences(b, &core.digits, build_fences)? {
            Some((h, f)) => (Some(h), f),
            None => (None, None),
        };
        if head.is_some() && core.meta.src_present >> (SRC_DIGITS - REQUIRED_SOURCES) & 1 == 0 {
            return Err(E::DigitPresence);
        }
        Ok((head, fences))
    }
}

fn decode_with_bytes(b: &[u8], bytes: CoreBytes) -> R<Core> {
    let segs = container(b)?;
    let sec = |i: usize| &b[segs[i].0..segs[i].0 + segs[i].1];
    let tab = |i: usize| Tab { off: segs[i].0, n: segs[i].1 / ELEM[i] };
    let syl_names = strings(sec(SEG_SYL_NAMES), LexbinError::SylNames, MAX_SYLS, usize::MAX)?;
    let colloq_names = strings(sec(SEG_COLLOQ_NAMES), LexbinError::ColloqSyls, MAX_SYLS - syl_names.len(), usize::MAX)?;
    let syl_ids: HashMap<String, u32> = syl_names.iter().enumerate().map(|(i, n)| (n.clone(), i as u32)).collect();
    let colloq_syls: HashMap<String, u32> = colloq_names.iter().enumerate().map(|(i, n)| (n.clone(), (syl_names.len() + i) as u32)).collect();
    // A repeated name leaves the map shorter than the list: `Core::validate` refuses it (invariants 5, 6).
    // The key pool is read in place (`Core::key_of`): nothing of it is copied to the heap.
    let key_pool = tab(SEG_KEY_POOL);
    let readings = tab(SEG_READINGS);
    let max_len = (0..readings.n).map(|i| le32(b, readings.off + i * 12 + 4) as usize).max().unwrap_or(0);
    let manual_strs = strings(sec(SEG_MANUAL), LexbinError::Manual, 2 * MAX_MANUAL, usize::MAX)?;
    if manual_strs.len() % 2 != 0 {
        return Err(LexbinError::Manual);
    }
    let mut manual = ManualSet { words: Vec::with_capacity(manual_strs.len() / 2), ..Default::default() };
    for p in manual_strs.chunks_exact(2) {
        if p[0].chars().count() > MAX_KEY_LEN {
            return Err(LexbinError::Manual);
        }
        manual.words.push((p[0].chars().collect(), syls_of(&p[1], LexbinError::Manual)?));
    }
    let mut variants = Vec::new();
    let vb = sec(SEG_VARIANTS);
    let mut at = 0;
    while at < vb.len() {
        let bad = LexbinError::Variants;
        if variants.len() >= MAX_VARIANTS {
            return Err(bad);
        }
        let ri = vb.get(at..at + 4).map(|_| le32(vb, at) as usize).ok_or(bad)?;
        at += 4;
        let reading = syls_of(&one_str(vb, &mut at, bad, usize::MAX)?, bad)?;
        let less = one_str(vb, &mut at, bad, MAX_WORD_BYTES)?;
        let more = one_str(vb, &mut at, bad, MAX_WORD_BYTES)?;
        variants.push((ri, VariantRow { reading, less, more }));
    }
    let main_ents = usize::try_from(le64(sec(SEG_MAIN_ENTS), 0)).map_err(|_| LexbinError::Readings)?;
    let overlay_extra: Box<[Box<str>]> = strings(sec(SEG_OVERLAY_EXTRA), LexbinError::OverlayExtra, MAX_OVERLAY_EXTRA, usize::MAX)?.into_iter().map(String::into_boxed_str).collect();
    let meta = Meta {
        tool: std::str::from_utf8(&b[TOOL_AT..TOOL_AT + le32(b, 12) as usize]).map_err(|_| LexbinError::Header)?.to_string(),
        sources: std::array::from_fn(|i| {
            let at = SOURCES_AT + i * 40;
            (le64(b, at), b[at + 8..at + 40].try_into().unwrap_or([0; 32]))
        }),
        src_present: le64(b, SRC_PRESENT_AT),
        names: le32(b, NAMES_AT) == 1,
        neutral_delta_bits: le64(b, DELTA_AT),
    };
    let base_pool = le32(b, BASE_POOL_AT);
    let (ents, words, by_word, colloq, overlay_bits) = (tab(SEG_ENTS), tab(SEG_WORDS), tab(SEG_BY_WORD), tab(SEG_COLLOQ), tab(SEG_OVERLAY_BITS));
    let digits: crate::digits::Secs = std::array::from_fn(|i| segs[SEG_DIGITS + i]);
    Ok(Core {
        bytes,
        max_len,
        syl_ids,
        syl_names,
        key_pool,
        readings,
        ents,
        words,
        by_word,
        manual,
        variants,
        colloq,
        colloq_syls,
        main_ents,
        overlay_bits,
        overlay_extra,
        base_pool,
        digits,
        digits_head: None,
        digits_fences: None,
        meta,
        image_hash: None,
        first_syl_off: Box::new([]),
        by_word_fence: Box::new([]),
    })
}

/// The core of an image: the header and the layout checked (`container`), the heap tables decoded, the large tables located. Neither the hash nor
/// `Core::validate` is run here (`parse` runs both). Nothing here panics on any bytes, and what it allocates is bounded by the caps counted
/// here (`MAX_SYLS`, the row caps of invariants 25-27, the character counts of manual words and the syllable counts of manual and variant readings, `MAX_WORD_BYTES` for variant words): a small constant
/// multiple of the sections' length, never a count read in the image.
pub(crate) fn decode(bytes: CoreBytes) -> R<Core> {
    let mut core = {
        let owned_buf;
        let b: &[u8] = match &bytes {
            CoreBytes::Owned(b) => &b[..],
            CoreBytes::Cached(bf) => {
                let mut v = vec![0u8; bf.len()];
                bf.read_direct_exact_at(0, &mut v);
                owned_buf = v;
                &owned_buf[..]
            }
        };
        decode_with_bytes(b, CoreBytes::Owned(crate::OwnedBytes::Heap(Box::new([]))))?
    };
    core.bytes = bytes;
    Ok(core)
}

/// The loader's order on an image (docs/spec/lexicon-binary.md §4): the header's bounds, the content hash, then every structural check. The
/// hash only guards against damage: the structural checks run whatever it says.
pub(crate) fn parse(bytes: CoreBytes) -> R<Core> {
    {
        let owned_buf;
        let b: &[u8] = match &bytes {
            CoreBytes::Owned(b) => &b[..],
            CoreBytes::Cached(bf) => {
                let mut v = vec![0u8; bf.len()];
                bf.read_direct_exact_at(0, &mut v);
                owned_buf = v;
                &owned_buf[..]
            }
        };
        container(b)?;
        if b[HASH_AT..HASH_AT + 32] != content_hash(b) {
            return Err(LexbinError::Hash);
        }
    }
    crate::lap!("lexbin_hash");
    let mut core = decode(bytes)?;
    crate::lap!("lexbin_decode");
    core.validate_mut()?;
    crate::lap!("lexbin_validate");
    Ok(core)
}

/// Whether `n` has the form of a syllable name (invariant 5): nonempty, at most `MAX_SYL_BYTES`, no `-`, no control character.
pub(crate) fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= MAX_SYL_BYTES && !n.contains('-') && !n.chars().any(char::is_control)
}

impl Core {
    /// Every check of docs/spec/lexicon-binary.md §4 but the content hash (invariant 4, which `parse` checks before decoding: an image built in
    /// memory from the text has none): invariants 1-3 and 5-38, in that order (28 with the header, in `container`). Runs in the tests on the core built from the text.
    #[cfg(test)]
    pub(crate) fn validate(&self) -> R<()> {
        let img = self.image();
        CoreView { core: self, b: &img }.validate(false).map(|_| ())
    }

    /// Runs `validate` against `self`'s bytes and caches the validated `digits::Head` on `self`.
    fn validate_mut(&mut self) -> R<()> {
        let ((head, fences), dirs) = match &self.bytes {
            CoreBytes::Owned(b) => {
                let hf = CoreView { core: self, b }.validate(false)?;
                let d = self.compute_lookup_dirs(b);
                (hf, d)
            }
            CoreBytes::Cached(bf) => {
                let mut v = vec![0u8; bf.len()];
                bf.read_direct_exact_at(0, &mut v);
                let hf = CoreView { core: self, b: &v }.validate(false)?;
                let d = self.compute_lookup_dirs(&v);
                (hf, d)
            }
        };
        self.digits_head = head;
        self.digits_fences = fences.map(Box::new);
        self.first_syl_off = dirs.0;
        self.by_word_fence = dirs.1;
        Ok(())
    }

    /// Runs `validate` against an external slice `b` (used by `lexbin::open` to validate `&TempMapped` before dropping it),
    /// caching the validated `digits::Head`, optional `DigitFences`, and L1 lookup directories on `self`.
    fn validate_on(&mut self, b: &[u8], build_fences: bool) -> R<()> {
        let (head, fences) = CoreView { core: self, b }.validate(build_fences)?;
        self.digits_head = head;
        self.digits_fences = fences.map(Box::new);
        self.build_lookup_dirs(b);
        Ok(())
    }

    /// The tables of this core, decoded to the heap (`encode` of them and this core's `meta` is its image again).
    /// Reads directly via `read_direct_exact_at` on `CoreBytes::Cached` so `BlockCache` stays unpolluted (`SEC-3A-08`).
    pub(crate) fn to_parts(&self) -> CoreParts {
        match &self.bytes {
            CoreBytes::Owned(b) => {
                let words = String::from_utf8_lossy(b.get(self.words.off..self.words.off + self.words.n).unwrap_or(&[])).into_owned();
                CoreParts {
                    max_len: self.max_len,
                    syl_ids: self.syl_ids.clone(),
                    syl_names: self.syl_names.clone(),
                    key_pool: (0..self.key_pool.n).map(|i| le32(b, self.key_pool.off + i * 4)).collect(),
                    readings: (0..self.readings.n).map(|i| reading_at(b, self.readings, i)).collect(),
                    ents: (0..self.ents.n).map(|p| {
                        let at = self.ents.off + p * 16;
                        Ent { off: le32(b, at), len: le32(b, at + 4), score: f64::from_bits(le64(b, at + 8)) }
                    }).collect(),
                    words,
                    by_word: (0..self.by_word.n).map(|i| le32(b, self.by_word.off + i * 4)).collect(),
                    manual: self.manual.clone(),
                    variants: self.variants.clone(),
                    colloq: (0..self.colloq.n).map(|i| reading_at(b, self.colloq, i)).collect(),
                    colloq_syls: self.colloq_syls.clone(),
                    main_ents: self.main_ents,
                    overlay_bits: (0..self.overlay_bits.n).map(|i| le64(b, self.overlay_bits.off + i * 8)).collect(),
                    overlay_extra: self.overlay_extra.clone(),
                    base_pool: self.base_pool,
                    digits: self.digits.map(|(off, len)| b.get(off..).and_then(|r| r.get(..len)).unwrap_or(&[]).to_vec()),
                }
            }
            CoreBytes::Cached(bf) => {
                let read_sec = |off: usize, n: usize, elem: usize| -> Vec<u8> {
                    let bytes = n.checked_mul(elem).unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                    let mut buf = vec![0u8; bytes];
                    bf.read_direct_exact_at(off, &mut buf);
                    buf
                };
                let words_raw = read_sec(self.words.off, self.words.n, 1);
                let words = String::from_utf8(words_raw).unwrap_or_else(|_| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                let kp_raw = read_sec(self.key_pool.off, self.key_pool.n, 4);
                let key_pool = kp_raw.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                let rd_raw = read_sec(self.readings.off, self.readings.n, 12);
                let readings = rd_raw
                    .chunks_exact(12)
                    .map(|c| Reading {
                        key_off: u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                        key_len: u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                        start: u32::from_le_bytes([c[8], c[9], c[10], c[11]]),
                    })
                    .collect();
                let ent_raw = read_sec(self.ents.off, self.ents.n, 16);
                let ents = ent_raw
                    .chunks_exact(16)
                    .map(|c| Ent {
                        off: u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                        len: u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                        score: f64::from_bits(u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]])),
                    })
                    .collect();
                let bw_raw = read_sec(self.by_word.off, self.by_word.n, 4);
                let by_word = bw_raw.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                let col_raw = read_sec(self.colloq.off, self.colloq.n, 12);
                let colloq = col_raw
                    .chunks_exact(12)
                    .map(|c| Reading {
                        key_off: u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                        key_len: u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                        start: u32::from_le_bytes([c[8], c[9], c[10], c[11]]),
                    })
                    .collect();
                let ob_raw = read_sec(self.overlay_bits.off, self.overlay_bits.n, 8);
                let overlay_bits = ob_raw
                    .chunks_exact(8)
                    .map(|c| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
                    .collect();
                let digits = self.digits.map(|(off, len)| read_sec(off, len, 1));
                CoreParts {
                    max_len: self.max_len,
                    syl_ids: self.syl_ids.clone(),
                    syl_names: self.syl_names.clone(),
                    key_pool,
                    readings,
                    ents,
                    words,
                    by_word,
                    manual: self.manual.clone(),
                    variants: self.variants.clone(),
                    colloq,
                    colloq_syls: self.colloq_syls.clone(),
                    main_ents: self.main_ents,
                    overlay_bits,
                    overlay_extra: self.overlay_extra.clone(),
                    base_pool: self.base_pool,
                    digits,
                }
            }
        }
    }

    /// This core's image (`encode` of `to_parts` and `meta`). Reads directly via `read_direct_exact_at` on `CoreBytes::Cached` (`SEC-3A-08`).
    #[cfg(test)]
    pub(crate) fn image(&self) -> std::borrow::Cow<'_, [u8]> {
        match &self.bytes {
            CoreBytes::Owned(b) => std::borrow::Cow::Borrowed(b),
            CoreBytes::Cached(bf) => {
                let mut v = vec![0u8; bf.len()];
                bf.read_direct_exact_at(0, &mut v);
                std::borrow::Cow::Owned(v)
            }
        }
    }
}

pub(crate) enum OpenSource {
    File(std::fs::File, std::fs::Metadata),
    NotFound,
    NotRegular,
    Io(std::io::ErrorKind),
}

/// Opens `path` once with `O_NONBLOCK` on Unix (preventing FIFOs from blocking) and verifies `fstat` (`meta.is_file()`).
pub(crate) fn open_source(path: &Path) -> OpenSource {
    #[cfg(unix)]
    let res = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(crate::mmap::O_NONBLOCK).open(path)
    };
    #[cfg(not(unix))]
    let res = std::fs::File::open(path);
    let f = match res {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return OpenSource::NotFound,
        Err(e) => return OpenSource::Io(e.kind()),
    };
    let meta = match f.metadata() {
        Ok(m) => m,
        Err(e) => return OpenSource::Io(e.kind()),
    };
    if !meta.is_file() {
        return OpenSource::NotRegular;
    }
    OpenSource::File(f, meta)
}

/// The core loaded from `path` (docs/spec/lexicon-binary.md §5), read as `mode` says (docs/spec/c-abi.md §5.6). Both modes open the file
/// once, map it read-only and run the same checks on that mapping (`check_mapped`). Memory first: the mapping is temporary (`TempMapped`),
/// dropped completely after the checks (zero persistent VMA), and the exact same open `File` handle is wrapped in `CoreBytes::Cached(BlockFile)`.
/// Speed first: the checked mapping itself is sealed and kept (`StagedMapped` -> `seal()` -> `Mapped`), so the bytes read for as long as the
/// core lives are the bytes the checks read; nothing is mapped a second time. Any difference is an error: never the text route instead.
pub(crate) fn open(path: &Path, data_dir: &Path, names: bool, neutral_delta: f64, verify_hashes: bool, mode: crate::engine::AssetMode) -> R<Core> {
    let map_err = |e| match e {
        crate::mmap::MapError::Io => LexbinError::Io,
        crate::mmap::MapError::Empty | crate::mmap::MapError::TooLarge => LexbinError::Size,
    };
    if mode == crate::engine::AssetMode::SpeedFirst {
        // SAFETY: the file must not be truncated or rewritten in place while the mapping lives (the engine's life in this mode): a page past a
        // new end is a SIGBUS, which is this mode's stated posture (docs/spec/models.md §2.2). The App's copy is replaced with the whole bundle,
        // by rename, and `write_atomic` (the only writer here) renames a new file over it (docs/spec/lexicon-binary.md §6). Every read of the
        // mapped bytes goes through checked indexing (`get`, `le32`/`le64`), so changed contents give wrong scores, never an out-of-bounds read.
        let staged = unsafe { crate::mmap::StagedMapped::open_bounded(path, Some(MAX_FILE)) }.map_err(map_err)?;
        crate::lap!("lexbin_map");
        let mut core = check_mapped(&staged, data_dir, names, neutral_delta, verify_hashes, false)?;
        core.bytes = CoreBytes::Owned(crate::OwnedBytes::Map(staged.seal()));
        return Ok(core);
    }
    let (file, len) = crate::mmap::open_regular_file(path, Some(MAX_FILE)).map_err(map_err)?;
    // SAFETY: the file must not be rewritten in place or truncated while `TempMapped` is alive. The App's copy is replaced with the whole
    // bundle, by rename, and `write_atomic` (the only writer here) renames a new file over it (docs/spec/lexicon-binary.md §6). Everything
    // else is the operator's promise, not something this code can enforce. `temp` is declared strictly after `file` so error-path drop
    // unmaps before closing `file` (`SEC-3A-02`).
    let temp = unsafe { crate::mmap::TempMapped::from_open_file(&file, len) }.map_err(map_err)?;
    crate::lap!("lexbin_map");
    let mut core = check_mapped(&temp, data_dir, names, neutral_delta, verify_hashes, true)?;
    drop(temp);
    core.bytes = CoreBytes::Cached(crate::block_cache::BlockFile::from_open_file(std::sync::Arc::new(file), len));
    Ok(core)
}

/// The checks of `open` on the mapped image `b`: container, hash, decode, `validate_on`, build settings `names`/`neutral_delta`, source sizes
/// in `data_dir`, and with `verify_hashes` their SHA-256; an optional source `digits.tsv` the header marks absent must not be there
/// (`NotFound`; anything else is `Stale`), one it marks present must be. The core returned has empty placeholder bytes and its image hash set.
fn check_mapped(b: &[u8], data_dir: &Path, names: bool, neutral_delta: f64, verify_hashes: bool, build_fences: bool) -> R<Core> {
    container(b)?;
    let image_hash: [u8; 32] = b.get(HASH_AT..HASH_AT + 32).and_then(|h| h.try_into().ok()).ok_or(LexbinError::Size)?;
    if image_hash != content_hash(b) {
        return Err(LexbinError::Hash);
    }
    crate::lap!("lexbin_hash");
    let mut core = decode_with_bytes(b, CoreBytes::Owned(crate::OwnedBytes::Heap(Box::new([]))))?;
    crate::lap!("lexbin_decode");
    core.validate_on(b, build_fences)?;
    crate::lap!("lexbin_validate");
    if core.meta.names != names || core.meta.neutral_delta_bits != neutral_delta.to_bits() {
        return Err(LexbinError::Settings);
    }
    let present = |i: usize| i < REQUIRED_SOURCES || core.meta.src_present >> (i - REQUIRED_SOURCES) & 1 == 1;
    let mut opened: Vec<(usize, &'static str, std::fs::File, u64)> = Vec::with_capacity(SOURCES.len());
    for (i, file) in SOURCES.iter().enumerate() {
        let p = data_dir.join(file);
        if !present(i) {
            if !matches!(std::fs::symlink_metadata(&p), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                return Err(LexbinError::Stale(file));
            }
            continue;
        }
        let (f, meta) = match open_source(&p) {
            OpenSource::File(f, meta) => (f, meta),
            OpenSource::NotFound | OpenSource::NotRegular | OpenSource::Io(_) => return Err(LexbinError::Stale(file)),
        };
        if meta.len() != core.meta.sources[i].0 {
            return Err(LexbinError::Stale(file));
        }
        if verify_hashes {
            opened.push((i, file, f, meta.len()));
        }
    }
    if verify_hashes {
        use std::io::Read;
        for (i, file, mut f, len) in opened {
            let mut text = Vec::with_capacity(len.min(MAX_FILE) as usize);
            f.read_to_end(&mut text).map_err(|_| LexbinError::Stale(file))?;
            if crate::eval::sha256(&text) != core.meta.sources[i].1 {
                return Err(LexbinError::SourceHash(file));
            }
        }
    }
    crate::lap!("lexbin_sources");
    core.image_hash = Some(image_hash);
    Ok(core)
}

/// The image of the always-on lexicon of `data_dir` built from its text (the engine's text route, names on, the current neutral delta), with
/// the sources' sizes and hashes in its header; checked by `parse` (the same checks as loading) before it is returned. The digit table is
/// `DigitTable::parse` of `digits.tsv`, as the engine reads it without this file: no such file is recorded as absent and the image holds no
/// table; a file that is there and gives no table (malformed, or not UTF-8) is recorded with its size and hash and the image holds no table
/// either. Any other failure to read it is an error.
pub fn build_image(data_dir: &Path) -> Result<Vec<u8>, String> {
    let mut opened: [Option<(std::fs::File, u64)>; SOURCES.len()] = Default::default();
    for (i, file) in SOURCES.iter().enumerate() {
        match open_source(&data_dir.join(file)) {
            OpenSource::File(f, meta) => opened[i] = Some((f, meta.len())),
            OpenSource::NotFound if i >= REQUIRED_SOURCES => {}
            OpenSource::NotFound => return Err(format!("cannot read {file} ({:?})", std::io::ErrorKind::NotFound)),
            OpenSource::NotRegular => return Err(format!("cannot read {file}: not a regular file")),
            OpenSource::Io(kind) => return Err(format!("cannot read {file} ({kind:?})")),
        }
    }
    let lex = crate::engine::load_lexicon_core_text(data_dir, true).map_err(|e| e.to_string())?;
    let mut meta = Meta { neutral_delta_bits: crate::tone3::neutral_delta().to_bits(), ..Meta::default() };
    let mut parts = lex.core.to_parts();
    for (i, file) in SOURCES.iter().enumerate() {
        let Some((mut f, len)) = opened[i].take() else { continue };
        use std::io::Read;
        let mut text = Vec::with_capacity(len.min(MAX_FILE) as usize);
        f.read_to_end(&mut text).map_err(|e| format!("cannot read {file} ({:?})", e.kind()))?;
        meta.sources[i] = (text.len() as u64, crate::eval::sha256(&text));
        if i == SRC_DIGITS {
            meta.src_present |= 1 << (i - REQUIRED_SOURCES);
            if let Some(t) = std::str::from_utf8(&text).ok().and_then(crate::digits::DigitTable::parse) {
                parts.digits = t.sections().map(|s| s.into_owned());
            }
        }
    }
    let image = encode(parts, &meta);
    parse(CoreBytes::Owned(image.clone().into_boxed_slice().into())).map_err(|e| format!("the built image fails its own checks: {e}"))?;
    Ok(image)
}

/// Writes `image` to `out` by writing a new file in the same folder, running `check(&tmp)` after `sync_all`, and only then renaming it over
/// `out`: `out` itself is never opened for writing (another process may have it mapped). The new file is removed when anything after creating
/// it fails (leaving any pre-existing `out` untouched); a file already at the temporary name (`create_new` refuses it) is not this call's and
/// is left alone.
pub fn write_atomic_checked<F: FnOnce(&Path) -> Result<(), String>>(out: &Path, image: &[u8], check: F) -> Result<(), String> {
    use std::io::Write;
    let dir = out.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = out.file_name().ok_or("the output path has no file name")?.to_string_lossy().into_owned();
    let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
    let fail = |e: std::io::Error| format!("cannot write {name} ({:?})", e.kind());
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(fail)?;
    let res = (|| -> Result<(), String> {
        f.write_all(image).map_err(&fail)?;
        f.sync_all().map_err(&fail)?;
        drop(f);
        check(&tmp)?;
        std::fs::rename(&tmp, out).map_err(&fail)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Writes `image` to `out` atomically via [`write_atomic_checked`] with no extra post-write check.
pub fn write_atomic(out: &Path, image: &[u8]) -> Result<(), String> {
    write_atomic_checked(out, image, |_| Ok(()))
}

/// `parse` of `bytes` (a copy): `Ok` when a loader would accept the image (the build settings and source files aside).
pub fn check_image(bytes: &[u8]) -> Result<(), LexbinError> {
    parse(CoreBytes::Owned(crate::OwnedBytes::Heap(bytes.into()))).map(|_| ())
}

#[cfg(test)]
mod by_word_search;
#[cfg(test)]
mod tests;
