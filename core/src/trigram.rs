//! trigram.sjt3 / trigram-chat.sjt3 (`SJT30001` and `SJT30002`, docs/spec/models.md §3.4, docs/spec/decoder.md §3.4):
//! the per-profile trigram tables read beside bigram.sjlm.
//!
//! Supported little-endian formats (written by `tools/build_trigram.py`, read by `reference/proto/trigram.py` and here):
//! - `SJT30001` (v1):
//!   magic `SJT30001` | V u32 | D f64 | SHA-256 of the bigram model 32 | C u32 | E u32
//!   | key u64[C] (u * V + v, ascending) | total u64[C] | off u32[C+1] | next u32[E] | count u32[E]
//! - `SJT30002` (v2, TRIGRAM-SLIM-2A):
//!   88-byte header: magic `SJT30002` | V u32 (1..=2^24) | D f64 (0.75) | SHA-256 32 | C u32 | E u32
//!   | flags u32 (bit 0 = dense_u, bits 1..31 = 0) | U u32 | n_ov_tot u32 | n_ov_deg u32 | n_ov_cnt u32
//!   | n_hi_back u32 | reserved u32 (0)
//!   followed by packed sections: u index (sparse u_id[U]+u_off[U+1] or dense u_off[V+1]), v_u24[C],
//!   tot_low[C] + tot_ov_idx[n_ov_tot] + tot_ov_val:u64[n_ov_tot], blk_starts[C/64+1] + deg_low[C] + deg_ov,
//!   next_u24[E] + cnt_low[E] + cnt_ov, hi_idx[n_hi_back] + hi_back:f64[n_hi_back] (deg >= 16).
//!
//! Both formats are kept on disk (nothing is copied into heap arrays) and validated through a temporary read-only mapping (`TempMapped`),
//! then unmapped and read on demand through `BlockFile` + the shared 4 KiB `BlockCache` (docs/spec/decoder.md §3.5), or, speed first
//! (docs/spec/c-abi.md §5.6), validated on a whole-file mapping that is then kept as `BlockFile`'s mapped backing; in tests, a `Vec<u8>`. `parse_staged` checks all invariants the lookups rely on before unmapping; runtime reads fail closed if the file
//! is externally truncated. R2: errors carry no content.

use crate::block_cache::{
    BlockFile, FenceU24, FenceU24Builder, FenceU32, FenceU32Builder, FenceU32Low24, FenceU64, FenceU64Builder,
};
use crate::lm::LmError;
pub(crate) use crate::mmap::{MapError, TempMapped};
use std::cmp::Ordering;
use std::fs::File;
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Where a table's bytes live during load-time validation: a temporary read-only file mapping (`TempMapped`)
/// paired with the same open `File` handle, a whole-file mapping kept afterwards (speed first), or memory (`Vec<u8>`).
///
/// Field order (`SEC-BC-01`): `map` is declared strictly before `file` so error-path drop unmaps before closing `file`.
pub(crate) enum StagedBytes {
    Staged { map: TempMapped, file: Arc<File>, len: usize },
    /// Speed first (SPEEDFIRST-FULLMAP §1.1): the whole file mapped read-only; validated on this mapping, then sealed and kept.
    Whole(crate::mmap::StagedMapped),
    Mem(Vec<u8>),
}

impl StagedBytes {
    /// Opens `path` once via `open_regular_file` and maps it temporarily for load-time validation.
    ///
    /// # Safety
    /// The file must not be truncated or rewritten in place while `StagedBytes` is alive.
    pub(crate) unsafe fn open_staged(path: &Path, max: Option<u64>) -> Result<StagedBytes, MapError> {
        let (file, len) = crate::mmap::open_regular_file(path, max)?;
        // SAFETY: caller's read-only contract passed on; `map` is dropped strictly before `file`.
        let map = unsafe { TempMapped::from_open_file(&file, len)? };
        Ok(StagedBytes::Staged { map, file: Arc::new(file), len })
    }

    /// `open_staged`, or with `AssetMode::SpeedFirst` a whole-file mapping kept for the handle's life (docs/spec/c-abi.md §5.6).
    ///
    /// # Safety
    /// As `open_staged`; in speed first for as long as the handle lives: a page past a new end is a SIGBUS (docs/spec/models.md §2.2).
    pub(crate) unsafe fn open_staged_mode(path: &Path, max: Option<u64>, mode: crate::engine::AssetMode) -> Result<StagedBytes, MapError> {
        if mode == crate::engine::AssetMode::SpeedFirst {
            // SAFETY: caller's read-only contract passed on, extended to the handle's life.
            return Ok(StagedBytes::Whole(unsafe { crate::mmap::StagedMapped::open_bounded(path, max)? }));
        }
        // SAFETY: caller's read-only contract passed on.
        unsafe { StagedBytes::open_staged(path, max) }
    }

    /// Drops the temporary mapping completely and hands the same open `File` handle to `BlockFile`.
    pub(crate) fn into_cached(self) -> MappedBytes {
        match self {
            StagedBytes::Staged { map, file, len } => {
                drop(map);
                MappedBytes::Cached(BlockFile::from_open_file(file, len))
            }
            StagedBytes::Whole(m) => MappedBytes::Cached(BlockFile::from_mapped(m.seal())),
            StagedBytes::Mem(v) => MappedBytes::Mem(v),
        }
    }
}

impl Deref for StagedBytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            StagedBytes::Staged { map, .. } => map,
            StagedBytes::Whole(m) => m,
            StagedBytes::Mem(v) => v,
        }
    }
}

/// Where a table's bytes live after validation: `BlockFile` (backed by the shared 4 KiB `BlockCache`, or speed first by a kept mapping),
/// or memory (tests, `Lm::parse`, `Lm::add_kn`, `Lm::add_tri_for`, 0-byte empty).
pub(crate) enum MappedBytes {
    Cached(BlockFile),
    Mem(Vec<u8>),
}

impl MappedBytes {
    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        matches!(self, MappedBytes::Cached(_))
    }

    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        self.is_block_cached()
    }

    /// `Some(true)`: a `BlockFile` over a whole-file mapping (speed first); `Some(false)`: a `BlockFile` read through `BlockCache`; `None`: memory.
    #[cfg(test)]
    pub(crate) fn whole_mapped(&self) -> Option<bool> {
        self.block_file().map(BlockFile::is_mapped)
    }

    #[inline]
    pub(crate) fn block_file(&self) -> Option<&BlockFile> {
        match self {
            MappedBytes::Cached(bf) => Some(bf),
            MappedBytes::Mem(_) => None,
        }
    }

    #[inline]
    pub(crate) fn mem_slice(&self) -> Option<&[u8]> {
        match self {
            MappedBytes::Cached(_) => None,
            MappedBytes::Mem(v) => Some(v),
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        match self {
            MappedBytes::Cached(bf) => bf.len(),
            MappedBytes::Mem(v) => v.len(),
        }
    }

    #[inline]
    pub(crate) fn read_u8(&self, off: usize) -> u8 {
        match self {
            MappedBytes::Cached(bf) => bf.read_u8(off),
            MappedBytes::Mem(v) => v[off],
        }
    }

    #[inline]
    pub(crate) fn read_u16_le(&self, off: usize) -> u16 {
        match self {
            MappedBytes::Cached(bf) => bf.read_u16_le(off),
            MappedBytes::Mem(v) => u16::from_le_bytes(v[off..off + 2].try_into().unwrap()),
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn read_u24_le(&self, off: usize) -> u32 {
        match self {
            MappedBytes::Cached(bf) => bf.read_u24_le(off),
            MappedBytes::Mem(v) => u32::from_le_bytes([v[off], v[off + 1], v[off + 2], 0]),
        }
    }

    #[inline]
    pub(crate) fn read_u32_le(&self, off: usize) -> u32 {
        match self {
            MappedBytes::Cached(bf) => bf.read_u32_le(off),
            MappedBytes::Mem(v) => u32::from_le_bytes(v[off..off + 4].try_into().unwrap()),
        }
    }

    #[inline]
    pub(crate) fn read_u64_le(&self, off: usize) -> u64 {
        match self {
            MappedBytes::Cached(bf) => bf.read_u64_le(off),
            MappedBytes::Mem(v) => u64::from_le_bytes(v[off..off + 8].try_into().unwrap()),
        }
    }

    #[inline]
    pub(crate) fn read_f64_le(&self, off: usize) -> f64 {
        match self {
            MappedBytes::Cached(bf) => bf.read_f64_le(off),
            MappedBytes::Mem(v) => f64::from_le_bytes(v[off..off + 8].try_into().unwrap()),
        }
    }

    #[inline]
    pub(crate) fn read_exact_at(&self, off: usize, dst: &mut [u8]) {
        match self {
            MappedBytes::Cached(bf) => bf.read_exact_at(off, dst),
            MappedBytes::Mem(v) => dst.copy_from_slice(&v[off..off + dst.len()]),
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn read_chunk(&self, off: usize, dst: &mut [u8]) -> usize {
        match self {
            MappedBytes::Cached(bf) => bf.read_chunk(off, dst),
            MappedBytes::Mem(v) => {
                assert!(off <= v.len(), "read_chunk offset out of bounds");
                let take = (v.len() - off).min(dst.len());
                dst[..take].copy_from_slice(&v[off..off + take]);
                take
            }
        }
    }

    #[inline]
    pub(crate) fn cmp_bytes_at(&self, off: usize, len: usize, target: &[u8]) -> Ordering {
        match self {
            MappedBytes::Cached(bf) => bf.cmp_bytes_at(off, len, target),
            MappedBytes::Mem(v) => v[off..off + len].cmp(target),
        }
    }

    #[inline]
    pub(crate) fn binary_search_u24_le(&self, base_off: usize, n: usize, target: u32) -> Result<usize, usize> {
        match self {
            MappedBytes::Cached(bf) => bf.binary_search_u24_le(base_off, n, target),
            MappedBytes::Mem(v) => {
                let bytes = n.checked_mul(3).expect("u24 search range overflow");
                let end = base_off.checked_add(bytes).expect("u24 search range overflow");
                assert!(end <= v.len(), "u24 search range out of bounds");
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let p = base_off + 3 * mid;
                    let val = u32::from_le_bytes([v[p], v[p + 1], v[p + 2], 0]);
                    match val.cmp(&target) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => return Ok(mid),
                    }
                }
                Err(lo)
            }
        }
    }

    #[inline]
    pub(crate) fn binary_search_u32_le(&self, base_off: usize, n: usize, target: u32) -> Result<usize, usize> {
        match self {
            MappedBytes::Cached(bf) => bf.binary_search_u32_le(base_off, n, target),
            MappedBytes::Mem(v) => {
                let bytes = n.checked_mul(4).expect("u32 search range overflow");
                let end = base_off.checked_add(bytes).expect("u32 search range overflow");
                assert!(end <= v.len(), "u32 search range out of bounds");
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let p = base_off + 4 * mid;
                    let val = u32::from_le_bytes([v[p], v[p + 1], v[p + 2], v[p + 3]]);
                    match val.cmp(&target) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => return Ok(mid),
                    }
                }
                Err(lo)
            }
        }
    }

    #[inline]
    pub(crate) fn binary_search_u32_low24_le(&self, base_off: usize, n: usize, target: u32) -> Result<(usize, u8), usize> {
        match self {
            MappedBytes::Cached(bf) => bf.binary_search_u32_low24_le(base_off, n, target),
            MappedBytes::Mem(v) => {
                let bytes = n.checked_mul(4).unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                let end = base_off.checked_add(bytes).unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                if end > v.len() {
                    panic!("{}", crate::block_cache::IO_PANIC_MSG);
                }
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let p = base_off + 4 * mid;
                    let val = u32::from_le_bytes([v[p], v[p + 1], v[p + 2], 0]);
                    match val.cmp(&target) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => return Ok((mid, v[p + 3])),
                    }
                }
                Err(lo)
            }
        }
    }

    #[inline]
    pub(crate) fn binary_search_u64_le(&self, base_off: usize, n: usize, target: u64) -> Result<usize, usize> {
        match self {
            MappedBytes::Cached(bf) => bf.binary_search_u64_le(base_off, n, target),
            MappedBytes::Mem(v) => {
                let bytes = n.checked_mul(8).expect("u64 search range overflow");
                let end = base_off.checked_add(bytes).expect("u64 search range overflow");
                assert!(end <= v.len(), "u64 search range out of bounds");
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let p = base_off + 8 * mid;
                    let val = u64::from_le_bytes([v[p], v[p + 1], v[p + 2], v[p + 3], v[p + 4], v[p + 5], v[p + 6], v[p + 7]]);
                    match val.cmp(&target) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => return Ok(mid),
                    }
                }
                Err(lo)
            }
        }
    }

    #[inline]
    pub(crate) fn binary_search_u24_subrange_fenced(
        &self,
        base_off: usize,
        sub_lo: usize,
        sub_hi: usize,
        target: u32,
        fence: Option<&FenceU24>,
    ) -> Result<usize, usize> {
        if let (MappedBytes::Cached(bf), Some(f)) = (self, fence) {
            return f.search_subrange(bf, sub_lo, sub_hi, target);
        }
        self.binary_search_u24_le(base_off + 3 * sub_lo, sub_hi - sub_lo, target)
    }

    #[inline]
    pub(crate) fn binary_search_u32_fenced(
        &self,
        base_off: usize,
        n: usize,
        target: u32,
        fence: Option<&FenceU32>,
    ) -> Result<usize, usize> {
        if let (MappedBytes::Cached(bf), Some(f)) = (self, fence) {
            return f.search(bf, target);
        }
        self.binary_search_u32_le(base_off, n, target)
    }

    #[inline]
    pub(crate) fn binary_search_u32_subrange_fenced(
        &self,
        base_off: usize,
        sub_lo: usize,
        sub_hi: usize,
        target: u32,
        fence: Option<&FenceU32>,
    ) -> Result<usize, usize> {
        if let (MappedBytes::Cached(bf), Some(f)) = (self, fence) {
            return f.search_subrange(bf, sub_lo, sub_hi, target);
        }
        self.binary_search_u32_le(base_off + 4 * sub_lo, sub_hi - sub_lo, target)
    }

    #[inline]
    pub(crate) fn binary_search_u32_low24_subrange_fenced(
        &self,
        base_off: usize,
        sub_lo: usize,
        sub_hi: usize,
        target: u32,
        fence: Option<&FenceU32Low24>,
    ) -> Result<(usize, u8), usize> {
        if let (MappedBytes::Cached(bf), Some(f)) = (self, fence) {
            return f.search_subrange(bf, sub_lo, sub_hi, target);
        }
        self.binary_search_u32_low24_le(base_off + 4 * sub_lo, sub_hi - sub_lo, target)
    }

    #[inline]
    pub(crate) fn binary_search_u64_fenced(
        &self,
        base_off: usize,
        n: usize,
        target: u64,
        fence: Option<&FenceU64>,
    ) -> Result<usize, usize> {
        if let (MappedBytes::Cached(bf), Some(f)) = (self, fence) {
            return f.search(bf, target);
        }
        self.binary_search_u64_le(base_off, n, target)
    }

    pub(crate) fn stream_sha256_hex(&self) -> String {
        match self {
            MappedBytes::Cached(bf) => bf.stream_sha256_hex().expect("read-only model file I/O failed"),
            MappedBytes::Mem(v) => crate::eval::sha256_hex(v),
        }
    }
}

const MAGIC_V1: &[u8; 8] = b"SJT30001";
const MAGIC_V2: &[u8; 8] = b"SJT30002";
const HEAD_V1: usize = 60;
const HEAD_V2: usize = 88;
const BLOCK_SIZE: usize = 64;
const HIGH_DEG_THR: u32 = 16;
const MAX_V_V2: usize = 1 << 24;
/// The discount (the format's constant): a table with any other D is refused, so the back-off sums stay exact.
const D: f64 = 0.75;
/// The floor (docs/spec/decoder.md §3.4 slice A2):
/// a stored context never gives a word less than this share of its P2, which caps the penalty for a word the context did not keep.
/// reference/proto/trigram.py has the same value (`TRI_FLOOR`); it is not in the table file.
const TRI_FLOOR: f64 = 0.5;

enum TriLayout {
    V1 {
        /// Section offsets into `raw`: key, total, off, next, count.
        at: [usize; 5],
        key_fence: Option<FenceU64>,
        nxt_fence: Option<FenceU32>,
    },
    V2 {
        dense_u: bool,
        u_len: usize,
        u_id: usize,
        u_off: usize,
        v_u24: usize,
        tot_low: usize,
        tot_ov_idx: usize,
        tot_ov_val: usize,
        n_ov_tot: usize,
        blk_starts: usize,
        deg_low: usize,
        deg_ov_idx: usize,
        deg_ov_val: usize,
        n_ov_deg: usize,
        nxt_u24: usize,
        cnt_low: usize,
        cnt_ov_idx: usize,
        cnt_ov_val: usize,
        n_ov_cnt: usize,
        hi_idx: usize,
        hi_back: usize,
        n_hi_back: usize,
        u_id_fence: Option<FenceU32>,
        v_u24_fence: Option<FenceU24>,
        nxt_u24_fence: Option<FenceU24>,
        tot_ov_fence: Option<FenceU32>,
        deg_ov_fence: Option<FenceU32>,
        cnt_ov_fence: Option<FenceU32>,
        hi_idx_fence: Option<FenceU32>,
    },
}

pub(crate) struct Tri {
    v: u64,
    d: f64,
    c: usize,
    raw: MappedBytes,
    layout: TriLayout,
    /// `+tri:<sha8 of the file>` (the summary-line tag), hashed on first use.
    tag: OnceLock<String>,
}

/// A stored context (u, v) with what the score needs from it: entry slice `[lo, hi)`, pre-prune total, and back-off weight.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) struct TriCtx {
    lo: usize,
    hi: usize,
    tot: f64,
    back: f64,
}

/// The contexts one decode (or one `total_score` pass) has looked up: (u, v) -> what `Tri::context` found. Not kept between calls.
#[derive(Default)]
pub(crate) struct TriMemo(pub(crate) std::collections::HashMap<(u32, u32), Option<TriCtx>>);

#[inline]
fn read_u24_at(r: &[u8], p: usize) -> u32 {
    u32::from_le_bytes([r[p], r[p + 1], r[p + 2], 0])
}

#[inline]
fn read_u32_at(r: &[u8], p: usize) -> u32 {
    u32::from_le_bytes([r[p], r[p + 1], r[p + 2], r[p + 3]])
}

#[inline]
fn read_u64_at(r: &[u8], p: usize) -> u64 {
    u64::from_le_bytes([r[p], r[p + 1], r[p + 2], r[p + 3], r[p + 4], r[p + 5], r[p + 6], r[p + 7]])
}

#[inline]
fn read_f64_at(r: &[u8], p: usize) -> f64 {
    f64::from_le_bytes([r[p], r[p + 1], r[p + 2], r[p + 3], r[p + 4], r[p + 5], r[p + 6], r[p + 7]])
}

impl Tri {
    /// `raw` is the whole file; `v` and `model_sha` (hex) are the bigram model it must be bound to.
    /// Validates every invariant on `&raw` before calling `raw.into_cached()` so the temporary mapping is dropped immediately.
    pub(crate) fn parse_staged(raw: StagedBytes, v: usize, model_sha: &str) -> Result<Tri, LmError> {
        let build_fences = matches!(raw, StagedBytes::Staged { .. });
        let (v_u64, d, c, layout) = Self::parse_layout(&raw, v, model_sha, build_fences)?;
        Ok(Tri { v: v_u64, d, c, raw: raw.into_cached(), layout, tag: OnceLock::new() })
    }

    #[cfg(test)]
    pub(crate) fn fence_heap_bytes(&self) -> usize {
        let f = |x: &Option<FenceU32>| x.as_ref().map_or(0, FenceU32::heap_bytes);
        let f24 = |x: &Option<FenceU24>| x.as_ref().map_or(0, FenceU24::heap_bytes);
        match &self.layout {
            TriLayout::V1 { key_fence, nxt_fence, .. } => {
                key_fence.as_ref().map_or(0, FenceU64::heap_bytes) + f(nxt_fence)
            }
            TriLayout::V2 { u_id_fence, v_u24_fence, nxt_u24_fence, tot_ov_fence, deg_ov_fence, cnt_ov_fence, hi_idx_fence, .. } => {
                f(u_id_fence) + f24(v_u24_fence) + f24(nxt_u24_fence) + f(tot_ov_fence) + f(deg_ov_fence) + f(cnt_ov_fence) + f(hi_idx_fence)
            }
        }
    }

    fn parse_layout(r: &[u8], v: usize, model_sha: &str, build_fences: bool) -> Result<(u64, f64, usize, TriLayout), LmError> {
        let bad = LmError::TriTable;
        if r.len() < 8 {
            return Err(bad);
        }
        match &r[..8] {
            b if b == MAGIC_V1 => Self::parse_v1_layout(r, v, model_sha, build_fences),
            b if b == MAGIC_V2 => Self::parse_v2_layout(r, v, model_sha, build_fences),
            _ => Err(bad),
        }
    }

    fn parse_v1_layout(r: &[u8], v: usize, model_sha: &str, build_fences: bool) -> Result<(u64, f64, usize, TriLayout), LmError> {
        let bad = LmError::TriTable;
        let u32_at = |p: usize| r.get(p..p + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if r.len() < HEAD_V1 + 4 {
            return Err(bad);
        }
        let (vv, d) = (u32_at(8).ok_or(bad)? as usize, f64::from_le_bytes(r[12..20].try_into().map_err(|_| bad)?));
        let sha: String = r[20..52].iter().map(|b| format!("{b:02x}")).collect();
        let (c, e) = (u32_at(52).ok_or(bad)? as usize, u32_at(56).ok_or(bad)? as usize);
        if vv != v || sha != model_sha || d.to_bits() != D.to_bits() {
            return Err(bad);
        }
        let want = c.checked_mul(20).and_then(|x| x.checked_add(e.checked_mul(8)?)).and_then(|x| x.checked_add(HEAD_V1 + 4)).ok_or(bad)?;
        if r.len() != want {
            return Err(bad);
        }
        let key = HEAD_V1;
        let tot = key + 8 * c;
        let off = tot + 8 * c;
        let nxt = off + 4 * (c + 1);
        let cnt = nxt + 4 * e;
        let vv = (v as u64).checked_mul(v as u64).ok_or(bad)?;
        let v1_key = |i: usize| read_u64_at(r, key + 8 * i);
        let v1_total = |i: usize| read_u64_at(r, tot + 8 * i);
        let v1_off = |i: usize| read_u32_at(r, off + 4 * i);
        let v1_next = |j: usize| read_u32_at(r, nxt + 4 * j);
        let v1_count = |j: usize| read_u32_at(r, cnt + 4 * j);
        if v1_off(0) != 0 || v1_off(c) as usize != e {
            return Err(bad);
        }
        let mut key_fb = build_fences.then(|| FenceU64Builder::new(key));
        let mut nxt_fb = build_fences.then(|| FenceU32Builder::new(nxt, 4));
        for i in 0..c {
            let (lo, hi) = (v1_off(i) as usize, v1_off(i + 1) as usize);
            let ki = v1_key(i);
            if (i > 0 && v1_key(i - 1) >= ki) || ki >= vv || v1_total(i) == 0 || lo > hi || hi > e {
                return Err(bad);
            }
            if let Some(fb) = &mut key_fb {
                fb.push(i, ki);
            }
            let mut sum = 0u64;
            for j in lo..hi {
                let w = v1_next(j);
                if w as usize >= v || (j > lo && v1_next(j - 1) >= w) {
                    return Err(bad);
                }
                if let Some(fb) = &mut nxt_fb {
                    fb.push(j, w);
                }
                sum = sum.checked_add(v1_count(j) as u64).ok_or(bad)?;
            }
            // The total is taken before pruning, so the kept counts cannot exceed it (a correct file always passes);
            // a larger sum would make the back-off weight negative.
            if sum > v1_total(i) {
                return Err(bad);
            }
        }
        let key_fence = key_fb.and_then(|fb| fb.finish(c));
        let nxt_fence = nxt_fb.and_then(|fb| fb.finish(e));
        Ok((v as u64, d, c, TriLayout::V1 { at: [key, tot, off, nxt, cnt], key_fence, nxt_fence }))
    }

    fn parse_v2_layout(r: &[u8], v: usize, model_sha: &str, build_fences: bool) -> Result<(u64, f64, usize, TriLayout), LmError> {
        let bad = LmError::TriTable;
        if r.len() < HEAD_V2 {
            return Err(bad);
        }
        let vv = read_u32_at(r, 8) as usize;
        let d = read_f64_at(r, 12);
        let sha: String = r[20..52].iter().map(|b| format!("{b:02x}")).collect();
        let c = read_u32_at(r, 52) as usize;
        let e = read_u32_at(r, 56) as usize;
        let flags = read_u32_at(r, 60);
        let u_len = read_u32_at(r, 64) as usize;
        let n_ov_tot = read_u32_at(r, 68) as usize;
        let n_ov_deg = read_u32_at(r, 72) as usize;
        let n_ov_cnt = read_u32_at(r, 76) as usize;
        let n_hi_back = read_u32_at(r, 80) as usize;
        let reserved = read_u32_at(r, 84);

        if vv != v || v == 0 || v > MAX_V_V2 || sha != model_sha || d.to_bits() != D.to_bits() {
            return Err(bad);
        }
        let v_u64 = v as u64;
        if (c as u64) > v_u64 * v_u64 {
            return Err(bad);
        }
        if (flags & !1) != 0 || reserved != 0 {
            return Err(bad);
        }
        let dense_u = (flags & 1) != 0;
        if dense_u {
            if u_len != v {
                return Err(bad);
            }
        } else if u_len > v || u_len > c || (c == 0) != (u_len == 0) {
            return Err(bad);
        }
        if n_ov_tot > c || n_ov_deg > c || n_ov_cnt > e || n_hi_back > c {
            return Err(bad);
        }

        // Exact section offset computation with overflow checks.
        let b_blocks = c / BLOCK_SIZE + 1;
        let add = |acc: usize, n: usize, elem: usize| n.checked_mul(elem).and_then(|bytes| acc.checked_add(bytes));
        let mut p = HEAD_V2;
        let u_id = p;
        if !dense_u {
            p = add(p, u_len, 4).ok_or(bad)?;
        }
        let u_off = p;
        let u_off_len = u_len.checked_add(1).ok_or(bad)?;
        p = add(p, u_off_len, 4).ok_or(bad)?;
        let v_u24 = p;
        p = add(p, c, 3).ok_or(bad)?;
        let tot_low = p;
        p = p.checked_add(c).ok_or(bad)?;
        let tot_ov_idx = p;
        p = add(p, n_ov_tot, 4).ok_or(bad)?;
        let tot_ov_val = p;
        p = add(p, n_ov_tot, 8).ok_or(bad)?;
        let blk_starts = p;
        p = add(p, b_blocks, 4).ok_or(bad)?;
        let deg_low = p;
        p = p.checked_add(c).ok_or(bad)?;
        let deg_ov_idx = p;
        p = add(p, n_ov_deg, 4).ok_or(bad)?;
        let deg_ov_val = p;
        p = add(p, n_ov_deg, 4).ok_or(bad)?;
        let nxt_u24 = p;
        p = add(p, e, 3).ok_or(bad)?;
        let cnt_low = p;
        p = p.checked_add(e).ok_or(bad)?;
        let cnt_ov_idx = p;
        p = add(p, n_ov_cnt, 4).ok_or(bad)?;
        let cnt_ov_val = p;
        p = add(p, n_ov_cnt, 4).ok_or(bad)?;
        let hi_idx = p;
        p = add(p, n_hi_back, 4).ok_or(bad)?;
        let hi_back = p;
        p = add(p, n_hi_back, 8).ok_or(bad)?;
        if r.len() != p {
            return Err(bad);
        }

        // Validate u index (u_id, u_off) and v_u24 strictly ascending < V within each u range.
        if read_u32_at(r, u_off) != 0 || read_u32_at(r, u_off + 4 * u_len) as usize != c {
            return Err(bad);
        }
        let mut u_id_fb = (build_fences && !dense_u).then(|| FenceU32Builder::new(u_id, 4));
        let mut v_u24_fb = build_fences.then(|| FenceU24Builder::new(v_u24));
        let mut prev_u_id = 0u32;
        for row in 0..u_len {
            if !dense_u {
                let uid = read_u32_at(r, u_id + 4 * row);
                if uid as usize >= v || (row > 0 && prev_u_id >= uid) {
                    return Err(bad);
                }
                if let Some(fb) = &mut u_id_fb {
                    fb.push(row, uid);
                }
                prev_u_id = uid;
            }
            let c_lo = read_u32_at(r, u_off + 4 * row) as usize;
            let c_hi = read_u32_at(r, u_off + 4 * (row + 1)) as usize;
            if dense_u {
                if c_lo > c_hi || c_hi > c {
                    return Err(bad);
                }
            } else if c_lo >= c_hi || c_hi > c {
                return Err(bad);
            }
            let mut prev_v = 0u32;
            for i in c_lo..c_hi {
                let vi = read_u24_at(r, v_u24 + 3 * i);
                if vi as usize >= v || (i > c_lo && prev_v >= vi) {
                    return Err(bad);
                }
                if let Some(fb) = &mut v_u24_fb {
                    fb.push(i, vi);
                }
                prev_v = vi;
            }
        }

        // Single-pass O(C + E) cursor validation over contexts, entries, overflows, blk_starts, and bit-exact hi_back.
        let mut tot_ov_fb = build_fences.then(|| FenceU32Builder::new(tot_ov_idx, 4));
        let mut deg_ov_fb = build_fences.then(|| FenceU32Builder::new(deg_ov_idx, 4));
        let mut nxt_u24_fb = build_fences.then(|| FenceU24Builder::new(nxt_u24));
        let mut cnt_ov_fb = build_fences.then(|| FenceU32Builder::new(cnt_ov_idx, 4));
        let mut hi_idx_fb = build_fences.then(|| FenceU32Builder::new(hi_idx, 4));
        let mut p_tot = 0usize;
        let mut p_deg = 0usize;
        let mut p_cnt = 0usize;
        let mut p_hi = 0usize;
        let mut cur_e = 0usize;
        for i in 0..c {
            let tl = r[tot_low + i];
            if tl == 0 {
                return Err(bad);
            }
            let tot = if tl == 255 {
                if p_tot >= n_ov_tot || read_u32_at(r, tot_ov_idx + 4 * p_tot) as usize != i {
                    return Err(bad);
                }
                let val = read_u64_at(r, tot_ov_val + 8 * p_tot);
                if val < 255 {
                    return Err(bad);
                }
                if let Some(fb) = &mut tot_ov_fb {
                    fb.push(p_tot, i as u32);
                }
                p_tot += 1;
                val
            } else {
                tl as u64
            };

            let dl = r[deg_low + i];
            let deg = if dl == 255 {
                if p_deg >= n_ov_deg || read_u32_at(r, deg_ov_idx + 4 * p_deg) as usize != i {
                    return Err(bad);
                }
                let val = read_u32_at(r, deg_ov_val + 4 * p_deg);
                if val < 255 {
                    return Err(bad);
                }
                if let Some(fb) = &mut deg_ov_fb {
                    fb.push(p_deg, i as u32);
                }
                p_deg += 1;
                val
            } else {
                dl as u32
            };

            if i % BLOCK_SIZE == 0 && read_u32_at(r, blk_starts + 4 * (i / BLOCK_SIZE)) as usize != cur_e {
                return Err(bad);
            }
            let next_e = cur_e.checked_add(deg as usize).ok_or(bad)?;
            if next_e > e {
                return Err(bad);
            }

            let mut sum = 0u64;
            let mut kept = 0.0f64;
            let mut prev_w = 0u32;
            for j in cur_e..next_e {
                let w = read_u24_at(r, nxt_u24 + 3 * j);
                if w as usize >= v || (j > cur_e && prev_w >= w) {
                    return Err(bad);
                }
                if let Some(fb) = &mut nxt_u24_fb {
                    fb.push(j, w);
                }
                prev_w = w;
                let cl = r[cnt_low + j];
                let cnt = if cl == 255 {
                    if p_cnt >= n_ov_cnt || read_u32_at(r, cnt_ov_idx + 4 * p_cnt) as usize != j {
                        return Err(bad);
                    }
                    let val = read_u32_at(r, cnt_ov_val + 4 * p_cnt);
                    if val < 255 {
                        return Err(bad);
                    }
                    if let Some(fb) = &mut cnt_ov_fb {
                        fb.push(p_cnt, j as u32);
                    }
                    p_cnt += 1;
                    val
                } else {
                    cl as u32
                };
                sum = sum.checked_add(cnt as u64).ok_or(bad)?;
                kept += cnt as f64 - d;
            }
            if sum > tot {
                return Err(bad);
            }
            if deg >= HIGH_DEG_THR {
                if p_hi >= n_hi_back || read_u32_at(r, hi_idx + 4 * p_hi) as usize != i {
                    return Err(bad);
                }
                let want_back = 1.0 - kept / (tot as f64);
                let got_back = read_f64_at(r, hi_back + 8 * p_hi);
                if got_back.to_bits() != want_back.to_bits() {
                    return Err(bad);
                }
                if let Some(fb) = &mut hi_idx_fb {
                    fb.push(p_hi, i as u32);
                }
                p_hi += 1;
            }
            cur_e = next_e;
        }
        if c % BLOCK_SIZE == 0 && read_u32_at(r, blk_starts + 4 * (c / BLOCK_SIZE)) as usize != cur_e {
            return Err(bad);
        }
        if cur_e != e || p_tot != n_ov_tot || p_deg != n_ov_deg || p_cnt != n_ov_cnt || p_hi != n_hi_back {
            return Err(bad);
        }

        let u_id_fence = u_id_fb.and_then(|fb| fb.finish(u_len));
        let v_u24_fence = v_u24_fb.and_then(|fb| fb.finish(c));
        let nxt_u24_fence = nxt_u24_fb.and_then(|fb| fb.finish(e));
        let tot_ov_fence = tot_ov_fb.and_then(|fb| fb.finish(n_ov_tot));
        let deg_ov_fence = deg_ov_fb.and_then(|fb| fb.finish(n_ov_deg));
        let cnt_ov_fence = cnt_ov_fb.and_then(|fb| fb.finish(n_ov_cnt));
        let hi_idx_fence = hi_idx_fb.and_then(|fb| fb.finish(n_hi_back));

        let layout = TriLayout::V2 {
            dense_u,
            u_len,
            u_id,
            u_off,
            v_u24,
            tot_low,
            tot_ov_idx,
            tot_ov_val,
            n_ov_tot,
            blk_starts,
            deg_low,
            deg_ov_idx,
            deg_ov_val,
            n_ov_deg,
            nxt_u24,
            cnt_low,
            cnt_ov_idx,
            cnt_ov_val,
            n_ov_cnt,
            hi_idx,
            hi_back,
            n_hi_back,
            u_id_fence,
            v_u24_fence,
            nxt_u24_fence,
            tot_ov_fence,
            deg_ov_fence,
            cnt_ov_fence,
            hi_idx_fence,
        };
        Ok((v_u64, d, c, layout))
    }

    #[inline]
    fn v1_at(&self) -> &[usize; 5] {
        match &self.layout {
            TriLayout::V1 { at, .. } => at,
            TriLayout::V2 { .. } => unreachable!("v1_at called on SJT30002"),
        }
    }
    #[inline]
    fn v1_total(&self, i: usize) -> u64 {
        self.raw.read_u64_le(self.v1_at()[1] + 8 * i)
    }
    #[inline]
    fn v1_off(&self, i: usize) -> u32 {
        self.raw.read_u32_le(self.v1_at()[2] + 4 * i)
    }
    #[inline]
    fn v1_count(&self, j: usize) -> u32 {
        self.raw.read_u32_le(self.v1_at()[4] + 4 * j)
    }

    /// Whether the bytes are file-backed (`BlockFile` + `BlockCache`).
    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        self.raw.is_block_cached()
    }

    /// Whether the bytes are file-backed (what `Lm::load_opts` must give; the tests look at it).
    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        self.raw.is_mapped()
    }

    #[cfg(test)]
    pub(crate) fn whole_mapped(&self) -> Option<bool> {
        self.raw.whole_mapped()
    }

    /// Format version (`1` for `SJT30001`, `2` for `SJT30002`).
    #[cfg(test)]
    pub(crate) fn format_version(&self) -> u8 {
        match &self.layout {
            TriLayout::V1 { .. } => 1,
            TriLayout::V2 { .. } => 2,
        }
    }

    /// The tag `+tri:<sha8 of the file>` (same text as reference/proto/lm_eval.py), computed by streaming the file without polluting `BlockCache`.
    pub(crate) fn tag(&self) -> &str {
        self.tag.get_or_init(|| {
            let sha = self.raw.stream_sha256_hex();
            format!("+tri:{}", &sha[..8])
        })
    }

    /// The context (u, v) if it is stored. Back-off weight as reference/proto/trigram.py `back`: 1 - sum over the kept entries (c - D) / total,
    /// summed in file order (counts are integers and D is 3/4, so the sum is exact whatever the order and equals numpy's).
    pub(crate) fn context(&self, u: u32, v: u32) -> Option<TriCtx> {
        if u as u64 >= self.v || v as u64 >= self.v {
            return None;
        }
        match &self.layout {
            TriLayout::V1 { at, key_fence, .. } => {
                let k = u as u64 * self.v + v as u64;
                let mid = self.raw.binary_search_u64_fenced(at[0], self.c, k, key_fence.as_ref()).ok()?;
                let e_lo = self.v1_off(mid) as usize;
                let e_hi = self.v1_off(mid + 1) as usize;
                let mut kept = 0.0f64;
                let mut cur = e_lo;
                let mut buf = [0u8; 256];
                while cur < e_hi {
                    let take = (e_hi - cur).min(64);
                    self.raw.read_exact_at(at[4] + 4 * cur, &mut buf[..4 * take]);
                    for chunk in buf[..4 * take].chunks_exact(4) {
                        let cnt = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        kept += cnt as f64 - self.d;
                    }
                    cur += take;
                }
                let tot = self.v1_total(mid) as f64;
                Some(TriCtx { lo: e_lo, hi: e_hi, tot, back: 1.0 - kept / tot })
            }
            TriLayout::V2 {
                dense_u,
                u_len,
                u_id,
                u_off,
                v_u24,
                tot_low,
                tot_ov_idx,
                tot_ov_val,
                n_ov_tot,
                blk_starts,
                deg_low,
                deg_ov_idx,
                deg_ov_val,
                n_ov_deg,
                cnt_low,
                cnt_ov_idx,
                cnt_ov_val,
                n_ov_cnt,
                hi_idx,
                hi_back,
                n_hi_back,
                u_id_fence,
                v_u24_fence,
                tot_ov_fence,
                deg_ov_fence,
                cnt_ov_fence,
                hi_idx_fence,
                ..
            } => {
                let row = if *dense_u {
                    u as usize
                } else {
                    self.raw.binary_search_u32_fenced(*u_id, *u_len, u, u_id_fence.as_ref()).ok()?
                };
                let c_lo = self.raw.read_u32_le(*u_off + 4 * row) as usize;
                let c_hi = self.raw.read_u32_le(*u_off + 4 * (row + 1)) as usize;
                let rel = self.raw.binary_search_u24_subrange_fenced(*v_u24, c_lo, c_hi, v, v_u24_fence.as_ref()).ok()?;
                let idx = c_lo + rel;

                let blk = idx / BLOCK_SIZE;
                let blk_base = blk * BLOCK_SIZE;
                let mut e_lo = self.raw.read_u32_le(*blk_starts + 4 * blk) as usize;
                let run_len = idx - blk_base + 1;
                let mut dls = [0u8; BLOCK_SIZE];
                self.raw.read_exact_at(*deg_low + blk_base, &mut dls[..run_len]);
                let read_deg = |ci: usize, dl: u8| -> usize {
                    if dl < 255 {
                        dl as usize
                    } else {
                        let pos = self.raw.binary_search_u32_fenced(*deg_ov_idx, *n_ov_deg, ci as u32, deg_ov_fence.as_ref()).unwrap();
                        self.raw.read_u32_le(*deg_ov_val + 4 * pos) as usize
                    }
                };
                for (offset, &dl) in dls[..run_len - 1].iter().enumerate() {
                    e_lo += read_deg(blk_base + offset, dl);
                }
                let deg = read_deg(idx, dls[run_len - 1]);
                let e_hi = e_lo + deg;

                let tl = self.raw.read_u8(*tot_low + idx);
                let tot = if tl < 255 {
                    tl as f64
                } else {
                    let pos = self.raw.binary_search_u32_fenced(*tot_ov_idx, *n_ov_tot, idx as u32, tot_ov_fence.as_ref()).unwrap();
                    self.raw.read_u64_le(*tot_ov_val + 8 * pos) as f64
                };

                let back = if deg >= HIGH_DEG_THR as usize {
                    let pos = self.raw.binary_search_u32_fenced(*hi_idx, *n_hi_back, idx as u32, hi_idx_fence.as_ref()).unwrap();
                    self.raw.read_f64_le(*hi_back + 8 * pos)
                } else {
                    let mut cls = [0u8; HIGH_DEG_THR as usize];
                    self.raw.read_exact_at(*cnt_low + e_lo, &mut cls[..deg]);
                    let mut kept = 0.0f64;
                    for (offset, &cl) in cls[..deg].iter().enumerate() {
                        let cnt = if cl < 255 {
                            cl as u32
                        } else {
                            let j = e_lo + offset;
                            let pos = self.raw.binary_search_u32_fenced(*cnt_ov_idx, *n_ov_cnt, j as u32, cnt_ov_fence.as_ref()).unwrap();
                            self.raw.read_u32_le(*cnt_ov_val + 4 * pos)
                        };
                        kept += cnt as f64 - self.d;
                    }
                    1.0 - kept / tot
                };
                Some(TriCtx { lo: e_lo, hi: e_hi, tot, back })
            }
        }
    }

    /// P3(w | u, v) given P2 = `p2` (reference/proto/trigram.py `prob`): an entry adds `(c - D) / total`, and every word gets `back * P2`; the result
    /// is never below `TRI_FLOOR * p2`.
    pub(crate) fn prob(&self, ctx: TriCtx, w: Option<u32>, p2: f64) -> f64 {
        let found = w.and_then(|w| match &self.layout {
            TriLayout::V1 { at, nxt_fence, .. } => self
                .raw
                .binary_search_u32_subrange_fenced(at[3], ctx.lo, ctx.hi, w, nxt_fence.as_ref())
                .ok()
                .map(|rel| self.v1_count(ctx.lo + rel)),
            TriLayout::V2 { nxt_u24, cnt_low, cnt_ov_idx, cnt_ov_val, n_ov_cnt, nxt_u24_fence, cnt_ov_fence, .. } => {
                let rel = self.raw.binary_search_u24_subrange_fenced(*nxt_u24, ctx.lo, ctx.hi, w, nxt_u24_fence.as_ref()).ok()?;
                let mid = ctx.lo + rel;
                let cl = self.raw.read_u8(*cnt_low + mid);
                let cnt = if cl < 255 {
                    cl as u32
                } else {
                    let pos = self.raw.binary_search_u32_fenced(*cnt_ov_idx, *n_ov_cnt, mid as u32, cnt_ov_fence.as_ref()).unwrap();
                    self.raw.read_u32_le(*cnt_ov_val + 4 * pos)
                };
                Some(cnt)
            }
        });
        let p3 = match found.filter(|&k| k != 0) {
            Some(k) => (k as f64 - self.d) / ctx.tot + ctx.back * p2,
            None => ctx.back * p2,
        };
        p3.max(TRI_FLOOR * p2)
    }
}

/// Test helper: encode a `SJT30002` byte image from `(u, v)` contexts sorted by `(u, v)`.
#[cfg(test)]
pub(crate) fn encode_v2_test(
    v: u32,
    d: f64,
    model_sha: [u8; 32],
    rows: &[((u32, u32), u64, &[(u32, u32)])],
    force_dense_u: Option<bool>,
) -> Vec<u8> {
    let c = rows.len();
    let e: usize = rows.iter().map(|(_, _, es)| es.len()).sum();
    let mut uniq_u: Vec<u32> = Vec::new();
    let mut sparse_u_off: Vec<u32> = Vec::new();
    for (i, ((u, _), _, _)) in rows.iter().enumerate() {
        if uniq_u.last() != Some(u) {
            uniq_u.push(*u);
            sparse_u_off.push(i as u32);
        }
    }
    sparse_u_off.push(c as u32);
    let u_cnt = uniq_u.len();
    let dense_u = force_dense_u.unwrap_or_else(|| 4 * (v as usize + 1) <= 8 * u_cnt + 4);
    let u_len = if dense_u { v as usize } else { u_cnt };

    let mut tot_low = Vec::with_capacity(c);
    let mut tot_ov_idx = Vec::new();
    let mut tot_ov_val = Vec::new();
    let mut deg_low = Vec::with_capacity(c);
    let mut deg_ov_idx = Vec::new();
    let mut deg_ov_val = Vec::new();
    let mut blk_starts = Vec::with_capacity(c / BLOCK_SIZE + 1);
    let mut nxt_u24 = Vec::with_capacity(3 * e);
    let mut cnt_low = Vec::with_capacity(e);
    let mut cnt_ov_idx = Vec::new();
    let mut cnt_ov_val = Vec::new();
    let mut hi_idx = Vec::new();
    let mut hi_back = Vec::new();
    let mut v_u24 = Vec::with_capacity(3 * c);

    let mut cur_e = 0usize;
    for (i, &((_, vv), tot, es)) in rows.iter().enumerate() {
        v_u24.extend_from_slice(&vv.to_le_bytes()[..3]);
        if tot < 255 {
            tot_low.push(tot as u8);
        } else {
            tot_low.push(255);
            tot_ov_idx.push(i as u32);
            tot_ov_val.push(tot);
        }
        if i % BLOCK_SIZE == 0 {
            blk_starts.push(cur_e as u32);
        }
        let deg = es.len() as u32;
        if deg < 255 {
            deg_low.push(deg as u8);
        } else {
            deg_low.push(255);
            deg_ov_idx.push(i as u32);
            deg_ov_val.push(deg);
        }
        let mut kept = 0.0f64;
        for (offset, &(w, cnt)) in es.iter().enumerate() {
            let j = cur_e + offset;
            nxt_u24.extend_from_slice(&w.to_le_bytes()[..3]);
            if cnt < 255 {
                cnt_low.push(cnt as u8);
            } else {
                cnt_low.push(255);
                cnt_ov_idx.push(j as u32);
                cnt_ov_val.push(cnt);
            }
            kept += cnt as f64 - d;
        }
        if deg >= HIGH_DEG_THR {
            hi_idx.push(i as u32);
            hi_back.push(1.0 - kept / (tot as f64));
        }
        cur_e += es.len();
    }
    if c % BLOCK_SIZE == 0 {
        blk_starts.push(cur_e as u32);
    }

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC_V2);
    out.extend_from_slice(&v.to_le_bytes());
    out.extend_from_slice(&d.to_le_bytes());
    out.extend_from_slice(&model_sha);
    out.extend_from_slice(&(c as u32).to_le_bytes());
    out.extend_from_slice(&(e as u32).to_le_bytes());
    out.extend_from_slice(&(if dense_u { 1u32 } else { 0u32 }).to_le_bytes());
    out.extend_from_slice(&(u_len as u32).to_le_bytes());
    out.extend_from_slice(&(tot_ov_idx.len() as u32).to_le_bytes());
    out.extend_from_slice(&(deg_ov_idx.len() as u32).to_le_bytes());
    out.extend_from_slice(&(cnt_ov_idx.len() as u32).to_le_bytes());
    out.extend_from_slice(&(hi_idx.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    debug_assert_eq!(out.len(), HEAD_V2);

    if dense_u {
        let mut counts = vec![0u32; v as usize];
        for ((u, _), _, _) in rows {
            counts[*u as usize] += 1;
        }
        let mut acc = 0u32;
        out.extend_from_slice(&0u32.to_le_bytes());
        for cnt in counts {
            acc += cnt;
            out.extend_from_slice(&acc.to_le_bytes());
        }
    } else {
        for u in &uniq_u {
            out.extend_from_slice(&u.to_le_bytes());
        }
        for o in &sparse_u_off {
            out.extend_from_slice(&o.to_le_bytes());
        }
    }
    out.extend_from_slice(&v_u24);
    out.extend_from_slice(&tot_low);
    for idx in &tot_ov_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for val in &tot_ov_val {
        out.extend_from_slice(&val.to_le_bytes());
    }
    for b in &blk_starts {
        out.extend_from_slice(&b.to_le_bytes());
    }
    out.extend_from_slice(&deg_low);
    for idx in &deg_ov_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for val in &deg_ov_val {
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&nxt_u24);
    out.extend_from_slice(&cnt_low);
    for idx in &cnt_ov_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for val in &cnt_ov_val {
        out.extend_from_slice(&val.to_le_bytes());
    }
    for idx in &hi_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for val in &hi_back {
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}
