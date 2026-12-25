//! English or Zhuyin at the closing key of a syllable (docs/spec/english-mixed.md §16): the count table `english.tsv` and the two scores
//! the engine compares at a decision point. A port of reference/proto/english_score.py (`Table`); Python is the baseline and
//! `core/tests/engine_auto_english.rs` compares `lp_e` bit for bit. Every sum is a plain left-to-right float sum in the order written here.
//!
//! `english-auto.sjea` (`SJEA0001`, format version 1, little-endian) stores the parsed sorted tables on disk so `AssetMode::MemoryFirst`
//! keeps only scalar header fields and small 4 KiB group-head indexes on the heap (reading rows through `BlockFile` + `BlockCache`), and
//! `AssetMode::SpeedFirst` maps the validated file whole without touching `BlockCache`. Only the `mmap` construction boundaries use
//! `unsafe`; all binary parsing and steady-state lookups/sweeps are safe Rust.

use crate::block_cache::{BlockFile, IO_PANIC_MSG};
use crate::engine::AssetMode;
use crate::mmap::{MapError, StagedMapped, TempMapped};
use std::cmp::Ordering;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// The shipping cell of the grid theta in {1, 2, 3} by kappa in {1, 1.5, 2} by kappa_dup in {0, 3} (docs/spec/english-mixed.md §16.4): the cell
/// the registered rule picked (every cell was feasible; this one has the highest English first-place rate on the tuning probe).
/// The mark of an `E` row's optional fourth field (docs/spec/english-mixed.md §16.5).
pub const NO_PREDICT: &str = "nopredict";
pub const THETA: f64 = 1.0;
pub const KAPPA: f64 = 2.0;
pub const KAPPA_DUP: f64 = 3.0;
/// Not in the grid: a key the reversal guard took out of column order.
pub const KAPPA_REV: f64 = 2.0;
/// docs/spec/english-mixed.md §16.1: a syllable typed out of column order, with no key replaced, whose keys hold a digit (a tone key or `1 2 5 8 9 0`)
/// is compared only when the table counts its keys as a word at least this often: `ps4` (4,758). The margin of the comparison cannot
/// tell it from `j1`, `l26` or `i17` (at most 546), which are ㄅㄨ, ㄉㄠˊ and ㄅㄛ˙ typed fast.
pub const REV_DIGIT_MIN: u64 = 3_000;
/// docs/spec/english-mixed.md §18: the shortest record that is shown as English while it is typed.
pub const LIVE_MIN: usize = 3;
/// §18: this many replaced keys are plainly English whatever the table knows (`claudecode`): a syllable has at most three keys, and who mends one
/// even twice replaces two.
pub const LIVE_REPLACED: u32 = 3;
/// beta of P(E | C).
const BETA: f64 = 1.0;
/// An English string is at most this long, and a word the table lacks needs at least `UNSEEN_MIN` letters to be scored by its letters.
pub const MAX_LEN: usize = 32;
pub const UNSEEN_MIN: usize = 5;
/// Add-0.5 over the 26 letters and the end mark.
const TRI_ADD: f64 = 0.5;
const TRI_KINDS: f64 = 27.0;

/// Precompiled sorted binary image of `english.tsv` (`CORE-HEAP-SLIM-1` §1.1).
pub const MAGIC: &[u8; 8] = b"SJEA0001";
pub const VERSION: u32 = 1;
pub const FILE: &str = "english-auto.sjea";
/// Hard upper bound on `.sjea` file length (64 MiB).
pub const MAX_FILE: u64 = 64 * 1024 * 1024;

const FLAGS_AT: usize = 12;
const SRC_SIZE_AT: usize = 16;
const SRC_SHA_AT: usize = 24;
pub(crate) const HASH_AT: usize = 56;
const T_AT: usize = 88;
const N_AT: usize = 96;
const A_AT: usize = 104;
const SUM_L_AT: usize = 112;
const L_AT: usize = 120;
const SEGS_AT: usize = 384;
pub(crate) const HEADER_LEN: usize = 464;

const SEG_ARENA: usize = 0;
const SEG_D: usize = 1;
const SEG_E: usize = 2;
const SEG_G3: usize = 3;
const SEG_G2: usize = 4;
const NSEG: usize = 5;
const ELEM: [usize; NSEG] = [1, 24, 16, 16, 16];

const _: () = assert!(L_AT + (MAX_LEN + 1) * 8 == SEGS_AT && SEGS_AT + NSEG * 16 == HEADER_LEN && HEADER_LEN % 8 == 0);

/// Entries per group-head slot (~4 KiB each).
const D_STRIDE: usize = 170;
const E_STRIDE: usize = 256;
const G3_STRIDE: usize = 256;
/// Heap caps on optional string group-head indexes so even adversarial files stay strictly bounded.
const MAX_D_HEAD_ARENA: usize = 16 * 1024;
const MAX_E_HEAD_ARENA: usize = 24 * 1024;
const MAX_G3_HEADS: usize = 256;
/// Sequential chunk size for zero-allocation `for_each_word` / `for_each_no_predict` sweeps.
const SWEEP_BUF: usize = 32 * 1024;

/// Why an `english-auto.sjea` file was refused. R2: carries a kind only (never a path or input text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SjeaError {
    Io,
    Size,
    Magic,
    Version,
    Flags,
    Layout,
    Hash,
    Counts,
    ArenaUtf8,
    SpanBudget,
    DRecord,
    DOrder,
    ERecord,
    EWord,
    EOrder,
    EMono,
    G3Record,
    G3Key,
    G3Order,
    G2Record,
    G2Order,
    G2Sum,
    Stale,
    SourceHash,
}

impl std::fmt::Display for SjeaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad {FILE} ({self:?})")
    }
}

impl std::error::Error for SjeaError {}

/// The knobs of the comparison (the CLIs' `--auto-theta`, `--auto-kappa`, `--auto-kappa-dup`); the constants in an engine nothing has set.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Params {
    pub theta: f64,
    pub kappa: f64,
    pub kappa_dup: f64,
    pub kappa_rev: f64,
}

impl Default for Params {
    fn default() -> Params {
        Params { theta: THETA, kappa: KAPPA, kappa_dup: KAPPA_DUP, kappa_rev: KAPPA_REV }
    }
}

/// Whether `e` is a string the comparison is made for: `[a-z][a-z0-9]{0,31}`.
pub fn valid(e: &str) -> bool {
    let b = e.as_bytes();
    !b.is_empty() && b.len() <= MAX_LEN && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// The count table (docs/spec/english-mixed.md §16.5). Absent or malformed text means the feature is off: `parse` returns `None` and says
/// nothing else. When backed by `english-auto.sjea`, every validation invariant is enforced fail-closed (`open` returns `Err(SjeaError)`).
pub struct AutoTable {
    inner: Inner,
}

enum Inner {
    Heap(HeapAutoTable),
    File(FileAutoTable),
}

/// Every key lives once in `arena`; each section is a flat array sorted by key and read by binary search (see `DigitTable`). A repeated `D` or `L` row
/// keeps its last value; a repeated `E` or `G` row makes the table malformed.
struct HeapAutoTable {
    t: u64,
    n: u64,
    a: u64,
    arena: Box<str>,
    d: Box<[(Span, u64, u64)]>,
    /// (word, count, marked `nopredict`): packed into 16 bytes (`ERow`, H3 / `SEC-3A-09`).
    /// A marked word is left out of the English completions (docs/spec/prediction.md §3.5).
    e: Box<[ERow]>,
    /// G(xyz) and G(xy.), over `^`, the letters and `$`.
    g3: Box<[([u8; 3], u64)]>,
    g2: Box<[([u8; 2], u64)]>,
    /// L(n) for n in UNSEEN_MIN..=MAX_LEN (other indices stay 0) and their sum.
    l: [u64; MAX_LEN + 1],
    sum_l: u64,
}

#[derive(Clone, Copy)]
struct SjeaHeader {
    src_size: u64,
    src_sha256: [u8; 32],
    t: u64,
    n: u64,
    a: u64,
    sum_l: u64,
    l: [u64; MAX_LEN + 1],
    segs: [(usize, usize); NSEG],
}

/// Packed concatenated group-head keys (`offs.len() == n_groups + 1` when non-empty).
struct StrHeads {
    arena: Box<str>,
    offs: Box<[u32]>,
}

impl StrHeads {
    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.arena.len() + self.offs.len() * std::mem::size_of::<u32>()
    }

    #[inline]
    fn get(&self, g: usize) -> &str {
        let s = self.offs[g] as usize;
        let e = self.offs[g + 1] as usize;
        &self.arena[s..e]
    }

    #[inline]
    fn len(&self) -> usize {
        self.offs.len().saturating_sub(1)
    }

    /// Returns the group index range `[lo, hi)` that could contain `key`, or `None` if `key < head[0]`.
    #[inline]
    fn range_for(&self, key: &str, count: usize, stride: usize) -> Option<(usize, usize)> {
        let ng = self.len();
        if ng == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = ng;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.get(mid) <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let g = lo - 1;
        let start = g * stride;
        let end = ((g + 1) * stride).min(count);
        Some((start, end))
    }
}

struct PageHeads {
    d: Option<StrHeads>,
    e: Option<StrHeads>,
    g3: Option<Box<[[u8; 3]]>>,
}

impl PageHeads {
    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        let d = self.d.as_ref().map_or(0, StrHeads::heap_bytes);
        let e = self.e.as_ref().map_or(0, StrHeads::heap_bytes);
        let g3 = self.g3.as_ref().map_or(0, |b| b.len() * 3);
        d + e + g3
    }
}

struct FileAutoTable {
    bf: BlockFile,
    hdr: SjeaHeader,
    d_count: usize,
    e_count: usize,
    g3_count: usize,
    g2_count: usize,
    heads: Option<PageHeads>,
}

/// Packed `E` table row (16 bytes, zero alignment padding waste; H3 / `SEC-3A-09`).
#[derive(Clone, Copy)]
struct ERow {
    count: u64,
    off: u32,
    len: u16,
    nopredict: bool,
}

const _: () = assert!(std::mem::size_of::<ERow>() == 16);

impl ERow {
    #[inline]
    fn span(self) -> Span {
        Span { off: self.off, len: self.len }
    }
}

/// A string inside a table's arena.
#[derive(Clone, Copy)]
struct Span {
    off: u32,
    len: u16,
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn le_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7]])
}

#[inline]
fn align8_u64(x: u64) -> Option<u64> {
    x.checked_add(7).map(|v| v & !7)
}

#[inline]
fn ok_g3_key(g: [u8; 3]) -> bool {
    let ok = |c: u8, extra: u8| c.is_ascii_lowercase() || c == extra;
    ok(g[0], b'^') && ok(g[1], b'^') && ok(g[2], b'$')
}

fn intern(arena: &mut String, s: &str) -> Option<Span> {
    let len = u16::try_from(s.len()).ok()?;
    let off = u32::try_from(arena.len()).ok()?;
    u32::try_from(arena.len().checked_add(s.len())?).ok()?;
    arena.push_str(s);
    Some(Span { off, len })
}

#[derive(Default)]
struct AutoCounts {
    d_cnt: usize,
    d_bytes: usize,
    e_cnt: usize,
    e_bytes: usize,
    g3_cnt: usize,
}

impl AutoCounts {
    fn feed(&mut self, line: &str) {
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let mut it = line.split('\t');
        match (it.next(), it.next()) {
            (Some("D"), Some(k)) => {
                self.d_cnt += 1;
                self.d_bytes = self.d_bytes.saturating_add(k.len());
            }
            (Some("E"), Some(k)) => {
                self.e_cnt += 1;
                self.e_bytes = self.e_bytes.saturating_add(k.len());
            }
            (Some("G"), _) => self.g3_cnt += 1,
            _ => {}
        }
    }
}

/// Validates a complete `SJEA0001` image in safe Rust, checking all 10 format/security invariants.
/// When `build_heads` is true (`AssetMode::MemoryFirst`), collects bounded 4 KiB group-head indexes in the same pass.
fn validate_sjea(b: &[u8], build_heads: bool) -> Result<(SjeaHeader, Option<PageHeads>), SjeaError> {
    if (b.len() as u64) > MAX_FILE || b.len() < HEADER_LEN {
        return Err(SjeaError::Size);
    }
    if &b[0..8] != MAGIC {
        return Err(SjeaError::Magic);
    }
    if le_u32(b, 8) != VERSION {
        return Err(SjeaError::Version);
    }
    if le_u32(b, FLAGS_AT) != 0 {
        return Err(SjeaError::Flags);
    }
    let stored_hash: [u8; 32] = b[HASH_AT..HASH_AT + 32].try_into().map_err(|_| SjeaError::Size)?;
    if stored_hash != crate::eval::sha256_zeroed(b, HASH_AT..HASH_AT + 32) {
        return Err(SjeaError::Hash);
    }
    let src_size = le_u64(b, SRC_SIZE_AT);
    let src_sha256: [u8; 32] = b[SRC_SHA_AT..SRC_SHA_AT + 32].try_into().map_err(|_| SjeaError::Size)?;
    let t = le_u64(b, T_AT);
    let n = le_u64(b, N_AT);
    let a = le_u64(b, A_AT);
    let sum_l = le_u64(b, SUM_L_AT);
    let mut l = [0u64; MAX_LEN + 1];
    for (i, slot) in l.iter_mut().enumerate() {
        *slot = le_u64(b, L_AT + i * 8);
    }
    if !(t > 0 && n > 0) {
        return Err(SjeaError::Counts);
    }
    if l[..UNSEEN_MIN].iter().any(|&v| v != 0) {
        return Err(SjeaError::Counts);
    }
    if l.iter().try_fold(0u64, |s, &x| s.checked_add(x)) != Some(sum_l) {
        return Err(SjeaError::Counts);
    }

    let mut segs = [(0usize, 0usize); NSEG];
    let mut prev_end = HEADER_LEN as u64;
    for i in 0..NSEG {
        let off = le_u64(b, SEGS_AT + i * 16);
        let len = le_u64(b, SEGS_AT + i * 16 + 8);
        let expected_off = align8_u64(prev_end).ok_or(SjeaError::Layout)?;
        if off != expected_off || off % 8 != 0 {
            return Err(SjeaError::Layout);
        }
        let end = off.checked_add(len).ok_or(SjeaError::Layout)?;
        if end > b.len() as u64 || len % (ELEM[i] as u64) != 0 {
            return Err(SjeaError::Layout);
        }
        if b[prev_end as usize..off as usize].iter().any(|&x| x != 0) {
            return Err(SjeaError::Layout);
        }
        segs[i] = (off as usize, len as usize);
        prev_end = end;
    }
    if prev_end != b.len() as u64 {
        return Err(SjeaError::Layout);
    }

    let (arena_off, arena_len) = segs[SEG_ARENA];
    let arena = std::str::from_utf8(&b[arena_off..arena_off + arena_len]).map_err(|_| SjeaError::ArenaUtf8)?;
    let arena_len_u64 = arena.len() as u64;
    let mut span_total = 0u64;

    // Validate SEG_D: 24 B = off: u32, len: u16, pad: u16, c1: u64, c2: u64.
    let (d_off, d_len) = segs[SEG_D];
    let d_bytes = &b[d_off..d_off + d_len];
    let d_count = d_len / ELEM[SEG_D];
    let mut d_head_arena = if build_heads { Some(String::new()) } else { None };
    let mut d_head_offs = if build_heads { Some(Vec::with_capacity(d_count.div_ceil(D_STRIDE) + 1)) } else { None };
    let mut prev_d: Option<&str> = None;
    for (i, rec) in d_bytes.chunks_exact(24).enumerate() {
        let off = le_u32(rec, 0) as usize;
        let len = le_u16(rec, 4) as usize;
        let pad = le_u16(rec, 6);
        if pad != 0 {
            return Err(SjeaError::DRecord);
        }
        let end = off.checked_add(len).ok_or(SjeaError::DRecord)?;
        let s = arena.get(off..end).ok_or(SjeaError::DRecord)?;
        span_total = span_total.checked_add(len as u64).ok_or(SjeaError::SpanBudget)?;
        if span_total > arena_len_u64 {
            return Err(SjeaError::SpanBudget);
        }
        if let Some(prev) = prev_d {
            if prev >= s {
                return Err(SjeaError::DOrder);
            }
        }
        prev_d = Some(s);
        if i % D_STRIDE == 0 {
            if let (Some(ha), Some(ho)) = (d_head_arena.as_mut(), d_head_offs.as_mut()) {
                if ha.len().checked_add(s.len()).is_some_and(|n| n <= MAX_D_HEAD_ARENA) {
                    ho.push(ha.len() as u32);
                    ha.push_str(s);
                } else {
                    d_head_arena = None;
                    d_head_offs = None;
                }
            }
        }
    }
    let d_heads = match (d_head_arena, d_head_offs) {
        (Some(mut ha), Some(mut ho)) if !ho.is_empty() => {
            ho.push(ha.len() as u32);
            ha.shrink_to_fit();
            ho.shrink_to_fit();
            Some(StrHeads { arena: ha.into_boxed_str(), offs: ho.into_boxed_slice() })
        }
        _ => None,
    };

    // Validate SEG_E: 16 B = count: u64, off: u32, len: u16, nopredict: u8, pad: u8.
    let (e_off, e_len) = segs[SEG_E];
    let e_bytes = &b[e_off..e_off + e_len];
    let e_count = e_len / ELEM[SEG_E];
    let mut e_head_arena = if build_heads { Some(String::new()) } else { None };
    let mut e_head_offs = if build_heads { Some(Vec::with_capacity(e_count.div_ceil(E_STRIDE) + 1)) } else { None };
    let mut prev_e: Option<&str> = None;
    let mut prev_e_off: Option<usize> = None;
    for (i, rec) in e_bytes.chunks_exact(16).enumerate() {
        let off = le_u32(rec, 8) as usize;
        let len = le_u16(rec, 12) as usize;
        let nopredict = rec[14];
        let pad = rec[15];
        if pad != 0 || nopredict > 1 {
            return Err(SjeaError::ERecord);
        }
        let end = off.checked_add(len).ok_or(SjeaError::ERecord)?;
        let s = arena.get(off..end).ok_or(SjeaError::ERecord)?;
        if !valid(s) {
            return Err(SjeaError::EWord);
        }
        span_total = span_total.checked_add(len as u64).ok_or(SjeaError::SpanBudget)?;
        if span_total > arena_len_u64 {
            return Err(SjeaError::SpanBudget);
        }
        if let Some(prev) = prev_e {
            if prev >= s {
                return Err(SjeaError::EOrder);
            }
        }
        if let Some(po) = prev_e_off {
            if off < po {
                return Err(SjeaError::EMono);
            }
        }
        prev_e = Some(s);
        prev_e_off = Some(off);
        if i % E_STRIDE == 0 {
            if let (Some(ha), Some(ho)) = (e_head_arena.as_mut(), e_head_offs.as_mut()) {
                if ha.len().checked_add(s.len()).is_some_and(|n| n <= MAX_E_HEAD_ARENA) {
                    ho.push(ha.len() as u32);
                    ha.push_str(s);
                } else {
                    e_head_arena = None;
                    e_head_offs = None;
                }
            }
        }
    }
    let e_heads = match (e_head_arena, e_head_offs) {
        (Some(mut ha), Some(mut ho)) if !ho.is_empty() => {
            ho.push(ha.len() as u32);
            ha.shrink_to_fit();
            ho.shrink_to_fit();
            Some(StrHeads { arena: ha.into_boxed_str(), offs: ho.into_boxed_slice() })
        }
        _ => None,
    };

    // Validate SEG_G3: 16 B = key: [u8; 3], pad: [u8; 5], val: u64.
    let (g3_off, g3_len) = segs[SEG_G3];
    let g3_bytes = &b[g3_off..g3_off + g3_len];
    let g3_count = g3_len / ELEM[SEG_G3];
    let mut g3_heads = if build_heads && g3_count.div_ceil(G3_STRIDE) <= MAX_G3_HEADS {
        Some(Vec::with_capacity(g3_count.div_ceil(G3_STRIDE)))
    } else {
        None
    };
    let mut prev_g3: Option<[u8; 3]> = None;
    for (i, rec) in g3_bytes.chunks_exact(16).enumerate() {
        let key = [rec[0], rec[1], rec[2]];
        if rec[3..8] != [0; 5] {
            return Err(SjeaError::G3Record);
        }
        if !ok_g3_key(key) {
            return Err(SjeaError::G3Key);
        }
        if let Some(prev) = prev_g3 {
            if prev >= key {
                return Err(SjeaError::G3Order);
            }
        }
        prev_g3 = Some(key);
        if i % G3_STRIDE == 0 {
            if let Some(gh) = g3_heads.as_mut() {
                gh.push(key);
            }
        }
    }
    let g3_heads = g3_heads.map(|mut gh| {
        gh.shrink_to_fit();
        gh.into_boxed_slice()
    });

    // Validate SEG_G2: 16 B = key: [u8; 2], pad: [u8; 6], val: u64.
    // Check record padding and strict key ordering first, then verify prefix sums against SEG_G3.
    let (g2_off, g2_len) = segs[SEG_G2];
    let g2_bytes = &b[g2_off..g2_off + g2_len];
    let mut prev_g2: Option<[u8; 2]> = None;
    for rec in g2_bytes.chunks_exact(16) {
        let key = [rec[0], rec[1]];
        if rec[2..8] != [0; 6] {
            return Err(SjeaError::G2Record);
        }
        if let Some(prev) = prev_g2 {
            if prev >= key {
                return Err(SjeaError::G2Order);
            }
        }
        prev_g2 = Some(key);
    }
    let mut g2_iter = g2_bytes.chunks_exact(16);
    let mut g3_iter = g3_bytes.chunks_exact(16).peekable();
    while let Some(first) = g3_iter.next() {
        let prefix = [first[0], first[1]];
        let mut sum = le_u64(first, 8);
        while let Some(&next) = g3_iter.peek() {
            if [next[0], next[1]] == prefix {
                g3_iter.next();
                sum = sum.checked_add(le_u64(next, 8)).ok_or(SjeaError::G2Sum)?;
            } else {
                break;
            }
        }
        let rec = g2_iter.next().ok_or(SjeaError::G2Sum)?;
        let key = [rec[0], rec[1]];
        let val = le_u64(rec, 8);
        if key != prefix || val != sum {
            return Err(SjeaError::G2Sum);
        }
    }
    if g2_iter.next().is_some() {
        return Err(SjeaError::G2Sum);
    }

    let hdr = SjeaHeader { src_size, src_sha256, t, n, a, sum_l, l, segs };
    let heads = if build_heads {
        Some(PageHeads { d: d_heads, e: e_heads, g3: g3_heads })
    } else {
        None
    };
    Ok((hdr, heads))
}

fn verify_source(hdr: &SjeaHeader, data_dir: &Path, verify_src_hash: bool) -> Result<(), SjeaError> {
    let src_path = data_dir.join("english.tsv");
    let (mut file, len) = crate::mmap::open_regular_file(&src_path, None).map_err(|_| SjeaError::Stale)?;
    if (len as u64) != hdr.src_size {
        return Err(SjeaError::Stale);
    }
    if verify_src_hash {
        let mut h = crate::eval::Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => h.update(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(SjeaError::Stale),
            }
        }
        if h.finish() != hdr.src_sha256 {
            return Err(SjeaError::SourceHash);
        }
    }
    Ok(())
}

/// Encodes a parsed `HeapAutoTable` as a deterministic `SJEA0001` image.
/// `SEG_ARENA` is written in sorted `SEG_E` order followed by sorted `SEG_D` order so `SEG_E` spans
/// are strictly monotonically increasing in `SEG_ARENA`.
fn encode_sjea(t: &HeapAutoTable, src_size: u64, src_sha256: [u8; 32]) -> Result<Vec<u8>, SjeaError> {
    let mut arena = String::with_capacity(t.arena.len());
    let mut e_spans: Vec<(u32, u16)> = Vec::with_capacity(t.e.len());
    for row in t.e.iter() {
        let s = t.s(row.span());
        let off = u32::try_from(arena.len()).map_err(|_| SjeaError::Size)?;
        let len = u16::try_from(s.len()).map_err(|_| SjeaError::Size)?;
        arena.push_str(s);
        e_spans.push((off, len));
    }
    let mut d_spans: Vec<(u32, u16)> = Vec::with_capacity(t.d.len());
    for row in t.d.iter() {
        let s = t.s(row.0);
        let off = u32::try_from(arena.len()).map_err(|_| SjeaError::Size)?;
        let len = u16::try_from(s.len()).map_err(|_| SjeaError::Size)?;
        arena.push_str(s);
        d_spans.push((off, len));
    }

    let arena_off = HEADER_LEN as u64;
    let arena_len = arena.len() as u64;
    let d_off = align8_u64(arena_off.checked_add(arena_len).ok_or(SjeaError::Size)?).ok_or(SjeaError::Size)?;
    let d_len = (t.d.len() as u64).checked_mul(24).ok_or(SjeaError::Size)?;
    let e_off = d_off.checked_add(d_len).ok_or(SjeaError::Size)?;
    let e_len = (t.e.len() as u64).checked_mul(16).ok_or(SjeaError::Size)?;
    let g3_off = e_off.checked_add(e_len).ok_or(SjeaError::Size)?;
    let g3_len = (t.g3.len() as u64).checked_mul(16).ok_or(SjeaError::Size)?;
    let g2_off = g3_off.checked_add(g3_len).ok_or(SjeaError::Size)?;
    let g2_len = (t.g2.len() as u64).checked_mul(16).ok_or(SjeaError::Size)?;
    let total = g2_off.checked_add(g2_len).ok_or(SjeaError::Size)?;
    if total > MAX_FILE {
        return Err(SjeaError::Size);
    }

    let segs = [
        (arena_off, arena_len),
        (d_off, d_len),
        (e_off, e_len),
        (g3_off, g3_len),
        (g2_off, g2_len),
    ];

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&src_size.to_le_bytes());
    out.extend_from_slice(&src_sha256);
    out.extend_from_slice(&[0u8; 32]); // file_sha256 placeholder
    out.extend_from_slice(&t.t.to_le_bytes());
    out.extend_from_slice(&t.n.to_le_bytes());
    out.extend_from_slice(&t.a.to_le_bytes());
    out.extend_from_slice(&t.sum_l.to_le_bytes());
    for &lv in &t.l {
        out.extend_from_slice(&lv.to_le_bytes());
    }
    for (off, len) in segs {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    debug_assert_eq!(out.len(), HEADER_LEN);

    out.extend_from_slice(arena.as_bytes());
    out.resize(d_off as usize, 0);
    for (row, (off, len)) in t.d.iter().zip(d_spans) {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&row.1.to_le_bytes());
        out.extend_from_slice(&row.2.to_le_bytes());
    }
    for (row, (off, len)) in t.e.iter().zip(e_spans) {
        out.extend_from_slice(&row.count.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.push(u8::from(row.nopredict));
        out.push(0u8);
    }
    for &(key, val) in t.g3.iter() {
        out.extend_from_slice(&key);
        out.extend_from_slice(&[0u8; 5]);
        out.extend_from_slice(&val.to_le_bytes());
    }
    for &(key, val) in t.g2.iter() {
        out.extend_from_slice(&key);
        out.extend_from_slice(&[0u8; 6]);
        out.extend_from_slice(&val.to_le_bytes());
    }
    debug_assert_eq!(out.len(), total as usize);

    let file_hash = crate::eval::sha256_zeroed(&out, HASH_AT..HASH_AT + 32);
    out[HASH_AT..HASH_AT + 32].copy_from_slice(&file_hash);
    Ok(out)
}

/// Builds a validated `english-auto.sjea` image from `<lexicon_dir>/english.tsv`.
pub fn build_image(lexicon_dir: &Path) -> Result<Vec<u8>, String> {
    let src_path = lexicon_dir.join("english.tsv");
    let (mut file, len) = crate::mmap::open_regular_file(&src_path, Some(MAX_FILE))
        .map_err(|e| format!("cannot read english.tsv ({e:?})"))?;
    let mut raw = Vec::with_capacity(len);
    file.read_to_end(&mut raw).map_err(|e| format!("cannot read english.tsv ({:?})", e.kind()))?;
    let src_size = raw.len() as u64;
    let src_sha256 = crate::eval::sha256(&raw);
    let text = std::str::from_utf8(&raw).map_err(|_| "english.tsv is not valid UTF-8".to_string())?;
    let parsed = HeapAutoTable::parse(text).ok_or_else(|| "cannot parse english.tsv".to_string())?;
    let image = encode_sjea(&parsed, src_size, src_sha256).map_err(|e| e.to_string())?;
    validate_sjea(&image, false).map_err(|e| format!("the built image fails its own checks: {e}"))?;
    Ok(image)
}

/// Opens and validates `english-auto.sjea` according to `mode`.
/// - `AssetMode::MemoryFirst`: opens the file once, validates and collects bounded 4 KiB group heads via a
///   short-lived `TempMapped`, strictly drops `TempMapped` before handing the exact same open `File` to
///   `BlockFile::from_open_file` (0 persistent mmap VMA, single-inode anti-TOCTOU).
/// - `AssetMode::SpeedFirst`: validates on `StagedMapped::open_bounded`, seals it, and keeps a lock-free
///   `BlockFile::from_mapped` (no group heads, zero `BlockCache` traffic).
pub fn open(path: &Path, data_dir: &Path, verify_src_hash: bool, mode: AssetMode) -> Result<AutoTable, SjeaError> {
    let map_err = |e: MapError| match e {
        MapError::Io => SjeaError::Io,
        MapError::Empty | MapError::TooLarge => SjeaError::Size,
    };
    if mode == AssetMode::SpeedFirst {
        // SAFETY: the file must not be truncated or rewritten in place while the mapping lives (the engine's life in this mode).
        // `write_atomic` renames a new file over it; runtime reads stay within checked bounds.
        let staged = unsafe { StagedMapped::open_bounded(path, Some(MAX_FILE)) }.map_err(map_err)?;
        let (hdr, _) = validate_sjea(&staged, false)?;
        verify_source(&hdr, data_dir, verify_src_hash)?;
        let bf = BlockFile::from_mapped(staged.seal());
        return Ok(AutoTable {
            inner: Inner::File(FileAutoTable {
                bf,
                d_count: hdr.segs[SEG_D].1 / ELEM[SEG_D],
                e_count: hdr.segs[SEG_E].1 / ELEM[SEG_E],
                g3_count: hdr.segs[SEG_G3].1 / ELEM[SEG_G3],
                g2_count: hdr.segs[SEG_G2].1 / ELEM[SEG_G2],
                hdr,
                heads: None,
            }),
        });
    }
    let (file, len) = crate::mmap::open_regular_file(path, Some(MAX_FILE)).map_err(map_err)?;
    let (hdr, heads) = {
        // SAFETY: the file must not be truncated or rewritten in place while `TempMapped` is alive.
        // `temp` is scoped strictly inside this block so it unmaps before `BlockFile::from_open_file` runs
        // and before `file` drops on any error path.
        let temp = unsafe { TempMapped::from_open_file(&file, len) }.map_err(map_err)?;
        validate_sjea(&temp, true)?
    };
    verify_source(&hdr, data_dir, verify_src_hash)?;
    let bf = BlockFile::from_open_file(Arc::new(file), len);
    Ok(AutoTable {
        inner: Inner::File(FileAutoTable {
            bf,
            d_count: hdr.segs[SEG_D].1 / ELEM[SEG_D],
            e_count: hdr.segs[SEG_E].1 / ELEM[SEG_E],
            g3_count: hdr.segs[SEG_G3].1 / ELEM[SEG_G3],
            g2_count: hdr.segs[SEG_G2].1 / ELEM[SEG_G2],
            hdr,
            heads,
        }),
    })
}

impl HeapAutoTable {
    fn load(path: &Path) -> Option<HeapAutoTable> {
        use std::io::{BufRead, BufReader, Seek};
        let file = std::fs::File::open(path).ok()?;
        let mut r = BufReader::with_capacity(64 * 1024, file);
        let mut counts = AutoCounts::default();
        let mut line = String::new();
        loop {
            line.clear();
            if r.read_line(&mut line).ok()? == 0 {
                break;
            }
            counts.feed(line.strip_suffix('\n').unwrap_or(&line));
        }
        r.rewind().ok()?;
        HeapAutoTable::parse_stream(counts, |on_line| {
            loop {
                line.clear();
                if r.read_line(&mut line).ok()? == 0 {
                    return Some(());
                }
                if !on_line(line.strip_suffix('\n').unwrap_or(&line)) {
                    return None;
                }
            }
        })
    }

    fn parse(text: &str) -> Option<HeapAutoTable> {
        let mut counts = AutoCounts::default();
        for line in text.split('\n') {
            counts.feed(line);
        }
        HeapAutoTable::parse_stream(counts, |on_line| {
            for line in text.split('\n') {
                if !on_line(line) {
                    return None;
                }
            }
            Some(())
        })
    }

    fn parse_stream(counts: AutoCounts, drive: impl FnOnce(&mut dyn FnMut(&str) -> bool) -> Option<()>) -> Option<HeapAutoTable> {
        let (mut t, mut n, mut a, mut l) = (0, 0, 0, [0; MAX_LEN + 1]);
        let mut d_arena = String::with_capacity(counts.d_bytes);
        let mut arena = String::with_capacity(counts.e_bytes.saturating_add(counts.d_bytes));
        let mut d: Vec<(Span, u64, u64)> = Vec::with_capacity(counts.d_cnt);
        let mut e: Vec<ERow> = Vec::with_capacity(counts.e_cnt);
        let mut g3: Vec<([u8; 3], u64)> = Vec::with_capacity(counts.g3_cnt);
        // Digits only: `parse` alone would take a leading `+`, which the Python reader refuses.
        let num = |x: Option<&str>| x.filter(|s| s.bytes().all(|b| b.is_ascii_digit())).and_then(|s| s.parse::<u64>().ok());
        let mut parse_line = |line: &str| -> Option<()> {
            if line.is_empty() || line.starts_with('#') {
                return Some(());
            }
            let mut it = line.split('\t');
            let f0 = it.next()?;
            let f1 = it.next();
            let f2 = it.next();
            let f3 = it.next();
            let f4 = it.next();
            match f0 {
                "T" => t = num(f1)?,
                "N" => n = num(f1)?,
                "A" => a = num(f1)?,
                "D" => {
                    let sp = intern(&mut d_arena, f1?)?;
                    d.push((sp, num(f2)?, num(f3)?));
                }
                "E" => {
                    let k = f1?;
                    if !valid(k) {
                        return None;
                    }
                    // An optional fourth field, the mark `nopredict` and nothing else (docs/spec/english-mixed.md §16.5).
                    let marked = match (f3, f4) {
                        (None, _) => false,
                        (Some(m), None) if m == NO_PREDICT => true,
                        _ => return None,
                    };
                    let sp = intern(&mut arena, k)?;
                    e.push(ERow { count: num(f2)?, off: sp.off, len: sp.len, nopredict: marked });
                }
                "G" => {
                    let g: [u8; 3] = f1?.as_bytes().try_into().ok()?;
                    if !ok_g3_key(g) {
                        return None;
                    }
                    g3.push((g, num(f2)?));
                }
                "L" => {
                    let k = num(f1).and_then(|v| usize::try_from(v).ok()).filter(|k| (UNSEEN_MIN..=MAX_LEN).contains(k))?;
                    l[k] = num(f2)?;
                }
                _ => return None,
            }
            Some(())
        };
        drive(&mut |line| parse_line(line).is_some())?;
        // A repeated D row: the last one wins. A repeated E or G row: no table.
        d.sort_by(|x, y| {
            let sx = &d_arena[x.0.off as usize..x.0.off as usize + x.0.len as usize];
            let sy = &d_arena[y.0.off as usize..y.0.off as usize + y.0.len as usize];
            sx.cmp(sy)
        });
        d.reverse();
        d.dedup_by(|x, y| {
            let sx = &d_arena[x.0.off as usize..x.0.off as usize + x.0.len as usize];
            let sy = &d_arena[y.0.off as usize..y.0.off as usize + y.0.len as usize];
            sx == sy
        });
        d.reverse();
        for row in &mut d {
            let k = &d_arena[row.0.off as usize..row.0.off as usize + row.0.len as usize];
            row.0 = intern(&mut arena, k)?;
        }
        drop(d_arena);
        // `e` and `g3` reject duplicates below, so unstable in-place sort avoids allocating a merge buffer.
        e.sort_unstable_by(|x, y| {
            let sx = &arena[x.off as usize..x.off as usize + x.len as usize];
            let sy = &arena[y.off as usize..y.off as usize + y.len as usize];
            sx.cmp(sy)
        });
        g3.sort_unstable_by_key(|r| r.0);
        if e.windows(2).any(|w| {
            let s0 = &arena[w[0].off as usize..w[0].off as usize + w[0].len as usize];
            let s1 = &arena[w[1].off as usize..w[1].off as usize + w[1].len as usize];
            s0 == s1
        }) || g3.windows(2).any(|w| w[0].0 == w[1].0)
        {
            return None;
        }
        let mut g2: Vec<([u8; 2], u64)> = Vec::new();
        for &(g, c) in &g3 {
            match g2.last_mut() {
                Some(last) if last.0 == [g[0], g[1]] => last.1 = last.1.checked_add(c)?,
                _ => g2.push(([g[0], g[1]], c)),
            }
        }
        let sum_l = l.iter().try_fold(0u64, |s, &x| s.checked_add(x))?;
        if !(t > 0 && n > 0) {
            return None;
        }
        Some(HeapAutoTable {
            t,
            n,
            a,
            arena: arena.into_boxed_str(),
            d: d.into_boxed_slice(),
            e: e.into_boxed_slice(),
            g3: g3.into_boxed_slice(),
            g2: g2.into_boxed_slice(),
            l,
            sum_l,
        })
    }

    fn s(&self, sp: Span) -> &str {
        &self.arena[sp.off as usize..sp.off as usize + sp.len as usize]
    }

    fn find<'a, T>(&self, rows: &'a [T], span: impl Fn(&T) -> Span, key: &str) -> Option<&'a T> {
        rows.binary_search_by(|r| self.s(span(r)).cmp(key)).ok().map(|i| &rows[i])
    }

    fn p_e_given(&self, ctx: &str) -> f64 {
        let p = self.n as f64 / self.t as f64;
        match self.find(&self.d, |r| r.0, ctx) {
            None => p,
            Some(&(_, a, b)) => (a as f64 + BETA * p) / (b as f64 + BETA),
        }
    }

    fn lp_char(&self, e: &[u8]) -> f64 {
        let mut lp = ((self.l[e.len()] as f64 + 1.0) / (self.sum_l as f64 + (MAX_LEN - UNSEEN_MIN + 1) as f64)).log10();
        let (mut x, mut y) = (b'^', b'^');
        for &z in e.iter().chain(std::iter::once(&b'$')) {
            let g3 = self.g3.binary_search_by_key(&[x, y, z], |r| r.0).ok().map_or(0, |i| self.g3[i].1) as f64;
            let g2 = self.g2.binary_search_by_key(&[x, y], |r| r.0).ok().map_or(0, |i| self.g2[i].1) as f64;
            lp += ((g3 + TRI_ADD) / (g2 + TRI_ADD * TRI_KINDS)).log10();
            (x, y) = (y, z);
        }
        lp
    }

    fn lp_word(&self, e: &str) -> f64 {
        let den = self.n as f64 + self.a as f64;
        if let Some(row) = self.find(&self.e, |r| r.span(), e) {
            return (row.count as f64 / den).log10();
        }
        let b = e.as_bytes();
        if b.len() < UNSEEN_MIN || b.len() > MAX_LEN || !b.iter().all(u8::is_ascii_lowercase) || self.a == 0 {
            return f64::NEG_INFINITY;
        }
        (self.a as f64 / den).log10() + self.lp_char(b)
    }

    fn has(&self, e: &str) -> bool {
        self.find(&self.e, |r| r.span(), e).is_some()
    }

    fn count(&self, e: &str) -> Option<u64> {
        self.find(&self.e, |r| r.span(), e).map(|r| r.count)
    }

    fn has_prefix(&self, p: &str) -> bool {
        let i = self.e.partition_point(|r| self.s(r.span()) < p);
        self.e.get(i).is_some_and(|r| self.s(r.span()).starts_with(p))
    }

    fn for_each_word(&self, mut f: impl FnMut(&str, u64)) {
        for r in self.e.iter() {
            f(self.s(r.span()), r.count);
        }
    }

    fn for_each_no_predict(&self, mut f: impl FnMut(&str)) {
        for r in self.e.iter().filter(|r| r.nopredict) {
            f(self.s(r.span()));
        }
    }
}

impl FileAutoTable {
    #[inline]
    fn fail_io() -> ! {
        panic!("{IO_PANIC_MSG}");
    }

    #[inline]
    fn arena_range(&self) -> (usize, usize) {
        self.hdr.segs[SEG_ARENA]
    }

    #[inline]
    fn checked_arena_abs(&self, off: u32, len: u16) -> (usize, usize) {
        let (a_off, a_len) = self.arena_range();
        let off_u = off as usize;
        let len_u = len as usize;
        let rel_end = off_u.checked_add(len_u).unwrap_or_else(|| Self::fail_io());
        if rel_end > a_len {
            Self::fail_io();
        }
        let abs = a_off.checked_add(off_u).unwrap_or_else(|| Self::fail_io());
        (abs, len_u)
    }

    /// Compares `SEG_ARENA[off..off+len]` against `target` without heap allocation.
    fn cmp_arena_bytes(&self, off: u32, len: u16, target: &[u8]) -> Ordering {
        let (abs, len_u) = self.checked_arena_abs(off, len);
        if let Some(map) = self.bf.mapped_slice() {
            let s = map.get(abs..abs + len_u).unwrap_or_else(|| Self::fail_io());
            return s.cmp(target);
        }
        let mut buf = [0u8; 64];
        let mut done = 0usize;
        let common = len_u.min(target.len());
        while done < common {
            let n = (common - done).min(buf.len());
            self.bf.read_exact_at(abs + done, &mut buf[..n]);
            let ord = buf[..n].cmp(&target[done..done + n]);
            if ord != Ordering::Equal {
                return ord;
            }
            done += n;
        }
        len_u.cmp(&target.len())
    }

    fn find_d(&self, ctx: &str) -> Option<(u64, u64)> {
        if self.d_count == 0 {
            return None;
        }
        let (d_off, _) = self.hdr.segs[SEG_D];
        let target = ctx.as_bytes();
        if let Some(map) = self.bf.mapped_slice() {
            let (a_off, a_len) = self.arena_range();
            let arena = map.get(a_off..a_off + a_len).unwrap_or_else(|| Self::fail_io());
            let mut lo = 0usize;
            let mut hi = self.d_count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rec = map.get(d_off + mid * 24..d_off + mid * 24 + 24).unwrap_or_else(|| Self::fail_io());
                let off = le_u32(rec, 0) as usize;
                let len = le_u16(rec, 4) as usize;
                let end = off.checked_add(len).unwrap_or_else(|| Self::fail_io());
                let s = arena.get(off..end).unwrap_or_else(|| Self::fail_io());
                match s.cmp(target) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return Some((le_u64(rec, 8), le_u64(rec, 16))),
                }
            }
            return None;
        }
        let (mut lo, mut hi) = match self.heads.as_ref().and_then(|h| h.d.as_ref()) {
            Some(dh) => dh.range_for(ctx, self.d_count, D_STRIDE)?,
            None => (0, self.d_count),
        };
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.bf.read_array::<24>(d_off + mid * 24);
            let off = le_u32(&rec, 0);
            let len = le_u16(&rec, 4);
            match self.cmp_arena_bytes(off, len, target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some((le_u64(&rec, 8), le_u64(&rec, 16))),
            }
        }
        None
    }

    fn find_e(&self, word: &str) -> Option<u64> {
        if self.e_count == 0 {
            return None;
        }
        let (e_off, _) = self.hdr.segs[SEG_E];
        let target = word.as_bytes();
        if let Some(map) = self.bf.mapped_slice() {
            let (a_off, a_len) = self.arena_range();
            let arena = map.get(a_off..a_off + a_len).unwrap_or_else(|| Self::fail_io());
            let mut lo = 0usize;
            let mut hi = self.e_count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rec = map.get(e_off + mid * 16..e_off + mid * 16 + 16).unwrap_or_else(|| Self::fail_io());
                let off = le_u32(rec, 8) as usize;
                let len = le_u16(rec, 12) as usize;
                let end = off.checked_add(len).unwrap_or_else(|| Self::fail_io());
                let s = arena.get(off..end).unwrap_or_else(|| Self::fail_io());
                match s.cmp(target) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return Some(le_u64(rec, 0)),
                }
            }
            return None;
        }
        let (mut lo, mut hi) = match self.heads.as_ref().and_then(|h| h.e.as_ref()) {
            Some(eh) => eh.range_for(word, self.e_count, E_STRIDE)?,
            None => (0, self.e_count),
        };
        let mut buf = [0u8; MAX_LEN];
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.bf.read_array::<16>(e_off + mid * 16);
            let off = le_u32(&rec, 8);
            let len = le_u16(&rec, 12);
            let (abs, len_u) = self.checked_arena_abs(off, len);
            if len_u > MAX_LEN {
                Self::fail_io();
            }
            self.bf.read_exact_at(abs, &mut buf[..len_u]);
            match buf[..len_u].cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(le_u64(&rec, 0)),
            }
        }
        None
    }

    fn find_g3(&self, key: [u8; 3]) -> u64 {
        if self.g3_count == 0 {
            return 0;
        }
        let (g3_off, _) = self.hdr.segs[SEG_G3];
        if let Some(map) = self.bf.mapped_slice() {
            let mut lo = 0usize;
            let mut hi = self.g3_count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rec = map.get(g3_off + mid * 16..g3_off + mid * 16 + 16).unwrap_or_else(|| Self::fail_io());
                let k = [rec[0], rec[1], rec[2]];
                match k.cmp(&key) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return le_u64(rec, 8),
                }
            }
            return 0;
        }
        let (mut lo, mut hi) = match self.heads.as_ref().and_then(|h| h.g3.as_ref()) {
            Some(gh) if !gh.is_empty() => {
                let g = gh.partition_point(|&h| h <= key);
                if g == 0 {
                    return 0;
                }
                ((g - 1) * G3_STRIDE, (g * G3_STRIDE).min(self.g3_count))
            }
            _ => (0, self.g3_count),
        };
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.bf.read_array::<16>(g3_off + mid * 16);
            let k = [rec[0], rec[1], rec[2]];
            match k.cmp(&key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return le_u64(&rec, 8),
            }
        }
        0
    }

    fn find_g2(&self, key: [u8; 2]) -> u64 {
        if self.g2_count == 0 {
            return 0;
        }
        let (g2_off, _) = self.hdr.segs[SEG_G2];
        if let Some(map) = self.bf.mapped_slice() {
            let mut lo = 0usize;
            let mut hi = self.g2_count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rec = map.get(g2_off + mid * 16..g2_off + mid * 16 + 16).unwrap_or_else(|| Self::fail_io());
                let k = [rec[0], rec[1]];
                match k.cmp(&key) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return le_u64(rec, 8),
                }
            }
            return 0;
        }
        let mut lo = 0usize;
        let mut hi = self.g2_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.bf.read_array::<16>(g2_off + mid * 16);
            let k = [rec[0], rec[1]];
            match k.cmp(&key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return le_u64(&rec, 8),
            }
        }
        0
    }

    fn p_e_given(&self, ctx: &str) -> f64 {
        let p = self.hdr.n as f64 / self.hdr.t as f64;
        match self.find_d(ctx) {
            None => p,
            Some((a, b)) => (a as f64 + BETA * p) / (b as f64 + BETA),
        }
    }

    fn lp_char(&self, e: &[u8]) -> f64 {
        let mut lp = ((self.hdr.l[e.len()] as f64 + 1.0) / (self.hdr.sum_l as f64 + (MAX_LEN - UNSEEN_MIN + 1) as f64)).log10();
        let (mut x, mut y) = (b'^', b'^');
        for &z in e.iter().chain(std::iter::once(&b'$')) {
            let g3 = self.find_g3([x, y, z]) as f64;
            let g2 = self.find_g2([x, y]) as f64;
            lp += ((g3 + TRI_ADD) / (g2 + TRI_ADD * TRI_KINDS)).log10();
            (x, y) = (y, z);
        }
        lp
    }

    fn lp_word(&self, e: &str) -> f64 {
        let den = self.hdr.n as f64 + self.hdr.a as f64;
        if let Some(count) = self.find_e(e) {
            return (count as f64 / den).log10();
        }
        let b = e.as_bytes();
        if b.len() < UNSEEN_MIN || b.len() > MAX_LEN || !b.iter().all(u8::is_ascii_lowercase) || self.hdr.a == 0 {
            return f64::NEG_INFINITY;
        }
        (self.hdr.a as f64 / den).log10() + self.lp_char(b)
    }

    fn has(&self, e: &str) -> bool {
        self.find_e(e).is_some()
    }

    /// The first word not below `p` is the one that starts with it, if any does. Searches the whole of `SEG_E`: the first word of a prefix can
    /// sit in the block after the one its `heads` entry names.
    fn has_prefix(&self, p: &str) -> bool {
        let (e_off, _) = self.hdr.segs[SEG_E];
        let mut buf = [0u8; MAX_LEN];
        let mut word = |i: usize| -> usize {
            let rec = self.bf.read_array::<16>(e_off + i * 16);
            let (abs, len) = self.checked_arena_abs(le_u32(&rec, 8), le_u16(&rec, 12));
            if len > MAX_LEN {
                Self::fail_io();
            }
            self.bf.read_exact_at(abs, &mut buf[..len]);
            match buf[..len].cmp(p.as_bytes()) {
                Ordering::Less => 0,
                _ if buf[..len].starts_with(p.as_bytes()) => 1,
                _ => 2,
            }
        };
        let (mut lo, mut hi) = (0usize, self.e_count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match word(mid) {
                0 => lo = mid + 1,
                1 => return true,
                _ => hi = mid,
            }
        }
        false
    }

    /// Streams `SEG_E` and `SEG_ARENA` sequentially in 32 KiB chunks with zero per-word heap allocation
    /// (bypassing `BlockCache` in `MemoryFirst`, or slicing directly in `SpeedFirst`).
    fn sweep_e(&self, only_nopredict: bool, mut f: impl FnMut(&str, u64)) {
        if self.e_count == 0 {
            return;
        }
        let (e_off, e_len) = self.hdr.segs[SEG_E];
        let (a_off, a_len) = self.arena_range();
        if let Some(map) = self.bf.mapped_slice() {
            let e_bytes = map.get(e_off..e_off + e_len).unwrap_or_else(|| Self::fail_io());
            let a_bytes = map.get(a_off..a_off + a_len).unwrap_or_else(|| Self::fail_io());
            for rec in e_bytes.chunks_exact(16) {
                let nopredict = rec[14];
                if nopredict > 1 || rec[15] != 0 {
                    Self::fail_io();
                }
                if only_nopredict && nopredict == 0 {
                    continue;
                }
                let off = le_u32(rec, 8) as usize;
                let len = le_u16(rec, 12) as usize;
                let end = off.checked_add(len).unwrap_or_else(|| Self::fail_io());
                if len == 0 || len > MAX_LEN || end > a_bytes.len() {
                    Self::fail_io();
                }
                let w = std::str::from_utf8(&a_bytes[off..end]).unwrap_or_else(|_| Self::fail_io());
                if !valid(w) {
                    Self::fail_io();
                }
                f(w, le_u64(rec, 0));
            }
            return;
        }

        let mut e_buf = vec![0u8; SWEEP_BUF];
        let mut a_buf = vec![0u8; SWEEP_BUF];
        let mut a_start = 0usize;
        let mut a_filled = 0usize;
        let mut word_buf = [0u8; MAX_LEN];
        let mut pos = 0usize;
        while pos < e_len {
            let chunk = (e_len - pos).min(SWEEP_BUF);
            let chunk = chunk - (chunk % 16);
            self.bf.read_direct_exact_at(e_off + pos, &mut e_buf[..chunk]);
            for rec in e_buf[..chunk].chunks_exact(16) {
                let nopredict = rec[14];
                if nopredict > 1 || rec[15] != 0 {
                    Self::fail_io();
                }
                if only_nopredict && nopredict == 0 {
                    continue;
                }
                let off = le_u32(rec, 8) as usize;
                let len = le_u16(rec, 12) as usize;
                let end = off.checked_add(len).unwrap_or_else(|| Self::fail_io());
                if len == 0 || len > MAX_LEN || end > a_len {
                    Self::fail_io();
                }
                if off < a_start || end > a_start + a_filled {
                    let read_len = (a_len - off).min(SWEEP_BUF);
                    if read_len < len {
                        Self::fail_io();
                    }
                    self.bf.read_direct_exact_at(a_off + off, &mut a_buf[..read_len]);
                    a_start = off;
                    a_filled = read_len;
                }
                let rel = off - a_start;
                word_buf[..len].copy_from_slice(&a_buf[rel..rel + len]);
                let w = std::str::from_utf8(&word_buf[..len]).unwrap_or_else(|_| Self::fail_io());
                if !valid(w) {
                    Self::fail_io();
                }
                f(w, le_u64(rec, 0));
            }
            pos += chunk;
        }
    }
}

impl AutoTable {
    /// Where this table came from: `"mmap"` for `english-auto.sjea` (either `BlockFile` or whole-file mapping), `"text"` for `english.tsv`.
    pub fn source(&self) -> &'static str {
        match &self.inner {
            Inner::Heap(_) => "text",
            Inner::File(_) => "mmap",
        }
    }

    #[cfg(test)]
    pub(crate) fn is_whole_mapped(&self) -> Option<bool> {
        match &self.inner {
            Inner::Heap(_) => None,
            Inner::File(f) => Some(f.bf.is_mapped()),
        }
    }

    #[cfg(test)]
    pub(crate) fn resident_heap_bytes(&self) -> usize {
        match &self.inner {
            Inner::Heap(h) => {
                use std::mem::size_of_val;
                h.arena.len() + size_of_val(&*h.d) + size_of_val(&*h.e) + size_of_val(&*h.g3) + size_of_val(&*h.g2)
            }
            Inner::File(f) => f.heads.as_ref().map_or(0, PageHeads::heap_bytes),
        }
    }

    /// The heap bytes of each section (`core_size` prints them): the arena, then every array as length × element size; and the row counts.
    #[cfg(test)]
    pub(crate) fn field_bytes(&self) -> Vec<(&'static str, usize, usize)> {
        use std::mem::size_of_val;
        match &self.inner {
            Inner::Heap(h) => vec![
                ("arena", h.arena.len(), h.arena.len()),
                ("d", size_of_val(&*h.d), h.d.len()),
                ("e", size_of_val(&*h.e), h.e.len()),
                ("g3", size_of_val(&*h.g3), h.g3.len()),
                ("g2", size_of_val(&*h.g2), h.g2.len()),
            ],
            Inner::File(f) => {
                let d_h = f.heads.as_ref().and_then(|h| h.d.as_ref()).map_or(0, StrHeads::heap_bytes);
                let e_h = f.heads.as_ref().and_then(|h| h.e.as_ref()).map_or(0, StrHeads::heap_bytes);
                let g3_h = f.heads.as_ref().and_then(|h| h.g3.as_ref()).map_or(0, |b| b.len() * 3);
                vec![
                    ("heads_d", d_h, f.d_count),
                    ("heads_e", e_h, f.e_count),
                    ("heads_g3", g3_h, f.g3_count),
                    ("g2", 0, f.g2_count),
                ]
            }
        }
    }

    /// Read `english.tsv` from `path` in two 64 KiB buffered passes so the file text is never held in memory,
    /// matching `parse(&std::fs::read_to_string(path))` on every valid and malformed input (CRLF included).
    pub fn load(path: &Path) -> Option<AutoTable> {
        HeapAutoTable::load(path).map(|h| AutoTable { inner: Inner::Heap(h) })
    }

    pub fn parse(text: &str) -> Option<AutoTable> {
        HeapAutoTable::parse(text).map(|h| AutoTable { inner: Inner::Heap(h) })
    }

    /// (N(C->E) + beta P(E)) / (N(C) + beta), P(E) = N(E) / T; no D row for `ctx`: P(E).
    pub fn p_e_given(&self, ctx: &str) -> f64 {
        match &self.inner {
            Inner::Heap(h) => h.p_e_given(ctx),
            Inner::File(f) => f.p_e_given(ctx),
        }
    }

    /// log10 P(e | E): a word of the table by its count; a word of five or more letters the table lacks by the pruned mass and its letters;
    /// anything else (shorter, or with a digit) is minus infinity.
    pub fn lp_word(&self, e: &str) -> f64 {
        match &self.inner {
            Inner::Heap(h) => h.lp_word(e),
            Inner::File(f) => f.lp_word(e),
        }
    }

    /// lpE = log10 P(E | C) + log10 P(e | E).
    pub fn lp_e(&self, ctx: &str, e: &str) -> f64 {
        self.p_e_given(ctx).log10() + self.lp_word(e)
    }

    /// Whether the table has an `E` row for `e` (tools: "not in the table").
    pub fn has(&self, e: &str) -> bool {
        match &self.inner {
            Inner::Heap(h) => h.has(e),
            Inner::File(f) => f.has(e),
        }
    }

    /// The count of the `E` row of `e`.
    pub fn count(&self, e: &str) -> Option<u64> {
        match &self.inner {
            Inner::Heap(h) => h.count(e),
            Inner::File(f) => f.find_e(e),
        }
    }

    /// Whether some `E` row starts with `p` (`p` itself included).
    pub fn has_prefix(&self, p: &str) -> bool {
        match &self.inner {
            Inner::Heap(h) => h.has_prefix(p),
            Inner::File(f) => f.has_prefix(p),
        }
    }

    /// Visits every `E` row in sorted word order without per-word heap allocation.
    pub fn for_each_word(&self, mut f: impl FnMut(&str, u64)) {
        match &self.inner {
            Inner::Heap(h) => h.for_each_word(&mut f),
            Inner::File(ft) => ft.sweep_e(false, &mut f),
        }
    }

    /// Visits every word marked `nopredict` in sorted word order without per-word heap allocation.
    pub fn for_each_no_predict(&self, mut f: impl FnMut(&str)) {
        match &self.inner {
            Inner::Heap(h) => h.for_each_no_predict(&mut f),
            Inner::File(ft) => ft.sweep_e(true, |w, _| f(w)),
        }
    }
}

/// lpZ of a decision point: the log10 sum of the compatible words' probabilities, plus the reading term of the best of them, minus the
/// penalties of the keys that were replaced, replaced by the same key, and taken out of column order. The subtractions in this order.
pub fn lp_z(sum: f64, term: f64, n_ow: u32, n_dup: u32, n_rev: u32, p: &Params) -> f64 {
    sum + term - p.kappa * n_ow as f64 - p.kappa_dup * n_dup as f64 - p.kappa_rev * n_rev as f64
}

/// English wins only when strictly higher than Zhuyin plus theta.
pub fn takes_english(lp_e: f64, lp_z: f64, p: &Params) -> bool {
    lp_e > lp_z + p.theta
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    const TINY: &str = "# t\nT\t1000\nN\t40\nA\t10\nD\t用\t5\t20\nE\tok\t30\nE\tspeech\t10\nG\t^^s\t2\nG\t^sp\t1\nG\tspe\t1\nG\tee$\t1\nL\t5\t3\nL\t6\t1\n";

    fn words_vec(t: &AutoTable) -> Vec<(String, u64)> {
        let mut v = Vec::new();
        t.for_each_word(|w, c| v.push((w.to_string(), c)));
        v
    }

    fn no_predict_vec(t: &AutoTable) -> Vec<String> {
        let mut v = Vec::new();
        t.for_each_no_predict(|w| v.push(w.to_string()));
        v
    }

    fn as_heap(t: &AutoTable) -> &HeapAutoTable {
        match &t.inner {
            Inner::Heap(h) => h,
            Inner::File(_) => panic!("expected Heap variant"),
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("shanjie-sjea-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn resign_sjea(img: &mut [u8]) {
        let h = crate::eval::sha256_zeroed(img, HASH_AT..HASH_AT + 32);
        img[HASH_AT..HASH_AT + 32].copy_from_slice(&h);
    }

    #[test]
    fn the_string_rule() {
        for (e, ok) in [("ok", true), ("gta6", true), ("a", true), ("", false), ("6a", false), ("Ok", false), ("a.b", false), (&"a".repeat(32), true), (&"a".repeat(33), false)] {
            assert_eq!(valid(e), ok, "{e}");
        }
    }

    #[test]
    fn the_three_cases_of_a_word() {
        let t = AutoTable::parse(TINY).unwrap();
        assert_eq!(t.lp_word("ok"), (30.0f64 / 50.0).log10());
        assert!(t.lp_word("spell").is_finite() && t.lp_word("zzzzz").is_finite(), "an unseen trigram is still a number");
        assert!(t.lp_word("spell") > t.lp_word("zzzzz"));
        for e in ["zzzz", "abcd9", "ls"] {
            assert_eq!(t.lp_word(e), f64::NEG_INFINITY, "{e}");
        }
        assert_eq!(t.p_e_given("用"), (5.0 + 0.04) / 21.0);
        assert_eq!(t.p_e_given("我"), 0.04);
    }

    #[test]
    fn a_bad_table_is_no_table() {
        for bad in ["", "T\t0\nN\t1\n", "T\t9\nN\t1\nX\t1\n", "T\t9\nN\t1\nE\tOk\t1\n", "T\t9\nN\t1\nE\tok\t1\nE\tok\t2\n", "T\t9\nN\t1\nG\tab\t1\n", "T\t9\nN\t1\nL\t4\t1\n", "T\t9\nN\t1\nG\ta$b\t1\n"] {
            assert!(AutoTable::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_tie_is_zhuyin() {
        let p = Params { theta: 1.0, kappa: 1.0, kappa_dup: 3.0, kappa_rev: 2.0 };
        assert_eq!(lp_z(-2.0, -0.5, 4, 1, 1, &p), -2.0 - 0.5 - 4.0 - 3.0 - 2.0);
        assert!(!takes_english(-1.0, -2.0, &p) && takes_english(-0.9, -2.0, &p));
        assert!(!takes_english(f64::NEG_INFINITY, f64::NEG_INFINITY, &p));
    }

    /// `AutoTable` as it was before the flat arrays (a `HashMap` per section), kept so that the test below can compare the two bit for bit on the shipped table.
    struct AutoTableOracle {
        t: u64,
        n: u64,
        a: u64,
        d: HashMap<String, (u64, u64)>,
        e: HashMap<String, u64>,
        g3: HashMap<[u8; 3], u64>,
        g2: HashMap<[u8; 2], u64>,
        l: [u64; MAX_LEN + 1],
        sum_l: u64,
    }

    impl AutoTableOracle {
        fn parse(text: &str) -> Option<AutoTableOracle> {
            let mut tb = AutoTableOracle { t: 0, n: 0, a: 0, d: HashMap::new(), e: HashMap::new(), g3: HashMap::new(), g2: HashMap::new(), l: [0; MAX_LEN + 1], sum_l: 0 };
            for line in text.split('\n') {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let f: Vec<&str> = line.split('\t').collect();
                let num = |i: usize| f.get(i).filter(|x| x.bytes().all(|b| b.is_ascii_digit())).and_then(|x| x.parse::<u64>().ok());
                match *f.first()? {
                    "T" => tb.t = num(1)?,
                    "N" => tb.n = num(1)?,
                    "A" => tb.a = num(1)?,
                    "D" => {
                        tb.d.insert(f.get(1)?.to_string(), (num(2)?, num(3)?));
                    }
                    "E" => {
                        let e = *f.get(1)?;
                        // The optional fourth field: `nopredict` only (it does not change any score).
                        if !matches!(f.get(3..), Some([]) | None | Some([super::NO_PREDICT])) {
                            return None;
                        }
                        if !valid(e) || tb.e.insert(e.to_string(), num(2)?).is_some() {
                            return None;
                        }
                    }
                    "G" => {
                        let g: [u8; 3] = f.get(1)?.as_bytes().try_into().ok()?;
                        if !ok_g3_key(g) || tb.g3.insert(g, num(2)?).is_some() {
                            return None;
                        }
                        *tb.g2.entry([g[0], g[1]]).or_default() += tb.g3[&g];
                    }
                    "L" => {
                        let n = num(1).and_then(|n| usize::try_from(n).ok()).filter(|n| (UNSEEN_MIN..=MAX_LEN).contains(n))?;
                        tb.l[n] = num(2)?;
                    }
                    _ => return None,
                }
            }
            tb.sum_l = tb.l.iter().sum();
            (tb.t > 0 && tb.n > 0).then_some(tb)
        }

        fn p_e_given(&self, ctx: &str) -> f64 {
            let p = self.n as f64 / self.t as f64;
            match self.d.get(ctx) {
                None => p,
                Some(&(a, b)) => (a as f64 + BETA * p) / (b as f64 + BETA),
            }
        }

        fn lp_char(&self, e: &[u8]) -> f64 {
            let mut lp = ((self.l[e.len()] as f64 + 1.0) / (self.sum_l as f64 + (MAX_LEN - UNSEEN_MIN + 1) as f64)).log10();
            let (mut x, mut y) = (b'^', b'^');
            for &z in e.iter().chain(std::iter::once(&b'$')) {
                let g3 = self.g3.get(&[x, y, z]).copied().unwrap_or(0) as f64;
                let g2 = self.g2.get(&[x, y]).copied().unwrap_or(0) as f64;
                lp += ((g3 + TRI_ADD) / (g2 + TRI_ADD * TRI_KINDS)).log10();
                (x, y) = (y, z);
            }
            lp
        }

        fn lp_word(&self, e: &str) -> f64 {
            let den = self.n as f64 + self.a as f64;
            if let Some(&n) = self.e.get(e) {
                return (n as f64 / den).log10();
            }
            let b = e.as_bytes();
            if b.len() < UNSEEN_MIN || b.len() > MAX_LEN || !b.iter().all(u8::is_ascii_lowercase) || self.a == 0 {
                return f64::NEG_INFINITY;
            }
            (self.a as f64 / den).log10() + self.lp_char(b)
        }

        fn lp_e(&self, ctx: &str, e: &str) -> f64 {
            self.p_e_given(ctx).log10() + self.lp_word(e)
        }
    }

    fn shipped() -> String {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon/english.tsv")).unwrap()
    }

    /// A key, the key plus a trailing U+1, and the key without its last character.
    fn near(keys: &[&str]) -> Vec<String> {
        let mut out = vec![String::new()];
        for k in keys {
            let mut cut = k.to_string();
            cut.pop();
            out.extend([k.to_string(), format!("{k}\u{1}"), cut]);
        }
        out
    }

    #[test]
    fn auto_table_flat_equals_hashmap_oracle() {
        let text = shipped();
        let (new, old) = (AutoTable::parse(&text).unwrap(), AutoTableOracle::parse(&text).unwrap());
        let nh = as_heap(&new);
        let (mut dkeys, mut ekeys): (Vec<&str>, Vec<&str>) = (old.d.keys().map(String::as_str).collect(), old.e.keys().map(String::as_str).collect());
        dkeys.sort();
        ekeys.sort();
        assert!(nh.d.len() == old.d.len() && nh.e.len() == old.e.len() && nh.g3.len() == old.g3.len() && nh.g2.len() == old.g2.len());
        // (h) p_e_given
        let mut n_h = 0;
        for k in near(&dkeys).iter().chain(&near(&ekeys)) {
            assert_eq!(new.p_e_given(k).to_bits(), old.p_e_given(k).to_bits(), "p_e_given {k:?}");
            n_h += 1;
        }
        // (i) lp_word and (k) has: E keys, E keys + q, E keys minus the last letter, unseen strings of 1 to 33 characters
        let mut strings: Vec<String> = ekeys.iter().flat_map(|k| [k.to_string(), format!("{k}q"), k[..k.len() - 1].to_string()]).collect();
        strings.extend((1..=33).flat_map(|n| ["zqxjv", "abcde", "spell", "q"].map(|s| s.chars().cycle().take(n).collect::<String>())));
        let mut n_i = 0;
        for e in &strings {
            assert_eq!(new.lp_word(e).to_bits(), old.lp_word(e).to_bits(), "lp_word {e:?}");
            assert_eq!(new.has(e), old.e.contains_key(e), "has {e:?}");
            n_i += 1;
        }
        // (j) lp_e: every D key x 8 fixed strings
        let fixed = [ekeys[0].to_string(), ekeys[ekeys.len() - 1].to_string(), "zqxjv".to_string(), "zqxj".to_string(), "gta6".to_string(), String::new(), "a".repeat(32), "a".repeat(33)];
        let mut n_j = 0;
        for c in &dkeys {
            for e in &fixed {
                assert_eq!(new.lp_e(c, e).to_bits(), old.lp_e(c, e).to_bits(), "lp_e {c:?} {e:?}");
                n_j += 1;
            }
        }
        // (l) words
        let got = words_vec(&new);
        let (got_set, old_set): (HashSet<_>, HashSet<_>) = (got.iter().cloned().collect(), old.e.iter().map(|(w, n)| (w.clone(), *n)).collect());
        assert_eq!(got.len(), got_set.len());
        assert_eq!(got_set, old_set);
        assert!(!dkeys.is_empty() && !ekeys.is_empty(), "the shipped english.tsv has D and E rows: an empty section would make the counts below vacuous");
        assert!(n_h >= dkeys.len() + ekeys.len() && n_i >= ekeys.len() && n_j == dkeys.len() * 8 && got.len() == old.e.len());
        println!("oracle-compared english p_e_given={n_h} lp_word/has={n_i} lp_e={n_j} words={} (D={} E={} G3={} G2={})", got.len(), dkeys.len(), ekeys.len(), nh.g3.len(), nh.g2.len());
    }

    /// docs/spec/english-mixed.md §16.5: an E row's optional fourth field is `nopredict` and nothing else; the mark changes no score.
    #[test]
    fn the_nopredict_mark() {
        let marked = TINY.replace("E\tok\t30\n", "E\tok\t30\tnopredict\n");
        let (plain, t) = (AutoTable::parse(TINY).unwrap(), AutoTable::parse(&marked).unwrap());
        assert_eq!(no_predict_vec(&t), ["ok"]);
        assert!(no_predict_vec(&plain).is_empty());
        for w in ["ok", "speech", "abcde"] {
            assert_eq!(t.lp_word(w).to_bits(), plain.lp_word(w).to_bits(), "lp_word {w}");
            assert_eq!(t.has(w), plain.has(w));
        }
        assert_eq!(words_vec(&t), words_vec(&plain));
        for bad in ["E\tok\t30\tNOPREDICT\n", "E\tok\t30\tx\n", "E\tok\t30\tnopredict\tx\n", "E\tok\t30\t\n"] {
            assert!(AutoTable::parse(&TINY.replace("E\tok\t30\n", bad)).is_none(), "{bad:?} is no table");
        }
    }

    #[test]
    fn repeated_rows_and_limits() {
        let head = "T\t100\nN\t10\nA\t5\n";
        // D and L: the last row wins; E and G repeated: no table.
        let t = AutoTable::parse(&format!("{head}D\ta\t1\t2\nD\ta\t3\t4\nL\t5\t7\nL\t5\t8\nE\tok\t3\nG\t^^s\t2\nG\t^^t\t3\n")).unwrap();
        let th = as_heap(&t);
        assert_eq!(t.p_e_given("a").to_bits(), ((3.0 + 0.1) / 5.0f64).to_bits());
        assert_eq!((th.sum_l, th.g2.len(), th.g2[0].1), (8, 1, 5), "G rows of one (x, y) pair add up in `g2`");
        assert!(AutoTable::parse(&format!("{head}E\tok\t1\nE\tok\t2\n")).is_none());
        assert!(AutoTable::parse(&format!("{head}G\t^^s\t1\nG\t^^s\t2\n")).is_none());
        assert!(AutoTable::parse("T\t100\r\nN\t10\n").is_none(), "CRLF keeps the CR in the number");
        let big = AutoTable::parse(&format!("{head}E\tok\t{}\n", u64::from(u32::MAX) + 5)).unwrap();
        assert_eq!(words_vec(&big), [("ok".to_string(), u64::from(u32::MAX) + 5)]);
        assert!(AutoTable::parse(&format!("{head}L\t5\t{}\n", u64::from(u32::MAX) + 5)).is_some());
        assert!(AutoTable::parse(&format!("{head}L\t{}\t1\n", u64::from(u32::MAX) + 5)).is_none(), "an L length past u32::MAX is no table");
        assert!(AutoTable::parse(&format!("{head}L\t5\t{}\nL\t6\t1\n", u64::MAX)).is_none(), "sum_l overflow is a None, not a panic");
        let key = |n: usize| "a".repeat(n);
        assert!(AutoTable::parse(&format!("{head}D\t{}\t1\t1\n", key(u16::MAX as usize))).is_some());
        assert!(AutoTable::parse(&format!("{head}D\t{}\t1\t1\n", key(u16::MAX as usize + 1))).is_none());
    }

    #[test]
    fn load_matches_parse_on_valid_and_edge_cases() {
        let dir = temp_dir("auto-load");
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let head = "T\t100\nN\t10\nA\t5\n";
        let valid_text = format!(
            "# comment\n\n{head}D\ta\t1\t2\nD\ta\t3\t4\nD\tb\t2\t5\nL\t5\t7\nL\t5\t8\nE\tok\t3\tnopredict\nE\tchat\t9\nG\t^^s\t2\nG\t^^t\t3\n"
        );
        let p_valid = write("valid.tsv", valid_text.as_bytes());
        let (parsed, loaded) = (AutoTable::parse(&valid_text).unwrap(), AutoTable::load(&p_valid).unwrap());
        assert_eq!(loaded.field_bytes(), parsed.field_bytes());
        assert_eq!(words_vec(&loaded), words_vec(&parsed));
        assert_eq!(no_predict_vec(&loaded), no_predict_vec(&parsed));
        for (c, w) in [("a", "ok"), ("b", "chat"), ("z", "abcde")] {
            assert_eq!(loaded.lp_e(c, w).to_bits(), parsed.lp_e(c, w).to_bits());
        }
        assert!(AutoTable::load(&write("dup-e.tsv", format!("{head}E\tok\t1\nE\tok\t2\n").as_bytes())).is_none());
        assert!(AutoTable::load(&write("dup-g.tsv", format!("{head}G\t^^s\t1\nG\t^^s\t2\n").as_bytes())).is_none());
        assert!(AutoTable::load(&write("crlf.tsv", b"T\t100\r\nN\t10\n")).is_none());
        assert!(AutoTable::load(&write("bad-utf8.tsv", b"T\t100\n\xff\xfe\n")).is_none());
        assert!(AutoTable::load(&dir.join("does-not-exist.tsv")).is_none());
        let kmax = "a".repeat(u16::MAX as usize);
        let kover = "a".repeat(u16::MAX as usize + 1);
        assert!(AutoTable::load(&write("kmax.tsv", format!("{head}D\t{kmax}\t1\t1\n").as_bytes())).is_some());
        assert!(AutoTable::load(&write("kover.tsv", format!("{head}D\t{kover}\t1\t1\n").as_bytes())).is_none());
        let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon/english.tsv");
        if shipped.is_file() {
            let text = std::fs::read_to_string(&shipped).unwrap();
            let (p, l) = (AutoTable::parse(&text).unwrap(), AutoTable::load(&shipped).unwrap());
            assert_eq!(l.field_bytes(), p.field_bytes());
            assert_eq!(words_vec(&l), words_vec(&p));
            for (c, w) in [("的", "ok"), ("是", "chatgpt"), ("", "unseenword")] {
                assert_eq!(l.lp_e(c, w).to_bits(), p.lp_e(c, w).to_bits());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SEC-3A-09: `ERow` is packed to 16 bytes, preserves `u64` counts > `u32::MAX` and `nopredict`,
    /// and `field_bytes()` accounts for `e` at 16 bytes/row.
    #[test]
    fn erow_packed_layout_preserves_u64_count_and_nopredict() {
        assert_eq!(std::mem::size_of::<ERow>(), 16);
        let big_count = u64::from(u32::MAX) + 123_456;
        let text = format!(
            "T\t1000\nN\t10\nA\t5\nL\t5\t10\nE\tok\t{big_count}\tnopredict\nE\thi\t42\nG\t^^s\t2\n"
        );
        let t = AutoTable::parse(&text).unwrap();
        assert_eq!(words_vec(&t), [("hi".to_string(), 42), ("ok".to_string(), big_count)]);
        assert_eq!(no_predict_vec(&t), ["ok"]);
        let e_bytes = t.field_bytes().into_iter().find(|(k, _, _)| *k == "e").unwrap().1;
        assert_eq!(e_bytes, 2 * 16);
    }

    #[test]
    fn sjea_rejects_every_corrupt_or_hostile_image_without_leaking_paths() {
        let base_text = "T\t1000\nN\t40\nA\t10\nD\t中\t1\t2\nD\t用\t5\t20\nE\tapple\t12\tnopredict\nE\tzoo\t30\nG\t^^a\t2\nG\t^^b\t3\nG\t^ap\t1\nL\t5\t3\nL\t6\t1\n";
        let h = HeapAutoTable::parse(base_text).unwrap();
        let src_sha = crate::eval::sha256(base_text.as_bytes());
        let good = encode_sjea(&h, base_text.len() as u64, src_sha).unwrap();
        let (good_hdr, _) = validate_sjea(&good, true).unwrap();

        let assert_err = |bytes: &[u8], expected: SjeaError, label: &str| {
            let err = validate_sjea(bytes, true).err().expect(label);
            assert_eq!(err, expected, "{label}");
            let msg = err.to_string();
            assert!(!msg.contains('/') && !msg.contains("apple") && !msg.contains("zoo"), "R2 leak in {msg}");
        };

        // Magic, version, flags, truncation, hash
        let mut b = good.clone();
        b[0] = b'X';
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Magic, "bad magic");

        let mut b = good.clone();
        b[8..12].copy_from_slice(&2u32.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Version, "bad version");

        let mut b = good.clone();
        b[FLAGS_AT..FLAGS_AT + 4].copy_from_slice(&1u32.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Flags, "nonzero flags");

        assert_err(&good[..HEADER_LEN - 1], SjeaError::Size, "truncated header");
        assert_err(&good[..good.len() - 1], SjeaError::Hash, "truncated body / hash mismatch");

        let mut b = good.clone();
        b[T_AT] ^= 1;
        assert_err(&b, SjeaError::Hash, "tampered header without rehash");
        for at in [good.len() / 2, good.len() - 1] {
            let mut b = good.clone();
            b[at] ^= 1;
            assert_err(&b, SjeaError::Hash, "tampered body without rehash");
        }

        // Layout: gap, overlap, misaligned, nonzero pad, trailing bytes
        let mut b = good.clone();
        b.push(0);
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Layout, "trailing byte");

        let mut b = good.clone();
        let d_off = le_u64(&b, SEGS_AT + 16) as usize;
        let a_len = le_u64(&b, SEGS_AT + 8) as usize;
        let pad_pos = HEADER_LEN + a_len;
        if pad_pos < d_off {
            b[pad_pos] = 1;
            resign_sjea(&mut b);
            assert_err(&b, SjeaError::Layout, "nonzero inter-segment pad");
        } else {
            // Craft arena of length 1 (already valid) or shrink arena len descriptor to create a pad gap
            let mut gap = good.clone();
            gap[SEGS_AT + 8..SEGS_AT + 16].copy_from_slice(&((a_len - 1) as u64).to_le_bytes());
            gap[HEADER_LEN + a_len - 1] = 1;
            resign_sjea(&mut gap);
            assert_err(&gap, SjeaError::Layout, "nonzero inter-segment pad via shrunk arena");
        }

        let mut b = good.clone();
        b[SEGS_AT + 16..SEGS_AT + 24].copy_from_slice(&((d_off - 4) as u64).to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Layout, "misaligned/overlapping segment");

        // Counts: t == 0, n == 0, l[0..5] != 0, sum_l mismatch
        let mut b = good.clone();
        b[T_AT..T_AT + 8].copy_from_slice(&0u64.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Counts, "t == 0");

        let mut b = good.clone();
        b[N_AT..N_AT + 8].copy_from_slice(&0u64.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Counts, "n == 0");

        let mut b = good.clone();
        b[L_AT..L_AT + 8].copy_from_slice(&1u64.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Counts, "l[0] != 0");

        let mut b = good.clone();
        b[SUM_L_AT..SUM_L_AT + 8].copy_from_slice(&999u64.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::Counts, "sum_l mismatch");

        // Arena UTF-8
        let mut b = good.clone();
        b[HEADER_LEN] = 0xFF;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::ArenaUtf8, "invalid utf8 in arena");

        // D record pad != 0 and D order
        let d_off = good_hdr.segs[SEG_D].0;
        let mut b = good.clone();
        b[d_off + 6] = 1;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::DRecord, "D pad != 0");

        let mut b = good.clone();
        let d0: [u8; 24] = b[d_off..d_off + 24].try_into().unwrap();
        let d1: [u8; 24] = b[d_off + 24..d_off + 48].try_into().unwrap();
        b[d_off..d_off + 24].copy_from_slice(&d1);
        b[d_off + 24..d_off + 48].copy_from_slice(&d0);
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::DOrder, "D not strictly ascending");

        // E record pad != 0, nopredict > 1, empty E key, invalid E key, E order, E non-monotonic off
        let e_off = good_hdr.segs[SEG_E].0;
        let mut b = good.clone();
        b[e_off + 15] = 1;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::ERecord, "E pad != 0");

        let mut b = good.clone();
        b[e_off + 14] = 2;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::ERecord, "E nopredict > 1");

        let mut b = good.clone();
        b[e_off + 12..e_off + 14].copy_from_slice(&0u16.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::EWord, "empty E key");

        // Invalid E key (starts with digit / uppercase)
        let mut b = good.clone();
        b[HEADER_LEN] = b'9';
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::EWord, "E key fails valid()");

        let mut b = good.clone();
        let e0: [u8; 16] = b[e_off..e_off + 16].try_into().unwrap();
        let e1: [u8; 16] = b[e_off + 16..e_off + 32].try_into().unwrap();
        b[e_off..e_off + 16].copy_from_slice(&e1);
        b[e_off + 16..e_off + 32].copy_from_slice(&e0);
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::EOrder, "E not strictly ascending");

        // Non-monotonic SEG_E off: swap arena order directly for E ("zoo" before "apple").
        let mut b = good.clone();
        b[HEADER_LEN..HEADER_LEN + 8].copy_from_slice(b"zooapple");
        b[e_off + 8..e_off + 12].copy_from_slice(&3u32.to_le_bytes());
        b[e_off + 12..e_off + 14].copy_from_slice(&5u16.to_le_bytes());
        b[e_off + 16 + 8..e_off + 16 + 12].copy_from_slice(&0u32.to_le_bytes());
        b[e_off + 16 + 12..e_off + 16 + 14].copy_from_slice(&3u16.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::EMono, "E off non-monotonic");

        // SpanBudget DoS guard: duplicate identical span on both D rows so sum(d.len) + sum(e.len) > arena.len
        let mut b = good.clone();
        // Make both D rows point to the longest valid substring so sum exceeds arena_len
        // E spans sum to 8 (apple=5 + zoo=3). D spans currently sum to 6 (中=3 + 用=3). arena_len = 14.
        // Force first D row span to point to "apple" (off 0, len 5 > 3, and "apple" < "用"), making total 5 + 3 + 5 + 3 = 16 > 14!
        b[d_off..d_off + 4].copy_from_slice(&0u32.to_le_bytes());
        b[d_off + 4..d_off + 6].copy_from_slice(&5u16.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::SpanBudget, "overlapping spans exceed arena length");

        // G3 record pad, key domain, order
        let g3_off = good_hdr.segs[SEG_G3].0;
        let mut b = good.clone();
        b[g3_off + 3] = 1;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G3Record, "G3 pad != 0");

        let mut b = good.clone();
        b[g3_off + 2] = b'!';
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G3Key, "G3 invalid key domain");

        let mut b = good.clone();
        let r0: [u8; 16] = b[g3_off..g3_off + 16].try_into().unwrap();
        let r1: [u8; 16] = b[g3_off + 16..g3_off + 32].try_into().unwrap();
        b[g3_off..g3_off + 16].copy_from_slice(&r1);
        b[g3_off + 16..g3_off + 32].copy_from_slice(&r0);
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G3Order, "G3 not strictly ascending");

        // G2 pad, order, sum mismatch
        let g2_off = good_hdr.segs[SEG_G2].0;
        let mut b = good.clone();
        b[g2_off + 2] = 1;
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G2Record, "G2 pad != 0");

        let mut b = good.clone();
        let g0: [u8; 16] = b[g2_off..g2_off + 16].try_into().unwrap();
        let g1: [u8; 16] = b[g2_off + 16..g2_off + 32].try_into().unwrap();
        b[g2_off..g2_off + 16].copy_from_slice(&g1);
        b[g2_off + 16..g2_off + 32].copy_from_slice(&g0);
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G2Order, "G2 not strictly ascending");

        let mut b = good.clone();
        b[g2_off + 8..g2_off + 16].copy_from_slice(&999u64.to_le_bytes());
        resign_sjea(&mut b);
        assert_err(&b, SjeaError::G2Sum, "G2 sum mismatch");

        // MAX_FILE exceeded
        let dir = temp_dir("sjea-maxfile");
        let big = dir.join("big.sjea");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_FILE + 1).unwrap();
        drop(f);
        assert_eq!(open(&big, &dir, false, AssetMode::MemoryFirst).err(), Some(SjeaError::Size));
        assert_eq!(open(&big, &dir, false, AssetMode::SpeedFirst).err(), Some(SjeaError::Size));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sjea_unsorted_input_roundtrip_matches_heap() {
        let unsorted = concat!(
            "T\t500\nN\t50\nA\t10\n",
            "D\t用\t1\t5\nD\t中\t2\t9\nD\t用\t3\t10\nD\t的\t4\t8\n",
            "E\tzebra\t2\tnopredict\nE\talpha\t10\nE\tmiddle\t5\nE\tbeta\t7\tnopredict\n",
            "G\t^ap\t1\nG\t^^b\t3\nG\t^^a\t2\n",
            "L\t6\t2\nL\t5\t4\n",
        );
        let dir = temp_dir("sjea-unsorted");
        std::fs::write(dir.join("english.tsv"), unsorted).unwrap();
        let img = build_image(&dir).unwrap();
        let sjea_path = dir.join(FILE);
        std::fs::write(&sjea_path, &img).unwrap();

        let heap = AutoTable::parse(unsorted).unwrap();
        for mode in [AssetMode::MemoryFirst, AssetMode::SpeedFirst] {
            let loaded = open(&sjea_path, &dir, true, mode).unwrap();
            assert_eq!(loaded.source(), "mmap");
            assert_eq!(words_vec(&loaded), words_vec(&heap));
            assert_eq!(no_predict_vec(&loaded), no_predict_vec(&heap));
            for c in ["", "中", "用", "的", "無"] {
                for w in ["alpha", "beta", "middle", "zebra", "abcde", "zzzzz", "a1", ""] {
                    assert_eq!(loaded.lp_e(c, w).to_bits(), heap.lp_e(c, w).to_bits(), "{mode:?} {c} {w}");
                    assert_eq!(loaded.has(w), heap.has(w));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sjea_runtime_truncation_fails_closed_with_io_panic_msg() {
        let dir = temp_dir("sjea-trunc");
        let text = "T\t1000\nN\t40\nA\t10\nD\t用\t5\t20\nE\tok\t30\nE\tspeech\t10\nG\t^^s\t2\nL\t5\t3\n";
        std::fs::write(dir.join("english.tsv"), text).unwrap();
        let img = build_image(&dir).unwrap();
        let sjea_path = dir.join(FILE);
        std::fs::write(&sjea_path, &img).unwrap();

        let t = open(&sjea_path, &dir, true, AssetMode::MemoryFirst).unwrap();
        #[cfg(unix)]
        {
            // Truncate the backing file after opening.
            std::fs::OpenOptions::new().write(true).open(&sjea_path).unwrap().set_len(16).unwrap();
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                t.for_each_word(|_, _| {});
            }));
            let err = panic_res.expect_err("truncated .sjea must panic fail-closed");
            let msg = err.downcast_ref::<&str>().copied().or_else(|| err.downcast_ref::<String>().map(String::as_str)).unwrap_or("");
            assert_eq!(msg, IO_PANIC_MSG);
        }
        #[cfg(windows)]
        {
            // open_regular_file shares read-only, so external write/truncation is blocked by the OS.
            assert!(std::fs::OpenOptions::new().write(true).open(&sjea_path).is_err());
        }
        drop(t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sjea_shipped_full_equivalence_and_heap_budget() {
        let lex_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lexicon");
        let text = std::fs::read_to_string(lex_dir.join("english.tsv")).unwrap();
        let heap = AutoTable::parse(&text).unwrap();
        let hh = as_heap(&heap);

        let dir = temp_dir("sjea-shipped");
        let img = build_image(&lex_dir).unwrap();
        let sjea_path = dir.join(FILE);
        std::fs::write(&sjea_path, &img).unwrap();

        // Check both MemoryFirst and SpeedFirst on all 200k E, 50.8k D, 13.1k G3, 703 G2, and boundaries.
        let mem = open(&sjea_path, &lex_dir, true, AssetMode::MemoryFirst).unwrap();
        let spd = open(&sjea_path, &lex_dir, true, AssetMode::SpeedFirst).unwrap();
        assert!(mem.resident_heap_bytes() <= 50 * 1024, "MemoryFirst heap {} B > 50 KiB", mem.resident_heap_bytes());
        assert_eq!(spd.resident_heap_bytes(), 0);
        println!("sjea-size: file={} B heap_before={} B mem_heads={} B spd_heads={} B", img.len(), heap.resident_heap_bytes(), mem.resident_heap_bytes(), spd.resident_heap_bytes());

        // Compare all E rows via sweep + point lookups
        let hw = words_vec(&heap);
        let mw = words_vec(&mem);
        let sw = words_vec(&spd);
        assert_eq!(hw.len(), 200_000);
        assert_eq!(mw, hw);
        assert_eq!(sw, hw);
        assert_eq!(no_predict_vec(&mem), no_predict_vec(&heap));
        assert_eq!(no_predict_vec(&spd), no_predict_vec(&heap));

        for (label, tbl) in [("mem", &mem), ("spd", &spd)] {
            for r in hh.d.iter() {
                let k = hh.s(r.0);
                assert_eq!(tbl.p_e_given(k).to_bits(), heap.p_e_given(k).to_bits(), "{label} d {k}");
            }
            for r in hh.e.iter() {
                let w = hh.s(r.span());
                assert_eq!(tbl.has(w), true, "{label} has {w}");
                assert!(tbl.count(w).is_some() && tbl.count(w) == heap.count(w), "{label} count {w}");
                assert_eq!(tbl.lp_word(w).to_bits(), heap.lp_word(w).to_bits(), "{label} e {w}");
            }
            // Prefixes against the sorted words: every start of a word, and that start with a digit behind it (most start no word).
            for (w, _) in hw.iter().step_by(97) {
                for p in (1..=w.len()).flat_map(|n| [w[..n].to_string(), format!("{}7", &w[..n])]) {
                    let want = hw.get(hw.partition_point(|x| x.0 < p)).is_some_and(|x| x.0.starts_with(&p));
                    assert!(tbl.has_prefix(&p) == want && heap.has_prefix(&p) == want, "{label} prefix {p}");
                }
            }
            for &(g, _) in hh.g3.iter() {
                let mf = match &tbl.inner { Inner::File(f) => f, _ => unreachable!() };
                let want = hh.g3.binary_search_by_key(&g, |x| x.0).unwrap();
                assert_eq!(mf.find_g3(g), hh.g3[want].1, "{label} g3 {g:?}");
            }
            for &(g, v) in hh.g2.iter() {
                let mf = match &tbl.inner { Inner::File(f) => f, _ => unreachable!() };
                assert_eq!(mf.find_g2(g), v, "{label} g2 {g:?}");
            }
            for miss in ["", "a", "zzzzz", "unseenword", "gta6", "notindict", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"] {
                assert_eq!(tbl.has(miss), heap.has(miss), "{label} miss has {miss}");
                assert_eq!(tbl.count(miss), heap.count(miss), "{label} miss count {miss}");
                assert_eq!(tbl.has_prefix(miss), heap.has_prefix(miss), "{label} miss prefix {miss}");
                assert_eq!(tbl.lp_word(miss).to_bits(), heap.lp_word(miss).to_bits(), "{label} miss lp_word {miss}");
                assert_eq!(tbl.p_e_given(miss).to_bits(), heap.p_e_given(miss).to_bits(), "{label} miss d {miss}");
            }
        }

        // Source verification errors: stale size and bad hash
        let wrong_dir = temp_dir("sjea-wrong-src");
        std::fs::write(wrong_dir.join("english.tsv"), "T\t1\nN\t1\n").unwrap();
        assert_eq!(open(&sjea_path, &wrong_dir, false, AssetMode::MemoryFirst).err(), Some(SjeaError::Stale));
        let same_len = vec![b' '; std::fs::metadata(lex_dir.join("english.tsv")).unwrap().len() as usize];
        std::fs::write(wrong_dir.join("english.tsv"), &same_len).unwrap();
        assert_eq!(open(&sjea_path, &wrong_dir, true, AssetMode::MemoryFirst).err(), Some(SjeaError::SourceHash));
        // Missing english.tsv is Stale
        std::fs::remove_file(wrong_dir.join("english.tsv")).unwrap();
        assert_eq!(open(&sjea_path, &wrong_dir, false, AssetMode::MemoryFirst).err(), Some(SjeaError::Stale));

        drop((mem, spd));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&wrong_dir);
    }

    #[test]
    fn sjea_mode_isolation_speed_first_zero_block_cache() {
        // Purge global cache in a dedicated child process when not already isolated.
        if std::env::var_os("SHANJIE_SJEA_ISO_CHILD").is_none() {
            let exe = std::env::current_exe().unwrap();
            let status = std::process::Command::new(exe)
                .args(["--exact", "english_auto::tests::sjea_mode_isolation_speed_first_zero_block_cache", "--nocapture"])
                .env("SHANJIE_SJEA_ISO_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success(), "isolated mode test child failed");
            return;
        }
        let dir = temp_dir("sjea-iso");
        let text = concat!(
            "T\t1000\nN\t40\nA\t10\n",
            "D\t用\t5\t20\nD\t的\t1\t9\n",
            "E\tok\t30\nE\tspeech\t10\nE\tchat\t7\tnopredict\n",
            "G\t^^s\t2\nG\t^sp\t1\nG\tspe\t1\nG\tee$\t1\n",
            "L\t5\t3\nL\t6\t1\n",
        );
        std::fs::write(dir.join("english.tsv"), text).unwrap();
        let img = build_image(&dir).unwrap();
        let sjea_path = dir.join(FILE);
        std::fs::write(&sjea_path, &img).unwrap();

        crate::block_cache::purge_all();
        let (h0, m0) = crate::block_cache::stats();
        let r0 = crate::block_cache::resident_bytes();
        let spd = open(&sjea_path, &dir, true, AssetMode::SpeedFirst).unwrap();
        assert_eq!(spd.is_whole_mapped(), Some(true));
        let _ = spd.has("speech");
        let _ = spd.lp_e("用", "unseen");
        let _ = words_vec(&spd);
        let _ = no_predict_vec(&spd);
        let (h1, m1) = crate::block_cache::stats();
        let r1 = crate::block_cache::resident_bytes();
        assert_eq!((h1 - h0, m1 - m0, r1 - r0), (0, 0, 0), "SpeedFirst must not touch BlockCache");
        let mem = open(&sjea_path, &dir, true, AssetMode::MemoryFirst).unwrap();
        assert_eq!(mem.is_whole_mapped(), Some(false));
        assert!(mem.resident_heap_bytes() <= 50 * 1024);
        drop((mem, spd));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
