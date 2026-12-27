//! The part of a context's row whose words lie in given runs of model ids (contract pred-index-2 §5.2): a typed prefix or syllable leaves only the
//! words that start with some of the first characters, and the model's ids are in the order of the words' bytes, so those words are a few runs.

use super::{le_u32, LmLayout, PlainCtx};
use crate::block_cache::{BlockFile, BLOCK_SIZE};

/// The buffers of a walk through the block cache, kept by the caller from query to query.
#[derive(Default)]
pub(crate) struct RowBuf {
    next: Vec<u8>,
    count: Vec<u8>,
}

/// A window on the `deg` little-endian `u32` at `base`: elements `at..at + len` are in `buf`.
struct Window<'a> {
    file: &'a BlockFile,
    base: usize,
    deg: usize,
    /// Read in long stretches straight from the file, not block by block through the cache.
    through: bool,
    at: usize,
    len: usize,
    buf: &'a mut Vec<u8>,
}

/// Elements of one read of a walk that goes through the row (64 KiB).
const STRETCH: usize = 16_384;

impl Window<'_> {
    fn load(&mut self, i: usize) {
        let off = self.base + 4 * i;
        let block = (BLOCK_SIZE - off % BLOCK_SIZE).div_ceil(4);
        let take = (self.deg - i).min(if self.through { STRETCH } else { block });
        if self.buf.len() < take * 4 {
            self.buf.resize(take * 4, 0);
        }
        if self.through {
            self.file.read_direct_exact_at(off, &mut self.buf[..take * 4]);
        } else {
            self.file.read_exact_at(off, &mut self.buf[..take * 4]);
        }
        (self.at, self.len) = (i, take);
    }
    #[inline]
    fn has(&self, i: usize) -> bool {
        i >= self.at && i - self.at < self.len
    }
    #[inline]
    fn get(&mut self, i: usize) -> u32 {
        if !self.has(i) {
            self.load(i);
        }
        le_u32(self.buf, 4 * (i - self.at))
    }
}

/// The first index in `i..n` whose value is not below `a`: doubling steps, then bisection.
#[inline]
fn first_not_below(i: usize, n: usize, a: u32, get: impl Fn(usize) -> u32) -> usize {
    if i >= n || get(i) >= a {
        return i;
    }
    let (mut lo, mut step) = (i, 1);
    while lo + step < n && get(lo + step) < a {
        lo += step;
        step *= 2;
    }
    let (mut l, mut h) = (lo + 1, (lo + step).min(n));
    while l < h {
        let m = (l + h) / 2;
        if get(m) < a {
            l = m + 1;
        } else {
            h = m;
        }
    }
    l
}

impl PlainCtx<'_> {
    /// The number of edges of the row, those with count 0 among them.
    #[inline]
    pub(crate) fn degree(&self) -> usize {
        self.hi - self.lo
    }

    /// `f(word id, count)`, ascending, for every edge whose word id is in one of `runs` (ascending and disjoint). An edge with count 0 (only a version 1
    /// model can have one) is given too: `find_succ` finds it. Only the parts of the row the runs touch are read.
    pub(crate) fn walk(&self, runs: &[(u32, u32)], buf: &mut RowBuf, mut f: impl FnMut(u32, u32)) {
        let (lm, deg) = (self.lm, self.degree());
        if deg == 0 || runs.is_empty() {
            return;
        }
        let (edge_off, cnt_off) = match &lm.layout {
            LmLayout::V1 { nxt_off, cnt_off, .. } => (*nxt_off + 4 * self.lo, Some(*cnt_off + 4 * self.lo)),
            LmLayout::V2 { edges_off, .. } => (*edges_off + 4 * self.lo, None),
        };
        // Version 2 keeps the count's low byte above the word id.
        let mask = if cnt_off.is_none() { 0x00FF_FFFF } else { u32::MAX };
        let packed_count = |i: usize, edge: u32| -> u32 {
            let LmLayout::V2 { cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, cnt_ov_fence, .. } = &lm.layout else { unreachable!("a version 1 row has a count per edge") };
            lm.v2_resolve_cnt(*cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, cnt_ov_fence.as_ref(), self.lo + i, (edge >> 24) as u8)
        };
        if let Some(b) = lm.raw.block_file().and_then(BlockFile::mapped_slice).or_else(|| lm.raw.mem_slice()) {
            let edges = &b[edge_off..edge_off + 4 * deg];
            let counts = cnt_off.map(|o| &b[o..o + 4 * deg]);
            let mut i = 0;
            for &(a, z) in runs {
                i = first_not_below(i, deg, a, |j| le_u32(edges, 4 * j) & mask);
                while i < deg {
                    let edge = le_u32(edges, 4 * i);
                    if edge & mask >= z {
                        break;
                    }
                    f(edge & mask, counts.map_or_else(|| packed_count(i, edge), |c| le_u32(c, 4 * i)));
                    i += 1;
                }
                if i == deg {
                    return;
                }
            }
            return;
        }
        let file = lm.raw.block_file().expect("a model is a file or memory");
        // As many runs as the row has blocks touch most of them: read it through, past the cache.
        let blocks = deg / (BLOCK_SIZE / 4);
        let through = blocks >= 4 && runs.len() >= blocks;
        let mut edges = Window { file, base: edge_off, deg, through, at: 0, len: 0, buf: &mut buf.next };
        let mut counts = Window { file, base: cnt_off.unwrap_or(0), deg, through, at: 0, len: 0, buf: &mut buf.count };
        // Where to look for the first edge not below `a`, by the fences of the row's pages; `i` when there are none.
        let skip = |i: usize, a: u32| -> usize {
            match &lm.layout {
                LmLayout::V1 { nxt_fence: Some(x), .. } => x.walk_from(self.lo + i, self.hi, a) - self.lo,
                LmLayout::V2 { edges_fence: Some(x), .. } => x.walk_from(self.lo + i, self.hi, a) - self.lo,
                _ => i,
            }
        };
        let mut i = 0;
        for &(a, z) in runs {
            loop {
                if i >= deg {
                    return;
                }
                if !edges.has(i) {
                    if !through {
                        i = skip(i, a);
                        if i >= deg {
                            return;
                        }
                    }
                    edges.load(i);
                }
                let end = edges.at + edges.len;
                if le_u32(edges.buf, 4 * (edges.len - 1)) & mask < a {
                    i = end;
                    continue;
                }
                let (at, b) = (edges.at, &*edges.buf);
                i = first_not_below(i, end, a, |j| le_u32(b, 4 * (j - at)) & mask);
                break;
            }
            while i < deg {
                let edge = edges.get(i);
                if edge & mask >= z {
                    break;
                }
                let k = if cnt_off.is_some() { counts.get(i) } else { packed_count(i, edge) };
                f(edge & mask, k);
                i += 1;
            }
        }
    }
}
