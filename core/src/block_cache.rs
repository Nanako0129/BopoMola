//! Fixed-capacity sharded 4 KiB block cache for read-only bundled model and index files
//! (RSS-BLOCK-CACHE-2, docs/spec/decoder.md §3.5, docs/spec/privacy.md §5.2/§10).
//!
//! Pure safe Rust using synchronous stdlib positioned I/O (`FileExt::read_at` on Unix,
//! `FileExt::seek_read` on Windows). Caches immutable static bundled model/index bytes only
//! (zero user input, learner state, or schemes).
//!
//! Lock hierarchy invariants:
//! - `with_block` is strictly private to this module (lock nesting depth <= 1 per thread).
//! - Disk I/O always runs unlocked into a zero-initialized stack `[0u8; 4096]` buffer.
//! - `purge_all()` locks shards `0..SHARDS` one at a time.
//! - Runtime I/O errors fail closed without publishing partial/zero-filled blocks.

use std::cmp::Ordering;
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

pub(crate) const BLOCK_SHIFT: usize = 12;
pub(crate) const BLOCK_SIZE: usize = 1 << BLOCK_SHIFT;
pub(crate) const SHARDS: usize = 32;

#[cfg(not(target_os = "ios"))]
pub(crate) const SLOTS_PER_SHARD: usize = 64;
#[cfg(target_os = "ios")]
pub(crate) const SLOTS_PER_SHARD: usize = 32;

const HT_LEN: usize = SLOTS_PER_SHARD * 2;
const HT_MASK: usize = HT_LEN - 1;
const EMPTY: u8 = 0xFF;

pub(crate) const IO_PANIC_MSG: &str = "read-only model file I/O failed";

const _: () = {
    assert!(BLOCK_SIZE == 4096);
    assert!(SHARDS.is_power_of_two());
    assert!(SLOTS_PER_SHARD > 0 && SLOTS_PER_SHARD <= 64);
    assert!(SLOTS_PER_SHARD <= 254);
    assert!(HT_LEN.is_power_of_two());
    assert!(BLOCK_SIZE <= u16::MAX as usize);
};

/// Pathless kind-only I/O error for read-only model/index block reads (Privacy R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockError {
    Io,
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_key_with_file_hash(file_hash: u64, block_idx: u64) -> u64 {
    splitmix64(block_idx ^ file_hash)
}

#[inline]
fn hash_key(file_id: u64, block_idx: u64) -> u64 {
    hash_key_with_file_hash(splitmix64(file_id), block_idx)
}

#[inline]
fn shard_of(h: u64) -> usize {
    (h as usize) & (SHARDS - 1)
}

#[inline]
fn bucket_of(h: u64) -> usize {
    ((h >> 32) as usize) & HT_MASK
}

struct Shard {
    keys: [(u64, u64); SLOTS_PER_SHARD],
    valid_len: [u16; SLOTS_PER_SHARD],
    ht: [u8; HT_LEN],
    /// 2-bit scan-resistant CLOCK counters (`0..=3` per slot): miss inserts at 0, hits saturate up to 3.
    ref_lo: u64,
    ref_hi: u64,
    hand: u8,
    used: u8,
    data: Option<crate::mmap::AnonBuf<u8>>,
}

impl Shard {
    fn new() -> Self {
        Self {
            keys: [(0, 0); SLOTS_PER_SHARD],
            valid_len: [0; SLOTS_PER_SHARD],
            ht: [EMPTY; HT_LEN],
            ref_lo: 0,
            ref_hi: 0,
            hand: 0,
            used: 0,
            data: None,
        }
    }

    fn clear(&mut self) {
        self.keys.fill((0, 0));
        self.valid_len.fill(0);
        self.ht.fill(EMPTY);
        self.ref_lo = 0;
        self.ref_hi = 0;
        self.hand = 0;
        self.used = 0;
        self.data = None;
    }

    #[inline]
    fn touch(&mut self, slot: usize) {
        let bit = 1u64 << slot;
        let lo = self.ref_lo & bit;
        let hi = self.ref_hi & bit;
        if hi == 0 {
            if lo == 0 {
                self.ref_lo |= bit;
            } else {
                self.ref_lo &= !bit;
                self.ref_hi |= bit;
            }
        } else if lo == 0 {
            self.ref_lo |= bit;
        }
    }

    #[inline]
    fn ht_find(&self, key: (u64, u64), h: u64) -> Option<usize> {
        let mut b = bucket_of(h);
        loop {
            let s = self.ht[b];
            if s == EMPTY {
                return None;
            }
            let slot = s as usize;
            if self.keys[slot] == key {
                return Some(slot);
            }
            b = (b + 1) & HT_MASK;
        }
    }

    #[inline]
    fn ht_insert(&mut self, slot: usize, h: u64) {
        let mut b = bucket_of(h);
        while self.ht[b] != EMPTY {
            b = (b + 1) & HT_MASK;
        }
        self.ht[b] = slot as u8;
    }

    /// Knuth Algorithm R backward-shift deletion preserving linear-probing chains.
    fn ht_remove(&mut self, slot: usize, old_key: (u64, u64)) {
        let mut i = bucket_of(hash_key(old_key.0, old_key.1));
        loop {
            let s = self.ht[i];
            if s == EMPTY {
                debug_assert!(false, "evicted slot missing from hash table");
                return;
            }
            if s as usize == slot {
                break;
            }
            i = (i + 1) & HT_MASK;
        }
        let mut j = i;
        loop {
            j = (j + 1) & HT_MASK;
            let s = self.ht[j];
            if s == EMPTY {
                self.ht[i] = EMPTY;
                return;
            }
            let k = self.keys[s as usize];
            let r = bucket_of(hash_key(k.0, k.1));
            if (i.wrapping_sub(r) & HT_MASK) < (j.wrapping_sub(r) & HT_MASK) {
                self.ht[i] = s;
                i = j;
            }
        }
    }

    fn insert_or_evict(&mut self, key: (u64, u64), h: u64, buf: &[u8; BLOCK_SIZE], valid: u16) -> Option<usize> {
        // Re-probe in case another thread populated this exact block while we performed disk I/O.
        if let Some(slot) = self.ht_find(key, h) {
            self.touch(slot);
            return Some(slot);
        }

        // Allocate the shard's backing buffer BEFORE mutating `used`, `hand`, or `ht` so an OOM /
        // `mmap` failure leaves the shard untouched and lets the caller serve directly from `buf`
        // while keeping future misses free to retry allocation.
        if self.data.is_none() {
            let mem = crate::mmap::AnonBuf::try_new_zeroed(SLOTS_PER_SHARD * BLOCK_SIZE)?;
            self.data = Some(mem);
        }

        let slot = if (self.used as usize) < SLOTS_PER_SHARD {
            let s = self.used as usize;
            self.used += 1;
            s
        } else {
            let mut hand = self.hand as usize;
            let victim = loop {
                let bit = 1u64 << hand;
                let lo = self.ref_lo & bit;
                let hi = self.ref_hi & bit;
                if lo == 0 && hi == 0 {
                    break hand;
                }
                if lo != 0 {
                    self.ref_lo &= !bit;
                } else {
                    self.ref_hi &= !bit;
                    self.ref_lo |= bit;
                }
                hand = (hand + 1) % SLOTS_PER_SHARD;
            };
            self.hand = ((victim + 1) % SLOTS_PER_SHARD) as u8;
            let old_key = self.keys[victim];
            self.ht_remove(victim, old_key);
            victim
        };

        let slab = self.data.as_mut().expect("shard slab allocated above");
        let off = slot * BLOCK_SIZE;
        slab[off..off + BLOCK_SIZE].copy_from_slice(buf);
        self.keys[slot] = key;
        self.valid_len[slot] = valid;
        // Scan-resistant insert at counter 0: survives one full shard sweep to earn a second hit,
        // without displacing hot multi-hit blocks on one-shot leaves.
        let bit = 1u64 << slot;
        self.ref_lo &= !bit;
        self.ref_hi &= !bit;
        self.ht_insert(slot, h);
        Some(slot)
    }
}

#[repr(align(128))]
struct AlignedShard(Mutex<Shard>);

struct BlockCache {
    shards: [AlignedShard; SHARDS],
    #[cfg(any(test, feature = "block-cache-probe"))]
    hits: AtomicU64,
    #[cfg(any(test, feature = "block-cache-probe"))]
    misses: AtomicU64,
}

impl BlockCache {
    fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| AlignedShard(Mutex::new(Shard::new()))),
            #[cfg(any(test, feature = "block-cache-probe"))]
            hits: AtomicU64::new(0),
            #[cfg(any(test, feature = "block-cache-probe"))]
            misses: AtomicU64::new(0),
        }
    }
}

static CACHE: OnceLock<BlockCache> = OnceLock::new();
static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(1);

fn global_cache() -> &'static BlockCache {
    CACHE.get_or_init(BlockCache::new)
}

fn alloc_file_id() -> u64 {
    let id = NEXT_FILE_ID.fetch_add(1, AtomicOrdering::Relaxed);
    assert!(id != 0 && id != u64::MAX, "BlockFile id space exhausted");
    id
}

fn lock_shard(m: &Mutex<Shard>) -> MutexGuard<'_, Shard> {
    match m.lock() {
        Ok(g) => g,
        Err(poison) => {
            let mut g = poison.into_inner();
            g.clear();
            m.clear_poison();
            g
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Calls of `purge_all` on this thread: the cache is the process's, so what it holds says nothing while other tests run.
    pub(crate) static PURGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Drops all cached blocks and releases all shard data slabs, locking shards `0..SHARDS` one at a time.
#[allow(dead_code)]
pub(crate) fn purge_all() {
    #[cfg(test)]
    PURGES.with(|p| p.set(p.get() + 1));
    if let Some(cache) = CACHE.get() {
        for shard in &cache.shards {
            let mut g = lock_shard(&shard.0);
            g.clear();
        }
    }
}

#[cfg(any(test, feature = "block-cache-probe"))]
pub(crate) fn resident_bytes() -> usize {
    let Some(cache) = CACHE.get() else { return 0 };
    let mut total = 0usize;
    for shard in &cache.shards {
        let g = lock_shard(&shard.0);
        if let Some(slab) = &g.data {
            total += slab.len();
        }
    }
    total
}

/// Tests: the blocks in the cache now, as (file, block number), one per slot in use (`resident_bytes` counts whole slabs).
#[cfg(test)]
pub(crate) fn slot_keys() -> std::collections::HashSet<(u64, u64)> {
    let Some(cache) = CACHE.get() else { return Default::default() };
    cache.shards.iter().flat_map(|s| {
        let g = lock_shard(&s.0);
        g.keys[..g.used as usize].to_vec()
    }).collect()
}

#[cfg(any(test, feature = "block-cache-probe"))]
pub(crate) fn cap_bytes() -> usize {
    SHARDS * SLOTS_PER_SHARD * BLOCK_SIZE
}

#[cfg(any(test, feature = "block-cache-probe"))]
pub(crate) fn stats() -> (u64, u64) {
    let Some(cache) = CACHE.get() else { return (0, 0) };
    (
        cache.hits.load(AtomicOrdering::Relaxed),
        cache.misses.load(AtomicOrdering::Relaxed),
    )
}

#[cfg(any(test, feature = "block-cache-probe"))]
static DIRECT_READS: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "block-cache-probe"))]
pub(crate) fn direct_reads() -> u64 {
    DIRECT_READS.load(AtomicOrdering::Relaxed)
}

/// Positioned read loop handling `EINTR` and short reads; fails closed on unexpected EOF (`n == 0`),
/// out-of-bounds kernel return (`n > remaining`), or any non-`Interrupted` error.
fn read_exact_loop<F>(offset: u64, dst: &mut [u8], mut read_fn: F) -> Result<(), BlockError>
where
    F: FnMut(&mut [u8], u64) -> std::io::Result<usize>,
{
    let expected = dst.len();
    let mut got = 0usize;
    while got < expected {
        let rem = expected - got;
        let off = offset.checked_add(got as u64).ok_or(BlockError::Io)?;
        match read_fn(&mut dst[got..expected], off) {
            Ok(0) => return Err(BlockError::Io),
            Ok(n) if n > rem => return Err(BlockError::Io),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(BlockError::Io),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn read_exact_pos(file: &File, offset: u64, dst: &mut [u8]) -> Result<(), BlockError> {
    use std::os::unix::fs::FileExt;
    read_exact_loop(offset, dst, |buf, off| file.read_at(buf, off))
}

#[cfg(windows)]
fn read_exact_pos(file: &File, offset: u64, dst: &mut [u8]) -> Result<(), BlockError> {
    use std::os::windows::fs::FileExt;
    read_exact_loop(offset, dst, |buf, off| file.seek_read(buf, off))
}

/// Where a `BlockFile`'s bytes come from (SPEEDFIRST-FULLMAP §1.1, docs/spec/c-abi.md §5.6).
#[derive(Clone)]
enum Src {
    /// Memory first: the exact open `File` validated at load time, read on demand through the global `BlockCache`.
    File(Arc<File>),
    /// Speed first: the whole file mapped read-only for the handle's life (validated on the staged mapping, then sealed). Reads copy
    /// straight out of the mapping: no `BlockCache` slot, no lock, no hit or miss counted.
    Map(Arc<crate::mmap::Mapped>),
}

/// Handle to an immutable regular file: read on demand through the global fixed-capacity 4 KiB `BlockCache` (memory first), or
/// straight out of a whole-file read-only mapping (speed first). Keeps the exact open `File` descriptor/handle validated at load time
/// (anti-TOCTOU), or the mapping made from it.
#[derive(Clone)]
pub(crate) struct BlockFile {
    src: Src,
    len: usize,
    file_id: u64,
    file_hash: u64,
}

impl BlockFile {
    pub(crate) fn from_open_file(file: Arc<File>, len: usize) -> BlockFile {
        let file_id = alloc_file_id();
        BlockFile {
            src: Src::File(file),
            len,
            file_id,
            file_hash: splitmix64(file_id),
        }
    }

    /// Speed first (SPEEDFIRST-FULLMAP §1.1): a handle over a sealed whole-file mapping. Every read API returns what it returns for the
    /// same bytes behind `from_open_file`, with the same bounds checks and the same `IO_PANIC_MSG`, without touching `BlockCache`.
    pub(crate) fn from_mapped(map: crate::mmap::Mapped) -> BlockFile {
        let file_id = alloc_file_id();
        BlockFile {
            len: map.len(),
            src: Src::Map(Arc::new(map)),
            file_id,
            file_hash: splitmix64(file_id),
        }
    }

    /// The whole file when it is mapped (speed first), for one-shot startup sweeps that borrow a slice instead of mapping the file again.
    #[inline]
    pub(crate) fn mapped_slice(&self) -> Option<&[u8]> {
        match &self.src {
            Src::Map(m) => Some(m),
            Src::File(_) => None,
        }
    }

    /// The whole-file mapping itself (speed first), for a startup view that keeps it alive (`TempMapped::from_block_file`).
    #[inline]
    pub(crate) fn mapped_arc(&self) -> Option<&Arc<crate::mmap::Mapped>> {
        match &self.src {
            Src::Map(m) => Some(m),
            Src::File(_) => None,
        }
    }

    /// Whether the bytes are a whole-file mapping (speed first) rather than read through `BlockCache`.
    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self.src, Src::Map(_))
    }

    /// The open file of a memory-first handle. Callers check `mapped_slice()` first: a mapped handle has no file to give (it fails closed).
    #[inline]
    pub(crate) fn file_ref(&self) -> &File {
        match &self.src {
            Src::File(f) => f,
            Src::Map(_) => {
                debug_assert!(false, "file_ref on a mapped BlockFile");
                panic!("{IO_PANIC_MSG}")
            }
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Reads `dst.len()` bytes starting at `off` directly via positioned I/O without touching `BlockCache`.
    /// Intended for large streaming scans that would otherwise evict hot working-set blocks.
    pub(crate) fn try_read_direct_exact_at(&self, off: usize, dst: &mut [u8]) -> Result<(), BlockError> {
        let end = off.checked_add(dst.len()).ok_or(BlockError::Io)?;
        if end > self.len {
            return Err(BlockError::Io);
        }
        if dst.is_empty() {
            return Ok(());
        }
        match &self.src {
            Src::File(f) => {
                #[cfg(any(test, feature = "block-cache-probe"))]
                DIRECT_READS.fetch_add(1, AtomicOrdering::Relaxed);
                read_exact_pos(f, off as u64, dst)
            }
            Src::Map(m) => {
                dst.copy_from_slice(&m[off..end]);
                Ok(())
            }
        }
    }

    #[inline]
    pub(crate) fn read_direct_exact_at(&self, off: usize, dst: &mut [u8]) {
        if self.try_read_direct_exact_at(off, dst).is_err() {
            panic!("{IO_PANIC_MSG}");
        }
    }

    /// Strictly private to `block_cache.rs` (SEC-BC-02): lock nesting depth is guaranteed <= 1.
    #[inline]
    fn with_block<R>(&self, block_idx: u64, f: impl FnOnce(&[u8]) -> R) -> Result<R, BlockError> {
        let block_off = block_idx.checked_mul(BLOCK_SIZE as u64).ok_or(BlockError::Io)?;
        let file_len = self.len as u64;
        if block_off >= file_len {
            return Err(BlockError::Io);
        }
        let expected = (file_len - block_off).min(BLOCK_SIZE as u64) as usize;
        let file = match &self.src {
            Src::File(f) => f,
            Src::Map(m) => {
                let start = block_off as usize;
                return Ok(f(&m[start..start + expected]));
            }
        };
        let key = (self.file_id, block_idx);
        let h = hash_key_with_file_hash(self.file_hash, block_idx);
        let cache = global_cache();
        let shard_mutex = &cache.shards[shard_of(h)].0;

        {
            let mut g = lock_shard(shard_mutex);
            if let Some(slot) = g.ht_find(key, h) {
                let valid = g.valid_len[slot] as usize;
                if valid == expected && g.data.is_some() {
                    g.touch(slot);
                    #[cfg(any(test, feature = "block-cache-probe"))]
                    cache.hits.fetch_add(1, AtomicOrdering::Relaxed);
                    let slab = g.data.as_deref().unwrap();
                    let start = slot * BLOCK_SIZE;
                    return Ok(f(&slab[start..start + valid]));
                }
            }
        }

        self.with_block_miss(file, block_off, expected, key, h, cache, shard_mutex, f)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn with_block_miss<R>(
        &self,
        file: &File,
        block_off: u64,
        expected: usize,
        key: (u64, u64),
        h: u64,
        _cache: &'static BlockCache,
        shard_mutex: &Mutex<Shard>,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, BlockError> {
        #[cfg(any(test, feature = "block-cache-probe"))]
        _cache.misses.fetch_add(1, AtomicOrdering::Relaxed);

        let mut buf = [0u8; BLOCK_SIZE];
        read_exact_pos(file, block_off, &mut buf[..expected])?;

        let mut g = lock_shard(shard_mutex);
        if let Some(slot) = g.insert_or_evict(key, h, &buf, expected as u16) {
            let valid = g.valid_len[slot] as usize;
            if valid != expected {
                return Err(BlockError::Io);
            }
            let slab = g.data.as_deref().ok_or(BlockError::Io)?;
            let start = slot * BLOCK_SIZE;
            Ok(f(&slab[start..start + valid]))
        } else {
            // Shard allocation failed (e.g. ENOMEM): serve the already-read block directly without
            // panicking or poisoning cache state; subsequent misses will retry shard allocation.
            drop(g);
            Ok(f(&buf[..expected]))
        }
    }

    /// Reads `dst.len()` bytes starting at `off`, failing closed on overflow, out-of-bounds (including
    /// empty reads with `off > self.len`), or underlying I/O / unexpected-EOF error.
    pub(crate) fn try_read_exact_at(&self, off: usize, dst: &mut [u8]) -> Result<(), BlockError> {
        let end = off.checked_add(dst.len()).ok_or(BlockError::Io)?;
        if end > self.len {
            return Err(BlockError::Io);
        }
        if dst.is_empty() {
            return Ok(());
        }
        let mut pos = off;
        let mut written = 0usize;
        while written < dst.len() {
            let block_idx = (pos as u64) >> BLOCK_SHIFT;
            let in_blk = pos & (BLOCK_SIZE - 1);
            let take = (BLOCK_SIZE - in_blk).min(dst.len() - written);
            let out = &mut dst[written..written + take];
            self.with_block(block_idx, |blk| {
                let slice_end = in_blk.checked_add(take).ok_or(BlockError::Io)?;
                if slice_end > blk.len() {
                    return Err(BlockError::Io);
                }
                out.copy_from_slice(&blk[in_blk..slice_end]);
                Ok(())
            })??;
            pos += take;
            written += take;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn read_exact_at(&self, off: usize, dst: &mut [u8]) {
        if self.try_read_exact_at(off, dst).is_err() {
            panic!("{IO_PANIC_MSG}");
        }
    }

    /// Lock-releasing copy-out of up to the remainder of the current 4 KiB block (for sequential iterators).
    #[allow(dead_code)]
    pub(crate) fn read_chunk(&self, off: usize, dst: &mut [u8]) -> usize {
        if off > self.len {
            panic!("{IO_PANIC_MSG}");
        }
        if off == self.len || dst.is_empty() {
            return 0;
        }
        let avail = self.len - off;
        let in_blk = off & (BLOCK_SIZE - 1);
        let take = (BLOCK_SIZE - in_blk).min(avail).min(dst.len());
        let block_idx = (off as u64) >> BLOCK_SHIFT;
        let res = self.with_block(block_idx, |blk| {
            let slice_end = in_blk.checked_add(take).ok_or(BlockError::Io)?;
            if slice_end > blk.len() {
                return Err(BlockError::Io);
            }
            dst[..take].copy_from_slice(&blk[in_blk..slice_end]);
            Ok(take)
        });
        match res {
            Ok(Ok(n)) => n,
            _ => panic!("{IO_PANIC_MSG}"),
        }
    }

    #[inline]
    pub(crate) fn read_array<const N: usize>(&self, off: usize) -> [u8; N] {
        let in_blk = off & (BLOCK_SIZE - 1);
        if in_blk + N <= BLOCK_SIZE && off.checked_add(N).is_some_and(|end| end <= self.len) {
            let block_idx = (off as u64) >> BLOCK_SHIFT;
            let res = self.with_block(block_idx, |blk| {
                let slice_end = in_blk + N;
                if slice_end > blk.len() {
                    return Err(BlockError::Io);
                }
                let mut b = [0u8; N];
                b.copy_from_slice(&blk[in_blk..slice_end]);
                Ok(b)
            });
            match res {
                Ok(Ok(b)) => return b,
                _ => panic!("{IO_PANIC_MSG}"),
            }
        }
        let mut b = [0u8; N];
        self.read_exact_at(off, &mut b);
        b
    }

    #[inline]
    pub(crate) fn read_u8(&self, off: usize) -> u8 {
        self.read_array::<1>(off)[0]
    }

    #[inline]
    pub(crate) fn read_u16_le(&self, off: usize) -> u16 {
        u16::from_le_bytes(self.read_array::<2>(off))
    }

    #[inline]
    pub(crate) fn read_u24_le(&self, off: usize) -> u32 {
        let b = self.read_array::<3>(off);
        u32::from_le_bytes([b[0], b[1], b[2], 0])
    }

    #[inline]
    pub(crate) fn read_u32_le(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.read_array::<4>(off))
    }

    #[inline]
    pub(crate) fn read_u64_le(&self, off: usize) -> u64 {
        u64::from_le_bytes(self.read_array::<8>(off))
    }

    #[inline]
    pub(crate) fn read_f64_le(&self, off: usize) -> f64 {
        f64::from_bits(self.read_u64_le(off))
    }

    /// Lexicographically compares `self[off..off + len]` against `target` without heap allocation or nested locks.
    pub(crate) fn cmp_bytes_at(&self, off: usize, len: usize, target: &[u8]) -> Ordering {
        let end = off.checked_add(len).unwrap_or_else(|| panic!("{IO_PANIC_MSG}"));
        if end > self.len {
            panic!("{IO_PANIC_MSG}");
        }
        let cmp_len = len.min(target.len());
        let mut done = 0usize;
        while done < cmp_len {
            let pos = off + done;
            let block_idx = (pos as u64) >> BLOCK_SHIFT;
            let in_blk = pos & (BLOCK_SIZE - 1);
            let take = (BLOCK_SIZE - in_blk).min(cmp_len - done);
            let rhs = &target[done..done + take];
            let ord = self
                .with_block(block_idx, |blk| {
                    let slice_end = in_blk.checked_add(take).ok_or(BlockError::Io)?;
                    if slice_end > blk.len() {
                        return Err(BlockError::Io);
                    }
                    Ok(blk[in_blk..slice_end].cmp(rhs))
                })
                .and_then(|r| r)
                .unwrap_or_else(|_| panic!("{IO_PANIC_MSG}"));
            if ord != Ordering::Equal {
                return ord;
            }
            done += take;
        }
        len.cmp(&target.len())
    }

    fn check_table_range(&self, base_off: usize, n: usize, elem: usize) {
        let bytes = n.checked_mul(elem).unwrap_or_else(|| panic!("{IO_PANIC_MSG}"));
        let end = base_off.checked_add(bytes).unwrap_or_else(|| panic!("{IO_PANIC_MSG}"));
        if end > self.len {
            panic!("{IO_PANIC_MSG}");
        }
    }

    /// Binary search over `n` sorted little-endian 24-bit unsigned integers at `base_off`.
    /// Enters the single-lock in-block fast path only when the entire remaining `[lo, hi)` byte span
    /// (including the inclusive last byte of `hi - 1`) lies within one 4 KiB block.
    pub(crate) fn binary_search_u24_le(&self, base_off: usize, n: usize, target: u32) -> Result<usize, usize> {
        const ELEM: usize = 3;
        self.check_table_range(base_off, n, ELEM);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let lo_byte = base_off + lo * ELEM;
            let last_byte = base_off + hi * ELEM - 1;
            if (lo_byte >> BLOCK_SHIFT) == (last_byte >> BLOCK_SHIFT) {
                let block_idx = (lo_byte as u64) >> BLOCK_SHIFT;
                let start_in_blk = lo_byte & (BLOCK_SIZE - 1);
                let end_in_blk = (last_byte & (BLOCK_SIZE - 1)) + 1;
                return self
                    .with_block(block_idx, |blk| {
                        if end_in_blk > blk.len() {
                            return Err(BlockError::Io);
                        }
                        let chunks = blk[start_in_blk..end_in_blk].as_chunks::<3>().0;
                        let r = chunks.binary_search_by_key(&target, |&c| u32::from_le_bytes([c[0], c[1], c[2], 0]));
                        Ok(match r {
                            Ok(i) => Ok(lo + i),
                            Err(i) => Err(lo + i),
                        })
                    })
                    .and_then(|r| r)
                    .unwrap_or_else(|_| panic!("{IO_PANIC_MSG}"));
            }
            let mid = lo + (hi - lo) / 2;
            match self.read_u24_le(base_off + mid * ELEM).cmp(&target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    /// Binary search over `n` sorted little-endian `u32` values at `base_off`.
    pub(crate) fn binary_search_u32_le(&self, base_off: usize, n: usize, target: u32) -> Result<usize, usize> {
        const ELEM: usize = 4;
        self.check_table_range(base_off, n, ELEM);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let lo_byte = base_off + lo * ELEM;
            let last_byte = base_off + hi * ELEM - 1;
            if (lo_byte >> BLOCK_SHIFT) == (last_byte >> BLOCK_SHIFT) {
                let block_idx = (lo_byte as u64) >> BLOCK_SHIFT;
                let start_in_blk = lo_byte & (BLOCK_SIZE - 1);
                let end_in_blk = (last_byte & (BLOCK_SIZE - 1)) + 1;
                return self
                    .with_block(block_idx, |blk| {
                        if end_in_blk > blk.len() {
                            return Err(BlockError::Io);
                        }
                        let chunks = blk[start_in_blk..end_in_blk].as_chunks::<4>().0;
                        let r = chunks.binary_search_by_key(&target, |&c| u32::from_le_bytes(c));
                        Ok(match r {
                            Ok(i) => Ok(lo + i),
                            Err(i) => Err(lo + i),
                        })
                    })
                    .and_then(|r| r)
                    .unwrap_or_else(|_| panic!("{IO_PANIC_MSG}"));
            }
            let mid = lo + (hi - lo) / 2;
            match self.read_u32_le(base_off + mid * ELEM).cmp(&target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    /// Binary search over `n` packed little-endian `u32` entries (`low24 | (high8 << 24)`) at `base_off`,
    /// sorted by their low 24 bits. Safe for arbitrary byte offsets and 4 KiB cross-block straddles; returns
    /// `Ok((index, high8))` on match.
    pub(crate) fn binary_search_u32_low24_le(&self, base_off: usize, n: usize, target: u32) -> Result<(usize, u8), usize> {
        const ELEM: usize = 4;
        self.check_table_range(base_off, n, ELEM);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let lo_byte = base_off + lo * ELEM;
            let last_byte = base_off + hi * ELEM - 1;
            if (lo_byte >> BLOCK_SHIFT) == (last_byte >> BLOCK_SHIFT) {
                let block_idx = (lo_byte as u64) >> BLOCK_SHIFT;
                let start_in_blk = lo_byte & (BLOCK_SIZE - 1);
                let end_in_blk = (last_byte & (BLOCK_SIZE - 1)) + 1;
                return self
                    .with_block(block_idx, |blk| {
                        if end_in_blk > blk.len() {
                            return Err(BlockError::Io);
                        }
                        let chunks = blk[start_in_blk..end_in_blk].as_chunks::<4>().0;
                        let r = chunks.binary_search_by_key(&target, |&c| u32::from_le_bytes([c[0], c[1], c[2], 0]));
                        Ok(match r {
                            Ok(i) => Ok((lo + i, chunks[i][3])),
                            Err(i) => Err(lo + i),
                        })
                    })
                    .and_then(|r| r)
                    .unwrap_or_else(|_| panic!("{IO_PANIC_MSG}"));
            }
            let mid = lo + (hi - lo) / 2;
            let packed = self.read_u32_le(base_off + mid * ELEM);
            let key = packed & 0x00FF_FFFF;
            match key.cmp(&target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok((mid, (packed >> 24) as u8)),
            }
        }
        Err(lo)
    }

    /// Binary search over `n` sorted little-endian `u64` values at `base_off`.
    pub(crate) fn binary_search_u64_le(&self, base_off: usize, n: usize, target: u64) -> Result<usize, usize> {
        const ELEM: usize = 8;
        self.check_table_range(base_off, n, ELEM);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let lo_byte = base_off + lo * ELEM;
            let last_byte = base_off + hi * ELEM - 1;
            if (lo_byte >> BLOCK_SHIFT) == (last_byte >> BLOCK_SHIFT) {
                let block_idx = (lo_byte as u64) >> BLOCK_SHIFT;
                let start_in_blk = lo_byte & (BLOCK_SIZE - 1);
                let end_in_blk = (last_byte & (BLOCK_SIZE - 1)) + 1;
                return self
                    .with_block(block_idx, |blk| {
                        if end_in_blk > blk.len() {
                            return Err(BlockError::Io);
                        }
                        let chunks = blk[start_in_blk..end_in_blk].as_chunks::<8>().0;
                        let r = chunks.binary_search_by_key(&target, |&c| u64::from_le_bytes(c));
                        Ok(match r {
                            Ok(i) => Ok(lo + i),
                            Err(i) => Err(lo + i),
                        })
                    })
                    .and_then(|r| r)
                    .unwrap_or_else(|_| panic!("{IO_PANIC_MSG}"));
            }
            let mid = lo + (hi - lo) / 2;
            match self.read_u64_le(base_off + mid * ELEM).cmp(&target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    /// Streams `0..self.len` directly from the underlying file using positioned reads into a
    /// heap-allocated 64 KiB buffer, computing SHA-256 without touching `BlockCache`.
    pub(crate) fn stream_sha256_hex(&self) -> Result<String, BlockError> {
        let mut hasher = crate::eval::Sha256::new();
        if let Src::Map(m) = &self.src {
            hasher.update(m);
            return Ok(hasher.finish_hex());
        }
        let mut buf = vec![0u8; 65_536];
        let mut off = 0usize;
        while off < self.len {
            let take = (self.len - off).min(buf.len());
            self.try_read_direct_exact_at(off, &mut buf[..take])?;
            hasher.update(&buf[..take]);
            off += take;
        }
        Ok(hasher.finish_hex())
    }
}

/// Copies of whole 4 KiB blocks kept by one scan or one job (PERKEY-LOOKUP-1 §1.2), so a scan that reads many small values from a few
/// blocks asks the shared cache once per block instead of once per value. Filled only through `try_read_exact_at` (a copy-out; no block
/// borrowed outside this module, `with_block` stays private), any block in any slot (a handful of slots, searched in turn: a few sequential
/// runs read side by side never evict each other), the slot filled longest ago replaced first, dropped with its owner: the bytes are the
/// cache's bytes, so a read here returns exactly what `BlockFile::read_exact_at` returns, and fails closed the same way.
pub(crate) struct LocalBlocks {
    /// (file id, block index) of each slot; `u64::MAX` file id: empty.
    tags: Vec<(u64, u64)>,
    data: Vec<u8>,
    /// The slot the next miss fills.
    next: usize,
    /// The slot of the last hit or fill, tried first.
    last: usize,
}

impl LocalBlocks {
    /// `slots` blocks of 4 KiB each, allocated together on the first fill.
    pub(crate) fn new(slots: usize) -> LocalBlocks {
        assert!(slots > 0);
        LocalBlocks { tags: vec![(u64::MAX, 0); slots], data: Vec::new(), next: 0, last: 0 }
    }

    /// `BlockFile::read_exact_at` through the copies: same bounds, same panic.
    pub(crate) fn read_exact_at(&mut self, f: &BlockFile, off: usize, dst: &mut [u8]) {
        let end = off.checked_add(dst.len()).unwrap_or_else(|| panic!("{IO_PANIC_MSG}"));
        if end > f.len {
            panic!("{IO_PANIC_MSG}");
        }
        // Speed first: the mapping is already the whole file; a local copy of a block would only add a copy.
        if let Some(m) = f.mapped_slice() {
            dst.copy_from_slice(&m[off..end]);
            return;
        }
        let mut pos = off;
        let mut written = 0usize;
        while written < dst.len() {
            let blk = (pos >> BLOCK_SHIFT) as u64;
            let in_blk = pos & (BLOCK_SIZE - 1);
            let take = (BLOCK_SIZE - in_blk).min(dst.len() - written);
            let s = self.slot(f, blk);
            dst[written..written + take].copy_from_slice(&self.data[s * BLOCK_SIZE + in_blk..s * BLOCK_SIZE + in_blk + take]);
            pos += take;
            written += take;
        }
    }

    #[inline]
    pub(crate) fn read_array<const N: usize>(&mut self, f: &BlockFile, off: usize) -> [u8; N] {
        let mut b = [0u8; N];
        self.read_exact_at(f, off, &mut b);
        b
    }

    #[inline]
    pub(crate) fn read_u32_le(&mut self, f: &BlockFile, off: usize) -> u32 {
        u32::from_le_bytes(self.read_array::<4>(f, off))
    }

    /// The slot holding block `blk` of `f`, filled from the shared cache on a miss (one cache lookup).
    #[inline]
    fn slot(&mut self, f: &BlockFile, blk: u64) -> usize {
        let tag = (f.file_id, blk);
        if self.tags[self.last] == tag {
            return self.last;
        }
        if let Some(s) = self.tags.iter().position(|&t| t == tag) {
            self.last = s;
            return s;
        }
        let n = self.tags.len();
        if self.data.is_empty() {
            self.data = vec![0u8; n * BLOCK_SIZE];
        }
        let s = self.next;
        self.next = (s + 1) % n;
        self.tags[s] = (u64::MAX, 0);
        let block_off = blk as usize * BLOCK_SIZE;
        let valid = (f.len - block_off).min(BLOCK_SIZE);
        if f.try_read_exact_at(block_off, &mut self.data[s * BLOCK_SIZE..s * BLOCK_SIZE + valid]).is_err() {
            panic!("{IO_PANIC_MSG}");
        }
        self.tags[s] = tag;
        self.last = s;
        s
    }
}

/// Helper for computing the sub-range of fixed-width fence entries strictly inside `(sub_lo, sub_hi)`.
/// Returns `None` when the entire `[sub_lo, sub_hi)` fits in a single record-start page (`p_lo == p_hi`),
/// or `Some((g_lo, g_end))` where every fence `g` in `g_lo..g_end` satisfies `sub_lo < page_start_idx[g] < sub_hi`.
#[inline]
fn fixed_fence_window(
    base_off: usize,
    elem_size: usize,
    first_page: u64,
    fence_len: usize,
    sub_lo: usize,
    sub_hi: usize,
) -> Option<(usize, usize)> {
    debug_assert!(sub_lo < sub_hi);
    let lo_byte = base_off + sub_lo * elem_size;
    let last_start = base_off + (sub_hi - 1) * elem_size;
    let p_lo = (lo_byte as u64) >> BLOCK_SHIFT;
    let p_hi = (last_start as u64) >> BLOCK_SHIFT;
    if p_lo == p_hi || fence_len == 0 {
        return None;
    }
    let g_lo = (p_lo.saturating_sub(first_page) as usize).saturating_add(1);
    let g_end = (p_hi.saturating_sub(first_page) as usize)
        .saturating_add(1)
        .min(fence_len);
    (g_lo < g_end).then_some((g_lo, g_end))
}

/// Every-4-KiB-page fence index over sorted little-endian `u32` records (4 B, or wider records keyed by leading `u32` such as 12 B `SEC_C`).
/// Invariants: arbitrary `base_off` and `elem_size` (no alignment assumption); `page_start_idx[g]` is the first record `i` with
/// `base_off + i * elem_size >= ((first_page + g) << 12)`; `g == 0` is always index `0`.
pub(crate) struct FenceU32 {
    base_off: usize,
    count: usize,
    elem_size: usize,
    first_page: u64,
    page_start_idx: Box<[u32]>,
    page_start_key: Box<[u32]>,
}

pub(crate) struct FenceU32Builder {
    base_off: usize,
    elem_size: usize,
    first_page: u64,
    page_start_idx: Vec<u32>,
    page_start_key: Vec<u32>,
    valid: bool,
}

impl FenceU32Builder {
    pub(crate) fn new(base_off: usize, elem_size: usize) -> Self {
        Self {
            base_off,
            elem_size,
            first_page: (base_off as u64) >> BLOCK_SHIFT,
            page_start_idx: Vec::new(),
            page_start_key: Vec::new(),
            valid: elem_size >= 4 && elem_size <= BLOCK_SIZE,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, key: u32) {
        if !self.valid {
            return;
        }
        let Some(off) = i.checked_mul(self.elem_size).and_then(|d| self.base_off.checked_add(d)) else {
            self.valid = false;
            return;
        };
        let page = (off as u64) >> BLOCK_SHIFT;
        let g = (page - self.first_page) as usize;
        if g >= self.page_start_idx.len() {
            if g != self.page_start_idx.len() {
                self.valid = false;
                return;
            }
            let Ok(idx) = u32::try_from(i) else {
                self.valid = false;
                return;
            };
            self.page_start_idx.push(idx);
            self.page_start_key.push(key);
        }
    }

    pub(crate) fn finish(self, count: usize) -> Option<FenceU32> {
        if !self.valid {
            return None;
        }
        let bytes = count.checked_mul(self.elem_size)?;
        self.base_off.checked_add(bytes)?;
        Some(FenceU32 {
            base_off: self.base_off,
            count,
            elem_size: self.elem_size,
            first_page: self.first_page,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            page_start_key: self.page_start_key.into_boxed_slice(),
        })
    }
}

impl FenceU32 {
    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.page_start_key.len() * 4
    }

    /// Searches `[0, count)` on a `BlockFile` with 4-byte `u32` elements.
    #[inline]
    pub(crate) fn search(&self, bf: &BlockFile, target: u32) -> Result<usize, usize> {
        self.search_subrange(bf, 0, self.count, target)
    }

    /// Searches `[sub_lo, sub_hi)` returning `Ok(rel)` / `Err(rel)` relative to `sub_lo`.
    /// Equivalent to `bf.binary_search_u32_le(base_off + sub_lo * 4, sub_hi - sub_lo, target)`.
    #[inline]
    pub(crate) fn search_subrange(&self, bf: &BlockFile, sub_lo: usize, sub_hi: usize, target: u32) -> Result<usize, usize> {
        debug_assert_eq!(self.elem_size, 4);
        if sub_lo > sub_hi || sub_hi > self.count {
            panic!("{IO_PANIC_MSG}");
        }
        bf.check_table_range(self.base_off, self.count, 4);
        if sub_lo == sub_hi {
            return Err(0);
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, 4, self.first_page, self.page_start_idx.len(), sub_lo, sub_hi) else {
            return bf.binary_search_u32_le(self.base_off + sub_lo * 4, sub_hi - sub_lo, target);
        };
        debug_assert!(self.page_start_idx[g_lo] as usize > sub_lo && (self.page_start_idx[g_end - 1] as usize) < sub_hi);
        let rel = self.page_start_key[g_lo..g_end].partition_point(|&k| k < target);
        let g = g_lo + rel;
        if g < g_end && self.page_start_key[g] == target {
            return Ok(self.page_start_idx[g] as usize - sub_lo);
        }
        let lo = if rel == 0 { sub_lo } else { self.page_start_idx[g - 1] as usize + 1 }.max(sub_lo);
        let hi = if g == g_end { sub_hi } else { self.page_start_idx[g] as usize }.min(sub_hi);
        if lo >= hi {
            return Err(lo - sub_lo);
        }
        match bf.binary_search_u32_le(self.base_off + lo * 4, hi - lo, target) {
            Ok(i) => Ok(lo - sub_lo + i),
            Err(i) => Err(lo - sub_lo + i),
        }
    }

    /// Where a walk from `sub_lo` to the first element `>= target` of `[sub_lo, sub_hi)` can start reading: every element before that index is
    /// below `target`, and the element looked for is in the page of the index or begins the next one.
    #[inline]
    pub(crate) fn walk_from(&self, sub_lo: usize, sub_hi: usize, target: u32) -> usize {
        walk_from(self.base_off, self.first_page, &self.page_start_idx, &self.page_start_key, sub_lo, sub_hi, target)
    }

    /// Narrows a search over `[0, count)` for wider records (e.g. 12 B `SEC_C`) keyed by leading `u32`.
    /// Returns `Ok(idx)` on an exact fence hit (0 locks), or `Err((lo, hi))` covering at most one record-start page.
    #[inline]
    pub(crate) fn narrow(&self, target: u32) -> Result<usize, (usize, usize)> {
        if self.count == 0 {
            return Err((0, 0));
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, self.elem_size, self.first_page, self.page_start_idx.len(), 0, self.count) else {
            return Err((0, self.count));
        };
        let rel = self.page_start_key[g_lo..g_end].partition_point(|&k| k < target);
        let g = g_lo + rel;
        if g < g_end && self.page_start_key[g] == target {
            return Ok(self.page_start_idx[g] as usize);
        }
        let lo = if rel == 0 { 0 } else { self.page_start_idx[g - 1] as usize + 1 };
        let hi = if g == g_end { self.count } else { self.page_start_idx[g] as usize };
        Err((lo, hi))
    }
}

/// Every-4-KiB-page fence index over sorted little-endian `u64` records (8 B).
pub(crate) struct FenceU64 {
    base_off: usize,
    count: usize,
    first_page: u64,
    page_start_idx: Box<[u32]>,
    page_start_key: Box<[u64]>,
}

pub(crate) struct FenceU64Builder {
    base_off: usize,
    first_page: u64,
    page_start_idx: Vec<u32>,
    page_start_key: Vec<u64>,
    valid: bool,
}

impl FenceU64Builder {
    pub(crate) fn new(base_off: usize) -> Self {
        Self {
            base_off,
            first_page: (base_off as u64) >> BLOCK_SHIFT,
            page_start_idx: Vec::new(),
            page_start_key: Vec::new(),
            valid: true,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, key: u64) {
        if !self.valid {
            return;
        }
        let Some(off) = i.checked_mul(8).and_then(|d| self.base_off.checked_add(d)) else {
            self.valid = false;
            return;
        };
        let page = (off as u64) >> BLOCK_SHIFT;
        let g = (page - self.first_page) as usize;
        if g >= self.page_start_idx.len() {
            if g != self.page_start_idx.len() {
                self.valid = false;
                return;
            }
            let Ok(idx) = u32::try_from(i) else {
                self.valid = false;
                return;
            };
            self.page_start_idx.push(idx);
            self.page_start_key.push(key);
        }
    }

    pub(crate) fn finish(self, count: usize) -> Option<FenceU64> {
        if !self.valid {
            return None;
        }
        let bytes = count.checked_mul(8)?;
        self.base_off.checked_add(bytes)?;
        Some(FenceU64 {
            base_off: self.base_off,
            count,
            first_page: self.first_page,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            page_start_key: self.page_start_key.into_boxed_slice(),
        })
    }
}

impl FenceU64 {
    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.page_start_key.len() * 8
    }

    #[inline]
    pub(crate) fn search(&self, bf: &BlockFile, target: u64) -> Result<usize, usize> {
        self.search_subrange(bf, 0, self.count, target)
    }

    #[inline]
    pub(crate) fn search_subrange(&self, bf: &BlockFile, sub_lo: usize, sub_hi: usize, target: u64) -> Result<usize, usize> {
        if sub_lo > sub_hi || sub_hi > self.count {
            panic!("{IO_PANIC_MSG}");
        }
        bf.check_table_range(self.base_off, self.count, 8);
        if sub_lo == sub_hi {
            return Err(0);
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, 8, self.first_page, self.page_start_idx.len(), sub_lo, sub_hi) else {
            return bf.binary_search_u64_le(self.base_off + sub_lo * 8, sub_hi - sub_lo, target);
        };
        debug_assert!(self.page_start_idx[g_lo] as usize > sub_lo && (self.page_start_idx[g_end - 1] as usize) < sub_hi);
        let rel = self.page_start_key[g_lo..g_end].partition_point(|&k| k < target);
        let g = g_lo + rel;
        if g < g_end && self.page_start_key[g] == target {
            return Ok(self.page_start_idx[g] as usize - sub_lo);
        }
        let lo = if rel == 0 { sub_lo } else { self.page_start_idx[g - 1] as usize + 1 }.max(sub_lo);
        let hi = if g == g_end { sub_hi } else { self.page_start_idx[g] as usize }.min(sub_hi);
        if lo >= hi {
            return Err(lo - sub_lo);
        }
        match bf.binary_search_u64_le(self.base_off + lo * 8, hi - lo, target) {
            Ok(i) => Ok(lo - sub_lo + i),
            Err(i) => Err(lo - sub_lo + i),
        }
    }
}

/// Every-4-KiB-page fence index over sorted little-endian 24-bit unsigned integers (3 B, frequently straddling 4 KiB pages).
pub(crate) struct FenceU24 {
    base_off: usize,
    count: usize,
    first_page: u64,
    page_start_idx: Box<[u32]>,
    page_start_key: Box<[u32]>,
}

pub(crate) struct FenceU24Builder {
    base_off: usize,
    first_page: u64,
    page_start_idx: Vec<u32>,
    page_start_key: Vec<u32>,
    valid: bool,
}

impl FenceU24Builder {
    pub(crate) fn new(base_off: usize) -> Self {
        Self {
            base_off,
            first_page: (base_off as u64) >> BLOCK_SHIFT,
            page_start_idx: Vec::new(),
            page_start_key: Vec::new(),
            valid: true,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, key: u32) {
        if !self.valid {
            return;
        }
        let Some(off) = i.checked_mul(3).and_then(|d| self.base_off.checked_add(d)) else {
            self.valid = false;
            return;
        };
        let page = (off as u64) >> BLOCK_SHIFT;
        let g = (page - self.first_page) as usize;
        if g >= self.page_start_idx.len() {
            if g != self.page_start_idx.len() {
                self.valid = false;
                return;
            }
            let Ok(idx) = u32::try_from(i) else {
                self.valid = false;
                return;
            };
            self.page_start_idx.push(idx);
            self.page_start_key.push(key & 0x00FF_FFFF);
        }
    }

    pub(crate) fn finish(self, count: usize) -> Option<FenceU24> {
        if !self.valid {
            return None;
        }
        let bytes = count.checked_mul(3)?;
        self.base_off.checked_add(bytes)?;
        Some(FenceU24 {
            base_off: self.base_off,
            count,
            first_page: self.first_page,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            page_start_key: self.page_start_key.into_boxed_slice(),
        })
    }
}

impl FenceU24 {
    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.page_start_key.len() * 4
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn search(&self, bf: &BlockFile, target: u32) -> Result<usize, usize> {
        self.search_subrange(bf, 0, self.count, target)
    }

    #[inline]
    pub(crate) fn search_subrange(&self, bf: &BlockFile, sub_lo: usize, sub_hi: usize, target: u32) -> Result<usize, usize> {
        if sub_lo > sub_hi || sub_hi > self.count {
            panic!("{IO_PANIC_MSG}");
        }
        bf.check_table_range(self.base_off, self.count, 3);
        if sub_lo == sub_hi {
            return Err(0);
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, 3, self.first_page, self.page_start_idx.len(), sub_lo, sub_hi) else {
            return bf.binary_search_u24_le(self.base_off + sub_lo * 3, sub_hi - sub_lo, target);
        };
        debug_assert!(self.page_start_idx[g_lo] as usize > sub_lo && (self.page_start_idx[g_end - 1] as usize) < sub_hi);
        let rel = self.page_start_key[g_lo..g_end].partition_point(|&k| k < target);
        let g = g_lo + rel;
        if g < g_end && self.page_start_key[g] == target {
            return Ok(self.page_start_idx[g] as usize - sub_lo);
        }
        let lo = if rel == 0 { sub_lo } else { self.page_start_idx[g - 1] as usize + 1 }.max(sub_lo);
        let hi = if g == g_end { sub_hi } else { self.page_start_idx[g] as usize }.min(sub_hi);
        if lo >= hi {
            return Err(lo - sub_lo);
        }
        match bf.binary_search_u24_le(self.base_off + lo * 3, hi - lo, target) {
            Ok(i) => Ok(lo - sub_lo + i),
            Err(i) => Err(lo - sub_lo + i),
        }
    }
}

/// Every-4-KiB-page fence index over packed little-endian `u32` entries (`low24 | (high8 << 24)`), sorted by `low24`.
pub(crate) struct FenceU32Low24 {
    base_off: usize,
    count: usize,
    first_page: u64,
    page_start_idx: Box<[u32]>,
    page_start_key: Box<[u32]>,
    page_start_hi8: Box<[u8]>,
}

pub(crate) struct FenceU32Low24Builder {
    base_off: usize,
    first_page: u64,
    page_start_idx: Vec<u32>,
    page_start_key: Vec<u32>,
    page_start_hi8: Vec<u8>,
    valid: bool,
}

impl FenceU32Low24Builder {
    pub(crate) fn new(base_off: usize) -> Self {
        Self {
            base_off,
            first_page: (base_off as u64) >> BLOCK_SHIFT,
            page_start_idx: Vec::new(),
            page_start_key: Vec::new(),
            page_start_hi8: Vec::new(),
            valid: true,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, packed: u32) {
        if !self.valid {
            return;
        }
        let Some(off) = i.checked_mul(4).and_then(|d| self.base_off.checked_add(d)) else {
            self.valid = false;
            return;
        };
        let page = (off as u64) >> BLOCK_SHIFT;
        let g = (page - self.first_page) as usize;
        if g >= self.page_start_idx.len() {
            if g != self.page_start_idx.len() {
                self.valid = false;
                return;
            }
            let Ok(idx) = u32::try_from(i) else {
                self.valid = false;
                return;
            };
            self.page_start_idx.push(idx);
            self.page_start_key.push(packed & 0x00FF_FFFF);
            self.page_start_hi8.push((packed >> 24) as u8);
        }
    }

    pub(crate) fn finish(self, count: usize) -> Option<FenceU32Low24> {
        if !self.valid {
            return None;
        }
        let bytes = count.checked_mul(4)?;
        self.base_off.checked_add(bytes)?;
        Some(FenceU32Low24 {
            base_off: self.base_off,
            count,
            first_page: self.first_page,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            page_start_key: self.page_start_key.into_boxed_slice(),
            page_start_hi8: self.page_start_hi8.into_boxed_slice(),
        })
    }
}

/// `walk_from` of the two 4-byte fences.
#[inline]
fn walk_from(base_off: usize, first_page: u64, idx: &[u32], key: &[u32], sub_lo: usize, sub_hi: usize, target: u32) -> usize {
    if sub_lo >= sub_hi {
        return sub_lo;
    }
    let Some((g_lo, g_end)) = fixed_fence_window(base_off, 4, first_page, idx.len(), sub_lo, sub_hi) else {
        return sub_lo;
    };
    match key[g_lo..g_end].partition_point(|&k| k < target) {
        0 => sub_lo,
        below => (idx[g_lo + below - 1] as usize + 1).clamp(sub_lo, sub_hi),
    }
}

impl FenceU32Low24 {
    /// `FenceU32::walk_from` on the packed edges.
    #[inline]
    pub(crate) fn walk_from(&self, sub_lo: usize, sub_hi: usize, target: u32) -> usize {
        walk_from(self.base_off, self.first_page, &self.page_start_idx, &self.page_start_key, sub_lo, sub_hi, target)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.page_start_key.len() * 4 + self.page_start_hi8.len()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn search(&self, bf: &BlockFile, target: u32) -> Result<(usize, u8), usize> {
        self.search_subrange(bf, 0, self.count, target)
    }

    #[inline]
    pub(crate) fn search_subrange(&self, bf: &BlockFile, sub_lo: usize, sub_hi: usize, target: u32) -> Result<(usize, u8), usize> {
        if sub_lo > sub_hi || sub_hi > self.count {
            panic!("{IO_PANIC_MSG}");
        }
        bf.check_table_range(self.base_off, self.count, 4);
        if sub_lo == sub_hi {
            return Err(0);
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, 4, self.first_page, self.page_start_idx.len(), sub_lo, sub_hi) else {
            return bf.binary_search_u32_low24_le(self.base_off + sub_lo * 4, sub_hi - sub_lo, target);
        };
        debug_assert!(self.page_start_idx[g_lo] as usize > sub_lo && (self.page_start_idx[g_end - 1] as usize) < sub_hi);
        let rel = self.page_start_key[g_lo..g_end].partition_point(|&k| k < target);
        let g = g_lo + rel;
        if g < g_end && self.page_start_key[g] == target {
            return Ok((self.page_start_idx[g] as usize - sub_lo, self.page_start_hi8[g]));
        }
        let lo = if rel == 0 { sub_lo } else { self.page_start_idx[g - 1] as usize + 1 }.max(sub_lo);
        let hi = if g == g_end { sub_hi } else { self.page_start_idx[g] as usize }.min(sub_hi);
        if lo >= hi {
            return Err(lo - sub_lo);
        }
        match bf.binary_search_u32_low24_le(self.base_off + lo * 4, hi - lo, target) {
            Ok((i, hi8)) => Ok((lo - sub_lo + i, hi8)),
            Err(i) => Err(lo - sub_lo + i),
        }
    }
}

/// Sparse every-4-KiB-page fence index over variable-length UTF-8 byte keys (`Lm` vocab `[2, V)` and `digits` 5 string tables).
/// Stores only pages that actually contain at least one record start, naturally handling >4 KiB records that span empty pages.
/// `key_arena` keeps fence keys resident in RAM so the fence bisection acquires 0 `BlockCache` locks.
pub(crate) struct FenceBytes {
    base_off: usize,
    elem_size: usize,
    page_start_idx: Box<[u32]>,
    page_idx: Box<[u32]>,
    key_arena: Box<[u8]>,
    key_off: Box<[u32]>,
}

pub(crate) struct FenceBytesBuilder {
    base_off: usize,
    elem_size: usize,
    page_start_idx: Vec<u32>,
    page_idx: Vec<u32>,
    key_arena: Vec<u8>,
    key_off: Vec<u32>,
    valid: bool,
}

impl FenceBytesBuilder {
    pub(crate) fn new(base_off: usize, elem_size: usize) -> Self {
        Self {
            base_off,
            elem_size,
            page_start_idx: Vec::new(),
            page_idx: Vec::new(),
            key_arena: Vec::new(),
            key_off: vec![0],
            valid: true,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, start_byte: usize, key: &[u8]) {
        if !self.valid {
            return;
        }
        let Ok(page) = u32::try_from((start_byte as u64) >> BLOCK_SHIFT) else {
            self.valid = false;
            return;
        };
        if self.page_idx.last().copied() == Some(page) {
            return;
        }
        let Ok(idx) = u32::try_from(i) else {
            self.valid = false;
            return;
        };
        let Some(new_end) = self.key_arena.len().checked_add(key.len()).and_then(|e| u32::try_from(e).ok()) else {
            self.valid = false;
            return;
        };
        self.page_start_idx.push(idx);
        self.page_idx.push(page);
        self.key_arena.extend_from_slice(key);
        self.key_off.push(new_end);
    }

    pub(crate) fn finish(self) -> Option<FenceBytes> {
        if !self.valid {
            return None;
        }
        Some(FenceBytes {
            base_off: self.base_off,
            elem_size: self.elem_size,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            page_idx: self.page_idx.into_boxed_slice(),
            key_arena: self.key_arena.into_boxed_slice(),
            key_off: self.key_off.into_boxed_slice(),
        })
    }
}

impl FenceBytes {
    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.page_idx.len() * 4 + self.key_arena.len() + self.key_off.len() * 4
    }

    #[inline]
    fn key(&self, g: usize) -> &[u8] {
        let s = self.key_off[g] as usize;
        let e = self.key_off[g + 1] as usize;
        &self.key_arena[s..e]
    }

    /// Searches fence keys in `[g_lo, g_end)` for `target`, returning `Ok(idx)` on an exact hit or
    /// `Err((lo, hi, page))` where `page` is the file 4 KiB page of `page_start_idx[g - 1]` (if any).
    #[inline]
    fn narrow_slice(&self, g_lo: usize, g_end: usize, clamp_lo: usize, clamp_hi: usize, target: &[u8]) -> Result<usize, (usize, usize, Option<u32>)> {
        if g_lo >= g_end {
            return Err((clamp_lo, clamp_hi, None));
        }
        let mut lo_g = g_lo;
        let mut hi_g = g_end;
        while lo_g < hi_g {
            let mid = lo_g + (hi_g - lo_g) / 2;
            match self.key(mid).cmp(target) {
                Ordering::Less => lo_g = mid + 1,
                Ordering::Greater => hi_g = mid,
                Ordering::Equal => return Ok(self.page_start_idx[mid] as usize),
            }
        }
        let lo = if lo_g == g_lo { clamp_lo } else { self.page_start_idx[lo_g - 1] as usize + 1 }.max(clamp_lo);
        let hi = if lo_g == g_end { clamp_hi } else { self.page_start_idx[lo_g] as usize }.min(clamp_hi);
        let page = if lo_g > g_lo { Some(self.page_idx[lo_g - 1]) } else { None };
        Err((lo, hi, page))
    }

    /// Whole-table narrowing over `[full_lo, full_hi)` (e.g. `Lm::word_id` `[2, V)` or `digits` `SEC_D/W/Q/P_OUTER`).
    /// For single-page tables (`page_start_idx.len() == 1`), skips the fence hit check so callers read the
    /// backing page directly (consistent with `fixed_fence_window` and fail-closed on external truncation).
    #[inline]
    pub(crate) fn narrow(&self, full_lo: usize, full_hi: usize, target: &[u8]) -> Result<usize, (usize, usize, Option<u32>)> {
        if full_lo >= full_hi || self.page_start_idx.is_empty() {
            return Err((full_lo, full_hi, None));
        }
        if self.page_start_idx.len() == 1 {
            return Err((full_lo, full_hi, Some(self.page_idx[0])));
        }
        self.narrow_slice(0, self.page_start_idx.len(), full_lo, full_hi, target)
    }

    /// Sub-range narrowing for segmented indirect string tables (`SEC_P_INNER`, Invariant 3 & 6).
    /// Always uses record-table page boundaries (`base_off + i * elem_size`), never arena offsets.
    /// Returns `Ok(idx)` on an exact hit (0 locks), or `Err((lo, hi))` so the caller performs unlocked bisection (SEC-BC-02).
    #[inline]
    pub(crate) fn narrow_subrange(&self, sub_lo: usize, sub_hi: usize, target: &[u8]) -> Result<usize, (usize, usize)> {
        if sub_lo >= sub_hi || self.page_start_idx.is_empty() || self.elem_size == 0 {
            return Err((sub_lo, sub_hi));
        }
        let lo_byte = self.base_off + sub_lo * self.elem_size;
        let last_start = self.base_off + (sub_hi - 1) * self.elem_size;
        let p_lo = (lo_byte as u64) >> BLOCK_SHIFT;
        let p_hi = (last_start as u64) >> BLOCK_SHIFT;
        if p_lo == p_hi {
            return Err((sub_lo, sub_hi));
        }
        let first_page = self.page_idx[0] as u64;
        let g_lo = (p_lo.saturating_sub(first_page) as usize).saturating_add(1);
        let g_end = (p_hi.saturating_sub(first_page) as usize)
            .saturating_add(1)
            .min(self.page_start_idx.len());
        if g_lo >= g_end {
            return Err((sub_lo, sub_hi));
        }
        // Validate strict containment in case of sparse pages.
        let mut s_lo = g_lo;
        while s_lo < g_end && self.page_start_idx[s_lo] as usize <= sub_lo {
            s_lo += 1;
        }
        let mut s_end = g_end;
        while s_end > s_lo && self.page_start_idx[s_end - 1] as usize >= sub_hi {
            s_end -= 1;
        }
        match self.narrow_slice(s_lo, s_end, sub_lo, sub_hi, target) {
            Ok(idx) => Ok(idx),
            Err((lo, hi, _)) => Err((lo, hi)),
        }
    }
}

/// Every-4-KiB-page fence index over variable-length `[u32]` code-point keys (`predidx` `Prefixes`).
/// Keeps fence keys resident in RAM so the fence bisection acquires 0 `BlockCache` locks.
pub(crate) struct FenceU32Slice {
    base_off: usize,
    count: usize,
    elem_size: usize,
    first_page: u64,
    page_start_idx: Box<[u32]>,
    key_arena: Box<[u32]>,
    key_off: Box<[u32]>,
}

pub(crate) struct FenceU32SliceBuilder {
    base_off: usize,
    elem_size: usize,
    first_page: u64,
    page_start_idx: Vec<u32>,
    key_arena: Vec<u32>,
    key_off: Vec<u32>,
    valid: bool,
}

impl FenceU32SliceBuilder {
    pub(crate) fn new(base_off: usize, elem_size: usize) -> Self {
        Self {
            base_off,
            elem_size,
            first_page: (base_off as u64) >> BLOCK_SHIFT,
            page_start_idx: Vec::new(),
            key_arena: Vec::new(),
            key_off: vec![0],
            valid: elem_size > 0 && elem_size <= BLOCK_SIZE,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, i: usize, key: impl Iterator<Item = u32>) {
        if !self.valid {
            return;
        }
        let Some(off) = i.checked_mul(self.elem_size).and_then(|d| self.base_off.checked_add(d)) else {
            self.valid = false;
            return;
        };
        let page = (off as u64) >> BLOCK_SHIFT;
        let g = (page - self.first_page) as usize;
        if g >= self.page_start_idx.len() {
            if g != self.page_start_idx.len() {
                self.valid = false;
                return;
            }
            let Ok(idx) = u32::try_from(i) else {
                self.valid = false;
                return;
            };
            self.page_start_idx.push(idx);
            self.key_arena.extend(key);
            let Ok(end) = u32::try_from(self.key_arena.len()) else {
                self.valid = false;
                return;
            };
            self.key_off.push(end);
        }
    }

    pub(crate) fn finish(self, count: usize) -> Option<FenceU32Slice> {
        if !self.valid {
            return None;
        }
        let bytes = count.checked_mul(self.elem_size)?;
        self.base_off.checked_add(bytes)?;
        Some(FenceU32Slice {
            base_off: self.base_off,
            count,
            elem_size: self.elem_size,
            first_page: self.first_page,
            page_start_idx: self.page_start_idx.into_boxed_slice(),
            key_arena: self.key_arena.into_boxed_slice(),
            key_off: self.key_off.into_boxed_slice(),
        })
    }
}

impl FenceU32Slice {
    #[cfg(test)]
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.page_start_idx.len() * 4 + self.key_arena.len() * 4 + self.key_off.len() * 4
    }

    #[inline]
    fn key(&self, g: usize) -> &[u32] {
        let s = self.key_off[g] as usize;
        let e = self.key_off[g + 1] as usize;
        &self.key_arena[s..e]
    }

    /// Searches fence keys over `[0, count)` in RAM (0 locks).
    /// Returns `Ok(idx)` on exact hit or `Err((lo, hi))` covering at most one record-start page.
    #[inline]
    pub(crate) fn narrow(&self, target: &[u32]) -> Result<usize, (usize, usize)> {
        if self.count == 0 {
            return Err((0, 0));
        }
        let Some((g_lo, g_end)) = fixed_fence_window(self.base_off, self.elem_size, self.first_page, self.page_start_idx.len(), 0, self.count) else {
            return Err((0, self.count));
        };
        let mut lo_g = g_lo;
        let mut hi_g = g_end;
        while lo_g < hi_g {
            let mid = lo_g + (hi_g - lo_g) / 2;
            match self.key(mid).cmp(target) {
                Ordering::Less => lo_g = mid + 1,
                Ordering::Greater => hi_g = mid,
                Ordering::Equal => return Ok(self.page_start_idx[mid] as usize),
            }
        }
        let lo = if lo_g == g_lo { 0 } else { self.page_start_idx[lo_g - 1] as usize + 1 };
        let hi = if lo_g == g_end { self.count } else { self.page_start_idx[lo_g] as usize };
        Err((lo, hi))
    }
}

/// Result of in-block vocab bisection (`BlockFile::search_vocab_with_voff_block`).
pub(crate) enum VocabSearchStep {
    Found(usize),
    NotFound,
    /// `mid` crossed out of `vbuf`; caller must release the `voff` lock and compare `[start, end)` unlocked.
    Straddle { mid: usize, start: usize, end: usize },
}

impl BlockFile {
    /// Bisects `[lo, hi)` using a single `with_block` lock on the `voff` page containing `lo..=hi`,
    /// comparing in-page words straight out of the unlocked stack buffer `vbuf` (SEC-BC-02: nesting <= 1).
    /// Returns `None` if `voff[lo..=hi]` spans more than one 4 KiB block (caller handles multi-page `voff`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search_vocab_with_voff_block(
        &self,
        voff_off: usize,
        raw_len: usize,
        mut lo: usize,
        mut hi: usize,
        vbuf: &[u8],
        page_start: usize,
        voff_add: usize,
        start_prefix: usize,
        target: &[u8],
    ) -> Option<(VocabSearchStep, usize, usize)> {
        if lo >= hi {
            return Some((VocabSearchStep::NotFound, lo, hi));
        }
        let first_byte = voff_off.checked_add(lo.checked_mul(4)?)?;
        let last_end = voff_off.checked_add(hi.checked_add(1)?.checked_mul(4)?)?.checked_sub(1)?;
        let blk = (first_byte as u64) >> BLOCK_SHIFT;
        if blk != ((last_end as u64) >> BLOCK_SHIFT) {
            return None;
        }
        let page_base = (blk as usize) << BLOCK_SHIFT;
        let res = self.with_block(blk, |vblk| {
            let mut step = VocabSearchStep::NotFound;
            while lo < hi {
                // Lower midpoint avoids probing the page-tail word `hi - 1` (the only entry that can
                // straddle past `vbuf`) while searching non-straddling entries in `[lo, hi - 1)`.
                let mid = lo + (hi - lo - 1) / 2;
                let off_in_blk = (voff_off + mid * 4) - page_base;
                if off_in_blk + 8 > vblk.len() {
                    return Err(BlockError::Io);
                }
                let v0 = u32::from_le_bytes([vblk[off_in_blk], vblk[off_in_blk + 1], vblk[off_in_blk + 2], vblk[off_in_blk + 3]]) as usize;
                let v1 = u32::from_le_bytes([vblk[off_in_blk + 4], vblk[off_in_blk + 5], vblk[off_in_blk + 6], vblk[off_in_blk + 7]]) as usize;
                let Some(s) = voff_add.checked_add(v0).and_then(|x| x.checked_add(start_prefix)) else {
                    return Err(BlockError::Io);
                };
                let Some(e) = voff_add.checked_add(v1) else {
                    return Err(BlockError::Io);
                };
                if s > e || e > raw_len {
                    return Err(BlockError::Io);
                }
                let page_end = page_start + vbuf.len();
                if s >= page_start && e <= page_end {
                    match vbuf[s - page_start..e - page_start].cmp(target) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => {
                            step = VocabSearchStep::Found(mid);
                            break;
                        }
                    }
                } else if s >= page_start && s < page_end && e > page_end {
                    let head = &vbuf[s - page_start..];
                    let cmp_head = head.len().min(target.len());
                    match head[..cmp_head].cmp(&target[..cmp_head]) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal if target.len() <= head.len() => hi = mid,
                        Ordering::Equal => {
                            step = VocabSearchStep::Straddle { mid, start: s, end: e };
                            break;
                        }
                    }
                } else {
                    step = VocabSearchStep::Straddle { mid, start: s, end: e };
                    break;
                }
            }
            Ok((step, lo, hi))
        });
        match res {
            Ok(Ok(v)) => Some(v),
            _ => panic!("{IO_PANIC_MSG}"),
        }
    }

    /// Reads the `voff` entries `lo..=hi` when they span exactly two 4 KiB blocks and bisects `[lo, hi)`
    /// in at most 2 sequential `with_block` locks (1 for `voff_p1` including boundary, 1 for `voff_p0`),
    /// strictly satisfying SEC-BC-02 (nesting <= 1) and zero heap allocation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search_vocab_with_voff_two_blocks(
        &self,
        voff_off: usize,
        raw_len: usize,
        lo: usize,
        hi: usize,
        vbuf: &[u8],
        page_start: usize,
        voff_add: usize,
        start_prefix: usize,
        target: &[u8],
    ) -> Option<(VocabSearchStep, usize, usize)> {
        if lo >= hi || (voff_off & 3) != 0 {
            return None;
        }
        let first_byte = voff_off.checked_add(lo.checked_mul(4)?)?;
        let last_end = voff_off.checked_add(hi.checked_add(1)?.checked_mul(4)?)?.checked_sub(1)?;
        let p0 = (first_byte as u64) >> BLOCK_SHIFT;
        let p1 = (last_end as u64) >> BLOCK_SHIFT;
        if p1 != p0 + 1 {
            return None;
        }
        // `split` is the first voff index starting on block `p1`. Because `voff_off % 4 == 0`,
        // every `voff` entry lies completely within its own block.
        let p1_byte = (p1 as usize) << BLOCK_SHIFT;
        let split = (p1_byte - voff_off) / 4;
        if split <= lo || split > hi {
            return None;
        }
        let page_end = page_start + vbuf.len();

        // Lock #1: read `voff[split]` from `p1`. If `split < hi`, test `word(split)` first:
        // - `>` target => fall through to `p0` on `[lo, split)` using `v_split`.
        // - `==` target => found `split`.
        // - `<` target => bisect `[split + 1, hi)` entirely within `p1`.
        let r1 = self.with_block(p1, |b1| {
            if b1.len() < 4 {
                return Err(BlockError::Io);
            }
            let v_split = u32::from_le_bytes([b1[0], b1[1], b1[2], b1[3]]) as usize;
            if split == hi {
                return Ok((v_split, None));
            }
            if b1.len() < 8 {
                return Err(BlockError::Io);
            }
            let v_split_next = u32::from_le_bytes([b1[4], b1[5], b1[6], b1[7]]) as usize;
            let Some(s0) = voff_add.checked_add(v_split).and_then(|x| x.checked_add(start_prefix)) else {
                return Err(BlockError::Io);
            };
            let Some(e0) = voff_add.checked_add(v_split_next) else {
                return Err(BlockError::Io);
            };
            if s0 > e0 || e0 > raw_len {
                return Err(BlockError::Io);
            }
            if s0 >= page_start && e0 <= page_end {
                match vbuf[s0 - page_start..e0 - page_start].cmp(target) {
                    Ordering::Equal => return Ok((v_split, Some((VocabSearchStep::Found(split), split, split)))),
                    Ordering::Greater => return Ok((v_split, None)),
                    Ordering::Less => {}
                }
            } else if s0 >= page_start && s0 < page_end && e0 > page_end {
                let head = &vbuf[s0 - page_start..];
                let cmp_head = head.len().min(target.len());
                match head[..cmp_head].cmp(&target[..cmp_head]) {
                    Ordering::Greater => return Ok((v_split, None)),
                    Ordering::Equal if target.len() <= head.len() => return Ok((v_split, None)),
                    Ordering::Less => {}
                    Ordering::Equal => {
                        return Ok((v_split, Some((VocabSearchStep::Straddle { mid: split, start: s0, end: e0 }, lo, hi))));
                    }
                }
            } else {
                return Ok((v_split, Some((VocabSearchStep::Straddle { mid: split, start: s0, end: e0 }, lo, hi))));
            }
            let (mut l, mut h) = (split + 1, hi);
            while l < h {
                let mid = l + (h - l - 1) / 2;
                let off_in = (voff_off + mid * 4) - p1_byte;
                if off_in + 8 > b1.len() {
                    return Err(BlockError::Io);
                }
                let v0 = u32::from_le_bytes([b1[off_in], b1[off_in + 1], b1[off_in + 2], b1[off_in + 3]]) as usize;
                let v1 = u32::from_le_bytes([b1[off_in + 4], b1[off_in + 5], b1[off_in + 6], b1[off_in + 7]]) as usize;
                let Some(s) = voff_add.checked_add(v0).and_then(|x| x.checked_add(start_prefix)) else {
                    return Err(BlockError::Io);
                };
                let Some(e) = voff_add.checked_add(v1) else {
                    return Err(BlockError::Io);
                };
                if s > e || e > raw_len {
                    return Err(BlockError::Io);
                }
                if s >= page_start && e <= page_end {
                    match vbuf[s - page_start..e - page_start].cmp(target) {
                        Ordering::Less => l = mid + 1,
                        Ordering::Greater => h = mid,
                        Ordering::Equal => return Ok((v_split, Some((VocabSearchStep::Found(mid), mid, mid)))),
                    }
                } else if s >= page_start && s < page_end && e > page_end {
                    let head = &vbuf[s - page_start..];
                    let cmp_head = head.len().min(target.len());
                    match head[..cmp_head].cmp(&target[..cmp_head]) {
                        Ordering::Less => l = mid + 1,
                        Ordering::Greater => h = mid,
                        Ordering::Equal if target.len() <= head.len() => h = mid,
                        Ordering::Equal => {
                            return Ok((v_split, Some((VocabSearchStep::Straddle { mid, start: s, end: e }, l, h))));
                        }
                    }
                } else {
                    return Ok((v_split, Some((VocabSearchStep::Straddle { mid, start: s, end: e }, l, h))));
                }
            }
            Ok((v_split, Some((VocabSearchStep::NotFound, l, h))))
        });
        let (v_split, p1_done) = match r1 {
            Ok(Ok(x)) => x,
            _ => panic!("{IO_PANIC_MSG}"),
        };
        if let Some(done) = p1_done {
            return Some(done);
        }

        // Lock #2: bisect `[lo, split)` in `p0`, using `v_split` as `voff[split]`.
        let p0_byte = (p0 as usize) << BLOCK_SHIFT;
        let r0 = self.with_block(p0, |b0| {
            let (mut l, mut h) = (lo, split);
            while l < h {
                let mid = l + (h - l - 1) / 2;
                let off_in = (voff_off + mid * 4) - p0_byte;
                if off_in + 4 > b0.len() {
                    return Err(BlockError::Io);
                }
                let v0 = u32::from_le_bytes([b0[off_in], b0[off_in + 1], b0[off_in + 2], b0[off_in + 3]]) as usize;
                let v1 = if mid + 1 == split {
                    v_split
                } else {
                    if off_in + 8 > b0.len() {
                        return Err(BlockError::Io);
                    }
                    u32::from_le_bytes([b0[off_in + 4], b0[off_in + 5], b0[off_in + 6], b0[off_in + 7]]) as usize
                };
                let Some(s) = voff_add.checked_add(v0).and_then(|x| x.checked_add(start_prefix)) else {
                    return Err(BlockError::Io);
                };
                let Some(e) = voff_add.checked_add(v1) else {
                    return Err(BlockError::Io);
                };
                if s > e || e > raw_len {
                    return Err(BlockError::Io);
                }
                if s >= page_start && e <= page_end {
                    match vbuf[s - page_start..e - page_start].cmp(target) {
                        Ordering::Less => l = mid + 1,
                        Ordering::Greater => h = mid,
                        Ordering::Equal => return Ok((VocabSearchStep::Found(mid), l, h)),
                    }
                } else if s >= page_start && s < page_end && e > page_end {
                    let head = &vbuf[s - page_start..];
                    let cmp_head = head.len().min(target.len());
                    match head[..cmp_head].cmp(&target[..cmp_head]) {
                        Ordering::Less => l = mid + 1,
                        Ordering::Greater => h = mid,
                        Ordering::Equal if target.len() <= head.len() => h = mid,
                        Ordering::Equal => {
                            return Ok((VocabSearchStep::Straddle { mid, start: s, end: e }, l, h));
                        }
                    }
                } else {
                    return Ok((VocabSearchStep::Straddle { mid, start: s, end: e }, l, h));
                }
            }
            Ok((VocabSearchStep::NotFound, l, h))
        });
        match r0 {
            Ok(Ok(x)) => Some(x),
            _ => panic!("{IO_PANIC_MSG}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("shanjie-bc-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open_block_file(path: &std::path::Path) -> BlockFile {
        let (f, len) = crate::mmap::open_regular_file(path, None).unwrap();
        BlockFile::from_open_file(Arc::new(f), len)
    }

    /// PERKEY-LOOKUP-1 §3.1: reads through `LocalBlocks` are the cache's reads, byte for byte, across blocks and the tail, with as few slots
    /// as one (every fill evicts) and more slots than blocks, two files side by side in one set of copies; out of bounds panics like the cache.
    #[test]
    fn local_blocks_read_what_the_cache_reads() {
        let dir = temp_dir("local");
        let len = BLOCK_SIZE * 3 + 137;
        let (pa, pb) = (dir.join("a.bin"), dir.join("b.bin"));
        let payload = |salt: usize| -> Vec<u8> { (0..len).map(|i| ((i.wrapping_mul(131 + salt)) ^ (i >> 5) ^ 0x5A) as u8).collect() };
        std::fs::write(&pa, payload(0)).unwrap();
        std::fs::write(&pb, payload(7)).unwrap();
        let (fa, fb) = (open_block_file(&pa), open_block_file(&pb));
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for slots in [1usize, 2, 3, 16] {
            let mut lb = LocalBlocks::new(slots);
            for k in 0..4000 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let f = if k % 3 == 0 { &fb } else { &fa };
                let n = ((x >> 33) as usize) % (2 * BLOCK_SIZE + 20);
                let off = ((x >> 11) as usize) % (len - n + 1);
                let (mut want, mut got) = (vec![0u8; n], vec![0u8; n]);
                f.read_exact_at(off, &mut want);
                lb.read_exact_at(f, off, &mut got);
                assert_eq!(got, want, "slots {slots} off {off} len {n}");
            }
            assert_eq!(lb.read_u32_le(&fa, len - 4), u32::from_le_bytes(payload(0)[len - 4..].try_into().unwrap()));
            assert_eq!(lb.read_array::<5>(&fb, BLOCK_SIZE - 2), <[u8; 5]>::try_from(&payload(7)[BLOCK_SIZE - 2..BLOCK_SIZE + 3]).unwrap());
            for (off, n) in [(len - 3, 4usize), (len, 1), (usize::MAX - 1, 4)] {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut lb = LocalBlocks::new(slots);
                    let mut d = vec![0u8; n];
                    lb.read_exact_at(&fa, off, &mut d);
                }));
                assert!(r.is_err(), "out of bounds read off {off} len {n} must panic");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_block_tail_overflow_and_empty_reads() {
        let dir = temp_dir("bounds");
        let path = dir.join("payload.bin");
        // 3 full blocks + 137-byte tail.
        let len = BLOCK_SIZE * 3 + 137;
        let payload: Vec<u8> = (0..len).map(|i| ((i.wrapping_mul(131)) ^ (i >> 5) ^ 0x5A) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let bf = open_block_file(&path);
        assert_eq!(bf.len(), len);

        // Straddling 4096 boundary.
        let mut buf = [0u8; 16];
        bf.try_read_exact_at(BLOCK_SIZE - 8, &mut buf).unwrap();
        assert_eq!(&buf, &payload[BLOCK_SIZE - 8..BLOCK_SIZE + 8]);

        // Multi-block span covering blocks 0..3 into tail (4046..12338 <= 12425).
        let mut span = vec![0u8; BLOCK_SIZE * 2 + 100];
        bf.try_read_exact_at(BLOCK_SIZE - 50, &mut span).unwrap();
        assert_eq!(&span, &payload[BLOCK_SIZE - 50..BLOCK_SIZE - 50 + span.len()]);

        // Tail block exact end.
        let mut tail = vec![0u8; 137];
        bf.try_read_exact_at(BLOCK_SIZE * 3, &mut tail).unwrap();
        assert_eq!(&tail, &payload[BLOCK_SIZE * 3..]);

        // Empty reads: allowed at off <= len, rejected at off > len.
        assert_eq!(bf.try_read_exact_at(0, &mut []), Ok(()));
        assert_eq!(bf.try_read_exact_at(len, &mut []), Ok(()));
        assert_eq!(bf.try_read_exact_at(len + 1, &mut []), Err(BlockError::Io));
        assert_eq!(bf.try_read_exact_at(usize::MAX, &mut []), Err(BlockError::Io));

        // Overflow & OOB rejection.
        let mut one = [0u8; 1];
        assert_eq!(bf.try_read_exact_at(len, &mut one), Err(BlockError::Io));
        assert_eq!(bf.try_read_exact_at(usize::MAX, &mut one), Err(BlockError::Io));
        let mut two = [0u8; 2];
        assert_eq!(bf.try_read_exact_at(len - 1, &mut two), Err(BlockError::Io));

        // Primitive readers across boundary.
        for off in [BLOCK_SIZE - 1, BLOCK_SIZE - 2, BLOCK_SIZE - 3, BLOCK_SIZE - 4, BLOCK_SIZE - 7] {
            assert_eq!(bf.read_u8(off), payload[off]);
            assert_eq!(bf.read_u16_le(off), u16::from_le_bytes(payload[off..off + 2].try_into().unwrap()));
            assert_eq!(
                bf.read_u24_le(off),
                u32::from_le_bytes([payload[off], payload[off + 1], payload[off + 2], 0])
            );
            assert_eq!(bf.read_u32_le(off), u32::from_le_bytes(payload[off..off + 4].try_into().unwrap()));
            assert_eq!(bf.read_u64_le(off), u64::from_le_bytes(payload[off..off + 8].try_into().unwrap()));
        }

        // cmp_bytes_at across boundary.
        assert_eq!(bf.cmp_bytes_at(BLOCK_SIZE - 10, 20, &payload[BLOCK_SIZE - 10..BLOCK_SIZE + 10]), Ordering::Equal);
        let mut alt = payload[BLOCK_SIZE - 10..BLOCK_SIZE + 10].to_vec();
        alt[15] = alt[15].wrapping_add(1);
        assert_eq!(bf.cmp_bytes_at(BLOCK_SIZE - 10, 20, &alt), payload[BLOCK_SIZE + 5].cmp(&alt[15]));

        // read_chunk sequential copy-out parity.
        let mut collected = Vec::new();
        let mut off = 0usize;
        let mut chunk = [0u8; 1024];
        while off < bf.len() {
            let n = bf.read_chunk(off, &mut chunk);
            assert!(n > 0);
            collected.extend_from_slice(&chunk[..n]);
            off += n;
        }
        assert_eq!(collected, payload);

        drop(bf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn eintr_short_read_and_invalid_return_loop() {
        let src: Vec<u8> = (0..100u8).collect();
        let mut out = vec![0u8; 100];
        let mut step = 0usize;
        // Simulates EINTR interspersed with 7-byte short reads.
        read_exact_loop(10, &mut out, |buf, off| {
            step += 1;
            if step % 3 == 1 {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "eintr"));
            }
            let pos = (off - 10) as usize;
            let n = 7.min(buf.len());
            buf[..n].copy_from_slice(&src[pos..pos + n]);
            Ok(n)
        })
        .unwrap();
        assert_eq!(out, src);

        // Unexpected EOF (n == 0) before completion fails closed.
        let mut out2 = [0u8; 16];
        let mut first = true;
        let res = read_exact_loop(0, &mut out2, |buf, _| {
            if first {
                first = false;
                buf[..4].copy_from_slice(&[1, 2, 3, 4]);
                Ok(4)
            } else {
                Ok(0)
            }
        });
        assert_eq!(res, Err(BlockError::Io));

        // Bogus kernel return n > remaining fails closed.
        let mut out3 = [0u8; 8];
        let res = read_exact_loop(0, &mut out3, |buf, _| Ok(buf.len() + 1));
        assert_eq!(res, Err(BlockError::Io));

        // Non-Interrupted I/O error fails closed.
        let res = read_exact_loop(0, &mut out3, |_, _| Err(std::io::Error::new(std::io::ErrorKind::Other, "boom")));
        assert_eq!(res, Err(BlockError::Io));
    }

    #[test]
    fn binary_search_u24_u32_u64_straddling_4096_boundaries() {
        let dir = temp_dir("bsearch");

        // u24: choose base_off so element `hi - 1` straddles 4095..4097 and interior elements straddle too.
        for base_off in [4090usize, 4091, 4092, 4093, 4094, 4095, 0] {
            for n in [0usize, 1, 2, 3, 4, 17, 1500] {
                let mut data = vec![0xCCu8; base_off];
                let vals: Vec<u32> = (0..n).map(|i| (i as u32) * 3 + 10).collect();
                for &v in &vals {
                    data.extend_from_slice(&v.to_le_bytes()[..3]);
                }
                data.extend_from_slice(&[0xDD; 17]);
                let p = dir.join(format!("u24_{base_off}_{n}.bin"));
                std::fs::write(&p, &data).unwrap();
                let bf = open_block_file(&p);
                for (i, &v) in vals.iter().enumerate() {
                    assert_eq!(bf.binary_search_u24_le(base_off, n, v), Ok(i));
                    assert_eq!(bf.binary_search_u24_le(base_off, n, v - 1), Err(i));
                    assert_eq!(bf.binary_search_u24_le(base_off, n, v + 1), Err(i + 1));
                }
                assert_eq!(bf.binary_search_u24_le(base_off, n, 0), Err(0));
                assert_eq!(bf.binary_search_u24_le(base_off, n, 0x00FF_FFFF), Err(n));
            }
        }

        // u32: unaligned base_off so elements (including last element hi - 1) straddle 4095..4098.
        for base_off in [4089usize, 4093, 4094, 4095, 0] {
            for n in [0usize, 1, 2, 3, 1050] {
                let mut data = vec![0xAAu8; base_off];
                let vals: Vec<u32> = (0..n).map(|i| (i as u32) * 5 + 100).collect();
                for &v in &vals {
                    data.extend_from_slice(&v.to_le_bytes());
                }
                data.extend_from_slice(&[0xBB; 11]);
                let p = dir.join(format!("u32_{base_off}_{n}.bin"));
                std::fs::write(&p, &data).unwrap();
                let bf = open_block_file(&p);
                for (i, &v) in vals.iter().enumerate() {
                    assert_eq!(bf.binary_search_u32_le(base_off, n, v), Ok(i));
                    assert_eq!(bf.binary_search_u32_le(base_off, n, v - 1), Err(i));
                    assert_eq!(bf.binary_search_u32_le(base_off, n, v + 1), Err(i + 1));
                }
                assert_eq!(bf.binary_search_u32_le(base_off, n, 0), Err(0));
            }
        }

        // u64: unaligned base_off so elements (including hi - 1) straddle 4095..4102.
        for base_off in [4085usize, 4089, 4093, 4095, 0] {
            for n in [0usize, 1, 2, 3, 600] {
                let mut data = vec![0x55u8; base_off];
                let vals: Vec<u64> = (0..n).map(|i| (i as u64) * 7 + (1u64 << 40)).collect();
                for &v in &vals {
                    data.extend_from_slice(&v.to_le_bytes());
                }
                data.extend_from_slice(&[0x66; 9]);
                let p = dir.join(format!("u64_{base_off}_{n}.bin"));
                std::fs::write(&p, &data).unwrap();
                let bf = open_block_file(&p);
                for (i, &v) in vals.iter().enumerate() {
                    assert_eq!(bf.binary_search_u64_le(base_off, n, v), Ok(i));
                    assert_eq!(bf.binary_search_u64_le(base_off, n, v - 1), Err(i));
                    assert_eq!(bf.binary_search_u64_le(base_off, n, v + 1), Err(i + 1));
                }
                assert_eq!(bf.binary_search_u64_le(base_off, n, 0), Err(0));
            }
        }

        // u32_low24: aligned and unaligned (% 4 == 0, 1, 2, 3) base_off straddling 4096-byte boundaries.
        for base_off in [4088usize, 4089, 4090, 4091, 4092, 4093, 4094, 4095, 0, 1, 2, 3] {
            for n in [0usize, 1, 2, 3, 17, 1050] {
                let mut data = vec![0x99u8; base_off];
                let pairs: Vec<(u32, u8)> = (0..n)
                    .map(|i| {
                        let key = (i as u32) * 5 + 10;
                        let hi = ((i * 37 + 1) % 255 + 1) as u8; // 1..=255 including 255
                        (key, hi)
                    })
                    .collect();
                for &(k, hi) in &pairs {
                    let packed = k | ((hi as u32) << 24);
                    data.extend_from_slice(&packed.to_le_bytes());
                }
                data.extend_from_slice(&[0x77; 13]);
                let p = dir.join(format!("u32_low24_{base_off}_{n}.bin"));
                std::fs::write(&p, &data).unwrap();
                let bf = open_block_file(&p);
                for (i, &(k, hi)) in pairs.iter().enumerate() {
                    assert_eq!(bf.binary_search_u32_low24_le(base_off, n, k), Ok((i, hi)));
                    assert_eq!(bf.binary_search_u32_low24_le(base_off, n, k - 1), Err(i));
                    assert_eq!(bf.binary_search_u32_low24_le(base_off, n, k + 1), Err(i + 1));
                }
                assert_eq!(bf.binary_search_u32_low24_le(base_off, n, 0), Err(0));
                assert_eq!(bf.binary_search_u32_low24_le(base_off, n, 0x00FF_FFFF), Err(n));
                assert_eq!(bf.binary_search_u32_low24_le(base_off, n, 0x0100_0000), Err(n));
            }
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inflated_len_unexpected_eof_fails_closed_without_publishing_block() {
        let dir = temp_dir("inflated");
        let path = dir.join("short.bin");
        let actual_len = BLOCK_SIZE + 123;
        std::fs::write(&path, vec![0x42u8; actual_len]).unwrap();
        let (f, _) = crate::mmap::open_regular_file(&path, None).unwrap();
        // Deliberately inflate length by 4096 bytes to force unexpected EOF on block 1 and block 2.
        let bf = BlockFile::from_open_file(Arc::new(f), actual_len + BLOCK_SIZE);

        // Block 0 is completely present on disk -> succeeds.
        assert_eq!(bf.read_u8(0), 0x42);

        // Block 1 expects 4096 bytes (since inflated len > 8192), but disk only has 123 bytes -> Err(BlockError::Io).
        let mut buf = [0x99u8; 16];
        assert_eq!(bf.try_read_exact_at(BLOCK_SIZE, &mut buf), Err(BlockError::Io));
        assert_eq!(buf, [0x99u8; 16], "failed read must not modify caller buffer");

        // Block 1 must NOT have been published into the cache (repeating must still fail closed).
        let key = (bf.file_id, 1u64);
        let h = hash_key(key.0, key.1);
        {
            let g = lock_shard(&global_cache().shards[shard_of(h)].0);
            assert!(g.ht_find(key, h).is_none(), "failed block must never be published into cache");
        }
        assert_eq!(bf.try_read_exact_at(BLOCK_SIZE, &mut buf), Err(BlockError::Io));

        // Block 2 is entirely past actual EOF -> Err(BlockError::Io), also unpublished.
        assert_eq!(bf.try_read_exact_at(BLOCK_SIZE * 2, &mut buf), Err(BlockError::Io));
        let key2 = (bf.file_id, 2u64);
        let h2 = hash_key(key2.0, key2.1);
        {
            let g = lock_shard(&global_cache().shards[shard_of(h2)].0);
            assert!(g.ht_find(key2, h2).is_none(), "past-EOF block must never be published into cache");
        }

        // stream_sha256_hex also fails closed on inflated length.
        assert_eq!(bf.stream_sha256_hex(), Err(BlockError::Io));

        drop(bf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_external_truncation_fails_closed_with_static_pathless_panic() {
        let dir = temp_dir("trunc");
        let path = dir.join("secret_model_name_xyz.bin");
        std::fs::write(&path, vec![0x7Au8; BLOCK_SIZE * 2]).unwrap();
        let bf = open_block_file(&path);
        assert_eq!(bf.read_u8(0), 0x7A);

        // Truncate the underlying file externally, then drop cache to force reload.
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(0).unwrap();
        purge_all();

        let mut buf = [0u8; 4];
        assert_eq!(bf.try_read_exact_at(0, &mut buf), Err(BlockError::Io));

        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bf.read_u32_le(0)));
        let err = panic_res.expect_err("truncated BlockFile primitive read must panic fail-closed");
        let msg = err
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| err.downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("");
        assert_eq!(msg, IO_PANIC_MSG);
        assert!(!msg.contains("secret_model_name_xyz"));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_share_read_rejects_concurrent_write_open() {
        let dir = temp_dir("winshare");
        let path = dir.join("readonly.bin");
        std::fs::write(&path, vec![0x33u8; BLOCK_SIZE]).unwrap();
        let bf = open_block_file(&path);
        assert_eq!(bf.read_u8(0), 0x33);

        // With FILE_SHARE_READ only, opening for writing must be rejected by the OS.
        let write_open = std::fs::OpenOptions::new().write(true).open(&path);
        assert!(write_open.is_err(), "FILE_SHARE_READ must reject concurrent write-open");

        drop(bf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_same_inode_anti_toctou_after_unlink_and_replace() {
        let dir = temp_dir("toctou");
        let path = dir.join("asset.bin");
        let orig = vec![0x11u8; BLOCK_SIZE * 2];
        let replaced = vec![0xEEu8; BLOCK_SIZE * 2];
        std::fs::write(&path, &orig).unwrap();

        let bf = open_block_file(&path);
        assert_eq!(bf.read_u8(0), 0x11);

        // Unlink and recreate the path with completely different content.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &replaced).unwrap();
        purge_all();

        let mut got = vec![0u8; orig.len()];
        bf.read_exact_at(0, &mut got);
        assert_eq!(got, orig, "BlockFile must keep reading the original inode after unlink/replace");

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_stress_with_purge_all() {
        let dir = temp_dir("stress");
        let mut files = Vec::new();
        let mut payloads = Vec::new();
        for fidx in 0..4usize {
            let path = dir.join(format!("f{fidx}.bin"));
            let data: Vec<u8> = (0..(BLOCK_SIZE * 32 + 19))
                .map(|i| ((i.wrapping_mul(31 + fidx * 17)) ^ (fidx * 97) ^ (i >> 4)) as u8)
                .collect();
            std::fs::write(&path, &data).unwrap();
            files.push(open_block_file(&path));
            payloads.push(Arc::new(data));
        }

        let handles: Vec<_> = (0..8usize)
            .map(|tid| {
                let fs = files.clone();
                let ps = payloads.clone();
                std::thread::spawn(move || {
                    for iter in 0..200usize {
                        if tid == 0 && iter % 25 == 0 {
                            purge_all();
                        }
                        let fi = (tid + iter) % fs.len();
                        let off = ((iter * 1009 + tid * 313) % (ps[fi].len() - 32)) as usize;
                        let mut got = [0u8; 32];
                        fs[fi].read_exact_at(off, &mut got);
                        assert_eq!(&got[..], &ps[fi][off..off + 32]);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        drop(files);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shard_poison_recovery_clears_poison_and_restores_hits() {
        // Run in an isolated single-threaded child so concurrent tests cannot clear the poison or
        // purge the cache between our poison injection and assertion.
        if std::env::var_os("SHANJIE_BC_POISON_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "block_cache::tests::shard_poison_recovery_clears_poison_and_restores_hits",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHANJIE_BC_POISON_CHILD", "1")
                .output()
                .expect("spawn isolated poison child");
            assert!(
                out.status.success(),
                "isolated poison recovery child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        let dir = temp_dir("poison");
        let path = dir.join("p.bin");
        let payload: Vec<u8> = (0..BLOCK_SIZE * 4).map(|i| (i & 0xFF) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let bf = open_block_file(&path);

        let target_shard = shard_of(hash_key(bf.file_id, 0));
        let shard_mutex = &global_cache().shards[target_shard].0;

        // Deterministically poison this exact shard once.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = lock_shard(shard_mutex);
            panic!("synthetic shard poison");
        }));
        assert!(shard_mutex.is_poisoned(), "shard mutex should be poisoned before recovery");

        // First read after poison recovers, clears the shard, clears poison, and caches block 0.
        assert_eq!(bf.read_u8(0), payload[0]);
        assert!(!shard_mutex.is_poisoned(), "lock_shard must call clear_poison() to prevent permanent shard-wipe DoS");

        // Second read of block 0 must hit the cache (hits delta >= 1).
        let (hits_before, _) = stats();
        assert_eq!(bf.read_u8(123), payload[123]);
        let (hits_after, _) = stats();
        assert!(
            hits_after > hits_before,
            "second read after poison recovery must record a cache hit (before={hits_before}, after={hits_after})"
        );

        drop(bf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn single_shard_eviction_stress_knuth_r_integrity() {
        let mut shard = Shard::new();
        let file_id = 999_999u64;
        // Find > 10 * SLOTS_PER_SHARD distinct block_idxs that map to shard 0.
        let count = SLOTS_PER_SHARD * 12;
        let mut blk_ids = Vec::with_capacity(count);
        let mut cand = 0u64;
        while blk_ids.len() < count {
            if shard_of(hash_key(file_id, cand)) == 0 {
                blk_ids.push(cand);
            }
            cand += 1;
        }

        let mut buf = [0u8; BLOCK_SIZE];
        for (step, &bidx) in blk_ids.iter().enumerate() {
            let tag = (bidx & 0xFF) as u8;
            buf.fill(tag);
            buf[0..8].copy_from_slice(&bidx.to_le_bytes());
            let key = (file_id, bidx);
            let h = hash_key(key.0, key.1);
            let slot = shard.insert_or_evict(key, h, &buf, BLOCK_SIZE as u16).expect("insert_or_evict slot");
            assert_eq!(shard.ht_find(key, h), Some(slot));

            // Periodically verify full hash-table and slot invariants:
            // 0 duplicate keys, every occupied slot reachable via ht_find, exact byte accuracy.
            if step % 19 == 0 || step + 1 == count {
                let used = shard.used as usize;
                assert!(used <= SLOTS_PER_SHARD);
                let mut seen_keys = HashSet::with_capacity(used);
                let mut ht_count = 0usize;
                for &entry in &shard.ht {
                    if entry != EMPTY {
                        ht_count += 1;
                        assert!((entry as usize) < used);
                    }
                }
                assert_eq!(ht_count, used, "ht occupied count must equal used slot count");
                let slab = shard.data.as_deref().unwrap();
                for s in 0..used {
                    let k = shard.keys[s];
                    assert!(seen_keys.insert(k), "duplicate key {:?} in shard slots", k);
                    assert_eq!(shard.ht_find(k, hash_key(k.0, k.1)), Some(s), "slot {s} unreachable after Knuth R deletion");
                    let off = s * BLOCK_SIZE;
                    assert_eq!(&slab[off..off + 8], &k.1.to_le_bytes(), "corrupted slab bytes in slot {s}");
                }
            }
        }
        assert_eq!(shard.used as usize, SLOTS_PER_SHARD);
    }

    #[test]
    fn streaming_sha256_parity_and_zero_cache_pollution() {
        let dir = temp_dir("sha256");
        // Test exact 64K multiple, partial tail, and multi-MiB.
        for &(tag, len) in &[
            ("exact64k", 65_536usize),
            ("partial_tail", 65_536 * 2 + 1234),
            ("multi_mib", (2 << 20) + 777),
        ] {
            let path = dir.join(format!("{tag}.bin"));
            let data: Vec<u8> = (0..len).map(|i| ((i.wrapping_mul(173)) ^ (i >> 8) ^ 0x3C) as u8).collect();
            let want = crate::eval::sha256_hex(&data);
            std::fs::write(&path, &data).unwrap();
            let bf = open_block_file(&path);

            // Also verify eval::Sha256 directly with odd chunk sizes.
            let mut s = crate::eval::Sha256::new();
            for chunk in data.chunks(37) {
                s.update(chunk);
            }
            assert_eq!(s.finish_hex(), want, "eval::Sha256 chunked parity failed for {tag}");

            // Verify stream_sha256_hex parity and zero BlockCache pollution (this file_id must not appear in any shard).
            let got = bf.stream_sha256_hex().unwrap();
            assert_eq!(got, want, "BlockFile::stream_sha256_hex parity failed for {tag}");
            if let Some(cache) = CACHE.get() {
                for shard in &cache.shards {
                    let g = lock_shard(&shard.0);
                    for s in 0..g.used as usize {
                        assert_ne!(g.keys[s].0, bf.file_id, "stream_sha256_hex must not populate BlockCache");
                    }
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cache_hard_cap_holds_above_32mib_scan() {
        // Run in an isolated single-threaded child so concurrent `concurrent_stress_with_purge_all`
        // cannot purge the global cache between the 33 MiB scan and `resident_bytes()`.
        if std::env::var_os("SHANJIE_BC_HARDCAP_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "block_cache::tests::cache_hard_cap_holds_above_32mib_scan",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHANJIE_BC_HARDCAP_CHILD", "1")
                .output()
                .expect("spawn isolated hardcap child");
            assert!(
                out.status.success(),
                "isolated hardcap child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        let dir = temp_dir("hardcap");
        let path = dir.join("big33m.bin");
        let total = 33usize << 20; // 33 MiB > 32 MiB
        {
            let mut f = File::create(&path).unwrap();
            let chunk: Vec<u8> = (0..(1 << 20)).map(|i| ((i * 53) ^ (i >> 6)) as u8).collect();
            for _ in 0..33 {
                f.write_all(&chunk).unwrap();
            }
            f.flush().unwrap();
        }
        let bf = open_block_file(&path);
        let mut off = 0usize;
        while off < total {
            let _ = bf.read_u8(off);
            off += BLOCK_SIZE;
        }
        let res = resident_bytes();
        let cap = cap_bytes();
        assert!(res > 0 && res <= cap, "resident_bytes ({res}) must be within cap_bytes ({cap})");
        #[cfg(not(target_os = "ios"))]
        assert_eq!(cap, 8 << 20);
        #[cfg(target_os = "ios")]
        assert_eq!(cap, 4 << 20);

        drop(bf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fence_fixed_widths_exhaustive_parity() {
        let dir = temp_dir("fence-fixed");
        let base_offs = [60usize, 61, 4093, 4095];

        // 1. FenceU24 (3B) including exact straddle at start_byte 4094/4095 and segmented clamping.
        for &base_off in &[60usize, 61, 4093, 4094, 4095] {
            let n = 7000usize; // > 5 pages of 3B records
            let mut data = vec![0xAAu8; base_off];
            // Build strictly ascending keys inside each segment, with adjacent segments resetting lower/higher keys
            // to prove clamping never leaks across context boundaries.
            let mut vals = Vec::with_capacity(n);
            let mut fb = FenceU24Builder::new(base_off);
            let seg_bounds: &[(usize, usize)] = &[
                (0, 1365),
                (1365, 1365), // empty
                (1365, 1366), // 1 element (may straddle boundary)
                (1366, 2730),
                (2730, 4100),
                (4100, 7000),
            ];
            let mut cur = 0usize;
            for &(s, e) in seg_bounds {
                assert_eq!(cur, s);
                for i in s..e {
                    // Use non-global keys resetting per segment (except keep boundary tests clear).
                    let rel = i - s;
                    let key = (rel as u32) * 3 + 100;
                    vals.push(key);
                    data.extend_from_slice(&key.to_le_bytes()[..3]);
                    fb.push(i, key);
                }
                cur = e;
            }
            data.extend_from_slice(&[0xBB; 16]);
            let p = dir.join(format!("u24_{base_off}.bin"));
            std::fs::write(&p, &data).unwrap();
            let bf = open_block_file(&p);
            let fence = fb.finish(n).unwrap();

            // Check every segment, including empty, 1-elem, and exact sub-ranges spanning 1, 2, 5 pages.
            for &(s, e) in seg_bounds {
                assert_eq!(fence.search_subrange(&bf, s, e, 100), bf.binary_search_u24_le(base_off + 3 * s, e - s, 100));
                if s < e {
                    for probe in [0u32, 99, 100, 101, 103, ((e - s) as u32) * 3 + 97, 0x00FF_FFFF] {
                        assert_eq!(
                            fence.search_subrange(&bf, s, e, probe),
                            bf.binary_search_u24_le(base_off + 3 * s, e - s, probe),
                            "u24 seg [{s},{e}) base={base_off} probe={probe}"
                        );
                    }
                }
            }
            // Monotonic window within [0, 7000): page boundary +/-3 elements around every page start.
            let mut mono_data = vec![0xCCu8; base_off];
            let mut mono_fb = FenceU24Builder::new(base_off);
            let mono_vals: Vec<u32> = (0..n).map(|i| (i as u32) * 5 + 10).collect();
            for (i, &v) in mono_vals.iter().enumerate() {
                mono_data.extend_from_slice(&v.to_le_bytes()[..3]);
                mono_fb.push(i, v);
            }
            mono_data.extend_from_slice(&[0xDD; 16]);
            let pm = dir.join(format!("u24_mono_{base_off}.bin"));
            std::fs::write(&pm, &mono_data).unwrap();
            let bfm = open_block_file(&pm);
            let fencem = mono_fb.finish(n).unwrap();
            for &idx in &fencem.page_start_idx {
                let id = idx as usize;
                for i in id.saturating_sub(3)..=(id + 3).min(n - 1) {
                    let v = mono_vals[i];
                    for probe in [v - 1, v, v + 1] {
                        assert_eq!(fencem.search(&bfm, probe), bfm.binary_search_u24_le(base_off, n, probe));
                    }
                }
            }
            // Same start page, last record straddling 4096 boundary!
            let straddle_i = (0..n).find(|&i| {
                let s = base_off + i * 3;
                (s >> 12) != ((s + 2) >> 12)
            });
            if let Some(si) = straddle_i {
                let sl = si.saturating_sub(2);
                let sh = si + 1;
                for probe in [0u32, mono_vals[sl], mono_vals[si] - 1, mono_vals[si], mono_vals[si] + 1] {
                    assert_eq!(
                        fencem.search_subrange(&bfm, sl, sh, probe),
                        bfm.binary_search_u24_le(base_off + 3 * sl, sh - sl, probe),
                        "u24 straddle tail base={base_off} sl={sl} sh={sh} probe={probe}"
                    );
                }
            }
            // Adjacent-context clamping isolation: put a HUGE key just before sub_lo and TINY key just after sub_hi.
            let sub_lo = 1000usize;
            let sub_hi = 6000usize;
            let mut iso_data = vec![0u8; base_off];
            let mut iso_fb = FenceU24Builder::new(base_off);
            for i in 0..n {
                let v = if i < sub_lo {
                    0x00FF_0000 + i as u32
                } else if i < sub_hi {
                    100 + ((i - sub_lo) as u32) * 2
                } else {
                    1 + (i - sub_hi) as u32
                };
                iso_data.extend_from_slice(&v.to_le_bytes()[..3]);
                iso_fb.push(i, v);
            }
            iso_data.extend_from_slice(&[0u8; 16]);
            let pi = dir.join(format!("u24_iso_{base_off}.bin"));
            std::fs::write(&pi, &iso_data).unwrap();
            let bfi = open_block_file(&pi);
            let fencei = iso_fb.finish(n).unwrap();
            for probe in [1u32, 99, 100, 101, 5000, 10_098, 10_099, 0x00FF_0001, 0x00FF_FFFF] {
                assert_eq!(
                    fencei.search_subrange(&bfi, sub_lo, sub_hi, probe),
                    bfi.binary_search_u24_le(base_off + 3 * sub_lo, sub_hi - sub_lo, probe),
                    "u24 iso clamp base={base_off} probe={probe}"
                );
            }
        }

        // 2. FenceU32 (4B), FenceU32Low24 (4B), FenceU64 (8B) across unaligned base_offs.
        for &base_off in &base_offs {
            // u32
            let n32 = 5500usize;
            let mut d32 = vec![0x11u8; base_off];
            let mut fb32 = FenceU32Builder::new(base_off, 4);
            let vals32: Vec<u32> = (0..n32).map(|i| (i as u32) * 7 + 50).collect();
            for (i, &v) in vals32.iter().enumerate() {
                d32.extend_from_slice(&v.to_le_bytes());
                fb32.push(i, v);
            }
            d32.extend_from_slice(&[0x22; 16]);
            let p32 = dir.join(format!("u32_{base_off}.bin"));
            std::fs::write(&p32, &d32).unwrap();
            let bf32 = open_block_file(&p32);
            let f32 = fb32.finish(n32).unwrap();
            for &idx in &f32.page_start_idx {
                let id = idx as usize;
                for i in id.saturating_sub(3)..=(id + 3).min(n32 - 1) {
                    let v = vals32[i];
                    for probe in [v - 1, v, v + 1] {
                        assert_eq!(f32.search(&bf32, probe), bf32.binary_search_u32_le(base_off, n32, probe));
                    }
                }
            }
            assert_eq!(f32.search_subrange(&bf32, 100, 100, 99), Err(0));
            assert_eq!(f32.search_subrange(&bf32, 50, 5000, vals32[2500]), Ok(2450));

            // u32_low24
            let mut dl = vec![0x33u8; base_off];
            let mut fbl = FenceU32Low24Builder::new(base_off);
            let pairs: Vec<(u32, u8)> = (0..n32).map(|i| ((i as u32) * 5 + 20, ((i * 29) % 255 + 1) as u8)).collect();
            for (i, &(k, hi)) in pairs.iter().enumerate() {
                let packed = k | ((hi as u32) << 24);
                dl.extend_from_slice(&packed.to_le_bytes());
                fbl.push(i, packed);
            }
            dl.extend_from_slice(&[0x44; 16]);
            let pl = dir.join(format!("u32low24_{base_off}.bin"));
            std::fs::write(&pl, &dl).unwrap();
            let bfl = open_block_file(&pl);
            let fl = fbl.finish(n32).unwrap();
            for &idx in &fl.page_start_idx {
                let id = idx as usize;
                for i in id.saturating_sub(3)..=(id + 3).min(n32 - 1) {
                    let k = pairs[i].0;
                    for probe in [k - 1, k, k + 1] {
                        assert_eq!(fl.search(&bfl, probe), bfl.binary_search_u32_low24_le(base_off, n32, probe));
                    }
                }
            }
            assert_eq!(fl.search(&bfl, 0x0100_0000), Err(n32));

            // u64
            let n64 = 3000usize;
            let mut d64 = vec![0x55u8; base_off];
            let mut fb64 = FenceU64Builder::new(base_off);
            let vals64: Vec<u64> = (0..n64).map(|i| (1u64 << 40) + (i as u64) * 11).collect();
            for (i, &v) in vals64.iter().enumerate() {
                d64.extend_from_slice(&v.to_le_bytes());
                fb64.push(i, v);
            }
            d64.extend_from_slice(&[0x66; 16]);
            let p64 = dir.join(format!("u64_{base_off}.bin"));
            std::fs::write(&p64, &d64).unwrap();
            let bf64 = open_block_file(&p64);
            let f64_idx = fb64.finish(n64).unwrap();
            for &idx in &f64_idx.page_start_idx {
                let id = idx as usize;
                for i in id.saturating_sub(3)..=(id + 3).min(n64 - 1) {
                    let v = vals64[i];
                    for probe in [v - 1, v, v + 1] {
                        assert_eq!(f64_idx.search(&bf64, probe), bf64.binary_search_u64_le(base_off, n64, probe));
                    }
                }
            }

            // 12B SEC_C narrowing via FenceU32::narrow
            let nc = 1800usize;
            let mut fbc = FenceU32Builder::new(base_off, 12);
            let mut vc = Vec::with_capacity(nc);
            for i in 0..nc {
                let k = (i as u32) * 3 + 0x4E00;
                vc.push(k);
                fbc.push(i, k);
            }
            let fc = fbc.finish(nc).unwrap();
            for (i, &k) in vc.iter().enumerate() {
                match fc.narrow(k) {
                    Ok(hit) => assert_eq!(hit, i),
                    Err((lo, hi)) => assert!(lo <= i && i < hi && ((base_off + lo * 12) >> 12) == ((base_off + (hi - 1) * 12) >> 12)),
                }
            }

            // 24B SEC_D narrowing via FenceBytes::narrow
            let nd = 900usize;
            let mut fbd = FenceBytesBuilder::new(base_off, 24);
            let keys_d: Vec<String> = (0..nd).map(|i| format!("d{i:05}")).collect();
            for (i, k) in keys_d.iter().enumerate() {
                fbd.push(i, base_off + i * 24, k.as_bytes());
            }
            let fd = fbd.finish().unwrap();
            for (i, k) in keys_d.iter().enumerate() {
                match fd.narrow(0, nd, k.as_bytes()) {
                    Ok(hit) => assert_eq!(hit, i),
                    Err((lo, hi, _)) => assert!(lo <= i && i < hi),
                }
            }
        }

        // 3. FenceBytes sparse page list (>4 KiB word crossing empty pages) & FenceU32Slice.
        let mut fbs = FenceBytesBuilder::new(0, 0);
        let super_long = vec![b'm'; 9000];
        let entries: Vec<(usize, Vec<u8>)> = vec![
            (100, b"aaa".to_vec()),
            (200, b"bbb".to_vec()),
            (300, super_long.clone()),
            (9400, b"zzz".to_vec()),
        ];
        for (i, (off, k)) in entries.iter().enumerate() {
            fbs.push(i, *off, k);
        }
        let fs = fbs.finish().unwrap();
        assert_eq!(fs.page_start_idx.as_ref(), &[0, 3]); // pages 0 and 2 (page 1 is empty!)
        assert_eq!(fs.page_idx.as_ref(), &[0, 2]);
        assert_eq!(fs.narrow(0, entries.len(), b"aaa"), Ok(0));
        assert_eq!(fs.narrow(0, entries.len(), b"bbb"), Err((1, 3, Some(0))));
        assert_eq!(fs.narrow(0, entries.len(), &super_long), Err((1, 3, Some(0))));
        assert_eq!(fs.narrow(0, entries.len(), b"zzz"), Ok(3));
        assert_eq!(fs.narrow(0, entries.len(), b"zzzz"), Err((4, 4, Some(2))));

        // FenceU32Slice (16B records)
        let nk = 1200usize;
        let mut fbp = FenceU32SliceBuilder::new(4092, 16);
        let pkeys: Vec<Vec<u32>> = (0..nk).map(|i| vec![0x3105 + (i / 10) as u32, 0x3120 + (i % 10) as u32]).collect();
        for (i, k) in pkeys.iter().enumerate() {
            fbp.push(i, k.iter().copied());
        }
        let fp = fbp.finish(nk).unwrap();
        for (i, k) in pkeys.iter().enumerate() {
            match fp.narrow(k) {
                Ok(hit) => assert_eq!(hit, i),
                Err((lo, hi)) => assert!(lo <= i && i < hi),
            }
        }
        assert_eq!(fp.narrow(&[0u32]), Err((0, fp.page_start_idx[1] as usize)));
        assert_eq!(fp.narrow(&[0x9999u32]), Err((fp.page_start_idx[fp.page_start_idx.len() - 1] as usize + 1, nk)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
