//! S2c: port of reference/proto/lm.py (SJLM0001 and Dense SJLM0002 v2.0 readers, bigram scoring, cap_overlay, LM beam decode).
//! The Python code is ground truth; float operation order is kept on purpose (no fusing or reordering).
//! R2: errors carry no content; nothing here formats input text.

use crate::block_cache::{
    FenceBytes, FenceBytesBuilder, FenceU32, FenceU32Builder, FenceU32Low24, FenceU32Low24Builder, VocabSearchStep,
};
use crate::learn::{context_key, fine_key, mid_key, is_single, newword_score, record_key, Learner, Level, NEWWORD_MAX, NEWWORD_MIN, NEXT_PREFIX};
use crate::lmidx::{self, LmIdxError};
use crate::engine::AssetMode;
use crate::user_words::{same_sound, Toneless, Typed, User};
use crate::predict::run::{RunScratch, Spot};
use crate::trigram::{MapError, MappedBytes, StagedBytes, Tri, TriCtx, TriMemo};
use crate::{Error, Lexicon, PER_KEY};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub(crate) mod row;

pub const LAMBDA_CHAT: f64 = 0.75;
pub const LAMBDA_FORMAL: f64 = 0.75;
/// Words the corpus never saw are pushed down by this much (lm.py UNSEEN_OVERLAY_PENALTY).
const UNSEEN_OVERLAY_PENALTY: f64 = 1.0;

/// The formal profile's Kneser-Ney beta (docs/spec/models.md §6.2): not the side file's, which
/// is the chat beta. Chat takes the beta the side file records.
pub const FORMAL_KN_BETA: f64 = 1.0;

/// Per-word penalty applied during sentence decoding (`decode*` and `Engine::total_score`),
/// shifting the word-count balance without affecting single-word prediction (`word_term`).
pub const WORD_PEN: f64 = -0.1;

/// End-of-sentence weight multiplier applied during sentence decoding (`decode*` and `Engine::total_score`).
pub const EOS_SCALE: f64 = 1.75;

/// Per-reading candidate cap for 1-syllable spans in LM beam decoding (`l >= 2` uses `PER_KEY = 12`).
pub const PER_KEY_SINGLE: usize = 20;

/// Streaming iterator for `Lm::word_ids_iter` with distinct `'s` (`&Lm`) and `'a` (`&str`) lifetimes.
/// Uses a lock-releasing copy-out buffer (`read_chunk`) so sequential vocabulary scans do not acquire
/// a `BlockCache` shard lock per word.
#[cfg(test)]
pub(crate) struct WordIds<'s, I> {
    lm: &'s Lm,
    words: I,
    j: usize,
    top: Vec<u8>,
    buf: Vec<u8>,
    buf_off: usize,
    buf_len: usize,
}

#[cfg(test)]
impl<'s, I> WordIds<'s, I> {
    fn cmp_word(&mut self, start: usize, end: usize, wb: &[u8]) -> std::cmp::Ordering {
        let len = end - start;
        if start >= self.buf_off && end <= self.buf_off + self.buf_len {
            return self.buf[start - self.buf_off..end - self.buf_off].cmp(wb);
        }
        if len <= 4096 {
            if self.buf.is_empty() {
                self.buf.resize(4096, 0);
            }
            let n = self.lm.raw.read_chunk(start, &mut self.buf);
            self.buf_off = start;
            self.buf_len = n;
            if len <= n {
                return self.buf[..len].cmp(wb);
            }
        }
        self.lm.raw.cmp_bytes_at(start, len, wb)
    }
}

#[cfg(test)]
impl<'s, W: std::borrow::Borrow<str>, I: Iterator<Item = W>> Iterator for WordIds<'s, I> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let w = self.words.next()?;
        let ws = w.borrow();
        let wb = ws.as_bytes();
        if wb < self.top.as_slice() || ws == "<s>" || ws == "</s>" {
            return Some(self.lm.word_id(ws).unwrap_or(u32::MAX));
        }
        self.top.clear();
        self.top.extend_from_slice(wb);
        if self.j >= self.lm.v {
            return Some(u32::MAX);
        }
        while self.j < self.lm.v {
            let (start, end) = self.lm.word_byte_range(self.j);
            match self.cmp_word(start, end, wb) {
                std::cmp::Ordering::Less => self.j += 1,
                std::cmp::Ordering::Equal => return Some(self.j as u32),
                std::cmp::Ordering::Greater => return Some(u32::MAX),
            }
        }
        Some(u32::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Chat,
    Formal,
}

impl Profile {
    pub fn lambda(self) -> f64 {
        match self {
            Profile::Chat => LAMBDA_CHAT,
            Profile::Formal => LAMBDA_FORMAL,
        }
    }
    /// ABI code: 0 chat, 1 formal.
    pub fn from_code(code: u32) -> Option<Profile> {
        match code {
            0 => Some(Profile::Chat),
            1 => Some(Profile::Formal),
            _ => None,
        }
    }
}

/// What the decoder and `Engine::total_score` score a word with (docs/spec/decoder.md §3.4, §3.6): lambda and the profile,
/// which picks the trigram table (the profile's, when one is loaded: `Lm::uses_tri`) and the Kneser-Ney beta (`FORMAL_KN_BETA` for
/// formal, the side file's for chat). The Kneser-Ney side file is applied whenever one is loaded. `Lm::scoring` derives it from the
/// profile; a bare lambda (`From<f64>`) has no profile: the bigram with the side file as loaded, which is what every caller scored with
/// before the trigram level existed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scoring {
    pub lam: f64,
    pub profile: Option<Profile>,
}

impl From<f64> for Scoring {
    fn from(lam: f64) -> Scoring {
        Scoring { lam, profile: None }
    }
}

/// The trigram table file beside the model for `profile`.
fn tri_file(profile: Profile) -> &'static str {
    match profile {
        Profile::Chat => "trigram-chat.sjt3",
        Profile::Formal => "trigram.sjt3",
    }
}

/// `dir/name` beside the model: `None` when the path does not exist; a path that exists (a dangling symlink included) is `Some`,
/// and one that cannot even be examined is an error.
fn beside(model: &Path, name: &str) -> Result<Option<std::path::PathBuf>, ()> {
    let side = model.with_file_name(name);
    match std::fs::symlink_metadata(&side) {
        Ok(_) => Ok(Some(side)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// The Kneser-Ney beta a scoring with `profile` applies: formal `FORMAL_KN_BETA`; chat and a bare lambda the side file's own.
fn kn_beta(kn: &Kn, profile: Option<Profile>) -> f64 {
    if profile == Some(Profile::Formal) {
        FORMAL_KN_BETA
    } else {
        kn.beta
    }
}

/// Opens `path` once and maps it temporarily for load-time validation, turning a 0-byte regular file into an empty `Mem`
/// buffer so `parse_staged*` reports `Format` (matching `std::fs::read`), while missing, non-regular, unreadable, or
/// past-`isize::MAX` paths remain `LmError::Io`.
/// With `AssetMode::SpeedFirst` the file is mapped whole and kept mapped (SPEEDFIRST-FULLMAP §1.1).
fn staged_or_empty(path: &Path, mode: AssetMode) -> Result<StagedBytes, LmError> {
    // SAFETY: callers follow the read-only staging contract (no in-place rewrite or truncation while `TempMapped` is alive, and in speed
    // first while the `Lm` lives; build_lm.py, build_classes.py, kn_cont.py, build_trigram.py and install paths replace files by rename).
    match unsafe { StagedBytes::open_staged_mode(path, None, mode) } {
        Ok(s) => Ok(s),
        Err(MapError::Empty) => Ok(StagedBytes::Mem(Vec::new())),
        Err(MapError::Io | MapError::TooLarge) => Err(LmError::Io),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LmError {
    Io,
    Format,
    /// The Kneser-Ney side file (`kn.sjkn`) exists but cannot be read, or does not match the model (docs/spec/decoder.md §3.3).
    KnSide,
    /// The trigram table (`trigram.sjt3`) exists but cannot be read, or does not match the model (docs/spec/decoder.md §3.4).
    TriTable,
    /// The model's index file (`<model>.sjli`, docs/spec/models.md §2.4) is there (or was named) and fails this check of it.
    Index(LmIdxError),
}

impl fmt::Display for LmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LmError::Io => "cannot read language model file",
            LmError::Format => "bad language model file",
            LmError::KnSide => "unreadable or mismatching Kneser-Ney side file (kn.sjkn)",
            LmError::TriTable => "unreadable or mismatching trigram table (trigram.sjt3)",
            LmError::Index(e) => return e.fmt(f),
        })
    }
}

/// Where `Lm::load_indexed` and `Lm::load_indexed_for_profile` take the model's index from (docs/spec/models.md §2.4).
pub enum LmIdxFrom<'a> {
    /// The file beside the model with its name and the extension `sjli`, when there is one (no directory entry of that name: the two
    /// tables are built on the heap, as without this option; a dangling link is a file that fails to open).
    Beside,
    /// This file, which must be there (the evaluation tools' `--lmidx-bin`).
    File(&'a Path),
    /// These bytes (the builder's own check of an image, the tests).
    Image(Vec<u8>),
}

/// One of the two tables a parse of the model builds: on the heap, or read on demand from the model's index file (`lmidx`)
/// through `BlockFile` + `BlockCache`, each element decoded little-endian where it is read (no `unsafe`, no reinterpreted slice).
/// Every element is verified against the model at load time; runtime OOB or I/O failures fail closed with a static pathless panic.
enum IdxTab<T> {
    Heap(Vec<T>),
    Mapped { img: Arc<MappedBytes>, off: usize },
}

impl IdxTab<u32> {
    #[inline]
    fn get(&self, i: usize) -> u32 {
        match self {
            IdxTab::Heap(v) => v[i],
            IdxTab::Mapped { img, off } => img.read_u32_le(off + 4 * i),
        }
    }

    #[inline]
    fn get_pair(&self, i: usize) -> (u32, u32) {
        match self {
            IdxTab::Heap(v) => (v[i], v[i + 1]),
            IdxTab::Mapped { img, off } => {
                let w = img.read_u64_le(off + 4 * i);
                (w as u32, (w >> 32) as u32)
            }
        }
    }
}

impl IdxTab<f64> {
    #[inline]
    fn get(&self, i: usize) -> f64 {
        match self {
            IdxTab::Heap(v) => v[i],
            IdxTab::Mapped { img, off } => img.read_f64_le(off + 8 * i),
        }
    }
}

impl<T> IdxTab<T> {
    /// The table's heap bytes (`core_size` prints them): 0 when it is read from the index file.
    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        match self {
            IdxTab::Heap(v) => v.capacity() * std::mem::size_of::<T>(),
            IdxTab::Mapped { .. } => 0,
        }
    }
}
impl std::error::Error for LmError {}

#[inline]
fn le_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}
#[inline]
fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
#[inline]
fn le_u64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
#[inline]
fn le_f64(b: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

const MAGIC_V1: &[u8; 8] = b"SJLM0001";
const MAGIC_V2: &[u8; 8] = b"SJLM0002";
const HEADER_V2_LEN: usize = 96;
const HI_BACK_MIN_DEG: usize = 16;
const MAX_VOCAB_V2: usize = 1 << 24;

/// Static pathless fail-closed panic for runtime model corruption or out-of-bounds reads (Privacy R2).
#[cold]
#[inline(never)]
fn io_panic() -> ! {
    panic!("{}", crate::block_cache::IO_PANIC_MSG);
}

/// Lock-releasing copy-out chunked iterator over little-endian `u32` values in `MappedBytes`.
/// When `low24` is true (`SJLM0002` packed edges), masks each value to `& 0x00FF_FFFF`.
struct U32ChunkIter<'a> {
    raw: &'a MappedBytes,
    off: usize,
    rem: usize,
    low24: bool,
    buf: [u8; 256],
    pos: usize,
    len: usize,
}

impl<'a> U32ChunkIter<'a> {
    fn new(raw: &'a MappedBytes, off: usize, count: usize, low24: bool) -> Self {
        Self { raw, off, rem: count, low24, buf: [0u8; 256], pos: 0, len: 0 }
    }
}

impl Iterator for U32ChunkIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.pos == self.len {
            if self.rem == 0 {
                return None;
            }
            let take = self.rem.min(64);
            let bytes = take * 4;
            self.raw.read_exact_at(self.off, &mut self.buf[..bytes]);
            self.off += bytes;
            self.rem -= take;
            self.pos = 0;
            self.len = take;
        }
        let p = self.pos * 4;
        self.pos += 1;
        let v = u32::from_le_bytes([self.buf[p], self.buf[p + 1], self.buf[p + 2], self.buf[p + 3]]);
        Some(if self.low24 { v & 0x00FF_FFFF } else { v })
    }
}

#[derive(Clone, Copy)]
enum SuccFence<'a> {
    None,
    U32 { fence: &'a FenceU32, base_off: usize, sub_lo: usize },
    Low24 { fence: &'a FenceU32Low24, base_off: usize, sub_lo: usize },
}

/// Read-only view over a context's sorted little-endian `u32` successor word ids (`Lm::successor_ids`).
#[derive(Clone, Copy)]
pub struct Successors<'a> {
    raw: &'a MappedBytes,
    off: usize,
    len: usize,
    low24: bool,
    fence: SuccFence<'a>,
}

impl<'a> Successors<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn get(&self, i: usize) -> Option<u32> {
        (i < self.len).then(|| {
            let v = self.raw.read_u32_le(self.off + 4 * i);
            if self.low24 { v & 0x00FF_FFFF } else { v }
        })
    }

    #[inline]
    pub fn binary_search(&self, key: &u32) -> Result<usize, usize> {
        match self.fence {
            SuccFence::U32 { fence, base_off, sub_lo } => {
                self.raw.binary_search_u32_subrange_fenced(base_off, sub_lo, sub_lo + self.len, *key, Some(fence))
            }
            SuccFence::Low24 { fence, base_off, sub_lo } => {
                self.raw
                    .binary_search_u32_low24_subrange_fenced(base_off, sub_lo, sub_lo + self.len, *key, Some(fence))
                    .map(|(i, _)| i)
            }
            SuccFence::None => {
                if self.low24 {
                    self.raw.binary_search_u32_low24_le(self.off, self.len, *key).map(|(i, _)| i)
                } else {
                    self.raw.binary_search_u32_le(self.off, self.len, *key)
                }
            }
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        U32ChunkIter::new(self.raw, self.off, self.len, self.low24)
    }
}

/// Binary layout of a loaded `.sjlm` bigram model: `SJLM0001` (v1) or Dense `SJLM0002` (v2.0).
enum LmLayout {
    V1 {
        /// Where each word's record starts in `raw` (V of them), then where the unigram counts start.
        voff: IdxTab<u32>,
        uni_off: usize,
        ctx_id_off: usize,
        ctx_tot_off: usize,
        off_off: usize,
        nxt_off: usize,
        cnt_off: usize,
        /// The back-off weight of each context row.
        ctx_back: IdxTab<f64>,
        vocab_fence: Option<FenceBytes>,
        ctx_id_fence: Option<FenceU32>,
        nxt_fence: Option<FenceU32>,
    },
    V2 {
        voff_off: usize,
        vocab_off: usize,
        vocab_bytes: usize,
        uni_low_off: usize,
        uni_ov_idx_off: usize,
        uni_ov_val_off: usize,
        n_ov_uni: usize,
        ctx_off_off: usize,
        tot_low_off: usize,
        tot_ov_idx_off: usize,
        tot_ov_val_off: usize,
        n_ov_tot: usize,
        edges_off: usize,
        cnt_ov_idx_off: usize,
        cnt_ov_val_off: usize,
        n_ov_cnt: usize,
        hi_idx_off: usize,
        hi_back_off: usize,
        n_hi_back: usize,
        vocab_fence: Option<FenceBytes>,
        edges_fence: Option<FenceU32Low24>,
        uni_ov_fence: Option<FenceU32>,
        tot_ov_fence: Option<FenceU32>,
        cnt_ov_fence: Option<FenceU32>,
        hi_idx_fence: Option<FenceU32>,
    },
}

/// Bigram model (`SJLM0001` or Dense `SJLM0002` v2.0).
/// The file bytes are kept as `BlockFile` + 4 KiB `BlockCache` (`load*`) or `Vec<u8>` (`parse`), and multi-byte arrays are read in place.
pub struct Lm {
    raw: MappedBytes,
    n: u64,
    d: f64,
    p_eos: f64,
    v: usize,
    c: usize,
    e: usize,
    layout: LmLayout,
    /// S2k word-class term (classes.sjc); `None` only for the explicit class-less constructors.
    classes: Option<Classes>,
    /// SHA-256 (hex) of the model bytes, taken once in `parse`: classes.sjc and kn.sjkn are bound to it.
    sha: String,
    /// Kneser-Ney side file (`kn.sjkn` beside the model, docs/spec/decoder.md §3.3); `None` is off.
    kn: Option<Kn>,
    /// Trigram tables beside the model (docs/spec/decoder.md §3.4, §3.6; TRIGRAM-SLIM-2A): `trigram.sjt3` is the formal profile's,
    /// `trigram-chat.sjt3` the chat profile's. Each profile scores with its own (`Lm::scoring`); an inactive profile loaded via
    /// `Lm::load_for_profile` or `Lm::load_indexed_for_profile` stays `Deferred` until `Lm::ensure_tri` is called.
    tri_formal: TriSlot,
    tri_chat: TriSlot,
}

/// Per-profile trigram table slot inside `Lm` (shared via `Arc<Lm>` and `Shared`).
/// When `trigram-chat.sjt3` is absent beside `bigram.sjlm`, both profiles share the same `Arc<Tri>`
/// of unified `trigram.sjt3` without opening or mapping the file twice.
enum TriSlot {
    /// Already resolved: either loaded eagerly (`load_opts` / active profile of `load_for_profile` or `load_indexed_for_profile` / `add_tri_for`) or off (`None`).
    Loaded(Option<Arc<Tri>>),
    /// Inactive profile path beside `bigram.sjlm`; opened, mapped and parsed at most once on first `Lm::ensure_tri`.
    Deferred {
        path: std::path::PathBuf,
        /// Unified `trigram.sjt3` already loaded by the active profile; reused when `path` (`trigram-chat.sjt3`) is `NotFound`.
        fallback: Option<Arc<Tri>>,
        /// How the table is read once opened: the load mode of the `Lm` it belongs to.
        mode: AssetMode,
        cell: OnceLock<Result<Option<Arc<Tri>>, ()>>,
    },
}

/// kn.sjkn (SJKN0002, written by tools/kn_cont.py), indexed by model word id. `total` (sum of N') is computed
/// upstream in Python (lm.kn_total over the variant classes) and only read here.
struct Kn {
    beta: f64,
    theta: u32,
    total: u64,
    /// The whole file (`BlockFile` + `BlockCache` when loaded from disk, or bytes in tests); N is read little-endian at `KN_N + 4 * id`.
    raw: MappedBytes,
    /// SHA-256 of `raw` and `<its sha8>`, computed eagerly during `add_kn_staged` over `TempMapped` before unmapping into `BlockFile`.
    hashed: ([u8; 32], String),
}

const KN_N: usize = 64;

impl Kn {
    fn hashed(&self) -> &([u8; 32], String) {
        &self.hashed
    }

    /// N' = N + 1 of word `id`.
    #[inline]
    fn np1(&self, id: usize) -> u64 {
        self.raw.read_u32_le(KN_N + 4 * id) as u64 + 1
    }
}

/// classes.sjc (format in tools/build_classes.py), indexed by model word id and read on demand from `raw`.
struct Classes {
    raw: MappedBytes,
    k3: usize,
    mu: f64,
    cls_off: usize,
    emit_off: usize,
    pc_off: usize,
}

impl Classes {
    #[inline]
    fn cls(&self, id: usize) -> u16 {
        self.raw.read_u16_le(self.cls_off + 2 * id)
    }
    #[inline]
    fn emit(&self, id: usize) -> f64 {
        self.raw.read_f64_le(self.emit_off + 8 * id)
    }
    #[inline]
    fn pc(&self, cv: usize, cw: usize) -> f64 {
        self.raw.read_f64_le(self.pc_off + 8 * (cv * self.k3 + cw))
    }

    /// Pc[cv][every class], read in runs of 4 KiB.
    fn pc_row(&self, cv: usize) -> Vec<f64> {
        let mut row = Vec::with_capacity(self.k3);
        let mut buf = [0u8; 4096];
        let base = self.pc_off + 8 * (cv * self.k3);
        let mut cur = 0usize;
        while cur < self.k3 {
            let take = (self.k3 - cur).min(512);
            self.raw.read_exact_at(base + 8 * cur, &mut buf[..take * 8]);
            for ch in buf[..take * 8].chunks_exact(8) {
                row.push(f64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]));
            }
            cur += take;
        }
        row
    }
}

const CLASS_MAGIC: &[u8; 8] = b"SJCL0001";
const KN_MAGIC: &[u8; 8] = b"SJKN0002";
const NO_CLASS: u16 = 0xFFFF;

/// kn.sjkn bytes for `model` with `N[id] = n[id]` and the chat beta `beta` (tests only; the real file is written by tools/kn_cont.py).
#[cfg(test)]
pub(crate) fn test_kn(model: &[u8], beta: f64, n: &[u32]) -> Vec<u8> {
    let mut b = KN_MAGIC.to_vec();
    b.extend((n.len() as u32).to_le_bytes());
    b.extend(crate::eval::sha256(model));
    b.extend(1u32.to_le_bytes());
    b.extend(beta.to_le_bytes());
    b.extend(n.iter().skip(2).map(|&x| x as u64 + 1).sum::<u64>().to_le_bytes());
    b.extend(n.iter().flat_map(|x| x.to_le_bytes()));
    b
}

/// classes.sjc bytes for `model` (tests only; the real file is written by tools/build_classes.py).
#[cfg(test)]
pub(crate) fn test_classes(model: &[u8], k: u32, mu: f64, cls: &[u16], emit: &[f64], pc: &[f64]) -> Vec<u8> {
    let sha = crate::eval::sha256_hex(model);
    let mut b = CLASS_MAGIC.to_vec();
    b.extend((0..32).map(|i| u8::from_str_radix(&sha[2 * i..2 * i + 2], 16).unwrap()));
    b.extend(k.to_le_bytes());
    b.extend(mu.to_le_bytes());
    b.extend((cls.len() as u32).to_le_bytes());
    b.extend(cls.iter().flat_map(|c| c.to_le_bytes()));
    b.extend(emit.iter().flat_map(|c| c.to_le_bytes()));
    b.extend(pc.iter().flat_map(|c| c.to_le_bytes()));
    b
}

/// SJT30001 bytes for `model` (tests only; reads V from `model[8..12]`): contexts `((u, v), total before pruning, [(next id, count)])` sorted by (u, v).
#[cfg(test)]
pub(crate) fn test_tri(model: &[u8], d: f64, ctxs: &[((u32, u32), u64, &[(u32, u32)])]) -> Vec<u8> {
    let v = u32::from_le_bytes(model[8..12].try_into().unwrap());
    let mut b = b"SJT30001".to_vec();
    b.extend(v.to_le_bytes());
    b.extend(d.to_le_bytes());
    b.extend(crate::eval::sha256(model));
    b.extend((ctxs.len() as u32).to_le_bytes());
    b.extend((ctxs.iter().map(|c| c.2.len()).sum::<usize>() as u32).to_le_bytes());
    ctxs.iter().for_each(|c| b.extend((c.0 .0 as u64 * v as u64 + c.0 .1 as u64).to_le_bytes()));
    ctxs.iter().for_each(|c| b.extend(c.1.to_le_bytes()));
    let mut at = 0u32;
    b.extend(0u32.to_le_bytes());
    for c in ctxs {
        at += c.2.len() as u32;
        b.extend(at.to_le_bytes());
    }
    ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.0.to_le_bytes()));
    ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.1.to_le_bytes()));
    b
}

/// A previous word as the probability function needs it: its vocabulary id (for the class term),
/// its bigram context row (pre-loaded range, total, back-off bits), and its word class.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ctx {
    id: Option<u32>,
    idx: Option<usize>,
    lo: usize,
    hi: usize,
    tot: u64,
    back_bits: u64,
    cv: u16,
}

/// `Lm::plain_ctx`: a context row of the model, split the way `prob_c_kn` reads it with no Kneser-Ney term (`prob_back`):
/// P(w) = (k - d) / tot + back * pb for a successor with count k != 0, else back * B(w), B(w) = `base`.
pub(crate) struct PlainCtx<'a> {
    lm: &'a Lm,
    lo: usize,
    hi: usize,
    /// The context's back-off weight (1 for a context without a row).
    pub back: f64,
    /// The row's total count (0 for a context without a row).
    pub tot: f64,
    /// The class of the context word when the model has classes and the word has one.
    pub cv: Option<usize>,
}

const SEEN_SMALL_CHUNK: usize = 64;
const SEEN_CHUNK: usize = 1024;
const SEEN_OV_CHUNK: usize = 256;

struct SeenV1Buf {
    nxt: [u8; SEEN_CHUNK * 4],
    cnt: [u8; SEEN_CHUNK * 4],
}

struct SeenV2OvBuf {
    idx: [u8; SEEN_OV_CHUNK * 4],
    val: [u8; SEEN_OV_CHUNK * 4],
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn next_v2_ov(
    raw: &MappedBytes,
    cnt_ov_idx_off: usize,
    cnt_ov_val_off: usize,
    n_ov_cnt: usize,
    ov_pos: &mut usize,
    cur_edge: usize,
    ov: &mut Option<Box<SeenV2OvBuf>>,
    ov_buf_pos: &mut usize,
    ov_buf_len: &mut usize,
) -> u32 {
    if *ov_pos >= n_ov_cnt {
        io_panic();
    }
    let buf = ov.get_or_insert_with(|| Box::new(SeenV2OvBuf { idx: [0u8; SEEN_OV_CHUNK * 4], val: [0u8; SEEN_OV_CHUNK * 4] }));
    if *ov_buf_pos == *ov_buf_len {
        let take = (n_ov_cnt - *ov_pos).min(SEEN_OV_CHUNK);
        let bytes = take * 4;
        raw.read_exact_at(cnt_ov_idx_off + 4 * *ov_pos, &mut buf.idx[..bytes]);
        raw.read_exact_at(cnt_ov_val_off + 4 * *ov_pos, &mut buf.val[..bytes]);
        *ov_buf_pos = 0;
        *ov_buf_len = take;
    }
    let p = *ov_buf_pos * 4;
    let idx = u32::from_le_bytes([buf.idx[p], buf.idx[p + 1], buf.idx[p + 2], buf.idx[p + 3]]);
    if idx as usize != cur_edge {
        io_panic();
    }
    let val = u32::from_le_bytes([buf.val[p], buf.val[p + 1], buf.val[p + 2], buf.val[p + 3]]);
    if val < 255 {
        io_panic();
    }
    *ov_buf_pos += 1;
    *ov_pos += 1;
    val
}

/// Lock-releasing copy-out chunked iterator over `(nxt, cnt)` pairs of a context row (`PlainCtx::seen`).
enum SeenIter<'a> {
    V1Mapped {
        bytes: &'a [u8],
        nxt_off: usize,
        cnt_off: usize,
        rem: usize,
    },
    V1Small {
        raw: &'a MappedBytes,
        nxt_off: usize,
        cnt_off: usize,
        rem: usize,
        nxt_buf: [u8; SEEN_SMALL_CHUNK * 4],
        cnt_buf: [u8; SEEN_SMALL_CHUNK * 4],
        pos: usize,
        len: usize,
    },
    V1Chunk {
        raw: &'a MappedBytes,
        nxt_off: usize,
        cnt_off: usize,
        rem: usize,
        bufs: Option<Box<SeenV1Buf>>,
        pos: usize,
        len: usize,
    },
    V2Mapped {
        bytes: &'a [u8],
        v: usize,
        edges_off: usize,
        cnt_ov_idx_off: usize,
        cnt_ov_val_off: usize,
        n_ov_cnt: usize,
        ov_pos: usize,
        edge_idx: usize,
        rem: usize,
    },
    V2Small {
        raw: &'a MappedBytes,
        v: usize,
        edges_off: usize,
        cnt_ov_idx_off: usize,
        cnt_ov_val_off: usize,
        n_ov_cnt: usize,
        ov_pos: usize,
        edge_idx: usize,
        rem: usize,
        buf: [u8; SEEN_SMALL_CHUNK * 4],
        pos: usize,
        len: usize,
        ov: Option<Box<SeenV2OvBuf>>,
        ov_buf_pos: usize,
        ov_buf_len: usize,
    },
    V2Chunk {
        raw: &'a MappedBytes,
        v: usize,
        edges_off: usize,
        cnt_ov_idx_off: usize,
        cnt_ov_val_off: usize,
        n_ov_cnt: usize,
        ov_pos: usize,
        edge_idx: usize,
        rem: usize,
        buf: Option<Box<[u8; SEEN_CHUNK * 4]>>,
        pos: usize,
        len: usize,
        ov: Option<Box<SeenV2OvBuf>>,
        ov_buf_pos: usize,
        ov_buf_len: usize,
    },
}

impl Iterator for SeenIter<'_> {
    type Item = (u32, u32);
    fn next(&mut self) -> Option<(u32, u32)> {
        match self {
            SeenIter::V1Mapped { bytes, nxt_off, cnt_off, rem } => loop {
                if *rem == 0 {
                    return None;
                }
                let k = le_u32(bytes, *cnt_off);
                let w = le_u32(bytes, *nxt_off);
                *nxt_off += 4;
                *cnt_off += 4;
                *rem -= 1;
                if k != 0 {
                    return Some((w, k));
                }
            },
            SeenIter::V1Small { raw, nxt_off, cnt_off, rem, nxt_buf, cnt_buf, pos, len } => loop {
                if *pos == *len {
                    if *rem == 0 {
                        return None;
                    }
                    let take = (*rem).min(SEEN_SMALL_CHUNK);
                    let bytes = take * 4;
                    raw.read_exact_at(*nxt_off, &mut nxt_buf[..bytes]);
                    raw.read_exact_at(*cnt_off, &mut cnt_buf[..bytes]);
                    *nxt_off += bytes;
                    *cnt_off += bytes;
                    *rem -= take;
                    *pos = 0;
                    *len = take;
                }
                let p = *pos * 4;
                *pos += 1;
                let k = u32::from_le_bytes([cnt_buf[p], cnt_buf[p + 1], cnt_buf[p + 2], cnt_buf[p + 3]]);
                if k != 0 {
                    let w = u32::from_le_bytes([nxt_buf[p], nxt_buf[p + 1], nxt_buf[p + 2], nxt_buf[p + 3]]);
                    return Some((w, k));
                }
            },
            SeenIter::V1Chunk { raw, nxt_off, cnt_off, rem, bufs, pos, len } => loop {
                if *pos == *len {
                    if *rem == 0 {
                        return None;
                    }
                    let b = bufs.get_or_insert_with(|| Box::new(SeenV1Buf { nxt: [0u8; SEEN_CHUNK * 4], cnt: [0u8; SEEN_CHUNK * 4] }));
                    let take = (*rem).min(SEEN_CHUNK);
                    let bytes = take * 4;
                    raw.read_exact_at(*nxt_off, &mut b.nxt[..bytes]);
                    raw.read_exact_at(*cnt_off, &mut b.cnt[..bytes]);
                    *nxt_off += bytes;
                    *cnt_off += bytes;
                    *rem -= take;
                    *pos = 0;
                    *len = take;
                }
                let b = bufs.as_deref().unwrap();
                let p = *pos * 4;
                *pos += 1;
                let k = u32::from_le_bytes([b.cnt[p], b.cnt[p + 1], b.cnt[p + 2], b.cnt[p + 3]]);
                if k != 0 {
                    let w = u32::from_le_bytes([b.nxt[p], b.nxt[p + 1], b.nxt[p + 2], b.nxt[p + 3]]);
                    return Some((w, k));
                }
            },
            SeenIter::V2Mapped { bytes, v, edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, ov_pos, edge_idx, rem } => {
                if *rem == 0 {
                    return None;
                }
                let packed = le_u32(bytes, *edges_off);
                *edges_off += 4;
                *rem -= 1;
                let w = packed & 0x00FF_FFFF;
                let c_low = (packed >> 24) as u8;
                if (w as usize) >= *v || c_low == 0 {
                    io_panic();
                }
                let cur_edge = *edge_idx;
                *edge_idx += 1;
                let k = if c_low < 255 {
                    c_low as u32
                } else {
                    if *ov_pos >= *n_ov_cnt || le_u32(bytes, *cnt_ov_idx_off + 4 * *ov_pos) as usize != cur_edge {
                        io_panic();
                    }
                    let val = le_u32(bytes, *cnt_ov_val_off + 4 * *ov_pos);
                    if val < 255 {
                        io_panic();
                    }
                    *ov_pos += 1;
                    val
                };
                Some((w, k))
            }
            SeenIter::V2Small {
                raw, v, edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, ov_pos, edge_idx, rem, buf, pos, len, ov, ov_buf_pos, ov_buf_len,
            } => {
                if *pos == *len {
                    if *rem == 0 {
                        return None;
                    }
                    let take = (*rem).min(SEEN_SMALL_CHUNK);
                    let bytes = take * 4;
                    raw.read_exact_at(*edges_off, &mut buf[..bytes]);
                    *edges_off += bytes;
                    *rem -= take;
                    *pos = 0;
                    *len = take;
                }
                let p = *pos * 4;
                *pos += 1;
                let packed = u32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]]);
                let w = packed & 0x00FF_FFFF;
                let c_low = (packed >> 24) as u8;
                if (w as usize) >= *v || c_low == 0 {
                    io_panic();
                }
                let cur_edge = *edge_idx;
                *edge_idx += 1;
                let k = if c_low < 255 {
                    c_low as u32
                } else {
                    next_v2_ov(raw, *cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, ov_pos, cur_edge, ov, ov_buf_pos, ov_buf_len)
                };
                Some((w, k))
            }
            SeenIter::V2Chunk {
                raw, v, edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, ov_pos, edge_idx, rem, buf, pos, len, ov, ov_buf_pos, ov_buf_len,
            } => {
                if *pos == *len {
                    if *rem == 0 {
                        return None;
                    }
                    let b = buf.get_or_insert_with(|| Box::new([0u8; SEEN_CHUNK * 4]));
                    let take = (*rem).min(SEEN_CHUNK);
                    let bytes = take * 4;
                    raw.read_exact_at(*edges_off, &mut b[..bytes]);
                    *edges_off += bytes;
                    *rem -= take;
                    *pos = 0;
                    *len = take;
                }
                let b = buf.as_deref().unwrap();
                let p = *pos * 4;
                *pos += 1;
                let packed = u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]);
                let w = packed & 0x00FF_FFFF;
                let c_low = (packed >> 24) as u8;
                if (w as usize) >= *v || c_low == 0 {
                    io_panic();
                }
                let cur_edge = *edge_idx;
                *edge_idx += 1;
                let k = if c_low < 255 {
                    c_low as u32
                } else {
                    next_v2_ov(raw, *cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, ov_pos, cur_edge, ov, ov_buf_pos, ov_buf_len)
                };
                Some((w, k))
            }
        }
    }
}

impl PlainCtx<'_> {
    /// The successors with a non-zero count, `(model id, count)`, ascending by id.
    pub fn seen(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let raw = &self.lm.raw;
        self.seen_in(raw.block_file().and_then(|bf| bf.mapped_slice()).or_else(|| raw.mem_slice()))
    }

    /// `seen` read out of `mapped`, the whole bytes of the model file; `None` reads through the block cache.
    fn seen_in<'b>(&'b self, mapped: Option<&'b [u8]>) -> SeenIter<'b> {
        let lm = self.lm;
        let rem = self.hi - self.lo;
        match &lm.layout {
            LmLayout::V1 { nxt_off, cnt_off, .. } => {
                let nxt_off = *nxt_off + 4 * self.lo;
                let cnt_off = *cnt_off + 4 * self.lo;
                if let Some(bytes) = mapped {
                    SeenIter::V1Mapped { bytes, nxt_off, cnt_off, rem }
                } else if rem <= SEEN_SMALL_CHUNK {
                    SeenIter::V1Small {
                        raw: &lm.raw,
                        nxt_off,
                        cnt_off,
                        rem,
                        nxt_buf: [0u8; SEEN_SMALL_CHUNK * 4],
                        cnt_buf: [0u8; SEEN_SMALL_CHUNK * 4],
                        pos: 0,
                        len: 0,
                    }
                } else {
                    SeenIter::V1Chunk { raw: &lm.raw, nxt_off, cnt_off, rem, bufs: None, pos: 0, len: 0 }
                }
            }
            LmLayout::V2 { edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, cnt_ov_fence, .. } => {
                let ov_pos = if rem > 0 && *n_ov_cnt > 0 {
                    match lm.raw.binary_search_u32_fenced(*cnt_ov_idx_off, *n_ov_cnt, self.lo as u32, cnt_ov_fence.as_ref()) {
                        Ok(p) | Err(p) => p,
                    }
                } else {
                    0
                };
                let edges_off = *edges_off + 4 * self.lo;
                if let Some(bytes) = mapped {
                    SeenIter::V2Mapped {
                        bytes,
                        v: lm.v,
                        edges_off,
                        cnt_ov_idx_off: *cnt_ov_idx_off,
                        cnt_ov_val_off: *cnt_ov_val_off,
                        n_ov_cnt: *n_ov_cnt,
                        ov_pos,
                        edge_idx: self.lo,
                        rem,
                    }
                } else if rem <= SEEN_SMALL_CHUNK {
                    SeenIter::V2Small {
                        raw: &lm.raw,
                        v: lm.v,
                        edges_off,
                        cnt_ov_idx_off: *cnt_ov_idx_off,
                        cnt_ov_val_off: *cnt_ov_val_off,
                        n_ov_cnt: *n_ov_cnt,
                        ov_pos,
                        edge_idx: self.lo,
                        rem,
                        buf: [0u8; SEEN_SMALL_CHUNK * 4],
                        pos: 0,
                        len: 0,
                        ov: None,
                        ov_buf_pos: 0,
                        ov_buf_len: 0,
                    }
                } else {
                    SeenIter::V2Chunk {
                        raw: &lm.raw,
                        v: lm.v,
                        edges_off,
                        cnt_ov_idx_off: *cnt_ov_idx_off,
                        cnt_ov_val_off: *cnt_ov_val_off,
                        n_ov_cnt: *n_ov_cnt,
                        ov_pos,
                        edge_idx: self.lo,
                        rem,
                        buf: None,
                        pos: 0,
                        len: 0,
                        ov: None,
                        ov_buf_pos: 0,
                        ov_buf_len: 0,
                    }
                }
            }
        }
    }

    /// The kept-bigram part (k - d) / tot of a successor with count `k`.
    pub fn kept(&self, k: u32) -> f64 {
        (k as f64 - self.lm.d) / self.tot
    }

    /// Kept-bigram (`k != 0`, without trigram or class backoff) coarse pre-ranking score used for top-K prefiltering.
    #[cfg(test)]
    pub(crate) fn word_kept(&self, cfg: Scoring, wid: u32, k: u32, lp: f64) -> f64 {
        let pb = self.lm.kn_blend(self.lm.kn_beta_of(cfg), Some(wid), pow10(lp));
        word_term(cfg.lam, self.kept(k) + self.back * pb, lp)
    }

    /// B(w): the back-off distribution for the word `w` with single-word term `pb` and no class mixing when either word has no class.
    #[cfg(test)]
    pub fn base(&self, w: Option<u32>, pb: f64) -> f64 {
        if let (Some(c), Some(cv), Some(w)) = (&self.lm.classes, self.cv, w) {
            let cw = c.cls(w as usize);
            if cw != NO_CLASS {
                return self.mixed(pb, c.pc(cv, cw as usize), c.emit(w as usize));
            }
        }
        pb
    }

    /// `base` of a word that has a class, in a context that has one: `pc` = Pc[class of the context][class of the word], `emit` = the word's share of its class.
    #[inline]
    pub(crate) fn mixed(&self, pb: f64, pc: f64, emit: f64) -> f64 {
        let (m1, mu) = self.mix();
        m1 * pb + mu * pc * emit
    }

    /// What a seen successor with count `k` adds to the context's seen total (`digits::Scorer::lp_z_run`): its probability, less the
    /// `back * base` that the prefix's own sum already has for it.
    #[inline]
    pub(crate) fn seen_term(&self, k: u32, pb: f64, base: f64) -> f64 {
        self.kept(k) + self.back * (pb - base)
    }

    /// Pc[class of the context][every class], `None` when the context has no class.
    pub(crate) fn pc_row(&self) -> Option<Vec<f64>> {
        Some(self.lm.classes.as_ref()?.pc_row(self.cv?))
    }

    /// `(1 - mu, mu)` of the class mixing.
    pub fn mix(&self) -> (f64, f64) {
        self.lm.classes.as_ref().map_or((1.0, 0.0), |c| (1.0 - c.mu, c.mu))
    }

    /// Pc[cv][cw] of the context's class against the class `cw`, `None` when the context has no class.
    #[cfg(test)]
    pub fn pc(&self, cw: usize) -> Option<f64> {
        Some(self.lm.classes.as_ref()?.pc(self.cv?, cw))
    }
}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], LmError> {
        if n > self.0.len() {
            return Err(LmError::Format);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn arr<const K: usize>(&mut self) -> Result<[u8; K], LmError> {
        self.take(K)?.try_into().map_err(|_| LmError::Format)
    }
    fn u16(&mut self) -> Result<u16, LmError> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Result<u32, LmError> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64, LmError> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Result<f64, LmError> {
        Ok(f64::from_le_bytes(self.arr()?))
    }
}

impl Lm {
    /// SHA-256 (hex) of the model file this `Lm` was parsed from.
    pub fn sha256(&self) -> &str {
        &self.sha
    }

    /// Cheap fingerprint of the loaded model (sizes of its tables), to tell two models apart.
    pub fn identity(&self) -> (u64, usize, usize) {
        (self.n, self.v + 1, self.e)
    }

    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        self.raw.is_block_cached()
    }

    #[cfg(test)]
    pub(crate) fn is_mapped(&self) -> bool {
        self.raw.is_mapped()
    }

    /// The bytes of the two tables built when the model is parsed (`core_size` prints them): the word-offset table and the contexts'
    /// back-off weights; and how many of those weights are NaN or infinite. For `SJLM0002` (embedded dense tables, zero heap index tables,
    /// finite back-off validated on load), always returns `([("voff", 0), ("ctx_back", 0)], 0)`.
    #[cfg(test)]
    pub(crate) fn index_bytes(&self) -> ([(&'static str, usize); 2], usize) {
        match &self.layout {
            LmLayout::V1 { voff, ctx_back, .. } => {
                ([("voff", voff.heap_bytes()), ("ctx_back", ctx_back.heap_bytes())], (0..self.c).filter(|&i| !ctx_back.get(i).is_finite()).count())
            }
            LmLayout::V2 { .. } => ([("voff", 0), ("ctx_back", 0)], 0),
        }
    }

    /// Where this model's word offsets and back-off weights are (docs/spec/models.md §2.4): `mmap` (read on demand from a file-backed
    /// `<model>.sjli` on `SJLM0001` or from a file-backed `SJLM0002` via `BlockFile` + `BlockCache`; `"mmap"` label preserved for
    /// CLI/eval/test compatibility) or `text` (built on the heap / in-memory buffer).
    pub fn index_source(&self) -> &'static str {
        match &self.layout {
            LmLayout::V1 { voff, .. } => match voff {
                IdxTab::Mapped { img, .. } if matches!(**img, MappedBytes::Cached(_)) => "mmap",
                _ => "text",
            },
            LmLayout::V2 { .. } => match self.raw {
                MappedBytes::Cached(_) => "mmap",
                MappedBytes::Mem(_) => "text",
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn lmidx_is_block_cached(&self) -> bool {
        match &self.layout {
            LmLayout::V1 { voff, .. } => matches!(voff, IdxTab::Mapped { img, .. } if img.is_block_cached()),
            LmLayout::V2 { .. } => self.raw.is_block_cached(),
        }
    }

    /// Total heap bytes held by this model's 4 KiB fence tables (including any loaded trigram tables).
    #[cfg(test)]
    pub(crate) fn fence_heap_bytes(&self) -> usize {
        let f32 = |x: &Option<FenceU32>| x.as_ref().map_or(0, FenceU32::heap_bytes);
        let fb = |x: &Option<FenceBytes>| x.as_ref().map_or(0, FenceBytes::heap_bytes);
        let own = match &self.layout {
            LmLayout::V1 { vocab_fence, ctx_id_fence, nxt_fence, .. } => {
                fb(vocab_fence) + f32(ctx_id_fence) + f32(nxt_fence)
            }
            LmLayout::V2 { vocab_fence, edges_fence, uni_ov_fence, tot_ov_fence, cnt_ov_fence, hi_idx_fence, .. } => {
                fb(vocab_fence)
                    + edges_fence.as_ref().map_or(0, FenceU32Low24::heap_bytes)
                    + f32(uni_ov_fence)
                    + f32(tot_ov_fence)
                    + f32(cnt_ov_fence)
                    + f32(hi_idx_fence)
            }
        };
        let tf = self.tri_arc(Profile::Formal);
        let tc = self.tri_arc(Profile::Chat);
        let tri_bytes = match (&tf, &tc) {
            (Some(f), Some(c)) if Arc::ptr_eq(f, c) => f.fence_heap_bytes(),
            (f, c) => f.as_deref().map_or(0, Tri::fence_heap_bytes) + c.as_deref().map_or(0, Tri::fence_heap_bytes),
        };
        own + tri_bytes
    }

    /// Own fence bytes only (excluding trigram tables), useful for per-model assertions.
    #[cfg(test)]
    pub(crate) fn own_fence_heap_bytes(&self) -> usize {
        let f32 = |x: &Option<FenceU32>| x.as_ref().map_or(0, FenceU32::heap_bytes);
        let fb = |x: &Option<FenceBytes>| x.as_ref().map_or(0, FenceBytes::heap_bytes);
        match &self.layout {
            LmLayout::V1 { vocab_fence, ctx_id_fence, nxt_fence, .. } => {
                fb(vocab_fence) + f32(ctx_id_fence) + f32(nxt_fence)
            }
            LmLayout::V2 { vocab_fence, edges_fence, uni_ov_fence, tot_ov_fence, cnt_ov_fence, hi_idx_fence, .. } => {
                fb(vocab_fence)
                    + edges_fence.as_ref().map_or(0, FenceU32Low24::heap_bytes)
                    + f32(uni_ov_fence)
                    + f32(tot_ov_fence)
                    + f32(cnt_ov_fence)
                    + f32(hi_idx_fence)
            }
        }
    }

    /// Whether the two tables are read from index bytes (a mapped file or an image in memory) rather than built.
    #[cfg(test)]
    pub(crate) fn index_is_view(&self) -> bool {
        match &self.layout {
            LmLayout::V1 { voff, ctx_back, .. } => matches!((voff, ctx_back), (IdxTab::Mapped { .. }, IdxTab::Mapped { .. })),
            LmLayout::V2 { .. } => true,
        }
    }

    /// Whether `o`'s word offsets and back-off weights are this model's, element by element (the weights by their bits): the first difference.
    #[cfg(test)]
    pub(crate) fn index_same_as(&self, o: &Lm) -> Result<(), String> {
        let (LmLayout::V1 { voff: v1, ctx_back: b1, .. }, LmLayout::V1 { voff: v2, ctx_back: b2, .. }) = (&self.layout, &o.layout) else {
            return Err("index_same_as is only for SJLM0001".into());
        };
        if (self.v, self.c) != (o.v, o.c) {
            return Err("V or C".into());
        }
        if let Some(i) = (0..=self.v).find(|&i| v1.get(i) != v2.get(i)) {
            return Err(format!("voff[{i}]"));
        }
        if let Some(i) = (0..self.c).find(|&i| b1.get(i).to_bits() != b2.get(i).to_bits()) {
            return Err(format!("ctx_back[{i}]"));
        }
        Ok(())
    }

    /// The image of this model's `.sjli` index file (`Some(...)` for `SJLM0001`, `None` for `SJLM0002` which embeds its tables).
    pub(crate) fn index_image(&self) -> Option<Vec<u8>> {
        let LmLayout::V1 { voff, ctx_back, .. } = &self.layout else {
            return None;
        };
        let mut sha = [0u8; 32];
        // `sha` is 64 hex digits, taken when the model was parsed.
        for (i, pair) in self.sha.as_bytes().chunks_exact(2).take(32).enumerate() {
            sha[i] = std::str::from_utf8(pair).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0);
        }
        Some(lmidx::encode(&sha, (0..self.v + 1).map(|i| voff.get(i)), (0..self.c).map(|i| ctx_back.get(i))))
    }

    #[cfg(test)]
    pub(crate) fn classes_is_mapped(&self) -> Option<bool> {
        self.classes.as_ref().map(|c| c.raw.is_mapped())
    }

    #[cfg(test)]
    pub(crate) fn classes_is_block_cached(&self) -> Option<bool> {
        self.classes.as_ref().map(|c| c.raw.is_block_cached())
    }

    #[cfg(test)]
    pub(crate) fn kn_is_mapped(&self) -> Option<bool> {
        self.kn.as_ref().map(|k| k.raw.is_mapped())
    }

    #[cfg(test)]
    pub(crate) fn kn_is_block_cached(&self) -> Option<bool> {
        self.kn.as_ref().map(|k| k.raw.is_block_cached())
    }

    #[cfg(test)]
    pub(crate) fn tri_is_block_cached(&self, profile: Profile) -> Option<bool> {
        self.tri_of_profile(profile).map(Tri::is_block_cached)
    }

    /// Per file this `Lm` reads (SPEEDFIRST-FULLMAP §2.2): `Some(true)` a whole-file mapping, `Some(false)` read through `BlockCache`,
    /// `None` not loaded or in memory.
    #[cfg(test)]
    pub(crate) fn file_backings(&self) -> Vec<(&'static str, Option<bool>)> {
        let idx = match &self.layout {
            LmLayout::V1 { voff: IdxTab::Mapped { img, .. }, .. } => img.whole_mapped(),
            _ => None,
        };
        let tf = self.tri_arc(Profile::Formal);
        let tc = self.tri_arc(Profile::Chat);
        let shared_tri = match (&tf, &tc) {
            (Some(f), Some(c)) => Arc::ptr_eq(f, c),
            _ => false,
        };
        vec![
            ("bigram.sjlm", self.raw.whole_mapped()),
            ("bigram.sjli", idx),
            ("classes.sjc", self.classes.as_ref().and_then(|c| c.raw.whole_mapped())),
            ("kn.sjkn", self.kn.as_ref().and_then(|k| k.raw.whole_mapped())),
            ("trigram.sjt3", tf.as_deref().and_then(Tri::whole_mapped)),
            ("trigram-chat.sjt3", if shared_tri { None } else { tc.as_deref().and_then(Tri::whole_mapped) }),
        ]
    }

    /// The model at `path` and the `classes.sjc` beside it (docs/spec/models.md §2.2). A missing or mismatching class
    /// file is an error, never a silent fallback. A `kn.sjkn` beside the model switches the Kneser-Ney term on
    /// (docs/spec/decoder.md §3.3); one that does not match the model is an error too.
    pub fn load(path: &Path) -> Result<Lm, LmError> {
        Lm::load_with(path, true, true)
    }

    /// The model without the class term (`--no-classes`); a `kn.sjkn` beside it is still read.
    pub fn load_without_classes(path: &Path) -> Result<Lm, LmError> {
        Lm::load_with(path, false, true)
    }

    /// `load` with the class file (`classes`) and the Kneser-Ney side file (`kn`) each optional (`--no-classes`, `--no-kn`).
    /// With `kn` on, no `kn.sjkn` path is simply off; one that exists (a dangling symlink included) but cannot be
    /// read or does not match is `KnSide`, never ignored. The trigram tables beside the model (`trigram.sjt3`, `trigram-chat.sjt3`) are read the same way.
    pub fn load_with(path: &Path, classes: bool, kn: bool) -> Result<Lm, LmError> {
        Lm::load_opts(path, classes, kn, &[Profile::Chat, Profile::Formal])
    }

    /// `load_with` with the trigram tables optional too: only the tables of the profiles in `tri` are read (`&[]` for `--no-tri`, one
    /// profile for the CLI, `&[Profile::Chat, Profile::Formal]` for the engine). For such a profile, a table file (`trigram.sjt3`
    /// formal, `trigram-chat.sjt3` chat) that exists (a dangling symlink included) but cannot be read or does not match the model is
    /// `TriTable`; no such path is off.
    ///
    /// The model's index file is never read here (`load_indexed` and `load_indexed_for_profile` are the entries that read it): a `.sjli` beside the model plays no part.
    pub fn load_opts(path: &Path, classes: bool, kn: bool, tri: &[Profile]) -> Result<Lm, LmError> {
        Lm::load_full(path, classes, kn, tri, None, AssetMode::MemoryFirst)
    }

    /// `load` for the engine's main model, with the word offsets and the back-off weights read in place from the model's index file
    /// (`idx`; docs/spec/models.md §2.4) instead of built on the heap. The parse checks every element of the file against the model; a
    /// file that fails anything is `LmError::Index(kind)`, never the heap tables instead.
    pub fn load_indexed(path: &Path, idx: LmIdxFrom<'_>) -> Result<Lm, LmError> {
        Lm::load_full(path, true, true, &[Profile::Chat, Profile::Formal], Some(idx), AssetMode::MemoryFirst)
    }

    /// `load_opts` in load mode `mode` (docs/spec/c-abi.md §5.6): with `AssetMode::SpeedFirst` every file it reads is mapped whole for the
    /// `Lm`'s life (the evaluation CLI's `--asset-mode`, `ColloquialTable::load_mode`). The checks and every value read are the same.
    pub fn load_opts_mode(path: &Path, classes: bool, kn: bool, tri: &[Profile], mode: AssetMode) -> Result<Lm, LmError> {
        Lm::load_full(path, classes, kn, tri, None, mode)
    }

    /// `load_indexed` of the model alone (no class file, no Kneser-Ney side file, no trigram table): what checks an index file.
    pub(crate) fn load_plain_indexed(path: &Path, idx: LmIdxFrom<'_>) -> Result<Lm, LmError> {
        Lm::load_full(path, false, false, &[], Some(idx), AssetMode::MemoryFirst)
    }

    fn load_full(path: &Path, classes: bool, kn: bool, tri: &[Profile], idx: Option<LmIdxFrom<'_>>, mode: AssetMode) -> Result<Lm, LmError> {
        Ok(Lm::load_full_inner(path, classes, kn, tri, idx, mode)?.0)
    }

    fn load_full_inner(path: &Path, classes: bool, kn: bool, tri: &[Profile], idx: Option<LmIdxFrom<'_>>, mode: AssetMode) -> Result<(Lm, bool), LmError> {
        let model = staged_or_empty(path, mode)?;
        // SEC-SJLM2-05: detect SJLM0002 before touching any `.sjli` file.
        // Beside ignores `.sjli` (zero stat/open); explicit File/Image rejects with UnsupportedModel.
        let is_v2 = model.starts_with(MAGIC_V2);
        let idx = if is_v2 {
            match idx {
                None | Some(LmIdxFrom::Beside) => None,
                Some(LmIdxFrom::File(_) | LmIdxFrom::Image(_)) => return Err(LmError::Index(LmIdxError::UnsupportedModel)),
            }
        } else {
            match idx {
                None => None,
                Some(LmIdxFrom::Image(b)) => Some(StagedBytes::Mem(b)),
                Some(LmIdxFrom::File(f)) => Some(lmidx::open(f, model.len() as u64, mode).map_err(LmError::Index)?),
                Some(LmIdxFrom::Beside) => {
                    let side = path.with_extension(lmidx::EXT);
                    if side == path {
                        None
                    } else {
                        // `symlink_metadata`: only no entry at all means the heap tables (as for the lexicon file).
                        match std::fs::symlink_metadata(&side) {
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                            _ => Some(lmidx::open(&side, model.len() as u64, mode).map_err(LmError::Index)?),
                        }
                    }
                }
            }
        };
        // Parse and seal (or drop on error) the main model and any index first so their staged fd/section handles are released before
        // opening `classes.sjc`, while still checking `classes.sjc`'s open error before unpacking `lm_res` to preserve exact error precedence
        // (e.g. 0-byte model + missing `classes.sjc` -> `LmError::Io`).
        let lm_res = Lm::parse_staged_idx(model, idx);
        let mut lm = if classes {
            let c = staged_or_empty(&path.with_file_name("classes.sjc"), mode)?;
            let mut lm = lm_res?;
            lm.add_classes_staged(c)?;
            lm
        } else {
            lm_res?
        };
        if kn {
            if let Some(side) = beside(path, "kn.sjkn").map_err(|_| LmError::KnSide)? {
                // SAFETY: same read-only staging contract as the model and trigram tables; tools/kn_cont.py and install paths replace by rename.
                let staged = unsafe { StagedBytes::open_staged_mode(&side, None, mode) }.map_err(|_| LmError::KnSide)?;
                lm.add_kn_staged(staged)?;
            }
        }
        let mut shared_formal: Option<Arc<Tri>> = None;
        let mut chat_used_unified = false;
        for &profile in tri {
            // Validated via TempMapped then switched to BlockFile + BlockCache (docs/spec/decoder.md §3.5), or speed first kept mapped. The same "exists" test as `beside`.
            // Formal always reads `trigram.sjt3`. Chat checks `trigram-chat.sjt3` first (backward compat) and falls back to unified `trigram.sjt3` without opening twice.
            if let Some(side) = beside(path, tri_file(profile)).map_err(|_| LmError::TriTable)? {
                if profile == Profile::Formal {
                    if let Some(arc) = shared_formal.as_ref() {
                        lm.tri_formal = TriSlot::Loaded(Some(Arc::clone(arc)));
                        continue;
                    }
                }
                // SAFETY: nothing rewrites this file in place while `TempMapped` is alive. The App's Resources and a user's data/lm are
                // replaced only by rename (scripts/install-ime.sh, the installer, the Homebrew cask), and tools/build_trigram.py writes a
                // temp file and renames it onto the target.
                let staged = unsafe { StagedBytes::open_staged_mode(&side, None, mode) }.map_err(|_| LmError::TriTable)?;
                let arc = Arc::new(Tri::parse_staged(staged, lm.v, &lm.sha)?);
                match profile {
                    Profile::Formal => {
                        shared_formal = Some(Arc::clone(&arc));
                        lm.tri_formal = TriSlot::Loaded(Some(arc));
                    }
                    Profile::Chat => lm.tri_chat = TriSlot::Loaded(Some(arc)),
                }
            } else if profile == Profile::Chat {
                if let Some(arc) = shared_formal.as_ref() {
                    lm.tri_chat = TriSlot::Loaded(Some(Arc::clone(arc)));
                    chat_used_unified = true;
                } else if let Some(side) = beside(path, tri_file(Profile::Formal)).map_err(|_| LmError::TriTable)? {
                    // SAFETY: nothing rewrites this file in place while `TempMapped` is alive. The App's Resources and a user's data/lm are
                    // replaced only by rename (scripts/install-ime.sh, the installer, the Homebrew cask), and tools/build_trigram.py writes a
                    // temp file and renames it onto the target.
                    let staged = unsafe { StagedBytes::open_staged_mode(&side, None, mode) }.map_err(|_| LmError::TriTable)?;
                    let arc = Arc::new(Tri::parse_staged(staged, lm.v, &lm.sha)?);
                    shared_formal = Some(Arc::clone(&arc));
                    lm.tri_chat = TriSlot::Loaded(Some(arc));
                    chat_used_unified = true;
                }
            }
        }
        Ok((lm, chat_used_unified))
    }

    /// SJKN0002 bytes (docs/spec/decoder.md §3.3): magic, V, the model's SHA-256, θ, β, sum of N', N[V]. Checked
    /// (all `KnSide`): magic, V, the hash of the model this `Lm` was parsed from, exact length, β in [0, 1], and the
    /// header sum of N' between the largest N' and the sum of all N' over ids >= 2 (a correct file always is: the sum counts
    /// each variant class once). Turns the Kneser-Ney term on.
    pub fn add_kn(&mut self, side: &[u8]) -> Result<(), LmError> {
        self.add_kn_staged(StagedBytes::Mem(side.to_vec()))
    }

    fn add_kn_staged(&mut self, side: StagedBytes) -> Result<(), LmError> {
        let bad = |_| LmError::KnSide;
        let (theta, beta, total) = {
            let mut r = Rd(&side);
            if r.take(8).map_err(bad)? != KN_MAGIC {
                return Err(LmError::KnSide);
            }
            let v = r.u32().map_err(bad)? as usize;
            let want: String = r.take(32).map_err(bad)?.iter().map(|b| format!("{b:02x}")).collect();
            let (theta, beta, total) = (r.u32().map_err(bad)?, r.f64().map_err(bad)?, r.u64().map_err(bad)?);
            let want_len = v.checked_mul(4).and_then(|n| KN_N.checked_add(n)).ok_or(LmError::KnSide)?;
            if v != self.v || want != self.sha || !(0.0..=1.0).contains(&beta) || side.len() != want_len {
                return Err(LmError::KnSide);
            }
            let (mut max, mut sum) = (0u64, 0u128);
            for id in 2..v {
                let n = le_u32(&side, KN_N + 4 * id) as u64 + 1;
                max = max.max(n);
                sum += n as u128;
            }
            if total == 0 || total < max || total as u128 > sum {
                return Err(LmError::KnSide);
            }
            (theta, beta, total)
        };
        // Eagerly compute SHA-256 before `into_cached()` drops `TempMapped` so `TinyLm::load_paired` -> `kn_sha256()` needs zero runtime I/O.
        let sha = crate::eval::sha256(&side);
        let sha8: String = sha[..4].iter().map(|b| format!("{b:02x}")).collect();
        let kn = Kn { beta, theta, total, raw: side.into_cached(), hashed: (sha, sha8) };
        self.kn = Some(kn);
        Ok(())
    }

    /// The summary-line suffix `+kn:<side file sha8>:θ<θ>:β<β>` (same text as reference/proto/lm_eval.py) with the β `profile` scores
    /// with (`kn_beta`); `None` when the Kneser-Ney term is off. The side file's hash is computed eagerly in `add_kn_staged` before `into_cached()`.
    pub fn kn_tag(&self, profile: Profile) -> Option<String> {
        let k = self.kn.as_ref()?;
        Some(format!("+kn:{}:θ{}:β{}", k.hashed().1, k.theta, fmt_g(kn_beta(k, Some(profile)))))
    }

    /// SHA-256 of the whole side file, from the bytes `add_kn` checked (never read again); `None` when no `kn.sjkn` is
    /// loaded. A version 4 `.sjtl` records this value (docs/spec/models.md §3.5, §8.1; export_sjtl.py `--kn-side` writes
    /// Python's `hashlib.sha256` of the same file), and `TinyLm::load_paired` compares all 32 bytes.
    pub fn kn_sha256(&self) -> Option<[u8; 32]> {
        self.kn.as_ref().map(|k| k.hashed().0)
    }

    /// `load` with `active`'s trigram table mapped and verified immediately, and the other profile's table deferred
    /// until `Lm::ensure_tri` is called (TRIGRAM-SLIM-2A, A0a).
    ///
    /// Retained as a public/test API without `.sjli` index loading; `Engine::load_lm` uses [`Lm::load_indexed_for_profile`].
    pub fn load_for_profile(path: &Path, active: Profile) -> Result<Lm, LmError> {
        Lm::load_lazy(path, true, true, active, None, AssetMode::MemoryFirst)
    }

    /// `load_for_profile` with the model's index file read as `load_indexed` reads it (docs/spec/models.md §2.4): the engine's main model.
    pub fn load_indexed_for_profile(path: &Path, idx: LmIdxFrom<'_>, active: Profile) -> Result<Lm, LmError> {
        Lm::load_indexed_for_profile_mode(path, idx, active, AssetMode::MemoryFirst)
    }

    /// `load_indexed_for_profile` in load mode `mode` (docs/spec/c-abi.md §5.6): with `AssetMode::SpeedFirst` the model, its index file,
    /// classes.sjc, kn.sjkn and both trigram tables (the deferred one too, when `ensure_tri` opens it) are mapped whole for the `Lm`'s
    /// life instead of read through `BlockCache` (SPEEDFIRST-FULLMAP §1.1). The checks and every value read are the same in both modes.
    pub fn load_indexed_for_profile_mode(path: &Path, idx: LmIdxFrom<'_>, active: Profile, mode: AssetMode) -> Result<Lm, LmError> {
        Lm::load_lazy(path, true, true, active, Some(idx), mode)
    }

    /// `load_opts` for a single active profile with the inactive profile deferred (`TriSlot::Deferred`, zero syscalls/mmap until `ensure_tri`).
    #[cfg(test)]
    pub(crate) fn load_opts_lazy(path: &Path, classes: bool, kn: bool, active: Profile) -> Result<Lm, LmError> {
        Lm::load_lazy(path, classes, kn, active, None, AssetMode::MemoryFirst)
    }

    fn load_lazy(path: &Path, classes: bool, kn: bool, active: Profile, idx: Option<LmIdxFrom<'_>>, mode: AssetMode) -> Result<Lm, LmError> {
        let (mut lm, chat_used_unified) = Lm::load_full_inner(path, classes, kn, &[active], idx, mode)?;
        let other = match active {
            Profile::Chat => Profile::Formal,
            Profile::Formal => Profile::Chat,
        };
        let slot = if active == Profile::Chat && chat_used_unified {
            // Active Chat already loaded unified `trigram.sjt3`; share the same `Arc<Tri>` for Formal with zero extra I/O.
            TriSlot::Loaded(lm.tri_arc(Profile::Chat))
        } else {
            let fallback = if other == Profile::Chat { lm.tri_arc(Profile::Formal) } else { None };
            TriSlot::Deferred { path: path.with_file_name(tri_file(other)), fallback, mode, cell: OnceLock::new() }
        };
        match other {
            Profile::Chat => lm.tri_chat = slot,
            Profile::Formal => lm.tri_formal = slot,
        }
        Ok(lm)
    }

    /// Materialize a deferred trigram table for `profile` (no-op when already loaded or absent).
    /// A missing file (`NotFound`) resolves cleanly to the unified `trigram.sjt3` fallback (for `Chat`, if Formal already loaded it)
    /// or `None` (trigram off for that profile); an existing but corrupt, mismatched, or dangling-symlink file caches the failure
    /// and returns `Err(LmError::TriTable)`.
    pub fn ensure_tri(&self, profile: Profile) -> Result<(), LmError> {
        let slot = match profile {
            Profile::Chat => &self.tri_chat,
            Profile::Formal => &self.tri_formal,
        };
        match slot {
            TriSlot::Loaded(_) => Ok(()),
            TriSlot::Deferred { path, fallback, mode, cell } => {
                let res = cell.get_or_init(|| match std::fs::symlink_metadata(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(fallback.clone()),
                    Err(_) => Err(()),
                    Ok(_) => {
                        // SAFETY: same read-only staging contract as `load_opts` (docs/spec/models.md §2.2).
                        let staged = unsafe { StagedBytes::open_staged_mode(path, None, *mode) }.map_err(|_| ())?;
                        let tri = Tri::parse_staged(staged, self.v, &self.sha).map_err(|_| ())?;
                        Ok(Some(Arc::new(tri)))
                    }
                });
                match res {
                    Ok(_) => Ok(()),
                    Err(()) => Err(LmError::TriTable),
                }
            }
        }
    }

    /// SJT30001 or SJT30002 bytes (docs/spec/models.md §3.4; layout in core/src/trigram.rs), taken over without a copy (`load_opts` maps the file instead). Checked (all `TriTable`): magic,
    /// V, the hash of the model this `Lm` was parsed from, D, exact length, and all structural/value invariants.
    /// Turns the trigram level on for `profile` (the formal table is `trigram.sjt3`, the chat one `trigram-chat.sjt3`).
    pub fn add_tri_for(&mut self, profile: Profile, table: Vec<u8>) -> Result<(), LmError> {
        self.add_tri_staged(profile, StagedBytes::Mem(table))
    }

    fn add_tri_staged(&mut self, profile: Profile, table: StagedBytes) -> Result<(), LmError> {
        let t = TriSlot::Loaded(Some(Arc::new(Tri::parse_staged(table, self.v, &self.sha)?)));
        match profile {
            Profile::Chat => self.tri_chat = t,
            Profile::Formal => self.tri_formal = t,
        }
        Ok(())
    }

    /// The `Arc<Tri>` `profile` currently holds; `None` when none is loaded (or still deferred).
    fn tri_arc(&self, profile: Profile) -> Option<Arc<Tri>> {
        let slot = match profile {
            Profile::Chat => &self.tri_chat,
            Profile::Formal => &self.tri_formal,
        };
        match slot {
            TriSlot::Loaded(opt) => opt.clone(),
            TriSlot::Deferred { cell, .. } => cell.get().and_then(|r| r.as_ref().ok()).and_then(|o| o.clone()),
        }
    }

    /// The table `profile` scores with; `None` when none is loaded (or still deferred).
    fn tri_of_profile(&self, profile: Profile) -> Option<&Tri> {
        let slot = match profile {
            Profile::Chat => &self.tri_chat,
            Profile::Formal => &self.tri_formal,
        };
        match slot {
            TriSlot::Loaded(opt) => opt.as_deref(),
            TriSlot::Deferred { cell, .. } => cell.get().and_then(|r| r.as_ref().ok()).and_then(|o| o.as_deref()),
        }
    }

    /// Whether `profile`'s trigram table is currently loaded in memory/mapped (false when absent or still deferred).
    pub fn tri_loaded(&self, profile: Profile) -> bool {
        self.tri_of_profile(profile).is_some()
    }

    /// Whether `profile`'s trigram table is still deferred and has not been opened or mapped yet.
    pub fn tri_deferred_pending(&self, profile: Profile) -> bool {
        let slot = match profile {
            Profile::Chat => &self.tri_chat,
            Profile::Formal => &self.tri_formal,
        };
        matches!(slot, TriSlot::Deferred { cell, .. } if cell.get().is_none())
    }

    /// The table `cfg` scores with: its profile's, when one is loaded (a bare lambda has no profile and no table).
    fn tri_table(&self, cfg: Scoring) -> Option<&Tri> {
        self.tri_of_profile(cfg.profile?)
    }

    /// Whether `cfg` scores with a trigram table.
    pub fn uses_tri(&self, cfg: Scoring) -> bool {
        self.tri_table(cfg).is_some()
    }

    /// Whether the loaded trigram table of `profile` is a file mapping (`None`: no table). For the tests of `load_opts`.
    #[cfg(test)]
    pub(crate) fn tri_is_mapped(&self, profile: Profile) -> Option<bool> {
        self.tri_of_profile(profile).map(Tri::is_mapped)
    }

    /// The summary-line suffix `+tri:<table sha8>` of `profile`'s table (same text as reference/proto/lm_eval.py); `None` without a
    /// table. The file is hashed on the first call. Whether a profile scores with the table is `uses_tri(scoring(profile))`.
    pub fn tri_tag(&self, profile: Profile) -> Option<&str> {
        self.tri_of_profile(profile).map(Tri::tag)
    }

    /// How `profile` scores a decoded word (docs/spec/decoder.md §3.4, §3.6): the bigram with the side file (β by
    /// `kn_beta`: chat the file's, formal `FORMAL_KN_BETA`), and the trigram level on when the table of that profile is loaded. Only
    /// decoding, `Engine::total_score`, the prediction row (`word_by_id`) and the digit scores (`unigram_back`) take this; the last two use
    /// its lambda and beta, never the table.
    pub fn scoring(&self, profile: Profile) -> Scoring {
        Scoring { lam: profile.lambda(), profile: Some(profile) }
    }

    /// The Kneser-Ney beta `cfg` applies; `None` without a side file.
    fn kn_beta_of(&self, cfg: Scoring) -> Option<f64> {
        self.kn.as_ref().map(|k| kn_beta(k, cfg.profile))
    }

    /// Model bytes plus classes.sjc bytes: magic, the model's SHA-256, the vocabulary size and the exact length must match.
    pub fn parse_with_classes(model: &[u8], classes: &[u8]) -> Result<Lm, LmError> {
        Lm::parse_staged_with_classes(StagedBytes::Mem(model.to_vec()), StagedBytes::Mem(classes.to_vec()))
    }

    fn parse_staged_with_classes(model: StagedBytes, classes: StagedBytes) -> Result<Lm, LmError> {
        let mut lm = Lm::parse_staged(model)?;
        lm.add_classes_staged(classes)?;
        Ok(lm)
    }

    fn add_classes_staged(&mut self, classes: StagedBytes) -> Result<(), LmError> {
        let (k3, mu, cls_off, emit_off, pc_off) = {
            let total_len = classes.len();
            let mut r = Rd(&classes);
            if r.take(8)? != CLASS_MAGIC {
                return Err(LmError::Format);
            }
            let want: String = r.take(32)?.iter().map(|b| format!("{b:02x}")).collect();
            let (k, mu, v) = (r.u32()? as usize, r.f64()?, r.u32()? as usize);
            if want != self.sha || v != self.v || !(0.0..=1.0).contains(&mu) {
                return Err(LmError::Format);
            }
            let k3 = k.checked_add(3).ok_or(LmError::Format)?;
            let cls_off = total_len - r.0.len();
            let emit_off = cls_off.checked_add(v.checked_mul(2).ok_or(LmError::Format)?).ok_or(LmError::Format)?;
            let pc_off = emit_off.checked_add(v.checked_mul(8).ok_or(LmError::Format)?).ok_or(LmError::Format)?;
            let pc_len = k3.checked_mul(k3).ok_or(LmError::Format)?;
            let want_len = pc_off.checked_add(pc_len.checked_mul(8).ok_or(LmError::Format)?).ok_or(LmError::Format)?;
            if total_len != want_len {
                return Err(LmError::Format);
            }
            // The model hash binds the file to the model, not its numbers: a probability outside [0, 1] or a
            // class id out of range is a malformed file, never a silently wrong ranking.
            let prob_ok = |x: f64| (0.0..=1.0).contains(&x);
            for id in 0..v {
                let cid = le_u16(&classes, cls_off + 2 * id);
                let emit = le_f64(&classes, emit_off + 8 * id);
                if (cid != NO_CLASS && cid as usize >= k3) || !prob_ok(emit) {
                    return Err(LmError::Format);
                }
            }
            for j in 0..pc_len {
                if !prob_ok(le_f64(&classes, pc_off + 8 * j)) {
                    return Err(LmError::Format);
                }
            }
            (k3, mu, cls_off, emit_off, pc_off)
        };
        self.classes = Some(Classes { raw: classes.into_cached(), k3, mu, cls_off, emit_off, pc_off });
        Ok(())
    }

    /// Format in tools/build_lm.py. Beyond magic, sizes and trailing bytes, the invariants the lookups
    /// rely on (sorted vocab and entries, offsets in range, ids below V) are checked so no index can panic.
    pub fn parse(bytes: &[u8]) -> Result<Lm, LmError> {
        Lm::parse_staged(StagedBytes::Mem(bytes.to_vec()))
    }

    fn parse_staged(raw: StagedBytes) -> Result<Lm, LmError> {
        Lm::parse_staged_idx(raw, None)
    }

    /// The model `model` with the index image `idx` (tests: the checks of `parse_staged_idx` without files).
    #[cfg(test)]
    pub(crate) fn parse_indexed(model: &[u8], idx: &[u8]) -> Result<Lm, LmError> {
        Lm::parse_staged_idx(StagedBytes::Mem(model.to_vec()), Some(StagedBytes::Mem(idx.to_vec())))
    }

    /// `parse_staged`, with the word offsets and the back-off weights read from the index bytes `idx` (docs/spec/models.md §2.4) when given,
    /// instead of built. The walk is the same either way: every word's record and every context's entries are read and checked, and the
    /// offset or weight computed for each is pushed (no `idx`) or compared with the file's (`idx`). The order of the file's checks, each
    /// its own `LmIdxError`: (1) with the model's header read and its SHA-256 taken, the file's magic, version, model hash, V and the
    /// word-offset section's place and length (`lmidx::check_head`); (2) each of the V + 1 offsets, all of them before a word is read
    /// through the table; (3) with the model's context count read, C and the back-off section's place, length and padding, and the file's
    /// end (`lmidx::check_back`); (4) each weight, by its bits. All validation and hashing run over `TempMapped` before `raw.into_cached()` and
    /// `idx.into_cached()` unmap the temporary mappings and hand the open handles to `BlockFile`.
    fn parse_staged_idx(raw: StagedBytes, idx: Option<StagedBytes>) -> Result<Lm, LmError> {
        if raw.starts_with(MAGIC_V2) {
            if idx.is_some() {
                return Err(LmError::Index(LmIdxError::UnsupportedModel));
            }
            return Lm::parse_staged_v2(raw);
        }
        let build_fences = matches!(raw, StagedBytes::Staged { .. });
        let total_len = raw.len();
        let (v, n, eos_total, d, built_voff, voff_at, uni_off, ctx_id_off, ctx_tot_off, off_off, c, nxt_off, cnt_off, e, built_back, back_at, vocab_fence, ctx_id_fence, nxt_fence, sha) = {
            let b: &[u8] = &raw;
            let idx_b: Option<&[u8]> = idx.as_deref();
            let mut r = Rd(b);
            if r.take(8)? != MAGIC_V1 {
                return Err(LmError::Format);
            }
            let v = r.u32()? as usize;
            let (n, eos_total, d) = (r.u64()?, r.u64()?, r.f64()?);
            if v < 2 || n == 0 || !d.is_finite() {
                return Err(LmError::Format);
            }
            let v1 = v.checked_add(1).ok_or(LmError::Format)?;
            if v.checked_mul(10).is_none_or(|min| min > r.0.len()) {
                return Err(LmError::Format);
            }
            // The model's SHA-256: taken before the file's first check when there is an index (so a file of another model is named as that), at the end otherwise.
            let mut sha_bytes = None;
            let voff_at = match idx_b {
                Some(x) => {
                    let h = crate::eval::sha256(b);
                    let at = lmidx::check_head(x, &h, v).map_err(LmError::Index)?;
                    sha_bytes = Some(h);
                    Some(at)
                }
                None => None,
            };
            let mut built_voff = Vec::with_capacity(if idx_b.is_some() { 0 } else { v1 });
            // Offset `i` is `pos`: pushed, or compared with the file's.
            let mut offset = |i: usize, pos: usize| -> Result<(), LmError> {
                let pos = u32::try_from(pos).map_err(|_| LmError::Format)?;
                match (idx_b, voff_at) {
                    (Some(x), Some(at)) if crate::le32(x, at + 4 * i) != pos => return Err(LmError::Index(LmIdxError::Voff)),
                    (Some(_), Some(_)) => {}
                    _ => built_voff.push(pos),
                }
                Ok(())
            };
            for i in 0..v {
                offset(i, total_len - r.0.len())?;
                let len = r.u16()? as usize;
                let w = r.take(len)?;
                std::str::from_utf8(w).map_err(|_| LmError::Format)?;
            }
            let uni_off = total_len - r.0.len();
            offset(v, uni_off)?;
            // All V + 1 offsets are the model's own from here on, whichever table holds them: `word` reads through it.
            let voff_at_i = |i: usize| match (idx_b, voff_at) {
                (Some(x), Some(at)) => crate::le32(x, at + 4 * i),
                _ => built_voff[i],
            };
            let word = |i: usize| &b[voff_at_i(i) as usize + 2..voff_at_i(i + 1) as usize];
            if word(0) != b"<s>" || word(1) != b"</s>" {
                return Err(LmError::Format);
            }
            let mut vocab_fb = build_fences.then(|| FenceBytesBuilder::new(0, 0));
            if let Some(fb) = &mut vocab_fb {
                if v > 2 {
                    fb.push(2, voff_at_i(2) as usize + 2, word(2));
                }
            }
            for i in 3..v {
                let wi = word(i);
                if word(i - 1) >= wi {
                    return Err(LmError::Format);
                }
                if let Some(fb) = &mut vocab_fb {
                    fb.push(i, voff_at_i(i) as usize + 2, wi);
                }
            }
            r.take(v.checked_mul(8).ok_or(LmError::Format)?)?;
            let c = r.u32()? as usize;
            let back_at = match idx_b {
                Some(x) => Some(lmidx::check_back(x, v, c).map_err(LmError::Index)?),
                None => None,
            };
            let ctx_id_off = total_len - r.0.len();
            r.take(c.checked_mul(4).ok_or(LmError::Format)?)?;
            let ctx_tot_off = total_len - r.0.len();
            r.take(c.checked_mul(8).ok_or(LmError::Format)?)?;
            let off_off = total_len - r.0.len();
            let c1 = c.checked_add(1).ok_or(LmError::Format)?;
            r.take(c1.checked_mul(4).ok_or(LmError::Format)?)?;
            let e = r.u32()? as usize;
            let nxt_off = total_len - r.0.len();
            r.take(e.checked_mul(4).ok_or(LmError::Format)?)?;
            let cnt_off = total_len - r.0.len();
            r.take(e.checked_mul(4).ok_or(LmError::Format)?)?;
            if !r.0.is_empty() {
                return Err(LmError::Format);
            }
            let vmax = v as u32;
            let off_at = |i: usize| le_u32(b, off_off + 4 * i);
            let ctx_id_at = |i: usize| le_u32(b, ctx_id_off + 4 * i);
            let ctx_tot_at = |i: usize| le_u64(b, ctx_tot_off + 8 * i);
            let nxt_at = |j: usize| le_u32(b, nxt_off + 4 * j);
            let cnt_at = |j: usize| le_u32(b, cnt_off + 4 * j);
            if off_at(0) != 0 || off_at(c) as usize != e {
                return Err(LmError::Format);
            }
            let mut ctx_id_fb = build_fences.then(|| FenceU32Builder::new(ctx_id_off, 4));
            let mut nxt_fb = build_fences.then(|| FenceU32Builder::new(nxt_off, 4));
            let mut built_back = Vec::with_capacity(if back_at.is_some() { 0 } else { c });
            for i in 0..c {
                let cid = ctx_id_at(i);
                let tot = ctx_tot_at(i);
                let lo = off_at(i) as usize;
                let hi = off_at(i + 1) as usize;
                if cid >= vmax || (i > 0 && ctx_id_at(i - 1) >= cid) || tot == 0 || lo > hi || hi > e {
                    return Err(LmError::Format);
                }
                if let Some(fb) = &mut ctx_id_fb {
                    fb.push(i, cid);
                }
                // back(v): sum (count - D) in file order, then divide once.
                let mut kept_sum = 0.0f64;
                for j in lo..hi {
                    let w = nxt_at(j);
                    if w >= vmax || (j > lo && nxt_at(j - 1) >= w) {
                        return Err(LmError::Format);
                    }
                    if let Some(fb) = &mut nxt_fb {
                        fb.push(j, w);
                    }
                    kept_sum += cnt_at(j) as f64 - d;
                }
                let back = 1.0 - kept_sum / (tot as f64);
                match (idx_b, back_at) {
                    // By the bits: the weight a lookup reads is the one this parse computes, on every platform that builds and reads the file.
                    (Some(x), Some(at)) if crate::le64(x, at + 8 * i) != back.to_bits() => return Err(LmError::Index(LmIdxError::CtxBack)),
                    (Some(_), Some(_)) => {}
                    _ => built_back.push(back),
                }
            }
            let sha = match sha_bytes {
                Some(h) => h.iter().map(|byte| format!("{byte:02x}")).collect(),
                None => crate::eval::sha256_hex(b),
            };
            let vocab_fence = vocab_fb.and_then(FenceBytesBuilder::finish);
            let ctx_id_fence = ctx_id_fb.and_then(|fb| fb.finish(c));
            let nxt_fence = nxt_fb.and_then(|fb| fb.finish(e));
            (v, n, eos_total, d, built_voff, voff_at, uni_off, ctx_id_off, ctx_tot_off, off_off, c, nxt_off, cnt_off, e, built_back, back_at, vocab_fence, ctx_id_fence, nxt_fence, sha)
        };
        let cached_idx = idx.map(|x| Arc::new(x.into_cached()));
        let voff = match (&cached_idx, voff_at) {
            (Some(img), Some(off)) => IdxTab::Mapped { img: img.clone(), off },
            _ => IdxTab::Heap(built_voff),
        };
        let ctx_back = match (cached_idx, back_at) {
            (Some(img), Some(off)) => IdxTab::Mapped { img, off },
            _ => IdxTab::Heap(built_back),
        };
        Ok(Lm {
            raw: raw.into_cached(),
            n,
            d,
            p_eos: eos_total as f64 / n as f64,
            v,
            c,
            e,
            layout: LmLayout::V1 {
                voff,
                uni_off,
                ctx_id_off,
                ctx_tot_off,
                off_off,
                nxt_off,
                cnt_off,
                ctx_back,
                vocab_fence,
                ctx_id_fence,
                nxt_fence,
            },
            classes: None,
            sha,
            kn: None,
            tri_formal: TriSlot::Loaded(None),
            tri_chat: TriSlot::Loaded(None),
        })
    }

    /// Strict zero-allocation parser and validator for Dense `SJLM0002` v2.0 (docs/spec/models.md §3.1).
    /// Validates the 96-byte header, exact EOF length via checked arithmetic, vocabulary, unigram, dense contexts,
    /// packed 4-byte edges, overflow tables, and bit-exact `hi_back` (`deg >= 16`) on `&TempMapped` before hashing
    /// and switching to `BlockFile` + 4 KiB `BlockCache`.
    fn parse_staged_v2(raw: StagedBytes) -> Result<Lm, LmError> {
        let build_fences = matches!(raw, StagedBytes::Staged { .. });
        let (v, c, e_total, n, eos_total, d, layout, sha) = {
            let b: &[u8] = &raw;
            if b.len() < HEADER_V2_LEN || &b[..8] != MAGIC_V2 {
                return Err(LmError::Format);
            }
            let v_u32 = le_u32(b, 8);
            let c_u32 = le_u32(b, 12);
            let e_u32 = le_u32(b, 16);
            let flags = le_u32(b, 20);
            let n = le_u64(b, 24);
            let eos_total = le_u64(b, 32);
            let d = le_f64(b, 40);
            let vocab_bytes_u32 = le_u32(b, 48);
            let n_ov_uni_u32 = le_u32(b, 52);
            let n_ov_tot_u32 = le_u32(b, 56);
            let n_ov_cnt_u32 = le_u32(b, 60);
            let n_hi_back_u32 = le_u32(b, 64);
            if flags != 0 || b[68..96].iter().any(|&x| x != 0) {
                return Err(LmError::Format);
            }
            if v_u32 < 2 || (v_u32 as usize) > MAX_VOCAB_V2 {
                return Err(LmError::Format);
            }
            if c_u32 > v_u32 || n_ov_uni_u32 > v_u32 || n_ov_tot_u32 > c_u32 || n_ov_cnt_u32 > e_u32 || n_hi_back_u32 > c_u32 {
                return Err(LmError::Format);
            }
            if n == 0 || !d.is_finite() || d <= 0.0 {
                return Err(LmError::Format);
            }

            // SEC-SJLM2-06: compute exact expected file length in O(1) with checked arithmetic before scanning body or hashing.
            let add_sec = |acc: u64, count: u64, elem: u64| -> Result<u64, LmError> {
                count.checked_mul(elem).and_then(|bytes| acc.checked_add(bytes)).ok_or(LmError::Format)
            };
            let v64 = v_u32 as u64;
            let e64 = e_u32 as u64;
            let vocab_bytes64 = vocab_bytes_u32 as u64;
            let n_ov_uni64 = n_ov_uni_u32 as u64;
            let n_ov_tot64 = n_ov_tot_u32 as u64;
            let n_ov_cnt64 = n_ov_cnt_u32 as u64;
            let n_hi_back64 = n_hi_back_u32 as u64;

            let mut p = HEADER_V2_LEN as u64;
            let voff_off64 = p;
            p = add_sec(p, v64.checked_add(1).ok_or(LmError::Format)?, 4)?;
            let vocab_off64 = p;
            p = add_sec(p, vocab_bytes64, 1)?;
            let uni_low_off64 = p;
            p = add_sec(p, v64, 1)?;
            let uni_ov_idx_off64 = p;
            p = add_sec(p, n_ov_uni64, 4)?;
            let uni_ov_val_off64 = p;
            p = add_sec(p, n_ov_uni64, 8)?;
            let ctx_off_off64 = p;
            p = add_sec(p, v64.checked_add(1).ok_or(LmError::Format)?, 4)?;
            let tot_low_off64 = p;
            p = add_sec(p, v64, 1)?;
            let tot_ov_idx_off64 = p;
            p = add_sec(p, n_ov_tot64, 4)?;
            let tot_ov_val_off64 = p;
            p = add_sec(p, n_ov_tot64, 8)?;
            let edges_off64 = p;
            p = add_sec(p, e64, 4)?;
            let cnt_ov_idx_off64 = p;
            p = add_sec(p, n_ov_cnt64, 4)?;
            let cnt_ov_val_off64 = p;
            p = add_sec(p, n_ov_cnt64, 4)?;
            let hi_idx_off64 = p;
            p = add_sec(p, n_hi_back64, 4)?;
            let hi_back_off64 = p;
            p = add_sec(p, n_hi_back64, 8)?;

            if p != b.len() as u64 {
                return Err(LmError::Format);
            }
            let to_usize = |x: u64| usize::try_from(x).map_err(|_| LmError::Format);
            let v = to_usize(v64)?;
            let c = to_usize(c_u32 as u64)?;
            let e_total = to_usize(e64)?;
            let vocab_bytes = to_usize(vocab_bytes64)?;
            let n_ov_uni = to_usize(n_ov_uni64)?;
            let n_ov_tot = to_usize(n_ov_tot64)?;
            let n_ov_cnt = to_usize(n_ov_cnt64)?;
            let n_hi_back = to_usize(n_hi_back64)?;
            let voff_off = to_usize(voff_off64)?;
            let vocab_off = to_usize(vocab_off64)?;
            let uni_low_off = to_usize(uni_low_off64)?;
            let uni_ov_idx_off = to_usize(uni_ov_idx_off64)?;
            let uni_ov_val_off = to_usize(uni_ov_val_off64)?;
            let ctx_off_off = to_usize(ctx_off_off64)?;
            let tot_low_off = to_usize(tot_low_off64)?;
            let tot_ov_idx_off = to_usize(tot_ov_idx_off64)?;
            let tot_ov_val_off = to_usize(tot_ov_val_off64)?;
            let edges_off = to_usize(edges_off64)?;
            let cnt_ov_idx_off = to_usize(cnt_ov_idx_off64)?;
            let cnt_ov_val_off = to_usize(cnt_ov_val_off64)?;
            let hi_idx_off = to_usize(hi_idx_off64)?;
            let hi_back_off = to_usize(hi_back_off64)?;

            // 1. Vocabulary: voff[0] == 0, voff[V] == vocab_bytes, monotonic bounds before slicing, UTF-8, sentinels, strict order.
            if le_u32(b, voff_off) != 0 || le_u32(b, voff_off + 4 * v) as usize != vocab_bytes {
                return Err(LmError::Format);
            }
            let mut vocab_fb = build_fences.then(|| FenceBytesBuilder::new(0, 0));
            let mut prev_word: Option<&[u8]> = None;
            for i in 0..v {
                let s = le_u32(b, voff_off + 4 * i) as usize;
                let e = le_u32(b, voff_off + 4 * (i + 1)) as usize;
                // SEC-SJLM2-01: bounds check before slicing vocab_data.
                if s > e || e > vocab_bytes {
                    return Err(LmError::Format);
                }
                let wb = &b[vocab_off + s..vocab_off + e];
                std::str::from_utf8(wb).map_err(|_| LmError::Format)?;
                match i {
                    0 => {
                        if wb != b"<s>" {
                            return Err(LmError::Format);
                        }
                    }
                    1 => {
                        if wb != b"</s>" {
                            return Err(LmError::Format);
                        }
                    }
                    _ => {
                        // SEC-SJLM2-09: reject duplicate sentinel tokens in vocab[2..].
                        if wb == b"<s>" || wb == b"</s>" {
                            return Err(LmError::Format);
                        }
                        if let Some(prev) = prev_word {
                            if wb <= prev {
                                return Err(LmError::Format);
                            }
                        }
                        if let Some(fb) = &mut vocab_fb {
                            fb.push(i, vocab_off + s, wb);
                        }
                        prev_word = Some(wb);
                    }
                }
            }

            // 2. Unigram: uni_low[0..2] == 0, exact 1:1 cursor match with uni_ov_idx / uni_ov_val >= 255.
            if b[uni_low_off] != 0 || b[uni_low_off + 1] != 0 {
                return Err(LmError::Format);
            }
            let mut uni_ov_fb = build_fences.then(|| FenceU32Builder::new(uni_ov_idx_off, 4));
            let mut p_uni = 0usize;
            for v_id in 0..v {
                if b[uni_low_off + v_id] == 255 {
                    if p_uni >= n_ov_uni || le_u32(b, uni_ov_idx_off + 4 * p_uni) as usize != v_id {
                        return Err(LmError::Format);
                    }
                    if le_u64(b, uni_ov_val_off + 8 * p_uni) < 255 {
                        return Err(LmError::Format);
                    }
                    if let Some(fb) = &mut uni_ov_fb {
                        fb.push(p_uni, v_id as u32);
                    }
                    p_uni += 1;
                }
            }
            if p_uni != n_ov_uni {
                return Err(LmError::Format);
            }

            // 3. Dense contexts, 4-byte packed edges, overflow tables, and bit-exact hi_back (deg >= 16).
            if le_u32(b, ctx_off_off) != 0 || le_u32(b, ctx_off_off + 4 * v) as usize != e_total {
                return Err(LmError::Format);
            }
            if le_u32(b, ctx_off_off + 4) != le_u32(b, ctx_off_off + 8) {
                return Err(LmError::Format);
            }
            let mut tot_ov_fb = build_fences.then(|| FenceU32Builder::new(tot_ov_idx_off, 4));
            let mut edges_fb = build_fences.then(|| FenceU32Low24Builder::new(edges_off));
            let mut cnt_ov_fb = build_fences.then(|| FenceU32Builder::new(cnt_ov_idx_off, 4));
            let mut hi_idx_fb = build_fences.then(|| FenceU32Builder::new(hi_idx_off, 4));
            let mut seen_c = 0usize;
            let mut p_tot = 0usize;
            let mut p_cnt = 0usize;
            let mut p_hi = 0usize;
            for v_id in 0..v {
                let lo = le_u32(b, ctx_off_off + 4 * v_id) as usize;
                let hi = le_u32(b, ctx_off_off + 4 * (v_id + 1)) as usize;
                // SEC-SJLM2-01: bounds check before indexing edges.
                if lo > hi || hi > e_total {
                    return Err(LmError::Format);
                }
                let deg = hi - lo;
                let tl = b[tot_low_off + v_id];
                if deg == 0 {
                    if tl != 0 {
                        return Err(LmError::Format);
                    }
                    continue;
                }
                seen_c += 1;
                if tl == 0 {
                    return Err(LmError::Format);
                }
                let tot = if tl == 255 {
                    if p_tot >= n_ov_tot || le_u32(b, tot_ov_idx_off + 4 * p_tot) as usize != v_id {
                        return Err(LmError::Format);
                    }
                    let val = le_u64(b, tot_ov_val_off + 8 * p_tot);
                    if val < 255 {
                        return Err(LmError::Format);
                    }
                    if let Some(fb) = &mut tot_ov_fb {
                        fb.push(p_tot, v_id as u32);
                    }
                    p_tot += 1;
                    val
                } else {
                    tl as u64
                };

                let mut prev_w = 0u32;
                let mut cnt_sum = 0u64;
                let mut kept_sum = 0.0f64;
                for e_idx in lo..hi {
                    let packed = le_u32(b, edges_off + 4 * e_idx);
                    let w_id = packed & 0x00FF_FFFF;
                    let c_low = (packed >> 24) as u8;
                    if w_id as usize >= v || (e_idx > lo && w_id <= prev_w) || c_low == 0 {
                        return Err(LmError::Format);
                    }
                    if let Some(fb) = &mut edges_fb {
                        fb.push(e_idx, packed);
                    }
                    prev_w = w_id;
                    let cnt = if c_low == 255 {
                        if p_cnt >= n_ov_cnt || le_u32(b, cnt_ov_idx_off + 4 * p_cnt) as usize != e_idx {
                            return Err(LmError::Format);
                        }
                        let val = le_u32(b, cnt_ov_val_off + 4 * p_cnt);
                        if val < 255 {
                            return Err(LmError::Format);
                        }
                        if let Some(fb) = &mut cnt_ov_fb {
                            fb.push(p_cnt, e_idx as u32);
                        }
                        p_cnt += 1;
                        val
                    } else {
                        c_low as u32
                    };
                    // SEC-SJLM2-04: checked_add on cnt_sum and strict left-to-right non-FMA summation.
                    cnt_sum = cnt_sum.checked_add(cnt as u64).ok_or(LmError::Format)?;
                    kept_sum += (cnt as f64) - d;
                }
                if cnt_sum > tot {
                    return Err(LmError::Format);
                }
                let back = 1.0 - kept_sum / (tot as f64);
                // SEC-SJLM2-04: require finite backoff for every non-empty context (deg < 16 and deg >= 16).
                if !back.is_finite() {
                    return Err(LmError::Format);
                }
                if deg >= HI_BACK_MIN_DEG {
                    if p_hi >= n_hi_back || le_u32(b, hi_idx_off + 4 * p_hi) as usize != v_id {
                        return Err(LmError::Format);
                    }
                    let got_back = le_f64(b, hi_back_off + 8 * p_hi);
                    if got_back.to_bits() != back.to_bits() {
                        return Err(LmError::Format);
                    }
                    if let Some(fb) = &mut hi_idx_fb {
                        fb.push(p_hi, v_id as u32);
                    }
                    p_hi += 1;
                }
            }
            if seen_c != c || p_tot != n_ov_tot || p_cnt != n_ov_cnt || p_hi != n_hi_back {
                return Err(LmError::Format);
            }

            // SEC-SJLM2-06: compute SHA-256 only after all validations pass.
            let sha = crate::eval::sha256_hex(b);
            let layout = LmLayout::V2 {
                voff_off,
                vocab_off,
                vocab_bytes,
                uni_low_off,
                uni_ov_idx_off,
                uni_ov_val_off,
                n_ov_uni,
                ctx_off_off,
                tot_low_off,
                tot_ov_idx_off,
                tot_ov_val_off,
                n_ov_tot,
                edges_off,
                cnt_ov_idx_off,
                cnt_ov_val_off,
                n_ov_cnt,
                hi_idx_off,
                hi_back_off,
                n_hi_back,
                vocab_fence: vocab_fb.and_then(FenceBytesBuilder::finish),
                edges_fence: edges_fb.and_then(|fb| fb.finish(e_total)),
                uni_ov_fence: uni_ov_fb.and_then(|fb| fb.finish(n_ov_uni)),
                tot_ov_fence: tot_ov_fb.and_then(|fb| fb.finish(n_ov_tot)),
                cnt_ov_fence: cnt_ov_fb.and_then(|fb| fb.finish(n_ov_cnt)),
                hi_idx_fence: hi_idx_fb.and_then(|fb| fb.finish(n_hi_back)),
            };
            (v, c, e_total, n, eos_total, d, layout, sha)
        };
        Ok(Lm {
            raw: raw.into_cached(),
            n,
            d,
            p_eos: eos_total as f64 / n as f64,
            v,
            c,
            e: e_total,
            layout,
            classes: None,
            sha,
            kn: None,
            tri_formal: TriSlot::Loaded(None),
            tri_chat: TriSlot::Loaded(None),
        })
    }

    #[inline]
    fn v2_word_span(&self, voff_off: usize, vocab_off: usize, vocab_bytes: usize, i: usize) -> (usize, usize) {
        let pair = self.raw.read_u64_le(voff_off + 4 * i);
        let v0 = (pair as u32) as usize;
        let v1 = ((pair >> 32) as u32) as usize;
        if v0 > v1 || v1 > vocab_bytes {
            io_panic();
        }
        let start = vocab_off.checked_add(v0).unwrap_or_else(|| io_panic());
        (start, v1 - v0)
    }

    #[inline]
    fn v2_resolve_cnt(
        &self,
        cnt_ov_idx_off: usize,
        cnt_ov_val_off: usize,
        n_ov_cnt: usize,
        cnt_ov_fence: Option<&FenceU32>,
        edge_idx: usize,
        c_low: u8,
    ) -> u32 {
        if c_low == 0 {
            io_panic();
        }
        if c_low < 255 {
            c_low as u32
        } else {
            let pos = self
                .raw
                .binary_search_u32_fenced(cnt_ov_idx_off, n_ov_cnt, edge_idx as u32, cnt_ov_fence)
                .unwrap_or_else(|_| io_panic());
            let val = self.raw.read_u32_le(cnt_ov_val_off + 4 * pos);
            if val < 255 {
                io_panic();
            }
            val
        }
    }

    #[inline]
    fn uni(&self, i: usize) -> u64 {
        match &self.layout {
            LmLayout::V1 { uni_off, .. } => self.raw.read_u64_le(*uni_off + 8 * i),
            LmLayout::V2 { uni_low_off, uni_ov_idx_off, uni_ov_val_off, n_ov_uni, uni_ov_fence, .. } => {
                if i >= self.v {
                    io_panic();
                }
                let low = self.raw.read_u8(*uni_low_off + i);
                if low < 255 {
                    low as u64
                } else {
                    let pos = self
                        .raw
                        .binary_search_u32_fenced(*uni_ov_idx_off, *n_ov_uni, i as u32, uni_ov_fence.as_ref())
                        .unwrap_or_else(|_| io_panic());
                    let val = self.raw.read_u64_le(*uni_ov_val_off + 8 * pos);
                    if val < 255 {
                        io_panic();
                    }
                    val
                }
            }
        }
    }

    #[cfg(test)]
    fn word_byte_range(&self, i: usize) -> (usize, usize) {
        match &self.layout {
            LmLayout::V1 { voff, .. } => {
                let (v0, v1) = voff.get_pair(i);
                (v0 as usize + 2, v1 as usize)
            }
            LmLayout::V2 { voff_off, vocab_off, vocab_bytes, .. } => {
                let (start, len) = self.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, i);
                (start, start + len)
            }
        }
    }

    #[inline]
    fn cmp_vocab_with_page_buf(&self, vbuf: &[u8], page_start: usize, s: usize, e: usize, wb: &[u8]) -> std::cmp::Ordering {
        let page_end = page_start + vbuf.len();
        if s >= page_start && e <= page_end {
            return vbuf[s - page_start..e - page_start].cmp(wb);
        }
        if s >= page_start && s < page_end && e > page_end {
            let head = &vbuf[s - page_start..];
            let cmp_head = head.len().min(wb.len());
            let ord = head[..cmp_head].cmp(&wb[..cmp_head]);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            if wb.len() <= head.len() {
                return std::cmp::Ordering::Greater;
            }
            return self.raw.cmp_bytes_at(page_end, e - page_end, &wb[head.len()..]);
        }
        self.raw.cmp_bytes_at(s, e - s, wb)
    }

    /// Vocabulary id; ids 0 and 1 are the sentence markers, the rest are sorted by UTF-8 bytes.
    pub fn word_id(&self, w: &str) -> Option<u32> {
        match w {
            "<s>" => return Some(0),
            "</s>" => return Some(1),
            _ => {}
        }
        let wb = w.as_bytes();
        let (mut lo, mut hi) = (2usize, self.v);
        match &self.layout {
            LmLayout::V1 { voff, uni_off, vocab_fence, .. } => {
                if let (Some(fence), Some(raw_bf)) = (vocab_fence.as_ref(), self.raw.block_file()) {
                    let page = match fence.narrow(lo, hi, wb) {
                        Ok(idx) => return Some(idx as u32),
                        Err((l, h, p)) => {
                            lo = l;
                            hi = h;
                            p
                        }
                    };
                    if lo >= hi {
                        return None;
                    }
                    if let Some(page) = page {
                        let page_start = (page as usize) << 12;
                        let page_end = (page_start + 4096).min(*uni_off);
                        let mut vbuf = [0u8; 4096];
                        let nbytes = page_end.saturating_sub(page_start);
                        raw_bf.read_exact_at(page_start, &mut vbuf[..nbytes]);
                        let vslice = &vbuf[..nbytes];
                        if let IdxTab::Mapped { img, off } = voff {
                            if let Some(voff_bf) = img.block_file() {
                                let mut used_two = false;
                                while lo < hi {
                                    let res = voff_bf
                                        .search_vocab_with_voff_block(*off, raw_bf.len(), lo, hi, vslice, page_start, 0, 2, wb)
                                        .or_else(|| {
                                            if !used_two {
                                                used_two = true;
                                                voff_bf.search_vocab_with_voff_two_blocks(*off, raw_bf.len(), lo, hi, vslice, page_start, 0, 2, wb)
                                            } else {
                                                None
                                            }
                                        });
                                    match res {
                                        Some((VocabSearchStep::Found(mid), _, _)) => return Some(mid as u32),
                                        Some((VocabSearchStep::NotFound, _, _)) => return None,
                                        Some((VocabSearchStep::Straddle { mid, start, end }, l, h)) => {
                                            lo = l;
                                            hi = h;
                                            match self.cmp_vocab_with_page_buf(vslice, page_start, start, end, wb) {
                                                std::cmp::Ordering::Less => lo = mid + 1,
                                                std::cmp::Ordering::Greater => hi = mid,
                                                std::cmp::Ordering::Equal => return Some(mid as u32),
                                            }
                                        }
                                        None => break,
                                    }
                                }
                            }
                        }
                        while lo < hi {
                            let mid = lo + (hi - lo) / 2;
                            let (v0, v1) = voff.get_pair(mid);
                            let start = v0 as usize + 2;
                            let end = v1 as usize;
                            match self.cmp_vocab_with_page_buf(vslice, page_start, start, end, wb) {
                                std::cmp::Ordering::Less => lo = mid + 1,
                                std::cmp::Ordering::Greater => hi = mid,
                                std::cmp::Ordering::Equal => return Some(mid as u32),
                            }
                        }
                        return None;
                    }
                }
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let (v0, v1) = voff.get_pair(mid);
                    let start = v0 as usize + 2;
                    let end = v1 as usize;
                    match self.raw.cmp_bytes_at(start, end - start, wb) {
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                        std::cmp::Ordering::Equal => return Some(mid as u32),
                    }
                }
            }
            LmLayout::V2 { voff_off, vocab_off, vocab_bytes, vocab_fence, .. } => {
                if let (Some(fence), Some(raw_bf)) = (vocab_fence.as_ref(), self.raw.block_file()) {
                    let page = match fence.narrow(lo, hi, wb) {
                        Ok(idx) => return Some(idx as u32),
                        Err((l, h, p)) => {
                            lo = l;
                            hi = h;
                            p
                        }
                    };
                    if lo >= hi {
                        return None;
                    }
                    if let Some(page) = page {
                        let page_start = (page as usize) << 12;
                        let vocab_end = vocab_off.saturating_add(*vocab_bytes);
                        let page_end = (page_start + 4096).min(vocab_end);
                        let mut vbuf = [0u8; 4096];
                        let nbytes = page_end.saturating_sub(page_start);
                        raw_bf.read_exact_at(page_start, &mut vbuf[..nbytes]);
                        let vslice = &vbuf[..nbytes];
                        let mut used_two = false;
                        while lo < hi {
                            let res = raw_bf
                                .search_vocab_with_voff_block(*voff_off, raw_bf.len(), lo, hi, vslice, page_start, *vocab_off, 0, wb)
                                .or_else(|| {
                                    if !used_two {
                                        used_two = true;
                                        raw_bf.search_vocab_with_voff_two_blocks(*voff_off, raw_bf.len(), lo, hi, vslice, page_start, *vocab_off, 0, wb)
                                    } else {
                                        None
                                    }
                                });
                            match res {
                                Some((VocabSearchStep::Found(mid), _, _)) => return Some(mid as u32),
                                Some((VocabSearchStep::NotFound, _, _)) => return None,
                                Some((VocabSearchStep::Straddle { mid, start, end }, l, h)) => {
                                    lo = l;
                                    hi = h;
                                    match self.cmp_vocab_with_page_buf(vslice, page_start, start, end, wb) {
                                        std::cmp::Ordering::Less => lo = mid + 1,
                                        std::cmp::Ordering::Greater => hi = mid,
                                        std::cmp::Ordering::Equal => return Some(mid as u32),
                                    }
                                }
                                None => break,
                            }
                        }
                        while lo < hi {
                            let mid = lo + (hi - lo) / 2;
                            let (start, len) = self.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, mid);
                            match self.cmp_vocab_with_page_buf(vslice, page_start, start, start + len, wb) {
                                std::cmp::Ordering::Less => lo = mid + 1,
                                std::cmp::Ordering::Greater => hi = mid,
                                std::cmp::Ordering::Equal => return Some(mid as u32),
                            }
                        }
                        return None;
                    }
                }
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let (start, len) = self.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, mid);
                    match self.raw.cmp_bytes_at(start, len, wb) {
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                        std::cmp::Ordering::Equal => return Some(mid as u32),
                    }
                }
            }
        }
        None
    }

    /// `word_id` of each of `words` (`u32::MAX`: not in the model), in their order. Words that come ascending by their bytes (a lexicon's
    /// words by number) cost one walk of the vocabulary together: the ids from 2 on are strictly ascending by bytes (`parse` checks it), so a
    /// word at or above every word before it has its id at or after where the walk stands. A word below an earlier one, or a sentence
    /// marker, is looked up by `word_id` itself.
    #[cfg(test)]
    pub(crate) fn word_ids<W: std::borrow::Borrow<str>>(&self, words: impl Iterator<Item = W>) -> Vec<u32> {
        self.word_ids_iter(words).collect()
    }

    #[cfg(test)]
    pub(crate) fn word_ids_iter<'s, W: std::borrow::Borrow<str>, I: Iterator<Item = W>>(&'s self, words: I) -> WordIds<'s, I> {
        WordIds { lm: self, words, j: 2, top: Vec::new(), buf: Vec::new(), buf_off: 0, buf_len: 0 }
    }

    fn ctx_of(&self, id: Option<u32>) -> Ctx {
        // SEC-SJLM2-02: guard against out-of-range word ids before any table indexing.
        let id = id.filter(|&v| (v as usize) < self.v);
        let cv = match (&self.classes, id) {
            (Some(c), Some(v)) => c.cls(v as usize),
            _ => NO_CLASS,
        };
        match &self.layout {
            LmLayout::V1 { ctx_id_off, ctx_tot_off, off_off, ctx_back, ctx_id_fence, .. } => {
                let idx = id.and_then(|id| self.raw.binary_search_u32_fenced(*ctx_id_off, self.c, id, ctx_id_fence.as_ref()).ok());
                let (lo, hi, tot, back_bits) = match idx {
                    Some(i) => {
                        let pair = self.raw.read_u64_le(*off_off + 4 * i);
                        let (lo, hi) = ((pair as u32) as usize, ((pair >> 32) as u32) as usize);
                        let tot = self.raw.read_u64_le(*ctx_tot_off + 8 * i);
                        let back_bits = ctx_back.get(i).to_bits();
                        (lo, hi, tot, back_bits)
                    }
                    None => (0, 0, 0, 1.0f64.to_bits()),
                };
                Ctx { id, idx, lo, hi, tot, back_bits, cv }
            }
            LmLayout::V2 {
                ctx_off_off,
                tot_low_off,
                tot_ov_idx_off,
                tot_ov_val_off,
                n_ov_tot,
                edges_off,
                cnt_ov_idx_off,
                cnt_ov_val_off,
                n_ov_cnt,
                hi_idx_off,
                hi_back_off,
                n_hi_back,
                tot_ov_fence,
                cnt_ov_fence,
                hi_idx_fence,
                ..
            } => {
                let Some(v) = id else {
                    return Ctx { id: None, idx: None, lo: 0, hi: 0, tot: 0, back_bits: 1.0f64.to_bits(), cv };
                };
                let vi = v as usize;
                let pair = self.raw.read_u64_le(*ctx_off_off + 4 * vi);
                let lo = (pair as u32) as usize;
                let hi = ((pair >> 32) as u32) as usize;
                if lo > hi || hi > self.e {
                    io_panic();
                }
                // SEC-SJLM2-03: empty context returns idx: None and canonical empty Ctx matching V1.
                if lo == hi {
                    return Ctx { id: Some(v), idx: None, lo: 0, hi: 0, tot: 0, back_bits: 1.0f64.to_bits(), cv };
                }
                let tl = self.raw.read_u8(*tot_low_off + vi);
                if tl == 0 {
                    io_panic();
                }
                let tot = if tl < 255 {
                    tl as u64
                } else {
                    let pos = self
                        .raw
                        .binary_search_u32_fenced(*tot_ov_idx_off, *n_ov_tot, v, tot_ov_fence.as_ref())
                        .unwrap_or_else(|_| io_panic());
                    let val = self.raw.read_u64_le(*tot_ov_val_off + 8 * pos);
                    if val < 255 {
                        io_panic();
                    }
                    val
                };
                let deg = hi - lo;
                let back = if deg < HI_BACK_MIN_DEG {
                    let mut buf = [0u8; (HI_BACK_MIN_DEG - 1) * 4];
                    let bytes = deg * 4;
                    self.raw.read_exact_at(*edges_off + 4 * lo, &mut buf[..bytes]);
                    let mut kept_sum = 0.0f64;
                    for (rel, chunk) in buf[..bytes].chunks_exact(4).enumerate() {
                        let c_low = chunk[3];
                        let cnt = self.v2_resolve_cnt(*cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, cnt_ov_fence.as_ref(), lo + rel, c_low);
                        kept_sum += (cnt as f64) - self.d;
                    }
                    1.0 - kept_sum / (tot as f64)
                } else {
                    let pos = self
                        .raw
                        .binary_search_u32_fenced(*hi_idx_off, *n_hi_back, v, hi_idx_fence.as_ref())
                        .unwrap_or_else(|_| io_panic());
                    self.raw.read_f64_le(*hi_back_off + 8 * pos)
                };
                if !back.is_finite() {
                    io_panic();
                }
                Ctx { id: Some(v), idx: Some(vi), lo, hi, tot, back_bits: back.to_bits(), cv }
            }
        }
    }

    /// Whether the table keeps the bigram (v, w) with a non-zero count: the branch of `prob_c_kn` that does not back off
    /// (SR-TW-M: the colloquial lc tells a word seen at the sentence start from an unseen one).
    pub fn has_bigram(&self, v: &str, w: &str) -> bool {
        let (ctx, Some(w)) = (self.ctx_of(self.word_id(v)), self.word_id(w)) else { return false };
        if ctx.lo >= ctx.hi {
            return false;
        }
        match &self.layout {
            LmLayout::V1 { nxt_off, cnt_off, nxt_fence, .. } => {
                self.raw
                    .binary_search_u32_subrange_fenced(*nxt_off, ctx.lo, ctx.hi, w, nxt_fence.as_ref())
                    .is_ok_and(|j| self.raw.read_u32_le(*cnt_off + 4 * (ctx.lo + j)) != 0)
            }
            LmLayout::V2 { edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, edges_fence, cnt_ov_fence, .. } => {
                match self.raw.binary_search_u32_low24_subrange_fenced(*edges_off, ctx.lo, ctx.hi, w, edges_fence.as_ref()) {
                    Ok((j, c_low)) => self.v2_resolve_cnt(*cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, cnt_ov_fence.as_ref(), ctx.lo + j, c_low) != 0,
                    Err(_) => false,
                }
            }
        }
    }

    /// P(w | context) with the backoff distribution value `pb` (lm.py `prob`): the one probability function every
    /// caller goes through. A kept bigram is unchanged; every other pair (also a context without entries,
    /// `back` = 1) gets `back * ((1 - mu) * pb + mu * Pc[c(v), c(w)] * emit(w))` when both words have a class
    /// (docs/spec/decoder.md §3.2; the operation order is the Python one), else `back * pb`.
    ///
    /// Unlike lm.py's `prob`, this includes the Kneser-Ney term below (lm.py applies it in `word()`); decode results are the
    /// same because every word term here goes through this one formula.
    ///
    /// Kneser-Ney (kn.sjkn, docs/spec/decoder.md §3.3): for a vocabulary word (id >= 2) `pb` first becomes
    /// `beta * N' / sum(N') + (1 - beta) * pb`, so all three branches see it. Sentence end (id 1) and words outside
    /// the vocabulary keep `pb`. Done here once because every word term (decode paths, `word`, `eos`) comes through this function.
    /// The one exception (docs/spec/decoder.md §3.3 (the learned-boost exception)): a lexicon entry the learner boosted is scored by `prob_learned`, which skips
    /// this substitution so the boosted `pb` is not thrown away.
    fn prob_c(&self, ctx: Ctx, w: Option<u32>, pb: f64) -> f64 {
        self.prob_c_kn(ctx, w, pb, self.kn.as_ref().map(|k| k.beta))
    }

    /// `prob_c` for a learned-boosted entry (docs/spec/decoder.md §3.3 (the learned-boost exception)): the same formula as with no side file loaded, `pb` the
    /// boosted value. Without a side file it equals `prob_c`.
    fn prob_learned(&self, ctx: Ctx, w: Option<u32>, pb: f64) -> f64 {
        self.prob_c_kn(ctx, w, pb, None)
    }

    /// `prob_c` with the Kneser-Ney substitution at `beta` (`None`: skipped), also returning whether `w` is in `ctx`'s successor list.
    #[inline]
    fn prob_c_kn_seen(&self, ctx: Ctx, w: Option<u32>, pb: f64, beta: Option<f64>) -> (bool, f64) {
        let pb = match (&self.kn, beta, w) {
            (Some(kn), Some(beta), Some(w)) if w >= 2 => beta * kn.np1(w as usize) as f64 / kn.total as f64 + (1.0 - beta) * pb,
            _ => pb,
        };
        let back = f64::from_bits(ctx.back_bits);
        let mut seen = false;
        if ctx.lo < ctx.hi {
            if let Some(w) = w {
                match &self.layout {
                    LmLayout::V1 { nxt_off, cnt_off, nxt_fence, .. } => {
                        if let Ok(j) = self.raw.binary_search_u32_subrange_fenced(*nxt_off, ctx.lo, ctx.hi, w, nxt_fence.as_ref()) {
                            seen = true;
                            let k = self.raw.read_u32_le(*cnt_off + 4 * (ctx.lo + j));
                            if k != 0 {
                                return (true, (k as f64 - self.d) / (ctx.tot as f64) + back * pb);
                            }
                        }
                    }
                    LmLayout::V2 { edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, edges_fence, cnt_ov_fence, .. } => {
                        if let Ok((j, c_low)) = self.raw.binary_search_u32_low24_subrange_fenced(*edges_off, ctx.lo, ctx.hi, w, edges_fence.as_ref()) {
                            let k = self.v2_resolve_cnt(*cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, cnt_ov_fence.as_ref(), ctx.lo + j, c_low);
                            return (true, (k as f64 - self.d) / (ctx.tot as f64) + back * pb);
                        }
                    }
                }
            }
        }
        if ctx.cv != NO_CLASS {
            if let (Some(c), Some(w)) = (&self.classes, w) {
                let cw = c.cls(w as usize);
                if cw != NO_CLASS {
                    return (seen, back * ((1.0 - c.mu) * pb + c.mu * c.pc(ctx.cv as usize, cw as usize) * c.emit(w as usize)));
                }
            }
        }
        (seen, back * pb)
    }

    /// `prob_c` with the Kneser-Ney substitution at `beta` (`None`: skipped).
    fn prob_c_kn(&self, ctx: Ctx, w: Option<u32>, pb: f64, beta: Option<f64>) -> f64 {
        self.prob_c_kn_seen(ctx, w, pb, beta).1
    }

    /// `prob_c` by word strings. Includes the Kneser-Ney term when a side file is loaded; lm.py's `prob` does not (it applies
    /// the term in `word()`), so compare whole word terms (`word`, decode), not this value, across the two.
    pub fn prob(&self, v: &str, w: &str, pb: f64) -> f64 {
        self.prob_c(self.ctx_of(self.word_id(v)), self.word_id(w), pb)
    }

    /// lm.py `unigram_back`: the single-word back-off term of `word` for a word with model id `w` and score `lp`: 10^lp, blended with the
    /// Kneser-Ney side file's continuation probability when the model has one. For callers that need `pb` apart from `prob`
    /// (docs/spec/english-mixed.md §7.2, §7.8: the digit scores sum probabilities over many words, in an order Python fixes).
    /// `cfg` picks the Kneser-Ney beta (`kn_beta`: formal `FORMAL_KN_BETA`; chat and a bare lambda the side file's), as in decoding.
    pub fn unigram_back(&self, cfg: impl Into<Scoring>, w: Option<u32>, lp: f64) -> f64 {
        self.kn_blend(self.kn_beta_of(cfg.into()), w, pow10(lp))
    }

    /// The Kneser-Ney substitution of `unigram_back` and `prob_c_kn` at `beta`, for the single-word term `pb` (`None`: skipped).
    fn kn_blend(&self, beta: Option<f64>, w: Option<u32>, pb: f64) -> f64 {
        match (&self.kn, beta, w) {
            (Some(kn), Some(beta), Some(w)) if w >= 2 => beta * kn.np1(w as usize) as f64 / kn.total as f64 + (1.0 - beta) * pb,
            _ => pb,
        }
    }

    /// `unigram_back` for the two betas a profile can take, `[chat or no profile, formal]`, with one `pow` (each value is the bit pattern
    /// `unigram_back` gives for that scoring). What the per-prefix tables of `lp_z` are summed from (contract slowkey-1 §1.2).
    pub(crate) fn unigram_back_both(&self, w: Option<u32>, lp: f64) -> [f64; 2] {
        let pb = pow10(lp);
        [Profile::Chat, Profile::Formal].map(|p| self.kn_blend(self.kn_beta_of(Scoring { lam: p.lambda(), profile: Some(p) }), w, pb))
    }

    /// The class term of `prob_c_kn` for the word `w`: its class and `emit`, `None` without a class table, without a model id or without a class.
    pub(crate) fn class_emit(&self, w: Option<u32>) -> Option<(usize, f64)> {
        let (c, w) = (self.classes.as_ref()?, w? as usize);
        let cw = c.cls(w);
        (cw != NO_CLASS).then(|| (cw as usize, c.emit(w)))
    }

    /// The number of word classes the class table has (0 without one): `class_emit` gives classes below it.
    pub(crate) fn class_slots(&self) -> usize {
        self.classes.as_ref().map_or(0, |c| c.k3)
    }

    /// The model's number of words (ids are below it).
    pub(crate) fn vocab_len(&self) -> usize {
        self.v
    }

    pub(crate) fn has_kn(&self) -> bool {
        self.kn.is_some()
    }

    /// Lambda and the Kneser-Ney beta (0 without a side file) of the two profiles, `[chat, formal]` each, as bits: what `predidx-core.sjpi` is
    /// bound to besides the files.
    pub(crate) fn scoring_bits(&self) -> [u64; 4] {
        let p = [Profile::Chat, Profile::Formal].map(|p| self.scoring(p));
        [p[0].lam, p[1].lam, self.kn_beta_of(p[0]).unwrap_or(0.0), self.kn_beta_of(p[1]).unwrap_or(0.0)].map(f64::to_bits)
    }

    /// The most `PredCtx::word_by_id_found` gives, for the two profiles, a word without a counted edge, `lambda * log10` of the context's back-off
    /// weight aside, whatever class the context has or none: `pb` and `class` are the word's `unigram_back_both` and `class_emit`, `most` is
    /// `LmStartupView::class_most`. The bounds of `predidx-core.sjpi` are this rounded up.
    pub(crate) fn unseen_most_of(&self, pb: [f64; 2], class: Option<(usize, f64)>, lp: f64, most: &[f64]) -> [f64; 2] {
        let class = self.classes.as_ref().zip(class);
        let of = |p: Profile, pb: f64| {
            let x = class.map_or(pb, |(c, (cw, emit))| pb.max((1.0 - c.mu) * pb + c.mu * most[cw] * emit));
            word_term(p.lambda(), x, lp)
        };
        [of(Profile::Chat, pb[0]), of(Profile::Formal, pb[1])]
    }

    /// The scores of `cfg` in the context `ctx`, for words whose side fields the caller has read (`rec` of the prediction index).
    pub(crate) fn scores(&self, cfg: Scoring, ctx: Ctx) -> Scores<'_> {
        Scores { ctx: self.plain_ctx(ctx), lam: cfg.lam, blend: self.blend(cfg), row: std::cell::OnceCell::new() }
    }

    /// `unigram_back` of `cfg` for words whose side fields the caller has read.
    pub(crate) fn blend(&self, cfg: Scoring) -> Blend {
        Blend { beta: self.kn_beta_of(cfg), total: self.kn.as_ref().map_or(1, |k| k.total) }
    }

    /// What `prob_back` reads of a context, for a caller that adds its value over a word set in pieces (contract slowkey-1 §1.1).
    pub(crate) fn plain_ctx(&self, ctx: Ctx) -> PlainCtx<'_> {
        let cv = (ctx.cv != NO_CLASS).then_some(ctx.cv as usize);
        PlainCtx { lm: self, lo: ctx.lo, hi: ctx.hi, back: f64::from_bits(ctx.back_bits), tot: ctx.tot as f64, cv }
    }

    /// lm.py `prob`: P(w | context) for a `pb` that is already `unigram_back`'s value (the side file is not applied again, unlike `prob`).
    pub fn prob_back(&self, ctx: Ctx, w: Option<u32>, pb: f64) -> f64 {
        self.prob_c_kn(ctx, w, pb, None)
    }

    /// lm.py `word`: lam * log10 P(w|v) + (1 - lam) * lp.
    pub fn word(&self, lam: f64, v: &str, w: &str, lp: f64) -> f64 {
        word_term(lam, self.prob(v, w, pow10(lp)), lp)
    }

    /// `word` for a word the learner boosted (docs/spec/decoder.md §3.3 (the learned-boost exception)): no Kneser-Ney substitution. `Engine::total_score` uses it
    /// for the path words `decode_segment_learned` scored that way, so the total still equals the top decode score.
    pub fn word_learned(&self, lam: f64, v: &str, w: &str, lp: f64) -> f64 {
        self.word_learned_by_id(lam, self.word_id(v), self.word_id(w), lp)
    }

    /// `word_learned` for ids the caller resolved (`CappedLexicon::model_id`: an optional-pack word is `None`).
    pub(crate) fn word_learned_by_id(&self, lam: f64, v: Option<u32>, w: Option<u32>, lp: f64) -> f64 {
        word_term(lam, self.prob_learned(self.ctx_of(v), w, pow10(lp)), lp)
    }

    /// Decoder-scaled `word_learned_by_id` (includes `WORD_PEN`) used by `Engine::total_score`.
    pub(crate) fn decode_word_learned_by_id(&self, lam: f64, v: Option<u32>, w: Option<u32>, lp: f64) -> f64 {
        decode_word_term(lam, self.prob_learned(self.ctx_of(v), w, pow10(lp)), lp)
    }

    /// The stored trigram context (u, v), if `cfg` scores with the table. `u` `None` is unknown (a left context supplies one word).
    /// `memo` keeps what was found in this call (a context's back-off weight sums all its entries; the same pair comes back at
    /// many positions), so the answer is the one `Tri::context` gives, computed once.
    fn tri_of(&self, cfg: Scoring, u: Option<u32>, v: Option<u32>, memo: &mut TriMemo) -> Option<TriCtx> {
        let t = self.tri_table(cfg)?;
        let key = (u?, v?);
        *memo.0.entry(key).or_insert_with(|| t.context(key.0, key.1))
    }

    /// P3(w | u, v) (reference/proto/trigram.py `prob`) with the P2 of this model at `cfg`'s Kneser-Ney beta; `tri` is the context `tri_of` found, `None`
    /// is P2 itself, bit for bit what `prob_c` returns with the side file on.
    fn prob_tri(&self, cfg: Scoring, tri: Option<TriCtx>, ctx: Ctx, w: Option<u32>, pb: f64) -> f64 {
        let p2 = self.prob_c_kn(ctx, w, pb, self.kn_beta_of(cfg));
        match (self.tri_table(cfg), tri) {
            (Some(t), Some(c)) => t.prob(c, w, p2),
            _ => p2,
        }
    }

    /// `word` under `cfg` with two history words (`u` first, `None` unknown): reference/proto/trigram.py `word`. With `cfg` from a plain lambda
    /// it is `word`.
    pub fn word3(&self, cfg: Scoring, u: Option<&str>, v: &str, w: &str, lp: f64) -> f64 {
        let id = |s: &str| self.word_id(s);
        self.word3_in(&mut TriMemo::default(), cfg, u.and_then(id), id(v), id(w), lp)
    }

    /// `eos` under `cfg` with two history words: reference/proto/trigram.py `eos`.
    pub fn eos3(&self, cfg: Scoring, u: Option<&str>, v: &str) -> f64 {
        let id = |s: &str| self.word_id(s);
        self.eos3_in(&mut TriMemo::default(), cfg, u.and_then(id), id(v))
    }

    /// `word3` sharing `memo` with the other terms of one pass (`predict_next_word` / tests; without `WORD_PEN`).
    pub(crate) fn word3_in(&self, memo: &mut TriMemo, cfg: Scoring, u: Option<u32>, vid: Option<u32>, wid: Option<u32>, lp: f64) -> f64 {
        let tri = self.tri_of(cfg, u, vid, memo);
        word_term(cfg.lam, self.prob_tri(cfg, tri, self.ctx_of(vid), wid, pow10(lp)), lp)
    }

    /// Decoder-scaled `word3_in` (includes `WORD_PEN`) used by `Engine::total_score`.
    pub(crate) fn decode_word3_in(&self, memo: &mut TriMemo, cfg: Scoring, u: Option<u32>, vid: Option<u32>, wid: Option<u32>, lp: f64) -> f64 {
        let tri = self.tri_of(cfg, u, vid, memo);
        decode_word_term(cfg.lam, self.prob_tri(cfg, tri, self.ctx_of(vid), wid, pow10(lp)), lp)
    }

    /// The probability of a word after the two words `u` and `v` from its probability after `v` alone: `prob_tri` for a caller that has the latter.
    pub(crate) fn word_after(&self, cfg: Scoring, u: Option<u32>, v: Option<u32>) -> impl Fn(u32, f64) -> f64 + '_ {
        let tri = self.tri_table(cfg).zip(self.tri_of(cfg, u, v, &mut TriMemo::default()));
        move |w, p2| tri.map_or(p2, |(t, c)| t.prob(c, Some(w), p2))
    }

    /// `eos3` sharing `memo`, with ids like `word3_in` (raw `lam * log10 P`).
    pub(crate) fn eos3_in(&self, memo: &mut TriMemo, cfg: Scoring, u: Option<u32>, vid: Option<u32>) -> f64 {
        let tri = self.tri_of(cfg, u, vid, memo);
        cfg.lam * self.prob_tri(cfg, tri, self.ctx_of(vid), Some(1), self.p_eos).log10()
    }

    /// Decoder-scaled `eos3_in` (includes `EOS_SCALE`) used by `Engine::total_score`.
    pub(crate) fn decode_eos3_in(&self, memo: &mut TriMemo, cfg: Scoring, u: Option<u32>, vid: Option<u32>) -> f64 {
        let tri = self.tri_of(cfg, u, vid, memo);
        decode_eos_term(cfg.lam, self.prob_tri(cfg, tri, self.ctx_of(vid), Some(1), self.p_eos))
    }

    /// Mixed-segment EOS term (`0.5 * log10 P(</s> | u, v)`), matching `decode_segment_impl` when mixed edges are active.
    pub(crate) fn decode_eos3_mixed_in(&self, memo: &mut TriMemo, cfg: Scoring, u: Option<u32>, vid: Option<u32>) -> f64 {
        let tri = self.tri_of(cfg, u, vid, memo);
        0.5 * self.prob_tri(cfg, tri, self.ctx_of(vid), Some(1), self.p_eos).max(1e-300).log10()
    }

    /// Pure LM log10 probability of a decoded word sequence given `start` (no EOS, no lambda blend, no penalties),
    /// in the same scale as `AutoTable::lp_e` for Flypy valid-pair English promotion.
    pub(crate) fn path_lp(&self, lex: &CappedLexicon, cfg: Scoring, start: &str, words: &[(&str, f64)]) -> f64 {
        let mut memo = TriMemo::default();
        let mut last_id = lex.model_id(self, start);
        let mut prev_id = if start == "<s>" { last_id } else { None };
        let mut total = 0.0f64;
        for &(w, lp) in words {
            let wid = lex.model_id(self, w);
            let ctx = self.ctx_of(last_id);
            let tri = self.tri_of(cfg, prev_id, last_id, &mut memo);
            let p = self.prob_tri(cfg, tri, ctx, wid, pow10(lp));
            total += p.log10();
            prev_id = last_id;
            last_id = wid;
        }
        total
    }

    /// lm.py `eos`: lam * log10 P(</s>|v).
    pub fn eos(&self, lam: f64, v: &str) -> f64 {
        lam * self.prob(v, "</s>", self.p_eos).log10()
    }

    /// Unigram count (0 for unknown words).
    pub fn count(&self, w: &str) -> u64 {
        self.word_id(w).map_or(0, |i| self.uni(i as usize))
    }

    /// Total unigram count N.
    pub fn total(&self) -> u64 {
        self.n
    }

    /// Ids of the words listed after `v` in the model, ascending; empty when `v` has no context entry.
    pub fn successor_ids(&self, v: &str) -> Successors<'_> {
        let ctx = self.ctx_of(self.word_id(v));
        match &self.layout {
            LmLayout::V1 { nxt_off, nxt_fence, .. } => Successors {
                raw: &self.raw,
                off: *nxt_off + 4 * ctx.lo,
                len: ctx.hi - ctx.lo,
                low24: false,
                fence: match nxt_fence.as_ref() {
                    Some(f) => SuccFence::U32 { fence: f, base_off: *nxt_off, sub_lo: ctx.lo },
                    None => SuccFence::None,
                },
            },
            LmLayout::V2 { edges_off, edges_fence, .. } => Successors {
                raw: &self.raw,
                off: *edges_off + 4 * ctx.lo,
                len: ctx.hi - ctx.lo,
                low24: true,
                fence: match edges_fence.as_ref() {
                    Some(f) => SuccFence::Low24 { fence: f, base_off: *edges_off, sub_lo: ctx.lo },
                    None => SuccFence::None,
                },
            },
        }
    }

    /// `word` for a caller that looked the ids up once: `ctx` from `context_of(v)`, `w` from `word_id`. `cfg` as in `unigram_back`: the
    /// prediction row of a formal engine scores with `FORMAL_KN_BETA` like its decoding (research CLI `--kn-beta 0.75` and lm.profile_lm
    /// did the same); only `cfg.lam` and its beta count, never its trigram table.
    pub fn word_by_id(&self, cfg: impl Into<Scoring>, ctx: Ctx, w: Option<u32>, lp: f64) -> f64 {
        let cfg = cfg.into();
        word_term(cfg.lam, self.prob_c_kn(ctx, w, pow10(lp), self.kn_beta_of(cfg)), lp)
    }

    /// Single-search equivalent of `(w.is_some_and(|w| succ.binary_search(&w).is_ok()), word_by_id(cfg, ctx, w, lp))`
    /// for `predict_capped` and `predict_english`.
    #[allow(dead_code)]
    pub(crate) fn word_by_id_seen(&self, cfg: impl Into<Scoring>, ctx: Ctx, w: Option<u32>, lp: f64) -> (bool, f64) {
        let cfg = cfg.into();
        let (seen, p) = self.prob_c_kn_seen(ctx, w, pow10(lp), self.kn_beta_of(cfg));
        (seen, word_term(cfg.lam, p, lp))
    }

    /// Whether `ctx` has a bigram context row in the model table.
    #[inline]
    pub(crate) fn has_context_row(&self, ctx: Ctx) -> bool {
        ctx.idx.is_some()
    }

    /// Lightweight membership check: whether `(ctx, w)` has a kept bigram entry in the model table
    /// (zero backoff/KN/class arithmetic). Returns `false` when `ctx` has no table row (`ctx.idx.is_none()`).
    pub(crate) fn has_bigram_by_id(&self, ctx: Ctx, w: u32) -> bool {
        if ctx.idx.is_none() || ctx.lo >= ctx.hi {
            return false;
        }
        match &self.layout {
            LmLayout::V1 { nxt_off, cnt_off, nxt_fence, .. } => self
                .raw
                .binary_search_u32_subrange_fenced(*nxt_off, ctx.lo, ctx.hi, w, nxt_fence.as_ref())
                .is_ok_and(|j| self.raw.read_u32_le(*cnt_off + 4 * (ctx.lo + j)) != 0),
            LmLayout::V2 { edges_off, edges_fence, .. } => self
                .raw
                .binary_search_u32_low24_subrange_fenced(*edges_off, ctx.lo, ctx.hi, w, edges_fence.as_ref())
                .is_ok(),
        }
    }

    /// Pre-materializes a single prediction query's context (`nxt` & `cnt` slices if <= 1 MiB each,
    /// read directly without polluting `BlockCache`, plus `classes.pc[cv, ..]` ~4 KiB) so scanning
    /// a large prediction bucket avoids per-candidate `BlockCache` locks and `cnt` misses.
    pub(crate) fn pred_ctx(&self, v: &str) -> PredCtx {
        #[cfg(test)]
        PRED_CTX_CALLS.with(|c| c.set(c.get() + 1));
        const MAX_SUCC_MAT: usize = 262_144; // 1 MiB per Vec (< macOS 2 MiB Malloc Large)
        let ctx = self.ctx_of(self.word_id(v));
        let deg = ctx.hi - ctx.lo;
        let read_u32_vec = |base_off: usize| -> Vec<u32> {
            let mut out = Vec::with_capacity(deg);
            let use_direct = deg > 256 && self.raw.block_file().is_some();
            if use_direct {
                let bf = self.raw.block_file().unwrap();
                let chunk_elems = deg.min(16_384); // <= 64 KiB
                let mut buf = vec![0u8; chunk_elems * 4];
                let mut cur = 0usize;
                while cur < deg {
                    let take = (deg - cur).min(chunk_elems);
                    bf.read_direct_exact_at(base_off + 4 * (ctx.lo + cur), &mut buf[..take * 4]);
                    for c in buf[..take * 4].chunks_exact(4) {
                        out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                    }
                    cur += take;
                }
            } else {
                let mut buf = [0u8; 4096];
                let mut cur = 0usize;
                while cur < deg {
                    let take = (deg - cur).min(1024);
                    self.raw.read_exact_at(base_off + 4 * (ctx.lo + cur), &mut buf[..take * 4]);
                    for c in buf[..take * 4].chunks_exact(4) {
                        out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                    }
                    cur += take;
                }
            }
            out
        };
        let (succ, succ_cnt) = if deg > 0 && deg <= MAX_SUCC_MAT {
            match &self.layout {
                LmLayout::V1 { nxt_off, cnt_off, .. } => (Some(read_u32_vec(*nxt_off)), Some(read_u32_vec(*cnt_off))),
                LmLayout::V2 { edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, cnt_ov_fence, .. } => {
                    let mut succ = Vec::with_capacity(deg);
                    let mut succ_cnt = Vec::with_capacity(deg);
                    let use_direct = deg > 256 && self.raw.block_file().is_some();
                    // Lazily seed `ov_pos` only when an overflow edge (`c_low == 255`) appears, and refill
                    // 1024-entry (4 KiB) stack chunks via `read_direct_exact_at` when `use_direct` so
                    // `cnt_ov_idx`/`cnt_ov_val` never pollute `BlockCache` or lock per edge.
                    let mut ov_pos: Option<usize> = None;
                    let mut ov_idx_buf = [0u8; 4096];
                    let mut ov_val_buf = [0u8; 4096];
                    let mut ov_buf_pos = 0usize;
                    let mut ov_buf_len = 0usize;
                    let mut decode_chunk = |bytes: &[u8], start_edge: usize| {
                        for (rel, c) in bytes.chunks_exact(4).enumerate() {
                            let packed = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                            let w = packed & 0x00FF_FFFF;
                            let c_low = (packed >> 24) as u8;
                            if (w as usize) >= self.v || c_low == 0 {
                                io_panic();
                            }
                            let k = if c_low < 255 {
                                c_low as u32
                            } else {
                                let pos = match ov_pos {
                                    Some(p) => p,
                                    None => {
                                        if *n_ov_cnt == 0 {
                                            io_panic();
                                        }
                                        match self.raw.binary_search_u32_fenced(*cnt_ov_idx_off, *n_ov_cnt, (start_edge + rel) as u32, cnt_ov_fence.as_ref()) {
                                            Ok(p) => p,
                                            Err(_) => io_panic(),
                                        }
                                    }
                                };
                                if pos >= *n_ov_cnt {
                                    io_panic();
                                }
                                if ov_buf_pos == ov_buf_len {
                                    let take = (*n_ov_cnt - pos).min(1024);
                                    if use_direct {
                                        let bf = self.raw.block_file().unwrap();
                                        bf.read_direct_exact_at(*cnt_ov_idx_off + 4 * pos, &mut ov_idx_buf[..take * 4]);
                                        bf.read_direct_exact_at(*cnt_ov_val_off + 4 * pos, &mut ov_val_buf[..take * 4]);
                                    } else {
                                        self.raw.read_exact_at(*cnt_ov_idx_off + 4 * pos, &mut ov_idx_buf[..take * 4]);
                                        self.raw.read_exact_at(*cnt_ov_val_off + 4 * pos, &mut ov_val_buf[..take * 4]);
                                    }
                                    ov_buf_pos = 0;
                                    ov_buf_len = take;
                                }
                                let p4 = ov_buf_pos * 4;
                                let idx_e = u32::from_le_bytes([ov_idx_buf[p4], ov_idx_buf[p4 + 1], ov_idx_buf[p4 + 2], ov_idx_buf[p4 + 3]]) as usize;
                                let val = u32::from_le_bytes([ov_val_buf[p4], ov_val_buf[p4 + 1], ov_val_buf[p4 + 2], ov_val_buf[p4 + 3]]);
                                if idx_e != start_edge + rel || val < 255 {
                                    io_panic();
                                }
                                ov_buf_pos += 1;
                                ov_pos = Some(pos + 1);
                                val
                            };
                            succ.push(w);
                            succ_cnt.push(k);
                        }
                    };
                    if use_direct {
                        let bf = self.raw.block_file().unwrap();
                        let chunk_elems = deg.min(16_384); // <= 64 KiB
                        let mut buf = vec![0u8; chunk_elems * 4];
                        let mut cur = 0usize;
                        while cur < deg {
                            let take = (deg - cur).min(chunk_elems);
                            bf.read_direct_exact_at(*edges_off + 4 * (ctx.lo + cur), &mut buf[..take * 4]);
                            decode_chunk(&buf[..take * 4], ctx.lo + cur);
                            cur += take;
                        }
                    } else {
                        let mut buf = [0u8; 4096];
                        let mut cur = 0usize;
                        while cur < deg {
                            let take = (deg - cur).min(1024);
                            self.raw.read_exact_at(*edges_off + 4 * (ctx.lo + cur), &mut buf[..take * 4]);
                            decode_chunk(&buf[..take * 4], ctx.lo + cur);
                            cur += take;
                        }
                    }
                    (Some(succ), Some(succ_cnt))
                }
            }
        } else {
            (None, None)
        };
        let pc_row = if ctx.cv != NO_CLASS {
            self.classes.as_ref().map(|c| c.pc_row(ctx.cv as usize))
        } else {
            None
        };
        PredCtx { ctx, succ, succ_cnt, pc_row }
    }

    pub fn context_of(&self, v: &str) -> Ctx {
        self.ctx_of(self.word_id(v))
    }

    /// Transient load-time direct views (`TempMapped` over the same open regular `File` handles, mapped
    /// until the view drops; it borrows the `Lm`) used by the one-shot sweeps of a load, so that they
    /// never populate or fragment the global `BlockCache` (docs/spec/decoder.md §3.5).
    pub(crate) fn startup_view(&self) -> LmStartupView<'_> {
        fn map_opt<'a>(m: &'a MappedBytes) -> Option<SliceOrTemp<'a>> {
            if let Some(s) = m.mem_slice() {
                return Some(SliceOrTemp::Borrowed(s));
            }
            let bf = m.block_file()?;
            // Speed first: the file is already mapped whole for the `Lm`'s life.
            if let Some(s) = bf.mapped_slice() {
                return Some(SliceOrTemp::Borrowed(s));
            }
            #[cfg(test)]
            if crate::mmap::test_util::views_refused() {
                return None;
            }
            // SAFETY: `bf` holds the exact validated regular immutable file opened at load time under
            // the caller's no-in-place-mutation contract; `TempMapped` is `!Send + !Sync` and drops
            // with the view, which borrows the `Lm` that holds `bf`.
            unsafe { crate::mmap::TempMapped::from_open_file(bf.file_ref(), bf.len()) }.ok().map(SliceOrTemp::Temp)
        }
        let raw = map_opt(&self.raw);
        let voff_img = match &self.layout {
            LmLayout::V1 { voff: IdxTab::Mapped { img, .. }, .. } => map_opt(img),
            _ => None,
        };
        let classes = self.classes.as_ref().and_then(|c| map_opt(&c.raw));
        let kn = self.kn.as_ref().and_then(|k| map_opt(&k.raw));
        LmStartupView { lm: self, raw, voff_img, classes, kn }
    }

    /// Tests: vocabulary word `id` (from 2 up), and the back-off weight of a context.
    #[cfg(test)]
    pub(crate) fn test_word(&self, id: usize) -> String {
        let (start, end) = self.word_byte_range(id);
        let mut buf = vec![0u8; end - start];
        self.raw.read_exact_at(start, &mut buf);
        String::from_utf8(buf).unwrap()
    }
    #[cfg(test)]
    pub(crate) fn test_back(&self, v: &str) -> f64 {
        f64::from_bits(self.ctx_of(self.word_id(v)).back_bits)
    }

    /// Tests: up to `per` vocabulary words of each kind of context `prob_back` meets (ids from 2 up, so the same words every time): a word with
    /// no row and no class, a word with no row and a class, a row and no class, a row and a class.
    #[cfg(test)]
    pub(crate) fn test_contexts_by_kind(&self, per: usize) -> [Vec<String>; 4] {
        let mut out: [Vec<String>; 4] = Default::default();
        for id in 2..self.v {
            let pc = self.plain_ctx(self.ctx_of(Some(id as u32)));
            let k = usize::from(pc.tot != 0.0) * 2 + usize::from(pc.cv.is_some());
            if out[k].len() < per {
                let (start, end) = self.word_byte_range(id);
                let mut buf = vec![0u8; end - start];
                self.raw.read_exact_at(start, &mut buf);
                out[k].push(String::from_utf8_lossy(&buf).into_owned());
            }
            if out.iter().all(|v| v.len() == per) {
                break;
            }
        }
        out
    }
}

enum SliceOrTemp<'a> {
    Borrowed(&'a [u8]),
    Temp(crate::mmap::TempMapped),
}

impl SliceOrTemp<'_> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            SliceOrTemp::Borrowed(s) => s,
            SliceOrTemp::Temp(t) => t,
        }
    }
}

/// Non-`Send`, non-`Sync` load-time view over `Lm`'s underlying files (`TempMapped` until the view drops; it borrows the `Lm`).
pub(crate) struct LmStartupView<'a> {
    lm: &'a Lm,
    raw: Option<SliceOrTemp<'a>>,
    voff_img: Option<SliceOrTemp<'a>>,
    classes: Option<SliceOrTemp<'a>>,
    kn: Option<SliceOrTemp<'a>>,
}

impl<'a> LmStartupView<'a> {
    /// Returns `(start, end)` byte offsets inside `raw` for vocabulary word `i` (`0 <= i < lm.v`).
    #[inline]
    fn word_range_in_raw(&self, i: usize, raw: Option<&[u8]>) -> (usize, usize) {
        match &self.lm.layout {
            LmLayout::V1 { voff, .. } => {
                let (v0, v1) = match (voff, &self.voff_img) {
                    (IdxTab::Heap(v), _) => (v[i] as usize, v[i + 1] as usize),
                    (IdxTab::Mapped { off, .. }, Some(img)) => {
                        let s = img.as_slice();
                        (crate::le32(s, off + 4 * i) as usize, crate::le32(s, off + 4 * (i + 1)) as usize)
                    }
                    _ => {
                        let (a, b) = voff.get_pair(i);
                        (a as usize, b as usize)
                    }
                };
                (v0 + 2, v1)
            }
            LmLayout::V2 { voff_off, vocab_off, vocab_bytes, .. } => {
                let (v0, v1) = match raw {
                    Some(b) => {
                        let off = voff_off.checked_add(4 * i).unwrap_or_else(|| io_panic());
                        if off.checked_add(8).is_none_or(|e| e > b.len()) {
                            io_panic();
                        }
                        (crate::le32(b, off) as usize, crate::le32(b, off + 4) as usize)
                    }
                    None => {
                        let pair = self.lm.raw.read_u64_le(*voff_off + 4 * i);
                        ((pair as u32) as usize, ((pair >> 32) as u32) as usize)
                    }
                };
                if v0 > v1 || v1 > *vocab_bytes {
                    io_panic();
                }
                let start = vocab_off.checked_add(v0).unwrap_or_else(|| io_panic());
                let end = vocab_off.checked_add(v1).unwrap_or_else(|| io_panic());
                (start, end)
            }
        }
    }

    #[inline]
    pub(crate) fn word_id(&self, w: &str) -> Option<u32> {
        let Some(raw) = self.raw.as_ref().map(SliceOrTemp::as_slice) else {
            return self.lm.word_id(w);
        };
        match w {
            "<s>" => return Some(0),
            "</s>" => return Some(1),
            _ => {}
        }
        let wb = w.as_bytes();
        let (mut lo, mut hi) = (2usize, self.lm.v);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (start, end) = self.word_range_in_raw(mid, Some(raw));
            if end > raw.len() {
                io_panic();
            }
            match raw[start..end].cmp(wb) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid as u32),
            }
        }
        None
    }

    #[inline]
    pub(crate) fn count(&self, w: &str) -> u64 {
        let Some(id) = self.word_id(w) else { return 0 };
        let Some(raw) = self.raw.as_ref().map(SliceOrTemp::as_slice) else {
            return self.lm.uni(id as usize);
        };
        let i = id as usize;
        match &self.lm.layout {
            LmLayout::V1 { uni_off, .. } => crate::le64(raw, *uni_off + 8 * i),
            LmLayout::V2 { uni_low_off, uni_ov_idx_off, uni_ov_val_off, n_ov_uni, .. } => {
                if i >= self.lm.v {
                    io_panic();
                }
                let low = *raw.get(*uni_low_off + i).unwrap_or_else(|| io_panic());
                if low < 255 {
                    low as u64
                } else {
                    let (mut lo, mut hi) = (0usize, *n_ov_uni);
                    let mut found = None;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let key = crate::le32(raw, *uni_ov_idx_off + 4 * mid);
                        match key.cmp(&id) {
                            std::cmp::Ordering::Less => lo = mid + 1,
                            std::cmp::Ordering::Greater => hi = mid,
                            std::cmp::Ordering::Equal => {
                                found = Some(mid);
                                break;
                            }
                        }
                    }
                    let pos = found.unwrap_or_else(|| io_panic());
                    let val = crate::le64(raw, *uni_ov_val_off + 8 * pos);
                    if val < 255 {
                        io_panic();
                    }
                    val
                }
            }
        }
    }

    pub(crate) fn word_ids_iter<'s, W: std::borrow::Borrow<str>, I: Iterator<Item = W>>(&'s self, words: I) -> StartupWordIds<'s, 'a, I> {
        StartupWordIds { sv: self, words, j: 2, top: Vec::new() }
    }

    /// `PlainCtx::seen` without the block cache: the same walk over the view's bytes of the model.
    pub(crate) fn seen<'b>(&'b self, ctx: &'b PlainCtx<'_>) -> impl Iterator<Item = (u32, u32)> + 'b {
        debug_assert!(std::ptr::eq(self.lm, ctx.lm), "a context of another model");
        ctx.seen_in(self.raw.as_ref().map(SliceOrTemp::as_slice))
    }

    #[inline]
    pub(crate) fn unigram_back_both(&self, w: Option<u32>, lp: f64) -> [f64; 2] {
        let (Some(kn), Some(kn_bytes), Some(id)) = (&self.lm.kn, self.kn.as_ref().map(SliceOrTemp::as_slice), w) else {
            return self.lm.unigram_back_both(w, lp);
        };
        if id < 2 {
            let pb = pow10(lp);
            return [pb, pb];
        }
        let pb = pow10(lp);
        let np1 = crate::le32(kn_bytes, KN_N + 4 * id as usize) as u64 + 1;
        // Exact left-to-right IEEE-754 operation order matching `Lm::kn_blend`: `(beta * np1) / total + (1 - beta) * pb`.
        [Profile::Chat, Profile::Formal].map(|p| match self.lm.kn_beta_of(Scoring { lam: p.lambda(), profile: Some(p) }) {
            Some(beta) => beta * np1 as f64 / kn.total as f64 + (1.0 - beta) * pb,
            None => pb,
        })
    }

    #[inline]
    pub(crate) fn class_emit(&self, w: Option<u32>) -> Option<(usize, f64)> {
        let (Some(c), Some(cb), Some(id)) = (&self.lm.classes, self.classes.as_ref().map(SliceOrTemp::as_slice), w) else {
            return self.lm.class_emit(w);
        };
        let i = id as usize;
        let cw = u16::from_le_bytes(cb[c.cls_off + 2 * i..c.cls_off + 2 * i + 2].try_into().unwrap());
        (cw != NO_CLASS).then(|| {
            let em = f64::from_le_bytes(cb[c.emit_off + 8 * i..c.emit_off + 8 * i + 8].try_into().unwrap());
            (cw as usize, em)
        })
    }
}

/// `Lm::scores`: what `PredCtx::word_by_id_found` gives, bit for bit, from side fields read elsewhere. `p10` is `pow10` of the word's score.
pub(crate) struct Scores<'a> {
    pub(crate) ctx: PlainCtx<'a>,
    lam: f64,
    blend: Blend,
    /// `PlainCtx::pc_row`, read when a word without an edge first asks for it.
    row: std::cell::OnceCell<Option<Vec<f64>>>,
}

/// `Lm::blend`.
#[derive(Clone, Copy)]
pub(crate) struct Blend {
    beta: Option<f64>,
    total: u64,
}

impl Blend {
    /// `Lm::kn_blend`. `side`: `None` for a word the model lacks.
    #[inline]
    pub(crate) fn pb(&self, side: Option<&SideFields>, p10: f64) -> f64 {
        match (self.beta, side) {
            (Some(beta), Some(x)) => beta * x.np1 as f64 / self.total as f64 + (1.0 - beta) * p10,
            _ => p10,
        }
    }
}

impl Scores<'_> {
    /// The probability of a word the context's row has with count `k` (0 is as good as no edge). Its id is 2 or more.
    #[inline]
    pub(crate) fn seen(&self, k: u32, side: &SideFields, p10: f64) -> f64 {
        if k == 0 { self.unseen(Some(side), p10) } else { self.ctx.kept(k) + self.ctx.back * self.blend.pb(Some(side), p10) }
    }
    /// The back-off term of a word, and the same with its class mixed in when the context and the word have one (`PlainCtx::base`).
    #[inline]
    pub(crate) fn back_off(&self, side: &SideFields, p10: f64) -> (f64, f64) {
        let pb = self.blend.pb(Some(side), p10);
        let row = if side.class == NO_CLASS { None } else { self.classes() };
        (pb, row.map_or(pb, |row| self.ctx.mixed(pb, row[side.class as usize], side.emit)))
    }
    /// `PlainCtx::pc_row`, read once.
    pub(crate) fn classes(&self) -> Option<&[f64]> {
        self.row.get_or_init(|| self.ctx.pc_row()).as_deref()
    }
    /// The probability of a word the row does not have.
    pub(crate) fn unseen(&self, side: Option<&SideFields>, p10: f64) -> f64 {
        let pb = self.blend.pb(side, p10);
        if let (Some(c), Some(x)) = (&self.ctx.lm.classes, side.filter(|x| x.class != NO_CLASS)) {
            if let Some(row) = self.classes() {
                return self.ctx.back * ((1.0 - c.mu) * pb + c.mu * row[x.class as usize] * x.emit);
            }
        }
        self.ctx.back * pb
    }
    #[inline]
    pub(crate) fn term(&self, p: f64, lp: f64) -> f64 {
        word_term(self.lam, p, lp)
    }
    /// No less than `term`, without the logarithm.
    #[inline]
    pub(crate) fn term_most(&self, p: f64, lp: f64) -> f64 {
        self.lam * log10_most(p) + (1.0 - self.lam) * lp
    }
}

/// An upper bound of `log10(x)` for a positive normal or infinite `x`: the logarithm of the mantissa lies at most 0.08607133 above the chord. A model
/// file whose weights overflow gives an infinite probability, and no finite number is a bound of its logarithm.
#[inline]
fn log10_most(x: f64) -> f64 {
    let b = x.to_bits();
    let e = ((b >> 52) & 0x7ff) as i64 - 1023;
    if e == 1024 {
        return x;
    }
    let m = f64::from_bits((b & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    (e as f64 + (m - 1.0) + 0.086_071_332_1) * std::f64::consts::LOG10_2 + 1e-9
}

/// What the scores read of one word in the two side files: `N'` (0 without `kn.sjkn`), the class (`0xFFFF`: none, or no `classes.sjc`) and `emit`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct SideFields {
    pub(crate) np1: u32,
    pub(crate) class: u16,
    pub(crate) emit: f64,
}

impl SideFields {
    pub(crate) fn same_bits(&self, o: &SideFields) -> bool {
        (self.np1, self.class, self.emit.to_bits()) == (o.np1, o.class, o.emit.to_bits())
    }
}

/// What the precompiled index is made from and checked against, read through the load-time view (`predidx::order`).
impl LmStartupView<'_> {
    /// `u32::MAX` stands for an `N'` that does not fit, which no index is built with.
    pub(crate) fn side_fields(&self, id: u32) -> SideFields {
        let i = id as usize;
        let np1 = match (&self.lm.kn, self.kn.as_ref().map(SliceOrTemp::as_slice)) {
            (None, _) => 0,
            (Some(_), Some(b)) => crate::le32(b, KN_N + 4 * i).saturating_add(1),
            (Some(kn), None) => u32::try_from(kn.np1(i)).unwrap_or(u32::MAX),
        };
        let (class, emit) = match (&self.lm.classes, self.classes.as_ref().map(SliceOrTemp::as_slice)) {
            (None, _) => (NO_CLASS, 0.0),
            (Some(c), Some(b)) => (le_u16(b, c.cls_off + 2 * i), le_f64(b, c.emit_off + 8 * i)),
            (Some(c), None) => (c.cls(i), c.emit(i)),
        };
        SideFields { np1, class, emit }
    }

    /// The largest Pc[any class][`cw`], for every `cw`; empty without a class table.
    pub(crate) fn class_most(&self) -> Vec<f64> {
        let Some(c) = &self.lm.classes else { return Vec::new() };
        let bytes = self.classes.as_ref().map(SliceOrTemp::as_slice);
        let mut most = vec![0.0f64; c.k3];
        for cv in 0..c.k3 {
            let row = |cw: usize| bytes.map(|b| le_f64(b, c.pc_off + 8 * (cv * c.k3 + cw)));
            most.iter_mut().enumerate().for_each(|(cw, m)| *m = m.max(row(cw).unwrap_or_else(|| c.pc(cv, cw))));
        }
        most
    }

    /// `Lm::unseen_most_of` from the view's own copy of the back-off formula.
    pub(crate) fn unseen_most(&self, w: Option<u32>, lp: f64, most: &[f64]) -> [f64; 2] {
        self.lm.unseen_most_of(self.unigram_back_both(w, lp), self.class_emit(w), lp, most)
    }

    /// The first character of vocabulary word `id` (`None`: an empty word, or bytes that start with none).
    pub(crate) fn first_char(&self, id: usize) -> Option<char> {
        let raw = self.raw.as_ref().map(SliceOrTemp::as_slice);
        let (s, e) = self.word_range_in_raw(id, raw);
        let mut b = [0u8; 4];
        let b = &mut b[..(e - s).min(4)];
        match raw {
            Some(r) => b.copy_from_slice(&r[s..s + b.len()]),
            None => self.lm.raw.read_exact_at(s, b),
        }
        b.utf8_chunks().next()?.valid().chars().next()
    }

    /// SHA-256 of `classes.sjc`; zeros without one. It is not taken when the file is loaded: only an index file asks for it.
    pub(crate) fn classes_sha256(&self) -> [u8; 32] {
        let Some(c) = &self.lm.classes else { return [0; 32] };
        match &self.classes {
            Some(b) => crate::eval::sha256(b.as_slice()),
            None => {
                let mut b = vec![0; c.pc_off + 8 * c.k3 * c.k3];
                c.raw.read_exact_at(0, &mut b);
                crate::eval::sha256(&b)
            }
        }
    }
}

pub(crate) struct StartupWordIds<'s, 'a, I> {
    sv: &'s LmStartupView<'a>,
    words: I,
    j: usize,
    top: Vec<u8>,
}

impl<'s, 'a, W: std::borrow::Borrow<str>, I: Iterator<Item = W>> Iterator for StartupWordIds<'s, 'a, I> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let w = self.words.next()?;
        let ws = w.borrow();
        let wb = ws.as_bytes();
        if wb < self.top.as_slice() || ws == "<s>" || ws == "</s>" {
            return Some(self.sv.word_id(ws).unwrap_or(u32::MAX));
        }
        self.top.clear();
        self.top.extend_from_slice(wb);
        if self.j >= self.sv.lm.v {
            return Some(u32::MAX);
        }
        let raw = self.sv.raw.as_ref().map(SliceOrTemp::as_slice);
        while self.j < self.sv.lm.v {
            let (start, end) = self.sv.word_range_in_raw(self.j, raw);
            let ord = match raw {
                Some(b) => {
                    if end > b.len() {
                        io_panic();
                    }
                    b[start..end].cmp(wb)
                }
                None => self.sv.lm.raw.cmp_bytes_at(start, end - start, wb),
            };
            match ord {
                std::cmp::Ordering::Less => self.j += 1,
                std::cmp::Ordering::Equal => return Some(self.j as u32),
                std::cmp::Ordering::Greater => return Some(u32::MAX),
            }
        }
        Some(u32::MAX)
    }
}

#[cfg(test)]
thread_local! {
    static PRED_CTX_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Columns a cached `Sinit::Lift` decode took from its cache (the `Sinit::Off` decodes are not counted).
    static LIFT_COLS_REUSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_lift_cols_reused_for_test() -> usize {
    LIFT_COLS_REUSED.with(|c| c.replace(0))
}

#[cfg(test)]
pub(crate) fn take_pred_ctx_calls_for_test() -> usize {
    PRED_CTX_CALLS.with(|c| c.replace(0))
}

/// Transient per-query prediction context returned by `Lm::pred_ctx` (dropped at the end of `predict_capped`).
pub(crate) struct PredCtx {
    ctx: Ctx,
    succ: Option<Vec<u32>>,
    succ_cnt: Option<Vec<u32>>,
    pc_row: Option<Vec<f64>>,
}

impl PredCtx {
    #[inline]
    pub(crate) fn find_succ(&self, lm: &Lm, w: u32) -> Option<usize> {
        if self.ctx.lo >= self.ctx.hi {
            return None;
        }
        match &self.succ {
            Some(s) => s.binary_search(&w).ok(),
            None => match &lm.layout {
                LmLayout::V1 { nxt_off, nxt_fence, .. } => lm.raw.binary_search_u32_subrange_fenced(*nxt_off, self.ctx.lo, self.ctx.hi, w, nxt_fence.as_ref()).ok(),
                LmLayout::V2 { edges_off, edges_fence, .. } => lm.raw.binary_search_u32_low24_subrange_fenced(*edges_off, self.ctx.lo, self.ctx.hi, w, edges_fence.as_ref()).ok().map(|(j, _)| j),
            },
        }
    }

    #[inline]
    pub(crate) fn word_by_id_found(&self, lm: &Lm, cfg: Scoring, w: Option<u32>, found: Option<usize>, lp: f64) -> f64 {
        let pb = lm.kn_blend(lm.kn_beta_of(cfg), w, pow10(lp));
        let back = f64::from_bits(self.ctx.back_bits);
        if let Some(j) = found {
            let k = match &self.succ_cnt {
                Some(sc) => sc[j],
                None => match &lm.layout {
                    LmLayout::V1 { cnt_off, .. } => lm.raw.read_u32_le(*cnt_off + 4 * (self.ctx.lo + j)),
                    LmLayout::V2 { edges_off, cnt_ov_idx_off, cnt_ov_val_off, n_ov_cnt, cnt_ov_fence, .. } => {
                        let edge_idx = self.ctx.lo + j;
                        let c_low = lm.raw.read_u8(*edges_off + 4 * edge_idx + 3);
                        lm.v2_resolve_cnt(*cnt_ov_idx_off, *cnt_ov_val_off, *n_ov_cnt, cnt_ov_fence.as_ref(), edge_idx, c_low)
                    }
                },
            };
            if k != 0 {
                return word_term(cfg.lam, (k as f64 - lm.d) / (self.ctx.tot as f64) + back * pb, lp);
            }
        }
        if self.ctx.cv != NO_CLASS {
            if let (Some(c), Some(w)) = (&lm.classes, w) {
                let cw = c.cls(w as usize);
                if cw != NO_CLASS {
                    let pc = match &self.pc_row {
                        Some(r) => r[cw as usize],
                        None => c.pc(self.ctx.cv as usize, cw as usize),
                    };
                    return word_term(cfg.lam, back * ((1.0 - c.mu) * pb + c.mu * pc * c.emit(w as usize)), lp);
                }
            }
        }
        word_term(cfg.lam, back * pb, lp)
    }
}

/// Python `10 ** lp` is libm `pow`. With a constant base LLVM rewrites `powf` to `exp10`, which rounds
/// differently in the last bit (seen as 1-ulp score differences), so the base is hidden from the optimizer.
pub(crate) fn pow10(lp: f64) -> f64 {
    std::hint::black_box(10.0f64).powf(lp)
}

/// Python `f"{x:g}"` for a number in [0, 1] (6 significant digits, no trailing zeros): `1`, `0.5`, `0.123457`, `1e-05`.
fn fmt_g(x: f64) -> String {
    let e = format!("{x:.5e}");
    let (m, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() };
    if exp < -4 { format!("{}e-{:02}", trim(m), -exp) } else { trim(&format!("{:.*}", (5 - exp) as usize, x)) }
}

fn word_term(lam: f64, p: f64, lp: f64) -> f64 {
    lam * p.log10() + (1.0 - lam) * lp
}

#[inline]
fn decode_word_term(lam: f64, p: f64, lp: f64) -> f64 {
    word_term(lam, p, lp) + WORD_PEN
}

#[inline]
fn decode_eos_term(lam: f64, p: f64) -> f64 {
    lam * EOS_SCALE * p.log10()
}

/// Demotion table (docs/spec/decoder.md §2.4): `reading<TAB>word<TAB>delta<TAB>
/// category<TAB>source` rows. A word under a reading (syllables joined by `-`), or under `*` (every
/// reading), loses `delta` from its term score in decoding. A specific reading wins over `*`.
/// Only the format is checked here; `CappedLexicon::new` and `Demote::check` also require every row to
/// name an entry of the lexicon. The strict rules are mirrored by `load_demote` in reference/proto/lm.py.
#[derive(Clone, Default)]
pub struct Demote {
    /// (reading or "*", word, delta), in file order.
    rows: Vec<(String, String, f64)>,
}

/// Characters a field may not start or end with (the same set in lm.py): no stray whitespace.
pub(crate) const DEMOTE_EDGE: [char; 6] = [' ', '\t', '\r', '\x0b', '\x0c', '\u{a0}'];

/// `[0-9]+` or `[0-9]+.[0-9]+`, ASCII only (Python's `float` would also take `2_0`, other scripts' digits, ` 2`, `1e1`).
fn plain_decimal(s: &str) -> bool {
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    match s.split_once('.') {
        Some((a, b)) => digits(a) && digits(b),
        None => digits(s),
    }
}

impl Demote {
    /// `None` on a malformed row: not 5 non-empty fields, a field with surrounding whitespace, delta not
    /// a plain decimal that is finite and positive, a repeated (reading, word) key. Lines end at `\n`
    /// with an optional `\r` before it; empty lines and `#` lines are skipped.
    pub fn parse(text: &str) -> Option<Demote> {
        let mut rows: Vec<(String, String, f64)> = Vec::new();
        for line in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').collect();
            let [reading, word, delta, category, source] = f[..] else { return None };
            let edge = |s: &str| s.is_empty() || s.starts_with(DEMOTE_EDGE) || s.ends_with(DEMOTE_EDGE);
            if [reading, word, delta, category, source].into_iter().any(edge) || !plain_decimal(delta) {
                return None;
            }
            let delta: f64 = delta.parse().ok().filter(|d: &f64| d.is_finite() && *d > 0.0)?;
            if rows.iter().any(|(r, w, _)| r == reading && w == word) {
                return None;
            }
            rows.push((reading.to_string(), word.to_string(), delta));
        }
        Some(Demote { rows })
    }

    /// The table's rows as entry positions: `(position, delta)` sorted by position, a specific reading overriding `*`, and per row whether it
    /// named an entry. Only one part of the lexicon is looked at: the positions `scan` (for `*` rows) and the readings whose entries are the
    /// layer's (`layer` true) or the core's (false). `word_at` gives the word at a position of that part.
    fn resolve<W: std::borrow::Borrow<str>>(&self, base: &crate::LexStartupView<'_>, word_at: impl Fn(usize) -> W, scan: std::ops::Range<usize>, layer: bool) -> (Vec<(usize, f64)>, Vec<bool>) {
        let mut at: std::collections::BTreeMap<usize, f64> = std::collections::BTreeMap::new();
        let mut found = vec![false; self.rows.len()];
        let stars: HashMap<&str, (usize, f64)> = self.rows.iter().enumerate().filter(|(_, (r, _, _))| r == "*").map(|(i, (_, w, d))| (w.as_str(), (i, *d))).collect();
        if !stars.is_empty() {
            for p in scan {
                let w = word_at(p);
                if let Some(&(i, d)) = stars.get(w.borrow()) {
                    at.insert(p, d);
                    found[i] = true;
                }
            }
        }
        for (i, (reading, word, d)) in self.rows.iter().enumerate().filter(|(_, (r, _, _))| r != "*") {
            let syls: Vec<String> = reading.split('-').map(str::to_string).collect();
            let Some(r) = base.find(&base.lex().ids(&syls)) else { continue };
            if base.lex().in_layer(r) != layer {
                continue;
            }
            for p in base.range(r) {
                if word_at(p).borrow() == word {
                    at.insert(p, *d);
                    found[i] = true;
                }
            }
        }
        (at.into_iter().collect(), found)
    }

    /// Whether every row names an entry of `lex` (what `Engine::new` requires of demote.tsv).
    pub fn check(&self, lex: &Lexicon) -> bool {
        let lv = lex.startup_view();
        self.rows.iter().all(|(reading, word, _)| {
            if reading == "*" { lv.has_word(word) } else { lv.has(&reading.split('-').map(str::to_string).collect::<Vec<_>>(), word) }
        })
    }
}

/// The capped entries of a lexicon's core (cap_overlay in lm.py): the part of `CappedLexicon` that does not depend on the enabled packs when the
/// lexicon keeps them in a layer, so engines that differ only in their packs share one (`Arc`). It also holds the core's part of the prediction
/// index, built on first use.
pub struct CappedCore {
    /// The core's part of the V3 prediction index, with the identity of the model that built it.
    index: OnceLock<Arc<crate::predict::IndexCore>>,
    /// The core's part of the digits layer's legal tails (`CappedLexicon::legal`), built on first use.
    legal: OnceLock<Arc<crate::digits::Legal>>,
    ents: CappedEnts,
    /// Demotion resolved once per entry: `(position in ents, delta)` sorted by position; empty without a table.
    deltas: Vec<(usize, f64)>,
    /// Per row of the demotion table: it names a core entry.
    found: Vec<bool>,
    /// One bit per core entry position whose word is in the capping overlay.
    overlay_bits: Vec<u64>,
    /// Only for a core that was parsed with pack rows in it (no layer): one bit per entry position whose score is not main's capped score (a
    /// forced pack word, or a pack word the model never saw), so `readings` can redo main's capping; empty otherwise.
    pack_bits: Vec<u64>,
    /// Only for such a core: its forced pack words, as `CappedLexicon::packs`.
    packs: Vec<(u32, u32)>,
    /// The unseen ceiling (`with_packs_ceil`; the layer's part uses this one): the count, and one bit per core entry position whose word is in a generated
    /// overlay row (kept beside `overlay_bits` so `main_list` redoes the same capping). `None` and empty without it: today's scores.
    unseen_ceil: Option<f64>,
    ceil_bits: Vec<u64>,
    /// Curated anti-split word bits over `base.core_find_wix` (`names-add.tsv` + `overlay-add.tsv` `slang` rows).
    /// Deliberately excluded from `cap_bits_bytes` and `cap_bits_sha256` (`SJPI0001` binding invariant).
    curated_bits: Vec<u64>,
    /// Curated words with no core word index (`colloq_ranges` only). Excluded from `cap_bits_sha256`.
    curated_extra: HashSet<String>,
    /// The readings the zhuyin prediction list leaves out (`PredExcl`), shared with every `predict::Index` built over this core.
    pred_excl: Arc<PredExcl>,
    /// The content hash of the `predidx-core.sjpi` this core was read from; `None` for one capped here. What `packs-default.sjpk` is bound to.
    image_hash: Option<[u8; 32]>,
    built_for: (u64, usize, usize),
}

/// The bytes `CappedCore::cap_bits_sha256` hashes.
pub(crate) fn cap_bits_bytes(overlay: &[u64], pack: &[u64], ceil: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(27 + (overlay.len() + pack.len() + ceil.len()) * 8);
    for (tag, bits) in [(1u8, overlay), (2, pack), (3, ceil)] {
        out.push(tag);
        out.extend_from_slice(&(bits.len() as u64).to_le_bytes());
        bits.iter().for_each(|w| out.extend_from_slice(&w.to_le_bytes()));
    }
    out
}

/// The bytes of one capped entry in `predidx-core.sjpi`, laid out like an entry of `lexicon-core.sjlx`: `off`, `len` (u32), then the bits of
/// the score (f64), little-endian.
pub(crate) const CAPPED_ENT_BYTES: usize = 16;

#[inline]
pub(crate) fn capped_ent_from_le(b: &[u8; CAPPED_ENT_BYTES]) -> crate::Ent {
    crate::Ent { off: crate::le32(b, 0), len: crate::le32(b, 4), score: f64::from_bits(crate::le64(b, 8)) }
}

/// The capped entries of the lexicon's core, one per entry position: built on the heap (`CappedCore::capped`), or the `capped_ents` section
/// of a mapped `predidx-core.sjpi`, each entry decoded little-endian where it is read (no `unsafe`, no reinterpreted slice), like
/// `predict::Ents`. The mapped arm holds the image and takes its slice at every access.
pub(crate) enum CappedEnts {
    Built(Vec<crate::Ent>),
    Mapped { image: Arc<crate::predidx::Image>, off: usize, n: usize },
}

impl Default for CappedEnts {
    fn default() -> CappedEnts {
        CappedEnts::Built(Vec::new())
    }
}

impl CappedEnts {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            CappedEnts::Built(v) => v.len(),
            CappedEnts::Mapped { n, .. } => *n,
        }
    }
    /// The entry at position `p`; panics past the end, like a slice.
    #[inline]
    pub(crate) fn get(&self, p: usize) -> crate::Ent {
        self.get_with_map(p, None)
    }
    /// `get`, read from a transient `TempMapped` (`temp_map`) when supplied.
    #[inline]
    pub(crate) fn get_with_map(&self, p: usize, tmp: Option<&crate::mmap::TempMapped>) -> crate::Ent {
        match self {
            CappedEnts::Built(v) => v[p],
            CappedEnts::Mapped { image, off, n } => {
                assert!(p < *n, "capped entry index out of bounds");
                let at = off + p * CAPPED_ENT_BYTES;
                let b: [u8; CAPPED_ENT_BYTES] = match tmp {
                    Some(t) => t[at..at + CAPPED_ENT_BYTES].try_into().unwrap(),
                    None => image.read_array::<CAPPED_ENT_BYTES>(at),
                };
                capped_ent_from_le(&b)
            }
        }
    }
    pub(crate) fn temp_map(&self) -> Option<crate::mmap::TempMapped> {
        match self {
            CappedEnts::Built(_) => None,
            CappedEnts::Mapped { image, .. } => image.temp_map(),
        }
    }
    /// The entries at the positions `range`, in order.
    #[cfg(test)]
    pub(crate) fn to_vec(&self, range: std::ops::Range<usize>) -> Vec<crate::Ent> {
        self.to_vec_with_map(range, None)
    }

    /// The entries at the positions `range`, in order, using a transient `TempMapped` when supplied.
    pub(crate) fn to_vec_with_map(&self, range: std::ops::Range<usize>, tmp: Option<&crate::mmap::TempMapped>) -> Vec<crate::Ent> {
        match self {
            CappedEnts::Built(v) => v[range].to_vec(),
            CappedEnts::Mapped { image, off, n } => {
                assert!(range.start <= range.end && range.end <= *n, "capped entry range out of bounds");
                let count = range.len();
                if count == 0 {
                    return Vec::new();
                }
                let start = off + range.start * CAPPED_ENT_BYTES;
                let end = start + count * CAPPED_ENT_BYTES;
                if let Some(t) = tmp {
                    return t[start..end].as_chunks::<CAPPED_ENT_BYTES>().0.iter().map(capped_ent_from_le).collect();
                }
                if let Some(b) = image.owned_bytes() {
                    return b[start..end].as_chunks::<CAPPED_ENT_BYTES>().0.iter().map(capped_ent_from_le).collect();
                }
                let mut buf = vec![0u8; count * CAPPED_ENT_BYTES];
                image.read_exact_at(start, &mut buf);
                buf.as_chunks::<CAPPED_ENT_BYTES>().0.iter().map(capped_ent_from_le).collect()
            }
        }
    }
}

/// The capped entries of the lexicon's layer, laid out like `Lexicon::layer_ents` (each reading re-sorted by the capped score).
#[derive(Default)]
struct CappedLayer {
    ents: CappedEnts,
    /// `(entry position in the lexicon's numbering, delta)`, sorted.
    deltas: Vec<(usize, f64)>,
    /// One bit per layer entry (the index into `Lexicon::layer_ents`): its word is in the capping overlay / its score is not main's capped score.
    overlay_bits: Vec<u64>,
    pack_bits: Vec<u64>,
    /// One bit per layer entry: its word is in a generated overlay row (the unseen ceiling; empty without one).
    ceil_bits: Vec<u64>,
}

/// The lexicon as decoding sees it: same readings and string pool as the original (shared), with the
/// overlay cap applied to scores and every reading re-sorted (cap_overlay in lm.py). Decoding only;
/// syllable generation and candidate lists keep using the original lexicon.
pub struct CappedLexicon {
    /// V3 prediction index, built on first use, with the identity of the model that built it. It shares the capped core's part (`IndexCore`).
    index: OnceLock<(crate::predict::Index, (u64, usize, usize))>,
    base: Arc<Lexicon>,
    core: Arc<CappedCore>,
    layer: CappedLayer,
    /// The forced pack words (docs/spec/decoder.md §2.5: pack rows tagged `PACK_OOV_TAG`): `(off, len)` into
    /// the lexicon's string pool, one per distinct string, sorted by the string's bytes. Empty without a pack (the lexicon then behaves exactly as before).
    packs: Vec<(u32, u32)>,
    /// The strings of `packs`, in its order: the decoder asks for every candidate whether it is one of them (`is_pack`).
    pack_words: Box<[Box<str>]>,
    /// `Lm::identity` of the model the lexicon was capped with: `readings` must get the same one.
    built_for: (u64, usize, usize),
    /// The reading term (docs/spec/decoder.md §5, `with_reading`): while `reading_active` the decoder adds it to the path score of every
    /// single-character word that learning did not lift. `None` for a lexicon built without it (unit tests, `CappedLexicon::new`), whose arithmetic is then untouched.
    reading: Option<Arc<crate::reading::ReadingDecode>>,
    /// The reading term and the model id of every entry of the one-syllable readings (docs/spec/decoder.md §5, `with_one_syllable`): of this lexicon, its
    /// packs and its model, so it is not shared. `None` for a lexicon built without it (the evaluation CLI, unit tests), which works both out at each use.
    one_syllable: Option<crate::one_syllable::OneSyllable>,
    /// Evaluation switch (`set_reading_active`, `Engine::set_reading_decode`, the CLIs' `--no-reading-decode`): off, the decoder ignores `reading`.
    /// Atomic because the capped lexicon is shared (`Arc`) and the switch is flipped on a loaded model.
    reading_active: std::sync::atomic::AtomicBool,
    /// The word-boost table (docs/spec/decoder.md §4.8, `with_word_boost`): the entry positions (this lexicon's numbering, sorted) of its rows,
    /// the summary-line marks of the files it was read from (`WordBoost::marks`), and the sorted deduplicated boosted word strings.
    /// `None` for a lexicon built without the table, whose arithmetic is then untouched.
    boost: Option<(Vec<usize>, Vec<String>, Vec<String>)>,
    /// Evaluation switch (`set_word_boost`; the CLIs' `--no-word-boost`): off, the decoder ignores `boost`. Atomic like `reading_active`.
    boost_on: std::sync::atomic::AtomicBool,
    /// The bits of the value one use of a table row adds (`WORD_BOOST`, or the CLIs' evaluation-only `--word-boost V`).
    boost_value: std::sync::atomic::AtomicU64,
}

/// docs/spec/decoder.md §4.8: what one use of a row of `word-boost.tsv` adds to the word's term on a decoder path (log10, the n-gram score's
/// scale; one value for every row). Selected by the SCHOOL-1 contract §2.4 (revision 8): the value of the grid {0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0}
/// that puts the most of the school check set's B rows first in the shipping chat setting, measured with `shanjie-eval --word-boost V`
/// (22 rows: 4 without the table, 10 at 2.0; n-gram alone 17 at 2.0, the rest lost to the rerank and the colloquial term).
pub const WORD_BOOST: f64 = 2.0;

/// One row of `word-boost.tsv` as `WordBoost::parse_rows` reads it: its line in the file (from 1), the word, the reading's syllables and
/// whether the layer column says `school-list` (else `base`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordBoostRow {
    pub line: usize,
    pub word: String,
    pub syls: Vec<String>,
    pub school: bool,
}

/// The word-boost table (docs/spec/decoder.md §4.8; `data/lexicon/word-boost.tsv`), loaded and checked against the layers by
/// `engine::load_word_boost`: the (reading, word) pairs in effect and the SHA-256 of the file's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordBoost {
    rows: Vec<(Vec<String>, String)>,
    sha256: String,
    /// One summary-line mark per file the rows came from, in order, without the leading `+`: `wb:<sha8>` for `word-boost.tsv`, `pb:<pack>:<sha8>`
    /// for a pack's table (docs/spec/decoder.md §4.8).
    marks: Vec<String>,
}

impl WordBoost {
    /// The rows of the file's text, format only: `word<TAB>reading<TAB>layer<TAB>note`, the reading's syllables separated by one space,
    /// the layer `base` or `school-list`; `#` lines and blank lines are skipped. An error names the line: a row that is not four fields, a
    /// word that is not all Han characters, a reading with an empty syllable or not one syllable per character, a layer that is neither
    /// name, or a (reading, word) that an earlier row has.
    pub fn parse_rows(text: &str) -> Result<Vec<WordBoostRow>, String> {
        let mut rows: Vec<WordBoostRow> = Vec::new();
        let mut seen: HashSet<(Vec<String>, String)> = HashSet::new();
        for (i, l) in text.lines().enumerate() {
            if l.trim().is_empty() || l.starts_with('#') {
                continue;
            }
            let line = i + 1;
            let f: Vec<&str> = l.split('\t').collect();
            let [word, reading, layer, _] = f[..] else { return Err(format!("line {line}: expected word<TAB>reading<TAB>layer<TAB>note")) };
            if word.is_empty() || !word.chars().all(crate::learn::is_han) {
                return Err(format!("line {line}: the word is not all Han characters"));
            }
            let syls: Vec<String> = reading.split(' ').map(String::from).collect();
            if syls.iter().any(|s| s.is_empty() || s.contains(char::is_whitespace) || s.contains('-')) {
                return Err(format!("line {line}: the reading is not syllables separated by one space"));
            }
            if word.chars().count() != syls.len() {
                return Err(format!("line {line}: the word's length differs from its syllable count"));
            }
            let school = match layer {
                "base" => false,
                "school-list" => true,
                _ => return Err(format!("line {line}: the layer is neither base nor school-list")),
            };
            if !seen.insert((syls.clone(), word.to_string())) {
                return Err(format!("line {line}: this word under this reading is in an earlier row"));
            }
            rows.push(WordBoostRow { line, word: word.to_string(), syls, school });
        }
        Ok(rows)
    }

    /// The table of `rows` (those in effect) read from the file whose bytes are `text`.
    pub fn new(rows: impl IntoIterator<Item = WordBoostRow>, text: &str) -> WordBoost {
        WordBoost::labeled(rows, text, "wb")
    }

    /// `new` for a file whose mark is `<label>:<sha8>` (`pb:<pack>` for a pack's table).
    pub fn labeled(rows: impl IntoIterator<Item = WordBoostRow>, text: &str, label: &str) -> WordBoost {
        let sha256 = crate::eval::sha256_hex(text.as_bytes());
        WordBoost { rows: rows.into_iter().map(|r| (r.syls, r.word)).collect(), marks: vec![format!("{label}:{}", &sha256[..8])], sha256 }
    }

    /// The tables in `parts` as one: their rows and marks in order (the caller has checked that no (reading, word) is in two of them). Its
    /// `sha256` is the hash of the parts' hashes, so it names the combination; nothing reads a file's bytes back from it.
    pub fn merged<'a>(parts: impl IntoIterator<Item = &'a WordBoost>) -> WordBoost {
        let parts: Vec<&WordBoost> = parts.into_iter().collect();
        WordBoost {
            rows: parts.iter().flat_map(|p| p.rows.iter().cloned()).collect(),
            sha256: crate::eval::sha256_hex(parts.iter().map(|p| p.sha256.as_str()).collect::<String>().as_bytes()),
            marks: parts.iter().flat_map(|p| p.marks.iter().cloned()).collect(),
        }
    }

    /// The (syllables, word) pairs in effect.
    pub fn rows(&self) -> &[(Vec<String>, String)] {
        &self.rows
    }

    /// The SHA-256 (hex) of the file the table was read from.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// How many rows are in effect.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// What `CappedCore::capped` asks of a word (see there).
struct WordFlags {
    overlay: bool,
    pack: bool,
    forced: bool,
    generated: bool,
}

/// The overlay words of the capping as bits of the core's word index (`Lexicon::find_wix` of the lexicon's core view; `Engine::install_lm` builds it from
/// overlay-add.tsv and names-add.tsv by `feed_line`; the packs' words are the layer's, not in it): `bits` for the words of the main entries, `extra` for a
/// word that only a colloquial row has (no index; the shipped data has none), which is all `with_packs` could see of it.
pub struct CapMask {
    pub(crate) bits: Vec<u64>,
    pub(crate) extra: HashSet<String>,
    pub(crate) curated_bits: Vec<u64>,
    pub(crate) curated_extra: HashSet<String>,
    /// The `(wix, reading)` pairs of the `REFILL_TAG` rows, in file order (`PredExcl::new` sorts them).
    pub(crate) pred_excl: Vec<(u32, u32)>,
}

impl CapMask {
    pub(crate) fn new(lex: &Lexicon) -> CapMask {
        let n = lex.core_word_count().div_ceil(64);
        CapMask { bits: vec![0; n], extra: HashSet::new(), curated_bits: vec![0; n], curated_extra: HashSet::new(), pred_excl: Vec::new() }
    }

    /// One row of an overlay file (line end removed): the word of its second column is an overlay word. `colloq` holds the words of the colloquial rows,
    /// the only entries a word with no index can name; any other word with no index names no entry and is not kept.
    /// When `curated_all` is true (`names-add.tsv`) or column 4 is `"slang"` (`overlay-add.tsv`), the word is also recorded in `curated_bits` / `curated_extra`.
    #[cfg(test)]
    pub(crate) fn feed_line<S: std::borrow::Borrow<str> + Eq + std::hash::Hash>(&mut self, lex: &Lexicon, colloq: &HashSet<S>, line: &str, curated_all: bool) {
        let lv = lex.startup_view();
        self.feed_line_view(&lv, colloq, line, curated_all);
    }

    pub(crate) fn feed_line_view<S: std::borrow::Borrow<str> + Eq + std::hash::Hash>(&mut self, lex: &crate::LexStartupView<'_>, colloq: &HashSet<S>, line: &str, curated_all: bool) {
        if line.trim().is_empty() || line.starts_with('#') {
            return;
        }
        let mut cols = line.split('\t');
        let rd = cols.next().unwrap_or("");
        let Some(w) = cols.next() else { return };
        let tag = cols.nth(1);
        let curated = curated_all || tag == Some("slang");
        if tag == Some(REFILL_TAG) {
            self.pred_excl.extend(pred_excl_pair(lex, rd, w));
        }
        // A refill row (`is_refill`) sets no overlay bit (and clears none another row set); the anti-split mask below is decided as for any row,
        // the same as `feed_curated_line_view` on the mapped path.
        if !is_refill(tag) {
            match lex.find_wix(w) {
                Some(i) => self.bits[i as usize >> 6] |= 1 << (i & 63),
                None if colloq.contains(w) => {
                    self.extra.insert(w.to_string());
                }
                None => {}
            }
        }
        if curated {
            match lex.core_word_index(w).ok().map(|i| i as u32) {
                Some(i) => self.curated_bits[i as usize >> 6] |= 1 << (i & 63),
                None if colloq.contains(w) => {
                    self.curated_extra.insert(w.to_string());
                }
                None => {}
            }
        }
    }

    /// Curated-only line streaming for mapped `load_capped_core` and `load_curated_mask`: skips `core_word_index` on non-`slang` rows
    /// and builds `colloq` lazily only if a curated word misses `core_word_index`.
    pub(crate) fn feed_curated_line_view(&mut self, lex: &crate::LexStartupView<'_>, colloq: &mut Option<HashSet<String>>, line: &str, curated_all: bool) {
        if line.trim().is_empty() || line.starts_with('#') {
            return;
        }
        let mut cols = line.split('\t');
        let rd = cols.next().unwrap_or("");
        let Some(w) = cols.next() else { return };
        let tag = cols.nth(1);
        // The prediction exclusions are this scan's too (the mapped path reads no other copy of the files), so before the early return.
        if tag == Some(REFILL_TAG) {
            self.pred_excl.extend(pred_excl_pair(lex, rd, w));
        }
        if !curated_all && tag != Some("slang") {
            return;
        }
        match lex.core_word_index(w).ok().map(|i| i as u32) {
            Some(i) => self.curated_bits[i as usize >> 6] |= 1 << (i & 63),
            None => {
                let set = colloq.get_or_insert_with(|| lex.colloq_ranges().flatten().map(|p| lex.word(p).to_string()).collect());
                if set.contains(w) {
                    self.curated_extra.insert(w.to_string());
                }
            }
        }
    }
}

/// Column 4 of a pack row that the pack builder marks as forced (docs/spec/decoder.md §2.5): the word is unknown to the
/// model when decoding and keeps the pack's score. Other pack rows are capped as in main.
pub const PACK_OOV_TAG: &str = "acg-oov";

/// An overlay word's score capped at its corpus frequency, or lowered by the unseen penalty when the model never saw it.
/// `ceil` (`with_packs_ceil`, evaluation only): for a never-seen word of a generated overlay source the count it may at most be scored as.
fn capped_score_with_count(total: u64, score: f64, c: u64, ceil: Option<f64>) -> f64 {
    if c != 0 {
        score.min((c as f64 / total as f64).log10())
    } else {
        let s = score - UNSEEN_OVERLAY_PENALTY;
        ceil.map_or(s, |k| s.min((k / total as f64).log10()))
    }
}

fn capped_score(sv: &LmStartupView<'_>, score: f64, w: &str, ceil: Option<f64>) -> f64 {
    capped_score_with_count(sv.lm.total(), score, sv.count(w), ceil)
}

/// Column 4 of the overlay rows built from title lists and dictionary headwords without any usage count (tools/build_overlay.py:
/// wiki titles and the dictionary supplement). Only their words take the unseen ceiling; hand-kept rows (manual, slang), the names layer
/// and the packs carry a deliberate bonus and keep today's rule.
pub const GENERATED_OVERLAY_TAGS: [&str; 3] = ["wikt", "zhwiki", "萌典補詞"];

/// Best first, the one order both the decoder's entries and `readings` sort by (stable, NaN as equal).
fn desc(a: f64, b: f64) -> std::cmp::Ordering {
    b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal)
}

/// The score the less-typed spelling of a variant-order row may not pass: the best score of `more` in `list`, minus `VARIANT_GAP`.
fn variant_limit<W: std::borrow::Borrow<str>>(list: impl Iterator<Item = (W, f64)>, more: &str) -> f64 {
    list.filter(|(w, _)| w.borrow() == more).map(|(_, s)| s).fold(f64::NEG_INFINITY, f64::max) - crate::VARIANT_GAP
}

fn bit(bits: &[u64], p: usize) -> bool {
    bits[p / 64] >> (p % 64) & 1 == 1
}

fn col(text: &str, k: usize) -> impl Iterator<Item = &str> {
    text.lines().filter_map(move |l| l.split('\t').nth(k))
}

/// Column 4 of an overlay or names row that adds a reading to a word the lexicon already holds (`data/lexicon/reading-refill.tsv`,
/// docs/spec/lexicon-and-packs.md §1.4, §2.15): the row does not make its word an overlay word, so the word's other readings keep their
/// scores and the row itself is not capped either.
/// A `REFILL_TAG` row adds a reading to a character or word the lexicon already holds (a primary or secondary character reading, or a
/// multi-character twin): the decoder and the homophone window list it, the zhuyin prediction list does not (`PredExcl`).
pub const REFILL_TAG: &str = "refill";

/// Column 4 of a refill row for a character the lexicon did not hold: capped like a `REFILL_TAG` row, predicted like any other row.
pub const REFILL_PRED_TAG: &str = "refill-pred";

/// Whether column 4 is one of the two refill tags (neither makes its word an overlay word).
pub(crate) fn is_refill(tag: Option<&str>) -> bool {
    matches!(tag, Some(REFILL_TAG | REFILL_PRED_TAG))
}

/// The overlay words of an overlay text: column 2 of every row except the refill rows (`feed_line_view` skips them the same way).
fn capping_words(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| !is_refill(l.split('\t').nth(3))).filter_map(|l| l.split('\t').nth(1))
}

/// The `(wix, reading)` of a `REFILL_TAG` row's word and its `-`-joined reading in `lex` (a core view): `None` when the lexicon has not got
/// that entry (then nothing is predicted from it anyway).
fn pred_excl_pair(lex: &crate::LexStartupView<'_>, rd: &str, w: &str) -> Option<(u32, u32)> {
    let ids: Option<Vec<u32>> = rd.split('-').map(|s| lex.lex().syl_id(s)).collect();
    Some((lex.find_wix(w)?, lex.find(&ids?)? as u32))
}

/// The readings the zhuyin prediction list leaves out (docs/spec/prediction.md §2.6): the `(wix, reading)` of every `REFILL_TAG` row of the
/// always-on overlay and the names layer, `reading` the lexicon's reading index. Kept in memory beside the capped core, out of
/// `predidx-core.sjpi` and `cap_bits_sha256`; the index keeps every entry, `predict::tiered` skips these before it dedupes by word.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct PredExcl {
    /// One bit per word index that has at least one pair: the scan tests it before it looks the reading up.
    wix_bits: Vec<u64>,
    pairs: Vec<(u32, u32)>,
}

impl PredExcl {
    pub(crate) fn new(mut pairs: Vec<(u32, u32)>) -> PredExcl {
        pairs.sort_unstable();
        pairs.dedup();
        let mut wix_bits = vec![0u64; pairs.last().map_or(0, |p| p.0 as usize / 64 + 1)];
        for &(w, _) in &pairs {
            wix_bits[w as usize / 64] |= 1 << (w % 64);
        }
        PredExcl { wix_bits, pairs }
    }

    fn from_text(lex: &crate::LexStartupView<'_>, text: &str) -> PredExcl {
        PredExcl::new(
            text.lines()
                .filter_map(|l| {
                    let c: Vec<&str> = l.splitn(5, '\t').collect();
                    (c.len() >= 4 && c[3] == REFILL_TAG).then(|| pred_excl_pair(lex, c[0], c[1])).flatten()
                })
                .collect(),
        )
    }

    /// SHA-256 of the pairs, ascending, each number little-endian.
    pub(crate) fn sha256(&self) -> [u8; 32] {
        crate::eval::sha256(&self.pairs.iter().flat_map(|p| [p.0.to_le_bytes(), p.1.to_le_bytes()]).flatten().collect::<Vec<u8>>())
    }

    /// Whether word `wix` has a left-out reading (one bit test).
    #[inline]
    pub(crate) fn has_word(&self, wix: u32) -> bool {
        self.wix_bits.get(wix as usize / 64).is_some_and(|&b| b >> (wix % 64) & 1 == 1)
    }

    /// The words with a left-out reading, ascending.
    pub(crate) fn words(&self) -> impl Iterator<Item = u32> + '_ {
        self.pairs.chunk_by(|a, b| a.0 == b.0).map(|c| c[0].0)
    }

    #[inline]
    pub(crate) fn contains(&self, wix: u32, reading: u32) -> bool {
        self.has_word(wix) && self.pairs.binary_search(&(wix, reading)).is_ok()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }
}

/// The words of the rows tagged `PACK_OOV_TAG`.
fn forced_words(rows: &str) -> HashSet<&str> {
    rows.lines().filter(|l| l.split('\t').nth(3) == Some(PACK_OOV_TAG)).filter_map(|l| l.split('\t').nth(1)).collect()
}

/// The words of the rows whose column 4 is one of `GENERATED_OVERLAY_TAGS` (the unseen ceiling's words).
fn generated_words(overlay: &str) -> HashSet<&str> {
    overlay.lines().filter(|l| l.split('\t').nth(3).is_some_and(|t| GENERATED_OVERLAY_TAGS.contains(&t))).filter_map(|l| l.split('\t').nth(1)).collect()
}

/// What `cap_part` writes beside the capped entries of one part (the core's or the layer's): one bit per entry of the part. `overlay`: its word is an
/// overlay word. `pack` (empty unless a pack word can be exempt or forced): its score is not main's capped score (a forced pack word, or an exempt pack
/// word the model never saw), so `main_list` can redo main's capping. `ceil` (empty without the unseen ceiling): its word is in a generated overlay row.
#[derive(Default)]
struct PartBits {
    overlay: Vec<u64>,
    pack: Vec<u64>,
    ceil: Vec<u64>,
}

impl PartBits {
    fn new(entries: usize, pack: bool, ceil: bool) -> PartBits {
        let bits = entries.div_ceil(64);
        PartBits { overlay: vec![0; bits], pack: vec![0; if pack { bits } else { 0 }], ceil: vec![0; if ceil { bits } else { 0 }] }
    }
}

/// The cap, the re-sort and the variant-order step of the entries in `ranges` (entry position ranges of `base`, one per reading) on `ents` (their
/// file-score entries, laid out so that position `p` of the lexicon is `ents[p - shift]`). `class(i, word)` says of the entry at `ents[i]` which
/// `WordFlags` its word has: an overlay word, a word of the exempt packs (kept at the pack's score when the model never saw it), a forced word, a
/// generated one (the unseen ceiling). `owns(r)` says whether the variant-order rows of reading `r` are this part's. Sets `bits` and returns the
/// forced words found.
#[allow(clippy::too_many_arguments)]
fn cap_part(
    base: &crate::LexStartupView<'_>,
    ranges: impl Iterator<Item = std::ops::Range<usize>>,
    owns: impl Fn(usize) -> bool,
    ents: &mut [crate::Ent],
    shift: usize,
    class: impl Fn(usize, &str) -> WordFlags,
    unseen_ceil: Option<f64>,
    bits: &mut PartBits,
    lm: &Lm,
) -> Vec<(u32, u32)> {
    let sv = lm.startup_view();
    let total = lm.total();
    let mut packs = Vec::new();
    for range in ranges {
        let range = range.start - shift..range.end - shift;
        for i in range.clone() {
            let e = &mut ents[i];
            let w = base.str_at(e.off, e.len);
            let WordFlags { overlay: over, pack: in_pack, forced: in_forced, generated } = class(i, &w);
            let count = if over && !in_forced { Some(sv.count(&w)) } else { None };
            let unseen_pack = !in_forced && over && in_pack && count == Some(0);
            bits.overlay[i / 64] |= (over as u64) << (i % 64);
            if !bits.pack.is_empty() {
                bits.pack[i / 64] |= ((in_forced || unseen_pack) as u64) << (i % 64);
            }
            let ceil = unseen_ceil.filter(|_| generated);
            if ceil.is_some() && !bits.ceil.is_empty() {
                bits.ceil[i / 64] |= 1 << (i % 64);
            }
            if in_forced {
                packs.push((e.off, e.len));
            } else if over && !unseen_pack {
                e.score = capped_score_with_count(total, e.score, count.unwrap(), ceil);
            }
        }
        ents[range].sort_by(|a, b| desc(a.score, b.score));
    }
    // Variant order again, on the capped scores (docs/spec/decoder.md §2.3): the cap may have put a common spelling that is an
    // overlay word under the one people type less.
    for (r, v) in base.lex().variants().iter().filter(|(r, _)| owns(*r)) {
        let range = base.range(*r);
        let range = range.start - shift..range.end - shift;
        let word_of = |e: &crate::Ent| base.str_at(e.off, e.len);
        let limit = variant_limit(ents[range.clone()].iter().map(|e| (word_of(e), e.score)), &v.more);
        for e in &mut ents[range.clone()] {
            if word_of(e) == v.less {
                e.score = e.score.min(limit);
            }
        }
        ents[range].sort_by(|a, b| desc(a.score, b.score));
    }
    packs
}

fn sort_packs(base: &crate::LexStartupView<'_>, packs: &mut Vec<(u32, u32)>) {
    packs.sort_by(|a, b| base.str_at(a.0, a.1).cmp(&base.str_at(b.0, b.1)));
    packs.dedup_by(|a, b| base.str_at(a.0, a.1) == base.str_at(b.0, b.1));
}

impl CappedCore {
    /// The core's part of the prediction index, built from this capped core; an error as `IndexCore::new`.
    pub(crate) fn try_index_core(&self, base: Arc<Lexicon>, lm: &Lm) -> Result<crate::predict::IndexCore, crate::predidx::PredidxError> {
        let ce_tmp = self.ents.temp_map();
        crate::predict::IndexCore::new(base, |lv, sv, r| main_list_with_view(lv, self, ce_tmp.as_ref(), None, r, sv), lm)
    }

    /// `try_index_core` where the index is first asked for. No file is there (development, evaluation, tests): data past the format's limits
    /// stops the load, as the build of the file refuses it.
    pub(crate) fn index_core(&self, base: Arc<Lexicon>, lm: &Lm) -> crate::predict::IndexCore {
        self.try_index_core(base, lm).unwrap_or_else(|_| panic!("the lexicon or the model does not fit the prediction index"))
    }

    /// Puts a core part of the prediction index that was read from a mapped file where `predict_index` would build one (`predidx::load`, on
    /// the capped core it has just put together from the same file). False when there is one already (it is kept).
    pub(crate) fn set_index(&self, index: crate::predict::IndexCore) -> bool {
        self.index.set(Arc::new(index)).is_ok()
    }

    /// Where the core part of the prediction index came from: `mmap` (read on demand from a file-backed `predidx-core.sjpi`
    /// via `BlockFile` + `BlockCache`, `engine::load_capped_core`; `"mmap"` label preserved for CLI/eval/test compatibility) or `text`
    /// (built, or not built yet).
    pub fn index_source(&self) -> &'static str {
        self.index().map_or("text", |i| i.source())
    }

    /// The core part of the prediction index, when it is there already.
    pub(crate) fn index(&self) -> Option<&Arc<crate::predict::IndexCore>> {
        self.index.get()
    }

    /// The two tables `predidx-core.sjpi` holds of a capped core, for `predidx::encode`: the capped entries and the overlay bits. Only the
    /// engine's capped core is written (`with_word_masks`): no pack row and no unseen ceiling, so the other fields are empty.
    pub(crate) fn tables(&self) -> (&CappedEnts, &[u64]) {
        assert!(self.unseen_ceil.is_none() && self.pack_bits.is_empty() && self.ceil_bits.is_empty() && self.packs.is_empty(), "only a capped core without pack rows and without an unseen ceiling is written");
        (&self.ents, &self.overlay_bits)
    }

    /// Where the capped entries came from: `mmap` (the `capped_ents` section of a file-backed `predidx-core.sjpi`,
    /// `engine::load_capped_core`; `"mmap"` label preserved for CLI/eval/test compatibility) or `text` (capped at load time).
    pub fn source(&self) -> &'static str {
        if matches!(self.ents, CappedEnts::Mapped { .. }) { "mmap" } else { "text" }
    }

    #[cfg(test)]
    pub(crate) fn is_block_cached(&self) -> bool {
        matches!(&self.ents, CappedEnts::Mapped { image, .. } if image.is_block_cached())
    }

    /// `predidx-core.sjpi`'s backing, as `Lm::file_backings` gives it (`None`: built, no file).
    #[cfg(test)]
    pub(crate) fn image_whole_mapped(&self) -> Option<bool> {
        match &self.ents {
            CappedEnts::Mapped { image, .. } => image.whole_mapped(),
            CappedEnts::Built(_) => None,
        }
    }

    /// Resolves `demote` over borrowed little-endian `capped_ents` bytes (over `TempMapped` before unmapping into `BlockFile`).
    pub(crate) fn resolve_demote_le(base: &crate::LexStartupView<'_>, ents: &[[u8; CAPPED_ENT_BYTES]], demote: Option<&Demote>) -> (Vec<(usize, f64)>, Vec<bool>) {
        assert!(!base.lex().has_layer() && ents.len() == base.core_ents(), "the capped core is the lexicon's core view's");
        match demote {
            Some(d) => d.resolve(base, |p| { let e = capped_ent_from_le(&ents[p]); base.str_at(e.off, e.len) }, 0..ents.len(), false),
            None => (Vec::new(), Vec::new()),
        }
    }

    /// The capped core over the two tables of a `predidx-core.sjpi` that `predidx::load` / `predidx::open` has checked against `base`
    /// (the lexicon's core view) and bound to `lm`, with `deltas`/`found` already resolved before unmapping `TempMapped`.
    pub(crate) fn from_mapped_resolved(base: &Lexicon, ents: CappedEnts, overlay_bits: Vec<u64>, deltas: Vec<(usize, f64)>, found: Vec<bool>, lm: &Lm) -> CappedCore {
        assert!(!base.has_layer() && ents.len() == base.core_ents(), "the capped core is the lexicon's core view's");
        CappedCore { index: OnceLock::new(), legal: OnceLock::new(), ents, deltas, found, overlay_bits, pack_bits: Vec::new(), packs: Vec::new(), unseen_ceil: None, ceil_bits: Vec::new(), curated_bits: Vec::new(), curated_extra: HashSet::new(), pred_excl: Arc::default(), image_hash: None, built_for: lm.identity() }
    }

    pub(crate) fn set_curated(&mut self, cap: &CapMask) {
        self.curated_bits = cap.curated_bits.clone();
        self.curated_extra = cap.curated_extra.clone();
        self.pred_excl = Arc::new(PredExcl::new(cap.pred_excl.clone()));
    }

    pub(crate) fn image_hash(&self) -> Option<[u8; 32]> {
        self.image_hash
    }
    pub(crate) fn set_image_hash(&mut self, hash: [u8; 32]) {
        self.image_hash = Some(hash);
    }

    /// The readings the zhuyin prediction list leaves out.
    pub(crate) fn pred_excl(&self) -> &Arc<PredExcl> {
        &self.pred_excl
    }

    /// SHA-256 over the three capping bit vectors (`overlay_bits`, `pack_bits`, `ceil_bits`, in this order): for each, one tag byte (1, 2, 3),
    /// its length in words as a little-endian u64, then its words little-endian. The header of `predidx-core.sjpi` records it of the capped
    /// core the file holds (docs/spec/prediction-index-binary.md §2; `predidx::encode_tables` writes it from the same bytes): the bits say
    /// which entries the cap treated as overlay words.
    #[cfg(test)]
    pub(crate) fn cap_bits_sha256(&self) -> [u8; 32] {
        crate::eval::sha256(&cap_bits_bytes(&self.overlay_bits, &self.pack_bits, &self.ceil_bits))
    }
    /// The core of `base` (which has no layer) capped: every word of `overlay`'s second column at its corpus frequency, the rows of `pack_text`
    /// (only when the core itself was parsed with pack rows) by their tag, as `CappedLexicon::with_packs_ceil` says. A row of the demotion table that
    /// names no entry is `found[i] == false`.
    pub fn build(base: &Lexicon, overlay: &str, pack_text: &str, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>) -> CappedCore {
        Self::build_with_curated(base, overlay, pack_text, lm, demote, unseen_ceil, None)
    }

    pub(crate) fn build_with_curated(
        base: &Lexicon, overlay: &str, pack_text: &str, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>, curated: Option<&CapMask>,
    ) -> CappedCore {
        let generated: HashSet<&str> = if unseen_ceil.is_some() { generated_words(overlay) } else { HashSet::new() };
        let words: HashSet<&str> = capping_words(overlay).collect();
        let pack: HashSet<&str> = col(pack_text, 1).collect();
        let forced = forced_words(pack_text);
        let flags = |w: &str| WordFlags { overlay: words.contains(w), pack: pack.contains(w), forced: forced.contains(w), generated: generated.contains(w) };
        let mut core = Self::capped(base, lm, demote, unseen_ceil, !pack.is_empty(), flags, curated);
        // From the text itself, the files the caller handed over (a `curated` mask streamed from the data folder may name other files).
        core.pred_excl = Arc::new(PredExcl::from_text(&base.startup_view(), overlay));
        core
    }

    /// `build` for the engine (`Engine::install_lm`), with the overlay words as bits of the core's own word index instead of text, so neither the 21 MB
    /// overlay text nor the sets built from it exist: `cap` holds the words of overlay-add.tsv and names-add.tsv (`CapMask`). The core has no pack
    /// word: the packs' rows are the layer's (`CappedLexicon::layered`). The result equals `build` on the text of those files and no pack rows,
    /// field by field (the unseen ceiling is the evaluation CLI's alone, so it is off here).
    pub(crate) fn with_word_masks(base: &Lexicon, cap: &CapMask, lm: &Lm, demote: Option<&Demote>) -> CappedCore {
        let lv = base.startup_view();
        let flags = |w: &str| {
            let overlay = match lv.find_wix(w) {
                Some(i) => cap.bits[i as usize >> 6] >> (i & 63) & 1 == 1,
                // A word with no index is a colloquial-row word that only the files name.
                None => cap.extra.contains(w),
            };
            WordFlags { overlay, pack: false, forced: false, generated: false }
        };
        Self::capped_view(&lv, lm, demote, None, false, flags, Some(cap))
    }

    /// The one capping both constructors share: `flags` says, per word, whether it is an overlay word, a pack word of an enabled `PACK_OOV` pack,
    /// forced, or a generated one (the unseen ceiling); `has_pack` is whether there is any pack word (`pack` bits are kept only then).
    fn capped(base: &Lexicon, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>, has_pack: bool, flags: impl Fn(&str) -> WordFlags, curated: Option<&CapMask>) -> CappedCore {
        let lv = base.startup_view();
        Self::capped_view(&lv, lm, demote, unseen_ceil, has_pack, flags, curated)
    }

    fn capped_view(lv: &crate::LexStartupView<'_>, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>, has_pack: bool, flags: impl Fn(&str) -> WordFlags, curated: Option<&CapMask>) -> CappedCore {
        assert!(!lv.lex().has_layer(), "the capped core is built on the lexicon's core view");
        let mut ents: Vec<crate::Ent> = (0..lv.core_ents()).map(|p| lv.core_ent(p)).collect();
        let mut bits = PartBits::new(ents.len(), has_pack, unseen_ceil.is_some());
        // The colloquial rows' words are capped like any other (their ranges follow the readings').
        let ranges = (0..lv.n_readings()).map(|r| lv.range(r)).chain(lv.colloq_ranges());
        let mut packs = cap_part(lv, ranges, |_| true, &mut ents, 0, |_, w| flags(w), unseen_ceil, &mut bits, lm);
        sort_packs(lv, &mut packs);
        let (deltas, found) = match demote {
            Some(d) => d.resolve(lv, |p| lv.str_at(ents[p].off, ents[p].len), 0..ents.len(), false),
            None => (Vec::new(), Vec::new()),
        };
        CappedCore {
            index: OnceLock::new(),
            legal: OnceLock::new(),
            ents: CappedEnts::Built(ents),
            deltas,
            found,
            overlay_bits: bits.overlay,
            pack_bits: bits.pack,
            packs,
            unseen_ceil,
            ceil_bits: bits.ceil,
            curated_bits: curated.map_or_else(Vec::new, |c| c.curated_bits.clone()),
            curated_extra: curated.map_or_else(HashSet::new, |c| c.curated_extra.clone()),
            pred_excl: Arc::new(curated.map_or_else(PredExcl::default, |c| PredExcl::new(c.pred_excl.clone()))),
            image_hash: None,
            built_for: lm.identity(),
        }
    }

    /// Whether every row of the demotion table named an entry of the core.
    fn all_found(&self) -> bool {
        self.found.iter().all(|&f| f)
    }

    /// The bytes of each field (`core_size` prints them), each with `map` when it is read from a mapped file and `heap` otherwise; the
    /// entry count; and how many entry scores are not finite.
    #[cfg(test)]
    pub(crate) fn field_bytes(&self) -> (Vec<(&'static str, usize, &'static str)>, usize, usize) {
        let legal = self.legal.get().map_or(Vec::new(), |l| l.set_bytes().to_vec());
        let ents = match &self.ents {
            CappedEnts::Built(v) => (v.capacity() * std::mem::size_of::<crate::Ent>(), "heap"),
            CappedEnts::Mapped { n, .. } => (n * CAPPED_ENT_BYTES, "map"),
        };
        let mut rows = vec![
            ("ents", ents.0, ents.1),
            ("deltas", self.deltas.capacity() * std::mem::size_of::<(usize, f64)>(), "heap"),
            ("found", self.found.capacity(), "heap"),
            ("overlay_bits", self.overlay_bits.capacity() * 8, "heap"),
            ("pack_bits", self.pack_bits.capacity() * 8, "heap"),
            ("ceil_bits", self.ceil_bits.capacity() * 8, "heap"),
            ("packs", self.packs.capacity() * 8, "heap"),
        ];
        rows.extend(legal.into_iter().map(|(name, b)| (name, b, "heap")));
        (rows, self.ents.len(), (0..self.ents.len()).filter(|&p| !self.ents.get(p).score.is_finite()).count())
    }

    /// Whether `o` is this capped core field by field (scores bit for bit; the prediction index and the legal tails, built on first use,
    /// aside): the first field that differs.
    #[cfg(test)]
    pub(crate) fn same_as(&self, o: &CappedCore) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(name.to_string()) }
        }
        let bits = |c: &CappedCore| c.deltas.iter().map(|&(p, d)| (p, d.to_bits())).collect::<Vec<_>>();
        eq("ents.len", self.ents.len(), o.ents.len())?;
        for p in 0..self.ents.len() {
            let (a, b) = (self.ents.get(p), o.ents.get(p));
            eq("ents", (a.off, a.len, a.score.to_bits()), (b.off, b.len, b.score.to_bits())).map_err(|e| format!("{e}[{p}]"))?;
        }
        eq("overlay_bits", &self.overlay_bits, &o.overlay_bits)?;
        eq("cap_bits_sha256", self.cap_bits_sha256(), o.cap_bits_sha256())?;
        eq("deltas", bits(self), bits(o))?;
        eq("found", &self.found, &o.found)?;
        eq("built_for", self.built_for, o.built_for)?;
        eq("packs", &self.packs, &o.packs)?;
        eq("pack_bits", &self.pack_bits, &o.pack_bits)?;
        eq("ceil_bits", &self.ceil_bits, &o.ceil_bits)?;
        eq("unseen_ceil", self.unseen_ceil.map(f64::to_bits), o.unseen_ceil.map(f64::to_bits))
    }
}

impl CappedLexicon {
    /// Gives the decoder the reading term (docs/spec/decoder.md §5): `rd` is built by `engine::load_reading_decode` from this lexicon's
    /// merged `Lexicon` and the data directory, the one function the engine, the evaluation CLI and the replay all call. It is active from here
    /// (`set_reading_active` switches it).
    /// `rd` is shared, not copied: an engine built from another's loaded parts reuses the same table (`Engine::new_shared`).
    pub fn with_reading(mut self, rd: impl Into<Arc<crate::reading::ReadingDecode>>) -> CappedLexicon {
        self.reading = Some(rd.into());
        self
    }

    /// Works out the reading term and the model id of every entry of the one-syllable readings, for `with_reading`'s table and `lm`, the model this
    /// lexicon was capped with; nothing without a reading table. The files are read through load-time mappings (docs/spec/decoder.md §3.5).
    pub(crate) fn with_one_syllable(mut self, lm: &Lm) -> CappedLexicon {
        debug_assert!(self.built_for == lm.identity(), "the lexicon was capped with another model");
        self.one_syllable = self.reading.as_ref().and_then(|rd| {
            let (lv, mv, capped) = (self.base.startup_view(), lm.startup_view(), self.cent_maps());
            let word_at = |p: usize| {
                let e = self.cent_with_map(p, Some(&capped));
                lv.str_at(e.off, e.len)
            };
            crate::one_syllable::OneSyllable::build(&lv, &mv, rd, word_at, |w| self.is_pack(w))
        });
        self
    }

    /// `rd.term` of the entry at `p`, which is `word` under the one-syllable reading `syl`.
    fn term_at(&self, rd: &crate::reading::ReadingDecode, p: usize, syl: &str, word: &str) -> f64 {
        let Some(term) = self.one_syllable.as_ref().and_then(|o| o.term(p)) else { return rd.term(&self.base, syl, word) };
        #[cfg(test)]
        crate::one_syllable::check_use(term.to_bits() == rd.term(&self.base, syl, word).to_bits(), "reading term");
        term
    }

    /// `model_id` of `word`, the entry at `p` when it is one of the lexicon's.
    fn model_id_at(&self, lm: &Lm, p: Option<usize>, word: &str) -> Option<u32> {
        let Some(id) = p.and_then(|p| self.one_syllable.as_ref()?.id(p)) else { return self.model_id(lm, word) };
        #[cfg(test)]
        crate::one_syllable::check_use(id == self.model_id(lm, word), "model id");
        id
    }

    pub(crate) fn one_syllable(&self) -> Option<&crate::one_syllable::OneSyllable> {
        self.one_syllable.as_ref()
    }

    /// Tests: every term and id is worked out at its use again.
    #[cfg(test)]
    pub(crate) fn forget_one_syllable(&mut self) {
        self.one_syllable = None;
    }

    /// The reading table this lexicon decodes with, for an engine that shares it.
    pub fn reading_table(&self) -> Option<&Arc<crate::reading::ReadingDecode>> {
        self.reading.as_ref()
    }

    /// The summary-line tag of the table the decoder adds (`ReadingDecode::tag`), `None` without one or while it is switched off.
    pub fn reading_tag(&self) -> Option<String> {
        self.reading.as_ref().filter(|_| self.reading_active.load(std::sync::atomic::Ordering::Relaxed)).map(|rd| rd.tag())
    }

    /// Whether the decoder adds the reading term from the next decode on (default on once `with_reading` gave one; nothing to switch without it).
    pub fn set_reading_active(&self, on: bool) {
        self.reading_active.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Gives the decoder the word-boost table (docs/spec/decoder.md §4.8): every entry of this lexicon whose (lexicon reading, word) is a row
    /// of `wb` gains the boost value on each decoder path that uses it. `wb` comes from `engine::load_word_boost`, the one function the engine
    /// and the evaluation CLI call. Active from here at `WORD_BOOST` (`set_word_boost` switches it and changes the value). A row whose
    /// (reading, word) this lexicon lacks marks nothing.
    pub fn with_word_boost(mut self, wb: &WordBoost) -> CappedLexicon {
        let lv = self.base.startup_view();
        let ce_tmp = self.cent_maps();
        let word_at = |p: usize| {
            let e = self.cent_with_map(p, Some(&ce_tmp));
            lv.str_at(e.off, e.len)
        };
        let mut pos: Vec<usize> = Vec::new();
        let mut words: Vec<String> = Vec::with_capacity(wb.rows.len());
        for (syls, word) in &wb.rows {
            if let Some(r) = lv.find(&self.base.ids(syls)) {
                pos.extend(lv.range(r).filter(|&p| word_at(p) == word));
            }
            words.push(word.clone());
        }
        drop(lv);
        pos.sort_unstable();
        pos.dedup();
        words.sort_unstable();
        words.dedup();
        self.boost = Some((pos, wb.marks.clone(), words));
        self
    }

    /// Evaluation switch and value (the CLIs' `--no-word-boost` and `--word-boost V`; the engine passes `true` and `WORD_BOOST`): whether the
    /// decoder adds the boost from the next decode on, and how much one use of a row adds. Nothing to switch without `with_word_boost`.
    pub fn set_word_boost(&self, on: bool, value: f64) {
        self.boost_on.store(on, std::sync::atomic::Ordering::Relaxed);
        self.boost_value.store(value.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// The summary-line tag of the table the decoder uses: `+wb:<first 8 hex of word-boost.tsv's SHA-256>` and `+pb:<pack>:<first 8 hex of the
    /// pack table's SHA-256>` for each pack table, in that order; `:b<V>` ends the first of them when the value is not `WORD_BOOST`.
    /// `None` without a table or while it is switched off.
    pub fn word_boost_tag(&self) -> Option<String> {
        let (_, marks, _) = self.boost.as_ref().filter(|_| self.boost_on.load(std::sync::atomic::Ordering::Relaxed))?;
        let v = f64::from_bits(self.boost_value.load(std::sync::atomic::Ordering::Relaxed));
        Some(marks.iter().enumerate().map(|(i, m)| if i == 0 && v != WORD_BOOST { format!("+{m}:b{v}") } else { format!("+{m}") }).collect())
    }

    /// The boosted entry positions and the value for one decode: `None` without a table, with it switched off, or at value 0 (the
    /// arithmetic is then exactly that of a lexicon without the table).
    fn boost_now(&self) -> Option<(&[usize], f64)> {
        let (pos, _, _) = self.boost.as_ref().filter(|_| self.boost_on.load(std::sync::atomic::Ordering::Relaxed))?;
        let v = f64::from_bits(self.boost_value.load(std::sync::atomic::Ordering::Relaxed));
        (v != 0.0 && !pos.is_empty()).then_some((pos.as_slice(), v))
    }

    /// Whether `word` belongs to the curated anti-split set (`GAMMA_SPLIT`, docs/spec/semantic-rerank.md):
    /// `names-add.tsv` (unless omitted via `--no-names`), `overlay-add.tsv` `slang` rows,
    /// enabled pack words (`ROW_PACK`), or active `word-boost` words.
    pub fn is_curated(&self, word: &str) -> bool {
        match self.base.core_find_wix(word) {
            Some(wix) => {
                let i = wix as usize;
                if self.core.curated_bits.get(i / 64).is_some_and(|&w| (w >> (i % 64)) & 1 != 0) {
                    return true;
                }
            }
            None => {
                if self.core.curated_extra.contains(word) {
                    return true;
                }
            }
        }
        if self.base.is_pack_word(word) {
            return true;
        }
        if self.boost_on.load(std::sync::atomic::Ordering::Relaxed)
            && f64::from_bits(self.boost_value.load(std::sync::atomic::Ordering::Relaxed)) != 0.0
        {
            if let Some((_, _, ws)) = &self.boost {
                if ws.binary_search_by(|w| w.as_str().cmp(word)).is_ok() {
                    return true;
                }
            }
        }
        false
    }

    /// The readings the zhuyin prediction list leaves out (the capped core's).
    pub(crate) fn pred_excl(&self) -> &Arc<PredExcl> {
        self.core.pred_excl()
    }

    /// Whether `word` is a forced pack word (a pack row tagged `PACK_OOV_TAG`, docs/spec/decoder.md §2.5).
    pub fn is_pack(&self, word: &str) -> bool {
        self.pack_words.binary_search_by(|w| (**w).cmp(word)).is_ok()
    }

    /// The model id the decoder scores `word` with: `None` (unknown) for a forced pack word, whose score then comes from the
    /// pack alone; `Lm::word_id` for every other word, unforced pack words included. The decoder (`decode*`, the start word) and `total_score` resolve their word ids
    /// here; prediction, `history()`, the digits layer and 常談 still use the string, unchanged by design (docs/spec/decoder.md §2.5).
    pub fn model_id(&self, lm: &Lm, word: &str) -> Option<u32> {
        if self.is_pack(word) { None } else { lm.word_id(word) }
    }

    /// The prediction index (V3), built from this lexicon and `lm` the first time (hundreds of ms, tens of MB, for the core's part, which
    /// every capped lexicon on the same `CappedCore` shares; the layer's part is small). Later calls must pass the same model (checked in debug
    /// builds by `Lm::identity`); the index holds its word ids.
    pub fn predict_index(&self, lm: &Lm) -> &crate::predict::Index {
        let (idx, built_for) = self.index.get_or_init(|| {
            let core = self.core.index.get_or_init(|| Arc::new(self.index_core(lm))).clone();
            (crate::predict::Index::over(core, self, lm), lm.identity())
        });
        debug_assert!(*built_for == lm.identity() && self.core.built_for == lm.identity(), "the prediction index was built for another model");
        idx
    }

    /// The seen totals of the sentence start (`predict::StartTotals`), built from `predict_index` the first time: the engine asks for them when it
    /// loads a model or switches packs (`digit_env`), so no key builds them. They live as long as this lexicon (`Engine::trim_memory` keeps them).
    /// Later calls must pass the same model, as for `predict_index`.
    pub(crate) fn start_totals(&self, lm: &Lm) -> &crate::predict::StartTotals {
        self.predict_index(lm).start_totals(lm)
    }

    /// Whether `start_totals` has built its table (tests).
    #[cfg(test)]
    pub(crate) fn has_start_totals(&self) -> bool {
        self.index.get().is_some_and(|(idx, _)| idx.has_start_totals())
    }

    /// Whether what a load built over `o` is what it built over this lexicon (the index, the sentence start's totals, the legal tails, the capped
    /// entries, the boosted positions; scores and sums bit for bit): the first that differs. Both were loaded with `lm`.
    #[cfg(test)]
    pub(crate) fn same_as(&self, o: &CappedLexicon, lm: &Lm) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(name.to_string()) }
        }
        self.core.same_as(&o.core)?;
        self.same_layer(o, lm)?;
        eq("boost", &self.boost, &o.boost)?;
        self.predict_index(lm).same_parts(o.predict_index(lm))?;
        eq("start totals", true, self.start_totals(lm).same_as(o.start_totals(lm)))
    }

    /// Whether everything made of the packs' layer is the same in `o`, which has the same capped core: the lexicon's layer, its capped entries, its part of
    /// the prediction index (scores and sums bit for bit). The first table that differs.
    pub(crate) fn same_layer(&self, o: &CappedLexicon, lm: &Lm) -> Result<(), String> {
        fn eq<T: PartialEq>(name: &str, a: T, b: T) -> Result<(), String> {
            if a == b { Ok(()) } else { Err(name.to_string()) }
        }
        if self.base.has_layer() || o.base.has_layer() {
            crate::packimg::same_lexicon_layer(&self.base, &o.base)?;
        }
        let ents = |c: &CappedLexicon| (0..c.layer.ents.len()).map(|q| c.layer.ents.get(q)).map(|e| (e.off, e.len, e.score.to_bits())).collect::<Vec<_>>();
        eq("capped layer ents", ents(self), ents(o))?;
        let deltas = |c: &CappedLexicon| c.layer.deltas.iter().map(|&(p, d)| (p, d.to_bits())).collect::<Vec<_>>();
        eq("capped layer deltas", deltas(self), deltas(o))?;
        eq("capped layer overlay_bits", &self.layer.overlay_bits, &o.layer.overlay_bits)?;
        eq("capped layer pack_bits", &self.layer.pack_bits, &o.layer.pack_bits)?;
        eq("capped layer ceil_bits", &self.layer.ceil_bits, &o.layer.ceil_bits)?;
        eq("packs", &self.packs, &o.packs)?;
        eq("pack_words", &self.pack_words, &o.pack_words)?;
        self.predict_index(lm).same_layer(o.predict_index(lm))
    }

    /// The sections of `packs-default.sjpk` that hold the capped layer (`packimg::encode`).
    pub(crate) fn write_pack_image(&self, out: &mut crate::packimg::Out) {
        use crate::packimg as f;
        let l = &self.layer;
        out.ents(f::CAPPED_ENTS, (0..l.ents.len()).map(|q| l.ents.get(q)));
        out.u64s(f::CAPPED_OVERLAY_BITS, l.overlay_bits.iter().copied());
        out.u64s(f::CAPPED_PACK_BITS, l.pack_bits.iter().copied());
        out.u32s(f::FORCED, self.packs.iter().flat_map(|p| [p.0, p.1]));
    }

    /// `layered` with the capped layer and its part of the prediction index read from the image `base`'s layer is in (`packimg::load_model`, which has
    /// checked the container and the binding): every structural rule of docs/spec/pack-layer-binary.md §4 on them, then the same lexicon `layered` gives.
    pub(crate) fn from_pack_image(base: Arc<Lexicon>, core: Arc<CappedCore>, lm: &Lm, demote: &Demote, pack: &Arc<crate::packimg::PackImage>, s: &crate::packimg::Sections<'_>) -> Result<CappedLexicon, crate::packimg::PackImgError> {
        use crate::packimg::{self as f, PackImgError as E};
        assert!(core.built_for == lm.identity(), "the capped core belongs to this model");
        if core.unseen_ceil.is_some() {
            return Err(E::UnseenCeil);
        }
        let index = core.index().ok_or(E::PredidxNotMapped)?.clone();
        let lv = base.startup_view();
        let n = lv.layer_len();
        if s.len(f::CAPPED_ENTS) != n {
            return Err(E::CappedEnts);
        }
        // Per reading the lexicon's own strings, each as often, best first: the cap only re-sorts within a reading.
        let capped = s.bytes(f::CAPPED_ENTS).as_chunks::<CAPPED_ENT_BYTES>().0;
        let (mut got, mut want) = (Vec::<(u32, u32)>::new(), Vec::<(u32, u32)>::new());
        for r in base.layer_readings() {
            let range = lv.range(r);
            let mut best = f64::INFINITY;
            (got.clear(), want.clear());
            for q in range.start - lv.core_ents()..range.end - lv.core_ents() {
                let (e, file) = (capped_ent_from_le(&capped[q]), lv.layer_ent(q));
                // Not `>`: a score that is no number is refused too.
                if !e.score.is_finite() || !(e.score <= best) {
                    return Err(E::CappedEnts);
                }
                best = e.score;
                got.push((e.off, e.len));
                want.push((file.off, file.len));
            }
            if got != want {
                (got.sort_unstable(), want.sort_unstable());
                if got != want {
                    return Err(E::CappedEnts);
                }
            }
        }
        let bits = |i: usize| s.bits(i, n, n.div_ceil(64), E::CappedBits);
        let (overlay_bits, pack_bits) = (bits(f::CAPPED_OVERLAY_BITS)?, bits(f::CAPPED_PACK_BITS)?);
        // The forced words: one entry's string each, ascending, none left out.
        let mut forced: HashMap<(u32, u32), String> = HashMap::new();
        for q in 0..n {
            let e = lv.layer_ent(q);
            let forced_row = if lv.layer_src(q) == u32::MAX { lv.layer_cap_class(q, "").1 } else { lv.layer_cap_class(q, &lv.str_at(e.off, e.len)).1 } & crate::ROW_FORCED != 0;
            if forced_row {
                forced.entry((e.off, e.len)).or_insert_with(|| lv.str_at(e.off, e.len).into_string());
            }
        }
        let packs: Vec<(u32, u32)> = s.bytes(f::FORCED).as_chunks::<8>().0.iter().map(|x| (crate::le32(x, 0), crate::le32(x, 4))).collect();
        let named: Vec<&String> = packs.iter().map(|p| forced.get(p).ok_or(E::Forced)).collect::<Result<_, _>>()?;
        if named.windows(2).any(|w| w[0] >= w[1]) || named.len() != forced.values().collect::<HashSet<_>>().len() {
            return Err(E::Forced);
        }
        let shift = lv.core_ents();
        let (deltas, found) = demote.resolve(&lv, |p| { let e = capped_ent_from_le(&capped[p - shift]); lv.str_at(e.off, e.len) }, shift..shift + n, true);
        if core.found.len() != found.len() || !core.found.iter().zip(&found).all(|(a, b)| *a || *b) {
            return Err(E::Demote);
        }
        drop(lv);
        let index = crate::predict::Index::from_pack_image(index, base.clone(), core.pred_excl().clone(), lm, pack, s)?;
        let (off, n) = pack.tab(f::CAPPED_ENTS);
        let layer = CappedLayer { ents: CappedEnts::Mapped { image: pack.image.clone(), off, n }, deltas, overlay_bits, pack_bits, ceil_bits: Vec::new() };
        let capped = Self::over(base, core, layer, packs, lm);
        let fresh = capped.index.set((index, lm.identity())).is_ok();
        debug_assert!(fresh, "a capped lexicon just made has no index yet");
        Ok(capped)
    }

    /// Whether the capped layer is read from `packs-default.sjpk` rather than built here.
    pub(crate) fn layer_is_mapped(&self) -> bool {
        matches!(self.layer.ents, CappedEnts::Mapped { .. })
    }

    /// The core's part of the prediction index, built from the capped core.
    pub(crate) fn index_core(&self, lm: &Lm) -> crate::predict::IndexCore {
        self.core.index_core(Arc::new(self.base.core_view()), lm)
    }

    /// The constructor without packs (`with_packs` is the one with them). `overlay` is the text of overlay-add.tsv; every word in its second
    /// column (whether the entry came from the base or the overlay) is capped at its corpus frequency.
    pub fn new(base: Arc<Lexicon>, overlay: &str, lm: &Lm, demote: Option<&Demote>) -> Option<CappedLexicon> {
        Self::with_packs(base, overlay, "", lm, demote)
    }

    /// `new` with the rows of the enabled optional packs (`pack_text`, the same rows `overlay` also holds, `--extra-overlay` rows
    /// not among them; docs/spec/decoder.md §2.5): the words of rows tagged `PACK_OOV_TAG` keep the pack's score (no cap,
    /// no unseen penalty) and score as unknown to the model (`model_id`); the other pack words are capped as in main, except that a word
    /// the model never saw keeps the pack's score instead of losing `UNSEEN_OVERLAY_PENALTY`. An empty `pack_text` is `new`.
    /// A lexicon with a layer gets its core capped here and the layer by `layered` (an engine that has a capped core already calls that).
    pub fn with_packs(base: Arc<Lexicon>, overlay: &str, pack_text: &str, lm: &Lm, demote: Option<&Demote>) -> Option<CappedLexicon> {
        Self::with_packs_ceil(base, overlay, pack_text, lm, demote, None)
    }

    /// `with_packs` with the unseen ceiling (evaluation only, `shanjie-eval --unseen-ceiling K`; the engine passes `None`): a word of a
    /// generated overlay row (`GENERATED_OVERLAY_TAGS`) that the model never saw is scored `min(score − UNSEEN_OVERLAY_PENALTY, log10(K / N))`,
    /// so with K < 1 it sits below every word the corpus saw once. The flat score of those rows minus the penalty is otherwise the score of
    /// a word seen about 4 (2 characters) to 15 (4 characters) times. `None` is `with_packs`, bit for bit. On a lexicon with a layer the ceiling
    /// is applied to the core's part and to the layer's part alike.
    pub fn with_packs_ceil(base: Arc<Lexicon>, overlay: &str, pack_text: &str, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>) -> Option<CappedLexicon> {
        Self::with_packs_ceil_curated(base, overlay, pack_text, lm, demote, unseen_ceil, None)
    }

    /// `with_packs_ceil` with an optional pre-streamed `CapMask` supplying `curated_bits` / `curated_extra` for `is_curated`.
    pub fn with_packs_ceil_curated(
        base: Arc<Lexicon>, overlay: &str, pack_text: &str, lm: &Lm, demote: Option<&Demote>, unseen_ceil: Option<f64>, curated: Option<&CapMask>,
    ) -> Option<CappedLexicon> {
        if base.has_layer() {
            let core = Arc::new(CappedCore::build_with_curated(&base.core_view(), overlay, "", lm, demote, unseen_ceil, curated));
            return Self::layered_from_text(base, core, overlay, pack_text, lm, demote);
        }
        let core = CappedCore::build_with_curated(&base, overlay, pack_text, lm, demote, unseen_ceil, curated);
        if !core.all_found() {
            return None;
        }
        let packs = core.packs.clone();
        Some(Self::over(base, Arc::new(core), CappedLayer::default(), packs, lm))
    }

    /// The capped lexicon of `base` over a capped core that is already built (`core`: of the same lexicon core and the same model, capped with
    /// the always-on overlay): only the layer's readings are capped here, from what the layer itself knows of its rows (`Lexicon::with_layer_exempt`:
    /// every row's word is an overlay word; which words are the exempt packs' and which are forced). What the engine calls: it keeps no pack text.
    /// `None` when a row of the demotion table names no entry.
    pub fn layered(base: Arc<Lexicon>, core: Arc<CappedCore>, lm: &Lm, demote: Option<&Demote>) -> Option<CappedLexicon> {
        let lv = base.startup_view();
        let class = |i: usize, w: &str| {
            let ((row_word, f), src) = (lv.layer_cap_class(i, w), lv.layer_src(i));
            WordFlags { overlay: row_word || (src != u32::MAX && bit(&core.overlay_bits, src as usize)), pack: f & crate::ROW_EXEMPT != 0, forced: f & crate::ROW_FORCED != 0, generated: false }
        };
        let (layer, packs) = Self::cap_layer(&base, &core, class, base.has_layer(), lm, demote)?;
        drop(lv);
        Some(Self::over(base, core, layer, packs, lm))
    }

    /// `layered` from texts, for `with_packs_ceil` (the evaluation CLI and the tests, which hand the texts over): `layer_text` holds the layer's rows
    /// (more rows do no harm: their second column is the set of overlay words the core's bits do not cover), `pack_rows` the rows of the packs
    /// treated by their tag.
    fn layered_from_text(base: Arc<Lexicon>, core: Arc<CappedCore>, layer_text: &str, pack_rows: &str, lm: &Lm, demote: Option<&Demote>) -> Option<CappedLexicon> {
        let lv = base.startup_view();
        let words: HashSet<&str> = capping_words(layer_text).collect();
        let pack: HashSet<&str> = col(pack_rows, 1).collect();
        let forced = forced_words(pack_rows);
        let generated: HashSet<&str> = if core.unseen_ceil.is_some() { generated_words(layer_text) } else { HashSet::new() };
        let class = |i: usize, w: &str| {
            let src = lv.layer_src(i);
            let copy = src != u32::MAX;
            WordFlags {
                overlay: (copy && bit(&core.overlay_bits, src as usize)) || words.contains(w),
                pack: pack.contains(w),
                forced: forced.contains(w),
                generated: (copy && !core.ceil_bits.is_empty() && bit(&core.ceil_bits, src as usize)) || generated.contains(w),
            }
        };
        let (layer, packs) = Self::cap_layer(&base, &core, class, !pack.is_empty(), lm, demote)?;
        drop(lv);
        Some(Self::over(base, core, layer, packs, lm))
    }

    fn over(base: Arc<Lexicon>, core: Arc<CappedCore>, layer: CappedLayer, packs: Vec<(u32, u32)>, lm: &Lm) -> CappedLexicon {
        // Through the load's view: a sweep of the load leaves the block cache alone.
        let pack_words = {
            let view = base.startup_view();
            packs.iter().map(|&(off, len)| Box::from(view.str_at(off, len).as_str())).collect()
        };
        CappedLexicon { index: OnceLock::new(), built_for: lm.identity(), base, core, layer, packs, pack_words, reading: None, one_syllable: None, reading_active: std::sync::atomic::AtomicBool::new(true), boost: None, boost_on: std::sync::atomic::AtomicBool::new(true), boost_value: std::sync::atomic::AtomicU64::new(WORD_BOOST.to_bits()) }
    }

    /// The layer's readings capped (`class` as `cap_part` takes it; `has_pack`: whether any word can be exempt or forced), its demotions
    /// resolved, and the forced words. `None` when a row of the demotion table names no entry of the core or the layer.
    fn cap_layer(base: &Lexicon, core: &CappedCore, class: impl Fn(usize, &str) -> WordFlags, has_pack: bool, lm: &Lm, demote: Option<&Demote>) -> Option<(CappedLayer, Vec<(u32, u32)>)> {
        assert!(core.built_for == lm.identity() && core.pack_bits.is_empty(), "the capped core belongs to this model and holds no pack row");
        let lv = base.startup_view();
        let n = lv.core_ents();
        let mut ents: Vec<crate::Ent> = (0..lv.layer_len()).map(|i| lv.layer_ent(i)).collect();
        let mut bits = PartBits::new(ents.len(), has_pack, core.unseen_ceil.is_some());
        let readings: Vec<usize> = base.layer_readings().collect();
        let mut packs = cap_part(&lv, readings.iter().map(|&r| lv.range(r)), |r| base.in_layer(r), &mut ents, n, class, core.unseen_ceil, &mut bits, lm);
        sort_packs(&lv, &mut packs);
        let deltas = match demote {
            Some(d) => {
                let (deltas, found) = d.resolve(&lv, |p| lv.str_at(ents[p - n].off, ents[p - n].len), n..n + ents.len(), true);
                if core.found.len() != found.len() || !core.found.iter().zip(&found).all(|(a, b)| *a || *b) {
                    return None;
                }
                deltas
            }
            None => Vec::new(),
        };
        Some((CappedLayer { ents: CappedEnts::Built(ents), deltas, overlay_bits: bits.overlay, pack_bits: bits.pack, ceil_bits: bits.ceil }, packs))
    }

    /// The legal tails of the digits layer (docs/spec/english-mixed.md §7.1) over this lexicon's readings: the core's part is built once per capped
    /// core and shared, the layer's readings are added over it.
    /// Which words a reading has decides, not their scores or their order, so nothing is capped here and the model is not asked.
    pub fn legal(&self) -> crate::digits::Legal {
        let build = |lv: &crate::LexStartupView<'_>, readings: &mut dyn Iterator<Item = usize>, under| {
            let has_han = |r: usize| lv.range(r).any(|p| lv.entry(p).0.chars().any(crate::learn::is_han));
            crate::digits::Legal::of(lv.lex().syl_names(), readings.map(|r| (r, lv.key_of(r))), has_han, under)
        };
        let core = self.core.legal.get_or_init(|| {
            let cv = self.base.core_view();
            let lv = cv.startup_view();
            Arc::new(build(&lv, &mut (0..lv.n_readings()), None))
        });
        build(&self.base.startup_view(), &mut self.base.layer_readings(), Some(core.clone()))
    }

    /// The capped core, for an engine that shares it (`layered`).
    pub fn core(&self) -> &Arc<CappedCore> {
        &self.core
    }

    /// The capped entry at a position of the lexicon's numbering (a value: the core's may be read from a mapped file).
    #[inline]
    fn cent(&self, p: usize) -> crate::Ent {
        self.cent_with_map(p, None)
    }

    /// Transient mappings of the capped entries of the core and of the layer, for `cent_with_map` in a sweep at load.
    fn cent_maps(&self) -> [Option<crate::mmap::TempMapped>; 2] {
        [self.core.ents.temp_map(), self.layer.ents.temp_map()]
    }

    /// `cent`, read from `cent_maps` when supplied.
    #[inline]
    fn cent_with_map(&self, p: usize, maps: Option<&[Option<crate::mmap::TempMapped>; 2]>) -> crate::Ent {
        let n = self.core.ents.len();
        let (ents, p, part) = if p < n { (&self.core.ents, p, 0) } else { (&self.layer.ents, p - n, 1) };
        ents.get_with_map(p, maps.and_then(|m| m[part].as_ref()))
    }

    /// Top capped entry score of reading `r` (0.0 if empty).
    pub(crate) fn reading_best(&self, r: usize) -> f64 {
        let range = self.base.range(r);
        if range.is_empty() { 0.0 } else { self.cent(range.start).score }
    }

    /// Capped `(word, score)` at entry position `p`.
    #[inline]
    pub(crate) fn cent_entry(&self, p: usize) -> (crate::WordBuf<'_>, f64) {
        let e = self.cent(p);
        (self.word_of(&e), e.score)
    }

    /// Capped `(word, score, is_base_pool, is_pack_entry)` at entry position `p` in `CappedLexicon`'s re-sorted order.
    #[inline]
    pub(crate) fn cent_entry_info(&self, p: usize) -> (crate::WordBuf<'_>, f64, bool, bool) {
        let e = self.cent(p);
        let is_base = self.base.is_base_pool_off(e.off);
        let is_pack = self.base.is_pack_pool_entry(e.off, e.len);
        (self.word_of(&e), e.score, is_base, is_pack)
    }

    /// `range`'s demotion deltas `(position, delta)` for read-only inspection.
    pub(crate) fn inspect_deltas_in(&self, range: &std::ops::Range<usize>) -> &[(usize, f64)] {
        self.deltas_in(range)
    }

    /// Current word-boost table and value for read-only inspection.
    pub(crate) fn inspect_boost_now(&self) -> Option<(&[usize], f64)> {
        self.boost_now()
    }

    /// Reading term for a one-syllable lexicon entry `p` for read-only inspection.
    pub(crate) fn inspect_term_at(&self, p: usize, syl: &str, word: &str) -> f64 {
        let Some(rd) = self.reading.as_ref().filter(|_| self.reading_active.load(std::sync::atomic::Ordering::Relaxed)) else {
            return 0.0;
        };
        self.term_at(rd, p, syl, word)
    }

    /// Single-word decode term + EOS closing term matching `decode_segment_impl(..., End::Eos)`
    /// (`start_word` context, `lam` weight, learned-boost exception).
    pub(crate) fn inspect_word_term(
        &self,
        lm: &Lm,
        cfg: Scoring,
        start_word: &str,
        p: Option<usize>,
        word: &str,
        lp: f64,
        prob_boosted: bool,
    ) -> f64 {
        let start_id = self.model_id(lm, start_word);
        let wid = self.model_id_at(lm, p, word);
        let pb = pow10(lp);
        let ctx = lm.ctx_of(start_id);
        let mut memo = TriMemo::default();
        let prob = if prob_boosted {
            lm.prob_learned(ctx, wid, pb)
        } else {
            let start_prev = if start_word == "<s>" { start_id } else { None };
            let tri = lm.tri_of(cfg, start_prev, start_id, &mut memo);
            lm.prob_tri(cfg, tri, ctx, wid, pb)
        };
        let w_term = decode_word_term(cfg.lam, prob, lp);
        let end_ctx = lm.ctx_of(wid);
        let end_tri = if start_word != "<s>" {
            None
        } else {
            lm.tri_of(cfg, start_id, wid, &mut memo)
        };
        let eos_term = decode_eos_term(cfg.lam, lm.prob_tri(cfg, end_tri, end_ctx, Some(1), lm.p_eos));
        w_term + eos_term
    }

    /// Demotion deltas of the entries at positions `range` (usually none): `(position, delta)`.
    fn deltas_in(&self, range: &std::ops::Range<usize>) -> &[(usize, f64)] {
        let deltas = if range.start < self.core.ents.len() { &self.core.deltas } else { &self.layer.deltas };
        let lo = deltas.partition_point(|&(p, _)| p < range.start);
        let hi = deltas.partition_point(|&(p, _)| p < range.end);
        &deltas[lo..hi]
    }

    /// Highest capped score of `word` under the reading `key` together with that entry's demotion delta
    /// (0.0 when the table has none; callers apply the on/off flag).
    pub fn best_lp_delta(&self, key: &[String], word: &str) -> Option<(f64, f64)> {
        self.best_lp_delta_with(key, word, false)
    }

    /// `best_lp_delta` with the colloquial rows of `key` too when `colloq` (the switch on; docs/spec/decoder.md §8.7).
    pub fn best_lp_delta_with(&self, key: &[String], word: &str, colloq: bool) -> Option<(f64, f64)> {
        let main = self.base.find(&self.base.ids(key)).map(|r| self.base.range(r));
        let mut best: Option<(f64, f64)> = None;
        for range in main.into_iter().chain(self.base.colloq_range(key).filter(|_| colloq)) {
            let dl = self.deltas_in(&range);
            for p in range {
                let e = self.cent(p);
                if self.word_of(&e) == word && best.is_none_or(|(b, _)| e.score > b) {
                    best = Some((e.score, dl.iter().find(|&&(q, _)| q == p).map_or(0.0, |x| x.1)));
                }
            }
        }
        best
    }

    pub fn base(&self) -> &Arc<Lexicon> {
        &self.base
    }

    fn word_of(&self, e: &crate::Ent) -> crate::WordBuf<'_> {
        self.base.str_at(e.off, e.len)
    }

    /// Capped (word, score) list of one reading, best first; empty when the reading is unknown.
    pub fn entries(&self, key: &[String]) -> Vec<(crate::WordBuf<'_>, f64)> {
        match self.base.find(&self.base.ids(key)) {
            Some(r) => self.base.range(r).map(|p| self.cent(p)).map(|e| (self.word_of(&e), e.score)).collect(),
            None => Vec::new(),
        }
    }

    /// Every reading with its capped (word, score) list, best first (build-time use, allocates). Pack words are capped here like any
    /// overlay word; the prediction index reads the same lists through `main_list`. Tests compare the digits layer's `legal` with it. A reading that holds a
    /// pack word is rebuilt here the way `new` without the exemption orders it (base order, pack words capped with `lm`, the model the
    /// lexicon was built with, then a stable sort), so the engine keeps no second copy of those lists. The core's readings come first (in
    /// their order), then the readings only the layer has.
    pub fn readings<'s, 'm>(&'s self, lm: &'m Lm) -> impl Iterator<Item = (Vec<&'s str>, Vec<(crate::WordBuf<'s>, f64)>)> + use<'s, 'm> {
        debug_assert!(self.built_for == lm.identity(), "readings() needs the model the lexicon was capped with");
        let lv = self.base.startup_view();
        let ce_tmp = self.cent_maps();
        let sv = lm.startup_view();
        (0..self.base.n_readings()).map(move |r| self.reading_strs_view(&lv, ce_tmp[0].as_ref(), r, &sv))
    }

    fn reading_strs_view(&self, lv: &crate::LexStartupView<'_>, ce_tmp: Option<&crate::mmap::TempMapped>, r: usize, sv: &LmStartupView<'_>) -> (Vec<&str>, Vec<(crate::WordBuf<'_>, f64)>) {
        let key = lv.key_of(r).iter().map(|i| self.base.syl_names()[i as usize].as_str()).collect();
        (key, main_list_with_view(lv, &self.core, ce_tmp, Some(&self.layer), r, sv).into_iter().map(|e| (crate::WordBuf::from_str_owned(&lv.str_at(e.off, e.len)), e.score)).collect())
    }

    /// Reading `r`'s entries as main caps them (`readings`), using the caller's views of the lexicon and the model.
    pub(crate) fn main_list_with_view(&self, lv: &crate::LexStartupView<'_>, r: usize, sv: &LmStartupView<'_>) -> Vec<crate::Ent> {
        main_list_with_view(lv, &self.core, None, Some(&self.layer), r, sv)
    }

    /// Highest capped score of `word` under the reading `key` (duplicate entries: the maximum).
    pub fn best_lp(&self, key: &[String], word: &str) -> Option<f64> {
        self.best_lp_with(key, word, false)
    }

    /// `best_lp` with the colloquial rows of `key` too when `colloq` (the switch on).
    pub fn best_lp_with(&self, key: &[String], word: &str, colloq: bool) -> Option<f64> {
        self.best_lp_delta_with(key, word, colloq).map(|x| x.0)
    }
}

/// Reading `r` of `base` with main's cap (every overlay word capped, a pack word like any other), best first, the variant-order rows applied.
/// `layer` is the capped layer of `base` (`None`: `base` has none).
fn main_list_with_view(base: &crate::LexStartupView<'_>, core: &CappedCore, ce_tmp: Option<&crate::mmap::TempMapped>, layer: Option<&CappedLayer>, r: usize, sv: &LmStartupView<'_>) -> Vec<crate::Ent> {
    let (range, n) = (base.range(r), core.ents.len());
    // The part the reading's entries are in: its capped entries, its file-score entries, its bit vectors, and where its positions start.
    let in_layer = matches!(layer, Some(_) if range.start >= n);
    let (overlay_bits, pack_bits, ceil_bits, shift) = match layer {
        Some(l) if in_layer => (&l.overlay_bits, &l.pack_bits, &l.ceil_bits, n),
        _ => (&core.overlay_bits, &core.pack_bits, &core.ceil_bits, 0),
    };
    // The file-score entry at a position of the part: the layer's own list, or the core's image, one entry at a time.
    let file = |p: usize| if in_layer { base.layer_ent(p) } else { base.core_ent(p) };
    let range = range.start - shift..range.end - shift;
    // The bits are set per position; the capped entries permute positions only within a reading, so `range` covers the same bits.
    let mut list: Vec<crate::Ent> = if !pack_bits.is_empty() && range.clone().any(|p| bit(pack_bits, p)) {
        let mut l: Vec<crate::Ent> = range
            .map(|p| {
                let b = file(p);
                crate::Ent { score: if bit(overlay_bits, p) { capped_score(sv, b.score, &base.str_at(b.off, b.len), core.unseen_ceil.filter(|_| bit(ceil_bits, p))) } else { b.score }, ..b }
            })
            .collect();
        l.sort_by(|a, b| desc(a.score, b.score));
        l
    } else {
        match layer {
            Some(l) if in_layer => l.ents.to_vec_with_map(range, None),
            _ => core.ents.to_vec_with_map(range, ce_tmp),
        }
    };
    let word_of = |e: &crate::Ent| base.str_at(e.off, e.len);
    for (_, v) in base.lex().variants().iter().filter(|(vr, _)| *vr == r) {
        let limit = variant_limit(list.iter().map(|e| (word_of(e), e.score)), &v.more);
        list.iter_mut().filter(|e| word_of(e) == v.less).for_each(|e| e.score = e.score.min(limit));
        list.sort_by(|a, b| desc(a.score, b.score));
    }
    list
}

/// How a decoded segment ends: the sentence end, or the transition into a fixed word on its right.
#[derive(Clone, Copy)]
pub enum End<'a> {
    Eos,
    /// `delta` is the fixed word's demotion (0.0 for none).
    Next { word: &'a str, lp: f64, delta: f64 },
}

/// A word of a decoded path: the text, the lp it was scored with, its demotion delta, the count of syllables it covers (`.3`), the
/// fuzzy-sound marker (`.4`, docs/spec/decoder.md §6.5): the word was read through the fuzzy-sound alternative of a span
/// with no unknown syllable. The decoder sets the marker from the word's `Source`, never from the delta or the scores, and a learning
/// boost does not take it off. And the SINIT marker (`.5`, docs/spec/learning.md §7.2): a sentence-start single character
/// (rule 10) the decoder matched under `Sinit::Lift`: `Some((lp0, gain))`, the lp the word has without the lift and how much the lift added to the
/// path's score (the word's term lifted minus unlifted, 0 when its lp was not below its reading's best). Its recorded lp (`.1`) is lifted to its
/// reading's best, above its own best lp without being a learned boost. The engine turns a path with the marker into the path the `Sinit::Off`
/// decode would have (lp0, score minus the gain) before it enters the pool (`Engine::sinit_unlift`).
/// And the mixed-word marker (`.6`, docs/spec/decoder.md §4.7): the word is the Han part of a mixed word, put out through the edge of `MixedEdges`. Its
/// recorded lp is the whole score of the edge (the best ordinary path over its syllables plus the bonus) and its delta 0: it has no word term of its own.
pub type DecodedWord<'a> = (crate::WordBuf<'a>, f64, f64, usize, bool, Option<(f64, f64)>, bool);

/// docs/spec/decoder.md §4.7: what the edge of a mixed word adds to the score of the best ordinary path over the same syllables (log10, the unit of the lexicon
/// scores). Chosen on the grid {0.5, 1, 2, 3, 4, 6} by the two scans of docs/spec/english-mixed.md §14; always above 0, so the edge never ties with that path.
pub const MIXED_BONUS: f64 = 2.0;

/// docs/spec/decoder.md §4.7: the mixed words that may start the segment: each (the syllables its Han part covers from the segment's start, the Han part), and
/// the bonus (`MIXED_BONUS`; another value only from the engine's evaluation hook). The caller decides that the segment stands right behind the English part.
pub type MixedEdges<'e, 'a> = (&'e [(usize, &'a str)], f64);

/// Mixed-word edges for toneless Flypy decoding: `(syllable_count, han_part, toned_reading)` and bonus (`MIXED_BONUS`).
pub type TonelessMixedEdges<'e, 'a> = (&'e [(usize, &'a str, &'a [String])], f64);

/// A path: total score and its words.
pub type Scored<'a> = (f64, Vec<DecodedWord<'a>>);

/// A path with a fuzzy word is a fuzzy path.
pub fn fuzzy_path(ws: &[DecodedWord]) -> bool {
    ws.iter().any(|w| w.4)
}

/// The fuzzy-sound rule of the semantic correction (docs/spec/decoder.md §6.5), the one function the engine's rerank job
/// and the evaluation CLI both use. From the decoder's n-best (one path per surface): `None` when the n-gram first path is a fuzzy path
/// (a rescue: no rerank, the segment shows the n-gram first) or `topk` is 0 (nothing to rerank), otherwise the indices into the n-best of
/// the first `topk` paths that are not fuzzy paths, in n-best order (all of them if fewer; the n-gram first is the first). Without a
/// fuzzy-sound bit no word is a fuzzy word, so this is the first `topk` indices, as before.
pub fn rerank_pool(best: &[Scored<'_>], topk: usize) -> Option<Vec<usize>> {
    rerank_pool_among(best, topk, |_| true)
}

/// `rerank_pool` of the paths that `may` allows, by their index; the first path must be one of them.
pub fn rerank_pool_among(best: &[Scored<'_>], topk: usize, may: impl Fn(usize) -> bool) -> Option<Vec<usize>> {
    if fuzzy_path(&best.first()?.1) {
        return None;
    }
    let pool: Vec<usize> = best.iter().enumerate().filter(|(i, (_, ws))| !fuzzy_path(ws) && may(*i)).map(|(i, _)| i).take(topk).collect();
    (!pool.is_empty()).then_some(pool)
}

#[derive(Clone)]
enum PatternReadingRef {
    Lex(usize),
    Owned(Vec<String>),
}

struct Hyp<'a> {
    score: f64,
    surface: String,
    words: Vec<DecodedWord<'a>>,
    /// Cached lexicon positions parallel to `words` when Zhuyin prefix DP caching is active (`None` if any word is a non-lexicon fresh new word).
    word_pos: Vec<Option<usize>>,
    /// Pattern mode only: toned reading reference of each word in `words` (empty in non-pattern decode).
    word_readings: Vec<PatternReadingRef>,
    /// The two history words (docs/spec/decoder.md §3.4): `prev` the one before `last`, `None` when unknown.
    prev: Option<u32>,
    last: Option<u32>,
    ctx: Ctx,
    /// The stored trigram context (`prev`, `last`), looked up once per hypothesis; always `None` when the table is not in use.
    tri: Option<TriCtx>,
    /// True when any word along this path received a learned boost (`was_boosted`).
    boosted: bool,
}

/// Learned boost (docs/spec/learning.md §5.3, §6.1, §6.2): which records may boost is decided by `Learner::lookup` (single
/// characters only at the exact full two-character key, or at sentence start under `^>` plus the next syllable's reading, rule 10). A learned word scores
/// `best of its reading + eps * w / (w + 1)`, eps being `LEARN_EPS` (10.0) at the exact and last-character
/// levels and `LEARN_EPS_GLOBAL` (0, `Learn::eps_global`) at the global level, for weight `w`
/// (so a heavier record outranks a lighter one: a re-pick halves the displaced word), never
/// less than its own score. The boost enters the score only through `(1 - lambda) * lp` and the
/// backoff term, so the bigram's liking for the common word survives a small value. Recalibrated for
/// `S1_UF` (`LAMBDA = 0.75`, `WORD_PEN = -0.1`, `KN_BETA = 1.0`, `EOS_SCALE = 1.75`, unified `trigram.sjt3` with `0.5` floor) on the mirror run
/// of `eval/learn/cases.tsv` (`core/tests/engine_learn.rs`, 2026-12-27; reachable keys excluding moot
/// teach-already rows): 6.0 learned 4 of 9, 8.0 learned 6 of 9, 10.0 learned 8 of 9 (smallest even
/// value >= 80%, 0 pollution regressions; the unlearned remainder is the 3-syllable word 檢察官).
/// Not for a rule 10 record (a single character at sentence start, docs/spec/learning.md §7): with a semantic correction job the decode that
/// builds the pool ignores it (`Sinit::Off`) and a second one only finds the learned path (`Sinit::Lift`; the preference is the job's `EPS_SINIT_FINE` / `EPS_SINIT_MID` / `EPS_SINIT_COARSE` term);
/// without a job it has no effect at all (rule 10).
pub const LEARN_EPS: f64 = 10.0;
/// Boost size for the global level only (docs/spec/learning.md §5.4): enough to break a near tie, not to override a confident
/// language model. 0 switches the level off (docs/spec/learning.md §6.2, §13.1): with the word-class
/// term (S2k) every value tried from 0.1 to 0.5 turned at least one correct common sentence wrong, because
/// the class model leaves some of them near ties (`global_eps_table`). Global records are still written.
pub const LEARN_EPS_GLOBAL: f64 = 0.0;
/// docs/spec/learning.md §7.4, the fine key's learning term in the semantic correction's fused score (the key is `^>` plus the next
/// three syllables, or two and `$`): `EPS_SINIT_FINE * (b_i - b_0)` with `b_i = w / (w + 1)` of the sentence-start single character candidate `i` starts with; both signs
/// (a learned anchor is also held against a better-scoring unlearned candidate). 4: the size of the fine key (offline projections over the first candidates only, no colloquial term; a single size 4 had learned the teach-once rows, error report rows 31 and 163 and 代你保管), kept
/// for the key that tells 代你保管 from 帶你保護自己. Shared by the three strengths (learning is
/// not the strength of the semantic correction). Without a rerank job a rule 10 record has no effect.
pub const EPS_SINIT_FINE: f64 = 4.0;
/// The mid key's learning term (`^>` plus the next two syllables), used only when the stretch has no fine-key record: `EPS_SINIT_MID * max(b_i - b_0, 0)`, and only for a
/// candidate the rerank model scores above the anchor (`ll_i > ll_0`), else 0. 4: the size of the fine key, gated by the model because two
/// syllables do not tell 代你保管 from 帶你保護自己.
pub const EPS_SINIT_MID: f64 = 4.0;
/// The coarse key's learning term (`^>` plus the next syllable), used only when the stretch has no mid- or fine-key record: `EPS_SINIT_COARSE * max(b_i - b_0, 0)`,
/// and only for a candidate the rerank model scores above the anchor (`ll_i > ll_0`), else 0. 2: the same projections; the coarse key alone does not
/// tell 再加一 from 在家睡覺 (a confirmation run), so it only lifts where the model already leans the same way, and half the mid size.
pub const EPS_SINIT_COARSE: f64 = 2.0;

/// The longest layer of sentence-start records a stretch hits (docs/spec/learning.md §7.4): the stretch uses that layer only, the three never add up.
/// `Coarse` is also the default (no `b`, no term).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SinitLayer {
    #[default]
    Coarse,
    Mid,
    Fine,
}

/// What the decoder does with a sentence-start single character it finds a record for (rule 10, docs/spec/learning.md §7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sinit {
    /// A job runs and this decode only finds the best path that starts with the learned character (docs/spec/learning.md §7.3): the character's lp is lifted to
    /// the best lp of its reading (never lower than its own) and it is scored by the ordinary path (`prob_tri`), the word carrying the SINIT marker
    /// (`DecodedWord`). The score of a path is still its `Sinit::Off` score plus the marker's gain; the engine unlifts it before use.
    Lift,
    /// Rule 10 records are ignored: the entry is scored as if it had none. Every decode that builds a result is this one (with a job: the pool, the n-gram
    /// scores, the anchor and the display before the rerank, docs/spec/learning.md §7.2; without a job the record has no effect, docs/spec/learning.md §7.6).
    Off,
}

/// What decoding needs to apply learning: the learner, the text just before the segment (only its
/// last two characters matter) and today's day number. The decoded path borrows new words (new-word B) from the
/// learner, so the learner lives as long as the lexicon borrow of the result.
#[derive(Clone, Copy)]
pub struct Learn<'a> {
    pub learner: &'a Learner,
    pub before: &'a str,
    /// The first syllable right of the segment (`None`: the segment ends the composition). A word that
    /// ends the segment is followed by it; under the sentence-start key the reading of the next syllable
    /// is part of the key (sentence-start key).
    pub after: Option<&'a str>,
    pub today: i64,
    /// ε of the global level: `LEARN_EPS_GLOBAL` in production; the integration tests sweep it through
    /// `Engine::set_eps_global` (a feature or cfg(test) cannot reach integration tests, and it is one
    /// float read per hypothesis key).
    pub eps_global: f64,
    /// What a rule 10 record does (SINIT): `Sinit::Off` for every decode that builds a result (with a rerank job or without: the record has no effect
    /// without a job), `Sinit::Lift` for the second decode that finds the learned path.
    pub sinit: Sinit,
    /// The words the user added by hand, `None` without one. The Zhuyin and the Double Pinyin decoder read them.
    pub user: Option<User<'a>>,
}

/// lm.decode generalized to a segment: `start` is the word before the segment (`<s>` for a sentence),
/// `end` the closing term. Best first; `Err(NoPath)` when nothing covers the segment. `scoring` is a `Scoring` (from
/// `Lm::scoring`) or a bare lambda.
pub fn decode_segment<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
) -> Result<Vec<Scored<'a>>, Error> {
    decode_segment_learned(lex, syls, lm, scoring, start, end, beam, None, true)
}

/// `decode_segment` with learning (docs/spec/learning.md §6.2). With `learn` `None`, or a learner without a record for a
/// span's reading, the arithmetic is exactly that of the unlearned decoder. New words (docs/spec/learning.md §8.4) are
/// enumerated on their reading whatever the context, after the lexicon's entries, scored `newword_score` of their
/// decayed weight (no S4 boost, no demotion; the model sees them like a pack word it never saw), unless the
/// lexicon already has that word under that reading. `demote` switches the
/// lexicon's demotion table on (a delta is subtracted from the word's term, after learning; lp, the
/// backoff and the entries tried are unchanged) or off (bit-identical to a lexicon without the table).
///
/// Trigram level (a profile whose table is loaded, docs/spec/decoder.md §3.4): the state is the last two words, so paths
/// are recombined on (surface, previous word, last word). `start` is the history (u, v) of the first word: `<s>` is (`<s>`, `<s>`),
/// any other word is (unknown, that word), so the first word is scored by the bigram alone. The closing term uses the table too:
/// `Eos` and `End::Next` are scored from (second last word, last word); a segment of one word has the start word as the second last,
/// except that a one-word segment with an unknown start (`start` is not `<s>`) closes with the bigram (slice A2 (b'): u is unknown there too).
/// A learned-boosted entry skips both the Kneser-Ney substitution and the table (the learned-boost exception of docs/spec/decoder.md §3.3: the table's
/// back-off weight would shrink the boost the same way).
#[allow(clippy::too_many_arguments)]
pub fn decode_segment_learned<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
) -> Result<Vec<Scored<'a>>, Error> {
    decode_segment_fuzzy(lex, syls, lm, scoring, start, end, beam, learn, demote, 0, crate::fuzzy::DELTA_SOUND, None, None, None)
}

/// The last `RECUR_CHARS` Unicode scalar values of the left context are what the recurrence set is built from (docs/spec/decoder.md §4.6: the long-context set and the chat sets were measured with 64).
pub const RECUR_CHARS: usize = 64;
/// The weight (log10, the n-gram score's scale) of one recurring adjacent pair on a path. The long-context set's two halves chose 2 and 3, and the
/// typo reports are 0/0 at 2 (docs/spec/decoder.md §4.6).
pub const RECUR_BETA: f64 = 2.0;
/// The extra weight (log10, the n-gram score's scale) of one recurring pair on the n-gram score of a semantic correction pool candidate
/// (docs/spec/semantic-rerank.md §3.1.1); with the decoder's `RECUR_BETA` a pair weighs 4 there. The exploration slice recur-rerank (research
/// repository) measured 2 on both long-context development sets.
pub const POOL_RECUR_GAMMA: f64 = 2.0;
/// The pool weight applies only when the left context holds at least this many Unicode scalar values after the `RECUR_CHARS` cut
/// (docs/spec/semantic-rerank.md §3.1.1): at 32 the typo reports were row for row unchanged in the same exploration slice.
pub const POOL_RECUR_MIN_CHARS: usize = 32;

/// The adjacent character pairs of the left context's last `RECUR_CHARS` characters (both characters Han), and how many scalar values that cut
/// held. Private fields, no `Debug`/`Display`, no read access to either: what is observable is the number of pairs (`len`) and the pool weight of one
/// string (`pool_bonus`). `Default` is the empty set of a context of 0 characters.
#[derive(Default)]
pub struct RecurGrams {
    pairs: HashSet<(char, char)>,
    /// The scalar values of the context after the `RECUR_CHARS` cut (0 to `RECUR_CHARS`); `pool_bonus` compares it with `POOL_RECUR_MIN_CHARS`.
    chars: usize,
}

impl RecurGrams {
    /// The pairs of `text`'s last `RECUR_CHARS` characters of which both characters are Han (`learn::is_han`, the test `context_key` uses).
    pub fn from_text(text: &str) -> RecurGrams {
        let cs: Vec<char> = text.chars().rev().take(RECUR_CHARS).collect::<Vec<_>>().into_iter().rev().collect();
        let han = crate::learn::is_han;
        RecurGrams { pairs: cs.windows(2).filter(|w| han(w[0]) && han(w[1])).map(|w| (w[0], w[1])).collect(), chars: cs.len() }
    }
    /// docs/spec/semantic-rerank.md §3.1.1: what a pool candidate whose shown text is `surface` gains on its n-gram score,
    /// `POOL_RECUR_GAMMA` times the positions of `surface` whose adjacent pair is in the set, when the context held at least `POOL_RECUR_MIN_CHARS`
    /// scalar values after the cut; else 0 (an empty set gives 0 too).
    pub fn pool_bonus(&self, surface: &str) -> f64 {
        if self.chars < POOL_RECUR_MIN_CHARS {
            return 0.0;
        }
        POOL_RECUR_GAMMA * self.hits(surface) as f64
    }
    pub fn len(&self) -> usize {
        self.pairs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
    /// Adjacent pairs of `s` in the set.
    fn hits(&self, s: &str) -> usize {
        let mut it = s.chars();
        let Some(mut p) = it.next() else { return 0 };
        it.filter(|&c| {
            let hit = self.pairs.contains(&(p, c));
            p = c;
            hit
        })
        .count()
    }
}

/// docs/spec/semantic-rerank.md §3.1.1: the order of a semantic correction pool after the context recurrence weight. `ng` are the pool's n-gram
/// scores and `bonus` each candidate's `RecurGrams::pool_bonus`, both in the decoder's order; `masked` is `tinylm::manual_mask` of that same order
/// (made with the decoder's first candidate as the base; a missing entry is false). `None` (keep the pool as it is) when there are fewer than two
/// candidates, every bonus is 0, the two lists differ in length, any `ng + bonus` is not finite, or the new first candidate is masked (the weight
/// never puts a candidate that takes out a manual or protected word first). Else the indices into the decoder's order, best first (`ng + bonus`
/// descending, ties in the decoder's order: `f64::total_cmp`, then the index, a total order), and the scores `ng + bonus` in that order. The
/// engine's rerank job and the evaluation CLI both call this one function.
pub fn pool_order(ng: &[f64], bonus: &[f64], masked: &[bool]) -> Option<(Vec<usize>, Vec<f64>)> {
    if ng.len() < 2 || ng.len() != bonus.len() || bonus.iter().all(|&b| b == 0.0) {
        return None;
    }
    let s: Vec<f64> = ng.iter().zip(bonus).map(|(a, b)| a + b).collect();
    if !s.iter().all(|x| x.is_finite()) {
        return None;
    }
    let mut order: Vec<usize> = (0..s.len()).collect();
    order.sort_by(|&a, &b| s[b].total_cmp(&s[a]).then(a.cmp(&b)));
    if masked.get(order[0]) == Some(&true) {
        return None;
    }
    let scores = order.iter().map(|&i| s[i]).collect();
    Some((order, scores))
}

/// Pattern decoding (docs/spec/pinyin.md §2): at most this many lexicon readings a span of pattern units is looked up under.
pub const PATTERN_READINGS: usize = 16;

/// Pattern decoding (docs/spec/pinyin.md §2): at most this many words are tried per span, across all of its matching readings.
pub const PATTERN_WORDS: usize = 48;

/// Pattern decoding (docs/spec/pinyin.md §2): of a span's `PATTERN_WORDS`, at most this many come from readings with a larger `Unit::AnyOf`
/// penalty than the span's least penalized reading (typo alternatives, longer syllables for an unfinished one); keeps the beam's work
/// near that of exact input.
pub const PATTERN_WORDS_PENALIZED: usize = 4;

/// Pattern decoding (docs/spec/pinyin.md §2): log10 penalty per `Unit::Abbr` in a word's span.
pub const DELTA_ABBR: f64 = 0.0;

/// One reading a span's words are looked up under (fuzzy input, docs/spec/decoder.md §6.2).
struct Source {
    /// The entry positions of the reading in the lexicon (`None`: the typed reading is no lexicon reading).
    range: Option<std::ops::Range<usize>>,
    /// The colloquial rows of the typed reading (docs/spec/decoder.md §8.7): entries like the typed reading's, read only with the switch on; no new words.
    colloq: bool,
    /// Taken off the score of every word of this source (`fuzzy::DELTA_*`; 0 for the exact reading).
    pen: f64,
    /// The reading's syllables when it is a tolerant one (what learning is looked up under); `None` for the typed one.
    names: Option<Vec<String>>,
    /// The fuzzy-word marker (docs/spec/decoder.md §6.5): a tolerant source of a span with no unknown syllable, i.e. a fuzzy-sound
    /// alternative. An adjacent-key or one-symbol source (a span with an unknown syllable) and the typed reading are not.
    sound: bool,
    /// A tolerant source's words (entry positions), already chosen; unused for the exact one.
    picked: Vec<usize>,
    /// Pattern mode only: extra entry positions kept because the learner has records for them (usable only when the path's
    /// context hits a learned record, `extra = true`). Always empty in zhuyin mode.
    extra_picked: Vec<usize>,
    /// Pattern mode only: best lexicon score across matching readings with penalty <= this source's, so a learned word under
    /// a lower-scoring tone reading can outrank a higher-scoring tone reading of the same toneless span. `None` in zhuyin mode.
    span_best: Option<f64>,
    /// Pattern mode only: reading index in `Lexicon` (`base.key_of(r)` gives its toned Bopomofo syllables). `None` in zhuyin mode
    /// and for OOV user-word sources whose toned reading is absent from `Lexicon`.
    reading_idx: Option<usize>,
    /// Pattern mode only: lexicon entries lifted by `userwords.tsv` as `(entry_pos, user_score, raised)`.
    user_lifted: Vec<(usize, f64, bool)>,
    /// Pattern mode only: OOV user words absent from `Lexicon` under this reading as `(word, user_score, past)`.
    user_words: Vec<(String, f64, bool)>,
    /// Pattern mode only: highest score among user words on this reading (raises `best` like Zhuyin line 6797).
    user_best: Option<f64>,
}

impl CappedLexicon {
    /// The readings the words of one span are looked up under: the typed reading, then (a span with an unknown syllable, or the
    /// sound pairs in `fuzzy` on) the tolerant ones: words of a reading with one syllable replaced, not already words of the typed
    /// reading, each word at its best score, the best `PER_KEY` over all of them (the research's `tolerant_entries`).
    ///
    /// Then the sandhi source (docs/spec/decoder.md §6.6) when `tone3` holds the span's slice of the position table with a replacement in it: the words of the
    /// span's sandhi readings (`Lexicon::tone3_pick`), at most `PER_KEY` per reading and `PER_KEY` over all of them, counted apart from the fuzzy ones, each
    /// `delta` lower once. They are no fuzzy words (`sound` false).
    fn sources(&self, ids: &[u32], span: &[String], fuzzy: u32, delta_sound: f64, tone3: Option<(&[crate::tone3::Pos], f64)>) -> Vec<Source> {
        let base = &*self.base;
        let exact = base.find(ids);
        let mut out = vec![Source { range: exact.map(|r| base.range(r)), colloq: false, pen: 0.0, names: None, sound: false, picked: Vec::new(), extra_picked: Vec::new(), span_best: None, reading_idx: None, user_lifted: Vec::new(), user_words: Vec::new(), user_best: None }];
        let entry = |p: usize| {
            let e = self.cent(p);
            (self.word_of(&e), e.score)
        };
        let mut put = |readings: Vec<(usize, Vec<u32>)>, words: Vec<(crate::WordBuf<'_>, f64, usize, usize)>, pen: f64, sound: bool| {
            for (a, (r, k)) in readings.iter().enumerate() {
                let picked: Vec<usize> = words.iter().filter(|w| w.3 == a).map(|w| w.2).collect();
                if !picked.is_empty() {
                    let names = k.iter().map(|&i| base.syl_names()[i as usize].clone()).collect();
                    out.push(Source { range: Some(base.range(*r)), colloq: false, pen, names: Some(names), sound, picked, extra_picked: Vec::new(), span_best: None, reading_idx: None, user_lifted: Vec::new(), user_words: Vec::new(), user_best: None });
                }
            }
        };
        if fuzzy & crate::fuzzy::FUZZY_SOUND != 0 || ids.contains(&u32::MAX) {
            let unknown = ids.contains(&u32::MAX);
            // docs/spec/decoder.md §6.3: an unknown syllable is read through the sources the bits name, in order, each with its own penalty and holding
            // only what those before it do not; the one-symbol source has the larger cap for one syllable alone.
            let layers = crate::fuzzy::Slip::layers(fuzzy);
            let of = |nth: usize| match layers[nth] {
                _ if !unknown => (delta_sound, PER_KEY),
                slip @ crate::fuzzy::Slip::OneSym if ids.len() == 1 => (slip.delta(), crate::fuzzy::ONE_SYM_SINGLE_TOTAL),
                slip => (slip.delta(), PER_KEY),
            };
            let t3_span = tone3.map_or(&[][..], |t| t.0);
            // The words and the readings are chosen by the one function the candidate window uses too (`Lexicon::tolerant_pick`), here with the
            // capped scores and the cap per key.
            // An unaccepted syllable of the sandhi table has no adjacent reading (docs/spec/decoder.md §6.6): it is read through the sandhi source only.
            let (pen, total) = of(0);
            let (readings, words) = base.tolerant_pick(ids, span, fuzzy, t3_span, PER_KEY, total, entry);
            let mut taken: HashSet<crate::WordBuf<'_>> = words.iter().map(|w| w.0.clone()).collect();
            put(readings, words, pen, !unknown);
            for nth in 1..if unknown { layers.len() } else { 1 } {
                let (pen, total) = of(nth);
                let (readings, words) = base.tolerant_pick_extra(ids, span, fuzzy, t3_span, nth, PER_KEY, total, entry, &taken);
                taken.extend(words.iter().map(|w| w.0.clone()));
                put(readings, words, pen, false);
            }
        }
        if let Some((t3, delta)) = tone3 {
            let (readings, words) = base.tone3_pick(ids, t3, PER_KEY, PER_KEY, entry);
            let taken: HashSet<crate::WordBuf<'_>> = words.iter().map(|w| w.0.clone()).collect();
            put(readings, words, delta, false);
            // K: the one-syllable words of a neutral syllable's alternatives, those not read under Xˇ above; then the neutral source for the longer
            // spans. Both take `DELTA_NEUTRAL` once, and neither is a fuzzy word.
            let neutral = crate::tone3::neutral_delta();
            let (readings, words) = base.single_pick(ids, t3, PER_KEY, PER_KEY, entry, &taken);
            put(readings, words, neutral, false);
            let (readings, words) = base.neutral_pick(ids, t3, PER_KEY, PER_KEY, entry);
            put(readings, words, neutral, false);
            // The colloquial rows of the typed reading: with the switch on they are entries of it (their penalty is in the row's score).
            if let Some(range) = base.colloq_range(span) {
                out.push(Source { range: Some(range), colloq: true, pen: 0.0, names: None, sound: false, picked: Vec::new(), extra_picked: Vec::new(), span_best: None, reading_idx: None, user_lifted: Vec::new(), user_words: Vec::new(), user_best: None });
            }
        }
        out
    }

    /// Pattern decoding (`decode_segment_pattern`): up to `PATTERN_READINGS` matching readings from `index`, taking up to `PER_KEY`
    /// capped entries from each, keeping every Pareto-undominated entry per word on `(lp0, -demote + boost - rpen + rd_term)` so
    /// demotion, word boost and reading terms cannot be hidden by raw-score dedup before beam scoring, ranked by effective static score,
    /// at most `PATTERN_WORDS_PENALIZED` from readings penalized more than the least penalized one, cut to `PATTERN_WORDS`, plus learned
    /// extras via `Learner::matching_readings`. Returns empty when `index` was not built from `self.base`.
    fn pattern_sources(&self, index: &crate::pattern::PatternIndex, units: &[crate::pattern::Unit], learn: Option<&Learn<'_>>, demote: bool) -> Vec<Source> {
        let base = &*self.base;
        if !index.matches_lexicon(base) {
            return Vec::new();
        }
        let base_readings = index.matching_scored(base, units, PATTERN_READINGS);
        let learner = learn.map(|l| l.learner).filter(|l| !l.is_empty());
        let mut learned_extra: Vec<(usize, f64)> = Vec::new();
        if let Some(learner) = learner {
            let keys = index.pattern_keys(units);
            if !keys.is_empty() {
                for (syls, rpen) in learner.matching_readings(&keys, units) {
                    let ids = base.ids(&syls);
                    let Some(r) = base.find(&ids) else { continue };
                    if !base_readings.iter().any(|&(br, _)| br == r) && !learned_extra.iter().any(|&(lr, _)| lr == r) {
                        learned_extra.push((r, rpen));
                    }
                }
            }
        }
        if base_readings.is_empty() && learned_extra.is_empty() && learn.and_then(|l| l.user).is_none() {
            return Vec::new();
        }
        let boost = self.boost_now();
        let reading = self.reading.as_ref().filter(|_| self.reading_active.load(std::sync::atomic::Ordering::Relaxed));
        let syl_names = base.syl_names();
        // Per word, keep all Pareto-undominated `(eff, lp0, offset, p, a, w, has_learned)` across readings: an entry dominates
        // another of the same word only when neither reading has a learning record (so `prob_learned` vs `prob_tri` branches
        // cannot be discarded before context-dependent scoring) and both `lp0` and `offset = -demote + boost - rpen + rd_term`
        // are at least as large. Inline `One(idx)` avoids per-word heap allocations in the common single-reading case.
        enum WordSlot {
            One(usize),
            Many(Vec<usize>),
        }
        let mut pool: Vec<(f64, f64, f64, usize, usize, crate::WordBuf<'_>, bool, bool)> = Vec::new();
        let mut kept: HashMap<crate::WordBuf<'_>, WordSlot> = HashMap::new();
        for (a, &(r, rpen)) in base_readings.iter().enumerate() {
            let range = base.range(r);
            let dl = if demote { self.deltas_in(&range) } else { &[] };
            let first_syl = (units.len() == 1 && reading.is_some())
                .then(|| base.key_of(r).first().map(|id| syl_names[id as usize].as_str()))
                .flatten();
            let has_learned = learner.is_some_and(|l| {
                let key: Vec<String> = base.key_of(r).iter().map(|id| syl_names[id as usize].clone()).collect();
                l.has_reading(&key)
            });
            let per_key = if units.len() == 1 { PER_KEY_SINGLE } else { PER_KEY };
            for p in range.take(per_key) {
                let e = self.cent(p);
                let w = self.word_of(&e);
                let lp0 = e.score;
                let mut offset = -rpen;
                offset -= dl.iter().find(|&&(q, _)| q == p).map_or(0.0, |x| x.1);
                if let Some((pos, v)) = boost {
                    if pos.binary_search(&p).is_ok() {
                        offset += v;
                    }
                }
                if let (Some(rd), Some(syl)) = (reading, first_syl) {
                    offset += self.term_at(rd, p, syl, &w);
                }
                let eff = lp0 + offset;
                match kept.get_mut(w.as_str()) {
                    Some(WordSlot::One(idx)) => {
                        let (_, e_lp, e_off, _, _, _, e_learned, _) = pool[*idx];
                        if !e_learned && !has_learned && e_lp >= lp0 && e_off >= offset {
                            continue;
                        }
                        if !e_learned && !has_learned && lp0 >= e_lp && offset >= e_off {
                            pool[*idx] = (eff, lp0, offset, p, a, w, has_learned, true);
                        } else {
                            let old = *idx;
                            let ni = pool.len();
                            pool.push((eff, lp0, offset, p, a, w.clone(), has_learned, true));
                            kept.insert(w, WordSlot::Many(vec![old, ni]));
                        }
                    }
                    Some(WordSlot::Many(list)) => {
                        if !has_learned
                            && list.iter().any(|&i| {
                                let (_, e_lp, e_off, _, _, _, e_learned, _) = pool[i];
                                !e_learned && e_lp >= lp0 && e_off >= offset
                            })
                        {
                            continue;
                        }
                        if !has_learned {
                            list.retain(|&i| {
                                let (_, e_lp, e_off, _, _, _, e_learned, _) = pool[i];
                                if !e_learned && lp0 >= e_lp && offset >= e_off {
                                    pool[i].7 = false;
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                        let ni = pool.len();
                        pool.push((eff, lp0, offset, p, a, w, has_learned, true));
                        list.push(ni);
                    }
                    None => {
                        let ni = pool.len();
                        pool.push((eff, lp0, offset, p, a, w.clone(), has_learned, true));
                        kept.insert(w, WordSlot::One(ni));
                    }
                }
            }
        }
        let mut entries: Vec<(f64, usize, usize, crate::WordBuf<'_>)> = pool
            .into_iter()
            .filter_map(|(eff, _, _, p, a, w, _, alive)| alive.then_some((eff, p, a, w)))
            .collect();
        entries.sort_by(|a, b| desc(a.0, b.0));
        let least = base_readings.iter().map(|&(_, p)| p).fold(f64::INFINITY, f64::min);
        // Count `PATTERN_WORDS_PENALIZED` and `PATTERN_WORDS` per distinct word so multiple Pareto readings
        // of the same word share one word quota without evicting other words.
        let mut accepted: HashSet<crate::WordBuf<'_>> = HashSet::new();
        let mut penalized_words = 0usize;
        let mut words: Vec<(f64, usize, usize)> = Vec::new();
        for (eff, p, a, w) in entries {
            if accepted.contains(w.as_str()) {
                words.push((eff, p, a));
                continue;
            }
            if accepted.len() >= PATTERN_WORDS {
                continue;
            }
            if base_readings[a].1 > least {
                if penalized_words >= PATTERN_WORDS_PENALIZED {
                    continue;
                }
                penalized_words += 1;
            }
            accepted.insert(w);
            words.push((eff, p, a));
        }
        let abbrs = units.iter().filter(|u| matches!(u, crate::pattern::Unit::Abbr(_))).count();
        let pen = DELTA_ABBR * abbrs as f64;
        let span_best_for = |rpen: f64| -> Option<f64> {
            learner?;
            base_readings
                .iter()
                .filter(|&&(_, p)| p <= rpen)
                .map(|&(r, _)| self.cent(base.range(r).start).score)
                .reduce(f64::max)
        };
        let extra_for = |r: usize, names: &[String], picked: &[usize]| -> Vec<usize> {
            let Some(learner) = learner else { return Vec::new() };
            if !learner.has_reading(names) {
                return Vec::new();
            }
            let lwords = learner.words_of(names);
            if lwords.is_empty() {
                return Vec::new();
            }
            let mut seen: HashSet<crate::WordBuf<'_>> = picked.iter().map(|&p| self.word_of(&self.cent(p))).collect();
            let mut extra = Vec::new();
            for p in base.range(r) {
                let w = self.word_of(&self.cent(p));
                if lwords.binary_search(&w.as_str()).is_ok() && seen.insert(w) {
                    extra.push(p);
                }
            }
            extra
        };
        let mut out: Vec<Source> = Vec::new();
        for (a, &(r, rpen)) in base_readings.iter().enumerate() {
            let picked: Vec<usize> = words.iter().filter(|w| w.2 == a).map(|w| w.1).collect();
            if picked.is_empty() && learner.is_none() {
                continue;
            }
            let names: Vec<String> = base.key_of(r).iter().map(|i| syl_names[i as usize].clone()).collect();
            let extra_picked = extra_for(r, &names, &picked);
            if !picked.is_empty() || !extra_picked.is_empty() {
                out.push(Source {
                    range: Some(base.range(r)),
                    colloq: false,
                    pen: pen + rpen,
                    names: Some(names),
                    sound: false,
                    picked,
                    extra_picked,
                    span_best: span_best_for(rpen),
                    reading_idx: Some(r),
                    user_lifted: Vec::new(),
                    user_words: Vec::new(),
                    user_best: None,
                });
            }
        }
        for (r, rpen) in learned_extra {
            let names: Vec<String> = base.key_of(r).iter().map(|i| syl_names[i as usize].clone()).collect();
            let extra_picked = extra_for(r, &names, &[]);
            if !extra_picked.is_empty() {
                out.push(Source {
                    range: Some(base.range(r)),
                    colloq: false,
                    pen: pen + rpen,
                    names: Some(names),
                    sound: false,
                    picked: Vec::new(),
                    extra_picked,
                    span_best: span_best_for(rpen),
                    reading_idx: Some(r),
                    user_lifted: Vec::new(),
                    user_words: Vec::new(),
                    user_best: None,
                });
            }
        }
        // Attach user words (including OOV readings absent from `Lexicon`) with DECODE_PER_READING cap per pattern span.
        if let Some((ln, user)) = learn.and_then(|ln| Some((ln, ln.user?))) {
            let tried = user.pattern_tried(ln.learner, units, ln.today);
            for pt in tried {
                let best_lex_entry = |r: usize, word: &str| -> Option<(usize, f64)> {
                    let mut best: Option<(usize, f64)> = None;
                    for p in base.range(r) {
                        let e = self.cent(p);
                        if self.word_of(&e) == word && best.is_none_or(|(_, b)| e.score > b) {
                            best = Some((p, e.score));
                        }
                    }
                    best
                };
                if let Some(src) = out.iter_mut().find(|s| s.names.as_deref() == Some(pt.reading)) {
                    if let Some(r) = src.reading_idx {
                        if let Some((p, own)) = best_lex_entry(r, pt.word) {
                            if pt.past {
                                continue;
                            }
                            src.extra_picked.retain(|&ep| ep != p);
                            if !src.picked.contains(&p) {
                                src.picked.push(p);
                            }
                            if !src.user_lifted.iter().any(|&(lp, _, _)| lp == p) {
                                src.user_lifted.push((p, pt.score, pt.score > own));
                            }
                            src.user_best = Some(src.user_best.map_or(pt.score, |b| b.max(pt.score)));
                            continue;
                        }
                    }
                    if !src.user_words.iter().any(|(w, _, _)| w == pt.word) {
                        src.user_words.push((pt.word.to_string(), pt.score, pt.past));
                    }
                    src.user_best = Some(src.user_best.map_or(pt.score, |b| b.max(pt.score)));
                } else {
                    let ids = base.ids(pt.reading);
                    let lex_r = base.find(&ids);
                    if let Some(r) = lex_r {
                        if let Some((p, own)) = best_lex_entry(r, pt.word) {
                            if pt.past {
                                continue;
                            }
                            out.push(Source {
                                range: Some(base.range(r)),
                                colloq: false,
                                pen: pen + pt.pen,
                                names: Some(pt.reading.to_vec()),
                                sound: false,
                                picked: vec![p],
                                extra_picked: Vec::new(),
                                span_best: span_best_for(pt.pen),
                                reading_idx: Some(r),
                                user_lifted: vec![(p, pt.score, pt.score > own)],
                                user_words: Vec::new(),
                                user_best: Some(pt.score),
                            });
                            continue;
                        }
                    }
                    out.push(Source {
                        range: lex_r.map(|r| base.range(r)),
                        colloq: false,
                        pen: pen + pt.pen,
                        names: Some(pt.reading.to_vec()),
                        sound: false,
                        picked: Vec::new(),
                        extra_picked: Vec::new(),
                        span_best: span_best_for(pt.pen),
                        reading_idx: lex_r,
                        user_lifted: Vec::new(),
                        user_words: vec![(pt.word.to_string(), pt.score, pt.past)],
                        user_best: Some(pt.score),
                    });
                }
            }
        }
        out
    }
}

/// `decode_segment_learned` with fuzzy input (docs/spec/decoder.md §6.2). `fuzzy` holds the sound-pair bits 0-3: a
/// word may also be read through one syllable replaced by its fuzzy-sound alternative, scored `delta_sound` lower (the engine and the app
/// always pass `fuzzy::DELTA_SOUND`; another value is for the evaluation CLI, docs/spec/decoder.md §6.1). A syllable the lexicon does not have is
/// read through the sources of `fuzzy::Slip::layers`, in order: its same-row alternatives (`fuzzy::DELTA_ADJACENT` lower), also with bits 4 and 5 off,
/// since the switch only decides whether such a syllable is accepted when typed; with bit 4 then those of the rows above and below
/// (`fuzzy::DELTA_ADJACENT_VERTICAL`); with bit 5 the one-symbol alternatives (docs/spec/decoder.md §6; `fuzzy::DELTA_ONE_SYM` lower, up to
/// `fuzzy::ONE_SYM_SINGLE_TOTAL` words for a syllable alone), alone or after the other two. Without bit 5 the one-symbol table is never read. With `fuzzy` 0 and only known syllables the
/// arithmetic is exactly that of `decode_segment_learned` before this existed.
#[allow(clippy::too_many_arguments)]
pub fn decode_segment_fuzzy<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    tone3: Option<(&[crate::tone3::Pos], f64)>,
    mixed: Option<MixedEdges<'_, 'a>>,
) -> Result<Vec<Scored<'a>>, Error> {
    Ok(decode_segment_impl(lex, syls, lm, scoring, start, end, beam, learn, demote, fuzzy, delta_sound, recur, tone3, mixed, None, None)?
        .into_iter()
        .map(|(s, _, _)| s)
        .collect())
}

/// Composition-scoped prefix DP cache for Zhuyin (`decode_segment_fuzzy`).
/// Holds user input/candidate strings: never derives `Debug` (R2).
#[derive(PartialEq, Eq)]
struct ZhuyinCacheTag {
    capped_ptr: usize,
    lex_ptr: usize,
    lm_ptr: usize,
    lam_bits: u64,
    profile: Option<Profile>,
    start: String,
    beam: usize,
    demote: bool,
    boost: Option<(usize, usize, u64)>,
    reading_active: bool,
    fuzzy: u32,
    delta_sound_bits: u64,
    recur: Option<(usize, u64)>,
    tone3_delta_bits: Option<u64>,
    neutral_delta_bits: u64,
    learn_present: bool,
    learn_ptr: usize,
    before_tail: String,
    learn_today: i64,
    learn_eps_bits: u64,
    learn_gen: u64,
    sinit: Sinit,
    /// `UserWords::gen` and the score of a word; 0 without one.
    user: (u64, u64),
}

/// Source reference for a cached Zhuyin DP word: either a lexicon entry position or a word the lexicon lacks, resolved back to `&'a str`
/// from `learn.learner.new_words(&syls[start..start + l], learn.today)` or from the words of the user.
enum CachedWordRef {
    Lex(usize),
    Fresh { start: usize, word: String },
}

/// `(word_ref, lp, delta, syllables, sound, sinit_mark)`
type CachedZhuyinWord = (CachedWordRef, f64, f64, usize, bool, Option<(f64, f64)>);

struct CachedZhuyinHyp {
    score: f64,
    surface: String,
    words: Vec<CachedZhuyinWord>,
    prev: Option<u32>,
    last: Option<u32>,
    ctx: Ctx,
    tri: Option<TriCtx>,
    boosted: bool,
}

#[derive(Default)]
pub(crate) struct ZhuyinDecodeCache {
    tag: Option<ZhuyinCacheTag>,
    after: Option<String>,
    /// Full `(syllable, tone3::Pos)` sequence from the last cached decode (`len == old_n >= cols.len()`).
    syls: Vec<(String, Option<crate::tone3::Pos>)>,
    /// Cached DP columns `1..=cols.len()` (index `c` holds column `c + 1`).
    cols: Vec<Vec<CachedZhuyinHyp>>,
    /// Per-column lookahead depth (`0`, `1`, or `3`) into `syls[col..]` / `after` when `sentence_start` ran.
    lookahead: Vec<u8>,
}

impl ZhuyinDecodeCache {
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.cols.iter().map(Vec::len).sum()
    }

    pub(crate) fn clear(&mut self) {
        self.tag = None;
        self.after = None;
        self.syls.clear();
        self.cols.clear();
        self.lookahead.clear();
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.cols.is_empty() && self.syls.is_empty()
    }
}

/// Lossless composition-cached equivalent of `decode_segment_fuzzy`: reuses DP prefix columns across
/// incremental keystrokes and returns bit-for-bit identical scores and paths.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_segment_fuzzy_cached<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    recur_gen: u64,
    tone3: Option<(&[crate::tone3::Pos], f64)>,
    mixed: Option<MixedEdges<'_, 'a>>,
    cache: &mut ZhuyinDecodeCache,
) -> Result<Vec<Scored<'a>>, Error> {
    Ok(decode_segment_impl(lex, syls, lm, scoring, start, end, beam, learn, demote, fuzzy, delta_sound, recur, tone3, mixed, None, Some((cache, recur_gen)))?
        .into_iter()
        .map(|(s, _, _)| s)
        .collect())
}

/// Decodes pattern input (`crate::pattern::Unit`: toneless syllables and initial-only abbreviations) in one pass of the beam decoder:
/// each span of `1..=MAX_PATTERN_LEN` units is read through the matching lexicon readings from `index` (`CappedLexicon::pattern_sources`),
/// scored by the same n-gram, learning, demotion, word-boost and reading-term rules as `decode_segment_fuzzy`. Returns the n-best paths
/// (one per surface), best first, or `Err(Error::NoPath { len })` when nothing covers the segment or `index` does not match `lex`.
#[allow(clippy::too_many_arguments)]
pub fn decode_segment_pattern<'a>(
    lex: &'a CappedLexicon,
    index: &crate::pattern::PatternIndex,
    units: &[crate::pattern::Unit],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
) -> Result<Vec<Scored<'a>>, Error> {
    Ok(decode_segment_pattern_flagged(lex, index, units, lm, scoring, start, end, beam, learn, demote)?
        .into_iter()
        .map(|(s, _, _)| s)
        .collect())
}

/// `decode_segment_pattern`, also returning whether each path received a learned boost (`bool`, for semantic-rerank learning guard)
/// and each word's winning toned Bopomofo lexicon reading (`Vec<Vec<String>>`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_segment_pattern_flagged<'a>(
    lex: &'a CappedLexicon,
    index: &crate::pattern::PatternIndex,
    units: &[crate::pattern::Unit],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
) -> Result<Vec<(Scored<'a>, bool, Vec<Vec<String>>)>, Error> {
    let base = &*lex.base;
    let syl_names = base.syl_names();
    Ok(decode_segment_impl(lex, &[], lm, scoring, start, end, beam, learn, demote, 0, crate::fuzzy::DELTA_SOUND, None, None, None, Some((index, units)), None)?
        .into_iter()
        .map(|(scored, boosted, r_refs)| {
            let readings = r_refs
                .into_iter()
                .map(|r| match r {
                    PatternReadingRef::Lex(idx) => base.key_of(idx).iter().map(|id| syl_names[id as usize].clone()).collect(),
                    PatternReadingRef::Owned(v) => v,
                })
                .collect();
            (scored, boosted, readings)
        })
        .collect())
}

#[derive(PartialEq, Eq)]
struct PatternCacheTag {
    capped_ptr: usize,
    lex_ptr: usize,
    lm_ptr: usize,
    lam_bits: u64,
    profile: Option<Profile>,
    demote: bool,
    boost_bits: Option<u64>,
    reading_active: bool,
    learn_present: bool,
    learn_gen: u64,
    user: (u64, u64),
    today: i64,
    eps_global_bits: u64,
    start: String,
    before_tail: String,
    beam: usize,
}

#[derive(Clone)]
enum CachedPatternWordRef {
    Lex(usize),
    Oov(String),
}

struct CachedPatternEntry {
    word: CachedPatternWordRef,
    extra: bool,
    raised: bool,
    lp0: f64,
    wid: Option<u32>,
    pb0: f64,
    delta: f64,
    rd_term: f64,
}

struct CachedPatternSource {
    reading: PatternReadingRef,
    names: Option<Vec<String>>,
    best: f64,
    entries: Vec<CachedPatternEntry>,
}

struct CachedPatternHyp {
    score: f64,
    surface: String,
    words: Vec<(CachedPatternWordRef, f64, f64, usize, PatternReadingRef)>,
    prev: Option<u32>,
    last: Option<u32>,
    boosted: bool,
}

/// Composition-scoped span & `Unit`-prefix DP cache for `Layout::Pinyin` (`End::Eos`, `Sinit::Off`).
/// Cleared on composition end or any setting/learner mutation; also self-invalidates on `PatternCacheTag` mismatch.
#[derive(Default)]
pub(crate) struct PatternDecodeCache {
    tag: Option<PatternCacheTag>,
    spans: HashMap<Vec<crate::pattern::UnitKey>, Vec<CachedPatternSource>>,
    dp: HashMap<Vec<crate::pattern::UnitKey>, Vec<CachedPatternHyp>>,
}

impl PatternDecodeCache {
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.spans.len() + self.dp.len()
    }

    pub(crate) fn clear(&mut self) {
        self.tag = None;
        self.spans.clear();
        self.dp.clear();
    }
}

/// Composition-cached equivalent of `decode_segment_pattern_flagged(..., End::Eos, ...)` (with `Sinit::Off`):
/// mathematically identical to `decode_segment_pattern_flagged`, reusing resolved spans across sibling segmentations
/// and prefix DP columns across consecutive keystrokes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_segment_pattern_cached<'a>(
    lex: &'a CappedLexicon,
    index: &crate::pattern::PatternIndex,
    units: &[crate::pattern::Unit],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    cache: &mut PatternDecodeCache,
) -> Result<Vec<(Scored<'a>, bool, Vec<Vec<String>>)>, Error> {
    let n = units.len();
    if n == 0 || !index.matches_lexicon(&lex.base) {
        return Err(Error::NoPath { len: n });
    }
    debug_assert!(learn.is_none_or(|l| l.sinit == Sinit::Off), "cached pattern decode assumes Sinit::Off");
    let cfg: Scoring = scoring.into();
    let lam = cfg.lam;
    let tri_on = lm.tri_table(cfg).is_some();
    let boost = lex.boost_now();
    let base = &*lex.base;
    let reading_active = lex.reading.is_some() && lex.reading_active.load(std::sync::atomic::Ordering::Relaxed);
    let reading = lex.reading.as_ref().filter(|_| reading_active);
    let before_tail: String = {
        let t: Vec<char> = learn.map_or("", |l| l.before).chars().rev().take(crate::learn::MAX_CONTEXT).collect();
        t.into_iter().rev().collect()
    };
    let tag = PatternCacheTag {
        capped_ptr: (lex as *const CappedLexicon) as usize,
        lex_ptr: Arc::as_ptr(&lex.base) as usize,
        lm_ptr: (lm as *const Lm) as usize,
        lam_bits: lam.to_bits(),
        profile: cfg.profile,
        demote,
        boost_bits: boost.map(|(_, v)| v.to_bits()),
        reading_active,
        learn_present: learn.is_some(),
        learn_gen: learn.map_or(0, |l| l.learner.gen()),
        user: learn.and_then(|l| l.user).map_or((0, 0), |u| (u.words.gen(), u.score.to_bits())),
        today: learn.map_or(0, |l| l.today),
        eps_global_bits: learn.map_or(0, |l| l.eps_global.to_bits()),
        start: start.to_string(),
        before_tail: before_tail.clone(),
        beam,
    };
    if cache.tag.as_ref() != Some(&tag) {
        cache.spans.clear();
        cache.dp.clear();
        cache.tag = Some(tag);
    }
    if cache.dp.len() > 512 {
        cache.dp.clear();
    }
    if cache.spans.len() > 1024 {
        cache.spans.clear();
    }

    let unit_keys: Vec<crate::pattern::UnitKey> = units.iter().map(crate::pattern::UnitKey::of).collect();
    let mut memo = TriMemo::default();
    let start_id = lex.model_id(lm, start);
    let start_prev = if start == "<s>" { start_id } else { None };

    // Longest prefix of `unit_keys` whose DP column is already cached.
    let mut lcp = n;
    while lcp > 0 && !cache.dp.contains_key(&unit_keys[..lcp]) {
        lcp -= 1;
    }

    let max_l = learn
        .and_then(|l| l.user)
        .map_or(base.max_len, |u| base.max_len.max(u.words.max_len()))
        .min(crate::pattern::MAX_PATTERN_LEN);

    enum CandSlot {
        One(usize),
        Many(Vec<usize>),
    }
    impl CandSlot {
        #[inline]
        fn find(&self, cand: &[WorkHyp<'_>], tri_on: bool, start: &str, before: &str, word: &str) -> Option<usize> {
            let matches = |q: usize| {
                let ws = &cand[q].words;
                let w_last = ws.last().map_or("", |x| x.1.as_str());
                let w_before = if tri_on {
                    if ws.len() >= 2 { ws[ws.len() - 2].1.as_str() } else { start }
                } else {
                    ""
                };
                w_before == before && w_last == word
            };
            match self {
                Self::One(q) => matches(*q).then_some(*q),
                Self::Many(v) => v.iter().copied().find(|&q| matches(q)),
            }
        }
        #[inline]
        fn push(&mut self, q: usize) {
            match self {
                Self::One(p) => *self = Self::Many(vec![*p, q]),
                Self::Many(v) => v.push(q),
            }
        }
    }

    // Active DP columns needed for `i = lcp + 1 ..= n`: restore only columns `min_keep..=lcp` from `cache.dp`.
    struct WorkHyp<'a> {
        score: f64,
        surface: String,
        words: Vec<(CachedPatternWordRef, crate::WordBuf<'a>, f64, f64, usize, PatternReadingRef)>,
        prev: Option<u32>,
        last: Option<u32>,
        ctx: Ctx,
        tri: Option<TriCtx>,
        boosted: bool,
    }

    let materialize = |cached: &[CachedPatternHyp], memo: &mut TriMemo| -> Vec<WorkHyp<'a>> {
        cached
            .iter()
            .map(|ch| {
                let words = ch
                    .words
                    .iter()
                    .map(|(wref, lp, delta, len, r)| {
                        let wbuf = match wref {
                            CachedPatternWordRef::Lex(pos) => lex.cent_entry(*pos).0,
                            CachedPatternWordRef::Oov(s) => crate::WordBuf::from_str_owned(s),
                        };
                        (wref.clone(), wbuf, *lp, *delta, *len, r.clone())
                    })
                    .collect();
                WorkHyp {
                    score: ch.score,
                    surface: ch.surface.clone(),
                    words,
                    prev: ch.prev,
                    last: ch.last,
                    ctx: lm.ctx_of(ch.last),
                    tri: lm.tri_of(cfg, ch.prev, ch.last, memo),
                    boosted: ch.boosted,
                }
            })
            .collect()
    };

    let last: Vec<WorkHyp<'a>> = if lcp == n {
        materialize(&cache.dp[&unit_keys[..n]], &mut memo)
    } else {
        let mut hyps: Vec<Vec<WorkHyp<'a>>> = (0..=n).map(|_| Vec::new()).collect();
        let min_keep = (lcp + 1).saturating_sub(max_l);
        if min_keep == 0 {
            hyps[0].push(WorkHyp {
                score: 0.0,
                surface: String::new(),
                words: Vec::new(),
                prev: start_prev,
                last: start_id,
                ctx: lm.ctx_of(start_id),
                tri: lm.tri_of(cfg, start_prev, start_id, &mut memo),
                boosted: false,
            });
        }
        for j in min_keep.max(1)..=lcp {
            if let Some(col) = cache.dp.get(&unit_keys[..j]) {
                hyps[j] = materialize(col, &mut memo);
            }
        }

        let mut scratch = String::new();
        for i in (lcp + 1)..=n {
            let mut cand: Vec<WorkHyp<'a>> = Vec::new();
            let mut idx: HashMap<String, CandSlot> = HashMap::new();
            let mut top: Vec<(usize, f64)> = Vec::with_capacity(beam.min(64) + 1);
            let mut floor = f64::NEG_INFINITY;
            for l in 1..=max_l.min(i) {
                if hyps[i - l].is_empty() {
                    continue;
                }
                let span_key = &unit_keys[i - l..i];
                if !cache.spans.contains_key(span_key) {
                    let raw = lex.pattern_sources(index, &units[i - l..i], learn, demote);
                    let mut prepared = Vec::with_capacity(raw.len());
                    for src in raw {
                        let reading_ref = match src.reading_idx {
                            Some(r) => PatternReadingRef::Lex(r),
                            None => match src.names.as_ref() {
                                Some(ns) => PatternReadingRef::Owned(ns.clone()),
                                None => continue,
                            },
                        };
                        let range = src.range.clone().unwrap_or(0..0);
                        let reading_best = if range.is_empty() { 0.0 } else { lex.cent(range.start).score };
                        let best = src.span_best.map_or(reading_best, |sb| sb.max(reading_best));
                        let best = match src.user_best {
                            Some(u) if range.is_empty() => u,
                            Some(u) => best.max(u),
                            None => best,
                        };
                        let dl = if demote && !range.is_empty() { lex.deltas_in(&range) } else { &[] };
                        let span_names = src.names.as_deref().unwrap_or(&[]);
                        let mut entries = Vec::with_capacity(src.picked.len() + src.extra_picked.len() + src.user_words.len());
                        for (p, extra) in src
                            .picked
                            .iter()
                            .map(|&p| (p, false))
                            .chain(src.extra_picked.iter().map(|&p| (p, true)))
                        {
                            let (word, raw_lp0) = lex.cent_entry(p);
                            let lift = src.user_lifted.iter().find(|&&(lp, _, _)| lp == p);
                            let raised = lift.is_some_and(|&(_, _, r)| r);
                            let lp0 = lift.filter(|&&(_, _, r)| r).map_or(raw_lp0, |&(_, s, _)| s);
                            let wid = lex.model_id_at(lm, Some(p), &word);
                            let pb0 = pow10(lp0);
                            let demoted = dl.iter().find(|&&(q, _)| q == p).map_or(0.0, |x| x.1);
                            let mut delta = if lift.is_some() { demoted.min(0.0) } else { demoted } + src.pen;
                            if let Some((pos, v)) = boost {
                                if pos.binary_search(&p).is_ok() {
                                    delta -= v;
                                }
                            }
                            let rd_term = match (reading, l) {
                                (Some(rd), 1) if !span_names.is_empty() => lex.term_at(rd, p, &span_names[0], &word),
                                _ => 0.0,
                            };
                            entries.push(CachedPatternEntry {
                                word: CachedPatternWordRef::Lex(p),
                                extra,
                                raised,
                                lp0,
                                wid,
                                pb0,
                                delta,
                                rd_term,
                            });
                        }
                        for (uw, ulp, upast) in src.user_words {
                            let wid = lex.model_id(lm, &uw);
                            entries.push(CachedPatternEntry {
                                word: CachedPatternWordRef::Oov(uw),
                                extra: upast,
                                raised: false,
                                lp0: ulp,
                                wid,
                                pb0: pow10(ulp),
                                delta: src.pen,
                                rd_term: 0.0,
                            });
                        }
                        if !entries.is_empty() {
                            prepared.push(CachedPatternSource {
                                reading: reading_ref,
                                names: learn.and(src.names),
                                best,
                                entries,
                            });
                        }
                    }
                    cache.spans.insert(span_key.to_vec(), prepared);
                }
                let sources = &cache.spans[span_key];
                for src in sources {
                    let learned = match (learn, src.names.as_deref()) {
                        (Some(ln), Some(sp)) if ln.learner.has_reading(sp) => Some((ln, sp)),
                        _ => None,
                    };
                    let hits_of: Vec<usize>;
                    let mut hits: Vec<(Level, Vec<(&str, f64)>, bool)> = Vec::new();
                    if let Some((ln, span)) = learned {
                        let mut by_ctx: HashMap<String, usize> = HashMap::new();
                        hits_of = hyps[i - l]
                            .iter()
                            .map(|h| {
                                let key = record_key(context_key(&format!("{before_tail}{}", h.surface)), None);
                                *by_ctx.entry(key).or_insert_with_key(|k| {
                                    let (lv, ws) = ln.learner.lookup(k, span, ln.today);
                                    let sentence_start = k.starts_with(NEXT_PREFIX);
                                    hits.push((lv, ws, sentence_start));
                                    hits.len() - 1
                                })
                            })
                            .collect();
                    } else {
                        hits_of = Vec::new();
                    }
                    for ent in &src.entries {
                        let word = match &ent.word {
                            CachedPatternWordRef::Lex(pos) => lex.cent_entry(*pos).0,
                            CachedPatternWordRef::Oov(s) => crate::WordBuf::from_str_owned(s.as_str()),
                        };
                        let (wid, lp0, pb0, delta, rd_term) = (ent.wid, ent.lp0, ent.pb0, ent.delta, ent.rd_term);
                        for (hi, h) in hyps[i - l].iter().enumerate() {
                            let (mut lp, mut pb, mut learned_boost) = (lp0, pb0, false);
                            if let Some((ln, _)) = learned {
                                let (lv, ws, sentence_start) = &hits[hits_of[hi]];
                                let rule10 = *sentence_start && is_single(&word);
                                let r10_hit = rule10 && ws.iter().any(|(w, _)| *w == word);
                                let eps = if *lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                                match ws.iter().find(|(w, _)| *w == word) {
                                    _ if r10_hit => {
                                        if ent.extra {
                                            continue;
                                        }
                                    }
                                    Some(&(_, w)) if eps > 0.0 => {
                                        let boosted = src.best + eps * (w / (w + 1.0));
                                        if boosted > lp {
                                            lp = boosted;
                                            pb = pow10(lp);
                                            learned_boost = true;
                                        }
                                    }
                                    _ if ent.extra => continue,
                                    _ => {}
                                }
                            } else if ent.extra {
                                continue;
                            }
                            let prob_boosted = ent.raised || learned_boost;
                            let prob = if prob_boosted { lm.prob_learned(h.ctx, wid, pb) } else { lm.prob_tri(cfg, h.tri, h.ctx, wid, pb) };
                            let term = decode_word_term(lam, prob, lp);
                            let sc = h.score + (term - delta) + if prob_boosted { 0.0 } else { rd_term };
                            if beam > 0 && sc < floor {
                                continue;
                            }
                            let before = if tri_on { h.words.last().map_or(start, |w| w.1.as_str()) } else { "" };
                            scratch.clear();
                            scratch.push_str(&h.surface);
                            scratch.push_str(&word);
                            let found = idx.get(scratch.as_str()).and_then(|s| s.find(&cand, tri_on, start, before, &word));
                            match found {
                                Some(q) if !(sc > cand[q].score) => {}
                                found => {
                                    let mut words = h.words.clone();
                                    words.push((ent.word.clone(), word.clone(), lp, delta, l, src.reading.clone()));
                                    let surface = scratch.clone();
                                    let slot_idx = match found {
                                        Some(q) => q,
                                        None => {
                                            let q = cand.len();
                                            match idx.get_mut(scratch.as_str()) {
                                                Some(slot) => slot.push(q),
                                                None => {
                                                    idx.insert(surface.clone(), CandSlot::One(q));
                                                }
                                            }
                                            q
                                        }
                                    };
                                    let nh = WorkHyp {
                                        score: sc,
                                        surface,
                                        words,
                                        prev: h.last,
                                        last: wid,
                                        ctx: lm.ctx_of(None),
                                        tri: None,
                                        boosted: h.boosted || learned_boost,
                                    };
                                    match found {
                                        Some(q) => cand[q] = nh,
                                        None => cand.push(nh),
                                    }
                                    if beam > 0 {
                                        if let Some(slot) = top.iter_mut().find(|(q, _)| *q == slot_idx) {
                                            slot.1 = sc;
                                            if top.len() == beam {
                                                floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                            }
                                        } else if top.len() < beam {
                                            top.push((slot_idx, sc));
                                            if top.len() == beam {
                                                floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                            }
                                        } else if let Some((min_pos, &(_, min_sc))) = top.iter().enumerate().min_by(|a, b| a.1.1.total_cmp(&b.1.1)) {
                                            if sc > min_sc {
                                                top[min_pos] = (slot_idx, sc);
                                                floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cand.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            cand.truncate(beam);
            for h in &mut cand {
                h.ctx = lm.ctx_of(h.last);
                h.tri = lm.tri_of(cfg, h.prev, h.last, &mut memo);
            }
            let cached_col: Vec<CachedPatternHyp> = cand
                .iter()
                .map(|h| CachedPatternHyp {
                    score: h.score,
                    surface: h.surface.clone(),
                    words: h.words.iter().map(|(wref, _, lp, delta, len, r)| (wref.clone(), *lp, *delta, *len, r.clone())).collect(),
                    prev: h.prev,
                    last: h.last,
                    boosted: h.boosted,
                })
                .collect();
            cache.dp.insert(unit_keys[..i].to_vec(), cached_col);
            hyps[i] = cand;
        }
        std::mem::take(&mut hyps[n])
    };

    let syl_names = base.syl_names();
    let mut out: Vec<(f64, Vec<DecodedWord<'a>>, String, bool, Vec<PatternReadingRef>)> = last
        .into_iter()
        .map(|h| {
            let tri = if start != "<s>" && h.words.len() == 1 { None } else { h.tri };
            let term = decode_eos_term(lam, lm.prob_tri(cfg, tri, h.ctx, Some(1), lm.p_eos));
            let mut ws: Vec<DecodedWord<'a>> = Vec::with_capacity(h.words.len());
            let mut rs: Vec<PatternReadingRef> = Vec::with_capacity(h.words.len());
            for (_, w, lp, delta, len, r) in h.words {
                ws.push((w, lp, delta, len, false, None, false));
                rs.push(r);
            }
            (h.score + term, ws, h.surface, h.boosted, rs)
        })
        .collect();
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen: HashSet<String> = HashSet::new();
    Ok(out
        .into_iter()
        .filter_map(|(sc, ws, s, boosted, rs)| {
            seen.insert(s).then(|| {
                let readings = rs
                    .into_iter()
                    .map(|r| match r {
                        PatternReadingRef::Lex(idx) => base.key_of(idx).iter().map(|id| syl_names[id as usize].clone()).collect(),
                        PatternReadingRef::Owned(v) => v,
                    })
                    .collect();
                ((sc, ws), boosted, readings)
            })
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
fn decode_segment_impl<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    tone3: Option<(&[crate::tone3::Pos], f64)>,
    mixed: Option<MixedEdges<'_, 'a>>,
    pattern: Option<(&crate::pattern::PatternIndex, &[crate::pattern::Unit])>,
    mut zhuyin_cache: Option<(&mut ZhuyinDecodeCache, u64)>,
) -> Result<Vec<(Scored<'a>, bool, Vec<PatternReadingRef>)>, Error> {
    let recur = recur.filter(|r| !r.is_empty());
    let boost = lex.boost_now();
    let base = &*lex.base;
    // New words are 2..=NEWWORD_MAX syllables and their reading may be no lexicon reading at all.
    let fresh_on = learn.filter(|ln| ln.learner.has_new_words());
    let max_l = if fresh_on.is_some() { base.max_len.max(NEWWORD_MAX) } else { base.max_len };
    let user = learn.and_then(|ln| Some((ln, ln.user?)));
    let max_l = user.map_or(max_l, |(_, u)| max_l.max(u.words.max_len()));
    let user_zhuyin = user.filter(|_| pattern.is_none());
    let cfg: Scoring = scoring.into();
    let lam = cfg.lam;
    let tri_on = lm.tri_table(cfg).is_some();
    let mut memo = TriMemo::default();
    let n = pattern.map_or(syls.len(), |(_, u)| u.len());
    let ids = if pattern.is_some() { Vec::new() } else { base.ids(syls) };
    let reading_active = lex.reading_active.load(std::sync::atomic::Ordering::Relaxed);
    let reading = lex.reading.as_ref().filter(|_| reading_active);
    let start_id = lex.model_id(lm, start);
    let start_prev = if start == "<s>" { start_id } else { None };
    let before_tail: String = {
        let t: Vec<char> = learn.map_or("", |l| l.before).chars().rev().take(crate::learn::MAX_CONTEXT).collect();
        t.into_iter().rev().collect()
    };
    let mut hyps: Vec<Vec<Hyp<'a>>> = (0..=n).map(|_| Vec::new()).collect();
    hyps[0].push(Hyp {
        score: 0.0,
        surface: String::new(),
        words: Vec::new(),
        word_pos: Vec::new(),
        word_readings: Vec::new(),
        prev: start_prev,
        last: start_id,
        ctx: lm.ctx_of(start_id),
        tri: lm.tri_of(cfg, start_prev, start_id, &mut memo),
        boosted: false,
    });

    // Lossless Zhuyin prefix DP cache: active only when pattern & mixed are absent.
    let use_zcache = pattern.is_none() && mixed.is_none() && zhuyin_cache.is_some();
    let mut reuse_k = 0usize;
    let mut zcache_open = use_zcache;
    if use_zcache {
        if let Some((cache, recur_gen)) = zhuyin_cache.as_mut() {
            let recur_gen = *recur_gen;
            let tag = ZhuyinCacheTag {
                capped_ptr: lex as *const CappedLexicon as usize,
                lex_ptr: Arc::as_ptr(&lex.base) as usize,
                lm_ptr: lm as *const Lm as usize,
                lam_bits: lam.to_bits(),
                profile: cfg.profile,
                start: start.to_string(),
                beam,
                demote,
                boost: boost.map(|(p, v)| (p.as_ptr() as usize, p.len(), v.to_bits())),
                reading_active,
                fuzzy,
                delta_sound_bits: delta_sound.to_bits(),
                recur: recur.map(|r| (r.len(), recur_gen)),
                tone3_delta_bits: tone3.map(|(_, d)| d.to_bits()),
                neutral_delta_bits: crate::tone3::neutral_delta().to_bits(),
                learn_present: learn.is_some(),
                learn_ptr: learn.map_or(0, |l| l.learner as *const Learner as usize),
                before_tail: before_tail.clone(),
                learn_today: learn.map_or(0, |l| l.today),
                learn_eps_bits: learn.map_or(0, |l| l.eps_global.to_bits()),
                learn_gen: learn.map_or(0, |l| l.learner.gen()),
                sinit: learn.map_or(Sinit::Off, |l| l.sinit),
                user: user.map_or((0, 0), |(_, u)| (u.words.gen(), u.score.to_bits())),
            };
            let cur_after = learn.and_then(|l| l.after);
            if cache.tag.as_ref() == Some(&tag) {
                let t3_slice = tone3.map(|(t, _)| t);
                let old_n = cache.syls.len();
                let mut k = 0usize;
                let lim = old_n.min(n);
                while k < lim {
                    let t3_k = t3_slice.and_then(|t| t.get(k).copied());
                    if cache.syls[k].0 == syls[k] && cache.syls[k].1 == t3_k {
                        k += 1;
                    } else {
                        break;
                    }
                }
                let after_same = cache.after.as_deref() == cur_after;
                let max_col = k.min(cache.cols.len()).min(cache.lookahead.len());
                let mut safe_k = 0usize;
                while safe_k < max_col {
                    let col = safe_k + 1;
                    let d = cache.lookahead[safe_k] as usize;
                    let ok = (0..d).all(|off| {
                        let p = col + off;
                        p < k || (p >= old_n && p >= n && after_same)
                    });
                    if ok {
                        safe_k = col;
                    } else {
                        break;
                    }
                }
                reuse_k = safe_k;
                // Only columns within `max_l` of the first recomputed column (or final column `n`) can ever be read.
                if reuse_k > 0 {
                    let start_col = if reuse_k == n { n } else { (reuse_k + 1).saturating_sub(max_l) }.max(1);
                    if start_col <= reuse_k {
                        let mut all_resolved = true;
                        let mut fresh_cache: HashMap<(usize, usize), Vec<(&'a str, f64)>> = HashMap::new();
                        'restore: for col_idx in start_col..=reuse_k {
                            let src_col = &cache.cols[col_idx - 1];
                            let mut dst = Vec::with_capacity(src_col.len());
                            for ch in src_col {
                                let mut words = Vec::with_capacity(ch.words.len());
                                let mut word_pos = Vec::with_capacity(ch.words.len());
                                for (wref, lp, delta, l, sound, sinit_mark) in &ch.words {
                                    match wref {
                                        CachedWordRef::Lex(pos) => {
                                            let w = lex.word_of(&lex.cent(*pos));
                                            words.push((w, *lp, *delta, *l, *sound, *sinit_mark, false));
                                            word_pos.push(Some(*pos));
                                        }
                                        CachedWordRef::Fresh { start, word } => {
                                            let Some(ln) = learn else {
                                                all_resolved = false;
                                                break 'restore;
                                            };
                                            let Some(span) = syls.get(*start..*start + *l) else {
                                                all_resolved = false;
                                                break 'restore;
                                            };
                                            let list = fresh_cache.entry((*start, *l)).or_insert_with(|| ln.learner.new_words(span, ln.today));
                                            let new = list.iter().map(|&(w, _)| w).find(|w| w == word);
                                            let Some(w) = new.or_else(|| ln.user?.words.words(span).find(|w| w == word)) else {
                                                all_resolved = false;
                                                break 'restore;
                                            };
                                            words.push((crate::WordBuf::Borrowed(w), *lp, *delta, *l, *sound, *sinit_mark, false));
                                            word_pos.push(None);
                                        }
                                    }
                                }
                                dst.push(Hyp {
                                    score: ch.score,
                                    surface: ch.surface.clone(),
                                    words,
                                    word_pos,
                                    word_readings: Vec::new(),
                                    prev: ch.prev,
                                    last: ch.last,
                                    ctx: ch.ctx,
                                    tri: ch.tri,
                                    boosted: ch.boosted,
                                });
                            }
                            hyps[col_idx] = dst;
                        }
                        if !all_resolved {
                            for slot in &mut hyps[1..=reuse_k] {
                                slot.clear();
                            }
                            reuse_k = 0;
                        }
                    }
                }
                cache.cols.truncate(reuse_k);
                cache.lookahead.truncate(reuse_k);
                cache.after = cur_after.map(str::to_string);
            } else {
                cache.clear();
                cache.tag = Some(tag);
                cache.after = cur_after.map(str::to_string);
            }
        }
    }
    #[cfg(test)]
    if learn.is_some_and(|l| l.sinit == Sinit::Lift) {
        LIFT_COLS_REUSED.with(|c| c.set(c.get() + reuse_k));
    }
    enum CandSlot {
        One(usize),
        Many(Vec<usize>),
    }
    impl CandSlot {
        #[inline]
        fn find(&self, cand: &[Hyp<'_>], tri_on: bool, start: &str, before: &str, word: &str) -> Option<usize> {
            let matches = |q: usize| {
                let ws = &cand[q].words;
                let w_last = ws.last().map_or("", |x| x.0.as_str());
                let w_before = if tri_on {
                    if ws.len() >= 2 { ws[ws.len() - 2].0.as_str() } else { start }
                } else {
                    ""
                };
                w_before == before && w_last == word
            };
            match self {
                Self::One(q) => matches(*q).then_some(*q),
                Self::Many(v) => v.iter().copied().find(|&q| matches(q)),
            }
        }
        #[inline]
        fn push(&mut self, q: usize) {
            match self {
                Self::One(p) => *self = Self::Many(vec![*p, q]),
                Self::Many(v) => v.push(q),
            }
        }
    }
    let mut scratch = String::new();
    for i in (reuse_k + 1)..=n {
        let mut col_lookahead: u8 = 0;
        let mut cand: Vec<Hyp<'a>> = Vec::new();
        // One path per (surface, before, last word): keyed by `surface` so lookups probe with `&str` (zero String alloc).
        let mut idx: HashMap<String, CandSlot> = HashMap::new();
        // Exact beam-th best score among distinct slots currently in `cand`: any score strictly `< floor` cannot enter top `beam`.
        // Disabled on columns with `mixed` edges so an ordinary hypothesis later replaced by a mixed edge preserves its first-seen slot order.
        let has_mixed_i = mixed.is_some_and(|m| m.0.iter().any(|e| e.0 == i));
        let mut top: Vec<(usize, f64)> = Vec::with_capacity(beam.min(64) + 1);
        let mut floor = f64::NEG_INFINITY;
        for l in 1..=max_l.min(i) {
            if pattern.is_some() && l > crate::pattern::MAX_PATTERN_LEN {
                continue;
            }
            if hyps[i - l].is_empty() {
                continue;
            }
            let t3 = tone3.and_then(|(t, d)| Some((t.get(i - l..i)?, d)));
            // The words of the user under the typed reading: those the lexicon has are lifted there (`lifted`, with whether that raises them), the
            // others are tried after its entries (`added`, with the flag of `User::tried`).
            let (mut lifted, mut added, mut user_best) = (Vec::new(), Vec::new(), None::<f64>);
            for (w, lp, past) in user_zhuyin.map_or_else(Vec::new, |(ln, u)| u.tried(ln.learner, &syls[i - l..i], ln.today)) {
                match lex.best_lp_with(&syls[i - l..i], w, tone3.is_some()) {
                    // Past the limit the lexicon's own rule finds it where it was picked.
                    Some(_) if past => continue,
                    Some(own) => lifted.push((w, lp, lp > own)),
                    None => added.push((w, lp, past)),
                }
                user_best = Some(user_best.map_or(lp, |b| b.max(lp)));
            }
            let sources = {
                crate::ph!(SOURCES);
                match pattern {
                    Some((index, units)) => lex.pattern_sources(index, &units[i - l..i], learn, demote),
                    None => lex.sources(&ids[i - l..i], &syls[i - l..i], fuzzy, delta_sound, t3),
                }
            };
            for src in sources {
                debug_assert!(pattern.is_none() || src.names.is_some(), "pattern sources must carry their lexicon reading");
                let found = src.range.clone();
                // A tolerant source is learned under its lexicon reading (docs/spec/decoder.md §6.2): a pick of its word was recorded there.
                let span = src.names.as_deref().unwrap_or_else(|| &syls[i - l..i]);
                // New words of this span the lexicon lacks under it (docs/spec/learning.md §8.4), tried after the lexicon's entries.
                let fresh: Vec<(&'a str, f64)> = match fresh_on {
                    Some(ln) if src.names.is_none() && !src.colloq && (NEWWORD_MIN..=NEWWORD_MAX).contains(&l) => ln
                        .learner
                        .new_words(span, ln.today)
                        .into_iter()
                        .filter(|(w, _)| found.is_none() || !base.has(span, w))
                        .filter(|(w, _)| !added.iter().any(|a| a.0 == *w))
                        .map(|(w, wt)| (w, newword_score(wt)))
                        .collect(),
                    _ => Vec::new(),
                };
                let typed = src.names.is_none();
                let added: &[(&'a str, f64, bool)] = if typed && !src.colloq { &added } else { &[] };
                let lifted: &[(&'a str, f64, bool)] = if typed { &lifted } else { &[] };
                if found.is_none() && fresh.is_empty() && added.is_empty() && src.user_words.is_empty() {
                    continue;
                }
                let learned = learn.filter(|ln| (found.is_some() || !added.is_empty() || !src.user_words.is_empty()) && ln.learner.has_reading(span));
                let range = found.clone().unwrap_or(0..0);
                let reading_best = if range.is_empty() { 0.0 } else { lex.cent(range.start).score };
                let best = src.span_best.map_or(reading_best, |sb| sb.max(reading_best));
                // A pick in some context goes above every word of the reading, so also above those of the user: else one of theirs could never be
                // picked away from.
                let eff_user_best = if typed { user_best } else { src.user_best };
                let best = match eff_user_best {
                    Some(u) if range.is_empty() => u,
                    Some(u) => best.max(u),
                    None => best,
                };
                let dl = if demote { lex.deltas_in(&range) } else { &[] };
                // Entries to try: the top PER_KEY, plus learned words ranked below it (`extra`: only
                // usable on a path whose context has a learned record for them). A tolerant source has its chosen words and no
                // extras (ponytail: a learned word ranked below its top PER_KEY is not reached through a tolerant reading);
                // pattern sources carry their learned extras in `src.extra_picked`.
                let per_key = if l == 1 { PER_KEY_SINGLE } else { PER_KEY };
                let mut entries: Vec<(usize, bool)> = match src.names {
                    None => range.clone().take(per_key).map(|p| (p, false)).collect(),
                    Some(_) => src
                        .picked
                        .iter()
                        .map(|&p| (p, false))
                        .chain(src.extra_picked.iter().map(|&p| (p, true)))
                        .collect(),
                };
                if !lifted.is_empty() {
                    let below = range.clone().skip(per_key).filter(|&p| lifted.iter().any(|x| lex.word_of(&lex.cent(p)) == x.0));
                    entries.extend(below.map(|p| (p, false)));
                }
                if let (Some(ln), None) = (learned, &src.names) {
                    let words = ln.learner.words_of(span);
                    let mut seen: HashSet<crate::WordBuf<'_>> = entries.iter().map(|&(p, _)| lex.word_of(&lex.cent(p))).collect();
                    for p in range.clone().skip(per_key) {
                        let w = lex.word_of(&lex.cent(p));
                        if words.binary_search(&w.as_str()).is_ok() && seen.insert(w) {
                            entries.push((p, true));
                        }
                    }
                }
                // Each hypothesis's learned hits depend only on its context key, not on the entry: look
                // them up once per hypothesis (shared by key) before trying the entries.
                let hits_of: Vec<usize>;
                // The flag: the key is a sentence-start key (`^>` plus the next syllable), where only rule 10 records of a single character exist.
                // The last: the records of the mid key (`^>` plus the next two syllables of the segment) and of the fine key (the next three, or two and `$`
                // when the segment ends the composition; docs/spec/learning.md §7.1) for a one-syllable span at sentence start; empty otherwise. Which layer a stretch uses
                // is the engine's job (`sinit_chars`); here either one is a rule 10 hit.
                let mut hits: Vec<(Level, Vec<(&str, f64)>, bool, Vec<(&str, f64)>)> = Vec::new();
                if let Some(ln) = learned {
                    let mut by_ctx: HashMap<String, usize> = HashMap::new();
                    // Sentence-start key: at sentence start the key also holds the syllable after the word.
                    let next = if pattern.is_some() { None } else { syls.get(i).map(String::as_str).or(ln.after) };
                    hits_of = hyps[i - l]
                        .iter()
                        .map(|h| {
                            let key = record_key(context_key(&format!("{before_tail}{}", h.surface)), next);
                            *by_ctx.entry(key).or_insert_with_key(|k| {
                                let (lv, ws) = ln.learner.lookup(k, span, ln.today);
                                let sentence_start = k.starts_with(NEXT_PREFIX);
                                if sentence_start {
                                    col_lookahead = col_lookahead.max(if l == 1 { 3 } else { 1 });
                                }
                                let (s1, s2, s3) = if pattern.is_some() {
                                    (None, None, None)
                                } else {
                                    // The third syllable is the segment's, or the one right of it when the segment ends there (`None`: the composition ends).
                                    let s3 = if i + 2 < syls.len() { syls.get(i + 2).map(String::as_str) } else { ln.after };
                                    (syls.get(i).map(String::as_str), syls.get(i + 1).map(String::as_str), s3)
                                };
                                let fine: Vec<_> = [mid_key(s1, s2), fine_key(s1, s2, s3)]
                                    .into_iter()
                                    .flatten()
                                    .filter(|_| sentence_start && l == 1)
                                    .map(|fk| ln.learner.lookup(&fk, span, ln.today))
                                    .filter(|(lv, _)| *lv == Level::Exact)
                                    .flat_map(|(_, ws)| ws)
                                    .collect();
                                hits.push((lv, ws, sentence_start, fine));
                                hits.len() - 1
                            })
                        })
                        .collect();
                } else {
                    hits_of = Vec::new();
                }
                // Lexicon entries (`Some(position)`), then the words of the user it lacks (both Zhuyin `added` and pattern `src.user_words`), then the new words (`None`: no demotion; the new words
                // have no learned boost either).
                let items = entries.into_iter().map(|(p, extra)| (p, extra, lex.cent(p))).map(|(p, extra, e)| (Some(p), extra, lex.word_of(&e), e.score, false));
                let added_zh = added.iter().map(|&(w, lp, past)| (None, past, crate::WordBuf::Borrowed(w), lp, true));
                let added_pat = src.user_words.iter().map(|(w, lp, past)| (None, *past, crate::WordBuf::from_str_owned(w.as_str()), *lp, true));
                let fresh = fresh.iter().map(|&(w, lp)| (None, false, crate::WordBuf::Borrowed(w), lp, false));
                let pat_reading_ref = if pattern.is_some() {
                    src.reading_idx
                        .map(PatternReadingRef::Lex)
                        .or_else(|| src.names.as_ref().map(|ns| PatternReadingRef::Owned(ns.clone())))
                } else {
                    None
                };
                for (p, extra, word, lp0, own) in items.chain(added_zh).chain(added_pat).chain(fresh) {
                    // A row of a word of the user that the lexicon has: no demotion, and the score of the user's words when that is higher.
                    let lift_zh = if lifted.is_empty() || p.is_none() { None } else { lifted.iter().find(|x| word == x.0).map(|x| (x.1, x.2)) };
                    let lift_pat = if src.user_lifted.is_empty() { None } else { p.and_then(|pos| src.user_lifted.iter().find(|x| x.0 == pos).map(|x| (x.1, x.2))) };
                    let lift = lift_zh.or(lift_pat);
                    let raised = lift.is_some_and(|x| x.1);
                    let lp0 = lift.filter(|x| x.1).map_or(lp0, |x| x.0);
                    let (wid, pb0) = (lex.model_id_at(lm, p, &word), pow10(lp0));
                    // Context recurrence (docs/spec/decoder.md §4.6): the pairs inside the word, once per word.
                    let (in_word, first) = recur.map_or((0, None), |r| (r.hits(&word), word.chars().next()));
                    // The tolerance penalty rides in the delta (subtracted from the word's term, kept in the path), so that
                    // `Engine::total_score` and the rerank job see the score the decoder used.
                    let demoted = p.and_then(|p| dl.iter().find(|&&(q, _)| q == p)).map_or(0.0, |x| x.1);
                    let delta = if lift.is_some() { demoted.min(0.0) } else { demoted } + src.pen;
                    // The word boost (docs/spec/decoder.md §4.8) rides in the delta as a negative part too, once per use of the entry: the entry is the one
                    // under its lexicon reading (`p`, the typed reading's or a tolerant source's), so a path that reaches a table row through a fuzzy,
                    // adjacent-key or sandhi reading gains it as well. A new word (`p` is `None`) and a colloquial row (another position) never do.
                    let delta = match (boost, p) {
                        (Some((pos, v)), Some(p)) if pos.binary_search(&p).is_ok() => delta - v,
                        _ => delta,
                    };
                    // A single-character word of a lexicon entry adds its reading term to the path score, so the beam prunes on it (docs/spec/decoder.md §5).
                    // The reading is the one the entry is under (`span`: the typed syllable, or a tolerant source's lexicon reading). A word learning
                    // lifted (`was_boosted`) does not take it: the term costs up to LAMBDA * CAP = 8 (and learning lift uses LEARN_EPS = 10.0), and a reading the user taught must stand.
                    let rd_term = match (reading, p, l) {
                        (Some(rd), Some(p), 1) => lex.term_at(rd, p, &span[0], &word),
                        _ => 0.0,
                    };
                    for (hi, h) in hyps[i - l].iter().enumerate() {
                        // A raised row uses `prob_learned` (like a learned row) so its lifted score survives Kneser-Ney substitution,
                        // while `Hyp::boosted` tracks ONLY actual learned boosts (`learned_boost`) so untaught lexicon user words
                        // never trip `learn_guard` (R2-P2-1).
                        let (mut lp, mut pb, mut learned_boost, mut sinit_mark) = (lp0, pb0, false, None);
                        if let Some(ln) = learned.filter(|_| p.is_some() || own) {
                            let (lv, ws, sentence_start, fine) = &hits[hits_of[hi]];
                            // Rule 10 (SINIT): a single character under a sentence-start key, the coarse or the fine one.
                            let rule10 = *sentence_start && is_single(&word);
                            let r10_hit = rule10 && (ws.iter().any(|(w, _)| *w == word) || fine.iter().any(|(w, _)| *w == word));
                            let eps = if *lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                            // eps 0 switches the level off, for `extra` entries too: `best + 0` would
                            // still lift a word to a tie with the top.
                            match ws.iter().find(|(w, _)| *w == word) {
                                // A rule 10 record is not looked at at all when `Sinit::Off`: the entry is scored as if it had no record.
                                _ if r10_hit && ln.sinit == Sinit::Off => {
                                    if extra {
                                        continue;
                                    }
                                }
                                // A job runs: only the way into the pool (docs/spec/learning.md §7.2), the preference is the job's.
                                _ if r10_hit && ln.sinit == Sinit::Lift => {
                                    if best > lp {
                                        lp = best;
                                        pb = pow10(lp);
                                    }
                                    sinit_mark = Some((lp0, 0.0));
                                }
                                Some(&(_, w)) if eps > 0.0 => {
                                    let boosted = best + eps * (w / (w + 1.0));
                                    if boosted > lp {
                                        lp = boosted;
                                        pb = pow10(lp);
                                        learned_boost = true;
                                    }
                                }
                                _ if extra => continue,
                                _ => {}
                            }
                        } else if extra {
                            continue;
                        }
                        let prob_boosted = raised || learned_boost;
                        // docs/spec/decoder.md §3.3 (the learned-boost exception): a boosted entry skips the Kneser-Ney substitution (its boosted pb would be replaced
                        // by N'/sum(N') and the boost would shrink to the (1 - lam) * lp part); every other entry is scored as before.
                        let prob = if prob_boosted { lm.prob_learned(h.ctx, wid, pb) } else { lm.prob_tri(cfg, h.tri, h.ctx, wid, pb) };
                        let term = decode_word_term(lam, prob, lp);
                        // A lifted word: what the lift added to its term, against the same word unlifted (lp0 and the probability from its pb), the
                        // only thing that separates the path's score from its `Sinit::Off` score.
                        if let Some(m) = sinit_mark.as_mut() {
                            if lp > lp0 {
                                m.1 = term - decode_word_term(lam, lm.prob_tri(cfg, h.tri, h.ctx, wid, pb0), lp0);
                            }
                        }
                        // The reading term (R1) rides on every path of every `Sinit` mode, a lifted word included (`prob_boosted` is set only by a learned/user boost):
                        // it is the same in the lifted and the unlifted score, so the marker's gain above is the whole difference.
                        // The recurrence gain rides in the delta as a negative part, like the tolerance penalty above (`Engine::total_score` and the rerank
                        // job read the delta), so the path score, `total_score` and the pool's n-gram scores all hold it. Pairs inside the word and
                        // across the boundary with the hypothesis's text (none for the first word of the segment).
                        let delta = match (recur, first, h.surface.chars().next_back()) {
                            (Some(r), Some(f), Some(l)) => delta - RECUR_BETA * (in_word + usize::from(r.pairs.contains(&(l, f)))) as f64,
                            (Some(_), ..) => delta - RECUR_BETA * in_word as f64,
                            _ => delta,
                        };
                        let sc = h.score + (term - delta) + if prob_boosted { 0.0 } else { rd_term };
                        if beam > 0 && !has_mixed_i && sc < floor {
                            continue;
                        }
                        let before = if tri_on { h.words.last().map_or(start, |w| w.0.as_str()) } else { "" };
                        scratch.clear();
                        scratch.push_str(&h.surface);
                        scratch.push_str(&word);
                        let found = idx.get(scratch.as_str()).and_then(|s| s.find(&cand, tri_on, start, before, &word));
                        match found {
                            Some(q) if !(sc > cand[q].score) => {}
                            found => {
                                let mut words = h.words.clone();
                                words.push((word.clone(), lp, delta, l, src.sound, sinit_mark, false));
                                let word_pos = if zcache_open {
                                    let mut wp = h.word_pos.clone();
                                    wp.push(p);
                                    wp
                                } else {
                                    Vec::new()
                                };
                                let word_readings = if let Some(ref r_ref) = pat_reading_ref {
                                    let mut wr = h.word_readings.clone();
                                    wr.push(r_ref.clone());
                                    wr
                                } else {
                                    Vec::new()
                                };
                                let surface = scratch.clone();
                                let slot_idx = match found {
                                    Some(q) => q,
                                    None => {
                                        let q = cand.len();
                                        match idx.get_mut(scratch.as_str()) {
                                            Some(slot) => slot.push(q),
                                            None => {
                                                idx.insert(surface.clone(), CandSlot::One(q));
                                            }
                                        }
                                        q
                                    }
                                };
                                let nh = Hyp { score: sc, surface, words, word_pos, word_readings, prev: h.last, last: wid, ctx: lm.ctx_of(None), tri: None, boosted: h.boosted || learned_boost };
                                match found {
                                    Some(q) => cand[q] = nh,
                                    None => cand.push(nh),
                                }
                                if beam > 0 && !has_mixed_i {
                                    if let Some(slot) = top.iter_mut().find(|(q, _)| *q == slot_idx) {
                                        slot.1 = sc;
                                        if top.len() == beam {
                                            floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                        }
                                    } else if top.len() < beam {
                                        top.push((slot_idx, sc));
                                        if top.len() == beam {
                                            floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                        }
                                    } else if let Some((min_pos, &(_, min_sc))) = top.iter().enumerate().min_by(|a, b| a.1.1.total_cmp(&b.1.1)) {
                                        if sc > min_sc {
                                            top[min_pos] = (slot_idx, sc);
                                            floor = top.iter().map(|&(_, s)| s).fold(f64::INFINITY, f64::min);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // docs/spec/decoder.md §4.7: the edge of a mixed word whose Han part covers the first `i` syllables. It leaves the start state and scores the best
        // ordinary path over those syllables (no path that took a shorter edge) plus the bonus; nothing else is added to it. The next word sees the Han part
        // as the last word (unknown to the model unless it is one model word) and the start word before it. It has the merge key of the same word reached
        // the ordinary way and, scoring higher, takes its place.
        for &(_, han) in mixed.iter().flat_map(|m| m.0).filter(|e| e.0 == i) {
            let Some(s) = cand.iter().filter(|h| !h.words[0].6).map(|h| h.score).max_by(f64::total_cmp) else { continue };
            let sc = s + mixed.map_or(0.0, |m| m.1);
            let nh = Hyp { score: sc, surface: han.to_string(), words: vec![(crate::WordBuf::Borrowed(han), sc, 0.0, i, false, None, true)], word_pos: Vec::new(), word_readings: Vec::new(), prev: start_id, last: lex.model_id(lm, han), ctx: lm.ctx_of(None), tri: None, boosted: false };
            match idx.get(han).and_then(|s| s.find(&cand, tri_on, start, if tri_on { start } else { "" }, han)) {
                Some(q) => cand[q] = nh,
                None => cand.push(nh),
            }
        }
        cand.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        cand.truncate(beam);
        for h in &mut cand {
            h.ctx = lm.ctx_of(h.last);
            h.tri = lm.tri_of(cfg, h.prev, h.last, &mut memo);
        }
        if zcache_open {
            if let Some((cache, _)) = zhuyin_cache.as_mut() {
                let all_trackable = cand.iter().all(|h| h.word_pos.len() == h.words.len());
                if all_trackable {
                    let cached_col: Vec<CachedZhuyinHyp> = cand
                        .iter()
                        .map(|h| {
                            let mut start = 0usize;
                            let words = h
                                .words
                                .iter()
                                .zip(h.word_pos.iter())
                                .map(|((w, lp, delta, l, sound, sinit_mark, _), pos)| {
                                    let wref = match *pos {
                                        Some(p) => CachedWordRef::Lex(p),
                                        None => CachedWordRef::Fresh { start, word: w.to_string() },
                                    };
                                    start += *l;
                                    (wref, *lp, *delta, *l, *sound, *sinit_mark)
                                })
                                .collect();
                            CachedZhuyinHyp {
                                score: h.score,
                                surface: h.surface.clone(),
                                words,
                                prev: h.prev,
                                last: h.last,
                                ctx: h.ctx,
                                tri: h.tri,
                                boosted: h.boosted,
                            }
                        })
                        .collect();
                    cache.cols.push(cached_col);
                    cache.lookahead.push(col_lookahead);
                } else {
                    zcache_open = false;
                }
            }
        }
        hyps[i] = cand;
    }
    if use_zcache {
        if let Some((cache, _)) = zhuyin_cache.as_mut() {
            let t3_slice = tone3.map(|(t, _)| t);
            cache.syls.clear();
            cache.syls.extend(syls.iter().enumerate().map(|(j, s)| (s.clone(), t3_slice.and_then(|t| t.get(j).copied()))));
        }
    }
    let last = std::mem::take(&mut hyps[n]);
    let closing = match end {
        End::Eos => None,
        End::Next { word, lp, delta } => Some((lex.model_id(lm, word), pow10(lp), lp, delta)),
    };
    let has_mixed = mixed.is_some_and(|m| !m.0.is_empty());
    let mut out: Vec<(f64, Vec<DecodedWord<'a>>, String, bool, Vec<PatternReadingRef>)> = last
        .into_iter()
        .map(|h| {
            // (b') a one-word segment from an unknown start closes without the table.
            let tri = if start != "<s>" && h.words.len() == 1 { None } else { h.tri };
            let term = match closing {
                // An open segment with mixed-word edges behind an English token keeps the pre-S1_UF `0.5` EOS weight
                // so `EOS_SCALE = 1.75` does not over-penalize mid-sentence function-word followers (`T恤是`, `C位要`, `A型是`)
                // while preserving genuine sentence-final cues (`C位了`, `T恤是的`).
                None => {
                    let p = lm.prob_tri(cfg, tri, h.ctx, Some(1), lm.p_eos);
                    if has_mixed { 0.5 * p.max(1e-300).log10() } else { decode_eos_term(lam, p) }
                }
                Some((wid, pb, lp, delta)) => decode_word_term(lam, lm.prob_tri(cfg, tri, h.ctx, wid, pb), lp) - delta,
            };
            (h.score + term, h.words, h.surface, h.boosted, h.word_readings)
        })
        .collect();
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // The n-best has distinct surfaces: keep each surface's best path (docs/spec/decoder.md §4.4).
    let mut seen: HashSet<String> = HashSet::new();
    Ok(out.into_iter().filter_map(|(sc, ws, s, boosted, wr)| seen.insert(s).then_some(((sc, ws), boosted, wr))).collect())
}

/// docs/spec/decoder.md §4.3: the word that conditions the first word of a composition with no fixed word on its left.
/// `left` is the stored context (`context_key` result, at most 2 Han characters, "" for none). Tries
/// the whole of `left`, then its last character; the first one with bigram history in the model wins.
/// None: `<s>`. A word without history still has a class (S2k), so it could condition through the class
/// term; it is not used, because S2k phase one was measured with this rule (a change is a new experiment).
pub fn history<'a>(left: &'a str, lm: &Lm) -> &'a str {
    let last = left.char_indices().next_back().map_or(0, |(i, _)| i);
    [left, &left[last..]]
        .into_iter()
        .find(|w| !w.is_empty() && lm.ctx_of(lm.word_id(w)).idx.is_some())
        .unwrap_or("<s>")
}

/// lm.decode: whole sentence, beam `beam` (the reference uses `BEAM_S1`).
pub fn decode(
    lex: &CappedLexicon,
    syls: &[String],
    lm: &Lm,
    profile: Profile,
    beam: usize,
) -> Result<Vec<(f64, Vec<String>)>, Error> {
    decode_from(lex, syls, lm, profile, beam, "<s>", true)
}

/// `decode` with the first word conditioned on `start` (lm.py `decode(..., start=)`) and the demotion
/// table on or off (`demote`).
pub fn decode_from(
    lex: &CappedLexicon,
    syls: &[String],
    lm: &Lm,
    profile: Profile,
    beam: usize,
    start: &str,
    demote: bool,
) -> Result<Vec<(f64, Vec<String>)>, Error> {
    Ok(decode_from_fuzzy_scored(lex, syls, lm, profile, beam, start, demote, 0, crate::fuzzy::DELTA_SOUND, None, None)?
        .into_iter()
        .map(|(s, ws)| (s, ws.into_iter().map(|(w, ..)| w.to_string()).collect()))
        .collect())
}

/// `decode_from` with the fuzzy flags of `decode_segment_fuzzy` (the evaluation CLI's `--fuzzy`) and its fuzzy-sound penalty `delta_sound`
/// (the CLI's evaluation-only `--fuzzy-delta-sound`; `fuzzy::DELTA_SOUND` by default), and the paths as the decoder has them, fuzzy-word
/// markers included (what `rerank_pool` reads). `tone3`: the position table of `syls` (`tone3::positions`) and the sandhi penalty (`tone3::DELTA_TONE3`
/// unless the CLI's evaluation-only option changes it), `None` for the switch off (docs/spec/decoder.md §6.6).
#[allow(clippy::too_many_arguments)]
pub fn decode_from_fuzzy_scored<'a>(
    lex: &'a CappedLexicon,
    syls: &[String],
    lm: &Lm,
    profile: Profile,
    beam: usize,
    start: &str,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    tone3: Option<(&[crate::tone3::Pos], f64)>,
) -> Result<Vec<Scored<'a>>, Error> {
    decode_segment_fuzzy(lex, syls, lm, lm.scoring(profile), start, End::Eos, beam, None, demote, fuzzy, delta_sound, recur, tone3, None)
}

/// One word of a decoded toneless Flypy path: standard `DecodedWord<'a>` metadata paired with
/// the toned lexicon reading under which it was decoded (for learning, forgetting, and reading score).
pub type DecodedTonelessWord<'a> = (DecodedWord<'a>, Vec<String>);

/// A decoded toneless Flypy path: total score and its words with toned readings.
pub type ScoredToneless<'a> = (f64, Vec<DecodedTonelessWord<'a>>);

/// Drops per-word readings so a toneless n-best list can pass directly into `rerank_pool` and `rerank`.
pub fn toneless_to_scored<'a>(paths: &[ScoredToneless<'a>]) -> Vec<Scored<'a>> {
    paths.iter().map(|(sc, ws)| (*sc, ws.iter().map(|(w, _)| w.clone()).collect())).collect()
}

/// Where the word of a path can be read again, by its position there. A list of the user keeps its positions as long as its version is the same.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
enum WordFrom {
    Lexicon(usize),
    User(usize),
    /// Learned by the engine, or a mixed word: a path with one is not kept for the next key.
    Elsewhere,
}

struct TonelessHyp<'a> {
    score: f64,
    surface: String,
    words: Vec<(DecodedWord<'a>, WordFrom, Arc<[String]>)>,
    prev: Option<u32>,
    last: Option<u32>,
    ctx: Ctx,
    tri: Option<TriCtx>,
}

struct TonelessItem<'a> {
    pos: Option<usize>,
    extra: bool,
    pen: f64,
    sound: bool,
    /// A word of the user, by its position in their list. In the lexicon (`pos`) or not, such a word is not demoted, and picking it counts.
    user: Option<usize>,
    /// `lp0` is above the score of the lexicon's row (`None` in `pos`: never).
    raised: bool,
    word: crate::WordBuf<'a>,
    lp0: f64,
    best: f64,
    r_span: Arc<[String]>,
    range: std::ops::Range<usize>,
}

impl TonelessItem<'_> {
    /// What the demotion table takes from its row, for a word of the user nothing.
    fn demoted(&self, dl: &[(usize, f64)]) -> f64 {
        let d = self.pos.and_then(|q| dl.iter().find(|&&(x, _)| x == q)).map_or(0.0, |x| x.1);
        if self.user.is_some() { d.min(0.0) } else { d }
    }
}

#[allow(clippy::too_many_arguments)]
fn toneless_span_items<'a, 'f>(
    lex: &'a CappedLexicon,
    combos: Vec<Vec<u32>>,
    span_segs: &[crate::flypy::FlySeg],
    l: usize,
    learn: Option<&Learner>,
    fresh_entries: &[(&[String], &'f str, f64)],
    mine: &[Typed<'f>],
    fuzzy: u32,
    delta_sound: f64,
    colloq: bool,
    cap_exact: Option<usize>,
) -> Vec<TonelessItem<'f>>
where
    'a: 'f,
{
    let base = &*lex.base;
    let tl = base.toneless();
    let sound_mask = fuzzy & crate::fuzzy::FUZZY_SOUND;
    let mut out: Vec<TonelessItem<'f>> = Vec::new();
    let mut exact_words: HashSet<crate::WordBuf<'f>> = HashSet::new();
    // The words of the user that were typed: those the lexicon has under the same tones are lifted there (with whether that raises them), the others
    // are items of their own. As in the Zhuyin decoder.
    let (mut lifted, mut added) = (Vec::new(), Vec::new());
    for t in mine {
        match lex.best_lp_with(t.reading, t.word, colloq) {
            // Past the limit the lexicon's own rule finds it where it was picked.
            Some(_) if t.past => {}
            Some(own) => lifted.push((t, t.score > own)),
            None => added.push(t),
        }
    }
    let sounds = |r: &[String], combo: &[u32]| r.iter().zip(combo).all(|(s, &b)| tl.body_id(crate::flypy::strip_tone(s)) == Some(b));
    // A pick in some context goes above every word it was picked from, which without tones are those of all readings that sound the same.
    let user_best = |combo: &[u32]| lifted.iter().map(|x| x.0).chain(added.iter().copied()).filter(|t| sounds(t.reading, combo)).map(|t| t.score).reduce(f64::max);
    let lift = |word: &str, r: &[String]| lifted.iter().find(|x| x.0.word == word && x.0.reading == r);
    let mut bests: Vec<f64> = Vec::new();

    for combo in &combos {
        let sids = tl.find_exact(combo);
        let mut best = f64::NEG_INFINITY;
        let mut any_non_colloq = false;
        let mut raw_exact: Vec<(usize, Arc<[String]>, std::ops::Range<usize>, bool)> = Vec::new();

        for &sid in sids {
            if sid.is_colloq() && !colloq {
                continue;
            }
            let (r_span, range) = if sid.is_colloq() {
                base.colloq_entry(sid.id())
            } else {
                (base.reading_key_names(sid.id()), base.range(sid.id()))
            };
            if !range.is_empty() && !sid.is_colloq() {
                best = best.max(lex.cent(range.start).score);
                any_non_colloq = true;
            }
            raw_exact.push((sid.id(), r_span.into(), range, sid.is_colloq()));
        }
        if !any_non_colloq {
            best = raw_exact
                .iter()
                .filter_map(|(_, _, r, _)| (!r.is_empty()).then(|| lex.cent(r.start).score))
                .max_by(f64::total_cmp)
                .unwrap_or(0.0);
        }
        best = match user_best(combo) {
            Some(u) if raw_exact.is_empty() => u,
            Some(u) => best.max(u),
            None => best,
        };
        bests.push(best);

        let per_key = if l == 1 { PER_KEY_SINGLE } else { PER_KEY };
        let mut pooled: Vec<(usize, f64, Arc<[String]>, std::ops::Range<usize>, bool)> = Vec::new();
        for (_, r_span, range, is_colloq) in &raw_exact {
            if *is_colloq {
                continue;
            }
            let r_iter = if cap_exact.is_some() { range.clone().take(per_key) } else { range.clone().take(usize::MAX) };
            for p in r_iter {
                pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), false));
            }
        }
        pooled.sort_by(|a, b| b.1.total_cmp(&a.1));
        if let Some(cap) = cap_exact {
            pooled.truncate(cap);
        }
        for (_, r_span, range, is_colloq) in &raw_exact {
            if !*is_colloq {
                continue;
            }
            for p in range.clone().take(PER_KEY) {
                pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), true));
            }
        }
        // The ones below the limits.
        for (_, r_span, range, is_colloq) in raw_exact.iter().filter(|x| lifted.iter().any(|t| t.0.reading == &*x.1)) {
            for p in range.clone().filter(|&p| lift(&lex.word_of(&lex.cent(p)), r_span).is_some()) {
                if !pooled.iter().any(|x| x.0 == p) {
                    pooled.push((p, lex.cent(p).score, r_span.clone(), range.clone(), *is_colloq));
                }
            }
        }

        let mut seen_pair: HashSet<(crate::WordBuf<'f>, Arc<[String]>)> = HashSet::new();
        for (p, lp0, r_span, range, is_colloq) in pooled {
            let word = lex.word_of(&lex.cent(p));
            if seen_pair.insert((word.clone(), r_span.clone())) {
                if !is_colloq {
                    exact_words.insert(word.clone());
                }
                let lift = lift(&word, &r_span);
                out.push(TonelessItem {
                    pos: Some(p),
                    extra: false,
                    pen: 0.0,
                    sound: false,
                    user: lift.map(|x| x.0.at),
                    raised: lift.is_some_and(|x| x.1),
                    word,
                    lp0: lift.filter(|x| x.1).map_or(lp0, |x| x.0.score),
                    best,
                    r_span,
                    range,
                });
            }
        }

        if let Some(ln) = learn {
            for (_, r_span, range, is_colloq) in &raw_exact {
                if *is_colloq || !ln.has_reading(r_span) {
                    continue;
                }
                let words = ln.words_of(r_span);
                for p in range.clone() {
                    let e = lex.cent(p);
                    let w = lex.word_of(&e);
                    if words.binary_search(&w.as_str()).is_ok() && seen_pair.insert((w.clone(), r_span.clone())) {
                        exact_words.insert(w.clone());
                        out.push(TonelessItem {
                            pos: Some(p),
                            extra: true,
                            pen: 0.0,
                            sound: false,
                            user: None,
                            raised: false,
                            word: w,
                            lp0: e.score,
                            best,
                            r_span: r_span.clone(),
                            range: range.clone(),
                        });
                    }
                }
            }
        }
    }

    for &t in &added {
        let of_combo = combos.iter().zip(&bests).find(|(c, _)| sounds(t.reading, c)).map(|(_, &b)| b);
        // No word of the lexicon sounds like it: `combos` can lack such a one.
        let best = of_combo.or_else(|| user_best(&tl.reading_bodies(t.reading)?)).unwrap_or(t.score);
        out.push(TonelessItem {
            pos: None,
            extra: t.past,
            pen: 0.0,
            sound: false,
            user: Some(t.at),
            raised: false,
            word: crate::WordBuf::Borrowed(t.word),
            lp0: t.score,
            best,
            r_span: t.reading.into(),
            range: 0..0,
        });
    }

    // Of words that are as strong, the user's go first, the one added last before the others.
    if !mine.is_empty() {
        out.sort_by_key(|i| std::cmp::Reverse(i.user));
    }

    if (NEWWORD_MIN..=NEWWORD_MAX).contains(&l) {
        for &(reading, word, wt) in fresh_entries {
            if crate::flypy::reading_matches_segs(reading, span_segs) && !base.has_with(reading, word, colloq) {
                out.push(TonelessItem {
                    pos: None,
                    extra: false,
                    pen: 0.0,
                    sound: false,
                    user: None,
                    raised: false,
                    word: crate::WordBuf::Borrowed(word),
                    lp0: newword_score(wt),
                    best: 0.0,
                    r_span: reading.into(),
                    range: 0..0,
                });
            }
        }
    }

    if sound_mask != 0 {
        let mut f_best: HashMap<crate::WordBuf<'f>, (usize, f64, Arc<[String]>, std::ops::Range<usize>)> = HashMap::new();
        for fcombo in tl.span_fuzzy_indexed(span_segs, sound_mask) {
            for &sid in tl.find_exact(&fcombo) {
                if sid.is_colloq() {
                    continue;
                }
                let (r_span, range): (Arc<[String]>, _) = (base.reading_key_names(sid.id()).into(), base.range(sid.id()));
                let r_iter = match cap_exact {
                    Some(_) => range.clone().take(PER_KEY),
                    None => range.clone().take(usize::MAX),
                };
                for p in r_iter {
                    let e = lex.cent(p);
                    let w = lex.word_of(&e);
                    if exact_words.contains(w.as_str()) {
                        continue;
                    }
                    let lp0 = e.score;
                    let replace = f_best.get(w.as_str()).is_none_or(|e| lp0 > e.1);
                    if replace {
                        f_best.insert(w, (p, lp0, r_span.clone(), range.clone()));
                    }
                }
            }
        }
        let mut fuzzy_list: Vec<_> = f_best.into_iter().collect();
        fuzzy_list.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1).then_with(|| a.0.cmp(&b.0)));
        if let Some(cap) = cap_exact {
            fuzzy_list.truncate(cap);
        }
        for (word, (p, lp0, r_span, range)) in fuzzy_list {
            let r_best = if range.is_empty() { 0.0 } else { lex.cent(range.start).score };
            out.push(TonelessItem {
                pos: Some(p),
                extra: false,
                pen: delta_sound,
                sound: true,
                user: None,
                raised: false,
                word,
                lp0,
                best: r_best,
                r_span,
                range,
            });
        }
    }
    out
}

pub(crate) fn flypy_sstart_layer(
    rest: &str,
    segs_after: &[crate::flypy::FlySeg],
    after: Option<&str>,
) -> Option<SinitLayer> {
    let parts: Vec<&str> = rest.split(crate::learn::FINE_SEP).collect();
    let match_part = |idx: usize, p: &str| -> bool {
        if let Some(seg) = segs_after.get(idx) {
            seg.bodies().contains(&crate::flypy::strip_tone(p))
        } else if idx == segs_after.len() {
            match (after, p) {
                (None, "$") => true,
                (Some(a), p) => a == p,
                _ => false,
            }
        } else {
            false
        }
    };
    match parts.as_slice() {
        [s1] if match_part(0, s1) => Some(SinitLayer::Coarse),
        [s1, s2] if match_part(0, s1) && match_part(1, s2) => Some(SinitLayer::Mid),
        [s1, s2, s3] if match_part(0, s1) && match_part(1, s2) && match_part(2, s3) => Some(SinitLayer::Fine),
        _ => None,
    }
}

/// Composition-scoped prefix DP cache for toneless Double Pinyin (`decode_segment_toneless`).
/// Holds user input/candidate strings: never derives `Debug` (R2).
#[derive(PartialEq, Eq)]
struct TonelessCacheTag {
    capped_ptr: usize,
    lex_ptr: usize,
    lm_ptr: usize,
    scheme_gen: u64,
    lam_bits: u64,
    profile: Option<Profile>,
    start: String,
    beam: usize,
    demote: bool,
    boost: Option<(usize, usize, u64)>,
    reading_active: bool,
    fuzzy: u32,
    delta_sound_bits: u64,
    recur: Option<(usize, u64)>,
    colloq: bool,
    learn_present: bool,
    before_tail: String,
    learn_today: i64,
    learn_eps_bits: u64,
    learn_gen: u64,
    sinit: Sinit,
    /// Version and score of the words of the user, 0 without one.
    user: (u64, u64),
}

/// `(word, lp, delta, syllables, sound, sinit_mark, reading)`
type CachedTonelessWord = (WordFrom, f64, f64, usize, bool, Option<(f64, f64)>, Arc<[String]>);

struct CachedTonelessHyp {
    score: f64,
    surface: String,
    words: Vec<CachedTonelessWord>,
    prev: Option<u32>,
    last: Option<u32>,
    ctx: Ctx,
    tri: Option<TriCtx>,
}

#[derive(Default)]
pub(crate) struct TonelessDecodeCache {
    tag: Option<TonelessCacheTag>,
    after: Option<String>,
    /// Full `FlySeg` sequence from the last cached decode (`len == old_n >= cols.len()`).
    segs: Vec<crate::flypy::FlySeg>,
    /// Cached DP columns `1..=cols.len()` (index `c` holds column `c + 1`).
    cols: Vec<Vec<CachedTonelessHyp>>,
    /// Per-column lookahead depth (`0` or `3`) into `segs[col..]` / `after` when sentence-start learning ran.
    lookahead: Vec<u8>,
}

impl TonelessDecodeCache {
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.cols.iter().map(Vec::len).sum()
    }

    pub(crate) fn clear(&mut self) {
        self.tag = None;
        self.after = None;
        self.segs.clear();
        self.cols.clear();
        self.lookahead.clear();
    }
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.cols.is_empty()
    }
}

/// Sentence / segment LM beam decoder for toneless Double Pinyin (`segs` must be complete `Full` segments).
/// Mirrors `decode_segment_fuzzy`: `Demote`, `WordBoost`, `ReadingDecode`, `RecurGrams`, `Sinit`, `FUZZY_SOUND` (bits 0..=3),
/// `colloq`, and `Learner` (across any toned reading of a toneless span).
#[allow(clippy::too_many_arguments)]
pub fn decode_segment_toneless<'a>(
    lex: &'a CappedLexicon,
    segs: &[crate::flypy::FlySeg],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    colloq: bool,
    mixed: Option<TonelessMixedEdges<'_, 'a>>,
) -> Result<Vec<ScoredToneless<'a>>, Error> {
    decode_segment_toneless_impl(lex, segs, lm, scoring, start, end, beam, learn, demote, fuzzy, delta_sound, recur, colloq, mixed, None)
}

/// Lossless composition-cached equivalent of `decode_segment_toneless`: reuses DP prefix columns across
/// incremental keystrokes (including odd-key no-op refreshes and `NoPath` prefix retries) and returns
/// bit-for-bit identical scores, paths, and readings.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_segment_toneless_cached<'a>(
    lex: &'a CappedLexicon,
    segs: &[crate::flypy::FlySeg],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    recur_gen: u64,
    scheme_gen: u64,
    colloq: bool,
    mixed: Option<TonelessMixedEdges<'_, 'a>>,
    cache: &mut TonelessDecodeCache,
) -> Result<Vec<ScoredToneless<'a>>, Error> {
    decode_segment_toneless_impl(
        lex,
        segs,
        lm,
        scoring,
        start,
        end,
        beam,
        learn,
        demote,
        fuzzy,
        delta_sound,
        recur,
        colloq,
        mixed,
        Some((cache, recur_gen, scheme_gen)),
    )
}

/// A word some paths of a column end in: one per item, however many paths there are. Holds candidate strings: never derives `Debug` (R2), like the two below.
struct TonelessWord<'a> {
    word: crate::WordBuf<'a>,
    wid: Option<u32>,
    from: WordFrom,
    l: usize,
    sound: bool,
    mixed: bool,
    reading: Arc<[String]>,
}

/// One path of a column: which path it continues (`parent`, a place in the column `l` syllables back) and its last word (a place in `TonelessColumn::words`).
struct TonelessStep {
    score: f64,
    lp: f64,
    delta: f64,
    sinit_mark: Option<(f64, f64)>,
    parent: u32,
    word: u32,
}

/// The paths into column `at`, in the order their merge keys were first seen, which decides between equal scores. There can be thousands and `beam` stay, so
/// only those become `TonelessHyp`s, each with its own copy of the text, the words and the readings. A path with a low score is not dropped earlier: its
/// key would lose its place in the order.
struct TonelessColumn<'a> {
    at: usize,
    steps: Vec<TonelessStep>,
    words: Vec<TonelessWord<'a>>,
}

impl<'a> TonelessColumn<'a> {
    fn word(&self, q: usize) -> &TonelessWord<'a> {
        &self.words[self.steps[q].word as usize]
    }
    fn parent<'h>(&self, hyps: &'h [Vec<TonelessHyp<'a>>], q: usize) -> &'h TonelessHyp<'a> {
        &hyps[self.at - self.word(q).l][self.steps[q].parent as usize]
    }
    /// Does path `q` start with a mixed word?
    fn starts_mixed(&self, hyps: &[Vec<TonelessHyp<'a>>], q: usize) -> bool {
        self.parent(hyps, q).words.first().map_or(self.word(q).mixed, |w| w.0 .6)
    }
    /// The `beam` best paths, best first.
    fn best(&self, hyps: &[Vec<TonelessHyp<'a>>], beam: usize, lm: &Lm, cfg: Scoring, memo: &mut TriMemo) -> Vec<TonelessHyp<'a>> {
        let mut order: Vec<usize> = (0..self.steps.len()).collect();
        // `total_cmp`, so that a score that is no number cannot make the order inconsistent, which `sort_by` may answer with a panic. For all others it is the
        // order of `<`: the two differ only between 0.0 and -0.0, and a path's score is never -0.0 (it is a sum that starts at 0.0).
        order.sort_by(|&a, &b| self.steps[b].score.total_cmp(&self.steps[a].score));
        order.truncate(beam);
        order
            .into_iter()
            .map(|q| {
                let (s, w, parent) = (&self.steps[q], self.word(q), self.parent(hyps, q));
                let mut words = Vec::with_capacity(parent.words.len() + 1);
                words.extend_from_slice(&parent.words);
                words.push(((w.word.clone(), s.lp, s.delta, w.l, w.sound, s.sinit_mark, w.mixed), w.from, Arc::clone(&w.reading)));
                TonelessHyp {
                    score: s.score,
                    surface: [&parent.surface, w.word.as_str()].concat(),
                    words,
                    prev: parent.last,
                    last: w.wid,
                    ctx: lm.ctx_of(w.wid),
                    tri: lm.tri_of(cfg, parent.last, w.wid, memo),
                }
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_segment_toneless_impl<'a>(
    lex: &'a CappedLexicon,
    segs: &[crate::flypy::FlySeg],
    lm: &Lm,
    scoring: impl Into<Scoring>,
    start: &str,
    end: End<'_>,
    beam: usize,
    learn: Option<&Learn<'a>>,
    demote: bool,
    fuzzy: u32,
    delta_sound: f64,
    recur: Option<&RecurGrams>,
    colloq: bool,
    mixed: Option<TonelessMixedEdges<'_, 'a>>,
    mut toneless_cache: Option<(&mut TonelessDecodeCache, u64, u64)>,
) -> Result<Vec<ScoredToneless<'a>>, Error> {
    let recur = recur.filter(|r| !r.is_empty());
    let boost = lex.boost_now();
    let base = &*lex.base;
    let tl = base.toneless();
    let fresh_on = learn.filter(|ln| ln.learner.has_new_words());
    let fresh_entries: Vec<(&[String], &str, f64)> = fresh_on.map(|ln| ln.learner.new_word_entries(ln.today, true)).unwrap_or_default();
    let base_max = tl.max_len(colloq);
    let max_l = if fresh_on.is_some() { base_max.max(NEWWORD_MAX) } else { base_max };
    let user = learn.and_then(|ln| Some(Toneless { user: ln.user?, learner: ln.learner, today: ln.today }));
    let max_l = user.map_or(max_l, |u| max_l.max(u.user.words.max_len()));
    let cfg: Scoring = scoring.into();
    let lam = cfg.lam;
    let tri_on = lm.tri_table(cfg).is_some();
    let mut memo = TriMemo::default();
    let n = segs.len();
    let reading_active = lex.reading.is_some() && lex.reading_active.load(std::sync::atomic::Ordering::Relaxed);
    let reading = lex.reading.as_ref().filter(|_| reading_active);
    let start_id = lex.model_id(lm, start);
    let start_prev = if start == "<s>" { start_id } else { None };
    let before_tail: String = {
        let t: Vec<char> = learn.map_or("", |l| l.before).chars().rev().take(crate::learn::MAX_CONTEXT).collect();
        t.into_iter().rev().collect()
    };

    let mut hyps: Vec<Vec<TonelessHyp<'a>>> = (0..=n).map(|_| Vec::new()).collect();
    hyps[0].push(TonelessHyp {
        score: 0.0,
        surface: String::new(),
        words: Vec::new(),
        prev: start_prev,
        last: start_id,
        ctx: lm.ctx_of(start_id),
        tri: lm.tri_of(cfg, start_prev, start_id, &mut memo),
    });

    let use_tcache = mixed.is_none() && toneless_cache.is_some();
    let mut reuse_k = 0usize;
    let mut tcache_open = use_tcache;
    if use_tcache {
        if let Some((cache, recur_gen, scheme_gen)) = toneless_cache.as_mut() {
            let recur_gen = *recur_gen;
            let scheme_gen = *scheme_gen;
            let tag = TonelessCacheTag {
                capped_ptr: lex as *const CappedLexicon as usize,
                lex_ptr: Arc::as_ptr(&lex.base) as usize,
                lm_ptr: lm as *const Lm as usize,
                scheme_gen,
                lam_bits: lam.to_bits(),
                profile: cfg.profile,
                start: start.to_string(),
                beam,
                demote,
                boost: boost.map(|(p, v)| (p.as_ptr() as usize, p.len(), v.to_bits())),
                reading_active,
                fuzzy,
                delta_sound_bits: delta_sound.to_bits(),
                recur: recur.map(|r| (r.len(), recur_gen)),
                colloq,
                learn_present: learn.is_some(),
                before_tail: before_tail.clone(),
                learn_today: learn.map_or(0, |l| l.today),
                learn_eps_bits: learn.map_or(0, |l| l.eps_global.to_bits()),
                learn_gen: learn.map_or(0, |l| l.learner.gen()),
                sinit: learn.map_or(Sinit::Off, |l| l.sinit),
                user: user.map_or((0, 0), |u| (u.user.words.gen(), u.user.score.to_bits())),
            };
            let cur_after = learn.and_then(|l| l.after);
            if cache.tag.as_ref() == Some(&tag) {
                let old_n = cache.segs.len();
                let mut k = 0usize;
                let lim = old_n.min(n);
                while k < lim && cache.segs[k] == segs[k] {
                    k += 1;
                }
                let after_same = cache.after.as_deref() == cur_after;
                let max_col = k.min(cache.cols.len()).min(cache.lookahead.len());
                let mut safe_k = 0usize;
                while safe_k < max_col {
                    let col = safe_k + 1;
                    let d = cache.lookahead[safe_k] as usize;
                    let ok = (0..d).all(|off| {
                        let p = col + off;
                        p < k || (p >= old_n && p >= n && after_same)
                    });
                    if ok {
                        safe_k = col;
                    } else {
                        break;
                    }
                }
                reuse_k = safe_k;
                if reuse_k > 0 {
                    let start_col = if reuse_k == n { n } else { (reuse_k + 1).saturating_sub(max_l) }.max(1);
                    let mut all_there = true;
                    if start_col <= reuse_k {
                        for (dst_slot, src_col) in hyps[start_col..=reuse_k].iter_mut().zip(&cache.cols[start_col - 1..reuse_k]) {
                            let mut dst = Vec::with_capacity(src_col.len());
                            for ch in src_col {
                                let mut words = Vec::with_capacity(ch.words.len());
                                for (from, lp, delta, l, sound, sinit_mark, r_arc) in &ch.words {
                                    let w = match *from {
                                        WordFrom::Lexicon(pos) => Some(lex.word_of(&lex.cent(pos))),
                                        WordFrom::User(at) => user.and_then(|u| u.user.words.word_at(at)).map(crate::WordBuf::Borrowed),
                                        WordFrom::Elsewhere => None,
                                    };
                                    let Some(w) = w else {
                                        all_there = false;
                                        continue;
                                    };
                                    words.push(((w, *lp, *delta, *l, *sound, *sinit_mark, false), *from, Arc::clone(r_arc)));
                                }
                                dst.push(TonelessHyp {
                                    score: ch.score,
                                    surface: ch.surface.clone(),
                                    words,
                                    prev: ch.prev,
                                    last: ch.last,
                                    ctx: ch.ctx,
                                    tri: ch.tri,
                                });
                            }
                            *dst_slot = dst;
                        }
                    }
                    // The tag says that the list is the one of then, so that does not happen; without a word a path would be wrong.
                    if !all_there {
                        hyps[1..=reuse_k].iter_mut().for_each(Vec::clear);
                        reuse_k = 0;
                    }
                }
                cache.cols.truncate(reuse_k);
                cache.lookahead.truncate(reuse_k);
                cache.after = cur_after.map(str::to_string);
            } else {
                cache.clear();
                cache.tag = Some(tag);
                cache.after = cur_after.map(str::to_string);
            }
        }
    }

    enum TCandSlot {
        One(usize),
        Many(Vec<usize>),
    }
    impl TCandSlot {
        #[inline]
        fn find(&self, col: &TonelessColumn<'_>, hyps: &[Vec<TonelessHyp<'_>>], tri_on: bool, start: &str, before: &str, word: &str) -> Option<usize> {
            let matches = |q: usize| {
                let w_before = || col.parent(hyps, q).words.last().map_or(start, |w| (w.0).0.as_str());
                (!tri_on || w_before() == before) && col.word(q).word.as_str() == word
            };
            match self {
                Self::One(q) => matches(*q).then_some(*q),
                Self::Many(v) => v.iter().copied().find(|&q| matches(q)),
            }
        }
        #[inline]
        fn push(&mut self, q: usize) {
            match self {
                Self::One(p) => *self = Self::Many(vec![*p, q]),
                Self::Many(v) => v.push(q),
            }
        }
    }

    let mut scratch = String::new();
    for i in (reuse_k + 1)..=n {
        let mut col_lookahead: u8 = 0;
        let mut col = TonelessColumn { at: i, steps: Vec::new(), words: Vec::new() };
        let mut idx: HashMap<String, TCandSlot> = HashMap::new();
        for l in 1..=max_l.min(i) {
            if hyps[i - l].is_empty() {
                continue;
            }
            let span_segs = &segs[i - l..i];
            let per_key = if l == 1 { PER_KEY_SINGLE } else { PER_KEY };
            let items = toneless_span_items(
                lex,
                tl.span_body_combos(span_segs),
                span_segs,
                l,
                learn.map(|ln| ln.learner),
                &fresh_entries,
                &user.map_or_else(Vec::new, |u| u.tried(span_segs)),
                fuzzy,
                delta_sound,
                colloq,
                Some(per_key * 2),
            );
            if items.is_empty() {
                continue;
            }
            for item in items {
                let p = item.pos;
                let dl = if demote && p.is_some() { lex.deltas_in(&item.range) } else { &[] };
                let (wid, pb0) = (lex.model_id_at(lm, p, &item.word), pow10(item.lp0));
                let (in_word, first) = recur.map_or((0, None), |r| (r.hits(&item.word), item.word.chars().next()));
                let delta = item.demoted(dl) + item.pen;
                let delta = match (boost, p) {
                    (Some((pos, v)), Some(q)) if pos.binary_search(&q).is_ok() => delta - v,
                    _ => delta,
                };
                let rd_term = match (reading, p, l) {
                    (Some(rd), Some(p), 1) => lex.term_at(rd, p, &item.r_span[0], &item.word),
                    _ => 0.0,
                };
                let from = p.map_or_else(|| item.user.map_or(WordFrom::Elsewhere, WordFrom::User), WordFrom::Lexicon);
                let has_read_learn = learn.filter(|_| (p.is_some() || item.user.is_some()) && learn.is_some_and(|ln| ln.learner.has_reading(&item.r_span)));
                let segs_after = &segs[i..];
                let mut used: Option<u32> = None;
                for (hi, h) in hyps[i - l].iter().enumerate() {
                    let (mut lp, mut pb, mut was_boosted, mut sinit_mark) = (item.lp0, pb0, item.raised, None);
                    if let Some(ln) = has_read_learn {
                        let ctx_key = context_key(&format!("{before_tail}{}", h.surface));
                        if ctx_key == crate::learn::SENTINEL {
                            col_lookahead = 3;
                            let sstart_ctxs = ln.learner.sentence_start_contexts(&item.r_span);
                            let mut coarse_hits: Vec<(&str, f64)> = Vec::new();
                            let mut fine_hits: Vec<(&str, f64)> = Vec::new();
                            let mut best_lv = Level::Global;
                            if i == n {
                                let k = record_key(ctx_key, ln.after);
                                let (lv, ws) = ln.learner.lookup(&k, &item.r_span, ln.today);
                                best_lv = lv;
                                coarse_hits = ws;
                            } else {
                                for k in sstart_ctxs {
                                    let rest = &k[NEXT_PREFIX.len()..];
                                    match flypy_sstart_layer(rest, segs_after, ln.after) {
                                        Some(SinitLayer::Coarse) => {
                                            let (lv, ws) = ln.learner.lookup(k, &item.r_span, ln.today);
                                            if lv == Level::Exact {
                                                best_lv = Level::Exact;
                                                coarse_hits.extend(ws);
                                            }
                                        }
                                        Some(SinitLayer::Mid | SinitLayer::Fine) if l == 1 && is_single(&item.word) => {
                                            let (lv, ws) = ln.learner.lookup(k, &item.r_span, ln.today);
                                            if lv == Level::Exact {
                                                fine_hits.extend(ws);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if coarse_hits.is_empty() {
                                    let (lv, ws) = ln.learner.lookup(crate::learn::GLOBAL, &item.r_span, ln.today);
                                    best_lv = lv;
                                    coarse_hits = ws;
                                }
                            }
                            let rule10 = is_single(&item.word);
                            let r10_hit = rule10
                                && (coarse_hits.iter().any(|(w, _)| *w == item.word) || fine_hits.iter().any(|(w, _)| *w == item.word));
                            let eps = if best_lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                            match coarse_hits.iter().filter(|(w, _)| *w == item.word).max_by(|a, b| a.1.total_cmp(&b.1)) {
                                _ if r10_hit && ln.sinit == Sinit::Off => {
                                    if item.extra {
                                        continue;
                                    }
                                }
                                _ if r10_hit && ln.sinit == Sinit::Lift => {
                                    if item.best > lp {
                                        lp = item.best;
                                        pb = pow10(lp);
                                    }
                                    sinit_mark = Some((item.lp0, 0.0));
                                }
                                Some(&(_, w)) if eps > 0.0 => {
                                    let boosted = item.best + eps * (w / (w + 1.0));
                                    if boosted > lp {
                                        lp = boosted;
                                        pb = pow10(lp);
                                        was_boosted = true;
                                    }
                                }
                                _ if item.extra => continue,
                                _ => {}
                            }
                        } else {
                            let (lv, ws) = ln.learner.lookup(&ctx_key, &item.r_span, ln.today);
                            let eps = if lv == Level::Global { ln.eps_global } else { LEARN_EPS };
                            let hit = ws.iter().find(|(w, _)| *w == item.word);
                            match hit.filter(|_| !lex.gives_way(user, lv, &ctx_key, &item.r_span, &item.word, colloq)) {
                                Some(&(_, w)) if eps > 0.0 => {
                                    let boosted = item.best + eps * (w / (w + 1.0));
                                    if boosted > lp {
                                        lp = boosted;
                                        pb = pow10(lp);
                                        was_boosted = true;
                                    }
                                }
                                _ if item.extra => continue,
                                _ => {}
                            }
                        }
                    } else if item.extra {
                        continue;
                    }

                    let prob = if was_boosted { lm.prob_learned(h.ctx, wid, pb) } else { lm.prob_tri(cfg, h.tri, h.ctx, wid, pb) };
                    let term = decode_word_term(lam, prob, lp);
                    if let Some(m) = sinit_mark.as_mut() {
                        if lp > item.lp0 {
                            m.1 = term - decode_word_term(lam, lm.prob_tri(cfg, h.tri, h.ctx, wid, pb0), item.lp0);
                        }
                    }
                    let delta = match (recur, first, h.surface.chars().next_back()) {
                        (Some(r), Some(f), Some(last_ch)) => delta - RECUR_BETA * (in_word + usize::from(r.pairs.contains(&(last_ch, f)))) as f64,
                        (Some(_), ..) => delta - RECUR_BETA * in_word as f64,
                        _ => delta,
                    };
                    let sc = h.score + (term - delta) + if was_boosted { 0.0 } else { rd_term };
                    let before = if tri_on { h.words.last().map_or(start, |w| (w.0).0.as_str()) } else { "" };
                    scratch.clear();
                    scratch.push_str(&h.surface);
                    scratch.push_str(&item.word);
                    let found = idx.get(scratch.as_str()).and_then(|s| s.find(&col, &hyps, tri_on, start, before, &item.word));
                    match found {
                        Some(q) if !(sc > col.steps[q].score) => {}
                        found => {
                            let used = *used.get_or_insert_with(|| {
                                col.words.push(TonelessWord { word: item.word.clone(), wid, from, l, sound: item.sound, mixed: false, reading: Arc::clone(&item.r_span) });
                                (col.words.len() - 1) as u32
                            });
                            let step = TonelessStep { score: sc, lp, delta, sinit_mark, parent: hi as u32, word: used };
                            match found {
                                Some(q) => col.steps[q] = step,
                                None => {
                                    let q = col.steps.len();
                                    match idx.get_mut(scratch.as_str()) {
                                        Some(slot) => slot.push(q),
                                        None => {
                                            idx.insert(scratch.clone(), TCandSlot::One(q));
                                        }
                                    }
                                    col.steps.push(step);
                                }
                            }
                        }
                    }
                }
            }
        }
        for &(_, han, r_span) in mixed.iter().flat_map(|m| m.0).filter(|e| e.0 == i) {
            let Some(s) = (0..col.steps.len()).filter(|&q| !col.starts_mixed(&hyps, q)).map(|q| col.steps[q].score).max_by(f64::total_cmp) else {
                continue;
            };
            let sc = s + mixed.map_or(0.0, |m| m.1);
            // It leaves the start state, over all `i` syllables.
            col.words.push(TonelessWord { word: crate::WordBuf::Borrowed(han), wid: lex.model_id(lm, han), from: WordFrom::Elsewhere, l: i, sound: false, mixed: true, reading: r_span.into() });
            let step = TonelessStep { score: sc, lp: sc, delta: 0.0, sinit_mark: None, parent: 0, word: (col.words.len() - 1) as u32 };
            let before = if tri_on { start } else { "" };
            match idx.get(han).and_then(|s| s.find(&col, &hyps, tri_on, start, before, han)) {
                Some(q) if !(sc > col.steps[q].score) => {}
                Some(q) => col.steps[q] = step,
                None => {
                    let q = col.steps.len();
                    match idx.get_mut(han) {
                        Some(slot) => slot.push(q),
                        None => {
                            idx.insert(han.to_string(), TCandSlot::One(q));
                        }
                    }
                    col.steps.push(step);
                }
            }
        }
        drop(idx);
        let cand = col.best(&hyps, beam, lm, cfg, &mut memo);
        if tcache_open {
            if let Some((cache, _, _)) = toneless_cache.as_mut() {
                if cand.iter().all(|h| h.words.iter().all(|w| !matches!(w.1, WordFrom::Elsewhere))) {
                    let cached_col: Vec<CachedTonelessHyp> = cand
                        .iter()
                        .map(|h| CachedTonelessHyp {
                            score: h.score,
                            surface: h.surface.clone(),
                            words: h
                                .words
                                .iter()
                                .map(|((_, lp, delta, l, sound, sinit_mark, _), from, r_arc)| {
                                    (*from, *lp, *delta, *l, *sound, *sinit_mark, Arc::clone(r_arc))
                                })
                                .collect(),
                            prev: h.prev,
                            last: h.last,
                            ctx: h.ctx,
                            tri: h.tri,
                        })
                        .collect();
                    cache.cols.push(cached_col);
                    cache.lookahead.push(col_lookahead);
                } else {
                    tcache_open = false;
                }
            }
        }
        hyps[i] = cand;
    }
    if use_tcache {
        if let Some((cache, _, _)) = toneless_cache.as_mut() {
            cache.segs.clear();
            cache.segs.extend_from_slice(segs);
        }
    }

    let last = std::mem::take(&mut hyps[n]);
    let closing = match end {
        End::Eos => None,
        End::Next { word, lp, delta } => Some((lex.model_id(lm, word), pow10(lp), lp, delta)),
    };
    let has_mixed = mixed.is_some_and(|m| !m.0.is_empty());
    let mut out: Vec<(f64, Vec<DecodedTonelessWord<'a>>, String)> = last
        .into_iter()
        .map(|h| {
            let tri = if start != "<s>" && h.words.len() == 1 { None } else { h.tri };
            let term = match closing {
                None => {
                    let p = lm.prob_tri(cfg, tri, h.ctx, Some(1), lm.p_eos);
                    if has_mixed { 0.5 * p.max(1e-300).log10() } else { decode_eos_term(lam, p) }
                }
                Some((wid, pb, lp, delta)) => decode_word_term(lam, lm.prob_tri(cfg, tri, h.ctx, wid, pb), lp) - delta,
            };
            let words = h.words.into_iter().map(|(dw, _, r_arc)| (dw, r_arc.to_vec())).collect();
            (h.score + term, words, h.surface)
        })
        .collect();
    if out.is_empty() {
        return Err(Error::NoPath { len: n });
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen: HashSet<String> = HashSet::new();
    Ok(out.into_iter().filter_map(|(sc, ws, s)| seen.insert(s).then_some((sc, ws))).collect())
}

struct TonelessScore {
    score: f64,
    learned_weight: f64,
    was_boosted: bool,
}

#[derive(Clone, Copy)]
struct TonelessScoreCfg<'a> {
    boost: Option<(&'a [usize], f64)>,
    reading: Option<&'a crate::reading::ReadingDecode>,
    learner: Option<(&'a Learner, i64, f64)>,
    hist_key: &'a str,
    learn_ctx: &'a str,
    demote: bool,
    allow_sstart_multi: bool,
    user: Option<Toneless<'a>>,
    colloq: bool,
}

struct TonelessScoreEnv<'a> {
    capped: &'a CappedLexicon,
    lm: &'a Lm,
    scoring: Scoring,
    tri: Option<TriCtx>,
    ctx: Ctx,
    scfg: TonelessScoreCfg<'a>,
}

impl<'a> TonelessScoreEnv<'a> {
    fn new(capped: &'a CappedLexicon, lm: &'a Lm, scoring: Scoring, before: &str, scfg: TonelessScoreCfg<'a>, memo: &mut TriMemo) -> Self {
        let start = if scfg.hist_key == crate::learn::SENTINEL { "" } else { scfg.hist_key };
        let hist = history(start, lm);
        let ctx_id = capped.model_id(lm, hist);
        let ctx = lm.ctx_of(ctx_id);
        let prev_char = before.chars().rev().nth(1);
        let mut prev_buf = [0u8; 4];
        let prev_id = if before.chars().count() >= 2 {
            prev_char.and_then(|c| capped.model_id(lm, c.encode_utf8(&mut prev_buf)))
        } else {
            None
        };
        let tri = lm.tri_of(scoring, prev_id, ctx_id, memo);
        Self { capped, lm, scoring, tri, ctx, scfg }
    }

    fn from_ctx(capped: &'a CappedLexicon, lm: &'a Lm, scoring: Scoring, ctx: Ctx, tri: Option<TriCtx>, scfg: TonelessScoreCfg<'a>) -> Self {
        Self { capped, lm, scoring, tri, ctx, scfg }
    }

    fn lookup_learned(&self, reading: &[String], word: &str) -> Option<(Level, f64)> {
        let (scfg, (ln, today, _)) = (&self.scfg, self.scfg.learner?);
        let sstart_ok = scfg.allow_sstart_multi && !is_single(word);
        if (scfg.hist_key == crate::learn::SENTINEL && !sstart_ok) || !ln.has_reading(reading) {
            return None;
        }
        let (lv, ws) = ln.lookup(scfg.learn_ctx, reading, today);
        let weight = ws.iter().find(|(w, _)| *w == word)?.1;
        (!self.capped.gives_way(scfg.user, lv, scfg.learn_ctx, reading, word, scfg.colloq)).then_some((lv, weight))
    }

    fn learned_weight(&self, reading: &[String], word: &str) -> f64 {
        match self.lookup_learned(reading, word) {
            Some((Level::Global, _)) | None => 0.0,
            Some((_, wt)) => wt,
        }
    }

    fn score(&self, item: &TonelessItem<'_>) -> TonelessScore {
        let p = item.pos;
        let dl = if self.scfg.demote && p.is_some() { self.capped.deltas_in(&item.range) } else { &[] };
        let delta = item.demoted(dl) + item.pen;
        let delta = match (self.scfg.boost, p) {
            (Some((pos, v)), Some(q)) if pos.binary_search(&q).is_ok() => delta - v,
            _ => delta,
        };
        let mut lp = item.lp0;
        let mut was_boosted = item.raised;
        let mut learned_weight = 0.0;
        if let (Some((_, _, eps_g)), Some((lv, w))) = (self.scfg.learner, self.lookup_learned(&item.r_span, &item.word)) {
            if lv != Level::Global {
                learned_weight = w;
            }
            if p.is_some() || item.user.is_some() {
                let eps = if lv == Level::Global { eps_g } else { LEARN_EPS };
                if eps > 0.0 {
                    let b = item.best + eps * (w / (w + 1.0));
                    if b > lp {
                        lp = b;
                        was_boosted = true;
                    }
                }
            }
        }
        let pb = pow10(lp);
        let wid = self.capped.model_id_at(self.lm, p, &item.word);
        let prob = if was_boosted {
            self.lm.prob_learned(self.ctx, wid, pb)
        } else {
            self.lm.prob_tri(self.scoring, self.tri, self.ctx, wid, pb)
        };
        let rd_term = match (self.scfg.reading, p, item.r_span.len()) {
            (Some(rd), Some(p), 1) if !was_boosted => self.capped.term_at(rd, p, &item.r_span[0], &item.word),
            _ => 0.0,
        };
        TonelessScore {
            score: decode_word_term(self.scoring.lam, prob, lp) - delta + rd_term,
            learned_weight,
            was_boosted,
        }
    }
}

fn cmp_bg_hit(a: &(f64, u32, Spot), b: &(f64, u32, Spot)) -> std::cmp::Ordering {
    b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1))
}

fn top_k_sorted<T>(items: &mut Vec<T>, k: usize, mut cmp: impl FnMut(&T, &T) -> std::cmp::Ordering) {
    if k > 0 && items.len() > k {
        items.select_nth_unstable_by(k - 1, &mut cmp);
        items.truncate(k);
    }
    items.sort_by(cmp);
}

fn newword_toneless_item<'a>(r_span: &[String], word: &'a str, wt: f64) -> TonelessItem<'a> {
    TonelessItem {
        pos: None,
        extra: false,
        pen: 0.0,
        sound: false,
        user: None,
        raised: false,
        word: crate::WordBuf::Borrowed(word),
        lp0: newword_score(wt),
        best: 0.0,
        r_span: r_span.into(),
        range: 0..0,
    }
}

impl CappedLexicon {
    /// docs/spec/learning.md §6.1: whether what was learned about a word at level `lv` does not count in `ctx`, because something that sounds the
    /// same but for the tones was picked in just this context, and one of the two concerns a word of the user. Words with the same tones give way
    /// like this by themselves, for one `lookup` answers for all of them.
    fn gives_way(&self, user: Option<Toneless<'_>>, lv: Level, ctx: &str, reading: &[String], word: &str, colloq: bool) -> bool {
        let Some(user) = user.filter(|_| lv == Level::LastChar) else { return false };
        // Without a word of the user that sounds like either or like its end, neither concerns one; asked first, for it is quickly answered.
        if !(0..reading.len()).any(|i| user.sounding_like(&reading[i..]).next().is_some()) {
            return false;
        }
        let words = user.user.words;
        let concerns = |r: &[String], w: &str| words.concerns(r, w, &self.base, colloq);
        let this = concerns(reading, word);
        // A word that is gone (its pack is off) does not count. A completion is in no list as a whole; it has the same characters in front.
        let there = |r: &[String], w: &str| {
            words.is_used(r, w) || self.best_lp_with(r, w, colloq).is_some() || (r[0] == reading[0] && w.chars().next() == word.chars().next())
        };
        user.learner.context_records(ctx).any(|p| {
            p.context == ctx
                && same_sound(&p.reading, reading)
                && crate::learn::decayed(p, user.today) >= crate::learn::ACTIVE
                && (this || concerns(&p.reading, &p.word))
                && there(&p.reading, &p.word)
        })
    }

    /// LM-ranked candidate items for Double Pinyin prefix spans (`l = n..=1`), or single-key incomplete candidates.
    #[allow(clippy::too_many_arguments)]
    pub fn toneless_candidates(
        &self,
        segs: &[crate::flypy::FlySeg],
        incomplete_key: Option<char>,
        fkb: &crate::flypy::FirstKeyBodies,
        lm: &Lm,
        profile: Profile,
        before: &str,
        learner: Option<(&Learner, i64, f64)>,
        demote: bool,
        fuzzy: u32,
        delta_sound: f64,
        colloq: bool,
        new_words: &[(&[String], &str, f64)],
        user: Option<Toneless<'_>>,
    ) -> Vec<crate::flypy::TonelessCand> {
        let base = &*self.base;
        let tl = base.toneless();
        let scoring = lm.scoring(profile);
        let boost = self.boost_now();
        let reading = self.reading.as_deref().filter(|_| self.reading_active.load(std::sync::atomic::Ordering::Relaxed));
        let hist_key = context_key(before);
        let mut memo = TriMemo::default();
        let scfg = TonelessScoreCfg {
            boost,
            reading,
            learner,
            hist_key: &hist_key,
            learn_ctx: &hist_key,
            demote,
            allow_sstart_multi: false,
            user,
            colloq,
        };
        let env = TonelessScoreEnv::new(self, lm, scoring, before, scfg, &mut memo);

        let mut out = Vec::new();
        let mut seen: HashSet<(String, usize)> = HashSet::new();

        if let Some(key) = incomplete_key {
            let combos: Vec<Vec<u32>> = fkb.get(key).iter().map(|&id| vec![id]).collect();
            let items = toneless_span_items(self, combos, &[], 1, None, &[], &[], 0, delta_sound, colloq, None);
            let mut scored: Vec<(crate::flypy::TonelessCand, bool)> = items
                .iter()
                .map(|it| {
                    let sc = env.score(it).score;
                    (
                        crate::flypy::TonelessCand {
                            word: it.word.to_string(),
                            span_len: 1,
                            reading: it.r_span.to_vec(),
                            score: sc,
                            learned_new: false,
                        },
                        it.sound,
                    )
                })
                .collect();
            scored.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
            for (c, _) in scored {
                if seen.insert((c.word.clone(), c.span_len)) {
                    out.push(c);
                }
            }
            return out;
        }

        let n = segs.len();
        let max_span = tl.max_len(colloq).max(NEWWORD_MAX).max(user.map_or(0, |u| u.user.words.max_len())).min(n);
        for l in (1..=max_span).rev() {
            let span_segs = &segs[..l];
            let items = toneless_span_items(
                self,
                tl.span_body_combos(span_segs),
                span_segs,
                l,
                learner.map(|x| x.0),
                new_words,
                &user.map_or_else(Vec::new, |u| u.listed(span_segs)),
                fuzzy,
                delta_sound,
                colloq,
                None,
            );
            if items.is_empty() {
                continue;
            }
            let mut scored: Vec<(crate::flypy::TonelessCand, bool)> = items
                .iter()
                .map(|it| {
                    let sc = env.score(it).score;
                    (
                        crate::flypy::TonelessCand {
                            word: it.word.to_string(),
                            span_len: l,
                            reading: it.r_span.to_vec(),
                            score: sc,
                            learned_new: it.pos.is_none() && it.user.is_none(),
                        },
                        it.sound,
                    )
                })
                .collect();
            // Exact items sorted first, fuzzy-sound rescue items after exact items (within same span).
            scored.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.score.total_cmp(&a.0.score)));
            for (c, _) in scored {
                if seen.insert((c.word.clone(), c.span_len)) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Computes trailing-key (`trailing_key == Some(_)`) and phrase-prefix (`predict_on == true`)
    /// completions for Double Pinyin (`Layout::Flypy`).
    #[allow(clippy::too_many_arguments)]
    pub fn flypy_completions(
        &self,
        segs: &[crate::flypy::FlySeg],
        trailing_key: Option<char>,
        fkb: &crate::flypy::FirstKeyBodies,
        decoded: &[crate::flypy::FlypyDecodedSlice<'_>],
        lm: &Lm,
        profile: Profile,
        before: &str,
        learner: Option<(&Learner, i64, f64)>,
        demote: bool,
        colloq: bool,
        new_words: &[(&[String], &str, f64)],
        user: Option<Toneless<'_>>,
        predict_on: bool,
    ) -> Vec<crate::flypy::FlypyCompletion> {
        let n = segs.len();
        if n == 0 || decoded.is_empty() || decoded.iter().any(|d| d.reading.is_empty()) || (trailing_key.is_none() && !predict_on) {
            return Vec::new();
        }
        let decoded_text: String = decoded.iter().map(|d| d.word).collect();
        if decoded_text.is_empty() {
            return Vec::new();
        }

        let hist_key = context_key(before);
        let learn_ctx = record_key(hist_key.clone(), None);
        let boost = self.boost_now();
        let reading = self.reading.as_deref().filter(|_| self.reading_active.load(std::sync::atomic::Ordering::Relaxed));
        let scfg0 = TonelessScoreCfg {
            boost,
            reading,
            learner,
            hist_key: &hist_key,
            learn_ctx: &learn_ctx,
            demote,
            allow_sstart_multi: true,
            user,
            colloq,
        };
        let env = FlypyCompEnv::new(self, fkb, lm, profile, before, &hist_key, scfg0, decoded, decoded_text, colloq, new_words, user);
        let mut by_word: HashMap<String, crate::flypy::FlypyCompletion> = HashMap::new();

        if let Some(tail_key) = trailing_key {
            env.collect_trailing_exact(segs, tail_key, &mut by_word);
            env.collect_tail_lexicon(segs, tail_key, &mut by_word);
            let tail_bodies = env.fkb.get(tail_key);
            if !tail_bodies.is_empty() {
                let max_next_len = if predict_on && n <= 6 { (8 - n).max(1) } else { 1 };
                env.collect_bigram_continuations(1, max_next_len, Some(tail_bodies), 16, 12, &mut by_word);
            }
            if predict_on {
                let pcombos = env.tl.span_trailing_prefix_combos(segs, tail_key, env.fkb);
                env.scan_prefix_buckets(&pcombos, 32, false, &mut by_word);
                env.collect_new_words(segs, Some(tail_key), false, &mut by_word);
                env.collect_user_words(segs, Some(tail_key), &mut by_word);
            }
        } else {
            let pcombos = env.tl.span_prefix_combos(segs);
            env.scan_prefix_buckets(&pcombos, 64, false, &mut by_word);
            if n == 1 && !pcombos.is_empty() {
                let mut first_bodies: Vec<u32> = pcombos.iter().filter_map(|c| c.first().copied()).collect();
                first_bodies.sort_unstable();
                first_bodies.dedup();
                env.collect_single_syl_ctx_recall(&first_bodies, &mut by_word);
            }
            env.collect_new_words(segs, None, false, &mut by_word);
            env.collect_user_words(segs, None, &mut by_word);
            if n <= 4 {
                let max_next_len = (6 - n).max(2);
                env.collect_bigram_continuations(2, max_next_len, None, 0, 8, &mut by_word);
            }
        }

        env.recall_learned(segs, trailing_key, predict_on, &mut by_word);
        by_word.into_values().collect()
    }
}

struct FlypyCompEnv<'a> {
    capped: &'a CappedLexicon,
    base: &'a crate::Lexicon,
    tl: crate::TonelessRef,
    fkb: &'a crate::flypy::FirstKeyBodies,
    idx: &'a crate::predict::Index,
    lm: &'a Lm,
    scoring: Scoring,
    before: &'a str,
    colloq: bool,
    decoded: &'a [crate::flypy::FlypyDecodedSlice<'a>],
    decoded_text: String,
    new_words: &'a [(&'a [String], &'a str, f64)],
    user: Option<Toneless<'a>>,
    scfg0: TonelessScoreCfg<'a>,
    env0: TonelessScoreEnv<'a>,
    cur_ctx: Ctx,
    cur_tri: Option<TriCtx>,
    decoded_prefix_score: f64,
    tail_ctx: Ctx,
    tail_tri: Option<TriCtx>,
    tail_prefix_score: f64,
    tail_start: usize,
    tail_prefix_text: String,
    tail_prefix_reading: Vec<String>,
}

impl<'a> FlypyCompEnv<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        capped: &'a CappedLexicon,
        fkb: &'a crate::flypy::FirstKeyBodies,
        lm: &'a Lm,
        profile: Profile,
        before: &'a str,
        hist_key: &str,
        scfg0: TonelessScoreCfg<'a>,
        decoded: &'a [crate::flypy::FlypyDecodedSlice<'a>],
        decoded_text: String,
        colloq: bool,
        new_words: &'a [(&'a [String], &'a str, f64)],
        user: Option<Toneless<'a>>,
    ) -> Self {
        let base = &*capped.base;
        let tl = base.toneless();
        let idx = capped.predict_index(lm);
        let scoring = lm.scoring(profile);
        let lam = scoring.lam;
        let start = if hist_key == crate::learn::SENTINEL { "" } else { hist_key };
        let hist = history(start, lm);
        let mut memo = TriMemo::default();

        let start_id = capped.model_id(lm, hist);
        let mut prev_id = (hist == "<s>").then_some(start_id).flatten();
        let mut last_id = start_id;
        let mut cur_ctx = lm.ctx_of(last_id);
        let mut cur_tri = lm.tri_of(scoring, prev_id, last_id, &mut memo);
        let mut tail_ctx = cur_ctx;
        let mut tail_tri = cur_tri;
        let mut running = 0.0;
        let mut tail_prefix_score = 0.0;
        let k_words = decoded.len();
        for (i, d) in decoded.iter().enumerate() {
            if i + 1 == k_words {
                tail_ctx = cur_ctx;
                tail_tri = cur_tri;
                tail_prefix_score = running;
            }
            let wid = capped.model_id(lm, d.word);
            let prob = lm.prob_tri(scoring, cur_tri, cur_ctx, wid, pow10(d.lp));
            let rd_term = match (scfg0.reading, d.reading.len()) {
                (Some(rd), 1) => rd.term(base, &d.reading[0], d.word),
                _ => 0.0,
            };
            running += decode_word_term(lam, prob, d.lp) - d.delta + rd_term;
            prev_id = last_id;
            last_id = wid;
            cur_ctx = lm.ctx_of(last_id);
            cur_tri = lm.tri_of(scoring, prev_id, last_id, &mut memo);
        }

        let env0 = TonelessScoreEnv::new(capped, lm, scoring, before, scfg0, &mut memo);
        let n_dec: usize = decoded.iter().map(|d| d.span_len).sum();
        let (tail_start, tail_prefix_text, tail_prefix_reading) = if k_words >= 2 {
            let last_span = decoded[k_words - 1].span_len;
            (
                n_dec.saturating_sub(last_span),
                decoded[..k_words - 1].iter().map(|d| d.word).collect(),
                decoded[..k_words - 1].iter().flat_map(|d| d.reading.iter().cloned()).collect(),
            )
        } else {
            (n_dec, String::new(), Vec::new())
        };

        Self {
            capped,
            base,
            tl,
            fkb,
            idx,
            lm,
            scoring,
            before,
            colloq,
            decoded,
            decoded_text,
            new_words,
            user,
            scfg0,
            env0,
            cur_ctx,
            cur_tri,
            decoded_prefix_score: running,
            tail_ctx,
            tail_tri,
            tail_prefix_score,
            tail_start,
            tail_prefix_text,
            tail_prefix_reading,
        }
    }

    fn is_users(&self, reading: &[String], word: &str) -> bool {
        self.user.is_some_and(|u| u.user.words.is_used(reading, word))
    }

    fn upsert(&self, map: &mut HashMap<String, crate::flypy::FlypyCompletion>, item: crate::flypy::FlypyCompletion) {
        if item.word == self.decoded_text || item.word.is_empty() {
            return;
        }
        match map.get_mut(&item.word) {
            Some(existing) => {
                existing.exact_trailing |= item.exact_trailing;
                if item.learned_weight > existing.learned_weight {
                    existing.learned_weight = item.learned_weight;
                }
                let replace_meta = (item.is_lexicon_word && !existing.is_lexicon_word)
                    || (item.is_lexicon_word == existing.is_lexicon_word && item.score > existing.score);
                if replace_meta {
                    existing.span_len = item.span_len;
                    existing.reading = item.reading;
                    existing.score = item.score;
                    existing.learned_new = item.learned_new;
                    existing.is_lexicon_word = item.is_lexicon_word;
                }
            }
            None => {
                map.insert(item.word.clone(), item);
            }
        }
    }

    fn boost_delta_of(&self, r_next: &[String], w_next: &str) -> f64 {
        let Some((pos, v)) = self.scfg0.boost else { return 0.0 };
        let Some(rid) = self.base.find(&self.base.ids(r_next)) else { return 0.0 };
        for p in self.base.range(rid) {
            if self.capped.word_of(&self.capped.cent(p)) == w_next && pos.binary_search(&p).is_ok() {
                return v;
            }
        }
        0.0
    }

    fn score_lex_entry(&self, pos: usize, r_span: Vec<String>, range: std::ops::Range<usize>) -> (TonelessScore, String) {
        let e = self.capped.cent(pos);
        let w = self.capped.word_of(&e).to_string();
        let r_best = self.capped.cent(range.start).score;
        let own = self.user.filter(|u| u.user.words.is_used(&r_span, &w)).map(|u| u.score_of(&r_span, &w));
        let raised = own.filter(|&u| self.capped.best_lp_with(&r_span, &w, self.colloq).is_none_or(|b| u > b));
        let sc = self.env0.score(&TonelessItem {
            pos: Some(pos),
            extra: false,
            pen: 0.0,
            sound: false,
            user: own.map(|_| 0),
            raised: raised.is_some(),
            word: crate::WordBuf::Borrowed(&w),
            lp0: raised.unwrap_or(e.score),
            best: self.base_of_a_pick(&r_span, r_best),
            r_span: r_span.into(),
            range,
        });
        (sc, w)
    }

    /// A word of the user that the lexicon lacks.
    fn score_user_word(&self, reading: &[String], word: &str, user: Toneless<'_>) -> TonelessScore {
        let lp0 = user.score_of(reading, word);
        self.env0.score(&TonelessItem {
            pos: None,
            extra: false,
            pen: 0.0,
            sound: false,
            user: Some(0),
            raised: false,
            word: crate::WordBuf::Borrowed(word),
            lp0,
            best: self.base_of_a_pick(reading, lp0).max(lp0),
            r_span: reading.into(),
            range: 0..0,
        })
    }

    /// What a pick of a word starts from (docs/spec/learning.md §6.2). With a word of the user that sounds the same it is the base of the decoder
    /// (`best` in `toneless_span_items`), or the pick would score less as a completion than typed in full; without one it is `alone`.
    fn base_of_a_pick(&self, reading: &[String], alone: f64) -> f64 {
        self.user.and_then(|u| u.best(reading)).map_or(alone, |u| self.lexicon_best(reading).unwrap_or(alone).max(u))
    }

    /// The best score of the lexicon for the tones of `reading` left out; that of the colloquial rows only when there are no others.
    fn lexicon_best(&self, reading: &[String]) -> Option<f64> {
        let sids = self.tl.find_exact(&self.tl.reading_bodies(reading)?);
        let best = |colloq: bool| {
            let ranges = sids.iter().filter(|s| s.is_colloq() == colloq).map(|s| if colloq { self.base.colloq_entry(s.id()).1 } else { self.base.range(s.id()) });
            ranges.filter(|r| !r.is_empty()).map(|r| self.capped.cent(r.start).score).reduce(f64::max)
        };
        best(false).or_else(|| best(true).filter(|_| self.colloq))
    }

    /// The longer words of the user that start with what was typed; those the lexicon has as well may be far down there.
    fn collect_user_words(&self, segs: &[crate::flypy::FlySeg], tail_key: Option<char>, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        let Some(user) = self.user else { return };
        for t in user.longer(segs, tail_key, &self.tl, self.fkb) {
            let row = self.lexicon_row(t.reading, t.word);
            let ts = match row {
                Some((p, range)) => self.score_lex_entry(p, t.reading.to_vec(), range).0,
                None => self.score_user_word(t.reading, t.word, user),
            };
            if t.past && !ts.was_boosted {
                continue;
            }
            self.upsert(
                map,
                crate::flypy::FlypyCompletion {
                    word: t.word.to_string(),
                    span_len: t.reading.len(),
                    reading: t.reading.to_vec(),
                    score: ts.score,
                    learned_weight: ts.learned_weight,
                    learned_new: false,
                    exact_trailing: false,
                    is_lexicon_word: true,
                },
            );
        }
    }

    /// Where the lexicon has `word` under `reading`: in its own rows, or in the colloquial ones when they count.
    fn lexicon_row(&self, reading: &[String], word: &str) -> Option<(usize, std::ops::Range<usize>)> {
        let main_range = self.base.find(&self.base.ids(reading)).map(|rid| self.base.range(rid));
        let colloq_range = self.base.colloq_range(reading).filter(|_| self.colloq);
        main_range.into_iter().chain(colloq_range).find_map(|range| {
            let p = range.clone().find(|&p| self.capped.word_of(&self.capped.cent(p)) == word)?;
            Some((p, range))
        })
    }

    fn score_continuation(&self, w_next: &str, r_next: &[String], hit_lp: f64, wid: Option<u32>, exact_trailing: bool) -> crate::flypy::FlypyCompletion {
        let (lp, delta) = if self.scfg0.demote {
            self.capped.best_lp_delta_with(r_next, w_next, self.colloq).unwrap_or((hit_lp, 0.0))
        } else {
            (hit_lp, 0.0)
        };
        let d = delta - self.boost_delta_of(r_next, w_next);
        let prob = self.lm.prob_tri(self.scoring, self.cur_tri, self.cur_ctx, wid, pow10(lp));
        let rd_term = match (self.scfg0.reading, r_next.len()) {
            (Some(rd), 1) => rd.term(self.base, &r_next[0], w_next),
            _ => 0.0,
        };
        let total_score = self.decoded_prefix_score + decode_word_term(self.scoring.lam, prob, lp) - d + rd_term;
        let full_word = format!("{}{w_next}", self.decoded_text);
        let mut full_reading: Vec<String> = self.decoded.iter().flat_map(|x| x.reading.iter().cloned()).collect();
        full_reading.extend(r_next.iter().cloned());
        let lw = self.env0.learned_weight(&full_reading, &full_word);
        crate::flypy::FlypyCompletion {
            word: full_word,
            span_len: full_reading.len(),
            reading: full_reading,
            score: total_score,
            learned_weight: lw,
            learned_new: false,
            exact_trailing,
            is_lexicon_word: false,
        }
    }

    fn scan_prefix_buckets(&self, prefixes: &[Vec<u32>], cap: usize, exact_trailing: bool, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        let mut pool: Vec<(f64, usize, crate::flypy::TonelessSourceId)> = Vec::new();
        for prefix in prefixes {
            for (bkey, sids) in self.tl.find_prefix_buckets(prefix) {
                if bkey.len() <= prefix.len() {
                    continue;
                }
                for &sid in sids {
                    if sid.is_colloq() && !self.colloq {
                        continue;
                    }
                    let range = self.base.source_range(sid);
                    if !range.is_empty() {
                        for p in range.take(4) {
                            pool.push((self.capped.cent(p).score, p, sid));
                        }
                    }
                }
            }
        }
        top_k_sorted(&mut pool, cap, |a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, p, sid) in pool {
            let r_span = self.base.source_reading(sid);
            let range = self.base.source_range(sid);
            let (ts, w) = self.score_lex_entry(p, r_span.clone(), range);
            self.upsert(
                map,
                crate::flypy::FlypyCompletion {
                    word: w,
                    span_len: r_span.len(),
                    reading: r_span,
                    score: ts.score,
                    learned_weight: ts.learned_weight,
                    learned_new: false,
                    exact_trailing,
                    is_lexicon_word: true,
                },
            );
        }
    }

    /// The words of `segs` and one more syllable, of which only the first key is typed.
    fn items_with_tail(&self, segs: &[crate::flypy::FlySeg], tail_key: char) -> Vec<TonelessItem<'_>> {
        let own = self.user.map_or_else(Vec::new, |u| u.with_tail(segs, tail_key, &self.tl, self.fkb));
        let mut items = toneless_span_items(
            self.capped,
            self.tl.span_trailing_exact_combos(segs, tail_key, self.fkb),
            segs,
            segs.len() + 1,
            self.scfg0.learner.map(|x| x.0),
            &[],
            &own,
            0,
            crate::fuzzy::DELTA_SOUND,
            self.colloq,
            Some(PER_KEY),
        );
        // Then `own` has only the newest words of all the syllables the key can begin, and the one that sounds like an item can be missing.
        if own.len() >= crate::user_words::DECODE_PER_READING {
            let mut last: Option<(Arc<[String]>, f64)> = None; // the items of one sound follow each other
            for it in &mut items {
                if !last.as_ref().is_some_and(|(r, _)| crate::user_words::same_sound(r, &it.r_span)) {
                    last = Some((it.r_span.clone(), self.base_of_a_pick(&it.r_span, it.best)));
                }
                it.best = last.as_ref().map_or(it.best, |x| x.1);
            }
        }
        items
    }

    fn collect_trailing_exact(&self, segs: &[crate::flypy::FlySeg], tail_key: char, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        let n = segs.len();
        for it in &self.items_with_tail(segs, tail_key) {
            let ts = self.env0.score(it);
            if it.extra && !ts.was_boosted {
                continue;
            }
            self.upsert(
                map,
                crate::flypy::FlypyCompletion {
                    word: it.word.to_string(),
                    span_len: n + 1,
                    reading: it.r_span.to_vec(),
                    score: ts.score,
                    learned_weight: ts.learned_weight,
                    learned_new: false,
                    exact_trailing: true,
                    is_lexicon_word: true,
                },
            );
        }
        self.collect_new_words(segs, Some(tail_key), true, map);
    }

    fn collect_tail_lexicon(&self, segs: &[crate::flypy::FlySeg], tail_key: char, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        let n = segs.len();
        if self.decoded.len() < 2 || self.tail_start == 0 || self.tail_start >= n {
            return;
        }
        let tail_segs = &segs[self.tail_start..];
        let tail_before = format!("{}{}", self.before, self.tail_prefix_text);
        let tail_hist_key = context_key(&tail_before);
        let tail_learn_ctx = record_key(tail_hist_key.clone(), None);
        let mut scfg_tail = self.scfg0;
        scfg_tail.hist_key = &tail_hist_key;
        scfg_tail.learn_ctx = &tail_learn_ctx;
        let env_tail = TonelessScoreEnv::from_ctx(self.capped, self.lm, self.scoring, self.tail_ctx, self.tail_tri, scfg_tail);

        let mut tail_cands = Vec::new();
        for it in &self.items_with_tail(tail_segs, tail_key) {
            let ts_tail = env_tail.score(it);
            let mut full_reading = self.tail_prefix_reading.clone();
            full_reading.extend(it.r_span.iter().cloned());
            let full_word = format!("{}{}", self.tail_prefix_text, it.word);
            let full_lw = self.env0.learned_weight(&full_reading, &full_word);
            if it.extra && !ts_tail.was_boosted && full_lw == 0.0 {
                continue;
            }
            tail_cands.push(crate::flypy::FlypyCompletion {
                word: full_word,
                span_len: full_reading.len(),
                reading: full_reading,
                score: self.tail_prefix_score + ts_tail.score,
                learned_weight: full_lw,
                learned_new: false,
                exact_trailing: true,
                is_lexicon_word: true,
            });
        }
        for &(reading_nw, word, wt) in self.new_words {
            if wt >= crate::learn::ACTIVE && self.tl.reading_matches_segs_and_tail(reading_nw, tail_segs, tail_key, self.fkb) && !self.base.has_with(reading_nw, word, self.colloq) && !self.is_users(reading_nw, word) {
                let ts_tail = env_tail.score(&newword_toneless_item(reading_nw, word, wt));
                let mut full_reading = self.tail_prefix_reading.clone();
                full_reading.extend(reading_nw.iter().cloned());
                let full_word = format!("{}{word}", self.tail_prefix_text);
                let full_lw = self.env0.learned_weight(&full_reading, &full_word);
                tail_cands.push(crate::flypy::FlypyCompletion {
                    word: full_word,
                    span_len: full_reading.len(),
                    reading: full_reading,
                    score: self.tail_prefix_score + ts_tail.score,
                    learned_weight: full_lw,
                    learned_new: false,
                    exact_trailing: true,
                    is_lexicon_word: true,
                });
            }
        }
        tail_cands.sort_by(crate::flypy::FlypyCompletion::cmp_rank);
        for c in tail_cands.into_iter().take(4) {
            self.upsert(map, c);
        }
    }

    fn collect_bigram_continuations(
        &self,
        min_len: usize,
        max_len: usize,
        allowed_bodies: Option<&[u32]>,
        single_cap: usize,
        multi_cap: usize,
        map: &mut HashMap<String, crate::flypy::FlypyCompletion>,
    ) {
        if self.cur_ctx.idx.is_none() || (single_cap == 0 && multi_cap == 0) {
            return;
        }
        let scores = self.lm.scores(self.scoring, self.cur_ctx);
        let mut scratch = RunScratch::default();
        let mut single_hits: Vec<(f64, u32, Spot)> = Vec::new();
        let mut multi_hits: Vec<(f64, u32, Spot)> = Vec::new();
        let mut push_hit = |wid: u32, sc: f64, hit: Spot| {
            if hit.len == 1 {
                if single_cap > 0 {
                    single_hits.push((sc, wid, hit));
                }
            } else if multi_cap > 0 {
                multi_hits.push((sc, wid, hit));
            }
        };
        if let Some(bodies) = allowed_bodies {
            self.idx.seen_under(&scores, bodies, min_len..=max_len, |s| self.tl.syl_body(s), &mut scratch, &mut push_hit);
        } else {
            const PREFILTER_CAP: usize = 512;
            let mut seen_top: Vec<(u32, u32)> = scores.ctx.seen().filter(|&(wid, _)| wid >= 2).collect();
            if seen_top.len() > PREFILTER_CAP {
                seen_top.select_nth_unstable_by(PREFILTER_CAP - 1, |a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                seen_top.truncate(PREFILTER_CAP);
            }
            for (wid, k) in seen_top {
                if let Some((sc, hit)) = self.idx.continuation(&scores, wid, k, &(min_len..=max_len), &mut scratch) {
                    push_hit(wid, sc, hit);
                }
            }
        }
        top_k_sorted(&mut single_hits, single_cap, cmp_bg_hit);
        top_k_sorted(&mut multi_hits, multi_cap, cmp_bg_hit);
        for (_, wid, spot) in single_hits.into_iter().chain(multi_hits) {
            let hit = self.idx.hit_of(&spot);
            let w_next = self.idx.hword(hit);
            let r_next = self.idx.reading_names(hit);
            let exact_trailing = allowed_bodies.is_some() && r_next.len() == 1;
            let comp = self.score_continuation(&w_next, &r_next, self.idx.hlp(hit), Some(wid), exact_trailing);
            self.upsert(map, comp);
        }
    }

    fn collect_single_syl_ctx_recall(&self, first_bodies: &[u32], map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        if self.scfg0.hist_key == crate::learn::SENTINEL || self.env0.ctx.idx.is_none() {
            return;
        }
        let scores = self.lm.scores(self.scoring, self.env0.ctx);
        let mut ctx_hits: Vec<(f64, u32, Spot)> = Vec::new();
        self.idx.seen_under(&scores, first_bodies, 2..=self.base.max_len, |s| self.tl.syl_body(s), &mut RunScratch::default(), |wid, sc, hit| ctx_hits.push((sc, wid, hit)));
        top_k_sorted(&mut ctx_hits, 16, cmp_bg_hit);
        for (_, _, spot) in ctx_hits {
            let hit = self.idx.hit_of(&spot);
            let w_next = self.idx.hword(hit);
            let r_next = self.idx.reading_names(hit);
            if let Some(rid) = self.base.find(&self.base.ids(&r_next)) {
                let range = self.base.range(rid);
                if let Some(p) = range.clone().find(|&p| self.capped.word_of(&self.capped.cent(p)) == w_next) {
                    let (ts, w) = self.score_lex_entry(p, r_next.clone(), range);
                    self.upsert(
                        map,
                        crate::flypy::FlypyCompletion {
                            word: w,
                            span_len: r_next.len(),
                            reading: r_next,
                            score: ts.score,
                            learned_weight: ts.learned_weight,
                            learned_new: false,
                            exact_trailing: false,
                            is_lexicon_word: true,
                        },
                    );
                }
            }
        }
    }

    fn collect_new_words(&self, segs: &[crate::flypy::FlySeg], tail_key: Option<char>, exact_trailing: bool, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        for &(reading_nw, word, wt) in self.new_words {
            if wt < crate::learn::ACTIVE {
                continue;
            }
            let matched = if exact_trailing {
                tail_key.is_some_and(|tk| self.tl.reading_matches_segs_and_tail(reading_nw, segs, tk, self.fkb))
            } else {
                self.tl.reading_has_prefix_segs(reading_nw, segs, tail_key, self.fkb)
            };
            if matched && !self.base.has_with(reading_nw, word, self.colloq) && !self.is_users(reading_nw, word) {
                let ts = self.env0.score(&newword_toneless_item(reading_nw, word, wt));
                self.upsert(
                    map,
                    crate::flypy::FlypyCompletion {
                        word: word.to_string(),
                        span_len: reading_nw.len(),
                        reading: reading_nw.to_vec(),
                        score: ts.score,
                        learned_weight: ts.learned_weight,
                        learned_new: true,
                        exact_trailing,
                        is_lexicon_word: true,
                    },
                );
            }
        }
    }

    fn recall_learned(&self, segs: &[crate::flypy::FlySeg], trailing_key: Option<char>, predict_on: bool, map: &mut HashMap<String, crate::flypy::FlypyCompletion>) {
        let Some((ln, today, _)) = self.scfg0.learner else { return };
        if ln.is_empty() {
            return;
        }
        let n = segs.len();
        let flat_decoded_reading: Vec<&str> = self.decoded.iter().flat_map(|d| d.reading.iter().map(String::as_str)).collect();
        let mut lw_cache: HashMap<&[String], (Level, Vec<(&str, f64)>)> = HashMap::new();
        for r in ln.context_records(self.scfg0.learn_ctx) {
            if self.scfg0.hist_key == crate::learn::SENTINEL && is_single(&r.word) {
                continue;
            }
            if crate::learn::decayed(r, today) < crate::learn::ACTIVE {
                continue;
            }
            let matches_reading = match trailing_key {
                Some(tk) => self.tl.reading_matches_segs_and_tail(&r.reading, segs, tk, self.fkb) || (predict_on && self.tl.reading_has_prefix_segs(&r.reading, segs, Some(tk), self.fkb)),
                None => predict_on && self.tl.reading_has_prefix_segs(&r.reading, segs, None, self.fkb),
            };
            if !matches_reading {
                continue;
            }
            let (lv, ws) = lw_cache.entry(r.reading.as_slice()).or_insert_with(|| {
                if (self.scfg0.hist_key == crate::learn::SENTINEL && !self.scfg0.allow_sstart_multi) || !ln.has_reading(&r.reading) {
                    (Level::Global, Vec::new())
                } else {
                    ln.lookup(self.scfg0.learn_ctx, &r.reading, today)
                }
            });
            let lw = ws.iter().find(|(w, _)| *lv != Level::Global && *w == r.word).map_or(0.0, |&(_, wt)| wt);
            if lw <= 0.0 || map.get(&r.word).is_some_and(|e| e.learned_weight >= lw) {
                continue;
            }
            if self.capped.gives_way(self.user, *lv, self.scfg0.learn_ctx, &r.reading, &r.word, self.colloq) {
                continue;
            }
            let exact_tr = trailing_key.is_some() && r.reading.len() == n + 1;
            // One of the user is there already, with what was learned about it.
            let row = self.lexicon_row(&r.reading, &r.word);
            let mut inserted = row.is_some();
            if let Some((p, range)) = row {
                let ts = self.score_lex_entry(p, r.reading.clone(), range).0;
                self.upsert(
                    map,
                    crate::flypy::FlypyCompletion {
                        word: r.word.clone(),
                        span_len: r.reading.len(),
                        reading: r.reading.clone(),
                        score: ts.score,
                        learned_weight: lw,
                        learned_new: false,
                        exact_trailing: exact_tr,
                        is_lexicon_word: true,
                    },
                );
            }
            if !inserted
                && r.word.starts_with(&self.decoded_text)
                && r.reading.len() > n
                && r.reading[..n].iter().map(String::as_str).eq(flat_decoded_reading.iter().copied())
            {
                let w_next = &r.word[self.decoded_text.len()..];
                let r_next = &r.reading[n..];
                if let Some((lp, _)) = self.capped.best_lp_delta_with(r_next, w_next, self.colloq) {
                    let wid = self.capped.model_id(self.lm, w_next);
                    let mut comp = self.score_continuation(w_next, r_next, lp, wid, exact_tr);
                    comp.learned_weight = lw;
                    self.upsert(map, comp);
                    inserted = true;
                }
            }
            if !inserted
                && self.decoded.len() >= 2
                && self.tail_start > 0
                && self.tail_start < n
                && r.word.starts_with(&self.tail_prefix_text)
                && r.reading.len() > self.tail_start
                && r.reading[..self.tail_start]
                    .iter()
                    .map(String::as_str)
                    .eq(self.tail_prefix_reading.iter().map(String::as_str))
            {
                let w_tail = &r.word[self.tail_prefix_text.len()..];
                let r_tail = &r.reading[self.tail_start..];
                if let Some((lp, delta)) = self.capped.best_lp_delta_with(r_tail, w_tail, self.colloq) {
                    let wid = self.capped.model_id(self.lm, w_tail);
                    let prob = self.lm.prob_tri(self.scoring, self.tail_tri, self.tail_ctx, wid, pow10(lp));
                    let rd_term = match (self.scfg0.reading, r_tail.len()) {
                        (Some(rd), 1) => rd.term(self.base, &r_tail[0], w_tail),
                        _ => 0.0,
                    };
                    let tail_sc = decode_word_term(self.scoring.lam, prob, lp) - (if self.scfg0.demote { delta } else { 0.0 }) + rd_term;
                    self.upsert(
                        map,
                        crate::flypy::FlypyCompletion {
                            word: r.word.clone(),
                            span_len: r.reading.len(),
                            reading: r.reading.clone(),
                            score: self.tail_prefix_score + tail_sc,
                            learned_weight: lw,
                            learned_new: false,
                            exact_trailing: exact_tr,
                            is_lexicon_word: true,
                        },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod toneless_by_copy;

#[cfg(test)]
pub(crate) mod tests {
    use super::test_tri as tri_bytes;
    use super::*;
    use crate::Lexicon;

    /// Vocab `<s> </s> a b`; contexts `<s>` (total 5: a 3, b 2) and `a` (total 4: `</s>` 2).
    pub(super) fn tiny() -> Vec<u8> {
        let mut b = b"SJLM0001".to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(10u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "a", "b"] {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            b.extend(u.to_le_bytes());
        }
        b.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            b.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            b.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            b.extend(o.to_le_bytes());
        }
        b.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            b.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            b.extend(c.to_le_bytes());
        }
        b
    }

    /// Python `f"{x:g}"` (the summary line's beta).
    #[test]
    fn fmt_g_matches_python() {
        for (x, want) in [(1.0, "1"), (0.5, "0.5"), (0.0, "0"), (0.25, "0.25"), (0.75, "0.75"), (0.123456789, "0.123457"), (0.0001, "0.0001"), (0.00001234, "1.234e-05"), (1e-5, "1e-05"), (0.999999999, "1")] {
            assert_eq!(fmt_g(x), want, "{x}");
        }
    }

    #[test]
    fn scores_follow_the_formulas() {
        let lm = Lm::parse(&tiny()).unwrap();
        let back = 1.0 - ((3.0 - 0.75) + (2.0 - 0.75)) / 5.0;
        // seen bigram, unseen next word, context without entries, unknown word
        assert_eq!(lm.prob("<s>", "a", 0.1), (3.0 - 0.75) / 5.0 + back * 0.1);
        assert_eq!(lm.prob("a", "b", 0.1), (1.0 - (2.0 - 0.75) / 4.0) * 0.1);
        assert_eq!(lm.prob("b", "a", 0.1), 0.1);
        assert_eq!(lm.prob("zzz", "qqq", 0.1), 0.1);
        let p_eos: f64 = 4.0 / 10.0;
        assert_eq!(lm.eos(0.5, "a"), 0.5 * ((2.0 - 0.75) / 4.0 + (1.0 - (2.0 - 0.75) / 4.0) * p_eos).log10());
        assert_eq!(lm.eos(0.5, "b"), 0.5 * p_eos.log10());
        assert_eq!((lm.count("a"), lm.count("<s>"), lm.count("zzz"), lm.total()), (6, 0, 0, 10));
    }

    /// Classes of the tiny model (K 2, so 5 classes; `<s>` is 3 and `</s>` is 4): a 0, b 1. Emission a 0.6, b 0.4.
    const MU: f64 = 0.75;
    fn pc() -> Vec<f64> {
        (0..25).map(|i| 0.01 * (i + 1) as f64).collect()
    }
    fn tiny_classes(model: &[u8]) -> Vec<u8> {
        test_classes(model, 2, MU, &[3, 4, 0, 1], &[1.0, 1.0, 0.6, 0.4], &pc())
    }
    fn classed() -> Lm {
        Lm::parse_with_classes(&tiny(), &tiny_classes(&tiny())).unwrap()
    }
    /// The class term as the spec writes it, with the operation order of lm.py.
    fn class_p(back: f64, pb: f64, cv: usize, cw: usize, emit: f64) -> f64 {
        back * ((1.0 - MU) * pb + MU * pc()[cv * 5 + cw] * emit)
    }

    /// S2k 4.2 on the tiny model: kept bigrams are untouched; every other pair (also `b`, which has no
    /// context entry) gets the class term, `back` being 1 there; a word without a class or without an id keeps `back * pb`.
    #[test]
    fn class_term_applies_to_unkept_pairs_only() {
        let lm = classed();
        let back_a = 1.0 - (2.0 - 0.75) / 4.0;
        assert_eq!(lm.prob("<s>", "a", 0.1), (3.0 - 0.75) / 5.0 + (1.0 - (3.0 - 0.75 + 2.0 - 0.75) / 5.0) * 0.1, "kept bigram unchanged");
        assert_eq!(lm.prob("a", "b", 0.1), class_p(back_a, 0.1, 0, 1, 0.4), "context without this entry: back * class mix");
        assert_eq!(lm.prob("b", "a", 0.1), class_p(1.0, 0.1, 1, 0, 0.6), "context without entries: back is 1");
        assert_ne!(lm.prob("b", "a", 0.1), 0.1);
        assert_eq!(lm.prob("zzz", "a", 0.1), 0.1, "unknown previous word");
        assert_eq!(lm.prob("b", "qqq", 0.1), 0.1, "unknown word");
        let p_eos: f64 = 4.0 / 10.0;
        assert_eq!(lm.eos(0.5, "a"), 0.5 * ((2.0 - 0.75) / 4.0 + back_a * p_eos).log10(), "kept </s> unchanged");
        assert_eq!(lm.eos(0.5, "b"), 0.5 * class_p(1.0, p_eos, 1, 4, 1.0).log10(), "eos goes through the class term");
        assert_eq!(lm.word(0.5, "b", "a", -1.0), 0.5 * class_p(1.0, 10f64.powf(-1.0), 1, 0, 0.6).log10() + 0.5 * -1.0);
        let c = lm.context_of("b");
        assert_eq!(lm.word_by_id(0.5, c, lm.word_id("a"), -1.0), lm.word(0.5, "b", "a", -1.0), "word_by_id is the same function");
        // A model without classes is the old arithmetic (--no-classes).
        let plain = Lm::parse(&tiny()).unwrap();
        assert_eq!(plain.prob("b", "a", 0.1), 0.1);
    }

    /// The decoder's word terms and both closing terms (sentence end, a fixed next word) use the class term.
    #[test]
    fn decoder_goes_through_the_class_term() {
        let lm = classed();
        let lex = Arc::new(Lexicon::parse(TINY_LEX).unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let syls = ["ㄅ".to_string()];
        let run = |end| decode_segment_learned(&capped, &syls, &lm, 0.5, "<s>", end, 64, None, true).unwrap();
        let score = |v: &[Scored], w: &str| v.iter().find(|(_, ws)| ws[0].0 == w).unwrap().0;
        let eos = run(End::Eos);
        assert_eq!(score(&eos, "b"), lm.word(0.5, "<s>", "b", -2.0) + WORD_PEN + lm.eos(0.5 * EOS_SCALE, "b"));
        assert_eq!(score(&eos, "a"), lm.word(0.5, "<s>", "a", -1.0) + WORD_PEN + lm.eos(0.5 * EOS_SCALE, "a"));
        let next = run(End::Next { word: "a", lp: -1.0, delta: 0.0 });
        assert_eq!(score(&next, "b"), (lm.word(0.5, "<s>", "b", -2.0) + WORD_PEN) + (lm.word(0.5, "b", "a", -1.0) + WORD_PEN));
        // Starting from `b` (no context entry): the first word itself is class-scored.
        let from_b = decode_segment_learned(&capped, &syls, &lm, 0.5, "b", End::Eos, 64, None, true).unwrap();
        assert_eq!(score(&from_b, "a"), lm.word(0.5, "b", "a", -1.0) + WORD_PEN + lm.eos(0.5 * EOS_SCALE, "a"));
    }

    /// `with_reading` adds LAMBDA * max(t, -CAP) to the score of a single-character word's path, so a rare reading can lose the first place; the sandhi
    /// reading of 一 costs nothing; a lexicon without it, or with `set_reading_active(false)`, is the decoder as it was.
    #[test]
    fn reading_decode_adds_the_term_to_the_path_score() {
        use crate::reading::{CAP, LAMBDA};
        let lm = Lm::parse(&tiny()).unwrap();
        // a: best reading x, rare reading y (t -1.1); b has only y; 乙 reads ㄧˊ rarely (t -5.5, clipped to -CAP); 一 reads ㄧˊ as a sandhi reading.
        let text = "x a -0.1\ny a -1.2\ny b -1.5\nㄧ 一 -0.1\nㄧˊ 一 -3.0\nㄧ 乙 -0.5\nㄧˊ 乙 -6.0\n";
        let capped = || {
            let (lex, rd) = crate::reading::test_support::built(text, None, "");
            (CappedLexicon::new(Arc::new(lex), "", &lm, Some(&Demote::parse("").unwrap())).unwrap(), rd)
        };
        let (off, on) = (capped().0, { let (c, rd) = capped(); c.with_reading(rd) });
        let run = |c: &CappedLexicon, s: &str| -> Vec<(f64, String)> {
            decode_segment_learned(c, &[s.to_string()], &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap().into_iter().map(|(sc, ws)| (sc, ws[0].0.to_string())).collect()
        };
        let score = |v: &[(f64, String)], w: &str| v.iter().find(|(_, x)| x == w).unwrap().0;
        let (o, n) = (run(&off, "y"), run(&on, "y"));
        assert_eq!(o[0].1, "a", "premise: without the term the common reading's word wins");
        assert_eq!(n[0].1, "b", "the rare reading of a loses the first place");
        assert!((score(&n, "a") - (score(&o, "a") + LAMBDA * -1.1)).abs() < 1e-9);
        assert!((score(&n, "b") - score(&o, "b")).abs() < 1e-12, "b's only reading: its own best, 0");
        let (o, n) = (run(&off, "ㄧˊ"), run(&on, "ㄧˊ"));
        assert!((score(&n, "一") - score(&o, "一")).abs() < 1e-12, "the sandhi reading is free");
        assert!((score(&n, "乙") - (score(&o, "乙") - LAMBDA * CAP)).abs() < 1e-9, "clipped at -CAP");
        // the switch alone changes nothing about a reading with no single-character word, or a word the lexicon has one reading of
        assert_eq!(run(&off, "x").iter().map(|r| r.0.to_bits()).collect::<Vec<_>>(), run(&on, "x").iter().map(|r| r.0.to_bits()).collect::<Vec<_>>());
        // the evaluation switch: off, every score is bit for bit the decoder without a table; on again, the term is back
        on.set_reading_active(false);
        let bits = |c: &CappedLexicon| run(c, "y").iter().map(|r| (r.0.to_bits(), r.1.clone())).collect::<Vec<_>>();
        assert_eq!(bits(&on), bits(&off));
        on.set_reading_active(true);
        assert_ne!(bits(&on), bits(&off));
    }

    /// `RecurGrams::from_text` keeps only pairs of two Han characters out of the last `RECUR_CHARS` scalar values.
    #[test]
    fn recur_grams_hold_the_han_pairs_of_the_last_64_chars() {
        let n = |t: &str| RecurGrams::from_text(t).len();
        assert!(RecurGrams::from_text("").is_empty());
        assert!(RecurGrams::from_text("甲").is_empty());
        assert_eq!(n("甲乙"), 1);
        // ASCII, digits, punctuation and an emoji break the pairs; a 4-byte Han character (U+20000) is one character.
        assert_eq!(n("甲a乙丙1丁，戊😀己\u{20000}庚"), 3, "乙丙, 己𠀀 and 𠀀庚");
        // Only the last 64 characters are read: 64 distinct Han characters give at most 63 pairs, a first one outside them is not a pair.
        let han: String = (0..70).map(|i| char::from_u32(0x4E00 + i).unwrap()).collect();
        assert_eq!(n(&han), 63);
        let g = RecurGrams::from_text(&han);
        assert!(!g.pairs.contains(&('\u{4E00}', '\u{4E01}')) && g.pairs.contains(&('\u{4E06}', '\u{4E07}')));
    }

    /// docs/spec/semantic-rerank.md §3.1.1: the pool weight is `POOL_RECUR_GAMMA` per recurring position of the string, only for a context of at least
    /// `POOL_RECUR_MIN_CHARS` scalar values after the `RECUR_CHARS` cut (counted in scalar values: an emoji of five is five); an empty set gives 0.
    #[test]
    fn pool_bonus_needs_32_scalar_values_and_counts_positions() {
        let ctx = |n: usize| RecurGrams::from_text(&format!("{}甲乙", "a".repeat(n - 2)));
        assert_eq!((POOL_RECUR_GAMMA, POOL_RECUR_MIN_CHARS), (2.0, 32));
        assert_eq!(ctx(31).pool_bonus("甲乙"), 0.0, "31 scalar values");
        assert_eq!(ctx(32).pool_bonus("甲乙"), POOL_RECUR_GAMMA);
        assert_eq!(ctx(32).pool_bonus("甲乙甲乙"), 2.0 * POOL_RECUR_GAMMA, "two positions (乙甲 is not in the set)");
        assert_eq!(ctx(32).pool_bonus("丙丁"), 0.0);
        assert_eq!(ctx(32).pool_bonus(""), 0.0);
        // A long text: only the last 64 count, and they are 64 >= 32.
        assert_eq!(RecurGrams::from_text(&format!("甲乙{}", "丙".repeat(70))).pool_bonus("甲乙"), 0.0, "the pair was cut off");
        assert_eq!(RecurGrams::from_text(&format!("甲乙{}", "a".repeat(62))).pool_bonus("甲乙"), POOL_RECUR_GAMMA, "64 after the cut");
        // An empty set, however long the context.
        let ascii = RecurGrams::from_text(&"a".repeat(40));
        assert!(ascii.is_empty());
        assert_eq!(ascii.pool_bonus("甲乙"), 0.0);
        assert_eq!(RecurGrams::default().pool_bonus("甲乙"), 0.0);
        // Scalar values, not grapheme clusters: a family emoji (man ZWJ woman ZWJ girl) is five.
        let fam = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        assert_eq!(fam.chars().count(), 5);
        assert_eq!(RecurGrams::from_text(&format!("甲乙{}", fam.repeat(6))).pool_bonus("甲乙"), POOL_RECUR_GAMMA, "2 + 30");
        assert_eq!(RecurGrams::from_text(&format!("甲乙{}aaaa", fam.repeat(5))).pool_bonus("甲乙"), 0.0, "2 + 29");
    }

    /// `pool_order`: by `ng + bonus` descending, ties in the decoder's order; `None` for every case the pool stays as it is, never a panic.
    #[test]
    fn pool_order_sorts_stably_and_refuses_what_it_cannot_order() {
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, 2.0, 0.0], &[]), Some((vec![1, 0, 2], vec![0.0, -1.0, -3.0])));
        // Ties keep the decoder's order (2 and 0 tie at -1, 1 and 3 at -2).
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0, -2.0], &[0.0, 0.0, 2.0, 0.0], &[]).unwrap().0, [0, 2, 1, 3]);
        // A weight that leaves the order as it is still gives the new scores.
        assert_eq!(pool_order(&[-1.0, -2.0], &[2.0, 0.0], &[]), Some((vec![0, 1], vec![1.0, -2.0])));
        assert_eq!(pool_order(&[-1.0, -2.0], &[0.0, 0.0], &[]), None, "every weight 0");
        assert_eq!(pool_order(&[-1.0, -2.0], &[-0.0, 0.0], &[]), None, "-0 is 0");
        assert_eq!(pool_order(&[-1.0], &[2.0], &[]), None, "one candidate");
        assert_eq!(pool_order(&[], &[], &[]), None);
        assert_eq!(pool_order(&[-1.0, -2.0], &[0.0, 2.0, 0.0], &[]), None, "lengths differ");
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, 2.0], &[]), None, "lengths differ");
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(pool_order(&[-1.0, bad, -3.0], &[0.0, 2.0, 0.0], &[]), None, "ng {bad}");
            assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, bad, 0.0], &[]), None, "bonus {bad}");
        }
        assert_eq!(pool_order(&[f64::MAX, -2.0], &[f64::MAX, 0.0], &[]), None, "overflows to infinity");
        // The new first is masked: not reordered. A masked candidate elsewhere does not matter.
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, 2.0, 0.0], &[false, true, false]), None);
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, 2.0, 0.0], &[false, false, true]).unwrap().0, [1, 0, 2]);
        assert_eq!(pool_order(&[-1.0, -2.0, -3.0], &[0.0, 2.0, 0.0], &[false]).unwrap().0, [1, 0, 2], "a missing entry is false");
    }

    /// The recurrence term: a pair inside a word or across a word boundary of the path counts, the first word of a segment has no boundary,
    /// and `None` or an empty set is bit for bit the decoder without the argument.
    #[test]
    fn recurrence_term_reorders_homophones_and_none_is_the_old_decode() {
        let lm = Lm::parse(&tiny()).unwrap();
        let decode = |lex: &str, syls: &[&str], g: Option<&RecurGrams>| {
            let lex = Arc::new(Lexicon::parse(lex).unwrap());
            let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
            let syls: Vec<String> = syls.iter().map(|s| s.to_string()).collect();
            let r = decode_segment_fuzzy(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true, 0, crate::fuzzy::DELTA_SOUND, g, None, None).unwrap();
            r.into_iter().map(|(s, ws)| (s, ws.iter().map(|w| w.0.to_string()).collect::<String>(), ws.iter().map(|w| w.2).sum::<f64>())).collect::<Vec<_>>()
        };
        let text = |r: &[(f64, String, f64)]| -> Vec<String> { r.iter().map(|x| x.1.clone()).collect() };
        // Inside a word: two two-syllable homophones of equal score.
        let within = "ㄧ-ㄨ 甲丙 -1.0\nㄧ-ㄨ 乙丁 -1.0\n";
        let (a, b) = (RecurGrams::from_text("乙丁"), RecurGrams::from_text("甲丙"));
        assert_eq!(text(&decode(&within, &["ㄧ", "ㄨ"], Some(&a)))[0], "乙丁");
        assert_eq!(text(&decode(&within, &["ㄧ", "ㄨ"], Some(&b)))[0], "甲丙");
        // A pair counts at every position it stands: 乙丁乙丁 gains two RECUR_BETA (丁乙 is not in the set).
        let twice = decode(within, &["ㄧ", "ㄨ", "ㄧ", "ㄨ"], Some(&a));
        let plain = decode(within, &["ㄧ", "ㄨ", "ㄧ", "ㄨ"], None);
        assert_eq!(twice[0].1, "乙丁乙丁");
        let gain = twice[0].0 - plain.iter().find(|x| x.1 == "乙丁乙丁").unwrap().0;
        assert!((gain - 2.0 * RECUR_BETA).abs() < 1e-9, "two positions, two RECUR_BETA: {gain}");
        // Across a boundary only: one-syllable words, the pair (乙, 丙) joins two words.
        let across = "ㄧ 甲 -1.0\nㄧ 乙 -1.0\nㄨ 丙 -1.0\nㄨ 丁 -1.0\n";
        let g = RecurGrams::from_text("乙丙");
        let r = decode(across, &["ㄧ", "ㄨ"], Some(&g));
        assert_eq!(text(&r)[0], "乙丙");
        let plain = decode(across, &["ㄧ", "ㄨ"], None);
        let gain = r[0].0 - plain.iter().find(|x| x.1 == "乙丙").unwrap().0;
        assert!((gain - RECUR_BETA).abs() < 1e-9, "one pair, one RECUR_BETA: {gain}");
        // The path's delta holds the gain (what `Engine::total_score` and the rerank job read).
        assert!((r[0].2 + RECUR_BETA).abs() < 1e-9);
        // The first word of the segment has nothing on its left: a pair (乙, 丙) does not help 丙 alone, nor 乙 count a left neighbour.
        let single = "ㄨ 丙 -1.0\nㄨ 丁 -1.0\n";
        let before = decode(single, &["ㄨ"], None);
        let after = decode(single, &["ㄨ"], Some(&RecurGrams::from_text("乙丙")));
        assert_eq!(before.iter().map(|r| r.0.to_bits()).collect::<Vec<_>>(), after.iter().map(|r| r.0.to_bits()).collect::<Vec<_>>());
        // None and an empty set: the old arithmetic, bit for bit.
        let bits = |r: &[(f64, String, f64)]| r.iter().map(|(s, w, d)| (s.to_bits(), w.clone(), d.to_bits())).collect::<Vec<_>>();
        let old = bits(&decode(across, &["ㄧ", "ㄨ"], None));
        assert_eq!(old, bits(&decode(across, &["ㄧ", "ㄨ"], Some(&RecurGrams::from_text("")))));
        assert_eq!(old, bits(&decode(across, &["ㄧ", "ㄨ"], Some(&RecurGrams::from_text("乙")))));
        // The old entry point is the same decode.
        let lex = Arc::new(Lexicon::parse(across).unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let syls = ["ㄧ".to_string(), "ㄨ".to_string()];
        let wrapped = decode_segment_learned(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        let wrapped: Vec<_> = wrapped.into_iter().map(|(s, ws)| (s, ws.iter().map(|w| w.0.to_string()).collect::<String>(), ws.iter().map(|w| w.2).sum::<f64>())).collect();
        assert_eq!(old, bits(&wrapped));
    }

    /// A table of `rows` (word, reading with spaces) over `lex_text`, at `value` (`None`: no table at all). -> the n-best as (score, text, summed delta).
    fn boosted(lex_text: &str, rows: &[(&str, &str)], value: Option<f64>, syls: &[&str], beam: usize, fuzzy: u32) -> Vec<(f64, String, f64)> {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let text: String = rows.iter().map(|(w, r)| format!("{w}\t{r}\tbase\tn\n")).collect();
        let capped = match value {
            Some(v) => {
                let c = capped.with_word_boost(&WordBoost::new(WordBoost::parse_rows(&text).unwrap(), &text));
                c.set_word_boost(true, v);
                c
            }
            None => capped,
        };
        let syls: Vec<String> = syls.iter().map(|s| s.to_string()).collect();
        let r = decode_segment_fuzzy(&capped, &syls, &lm, 0.5, "<s>", End::Eos, beam, None, true, fuzzy, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
        r.into_iter().map(|(s, ws)| (s, ws.iter().map(|w| w.0.to_string()).collect::<String>(), ws.iter().map(|w| w.2).sum::<f64>())).collect()
    }

    /// docs/spec/decoder.md §4.8: each use of a table row on a path adds the value once, in the word's delta; a word that is not in the table, or
    /// the table's word under another reading, gains nothing; no table, the switch off and the value 0 are the same decode bit for bit.
    #[test]
    fn word_boost_adds_the_value_per_use_and_only_to_the_table_rows() {
        let lex = "ㄧ-ㄨ 甲丙 -1.0\nㄧ-ㄨ 乙丁 -1.5\nㄨ-ㄧ 乙丁 -1.0\nㄨ-ㄧ 丙甲 -1.0\n";
        let rows = [("乙丁", "ㄧ ㄨ")];
        let score = |r: &[(f64, String, f64)], t: &str| r.iter().find(|x| x.1 == t).unwrap_or_else(|| panic!("no path {t}")).0;
        let plain = boosted(lex, &rows, None, &["ㄧ", "ㄨ"], 64, 0);
        assert_eq!(plain[0].1, "甲丙", "premise: the table's word is second");
        let on = boosted(lex, &rows, Some(1.5), &["ㄧ", "ㄨ"], 64, 0);
        assert_eq!(on[0].1, "乙丁");
        assert!((score(&on, "乙丁") - score(&plain, "乙丁") - 1.5).abs() < 1e-9, "one use, one value");
        assert_eq!(score(&on, "甲丙").to_bits(), score(&plain, "甲丙").to_bits(), "a word that is not in the table");
        assert!((on[0].2 + 1.5).abs() < 1e-9, "the path's delta holds the gain (what total_score and the rerank job read)");
        // Twice on one path: two values.
        let (p2, o2) = (boosted(lex, &rows, None, &["ㄧ", "ㄨ", "ㄧ", "ㄨ"], 64, 0), boosted(lex, &rows, Some(1.5), &["ㄧ", "ㄨ", "ㄧ", "ㄨ"], 64, 0));
        assert!((score(&o2, "乙丁乙丁") - score(&p2, "乙丁乙丁") - 3.0).abs() < 1e-9);
        // The same word under the reading the table does not name.
        let (pr, or) = (boosted(lex, &rows, None, &["ㄨ", "ㄧ"], 64, 0), boosted(lex, &rows, Some(1.5), &["ㄨ", "ㄧ"], 64, 0));
        assert_eq!(pr, or, "ㄨ-ㄧ 乙丁 is not the row");
        // No table, the switch off, the value 0, a table of other words: the old decode, bit for bit.
        let bits = |r: Vec<(f64, String, f64)>| r.into_iter().map(|(s, w, d)| (s.to_bits(), w, d.to_bits())).collect::<Vec<_>>();
        let old = bits(plain);
        assert_eq!(old, bits(boosted(lex, &rows, Some(0.0), &["ㄧ", "ㄨ"], 64, 0)));
        assert_eq!(old, bits(boosted(lex, &[("丙甲", "ㄨ ㄧ")], Some(1.5), &["ㄧ", "ㄨ"], 64, 0)));
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::new(Arc::new(Lexicon::parse(lex).unwrap()), "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let text = "乙丁\tㄧ ㄨ\tbase\tn\n";
        let capped = capped.with_word_boost(&WordBoost::new(WordBoost::parse_rows(text).unwrap(), text));
        capped.set_word_boost(false, 1.5);
        assert_eq!(capped.word_boost_tag(), None, "off: no mark");
        let syls = ["ㄧ".to_string(), "ㄨ".to_string()];
        let off = decode_segment_fuzzy(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true, 0, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
        assert_eq!(old, bits(off.into_iter().map(|(s, ws)| (s, ws.iter().map(|w| w.0.to_string()).collect::<String>(), ws.iter().map(|w| w.2).sum::<f64>())).collect()));
        // The mark: the file's hash, and the value only off the default.
        let sha8 = &crate::eval::sha256_hex(text.as_bytes())[..8];
        capped.set_word_boost(true, WORD_BOOST);
        assert_eq!(capped.word_boost_tag(), Some(format!("+wb:{sha8}")));
        capped.set_word_boost(true, 1.25);
        assert_eq!(capped.word_boost_tag(), Some(format!("+wb:{sha8}:b1.25")));
    }

    /// The boost is in the beam (docs/spec/decoder.md §4.8), not added to finished paths: with a beam of 1 the first step keeps only the better of
    /// 甲 and 乙, so without the table 乙丙 is never built; with 乙 boosted past 甲 it is the path kept, and 甲丙 the one pruned. A wide beam has both.
    #[test]
    fn word_boost_changes_what_the_beam_prunes() {
        let lex = "ㄧ 甲 -1.0\nㄧ 乙 -2.0\nㄨ 丙 -1.0\n";
        let rows = [("乙", "ㄧ")];
        let texts = |r: Vec<(f64, String, f64)>| r.into_iter().map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(texts(boosted(lex, &rows, None, &["ㄧ", "ㄨ"], 1, 0)), ["甲丙"], "premise: 乙 is pruned at the first step");
        assert_eq!(texts(boosted(lex, &rows, Some(3.0), &["ㄧ", "ㄨ"], 1, 0)), ["乙丙"], "boosted in the beam: 乙 survives and 甲 is pruned");
        assert_eq!(texts(boosted(lex, &rows, Some(3.0), &["ㄧ", "ㄨ"], 64, 0)), ["乙丙", "甲丙"]);
        assert_eq!(texts(boosted(lex, &rows, None, &["ㄧ", "ㄨ"], 64, 0)), ["甲丙", "乙丙"]);
    }

    /// A path that reaches a table row through a fuzzy-sound reading gains the value too (the entry is matched under its lexicon reading, ㄗ, not the
    /// typed ㄓ): its delta is the sound penalty minus the value. A row under the typed reading's spelling of another word gains nothing.
    #[test]
    fn word_boost_reaches_a_row_through_a_fuzzy_reading() {
        let lex = "ㄓ 甲 -1.0\nㄗ 乙 -1.0\n";
        let get = |r: &[(f64, String, f64)], t: &str| r.iter().find(|x| x.1 == t).unwrap_or_else(|| panic!("no path {t}")).clone();
        let plain = boosted(lex, &[("乙", "ㄗ")], None, &["ㄓ"], 64, 0b0010);
        let on = boosted(lex, &[("乙", "ㄗ")], Some(1.0), &["ㄓ"], 64, 0b0010);
        assert!((get(&plain, "乙").2 - crate::fuzzy::DELTA_SOUND).abs() < 1e-12, "premise: 乙 is read through the sound alternative");
        assert!((get(&on, "乙").2 - (crate::fuzzy::DELTA_SOUND - 1.0)).abs() < 1e-12);
        assert!((get(&on, "乙").0 - get(&plain, "乙").0 - 1.0).abs() < 1e-9);
        assert_eq!(get(&on, "甲"), get(&plain, "甲"));
    }

    /// A learned word that is also a table row gets both: the learned lift on its lp and the boost in its delta (docs/spec/decoder.md §4.8).
    #[test]
    fn word_boost_adds_to_a_learned_word() {
        use crate::learn::{context_key, Learner};
        let lm = Lm::parse(&tiny()).unwrap();
        let text = "乙\tㄧ\tbase\tn\n";
        let build = |v: Option<f64>| {
            let c = CappedLexicon::new(Arc::new(Lexicon::parse("ㄧ 甲 -1.0\nㄧ 乙 -3.0\n").unwrap()), "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
            match v {
                Some(v) => {
                    let c = c.with_word_boost(&WordBoost::new(WordBoost::parse_rows(text).unwrap(), text));
                    c.set_word_boost(true, v);
                    c
                }
                None => c,
            }
        };
        let reading = vec!["ㄧ".to_string()];
        let (before, today) = ("我們", 20_000);
        let mut learner = Learner::from_records(Vec::new());
        assert!(!learner.teach(&context_key(before), &reading, "乙", "甲", today).is_empty(), "premise: a context record for 乙");
        let learn = Learn { learner: &learner, before, after: None, today, eps_global: LEARN_EPS_GLOBAL, sinit: Sinit::Off, user: None };
        let (plain, on) = (build(None), build(Some(1.0)));
        let run = |c: &CappedLexicon| {
            let nb = decode_segment_learned(c, &reading, &lm, 0.5, "<s>", End::Eos, 64, Some(&learn), true).unwrap();
            nb.iter().find(|(_, ws)| ws[0].0 == "乙").map(|(s, ws)| (*s, ws[0].1, ws[0].2)).unwrap()
        };
        let ((s0, lp0, d0), (s1, lp1, d1)) = (run(&plain), run(&on));
        assert!(lp0 > -1.0, "premise: 乙 is lifted above its reading's best ({lp0})");
        assert_eq!((lp0.to_bits(), d0), (lp1.to_bits(), 0.0), "the learned lp is the same with the table");
        assert!((d1 + 1.0).abs() < 1e-12 && (s1 - s0 - 1.0).abs() < 1e-9, "and the boost is added to it: {s0} {s1} {d1}");
    }

    /// `WordBoost::parse_rows`: comments and blank lines are skipped; each kind of bad row is an error naming its line.
    #[test]
    fn word_boost_rows_are_checked_and_errors_name_the_line() {
        let ok = WordBoost::parse_rows("# c\n\n甲乙\tㄧ ㄨ\tbase\tnote\n甲乙\tㄨ ㄧ\tschool-list\t\n").unwrap();
        assert_eq!(ok.iter().map(|r| (r.line, r.word.as_str(), r.syls.join("-"), r.school)).collect::<Vec<_>>(), [(3, "甲乙", "ㄧ-ㄨ".to_string(), false), (4, "甲乙", "ㄨ-ㄧ".to_string(), true)]);
        for (text, line, what) in [
            ("甲乙\tㄧ ㄨ\tbase\n", 1, "three fields"),
            ("# c\n甲乙\tㄧ ㄨ\tbase\tn\textra\n", 2, "five fields"),
            ("甲a\tㄧ ㄨ\tbase\tn\n", 1, "not all Han"),
            ("\tㄧ\tbase\tn\n", 1, "empty word"),
            ("甲乙\tㄧ\tbase\tn\n", 1, "length differs from the syllables"),
            ("甲乙\tㄧ  ㄨ\tbase\tn\n", 1, "two spaces"),
            ("甲乙\tㄧ-ㄨ\tbase\tn\n", 1, "hyphen-joined reading"),
            ("甲乙\t ㄧ ㄨ\tbase\tn\n", 1, "leading space"),
            ("甲乙\tㄧ ㄨ\tnames\tn\n", 1, "layer names"),
            ("甲乙\tㄧ ㄨ\tstore\tn\n", 1, "layer store"),
            ("甲乙\tㄧ ㄨ\t\tn\n", 1, "empty layer"),
            ("甲乙\tㄧ ㄨ\tbase\tn\n\n甲乙\tㄧ ㄨ\tbase\tn\n", 3, "duplicate key"),
            ("甲乙\tㄧ ㄨ\tbase\tn\n甲乙\tㄧ ㄨ\tschool-list\tn\n", 2, "duplicate key in another layer"),
        ] {
            let err = WordBoost::parse_rows(text).err().unwrap_or_else(|| panic!("{what}: accepted"));
            assert!(err.starts_with(&format!("line {line}:")), "{what}: {err}");
        }
    }

    /// 4.3: classes.sjc must be this model's (SHA-256), with the right magic and exact length; the parse never panics.
    #[test]
    fn class_file_must_match_the_model() {
        let model = tiny();
        let good = tiny_classes(&model);
        assert!(Lm::parse_with_classes(&model, &good).is_ok());
        let mut other = model.clone();
        other[8] = 5; // another vocabulary size: another model, same everything else
        assert_eq!(Lm::parse_with_classes(&model, &tiny_classes(&other)).err(), Some(LmError::Format), "another model's hash");
        let mut magic = good.clone();
        magic[7] = b'2';
        let mut trailing = good.clone();
        trailing.push(0);
        let mut bad_class = good.clone();
        let at = 8 + 32 + 4 + 8 + 4;
        bad_class[at..at + 2].copy_from_slice(&5u16.to_le_bytes()); // class 5 is outside K + 3
        // Numbers the hash cannot vouch for: mu outside [0, 1], a negative emission, a NaN in P(d|c).
        let v = u32::from_le_bytes(good[52..56].try_into().unwrap()) as usize;
        let mut bad_mu = good.clone();
        bad_mu[44..52].copy_from_slice(&1.5f64.to_le_bytes());
        let mut bad_emit = good.clone();
        bad_emit[56 + 2 * v..56 + 2 * v + 8].copy_from_slice(&(-0.1f64).to_le_bytes());
        let mut bad_pc = good.clone();
        let n = bad_pc.len();
        bad_pc[n - 8..].copy_from_slice(&f64::NAN.to_le_bytes());
        for (name, bytes) in [("magic", &magic), ("trailing byte", &trailing), ("short", &good[..good.len() - 1].to_vec()), ("class out of range", &bad_class), ("empty", &vec![]), ("mu 1.5", &bad_mu), ("negative emit", &bad_emit), ("NaN in Pc", &bad_pc)] {
            assert_eq!(Lm::parse_with_classes(&model, bytes).err(), Some(LmError::Format), "{name}");
        }
    }

    /// 4.3 on disk: `Lm::load` needs classes.sjc beside the model; `load_without_classes` does not.
    #[test]
    fn load_needs_the_class_file_beside_the_model() {
        let dir = std::env::temp_dir().join(format!("shanjie-lm-classes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (m, c) = (dir.join("tiny.sjlm"), dir.join("classes.sjc"));
        std::fs::write(&m, tiny()).unwrap();
        assert_eq!(Lm::load(&m).err(), Some(LmError::Io), "no classes.sjc");
        assert!(Lm::load_without_classes(&m).is_ok());
        std::fs::write(&c, tiny_classes(&tiny())).unwrap();
        assert_eq!(Lm::load(&m).unwrap().prob("b", "a", 0.1), classed().prob("b", "a", 0.1), "file round trip");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// docs/spec/decoder.md §4.3 on the tiny model (history only for `<s>` and `a`): whole, then last character, else `<s>`.
    #[test]
    fn history_prefers_whole_then_last_char_then_sentence_start() {
        let lm = Lm::parse(&tiny()).unwrap();
        assert_eq!(history("", &lm), "<s>");
        assert_eq!(history("a", &lm), "a");
        assert_eq!(history("ba", &lm), "a");
        assert_eq!(history("ab", &lm), "<s>");
        assert_eq!(history("b", &lm), "<s>");
        assert_eq!(history("zz", &lm), "<s>");
    }

    const TINY_LEX: &str = "ㄅ a -1.0\nㄆ a -1.0\nㄅ b -2.0\nㄆ b -2.0\n";

    /// Word "a" under two readings, word "b" under both too; "a" is the better word everywhere.
    fn capped_with(table: &str, lm: &Lm) -> Option<CappedLexicon> {
        let lex = Arc::new(Lexicon::parse(TINY_LEX).unwrap());
        CappedLexicon::new(lex, "", lm, Some(&Demote::parse(table).unwrap()))
    }

    fn scores(lex: &CappedLexicon, lm: &Lm, reading: &str, demote: bool) -> Vec<(String, f64)> {
        let syls = [reading.to_string()];
        decode_segment_learned(lex, &syls, lm, 0.5, "<s>", End::Eos, 64, None, demote)
            .unwrap()
            .into_iter()
            .map(|(s, ws)| (ws.iter().map(|w| w.0.as_str()).collect(), s))
            .collect()
    }

    fn score_of(v: &[(String, f64)], w: &str) -> f64 {
        v.iter().find(|(x, _)| x == w).unwrap().1
    }

    /// docs/spec/decoder.md §2.4: delta applies only under the listed reading (the same
    /// word under another reading keeps its score, bit for bit); `*` applies under every reading; a
    /// specific reading wins over `*`; the unlisted word is untouched.
    #[test]
    fn delta_applies_only_under_the_listed_reading() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = capped_with("ㄅ\ta\t5.0\treading\tt\n*\tb\t0.25\treading\tt\nㄅ\tb\t1.0\treading\tt\n", &lm).unwrap();
        let (on_b, off_b) = (scores(&lex, &lm, "ㄅ", true), scores(&lex, &lm, "ㄅ", false));
        let (on_p, off_p) = (scores(&lex, &lm, "ㄆ", true), scores(&lex, &lm, "ㄆ", false));
        // The standard reading ㄆ of "a" is not charged.
        assert_eq!(score_of(&on_p, "a").to_bits(), score_of(&off_p, "a").to_bits());
        // ㄅ: "a" loses 5.0, "b" loses the specific 1.0 (not the `*` 0.25).
        assert!((score_of(&off_b, "a") - score_of(&on_b, "a") - 5.0).abs() < 1e-12);
        assert!((score_of(&off_b, "b") - score_of(&on_b, "b") - 1.0).abs() < 1e-12);
        // ㄆ: "b" has only the `*` row.
        assert!((score_of(&off_p, "b") - score_of(&on_p, "b") - 0.25).abs() < 1e-12);
        assert_eq!(on_b[0].0, "b", "demoted 'a' no longer first under ㄅ");
        assert_eq!(on_p[0].0, "a", "still first under ㄆ");
        // A fixed word finds its delta from the same entry.
        let key = |s: &str| [s.to_string()];
        assert_eq!(lex.best_lp_delta(&key("ㄅ"), "a"), Some((-1.0, 5.0)));
        assert_eq!(lex.best_lp_delta(&key("ㄆ"), "a"), Some((-1.0, 0.0)));
        assert_eq!(lex.best_lp_delta(&key("ㄆ"), "b"), Some((-2.0, 0.25)));
        assert_eq!(lex.best_lp_delta(&key("ㄆ"), "zz"), None);
    }

    /// docs/spec/decoder.md §3.4: a row naming no lexicon entry fails the load (a reading typed with a space
    /// instead of `-`, a reading the lexicon lacks, a word absent under that reading, a `*` word the
    /// lexicon lacks), and `Demote::check` (what `Engine::new` runs) says the same.
    #[test]
    fn rows_must_name_a_lexicon_entry() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄅ-ㄆ ab -1.0\nㄅ a -1.0\n").unwrap());
        let new = |t: &str| {
            let d = Demote::parse(t).unwrap();
            let (built, checked) = (CappedLexicon::new(lex.clone(), "", &lm, Some(&d)).is_some(), d.check(&lex));
            assert_eq!(built, checked);
            built
        };
        assert!(new("ㄅ-ㄆ\tab\t1\treading\ts\n"));
        assert!(new("*\tab\t1\treading\ts\n"));
        assert!(!new("ㄅ ㄆ\tab\t1\treading\ts\n"), "a mistyped reading");
        assert!(!new("ㄆ-ㄆ\tab\t1\treading\ts\n"), "a reading the lexicon lacks");
        assert!(!new("ㄅ\tab\t1\treading\ts\n"), "a word absent under that reading");
        assert!(!new("*\tzz\t1\treading\ts\n"), "a `*` word the lexicon lacks");
        assert!(new(""));
    }

    #[test]
    fn demote_table_parsing() {
        assert!(Demote::parse("# c\n\nㄅ-ㄆ\tab\t2.5\treading\ts\n*\tab\t0.5\treading\ts\n").is_some());
        assert!(Demote::parse("ㄅ\ta\t2\treading\ts\r\n\r\n").is_some(), "CRLF and a blank line");
        for bad in [
            "ㄅ\ta\t1\treading\n",
            "ㄅ\ta\t1\treading\ts\textra\n",
            "ㄅ\ta\t0\treading\ts\n",
            "ㄅ\ta\t0.0\treading\ts\n",
            "ㄅ\ta\t-1\treading\ts\n",
            "ㄅ\ta\tinf\treading\ts\n",
            "ㄅ\ta\tnan\treading\ts\n",
            "ㄅ\ta\tx\treading\ts\n",
            "ㄅ\ta\t2_0\treading\ts\n",
            "ㄅ\ta\t 2\treading\ts\n",
            "ㄅ\ta\t2 \treading\ts\n",
            "ㄅ\ta\t+2\treading\ts\n",
            "ㄅ\ta\t1e1\treading\ts\n",
            "ㄅ\ta\t.5\treading\ts\n",
            "ㄅ\ta\t2.\treading\ts\n",
            "ㄅ\ta\t２\treading\ts\n",
            "ㄅ\ta\t٢\treading\ts\n",
            " ㄅ\ta\t1\treading\ts\n",
            "ㄅ\ta \t1\treading\ts\n",
            "ㄅ\ta\t1\t\ts\n",
            "ㄅ\ta\t1\treading\ts \n",
            "ㄅ\ta\t1\treading\ts\nㄅ\ta\t2\treading\ts\n",
        ] {
            assert!(Demote::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn malformed_files_are_rejected() {
        let good = tiny();
        let mut trailing = good.clone();
        trailing.push(0);
        let mut magic = good.clone();
        magic[7] = b'2';
        assert!(Lm::parse(&trailing).err() == Some(LmError::Format));
        assert!(Lm::parse(&magic).err() == Some(LmError::Format));
        assert!(Lm::parse(&good[..good.len() - 1]).err() == Some(LmError::Format));
        assert!(Lm::parse(&[]).err() == Some(LmError::Format));
    }

    /// A model file from vocabulary (ids from 0; `<s>`, `</s>`, then the words in byte order), unigram counts and
    /// contexts `(id, total, [(next id, count)])` sorted by id. N 20, `</s>` total 4, D 0.75.
    pub(crate) fn lm_bytes(words: &[&str], uni: &[u64], ctxs: &[(u32, u64, &[(u32, u32)])]) -> Vec<u8> {
        let mut b = b"SJLM0001".to_vec();
        b.extend((words.len() as u32).to_le_bytes());
        b.extend(20u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in words {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        uni.iter().for_each(|u| b.extend(u.to_le_bytes()));
        b.extend((ctxs.len() as u32).to_le_bytes());
        ctxs.iter().for_each(|c| b.extend(c.0.to_le_bytes()));
        ctxs.iter().for_each(|c| b.extend(c.1.to_le_bytes()));
        let mut at = 0u32;
        b.extend(0u32.to_le_bytes());
        for c in ctxs {
            at += c.2.len() as u32;
            b.extend(at.to_le_bytes());
        }
        b.extend(at.to_le_bytes());
        ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.0.to_le_bytes()));
        ctxs.iter().flat_map(|c| c.2).for_each(|e| b.extend(e.1.to_le_bytes()));
        b
    }

    /// docs/spec/decoder.md §4.1: one path per (surface, last word). `下來分析` has two segmentations. After
    /// two syllables `下來` alone (-0.66) beats `下 | 來` (-1.24), so a decoder that keeps one path per surface
    /// drops `下 | 來`; but `來 -> 分析` is a seen bigram and `下來 -> 分析` is not, so with `分析` the dropped path wins
    /// (-2.76 against -3.66). The n-best still lists the surface once.
    #[test]
    fn keeps_the_path_whose_last_word_scores_the_next_word_better() {
        // ids: <s> </s> 下 下來 來 分析
        let words = ["<s>", "</s>", "下", "下來", "來", "分析"];
        let model = lm_bytes(
            &words,
            &[0, 0, 4, 5, 6, 8],
            &[(0, 9, &[(2, 4), (3, 5)]), (2, 6, &[(4, 6)]), (4, 8, &[(5, 8)])],
        );
        let lm = Lm::parse(&model).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄒㄧㄚˋ 下 -1.0\nㄌㄞˊ 來 -1.0\nㄒㄧㄚˋ-ㄌㄞˊ 下來 -1.0\nㄈㄣ-ㄒㄧ 分析 -3.0\n").unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let w = |v, x, lp| lm.word(0.5, v, x, lp) + WORD_PEN;
        // The premise, straight from the model: the merge in the old rule would keep `下來`, and then lose.
        let (split, joined) = (w("<s>", "下", -1.0) + w("下", "來", -1.0), w("<s>", "下來", -1.0));
        assert!(joined > split, "{joined} {split}");
        let (split_all, joined_all) = (split + w("來", "分析", -3.0), joined + w("下來", "分析", -3.0));
        assert!(split_all > joined_all, "{split_all} {joined_all}");
        let syls: Vec<String> = ["ㄒㄧㄚˋ", "ㄌㄞˊ", "ㄈㄣ", "ㄒㄧ"].iter().map(|s| s.to_string()).collect();
        let out = decode_segment_learned(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        assert_eq!(out.len(), 1, "the surface is listed once");
        let words: Vec<&str> = out[0].1.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(words, ["下", "來", "分析"]);
        assert_eq!(out[0].0, split_all + lm.eos(0.5 * EOS_SCALE, "分析"));
    }

    /// docs/spec/decoder.md §4.4: `下來` and `下 | 來` end in different words, so both paths reach the end of
    /// `ㄒㄧㄚˋ ㄌㄞˊ`; the n-best lists the surface once, with the better of the two closed scores.
    #[test]
    fn n_best_lists_a_surface_reached_by_two_last_words_once() {
        let words = ["<s>", "</s>", "下", "下來", "來", "分析"];
        let model = lm_bytes(
            &words,
            &[0, 0, 4, 5, 6, 8],
            &[(0, 9, &[(2, 4), (3, 5)]), (2, 6, &[(4, 6)]), (4, 8, &[(5, 8)])],
        );
        let lm = Lm::parse(&model).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄒㄧㄚˋ 下 -1.0\nㄌㄞˊ 來 -1.0\nㄒㄧㄚˋ-ㄌㄞˊ 下來 -1.0\n").unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse("").unwrap())).unwrap();
        let w = |v, x, lp| lm.word(0.5, v, x, lp) + WORD_PEN;
        let split = w("<s>", "下", -1.0) + w("下", "來", -1.0) + lm.eos(0.5 * EOS_SCALE, "來");
        let joined = w("<s>", "下來", -1.0) + lm.eos(0.5 * EOS_SCALE, "下來");
        let syls: Vec<String> = ["ㄒㄧㄚˋ", "ㄌㄞˊ"].iter().map(|s| s.to_string()).collect();
        let out = decode_segment_learned(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        assert_eq!(out.len(), 1, "two paths, one surface");
        assert_eq!(out[0].0, split.max(joined));
    }
    /// The tiny model's table: (<s>,<s>) -> a 3, b 1 (total 6, two counts pruned); (<s>,a) -> b 2 (total 4); (a,b) -> </s> 1 (total 2).
    fn tiny_tri(model: &[u8]) -> Vec<u8> {
        tri_bytes(model, 0.75, &[((0, 0), 6, &[(2, 3), (3, 1)]), ((0, 2), 4, &[(3, 2)]), ((2, 3), 2, &[(1, 1)])])
    }

    /// docs/spec/decoder.md §3.4, acceptance 2: the four situations by hand (kept entry, stored context without the entry,
    /// context not stored, u unknown), for a word and for the closing term. Without the back-off term `back3 * P2` the first two fail.
    #[test]
    fn trigram_terms_follow_the_formula() {
        let model = tiny();
        let mut lm = Lm::parse(&model).unwrap();
        lm.add_tri_for(Profile::Formal, tiny_tri(&model)).unwrap();
        let cfg = Scoring { lam: 0.5, profile: Some(Profile::Formal) };
        let (lp, d) = (-1.0, 0.75);
        let pb = pow10(lp);
        // kept entry: (<s>, <s>) -> a
        let back3 = 1.0 - ((3.0 - d) + (1.0 - d)) / 6.0;
        assert_eq!(lm.word3(cfg, Some("<s>"), "<s>", "a", lp), word_term(0.5, (3.0 - d) / 6.0 + back3 * lm.prob("<s>", "a", pb), lp));
        // the context is stored, the entry is not: (<s>, a) -> a
        let back3 = 1.0 - (2.0 - d) / 4.0;
        assert_eq!(lm.word3(cfg, Some("<s>"), "a", "a", lp), word_term(0.5, back3 * lm.prob("a", "a", pb), lp));
        // the context is not stored: (b, a) -> a, and u unknown: (?, <s>) -> a; both are the bigram term, bit for bit
        assert_eq!(lm.word3(cfg, Some("b"), "a", "a", lp), lm.word(0.5, "a", "a", lp));
        assert_eq!(lm.word3(cfg, None, "<s>", "a", lp), lm.word(0.5, "<s>", "a", lp));
        assert_eq!(lm.word3(cfg, Some("zzz"), "<s>", "a", lp), lm.word(0.5, "<s>", "a", lp), "a word outside the vocabulary is unknown too");
        // the closing term: (a, b) -> </s> is kept, (<s>, a) -> </s> is not
        let back3 = 1.0 - (1.0 - d) / 2.0;
        assert_eq!(lm.eos3(cfg, Some("a"), "b"), 0.5 * ((1.0 - d) / 2.0 + back3 * lm.prob("b", "</s>", lm.p_eos)).log10());
        let back3 = 1.0 - (2.0 - d) / 4.0;
        assert_eq!(lm.eos3(cfg, Some("<s>"), "a"), 0.5 * (back3 * lm.prob("a", "</s>", lm.p_eos)).log10());
        assert_eq!(lm.eos3(cfg, None, "b"), lm.eos(0.5, "b"));
        // a model without the table, or a bare lambda, is the bigram
        let off = Lm::parse(&model).unwrap();
        assert_eq!(off.word3(cfg, Some("<s>"), "<s>", "a", lp), lm.word(0.5, "<s>", "a", lp));
        assert_eq!(lm.word3(Scoring::from(0.5), Some("<s>"), "<s>", "a", lp), lm.word(0.5, "<s>", "a", lp));
        assert_eq!(lm.eos3(Scoring::from(0.5), Some("a"), "b"), lm.eos(0.5, "b"));
    }

    /// Slice A2 (e), the floor: P3 = max(formula, 0.5 * P2). (<s>, <s>) keeps a 6 of 6, so back3 = 1 - (6 - 0.75) / 6 = 0.125: a word the context did not
    /// keep (b, and the closing term </s>) would get 0.125 * P2, and the floor lifts it to 0.5 * P2 (active); the kept word a gets 0.875 + 0.125 * P2, far above
    /// the floor (inactive, the formula is unchanged). The cases above (back3 0.58 to 0.88) are floor-inactive too. The literal 0.5 is on purpose (a changed
    /// constant must fail here).
    #[test]
    fn trigram_floor_lifts_only_what_falls_below_it() {
        let model = tiny();
        let mut lm = Lm::parse(&model).unwrap();
        lm.add_tri_for(Profile::Formal, tri_bytes(&model, 0.75, &[((0, 0), 6, &[(2, 6)])])).unwrap();
        let cfg = Scoring { lam: 0.5, profile: Some(Profile::Formal) };
        let (lp, d) = (-1.0, 0.75);
        let pb = pow10(lp);
        let back3 = 1.0 - (6.0 - d) / 6.0;
        // inactive: the kept word
        let formula = (6.0 - d) / 6.0 + back3 * lm.prob("<s>", "a", pb);
        assert!(formula > 0.5 * lm.prob("<s>", "a", pb), "premise: the floor is below the formula");
        assert_eq!(lm.word3(cfg, Some("<s>"), "<s>", "a", lp), word_term(0.5, formula, lp));
        // active: a word the context did not keep, and the closing term
        let below = back3 * lm.prob("<s>", "b", pb);
        assert!(below < 0.5 * lm.prob("<s>", "b", pb), "premise: the formula is below the floor");
        assert_eq!(lm.word3(cfg, Some("<s>"), "<s>", "b", lp), word_term(0.5, 0.5 * lm.prob("<s>", "b", pb), lp));
        assert_eq!(lm.eos3(cfg, Some("<s>"), "<s>"), 0.5 * (0.5 * lm.prob("<s>", "</s>", lm.p_eos)).log10());
        // context not stored: the bigram, bit for bit (no floor)
        assert_eq!(lm.word3(cfg, Some("a"), "<s>", "b", lp), lm.word(0.5, "<s>", "b", lp));
    }

    /// The setting each profile scores with: the profile's λ and the profile itself (which picks the Kneser-Ney β and the table), and its own
    /// table when it has one (formal `trigram.sjt3`, chat `trigram-chat.sjt3`). One profile's table never switches the other on.
    #[test]
    fn scoring_follows_the_profile() {
        let model = tiny();
        let mut lm = Lm::parse(&model).unwrap();
        let sc = |lam, p| Scoring { lam, profile: Some(p) };
        let on = |lm: &Lm, p| lm.uses_tri(lm.scoring(p));
        assert_eq!(lm.scoring(Profile::Formal), sc(LAMBDA_FORMAL, Profile::Formal));
        assert_eq!(lm.scoring(Profile::Chat), sc(LAMBDA_CHAT, Profile::Chat));
        assert!(!on(&lm, Profile::Formal) && !on(&lm, Profile::Chat), "no table");
        lm.add_tri_for(Profile::Formal, tiny_tri(&model)).unwrap();
        assert!(on(&lm, Profile::Formal) && !on(&lm, Profile::Chat), "the formal table does not switch chat on");
        lm.add_tri_for(Profile::Chat, tiny_tri(&model)).unwrap();
        assert!(on(&lm, Profile::Formal) && on(&lm, Profile::Chat));
        let mut chat_only = Lm::parse(&model).unwrap();
        chat_only.add_tri_for(Profile::Chat, tiny_tri(&model)).unwrap();
        assert!(!on(&chat_only, Profile::Formal) && on(&chat_only, Profile::Chat), "the chat table does not switch formal on");
        assert!(lm.tri_tag(Profile::Formal).unwrap().starts_with("+tri:") && lm.tri_tag(Profile::Formal).unwrap().len() == 13);
        assert_eq!(chat_only.tri_tag(Profile::Formal), None);
        assert_eq!(Scoring::from(0.5), Scoring { lam: 0.5, profile: None }, "a bare lambda: the bigram with the side file as loaded");
        assert!(!lm.uses_tri(Scoring::from(0.5)), "a bare lambda has no table");
    }

    /// Each profile scores with its own table: chat with a table that keeps (<s>,<s>) -> a and formal with one that keeps (<s>,<s>) -> b get
    /// different word terms for the same words, and each equals the model that has only that table. A swapped lookup fails all three.
    #[test]
    fn each_profile_scores_with_its_own_table() {
        let model = tiny();
        let (chat_t, formal_t) = (tri_bytes(&model, 0.75, &[((0, 0), 6, &[(2, 6)])]), tri_bytes(&model, 0.75, &[((0, 0), 6, &[(3, 6)])]));
        let mut both = Lm::parse(&model).unwrap();
        both.add_tri_for(Profile::Chat, chat_t.clone()).unwrap();
        both.add_tri_for(Profile::Formal, formal_t.clone()).unwrap();
        let (mut chat_only, mut formal_only) = (Lm::parse(&model).unwrap(), Lm::parse(&model).unwrap());
        chat_only.add_tri_for(Profile::Chat, chat_t).unwrap();
        formal_only.add_tri_for(Profile::Formal, formal_t).unwrap();
        let (c, f) = (both.scoring(Profile::Chat), both.scoring(Profile::Formal));
        let term = |lm: &Lm, cfg, w| lm.word3(cfg, Some("<s>"), "<s>", w, -1.0).to_bits();
        for w in ["a", "b"] {
            assert_eq!(term(&both, c, w), term(&chat_only, chat_only.scoring(Profile::Chat), w), "chat {w}");
            assert_eq!(term(&both, f, w), term(&formal_only, formal_only.scoring(Profile::Formal), w), "formal {w}");
        }
        assert_ne!(term(&both, c, "a"), term(&both, Scoring { lam: LAMBDA_CHAT, ..f }, "a"), "the two tables score a differently");
        assert_ne!(term(&both, c, "b"), term(&both, Scoring { lam: LAMBDA_CHAT, ..f }, "b"));
    }

    /// A table that is not exactly what the format and the model allow is `TriTable`, never read.
    #[test]
    fn bad_trigram_tables_are_refused() {
        let model = tiny();
        let good = tiny_tri(&model);
        assert!(Lm::parse(&model).unwrap().add_tri_for(Profile::Formal, good.clone()).is_ok());
        let patch = |at: usize, with: &[u8]| {
            let mut b = good.clone();
            b[at..at + with.len()].copy_from_slice(with);
            b
        };
        // Layout: head 60, key u64[3] at 60, total u64[3] at 84, off u32[4] at 108, next u32[4] at 124, count u32[4] at 140.
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("magic", patch(7, b"2")),
            ("V", patch(8, &5u32.to_le_bytes())),
            ("model hash", patch(20, &[0xAB])),
            ("D above 1", patch(12, &1.5f64.to_le_bytes())),
            ("D negative", patch(12, &(-0.1f64).to_le_bytes())),
            ("D NaN", patch(12, &f64::NAN.to_le_bytes())),
            ("D 0.5", patch(12, &0.5f64.to_le_bytes())),
            ("D 0.76", patch(12, &0.76f64.to_le_bytes())),
            ("short", good[..good.len() - 4].to_vec()),
            ("trailing byte", [good.as_slice(), &[0]].concat()),
            ("header only", good[..60].to_vec()),
            ("empty", vec![]),
            ("keys not ascending", patch(60, &9u64.to_le_bytes())),
            ("key out of range", patch(76, &16u64.to_le_bytes())),
            ("zero total", patch(84, &0u64.to_le_bytes())),
            ("counts above the total", patch(84, &3u64.to_le_bytes())), // context 0 keeps 3 + 1
            ("first offset", patch(108, &1u32.to_le_bytes())),
            ("last offset", patch(120, &3u32.to_le_bytes())),
            ("offsets decrease", patch(112, &4u32.to_le_bytes())),
            ("next id out of range", patch(124, &4u32.to_le_bytes())),
            ("next ids not ascending", patch(124, &3u32.to_le_bytes())),
        ];
        for (name, b) in cases {
            assert_eq!(Lm::parse(&model).unwrap().add_tri_for(Profile::Formal, b).err(), Some(LmError::TriTable), "{name}");
        }
        // Another model with the same V.
        let mut other = model.clone();
        other[20] ^= 1;
        assert_eq!(Lm::parse(&other).unwrap().add_tri_for(Profile::Formal, good).err(), Some(LmError::TriTable));
    }

    /// docs/spec/decoder.md §3.5: `load_opts` maps `trigram.sjt3` (the source kind is checked, not only the result), the mapped
    /// table scores exactly like the same bytes in memory, and a file that is empty, cut short or has a bad magic is `TriTable` through the mapping.
    #[test]
    fn load_opts_maps_the_trigram_table() {
        let dir = std::env::temp_dir().join(format!("shanjie-lm-mmap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (m, t) = (dir.join("tiny.sjlm"), dir.join("trigram.sjt3"));
        let model = tiny();
        let good = tiny_tri(&model);
        std::fs::write(&m, &model).unwrap();
        let _ = std::fs::remove_file(&t);
        assert_eq!(Lm::load_opts(&m, false, true, &[Profile::Formal]).unwrap().tri_is_mapped(Profile::Formal), None, "no file: no table");
        std::fs::write(&t, &good).unwrap();
        let mapped = Lm::load_opts(&m, false, true, &[Profile::Formal]).unwrap();
        assert_eq!(mapped.tri_is_mapped(Profile::Formal), Some(true), "load_opts must map the table, not read it");
        assert_eq!(Lm::load_opts(&m, false, true, &[]).unwrap().tri_is_mapped(Profile::Formal), None, "--no-tri: not read");
        assert_eq!(Lm::load_opts(&m, false, true, &[Profile::Chat]).unwrap().tri_is_mapped(Profile::Formal), None, "only the named profile's file is read");
        let tc = dir.join("trigram-chat.sjt3");
        std::fs::write(&tc, &good).unwrap();
        let chat = Lm::load_opts(&m, false, true, &[Profile::Chat]).unwrap();
        assert_eq!((chat.tri_is_mapped(Profile::Chat), chat.tri_is_mapped(Profile::Formal)), (Some(true), None), "chat maps trigram-chat.sjt3 only");
        drop(chat);
        std::fs::remove_file(&tc).unwrap();
        let mut mem = Lm::parse(&model).unwrap();
        mem.add_tri_for(Profile::Formal, good.clone()).unwrap();
        assert_eq!(mem.tri_is_mapped(Profile::Formal), Some(false));
        assert_eq!(mapped.tri_tag(Profile::Formal), mem.tri_tag(Profile::Formal));
        let cfg = Scoring { lam: 0.5, profile: Some(Profile::Formal) };
        for u in [None, Some("<s>"), Some("a"), Some("b")] {
            for v in ["<s>", "a", "b"] {
                for w in ["a", "b", "<s>"] {
                    assert_eq!(mapped.word3(cfg, u, v, w, -1.0).to_bits(), mem.word3(cfg, u, v, w, -1.0).to_bits(), "{u:?} {v} {w}");
                }
                assert_eq!(mapped.eos3(cfg, u, v).to_bits(), mem.eos3(cfg, u, v).to_bits(), "eos {u:?} {v}");
            }
        }
        drop(mapped); // the loop below rewrites the file in place: nothing may still map it
        let mut bad_magic = good.clone();
        bad_magic[7] = b'2';
        for (name, bytes) in [("empty", vec![]), ("truncated", good[..good.len() - 4].to_vec()), ("bad magic", bad_magic)] {
            std::fs::write(&t, &bytes).unwrap();
            assert_eq!(Lm::load_opts(&m, false, true, &[Profile::Formal]).err(), Some(LmError::TriTable), "{name}");
        }
        std::fs::remove_file(&t).unwrap();
        // The symlink steps are Unix only (docs/spec/windows-tip.md §2.6); the directory step below runs everywhere.
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("nowhere"), &t).unwrap();
        #[cfg(unix)]
        assert_eq!(Lm::load_opts(&m, false, true, &[Profile::Formal]).err(), Some(LmError::TriTable), "dangling symlink");
        #[cfg(unix)]
        std::fs::remove_file(&t).unwrap();
        std::fs::create_dir(&t).unwrap();
        assert_eq!(Lm::load_opts(&m, false, true, &[Profile::Formal]).err(), Some(LmError::TriTable), "directory");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Build a synthetic valid bigram model with `v` vocabulary words (`<s>`, `</s>`, `w000002..`) for SJT30002 edge tests.
    fn synth_lm_with_v(v: usize) -> Vec<u8> {
        let mut owned: Vec<String> = Vec::with_capacity(v);
        owned.push("<s>".to_string());
        owned.push("</s>".to_string());
        for i in 2..v {
            owned.push(format!("w{i:06}"));
        }
        let words: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut uni = vec![1u64; v];
        uni[0] = 0;
        uni[1] = 0;
        lm_bytes(&words, &uni, &[])
    }

    /// TRIGRAM-SLIM-2A: SJT30002 edge cases (`C==0`, `deg==0`, `count==0`, sparse & dense u, `total > u32::MAX`,
    /// `deg >= 255`, `count >= 255`, `deg >= 16` pre-stored `hi_back`, multi-block `blk_starts`) match SJT30001 bit-for-bit.
    #[test]
    fn sjt30002_edge_cases_and_parity_with_v1() {
        let v = 300usize;
        let model = synth_lm_with_v(v);
        let sha = crate::eval::sha256(&model);

        // 1. C == 0 (both sparse and dense u)
        for dense in [false, true] {
            let v2 = crate::trigram::encode_v2_test(v as u32, 0.75, sha, &[], Some(dense));
            let mut lm = Lm::parse(&model).unwrap();
            lm.add_tri_for(Profile::Formal, v2).unwrap();
            assert_eq!(lm.tri_of_profile(Profile::Formal).unwrap().format_version(), 2);
            let cfg = lm.scoring(Profile::Formal);
            assert_eq!(lm.word3(cfg, Some("<s>"), "w000002", "w000003", -1.0), lm.word3(Scoring { lam: cfg.lam, profile: None }, Some("<s>"), "w000002", "w000003", -1.0));
        }

        // 2. Rich edge-case table: > 64 contexts (spans 2 blocks), deg == 0, count == 0, deg == 16 (hi_back),
        // deg == 260 (deg overflow + hi_back), total > u32::MAX (64-bit tot_ov_val), count == 300 (cnt overflow).
        let big_tot: u64 = (1u64 << 33) + 12345;
        let deg16_entries: Vec<(u32, u32)> = (2..18).map(|w| (w, if w == 2 { 0 } else if w == 3 { 300 } else { 5 })).collect();
        let deg260_entries: Vec<(u32, u32)> = (2..262).map(|w| (w, if w == 2 { 500 } else { 2 })).collect();
        let mut owned_rows: Vec<((u32, u32), u64, Vec<(u32, u32)>)> = Vec::new();
        owned_rows.push(((0, 0), 10, vec![])); // deg == 0
        owned_rows.push(((0, 1), big_tot, vec![(2, 0), (3, 300), (4, 1)])); // 64-bit tot, count==0, cnt>=255
        owned_rows.push(((0, 2), 1000, deg16_entries)); // deg == 16 -> hi_back
        owned_rows.push(((0, 3), big_tot, deg260_entries)); // deg == 260 -> deg_ov + hi_back + 64-bit tot
        for k in 0..70u32 {
            owned_rows.push(((1 + (k / 10), 2 + (k % 10)), 255 + k as u64, vec![(2 + (k % 5), 1 + (k % 3))]));
        }
        let borrowed: Vec<((u32, u32), u64, &[(u32, u32)])> = owned_rows.iter().map(|(uv, t, es)| (*uv, *t, es.as_slice())).collect();

        let v1 = test_tri(&model, 0.75, &borrowed);
        let mut lm_v1 = Lm::parse(&model).unwrap();
        lm_v1.add_tri_for(Profile::Formal, v1).unwrap();
        assert_eq!(lm_v1.tri_of_profile(Profile::Formal).unwrap().format_version(), 1);

        for dense in [false, true] {
            let v2 = crate::trigram::encode_v2_test(v as u32, 0.75, sha, &borrowed, Some(dense));
            let mut lm_v2 = Lm::parse(&model).unwrap();
            lm_v2.add_tri_for(Profile::Formal, v2).unwrap();
            assert_eq!(lm_v2.tri_of_profile(Profile::Formal).unwrap().format_version(), 2);

            let cfg = lm_v1.scoring(Profile::Formal);
            let test_u = ["<s>", "</s>", "w000002", "w000007", "w000299"];
            let test_v = ["<s>", "</s>", "w000002", "w000003", "w000011", "w000299"];
            let test_w = ["w000002", "w000003", "w000004", "w000017", "w000260", "w000299"];
            for &u in &test_u {
                for &vv in &test_v {
                    for &w in &test_w {
                        assert_eq!(
                            lm_v1.word3(cfg, Some(u), vv, w, -1.5).to_bits(),
                            lm_v2.word3(cfg, Some(u), vv, w, -1.5).to_bits(),
                            "dense={dense} u={u} v={vv} w={w}"
                        );
                    }
                    assert_eq!(lm_v1.eos3(cfg, Some(u), vv).to_bits(), lm_v2.eos3(cfg, Some(u), vv).to_bits(), "eos dense={dense} u={u} v={vv}");
                }
            }
        }
    }

    /// TRIGRAM-SLIM-2A: every SJT30002 header and body corruption invariant returns `LmError::TriTable`.
    #[test]
    fn bad_trigram_v2_tables_are_refused() {
        let v = 32usize;
        let model = synth_lm_with_v(v);
        let sha = crate::eval::sha256(&model);
        let deg16: Vec<(u32, u32)> = (2..18).map(|w| (w, if w == 2 { 300 } else { 2 })).collect();
        let rows: Vec<((u32, u32), u64, &[(u32, u32)])> = vec![
            ((0, 0), 500, deg16.as_slice()),
            ((0, 2), 10, &[(2, 3), (4, 2)]),
            ((2, 3), 20, &[(5, 1)]),
        ];
        // Sparse layout (force_dense_u = Some(false)):
        // Header 88, u_id[2]=8 (88..96), u_off[3]=12 (96..108), v_u24[3]=9 (108..117),
        // tot_low[3]=3 (117..120), tot_ov_idx[1]=4 (120..124), tot_ov_val[1]=8 (124..132),
        // blk_starts[1]=4 (132..136), deg_low[3]=3 (136..139),
        // nxt_u24[19]=57 (139..196), cnt_low[19]=19 (196..215), cnt_ov_idx[1]=4 (215..219), cnt_ov_val[1]=4 (219..223),
        // hi_idx[1]=4 (223..227), hi_back[1]=8 (227..235).
        let good = crate::trigram::encode_v2_test(v as u32, 0.75, sha, &rows, Some(false));
        assert_eq!(good.len(), 235);
        assert!(Lm::parse(&model).unwrap().add_tri_for(Profile::Formal, good.clone()).is_ok());

        let patch = |at: usize, with: &[u8]| {
            let mut b = good.clone();
            b[at..at + with.len()].copy_from_slice(with);
            b
        };
        let mut hi_plus_1ulp = good.clone();
        let orig_bits = u64::from_le_bytes(good[227..235].try_into().unwrap());
        hi_plus_1ulp[227..235].copy_from_slice(&(orig_bits + 1).to_le_bytes());

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("bad magic", patch(7, b"3")),
            ("V mismatch", patch(8, &33u32.to_le_bytes())),
            ("D != 0.75", patch(12, &0.5f64.to_le_bytes())),
            ("D NaN", patch(12, &f64::NAN.to_le_bytes())),
            ("sha mismatch", patch(20, &[sha[0] ^ 1])),
            ("unknown flags bit", patch(60, &2u32.to_le_bytes())),
            ("reserved non-zero", patch(84, &1u32.to_le_bytes())),
            ("bad sparse U > C", patch(64, &4u32.to_le_bytes())),
            ("truncated", good[..good.len() - 1].to_vec()),
            ("trailing byte", [good.as_slice(), &[0]].concat()),
            ("header too short", good[..87].to_vec()),
            ("u_id not ascending", patch(92, &0u32.to_le_bytes())),
            ("u_id >= V", patch(92, &32u32.to_le_bytes())),
            ("u_off[0] != 0", patch(96, &1u32.to_le_bytes())),
            ("u_off empty sparse run", patch(100, &0u32.to_le_bytes())),
            ("v_u24 not ascending", patch(111, &[0, 0, 0])),
            ("v_u24 >= V", patch(111, &[32, 0, 0])),
            ("tot_low == 0", patch(118, &[0])),
            ("tot_ov_idx mismatch", patch(120, &1u32.to_le_bytes())),
            ("tot_ov_val < 255", patch(124, &254u64.to_le_bytes())),
            ("tot sum exceeded", patch(118, &[4])), // context 1 has counts 3 + 2 = 5 > 4
            ("blk_starts[0] != 0", patch(132, &1u32.to_le_bytes())),
            ("deg sum != E", patch(137, &[3])),
            ("next_u24 >= V", patch(193, &[32, 0, 0])),
            ("next_u24 not ascending", patch(142, &[2, 0, 0])),
            ("cnt_ov_idx mismatch", patch(215, &1u32.to_le_bytes())),
            ("cnt_ov_val < 255", patch(219, &254u32.to_le_bytes())),
            ("hi_idx mismatch", patch(223, &1u32.to_le_bytes())),
            ("hi_back 1 ULP off", hi_plus_1ulp),
            ("hi_back NaN", patch(227, &f64::NAN.to_le_bytes())),
        ];
        for (name, b) in cases {
            assert_eq!(Lm::parse(&model).unwrap().add_tri_for(Profile::Formal, b).err(), Some(LmError::TriTable), "{name}");
        }
    }

    /// TRIGRAM-SLIM-2A (A0a): `load_opts_lazy` maps only the active profile and leaves the inactive profile deferred until `ensure_tri`.
    #[test]
    fn load_opts_lazy_defers_inactive_profile() {
        let dir = std::env::temp_dir().join(format!("shanjie-lm-lazy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = dir.join("tiny.sjlm");
        let tc = dir.join("trigram-chat.sjt3");
        let tf = dir.join("trigram.sjt3");
        let model = tiny();
        let sha = crate::eval::sha256(&model);
        let good_c = crate::trigram::encode_v2_test(4, 0.75, sha, &[((0, 0), 4, &[(2, 4)])], Some(false));
        let good_f = crate::trigram::encode_v2_test(4, 0.75, sha, &[((0, 0), 4, &[(3, 4)])], Some(true));
        std::fs::write(&m, &model).unwrap();
        std::fs::write(&tc, &good_c).unwrap();
        // Write a corrupt formal table first: loading with Chat active must SUCCEED because formal is deferred!
        std::fs::write(&tf, b"not a table").unwrap();
        let lm = Lm::load_opts_lazy(&m, false, true, Profile::Chat).unwrap();
        assert_eq!(lm.tri_is_mapped(Profile::Chat), Some(true));
        assert!(lm.tri_loaded(Profile::Chat));
        assert!(!lm.tri_deferred_pending(Profile::Chat));
        assert!(!lm.tri_loaded(Profile::Formal));
        assert!(lm.tri_deferred_pending(Profile::Formal));
        assert_eq!(lm.ensure_tri(Profile::Formal), Err(LmError::TriTable));
        assert!(!lm.tri_deferred_pending(Profile::Formal));
        assert!(!lm.tri_loaded(Profile::Formal));
        drop(lm);

        // Replace formal with valid SJT30002: still deferred at load, then mapped on ensure_tri(Formal).
        std::fs::write(&tf, &good_f).unwrap();
        let lm = Lm::load_opts_lazy(&m, false, true, Profile::Chat).unwrap();
        assert!(lm.tri_deferred_pending(Profile::Formal));
        assert_eq!(lm.tri_is_mapped(Profile::Formal), None);
        assert_eq!(lm.ensure_tri(Profile::Formal), Ok(()));
        assert!(!lm.tri_deferred_pending(Profile::Formal));
        assert_eq!(lm.tri_is_mapped(Profile::Formal), Some(true));
        assert_eq!(lm.tri_of_profile(Profile::Formal).unwrap().format_version(), 2);
        drop(lm);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The words of the n-best of one typed syllable with their fuzzy markers: (word, delta, fuzzy), best path first.
    fn marked(lex_text: &str, demote: &str, syl: &str, flags: u32) -> Vec<(String, f64, bool)> {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, Some(&Demote::parse(demote).unwrap())).unwrap();
        decode_from_fuzzy_scored(&capped, &[syl.to_string()], &lm, Profile::Chat, 64, "<s>", true, flags, crate::fuzzy::DELTA_SOUND, None, None)
            .unwrap()
            .into_iter()
            .map(|(_, ws)| (ws[0].0.to_string(), ws[0].2, ws[0].4))
            .collect()
    }

    /// docs/spec/decoder.md §6.5, the marker. (a) A word of the typed reading is no fuzzy word whatever its demotion: here the demotion is
    /// exactly the sound penalty (2.5), so a marker inferred from the delta would take it for one. (c) The same word under the fuzzy-sound
    /// alternative reading is one (and carries that same delta).
    #[test]
    fn marker_a_typed_reading_word_with_the_sound_penalty_as_its_demotion_is_not_fuzzy_and_a_sound_alternative_is() {
        assert_eq!(crate::fuzzy::DELTA_SOUND, 2.5, "premise: the demotion below equals the sound penalty");
        let v = marked("ㄓ a -1.0\nㄗ b -1.0\n", "ㄓ\ta\t2.5\treading\tt\n", "ㄓ", 0b0010);
        let get = |w: &str| v.iter().find(|x| x.0 == w).unwrap_or_else(|| panic!("no path {w}: {v:?}")).clone();
        assert_eq!(get("a"), ("a".to_string(), 2.5, false), "(a) demoted, typed reading");
        assert_eq!(get("b"), ("b".to_string(), 2.5, true), "(c) the sound alternative");
    }

    /// docs/spec/decoder.md §6.5 (b): a word read through the adjacent-key alternative of a syllable the lexicon lacks (it too carries a penalty, 2) is
    /// no fuzzy word, with the sound pairs on or off.
    #[test]
    fn marker_an_adjacent_key_word_is_not_fuzzy() {
        for flags in [0b10000, 0b11111] {
            let v = marked("ㄉ b -1.0\n", "", "ㄅ", flags);
            assert_eq!(v, [("b".to_string(), crate::fuzzy::DELTA_ADJACENT, false)], "flags {flags}");
        }
    }

    /// The decoder's tolerant words (`CappedLexicon::sources`) and the candidate window's (`Lexicon::tolerant_words`) come
    /// from one function. Here fourteen words stand under the alternative ㄓ of the typed ㄗ (and one, the typed reading's own, under ㄗ):
    /// the window lists the fourteen, best first, and the decoder takes the same words in the same order up to its `PER_KEY` cap; the
    /// typed reading's word is in neither.
    #[test]
    fn the_decoder_and_the_window_list_the_same_tolerant_words() {
        let chars: Vec<char> = (0..14).map(|i| char::from_u32(0x4e00 + i).unwrap()).collect();
        let mut text: String = chars.iter().enumerate().map(|(i, c)| format!("ㄓ {c} -{}\n", 1.0 + i as f64 / 10.0)).collect();
        text.push_str("ㄗ 乙 -1.0\nㄓ 乙 -1.5\n");
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse(&text).unwrap());
        let capped = CappedLexicon::new(lex.clone(), "", &lm, None).unwrap();
        let syls = vec!["ㄗ".to_string()];
        let window: Vec<String> = lex.tolerant_words(&syls, 0b0010, &[]).into_iter().map(|(w, _)| w.to_string()).collect();
        assert_eq!(window.len(), 14, "the window lists every tolerant word: {window:?}");
        assert!(!window.iter().any(|w| w == "乙"), "a word of the typed reading is not a tolerant one");
        let picked: Vec<String> = capped
            .sources(&lex.ids(&syls), &syls, 0b0010, crate::fuzzy::DELTA_SOUND, None)
            .iter()
            .flat_map(|src| src.picked.iter().map(|&p| capped.word_of(&capped.cent(p)).to_string()))
            .collect();
        assert_eq!(picked, window[..PER_KEY], "the decoder takes the window's best PER_KEY, in the same order");
    }

    /// The pool rule on hand-made n-bests: a fuzzy first path is a skip; otherwise the first `topk` paths without a fuzzy word, in order.
    #[test]
    fn rerank_pool_takes_the_first_non_fuzzy_paths_and_skips_a_fuzzy_first() {
        let path = |f: bool| (0.0, vec![(crate::WordBuf::Borrowed("x"), 0.0, 0.0, 1, false, None, false), (crate::WordBuf::Borrowed("y"), 0.0, 0.0, 1, f, None, false)]);
        let nb = |fz: &[bool]| fz.iter().map(|&f| path(f)).collect::<Vec<Scored>>();
        assert_eq!(rerank_pool(&nb(&[false, true, false, false, true, false]), 3), Some(vec![0, 2, 3]));
        assert_eq!(rerank_pool(&nb(&[false, true, false]), 8), Some(vec![0, 2]), "fewer than topk: all of them");
        assert_eq!(rerank_pool(&nb(&[true, false, false]), 8), None, "fuzzy first: no rerank");
        assert_eq!(rerank_pool(&nb(&[false, false, false, false]), 2), Some(vec![0, 1]));
        assert_eq!(rerank_pool(&[], 8), None);
        assert_eq!(rerank_pool(&nb(&[false, false]), 0), None, "topk 0: no rerank, not an empty pool");
    }

    fn tiny_kn(model: &[u8]) -> Vec<u8> {
        let mut b = KN_MAGIC.to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(crate::eval::sha256(model));
        b.extend(1u32.to_le_bytes()); // theta
        b.extend(0.5f64.to_le_bytes()); // beta
        b.extend(5u64.to_le_bytes()); // sum of N' for ids 2..4: (1 + 1) + (2 + 1) = 5
        for n in [0u32, 0, 1, 2] {
            b.extend(n.to_le_bytes());
        }
        b
    }

    #[test]
    fn load_opts_maps_all_ngram_files() {
        let dir = std::env::temp_dir().join(format!("shanjie-lm-all-mmap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let m = dir.join("bigram.sjlm");
        let c = dir.join("classes.sjc");
        let k = dir.join("kn.sjkn");
        let tf = dir.join("trigram.sjt3");
        let tc = dir.join("trigram-chat.sjt3");

        let model = tiny();
        let classes = tiny_classes(&model);
        let kn = tiny_kn(&model);
        let tri_f = tiny_tri(&model);
        let tri_c = tri_bytes(&model, 0.75, &[((0, 0), 6, &[(3, 6)])]);

        std::fs::write(&m, &model).unwrap();
        std::fs::write(&c, &classes).unwrap();
        std::fs::write(&k, &kn).unwrap();
        std::fs::write(&tf, &tri_f).unwrap();
        std::fs::write(&tc, &tri_c).unwrap();

        let lm = Lm::load_opts(&m, true, true, &[Profile::Chat, Profile::Formal]).unwrap();
        assert!(lm.is_mapped(), "bigram.sjlm must be mapped");
        assert_eq!(lm.classes_is_mapped(), Some(true), "classes.sjc must be mapped");
        assert_eq!(lm.kn_is_mapped(), Some(true), "kn.sjkn must be mapped");
        assert_eq!(lm.tri_is_mapped(Profile::Formal), Some(true), "trigram.sjt3 must be mapped");
        assert_eq!(lm.tri_is_mapped(Profile::Chat), Some(true), "trigram-chat.sjt3 must be mapped");
        assert_eq!(lm.identity().1, 4 + 1, "identity().1 must stay V + 1");

        let mut mem = Lm::parse_with_classes(&model, &classes).unwrap();
        mem.add_kn(&kn).unwrap();
        mem.add_tri_for(Profile::Formal, tri_f).unwrap();
        mem.add_tri_for(Profile::Chat, tri_c).unwrap();
        assert!(!mem.is_mapped());
        assert_eq!(mem.classes_is_mapped(), Some(false));
        assert_eq!(mem.kn_is_mapped(), Some(false));
        assert_eq!(mem.tri_is_mapped(Profile::Formal), Some(false));
        assert_eq!(mem.tri_is_mapped(Profile::Chat), Some(false));

        assert_eq!(lm.sha256(), mem.sha256());
        assert_eq!(lm.identity(), mem.identity());
        assert_eq!(lm.kn_sha256(), mem.kn_sha256());
        assert_eq!(lm.kn_tag(Profile::Chat), mem.kn_tag(Profile::Chat));
        assert_eq!(lm.kn_tag(Profile::Formal), mem.kn_tag(Profile::Formal));
        assert_eq!(lm.tri_tag(Profile::Chat), mem.tri_tag(Profile::Chat));
        assert_eq!(lm.tri_tag(Profile::Formal), mem.tri_tag(Profile::Formal));
        for w in ["<s>", "</s>", "a", "b", "zzz"] {
            assert_eq!(lm.word_id(w), mem.word_id(w));
            assert_eq!(lm.count(w), mem.count(w));
            let s1: Vec<u32> = lm.successor_ids(w).iter().collect();
            let s2: Vec<u32> = mem.successor_ids(w).iter().collect();
            assert_eq!(s1, s2);
        }
        for profile in [Profile::Chat, Profile::Formal] {
            let cfg = lm.scoring(profile);
            for u in [None, Some("<s>"), Some("a"), Some("b")] {
                for v in ["<s>", "a", "b", "zzz"] {
                    for w in ["a", "b", "<s>", "</s>", "zzz"] {
                        assert_eq!(lm.has_bigram(v, w), mem.has_bigram(v, w));
                        assert_eq!(lm.prob(v, w, 0.1).to_bits(), mem.prob(v, w, 0.1).to_bits());
                        assert_eq!(lm.word(0.5, v, w, -1.0).to_bits(), mem.word(0.5, v, w, -1.0).to_bits());
                        assert_eq!(lm.word3(cfg, u, v, w, -1.0).to_bits(), mem.word3(cfg, u, v, w, -1.0).to_bits());
                    }
                    assert_eq!(lm.eos(0.5, v).to_bits(), mem.eos(0.5, v).to_bits());
                    assert_eq!(lm.eos3(cfg, u, v).to_bits(), mem.eos3(cfg, u, v).to_bits());
                }
            }
        }
        drop(lm);
        drop(mem);

        // Error priority checks: remove side files cleanly first.
        let _ = std::fs::remove_file(&tf);
        let _ = std::fs::remove_file(&tc);
        let _ = std::fs::remove_file(&k);

        // 0-byte .sjlm without classes -> Format; 0-byte .sjlm + classes == true + missing classes.sjc -> Io.
        std::fs::write(&m, []).unwrap();
        assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Format), "0-byte model without classes");
        assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Format), "0-byte model with classes present");
        std::fs::remove_file(&c).unwrap();
        assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Io), "0-byte model + classes == true + missing classes.sjc");

        // Truncated and bad-magic .sjlm -> Format.
        std::fs::write(&m, &model[..model.len() - 1]).unwrap();
        assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Format), "truncated model");
        let mut bad_magic = model.clone();
        bad_magic[7] = b'2';
        std::fs::write(&m, &bad_magic).unwrap();
        assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Format), "bad magic model");

        // Restore valid .sjlm: missing classes.sjc -> Io, 0-byte classes.sjc -> Format.
        std::fs::write(&m, &model).unwrap();
        assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Io), "missing classes.sjc");
        std::fs::write(&c, []).unwrap();
        assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Format), "0-byte classes.sjc");

        // Restore valid classes.sjc: 0-byte kn.sjkn -> KnSide.
        std::fs::write(&c, &classes).unwrap();
        std::fs::write(&k, []).unwrap();
        assert_eq!(Lm::load_opts(&m, true, true, &[]).err(), Some(LmError::KnSide), "0-byte kn.sjkn");
        std::fs::remove_file(&k).unwrap();

        // Directory paths for kn.sjkn -> KnSide, classes.sjc -> Io, model -> Io.
        std::fs::create_dir(&k).unwrap();
        assert_eq!(Lm::load_opts(&m, true, true, &[]).err(), Some(LmError::KnSide), "directory kn.sjkn");
        std::fs::remove_dir(&k).unwrap();

        std::fs::remove_file(&c).unwrap();
        std::fs::create_dir(&c).unwrap();
        assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Io), "directory classes.sjc");
        std::fs::remove_dir(&c).unwrap();

        std::fs::remove_file(&m).unwrap();
        std::fs::create_dir(&m).unwrap();
        assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Io), "directory model");
        std::fs::remove_dir(&m).unwrap();

        #[cfg(unix)]
        {
            let mkfifo = |p: &Path| {
                assert!(std::process::Command::new("mkfifo").arg(p).status().unwrap().success(), "mkfifo");
            };

            // Dangling symlink and FIFO for model -> Io.
            std::os::unix::fs::symlink(dir.join("missing.sjlm"), &m).unwrap();
            assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Io), "dangling symlink model");
            std::fs::remove_file(&m).unwrap();
            mkfifo(&m);
            assert_eq!(Lm::load_opts(&m, false, false, &[]).err(), Some(LmError::Io), "FIFO model");
            std::fs::remove_file(&m).unwrap();

            // Dangling symlink and FIFO for classes.sjc -> Io.
            std::fs::write(&m, &model).unwrap();
            std::os::unix::fs::symlink(dir.join("missing.sjc"), &c).unwrap();
            assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Io), "dangling symlink classes.sjc");
            std::fs::remove_file(&c).unwrap();
            mkfifo(&c);
            assert_eq!(Lm::load_opts(&m, true, false, &[]).err(), Some(LmError::Io), "FIFO classes.sjc");
            std::fs::remove_file(&c).unwrap();

            // Dangling symlink and FIFO for kn.sjkn -> KnSide.
            std::fs::write(&c, &classes).unwrap();
            std::os::unix::fs::symlink(dir.join("missing.sjkn"), &k).unwrap();
            assert_eq!(Lm::load_opts(&m, true, true, &[]).err(), Some(LmError::KnSide), "dangling symlink kn.sjkn");
            std::fs::remove_file(&k).unwrap();
            mkfifo(&k);
            assert_eq!(Lm::load_opts(&m, true, true, &[]).err(), Some(LmError::KnSide), "FIFO kn.sjkn");
            std::fs::remove_file(&k).unwrap();
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn malformed_header_huge_vocab_returns_format_without_oom() {
        let mut buf = b"SJLM0001".to_vec();
        buf.extend(u32::MAX.to_le_bytes());
        buf.extend(1u64.to_le_bytes());
        buf.extend(0u64.to_le_bytes());
        buf.extend(0.75f64.to_le_bytes());
        assert_eq!(buf.len(), 36);
        assert_eq!(Lm::parse(&buf).err(), Some(LmError::Format));
    }

    #[test]
    fn successors_bounds_and_search() {
        let empty_raw = MappedBytes::Mem(Vec::new());
        let empty = Successors { raw: &empty_raw, off: 0, len: 0, low24: false, fence: SuccFence::None };
        assert_eq!(empty.len(), 0);
        assert!(empty.is_empty());
        assert_eq!(empty.get(0), None);
        assert_eq!(empty.get(usize::MAX / 4), None);
        assert_eq!(empty.get(usize::MAX), None);
        assert_eq!(empty.binary_search(&10), Err(0));
        assert_eq!(empty.iter().collect::<Vec<_>>(), Vec::<u32>::new());

        let mut bytes = Vec::new();
        for x in [2u32, 5, 9, 14] {
            bytes.extend(x.to_le_bytes());
        }
        let raw = MappedBytes::Mem(bytes);
        let s = Successors { raw: &raw, off: 0, len: 4, low24: false, fence: SuccFence::None };
        assert_eq!(s.len(), 4);
        assert!(!s.is_empty());
        assert_eq!(s.get(0), Some(2));
        assert_eq!(s.get(1), Some(5));
        assert_eq!(s.get(2), Some(9));
        assert_eq!(s.get(3), Some(14));
        assert_eq!(s.get(4), None);
        assert_eq!(s.get(usize::MAX / 4), None);
        assert_eq!(s.get(usize::MAX), None);
        assert_eq!(s.binary_search(&1), Err(0));
        assert_eq!(s.binary_search(&2), Ok(0));
        assert_eq!(s.binary_search(&6), Err(2));
        assert_eq!(s.binary_search(&9), Ok(2));
        assert_eq!(s.binary_search(&14), Ok(3));
        assert_eq!(s.binary_search(&20), Err(4));
        assert_eq!(s.iter().collect::<Vec<_>>(), vec![2, 5, 9, 14]);
    }
    // ---- ITEM-F4 / ITEM-G1: the engine's capped lexicon (a capped core from the files' words as bits, the pack layer capped over it) against `with_packs` (the text) ----

    fn ones(bits: &[u64]) -> u32 {
        bits.iter().map(|b| b.count_ones()).sum()
    }

    /// What the two capped lexicons answer, the scores bit for bit: every reading's capped entries and each word's demotion and forced mark, the colloquial
    /// readings' words with the switch on, the lists `readings` gives, the forced words and `is_overlay_only` of every word. The two are laid out differently
    /// (the layered one keeps its pack entries apart from the core's), so entry positions are not compared, only what is asked of them.
    fn assert_same_capped(a: &CappedLexicon, b: &CappedLexicon, lm: &Lm, what: &str) {
        let keys: Vec<Vec<String>> = (0..a.base().reading_count()).map(|r| a.base().reading_syllables(r).into_iter().map(String::from).collect()).collect();
        let mut words: HashSet<String> = HashSet::new();
        for k in &keys {
            let bits = |c: &CappedLexicon| c.entries(k).into_iter().map(|(w, s)| (w.to_string(), s.to_bits())).collect::<Vec<_>>();
            assert_eq!(bits(a), bits(b), "{what}: capped entries of {k:?}");
            for (w, _) in a.entries(k) {
                let d = |c: &CappedLexicon| c.best_lp_delta(k, &w).map(|(s, d)| (s.to_bits(), d.to_bits()));
                assert_eq!((d(a), a.is_pack(&w)), (d(b), b.is_pack(&w)), "{what}: demotion or forced mark of {w} under {k:?}");
                words.insert(w.to_string());
            }
        }
        // The colloquial rows are capped like any other word: asked for with the switch on, under every reading that has one.
        for k in &keys {
            for (w, _) in a.base().entries_with(k, true) {
                let d = |c: &CappedLexicon| c.best_lp_delta_with(k, &w, true).map(|(s, d)| (s.to_bits(), d.to_bits()));
                assert_eq!(d(a), d(b), "{what}: colloquial-switch score of {w} under {k:?}");
                words.insert(w.to_string());
            }
        }
        assert_eq!(a.packs.iter().map(|&(o, l)| a.base().str_at(o, l)).collect::<Vec<_>>(), b.packs.iter().map(|&(o, l)| b.base().str_at(o, l)).collect::<Vec<_>>(), "{what}: forced words");
        for w in &words {
            assert_eq!(a.base().is_overlay_only(w), b.base().is_overlay_only(w), "{what}: is_overlay_only of {w}");
        }
        let list = |c: &CappedLexicon| c.readings(lm).map(|(k, v)| (k.join("-"), v.into_iter().map(|(w, s)| (w.to_string(), s.to_bits())).collect::<Vec<_>>())).collect::<HashMap<_, _>>();
        assert_eq!(list(a), list(b), "{what}: readings()");
    }

    /// A small lexicon with the cases the shipped data has none of: a word only a colloquial row has (no index), a pack word the model never saw, a word of the
    /// core that a pack row has too, and overlay files with `\r\n` line ends and a two-field row whose word is its last field (so a `\r` left on it would hide
    /// the word). The one-text lexicon with the packs' rows in it (`with_packs`) and the core's lexicon with the packs' rows as a layer, capped from the files'
    /// words as bits (`capped_core_streamed`) and by `layered`, answer alike. (The packs may not hold a colloquial row: `pack_layer.rs`.)
    #[test]
    fn word_masks_equal_the_text_on_colloquial_words_and_crlf_files() {
        let c = crate::tone3::COLLOQ_TAG;
        let base = "x a -0.1\ny b -0.1\nx-y ab -0.2\nz c -0.1\n";
        let overlay = vec![format!("y-x\tab\t-0.1\t0"), format!("x\t只\t-0.1\t{c}"), format!("y\ta\t-0.3\t{c}")];
        let names = vec!["x\t名\t-0.5\t0".to_string(), "z\tc".to_string()];
        let oov = vec!["x\t占\t-0.5\tacg-oov".to_string(), "y\t站\t-0.5\tacg".to_string()];
        let other = vec!["y\t甲\t-0.5\t0".to_string(), "x\tb\t-0.05\t0".to_string()];
        let text = |ls: &[String]| ls.iter().map(|l| format!("{l}\n")).collect::<String>();
        // The lexicon takes the rows (a two-field line is no overlay row); the capping reads the files.
        let rows = |ls: &[String]| text(&ls.iter().filter(|l| l.split('\t').count() == 4).cloned().collect::<Vec<_>>());
        let core_builder = || {
            let mut b = crate::Builder::default();
            b.feed_base(base);
            b.feed_overlay(&rows(&overlay), crate::OverlayLayer::Overlay);
            b.feed_overlay(&rows(&names), crate::OverlayLayer::Names);
            b
        };
        let mut one = core_builder();
        one.feed_overlay(&text(&oov), crate::OverlayLayer::PackOov);
        one.feed_overlay(&text(&other), crate::OverlayLayer::PackOther);
        let one = Arc::new(one.finish(None, crate::apply_variant_order).unwrap());
        let core = core_builder().finish(None, crate::apply_variant_order).unwrap();
        let (pack_rows, oov_rows) = (text(&oov) + &text(&other), text(&oov));
        let layered = Arc::new(core.with_layer_exempt(&pack_rows, oov_rows.len()).unwrap());
        assert!(layered.find_wix("只").is_none() && layered.find_wix("占").is_some(), "premise: a colloquial-only word has no index, a pack word has one");

        let lm = Lm::parse(&tiny()).unwrap();
        let overlay_text = text(&overlay) + &text(&names) + &pack_rows;
        let old = CappedLexicon::with_packs(one.clone(), &overlay_text, &oov_rows, &lm, None).unwrap();
        let dir = std::env::temp_dir().join(format!("shanjie-wordmasks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let crlf = |ls: &[String]| ls.iter().map(|l| format!("{l}\r\n")).collect::<String>();
        std::fs::write(dir.join("overlay-add.tsv"), crlf(&overlay)).unwrap();
        std::fs::write(dir.join("names-add.tsv"), crlf(&names)).unwrap();
        let capped_core = crate::engine::capped_core_streamed(&core, &dir, &lm, None);
        let _ = std::fs::remove_dir_all(&dir);
        let new = CappedLexicon::layered(layered.clone(), Arc::new(capped_core.unwrap()), &lm, None).unwrap();
        assert_same_capped(&old, &new, &lm, "colloquial words, crlf");
        // the cases are in play: the capping changed scores; the forced word is kept apart and the unseen pack word is not capped
        assert_ne!((0..old.core.ents.len()).map(|p| old.core.ents.get(p).score.to_bits()).collect::<Vec<_>>(), (0..one.core_ents()).map(|p| one.core_ent(p).score.to_bits()).collect::<Vec<_>>(), "capped");
        // measured: the overlay words at entry positions (the words of the overlay, names and pack files, over every entry that holds one; the colloquial rows included)
        assert!(ones(&old.core.overlay_bits) == 12 && ones(&old.core.pack_bits) == 2, "overlay {} pack {}", ones(&old.core.overlay_bits), ones(&old.core.pack_bits));
        assert!(old.is_pack("占") && !old.is_pack("站") && new.is_pack("占") && !new.is_pack("站"));
        let rows_c = old.base.colloq_ranges().flatten().count();
        assert_eq!(rows_c, 2, "the colloquial entries: 只, a");
        // what the layer remembers of its rows: two words of the exempt packs (占, 站), four pack words in all (and 甲, b of the other pack), one forced
        let l = layered.lay().unwrap();
        let flagged = |bit: u8| (0..l.n_ents()).filter(|&q| l.src(q) == u32::MAX && l.flags(q) & bit != 0).map(|q| layered.word(layered.core_ents() + q)).collect::<HashSet<_>>().len();
        assert_eq!((flagged(crate::ROW_EXEMPT), flagged(crate::ROW_PACK), flagged(crate::ROW_FORCED)), (2, 4, 1));
        // a missing file is a failed load, not an empty set
        assert!(crate::engine::stream_capping_word_bits(&core, &dir).is_err());
    }

    #[test]
    fn flypy_toneless_decode_and_candidates_respect_tones_learn_fuzzy_and_newwords() {
        let text = "\
ㄋㄧˇ 你 -1.5
ㄋㄧˋ 逆 -3.2
ㄏㄠˇ 好 -1.4
ㄏㄠˋ 號 -3.0
ㄋㄧˇ-ㄏㄠˇ 你好 -1.8
ㄋㄧˋ-ㄏㄠˋ 匿號 -5.5
ㄓㄨㄥ 中 -6.5
ㄗㄨㄥ 宗 -1.0
";
        let lex = Arc::new(crate::Lexicon::parse(text).unwrap());
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex, "", "", &lm, None).unwrap();

        let ms = crate::flypy::ShuangpinScheme::builtin_microsoft();
        let fkb = crate::flypy::FirstKeyBodies::build(&capped.base.toneless(), &ms);
        let segs = crate::flypy::segment_with(&ms, "nihk");
        let paths = decode_segment_toneless(
            &capped,
            &segs,
            &lm,
            lm.scoring(Profile::Chat),
            "<s>",
            End::Eos,
            crate::BEAM_S1,
            None,
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!((paths[0].1[0].0).0, "你好");
        assert_eq!(paths[0].1[0].1, vec!["ㄋㄧˇ".to_string(), "ㄏㄠˇ".to_string()]);

        // Mixed-word edge ("值" under ["ㄓˊ"]) beats a higher-unigram homophone ("直") on toneless "vi".
        let mixed_lex_text = "\
ㄓˊ 直 -0.5
ㄓˊ 值 -3.0
";
        let mixed_lex = Arc::new(crate::Lexicon::parse(mixed_lex_text).unwrap());
        let mixed_capped = CappedLexicon::with_packs(mixed_lex, "", "", &lm, None).unwrap();
        let vi_segs = crate::flypy::segment("vi");
        let plain_vi = decode_segment_toneless(
            &mixed_capped,
            &vi_segs,
            &lm,
            lm.scoring(Profile::Chat),
            "<s>",
            End::Eos,
            crate::BEAM_S1,
            None,
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!((plain_vi[0].1[0].0).0, "直");
        assert!(!(plain_vi[0].1[0].0).6);
        let r_val = vec!["ㄓˊ".to_string()];
        let edges = [(1usize, "值", r_val.as_slice())];
        let mixed_vi = decode_segment_toneless(
            &mixed_capped,
            &vi_segs,
            &lm,
            lm.scoring(Profile::Chat),
            "<s>",
            End::Eos,
            crate::BEAM_S1,
            None,
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            None,
            false,
            Some((edges.as_slice(), MIXED_BONUS)),
        )
        .unwrap();
        assert_eq!((mixed_vi[0].1[0].0).0, "值");
        assert!((mixed_vi[0].1[0].0).6, "mixed-word edge marker must be set");
        assert_eq!(mixed_vi[0].1[0].1, r_val);

        // Cross-tone learning under ["ㄋㄧˋ", "ㄏㄠˋ"] with context "他" boosts "匿號" above "你好".
        let mut learner = Learner::default();
        learner.teach(
            "他",
            &["ㄋㄧˋ".into(), "ㄏㄠˋ".into()],
            "匿號",
            "你好",
            100,
        );
        let learn = Learn {
            learner: &learner,
            before: "他",
            after: None,
            today: 100,
            eps_global: crate::lm::LEARN_EPS_GLOBAL,
            sinit: Sinit::Off,
            user: None,
        };
        let learned_paths = decode_segment_toneless(
            &capped,
            &segs,
            &lm,
            lm.scoring(Profile::Chat),
            "<s>",
            End::Eos,
            crate::BEAM_S1,
            Some(&learn),
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!((learned_paths[0].1[0].0).0, "匿號");

        // New word ("你號" under ["ㄋㄧˇ", "ㄏㄠˋ"]) appears in candidates and decode when active.
        let mut new_learner = Learner::default();
        new_learner.learn_new(&["ㄋㄧˇ".into(), "ㄏㄠˋ".into()], "你號", 100);
        let new_entries = new_learner.new_word_entries(100, false);
        let cands = capped.toneless_candidates(
            &segs,
            None,
            &fkb,
            &lm,
            Profile::Chat,
            "",
            Some((&new_learner, 100, 0.0)),
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            false,
            &new_entries,
            None,
        );
        assert!(cands.iter().any(|c| c.word == "你好" && c.span_len == 2));
        assert!(cands.iter().any(|c| c.word == "你號" && c.learned_new && c.span_len == 2));
        assert!(cands.iter().any(|c| c.word == "你" && c.span_len == 1));

        // Fuzzy-sound rescue: "vs" (ㄓㄨㄥ) finds "宗" (ㄗㄨㄥ) when bit 1 (ㄓ/ㄗ) is on.
        let f_segs = crate::flypy::segment("vs");
        let f_paths = decode_segment_toneless(
            &capped,
            &f_segs,
            &lm,
            lm.scoring(Profile::Chat),
            "<s>",
            End::Eos,
            crate::BEAM_S1,
            None,
            false,
            1 << 1,
            crate::fuzzy::DELTA_SOUND,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!((f_paths[0].1[0].0).0, "宗");
        assert!((f_paths[0].1[0].0).4, "fuzzy-sound marker set on rescue word");

        // Incomplete single key 'n' shows initial candidates.
        let icands = capped.toneless_candidates(
            &[],
            Some('n'),
            &fkb,
            &lm,
            Profile::Chat,
            "",
            None,
            false,
            0,
            crate::fuzzy::DELTA_SOUND,
            false,
            &[],
            None,
        );
        assert!(icands.iter().any(|c| c.word == "你" && c.span_len == 1));
    }

    /// What a pick starts from is the same in the completions as in the decoder when a word of the user sounds like it, for the words of the lexicon
    /// under the same keys and for that word; without one a completion starts from its own reading, as before there were such words.
    #[test]
    fn a_completion_and_the_decoder_start_a_pick_from_the_same_score() {
        // 約信 is above a word of the user, and only another tone has it. 月中 is below one. ㄓㄨㄥ ㄒㄧㄣ has nothing but colloquial rows.
        let base = "ㄩㄝˋ 月 -4.0\nㄩㄝ 約 -4.2\nㄒㄧㄣ 心 -4.0\nㄒㄧㄣˋ 信 -4.2\nㄓㄨㄥ 中 -3.0\nㄓㄨㄥˋ 重 -3.5\nㄩㄝˋ-ㄒㄧㄣ 月薪 -5.6\nㄩㄝˋ-ㄒㄧㄣ 悅心 -6.0\nㄩㄝ-ㄒㄧㄣˋ 約信 -1.0\nㄩㄝˋ-ㄓㄨㄥ 月中 -5.0\n";
        let colloquial = "ㄩㄝ-ㄒㄧㄣ\t曰心\t-0.5\tcolloq\nㄓㄨㄥ-ㄒㄧㄣ\t中心\t-1.5\tcolloq\nㄓㄨㄥˋ-ㄒㄧㄣ\t重心\t-1.2\tcolloq\n";
        let lex = Arc::new(Lexicon::parse_layers(base, &[(colloquial, crate::OverlayLayer::Overlay)], None).unwrap());
        assert_eq!(lex.colloq_rows().len(), 3);
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap();
        let scheme = crate::flypy::ShuangpinScheme::builtin_microsoft();
        let tl = lex.toneless();
        let fkb = crate::flypy::FirstKeyBodies::build(&tl, &scheme);
        let keys = |r: &[String]| -> String { r.iter().map(|s| scheme.iter_pairs().filter(|(_, b)| b.contains(&crate::flypy::strip_tone(s))).map(|((a, b), _)| format!("{a}{b}")).min().unwrap()).collect() };
        let learner = Learner::default();
        let mut seen: Vec<(bool, String, f64)> = Vec::new();
        for (reading, word) in [("ㄩㄝˋ ㄒㄧㄣ", "閱心"), ("ㄩㄝˋ ㄒㄧㄣ", "悅心"), ("ㄩㄝˋ ㄓㄨㄥ", "閱中"), ("ㄓㄨㄥ ㄒㄧㄣ", "鐘心")] {
            let segs = crate::flypy::segment(&keys(&reading.split(' ').map(String::from).collect::<Vec<_>>()));
            let list = crate::user_words::UserWords::parse(format!("{}\n{reading}\t{word}\n", crate::user_words::HEADER).as_bytes()).ok().unwrap();
            for (colloq, added) in [(false, false), (false, true), (true, false), (true, true)] {
                let user = added.then_some(Toneless { user: crate::user_words::User { words: &list, score: crate::user_words::SCORE }, learner: &learner, today: 0 });
                let mine = user.map_or_else(Vec::new, |u| u.listed(&segs));
                let items = toneless_span_items(&capped, tl.span_body_combos(&segs), &segs, 2, None, &[], &mine, 0, crate::fuzzy::DELTA_SOUND, colloq, None);
                let scfg = TonelessScoreCfg { boost: None, reading: None, learner: None, hist_key: "", learn_ctx: "", demote: false, allow_sstart_multi: true, user, colloq };
                let env = FlypyCompEnv::new(&capped, &fkb, &lm, Profile::Chat, "", "", scfg, &[], String::new(), colloq, &[], user);
                for it in items {
                    let alone = if it.pos.is_some() { capped.cent(it.range.start).score } else { it.lp0 };
                    let got = env.base_of_a_pick(&it.r_span, alone);
                    assert_eq!(got, if added { it.best } else { alone }, "{} for {word}, {colloq} {added}", it.word);
                    if added {
                        seen.push((colloq, it.word.to_string(), got));
                    }
                }
            }
        }
        // Not all of them the score of the word of the user, or nothing would be compared.
        for (colloq, word, base) in [(false, "月薪", -1.0), (false, "閱心", -1.0), (true, "曰心", -1.0), (false, "月中", crate::user_words::SCORE), (false, "鐘心", crate::user_words::SCORE), (true, "鐘心", -1.2), (true, "中心", -1.2)] {
            assert!(seen.iter().any(|x| x.0 == colloq && x.1 == word && x.2 == base), "{word} {colloq}: {seen:?}");
        }
    }

    /// Half of the last syllable typed, where newer words of the user under the same keys fill the limit: they push out the one that sounds like the
    /// picked word, and the pick starts from the same score all the same.
    #[test]
    fn a_pick_starts_from_the_same_score_behind_many_newer_words() {
        let base = "ㄩㄝˋ 月 -4.0\nㄒㄧㄣ 心 -4.0\nㄒㄧㄥ 星 -4.0\nㄒㄧㄚˋ 下 -4.0\nㄒㄩㄝˇ 雪 -4.0\nㄩㄝˋ-ㄒㄧㄣ 月薪 -5.6\nㄩㄝˋ-ㄒㄧㄥ 月星 -5.0\nㄩㄝˋ-ㄒㄧㄚˋ 月下 -5.2\nㄩㄝˋ-ㄒㄩㄝˇ 月雪 -5.3\n";
        let lex = Arc::new(Lexicon::parse(base).unwrap());
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex.clone(), "", "", &lm, None).unwrap();
        let tl = lex.toneless();
        let fkb = crate::flypy::FirstKeyBodies::build(&tl, &crate::flypy::ShuangpinScheme::builtin_microsoft());
        let segs = crate::flypy::segment("ytxn");
        let learner = Learner::default();
        let most = crate::user_words::DECODE_PER_READING;
        for newer in [0, most - 1, most, most + 9] {
            let lines: String = (0..newer).map(|i| format!("ㄩㄝˋ ㄒㄧㄥ\t月{}\n", char::from_u32(0x5000 + i as u32).unwrap())).collect();
            let list = crate::user_words::UserWords::parse(format!("{}\nㄩㄝˋ ㄒㄧㄣ\t閱心\n{lines}", crate::user_words::HEADER).as_bytes()).ok().unwrap();
            let user = Toneless { user: crate::user_words::User { words: &list, score: crate::user_words::SCORE }, learner: &learner, today: 0 };
            let scfg = TonelessScoreCfg { boost: None, reading: None, learner: None, hist_key: "", learn_ctx: "", demote: false, allow_sstart_multi: true, user: Some(user), colloq: false };
            let env = FlypyCompEnv::new(&capped, &fkb, &lm, Profile::Chat, "", "", scfg, &[], String::new(), false, &[], Some(user));
            let half = env.items_with_tail(&segs[..1], 'x');
            assert_eq!(half.iter().any(|it| it.word == "閱心"), newer < most, "premise: {newer}");
            let full = toneless_span_items(&capped, tl.span_body_combos(&segs), &segs, 2, None, &[], &user.tried(&segs), 0, crate::fuzzy::DELTA_SOUND, false, None);
            let best = |items: &[TonelessItem<'_>], word: &str| items.iter().find(|it| it.word == word).map(|it| it.best);
            assert_eq!((best(&half, "月薪"), best(&full, "月薪")), (Some(crate::user_words::SCORE), Some(crate::user_words::SCORE)), "{newer}");
            // Each sound has its own: nothing of the user sounds like these two, nor like the third as long as there are no newer words.
            let own = |word: &str| Some(capped.cent(half.iter().find(|it| it.word == word).unwrap().range.start).score);
            assert_eq!((best(&half, "月下"), best(&half, "月雪")), (own("月下"), own("月雪")), "{newer}");
            assert!(own("月下") != own("月雪"), "premise");
            assert_eq!(best(&half, "月星"), if newer == 0 { own("月星") } else { Some(crate::user_words::SCORE) });
        }
    }

    #[test]
    fn flypy_sstart_layer_splits_on_fine_sep_and_respects_end_marker() {
        let segs2 = crate::flypy::segment("hkma"); // ㄏㄠ, ㄇㄚ
        let segs3 = crate::flypy::segment("hkmabj"); // ㄏㄠ, ㄇㄚ, ㄅㄢ

        let coarse = crate::learn::record_key(crate::learn::SENTINEL.to_string(), Some("ㄏㄠˇ"));
        let mid = crate::learn::mid_key(Some("ㄏㄠˇ"), Some("ㄇㄚ")).unwrap();
        let fine_eos = crate::learn::fine_key(Some("ㄏㄠˇ"), Some("ㄇㄚ"), None).unwrap();
        let fine_3 = crate::learn::fine_key(Some("ㄏㄠˇ"), Some("ㄇㄚ"), Some("ㄅㄢ")).unwrap();

        fn rest(k: &str) -> &str {
            &k[crate::learn::NEXT_PREFIX.len()..]
        }
        assert_eq!(flypy_sstart_layer(rest(&coarse), &segs2, None), Some(SinitLayer::Coarse));
        assert_eq!(flypy_sstart_layer(rest(&mid), &segs2, None), Some(SinitLayer::Mid));
        assert_eq!(flypy_sstart_layer(rest(&fine_eos), &segs2, None), Some(SinitLayer::Fine));
        assert_eq!(flypy_sstart_layer(rest(&fine_eos), &segs2, Some("ㄅㄢ")), None);
        assert_eq!(flypy_sstart_layer(rest(&fine_eos), &segs3, None), None);
        assert_eq!(flypy_sstart_layer(rest(&fine_3), &segs3, None), Some(SinitLayer::Fine));
    }

    #[test]
    fn flypy_toneless_fuzzy_sound_ties_break_deterministically_across_per_key_cap() {
        // Build PER_KEY + 4 single-char words across "ㄗㄨㄥ" and "ㄗㄨㄥˇ" with identical score -2.0
        // so ties straddle the PER_KEY cap after HashMap collection.
        let mut lex_text = String::from("ㄓㄨㄥ 中 -10.0\n");
        let words: Vec<String> = ('a'..='z').take(crate::PER_KEY + 4).map(|c| c.to_string()).collect();
        for (i, w) in words.iter().enumerate() {
            let r = if i % 2 == 0 { "ㄗㄨㄥ" } else { "ㄗㄨㄥˇ" };
            lex_text.push_str(&format!("{r} {w} -2.0\n"));
        }
        let lex = Arc::new(crate::Lexicon::parse(&lex_text).unwrap());
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex, "", "", &lm, None).unwrap();
        let segs = crate::flypy::segment("vs");

        let mut first_order: Option<Vec<String>> = None;
        for _ in 0..8 {
            let items = toneless_span_items(
                &capped,
                vec![],
                &segs,
                1,
                None,
                &[],
                &[],
                1 << 1,
                crate::fuzzy::DELTA_SOUND,
                false,
                Some(crate::PER_KEY),
            );
            let got: Vec<String> = items.into_iter().map(|it| it.word.to_string()).collect();
            assert_eq!(got.len(), crate::PER_KEY);
            assert_eq!(got, words[..crate::PER_KEY].to_vec());
            if let Some(prev) = &first_order {
                assert_eq!(prev, &got);
            } else {
                first_order = Some(got);
            }
        }
    }

    #[test]
    fn decode_segment_pattern_matches_fuzzy_when_toneless_is_unique() {
        use crate::pattern::{PatternIndex, Unit};
        let words = ["<s>", "</s>", "下", "下來", "來", "分析"];
        let model = lm_bytes(
            &words,
            &[0, 0, 4, 5, 6, 8],
            &[(0, 9, &[(2, 4), (3, 5)]), (2, 6, &[(4, 6)]), (4, 8, &[(5, 8)])],
        );
        let lm = Lm::parse(&model).unwrap();
        let lex_text = "\
ㄒㄧㄚˋ 下 -1.0
ㄒㄧㄚˋ 嚇 -2.0
ㄌㄞˊ 來 -1.0
ㄒㄧㄚˋ-ㄌㄞˊ 下來 -1.0
ㄈㄣ-ㄒㄧ 分析 -3.0
ㄈㄣ 分 -1.5
ㄒㄧ 析 -1.5
";
        let (lex_raw, rd) = crate::reading::test_support::built(lex_text, None, "");
        let lex = Arc::new(lex_raw);
        let index = PatternIndex::new(&lex);
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap().with_reading(rd);
        let syls: Vec<String> = ["ㄒㄧㄚˋ", "ㄌㄞˊ", "ㄈㄣ", "ㄒㄧ"].iter().map(|s| s.to_string()).collect();
        let units = [
            Unit::Full("ㄒㄧㄚ".to_string()),
            Unit::Full("ㄌㄞ".to_string()),
            Unit::Full("ㄈㄣ".to_string()),
            Unit::Full("ㄒㄧ".to_string()),
        ];
        let fz = decode_segment_fuzzy(&capped, &syls, &lm, 0.5, "<s>", End::Eos, 64, None, true, 0, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
        let pt = decode_segment_pattern(&capped, &index, &units, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        let surface = |ws: &[DecodedWord]| ws.iter().map(|w| w.0.as_str()).collect::<String>();
        assert_eq!(pt.len(), fz.len(), "same number of n-best paths");
        for ((ps, pw), (fs, fw)) in pt.iter().zip(&fz) {
            assert_eq!(surface(pw), surface(fw));
            assert!((ps - fs).abs() < 1e-9, "score mismatch for {}: pattern {ps} vs fuzzy {fs}", surface(pw));
        }
    }

    #[test]
    fn decode_segment_pattern_decodes_abbr_span() {
        use crate::pattern::{PatternIndex, Unit};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex_text = "\
ㄒㄧˇ-ㄏㄨㄢ 喜歡 -1.0
ㄒㄧˇ 洗 -2.0
ㄏㄨㄢ 歡 -2.0
ㄕˋ-ㄅㄨˊ-ㄕˋ 是不是 -1.0
";
        let lex = Arc::new(Lexicon::parse(lex_text).unwrap());
        let index = PatternIndex::new(&lex);
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap();

        let units = [Unit::Full("ㄒㄧ".to_string()), Unit::Abbr(vec!['ㄏ'])];
        let out = decode_segment_pattern(&capped, &index, &units, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        let top: String = out[0].1.iter().map(|w| w.0.as_str()).collect();
        assert_eq!(top, "喜歡");

        let abbr_only = [Unit::Abbr(vec!['ㄙ', 'ㄕ']), Unit::Abbr(vec!['ㄅ']), Unit::Abbr(vec!['ㄙ', 'ㄕ'])];
        let out = decode_segment_pattern(&capped, &index, &abbr_only, &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap();
        let top: String = out[0].1.iter().map(|w| w.0.as_str()).collect();
        assert_eq!(top, "是不是");
    }

    #[test]
    fn decode_segment_pattern_no_match_returns_same_error_as_zhuyin() {
        use crate::pattern::{PatternIndex, Unit};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄒㄧㄚˋ 下 -1.0\n").unwrap());
        let index = PatternIndex::new(&lex);
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap();

        let pat_err = decode_segment_pattern(&capped, &index, &[Unit::Full("ㄇㄚ".to_string())], &lm, 0.5, "<s>", End::Eos, 64, None, true).unwrap_err();
        let zhu_err = decode_segment_fuzzy(&capped, &["ㄇㄚ".to_string()], &lm, 0.5, "<s>", End::Eos, 64, None, true, 0, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap_err();
        assert_eq!(pat_err, Error::NoPath { len: 1 });
        assert_eq!(pat_err, zhu_err);
    }

    #[test]
    fn decode_segment_pattern_rejects_mismatched_index_and_keeps_undemoted_reading() {
        use crate::pattern::{PatternIndex, Unit};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex_a = Arc::new(Lexicon::parse("ㄋㄧˇ 你 -1.0\n").unwrap());
        let lex_b = Arc::new(Lexicon::parse("ㄏㄠˇ 好 -1.0\n").unwrap());
        let idx_a = PatternIndex::new(&lex_a);
        let capped_b = CappedLexicon::new(lex_b, "", &lm, None).unwrap();
        // Passing lex_a's PatternIndex with lex_b's CappedLexicon must return NoPath, never wrong words.
        assert_eq!(
            decode_segment_pattern(&capped_b, &idx_a, &[Unit::Full("ㄋㄧ".into())], &lm, 0.5, "<s>", End::Eos, 32, None, true).unwrap_err(),
            Error::NoPath { len: 1 }
        );

        // Same word under two toned readings: higher raw-score reading is demoted (-5.0), lower raw-score reading is not.
        // Pattern decoding must preserve the undemoted reading and return its exact toned reading as the winner.
        let lex_d = Arc::new(Lexicon::parse("ㄨㄟˊ 為 -1.0\nㄨㄟˋ 為 -2.0\nㄨㄟˇ 偉 -3.0\n").unwrap());
        let idx_d = PatternIndex::new(&lex_d);
        let dem = Demote::parse("ㄨㄟˊ\t為\t5.0\ttest\ttest\n").unwrap();
        let capped_d = CappedLexicon::new(lex_d, "", &lm, Some(&dem)).unwrap();
        let out = decode_segment_pattern_flagged(&capped_d, &idx_d, &[Unit::Full("ㄨㄟ".into())], &lm, 0.5, "<s>", End::Eos, 32, None, true).unwrap();
        assert_eq!(out[0].0 .1[0].0, "為");
        assert_eq!(out[0].2, vec![vec!["ㄨㄟˋ".to_string()]], "undemoted reading must win and be preserved");
        // Cached path must produce the exact same winner and toned reading.
        let mut cache = PatternDecodeCache::default();
        let out_c = decode_segment_pattern_cached(&capped_d, &idx_d, &[Unit::Full("ㄨㄟ".into())], &lm, 0.5, "<s>", 32, None, true, &mut cache).unwrap();
        assert_eq!(out_c[0].0 .1[0].0, "為");
        assert_eq!(out_c[0].2, vec![vec!["ㄨㄟˋ".to_string()]]);
    }

    #[test]
    fn pattern_sources_shares_word_quota_and_preserves_unlearned_reading() {
        use crate::pattern::{PatternIndex, Unit};
        let lm = Lm::parse(&tiny()).unwrap();
        // 1. Per-word quota: 4 mutually non-dominated penalized readings of 甲 must share 1 slot of PATTERN_WORDS_PENALIZED (4),
        // leaving room for 乙 under the same penalized reading.
        let lex_q = Arc::new(Lexicon::parse(concat!(
            "ㄙ 斯 -1.0\n",
            "ㄕ 甲 -1.0\n",
            "ㄕˊ 甲 -2.0\n",
            "ㄕˇ 甲 -3.0\n",
            "ㄕˋ 甲 -4.0\n",
            "ㄕˋ 乙 -5.0\n",
        ))
        .unwrap());
        let idx_q = PatternIndex::new(&lex_q);
        let dem_q = Demote::parse(concat!(
            "ㄕ\t甲\t3.0\ttest\ttest\n",
            "ㄕˊ\t甲\t2.0\ttest\ttest\n",
            "ㄕˇ\t甲\t1.0\ttest\ttest\n",
        ))
        .unwrap();
        let capped_q = CappedLexicon::new(lex_q, "", &lm, Some(&dem_q)).unwrap();
        let units_q = [Unit::AnyOf(vec![("ㄙ".into(), 0.0), ("ㄕ".into(), 2.75)])];
        let out_q = decode_segment_pattern(&capped_q, &idx_q, &units_q, &lm, 0.5, "<s>", End::Eos, 32, None, true).unwrap();
        let surfs: Vec<String> = out_q.iter().map(|(_, ws)| ws.iter().map(|w| w.0.as_str()).collect()).collect();
        assert!(surfs.contains(&"乙".to_string()), "4 Pareto readings of 甲 must not evict 乙 from PATTERN_WORDS_PENALIZED: {surfs:?}");

        // 2. Learning branch preservation: when reading 1 has a learning record (`has_reading`), reading 2 of the same word
        // must NOT be pruned by raw-score Pareto dominance before context-dependent `prob_learned` vs `prob_tri` scoring.
        let lex_l = Arc::new(Lexicon::parse("ㄨㄟˊ 為 -5.0\nㄨㄟˋ 為 -5.1\n").unwrap());
        let idx_l = PatternIndex::new(&lex_l);
        let capped_l = CappedLexicon::new(lex_l, "", &lm, None).unwrap();
        let mut learner = crate::learn::Learner::default();
        learner.teach("我的", &["ㄨㄟˊ".to_string()], "為", "", 20_000);
        let learn = Learn { learner: &learner, before: "我的", after: None, today: 20_000, eps_global: 1.0, sinit: Sinit::Off, user: None };
        let srcs = capped_l.pattern_sources(&idx_l, &[Unit::Full("ㄨㄟ".into())], Some(&learn), true);
        let readings: Vec<Vec<String>> = srcs.into_iter().filter_map(|s| s.names).collect();
        assert!(
            readings.contains(&vec!["ㄨㄟˊ".to_string()]) && readings.contains(&vec!["ㄨㄟˋ".to_string()]),
            "both learned and unlearned readings must survive into beam scoring: {readings:?}"
        );
    }

    fn assert_scored_bits_eq(a: &[Scored<'_>], b: &[Scored<'_>], label: &str) {
        assert_eq!(a.len(), b.len(), "{label}: n-best length mismatch");
        for (i, ((sa, wa), (sb, wb))) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(sa.to_bits(), sb.to_bits(), "{label}: path {i} score mismatch ({sa} vs {sb})");
            assert_eq!(wa.len(), wb.len(), "{label}: path {i} word count mismatch");
            for (j, (xa, xb)) in wa.iter().zip(wb.iter()).enumerate() {
                assert_eq!(xa.0, xb.0, "{label}: path {i} word {j} text mismatch");
                assert_eq!(xa.1.to_bits(), xb.1.to_bits(), "{label}: path {i} word {j} lp mismatch");
                assert_eq!(xa.2.to_bits(), xb.2.to_bits(), "{label}: path {i} word {j} delta mismatch");
                assert_eq!(xa.3, xb.3, "{label}: path {i} word {j} len mismatch");
                assert_eq!(xa.4, xb.4, "{label}: path {i} word {j} sound mismatch");
                assert_eq!(
                    xa.5.map(|(x, y)| (x.to_bits(), y.to_bits())),
                    xb.5.map(|(x, y)| (x.to_bits(), y.to_bits())),
                    "{label}: path {i} word {j} sinit_mark mismatch"
                );
                assert_eq!(xa.6, xb.6, "{label}: path {i} word {j} mixed mismatch");
            }
        }
    }

    fn assert_toneless_bits_eq(a: &[ScoredToneless<'_>], b: &[ScoredToneless<'_>], label: &str) {
        assert_eq!(a.len(), b.len(), "{label}: n-best length mismatch");
        for (i, ((sa, wa), (sb, wb))) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(sa.to_bits(), sb.to_bits(), "{label}: path {i} score mismatch ({sa} vs {sb})");
            assert_eq!(wa.len(), wb.len(), "{label}: path {i} word count mismatch");
            for (j, ((xa, ra), (xb, rb))) in wa.iter().zip(wb.iter()).enumerate() {
                assert_eq!(xa.0, xb.0, "{label}: path {i} word {j} text mismatch");
                assert_eq!(xa.1.to_bits(), xb.1.to_bits(), "{label}: path {i} word {j} lp mismatch");
                assert_eq!(xa.2.to_bits(), xb.2.to_bits(), "{label}: path {i} word {j} delta mismatch");
                assert_eq!(xa.3, xb.3, "{label}: path {i} word {j} len mismatch");
                assert_eq!(xa.4, xb.4, "{label}: path {i} word {j} sound mismatch");
                assert_eq!(
                    xa.5.map(|(x, y)| (x.to_bits(), y.to_bits())),
                    xb.5.map(|(x, y)| (x.to_bits(), y.to_bits())),
                    "{label}: path {i} word {j} sinit_mark mismatch"
                );
                assert_eq!(xa.6, xb.6, "{label}: path {i} word {j} mixed mismatch");
                assert_eq!(ra, rb, "{label}: path {i} word {j} reading mismatch");
            }
        }
    }

    #[test]
    fn zhuyin_decode_cache_matches_uncached_across_edits_tone3_learn_and_sinit() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(
            Lexicon::parse(concat!(
                "ㄨㄛˇ 我 -1.0\n",
                "ㄨㄛˇ 握 -3.0\n",
                "ㄨㄛˊ 沃 -2.5\n",
                "ㄒㄧㄤˇ 想 -1.2\n",
                "ㄒㄧㄤˊ 詳 -2.2\n",
                "ㄏㄠˇ 好 -1.1\n",
                "ㄏㄠˊ 豪 -2.4\n",
                "ㄉㄜ˙ 的 -0.8\n",
                "ㄉㄜˊ 得 -1.8\n",
                "ㄇㄚ˙ 嗎 -1.5\n",
                "ㄇㄚ 媽 -2.0\n",
                "ㄋㄧˇ 你 -1.0\n",
                "ㄋㄧˇ 擬 -3.2\n",
                "ㄙㄢ 三 -2.0\n",
                "ㄙㄢ-ㄒㄧ 3C -1.3\n",
                "ㄨㄛˇ-ㄒㄧㄤˇ 我想 -1.6\n",
                "ㄋㄧˇ-ㄏㄠˇ 你好 -1.4\n",
            ))
            .unwrap(),
        );
        let dem = Demote::parse("ㄨㄛˇ\t我\t0.5\ttest\ttest\n").unwrap();
        let capped = CappedLexicon::new(Arc::clone(&lex), "", &lm, Some(&dem)).unwrap();
        let mut cache = ZhuyinDecodeCache::default();

        let check = |cache: &mut ZhuyinDecodeCache,
                     syls: &[&str],
                     start: &str,
                     end: End<'_>,
                     learn: Option<&Learn<'_>>,
                     demote: bool,
                     fuzzy: u32,
                     recur: Option<(&RecurGrams, u64)>,
                     use_t3: bool,
                     label: &str| {
            let sv: Vec<String> = syls.iter().map(|s| (*s).to_string()).collect();
            let t3_vec = use_t3.then(|| crate::tone3::positions(&sv, &lex, true));
            let t3 = t3_vec.as_deref().map(|t| (t, crate::tone3::DELTA_TONE3));
            let rec_ref = recur.map(|(r, _)| r);
            let rec_gen = recur.map_or(0, |(_, g)| g);
            let uncached = decode_segment_fuzzy(
                &capped, &sv, &lm, 0.5, start, end, 12, learn, demote, fuzzy, crate::fuzzy::DELTA_SOUND, rec_ref, t3, None,
            )
            .unwrap();
            let cached = decode_segment_fuzzy_cached(
                &capped, &sv, &lm, 0.5, start, end, 12, learn, demote, fuzzy, crate::fuzzy::DELTA_SOUND, rec_ref, rec_gen, t3, None, cache,
            )
            .unwrap();
            assert_scored_bits_eq(&uncached, &cached, label);
        };

        // 1. Incremental typing with tone3 sandhi flipping on adjacent 3rd tones, then backspace & edit.
        let seq = ["ㄨㄛˇ", "ㄒㄧㄤˇ", "ㄏㄠˇ", "ㄉㄜ˙", "ㄋㄧˇ", "ㄇㄚ˙"];
        for k in 1..=seq.len() {
            check(&mut cache, &seq[..k], "<s>", End::Eos, None, true, 0, None, true, &format!("inc-{k}"));
        }
        // Same prefix with changed End::Next (reuses all DP columns, only closing changes).
        check(&mut cache, &seq, "<s>", End::Next { word: "好", lp: -1.1, delta: 0.0 }, None, true, 0, None, true, "end-next");
        // Backspace & middle replacement.
        check(&mut cache, &seq[..3], "<s>", End::Eos, None, true, 0, None, true, "backspace-3");
        check(&mut cache, &["ㄨㄛˇ", "ㄋㄧˇ", "ㄏㄠˇ", "ㄇㄚ˙"], "<s>", End::Eos, None, true, 0, None, true, "mid-edit");

        // 2. Learning: sentence-start coarse/mid/fine lookahead, Sinit::Off vs Lift, after change,
        // non-Han word ("3C") resetting context_key to SENTINEL mid-sentence, fresh new word, and forget (learn_gen).
        let mut learner = crate::learn::Learner::default();
        let today = 20_000;
        learner.teach(&format!("{NEXT_PREFIX}ㄒㄧㄤˇ"), &["ㄨㄛˇ".into()], "握", "我", today);
        learner.teach(&format!("{NEXT_PREFIX}ㄒㄧㄤˇ\u{1f}ㄏㄠˇ\u{1f}ㄉㄜ˙"), &["ㄨㄛˇ".into()], "握", "我", today);
        learner.teach(&format!("{NEXT_PREFIX}ㄏㄠˇ"), &["ㄋㄧˇ".into()], "擬", "你", today);
        for sinit in [Sinit::Off, Sinit::Lift] {
            for k in 1..=5 {
                let ln = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit, user: None };
                check(&mut cache, &seq[..k], "<s>", End::Eos, Some(&ln), true, 0, None, true, &format!("sstart-{sinit:?}-{k}"));
            }
            let ln_a = Learn { learner: &learner, before: "", after: Some("ㄉㄜ˙"), today, eps_global: 1.0, sinit, user: None };
            check(&mut cache, &seq[..3], "<s>", End::Eos, Some(&ln_a), true, 0, None, true, &format!("sstart-after1-{sinit:?}"));
            let ln_b = Learn { learner: &learner, before: "", after: Some("ㄇㄚ˙"), today, eps_global: 1.0, sinit, user: None };
            check(&mut cache, &seq[..3], "<s>", End::Eos, Some(&ln_b), true, 0, None, true, &format!("sstart-after2-{sinit:?}"));
        }

        // Mid-sentence non-Han word ("3C") resets context_key to SENTINEL even when `before` is Han.
        let non_han_seq = ["ㄨㄛˇ", "ㄙㄢ", "ㄒㄧ", "ㄋㄧˇ", "ㄏㄠˇ"];
        for k in [1, 2, 3, 4, 5] {
            if k == 2 {
                continue;
            }
            let ln = Learn { learner: &learner, before: "好", after: None, today, eps_global: 1.0, sinit: Sinit::Lift, user: None };
            check(&mut cache, &non_han_seq[..k], "好", End::Eos, Some(&ln), true, 0, None, false, &format!("non-han-{k}"));
        }

        // Fresh non-lexicon new word + forget invalidating via learn_gen; columns holding a fresh word must stay cached.
        learner.learn_new(&["ㄋㄧˇ".into(), "ㄇㄚ˙".into()], "你嗎", today);
        let nw_seq = ["ㄨㄛˇ", "ㄋㄧˇ", "ㄇㄚ˙", "ㄏㄠˇ"];
        for k in 1..=nw_seq.len() {
            let ln = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit: Sinit::Off, user: None };
            check(&mut cache, &nw_seq[..k], "<s>", End::Eos, Some(&ln), true, 0, None, false, &format!("newword-{k}"));
        }
        assert_eq!(cache.cols.len(), nw_seq.len(), "ZhuyinDecodeCache must keep caching columns that contain fresh new words");
        learner.forget(&["ㄋㄧˇ".into(), "ㄇㄚ˙".into()], "你嗎");
        let ln_after_forget = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit: Sinit::Off, user: None };
        check(&mut cache, &nw_seq, "<s>", End::Eos, Some(&ln_after_forget), true, 0, None, false, "after-forget");

        // 3. RecurGrams with same len() but bumped recur_gen, plus demote & fuzzy toggles.
        let r1 = RecurGrams::from_text("我想");
        let r2 = RecurGrams::from_text("你好");
        assert_eq!(r1.len(), r2.len());
        check(&mut cache, &seq[..4], "<s>", End::Eos, None, true, 0, Some((&r1, 1)), true, "recur-1");
        check(&mut cache, &seq[..4], "<s>", End::Eos, None, true, 0, Some((&r2, 2)), true, "recur-2");
        check(&mut cache, &seq[..4], "<s>", End::Eos, None, false, 0, Some((&r2, 2)), true, "demote-off");
        check(&mut cache, &seq[..4], "<s>", End::Eos, None, true, 1, Some((&r2, 2)), true, "fuzzy-1");
    }

    /// What a decode kept is not used for other words of the user, or another score of theirs: a word added, taken away, put out of use.
    #[test]
    fn zhuyin_decode_cache_matches_uncached_as_the_words_of_the_user_change() {
        use crate::user_words::{UserWords, HEADER, SCORE};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄋㄧˇ 你 -4.0\nㄏㄠˇ 好 -4.0\nㄇㄚ˙ 嗎 -1.0\nㄋㄧˇ-ㄏㄠˇ 你好 -3.0\n").unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap();
        let learner = crate::learn::Learner::default();
        let syls: Vec<String> = ["ㄋㄧˇ", "ㄏㄠˇ", "ㄇㄚ˙", "ㄋㄧˇ", "ㄏㄠˇ"].map(String::from).to_vec();
        let list = |lines: &str| UserWords::parse(format!("{HEADER}\n{lines}").as_bytes()).ok().unwrap();
        let (one, two) = (list("ㄋㄧˇ ㄏㄠˇ\t妳好\n"), list("ㄋㄧˇ ㄏㄠˇ\t妳好\nㄋㄧˇ ㄏㄠˇ\t妮好\n"));
        let mut cache = ZhuyinDecodeCache::default();
        let mut shown = Vec::new();
        for (words, score) in [(None, 0.0), (Some(&one), SCORE), (Some(&two), SCORE), (Some(&one), SCORE), (Some(&one), -20.0), (None, 0.0)] {
            let learn = Learn { learner: &learner, before: "", after: None, today: 0, eps_global: 0.0, sinit: Sinit::Off, user: words.map(|words| User { words, score }) };
            for n in [4, 5] {
                let cached = decode_segment_fuzzy_cached(
                    &capped, &syls[..n], &lm, 0.5, "<s>", End::Eos, 12, Some(&learn), true, 0, crate::fuzzy::DELTA_SOUND, None, 0, None, None, &mut cache,
                )
                .unwrap();
                let fresh = decode_segment_fuzzy(&capped, &syls[..n], &lm, 0.5, "<s>", End::Eos, 12, Some(&learn), true, 0, crate::fuzzy::DELTA_SOUND, None, None, None).unwrap();
                assert!(cached == fresh, "{n} syllables");
                if n == 5 {
                    shown.push(cached[0].1[0].0.to_string());
                }
            }
        }
        assert_eq!(shown, ["你好", "妳好", "妮好", "妳好", "你好", "你好"], "premise: they change what is shown");
    }

    #[test]
    fn what_was_learned_elsewhere_gives_way_to_a_pick_here() {
        use crate::user_words::{User, UserWords, HEADER, SCORE};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄩㄝˋ-ㄒㄧㄣ 月薪 -5.0\nㄩㄝ-ㄒㄧㄣˋ 約信 -5.0\nㄩㄝ-ㄓㄨㄥ 約中 -5.0\nㄅㄨˋ-ㄩㄝˋ-ㄒㄧㄣ 不閱心 -5.0\n").unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap();
        let words = UserWords::parse(format!("{HEADER}\nㄩㄝˋ ㄒㄧㄣ\t閱心\nㄩㄝˊ ㄒㄧㄣ\t玥心\nㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ\t閱心中\n").as_bytes()).ok().unwrap();
        let syls = |r: &str| r.split(' ').map(String::from).collect::<Vec<_>>();
        let own = ("ㄩㄝˋ ㄒㄧㄣ", "閱心");
        let (own2, low, pact) = (("ㄩㄝˊ ㄒㄧㄣ", "玥心"), ("ㄩㄝˋ ㄒㄧㄣ", "月薪"), ("ㄩㄝ ㄒㄧㄣˋ", "約信"));
        for (picked, asked, yes) in [
            (Some(pact), own, true),
            (Some(own), pact, true),
            (Some(own), own2, true),
            (Some(own2), own, true),
            (Some(own2), low, true),
            // Neither is the user's, though the user has a word with the reading of the one that was picked, or of the other.
            (Some(low), pact, false),
            (Some(pact), low, false),
            // Another sound, a word that is gone, and nothing.
            (Some(("ㄩㄝ ㄓㄨㄥ", "約中")), own, false),
            (Some(("ㄩㄝˋ ㄒㄧㄣ ㄓㄨㄥ", "閱心中")), own, false),
            (Some(("ㄩㄝ ㄒㄧㄣˋ", "約心")), own, false),
            (Some(("ㄩㄝˊ ㄒㄧㄣ", "越心")), pact, false),
            (None, own, false),
            // Completions, with a character before the word.
            (Some(("ㄊㄚ ㄩㄝ ㄒㄧㄣˋ", "他約信")), ("ㄊㄚ ㄩㄝˋ ㄒㄧㄣ", "他閱心"), true),
            (Some(("ㄊㄚ ㄩㄝˋ ㄒㄧㄣ", "他閱心")), ("ㄊㄚ ㄩㄝ ㄒㄧㄣˋ", "他約信"), true),
            (Some(("ㄊㄚ ㄩㄝˊ ㄒㄧㄣ", "他玥心")), ("ㄊㄚ ㄩㄝˋ ㄒㄧㄣ", "他閱心"), true),
            (Some(("ㄊㄚ ㄩㄝˋ ㄒㄧㄣ", "他月薪")), ("ㄊㄚ ㄩㄝ ㄒㄧㄣˋ", "他約信"), false),
            // What is in the lexicon as it is does not concern the word it ends in.
            (Some(("ㄅㄨˋ ㄩㄝ ㄒㄧㄣˋ", "不約信")), ("ㄅㄨˋ ㄩㄝˋ ㄒㄧㄣ", "不閱心"), false),
            (Some(("ㄅㄨˋ ㄩㄝˊ ㄒㄧㄣ", "不玥心")), ("ㄅㄨˋ ㄩㄝˋ ㄒㄧㄣ", "不閱心"), true),
            // Other characters in front, and in no list: nothing that can come up here.
            (Some(("ㄊㄚ ㄩㄝ ㄒㄧㄣˋ", "她約信")), ("ㄊㄚ ㄩㄝˋ ㄒㄧㄣ", "他閱心"), false),
        ] {
            for (context, day, counts) in [("你們", 0, true), ("我們", 0, false), ("你們", 15, false)] {
                let mut learner = crate::learn::Learner::default();
                if let Some((r, w)) = picked {
                    learner.teach(context, &syls(r), w, "", 0);
                }
                let user = Some(Toneless { user: User { words: &words, score: SCORE }, learner: &learner, today: day });
                let ask = |user, lv| capped.gives_way(user, lv, "你們", &syls(asked.0), asked.1, false);
                assert_eq!(ask(user, Level::LastChar), yes && counts, "{} for {:?} after {context}, day {day}", asked.1, picked.map(|x| x.1));
                assert!(!ask(user, Level::Exact) && !ask(user, Level::Global) && !ask(None, Level::LastChar), "{}", asked.1);
            }
        }
    }

    /// The same without tones. What was decoded with a word of the user is kept as well, or every key after one would cost a whole decode.
    #[test]
    fn toneless_decode_cache_matches_uncached_as_the_words_of_the_user_change() {
        use crate::user_words::{UserWords, HEADER, SCORE};
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄋㄧˇ 你 -4.0\nㄏㄠˇ 好 -4.0\nㄇㄚ˙ 嗎 -1.0\nㄋㄧˇ-ㄏㄠˇ 你好 -3.0\n").unwrap());
        let capped = CappedLexicon::new(lex, "", &lm, None).unwrap();
        let learner = crate::learn::Learner::default();
        let segs = crate::flypy::segment("nihkmanihk");
        let list = |lines: &str| UserWords::parse(format!("{HEADER}\n{lines}").as_bytes()).ok().unwrap();
        let (one, two) = (list("ㄋㄧˇ ㄏㄠˇ\t妳好\n"), list("ㄋㄧˇ ㄏㄠˇ\t妳好\nㄋㄧˊ ㄏㄠˇ\t妮好\n"));
        let mut cache = TonelessDecodeCache::default();
        let mut shown = Vec::new();
        for (words, score) in [(None, 0.0), (Some(&one), SCORE), (Some(&two), SCORE), (Some(&one), SCORE), (Some(&one), -20.0), (None, 0.0)] {
            let learn = Learn { learner: &learner, before: "", after: None, today: 0, eps_global: 0.0, sinit: Sinit::Off, user: words.map(|words| User { words, score }) };
            for n in [4, 5] {
                let cached = decode_segment_toneless_cached(
                    &capped, &segs[..n], &lm, 0.5, "<s>", End::Eos, 12, Some(&learn), true, 0, crate::fuzzy::DELTA_SOUND, None, 0, 0, false, None, &mut cache,
                )
                .unwrap();
                assert_eq!(cache.cols.len(), n);
                let fresh = decode_segment_toneless(&capped, &segs[..n], &lm, 0.5, "<s>", End::Eos, 12, Some(&learn), true, 0, crate::fuzzy::DELTA_SOUND, None, false, None).unwrap();
                assert!(cached == fresh, "{n} syllables");
                if n == 5 {
                    shown.push(cached[0].1[0].0 .0.to_string());
                }
            }
        }
        assert_eq!(shown, ["你好", "妳好", "妮好", "妳好", "你好", "你好"], "premise: they change what is shown");
    }

    #[test]
    fn toneless_decode_cache_matches_uncached_across_incremental_learn_and_nopath() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(
            Lexicon::parse(concat!(
                "ㄋㄧˇ 你 -1.0\n",
                "ㄋㄧˇ 擬 -3.0\n",
                "ㄏㄠˇ 好 -1.1\n",
                "ㄏㄠˋ 號 -2.5\n",
                "ㄋㄧˇ-ㄏㄠˇ 你好 -1.2\n",
                "ㄨㄛˇ 我 -1.0\n",
                "ㄒㄧㄤˇ 想 -1.3\n",
                "ㄨㄛˇ-ㄒㄧㄤˇ 我想 -1.4\n",
                "ㄇㄚ˙ 嗎 -1.5\n",
                "ㄗㄨㄥ 宗 -1.8\n",
                "ㄓㄨㄥ 中 -1.2\n",
            ))
            .unwrap(),
        );
        let dem = Demote::parse("ㄋㄧˇ\t你\t0.6\ttest\ttest\n").unwrap();
        let capped = CappedLexicon::new(Arc::clone(&lex), "", &lm, Some(&dem)).unwrap();
        let mut cache = TonelessDecodeCache::default();

        let check = |cache: &mut TonelessDecodeCache,
                     segs: &[crate::flypy::FlySeg],
                     start: &str,
                     end: End<'_>,
                     learn: Option<&Learn<'_>>,
                     demote: bool,
                     fuzzy: u32,
                     recur: Option<(&RecurGrams, u64)>,
                     colloq: bool,
                     label: &str| {
            let rec_ref = recur.map(|(r, _)| r);
            let rec_gen = recur.map_or(0, |(_, g)| g);
            let uncached = decode_segment_toneless(
                &capped, segs, &lm, 0.5, start, end, 12, learn, demote, fuzzy, crate::fuzzy::DELTA_SOUND, rec_ref, colloq, None,
            );
            let cached = decode_segment_toneless_cached(
                &capped, segs, &lm, 0.5, start, end, 12, learn, demote, fuzzy, crate::fuzzy::DELTA_SOUND, rec_ref, rec_gen, 1, colloq, None, cache,
            );
            match (uncached, cached) {
                (Ok(a), Ok(b)) => assert_toneless_bits_eq(&a, &b, label),
                (Err(ea), Err(eb)) => assert_eq!(ea, eb, "{label}: error mismatch"),
                (a, b) => panic!("{label}: ok/err mismatch ({:?} vs {:?})", a.is_ok(), b.is_ok()),
            }
        };

        // 1. Incremental typing + repeated same-length refresh (odd trailing key) + backspace.
        let segs = crate::flypy::segment("nihkwoxdma"); // ni hk wo xd ma -> ㄋㄧ ㄏㄠ ㄨㄛ ㄒㄧㄤ ㄇㄚ
        assert_eq!(segs.len(), 5);
        for k in 1..=segs.len() {
            check(&mut cache, &segs[..k], "<s>", End::Eos, None, true, 0, None, false, &format!("flypy-inc-{k}"));
            // Odd trailing key repeats the exact same `segs[..k]` (reuse_k == k fast path).
            check(&mut cache, &segs[..k], "<s>", End::Eos, None, true, 0, None, false, &format!("flypy-odd-{k}"));
        }
        check(&mut cache, &segs[..3], "<s>", End::Eos, None, true, 0, None, false, "flypy-bs-3");

        // 2. NoPath on trailing unmapped segment followed by prefix fallback (`n - 1` cache hit).
        let with_nopath = crate::flypy::segment("nihkdi"); // di -> ㄉㄧ (not in tiny lex -> NoPath)
        check(&mut cache, &with_nopath, "<s>", End::Eos, None, true, 0, None, false, "flypy-nopath");
        check(&mut cache, &with_nopath[..2], "<s>", End::Eos, None, true, 0, None, false, "flypy-nopath-fallback");

        // 3. Learning: sentence-start coarse/mid/fine lookahead, Sinit::Off vs Lift, after change, fresh new word, forget.
        let mut learner = crate::learn::Learner::default();
        let today = 20_000;
        learner.teach(&format!("{NEXT_PREFIX}ㄏㄠˇ"), &["ㄋㄧˇ".into()], "擬", "你", today);
        learner.teach(&format!("{NEXT_PREFIX}ㄏㄠˇ\u{1f}ㄨㄛˇ\u{1f}ㄒㄧㄤˇ"), &["ㄋㄧˇ".into()], "擬", "你", today);
        for sinit in [Sinit::Off, Sinit::Lift] {
            for k in 1..=segs.len() {
                let ln = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit, user: None };
                check(&mut cache, &segs[..k], "<s>", End::Eos, Some(&ln), true, 0, None, false, &format!("flypy-sstart-{sinit:?}-{k}"));
            }
            let ln_a = Learn { learner: &learner, before: "", after: Some("ㄨㄛˇ"), today, eps_global: 1.0, sinit, user: None };
            check(&mut cache, &segs[..2], "<s>", End::Eos, Some(&ln_a), true, 0, None, false, &format!("flypy-after1-{sinit:?}"));
            let ln_b = Learn { learner: &learner, before: "", after: Some("ㄇㄚ˙"), today, eps_global: 1.0, sinit, user: None };
            check(&mut cache, &segs[..2], "<s>", End::Eos, Some(&ln_b), true, 0, None, false, &format!("flypy-after2-{sinit:?}"));
        }

        learner.learn_new(&["ㄋㄧˇ".into(), "ㄏㄠˋ".into()], "你號", today);
        let ln_nw = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit: Sinit::Off, user: None };
        check(&mut cache, &segs[..4], "<s>", End::Eos, Some(&ln_nw), true, 0, None, false, "flypy-newword");
        learner.forget(&["ㄋㄧˇ".into(), "ㄏㄠˋ".into()], "你號");
        let ln_fg = Learn { learner: &learner, before: "", after: None, today, eps_global: 1.0, sinit: Sinit::Off, user: None };
        check(&mut cache, &segs[..4], "<s>", End::Eos, Some(&ln_fg), true, 0, None, false, "flypy-after-forget");

        // 4. Fuzzy sound, colloq, demote, RecurGrams with bumped recur_gen.
        let vs_segs = crate::flypy::segment("nihkvs"); // vs -> ㄓㄨㄥ (fuzzy bit 1 rescues ㄗㄨㄥ 宗)
        let r1 = RecurGrams::from_text("你好");
        let r2 = RecurGrams::from_text("我想");
        check(&mut cache, &vs_segs, "<s>", End::Eos, None, true, 0, Some((&r1, 1)), false, "flypy-fuzzy0");
        check(&mut cache, &vs_segs, "<s>", End::Eos, None, true, 1, Some((&r1, 1)), false, "flypy-fuzzy1");
        check(&mut cache, &vs_segs, "<s>", End::Eos, None, true, 1, Some((&r2, 2)), true, "flypy-colloq-recur2");
        check(&mut cache, &vs_segs, "<s>", End::Eos, None, false, 1, Some((&r2, 2)), true, "flypy-demote-off");

        // 5. Repeated `NoPath` growth on unmapped syllables must return `NoPath` cleanly without slice panics.
        let tiny_lex = Arc::new(Lexicon::parse("ㄚ 啊 -1.0\n").unwrap());
        let tiny_capped = CappedLexicon::new(tiny_lex, "", &lm, None).unwrap();
        let mut zcache = ZhuyinDecodeCache::default();
        assert_eq!(
            decode_segment_fuzzy_cached(&tiny_capped, &["ㄋㄧˇ".into()], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, None, None, &mut zcache).unwrap_err(),
            Error::NoPath { len: 1 }
        );
        assert_eq!(
            decode_segment_fuzzy_cached(&tiny_capped, &["ㄋㄧˇ".into(), "ㄏㄠˇ".into()], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, None, None, &mut zcache).unwrap_err(),
            Error::NoPath { len: 2 }
        );
        let mut tcache = TonelessDecodeCache::default();
        assert_eq!(
            decode_segment_toneless_cached(&tiny_capped, &segs[..1], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, 1, false, None, &mut tcache).unwrap_err(),
            Error::NoPath { len: 1 }
        );
        assert_eq!(
            decode_segment_toneless_cached(&tiny_capped, &segs[..2], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, 1, false, None, &mut tcache).unwrap_err(),
            Error::NoPath { len: 2 }
        );

        // 6. Exact-score tie order preservation with beam = 1:
        // Items arrive in raw-score order: 乙(-1.0 - 3.5 = -4.5), 甲(-2.0 - 3.5 = -5.5), 丙(-4.0), 甲(-4.0).
        // Because 甲's merge key was seen before 丙, updating 甲 in place to -4.0 must beat 丙 in stable sort.
        let tie_lex = Arc::new(
            Lexicon::parse(concat!(
                "ㄋㄧ 乙 -1.0\n",
                "ㄋㄧ 甲 -2.0\n",
                "ㄋㄧˊ 丙 -4.0\n",
                "ㄋㄧˇ 甲 -4.0\n",
            ))
            .unwrap(),
        );
        let tie_dem = Demote::parse("ㄋㄧ\t乙\t3.5\ttest\ttest\nㄋㄧ\t甲\t3.5\ttest\ttest\n").unwrap();
        let tie_capped = CappedLexicon::new(tie_lex, "", &lm, Some(&tie_dem)).unwrap();
        let ni = crate::flypy::segment("ni");
        let tie_uncached = decode_segment_toneless(&tie_capped, &ni, &lm, 0.0, "<s>", End::Eos, 1, None, true, 0, crate::fuzzy::DELTA_SOUND, None, false, None).unwrap();
        assert_eq!(tie_uncached[0].1[0].0 .0, "甲", "first-seen tie order must keep 甲 ahead of 丙");
        let mut tie_cache = TonelessDecodeCache::default();
        let tie_cached = decode_segment_toneless_cached(&tie_capped, &ni, &lm, 0.0, "<s>", End::Eos, 1, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, 1, false, None, &mut tie_cache).unwrap();
        assert_toneless_bits_eq(&tie_uncached, &tie_cached, "flypy-beam1-tie-order");

        // 7. Mixed edges bypass the cache without polluting cached plain prefix columns.
        let mixed_r = vec!["ㄋㄧˇ".to_string(), "ㄏㄠˇ".to_string()];
        let mixed_edges = [(2usize, "你號", mixed_r.as_slice())];
        let mixed_uncached = decode_segment_toneless(
            &capped, &segs[..2], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, false, Some((&mixed_edges, MIXED_BONUS)),
        )
        .unwrap();
        let mixed_cached = decode_segment_toneless_cached(
            &capped, &segs[..2], &lm, 0.5, "<s>", End::Eos, 12, None, true, 0, crate::fuzzy::DELTA_SOUND, None, 0, 1, false, Some((&mixed_edges, MIXED_BONUS)), &mut cache,
        )
        .unwrap();
        assert_toneless_bits_eq(&mixed_uncached, &mixed_cached, "flypy-mixed-bypass");
        assert!((mixed_cached[0].1[0].0).6);
        check(&mut cache, &segs[..3], "<s>", End::Eos, None, true, 0, None, false, "flypy-after-mixed-bypass");
    }

    #[test]
    fn flypy_lm_decode_reads_colloquial_word_length_when_colloq_is_on() {
        // The general lexicon only has one-syllable words; the colloquial table has the two-syllable `你好`.
        let lex = Arc::new(
            crate::Lexicon::parse_layers(
                "ㄋㄧˇ 你 -1.0\n",
                &[("ㄋㄧˇ-ㄏㄠ˙\t你好\t-1.5\tcolloq\n", crate::OverlayLayer::Extra)],
                None,
            )
            .unwrap(),
        );
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex, "", "", &lm, None).unwrap();
        let segs = crate::flypy::segment("nihk");
        let run = |colloq: bool| {
            decode_segment_toneless(
                &capped,
                &segs,
                &lm,
                lm.scoring(Profile::Chat),
                "<s>",
                End::Eos,
                crate::BEAM_S1,
                None,
                false,
                0,
                crate::fuzzy::DELTA_SOUND,
                None,
                colloq,
                None,
            )
        };
        let on = run(true).unwrap();
        assert_eq!(on[0].1.len(), 1);
        assert_eq!((on[0].1[0].0).0, "你好");
        assert!(run(false).is_err(), "colloq off: `hk` has no general-lexicon reading");
    }

    #[test]
    fn flypy_candidate_window_spans_colloquial_word_length_when_colloq_is_on() {
        // A five-syllable colloquial word, longer than `NEWWORD_MAX` and than anything in the general lexicon.
        let lex = Arc::new(
            crate::Lexicon::parse_layers(
                "ㄋㄧˇ 你 -1.0\n",
                &[("ㄋㄧˇ-ㄋㄧˇ-ㄋㄧˇ-ㄋㄧˇ-ㄋㄧˇ\t你你你你你\t-1.5\tcolloq\n", crate::OverlayLayer::Extra)],
                None,
            )
            .unwrap(),
        );
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex, "", "", &lm, None).unwrap();
        let ms = crate::flypy::ShuangpinScheme::builtin_microsoft();
        let fkb = crate::flypy::FirstKeyBodies::build(&capped.base.toneless(), &ms);
        let segs = crate::flypy::segment_with(&ms, &"ni".repeat(5));
        let cands = |colloq: bool| {
            capped.toneless_candidates(&segs, None, &fkb, &lm, Profile::Chat, "", None, false, 0, crate::fuzzy::DELTA_SOUND, colloq, &[], None)
        };
        assert!(cands(true).iter().any(|c| c.word == "你你你你你" && c.span_len == 5));
        assert!(!cands(false).iter().any(|c| c.span_len == 5));
    }

    #[test]
    fn flypy_completions_finds_trailing_match_beyond_256_prefixes() {
        let ms = crate::flypy::ShuangpinScheme::builtin_microsoft();
        let mut lines = String::new();
        for mask in 0u16..512 {
            let mut syls = Vec::with_capacity(11);
            for bit in 0..9 {
                syls.push(if (mask >> (8 - bit)) & 1 == 0 { "ㄌㄨㄢ" } else { "ㄌㄩㄢ" });
            }
            if mask < 256 {
                syls.push("ㄋㄧˇ");
                lines.push_str(&format!("{} {} -2.0\n", syls.join("-"), "甲".repeat(10)));
                syls.push("ㄚ");
                lines.push_str(&format!("{} {} -2.5\n", syls.join("-"), "乙".repeat(11)));
            } else if mask == 256 {
                syls.push("ㄏㄠˇ");
                lines.push_str(&format!("{} {} -1.0\n", syls.join("-"), "標".repeat(10)));
                syls.push("ㄚ");
                lines.push_str(&format!("{} {} -1.5\n", syls.join("-"), "長".repeat(11)));
            }
        }
        let lex = Arc::new(crate::Lexicon::parse(&lines).unwrap());
        let lm = Lm::parse(&tiny()).unwrap();
        let capped = CappedLexicon::with_packs(lex, "", "", &lm, None).unwrap();
        let fkb = crate::flypy::FirstKeyBodies::build(&capped.base.toneless(), &ms);
        let segs = crate::flypy::segment_with(&ms, &"lr".repeat(9));
        let prefix_reading: Vec<String> = std::iter::once("ㄌㄩㄢ".to_string())
            .chain(std::iter::repeat_n("ㄌㄨㄢ".to_string(), 8))
            .collect();
        let decoded = [crate::flypy::FlypyDecodedSlice {
            word: "前九字詞語前九字詞",
            span_len: 9,
            reading: &prefix_reading,
            lp: -1.0,
            delta: 0.0,
        }];
        let comps = capped.flypy_completions(
            &segs,
            Some('h'),
            &fkb,
            &decoded,
            &lm,
            Profile::Chat,
            "",
            None,
            false,
            false,
            &[],
            None,
            true,
        );
        let found_words: Vec<(&str, bool)> = comps.iter().map(|c| (c.word.as_str(), c.exact_trailing)).collect();
        assert!(
            comps.iter().any(|c| c.word == "標".repeat(10) && c.exact_trailing),
            "257th prefix trailing exact completion must be found: {found_words:?}"
        );
        assert!(
            comps.iter().any(|c| c.word == "長".repeat(11) && !c.exact_trailing),
            "257th prefix trailing long-prefix completion must be found: {found_words:?}"
        );
    }

    /// A `refill` row (docs/spec/lexicon-and-packs.md §1.4) does not make its word an overlay word, on the text path (`CappedCore::build`)
    /// and on the streamed path (`feed_line` → `with_word_masks`) alike; the same row under any other tag does.
    #[test]
    fn refill_rows_do_not_make_overlay_words() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄊㄞˊ-ㄅㄟˇ 台北 -2.0\nㄊㄞˊ 台 -3.0\nㄅㄟˇ 北 -3.0\n").unwrap());
        let colloq: HashSet<&str> = HashSet::new();
        let none = CappedCore::build(&lex, "", "", &lm, None, None);
        for (tag, capped) in [(REFILL_TAG, false), (REFILL_PRED_TAG, false), ("manual", true)] {
            let row = format!("ㄅㄛˋ\t北\t-6.8\t{tag}");
            let text = CappedCore::build(&lex, &format!("{row}\n"), "", &lm, None, None);
            let mut cap = CapMask::new(&lex);
            cap.feed_line(&lex, &colloq, &row, false);
            let streamed = CappedCore::with_word_masks(&lex, &cap, &lm, None);
            assert_eq!(text.cap_bits_sha256(), streamed.cap_bits_sha256(), "{tag}");
            assert_eq!(text.cap_bits_sha256() != none.cap_bits_sha256(), capped, "{tag}");
        }
        // A refill row never clears the bit another source's row of the word sets, whichever comes first, on both paths.
        let manual_only = CappedCore::build(&lex, "ㄅㄟˇ\t北\t-3.0\tmanual\n", "", &lm, None, None).cap_bits_sha256();
        for tag in ["manual", "wikt", "zhwiki", "names", "slang"] {
            let other = format!("ㄅㄟˇ\t北\t-3.0\t{tag}");
            let refill = format!("ㄅㄛˋ\t北\t-6.8\t{REFILL_TAG}");
            for rows in [[other.as_str(), refill.as_str()], [refill.as_str(), other.as_str()]] {
                let text = CappedCore::build(&lex, &format!("{}\n{}\n", rows[0], rows[1]), "", &lm, None, None);
                let mut cap = CapMask::new(&lex);
                rows.iter().for_each(|r| cap.feed_line(&lex, &colloq, r, tag == "names"));
                let streamed = CappedCore::with_word_masks(&lex, &cap, &lm, None);
                assert_eq!(text.cap_bits_sha256(), manual_only, "{tag} {rows:?}");
                assert_eq!(streamed.cap_bits_sha256(), manual_only, "{tag} {rows:?}");
            }
        }
    }

    /// The readings the zhuyin prediction list leaves out (`PredExcl`, docs/spec/prediction.md §2.6) come out the same on the text path
    /// (`CappedCore::build`), the streamed path (`feed_line` → `with_word_masks`) and the mapped path (`feed_curated_line_view` →
    /// `set_curated`): only `REFILL_TAG` rows, keyed by word and the lexicon's reading index, out of `cap_bits_sha256`.
    #[test]
    fn pred_excl_is_the_same_on_every_load_path() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Lexicon::parse("ㄅㄟˇ 北 -3.0\nㄅㄛˋ 北 -6.8\nㄅㄛˋ 播 -4.0\nㄉㄚˋ 大 -3.0\nㄉㄞˋ 大 -3.5\nㄊㄞˊ 台 -3.0\n").unwrap();
        let rows = ["ㄅㄛˋ\t北\t-6.8\trefill", "ㄉㄞˋ\t大\t-3.5\trefill-pred", "ㄊㄞˊ\t台\t-3.0\tmanual", "ㄇㄚ\t北\t-6.8\trefill"];
        let text = CappedCore::build(&lex, &(rows.join("\n") + "\n"), "", &lm, None, None);
        let lv = lex.startup_view();
        let want = PredExcl::new(vec![(lv.find_wix("北").unwrap(), lv.find(&[lex.syl_id("ㄅㄛˋ").unwrap()]).unwrap() as u32)]);
        assert_eq!(*text.pred_excl, want, "one pair: the refill-pred row and the row naming no entry (ㄇㄚ) add none");
        assert_eq!(want.len(), 1);
        let colloq: HashSet<&str> = HashSet::new();
        let mut cap = CapMask::new(&lex);
        rows.iter().for_each(|r| cap.feed_line(&lex, &colloq, r, false));
        assert_eq!(*CappedCore::with_word_masks(&lex, &cap, &lm, None).pred_excl, want);
        let mut mapped = CapMask::new(&lex);
        let mut none = None;
        rows.iter().for_each(|r| mapped.feed_curated_line_view(&lv, &mut none, r, false));
        let mut core = CappedCore::with_word_masks(&lex, &CapMask::new(&lex), &lm, None);
        assert_eq!(*core.pred_excl, PredExcl::default());
        let sha = core.cap_bits_sha256();
        core.set_curated(&mapped);
        assert_eq!(*core.pred_excl, want);
        assert_eq!(core.cap_bits_sha256(), sha, "the exclusions are no capping bits");
        let w = lv.find_wix("北").unwrap();
        assert!(want.has_word(w) && !want.contains(w, lv.find(&[lex.syl_id("ㄅㄟˇ").unwrap()]).unwrap() as u32));
        assert!(!want.has_word(lv.find_wix("播").unwrap()) && !want.has_word(u32::MAX));
    }

    #[test]
    fn curated_bits_do_not_change_cap_bits_sha256() {
        let lm = Lm::parse(&tiny()).unwrap();
        let lex = Arc::new(Lexicon::parse("ㄊㄞˊ-ㄅㄟˇ 台北 -2.0\nㄊㄞˊ 台 -3.0\nㄅㄟˇ 北 -3.0\n").unwrap());
        let overlay = "ㄊㄞˊ-ㄅㄟˇ\t台北\t-2.5\tslang\n";
        let colloq: HashSet<&str> = HashSet::new();
        let mut cap = CapMask::new(&lex);
        cap.feed_line(&lex, &colloq, "ㄊㄞˊ-ㄅㄟˇ\t台北\t-2.5\tslang", false);
        let without = CappedCore::build(&lex, overlay, "", &lm, None, None);
        let with_curated = CappedCore::build_with_curated(&lex, overlay, "", &lm, None, None, Some(&cap));
        let via_masks = CappedCore::with_word_masks(&lex, &cap, &lm, None);
        assert_eq!(without.cap_bits_sha256(), with_curated.cap_bits_sha256());
        assert_eq!(without.cap_bits_sha256(), via_masks.cap_bits_sha256());
        without.same_as(&with_curated).unwrap();
        without.same_as(&via_masks).unwrap();
        // Empty curated_bits on CappedLexicon::new / with_packs_ceil(..., None) is safe and returns false.
        let plain = CappedLexicon::new(lex.clone(), overlay, &lm, None).unwrap();
        assert!(!plain.is_curated("台北"));
        let with_cur = CappedLexicon::with_packs_ceil_curated(lex, overlay, "", &lm, None, None, Some(&cap)).unwrap();
        assert!(with_cur.is_curated("台北"));
    }

    #[test]
    fn startup_view_unigram_back_both_bit_exact() {
        // Synthetic check with non-power-of-2 chat beta (0.65) and formal beta (0.75) on values where
        // `(beta * np1) / total` differs by 1 ULP from `beta * (np1 / total)` (e.g. np1 = 19, 23).
        let raw = tiny();
        let mut lm = Lm::parse(&raw).unwrap();
        let v = lm.v;
        let mut kn_bytes = vec![0u8; KN_N + 4 * v];
        kn_bytes[..8].copy_from_slice(b"SJKN0002");
        kn_bytes[8..12].copy_from_slice(&(v as u32).to_le_bytes());
        kn_bytes[12..44].copy_from_slice(&crate::eval::sha256(&raw));
        kn_bytes[44..48].copy_from_slice(&1u32.to_le_bytes());
        kn_bytes[48..56].copy_from_slice(&0.65f64.to_le_bytes());
        let mut n_vals = vec![0u32; v];
        let mut total = 0u64;
        for (i, slot) in n_vals.iter_mut().enumerate().skip(2) {
            let n = if i == 2 { 18 } else if i == 3 { 22 } else { (i as u32) * 7 + 5 };
            *slot = n;
            total += n as u64 + 1;
            kn_bytes[KN_N + 4 * i..KN_N + 4 * i + 4].copy_from_slice(&n.to_le_bytes());
        }
        // Bump total slightly inside legal range? total must equal sum of unique class reps <= sum(N');
        // keep exact sum, and add an extra synthetic check directly on shipped kn.sjkn below.
        kn_bytes[56..64].copy_from_slice(&total.to_le_bytes());
        lm.add_kn(&kn_bytes).unwrap();
        let sv = lm.startup_view();
        for lp in [-1.25f64, -3.5, -6.75] {
            for id in 0..v as u32 {
                assert_eq!(
                    sv.unigram_back_both(Some(id), lp).map(f64::to_bits),
                    lm.unigram_back_both(Some(id), lp).map(f64::to_bits),
                    "1-ULP mismatch for id={id} lp={lp}"
                );
            }
            assert_eq!(
                sv.unigram_back_both(None, lp).map(f64::to_bits),
                lm.unigram_back_both(None, lp).map(f64::to_bits),
            );
        }

        // Also check across the full shipped model + kn.sjkn when present.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let shipped = root.join("data/lm/bigram.sjlm");
        if shipped.is_file() {
            let lm = Lm::load_for_profile(&shipped, Profile::Chat).unwrap();
            let sv = lm.startup_view();
            for id in (2..lm.v as u32).step_by(17) {
                let got = sv.unigram_back_both(Some(id), -3.25).map(f64::to_bits);
                let want = lm.unigram_back_both(Some(id), -3.25).map(f64::to_bits);
                assert_eq!(got, want, "shipped kn.sjkn 1-ULP mismatch at id={id}");
            }
        }
    }

    /// Dense `SJLM0002` v2.0 builder matching `tools/build_lm.py::pack_v2` bit-for-bit.
    pub(crate) fn lm_v2_bytes_full(
        words: &[&str],
        uni: &[u64],
        n: u64,
        eos_total: u64,
        d: f64,
        ctxs: &[(u32, u64, &[(u32, u32)])],
    ) -> Vec<u8> {
        let v = words.len();
        assert!(v >= 2 && v <= MAX_VOCAB_V2);
        assert_eq!(uni.len(), v);
        let mut by_ctx: HashMap<u32, (u64, &[(u32, u32)])> = HashMap::new();
        for &(cid, tot, es) in ctxs {
            if !es.is_empty() {
                by_ctx.insert(cid, (tot, es));
            }
        }

        // 1. Vocab
        let mut voff: Vec<u32> = Vec::with_capacity(v + 1);
        let mut vocab_data: Vec<u8> = Vec::new();
        voff.push(0);
        for w in words {
            vocab_data.extend_from_slice(w.as_bytes());
            voff.push(vocab_data.len() as u32);
        }
        let vocab_bytes = vocab_data.len() as u32;

        // 2. Unigram
        let mut uni_low = vec![0u8; v];
        let mut uni_ov_idx: Vec<u32> = Vec::new();
        let mut uni_ov_val: Vec<u64> = Vec::new();
        for (i, &c) in uni.iter().enumerate() {
            if c >= 255 {
                uni_low[i] = 255;
                uni_ov_idx.push(i as u32);
                uni_ov_val.push(c);
            } else {
                uni_low[i] = c as u8;
            }
        }

        // 3. Dense contexts, 4-byte packed edges, high-degree backoff (deg >= 16)
        let mut ctx_off: Vec<u32> = Vec::with_capacity(v + 1);
        let mut tot_low = vec![0u8; v];
        let mut tot_ov_idx: Vec<u32> = Vec::new();
        let mut tot_ov_val: Vec<u64> = Vec::new();
        let mut edges: Vec<u32> = Vec::new();
        let mut cnt_ov_idx: Vec<u32> = Vec::new();
        let mut cnt_ov_val: Vec<u32> = Vec::new();
        let mut hi_idx: Vec<u32> = Vec::new();
        let mut hi_back: Vec<f64> = Vec::new();

        let mut c_count = 0u32;
        for vid in 0..v {
            ctx_off.push(edges.len() as u32);
            let Some(&(tot, es)) = by_ctx.get(&(vid as u32)) else {
                continue;
            };
            c_count += 1;
            if tot >= 255 {
                tot_low[vid] = 255;
                tot_ov_idx.push(vid as u32);
                tot_ov_val.push(tot);
            } else {
                tot_low[vid] = tot as u8;
            }
            let mut kept_sum = 0.0f64;
            for &(wid, cnt) in es {
                let c_low = if cnt >= 255 { 255u32 } else { cnt };
                let e_idx = edges.len() as u32;
                edges.push((wid & 0x00FF_FFFF) | (c_low << 24));
                if cnt >= 255 {
                    cnt_ov_idx.push(e_idx);
                    cnt_ov_val.push(cnt);
                }
                kept_sum += (cnt as f64) - d;
            }
            if es.len() >= HI_BACK_MIN_DEG {
                hi_idx.push(vid as u32);
                hi_back.push(1.0 - kept_sum / (tot as f64));
            }
        }
        ctx_off.push(edges.len() as u32);

        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_V2);
        out.extend_from_slice(&(v as u32).to_le_bytes());
        out.extend_from_slice(&c_count.to_le_bytes());
        out.extend_from_slice(&(edges.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // flags
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&eos_total.to_le_bytes());
        out.extend_from_slice(&d.to_le_bytes());
        out.extend_from_slice(&vocab_bytes.to_le_bytes());
        out.extend_from_slice(&(uni_ov_idx.len() as u32).to_le_bytes());
        out.extend_from_slice(&(tot_ov_idx.len() as u32).to_le_bytes());
        out.extend_from_slice(&(cnt_ov_idx.len() as u32).to_le_bytes());
        out.extend_from_slice(&(hi_idx.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 28]); // reserved
        assert_eq!(out.len(), HEADER_V2_LEN);

        voff.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        out.extend_from_slice(&vocab_data);
        out.extend_from_slice(&uni_low);
        uni_ov_idx.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        uni_ov_val.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        ctx_off.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        out.extend_from_slice(&tot_low);
        tot_ov_idx.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        tot_ov_val.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        edges.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        cnt_ov_idx.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        cnt_ov_val.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        hi_idx.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        hi_back.iter().for_each(|x| out.extend_from_slice(&x.to_bits().to_le_bytes()));
        out
    }

    pub(crate) fn lm_v2_bytes(words: &[&str], uni: &[u64], ctxs: &[(u32, u64, &[(u32, u32)])]) -> Vec<u8> {
        lm_v2_bytes_full(words, uni, 20, 4, 0.75, ctxs)
    }

    #[test]
    fn sjlm0002_synthetic_v1_v2_bit_exact_parity() {
        // Build V = 457 words (strictly ascending UTF-8, variable byte lengths) so sections are unaligned (% 4 != 0)
        // and span multiple 4 KiB BlockCache blocks (> 8 KiB) with `edges` crossing a 4096-byte boundary.
        let mut owned_words: Vec<String> = vec!["<s>".into(), "</s>".into()];
        for i in 0..450usize {
            if i % 3 == 0 {
                owned_words.push(format!("w{i:04}x"));
            } else {
                owned_words.push(format!("w{i:04}"));
            }
        }
        owned_words.extend(["a".into(), "中".into(), "中文".into(), "你".into(), "好".into()]);
        owned_words[2..].sort();
        let words: Vec<&str> = owned_words.iter().map(String::as_str).collect();
        let v = words.len();

        let mut uni = vec![0u64; v];
        for (i, u) in uni.iter_mut().enumerate().skip(2) {
            *u = match i {
                2 => 0,
                3 => 1,
                4 => 254,
                5 => 255,
                6 => 256,
                7 => 50_000,
                8 => u64::MAX,
                _ => ((i * 19) % 300) as u64,
            };
        }

        // Contexts covering deg = 0 (most words), deg = 1, deg = 2 with cnt_sum > u32::MAX,
        // deg = 15 (on-the-fly boundary), deg = 16 (hi_back boundary), deg = 300 (large degree + overflow counts).
        let e_bos: Vec<(u32, u32)> = vec![(2, 254), (3, 255), (4, 50_000)];
        let e_deg1: Vec<(u32, u32)> = vec![(1, 2)];
        let e_u32_sum: Vec<(u32, u32)> = vec![(2, 3_000_000_000), (3, 3_000_000_000)]; // sum = 6e9 > u32::MAX
        let e_deg15: Vec<(u32, u32)> = (0..15u32)
            .map(|k| (2 + k * 2, if k == 0 { 1 } else if k == 7 { 254 } else if k == 8 { 255 } else { 260 + k }))
            .collect();
        let e_deg16: Vec<(u32, u32)> = (0..16u32)
            .map(|k| (3 + k * 2, if k % 5 == 0 { 255 + k } else { 2 + k }))
            .collect();
        let e_deg300: Vec<(u32, u32)> = (0..300u32)
            .map(|k| (2 + k, if k % 17 == 0 { 1000 + k } else if k % 13 == 0 { 255 } else { (k % 253) + 1 }))
            .collect();
        let e_deg250: Vec<(u32, u32)> = (0..250u32)
            .map(|k| (10 + k, if k % 11 == 0 { 500 + k } else { (k % 250) + 1 }))
            .collect();
        let sum_u64 = |es: &[(u32, u32)]| es.iter().map(|e| e.1 as u64).sum::<u64>();
        let ctxs: Vec<(u32, u64, &[(u32, u32)])> = vec![
            (0, sum_u64(&e_bos) + 10, &e_bos),
            (2, 5, &e_deg1),
            (5, 7_000_000_000, &e_u32_sum),
            (10, sum_u64(&e_deg15) + 7, &e_deg15),
            (11, sum_u64(&e_deg16) + 9, &e_deg16),
            (12, sum_u64(&e_deg300) + 100, &e_deg300),
            (13, sum_u64(&e_deg250) + 50, &e_deg250),
            ((v - 2) as u32, 10, &e_deg1), // "你" has context; "中文" (v - 3) has deg = 0
        ];

        // Build V1 with matching N = 1_000_000, eos_total = 42, D = 0.75.
        let mut v1_bytes = b"SJLM0001".to_vec();
        v1_bytes.extend((v as u32).to_le_bytes());
        v1_bytes.extend(1_000_000u64.to_le_bytes());
        v1_bytes.extend(42u64.to_le_bytes());
        v1_bytes.extend(0.75f64.to_le_bytes());
        for w in &words {
            v1_bytes.extend((w.len() as u16).to_le_bytes());
            v1_bytes.extend(w.as_bytes());
        }
        uni.iter().for_each(|u| v1_bytes.extend(u.to_le_bytes()));
        v1_bytes.extend((ctxs.len() as u32).to_le_bytes());
        ctxs.iter().for_each(|c| v1_bytes.extend(c.0.to_le_bytes()));
        ctxs.iter().for_each(|c| v1_bytes.extend(c.1.to_le_bytes()));
        let mut off = 0u32;
        v1_bytes.extend(0u32.to_le_bytes());
        for c in &ctxs {
            off += c.2.len() as u32;
            v1_bytes.extend(off.to_le_bytes());
        }
        v1_bytes.extend(off.to_le_bytes());
        ctxs.iter().flat_map(|c| c.2).for_each(|e| v1_bytes.extend(e.0.to_le_bytes()));
        ctxs.iter().flat_map(|c| c.2).for_each(|e| v1_bytes.extend(e.1.to_le_bytes()));

        let v2_bytes = lm_v2_bytes_full(&words, &uni, 1_000_000, 42, 0.75, &ctxs);
        assert!(v2_bytes.len() > 4096 * 2, "must span multiple 4 KiB blocks");

        // Attach matching classes.sjc, kn.sjkn, trigram.sjt3 to both V1 and V2.
        let cls: Vec<u16> = (0..v).map(|i| if i < 2 { NO_CLASS } else if i % 3 == 0 { NO_CLASS } else { (i % 4) as u16 }).collect();
        let emit: Vec<f64> = (0..v).map(|i| if cls[i] == NO_CLASS { 0.0 } else { 0.1 + (i % 7) as f64 * 0.05 }).collect();
        let pc = vec![0.125f64; 7 * 7]; // K = 4 -> K3 = 7
        let v1_cls = test_classes(&v1_bytes, 4, 0.2, &cls, &emit, &pc);
        let v2_cls = test_classes(&v2_bytes, 4, 0.2, &cls, &emit, &pc);

        let build_kn = |model: &[u8]| {
            let mut kn = vec![0u8; KN_N + 4 * v];
            kn[..8].copy_from_slice(KN_MAGIC);
            kn[8..12].copy_from_slice(&(v as u32).to_le_bytes());
            kn[12..44].copy_from_slice(&crate::eval::sha256(model));
            kn[44..48].copy_from_slice(&1u32.to_le_bytes());
            kn[48..56].copy_from_slice(&0.65f64.to_le_bytes());
            let mut tot = 0u64;
            for i in 2..v {
                let n = (i % 20) as u32;
                tot += n as u64 + 1;
                kn[KN_N + 4 * i..KN_N + 4 * i + 4].copy_from_slice(&n.to_le_bytes());
            }
            kn[56..64].copy_from_slice(&tot.to_le_bytes());
            kn
        };
        let v1_kn = build_kn(&v1_bytes);
        let v2_kn = build_kn(&v2_bytes);
        let v1_tri = test_tri(&v1_bytes, 0.75, &[((0, 2), 10, &[(3, 4), (4, 3)])]);
        let v2_tri = test_tri(&v2_bytes, 0.75, &[((0, 2), 10, &[(3, 4), (4, 3)])]);

        let dir = std::env::temp_dir().join(format!("shanjie-sjlm2-parity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let d1 = dir.join("v1");
        let d2 = dir.join("v2");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d1.join("bigram.sjlm"), &v1_bytes).unwrap();
        std::fs::write(d1.join("classes.sjc"), &v1_cls).unwrap();
        std::fs::write(d1.join("kn.sjkn"), &v1_kn).unwrap();
        std::fs::write(d1.join("trigram-chat.sjt3"), &v1_tri).unwrap();
        std::fs::write(d2.join("bigram.sjlm"), &v2_bytes).unwrap();
        std::fs::write(d2.join("classes.sjc"), &v2_cls).unwrap();
        std::fs::write(d2.join("kn.sjkn"), &v2_kn).unwrap();
        std::fs::write(d2.join("trigram-chat.sjt3"), &v2_tri).unwrap();

        let lm1_mem = {
            let mut m = Lm::parse_with_classes(&v1_bytes, &v1_cls).unwrap();
            m.add_kn(&v1_kn).unwrap();
            m.add_tri_for(Profile::Chat, v1_tri.clone()).unwrap();
            m
        };
        let lm2_mem = {
            let mut m = Lm::parse_with_classes(&v2_bytes, &v2_cls).unwrap();
            m.add_kn(&v2_kn).unwrap();
            m.add_tri_for(Profile::Chat, v2_tri.clone()).unwrap();
            m
        };
        let lm1_disk = Lm::load_opts(&d1.join("bigram.sjlm"), true, true, &[Profile::Chat]).unwrap();
        let lm2_disk = Lm::load_indexed(&d2.join("bigram.sjlm"), LmIdxFrom::Beside).unwrap();

        assert_eq!(lm2_mem.index_source(), "text");
        assert_eq!(lm2_disk.index_source(), "mmap");
        assert!(lm2_disk.lmidx_is_block_cached());
        assert!(lm2_mem.index_is_view() && lm2_disk.index_is_view());
        assert!(lm2_mem.index_image().is_none() && lm2_disk.index_image().is_none());
        assert_eq!(lm2_mem.index_bytes(), ([("voff", 0), ("ctx_back", 0)], 0));
        assert_eq!(lm2_disk.index_bytes(), ([("voff", 0), ("ctx_back", 0)], 0));
        assert_eq!(lm1_disk.identity(), lm2_disk.identity());

        // Compare lm1_disk against both lm2_mem and lm2_disk across every API.
        for (label, lm2) in [("mem", &lm2_mem), ("disk", &lm2_disk)] {
            // Confirm edges_off is unaligned (% 4 != 0) and edges span across a 4 KiB block boundary.
            if let LmLayout::V2 { edges_off, .. } = lm2.layout {
                assert_ne!(edges_off % 4, 0, "expected unaligned edges_off, got {edges_off}");
                assert_ne!(edges_off >> 12, (edges_off + 4 * lm2.e - 1) >> 12, "expected edges to straddle a 4 KiB block boundary");
            }

            // Out-of-range ctx_of guard (SEC-SJLM2-02)
            let oob1 = lm1_disk.ctx_of(Some(v as u32));
            let oob2 = lm2.ctx_of(Some(v as u32));
            assert_eq!((oob2.id, oob2.idx, oob2.lo, oob2.hi, oob2.tot, oob2.back_bits, oob2.cv), (None, None, 0, 0, 0, 1.0f64.to_bits(), NO_CLASS));
            assert!(oob1 == oob2);
            assert!(lm2.ctx_of(Some(u32::MAX)) == oob2);

            // history() parity (SEC-SJLM2-03: empty context word with lo == hi must not win)
            assert_eq!(history("中文", &lm1_disk), "<s>");
            assert_eq!(history("中文", lm2), "<s>", "{label}: empty ctx must not be treated as history");
            assert_eq!(history("你", &lm1_disk), "你");
            assert_eq!(history("你", lm2), "你", "{label}: non-empty ctx must be history");
            assert_eq!(history("中你", lm2), "你", "{label}: falls back to last char with history");

            // All V words: word_id, count, ctx_of, PlainCtx::seen, Successors, prob, eos
            for (i, &w) in words.iter().enumerate() {
                assert_eq!(lm2.word_id(w), Some(i as u32), "{label} word_id({w})");
                assert_eq!(lm2.count(w), lm1_disk.count(w), "{label} count({w})");

                let c1 = lm1_disk.ctx_of(Some(i as u32));
                let c2 = lm2.ctx_of(Some(i as u32));
                assert_eq!(
                    (c2.id, c2.idx.is_some(), c2.lo, c2.hi, c2.tot, c2.back_bits, c2.cv),
                    (c1.id, c1.idx.is_some(), c1.lo, c1.hi, c1.tot, c1.back_bits, c1.cv),
                    "{label} ctx_of({i})"
                );

                // PlainCtx::seen
                let seen1: Vec<(u32, u32)> = lm1_disk.plain_ctx(c1).seen().collect();
                let seen2: Vec<(u32, u32)> = lm2.plain_ctx(c2).seen().collect();
                assert_eq!(seen2, seen1, "{label} PlainCtx::seen({i})");

                // Successors
                let s1 = lm1_disk.successor_ids(w);
                let s2 = lm2.successor_ids(w);
                assert_eq!((s2.len(), s2.is_empty()), (s1.len(), s1.is_empty()));
                let v1s: Vec<u32> = s1.iter().collect();
                let v2s: Vec<u32> = s2.iter().collect();
                assert_eq!(v2s, v1s, "{label} successor_ids::iter({i})");
                for j in 0..s1.len().min(20) {
                    assert_eq!(s2.get(j), s1.get(j));
                    let key = s1.get(j).unwrap();
                    assert_eq!(s2.binary_search(&key), s1.binary_search(&key));
                }
                assert_eq!(s2.binary_search(&999_999), s1.binary_search(&999_999));
            }
            for unknown in ["", "missing", "w9999", "不存在"] {
                assert_eq!(lm2.word_id(unknown), None);
                assert_eq!(lm2.count(unknown), 0);
            }

            // Scoring & PredCtx parity (including fallback path with succ = None, succ_cnt = None)
            let cfg_chat = lm2.scoring(Profile::Chat);
            for &vw in &["<s>", words[2], words[5], words[10], words[11], words[12], "中文", "unknown"] {
                let p1 = lm1_disk.pred_ctx(vw);
                let p2 = lm2.pred_ctx(vw);
                let p2_fallback = PredCtx { ctx: p2.ctx, succ: None, succ_cnt: None, pc_row: p2.pc_row.clone() };
                assert_eq!(lm2.eos(0.5, vw).to_bits(), lm1_disk.eos(0.5, vw).to_bits());
                for &ww in &["</s>", words[2], words[3], words[4], words[12], words[250], "unknown"] {
                    assert_eq!(lm2.has_bigram(vw, ww), lm1_disk.has_bigram(vw, ww), "{label} has_bigram({vw}, {ww})");
                    assert_eq!(lm2.prob(vw, ww, 0.05).to_bits(), lm1_disk.prob(vw, ww, 0.05).to_bits());
                    assert_eq!(lm2.word(0.5, vw, ww, -2.5).to_bits(), lm1_disk.word(0.5, vw, ww, -2.5).to_bits());
                    assert_eq!(
                        lm2.word3(cfg_chat, Some("<s>"), vw, ww, -2.5).to_bits(),
                        lm1_disk.word3(cfg_chat, Some("<s>"), vw, ww, -2.5).to_bits()
                    );
                    let wid = lm2.word_id(ww);
                    let f1 = wid.and_then(|id| p1.find_succ(&lm1_disk, id));
                    let f2 = wid.and_then(|id| p2.find_succ(lm2, id));
                    let f2_fb = wid.and_then(|id| p2_fallback.find_succ(lm2, id));
                    assert_eq!(f2, f1, "{label} PredCtx::find_succ({vw}, {ww})");
                    assert_eq!(f2_fb, f1, "{label} PredCtx fallback find_succ({vw}, {ww})");
                    assert_eq!(
                        p2.word_by_id_found(lm2, cfg_chat, wid, f2, -2.5).to_bits(),
                        p1.word_by_id_found(&lm1_disk, cfg_chat, wid, f1, -2.5).to_bits(),
                        "{label} PredCtx::word_by_id_found({vw}, {ww})"
                    );
                    assert_eq!(
                        p2_fallback.word_by_id_found(lm2, cfg_chat, wid, f2_fb, -2.5).to_bits(),
                        p1.word_by_id_found(&lm1_disk, cfg_chat, wid, f1, -2.5).to_bits(),
                        "{label} PredCtx fallback word_by_id_found({vw}, {ww})"
                    );
                }
            }

            // LmStartupView + StartupWordIds parity (both slice path and BlockFile raw=None fallback path)
            let sv1 = lm1_disk.startup_view();
            let sv2 = lm2.startup_view();
            let sv2_fallback = LmStartupView { lm: lm2, raw: None, voff_img: None, classes: None, kn: None };
            let query_words: Vec<&str> = words.iter().copied().chain(["", "w0000a", "zzz", "<s>", "</s>"]).collect();
            for &w in &query_words {
                assert_eq!(sv2.word_id(w), sv1.word_id(w), "{label} sv.word_id({w})");
                assert_eq!(sv2.count(w), sv1.count(w), "{label} sv.count({w})");
                assert_eq!(sv2_fallback.word_id(w), sv1.word_id(w), "{label} sv_fb.word_id({w})");
                assert_eq!(sv2_fallback.count(w), sv1.count(w), "{label} sv_fb.count({w})");
            }
            let sw1: Vec<u32> = sv1.word_ids_iter(query_words.iter().copied()).collect();
            let sw2: Vec<u32> = sv2.word_ids_iter(query_words.iter().copied()).collect();
            let sw2_fb: Vec<u32> = sv2_fallback.word_ids_iter(query_words.iter().copied()).collect();
            assert_eq!(sw2, sw1, "{label} StartupWordIds");
            assert_eq!(sw2_fb, sw1, "{label} StartupWordIds fallback");

            // #[cfg(test)] WordIds and test_contexts_by_kind parity
            assert_eq!(lm2.word_ids(query_words.iter().copied()), lm1_disk.word_ids(query_words.iter().copied()));
            assert_eq!(lm2.test_contexts_by_kind(3), lm1_disk.test_contexts_by_kind(3));
        }

        // Also check Mem vs Disk V1 parity just in case.
        assert_eq!(lm1_mem.word_id("你"), lm2_mem.word_id("你"));
        drop(lm1_disk);
        drop(lm2_disk);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sjlm0002_negative_validation_cases() {
        // Base valid V2 model with V = 20, deg = 16 context (id 0 -> 2..18) with overflow uni, tot, cnt, and hi_back.
        let owned: Vec<String> = std::iter::once("<s>".to_string())
            .chain(std::iter::once("</s>".to_string()))
            .chain((0..18).map(|i| format!("w{i:02}")))
            .collect();
        let words: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut uni = vec![0u64; 20];
        uni[2] = 10;
        uni[3] = 255;
        uni[4] = 1000;
        let es16: Vec<(u32, u32)> = (0..16u32).map(|k| (2 + k, if k == 0 { 255 } else { 2 + k })).collect();
        let tot0: u64 = es16.iter().map(|e| e.1 as u64).sum::<u64>() + 5;
        let es1: Vec<(u32, u32)> = vec![(3, 2)];
        let base = lm_v2_bytes_full(&words, &uni, 1000, 10, 0.75, &[(0, tot0, &es16), (2, 5, &es1)]);
        let parsed = Lm::parse(&base).unwrap();
        let LmLayout::V2 {
            voff_off,
            vocab_off,
            uni_low_off,
            uni_ov_idx_off,
            uni_ov_val_off,
            ctx_off_off,
            tot_low_off,
            tot_ov_idx_off,
            tot_ov_val_off,
            edges_off,
            cnt_ov_idx_off,
            cnt_ov_val_off,
            hi_idx_off,
            hi_back_off,
            ..
        } = parsed.layout
        else {
            panic!("expected V2");
        };

        let put32 = |b: &mut [u8], at: usize, x: u32| b[at..at + 4].copy_from_slice(&x.to_le_bytes());
        let put64 = |b: &mut [u8], at: usize, x: u64| b[at..at + 8].copy_from_slice(&x.to_le_bytes());
        let bad = |label: &str, f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = base.clone();
            f(&mut b);
            assert_eq!(Lm::parse(&b).err(), Some(LmError::Format), "expected Format error for: {label}");
        };

        // 1-2: Truncated header & bad magic
        assert_eq!(Lm::parse(b"SJLM0002").err(), Some(LmError::Format));
        bad("header 95 bytes", &|b| b.truncate(95));
        bad("bad magic", &|b| b[7] = b'3');
        // 3-4: flags & reserved
        bad("flags != 0", &|b| put32(b, 20, 1));
        bad("reserved[0] != 0", &|b| b[68] = 1);
        bad("reserved[27] != 0", &|b| b[95] = 0x80);
        // 5-7: V and C bounds
        bad("V = 0", &|b| put32(b, 8, 0));
        bad("V = 1", &|b| put32(b, 8, 1));
        bad("V > MAX_VOCAB_V2", &|b| put32(b, 8, (MAX_VOCAB_V2 + 1) as u32));
        bad("C > V", &|b| put32(b, 12, 21));
        // 8-9: N and D
        bad("N = 0", &|b| put64(b, 24, 0));
        bad("D = 0.0", &|b| put64(b, 40, 0.0f64.to_bits()));
        bad("D = -0.5", &|b| put64(b, 40, (-0.5f64).to_bits()));
        bad("D = NaN", &|b| put64(b, 40, f64::NAN.to_bits()));
        bad("D = +inf", &|b| put64(b, 40, f64::INFINITY.to_bits()));
        bad("D = -inf", &|b| put64(b, 40, f64::NEG_INFINITY.to_bits()));
        // 10-14: Header counts & overflow
        bad("n_ov_uni > V", &|b| put32(b, 52, 21));
        bad("n_ov_tot > C", &|b| put32(b, 56, 3));
        bad("n_ov_cnt > E", &|b| put32(b, 60, 18));
        bad("n_hi_back > C", &|b| put32(b, 64, 3));
        bad("huge E size mismatch", &|b| put32(b, 16, u32::MAX));
        bad("huge vocab_bytes size mismatch", &|b| put32(b, 48, u32::MAX));
        // 15-16: Truncated body & trailing byte
        bad("truncated 1 byte", &|b| { b.pop(); });
        bad("trailing 1 byte", &|b| b.push(0));
        // 17-20: voff invariants (SEC-SJLM2-01)
        bad("voff[0] != 0", &|b| put32(b, voff_off, 1));
        bad("voff[V] != vocab_bytes", &|b| put32(b, voff_off + 4 * 20, 1));
        bad("voff non-monotonic s > e", &|b| {
            let a = le_u32(b, voff_off + 4 * 3);
            let c = le_u32(b, voff_off + 4 * 4);
            put32(b, voff_off + 4 * 3, c);
            put32(b, voff_off + 4 * 4, a);
        });
        bad("voff[i] > vocab_bytes", &|b| put32(b, voff_off + 4 * 5, 9999));
        // 21-24: UTF-8, sentinels (SEC-SJLM2-09), vocab order
        bad("invalid UTF-8 in vocab", &|b| b[vocab_off + 7] = 0xFF);
        bad("vocab[0] != <s>", &|b| b[vocab_off + 1] = b'x');
        bad("vocab[1] != </s>", &|b| b[vocab_off + 4] = b'x');
        bad("vocab[2..] unsorted", &|b| {
            // Swap w00 and w01 bytes in vocab_data so w01 < w00 fails.
            let s2 = le_u32(b, voff_off + 8) as usize;
            let s3 = le_u32(b, voff_off + 12) as usize;
            let s4 = le_u32(b, voff_off + 16) as usize;
            let tmp = b[vocab_off + s2..vocab_off + s3].to_vec();
            let tmp2 = b[vocab_off + s3..vocab_off + s4].to_vec();
            b[vocab_off + s2..vocab_off + s3].copy_from_slice(&tmp2);
            b[vocab_off + s3..vocab_off + s4].copy_from_slice(&tmp);
        });
        bad("vocab[2..] duplicate", &|b| {
            let s2 = le_u32(b, voff_off + 8) as usize;
            let s3 = le_u32(b, voff_off + 12) as usize;
            let s4 = le_u32(b, voff_off + 16) as usize;
            let tmp = b[vocab_off + s2..vocab_off + s3].to_vec();
            b[vocab_off + s3..vocab_off + s4].copy_from_slice(&tmp);
        });
        // Duplicate sentinel "<s>" or "</s>" inside vocab[2..] (SEC-SJLM2-09)
        for dup in ["<s>", "</s>"] {
            let dup_v2 = lm_v2_bytes(&["<s>", "</s>", dup, "zzz"], &[0, 0, 1, 1], &[]);
            assert_eq!(Lm::parse(&dup_v2).err(), Some(LmError::Format), "duplicate sentinel {dup}");
        }
        // 25-27: unigram invariants
        bad("uni_low[0] != 0", &|b| b[uni_low_off] = 1);
        bad("uni_low[1] != 0", &|b| b[uni_low_off + 1] = 1);
        bad("uni_ov_idx mismatch", &|b| put32(b, uni_ov_idx_off, 5));
        bad("uni_ov_val < 255", &|b| put64(b, uni_ov_val_off, 254));
        bad("uni_low missing 255 -> unused uni_ov", &|b| b[uni_low_off + 3] = 10);
        // 28-30: ctx_off invariants (SEC-SJLM2-01 & </s> no edges)
        bad("ctx_off[0] != 0", &|b| put32(b, ctx_off_off, 1));
        bad("ctx_off[V] != E", &|b| put32(b, ctx_off_off + 4 * 20, 16));
        bad("ctx_off[1] != ctx_off[2] (</s> outgoing)", &|b| put32(b, ctx_off_off + 4, 15));
        bad("ctx_off lo > hi", &|b| put32(b, ctx_off_off + 4 * 3, 15));
        bad("ctx_off hi > E", &|b| put32(b, ctx_off_off + 4 * 10, 99));
        // 31-34: tot_low & tot_ov
        bad("empty ctx tot_low != 0", &|b| b[tot_low_off + 3] = 1);
        bad("non-empty ctx tot_low == 0", &|b| b[tot_low_off + 2] = 0);
        bad("tot_ov_idx mismatch", &|b| put32(b, tot_ov_idx_off, 2));
        bad("tot_ov_val < 255", &|b| put64(b, tot_ov_val_off, 254));
        // 35-40: edges & cnt_ov & sum > tot
        bad("edge next_id >= V", &|b| put32(b, edges_off + 4 * 16, 20 | (2 << 24)));
        bad("edge next_id duplicate", &|b| put32(b, edges_off + 4, 2 | (3 << 24)));
        bad("edge next_id descending", &|b| {
            let e0 = le_u32(b, edges_off);
            let e1 = le_u32(b, edges_off + 4);
            put32(b, edges_off, e1);
            put32(b, edges_off + 4, e0);
        });
        bad("edge cnt_low == 0", &|b| b[edges_off + 4 * 16 + 3] = 0);
        bad("cnt_ov_idx mismatch", &|b| put32(b, cnt_ov_idx_off, 1));
        bad("cnt_ov_val < 255", &|b| put32(b, cnt_ov_val_off, 254));
        bad("sum(count) > tot", &|b| b[tot_low_off + 2] = 1); // ctx 2 has count 2 > tot 1
        // 41: non-finite back on deg < 16 (SEC-SJLM2-04: D = 1e308, deg = 2 -> kept_sum = -inf -> back = +inf)
        {
            let non_finite_deg2 = lm_v2_bytes_full(&["<s>", "</s>", "a", "b"], &[0, 0, 1, 1], 10, 1, 1e308, &[(0, 10, &[(2, 1), (3, 1)])]);
            assert_eq!(Lm::parse(&non_finite_deg2).err(), Some(LmError::Format), "non-finite back on deg < 16");
        }
        // 42-44: hi_idx, hi_back bit mismatch, header C mismatch
        bad("hi_idx mismatch", &|b| put32(b, hi_idx_off, 2));
        bad("hi_back 1-ULP off", &|b| {
            let bits = le_u64(b, hi_back_off);
            put64(b, hi_back_off, bits ^ 1);
        });
        bad("hi_back NaN", &|b| put64(b, hi_back_off, f64::NAN.to_bits()));
        bad("hi_back +inf", &|b| put64(b, hi_back_off, f64::INFINITY.to_bits()));
        bad("header C too high", &|b| put32(b, 12, 3));
        bad("header C too low", &|b| put32(b, 12, 1));

        // 45: Error precedence preserved (SEC-SJLM2-05): truncated V2 or 0-byte file + missing classes.sjc -> LmError::Io
        let dir = std::env::temp_dir().join(format!("shanjie-sjlm2-prec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.sjlm");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(Lm::load(&empty).err(), Some(LmError::Io));
        assert_eq!(Lm::load_indexed(&empty, LmIdxFrom::Beside).err(), Some(LmError::Io));
        let trunc_v2 = dir.join("trunc.sjlm");
        std::fs::write(&trunc_v2, b"SJLM0002").unwrap();
        assert_eq!(Lm::load(&trunc_v2).err(), Some(LmError::Io));
        assert_eq!(Lm::load_indexed(&trunc_v2, LmIdxFrom::Beside).err(), Some(LmError::Io));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sjlm0002_mid_use_corruption_fails_closed_pathlessly() {
        let owned: Vec<String> = std::iter::once("<s>".to_string())
            .chain(std::iter::once("</s>".to_string()))
            .chain((0..18).map(|i| format!("w{i:02}")))
            .collect();
        let words: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut uni = vec![0u64; 20];
        uni[2] = 255;
        uni[3] = 500;
        let es16: Vec<(u32, u32)> = (0..16u32).map(|k| (2 + k, if k == 0 { 255 } else { 2 + k })).collect();
        let tot0: u64 = es16.iter().map(|e| e.1 as u64).sum::<u64>() + 5;
        let es2: Vec<(u32, u32)> = vec![(3, 2), (4, 255)];
        let base = lm_v2_bytes_full(&words, &uni, 1000, 10, 0.75, &[(0, tot0, &es16), (2, 300, &es2)]);
        let parsed = Lm::parse(&base).unwrap();
        let LmLayout::V2 {
            voff_off,
            uni_ov_val_off,
            ctx_off_off,
            tot_low_off,
            edges_off,
            hi_idx_off,
            hi_back_off,
            ..
        } = parsed.layout
        else {
            panic!("expected V2");
        };

        let dir = std::env::temp_dir().join(format!("shanjie-sjlm2-corrupt-secret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        fn assert_io_panic(label: &str, f: impl FnOnce()) {
            let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
                .expect_err(&format!("{label}: expected fail-closed panic"));
            let msg = err
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| err.downcast_ref::<String>().map(|s| s.as_str()))
                .unwrap_or("");
            assert_eq!(msg, crate::block_cache::IO_PANIC_MSG, "{label}: wrong panic message");
        }

        let run_corrupt = |name: &str, mutate: &dyn Fn(&mut Vec<u8>), probe: &dyn Fn(&Lm)| {
            let p = dir.join(format!("{name}.sjlm"));
            std::fs::write(&p, &base).unwrap();
            let lm = Lm::load_opts(&p, false, false, &[]).unwrap();
            let mut bad = base.clone();
            mutate(&mut bad);
            // In-place overwrite to simulate external corruption on the open inode.
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.write_all(&bad).unwrap();
            f.sync_all().unwrap();
            drop(f);
            crate::block_cache::purge_all();
            assert_io_panic(name, || probe(&lm));
        };

        run_corrupt(
            "voff_oob",
            &|b| b[voff_off + 4 * 10..voff_off + 4 * 10 + 4].copy_from_slice(&999_999u32.to_le_bytes()),
            &|lm| { let _ = lm.word_id("w08"); },
        );
        run_corrupt(
            "ctx_off_oob",
            &|b| b[ctx_off_off + 4 * 2..ctx_off_off + 4 * 2 + 4].copy_from_slice(&999_999u32.to_le_bytes()),
            &|lm| { let _ = lm.ctx_of(Some(2)); },
        );
        run_corrupt(
            "tot_low_zero",
            &|b| b[tot_low_off + 2] = 0,
            &|lm| { let _ = lm.ctx_of(Some(2)); },
        );
        run_corrupt(
            "uni_ov_val_lt_255",
            &|b| b[uni_ov_val_off..uni_ov_val_off + 8].copy_from_slice(&100u64.to_le_bytes()),
            &|lm| { let _ = lm.count("w00"); },
        );
        run_corrupt(
            "cnt_low_zero_ctx",
            &|b| b[edges_off + 4 * 16 + 3] = 0,
            &|lm| { let _ = lm.ctx_of(Some(2)); },
        );
        run_corrupt(
            "cnt_low_zero_edge0_seen_and_pred",
            &|b| b[edges_off + 3] = 0,
            &|lm| {
                let ctx = lm.ctx_of(Some(0)); // deg 16 uses hi_back, so ctx_of succeeds; SeenIter catches c_low == 0
                let _ = lm.plain_ctx(ctx).seen().collect::<Vec<_>>();
            },
        );
        run_corrupt(
            "cnt_low_zero_edge0_pred_ctx",
            &|b| b[edges_off + 3] = 0,
            &|lm| { let _ = lm.pred_ctx("<s>"); },
        );
        run_corrupt(
            "edge_wid_oob_seen",
            &|b| {
                let bad = (words.len() as u32) | (1u32 << 24);
                b[edges_off..edges_off + 4].copy_from_slice(&bad.to_le_bytes());
            },
            &|lm| {
                let ctx = lm.ctx_of(Some(0));
                let _ = lm.plain_ctx(ctx).seen().collect::<Vec<_>>();
            },
        );
        run_corrupt(
            "edge_wid_oob_pred_ctx",
            &|b| {
                let bad = (words.len() as u32) | (1u32 << 24);
                b[edges_off..edges_off + 4].copy_from_slice(&bad.to_le_bytes());
            },
            &|lm| { let _ = lm.pred_ctx("<s>"); },
        );
        run_corrupt(
            "hi_back_nan",
            &|b| b[hi_back_off..hi_back_off + 8].copy_from_slice(&f64::NAN.to_le_bytes()),
            &|lm| { let _ = lm.ctx_of(Some(0)); },
        );
        run_corrupt(
            "hi_idx_miss",
            &|b| b[hi_idx_off..hi_idx_off + 4].copy_from_slice(&99u32.to_le_bytes()),
            &|lm| { let _ = lm.ctx_of(Some(0)); },
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Exhaustive crate-internal V1 vs V2 parity check on real models (e.g. `bigram.sjlm` or `colloquial.sjlm`),
    /// driven by `SHANJIE_V1_LM` and `SHANJIE_V2_LM` environment variables.
    #[test]
    #[ignore = "requires SHANJIE_V1_LM and SHANJIE_V2_LM env paths"]
    fn real_v1_v2_parity_from_env() {
        let p1 = std::path::PathBuf::from(std::env::var_os("SHANJIE_V1_LM").expect("SHANJIE_V1_LM not set"));
        let p2 = std::path::PathBuf::from(std::env::var_os("SHANJIE_V2_LM").expect("SHANJIE_V2_LM not set"));
        let lm1 = Lm::load_opts(&p1, false, false, &[]).expect("load V1");
        let lm2 = Lm::load_opts(&p2, false, false, &[]).expect("load V2");
        assert!(matches!(lm1.layout, LmLayout::V1 { .. }), "SHANJIE_V1_LM must be SJLM0001");
        assert!(matches!(lm2.layout, LmLayout::V2 { .. }), "SHANJIE_V2_LM must be SJLM0002");

        assert_eq!(lm1.identity(), lm2.identity());
        assert_eq!((lm1.v, lm1.c, lm1.e), (lm2.v, lm2.c, lm2.e));
        assert_eq!(lm2.index_source(), "mmap");
        assert_eq!(lm2.index_bytes(), ([("voff", 0), ("ctx_back", 0)], 0));
        assert!(lm2.index_image().is_none());

        let sv1 = lm1.startup_view();
        let sv2 = lm2.startup_view();
        let mut all_words: Vec<String> = Vec::with_capacity(lm1.v);
        let mut pred_samples: Vec<(usize, usize)> = Vec::new(); // (id, deg)
        let mut max_deg = (0usize, 0usize);

        let mut buf1 = Vec::new();
        let mut buf2 = Vec::new();
        for id in 0..lm1.v {
            let (s1, e1) = lm1.word_byte_range(id);
            let (s2, e2) = lm2.word_byte_range(id);
            buf1.resize(e1 - s1, 0);
            buf2.resize(e2 - s2, 0);
            lm1.raw.read_exact_at(s1, &mut buf1);
            lm2.raw.read_exact_at(s2, &mut buf2);
            assert_eq!(buf2, buf1, "vocab bytes mismatch at id={id}");
            let w = std::str::from_utf8(&buf1).unwrap();

            assert_eq!(lm2.word_id(w), Some(id as u32), "word_id mismatch at id={id}");
            assert_eq!(lm1.word_id(w), Some(id as u32), "v1 word_id mismatch at id={id}");
            assert_eq!(sv2.word_id(w), Some(id as u32), "sv2.word_id mismatch at id={id}");
            assert_eq!(sv1.word_id(w), Some(id as u32), "sv1.word_id mismatch at id={id}");
            assert_eq!(lm2.uni(id), lm1.uni(id), "uni mismatch at id={id}");
            assert_eq!(sv2.count(w), sv1.count(w), "sv.count mismatch at id={id}");

            let c1 = lm1.ctx_of(Some(id as u32));
            let c2 = lm2.ctx_of(Some(id as u32));
            assert_eq!(
                (c2.id, c2.idx.is_some(), c2.lo, c2.hi, c2.tot, c2.back_bits, c2.cv),
                (c1.id, c1.idx.is_some(), c1.lo, c1.hi, c1.tot, c1.back_bits, c1.cv),
                "ctx_of mismatch at id={id}"
            );

            let deg = c1.hi - c1.lo;
            if deg > max_deg.1 {
                max_deg = (id, deg);
            }
            if id < 8 || (deg == 15 && pred_samples.len() < 32) || (deg == 16 && pred_samples.len() < 48) || (deg >= 100 && pred_samples.len() < 64) {
                pred_samples.push((id, deg));
            }
            if c1.idx.is_some() {
                let pc1 = lm1.plain_ctx(c1);
                let pc2 = lm2.plain_ctx(c2);
                let mut i1 = pc1.seen();
                let mut i2 = pc2.seen();
                loop {
                    match (i1.next(), i2.next()) {
                        (None, None) => break,
                        (a, b) => assert_eq!(b, a, "PlainCtx::seen mismatch at id={id}"),
                    }
                }
            }
            all_words.push(w.to_owned());
        }
        pred_samples.push(max_deg);

        // StartupWordIds parity across all V words
        let mut sw1 = sv1.word_ids_iter(all_words.iter().map(String::as_str));
        let mut sw2 = sv2.word_ids_iter(all_words.iter().map(String::as_str));
        for id in 0..lm1.v {
            assert_eq!(sw2.next(), sw1.next(), "StartupWordIds mismatch at id={id}");
        }
        assert_eq!((sw1.next(), sw2.next()), (None, None));

        // PredCtx parity across sampled contexts (including <s>, deg = 0, 15, 16, >= 100, max_deg)
        let cfg = lm1.scoring(Profile::Chat);
        for &(id, _) in &pred_samples {
            let vw = &all_words[id];
            let p1 = lm1.pred_ctx(vw);
            let p2 = lm2.pred_ctx(vw);
            assert_eq!(p2.succ, p1.succ, "PredCtx::succ mismatch at id={id}");
            assert_eq!(p2.succ_cnt, p1.succ_cnt, "PredCtx::succ_cnt mismatch at id={id}");
            for probe_id in [1u32, 2, (lm1.v / 2) as u32, (lm1.v - 1) as u32] {
                let f1 = p1.find_succ(&lm1, probe_id);
                let f2 = p2.find_succ(&lm2, probe_id);
                assert_eq!(f2, f1, "PredCtx::find_succ mismatch at id={id} probe={probe_id}");
                assert_eq!(
                    p2.word_by_id_found(&lm2, cfg, Some(probe_id), f2, -3.0).to_bits(),
                    p1.word_by_id_found(&lm1, cfg, Some(probe_id), f1, -3.0).to_bits(),
                    "PredCtx::word_by_id_found mismatch at id={id} probe={probe_id}"
                );
            }
        }
    }

    fn build_v1_bytes_for_seen(words: &[&str], uni: &[u64], ctxs: &[(u32, u64, &[(u32, u32)])]) -> Vec<u8> {
        let mut b = b"SJLM0001".to_vec();
        b.extend_from_slice(&(words.len() as u32).to_le_bytes());
        b.extend_from_slice(&100u64.to_le_bytes());
        b.extend_from_slice(&10u64.to_le_bytes());
        b.extend_from_slice(&0.75f64.to_le_bytes());
        for w in words {
            b.extend_from_slice(&(w.len() as u16).to_le_bytes());
            b.extend_from_slice(w.as_bytes());
        }
        for &u in uni {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b.extend_from_slice(&(ctxs.len() as u32).to_le_bytes());
        for &(cid, _, _) in ctxs {
            b.extend_from_slice(&cid.to_le_bytes());
        }
        for &(_, tot, _) in ctxs {
            b.extend_from_slice(&tot.to_le_bytes());
        }
        let mut off = 0u32;
        for &(_, _, es) in ctxs {
            b.extend_from_slice(&off.to_le_bytes());
            off += es.len() as u32;
        }
        b.extend_from_slice(&off.to_le_bytes());
        b.extend_from_slice(&off.to_le_bytes()); // e
        for &(_, _, es) in ctxs {
            for &(w, _) in es {
                b.extend_from_slice(&w.to_le_bytes());
            }
        }
        for &(_, _, es) in ctxs {
            for &(_, k) in es {
                b.extend_from_slice(&k.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn plain_ctx_seen_chunk_parity_and_lock_reduction() {
        if std::env::var_os("SHANJIE_SEEN_CHUNK_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "lm::tests::plain_ctx_seen_chunk_parity_and_lock_reduction",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHANJIE_SEEN_CHUNK_CHILD", "1")
                .output()
                .expect("spawn isolated seen chunk child");
            assert!(
                out.status.success(),
                "isolated seen chunk child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        assert!(std::mem::size_of::<SeenIter<'_>>() <= 4096, "SeenIter exceeds 4 KiB stack budget");

        let lens = [0usize, 1, 63, 64, 65, 1023, 1024, 1025, 10_500];
        let max_len = *lens.iter().max().unwrap();
        let mut word_strs = Vec::with_capacity(max_len + 2);
        word_strs.push("<s>".to_string());
        word_strs.push("</s>".to_string());
        for i in 0..max_len {
            // Fixed-width ASCII sorted strictly ascending.
            word_strs.push(format!("w{i:05}"));
        }
        let words: Vec<&str> = word_strs.iter().map(String::as_str).collect();
        let uni: Vec<u64> = (0..words.len()).map(|i| if i < 2 { 0 } else { (i as u64 % 300) + 1 }).collect();

        // Build rows covering empty, boundary lengths, sparse/continuous >=255 overflows (>256 total),
        // and a 10,500-entry long row. Include zero counts for V1 (valid in V1) and only >=1 for V2.
        let mut v1_rows: Vec<Vec<(u32, u32)>> = Vec::new();
        let mut v2_rows: Vec<Vec<(u32, u32)>> = Vec::new();
        let mut v1_ctxs: Vec<(u32, u64, &[ (u32, u32) ])> = Vec::new();
        let mut v2_ctxs: Vec<(u32, u64, &[ (u32, u32) ])> = Vec::new();
        for (ri, &len) in lens.iter().enumerate() {
            let mut r1 = Vec::with_capacity(len);
            let mut r2 = Vec::with_capacity(len);
            for j in 0..len {
                let w = (j + 2) as u32;
                let k2 = if len == 10_500 {
                    // Dense overflow: every 10th edge >= 255 => 1050 overflow edges (> 4 * SEEN_OV_CHUNK).
                    if j % 10 == 0 { 255 + (j as u32) } else { (j % 254 + 1) as u32 }
                } else if len >= 1023 && j % 3 == 0 {
                    // Continuous/frequent overflow (> 256 overflows on 1023/1024/1025 rows).
                    255 + (j as u32)
                } else if j % 5 == 0 {
                    // Sparse overflow
                    300 + (ri as u32)
                } else {
                    (j % 254 + 1) as u32
                };
                // Inject k == 0 in V1 every 17th entry (except when len == 1) to verify skipping.
                let k1 = if len > 1 && j % 17 == 5 { 0 } else { k2 };
                r1.push((w, k1));
                r2.push((w, k2));
            }
            v1_rows.push(r1);
            v2_rows.push(r2);
        }
        // Assign distinct context ids: 0, 2, 3, ..., lens.len() + 1 (ensure len=0 is included).
        for (ri, r) in v1_rows.iter().enumerate() {
            let cid = if ri == 0 { 0 } else { (ri + 1) as u32 };
            let tot: u64 = r.iter().map(|&(_, k)| k as u64).sum::<u64>().max(1);
            v1_ctxs.push((cid, tot, r.as_slice()));
        }
        for (ri, r) in v2_rows.iter().enumerate() {
            let cid = if ri == 0 { 0 } else { (ri + 1) as u32 };
            let tot: u64 = r.iter().map(|&(_, k)| k as u64).sum::<u64>().max(1);
            v2_ctxs.push((cid, tot, r.as_slice()));
        }

        let v1_bytes = build_v1_bytes_for_seen(&words, &uni, &v1_ctxs);
        let v2_bytes = lm_v2_bytes(&words, &uni, &v2_ctxs);

        let dir = std::env::temp_dir().join(format!("shanjie-seen-chunk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("v1.sjlm");
        let p2 = dir.join("v2.sjlm");
        std::fs::write(&p1, &v1_bytes).unwrap();
        std::fs::write(&p2, &v2_bytes).unwrap();

        let lm1_mem = Lm::parse(&v1_bytes).unwrap();
        let lm1_disk = Lm::load_opts_mode(&p1, false, false, &[], AssetMode::MemoryFirst).unwrap();
        let lm1_spd = Lm::load_opts_mode(&p1, false, false, &[], AssetMode::SpeedFirst).unwrap();
        let lm2_mem = Lm::parse(&v2_bytes).unwrap();
        let lm2_disk = Lm::load_opts_mode(&p2, false, false, &[], AssetMode::MemoryFirst).unwrap();
        let lm2_spd = Lm::load_opts_mode(&p2, false, false, &[], AssetMode::SpeedFirst).unwrap();

        // Confirm unaligned start offsets & cross-4 KiB page straddle on the 10,500-entry row.
        if let LmLayout::V1 { nxt_off, cnt_off, .. } = lm1_disk.layout {
            assert_ne!(nxt_off >> 12, (nxt_off + 10_500 * 4) >> 12);
            assert_ne!(cnt_off >> 12, (cnt_off + 10_500 * 4) >> 12);
        }
        if let LmLayout::V2 { edges_off, cnt_ov_idx_off, .. } = lm2_disk.layout {
            assert_ne!(edges_off % 4, 0, "expected unaligned edges_off={edges_off}");
            assert_ne!(edges_off >> 12, (edges_off + 10_500 * 4) >> 12);
            assert_ne!(cnt_ov_idx_off >> 12, (cnt_ov_idx_off + 1000 * 4) >> 12);
        }

        // Exact parity for every row length across Mem, MemoryFirst, SpeedFirst.
        for (ri, &len) in lens.iter().enumerate() {
            let cid = if ri == 0 { 0 } else { (ri + 1) as u32 };
            let want1: Vec<(u32, u32)> = v1_rows[ri].iter().copied().filter(|&(_, k)| k != 0).collect();
            let got1_mem: Vec<(u32, u32)> = lm1_mem.plain_ctx(lm1_mem.ctx_of(Some(cid))).seen().collect();
            let got1_disk: Vec<(u32, u32)> = lm1_disk.plain_ctx(lm1_disk.ctx_of(Some(cid))).seen().collect();
            let got1_spd: Vec<(u32, u32)> = lm1_spd.plain_ctx(lm1_spd.ctx_of(Some(cid))).seen().collect();
            assert_eq!(got1_mem, want1, "V1 mem mismatch len={len}");
            assert_eq!(got1_disk, want1, "V1 disk mismatch len={len}");
            assert_eq!(got1_spd, want1, "V1 speed mismatch len={len}");

            let want2 = v2_rows[ri].clone();
            let got2_mem: Vec<(u32, u32)> = lm2_mem.plain_ctx(lm2_mem.ctx_of(Some(cid))).seen().collect();
            let got2_disk: Vec<(u32, u32)> = lm2_disk.plain_ctx(lm2_disk.ctx_of(Some(cid))).seen().collect();
            let got2_spd: Vec<(u32, u32)> = lm2_spd.plain_ctx(lm2_spd.ctx_of(Some(cid))).seen().collect();
            assert_eq!(got2_mem, want2, "V2 mem mismatch len={len}");
            assert_eq!(got2_disk, want2, "V2 disk mismatch len={len}");
            assert_eq!(got2_spd, want2, "V2 speed mismatch len={len}");
        }

        // Measure BlockCache lock calls on the 10,500-entry row (last context).
        let long_cid = (lens.len()) as u32;
        let long_c1 = lm1_disk.ctx_of(Some(long_cid));
        let long_c2 = lm2_disk.ctx_of(Some(long_cid));
        assert_eq!(long_c1.hi - long_c1.lo, 10_500);
        assert_eq!(long_c2.hi - long_c2.lo, 10_500);

        let (h0, m0) = crate::block_cache::stats();
        let cnt1 = lm1_disk.plain_ctx(long_c1).seen().count();
        let (h1, m1) = crate::block_cache::stats();
        let v1_locks = (h1 - h0) + (m1 - m0);
        assert_eq!(cnt1, v1_rows.last().unwrap().iter().filter(|&&(_, k)| k != 0).count());
        // Old 64-entry V1 baseline: ceil(10500/64) * 2 = 330 read_exact_at calls (>= 330 locks).
        let v1_old_baseline = (((10_500usize + 63) / 64) * 2) as u64;
        println!("seen_chunk V1 10500: locks={v1_locks} vs old_baseline={v1_old_baseline} ({:.1}% drop)",
            (1.0 - v1_locks as f64 / v1_old_baseline as f64) * 100.0);
        assert!(
            v1_locks * 5 <= v1_old_baseline,
            "V1 seen() lock calls must drop >= 80%: got {v1_locks} vs old baseline {v1_old_baseline}"
        );

        let (h2, m2) = crate::block_cache::stats();
        let cnt2 = lm2_disk.plain_ctx(long_c2).seen().count();
        let (h3, m3) = crate::block_cache::stats();
        let v2_locks = (h3 - h2) + (m3 - m2);
        assert_eq!(cnt2, 10_500);
        // Old 64-entry V2 baseline: ceil(10500/64) = 165 edge reads + 2 * 1050 ov reads = 2,265 locks.
        let v2_old_baseline = (((10_500usize + 63) / 64) + 2 * 1050) as u64;
        println!("seen_chunk V2 10500: locks={v2_locks} vs old_baseline={v2_old_baseline} ({:.1}% drop)",
            (1.0 - v2_locks as f64 / v2_old_baseline as f64) * 100.0);
        assert!(
            v2_locks * 5 <= v2_old_baseline,
            "V2 seen() lock calls must drop >= 80%: got {v2_locks} vs old baseline {v2_old_baseline}"
        );

        // SpeedFirst mapped path performs 0 BlockCache locks.
        let (hs0, ms0) = crate::block_cache::stats();
        let _ = lm1_spd.plain_ctx(lm1_spd.ctx_of(Some(long_cid))).seen().count();
        let _ = lm2_spd.plain_ctx(lm2_spd.ctx_of(Some(long_cid))).seen().count();
        let (hs1, ms1) = crate::block_cache::stats();
        assert_eq!((hs1 - hs0) + (ms1 - ms0), 0, "SpeedFirst seen() must do 0 BlockCache locks");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vocab_fence_v1_v2_superlong_and_lock_budget() {
        if std::env::var_os("SHANJIE_VOCAB_FENCE_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "lm::tests::vocab_fence_v1_v2_superlong_and_lock_budget",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHANJIE_VOCAB_FENCE_CHILD", "1")
                .output()
                .expect("spawn isolated vocab fence child");
            assert!(
                out.status.success(),
                "isolated vocab fence child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        // Build vocab containing sentinels, >1500 short words (so voff spans >= 2 4 KiB pages),
        // a page-tail straddling word, and a >4 KiB super-long word spanning empty pages.
        let mut word_strs = Vec::new();
        word_strs.push("<s>".to_string());
        word_strs.push("</s>".to_string());
        for i in 0..1200 {
            word_strs.push(format!("a{i:04}_pad"));
        }
        // Super-long word (> 9 KiB) between 'a...' and 'z...' so it spans > 2 empty 4 KiB pages.
        let super_long = "m".repeat(9500);
        word_strs.push(super_long.clone());
        for i in 0..400 {
            word_strs.push(format!("z{i:04}_pad"));
        }
        let words: Vec<&str> = word_strs.iter().map(String::as_str).collect();
        let uni: Vec<u64> = (0..words.len()).map(|i| if i < 2 { 0 } else { 1 }).collect();
        let v1_bytes = build_v1_bytes_for_seen(&words, &uni, &[(0, 1, &[(2, 1)])]);
        let v2_bytes = lm_v2_bytes(&words, &uni, &[(0, 1, &[(2, 1)])]);

        let dir = std::env::temp_dir().join(format!("shanjie-vocab-fence-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("v1.sjlm");
        let p2 = dir.join("v2.sjlm");
        std::fs::write(&p1, &v1_bytes).unwrap();
        std::fs::write(&p2, &v2_bytes).unwrap();

        let lm1 = Lm::load_opts_mode(&p1, false, false, &[], AssetMode::MemoryFirst).unwrap();
        let lm1_spd = Lm::load_opts_mode(&p1, false, false, &[], AssetMode::SpeedFirst).unwrap();
        let lm1_mem = Lm::parse(&v1_bytes).unwrap();
        let lm2 = Lm::load_opts_mode(&p2, false, false, &[], AssetMode::MemoryFirst).unwrap();
        let lm2_spd = Lm::load_opts_mode(&p2, false, false, &[], AssetMode::SpeedFirst).unwrap();
        let lm2_mem = Lm::parse(&v2_bytes).unwrap();

        assert!(lm1.own_fence_heap_bytes() > 0);
        assert!(lm2.own_fence_heap_bytes() > 0);
        assert_eq!(lm1_spd.own_fence_heap_bytes(), 0);
        assert_eq!(lm1_mem.own_fence_heap_bytes(), 0);
        assert_eq!(lm2_spd.own_fence_heap_bytes(), 0);
        assert_eq!(lm2_mem.own_fence_heap_bytes(), 0);

        // Full parity across all words + sentinels + misses.
        for (i, w) in words.iter().enumerate() {
            assert_eq!(lm1.word_id(w), Some(i as u32), "V1 word_id({i})");
            assert_eq!(lm2.word_id(w), Some(i as u32), "V2 word_id({i})");
        }
        for miss in ["", "0000", "a0500_pae", "mmmm", &"m".repeat(9501), "zzzz"] {
            assert_eq!(lm1.word_id(miss), None, "V1 miss {miss:?}");
            assert_eq!(lm2.word_id(miss), None, "V2 miss {miss:?}");
        }

        // Lock-budget assertions on V2 (voff in BlockFile!).
        let LmLayout::V2 { voff_off, vocab_off, vocab_bytes, vocab_fence, .. } = &lm2.layout else {
            panic!("expected V2");
        };
        let vf = vocab_fence.as_ref().unwrap();
        let v_end = vocab_off + vocab_bytes;

        let mut checked_1p = 0usize;
        let mut checked_2p = 0usize;
        let mut checked_straddle = 0usize;
        for (i, w) in words.iter().enumerate().skip(2) {
            let (s, len) = lm2.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, i);
            let e = s + len;
            let p_s = s >> 12;
            let p_e = (e.saturating_sub(1)) >> 12;
            let is_straddle = p_s != p_e && e <= v_end;
            let narrowed = vf.narrow(2, lm2.v, w.as_bytes());
            if narrowed.is_ok() {
                // Fence hit -> 0 locks!
                let (h0, m0) = crate::block_cache::stats();
                assert_eq!(lm2.word_id(w), Some(i as u32));
                let (h1, m1) = crate::block_cache::stats();
                assert_eq!((h1 - h0) + (m1 - m0), 0);
                continue;
            }
            let Err((lo, hi, _)) = narrowed else { unreachable!() };
            let vp0 = (voff_off + 4 * lo) >> 12;
            let vp1 = (voff_off + 4 * (hi + 1) - 1) >> 12;

            let (h0, m0) = crate::block_cache::stats();
            assert_eq!(lm2.word_id(w), Some(i as u32));
            let (h1, m1) = crate::block_cache::stats();
            let locks = (h1 - h0) + (m1 - m0);

            if is_straddle {
                assert!(locks <= 4, "straddle word {i} locks={locks} > 4");
                checked_straddle += 1;
            } else if vp0 == vp1 {
                assert!(locks <= 2, "single-page voff word {i} ({w:?}) s={s} e={e} p_s={p_s} lo={lo} hi={hi} locks={locks} > 2");
                checked_1p += 1;
            } else if vp1 == vp0 + 1 {
                assert!(locks <= 3, "two-page voff word {i} ({w:?}) s={s} e={e} p_s={p_s} voff_off={voff_off} lo={lo} hi={hi} vp0={vp0} vp1={vp1} locks={locks} > 3");
                checked_2p += 1;
            }
        }
        // Also check super-long word lookup directly: <= 4 locks (actually 0 or 3-4).
        let (h0, m0) = crate::block_cache::stats();
        assert_eq!(lm2.word_id(&super_long), Some(1202));
        let (h1, m1) = crate::block_cache::stats();
        assert!((h1 - h0) + (m1 - m0) <= 4);

        println!("vocab_fence V2 lock checks: 1p={checked_1p}, 2p={checked_2p}, straddle={checked_straddle}");
        assert!(checked_1p > 0, "expected >= 1 single-page voff word tested");
        assert!(checked_straddle > 0, "expected >= 1 straddling word tested");

        // Also test a word cluster whose voff explicitly straddles a 4 KiB page boundary (1024-entry mark).
        let mut big_words = vec!["<s>".to_string(), "</s>".to_string()];
        // Put 2500 tiny 2-byte words ("a000".."a2499" -> 4 bytes each => 1024 words = 4096 B, spanning voff page boundary!).
        for i in 0..1050 {
            big_words.push(format!("{i:04}"));
        }
        let bw: Vec<&str> = big_words.iter().map(String::as_str).collect();
        let bu: Vec<u64> = (0..bw.len()).map(|i| if i < 2 { 0 } else { 1 }).collect();
        let b2 = lm_v2_bytes(&bw, &bu, &[(0, 1, &[(2, 1)])]);
        let pb2 = dir.join("v2_2pvoff.sjlm");
        std::fs::write(&pb2, &b2).unwrap();
        let lmb2 = Lm::load_opts_mode(&pb2, false, false, &[], AssetMode::MemoryFirst).unwrap();
        if let LmLayout::V2 { voff_off, vocab_off, vocab_bytes, vocab_fence, .. } = &lmb2.layout {
            let vf = vocab_fence.as_ref().unwrap();
            let mut seen_2p = 0usize;
            for (i, w) in bw.iter().enumerate().skip(2) {
                if let Err((lo, hi, _)) = vf.narrow(2, lmb2.v, w.as_bytes()) {
                    let vp0 = (voff_off + 4 * lo) >> 12;
                    let vp1 = (voff_off + 4 * (hi + 1) - 1) >> 12;
                    let (s, len) = lmb2.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, i);
                    let is_straddle = (s >> 12) != ((s + len - 1) >> 12);
                    if vp1 == vp0 + 1 && !is_straddle {
                        let (h0, m0) = crate::block_cache::stats();
                        assert_eq!(lmb2.word_id(w), Some(i as u32));
                        let (h1, m1) = crate::block_cache::stats();
                        assert!((h1 - h0) + (m1 - m0) <= 3, "2p voff word {i} locks={}", (h1 - h0) + (m1 - m0));
                        seen_2p += 1;
                    }
                }
            }
            println!("vocab_fence V2 explicit 2p voff words checked: {seen_2p}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shipped_assets_fence_heap_budget_and_lookup_drop() {
        let data_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data");
        let lm_path = data_dir.join("lm/bigram.sjlm");
        if !lm_path.exists() {
            println!("skipping shipped_assets_fence_heap_budget_and_lookup_drop: no data/lm/bigram.sjlm");
            return;
        }
        if std::env::var_os("SHANJIE_FENCE_BUDGET_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "lm::tests::shipped_assets_fence_heap_budget_and_lookup_drop",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("SHANJIE_FENCE_BUDGET_CHILD", "1")
                .output()
                .expect("spawn isolated fence budget child");
            assert!(
                out.status.success(),
                "isolated fence budget child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        // Load bigram + unified trigram table (+ colloquial LM when present) in MemoryFirst and SpeedFirst.
        let lm_mem = Lm::load_opts_mode(&lm_path, true, true, &[Profile::Chat, Profile::Formal], AssetMode::MemoryFirst).unwrap();
        let lm_spd = Lm::load_opts_mode(&lm_path, true, true, &[Profile::Chat, Profile::Formal], AssetMode::SpeedFirst).unwrap();
        let colloq_path = data_dir.join("lm/colloquial.sjlm");
        let colloq_mem = colloq_path.is_file().then(|| Lm::load_opts_mode(&colloq_path, false, false, &[], AssetMode::MemoryFirst).unwrap());
        let colloq_spd = colloq_path.is_file().then(|| Lm::load_opts_mode(&colloq_path, false, false, &[], AssetMode::SpeedFirst).unwrap());

        // Build lexicon-core.sjlx & predidx-core.sjpi in temp dir to measure ALL shipped assets.
        let tmp = std::env::temp_dir().join(format!("shanjie-fence-budget-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let lex_dir = data_dir.join("lexicon");
        let sjlx_bytes = crate::lexbin::build_image(&lex_dir).expect("lexbin build_image");
        let sjlx_path = tmp.join(crate::engine::LEXICON_BIN_FILE);
        std::fs::write(&sjlx_path, &sjlx_bytes).unwrap();
        let core_mem = std::sync::Arc::new(
            crate::lexbin::open(&sjlx_path, &lex_dir, true, crate::tone3::neutral_delta(), false, AssetMode::MemoryFirst).unwrap(),
        );
        let core_spd = std::sync::Arc::new(
            crate::lexbin::open(&sjlx_path, &lex_dir, true, crate::tone3::neutral_delta(), false, AssetMode::SpeedFirst).unwrap(),
        );
        let digits_mem = crate::digits::DigitTable::of_core(core_mem.clone()).expect("digits mem");
        let digits_spd = crate::digits::DigitTable::of_core(core_spd.clone()).expect("digits spd");
        let digits_txt = crate::digits::DigitTable::parse(&std::fs::read_to_string(lex_dir.join("digits.tsv")).unwrap()).expect("digits txt");
        assert!(digits_mem.same_as(&digits_txt).is_ok());

        let b_lm = lm_mem.own_fence_heap_bytes();
        let b_tri = lm_mem.fence_heap_bytes() - b_lm;
        let b_colloq = colloq_mem.as_ref().map_or(0, Lm::fence_heap_bytes);
        let b_digits = digits_mem.fence_heap_bytes();
        let total = b_lm + b_tri + b_colloq + b_digits;
        println!(
            "shipped fence heap bytes: bigram={b_lm} tri={b_tri} colloq={b_colloq} digits={b_digits} TOTAL={total} ({:.3} MiB)",
            total as f64 / 1_048_576.0
        );
        assert!(total > 0 && total <= 681_574, "total fence heap {total} exceeds 0.65 MiB (681574 B) budget");

        // SpeedFirst and memory-built tables MUST allocate 0 fence bytes.
        let spd_total = lm_spd.fence_heap_bytes()
            + colloq_spd.as_ref().map_or(0, Lm::fence_heap_bytes)
            + digits_spd.fence_heap_bytes();
        assert_eq!(spd_total, 0, "SpeedFirst must allocate 0 fence bytes, got {spd_total}");
        assert_eq!(digits_txt.fence_heap_bytes(), 0, "DigitTable::parse must allocate 0 fence bytes");

        // Verify significant BlockCache lock reduction (>= 30%) comparing fenced vs unfenced lookups
        // in this isolated single-threaded child after purge_all().
        let probes = [
            "今天", "天氣", "真的", "很好", "我們", "一起", "去", "台大", "附近", "吃飯",
            "程式", "設計", "電腦", "系統", "時間", "問題", "因為", "所以", "可以", "沒有",
            "台灣", "台北", "新聞", "工作", "生活", "學習", "朋友", "喜歡", "希望", "知道",
        ];
        // Collect word ids for valid bigram/trigram probes.
        let wids: Vec<u32> = probes.iter().filter_map(|w| lm_mem.word_id(w)).collect();
        assert!(wids.len() >= 20);

        // Unfenced baseline vs Fenced: hoist ctx_of out so we measure word_id + overflow + ctx_id + edge lookups cleanly
        // across both V1 (`SJLM0001`) and V2 (`SJLM0002`) shipped models!
        let ctxs: Vec<Ctx> = wids.iter().map(|&id| lm_mem.ctx_of(Some(id))).collect();
        let measure_arm = |fenced: bool| -> (u64, u64, u64, u64) {
            crate::block_cache::purge_all();
            let (h0, m0) = crate::block_cache::stats();
            for w in &probes {
                if fenced {
                    let _ = lm_mem.word_id(w);
                } else {
                    let wb = w.as_bytes();
                    let (mut lo, mut hi) = (2usize, lm_mem.v);
                    match &lm_mem.layout {
                        LmLayout::V1 { voff, .. } => {
                            while lo < hi {
                                let mid = lo + (hi - lo) / 2;
                                let (v0, v1) = voff.get_pair(mid);
                                let s = v0 as usize + 2;
                                let l = v1 as usize - s;
                                match lm_mem.raw.cmp_bytes_at(s, l, wb) {
                                    std::cmp::Ordering::Less => lo = mid + 1,
                                    std::cmp::Ordering::Greater => hi = mid,
                                    std::cmp::Ordering::Equal => break,
                                }
                            }
                        }
                        LmLayout::V2 { voff_off, vocab_off, vocab_bytes, .. } => {
                            while lo < hi {
                                let mid = lo + (hi - lo) / 2;
                                let (s, l) = lm_mem.v2_word_span(*voff_off, *vocab_off, *vocab_bytes, mid);
                                match lm_mem.raw.cmp_bytes_at(s, l, wb) {
                                    std::cmp::Ordering::Less => lo = mid + 1,
                                    std::cmp::Ordering::Greater => hi = mid,
                                    std::cmp::Ordering::Equal => break,
                                }
                            }
                        }
                    }
                }
            }
            let (h1, m1) = crate::block_cache::stats();
            let l_word = (h1 - h0) + (m1 - m0);
            for &id in &wids {
                match &lm_mem.layout {
                    LmLayout::V1 { ctx_id_off, ctx_id_fence, .. } => {
                        if fenced {
                            let _ = lm_mem.raw.binary_search_u32_fenced(*ctx_id_off, lm_mem.c, id, ctx_id_fence.as_ref());
                        } else {
                            let _ = lm_mem.raw.binary_search_u32_le(*ctx_id_off, lm_mem.c, id);
                        }
                    }
                    LmLayout::V2 { tot_ov_idx_off, n_ov_tot, tot_ov_fence, hi_idx_off, n_hi_back, hi_idx_fence, .. } => {
                        if fenced {
                            let _ = lm_mem.raw.binary_search_u32_fenced(*tot_ov_idx_off, *n_ov_tot, id, tot_ov_fence.as_ref());
                            let _ = lm_mem.raw.binary_search_u32_fenced(*hi_idx_off, *n_hi_back, id, hi_idx_fence.as_ref());
                        } else {
                            let _ = lm_mem.raw.binary_search_u32_le(*tot_ov_idx_off, *n_ov_tot, id);
                            let _ = lm_mem.raw.binary_search_u32_le(*hi_idx_off, *n_hi_back, id);
                        }
                    }
                }
            }
            let (h2, m2) = crate::block_cache::stats();
            let l_ov = (h2 - h1) + (m2 - m1);
            for ctx in &ctxs {
                if ctx.lo < ctx.hi {
                    match &lm_mem.layout {
                        LmLayout::V1 { nxt_off, nxt_fence, .. } => {
                            for &id2 in &wids {
                                if fenced {
                                    let _ = lm_mem.raw.binary_search_u32_subrange_fenced(*nxt_off, ctx.lo, ctx.hi, id2, nxt_fence.as_ref());
                                } else {
                                    let _ = lm_mem.raw.binary_search_u32_le(*nxt_off + 4 * ctx.lo, ctx.hi - ctx.lo, id2);
                                }
                            }
                        }
                        LmLayout::V2 { edges_off, edges_fence, .. } => {
                            for &id2 in &wids {
                                if fenced {
                                    let _ = lm_mem.raw.binary_search_u32_low24_subrange_fenced(*edges_off, ctx.lo, ctx.hi, id2, edges_fence.as_ref());
                                } else {
                                    let _ = lm_mem.raw.binary_search_u32_low24_le(*edges_off + 4 * ctx.lo, ctx.hi - ctx.lo, id2);
                                }
                            }
                        }
                    }
                }
            }
            let (h3, m3) = crate::block_cache::stats();
            let l_edge = (h3 - h2) + (m3 - m2);
            (l_word, l_ov, l_edge, l_word + l_ov + l_edge)
        };
        let (uw, uo, ue, unfenced_locks) = measure_arm(false);
        let (fw, fo, fe, fenced_locks) = measure_arm(true);
        println!("shipped lookup locks breakdown:");
        println!("  unfenced: word={uw} ov={uo} edge={ue} total={unfenced_locks}");
        println!("  fenced:   word={fw} ov={fo} edge={fe} total={fenced_locks}");
        let drop_pct = (1.0 - fenced_locks as f64 / unfenced_locks as f64) * 100.0;
        println!("shipped lookup locks: fenced={fenced_locks} vs unfenced={unfenced_locks} ({drop_pct:.1}% drop)");
        assert!(
            fenced_locks * 10 <= unfenced_locks * 7,
            "fenced locks ({fenced_locks}) must drop >= 30% vs unfenced ({unfenced_locks})"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Never below the logarithm, over all exponents, and close to it; an infinite probability has no finite bound.
    #[test]
    fn log10_most_is_a_bound() {
        let mut x = f64::MIN_POSITIVE;
        while x.is_finite() {
            for y in [x, x * 1.2, x * std::f64::consts::LOG2_E, x * 1.99] {
                let (most, exact) = (log10_most(y), y.log10());
                assert!(!y.is_finite() || (most >= exact && most - exact < 0.0261), "{y:e}: {most} for {exact}");
            }
            x *= 2.0;
        }
        assert_eq!(log10_most(f64::INFINITY), f64::INFINITY);
        assert!(log10_most(f64::MAX) >= f64::MAX.log10());
    }
}
