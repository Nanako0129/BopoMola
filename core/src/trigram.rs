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
//! Both formats are kept as-is (nothing is copied into heap arrays) and every field is read in place; `parse_staged` checks all
//! invariants the lookups rely on, so no index can panic as long as the bytes do not change afterwards (`StagedMapped::open`'s
//! contract, `mmap.rs`: the file is never rewritten in place while mapped). R2: errors carry no content.
//! The bytes are a read-only mapping of the file (docs/spec/decoder.md §3.5) or, in tests, a `Vec<u8>`.

use crate::lm::LmError;
pub(crate) use crate::mmap::{MapError, Mapped, StagedMapped};
use std::cmp::Ordering;
use std::ops::Deref;
use std::sync::OnceLock;

/// Where a table's bytes live before sealing: a staged read-only file mapping (`StagedMapped`) or memory (`Vec<u8>`).
pub(crate) enum StagedBytes {
    Staged(StagedMapped),
    Mem(Vec<u8>),
}

impl StagedBytes {
    pub(crate) fn seal(self) -> MappedBytes {
        match self {
            StagedBytes::Staged(m) => MappedBytes::Map(m.seal()),
            StagedBytes::Mem(v) => MappedBytes::Mem(v),
        }
    }
}

impl Deref for StagedBytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            StagedBytes::Staged(m) => m,
            StagedBytes::Mem(v) => v,
        }
    }
}

/// Where a table's bytes live: the sealed mapping the shipping path uses, or memory (tests, `Lm::parse`, `Lm::add_kn`, `Lm::add_tri_for`, 0-byte empty).
pub(crate) enum MappedBytes {
    Map(Mapped),
    Mem(Vec<u8>),
}

impl MappedBytes {
    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self, MappedBytes::Map(_))
    }
}

impl Deref for MappedBytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            MappedBytes::Map(m) => m,
            MappedBytes::Mem(v) => v,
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

#[inline]
fn bsearch_u32_idx(r: &[u8], idx_base: usize, len: usize, target: u32) -> Option<usize> {
    let (mut lo, mut hi) = (0usize, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match read_u32_at(r, idx_base + 4 * mid).cmp(&target) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

impl Tri {
    /// `raw` is the whole file; `v` and `model_sha` (hex) are the bigram model it must be bound to.
    /// Validates every invariant on `&raw` before calling `raw.seal()` so post-verification PTEs are dropped immediately.
    pub(crate) fn parse_staged(raw: StagedBytes, v: usize, model_sha: &str) -> Result<Tri, LmError> {
        let (v_u64, d, c, layout) = Self::parse_layout(&raw, v, model_sha)?;
        Ok(Tri { v: v_u64, d, c, raw: raw.seal(), layout, tag: OnceLock::new() })
    }

    fn parse_layout(r: &[u8], v: usize, model_sha: &str) -> Result<(u64, f64, usize, TriLayout), LmError> {
        let bad = LmError::TriTable;
        if r.len() < 8 {
            return Err(bad);
        }
        match &r[..8] {
            b if b == MAGIC_V1 => Self::parse_v1_layout(r, v, model_sha),
            b if b == MAGIC_V2 => Self::parse_v2_layout(r, v, model_sha),
            _ => Err(bad),
        }
    }

    fn parse_v1_layout(r: &[u8], v: usize, model_sha: &str) -> Result<(u64, f64, usize, TriLayout), LmError> {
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
        for i in 0..c {
            let (lo, hi) = (v1_off(i) as usize, v1_off(i + 1) as usize);
            if (i > 0 && v1_key(i - 1) >= v1_key(i)) || v1_key(i) >= vv || v1_total(i) == 0 || lo > hi || hi > e {
                return Err(bad);
            }
            let mut sum = 0u64;
            for j in lo..hi {
                if v1_next(j) as usize >= v || (j > lo && v1_next(j - 1) >= v1_next(j)) {
                    return Err(bad);
                }
                sum = sum.checked_add(v1_count(j) as u64).ok_or(bad)?;
            }
            // The total is taken before pruning, so the kept counts cannot exceed it (a correct file always passes);
            // a larger sum would make the back-off weight negative.
            if sum > v1_total(i) {
                return Err(bad);
            }
        }
        Ok((v as u64, d, c, TriLayout::V1 { at: [key, tot, off, nxt, cnt] }))
    }

    fn parse_v2_layout(r: &[u8], v: usize, model_sha: &str) -> Result<(u64, f64, usize, TriLayout), LmError> {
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
        let mut prev_u_id = 0u32;
        for row in 0..u_len {
            if !dense_u {
                let uid = read_u32_at(r, u_id + 4 * row);
                if uid as usize >= v || (row > 0 && prev_u_id >= uid) {
                    return Err(bad);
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
                prev_v = vi;
            }
        }

        // Single-pass O(C + E) cursor validation over contexts, entries, overflows, blk_starts, and bit-exact hi_back.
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
        };
        Ok((v_u64, d, c, layout))
    }

    #[inline]
    fn v1_at(&self) -> &[usize; 5] {
        match &self.layout {
            TriLayout::V1 { at } => at,
            TriLayout::V2 { .. } => unreachable!("v1_at called on SJT30002"),
        }
    }
    #[inline]
    fn v1_key(&self, i: usize) -> u64 {
        read_u64_at(&self.raw, self.v1_at()[0] + 8 * i)
    }
    #[inline]
    fn v1_total(&self, i: usize) -> u64 {
        read_u64_at(&self.raw, self.v1_at()[1] + 8 * i)
    }
    #[inline]
    fn v1_off(&self, i: usize) -> u32 {
        read_u32_at(&self.raw, self.v1_at()[2] + 4 * i)
    }
    #[inline]
    fn v1_next(&self, j: usize) -> u32 {
        read_u32_at(&self.raw, self.v1_at()[3] + 4 * j)
    }
    #[inline]
    fn v1_count(&self, j: usize) -> u32 {
        read_u32_at(&self.raw, self.v1_at()[4] + 4 * j)
    }

    /// Whether the bytes are a file mapping (what `Lm::load_opts` must give; the tests look at it).
    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        self.raw.is_mapped()
    }

    /// Raw mapped/memory bytes for OS-level residency tests.
    #[cfg(test)]
    pub(crate) fn raw_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// Format version (`1` for `SJT30001`, `2` for `SJT30002`).
    #[cfg(test)]
    pub(crate) fn format_version(&self) -> u8 {
        match &self.layout {
            TriLayout::V1 { .. } => 1,
            TriLayout::V2 { .. } => 2,
        }
    }

    /// The tag `+tri:<sha8 of the file>` (same text as reference/proto/lm_eval.py).
    pub(crate) fn tag(&self) -> &str {
        self.tag.get_or_init(|| {
            let sha = crate::eval::sha256_hex(&self.raw);
            format!("+tri:{}", &sha[..8])
        })
    }

    /// The context (u, v) if it is stored. Back-off weight as reference/proto/trigram.py `back`: 1 - sum over the kept entries (c - D) / total,
    /// summed in file order (counts are integers and D is 3/4, so the sum is exact whatever the order and equals numpy's).
    pub(crate) fn context(&self, u: u32, v: u32) -> Option<TriCtx> {
        if u as u64 >= self.v || v as u64 >= self.v {
            return None;
        }
        let r: &[u8] = &self.raw;
        match &self.layout {
            TriLayout::V1 { .. } => {
                let k = u as u64 * self.v + v as u64;
                let (mut lo, mut hi) = (0, self.c);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    match self.v1_key(mid).cmp(&k) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => {
                            let e_lo = self.v1_off(mid) as usize;
                            let e_hi = self.v1_off(mid + 1) as usize;
                            let mut kept = 0.0f64;
                            for j in e_lo..e_hi {
                                kept += self.v1_count(j) as f64 - self.d;
                            }
                            let tot = self.v1_total(mid) as f64;
                            return Some(TriCtx { lo: e_lo, hi: e_hi, tot, back: 1.0 - kept / tot });
                        }
                    }
                }
                None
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
                ..
            } => {
                let row = if *dense_u { u as usize } else { bsearch_u32_idx(r, *u_id, *u_len, u)? };
                let mut c_lo = read_u32_at(r, *u_off + 4 * row) as usize;
                let mut c_hi = read_u32_at(r, *u_off + 4 * (row + 1)) as usize;
                let mut found = None;
                while c_lo < c_hi {
                    let mid = c_lo + (c_hi - c_lo) / 2;
                    match read_u24_at(r, *v_u24 + 3 * mid).cmp(&v) {
                        Ordering::Less => c_lo = mid + 1,
                        Ordering::Greater => c_hi = mid,
                        Ordering::Equal => {
                            found = Some(mid);
                            break;
                        }
                    }
                }
                let idx = found?;

                let blk = idx / BLOCK_SIZE;
                let blk_base = blk * BLOCK_SIZE;
                let mut e_lo = read_u32_at(r, *blk_starts + 4 * blk) as usize;
                let read_deg = |ci: usize| -> usize {
                    let dl = r[*deg_low + ci];
                    if dl < 255 {
                        dl as usize
                    } else {
                        let pos = bsearch_u32_idx(r, *deg_ov_idx, *n_ov_deg, ci as u32).unwrap();
                        read_u32_at(r, *deg_ov_val + 4 * pos) as usize
                    }
                };
                for ci in blk_base..idx {
                    e_lo += read_deg(ci);
                }
                let deg = read_deg(idx);
                let e_hi = e_lo + deg;

                let tl = r[*tot_low + idx];
                let tot = if tl < 255 {
                    tl as f64
                } else {
                    let pos = bsearch_u32_idx(r, *tot_ov_idx, *n_ov_tot, idx as u32).unwrap();
                    read_u64_at(r, *tot_ov_val + 8 * pos) as f64
                };

                let back = if deg >= HIGH_DEG_THR as usize {
                    let pos = bsearch_u32_idx(r, *hi_idx, *n_hi_back, idx as u32).unwrap();
                    read_f64_at(r, *hi_back + 8 * pos)
                } else {
                    let mut kept = 0.0f64;
                    for j in e_lo..e_hi {
                        let cl = r[*cnt_low + j];
                        let cnt = if cl < 255 {
                            cl as u32
                        } else {
                            let pos = bsearch_u32_idx(r, *cnt_ov_idx, *n_ov_cnt, j as u32).unwrap();
                            read_u32_at(r, *cnt_ov_val + 4 * pos)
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
        let r: &[u8] = &self.raw;
        let found = w.and_then(|w| match &self.layout {
            TriLayout::V1 { .. } => {
                let (mut a, mut b) = (ctx.lo, ctx.hi);
                while a < b {
                    let mid = a + (b - a) / 2;
                    match self.v1_next(mid).cmp(&w) {
                        Ordering::Less => a = mid + 1,
                        Ordering::Greater => b = mid,
                        Ordering::Equal => return Some(self.v1_count(mid)),
                    }
                }
                None
            }
            TriLayout::V2 { nxt_u24, cnt_low, cnt_ov_idx, cnt_ov_val, n_ov_cnt, .. } => {
                let (mut a, mut b) = (ctx.lo, ctx.hi);
                while a < b {
                    let mid = a + (b - a) / 2;
                    match read_u24_at(r, *nxt_u24 + 3 * mid).cmp(&w) {
                        Ordering::Less => a = mid + 1,
                        Ordering::Greater => b = mid,
                        Ordering::Equal => {
                            let cl = r[*cnt_low + mid];
                            let cnt = if cl < 255 {
                                cl as u32
                            } else {
                                let pos = bsearch_u32_idx(r, *cnt_ov_idx, *n_ov_cnt, mid as u32).unwrap();
                                read_u32_at(r, *cnt_ov_val + 4 * pos)
                            };
                            return Some(cnt);
                        }
                    }
                }
                None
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
