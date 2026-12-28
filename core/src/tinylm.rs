//! S7c-1: the small character language model (S7a) in Rust: the SJTL0001 to SJTL0007 loader, the forward
//! pass, LL and `pick` (docs/spec/semantic-rerank.md §3; SJTL0002, the per-profile delta, is
//! docs/spec/semantic-rerank.md §2.1; SJTL0003, a conservative and an aggressive (alpha, tau, delta) per profile beside
//! the standard one, is docs/spec/semantic-rerank.md §2.1; SJTL0004, the SHA-256 of the Kneser-Ney side file the
//! parameters were tuned with, is docs/spec/models.md §3.5, §8.1; SJTL0005, the declared left-context length, is
//! docs/spec/semantic-rerank.md §5.2; SJTL0006 adds `[SEP]` boundary keys; SJTL0007 adds `[EOS]` with `flags = 3`).
//! S7c-2a (docs/spec/semantic-rerank.md §6) reaches it from the engine's rerank
//! jobs and the C ABI, so the loader is hardened for in-process use (docs/spec/semantic-rerank.md §2.2): a size cap, a regular-file check, header
//! bounds and finite restored weights.
//!
//! The model is `tinylm.NumpyLM` of tools/lib/tinylm.py in f32 (pre-LN decoder, tied embedding, learned positions, GELU tanh,
//! causal attention); `ll_many` is `tinylm.ll_many`. The file is written only by tools/lib/export_sjtl.py, whose
//! docstring is the format (and the tensor order, which `parse` repeats).
//! R2: errors carry a kind only, never text.
#![deny(unsafe_op_in_unsafe_fn)]

use crate::colloquial::{self, Colloquial};
use crate::learn::{context_key, is_han, last_chars, SENTINEL};
use crate::lm::{Lm, Profile, SinitLayer, EPS_SINIT_COARSE, EPS_SINIT_FINE, EPS_SINIT_MID};
use crate::mmap::{MapError, TempMapped};
use crate::ManualSet;
use std::fmt;
use std::path::Path;

mod rerank_tree;

const MAGIC: &[u8; 8] = b"SJTL0001";
const HEADER: usize = 100;
const VERSION: u32 = 1;
/// S7c-2c: version 2 is version 1's 100 header bytes (magic and version field changed) plus the chat and formal delta (f64).
const MAGIC_V2: &[u8; 8] = b"SJTL0002";
const HEADER_V2: usize = 116;
const VERSION_V2: u32 = 2;
/// Rerank strength: version 3 is version 2's 116 header bytes (magic and version field changed) plus four (alpha, tau, delta)
/// f64 triples: chat conservative at 116, chat aggressive at 140, formal conservative at 164, formal aggressive at 188.
const MAGIC_V3: &[u8; 8] = b"SJTL0003";
const HEADER_V3: usize = 212;
const VERSION_V3: u32 = 3;
/// docs/spec/models.md §3.5, §8.1: version 4 is version 3's 212 header bytes (magic and version field changed) plus, at 212, the 32-byte
/// SHA-256 of the Kneser-Ney side file (kn.sjkn) alpha, tau and delta were tuned with; all zero = tuned without one. Versions
/// 1 to 3 count as all zero.
const MAGIC_V4: &[u8; 8] = b"SJTL0004";
const HEADER_V4: usize = 244;
const VERSION_V4: u32 = 4;
/// docs/spec/semantic-rerank.md §5.2: version 5 is version 4's 244 header bytes (magic and version field changed) plus, at 244, a u32: the
/// left-context length L in characters the model was trained to read, 1 <= L <= ctx - 2 (out of range: the file is refused).
/// Versions 1 to 4 declare none.
const MAGIC_V5: &[u8; 8] = b"SJTL0005";
const HEADER_V5: usize = 248;
const VERSION_V5: u32 = 5;
/// docs/spec/semantic-rerank.md §2.1, §5.2: version 6 is version 5's 248 header bytes (magic and version field changed) plus, at 248, a u32 of
/// format flags (bit 0: the boundary format; every other bit must be 0) and, at 252, a u32 policy-key threshold K (Han characters,
/// 1 <= K <= ctx - 2 with bit 0 set, else 0). With bit 0 the vocabulary is V - 4 characters, then [SEP] as id V - 1 (not in the code point list).
const MAGIC_V6: &[u8; 8] = b"SJTL0006";
const HEADER_V6: usize = 256;
const VERSION_V6: u32 = 6;
/// docs/spec/semantic-rerank.md §2.1, §3.2, §5.2: version 7 shares version 6's 256-byte header layout with magic `SJTL0007`,
/// version 7, and requires `flags == FLAG_SEP | FLAG_EOS` (3) with `1 <= K <= ctx - 2`. The vocabulary holds `V - 5` characters,
/// followed by `[SEP]` at id `V - 2` and `[EOS]` at id `V - 1` (neither in the code point list).
const MAGIC_V7: &[u8; 8] = b"SJTL0007";
const HEADER_V7: usize = 256;
const VERSION_V7: u32 = 7;
const FLAG_SEP: u32 = 1;
const FLAG_EOS: u32 = 2;
/// The boundary of a key string (`TinyLm::key_for_len`): U+0000 stands for [SEP]; every other non-Han character is merged into it first.
const SEP_CHAR: char = '\0';
/// docs/spec/semantic-rerank.md §2.1: a guard on delta, far above the S7e grid (at most 4).
const MAX_DELTA: f64 = 1000.0;
const PAD: u32 = 0;
const UNK: u32 = 1;
const BOS: u32 = 2;
/// Candidates per forward pass (right-padded with PAD; the causal mask keeps the padding out of the real positions).
pub const BATCH: usize = 8;
/// docs/spec/prediction.md §3.3 step 8: the prediction row keys a start with at most this many characters of the text before it (`key_for_pred`);
/// past it the front is cut by whole `PRED_KEY_STEP`s, so the key keeps its first character for `PRED_KEY_STEP` keys and the row's prefix cache
/// (`PredCache::toks`) stays valid while the text grows.
pub const PRED_KEY_MAX: usize = 55;
/// The step `key_for_pred` cuts the front of a long text by (`PRED_KEY_MAX`).
pub const PRED_KEY_STEP: usize = 16;
/// `shared_prefix_ll`'s fallback to `ll_batch` runs this many sequences or fewer as one batch: the prediction row's 9 items
/// (`engine::PREDICT_MAX`, docs/spec/prediction.md §3.3 step 8) in one pass instead of 8 + 1.
const ONE_PASS_MAX: usize = 9;
/// How many n-best candidates the model reranks (S7a: the first 8).
pub const TOPK: usize = 8;
/// docs/spec/semantic-rerank.md §2.2: the largest `.sjtl` `load` reads. The shipped M model in int8 is about 15 MB.
pub const MAX_FILE: u64 = 64 << 20;
// docs/spec/semantic-rerank.md §2.2: header bounds of the shipped model's order of magnitude, so that the forward pass's allocations are
// bounded too. The M model (S7c-1, docs/spec/semantic-rerank.md) is V 9,717 (9,714 characters + PAD, UNK, BOS), ctx 64, d 384, 6 layers.
const MAX_V: usize = 65_536;
const MAX_CTX: usize = 1_024;
const MAX_D: usize = 2_048;
const MAX_LAYERS: usize = 64;
const LN10: f64 = std::f64::consts::LN_10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TinyLmError {
    Io,
    Format,
    /// The candidate alone does not fit the context (`ctx - 1` characters after [BOS]).
    TooLong,
    /// `load_paired`: the file was tuned with another n-gram model (its recorded SHA-256 differs).
    OtherNgram,
    /// `load_paired`: the Kneser-Ney side file of the n-gram model is not the one the file was tuned with (docs/spec/models.md §3.5, §8.1).
    KneserNey(KnPairing),
}

/// Which way the Kneser-Ney side file and the `.sjtl` disagree (docs/spec/models.md §3.5, §8.1: each needs another remedy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnPairing {
    /// The side file is loaded, but the `.sjtl` was tuned without one (all-zero hash, or a version 1 to 3 file).
    TunedWithout,
    /// The side file is loaded, and the `.sjtl` was tuned with a different one.
    OtherSideFile,
    /// The side file is not loaded, but the `.sjtl` was tuned with one.
    TunedWith,
}

impl fmt::Display for TinyLmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TinyLmError::Io => "cannot read tiny language model file (.sjtl)",
            TinyLmError::Format => "bad tiny language model file (.sjtl)",
            TinyLmError::TooLong => "candidate does not fit the context of the tiny language model (.sjtl)",
            TinyLmError::OtherNgram => "this .sjtl was tuned with another n-gram model (SHA-256 differs)",
            TinyLmError::KneserNey(KnPairing::TunedWithout) => "the Kneser-Ney side file (kn.sjkn) is loaded, but this .sjtl was tuned without one",
            TinyLmError::KneserNey(KnPairing::OtherSideFile) => {
                "this .sjtl was tuned with another Kneser-Ney side file (the SHA-256 of kn.sjkn differs)"
            }
            TinyLmError::KneserNey(KnPairing::TunedWith) => "this .sjtl was tuned with a Kneser-Ney side file (kn.sjkn), but none is loaded",
        })
    }
}
impl std::error::Error for TinyLmError {}

/// Which of a profile's (alpha, tau, delta) the rerank uses (docs/spec/semantic-rerank.md §7). The codes are the C
/// ABI's (`shanjie_engine_set_rerank_level`); a version 1 or 2 file has only the standard one and gives it for every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerankLevel {
    Conservative = 0,
    Standard = 1,
    Aggressive = 2,
}

impl RerankLevel {
    pub fn from_code(code: u32) -> Option<RerankLevel> {
        match code {
            0 => Some(RerankLevel::Conservative),
            1 => Some(RerankLevel::Standard),
            2 => Some(RerankLevel::Aggressive),
            _ => None,
        }
    }
}

/// The one check of every (alpha, tau, delta) in the header (docs/spec/semantic-rerank.md §10): alpha finite (a NaN alpha would pick
/// nothing sensible), tau not NaN (it may be infinite: no threshold), delta in [0, `MAX_DELTA`] (the range test also rejects NaN,
/// the infinities and negatives; -0.0 passes and compares as 0 in `pick`).
fn valid_params((alpha, tau, delta): (f64, f64, f64)) -> bool {
    alpha.is_finite() && !tau.is_nan() && (0.0..=MAX_DELTA).contains(&delta)
}

/// How the matrix products and the tanh / exp vectors are computed. `Plain` is the portable path; `Accelerate` is the one used on Apple
/// platforms (macOS ships; iOS is cross-compiled and tested in the simulator; Accelerate has the same calls there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Plain,
    #[cfg(target_vendor = "apple")]
    Accelerate,
}

impl Backend {
    #[cfg(target_vendor = "apple")]
    pub const DEFAULT: Backend = Backend::Accelerate;
    #[cfg(not(target_vendor = "apple"))]
    pub const DEFAULT: Backend = Backend::Plain;
}

/// Which logits matrix-multiply backend a loaded [`TinyLm`] uses (ITEM-E §3.6, §3.7 F8).
/// Decided once at model construction and immutable for the lifetime of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogitsBackend {
    Sme,
    RouteA,
    Plain,
}

impl LogitsBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            LogitsBackend::Sme => "sme",
            LogitsBackend::RouteA => "route-a",
            LogitsBackend::Plain => "plain",
        }
    }
}

/// ITEM-E §3.7 F9(a)(b): non-shipping acceptance feature forcing Apple logits onto Route A.
/// Refuses release builds (`SHANJIE_RELEASE_BUILD`) at compile time and exports a non-strippable
/// marker symbol checked by `scripts/check-app.sh`.
#[cfg(feature = "tinylm-force-route-a")]
const _: () = assert!(option_env!("SHANJIE_RELEASE_BUILD").is_none());

#[cfg(feature = "tinylm-force-route-a")]
#[no_mangle]
#[used]
static SHANJIE_FORCE_ROUTE_A: u8 = 1;

fn default_logits_backend() -> LogitsBackend {
    #[cfg(feature = "tinylm-force-route-a")]
    {
        // Volatile read prevents `ld64 -dead_strip` from dropping `SHANJIE_FORCE_ROUTE_A` in staticlib.
        // SAFETY: `SHANJIE_FORCE_ROUTE_A` is a valid immutable static `u8`.
        let forced = unsafe { std::ptr::read_volatile(&SHANJIE_FORCE_ROUTE_A) };
        debug_assert_eq!(forced, 1);
        #[cfg(target_vendor = "apple")]
        {
            return LogitsBackend::RouteA;
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            return LogitsBackend::Plain;
        }
    }
    #[cfg(not(feature = "tinylm-force-route-a"))]
    {
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            if tinylm_sme::sme_available() {
                LogitsBackend::Sme
            } else {
                LogitsBackend::RouteA
            }
        }
        #[cfg(all(target_vendor = "apple", not(all(target_arch = "aarch64", target_os = "macos"))))]
        {
            LogitsBackend::RouteA
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            LogitsBackend::Plain
        }
    }
}

#[cfg(target_vendor = "apple")]
#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    fn cblas_sgemm(
        order: i32, ta: i32, tb: i32, m: i32, n: i32, k: i32, alpha: f32, a: *const f32, lda: i32, b: *const f32, ldb: i32, beta: f32,
        c: *mut f32, ldc: i32,
    );
    fn vvtanhf(y: *mut f32, x: *const f32, n: *const i32);
    fn vvexpf(y: *mut f32, x: *const f32, n: *const i32);
}

/// ITEM-E §3.8: block catchable asynchronous POSIX signals around the lowest-level Apple
/// Streaming-SVE/SME and Accelerate/vForce foreign calls so XNU `sigreturn` cannot silently
/// zero bits 128..511 of `Z0–Z31` (observed on macOS 27.0 / `xnu-13432.1.9`).
///
/// The RAII `MaskGuard` stays private inside this module so callers structurally cannot
/// `mem::forget` it or hold it across calls. Entry uses `pthread_sigmask(SIG_BLOCK, &set, &old)`
/// and restores via `SIG_SETMASK` (never `SIG_UNBLOCK`, which would unmask signals XNU blocks
/// on GCD workqueue threads).
#[cfg(target_vendor = "apple")]
mod sigmask {
    type SigSet = u32;

    // Darwin `<sys/signal.h>` constants (distinct from Linux values 0/1/2).
    const SIG_BLOCK: i32 = 1;
    const SIG_SETMASK: i32 = 3;

    const SIGILL: u32 = 4;
    const SIGTRAP: u32 = 5;
    const SIGEMT: u32 = 7;
    const SIGFPE: u32 = 8;
    const SIGBUS: u32 = 10;
    const SIGSEGV: u32 = 11;
    const SIGSYS: u32 = 12;

    const fn sig_bit(sig: u32) -> SigSet {
        1u32 << (sig - 1)
    }

    /// All 32 Darwin signals minus the 7 synchronous per-thread fault signals.
    /// `SIGKILL` and `SIGSTOP` remain in the set and are ignored by XNU; `SIGABRT`,
    /// `SIGPIPE`, `SIGPROF`, `SIGALRM`, `SIGVTALRM`, `SIGXCPU` remain blocked for the
    /// duration of the wrapped foreign call.
    const ASYNC_BLOCK_MASK: SigSet = u32::MAX
        & !(sig_bit(SIGILL)
            | sig_bit(SIGTRAP)
            | sig_bit(SIGEMT)
            | sig_bit(SIGFPE)
            | sig_bit(SIGBUS)
            | sig_bit(SIGSEGV)
            | sig_bit(SIGSYS));

    extern "C" {
        fn pthread_sigmask(how: i32, set: *const SigSet, oset: *mut SigSet) -> i32;
    }

    struct MaskGuard {
        old: SigSet,
    }

    impl Drop for MaskGuard {
        fn drop(&mut self) {
            // SAFETY: `SIG_SETMASK` (3) is valid on Darwin; `&self.old` is the initialized
            // `sigset_t` captured on entry. Never panic in `Drop` (skip `debug_assert_eq!` during unwind).
            let rc = unsafe { pthread_sigmask(SIG_SETMASK, &self.old, std::ptr::null_mut()) };
            if !std::thread::panicking() {
                debug_assert_eq!(rc, 0, "pthread_sigmask(SIG_SETMASK) failed with {rc}");
            }
        }
    }

    #[cfg(test)]
    std::thread_local! {
        static CALL_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static MASK_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg(test)]
    pub(super) fn call_count() -> usize {
        CALL_COUNT.with(|c| c.get())
    }

    #[cfg(test)]
    pub(super) struct DisableMaskGuard {
        prev: bool,
    }

    #[cfg(test)]
    impl Drop for DisableMaskGuard {
        fn drop(&mut self) {
            MASK_DISABLED.with(|d| d.set(self.prev));
        }
    }

    /// Test-only (§3.8(c)(d)): temporarily disables signal masking on the calling thread only
    /// (for the vForce unmasked baseline). Does not exist in non-test builds.
    #[cfg(test)]
    pub(super) fn disable_for_current_thread() -> DisableMaskGuard {
        let prev = MASK_DISABLED.with(|d| {
            let p = d.get();
            d.set(true);
            p
        });
        DisableMaskGuard { prev }
    }

    pub(super) fn with_signals_blocked<R>(f: impl FnOnce() -> R) -> R {
        #[cfg(test)]
        {
            CALL_COUNT.with(|c| c.set(c.get() + 1));
            if MASK_DISABLED.with(|d| d.get()) {
                return f();
            }
        }
        let set: SigSet = ASYNC_BLOCK_MASK;
        let mut old: SigSet = 0;
        // SAFETY: `SIG_BLOCK` (1) is valid on Darwin; `set` and `old` are valid `sigset_t` pointers.
        let rc = unsafe { pthread_sigmask(SIG_BLOCK, &set, &mut old) };
        assert!(rc == 0, "pthread_sigmask(SIG_BLOCK) failed with {rc}");
        let guard = MaskGuard { old };
        let out = f();
        drop(guard);
        out
    }
}

#[cfg(target_vendor = "apple")]
use sigmask::with_signals_blocked;

/// ITEM-E §3.8 (rev 6): keep Accelerate `cblas_sgemm` on the calling thread by setting
/// per-thread `BLAS_THREADING_SINGLE_THREADED` around each call and restoring the prior
/// thread-local value on `Drop`. Otherwise Accelerate dispatches large shapes to GCD
/// workqueue helper threads whose signal masks are outside the caller's `with_signals_blocked`.
///
/// Link floor (L1): `BLASGetThreading` / `BLASSetThreading` (`<vecLib/thread_api.h>`,
/// `API_AVAILABLE(macos(15.0), ios(18.0))`) are looked up with `dlsym(RTLD_DEFAULT, ...)`, cached in
/// a `OnceLock`, rather than linked strongly, so `core` still loads on macOS 14, where they do not
/// exist; there the toggle is skipped and `cblas_sgemm` runs with Accelerate's own threading.
/// Accelerate itself is linked by `cblas_sgemm` above and by the app (`macos/Package.swift`).
///
/// Boundary: where the toggle is skipped (before macOS 15 / iOS 18), the guarantee above does not
/// hold: large shapes may run on Accelerate's helper threads, outside the caller's
/// `with_signals_blocked`. On macOS this leaves no SME state uncovered, since every Mac with SME
/// shipped with macOS 15 or later and cannot run an older system (inferred, not measured).
#[cfg(target_vendor = "apple")]
mod blas_single {
    use std::ffi::{c_char, c_void};
    use std::sync::OnceLock;

    // `<vecLib/thread_api.h>` (`enum BLAS_THREADING: unsigned int`).
    #[allow(dead_code)]
    const BLAS_THREADING_MULTI_THREADED: u32 = 0;
    const BLAS_THREADING_SINGLE_THREADED: u32 = 1;

    /// `<dlfcn.h>` on Darwin: `#define RTLD_DEFAULT ((void *) -2)`.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    /// The two calls as `<vecLib/thread_api.h>` declares them.
    struct Api {
        get: unsafe extern "C" fn() -> u32,
        set: unsafe extern "C" fn(u32) -> i32,
    }

    /// `None` before macOS 15 / iOS 18.
    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: both names are NUL-terminated literals; `dlsym` only reads them.
            let get = unsafe { dlsym(RTLD_DEFAULT, c"BLASGetThreading".as_ptr()) };
            // SAFETY: as above.
            let set = unsafe { dlsym(RTLD_DEFAULT, c"BLASSetThreading".as_ptr()) };
            if get.is_null() || set.is_null() {
                return None;
            }
            // SAFETY: non-null addresses of the two functions, whose C signatures are the ones `Api` names.
            Some(unsafe {
                Api {
                    get: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> u32>(get),
                    set: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> i32>(set),
                }
            })
        })
        .as_ref()
    }

    struct BlasSingleGuard {
        set: unsafe extern "C" fn(u32) -> i32,
        prev: u32,
    }

    impl Drop for BlasSingleGuard {
        fn drop(&mut self) {
            // SAFETY: `self.prev` was returned by `BLASGetThreading()` on this thread.
            // Never panic during unwind (L3): skip `debug_assert_eq!` while panicking.
            let rc = unsafe { (self.set)(self.prev) };
            if !std::thread::panicking() {
                debug_assert_eq!(rc, 0, "BLASSetThreading(restore) failed: {rc}");
            }
        }
    }

    #[cfg(test)]
    std::thread_local! {
        static LAST_CALL_SITE_THREADING: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    /// Test-only (§3.8(g)): clears the thread-local observation slot before a `gemm` call.
    #[cfg(test)]
    pub(super) fn clear_call_site_threading() {
        LAST_CALL_SITE_THREADING.with(|slot| slot.set(None));
    }

    /// Test-only (§3.8(g)): records `BLASGetThreading()` from immediately before `cblas_sgemm`
    /// inside the innermost `with_blas_single_threaded` closure.
    #[cfg(test)]
    pub(super) fn record_call_site_threading() {
        let Some(api) = api() else { return };
        // SAFETY: `BLASGetThreading()` reads the calling thread's TLS BLAS threading setting.
        let cur = unsafe { (api.get)() };
        LAST_CALL_SITE_THREADING.with(|slot| slot.set(Some(cur)));
    }

    /// Test-only (§3.8(g)): returns the last `BLASGetThreading()` value observed right before
    /// `cblas_sgemm` on the calling thread.
    #[cfg(test)]
    pub(super) fn last_call_site_threading() -> Option<u32> {
        LAST_CALL_SITE_THREADING.with(|slot| slot.get())
    }

    pub(super) fn with_blas_single_threaded<R>(f: impl FnOnce() -> R) -> R {
        let Some(api) = api() else { return f() };
        // SAFETY: `BLASGetThreading` / `BLASSetThreading` are thread-local Accelerate APIs.
        let prev = unsafe { (api.get)() };
        let rc = unsafe { (api.set)(BLAS_THREADING_SINGLE_THREADED) };
        assert!(rc == 0, "BLASSetThreading(SINGLE) failed: {rc}");
        let guard = BlasSingleGuard { set: api.set, prev };
        let out = f();
        drop(guard);
        out
    }
}

#[cfg(target_vendor = "apple")]
use blas_single::with_blas_single_threaded;

/// The kernels of `Backend::Plain` (docs/spec/semantic-rerank.md §2.4). Every one computes the same numbers, bit for bit:
/// - not transposed: c[i][j] takes a[i][p] * b[p][j] for p = 0, 1, ... in that order, one multiplication and one addition each (no FMA);
/// - transposed: c[i][j] += dot(a[i], b[j]) with `dot` as `scalar::dot` defines it (16 partial sums, a fixed merge order, a scalar tail).
/// The vector kernels only change how many elements one instruction handles, never the order of the operations on one element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kernel {
    // Where the NEON kernel is compiled nothing outside the tests constructs this one (it stays the reference they compare with).
    #[cfg_attr(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")), allow(dead_code))]
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Avx2,
    #[cfg(target_arch = "x86_64")]
    Avx512,
    /// LINUX-VEC-1: aarch64 with NEON in the build's target features, except Windows (no test of this crate runs on aarch64 Windows, so
    /// it stays on the scalar kernel). The condition is the compiler's: a build without NEON does not have this variant.
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
    Neon,
}

/// The kernel this CPU runs, never chosen by the caller or the environment. x86-64: the standard library's runtime detection (cached
/// there). aarch64 (not Windows): NEON whenever the build has it, which is a property of the target and needs no detection.
fn selected_kernel() -> Kernel {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            return Kernel::Avx512;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            return Kernel::Avx2;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
    {
        Kernel::Neon
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows"))))]
    {
        Kernel::Scalar
    }
}

/// The length precondition of every matrix product here, checked in release too: the Accelerate call and the vector kernels' loads
/// rely on it. `checked_mul`, so a product that wraps cannot pass.
fn check_gemm(a: &[f32], b: &[f32], c: &[f32], (m, k, n): (usize, usize, usize)) {
    assert!(
        m.checked_mul(k) == Some(a.len()) && k.checked_mul(n) == Some(b.len()) && m.checked_mul(n) == Some(c.len()),
        "gemm: matrix lengths do not match"
    );
}

/// Maximum rows per `cblas_sgemm` call on non-SME Apple targets (#401): on M1/M1 Pro running
/// macOS 27, Accelerate switches `fc1` (`K = 512, N = 2048, trans_b = false`) floating-point
/// accumulation order between `m <= 16` and `m >= 17` (matching the 16-row micro-kernel boundary
/// previously observed on M1 macOS 26 for `d = 256` `fc1`). Tiling `m > 16` into `<= 16`-row
/// slabs (and padding any 1-row slab to `m = 2`) keeps every non-SME call strictly in `2..=16`.
#[cfg(target_vendor = "apple")]
const NON_SME_MAX_M: usize = 16;

// Structurally guarantees `chunk_m == 1` can occur at most once (on the final tail slab when
// `m % NON_SME_MAX_M == 1`), so a single preallocated 2-row scratch stays zero-initialized in
// its second row without re-zeroing.
#[cfg(target_vendor = "apple")]
const _: () = assert!(NON_SME_MAX_M >= 2);

#[cfg(all(test, target_vendor = "apple"))]
std::thread_local! {
    static FORCE_NON_SME_TILE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only RAII guard (#401): forces `use_non_sme_row_tile()` to return `true` on the calling
/// thread so SME hosts (M4–M6) can exercise the non-SME row-tiling path and assert 0 ULP parity.
/// Restores the prior thread-local value on `Drop`.
#[cfg(all(test, target_vendor = "apple"))]
struct ForceNonSmeTileGuard {
    prev: bool,
}

#[cfg(all(test, target_vendor = "apple"))]
impl ForceNonSmeTileGuard {
    fn enter() -> Self {
        let prev = FORCE_NON_SME_TILE.with(|f| {
            let p = f.get();
            f.set(true);
            p
        });
        Self { prev }
    }
}

#[cfg(all(test, target_vendor = "apple"))]
impl Drop for ForceNonSmeTileGuard {
    fn drop(&mut self) {
        FORCE_NON_SME_TILE.with(|f| f.set(self.prev));
    }
}

#[cfg(target_vendor = "apple")]
fn use_non_sme_row_tile() -> bool {
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        #[cfg(test)]
        if FORCE_NON_SME_TILE.with(|f| f.get()) {
            return true;
        }
        !tinylm_sme::sme_available()
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
    {
        true
    }
}

/// c (m x n) += a (m x k) . b, with b (k x n), or b (n x k) transposed when `trans_b`. All row-major.
/// On Apple (`Backend::Accelerate`), `m == 1` is padded with one zero row to `m = 2` (Route A, ITEM-E §3.6)
/// so Accelerate `cblas_sgemm` never downgrades to `cblas_sgemv` with a different accumulation order; on
/// non-SME Apple targets (`use_non_sme_row_tile()`), `m > NON_SME_MAX_M` is additionally tiled into
/// `<= 16`-row slabs (padding a 1-row tail slab to `m = 2`, #401) while SME Macs (M4–M6) call
/// `cblas_sgemm` untiled for `m >= 2`.
fn gemm(be: Backend, a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
    check_gemm(a, b, c, (m, k, n));
    match be {
        #[cfg(target_vendor = "apple")]
        Backend::Accelerate => sgemm_accelerate(a, b, if trans_b { k } else { n }, c, n, (m, k, n), trans_b),
        Backend::Plain => {
            let ran = gemm_kernel(selected_kernel(), a, b, c, (m, k, n), trans_b);
            assert!(ran, "the selected kernel is one this CPU has");
        }
    }
}

/// The Accelerate body of `gemm` with explicit leading dimensions: row `i` of `c` starts at `c[i * ldc]` and holds `n` outputs, and
/// row `p` of `b` starts at `b[p * ldb]`. `gemm` passes the natural ones (`ldb` = `n`, or `k` when `trans_b`; `ldc` = `n`); `mul_cols`
/// passes a column block of the output (`ldc` = the full width). Callers check the lengths.
#[cfg(target_vendor = "apple")]
fn sgemm_accelerate(a: &[f32], b: &[f32], ldb: usize, c: &mut [f32], ldc: usize, (m, k, n): (usize, usize, usize), trans_b: bool) {
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        for i in 0..m {
            c[i * ldc..i * ldc + n].iter_mut().for_each(|x| *x += 0.0);
        }
        return;
    }
    assert!(m.max(k).max(n).max(ldb).max(ldc) < i32::MAX as usize, "gemm: dimension too large");
    let tile = use_non_sme_row_tile() && m > NON_SME_MAX_M;
    let needs_pad = m == 1 || (tile && m % NON_SME_MAX_M == 1);
    // Allocate 2-row scratch only when a 1-row slab is present, and strictly before
    // entering `with_signals_blocked` / `with_blas_single_threaded`.
    let (mut a_pad, mut c_pad) = if needs_pad {
        (
            vec![0f32; k.checked_mul(2).expect("gemm: a_pad overflow")],
            vec![0f32; n.checked_mul(2).expect("gemm: c_pad overflow")],
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let trans_b_flag = if trans_b { 112 } else { 111 };
    let ldb = ldb as i32;
    // CblasRowMajor 101, CblasNoTrans 111, CblasTrans 112
    with_signals_blocked(|| {
        with_blas_single_threaded(|| {
            if !tile {
                if m == 1 {
                    a_pad[..k].copy_from_slice(a);
                    c_pad[..n].copy_from_slice(&c[..n]);
                    #[cfg(test)]
                    blas_single::record_call_site_threading();
                    // SAFETY: `a_pad` has `2 * k` f32s, `b` holds the `k x n` (or `n x k`) matrix at leading dimension `ldb`,
                    // and `c_pad` has `2 * n` f32s; dimensions fit in `i32` (asserted above).
                    unsafe {
                        cblas_sgemm(
                            101, 111, trans_b_flag, 2, n as i32, k as i32, 1.0, a_pad.as_ptr(), k as i32,
                            b.as_ptr(), ldb, 1.0, c_pad.as_mut_ptr(), n as i32,
                        );
                    }
                    c[..n].copy_from_slice(&c_pad[..n]);
                } else {
                    #[cfg(test)]
                    blas_single::record_call_site_threading();
                    // SAFETY: `a` has `m * k` f32s, `b` holds the matrix at leading dimension `ldb`, and `c` holds `m` rows of
                    // `n` at stride `ldc` (`(m - 1) * ldc + n` f32s, checked by the caller); dimensions fit in `i32`.
                    unsafe {
                        cblas_sgemm(
                            101, 111, trans_b_flag, m as i32, n as i32, k as i32, 1.0, a.as_ptr(), k as i32,
                            b.as_ptr(), ldb, 1.0, c.as_mut_ptr(), ldc as i32,
                        );
                    }
                }
            } else {
                for row in (0..m).step_by(NON_SME_MAX_M) {
                    let chunk_m = (m - row).min(NON_SME_MAX_M);
                    let a_slab = &a[row * k..(row + chunk_m) * k];
                    let c_slab = &mut c[row * ldc..(row + chunk_m - 1) * ldc + n];
                    if chunk_m == 1 {
                        a_pad[..k].copy_from_slice(a_slab);
                        c_pad[..n].copy_from_slice(c_slab);
                        #[cfg(test)]
                        blas_single::record_call_site_threading();
                        // SAFETY: `NON_SME_MAX_M >= 2` guarantees `chunk_m == 1` only occurs on the
                        // final tail slab (`m % NON_SME_MAX_M == 1`), so `needs_pad == true`,
                        // `a_pad` has `2 * k` f32s (`a_pad[k..]` is 0.0), `b` holds the matrix at `ldb`, and
                        // `c_pad` has `2 * n` f32s (`c_pad[n..]` is 0.0); dimensions fit in `i32`.
                        unsafe {
                            cblas_sgemm(
                                101, 111, trans_b_flag, 2, n as i32, k as i32, 1.0, a_pad.as_ptr(), k as i32,
                                b.as_ptr(), ldb, 1.0, c_pad.as_mut_ptr(), n as i32,
                            );
                        }
                        c_slab.copy_from_slice(&c_pad[..n]);
                    } else {
                        #[cfg(test)]
                        blas_single::record_call_site_threading();
                        // SAFETY: `a_slab` has `chunk_m * k` f32s, `b` holds the matrix at `ldb`, and `c_slab` holds
                        // `chunk_m` rows of `n` at stride `ldc`; `2 <= chunk_m <= NON_SME_MAX_M` and all dimensions fit
                        // in `i32` (asserted above).
                        unsafe {
                            cblas_sgemm(
                                101, 111, trans_b_flag, chunk_m as i32, n as i32, k as i32, 1.0,
                                a_slab.as_ptr(), k as i32, b.as_ptr(), ldb, 1.0, c_slab.as_mut_ptr(), ldc as i32,
                            );
                        }
                    }
                }
            }
        });
    });
}

/// Largest f32 block of one weight matrix that `mul` restores at a time on Apple (`WeightScratch::w_f32`), in bytes. Restoring a whole
/// matrix held 4 MiB for the shipped `fc1` (512 x 2048) through every key of typing; a 1 MiB block keeps the peak at the size of the int8
/// read buffer.
#[cfg(target_vendor = "apple")]
const W_F32_BLOCK_BYTES: usize = 1 << 20;

/// Column-block width for `mul_cols`: the whole width when it fits in `W_F32_BLOCK_BYTES`, else the widest block that fits, divides
/// `n` evenly, is a multiple of 16 and is at least 64 columns; when no such width exists, the whole matrix (more than one block's bytes).
/// Shipped `d = 512`: 512 columns for `qkv`, `proj` and `fc1`, 128 for `fc2`.
///
/// A column block is not the same `cblas_sgemm` call as the whole matrix, and Accelerate does not promise the same rounding for it. Observed
/// on the M1 CI runner (no SME): the `d = 768` synthetic model's route A scores differed between its int8 form (blocks of 288, 256 and 64
/// columns) and its f32 twin (whole-matrix products), while main, where both forms made whole-matrix products, passed the same test; that
/// the blocking is the cause is inferred from this, the products themselves were not compared at those widths. The shipped `d = 512` blocks
/// match the whole-matrix product bit for bit on that runner and on SME Macs (`column_blocks_match_the_whole_matrix_bit_for_bit`, which reads
/// whatever model ships). So a split matrix goes through `mul_cols` with the same blocks whether it is int8 or f32, and an unsplit one makes
/// one whole-matrix call in both forms: the two forms of one model make the same calls on every chip, and a new shipped shape is checked
/// against the whole-matrix product by that test.
#[cfg(target_vendor = "apple")]
fn col_block(k: usize, n: usize) -> usize {
    let max = W_F32_BLOCK_BYTES / (k.max(1) * 4);
    if n <= max {
        return n;
    }
    (64..=max).rev().find(|&b| b % 16 == 0 && n % b == 0).unwrap_or(n)
}

/// `c (m x n) += a (m x k) . W` for a `k x n` matrix `W`, one block of columns at a time (`col_block` wide): `fill(col0, cur, block)` writes
/// columns `col0..col0 + cur` of `W` into the `k x cur` block (`w_f32`), which goes to `sgemm_accelerate` with the output's full width as
/// `ldc`. An int8 `W` restores its columns (`restore_cols`), an f32 `W` copies them, so both make the same calls on the same values.
#[cfg(target_vendor = "apple")]
fn mul_cols(a: &[f32], w_f32: &mut ScratchBuf, c: &mut [f32], (m, k, n): (usize, usize, usize), mut fill: impl FnMut(usize, usize, &mut [f32])) {
    assert!(m.checked_mul(k) == Some(a.len()) && m.checked_mul(n) == Some(c.len()), "gemm: matrix lengths do not match");
    if m == 0 || n == 0 {
        return;
    }
    let block = col_block(k, n);
    for col0 in (0..n).step_by(block) {
        let cur = (n - col0).min(block);
        let w = w_f32.ensure_len(mul_checked(k, cur));
        fill(col0, cur, w);
        sgemm_accelerate(a, w, cur, &mut c[col0..], n, (m, k, cur), false);
    }
}

/// Columns `col0..col0 + cur` of an int8 `k x n` matrix (row `p` times `scales[p]`) restored into `out` (`k x cur`).
#[cfg(target_vendor = "apple")]
fn restore_cols(q: &[u8], scales: &[f32], n: usize, col0: usize, cur: usize, out: &mut [f32]) {
    assert!(scales.len().checked_mul(n) == Some(q.len()) && scales.len().checked_mul(cur) == Some(out.len()), "restore: lengths do not match");
    for ((row, o), s) in q.chunks_exact(n).zip(out.chunks_exact_mut(cur)).zip(scales) {
        o.iter_mut().zip(&row[col0..col0 + cur]).for_each(|(o, &x)| *o = x as i8 as f32 * s);
    }
}

/// Columns `col0..col0 + cur` of an f32 `k x n` matrix copied into `out` (`k x cur`).
#[cfg(target_vendor = "apple")]
fn copy_cols(b: &[f32], n: usize, col0: usize, cur: usize, out: &mut [f32]) {
    assert!(b.len() / n.max(1) * cur == out.len(), "copy: lengths do not match");
    for (row, o) in b.chunks_exact(n).zip(out.chunks_exact_mut(cur)) {
        o.copy_from_slice(&row[col0..col0 + cur]);
    }
}

/// `mul_cols` for an int8 `W`.
#[cfg(target_vendor = "apple")]
fn mul_q8_cols(a: &[f32], q: &[u8], scales: &[f32], w_f32: &mut ScratchBuf, c: &mut [f32], (m, k, n): (usize, usize, usize)) {
    assert!(k.checked_mul(n) == Some(q.len()) && scales.len() == k, "gemm: matrix lengths do not match");
    mul_cols(a, w_f32, c, (m, k, n), |col0, cur, out| restore_cols(q, scales, n, col0, cur, out));
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "tinylm_sme.rs"]
mod tinylm_sme;

/// `check_gemm` for a product whose b is int8 rows plus one f32 scale per row (`gemm_q8`): b holds k * n bytes, and the scales are one per
/// row of b as stored, n when transposed (b is n x k), else k. In release too.
fn check_gemm_q8(a: &[f32], bq: &[u8], b_scale: &[f32], c: &[f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
    assert!(
        m.checked_mul(k) == Some(a.len())
            && k.checked_mul(n) == Some(bq.len())
            && m.checked_mul(n) == Some(c.len())
            && b_scale.len() == if trans_b { n } else { k },
        "gemm: matrix lengths do not match"
    );
}

/// Rows of int8 `q` (each `cols` bytes) restored into `out` as f32, row r times `scales[r]`: `(q as i8 as f32) * scale`, the one product the
/// export's dequantization defines (and what the f32 matrices of earlier builds held), computed once per element and never folded into another
/// product (docs/spec/semantic-rerank.md §2.4).
fn restore_rows(q: &[u8], scales: &[f32], cols: usize, out: &mut [f32]) {
    assert!(q.len() == out.len() && cols.checked_mul(scales.len()) == Some(q.len()), "restore: lengths do not match");
    if cols == 0 {
        return;
    }
    for ((row, o), s) in q.chunks_exact(cols).zip(out.chunks_exact_mut(cols)).zip(scales) {
        o.iter_mut().zip(row).for_each(|(o, &x)| *o = x as i8 as f32 * s);
    }
}

/// docs/spec/semantic-rerank.md §2.4: the portable product with an int8 b (the matrices are never expanded whole). A few rows of b at a time are
/// restored (`restore_rows`) into one heap tile of at most 128 KiB (`MAX_D` wide: never on the stack of a 512 KiB worker thread), then every row of a
/// goes through `gemm_kernel` against that tile: not transposed, 4 rows of b (as the vector kernels block them), so each c[i][j] still takes its
/// products with p in order; transposed, `32_768 / k` rows (1 to 32), each c[i][j] one independent dot product. Every element therefore sees the
/// same operations in the same order as the product with the expanded f32 b: the same bits on every kernel. False when this CPU lacks `kernel`.
fn gemm_q8(kernel: Kernel, a: &[f32], bq: &[u8], b_scale: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) -> bool {
    check_gemm_q8(a, bq, b_scale, c, (m, k, n), trans_b);
    if m == 0 {
        return true;
    }
    // (rows of b per tile, length of a row of b, rows of b)
    let (per, len, rows) = if trans_b { ((32_768 / k.max(1)).clamp(1, 32), k, n) } else { (4, n, k) };
    let mut tile = vec![0f32; per * len];
    for r0 in (0..rows).step_by(per) {
        let r1 = (r0 + per).min(rows);
        let t = &mut tile[..(r1 - r0) * len];
        restore_rows(&bq[r0 * len..r1 * len], &b_scale[r0..r1], len, t);
        for i in 0..m {
            let ran = if trans_b {
                gemm_kernel(kernel, &a[i * k..][..k], t, &mut c[i * n + r0..i * n + r1], (1, k, r1 - r0), true)
            } else {
                gemm_kernel(kernel, &a[i * k + r0..i * k + r1], t, &mut c[i * n..][..n], (1, r1 - r0, n), false)
            };
            if !ran {
                return false;
            }
        }
    }
    true
}

/// docs/spec/semantic-rerank.md §2.4 (LINUX-MT-2): the not-transposed `gemm_q8` split by rows over a resident pool of 3 worker threads.
/// The first three segments take `m / 4` rows each, the last takes the rest and runs on the calling thread; below 16 rows (or with an
/// empty segment) the product runs on the calling thread alone. Every segment is the unchanged single-thread `gemm_q8` on its own rows of
/// `a` and `c`; `c[i][j]` of the not-transposed product depends only on row i of `a` and the whole of `b`, so the split changes no bit.
///
/// Off unless a shell turns it on: the pool exists only after `get_or_build` (an engine set to 4 threads over the C ABI, or the evaluation
/// CLI's `--rerank-threads 4`), and a product goes to it only inside `scope(Some(pool), ..)` on the calling thread (a rerank job made by
/// such an engine, or a decoding thread of that CLI run). Worker threads never set the scope, so their products never re-enter the pool.
///
/// Limits (documented, not detected): a `fork` after the pool is built leaves the child without workers (a product there would wait
/// forever); the Linux shell forks only before it builds the pool, and execs at once. The core is linked statically; a build as an
/// unloadable dynamic library with 4 threads on is not supported. Workers are not joined: at process exit they are parked on their
/// condition variable or computing into a heap the blocked caller owns, and hold no file, lock or other outside resource.
pub mod rowpool {
    use super::{check_gemm_q8, gemm_q8, Kernel};
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

    /// Worker threads; the calling thread runs the fourth segment.
    const WORKERS: usize = 3;
    /// Segments of one product: the workers' and the caller's.
    const SEGMENTS: usize = WORKERS + 1;
    /// Fewer rows than this: the calling thread alone (`linux-mt-1` measured 16 and 4 within run-to-run spread).
    const MIN_ROWS: usize = 16;
    /// The stack of a worker: what the single-thread path's rerank thread gets (the restore tile is on the heap, the kernels hold only small arrays).
    const STACK: usize = 512 * 1024;

    static BUILDS: AtomicU64 = AtomicU64::new(0);
    static SEGMENTS_DONE: AtomicU64 = AtomicU64::new(0);

    /// The process's one pool (3 workers parked on a condition variable when idle). `Sync`, so `&'static Pool` is `Copy` and `Send`.
    pub struct Pool {
        shared: Arc<Shared>,
    }

    struct Shared {
        q: Mutex<VecDeque<Job<'static>>>,
        cv: Condvar,
    }

    /// One product's state: jobs not finished yet, whether a worker segment panicked, whether every kernel ran.
    struct Latch {
        state: Mutex<LatchState>,
        cv: Condvar,
    }

    struct LatchState {
        left: usize,
        panicked: bool,
        ok: bool,
        /// Worker segments that finished computing (tests: the I1 check).
        #[cfg(test)]
        written: usize,
    }

    /// One worker segment: references, not raw pointers (`Send` comes from the field types). Its lifetime is extended to `'static` in
    /// exactly one place (`Pool::gemm_q8`), under the invariants written there.
    struct Job<'a> {
        kernel: Kernel,
        a: &'a [f32],
        bq: &'a [u8],
        sc: &'a [f32],
        c: &'a mut [f32],
        dims: (usize, usize, usize),
        latch: Arc<Latch>,
        #[cfg(test)]
        inject: test_hooks::JobInject,
    }

    thread_local! {
        /// The pool the products of this thread go to; `None` (the default, and always on a worker) is the single-thread path.
        static CURRENT: Cell<Option<&'static Pool>> = const { Cell::new(None) };
    }

    /// Runs `f` with this thread's products going to `pool` (`None`: the single-thread path), and restores the previous value when `f`
    /// returns or unwinds.
    pub fn scope<R>(pool: Option<&'static Pool>, f: impl FnOnce() -> R) -> R {
        struct Restore(Option<&'static Pool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.with(|c| c.set(self.0));
            }
        }
        let _restore = Restore(CURRENT.with(|c| c.replace(pool)));
        f()
    }

    /// The pool of the innermost `scope` on this thread.
    pub(super) fn current() -> Option<&'static Pool> {
        CURRENT.with(|c| c.get())
    }

    /// Read-only counters, in shipping builds too (tests and the CLI read them; no behavior depends on them).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Stats {
        /// Pools built by `get_or_build` (0 or 1 in a process).
        pub builds: u64,
        /// Segments the workers finished.
        pub segments: u64,
    }

    pub fn stats() -> Stats {
        Stats { builds: BUILDS.load(Relaxed), segments: SEGMENTS_DONE.load(Relaxed) }
    }

    /// The process's pool, built on the first call. `None` when a worker thread could not be started; then every later call is `None`
    /// too and nothing is tried again (the workers already started stay parked and never get a job). Two first calls at once: the
    /// second waits for the first (`OnceLock`).
    pub fn get_or_build() -> Option<&'static Pool> {
        static POOL: OnceLock<Option<Pool>> = OnceLock::new();
        POOL.get_or_init(|| {
            #[cfg(test)]
            let p = if test_hooks::fail_next_build() { build(WORKERS, &|_, _| false) } else { build(WORKERS, &spawn_worker) };
            #[cfg(not(test))]
            let p = build(WORKERS, &spawn_worker);
            if p.is_some() {
                BUILDS.fetch_add(1, Relaxed);
            }
            p
        })
        .as_ref()
    }

    /// Starts `workers` threads with `spawn` (false: it could not); `None` at the first failure. Nothing here panics (no `expect`/`unwrap`), so
    /// a failed build never makes the `OnceLock` retry and start more threads.
    fn build(workers: usize, spawn: &dyn Fn(usize, Arc<Shared>) -> bool) -> Option<Pool> {
        let shared = Arc::new(Shared { q: Mutex::new(VecDeque::new()), cv: Condvar::new() });
        for i in 0..workers {
            if !spawn(i, Arc::clone(&shared)) {
                return None;
            }
        }
        Some(Pool { shared })
    }

    /// A worker inherits the building thread's signal mask, CPU affinity and nice value, and gets no priority of its own (like the rerank
    /// thread of the shared host engine). The name is fixed and at most 15 bytes.
    fn spawn_worker(i: usize, shared: Arc<Shared>) -> bool {
        std::thread::Builder::new().name(format!("sj-rowpool-{i}")).stack_size(STACK).spawn(move || worker(&shared)).is_ok()
    }

    /// Calls `std::process::abort` if dropped: guards the two stretches that must not unwind (`mem::forget` at their normal end).
    struct AbortOnUnwind;
    impl Drop for AbortOnUnwind {
        fn drop(&mut self) {
            std::process::abort();
        }
    }

    /// Created by a worker as soon as it holds a job (I7): its `Drop`, outside the job's `catch_unwind`, counts the job as finished exactly
    /// once, even if the worker unwinds past the `catch_unwind`.
    struct Done {
        latch: Arc<Latch>,
        panicked: bool,
        ok: bool,
        #[cfg(test)]
        wrote: bool,
    }

    impl Drop for Done {
        fn drop(&mut self) {
            let sentinel = AbortOnUnwind;
            SEGMENTS_DONE.fetch_add(1, Relaxed);
            let mut g = self.latch.state.lock().unwrap_or_else(PoisonError::into_inner);
            // I7: never below zero (no wrap in release either).
            g.left = match g.left.checked_sub(1) {
                Some(l) => l,
                None => std::process::abort(),
            };
            g.panicked |= self.panicked;
            g.ok &= self.ok;
            #[cfg(test)]
            {
                g.written += usize::from(self.wrote);
            }
            self.latch.cv.notify_all();
            drop(g);
            std::mem::forget(sentinel);
        }
    }

    fn worker(shared: &Shared) {
        loop {
            let job = {
                let mut q = shared.q.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some(j) = q.pop_front() {
                        break j;
                    }
                    q = shared.cv.wait(q).unwrap_or_else(PoisonError::into_inner);
                }
            };
            let Job { kernel, a, bq, sc, c, dims, latch, #[cfg(test)] inject } = job;
            // `panicked` stays true unless the segment returns: an unwind past the `catch_unwind` still reports a panic.
            let mut done = Done { latch, panicked: true, ok: false, #[cfg(test)] wrote: false };
            #[cfg(test)]
            test_hooks::pause(inject.before);
            // I6: the slices are moved into the closure and gone when it ends, before `done` counts the job as finished.
            let r = catch_unwind(AssertUnwindSafe(move || {
                #[cfg(test)]
                if inject.panic {
                    std::panic::panic_any(test_hooks::INJECTED);
                }
                gemm_q8(kernel, a, bq, sc, c, dims, false)
            }));
            match r {
                Ok(ok) => {
                    done.panicked = false;
                    done.ok = ok;
                    #[cfg(test)]
                    {
                        done.wrote = true;
                    }
                }
                // Dropped nowhere: a payload's own `Drop` could panic outside the `catch_unwind`.
                Err(payload) => std::mem::forget(payload),
            }
            #[cfg(test)]
            test_hooks::pause(inject.after);
            drop(done);
        }
    }

    /// Waits, when dropped, until every job of its product has finished: the calling thread neither returns nor unwinds past it before
    /// then (the guarantee `std::thread::scope` gives, with resident threads). Its `Drop` only locks, compares and waits.
    struct WaitAll<'l>(&'l Latch);
    impl Drop for WaitAll<'_> {
        fn drop(&mut self) {
            let mut g = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            while g.left > 0 {
                g = self.0.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    impl Pool {
        /// The not-transposed `gemm_q8` (c (m x n) += a (m x k) . b), split by rows over this pool. False when this CPU lacks `kernel`.
        /// A worker segment that panics makes this panic (fixed message, no content) after every segment has finished; a panic of the
        /// caller's own segment resumes after that too. Either way the half-written `c` reaches no result: `shanjie_rerank_run` catches
        /// the panic, returns 4 and keeps no result (docs/spec/semantic-rerank.md §2.4).
        pub(super) fn gemm_q8(&self, kernel: Kernel, a: &[f32], bq: &[u8], sc: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize)) -> bool {
            check_gemm_q8(a, bq, sc, c, (m, k, n), false);
            let seg = m / SEGMENTS;
            if m < MIN_ROWS || seg == 0 {
                return gemm_q8(kernel, a, bq, sc, c, (m, k, n), false);
            }
            #[cfg(test)]
            let inject = test_hooks::call_inject();
            let latch = Arc::new(Latch {
                state: Mutex::new(LatchState { left: WORKERS, panicked: false, ok: true, #[cfg(test)] written: 0 }),
                cv: Condvar::new(),
            });
            // Outside any lock (design §3): the three jobs over disjoint rows (`split_at_mut`, I2); lengths from the slices themselves (I3).
            let (mut a_rest, mut c_rest) = (a, c);
            let jobs: [Job<'_>; WORKERS] = std::array::from_fn(|_i| {
                let (a0, a1) = a_rest.split_at(seg * k);
                let (c0, c1) = std::mem::take(&mut c_rest).split_at_mut(seg * n);
                (a_rest, c_rest) = (a1, c1);
                Job { kernel, a: a0, bq, sc, c: c0, dims: (seg, k, n), latch: Arc::clone(&latch), #[cfg(test)] inject: inject.job(_i) }
            });
            let wait = WaitAll(&latch);
            {
                // From the guard being built until all three jobs are queued nothing may unwind: a panic here would leave queued jobs
                // without a waiting caller.
                let sentinel = AbortOnUnwind;
                let mut q = self.shared.q.lock().unwrap_or_else(PoisonError::into_inner);
                for j in jobs {
                    // SAFETY: the one `unsafe` of the pool, a lifetime extension. Sound because:
                    // I1 the references in `j` are used only until this call returns or unwinds: `wait` (built above) blocks both until
                    //    every job has finished, and nothing between building `wait` and queueing the last job can unwind (`sentinel`);
                    // I2 the `c` of the three jobs and `c_rest` are disjoint (`split_at_mut`); `a`, `bq`, `sc` are only read;
                    // I3 every length is the slice's own; `gemm_q8` on the worker checks the dimensions again;
                    // I4 a worker's thread-local pool is always `None`, so its `gemm_q8` never re-enters a pool and waits on itself;
                    // I5 a worker's last access to the slices happens before it takes the latch lock to count the job, and `wait` reads the
                    //    count under that same lock;
                    // I6 a worker's slices end with its `catch_unwind` closure, before its `Done` counts the job;
                    // I7 each job is counted exactly once (`Done::drop`, outside the `catch_unwind`, aborting below zero).
                    q.push_back(unsafe { std::mem::transmute::<Job<'_>, Job<'static>>(j) });
                }
                drop(q);
                self.shared.cv.notify_all();
                std::mem::forget(sentinel);
            }
            #[cfg(test)]
            test_hooks::pause(inject.caller_after_push);
            let own = catch_unwind(AssertUnwindSafe(|| {
                #[cfg(test)]
                if inject.caller_panic {
                    std::panic::panic_any(test_hooks::INJECTED);
                }
                gemm_q8(kernel, a_rest, bq, sc, c_rest, (m - seg * WORKERS, k, n), false)
            }));
            #[cfg(test)]
            test_hooks::pause(inject.caller_before_wait);
            drop(wait);
            let (panicked, ok) = {
                let g = latch.state.lock().unwrap_or_else(PoisonError::into_inner);
                #[cfg(test)]
                test_hooks::record_written(g.written);
                (g.panicked, g.ok)
            };
            match own {
                Err(payload) => resume_unwind(payload),
                Ok(_) if panicked => panic!("rowpool: a worker segment panicked"),
                Ok(own_ok) => own_ok && ok,
            }
        }
    }

    /// Test-only injection (design §9): per call, carried from the calling thread's flag into its jobs, so tests running in parallel do
    /// not see each other's injections; and the "next build fails" switch, armed only in a child process.
    #[cfg(test)]
    pub(crate) mod test_hooks {
        use std::cell::Cell;
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use std::time::Duration;

        pub(crate) const INJECTED: &str = "rowpool test: injected panic";

        /// What one call injects; `job_panic` bit i makes job i panic, `job_before`/`job_after` are per-job pauses in ms.
        #[derive(Clone, Copy, Default)]
        pub(crate) struct CallInject {
            pub job_panic: u8,
            pub job_before: [u64; 3],
            pub job_after: [u64; 3],
            pub caller_panic: bool,
            pub caller_after_push: u64,
            pub caller_before_wait: u64,
        }

        #[derive(Clone, Copy, Default)]
        pub(super) struct JobInject {
            pub panic: bool,
            pub before: u64,
            pub after: u64,
        }

        impl CallInject {
            pub(super) fn job(&self, i: usize) -> JobInject {
                JobInject { panic: self.job_panic & (1 << i) != 0, before: self.job_before[i], after: self.job_after[i] }
            }
        }

        thread_local! {
            static NEXT: Cell<CallInject> = const { Cell::new(CallInject {
                job_panic: 0, job_before: [0; 3], job_after: [0; 3], caller_panic: false, caller_after_push: 0, caller_before_wait: 0,
            }) };
            static WRITTEN: Cell<Option<usize>> = const { Cell::new(None) };
        }
        static FAIL_NEXT_BUILD: AtomicBool = AtomicBool::new(false);

        /// Arms the injection of this thread's calls (until changed).
        pub(crate) fn set(i: CallInject) {
            NEXT.with(|n| n.set(i));
        }
        pub(super) fn call_inject() -> CallInject {
            NEXT.with(|n| n.get())
        }
        pub(super) fn pause(ms: u64) {
            if ms > 0 {
                std::thread::sleep(Duration::from_millis(ms));
            }
        }
        pub(super) fn record_written(w: usize) {
            WRITTEN.with(|x| x.set(Some(w)));
        }
        /// Worker segments that had finished computing when this thread's last split product stopped waiting.
        pub(crate) fn last_written() -> Option<usize> {
            WRITTEN.with(|x| x.get())
        }
        /// Child processes only (it changes the process's one pool): the next `get_or_build` fails to start its workers.
        pub(crate) fn arm_fail_next_build() {
            FAIL_NEXT_BUILD.store(true, Relaxed);
        }
        pub(super) fn fail_next_build() -> bool {
            FAIL_NEXT_BUILD.swap(false, Relaxed)
        }
    }

    /// Tests: a pool of their own (not the process's), and the injection hooks.
    #[cfg(test)]
    pub(super) fn test_pool() -> Pool {
        build(WORKERS, &spawn_worker).expect("test pool")
    }
    #[cfg(test)]
    pub(super) fn failing_build() -> Option<Pool> {
        build(WORKERS, &|_, _| false)
    }
}

/// Runs one kernel; false (and nothing computed) when this CPU does not have it. The one place the vector kernels are called from: it
/// checks the lengths and, for the x86-64 kernels, the CPU feature itself, so no caller can run a vector kernel on a CPU without it
/// (the NEON kernel is compiled only where NEON is part of the build).
fn gemm_kernel(kernel: Kernel, a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) -> bool {
    check_gemm(a, b, c, (m, k, n));
    match kernel {
        Kernel::Scalar => scalar::gemm(a, b, c, (m, k, n), trans_b),
        #[cfg(target_arch = "x86_64")]
        Kernel::Avx2 => {
            if !std::arch::is_x86_feature_detected!("avx2") {
                return false;
            }
            // SAFETY: the CPU has AVX2 (checked on the line above).
            unsafe { x86::gemm_avx2(a, b, c, (m, k, n), trans_b) }
        }
        #[cfg(target_arch = "x86_64")]
        Kernel::Avx512 => {
            if !std::arch::is_x86_feature_detected!("avx512f") {
                return false;
            }
            // SAFETY: the CPU has AVX-512F (checked on the line above).
            unsafe { x86::gemm_avx512(a, b, c, (m, k, n), trans_b) }
        }
        // SAFETY: the variant exists only in a build with NEON among its target features (the `cfg`), so every CPU this build may run
        // on has it; no detection is needed.
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
        Kernel::Neon => unsafe { neon::gemm_neon(a, b, c, (m, k, n), trans_b) },
    }
    true
}

/// The reference kernel: plain Rust, the definition the vector kernels are compared with bit for bit, and what runs where no vector
/// kernel does: an x86-64 CPU without AVX2, aarch64 Windows, 32-bit x86, an aarch64 build without NEON. The compiler vectorizes it with
/// the target's baseline (SSE2, NEON).
mod scalar {
    /// dot(x, y): 16 partial sums over the whole blocks of 16 (element q goes to sum q mod 16), merged 16 -> 8 -> 4 -> 2 -> 1 by adding
    /// sum l + half to sum l, then the tail (fewer than 16 elements) summed in order and added last.
    #[inline]
    pub(super) fn dot(x: &[f32], y: &[f32]) -> f32 {
        let mut s = [0f32; 16];
        let (xc, yc) = (x.chunks_exact(16), y.chunks_exact(16));
        let (xr, yr) = (xc.remainder(), yc.remainder());
        for (cx, cy) in xc.zip(yc) {
            for l in 0..16 {
                s[l] += cx[l] * cy[l];
            }
        }
        for half in [8, 4, 2, 1] {
            for l in 0..half {
                s[l] += s[l + half];
            }
        }
        let mut t = 0f32;
        for (p, q) in xr.iter().zip(yr) {
            t += p * q;
        }
        s[0] + t
    }

    pub(super) fn gemm(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
        if trans_b {
            for i in 0..m {
                let ai = &a[i * k..][..k];
                for (j, cj) in c[i * n..][..n].iter_mut().enumerate() {
                    *cj += dot(ai, &b[j * k..][..k]);
                }
            }
        } else {
            for i in 0..m {
                for p in 0..k {
                    let av = a[i * k + p];
                    for (cj, bj) in c[i * n..][..n].iter_mut().zip(&b[p * n..][..n]) {
                        *cj += av * bj;
                    }
                }
            }
        }
    }
}

/// The AVX2 and AVX-512F kernels. Each is a safe `#[target_feature]` function: an intrinsic of a feature that is not enabled does not
/// compile. `unsafe` is only the unaligned loads and stores, each on a slice of exactly the vector's length (`chunks_exact`, or a
/// range of a checked slice), so no load or store can leave its slice; tails are scalar. No aligned access, no masked load, no pointer
/// arithmetic on the matrices, no `get_unchecked`, no FMA (it rounds once where the definition rounds twice).
#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    /// Rows of b per tile of the transposed product (32 rows of the model's width are 48 KiB; 128 rows measured no faster).
    const TILE: usize = 32;
    /// Rows of b per block of the product that is not transposed: a multiple of 4 (the row kernels take four rows at a time, so only the
    /// last block has single rows). 4 rows of the widest layer (1,536 columns) are 24 KiB and stay in the first-level cache while every
    /// row of c takes them. Measured on an i5-12600K (AVX2), 200 rows in one process: 4 rows 11.2-11.3 s, 8 rows 11.6-11.8 s, 16 rows
    /// 12.4-12.6 s, 32 rows 12.7-12.9 s; the old loop 40.1-41.7 s.
    const BLOCK: usize = 4;

    /// The 8 sums `v` merged as `scalar::dot` merges its sums 0..8: 8 -> 4 -> 2 -> 1.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn merge8(v: __m256) -> f32 {
        let q = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps::<1>(v)); // s[l] += s[l + 4]
        let d = _mm_add_ps(q, _mm_movehl_ps(q, q)); // s[l] += s[l + 2]
        _mm_cvtss_f32(_mm_add_ss(d, _mm_shuffle_ps::<1>(d, d))) // s[0] += s[1]
    }

    #[inline]
    fn tail(xr: &[f32], yr: &[f32]) -> f32 {
        let mut t = 0f32;
        for (p, q) in xr.iter().zip(yr) {
            t += p * q;
        }
        t
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn dot_avx2(x: &[f32], y: &[f32]) -> f32 {
        let (mut lo, mut hi) = (_mm256_setzero_ps(), _mm256_setzero_ps()); // sums 0..8 and 8..16
        let (xc, yc) = (x.chunks_exact(16), y.chunks_exact(16));
        let (xr, yr) = (xc.remainder(), yc.remainder());
        for (cx, cy) in xc.zip(yc) {
            let (x0, x1) = cx.split_at(8);
            let (y0, y1) = cy.split_at(8);
            // SAFETY: each of x0, x1, y0, y1 is a slice of exactly 8 f32; loadu reads 8 f32 and needs no alignment.
            let (a0, a1, b0, b1) = unsafe { (_mm256_loadu_ps(x0.as_ptr()), _mm256_loadu_ps(x1.as_ptr()), _mm256_loadu_ps(y0.as_ptr()), _mm256_loadu_ps(y1.as_ptr())) };
            lo = _mm256_add_ps(lo, _mm256_mul_ps(a0, b0));
            hi = _mm256_add_ps(hi, _mm256_mul_ps(a1, b1));
        }
        merge8(_mm256_add_ps(lo, hi)) + tail(xr, yr) // s[l] += s[l + 8], then the rest of the merge, then the tail
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn dot_avx512(x: &[f32], y: &[f32]) -> f32 {
        let mut s = _mm512_setzero_ps(); // the 16 sums
        let (xc, yc) = (x.chunks_exact(16), y.chunks_exact(16));
        let (xr, yr) = (xc.remainder(), yc.remainder());
        for (cx, cy) in xc.zip(yc) {
            // SAFETY: cx and cy are slices of exactly 16 f32; loadu reads 16 f32 and needs no alignment.
            let (a, b) = unsafe { (_mm512_loadu_ps(cx.as_ptr()), _mm512_loadu_ps(cy.as_ptr())) };
            s = _mm512_add_ps(s, _mm512_mul_ps(a, b));
        }
        // the upper 8 sums with AVX-512F only (extractf32x8 would need AVX-512DQ)
        let hi = _mm256_castpd_ps(_mm512_extractf64x4_pd::<1>(_mm512_castps_pd(s)));
        merge8(_mm256_add_ps(_mm512_castps512_ps256(s), hi)) + tail(xr, yr)
    }

    /// One row of the product that is not transposed: ci[j] takes ai[p] * b[p][j] for p in order, as the scalar kernel does; the
    /// rows of b are read front to back, four at a time.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn row_avx2(ai: &[f32], b: &[f32], ci: &mut [f32], n: usize) {
        const W: usize = 8;
        let whole = n - n % W;
        let (cv, ct) = ci.split_at_mut(whole);
        let mut p = 0;
        // four rows of b per pass over the row of c: each element still takes its products one at a time, p in order
        while p + 4 <= ai.len() {
            let (a0, a1, a2, a3) = (_mm256_set1_ps(ai[p]), _mm256_set1_ps(ai[p + 1]), _mm256_set1_ps(ai[p + 2]), _mm256_set1_ps(ai[p + 3]));
            let (b0, b1, b2, b3) = (&b[p * n..][..n], &b[(p + 1) * n..][..n], &b[(p + 2) * n..][..n], &b[(p + 3) * n..][..n]);
            let rows = b0[..whole].chunks_exact(W).zip(b1[..whole].chunks_exact(W)).zip(b2[..whole].chunks_exact(W).zip(b3[..whole].chunks_exact(W)));
            for (cc, ((x0, x1), (x2, x3))) in cv.chunks_exact_mut(W).zip(rows) {
                // SAFETY: cc, x0, x1, x2 and x3 are slices of exactly 8 f32 (chunks_exact); the loads and the store need no alignment.
                unsafe {
                    let mut acc = _mm256_loadu_ps(cc.as_ptr());
                    acc = _mm256_add_ps(acc, _mm256_mul_ps(a0, _mm256_loadu_ps(x0.as_ptr())));
                    acc = _mm256_add_ps(acc, _mm256_mul_ps(a1, _mm256_loadu_ps(x1.as_ptr())));
                    acc = _mm256_add_ps(acc, _mm256_mul_ps(a2, _mm256_loadu_ps(x2.as_ptr())));
                    acc = _mm256_add_ps(acc, _mm256_mul_ps(a3, _mm256_loadu_ps(x3.as_ptr())));
                    _mm256_storeu_ps(cc.as_mut_ptr(), acc);
                }
            }
            for (q, cj) in ct.iter_mut().enumerate() {
                let j = whole + q;
                *cj += ai[p] * b0[j];
                *cj += ai[p + 1] * b1[j];
                *cj += ai[p + 2] * b2[j];
                *cj += ai[p + 3] * b3[j];
            }
            p += 4;
        }
        while p < ai.len() {
            let (av, va, brow) = (ai[p], _mm256_set1_ps(ai[p]), &b[p * n..][..n]);
            for (cc, x) in cv.chunks_exact_mut(W).zip(brow[..whole].chunks_exact(W)) {
                // SAFETY: cc and x are slices of exactly 8 f32 (chunks_exact).
                unsafe { _mm256_storeu_ps(cc.as_mut_ptr(), _mm256_add_ps(_mm256_loadu_ps(cc.as_ptr()), _mm256_mul_ps(va, _mm256_loadu_ps(x.as_ptr())))) };
            }
            for (cj, bj) in ct.iter_mut().zip(&brow[whole..]) {
                *cj += av * bj;
            }
            p += 1;
        }
    }

    /// As `row_avx2` with 16-element vectors.
    #[inline]
    #[target_feature(enable = "avx512f")]
    fn row_avx512(ai: &[f32], b: &[f32], ci: &mut [f32], n: usize) {
        const W: usize = 16;
        let whole = n - n % W;
        let (cv, ct) = ci.split_at_mut(whole);
        let mut p = 0;
        // four rows of b per pass over the row of c: each element still takes its products one at a time, p in order
        while p + 4 <= ai.len() {
            let (a0, a1, a2, a3) = (_mm512_set1_ps(ai[p]), _mm512_set1_ps(ai[p + 1]), _mm512_set1_ps(ai[p + 2]), _mm512_set1_ps(ai[p + 3]));
            let (b0, b1, b2, b3) = (&b[p * n..][..n], &b[(p + 1) * n..][..n], &b[(p + 2) * n..][..n], &b[(p + 3) * n..][..n]);
            let rows = b0[..whole].chunks_exact(W).zip(b1[..whole].chunks_exact(W)).zip(b2[..whole].chunks_exact(W).zip(b3[..whole].chunks_exact(W)));
            for (cc, ((x0, x1), (x2, x3))) in cv.chunks_exact_mut(W).zip(rows) {
                // SAFETY: cc, x0, x1, x2 and x3 are slices of exactly 16 f32 (chunks_exact); the loads and the store need no alignment.
                unsafe {
                    let mut acc = _mm512_loadu_ps(cc.as_ptr());
                    acc = _mm512_add_ps(acc, _mm512_mul_ps(a0, _mm512_loadu_ps(x0.as_ptr())));
                    acc = _mm512_add_ps(acc, _mm512_mul_ps(a1, _mm512_loadu_ps(x1.as_ptr())));
                    acc = _mm512_add_ps(acc, _mm512_mul_ps(a2, _mm512_loadu_ps(x2.as_ptr())));
                    acc = _mm512_add_ps(acc, _mm512_mul_ps(a3, _mm512_loadu_ps(x3.as_ptr())));
                    _mm512_storeu_ps(cc.as_mut_ptr(), acc);
                }
            }
            for (q, cj) in ct.iter_mut().enumerate() {
                let j = whole + q;
                *cj += ai[p] * b0[j];
                *cj += ai[p + 1] * b1[j];
                *cj += ai[p + 2] * b2[j];
                *cj += ai[p + 3] * b3[j];
            }
            p += 4;
        }
        while p < ai.len() {
            let (av, va, brow) = (ai[p], _mm512_set1_ps(ai[p]), &b[p * n..][..n]);
            for (cc, x) in cv.chunks_exact_mut(W).zip(brow[..whole].chunks_exact(W)) {
                // SAFETY: cc and x are slices of exactly 16 f32 (chunks_exact).
                unsafe { _mm512_storeu_ps(cc.as_mut_ptr(), _mm512_add_ps(_mm512_loadu_ps(cc.as_ptr()), _mm512_mul_ps(va, _mm512_loadu_ps(x.as_ptr())))) };
            }
            for (cj, bj) in ct.iter_mut().zip(&brow[whole..]) {
                *cj += av * bj;
            }
            p += 1;
        }
    }

    /// The caller has checked the lengths (`check_gemm`) and that the CPU has AVX2.
    #[target_feature(enable = "avx2")]
    pub(super) fn gemm_avx2(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
        if trans_b {
            // tiles of rows of b stay in the cache while every row of a passes over them; each c[i][j] is one independent dot product
            for j0 in (0..n).step_by(TILE) {
                let j1 = (j0 + TILE).min(n);
                for i in 0..m {
                    let ai = &a[i * k..][..k];
                    for (j, cj) in (j0..j1).zip(&mut c[i * n + j0..i * n + j1]) {
                        *cj += dot_avx2(ai, &b[j * k..][..k]);
                    }
                }
            }
        } else {
            // blocks of BLOCK rows of b stay in the cache while every row of c takes them; an element still gets its products with p in order
            for p0 in (0..k).step_by(BLOCK) {
                let p1 = (p0 + BLOCK).min(k);
                for i in 0..m {
                    row_avx2(&a[i * k + p0..i * k + p1], &b[p0 * n..p1 * n], &mut c[i * n..][..n], n);
                }
            }
        }
    }

    /// The caller has checked the lengths (`check_gemm`) and that the CPU has AVX-512F.
    #[target_feature(enable = "avx512f")]
    pub(super) fn gemm_avx512(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
        if trans_b {
            // tiles of rows of b stay in the cache while every row of a passes over them; each c[i][j] is one independent dot product
            for j0 in (0..n).step_by(TILE) {
                let j1 = (j0 + TILE).min(n);
                for i in 0..m {
                    let ai = &a[i * k..][..k];
                    for (j, cj) in (j0..j1).zip(&mut c[i * n + j0..i * n + j1]) {
                        *cj += dot_avx512(ai, &b[j * k..][..k]);
                    }
                }
            }
        } else {
            // blocks of BLOCK rows of b stay in the cache while every row of c takes them; an element still gets its products with p in order
            for p0 in (0..k).step_by(BLOCK) {
                let p1 = (p0 + BLOCK).min(k);
                for i in 0..m {
                    row_avx512(&a[i * k + p0..i * k + p1], &b[p0 * n..p1 * n], &mut c[i * n..][..n], n);
                }
            }
        }
    }
}

/// LINUX-VEC-1: the NEON kernel, the `x86` module's structure with 4-element vectors. Every element sees the operations of the scalar
/// kernel in the same order: multiply and add are separate instructions (`vmulq_f32`, `vaddq_f32`; never `vfmaq_f32` or `vmlaq_f32`),
/// the 16 partial sums of the dot product are four vectors merged 16 -> 8 -> 4 -> 2 -> 1 by adding sum l + half to sum l (never a
/// reduction across lanes: `vaddvq_f32` and `vpaddq_f32` add neighbours first, a different order), and FPCR is not touched.
/// Each function is a safe `#[target_feature(enable = "neon")]` function, as in the `x86` module (the compiler requires the attribute
/// for the intrinsics even when NEON is in the build's target features; the module itself exists only where it is, so the attribute
/// adds nothing to what the build already assumes). Inside the module `unsafe` is only `ld` and `st`, one load and one store of exactly
/// `[f32; 4]`; the blocks come from `as_chunks`, so no load or store can leave its slice, and no instruction that reads or writes more
/// than one register (`vld1q_f32_x2`, `vld2q_f32`, ...) is used. Tails are scalar.
#[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
mod neon {
    use std::arch::aarch64::*;

    /// Rows of b per tile of the transposed product, as the `x86` module.
    const TILE: usize = 32;
    /// Rows of b per block of the product that is not transposed, as the `x86` module (and `gemm_q8` restores 4 rows at a time).
    const BLOCK: usize = 4;

    #[inline]
    #[target_feature(enable = "neon")]
    fn ld(x: &[f32; 4]) -> float32x4_t {
        // SAFETY: x is exactly 4 f32; `vld1q_f32` reads 4 f32 and needs no alignment.
        unsafe { vld1q_f32(x.as_ptr()) }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn st(x: &mut [f32; 4], v: float32x4_t) {
        // SAFETY: x is exactly 4 f32; `vst1q_f32` writes 4 f32 and needs no alignment.
        unsafe { vst1q_f32(x.as_mut_ptr(), v) }
    }

    #[inline]
    fn tail(xr: &[f32], yr: &[f32]) -> f32 {
        let mut t = 0f32;
        for (p, q) in xr.iter().zip(yr) {
            t += p * q;
        }
        t
    }

    /// `scalar::dot`: s0 holds sums 0..4, s1 sums 4..8, s2 sums 8..12, s3 sums 12..16.
    #[inline]
    #[target_feature(enable = "neon")]
    fn dot_neon(x: &[f32], y: &[f32]) -> f32 {
        let z = vdupq_n_f32(0.0);
        let (mut s0, mut s1, mut s2, mut s3) = (z, z, z, z);
        let ((xc, xr), (yc, yr)) = (x.as_chunks::<16>(), y.as_chunks::<16>());
        for (cx, cy) in xc.iter().zip(yc) {
            let ((x4, _), (y4, _)) = (cx.as_chunks::<4>(), cy.as_chunks::<4>());
            s0 = vaddq_f32(s0, vmulq_f32(ld(&x4[0]), ld(&y4[0])));
            s1 = vaddq_f32(s1, vmulq_f32(ld(&x4[1]), ld(&y4[1])));
            s2 = vaddq_f32(s2, vmulq_f32(ld(&x4[2]), ld(&y4[2])));
            s3 = vaddq_f32(s3, vmulq_f32(ld(&x4[3]), ld(&y4[3])));
        }
        let (t0, t1) = (vaddq_f32(s0, s2), vaddq_f32(s1, s3)); // s[l] += s[l + 8]
        let u = vaddq_f32(t0, t1); // s[l] += s[l + 4]
        let w = vadd_f32(vget_low_f32(u), vget_high_f32(u)); // s[l] += s[l + 2]
        (vget_lane_f32::<0>(w) + vget_lane_f32::<1>(w)) + tail(xr, yr) // s[0] += s[1], then the tail
    }

    /// One row of the product that is not transposed: ci[j] takes ai[p] * b[p][j] for p in order, as the scalar kernel does; the
    /// rows of b are read front to back, four at a time.
    #[inline]
    #[target_feature(enable = "neon")]
    fn row_neon(ai: &[f32], b: &[f32], ci: &mut [f32], n: usize) {
        let (cv, ct) = ci.as_chunks_mut::<4>();
        let whole = cv.len() * 4;
        let mut p = 0;
        // four rows of b per pass over the row of c: each element still takes its products one at a time, p in order
        while p + 4 <= ai.len() {
            let (a0, a1, a2, a3) = (vdupq_n_f32(ai[p]), vdupq_n_f32(ai[p + 1]), vdupq_n_f32(ai[p + 2]), vdupq_n_f32(ai[p + 3]));
            let (b0, b1, b2, b3) = (&b[p * n..][..n], &b[(p + 1) * n..][..n], &b[(p + 2) * n..][..n], &b[(p + 3) * n..][..n]);
            let rows = b0.as_chunks::<4>().0.iter().zip(b1.as_chunks::<4>().0).zip(b2.as_chunks::<4>().0.iter().zip(b3.as_chunks::<4>().0));
            for (cc, ((x0, x1), (x2, x3))) in cv.iter_mut().zip(rows) {
                let mut acc = ld(cc);
                acc = vaddq_f32(acc, vmulq_f32(a0, ld(x0)));
                acc = vaddq_f32(acc, vmulq_f32(a1, ld(x1)));
                acc = vaddq_f32(acc, vmulq_f32(a2, ld(x2)));
                acc = vaddq_f32(acc, vmulq_f32(a3, ld(x3)));
                st(cc, acc);
            }
            for (q, cj) in ct.iter_mut().enumerate() {
                let j = whole + q;
                *cj += ai[p] * b0[j];
                *cj += ai[p + 1] * b1[j];
                *cj += ai[p + 2] * b2[j];
                *cj += ai[p + 3] * b3[j];
            }
            p += 4;
        }
        while p < ai.len() {
            let (av, va, brow) = (ai[p], vdupq_n_f32(ai[p]), &b[p * n..][..n]);
            for (cc, x) in cv.iter_mut().zip(brow.as_chunks::<4>().0) {
                st(cc, vaddq_f32(ld(cc), vmulq_f32(va, ld(x))));
            }
            for (cj, bj) in ct.iter_mut().zip(&brow[whole..]) {
                *cj += av * bj;
            }
            p += 1;
        }
    }

    /// The caller has checked the lengths (`check_gemm`); NEON is in the build (the module's `cfg`).
    #[target_feature(enable = "neon")]
    pub(super) fn gemm_neon(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
        if trans_b {
            // tiles of rows of b stay in the cache while every row of a passes over them; each c[i][j] is one independent dot product
            for j0 in (0..n).step_by(TILE) {
                let j1 = (j0 + TILE).min(n);
                for i in 0..m {
                    let ai = &a[i * k..][..k];
                    for (j, cj) in (j0..j1).zip(&mut c[i * n + j0..i * n + j1]) {
                        *cj += dot_neon(ai, &b[j * k..][..k]);
                    }
                }
            }
        } else {
            // blocks of BLOCK rows of b stay in the cache while every row of c takes them; an element still gets its products with p in order
            for p0 in (0..k).step_by(BLOCK) {
                let p1 = (p0 + BLOCK).min(k);
                for i in 0..m {
                    row_neon(&a[i * k + p0..i * k + p1], &b[p0 * n..p1 * n], &mut c[i * n..][..n], n);
                }
            }
        }
    }
}

#[cfg(all(target_vendor = "apple", not(target_pointer_width = "64")))]
compile_error!("PurgeableSlab requires 64-bit Apple targets");

/// docs/spec/semantic-rerank.md §2.4, B1: one int8 matrix restored to f32 in Mach purgeable memory, for the Accelerate path. Anonymous memory of
/// this process only (no file, nothing written to disk, no entitlement): allocated on first use, restored, pinned non-volatile for one
/// `cblas_sgemm`, then volatile again, so between uses it is not in the process's phys_footprint and the system may empty it under pressure;
/// a pin that finds it emptied restores it again. Only `<mach/vm_map.h>` calls (`vm_allocate`, `vm_deallocate`, `vm_purgable_control`), which
/// macOS and iOS both have (`mach_vm.h` is unsupported on iOS).
///
/// The state, all under one `Mutex` (SEC-03): `addr` (0: not allocated), `pins` (how many `PinGuard`s are alive: non-volatile and restored
/// while > 0), `populated` (the region holds the restored matrix as of the last restore). A restore runs with the lock held, so a second
/// thread pinning the same matrix waits on the lock until it is done, and the region is written only while nobody holds a pin. A panic out
/// of a restore leaves `populated` false and the region volatile (`Unwind`), so the poisoned lock is recovered safely and the next pin
/// restores again. The state read back from the kernel is masked with `VM_PURGABLE_STATE_MASK` (the higher bits carry order, behavior and
/// group). A Mach call that does not return `KERN_SUCCESS`, or a pin count that would overflow, never reads the region: the pin is refused
/// (`None`), `fallbacks` counts it, and the caller computes that product on the portable path instead.
#[cfg(target_vendor = "apple")]
mod purgeable {
    use std::sync::{Mutex, MutexGuard};

    // <mach/mach_init.h>, <mach/vm_page_size.h>, <mach/vm_map.h> (checked against the macOS and iOS SDKs): mach_port_t and vm_map_t are u32,
    // vm_address_t and vm_size_t are pointer-sized, kern_return_t, vm_purgable_t and the state are int.
    extern "C" {
        static mach_task_self_: u32;
        static vm_page_size: usize;
        fn vm_allocate(target_task: u32, address: *mut usize, size: usize, flags: i32) -> i32;
        fn vm_deallocate(target_task: u32, address: usize, size: usize) -> i32;
        fn vm_purgable_control(target_task: u32, address: usize, control: i32, state: *mut i32) -> i32;
    }
    const KERN_SUCCESS: i32 = 0;
    /// What the test-only fault injection returns in place of a Mach call.
    const KERN_FAILURE: i32 = 5;
    const VM_FLAGS_ANYWHERE: i32 = 0x0001;
    const VM_FLAGS_PURGABLE: i32 = 0x0002;
    const VM_PURGABLE_SET_STATE: i32 = 0;
    const VM_PURGABLE_GET_STATE: i32 = 1;
    const VM_PURGABLE_STATE_MASK: i32 = 3;
    const VM_PURGABLE_NONVOLATILE: i32 = 0;
    const VM_PURGABLE_VOLATILE: i32 = 1;
    const VM_PURGABLE_EMPTY: i32 = 2;

    fn task() -> u32 {
        // SAFETY: a plain read of a port name libSystem sets before main and never changes.
        unsafe { mach_task_self_ }
    }

    /// `elem_len` f32 rounded up to whole pages, or `None` (an overflow, an empty matrix, or a page size that is not a power of two).
    fn alloc_bytes(elem_len: usize) -> Option<usize> {
        // SAFETY: a plain read of a value libSystem sets before main and never changes.
        let page = unsafe { vm_page_size };
        let bytes = elem_len.checked_mul(4)?;
        if bytes == 0 || !page.is_power_of_two() {
            return None;
        }
        let rounded = bytes.checked_add(page - 1)? & !(page - 1);
        (rounded <= isize::MAX as usize).then_some(rounded)
    }

    /// `vm_purgable_control` on the region at `addr`: `(kern_return_t, state)` (for SET_STATE the state returned is the old one).
    fn control(addr: usize, op: i32, state: i32) -> (i32, i32) {
        let mut st = state;
        // SAFETY: `addr` is a region this slab allocated and has not deallocated; `st` is a valid in/out pointer for the call.
        let kr = unsafe { vm_purgable_control(task(), addr, op, &mut st) };
        (kr, st)
    }

    /// Test-only fault injection (never compiled into the library): make the next Mach calls fail, or panic out of a restore.
    #[cfg(test)]
    #[derive(Default)]
    pub(super) struct Inject {
        pub(super) fail_alloc: bool,
        pub(super) fail_control: bool,
        pub(super) panic_restore: bool,
    }

    #[derive(Default)]
    struct SlabInner {
        addr: usize,
        alloc_bytes: usize,
        pins: usize,
        populated: bool,
        alloc_ok: usize,
        pin_ok: usize,
        volatile_ok: usize,
        empty_rebuilds: usize,
        fallbacks: usize,
        #[cfg(test)]
        restore_calls: usize,
        #[cfg(test)]
        inject: Inject,
    }

    pub(super) struct PurgeableSlab {
        elem_len: usize,
        inner: Mutex<SlabInner>,
    }

    /// The counters of one slab (`TinyLm::purgeable_stats` sums them).
    pub(super) struct SlabCounts {
        pub(super) alloc_ok: usize,
        pub(super) pin_ok: usize,
        pub(super) volatile_ok: usize,
        pub(super) empty_rebuilds: usize,
        pub(super) fallbacks: usize,
        pub(super) volatile_now: bool,
    }

    /// The restored matrix, non-volatile for as long as this lives; the slice cannot outlive the guard.
    pub(super) struct PinGuard<'a> {
        slab: &'a PurgeableSlab,
        data: &'a [f32],
    }

    impl std::ops::Deref for PinGuard<'_> {
        type Target = [f32];
        fn deref(&self) -> &[f32] {
            self.data
        }
    }

    impl Drop for PinGuard<'_> {
        fn drop(&mut self) {
            let mut g = self.slab.lock();
            g.pins -= 1;
            // The last pin: volatile again (out of phys_footprint). A failure leaves it non-volatile, visible as volatile_ok falling behind and
            // in `currently_volatile`.
            if g.pins == 0 && control(g.addr, VM_PURGABLE_SET_STATE, VM_PURGABLE_VOLATILE).0 == KERN_SUCCESS {
                g.volatile_ok += 1;
            }
        }
    }

    impl PurgeableSlab {
        /// Nothing is allocated until the first `pin`.
        pub(super) fn new(elem_len: usize) -> PurgeableSlab {
            PurgeableSlab { elem_len, inner: Mutex::new(SlabInner::default()) }
        }

        /// The lock, recovered if a panic poisoned it (the state is consistent at every point a panic can leave it: see the module comment).
        fn lock(&self) -> MutexGuard<'_, SlabInner> {
            self.inner.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// The restored matrix, pinned non-volatile until the guard drops; `restore` fills the region when it does not hold the matrix (first
        /// use, emptied by the system, or a restore that panicked). `None`, with nothing read from the region, when a Mach call fails.
        pub(super) fn pin(&self, restore: impl FnOnce(&mut [f32])) -> Option<PinGuard<'_>> {
            let mut g = self.lock();
            #[cfg(test)]
            let (fail_alloc, fail_control) = (g.inject.fail_alloc, g.inject.fail_control);
            #[cfg(not(test))]
            let (fail_alloc, fail_control) = (false, false);
            let restore_needed = if g.addr == 0 {
                let Some(bytes) = alloc_bytes(self.elem_len) else {
                    g.fallbacks += 1;
                    return None;
                };
                let mut addr = 0usize;
                let kr = if fail_alloc {
                    KERN_FAILURE
                } else {
                    // SAFETY: `addr` is a valid out-pointer; the kernel picks the address (ANYWHERE). Fresh memory is non-volatile and zero.
                    unsafe { vm_allocate(task(), &mut addr, bytes, VM_FLAGS_ANYWHERE | VM_FLAGS_PURGABLE) }
                };
                if kr != KERN_SUCCESS || addr == 0 {
                    g.fallbacks += 1;
                    return None;
                }
                (g.addr, g.alloc_bytes, g.populated) = (addr, bytes, false);
                g.alloc_ok += 1;
                true
            } else if g.pins > 0 {
                // Pinned by another caller: non-volatile and restored already.
                let Some(pins) = g.pins.checked_add(1) else {
                    g.fallbacks += 1;
                    return None;
                };
                g.pins = pins;
                g.pin_ok += 1;
                return Some(self.guard(&g));
            } else {
                let (kr, old) =
                    if fail_control { (KERN_FAILURE, 0) } else { control(g.addr, VM_PURGABLE_SET_STATE, VM_PURGABLE_NONVOLATILE) };
                if kr != KERN_SUCCESS {
                    g.fallbacks += 1;
                    return None;
                }
                let emptied = old & VM_PURGABLE_STATE_MASK == VM_PURGABLE_EMPTY;
                if emptied && g.populated {
                    g.empty_rebuilds += 1;
                }
                emptied || !g.populated
            };
            if restore_needed {
                g.populated = false;
                /// Unwinding out of `restore`: the region holds a partial restore; `populated` stays false and the region goes back to volatile.
                struct Unwind(usize);
                impl Drop for Unwind {
                    fn drop(&mut self) {
                        let _ = control(self.0, VM_PURGABLE_SET_STATE, VM_PURGABLE_VOLATILE);
                    }
                }
                let unwind = Unwind(g.addr);
                // SAFETY: the region is `alloc_bytes >= 4 * elem_len` bytes, page-aligned (so f32-aligned), allocated by this slab, now
                // non-volatile, and written by nobody else: no pin is alive (pins == 0) and the lock is held for the whole restore.
                let dst = unsafe { std::slice::from_raw_parts_mut(g.addr as *mut f32, self.elem_len) };
                #[cfg(test)]
                if g.inject.panic_restore {
                    dst[..self.elem_len / 2].fill(f32::NAN);
                    panic!("injected restore panic");
                }
                #[cfg(test)]
                {
                    g.restore_calls += 1;
                }
                restore(dst);
                std::mem::forget(unwind);
                g.populated = true;
            }
            g.pins = 1;
            g.pin_ok += 1;
            Some(self.guard(&g))
        }

        fn guard(&self, g: &SlabInner) -> PinGuard<'_> {
            // SAFETY: called with pins >= 1 just counted under the lock: the region is non-volatile (the kernel cannot empty it) and restored,
            // and nobody writes it until the last pin drops; the slice is bound to the guard's lifetime, which ends before that.
            let data = unsafe { std::slice::from_raw_parts(g.addr as *const f32, self.elem_len) };
            PinGuard { slab: self, data }
        }

        pub(super) fn counts(&self) -> SlabCounts {
            let g = self.lock();
            let volatile_now = g.addr != 0 && g.pins == 0 && {
                let (kr, st) = control(g.addr, VM_PURGABLE_GET_STATE, 0);
                kr == KERN_SUCCESS && matches!(st & VM_PURGABLE_STATE_MASK, VM_PURGABLE_VOLATILE | VM_PURGABLE_EMPTY)
            };
            SlabCounts {
                alloc_ok: g.alloc_ok,
                pin_ok: g.pin_ok,
                volatile_ok: g.volatile_ok,
                empty_rebuilds: g.empty_rebuilds,
                fallbacks: g.fallbacks,
                volatile_now,
            }
        }

        /// Reclaim physical pages of an unpinned purgeable slab immediately (`VM_PURGABLE_EMPTY`)
        /// without unmapping the region or altering its accounting (`SEC-3A-04`).
        /// Non-blocking: if another thread holds the slab lock or pins it, returns immediately.
        pub(super) fn empty_if_unpinned(&self) {
            let g = match self.inner.try_lock() {
                Ok(g) => g,
                Err(std::sync::TryLockError::Poisoned(p)) => {
                    let g = p.into_inner();
                    self.inner.clear_poison();
                    g
                }
                Err(std::sync::TryLockError::WouldBlock) => return,
            };
            if g.addr != 0 && g.pins == 0 {
                let _ = control(g.addr, VM_PURGABLE_SET_STATE, VM_PURGABLE_EMPTY);
            }
        }

        #[cfg(test)]
        pub(super) fn inject(&self, f: impl FnOnce(&mut Inject)) {
            f(&mut self.lock().inject)
        }

        #[cfg(test)]
        pub(super) fn restore_calls(&self) -> usize {
            self.lock().restore_calls
        }

        /// Test only: empty the region as the system would under memory pressure (only when unpinned: the system only empties volatile
        /// memory); true when the kernel then reports it empty.
        #[cfg(test)]
        #[allow(dead_code)] // see `inject`
        pub(super) fn force_empty(&self) -> bool {
            let g = self.lock();
            if g.addr == 0 || g.pins > 0 {
                return false;
            }
            let (kr, _) = control(g.addr, VM_PURGABLE_SET_STATE, VM_PURGABLE_EMPTY);
            let (kr2, st) = control(g.addr, VM_PURGABLE_GET_STATE, 0);
            kr == KERN_SUCCESS && kr2 == KERN_SUCCESS && st & VM_PURGABLE_STATE_MASK == VM_PURGABLE_EMPTY
        }

        #[cfg(test)]
        pub(super) fn is_empty_now(&self) -> bool {
            let g = self.lock();
            if g.addr == 0 {
                return false;
            }
            let (kr, st) = control(g.addr, VM_PURGABLE_GET_STATE, 0);
            kr == KERN_SUCCESS && st & VM_PURGABLE_STATE_MASK == VM_PURGABLE_EMPTY
        }

        #[cfg(test)]
        pub(super) fn poison_for_test(&self) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _g = self.inner.lock().unwrap();
                panic!("synthetic slab poison");
            }));
        }

        #[cfg(test)]
        pub(super) fn is_poisoned_for_test(&self) -> bool {
            self.inner.is_poisoned()
        }
    }

    impl Drop for PurgeableSlab {
        fn drop(&mut self) {
            let g = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
            if g.addr != 0 && g.pins == 0 {
                // SAFETY: exactly the region `vm_allocate` returned, deallocated once; no guard can be alive (`&mut self`).
                let _ = unsafe { vm_deallocate(task(), g.addr, g.alloc_bytes) };
            }
        }
    }
}

/// docs/spec/semantic-rerank.md §2.4: the B1 counters of a model (`TinyLm::purgeable_stats`), integers only (no path, no content; not in the C ABI).
/// `slab_count`: int8 matrices (one slab each; 33 for the shipped model: the embedding and 4 per layer). `alloc_ok`: slabs allocated. `pin_ok`:
/// pins granted. `volatile_ok`: times the last pin made a slab volatile again. `empty_rebuilds`: restores because the system had emptied a slab.
/// `fallbacks`: pins refused because a Mach call failed (that product ran on the portable path, or SME direct-mmap for `emb`). `currently_volatile`:
/// slabs the kernel reports volatile or emptied right now (`VM_PURGABLE_GET_STATE`). `logits_sme` / `logits_sme_fallback` / `logits_route_a`:
/// per-model counts of logits multiplications handled by the SME kernel, fallen back from SME (`TPIDR2_EL0 != 0` / `SVL != 64`) to Route A, or
/// dispatched directly to Route A (ITEM-E §3.7 F8).
#[cfg(target_vendor = "apple")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PurgeableStats {
    pub slab_count: usize,
    pub alloc_ok: usize,
    pub pin_ok: usize,
    pub volatile_ok: usize,
    pub empty_rebuilds: usize,
    pub fallbacks: usize,
    pub currently_volatile: usize,
    pub logits_sme: usize,
    pub logits_sme_fallback: usize,
    pub logits_route_a: usize,
}

#[cfg(target_vendor = "apple")]
impl PurgeableStats {
    /// SEC-12: whether B1 really ran rather than falling back silently: at least one slab, no fallback, every slab allocated once, pinned and made
    /// volatile at least once each, and every slab volatile now. The probe and the tests judge with this one function; `Err` names the first
    /// condition that fails.
    pub fn check(&self) -> Result<(), &'static str> {
        let n = self.slab_count;
        if n == 0 {
            return Err("slab_count");
        }
        if self.fallbacks != 0 {
            return Err("fallbacks");
        }
        if self.alloc_ok != n {
            return Err("alloc_ok");
        }
        if self.pin_ok < n {
            return Err("pin_ok");
        }
        if self.volatile_ok < n {
            return Err("volatile_ok");
        }
        if self.currently_volatile != n {
            return Err("currently_volatile");
        }
        Ok(())
    }
}

/// y = tanh(x), elementwise (out of place: vForce is not documented to allow y == x).
fn tanh_into(be: Backend, x: &[f32], y: &mut [f32]) {
    assert!(x.len() == y.len() && x.len() < i32::MAX as usize, "tanh: lengths do not match");
    match be {
        #[cfg(target_vendor = "apple")]
        Backend::Accelerate => with_signals_blocked(|| unsafe { vvtanhf(y.as_mut_ptr(), x.as_ptr(), &(x.len() as i32)) }),
        Backend::Plain => y.iter_mut().zip(x).for_each(|(o, v)| *o = v.tanh()),
    }
}

/// y = exp(x), elementwise, out of place.
fn exp_into(be: Backend, x: &[f32], y: &mut [f32]) {
    assert!(x.len() == y.len() && x.len() < i32::MAX as usize, "exp: lengths do not match");
    match be {
        #[cfg(target_vendor = "apple")]
        Backend::Accelerate => with_signals_blocked(|| unsafe { vvexpf(y.as_mut_ptr(), x.as_ptr(), &(x.len() as i32)) }),
        Backend::Plain => y.iter_mut().zip(x).for_each(|(o, v)| *o = v.exp()),
    }
}

/// Where the `.sjtl` bytes live (`docs/spec/semantic-rerank.md` §2.2, Slice 3B-1 Mode A):
/// - `File(BlockFile)`: open regular file handle read via positioned I/O (`read_direct_exact_at`,
///   bypassing `BlockCache` so hot bigram/lexicon/predidx blocks are never evicted; 0 persistent VMA).
/// - `Mem(Vec<u8>)`: in-memory copy constructed by `TinyLm::parse`.
/// - `Map(Mapped)`: speed first (docs/spec/c-abi.md §5.6): the checked read-only mapping `load_mode` keeps for the model's life, read in place
///   (the int8 matrices from the mapping, on Apple restored into per-matrix `PurgeableSlab`s; `TinyLm::slabs`).
enum SjtlBytes {
    File(crate::block_cache::BlockFile),
    Mem(Vec<u8>),
    Map(crate::mmap::Mapped),
}

impl SjtlBytes {
    #[inline]
    fn is_file(&self) -> bool {
        matches!(self, SjtlBytes::File(_))
    }

    /// The whole file when it is kept mapped (speed first); `None` for the streamed and in-memory forms.
    #[inline]
    fn mapped(&self) -> Option<&[u8]> {
        match self {
            SjtlBytes::Map(m) => Some(m),
            SjtlBytes::File(_) | SjtlBytes::Mem(_) => None,
        }
    }

    #[cfg(test)]
    #[inline]
    fn len(&self) -> usize {
        match self {
            SjtlBytes::File(bf) => bf.len(),
            SjtlBytes::Mem(v) => v.len(),
            SjtlBytes::Map(m) => m.len(),
        }
    }

    #[inline]
    fn read_exact_at(&self, off: usize, dst: &mut [u8]) {
        match self {
            SjtlBytes::File(bf) => bf.read_direct_exact_at(off, dst),
            SjtlBytes::Mem(v) => {
                let Some(slice) = off.checked_add(dst.len()).and_then(|end| v.get(off..end)) else {
                    panic!("{}", crate::block_cache::IO_PANIC_MSG);
                };
                dst.copy_from_slice(slice);
            }
            SjtlBytes::Map(m) => {
                let Some(slice) = off.checked_add(dst.len()).and_then(|end| m.get(off..end)) else {
                    panic!("{}", crate::block_cache::IO_PANIC_MSG);
                };
                dst.copy_from_slice(slice);
            }
        }
    }

    #[cfg(test)]
    fn read_vec(&self, off: usize, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        self.read_exact_at(off, &mut out);
        out
    }

    #[cfg(test)]
    fn read_all_for_test(&self) -> Vec<u8> {
        self.read_vec(0, self.len())
    }
}

/// A 2-D weight matrix as the file stores it, `rows` x `cols` row-major.
struct Matrix {
    rows: usize,
    cols: usize,
    w: Weights,
}

enum Weights {
    /// wtype 0 (test and golden files, never shipped): the f32 values, copied out of the file and checked finite.
    F32(Vec<f32>),
    /// wtype 1: the int8 rows stay in the file (`at`, rows * cols bytes into `TinyLm::raw`, read on demand
    /// via positioned I/O into `WeightScratchSlot`); the per-row scales are copied to the heap (never a `&[f32]`
    /// cast of the bytes, which need not be aligned) and were checked so that every int8 value restores finite.
    Q8 {
        at: usize,
        scales: Vec<f32>,
    },
}

/// Immutable layout of a speed-first `PurgeableSlab` (ITEM-E §3.7 F8a): chosen once at model load and never mixed.
#[cfg(target_vendor = "apple")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlabKind {
    /// Expanded row-major `f32` matrix (`rows * cols` elements) for `cblas_sgemm`.
    F32Dense,
    /// Prepacked int8 SME panel (`[n_panels, cols, 64]` bytes stored as `panel_bytes / 4` f32s).
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    SmeQ8Panel,
}

/// Speed first on Apple (docs/spec/semantic-rerank.md §2.4, B1): one purgeable slab per int8 matrix, in file order (the embedding, then each
/// layer's qkv, proj, fc1 and fc2), holding that matrix restored (or the embedding packed for SME), volatile between uses. `None` entries are
/// f32 matrices (test files), which `gemm` reads as they are.
#[cfg(target_vendor = "apple")]
struct MappedSlabs {
    slabs: Vec<Option<(purgeable::PurgeableSlab, SlabKind)>>,
}

struct Layer {
    ln1_w: Vec<f32>,
    ln1_b: Vec<f32>,
    qkv_w: Matrix,
    qkv_b: Vec<f32>,
    proj_w: Matrix,
    proj_b: Vec<f32>,
    ln2_w: Vec<f32>,
    ln2_b: Vec<f32>,
    fc1_w: Matrix,
    fc1_b: Vec<f32>,
    fc2_w: Matrix,
    fc2_b: Vec<f32>,
}

/// Growable `f32` scratch buffer:
/// - On Unix (`#[cfg(unix)]`): backed by demand-zeroed `AnonBuf<f32>` (`mmap(MAP_PRIVATE | MAP_ANON)`
///   / `munmap`), falling back to lazy `Vec<f32>` only if `AnonBuf::try_new_zeroed` returns `None`.
///   Reserving capacity touches zero physical pages beyond the historical high-water mark, and
///   dropping `Scratch` on `trim_memory()` unmaps 100% of its pages from `phys_footprint`
///   immediately without touching Apple `xzone_malloc`'s Deferred Reclaim ring.
/// - On non-Unix (Windows): backed by lazy `Vec<f32>` (`Vec::new()`, omitting upfront worst-case
///   `try_reserve(cap)` because Windows commits `HeapAlloc`/`VirtualAlloc` capacity eagerly into
///   `PrivateUsage`), growing via `resize(need, 0.0)` only to the actual touched high-water mark.
enum ScratchStorage {
    #[cfg(unix)]
    Anon(crate::mmap::AnonBuf<f32>),
    Heap(Vec<f32>),
}

impl ScratchStorage {
    #[inline]
    fn cap(&self) -> usize {
        match self {
            #[cfg(unix)]
            ScratchStorage::Anon(a) => a.len(),
            ScratchStorage::Heap(v) => v.len(),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[f32] {
        match self {
            #[cfg(unix)]
            ScratchStorage::Anon(a) => a.as_slice(),
            ScratchStorage::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [f32] {
        match self {
            #[cfg(unix)]
            ScratchStorage::Anon(a) => a.as_mut_slice(),
            ScratchStorage::Heap(v) => v.as_mut_slice(),
        }
    }
}

struct ScratchBuf {
    storage: ScratchStorage,
    len: usize,
}

impl ScratchBuf {
    /// Lazy heap backing (`Vec::new()` + optional fallible `try_reserve(cap)`, `len == 0`) so
    /// untouched reserved capacity is never zero-written upfront. `with_capacity` passes `None`
    /// on non-Unix (Windows) to avoid eager `VirtualAlloc` commit into `PrivateUsage`, and on Unix
    /// when falling back after `AnonBuf::try_new_zeroed` returns `None`.
    fn with_heap_capacity(cap: Option<usize>) -> Self {
        let mut v = Vec::new();
        if let Some(n) = cap {
            let _ = v.try_reserve(n);
        }
        Self { storage: ScratchStorage::Heap(v), len: 0 }
    }

    fn with_capacity(cap: Option<usize>) -> Self {
        #[cfg(unix)]
        {
            let storage = match cap {
                Some(n) if n > 0 => match crate::mmap::AnonBuf::try_new_zeroed(n) {
                    Some(a) => ScratchStorage::Anon(a),
                    None => return Self::with_heap_capacity(None),
                },
                _ => ScratchStorage::Anon(crate::mmap::AnonBuf::try_new_zeroed(0).expect("zero-len AnonBuf")),
            };
            Self { storage, len: 0 }
        }
        #[cfg(not(unix))]
        {
            let _ = cap;
            Self::with_heap_capacity(None)
        }
    }

    fn grow_to(&mut self, need: usize) {
        match &mut self.storage {
            #[cfg(unix)]
            ScratchStorage::Anon(a) => {
                if need <= a.len() {
                    return;
                }
                let new_cap = need.max(a.len().saturating_mul(2));
                if let Some(mut next) = crate::mmap::AnonBuf::try_new_zeroed(new_cap) {
                    if self.len > 0 {
                        next[..self.len].copy_from_slice(&a[..self.len]);
                    }
                    self.storage = ScratchStorage::Anon(next);
                } else {
                    let mut v = a[..self.len].to_vec();
                    v.resize(need, 0.0);
                    self.storage = ScratchStorage::Heap(v);
                }
            }
            ScratchStorage::Heap(v) => {
                if need > v.len() {
                    v.resize(need, 0.0);
                }
            }
        }
    }

    #[inline]
    fn ensure_len(&mut self, need: usize) -> &mut [f32] {
        if need > self.storage.cap() {
            self.grow_to(need);
        }
        if self.len < need {
            self.len = need;
        }
        &mut self.storage.as_mut_slice()[..need]
    }

    #[cfg(test)]
    fn resize(&mut self, new_len: usize, val: f32) {
        if new_len > self.storage.cap() {
            self.grow_to(new_len);
        }
        if new_len > self.len {
            self.storage.as_mut_slice()[self.len..new_len].fill(val);
        }
        self.len = new_len;
    }
}

impl std::ops::Deref for ScratchBuf {
    type Target = [f32];
    #[inline]
    fn deref(&self) -> &[f32] {
        &self.storage.as_slice()[..self.len]
    }
}

impl std::ops::DerefMut for ScratchBuf {
    #[inline]
    fn deref_mut(&mut self) -> &mut [f32] {
        &mut self.storage.as_mut_slice()[..self.len]
    }
}

/// Reusable per-model inference working memory (`docs/spec/semantic-rerank.md` §2.4,
/// `docs/spec/privacy.md` §5.2).
///
/// Intentionally does NOT implement `Debug` (`docs/spec/c-abi.md` §7). Backed by demand-zeroed
/// `AnonBuf<f32>` on Unix (unmapping 100% on `Drop`) and lazy-resized `Vec<f32>` on non-Unix, grown
/// monotonically via `ensure_len` so pages beyond the historical high-water mark are never touched.
struct Scratch {
    x: ScratchBuf,
    ln: ScratchBuf,
    proj: ScratchBuf,
    rows: ScratchBuf,
    big: ScratchBuf,
    kv: ScratchBuf,
    /// docs/spec/prediction.md §3.3 step 8: the prediction row's prefix cache, made by `ll_pred_at` in the row's scratch only; `None` in the rerank
    /// jobs' scratch and in a temporary one.
    pred: Option<PredCache>,
    /// docs/spec/semantic-rerank.md §2.4: the rows the last rerank calls computed, with their tokens; in the rerank jobs' scratch only.
    tree: Option<rerank_tree::RerankTree>,
}

/// docs/spec/prediction.md §3.3 step 8: the prefix the row's last call computed, kept for the next call. Its tokens (`f32::from_bits`), `len` of them;
/// per layer its K rows then its V rows (`ctx * d` each); the residual of every row after the last layer. `epoch`: the `TinyLm::pred_epoch` its text
/// belongs to (docs/spec/privacy.md §5.2).
struct PredCache {
    toks: ScratchBuf,
    kv: ScratchBuf,
    x: ScratchBuf,
    len: usize,
    /// The rows written since the last `forget`: the longest prefix kept since then, not the current one (a shorter prefix leaves the longer one's
    /// last rows in place, and a call that stops part way has written residuals with `len` at 0).
    written: usize,
    d: usize,
    ctx_d: usize,
    epoch: u64,
}

impl PredCache {
    fn new(n_layers: usize, d: usize, ctx: usize, epoch: u64) -> Self {
        Self {
            toks: ScratchBuf::with_capacity(Some(ctx)),
            kv: ScratchBuf::with_capacity(n_layers.checked_mul(2).and_then(|n| n.checked_mul(ctx)).and_then(|n| n.checked_mul(d))),
            x: ScratchBuf::with_capacity(ctx.checked_mul(d)),
            len: 0,
            written: 0,
            d,
            ctx_d: mul_checked(ctx, d),
            epoch,
        }
    }

    /// docs/spec/privacy.md §5.2: the kept prefix is no longer reused, and everything it was computed into is overwritten with zeros: every token slot
    /// ever written (up to `ctx`), and the K, V and residual rows written since the last time (the text can be worked out from them too).
    fn forget(&mut self) {
        self.len = 0;
        let n = self.toks.len;
        if n > 0 {
            let toks = self.toks.ensure_len(n);
            toks.fill(0.0);
            // The zeros are written even when the buffer is freed right after (`Drop`).
            std::hint::black_box(toks);
        }
        let rows = std::mem::take(&mut self.written) * self.d;
        if rows > 0 {
            for part in [&mut self.kv, &mut self.x] {
                for block in part.chunks_mut(self.ctx_d) {
                    let end = rows.min(block.len());
                    block[..end].fill(0.0);
                }
                std::hint::black_box(&mut **part);
            }
        }
    }

    /// Slots of the tokens, and numbers of the K, V and residual rows, that are not zero.
    #[cfg(any(test, feature = "kept-probe"))]
    fn non_zero(&self) -> (usize, usize) {
        let count = |b: &ScratchBuf| b.iter().filter(|v| v.to_bits() != 0).count();
        (count(&self.toks), count(&self.kv) + count(&self.x))
    }
}

/// docs/spec/privacy.md §5.2: every way the cache goes (`trim_memory`, `drop_on_return`, the model's release, an unwinding panic) zeroes its tokens
/// and its rows before the memory is given back.
impl Drop for PredCache {
    fn drop(&mut self) {
        self.forget();
        #[cfg(test)]
        prefix_kv_counter::PRED_DROPPED.with(|c| {
            let (toks, values) = self.non_zero();
            c.set(Some((self.toks.len, toks + values)));
        });
    }
}

/// Test hooks: one closure per place in a prediction row job, run once by the next job on this thread.
#[cfg(test)]
pub(crate) mod row_hook {
    use std::cell::RefCell;

    #[derive(Clone, Copy)]
    pub(crate) enum At {
        /// After the job's check for a newer row, before the model compares the epoch.
        LiveChecked,
        /// With the row's scratch on loan: the prefix is computed and not kept yet.
        PrefixComputed,
    }

    type Hook = Option<Box<dyn FnOnce()>>;
    thread_local! {
        static HOOKS: RefCell<[Hook; 2]> = const { RefCell::new([None, None]) };
    }

    pub(crate) fn set(at: At, f: impl FnOnce() + 'static) {
        HOOKS.with(|h| h.borrow_mut()[at as usize] = Some(Box::new(f)));
    }

    pub(crate) fn is_set(at: At) -> bool {
        HOOKS.with(|h| h.borrow()[at as usize].is_some())
    }

    pub(crate) fn clear() {
        HOOKS.with(|h| *h.borrow_mut() = [None, None]);
    }

    pub(crate) fn fire(at: At) {
        let f = HOOKS.with(|h| h.borrow_mut()[at as usize].take());
        if let Some(f) = f {
            f();
        }
    }
}

/// The row's cache in a scratch the caller made it in (`shared_prefix_ll` uses it only when `ll_pred_at` made it).
fn pc(p: &mut Option<PredCache>) -> &mut PredCache {
    p.as_mut().expect("prediction cache made by ll_pred_at")
}

/// docs/spec/privacy.md §5.2: the row's cache keeps only the text of the current epoch `now`; after a panic nothing in it is trusted.
fn sync_pred(g: &mut Option<Scratch>, now: u64) {
    if let Some(t) = g.as_mut().and_then(|s| s.tree.as_mut()) {
        t.sync(now);
    }
    if let Some(c) = g.as_mut().and_then(|s| s.pred.as_mut()) {
        if c.epoch != now || std::thread::panicking() {
            c.forget();
            c.epoch = now;
        }
    }
}

/// docs/spec/privacy.md §5.2: forget the row's cache now if the slot is free (a poisoned one too); when it is in use, its loan does it on return.
/// Whatever the cache's epoch: another clear may move the epoch on while this one holds the lock, and is then turned away.
/// A `trim_memory` that finds the slot held here arms `drop_on_return`; checked once unlocked, so it is not lost.
fn forget_pred_in(slot: &ScratchSlot, epoch: &std::sync::atomic::AtomicU64) {
    forget_pred_in_with_hook(slot, epoch, || {});
}

/// `forget_pred_in`, calling `held` while it holds the slot (a test trims there).
fn forget_pred_in_with_hook(slot: &ScratchSlot, epoch: &std::sync::atomic::AtomicU64, held: impl FnOnce()) {
    let mut g = match slot.cell.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => {
            let g = p.into_inner();
            slot.cell.clear_poison();
            g
        }
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if let Some(c) = g.as_mut().and_then(|s| s.pred.as_mut()) {
        c.forget();
        c.epoch = epoch.load(std::sync::atomic::Ordering::SeqCst);
    }
    if let Some(s) = g.as_mut() {
        // A rerank may already have populated the new epoch before we got the lock. Another clear
        // can then advance it again and lose its try_lock here. Drop even a matching tree, as for PredCache.
        s.tree = None;
    }
    held();
    drop(g);
    if slot.drop_on_return.swap(false, std::sync::atomic::Ordering::SeqCst) {
        slot.drop_or_arm();
    }
}

fn mul_checked(a: usize, b: usize) -> usize {
    a.checked_mul(b).expect("tinylm scratch size overflow")
}

fn ensure_len(buf: &mut ScratchBuf, need: usize) -> &mut [f32] {
    buf.ensure_len(need)
}

impl Scratch {
    fn new(n_layers: usize, d: usize, ctx: usize, v: usize) -> Self {
        let max_rows = BATCH.checked_mul(ctx);
        let max_score_rows = ctx.checked_sub(1).and_then(|c| BATCH.checked_mul(c));
        let x_cap = max_rows.and_then(|r| r.checked_mul(d));
        let rows_cap = max_score_rows.and_then(|r| r.checked_mul(d));
        let big_hidden_cap = x_cap.and_then(|rd| rd.checked_mul(12));
        let big_logits_cap = max_score_rows.and_then(|r| r.checked_mul(v));
        let big_cap = big_hidden_cap.zip(big_logits_cap).map(|(a, b)| a.max(b));
        let kv_cap = n_layers
            .checked_mul(2)
            .and_then(|n| max_rows.and_then(|r| n.checked_mul(r)))
            .and_then(|nr| nr.checked_mul(d));
        Self {
            x: ScratchBuf::with_capacity(x_cap),
            ln: ScratchBuf::with_capacity(x_cap),
            proj: ScratchBuf::with_capacity(x_cap),
            rows: ScratchBuf::with_capacity(rows_cap),
            big: ScratchBuf::with_capacity(big_cap),
            kv: ScratchBuf::with_capacity(kv_cap),
            pred: None,
            tree: None,
        }
    }
}

/// docs/spec/prediction.md §3.3 step 8: one rerank job counted in its model's `rerank_pending` from the moment it is made until it has run (`release`),
/// or until it is dropped unrun (replaced, discarded, or a panic unwinding it), so the prediction row gives the rerank the model first.
pub struct RerankPending {
    model: std::sync::Arc<TinyLm>,
    held: std::sync::atomic::AtomicBool,
    /// The model's `pred_epoch` when the job was made: what a job outliving the left text computed is not kept.
    epoch: u64,
}

impl RerankPending {
    pub fn new(model: &std::sync::Arc<TinyLm>) -> Self {
        model.rerank_pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self { model: model.clone(), held: std::sync::atomic::AtomicBool::new(true), epoch: model.pred_epoch() }
    }

    /// The model's `pred_epoch` when the job was made.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// No longer counted. Once; later calls and the drop do nothing.
    pub fn release(&self) {
        if self.held.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.model.rerank_pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The end of every run of the job (it may run again): `release`, and when the left text was cleared since the job was made, the rows the run just
    /// kept are forgotten. Not in `release`: dropping a job that ran long ago must not take the rows of the next composition.
    pub fn ran(&self) {
        self.release();
        if self.epoch != self.model.pred_epoch() {
            self.model.forget_rerank_tree();
        }
    }
}

impl Drop for RerankPending {
    fn drop(&mut self) {
        self.release();
    }
}

/// One reusable model-owned scratch and its trim flag (SEC-3A-01): the rerank jobs' `TinyLm::scratch` and the prediction row's `TinyLm::pred_scratch`
/// (docs/spec/prediction.md §3.3 step 8). Derefs to the mutex, so the lock calls read as on a plain `Mutex<Option<Scratch>>`.
struct ScratchSlot {
    cell: std::sync::Mutex<Option<Scratch>>,
    /// SEC-3A-01: set by `trim_memory()` before `try_lock()` so an in-flight `ScratchLoan` drops
    /// the scratch on return if `trim_memory()` observed `WouldBlock`.
    drop_on_return: std::sync::atomic::AtomicBool,
}

impl ScratchSlot {
    fn new() -> Self {
        Self { cell: std::sync::Mutex::new(None), drop_on_return: std::sync::atomic::AtomicBool::new(false) }
    }

    /// SEC-3A-01: drop the scratch now when idle, else arm `drop_on_return` for the loan that holds it.
    fn drop_or_arm(&self) {
        self.drop_on_return.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.cell.try_lock() {
            Ok(mut g) => {
                *g = None;
                self.drop_on_return.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let mut g = p.into_inner();
                *g = None;
                self.cell.clear_poison();
                self.drop_on_return.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
    }

    #[cfg(test)]
    fn has(&self) -> bool {
        match self.cell.try_lock() {
            Ok(g) => g.is_some(),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().is_some(),
            Err(std::sync::TryLockError::WouldBlock) => true,
        }
    }
}

impl std::ops::Deref for ScratchSlot {
    type Target = std::sync::Mutex<Option<Scratch>>;
    fn deref(&self) -> &Self::Target {
        &self.cell
    }
}

enum ScratchLoan<'a> {
    Locked {
        slot: &'a ScratchSlot,
        guard: Option<std::sync::MutexGuard<'a, Option<Scratch>>>,
        /// The owning slot's epoch (`pred_epoch` for the row, `tree_epoch` for reranking). Forget stale entries when returning the loan.
        pred_epoch: Option<&'a std::sync::atomic::AtomicU64>,
    },
    Temp(Scratch),
}

impl ScratchLoan<'_> {
    fn as_mut(&mut self) -> &mut Scratch {
        match self {
            ScratchLoan::Locked { guard, .. } => guard.as_mut().and_then(|g| g.as_mut()).expect("tinylm scratch initialized on lock"),
            ScratchLoan::Temp(s) => s,
        }
    }
}

impl Drop for ScratchLoan<'_> {
    fn drop(&mut self) {
        // SEC-3A-01: unwind-safe (zero unwrap/expect). If `trim_memory()` raced while we held the
        // lock, drop the scratch before unlocking; then recheck after unlocking with SeqCst so a
        // `trim_memory()` arriving between the first check and unlock cannot lose its trim.
        if let ScratchLoan::Locked { slot, guard, pred_epoch } = self {
            if let Some(mut g) = guard.take() {
                if slot.drop_on_return.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    *g = None;
                    drop(g);
                    return;
                }
                // docs/spec/privacy.md §5.2, the same pattern: an engine cleared its left text while the row held the scratch (or the call is
                // unwinding): forget the cache before unlocking, and recheck after unlocking.
                let seen = pred_epoch.map(|at| {
                    let now = at.load(std::sync::atomic::Ordering::SeqCst);
                    sync_pred(&mut g, now);
                    now
                });
                drop(g);
                if let (Some(at), Some(seen)) = (*pred_epoch, seen) {
                    if at.load(std::sync::atomic::Ordering::SeqCst) != seen {
                        forget_pred_in(slot, at);
                    }
                }
                if slot.drop_on_return.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    slot.drop_or_arm();
                }
            }
        }
    }
}

/// Growable `u8` scratch buffer for streaming read-only Q8 model weights (`SEC-3B-05`):
/// - On Unix (`#[cfg(unix)]`): backed by demand-zeroed `AnonBuf<u8>` so `trim_memory()` unmaps
///   immediately and never leaves freed buffers in macOS `xzone_malloc` Deferred Reclaim.
/// - On non-Unix (Windows) or Unix `mmap` fallback: backed by `Vec<u8>`.
enum ScratchStorageU8 {
    #[cfg(unix)]
    Anon(crate::mmap::AnonBuf<u8>),
    Heap(Vec<u8>),
}

impl ScratchStorageU8 {
    #[inline]
    fn cap(&self) -> usize {
        match self {
            #[cfg(unix)]
            ScratchStorageU8::Anon(a) => a.len(),
            ScratchStorageU8::Heap(v) => v.len(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            #[cfg(unix)]
            ScratchStorageU8::Anon(a) => a.as_mut_slice(),
            ScratchStorageU8::Heap(v) => v.as_mut_slice(),
        }
    }
}

struct ScratchBufU8 {
    storage: ScratchStorageU8,
}

impl ScratchBufU8 {
    fn with_heap_capacity(cap: Option<usize>) -> Self {
        let mut v = Vec::new();
        if let Some(n) = cap {
            let _ = v.try_reserve(n);
        }
        Self { storage: ScratchStorageU8::Heap(v) }
    }

    fn with_capacity(cap: Option<usize>) -> Self {
        #[cfg(unix)]
        {
            let storage = match cap {
                Some(n) if n > 0 => match crate::mmap::AnonBuf::try_new_zeroed(n) {
                    Some(a) => ScratchStorageU8::Anon(a),
                    None => return Self::with_heap_capacity(None),
                },
                _ => ScratchStorageU8::Anon(crate::mmap::AnonBuf::try_new_zeroed(0).expect("zero-len AnonBuf")),
            };
            Self { storage }
        }
        #[cfg(not(unix))]
        {
            Self::with_heap_capacity(cap)
        }
    }

    fn grow_to(&mut self, need: usize) {
        match &mut self.storage {
            #[cfg(unix)]
            ScratchStorageU8::Anon(a) => {
                if need <= a.len() {
                    return;
                }
                let new_cap = need.max(a.len().saturating_mul(2));
                if let Some(next) = crate::mmap::AnonBuf::try_new_zeroed(new_cap) {
                    self.storage = ScratchStorageU8::Anon(next);
                } else {
                    self.storage = ScratchStorageU8::Heap(vec![0u8; need]);
                }
            }
            ScratchStorageU8::Heap(v) => {
                if need > v.len() {
                    v.resize(need, 0);
                }
            }
        }
    }

    #[inline]
    fn ensure_len(&mut self, need: usize) -> &mut [u8] {
        if need > self.storage.cap() {
            self.grow_to(need);
        }
        &mut self.storage.as_mut_slice()[..need]
    }
}

/// Reusable per-model weight streaming working memory (`docs/spec/privacy.md` §5.2, `SEC-3B-01`, `SEC-3B-05`).
///
/// Strictly holds static read-only model weight bytes / restored f32 weights ONLY — NEVER user-derived
/// activations or logits (`c_chunk` stays strictly local on the caller's stack/heap and drops before return).
/// Intentionally does NOT implement `Debug`.
struct WeightScratch {
    q_buf: ScratchBufU8,
    #[cfg(target_vendor = "apple")]
    w_f32: ScratchBuf,
}

impl WeightScratch {
    fn new(d: usize) -> Self {
        let mat_elems = d.checked_mul(d).and_then(|dd| dd.checked_mul(4));
        Self {
            q_buf: ScratchBufU8::with_capacity(mat_elems),
            // Both users restore at most `W_F32_BLOCK_BYTES` at a time (`mul_cols`, `mul_logits_route_a_stream`).
            #[cfg(target_vendor = "apple")]
            w_f32: ScratchBuf::with_capacity(Some(W_F32_BLOCK_BYTES / 4)),
        }
    }
}

/// Reusable model-owned weight streaming scratch and its trim flag (`SEC-3B-05`).
/// Mirrors `ScratchSlot`: non-blocking `try_lock`, unwind-safe `drop_on_return`, and `Poisoned` reset.
struct WeightScratchSlot {
    cell: std::sync::Mutex<Option<WeightScratch>>,
    drop_on_return: std::sync::atomic::AtomicBool,
}

impl WeightScratchSlot {
    fn new() -> Self {
        Self {
            cell: std::sync::Mutex::new(None),
            drop_on_return: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn drop_or_arm(&self) {
        self.drop_on_return.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.cell.try_lock() {
            Ok(mut g) => {
                *g = None;
                self.drop_on_return.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let mut g = p.into_inner();
                *g = None;
                self.cell.clear_poison();
                self.drop_on_return.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
    }

    #[cfg(test)]
    fn has(&self) -> bool {
        match self.cell.try_lock() {
            Ok(g) => g.is_some(),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().is_some(),
            Err(std::sync::TryLockError::WouldBlock) => true,
        }
    }

    #[cfg(test)]
    fn poison_for_test(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = self.cell.lock().unwrap();
            *g = Some(WeightScratch::new(64));
            panic!("synthetic weight_scratch poison");
        }));
    }

    #[cfg(test)]
    fn is_poisoned_for_test(&self) -> bool {
        self.cell.is_poisoned()
    }
}

enum WeightScratchLoan<'a> {
    Locked {
        slot: &'a WeightScratchSlot,
        guard: Option<std::sync::MutexGuard<'a, Option<WeightScratch>>>,
    },
    Temp(WeightScratch),
}

impl WeightScratchLoan<'_> {
    fn as_mut(&mut self) -> &mut WeightScratch {
        match self {
            WeightScratchLoan::Locked { guard, .. } => {
                guard.as_mut().and_then(|g| g.as_mut()).expect("tinylm weight scratch initialized on lock")
            }
            WeightScratchLoan::Temp(s) => s,
        }
    }
}

impl Drop for WeightScratchLoan<'_> {
    fn drop(&mut self) {
        if let WeightScratchLoan::Locked { slot, guard } = self {
            if let Some(mut g) = guard.take() {
                if slot.drop_on_return.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    *g = None;
                    drop(g);
                    return;
                }
                drop(g);
                if slot.drop_on_return.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    slot.drop_or_arm();
                }
            }
        }
    }
}

const HAN_START: usize = 0x4E00;
const HAN_END: usize = 0x9FFF;
const HAN_LEN: usize = HAN_END - HAN_START + 1;

/// Compact vocabulary lookup table (`CORE-HEAP-SLIM-1` §1.3): direct `u16` array for `U+4E00..=U+9FFF`
/// (using `0` / `PAD` as the absent sentinel, since character ids start at `3` and `MAX_V = 65_536` fits
/// max id `65_535 == u16::MAX`), plus sorted `(char, u16)` fallback for all other scalar values.
struct CharIdTable {
    han: Box<[u16; HAN_LEN]>,
    extra: Box<[(char, u16)]>,
}

impl CharIdTable {
    fn from_chars(chars: impl IntoIterator<Item = char>) -> Option<CharIdTable> {
        let mut han: Box<[u16; HAN_LEN]> = vec![0u16; HAN_LEN].into_boxed_slice().try_into().ok()?;
        let mut extra: Vec<(char, u16)> = Vec::new();
        for (i, c) in chars.into_iter().enumerate() {
            let id = u16::try_from(i.checked_add(3)?).ok()?;
            let u = c as usize;
            if (HAN_START..=HAN_END).contains(&u) {
                let slot = &mut han[u - HAN_START];
                if *slot != 0 {
                    return None;
                }
                *slot = id;
            } else {
                extra.push((c, id));
            }
        }
        extra.sort_unstable_by_key(|&(c, _)| c);
        if extra.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        extra.shrink_to_fit();
        Some(CharIdTable { han, extra: extra.into_boxed_slice() })
    }

    #[inline]
    fn id_of(&self, c: char) -> u32 {
        let u = c as usize;
        if (HAN_START..=HAN_END).contains(&u) {
            let id = self.han[u - HAN_START];
            if id != 0 { id as u32 } else { UNK }
        } else {
            self.extra.binary_search_by_key(&c, |&(ch, _)| ch).map_or(UNK, |i| self.extra[i].1 as u32)
        }
    }
}

pub struct TinyLm {
    n_head: usize,
    pub(crate) d: usize,
    ctx: usize,
    /// (alpha, tau, delta) per `RerankLevel` (indexed by its code); version 1 files have delta 0, and version 1 and 2 files repeat
    /// the standard triple for all three levels.
    chat: [(f64, f64, f64); 3],
    formal: [(f64, f64, f64); 3],
    /// A version 3 or 4 file (its own conservative and aggressive triples).
    levels: bool,
    ng_sha: [u8; 32],
    /// SHA-256 (hex) of the file `load_paired` read, made right there from the exact bytes it parsed; empty for a model made by `parse` or
    /// `load`, which the colloquial term never pairs with.
    file_sha: String,
    /// Version 4: the SHA-256 of the side file it was tuned with; `None` for all zero and for versions 1 to 3.
    kn_sha: Option<[u8; 32]>,
    /// Version 5: the declared left-context length L (characters); `None` for versions 1 to 4.
    left_len: Option<usize>,
    /// Version 6/7 with the boundary flag: the policy-key threshold K (Han characters); `None` otherwise.
    /// `[SEP]` is id `V - 2` when `use_eos` is set (SJTL0007), else id `V - 1` (SJTL0006).
    boundary_k: Option<usize>,
    /// Version 7 (`SJTL0007`, `flags = 3`): trailing `[EOS]` at id `V - 1` is appended and scored on rerank sequences,
    /// while prediction-bar scoring (`ll_pred_at`) omits `[EOS]` and keeps `[SEP]` at `V - 2`.
    use_eos: bool,
    ids: CharIdTable,
    /// The vocabulary size V (rows of `emb`).
    v: usize,
    emb: Matrix,
    /// ctx x d, restored to f32 at parse (128 KiB for the shipped model).
    pos: Vec<f32>,
    lnf_w: Vec<f32>,
    lnf_b: Vec<f32>,
    layers: Vec<Layer>,
    /// ITEM-E §3.7 F8 / F8a: immutable logits backend chosen once at model construction.
    logits_backend: LogitsBackend,
    #[cfg(target_vendor = "apple")]
    logits_sme: std::sync::atomic::AtomicUsize,
    #[cfg(target_vendor = "apple")]
    logits_sme_fallback: std::sync::atomic::AtomicUsize,
    #[cfg(target_vendor = "apple")]
    logits_route_a: std::sync::atomic::AtomicUsize,
    /// Test-only count of `mul_logits_route_a_stream` calls, so a test can tell the Route A chunks ran (the SME fallback does
    /// not count in `logits_route_a`).
    #[cfg(all(test, target_vendor = "apple"))]
    route_a_stream_calls: std::sync::atomic::AtomicUsize,
    /// Test-only fault injection for runtime SME error codes (`0` none, `1` TPIDR2, `2` SVL).
    #[cfg(all(test, target_arch = "aarch64", target_os = "macos"))]
    inject_sme_error: std::sync::atomic::AtomicU8,
    /// Reusable per-model inference working memory (`docs/spec/semantic-rerank.md` §2.4,
    /// `docs/spec/privacy.md` §5.2). Lazily created on the first scored forward pass;
    /// dropped with the model or reclaimed by `TinyLm::trim_memory`.
    scratch: ScratchSlot,
    /// docs/spec/prediction.md §3.3 step 8: the prediction row's own scratch (`ll_pred`), made on first use; never lent to a rerank job; reclaimed by
    /// `TinyLm::trim_memory` like `scratch`.
    pred_scratch: ScratchSlot,
    /// Reusable per-model weight streaming buffers (static model weights only; `SEC-3B-01`, `SEC-3B-05`).
    /// Reclaimed by `TinyLm::trim_memory` alongside `scratch` and `pred_scratch`.
    weight_scratch: WeightScratchSlot,
    /// docs/spec/prediction.md §3.3 step 8: how many rerank jobs (of every engine sharing this model) are planned, waiting or running (`RerankPending`).
    rerank_pending: std::sync::atomic::AtomicUsize,
    /// docs/spec/privacy.md §5.2: moves on every `forget_pred_prefix`; the row's cache keeps only this epoch's text, and a row job planned in an
    /// earlier one does not run the model.
    pred_epoch: std::sync::atomic::AtomicU64,
    /// The same for the rerank jobs' kept rows; moves as well when a job made before the text was cleared has run after it.
    tree_epoch: std::sync::atomic::AtomicU64,
    /// Speed first on Apple: the per-matrix purgeable slabs (`MappedSlabs`); `None` in memory first and for in-memory models.
    #[cfg(target_vendor = "apple")]
    slabs: Option<MappedSlabs>,
    /// The file the int8 matrices point into; declared last so it outlives nothing that reads it.
    raw: SjtlBytes,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The tensor part of the file, read front to back. `ok` turns false on a non-finite value; the length was checked up front.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
    int8: bool,
    ok: bool,
}

impl Cursor<'_> {
    fn f32s(&mut self, n: usize) -> Vec<f32> {
        let out: Vec<f32> = self.b[self.at..self.at + 4 * n].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        self.at += 4 * n;
        self.ok &= out.iter().all(|x| x.is_finite());
        out
    }
    /// The per-row scales of an int8 matrix: finite, and finite times 128 (SEC-08: `i8::MIN` is -128, so a scale near `f32::MAX / 127` that 127
    /// keeps finite would still restore -128 to -inf); every int8 value then restores to a finite f32.
    fn scales(&mut self, rows: usize) -> Vec<f32> {
        let s = self.f32s(rows);
        self.ok &= s.iter().all(|s| (128.0_f32 * s).is_finite());
        s
    }
    /// A 2-D matrix: f32 copied out; int8 left in the file (its offset) with its scales on the heap.
    fn mat(&mut self, rows: usize, cols: usize) -> Matrix {
        let w = if self.int8 {
            let at = self.at;
            self.at += rows * cols;
            let scales = self.scales(rows);
            Weights::Q8 { at, scales }
        } else {
            Weights::F32(self.f32s(rows * cols))
        };
        Matrix { rows, cols, w }
    }
    /// A 2-D matrix restored to f32 on the heap (`pos`): int8 as `(q as i8 as f32) * scale` per row (the f32 product int8check.dequant takes).
    fn dense(&mut self, rows: usize, cols: usize) -> Vec<f32> {
        if !self.int8 {
            return self.f32s(rows * cols);
        }
        let at = self.at;
        self.at += rows * cols;
        let scales = self.scales(rows);
        let mut out = vec![0f32; rows * cols];
        restore_rows(&self.b[at..at + rows * cols], &scales, cols, &mut out);
        out
    }
}

/// The exact length of a file of these sizes (`int8`: wtype 1), in u64 with every step checked: `None` when it does not even fit in 64 bits.
/// u64, not usize, so a 32-bit target cannot wrap a huge header back to a small length that a short file matches (SEC-05); the caller compares
/// it with the file's length as u64.
#[allow(clippy::too_many_arguments)]
fn sjtl_len(header: usize, n_chars: usize, n_layer: usize, d: usize, ctx: usize, v: usize, int8: bool) -> Option<u64> {
    let u = |x: usize| x as u64;
    let (d, four) = (u(d), 4u64);
    let mat = |r: u64, c: u64| -> Option<u64> {
        let rc = r.checked_mul(c)?;
        if int8 { rc.checked_add(r.checked_mul(four)?) } else { rc.checked_mul(four) }
    };
    let vec = |n: u64| n.checked_mul(four);
    let layer = [
        vec(d.checked_mul(4)?)?,                          // ln1_w, ln1_b, ln2_w, ln2_b
        mat(d, d.checked_mul(3)?)?,                       // qkv_w
        vec(d.checked_mul(3)?)?,                          // qkv_b
        mat(d, d)?,                                       // proj_w
        vec(d)?,                                          // proj_b
        mat(d, d.checked_mul(4)?)?,                       // fc1_w
        vec(d.checked_mul(4)?)?,                          // fc1_b
        mat(d.checked_mul(4)?, d)?,                       // fc2_w
        vec(d)?,                                          // fc2_b
    ]
    .into_iter()
    .try_fold(0u64, u64::checked_add)?;
    [u(header), vec(u(n_chars))?, mat(u(v), d)?, mat(u(ctx), d)?, vec(d.checked_mul(2)?)?, u(n_layer).checked_mul(layer)?]
        .into_iter()
        .try_fold(0u64, u64::checked_add)
}

/// Validated `.sjtl` metadata and 1D/F32 tensors returned by `TinyLm::parse_bytes_only` before
/// binding either `SjtlBytes::File(BlockFile)` (0-VMA) or `SjtlBytes::Mem(Vec<u8>)`.
struct ParsedSjtl {
    n_head: usize,
    d: usize,
    ctx: usize,
    chat: [(f64, f64, f64); 3],
    formal: [(f64, f64, f64); 3],
    levels: bool,
    ng_sha: [u8; 32],
    file_sha: String,
    kn_sha: Option<[u8; 32]>,
    left_len: Option<usize>,
    boundary_k: Option<usize>,
    use_eos: bool,
    ids: CharIdTable,
    v: usize,
    emb: Matrix,
    pos: Vec<f32>,
    lnf_w: Vec<f32>,
    lnf_b: Vec<f32>,
    layers: Vec<Layer>,
}

impl TinyLm {
    /// Opens a regular file of at most `MAX_FILE` bytes (`mmap::open_regular_file`, preserving flags
    /// without `O_NOFOLLOW`, `SEC-3B-09`), creates a transient `TempMapped` in an inner lexical scope
    /// so it drops strictly before `file` on every normal and error path (`SEC-3A-02`, `SEC-3B-09`),
    /// validates headers/scales and optionally computes SHA-256, unmaps the VMA completely, and
    /// retains `SjtlBytes::File(BlockFile)` for positioned-I/O streaming (0 persistent VMA).
    fn load_file_with_backend(path: &Path, hash_file: bool, logits_backend: LogitsBackend) -> Result<TinyLm, TinyLmError> {
        let map_err = |e: MapError| match e {
            MapError::Io => TinyLmError::Io,
            MapError::Empty | MapError::TooLarge => TinyLmError::Format,
        };
        let (file, len) = crate::mmap::open_regular_file(path, Some(MAX_FILE)).map_err(map_err)?;
        let parsed = {
            // SAFETY: `file` is an already-opened regular file of checked length `0 < len <= MAX_FILE`;
            // model files are never rewritten in place while loaded (replaced atomically by rename,
            // docs/spec/models.md §2.2). `TempMapped` is `!Send + !Sync` and drops strictly before
            // `file` leaves this function on both `Ok` and `Err` paths.
            let mapped = unsafe { TempMapped::from_open_file(&file, len) }.map_err(map_err)?;
            TinyLm::parse_bytes_only(&mapped, hash_file)?
        };
        let raw = SjtlBytes::File(crate::block_cache::BlockFile::from_open_file(std::sync::Arc::new(file), len));
        Ok(TinyLm::finish_model(parsed, logits_backend, raw))
    }

    fn load_staged(path: &Path, hash_file: bool) -> Result<TinyLm, TinyLmError> {
        TinyLm::load_file_with_backend(path, hash_file, default_logits_backend())
    }

    /// Speed first (docs/spec/c-abi.md §5.6): maps the regular file of at most `MAX_FILE` bytes read-only (`StagedMapped::open_bounded`: one
    /// open, the checks on that handle), runs every check of the format on that mapping, then seals and keeps it: the bytes the model reads for
    /// its life are the bytes the checks read. On Apple each int8 matrix gets its purgeable slab (`attach_slabs`).
    fn load_mapped_with_backend(path: &Path, hash_file: bool, logits_backend: LogitsBackend) -> Result<TinyLm, TinyLmError> {
        let map_err = |e: MapError| match e {
            MapError::Io => TinyLmError::Io,
            MapError::Empty | MapError::TooLarge => TinyLmError::Format,
        };
        // SAFETY: the file must not be truncated or rewritten in place while the mapping lives (the model's life in this mode): a page past
        // a new end is a SIGBUS, this mode's stated posture (docs/spec/models.md §2.2). Model files are replaced by rename. Every read of the
        // mapped bytes is a checked `get` (`SjtlBytes::read_exact_at`) or a slice of a range `parse_bytes_only` checked against the length.
        let staged = unsafe { crate::mmap::StagedMapped::open_bounded(path, Some(MAX_FILE)) }.map_err(map_err)?;
        let parsed = TinyLm::parse_bytes_only(&staged, hash_file)?;
        #[allow(unused_mut)]
        let mut model = TinyLm::finish_model(parsed, logits_backend, SjtlBytes::Map(staged.seal()));
        #[cfg(target_vendor = "apple")]
        model.attach_slabs();
        Ok(model)
    }

    /// `load_paired` reading the file as `mode` says (docs/spec/c-abi.md §5.6): memory first streams it (`load_paired`), speed first keeps it
    /// mapped. The checks and the pairing are the same; so are the scores.
    pub fn load_paired_mode(path: &Path, lm: &Lm, mode: crate::engine::AssetMode) -> Result<TinyLm, TinyLmError> {
        let model = match mode {
            crate::engine::AssetMode::MemoryFirst => TinyLm::load_staged(path, true)?,
            crate::engine::AssetMode::SpeedFirst => TinyLm::load_mapped_with_backend(path, true, default_logits_backend())?,
        };
        TinyLm::pair(model, lm)
    }

    /// Opens only a regular file of at most `MAX_FILE` bytes, validates via a transient mapping,
    /// unmaps the VMA before returning, and retains a 0-VMA `BlockFile` handle.
    pub fn load(path: &Path) -> Result<TinyLm, TinyLmError> {
        TinyLm::load_staged(path, false)
    }

    /// The one loader of the engine and the evaluation CLI (S7c-2a): `load`'s checks, then the pairing with `lm` — the n-gram
    /// model hash the file records must be `lm`'s, and the Kneser-Ney side file hash it records (docs/spec/models.md §3.5, §8.1: none for
    /// versions 1 to 3 and for an all-zero version 4 field) must be the one `lm` has loaded, all 32 bytes, or none when `lm` has none ("loaded" is about the file beside the model, not whether the formal profile scores with it).
    /// A pairing check only, not an integrity check of the `.sjtl`. `file_sha256` is the hash of exactly the bytes parsed: computed on the
    /// transient mapping strictly before it unmaps (one open, so the file hashed is the file parsed and retained by `BlockFile`, zero persistent VMA).
    pub fn load_paired(path: &Path, lm: &Lm) -> Result<TinyLm, TinyLmError> {
        TinyLm::pair(TinyLm::load_staged(path, true)?, lm)
    }

    /// The pairing checks of `load_paired` on a loaded model.
    fn pair(model: TinyLm, lm: &Lm) -> Result<TinyLm, TinyLmError> {
        if model.ngram_sha256() != lm.sha256() {
            return Err(TinyLmError::OtherNgram);
        }
        match (model.kn_sha, lm.kn_sha256()) {
            (tuned, on) if tuned == on => Ok(model),
            (None, _) => Err(TinyLmError::KneserNey(KnPairing::TunedWithout)),
            (Some(_), None) => Err(TinyLmError::KneserNey(KnPairing::TunedWith)),
            (Some(_), Some(_)) => Err(TinyLmError::KneserNey(KnPairing::OtherSideFile)),
        }
    }

    /// Every check of the format; a bad file is an error, never a partial model. The model keeps a copy of `bytes` (its int8 matrices are read
    /// from there); `load` keeps a 0-VMA `BlockFile` instead.
    pub fn parse(bytes: &[u8]) -> Result<TinyLm, TinyLmError> {
        TinyLm::parse_mem_with_backend(bytes, default_logits_backend())
    }

    fn parse_mem_with_backend(bytes: &[u8], logits_backend: LogitsBackend) -> Result<TinyLm, TinyLmError> {
        let parsed = TinyLm::parse_bytes_only(bytes, false)?;
        Ok(TinyLm::finish_model(parsed, logits_backend, SjtlBytes::Mem(bytes.to_vec())))
    }

    #[cfg(all(test, target_vendor = "apple"))]
    fn parse_with_route_a(bytes: &[u8]) -> Result<TinyLm, TinyLmError> {
        TinyLm::parse_mem_with_backend(bytes, LogitsBackend::RouteA)
    }

    #[cfg(all(test, target_vendor = "apple"))]
    fn load_with_route_a(path: &Path) -> Result<TinyLm, TinyLmError> {
        TinyLm::load_file_with_backend(path, false, LogitsBackend::RouteA)
    }

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[cfg(test)]
    fn parse_with_sme(bytes: &[u8]) -> Result<TinyLm, TinyLmError> {
        assert!(tinylm_sme::sme_available(), "parse_with_sme requires SME hardware");
        TinyLm::parse_mem_with_backend(bytes, LogitsBackend::Sme)
    }

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[cfg(test)]
    fn load_with_sme(path: &Path) -> Result<TinyLm, TinyLmError> {
        assert!(tinylm_sme::sme_available(), "load_with_sme requires SME hardware");
        TinyLm::load_file_with_backend(path, false, LogitsBackend::Sme)
    }

    fn parse_bytes_only(bytes: &[u8], hash_file: bool) -> Result<ParsedSjtl, TinyLmError> {
        let bad = TinyLmError::Format;
        if bytes.len() < 12 {
            return Err(bad);
        }
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let f64_at = |at: usize| f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        // docs/spec/semantic-rerank.md §2.1, docs/spec/models.md §3.5, §8.1: magic and version field together
        // choose, in this one match, the header length (the one length the vocabulary start, the tensor start and `want` use),
        // whether the deltas are there, whether the levels are and whether the side file hash is; the file must hold the whole
        // header before any field past the version is read.
        let (version, header, deltas, levels, kn) = match (&bytes[..8], u32_at(8)) {
            (m, VERSION) if m == MAGIC => (VERSION, HEADER, false, false, false),
            (m, VERSION_V2) if m == MAGIC_V2 => (VERSION_V2, HEADER_V2, true, false, false),
            (m, VERSION_V3) if m == MAGIC_V3 => (VERSION_V3, HEADER_V3, true, true, false),
            (m, VERSION_V4) if m == MAGIC_V4 => (VERSION_V4, HEADER_V4, true, true, true),
            (m, VERSION_V5) if m == MAGIC_V5 => (VERSION_V5, HEADER_V5, true, true, true),
            (m, VERSION_V6) if m == MAGIC_V6 => (VERSION_V6, HEADER_V6, true, true, true),
            (m, VERSION_V7) if m == MAGIC_V7 => (VERSION_V7, HEADER_V7, true, true, true),
            _ => return Err(bad),
        };
        if bytes.len() < header {
            return Err(bad);
        }
        let kn_sha: Option<[u8; 32]> = if kn { Some(bytes[HEADER_V3..HEADER_V4].try_into().unwrap()) } else { None };
        let kn_sha = kn_sha.filter(|h| *h != [0; 32]);
        let wtype = u32_at(12);
        let [n_layer, n_head, d, ctx, v] = [16, 20, 24, 28, 32].map(|at| u32_at(at) as usize);
        let (chat_delta, formal_delta) = if deltas { (f64_at(100), f64_at(108)) } else { (0.0, 0.0) };
        let (chat_std, formal_std) = ((f64_at(36), f64_at(44), chat_delta), (f64_at(52), f64_at(60), formal_delta));
        let triple = |at: usize| (f64_at(at), f64_at(at + 8), f64_at(at + 16));
        // [conservative, standard, aggressive], `RerankLevel`'s codes.
        let (chat, formal) = if levels {
            ([triple(116), chat_std, triple(140)], [triple(164), formal_std, triple(188)])
        } else {
            ([chat_std; 3], [formal_std; 3])
        };
        if !chat.iter().chain(&formal).all(|&t| valid_params(t)) {
            return Err(bad);
        }
        if wtype > 1 || n_layer == 0 || n_head == 0 || d == 0 || d % n_head != 0 || ctx < 2 || v < 3 {
            return Err(bad);
        }
        // Bounds of the shipped model's order of magnitude (also keep the length arithmetic far from overflow); the exact file
        // length is checked next.
        if n_layer > MAX_LAYERS || d > MAX_D || ctx > MAX_CTX || v > MAX_V {
            return Err(bad);
        }
        // docs/spec/semantic-rerank.md §5.2: 1 <= L <= ctx - 2 (ctx >= 2 was checked above; for ctx == 2, 1..=0 is empty -> Format).
        let left_len = (version >= VERSION_V5).then(|| u32_at(HEADER_V4) as usize);
        if left_len.is_some_and(|l| l == 0 || l > ctx - 2) {
            return Err(bad);
        }
        // docs/spec/semantic-rerank.md §2.1:
        // - version 6: flags is 0 (k == 0) or FLAG_SEP (1, 1 <= k <= ctx - 2); any other bit (including 3) is refused.
        // - version 7: flags must be FLAG_SEP | FLAG_EOS (3) with 1 <= k <= ctx - 2; any other value is refused.
        let (boundary_k, use_eos) = match version {
            VERSION_V6 => {
                let (flags, k) = (u32_at(HEADER_V5), u32_at(HEADER_V5 + 4) as usize);
                match flags {
                    0 if k == 0 => (None, false),
                    FLAG_SEP if (1..=ctx - 2).contains(&k) => (Some(k), false),
                    _ => return Err(bad),
                }
            }
            VERSION_V7 => {
                let (flags, k) = (u32_at(HEADER_V5), u32_at(HEADER_V5 + 4) as usize);
                if flags == (FLAG_SEP | FLAG_EOS) && (1..=ctx - 2).contains(&k) {
                    (Some(k), true)
                } else {
                    return Err(bad);
                }
            }
            _ => (None, false),
        };
        // PAD, UNK, BOS, optional [SEP], and optional [EOS] are ids too: fewer than that cannot even hold the specials.
        let specials = 3 + usize::from(boundary_k.is_some()) + usize::from(use_eos);
        if v < specials {
            return Err(bad);
        }
        let n_chars = v - specials;
        let int8 = wtype == 1;
        // SEC-05: the exact length in checked u64; once it equals the file's, every offset below is at most the file length (a slice length,
        // so it fits in usize on any target).
        if sjtl_len(header, n_chars, n_layer, d, ctx, v, int8) != Some(bytes.len() as u64) {
            return Err(bad);
        }
        let chars: Vec<char> = (0..n_chars).map(|i| char::from_u32(u32_at(header + 4 * i)).ok_or(bad)).collect::<Result<_, _>>()?;
        let ids = CharIdTable::from_chars(chars).ok_or(bad)?;
        let mut r = Cursor { b: bytes, at: header + 4 * n_chars, int8, ok: true };
        // The tensor order of export_sjtl.py: emb, pos, lnf_w, lnf_b, then for each layer ln1_w, ln1_b, qkv_w, qkv_b, proj_w, proj_b,
        // ln2_w, ln2_b, fc1_w, fc1_b, fc2_w, fc2_b (tinylm.LAYER_KEYS). Struct fields evaluate in source order.
        let (emb, pos, lnf_w, lnf_b) = (r.mat(v, d), r.dense(ctx, d), r.f32s(d), r.f32s(d));
        let layers = (0..n_layer)
            .map(|_| Layer {
                ln1_w: r.f32s(d),
                ln1_b: r.f32s(d),
                qkv_w: r.mat(d, 3 * d),
                qkv_b: r.f32s(3 * d),
                proj_w: r.mat(d, d),
                proj_b: r.f32s(d),
                ln2_w: r.f32s(d),
                ln2_b: r.f32s(d),
                fc1_w: r.mat(d, 4 * d),
                fc1_b: r.f32s(4 * d),
                fc2_w: r.mat(4 * d, d),
                fc2_b: r.f32s(d),
            })
            .collect();
        if !r.ok || r.at != bytes.len() {
            return Err(bad);
        }
        let ng_sha = bytes[68..100].try_into().unwrap();
        let file_sha = if hash_file { crate::eval::sha256_hex(bytes) } else { String::new() };
        Ok(ParsedSjtl {
            n_head,
            d,
            ctx,
            chat,
            formal,
            levels,
            ng_sha,
            file_sha,
            kn_sha,
            left_len,
            boundary_k,
            use_eos,
            ids,
            v,
            emb,
            pos,
            lnf_w,
            lnf_b,
            layers,
        })
    }

    fn finish_model(p: ParsedSjtl, logits_backend: LogitsBackend, raw: SjtlBytes) -> TinyLm {
        TinyLm {
            n_head: p.n_head,
            d: p.d,
            ctx: p.ctx,
            chat: p.chat,
            formal: p.formal,
            levels: p.levels,
            ng_sha: p.ng_sha,
            file_sha: p.file_sha,
            kn_sha: p.kn_sha,
            left_len: p.left_len,
            boundary_k: p.boundary_k,
            use_eos: p.use_eos,
            ids: p.ids,
            v: p.v,
            emb: p.emb,
            pos: p.pos,
            lnf_w: p.lnf_w,
            lnf_b: p.lnf_b,
            layers: p.layers,
            logits_backend,
            #[cfg(target_vendor = "apple")]
            logits_sme: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(target_vendor = "apple")]
            logits_sme_fallback: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(target_vendor = "apple")]
            logits_route_a: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, target_vendor = "apple"))]
            route_a_stream_calls: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, target_arch = "aarch64", target_os = "macos"))]
            inject_sme_error: std::sync::atomic::AtomicU8::new(0),
            scratch: ScratchSlot::new(),
            pred_scratch: ScratchSlot::new(),
            weight_scratch: WeightScratchSlot::new(),
            rerank_pending: std::sync::atomic::AtomicUsize::new(0),
            pred_epoch: std::sync::atomic::AtomicU64::new(0),
            tree_epoch: std::sync::atomic::AtomicU64::new(0),
            #[cfg(target_vendor = "apple")]
            slabs: None,
            raw,
        }
    }

    /// The int8 matrices in file order: the embedding, then each layer's qkv, proj, fc1 and fc2 (the order of `MappedSlabs`).
    #[cfg(target_vendor = "apple")]
    fn matrices(&self) -> impl Iterator<Item = &Matrix> {
        std::iter::once(&self.emb).chain(self.layers.iter().flat_map(|l| [&l.qkv_w, &l.proj_w, &l.fc1_w, &l.fc2_w]))
    }

    /// Speed first on Apple: one slab per int8 matrix (`MappedSlabs`); the embedding packed for SME when this model's logits run there.
    #[cfg(target_vendor = "apple")]
    fn attach_slabs(&mut self) {
        let sme_emb = matches!(self.logits_backend, LogitsBackend::Sme);
        #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
        let _ = sme_emb;
        let slabs = self
            .matrices()
            .enumerate()
            .map(|(i, m)| match m.w {
                Weights::F32(_) => None,
                Weights::Q8 { .. } => {
                    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                    if i == 0 && sme_emb {
                        let elem_len = tinylm_sme::panel_slab_f32_len(m.rows, m.cols).expect("sme emb panel size overflow");
                        return Some((purgeable::PurgeableSlab::new(elem_len), SlabKind::SmeQ8Panel));
                    }
                    let _ = i;
                    Some((purgeable::PurgeableSlab::new(mul_checked(m.rows, m.cols)), SlabKind::F32Dense))
                }
            })
            .collect();
        self.slabs = Some(MappedSlabs { slabs });
    }

    /// The speed-first slab of `w` (one of this model's matrices, found by address), if any.
    #[cfg(target_vendor = "apple")]
    fn slab_of(&self, w: &Matrix) -> Option<&(purgeable::PurgeableSlab, SlabKind)> {
        let i = self.matrices().position(|m| std::ptr::eq(m, w))?;
        self.slabs.as_ref()?.slabs.get(i)?.as_ref()
    }

    /// Every speed-first slab (none in memory first).
    #[cfg(target_vendor = "apple")]
    fn slab_iter(&self) -> impl Iterator<Item = &purgeable::PurgeableSlab> {
        self.slabs.iter().flat_map(|s| s.slabs.iter().filter_map(|x| x.as_ref().map(|(slab, _)| slab)))
    }

    /// Whether this model keeps its file mapped (speed first, `load_mode`).
    pub fn is_mapped(&self) -> bool {
        self.raw.mapped().is_some()
    }

    /// Whether this model reads Q8 weight matrices from a 0-VMA `BlockFile` handle (`load` / `load_paired`),
    /// rather than an in-memory `Vec<u8>` (`parse`).
    pub fn is_file_backed(&self) -> bool {
        self.raw.is_file()
    }

    /// Which logits matrix-multiply backend this model uses (ITEM-E §3.7 F8; immutable after load).
    pub fn logits_backend(&self) -> LogitsBackend {
        self.logits_backend
    }

    /// The context window in characters (a candidate longer than `ctx - 1` is `TooLong`).
    pub fn ctx(&self) -> usize {
        self.ctx
    }

    /// The standard (alpha, tau, delta) tuned for the profile; delta is 0 in a version 1 file.
    pub fn alpha_tau_delta(&self, p: Profile) -> (f64, f64, f64) {
        self.params(p, RerankLevel::Standard)
    }

    /// (alpha, tau, delta) of the profile at `level`; the standard triple for every level of a version 1 or 2 file.
    pub fn params(&self, p: Profile, level: RerankLevel) -> (f64, f64, f64) {
        let by_level = match p {
            Profile::Chat => &self.chat,
            Profile::Formal => &self.formal,
        };
        by_level[level as usize]
    }

    /// Whether the file is version 3 or 4, i.e. has its own conservative and aggressive triples (docs/spec/semantic-rerank.md §7).
    pub fn has_levels(&self) -> bool {
        self.levels
    }

    /// The SHA-256 of the Kneser-Ney side file the parameters were tuned with (version 4); `None` when tuned without one (an
    /// all-zero field, or a version 1 to 3 file).
    pub fn kn_sha256(&self) -> Option<[u8; 32]> {
        self.kn_sha
    }

    /// The left-context length the file declares (version 5, docs/spec/semantic-rerank.md §5.2); `None` for versions 1 to 4, which the
    /// engine keys with `learn::context_key` as before.
    pub fn left_len(&self) -> Option<usize> {
        self.left_len
    }

    /// The key a stretch is scored with, `before` being the text in front of it (the left context, then the display before the
    /// stretch): for a model declaring L (SJTL0005) its last L characters as they are; for versions 1 to 4 `learn::context_key` of it.
    /// The one rule of the engine's rerank jobs and the evaluation CLI (docs/spec/semantic-rerank.md §5.2). Of a declared key
    /// the model sees at most ctx - 1 - |candidate| characters (`ll_many`'s window), i.e. min(L, ctx - 1 - |c|).
    pub fn key_for(&self, before: &str) -> String {
        match self.left_len {
            Some(l) => last_chars(before, l),
            None => context_key(before),
        }
    }

    /// The policy-key threshold K of a version 6 or 7 file with the boundary flag; `None` for every other file.
    pub fn boundary_k(&self) -> Option<usize> {
        self.boundary_k
    }

    /// Whether this model appends and scores trailing `[EOS]` on rerank sequences (`SJTL0007`, `flags = 3`).
    pub fn use_eos(&self) -> bool {
        self.use_eos
    }

    /// Token id of `[SEP]` when the boundary flag is set (`V - 2` with `[EOS]`, else `V - 1`).
    fn sep_id(&self) -> Option<u32> {
        self.boundary_k.map(|_| (self.v - 1 - usize::from(self.use_eos)) as u32)
    }

    /// Token id of `[EOS]` (`V - 1` when `use_eos` is set).
    fn eos_id(&self) -> Option<u32> {
        self.use_eos.then_some((self.v - 1) as u32)
    }

    /// Maximum candidate length in characters accepted by rerank scoring (`ctx - 2` with `[EOS]`, else `ctx - 1`).
    fn max_rerank_cand_len(&self) -> usize {
        self.ctx - 1 - usize::from(self.use_eos)
    }

    /// The key a stretch is scored with when the longest candidate of its pool has `n` characters (docs/spec/semantic-rerank.md §5.2). Versions
    /// 1 to 5 and a version 6 without the boundary flag ignore `n`: `key_for`. With the boundary flag (the research side's
    /// `keys.policy_key_b(before[-L:], n, K)`): the last L characters of `before`, each run of non-Han characters one `SEP_CHAR`
    /// (a leading one dropped), cut to the last `ctx - 1 - n` tokens (`ctx - 2 - n` for SJTL0007 with `[EOS]`, then a leading `SEP_CHAR`
    /// dropped; empty when `n` leaves no room); when that holds at least K Han characters it is the key, else the shipped key (`context_key`
    /// of those L characters, `SENTINEL` being empty) cut the same way.
    pub fn key_for_len(&self, before: &str, n: usize) -> String {
        self.key_for_len_inner(before, n, self.use_eos)
    }

    /// Like [`TinyLm::key_for_len`], for prediction-bar chain scoring (`PGroup::Next`), which calls `ll_pred_at`
    /// and never appends `[EOS]`: keeps the full `ctx - 1 - n` budget even on SJTL0007 models.
    pub fn key_for_pred_chain(&self, before: &str, n: usize) -> String {
        self.key_for_len_inner(before, n, false)
    }

    fn key_for_len_inner(&self, before: &str, n: usize, use_eos: bool) -> String {
        let (Some(k), Some(l)) = (self.boundary_k, self.left_len) else { return self.key_for(before) };
        let raw = last_chars(before, l);
        let fit = |mut t: Vec<char>| -> Vec<char> {
            let keep = (self.ctx - 1 - usize::from(use_eos)).saturating_sub(n);
            t.drain(..t.len().saturating_sub(keep));
            if t.first() == Some(&SEP_CHAR) {
                t.remove(0);
            }
            t
        };
        let mut long: Vec<char> = Vec::new();
        for c in raw.chars() {
            if is_han(c) {
                long.push(c);
            } else if !long.is_empty() && long.last() != Some(&SEP_CHAR) {
                long.push(SEP_CHAR);
            }
        }
        let long = fit(long);
        if long.iter().filter(|&&c| c != SEP_CHAR).count() >= k {
            return long.into_iter().collect();
        }
        let ship = context_key(&raw);
        fit(if ship == SENTINEL { Vec::new() } else { ship.chars().collect() }).into_iter().collect()
    }

    /// SHA-256 (hex) of the `.sjtl` bytes `load_paired` parsed (empty for `parse` and `load`).
    pub fn file_sha256(&self) -> &str {
        &self.file_sha
    }

    /// SHA-256 (hex) of the n-gram model alpha and tau were tuned with.
    pub fn ngram_sha256(&self) -> String {
        hex(&self.ng_sha)
    }

    /// The S7a rerank of one n-best list, the one rule the CLI measures and the engine will use: the first `TOPK` candidates,
    /// k = `key_for` of the text before the stretch: for versions 1 to 4 the engine's context key (`learn::context_key`; its
    /// `SENTINEL`, no Han character before the cursor, is the empty k as in tinylm.row_key), for a model declaring `left_len` the last
    /// L characters as they are ("^" included; docs/spec/semantic-rerank.md §5.2), the caller's (alpha, tau, delta) (`params` of the profile and level), then `pick`. Returns the chosen index and, when the model ran (two or more
    /// candidates and not a confident span: ng[0] - ng[1] >= tau with no learning bias skips the forward pass and returns (0, None),
    /// docs/spec/semantic-rerank.md §3.3), the LLs. A candidate longer than `max_rerank_cand_len()` (`ctx - 1`, or `ctx - 2` for SJTL0007)
    /// is `TooLong`; the caller decides to keep the first.
    /// `masked` (same order as `cands`; empty, or a missing entry, is false) marks the candidates that cannot be chosen: the caller's
    /// `manual_mask`, made once with the decoder's first candidate as the base (docs/spec/decoder.md §7); the threshold and the scores still use the
    /// whole list.
    ///
    /// Privacy (docs/spec/privacy.md §5.2): on `Backend::Plain` (non-Apple), scored token IDs and rows are retained in the model's `scratch`
    /// prefix tree across calls; direct callers without an `Engine` should call [`TinyLm::forget_pred_prefix`] or [`TinyLm::trim_memory`] when
    /// ending a session if the model stays alive idle.
    pub fn rerank(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner(ng, cands, key, params, masked, learn, &[], true, None, None)
    }

    /// Like [`TinyLm::rerank`], passing precomputed `broken_curated_counts` for anti-split soft margin (`GAMMA_SPLIT`).
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_with_broken(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning, broken: &[u16],
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner(ng, cands, key, params, masked, learn, broken, true, None, None)
    }

    /// Like [`TinyLm::rerank`], but never skips the forward pass on confident spans so callers such as `--tinylm-scores` always get `ll`.
    pub fn rerank_with_ll(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner(ng, cands, key, params, masked, learn, &[], false, None, None)
    }

    /// Like [`TinyLm::rerank_with_ll`], passing precomputed `broken_curated_counts` for anti-split soft margin (`GAMMA_SPLIT`).
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_with_ll_broken(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning, broken: &[u16],
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner(ng, cands, key, params, masked, learn, broken, false, None, None)
    }

    /// `rerank_with_broken` for a rerank job (docs/spec/semantic-rerank.md §6.3), with explicit `append_eos` control
    /// (false on open mixed-word stretches so SJTL0007 `[EOS]` does not penalize mid-sentence function-word followers behind an English token)
    /// and `planned_epoch` (`RerankPending::epoch()`, docs/spec/privacy.md §5.2).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rerank_known_eos(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning, broken: &[u16],
        known: Option<&[f64]>, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner_eos(ng, cands, key, params, masked, learn, broken, true, known, append_eos && self.use_eos, planned_epoch)
    }

    #[allow(clippy::too_many_arguments)]
    fn rerank_inner(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning, broken: &[u16], skip_confident: bool,
        known: Option<&[f64]>, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_inner_eos(ng, cands, key, params, masked, learn, broken, skip_confident, known, self.use_eos, planned_epoch)
    }

    #[allow(clippy::too_many_arguments)]
    fn rerank_inner_eos(
        &self, ng: &[f64], cands: &[&str], key: &str, params: (f64, f64, f64), masked: &[bool], learn: &Learning, broken: &[u16], skip_confident: bool,
        known: Option<&[f64]>, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        // The header's check, for every caller: a NaN alpha or a negative delta from outside the file must not reach `pick`.
        if !valid_params(params) {
            return Err(TinyLmError::Format);
        }
        let n = cands.len().min(ng.len()).min(TOPK);
        if n < 2 {
            return Ok((0, None));
        }
        if cands[..n].iter().any(|c| c.chars().count() > self.max_rerank_cand_len()) {
            return Err(TinyLmError::TooLong);
        }
        let (alpha, tau, delta) = params;
        if skip_confident && ng[0] - ng[1] >= tau && !learn.b.iter().take(n).any(|&x| x != 0.0) {
            return Ok((0, None));
        }
        let Some(ll) = self.known_or_rerank_ll_eos(known, &cands[..n], key, append_eos, planned_epoch)? else { return Ok((0, None)) };
        let term = learn.term(&ll);
        Ok((pick_masked_penalized(&ng[..n], &ll, alpha, tau, delta, masked, &term, broken), Some(ll)))
    }

    /// `known` when it has one LL for each candidate, else `rerank_ll_eos_at`.
    fn known_or_rerank_ll_eos(
        &self, known: Option<&[f64]>, cands: &[&str], key: &str, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<Option<Vec<f64>>, TinyLmError> {
        match known.filter(|ll| ll.len() == cands.len()) {
            Some(ll) => Ok(Some(ll.to_vec())),
            None => self.rerank_ll_eos_at(cands, key, append_eos, planned_epoch),
        }
    }

    /// What `rerank` and `rerank_colloquial` share: the LLs of the (already cut to `TOPK`) candidates under the key (`key_for`; for versions
    /// 1 to 4 its `SENTINEL` is the empty k, as in tinylm.row_key, while a declared-length key is used as it is), or `None` when there are
    /// fewer than two and the model does not run.
    fn rerank_ll_eos_at(
        &self, cands: &[&str], key: &str, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<Option<Vec<f64>>, TinyLmError> {
        if cands.len() < 2 {
            return Ok(None);
        }
        #[cfg(test)]
        ask_counter::ASKS.with(|c| c.set(c.get() + 1));
        let k = if key == SENTINEL && self.left_len.is_none() { "" } else { key };
        if Backend::DEFAULT == Backend::Plain {
            return self.rerank_ll_kept_at(Backend::DEFAULT, cands, k, append_eos, planned_epoch).map(Some);
        }
        self.rerank_ll_with_hook_eos(Backend::DEFAULT, cands, k, append_eos, || {}).map(Some)
    }

    /// docs/spec/prediction.md §3.3 step 8: the key the prediction row scores a start with, `before` being the text before the start: `key_for_len` of
    /// `before` with its front cut first when it is longer than `PRED_KEY_MAX` characters, by the fewest whole `PRED_KEY_STEP`s that bring it to
    /// `PRED_KEY_MAX` or fewer. The rerank jobs keep `key_for_len` of the whole text.
    pub fn key_for_pred(&self, before: &str, n: usize) -> String {
        let len = before.chars().count();
        let cut = if len > PRED_KEY_MAX { (len - PRED_KEY_MAX).div_ceil(PRED_KEY_STEP) * PRED_KEY_STEP } else { 0 };
        let at = before.char_indices().nth(cut).map_or(before.len(), |(i, _)| i);
        // Prediction-bar scoring never appends [EOS], so keep the non-EOS ctx - 1 window budget
        // (preserving PredCache stability at PRED_KEY_MAX = 55 for n <= 8).
        self.key_for_len_inner(&before[at..], n, false)
    }

    /// docs/spec/prediction.md §3.3 step 8: the LLs of any number of candidates under one key, through the rerank jobs' shared-prefix path on the
    /// default backend, but in the prediction row's own scratch (`pred_scratch`, made on first use), so a rerank job never misses its scratch because of
    /// the row. Unlike `rerank_ll` it does not require two candidates or cut to `TOPK`; like it, versions 1 to 4 read the key's `SENTINEL` as the
    /// empty k. `None` when the row's scratch is in use (another row job of an engine sharing this model): the row keeps step 7's order. In the
    /// current epoch (`ll_pred_at`).
    pub fn ll_pred(&self, cands: &[&str], key: &str) -> Option<Result<Vec<f64>, TinyLmError>> {
        self.ll_pred_at(cands, key, self.pred_epoch())
    }

    /// `ll_pred` for a row planned in `epoch` (`pred_epoch` when it was planned): `None` as well when an engine has cleared its left text since
    /// (docs/spec/privacy.md §5.2), so the planned text is neither scored nor kept. The prefix the call computes is kept in the row's scratch
    /// (`PredCache`), and the next call computes only what its prefixes do not share with it (the K/V rows of the shared part are the same numbers,
    /// so the LLs are bit for bit those of a fresh scratch; on Apple Accelerate this holds for `d >= APPLE_PREFIX_KV_MIN_D`, the models it is used
    /// for).
    pub fn ll_pred_at(&self, cands: &[&str], key: &str, epoch: u64) -> Option<Result<Vec<f64>, TinyLmError>> {
        self.ll_pred_at_with_hook(cands, key, epoch, || {})
    }

    /// `ll_pred_at`, calling `locked` right after it takes the row's scratch (a test clears the left text there).
    fn ll_pred_at_with_hook(
        &self, cands: &[&str], key: &str, epoch: u64, locked: impl FnOnce(),
    ) -> Option<Result<Vec<f64>, TinyLmError>> {
        // Before anything else, so a stale call is `None` whatever its candidates are.
        let stale = || self.pred_epoch.load(std::sync::atomic::Ordering::SeqCst) != epoch;
        if stale() {
            return None;
        }
        let k = if key == SENTINEL && self.left_len.is_none() { "" } else { key };
        let mut seqs = Vec::with_capacity(cands.len());
        for c in cands {
            // Prediction bar scores next-word prefixes, never complete sentence endings: omit [EOS] while keeping [SEP] = sep_id().
            match self.sequence_inner(k, c, false) {
                Ok(q) => seqs.push(q),
                Err(e) => return Some(Err(e)),
            }
        }
        if seqs.iter().all(|(q, st)| q.len() <= *st) {
            return Some(Ok(vec![0.0; seqs.len()]));
        }
        let mut g = match self.pred_scratch.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => {
                let mut g = e.into_inner();
                self.pred_scratch.clear_poison();
                // A call that stopped part way may have left the cache half written: it is not reused.
                if let Some(c) = g.as_mut().and_then(|s| s.pred.as_mut()) {
                    c.forget();
                }
                g
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        g.get_or_insert_with(|| Scratch::new(self.layers.len(), self.d, self.ctx, self.v));
        // A loan on the row's slot, so a `trim_memory` that finds it in use drops it on return (SEC-3A-01), and a `forget_pred_prefix` that finds it
        // in use forgets the cache on return; made before the epoch is checked again, so giving up there returns it too.
        let mut loan = ScratchLoan::Locked { slot: &self.pred_scratch, guard: Some(g), pred_epoch: Some(&self.pred_epoch) };
        locked();
        if stale() {
            return None;
        }
        let c = loan.as_mut().pred.get_or_insert_with(|| PredCache::new(self.layers.len(), self.d, self.ctx, epoch));
        if c.epoch != epoch {
            c.forget();
            c.epoch = epoch;
        }
        // A row's start offers at most `PREDICT_MAX` words: one chunk. A direct caller's larger set goes in chunks of that size, so the logits of one
        // call stay bounded.
        let mut out = Vec::with_capacity(seqs.len());
        for part in seqs.chunks(crate::engine::PREDICT_MAX) {
            if part.iter().all(|(q, st)| q.len() <= *st) {
                out.resize(out.len() + part.len(), 0.0);
                continue;
            }
            let between_passes = || {
                #[cfg(test)]
                row_hook::fire(row_hook::At::PrefixComputed);
            };
            match self.shared_prefix_ll(Backend::DEFAULT, part, loan.as_mut(), true, between_passes) {
                Ok(ll) => out.extend(ll),
                Err(e) => return Some(Err(e)),
            }
        }
        Some(Ok(out))
    }

    /// docs/spec/privacy.md §5.2: the current epoch of the row's cache (a row job is planned in it).
    pub fn pred_epoch(&self) -> u64 {
        self.pred_epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// docs/spec/prediction.md §3.3 step 8: whether a rerank job of any engine sharing this model is planned, waiting or running
    /// (`RerankPending`); the prediction row then leaves the model alone.
    pub fn rerank_pending(&self) -> bool {
        self.rerank_pending.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// docs/spec/privacy.md §5.2: an engine clears its left text (send, Esc, reset, an empty `set_left_context`, …): a new epoch, so a row job planned
    /// before does not run the model, and the row's cache is forgotten (no reuse, every token slot zeroed) now, or, when a row job holds the row's
    /// scratch, by its loan on return. Non-blocking; the scratch itself stays. Called whatever is kept now: a job still waiting or running keeps
    /// nothing only because the epoch has moved.
    pub fn forget_pred_prefix(&self) {
        self.pred_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        forget_pred_in(&self.pred_scratch, &self.pred_epoch);
        self.forget_rerank_tree();
    }

    #[cfg(test)]
    fn rerank_ll_with(&self, be: Backend, cands: &[&str], k: &str) -> Result<Vec<f64>, TinyLmError> {
        self.rerank_ll_with_hook(be, cands, k, || {})
    }

    /// Reclaim cached inference working memory (`Scratch`, `pred_scratch`, and `WeightScratchSlot`;
    /// `docs/spec/semantic-rerank.md` §2.4, `SEC-3A-01`, `SEC-3B-05`). Non-blocking and safe to call
    /// concurrently with reranks.
    /// Speed first on Apple also marks every unpinned slab `VM_PURGABLE_EMPTY` (its pages go back at once and the next use restores it); the
    /// mapping stays (clean file pages the system reclaims itself; the reranks and predictions in flight hold slices of it).
    /// The row's epoch moves on too (`forget_pred_prefix`), so a row job planned before the trim does not fill the cache again after it: that row keeps
    /// docs/spec/prediction.md §3.3 step 7's order.
    pub fn trim_memory(&self) {
        #[cfg(test)]
        assert!(!ask_counter::TRIM_PANICS.with(std::cell::Cell::take), "injected trim panic");
        self.forget_pred_prefix();
        self.scratch.drop_or_arm();
        self.pred_scratch.drop_or_arm();
        self.weight_scratch.drop_or_arm();
        #[cfg(target_vendor = "apple")]
        for slab in self.slab_iter() {
            slab.empty_if_unpinned();
        }
    }

    /// Every SME product (`sme`) and every slab pin (`slabs`) of this model fails until the next call says otherwise.
    #[cfg(test)]
    pub(crate) fn fail_products(&self, sme: bool, slabs: bool) {
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        self.inject_sme_error.store(u8::from(sme), std::sync::atomic::Ordering::Relaxed);
        #[cfg(target_vendor = "apple")]
        for slab in self.slab_iter() {
            slab.inject(|i| (i.fail_alloc, i.fail_control) = (slabs, slabs));
        }
        let _ = (sme, slabs);
    }

    #[cfg(test)]
    pub(crate) fn has_scratch(&self) -> bool {
        self.scratch.has()
    }

    /// Test hook: how many tokens of prefix the row's scratch keeps (0 without a scratch).
    #[cfg(test)]
    pub(crate) fn pred_kept_len(&self) -> usize {
        self.pred_scratch.lock().map_or(0, |g| g.as_ref().and_then(|s| s.pred.as_ref()).map_or(0, |c| c.len))
    }

    /// What the row's cache holds (`crate::engine::KeptProbe`): kept tokens, token slots not zero, K/V and residual numbers not zero. Waits for a row job.
    #[cfg(any(test, feature = "kept-probe"))]
    pub(crate) fn kept_counts(&self) -> (usize, usize, usize) {
        let g = self.pred_scratch.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.as_ref().and_then(|s| s.pred.as_ref()).map_or((0, 0, 0), |c| {
            let (slots, values) = c.non_zero();
            (c.len, slots, values)
        })
    }

    #[cfg(test)]
    pub(crate) fn has_pred_scratch(&self) -> bool {
        self.pred_scratch.has()
    }

    #[cfg(test)]
    pub(crate) fn has_weight_scratch(&self) -> bool {
        self.weight_scratch.has()
    }

    fn borrow_weight_scratch(&self) -> WeightScratchLoan<'_> {
        let make = || WeightScratch::new(self.d);
        match self.weight_scratch.cell.try_lock() {
            Ok(mut g) => {
                g.get_or_insert_with(make);
                WeightScratchLoan::Locked { slot: &self.weight_scratch, guard: Some(g) }
            }
            Err(std::sync::TryLockError::Poisoned(e)) => {
                let mut g = e.into_inner();
                *g = None;
                self.weight_scratch.cell.clear_poison();
                g.get_or_insert_with(make);
                WeightScratchLoan::Locked { slot: &self.weight_scratch, guard: Some(g) }
            }
            Err(std::sync::TryLockError::WouldBlock) => WeightScratchLoan::Temp(make()),
        }
    }

    fn borrow_scratch(&self) -> ScratchLoan<'_> {
        let make = || Scratch::new(self.layers.len(), self.d, self.ctx, self.v);
        match self.scratch.try_lock() {
            Ok(mut g) => {
                g.get_or_insert_with(make);
                sync_pred(&mut g, self.tree_epoch.load(std::sync::atomic::Ordering::SeqCst));
                ScratchLoan::Locked { slot: &self.scratch, guard: Some(g), pred_epoch: Some(&self.tree_epoch) }
            }
            Err(std::sync::TryLockError::Poisoned(e)) => {
                let mut g = e.into_inner();
                self.scratch.clear_poison();
                g.get_or_insert_with(make);
                sync_pred(&mut g, self.tree_epoch.load(std::sync::atomic::Ordering::SeqCst));
                ScratchLoan::Locked { slot: &self.scratch, guard: Some(g), pred_epoch: Some(&self.tree_epoch) }
            }
            Err(std::sync::TryLockError::WouldBlock) => ScratchLoan::Temp(make()),
        }
    }

    /// ITEM-E §3.1–§3.3: scores `cands` under shared key `k` by grouping non-empty candidates with
    /// the same truncated prefix `&seq[..st]` (`[BOS] + k_eff`), running one packed prefix forward
    /// pass writing per-layer prefix K/V into the model's reusable `Scratch` buffer, one packed
    /// suffix forward pass reading those K/V values then suffix K/V in exact ascending `tj` order,
    /// and one combined `mul_logits` pass that computes shared first-token logits (`p = st - 1`)
    /// once per group. `between_passes` is a no-op in production and lets tests force purgeable
    /// slabs empty between prefix and suffix.
    #[cfg(test)]
    fn rerank_ll_with_hook(
        &self, be: Backend, cands: &[&str], k: &str, between_passes: impl FnOnce(),
    ) -> Result<Vec<f64>, TinyLmError> {
        self.rerank_ll_with_hook_eos(be, cands, k, self.use_eos, between_passes)
    }

    fn rerank_ll_with_hook_eos(
        &self, be: Backend, cands: &[&str], k: &str, append_eos: bool, between_passes: impl FnOnce(),
    ) -> Result<Vec<f64>, TinyLmError> {
        let seqs = cands.iter().map(|c| self.sequence_inner(k, c, append_eos)).collect::<Result<Vec<_>, _>>()?;
        // SEC-11: no scored position (every candidate empty): return all 0 without pinning any slab or creating Scratch.
        if seqs.iter().all(|(q, st)| q.len() <= *st) {
            return Ok(vec![0.0; seqs.len()]);
        }
        let mut loan = self.borrow_scratch();
        self.shared_prefix_ll(be, &seqs, loan.as_mut(), false, between_passes)
    }

    /// The body of `rerank_ll_with_hook` on a scratch the caller holds (the rerank jobs' shared one, or the prediction row's own, `ll_pred_at`).
    /// `pred_cache`: the prediction row's call, which reuses the prefix its last call kept in the scratch (`pass1_cached`) and so takes the split
    /// path whatever the prefix rows it saves, except under the Apple small-model gate.
    fn shared_prefix_ll(
        &self, be: Backend, seqs: &[(Vec<u32>, usize)], scratch: &mut Scratch, pred_cache: bool, between_passes: impl FnOnce(),
    ) -> Result<Vec<f64>, TinyLmError> {
        let groups = group_by_effective_prefix(seqs);
        // §3.2 (rev 6.5): on Apple Accelerate, small models (`d < APPLE_PREFIX_KV_MIN_D`) can cross
        // Accelerate's small-matrix micro-kernel boundary when prefix/suffix row counts shrink;
        // on all backends, skip the prefix-KV split when fewer than `MIN_SAVED_PREFIX_ROWS` prefix
        // rows are saved (on the M1 runner, route A, dev302, the prefix pass rereads the weights and
        // cost more than it saved; see the constant for the numbers). Both `apple_small_model` and
        // `short_prefix` fall back to `ll_batch` without running the §3.2/§3.3 split.
        #[cfg(target_vendor = "apple")]
        let apple_small_model = be == Backend::Accelerate && self.d < APPLE_PREFIX_KV_MIN_D;
        #[cfg(not(target_vendor = "apple"))]
        let apple_small_model = false;
        let pred_cache = pred_cache && !apple_small_model && scratch.pred.is_some();
        let short_prefix = saved_prefix_rows(&groups) < MIN_SAVED_PREFIX_ROWS && !pred_cache;
        // §3.2 Apple small-model & short-prefix gates: run single-pass `ll_batch`. The §3.1 singleton case
        // (no group with two members) is inside `short_prefix`: it saves 0 rows.
        if apple_small_model || short_prefix {
            // Up to `ONE_PASS_MAX` sequences (the prediction row's `PREDICT_MAX`) in one batch: 9 in chunks of `BATCH` would read every weight a second
            // time for the 9th alone. The scratch grows to fit (`ensure_len`).
            if seqs.len() <= ONE_PASS_MAX {
                return Ok(self.ll_batch(be, seqs, scratch));
            }
            let mut out = Vec::with_capacity(seqs.len());
            for chunk in seqs.chunks(BATCH) {
                out.extend(self.ll_batch(be, chunk, scratch));
            }
            return Ok(out);
        }
        #[cfg(test)]
        prefix_kv_counter::inc();

        let (d, h) = (self.d, self.n_head);
        let dh = d / h;
        let scale = (dh as f32).sqrt();

        // Pack every group's prefix contiguously (zero PAD rows).
        let mut pre_spans: Vec<(usize, usize)> = Vec::with_capacity(groups.len());
        let mut r_pre = 0usize;
        for g in &groups {
            let len = g.prefix.len();
            pre_spans.push((r_pre, len));
            r_pre += len;
        }

        // Pack every non-empty candidate's suffix but its final token (zero PAD): Pass 3 reads rows `0..suf_len - 1` only, and the final token's row
        // feeds nothing else (causal attention), so it is not computed. A one-token suffix has no row (e.g. a 1-char V1-V6 candidate or a 1-char V7
        // prediction candidate without [EOS]; a 1-char V7 rerank candidate has suf_len == 2 and contributes one row); with none at all Pass 2 is skipped.
        struct SuffixItem {
            cand_idx: usize,
            group_idx: usize,
            suf_off: usize,
            suf_len: usize,
        }
        let mut suf_items: Vec<SuffixItem> = Vec::with_capacity(seqs.len());
        let mut r_suf = 0usize;
        let mut max_seq_len = 0usize;
        for (gi, g) in groups.iter().enumerate() {
            let pre_len = g.prefix.len();
            for &cand_idx in &g.members {
                let seq_len = seqs[cand_idx].0.len();
                let suf_len = seq_len - pre_len;
                suf_items.push(SuffixItem { cand_idx, group_idx: gi, suf_off: r_suf, suf_len });
                r_suf += suf_len - 1;
                max_seq_len = max_seq_len.max(seq_len);
            }
        }

        // Where each group's prefix K/V rows are. The prediction row's call (docs/spec/prediction.md §3.3 step 8) reads a group's first `hit` rows
        // from the prefix its last call kept (`PredCache::kv`); `scratch.kv` holds only the other rows, `r_kv` of them, a group's from `kv_off`.
        // Otherwise `hit` is 0 and `scratch.kv` holds every prefix row, a group's from its prefix offset.
        let (hit, kv_off, r_kv) = if pred_cache {
            pred_hits(&groups, scratch)
        } else {
            (vec![0; groups.len()], pre_spans.iter().map(|&(off, _)| off).collect(), r_pre)
        };

        #[cfg(test)]
        ask_counter::ROWS.with(|c| c.set(c.get() + r_kv + r_suf));
        // --- Pass 1 (§3.2): Prefix forward pass + single-call prefix K/V into `scratch.kv` ---
        let rd_pre = mul_checked(r_pre, d);
        let big_need_pre = mul_checked(12, rd_pre);
        let rd_kv = mul_checked(r_kv, d);
        let kv_layer_stride = mul_checked(2, rd_kv);
        let kv_need = mul_checked(self.layers.len(), kv_layer_stride);

        let mut emb_tmp = vec![0f32; d];
        let mut s = vec![0f32; max_seq_len];
        let last_pre_lnf = if pred_cache {
            self.pass1_cached(be, &groups, &hit, &kv_off, scratch, max_seq_len)
        } else {
            let x_pre = ensure_len(&mut scratch.x, rd_pre);
            let ln_pre = ensure_len(&mut scratch.ln, rd_pre);
            let proj_pre = ensure_len(&mut scratch.proj, rd_pre);
            let big_pre = ensure_len(&mut scratch.big, big_need_pre);
            let kv_buf = ensure_len(&mut scratch.kv, kv_need);

            for (g, &(pre_off, pre_len)) in groups.iter().zip(&pre_spans) {
                for ti in 0..pre_len {
                    self.emb_row(g.prefix[ti] as usize, &mut emb_tmp);
                    let p = &self.pos[ti * d..][..d];
                    let r = pre_off + ti;
                    x_pre[r * d..(r + 1) * d].iter_mut().zip(emb_tmp.iter().zip(p)).for_each(|(o, (a, b))| *o = a + b);
                }
            }

            let (seg0, rest) = big_pre.split_at_mut(mul_checked(4, rd_pre));
            let (fc1, tanh_buf) = rest.split_at_mut(mul_checked(4, rd_pre));

            for (li, l) in self.layers.iter().enumerate() {
                {
                    let (qkv_pre, att_pre) = seg0.split_at_mut(mul_checked(3, rd_pre));
                    bias_rows_into(&l.qkv_b, r_pre, qkv_pre);
                    layer_norm_into(x_pre, &l.ln1_w, &l.ln1_b, ln_pre);
                    self.mul(be, ln_pre, &l.qkv_w, qkv_pre, (r_pre, d, 3 * d), false);

                    let kv_base = mul_checked(li, kv_layer_stride);
                    let (k_layer, v_layer) = kv_buf[kv_base..kv_base + kv_layer_stride].split_at_mut(rd_pre);
                    for (ri, row) in qkv_pre.chunks_exact(3 * d).enumerate() {
                        let dst = ri * d;
                        k_layer[dst..dst + d].copy_from_slice(&row[d..2 * d]);
                        v_layer[dst..dst + d].copy_from_slice(&row[2 * d..3 * d]);
                    }

                    att_pre.fill(0.0);
                    for &(pre_off, pre_len) in &pre_spans {
                        for hd in 0..h {
                            for ti in 0..pre_len {
                                let q = &qkv_pre[(pre_off + ti) * 3 * d + hd * dh..][..dh];
                                for tj in 0..=ti {
                                    let k = &qkv_pre[(pre_off + tj) * 3 * d + d + hd * dh..][..dh];
                                    s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                let m = s[..=ti].iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                                // Scalar exp on both paths: identical to `hidden()`.
                                s[..=ti].iter_mut().for_each(|e| *e = (*e - m).exp());
                                let sum: f32 = s[..=ti].iter().sum();
                                let o = &mut att_pre[(pre_off + ti) * d + hd * dh..][..dh];
                                for tj in 0..=ti {
                                    let v = &qkv_pre[(pre_off + tj) * 3 * d + 2 * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                                }
                            }
                        }
                    }
                    bias_rows_into(&l.proj_b, r_pre, proj_pre);
                    self.mul(be, att_pre, &l.proj_w, proj_pre, (r_pre, d, d), false);
                    x_pre.iter_mut().zip(proj_pre.iter()).for_each(|(a, b)| *a += b);
                }
                bias_rows_into(&l.fc1_b, r_pre, fc1);
                layer_norm_into(x_pre, &l.ln2_w, &l.ln2_b, ln_pre);
                self.mul(be, ln_pre, &l.fc1_w, fc1, (r_pre, d, 4 * d), false);
                gelu_into(be, fc1, seg0, tanh_buf);
                bias_rows_into(&l.fc2_b, r_pre, proj_pre);
                self.mul(be, fc1, &l.fc2_w, proj_pre, (r_pre, 4 * d, d), false);
                x_pre.iter_mut().zip(proj_pre.iter()).for_each(|(a, b)| *a += b);
            }

            // Final LayerNorm of each group's last prefix position (`p = st - 1`) for §3.3 shared logits.
            // Kept as a small local Vec (`groups.len() * d`) so Pass 2 can reuse `scratch.ln`.
            let mut last_pre_x = Vec::with_capacity(mul_checked(groups.len(), d));
            for &(pre_off, pre_len) in &pre_spans {
                let last_r = pre_off + pre_len - 1;
                last_pre_x.extend_from_slice(&x_pre[last_r * d..(last_r + 1) * d]);
            }
            layer_norm(&last_pre_x, &self.lnf_w, &self.lnf_b)
        };

        between_passes();

        // --- Pass 2 (§3.2): Suffix forward pass using prefix K, V in `scratch.kv` ---
        let rd_suf = mul_checked(r_suf, d);
        let big_need_suf = mul_checked(12, rd_suf);
        if r_suf > 0 {
            let x_suf = ensure_len(&mut scratch.x, rd_suf);
            let ln_suf = ensure_len(&mut scratch.ln, rd_suf);
            let proj_suf = ensure_len(&mut scratch.proj, rd_suf);
            let big_suf = ensure_len(&mut scratch.big, big_need_suf);
            let kv_buf = &scratch.kv[..kv_need];
            let (ctx_d, kept_stride) = (mul_checked(self.ctx, d), mul_checked(2, mul_checked(self.ctx, d)));
            let kept: &[f32] = if pred_cache { pc(&mut scratch.pred).kv.ensure_len(mul_checked(self.layers.len(), kept_stride)) } else { &[] };

            for item in &suf_items {
                let pre_len = pre_spans[item.group_idx].1;
                let seq = &seqs[item.cand_idx].0;
                for rel in 0..item.suf_len - 1 {
                    let abs_pos = pre_len + rel;
                    self.emb_row(seq[abs_pos] as usize, &mut emb_tmp);
                    let p = &self.pos[abs_pos * d..][..d];
                    let r = item.suf_off + rel;
                    x_suf[r * d..(r + 1) * d].iter_mut().zip(emb_tmp.iter().zip(p)).for_each(|(o, (a, b))| *o = a + b);
                }
            }

            let (seg0, rest) = big_suf.split_at_mut(mul_checked(4, rd_suf));
            let (fc1, tanh_buf) = rest.split_at_mut(mul_checked(4, rd_suf));

            for (li, l) in self.layers.iter().enumerate() {
                {
                    let (qkv_suf, att_suf) = seg0.split_at_mut(mul_checked(3, rd_suf));
                    bias_rows_into(&l.qkv_b, r_suf, qkv_suf);
                    layer_norm_into(x_suf, &l.ln1_w, &l.ln1_b, ln_suf);
                    self.mul(be, ln_suf, &l.qkv_w, qkv_suf, (r_suf, d, 3 * d), false);

                    let kv_base = mul_checked(li, kv_layer_stride);
                    let (k_pre, v_pre) = kv_buf[kv_base..kv_base + kv_layer_stride].split_at(rd_kv);
                    let (k_kept, v_kept): (&[f32], &[f32]) =
                        if pred_cache { kept[li * kept_stride..(li + 1) * kept_stride].split_at(ctx_d) } else { (&[], &[]) };
                    att_suf.fill(0.0);
                    for item in &suf_items {
                        let (n, off, pre_len) = (hit[item.group_idx], kv_off[item.group_idx], pre_spans[item.group_idx].1);
                        let (suf_off, suf_len) = (item.suf_off, item.suf_len);
                        for hd in 0..h {
                            for rel in 0..suf_len - 1 {
                                let abs_ti = pre_len + rel;
                                let q = &qkv_suf[(suf_off + rel) * 3 * d + hd * dh..][..dh];
                                for tj in 0..n {
                                    let k = &k_kept[tj * d + hd * dh..][..dh];
                                    s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                for tj in n..pre_len {
                                    let k = &k_pre[(off + tj - n) * d + hd * dh..][..dh];
                                    s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                for rj in 0..=rel {
                                    let k = &qkv_suf[(suf_off + rj) * 3 * d + d + hd * dh..][..dh];
                                    s[pre_len + rj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                let m = s[..=abs_ti].iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                                // Scalar exp on both paths: identical to `hidden()`.
                                s[..=abs_ti].iter_mut().for_each(|e| *e = (*e - m).exp());
                                let sum: f32 = s[..=abs_ti].iter().sum();
                                let o = &mut att_suf[(suf_off + rel) * d + hd * dh..][..dh];
                                for tj in 0..n {
                                    let v = &v_kept[tj * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                                }
                                for tj in n..pre_len {
                                    let v = &v_pre[(off + tj - n) * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                                }
                                for rj in 0..=rel {
                                    let v = &qkv_suf[(suf_off + rj) * 3 * d + 2 * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[pre_len + rj] / sum * v);
                                }
                            }
                        }
                    }
                    bias_rows_into(&l.proj_b, r_suf, proj_suf);
                    self.mul(be, att_suf, &l.proj_w, proj_suf, (r_suf, d, d), false);
                    x_suf.iter_mut().zip(proj_suf.iter()).for_each(|(a, b)| *a += b);
                }
                bias_rows_into(&l.fc1_b, r_suf, fc1);
                layer_norm_into(x_suf, &l.ln2_w, &l.ln2_b, ln_suf);
                self.mul(be, ln_suf, &l.fc1_w, fc1, (r_suf, d, 4 * d), false);
                gelu_into(be, fc1, seg0, tanh_buf);
                bias_rows_into(&l.fc2_b, r_suf, proj_suf);
                self.mul(be, fc1, &l.fc2_w, proj_suf, (r_suf, 4 * d, d), false);
                x_suf.iter_mut().zip(proj_suf.iter()).for_each(|(a, b)| *a += b);
            }
            layer_norm_into(x_suf, &self.lnf_w, &self.lnf_b, ln_suf);
        }
        // Pass 2 has read the kept rows: now the call's prefix may replace them.
        if pred_cache {
            keep_pred_prefix(&groups, &hit, &kv_off, r_kv, self.layers.len(), d, self.ctx, scratch);
        }

        // --- Pass 3 (§3.3): One combined `mul_logits` for shared first-token rows + remaining suffix rows ---
        let rem_rows_cap = r_suf;
        let total_rows = groups.len() + rem_rows_cap;
        let rows_need = mul_checked(total_rows, d);
        let logits_in = ensure_len(&mut scratch.rows, rows_need);
        let lnf_suf = &scratch.ln[..rd_suf];
        let mut off = 0usize;
        logits_in[off..off + last_pre_lnf.len()].copy_from_slice(&last_pre_lnf);
        off += last_pre_lnf.len();
        let mut rem_targets: Vec<(usize, usize)> = Vec::with_capacity(rem_rows_cap);
        for item in &suf_items {
            let pre_len = pre_spans[item.group_idx].1;
            let seq = &seqs[item.cand_idx].0;
            for rel in 0..item.suf_len - 1 {
                let r = item.suf_off + rel;
                logits_in[off..off + d].copy_from_slice(&lnf_suf[r * d..(r + 1) * d]);
                off += d;
                rem_targets.push((item.cand_idx, seq[pre_len + rel + 1] as usize));
            }
        }
        assert_eq!(off, rows_need, "tinylm rows cursor mismatch");
        assert_eq!(groups.len() + rem_targets.len(), total_rows, "tinylm total_rows mismatch");

        let v = self.v;
        let logits_need = mul_checked(total_rows, v);
        let logits = ensure_len(&mut scratch.big, logits_need);
        logits.fill(0.0);
        self.mul_logits(be, logits_in, logits, (total_rows, d, v));

        let (mut ll, mut e) = (vec![0f64; seqs.len()], vec![0f32; v]);
        let (shared_logits, rem_logits) = logits.split_at_mut(mul_checked(groups.len(), v));
        // §3.3: compute max, exp, and f64 log_sum once per group for `p = st - 1` (first candidate char).
        for (z, g) in shared_logits.chunks_exact_mut(v).zip(&groups) {
            let m = z.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            // Capture every member's `z[first_tok] - m` before mutating `z` in place (matches `ll_batch` bit-for-bit).
            let zts: Vec<(usize, f32)> = g
                .members
                .iter()
                .map(|&cand_idx| {
                    let (q, st) = &seqs[cand_idx];
                    (cand_idx, z[q[*st] as usize] - m)
                })
                .collect();
            z.iter_mut().for_each(|x| *x -= m);
            exp_into(be, z, &mut e);
            let sum: f64 = e.iter().map(|&x| x as f64).sum();
            let log_sum = sum.ln();
            for (cand_idx, zt) in zts {
                ll[cand_idx] += (zt as f64 - log_sum) / LN10;
            }
        }
        // Remaining suffix positions (`p = st ..= seq.len() - 2`), added in ascending order per candidate.
        for (z, &(cand_idx, target)) in rem_logits.chunks_exact_mut(v).zip(&rem_targets) {
            let m = z.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            let zt = z[target] - m;
            z.iter_mut().for_each(|x| *x -= m);
            exp_into(be, z, &mut e);
            let sum: f64 = e.iter().map(|&x| x as f64).sum();
            ll[cand_idx] += (zt as f64 - sum.ln()) / LN10;
        }
        Ok(ll)
    }

    /// docs/spec/prediction.md §3.3 step 8: Pass 1 of the prediction row with the prefix its last call kept (`PredCache::kv`). A group's first
    /// `hit` rows are the kept rows (same tokens at the same absolute positions: the same numbers); only its rows `hit..` are computed, into
    /// `scratch.kv` from `kv_off`, attending to the kept rows then to the new ones, in Pass 1's order of every sum (the weights' products are
    /// row-independent, `APPLE_PREFIX_KV_MIN_D`). Returns the final LayerNorm of each group's last prefix row, as Pass 1 does. When the call will keep
    /// its prefix (`kept_group`), the kept length is set to 0 first and the new rows' residuals are written; `keep_pred_prefix` finishes after Pass 2.
    fn pass1_cached(
        &self, be: Backend, groups: &[PrefixGroup], hit: &[usize], kv_off: &[usize], scratch: &mut Scratch, max_seq_len: usize,
    ) -> Vec<f32> {
        let (d, h, nl, ctx) = (self.d, self.n_head, self.layers.len(), self.ctx);
        let dh = d / h;
        let scale = (dh as f32).sqrt();
        let r_new: usize = groups.iter().zip(hit).map(|(g, &n)| g.prefix.len() - n).sum();
        let rd_new = mul_checked(r_new, d);
        let kv_layer_stride = mul_checked(2, rd_new);
        let (ctx_d, kept_stride) = (mul_checked(ctx, d), mul_checked(2, mul_checked(ctx, d)));
        #[cfg(test)]
        prefix_kv_counter::PRED_NEW_ROWS.with(|c| c.set(r_new));

        if r_new > 0 {
            let x = ensure_len(&mut scratch.x, rd_new);
            let ln = ensure_len(&mut scratch.ln, rd_new);
            let proj = ensure_len(&mut scratch.proj, rd_new);
            let big = ensure_len(&mut scratch.big, mul_checked(12, rd_new));
            let kv_buf = ensure_len(&mut scratch.kv, mul_checked(nl, kv_layer_stride));
            let kept: &[f32] = pc(&mut scratch.pred).kv.ensure_len(mul_checked(nl, kept_stride));
            let mut emb_tmp = vec![0f32; d];
            for (gi, g) in groups.iter().enumerate() {
                for ti in hit[gi]..g.prefix.len() {
                    self.emb_row(g.prefix[ti] as usize, &mut emb_tmp);
                    let p = &self.pos[ti * d..][..d];
                    let r = kv_off[gi] + ti - hit[gi];
                    x[r * d..(r + 1) * d].iter_mut().zip(emb_tmp.iter().zip(p)).for_each(|(o, (a, b))| *o = a + b);
                }
            }
            let mut s = vec![0f32; max_seq_len];
            let (seg0, rest) = big.split_at_mut(mul_checked(4, rd_new));
            let (fc1, tanh_buf) = rest.split_at_mut(mul_checked(4, rd_new));
            for (li, l) in self.layers.iter().enumerate() {
                {
                    let (qkv, att) = seg0.split_at_mut(mul_checked(3, rd_new));
                    bias_rows_into(&l.qkv_b, r_new, qkv);
                    layer_norm_into(x, &l.ln1_w, &l.ln1_b, ln);
                    self.mul(be, ln, &l.qkv_w, qkv, (r_new, d, 3 * d), false);
                    let kv_base = mul_checked(li, kv_layer_stride);
                    let (k_new, v_new) = kv_buf[kv_base..kv_base + kv_layer_stride].split_at_mut(rd_new);
                    for (ri, row) in qkv.chunks_exact(3 * d).enumerate() {
                        k_new[ri * d..(ri + 1) * d].copy_from_slice(&row[d..2 * d]);
                        v_new[ri * d..(ri + 1) * d].copy_from_slice(&row[2 * d..3 * d]);
                    }
                    let (k_kept, v_kept) = kept[li * kept_stride..(li + 1) * kept_stride].split_at(ctx_d);
                    att.fill(0.0);
                    for (gi, g) in groups.iter().enumerate() {
                        let (n, off) = (hit[gi], kv_off[gi]);
                        for hd in 0..h {
                            for ti in n..g.prefix.len() {
                                let q = &qkv[(off + ti - n) * 3 * d + hd * dh..][..dh];
                                for tj in 0..n {
                                    let k = &k_kept[tj * d + hd * dh..][..dh];
                                    s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                for tj in n..=ti {
                                    let k = &k_new[(off + tj - n) * d + hd * dh..][..dh];
                                    s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                                }
                                let m = s[..=ti].iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                                // Scalar exp on both paths: identical to `hidden()`.
                                s[..=ti].iter_mut().for_each(|e| *e = (*e - m).exp());
                                let sum: f32 = s[..=ti].iter().sum();
                                let o = &mut att[(off + ti - n) * d + hd * dh..][..dh];
                                for tj in 0..n {
                                    let v = &v_kept[tj * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                                }
                                for tj in n..=ti {
                                    let v = &v_new[(off + tj - n) * d + hd * dh..][..dh];
                                    o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                                }
                            }
                        }
                    }
                    bias_rows_into(&l.proj_b, r_new, proj);
                    self.mul(be, att, &l.proj_w, proj, (r_new, d, d), false);
                    x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);
                }
                bias_rows_into(&l.fc1_b, r_new, fc1);
                layer_norm_into(x, &l.ln2_w, &l.ln2_b, ln);
                self.mul(be, ln, &l.fc1_w, fc1, (r_new, d, 4 * d), false);
                gelu_into(be, fc1, seg0, tanh_buf);
                bias_rows_into(&l.fc2_b, r_new, proj);
                self.mul(be, fc1, &l.fc2_w, proj, (r_new, 4 * d, d), false);
                x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);
            }
        }

        // The residual of a row after the last layer: a kept row, or a row just computed.
        let x_new = &scratch.x.ensure_len(rd_new)[..rd_new];
        let c = pc(&mut scratch.pred);
        let kept_x = c.x.ensure_len(ctx_d);
        let mut last_pre_x = Vec::with_capacity(mul_checked(groups.len(), d));
        for (gi, g) in groups.iter().enumerate() {
            let ti = g.prefix.len() - 1;
            if ti < hit[gi] {
                last_pre_x.extend_from_slice(&kept_x[ti * d..(ti + 1) * d]);
            } else {
                let r = kv_off[gi] + ti - hit[gi];
                last_pre_x.extend_from_slice(&x_new[r * d..(r + 1) * d]);
            }
        }
        // Pass 2 still reads the kept K/V rows, which `keep_pred_prefix` replaces after it; the kept length is 0 until then, so a call that stops
        // in between (a panic, a poisoned lock) leaves nothing half kept.
        if let Some(gi) = kept_group(groups, hit) {
            c.len = 0;
            c.written = c.written.max(groups[gi].prefix.len());
            let (n, off) = (hit[gi], kv_off[gi]);
            for ti in n..groups[gi].prefix.len() {
                let r = off + ti - n;
                kept_x[ti * d..(ti + 1) * d].copy_from_slice(&x_new[r * d..(r + 1) * d]);
            }
        }
        layer_norm(&last_pre_x, &self.lnf_w, &self.lnf_b)
    }

    /// `rerank` with the colloquial term (docs/spec/semantic-rerank.md §4, §4.4): the same first `TOPK`
    /// candidates and `ll_many`, then col_i = `co.col(words[i])` for the word split of each candidate, ll_eff = `colloquial::fuse(ll, col, alpha)`, and
    /// `pick` with `colloquial::cell(level)`, the level's registered alpha, tau and delta, not the file's. A col that is not finite drops the term for this call: the plain `pick` with the file's chat triple of the same
    /// `level` (`colloquial::guarded_pick`). `masked` masks the candidates as in `rerank`, in the fused pick and in its fallback. The engine
    /// and the evaluation CLI both call this one function. Returns the chosen index and the raw LLs, as `rerank` does.
    ///
    /// Direct callers on `Backend::Plain` share the same `RerankTree` retention lifecycle documented on [`TinyLm::rerank`].
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_colloquial(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner(ng, cands, words, key, co, level, masked, learn, &[], true, None, None)
    }

    /// Like [`TinyLm::rerank_colloquial`], passing precomputed `broken_curated_counts` for anti-split soft margin (`GAMMA_SPLIT`).
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_colloquial_with_broken(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning, broken: &[u16],
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner(ng, cands, words, key, co, level, masked, learn, broken, true, None, None)
    }

    /// Like [`TinyLm::rerank_colloquial`], but never skips the forward pass on confident spans so callers such as `--tinylm-scores` always get `ll`.
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_colloquial_with_ll(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner(ng, cands, words, key, co, level, masked, learn, &[], false, None, None)
    }

    /// Like [`TinyLm::rerank_colloquial_with_ll`], passing precomputed `broken_curated_counts` for anti-split soft margin (`GAMMA_SPLIT`).
    #[allow(clippy::too_many_arguments)]
    pub fn rerank_colloquial_with_ll_broken(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning, broken: &[u16],
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner(ng, cands, words, key, co, level, masked, learn, broken, false, None, None)
    }

    /// `rerank_colloquial_with_broken` for a rerank job, with explicit `append_eos` control and `planned_epoch` as in [`TinyLm::rerank_known_eos`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rerank_colloquial_known_eos(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning, broken: &[u16], known: Option<&[f64]>, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner_eos(ng, cands, words, key, co, level, masked, learn, broken, true, known, append_eos && self.use_eos, planned_epoch)
    }

    #[allow(clippy::too_many_arguments)]
    fn rerank_colloquial_inner(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning, broken: &[u16], skip_confident: bool, known: Option<&[f64]>, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        self.rerank_colloquial_inner_eos(ng, cands, words, key, co, level, masked, learn, broken, skip_confident, known, self.use_eos, planned_epoch)
    }

    #[allow(clippy::too_many_arguments)]
    fn rerank_colloquial_inner_eos(
        &self, ng: &[f64], cands: &[&str], words: &[Vec<&str>], key: &str, co: &Colloquial, level: RerankLevel,
        masked: &[bool], learn: &Learning, broken: &[u16], skip_confident: bool, known: Option<&[f64]>, append_eos: bool, planned_epoch: Option<u64>,
    ) -> Result<(usize, Option<Vec<f64>>), TinyLmError> {
        let n = cands.len().min(ng.len()).min(words.len()).min(TOPK);
        if n < 2 {
            return Ok((0, None));
        }
        if cands[..n].iter().any(|c| c.chars().count() > self.max_rerank_cand_len()) {
            return Err(TinyLmError::TooLong);
        }
        let col: Vec<f64> = words[..n].iter().map(|w| co.col(w)).collect();
        let plain = self.params(Profile::Chat, level);
        let cell = colloquial::cell(level);
        let eff_tau = if col.iter().all(|c| c.is_finite()) { cell.1 } else { plain.1 };
        if skip_confident && ng[0] - ng[1] >= eff_tau && !learn.b.iter().take(n).any(|&x| x != 0.0) {
            return Ok((0, None));
        }
        let Some(ll) = self.known_or_rerank_ll_eos(known, &cands[..n], key, append_eos, planned_epoch)? else { return Ok((0, None)) };
        let term = learn.term(&ll);
        Ok((colloquial::guarded_pick_penalized(&ng[..n], &ll, &col, cell, plain, masked, &term, broken), Some(ll)))
    }

    /// PROP-3AB-RERANK-PRED (docs/spec/semantic-rerank.md §6.1): whether `rerank_inner` (`colloquial` `None`, with `params`) or
    /// `rerank_colloquial_inner` (`Some((co, words))`, at `level`) is sure to return `Ok((0, None))` without the forward pass for a stretch with
    /// n-gram scores `ng`, SINIT weights `b` and candidates of `char_lens` characters, so the engine need not make a job for it. The same `n`,
    /// gate and `eff_tau` as those two functions; `false` (make the job) for invalid `params` and for a candidate longer than
    /// `max_rerank_cand_len()` (`ctx - 1`, or `ctx - 2` for SJTL0007; `TooLong` stays the job's). The comparison is the functions' own `ng[0] - ng[1] >= eff_tau`: a NaN gap or any non-zero (or NaN) weight is never a
    /// skip, and tau = +inf skips only a gap of +inf (as `rerank_inner` does).
    pub(crate) fn stretch_skips_confident(
        &self, ng: &[f64], b: &[f64], char_lens: &[usize], params: (f64, f64, f64), colloquial: Option<(&Colloquial, &[Vec<&str>])>,
        level: RerankLevel,
    ) -> bool {
        if !valid_params(params) {
            return false;
        }
        let n = match colloquial {
            Some((_, words)) => ng.len().min(char_lens.len()).min(words.len()).min(TOPK),
            None => ng.len().min(char_lens.len()).min(TOPK),
        };
        if n < 2 {
            return true;
        }
        if char_lens[..n].iter().any(|&len| len > self.max_rerank_cand_len()) {
            return false;
        }
        if b.iter().take(n).any(|&x| x != 0.0) {
            return false;
        }
        let gap = ng[0] - ng[1];
        let Some((co, words)) = colloquial else { return gap >= params.1 };
        // `col` (string lookups for every word) only says which of the two taus holds, so it is computed only when they answer differently.
        let (cell, plain) = (gap >= colloquial::cell(level).1, gap >= self.params(Profile::Chat, level).1);
        if cell == plain {
            return cell;
        }
        if words[..n].iter().all(|w| co.col(w).is_finite()) { cell } else { plain }
    }

    /// LL of each (k, c): the sum over the characters of c of log10 P(c_i | [BOS] + k + c_<i) (plus log10 P([EOS] | ...) for SJTL0007
    /// when c is non-empty), as `tinylm.ll_many` (characters outside the table are UNK; the oldest characters of k are dropped when the
    /// sequence exceeds the context, so the model sees the last min(|k|, ctx - 1 - |c|) characters of k, or ctx - 2 - |c| for SJTL0007;
    /// a c longer than `max_rerank_cand_len()` (`ctx - 1`, or `ctx - 2` for SJTL0007) characters is an error; an empty c is 0).
    pub fn ll_many(&self, items: &[(&str, &str)]) -> Result<Vec<f64>, TinyLmError> {
        self.ll_many_with(Backend::DEFAULT, items)
    }

    /// The token sequence `ll_many` scores for (k, c): `[BOS] + k + c` (or `[BOS] + k + c + [EOS]` for SJTL0007 when `c` is non-empty),
    /// paired with the index of the first token of `c`. Boundary-format models (v6/v7) read `SEP_CHAR` in `k` (and only in `k`) as `[SEP]`
    /// (`V - 1` for v6, `V - 2` for v7); every character outside the table, a candidate's NUL included, is UNK. The oldest tokens of `k` are
    /// dropped when the whole exceeds the context; a `c` longer than `ctx - 1` (or `ctx - 2` for v7) is `TooLong`. Empty `c` never appends
    /// `[EOS]` so SEC-11 skips the forward pass.
    pub fn sequence(&self, k: &str, c: &str) -> Result<(Vec<u32>, usize), TinyLmError> {
        self.sequence_inner(k, c, self.use_eos)
    }

    fn sequence_inner(&self, k: &str, c: &str, append_eos: bool) -> Result<(Vec<u32>, usize), TinyLmError> {
        let sep = self.sep_id();
        let id = |c: char| self.ids.id_of(c);
        let mut c_ids: Vec<u32> = c.chars().map(id).collect();
        if append_eos && !c_ids.is_empty() {
            c_ids.push(self.eos_id().expect("append_eos requires use_eos"));
        }
        if c_ids.len() > self.ctx - 1 {
            return Err(TinyLmError::TooLong);
        }
        let k_ids: Vec<u32> = k.chars().map(|ch| match sep { Some(sep) if ch == SEP_CHAR => sep, _ => id(ch) }).collect();
        let k_tail = &k_ids[k_ids.len().saturating_sub(self.ctx - 1 - c_ids.len())..];
        Ok(([&[BOS], k_tail, &c_ids[..]].concat(), 1 + k_tail.len()))
    }

    pub fn ll_many_with(&self, be: Backend, items: &[(&str, &str)]) -> Result<Vec<f64>, TinyLmError> {
        let mut out = Vec::with_capacity(items.len());
        let mut loan: Option<ScratchLoan<'_>> = None;
        for chunk in items.chunks(BATCH) {
            let seqs = chunk.iter().map(|(k, c)| self.sequence(k, c)).collect::<Result<Vec<_>, _>>()?;
            // SEC-11: no scored position (every c empty): every LL is 0 without running the model or creating Scratch.
            if seqs.iter().all(|(q, st)| q.len() <= *st) {
                out.resize(out.len() + seqs.len(), 0.0);
                continue;
            }
            let scratch = loan.get_or_insert_with(|| self.borrow_scratch()).as_mut();
            out.extend(self.ll_batch(be, &seqs, scratch));
        }
        Ok(out)
    }

    /// One right-padded batch: the hidden states, then the logits of only the positions that predict a token of c.
    fn ll_batch(&self, be: Backend, seqs: &[(Vec<u32>, usize)], scratch: &mut Scratch) -> Vec<f64> {
        // SEC-11: no scored position (every c empty): every LL is 0, as the products over zero rows would give, without running the model
        // (no matrix restored or pinned, no m = 0 product).
        if seqs.iter().all(|(q, st)| q.len() <= *st) {
            return vec![0.0; seqs.len()];
        }
        let (d, t) = (self.d, seqs.iter().map(|(q, _)| q.len()).max().unwrap());
        let mut ids = vec![PAD; mul_checked(seqs.len(), t)];
        for (b, (q, _)) in seqs.iter().enumerate() {
            ids[b * t..b * t + q.len()].copy_from_slice(q);
        }
        let lens: Vec<usize> = seqs.iter().map(|(q, _)| q.len()).collect();
        self.hidden(be, &ids, &lens, t, scratch);
        // Final-LayerNorm hidden states are in `scratch.ln[..ids.len() * d]`.
        // Position p of sequence b predicts token p + 1; the scored ones are p = st - 1 ..= len - 2.
        let total_rows: usize = seqs.iter().map(|(q, st)| q.len().saturating_sub(*st)).sum();
        let rows_need = mul_checked(total_rows, d);
        let rows = ensure_len(&mut scratch.rows, rows_need);
        let x = &scratch.ln[..mul_checked(ids.len(), d)];
        let mut targets = Vec::with_capacity(total_rows);
        let mut off = 0usize;
        for (b, (q, st)) in seqs.iter().enumerate() {
            for p in st - 1..q.len() - 1 {
                let src = mul_checked(b * t + p, d);
                rows[off..off + d].copy_from_slice(&x[src..src + d]);
                off += d;
                targets.push((b, q[p + 1] as usize));
            }
        }
        assert_eq!(off, rows_need, "tinylm rows cursor mismatch");
        assert_eq!(targets.len(), total_rows, "tinylm targets count mismatch");
        #[cfg(test)]
        ask_counter::ROWS.with(|c| c.set(c.get() + ids.len()));
        let v = self.v;
        let logits_need = mul_checked(total_rows, v);
        let logits = ensure_len(&mut scratch.big, logits_need);
        logits.fill(0.0);
        self.mul_logits(be, rows, logits, (total_rows, d, v));
        let (mut ll, mut e) = (vec![0f64; seqs.len()], vec![0f32; v]);
        for (z, &(b, target)) in logits.chunks_exact_mut(v).zip(&targets) {
            let m = z.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            let zt = z[target] - m;
            z.iter_mut().for_each(|x| *x -= m);
            exp_into(be, z, &mut e);
            let sum: f64 = e.iter().map(|&x| x as f64).sum();
            ll[b] += (zt as f64 - sum.ln()) / LN10;
        }
        ll
    }

    /// Writes the final-LayerNorm hidden states (B * T rows of d) of the padded batch `ids` (B * T)
    /// with real lengths `lens` into `scratch.ln[..ids.len() * d]`.
    /// Attention only runs for real positions and only looks backwards (the causal mask); padded rows are never read.
    fn hidden(&self, be: Backend, ids: &[u32], lens: &[usize], t: usize, scratch: &mut Scratch) {
        let (d, h) = (self.d, self.n_head);
        let (dh, rows) = (d / h, ids.len());
        let rd = mul_checked(rows, d);
        let big_need = mul_checked(12, rd);
        let x = ensure_len(&mut scratch.x, rd);
        let ln = ensure_len(&mut scratch.ln, rd);
        let proj = ensure_len(&mut scratch.proj, rd);
        let big = ensure_len(&mut scratch.big, big_need);

        let mut e = vec![0f32; d];
        for (r, &id) in ids.iter().enumerate() {
            self.emb_row(id as usize, &mut e);
            let p = &self.pos[r % t * d..][..d];
            x[r * d..(r + 1) * d].iter_mut().zip(e.iter().zip(p)).for_each(|(o, (a, b))| *o = a + b);
        }
        let scale = (dh as f32).sqrt();
        let mut s = vec![0f32; t];
        let (seg0, rest) = big.split_at_mut(mul_checked(4, rd));
        let (fc1, tanh_buf) = rest.split_at_mut(mul_checked(4, rd));
        for l in &self.layers {
            {
                let (qkv, att) = seg0.split_at_mut(mul_checked(3, rd));
                bias_rows_into(&l.qkv_b, rows, qkv);
                layer_norm_into(x, &l.ln1_w, &l.ln1_b, ln);
                self.mul(be, ln, &l.qkv_w, qkv, (rows, d, 3 * d), false);
                att.fill(0.0);
                for (b, &len) in lens.iter().enumerate() {
                    for hd in 0..h {
                        for ti in 0..len {
                            let q = &qkv[(b * t + ti) * 3 * d + hd * dh..][..dh];
                            for tj in 0..=ti {
                                let k = &qkv[(b * t + tj) * 3 * d + d + hd * dh..][..dh];
                                s[tj] = q.iter().zip(k).map(|(a, b)| a * b).sum::<f32>() / scale;
                            }
                            let m = s[..=ti].iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                            // Scalar exp on both paths: at most ctx values per row, where a vForce call per row costs more than it saves.
                            s[..=ti].iter_mut().for_each(|e| *e = (*e - m).exp());
                            let sum: f32 = s[..=ti].iter().sum();
                            let o = &mut att[(b * t + ti) * d + hd * dh..][..dh];
                            for tj in 0..=ti {
                                let v = &qkv[(b * t + tj) * 3 * d + 2 * d + hd * dh..][..dh];
                                o.iter_mut().zip(v).for_each(|(o, v)| *o += s[tj] / sum * v);
                            }
                        }
                    }
                }
                bias_rows_into(&l.proj_b, rows, proj);
                self.mul(be, att, &l.proj_w, proj, (rows, d, d), false);
                x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);
            }
            bias_rows_into(&l.fc1_b, rows, fc1);
            layer_norm_into(x, &l.ln2_w, &l.ln2_b, ln);
            self.mul(be, ln, &l.fc1_w, fc1, (rows, d, 4 * d), false);
            gelu_into(be, fc1, seg0, tanh_buf);
            bias_rows_into(&l.fc2_b, rows, proj);
            self.mul(be, fc1, &l.fc2_w, proj, (rows, 4 * d, d), false);
            x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);
        }
        layer_norm_into(x, &self.lnf_w, &self.lnf_b, ln);
    }

    /// docs/spec/semantic-rerank.md §2.4: logits dispatch counters (plus zeroed legacy B1 slab fields
    /// under Mode A unified streaming, where per-matrix `PurgeableSlab`s are retired in favor of
    /// `WeightScratchSlot`).
    #[cfg(target_vendor = "apple")]
    pub fn purgeable_stats(&self) -> PurgeableStats {
        use std::sync::atomic::Ordering::Relaxed;
        // Speed first: the B1 counters summed over this model's slabs; memory first has none and they stay 0.
        let mut s = self.slab_iter().fold(PurgeableStats::default(), |mut s, slab| {
            let c = slab.counts();
            s.slab_count += 1;
            s.alloc_ok += c.alloc_ok;
            s.pin_ok += c.pin_ok;
            s.volatile_ok += c.volatile_ok;
            s.empty_rebuilds += c.empty_rebuilds;
            s.fallbacks += c.fallbacks;
            s.currently_volatile += usize::from(c.volatile_now);
            s
        });
        s.logits_sme = self.logits_sme.load(Relaxed);
        s.logits_sme_fallback = self.logits_sme_fallback.load(Relaxed);
        s.logits_route_a = self.logits_route_a.load(Relaxed);
        s
    }

    /// Row `id` of the embedding (d values) into `out`. An int8 embedding reads just that one row
    /// (`d` bytes) via positioned I/O and restores it (`SEC-09`, `SEC-3B-01`).
    fn emb_row(&self, id: usize, out: &mut [f32]) {
        let d = self.d;
        match &self.emb.w {
            Weights::F32(w) => out.copy_from_slice(&w[id * d..][..d]),
            Weights::Q8 { at, scales } => {
                let off = at
                    .checked_add(mul_checked(id, d))
                    .unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                if d <= 512 {
                    let mut row_q = [0u8; 512];
                    let dst = &mut row_q[..d];
                    self.raw.read_exact_at(off, dst);
                    restore_rows(dst, &scales[id..id + 1], d, out);
                } else {
                    let mut row_q = vec![0u8; d];
                    self.raw.read_exact_at(off, &mut row_q);
                    restore_rows(&row_q, &scales[id..id + 1], d, out);
                }
            }
        }
    }

    /// c (m x n) += a (m x k) . w, as `gemm` with the matrix `w` (k x n, or n x k transposed when `trans_b`).
    /// Mode A unified streaming (`SEC-3B-01`, `SEC-3B-05`): reads Q8 bytes via positioned I/O into
    /// `WeightScratchSlot::q_buf` (reclaimed by `trim_memory()`), restores column blocks into `w_f32` on Apple
    /// Accelerate (`mul_cols`; a split f32 matrix goes through it too and an unsplit one makes the same single `gemm` call, so
    /// the two forms give the same bits), or runs
    /// unchanged `gemm_q8`/`rowpool::gemm_q8` on `Backend::Plain`.
    fn mul(&self, be: Backend, a: &[f32], w: &Matrix, c: &mut [f32], dims: (usize, usize, usize), trans_b: bool) {
        match &w.w {
            Weights::F32(b) => {
                // The same column blocks as an int8 matrix (`col_block`), so the two forms of one model give the same scores. Not
                // split (`col_block` = n): `gemm` below on the resident rows is the call an unsplit int8 matrix makes.
                #[cfg(target_vendor = "apple")]
                if be == Backend::Accelerate && !trans_b && col_block(dims.1, dims.2) < dims.2 {
                    check_gemm(a, b, c, dims);
                    let mut loan = self.borrow_weight_scratch();
                    return mul_cols(a, &mut loan.as_mut().w_f32, c, dims, |col0, cur, out| copy_cols(b, dims.2, col0, cur, out));
                }
                gemm(be, a, b, c, dims, trans_b)
            }
            Weights::Q8 { at, scales } => {
                let n_elems = mul_checked(w.rows, w.cols);
                if let Some(map) = self.raw.mapped() {
                    let q = map.get(*at..at.checked_add(n_elems).unwrap_or(usize::MAX)).unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                    return self.mul_mapped(be, a, w, q, scales, c, dims, trans_b);
                }
                let mut loan = self.borrow_weight_scratch();
                let ws = loan.as_mut();
                let q = ws.q_buf.ensure_len(n_elems);
                self.raw.read_exact_at(*at, q);
                #[cfg(target_vendor = "apple")]
                if be == Backend::Accelerate && !trans_b {
                    return mul_q8_cols(a, q, scales, &mut ws.w_f32, c, dims);
                }
                #[cfg(target_vendor = "apple")]
                if be == Backend::Accelerate {
                    let w_f32 = ws.w_f32.ensure_len(n_elems);
                    restore_rows(q, scales, w.cols, w_f32);
                    return gemm(be, a, w_f32, c, dims, trans_b);
                }
                let ran = match rowpool::current() {
                    Some(pool) if !trans_b && be == Backend::Plain => pool.gemm_q8(selected_kernel(), a, q, scales, c, dims),
                    _ => gemm_q8(selected_kernel(), a, q, scales, c, dims, trans_b),
                };
                // In release too: a kernel that did not run would leave `c` at the bias and pass it on as the result.
                assert!(ran, "the selected kernel is one this CPU has");
            }
        }
    }

    /// Speed first (`de894d8e`'s `mul`, docs/spec/semantic-rerank.md §2.4): `q` is the int8 matrix `w` in the kept mapping. On Accelerate it is
    /// restored whole into its purgeable slab (B1) and pinned for exactly this one `cblas_sgemm`, the same call on the same values as with the
    /// expanded matrix; one pin at a time, released before return. When the slab is not available (a Mach call failed, counted in
    /// `purgeable_stats().fallbacks`), and always on `Backend::Plain`, `gemm_q8` on the mapped bytes.
    #[allow(clippy::too_many_arguments)]
    fn mul_mapped(&self, be: Backend, a: &[f32], w: &Matrix, q: &[u8], scales: &[f32], c: &mut [f32], dims: (usize, usize, usize), trans_b: bool) {
        #[cfg(target_vendor = "apple")]
        if be == Backend::Accelerate {
            if let Some((slab, kind)) = self.slab_of(w) {
                assert_eq!(*kind, SlabKind::F32Dense, "F8a: dense Accelerate mul requires F32Dense slab");
                if let Some(pin) = slab.pin(|dst| restore_rows(q, scales, w.cols, dst)) {
                    // One whole-matrix product. Memory first splits a wide matrix into `col_block` blocks; for the shipped shapes the
                    // blocks equal the whole product bit for bit (`column_blocks_match_the_whole_matrix_bit_for_bit`, run on the M1 CI
                    // runner and SME Macs), so both modes score the shipped model the same. Reading the blocks in place here
                    // (`ldb` = the full width) rounded differently from the packed blocks on the M1 runner, and packing them would add a
                    // copy per product, so speed first keeps the whole product.
                    return gemm(be, a, &pin, c, dims, trans_b);
                }
                fell_back();
            }
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = w;
        // docs/spec/semantic-rerank.md §2.4: the not-transposed product splits by rows when this thread is in a pool's scope, on the portable
        // path only.
        let ran = match rowpool::current() {
            Some(pool) if !trans_b && be == Backend::Plain => pool.gemm_q8(selected_kernel(), a, q, scales, c, dims),
            _ => gemm_q8(selected_kernel(), a, q, scales, c, dims, trans_b),
        };
        // In release too: a kernel that did not run would leave `c` at the bias and pass it on as the result.
        assert!(ran, "the selected kernel is one this CPU has");
    }

    /// Speed first (`de894d8e`'s `mul_logits`): `c (m x V) += a (m x d) . emb^T` from the kept mapping. Apple dispatches by `logits_backend`:
    /// `Sme` over the compact int8 panel slab (or the mapped bytes directly when the pin is refused; on a runtime SME failure, the embedding
    /// restored into a temporary heap buffer and Route A); `RouteA` through `mul_mapped`. `Backend::Plain`: `gemm_q8` on the mapped bytes.
    fn mul_logits_mapped(&self, #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] be: Backend, a: &[f32], c: &mut [f32], dims: (usize, usize, usize)) {
        let w = &self.emb;
        let n_elems = mul_checked(w.rows, w.cols);
        let q_of = |at: usize| -> &[u8] {
            let map = self.raw.mapped().expect("mul_logits_mapped on a mapped model");
            map.get(at..at.checked_add(n_elems).unwrap_or(usize::MAX)).unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG))
        };
        #[cfg(target_vendor = "apple")]
        if be == Backend::Accelerate {
            use std::sync::atomic::Ordering::Relaxed;
            match self.logits_backend {
                #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                LogitsBackend::Sme => {
                    #[cfg(test)]
                    let injected = match self.inject_sme_error.load(Relaxed) {
                        1 => Some(tinylm_sme::SmeStatus::Tpidr2NonZero),
                        2 => Some(tinylm_sme::SmeStatus::UnsupportedSvl),
                        _ => None,
                    };
                    #[cfg(not(test))]
                    let injected: Option<tinylm_sme::SmeStatus> = None;
                    match &w.w {
                        Weights::Q8 { at, scales } => {
                            let q = q_of(*at);
                            let slab = self.slab_of(w);
                            if let Some((_, kind)) = slab {
                                assert_eq!(*kind, SlabKind::SmeQ8Panel, "F8a: SME logits requires SmeQ8Panel slab");
                            }
                            let status = if let Some(err) = injected {
                                err
                            } else if let Some(guard) = slab.and_then(|(s, _)| s.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(q, w.rows, w.cols, dst))) {
                                let panel = tinylm_sme::slab_as_bytes(&guard);
                                let st = tinylm_sme::gemm_q8_panel(a, panel, scales, c, dims);
                                drop(guard);
                                st
                            } else {
                                // §3.5: slab pin refused; run exact same SME definition directly on mapped bytes.
                                tinylm_sme::gemm_q8_direct(a, self.raw.mapped().expect("mapped"), *at, scales, c, dims)
                            };
                            if status == tinylm_sme::SmeStatus::Ok {
                                self.logits_sme.fetch_add(1, Relaxed);
                                return;
                            }
                            // §3.6 / §3.7 F8b: SME returned failure code; the pin is dropped: restore the embedding into a temporary heap
                            // buffer and run Route A.
                            self.logits_sme_fallback.fetch_add(1, Relaxed);
                            fell_back();
                            c.fill(0.0);
                            let mut tmp = vec![0f32; n_elems];
                            restore_rows(q, scales, w.cols, &mut tmp);
                            gemm(Backend::Accelerate, a, &tmp, c, dims, true);
                            return;
                        }
                        Weights::F32(b) => {
                            let status = if let Some(err) = injected { err } else { tinylm_sme::gemm_f32_trans_b(a, b, c, dims) };
                            if status == tinylm_sme::SmeStatus::Ok {
                                self.logits_sme.fetch_add(1, Relaxed);
                                return;
                            }
                            self.logits_sme_fallback.fetch_add(1, Relaxed);
                            fell_back();
                            c.fill(0.0);
                            gemm(Backend::Accelerate, a, b, c, dims, true);
                            return;
                        }
                    }
                }
                #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
                LogitsBackend::Sme => {
                    unreachable!("LogitsBackend::Sme is only constructible on macOS aarch64");
                }
                LogitsBackend::RouteA => {
                    self.logits_route_a.fetch_add(1, Relaxed);
                    return match &w.w {
                        Weights::F32(b) => gemm(Backend::Accelerate, a, b, c, dims, true),
                        Weights::Q8 { at, scales } => self.mul_mapped(Backend::Accelerate, a, w, q_of(*at), scales, c, dims, true),
                    };
                }
                LogitsBackend::Plain => {}
            }
        }
        match &w.w {
            Weights::F32(b) => gemm(Backend::Plain, a, b, c, dims, true),
            Weights::Q8 { at, scales } => {
                let ran = gemm_q8(selected_kernel(), a, q_of(*at), scales, c, dims, true);
                assert!(ran, "the selected kernel is one this CPU has");
            }
        }
    }

    /// Bounded-memory Route A logits streaming helper for Apple (`Backend::Accelerate`, `SEC-3B-01`, `SEC-3B-05`):
    /// streams `emb` in `chunk_n`-row chunks (an int8 `emb` restored into `<= 1 MiB` f32 in `WeightScratchSlot::w_f32`, an f32
    /// `emb` sliced from its resident rows), keeping
    /// user-derived `c_chunk` strictly local (dropped before return, never cached in `WeightScratchSlot`),
    /// with copy-in/copy-out preserving exact `c += a · b^T` (`beta = 1.0`, `-0.0`) semantics.
    #[cfg(target_vendor = "apple")]
    fn mul_logits_route_a_stream(&self, a: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize)) {
        assert!(
            m.checked_mul(k) == Some(a.len())
                && m.checked_mul(n) == Some(c.len())
                && self.emb.rows == n
                && self.emb.cols == k
                && match &self.emb.w {
                    Weights::F32(b) => n.checked_mul(k) == Some(b.len()),
                    Weights::Q8 { scales, .. } => scales.len() == n,
                },
            "gemm: matrix lengths do not match"
        );
        #[cfg(test)]
        self.route_a_stream_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if m == 0 || n == 0 {
            return;
        }
        // An f32 `emb` goes through the same chunks as an int8 one (see `col_block`): the two forms of one model give the same scores.
        let chunk_n = ((1usize << 20) / k.max(1).saturating_mul(4)).clamp(1, 512);
        let mut c_chunk = vec![0f32; mul_checked(m, chunk_n)];
        // Only an int8 `emb` needs the weight scratch; an f32 one is sliced in place.
        let mut loan = matches!(self.emb.w, Weights::Q8 { .. }).then(|| self.borrow_weight_scratch());
        for col0 in (0..n).step_by(chunk_n) {
            let cur_n = (n - col0).min(chunk_n);
            let chunk_elems = mul_checked(cur_n, k);
            let w_f32: &[f32] = match &self.emb.w {
                Weights::F32(b) => &b[col0 * k..col0 * k + chunk_elems],
                Weights::Q8 { at, scales } => {
                    let ws = loan.as_mut().expect("an int8 emb holds the weight scratch").as_mut();
                    let q = ws.q_buf.ensure_len(chunk_elems);
                    let off = at
                        .checked_add(mul_checked(col0, k))
                        .unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                    self.raw.read_exact_at(off, q);
                    let w_f32 = ws.w_f32.ensure_len(chunk_elems);
                    restore_rows(q, &scales[col0..col0 + cur_n], k, w_f32);
                    w_f32
                }
            };
            let cc = &mut c_chunk[..mul_checked(m, cur_n)];
            for i in 0..m {
                let row_off = i * n + col0;
                cc[i * cur_n..(i + 1) * cur_n].copy_from_slice(&c[row_off..row_off + cur_n]);
            }
            gemm(Backend::Accelerate, a, w_f32, cc, (m, k, cur_n), true);
            for i in 0..m {
                let row_off = i * n + col0;
                c[row_off..row_off + cur_n].copy_from_slice(&cc[i * cur_n..(i + 1) * cur_n]);
            }
        }
    }

    /// Logits matrix product `c (m x V) += a (m x d) . emb^T` (ITEM-E §3.5–§3.7, Slice 3B-1 Mode A).
    /// - Apple (`Backend::Accelerate`):
    ///   - `LogitsBackend::Sme`: streams Q8 `emb` via `tinylm_sme::gemm_q8_direct_stream` into `WeightScratchSlot::q_buf`
    ///     (`<= 1 MiB` for `d <= 2048`). On runtime SME failure (`TPIDR2_EL0 != 0` / `SVL != 64`), resets `c` and
    ///     falls back to bounded-memory `mul_logits_route_a_stream` (`SEC-3B-01`).
    ///   - `LogitsBackend::RouteA`: streams via `mul_logits_route_a_stream`.
    /// - `Backend::Plain` (Windows, Linux, explicit Plain calls): streams Q8 `emb` in `per`-aligned chunks
    ///   into `WeightScratchSlot::q_buf` with inner `per`-row tiles directly into `c` (0 ULP match to `gemm_q8`, `SEC-3B-05`).
    fn mul_logits(&self, #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] be: Backend, a: &[f32], c: &mut [f32], dims: (usize, usize, usize)) {
        if self.raw.mapped().is_some() {
            return self.mul_logits_mapped(be, a, c, dims);
        }
        #[cfg(target_vendor = "apple")]
        if be == Backend::Accelerate {
            use std::sync::atomic::Ordering::Relaxed;
            match self.logits_backend {
                #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                LogitsBackend::Sme => {
                    #[cfg(test)]
                    let injected = match self.inject_sme_error.load(Relaxed) {
                        1 => Some(tinylm_sme::SmeStatus::Tpidr2NonZero),
                        2 => Some(tinylm_sme::SmeStatus::UnsupportedSvl),
                        _ => None,
                    };
                    #[cfg(not(test))]
                    let injected: Option<tinylm_sme::SmeStatus> = None;

                    match &self.emb.w {
                        Weights::Q8 { at, scales } => {
                            let status = if let Some(err) = injected {
                                err
                            } else {
                                let (_, k, _) = dims;
                                let chunk_rows = tinylm_sme::stream_chunk_rows(k);
                                let chunk_bytes = mul_checked(chunk_rows, k);
                                let mut loan = self.borrow_weight_scratch();
                                let q_buf = loan.as_mut().q_buf.ensure_len(chunk_bytes);
                                tinylm_sme::gemm_q8_direct_stream(
                                    a,
                                    q_buf,
                                    |row0, rows, dst| {
                                        let off = at
                                            .checked_add(mul_checked(row0, k))
                                            .unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                                        debug_assert_eq!(dst.len(), rows * k);
                                        self.raw.read_exact_at(off, dst);
                                    },
                                    scales,
                                    c,
                                    dims,
                                )
                            };
                            if status == tinylm_sme::SmeStatus::Ok {
                                self.logits_sme.fetch_add(1, Relaxed);
                                return;
                            }
                            // §3.6 / §3.7 F8b / SEC-3B-01: SME returned failure code (TPIDR2_EL0 != 0 or SVL != 64);
                            // loan is already dropped, reset `c` and fall back to bounded-memory streaming Route A.
                            self.logits_sme_fallback.fetch_add(1, Relaxed);
                            fell_back();
                            c.fill(0.0);
                            self.mul_logits_route_a_stream(a, c, dims);
                            return;
                        }
                        Weights::F32(b) => {
                            let status = if let Some(err) = injected {
                                err
                            } else {
                                tinylm_sme::gemm_f32_trans_b(a, b, c, dims)
                            };
                            if status == tinylm_sme::SmeStatus::Ok {
                                self.logits_sme.fetch_add(1, Relaxed);
                                return;
                            }
                            self.logits_sme_fallback.fetch_add(1, Relaxed);
                            fell_back();
                            c.fill(0.0);
                            // The same Route A chunks as an int8 `emb` (see `col_block`).
                            self.mul_logits_route_a_stream(a, c, dims);
                            return;
                        }
                    }
                }
                #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
                LogitsBackend::Sme => {
                    unreachable!("LogitsBackend::Sme is only constructible on macOS aarch64");
                }
                LogitsBackend::RouteA => {
                    self.logits_route_a.fetch_add(1, Relaxed);
                    self.mul_logits_route_a_stream(a, c, dims);
                    return;
                }
                LogitsBackend::Plain => {}
            }
        }
        // Portable / Backend::Plain path: stream Q8 `emb` in `per`-aligned chunks with inner `per`-row
        // tiles directly into `c` (zero `c_chunk`, 0 ULP bit-identical to `gemm_q8`, `SEC-3B-05`).
        match &self.emb.w {
            Weights::F32(b) => gemm(Backend::Plain, a, b, c, dims, true),
            Weights::Q8 { at, scales } => {
                let (m, k, n) = dims;
                assert!(
                    m.checked_mul(k) == Some(a.len())
                        && m.checked_mul(n) == Some(c.len())
                        && self.emb.rows == n
                        && self.emb.cols == k
                        && scales.len() == n,
                    "gemm: matrix lengths do not match"
                );
                if m == 0 || n == 0 {
                    return;
                }
                let kernel = selected_kernel();
                let per = (32_768 / k.max(1)).clamp(1, 32);
                let chunk_rows_raw = ((512usize << 10) / k.max(1)).clamp(per, 1024);
                let chunk_rows = (chunk_rows_raw / per) * per;
                let mut loan = self.borrow_weight_scratch();
                let q_buf = loan.as_mut().q_buf.ensure_len(mul_checked(chunk_rows, k));
                let mut tile = vec![0f32; mul_checked(per, k)];
                for chunk0 in (0..n).step_by(chunk_rows) {
                    let cur_rows = (n - chunk0).min(chunk_rows);
                    let q_chunk = &mut q_buf[..mul_checked(cur_rows, k)];
                    let off = at
                        .checked_add(mul_checked(chunk0, k))
                        .unwrap_or_else(|| panic!("{}", crate::block_cache::IO_PANIC_MSG));
                    self.raw.read_exact_at(off, q_chunk);
                    for local_r0 in (0..cur_rows).step_by(per) {
                        let local_r1 = (local_r0 + per).min(cur_rows);
                        let r0 = chunk0 + local_r0;
                        let r1 = chunk0 + local_r1;
                        let rows_in_tile = local_r1 - local_r0;
                        let t = &mut tile[..rows_in_tile * k];
                        restore_rows(&q_chunk[local_r0 * k..local_r1 * k], &scales[r0..r1], k, t);
                        for i in 0..m {
                            let ran = gemm_kernel(
                                kernel,
                                &a[i * k..][..k],
                                t,
                                &mut c[i * n + r0..i * n + r1],
                                (1, k, rows_in_tile),
                                true,
                            );
                            assert!(ran, "the selected kernel is one this CPU has");
                        }
                    }
                }
            }
        }
    }
}

/// Writes `rows` copies of `b` into `dst` (the bias; the product is then accumulated onto it).
fn bias_rows_into(b: &[f32], rows: usize, dst: &mut [f32]) {
    let width = b.len();
    assert_eq!(dst.len(), mul_checked(rows, width), "tinylm bias_rows_into length mismatch");
    for row in dst.chunks_exact_mut(width) {
        row.copy_from_slice(b);
    }
}

/// `rows` copies of `b` as a freshly allocated `Vec` (used by tests).
#[cfg(test)]
fn bias_rows(b: &[f32], rows: usize) -> Vec<f32> {
    let mut dst = vec![0f32; mul_checked(rows, b.len())];
    bias_rows_into(b, rows, &mut dst);
    dst
}

/// LayerNorm over the last axis into `dst`, eps 1e-5, as numpy: (x - mean) / sqrt(var + eps) * w + b.
fn layer_norm_into(x: &[f32], w: &[f32], b: &[f32], dst: &mut [f32]) {
    let d = w.len();
    assert_eq!(dst.len(), x.len(), "tinylm layer_norm_into length mismatch");
    assert_eq!(b.len(), d, "tinylm layer_norm_into bias length mismatch");
    assert!(d > 0 && x.len().is_multiple_of(d), "tinylm layer_norm_into shape mismatch");
    for (row, out_row) in x.chunks_exact(d).zip(dst.chunks_exact_mut(d)) {
        let mu = row.iter().map(|&v| v as f64).sum::<f64>() / d as f64;
        let var = row.iter().map(|&v| (v as f64 - mu).powi(2)).sum::<f64>() / d as f64;
        let inv = 1.0 / (var + 1e-5).sqrt();
        for ((o, &v), (&w, &b)) in out_row.iter_mut().zip(row).zip(w.iter().zip(b)) {
            *o = ((v as f64 - mu) * inv) as f32 * w + b;
        }
    }
}

/// LayerNorm over the last axis returning a fresh `Vec` (used for small per-group slices).
fn layer_norm(x: &[f32], w: &[f32], b: &[f32]) -> Vec<f32> {
    let mut out = vec![0f32; x.len()];
    layer_norm_into(x, w, b, &mut out);
    out
}

/// GELU, tanh form: 0.5 x (1 + tanh(0.7978845608028654 (x + 0.044715 x^3))), using caller-provided
/// scratch buffers `u` and `t` of the same length as `x`.
fn gelu_into(be: Backend, x: &mut [f32], u: &mut [f32], t: &mut [f32]) {
    assert_eq!(u.len(), x.len(), "tinylm gelu_into u length mismatch");
    assert_eq!(t.len(), x.len(), "tinylm gelu_into t length mismatch");
    for (o, &v) in u.iter_mut().zip(x.iter()) {
        *o = 0.797_884_560_802_865_4_f32 * (v + 0.044715_f32 * v * v * v);
    }
    tanh_into(be, u, t);
    x.iter_mut().zip(t.iter()).for_each(|(v, t)| *v = 0.5 * *v * (1.0 + t));
}

/// ITEM-E §3.2 (rev 6.5): minimum model dimension `d` for which Apple `Backend::Accelerate`
/// runs the §3.2/§3.3 shared prefix-KV and shared first-token logits split.
///
/// Measured on Apple M6 / macOS 27.0 (identical under MULTI and SINGLE BLAS threading):
/// - Small-matrix micro-kernel switches up to 4,235 ULP: `d = 16` at `m < 16`, `d = 32` at
///   `m <= 11`, `d = 64` at `m*k*n <= 24,576`, and `d = 96` `proj` at `m = 2`.
/// - Single 0-ULP class ranges:
///   - `d = 128`: all 5 shapes (`proj`/`qkv`/`fc1`/`fc2`/`logits(V=120,256)`) `m = 2..=128`.
///   - `d = 256`/`384`: `proj` `m = 2..=600`.
///   - `d = 512` (shipped `tinylm.sjtl`): all 5 shapes (`qkv`/`proj`/`fc1`/`fc2` `m = 2..=1024`,
///     `logits(V=10378)` `m = 2..=128`).
///
/// Measured on GitHub macOS runner (Apple M1, Route A, identical under MULTI and SINGLE BLAS
/// threading):
/// - `d = 256` `fc1` (`K = 256, N = 1024, trans_b = false`) switches to a different micro-kernel
///   at `m = 2..=16` and 16-row tail blocks of larger `m` (59/1024 elements differ, max 50 ULP).
/// - Measured shapes for `d = 128`, `384`, `512` and other `d = 256` shapes are single-class.
///
/// `d = 512` has all 5 shapes measured single-class and row-position-invariant on both M1 and M6,
/// and shipped `tinylm.sjtl` on M1 `dev302` has 0 differences across all 236 rows. Dimensions below
/// 512 are unverified across all shapes on at least one Apple Silicon generation, so Apple
/// `Backend::Accelerate` batch-composition invariance holds only for `d >= 512`; `Backend::Plain`
/// is unrestricted.
#[cfg(target_vendor = "apple")]
pub(crate) const APPLE_PREFIX_KV_MIN_D: usize = 512;

/// ITEM-E §3.2 (rev 6.5): minimum prefix rows saved (`saved_prefix_rows(&groups)`) required to
/// enter the §3.2/§3.3 shared prefix-KV + shared first-token logits split (applies to ALL
/// backends: Apple SME, Apple Route A, and `Backend::Plain`).
///
/// Measured on M1 runner `dev302`:
/// - 177/236 rows have `[BOS]`-only prefix (`r_pre = 1`, `saved = 7` for 8 candidates), where the
///   prefix pass rereads all 4 linear layers (~5.6 ms p50) to save ~1.7 ms, regressing `dev302`
///   p50 by +16–25% and adding ~6 MiB allocator dirty pages.
/// - Sweeping 0/8/16/32/64/96 on the M1 runner, threshold 32 runs 59 rows via shared prefix-KV,
///   improves `dev302` p50 by 0.83 ms vs commit 1, improves p95 by 3.8–5.7 ms, keeps RSS delta at
///   +1.7 MiB, and produces byte-identical picks (8/16/32 partition `dev302` identically, so 32
///   leaves headroom).
/// - `Backend::Plain` is row-count-invariant so applying this gate changes zero score bits.
const MIN_SAVED_PREFIX_ROWS: usize = 32;

std::thread_local! {
    /// A product on this thread left its usual path since the last `take_fell_back`.
    static FELL_BACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A product goes another way than it does on every other call: a slab the system would not pin, or an SME product that failed at run time. Its last
/// bits may differ, so the LLs made with it answer this one question only (docs/spec/semantic-rerank.md §6.3).
#[cfg(target_vendor = "apple")]
fn fell_back() {
    FELL_BACK.with(|f| f.set(true));
}

/// Whether a product on this thread fell back since the last call. The counters of `purgeable_stats` cannot say it: they count every thread's.
pub(crate) fn take_fell_back() -> bool {
    FELL_BACK.with(|f| f.replace(false))
}

/// Test-only, per thread: how often a rerank asked the model (`TinyLm::rerank_ll`), and the rows the model computed, one for each token.
#[cfg(test)]
pub(crate) mod ask_counter {
    use std::cell::Cell;

    std::thread_local! {
        pub(crate) static ASKS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static ROWS: Cell<usize> = const { Cell::new(0) };
        /// The next `TinyLm::trim_memory` panics.
        pub(crate) static TRIM_PANICS: Cell<bool> = const { Cell::new(false) };
    }
}

/// Test-only (ITEM-E §5 #3 rev 6.4): thread-local counter of invocations that actually enter
/// the §3.2/§3.3 shared prefix-KV + shared first-token logits path (not `pub`, not in `PurgeableStats`).
#[cfg(test)]
mod prefix_kv_counter {
    use std::cell::Cell;

    std::thread_local! {
        static SHARED_PATH_CALLS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn inc() {
        SHARED_PATH_CALLS.with(|c| c.set(c.get() + 1));
    }

    pub(super) fn count() -> usize {
        SHARED_PATH_CALLS.with(|c| c.get())
    }

    std::thread_local! {
        /// The prefix rows the row's last `pass1_cached` computed (the rest came from the kept prefix).
        pub(super) static PRED_NEW_ROWS: Cell<usize> = const { Cell::new(usize::MAX) };
        /// The last released `PredCache`: its written token slots, and how many were not zero by then.
        pub(super) static PRED_DROPPED: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    }
}

/// docs/spec/prediction.md §3.3 step 8: how many first rows of each group's prefix are the kept prefix's (`PredCache::toks`, `len` of them),
/// where each group's other rows go in `scratch.kv` (packed in group order), and how many those are.
fn pred_hits(groups: &[PrefixGroup], scratch: &mut Scratch) -> (Vec<usize>, Vec<usize>, usize) {
    let kept_len = pc(&mut scratch.pred).len;
    let kept = &pc(&mut scratch.pred).toks.ensure_len(kept_len)[..kept_len];
    let hit: Vec<usize> = groups.iter().map(|g| g.prefix.iter().zip(kept).take_while(|(a, b)| **a == b.to_bits()).count()).collect();
    let mut kv_off = Vec::with_capacity(groups.len());
    let mut r_new = 0usize;
    for (g, &n) in groups.iter().zip(&hit) {
        kv_off.push(r_new);
        r_new += g.prefix.len() - n;
    }
    (hit, kv_off, r_new)
}

/// The group whose prefix the call keeps: the longest (the first of equal ones), unless it is all kept rows already (then the kept prefix stays,
/// whatever its length).
fn kept_group(groups: &[PrefixGroup], hit: &[usize]) -> Option<usize> {
    let gi = (0..groups.len()).rev().max_by_key(|&gi| groups[gi].prefix.len())?;
    (hit[gi] < groups[gi].prefix.len()).then_some(gi)
}

/// After Pass 2: the kept group's new K/V rows (in `scratch.kv`) and tokens become the kept prefix (`pass1_cached` wrote their residuals and set the
/// kept length to 0); its first `hit` rows are the kept ones already.
#[allow(clippy::too_many_arguments)]
fn keep_pred_prefix(groups: &[PrefixGroup], hit: &[usize], kv_off: &[usize], r_kv: usize, nl: usize, d: usize, ctx: usize, scratch: &mut Scratch) {
    let Some(gi) = kept_group(groups, hit) else { return };
    let (g, n, off) = (&groups[gi], hit[gi], kv_off[gi]);
    let len = g.prefix.len();
    let (rd_kv, ctx_d) = (mul_checked(r_kv, d), mul_checked(ctx, d));
    let kv_buf = &scratch.kv.ensure_len(mul_checked(nl, mul_checked(2, rd_kv)))[..];
    let kept = pc(&mut scratch.pred).kv.ensure_len(mul_checked(nl, mul_checked(2, ctx_d)));
    for li in 0..nl {
        for (src, dst) in [(li * 2 * rd_kv, li * 2 * ctx_d), (li * 2 * rd_kv + rd_kv, li * 2 * ctx_d + ctx_d)] {
            kept[dst + n * d..dst + len * d].copy_from_slice(&kv_buf[src + off * d..src + (off + len - n) * d]);
        }
    }
    let toks = pc(&mut scratch.pred).toks.ensure_len(ctx);
    for (t, &id) in toks.iter_mut().zip(&g.prefix) {
        *t = f32::from_bits(id);
    }
    pc(&mut scratch.pred).len = len;
}

/// One effective-prefix group for `rerank_ll` (ITEM-E §3.1): all non-empty candidates whose
/// truncated `[BOS] + k_eff` prefix (`&seq[..st]`) is identical.
struct PrefixGroup {
    /// Truncated prefix tokens `[BOS] + k_eff` (length >= 1).
    prefix: Vec<u32>,
    /// Indices into `seqs` (and the returned `ll` vector) belonging to this group, in input order.
    members: Vec<usize>,
}

/// Groups non-empty sequences (`q.len() > st`) by exact truncated prefix `&q[..st]` in
/// deterministic first-seen order (ITEM-E §3.1). Empty candidates (`q.len() <= st`) are omitted.
fn group_by_effective_prefix(seqs: &[(Vec<u32>, usize)]) -> Vec<PrefixGroup> {
    let mut groups: Vec<PrefixGroup> = Vec::new();
    for (idx, (q, st)) in seqs.iter().enumerate() {
        if q.len() <= *st {
            continue;
        }
        let prefix = &q[..*st];
        if let Some(g) = groups.iter_mut().find(|g| g.prefix.as_slice() == prefix) {
            g.members.push(idx);
        } else {
            groups.push(PrefixGroup { prefix: prefix.to_vec(), members: vec![idx] });
        }
    }
    groups
}

/// Prefix rows saved across `groups` by running each shared prefix `[BOS] + k_eff` (including
/// `[BOS]`, after per-candidate truncation to `ctx - 1 - |c|`) once instead of once per member
/// (ITEM-E §3.2 rev 6.5).
fn saved_prefix_rows(groups: &[PrefixGroup]) -> usize {
    groups.iter().map(|g| g.members.len().saturating_sub(1) * g.prefix.len()).sum()
}

/// Which of `cands` (the n-gram's first candidates of one stretch; `syl` are the readings its first one used, `Lexicon::path_readings`) the rerank must not choose (docs/spec/decoder.md §3.6
/// docs/spec/decoder.md §7): the hand-added words (`ManualSet`) that the first candidate holds on their syllables are protected, and a candidate that does not hold
/// every one of them at the same place is masked. A manual word on other syllables, or that the first candidate does not hold, protects nothing; with nothing
/// protected no candidate is masked. The first candidate holds all it protects, so it is never masked. The one place this is decided: the engine calls it
/// once when it makes a rerank job and the evaluation CLI once per row, always with the decoder's order (its first candidate the base), and hand the result to
/// `rerank` / `rerank_colloquial` (permuted with the pool order of docs/spec/semantic-rerank.md §3.1.1 when that applies).
pub fn manual_mask(syl: &[String], cands: &[&str], manual: &ManualSet) -> Vec<bool> {
    manual_mask_at(syl, cands, manual, true)
}

/// `manual_mask` of a stretch that stands alone or not (`alone`: no character, letter or digit touches it). The rows marked `whole` protect
/// their word only in a stretch that stands alone and is that word; inside a sentence the rerank is free to change it.
pub fn manual_mask_at(syl: &[String], cands: &[&str], manual: &ManualSet, alone: bool) -> Vec<bool> {
    let mut masked = vec![false; cands.len()];
    let Some(first) = cands.first().filter(|_| !manual.is_empty()) else { return masked };
    let first: Vec<char> = first.chars().collect();
    let mut protected: Vec<(usize, &[char])> = Vec::new();
    for (w, r) in manual.iter() {
        for i in 0..(syl.len() + 1).saturating_sub(r.len()) {
            if syl[i..i + r.len()] == *r && first.get(i..i + w.len()) == Some(w) {
                protected.push((i, w));
            }
        }
    }
    if alone && manual.has_whole(&first, syl) {
        protected.push((0, &first));
    }
    if protected.is_empty() {
        return masked;
    }
    for (m, c) in masked.iter_mut().zip(cands) {
        let c: Vec<char> = c.chars().collect();
        *m = !protected.iter().all(|&(i, w)| c.get(i..i + w.len()) == Some(w));
    }
    masked
}

/// The S7a fusion with the S7e gate, tools/lib/fusegrid.py `pick` with its `delta`: the index of the chosen
/// candidate. Fewer than two candidates, or an n-gram margin (first minus second) of at least `tau`, keeps the first; otherwise
/// j = the highest s = `ng + alpha * ll` (ties to the better n-gram rank), and j replaces the first only when `s[j] - s[0] >= delta`.
/// Delta 0 is the S7a rule.
pub fn pick(ng: &[f64], ll: &[f64], alpha: f64, tau: f64, delta: f64) -> usize {
    pick_masked(ng, ll, alpha, tau, delta, &[], &[])
}

/// docs/spec/learning.md §7.4: what the sentence-start learning gives one stretch of a rerank job. `layer`: the longest layer
/// (fine, mid, coarse) that has a record at the stretch's start; only that layer's `b` is used. `b[i]` is
/// `w / (w + 1)` of the layer's record of the first character of candidate `i` (a missing entry is 0). `scale` multiplies all three registered
/// constants: 1 in production, the tests' knob (`Engine::set_eps_sinit`; 0 is no learning). `Learning::default()` is no learning.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Learning {
    pub layer: SinitLayer,
    pub b: Vec<f64>,
    pub scale: f64,
}

impl Learning {
    /// The learning term of every candidate, relative to the first (the anchor's is 0), for the small model's log-likelihoods `ll`. Fine layer:
    /// `EPS_SINIT_FINE * (b_i - b_0)`, both signs. Mid layer: `EPS_SINIT_MID * max(b_i - b_0, 0)` and only where `ll_i > ll_0`, else 0. Coarse layer: the same with
    /// `EPS_SINIT_COARSE`. The layers are never added. The result goes to `pick_masked` (and `colloquial::fused_pick`, `guarded_pick`) as their `learn`.
    pub fn term(&self, ll: &[f64]) -> Vec<f64> {
        let b = |i: usize| self.b.get(i).copied().unwrap_or(0.0);
        let gated = |eps: f64, i: usize| if ll[i] > ll[0] { self.scale * eps * (b(i) - b(0)).max(0.0) } else { 0.0 };
        (0..ll.len())
            .map(|i| match self.layer {
                SinitLayer::Fine => self.scale * EPS_SINIT_FINE * (b(i) - b(0)),
                SinitLayer::Mid => gated(EPS_SINIT_MID, i),
                SinitLayer::Coarse => gated(EPS_SINIT_COARSE, i),
            })
            .collect()
    }
}

/// `pick` where the candidates `masked` marks (`manual_mask`; a missing entry is false) cannot be chosen, and with the sentence-start learning
/// term `learn` (docs/spec/learning.md §7.4, §7.5; empty or all equal: none). The threshold `ng[0] - ng[1] >= tau`
/// and every score are those of the whole list; the first candidate is never masked, so there is always one to choose.
///
/// `learn[i]` is the learning term of candidate `i` (`Learning::term`; a missing entry is 0): candidate `i` scores `ng + alpha * ll + (learn[i] - learn[0])`, relative to the
/// first like the colloquial term. When the first minus second n-gram margin is `tau` or more and a candidate that can be chosen has
/// `learn[i] > learn[0]`, only such candidates may replace the first (a taught choice would otherwise be out of reach exactly where the n-gram
/// is sure), and by `delta` like any other; the others are out. Without a learned candidate nothing changes, and with `learn` all 0 every result is the
/// one `pick` always gave.
/// Soft margin (in `log10` units) subtracted per curated multi-character span from the rerank anchor
/// (`words[0]`) that a candidate splits (`broken_curated_counts`).
pub const GAMMA_SPLIT: f64 = 3.0;

/// For each candidate path in `words` (with `words[0]` as the rerank anchor), count how many
/// curated multi-character word spans `[a, b)` (`b - a >= 2` Unicode scalar values, `is_curated(w)`)
/// from `words[0]` are NOT contained inside any single word span `[c, d)` (`c <= a && d >= b`) of
/// candidate `i` AND do not preserve the exact same Unicode scalar surface over `[a, b)`.
/// Surface-identical re-segmentations (e.g. `["台北", "中心"]` vs `["台", "北", "中心"]`) are not
/// penalized because the rendered text over `[a, b)` is unchanged. `out[0]` is always `0`.
pub fn broken_curated_counts<W: AsRef<str>, P: AsRef<[W]>>(words: &[P], mut is_curated: impl FnMut(&str) -> bool) -> Vec<u16> {
    if words.len() < 2 {
        return vec![0; words.len()];
    }
    let mut anchor_chars: Vec<char> = Vec::new();
    let mut cur_spans: Vec<(usize, usize)> = Vec::new();
    for w in words[0].as_ref() {
        let ws = w.as_ref();
        let start = anchor_chars.len();
        anchor_chars.extend(ws.chars());
        let end = anchor_chars.len();
        if end - start >= 2 && is_curated(ws) {
            cur_spans.push((start, end));
        }
    }
    if cur_spans.is_empty() {
        return vec![0; words.len()];
    }
    let mut out = vec![0u16; words.len()];
    let mut cand_spans: Vec<(usize, usize)> = Vec::new();
    let mut cand_chars: Vec<char> = Vec::new();
    for (i, path) in words.iter().enumerate().skip(1) {
        cand_spans.clear();
        cand_chars.clear();
        for w in path.as_ref() {
            let start = cand_chars.len();
            cand_chars.extend(w.as_ref().chars());
            cand_spans.push((start, cand_chars.len()));
        }
        let mut broken = 0u16;
        for &(a, b) in &cur_spans {
            let covered = cand_spans.iter().any(|&(c, d)| c <= a && d >= b);
            let same_surface = cand_chars.get(a..b).is_some_and(|s| s == &anchor_chars[a..b]);
            if !covered && !same_surface {
                broken = broken.saturating_add(1);
            }
        }
        out[i] = broken;
    }
    out
}

pub fn pick_masked(ng: &[f64], ll: &[f64], alpha: f64, tau: f64, delta: f64, masked: &[bool], learn: &[f64]) -> usize {
    pick_masked_penalized(ng, ll, alpha, tau, delta, masked, learn, &[])
}

/// Like [`pick_masked`], subtracting `GAMMA_SPLIT * broken[i]` from each non-anchor candidate `i >= 1`
/// (`broken.get(i).copied().unwrap_or(0)`). `s0`, `sure`, `taught(i)`, `usable(i)`, and `best_s - s0 >= delta`
/// are unchanged.
#[allow(clippy::too_many_arguments)]
pub fn pick_masked_penalized(ng: &[f64], ll: &[f64], alpha: f64, tau: f64, delta: f64, masked: &[bool], learn: &[f64], broken: &[u16]) -> usize {
    if ng.len() < 2 {
        return 0;
    }
    let l = |i: usize| learn.get(i).copied().unwrap_or(0.0);
    let usable = |i: usize| masked.get(i) != Some(&true);
    let sure = ng[0] - ng[1] >= tau;
    let taught = |i: usize| l(i) > l(0);
    if sure && !(1..ng.len()).any(|i| usable(i) && taught(i)) {
        return 0;
    }
    let s0 = ng[0] + alpha * ll[0];
    let (mut best, mut best_s) = (0, s0);
    for i in 1..ng.len() {
        if !usable(i) || (sure && !taught(i)) {
            continue;
        }
        let bc = broken.get(i).copied().unwrap_or(0) as f64;
        let s = ng[i] + alpha * ll[i] + (l(i) - l(0)) - GAMMA_SPLIT * bc;
        if s > best_s {
            (best, best_s) = (i, s);
        }
    }
    if best_s - s0 >= delta {
        best
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uniform in +-s from a fixed LCG.
    fn rnd(state: &mut u64, s: f32) -> f32 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * s
    }

    /// How a random matrix is stored: f32, int8 rows plus f32 scales, or (`Dequant`) f32 holding exactly what the int8 form restores to, so an int8
    /// file and its `Dequant` twin are the same model, one through the int8 path and one through the f32 path.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Store {
        F32,
        Int8,
        Dequant,
    }

    /// A random matrix as the file stores it.
    fn put_mat(b: &mut Vec<u8>, st: &mut u64, store: Store, r: usize, c: usize) {
        let w: Vec<f32> = (0..r * c).map(|_| rnd(st, 0.3)).collect();
        if store == Store::F32 {
            w.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
            return;
        }
        let scales: Vec<f32> = w.chunks(c).map(|row| row.iter().fold(0f32, |m, x| m.max(x.abs())).max(1e-12) / 127.0).collect();
        let q: Vec<i8> = w.chunks(c).zip(&scales).flat_map(|(row, s)| row.iter().map(move |x| (x / s).round() as i8)).collect();
        if store == Store::Int8 {
            b.extend(q.iter().map(|&x| x as u8));
            scales.iter().for_each(|s| b.extend_from_slice(&s.to_le_bytes()));
        } else {
            for (row, s) in q.chunks(c).zip(&scales) {
                row.iter().for_each(|&x| b.extend_from_slice(&(x as f32 * s).to_le_bytes()));
            }
        }
    }

    /// A vector of `n` values near `g` (LayerNorm gains near 1, the rest near 0).
    fn put_vec(b: &mut Vec<u8>, st: &mut u64, n: usize, g: f32) {
        (0..n).for_each(|_| b.extend_from_slice(&(g + rnd(st, 0.1)).to_le_bytes()));
    }

    /// A random SJTL0001 file written the way export_sjtl.py lays it out (d = 64, 2 layers, 4 heads, V = 120): wide enough for
    /// the two matrix paths to differ in summation order.
    fn random_file(int8: bool) -> Vec<u8> {
        random_file_as(if int8 { Store::Int8 } else { Store::F32 })
    }

    fn random_file_as(store: Store) -> Vec<u8> {
        random_file_dims(store, 2, 4, 64, 64, 120)
    }

    fn random_file_dims(store: Store, n_layer: usize, n_head: usize, d: usize, ctx: usize, v: usize) -> Vec<u8> {
        let mut st = 0x2545_f491_4f6c_dd1du64;
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        for x in [VERSION, (store == Store::Int8) as u32, n_layer as u32, n_head as u32, d as u32, ctx as u32, v as u32] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in [0.7f64, 2.0, 0.7, 2.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[7u8; 32]);
        (0..v - 3).for_each(|i| b.extend_from_slice(&(0x4e00 + i as u32).to_le_bytes()));
        put_mat(&mut b, &mut st, store, v, d);
        put_mat(&mut b, &mut st, store, ctx, d);
        put_vec(&mut b, &mut st, d, 1.0);
        put_vec(&mut b, &mut st, d, 0.0);
        for _ in 0..n_layer {
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 3 * d);
            put_vec(&mut b, &mut st, 3 * d, 0.0);
            put_mat(&mut b, &mut st, store, d, d);
            put_vec(&mut b, &mut st, d, 0.0);
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 4 * d);
            put_vec(&mut b, &mut st, 4 * d, 0.0);
            put_mat(&mut b, &mut st, store, 4 * d, d);
            put_vec(&mut b, &mut st, d, 0.0);
        }
        b
    }

    /// A random SJTL0006 boundary-format file (magic `SJTL0006`, version 6, header 256 bytes,
    /// `flags = 1`, `left_len`, `boundary_k`, `V - 4` vocab chars + `[SEP]` at id `V - 1`,
    /// 3 profile triples, all-zero KN SHA; ITEM-E §5 #3).
    #[allow(clippy::too_many_arguments)]
    fn random_file_v6(
        store: Store, n_layer: usize, n_head: usize, d: usize, ctx: usize, v: usize, left_len: usize, boundary_k: usize,
    ) -> Vec<u8> {
        assert!(v >= 4 && ctx >= 3 && (1..=ctx - 2).contains(&left_len) && (1..=ctx - 2).contains(&boundary_k));
        let mut st = 0x6c62_272e_07bb_0142u64;
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC_V6);
        for x in [VERSION_V6, (store == Store::Int8) as u32, n_layer as u32, n_head as u32, d as u32, ctx as u32, v as u32] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in [0.7f64, 2.0, 0.7, 2.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[7u8; 32]); // ng_sha (end of HEADER = 100)
        for x in [0.0f64, 0.0] {
            b.extend_from_slice(&x.to_le_bytes()); // chat_delta, formal_delta (end of HEADER_V2 = 116)
        }
        // 4 extra triples: chat conservative/aggressive, formal conservative/aggressive (end of HEADER_V3 = 212)
        for x in [0.5f64, 2.0, 0.2, 0.9, 1.5, 0.0, 0.5, 2.0, 0.2, 0.9, 1.5, 0.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[0u8; 32]); // all-zero kn_sha (end of HEADER_V4 = 244)
        for x in [left_len as u32, 1u32, boundary_k as u32] {
            b.extend_from_slice(&x.to_le_bytes()); // left_len, flags=1 (boundary), boundary_k (end of HEADER_V6 = 256)
        }
        assert_eq!(b.len(), HEADER_V6);
        (0..v - 4).for_each(|i| b.extend_from_slice(&(0x4e00 + i as u32).to_le_bytes()));
        put_mat(&mut b, &mut st, store, v, d);
        put_mat(&mut b, &mut st, store, ctx, d);
        put_vec(&mut b, &mut st, d, 1.0);
        put_vec(&mut b, &mut st, d, 0.0);
        for _ in 0..n_layer {
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 3 * d);
            put_vec(&mut b, &mut st, 3 * d, 0.0);
            put_mat(&mut b, &mut st, store, d, d);
            put_vec(&mut b, &mut st, d, 0.0);
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 4 * d);
            put_vec(&mut b, &mut st, 4 * d, 0.0);
            put_mat(&mut b, &mut st, store, 4 * d, d);
            put_vec(&mut b, &mut st, d, 0.0);
        }
        b
    }

    /// A random SJTL0007 boundary + EOS format file (magic `SJTL0007`, version 7, header 256 bytes,
    /// `flags = 3`, `left_len`, `boundary_k`, `V - 5` vocab chars + `[SEP]` at `V - 2` + `[EOS]` at `V - 1`,
    /// 3 profile triples, all-zero KN SHA).
    #[allow(clippy::too_many_arguments)]
    fn random_file_v7(
        store: Store, n_layer: usize, n_head: usize, d: usize, ctx: usize, v: usize, left_len: usize, boundary_k: usize,
    ) -> Vec<u8> {
        assert!(v >= 5 && ctx >= 3 && (1..=ctx - 2).contains(&left_len) && (1..=ctx - 2).contains(&boundary_k));
        let mut st = 0x7c72_373e_17cb_0147u64;
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC_V7);
        for x in [VERSION_V7, (store == Store::Int8) as u32, n_layer as u32, n_head as u32, d as u32, ctx as u32, v as u32] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in [0.7f64, 2.0, 0.7, 2.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[7u8; 32]); // ng_sha (end of HEADER = 100)
        for x in [0.0f64, 0.0] {
            b.extend_from_slice(&x.to_le_bytes()); // chat_delta, formal_delta (end of HEADER_V2 = 116)
        }
        for x in [0.5f64, 2.0, 0.2, 0.9, 1.5, 0.0, 0.5, 2.0, 0.2, 0.9, 1.5, 0.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[0u8; 32]); // all-zero kn_sha (end of HEADER_V4 = 244)
        for x in [left_len as u32, FLAG_SEP | FLAG_EOS, boundary_k as u32] {
            b.extend_from_slice(&x.to_le_bytes()); // left_len, flags=3 (boundary+EOS), boundary_k (end of HEADER_V7 = 256)
        }
        assert_eq!(b.len(), HEADER_V7);
        (0..v - 5).for_each(|i| b.extend_from_slice(&(0x4e00 + i as u32).to_le_bytes()));
        put_mat(&mut b, &mut st, store, v, d);
        put_mat(&mut b, &mut st, store, ctx, d);
        put_vec(&mut b, &mut st, d, 1.0);
        put_vec(&mut b, &mut st, d, 0.0);
        for _ in 0..n_layer {
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 3 * d);
            put_vec(&mut b, &mut st, 3 * d, 0.0);
            put_mat(&mut b, &mut st, store, d, d);
            put_vec(&mut b, &mut st, d, 0.0);
            put_vec(&mut b, &mut st, d, 1.0);
            put_vec(&mut b, &mut st, d, 0.0);
            put_mat(&mut b, &mut st, store, d, 4 * d);
            put_vec(&mut b, &mut st, 4 * d, 0.0);
            put_mat(&mut b, &mut st, store, 4 * d, d);
            put_vec(&mut b, &mut st, d, 0.0);
        }
        b
    }

    /// The 100 header bytes of a version 1 file of these sizes (wtype 0, one head).
    fn header_v1(n_layer: usize, d: usize, ctx: usize, v: usize) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        for x in [VERSION, 0, n_layer as u32, 1, d as u32, ctx as u32, v as u32] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in [0.7f64, 2.0, 0.7, 2.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&[7u8; 32]);
        b
    }

    /// A file of exactly the length `parse` expects for these sizes, all tensors zero (finite), f32.
    fn zero_file(n_layer: usize, d: usize, ctx: usize, v: usize) -> Vec<u8> {
        let mut b = header_v1(n_layer, d, ctx, v);
        // From U+10000: 65,533 characters from U+4E00 would cross the surrogates.
        (0..v - 3).for_each(|i| b.extend_from_slice(&(0x10000 + i as u32).to_le_bytes()));
        // Per layer: four matrices (3 d^2 + d^2 + 4 d^2 + 4 d^2) and the vectors ln1 2d, qkv_b 3d, proj_b d, ln2 2d, fc1_b 4d, fc2_b d.
        let layer = 4 * (12 * d * d + 13 * d);
        b.resize(b.len() + 4 * (v * d + ctx * d + 2 * d) + n_layer * layer, 0);
        b
    }

    /// docs/spec/semantic-rerank.md §2.2: a header past any bound is `Format` even when the length matches it; at the bound it parses
    /// (so the length helper is right and only the bound rejects).
    #[test]
    fn header_bounds() {
        for (n_layer, d, ctx, v) in [(MAX_LAYERS, 4, 2, 3), (1, 4, MAX_CTX, 3), (1, 4, 2, MAX_V)] {
            assert!(TinyLm::parse(&zero_file(n_layer, d, ctx, v)).is_ok(), "at the bound");
        }
        for (n_layer, d, ctx, v) in [(MAX_LAYERS + 1, 4, 2, 3), (1, 4, MAX_CTX + 1, 3), (1, 4, 2, MAX_V + 1), (1, MAX_D + 1, 2, 3)] {
            assert_eq!(TinyLm::parse(&zero_file(n_layer, d, ctx, v)).err(), Some(TinyLmError::Format), "past the bound");
        }
    }

    /// a finite int8 scale that restores to inf (127 * f32::MAX) is `Format`; a length off by one byte is `Format`.
    #[test]
    fn restored_inf_and_length_off_by_one() {
        let good = random_file(true);
        assert!(TinyLm::parse(&good).is_ok());
        // The first matrix (emb, V 120 x d 64) follows the vocabulary; its scales follow its V * d int8 bytes.
        let scale0 = HEADER + 4 * (120 - 3) + 120 * 64;
        let mut b = good.clone();
        b[scale0..scale0 + 4].copy_from_slice(&f32::MAX.to_le_bytes());
        assert_eq!(TinyLm::parse(&b).err(), Some(TinyLmError::Format), "restored inf");
        let mut longer = good.clone();
        longer.push(0);
        assert_eq!(TinyLm::parse(&longer).err(), Some(TinyLmError::Format), "one byte more");
        assert_eq!(TinyLm::parse(&good[..good.len() - 1]).err(), Some(TinyLmError::Format), "one byte less");
    }

    /// `load` reads only a regular file of at most `MAX_FILE` bytes.
    #[test]
    fn load_needs_a_regular_file_within_the_cap() {
        let dir = std::env::temp_dir().join(format!("shanjie-tinylm-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("ok.sjtl");
        std::fs::write(&ok, random_file(true)).unwrap();
        assert!(TinyLm::load(&ok).is_ok(), "control");
        assert_eq!(TinyLm::load(&dir).err(), Some(TinyLmError::Io), "a directory");
        // Sparse: no disk space used. Its content would also be a bad file, so only the cap can reject it as Format before reading.
        let big = dir.join("big.sjtl");
        std::fs::File::create(&big).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert_eq!(TinyLm::load(&big).err(), Some(TinyLmError::Format), "over the cap");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// With the handle checked after opening: a FIFO with no writer is refused at once instead of blocking the open (without
    /// O_NONBLOCK the open would wait for a writer forever; the receive below would then time out).
    #[cfg(unix)]
    #[test]
    fn load_refuses_a_fifo_without_blocking() {
        let dir = std::env::temp_dir().join(format!("shanjie-tinylm-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("fifo.sjtl");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success(), "mkfifo");
        let (tx, rx) = std::sync::mpsc::channel();
        let p = fifo.clone();
        std::thread::spawn(move || tx.send(TinyLm::load(&p).err()).unwrap());
        let got = rx.recv_timeout(std::time::Duration::from_secs(10));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(got.expect("load blocked on the FIFO"), Some(TinyLmError::Io), "not a regular file");
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    /// 米雅歌 as a manual word.
    fn mia() -> ManualSet {
        ManualSet::from_pairs([("米雅歌", "ㄇㄧˇ-ㄧㄚˇ-ㄍㄜ")])
    }
    const MIA: [&str; 3] = ["ㄇㄧˇ", "ㄧㄚˇ", "ㄍㄜ"];

    /// docs/spec/decoder.md §7, test 1: when the first candidate holds a manual word on its syllables, the candidates that do not hold it
    /// there are masked; a manual word the first candidate does not hold protects nothing; the word on other syllables of the stretch is not "held".
    #[test]
    fn manual_mask_masks_what_takes_the_word_out() {
        let syl = strs(&MIA);
        assert_eq!(manual_mask(&syl, &["米雅歌", "米亞哥", "米雅歌"], &mia()), [false, true, false]);
        assert_eq!(manual_mask(&syl, &["米雅歌", "米亞哥"], &ManualSet::default()), [false, false], "no manual word, nothing masked");
        assert_eq!(manual_mask(&syl, &["米亞哥", "米雅歌", "米亞歌"], &mia()), [false; 3], "the first does not hold it: nothing protected");
        assert_eq!(manual_mask(&strs(&["ㄇㄧˇ", "ㄧㄚˇ", "ㄍㄜ", "ㄇㄧˇ", "ㄧㄚˇ", "ㄍㄜ"]), &["米雅歌米亞哥", "米亞哥米雅歌", "米雅歌米雅歌"], &mia()), [false, true, false],
            "holding the word at the other place (the second candidate) is not holding it at the protected one");
        assert_eq!(manual_mask(&strs(&["ㄇㄧˇ", "ㄧㄚˇ", "ㄍㄜ"]), &["米雅歌"], &mia()), [false], "a single candidate");
        assert_eq!(manual_mask(&[], &[], &mia()), Vec::<bool>::new());
        // the same characters over other syllables are not the manual word
        assert_eq!(manual_mask(&strs(&["ㄇㄧˇ", "ㄧㄚˋ", "ㄍㄜ"]), &["米雅歌", "米亞哥"], &mia()), [false, false]);
    }

    /// Test 2: ng [0, -0.5, -3] with tau 2: the gate (0.5 < 2) and every score are those of the whole list, candidate 1 would win (-0.5 against -5 and -4) and is
    /// masked, so the better of candidates 0 and 2 is chosen (2: -4 against -5); without the mask candidate 1 is chosen.
    #[test]
    fn a_masked_candidate_cannot_win_but_still_counts_for_the_gate() {
        let (ng, ll) = ([0.0, -0.5, -3.0], [-5.0, 0.0, -1.0]);
        assert_eq!(pick(&ng, &ll, 1.0, 2.0, 0.0), 1, "premise: unmasked, candidate 1 is chosen");
        assert_eq!(pick_masked(&ng, &ll, 1.0, 2.0, 0.0, &[false, true, false], &[]), 2);
        assert_eq!(pick_masked(&ng, &[-1.0, 0.0, -9.0], 1.0, 2.0, 0.0, &[false, true, false], &[]), 0, "the better of 0 and 2");
        assert_eq!(pick_masked(&ng, &ll, 1.0, 2.0, 0.0, &[false, false, false], &[]), 1, "no mask is `pick`");
        // the gate uses the unmasked second place: ng[0] - ng[1] = 3 >= tau keeps the first although candidate 1 is masked and candidate 2 would win
        assert_eq!(pick_masked(&[0.0, -3.0, -3.5], &[-9.0, 0.0, 0.0], 1.0, 2.0, 0.0, &[false, true, false], &[]), 0);
        // delta still applies to the best unmasked candidate
        assert_eq!(pick_masked(&ng, &ll, 1.0, 2.0, 1.5, &[false, true, false], &[]), 0, "gain 1 below delta 1.5");
        // the real rerank: the toy model scores, the mask follows `manual_mask`
        let toy = TinyLm::parse(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../eval/golden/tinylm-tiny/tiny-int8.sjtl")).unwrap()).unwrap();
        let cands = ["米雅歌", "米亞哥", "米雅歌"];
        let (a, b) = toy.rerank(&[0.0, -0.5, -3.0], &cands, "", (100.0, f64::INFINITY, 0.0), &manual_mask(&strs(&MIA), &cands, &mia()), &Default::default()).unwrap();
        let (c, _) = toy.rerank(&[0.0, -0.5, -3.0], &cands, "", (100.0, f64::INFINITY, 0.0), &manual_mask(&strs(&MIA), &cands, &ManualSet::default()), &Default::default()).unwrap();
        let ll = b.unwrap();
        assert_eq!(c, pick(&[0.0, -0.5, -3.0], &ll, 100.0, f64::INFINITY, 0.0));
        assert_eq!(a, pick_masked(&[0.0, -0.5, -3.0], &ll, 100.0, f64::INFINITY, 0.0, &[false, true, false], &[]));
        assert_ne!(a, 1, "the masked candidate is never chosen");
    }

    /// `pick_masked` as it was before the SINIT learning term: the reference that an empty or all-zero `learn` must equal bit for bit in result.
    fn pick_before_sinit(ng: &[f64], ll: &[f64], alpha: f64, tau: f64, delta: f64, masked: &[bool]) -> usize {
        if ng.len() < 2 || ng[0] - ng[1] >= tau {
            return 0;
        }
        let s0 = ng[0] + alpha * ll[0];
        let (mut best, mut best_s) = (0, s0);
        for i in 1..ng.len() {
            if masked.get(i) == Some(&true) {
                continue;
            }
            let s = ng[i] + alpha * ll[i];
            if s > best_s {
                (best, best_s) = (i, s);
            }
        }
        if best_s - s0 >= delta { best } else { 0 }
    }

    /// docs/spec/learning.md §13.4: with `learn` empty, all 0, or any constant (the term is relative to the first candidate), the choice is the one before the term,
    /// on 20000 random lists with random masks, gates and thresholds (the LCG of the other tests); most of them choose something other than the first.
    #[test]
    fn a_zero_or_constant_learning_term_changes_nothing() {
        let mut st = 11u64;
        let (mut moved, mut gated) = (0, 0);
        for _ in 0..20_000 {
            let n = 2 + (((rnd(&mut st, 1.0) + 1.0) * 3.0) as usize).min(5);
            let ng: Vec<f64> = (0..n).map(|_| rnd(&mut st, 3.0) as f64).collect();
            let ll: Vec<f64> = (0..n).map(|_| rnd(&mut st, 5.0) as f64).collect();
            let masked: Vec<bool> = (0..n).map(|i| i > 0 && rnd(&mut st, 1.0) > 0.5).collect();
            let alpha = 0.3 + (rnd(&mut st, 1.0) + 1.0) as f64 * 0.35;
            let tau = [0.5, 2.0, f64::INFINITY][(((rnd(&mut st, 1.0) + 1.0) * 1.5) as usize).min(2)];
            let delta = [0.0, 0.25, 1.0][(((rnd(&mut st, 1.0) + 1.0) * 1.5) as usize).min(2)];
            let want = pick_before_sinit(&ng, &ll, alpha, tau, delta, &masked);
            moved += usize::from(want != 0);
            gated += usize::from(ng[0] - ng[1] >= tau);
            for learn in [Vec::new(), vec![0.0; n], vec![2.0; n], vec![0.5; n]] {
                assert_eq!(pick_masked(&ng, &ll, alpha, tau, delta, &masked, &learn), want, "{ng:?} {ll:?} {masked:?} {learn:?}");
            }
            assert_eq!(pick(&ng, &ll, alpha, tau, delta), pick_before_sinit(&ng, &ll, alpha, tau, delta, &[]));
        }
        assert!(moved > 3_000 && gated > 3_000, "premise: the lists move the choice ({moved}) and meet the gate ({gated}) often");
    }

    /// docs/spec/learning.md §7.4 and §7.5. The learning term is relative to the first candidate: the same constant on every candidate changes nothing, and a taught
    /// candidate gains its difference. Where the n-gram is sure (margin 3 >= tau 2) and candidate 2 is taught, candidate 1 (no learning, the better
    /// small-model score) is out: the result is 0 or 2, never 1; candidate 2 still has to win by delta; a masked taught candidate opens nothing; and
    /// where the margin is under tau everyone competes with the learning term added.
    #[test]
    fn the_learning_term_is_relative_and_a_taught_candidate_opens_the_gate() {
        let (ng, ll) = ([0.0, -3.0, -3.2], [-5.0, 0.0, -1.0]);
        let pick = |learn: &[f64], delta: f64, masked: &[bool]| pick_masked(&ng, &ll, 1.0, 2.0, delta, masked, learn);
        assert_eq!(pick(&[], 0.0, &[]), 0, "premise: no learning, the margin keeps the first");
        assert_eq!(pick(&[0.0, 0.0, 1.0], 0.0, &[]), 2, "taught candidate 2: -3.2 - 1 + 1 beats -5, candidate 1 (-3, the better score) is out");
        assert_eq!(pick(&[3.0, 3.0, 4.0], 0.0, &[]), 2, "a constant on every candidate changes nothing");
        assert_eq!(pick(&[0.0, 0.0, 0.5], 0.0, &[]), 2);
        assert_eq!(pick(&[0.0, 0.0, 0.5], 2.0, &[]), 0, "candidate 2 gains 1.3 over the first, under delta 2");
        assert_eq!(pick(&[0.0, 0.0, 0.5], 1.0, &[]), 2, "and over delta 1");
        assert_eq!(pick(&[0.0, 0.0, 1.0], 0.0, &[false, false, true]), 0, "a masked taught candidate cannot win and opens nothing");
        assert_eq!(pick(&[0.0, 1.0, 0.0], 0.0, &[]), 1, "taught candidate 1 is the one the gate lets through");
        assert_eq!(pick(&[0.5, 0.5, 0.0], 0.0, &[]), 0, "the first taught and the rest not: nothing is above it, the gate keeps the first");
        // under tau (margin 1): everyone competes, the learning term is added to the taught
        let ng_close = [0.0, -1.0, -1.2];
        assert_eq!(pick_masked(&ng_close, &ll, 1.0, 2.0, 0.0, &[], &[0.0, 0.0, 1.0]), 1, "-1 beats -1.2 - 1 + 1");
        assert_eq!(pick_masked(&ng_close, &ll, 1.0, 2.0, 0.0, &[], &[0.0, 0.0, 3.0]), 2, "-1.2 - 1 + 3 beats -1");
    }

    /// docs/spec/learning.md §7.4 and §7.5. The fine layer: `EPS_SINIT_FINE * (b_i - b_0)`, both signs, whatever the small model says. The mid layer:
    /// `EPS_SINIT_MID * max(b_i - b_0, 0)`, and only where `ll_i > ll_0` (equal is 0 too); the coarse layer the same with `EPS_SINIT_COARSE`; a taught anchor against an
    /// unlearned candidate is 0 (it only lifts). A `Learning` has one layer, so the layers never add (that the engine hands over the longest one is `engine_learn.rs`,
    /// `sinit_the_job_reads_the_longest_layer_that_has_a_record`). `scale` multiplies all three; no `b` is no term.
    #[test]
    fn the_learning_term_is_the_fine_layer_or_the_gated_mid_or_coarse_layer() {
        use SinitLayer::{Coarse, Fine, Mid};
        let ll = [-5.0, -4.0, -5.0, -6.0];
        let term = |layer: SinitLayer, b: &[f64]| Learning { layer, b: b.to_vec(), scale: 1.0 }.term(&ll);
        assert_eq!(term(Fine, &[0.0, 0.5, 0.5, 0.5]), [0.0, 2.0, 2.0, 2.0], "fine: 4 * (b_i - b_0), the model's scores do not matter");
        assert_eq!(term(Fine, &[0.5, 0.0, 0.25, 0.0]), [0.0, -2.0, -1.0, -2.0], "fine: a learned anchor is held against the others, both signs");
        assert_eq!(term(Mid, &[0.0, 0.5, 0.5, 0.5]), [0.0, 2.0, 0.0, 0.0], "mid: 4 * b_i only for ll_i > ll_0 (candidate 2 ties, candidate 3 is lower)");
        assert_eq!(term(Coarse, &[0.0, 0.5, 0.5, 0.5]), [0.0, 1.0, 0.0, 0.0], "coarse: 2 * b_i only for ll_i > ll_0");
        for layer in [Mid, Coarse] {
            assert_eq!(term(layer, &[0.5, 0.0, 0.25, 0.0]), [0.0; 4], "{layer:?}: a learned anchor lifts nothing and presses nothing");
        }
        assert_eq!(term(Mid, &[0.25, 0.5, 0.0, 0.0]), [0.0, 1.0, 0.0, 0.0], "mid: max(b_i - b_0, 0)");
        assert_eq!(term(Coarse, &[0.25, 0.5, 0.0, 0.0]), [0.0, 0.5, 0.0, 0.0], "coarse: max(b_i - b_0, 0)");
        let low = [-4.0, -5.0, -4.0, -6.0]; // ll_i <= ll_0 for every candidate
        for layer in [Mid, Coarse] {
            assert_eq!(Learning { layer, b: vec![0.0, 1.0, 1.0, 1.0], scale: 1.0 }.term(&low), [0.0; 4], "{layer:?}: 0 when ll_i <= ll_0");
        }
        assert_eq!(Learning { layer: Fine, b: vec![0.0, 1.0, 1.0, 1.0], scale: 1.0 }.term(&low), [0.0, 4.0, 4.0, 4.0], "fine is not gated");
        for layer in [Fine, Mid, Coarse] {
            assert_eq!(Learning { layer, b: vec![0.0, 0.5], scale: 0.0 }.term(&[-5.0, -4.0]), [0.0, 0.0], "{layer:?}: scale 0 is no learning");
        }
        assert_eq!(Learning { layer: Fine, b: vec![0.0, 0.5], scale: 3.0 }.term(&[-5.0, -4.0]), [0.0, 6.0]);
        assert_eq!(Learning { layer: Mid, b: vec![0.0, 0.5], scale: 3.0 }.term(&[-5.0, -4.0]), [0.0, 6.0]);
        assert_eq!(Learning { layer: Coarse, b: vec![0.0, 0.5], scale: 3.0 }.term(&[-5.0, -4.0]), [0.0, 3.0]);
        assert_eq!(Learning::default().term(&ll), [0.0; 4]);
        assert_eq!(Learning { layer: Coarse, b: vec![0.0, 0.5], scale: 1.0 }.term(&[-5.0, -4.0, -9.0]), [0.0, 1.0, 0.0], "a short `b` is 0 for the rest");
        // end to end through `pick_masked`. N-gram sure (margin 3 >= tau 2): a taught candidate 2 is let through by any layer (the gated ones because the model
        // scores it above the anchor).
        let (ng, ll3) = ([0.0, -3.0, -3.2], [-5.0, 0.0, -1.0]);
        let go = |l: Learning, ng: &[f64], ll: &[f64]| pick_masked(ng, ll, 1.0, 2.0, 0.0, &[], &l.term(ll));
        for layer in [Fine, Mid, Coarse] {
            assert_eq!(go(Learning { layer, b: vec![0.0, 0.0, 0.5], scale: 1.0 }, &ng, &ll3), 2, "{layer:?}");
        }
        // the model scores the taught candidate 2 below the anchor: the gated terms are 0, so the sure n-gram keeps the first; the fine term still lets it through
        let ll_low = [-1.0, 0.0, -1.5];
        for layer in [Mid, Coarse] {
            assert_eq!(go(Learning { layer, b: vec![0.0, 0.0, 1.0], scale: 1.0 }, &ng, &ll_low), 0, "{layer:?}: gated by the model");
        }
        assert_eq!(go(Learning { layer: Fine, b: vec![0.0, 0.0, 1.0], scale: 1.0 }, &ng, &ll_low), 2, "fine: not gated, -3.2 - 1.5 + 4 against -1");
        // margin under tau: a taught anchor (b_0 = 0.5) against an unlearned candidate 1 the model likes better. Fine holds it (the other sign), the others do not.
        let (ng_close, ll_pref) = ([0.0, -0.5], [-1.0, 0.5]);
        for layer in [Mid, Coarse] {
            assert_eq!(go(Learning { layer, b: vec![0.5, 0.0], scale: 1.0 }, &ng_close, &ll_pref), 1, "{layer:?}: only lifts, the unlearned candidate wins on the model");
        }
        assert_eq!(go(Learning { layer: Fine, b: vec![0.5, 0.0], scale: 1.0 }, &ng_close, &ll_pref), 0, "fine: the learned anchor is held, -0.5 + 0.5 - 2 against -1");
    }

    /// Test 3: another candidate that holds the same manual word at the same place may be chosen, and can beat the first.
    #[test]
    fn another_candidate_holding_the_word_can_win() {
        let syl = strs(&["ㄇㄧˇ", "ㄧㄚˇ", "ㄍㄜ", "ㄏㄠˇ"]);
        let mask = manual_mask(&syl, &["米雅歌好", "米亞哥好", "米雅歌號"], &mia());
        assert_eq!(mask, [false, true, false]);
        assert_eq!(pick_masked(&[0.0, -0.5, -1.0], &[-5.0, 0.0, -1.0], 1.0, 2.0, 0.0, &mask, &[]), 2, "candidate 2 holds the word and scores higher than 0");
    }

    /// Test 4: only `manual` rows make a `ManualSet`; a word of another tag (`names`) is not protected and the rerank may still replace it.
    #[test]
    fn only_manual_tagged_rows_are_protected() {
        let base = "ㄇㄧˇ 米 -3.0\nㄧㄚˇ 雅 -3.0\nㄍㄜ 歌 -3.0\n";
        let overlay = "ㄇㄧˇ-ㄧㄚˇ-ㄍㄜ\t米雅歌\t-5.0\tnames\nㄇㄧˇ-ㄧㄚˇ-ㄍㄜ\t咪雅歌\t-5.0\tmanual\n";
        let lex = crate::Lexicon::parse_with(base, Some(overlay)).unwrap();
        assert_eq!(lex.manual().len(), 1);
        let set = lex.manual();
        let syl = strs(&MIA);
        assert_eq!(manual_mask(&syl, &["咪雅歌", "咪亞哥"], set), [false, true], "the manual row protects");
        assert_eq!(manual_mask(&syl, &["米雅歌", "米亞哥"], set), [false, false], "the names row does not");
        assert_eq!(pick_masked(&[0.0, -0.5], &[-5.0, 0.0], 1.0, 2.0, 0.0, &manual_mask(&syl, &["米雅歌", "米亞哥"], set), &[]), 1, "so it is replaced");
        assert!(crate::Lexicon::parse_with(base, Some("ㄇㄧˇ-ㄧㄚˇ-ㄍㄜ\t米雅\t-5.0\tmanual\n")).unwrap().manual().is_empty(), "a word that is not one character per syllable is not kept");
    }

    /// `rerank` is the rule the CLI measured: the key reaches the model as k (a Han key changes the LLs, and they are exactly
    /// ll_many's with that k); the engine's SENTINEL is the empty k; fewer than two candidates run nothing; only the first TOPK
    /// are scored; the choice is `pick` with the profile's alpha, tau and delta (a nonzero delta: tests/tinylm_tiny.rs
    /// `rerank_uses_the_files_delta`).
    #[test]
    fn rerank_is_the_measured_rule() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let cands: Vec<String> = (0..10).map(|i| (0..4).map(|j| char::from_u32(0x4e00 + ((i * 7 + j * 3) % 110) as u32).unwrap()).collect()).collect();
        let cands: Vec<&str> = cands.iter().map(String::as_str).collect();
        let ng: Vec<f64> = (0..10).map(|i| -0.05 * i as f64).collect();
        let with = |k: &str| m.ll_many(&cands[..TOPK].iter().map(|c| (k, *c)).collect::<Vec<_>>()).unwrap();
        let key = "\u{4e01}\u{4e02}";
        let chat = m.alpha_tau_delta(Profile::Chat);
        let (chosen, ll) = m.rerank(&ng, &cands, key, chat, &[], &Default::default()).unwrap();
        let ll = ll.unwrap();
        assert_eq!(ll, with(key));
        assert_ne!(ll, with(""), "the key is the model's context");
        assert_eq!(m.alpha_tau_delta(Profile::Chat), (0.7, 2.0, 0.0), "a version 1 file");
        assert_eq!(chosen, pick(&ng[..TOPK], &ll, 0.7, 2.0, 0.0));
        assert_eq!(m.rerank(&ng, &cands, SENTINEL, chat, &[], &Default::default()).unwrap().1.unwrap(), with(""), "SENTINEL is the empty k");
        assert_eq!(m.ll_pred(&cands[..TOPK], SENTINEL).unwrap().unwrap(), with(""), "ll_pred: SENTINEL is the empty k too");
        assert_eq!(m.rerank(&ng[..1], &cands[..1], key, chat, &[], &Default::default()).unwrap(), (0, None));
        // params the header check would refuse are refused here too, even when fewer than two candidates would run nothing
        for bad in [(f64::NAN, 2.0, 0.0), (f64::INFINITY, 2.0, 0.0), (0.7, f64::NAN, 0.0), (0.7, 2.0, -0.25), (0.7, 2.0, f64::NAN), (0.7, 2.0, MAX_DELTA + 1.0)] {
            assert_eq!(m.rerank(&ng, &cands, key, bad, &[], &Default::default()).unwrap_err(), TinyLmError::Format, "{bad:?}");
            assert_eq!(m.rerank(&ng[..1], &cands[..1], key, bad, &[], &Default::default()).unwrap_err(), TinyLmError::Format, "{bad:?}");
        }
        assert!(m.rerank(&ng, &cands, key, (0.7, f64::INFINITY, 0.0), &[], &Default::default()).is_ok(), "an infinite tau is allowed: no threshold");
    }

    /// Every kernel of `Backend::Plain`, with the name the tests print.
    fn kernels() -> Vec<(Kernel, &'static str)> {
        #[allow(unused_mut)]
        let mut v = vec![(Kernel::Scalar, "scalar")];
        #[cfg(target_arch = "x86_64")]
        v.extend([(Kernel::Avx2, "avx2"), (Kernel::Avx512, "avx512f")]);
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
        v.push((Kernel::Neon, "neon"));
        v
    }

    /// The portable matrix product before the vector kernels (one running sum per element, the transposed dot product summed in order).
    fn old_plain(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize), trans_b: bool) {
        for i in 0..m {
            if trans_b {
                for j in 0..n {
                    c[i * n + j] += a[i * k..(i + 1) * k].iter().zip(&b[j * k..(j + 1) * k]).map(|(x, y)| x * y).sum::<f32>();
                }
            } else {
                for p in 0..k {
                    let av = a[i * k + p];
                    for (cj, bj) in c[i * n..(i + 1) * n].iter_mut().zip(&b[p * n..(p + 1) * n]) {
                        *cj += av * bj;
                    }
                }
            }
        }
    }

    const GUARD: u32 = 0xdead_beef;

    /// One product on matrices that are the middle of larger buffers: `pad` elements on each side, NaN around a and b (a read outside
    /// them makes the output NaN) and a fixed bit pattern around c (a write outside it changes the pattern). Returns c's bits, or None
    /// when this CPU does not have the kernel.
    fn guarded(kernel: Kernel, a: &[f32], b: &[f32], c0: &[f32], dims: (usize, usize, usize), trans_b: bool, pad: usize) -> Option<Vec<u32>> {
        let wrap = |x: &[f32], fill: f32| -> Vec<f32> { [vec![fill; pad].as_slice(), x, vec![fill; pad].as_slice()].concat() };
        let (ga, gb, mut gc) = (wrap(a, f32::NAN), wrap(b, f32::NAN), wrap(c0, f32::from_bits(GUARD)));
        let ran = gemm_kernel(kernel, &ga[pad..pad + a.len()], &gb[pad..pad + b.len()], &mut gc[pad..pad + c0.len()], dims, trans_b);
        if !ran {
            return None;
        }
        assert!(gc[..pad].iter().chain(&gc[pad + c0.len()..]).all(|x| x.to_bits() == GUARD), "{kernel:?} wrote outside c");
        let out = &gc[pad..pad + c0.len()];
        assert!(out.iter().all(|x| !x.is_nan()), "{kernel:?} read outside a or b");
        Some(out.iter().map(|x| x.to_bits()).collect())
    }

    /// `guarded` for `gemm_q8`: bq inside -128 bytes and the scales inside NaN (a read outside them changes or NaNs the output), c inside the
    /// guard pattern; `pad` elements on each side. None when this CPU does not have the kernel.
    #[allow(clippy::too_many_arguments)]
    fn guarded_q8(kernel: Kernel, a: &[f32], bq: &[u8], sc: &[f32], c0: &[f32], dims: (usize, usize, usize), trans_b: bool, pad: usize) -> Option<Vec<u32>> {
        let gq = [vec![0x80u8; pad].as_slice(), bq, vec![0x80u8; pad].as_slice()].concat();
        let gs = [vec![f32::NAN; pad].as_slice(), sc, vec![f32::NAN; pad].as_slice()].concat();
        let mut gc = [vec![f32::from_bits(GUARD); pad].as_slice(), c0, vec![f32::from_bits(GUARD); pad].as_slice()].concat();
        let ran = gemm_q8(kernel, a, &gq[pad..pad + bq.len()], &gs[pad..pad + sc.len()], &mut gc[pad..pad + c0.len()], dims, trans_b);
        if !ran {
            return None;
        }
        assert!(gc[..pad].iter().chain(&gc[pad + c0.len()..]).all(|x| x.to_bits() == GUARD), "q8 {kernel:?} wrote outside c");
        let out = &gc[pad..pad + c0.len()];
        assert!(out.iter().all(|x| !x.is_nan()), "q8 {kernel:?} read outside the scales");
        Some(out.iter().map(|x| x.to_bits()).collect())
    }

    /// docs/spec/semantic-rerank.md §2.4: every kernel this CPU has gives the scalar kernel's result bit for bit, on both products, over
    /// the sizes around the vector widths and the model's, with the matrices at every alignment; the product that is not transposed is
    /// also the old portable product bit for bit. Prints which kernels ran.
    #[test]
    fn kernels_agree_bit_for_bit() {
        // 2 to 6, 12 and 20: every remainder modulo 4 (the NEON width) and the tails of 4 and 12 modulo 16 (the dot product's block)
        let sizes = [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 16, 17, 20, 31, 32, 33, 384, 1536];
        let mut st = 7u64;
        let mut ran = vec![0usize; kernels().len()];
        let mut case = 0usize;
        for trans_b in [false, true] {
            for &m in &[0usize, 1, 2, 9] {
                for &k in &sizes {
                    for &n in &sizes {
                        let a: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.0)).collect();
                        let b: Vec<f32> = (0..k * n).map(|_| rnd(&mut st, 1.0)).collect();
                        // c starts at -0.0 in one case of four: an empty sum must still turn it into +0.0 on every kernel
                        let c0: Vec<f32> = (0..m * n).map(|q| if case % 4 == 0 && q % 3 == 0 { -0.0 } else { rnd(&mut st, 1.0) }).collect();
                        let pad = 64 + case % 4; // the matrices start 0, 1, 2 or 3 elements off
                        case += 1;
                        let want = guarded(Kernel::Scalar, &a, &b, &c0, (m, k, n), trans_b, pad).unwrap();
                        if !trans_b {
                            let mut old = c0.clone();
                            old_plain(&a, &b, &mut old, (m, k, n), false);
                            assert!(old.iter().map(|x| x.to_bits()).eq(want.iter().copied()), "scalar vs the old product, m={m} k={k} n={n}");
                        }
                        for (q, (kernel, name)) in kernels().into_iter().enumerate() {
                            if let Some(got) = guarded(kernel, &a, &b, &c0, (m, k, n), trans_b, pad) {
                                assert!(got == want, "{name} vs scalar, trans_b={trans_b} m={m} k={k} n={n}");
                                ran[q] += 1;
                            }
                        }
                        // the dispatch itself (what `Backend::Plain` runs)
                        let mut c = c0.clone();
                        gemm(Backend::Plain, &a, &b, &mut c, (m, k, n), trans_b);
                        assert!(c.iter().map(|x| x.to_bits()).eq(want.iter().copied()), "dispatch vs scalar, trans_b={trans_b} m={m} k={k} n={n}");
                        // the int8 product (`gemm_q8`) against the f32 product on the restored b, every kernel, b and its scales 0 to 15 elements off
                        let (rows, len) = if trans_b { (n, k) } else { (k, n) };
                        let bq: Vec<u8> = (0..k * n).map(|_| (rnd(&mut st, 128.0) as i32).clamp(-128, 127) as i8 as u8).collect();
                        let sc: Vec<f32> = (0..rows).map(|_| rnd(&mut st, 0.01).abs() + 1e-4).collect();
                        let mut bx = vec![0f32; k * n];
                        restore_rows(&bq, &sc, len, &mut bx);
                        let want_q = guarded(Kernel::Scalar, &a, &bx, &c0, (m, k, n), trans_b, pad).unwrap();
                        for (kernel, name) in kernels() {
                            if let Some(got) = guarded_q8(kernel, &a, &bq, &sc, &c0, (m, k, n), trans_b, 64 + case % 16) {
                                assert!(got == want_q, "q8 {name} vs f32 scalar, trans_b={trans_b} m={m} k={k} n={n}");
                            }
                        }
                    }
                }
            }
        }
        for ((_, name), r) in kernels().into_iter().zip(&ran) {
            if *r > 0 {
                assert_eq!(*r, case, "{name} ran on some sizes only");
                println!("ran {name} ({r} products)");
            } else {
                println!("skipped {name} (this CPU does not have it)");
            }
        }
        println!("selected {:?}", selected_kernel());
        // LINUX-VEC-1: where the NEON kernel is compiled it is the one that runs, with no detection in between
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(target_os = "windows")))]
        assert_eq!(selected_kernel(), Kernel::Neon);
        assert!(kernels().into_iter().zip(&ran).any(|((kn, _), r)| kn == selected_kernel() && *r > 0), "the selected kernel ran");
    }

    /// The transposed dot product on an empty row adds +0.0: a -0.0 in c becomes +0.0.
    #[test]
    fn an_empty_dot_adds_positive_zero() {
        for (kernel, _) in kernels() {
            let mut c = [-0.0f32; 3];
            if gemm_kernel(kernel, &[], &[], &mut c, (1, 0, 3), true) {
                assert!(c.iter().all(|x| x.to_bits() == 0), "{kernel:?}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "gemm: matrix lengths do not match")]
    fn a_short_a_is_refused() {
        gemm_kernel(Kernel::Scalar, &[0.0; 5], &[0.0; 6], &mut [0.0; 4], (2, 3, 2), false);
    }

    #[test]
    #[should_panic(expected = "gemm: matrix lengths do not match")]
    fn a_short_b_is_refused() {
        gemm_kernel(Kernel::Scalar, &[0.0; 6], &[0.0; 5], &mut [0.0; 4], (2, 3, 2), false);
    }

    #[test]
    #[should_panic(expected = "gemm: matrix lengths do not match")]
    fn a_short_c_is_refused() {
        gemm(Backend::Plain, &[0.0; 6], &[0.0; 6], &mut [0.0; 3], (2, 3, 2), true);
    }

    #[test]
    #[should_panic(expected = "gemm: matrix lengths do not match")]
    fn a_product_of_sizes_that_wraps_is_refused() {
        // m * k wraps to 0 = a.len(); without checked_mul the lengths would pass
        gemm(Backend::DEFAULT, &[], &[], &mut [], (usize::MAX / 2 + 1, 2, 0), false);
    }

    /// docs/spec/semantic-rerank.md §2.4: the Accelerate path (macOS) and the plain path agree to 1e-5 in LL on random weights; on other targets both
    /// are the plain path and the test only checks that scoring is deterministic.
    #[test]
    fn matrix_paths_agree() {
        let items = test_items();
        let pairs = as_pairs(&items);
        for int8 in [false, true] {
            let m = TinyLm::parse(&random_file(int8)).unwrap();
            let (a, p) = (m.ll_many_with(Backend::DEFAULT, &pairs).unwrap(), m.ll_many_with(Backend::Plain, &pairs).unwrap());
            assert!(a.iter().any(|x| *x != 0.0));
            for (x, y) in a.iter().zip(&p) {
                assert!((x - y).abs() < 1e-5, "int8={int8}: {x} vs {y}");
            }
        }
    }

    /// 20 (k, c) pairs over the random files' vocabulary (and a few characters outside it), keys of 0 to 39 characters.
    fn test_items() -> Vec<(String, String)> {
        (0..20)
            .map(|i| {
                let text = |n: usize, a: usize, b: usize| -> String { (0..n).map(|j| char::from_u32(0x4e00 + ((i * a + j * b) % 125) as u32).unwrap()).collect() };
                (text((i * 3) % 40, 31, 7), text(1 + i % 17, 13, 5))
            })
            .collect()
    }

    fn as_pairs(items: &[(String, String)]) -> Vec<(&str, &str)> {
        items.iter().map(|(k, c)| (k.as_str(), c.as_str())).collect()
    }

    fn bits(v: &[f64]) -> Vec<u64> {
        v.iter().map(|x| x.to_bits()).collect()
    }

    /// docs/spec/semantic-rerank.md §2.4: the int8 model scores exactly (bit for bit) as its `Dequant` twin, whose f32 matrices hold what the int8 ones
    /// restore to (the matrices of earlier builds): on the portable path (`gemm_q8` against the expanded product) and on the default path (macOS:
    /// Accelerate, through the purgeable slabs, against `cblas_sgemm` on the expanded matrices).
    #[test]
    fn q8_matches_dequantized_f32_bit_for_bit() {
        let (q, f) = (TinyLm::parse(&random_file_as(Store::Int8)).unwrap(), TinyLm::parse(&random_file_as(Store::Dequant)).unwrap());
        let items = test_items();
        let pairs = as_pairs(&items);
        for be in [Backend::Plain, Backend::DEFAULT] {
            let (a, b) = (q.ll_many_with(be, &pairs).unwrap(), f.ll_many_with(be, &pairs).unwrap());
            assert!(a.iter().any(|x| *x != 0.0));
            assert_eq!(bits(&a), bits(&b), "{be:?}");
        }
        #[cfg(target_vendor = "apple")]
        {
            assert_eq!(q.purgeable_stats().slab_count, 0);
            assert!(q.has_weight_scratch());
            q.trim_memory();
            assert!(!q.has_weight_scratch());
        }
    }

    /// Apple platforms (macOS, and iOS for the simulator run) multiply through Accelerate, never the portable path.
    #[test]
    fn the_default_backend_is_accelerate_on_apple_platforms() {
        #[cfg(target_vendor = "apple")]
        assert_eq!(Backend::DEFAULT, Backend::Accelerate);
        #[cfg(not(target_vendor = "apple"))]
        assert_eq!(Backend::DEFAULT, Backend::Plain);
    }

    fn test_cands(n: usize) -> Vec<String> {
        (0..n).map(|i| (0..4).map(|j| char::from_u32(0x4e00 + ((i * 7 + j * 3) % 110) as u32).unwrap()).collect()).collect()
    }

    #[test]
    fn rerank_confident_skip_and_with_ll_equivalence() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let owned = test_cands(4);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let chat = m.alpha_tau_delta(Profile::Chat); // (0.7, 2.0, 0.0)
        let ng = [0.0, -2.5, -3.0, -4.0];
        let key = "\u{4e01}\u{4e02}";

        assert_eq!(m.rerank(&ng, &cands, key, chat, &[], &Default::default()).unwrap(), (0, None));
        let (chosen, ll) = m.rerank_with_ll(&ng, &cands, key, chat, &[], &Default::default()).unwrap();
        let ll = ll.expect("rerank_with_ll must always score ll when n >= 2");
        assert_eq!(chosen, 0);
        assert_eq!(ll, m.ll_many(&cands.iter().map(|c| (key, *c)).collect::<Vec<_>>()).unwrap());
    }

    #[test]
    fn rerank_confident_skip_boundary() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let owned = test_cands(3);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let chat = m.alpha_tau_delta(Profile::Chat); // tau = 2.0
        let tau = chat.1;

        assert_eq!(m.rerank(&[0.0, -tau, -5.0], &cands, "", chat, &[], &Default::default()).unwrap(), (0, None));
        let just_below = [0.0, -(tau - 1e-9), -5.0];
        let (_, ll) = m.rerank(&just_below, &cands, "", chat, &[], &Default::default()).unwrap();
        assert!(ll.is_some(), "ng[0] - ng[1] == tau - 1e-9 must run forward pass");
    }

    #[test]
    fn rerank_too_long_and_format_checked_before_skip() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let long = "\u{4e00}".repeat(m.ctx);
        let short = "\u{4e00}\u{4e01}";
        let chat = m.alpha_tau_delta(Profile::Chat);
        let mut ng_confident = [0.0; 10];
        for (i, v) in ng_confident.iter_mut().enumerate().skip(1) {
            *v = -5.0 * i as f64;
        }

        // TooLong on candidate 0 or candidate 1 even when confident and no SINIT.
        assert_eq!(m.rerank(&ng_confident[..2], &[&long, short], "", chat, &[], &Default::default()).unwrap_err(), TinyLmError::TooLong);
        assert_eq!(m.rerank(&ng_confident[..2], &[short, &long], "", chat, &[], &Default::default()).unwrap_err(), TinyLmError::TooLong);

        // Candidate past TOPK (index TOPK) is outside `cands[..n]`, so it does not trigger TooLong and skips normally.
        let mut nine = vec![short; TOPK + 1];
        nine[TOPK] = &long;
        assert_eq!(m.rerank(&ng_confident, &nine, "", chat, &[], &Default::default()).unwrap(), (0, None));

        // Invalid params still return Format even when confident.
        for bad in [(f64::NAN, 2.0, 0.0), (f64::INFINITY, 2.0, 0.0), (0.7, f64::NAN, 0.0), (0.7, 2.0, -0.25), (0.7, 2.0, f64::NAN), (0.7, 2.0, MAX_DELTA + 1.0)] {
            assert_eq!(m.rerank(&ng_confident[..2], &[short, short], "", bad, &[], &Default::default()).unwrap_err(), TinyLmError::Format);
        }
    }

    #[test]
    fn rerank_nan_ng_and_inf_tau_do_not_skip() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let owned = test_cands(2);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let chat = m.alpha_tau_delta(Profile::Chat);

        assert!(m.rerank(&[f64::NAN, -5.0], &cands, "", chat, &[], &Default::default()).unwrap().1.is_some());
        assert!(m.rerank(&[0.0, f64::NAN], &cands, "", chat, &[], &Default::default()).unwrap().1.is_some());
        assert!(m.rerank(&[0.0, -10.0], &cands, "", (0.7, f64::INFINITY, 0.0), &[], &Default::default()).unwrap().1.is_some());
    }

    #[test]
    fn rerank_sinit_nonzero_b_does_not_skip() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let owned = test_cands(3);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let chat = m.alpha_tau_delta(Profile::Chat);
        let ng = [0.0, -5.0, -6.0];

        for layer in [SinitLayer::Fine, SinitLayer::Mid, SinitLayer::Coarse] {
            for b in [vec![1.0, 0.0, 0.0], vec![0.0, 1.0, 0.0], vec![0.0, 0.0, f64::NAN]] {
                let learn = Learning { layer, scale: 1.0, b };
                assert!(m.rerank(&ng, &cands, "", chat, &[], &learn).unwrap().1.is_some(), "{layer:?} must not skip with non-zero b");
            }
        }

        // Non-zero entry past `n` (cands.len()) is outside `b[..n]`, so it still skips.
        let learn_past_n = Learning { layer: SinitLayer::Fine, scale: 1.0, b: vec![0.0, 0.0, 0.0, 1.0] };
        assert_eq!(m.rerank(&ng, &cands, "", chat, &[], &learn_past_n).unwrap(), (0, None));
    }

    #[test]
    fn rerank_masked_second_candidate_does_not_change_skip() {
        let m = TinyLm::parse(&random_file(false)).unwrap();
        let owned = test_cands(3);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let chat = m.alpha_tau_delta(Profile::Chat);

        assert_eq!(m.rerank(&[0.0, -2.5, -3.0], &cands, "", chat, &[false, true, false], &Default::default()).unwrap(), (0, None));
        assert!(m.rerank(&[0.0, -1.5, -3.0], &cands, "", chat, &[false, true, false], &Default::default()).unwrap().1.is_some());
    }

    /// A four-word colloquial table: "a" and "b" score finite at the start, any other word -inf (d = 0).
    fn tiny_colloquial(tag: &str) -> Colloquial {
        let dir = std::env::temp_dir().join(format!("shanjie-tinylm-colloq-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sjlm = dir.join("tiny.sjlm");
        let mut bytes = b"SJLM0001".to_vec();
        bytes.extend(4u32.to_le_bytes());
        bytes.extend(10u64.to_le_bytes());
        bytes.extend(4u64.to_le_bytes());
        bytes.extend(0.0f64.to_le_bytes()); // d = 0 -> unknown word at start gives -inf col
        for w in ["<s>", "</s>", "a", "b"] {
            bytes.extend((w.len() as u16).to_le_bytes());
            bytes.extend(w.as_bytes());
        }
        for u in [0u64, 0, 6, 4] {
            bytes.extend(u.to_le_bytes());
        }
        bytes.extend(2u32.to_le_bytes());
        for c in [0u32, 2] {
            bytes.extend(c.to_le_bytes());
        }
        for t in [5u64, 4] {
            bytes.extend(t.to_le_bytes());
        }
        for o in [0u32, 2, 3] {
            bytes.extend(o.to_le_bytes());
        }
        bytes.extend(3u32.to_le_bytes());
        for n in [2u32, 3, 1] {
            bytes.extend(n.to_le_bytes());
        }
        for c in [3u32, 2, 2] {
            bytes.extend(c.to_le_bytes());
        }
        std::fs::write(&sjlm, &bytes).unwrap();
        let co = Colloquial::load(&sjlm, "", &b""[..], None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        co
    }

    #[test]
    fn rerank_colloquial_skip_eff_tau_too_long_sinit_and_with_ll() {
        let co = tiny_colloquial("skip");
        let mut m = TinyLm::parse(&random_file(false)).unwrap();
        // Make plain.tau (4.0) differ from colloquial::cell(Standard).1 (2.0).
        m.chat[RerankLevel::Standard as usize].1 = 4.0;
        let owned = test_cands(2);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let words_finite = [vec!["a"], vec!["b"]];
        let words_nonfinite = [vec!["a"], vec!["unk"]];

        // Finite col uses cell.tau = 2.0.
        assert_eq!(m.rerank_colloquial(&[0.0, -2.0], &cands, &words_finite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap(), (0, None));
        assert!(m.rerank_colloquial(&[0.0, -(2.0 - 1e-9)], &cands, &words_finite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap().1.is_some());

        // Non-finite col falls back to plain.tau = 4.0.
        assert!(m.rerank_colloquial(&[0.0, -2.5], &cands, &words_nonfinite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap().1.is_some());
        assert_eq!(m.rerank_colloquial(&[0.0, -4.0], &cands, &words_nonfinite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap(), (0, None));

        // rerank_colloquial_with_ll forces ll even when confident.
        let (chosen, ll) = m.rerank_colloquial_with_ll(&[0.0, -2.5], &cands, &words_finite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap();
        assert_eq!(chosen, 0);
        assert!(ll.is_some());

        // n < 2 returns (0, None); TooLong checked before skip; SINIT prevents skip.
        assert_eq!(m.rerank_colloquial(&[0.0, -5.0], &cands, &words_finite[..1], "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap(), (0, None));
        let long = "\u{4e00}".repeat(m.ctx);
        assert_eq!(m.rerank_colloquial(&[0.0, -10.0], &[cands[0], &long], &words_finite, "", &co, RerankLevel::Standard, &[], &Default::default()).unwrap_err(), TinyLmError::TooLong);
        let learn = Learning { layer: SinitLayer::Fine, scale: 1.0, b: vec![0.0, 1.0] };
        assert!(m.rerank_colloquial(&[0.0, -5.0], &cands, &words_finite, "", &co, RerankLevel::Standard, &[], &learn).unwrap().1.is_some());
    }

    /// PROP-3AB-RERANK-PRED: `stretch_skips_confident` says "skip" exactly when `rerank` / `rerank_colloquial` return `Ok((0, None))` (no forward pass),
    /// over gaps at and around tau, NaN and infinite scores, tau = +inf, non-zero / NaN / short / past-n weights, non-finite col and fewer words than
    /// scores; and it never says "skip" for a `TooLong` candidate or invalid params.
    #[test]
    fn stretch_skips_confident_matches_rerank_inner() {
        let co = tiny_colloquial("parity");
        let mut m = TinyLm::parse(&random_file(false)).unwrap();
        m.chat[RerankLevel::Standard as usize].1 = 4.0; // plain tau 4.0, the colloquial cell's tau 2.0
        let owned = test_cands(3);
        let cands: Vec<&str> = owned.iter().map(String::as_str).collect();
        let lens: Vec<usize> = cands.iter().map(|c| c.chars().count()).collect();
        let chat = m.params(Profile::Chat, RerankLevel::Standard);
        let ngs: [&[f64]; 10] = [
            &[0.0, -2.0, -3.0], &[0.0, -(2.0 - 1e-9), -3.0], &[0.0, -4.0, -5.0], &[0.0, -(4.0 - 1e-9), -5.0], &[0.0, -10.0, -11.0],
            &[f64::NAN, -5.0, -6.0], &[0.0, f64::NAN, -6.0], &[0.0, f64::NEG_INFINITY, -6.0], &[0.0], &[0.0, -10.0],
        ];
        let bs: [&[f64]; 7] = [&[], &[0.0, 0.0, 0.0], &[1.0, 0.0, 0.0], &[0.0, 0.5, 0.0], &[0.0, 0.0, f64::NAN], &[0.0, 0.0, 0.0, 1.0], &[0.0]];
        let (finite, nonfinite, short) = ([vec!["a"], vec!["b"], vec!["a"]], [vec!["a"], vec!["unk"], vec!["b"]], [vec!["a"]]);
        let wordsets: [&[Vec<&str>]; 3] = [&finite, &nonfinite, &short];
        let mut skips = 0;
        for ng in ngs {
            for b in bs {
                let learn = Learning { layer: SinitLayer::Fine, scale: 1.0, b: b.to_vec() };
                for params in [chat, (0.7, f64::INFINITY, 0.0), (0.7, 0.0, 0.0)] {
                    let want = matches!(m.rerank(ng, &cands, "", params, &[], &learn), Ok((0, None)));
                    assert_eq!(m.stretch_skips_confident(ng, b, &lens, params, None, RerankLevel::Standard), want, "plain {ng:?} {b:?} {params:?}");
                    skips += usize::from(want);
                }
                for words in wordsets {
                    let want = matches!(m.rerank_colloquial(ng, &cands, words, "", &co, RerankLevel::Standard, &[], &learn), Ok((0, None)));
                    let got = m.stretch_skips_confident(ng, b, &lens, chat, Some((&co, words)), RerankLevel::Standard);
                    assert_eq!(got, want, "colloquial {ng:?} {b:?} {words:?}");
                    skips += usize::from(want);
                }
            }
        }
        assert!(skips > 20, "the grid has skips to compare: {skips}");
        // TooLong and invalid params are the job's: never a skip, even when confident.
        let long = "\u{4e00}".repeat(m.ctx);
        let too_long = [2, long.chars().count()];
        assert!(!m.stretch_skips_confident(&[0.0, -10.0], &[], &too_long, chat, None, RerankLevel::Standard));
        assert!(!m.stretch_skips_confident(&[0.0, -10.0], &[], &too_long, chat, Some((&co, &finite[..2])), RerankLevel::Standard));
        for bad in [(f64::NAN, 2.0, 0.0), (0.7, f64::NAN, 0.0), (0.7, 2.0, -0.25), (0.7, 2.0, MAX_DELTA + 1.0)] {
            assert!(!m.stretch_skips_confident(&[0.0, -10.0], &[], &lens, bad, None, RerankLevel::Standard), "{bad:?}");
        }
    }

    /// `stretch_skips_confident` answers as the direct reading of its rule (every col first, then the tau they choose), at every strength, for gaps one
    /// step around each tau, equal to it, NaN and infinite, with either tau the larger one, NaN or infinite; and it calls `col` only when the two taus
    /// answer differently.
    #[test]
    fn stretch_skips_confident_needs_col_only_between_the_two_taus() {
        let co = tiny_colloquial("lazy-col");
        let mut m = TinyLm::parse(&random_file(false)).unwrap();
        let words = [[vec!["a"], vec!["b"], vec!["a"]], [vec!["a"], vec!["unk"], vec!["b"]]];
        assert!(words[0].iter().all(|w| co.col(w).is_finite()) && !words[1].iter().all(|w| co.col(w).is_finite()), "premise: one set of each kind");
        let (mut lazy, mut asked) = (0, 0);
        for level in [RerankLevel::Conservative, RerankLevel::Standard, RerankLevel::Aggressive] {
            let cell = colloquial::cell(level).1;
            for plain in [cell, cell + 2.0, cell - 1.5, 0.0, f64::INFINITY, f64::NAN] {
                m.chat[level as usize].1 = plain;
                let around = |t: f64| [t, t.next_up(), t.next_down()];
                let gaps = around(cell).into_iter().chain(around(plain)).chain([0.0, -1.0, 100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY]);
                for gap in gaps {
                    for w in &words {
                        for b in [&[][..], &[0.0, 0.0, 0.0], &[0.0, 0.0, 1.0], &[f64::NAN]] {
                            let ng = [gap, 0.0, -1.0];
                            let tau = if w.iter().all(|w| co.col(w).is_finite()) { cell } else { plain };
                            let want = b.iter().all(|&x| x == 0.0) && ng[0] - ng[1] >= tau;
                            colloquial::take_col_calls_for_test();
                            let got = m.stretch_skips_confident(&ng, b, &[1, 1, 1], (1.0, 1.0, 0.0), Some((&co, w)), level);
                            let calls = colloquial::take_col_calls_for_test();
                            assert_eq!(got, want, "{level:?} plain {plain} gap {gap} b {b:?} words {w:?}");
                            let differ = b.iter().all(|&x| x == 0.0) && (gap >= cell) != (gap >= plain);
                            assert_eq!(calls > 0, differ, "{level:?} plain {plain} gap {gap} b {b:?}: {calls} calls");
                            *(if differ { &mut asked } else { &mut lazy }) += 1;
                        }
                    }
                }
            }
        }
        assert!(lazy > 100 && asked > 20, "both ways are covered: {lazy} without col, {asked} with it");
    }

    // ---- item C (docs/spec/semantic-rerank.md §2.2-§2.4, §10): the mapped int8 weights, the portable tiles and the B1 slabs ----

    /// SEC-05: the security review's case, wtype 0 with 64 layers, d 2048, V 3, ctx 2, is 12,891,775,076 bytes; 32-bit usize arithmetic wraps
    /// it to 6,873,188, under the cap, so a file of that many bytes would have passed the length check on i686. In checked u64 it cannot, on any
    /// target; and the largest sizes the header bounds allow fit in u64.
    #[test]
    fn parse_rejects_32bit_want_overflow() {
        let want = sjtl_len(HEADER, 0, 64, 2048, 2, 3, false).unwrap();
        assert_eq!(want, 12_891_775_076);
        assert_eq!(want % (1u64 << 32), 6_873_188, "what a 32-bit usize would have compared");
        let mut b = header_v1(64, 2048, 2, 3);
        b.resize(6_873_188, 0);
        assert_eq!(TinyLm::parse(&b).err(), Some(TinyLmError::Format));
        assert!(sjtl_len(HEADER_V6, MAX_V, MAX_LAYERS, MAX_D, MAX_CTX, MAX_V, true).is_some());
        assert_eq!(sjtl_len(HEADER, usize::MAX, 1, 1, 2, 3, false), None, "4 * usize::MAX does not fit in u64 on a 64-bit host");
        // the helper is the old formula where nothing wraps
        let (n_layer, d, ctx, v) = (2usize, 64usize, 64usize, 120usize);
        assert_eq!(sjtl_len(HEADER, v - 3, n_layer, d, ctx, v, true), Some(random_file(true).len() as u64));
        assert_eq!(sjtl_len(HEADER, v - 3, n_layer, d, ctx, v, false), Some(random_file(false).len() as u64));
    }

    /// SEC-08: a scale whose 127 multiple is finite but whose 128 multiple is not (-128 would restore to -inf) is `Format`, whether or not the row
    /// holds a -128; the largest scale that passes is f32::MAX / 128, with a -128 in its row.
    #[test]
    fn parse_rejects_i8_min_scale_overflow() {
        let good = random_file(true);
        // the first matrix (emb, V 120 x d 64) follows the vocabulary; its first row is the first d bytes, its scales follow its V * d bytes
        let (row0, scale0) = (HEADER + 4 * (120 - 3), HEADER + 4 * (120 - 3) + 120 * 64);
        let s = f32::MAX / 127.5;
        assert!((127.0f32 * s).is_finite() && !(128.0f32 * s).is_finite(), "premise");
        for (with_min, scale) in [(false, s), (true, s), (true, -s)] {
            let mut b = good.clone();
            b[scale0..scale0 + 4].copy_from_slice(&scale.to_le_bytes());
            b[row0] = if with_min { 0x80 } else { 0x7f };
            assert_eq!(TinyLm::parse(&b).err(), Some(TinyLmError::Format), "{with_min} {scale}");
        }
        let mut b = good.clone();
        b[scale0..scale0 + 4].copy_from_slice(&(f32::MAX / 128.0).to_le_bytes());
        b[row0] = 0x80;
        assert!(TinyLm::parse(&b).is_ok(), "-128 * (f32::MAX / 128) is -f32::MAX, finite");
    }

    /// SEC-08: odd sizes put the scales at offsets that are not a multiple of 4 (read with `from_le_bytes`, never cast), from a slice that does not
    /// start aligned either; the model loads (parse and the mapped `load`) and scores exactly as its `Dequant` twin.
    #[test]
    fn parse_accepts_unaligned_slice_and_odd_dims() {
        let (n_layer, n_head, d, ctx, v) = (1, 1, 3, 6, 5);
        let file = random_file_dims(Store::Int8, n_layer, n_head, d, ctx, v);
        let shifted = [&[0xaa][..], &file].concat();
        let a = TinyLm::parse(&shifted[1..]).unwrap();
        let f = TinyLm::parse(&random_file_dims(Store::Dequant, n_layer, n_head, d, ctx, v)).unwrap();
        let dir = std::env::temp_dir().join(format!("shanjie-tinylm-odd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("odd.sjtl");
        std::fs::write(&path, &file).unwrap();
        let mapped = TinyLm::load(&path).unwrap();
        let pairs = [("\u{4e00}\u{4e01}", "\u{4e01}"), ("", "\u{4e00}\u{9fff}"), ("\u{4e01}", "\u{4e00}\u{4e00}\u{4e01}")];
        for be in [Backend::Plain, Backend::DEFAULT] {
            let want = bits(&f.ll_many_with(be, &pairs).unwrap());
            assert_eq!(bits(&a.ll_many_with(be, &pairs).unwrap()), want, "{be:?} parse");
            assert_eq!(bits(&mapped.ll_many_with(be, &pairs).unwrap()), want, "{be:?} load");
        }
        drop(mapped); // Windows refuses to delete a mapped file
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// SEC-10: `gemm_q8` checks every length in release, the scales included (one per stored row of b: k, or n when transposed), with
    /// `checked_mul`, before any read.
    #[test]
    fn gemm_q8_rejects_short_scale_and_overflow() {
        let run = |a: Vec<f32>, bq: Vec<u8>, sc: Vec<f32>, c: usize, dims: (usize, usize, usize), trans_b: bool| {
            std::panic::catch_unwind(move || {
                let mut c = vec![0f32; c];
                gemm_q8(Kernel::Scalar, &a, &bq, &sc, &mut c, dims, trans_b)
            })
            .is_ok()
        };
        assert!(run(vec![0.0; 6], vec![0; 6], vec![1.0; 3], 4, (2, 3, 2), false), "control: k scales");
        assert!(run(vec![0.0; 6], vec![0; 6], vec![1.0; 2], 4, (2, 3, 2), true), "control: n scales");
        assert!(!run(vec![0.0; 6], vec![0; 6], vec![1.0; 2], 4, (2, 3, 2), false), "short scales");
        assert!(!run(vec![0.0; 6], vec![0; 6], vec![1.0; 3], 4, (2, 3, 2), true), "k scales where n are needed");
        assert!(!run(vec![0.0; 6], vec![0; 5], vec![1.0; 3], 4, (2, 3, 2), false), "short b");
        assert!(!run(vec![], vec![], vec![], 0, (usize::MAX / 2 + 1, 2, 0), false), "m * k wraps to 0");
    }

    /// SEC-10: the portable int8 product keeps its tile on the heap: a model at `MAX_D` scores on a thread with a 512 KiB stack (the GCD worker
    /// size), on both paths.
    #[test]
    fn plain_q8_fits_512kib_worker_stack() {
        let m = TinyLm::parse(&random_file_dims(Store::Int8, 1, 1, MAX_D, 2, 3)).unwrap();
        let got = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || [Backend::Plain, Backend::DEFAULT].map(|be| m.ll_many_with(be, &[("", "\u{4e00}")]).unwrap()[0]))
            .unwrap()
            .join()
            .unwrap();
        assert!(got.iter().all(|x| x.is_finite() && *x < 0.0), "{got:?}");
    }

    /// SEC-11: a batch with no scored position (every candidate empty) is all 0, as before, without running the model: no slab is pinned and no Scratch is created.
    #[test]
    fn ll_many_empty_candidates_short_circuits() {
        let m = TinyLm::parse(&random_file(true)).unwrap();
        for be in [Backend::Plain, Backend::DEFAULT] {
            assert_eq!(m.ll_many_with(be, &[("\u{4e01}\u{4e02}", ""), ("", "")]).unwrap(), [0.0, 0.0]);
            assert_eq!(m.rerank_ll_with(be, &["", ""], "\u{4e01}\u{4e02}").unwrap(), [0.0, 0.0]);
        }
        assert!(m.scratch.lock().unwrap().is_none(), "no Scratch was created for empty candidates");
        assert!(!m.has_weight_scratch(), "no WeightScratch was created for empty candidates");
        #[cfg(target_vendor = "apple")]
        assert_eq!(m.purgeable_stats().pin_ok, 0, "no slab was pinned");
        // a batch with one scored candidate still scores it, and the empty one stays 0
        let mixed = m.ll_many(&[("", ""), ("", "\u{4e00}")]).unwrap();
        assert_eq!(mixed[0], 0.0);
        assert!(mixed[1] < 0.0);
        assert!(m.scratch.lock().unwrap().is_some(), "Scratch initialized on first scored call");
    }

    /// docs/spec/semantic-rerank.md §2.3: `load_paired` hashes the mapping it parses; on the shipped files that is the hash of the file on disk.
    /// `SJ-SR-11-31M` (v1.4.0) retires `colloquial.sjlm` and does not pair with `colloquial::PAIRED_TINYLM_SHA256`.
    #[test]
    fn load_paired_preserves_colloquial_pairing() {
        let lm_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lm");
        let lm = Lm::load(&lm_dir.join("bigram.sjlm")).unwrap();
        let path = lm_dir.join("tinylm.sjtl");
        let m = TinyLm::load_paired(&path, &lm).unwrap();
        assert_eq!(m.file_sha256(), crate::eval::sha256_hex(&std::fs::read(&path).unwrap()));
        assert!(!colloquial::applies(Profile::Chat, &m), "SJ-SR-11-31M does not pair with retired colloquial.sjlm");
        assert!(TinyLm::load(&path).unwrap().file_sha256().is_empty(), "`load` pairs with nothing");
    }

    /// Legacy `PurgeableStats::check()` unit checks (retained for API compatibility while Mode A retires
    /// per-matrix slabs in favor of `WeightScratchSlot`).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn purgeable_stats_judge_rejects_fallbacks_and_empty_count() {
        let synthetic = PurgeableStats {
            slab_count: 33,
            alloc_ok: 33,
            pin_ok: 66,
            volatile_ok: 66,
            empty_rebuilds: 0,
            fallbacks: 1,
            currently_volatile: 33,
            ..PurgeableStats::default()
        };
        assert_eq!(synthetic.check(), Err("fallbacks"));
        assert_eq!(PurgeableStats { fallbacks: 0, ..synthetic }.check(), Ok(()));
        assert_eq!(PurgeableStats { currently_volatile: 32, fallbacks: 0, ..synthetic }.check(), Err("currently_volatile"));
        assert_eq!(PurgeableStats::default().check(), Err("slab_count"));
    }

    /// Mode A streaming (`SEC-3B-05`): 6 threads scoring through one Q8 model concurrently while
    /// another thread calls `trim_memory()` as fast as it can; every result stays bit-exact.
    #[test]
    fn mode_a_concurrent_threads_and_trim_stress() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let m = TinyLm::parse(&random_file(true)).unwrap();
        let items = test_items();
        let pairs = as_pairs(&items);
        let want = bits(&m.ll_many(&pairs).unwrap());
        let stop = AtomicBool::new(false);
        let trims = std::thread::scope(|sc| {
            let trimmer = sc.spawn(|| {
                let mut n = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    m.trim_memory();
                    n += 1;
                    std::thread::yield_now();
                }
                n
            });
            let workers: Vec<_> = (0..6)
                .map(|_| {
                    sc.spawn(|| {
                        for _ in 0..15 {
                            assert_eq!(bits(&m.ll_many(&pairs).unwrap()), want);
                        }
                    })
                })
                .collect();
            let ok = workers.into_iter().all(|w| w.join().is_ok());
            stop.store(true, Ordering::Relaxed);
            let n = trimmer.join().unwrap();
            assert!(ok, "a worker saw other scores");
            n
        });
        assert!(trims > 0);
        m.trim_memory();
        assert!(!m.has_scratch());
        assert!(!m.has_weight_scratch());
        assert_eq!(bits(&m.ll_many(&pairs).unwrap()), want);
    }

    // ---- ITEM-E Commit 1 (§0, §3.6, §3.7 F1–F9b, §5 #3): permanent probes, SME/Route A & security checks ----

    /// §0 / §5 #3 permanent guard (#401 expanded): on Apple (`Backend::Accelerate`), `qkv`, `proj`,
    /// `fc1`, `fc2` and `emb` (`logits`, `trans_b = true`) at shipping shapes produce bit-identical
    /// rows across `m in {1..=65, 600}` and row offsets `lo` (including slab boundaries `16` and
    /// tail `m - 1`), and `vvtanhf` / `vvexpf` produce bit-identical elements across slice lengths.
    #[cfg(all(test, target_vendor = "apple"))]
    #[test]
    fn item_e_probe_accelerate_is_row_count_independent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let l0 = &tl.layers[0];
        let d = tl.d;
        assert_eq!(d, 512);

        let restore_mat = |m: &Matrix| -> Vec<f32> {
            match &m.w {
                Weights::F32(v) => v.clone(),
                Weights::Q8 { at, scales, .. } => {
                    let mut out = vec![0f32; m.rows * m.cols];
                    let q = tl.raw.read_vec(*at, m.rows * m.cols);
                    restore_rows(&q, scales, m.cols, &mut out);
                    out
                }
            }
        };

        let mut st = 0x51a7_9e37_79b9_7f4au64;
        let max_m = 600usize;
        let ms = [1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 42, 64, 65, 600];
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        for (name, mat, bias) in [
            ("qkv", &l0.qkv_w, &l0.qkv_b),
            ("proj", &l0.proj_w, &l0.proj_b),
            ("fc1", &l0.fc1_w, &l0.fc1_b),
            ("fc2", &l0.fc2_w, &l0.fc2_b),
        ] {
            let (k, n) = (mat.rows, mat.cols);
            let w = restore_mat(mat);
            let a_pool: Vec<f32> = (0..(max_m + 8) * k).map(|_| rnd(&mut st, 1.5)).collect();
            // Anchor row at index 0 of a_pool; test placing it at different positions `lo` inside batch of size `m`.
            let anchor = &a_pool[..k];
            let mut ref_row: Option<Vec<u32>> = None;
            for &m in &ms {
                let mut los: Vec<usize> = if m <= 8 { vec![0, 1] } else { vec![0, 1, 3, 7] };
                if m > 16 {
                    los.push(16);
                }
                los.push(m - 1);
                los.retain(|&lo| lo < m);
                los.sort_unstable();
                los.dedup();
                for lo in los {
                    let mut a = a_pool[k..(m + 1) * k].to_vec();
                    a[lo * k..(lo + 1) * k].copy_from_slice(anchor);
                    let mut c = bias_rows(bias, m);
                    gemm(Backend::Accelerate, &a, &w, &mut c, (m, k, n), false);
                    let got = bits32(&c[lo * n..(lo + 1) * n]);
                    match &ref_row {
                        None => ref_row = Some(got),
                        Some(want) => assert_eq!(&got, want, "Accelerate {name} differed at m={m} lo={lo}"),
                    }
                }
            }
        }

        // Also probe `emb` (`logits`, `trans_b = true`, K = 512, N = V = 10_379 for SJTL0007).
        {
            let (k, n) = (tl.emb.cols, tl.emb.rows);
            assert_eq!((k, n), (512, 10_379));
            let w_emb = restore_mat(&tl.emb);
            let emb_ms = [1usize, 2, 3, 8, 16, 17, 32, 33, 64];
            let a_pool: Vec<f32> = (0..(64 + 8) * k).map(|_| rnd(&mut st, 1.5)).collect();
            let anchor = &a_pool[..k];
            let mut ref_row: Option<Vec<u32>> = None;
            for &m in &emb_ms {
                let mut los = vec![0usize, 16, m - 1];
                los.retain(|&lo| lo < m);
                los.sort_unstable();
                los.dedup();
                for lo in los {
                    let mut a = a_pool[k..(m + 1) * k].to_vec();
                    a[lo * k..(lo + 1) * k].copy_from_slice(anchor);
                    let mut c = vec![0f32; m * n];
                    gemm(Backend::Accelerate, &a, &w_emb, &mut c, (m, k, n), true);
                    let got = bits32(&c[lo * n..(lo + 1) * n]);
                    match &ref_row {
                        None => ref_row = Some(got),
                        Some(want) => assert_eq!(&got, want, "Accelerate emb differed at m={m} lo={lo}"),
                    }
                }
            }
        }

        // vvtanhf & vvexpf across lengths and offsets
        let x_pool: Vec<f32> = (0..10_500).map(|_| rnd(&mut st, 4.0)).collect();
        let seg_len = 64usize;
        let seg = &x_pool[..seg_len];
        let mut ref_tanh: Option<Vec<u32>> = None;
        let mut ref_exp: Option<Vec<u32>> = None;
        for &len in &[64usize, 65, 127, 128, 512, 1024, 2048, 10_378] {
            for &off in &[0usize, 1, 3, 7] {
                if off + seg_len > len {
                    continue;
                }
                let mut x = x_pool[seg_len..seg_len + len].to_vec();
                x[off..off + seg_len].copy_from_slice(seg);
                let mut yt = vec![0f32; len];
                let mut ye = vec![0f32; len];
                tanh_into(Backend::Accelerate, &x, &mut yt);
                exp_into(Backend::Accelerate, &x, &mut ye);
                let gt = bits32(&yt[off..off + seg_len]);
                let ge = bits32(&ye[off..off + seg_len]);
                match &ref_tanh {
                    None => ref_tanh = Some(gt),
                    Some(w) => assert_eq!(&gt, w, "vvtanhf differed at len={len} off={off}"),
                }
                match &ref_exp {
                    None => ref_exp = Some(ge),
                    Some(w) => assert_eq!(&ge, w, "vvexpf differed at len={len} off={off}"),
                }
            }
        }
        // Also verify single-element vvtanhf/vvexpf matches element 0 of the 64-element segment.
        let (mut t1, mut e1) = ([0f32; 1], [0f32; 1]);
        tanh_into(Backend::Accelerate, &seg[..1], &mut t1);
        exp_into(Backend::Accelerate, &seg[..1], &mut e1);
        assert_eq!(t1[0].to_bits(), ref_tanh.unwrap()[0], "vvtanhf len=1 mismatch");
        assert_eq!(e1[0].to_bits(), ref_exp.unwrap()[0], "vvexpf len=1 mismatch");
    }

    /// `mul_q8_cols` (column blocks of at most `W_F32_BLOCK_BYTES`, `ldc` = full width) gives the same bits as `gemm` on the whole
    /// restored matrix for the four shipped linear shapes, on this host's default path and with the non-SME row tiling forced, at row
    /// counts that hit the padded single row, the 16-row slabs and their 1-row tails. `fc2` (k = 2048) is the shape split into 4 blocks of
    /// 128 columns; the others are 1–4 blocks of 512.
    #[cfg(all(test, target_vendor = "apple"))]
    #[test]
    fn column_blocks_match_the_whole_matrix_bit_for_bit() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        // Widths: shipped d = 512, the d = 768 synthetic model, and a width with no even split (whole matrix).
        for (k, n, want) in [(512, 1536, 512), (512, 512, 512), (512, 2048, 512), (2048, 512, 128), (768, 2304, 288), (768, 768, 256),
            (768, 3072, 256), (3072, 768, 64), (512, 1031, 1031)]
        {
            assert_eq!(col_block(k, n), want, "col_block({k}, {n})");
        }
        let mut st = 0x3b1c_01b1_0c45_5eedu64;
        for (li, l) in tl.layers.iter().enumerate().filter(|(i, _)| *i == 0 || *i == tl.layers.len() - 1) {
            for (name, mat, bias) in [("qkv", &l.qkv_w, &l.qkv_b), ("proj", &l.proj_w, &l.proj_b), ("fc1", &l.fc1_w, &l.fc1_b), ("fc2", &l.fc2_w, &l.fc2_b)] {
                let Weights::Q8 { at, scales, .. } = &mat.w else { panic!("{name}: the shipped model is int8") };
                let (k, n) = (mat.rows, mat.cols);
                let q = tl.raw.read_vec(*at, k * n);
                let mut whole = vec![0f32; k * n];
                restore_rows(&q, scales, n, &mut whole);
                let mut w_f32 = ScratchBuf::with_capacity(Some(W_F32_BLOCK_BYTES / 4));
                for force in [false, true] {
                    for m in [1usize, 2, 3, 16, 17, 33, 64, 65, 130] {
                        let a: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.5)).collect();
                        let mut want = bias_rows(bias, m);
                        let mut got = want.clone();
                        let _g = force.then(ForceNonSmeTileGuard::enter);
                        gemm(Backend::Accelerate, &a, &whole, &mut want, (m, k, n), false);
                        mul_q8_cols(&a, &q, scales, &mut w_f32, &mut got, (m, k, n));
                        assert_eq!(bits32(&got), bits32(&want), "layer {li} {name} m={m} forced_tile={force}");
                    }
                }
                // One block at most, or the whole matrix when no even split exists.
                assert!(w_f32.len() <= k * col_block(k, n), "{name}: w_f32 grew past one block");
                assert_eq!(n % col_block(k, n), 0, "{name}: blocks split the width evenly");
            }
        }
    }

    /// Issue #401 regression & parity test for non-SME Apple `NON_SME_MAX_M = 16` row-tiling:
    /// (a) On SME macOS hosts, forced-tiled `gemm` matches default untiled SME `gemm` bit-for-bit
    ///     (0 ULP) across all 5 shipping shapes (`qkv`, `proj`, `fc1`, `fc2`, `emb`).
    /// (b) On all Apple targets (including M1 macOS 27 & iOS test builds), forced-tiled `gemm` is
    ///     row-count independent at 0 ULP vs its single-slab `m = 2` reference across all 5 shapes
    ///     and enters `with_signals_blocked` / `with_blas_single_threaded` exactly once per call
    ///     while restoring both `MULTI` and `SINGLE` prior threading states on `m = 17` and `m = 33`.
    #[cfg(all(test, target_vendor = "apple"))]
    #[test]
    fn issue_401_non_sme_row_tiling_matches_untiled_bit_for_bit() {
        // Default policy & RAII nested restoration check.
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(
            use_non_sme_row_tile(),
            !tinylm_sme::sme_available(),
            "use_non_sme_row_tile() must default to !sme_available() on macOS aarch64"
        );
        #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
        assert!(use_non_sme_row_tile(), "non-macOS-aarch64 Apple targets must enable row tiling");

        {
            let _outer = ForceNonSmeTileGuard::enter();
            assert!(use_non_sme_row_tile());
            {
                let _inner = ForceNonSmeTileGuard::enter();
                assert!(use_non_sme_row_tile());
            }
            assert!(
                FORCE_NON_SME_TILE.with(|f| f.get()),
                "inner ForceNonSmeTileGuard::drop must restore prev=true"
            );
        }
        assert!(
            !FORCE_NON_SME_TILE.with(|f| f.get()),
            "outer ForceNonSmeTileGuard::drop must restore prev=false"
        );

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let l0 = &tl.layers[0];
        assert_eq!(tl.d, 512);

        let restore_mat = |m: &Matrix| -> Vec<f32> {
            match &m.w {
                Weights::F32(v) => v.clone(),
                Weights::Q8 { at, scales, .. } => {
                    let mut out = vec![0f32; m.rows * m.cols];
                    let q = tl.raw.read_vec(*at, m.rows * m.cols);
                    restore_rows(&q, scales, m.cols, &mut out);
                    out
                }
            }
        };

        let mut st = 0x401a_9e37_79b9_7f4au64;
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let shapes: [(&str, &Matrix, Option<&[f32]>, bool); 5] = [
            ("qkv", &l0.qkv_w, Some(&l0.qkv_b), false),
            ("proj", &l0.proj_w, Some(&l0.proj_b), false),
            ("fc1", &l0.fc1_w, Some(&l0.fc1_b), false),
            ("fc2", &l0.fc2_w, Some(&l0.fc2_b), false),
            ("emb", &tl.emb, None, true),
        ];

        for (name, mat, bias, trans_b) in shapes {
            let (k, n) = if trans_b { (mat.cols, mat.rows) } else { (mat.rows, mat.cols) };
            let w = restore_mat(mat);
            let make_c = |m: usize| -> Vec<f32> {
                match bias {
                    Some(b) => bias_rows(b, m),
                    None => vec![0f32; m * n],
                }
            };

            // (a) SME parity oracle: forced-tiled vs default untiled SME gemm at 0 ULP.
            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            if tinylm_sme::sme_available() {
                assert!(!use_non_sme_row_tile(), "SME host must keep untiled default when guard is inactive");
                let sme_ms: &[usize] = if trans_b {
                    &[1, 2, 15, 16, 17, 31, 32, 33, 42, 64, 65]
                } else {
                    &[1, 2, 15, 16, 17, 31, 32, 33, 42, 64, 65, 600]
                };
                let max_sme_m = *sme_ms.last().unwrap();
                let a_sme: Vec<f32> = (0..max_sme_m * k).map(|_| rnd(&mut st, 1.5)).collect();
                for &m in sme_ms {
                    let a = &a_sme[..m * k];
                    let mut c_untiled = make_c(m);
                    gemm(Backend::Accelerate, a, &w, &mut c_untiled, (m, k, n), trans_b);

                    let mut c_tiled = make_c(m);
                    {
                        let _force = ForceNonSmeTileGuard::enter();
                        gemm(Backend::Accelerate, a, &w, &mut c_tiled, (m, k, n), trans_b);
                    }
                    assert_eq!(
                        bits32(&c_tiled),
                        bits32(&c_untiled),
                        "issue #401 SME parity mismatch on {name} (trans_b={trans_b}) at m={m}"
                    );
                }
            }

            // (b) All-Apple row-independence oracle: forced-tiled vs single-slab m=2 reference at 0 ULP.
            let tile_ms = [1usize, 2, 15, 16, 17, 31, 32, 33, 42, 64, 65];
            let a_pool: Vec<f32> = (0..(65 + 8) * k).map(|_| rnd(&mut st, 1.5)).collect();
            let anchor = &a_pool[..k];

            let _force = ForceNonSmeTileGuard::enter();
            let mut a_ref = a_pool[k..3 * k].to_vec();
            a_ref[..k].copy_from_slice(anchor);
            let mut c_ref = make_c(2);
            gemm(Backend::Accelerate, &a_ref, &w, &mut c_ref, (2, k, n), trans_b);
            let ref_row = bits32(&c_ref[..n]);

            for &m in &tile_ms {
                let mut los = vec![0usize, 16, m - 1];
                los.retain(|&lo| lo < m);
                los.sort_unstable();
                los.dedup();
                for lo in los {
                    let mut a = a_pool[k..(m + 1) * k].to_vec();
                    a[lo * k..(lo + 1) * k].copy_from_slice(anchor);
                    let mut c = make_c(m);
                    gemm(Backend::Accelerate, &a, &w, &mut c, (m, k, n), trans_b);
                    let got = bits32(&c[lo * n..(lo + 1) * n]);
                    assert_eq!(
                        got, ref_row,
                        "issue #401 tiled row-independence mismatch on {name} (trans_b={trans_b}) at m={m} lo={lo}"
                    );
                }
            }
        }

        // (b) Wrapper oracle: hoisted sigmask (delta == 1) & BLAS single-threaded hook/restore
        // for m = 17 and m = 33 (both NT and TB, both MULTI and SINGLE initial states).
        {
            #[link(name = "Accelerate", kind = "framework")]
            extern "C" {
                fn BLASGetThreading() -> u32;
                fn BLASSetThreading(threading: u32) -> i32;
            }
            const MULTI: u32 = 0;
            const SINGLE: u32 = 1;

            struct Restore(u32);
            impl Drop for Restore {
                fn drop(&mut self) {
                    // SAFETY: restores the calling thread's original BLAS threading setting.
                    unsafe { BLASSetThreading(self.0) };
                }
            }

            // SAFETY: queries calling thread's TLS BLAS threading setting.
            let orig = unsafe { BLASGetThreading() };
            let _restore = Restore(orig);
            let _force = ForceNonSmeTileGuard::enter();

            let (k, n) = (8usize, 16usize);
            let a33: Vec<f32> = (0..33 * k).map(|_| rnd(&mut st, 1.0)).collect();
            let b_nt: Vec<f32> = (0..k * n).map(|_| rnd(&mut st, 1.0)).collect();
            let b_tb: Vec<f32> = (0..n * k).map(|_| rnd(&mut st, 1.0)).collect();

            for (round_name, initial) in [("Round1-MULTI", MULTI), ("Round2-SINGLE", SINGLE)] {
                // SAFETY: sets calling thread's TLS BLAS threading for this round (must return 0).
                assert_eq!(
                    unsafe { BLASSetThreading(initial) },
                    0,
                    "{round_name}: BLASSetThreading({initial}) must return 0"
                );
                // SAFETY: queries calling thread's TLS BLAS threading setting (read-only).
                assert_eq!(unsafe { BLASGetThreading() }, initial);

                for &m in &[17usize, 33] {
                    for (tb_name, b, trans_b) in [("NT", &b_nt, false), ("TB", &b_tb, true)] {
                        let mut c = vec![0f32; m * n];
                        blas_single::clear_call_site_threading();
                        let sig_before = sigmask::call_count();
                        gemm(Backend::Accelerate, &a33[..m * k], b, &mut c, (m, k, n), trans_b);
                        assert_eq!(
                            sigmask::call_count() - sig_before,
                            1,
                            "{round_name} tiled gemm(m={m}, {tb_name}): must enter with_signals_blocked exactly once"
                        );
                        assert_eq!(
                            blas_single::last_call_site_threading(),
                            Some(SINGLE),
                            "{round_name} tiled gemm(m={m}, {tb_name}): hook before cblas_sgemm must observe SINGLE (1)"
                        );
                        // SAFETY: queries calling thread's TLS BLAS threading setting (read-only).
                        assert_eq!(
                            unsafe { BLASGetThreading() },
                            initial,
                            "{round_name} tiled gemm(m={m}, {tb_name}): post-call BLASGetThreading() must restore {initial}"
                        );
                    }
                }
            }
        }
    }

    /// Pure-Rust reference matching §3.6 SME definition: sequential `p = 0..k-1` FMA
    /// `acc = a[i][p].mul_add(w[j][p], acc)` then `c[i][j] += acc`.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    fn scalar_fma_trans_b_f32(a: &[f32], b: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize)) {
        for i in 0..m {
            let ai = &a[i * k..(i + 1) * k];
            for j in 0..n {
                let bj = &b[j * k..(j + 1) * k];
                let mut acc = 0.0f32;
                for p in 0..k {
                    acc = ai[p].mul_add(bj[p], acc);
                }
                c[i * n + j] += acc;
            }
        }
    }

    /// Reference for Q8: `w[j][p] = (q[j][p] as i8 as f32) * scales[j]` (single multiply, single round).
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    fn scalar_fma_trans_b_q8(a: &[f32], q: &[u8], scales: &[f32], c: &mut [f32], (m, k, n): (usize, usize, usize)) {
        for i in 0..m {
            let ai = &a[i * k..(i + 1) * k];
            for j in 0..n {
                let qj = &q[j * k..(j + 1) * k];
                let sc = scales[j];
                let mut acc = 0.0f32;
                for p in 0..k {
                    let w = (qj[p] as i8 as f32) * sc;
                    acc = ai[p].mul_add(w, acc);
                }
                c[i * n + j] += acc;
            }
        }
    }

    /// Wraps `a`, `scales`, `c`, `raw`, and `b_f32` with NaN / GUARD / 0x80 sentinels on both
    /// sides and runs all 3 SME modes (`gemm_q8_panel` via `PurgeableSlab`, `gemm_q8_direct`,
    /// `gemm_f32_trans_b`), asserting 0 bit diffs vs scalar FMA and untouched sentinels (F1, F3).
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    fn check_sme_all_modes_guarded(
        a: &[f32], q: &[u8], scales: &[f32], c_init: &[f32], dims: (usize, usize, usize), pad: usize,
    ) -> usize {
        let (m, k, n) = dims;
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        let mut want = c_init.to_vec();
        scalar_fma_trans_b_q8(a, q, scales, &mut want, dims);
        let want_bits = bits32(&want);

        let ga = [vec![f32::NAN; pad].as_slice(), a, vec![f32::NAN; pad].as_slice()].concat();
        let gs = [vec![f32::NAN; pad].as_slice(), scales, vec![f32::NAN; pad].as_slice()].concat();
        let gr = [vec![0x80u8; pad].as_slice(), q, vec![0x80u8; pad].as_slice()].concat();
        let a_s = &ga[pad..pad + a.len()];
        let s_s = &gs[pad..pad + scales.len()];

        // 1. Q8 prepacked panel via real PurgeableSlab + slab_as_bytes (F7)
        let slab_len = tinylm_sme::panel_slab_f32_len(n, k).unwrap();
        let slab = purgeable::PurgeableSlab::new(slab_len);
        let mut gc = [vec![f32::from_bits(GUARD); pad].as_slice(), c_init, vec![f32::from_bits(GUARD); pad].as_slice()].concat();
        {
            let guard = slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(q, n, k, dst)).expect("slab pin");
            let panel_bytes = tinylm_sme::slab_as_bytes(&guard);
            let st = tinylm_sme::gemm_q8_panel(a_s, panel_bytes, s_s, &mut gc[pad..pad + c_init.len()], dims);
            assert_eq!(st, tinylm_sme::SmeStatus::Ok, "q8_panel status m={m} k={k} n={n}");
        }
        assert!(gc[..pad].iter().chain(&gc[pad + c_init.len()..]).all(|x| x.to_bits() == GUARD), "q8_panel wrote outside c (m={m} k={k} n={n})");
        assert_eq!(bits32(&gc[pad..pad + c_init.len()]), want_bits, "q8_panel bit mismatch m={m} k={k} n={n}");

        // 2. Q8 direct mmap fallback (non-zero offset `at = pad` inside sentinel-wrapped `gr`)
        let mut gc_dir = [vec![f32::from_bits(GUARD); pad].as_slice(), c_init, vec![f32::from_bits(GUARD); pad].as_slice()].concat();
        let st = tinylm_sme::gemm_q8_direct(a_s, &gr, pad, s_s, &mut gc_dir[pad..pad + c_init.len()], dims);
        assert_eq!(st, tinylm_sme::SmeStatus::Ok, "q8_direct status m={m} k={k} n={n}");
        assert!(gc_dir[..pad].iter().chain(&gc_dir[pad + c_init.len()..]).all(|x| x.to_bits() == GUARD), "q8_direct wrote outside c (m={m} k={k} n={n})");
        assert_eq!(bits32(&gc_dir[pad..pad + c_init.len()]), want_bits, "q8_direct bit mismatch m={m} k={k} n={n}");

        // 3. F32 mode (restored weights wrapped in NaN sentinels)
        let mut b_f32 = vec![0f32; n * k];
        restore_rows(q, scales, k, &mut b_f32);
        let gb = [vec![f32::NAN; pad].as_slice(), &b_f32, vec![f32::NAN; pad].as_slice()].concat();
        let mut gc_f32 = [vec![f32::from_bits(GUARD); pad].as_slice(), c_init, vec![f32::from_bits(GUARD); pad].as_slice()].concat();
        let st = tinylm_sme::gemm_f32_trans_b(a_s, &gb[pad..pad + b_f32.len()], &mut gc_f32[pad..pad + c_init.len()], dims);
        assert_eq!(st, tinylm_sme::SmeStatus::Ok, "f32 status m={m} k={k} n={n}");
        assert!(gc_f32[..pad].iter().chain(&gc_f32[pad + c_init.len()..]).all(|x| x.to_bits() == GUARD), "f32 wrote outside c (m={m} k={k} n={n})");
        assert_eq!(bits32(&gc_f32[pad..pad + c_init.len()]), want_bits, "f32 bit mismatch m={m} k={k} n={n}");

        m * n * 3
    }

    /// §3.6 (i) + §3.7 F1, F3, F5: SME kernel vs pure-Rust sequential `f32::mul_add` across
    /// random edge shapes (with F1 sentinels), shipping `tinylm.sjtl` (`m=1..256` & row offsets `lo`),
    /// F3 precondition checks, and an explicit F5 branch-coverage checklist of every assembly label.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn item_e_sme_matches_scalar_fma_and_sentinels_and_branch_coverage() {
        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }
        assert_eq!(tinylm_sme::rdsvl_bytes(), Some(64));

        // F3: zero dimensions & precondition panics
        assert_eq!(tinylm_sme::gemm_q8_panel(&[], &[], &[], &mut [], (0, 16, 0)), tinylm_sme::SmeStatus::Ok);
        assert_eq!(tinylm_sme::gemm_q8_panel(&[], &vec![0u8; 64 * 16], &[1.0; 5], &mut [], (0, 16, 5)), tinylm_sme::SmeStatus::Ok);
        let mut neg_zero = [-0.0f32; 5];
        assert_eq!(tinylm_sme::gemm_q8_panel(&[], &[], &[1.0; 5], &mut neg_zero, (1, 0, 5)), tinylm_sme::SmeStatus::Ok);
        assert!(neg_zero.iter().all(|x| x.to_bits() == 0), "k==0 must turn -0.0 into +0.0 without smstart");
        for bad in [
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 5];
                tinylm_sme::gemm_q8_panel(&[0.0; 3], &[0u8; 64 * 4], &[1.0; 5], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 4];
                tinylm_sme::gemm_q8_panel(&[0.0; 4], &[0u8; 64 * 4], &[1.0; 5], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 5];
                tinylm_sme::gemm_q8_panel(&[0.0; 4], &[0u8; 64 * 4], &[1.0; 4], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 5];
                tinylm_sme::gemm_q8_panel(&[0.0; 4], &[0u8; 64 * 4 - 1], &[1.0; 5], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 5];
                tinylm_sme::gemm_q8_direct(&[0.0; 4], &[0u8; 20], 1, &[1.0; 5], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = [0.0f32; 5];
                tinylm_sme::gemm_f32_trans_b(&[0.0; 4], &[0.0; 19], &mut c, (1, 4, 5));
            }),
            std::panic::catch_unwind(|| {
                let mut c = Vec::new();
                tinylm_sme::gemm_q8_panel(&[], &[], &[], &mut c, (usize::MAX / 2 + 1, 2, 0));
            }),
        ] {
            assert!(bad.is_err(), "F3 precondition must panic");
        }

        // Synthetic edge-case + F1 sentinel matrix covering every K/N/m branch
        let mut st = 0x9e37_79b9_7f4a_7c15u64;
        let mut total_elems = 0usize;
        let mut total_cases = 0usize;

        let ms_edge = [1usize, 2, 3, 4, 5, 7, 16, 17, 32, 33, 49, 64, 65];
        let ks_edge = [1usize, 2, 3, 15, 16, 17];
        let ns_edge = [1usize, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129];
        for (ci, &m) in ms_edge.iter().enumerate() {
            for &k in &ks_edge {
                for &n in &ns_edge {
                    let a: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.5)).collect();
                    let q: Vec<u8> = (0..n * k).map(|_| (rnd(&mut st, 128.0) as i32).clamp(-128, 127) as i8 as u8).collect();
                    let scales: Vec<f32> = (0..n).map(|_| rnd(&mut st, 0.25)).collect();
                    let c_init: Vec<f32> = (0..m * n)
                        .map(|idx| if idx % 7 == 0 { -0.0 } else { rnd(&mut st, 0.5) })
                        .collect();
                    let pad = 64 + (ci + k + n) % 7;
                    total_elems += check_sme_all_modes_guarded(&a, &q, &scales, &c_init, (m, k, n), pad);
                    total_cases += 1;
                }
            }
        }
        for &m in &[1usize, 2, 16, 17, 32, 65] {
            for &k in &[511usize, 512, 513] {
                for &n in &[1usize, 7, 63, 64, 65, 127, 129] {
                    let a: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.5)).collect();
                    let q: Vec<u8> = (0..n * k).map(|_| (rnd(&mut st, 128.0) as i32).clamp(-128, 127) as i8 as u8).collect();
                    let scales: Vec<f32> = (0..n).map(|_| rnd(&mut st, 0.25)).collect();
                    let c_init: Vec<f32> = (0..m * n).map(|_| rnd(&mut st, 0.5)).collect();
                    total_elems += check_sme_all_modes_guarded(&a, &q, &scales, &c_init, (m, k, n), 67);
                    total_cases += 1;
                }
            }
        }

        // Exercise TPIDR2_EL0 != 0 error branches in all 3 asm entries so F5 checklist covers them here too
        tinylm_sme::test_hooks::verify_tpidr2_nonzero_returns_error();

        // Real shipping data/lm/tinylm.sjtl (K=512, N=10379 for SJTL0007) across m in {1..=256} and row offsets lo in {0, 1, 3}
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_sme(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let (k, n) = (tl.d, tl.v);
        assert_eq!((k, n), (512, 10379));
        let raw_bytes = tl.raw.read_all_for_test();
        let (at, bq, scales) = match &tl.emb.w {
            Weights::Q8 { at, scales, .. } => (*at, &raw_bytes[*at..*at + n * k], scales.as_slice()),
            Weights::F32(_) => panic!("expected Q8 emb"),
        };
        let mut emb_f32 = vec![0f32; n * k];
        restore_rows(bq, scales, k, &mut emb_f32);
        let sme_slab = purgeable::PurgeableSlab::new(tinylm_sme::panel_slab_f32_len(n, k).unwrap());

        let real_ms = [1usize, 2, 3, 4, 5, 7, 16, 17, 32, 64, 65, 72, 120, 256];
        let max_m = *real_ms.last().unwrap();
        let a_all: Vec<f32> = (0..(max_m + 4) * k).map(|_| rnd(&mut st, 1.5)).collect();
        let c_nz_all: Vec<f32> = (0..(max_m + 4) * n).map(|_| rnd(&mut st, 0.5)).collect();
        let mut ref_zero = vec![0f32; (max_m + 4) * n];
        scalar_fma_trans_b_f32(&a_all, &emb_f32, &mut ref_zero, (max_m + 4, k, n));
        let mut ref_nz = c_nz_all.clone();
        scalar_fma_trans_b_f32(&a_all, &emb_f32, &mut ref_nz, (max_m + 4, k, n));

        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let pad = 69usize;
        let gs = [vec![f32::NAN; pad].as_slice(), scales, vec![f32::NAN; pad].as_slice()].concat();
        let mut real_elems = 0usize;

        for &m in &real_ms {
            for &lo in &[0usize, 1, 3] {
                let a = &a_all[lo * k..(lo + m) * k];
                let ga = [vec![f32::NAN; pad].as_slice(), a, vec![f32::NAN; pad].as_slice()].concat();
                let want0 = bits32(&ref_zero[lo * n..(lo + m) * n]);
                let want_nz = bits32(&ref_nz[lo * n..(lo + m) * n]);

                // Q8 prepacked panel via PurgeableSlab with F1 sentinels
                let mut gc0 = [vec![f32::from_bits(GUARD); pad].as_slice(), &vec![0f32; m * n], vec![f32::from_bits(GUARD); pad].as_slice()].concat();
                {
                    let guard = sme_slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(bq, n, k, dst)).unwrap();
                    let st = tinylm_sme::gemm_q8_panel(&ga[pad..pad + a.len()], tinylm_sme::slab_as_bytes(&guard), &gs[pad..pad + n], &mut gc0[pad..pad + m * n], (m, k, n));
                    assert_eq!(st, tinylm_sme::SmeStatus::Ok);
                }
                assert!(gc0[..pad].iter().chain(&gc0[pad + m * n..]).all(|x| x.to_bits() == GUARD));
                assert_eq!(bits32(&gc0[pad..pad + m * n]), want0, "real emb q8_panel zero_c m={m} lo={lo}");
                real_elems += m * n;

                if lo == 0 {
                    let mut c_nz = c_nz_all[..m * n].to_vec();
                    {
                        let guard = sme_slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(bq, n, k, dst)).unwrap();
                        assert_eq!(tinylm_sme::gemm_q8_panel(a, tinylm_sme::slab_as_bytes(&guard), scales, &mut c_nz, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                    }
                    assert_eq!(bits32(&c_nz), want_nz, "real emb q8_panel nonzero_c m={m}");
                    real_elems += m * n;

                    if m <= 72 || m == 256 {
                        let mut c_dir = c_nz_all[..m * n].to_vec();
                        assert_eq!(tinylm_sme::gemm_q8_direct(a, &raw_bytes, at, scales, &mut c_dir, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                        assert_eq!(bits32(&c_dir), want_nz, "real emb q8_direct m={m}");
                        let mut c_f32 = c_nz_all[..m * n].to_vec();
                        assert_eq!(tinylm_sme::gemm_f32_trans_b(a, &emb_f32, &mut c_f32, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                        assert_eq!(bits32(&c_f32), want_nz, "real emb f32 m={m}");
                        real_elems += 2 * m * n;
                    }
                }
            }
        }

        println!("SME scalar-FMA + sentinel matrix PASSED: {total_cases} synthetic shapes ({total_elems} elems) + real tinylm.sjtl ({real_elems} elems), 0 bit diffs");
        println!("=== F5 Assembly Branch-Coverage Checklist (core/src/tinylm_sme.rs) ===");
        for line in [
            "[_shanjie_sme_rdsvl] entry -> rdsvl x0, #1; ret : COVERED (rdsvl_bytes()==Some(64))",
            "[_shanjie_sme_q8_m1] Lm1_panel_loop : COVERED (m=1, n=1..129 & 10378; 1-panel & multi-panel)",
            "[_shanjie_sme_q8_m1] Lm1_p2_loop : COVERED (m=1, k in {2,3,15,16,17,511,512,513})",
            "[_shanjie_sme_q8_m1] Lm1_p_tail (taken & skipped) : COVERED (odd k=1,3,511,513 & even k=2,16,512)",
            "[_shanjie_sme_q8_m1] Lm1_p_done / Lm1_epilogue : COVERED (all m=1 cases)",
            "[_shanjie_sme_q8_m1] Lm1_err_tpidr2 : COVERED (verify_tpidr2_nonzero_returns_error -> rc=1)",
            "[_shanjie_sme_q8_m1] Lm1_err_svl : HARDWARE_GUARD (unreachable on SVL=64 M6; SVL!=64 tested via F2 injection)",
            "[_shanjie_sme_q8_small_m] Lsm_panel_loop : COVERED (m in {2..=16}, n=1..129 & 10378)",
            "[_shanjie_sme_q8_small_m] Lsm_p2_loop : COVERED (m in {2..=16}, k>=2)",
            "[_shanjie_sme_q8_small_m] Lsm_p_tail (taken & skipped) : COVERED (odd & even k)",
            "[_shanjie_sme_q8_small_m] Lsm_store / Lsm_row_loop / Lsm_epilogue : COVERED (m in {2,3,4,5,7,16})",
            "[_shanjie_sme_q8_small_m] Lsm_err_tpidr2 : COVERED (verify_tpidr2_nonzero_returns_error -> rc=1)",
            "[_shanjie_sme_q8_small_m] Lsm_err_svl : HARDWARE_GUARD (SVL!=64 tested via F2 injection)",
            "[_shanjie_sme_panel_fmopa] Lfp_q8_end_ok (taken & fallthrough) : COVERED (q8_panel m>16 vs q8_direct/f32)",
            "[_shanjie_sme_panel_fmopa] Lfp_panel_loop / Lfp_next_panel : COVERED (1-panel & multi-panel)",
            "[_shanjie_sme_panel_fmopa] Lfp_unpk_p2 / Lfp_unpk_tail (taken & skipped) : COVERED (q8_panel m>16, odd & even k)",
            "[_shanjie_sme_panel_fmopa] Lfp_sweep_m : COVERED (both q8_panel & direct/f32)",
            "[_shanjie_sme_panel_fmopa] Lfp_m32_loop / Lfp_m32_next : COVERED (m in {32,33,49,64,65,72,120,256}; skipped at m=1..17)",
            "[_shanjie_sme_panel_fmopa] Lfp_m32_half (1-half & 2-half) : COVERED (n<=32 skips half=1; n>=33 runs both halves)",
            "[_shanjie_sme_panel_fmopa] Lfp_m32_p2 / Lfp_m32_p_tail / Lfp_m32_store / Lfp_m32_row_loop : COVERED (odd & even k)",
            "[_shanjie_sme_panel_fmopa] Lfp_m16_check (taken & skipped) : COVERED (m=32,64,256 skip; m=17,33,49,65,72 enter)",
            "[_shanjie_sme_panel_fmopa] Lfp_m16_loop (1-iter & 2-iter) : COVERED (m=33,65 => 1 iter; m=17,49 => 2 iters)",
            "[_shanjie_sme_panel_fmopa] Lfp_m16_p2 / Lfp_m16_p_tail / Lfp_m16_store / Lfp_m16_row_loop : COVERED (odd & even k)",
            "[_shanjie_sme_panel_fmopa] Lfp_err_tpidr2 : COVERED (verify_tpidr2_nonzero_returns_error -> rc=1)",
            "[_shanjie_sme_panel_fmopa] Lfp_err_svl : HARDWARE_GUARD (SVL!=64 tested via F2 injection)",
            "[_shanjie_sme_panel_fmopa] Lfp_epilogue : COVERED (all normal & error paths)",
        ] {
            println!("  {line}");
        }
    }

    /// §3.6 (ii): permanent guard that SME logits on shipped `tinylm.sjtl` match
    /// `gemm(Backend::Accelerate, ..., trans_b = true)` bit for bit for `m = 2..=256` (goldens unchanged).
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn item_e_sme_matches_accelerate_on_shipped_model() {
        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_sme(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let (k, n) = (tl.d, tl.v);
        let raw_bytes = tl.raw.read_all_for_test();
        let (at, bq, scales) = match &tl.emb.w {
            Weights::Q8 { at, scales, .. } => (*at, &raw_bytes[*at..*at + n * k], scales.as_slice()),
            Weights::F32(_) => panic!("expected Q8 emb"),
        };
        let mut emb_f32 = vec![0f32; n * k];
        restore_rows(bq, scales, k, &mut emb_f32);
        let sme_slab = purgeable::PurgeableSlab::new(tinylm_sme::panel_slab_f32_len(n, k).unwrap());

        let ms = [2usize, 3, 4, 5, 7, 8, 16, 17, 32, 64, 65, 72, 120, 256];
        let mut st = 0xfeed_face_cafe_beefu64;
        let a_all: Vec<f32> = (0..256 * k).map(|_| rnd(&mut st, 1.5)).collect();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let mut total = 0usize;

        for &m in &ms {
            let a = &a_all[..m * k];
            let mut c_acc = vec![0f32; m * n];
            gemm(Backend::Accelerate, a, &emb_f32, &mut c_acc, (m, k, n), true);
            let want = bits32(&c_acc);

            let mut c_sme = vec![0f32; m * n];
            {
                let guard = sme_slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(bq, n, k, dst)).unwrap();
                assert_eq!(tinylm_sme::gemm_q8_panel(a, tinylm_sme::slab_as_bytes(&guard), scales, &mut c_sme, (m, k, n)), tinylm_sme::SmeStatus::Ok);
            }
            assert_eq!(bits32(&c_sme), want, "SME q8_panel vs Accelerate(m={m}) mismatch");
            total += m * n;

            if matches!(m, 2 | 17 | 65) {
                let mut c_dir = vec![0f32; m * n];
                assert_eq!(tinylm_sme::gemm_q8_direct(a, &raw_bytes, at, scales, &mut c_dir, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                assert_eq!(bits32(&c_dir), want, "SME q8_direct vs Accelerate(m={m}) mismatch");
                let mut c_f32 = vec![0f32; m * n];
                assert_eq!(tinylm_sme::gemm_f32_trans_b(a, &emb_f32, &mut c_f32, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                assert_eq!(bits32(&c_f32), want, "SME f32 vs Accelerate(m={m}) mismatch");
            }
        }
        println!("item_e_sme_matches_accelerate_on_shipped_model PASSED: {total} elements across m=2..=256, 0 bit diffs");
    }

    /// MEMFIRST-SPEED-1: the streaming SME product (int8 panels dequantized in the kernel) equals the pre-change path
    /// (f32 panels built in Rust) bit for bit, over the batch sizes that take each kernel branch (1, the m16 tail, the
    /// m32 body, 32 + a tail), odd and non-multiple-of-16 `k` (the kernel's 2-row unpack tail), `n` below, at and past a
    /// panel, and several 1 MiB chunks (`k = 2048` streams 512 rows per chunk, so `n = 1100` takes three).
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn memfirst_q8_panel_stream_matches_f32_panel_stream_bit_for_bit() {
        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }
        let bits = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let mut st = 0x5eed_0f_f1_57_ea_7u64;
        let mut cases = 0usize;
        let mut shapes: Vec<(usize, usize, usize)> = Vec::new();
        for &m in &[1usize, 2, 9, 16, 17, 31, 32, 33, 50] {
            for &k in &[1usize, 7, 16, 33, 256] {
                for &n in &[1usize, 63, 64, 65, 200] {
                    shapes.push((m, k, n));
                }
            }
        }
        for &m in &[1usize, 17, 33] {
            shapes.push((m, 2048, 1100));
        }
        for (m, k, n) in shapes {
            let a: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.5)).collect();
            let raw: Vec<u8> = (0..n * k).map(|_| (rnd(&mut st, 128.0) as i32).clamp(-127, 127) as i8 as u8).collect();
            let scales: Vec<f32> = (0..n).map(|_| rnd(&mut st, 0.02).abs() + 1e-4).collect();
            let c0: Vec<f32> = (0..m * n).map(|_| rnd(&mut st, 0.5)).collect();
            let mut want = c0.clone();
            assert_eq!(tinylm_sme::test_hooks::gemm_q8_direct_stream_f32_panels(&a, &raw, &scales, &mut want, (m, k, n)), tinylm_sme::SmeStatus::Ok);
            let mut got = c0.clone();
            let mut q_buf = vec![0u8; tinylm_sme::stream_chunk_rows(k) * k];
            let status = tinylm_sme::gemm_q8_direct_stream(
                &a,
                &mut q_buf,
                |row0, rows, dst| dst.copy_from_slice(&raw[row0 * k..(row0 + rows) * k]),
                &scales,
                &mut got,
                (m, k, n),
            );
            assert_eq!(status, tinylm_sme::SmeStatus::Ok);
            assert_eq!(bits(&got), bits(&want), "m={m} k={k} n={n}");
            cases += 1;
        }
        println!("memfirst_q8_panel_stream_matches_f32_panel_stream_bit_for_bit PASSED: {cases} shapes");
    }

    /// §3.6 (iii): Route A (`gemm(Backend::Accelerate, ...)` with `m == 1` padded to `2`) gives
    /// bit-identical results at `m = 1` vs row 0 of `m in {2, 8, 64}` on every shipping shape.
    #[cfg(all(test, target_vendor = "apple"))]
    #[test]
    fn item_e_route_a_m1_matches_batch() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_route_a(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let l0 = &tl.layers[0];
        let restore_mat = |m: &Matrix| -> Vec<f32> {
            match &m.w {
                Weights::F32(v) => v.clone(),
                Weights::Q8 { at, scales, .. } => {
                    let mut out = vec![0f32; m.rows * m.cols];
                    let q = tl.raw.read_vec(*at, m.rows * m.cols);
                    restore_rows(&q, scales, m.cols, &mut out);
                    out
                }
            }
        };

        let mut st = 0x1357_9bdf_2468_ace0u64;
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let shapes: [(&str, &Matrix, Option<&[f32]>, bool); 5] = [
            ("qkv", &l0.qkv_w, Some(&l0.qkv_b), false),
            ("proj", &l0.proj_w, Some(&l0.proj_b), false),
            ("fc1", &l0.fc1_w, Some(&l0.fc1_b), false),
            ("fc2", &l0.fc2_w, Some(&l0.fc2_b), false),
            ("logits", &tl.emb, None, true),
        ];

        for (name, mat, bias, trans_b) in shapes {
            let (k, n) = if trans_b { (mat.cols, mat.rows) } else { (mat.rows, mat.cols) };
            let w = restore_mat(mat);
            let a_all: Vec<f32> = (0..64 * k).map(|_| rnd(&mut st, 1.5)).collect();
            let make_c = |m: usize| -> Vec<f32> {
                match bias {
                    Some(b) => bias_rows(b, m),
                    None => vec![0f32; m * n],
                }
            };
            let mut c1 = make_c(1);
            gemm(Backend::Accelerate, &a_all[..k], &w, &mut c1, (1, k, n), trans_b);
            let want = bits32(&c1);
            for &m in &[2usize, 8, 64] {
                let mut cm = make_c(m);
                gemm(Backend::Accelerate, &a_all[..m * k], &w, &mut cm, (m, k, n), trans_b);
                assert_eq!(bits32(&cm[..n]), want, "Route A {name} m=1 vs m={m} mismatch");
            }
        }
    }

    /// §3.6 (iv): single-item `ll_many` matches 2-item batch, 9th item of a 9-item batch, and
    /// `rerank` with empty candidate + single real candidate — bit-for-bit on BOTH Route A and SME.
    #[cfg(all(test, target_vendor = "apple"))]
    #[test]
    fn item_e_ll_many_single_matches_batch_both_paths() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let path = root.join("data/lm/tinylm.sjtl");
        let pairs: [((&str, &str), (&str, &str)); 5] = [
            (("今天天氣", "真"), ("今天天氣", "針")),
            (("我去買", "菜"), ("我去買", "蔡")),
            (("", "我"), ("", "握")),
            (("這件事", "情"), ("這件事", "晴")),
            (("他是一個", "人"), ("他是一個", "仁")),
        ];

        let check_model = |label: &str, m: &TinyLm| -> Vec<u64> {
            let mut recorded = Vec::new();
            for &(single, mate) in &pairs {
                let ll1 = m.ll_many(&[single]).unwrap();
                let ll2 = m.ll_many(&[single, mate]).unwrap();
                assert_eq!(ll1[0].to_bits(), ll2[0].to_bits(), "{label}: single vs pair mismatch for {single:?}");
                recorded.push(ll1[0].to_bits());
            }
            // ("今天天氣", "真") as the 9th item (index 8, tail of BATCH=8 => m=1)
            let batch9 = [
                ("今天天氣", "針"),
                ("我去買", "菜"),
                ("我去買", "蔡"),
                ("", "我"),
                ("", "握"),
                ("這件事", "情"),
                ("這件事", "晴"),
                ("他是一個", "人"),
                ("今天天氣", "真"),
            ];
            let ll9 = m.ll_many(&batch9).unwrap();
            assert_eq!(ll9[8].to_bits(), recorded[0], "{label}: 9th-item batch tail mismatch");

            // rerank with ("", "真") vs ("", "真", "針")
            let (_, r2) = m.rerank(&[0.0, -0.5], &["", "真"], "", (0.7, f64::INFINITY, 0.0), &[], &Default::default()).unwrap();
            let (_, r3) = m.rerank(&[0.0, -0.5, -1.0], &["", "真", "針"], "", (0.7, f64::INFINITY, 0.0), &[], &Default::default()).unwrap();
            let (r2, r3) = (r2.unwrap(), r3.unwrap());
            assert_eq!(r2[0], 0.0);
            assert_eq!(r2[1].to_bits(), r3[1].to_bits(), "{label}: rerank empty+1 vs empty+2 mismatch");
            recorded.push(r2[1].to_bits());
            recorded
        };

        let ra = TinyLm::load_with_route_a(&path).unwrap();
        assert_eq!(ra.logits_backend(), LogitsBackend::RouteA);
        #[cfg_attr(not(all(target_arch = "aarch64", target_os = "macos")), allow(unused_variables))]
        let ra_bits = check_model("RouteA", &ra);
        assert!(ra.purgeable_stats().logits_route_a > 0);
        assert_eq!(ra.purgeable_stats().logits_sme, 0);

        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            if !tinylm_sme::sme_available() {
                println!("SKIPPED: no SME");
                return;
            }
            let sme = TinyLm::load_with_sme(&path).unwrap();
            assert_eq!(sme.logits_backend(), LogitsBackend::Sme);
            let sme_bits = check_model("SME", &sme);
            assert_eq!(sme_bits, ra_bits, "SME and Route A must produce identical LL bits on all §3.6(iv) cases");
            let s = sme.purgeable_stats();
            assert!(s.logits_sme > 0 && s.logits_sme_fallback == 0 && s.logits_route_a == 0, "{s:?}");
            assert_eq!(s.slab_count, 0, "{s:?}");
        }
    }

    /// §3.7 F2, F4, F8, F8a, F8b: dispatch rules, SVL!=64 injection, d8-d15 preservation,
    /// TPIDR2_EL0!=0 runtime fallback on real `TinyLm` (Q8 and F32), injected SVL error fallback,
    /// `pin()==None` SME direct-mmap fallback, and `PurgeableStats` counters.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn item_e_sme_dispatch_svl_tpidr2_and_pin_fallbacks() {
        assert_eq!(LogitsBackend::Sme.as_str(), "sme");
        assert_eq!(LogitsBackend::RouteA.as_str(), "route-a");
        assert_eq!(LogitsBackend::Plain.as_str(), "plain");

        // Verify default_logits_backend() honors `tinylm-force-route-a` feature (F9)
        let def_model = TinyLm::parse(&random_file(true)).unwrap();
        if cfg!(feature = "tinylm-force-route-a") {
            assert_eq!(def_model.logits_backend(), LogitsBackend::RouteA);
        } else if tinylm_sme::sme_available() {
            assert_eq!(def_model.logits_backend(), LogitsBackend::Sme);
        } else {
            assert_eq!(def_model.logits_backend(), LogitsBackend::RouteA);
        }

        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }

        // F2: SVL != 64 injection rejects SME dispatch
        assert!(tinylm_sme::detect_sme_support_with_svl(|| 64));
        assert!(!tinylm_sme::detect_sme_support_with_svl(|| 0));
        assert!(!tinylm_sme::detect_sme_support_with_svl(|| 32));
        assert!(!tinylm_sme::detect_sme_support_with_svl(|| 128));

        // F4 & F8b asm level checks
        tinylm_sme::test_hooks::verify_d8_d15_preserved();
        tinylm_sme::test_hooks::verify_tpidr2_nonzero_returns_error();

        let items = test_items();
        let pairs = as_pairs(&items);

        // Test both Q8 and F32 (Dequant) models on SME, Route A, TPIDR2!=0 fallback, SVL!=64 fallback, and pin()==None direct-mmap SME
        for (label, bytes) in [("Q8", random_file_as(Store::Int8)), ("F32", random_file_as(Store::Dequant))] {
            let m_sme = TinyLm::parse_with_sme(&bytes).unwrap();
            let m_ra = TinyLm::parse_with_route_a(&bytes).unwrap();
            assert_eq!(m_sme.logits_backend(), LogitsBackend::Sme);
            assert_eq!(m_ra.logits_backend(), LogitsBackend::RouteA);

            let want_sme = bits(&m_sme.ll_many(&pairs).unwrap());
            let want_ra = bits(&m_ra.ll_many(&pairs).unwrap());
            assert_eq!(want_sme, want_ra, "{label}: SME vs Route A mismatch");

            let s_sme = m_sme.purgeable_stats();
            let s_ra = m_ra.purgeable_stats();
            assert!(s_sme.logits_sme > 0 && s_sme.logits_sme_fallback == 0 && s_sme.logits_route_a == 0, "{label} {s_sme:?}");
            assert!(s_ra.logits_route_a > 0 && s_ra.logits_sme == 0 && s_ra.logits_sme_fallback == 0, "{label} {s_ra:?}");

            // Real hardware TPIDR2_EL0 != 0 on `mul_logits` directly -> asm returns 1 -> F8b heap fallback to Route A (0 bit diffs).
            // (Note: calling `ll_many` runs `hidden()` first, whose Accelerate `cblas_sgemm` on M6 uses SME and clears `TPIDR2_EL0`
            // via `___arm_tpidr2_save` before `mul_logits` is reached; direct `mul_logits` exercises live `TPIDR2_EL0 != 0` on entry.)
            let mut st_rng = 0x3141_5926_5358_9793u64;
            let a_hid: Vec<f32> = (0..2 * m_sme.d).map(|_| rnd(&mut st_rng, 1.0)).collect();
            let mut want_logits = vec![0f32; 2 * m_sme.v];
            m_ra.mul_logits(Backend::Accelerate, &a_hid, &mut want_logits, (2, m_sme.d, m_sme.v));
            let want_logits_bits: Vec<u32> = want_logits.iter().map(|x| x.to_bits()).collect();

            let fb_before = m_sme.purgeable_stats().logits_sme_fallback;
            let mut got_tpidr2_logits = vec![0f32; 2 * m_sme.v];
            tinylm_sme::test_hooks::with_tpidr2_nonzero(|| {
                m_sme.mul_logits(Backend::Accelerate, &a_hid, &mut got_tpidr2_logits, (2, m_sme.d, m_sme.v));
            });
            let got_tpidr2_bits: Vec<u32> = got_tpidr2_logits.iter().map(|x| x.to_bits()).collect();
            assert_eq!(got_tpidr2_bits, want_logits_bits, "{label}: live TPIDR2!=0 mul_logits fallback mismatch");
            let fb_after = m_sme.purgeable_stats().logits_sme_fallback;
            assert_eq!(fb_after, fb_before + 1, "{label}: expected logits_sme_fallback increment on live TPIDR2!=0");

            // Injected TPIDR2!=0 (1) and SVL!=64 (2) through full `ll_many` -> F2/F8b fallback (0 bit diffs)
            for (err_code, err_name) in [(1u8, "TPIDR2!=0"), (2u8, "SVL!=64")] {
                let prev = m_sme.purgeable_stats().logits_sme_fallback;
                m_sme.inject_sme_error.store(err_code, std::sync::atomic::Ordering::Relaxed);
                let got_fb = bits(&m_sme.ll_many(&pairs).unwrap());
                m_sme.inject_sme_error.store(0, std::sync::atomic::Ordering::Relaxed);
                assert_eq!(got_fb, want_sme, "{label}: injected {err_name} ll_many fallback mismatch");
                assert!(m_sme.purgeable_stats().logits_sme_fallback > prev, "{label}: expected logits_sme_fallback increment on {err_name}");
            }

            // Mode A: SME always streams via `gemm_q8_direct_stream` with 0 per-matrix slabs.
            if label == "Q8" {
                assert_eq!(m_sme.purgeable_stats().slab_count, 0);
            }
        }
    }

    /// Shared test-only Darwin signal support (§3.8(d)): ONE process-wide `SIGNAL_TEST_LOCK`
    /// serializes every test that installs a `SIGUSR1` handler or uses the thread-local
    /// `disable_for_current_thread()` switch so parallel `cargo test` never races on `sigaction`.
    #[cfg(target_vendor = "apple")]
    mod sig_test {
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
        use std::sync::Mutex;

        pub(super) const MIN_DELIVERED: usize = 50;
        pub(super) const DARWIN_SIG_BLOCK: i32 = 1;
        pub(super) const DARWIN_SIG_UNBLOCK: i32 = 2;
        pub(super) const DARWIN_SIG_SETMASK: i32 = 3;
        pub(super) const DARWIN_SIGUSR1: i32 = 30;
        pub(super) const DARWIN_SA_RESTART: i32 = 0x0002;

        pub(super) static SIGNAL_TEST_LOCK: Mutex<()> = Mutex::new(());
        pub(super) static SIGUSR1_COUNT: AtomicUsize = AtomicUsize::new(0);
        pub(super) static SIMD_FP_SINK: AtomicU32 = AtomicU32::new(0);

        #[repr(C)]
        #[derive(Clone, Copy)]
        pub(super) struct SigAction {
            pub(super) sa_handler: usize,
            pub(super) sa_mask: u32,
            pub(super) sa_flags: i32,
        }

        extern "C" {
            pub(super) fn sigaction(sig: i32, act: *const SigAction, oact: *mut SigAction) -> i32;
            pub(super) fn pthread_sigmask(how: i32, set: *const u32, oset: *mut u32) -> i32;
            pub(super) fn sigpending(set: *mut u32) -> i32;
            pub(super) fn pthread_self() -> usize;
            pub(super) fn pthread_kill(thread: usize, sig: i32) -> i32;
        }

        pub(super) extern "C" fn sigusr1_simd_fp_handler(_sig: i32) {
            // Async-signal-safe SIMD (NEON on aarch64, SSE2 on x86_64) + scalar FP arithmetic.
            let a = [1.25f32, -2.5, 3.75, 0.5];
            let b = [0.75f32, 4.0, -1.5, 2.0];
            #[cfg(target_arch = "aarch64")]
            // SAFETY: NEON is baseline on aarch64; `a` and `b` are 4-element arrays.
            let lane0 = unsafe {
                use std::arch::aarch64::*;
                let va = vld1q_f32(a.as_ptr());
                let vb = vld1q_f32(b.as_ptr());
                let vc = vaddq_f32(vmulq_f32(va, vb), va);
                vgetq_lane_f32::<0>(vc)
            };
            #[cfg(target_arch = "x86_64")]
            // SAFETY: SSE2 is baseline on x86_64; `a` and `b` are 4-element arrays.
            let lane0 = unsafe {
                use std::arch::x86_64::*;
                let va = _mm_loadu_ps(a.as_ptr());
                let vb = _mm_loadu_ps(b.as_ptr());
                let vc = _mm_add_ps(_mm_mul_ps(va, vb), va);
                _mm_cvtss_f32(vc)
            };
            #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
            let lane0 = a[0].mul_add(b[0], a[0]);

            let scalar = lane0.mul_add(1.5, 0.25);
            SIMD_FP_SINK.store(scalar.to_bits(), Ordering::Relaxed);
            SIGUSR1_COUNT.fetch_add(1, Ordering::Relaxed);
        }

        pub(super) struct SigActionGuard {
            sig: i32,
            old: SigAction,
        }

        impl Drop for SigActionGuard {
            fn drop(&mut self) {
                // SAFETY: restores the prior disposition saved by `install_sigusr1_handler`.
                unsafe { sigaction(self.sig, &self.old, std::ptr::null_mut()) };
            }
        }

        pub(super) fn install_sigusr1_handler(handler: extern "C" fn(i32)) -> SigActionGuard {
            SIGUSR1_COUNT.store(0, Ordering::SeqCst);
            SIMD_FP_SINK.store(0, Ordering::SeqCst);
            let new_act = SigAction {
                sa_handler: handler as *const () as usize,
                sa_mask: 0,
                sa_flags: DARWIN_SA_RESTART,
            };
            let mut old_act = SigAction { sa_handler: 0, sa_mask: 0, sa_flags: 0 };
            // SAFETY: `new_act` and `old_act` match Darwin `struct sigaction`; restored in `Drop`.
            assert_eq!(
                unsafe { sigaction(DARWIN_SIGUSR1, &new_act, &mut old_act) },
                0,
                "sigaction(SIGUSR1) install failed"
            );
            SigActionGuard { sig: DARWIN_SIGUSR1, old: old_act }
        }

        pub(super) struct ThreadMaskRestoreGuard {
            old: u32,
        }

        impl ThreadMaskRestoreGuard {
            pub(super) fn save_current() -> Self {
                let mut old = 0u32;
                // SAFETY: `DARWIN_SIG_BLOCK` with null `set` queries the current thread mask.
                assert_eq!(unsafe { pthread_sigmask(DARWIN_SIG_BLOCK, std::ptr::null(), &mut old) }, 0);
                Self { old }
            }
        }

        impl Drop for ThreadMaskRestoreGuard {
            fn drop(&mut self) {
                // SAFETY: restores the saved thread mask via `SIG_SETMASK`.
                unsafe { pthread_sigmask(DARWIN_SIG_SETMASK, &self.old, std::ptr::null_mut()) };
            }
        }

        pub(super) struct StressResult {
            pub(super) sent: usize,
            pub(super) handled: usize,
            pub(super) iters: usize,
            pub(super) first_error: Option<String>,
        }

        /// Runs `step(iter)` repeatedly on a scoped worker thread while the caller thread delivers
        /// `SIGUSR1` via `pthread_kill` to that worker thread ONLY.
        /// Caller must hold `SIGNAL_TEST_LOCK` and have installed `sigusr1_simd_fp_handler`.
        pub(super) fn run_worker_sigusr1_stress<F>(disable_mask_on_worker: bool, mut step: F) -> StressResult
        where
            F: FnMut(usize) -> Result<(), String> + Send,
        {
            let stop_worker = AtomicBool::new(false);
            let worker_failed = AtomicBool::new(false);
            let iters_done = AtomicUsize::new(0);
            let (stop_ref, failed_ref, iters_ref) = (&stop_worker, &worker_failed, &iters_done);
            let (tid_tx, tid_rx) = std::sync::mpsc::channel::<usize>();

            let (sent, (iters, first_error)) = std::thread::scope(|sc| {
                let worker = sc.spawn(move || {
                    // Ensure SIGUSR1 is unblocked on this fresh worker thread regardless of parent mask.
                    let u1 = 1u32 << (DARWIN_SIGUSR1 as u32 - 1);
                    // SAFETY: unblocks SIGUSR1 on this scoped worker thread only.
                    assert_eq!(unsafe { pthread_sigmask(DARWIN_SIG_UNBLOCK, &u1, std::ptr::null_mut()) }, 0);

                    let _disable_guard = disable_mask_on_worker.then(super::super::sigmask::disable_for_current_thread);

                    // SAFETY: returns this live scoped worker thread's opaque pthread_t.
                    let tid = unsafe { pthread_self() };
                    tid_tx.send(tid).unwrap();

                    let mut count = 0usize;
                    let mut err_out: Option<String> = None;
                    while !stop_ref.load(Ordering::Acquire) {
                        if let Err(msg) = step(count) {
                            err_out = Some(msg);
                            failed_ref.store(true, Ordering::Release);
                            // Keep thread alive until sender stops calling `pthread_kill(tid, ...)`.
                            while !stop_ref.load(Ordering::Acquire) {
                                std::thread::yield_now();
                            }
                            break;
                        }
                        count += 1;
                        iters_ref.store(count, Ordering::Release);
                    }
                    (count, err_out)
                });

                let worker_tid = tid_rx.recv().unwrap();
                let mut sent = 0usize;
                let max_sends = 2000usize;
                while sent < max_sends && !worker_failed.load(Ordering::Acquire) {
                    // SAFETY: `worker_tid` stays alive until `stop_worker` is stored true below.
                    let rc = unsafe { pthread_kill(worker_tid, DARWIN_SIGUSR1) };
                    assert_eq!(rc, 0, "pthread_kill(worker_tid, SIGUSR1) failed with {rc}");
                    sent += 1;
                    std::thread::sleep(std::time::Duration::from_micros(150));
                    if sent >= 300 && SIGUSR1_COUNT.load(Ordering::Acquire) >= 100 && iters_done.load(Ordering::Acquire) >= 20 {
                        break;
                    }
                }
                stop_worker.store(true, Ordering::Release);
                let worker_out = worker.join().unwrap();
                (sent, worker_out)
            });

            let handled = SIGUSR1_COUNT.load(Ordering::SeqCst);
            StressResult { sent, handled, iters, first_error }
        }
    }

    /// §3.8 (a): deterministic Apple signal-mask test (runs on ALL Apple targets including non-SME
    /// CI runners; NEVER prints `SKIPPED`). Uses literal Darwin signal numbers directly rather than
    /// importing implementation constants.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_sigmask_deterministic() {
        use std::sync::atomic::Ordering;

        let _sig_lock = sig_test::SIGNAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Install handler BEFORE saving mask so LIFO drop restores the mask first (draining any
        // pending SIGUSR1 onto the counting handler) before restoring SIG_DFL.
        let _sig_guard = sig_test::install_sigusr1_handler(sig_test::sigusr1_simd_fp_handler);
        let _mask_restore = sig_test::ThreadMaskRestoreGuard::save_current();

        // Literal Darwin `<sys/signal.h>` constants (NOT imported from `mod sigmask`):
        let sig_block: i32 = 1;
        let sig_unblock: i32 = 2;
        let bit = |sig: u32| -> u32 { 1u32 << (sig - 1) };
        let sigusr1_bit = bit(30);
        let sigusr2_bit = bit(31);
        let sync_signals: [(&str, u32); 7] = [
            ("SIGILL", 4),
            ("SIGTRAP", 5),
            ("SIGEMT", 7),
            ("SIGFPE", 8),
            ("SIGBUS", 10),
            ("SIGSEGV", 11),
            ("SIGSYS", 12),
        ];

        let query_mask = || -> u32 {
            let mut cur = 0u32;
            // SAFETY: `sig_block` (1) with null `set` queries the current thread's signal mask.
            assert_eq!(unsafe { sig_test::pthread_sigmask(sig_block, std::ptr::null(), &mut cur) }, 0);
            cur
        };

        // Start from a clean baseline with SIGUSR1 (30) and SIGUSR2 (31) unblocked on this thread.
        let both = sigusr1_bit | sigusr2_bit;
        // SAFETY: unblocks SIGUSR1/SIGUSR2 on this test thread; `_mask_restore` restores original mask on Drop.
        assert_eq!(unsafe { sig_test::pthread_sigmask(sig_unblock, &both, std::ptr::null_mut()) }, 0);
        assert_eq!(query_mask() & both, 0, "baseline mask should have SIGUSR1 & SIGUSR2 unblocked");

        // 1. Inspect active mask inside `with_signals_blocked` + double `pthread_kill(self, 30)` coalescing.
        let (mask_inside, pending_inside, count_inside) = with_signals_blocked(|| {
            let cur = query_mask();
            // SAFETY: delivers SIGUSR1 (30) twice to the calling thread while blocked.
            let self_tid = unsafe { sig_test::pthread_self() };
            assert_eq!(unsafe { sig_test::pthread_kill(self_tid, 30) }, 0);
            assert_eq!(unsafe { sig_test::pthread_kill(self_tid, 30) }, 0);
            let mut pending = 0u32;
            // SAFETY: reads calling thread's pending signal bitmask.
            assert_eq!(unsafe { sig_test::sigpending(&mut pending) }, 0);
            let cnt = sig_test::SIGUSR1_COUNT.load(Ordering::SeqCst);
            (cur, pending, cnt)
        });

        assert_ne!(mask_inside & sigusr1_bit, 0, "SIGUSR1 (30) must be blocked inside with_signals_blocked");
        for (name, sig) in sync_signals {
            assert_eq!(
                mask_inside & bit(sig),
                0,
                "synchronous signal {name} ({sig}) must NOT be blocked inside with_signals_blocked"
            );
        }
        assert_eq!(count_inside, 0, "SIGUSR1 handler must not fire while blocked");
        assert_ne!(pending_inside & sigusr1_bit, 0, "SIGUSR1 (30) must appear in sigpending while blocked");

        // After return, coalesced pending SIGUSR1 must have been delivered exactly once and unblocked.
        assert_eq!(sig_test::SIGUSR1_COUNT.load(Ordering::SeqCst), 1, "two blocked SIGUSR1s must coalesce to 1 delivery");
        let mut pending_after = 0u32;
        // SAFETY: reads calling thread's pending signal bitmask.
        assert_eq!(unsafe { sig_test::sigpending(&mut pending_after) }, 0);
        assert_eq!(pending_after & sigusr1_bit, 0, "SIGUSR1 must no longer be pending after unmask");
        assert_eq!(query_mask() & sigusr1_bit, 0, "SIGUSR1 must be unblocked after with_signals_blocked returns");

        // 2. Pre-block SIGUSR2 (31) (simulating GCD workqueue thread mask): must remain blocked after return
        //    (proves `SIG_SETMASK`, catching any `SIG_UNBLOCK` mutation).
        // SAFETY: blocks SIGUSR2 (31) on this test thread; restored by `_mask_restore`.
        assert_eq!(unsafe { sig_test::pthread_sigmask(sig_block, &sigusr2_bit, std::ptr::null_mut()) }, 0);
        assert_ne!(query_mask() & sigusr2_bit, 0);

        with_signals_blocked(|| {
            let cur = query_mask();
            assert_ne!(cur & sigusr1_bit, 0);
            assert_ne!(cur & sigusr2_bit, 0);
        });
        let mask_after_u2 = query_mask();
        assert_ne!(mask_after_u2 & sigusr2_bit, 0, "pre-blocked SIGUSR2 (31) must stay blocked (SIG_SETMASK, not SIG_UNBLOCK)");
        assert_eq!(mask_after_u2 & sigusr1_bit, 0, "SIGUSR1 (30) must be unblocked again");

        // 3. Nested `with_signals_blocked` restores LIFO (inner drop does not unmask outer).
        let mask_between = with_signals_blocked(|| {
            with_signals_blocked(|| {});
            query_mask()
        });
        assert_ne!(mask_between & sigusr1_bit, 0, "inner Drop must keep outer's SIGUSR1 block active");
        let mask_after_nest = query_mask();
        assert_eq!(mask_after_nest & sigusr1_bit, 0, "outer Drop must unblock SIGUSR1");
        assert_ne!(mask_after_nest & sigusr2_bit, 0, "outer Drop must preserve pre-blocked SIGUSR2");

        // 4. Panic unwind inside `with_signals_blocked` still restores the mask via Drop.
        let before_panic_cnt = sig_test::SIGUSR1_COUNT.load(Ordering::SeqCst);
        let unwind_res = std::panic::catch_unwind(|| {
            with_signals_blocked(|| -> () {
                // SAFETY: sends SIGUSR1 to self while blocked right before unwinding.
                let self_tid = unsafe { sig_test::pthread_self() };
                assert_eq!(unsafe { sig_test::pthread_kill(self_tid, 30) }, 0);
                panic!("intentional unwind inside with_signals_blocked");
            });
        });
        assert!(unwind_res.is_err(), "closure panic must propagate to catch_unwind");
        let mask_after_panic = query_mask();
        assert_eq!(mask_after_panic & sigusr1_bit, 0, "SIGUSR1 must be unblocked after panic unwind");
        assert_ne!(mask_after_panic & sigusr2_bit, 0, "pre-blocked SIGUSR2 must remain blocked after panic unwind");
        assert_eq!(
            sig_test::SIGUSR1_COUNT.load(Ordering::SeqCst),
            before_panic_cnt + 1,
            "pending SIGUSR1 must be delivered upon unwind restore"
        );

        // 5. §3.8 (rev 6): direct wrapper assertions on `with_blas_single_threaded` across both
        //    starting states (`MULTI=0` and `SINGLE=1`), normal return, nested LIFO, and panic unwind.
        #[link(name = "Accelerate", kind = "framework")]
        extern "C" {
            fn BLASGetThreading() -> u32;
            fn BLASSetThreading(threading: u32) -> i32;
        }
        struct BlasThreadRestore(u32);
        impl Drop for BlasThreadRestore {
            fn drop(&mut self) {
                // SAFETY: restores the calling thread's original BLAS threading setting.
                unsafe { BLASSetThreading(self.0) };
            }
        }
        // SAFETY: reads the calling thread's TLS BLAS threading setting.
        let orig_blas = unsafe { BLASGetThreading() };
        let _blas_restore = BlasThreadRestore(orig_blas);

        for (label, initial) in [("MULTI", 0u32), ("SINGLE", 1u32)] {
            // SAFETY: sets calling thread's TLS BLAS threading (must return 0 on supported Apple OS).
            assert_eq!(
                unsafe { BLASSetThreading(initial) },
                0,
                "BLASSetThreading({label}={initial}) must return 0"
            );
            assert_eq!(unsafe { BLASGetThreading() }, initial);

            // Normal return (including nested inside `with_signals_blocked` as used in `gemm`)
            let inside = with_signals_blocked(|| with_blas_single_threaded(|| unsafe { BLASGetThreading() }));
            assert_eq!(inside, 1, "{label}: inside with_blas_single_threaded must be SINGLE (1)");
            assert_eq!(
                unsafe { BLASGetThreading() },
                initial,
                "{label}: normal return must restore prior BLAS threading ({initial})"
            );

            // Nested `with_blas_single_threaded` LIFO restore
            let mid = with_blas_single_threaded(|| {
                with_blas_single_threaded(|| {});
                // SAFETY: reads calling thread's TLS BLAS threading inside outer guard.
                unsafe { BLASGetThreading() }
            });
            assert_eq!(mid, 1, "{label}: inner Drop must preserve outer SINGLE (1)");
            assert_eq!(
                unsafe { BLASGetThreading() },
                initial,
                "{label}: outer Drop must restore prior BLAS threading ({initial})"
            );

            // Panic unwind inside `with_blas_single_threaded`
            let blas_unwind = std::panic::catch_unwind(|| {
                with_blas_single_threaded(|| -> () {
                    // SAFETY: reads calling thread's TLS BLAS threading right before unwinding.
                    assert_eq!(unsafe { BLASGetThreading() }, 1);
                    panic!("intentional unwind inside with_blas_single_threaded ({label})");
                });
            });
            assert!(blas_unwind.is_err());
            assert_eq!(
                unsafe { BLASGetThreading() },
                initial,
                "{label}: panic unwind must restore prior BLAS threading ({initial})"
            );
        }

        println!(
            "§3.8(a) deterministic sigmask + BLAS-single test PASSED: mask_inside=0x{mask_inside:08x}, coalesced=1, SIGUSR2 preserved, LIFO nested & unwind restore OK, orig_blas={orig_blas}"
        );
    }

    /// §3.8 (b): verifies `with_signals_blocked` wraps EVERY required lowest-level foreign call:
    /// `gemm(Accelerate, m=1)`, `gemm(Accelerate, m>=2)`, `tanh_into(Accelerate)`, `exp_into(Accelerate)`,
    /// and (on SME macOS) every SME compute entry (`q8_m1`, `q8_small_m`, `panel_fmopa` Q8, `q8_direct`,
    /// `f32_trans_b`), while `rdsvl_bytes` is NOT wrapped.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_sigmask_covers_all_call_sites() {
        let mut st = 0x1357_9bdf_2468_ace0u64;
        let k = 8usize;
        let n = 70usize; // > 64 so panel loops execute 2 panels

        let a2: Vec<f32> = (0..2 * k).map(|_| rnd(&mut st, 1.0)).collect();
        let b_nt: Vec<f32> = (0..k * n).map(|_| rnd(&mut st, 1.0)).collect();
        let b_tb: Vec<f32> = (0..n * k).map(|_| rnd(&mut st, 1.0)).collect();

        // 1. gemm(Accelerate, m=1, trans_b=false) & (m=1, trans_b=true)
        let mut c1 = vec![0f32; n];
        let before = sigmask::call_count();
        gemm(Backend::Accelerate, &a2[..k], &b_nt, &mut c1, (1, k, n), false);
        assert_eq!(sigmask::call_count() - before, 1, "gemm(Accelerate, m=1, NT) must enter with_signals_blocked");

        let before = sigmask::call_count();
        gemm(Backend::Accelerate, &a2[..k], &b_tb, &mut c1, (1, k, n), true);
        assert_eq!(sigmask::call_count() - before, 1, "gemm(Accelerate, m=1, TB) must enter with_signals_blocked");

        // 2. gemm(Accelerate, m=2, trans_b=false) & (m=2, trans_b=true)
        let mut c2 = vec![0f32; 2 * n];
        let before = sigmask::call_count();
        gemm(Backend::Accelerate, &a2, &b_nt, &mut c2, (2, k, n), false);
        assert_eq!(sigmask::call_count() - before, 1, "gemm(Accelerate, m=2, NT) must enter with_signals_blocked");

        let before = sigmask::call_count();
        gemm(Backend::Accelerate, &a2, &b_tb, &mut c2, (2, k, n), true);
        assert_eq!(sigmask::call_count() - before, 1, "gemm(Accelerate, m=2, TB) must enter with_signals_blocked");

        // 3. tanh_into(Accelerate) & exp_into(Accelerate)
        let x: Vec<f32> = (0..64).map(|_| rnd(&mut st, 1.0)).collect();
        let mut y = vec![0f32; 64];
        let before = sigmask::call_count();
        tanh_into(Backend::Accelerate, &x, &mut y);
        assert_eq!(sigmask::call_count() - before, 1, "tanh_into(Accelerate) must enter with_signals_blocked");

        let before = sigmask::call_count();
        exp_into(Backend::Accelerate, &x, &mut y);
        assert_eq!(sigmask::call_count() - before, 1, "exp_into(Accelerate) must enter with_signals_blocked");

        // 4. All 5 SME compute entries (and verify rdsvl is NOT wrapped)
        #[cfg_attr(not(all(target_arch = "aarch64", target_os = "macos")), allow(unused_mut))]
        let mut sme_checked = 0usize;
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            let q: Vec<u8> = (0..n * k).map(|i| ((i as i32 * 37) % 251 - 125) as i8 as u8).collect();
            let scales: Vec<f32> = (0..n).map(|_| 0.05 + rnd(&mut st, 0.02).abs()).collect();
            let slab = purgeable::PurgeableSlab::new(tinylm_sme::panel_slab_f32_len(n, k).unwrap());
            let guard = slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(&q, n, k, dst)).unwrap();
            let panel = tinylm_sme::slab_as_bytes(&guard);

            // gemm_q8_panel: m=1 (shanjie_sme_q8_m1), m=4 (shanjie_sme_q8_small_m), m=32 (shanjie_sme_panel_fmopa)
            for (label, m) in [("q8_panel m=1", 1usize), ("q8_panel m=4", 4), ("q8_panel m=32", 32)] {
                let a_m: Vec<f32> = (0..m * k).map(|_| rnd(&mut st, 1.0)).collect();
                let mut c_m = vec![0f32; m * n];
                let before = sigmask::call_count();
                assert_eq!(tinylm_sme::gemm_q8_panel(&a_m, panel, &scales, &mut c_m, (m, k, n)), tinylm_sme::SmeStatus::Ok);
                assert_eq!(sigmask::call_count() - before, 1, "{label} must enter with_signals_blocked");
                sme_checked += 1;
            }
            drop(guard);

            // gemm_q8_direct: 2 panels (n=70) -> 2 calls
            let a_d: Vec<f32> = (0..4 * k).map(|_| rnd(&mut st, 1.0)).collect();
            let mut c_d = vec![0f32; 4 * n];
            let before = sigmask::call_count();
            assert_eq!(tinylm_sme::gemm_q8_direct(&a_d, &q, 0, &scales, &mut c_d, (4, k, n)), tinylm_sme::SmeStatus::Ok);
            assert_eq!(sigmask::call_count() - before, 2, "gemm_q8_direct must wrap each panel asm call");
            sme_checked += 1;

            // gemm_f32_trans_b: 2 panels (n=70) -> 2 calls
            let mut c_f = vec![0f32; 4 * n];
            let before = sigmask::call_count();
            assert_eq!(tinylm_sme::gemm_f32_trans_b(&a_d, &b_tb, &mut c_f, (4, k, n)), tinylm_sme::SmeStatus::Ok);
            assert_eq!(sigmask::call_count() - before, 2, "gemm_f32_trans_b must wrap each panel asm call");
            sme_checked += 1;

            // rdsvl_bytes must NOT enter with_signals_blocked (does not enter streaming mode)
            let before = sigmask::call_count();
            assert_eq!(tinylm_sme::rdsvl_bytes(), Some(64));
            assert_eq!(sigmask::call_count() - before, 0, "rdsvl_bytes must NOT wrap with_signals_blocked");
        }
        println!("§3.8(b) call-site coverage PASSED: accelerate_sites=6, sme_entries={sme_checked}");
    }

    /// §3.8 (c-1): random `SIGUSR1` + NEON/FP handler stress on our SME kernel using shipped
    /// `tinylm.sjtl` `emb` (`m in {1, 8, 65}`). Asserts >= 50 deliveries, 0 `SIGILL`, 0 bit diffs.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn item_e_sigmask_random_sme() {
        use std::sync::atomic::Ordering;

        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }
        let _sig_lock = sig_test::SIGNAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _sig_guard = sig_test::install_sigusr1_handler(sig_test::sigusr1_simd_fp_handler);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_sme(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let (k, n) = (tl.d, tl.v);
        let raw_bytes = tl.raw.read_all_for_test();
        let (bq, scales) = match &tl.emb.w {
            Weights::Q8 { at, scales, .. } => (&raw_bytes[*at..*at + n * k], scales.as_slice()),
            Weights::F32(_) => panic!("expected Q8 emb"),
        };
        let slab = purgeable::PurgeableSlab::new(tinylm_sme::panel_slab_f32_len(n, k).unwrap());
        let mut st = 0xabcd_ef01_2345_6789u64;
        let a_all: Vec<f32> = (0..65 * k).map(|_| rnd(&mut st, 1.5)).collect();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        let mut refs: Vec<(usize, Vec<u32>)> = Vec::new();
        for &m in &[1usize, 8, 65] {
            let mut c = vec![0f32; m * n];
            let guard = slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(bq, n, k, dst)).unwrap();
            assert_eq!(
                tinylm_sme::gemm_q8_panel(&a_all[..m * k], tinylm_sme::slab_as_bytes(&guard), scales, &mut c, (m, k, n)),
                tinylm_sme::SmeStatus::Ok
            );
            refs.push((m, bits32(&c)));
        }

        let mut c_buf = vec![0f32; 65 * n];
        let res = sig_test::run_worker_sigusr1_stress(false, |iter| {
            let (m, want) = &refs[iter % refs.len()];
            let c_slice = &mut c_buf[..m * n];
            c_slice.fill(0.0);
            let guard = slab.pin(|dst| tinylm_sme::pack_q8_panel_into_slab(bq, n, k, dst)).unwrap();
            let status = tinylm_sme::gemm_q8_panel(&a_all[..m * k], tinylm_sme::slab_as_bytes(&guard), scales, c_slice, (*m, k, n));
            drop(guard);
            if status != tinylm_sme::SmeStatus::Ok {
                return Err(format!("SME returned {status:?} at iter {iter} (m={m})"));
            }
            if bits32(c_slice) != *want {
                return Err(format!("SME bit corruption under SIGUSR1 at iter {iter} (m={m})"));
            }
            Ok(())
        });

        assert!(res.first_error.is_none(), "{}", res.first_error.unwrap());
        assert!(
            res.handled >= sig_test::MIN_DELIVERED,
            "SME SIGUSR1 deliveries {} < MIN_DELIVERED ({})",
            res.handled,
            sig_test::MIN_DELIVERED
        );
        assert!(res.iters >= 20, "expected >= 20 SME iterations, got {}", res.iters);
        assert_ne!(sig_test::SIMD_FP_SINK.load(Ordering::Relaxed), 0);
        println!(
            "§3.8(c-1) SME SIGUSR1+NEON/FP PASSED: sent={}, handled={}, iters={}, 0 bit diffs, 0 SIGILL",
            res.sent, res.handled, res.iters
        );
    }

    /// §3.8 (c-2): random `SIGUSR1` + SIMD/FP handler stress on Accelerate `gemm` using shipped
    /// `tinylm.sjtl` `emb` (`m=65` and `m=1` Route A). Asserts >= 50 deliveries, 0 bit diffs.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_sigmask_random_accelerate_gemm() {
        use std::sync::atomic::Ordering;

        let _sig_lock = sig_test::SIGNAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _sig_guard = sig_test::install_sigusr1_handler(sig_test::sigusr1_simd_fp_handler);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_route_a(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let (k, n) = (tl.d, tl.v);
        let mut emb_f32 = vec![0f32; n * k];
        match &tl.emb.w {
            Weights::Q8 { at, scales, .. } => {
                let q = tl.raw.read_vec(*at, n * k);
                restore_rows(&q, scales, k, &mut emb_f32);
            }
            Weights::F32(v) => emb_f32.copy_from_slice(v),
        }

        let mut st = 0x2468_ace0_1357_9bdfu64;
        let a_all: Vec<f32> = (0..65 * k).map(|_| rnd(&mut st, 1.5)).collect();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        let mut refs: Vec<(usize, Vec<u32>)> = Vec::new();
        for &m in &[65usize, 1] {
            let mut c = vec![0f32; m * n];
            gemm(Backend::Accelerate, &a_all[..m * k], &emb_f32, &mut c, (m, k, n), true);
            refs.push((m, bits32(&c)));
        }

        let mut c_buf = vec![0f32; 65 * n];
        let res = sig_test::run_worker_sigusr1_stress(false, |iter| {
            let (m, want) = &refs[iter % refs.len()];
            let c_slice = &mut c_buf[..m * n];
            c_slice.fill(0.0);
            gemm(Backend::Accelerate, &a_all[..m * k], &emb_f32, c_slice, (*m, k, n), true);
            if bits32(c_slice) != *want {
                return Err(format!("Accelerate gemm bit corruption under SIGUSR1 at iter {iter} (m={m})"));
            }
            Ok(())
        });

        assert!(res.first_error.is_none(), "{}", res.first_error.unwrap());
        assert!(
            res.handled >= sig_test::MIN_DELIVERED,
            "Accelerate gemm SIGUSR1 deliveries {} < MIN_DELIVERED ({})",
            res.handled,
            sig_test::MIN_DELIVERED
        );
        assert!(res.iters >= 20, "expected >= 20 Accelerate gemm iterations, got {}", res.iters);
        assert_ne!(sig_test::SIMD_FP_SINK.load(Ordering::Relaxed), 0);
        println!(
            "§3.8(c-2) Accelerate gemm SIGUSR1+SIMD/FP PASSED: sent={}, handled={}, iters={}, 0 bit diffs",
            res.sent, res.handled, res.iters
        );
    }

    /// §3.8 (c-3): random `SIGUSR1` + SIMD/FP handler stress on vForce `vvtanhf` (`65 * 2048`)
    /// and `vvexpf` (`65 * 10378`). Asserts >= 50 deliveries, 0 bit diffs.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_sigmask_random_vforce() {
        use std::sync::atomic::Ordering;

        let _sig_lock = sig_test::SIGNAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _sig_guard = sig_test::install_sigusr1_handler(sig_test::sigusr1_simd_fp_handler);

        let n_tanh = 65 * 2048;
        let n_exp = 65 * 10378;
        let mut st = 0xfeed_face_cafe_babeu64;
        let x_tanh: Vec<f32> = (0..n_tanh).map(|_| rnd(&mut st, 3.0)).collect();
        let x_exp: Vec<f32> = (0..n_exp).map(|_| -rnd(&mut st, 6.0).abs()).collect();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        let mut y_tanh_ref = vec![0f32; n_tanh];
        let mut y_exp_ref = vec![0f32; n_exp];
        tanh_into(Backend::Accelerate, &x_tanh, &mut y_tanh_ref);
        exp_into(Backend::Accelerate, &x_exp, &mut y_exp_ref);
        let want_tanh = bits32(&y_tanh_ref);
        let want_exp = bits32(&y_exp_ref);

        let mut y_tanh = vec![0f32; n_tanh];
        let mut y_exp = vec![0f32; n_exp];
        let res = sig_test::run_worker_sigusr1_stress(false, |iter| {
            tanh_into(Backend::Accelerate, &x_tanh, &mut y_tanh);
            if bits32(&y_tanh) != want_tanh {
                return Err(format!("vForce vvtanhf bit corruption under SIGUSR1 at iter {iter}"));
            }
            exp_into(Backend::Accelerate, &x_exp, &mut y_exp);
            if bits32(&y_exp) != want_exp {
                return Err(format!("vForce vvexpf bit corruption under SIGUSR1 at iter {iter}"));
            }
            Ok(())
        });

        assert!(res.first_error.is_none(), "{}", res.first_error.unwrap());
        assert!(
            res.handled >= sig_test::MIN_DELIVERED,
            "vForce SIGUSR1 deliveries {} < MIN_DELIVERED ({})",
            res.handled,
            sig_test::MIN_DELIVERED
        );
        assert!(res.iters >= 20, "expected >= 20 vForce iterations, got {}", res.iters);
        assert_ne!(sig_test::SIMD_FP_SINK.load(Ordering::Relaxed), 0);
        println!(
            "§3.8(c-3) vForce SIGUSR1+SIMD/FP PASSED: sent={}, handled={}, iters={}, 0 bit diffs",
            res.sent, res.handled, res.iters
        );
    }

    /// §3.8 (c) vForce unmasked baseline: disables signal masking ONLY on the worker thread via
    /// the `#[cfg(test)]` thread-local switch, runs `vvtanhf` (`65 * 2048`) and `vvexpf`
    /// (`65 * 10378`) under >= 50 delivered `SIGUSR1`s, and records whether any corruption occurs.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_sigmask_vforce_unmasked_baseline() {
        use std::sync::atomic::Ordering;

        let _sig_lock = sig_test::SIGNAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _sig_guard = sig_test::install_sigusr1_handler(sig_test::sigusr1_simd_fp_handler);

        let n_tanh = 65 * 2048;
        let n_exp = 65 * 10378;
        let mut st = 0xdead_beef_0123_4567u64;
        let x_tanh: Vec<f32> = (0..n_tanh).map(|_| rnd(&mut st, 3.0)).collect();
        let x_exp: Vec<f32> = (0..n_exp).map(|_| -rnd(&mut st, 6.0).abs()).collect();
        let bits32 = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        // Clean reference with normal masking active on this thread
        let mut y_tanh_ref = vec![0f32; n_tanh];
        let mut y_exp_ref = vec![0f32; n_exp];
        tanh_into(Backend::Accelerate, &x_tanh, &mut y_tanh_ref);
        exp_into(Backend::Accelerate, &x_exp, &mut y_exp_ref);
        let want_tanh = bits32(&y_tanh_ref);
        let want_exp = bits32(&y_exp_ref);

        let mut y_tanh = vec![0f32; n_tanh];
        let mut y_exp = vec![0f32; n_exp];
        let mut corrupt_tanh = 0usize;
        let mut corrupt_exp = 0usize;
        let res = sig_test::run_worker_sigusr1_stress(true, |_iter| {
            tanh_into(Backend::Accelerate, &x_tanh, &mut y_tanh);
            if bits32(&y_tanh) != want_tanh {
                corrupt_tanh += 1;
            }
            exp_into(Backend::Accelerate, &x_exp, &mut y_exp);
            if bits32(&y_exp) != want_exp {
                corrupt_exp += 1;
            }
            Ok(())
        });

        assert!(
            res.handled >= sig_test::MIN_DELIVERED,
            "vForce unmasked baseline deliveries {} < MIN_DELIVERED ({})",
            res.handled,
            sig_test::MIN_DELIVERED
        );
        assert!(res.iters >= 20, "expected >= 20 vForce baseline iterations, got {}", res.iters);
        assert_ne!(sig_test::SIMD_FP_SINK.load(Ordering::Relaxed), 0);
        let corrupt_total = corrupt_tanh + corrupt_exp;
        if corrupt_total == 0 {
            println!(
                "vForce unmasked baseline: 0 corruptions across {} delivered SIGUSR1 (sent={}, iters={}; M6 上的 vForce 沒觀察到用 SME)",
                res.handled, res.sent, res.iters
            );
        } else {
            println!(
                "vForce unmasked baseline: {} corruptions (tanh={}, exp={}) across {} delivered SIGUSR1 (sent={}, iters={}; vForce IS affected by XNU signal truncation)",
                corrupt_total, corrupt_tanh, corrupt_exp, res.handled, res.sent, res.iters
            );
        }
    }

    /// §3.7 F6 (2): multi-thread preemption & contention test on shipped `tinylm.sjtl` with more
    /// concurrent SME scoring threads than CPU cores.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn item_e_sme_multithread_contention() {
        if !tinylm_sme::sme_available() {
            println!("SKIPPED: no SME");
            return;
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tl = TinyLm::load_with_sme(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let pairs = [
            ("今天天氣", "真"),
            ("今天天氣", "針"),
            ("我去買", "菜"),
            ("我去買", "蔡"),
            ("", "我"),
            ("", "握"),
            ("這件事", "情"),
            ("這件事", "晴"),
            ("他是一個", "人"), // 9th item => m=1 tail batch
        ];
        let want = bits(&tl.ll_many(&pairs).unwrap());
        let cores = std::thread::available_parallelism().map_or(8, |n| n.get());
        let n_threads = (cores * 2).max(16);
        let rounds = 6usize;

        let (tl_ref, want_ref, pairs_ref) = (&tl, &want, &pairs);
        std::thread::scope(|sc| {
            let handles: Vec<_> = (0..n_threads)
                .map(|tid| {
                    sc.spawn(move || {
                        for r in 0..rounds {
                            let got = bits(&tl_ref.ll_many(pairs_ref).unwrap());
                            assert_eq!(got, *want_ref, "MT SME mismatch on thread {tid} round {r}");
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });

        let s = tl.purgeable_stats();
        assert_eq!(s.slab_count, 0, "{s:?}");
        assert!(s.logits_sme >= (1 + n_threads * rounds) * 2, "{s:?}");
        assert_eq!(s.logits_sme_fallback, 0, "{s:?}");
        assert_eq!(s.logits_route_a, 0, "{s:?}");
        println!(
            "F6(2) MT SME contention test PASSED: cores={cores}, threads={n_threads}, rounds={rounds}, logits_sme={}, 0 bit diffs",
            s.logits_sme
        );
    }

    /// §3.8 (g): `gemm`-level BLAS single-threaded guard verification (runs on ALL Apple targets
    /// under default features, NO SME gate). Uses a `#[cfg(test)]` hook placed immediately before
    /// `cblas_sgemm` inside the innermost `with_blas_single_threaded` closure on both `m == 1`
    /// (padded Route A) and `m >= 2` branches, across two rounds (pre-set `MULTI=0` and `SINGLE=1`).
    ///
    /// Catches all 4 rev 6.3 mutations:
    /// 1. Removing `with_blas_single_threaded` from `gemm` -> Round 1 hook records `Some(0) != Some(1)`.
    /// 2. Not restoring in Drop -> Round 1 post-call reads `1 != 0`.
    /// 3. Hardcoding restore to `MULTI (0)` -> Round 2 post-call reads `0 != 1`.
    /// 4. Moving `record_call_site_threading()` outside the guard -> Round 1 hook records `Some(0) != Some(1)`.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_blas_single_threaded_gemm_hook() {
        #[link(name = "Accelerate", kind = "framework")]
        extern "C" {
            fn BLASGetThreading() -> u32;
            fn BLASSetThreading(threading: u32) -> i32;
        }
        const MULTI: u32 = 0;
        const SINGLE: u32 = 1;

        struct Restore(u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                // SAFETY: restores the calling thread's original BLAS threading setting.
                unsafe { BLASSetThreading(self.0) };
            }
        }

        // SAFETY: queries calling thread's TLS BLAS threading setting.
        let orig = unsafe { BLASGetThreading() };
        let _restore = Restore(orig);

        let mut st = 0x55aa_1234_9876_fedcu64;
        let (k, n) = (8usize, 16usize);
        let a2: Vec<f32> = (0..2 * k).map(|_| rnd(&mut st, 1.0)).collect();
        let b_nt: Vec<f32> = (0..k * n).map(|_| rnd(&mut st, 1.0)).collect();
        let b_tb: Vec<f32> = (0..n * k).map(|_| rnd(&mut st, 1.0)).collect();

        for (round_name, initial) in [("Round1-MULTI", MULTI), ("Round2-SINGLE", SINGLE)] {
            // SAFETY: sets calling thread's TLS BLAS threading for this round (must return 0).
            assert_eq!(
                unsafe { BLASSetThreading(initial) },
                0,
                "{round_name}: BLASSetThreading({initial}) must return 0"
            );
            assert_eq!(unsafe { BLASGetThreading() }, initial);

            // m == 1 branch (padded Route A) — both trans_b=false and trans_b=true
            for (tb_name, b, trans_b) in [("NT", &b_nt, false), ("TB", &b_tb, true)] {
                let mut c1 = vec![0f32; n];
                blas_single::clear_call_site_threading();
                gemm(Backend::Accelerate, &a2[..k], b, &mut c1, (1, k, n), trans_b);
                assert_eq!(
                    blas_single::last_call_site_threading(),
                    Some(SINGLE),
                    "{round_name} gemm(m=1, {tb_name}): hook immediately before cblas_sgemm must observe SINGLE (1)"
                );
                assert_eq!(
                    unsafe { BLASGetThreading() },
                    initial,
                    "{round_name} gemm(m=1, {tb_name}): post-call BLASGetThreading() must restore {initial}"
                );
            }

            // m >= 2 branch — both trans_b=false and trans_b=true
            for (tb_name, b, trans_b) in [("NT", &b_nt, false), ("TB", &b_tb, true)] {
                let mut c2 = vec![0f32; 2 * n];
                blas_single::clear_call_site_threading();
                gemm(Backend::Accelerate, &a2, b, &mut c2, (2, k, n), trans_b);
                assert_eq!(
                    blas_single::last_call_site_threading(),
                    Some(SINGLE),
                    "{round_name} gemm(m=2, {tb_name}): hook immediately before cblas_sgemm must observe SINGLE (1)"
                );
                assert_eq!(
                    unsafe { BLASGetThreading() },
                    initial,
                    "{round_name} gemm(m=2, {tb_name}): post-call BLASGetThreading() must restore {initial}"
                );
            }
        }
        println!(
            "§3.8(g) gemm BLAS single-threaded hook test PASSED: orig={orig}, Round1(MULTI->SINGLE->MULTI) & Round2(SINGLE->SINGLE->SINGLE) OK on m=1 & m=2 (NT/TB)"
        );
    }

    // ---- ITEM-E Commit 2 (§3.1–§3.3, §5 #3): effective-prefix grouping, single-call KV cache & shared logits ----

    /// ITEM-E §3.1 / §5 #3: candidates are grouped by their exact *truncated* prefix `&seq[..st]`
    /// (`[BOS] + k_eff`), not raw `k`: long `k` splits different-length candidates into distinct
    /// groups, while short `k` (no truncation) puts different-length candidates into one shared group.
    #[test]
    fn item_e_prefix_kv_grouping() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        // Small v1 model with ctx = 10 (ctx - 1 = 9)
        let m = TinyLm::parse(&random_file_dims(Store::F32, 1, 2, 16, 10, 40)).unwrap();
        let long_k = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8]); // 9 chars
        let short_k = word(&[0, 1, 2]); // 3 chars
        let c1a = word(&[10]);
        let c1b = word(&[11]);
        let c2a = word(&[12, 13]);
        let c2b = word(&[14, 15]);
        let c3 = word(&[16, 17, 18]);
        let c4 = word(&[19, 20, 21, 22]);

        // 1. Long k + mixed candidate lengths -> grouped by truncated k_eff in first-seen order
        let seqs_long: Vec<_> = [c1a.as_str(), c2a.as_str(), c3.as_str(), c1b.as_str(), c2b.as_str()]
            .into_iter()
            .map(|c| m.sequence(&long_k, c).unwrap())
            .collect();
        let g_long = group_by_effective_prefix(&seqs_long);
        assert_eq!(g_long.len(), 3, "lengths 1, 2, 3 under full-length k must split into 3 groups");
        assert_eq!(g_long[0].members, vec![0, 3]);
        assert_eq!(g_long[1].members, vec![1, 4]);
        assert_eq!(g_long[2].members, vec![2]);
        assert_eq!(g_long[0].prefix, vec![BOS, 4, 5, 6, 7, 8, 9, 10, 11]); // k[1..9] (ids 1+3..8+3)
        assert_eq!(g_long[1].prefix, vec![BOS, 5, 6, 7, 8, 9, 10, 11]); // k[2..9]
        assert_eq!(g_long[2].prefix, vec![BOS, 6, 7, 8, 9, 10, 11]); // k[3..9]

        // 2. Short k (no truncation) + different candidate lengths 1, 2, 3, 4 -> one shared group
        let seqs_short: Vec<_> = [c1a.as_str(), c2a.as_str(), c3.as_str(), c4.as_str()]
            .into_iter()
            .map(|c| m.sequence(&short_k, c).unwrap())
            .collect();
        let g_short = group_by_effective_prefix(&seqs_short);
        assert_eq!(g_short.len(), 1, "untruncated short k must put all lengths into 1 shared group");
        assert_eq!(g_short[0].members, vec![0, 1, 2, 3]);
        assert_eq!(g_short[0].prefix, vec![BOS, 3, 4, 5]);

        // 3. Empty candidate omitted from groups; distinct truncated lengths stay singleton groups
        let seqs_empty: Vec<_> = ["", c1a.as_str(), c2a.as_str(), c3.as_str()]
            .into_iter()
            .map(|c| m.sequence(&long_k, c).unwrap())
            .collect();
        let g_empty = group_by_effective_prefix(&seqs_empty);
        assert_eq!(g_empty.len(), 3);
        assert_eq!(g_empty[0].members, vec![1]);
        assert_eq!(g_empty[1].members, vec![2]);
        assert_eq!(g_empty[2].members, vec![3]);

        // 4. v6 boundary model with SEP_CHAR: SEP maps to v - 1 and truncating past SEP splits groups
        let m6 = TinyLm::parse(&random_file_v6(Store::F32, 1, 2, 16, 10, 40, 8, 2)).unwrap();
        assert_eq!(m6.left_len(), Some(8));
        assert_eq!(m6.boundary_k(), Some(2));
        let k_sep: String = [ch(0), SEP_CHAR, ch(1), ch(2), ch(3), SEP_CHAR, ch(4), ch(5), ch(6)].into_iter().collect();
        let seqs_v6: Vec<_> = [c1a.as_str(), c3.as_str(), c1b.as_str()]
            .into_iter()
            .map(|c| m6.sequence(&k_sep, c).unwrap())
            .collect();
        let g_v6 = group_by_effective_prefix(&seqs_v6);
        assert_eq!(g_v6.len(), 2);
        assert_eq!(g_v6[0].members, vec![0, 2]);
        assert_eq!(g_v6[1].members, vec![1]);
        assert_eq!(g_v6[0].prefix, vec![BOS, 39, 4, 5, 6, 39, 7, 8, 9]); // starts with [SEP] (39)
        assert_eq!(g_v6[1].prefix, vec![BOS, 5, 6, 39, 7, 8, 9]); // truncated past first [SEP]
    }

    /// ITEM-E §3.1–§3.3 / §5 #3 (rev 6.5): prefix-KV + shared first-token logits matches
    /// per-candidate `ll_many_with` bit-for-bit across v1 & v6 models (`F32` & `Int8`), short &
    /// long keys, mixed/singleton/shared groups, UNK, `[SEP]`, empty candidates, `ctx - 1`
    /// boundary, and `TooLong`:
    /// - `Backend::Plain` (all platforms): both `d = 64` and `d = 256` random v1 & v6 models.
    /// - Apple `RouteA` & `Sme`: `d = 512` random v1 & v6 models (`d >= APPLE_PREFIX_KV_MIN_D`)
    ///   plus shipped `data/lm/tinylm.sjtl` (`d = 512`).
    #[test]
    fn item_e_prefix_kv_matches_per_candidate_bit_for_bit() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        let check_model = |label: &str, m: &TinyLm, be: Backend, is_v6: bool| {
            let ctx = m.ctx();
            // 7 chars -> pre_len = 8; with 6 cands, saved = 5 * 8 = 40 >= MIN_SAVED_PREFIX_ROWS (32).
            let short_k = word(&[0, 1, 2, 3, 4, 5, 6]);
            let long_k: String = (0..ctx - 1).map(|i| ch((i % 30) as u32)).collect();
            // 8 chars -> pre_len = 9; with 5 cands, saved = 4 * 9 = 36 >= MIN_SAVED_PREFIX_ROWS (32).
            let unk_k: String = [ch(1), '\u{9fff}', ch(2), ch(3), '\u{9fff}', ch(4), ch(5), ch(6)].into_iter().collect();

            let c1a = word(&[10]);
            let c1b = word(&[11]);
            let c1c = word(&[12]);
            let c2a = word(&[10, 13]);
            let c2b = word(&[10, 14]);
            let c3a = word(&[10, 15, 16]);
            let c3b = word(&[11, 17, 18]);
            let c4a = word(&[10, 19, 20, 21]);
            let c_unk1: String = ['\u{9fff}', ch(10)].into_iter().collect();
            let c_unk2: String = [ch(10), '\u{9fff}', ch(11)].into_iter().collect();
            let c_max: String = (0..ctx - 1).map(|i| ch((20 + i % 30) as u32)).collect();

            // (case_name, expect_shared_path_call, k, cands)
            let mut cases: Vec<(&str, usize, String, Vec<String>)> = vec![
                // Single shared group: short k, mixed lengths 1..4, shared first token (saved = 40 >= 32)
                ("short_k_shared", 1, short_k.clone(), vec![c1a.clone(), c1b.clone(), c2a.clone(), c3a.clone(), c4a.clone(), c2b.clone()]),
                // Mixed multi-candidate groups + singleton group under full-length k (saved >= 92)
                ("long_k_mixed", 1, long_k.clone(), vec![c1a.clone(), c2a.clone(), c1b.clone(), c3a.clone(), c2b.clone(), c4a.clone(), c1c.clone()]),
                // All-singleton groups (exercises singleton fast path -> delta == 0)
                ("long_k_singletons", 0, long_k.clone(), vec![c1a.clone(), c2a.clone(), c3a.clone(), c4a.clone()]),
                // UNK in k and c + shared first token across 5 candidates (saved = 36 >= 32)
                ("unk_and_shared_first", 1, unk_k, vec![c1a.clone(), c2a.clone(), c2b.clone(), c_unk1, c_unk2]),
                // Empty candidate mixed with shared-prefix non-empty candidates (saved >= 61)
                ("empty_mixed", 1, long_k.clone(), vec![String::new(), c1a.clone(), c1b.clone(), c2a.clone(), c2b.clone()]),
                // SEC-11 all-empty candidates (short-circuits before counter -> delta == 0)
                ("all_empty", 0, long_k.clone(), vec![String::new(), String::new()]),
                // Exact ctx - 1 candidate (k truncated to empty => [BOS] only) alongside shorter candidates (saved >= 59)
                ("ctx_minus_1_boundary", 1, long_k.clone(), vec![c_max, c2a.clone(), c2b.clone(), c3a.clone(), c3b.clone()]),
            ];

            if is_v6 {
                // 11 chars -> pre_len = 12; with 4 cands, saved = 3 * 12 = 36 >= MIN_SAVED_PREFIX_ROWS (32).
                let k_sep_short: String = [ch(0), SEP_CHAR, ch(1), ch(2), ch(3), SEP_CHAR, ch(4), ch(5), ch(6), ch(7), ch(8)]
                    .into_iter()
                    .collect();
                let k_sep_long: String = (0..ctx - 1)
                    .map(|i| if i % 4 == 1 { SEP_CHAR } else { ch((i % 30) as u32) })
                    .collect();
                // Candidate containing '\0' (must map to UNK in candidate, NOT [SEP], matching `sequence`)
                let c_nul: String = [ch(10), SEP_CHAR, ch(11)].into_iter().collect();
                cases.push(("v6_sep_short", 1, k_sep_short, vec![c1a.clone(), c2a.clone(), c3a.clone(), c_nul.clone()]));
                cases.push(("v6_sep_long", 1, k_sep_long, vec![c1a.clone(), c1b.clone(), c2a.clone(), c2b.clone(), c3a.clone(), c_nul]));
            }

            for (case_name, want_shared, k, owned_cands) in &cases {
                let cands: Vec<&str> = owned_cands.iter().map(String::as_str).collect();
                if *want_shared == 1 {
                    let seqs: Vec<_> = cands.iter().map(|c| m.sequence(k, c).unwrap()).collect();
                    let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
                    assert!(
                        saved >= MIN_SAVED_PREFIX_ROWS,
                        "{label} [{be:?}] case={case_name}: test input saved={saved} < MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS}"
                    );
                }
                let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k.as_str(), c)).collect();
                let want = m.ll_many_with(be, &items).unwrap();
                let before = prefix_kv_counter::count();
                let got = m.rerank_ll_with(be, &cands, k).unwrap();
                let delta = prefix_kv_counter::count() - before;
                assert_eq!(
                    delta, *want_shared,
                    "{label} [{be:?}] case={case_name}: shared prefix-KV counter delta={delta} != expected {want_shared}"
                );
                assert_eq!(bits(&got), bits(&want), "{label} [{be:?}] case={case_name} bit mismatch");
            }

            // TooLong error matches `ll_many_with`
            let too_long: String = (0..ctx).map(|i| ch((i % 20) as u32)).collect();
            assert_eq!(m.rerank_ll_with(be, &[c1a.as_str(), too_long.as_str()], &long_k), Err(TinyLmError::TooLong));

            // End-to-end `rerank` parity (including SENTINEL on v1 vs v6)
            if be == Backend::DEFAULT {
                let cands = [c1a.as_str(), c1b.as_str(), c2a.as_str(), c2b.as_str()];
                let ng = [0.0, -0.2, -0.4, -0.6];
                for key in [SENTINEL, short_k.as_str(), long_k.as_str()] {
                    let (_, ll_got) = m.rerank(&ng, &cands, key, (0.7, f64::INFINITY, 0.0), &[], &Default::default()).unwrap();
                    let k_eff = if key == SENTINEL && m.left_len().is_none() { "" } else { key };
                    let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k_eff, c)).collect();
                    let ll_want = m.ll_many_with(be, &items).unwrap();
                    assert_eq!(bits(&ll_got.unwrap()), bits(&ll_want), "{label} rerank(key={key:?}) mismatch");
                }
            }
        };

        // Backend::Plain (all platforms): d = 64 (random_file for v1, random_file_v6 for v6) AND d = 256 random v1 & v6 models.
        let models_plain: [(&str, Vec<u8>, bool); 8] = [
            ("v1_f32_d64", random_file(false), false),
            ("v1_q8_d64", random_file(true), false),
            ("v6_f32_d64", random_file_v6(Store::F32, 2, 4, 64, 32, 120, 28, 4), true),
            ("v6_q8_d64", random_file_v6(Store::Int8, 2, 4, 64, 32, 120, 28, 4), true),
            ("v1_f32_d256", random_file_dims(Store::F32, 2, 4, 256, 32, 120), false),
            ("v1_q8_d256", random_file_dims(Store::Int8, 2, 4, 256, 32, 120), false),
            ("v6_f32_d256", random_file_v6(Store::F32, 2, 4, 256, 32, 120, 28, 4), true),
            ("v6_q8_d256", random_file_v6(Store::Int8, 2, 4, 256, 32, 120, 28, 4), true),
        ];
        for (name, bytes, is_v6) in &models_plain {
            let m_plain = TinyLm::parse(bytes).unwrap();
            check_model(&format!("{name}/plain"), &m_plain, Backend::Plain, *is_v6);
        }

        // Apple Route A & SME: d = 512 random v1 & v6 models (d >= APPLE_PREFIX_KV_MIN_D) plus shipped model.
        #[cfg(target_vendor = "apple")]
        {
            let models_d512: [(&str, Vec<u8>, bool); 4] = [
                ("v1_f32_d512", random_file_dims(Store::F32, 2, 8, 512, 32, 120), false),
                ("v1_q8_d512", random_file_dims(Store::Int8, 2, 8, 512, 32, 120), false),
                ("v6_f32_d512", random_file_v6(Store::F32, 2, 8, 512, 32, 120, 28, 4), true),
                ("v6_q8_d512", random_file_v6(Store::Int8, 2, 8, 512, 32, 120, 28, 4), true),
            ];

            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            let mut printed_skip = false;

            for (name, bytes, is_v6) in &models_d512 {
                let m_ra = TinyLm::parse_with_route_a(bytes).unwrap();
                check_model(&format!("{name}/route-a"), &m_ra, Backend::Accelerate, *is_v6);

                #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                if tinylm_sme::sme_available() {
                    let m_sme = TinyLm::parse_with_sme(bytes).unwrap();
                    check_model(&format!("{name}/sme"), &m_sme, Backend::Accelerate, *is_v6);
                } else if !printed_skip {
                    println!("SKIPPED: no SME");
                    printed_skip = true;
                }
            }

            // Shipped v6 boundary model (`data/lm/tinylm.sjtl`, d = 512) on Apple Route A & SME
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let path = root.join("data/lm/tinylm.sjtl");
            let cands = ["真", "針", "真的", "針的", "真好看", "針好看", "真的很好", "真棒"];
            let long_before = "昨天下午我和朋友在台北信義區逛街的時候，突然下了一場超大的午後雷陣雨，我們只好趕快跑進旁邊的咖啡廳避雨，順便點了一杯熱拿鐵，結果聊著聊著發現今天天氣";

            let check_shipped = |label: &str, m: &TinyLm| {
                let k_long4 = m.key_for_len(long_before, 4);
                let k_long1 = m.key_for_len(long_before, 1);
                for (tag, k) in [("short", "今天天氣"), ("long_k4_shared", k_long4.as_str()), ("long_k1_split", k_long1.as_str())] {
                    let seqs: Vec<_> = cands.iter().map(|&c| m.sequence(k, c).unwrap()).collect();
                    let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
                    assert!(
                        saved >= MIN_SAVED_PREFIX_ROWS,
                        "shipped/{label}/{tag}: test input saved={saved} < MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS}"
                    );
                    let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k, c)).collect();
                    let want = m.ll_many_with(Backend::Accelerate, &items).unwrap();
                    let before = prefix_kv_counter::count();
                    let got = m.rerank_ll_with(Backend::Accelerate, &cands, k).unwrap();
                    let delta = prefix_kv_counter::count() - before;
                    assert_eq!(delta, 1, "shipped/{label}/{tag}: expected shared prefix-KV delta=1, got {delta}");
                    assert_eq!(bits(&got), bits(&want), "shipped/{label}/{tag} bit mismatch");
                }
            };

            let m_ra = TinyLm::load_with_route_a(&path).unwrap();
            check_shipped("route-a", &m_ra);

            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            if tinylm_sme::sme_available() {
                let m_sme = TinyLm::load_with_sme(&path).unwrap();
                check_shipped("sme", &m_sme);
            }
        }
    }

    /// ITEM-E §3.2 / §5 #3 (rev 6.5): verifies the Apple small-model gate (`APPLE_PREFIX_KV_MIN_D = 512`):
    /// - `d = 64` and `d = 256` on `Backend::Accelerate` (default/SME and Route A) bypass the shared
    ///   prefix-KV path (counter delta == 0) and match `ll_many_with` bit-for-bit;
    /// - `d = 64` and `d = 256` on `Backend::Plain` are unrestricted and enter the shared prefix-KV
    ///   path (delta == 1) and match `ll_many_with` bit-for-bit;
    /// - `d = 512` on `Backend::Accelerate` (v1 & v6, Route A and SME) enters the shared prefix-KV
    ///   path (delta == 1) and matches `ll_many_with` bit-for-bit.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn item_e_apple_small_model_prefix_kv_gate() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };
        // 10 chars -> pre_len = 11; 5 cands -> saved = 4 * 11 = 44 >= MIN_SAVED_PREFIX_ROWS (32).
        let k = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let c1a = word(&[10]);
        let c1b = word(&[11]);
        let c1c = word(&[12]);
        let c2a = word(&[10, 13]);
        let c2b = word(&[10, 14]);
        let cands = [c1a.as_str(), c1b.as_str(), c1c.as_str(), c2a.as_str(), c2b.as_str()];
        let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k.as_str(), c)).collect();

        let check_gate = |label: &str, m: &TinyLm, be: Backend, want_delta: usize| {
            let seqs: Vec<_> = cands.iter().map(|c| m.sequence(&k, c).unwrap()).collect();
            let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
            assert!(
                saved >= MIN_SAVED_PREFIX_ROWS,
                "{label} ({be:?}, d={}): test input saved={saved} < MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS}",
                m.d
            );
            let want = m.ll_many_with(be, &items).unwrap();
            let before = prefix_kv_counter::count();
            let got = m.rerank_ll_with(be, &cands, &k).unwrap();
            let delta = prefix_kv_counter::count() - before;
            assert_eq!(
                delta, want_delta,
                "{label} ({be:?}, d={}): shared prefix-KV counter delta={delta}, expected {want_delta} (APPLE_PREFIX_KV_MIN_D={APPLE_PREFIX_KV_MIN_D})",
                m.d
            );
            assert_eq!(bits(&got), bits(&want), "{label} ({be:?}, d={}): bit mismatch vs ll_many_with", m.d);
            delta
        };

        // 1. d = 64 on Backend::Accelerate -> bypassed (delta == 0)
        let f32_64 = random_file(false);
        let q8_64 = random_file(true);
        let d64_f32_def = check_gate("d64_f32_default", &TinyLm::parse(&f32_64).unwrap(), Backend::Accelerate, 0);
        let d64_q8_def = check_gate("d64_q8_default", &TinyLm::parse(&q8_64).unwrap(), Backend::Accelerate, 0);
        let d64_q8_ra = check_gate("d64_q8_route_a", &TinyLm::parse_with_route_a(&q8_64).unwrap(), Backend::Accelerate, 0);
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            check_gate("d64_q8_sme", &TinyLm::parse_with_sme(&q8_64).unwrap(), Backend::Accelerate, 0);
        }

        // 2. d = 64 on Backend::Plain -> unrestricted (delta == 1)
        let d64_plain = check_gate("d64_q8_plain", &TinyLm::parse(&q8_64).unwrap(), Backend::Plain, 1);

        // 3. d = 256 (v1 & v6) on Backend::Accelerate -> bypassed (delta == 0); on Backend::Plain -> enters (delta == 1)
        let v1_256 = random_file_dims(Store::Int8, 2, 4, 256, 32, 120);
        let v6_256 = random_file_v6(Store::Int8, 2, 4, 256, 32, 120, 28, 4);
        let d256_v1_def = check_gate("d256_v1_default", &TinyLm::parse(&v1_256).unwrap(), Backend::Accelerate, 0);
        let d256_v6_def = check_gate("d256_v6_default", &TinyLm::parse(&v6_256).unwrap(), Backend::Accelerate, 0);
        let d256_v1_ra = check_gate("d256_v1_route_a", &TinyLm::parse_with_route_a(&v1_256).unwrap(), Backend::Accelerate, 0);
        let d256_v6_ra = check_gate("d256_v6_route_a", &TinyLm::parse_with_route_a(&v6_256).unwrap(), Backend::Accelerate, 0);
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            check_gate("d256_v1_sme", &TinyLm::parse_with_sme(&v1_256).unwrap(), Backend::Accelerate, 0);
            check_gate("d256_v6_sme", &TinyLm::parse_with_sme(&v6_256).unwrap(), Backend::Accelerate, 0);
        }
        let d256_v1_plain = check_gate("d256_v1_plain", &TinyLm::parse(&v1_256).unwrap(), Backend::Plain, 1);
        let d256_v6_plain = check_gate("d256_v6_plain", &TinyLm::parse(&v6_256).unwrap(), Backend::Plain, 1);

        // 4. d = 512 (v1 & v6) on Backend::Accelerate -> enters shared prefix-KV (delta == 1)
        let v1_512 = random_file_dims(Store::Int8, 2, 8, 512, 32, 120);
        let v6_512 = random_file_v6(Store::Int8, 2, 8, 512, 32, 120, 28, 4);
        let d512_v1_ra = check_gate("d512_v1_route_a", &TinyLm::parse_with_route_a(&v1_512).unwrap(), Backend::Accelerate, 1);
        let d512_v6_ra = check_gate("d512_v6_route_a", &TinyLm::parse_with_route_a(&v6_512).unwrap(), Backend::Accelerate, 1);
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            check_gate("d512_v1_sme", &TinyLm::parse_with_sme(&v1_512).unwrap(), Backend::Accelerate, 1);
            check_gate("d512_v6_sme", &TinyLm::parse_with_sme(&v6_512).unwrap(), Backend::Accelerate, 1);
        } else {
            println!("SKIPPED: no SME");
        }

        println!(
            "§3.2 Apple small-model gate PASSED (APPLE_PREFIX_KV_MIN_D={APPLE_PREFIX_KV_MIN_D}): d64_accel=({d64_f32_def},{d64_q8_def},{d64_q8_ra}), d64_plain={d64_plain}, d256_accel=({d256_v1_def},{d256_v6_def},{d256_v1_ra},{d256_v6_ra}), d256_plain=({d256_v1_plain},{d256_v6_plain}), d512_accel=({d512_v1_ra},{d512_v6_ra})"
        );
    }

    /// ITEM-E §3.2 / §5 #3 (rev 6.5): directly verifies `saved_prefix_rows(&groups)` against
    /// hand-computed examples (empty, all-singleton, `[BOS]`-only, `[BOS]` inclusion boundary,
    /// multi-group truncated `long_k`, and empty candidate omission + v6 `[SEP]` truncation).
    #[test]
    fn item_e_saved_prefix_rows_formula() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        // 1. Empty groups -> 0
        assert_eq!(saved_prefix_rows(&[]), 0);

        let m = TinyLm::parse(&random_file_dims(Store::F32, 1, 2, 16, 40, 80)).unwrap();
        let long_k: String = (0..39).map(|i| ch((i % 35) as u32)).collect();

        // 2. All singleton groups -> 0
        let s1 = word(&[40]);
        let s2 = word(&[41, 42]);
        let s3 = word(&[43, 44, 45]);
        let seqs_single: Vec<_> = [s1.as_str(), s2.as_str(), s3.as_str()]
            .into_iter()
            .map(|c| m.sequence(&long_k, c).unwrap())
            .collect();
        let g_single = group_by_effective_prefix(&seqs_single);
        assert_eq!(g_single.len(), 3);
        assert_eq!(saved_prefix_rows(&g_single), 0);

        // 3. Empty k ([BOS] only, pre_len = 1) with 8 candidates -> (8 - 1) * 1 = 7 (dev302 common case)
        let bos_cands: Vec<String> = (40..48).map(|i| word(&[i])).collect();
        let seqs_bos: Vec<_> = bos_cands.iter().map(|c| m.sequence("", c).unwrap()).collect();
        let g_bos = group_by_effective_prefix(&seqs_bos);
        assert_eq!(g_bos.len(), 1);
        assert_eq!(g_bos[0].prefix, vec![BOS]);
        assert_eq!(g_bos[0].members.len(), 8);
        assert_eq!(saved_prefix_rows(&g_bos), 7);

        // 4. Single shared group: k len 7 (pre_len = 8) with 5 candidates -> (5 - 1) * 8 = 32 (omitting [BOS] would yield 28)
        let k7 = word(&[0, 1, 2, 3, 4, 5, 6]);
        let seqs_k7: Vec<_> = bos_cands[..5].iter().map(|c| m.sequence(&k7, c).unwrap()).collect();
        let g_k7 = group_by_effective_prefix(&seqs_k7);
        assert_eq!(g_k7.len(), 1);
        assert_eq!(g_k7[0].prefix.len(), 8);
        assert_eq!(g_k7[0].members.len(), 5);
        assert_eq!(saved_prefix_rows(&g_k7), 32);

        // 5. Multi-group with truncated long_k (ctx = 40, k len 39):
        //    2 cands len 23 (pre_len = 17 -> saved = 17) + 2 cands len 25 (pre_len = 15 -> saved = 15)
        //    + 1 singleton cand len 20 (saved = 0) -> 17 + 15 + 0 = 32 (omitting [BOS] -> 30; first-group-only -> 17).
        let c23a: String = (0..23).map(|i| ch((40 + i % 15) as u32)).collect();
        let c23b: String = (0..23).map(|i| ch((41 + i % 15) as u32)).collect();
        let c25a: String = (0..25).map(|i| ch((55 + i % 15) as u32)).collect();
        let c25b: String = (0..25).map(|i| ch((56 + i % 15) as u32)).collect();
        let c20: String = (0..20).map(|i| ch((42 + i % 15) as u32)).collect();
        let seqs_multi: Vec<_> = [c23a.as_str(), c23b.as_str(), c25a.as_str(), c25b.as_str(), c20.as_str()]
            .into_iter()
            .map(|c| m.sequence(&long_k, c).unwrap())
            .collect();
        let g_multi = group_by_effective_prefix(&seqs_multi);
        assert_eq!(g_multi.len(), 3);
        assert_eq!((g_multi[0].prefix.len(), g_multi[0].members.len()), (17, 2));
        assert_eq!((g_multi[1].prefix.len(), g_multi[1].members.len()), (15, 2));
        assert_eq!((g_multi[2].prefix.len(), g_multi[2].members.len()), (20, 1));
        assert_eq!(saved_prefix_rows(&g_multi), 32);

        // 6. Empty candidate omitted from groups + v6 [SEP] truncation counted accurately
        let m6 = TinyLm::parse(&random_file_v6(Store::F32, 1, 2, 16, 40, 80, 36, 4)).unwrap();
        let sep_id = 79u32; // V - 1 for v = 80
        let k_sep: String = (0..39)
            .map(|i| if i == 23 { SEP_CHAR } else { ch((i % 30) as u32) })
            .collect();
        let seqs_v6: Vec<_> = ["", c23a.as_str(), c23b.as_str(), c25a.as_str()]
            .into_iter()
            .map(|c| m6.sequence(&k_sep, c).unwrap())
            .collect();
        let g_v6 = group_by_effective_prefix(&seqs_v6);
        assert_eq!(g_v6.len(), 2, "empty candidate must be omitted from PrefixGroups");
        assert_eq!(g_v6[0].members, vec![1, 2]);
        assert_eq!(g_v6[0].prefix.len(), 17);
        assert_eq!(g_v6[0].prefix[1], sep_id); // c23 keeps [SEP] at start of k_eff
        assert_eq!(g_v6[1].members, vec![3]);
        assert_eq!(g_v6[1].prefix.len(), 15);
        assert!(!g_v6[1].prefix.contains(&sep_id)); // c25 truncates past [SEP]
        assert_eq!(saved_prefix_rows(&g_v6), 17);
    }

    /// ITEM-E §3.2 / §5 #3 (rev 6.5): verifies the cross-platform short-prefix gate
    /// (`MIN_SAVED_PREFIX_ROWS = 32`):
    /// - `saved < 32` (`empty_k_8_cands` -> 7, `saved_31_below_threshold` -> 31) falls back to
    ///   `ll_batch` (`delta == 0`);
    /// - `saved >= 32` (`saved_32_single_group` -> 32, `saved_32_multi_group` -> 32) enters the
    ///   shared prefix-KV path (`delta == 1`);
    /// - All four cases match `ll_many_with` bit-for-bit on `Backend::Plain` (all platforms) and
    ///   on Apple `d = 512` `RouteA` & `Sme`.
    #[test]
    fn item_e_short_prefix_gate() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        let k_empty = String::new();
        let cands_8: Vec<String> = (10..18).map(|i| word(&[i])).collect();

        let k_30: String = (0..30).map(|i| ch(i as u32)).collect();
        let cands_2 = vec![word(&[40]), word(&[41])];

        let k_7 = word(&[0, 1, 2, 3, 4, 5, 6]);
        let cands_5: Vec<String> = (40..45).map(|i| word(&[i])).collect();

        let k_39: String = (0..39).map(|i| ch((i % 35) as u32)).collect();
        let c23a: String = (0..23).map(|i| ch((40 + i) as u32)).collect();
        let c23b: String = (0..23).map(|i| ch((41 + i) as u32)).collect();
        let c25a: String = (0..25).map(|i| ch((60 + i) as u32)).collect();
        let c25b: String = (0..25).map(|i| ch((61 + i) as u32)).collect();
        let cands_multi = vec![c23a, c23b, c25a, c25b];

        let cases: [(&str, &str, &[String], usize, usize); 4] = [
            ("empty_k_8_cands", &k_empty, &cands_8, 7, 0),
            ("saved_31_below_threshold", &k_30, &cands_2, 31, 0),
            ("saved_32_single_group", &k_7, &cands_5, 32, 1),
            ("saved_32_multi_group", &k_39, &cands_multi, 32, 1),
        ];

        let check_gate = |label: &str, m: &TinyLm, be: Backend| {
            for &(case_name, k, owned_cands, want_saved, want_delta) in &cases {
                let cands: Vec<&str> = owned_cands.iter().map(String::as_str).collect();
                let seqs: Vec<_> = cands.iter().map(|c| m.sequence(k, c).unwrap()).collect();
                let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
                assert_eq!(
                    saved, want_saved,
                    "{label} [{be:?}] case={case_name}: saved={saved} != expected {want_saved}"
                );
                let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k, c)).collect();
                let want = m.ll_many_with(be, &items).unwrap();
                let before = prefix_kv_counter::count();
                let got = m.rerank_ll_with(be, &cands, k).unwrap();
                let delta = prefix_kv_counter::count() - before;
                assert_eq!(
                    delta, want_delta,
                    "{label} [{be:?}] case={case_name}: shared prefix-KV counter delta={delta} != expected {want_delta} (MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS})"
                );
                assert_eq!(bits(&got), bits(&want), "{label} [{be:?}] case={case_name} bit mismatch");
            }
        };

        // Mandatory on all platforms: Backend::Plain
        let d64_bytes = random_file_dims(Store::Int8, 2, 4, 64, 40, 120);
        check_gate("d64_q8_plain", &TinyLm::parse(&d64_bytes).unwrap(), Backend::Plain);

        // Apple Route A & SME on d = 512 (>= APPLE_PREFIX_KV_MIN_D)
        #[cfg(target_vendor = "apple")]
        {
            let d512_bytes = random_file_dims(Store::Int8, 2, 8, 512, 40, 120);
            check_gate("d512_q8_route_a", &TinyLm::parse_with_route_a(&d512_bytes).unwrap(), Backend::Accelerate);

            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            if tinylm_sme::sme_available() {
                check_gate("d512_q8_sme", &TinyLm::parse_with_sme(&d512_bytes).unwrap(), Backend::Accelerate);
            } else {
                println!("SKIPPED: no SME");
            }
        }
    }

    /// ITEM-E §5 #3 (e) under Mode A: after warmup on a `d = 512` (`>= APPLE_PREFIX_KV_MIN_D`)
    /// int8 model, two subsequent `rerank_ll` calls exercise the shared prefix-KV path, keep
    /// `slab_count == 0` / `fallbacks == 0`, reuse `WeightScratchSlot`, and invoke logits at most
    /// once per `rerank_ll` call (`<= 2` across 2 calls).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn prefix_kv_no_extra_restore() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };
        let bytes = random_file_dims(Store::Int8, 2, 8, 512, 64, 120);
        let k: String = (0..62).map(|i| ch((i % 50) as u32)).collect();
        let c1a = word(&[60]);
        let c1b = word(&[61]);
        let c2a = word(&[62, 63]);
        let c2b = word(&[64, 65]);
        let c3a = word(&[66, 67, 68]);
        let cands = [c1a.as_str(), c1b.as_str(), c2a.as_str(), c2b.as_str(), c3a.as_str()];

        let check = |label: &str, m: &TinyLm| {
            let seqs: Vec<_> = cands.iter().map(|c| m.sequence(&k, c).unwrap()).collect();
            let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
            assert!(
                saved >= MIN_SAVED_PREFIX_ROWS,
                "{label}: test input saved={saved} < MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS}"
            );

            // Warmup call via the shared prefix-KV path.
            let c_warm0 = prefix_kv_counter::count();
            let _ = m.rerank_ll_with(Backend::Accelerate, &cands, &k).unwrap();
            let c_warm1 = prefix_kv_counter::count();
            assert_eq!(
                c_warm1 - c_warm0,
                1,
                "{label}: warmup must enter shared prefix-KV: counter {c_warm0}->{c_warm1} (delta={})",
                c_warm1 - c_warm0
            );
            let s0 = m.purgeable_stats();
            assert_eq!(s0.slab_count, 0, "{label}: Mode A must allocate 0 slabs: {s0:?}");
            assert!(m.has_weight_scratch(), "{label}: WeightScratchSlot should be populated");

            // Two more reranks.
            let c0 = prefix_kv_counter::count();
            let _ = m.rerank_ll_with(Backend::Accelerate, &cands, &k).unwrap();
            let _ = m.rerank_ll_with(Backend::Accelerate, &cands, &k).unwrap();
            let c1 = prefix_kv_counter::count();
            let s1 = m.purgeable_stats();

            assert_eq!(
                c1 - c0,
                2,
                "{label}: expected 2 shared prefix-KV calls across 2 reranks: counter {c0}->{c1} (delta={})",
                c1 - c0
            );
            assert_eq!(s1.slab_count, 0, "{label}: unexpected slab under Mode A: {s1:?}");
            assert_eq!(s1.fallbacks, 0, "{label}: unexpected fallback: {s1:?}");
            let logits0 = s0.logits_sme + s0.logits_route_a;
            let logits1 = s1.logits_sme + s1.logits_route_a;
            assert!(
                logits1 - logits0 <= 2,
                "{label}: emb logits delta={} ({logits0}->{logits1}) > 2",
                logits1 - logits0
            );
        };

        check("default", &TinyLm::parse(&bytes).unwrap());
        check("route-a", &TinyLm::parse_with_route_a(&bytes).unwrap());

        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            check("sme", &TinyLm::parse_with_sme(&bytes).unwrap());
        }
    }

    /// ITEM-E §5 #3 (f) under Mode A: calling `trim_memory()` between the prefix pass and the suffix
    /// pass (reclaiming `WeightScratchSlot` mid-forward-pass and arming `drop_on_return` on `ScratchSlot`)
    /// recovers cleanly and stays bit-for-bit identical to per-candidate `ll_many_with`.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn prefix_kv_survives_purge_between_passes() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };
        let bytes = random_file_dims(Store::Int8, 2, 8, 512, 64, 120);
        let k: String = (0..62).map(|i| ch((i % 50) as u32)).collect();
        let c1a = word(&[60]);
        let c1b = word(&[61]);
        let c2a = word(&[62, 63]);
        let c2b = word(&[64, 65]);
        let c3a = word(&[66, 67, 68]);
        let cands = [c1a.as_str(), c1b.as_str(), c2a.as_str(), c2b.as_str(), c3a.as_str()];
        let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k.as_str(), c)).collect();

        let check = |label: &str, m: &TinyLm| {
            let seqs: Vec<_> = cands.iter().map(|c| m.sequence(&k, c).unwrap()).collect();
            let saved = saved_prefix_rows(&group_by_effective_prefix(&seqs));
            assert!(
                saved >= MIN_SAVED_PREFIX_ROWS,
                "{label}: test input saved={saved} < MIN_SAVED_PREFIX_ROWS={MIN_SAVED_PREFIX_ROWS}"
            );

            let want = bits(&m.ll_many_with(Backend::Accelerate, &items).unwrap());

            let c0 = prefix_kv_counter::count();
            let mut hook_ran = false;
            let got = m
                .rerank_ll_with_hook(Backend::Accelerate, &cands, &k, || {
                    hook_ran = true;
                    m.trim_memory();
                    assert!(!m.has_weight_scratch(), "{label}: WeightScratchSlot must drop immediately between passes");
                })
                .unwrap();
            let c1 = prefix_kv_counter::count();

            assert_eq!(
                c1 - c0,
                1,
                "{label}: expected 1 shared prefix-KV call: counter {c0}->{c1} (delta={})",
                c1 - c0
            );
            assert!(hook_ran, "{label}: between_passes hook must execute on shared-prefix path");
            assert_eq!(bits(&got), want, "{label}: trim_memory between passes altered LL bits");
            assert!(!m.has_scratch(), "{label}: ScratchSlot armed drop_on_return must drop when rerank returns");
            assert_eq!(m.purgeable_stats().slab_count, 0);
        };

        check("route-a", &TinyLm::parse_with_route_a(&bytes).unwrap());

        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            check("sme", &TinyLm::parse_with_sme(&bytes).unwrap());
        } else {
            println!("SKIPPED: no SME");
        }
    }

    #[test]
    fn broken_curated_counts_handles_spans_merges_splits_and_unicode() {
        let curated = |w: &str| matches!(w, "台北" | "醫學" | "中心" | "我" | "𠀀𠀁" | "𠀀");
        assert_eq!(broken_curated_counts::<&str, &[&str]>(&[], curated), Vec::<u16>::new());
        assert_eq!(broken_curated_counts(&[vec!["台北"]], curated), vec![0]);

        // Single-char curated word ("我", "𠀀") is ignored even if curated.
        assert_eq!(broken_curated_counts(&[vec!["我", "𠀀"], vec!["我𠀀"]], curated), vec![0, 0]);

        // Anchor has "台北" [0, 2) and "中心" [2, 4).
        // Cand 1: same-span homophone replacement -> 0.
        // Cand 2: superset merge -> 0.
        // Cand 3: surface-identical 2-way split of "台北" -> 0 (surface over [0, 2) unchanged).
        // Cand 4: surface-identical 2-way split of both -> 0 (surfaces over [0, 2) and [2, 4) unchanged).
        // Cand 5: surface-identical misaligned split -> 0 (surface unchanged).
        // Cand 6: changed-surface split of "台北" ("臺"+"北") -> 1.
        // Cand 7: changed-surface split of both ("臺"+"北"+"忠"+"信") -> 2.
        // Cand 8: changed-surface misaligned split ("臺" [0,1), "北忠" [1,3), "信" [3,4)) -> breaks both -> 2.
        // Cand 9: shorter candidate ("台", len 1 < b) -> out-of-bounds surface slice -> breaks both -> 2.
        let paths = vec![
            vec!["台北", "中心"],
            vec!["臺北", "忠信"],
            vec!["台北中心"],
            vec!["台", "北", "中心"],
            vec!["台", "北", "中", "心"],
            vec!["台", "北中", "心"],
            vec!["臺", "北", "中心"],
            vec!["臺", "北", "忠", "信"],
            vec!["臺", "北忠", "信"],
            vec!["台"],
        ];
        assert_eq!(broken_curated_counts(&paths, curated), vec![0, 0, 0, 0, 0, 0, 1, 2, 2, 2]);

        // 3-way split & Unicode astral scalar value count (4-byte chars).
        // Surface-identical splits stay 0; changed-surface splits count 1 or 2.
        let curated3 = |w: &str| matches!(w, "台大醫" | "𠀀𠀁");
        let u_paths = vec![
            vec!["台大醫", "𠀀𠀁"],
            vec!["台", "大", "醫", "𠀀𠀁"],
            vec!["台大醫", "𠀀", "𠀁"],
            vec!["台", "大", "醫", "𠀀", "𠀁"],
            vec!["臺", "大", "醫", "𠀀𠀁"],
            vec!["台大醫", "𠀀", "𠀂"],
            vec!["臺", "大", "醫", "𠀀", "𠀂"],
        ];
        assert_eq!(broken_curated_counts(&u_paths, curated3), vec![0, 0, 0, 0, 1, 1, 2]);
    }

    #[test]
    fn pick_masked_penalized_enforces_gamma_split_and_preserves_masks_and_sinit() {
        // Gain 1.4 * 2.0 - 0.1 = 2.7 < GAMMA_SPLIT (3.0) -> rejected.
        assert_eq!(pick_masked_penalized(&[0.0, -0.1], &[0.0, 2.0], 1.4, 2.0, 0.0, &[], &[], &[0, 1]), 0);
        // Gain 1.4 * 2.5 - 0.1 = 3.4 >= GAMMA_SPLIT (3.0) with delta 0.0 -> accepted.
        assert_eq!(pick_masked_penalized(&[0.0, -0.1], &[0.0, 2.5], 1.4, 2.0, 0.0, &[], &[], &[0, 1]), 1);
        // With delta 0.5: 3.4 - 3.0 = 0.4 < 0.5 -> rejected; gain 3.5 >= 3.0 + 0.5 -> accepted.
        assert_eq!(pick_masked_penalized(&[0.0, -0.1], &[0.0, 2.5], 1.4, 2.0, 0.5, &[], &[], &[0, 1]), 0);
        assert_eq!(pick_masked_penalized(&[0.0, -0.0], &[0.0, 2.5], 1.4, 2.0, 0.5, &[], &[], &[0, 1]), 1);
        // Multiple broken spans stack linearly (2 * 3.0 = 6.0).
        assert_eq!(pick_masked_penalized(&[0.0, -0.1], &[0.0, 4.0], 1.4, 2.0, 0.0, &[], &[], &[0, 2]), 0);

        // manual_mask still blocks masked candidates even when unpenalized; unmasked candidate still faces GAMMA_SPLIT.
        let ng = [0.0, -0.1, -0.1];
        let ll = [0.0, 3.0, 2.0];
        assert_eq!(pick_masked_penalized(&ng, &ll, 1.4, 2.0, 0.0, &[false, true, false], &[], &[0, 0, 1]), 0);
        assert_eq!(pick_masked_penalized(&ng, &[0.0, 3.0, 2.5], 1.4, 2.0, 0.0, &[false, true, false], &[], &[0, 0, 1]), 2);

        // SINIT taught(i) gate: ng[0] - ng[1] >= tau (sure), candidate 1 is taught (learn[1] > learn[0]).
        // SINIT opens the gate, but GAMMA_SPLIT = 3.0 still applies to candidate 1's score.
        assert_eq!(pick_masked_penalized(&[0.0, -3.0], &[-2.0, 0.0], 1.0, 2.0, 0.0, &[], &[0.0, 2.5], &[0, 1]), 0);
        assert_eq!(pick_masked_penalized(&[0.0, -3.0], &[-2.0, 0.0], 1.0, 2.0, 0.0, &[], &[0.0, 4.5], &[0, 1]), 1);
    }

    /// TLM-SCRATCH-1 (a): reusing one model's `Scratch` across long -> short -> long calls,
    /// interleaving prefix-KV (`rerank_ll_with`) and `ll_batch` (`ll_many_with`), and exceeding
    /// the pre-reserved `BATCH * ctx` / `BATCH * (ctx - 1)` row cap produces bit-identical LLs
    /// to a fresh model on every call.
    #[test]
    fn scratch_reuse_bit_for_bit_across_shapes_and_over_capacity() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        let check = |label: &str, bytes: &[u8], be: Backend, expect_prefix_kv: bool| {
            let m = TinyLm::parse(bytes).unwrap();
            let k_long = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
            let k_short = word(&[12, 13, 14, 15, 16, 17, 18, 19]);

            let c1 = word(&[20]);
            let c1b = word(&[41]);
            let c2 = word(&[21, 22]);
            let c3 = word(&[23, 24, 25]);
            let c4 = word(&[26, 27, 28, 29]);
            let c5 = word(&[30, 31, 32, 33, 34]);
            let c5b = word(&[42, 43, 44, 45, 46]);
            let c6 = word(&[35, 36, 37, 38, 39, 40]);

            // 1. Long multi-group prefix-KV call on ctx = 16:
            //    c1/c1b/c2/c3 share 12-char k_long (pre_len = 13, 4 members -> saved = 39),
            //    c5/c5b share 10-char truncated k_long (pre_len = 11, 2 members -> saved = 11),
            //    c4/c6 form two more groups -> total saved = 50 >= MIN_SAVED_PREFIX_ROWS (32).
            let cands_long = [c1.as_str(), c1b.as_str(), c2.as_str(), c3.as_str(), c4.as_str(), c5.as_str(), c5b.as_str(), c6.as_str()];
            let before = prefix_kv_counter::count();
            let got1 = m.rerank_ll_with(be, &cands_long, &k_long).unwrap();
            if expect_prefix_kv {
                assert_eq!(prefix_kv_counter::count() - before, 1, "{label}: step 1 must enter prefix-KV");
            }
            let want1 = TinyLm::parse(bytes).unwrap().rerank_ll_with(be, &cands_long, &k_long).unwrap();
            assert_eq!(bits(&got1), bits(&want1), "{label}: step 1 (long prefix-KV) mismatch");

            // 2. Short ragged `ll_many_with` (much smaller than step 1)
            let items_short = [(k_short.as_str(), c1.as_str()), ("", c2.as_str()), (k_short.as_str(), "")];
            let got2 = m.ll_many_with(be, &items_short).unwrap();
            let want2 = TinyLm::parse(bytes).unwrap().ll_many_with(be, &items_short).unwrap();
            assert_eq!(bits(&got2), bits(&want2), "{label}: step 2 (short ll_batch) mismatch");

            // 3. Long multi-chunk ragged `ll_many_with` (> BATCH items)
            let items_long: Vec<(&str, &str)> = vec![
                (&k_long, &c6),
                (&k_short, &c1),
                (&k_long, &c4),
                ("", &c5),
                (&k_long, &c2),
                (&k_short, &c3),
                (&k_long, &c1),
                (&k_short, &c6),
                (&k_long, &c5),
                (&k_short, &c2),
            ];
            let got3 = m.ll_many_with(be, &items_long).unwrap();
            let want3 = TinyLm::parse(bytes).unwrap().ll_many_with(be, &items_long).unwrap();
            assert_eq!(bits(&got3), bits(&want3), "{label}: step 3 (long multi-chunk ll_batch) mismatch");

            // 4. Shorter prefix-KV call (smaller `r_pre` than step 1; checks `kv` & `big` reuse)
            let cands_mid = [c1.as_str(), c2.as_str(), c3.as_str(), c1.as_str(), c2.as_str(), c3.as_str()];
            let before = prefix_kv_counter::count();
            let got4 = m.rerank_ll_with(be, &cands_mid, &k_short).unwrap();
            if expect_prefix_kv {
                assert_eq!(prefix_kv_counter::count() - before, 1, "{label}: step 4 must enter prefix-KV");
            }
            let want4 = TinyLm::parse(bytes).unwrap().rerank_ll_with(be, &cands_mid, &k_short).unwrap();
            assert_eq!(bits(&got4), bits(&want4), "{label}: step 4 (shorter prefix-KV) mismatch");

            // 5. Over-capacity call: 22 candidates of length 7 with 8-char prefix on ctx = 16 -> the suffix pass packs 6 rows each
            //    (the final token is not computed), r_suf = 132 > BATCH * ctx (128) and total_rows = 133 > BATCH * (ctx - 1) (120),
            //    forcing x/ln/proj/rows/big to grow past initial `try_reserve`.
            let owned_over: Vec<String> = (0..22u32)
                .map(|i| word(&[10 + (i % 40), 11 + (i % 40), 12 + (i % 40), 13 + (i % 40), 14 + (i % 40), 15 + (i % 40), 16 + (i % 40)]))
                .collect();
            let cands_over: Vec<&str> = owned_over.iter().map(String::as_str).collect();
            let before = prefix_kv_counter::count();
            let got5 = m.rerank_ll_with(be, &cands_over, &k_short).unwrap();
            if expect_prefix_kv {
                assert_eq!(prefix_kv_counter::count() - before, 1, "{label}: step 5 must enter prefix-KV");
            }
            let want5 = TinyLm::parse(bytes).unwrap().rerank_ll_with(be, &cands_over, &k_short).unwrap();
            assert_eq!(bits(&got5), bits(&want5), "{label}: step 5 (over-capacity prefix-KV) mismatch");

            // 6. Follow-up short call after over-capacity growth (large retained tail beyond `need`).
            let got6 = m.ll_many_with(be, &items_short).unwrap();
            assert_eq!(bits(&got6), bits(&want2), "{label}: step 6 (post-over-cap short ll_batch) mismatch");
        };

        let bytes_d64 = random_file_dims(Store::Int8, 2, 4, 64, 16, 120);
        check("d64/plain", &bytes_d64, Backend::Plain, true);
        #[cfg(not(target_vendor = "apple"))]
        check("d64/default", &bytes_d64, Backend::DEFAULT, true);
        #[cfg(target_vendor = "apple")]
        {
            check("d64/default", &bytes_d64, Backend::DEFAULT, false);
            let bytes_d512 = random_file_dims(Store::Int8, 2, 8, 512, 16, 120);
            check("d512/default", &bytes_d512, Backend::DEFAULT, true);
        }
    }

    /// docs/spec/semantic-rerank.md §2.4: the suffix pass skips each candidate's final token, so one-character candidates leave it empty
    /// (`r_suf == 0`: no suffix pass at all), and the short-prefix fallback runs up to `ONE_PASS_MAX` (9) sequences in one `ll_batch`
    /// (`ll_many_with` runs them 8 + 1); both give the bits of `ll_many_with`.
    #[test]
    fn one_character_suffixes_and_nine_short_prefix_sequences_match_bit_for_bit() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };
        let k = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        let ones: Vec<String> = (20..24u32).map(|i| word(&[i])).collect();
        let nine: Vec<String> = (0..9u32).map(|i| word(&[30 + i, 31 + i])).collect();
        let check = |label: &str, bytes: &[u8], be: Backend, expect_prefix_kv: bool| {
            let m = TinyLm::parse(bytes).unwrap();
            // Four one-character candidates sharing the 12-character key: pre_len 13, saved 39 >= MIN_SAVED_PREFIX_ROWS, r_suf 0.
            let cands: Vec<&str> = ones.iter().map(String::as_str).collect();
            let before = prefix_kv_counter::count();
            let got = m.rerank_ll_with(be, &cands, &k).unwrap();
            if expect_prefix_kv {
                assert_eq!(prefix_kv_counter::count() - before, 1, "{label}: one-character candidates must enter prefix-KV");
            }
            let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k.as_str(), c)).collect();
            let want = TinyLm::parse(bytes).unwrap().ll_many_with(be, &items).unwrap();
            assert_eq!(bits(&got), bits(&want), "{label}: r_suf == 0 mismatch");
            // Nine candidates under the empty key: saved 8 < MIN_SAVED_PREFIX_ROWS, the short-prefix fallback, one batch of 9.
            let cands: Vec<&str> = nine.iter().map(String::as_str).collect();
            let before = prefix_kv_counter::count();
            let got = m.rerank_ll_with(be, &cands, "").unwrap();
            assert_eq!(prefix_kv_counter::count() - before, 0, "{label}: nine short-prefix sequences must take the fallback");
            let items: Vec<(&str, &str)> = cands.iter().map(|&c| ("", c)).collect();
            let want = TinyLm::parse(bytes).unwrap().ll_many_with(be, &items).unwrap();
            assert_eq!(bits(&got), bits(&want), "{label}: one batch of 9 mismatch");
        };
        let bytes_d64 = random_file_dims(Store::Int8, 2, 4, 64, 16, 120);
        check("d64/plain", &bytes_d64, Backend::Plain, true);
        #[cfg(not(target_vendor = "apple"))]
        check("d64/default", &bytes_d64, Backend::DEFAULT, true);
        #[cfg(target_vendor = "apple")]
        check("d512/default", &random_file_dims(Store::Int8, 2, 8, 512, 16, 120), Backend::DEFAULT, true);
    }

    /// TLM-SCRATCH-1 (b): when `self.scratch` is held by another caller, `try_lock` falls back to
    /// a temporary `Scratch` without blocking and matches a fresh model bit-for-bit.
    #[test]
    fn scratch_contention_uses_temp_and_matches_bit_for_bit() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };
        let k = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let c1 = word(&[10]);
        let c2 = word(&[11, 12]);
        let c3 = word(&[13, 14, 15]);
        let c4 = word(&[16, 17]);
        let c5 = word(&[18, 19, 20]);
        let cands = [c1.as_str(), c2.as_str(), c3.as_str(), c4.as_str(), c5.as_str()];
        let items: Vec<(&str, &str)> = cands.iter().map(|&c| (k.as_str(), c)).collect();

        let check = |label: &str, bytes: &[u8], be: Backend| {
            let m = TinyLm::parse(bytes).unwrap();
            // Warm once so the Mutex holds Some(Scratch).
            let _ = m.ll_many_with(be, &items[..1]).unwrap();
            let _held = m.scratch.lock().unwrap();
            let got_batch = m.ll_many_with(be, &items).unwrap();
            let got_rerank = m.rerank_ll_with(be, &cands, &k).unwrap();
            drop(_held);
            let fresh = TinyLm::parse(bytes).unwrap();
            let want_batch = fresh.ll_many_with(be, &items).unwrap();
            let want_rerank = fresh.rerank_ll_with(be, &cands, &k).unwrap();
            assert_eq!(bits(&got_batch), bits(&want_batch), "{label}: contended ll_many_with mismatch");
            assert_eq!(bits(&got_rerank), bits(&want_rerank), "{label}: contended rerank_ll_with mismatch");
        };

        let bytes_d64 = random_file_dims(Store::Int8, 2, 4, 64, 24, 120);
        check("d64/plain", &bytes_d64, Backend::Plain);
        check("d64/default", &bytes_d64, Backend::DEFAULT);
        #[cfg(target_vendor = "apple")]
        {
            let bytes_d512 = random_file_dims(Store::Int8, 2, 8, 512, 24, 120);
            check("d512/default", &bytes_d512, Backend::DEFAULT);
        }
    }

    /// TLM-SCRATCH-1 (c): recovering from a poisoned `Mutex<Option<Scratch>>` whose 6 buffers
    /// (including `kv` and tails extending past `need`) are filled with `f32::NAN` produces
    /// bit-identical LLs on both ragged-padded `ll_batch` and multi-group prefix-KV `rerank_ll_with`
    /// for both `Backend::DEFAULT` and `Backend::Plain`.
    #[cfg(panic = "unwind")]
    #[test]
    fn scratch_poison_recovers_from_nan_filled_buffers_bit_for_bit() {
        let ch = |i: u32| char::from_u32(0x4e00 + i).unwrap();
        let word = |ids: &[u32]| -> String { ids.iter().map(|&i| ch(i)).collect() };

        let k_long = word(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]);
        let c1 = word(&[21]);
        let c2 = word(&[22, 23]);
        let c3 = word(&[24, 25, 26, 27]);
        let c4 = word(&[28, 29, 30, 31, 32, 33]);
        let c5 = word(&[34, 35, 36, 37, 38, 39]);
        // Multi-group: on ctx = 24, c1..c2 share 19-char k_long (20 tok), c3 gets 19->19, c4..c5 truncate k_long to 17 chars (18 tok).
        let cands_multi = [c1.as_str(), c2.as_str(), c3.as_str(), c4.as_str(), c5.as_str(), c1.as_str()];
        let items_ragged = [
            (k_long.as_str(), c4.as_str()),
            ("", c1.as_str()),
            (k_long.as_str(), c2.as_str()),
            ("", ""),
            (k_long.as_str(), c3.as_str()),
        ];

        let poison_with_nan = |bytes: &[u8], be: Backend| -> std::sync::Arc<TinyLm> {
            let m = std::sync::Arc::new(TinyLm::parse(bytes).unwrap());
            // Initialize Scratch via a real scored call so all 6 buffers exist.
            let _ = m.rerank_ll_with(be, &cands_multi, &k_long).unwrap();
            let m2 = std::sync::Arc::clone(&m);
            let h = std::thread::spawn(move || {
                let mut g = m2.scratch.lock().unwrap();
                let s = g.as_mut().expect("scratch initialized");
                for buf in [&mut s.x, &mut s.ln, &mut s.proj, &mut s.rows, &mut s.big, &mut s.kv] {
                    let target = buf.len() + 1024;
                    buf.resize(target, f32::NAN);
                    buf.fill(f32::NAN);
                }
                panic!("intentional scratch poison");
            });
            assert!(h.join().is_err(), "poisoning thread must panic");
            assert!(m.scratch.lock().is_err(), "scratch mutex must be poisoned");
            m
        };

        let check = |label: &str, bytes: &[u8], be: Backend, expect_prefix_kv: bool| {
            let fresh = TinyLm::parse(bytes).unwrap();
            let want_ragged = fresh.ll_many_with(be, &items_ragged).unwrap();
            let want_prefix = fresh.rerank_ll_with(be, &cands_multi, &k_long).unwrap();

            // Fresh poisoned instance with 100% NaN buffers for ragged `ll_batch`.
            let m_batch = poison_with_nan(bytes, be);
            let got_ragged = m_batch.ll_many_with(be, &items_ragged).unwrap();
            assert!(got_ragged.iter().all(|v| v.is_finite()), "{label}: ragged ll_batch produced non-finite");
            assert_eq!(bits(&got_ragged), bits(&want_ragged), "{label}: poisoned ragged ll_batch mismatch");

            // Fresh poisoned instance with 100% NaN buffers (incl. `kv` + tail) for multi-group prefix-KV.
            let m_prefix = poison_with_nan(bytes, be);
            let before = prefix_kv_counter::count();
            let got_prefix = m_prefix.rerank_ll_with(be, &cands_multi, &k_long).unwrap();
            if expect_prefix_kv {
                assert_eq!(prefix_kv_counter::count() - before, 1, "{label}: must enter multi-group prefix-KV");
            }
            assert!(got_prefix.iter().all(|v| v.is_finite()), "{label}: prefix-KV produced non-finite");
            assert_eq!(bits(&got_prefix), bits(&want_prefix), "{label}: poisoned multi-group prefix-KV mismatch");
        };

        let bytes_d64 = random_file_dims(Store::Int8, 2, 4, 64, 24, 120);
        check("d64/plain", &bytes_d64, Backend::Plain, true);
        #[cfg(not(target_vendor = "apple"))]
        check("d64/default", &bytes_d64, Backend::DEFAULT, true);
        #[cfg(target_vendor = "apple")]
        {
            check("d64/default", &bytes_d64, Backend::DEFAULT, false);
            let bytes_d512 = random_file_dims(Store::Int8, 2, 8, 512, 24, 120);
            check("d512/default", &bytes_d512, Backend::DEFAULT, true);
        }
    }

    /// F-3A-01: non-Unix (`ScratchBuf::with_heap_capacity`) reserves capacity via fallible
    /// `try_reserve` without eagerly zero-writing all `cap` elements, and `ensure_len` grows `len`
    /// lazily up to the high-water mark without reallocating while `need <= cap`.
    #[test]
    fn scratch_buf_heap_backing_is_lazy_and_stays_within_reserved_capacity() {
        let mut buf = ScratchBuf::with_heap_capacity(Some(4096));
        match &buf.storage {
            ScratchStorage::Heap(v) => {
                assert_eq!(v.len(), 0, "with_heap_capacity must not eagerly zero-initialize elements");
                assert!(v.capacity() >= 4096, "capacity should be reserved upfront");
            }
            #[cfg(unix)]
            ScratchStorage::Anon(_) => panic!("with_heap_capacity must construct Heap storage"),
        }
        let orig_ptr = match &buf.storage {
            ScratchStorage::Heap(v) => v.as_ptr(),
            #[cfg(unix)]
            ScratchStorage::Anon(_) => unreachable!(),
        };

        let s1 = buf.ensure_len(64);
        assert_eq!(s1.len(), 64);
        assert!(s1.iter().all(|&x| x == 0.0));
        s1[0] = 3.5;
        s1[63] = -2.25;
        match &buf.storage {
            ScratchStorage::Heap(v) => {
                assert_eq!(v.len(), 64, "ensure_len must initialize only up to high-water mark");
                assert_eq!(v.as_ptr(), orig_ptr, "growing within reserved capacity must not reallocate");
            }
            #[cfg(unix)]
            ScratchStorage::Anon(_) => unreachable!(),
        }

        // Smaller request keeps high-water mark and existing data intact.
        let s2 = buf.ensure_len(16);
        assert_eq!(s2.len(), 16);
        assert_eq!(s2[0], 3.5);
        assert_eq!(buf.len(), 64);

        // Growing past reserved capacity preserves prefix and zero-initializes the tail.
        let s3 = buf.ensure_len(5000);
        assert_eq!(s3.len(), 5000);
        assert_eq!(s3[0], 3.5);
        assert_eq!(s3[63], -2.25);
        assert!(s3[64..].iter().all(|&x| x == 0.0));

        // Extreme capacity fails `try_reserve` cleanly without aborting and still grows on demand.
        let mut huge = ScratchBuf::with_heap_capacity(Some(usize::MAX));
        assert_eq!(huge.ensure_len(8).len(), 8);
    }

    /// WIN-PRIVATE-SLIM-1: `ScratchBuf::with_heap_capacity(None)` starts with 0 len and 0 capacity,
    /// grows lazily across incremental `ensure_len` calls, and produces bit-identical `ll_batch`,
    /// prefix-KV `rerank_ll_with`, and `ll_pred_at` scores compared to upfront-reserved `Scratch`.
    #[test]
    fn scratch_buf_none_capacity_starts_empty_and_grows_lazily() {
        let mut buf = ScratchBuf::with_heap_capacity(None);
        match &buf.storage {
            ScratchStorage::Heap(v) => {
                assert_eq!(buf.len, 0);
                assert_eq!(v.len(), 0);
                assert_eq!(v.capacity(), 0, "None capacity must allocate 0 B upfront");
            }
            #[cfg(unix)]
            ScratchStorage::Anon(_) => panic!("with_heap_capacity(None) must construct Heap storage"),
        }

        let s1 = buf.ensure_len(32);
        assert_eq!(s1.len(), 32);
        assert!(s1.iter().all(|&x| x == 0.0));
        s1[0] = 1.25;
        s1[31] = -4.5;

        // Smaller request retains high-water mark and existing contents.
        let s2 = buf.ensure_len(8);
        assert_eq!(s2.len(), 8);
        assert_eq!(s2[0], 1.25);
        assert_eq!(buf.len(), 32);

        // Larger request preserves prefix and zero-initializes the grown tail.
        let s3 = buf.ensure_len(512);
        assert_eq!(s3.len(), 512);
        assert_eq!(s3[0], 1.25);
        assert_eq!(s3[31], -4.5);
        assert!(s3[32..].iter().all(|&x| x == 0.0));

        // Bit-exact inference parity when all Scratch & PredCache buffers start at 0 capacity.
        let bytes = random_file_dims(Store::Int8, 2, 4, 64, 24, 120);
        let m_base = TinyLm::parse(&bytes).unwrap();
        let m_lazy = TinyLm::parse(&bytes).unwrap();

        let make_lazy_scratch = || Scratch {
            x: ScratchBuf::with_heap_capacity(None),
            ln: ScratchBuf::with_heap_capacity(None),
            proj: ScratchBuf::with_heap_capacity(None),
            rows: ScratchBuf::with_heap_capacity(None),
            big: ScratchBuf::with_heap_capacity(None),
            kv: ScratchBuf::with_heap_capacity(None),
            pred: None,
            tree: None,
        };
        let mut lazy_pred_scratch = make_lazy_scratch();
        lazy_pred_scratch.pred = Some(PredCache {
            toks: ScratchBuf::with_heap_capacity(None),
            kv: ScratchBuf::with_heap_capacity(None),
            x: ScratchBuf::with_heap_capacity(None),
            len: 0,
            written: 0,
            d: m_lazy.d,
            ctx_d: m_lazy.ctx * m_lazy.d,
            epoch: m_lazy.pred_epoch(),
        });
        *m_lazy.scratch.cell.lock().unwrap() = Some(make_lazy_scratch());
        *m_lazy.pred_scratch.cell.lock().unwrap() = Some(lazy_pred_scratch);

        let cands = ["\u{4e00}\u{4e01}", "\u{4e01}\u{4e00}", "\u{4e02}\u{4e03}\u{4e04}", "\u{4e05}"];
        let short_k = "\u{4e00}";
        let long_k = "\u{4e00}\u{4e01}\u{4e02}\u{4e03}\u{4e04}\u{4e05}\u{4e06}\u{4e07}\u{4e08}\u{4e09}\u{4e0a}\u{4e0b}";

        for k in [short_k, long_k] {
            let want = bits(&m_base.rerank_ll_with(Backend::Plain, &cands, k).unwrap());
            let got = bits(&m_lazy.rerank_ll_with(Backend::Plain, &cands, k).unwrap());
            assert_eq!(got, want, "lazy-heap Scratch rerank mismatch for key len {}", k.chars().count());
        }
        let ep_base = m_base.pred_epoch();
        let ep_lazy = m_lazy.pred_epoch();
        for k in [short_k, long_k] {
            let want = bits(&m_base.ll_pred_at(&cands, k, ep_base).unwrap().unwrap());
            let got = bits(&m_lazy.ll_pred_at(&cands, k, ep_lazy).unwrap().unwrap());
            assert_eq!(got, want, "lazy-heap PredCache ll_pred_at mismatch for key len {}", k.chars().count());
        }
    }

    /// WIN-PRIVATE-SLIM-1 (non-Unix / Windows): `Scratch::new` and `PredCache::new` at shipped
    /// dimensions must allocate 0 B upfront (`buf.len == 0 && v.len() == 0 && v.capacity() == 0`)
    /// so Windows does not commit 39.94 MiB per slot into `PrivateUsage`, while `WeightScratch::q_buf`
    /// keeps its exact `d * d * 4` (`1.00 MiB`) upfront reservation to avoid 0.75 -> 1.50 MiB doubling.
    #[cfg(not(unix))]
    #[test]
    fn windows_scratch_new_omits_upfront_commit() {
        fn assert_empty_heap(buf: &ScratchBuf, field: &str) {
            assert_eq!(buf.len, 0, "{field}: ScratchBuf::len must start at 0");
            match &buf.storage {
                ScratchStorage::Heap(v) => {
                    assert_eq!(v.len(), 0, "{field}: Vec::len must start at 0");
                    assert_eq!(v.capacity(), 0, "{field}: Vec::capacity must start at 0 on non-Unix");
                }
            }
        }

        let s = Scratch::new(8, 512, 64, 10378);
        assert_empty_heap(&s.x, "Scratch::x");
        assert_empty_heap(&s.ln, "Scratch::ln");
        assert_empty_heap(&s.proj, "Scratch::proj");
        assert_empty_heap(&s.rows, "Scratch::rows");
        assert_empty_heap(&s.big, "Scratch::big");
        assert_empty_heap(&s.kv, "Scratch::kv");

        let pc = PredCache::new(8, 512, 64, 0);
        assert_empty_heap(&pc.toks, "PredCache::toks");
        assert_empty_heap(&pc.kv, "PredCache::kv");
        assert_empty_heap(&pc.x, "PredCache::x");

        let ws = WeightScratch::new(512);
        match &ws.q_buf.storage {
            ScratchStorageU8::Heap(v) => {
                assert_eq!(v.len(), 0, "WeightScratch::q_buf len must start at 0");
                assert!(
                    v.capacity() >= 512 * 512 * 4,
                    "WeightScratch::q_buf must retain exact 1.00 MiB upfront reservation"
                );
            }
        }
    }

    /// SEC-3A-01: `TinyLm::trim_memory` drops `Scratch` immediately when idle, drops it on
    /// `ScratchLoan::drop` when called while loaned (zero lost-trim race), and recovers + clears
    /// poisoned mutexes in both `trim_memory()` and `borrow_scratch()`.
    #[test]
    fn trim_memory_drops_scratch_idle_and_on_loan_return_and_recovers_poison() {
        let bytes = random_file_dims(Store::Int8, 2, 4, 64, 24, 120);
        let m = TinyLm::parse(&bytes).unwrap();
        let cands = ["\u{4e00}\u{4e01}", "\u{4e01}\u{4e00}"];
        let want = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}").unwrap());
        assert!(m.has_scratch(), "premise: rerank populated reusable Scratch");

        // 1) Idle trim drops Scratch immediately.
        m.trim_memory();
        assert!(!m.has_scratch(), "idle trim_memory must drop Scratch");
        assert!(!m.scratch.drop_on_return.load(std::sync::atomic::Ordering::SeqCst));

        // 2) Trim while a ScratchLoan is active: non-blocking, sets flag, drops on loan return.
        {
            let mut loan = m.borrow_scratch();
            let _ = loan.as_mut();
            m.trim_memory();
            assert!(
                m.scratch.drop_on_return.load(std::sync::atomic::Ordering::SeqCst),
                "trim while loaned must arm drop_scratch_on_return"
            );
        }
        assert!(!m.has_scratch(), "ScratchLoan::drop must honor armed trim and leave scratch == None");
        assert!(!m.scratch.drop_on_return.load(std::sync::atomic::Ordering::SeqCst));

        // 3) Poison recovery in trim_memory() clears both Scratch and poison bit.
        let _ = m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}").unwrap();
        assert!(m.has_scratch());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = m.scratch.lock().unwrap();
            panic!("synthetic scratch poison 1");
        }));
        assert!(m.scratch.is_poisoned());
        m.trim_memory();
        assert!(!m.scratch.is_poisoned(), "trim_memory must call clear_poison()");
        assert!(!m.has_scratch(), "trim_memory must drop Scratch even after poison");

        // 4) Poison recovery in borrow_scratch() clears poison bit and rerank stays bit-exact.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = m.scratch.lock().unwrap();
            panic!("synthetic scratch poison 2");
        }));
        assert!(m.scratch.is_poisoned());
        let got = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}").unwrap());
        assert!(!m.scratch.is_poisoned(), "borrow_scratch must call clear_poison()");
        assert_eq!(got, want, "rerank after trim & poison recovery must stay bit-exact");

        // 5) docs/spec/prediction.md §3.3 step 8: the prediction row's own scratch is reclaimed the same way.
        let pred_want = bits(&m.ll_pred(&cands, "\u{4e00}").unwrap().unwrap());
        assert!(m.has_pred_scratch(), "premise: ll_pred populated pred_scratch");
        m.trim_memory();
        assert!(!m.has_pred_scratch(), "idle trim_memory must drop pred_scratch");
        let _ = m.ll_pred(&cands, "\u{4e00}").unwrap().unwrap();
        {
            let g = m.pred_scratch.lock().unwrap();
            let _loan = ScratchLoan::Locked { slot: &m.pred_scratch, guard: Some(g), pred_epoch: Some(&m.pred_epoch) };
            m.trim_memory();
            assert!(m.pred_scratch.drop_on_return.load(std::sync::atomic::Ordering::SeqCst), "trim while the row holds it must arm the row's slot");
            assert!(m.ll_pred(&cands, "\u{4e00}").is_none(), "the row's slot in use: no score, no temporary scratch");
        }
        assert!(!m.has_pred_scratch(), "the row's loan must honor the armed trim");
        assert_eq!(bits(&m.ll_pred(&cands, "\u{4e00}").unwrap().unwrap()), pred_want, "ll_pred after trim stays bit-exact");
    }

    /// docs/spec/prediction.md §3.3 step 8: `key_for_pred` keeps a text of `PRED_KEY_MAX` characters or fewer whole and cuts a longer one's front by the
    /// fewest whole `PRED_KEY_STEP`s that bring it to `PRED_KEY_MAX` or fewer, then keys it as `key_for_len` does.
    #[test]
    fn key_for_pred_cuts_the_front_by_whole_steps() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let m = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let text: String = (0..80u32).map(|i| char::from_u32(0x4e00 + i).unwrap()).collect();
        let head = |n: usize| text.chars().take(n).collect::<String>();
        for (len, cut) in [(10, 0), (55, 0), (56, 16), (71, 16), (72, 32), (80, 32)] {
            let before = head(len);
            let kept: String = before.chars().skip(cut).collect();
            assert!(kept.chars().count() <= PRED_KEY_MAX, "{len}");
            for n in [1, 2, 4, 9] {
                assert_eq!(m.key_for_pred(&before, n), m.key_for_pred(&kept, n), "len {len} n {n}");
            }
        }
        // While the text grows from 56 to 71 characters, the key keeps its first character (the row's kept prefix stays a prefix of the next key).
        let first = |len: usize| m.key_for_pred(&head(len), 2).chars().next();
        assert!((56..=71).all(|len| first(len) == first(56)));
        assert_ne!(first(72), first(71));
    }

    /// docs/spec/prediction.md §3.3 step 8: the row's prefix cache. Calls whose keys grow, repeat, shrink, jump ahead and change give, bit for bit,
    /// the LLs of a fresh scratch, computing only the rows the cache lacks; `trim_memory` drops the cache with the scratch.
    #[test]
    fn ll_pred_reuses_the_kept_prefix_bit_for_bit() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let m = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let fresh = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let text = "今天下午我們一起去公園散步然後再去吃晚餐好不好";
        let key = |n: usize| m.key_for_pred(&text.chars().take(n).collect::<String>(), 2);
        let cands = ["天氣", "我們", "一起", "公園", "晚餐"];
        let keys = [key(5), key(6), key(6), key(4), key(12), key(9), key(14), "完全不同的前文".to_string()];
        for (i, k) in keys.iter().enumerate() {
            let got = m.ll_pred(&cands, k).unwrap().unwrap();
            let new_rows = prefix_kv_counter::PRED_NEW_ROWS.with(|c| c.get());
            fresh.trim_memory();
            let want = fresh.ll_pred(&cands, k).unwrap().unwrap();
            assert_eq!(bits(&got), bits(&want), "call {i}: the kept prefix gives the fresh scratch's LLs");
            #[cfg(target_vendor = "apple")]
            let used = m.d >= APPLE_PREFIX_KV_MIN_D;
            #[cfg(not(target_vendor = "apple"))]
            let used = true;
            if used {
                assert!(m.pred_kept_len() > 0, "call {i}: the call keeps its prefix");
                // Call 1 adds one character to call 0's key, call 2 repeats it and call 3 is a prefix of it: 1, 0 and 0 rows computed.
                match i {
                    1 => assert_eq!(new_rows, 1, "call 1 computes only the new character's row"),
                    2 | 3 => assert_eq!(new_rows, 0, "call {i}: the whole prefix is kept"),
                    7 => assert!(new_rows > 1, "call 7: a different text computes its rows"),
                    _ => {}
                }
            }
        }
        m.trim_memory();
        assert!(!m.has_pred_scratch() && m.pred_kept_len() == 0, "trim_memory drops the kept prefix with the row's scratch");
    }

    /// Every token slot of the row's cache (docs/spec/privacy.md §5.2), read as bits.
    fn kept_token_bits(m: &TinyLm) -> Vec<u32> {
        let mut g = m.pred_scratch.lock().unwrap();
        let c = g.as_mut().and_then(|s| s.pred.as_mut()).expect("the row's cache");
        let n = c.toks.len;
        c.toks.ensure_len(n).iter().map(|t| t.to_bits()).collect()
    }

    /// docs/spec/privacy.md §5.2: every way the row's cache is released zeroes its tokens first, and a `trim_memory` that meets a clear holding the
    /// scratch (a poisoned one too) still reclaims it, while a clear alone keeps the scratch.
    #[test]
    fn releasing_the_rows_cache_zeroes_its_tokens_and_a_clear_does_not_lose_a_trim() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let m = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        #[cfg(target_vendor = "apple")]
        if m.d < APPLE_PREFIX_KV_MIN_D {
            return;
        }
        let key = m.key_for_pred("今天下午我們一起去公園", 2);
        let fill = || {
            m.ll_pred(&["天氣", "我們"], &key).unwrap().unwrap();
            assert!(kept_token_bits(&m).iter().any(|&t| t != 0), "premise: the cache holds tokens");
            prefix_kv_counter::PRED_DROPPED.with(|c| c.set(None));
        };
        let zeroed = |how: &str| {
            let (slots, left) = prefix_kv_counter::PRED_DROPPED.with(|c| c.take()).unwrap_or_else(|| panic!("{how}: the cache is released"));
            assert!(slots > 0 && left == 0, "{how}: {left} of {slots} token slots not zeroed");
            assert!(!m.has_pred_scratch(), "{how}: the scratch is reclaimed");
        };
        fill();
        m.trim_memory();
        zeroed("an idle trim");

        fill();
        {
            let g = m.pred_scratch.lock().unwrap();
            let _loan = ScratchLoan::Locked { slot: &m.pred_scratch, guard: Some(g), pred_epoch: Some(&m.pred_epoch) };
            m.forget_pred_prefix();
            m.trim_memory();
        }
        zeroed("a clear and a trim while on loan");

        fill();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let g = m.pred_scratch.lock().unwrap();
            let _loan = ScratchLoan::Locked { slot: &m.pred_scratch, guard: Some(g), pred_epoch: Some(&m.pred_epoch) };
            m.trim_memory();
            panic!("unwind with the scratch on loan");
        }));
        zeroed("a trim while on loan, then a panic");

        fill();
        forget_pred_in_with_hook(&m.pred_scratch, &m.pred_epoch, || {});
        assert!(m.has_pred_scratch(), "a clear alone keeps the scratch");
        for poison in [false, true] {
            fill();
            if poison {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _g = m.pred_scratch.lock().unwrap();
                    panic!("poison the row's scratch");
                }));
                assert!(m.pred_scratch.is_poisoned(), "premise: poisoned");
            }
            forget_pred_in_with_hook(&m.pred_scratch, &m.pred_epoch, || m.trim_memory());
            zeroed("a trim that met a clear");
            assert!(!m.pred_scratch.drop_on_return.load(std::sync::atomic::Ordering::SeqCst), "the trim is done, not left armed");
        }
    }

    /// `ll_pred_at`: a stale call is `None` whatever its candidates are (empty or too long ones too), and a set larger than `PREDICT_MAX` is scored in
    /// chunks: each candidate's LL in its order, with the working memory of one chunk.
    #[test]
    fn ll_pred_at_checks_the_epoch_first_and_scores_a_large_set_in_chunks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let m = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        let key = m.key_for_pred("今天下午我們一起去公園", 2);
        let long = "我".repeat(m.ctx);
        let planned = m.pred_epoch();
        m.forget_pred_prefix();
        for c in ["", long.as_str(), "天氣"] {
            assert!(m.ll_pred_at(&[c], &key, planned).is_none(), "stale, {} characters", c.chars().count());
        }
        assert_eq!(m.ll_pred(&[""], &key).unwrap().unwrap(), [0.0]);
        assert!(matches!(m.ll_pred(&[long.as_str()], &key), Some(Err(TinyLmError::TooLong))));

        #[cfg(target_vendor = "apple")]
        if m.d < APPLE_PREFIX_KV_MIN_D {
            return;
        }
        let max = crate::engine::PREDICT_MAX;
        let (a, b): (Vec<char>, Vec<char>) = ("天我公晚你大".chars().collect(), "氣們園餐好家".chars().collect());
        let mut cands: Vec<String> = a.iter().flat_map(|x| b.iter().map(move |y| format!("{x}{y}"))).collect();
        cands[max..2 * max].fill(String::new()); // a chunk of empty candidates only
        let cands: Vec<&str> = cands.iter().map(String::as_str).collect();
        assert!(cands.len() > 3 * max, "premise");
        let big = || m.pred_scratch.lock().unwrap().as_ref().unwrap().big.len;
        m.trim_memory();
        m.ll_pred(&cands[..max], &key).unwrap().unwrap();
        let one = big();
        m.trim_memory();
        let all = m.ll_pred(&cands, &key).unwrap().unwrap();
        assert_eq!(big(), one, "the working memory of one chunk");
        assert_eq!(all.len(), cands.len());
        for (c, ll) in cands.iter().zip(&all) {
            assert_eq!(bits(&m.ll_pred(&[*c], &key).unwrap().unwrap()), bits(&[*ll]), "{c}");
        }
    }

    /// docs/spec/privacy.md §5.2 and semantic-rerank.md §2.4: `forget_pred_prefix` forgets the row's cache and zeroes every token slot (the tail a
    /// shorter prefix left too) now when the scratch is free, and on return of the loan that holds it (no later call needed); a call planned in an
    /// earlier epoch neither scores nor keeps its text; a poisoned scratch's cache is not reused. The LLs stay those of a fresh scratch.
    #[test]
    fn the_kept_prefix_is_forgotten_and_not_reused_after_a_poison() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let m = TinyLm::load(&root.join("data/lm/tinylm.sjtl")).unwrap();
        #[cfg(target_vendor = "apple")]
        if m.d < APPLE_PREFIX_KV_MIN_D {
            return;
        }
        let cands = ["天氣", "我們", "公園"];
        let key = m.key_for_pred("今天下午我們一起去公園", 2);
        let call = || {
            let ll = m.ll_pred(&cands, &key).unwrap().unwrap();
            (bits(&ll), prefix_kv_counter::PRED_NEW_ROWS.with(|c| c.get()))
        };
        // A long prefix, then a shorter different one: its tail stays in the token slots.
        m.ll_pred(&cands, &m.key_for_pred("我們明天早上要一起去山上看日出然後下山吃早餐", 2)).unwrap().unwrap();
        let (want, _) = call();
        let full = m.pred_kept_len();
        assert!(full > 1, "premise: the call kept its {full} rows");
        assert!(kept_token_bits(&m)[full..].iter().any(|&t| t != 0), "premise: the longer prefix's tail is still there");
        assert_eq!(call(), (want.clone(), 0), "premise: the same key reuses every row");

        // Forgotten while the scratch is free: at once, every slot zeroed.
        m.forget_pred_prefix();
        assert_eq!(m.pred_kept_len(), 0);
        assert!(kept_token_bits(&m).iter().all(|&t| t == 0), "every token slot is zeroed, the tail too");
        assert_eq!(call(), (want.clone(), full), "nothing reused after forgetting");

        // Forgotten while a row job's loan holds the scratch: on its return, with no later call.
        {
            let g = m.pred_scratch.lock().unwrap();
            let _loan = ScratchLoan::Locked { slot: &m.pred_scratch, guard: Some(g), pred_epoch: Some(&m.pred_epoch) };
            m.forget_pred_prefix();
        }
        assert_eq!(m.pred_kept_len(), 0, "the loan forgot it on return");
        assert!(kept_token_bits(&m).iter().all(|&t| t == 0));

        // Planned before an engine cleared its left text: not scored, nothing kept.
        let planned = m.pred_epoch();
        m.forget_pred_prefix();
        assert!(m.ll_pred_at(&cands, &key, planned).is_none(), "a stale row job does not run the model");
        assert_eq!(m.pred_kept_len(), 0, "nor keeps its text");
        assert_eq!(call(), (want.clone(), full));

        // Cleared right after a call took the scratch, before it checks the epoch again: it gives up, and the cache is forgotten on its return.
        assert!(kept_token_bits(&m).iter().any(|&t| t != 0), "premise: the cache holds tokens");
        assert!(m.ll_pred_at_with_hook(&cands, &key, m.pred_epoch(), || m.forget_pred_prefix()).is_none());
        assert_eq!(m.pred_kept_len(), 0, "a call that gives up forgets the cache");
        assert!(kept_token_bits(&m).iter().all(|&t| t == 0), "and zeroes its tokens");
        assert_eq!(call(), (want.clone(), full));

        // Two overlapping clears: the first holds the scratch having read the epoch the cache was filled in, so the second is turned away. Holding
        // the lock is enough to forget, whatever the epoch says.
        forget_pred_in(&m.pred_scratch, &m.pred_epoch);
        assert!(kept_token_bits(&m).iter().all(|&t| t == 0), "a clear that has the scratch forgets a cache of the same epoch too");
        assert_eq!(call(), (want.clone(), full));

        // Poisoned while held: the next call does not reuse the kept prefix.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = m.pred_scratch.lock().unwrap();
            panic!("poison the row's scratch");
        }));
        assert!(m.pred_scratch.is_poisoned(), "premise: poisoned");
        assert_eq!(call(), (want, full), "a poisoned scratch's kept prefix is not reused");
        assert!(!m.pred_scratch.is_poisoned());

        // A rerank job's scratch never has the row's cache.
        assert!(m.rerank_ll_with_hook(Backend::DEFAULT, &cands, &key, || {}).is_ok());
        assert!(m.scratch.lock().unwrap().as_ref().is_none_or(|s| s.pred.is_none()), "the rerank scratch has no row cache");
    }

    /// SEC-3A-01 / SEC-3A-04: concurrent reranks and `trim_memory()` calls never deadlock, never
    /// panic, remain bit-exact, and on Apple satisfy `PurgeableStats::check()` after convergence.
    #[test]
    fn trim_memory_concurrent_with_rerank_is_race_free_and_bit_exact() {
        use std::sync::{Arc, Barrier};
        let bytes = random_file_dims(Store::Int8, 2, 4, 64, 24, 120);
        let m = Arc::new(TinyLm::parse(&bytes).unwrap());
        let cands = ["\u{4e00}\u{4e01}\u{4e02}", "\u{4e02}\u{4e01}\u{4e00}", "\u{4e01}\u{4e02}\u{4e00}"];
        let want = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}\u{4e01}").unwrap());

        let bar = Arc::new(Barrier::new(3));
        let mut hs = Vec::new();
        for _ in 0..2 {
            let (m, bar, want) = (Arc::clone(&m), Arc::clone(&bar), want.clone());
            hs.push(std::thread::spawn(move || {
                bar.wait();
                for _ in 0..40 {
                    let got = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}\u{4e01}").unwrap());
                    assert_eq!(got, want, "concurrent rerank with trim_memory must stay bit-exact");
                }
            }));
        }
        {
            let (m, bar) = (Arc::clone(&m), Arc::clone(&bar));
            hs.push(std::thread::spawn(move || {
                bar.wait();
                for _ in 0..80 {
                    m.trim_memory();
                    std::thread::yield_now();
                }
            }));
        }
        for h in hs {
            h.join().expect("worker thread panicked");
        }
        // Final idle trim leaves scratch == None and weight_scratch == None.
        m.trim_memory();
        assert!(!m.has_scratch(), "final idle trim must reclaim Scratch");
        assert!(!m.has_weight_scratch(), "final idle trim must reclaim WeightScratch");
        #[cfg(target_vendor = "apple")]
        {
            assert_eq!(m.purgeable_stats().slab_count, 0);
            let after = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}\u{4e01}").unwrap());
            assert_eq!(after, want);
            assert!(m.has_weight_scratch());
            m.trim_memory();
            assert!(!m.has_weight_scratch());
        }
    }

    /// `SEC-3B-05` + `SEC-3B-09`: `WeightScratchSlot` non-blocking contention, mid-loan `trim_memory()`
    /// arming `drop_on_return`, poison reset (`*g = None` + `clear_poison()`), and `SjtlBytes::Mem` OOB
    /// panicking with static pathless `IO_PANIC_MSG`.
    #[test]
    fn weight_scratch_slot_trim_poison_recovery_and_mem_oob() {
        let bytes = random_file_dims(Store::Int8, 1, 2, 32, 16, 64);
        let m = TinyLm::parse(&bytes).unwrap();
        assert!(!m.is_file_backed(), "TinyLm::parse must be memory-backed");
        let cands = ["\u{4e00}\u{4e01}", "\u{4e01}\u{4e00}"];
        let want = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}").unwrap());
        assert!(m.has_weight_scratch());

        // 1. Mid-loan trim_memory() arms drop_on_return (non-blocking) and drops on loan return.
        {
            let _loan = m.borrow_weight_scratch();
            m.trim_memory();
            // While loan is held, a concurrent caller receives a Temp WeightScratch without blocking.
            let mut concurrent = m.borrow_weight_scratch();
            assert!(matches!(concurrent, WeightScratchLoan::Temp(_)));
            let _ = concurrent.as_mut().q_buf.ensure_len(128);
        }
        assert!(!m.has_weight_scratch(), "armed drop_on_return must clear WeightScratch on loan return");

        // 2. Poisoned WeightScratchSlot: drop_or_arm() clears poison & resets *g = None.
        m.weight_scratch.poison_for_test();
        assert!(m.weight_scratch.is_poisoned_for_test());
        m.trim_memory();
        assert!(!m.weight_scratch.is_poisoned_for_test(), "trim_memory must call clear_poison()");
        assert!(!m.has_weight_scratch(), "trim_memory must reset poisoned slot to None");

        // 3. Poisoned WeightScratchSlot: borrow_weight_scratch() resets *g = None + clear_poison() and scores bit-exact.
        m.weight_scratch.poison_for_test();
        assert!(m.weight_scratch.is_poisoned_for_test());
        let got = bits(&m.rerank_ll_with(Backend::DEFAULT, &cands, "\u{4e00}").unwrap());
        assert_eq!(got, want, "rerank after poisoned WeightScratchSlot must be bit-exact");
        assert!(!m.weight_scratch.is_poisoned_for_test(), "borrow_weight_scratch must call clear_poison()");

        // 4. SEC-3B-09: SjtlBytes::Mem OOB panics with static pathless IO_PANIC_MSG.
        for (off, len) in [(m.raw.len(), 1usize), (usize::MAX, 1usize), (m.raw.len().saturating_sub(2), 4usize)] {
            let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut dst = vec![0u8; len];
                m.raw.read_exact_at(off, &mut dst);
            }))
            .expect_err("SjtlBytes::Mem OOB must panic");
            let msg = err
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| err.downcast_ref::<String>().map(|s| s.as_str()))
                .unwrap_or("");
            assert_eq!(msg, crate::block_cache::IO_PANIC_MSG);
        }
    }

    /// `SEC-3B-01` + `SEC-3B-05`: 0-ULP bit-for-bit parity of Mode A streaming `mul_logits` across
    /// `Backend::Plain`, Apple `RouteA`, and Apple `Sme` for both zero and non-zero pre-filled `c`
    /// (including `-0.0` entries) across `m in {1, 2, 17, 65}` on vocabularies past one SME chunk (`stream_chunk_rows(512)` = 2048 rows):
    /// `V = 2186` (tail 138 = shipped v6 `10378 % 512`) and `V = 2187` (tail 139 = SJTL0007 `10379 % 512`).
    /// A much narrower Route A tail is not in this class: `V = 2051` (3 columns) differs by 2-5 ULP on M6 (`docs/spec/semantic-rerank.md` §2.4).
    #[test]
    fn mode_a_mul_logits_zero_ulp_parity_zero_and_nonzero_c() {
        let bits32 = |s: &[f32]| -> Vec<u32> { s.iter().map(|x| x.to_bits()).collect() };
        for &v in &[2186usize, 2187usize] {
            let (n_layer, n_head, d, ctx) = (1usize, 8usize, 512usize, 16usize);
            let bytes = random_file_dims(Store::Int8, n_layer, n_head, d, ctx, v);
            let m_plain = TinyLm::parse(&bytes).unwrap();
            let (at, scales) = match &m_plain.emb.w {
                Weights::Q8 { at, scales } => (*at, scales.as_slice()),
                Weights::F32(_) => panic!("expected Q8 emb"),
            };
            let emb_q = m_plain.raw.read_vec(at, v * d);
            let mut emb_f32 = vec![0f32; v * d];
            restore_rows(&emb_q, scales, d, &mut emb_f32);

            let mut st = 0x51a7_3b01_3b05_0001u64 ^ (v as u64);
            let a_all: Vec<f32> = (0..65 * d).map(|_| rnd(&mut st, 1.5)).collect();
            let c_nz_all: Vec<f32> = (0..65 * v)
                .map(|idx| if idx % 11 == 0 { -0.0 } else { rnd(&mut st, 0.5) })
                .collect();

            #[cfg(target_vendor = "apple")]
            let m_ra = TinyLm::parse_with_route_a(&bytes).unwrap();
            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            let m_sme = tinylm_sme::sme_available().then(|| TinyLm::parse_with_sme(&bytes).unwrap());

            for &m in &[1usize, 2, 17, 65] {
                let a = &a_all[..m * d];
                for (c_label, c_init) in [("zero", vec![0.0f32; m * v]), ("nonzero", c_nz_all[..m * v].to_vec())] {
                    // Plain: must match unchunked `gemm_q8(..., trans_b = true)` 0 ULP.
                    let mut ref_plain = c_init.clone();
                    assert!(gemm_q8(selected_kernel(), a, &emb_q, scales, &mut ref_plain, (m, d, v), true));
                    let mut got_plain = c_init.clone();
                    m_plain.mul_logits(Backend::Plain, a, &mut got_plain, (m, d, v));
                    assert_eq!(bits32(&got_plain), bits32(&ref_plain), "Plain mul_logits parity mismatch v={v} m={m} c={c_label}");

                    // Apple Route A: must match unchunked `gemm(Backend::Accelerate, ..., trans_b = true)` 0 ULP.
                    #[cfg(target_vendor = "apple")]
                    {
                        let mut ref_ra = c_init.clone();
                        gemm(Backend::Accelerate, a, &emb_f32, &mut ref_ra, (m, d, v), true);
                        let mut got_ra = c_init.clone();
                        m_ra.mul_logits(Backend::Accelerate, a, &mut got_ra, (m, d, v));
                        assert_eq!(bits32(&got_ra), bits32(&ref_ra), "RouteA mul_logits parity mismatch v={v} m={m} c={c_label}");
                    }

                    // Apple SME: must match pure-Rust scalar FMA reference 0 ULP.
                    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                    if let Some(ref sme) = m_sme {
                        let mut ref_sme = c_init.clone();
                        scalar_fma_trans_b_q8(a, &emb_q, scales, &mut ref_sme, (m, d, v));
                        let mut got_sme = c_init.clone();
                        sme.mul_logits(Backend::Accelerate, a, &mut got_sme, (m, d, v));
                        assert_eq!(bits32(&got_sme), bits32(&ref_sme), "SME mul_logits parity mismatch v={v} m={m} c={c_label}");
                    }
                }
            }
        }
    }

    /// `SEC-3B-01`: synthetic `d = 768` (`> 512`, exercising `emb_row` heap path + dynamic `WeightScratch`
    /// growth + `chunk_rows`/`chunk_n` scaling) Q8 model matches its Dequant F32 twin bit-for-bit across
    /// `Plain`, Apple `RouteA`, Apple `Sme`, and injected `TPIDR2!=0` / `SVL!=64` SME fallbacks.
    #[test]
    fn mode_a_synthetic_d768_q8_matches_dequant_and_sme_fallback() {
        let (n_layer, n_head, d, ctx, v) = (1usize, 12usize, 768usize, 16usize, 800usize);
        let q8_bytes = random_file_dims(Store::Int8, n_layer, n_head, d, ctx, v);
        let f32_bytes = random_file_dims(Store::Dequant, n_layer, n_head, d, ctx, v);
        let q = TinyLm::parse(&q8_bytes).unwrap();
        let f = TinyLm::parse(&f32_bytes).unwrap();

        let pairs = [
            ("\u{4e00}\u{4e01}", "\u{4e02}\u{4e03}"),
            ("\u{4e04}", "\u{4e05}"),
            ("", "\u{4e06}\u{4e07}\u{4e08}"),
        ];
        let want_plain = bits(&f.ll_many_with(Backend::Plain, &pairs).unwrap());
        let got_plain = bits(&q.ll_many_with(Backend::Plain, &pairs).unwrap());
        assert_eq!(got_plain, want_plain, "d=768 Plain Q8 vs Dequant mismatch");

        #[cfg(target_vendor = "apple")]
        {
            let q_ra = TinyLm::parse_with_route_a(&q8_bytes).unwrap();
            let f_ra = TinyLm::parse_with_route_a(&f32_bytes).unwrap();
            let want_ra = bits(&f_ra.ll_many_with(Backend::Accelerate, &pairs).unwrap());
            let got_ra = bits(&q_ra.ll_many_with(Backend::Accelerate, &pairs).unwrap());
            assert_eq!(got_ra, want_ra, "d=768 RouteA Q8 vs Dequant mismatch");
            assert!(q_ra.purgeable_stats().logits_route_a > 0);
            q_ra.trim_memory();
            assert!(!q_ra.has_weight_scratch());
        }

        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() {
            let q_sme = TinyLm::parse_with_sme(&q8_bytes).unwrap();
            let f_sme = TinyLm::parse_with_sme(&f32_bytes).unwrap();
            let want_sme = bits(&f_sme.ll_many_with(Backend::Accelerate, &pairs).unwrap());
            let got_sme = bits(&q_sme.ll_many_with(Backend::Accelerate, &pairs).unwrap());
            assert_eq!(got_sme, want_sme, "d=768 SME Q8 vs Dequant mismatch");
            assert!(q_sme.purgeable_stats().logits_sme > 0);

            for (err_code, label) in [(1u8, "TPIDR2!=0"), (2u8, "SVL!=64")] {
                let before = q_sme.purgeable_stats().logits_sme_fallback;
                q_sme.inject_sme_error.store(err_code, std::sync::atomic::Ordering::Relaxed);
                let got_fb = bits(&q_sme.ll_many_with(Backend::Accelerate, &pairs).unwrap());
                q_sme.inject_sme_error.store(0, std::sync::atomic::Ordering::Relaxed);
                assert_eq!(got_fb, want_sme, "d=768 SME {label} fallback mismatch");
                assert!(q_sme.purgeable_stats().logits_sme_fallback > before, "d=768 SME {label} fallback counter");
                // The f32 twin falls back through the same Route A chunks, so the two forms still agree.
                let before = f_sme.purgeable_stats().logits_sme_fallback;
                let chunks_before = f_sme.route_a_stream_calls.load(std::sync::atomic::Ordering::Relaxed);
                f_sme.inject_sme_error.store(err_code, std::sync::atomic::Ordering::Relaxed);
                let got_f_fb = bits(&f_sme.ll_many_with(Backend::Accelerate, &pairs).unwrap());
                f_sme.inject_sme_error.store(0, std::sync::atomic::Ordering::Relaxed);
                // The scores alone cannot tell the chunks from a whole-matrix product on SME Macs (they agree there): check the path.
                assert!(
                    f_sme.route_a_stream_calls.load(std::sync::atomic::Ordering::Relaxed) > chunks_before,
                    "d=768 SME {label}: the f32 fallback must go through the Route A chunks"
                );
                assert_eq!(got_f_fb, got_fb, "d=768 SME {label} fallback: f32 vs Q8");
                assert!(f_sme.purgeable_stats().logits_sme_fallback > before, "d=768 SME {label} f32 fallback counter");
            }
            q_sme.trim_memory();
            assert!(!q_sme.has_weight_scratch());
        }
    }

    /// Standalone `PurgeableSlab::empty_if_unpinned` test (unit coverage for test-only helper).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_purgeable_slab_empty_if_unpinned_respects_pin_and_recovers_poison() {
        let slab = purgeable::PurgeableSlab::new(256);
        {
            let _guard = slab.pin(|dst| dst.fill(1.0)).expect("pin slab");
            slab.empty_if_unpinned();
            assert!(!slab.is_empty_now(), "pinned slab must never be emptied");
        }
        slab.poison_for_test();
        assert!(slab.is_poisoned_for_test());
        slab.empty_if_unpinned();
        assert!(!slab.is_poisoned_for_test(), "empty_if_unpinned must call clear_poison()");
        assert!(slab.is_empty_now(), "unpinned slab must transition to VM_PURGABLE_EMPTY");
    }

    /// The shipped model, or `None` when this checkout has no `data/lm` (the tests that need it then do nothing).
    fn shipped_sjtl() -> Option<std::path::PathBuf> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lm/tinylm.sjtl");
        p.exists().then_some(p)
    }

    /// The logits backends this host can run (the default one first).
    fn host_logits_backends() -> Vec<LogitsBackend> {
        #[allow(unused_mut)]
        let mut v = vec![default_logits_backend()];
        #[cfg(target_vendor = "apple")]
        for lb in [LogitsBackend::RouteA, LogitsBackend::Plain] {
            if !v.contains(&lb) {
                v.push(lb);
            }
        }
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        if tinylm_sme::sme_available() && !v.contains(&LogitsBackend::Sme) {
            v.push(LogitsBackend::Sme);
        }
        v
    }

    /// MEM-MODE-SWITCH-1 §2.1 (docs/spec/c-abi.md §5.6): the shipped model read speed first (kept mapped; on Apple through the purgeable
    /// slabs) gives the same bits as read memory first (streamed), for every logits backend this host has, on the default and the portable
    /// backend, for the rerank and the prediction row; and again after a trim emptied the slabs (they restore on the next use).
    #[test]
    fn speed_first_scores_match_memory_first_bit_for_bit() {
        let Some(path) = shipped_sjtl() else { return };
        let cands = ["\u{4eca}\u{5929}\u{5929}\u{6c23}\u{771f}\u{597d}", "\u{4eca}\u{5929}\u{5929}\u{5668}\u{771f}\u{597d}", "\u{91d1}\u{5929}\u{5929}\u{6c23}"];
        let key = "\u{6211}\u{89ba}\u{5f97}";
        for lb in host_logits_backends() {
            let streamed = TinyLm::load_file_with_backend(&path, false, lb).unwrap();
            let mapped = TinyLm::load_mapped_with_backend(&path, false, lb).unwrap();
            assert!(mapped.is_mapped() && !mapped.is_file_backed(), "{lb:?}: speed first keeps the file mapped");
            assert!(streamed.is_file_backed() && !streamed.is_mapped(), "{lb:?}: memory first streams it");
            for round in 0..2 {
                for be in [Backend::DEFAULT, Backend::Plain] {
                    let want = bits(&streamed.rerank_ll_with(be, &cands, key).unwrap());
                    assert_eq!(bits(&mapped.rerank_ll_with(be, &cands, key).unwrap()), want, "{lb:?} {be:?} round {round}: rerank");
                }
                let want = streamed.ll_pred(&cands, key).map(|r| bits(&r.unwrap()));
                assert_eq!(mapped.ll_pred(&cands, key).map(|r| bits(&r.unwrap())), want, "{lb:?} round {round}: prediction row");
                mapped.trim_memory();
                streamed.trim_memory();
            }
        }
    }

    /// MEM-MODE-SWITCH-1 §2.5: speed first on Apple has one purgeable slab per int8 matrix (33 for the shipped model) and no weight scratch;
    /// a rerank pins them (no fallback); `trim_memory` empties every unpinned slab at once and leaves the mapping in place; memory first has no
    /// slab and its trim drops the weight scratch.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn speed_first_trim_empties_unpinned_slabs_and_keeps_the_mapping() {
        let Some(path) = shipped_sjtl() else { return };
        let cands = ["\u{4eca}\u{5929}\u{5929}\u{6c23}", "\u{91d1}\u{5929}\u{5929}\u{6c23}"];
        let key = "\u{6211}";
        let mapped = TinyLm::load_mapped_with_backend(&path, false, default_logits_backend()).unwrap();
        assert_eq!(mapped.purgeable_stats().slab_count, 1 + 4 * mapped.layers.len());
        mapped.rerank_ll_with(Backend::DEFAULT, &cands, key).unwrap();
        let s = mapped.purgeable_stats();
        assert!(s.pin_ok > 0 && s.fallbacks == 0, "{s:?}");
        assert!(!mapped.has_weight_scratch(), "speed first never builds the weight scratch");
        mapped.trim_memory();
        let allocated: Vec<_> = mapped.slab_iter().filter(|slab| slab.counts().alloc_ok > 0).collect();
        assert!(!allocated.is_empty(), "the rerank allocated slabs");
        assert!(allocated.iter().all(|slab| slab.is_empty_now()), "trim empties every unpinned slab");
        assert!(mapped.is_mapped(), "trim keeps the mapping");
        assert!(!mapped.has_scratch(), "trim drops the scratch");
        // The next use restores the emptied slabs (same bits).
        let restores = mapped.slab_iter().map(|slab| slab.restore_calls()).sum::<usize>();
        let want = bits(&TinyLm::load_file_with_backend(&path, false, default_logits_backend()).unwrap().rerank_ll_with(Backend::DEFAULT, &cands, key).unwrap());
        assert_eq!(bits(&mapped.rerank_ll_with(Backend::DEFAULT, &cands, key).unwrap()), want);
        assert!(mapped.slab_iter().map(|slab| slab.restore_calls()).sum::<usize>() > restores, "emptied slabs restore on the next use");

        let streamed = TinyLm::load_file_with_backend(&path, false, default_logits_backend()).unwrap();
        assert_eq!(streamed.purgeable_stats().slab_count, 0, "memory first has no slab");
        streamed.rerank_ll_with(Backend::DEFAULT, &cands, key).unwrap();
        streamed.trim_memory();
        assert!(!streamed.has_weight_scratch(), "memory first's trim drops the weight scratch");
    }

    #[test]
    fn char_id_table_boundaries_duplicates_max_v_and_shipped_vocab() {
        // Boundary characters inside and outside U+4E00..=U+9FFF plus ASCII and Ext-B.
        let sample = ['\u{4E00}', '\u{9FFF}', '\u{4DFF}', '\u{A000}', 'A', '\u{20000}', '\0'];
        let tbl = CharIdTable::from_chars(sample).expect("unique sample chars");
        for (i, &c) in sample.iter().enumerate() {
            assert_eq!(tbl.id_of(c), i as u32 + 3, "char U+{:X}", c as u32);
        }
        for miss in ['\u{4E01}', '\u{9FFE}', '\u{4DFE}', '\u{A001}', 'B', '\u{20001}'] {
            assert_eq!(tbl.id_of(miss), UNK, "missing char U+{:X}", miss as u32);
        }

        // Duplicate rejection in both Han block and extra slice.
        assert!(CharIdTable::from_chars(['\u{4E00}', '\u{5000}', '\u{4E00}']).is_none(), "dup inside Han");
        assert!(CharIdTable::from_chars(['A', '\u{20000}', 'A']).is_none(), "dup outside Han");

        // Full MAX_V = 65_536 without [SEP]: n_chars = 65_533, last char has id = 65_535 == u16::MAX.
        let n_chars = MAX_V - 3;
        let char_at = |i: usize| {
            let cp = 0x100 + i as u32;
            char::from_u32(if cp >= 0xD800 { cp + 0x800 } else { cp }).unwrap()
        };
        let max_chars: Vec<char> = (0..n_chars).map(char_at).collect();
        let max_tbl = CharIdTable::from_chars(max_chars.iter().copied()).expect("MAX_V fits u16 with 0 sentinel");
        assert_eq!(max_tbl.id_of(max_chars[0]), 3);
        assert_eq!(max_tbl.id_of(max_chars[n_chars - 1]), u16::MAX as u32);
        assert_eq!(max_tbl.id_of('!'), UNK);

        // One past MAX_V fails cleanly.
        assert!(CharIdTable::from_chars((0..=n_chars).map(char_at)).is_none());

        // Shipped model full vocabulary matches HashMap 100%.
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/lm/tinylm.sjtl");
        if shipped.is_file() {
            let bytes = std::fs::read(&shipped).unwrap();
            let model = TinyLm::parse(&bytes).unwrap();
            let header = match <&[u8; 8]>::try_from(&bytes[..8]).unwrap() {
                MAGIC => HEADER,
                MAGIC_V2 => HEADER_V2,
                MAGIC_V3 => HEADER_V3,
                MAGIC_V4 => HEADER_V4,
                MAGIC_V5 => HEADER_V5,
                MAGIC_V6 => HEADER_V6,
                MAGIC_V7 => HEADER_V7,
                _ => panic!("unexpected shipped tinylm magic"),
            };
            let specials = 3 + usize::from(model.boundary_k.is_some()) + usize::from(model.use_eos);
            let n = model.v - specials;
            let mut oracle = std::collections::HashMap::with_capacity(n);
            for i in 0..n {
                let c = char::from_u32(u32::from_le_bytes(bytes[header + 4 * i..header + 4 * i + 4].try_into().unwrap())).unwrap();
                assert!(oracle.insert(c, i as u32 + 3).is_none());
            }
            for (&c, &want) in &oracle {
                assert_eq!(model.ids.id_of(c), want, "shipped vocab U+{:X}", c as u32);
            }
            for cp in [0x0041u32, 0x007A, 0x4DFF, 0x4E00, 0x9FFF, 0xA000, 0x20000, 0x3000] {
                let c = char::from_u32(cp).unwrap();
                assert_eq!(model.ids.id_of(c), oracle.get(&c).copied().unwrap_or(UNK), "probe U+{cp:X}");
            }
        }
    }

    /// An old candidate can become a prefix: the same row now predicts both EOS and a continuation.
    #[test]
    fn rerank_tree_v7_plain_scores_eos_and_reuses_growing_paths_bit_for_bit() {
        for store in [Store::Int8, Store::F32] {
            let bytes = random_file_v7(store, 2, 4, 64, 64, 80, 62, 4);
            let tree = TinyLm::parse(&bytes).unwrap();
            let fresh = TinyLm::parse(&bytes).unwrap();
            let key = "一丁丂七\0丄丅丆万";
            let check = |k: &str, cands: &[&str]| {
                let pairs: Vec<_> = cands.iter().map(|&c| (k, c)).collect();
                let want = bits(&fresh.ll_many_with(Backend::Plain, &pairs).unwrap());
                assert_eq!(bits(&fresh.rerank_ll_with(Backend::Plain, cands, k).unwrap()), want);
                let before = ask_counter::ROWS.with(std::cell::Cell::get);
                let got = tree.rerank_ll_kept(Backend::Plain, cands, k).unwrap();
                assert_eq!(bits(&got), want);
                ask_counter::ROWS.with(std::cell::Cell::get) - before
            };
            assert_eq!(check(key, &["", ""]), 0);
            assert!(!tree.has_scratch());
            assert_eq!(check(key, &["一", "丁"]), 1 + key.chars().count() + 2);
            assert_eq!(check(key, &["一丁", "丁一"]), 2);
            assert_eq!(check(key, &["丁一", "一", "一丁", "", "丁"]), 0);
            check(key, &["一", "丁", "丂", "七", "丄", "丅", "\0", ""]);
            check(&key.repeat(10), &["一丁", "七", &"丄".repeat(62)]);
            assert!(matches!(tree.rerank_ll_kept(Backend::Plain, &["一", &"丁".repeat(63)], key), Err(TinyLmError::TooLong)));
            tree.forget_pred_prefix();
            assert_eq!(check(key, &["一", "丁"]), 1 + key.chars().count() + 2);
        }
    }

    /// SJTL0007 (`flags = 3`, `[SEP] = V - 2`, `[EOS] = V - 1`) invariants across prefix-KV,
    /// `rerank` / `rerank_colloquial` / `stretch_skips_confident` 62 vs 63 bounds, and prediction-bar
    /// `ll_pred_at` + `PredCache` + `key_for_pred` (never appending `[EOS]`, keeping `ctx - 1` budget).
    #[test]
    fn v7_prefix_kv_and_rerank_and_pred_bar_invariants() {
        let (n_layer, n_head, d, ctx, v) = (1usize, 8usize, 512usize, 64usize, 80usize);
        let bytes = random_file_v7(Store::Int8, n_layer, n_head, d, ctx, v, 62, 4);
        let m = TinyLm::parse(&bytes).unwrap();
        assert_eq!((m.left_len(), m.boundary_k(), m.use_eos()), (Some(62), Some(4), true));
        assert_eq!(m.sep_id(), Some(78));
        assert_eq!(m.eos_id(), Some(79));
        assert_eq!(m.max_rerank_cand_len(), 62);

        // Long key with SEP_CHAR so prefix-KV exceeds MIN_SAVED_PREFIX_ROWS = 32 on 8 candidates
        let k_sep = "\u{4e00}\u{4e01}\u{4e02}\u{4e03}\0\u{4e04}\u{4e05}\u{4e06}\u{4e07}\0\u{4e08}\u{4e09}";
        let c62 = "\u{4e0a}".repeat(62);
        let c63 = "\u{4e0a}".repeat(63);
        let cands: Vec<&str> = vec!["", "\u{4e0a}", "\u{4e0b}", "\u{4e0c}\u{4e0d}", "\u{4e0e}\u{4e0f}", "\u{4e10}\u{4e11}", "\u{4e12}\u{4e13}", c62.as_str()];
        // Verify 1-char cand has suf_len == 2 (c_0 + [EOS]) and 62-char cand fits len == 64
        let (s1, st1) = m.sequence(k_sep, "\u{4e0a}").unwrap();
        assert_eq!(s1.len() - st1, 2, "1-char v7 rerank cand has suf_len=2 (char + [EOS])");
        assert_eq!(*s1.last().unwrap(), 79);
        assert!(s1[..st1].contains(&78), "SEP_CHAR in key maps to V - 2 = 78");
        assert!(matches!(m.sequence(k_sep, &c63), Err(TinyLmError::TooLong)));

        // Prefix-KV matches per-candidate ll_many bit-for-bit on both Default and Plain backends
        for be in [Backend::DEFAULT, Backend::Plain] {
            let want = bits(&m.ll_many_with(be, &cands.iter().map(|&c| (k_sep, c)).collect::<Vec<_>>()).unwrap());
            let got = bits(&m.rerank_ll_with(be, &cands, k_sep).unwrap());
            assert_eq!(got, want, "v7 prefix-KV mismatch on {be:?}");
            assert_eq!(got[0], 0.0f64.to_bits(), "empty cand stays 0.0");
        }

        // Confident skip & rerank bounds: 63-char candidate MUST return TooLong (not confident skip),
        // and stretch_skips_confident MUST return false; 62-char candidate skips normally when confident.
        let ng_sure = [-1.0, -5.0];
        let params = (0.7, 2.0, 0.0);
        let no_learn = Learning::default();
        assert!(matches!(m.rerank(&ng_sure, &[c63.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn), Err(TinyLmError::TooLong)));
        assert!(!m.stretch_skips_confident(&ng_sure, &[0.0, 0.0], &[63, 1], params, None, RerankLevel::Standard));
        assert_eq!(m.rerank(&ng_sure, &[c62.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn).unwrap(), (0, None));
        assert!(m.stretch_skips_confident(&ng_sure, &[0.0, 0.0], &[62, 1], params, None, RerankLevel::Standard));

        // Colloquial rerank 63-char bound (using minimal in-memory Colloquial table)
        let co = tiny_colloquial("v7-bound");
        let words63 = vec![vec![c63.as_str()], vec!["\u{4e0a}"]];
        assert!(matches!(
            m.rerank_colloquial(&ng_sure, &[c63.as_str(), "\u{4e0a}"], &words63, k_sep, &co, RerankLevel::Standard, &[], &no_learn),
            Err(TinyLmError::TooLong)
        ));
        assert!(!m.stretch_skips_confident(&ng_sure, &[0.0, 0.0], &[63, 1], params, Some((&co, &words63)), RerankLevel::Standard));

        // Memoized (`known = Some(...)`) rerank paths MUST also enforce max_rerank_cand_len BEFORE
        // confident-skip and BEFORE accepting memoized LLs (no stale memo bypass on 63-char V7 cands).
        let ng_close = [-1.0, -1.1];
        let known_pair = [-2.0, -0.5];
        assert!(matches!(
            m.rerank_known_eos(&ng_close, &[c63.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn, &[], Some(&known_pair), true, None),
            Err(TinyLmError::TooLong)
        ));
        assert!(matches!(
            m.rerank_colloquial_known_eos(
                &ng_close,
                &[c63.as_str(), "\u{4e0a}"],
                &words63,
                k_sep,
                &co,
                RerankLevel::Standard,
                &[],
                &no_learn,
                &[],
                Some(&known_pair),
                true,
                None
            ),
            Err(TinyLmError::TooLong)
        ));
        // 62-char candidate with known LLs succeeds and reuses `known` without invoking a forward pass.
        let asks_before = ask_counter::ASKS.with(std::cell::Cell::get);
        let (pick62, ll62) = m
            .rerank_known_eos(&ng_close, &[c62.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn, &[], Some(&known_pair), true, None)
            .unwrap();
        assert_eq!(ask_counter::ASKS.with(std::cell::Cell::get), asks_before, "rerank_known with matching known LLs must not run forward pass");
        assert_eq!(ll62.as_deref(), Some(known_pair.as_slice()));
        assert_eq!(pick62, 1);

        // Contrast V6 (no EOS): 63-char candidate is accepted by rerank / rerank_known / stretch_skips_confident.
        let v6_bytes = random_file_v6(Store::Int8, n_layer, n_head, d, ctx, v, 62, 4);
        let m6 = TinyLm::parse(&v6_bytes).unwrap();
        assert_eq!(m6.max_rerank_cand_len(), 63);
        assert!(m6.stretch_skips_confident(&ng_sure, &[0.0, 0.0], &[63, 1], params, None, RerankLevel::Standard));
        assert_eq!(m6.rerank(&ng_sure, &[c63.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn).unwrap(), (0, None));
        assert!(m6.rerank_known_eos(&ng_close, &[c63.as_str(), "\u{4e0a}"], k_sep, params, &[], &no_learn, &[], Some(&known_pair), true, None).is_ok());

        // Prediction bar (ll_pred_at + PredCache + key_for_pred + key_for_pred_chain):
        // (1) omits [EOS], keeps [SEP] = V - 2, allows 63-char cand and rejects 64-char cand
        let pred_cands = ["\u{4e0a}", "\u{4e0b}\u{4e0c}", c63.as_str()];
        let pred_res1 = m.ll_pred(&pred_cands, k_sep).unwrap().unwrap();
        let rerank_single = m.ll_many(&[(k_sep, "\u{4e0a}")]).unwrap()[0];
        assert!((pred_res1[0] - rerank_single).abs() > 1e-6, "ll_pred must omit [EOS] unlike ll_many");
        assert!(matches!(m.ll_pred(&[&"\u{4e0a}".repeat(64)], k_sep), Some(Err(TinyLmError::TooLong))));
        // (2) PredCache reuse across growing prefix matches fresh scratch bit-for-bit
        let k_grow = format!("{k_sep}\u{4e0a}");
        let cached = bits(&m.ll_pred(&["\u{4e0b}", "\u{4e0c}"], &k_grow).unwrap().unwrap());
        m.forget_pred_prefix();
        let fresh = bits(&m.ll_pred(&["\u{4e0b}", "\u{4e0c}"], &k_grow).unwrap().unwrap());
        assert_eq!(cached, fresh, "v7 PredCache reuse must match fresh scratch bit-for-bit");
        // (3) key_for_pred & key_for_pred_chain keep non-EOS ctx - 1 budget:
        // at len = 55 (PRED_KEY_MAX), n = 8, keep = 55 == len (does not drop char 0)
        let before55: String = (0..55).map(|i| char::from_u32(0x4e00 + (i % 50)).unwrap()).collect();
        let kpred = m.key_for_pred(&before55, 8);
        let krerank = m.key_for_len(&before55, 8);
        assert_eq!(kpred.chars().count(), 55, "key_for_pred keeps ctx - 1 - 8 = 55 chars on v7");
        assert_eq!(krerank.chars().count(), 54, "key_for_len keeps ctx - 2 - 8 = 54 chars on v7");
        assert_eq!(kpred.chars().next(), before55.chars().next(), "key_for_pred must not drop char 0 at PRED_KEY_MAX=55, n=8");
        // At len = 60, n = 4, key_for_pred_chain keeps ctx - 1 - 4 = 59 chars while key_for_len keeps ctx - 2 - 4 = 58.
        let before60: String = (0..60).map(|i| char::from_u32(0x4e00 + (i % 50)).unwrap()).collect();
        let kchain = m.key_for_pred_chain(&before60, 4);
        let klen60 = m.key_for_len(&before60, 4);
        assert_eq!(kchain.chars().count(), 59, "key_for_pred_chain keeps ctx - 1 - 4 = 59 chars on v7");
        assert_eq!(klen60.chars().count(), 58, "key_for_len keeps ctx - 2 - 4 = 58 chars on v7");
        assert_eq!(kchain.chars().next(), before60.chars().nth(1));
        assert_eq!(klen60.chars().next(), before60.chars().nth(2));
    }

    /// SJTL0007 `V = 10,379` (`10379 % 64 = 11`, `10379 % 512 = 139`, `d = 512`): 0-ULP parity across Plain,
    /// Apple Route A (chunked vs whole-matrix SpeedFirst), Apple SME (vs scalar FMA), and `vvexpf` at `len = 10,379`.
    #[test]
    fn v7_v10379_logits_and_vforce_zero_ulp_parity() {
        let (n_layer, n_head, d, ctx, v) = (1usize, 8usize, 512usize, 16usize, 10_379usize);
        let bytes = random_file_v7(Store::Int8, n_layer, n_head, d, ctx, v, 14, 4);
        let m_plain = TinyLm::parse(&bytes).unwrap();
        for cands in [["一", "丁"], ["一丁", "丁一"]] {
            let expected = m_plain.rerank_ll_with(Backend::Plain, &cands, "七\0丄").unwrap();
            assert_eq!(bits(&m_plain.rerank_ll_kept(Backend::Plain, &cands, "七\0丄").unwrap()), bits(&expected));
        }
        let (at, scales) = match &m_plain.emb.w {
            Weights::Q8 { at, scales } => (*at, scales.as_slice()),
            Weights::F32(_) => panic!("expected Q8 emb"),
        };
        let emb_q = m_plain.raw.read_vec(at, v * d);
        let mut emb_f32 = vec![0f32; v * d];
        restore_rows(&emb_q, scales, d, &mut emb_f32);

        let bits32 = |s: &[f32]| -> Vec<u32> { s.iter().map(|x| x.to_bits()).collect() };
        let mut st = 0x7007_1037_9000_0001u64;
        let a_all: Vec<f32> = (0..65 * d).map(|_| rnd(&mut st, 1.5)).collect();

        #[cfg(target_vendor = "apple")]
        let m_ra = TinyLm::parse_with_route_a(&bytes).unwrap();
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        let m_sme = tinylm_sme::sme_available().then(|| TinyLm::parse_with_sme(&bytes).unwrap());

        for &m in &[1usize, 2, 17, 65] {
            let a = &a_all[..m * d];
            let mut ref_plain = vec![0.0f32; m * v];
            assert!(gemm_q8(selected_kernel(), a, &emb_q, scales, &mut ref_plain, (m, d, v), true));
            let mut got_plain = vec![0.0f32; m * v];
            m_plain.mul_logits(Backend::Plain, a, &mut got_plain, (m, d, v));
            assert_eq!(bits32(&got_plain), bits32(&ref_plain), "V=10379 Plain mismatch m={m}");

            #[cfg(target_vendor = "apple")]
            {
                let mut ref_ra = vec![0.0f32; m * v];
                gemm(Backend::Accelerate, a, &emb_f32, &mut ref_ra, (m, d, v), true);
                let mut got_ra = vec![0.0f32; m * v];
                m_ra.mul_logits(Backend::Accelerate, a, &mut got_ra, (m, d, v));
                assert_eq!(bits32(&got_ra), bits32(&ref_ra), "V=10379 RouteA chunked vs whole-matrix mismatch m={m}");
            }

            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            if let Some(ref sme) = m_sme {
                let mut ref_sme = vec![0.0f32; m * v];
                scalar_fma_trans_b_q8(a, &emb_q, scales, &mut ref_sme, (m, d, v));
                let mut got_sme = vec![0.0f32; m * v];
                sme.mul_logits(Backend::Accelerate, a, &mut got_sme, (m, d, v));
                assert_eq!(bits32(&got_sme), bits32(&ref_sme), "V=10379 SME mismatch m={m}");
            }
        }

        // Apple vForce vvexpf row-count independence at odd V = 10,379
        #[cfg(target_vendor = "apple")]
        {
            let row0: Vec<f32> = (0..v).map(|i| -((i % 17) as f32) * 0.25).collect();
            let mut one = vec![0.0f32; v];
            exp_into(Backend::Accelerate, &row0, &mut one);
            let two_in = [row0.as_slice(), row0.as_slice()].concat();
            let mut two = vec![0.0f32; 2 * v];
            exp_into(Backend::Accelerate, &two_in, &mut two);
            assert_eq!(bits32(&one), bits32(&two[..v]), "vvexpf V=10379 row 0 mismatch");
            assert_eq!(bits32(&one), bits32(&two[v..]), "vvexpf V=10379 row 1 mismatch");
        }
    }
}

/// docs/spec/semantic-rerank.md §2.4 and the LINUX-MT-2 design page §9: the row-split pool. These call the split product directly on a pool
/// of their own (passed in), not through `Backend::DEFAULT`, so they run on every platform, Apple included, and never touch the process's
/// pool (`get_or_build`; the two tests that need it are in `ffi`, in child processes).
#[cfg(test)]
mod rowpool_tests {
    use super::rowpool::{self, test_hooks, test_hooks::CallInject, Pool};
    use super::{gemm_q8, restore_rows, selected_kernel, Kernel};
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    /// The bits left in `c`'s guard bands; any other value there means a write outside `c`.
    const GUARD: u32 = 0x7fa5_5a5a;

    /// The test framework has no timeout: a hung pool test aborts the test binary after `secs` instead of running into the CI job's limit.
    struct Watchdog(Arc<AtomicBool>);
    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }
    fn watchdog(what: &'static str, secs: u64) -> Watchdog {
        let done = Arc::new(AtomicBool::new(false));
        let d = Arc::clone(&done);
        std::thread::spawn(move || {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(secs) {
                if d.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // a test that ended during the last sleep is not a hang
            if d.load(Relaxed) {
                return;
            }
            eprintln!("rowpool test {what}: no end after {secs} s, aborting");
            std::process::abort();
        });
        Watchdog(done)
    }

    fn lcg(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state >> 33
    }
    fn rnd(state: &mut u64, s: f32) -> f32 {
        ((lcg(state) >> 7) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * s
    }

    /// a (m x k), int8 b (k x n) with its k scales, and c0 (m x n, the bias rows), from a fixed seed.
    struct Mats {
        a: Vec<f32>,
        bq: Vec<u8>,
        sc: Vec<f32>,
        c0: Vec<f32>,
        dims: (usize, usize, usize),
    }
    fn mats((m, k, n): (usize, usize, usize), seed: u64) -> Mats {
        let mut st = seed;
        Mats {
            a: (0..m * k).map(|_| rnd(&mut st, 1.0)).collect(),
            bq: (0..k * n).map(|_| (rnd(&mut st, 128.0) as i32).clamp(-128, 127) as i8 as u8).collect(),
            sc: (0..k).map(|_| rnd(&mut st, 0.01).abs() + 1e-4).collect(),
            c0: (0..m * n).map(|_| rnd(&mut st, 0.5)).collect(),
            dims: (m, k, n),
        }
    }

    fn bits(c: &[f32]) -> Vec<u32> {
        c.iter().map(|x| x.to_bits()).collect()
    }

    /// The single-thread product.
    fn one(x: &Mats) -> Vec<u32> {
        let mut c = x.c0.clone();
        assert!(gemm_q8(selected_kernel(), &x.a, &x.bq, &x.sc, &mut c, x.dims, false));
        bits(&c)
    }

    /// The split product on unguarded copies.
    fn split(pool: &Pool, x: &Mats) -> Vec<u32> {
        let mut c = x.c0.clone();
        assert!(pool.gemm_q8(selected_kernel(), &x.a, &x.bq, &x.sc, &mut c, x.dims));
        bits(&c)
    }

    /// The split product with every input in the middle of a larger buffer: a and the scales between NaN (a read outside them puts a NaN
    /// in c), b between -128 bytes, c between the guard pattern (checked unchanged).
    fn split_guarded(pool: &Pool, x: &Mats, pad: usize) -> Vec<u32> {
        let ga = [vec![f32::NAN; pad], x.a.clone(), vec![f32::NAN; pad]].concat();
        let gq = [vec![0x80u8; pad], x.bq.clone(), vec![0x80u8; pad]].concat();
        let gs = [vec![f32::NAN; pad], x.sc.clone(), vec![f32::NAN; pad]].concat();
        let g = f32::from_bits(GUARD);
        let mut gc = [vec![g; pad], x.c0.clone(), vec![g; pad]].concat();
        let n = x.c0.len();
        assert!(pool.gemm_q8(
            selected_kernel(),
            &ga[pad..pad + x.a.len()],
            &gq[pad..pad + x.bq.len()],
            &gs[pad..pad + x.sc.len()],
            &mut gc[pad..pad + n],
            x.dims
        ));
        assert!(gc[..pad].iter().chain(&gc[pad + n..]).all(|v| v.to_bits() == GUARD), "a segment wrote outside c, dims {:?}", x.dims);
        let out = &gc[pad..pad + n];
        assert!(out.iter().all(|v| !v.is_nan()), "a segment read outside a or the scales, dims {:?}", x.dims);
        bits(out)
    }

    /// The four shapes of the shipped model's not-transposed products (qkv, proj, fc1, fc2), (k, n).
    const SHIPPED: [(usize, usize); 4] = [(512, 1536), (512, 512), (512, 2048), (2048, 512)];

    /// Bit for bit the single-thread product: m = 1, 15 (below the split), 16, 17, 31 and 263 (not multiples of 4), 72, 264 (the longest
    /// left context's rows) and 1,003, on the four shipped shapes, with guard bands. A debug build (slow scalar arithmetic) runs every m on
    /// proj and m = 16, 17 on the three larger shapes; a release build runs every m on every shape. Both builds run on CI.
    #[test]
    fn the_split_product_is_the_single_thread_product_bit_for_bit() {
        let _w = watchdog("bit for bit", 600);
        let pool = rowpool::test_pool();
        let ms = [1usize, 15, 16, 17, 31, 72, 263, 264, 1003];
        let mut cases = 0;
        for (s, &(k, n)) in SHIPPED.iter().enumerate() {
            for &m in &ms {
                if cfg!(debug_assertions) && (k, n) != (512, 512) && m != 16 && m != 17 {
                    continue;
                }
                let x = mats((m, k, n), 0x5eed ^ ((s as u64) << 32) ^ m as u64);
                assert!(split_guarded(&pool, &x, 64 + m % 16) == one(&x), "split vs one thread, m={m} k={k} n={n}");
                cases += 1;
            }
        }
        println!("rowpool bit for bit: {cases} products, kernel {:?}", selected_kernel());
    }

    /// The restored-f32 view agrees too: the split product on int8 b equals the single-thread product on the f32 b it restores to.
    #[test]
    fn the_split_product_matches_the_restored_f32_product() {
        let _w = watchdog("restored f32", 120);
        let pool = rowpool::test_pool();
        let x = mats((40, 64, 48), 7);
        let mut bx = vec![0f32; 64 * 48];
        restore_rows(&x.bq, &x.sc, 48, &mut bx);
        let mut want = x.c0.clone();
        assert!(super::gemm_kernel(Kernel::Scalar, &x.a, &bx, &mut want, x.dims, false));
        // the scalar kernel defines the bits every kernel gives (kernels_agree_bit_for_bit)
        assert!(split(&pool, &x) == bits(&want));
    }

    /// 1,000 products in a row on one pool, then two calling threads at once with hundreds each: every result bit for bit, no deadlock.
    #[test]
    fn the_pool_holds_under_sequential_and_concurrent_load() {
        let _w = watchdog("stress", 300);
        let pool: &'static Pool = Box::leak(Box::new(rowpool::test_pool()));
        let sets: Vec<(Mats, Vec<u32>)> = (0..8u64).map(|i| mats((16 + 3 * i as usize, 64, 48), 100 + i)).map(|x| {
            let w = one(&x);
            (x, w)
        }).collect();
        for i in 0..1000 {
            let (x, want) = &sets[i % sets.len()];
            assert!(split(pool, x) == *want, "sequential call {i}");
        }
        let sets = Arc::new(sets);
        let start = Arc::new(Barrier::new(2));
        let hs: Vec<_> = (0..2)
            .map(|t| {
                let (sets, start) = (Arc::clone(&sets), Arc::clone(&start));
                std::thread::spawn(move || {
                    start.wait();
                    for i in 0..400 {
                        let (x, want) = &sets[(i * 3 + t) % sets.len()];
                        assert!(split(pool, x) == *want, "thread {t} call {i}");
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().expect("a calling thread failed");
        }
    }

    /// I1 (design §9): the caller's own segment panics at once while every worker segment waits 50 ms before computing. The call must not
    /// unwind before the three worker segments have finished, and nothing may write `c` after it has: a late-write sentinel fills `c`
    /// after the unwind and checks it 60 ms later.
    #[cfg(panic = "unwind")]
    #[test]
    fn a_panicking_caller_waits_for_every_worker_segment() {
        let _w = watchdog("I1", 120);
        let pool = rowpool::test_pool();
        let x = mats((64, 64, 48), 11);
        let mut c = x.c0.clone();
        test_hooks::set(CallInject { caller_panic: true, job_before: [50; 3], ..CallInject::default() });
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.gemm_q8(selected_kernel(), &x.a, &x.bq, &x.sc, &mut c, x.dims)));
        test_hooks::set(CallInject::default());
        assert!(r.is_err(), "the caller's panic comes back");
        assert_eq!(test_hooks::last_written(), Some(3), "every worker segment had finished when the call unwound");
        let pattern = f32::from_bits(GUARD);
        c.fill(pattern);
        std::thread::sleep(Duration::from_millis(60));
        assert!(c.iter().all(|v| v.to_bits() == GUARD), "a worker wrote c after the call had returned");
        // and the pool still works
        assert!(split(&pool, &x) == one(&x));
    }

    /// The same with the workers delayed after computing (before they count their job): the call still returns only after all three.
    #[cfg(panic = "unwind")]
    #[test]
    fn a_worker_slow_to_report_is_waited_for() {
        let _w = watchdog("slow report", 120);
        let pool = rowpool::test_pool();
        let x = mats((48, 64, 48), 12);
        test_hooks::set(CallInject { job_after: [30, 10, 50], caller_before_wait: 5, ..CallInject::default() });
        let got = split(&pool, &x);
        test_hooks::set(CallInject::default());
        assert_eq!(test_hooks::last_written(), Some(3));
        assert!(got == one(&x));
    }

    /// A worker segment's panic makes the call panic (after every segment finished), with a fixed message and no content of the payload.
    #[cfg(panic = "unwind")]
    #[test]
    fn a_worker_panic_comes_back_as_the_callers_panic() {
        let _w = watchdog("worker panic", 120);
        let pool = rowpool::test_pool();
        let x = mats((32, 64, 48), 13);
        test_hooks::set(CallInject { job_panic: 0b010, job_before: [20, 0, 20], ..CallInject::default() });
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| split(&pool, &x)));
        test_hooks::set(CallInject::default());
        let payload = r.expect_err("a worker's panic comes back");
        let msg = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("");
        assert_eq!(msg, "rowpool: a worker segment panicked");
        assert_eq!(test_hooks::last_written(), Some(2), "the two other segments finished before the call came back");
    }

    /// More panicking segments than there are workers, call after call: no worker dies, the pool still finishes work.
    #[cfg(panic = "unwind")]
    #[test]
    fn workers_survive_repeated_panics() {
        let _w = watchdog("repeated panics", 120);
        let pool = rowpool::test_pool();
        let x = mats((20, 64, 48), 14);
        test_hooks::set(CallInject { job_panic: 0b111, ..CallInject::default() });
        for i in 0..5 {
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| split(&pool, &x))).is_err(), "call {i}");
        }
        test_hooks::set(CallInject::default());
        for _ in 0..20 {
            assert!(split(&pool, &x) == one(&x));
        }
    }

    /// Two callers on one pool, only one of them injecting panics: the other's results are all bit for bit, every call of the first fails.
    #[cfg(panic = "unwind")]
    #[test]
    fn a_panic_touches_only_its_own_call() {
        let _w = watchdog("isolation", 300);
        let pool: &'static Pool = Box::leak(Box::new(rowpool::test_pool()));
        let x = Arc::new(mats((36, 64, 48), 15));
        let want = Arc::new(one(&x));
        let start = Arc::new(Barrier::new(2));
        let bad = {
            let (x, start) = (Arc::clone(&x), Arc::clone(&start));
            std::thread::spawn(move || {
                test_hooks::set(CallInject { job_panic: 0b001, job_before: [1, 0, 0], ..CallInject::default() });
                start.wait();
                (0..150).filter(|_| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| split(pool, &x))).is_err()).count()
            })
        };
        let good = {
            let (x, want, start) = (Arc::clone(&x), Arc::clone(&want), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                (0..150).filter(|_| split(pool, &x) == *want).count()
            })
        };
        assert_eq!(bad.join().expect("panicking caller"), 150, "every injected call failed");
        assert_eq!(good.join().expect("clean caller"), 150, "every clean call was bit for bit");
    }

    /// Two callers, fixed-seed random pauses at every injection point and a panic in about one call in five (a worker's or the caller's):
    /// hundreds of rounds, every call that did not inject a panic bit for bit, none hangs (the watchdog).
    #[cfg(panic = "unwind")]
    #[test]
    fn interleaved_calls_with_random_pauses_and_panics() {
        let _w = watchdog("interleave", 300);
        let pool: &'static Pool = Box::leak(Box::new(rowpool::test_pool()));
        let x = Arc::new(mats((28, 64, 48), 16));
        let want = Arc::new(one(&x));
        let hs: Vec<_> = (0..2u64)
            .map(|t| {
                let (x, want) = (Arc::clone(&x), Arc::clone(&want));
                std::thread::spawn(move || {
                    let mut st = 0xC0FFEE ^ t;
                    let (mut ok, mut failed) = (0, 0);
                    for _ in 0..250 {
                        let mut inj = CallInject::default();
                        for j in 0..3 {
                            inj.job_before[j] = lcg(&mut st) % 3;
                            inj.job_after[j] = lcg(&mut st) % 3;
                        }
                        inj.caller_after_push = lcg(&mut st) % 3;
                        inj.caller_before_wait = lcg(&mut st) % 2;
                        let roll = lcg(&mut st) % 10;
                        if roll == 0 {
                            inj.caller_panic = true;
                        } else if roll == 1 {
                            inj.job_panic = 1 << (lcg(&mut st) % 3);
                        }
                        let panics = inj.caller_panic || inj.job_panic != 0;
                        test_hooks::set(inj);
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| split(pool, &x)));
                        match (panics, r) {
                            (false, Ok(got)) => {
                                assert!(got == *want, "thread {t}: a clean call differs");
                                ok += 1;
                            }
                            (true, Err(_)) => failed += 1,
                            (p, r) => panic!("thread {t}: injected panic {p}, call ok {}", r.is_ok()),
                        }
                    }
                    test_hooks::set(CallInject::default());
                    (ok, failed)
                })
            })
            .collect();
        for h in hs {
            let (ok, failed) = h.join().expect("an interleaving thread failed");
            assert!(ok > 150 && failed > 10, "the mix ran: {ok} clean, {failed} injected");
        }
    }

    /// A pool whose workers cannot be started is `None` (not a panic, not a half-built pool). Only `build` with a failing spawn: the
    /// process's pool and its counter are not touched (the engine-level case runs in a child process, in `ffi`).
    #[test]
    fn a_pool_that_cannot_start_is_none() {
        assert!(rowpool::failing_build().is_none());
    }

    /// Below 16 rows, and outside any scope, nothing goes to a pool.
    #[test]
    fn small_products_and_no_scope_stay_on_the_calling_thread() {
        let _w = watchdog("small", 60);
        let pool = rowpool::test_pool();
        let x = mats((15, 64, 48), 17);
        test_hooks::set(CallInject { job_panic: 0b111, ..CallInject::default() });
        // 15 rows never reach a worker, so the injected worker panics never fire
        assert!(split(&pool, &x) == one(&x));
        test_hooks::set(CallInject::default());
        assert!(rowpool::scope(None, rowpool::current).is_none());
    }
}
