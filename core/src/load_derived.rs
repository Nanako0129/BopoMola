//! What a load would work out from the 32 MB of `bopomola-data.txt`, precompiled (docs/spec/load-derived-binary.md): `load-derived.sjld`, magic
//! `SJLD0001`, little-endian. It holds the reading table of the always-on lexicon (docs/spec/decoder.md §5: `reading::Parts`) and, for each word-boost
//! table of the data folder and of the packs, the SHA-256 of the bytes whose every row was found in the lexicon's files. `build_image` makes it with the
//! functions an engine without the file runs.
//!
//! The file is small: it is read whole, once, and closed; the hash, the checks and the tables all come from those bytes. A file that fails a check fails
//! `load_lm`. A text file beside it that is no longer the one it was made from is no failure: that part is worked out from the text, as without the file.
//! R2: errors carry a kind only.

use crate::engine::PACK_ALL;
use crate::reading::{Parts, ReadingDecode, MASS_MIN_DEDUCTION};
use crate::{le32, le64, Lexicon};
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"SJLD0001";
pub const VERSION: u32 = 1;
/// The file's name in the lexicon's data folder, beside `lexicon-core.sjlx`.
pub const FILE: &str = "load-derived.sjld";
/// The builder's version string in the header (no date or host: two builds of one commit are the same bytes).
pub const TOOL: &str = concat!("shanjie loadderived ", env!("CARGO_PKG_VERSION"));
/// The version of the derivation. Add one when any of this changes, and one to `packaging/linux/data-abi` with it (a package of data and one of the
/// engine are installed apart): in `reading`, `LEX_FLOOR`, `is_floor`, `is_floor_pair`, `no_count_score`, `ByChar`, `build_floor_mc`, the rows
/// `MultiRows::read` takes, `for_each_line`, `MASS_MIN_DEDUCTION`, `MASS_EPS`, `mass_adopts`, `TONE_MARKS`, `SANDHI`, `parse_exempt`,
/// `with_mass_from_reader`, `with_syllable_norm`, `logp_with`, and `engine::load_reading_decode`, which runs them in order; the lexicon's `single_readings`, `syllable_score` and `best_word_score`; and for the boost
/// tables `engine::check_word_boost_rows` with its tags (`COLLOQ_TAG`, `SCHOOL_LIST_TAG`) and `WordBoost::parse_rows`. Not `LAMBDA`, `CAP`,
/// `AUTO_FLOOR_CAP` and `WORD_BOOST`, which come after the look-up. The test `the_fixed_input_builds_the_pinned_image` fails when the derivation changes
/// and this does not.
pub const DERIVE_VERSION: u32 = 1;
/// The largest file accepted. The three sections at their limits take a little over half of it.
pub const MAX_FILE: u64 = 4 << 20;
/// The most pairs of `floor_mc` and of `mass`.
const MAX_PAIRS: usize = 65_536;

const TOOL_AT: usize = 16;
const TOOL_MAX: usize = 64;
const DERIVE_AT: usize = 80;
const FLAGS_AT: usize = 84;
const NO_COUNT_AT: usize = 88;
const LEX_HASH_AT: usize = 96;
const EXEMPT_HASH_AT: usize = 128;
const BOOST_AT: usize = 160;
const SLOT: usize = 40;
/// `word-boost.tsv`, then one slot for each bit a pack mask can have, whether this engine knows a pack of that bit or not: a new pack is no new format, and a
/// file made with it is read by an engine without it.
const SLOTS: usize = 1 + u32::BITS as usize;
const SEGS_AT: usize = 1480;
const NSEG: usize = 3;
const HASH_AT: usize = 1528;
const HEADER_LEN: usize = 1560;
/// Every element: a syllable id, a character (0 in `norm`), an f64.
const ELEM: usize = 16;
const HAS_NO_COUNT: u32 = 1;
const _: () = assert!(BOOST_AT + SLOTS * SLOT == SEGS_AT && SEGS_AT + NSEG * 16 == HASH_AT && HASH_AT + 32 == HEADER_LEN);

/// Why a file is refused, in the order of the checks (docs/spec/load-derived-binary.md §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadDerivedError {
    /// It cannot be opened or read, or is no regular file.
    Io,
    /// Shorter than the header, over `MAX_FILE`, or not the length it had when it was opened.
    Size,
    Magic,
    Version,
    /// The tool string, or a flag that has no meaning.
    Header,
    /// A section that does not start where the one before ends or is no whole number of elements, or bytes after the last.
    Layout,
    /// More elements than a section may have.
    Limits,
    /// The content hash.
    Hash,
    DeriveVersion,
    /// The hash of the lexicon file or of the exemption list is all zeros.
    ZeroHash,
    /// This run's lexicon was built from the text.
    LexiconNotMapped,
    /// Another `lexicon-core.sjlx`.
    LexHash,
    /// The slots of the boost tables.
    BoostSlots,
    /// The no-count score: not finite, or bits or elements without one.
    NoCount,
    /// A syllable the lexicon does not have, or no character.
    Range,
    /// A section not strictly ascending.
    Order,
    /// A value that is not finite or past what the rules can give.
    Value,
}

impl std::fmt::Display for LoadDerivedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad {FILE} ({self:?})")
    }
}
impl std::error::Error for LoadDerivedError {}

type R<T> = Result<T, LoadDerivedError>;
type E = LoadDerivedError;

/// The checked bytes of a file.
pub struct LoadDerived {
    bytes: Vec<u8>,
    segs: [(usize, usize); NSEG],
}

/// The slot of `word-boost.tsv`.
pub(crate) const WORD_BOOST_SLOT: usize = 0;

/// The slot of the table of the pack whose mask is the one bit `bit`.
pub(crate) const fn pack_slot(bit: u32) -> usize {
    assert!(bit.is_power_of_two());
    1 + bit.trailing_zeros() as usize
}

/// The bit a slot names: 0 for `word-boost.tsv`.
fn slot_bit(slot: usize) -> u32 {
    if slot == WORD_BOOST_SLOT { 0 } else { 1 << (slot - 1) }
}

fn content_hash(b: &[u8]) -> [u8; 32] {
    crate::eval::sha256_zeroed(b, HASH_AT..HASH_AT + 32)
}

fn field(b: &[u8], at: usize) -> [u8; 32] {
    b[at..at + 32].try_into().unwrap()
}

/// One element: (syllable, character, value).
fn elem(b: &[u8], at: usize) -> (u32, u32, f64) {
    (le32(b, at), le32(b, at + 4), f64::from_bits(le64(b, at + 8)))
}

/// The header's bounds: length, magic, version, tool string, flags, and the fixed layout of the sections (each starts where the one before ends, the first
/// at the header's end, and the last one ends the file). Offsets and lengths are added in 64 bits with overflow checked before they become a `usize`.
fn container(b: &[u8]) -> R<[(usize, usize); NSEG]> {
    // The magic and the version before the header's length: a file of another version may have a shorter one.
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
    let tool = le32(b, 12) as usize;
    if tool > TOOL_MAX || !b[TOOL_AT..TOOL_AT + tool].iter().all(|c| c.is_ascii_graphic() || *c == b' ') || b[TOOL_AT + tool..TOOL_AT + TOOL_MAX].iter().any(|&c| c != 0) || le32(b, FLAGS_AT) & !HAS_NO_COUNT != 0 {
        return Err(E::Header);
    }
    let mut segs = [(0, 0); NSEG];
    let mut expect = HEADER_LEN as u64;
    for (i, seg) in segs.iter_mut().enumerate() {
        let (off, len) = (le64(b, SEGS_AT + i * 16), le64(b, SEGS_AT + i * 16 + 8));
        // Every length is a multiple of 16, like the header's: a section always ends where the next may start.
        if off != expect || len % ELEM as u64 != 0 {
            return Err(E::Layout);
        }
        expect = off.checked_add(len).filter(|&end| end <= b.len() as u64).ok_or(E::Layout)?;
        *seg = (usize::try_from(off).map_err(|_| E::Layout)?, usize::try_from(len).map_err(|_| E::Layout)?);
    }
    if expect != b.len() as u64 {
        return Err(E::Layout);
    }
    let n = segs.map(|s| s.1 / ELEM);
    if n[0] > MAX_PAIRS || n[1] > MAX_PAIRS || n[2] > crate::lexbin::MAX_SYLS {
        return Err(E::Limits);
    }
    Ok(segs)
}

/// Every check of the bytes `b` against the always-on lexicon `lex`, in the order of `LoadDerivedError`; a matching hash skips none of them.
fn check(b: &[u8], lex: &Lexicon) -> R<[(usize, usize); NSEG]> {
    let segs = container(b)?;
    if field(b, HASH_AT) != content_hash(b) {
        return Err(E::Hash);
    }
    if le32(b, DERIVE_AT) != DERIVE_VERSION {
        return Err(E::DeriveVersion);
    }
    if field(b, LEX_HASH_AT) == [0; 32] || field(b, EXEMPT_HASH_AT) == [0; 32] {
        return Err(E::ZeroHash);
    }
    if field(b, LEX_HASH_AT) != lex.core_image_hash().ok_or(E::LexiconNotMapped)? {
        return Err(E::LexHash);
    }
    for slot in 0..SLOTS {
        let at = BOOST_AT + slot * SLOT;
        let none = field(b, at + 8) == [0; 32];
        if le32(b, at) != slot_bit(slot) || le32(b, at + 4) != u32::from(!none) {
            return Err(E::BoostSlots);
        }
    }
    let no_count = le64(b, NO_COUNT_AT);
    let fits = if le32(b, FLAGS_AT) & HAS_NO_COUNT != 0 { f64::from_bits(no_count).is_finite() } else { no_count == 0 && b.len() == HEADER_LEN };
    if !fits {
        return Err(E::NoCount);
    }
    let elems = |i: usize| (0..segs[i].1 / ELEM).map(move |k| elem(b, segs[i].0 + k * ELEM));
    let n_syls = lex.core_syl_count();
    let range = |i: usize| elems(i).all(|(syl, c, _)| (syl as usize) < n_syls && if i == 2 { c == 0 } else { char::from_u32(c).is_some() });
    if !(0..NSEG).all(range) {
        return Err(E::Range);
    }
    if !(0..NSEG).all(|i| elems(i).zip(elems(i).skip(1)).all(|(x, y)| (x.0, x.1) < (y.0, y.1))) {
        return Err(E::Order);
    }
    let value: [fn(f64) -> bool; NSEG] = [|v| v <= 0.0, |v| v <= -MASS_MIN_DEDUCTION, |v| v < 0.0];
    if !(0..NSEG).all(|i| elems(i).all(|(_, _, v)| v.is_finite() && value[i](v))) {
        return Err(E::Value);
    }
    Ok(segs)
}

/// The image of the reading table `parts` for the lexicon file of hash `lex_hash`, the exemption list of hash `exempt` and the boost tables of hash `boost`
/// (by slot). The same input gives the same bytes. More elements than a section may have are refused, never cut off.
fn encode(parts: &Parts, lex_hash: &[u8; 32], exempt: &[u8; 32], boost: &[Option<[u8; 32]>; SLOTS], tool: &str) -> R<Vec<u8>> {
    let norm: Vec<(u32, u32, f64)> = parts.norm.iter().map(|&(syl, k)| (syl, 0, k)).collect();
    let pairs = |v: &[(u32, char, f64)]| -> Vec<(u32, u32, f64)> { v.iter().map(|&(syl, c, t)| (syl, c as u32, t)).collect() };
    let secs = [pairs(&parts.floor_mc), pairs(&parts.mass), norm];
    if secs[0].len() > MAX_PAIRS || secs[1].len() > MAX_PAIRS || secs[2].len() > crate::lexbin::MAX_SYLS {
        return Err(E::Limits);
    }
    let mut out = vec![0; HEADER_LEN];
    out[..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    let tool = &tool.as_bytes()[..tool.len().min(TOOL_MAX)];
    out[12..16].copy_from_slice(&(tool.len() as u32).to_le_bytes());
    out[TOOL_AT..TOOL_AT + tool.len()].copy_from_slice(tool);
    out[DERIVE_AT..DERIVE_AT + 4].copy_from_slice(&DERIVE_VERSION.to_le_bytes());
    if let Some(s) = parts.no_count {
        out[FLAGS_AT..FLAGS_AT + 4].copy_from_slice(&HAS_NO_COUNT.to_le_bytes());
        out[NO_COUNT_AT..NO_COUNT_AT + 8].copy_from_slice(&s.to_bits().to_le_bytes());
    }
    out[LEX_HASH_AT..LEX_HASH_AT + 32].copy_from_slice(lex_hash);
    out[EXEMPT_HASH_AT..EXEMPT_HASH_AT + 32].copy_from_slice(exempt);
    for (slot, hash) in boost.iter().enumerate() {
        let at = BOOST_AT + slot * SLOT;
        out[at..at + 4].copy_from_slice(&slot_bit(slot).to_le_bytes());
        if let Some(h) = hash {
            out[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
            out[at + 8..at + 40].copy_from_slice(h);
        }
    }
    for (i, sec) in secs.iter().enumerate() {
        let off = out.len() as u64;
        out[SEGS_AT + i * 16..SEGS_AT + i * 16 + 8].copy_from_slice(&off.to_le_bytes());
        out[SEGS_AT + i * 16 + 8..SEGS_AT + i * 16 + 16].copy_from_slice(&((sec.len() * ELEM) as u64).to_le_bytes());
        for &(syl, c, v) in sec {
            out.extend_from_slice(&syl.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&v.to_bits().to_le_bytes());
        }
    }
    let hash = content_hash(&out);
    out[HASH_AT..HASH_AT + 32].copy_from_slice(&hash);
    Ok(out)
}

impl LoadDerived {
    /// The file whose bytes are `bytes`, for the always-on lexicon `lex` (a layer on it is not looked at). Nothing here panics or loops on any bytes.
    pub fn parse(bytes: Vec<u8>, lex: &Lexicon) -> R<LoadDerived> {
        let segs = check(&bytes, lex)?;
        Ok(LoadDerived { bytes, segs })
    }

    /// `parse` of the file at `path`, opened and read once.
    pub fn open(path: &Path, lex: &Lexicon) -> R<LoadDerived> {
        use std::io::Read;
        let (f, len) = crate::mmap::open_regular_file(path, Some(MAX_FILE)).map_err(|e| match e {
            crate::mmap::MapError::Io => E::Io,
            crate::mmap::MapError::Empty | crate::mmap::MapError::TooLarge => E::Size,
        })?;
        let mut bytes = Vec::with_capacity(len);
        f.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|_| E::Io)?;
        if bytes.len() != len {
            return Err(E::Size);
        }
        Self::parse(bytes, lex)
    }

    fn parts(&self) -> Parts {
        let elems = |i: usize| (0..self.segs[i].1 / ELEM).map(move |k| elem(&self.bytes, self.segs[i].0 + k * ELEM));
        // Checked: every number is a character. The replacement is never taken; it keeps this free of a panic.
        let pairs = |i: usize| elems(i).map(|(syl, c, v)| (syl, char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER), v)).collect();
        let no_count = (le32(&self.bytes, FLAGS_AT) & HAS_NO_COUNT != 0).then(|| f64::from_bits(le64(&self.bytes, NO_COUNT_AT)));
        Parts { floor_mc: pairs(0), no_count, mass: pairs(1), norm: elems(2).map(|(syl, _, k)| (syl, k)).collect() }
    }

    /// The reading table, when `exempt`, the text of `std-exempt.tsv` as this load read it, is the one the file was made with; `None` for another text (the
    /// table then has to be worked out). An error is that text's own.
    pub fn reading(&self, exempt: &str) -> Option<Result<ReadingDecode, String>> {
        (crate::eval::sha256(exempt.as_bytes()) == field(&self.bytes, EXEMPT_HASH_AT)).then(|| ReadingDecode::from_parts(self.parts()).with_exempt(exempt))
    }

    /// Whether every row of the boost table of `slot` whose bytes hash to `sha` was found in the lexicon's files when the file was made.
    pub(crate) fn proves_boost(&self, slot: usize, sha: &[u8; 32]) -> bool {
        // An empty slot is all zeros, which no text hashes to.
        field(&self.bytes, BOOST_AT + slot * SLOT + 8) == *sha
    }
}

/// The image for `data_dir` (which has a `lexicon-core.sjlx`) and the packs of `packs_dir`: the reading table and the checks of the boost tables by the
/// functions an engine without the file runs. The lexicon file is held against the SHA-256 of its sources, so the text read here is the text it was built
/// from; every boost table is read as an engine with all packs reads it, so two tables with a row in common are an error too. The image is read back and
/// compared, bit for bit, before it is returned.
pub fn build_image(data_dir: &Path, packs_dir: &Path) -> Result<Vec<u8>, String> {
    build_image_with(data_dir, packs_dir, TOOL)
}

/// The always-on lexicon of `data_dir`'s `lexicon-core.sjlx`, held against the hashes of its sources.
fn checked_lexicon(data_dir: &Path) -> Result<Lexicon, String> {
    let (name, path) = (crate::engine::LEXICON_BIN_FILE, data_dir.join(crate::engine::LEXICON_BIN_FILE));
    if matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Err(format!("no {name} in the lexicon folder: build it first"));
    }
    let core = crate::lexbin::open(&path, data_dir, true, crate::tone3::neutral_delta(), true, crate::engine::AssetMode::MemoryFirst).map_err(|e| format!("{name}: {e}"))?;
    Ok(Lexicon::over(std::sync::Arc::new(core)))
}

fn exempt_text(data_dir: &Path) -> Result<String, String> {
    let name = crate::engine::READING_EXEMPT_FILE;
    std::fs::read_to_string(data_dir.join(name)).map_err(|e| format!("cannot read {name} ({:?})", e.kind()))
}

pub(crate) fn build_image_with(data_dir: &Path, packs_dir: &Path, tool: &str) -> Result<Vec<u8>, String> {
    let lex = checked_lexicon(data_dir)?;
    let exempt = exempt_text(data_dir)?;
    let table = crate::engine::load_reading_decode(&lex, data_dir).map_err(|e| e.to_string())?;
    let boost = crate::engine::word_boost_tables(data_dir, Some((packs_dir, PACK_ALL)), true, None, None).map_err(|e| e.to_string())?;
    let mut slots = [None; SLOTS];
    for t in &boost {
        slots[t.slot] = Some(t.sha);
    }
    let lex_hash = lex.core_image_hash().ok_or("the lexicon was not opened from a file")?;
    let image = encode(&table.parts(), &lex_hash, &crate::eval::sha256(exempt.as_bytes()), &slots, tool).map_err(|e| e.to_string())?;
    let back = LoadDerived::parse(image.clone(), &lex).map_err(|e| format!("the built image fails its own checks: {e}"))?;
    match back.reading(&exempt) {
        Some(Ok(t)) if t.same_bits(&table) => Ok(image),
        _ => Err("the built image does not give back the reading table".into()),
    }
}

/// What `check_folder` found on one set of packs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Checked {
    pub mask: u32,
    /// The (character, reading) pairs compared.
    pub pairs: usize,
    /// Those whose term is not the same bits.
    pub differing: usize,
    /// The largest difference of a term.
    pub max_diff: f64,
}

/// The largest difference of a reading term that is another platform's `log10` or `powf` and not another table.
pub const TOLERANCE: f64 = 1e-9;

/// Whether engines made from these folders use the file, and whether it says what the text says. It trusts nothing the builder found: the lexicon file is
/// held against the hashes of its sources (a load compares sizes only, and nothing else reads what is in `bopomola-data.txt` any more), every boost table is
/// checked from the text, and with no pack, the default packs and all packs the engine's table is compared with one worked out from the text for that engine's
/// own lexicon: the same keys, and terms at most `TOLERANCE` apart (the file may have been made on another platform), or with `exact` the same bits.
pub fn check_folder(data_dir: &Path, packs_dir: &Path, lm: &Path, exact: bool) -> Result<Vec<Checked>, String> {
    use crate::engine::{Engine, Layout, PACK_DEFAULT};
    checked_lexicon(data_dir)?;
    crate::engine::word_boost_tables(data_dir, Some((packs_dir, PACK_ALL)), true, None, None).map_err(|e| e.to_string())?;
    [0, PACK_DEFAULT, PACK_ALL].into_iter().map(|mask| {
        let say = |what: String| format!("packs {mask}: {what}");
        let mut e = Engine::new_with_packs(data_dir, Layout::Standard, Some((packs_dir, mask))).map_err(|_| say("the engine cannot be built from these folders".into()))?;
        if e.load_lm(lm).is_err() {
            let why = e.load_derived_error().map(|w| w.to_string()).or_else(|| e.predidx_error().map(|w| w.to_string()));
            return Err(say(why.map_or("load_lm failed".into(), |w| format!("load_lm failed: {w}"))));
        }
        for (what, source) in [("reading", e.reading_source()), ("word-boost", e.word_boost_source())] {
            if source != "file" {
                return Err(say(format!("{what}: source={source}, not file")));
            }
        }
        let lex = e.lexicon().clone();
        let shared = e.share().ok_or_else(|| say("no model".into()))?;
        let file = shared.reading_table().ok_or_else(|| say("no reading table".into()))?;
        let text = crate::engine::load_reading_decode(&lex, data_dir).map_err(|e| say(e.to_string()))?;
        let (a, b) = (file.parts(), text.parts());
        let keys = |v: &[(u32, char, f64)]| v.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>();
        let syls = |v: &[(u32, f64)]| v.iter().map(|x| x.0).collect::<Vec<_>>();
        if keys(&a.floor_mc) != keys(&b.floor_mc) || keys(&a.mass) != keys(&b.mass) || syls(&a.norm) != syls(&b.norm) || a.no_count.map(f64::to_bits) != b.no_count.map(f64::to_bits) || file.tag() != text.tag() {
            return Err(say("the file's table has other keys than the text's".into()));
        }
        if exact && !file.same_bits(&text) {
            return Err(say("the file's table is not the text's, bit for bit".into()));
        }
        let mut got = Checked { mask, pairs: 0, differing: 0, max_diff: 0.0 };
        for (syl, range) in lex.single_readings() {
            let syl: &str = &lex.syl_names()[syl as usize];
            for p in range {
                let w = lex.entry(p).0;
                let (x, y) = (file.term(&lex, syl, &w), text.term(&lex, syl, &w));
                got.pairs += 1;
                got.differing += usize::from(x.to_bits() != y.to_bits());
                got.max_diff = got.max_diff.max((x - y).abs());
            }
        }
        if got.max_diff > TOLERANCE || exact && got.differing > 0 {
            return Err(say(format!("{} of {} terms differ, by at most {:e}", got.differing, got.pairs, got.max_diff)));
        }
        Ok(got)
    }).collect()
}

#[cfg(test)]
mod tests;
