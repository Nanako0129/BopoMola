//! S3a C ABI (docs/spec/c-abi.md §1) over `engine::Engine`; declarations in `core/include/shanjie.h`.
//! R2: every export runs under `catch_unwind` with a silent panic hook; errors are codes only, never text.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(panic = "abort")]
compile_error!("C ABI requires panic=unwind");

use crate::engine::{AssetMode, Engine, EngineError, Key, KeyKind, Layout, Output, PredJob, PredResult, RerankJob, RerankResult, ResetMode, Shared, UserWordsPage, PACK_ALL};
use crate::lm::Profile;
use crate::tinylm::RerankLevel;
use crate::user_store::{Refused, Why};
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, Once, PoisonError};

pub const SHANJIE_OK: i32 = 0;
pub const SHANJIE_ERR_NULL: i32 = 1;
pub const SHANJIE_ERR_INVALID: i32 = 2;
pub const SHANJIE_ERR_LOAD: i32 = 3;
pub const SHANJIE_ERR_INTERNAL: i32 = 4;
/// docs/spec/semantic-rerank.md §7: `shanjie_engine_rerank_apply` changed nothing (stale, not run, already applied, every stretch kept its first);
/// docs/spec/prediction.md §12.3: so does `shanjie_engine_pred_apply` (stale, not run, already applied, the row not owed any more).
/// docs/spec/user-words.md §3.1: and `shanjie_engine_user_word_add` where nothing may be learned from the text.
pub const SHANJIE_NO_CHANGE: i32 = 5;
/// docs/spec/c-abi.md §4.1, `shanjie_engine_user_word_*` only: as many words, or as many bytes, as the file may hold.
pub const SHANJIE_FULL: i32 = 6;
/// The file of the user's words is not open, or it can be neither read nor written.
pub const SHANJIE_UNAVAILABLE: i32 = 7;
/// The list is not the one the caller was shown.
pub const SHANJIE_STALE: i32 = 8;

/// Holds a typed character, so no `Debug` (R2).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShanjieKey {
    pub kind: u32,
    pub ch: u32,
    pub modifiers: u32,
}

#[repr(C)]
pub struct ShanjieOutput {
    pub handled: i32,
    pub commit: *const c_char,
    pub preedit: *const c_char,
    pub cursor_utf16: u32,
    pub candidate_count: u32,
    pub candidates: *const *const c_char,
    pub candidate_selected: i32,
    pub candidate_columns: u32,
    pub candidate_first: u32,
    pub candidate_total: u32,
    /// Appended last (docs/spec/macos-shell.md §8.6.2): 0 horizontal or none, 1 vertical candidate window, 2 vertical prediction row.
    pub candidate_vertical: u32,
    /// Appended last (docs/spec/english-mixed.md §4.6): the open English run in `preedit`, UTF-16 start and length; both 0 without a run.
    pub english_run_utf16_start: u32,
    pub english_run_utf16_len: u32,
    /// Appended last (docs/spec/windows-tip.md §3.10, §4.4): the active word/span in `preedit`, UTF-16 start and length; both 0 when empty.
    pub active_span_utf16_start: u32,
    pub active_span_utf16_len: u32,
    /// Appended last (docs/spec/keys-and-composition.md §4.1.6): the labels of the numbered cells, 0 the digits 1-9, 1 `asdfghjkl`.
    pub candidate_keys: u32,
    /// Appended last (docs/spec/keys-and-composition.md §4.1.7): 1 while a part of the composition is marked; the active span is that part.
    pub user_word_marking: u32,
    /// Appended last: what Enter did with the marked word, `MarkedWord` (1 to 7), in the output of that key alone; 0 in every other.
    pub user_word_result: u32,
}

/// Opaque to C.
pub struct ShanjieEngine(Engine);

/// Opaque to C (docs/spec/semantic-rerank.md §7): a rerank job and the result `shanjie_rerank_run` leaves in it, taken by the first apply.
/// The job and the result are owned data only (no engine borrow), so the job outlives the engine. Holds candidate text: no
/// `Debug`. Only shared references are ever made to it, and the result sits behind the mutex, so even a shell that broke the
/// one-thread-at-a-time rule could not race on the result.
pub struct ShanjieRerankJob {
    job: RerankJob,
    result: Mutex<Option<RerankResult>>,
}

// Send and Sync from the field types, never from an `unsafe impl`.
const _: () = {
    fn send_sync<T: Send + Sync>() {}
    #[allow(dead_code)]
    fn assertion() {
        send_sync::<ShanjieRerankJob>();
        send_sync::<ShanjiePredJob>();
    }
};

/// Opaque to C (docs/spec/prediction.md §12.6): a prediction row's job and the result `shanjie_pred_run` leaves in it, taken by the first apply. Owned data
/// only, like `ShanjieRerankJob`, so the job outlives the engine; holds typed text: no `Debug`.
pub struct ShanjiePredJob {
    job: PredJob,
    result: Mutex<Option<PredResult>>,
}

/// Opaque to C (docs/spec/c-abi.md §5.4): the parts of an engine a new engine can reuse (`shanjie_engine_share`, `shanjie_engine_new_shared`).
/// Owned data only (no engine borrow, no user input), never changed after it is made, so it outlives the engine and several `new_shared`
/// calls may read it. No `Debug`: it holds the data folder's path, which no log may carry.
pub struct ShanjieShared(Shared);

// Send and Sync from the field types (an `Arc` of the model and tables, a path), never from an `unsafe impl` on
// `ShanjieShared` or `Engine`. Beneath `ShanjieShared`, `core/src/mmap.rs` holds two `unsafe impl Send + Sync`
// primitives: `mmap::Mapped` (cross-platform: Unix `mmap` and Windows `MapViewOfFile`, persistent read-only map of
// `tinylm.sjtl`, docs/spec/c-abi.md §5.4) and `mmap::AnonBuf<T>` (Unix-only `#[cfg(unix)]` exclusively owned
// `MAP_PRIVATE | MAP_ANON` slice unmapped on `Drop`; non-Unix/Windows uses safe owned `Box<[T]>`, backing Unix
// `TinyLm::Scratch`, `BlockCache` shard buffers, `PagedF64`/`PagedU32` tables, `reading::MultiRows` and `OneSyllable::ids`). The 8 block-cached
// lexicon/model/index assets (`BlockFile`) share O(1) open fds safely via `Arc<File>`, and the small model's
// purgeable slabs (Apple) are `Send + Sync` from their `Mutex` of plain integers.
const _: () = {
    fn send_sync<T: Send + Sync>() {}
    fn send<T: Send>() {}
    #[allow(dead_code)]
    fn assertion() {
        send_sync::<ShanjieShared>();
        send::<Engine>();
    }
};

/// What a `*mut ShanjieOutput` really points to: the C struct first (repr(C) => offset 0), then the
/// buffers it points into. Moving a CString / Vec does not move its heap buffer.
#[repr(C)]
struct OwnedOutput {
    out: ShanjieOutput,
    _strings: Vec<CString>,
    _ptrs: Vec<*const c_char>,
}

fn quiet_panics() {
    static ONCE: Once = Once::new();
    #[cfg(test)]
    if std::env::var_os(tests::DEFAULT_HOOK_ENV).is_some() {
        return; // positive control only (docs/spec/c-abi.md §9)
    }
    ONCE.call_once(|| std::panic::set_hook(Box::new(|_| {})));
}

/// Silent hook + catch_unwind; a panic becomes code 4.
fn guard(f: impl FnOnce() -> i32) -> i32 {
    quiet_panics();
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(SHANJIE_ERR_INTERNAL)
}

/// Sets `*out = NULL` when `out` is non-NULL; false when `out` is NULL.
///
/// # Safety
/// `out` is NULL or valid for one pointer write.
unsafe fn clear_out<T>(out: *mut *mut T) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: non-NULL and writable per the caller contract (docs/spec/c-abi.md §1).
    unsafe { *out = ptr::null_mut() };
    true
}

fn to_key(k: ShanjieKey) -> Option<Key> {
    let kind = KeyKind::from_code(k.kind)?;
    let ch = match kind {
        KeyKind::Char => char::from_u32(k.ch)?,
        KeyKind::Keypad => {
            let c = char::from_u32(k.ch)?;
            if !matches!(c, '0'..='9' | '.' | '+' | '-' | '*' | '/' | '=') {
                return None;
            }
            c
        }
        _ => '\0',
    };
    Some(Key { kind, ch, modifiers: k.modifiers })
}

/// Copies an engine output into C-owned memory; `None` when a string holds an interior NUL.
fn to_c(o: Output) -> Option<*mut ShanjieOutput> {
    let mut strings = Vec::with_capacity(2 + o.candidates.len());
    strings.push(CString::new(o.commit).ok()?);
    strings.push(CString::new(o.preedit).ok()?);
    for c in o.candidates {
        strings.push(CString::new(c).ok()?);
    }
    let ptrs: Vec<*const c_char> = strings[2..].iter().map(|s| s.as_ptr()).collect();
    let out = ShanjieOutput {
        handled: o.handled as i32,
        commit: strings[0].as_ptr(),
        preedit: strings[1].as_ptr(),
        cursor_utf16: o.cursor_utf16,
        candidate_count: u32::try_from(ptrs.len()).ok()?,
        candidates: if ptrs.is_empty() { ptr::null() } else { ptrs.as_ptr() },
        candidate_selected: match o.selected {
            Some(s) => i32::try_from(s).ok()?,
            None => -1,
        },
        candidate_columns: o.columns,
        candidate_first: o.first,
        candidate_total: o.total,
        candidate_vertical: o.vertical,
        english_run_utf16_start: o.english_run_utf16_start,
        english_run_utf16_len: o.english_run_utf16_len,
        active_span_utf16_start: o.active_span_utf16_start,
        active_span_utf16_len: o.active_span_utf16_len,
        candidate_keys: o.candidate_keys,
        user_word_marking: u32::from(o.user_word_marking),
        user_word_result: o.user_word_result.map_or(0, |r| r as u32),
    };
    Some(Box::into_raw(Box::new(OwnedOutput { out, _strings: strings, _ptrs: ptrs })).cast())
}

/// `emit_open` for every function that may send text or empty the composition outside `Engine::key` and `Engine::pick`, which close their own call
/// before they plan the prediction row (`Engine::close_call`, docs/spec/privacy.md §5.2).
///
/// # Safety
/// As `emit_open`.
unsafe fn emit(e: &mut Engine, o: Output, out: *mut *mut ShanjieOutput) -> i32 {
    e.close_call(!o.commit.is_empty());
    // SAFETY: forwarded caller contract.
    unsafe { emit_open(o, out) }
}

/// # Safety
/// `out` is NULL or valid for one pointer write; `o` came from the engine.
unsafe fn emit_open(o: Output, out: *mut *mut ShanjieOutput) -> i32 {
    match to_c(o) {
        Some(p) => {
            // SAFETY: `out` was checked non-NULL by `clear_out` in the caller.
            unsafe { *out = p };
            SHANJIE_OK
        }
        None => SHANJIE_ERR_INTERNAL,
    }
}

/// The keyboard layout of a code of `shanjie.h`; `None` out of range.
fn layout_of(code: u32) -> Option<Layout> {
    [Layout::Standard, Layout::Eten, Layout::Flypy, Layout::Pinyin].get(code as usize).copied()
}

/// docs/spec/c-abi.md §1: after code 4 the engine is reset (discard), except as §4.3 says. A panic inside the reset itself is swallowed.
///
/// # Safety
/// `engine` is NULL or a live handle from `shanjie_engine_new`.
unsafe fn discard(engine: *mut ShanjieEngine) {
    if engine.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        e.reset(ResetMode::Discard);
    }));
}

/// # Safety
/// `data_dir` is NULL or a NUL-terminated string; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_new(
    data_dir: *const c_char,
    layout: u32,
    out: *mut *mut ShanjieEngine,
) -> i32 {
    // SAFETY: forwarded caller contract; mask 0 ignores the NULL packs_dir.
    unsafe { shanjie_engine_new_packs(data_dir, layout, std::ptr::null(), 0, out) }
}

/// Like `shanjie_engine_new`, with word packs (docs/spec/lexicon-and-packs.md §4.1, §4.2): `packs_dir` holds the pack
/// files and `packs` is the bit mask of the packs to enable (bit 0 ACG, 1 quotes, 2 IT, 3 meme, 4 beauty, 5 medical, 6 legal; `shanjie.h` has the list). Mask 0 ignores `packs_dir` (may be
/// NULL) and is exactly `shanjie_engine_new`. A pack whose file is missing contributes nothing. A bit outside
/// the known ones returns 2.
///
/// # Safety
/// `data_dir` is NULL or a NUL-terminated string; `packs_dir` is NULL (mask 0 only) or a NUL-terminated
/// string; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_new_packs(
    data_dir: *const c_char,
    layout: u32,
    packs_dir: *const c_char,
    packs: u32,
    out: *mut *mut ShanjieEngine,
) -> i32 {
    guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || data_dir.is_null() || (packs != 0 && packs_dir.is_null()) {
            return SHANJIE_ERR_NULL;
        }
        let Some(layout) = layout_of(layout) else {
            return SHANJIE_ERR_INVALID;
        };
        if packs & !PACK_ALL != 0 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(dir) = unsafe { CStr::from_ptr(data_dir) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        let pdir = if packs == 0 {
            None
        } else {
            // SAFETY: non-NULL (checked above), NUL-terminated per the caller contract.
            let Ok(p) = unsafe { CStr::from_ptr(packs_dir) }.to_str() else {
                return SHANJIE_ERR_INVALID;
            };
            Some((Path::new(p), packs))
        };
        // docs/spec/c-abi.md §5.6: the process-wide mode is read once here and kept on the engine.
        let mode = AssetMode::from_u32(ASSET_MODE.load(Ordering::Relaxed)).unwrap_or_default();
        match Engine::new_with_mode(Path::new(dir), layout, pdir, mode) {
            Ok(e) => {
                // SAFETY: `out` checked non-NULL above.
                unsafe { *out = Box::into_raw(Box::new(ShanjieEngine(e))) };
                SHANJIE_OK
            }
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    })
}

/// docs/spec/c-abi.md §5.6: the load mode engines created from now on by `shanjie_engine_new` / `shanjie_engine_new_packs` take. Starts at 0
/// (`MemoryFirst`), whatever the shell's product default is.
static ASSET_MODE: AtomicU32 = AtomicU32::new(AssetMode::MemoryFirst as u32);

/// docs/spec/c-abi.md §5.6: sets the process-wide load mode for engines created afterwards (0 memory first, 1 speed first). Any thread.
/// 0 on success; 2 for another value, and for 1 on iOS (the keyboard extension stays memory first), the value unchanged. Engines that exist
/// keep their own mode.
#[no_mangle]
pub extern "C" fn shanjie_set_asset_mode(mode: u32) -> i32 {
    guard(|| {
        let Some(m) = AssetMode::from_u32(mode) else {
            return SHANJIE_ERR_INVALID;
        };
        if cfg!(target_os = "ios") && m != AssetMode::MemoryFirst {
            return SHANJIE_ERR_INVALID;
        }
        ASSET_MODE.store(m as u32, Ordering::Relaxed);
        SHANJIE_OK
    })
}

/// docs/spec/c-abi.md §5.6: the process-wide load mode `shanjie_set_asset_mode` last set (0 at start). Any thread.
#[no_mangle]
pub extern "C" fn shanjie_asset_mode() -> u32 {
    // Cannot panic; `guard` keeps the rule that every export runs under it. A caught panic (code 4) is not a mode, so it reads as 0.
    match guard(|| ASSET_MODE.load(Ordering::Relaxed) as i32) {
        1 => 1,
        _ => 0,
    }
}

/// docs/spec/c-abi.md §5.6: the load mode `engine` was created with (0 memory first, 1 speed first); 0 for NULL. Same thread rule as the
/// other engine calls (§5.2).
///
/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_asset_mode(engine: *const ShanjieEngine) -> u32 {
    let rc = guard(|| {
        if engine.is_null() {
            return 0;
        }
        // SAFETY: live handle per the caller contract; a shared reference only.
        unsafe { &(*engine).0 }.asset_mode() as i32
    });
    match rc {
        1 => 1,
        _ => 0,
    }
}

/// docs/spec/c-abi.md §5.4: takes the reusable parts of `engine` (only `Arc`s are copied, no file is read). Call it on the engine's own thread.
/// 1 for NULL; 3 when the engine has no n-gram model loaded (nothing to share); `*out` is NULL on any non-zero code. The caller frees the handle
/// with `shanjie_shared_free` exactly once.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_share(engine: *mut ShanjieEngine, out: *mut *mut ShanjieShared) -> i32 {
    guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, on its own thread (docs/spec/c-abi.md §5.2).
        let Some(s) = unsafe { &(*engine).0 }.share() else {
            return SHANJIE_ERR_LOAD;
        };
        // SAFETY: `out` checked non-NULL above.
        unsafe { *out = Box::into_raw(Box::new(ShanjieShared(s))) };
        SHANJIE_OK
    })
}

/// docs/spec/c-abi.md §5.4: `shanjie_engine_new_packs` (the data folder is the source engine's) followed by `load_lm`, `load_tinylm` and
/// `load_colloquial`, with the parts of `shared` in place of what those read. Any thread. Every step must succeed: any failure returns
/// non-zero with `*out` NULL and no engine. Codes as `shanjie_engine_new_packs` (1, 2, 3, 4).
///
/// # Safety
/// `shared` is NULL or a handle from `shanjie_engine_share` not yet freed and not freed while this call runs; `packs_dir` is NULL (mask 0 only) or
/// a NUL-terminated string; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_new_shared(
    shared: *const ShanjieShared,
    layout: u32,
    packs_dir: *const c_char,
    packs: u32,
    out: *mut *mut ShanjieEngine,
) -> i32 {
    guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || shared.is_null() || (packs != 0 && packs_dir.is_null()) {
            return SHANJIE_ERR_NULL;
        }
        let Some(layout) = layout_of(layout) else {
            return SHANJIE_ERR_INVALID;
        };
        if packs & !PACK_ALL != 0 {
            return SHANJIE_ERR_INVALID;
        }
        let pdir = if packs == 0 {
            None
        } else {
            // SAFETY: non-NULL (checked above), NUL-terminated per the caller contract.
            let Ok(p) = unsafe { CStr::from_ptr(packs_dir) }.to_str() else {
                return SHANJIE_ERR_INVALID;
            };
            Some((Path::new(p), packs))
        };
        // SAFETY: live handle per the caller contract; a shared reference only.
        match Engine::new_shared(unsafe { &(*shared).0 }, layout, pdir) {
            Ok(e) => {
                // SAFETY: `out` checked non-NULL above.
                unsafe { *out = Box::into_raw(Box::new(ShanjieEngine(e))) };
                SHANJIE_OK
            }
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    })
}

/// Any thread; NULL does nothing. Only after every `shanjie_engine_new_shared` that uses it has returned.
///
/// # Safety
/// `shared` is NULL or a handle from `shanjie_engine_share` not yet freed, not in use by another call.
#[no_mangle]
pub unsafe extern "C" fn shanjie_shared_free(shared: *mut ShanjieShared) {
    guard(|| {
        if !shared.is_null() {
            // SAFETY: allocated by `Box::into_raw` in `shanjie_engine_share`, freed once (header).
            drop(unsafe { Box::from_raw(shared) });
        }
        SHANJIE_OK
    });
}

/// # Safety
/// `engine` is NULL or a handle from `shanjie_engine_new` not yet freed.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_free(engine: *mut ShanjieEngine) {
    guard(|| {
        if !engine.is_null() {
            // SAFETY: allocated by `Box::into_raw` in `shanjie_engine_new`, freed once (docs/spec/c-abi.md §1).
            drop(unsafe { Box::from_raw(engine) });
        }
        SHANJIE_OK
    });
}

/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_key(
    engine: *mut ShanjieEngine,
    key: ShanjieKey,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let Some(k) = to_key(key) else { return SHANJIE_ERR_INVALID };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.key(k) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit_open(o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Maximum UTF-8 byte length accepted by `shanjie_engine_insert_symbol` (`WIN-PUNCT-KEYPAD-1` §2.3, `[F5]`).
pub const SHANJIE_SYMBOL_MAX_UTF8: usize = 32;

/// Inserts a punctuation/symbol string directly into the composition (or commits it directly when idle)
/// without learning the symbol itself (`WIN-PUNCT-KEYPAD-1` §2.3, `[F5]`).
///
/// Strict validation order:
/// 1. `clear_out(out)` sets `*out = NULL` whenever `out` is non-NULL; returns `1` if `out`, `engine`, or `utf8` is NULL.
/// 2. Returns `2` when `len == 0 || len > 32` strictly BEFORE `slice::from_raw_parts` (zero UB even for `usize::MAX`).
/// 3. Validates UTF-8, `1..=8` scalars, `1..=16` UTF-16 code units, and rejects all C0/DEL/C1 controls,
///    `U+2028`/`U+2029`, and BiDi controls (`U+202A..=U+202E`, `U+2066..=U+2069`), returning `2` (state unchanged).
/// 4. Returns `4` on internal error/panic and resets the engine via `discard(engine)`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write;
/// when `utf8` is non-NULL and `1 <= len <= 32`, `utf8` must be valid for `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_insert_symbol(
    engine: *mut ShanjieEngine,
    utf8: *const u8,
    len: usize,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || utf8.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if len == 0 || len > SHANJIE_SYMBOL_MAX_UTF8 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: `utf8` is non-NULL and `1 <= len <= 32` checked above.
        let bytes = unsafe { std::slice::from_raw_parts(utf8, len) };
        let Ok(sym) = std::str::from_utf8(bytes) else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.insert_symbol(sym) {
            Ok(Some(o)) => {
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.3 mouse pick: chooses `candidate_first + index` of the last output through the same
/// `choose()` as Enter; with the candidate window closed it selects from the V3 prediction row instead. 2 when
/// there is neither a window nor a row, or `index` is outside that output (state
/// unchanged).
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_pick(
    engine: *mut ShanjieEngine,
    index: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.pick(index as usize) {
            Ok(Some(o)) => {
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit_open(o, out) }
            }
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_reset(
    engine: *mut ShanjieEngine,
    mode: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let mode = match mode {
            0 => ResetMode::Commit,
            1 => ResetMode::Discard,
            2 => ResetMode::CommitFinished,
            _ => return SHANJIE_ERR_INVALID,
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        let o = e.reset(mode);
        // SAFETY: `out` checked non-NULL above.
        unsafe { emit(e, o, out) }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// S2c. Loads the bigram model at `path` (with `classes.sjc` beside it, and a `kn.sjkn` Kneser-Ney side file if one
/// exists there: a broken or mismatching one fails the load with code 3, a valid one changes the scoring; the app
/// ships one since model-v6; likewise the active profile's optional trigram table beside it (`trigram-chat.sjt3`
/// for chat, `trigram.sjt3` for formal, TRIGRAM-SLIM-2A), failing the load with code 3 when broken, while the
/// inactive profile's table is deferred until `shanjie_engine_set_profile` switches to it), reading `data_dir/overlay-add.tsv`, `names-add.tsv`, `demote.tsv`, `variant-order.tsv` and `std-exempt.tsv` (the reading term, docs/spec/decoder.md §5) again; any of them missing is code 3 (`rerank-protect.tsv` and the optional `word-boost.tsv`, docs/spec/decoder.md §4.8, are read at engine creation only, docs/spec/lexicon-and-packs.md §2.12). Does not
/// recompute the composition display. Any failure leaves the previous LM state (none or the old model).
/// The `.sjlm` model, `classes.sjc`, `kn.sjkn` and the trigram tables are all mapped read-only (no in-place truncation or rewrite while loaded; replace by rename).
///
/// # Safety
/// `engine` is NULL or a live handle; `path` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_load_lm(engine: *mut ShanjieEngine, path: *const c_char) -> i32 {
    let rc = guard(|| {
        if engine.is_null() || path.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.load_lm(Path::new(path)) {
            Ok(()) => SHANJIE_OK,
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// S2c / TRIGRAM-SLIM-2A. Profile 0 chat, 1 formal; lazily maps and validates the target profile's trigram
/// table if deferred, recomputes the composition and returns its snapshot (`handled = 1`, empty commit).
/// Out-of-range profile returns 2 (state unchanged); lazy trigram load failure returns 3 (`SHANJIE_ERR_LOAD`,
/// `*out = NULL`, previous profile and composition kept without discarding the engine).
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_profile(
    engine: *mut ShanjieEngine,
    profile: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let Some(profile) = Profile::from_code(profile) else { return SHANJIE_ERR_INVALID };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_profile(profile) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// s3e. Replace the punctuation alternatives with `table`: UTF-8 lines `mark\talt\talt…`, blank
/// lines ignored, a repeated mark overrides the earlier line, at most 64 KB and 1,000 lines. Any
/// invalid input returns 2 and keeps the previous table. Does not change the current display.
///
/// # Safety
/// `engine` is NULL or a live handle; `table` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_punctuation(engine: *mut ShanjieEngine, table: *const c_char) -> i32 {
    guard(|| {
        if engine.is_null() || table.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(table) = unsafe { CStr::from_ptr(table) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        if e.set_punctuation(table) { SHANJIE_OK } else { SHANJIE_ERR_INVALID }
    })
}

// S4 (docs/spec/learning.md §2, §10): see core/include/shanjie.h for the semantics.

/// # Safety
/// `engine` is NULL or a live handle; `utf8` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_left_context(engine: *mut ShanjieEngine, utf8: *const c_char) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        if utf8.is_null() {
            e.set_left_context("");
            return SHANJIE_OK;
        }
        // SAFETY: NUL-terminated per the caller contract.
        match unsafe { CStr::from_ptr(utf8) }.to_str() {
            Ok(s) => {
                e.set_left_context(s);
                SHANJIE_OK
            }
            Err(_) => {
                e.set_left_context("");
                SHANJIE_ERR_INVALID
            }
        }
    })
}

/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_learning(engine: *mut ShanjieEngine, enabled: u32) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.set_learning(enabled == 1);
        SHANJIE_OK
    })
}

/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_learning_read(engine: *mut ShanjieEngine, enabled: u32) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.set_learning_read(enabled == 1);
        SHANJIE_OK
    })
}

/// sw. `enabled` 0 or 1 (default 1): whether demote.tsv applies. Recomputes the composition and returns
/// its snapshot like `set_profile`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_demote(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_demote(enabled == 1) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/prediction.md §7. `enabled` 0 or 1 (default 1): whether the prediction row is computed. Returns the
/// snapshot like `set_demote`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_prediction(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_prediction(enabled == 1) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/macos-shell.md §8.6.2. `enabled` 0 or 1 (default 0): the orientation of the candidate windows that
/// open from now on. Returns the snapshot like `set_prediction`: an open candidate window keeps its orientation, a
/// prediction row on screen is re-rendered in the new one (`candidate_vertical` 2 or 0); any other value changes nothing
/// and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_candidate_vertical(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_candidate_vertical(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §6.1: under key scheme 0 and 2, Space and Down take rule 15d's candidate range (default 0).
/// A window already open keeps its range; the snapshot equals the output before the call. Any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_candidate_forward(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_candidate_forward(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}
/// docs/spec/c-abi.md §4.2: statelessly auto-detects and validates a Double Pinyin scheme byte buffer
/// (<= 64 KiB, checked strictly before `slice::from_raw_parts`). Supports vChewing Dualpin Config JSON,
/// Shanjie Native JSON (`shanjie.shuangpin.v1`), Fcitx5 `libime` INI, and Rime `double_pinyin_*.schema.yaml`.
/// Return codes: 0 valid, 1 `data == NULL`, 2 invalid length (`0` or `> 65536`) or invalid scheme, 4 internal error.
///
/// # Safety
/// `data` is NULL or readable for `len` bytes when `1 <= len <= SCHEME_MAX_BYTES`.
#[no_mangle]
pub unsafe extern "C" fn shanjie_shuangpin_validate(data: *const u8, len: usize) -> i32 {
    guard(|| {
        if data.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if len == 0 || len > crate::flypy::SCHEME_MAX_BYTES {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: `data` is non-NULL and `1 <= len <= SCHEME_MAX_BYTES` per caller contract.
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        match crate::flypy::ShuangpinScheme::from_bytes(slice) {
            Ok(_) => SHANJIE_OK,
            Err(_) => SHANJIE_ERR_INVALID,
        }
    })
}

/// docs/spec/c-abi.md §4.2: switches to a built-in Double Pinyin scheme (`0` Microsoft Double Pinyin,
/// `1` GB/T 34947-2017). Clears composition, `flypy_cache`, and pending async jobs on success;
/// preserves state and sets `*out = NULL` on code `2`. Calls `discard(engine)` on code `4`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_shuangpin_scheme(
    engine: *mut ShanjieEngine,
    scheme_id: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_shuangpin_scheme(scheme_id) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INVALID,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md §4.2: validates and switches to a custom Double Pinyin scheme from raw bytes
/// (`1 <= len <= 65536`, checked strictly before `slice::from_raw_parts`). Atomically swaps scheme,
/// rebuilds per-engine `FirstKeyBodies` when on `layout = 2` or already built (otherwise defers until
/// first Flypy lookup), clears composition and invalidates pending async jobs on success;
/// preserves state and sets `*out = NULL` on code `2`. Calls `discard(engine)` on code `4`.
///
/// # Safety
/// `engine` is NULL or a live handle; `data` is NULL or readable for `len` bytes when `1 <= len <= SCHEME_MAX_BYTES`;
/// `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_shuangpin_custom(
    engine: *mut ShanjieEngine,
    data: *const u8,
    len: usize,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || data.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if len == 0 || len > crate::flypy::SCHEME_MAX_BYTES {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: `data` is non-NULL and `1 <= len <= SCHEME_MAX_BYTES` per caller contract.
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_shuangpin_custom(slice) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INVALID,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md §4.2: switches the keyboard layout (the codes of `shanjie_engine_new`) in place. The layout the engine has: nothing changes,
/// the composition included, and `*out` is the current snapshot. Another one: the composition is dropped (`reset` first to send it), jobs in flight
/// are void, everything else stays; `*out` is the empty snapshot. Code 2 changes nothing and leaves `*out = NULL`. After code 4 the layout is
/// unspecified: build another engine.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_layout(engine: *mut ShanjieEngine, layout: u32, out: *mut *mut ShanjieOutput) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let Some(layout) = layout_of(layout) else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        let same = e.layout == layout;
        let o = e.set_layout(layout);
        #[cfg(test)]
        tests::inject(&o);
        // The same layout changes nothing, so it closes nothing either: a row job that is out still scores (docs/spec/c-abi.md §4.2).
        // SAFETY: `out` checked non-NULL above.
        unsafe { if same { emit_open(o, out) } else { emit(e, o, out) } }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.1, §4.1.5: rule 1m's 11 `Ctrl+<symbol>` / `Ctrl+Shift+<symbol>` keys. 0 (default): key scheme 1 alone puts
/// their full-width mark in; 1: every key scheme does; 2: none does, the keys pass on. Nothing shown changes; the snapshot equals the output before the
/// call. Any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_ctrl_punct(
    engine: *mut ShanjieEngine,
    mode: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_ctrl_punct_mode(mode) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.5: Shift+symbol under key scheme 1 in the Zhuyin layouts. 0 (default): half-width; 1: full-width, as under key
/// scheme 0. Codes and snapshot as `shanjie_engine_set_ctrl_punct`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_shift_punct(
    engine: *mut ShanjieEngine,
    mode: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_shift_punct(mode) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.5: the plain backtick in the Zhuyin layouts. 0 (default): the key scheme's; 1: `·`; 2: the backtick leader. The
/// symbol menu, when on, comes first. An open leader closes in the returned snapshot when the new value has none. Codes as `shanjie_engine_set_ctrl_punct`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_backtick_key(
    engine: *mut ShanjieEngine,
    mode: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_backtick_key(mode) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.5: Shift+letter in a composition of the Zhuyin layouts. 0 (default): the key scheme's; 1: a half-width letter
/// unit; 2: an English run, where English mixing can open one. Codes and snapshot as `shanjie_engine_set_ctrl_punct`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_shift_letter(
    engine: *mut ShanjieEngine,
    mode: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_shift_letter(mode) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.6: which keys pick the numbered cells of a window or an entered prediction row: 0 the digits (default), 1 also
/// `asdfghjkl`. Nothing shown changes but `candidate_keys`. Any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_selection_keys(
    engine: *mut ShanjieEngine,
    keys: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if keys > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_letter_select(keys == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.7: 1: Shift with the arrows, Home and End marks a part of the composition, and Enter adds it to the words of
/// the user; 0 (default): nothing marks. Zhuyin layouts only. The snapshot equals the output before the call; what was marked is not marked any more. Any
/// other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_user_word_marking(
    engine: *mut ShanjieEngine,
    on: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        let o = e.set_user_word_marking(on == 1);
        // SAFETY: `out` checked non-NULL above.
        unsafe { emit(e, o, out) }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.2: enables or disables the two-level symbol menu (`chewing-symbols.dat`) across key schemes
/// (0 or 1; 2 otherwise, state unchanged; default when never called is `key_scheme == 2`). Turning it off while a symbol menu window is open
/// closes that window in the returned snapshot.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_symbol_menu(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_symbol_menu_enabled(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.4: what a plain Space does on a composition, in every key scheme (default 0): 0 the rules as they are, 1 at the end
/// commit the composition and a space, 2 a space unit at the cursor. Nothing shown changes; the snapshot equals the output before the call. Any value
/// above 2 changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_space_behavior(
    engine: *mut ShanjieEngine,
    behavior: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_space_behavior(behavior) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §4.1. `scheme` 0 (default), 1 or 2: the key rules the engine follows; 1 adds the `m` rows (Microsoft Zhuyin habits, for the
/// Windows text service), 2 the symbol menu, the `Shift+Space` full-width state and, with layout 2, libchewing's punctuation keys (§4.1.2). Returns the snapshot like
/// `set_candidate_vertical`: an open candidate window keeps the scheme it opened with; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_key_scheme(
    engine: *mut ShanjieEngine,
    scheme: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_key_scheme(scheme) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §4.1.1. `on` 0 or 1 (default): whether key scheme 1 has the two keys of the full-width state,
/// `Shift+Space` and `CapsLock+Shift+letter` in an open composition. 0 is for a shell that cannot show that state; any other value changes nothing
/// and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_full_width_keys(
    engine: *mut ShanjieEngine,
    on: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_full_width_keys(on == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §4.1.1. `on` 0 (default) or 1: whether a vertical candidate window opened under
/// `key_scheme == 1` expands into 3×9 columns on `Tab` / `Shift+Tab` / `Right` when `total > 9`. Latched at window open (`Cands::win_expand`);
/// any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_vertical_expand(
    engine: *mut ShanjieEngine,
    on: i32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on != 0 && on != 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_vertical_expand(on == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §4.3. Cross-orientation page turn for an open candidate window (`delta` is `-1` for
/// previous page or `1` for next page; any other value returns 2). When no candidate window is open, state is unchanged and `handled` is `0`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_page(
    engine: *mut ShanjieEngine,
    delta: i32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.page(delta) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit_open(o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §8.1. `layout` 0 (default, Apple Zhuyin's punctuation keys), 1 (McBopomofo's: ten cells differ), 2 (libchewing's, read
/// only under key scheme 2) or 3 (Pinyin/Shuangpin's, active under `Layout::Flypy`/`Layout::Pinyin` with `key_scheme != 1`; falls back on Zhuyin layouts to 0 under scheme 0 and 2 under scheme 2).
/// The next key reads it. Returns the snapshot like `set_candidate_vertical` (nothing shown changes); any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_punct_layout(
    engine: *mut ShanjieEngine,
    layout: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_punct_layout(layout) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §4.1.1, §4.1.2. `on` 0 (default) or 1: the full-width state, which changes keys under key schemes 1 and 2 on Zhuyin layouts (`layout <= 1`). The shell sets it before
/// every key (the same value again keeps the short-word mark). Returns the snapshot like `set_candidate_vertical` (nothing shown changes); any other value changes nothing and returns 2; 1 when `engine` or `out` is NULL.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_full_width(engine: *mut ShanjieEngine, on: u32, out: *mut *mut ShanjieOutput) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_full_width(on == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §4.1.1, §4.1.2: `*on` is the full-width state, 0 or 1 (`Shift+Space` toggles it under key schemes 1 and 2 on Zhuyin layouts). Reads only, so a 4 resets nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; `on` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_full_width(engine: *mut ShanjieEngine, on: *mut u32) -> i32 {
    guard(|| {
        if engine.is_null() || on.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `on` non-NULL and writable per the caller contract.
        unsafe { *on = u32::from((*engine).0.full_width()) };
        SHANJIE_OK
    })
}

/// docs/spec/c-abi.md, docs/spec/keys-and-composition.md §8.1. `mask` is a 27-bit mask of non-Zhuyin symbol keys
/// that insert their half-width ASCII character into the composition (bits 0..=26; default 0). The next key reads it.
/// Returns 0 and the snapshot like `shanjie_engine_set_punct_layout` (handled 1, commit "", nothing shown changes);
/// any bit outside `HALF_PUNCT_ALL_MASK` leaves state unchanged and returns 2; NULL `engine` or `out` returns 1.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_half_punct(
    engine: *mut ShanjieEngine,
    mask: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_half_punct(mask) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/prediction.md §6. `enabled` 0 or 1 (default 0): whether a non-advancing symbol opens a new
/// unfinished unit. Returns the snapshot like `set_prediction`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_abbreviation(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_abbreviation(enabled == 1) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/prediction.md §3.3, §7. `on` 0 or 1 (default 0): whether each prediction query skips candidates
/// whose character count exceeds the queried unit count. Returns 0 and the snapshot (recomputing the prediction row
/// when the composition is non-empty and prediction is on; otherwise only remembers `on`); `on` outside 0..=1 leaves
/// state unchanged and returns 2; NULL `engine` or `out` returns 1.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_candidate_length_cap(
    engine: *mut ShanjieEngine,
    on: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_candidate_length_cap(on == 1) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §12, as zhen-revert changes it. `enabled` 0 or 1 (default 0): English mixing. On, keys that cannot be a Zhuyin
/// syllable revert to the raw keys as an English run in the composition (docs/spec/keys-and-composition.md §4.1 rules 9 and 10; switches `set_english_overwrite` and
/// `set_english_key_order`); only with the standard layout and the abbreviation composer off.
/// Returns the snapshot like `set_abbreviation`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §11. `enabled` 0 or 1 (default 1): whether a Zhuyin key over a symbol already in its column reverts the
/// unfinished syllable to its raw keys as English (`o k` is `ok`). Returns the snapshot like `set_english`; any other value changes
/// nothing and returns 2. Only matters with `set_english(1)`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_overwrite(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_overwrite(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §17: display unfinished syllables as raw keys. Default 0; parsing is unchanged.
/// Returns the snapshot; Enter and reset(Commit) send what is shown. Invalid values leave state unchanged.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_raw_preedit(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_raw_preedit(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §4.8: the letter of the Shift+letter that opens an English run is lower case. Default 0.
/// Returns the snapshot; a run already open keeps the setting it opened with. Invalid values leave state unchanged.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_lower_first(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_lower_first(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §4.9: whether an English word of the table takes its official writing. Default 1. Returns the snapshot. Invalid values
/// leave state unchanged.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_official_case(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_official_case(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §4.9: the English words that stay as typed, in place of the list before; `len` 0 is none, and then `utf8_words` is not
/// looked at. Returns the snapshot. What is not a list (`english_case::parse_keep_lower_bulk`) changes nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; with `1 <= len <= 16384`, `utf8_words` is NULL or valid for `len` bytes of reads; `out` is NULL or valid for one
/// pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_keep_lower(
    engine: *mut ShanjieEngine,
    utf8_words: *const u8,
    len: usize,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let words: &[u8] = if len == 0 {
            &[]
        } else if utf8_words.is_null() {
            return SHANJIE_ERR_NULL;
        } else if len > crate::english_case::MAX_KEEP_LOWER_BYTES {
            return SHANJIE_ERR_INVALID;
        } else {
            // SAFETY: non-NULL and valid for `len` bytes, 1 to 16384 of them, per the caller contract.
            unsafe { std::slice::from_raw_parts(utf8_words, len) }
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_keep_lower(words) {
            // SAFETY: `out` checked non-NULL above.
            Ok(Some(o)) => unsafe { emit(e, o, out) },
            Ok(None) => SHANJIE_ERR_INVALID,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Read-only displayed unfinished-syllable range; no change to the output structure or engine state.
///
/// # Safety
/// `engine` is NULL or a live handle; `start` and `len` are NULL or writable for one u32 each.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_unfinished_span(engine: *const ShanjieEngine, start: *mut u32, len: *mut u32) -> i32 {
    guard(|| {
        // SAFETY: non-NULL output pointers are writable under the caller contract, including on error.
        unsafe {
            if !start.is_null() { start.write(0); }
            if !len.is_null() { len.write(0); }
        }
        if engine.is_null() || start.is_null() || len.is_null() { return SHANJIE_ERR_NULL; }
        // SAFETY: live handle on its owning thread; the query only reads state.
        let span = unsafe { &(*engine).0 }.unfinished_span();
        // SAFETY: output pointers checked above.
        unsafe { start.write(span.0); len.write(span.1); }
        SHANJIE_OK
    })
}

/// Fuzzy input (docs/spec/decoder.md §6.2): `flags` bits 0-3 are the sound pairs, bit 4 the adjacent-key slips; any
/// other bit is 2 with the state unchanged. Codes and snapshot as `shanjie_engine_set_english`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_fuzzy(
    engine: *mut ShanjieEngine,
    flags: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if flags & !crate::fuzzy::FUZZY_ALL != 0 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_fuzzy(flags) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Third-tone and colloquial sandhi, one switch (docs/spec/decoder.md §6.6, §8.7, docs/spec/keys-and-composition.md §3.2): `on` 0 or 1 (default 1); any other
/// value is 2 with the state unchanged. Codes and snapshot as `shanjie_engine_set_fuzzy`; turning it off stores every unaccepted syllable of the composition
/// as its third tone, and every neutral syllable K accepted as the best-scoring of its alternatives.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_tone3(
    engine: *mut ShanjieEngine,
    on: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_tone3(on == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §11 as zhen-revert changes it. `enabled` 0 or 1 (default 1): whether a Zhuyin key out of column order, and a
/// tone key that completes a syllable the lexicon lacks, revert to the raw keys as English (`ls` is `ls` only with the reversal guard off,
/// `s 7` is `s7`). Returns the
/// snapshot like `set_english_overwrite`; any other value changes nothing and returns 2. Only matters with `set_english(1)`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_key_order(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_key_order(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §1.1, §3.2. `enabled` 0 or 1 (default 1): while 1, a Zhuyin key out of column order goes into its column (Apple
/// Zhuyin) and is never English, whatever `set_english_key_order` says; 0 leaves trigger (b) to that switch. Returns the snapshot like
/// `set_english_key_order`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_reversal_guard(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_reversal_guard(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §1.1, §7.3, §12. `enabled` 0 or 1 (default 0): while 1 (and `set_english_reversal_guard` 1,
/// `set_english` 1, and `digits.tsv` + model loaded), whole-run (`d == 0`) column-reordered closing digit-row syllables score
/// with zero reorder penalty instead of `RHO`/`RHO_RUN`/`RHO_COMP`; `d >= 1` and late rejoin keep `RHO`. Returns the snapshot like
/// `set_english_reversal_guard`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_digit_reorder_zhuyin_first(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_digit_reorder_zhuyin_first(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/english-mixed.md §16.7. `enabled` 0 or 1 (default 1): while 1, and with the table `english.tsv` and a model loaded, the closing
/// key of a syllable typed with a replaced key or a key out of column order is English when the comparison of §16 says so; 0 is the engine
/// without that comparison. Returns the snapshot like `set_english_reversal_guard`; any other value changes nothing and returns 2.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_english_auto(
    engine: *mut ShanjieEngine,
    enabled: u32,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_english_auto(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/keys-and-composition.md §9.3: the ASCII state of the shell's per-app Shift toggle. `on` 0 or 1 (2 otherwise, state unchanged). With 1 the
/// open window or row closes, the digit run flushes and the unfinished syllable's keys open the English run; every printable ASCII
/// character after it goes on the run as typed. With 0 the run ends as a token. Returns the snapshot like `set_english` (`commit` may
/// be non-empty); 1 when `engine` or `out` is NULL.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_ascii(engine: *mut ShanjieEngine, on: u32, out: *mut *mut ShanjieOutput) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_ascii(on == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `engine` is NULL or a live handle; `dir` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_learning_open(engine: *mut ShanjieEngine, dir: *const c_char) -> i32 {
    guard(|| {
        if engine.is_null() || dir.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(dir) = unsafe { CStr::from_ptr(dir) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        match unsafe { &mut (*engine).0 }.learning_open(Path::new(dir)) {
            Ok(_) => SHANJIE_OK,
            Err(_) => SHANJIE_ERR_LOAD,
        }
    })
}

/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_learning_clear(engine: *mut ShanjieEngine) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        match unsafe { &mut (*engine).0 }.learning_clear() {
            Ok(()) => SHANJIE_OK,
            Err(_) => SHANJIE_ERR_LOAD,
        }
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `flags` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_learning_status(engine: *mut ShanjieEngine, flags: *mut u32) -> i32 {
    guard(|| {
        if engine.is_null() || flags.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `flags` non-NULL and writable per the caller contract.
        unsafe { *flags = (*engine).0.learning_status() };
        SHANJIE_OK
    })
}

// The words the user added by hand (docs/spec/user-words.md): see core/include/shanjie.h for the semantics. None of these has an output, and a
// code 4 resets nothing: no composition is half changed in them.

/// One word of a `ShanjieUserWords`. Text of the user, so no `Debug` (R2).
#[repr(C)]
pub struct ShanjieUserWord {
    pub reading: *const c_char,
    pub word: *const c_char,
    /// bit 0: its removal failed part way.
    pub flags: u32,
}

/// A part of the list, and what holds for all of it.
#[repr(C)]
pub struct ShanjieUserWords {
    pub version: u64,
    /// 0 not open, 1 words can be added, 2 unavailable (`reason`).
    pub state: u32,
    pub reason: u32,
    pub total: u32,
    pub unreadable: u32,
    pub has_corrupt: u32,
    pub count: u32,
    pub items: *const ShanjieUserWord,
}

/// What a `*mut ShanjieUserWords` really points to, as `OwnedOutput`. `text` holds every string, each with its NUL.
#[repr(C)]
struct OwnedUserWords {
    page: ShanjieUserWords,
    text: Vec<u8>,
    _items: Vec<ShanjieUserWord>,
}

impl Drop for OwnedUserWords {
    fn drop(&mut self) {
        wipe_text(&mut self.text);
    }
}

/// Zeroes text of the user before its memory is given back.
fn wipe_text(text: &mut [u8]) {
    wipe(text);
    #[cfg(test)]
    tests::freed(text);
}

/// Zeroes the bytes; a plain write to memory that is freed next could be left out by the compiler.
fn wipe(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: a valid, exclusively borrowed byte.
        unsafe { ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

/// The most words one page may have.
const USER_WORDS_PAGE_MAX: u32 = 256;

fn user_words_to_c(p: UserWordsPage) -> Option<*mut ShanjieUserWords> {
    // Of the final size from the start: growing would leave copies behind.
    let mut text = Vec::with_capacity(p.items.iter().map(|i| i.reading.len() + i.word.len() + 2).sum());
    let mut at = Vec::with_capacity(p.items.len());
    for i in &p.items {
        let mut put = |s: &str| {
            let start = text.len();
            text.extend_from_slice(s.as_bytes());
            text.push(0);
            start
        };
        at.push((put(&i.reading), put(&i.word), u32::from(i.unfinished)));
    }
    // The core made these for this page alone.
    for s in p.items.into_iter().flat_map(|i| [i.reading, i.word]) {
        wipe_text(&mut s.into_bytes());
    }
    // SAFETY: each offset is inside `text`, which is not touched any more before it is wiped.
    let string = |at: usize| unsafe { text.as_ptr().add(at) }.cast::<c_char>();
    let items: Vec<ShanjieUserWord> = at.into_iter().map(|(r, w, flags)| ShanjieUserWord { reading: string(r), word: string(w), flags }).collect();
    let page = ShanjieUserWords {
        version: p.version,
        state: if !p.open { 0 } else if p.why.is_none() { 1 } else { 2 },
        reason: match p.why {
            None => 0,
            Some(Why::Link) => 1,
            Some(Why::Owner) => 2,
            Some(Why::Newer) => 3,
            Some(Why::CorruptKept) => 4,
            Some(Why::Io) => 5,
            Some(Why::Broken) => 6,
        },
        total: u32::try_from(p.total).ok()?,
        unreadable: u32::try_from(p.unreadable).ok()?,
        has_corrupt: p.has_corrupt.into(),
        count: u32::try_from(items.len()).ok()?,
        items: if items.is_empty() { ptr::null() } else { items.as_ptr() },
    };
    Some(Box::into_raw(Box::new(OwnedUserWords { page, text, _items: items })).cast())
}

fn refused(r: Refused) -> i32 {
    match r {
        Refused::Gate => SHANJIE_NO_CHANGE,
        Refused::Unavailable => SHANJIE_UNAVAILABLE,
        Refused::Invalid => SHANJIE_ERR_INVALID,
        Refused::Full => SHANJIE_FULL,
        Refused::Stale => SHANJIE_STALE,
        Refused::Failed => SHANJIE_ERR_LOAD,
    }
}

/// `f` with the engine, the reading and the word, after the checks every function has that takes one.
///
/// # Safety
/// `engine` is NULL or a live handle; `reading` and `word` are NULL or NUL-terminated strings.
unsafe fn with_user_word(engine: *mut ShanjieEngine, reading: *const c_char, word: *const c_char, f: impl FnOnce(&mut Engine, &str, &str) -> Result<(), Refused>) -> i32 {
    guard(|| {
        if engine.is_null() || reading.is_null() || word.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let (Ok(reading), Ok(word)) = (unsafe { CStr::from_ptr(reading) }.to_str(), unsafe { CStr::from_ptr(word) }.to_str()) else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        f(unsafe { &mut (*engine).0 }, reading, word).map_or_else(refused, |()| SHANJIE_OK)
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `dir` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_words_open(engine: *mut ShanjieEngine, dir: *const c_char) -> i32 {
    guard(|| {
        if engine.is_null() || dir.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(dir) = unsafe { CStr::from_ptr(dir) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        match unsafe { &mut (*engine).0 }.user_words_open(Path::new(dir)) {
            None => SHANJIE_OK,
            Some(_) => SHANJIE_UNAVAILABLE,
        }
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_words_list(engine: *mut ShanjieEngine, offset: u32, limit: u32, out: *mut *mut ShanjieUserWords) -> i32 {
    guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if !(1..=USER_WORDS_PAGE_MAX).contains(&limit) {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let Some(p) = user_words_to_c(unsafe { &(*engine).0 }.user_words_page(offset as usize, limit as usize)) else {
            return SHANJIE_ERR_INTERNAL;
        };
        // SAFETY: `out` checked non-NULL above.
        unsafe { *out = p };
        SHANJIE_OK
    })
}

/// # Safety
/// `words` is NULL or a pointer from `shanjie_engine_user_words_list` that was not freed yet.
#[no_mangle]
pub unsafe extern "C" fn shanjie_user_words_free(words: *mut ShanjieUserWords) {
    guard(|| {
        if !words.is_null() {
            // SAFETY: every list is a boxed `OwnedUserWords` (see `user_words_to_c`), freed once.
            drop(unsafe { Box::from_raw(words.cast::<OwnedUserWords>()) });
        }
        SHANJIE_OK
    });
}

/// # Safety
/// `engine` is NULL or a live handle; `reading` and `word` are NULL or NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_word_add(engine: *mut ShanjieEngine, reading: *const c_char, word: *const c_char) -> i32 {
    // SAFETY: forwarded caller contract.
    unsafe { with_user_word(engine, reading, word, |e, r, w| e.user_word_add(r, w).map(|_| ())) }
}

/// # Safety
/// `engine` is NULL or a live handle; `reading` and `word` are NULL or NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_word_remove(engine: *mut ShanjieEngine, reading: *const c_char, word: *const c_char) -> i32 {
    // SAFETY: forwarded caller contract.
    unsafe { with_user_word(engine, reading, word, |e, r, w| e.user_word_remove(r, w)) }
}

/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_words_discard(engine: *mut ShanjieEngine, version: u64, what: u32) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if !(1..=3).contains(&what) {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.user_words_discard(version, what & 1 != 0, what & 2 != 0).map_or_else(refused, |()| SHANJIE_OK)
    })
}

/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_words_clear(engine: *mut ShanjieEngine) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.user_words_clear().map_or_else(refused, |()| SHANJIE_OK)
    })
}

/// Numeric-only row rejection diagnostic for `shanjie_engine_user_words_import` (R2: zero user text).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShanjieUserWordsImportError {
    pub line_no: u32,
    pub reason_code: u32,
}

/// Summary counts and bounded numeric diagnostics returned by `shanjie_engine_user_words_import`.
/// R2: no `Debug` derive.
#[repr(C)]
pub struct ShanjieUserWordsImportResult {
    pub valid_new: u32,
    pub duplicate: u32,
    pub invalid: u32,
    pub over_cap: u32,
    pub applied: u32,
    pub error_count: u32,
    pub errors: *const ShanjieUserWordsImportError,
}

#[repr(C)]
struct OwnedImportResult {
    result: ShanjieUserWordsImportResult,
    _errors: Vec<ShanjieUserWordsImportError>,
}

/// Batch import / preview of CSV or TSV `userwords.tsv` rows.
/// Code 4 (caught panic) never calls `discard(engine)`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write;
/// when `data` is non-NULL and `1 <= len <= MAX_BYTES`, `data` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_user_words_import(
    engine: *mut ShanjieEngine,
    data: *const u8,
    len: usize,
    format: u32,
    col_order: u32,
    dry_run: u32,
    out: *mut *mut ShanjieUserWordsImportResult,
) -> i32 {
    guard(|| {
        // 1. Always clear `*out` first when non-NULL.
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || data.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // 2-3. Strict pre-slice bounds & enum checks before `from_raw_parts`.
        if len == 0 || (len as u64) > crate::user_words::MAX_BYTES {
            return SHANJIE_ERR_INVALID;
        }
        if format > 2 || col_order > 2 || dry_run > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // 4. Slice only after all pre-slice checks succeed.
        // SAFETY: `data` non-NULL and `1 <= len <= MAX_BYTES` checked above.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let stripped = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        if stripped.contains(&0) || std::str::from_utf8(stripped).is_err() {
            return SHANJIE_ERR_INVALID;
        }
        #[cfg(test)]
        tests::inject_import(bytes);
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.user_words_import(bytes, format, col_order, dry_run == 1) {
            Ok(summary) => {
                let errors: Vec<ShanjieUserWordsImportError> = summary
                    .errors
                    .into_iter()
                    .map(|err| ShanjieUserWordsImportError {
                        line_no: err.line_no,
                        reason_code: err.reason_code,
                    })
                    .collect();
                let Ok(error_count) = u32::try_from(errors.len()) else {
                    return SHANJIE_ERR_INTERNAL;
                };
                let result = ShanjieUserWordsImportResult {
                    valid_new: summary.valid_new,
                    duplicate: summary.duplicate,
                    invalid: summary.invalid,
                    over_cap: summary.over_cap,
                    applied: u32::from(summary.applied),
                    error_count,
                    errors: if errors.is_empty() { ptr::null() } else { errors.as_ptr() },
                };
                let owned = Box::into_raw(Box::new(OwnedImportResult { result, _errors: errors })).cast();
                // SAFETY: `out` checked non-NULL above.
                unsafe { *out = owned };
                SHANJIE_OK
            }
            Err(r) => refused(r),
        }
    })
}

/// Frees a `ShanjieUserWordsImportResult` returned by `shanjie_engine_user_words_import`.
/// NULL is a no-op.
///
/// # Safety
/// `res` is NULL or a pointer returned by `shanjie_engine_user_words_import` not yet freed.
#[no_mangle]
pub unsafe extern "C" fn shanjie_user_words_import_free(res: *mut ShanjieUserWordsImportResult) {
    guard(|| {
        if !res.is_null() {
            // SAFETY: every result is a boxed `OwnedImportResult`, freed once.
            drop(unsafe { Box::from_raw(res.cast::<OwnedImportResult>()) });
        }
        SHANJIE_OK
    });
}

/// One candidate entry returned by `shanjie_engine_inspect_reading`. Holds candidate text pointer: no `Debug` (R2).
#[repr(C)]
pub struct ShanjieInspectCandidate {
    pub word: *const c_char,
    pub rank: u32,
    pub source: u32,
    pub rule_flags: u32,
    pub context_match: u32,
    pub base_score: f64,
    pub effective_score: f64,
    pub learned_weight: f64,
    pub last_used_day: i64,
}

/// One reading group returned by `shanjie_engine_inspect_reading`. No `Debug` (R2).
#[repr(C)]
pub struct ShanjieInspectGroup {
    pub reading: *const c_char,
    pub candidate_count: u32,
    pub candidates: *const ShanjieInspectCandidate,
}

/// Result returned by `shanjie_engine_inspect_reading`. No `Debug` (R2).
#[repr(C)]
pub struct ShanjieInspectResult {
    pub group_count: u32,
    pub groups: *const ShanjieInspectGroup,
}

#[repr(C)]
struct OwnedInspectResult {
    result: ShanjieInspectResult,
    text: Vec<u8>,
    _groups: Vec<ShanjieInspectGroup>,
    _cands: Vec<Vec<ShanjieInspectCandidate>>,
}

impl Drop for OwnedInspectResult {
    fn drop(&mut self) {
        wipe_text(&mut self.text);
    }
}

fn inspect_to_c(res: crate::inspect::InspectResult) -> Option<*mut ShanjieInspectResult> {
    if res.groups.is_empty() {
        let result = ShanjieInspectResult { group_count: 0, groups: ptr::null() };
        return Some(Box::into_raw(Box::new(OwnedInspectResult {
            result,
            text: Vec::new(),
            _groups: Vec::new(),
            _cands: Vec::new(),
        })).cast());
    }
    let total_bytes: usize = res
        .groups
        .iter()
        .map(|g| g.reading.len() + 1 + g.candidates.iter().map(|c| c.word.len() + 1).sum::<usize>())
        .sum();
    let mut text = Vec::with_capacity(total_bytes);
    let mut group_offsets: Vec<(usize, Vec<(usize, u32, u32, u32, u32, f64, f64, f64, i64)>)> = Vec::with_capacity(res.groups.len());
    let mut ok = true;
    for g in res.groups {
        let r_bytes = g.reading.into_bytes();
        let r_off = if ok && !r_bytes.contains(&0) {
            let off = text.len();
            text.extend_from_slice(&r_bytes);
            text.push(0);
            off
        } else {
            ok = false;
            0
        };
        let mut r_mut = r_bytes;
        wipe_text(&mut r_mut);

        let mut c_meta = Vec::with_capacity(g.candidates.len());
        for c in g.candidates {
            let w_bytes = c.word.into_bytes();
            if ok && !w_bytes.contains(&0) {
                let off = text.len();
                text.extend_from_slice(&w_bytes);
                text.push(0);
                c_meta.push((
                    off,
                    c.rank,
                    c.source,
                    c.rule_flags,
                    c.context_match,
                    c.base_score,
                    c.effective_score,
                    c.learned_weight,
                    c.last_used_day,
                ));
            } else {
                ok = false;
            }
            let mut w_mut = w_bytes;
            wipe_text(&mut w_mut);
        }
        group_offsets.push((r_off, c_meta));
    }
    if !ok {
        wipe_text(&mut text);
        return None;
    }
    // SAFETY: every offset is inside `text`, which is not reallocated after this point and wiped on `Drop`.
    let cstr_at = |off: usize| unsafe { text.as_ptr().add(off) }.cast::<c_char>();
    let mut all_cands: Vec<Vec<ShanjieInspectCandidate>> = Vec::with_capacity(group_offsets.len());
    let mut groups: Vec<ShanjieInspectGroup> = Vec::with_capacity(group_offsets.len());
    for (r_off, c_meta) in group_offsets {
        let cands: Vec<ShanjieInspectCandidate> = c_meta
            .into_iter()
            .map(|(off, rank, source, rule_flags, context_match, base_score, effective_score, learned_weight, last_used_day)| {
                ShanjieInspectCandidate {
                    word: cstr_at(off),
                    rank,
                    source,
                    rule_flags,
                    context_match,
                    base_score,
                    effective_score,
                    learned_weight,
                    last_used_day,
                }
            })
            .collect();
        let Ok(candidate_count) = u32::try_from(cands.len()) else {
            wipe_text(&mut text);
            return None;
        };
        let candidates = if cands.is_empty() { ptr::null() } else { cands.as_ptr() };
        groups.push(ShanjieInspectGroup {
            reading: cstr_at(r_off),
            candidate_count,
            candidates,
        });
        all_cands.push(cands);
    }
    let Ok(group_count) = u32::try_from(groups.len()) else {
        wipe_text(&mut text);
        return None;
    };
    let result = ShanjieInspectResult {
        group_count,
        groups: if groups.is_empty() { ptr::null() } else { groups.as_ptr() },
    };
    Some(Box::into_raw(Box::new(OwnedInspectResult {
        result,
        text,
        _groups: groups,
        _cands: all_cands,
    })).cast())
}

/// Read-only homophone rank / score / rule / learning inspector.
/// Code 4 (caught panic) never calls `discard(engine)`.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write;
/// when non-NULL and within bounds, `query` / `left_ctx` point to `query_len` / `left_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_inspect_reading(
    engine: *const ShanjieEngine,
    query: *const u8,
    query_len: usize,
    left_ctx: *const u8,
    left_len: usize,
    out: *mut *mut ShanjieInspectResult,
) -> i32 {
    guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || query.is_null() || (left_len > 0 && left_ctx.is_null()) {
            return SHANJIE_ERR_NULL;
        }
        if query_len == 0
            || query_len > crate::inspect::INSPECT_MAX_QUERY_BYTES
            || left_len > crate::inspect::INSPECT_MAX_LEFT_BYTES
        {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: `query` non-NULL and `1 <= query_len <= 128` checked above.
        let q_bytes = unsafe { std::slice::from_raw_parts(query, query_len) };
        // SAFETY: `left_len == 0` uses empty slice; otherwise non-NULL and `<= 64` checked above.
        let l_bytes = if left_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(left_ctx, left_len) }
        };
        if q_bytes.contains(&0) || l_bytes.contains(&0) {
            return SHANJIE_ERR_INVALID;
        }
        let (Ok(q_str), Ok(l_str)) = (std::str::from_utf8(q_bytes), std::str::from_utf8(l_bytes)) else {
            return SHANJIE_ERR_INVALID;
        };
        #[cfg(test)]
        tests::inject_inspect(q_str);
        // SAFETY: live handle, read-only shared reference (`&Engine`).
        let e = unsafe { &(*engine).0 };
        match e.inspect_reading(q_str, l_str) {
            Ok(res) => match inspect_to_c(res) {
                Some(p) => {
                    // SAFETY: `out` checked non-NULL above.
                    unsafe { *out = p };
                    SHANJIE_OK
                }
                None => SHANJIE_ERR_INTERNAL,
            },
            Err(crate::inspect::InspectError::NoLm) => SHANJIE_ERR_LOAD,
        }
    })
}

/// Frees a `ShanjieInspectResult` returned by `shanjie_engine_inspect_reading`, wiping its flat string buffer first.
/// NULL is a no-op.
///
/// # Safety
/// `res` is NULL or a pointer returned by `shanjie_engine_inspect_reading` not yet freed.
#[no_mangle]
pub unsafe extern "C" fn shanjie_inspect_free(res: *mut ShanjieInspectResult) {
    guard(|| {
        if !res.is_null() {
            // SAFETY: every result is a boxed `OwnedInspectResult`, freed once.
            drop(unsafe { Box::from_raw(res.cast::<OwnedInspectResult>()) });
        }
        SHANJIE_OK
    });
}

// S7c-2a (docs/spec/semantic-rerank.md §7): the small character model and the two-phase rerank. See
// core/include/shanjie.h for the semantics, ownership and threading rules.

/// # Safety
/// `engine` is NULL or a live handle; `path` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_load_tinylm(engine: *mut ShanjieEngine, path: *const c_char) -> i32 {
    let rc = guard(|| {
        if engine.is_null() || path.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.load_tinylm(Path::new(path)) {
            Ok(()) => SHANJIE_OK,
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Loads the colloquial table (`colloquial.sjlm`) as a read-only memory map (no in-place truncation or rewrite while loaded; replace by rename).
///
/// # Safety
/// `engine` is NULL or a live handle; `path` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_load_colloquial(engine: *mut ShanjieEngine, path: *const c_char) -> i32 {
    let rc = guard(|| {
        if engine.is_null() || path.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: non-NULL, NUL-terminated per the caller contract.
        let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return SHANJIE_ERR_INVALID;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.load_colloquial(Path::new(path)) {
            Ok(()) => SHANJIE_OK,
            Err(EngineError::LoadFailed) => SHANJIE_ERR_LOAD,
            Err(EngineError::Internal) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_rerank(engine: *mut ShanjieEngine, enabled: u32, out: *mut *mut ShanjieOutput) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if enabled > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_rerank(enabled == 1) {
            // SAFETY: `out` checked non-NULL above.
            Ok(o) => unsafe { emit(e, o, out) },
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Rerank strength (docs/spec/semantic-rerank.md §7): level 0 conservative, 1 standard (default), 2 aggressive; codes
/// and snapshot like `set_profile`. The out pointer is cleared and the range checked before the engine is touched, so 1 and 2
/// leave the level and the generation as they were.
///
/// # Safety
/// `engine` is NULL or a live handle; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_rerank_level(engine: *mut ShanjieEngine, level: u32, out: *mut *mut ShanjieOutput) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let Some(level) = RerankLevel::from_code(level) else { return SHANJIE_ERR_INVALID };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.set_rerank_level(level) {
            Ok(o) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit(e, o, out) }
            }
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// Rerank strength (docs/spec/semantic-rerank.md §7) (an out parameter, so NULL, a panic's 4 and "no model" stay apart): `*levels` is the mask
/// of `Engine::rerank_levels`. Like `learning_status`, it changes nothing, so a 4 resets nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; `levels` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_rerank_levels(engine: *mut ShanjieEngine, levels: *mut u32) -> i32 {
    guard(|| {
        if engine.is_null() || levels.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `levels` non-NULL and writable per the caller contract.
        unsafe { *levels = (*engine).0.rerank_levels() };
        SHANJIE_OK
    })
}

/// docs/spec/semantic-rerank.md §2.4: how many threads the small model's not-transposed products of this engine's jobs use, 1 (default) or 4.
/// 4 builds the process's row-split pool now (`rowpool::get_or_build`): when its threads cannot be started this returns 4 and the engine
/// stays at 1 (so `rerank_threads` reads what is in force). Any other value is 2, state unchanged. A job already taken keeps the
/// value it was made with. Changes no decoding and no output, so a 4 resets nothing (like `rerank_levels`).
///
/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_rerank_threads(engine: *mut ShanjieEngine, threads: u32) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        let pool = match threads {
            1 => None,
            4 => match crate::tinylm::rowpool::get_or_build() {
                Some(p) => Some(p),
                None => return SHANJIE_ERR_INTERNAL,
            },
            _ => return SHANJIE_ERR_INVALID,
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { (*engine).0.set_rerank_pool(pool) };
        SHANJIE_OK
    })
}

/// The value `set_rerank_threads` put in force: `*threads` is 1 or 4. Changes nothing, so a 4 resets nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; `threads` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_rerank_threads(engine: *mut ShanjieEngine, threads: *mut u32) -> i32 {
    guard(|| {
        if engine.is_null() || threads.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `threads` non-NULL and writable per the caller contract.
        unsafe { *threads = if (*engine).0.rerank_pool().is_some() { 4 } else { 1 } };
        SHANJIE_OK
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `job` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_rerank_take(engine: *mut ShanjieEngine, job: *mut *mut ShanjieRerankJob) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(job) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        if let Some(j) = unsafe { &mut (*engine).0 }.take_rerank_job() {
            // SAFETY: `job` checked non-NULL above.
            unsafe { *job = Box::into_raw(Box::new(ShanjieRerankJob { job: j, result: Mutex::new(None) })) };
        }
        SHANJIE_OK
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// No engine is touched: a 4 here resets nothing and leaves no result (an earlier run's result is cleared first).
///
/// # Safety
/// `job` is NULL or a job from `shanjie_engine_rerank_take` not yet freed, not in use by another call.
#[no_mangle]
pub unsafe extern "C" fn shanjie_rerank_run(job: *mut ShanjieRerankJob) -> i32 {
    guard(|| {
        if job.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live job per the caller contract; shared reference only.
        let j = unsafe { &*job };
        // A run that panics leaves no result, not even one of an earlier run of this job.
        *j.result.lock().unwrap_or_else(PoisonError::into_inner) = None;
        #[cfg(test)]
        tests::inject_run(&j.job);
        let r = j.job.run();
        *j.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        SHANJIE_OK
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `job` is NULL or a job from `shanjie_engine_rerank_take` not yet freed, not in use by
/// another call; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_rerank_apply(
    engine: *mut ShanjieEngine,
    job: *mut ShanjieRerankJob,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || job.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live job per the caller contract; shared reference only. Taking the result makes a second apply a no-op.
        let Some(r) = unsafe { &*job }.result.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return SHANJIE_NO_CHANGE;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.apply_rerank(r) {
            Ok(Some(o)) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit_open(o, out) }
            }
            Ok(None) => SHANJIE_NO_CHANGE,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `job` is NULL or a job from `shanjie_engine_rerank_take` not yet freed, not in use by another call.
#[no_mangle]
pub unsafe extern "C" fn shanjie_rerank_free(job: *mut ShanjieRerankJob) {
    guard(|| {
        if !job.is_null() {
            // SAFETY: allocated by `Box::into_raw` in `shanjie_engine_rerank_take`, freed once (header).
            drop(unsafe { Box::from_raw(job) });
        }
        SHANJIE_OK
    });
}

// docs/spec/prediction.md §12.6: the prediction row off the key path, in the shape of the rerank group above (take, run on any thread, apply, free).

/// docs/spec/prediction.md §12.2: with `on` 1 `shanjie_engine_key`, `shanjie_engine_pick` and `shanjie_engine_rerank_apply` leave the row to a job (the output
/// carries an empty row until it is applied); 0 (the default) computes it inside the call. 2 for any other value, state unchanged. Changes nothing the row
/// has now, so there is no output.
///
/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_pred_async(engine: *mut ShanjieEngine, on: u32) -> i32 {
    let rc = guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.set_pred_async(on == 1);
        SHANJIE_OK
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// docs/spec/prediction.md §3.3 step 8: with `on` 1 a row planned for a job (`shanjie_engine_set_pred_async` 1) may be ordered by the small model inside
/// `shanjie_pred_run`; 0 (the default) leaves it as step 7 made it. 2 for any other value, state unchanged. Read when a row is planned, so there is
/// no output.
///
/// # Safety
/// `engine` is NULL or a live handle.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_set_pred_model(engine: *mut ShanjieEngine, on: u32) -> i32 {
    let rc = guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        if on > 1 {
            return SHANJIE_ERR_INVALID;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        unsafe { &mut (*engine).0 }.set_pred_model(on == 1);
        SHANJIE_OK
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `engine` is NULL or a live handle; `job` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_pred_take(engine: *mut ShanjieEngine, job: *mut *mut ShanjiePredJob) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(job) } || engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        if let Some(j) = unsafe { &mut (*engine).0 }.take_pred_job() {
            // SAFETY: `job` checked non-NULL above.
            unsafe { *job = Box::into_raw(Box::new(ShanjiePredJob { job: j, result: Mutex::new(None) })) };
        }
        SHANJIE_OK
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// No engine is touched: a 4 here resets nothing and leaves no result (an earlier run's result is cleared first).
///
/// # Safety
/// `job` is NULL or a job from `shanjie_engine_pred_take` not yet freed, not in use by another call.
#[no_mangle]
pub unsafe extern "C" fn shanjie_pred_run(job: *mut ShanjiePredJob) -> i32 {
    guard(|| {
        if job.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live job per the caller contract; shared reference only.
        let j = unsafe { &*job };
        // A run that panics leaves no result, not even one of an earlier run of this job.
        *j.result.lock().unwrap_or_else(PoisonError::into_inner) = None;
        #[cfg(test)]
        tests::inject_pred_run(&j.job);
        let r = j.job.run();
        *j.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        SHANJIE_OK
    })
}

/// # Safety
/// `engine` is NULL or a live handle; `job` is NULL or a job from `shanjie_engine_pred_take` not yet freed, not in use by
/// another call; `out` is NULL or valid for one pointer write.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_pred_apply(
    engine: *mut ShanjieEngine,
    job: *mut ShanjiePredJob,
    out: *mut *mut ShanjieOutput,
) -> i32 {
    let rc = guard(|| {
        // SAFETY: forwarded caller contract.
        if !unsafe { clear_out(out) } || engine.is_null() || job.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live job per the caller contract; shared reference only. Taking the result makes a second apply a no-op.
        let Some(r) = unsafe { &*job }.result.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return SHANJIE_NO_CHANGE;
        };
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        match e.apply_pred_job(r) {
            Ok(Some(o)) => {
                #[cfg(test)]
                tests::inject(&o);
                // SAFETY: `out` checked non-NULL above.
                unsafe { emit_open(o, out) }
            }
            Ok(None) => SHANJIE_NO_CHANGE,
            Err(_) => SHANJIE_ERR_INTERNAL,
        }
    });
    if rc == SHANJIE_ERR_INTERNAL {
        // SAFETY: forwarded caller contract.
        unsafe { discard(engine) };
    }
    rc
}

/// # Safety
/// `job` is NULL or a job from `shanjie_engine_pred_take` not yet freed, not in use by another call.
#[no_mangle]
pub unsafe extern "C" fn shanjie_pred_free(job: *mut ShanjiePredJob) {
    guard(|| {
        if !job.is_null() {
            // SAFETY: allocated by `Box::into_raw` in `shanjie_engine_pred_take`, freed once (header).
            drop(unsafe { Box::from_raw(job) });
        }
        SHANJIE_OK
    });
}

/// docs/spec/prediction.md §12.3: `*pending` is 1 while the prediction row is owed (planned, not applied, not computed by a key or setting that needed
/// it, not cleared), else 0. Like `learning_status` it changes nothing, so a 4 resets nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; `pending` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_pred_pending(engine: *mut ShanjieEngine, pending: *mut u32) -> i32 {
    guard(|| {
        if engine.is_null() || pending.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `pending` non-NULL and writable per the caller contract.
        unsafe { *pending = u32::from((*engine).0.pred_pending()) };
        SHANJIE_OK
    })
}

/// docs/spec/prediction.md §12.4 (diagnostics): `*count` is how many times a key, a pick or a setting computed an owed row itself since the engine
/// was made. Changes nothing, so a 4 resets nothing.
///
/// # Safety
/// `engine` is NULL or a live handle; `count` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_pred_catch_ups(engine: *mut ShanjieEngine, count: *mut u64) -> i32 {
    guard(|| {
        if engine.is_null() || count.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle; `count` non-NULL and writable per the caller contract.
        unsafe { *count = (*engine).0.pred_catch_ups() };
        SHANJIE_OK
    })
}

/// A handle on an engine made in Rust, for the core's tests; `shanjie_engine_free` frees it.
#[cfg(test)]
pub(crate) fn from_engine(e: Engine) -> *mut ShanjieEngine {
    Box::into_raw(Box::new(ShanjieEngine(e)))
}

/// Numbers only, for the hosts' tests (`Engine::kept_probe`). Not in the C ABI and never in a shipping build (feature `kept-probe`).
///
/// # Safety
/// `engine` is a live handle owned by the calling thread (docs/spec/c-abi.md §1).
#[cfg(any(test, feature = "kept-probe"))]
pub unsafe fn kept_probe(engine: *const ShanjieEngine) -> crate::engine::KeptProbe {
    // SAFETY: forwarded caller contract.
    unsafe { &(*engine).0 }.kept_probe()
}

/// `kept_probe` for a job that is out: the items of its tray (`KeptProbe::scores`) and their characters. A closed tray holds none, whatever the engine
/// points at by now.
///
/// # Safety
/// `job` is a live job; it may be running on another thread.
#[cfg(any(test, feature = "kept-probe"))]
pub unsafe fn kept_job_probe(job: *const ShanjieRerankJob) -> (usize, usize) {
    // SAFETY: forwarded caller contract; only shared references are ever made to a job.
    unsafe { &(*job).job }.kept_scores()
}

/// Release cached working memory and rebuildable caches without disturbing active composition,
/// user context, candidates, prediction row or learner (docs/spec/c-abi.md §4.3, §5.4, SEC-3A-03). Pending rerank and row
/// jobs still run and apply, but a row job for which the small model still has words to begin on no longer runs it
/// (docs/spec/privacy.md §5.2): its row keeps the order it would have without one. Does not call `discard(engine)` on code 4.
///
/// # Safety
/// `engine` is NULL or a live handle owned by the calling thread (docs/spec/c-abi.md §1).
#[no_mangle]
pub unsafe extern "C" fn shanjie_engine_trim_memory(engine: *mut ShanjieEngine) -> i32 {
    guard(|| {
        if engine.is_null() {
            return SHANJIE_ERR_NULL;
        }
        // SAFETY: live handle, single-threaded use (docs/spec/c-abi.md §1).
        let e = unsafe { &mut (*engine).0 };
        e.trim_memory();
        #[cfg(test)]
        tests::inject_trim();
        SHANJIE_OK
    })
}

/// # Safety
/// `output` is NULL or an output from this library not yet freed.
#[no_mangle]
pub unsafe extern "C" fn shanjie_output_free(output: *mut ShanjieOutput) {
    guard(|| {
        if !output.is_null() {
            // SAFETY: every output is a boxed `OwnedOutput` (see `to_c`), freed once (docs/spec/c-abi.md §1).
            drop(unsafe { Box::from_raw(output.cast::<OwnedOutput>()) });
        }
        SHANJIE_OK
    });
}

#[cfg(test)]
mod tests {
    //! docs/spec/c-abi.md §9. Every test that calls an export runs in a child process: the exports install a
    //! process-wide silent panic hook, which would otherwise hide panic messages of the other
    //! unit tests in this binary.
    use super::*;
    use crate::eval::{parse_rows, usable};
    use crate::{decode_beam, NoLearning, BEAM_S1};
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::process::Command;

    /// The shells' first settings are held against this macro, and the pack file against `PACK_DEFAULT`: one value.
    #[test]
    fn the_header_has_the_default_packs_of_the_engine() {
        let header = include_str!("../include/shanjie.h");
        let value = header.lines().find_map(|l| l.strip_prefix("#define SHANJIE_PACK_DEFAULT ")).and_then(|l| l.split('u').next()).expect("the macro, a plain number");
        assert_eq!(value.parse::<u32>(), Ok(crate::engine::PACK_DEFAULT));
    }

    /// Selects which child test runs (value = the child test's name).
    const CHILD_ENV: &str = "SHANJIE_FFI_CHILD";
    /// Positive control: leave the default panic hook in place.
    pub(super) const DEFAULT_HOOK_ENV: &str = "SHANJIE_FFI_DEFAULT_HOOK";
    /// Decodes from the tiny lexicon below; typed as keys `v u p space 1 p space` (standard).
    const MARKER: &str = "鑫犇";

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static PAYLOAD: RefCell<String> = const { RefCell::new(String::new()) };
    }

    /// Injection point in `shanjie_engine_key`: when armed, panic once with the preedit in the payload.
    pub(super) fn inject(o: &Output) {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected panic: {}", o.preedit);
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    /// Injection point in `shanjie_rerank_run`: when armed, panic once with the job's candidate text in the payload.
    pub(super) fn inject_run(j: &RerankJob) {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected panic: {}", j.texts());
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    /// Injection point in `shanjie_pred_run`: when armed, panic once with the job's typed text in the payload.
    pub(super) fn inject_pred_run(j: &PredJob) {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected panic: {}", j.texts());
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    /// Injection point in `shanjie_engine_trim_memory`: when armed, panic once with a marker payload.
    pub(super) fn inject_trim() {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected trim panic: {MARKER}");
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    /// Injection point in `shanjie_engine_user_words_import`: when armed, panic once with the input bytes in the payload.
    pub(super) fn inject_import(bytes: &[u8]) {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected import panic: {}", String::from_utf8_lossy(bytes));
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    /// Injection point in `shanjie_engine_inspect_reading`: when armed, panic once with the query in the payload.
    pub(super) fn inject_inspect(query: &str) {
        if ARMED.with(|a| a.replace(false)) {
            let msg = format!("injected inspect panic: {query}");
            PAYLOAD.with(|p| *p.borrow_mut() = msg.clone());
            std::panic::panic_any(msg);
        }
    }

    thread_local!(static FREED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });

    /// What the strings of a list hold when their memory is given back.
    pub(super) fn freed(text: &[u8]) {
        FREED.with_borrow_mut(|f| f.extend_from_slice(text));
    }

    fn is_child(name: &str) -> bool {
        std::env::var(CHILD_ENV).is_ok_and(|v| v == name)
    }

    fn run_child(name: &str, default_hook: bool) -> (bool, String, String) {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", &format!("ffi::tests::{name}"), "--nocapture"])
            .env(CHILD_ENV, name)
            .env_remove(DEFAULT_HOOK_ENV);
        if default_hook {
            c.env(DEFAULT_HOOK_ENV, "1");
        }
        let o = c.output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
    }

    fn key(kind: u32, ch: char) -> ShanjieKey {
        ShanjieKey { kind, ch: ch as u32, modifiers: 0 }
    }
    const CHAR: u32 = 1;
    const SPACE: u32 = 2;
    const ENTER: u32 = 3;
    const BACKSPACE: u32 = 4;
    const ESC: u32 = 6;
    /// Leaves a composition intact, so an empty preedit after it proves the reset.
    const LEFT: u32 = 7;

    /// A data dir with a tiny base lexicon and an empty overlay.
    fn tiny_dir(tag: &str, base: &[u8]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shanjie-ffi-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("bopomola-data.txt"), base).unwrap();
        std::fs::write(d.join("overlay-add.tsv"), "").unwrap();
        std::fs::write(d.join("sandhi-add.tsv"), "").unwrap();
        std::fs::write(d.join("names-add.tsv"), "").unwrap();
        std::fs::write(d.join("demote.tsv"), "").unwrap();
        std::fs::write(d.join("variant-order.tsv"), "").unwrap();
        // load_lm reads the reading-decode exemptions too (docs/spec/decoder.md §5): none here.
        std::fs::write(d.join("std-exempt.tsv"), "").unwrap();
        // load_lexicon_extra_mode reads the rerank-protect words too (docs/spec/lexicon-and-packs.md §2.12): none here.
        std::fs::write(d.join("rerank-protect.tsv"), "").unwrap();
        d
    }

    fn new_engine(dir: &Path, layout: u32) -> *mut ShanjieEngine {
        let c = CString::new(dir.to_str().unwrap()).unwrap();
        let mut e = ptr::null_mut();
        assert!(unsafe { shanjie_engine_new(c.as_ptr(), layout, &mut e) } == 0, "engine_new");
        e
    }

    /// Sends one key; returns (code, preedit, commit) and frees the output.
    fn send(e: *mut ShanjieEngine, k: ShanjieKey) -> (i32, String, String) {
        let mut o = ptr::null_mut();
        let rc = unsafe { shanjie_engine_key(e, k, &mut o) };
        if o.is_null() {
            return (rc, String::new(), String::new());
        }
        // SAFETY: test-only read of a live output.
        let r = unsafe {
            let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
            (rc, s((*o).preedit), s((*o).commit))
        };
        unsafe { shanjie_output_free(o) };
        r
    }

    // ---- R2 panic + positive control ----

    #[test]
    fn child_panic() {
        if !is_child("child_panic") {
            return;
        }
        let dir = tiny_dir("panic", "ㄒㄧㄣ 鑫 -1.0\nㄅㄣ 犇 -1.0\n".as_bytes());
        let e = new_engine(&dir, 0);
        // docs/spec/semantic-rerank.md §5.2: the English word of the left text is held until the reset after code 4, and so is the context recurrence
        // set (docs/spec/decoder.md §4.6): one pair here.
        let held = |e: *mut ShanjieEngine| {
            // SAFETY: test-only read of a live handle.
            let x = unsafe { &(*e).0 };
            (x.left_full_chars(), x.recur_pairs())
        };
        assert!(set_left(e, "前文 Joe") == 0 && held(e) == (3, 1), "left text held");
        for c in ['v', 'u', 'p'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        assert!(send(e, key(SPACE, '\0')).0 == 0, "typing");
        for c in ['1', 'p'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        ARMED.with(|a| a.set(true));
        let mut o: *mut ShanjieOutput = ptr::NonNull::dangling().as_ptr();
        let rc = unsafe { shanjie_engine_key(e, key(SPACE, '\0'), &mut o) };
        assert!(rc == 4, "panic maps to code 4");
        assert!(o.is_null(), "out is NULL after a panic");
        assert!(PAYLOAD.with(|p| p.borrow().contains(MARKER)), "payload carries the marker");
        assert!(held(e) == (0, 0), "the left text went with the reset after code 4");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "engine was reset after code 4");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The context recurrence set (docs/spec/decoder.md §4.6) over the C ABI: NULL, "" and text that is not UTF-8 (code 2)
    /// each empty it, with `left_full`, and ㄈㄢˇ ㄧㄥˋ then shows what it shows with no left text (反應); right after a left text holding 反映 it
    /// shows 反映. The real lexicon and n-gram model.
    #[test]
    fn null_empty_and_non_utf8_left_texts_clear_the_recurrence_set() {
        let e = new_engine(&root().join("data/lexicon"), 0);
        let lm = CString::new(root().join("data/lm/bigram.sjlm").to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "load_lm");
        let held = || {
            // SAFETY: test-only read of a live handle.
            let x = unsafe { &(*e).0 };
            (x.left_full_chars(), x.recur_pairs())
        };
        let shown = || {
            let mut p = String::new();
            for k in ["ㄈㄢˇ", "ㄧㄥˋ"].iter().flat_map(|s| keys_of(Layout::Standard, s)) {
                let (rc, preedit, _) = send(e, k);
                assert!(rc == 0, "typing");
                p = preedit;
            }
            assert!(send(e, key(ESC, '\0')).0 == 0);
            p
        };
        let with_a = "昨天看到的反映讓人在意，我說Joe";
        assert!(set_left(e, with_a) == 0 && shown() == "反映", "premise: the left text decides");
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();
        for what in ["NULL", "empty", "not UTF-8"] {
            assert!(set_left(e, with_a) == 0 && held() == (3, crate::lm::RecurGrams::from_text(with_a).len()) && held().1 > 0, "{what}: premise, held");
            let rc = match what {
                "NULL" => unsafe { shanjie_engine_set_left_context(e, ptr::null()) },
                "empty" => set_left(e, ""),
                _ => unsafe { shanjie_engine_set_left_context(e, bad_utf8.as_ptr()) },
            };
            assert!(rc == if what == "not UTF-8" { SHANJIE_ERR_INVALID } else { SHANJIE_OK }, "{what}: code");
            assert!(held() == (0, 0), "{what}: cleared");
            assert!(shown() == "反應", "{what}: as with no left text");
        }
        unsafe { shanjie_engine_free(e) };
    }

    /// docs/spec/semantic-rerank.md §3.1.1 over the C ABI: the real lexicon, n-gram model, small model and colloquial table, rerank on. The fixture
    /// core/tests/engine_pool_recur.rs had until 會意 SJ-SR-10-31M: after its 44-character left text the jobs of ㄩˇ ㄧˋ ㄧㄝˇ ㄘㄨㄛˋ ㄗˋ carry a pool weight and
    /// 語義也錯字 stays; with no left text they carry none (the comparison here is with no left text, so the fixture still serves).
    const POOL_LEFT: &str = "我們今天下午在會議室討論了很多事情最後大家都同意先這樣做。錯字，這是不是語義模型太爛啊（";
    const POOL_READING: [&str; 5] = ["ㄩˇ", "ㄧˋ", "ㄧㄝˇ", "ㄘㄨㄛˋ", "ㄗˋ"];

    fn pool_engine() -> *mut ShanjieEngine {
        let e = new_engine(&root().join("data/lexicon"), 0);
        let path = |f: &str| CString::new(root().join("data/lm").join(f).to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, path("bigram.sjlm").as_ptr()) } == 0, "load_lm");
        assert!(unsafe { shanjie_engine_load_tinylm(e, path("tinylm.sjtl").as_ptr()) } == 0, "load_tinylm");
        if root().join("data/lm/colloquial.sjlm").is_file() {
            assert!(unsafe { shanjie_engine_load_colloquial(e, path("colloquial.sjlm").as_ptr()) } == 0, "load_colloquial");
        }
        assert!(set_rerank(e, 1).0 == 0, "rerank on");
        e
    }

    /// Types `syls` through the C ABI, running and applying every job; (the preedit, whether any job carried a pool weight).
    fn pool_type(e: *mut ShanjieEngine, syls: &[&str]) -> (String, bool) {
        let (mut shown, mut weighted) = (String::new(), false);
        for k in syls.iter().flat_map(|s| keys_of(Layout::Standard, s)) {
            let (rc, preedit, _) = send(e, k);
            assert!(rc == 0, "typing");
            shown = preedit;
            let (rc, j) = take(e);
            assert!(rc == 0, "take");
            if !j.is_null() {
                // SAFETY: test-only read of a live job.
                weighted |= unsafe { &(*j).job }.pool_bonus().iter().flatten().any(|&b| b != 0.0);
                assert!(unsafe { shanjie_rerank_run(j) } == 0, "run");
                let (rc, p) = apply(e, j);
                if rc == 0 {
                    shown = p;
                }
                unsafe { shanjie_rerank_free(j) };
            }
        }
        (shown, weighted)
    }

    /// NULL, "" and text that is not UTF-8 each leave the next composition without the pool weight (its jobs carry none, and it shows what it shows with
    /// no left text); right after the long left text the weight acts.
    #[test]
    fn null_empty_and_non_utf8_left_texts_turn_the_pool_weight_off() {
        let e = pool_engine();
        let none = pool_type(e, &POOL_READING);
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(!none.1, "no left text, no weight");
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();
        for what in ["NULL", "empty", "not UTF-8"] {
            assert!(set_left(e, POOL_LEFT) == 0);
            let on = pool_type(e, &POOL_READING);
            assert!(send(e, key(ESC, '\0')).0 == 0);
            assert!(on.1 && on.0 == "語義也錯字" && on.0 != none.0, "{what}: premise, the weight acts");
            assert!(set_left(e, POOL_LEFT) == 0);
            let rc = match what {
                "NULL" => unsafe { shanjie_engine_set_left_context(e, ptr::null()) },
                "empty" => set_left(e, ""),
                _ => unsafe { shanjie_engine_set_left_context(e, bad_utf8.as_ptr()) },
            };
            assert!(rc == if what == "not UTF-8" { SHANJIE_ERR_INVALID } else { SHANJIE_OK }, "{what}: code");
            assert!(pool_type(e, &POOL_READING) == none, "{what}: as with no left text");
            assert!(send(e, key(ESC, '\0')).0 == 0);
        }
        unsafe { shanjie_engine_free(e) };
    }

    // ---- LINUX-MT-2 (docs/spec/semantic-rerank.md §2.4): set_rerank_threads / rerank_threads ----

    fn rerank_threads(e: *mut ShanjieEngine) -> u32 {
        let mut n = 99u32;
        assert!(unsafe { shanjie_engine_rerank_threads(e, &mut n) } == SHANJIE_OK, "rerank_threads");
        n
    }

    /// The codes and the read-back: 1 by default; NULL is 1; a value other than 1 or 4 is 2 with the state unchanged; 4 and 1 read back.
    /// (4 builds the process's pool in this test process; the tests that need a process without one run in children.)
    #[test]
    fn rerank_threads_codes_and_read_back() {
        let e = new_engine(&root().join("data/lexicon"), 0);
        let mut n = 0u32;
        assert!(rerank_threads(e) == 1, "default");
        assert!(unsafe { shanjie_engine_rerank_threads(ptr::null_mut(), &mut n) } == SHANJIE_ERR_NULL);
        assert!(unsafe { shanjie_engine_rerank_threads(e, ptr::null_mut()) } == SHANJIE_ERR_NULL);
        assert!(unsafe { shanjie_engine_set_rerank_threads(ptr::null_mut(), 4) } == SHANJIE_ERR_NULL);
        for bad in [0u32, 2, 3, 5, 8, u32::MAX] {
            assert!(unsafe { shanjie_engine_set_rerank_threads(e, bad) } == SHANJIE_ERR_INVALID, "{bad}");
            assert!(rerank_threads(e) == 1, "{bad}: unchanged");
        }
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 4) } == SHANJIE_OK);
        assert!(rerank_threads(e) == 4);
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 7) } == SHANJIE_ERR_INVALID);
        assert!(rerank_threads(e) == 4, "a bad value keeps 4");
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 1) } == SHANJIE_OK);
        assert!(rerank_threads(e) == 1);
        unsafe { shanjie_engine_free(e) };
    }

    /// Design §9 (a), in a child process (the pool is one per process): when the pool's threads cannot be started, set 4 is code 4, the
    /// engine reads back 1, no pool was counted as built, and a second set 4 fails the same way (nothing is tried again).
    #[test]
    fn child_rerank_threads_failed_build() {
        if !is_child("child_rerank_threads_failed_build") {
            return;
        }
        crate::tinylm::rowpool::test_hooks::arm_fail_next_build();
        let e = new_engine(&root().join("data/lexicon"), 0);
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 4) } == SHANJIE_ERR_INTERNAL, "a failed build is code 4");
        assert!(rerank_threads(e) == 1, "and the engine stays at 1");
        assert_eq!(crate::tinylm::rowpool::stats().builds, 0, "no pool counted");
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 4) } == SHANJIE_ERR_INTERNAL, "not tried again");
        assert!(rerank_threads(e) == 1);
        unsafe { shanjie_engine_free(e) };
        println!("child-ok");
    }

    #[test]
    fn rerank_threads_failed_build() {
        let (ok, out, err) = run_child("child_rerank_threads_failed_build", false);
        assert!(ok && out.contains("child-ok"), "child failed: {out} {err}");
    }

    /// Design §9 (b), in a child process: with 1 (set explicitly) and the real models, running the jobs of a composition builds no pool
    /// and no worker segment runs.
    #[test]
    fn child_rerank_threads_one_builds_nothing() {
        if !is_child("child_rerank_threads_one_builds_nothing") {
            return;
        }
        let e = pool_engine();
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 1) } == SHANJIE_OK);
        assert!(set_left(e, POOL_LEFT) == 0);
        let _ = pool_type(e, &POOL_READING);
        let s = crate::tinylm::rowpool::stats();
        assert_eq!((s.builds, s.segments), (0, 0), "set 1: no pool, no segment");
        unsafe { shanjie_engine_free(e) };
        println!("child-ok");
    }

    #[test]
    fn rerank_threads_one_builds_nothing() {
        let (ok, out, err) = run_child("child_rerank_threads_one_builds_nothing", false);
        assert!(ok && out.contains("child-ok"), "child failed: {out} {err}");
    }

    /// Design §4 and §9, the whole failure path (not on Apple, where the products run on Accelerate and never reach `gemm_q8`): a worker
    /// segment's panic in a job of an engine set to 4 makes `shanjie_rerank_run` return 4 and keep no result (`apply` changes nothing);
    /// the same job run again afterwards succeeds, so the pool is still usable; and its products did go through the pool.
    #[cfg(all(panic = "unwind", not(target_vendor = "apple")))]
    #[test]
    fn a_worker_panic_makes_rerank_run_return_4_and_keeps_no_result() {
        use crate::tinylm::rowpool::{stats, test_hooks};
        let e = pool_engine();
        assert!(unsafe { shanjie_engine_set_rerank_threads(e, 4) } == SHANJIE_OK);
        assert!(set_left(e, POOL_LEFT) == 0);
        let mut job: *mut ShanjieRerankJob = ptr::null_mut();
        for k in POOL_READING.iter().flat_map(|s| keys_of(Layout::Standard, s)) {
            assert!(send(e, k).0 == 0, "typing");
            let (rc, j) = take(e);
            assert!(rc == 0, "take");
            if !j.is_null() {
                if !job.is_null() {
                    unsafe { shanjie_rerank_free(job) };
                }
                job = j;
            }
        }
        assert!(!job.is_null(), "the composition made a job");
        test_hooks::set(test_hooks::CallInject { job_panic: 0b111, ..Default::default() });
        let rc = unsafe { shanjie_rerank_run(job) };
        test_hooks::set(test_hooks::CallInject::default());
        assert!(rc == SHANJIE_ERR_INTERNAL, "a worker's panic is code 4, got {rc}");
        assert!(apply(e, job).0 == SHANJIE_NO_CHANGE, "no result kept");
        let before = stats().segments;
        assert!(unsafe { shanjie_rerank_run(job) } == SHANJIE_OK, "the pool still works");
        assert!(stats().segments > before, "the job's products went through the pool");
        unsafe { shanjie_rerank_free(job) };
        unsafe { shanjie_engine_free(e) };
    }

    /// Code 4 (an injected panic in a key) resets the engine: the composition after it carries no pool weight and shows what it shows with no left
    /// text; the same engine with the left text set again weighs the pool.
    #[test]
    fn child_panic_pool_weight() {
        if !is_child("child_panic_pool_weight") {
            return;
        }
        let e = pool_engine();
        let none = pool_type(e, &POOL_READING);
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(set_left(e, POOL_LEFT) == 0);
        pool_type(e, &POOL_READING[..2]);
        ARMED.with(|a| a.set(true));
        let mut o: *mut ShanjieOutput = ptr::NonNull::dangling().as_ptr();
        let k = keys_of(Layout::Standard, POOL_READING[2])[0];
        assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 4 && o.is_null(), "panic maps to code 4");
        let after = pool_type(e, &POOL_READING);
        assert!(after == none && !after.1, "no weight after code 4");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(set_left(e, POOL_LEFT) == 0);
        let again = pool_type(e, &POOL_READING);
        assert!(again.1 && again.0 == "語義也錯字", "premise: the left text set again acts");
        unsafe { shanjie_engine_free(e) };
    }

    #[test]
    fn pool_weight_after_code_4() {
        let (ok, out, err) = run_child("child_panic_pool_weight", false);
        assert!(ok, "pool weight child failed: {err}");
        assert!(out.contains("1 passed"), "child test actually ran");
    }

    #[test]
    fn r2_panic_marker_never_reaches_stdout_or_stderr() {
        let (ok, out, err) = run_child("child_panic", false);
        assert!(ok, "quiet child failed");
        assert!(!out.contains(MARKER) && !err.contains(MARKER), "marker leaked with the silent hook");
        assert!(out.contains("1 passed"), "child test actually ran");
        // Positive control: the same child with the default hook must show the marker.
        let (ok, out, err) = run_child("child_panic", true);
        assert!(ok, "default-hook child failed");
        assert!(out.contains("1 passed"), "default-hook child actually ran");
        assert!(err.contains(MARKER), "positive control: default hook did not print the marker");
    }

    // ---- C-ABI replay of the first 20 rows of docs/spec/c-abi.md §9 ----

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
    }

    fn dev_texts() -> Vec<String> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(root().join("eval/dev"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "txt"))
            .collect();
        files.sort();
        files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect()
    }

    fn keys_of(layout: Layout, syl: &str) -> Vec<ShanjieKey> {
        let mut v = Vec::new();
        let mut toned = false;
        for c in syl.chars() {
            match layout.key_of_tone(c) {
                Some(tk) => {
                    v.push(key(CHAR, tk));
                    toned = true;
                }
                None => v.push(key(CHAR, layout.key_of_symbol(c).expect("symbol has a key"))),
            }
        }
        if !toned {
            v.push(key(SPACE, '\0'));
        }
        v
    }

    #[test]
    fn child_replay() {
        if !is_child("child_replay") {
            return;
        }
        let data = root().join("data/lexicon");
        let lex = crate::engine::load_lexicon(&data).unwrap();
        let mut rows = Vec::new();
        for t in dev_texts() {
            rows.extend(parse_rows(&t).unwrap());
        }
        let mut rows = usable(&lex, rows);
        rows.truncate(20);
        assert!(rows.len() == 20, "20 usable rows");
        for (code, layout) in [(0, Layout::Standard), (1, Layout::Eten)] {
            let e = new_engine(&data, code);
            for (i, r) in rows.iter().enumerate() {
                let syls = match &r.reading {
                    Some(s) => s.clone(),
                    None => lex.to_syllables(&r.sent).expect("usable row"),
                };
                let want = decode_beam(&lex, &syls, &mut NoLearning, BEAM_S1).unwrap()[0].1.concat();
                let mut keys: Vec<ShanjieKey> = syls.iter().flat_map(|s| keys_of(layout, s)).collect();
                keys.push(key(ENTER, '\0'));
                let mut got = String::new();
                for k in keys {
                    let (rc, _, commit) = send(e, k);
                    assert!(rc == 0, "key code at row {}", i + 1);
                    got.push_str(&commit);
                }
                assert!(got == want, "replay mismatch at row {}", i + 1);
            }
            unsafe { shanjie_engine_free(e) };
        }
    }

    #[test]
    fn c_abi_replay_20_rows_prints_only_harness_lines() {
        let (ok, out, err) = run_child("child_replay", false);
        assert!(ok, "replay child failed");
        let all = format!("{out}{err}");
        for line in all.lines() {
            let harness = line.is_empty()
                || line == "running 1 test"
                || line == "test ffi::tests::child_replay ... ok"
                || line.starts_with("test result: ok. 1 passed; 0 failed;");
            assert!(harness, "child printed a non-harness line");
        }
        assert!(all.contains("test ffi::tests::child_replay ... ok"), "child test actually ran");
        assert!(all.is_ascii(), "child printed non-ASCII text");
        // Superset of the 20 rows: every dev sentence and confirmed reading.
        for t in dev_texts() {
            for r in parse_rows(&t).unwrap() {
                assert!(!all.contains(&r.sent), "sentence leaked");
                if let Some(s) = &r.reading {
                    assert!(!all.contains(&s.join(" ")) && !all.contains(&s.concat()), "reading leaked");
                }
            }
        }
    }

    // ---- NULL frees, error codes, ownership ----

    /// Non-NULL garbage to prove the export overwrites `*out`.
    fn sentinel<T>() -> *mut T {
        ptr::NonNull::dangling().as_ptr()
    }

    #[test]
    fn child_errors() {
        if !is_child("child_errors") {
            return;
        }
        unsafe {
            shanjie_engine_free(ptr::null_mut());
            shanjie_output_free(ptr::null_mut());
        }
        // ㄋㄧˇ decodes to a NUL character: CString creation fails -> code 4.
        let dir = tiny_dir("errors", b"\xe3\x84\x8b\xe3\x84\xa7\xcb\x87 \x00 -1.0\n\xe3\x84\x8f\xe3\x84\xa0\xcb\x87 \xe5\xa5\xbd -1.0\n");
        let dir_c = CString::new(dir.to_str().unwrap()).unwrap();
        let missing = CString::new(dir.join("missing").to_str().unwrap()).unwrap();
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();

        // engine_new
        let mut e: *mut ShanjieEngine = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, ptr::null_mut()) } == 1, "new out NULL");
        assert!(unsafe { shanjie_engine_new(ptr::null(), 0, &mut e) } == 1 && e.is_null(), "new dir NULL");
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 3, &mut e) } == 0 && !e.is_null(), "new layout pinyin");
        unsafe { shanjie_engine_free(e) };
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 4, &mut e) } == 2 && e.is_null(), "new layout");
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(bad_utf8.as_ptr(), 0, &mut e) } == 2 && e.is_null(), "new non-UTF-8");
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(missing.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing dir");
        std::fs::remove_file(dir.join("overlay-add.tsv")).unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing overlay");
        std::fs::write(dir.join("overlay-add.tsv"), "").unwrap();
        std::fs::remove_file(dir.join("sandhi-add.tsv")).unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing sandhi-add.tsv");
        std::fs::write(dir.join("sandhi-add.tsv"), "").unwrap();
        // docs/spec/models.md §3.5, §8.1: the names layer is required like overlay-add.tsv, never silently skipped.
        std::fs::remove_file(dir.join("names-add.tsv")).unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing names-add.tsv");
        std::fs::write(dir.join("names-add.tsv"), "").unwrap();
        // demote.tsv is required like the other lexicon files, and a malformed one fails the same way.
        std::fs::remove_file(dir.join("demote.tsv")).unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing demote.tsv");
        // Malformed rows, and a well-formed row that names no lexicon entry, fail the same way.
        for bad in [
            "a\tb\t2.0\treading\n",
            "ㄍ\t睪\t0\treading\tx\n",
            "ㄍ\t睪\tnan\treading\tx\n",
            "ㄍ\t睪\t1\treading\tx\nㄍ\t睪\t2\treading\tx\n",
            "ㄍ\t睪\t1\treading\tx\n",
        ] {
            std::fs::write(dir.join("demote.tsv"), bad).unwrap();
            e = sentinel();
            assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new bad demote.tsv");
        }
        std::fs::write(dir.join("demote.tsv"), "").unwrap();
        // docs/spec/decoder.md §2.3: variant-order.tsv is required like demote.tsv; a malformed row, or a row naming a spelling
        // the lexicon lacks under that reading, fails the same way (a row of the tiny lexicon's own words is the one good case).
        std::fs::remove_file(dir.join("variant-order.tsv")).unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new missing variant-order.tsv");
        e = sentinel();
        assert!(
            unsafe { shanjie_engine_new_packs(dir_c.as_ptr(), 0, std::ptr::null(), 0, &mut e) } == 3 && e.is_null(),
            "new_packs missing variant-order.tsv"
        );
        for bad in ["a\tb\tc\n", "ㄅ\t甲\t乙\tx\n", "ㄅ\t甲\t甲\tx\n"] {
            std::fs::write(dir.join("variant-order.tsv"), bad).unwrap();
            e = sentinel();
            assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new bad variant-order.tsv");
        }
        std::fs::write(dir.join("variant-order.tsv"), "").unwrap();
        // docs/spec/decoder.md §4.8: word-boost.tsv is optional (the directory has had none so far), but one that is there must hold: a malformed
        // row, a layer that is neither name, the same key twice, a `base` row that is no row of the base or the overlay, and a `school-list` row
        // that is no school-list row of names-add.tsv each fail with 3; a table of right rows loads.
        for bad in [
            "\u{597d}\t\u{310f}\u{3120}\u{02c7}\tbase\n",
            "\u{597d}\t\u{310f}\u{3120}\u{02c7}\tnames\tn\n",
            "\u{597d}\t\u{310f}\u{3120}\u{02c7}\tbase\tn\n\u{597d}\t\u{310f}\u{3120}\u{02c7}\tbase\tn\n",
            "\u{58de}\t\u{310f}\u{3120}\u{02c7}\tbase\tn\n",
            "\u{597d}\t\u{310f}\u{3120}\u{02c7}\tschool-list\tn\n",
        ] {
            std::fs::write(dir.join("word-boost.tsv"), bad).unwrap();
            e = sentinel();
            assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 3 && e.is_null(), "new bad word-boost.tsv");
            e = sentinel();
            assert!(unsafe { shanjie_engine_new_packs(dir_c.as_ptr(), 0, std::ptr::null(), 0, &mut e) } == 3 && e.is_null(), "new_packs bad word-boost.tsv");
        }
        std::fs::write(dir.join("word-boost.tsv"), "# a comment\n\u{597d}\t\u{310f}\u{3120}\u{02c7}\tbase\tn\n").unwrap();
        e = sentinel();
        assert!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 0, &mut e) } == 0 && !e.is_null(), "new with a word-boost.tsv of right rows");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_file(dir.join("word-boost.tsv")).unwrap();
        let e = new_engine(&dir, 0);

        // engine_set_demote (docs/spec/decoder.md §2.4): codes like set_profile.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_demote(e, 1, ptr::null_mut()) } == 1, "set_demote out NULL");
        assert!(unsafe { shanjie_engine_set_demote(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_demote engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_demote(e, v, &mut o) } == 2 && o.is_null(), "set_demote out of range");
        }
        for v in [0, 1] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_demote(e, v, &mut o) } == 0 && !o.is_null(), "set_demote 0/1");
            unsafe { shanjie_output_free(o) };
        }

        // engine_set_prediction (docs/spec/prediction.md §7): codes like set_demote.
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_prediction(e, 1, ptr::null_mut()) } == 1, "set_prediction out NULL");
        assert!(unsafe { shanjie_engine_set_prediction(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_prediction engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_prediction(e, v, &mut o) } == 2 && o.is_null(), "set_prediction out of range");
        }
        for v in [0, 1] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_prediction(e, v, &mut o) } == 0 && !o.is_null(), "set_prediction 0/1");
            unsafe { shanjie_output_free(o) };
        }

        // engine_set_abbreviation / engine_set_candidate_length_cap (docs/spec/prediction.md §6, §7): codes like set_prediction.
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_abbreviation(e, 1, ptr::null_mut()) } == 1, "set_abbreviation out NULL");
        assert!(unsafe { shanjie_engine_set_abbreviation(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_abbreviation engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_abbreviation(e, v, &mut o) } == 2 && o.is_null(), "set_abbreviation out of range");
        }
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, 1, ptr::null_mut()) } == 1, "set_candidate_length_cap out NULL");
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_candidate_length_cap engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, v, &mut o) } == 2 && o.is_null(), "set_candidate_length_cap out of range");
        }
        for v in [1, 0] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, v, &mut o) } == 0 && !o.is_null(), "set_candidate_length_cap 0/1");
            unsafe { shanjie_output_free(o) };
        }
        for v in [0, 1] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_abbreviation(e, v, &mut o) } == 0 && !o.is_null(), "set_abbreviation 0/1");
            unsafe { shanjie_output_free(o) };
        }
        // On (the loop ended with 1), but this engine has no model and so no row to resolve units with: ㄋ then ㄔ replace.
        send(e, key(CHAR, 's'));
        assert!(send(e, key(CHAR, 't')).1.chars().count() == 1, "no model: one unit");
        assert!(send(e, key(ESC, '\0')).0 == 0, "esc");

        // engine_key
        o = sentinel();
        assert!(unsafe { shanjie_engine_key(e, key(ESC, '\0'), ptr::null_mut()) } == 1, "key out NULL");
        assert!(unsafe { shanjie_engine_key(ptr::null_mut(), key(ESC, '\0'), &mut o) } == 1 && o.is_null(), "key engine NULL");
        for (kind, ch) in [(0, 0x61), (17, 0x61), (16, 0), (16, 0x61), (16, 0xD800), (16, 0x110000), (CHAR, 0xD800), (CHAR, 0x110000)] {
            o = sentinel();
            let k = ShanjieKey { kind, ch, modifiers: 0 };
            assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 2 && o.is_null(), "key invalid");
        }
        // Valid KEYPAD (kind 16) on empty composition passes through (rc 0, handled 0).
        for c in ['0', '1', '9', '.', '+', '-', '*', '/', '='] {
            o = sentinel();
            let k = ShanjieKey { kind: 16, ch: c as u32, modifiers: 0 };
            assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 0 && !o.is_null() && unsafe { (*o).handled == 0 }, "keypad empty passthrough");
            unsafe { shanjie_output_free(o) };
        }
        // `ch` is ignored for non-CHAR kinds.
        assert!(send(e, ShanjieKey { kind: ESC, ch: 0xD800, modifiers: 0 }).0 == 0, "non-CHAR ch ignored");
        // Interior NUL -> 4, NULL out, engine discarded.
        for c in ['s', 'u'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        o = sentinel();
        assert!(unsafe { shanjie_engine_key(e, key(CHAR, '3'), &mut o) } == 4 && o.is_null(), "interior NUL");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "reset after code 4");

        // engine_reset
        o = sentinel();
        assert!(unsafe { shanjie_engine_reset(e, 0, ptr::null_mut()) } == 1, "reset out NULL");
        assert!(unsafe { shanjie_engine_reset(ptr::null_mut(), 0, &mut o) } == 1 && o.is_null(), "reset engine NULL");
        o = sentinel();
        assert!(unsafe { shanjie_engine_reset(e, 3, &mut o) } == 2 && o.is_null(), "reset mode");

        // Ownership: an output outlives the engine; candidates NULL when closed.
        for c in ['c', 'l', '3'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        o = ptr::null_mut();
        assert!(unsafe { shanjie_engine_reset(e, 0, &mut o) } == 0, "reset commit");
        unsafe { shanjie_engine_free(e) };
        // SAFETY: test-only read of a live output after the engine is gone.
        unsafe {
            assert!(CStr::from_ptr((*o).commit).to_bytes() == "好".as_bytes(), "commit survives engine_free");
            assert!(CStr::from_ptr((*o).preedit).to_bytes().is_empty(), "preedit empty after reset");
            assert!((*o).candidate_count == 0 && (*o).candidates.is_null() && (*o).candidate_selected == -1, "closed");
            shanjie_output_free(o);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn error_codes_and_null_frees() {
        let (ok, out, _) = run_child("child_errors", false);
        assert!(ok, "error-code child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
    }

    /// Key scheme 2 through the C ABI (docs/spec/keys-and-composition.md §4.1.2): the setters' codes, the full-width state read back after `Shift+Space`, and the symbol menu from the
    /// file of the data folder.
    #[test]
    fn scheme_2_through_the_c_abi() {
        let dir = tiny_dir("scheme2", "ㄒㄧㄣ 鑫 -1.0\n".as_bytes());
        std::fs::write(dir.join("chewing-symbols.dat"), "※\n括號=（）\n").unwrap();
        let e = new_engine(&dir, 0);
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        for (scheme, layout) in [(2u32, 2u32), (1, 1), (0, 3), (0, 0), (2, 2)] {
            let (mut a, mut b) = (ptr::null_mut(), ptr::null_mut());
            assert!(unsafe { shanjie_engine_set_key_scheme(e, scheme, &mut a) } == 0 && !a.is_null());
            assert!(unsafe { shanjie_engine_set_punct_layout(e, layout, &mut b) } == 0 && !b.is_null());
            unsafe { shanjie_output_free(a) };
            unsafe { shanjie_output_free(b) };
        }
        for bad in [3u32, u32::MAX] {
            let mut a: *mut ShanjieOutput = sentinel();
            assert!(unsafe { shanjie_engine_set_key_scheme(e, bad, &mut a) } == 2 && a.is_null());
        }
        for bad in [4u32, u32::MAX] {
            let mut a: *mut ShanjieOutput = sentinel();
            assert!(unsafe { shanjie_engine_set_punct_layout(e, bad, &mut a) } == 2 && a.is_null());
        }
        // The full-width setter and getter: codes, then Shift+Space toggles what the getter reads.
        let mut on = 9u32;
        assert!(unsafe { shanjie_engine_full_width(ptr::null_mut(), &mut on) } == 1 && on == 9);
        assert!(unsafe { shanjie_engine_full_width(e, ptr::null_mut()) } == 1);
        assert!(unsafe { shanjie_engine_full_width(e, &mut on) } == 0 && on == 0);
        let mut a: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_full_width(ptr::null_mut(), 1, &mut a) } == 1 && a.is_null());
        assert!(unsafe { shanjie_engine_set_full_width(e, 1, ptr::null_mut()) } == 1);
        let mut a: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_full_width(e, 2, &mut a) } == 2 && a.is_null());
        assert!(unsafe { shanjie_engine_full_width(e, &mut on) } == 0 && on == 0, "a refused value changes nothing");
        assert!(unsafe { shanjie_engine_set_full_width(e, 1, &mut o) } == 0 && !o.is_null());
        unsafe { shanjie_output_free(o) };
        assert!(unsafe { shanjie_engine_full_width(e, &mut on) } == 0 && on == 1);
        let shift_space = ShanjieKey { kind: SPACE, ch: 0, modifiers: 1 };
        assert!(unsafe { shanjie_engine_key(e, shift_space, &mut o) } == 0 && unsafe { (*o).handled } == 1);
        unsafe { shanjie_output_free(o) };
        assert!(unsafe { shanjie_engine_full_width(e, &mut on) } == 0 && on == 0, "Shift+Space toggled it off");
        // The full-width keys of key scheme 1: 0 or 1, the same codes; what they do is core/tests/engine_scheme.rs's.
        assert!(unsafe { shanjie_engine_set_full_width_keys(e, 1, ptr::null_mut()) } == 1, "full-width keys: out NULL");
        let mut a: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_full_width_keys(ptr::null_mut(), 1, &mut a) } == 1 && a.is_null(), "full-width keys: engine NULL");
        let mut a: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_full_width_keys(e, 2, &mut a) } == 2 && a.is_null(), "full-width keys: out of range");
        for v in [0, 1] {
            assert!(unsafe { shanjie_engine_set_full_width_keys(e, v, &mut o) } == 0 && !o.is_null(), "full-width keys: set");
            unsafe { shanjie_output_free(o) };
        }
        // The symbol menu: the backtick opens two entries, a digit on the category opens its symbols, a digit on a symbol inserts it.
        assert!(unsafe { shanjie_engine_key(e, key(CHAR, '`'), &mut o) } == 0);
        let r = read_out(o);
        unsafe { shanjie_output_free(o) };
        assert!(r.0 == ["※", "括號"] && r.1 == 0 && r.4 == 2, "{r:?}");
        assert!(unsafe { shanjie_engine_key(e, key(CHAR, '2'), &mut o) } == 0);
        let r = read_out(o);
        unsafe { shanjie_output_free(o) };
        assert!(r.0 == ["（", "）"], "{r:?}");
        assert!(unsafe { shanjie_engine_key(e, key(CHAR, '2'), &mut o) } == 0);
        let r = read_out(o);
        unsafe { shanjie_output_free(o) };
        assert!(r.0.is_empty() && r.1 == -1 && r.5 == "）", "{r:?}");
        unsafe { shanjie_engine_free(e) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- s3b2 8.2: expand + pick ----

    /// Reads the candidates and the grid fields of a live output.
    fn read_out(o: *mut ShanjieOutput) -> (Vec<String>, i32, u32, u32, u32, String) {
        // SAFETY: test-only read of a live output.
        unsafe {
            let n = (*o).candidate_count as usize;
            let c = (0..n).map(|i| CStr::from_ptr(*(*o).candidates.add(i)).to_str().unwrap().to_string()).collect();
            let p = CStr::from_ptr((*o).preedit).to_str().unwrap().to_string();
            (c, (*o).candidate_selected, (*o).candidate_columns, (*o).candidate_first, (*o).candidate_total, p)
        }
    }

    #[test]
    fn child_pick() {
        if !is_child("child_pick") {
            return;
        }
        // 60 one-character candidates for ㄋㄧˇ: more than the 45 the grid shows.
        let base: String = (0..60).map(|i| format!("ㄋㄧˇ {} -1.0\n", char::from_u32(0x4E00 + i).unwrap())).collect();
        let dir = tiny_dir("pick", base.as_bytes());
        let e = new_engine(&dir, 0);
        let send_out = |k: ShanjieKey| {
            let mut o = ptr::null_mut();
            assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 0);
            let r = read_out(o);
            unsafe { shanjie_output_free(o) };
            r
        };
        let pick = |i: u32| {
            let mut o: *mut ShanjieOutput = sentinel();
            let rc = unsafe { shanjie_engine_pick(e, i, &mut o) };
            if rc != 0 {
                assert!(o.is_null(), "*out NULL on error");
                return (rc, None);
            }
            let r = read_out(o);
            unsafe { shanjie_output_free(o) };
            (rc, Some(r))
        };
        for c in ['s', 'u', '3'] {
            send(e, key(CHAR, c));
        }
        assert!(pick(0).0 == 2, "closed");
        let collapsed = send_out(key(SPACE, '\0'));
        assert!(collapsed.0.len() == 9 && collapsed.2 == 0 && collapsed.3 == 0 && collapsed.4 == 60);
        let grid = send_out(key(10, '\0'));
        assert!(grid.0.len() == 45 && grid.2 == 9 && grid.3 == 0 && grid.4 == 60 && grid.1 == 0);
        assert!(pick(45).0 == 2 && pick(u32::MAX).0 == 2, "outside the output, state unchanged");
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_pick(ptr::null_mut(), 0, &mut o) } == 1 && o.is_null(), "engine NULL");
        assert!(unsafe { shanjie_engine_pick(e, 0, ptr::null_mut()) } == 1, "out NULL");
        // five rows down: row 5, top row 1
        let mut last = grid;
        for _ in 0..5 {
            last = send_out(key(10, '\0'));
        }
        assert!(last.3 == 9 && last.1 == 36 && last.4 == 60 && last.0.len() == 45);
        let want = last.0[3].clone(); // candidate_first + 3 = list[12]
        let (rc, r) = pick(3);
        let r = r.unwrap();
        assert!(rc == 0 && r.5 == want && r.0.is_empty() && r.1 == -1 && r.2 == 0 && r.4 == 0);
        assert!(pick(0).0 == 2, "closed after a pick");
        unsafe { shanjie_engine_free(e) };
    }

    #[test]
    fn expand_and_pick_through_the_c_abi() {
        let (ok, out, _) = run_child("child_pick", false);
        assert!(ok, "pick child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
    }

    // ---- docs/spec/macos-shell.md §8.6.2 / 3.1: set_candidate_vertical, kinds 14 / 15, candidate_vertical ----

    const PAGE_UP: u32 = 14;
    const PAGE_DOWN: u32 = 15;
    const DOWN: u32 = 10;

    /// (code, handled, candidates, selected, columns, first, total, candidate_vertical) of one key; frees the output.
    fn vkey(e: *mut ShanjieEngine, k: ShanjieKey) -> (i32, i32, Vec<String>, i32, u32, u32, u32, u32) {
        let mut o = ptr::null_mut();
        let rc = unsafe { shanjie_engine_key(e, k, &mut o) };
        if rc != 0 {
            assert!(o.is_null(), "*out NULL on error");
            return (rc, 0, vec![], 0, 0, 0, 0, 0);
        }
        let (c, sel, cols, first, total, _) = read_out(o);
        // SAFETY: test-only read of a live output.
        let (handled, vert) = unsafe { ((*o).handled, (*o).candidate_vertical) };
        unsafe { shanjie_output_free(o) };
        (rc, handled, c, sel, cols, first, total, vert)
    }

    #[test]
    fn child_vertical() {
        if !is_child("child_vertical") {
            return;
        }
        let base: String = (0..30).map(|i| format!("ㄋㄧˇ {} -1.0\n", char::from_u32(0x4E00 + i).unwrap())).collect();
        let dir = tiny_dir("vertical", base.as_bytes());
        let e = new_engine(&dir, 0);

        // Codes, like set_prediction.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_vertical(e, 1, ptr::null_mut()) } == 1, "out NULL");
        assert!(unsafe { shanjie_engine_set_candidate_vertical(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_candidate_vertical(e, v, &mut o) } == 2 && o.is_null(), "out of range");
        }
        // set_candidate_forward has the same codes; its effect is core/tests/engine_candidate_forward.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_candidate_forward(e, 1, ptr::null_mut()) } == 1, "forward: out NULL");
        assert!(unsafe { shanjie_engine_set_candidate_forward(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "forward: engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_candidate_forward(e, v, &mut o) } == 2 && o.is_null(), "forward: out of range");
        }
        for v in [1, 0] {
            assert!(unsafe { shanjie_engine_set_candidate_forward(e, v, &mut o) } == 0 && !o.is_null(), "forward: set");
            assert!(unsafe { (*o).handled == 1 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // set_ctrl_punct has the same codes; its effect is core/tests/engine_ctrl_punct.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_ctrl_punct(e, 1, ptr::null_mut()) } == 1, "ctrl punct: out NULL");
        assert!(unsafe { shanjie_engine_set_ctrl_punct(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "ctrl punct: engine NULL");
        for v in [3, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_ctrl_punct(e, v, &mut o) } == 2 && o.is_null(), "ctrl punct: out of range");
        }
        for v in [1, 2, 0] {
            assert!(unsafe { shanjie_engine_set_ctrl_punct(e, v, &mut o) } == 0 && !o.is_null(), "ctrl punct: set");
            assert!(unsafe { (*o).handled == 1 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // The key-habit details have the same codes; their effect is core/tests/engine_key_habit.rs's. Back to 0 before the checks below.
        type Set = unsafe extern "C" fn(*mut ShanjieEngine, u32, *mut *mut ShanjieOutput) -> i32;
        for (set, max) in [(shanjie_engine_set_shift_punct as Set, 1), (shanjie_engine_set_backtick_key, 2), (shanjie_engine_set_shift_letter, 2)] {
            assert!(unsafe { set(e, 1, ptr::null_mut()) } == 1, "habit: out NULL");
            assert!(unsafe { set(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "habit: engine NULL");
            for v in [max + 1, 256, u32::MAX] {
                o = sentinel();
                assert!(unsafe { set(e, v, &mut o) } == 2 && o.is_null(), "habit: out of range");
            }
            for v in (0..=max).rev() {
                assert!(unsafe { set(e, v, &mut o) } == 0 && !o.is_null(), "habit: set");
                assert!(unsafe { (*o).handled == 1 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
                unsafe { shanjie_output_free(o) };
            }
        }
        // set_selection_keys has the same codes; its effect is core/tests/engine_selection_keys.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_selection_keys(e, 1, ptr::null_mut()) } == 1, "selection keys: out NULL");
        assert!(unsafe { shanjie_engine_set_selection_keys(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "selection keys: engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_selection_keys(e, v, &mut o) } == 2 && o.is_null(), "selection keys: out of range");
        }
        for v in [1, 0] {
            assert!(unsafe { shanjie_engine_set_selection_keys(e, v, &mut o) } == 0 && !o.is_null(), "selection keys: set");
            assert!(unsafe { (*o).handled == 1 && (*o).candidate_keys == 0 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // set_user_word_marking has the same codes; what the keys do then is core/tests/engine_user_words_marking.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_user_word_marking(e, 1, ptr::null_mut()) } == 1, "marking: out NULL");
        assert!(unsafe { shanjie_engine_set_user_word_marking(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "marking: engine NULL");
        for v in [2, 256, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_user_word_marking(e, v, &mut o) } == 2 && o.is_null(), "marking: out of range");
        }
        for v in [1, 0] {
            assert!(unsafe { shanjie_engine_set_user_word_marking(e, v, &mut o) } == 0 && !o.is_null(), "marking: set");
            assert!(unsafe { (*o).handled == 1 && (*o).user_word_marking == 0 && (*o).user_word_result == 0 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // set_symbol_menu: 0 or 1, the same codes; its effect is core/tests/engine_symbol_menu.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_symbol_menu(e, 1, ptr::null_mut()) } == 1, "symbol menu: out NULL");
        assert!(unsafe { shanjie_engine_set_symbol_menu(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "symbol menu: engine NULL");
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_symbol_menu(e, v, &mut o) } == 2 && o.is_null(), "symbol menu: out of range");
        }
        for v in [1, 0] {
            assert!(unsafe { shanjie_engine_set_symbol_menu(e, v, &mut o) } == 0 && !o.is_null(), "symbol menu: set");
            assert!(unsafe { (*o).handled == 1 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // set_space_behavior: 0, 1 or 2, the same codes; its effect is core/tests/engine_space_behavior.rs's. Back to 0 before the checks below.
        assert!(unsafe { shanjie_engine_set_space_behavior(e, 1, ptr::null_mut()) } == 1, "space: out NULL");
        assert!(unsafe { shanjie_engine_set_space_behavior(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "space: engine NULL");
        for v in [3, 256, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_space_behavior(e, v, &mut o) } == 2 && o.is_null(), "space: out of range");
        }
        for v in [1, 2, 0] {
            assert!(unsafe { shanjie_engine_set_space_behavior(e, v, &mut o) } == 0 && !o.is_null(), "space: set");
            assert!(unsafe { (*o).handled == 1 && CStr::from_ptr((*o).commit).to_bytes().is_empty() });
            unsafe { shanjie_output_free(o) };
        }
        // The failed calls changed nothing: the window still opens horizontal.
        for c in ['s', 'u', '3'] {
            send(e, key(CHAR, c));
        }
        let h = vkey(e, key(SPACE, '\0'));
        assert!(h.1 == 1 && h.2.len() == 9 && h.4 == 0 && h.7 == 0, "default horizontal, candidate_vertical 0");
        send(e, key(ESC, '\0'));
        // 1 turns it on; the snapshot (no window open) is handled 1 with no candidates.
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_vertical(e, 1, &mut o) } == 0 && !o.is_null(), "set 1");
        let snap = read_out(o);
        assert!(unsafe { (*o).handled == 1 && (*o).candidate_vertical == 0 } && snap.0.is_empty() && snap.1 == -1);
        unsafe { shanjie_output_free(o) };

        // Kinds 14 / 15 / 16 are accepted (not code 2); 17 is not. With no vertical window 14/15 are not handled.
        for kind in [PAGE_UP, PAGE_DOWN] {
            let r = vkey(e, key(kind, '\0'));
            assert!(r.0 == 0 && r.1 == 0, "no window: accepted, not handled");
        }
        o = sentinel();
        assert!(unsafe { shanjie_engine_key(e, key(17, '\0'), &mut o) } == 2 && o.is_null(), "kind 17");
        o = sentinel();
        assert!(unsafe { shanjie_engine_key(e, key(16, '\0'), &mut o) } == 2 && o.is_null(), "kind 16 invalid ch");

        // Vertical window: nine rows, columns 0, candidate_vertical 1; Down moves, Page Down turns by nine.
        let v = vkey(e, key(SPACE, '\0'));
        assert!(v.1 == 1 && v.2.len() == 9 && v.3 == 0 && v.4 == 0 && v.5 == 0 && v.6 == 30 && v.7 == 1, "vertical open");
        let d = vkey(e, key(DOWN, '\0'));
        assert!(d.2 == v.2 && d.3 == 1 && d.4 == 0 && d.7 == 1, "Down moves the selection, no grid");
        let p = vkey(e, key(PAGE_DOWN, '\0'));
        assert!(p.1 == 1 && p.3 == 0 && p.5 == 9 && p.2.len() == 9 && p.2 != v.2 && p.7 == 1, "Page Down by nine");
        let u = vkey(e, key(PAGE_UP, '\0'));
        assert!(u.2 == v.2 && u.5 == 0 && u.3 == 0 && u.7 == 1, "Page Up back");
        // Page Down with a modifier is not handled and the window stays.
        let m = vkey(e, ShanjieKey { kind: PAGE_DOWN, ch: 0, modifiers: 8 });
        assert!(m.1 == 0 && m.2 == v.2 && m.7 == 1, "COMMAND+Page Down passes through");
        // set_candidate_vertical(0) while the window is open: the snapshot is the open window, orientation kept.
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_vertical(e, 0, &mut o) } == 0);
        let snap = read_out(o);
        assert!(unsafe { (*o).candidate_vertical } == 1 && snap.0 == v.2 && snap.2 == 0 && snap.4 == 30, "open window unchanged");
        unsafe { shanjie_output_free(o) };
        let d = vkey(e, key(DOWN, '\0'));
        assert!(d.4 == 0 && d.7 == 1, "still vertical after the switch");
        send(e, key(ESC, '\0'));
        let h = vkey(e, key(SPACE, '\0'));
        assert!(h.2.len() == 9 && h.4 == 0 && h.7 == 0, "reopened horizontal");
        assert!(vkey(e, key(DOWN, '\0')).4 == 9, "horizontal Down expands the grid");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn candidate_vertical_through_the_c_abi() {
        let (ok, out, _) = run_child("child_vertical", false);
        assert!(ok, "vertical child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
    }

    // ---- S2c: load_lm / set_profile ----

    /// SJLM0001 (tools/build_lm.py): vocab `<s> </s> 心 鑫`, N 10, eos 4, D 0.75; one context `<s>`
    /// (total 4: 心 4). With the lexicon of `child_lm` (鑫 -1.0, 心 -4.0 for ㄒㄧㄣ) the single-syllable
    /// path picks 鑫 without LM and with chat (λ 0.5), 心 with formal (λ 0.7).
    fn tiny_lm() -> Vec<u8> {
        let mut b = b"SJLM0001".to_vec();
        b.extend(4u32.to_le_bytes());
        b.extend(10u64.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend(0.75f64.to_le_bytes());
        for w in ["<s>", "</s>", "心", "鑫"] {
            b.extend((w.len() as u16).to_le_bytes());
            b.extend(w.as_bytes());
        }
        for u in [0u64, 0, 4, 1] {
            b.extend(u.to_le_bytes());
        }
        b.extend(1u32.to_le_bytes()); // contexts
        b.extend(0u32.to_le_bytes()); // ctx id <s>
        b.extend(4u64.to_le_bytes()); // ctx total
        for o in [0u32, 1] {
            b.extend(o.to_le_bytes());
        }
        b.extend(1u32.to_le_bytes()); // entries
        b.extend(2u32.to_le_bytes()); // next 心
        b.extend(4u32.to_le_bytes()); // count
        b
    }

    /// Types ㄒㄧㄣ (`v u p space`); returns the preedit.
    fn type_xin(e: *mut ShanjieEngine) -> String {
        for c in ['v', 'u', 'p'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        let (rc, preedit, _) = send(e, key(SPACE, '\0'));
        assert!(rc == 0, "typing");
        preedit
    }

    /// Calls set_profile; returns (code, out was NULL, handled, preedit, commit) and frees the output.
    fn profile(e: *mut ShanjieEngine, p: u32) -> (i32, bool, i32, String, String) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_profile(e, p, &mut o) };
        if o.is_null() {
            return (rc, true, 0, String::new(), String::new());
        }
        // SAFETY: test-only read of a live output.
        let r = unsafe {
            let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
            (rc, false, (*o).handled, s((*o).preedit), s((*o).commit))
        };
        unsafe { shanjie_output_free(o) };
        r
    }

    #[test]
    fn child_lm() {
        if !is_child("child_lm") {
            return;
        }
        let dir = tiny_dir("lm", "ㄒㄧㄣ 鑫 -1.0\nㄒㄧㄣ 心 -4.0\nㄒㄧ 希 -2.0\nㄢ 安 -2.0\nㄒㄧ-ㄢ 西安 -1.5\nㄒㄧㄢ 先 -1.2\n".as_bytes());
        let lm_path = dir.join("tiny.sjlm");
        std::fs::write(&lm_path, tiny_lm()).unwrap();
        let classes_path = dir.join("classes.sjc");
        let garbage = dir.join("garbage.sjlm");
        std::fs::write(&garbage, b"SJLM0001 not a model").unwrap();
        let c = |p: &Path| CString::new(p.to_str().unwrap()).unwrap();
        let (lm_c, garbage_c, missing_c) = (c(&lm_path), c(&garbage), c(&dir.join("missing.sjlm")));
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();
        let e = new_engine(&dir, 0);
        let enter = |e| send(e, key(ENTER, '\0')).2;

        // No LM: unigram; set_profile is remembered but changes nothing yet.
        assert!(type_xin(e) == "鑫", "unigram without LM");
        let (rc, null, handled, preedit, commit) = profile(e, 1);
        assert!(rc == 0 && !null && handled == 1 && preedit == "鑫" && commit.is_empty(), "profile without LM");
        assert!(profile(e, 0).0 == 0, "back to chat");
        assert!(enter(e) == "鑫", "commit without LM");

        // load_lm codes 1, 2, 3; each leaves "no LM".
        assert!(unsafe { shanjie_engine_load_lm(ptr::null_mut(), lm_c.as_ptr()) } == 1, "load engine NULL");
        assert!(unsafe { shanjie_engine_load_lm(e, ptr::null()) } == 1, "load path NULL");
        assert!(unsafe { shanjie_engine_load_lm(e, bad_utf8.as_ptr()) } == 2, "load non-UTF-8");
        assert!(unsafe { shanjie_engine_load_lm(e, missing_c.as_ptr()) } == 3, "load missing file");
        assert!(unsafe { shanjie_engine_load_lm(e, garbage_c.as_ptr()) } == 3, "load garbage file");
        // S2k: a directory with the model but no classes.sjc is a failed load, never a silent class-less model.
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without classes.sjc");
        // K 0: classes 1 and 2 are <s> and </s>; the two words have none, so the tiny model's numbers stay as they are.
        let tiny = tiny_lm();
        let (cls, emit) = ([1u16, 2, 0xFFFF, 0xFFFF], [1.0, 1.0, 0.0, 0.0]);
        std::fs::write(&classes_path, crate::lm::test_classes(&tiny, 0, 0.8, &cls, &emit, &[0.1; 9])).unwrap();
        // An engine without data_dir is not reachable through the ABI (only `new` creates engines);
        // the closest cases are overlay-add.tsv, names-add.tsv or demote.tsv vanishing from data_dir after `new`:
        // load_lm reads them again (`stream_capping_word_bits` for the first two, demote.tsv and std-exempt.tsv), so any one fails with code 3.
        std::fs::rename(dir.join("overlay-add.tsv"), dir.join("overlay-add.bak")).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without overlay-add.tsv");
        std::fs::rename(dir.join("overlay-add.bak"), dir.join("overlay-add.tsv")).unwrap();
        std::fs::rename(dir.join("names-add.tsv"), dir.join("names-add.bak")).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without names-add.tsv");
        std::fs::rename(dir.join("names-add.bak"), dir.join("names-add.tsv")).unwrap();
        std::fs::rename(dir.join("demote.tsv"), dir.join("demote.bak")).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without demote.tsv");
        std::fs::rename(dir.join("demote.bak"), dir.join("demote.tsv")).unwrap();
        // docs/spec/decoder.md §2.3: load_lm reads variant-order.tsv again, so a file gone or broken since `new` fails with code 3.
        std::fs::rename(dir.join("variant-order.tsv"), dir.join("variant-order.bak")).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without variant-order.tsv");
        std::fs::write(dir.join("variant-order.tsv"), "ㄅ\t甲\n").unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load with a malformed variant-order.tsv");
        std::fs::remove_file(dir.join("variant-order.tsv")).unwrap();
        std::fs::rename(dir.join("variant-order.bak"), dir.join("variant-order.tsv")).unwrap();
        // docs/spec/decoder.md §5: std-exempt.tsv is required like the others, a malformed one fails the same way, never a silent table without it.
        std::fs::rename(dir.join("std-exempt.tsv"), dir.join("std-exempt.bak")).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load without std-exempt.tsv");
        std::fs::write(dir.join("std-exempt.tsv"), "ㄅㄛ 波 extra\n").unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 3, "load with a malformed std-exempt.tsv");
        std::fs::remove_file(dir.join("std-exempt.tsv")).unwrap();
        std::fs::rename(dir.join("std-exempt.bak"), dir.join("std-exempt.tsv")).unwrap();
        assert!(type_xin(e) == "鑫" && profile(e, 1).3 == "鑫", "failed loads left no LM");
        assert!(profile(e, 0).0 == 0 && enter(e) == "鑫", "still unigram");

        // Success: the display is not recomputed by the load itself; the next change uses the LM.
        assert!(send(e, key(CHAR, 'v')).0 == 0, "typing");
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 0, "load ok");
        for c in ['u', 'p'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        assert!(send(e, key(SPACE, '\0')).1 == "心", "chat with LM (v1.4.0 LAMBDA_CHAT=0.75)");
        let (rc, null, handled, preedit, commit) = profile(e, 1);
        assert!(rc == 0 && !null && handled == 1 && preedit == "心" && commit.is_empty(), "formal snapshot");
        assert!(enter(e) == "心", "formal commit");

        // set_abbreviation with a model: two initials are two units, turning it off drops them; set_candidate_length_cap recomputes the row (docs/spec/prediction.md §3.3, §6, §7).
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_abbreviation(e, 1, &mut o) } == 0 && !o.is_null(), "abbreviation on");
        unsafe { shanjie_output_free(o) };
        for c in ['v', 'u'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing xi");
        }
        let cands_of = |o: *mut ShanjieOutput| -> Vec<String> {
            unsafe {
                let n = (*o).candidate_count as usize;
                (0..n).map(|i| CStr::from_ptr(*(*o).candidates.add(i)).to_str().unwrap().to_string()).collect()
            }
        };
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, 0, &mut o) } == 0 && !o.is_null(), "cap off");
        let row_off = cands_of(o);
        unsafe { shanjie_output_free(o) };
        assert!(row_off.iter().any(|w| w == "西安"), "cap off holds 西安");
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, 1, &mut o) } == 0 && !o.is_null(), "cap on");
        let row_on = cands_of(o);
        unsafe { shanjie_output_free(o) };
        assert!(!row_on.iter().any(|w| w == "西安") && row_on.iter().any(|w| w == "希") && row_on != row_off, "cap on recomputes row without 西安");
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, 2, &mut o) } == 2 && o.is_null(), "cap 2 invalid");
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_candidate_length_cap(e, 0, &mut o) } == 0 && !o.is_null(), "cap off back");
        assert!(cands_of(o) == row_off, "cap off restores row");
        unsafe { shanjie_output_free(o) };
        assert!(send(e, key(ESC, '\0')).0 == 0, "esc xi");
        assert!(send(e, key(CHAR, 'v')).0 == 0, "typing");
        assert!(send(e, key(CHAR, 'q')).1.chars().count() == 2, "two units");
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_abbreviation(e, 0, &mut o) } == 0 && !o.is_null(), "abbreviation off with two units");
        assert!(unsafe { CStr::from_ptr((*o).preedit) }.to_bytes().is_empty(), "off drops the units");
        unsafe { shanjie_output_free(o) };

        // A failed load keeps the loaded model.
        assert!(unsafe { shanjie_engine_load_lm(e, garbage_c.as_ptr()) } == 3, "garbage after success");
        assert!(type_xin(e) == "心", "previous LM kept");

        // set_profile codes 1, 2 (state unchanged).
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_profile(e, 0, ptr::null_mut()) } == 1, "profile out NULL");
        assert!(unsafe { shanjie_engine_set_profile(ptr::null_mut(), 0, &mut o) } == 1 && o.is_null(), "profile engine NULL");
        for p in [2, 7, u32::MAX] {
            let (rc, null, ..) = profile(e, p);
            assert!(rc == 2 && null, "profile out of range");
        }
        assert!(send(e, key(LEFT, '\0')).1 == "心", "invalid profile changed nothing");

        // set_profile code 4 (injected panic): NULL out, composition discarded, LM and profile kept.
        ARMED.with(|a| a.set(true));
        let (rc, null, ..) = profile(e, 1);
        assert!(rc == 4 && null, "panic maps to code 4 with NULL out");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "composition discarded after code 4");
        assert!(type_xin(e) == "心", "LM and formal kept after code 4");

        // reset keeps LM and profile.
        for mode in [0, 1] {
            let mut o = ptr::null_mut();
            assert!(unsafe { shanjie_engine_reset(e, mode, &mut o) } == 0, "reset");
            unsafe { shanjie_output_free(o) };
            assert!(type_xin(e) == "心", "reset keeps LM and profile");
        }
        assert!(profile(e, 0).3 == "心", "chat again");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_lm_and_set_profile_codes() {
        let (ok, out, err) = run_child("child_lm", false);
        assert!(ok, "LM child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    /// docs/spec/decoder.md §1.2 through the C ABI: a trigram table beside the model that is corrupt (flipped magic,
    /// truncated) or a dangling symlink fails `shanjie_engine_load_lm` with 3, for either file (the engine reads both) and with the old
    /// model kept; the same file good loads with 0, and a missing one only turns that profile's table off (0). The model, classes and
    /// the other table are good in every case, so the 3 can only come from the file under test.
    #[test]
    fn load_lm_refuses_a_bad_trigram_table() {
        let (ok, out, err) = run_child("child_lm_tables", false);
        assert!(ok, "LM tables child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[test]
    fn child_lm_tables() {
        if !is_child("child_lm_tables") {
            return;
        }
        let dir = tiny_dir("lmtables", "ㄒㄧㄣ 鑫 -1.0\nㄒㄧㄣ 心 -4.0\n".as_bytes());
        let tiny = tiny_lm();
        std::fs::write(dir.join("tiny.sjlm"), &tiny).unwrap();
        let (cls, emit) = ([1u16, 2, 0xFFFF, 0xFFFF], [1.0, 1.0, 0.0, 0.0]);
        std::fs::write(dir.join("classes.sjc"), crate::lm::test_classes(&tiny, 0, 0.8, &cls, &emit, &[0.1; 9])).unwrap();
        let lm_c = CString::new(dir.join("tiny.sjlm").to_str().unwrap()).unwrap();
        let load = |e| unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) };
        // (<s>, <s>) -> 心 4 of 4: a valid table for the toy model.
        let good = crate::lm::test_tri(&tiny, 0.75, &[((0, 0), 4, &[(2, 4)])]);
        // Windows cannot rewrite or delete a file that is mapped, and a loaded engine maps both tables. So there the engine that must
        // "keep the old model" through a failed load is loaded from this untouched copy; the load that fails still reads `dir`.
        #[cfg(windows)]
        let (spare_dir, spare_c) = {
            let spare = dir.with_file_name(format!("shanjie-ffi-{}-lmtables-spare", std::process::id()));
            std::fs::create_dir_all(&spare).unwrap();
            for (f, bytes) in [("tiny.sjlm", &tiny), ("trigram.sjt3", &good), ("trigram-chat.sjt3", &good)] {
                std::fs::write(spare.join(f), bytes).unwrap();
            }
            std::fs::copy(dir.join("classes.sjc"), spare.join("classes.sjc")).unwrap();
            let c = CString::new(spare.join("tiny.sjlm").to_str().unwrap()).unwrap();
            (spare, c)
        };
        for (name, other, is_formal) in [("trigram-chat.sjt3", "trigram.sjt3", false), ("trigram.sjt3", "trigram-chat.sjt3", true)] {
            let (file, other_file) = (dir.join(name), dir.join(other));
            std::fs::write(&other_file, &good).unwrap();
            std::fs::write(&file, &good).unwrap();
            let e = new_engine(&dir, 0);
            assert!(load(e) == 0, "{name}: both tables good");
            assert!(type_xin(e) == "心", "{name}: model loaded");
            #[cfg(windows)]
            let e = {
                unsafe { shanjie_engine_free(e) };
                let e = new_engine(&dir, 0);
                assert!(unsafe { shanjie_engine_load_lm(e, spare_c.as_ptr()) } == 0, "{name}: the untouched copy loads");
                assert!(type_xin(e) == "心", "{name}: copy loaded");
                e
            };
            let mut flipped = good.clone();
            flipped[0] ^= 1;
            for (what, damage) in [("corrupt magic", 0), ("truncated", 1), #[cfg(unix)] ("dangling symlink", 2)] {
                std::fs::remove_file(&file).ok();
                match damage {
                    0 => std::fs::write(&file, &flipped).unwrap(),
                    1 => std::fs::write(&file, &good[..good.len() - 1]).unwrap(),
                    _ => {
                        #[cfg(unix)]
                        std::os::unix::fs::symlink(dir.join("missing.sjt3"), &file).unwrap();
                    }
                }
                if !is_formal {
                    // Active profile (chat, default 0): load_lm itself fails with code 3 and keeps the previous model.
                    assert!(load(e) == 3, "{name}: {what} must fail the load");
                    assert!(profile(e, 1).3 == "心", "{name}: {what}: the loaded model is kept (formal reads 心, no model reads 鑫)");
                    assert!(profile(e, 0).0 == 0);
                    let fresh = new_engine(&dir, 0);
                    assert!(load(fresh) == 3 && type_xin(fresh) == "鑫" && profile(fresh, 1).3 == "鑫", "{name}: {what}: a fresh engine ends with no LM");
                    unsafe { shanjie_engine_free(fresh) };
                } else {
                    // Inactive profile (formal, 1) under TRIGRAM-SLIM-2A (A0a):
                    // (a) default-chat fresh engine loads cleanly (formal is deferred), then set_profile(1) returns 3
                    //     and keeps chat composition intact without discarding the engine;
                    let fresh = new_engine(&dir, 0);
                    assert!(load(fresh) == 0, "{name}: {what}: deferred formal does not fail chat load_lm");
                    assert!(type_xin(fresh) == "心", "{name}: {what}: chat decodes cleanly");
                    let (rc_f, out_null, _, _, _) = profile(fresh, 1);
                    assert!(rc_f == 3 && out_null, "{name}: {what}: set_profile(1) must return 3 with NULL out");
                    // Composition and chat profile stay intact (engine was NOT discarded).
                    let (rc_back, _, _, pre_back, _) = profile(fresh, 0);
                    assert!(rc_back == 0 && pre_back == "心", "{name}: {what}: composition preserved after code 3");
                    unsafe { shanjie_engine_free(fresh) };
                    // (b) if formal was selected BEFORE load_lm, load_lm itself fails with 3.
                    let formal_first = new_engine(&dir, 0);
                    assert!(profile(formal_first, 1).0 == 0);
                    assert!(load(formal_first) == 3, "{name}: {what}: active formal fails load_lm with 3");
                    unsafe { shanjie_engine_free(formal_first) };
                }
            }
            std::fs::remove_file(&file).unwrap();
            let missing_ok = new_engine(&dir, 0);
            assert!(load(missing_ok) == 0, "{name}: a missing table is only that profile off");
            assert!(profile(missing_ok, 1).0 == 0, "{name}: switching to a profile with missing table succeeds");
            unsafe { shanjie_engine_free(missing_ok) };
            unsafe { shanjie_engine_free(e) };
        }
        #[cfg(windows)]
        std::fs::remove_dir_all(spare_dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// docs/spec/windows-tip.md §2.5: Windows persists learning records in `learning.tsv` across
    /// `shanjie_engine_learning_open` and removes them on `shanjie_engine_learning_clear`.
    #[cfg(windows)]
    #[test]
    fn child_win_learn() {
        if !is_child("child_win_learn") {
            return;
        }
        let dir = tiny_dir("winlearn", "ㄒㄧㄣ 鑫 -1.0\nㄒㄧㄣ 心 -4.0\n".as_bytes());
        let lm_path = dir.join("tiny.sjlm");
        let tiny = tiny_lm();
        std::fs::write(&lm_path, &tiny).unwrap();
        let (cls, emit) = ([1u16, 2, 0xFFFF, 0xFFFF], [1.0, 1.0, 0.0, 0.0]);
        std::fs::write(dir.join("classes.sjc"), crate::lm::test_classes(&tiny, 0, 0.8, &cls, &emit, &[0.1; 9])).unwrap();
        let lm_c = CString::new(lm_path.to_str().unwrap()).unwrap();
        let learn_dir = dir.join("learning");
        let learn_c = CString::new(learn_dir.to_str().unwrap()).unwrap();
        let left_c = CString::new("你好").unwrap();

        let e = new_engine(&dir, 0);
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 0);
        assert!(unsafe { shanjie_engine_learning_open(e, ptr::null()) } == 1, "NULL dir is 1");
        assert!(unsafe { shanjie_engine_learning_clear(e) } == 3, "no store yet");
        assert!(unsafe { shanjie_engine_learning_open(e, learn_c.as_ptr()) } == 0, "learning_open succeeds on Windows");
        assert!(learn_dir.is_dir(), "learning directory created");
        assert!(unsafe { shanjie_engine_set_learning(e, 1) } == 0);
        assert!(unsafe { shanjie_engine_set_left_context(e, left_c.as_ptr()) } == 0);
        // Baseline top-1 under tiny_lm (chat profile, LAMBDA_CHAT=0.75) is 心; re-pick 鑫 and commit so it persists.
        assert!(type_xin(e) == "心", "baseline under tiny_lm chat profile is 心");
        let mut o = ptr::null_mut();
        assert!(unsafe { shanjie_engine_key(e, key(SPACE, '\0'), &mut o) } == 0 && !o.is_null());
        let cands = read_out(o).0;
        unsafe { shanjie_output_free(o) };
        let alt_idx = cands.iter().position(|w| w == "鑫").expect("鑫 in candidates") as u32;
        o = ptr::null_mut();
        assert!(unsafe { shanjie_engine_pick(e, alt_idx, &mut o) } == 0 && !o.is_null());
        unsafe { shanjie_output_free(o) };
        assert!(send(e, key(ENTER, '\0')).2 == "鑫");
        let mut flags = 99u32;
        assert!(unsafe { shanjie_engine_learning_status(e, &mut flags) } == 0 && flags == 0);
        assert!(learn_dir.join(crate::learn_store::FILE).is_file(), "learning.tsv written");
        unsafe { shanjie_engine_free(e) };

        // Fresh engine reloads the persisted record from disk, then clears it.
        let e2 = new_engine(&dir, 0);
        assert!(unsafe { shanjie_engine_load_lm(e2, lm_c.as_ptr()) } == 0);
        assert!(unsafe { shanjie_engine_learning_open(e2, learn_c.as_ptr()) } == 0);
        assert!(unsafe { shanjie_engine_set_left_context(e2, left_c.as_ptr()) } == 0);
        assert!(type_xin(e2) == "鑫", "persisted pick survives reopen");
        assert!(unsafe { shanjie_engine_learning_clear(e2) } == 0);
        assert!(!learn_dir.join(crate::learn_store::FILE).exists(), "clear deleted learning.tsv");
        flags = 99u32;
        assert!(unsafe { shanjie_engine_learning_status(e2, &mut flags) } == 0 && flags == 0);
        unsafe { shanjie_engine_free(e2) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn learning_open_persists_and_clears_on_windows() {
        let (ok, out, _) = run_child("child_win_learn", false);
        assert!(ok, "win_learn child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
    }

    // ---- the words of the user (docs/spec/user-words.md) ----

    const USER_LEX: &str = "ㄩㄝˋ 月 -1.0\nㄒㄧㄣ 心 -1.0\n";
    const READING: &CStr = c"ㄩㄝˋ ㄒㄧㄣ";

    /// (the data directory, the one of the file, an engine that opened it and may learn)
    fn user_words(tag: &str, file: Option<&str>) -> (PathBuf, PathBuf, *mut ShanjieEngine) {
        let dir = tiny_dir(tag, USER_LEX.as_bytes());
        let store = dir.join("store");
        let _ = std::fs::remove_dir_all(&store);
        if let Some(text) = file {
            std::fs::create_dir_all(&store).unwrap();
            std::fs::write(store.join(crate::user_store::FILE), text).unwrap();
        }
        let e = new_engine(&dir, 0);
        assert_eq!(unsafe { shanjie_engine_set_learning(e, 1) }, 0);
        (dir, store, e)
    }
    fn open_user_words(e: *mut ShanjieEngine, store: &Path) -> i32 {
        let c = CString::new(store.to_str().unwrap()).unwrap();
        unsafe { shanjie_engine_user_words_open(e, c.as_ptr()) }
    }
    fn add_word(e: *mut ShanjieEngine, word: &CStr) -> i32 {
        unsafe { shanjie_engine_user_word_add(e, READING.as_ptr(), word.as_ptr()) }
    }
    fn remove_word(e: *mut ShanjieEngine, word: &CStr) -> i32 {
        unsafe { shanjie_engine_user_word_remove(e, READING.as_ptr(), word.as_ptr()) }
    }
    /// A page as the caller sees it: (version, [state, reason, total, unreadable, has_corrupt], (reading, word, flags) of each).
    type Page = (u64, [u32; 5], Vec<(String, String, u32)>);
    fn page(e: *mut ShanjieEngine, offset: u32, limit: u32) -> Page {
        let mut p = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_user_words_list(e, offset, limit, &mut p) }, SHANJIE_OK);
        // SAFETY: test-only read of a live list.
        unsafe {
            let w = &*p;
            assert_eq!(w.items.is_null(), w.count == 0);
            let text = |s| CStr::from_ptr(s).to_str().unwrap().to_string();
            let items = (0..w.count as usize).map(|i| &*w.items.add(i)).map(|x| (text(x.reading), text(x.word), x.flags)).collect();
            let r = (w.version, [w.state, w.reason, w.total, w.unreadable, w.has_corrupt], items);
            shanjie_user_words_free(p);
            r
        }
    }

    /// Every code, and which one comes first.
    #[test]
    fn child_user_word_codes() {
        if !is_child("child_user_word_codes") {
            return;
        }
        let (dir, store, e) = user_words("userwords", None);
        let (bad, not) = (c"\xff", READING.as_ptr());
        unsafe {
            let mut out = ptr::null_mut();
            assert_eq!(shanjie_engine_user_words_open(ptr::null_mut(), not), SHANJIE_ERR_NULL);
            assert_eq!(shanjie_engine_user_words_open(e, ptr::null()), SHANJIE_ERR_NULL);
            assert_eq!(shanjie_engine_user_words_open(e, bad.as_ptr()), SHANJIE_ERR_INVALID);
            assert_eq!(shanjie_engine_user_words_list(ptr::null_mut(), 0, 1, &mut out), SHANJIE_ERR_NULL);
            assert_eq!(shanjie_engine_user_words_list(e, 0, 1, ptr::null_mut()), SHANJIE_ERR_NULL);
            assert_eq!(shanjie_engine_user_words_discard(ptr::null_mut(), 0, 1), SHANJIE_ERR_NULL);
            assert_eq!(shanjie_engine_user_words_clear(ptr::null_mut()), SHANJIE_ERR_NULL);
            shanjie_user_words_free(ptr::null_mut());
            for f in [shanjie_engine_user_word_add, shanjie_engine_user_word_remove] {
                assert_eq!(f(ptr::null_mut(), not, not), SHANJIE_ERR_NULL);
                assert_eq!(f(e, ptr::null(), not), SHANJIE_ERR_NULL);
                assert_eq!(f(e, not, ptr::null()), SHANJIE_ERR_NULL);
                assert_eq!(f(e, bad.as_ptr(), not), SHANJIE_ERR_INVALID);
                assert_eq!(f(e, not, bad.as_ptr()), SHANJIE_ERR_INVALID);
            }
            // Not open.
            assert_eq!(page(e, 0, 1), (0, [0; 5], Vec::new()));
            assert_eq!((add_word(e, c"閱心"), remove_word(e, c"閱心")), (SHANJIE_UNAVAILABLE, SHANJIE_UNAVAILABLE));
            assert_eq!((shanjie_engine_user_words_discard(e, 0, 1), shanjie_engine_user_words_clear(e)), (SHANJIE_UNAVAILABLE, SHANJIE_UNAVAILABLE));
            // Where nothing may be learned the answer is always the same.
            assert_eq!(shanjie_engine_set_learning(e, 0), SHANJIE_OK);
            assert_eq!(add_word(e, c"閱心"), SHANJIE_NO_CHANGE);
            assert_eq!(open_user_words(e, &store), SHANJIE_OK);
            assert_eq!((add_word(e, c"閱心"), add_word(e, c"x")), (SHANJIE_NO_CHANGE, SHANJIE_NO_CHANGE));
            assert_eq!(shanjie_engine_set_learning(e, 1), SHANJIE_OK);

            assert_eq!((add_word(e, c"x"), remove_word(e, c"x")), (SHANJIE_ERR_INVALID, SHANJIE_ERR_INVALID));
            assert_eq!((add_word(e, c"閱心"), add_word(e, c"閱心")), (SHANJIE_OK, SHANJIE_OK));
            assert_eq!(page(e, 0, 9).2, [("ㄩㄝˋ ㄒㄧㄣ".to_string(), "閱心".to_string(), 0)]);
            let version = page(e, 0, 1).0;
            for what in [0, 4, u32::MAX] {
                assert_eq!(shanjie_engine_user_words_discard(e, version, what), SHANJIE_ERR_INVALID);
            }
            assert_eq!(shanjie_engine_user_words_discard(e, version + 1, 1), SHANJIE_STALE);
            // The place of the temporary file is taken.
            std::fs::create_dir(store.join(crate::user_store::TMP)).unwrap();
            assert_eq!((add_word(e, c"悅心"), remove_word(e, c"閱心")), (SHANJIE_ERR_LOAD, SHANJIE_ERR_LOAD));
            assert_eq!(page(e, 0, 1).2[0].2, 1, "its removal is not finished");
            std::fs::remove_dir(store.join(crate::user_store::TMP)).unwrap();
            assert_eq!((remove_word(e, c"閱心"), remove_word(e, c"閱心")), (SHANJIE_OK, SHANJIE_OK));
            assert_eq!(shanjie_engine_user_words_clear(e), SHANJIE_OK);
            shanjie_engine_free(e);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The newest first, in parts, and what the caller is told when the file is not as it should be.
    #[test]
    fn child_user_word_pages() {
        if !is_child("child_user_word_pages") {
            return;
        }
        use crate::user_words::{HEADER, MAX_WORDS};
        let word = |i: usize| format!("{}{}", char::from_u32(0x4E00 + i as u32 / 100).unwrap(), char::from_u32(0x5000 + i as u32 % 100).unwrap());
        let lines: String = (0..MAX_WORDS).map(|i| format!("ㄩㄝˋ ㄒㄧㄣ\t{}\n", word(i))).collect();
        let (dir, store, e) = user_words("userpages", Some(&format!("{HEADER}\n{lines}kept\n")));
        assert_eq!(open_user_words(e, &store), SHANJIE_OK);
        let total = MAX_WORDS as u32;
        let words = |offset, limit| page(e, offset, limit).2.into_iter().map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(page(e, 0, 1).1, [1, 0, total, 1, 0]);
        assert_eq!(words(0, 256), (0..256).map(|i| word(MAX_WORDS - 1 - i)).collect::<Vec<_>>());
        assert_eq!(words(total - 2, 256), [word(1), word(0)]);
        assert_eq!(page(e, u32::MAX, 256), (page(e, 0, 1).0, [1, 0, total, 1, 0], Vec::new()));
        for limit in [0, 257, u32::MAX] {
            let mut p = ptr::NonNull::dangling().as_ptr();
            assert_eq!(unsafe { shanjie_engine_user_words_list(e, 0, limit, &mut p) }, SHANJIE_ERR_INVALID);
            assert!(p.is_null());
        }
        assert_eq!(add_word(e, c"月心"), SHANJIE_FULL);
        assert_eq!(unsafe { shanjie_engine_user_words_discard(e, page(e, 0, 1).0, 1) }, SHANJIE_OK);
        assert_eq!(page(e, 0, 1).1, [1, 0, total, 0, 0]);

        // It breaks while it is in use: the words are still used and shown, and nothing can be changed.
        std::fs::write(store.join(crate::user_store::FILE), "broken").unwrap();
        assert_eq!(remove_word(e, &CString::new(word(7)).unwrap()), SHANJIE_UNAVAILABLE);
        assert_eq!(page(e, 0, 1).1, [2, 6, total, 0, 0]);
        // Opened again: set aside, and the next one stays.
        assert_eq!(open_user_words(e, &store), SHANJIE_OK);
        assert_eq!(page(e, 0, 1).1, [1, 0, 0, 0, 1]);
        for (text, reason) in [("broken again", 4), ("#shanjie-userwords v2\n", 3)] {
            std::fs::write(store.join(crate::user_store::FILE), text).unwrap();
            assert_eq!(open_user_words(e, &store), SHANJIE_UNAVAILABLE);
            assert_eq!(page(e, 0, 1).1, [2, reason, 0, 0, 1]);
        }
        // The file has a second name.
        std::fs::hard_link(store.join(crate::user_store::FILE), store.join("second")).unwrap();
        assert_eq!(open_user_words(e, &store), SHANJIE_UNAVAILABLE);
        assert_eq!(page(e, 0, 1).1, [2, 1, 0, 0, 1]);
        // The directory cannot be one.
        let second = store.join("second");
        assert_eq!(open_user_words(e, &second), SHANJIE_UNAVAILABLE);
        assert_eq!(page(e, 0, 1).1, [2, 5, 0, 0, 0]);
        // Trying again tells what is there now, and once the directory is one it is used.
        // SAFETY: `e` is a live handle, used by this thread alone, and `again` is not called once it is freed.
        let (shown, again) = (page(e, 0, 1).0, |v| unsafe { shanjie_engine_user_words_discard(e, v, 1) });
        assert_eq!((again(shown), page(e, 0, 1).0), (SHANJIE_UNAVAILABLE, shown));
        std::fs::remove_file(&second).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(second.join(crate::user_store::FILE), format!("{HEADER}\n{lines}")).unwrap();
        assert_eq!(page(e, 0, 1).1, [2, 5, 0, 0, 0]);
        assert_eq!(again(shown), SHANJIE_STALE);
        assert_eq!(page(e, 0, 1).1, [1, 0, total, 0, 0]);
        assert_ne!(page(e, 0, 1).0, shown);
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Every reason, also the one no test can bring about without a second account.
    #[test]
    fn why_the_words_are_not_available() {
        let reasons = [None, Some(Why::Link), Some(Why::Owner), Some(Why::Newer), Some(Why::CorruptKept), Some(Why::Io), Some(Why::Broken)];
        for (n, why) in reasons.into_iter().enumerate() {
            let p = user_words_to_c(UserWordsPage { open: true, why, version: 1, total: 0, unreadable: 0, has_corrupt: false, items: Vec::new() }).unwrap();
            // SAFETY: test-only read of a live list, freed once.
            let seen = unsafe { ((*p).state, (*p).reason) };
            unsafe { shanjie_user_words_free(p) };
            assert_eq!(seen, (if n == 0 { 1 } else { 2 }, n as u32));
        }
    }

    #[test]
    fn child_user_words_are_wiped() {
        if !is_child("child_user_words_are_wiped") {
            return;
        }
        let (dir, store, e) = user_words("userwipe", None);
        assert_eq!(open_user_words(e, &store), SHANJIE_OK);
        assert_eq!((add_word(e, c"閱心"), add_word(e, c"悅心")), (SHANJIE_OK, SHANJIE_OK));
        assert_eq!(page(e, 0, 9).2.len(), 2);
        // The page of the caller, each string with its NUL, and what the core made it from.
        let size = "ㄩㄝˋ ㄒㄧㄣ".len() + "閱心".len();
        assert_eq!(FREED.take(), vec![0; 2 * (size + 2) + 2 * size]);
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn user_words_through_the_c_abi() {
        for child in ["child_user_word_codes", "child_user_word_pages", "child_user_words_are_wiped"] {
            let (ok, out, err) = run_child(child, true);
            assert!(ok && out.contains("1 passed"), "{child}: {err}");
        }
    }

    /// Digits (docs/spec/english-mixed.md §13.1) through the C ABI: a data directory with a tiny `digits.tsv`, the tiny model, `set_english(1)`:
    /// 2 0 2 6 Enter commits "2026"; with `set_english(0)` the same keys are the old Zhuyin keys.
    #[test]
    fn child_digits() {
        if !is_child("child_digits") {
            return;
        }
        let dir = tiny_dir("digits", "ㄒㄧㄣ 鑫 -1.0\n".as_bytes());
        let mut table = String::from("T\t1000\nN\t100\nS\t10\nD\t<s>\t5\t100\n");
        for k in 1..=9 {
            table += &format!("L\t{k}\t10\n");
        }
        table += "L\t10+\t10\n";
        for c in "0123456789./-".chars() {
            table += &format!("C\t{c}\t10\n");
        }
        std::fs::write(dir.join("digits.tsv"), table).unwrap();
        let lm_path = dir.join("tiny.sjlm");
        let tiny = tiny_lm();
        std::fs::write(&lm_path, &tiny).unwrap();
        let (cls, emit) = ([1u16, 2, 0xFFFF, 0xFFFF], [1.0, 1.0, 0.0, 0.0]);
        std::fs::write(dir.join("classes.sjc"), crate::lm::test_classes(&tiny, 0, 0.8, &cls, &emit, &[0.1; 9])).unwrap();
        let e = new_engine(&dir, 0);
        let c = CString::new(lm_path.to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, c.as_ptr()) } == 0, "load_lm");
        let keys = |e, s: &str| s.chars().map(|ch| send(e, key(CHAR, ch))).last().unwrap();
        assert!(set_english(e, 1) == 0);
        // set_digit_reorder_zhuyin_first: NULL / out-of-range / 0 / 1 return codes.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "b1 engine NULL");
        assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(e, 1, ptr::null_mut()) } == 1, "b1 out NULL");
        for v in [2, u32::MAX] {
            let mut o: *mut ShanjieOutput = sentinel();
            assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(e, v, &mut o) } == 2 && o.is_null(), "b1 out of range");
        }
        for v in [1, 0] {
            let mut o: *mut ShanjieOutput = sentinel();
            assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(e, v, &mut o) } == 0 && !o.is_null());
            assert!(unsafe { (*o).handled } == 1);
            unsafe { shanjie_output_free(o) };
        }
        keys(e, "2026");
        let (rc, _, commit) = send(e, key(ENTER, '\0'));
        assert!(rc == 0 && commit == "2026", "set_english(1): 2026 Enter commits the digits");
        assert!(set_english(e, 0) == 0);
        let (rc, preedit, _) = send(e, key(CHAR, '2'));
        assert!(rc == 0 && preedit == "ㄉ", "set_english(0): the old Zhuyin key");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn digits_through_the_c_abi() {
        let (ok, out, err) = run_child("child_digits", false);
        assert!(ok, "digits child failed: {out} {err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
        assert!(!out.contains("2026") && !err.contains("2026"), "the keys leaked");
    }

    // ---- zhen-mixed: set_english (docs/spec/english-mixed.md §12) ----

    /// set_english; returns the code and frees the output.
    fn set_english(e: *mut ShanjieEngine, on: u32) -> i32 {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_english(e, on, &mut o) };
        if rc == 0 {
            unsafe { shanjie_output_free(o) };
        } else {
            assert!(o.is_null(), "*out NULL on a non-zero code");
        }
        rc
    }

    /// set_english_overwrite; returns the code and frees the output.
    fn set_overwrite(e: *mut ShanjieEngine, on: u32) -> i32 {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_english_overwrite(e, on, &mut o) };
        if rc == 0 {
            unsafe { shanjie_output_free(o) };
        } else {
            assert!(o.is_null(), "*out NULL on a non-zero code");
        }
        rc
    }

    /// set_english_key_order; returns the code and frees the output.
    fn set_key_order(e: *mut ShanjieEngine, on: u32) -> i32 {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_english_key_order(e, on, &mut o) };
        if rc == 0 {
            unsafe { shanjie_output_free(o) };
        } else {
            assert!(o.is_null(), "*out NULL on a non-zero code");
        }
        rc
    }

    /// set_english_reversal_guard; returns the code and frees the output.
    fn set_reversal_guard(e: *mut ShanjieEngine, on: u32) -> i32 {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_english_reversal_guard(e, on, &mut o) };
        if rc == 0 {
            unsafe { shanjie_output_free(o) };
        } else {
            assert!(o.is_null(), "*out NULL on a non-zero code");
        }
        rc
    }

    /// Types `keys` (Space for `_`); the last output's (candidates, commit, preedit), freed.
    fn type_out(e: *mut ShanjieEngine, keys: &str) -> (Vec<String>, String, String) {
        let mut last = (Vec::new(), String::new(), String::new());
        for c in keys.chars() {
            let mut o = ptr::null_mut();
            let k = if c == '_' { key(SPACE, '\0') } else { key(CHAR, c) };
            assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 0, "typing");
            // SAFETY: test-only read of a live output.
            last = unsafe {
                let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
                let n = (*o).candidate_count as usize;
                let cands = (0..n).map(|i| s(*(*o).candidates.add(i))).collect();
                (cands, s((*o).commit), s((*o).preedit))
            };
            unsafe { shanjie_output_free(o) };
        }
        last
    }

    #[test]
    fn child_english() {
        if !is_child("child_english") {
            return;
        }
        let dir = tiny_dir("english", "ㄒㄧㄣ 鑫 -1.0\nㄋㄠ 鬧 -1.0\n".as_bytes());
        let e = new_engine(&dir, 0);
        // set_english codes, like set_abbreviation.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_english_raw_preedit(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null());
        assert!(unsafe { shanjie_engine_set_english_raw_preedit(e, 1, ptr::null_mut()) } == 1);
        assert!(set_english(e, 1) == 0);
        assert!(unsafe { shanjie_engine_set_english_raw_preedit(e, 1, &mut o) } == 0 && !o.is_null());
        unsafe { shanjie_output_free(o) };
        assert!(type_out(e, "v").2 == "v");
        let (mut start, mut len) = (42, 42);
        assert!(unsafe { shanjie_engine_unfinished_span(e, &mut start, &mut len) } == 0 && (start, len) == (0, 1));
        assert!(unsafe { shanjie_engine_unfinished_span(ptr::null(), &mut start, &mut len) } == 1 && (start, len) == (0, 0));
        len = 42;
        assert!(unsafe { shanjie_engine_unfinished_span(e, ptr::null_mut(), &mut len) } == 1 && len == 0);
        start = 42;
        assert!(unsafe { shanjie_engine_unfinished_span(e, &mut start, ptr::null_mut()) } == 1 && start == 0);
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_english_raw_preedit(e, v, &mut o) } == 2 && o.is_null());
        }
        // set_english_lower_first: the same codes; an invalid value changes nothing (what the letters do is core/tests/engine_english_lower_first.rs's).
        assert!(unsafe { shanjie_engine_set_english_lower_first(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null());
        assert!(unsafe { shanjie_engine_set_english_lower_first(e, 1, ptr::null_mut()) } == 1);
        assert!(unsafe { shanjie_engine_set_english_lower_first(e, 1, &mut o) } == 0 && !o.is_null());
        assert!(unsafe { CStr::from_ptr((*o).preedit).to_bytes() } == b"v", "the snapshot is the output before the call");
        unsafe { shanjie_output_free(o) };
        for v in [2, u32::MAX] {
            o = sentinel();
            assert!(unsafe { shanjie_engine_set_english_lower_first(e, v, &mut o) } == 2 && o.is_null());
        }
        let shifted = ShanjieKey { kind: 1, ch: 'b' as u32, modifiers: 1 };
        assert!(unsafe { shanjie_engine_key(e, shifted, &mut o) } == 0);
        assert!(unsafe { CStr::from_ptr((*o).preedit).to_bytes() } == b"vb", "still on after the invalid values");
        unsafe { shanjie_output_free(o) };
        assert!(unsafe { shanjie_engine_set_english_lower_first(e, 0, &mut o) } == 0);
        unsafe { shanjie_output_free(o) };
        assert!(unsafe { shanjie_engine_reset(e, 1, &mut o) } == 0);
        unsafe { shanjie_output_free(o) };
        assert!(type_out(e, "v").2 == "v");
        assert!(unsafe { shanjie_engine_set_english_raw_preedit(e, 0, &mut o) } == 0);
        assert!(unsafe { CStr::from_ptr((*o).preedit).to_bytes() } == "ㄒ".as_bytes(), "invalid settings did not change the syllable");
        unsafe { shanjie_output_free(o) };
        assert!(unsafe { shanjie_engine_reset(e, 1, &mut o) } == 0);
        unsafe { shanjie_output_free(o) };
        o = sentinel();
        assert!(unsafe { shanjie_engine_set_english(e, 1, ptr::null_mut()) } == 1, "set_english out NULL");
        assert!(unsafe { shanjie_engine_set_english(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_english engine NULL");
        for v in [2, u32::MAX] {
            assert!(set_english(e, v) == 2, "set_english out of range");
        }
        // `rust` reverts and no window opens.
        assert!(set_english(e, 1) == 0);
        let (cands, _, preedit) = type_out(e, "rust_");
        assert!(cands.is_empty() && preedit == "rust", "no window");
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // set_english_overwrite (docs/spec/english-mixed.md §11): the codes of set_english.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_english_overwrite(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "overwrite engine NULL");
        assert!(unsafe { shanjie_engine_set_english_overwrite(e, 1, ptr::null_mut()) } == 1, "overwrite out NULL");
        for v in [2, u32::MAX] {
            assert!(set_overwrite(e, v) == 2, "overwrite out of range");
        }
        // Through the C ABI, on by default: `o k` reverts to the raw keys (and may list passive English completions while
        // the letters-only run is open), Space makes the one English token; nothing is committed (docs/spec/english-mixed.md §13.1).
        let (cands, commit, preedit) = type_out(e, "ok");
        assert!(
            cands.iter().all(|w| w.is_ascii() && w.to_ascii_lowercase().starts_with("ok") && w.len() > 2)
                && commit.is_empty()
                && preedit == "ok",
            "the raw keys are the preedit with passive English completions: {cands:?}"
        );
        let (cands, commit, preedit) = type_out(e, "_");
        assert!(cands.is_empty() && commit.is_empty() && preedit == "ok", "the token stays in the composition");
        let (_, preedit, commit) = send(e, key(ENTER, '\0'));
        assert!(preedit.is_empty() && commit == "ok", "Enter sends it");
        let (cands, commit, preedit) = type_out(e, "gta6_");
        assert!(cands.is_empty() && commit.is_empty() && preedit == "gta6", "letters and a digit in one token");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        // Off: a fourth key over the same column replaces, as it always did; on again, it reverts.
        assert!(set_overwrite(e, 0) == 0);
        let (_, _, preedit) = type_out(e, "vupp");
        assert!(preedit == "ㄒㄧㄣ", "off: the key replaces");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(set_overwrite(e, 1) == 0);
        let (_, _, preedit) = type_out(e, "vupp");
        assert!(preedit == "vupp", "on: the raw keys");
        // Esc right after a revert brings the Zhuyin back; the second one clears it (docs/spec/english-mixed.md §4.2, §4.3, §4.5).
        assert!(send(e, key(ESC, '\0')).1 == "ㄒㄧㄣ");
        assert!(send(e, key(ESC, '\0')).1.is_empty());
        // set_english_reversal_guard (docs/spec/english-mixed.md §1.1, §3.2): the codes of set_english_key_order, then the switch through the C ABI.
        // On (the default) `l s` Space is the Chinese ㄋㄠ although the key-order switch is on; off, it is the English token `ls`.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_english_reversal_guard(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "guard engine NULL");
        assert!(unsafe { shanjie_engine_set_english_reversal_guard(e, 1, ptr::null_mut()) } == 1, "guard out NULL");
        for v in [2, u32::MAX] {
            assert!(set_reversal_guard(e, v) == 2, "guard out of range");
        }
        let (_, _, preedit) = type_out(e, "ls_");
        assert!(preedit != "ls" && !preedit.is_empty(), "guard on by default: Chinese, {preedit}");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(set_reversal_guard(e, 0) == 0);
        let (_, _, preedit) = type_out(e, "ls_");
        assert!(preedit == "ls", "guard off: the English token");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        // set_english_auto (docs/spec/english-mixed.md §16.7): the same codes; no table is loaded here, so the switch changes no key.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_english_auto(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "auto engine NULL");
        assert!(unsafe { shanjie_engine_set_english_auto(e, 1, ptr::null_mut()) } == 1, "auto out NULL");
        for v in [2, u32::MAX, 0, 1] {
            let mut o: *mut ShanjieOutput = sentinel();
            let rc = unsafe { shanjie_engine_set_english_auto(e, v, &mut o) };
            assert!(rc == if v > 1 { 2 } else { 0 } && o.is_null() == (v > 1), "auto codes");
            if rc == 0 {
                assert!(unsafe { (*o).handled } == 1);
                unsafe { shanjie_output_free(o) };
            }
        }
        // set_digit_reorder_zhuyin_first (docs/spec/english-mixed.md §1.1, §7.3, §12): default 0, same codes.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "zhuyin_first engine NULL");
        assert!(unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(e, 1, ptr::null_mut()) } == 1, "zhuyin_first out NULL");
        for v in [2, u32::MAX, 1, 0] {
            let mut o: *mut ShanjieOutput = sentinel();
            let rc = unsafe { shanjie_engine_set_digit_reorder_zhuyin_first(e, v, &mut o) };
            assert!(rc == if v > 1 { 2 } else { 0 } && o.is_null() == (v > 1), "zhuyin_first codes");
            if rc == 0 {
                assert!(unsafe { (*o).handled } == 1);
                unsafe { shanjie_output_free(o) };
            }
        }
        // The key-order cases below are trigger (b) itself, so the guard stays off for them.
        // set_english_key_order (docs/spec/english-mixed.md §11): the codes of set_english_overwrite, then the switch through the C ABI. On
        // (the default), `p v` is out of column order and reverts; off, the symbol goes into its column.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_english_key_order(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "key order engine NULL");
        assert!(unsafe { shanjie_engine_set_english_key_order(e, 1, ptr::null_mut()) } == 1, "key order out NULL");
        for v in [2, u32::MAX] {
            assert!(set_key_order(e, v) == 2, "key order out of range");
        }
        let (_, _, preedit) = type_out(e, "pv");
        assert!(preedit == "pv", "key order on by default");
        assert!(send(e, key(ESC, '\0')).1 == "ㄒㄣ");
        assert!(send(e, key(ESC, '\0')).1.is_empty());
        assert!(set_key_order(e, 0) == 0);
        let (_, _, preedit) = type_out(e, "pv");
        assert!(preedit == "ㄒㄣ", "key order off: today");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        assert!(set_key_order(e, 1) == 0);
        // The last two fields (docs/spec/english-mixed.md §4.6): an open English run, in UTF-16 units of `preedit`; 0 and 0 otherwise.
        let fields = |k: ShanjieKey| {
            let mut o = ptr::null_mut();
            assert!(unsafe { shanjie_engine_key(e, k, &mut o) } == 0, "typing");
            // SAFETY: test-only read of a live output.
            let r = unsafe { (CStr::from_ptr((*o).preedit).to_str().unwrap().to_string(), (*o).english_run_utf16_start, (*o).english_run_utf16_len) };
            unsafe { shanjie_output_free(o) };
            r
        };
        type_out(e, "vup_"); // ㄒㄧㄣ with tone 1: one Chinese character in front
        let r = fields(ShanjieKey { kind: CHAR, ch: 'w' as u32, modifiers: 1 });
        assert!(r.0.chars().count() == 2 && r.1 == 1 && r.2 == 1, "the run `W` after the character: {r:?}");
        let r = fields(key(CHAR, 'i'));
        assert!(r.1 == 1 && r.2 == 2, "{r:?}");
        let r = fields(key(SPACE, '\0'));
        assert!(r.1 == 0 && r.2 == 0, "the run ended: 0 and 0, {r:?}");
        assert!(send(e, key(ESC, '\0')).0 == 0);
        // set_ascii (docs/spec/keys-and-composition.md §9.3): the codes of set_english, then the state through the C ABI.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_ascii(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "ascii engine NULL");
        assert!(unsafe { shanjie_engine_set_ascii(e, 1, ptr::null_mut()) } == 1, "ascii out NULL");
        for v in [2, u32::MAX] {
            let mut o: *mut ShanjieOutput = sentinel();
            assert!(unsafe { shanjie_engine_set_ascii(e, v, &mut o) } == 2 && o.is_null(), "ascii out of range");
        }
        // ㄏ then ASCII: the snapshot is the run `c` (bold range), the next `1` is a character, Enter sends them.
        type_out(e, "c");
        let mut o = ptr::null_mut();
        assert!(unsafe { shanjie_engine_set_ascii(e, 1, &mut o) } == 0);
        // SAFETY: test-only read of a live output.
        let r = unsafe { (CStr::from_ptr((*o).preedit).to_str().unwrap().to_string(), (*o).handled, (*o).english_run_utf16_start, (*o).english_run_utf16_len) };
        unsafe { shanjie_output_free(o) };
        assert!(r == ("c".to_string(), 1, 0, 1), "{r:?}");
        let r = fields(key(CHAR, '1'));
        assert!(r.0 == "c1" && r.1 == 0 && r.2 == 2, "{r:?}");
        assert!(send(e, key(ENTER, '\0')).2 == "c1");
        let mut o = ptr::null_mut();
        assert!(unsafe { shanjie_engine_set_ascii(e, 0, &mut o) } == 0);
        unsafe { shanjie_output_free(o) };
        // Off: the same keys no longer revert.
        assert!(set_english(e, 0) == 0);
        let (_, _, preedit) = type_out(e, "ok");
        assert!(preedit == "ㄜ", "off");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn english_codes_through_the_c_abi() {
        let (ok, out, err) = run_child("child_english", false);
        assert!(ok, "english child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
        let all = format!("{out}{err}");
        assert!(!all.contains("shanjie-ffi-") && !all.contains("rust") && !all.contains("google"), "a path or a word leaked");
    }

    // ---- fuzzy input: set_fuzzy (docs/spec/decoder.md §6.2) ----

    /// Calls set_fuzzy; returns (code, out was NULL, handled, preedit, commit) and frees the output.
    fn fuzzy(e: *mut ShanjieEngine, flags: u32) -> (i32, bool, i32, String, String) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_fuzzy(e, flags, &mut o) };
        if o.is_null() {
            return (rc, true, 0, String::new(), String::new());
        }
        // SAFETY: test-only read of a live output.
        let r = unsafe {
            let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
            (rc, false, (*o).handled, s((*o).preedit), s((*o).commit))
        };
        unsafe { shanjie_output_free(o) };
        r
    }

    #[test]
    fn child_fuzzy() {
        if !is_child("child_fuzzy") {
            return;
        }
        // 星 (ㄒㄧㄥ) beside 鑫 and 心 (ㄒㄧㄣ); the toy model likes 鑫 (see `tiny_lm`), and 星 is scored low enough that 鑫 beats it with the pair on even after
        // the sound penalty (`fuzzy::DELTA_SOUND`, 2.5).
        let dir = tiny_dir("fuzzy", "ㄒㄧㄣ 鑫 -1.0\nㄒㄧㄣ 心 -4.0\nㄒㄧㄥ 星 -6.0\n".as_bytes());
        let lm_path = dir.join("tiny.sjlm");
        std::fs::write(&lm_path, tiny_lm()).unwrap();
        let tiny = tiny_lm();
        let (cls, emit) = ([1u16, 2, 0xFFFF, 0xFFFF], [1.0, 1.0, 0.0, 0.0]);
        std::fs::write(dir.join("classes.sjc"), crate::lm::test_classes(&tiny, 0, 0.8, &cls, &emit, &[0.1; 9])).unwrap();
        let lm_c = CString::new(lm_path.to_str().unwrap()).unwrap();
        let e = new_engine(&dir, 0);
        assert!(unsafe { shanjie_engine_load_lm(e, lm_c.as_ptr()) } == 0, "load ok");

        // NULLs are 1 (and *out is NULL for a NULL engine).
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_fuzzy(e, 1, ptr::null_mut()) } == 1, "out NULL");
        assert!(unsafe { shanjie_engine_set_fuzzy(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "engine NULL");

        // Types ㄒㄧㄥ (`v u /`): the toy model's exact answer is 星.
        for c in ['v', 'u', '/'] {
            assert!(send(e, key(CHAR, c)).0 == 0, "typing");
        }
        let shown = send(e, key(SPACE, '\0')).1;
        assert!(shown == "星", "exact reading, got {shown}");

        // Any bit above bit 5 is 2 with a NULL out and the state unchanged: 0b100_0001 must not turn bit 0 on.
        for flags in [64, 65, 0xffff_ffff] {
            let (rc, null, ..) = fuzzy(e, flags);
            assert!(rc == 2 && null, "undefined bit {flags}");
        }
        assert!(send(e, key(LEFT, '\0')).1 == "星", "a refused call changed nothing");
        // Bit 0 (ㄣ/ㄥ) is 0 with the snapshot of the recomputed composition: 心 (or 鑫) is read through ㄒㄧㄥ.
        let (rc, null, handled, preedit, commit) = fuzzy(e, 1);
        assert!(rc == 0 && !null && handled == 1 && commit.is_empty(), "snapshot");
        assert!(preedit == "心", "the composition is recomputed with the pair on, got {preedit}");
        // 0, 31 and 63 (bit 5, one-symbol slips) are valid; 0 puts the exact answer back.
        assert!(fuzzy(e, 31).0 == 0);
        assert!(fuzzy(e, 63).0 == 0 && fuzzy(e, 32).0 == 0, "bit 5 is a defined bit");
        let (rc, _, _, preedit, _) = fuzzy(e, 0);
        assert!(rc == 0 && preedit == "星", "all off again");
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fuzzy_codes_through_the_c_abi() {
        let (ok, out, err) = run_child("child_fuzzy", false);
        assert!(ok, "fuzzy child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!format!("{out}{err}").contains("shanjie-ffi-"), "a path leaked");
    }

    // ---- S7c-2a: load_tinylm, set_rerank, take / run / apply / free (docs/spec/semantic-rerank.md §10) ----

    /// dev302 row 12 (as engine_lm.rs counts it): the n-gram shows RERANK_NGRAM, and the toy model below changes it.
    const RERANK_ROW: usize = 12;
    const RERANK_NGRAM: &str = "我在家";
    /// docs/spec/semantic-rerank.md §10: an ASCII marker in the left text that reaches a job (the last L = 8 characters of "我說zqxjvk ";
    /// no Han tail, so the n-gram decodes as without a left text).
    const LEFT_MARKER: &str = "zqxjvk";

    fn set_left(e: *mut ShanjieEngine, text: &str) -> i32 {
        let c = CString::new(text).unwrap();
        unsafe { shanjie_engine_set_left_context(e, c.as_ptr()) }
    }

    /// The version 1 file at `p` rewritten as version 5 declaring the left-context length `l` (docs/spec/semantic-rerank.md §5.2, §2.1):
    /// both deltas 0, the standard triples for every level, an all-zero side file hash, then L.
    fn as_v5(p: &Path, l: u32) {
        let b = std::fs::read(p).unwrap();
        let triple = |at: usize| [&b[at..at + 16], &0f64.to_le_bytes()[..]].concat();
        let (chat, formal) = (triple(36), triple(52));
        let mut h = [&b[..100], &[0; 16][..], &chat, &chat, &formal, &formal, &[0; 32][..], &l.to_le_bytes()[..]].concat();
        h[7] = b'5';
        h[8..12].copy_from_slice(&5u32.to_le_bytes());
        std::fs::write(p, [h.as_slice(), &b[100..]].concat()).unwrap();
    }

    /// data/lm/bigram.sjlm and classes.sjc symlinked into `dir` without the kn.sjkn model-v6 puts beside them: the toy `.sjtl`
    /// files here (versions 1 and 3) were tuned without a side file and pair only with the model loaded without KN (model-v6
    /// docs/spec/semantic-rerank.md §2.1). Returns the model path.
    fn lm_without_kn(dir: &Path) -> PathBuf {
        for f in ["bigram.sjlm", "classes.sjc"] {
            let _ = std::fs::remove_file(dir.join(f));
            #[cfg(unix)]
            std::os::unix::fs::symlink(root().join("data/lm").join(f), dir.join(f)).unwrap();
            #[cfg(windows)]
            std::fs::copy(root().join("data/lm").join(f), dir.join(f)).unwrap();
        }
        dir.join("bigram.sjlm")
    }

    /// The toy model of eval/golden/tinylm-tiny/ in `dir`, its n-gram hash patched to data/lm/bigram.sjlm's (offset 68) and alpha
    /// 100 / tau infinite for both profiles (offsets 36, 52), so its LLs decide (core/tests/engine_rerank.rs). `hash: false`
    /// keeps the recorded hash (kn-tiny's), a model for another n-gram model.
    fn toy_sjtl(dir: &Path, name: &str, hash: bool) -> PathBuf {
        let mut b = std::fs::read(root().join("eval/golden/tinylm-tiny/tiny-int8.sjtl")).unwrap();
        if hash {
            let h = crate::eval::sha256_hex(&std::fs::read(root().join("data/lm/bigram.sjlm")).unwrap());
            for i in 0..32 {
                b[68 + i] = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        for at in [36, 52] {
            b[at..at + 8].copy_from_slice(&100f64.to_le_bytes());
            b[at + 8..at + 16].copy_from_slice(&f64::INFINITY.to_le_bytes());
        }
        let p = dir.join(name);
        std::fs::write(&p, b).unwrap();
        p
    }

    /// The real data, its model, and the keys of RERANK_ROW (standard layout).
    fn rerank_engine() -> (*mut ShanjieEngine, Vec<ShanjieKey>) {
        let data = root().join("data/lexicon");
        let lex = crate::engine::load_lexicon(&data).unwrap();
        let mut rows = Vec::new();
        for t in dev_texts() {
            rows.extend(parse_rows(&t).unwrap());
        }
        let r = usable(&lex, rows).swap_remove(RERANK_ROW - 1);
        let syls = r.reading.clone().unwrap_or_else(|| lex.to_syllables(&r.sent).unwrap());
        let keys = syls.iter().flat_map(|s| keys_of(Layout::Standard, s)).collect();
        (new_engine(&data, 0), keys)
    }

    fn load_tinylm(e: *mut ShanjieEngine, p: &Path) -> i32 {
        let c = CString::new(p.to_str().unwrap()).unwrap();
        unsafe { shanjie_engine_load_tinylm(e, c.as_ptr()) }
    }

    /// take; returns (code, job).
    fn take(e: *mut ShanjieEngine) -> (i32, *mut ShanjieRerankJob) {
        let mut j: *mut ShanjieRerankJob = sentinel();
        let rc = unsafe { shanjie_engine_rerank_take(e, &mut j) };
        (rc, j)
    }

    /// apply; returns (code, preedit when 0). `*out` is NULL on every non-zero code.
    fn apply(e: *mut ShanjieEngine, j: *mut ShanjieRerankJob) -> (i32, String) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_rerank_apply(e, j, &mut o) };
        if rc != 0 {
            assert!(o.is_null(), "*out NULL on a non-zero code");
            return (rc, String::new());
        }
        let p = read_out(o).5;
        unsafe { shanjie_output_free(o) };
        (rc, p)
    }

    /// set_rerank; returns (code, preedit when 0).
    fn set_rerank(e: *mut ShanjieEngine, on: u32) -> (i32, String) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_rerank(e, on, &mut o) };
        if rc != 0 {
            assert!(o.is_null(), "*out NULL on a non-zero code");
            return (rc, String::new());
        }
        let p = read_out(o).5;
        unsafe { shanjie_output_free(o) };
        (rc, p)
    }

    #[test]
    fn child_rerank() {
        if !is_child("child_rerank") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("shanjie-ffi-{}-rerank", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = toy_sjtl(&dir, "good.sjtl", true);
        let other = toy_sjtl(&dir, "other.sjtl", false);
        let garbage = dir.join("garbage.sjtl");
        std::fs::write(&garbage, b"SJTL0001 not a model").unwrap();
        let (e, keys) = rerank_engine();
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();
        let good_c = CString::new(good.to_str().unwrap()).unwrap();
        unsafe { shanjie_rerank_free(ptr::null_mut()) };

        // load_tinylm: 1 for NULLs, 2 for a non-UTF-8 path, 3 before the n-gram model and for bad files.
        assert!(unsafe { shanjie_engine_load_tinylm(ptr::null_mut(), good_c.as_ptr()) } == 1, "load engine NULL");
        assert!(unsafe { shanjie_engine_load_tinylm(e, ptr::null()) } == 1, "load path NULL");
        assert!(unsafe { shanjie_engine_load_tinylm(e, bad_utf8.as_ptr()) } == 2, "load non-UTF-8");
        assert!(load_tinylm(e, &good) == 3, "no n-gram model yet");
        let lm = CString::new(lm_without_kn(&dir).to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "load_lm");
        for bad in [dir.join("missing.sjtl"), garbage, other, dir.clone()] {
            assert!(load_tinylm(e, &bad) == 3, "bad tinylm file");
        }

        // set_rerank codes, like set_demote.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_rerank(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "set_rerank engine NULL");
        assert!(unsafe { shanjie_engine_set_rerank(e, 1, ptr::null_mut()) } == 1, "set_rerank out NULL");
        for v in [2, u32::MAX] {
            assert!(set_rerank(e, v).0 == 2, "set_rerank out of range");
        }

        // NULL combinations of take, run and apply.
        let mut j: *mut ShanjieRerankJob = sentinel();
        assert!(unsafe { shanjie_engine_rerank_take(ptr::null_mut(), &mut j) } == 1 && j.is_null(), "take engine NULL");
        assert!(unsafe { shanjie_engine_rerank_take(e, ptr::null_mut()) } == 1, "take job NULL");
        assert!(unsafe { shanjie_rerank_run(ptr::null_mut()) } == 1, "run NULL");
        assert!(apply(ptr::null_mut(), sentinel()).0 == 1, "apply engine NULL");
        assert!(apply(e, ptr::null_mut()).0 == 1, "apply job NULL");

        // Failed loads left no model: typing makes no job, even with the switch on.
        assert!(set_rerank(e, 1).0 == 0, "switch on");
        for &k in &keys {
            assert!(send(e, k).0 == 0, "typing");
            let (rc, j) = take(e);
            assert!(rc == 0 && j.is_null(), "no job without a model");
        }
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // load_tinylm does not turn rerank back on.
        assert!(set_rerank(e, 0).0 == 0);
        assert!(load_tinylm(e, &good) == 0, "load ok");
        for &k in &keys {
            send(e, k);
            assert!(take(e).1.is_null(), "off after load_tinylm");
        }
        // On again: set_rerank recomputes, and that refresh makes a job.
        let (rc, shown) = set_rerank(e, 1);
        assert!(rc == 0 && shown == RERANK_NGRAM, "snapshot");
        let (rc, j) = take(e);
        assert!(rc == 0 && !j.is_null(), "a job");
        assert!(take(e).1.is_null(), "taken once");

        // apply before run: no result yet; apply's out NULL: 1.
        assert!(apply(e, j).0 == SHANJIE_NO_CHANGE, "apply before run");
        assert!(unsafe { shanjie_engine_rerank_apply(e, j, ptr::null_mut()) } == 1, "apply out NULL");
        assert!(unsafe { shanjie_rerank_run(j) } == 0, "run");
        let (rc, after) = apply(e, j);
        assert!(rc == 0 && after != RERANK_NGRAM && after.chars().count() == RERANK_NGRAM.chars().count(), "applied a change");
        assert!(apply(e, j).0 == SHANJIE_NO_CHANGE, "second apply");
        assert!(unsafe { shanjie_rerank_run(j) } == 0 && apply(e, j).0 == SHANJIE_NO_CHANGE, "run again after the apply: stale");
        unsafe { shanjie_rerank_free(j) };
        let (rc, _, commit) = send(e, key(ENTER, '\0'));
        assert!(rc == 0 && commit == after, "Enter sends the applied text");

        // A key that does not re-decode (a cursor move) keeps the job; one that does (Backspace deleting a syllable) makes it stale.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(send(e, key(LEFT, '\0')).1 == RERANK_NGRAM);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        let (rc, moved) = apply(e, j);
        assert!(rc == 0 && moved == after, "applied after a cursor move");
        unsafe { shanjie_rerank_free(j) };
        assert!(send(e, key(ESC, '\0')).0 == 0);
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        assert!(send(e, key(BACKSPACE, '\0')).1 != RERANK_NGRAM, "Backspace re-decodes");
        assert!(apply(e, j).0 == SHANJIE_NO_CHANGE, "stale");
        unsafe { shanjie_rerank_free(j) };
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // apply code 4 (injected panic after the change): NULL out, composition discarded.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        ARMED.with(|a| a.set(true));
        assert!(apply(e, j).0 == 4, "apply panic maps to 4");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "discarded after apply's 4");
        unsafe { shanjie_rerank_free(j) };

        // A job outlives its engine: run and free after engine_free.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        unsafe { shanjie_engine_free(e) };
        assert!(unsafe { shanjie_rerank_run(j) } == 0, "run after engine_free");
        unsafe { shanjie_rerank_free(j) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rerank_codes_through_the_c_abi() {
        let (ok, out, err) = run_child("child_rerank", false);
        assert!(ok, "rerank child failed");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    // ---- docs/spec/prediction.md §12: the prediction row off the key path (set_pred_async, pred_take, pred_run, pred_apply, pred_free, pred_pending) ----

    const TAB: u32 = 13;

    /// The real lexicon and n-gram model, the prediction row on (the default).
    fn pred_engine() -> *mut ShanjieEngine {
        let e = new_engine(&root().join("data/lexicon"), 0);
        let lm = CString::new(root().join("data/lm/bigram.sjlm").to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "load_lm");
        e
    }

    /// ㄋㄧˇ ㄏㄠˇ: two syllables, the cursor at the end, so the row has items.
    fn pred_keys() -> Vec<ShanjieKey> {
        ["ㄋㄧˇ", "ㄏㄠˇ"].iter().flat_map(|s| keys_of(Layout::Standard, s)).collect()
    }

    fn pred_take(e: *mut ShanjieEngine) -> (i32, *mut ShanjiePredJob) {
        let mut j: *mut ShanjiePredJob = sentinel();
        let rc = unsafe { shanjie_engine_pred_take(e, &mut j) };
        (rc, j)
    }

    /// apply; (code, the row the output carries when 0). `*out` is NULL on every non-zero code.
    fn pred_apply(e: *mut ShanjieEngine, j: *mut ShanjiePredJob) -> (i32, Vec<String>) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_pred_apply(e, j, &mut o) };
        if rc != 0 {
            assert!(o.is_null(), "*out NULL on a non-zero code");
            return (rc, Vec::new());
        }
        let row = read_out(o).0;
        unsafe { shanjie_output_free(o) };
        (rc, row)
    }

    fn pred_pending(e: *mut ShanjieEngine) -> u32 {
        let mut p = 7u32;
        assert!(unsafe { shanjie_engine_pred_pending(e, &mut p) } == 0, "pending");
        p
    }

    fn pred_catch_ups(e: *mut ShanjieEngine) -> u64 {
        let mut n = 7u64;
        assert!(unsafe { shanjie_engine_pred_catch_ups(e, &mut n) } == 0, "catch_ups");
        n
    }

    fn set_pred_async(e: *mut ShanjieEngine, on: u32) -> i32 {
        unsafe { shanjie_engine_set_pred_async(e, on) }
    }

    #[test]
    fn child_pred() {
        if !is_child("child_pred") {
            return;
        }
        let e = pred_engine();
        let keys = pred_keys();
        unsafe { shanjie_pred_free(ptr::null_mut()) };

        // NULL and range codes.
        let mut j: *mut ShanjiePredJob = sentinel();
        assert!(unsafe { shanjie_engine_pred_take(ptr::null_mut(), &mut j) } == 1 && j.is_null(), "take engine NULL");
        assert!(unsafe { shanjie_engine_pred_take(e, ptr::null_mut()) } == 1, "take job NULL");
        assert!(unsafe { shanjie_pred_run(ptr::null_mut()) } == 1, "run NULL");
        assert!(pred_apply(ptr::null_mut(), sentinel()).0 == 1, "apply engine NULL");
        assert!(pred_apply(e, ptr::null_mut()).0 == 1, "apply job NULL");
        assert!(unsafe { shanjie_engine_pred_apply(e, sentinel(), ptr::null_mut()) } == 1, "apply out NULL");
        let (mut p, mut n) = (0u32, 0u64);
        assert!(unsafe { shanjie_engine_pred_pending(ptr::null_mut(), &mut p) } == 1 && unsafe { shanjie_engine_pred_pending(e, ptr::null_mut()) } == 1, "pending NULL");
        assert!(unsafe { shanjie_engine_pred_catch_ups(ptr::null_mut(), &mut n) } == 1 && unsafe { shanjie_engine_pred_catch_ups(e, ptr::null_mut()) } == 1, "catch_ups NULL");
        assert!(set_pred_async(ptr::null_mut(), 1) == 1, "set_pred_async engine NULL");
        for v in [2, u32::MAX] {
            assert!(set_pred_async(e, v) == 2, "set_pred_async out of range");
        }

        // Default off: the row comes with the key, no job, never pending.
        let mut sync_row = Vec::new();
        for &k in &keys {
            sync_row = vkey(e, k).2;
            let (rc, j) = pred_take(e);
            assert!(rc == 0 && j.is_null() && pred_pending(e) == 0, "off: no job, nothing owed");
        }
        assert!(!sync_row.is_empty(), "premise: two syllables give a row");
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // On: the key's output carries no row, a job is taken once, run, applied once, and its output is the row the synchronous mode shows.
        assert!(set_pred_async(e, 1) == 0, "on");
        let mut out_row = Vec::new();
        for &k in &keys {
            out_row = vkey(e, k).2;
        }
        assert!(out_row.is_empty() && pred_pending(e) == 1, "on: the output has no row and the row is owed");
        let (rc, j) = pred_take(e);
        assert!(rc == 0 && !j.is_null(), "a job");
        assert!(pred_take(e).1.is_null(), "taken once");
        assert!(pred_apply(e, j).0 == SHANJIE_NO_CHANGE, "apply before run");
        assert!(unsafe { shanjie_pred_run(j) } == 0, "run");
        let (rc, row) = pred_apply(e, j);
        assert!(rc == 0 && row == sync_row && pred_pending(e) == 0, "applied: the synchronous row");
        assert!(pred_apply(e, j).0 == SHANJIE_NO_CHANGE, "second apply");
        assert!(unsafe { shanjie_pred_run(j) } == 0 && pred_apply(e, j).0 == SHANJIE_NO_CHANGE, "run again after the apply: not owed");
        unsafe { shanjie_pred_free(j) };

        // A key that needs the row computes it first (Tab enters the row), and the job in hand goes stale.
        assert!(send(e, key(ESC, '\0')).0 == 0);
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = pred_take(e);
        assert!(unsafe { shanjie_pred_run(j) } == 0);
        let before = pred_catch_ups(e);
        let tab = vkey(e, key(TAB, '\0'));
        assert!(tab.0 == 0 && tab.2 == sync_row && tab.3 == 0, "Tab entered the caught-up row");
        assert!(pred_catch_ups(e) == before + 1 && pred_pending(e) == 0, "one catch-up");
        assert!(pred_apply(e, j).0 == SHANJIE_NO_CHANGE, "stale after the catch-up");
        unsafe { shanjie_pred_free(j) };

        // A key that changes what the row reads makes the job stale too (Backspace re-plans: the old job is not the new row).
        assert!(send(e, key(ESC, '\0')).0 == 0);
        for &k in &keys {
            send(e, k);
        }
        let (_, old) = pred_take(e);
        assert!(unsafe { shanjie_pred_run(old) } == 0);
        send(e, key(BACKSPACE, '\0'));
        assert!(pred_apply(e, old).0 == SHANJIE_NO_CHANGE, "stale after another plan");
        unsafe { shanjie_pred_free(old) };
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // run code 4 (injected panic): no result, no engine touched; the next run is fine.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = pred_take(e);
        ARMED.with(|a| a.set(true));
        assert!(unsafe { shanjie_pred_run(j) } == 4, "run panic maps to 4");
        assert!(PAYLOAD.with(|p| !p.borrow().is_empty()), "the payload carries the typed text");
        assert!(pred_apply(e, j).0 == SHANJIE_NO_CHANGE, "no result after the panic");
        assert!(unsafe { shanjie_pred_run(j) } == 0 && pred_apply(e, j).0 == 0, "the next run is fine");
        unsafe { shanjie_pred_free(j) };
        assert!(send(e, key(ESC, '\0')).0 == 0);

        // apply code 4 (injected panic after the change): NULL out, composition discarded.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = pred_take(e);
        assert!(unsafe { shanjie_pred_run(j) } == 0);
        ARMED.with(|a| a.set(true));
        assert!(pred_apply(e, j).0 == 4, "apply panic maps to 4");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "discarded after apply's 4");
        unsafe { shanjie_pred_free(j) };

        // A job outlives its engine: run and free after engine_free.
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = pred_take(e);
        assert!(!j.is_null());
        unsafe { shanjie_engine_free(e) };
        assert!(unsafe { shanjie_pred_run(j) } == 0, "run after engine_free");
        unsafe { shanjie_pred_free(j) };
    }

    /// docs/spec/c-abi.md §4.3: these three compute an owed prediction row first. When that cannot read the model they return 4 and, unlike a key,
    /// do not reset the engine: the composition is still there, and the same call then does its work.
    #[cfg(unix)]
    #[test]
    fn child_failed_catch_up() {
        if !is_child("child_failed_catch_up") {
            return;
        }
        for name in ["left", "open", "clear"] {
            let dir = std::env::temp_dir().join(format!("shanjie-ffi-{}-catch-up-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            for f in ["bigram.sjlm", "classes.sjc"] {
                std::fs::copy(root().join("data/lm").join(f), dir.join(f)).unwrap();
            }
            let path = |f: &str| CString::new(dir.join(f).to_str().unwrap()).unwrap();
            let (lm, learn) = (path("bigram.sjlm"), path("learn"));
            let taught = usize::from(name != "left");
            if taught == 1 {
                let (store, ..) = crate::learn_store::LearnStore::open(&dir.join("learn")).unwrap();
                let reading = vec!["ㄒㄧㄣ".to_string(), "ㄖㄢˊ".to_string()];
                store.save(&[crate::learn::Record { context: String::new(), reading, word: "欣然".into(), weight: 1.0, day: crate::learn::local_day() }]).unwrap();
            }
            let e = new_engine(&root().join("data/lexicon"), 0);
            assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "load_lm");
            assert!(unsafe { shanjie_engine_learning_open(e, learn.as_ptr()) } == 0, "learning_open");
            assert!(set_pred_async(e, 1) == 0, "on");
            // SAFETY: test-only reads of a live handle.
            let left = || unsafe { &(*e).0 }.left_full_chars();
            let learned = || unsafe { &(*e).0 }.learner().records().len();
            assert!(learned() == taught, "premise: a record that `open` and `clear` drop");
            assert!(set_left(e, "前文 Joe") == 0 && left() == 3, "premise: a left text to be replaced");
            let mut typed = String::new();
            for k in pred_keys() {
                typed = send(e, k).1;
            }
            assert!(typed.chars().count() == 2 && pred_pending(e) == 1, "premise: two characters and an owed row");
            // What the calls do: `clear` drops the record and deletes the file, `open` makes the folder anew and so has no record, `left` empties
            // the left text.
            let (folder, file) = (dir.join("learn"), dir.join("learn/learning.tsv"));
            if name == "open" {
                std::fs::remove_dir_all(&folder).unwrap();
            }
            // The model file is cut short under the engine, and nothing of it is left in the cache.
            std::fs::OpenOptions::new().write(true).open(dir.join("bigram.sjlm")).unwrap().set_len(0).unwrap();
            crate::block_cache::purge_all();
            let call = || match name {
                "left" => unsafe { shanjie_engine_set_left_context(e, ptr::null()) },
                "open" => unsafe { shanjie_engine_learning_open(e, learn.as_ptr()) },
                _ => unsafe { shanjie_engine_learning_clear(e) },
            };
            assert!(call() == SHANJIE_ERR_INTERNAL, "{name}: the owed row cannot be computed");
            assert!(pred_pending(e) == 0, "{name}: the row is given up");
            assert!(folder.exists() != (name == "open") && file.exists() == (name == "clear"), "{name}: the first call did nothing");
            assert!(left() == 3 && learned() == taught, "{name}: nor to the left text or the records");
            assert!(call() == SHANJIE_OK, "{name}: the second call does its work");
            assert!(folder.exists() && !file.exists(), "{name}: the second call did it");
            assert!(learned() == 0, "{name}: no record is left");
            assert!(left() == if name == "left" { 0 } else { 3 }, "{name}: the left text");
            let (rc, _, commit) = send(e, key(ENTER, '\0'));
            assert!(rc == 0 && commit == typed, "{name}: Enter still sends what was typed");
            unsafe { shanjie_engine_free(e) };
            std::fs::remove_dir_all(dir).unwrap();
        }
        println!("child-ok");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_catch_up_keeps_the_composition_and_the_call_can_be_repeated() {
        let (ok, out, err) = run_child("child_failed_catch_up", false);
        assert!(
            ok && out.contains("child-ok"),
            "child failed; to see its panic run `child_failed_catch_up` with --nocapture and both SHANJIE_FFI_CHILD=child_failed_catch_up and SHANJIE_FFI_DEFAULT_HOOK=1: {out}{err}"
        );
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[test]
    fn pred_codes_through_the_c_abi() {
        let (ok, out, err) = run_child("child_pred", false);
        assert!(ok, "pred child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    // ---- Rerank strength: set_rerank_level, rerank_levels (docs/spec/semantic-rerank.md §7, §10) ----

    /// alpha 0: the fused score is the n-gram score, so the first always stays (`pick` moves only on a strictly higher score).
    const KEEP: (f64, f64, f64) = (0.0, f64::INFINITY, 0.0);
    /// alpha 100, tau infinite, delta 0: the toy model's LLs decide, and RERANK_ROW changes (as `toy_sjtl`).
    const MOVE: (f64, f64, f64) = (100.0, f64::INFINITY, 0.0);

    /// The synthetic version 3 file eval/golden/tinylm-tiny/tiny-int8-v3.sjtl in `dir`, its n-gram hash patched to
    /// data/lm/bigram.sjlm's, with MOVE for both profiles at level `moving` (`RerankLevel` code) and KEEP at the other two: which
    /// level the rerank used then shows in whether RERANK_ROW changes. Offsets: docs/spec/semantic-rerank.md §2.1.
    fn toy_sjtl_v3(dir: &Path, moving: u32) -> PathBuf {
        let mut b = std::fs::read(root().join("eval/golden/tinylm-tiny/tiny-int8-v3.sjtl")).unwrap();
        let h = crate::eval::sha256_hex(&std::fs::read(root().join("data/lm/bigram.sjlm")).unwrap());
        for i in 0..32 {
            b[68 + i] = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
        }
        let t = |level: u32| if level == moving { MOVE } else { KEEP };
        // (alpha, tau, delta offsets, level): the standard sets (chat, formal), then chat conservative, chat aggressive, formal
        // conservative, formal aggressive.
        let sets = [(36, 44, 100, 1), (52, 60, 108, 1), (116, 124, 132, 0), (140, 148, 156, 2), (164, 172, 180, 0), (188, 196, 204, 2)];
        for (a, tau, d, level) in sets {
            let (x, y, z) = t(level);
            b[a..a + 8].copy_from_slice(&x.to_le_bytes());
            b[tau..tau + 8].copy_from_slice(&y.to_le_bytes());
            b[d..d + 8].copy_from_slice(&z.to_le_bytes());
        }
        let p = dir.join(format!("v3-moving-{moving}.sjtl"));
        std::fs::write(&p, b).unwrap();
        p
    }

    /// set_rerank_level; returns (code, out was NULL) and frees the output.
    fn set_level(e: *mut ShanjieEngine, level: u32) -> (i32, bool) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_rerank_level(e, level, &mut o) };
        let null = o.is_null();
        unsafe { shanjie_output_free(o) };
        (rc, null)
    }

    fn levels(e: *mut ShanjieEngine) -> u32 {
        let mut m = 0xdead_beef;
        assert!(unsafe { shanjie_engine_rerank_levels(e, &mut m) } == 0, "rerank_levels");
        m
    }

    /// With RERANK_ROW composed: set the level (its snapshot re-decodes the n-gram text and leaves a job), take, run, apply;
    /// true when the composition changed.
    fn moves_at(e: *mut ShanjieEngine, level: u32) -> bool {
        assert!(set_level(e, level) == (0, false), "set level {level}");
        let (rc, j) = take(e);
        assert!(rc == 0 && !j.is_null(), "a job after set level {level}");
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        let (rc, shown) = apply(e, j);
        unsafe { shanjie_rerank_free(j) };
        assert!(rc == 0 || rc == SHANJIE_NO_CHANGE, "apply {rc}");
        assert!(rc == SHANJIE_NO_CHANGE || shown != RERANK_NGRAM);
        rc == 0
    }

    #[test]
    fn child_rerank_level() {
        if !is_child("child_rerank_level") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("shanjie-ffi-{}-rerank-level", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let v1 = toy_sjtl(&dir, "v1.sjtl", true);
        let (e, keys) = rerank_engine();

        // Codes: 1 for a NULL engine or out, 2 out of range with *out NULL; rerank_levels 1 for a NULL engine or levels.
        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_rerank_level(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "engine NULL");
        assert!(unsafe { shanjie_engine_set_rerank_level(e, 1, ptr::null_mut()) } == 1, "out NULL");
        for v in [3, 7, u32::MAX] {
            assert!(set_level(e, v) == (2, true), "level {v} out of range");
        }
        let mut m = 0u32;
        assert!(unsafe { shanjie_engine_rerank_levels(ptr::null_mut(), &mut m) } == 1, "levels engine NULL");
        assert!(unsafe { shanjie_engine_rerank_levels(e, ptr::null_mut()) } == 1, "levels out NULL");

        // No small model: mask 0, and a level is remembered for the model loaded later.
        assert!(levels(e) == 0, "no model");
        assert!(set_level(e, 2) == (0, false), "remembered without a model");
        let lm = CString::new(lm_without_kn(&dir).to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "load_lm");
        assert!(levels(e) == 0, "no small model after load_lm");
        assert!(load_tinylm(e, &toy_sjtl_v3(&dir, 2)) == 0 && levels(e) == 7, "version 3: 7");
        assert!(set_rerank(e, 1).0 == 0);
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        let (rc, shown) = apply(e, j);
        assert!(rc == 0 && shown != RERANK_NGRAM, "the level set before the load is used");
        unsafe { shanjie_rerank_free(j) };

        // Out of range leaves level and generation alone: a job run before still applies (aggressive moves).
        assert!(set_level(e, 2) == (0, false));
        let (_, j) = take(e);
        assert!(!j.is_null() && unsafe { shanjie_rerank_run(j) } == 0);
        assert!(set_level(e, 3) == (2, true));
        let (rc, shown) = apply(e, j);
        assert!(rc == 0 && shown != RERANK_NGRAM, "level 3 changed neither the generation nor the level");
        unsafe { shanjie_rerank_free(j) };

        // A valid level makes a job already run stale (the job fixed its own (alpha, tau, delta) when it was made).
        assert!(set_level(e, 2) == (0, false));
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        assert!(set_level(e, 2) == (0, false), "even the same level");
        assert!(apply(e, j).0 == SHANJIE_NO_CHANGE, "stale after set_rerank_level");
        unsafe { shanjie_rerank_free(j) };

        // Each level uses its own set, in both profiles: with MOVE at exactly one level, only that level changes the row.
        for moving in 0..3 {
            assert!(load_tinylm(e, &toy_sjtl_v3(&dir, moving)) == 0 && levels(e) == 7);
            for p in [1, 0] {
                assert!(profile(e, p).0 == 0);
                for level in 0..3 {
                    assert!(moves_at(e, level) == (level == moving), "MOVE at {moving}, level {level}, profile {p}");
                }
            }
        }

        // load_lm keeps the level (and drops the model: mask 0); the reloaded model uses it at once.
        assert!(set_level(e, 0) == (0, false));
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0 && levels(e) == 0);
        assert!(load_tinylm(e, &toy_sjtl_v3(&dir, 0)) == 0);
        assert!(set_rerank(e, 1).0 == 0);
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0 && apply(e, j).0 == 0, "conservative kept across load_lm and load_tinylm");
        unsafe { shanjie_rerank_free(j) };

        // A version 1 or 2 file: mask 2, and every level uses the standard set (the toy's alpha 100: it moves).
        let mut v2 = std::fs::read(&v1).unwrap();
        v2.splice(100..100, [0f64, 0f64].iter().flat_map(|d| d.to_le_bytes()));
        v2[7] = b'2';
        v2[8..12].copy_from_slice(&2u32.to_le_bytes());
        let v2_path = dir.join("v2.sjtl");
        std::fs::write(&v2_path, v2).unwrap();
        for f in [&v1, &v2_path] {
            assert!(load_tinylm(e, f) == 0 && levels(e) == 2, "version 1 or 2: 2");
            for level in 0..3 {
                assert!(moves_at(e, level), "level {level} uses the standard set");
            }
        }

        // Code 4 (injected panic): NULL out, composition discarded, the new level kept.
        assert!(load_tinylm(e, &toy_sjtl_v3(&dir, 2)) == 0);
        ARMED.with(|a| a.set(true));
        assert!(set_level(e, 2) == (4, true), "panic maps to 4 with NULL out");
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit.is_empty(), "composition discarded after code 4");
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(unsafe { shanjie_rerank_run(j) } == 0);
        assert!(apply(e, j).0 == 0, "the level set by the call that returned 4 is kept");
        unsafe { shanjie_rerank_free(j) };
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rerank_level_through_the_c_abi() {
        let (ok, out, err) = run_child("child_rerank_level", false);
        assert!(ok, "rerank level child failed: {err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[test]
    fn child_rerank_panic() {
        if !is_child("child_rerank_panic") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("shanjie-ffi-{}-rerank-panic", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = toy_sjtl(&dir, "good.sjtl", true);
        as_v5(&good, 8);
        let (e, keys) = rerank_engine();
        let lm = CString::new(lm_without_kn(&dir).to_str().unwrap()).unwrap();
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0 && load_tinylm(e, &good) == 0, "loads");
        assert!(set_rerank(e, 1).0 == 0, "on (off by default since S7c-2c)");
        assert!(set_left(e, &format!("我說{LEFT_MARKER} ")) == 0, "left text");
        for &k in &keys {
            send(e, k);
        }
        let (_, j) = take(e);
        assert!(!j.is_null(), "a job");
        // A first run succeeds; the second panics and must leave no result behind (not even the first one's).
        assert!(unsafe { shanjie_rerank_run(j) } == 0, "first run");
        ARMED.with(|a| a.set(true));
        assert!(unsafe { shanjie_rerank_run(j) } == 4, "run panic maps to 4");
        assert!(PAYLOAD.with(|p| p.borrow().contains(RERANK_NGRAM)), "payload carries the candidate text");
        assert!(PAYLOAD.with(|p| p.borrow().contains(LEFT_MARKER)), "payload carries the job's left text");
        // run has no engine: the composition is unchanged, and no result was stored.
        let (rc, preedit, _) = send(e, key(LEFT, '\0'));
        assert!(rc == 0 && preedit == RERANK_NGRAM, "composition unchanged after run's 4");
        assert!(apply(e, j).0 == SHANJIE_NO_CHANGE, "no result after run's 4");
        unsafe { shanjie_rerank_free(j) };
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn r2_rerank_run_panic_is_silent() {
        let (ok, out, err) = run_child("child_rerank_panic", false);
        assert!(ok, "quiet child failed");
        for marker in [RERANK_NGRAM, LEFT_MARKER] {
            assert!(!out.contains(marker) && !err.contains(marker), "input text leaked with the silent hook");
        }
        assert!(out.contains("1 passed"), "child test actually ran");
        // Positive control: the same child with the default hook must show the text.
        let (ok, out, err) = run_child("child_rerank_panic", true);
        assert!(ok && out.contains("1 passed"), "default-hook child failed");
        assert!(err.contains(RERANK_NGRAM) && err.contains(LEFT_MARKER), "positive control: default hook did not print the text");
    }
    // ---- shared parts (docs/spec/c-abi.md §5.4): share, new_shared, shared_free ----

    fn real_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
    }
    fn cpath(p: &Path) -> CString {
        CString::new(p.to_str().unwrap()).unwrap()
    }

    /// A copy of the real data folder (files only), so a file can be taken out and put back.
    fn data_copy(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shanjie-ffi-share-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in std::fs::read_dir(real_root().join("data/lexicon")).unwrap() {
            let f = f.unwrap();
            if f.file_type().unwrap().is_file() {
                std::fs::copy(f.path(), d.join(f.file_name())).unwrap();
            }
        }
        d
    }

    /// 你好 typed on the standard layout; the preedit it leaves (the engine is reset after).
    fn types_nihao(e: *mut ShanjieEngine) -> bool {
        let mut last = String::new();
        for (kind, c) in [(CHAR, 's'), (CHAR, 'u'), (CHAR, '3'), (CHAR, 'c'), (CHAR, 'l'), (CHAR, '3')] {
            let (rc, preedit, _) = send(e, key(kind, c));
            if rc != 0 {
                return false;
            }
            last = preedit;
        }
        let mut o = ptr::null_mut();
        let rc = unsafe { shanjie_engine_reset(e, 1, &mut o) };
        unsafe { shanjie_output_free(o) };
        rc == 0 && last == "你好"
    }

    /// An engine from the files, with the model: the source of every `share` below.
    fn source_engine(dir: &Path, packs_dir: &Path, packs: u32) -> *mut ShanjieEngine {
        let (d, p) = (cpath(dir), cpath(packs_dir));
        let lm = cpath(&real_root().join("data/lm/bigram.sjlm"));
        let mut e = ptr::null_mut();
        assert!(unsafe { shanjie_engine_new_packs(d.as_ptr(), 0, p.as_ptr(), packs, &mut e) } == 0, "source engine");
        assert!(unsafe { shanjie_engine_load_lm(e, lm.as_ptr()) } == 0, "source load_lm");
        e
    }

    #[test]
    fn child_share() {
        if !is_child("child_share") {
            return;
        }
        let dir = data_copy("codes");
        let packs = real_root().join("data/packs");
        let (pk, pk_none) = (cpath(&packs), CString::new("/nonexistent/shanjie-packs").unwrap());
        let mut sh: *mut ShanjieShared = sentinel_shared();
        let mut ne: *mut ShanjieEngine = ptr::NonNull::dangling().as_ptr();

        // share: NULL engine and NULL out are 1 (*out cleared when it can be); an engine without a model is 3, *out NULL.
        assert!(unsafe { shanjie_engine_share(ptr::null_mut(), &mut sh) } == 1 && sh.is_null(), "share engine NULL");
        let bare = new_engine(&dir, 0);
        assert!(unsafe { shanjie_engine_share(bare, ptr::null_mut()) } == 1, "share out NULL");
        sh = sentinel_shared();
        assert!(unsafe { shanjie_engine_share(bare, &mut sh) } == 3 && sh.is_null(), "share without a model");
        unsafe { shanjie_engine_free(bare) };

        // The source, and one handle of it.
        let src = source_engine(&dir, &packs, 29);
        assert!(unsafe { shanjie_engine_share(src, &mut sh) } == 0 && !sh.is_null(), "share");

        // new_shared: the argument codes, *out NULL on every non-zero.
        let mut call = |shared: *const ShanjieShared, layout: u32, pdir: *const c_char, mask: u32| {
            ne = ptr::NonNull::dangling().as_ptr();
            let rc = unsafe { shanjie_engine_new_shared(shared, layout, pdir, mask, &mut ne) };
            (rc, ne)
        };
        assert!(call(ptr::null(), 0, pk.as_ptr(), 1) == (1, ptr::null_mut()), "shared NULL");
        assert!(call(sh, 0, ptr::null(), 1) == (1, ptr::null_mut()), "packs_dir NULL with a mask");
        assert!(unsafe { shanjie_engine_new_shared(sh, 0, pk.as_ptr(), 1, ptr::null_mut()) } == 1, "out NULL");
        assert!(call(sh, 4, pk.as_ptr(), 1) == (2, ptr::null_mut()), "layout 4");
        assert!(call(sh, 0, pk.as_ptr(), 512) == (2, ptr::null_mut()), "an unknown mask bit (the first one above the acgmeme pack's 256)");
        assert!(call(sh, 0, pk.as_ptr(), PACK_ALL | 512) == (2, ptr::null_mut()), "an unknown mask bit beside the known ones");
        let bad_utf8 = CString::new(vec![0xffu8, 0xfe]).unwrap();
        assert!(call(sh, 0, bad_utf8.as_ptr(), 1) == (2, ptr::null_mut()), "packs_dir not UTF-8");
        // Mask 0 ignores packs_dir, even NULL.
        let (rc, e0) = call(sh, 0, ptr::null(), 0);
        assert!(rc == 0 && !e0.is_null() && types_nihao(e0), "mask 0, no packs_dir");
        unsafe { shanjie_engine_free(e0) };
        // The medical, legal, astro and acgmeme bits (32, 64, 128, 256) are known and accepted with the shipped packs folder.
        let (rc, e2) = call(sh, 0, pk.as_ptr(), 32 | 64 | 128 | 256);
        assert!(rc == 0 && types_nihao(e2), "the medical, legal, astro and acgmeme bits are accepted");
        unsafe { shanjie_engine_free(e2) };
        // A pack file that exists but is broken is 3; a missing one contributes nothing.
        let bad_packs = std::env::temp_dir().join(format!("shanjie-ffi-share-{}-badpack", std::process::id()));
        std::fs::create_dir_all(&bad_packs).unwrap();
        std::fs::write(bad_packs.join("acg-add.tsv"), "not a pack row\n").unwrap();
        let bp = cpath(&bad_packs);
        assert!(call(sh, 0, bp.as_ptr(), 1) == (3, ptr::null_mut()), "a broken pack file");
        let (rc, e1) = call(sh, 0, pk_none.as_ptr(), 31);
        assert!(rc == 0 && types_nihao(e1), "no pack files at all is the engine without packs");
        unsafe { shanjie_engine_free(e1) };
        std::fs::remove_dir_all(&bad_packs).unwrap();

        // The failure after the lexicon is built: the reading step (std-exempt.tsv gone). No engine, for mask 0 and for 29; once the file is
        // back the same handle builds, and the engine types.
        let exempt = dir.join(crate::engine::READING_EXEMPT_FILE);
        let keep = std::fs::read(&exempt).unwrap();
        std::fs::remove_file(&exempt).unwrap();
        for mask in [0, 29] {
            assert!(call(sh, 0, pk.as_ptr(), mask) == (3, ptr::null_mut()), "std-exempt.tsv gone, mask {mask}: code 3 and no engine");
        }
        std::fs::write(&exempt, keep).unwrap();
        for mask in [0, 29] {
            let (rc, e) = call(sh, 0, pk.as_ptr(), mask);
            assert!(rc == 0 && !e.is_null() && types_nihao(e), "the file is back, mask {mask}");
            unsafe { shanjie_engine_free(e) };
        }

        // Free the source: the handle still serves, and a free of NULL does nothing.
        unsafe { shanjie_engine_free(src) };
        let (rc, e) = call(sh, 0, pk.as_ptr(), 28);
        assert!(rc == 0 && types_nihao(e), "after the source is freed");
        unsafe { shanjie_engine_free(e) };
        unsafe { shanjie_shared_free(ptr::null_mut()) };

        // Another thread builds with the handle while this thread types on the source's successor.
        let src2 = source_engine(&dir, &packs, 29);
        let mut sh2 = sentinel_shared();
        assert!(unsafe { shanjie_engine_share(src2, &mut sh2) } == 0);
        let (shared_addr, pk2) = (sh2 as usize, pk.clone());
        let built = std::thread::spawn(move || {
            let mut out: *mut ShanjieEngine = ptr::null_mut();
            let rc = unsafe { shanjie_engine_new_shared(shared_addr as *const ShanjieShared, 0, pk2.as_ptr(), 28, &mut out) };
            (rc, out as usize)
        });
        for _ in 0..50 {
            assert!(types_nihao(src2), "the source types while the other thread builds");
        }
        let (rc, addr) = built.join().unwrap();
        let e = addr as *mut ShanjieEngine;
        assert!(rc == 0 && !e.is_null() && types_nihao(e), "the engine built on another thread types here");
        unsafe { shanjie_engine_free(e) };
        unsafe { shanjie_engine_free(src2) };
        unsafe { shanjie_shared_free(sh2) };
        unsafe { shanjie_shared_free(sh) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn sentinel_shared() -> *mut ShanjieShared {
        ptr::NonNull::dangling().as_ptr()
    }

    /// docs/spec/c-abi.md §5.4 through the C ABI: the codes, nothing half-built, the handle outliving the source, a build on another thread.
    #[test]
    fn share_and_new_shared_through_the_c_abi() {
        let (ok, out, err) = run_child("child_share", false);
        assert!(ok, "shared parts child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    // ---- partial half-width punctuation: set_half_punct ----

    fn half_punct(e: *mut ShanjieEngine, mask: u32) -> (i32, bool, i32, String, String) {
        let mut o: *mut ShanjieOutput = sentinel();
        let rc = unsafe { shanjie_engine_set_half_punct(e, mask, &mut o) };
        if o.is_null() {
            return (rc, true, 0, String::new(), String::new());
        }
        // SAFETY: test-only read of a live output.
        let r = unsafe {
            let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
            (rc, false, (*o).handled, s((*o).preedit), s((*o).commit))
        };
        unsafe { shanjie_output_free(o) };
        r
    }

    #[test]
    fn child_half_punct() {
        if !is_child("child_half_punct") {
            return;
        }
        use crate::engine::{HALF_PUNCT_ALL_MASK, HALF_PUNCT_DEFAULT_MASK, MOD_SHIFT};

        let dir = tiny_dir("half_punct", "ㄅㄚ 爸 -1.0\n".as_bytes());
        let e = new_engine(&dir, 0);

        let mut o: *mut ShanjieOutput = sentinel();
        assert!(unsafe { shanjie_engine_set_half_punct(ptr::null_mut(), 1, &mut o) } == 1 && o.is_null(), "engine NULL");
        assert!(unsafe { shanjie_engine_set_half_punct(e, 1, ptr::null_mut()) } == 1, "out NULL");

        for bad in [HALF_PUNCT_ALL_MASK + 1, u32::MAX] {
            let (rc, null, ..) = half_punct(e, bad);
            assert!(rc == 2 && null, "invalid mask");
        }

        // Default mask 0 leaves Shift+` producing full-width ～.
        let shift_grave = ShanjieKey { kind: CHAR, ch: '`' as u32, modifiers: MOD_SHIFT };
        let (rc, pre, commit) = send(e, shift_grave);
        assert!(rc == 0 && pre == "～" && commit.is_empty(), "default off");
        assert!(send(e, key(BACKSPACE, '\0')).0 == 0);

        let (rc, null, handled, pre, commit) = half_punct(e, HALF_PUNCT_DEFAULT_MASK);
        assert!(rc == 0 && !null && handled == 1 && pre.is_empty() && commit.is_empty(), "valid mask");

        // Invalid mask keeps HALF_PUNCT_DEFAULT_MASK intact.
        for bad in [HALF_PUNCT_ALL_MASK + 1, u32::MAX] {
            let (rc, null, ..) = half_punct(e, bad);
            assert!(rc == 2 && null, "invalid mask with state active");
        }

        let (rc, pre, commit) = send(e, shift_grave);
        assert!(rc == 0 && pre == "~" && commit.is_empty(), "Shift+` -> ~");
        assert!(send(e, key(BACKSPACE, '\0')).0 == 0);

        let (rc, null, handled, pre, commit) = half_punct(e, 0);
        assert!(rc == 0 && !null && handled == 1 && pre.is_empty() && commit.is_empty(), "restore 0");
        let (rc, pre, commit) = send(e, shift_grave);
        assert!(rc == 0 && pre == "～" && commit.is_empty(), "restored");

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn half_punct_through_the_c_abi() {
        let (ok, out, err) = run_child("child_half_punct", false);
        assert!(ok, "half_punct child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    /// `shanjie_engine_set_layout`: (code, `*out` is NULL, handled, preedit, commit).
    fn set_layout(e: *mut ShanjieEngine, layout: u32) -> (i32, bool, i32, String, String) {
        let mut o = std::ptr::dangling_mut::<ShanjieOutput>();
        let rc = unsafe { shanjie_engine_set_layout(e, layout, &mut o) };
        if o.is_null() {
            return (rc, true, 0, String::new(), String::new());
        }
        // SAFETY: test-only read of a live output.
        let r = unsafe {
            let s = |p| CStr::from_ptr(p).to_str().unwrap().to_string();
            (rc, false, (*o).handled, s((*o).preedit), s((*o).commit))
        };
        unsafe { shanjie_output_free(o) };
        r
    }

    #[test]
    fn child_set_layout() {
        if !is_child("child_set_layout") {
            return;
        }
        let dir = tiny_dir("set-layout", "\
ㄋㄧˇ 你 -1.5
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.0
".as_bytes());
        let e = new_engine(&dir, 0);
        let type_in = |keys: &str| keys.chars().map(|c| send(e, key(CHAR, c))).last().unwrap();
        let empty = (0, false, 1, String::new(), String::new());

        // Code 1: a NULL engine clears `*out`; a NULL out.
        assert!(set_layout(ptr::null_mut(), 1) == (1, true, 0, String::new(), String::new()));
        assert!(unsafe { shanjie_engine_set_layout(e, 1, ptr::null_mut()) } == 1);
        // Code 2: nothing changes, the composition included. The layout it has: code 0 and nothing changes either.
        assert!(type_in("su3").1 == "你");
        for bad in [4, u32::MAX] {
            assert!(set_layout(e, bad) == (2, true, 0, String::new(), String::new()));
        }
        assert!(set_layout(e, 0) == (0, false, 1, "你".into(), String::new()), "the current snapshot");
        assert!(type_in("cl3").1 == "你好", "still the composition of before");
        // Another layout: the composition is dropped, not committed, and the keys mean the new layout's symbols.
        for (layout, keys, close) in [(1, "ne3hz3", ENTER), (2, "nihk", SPACE), (0, "su3cl3", ENTER), (2, "nihk", SPACE), (1, "ne3hz3", ENTER)] {
            assert!(set_layout(e, layout) == empty, "layout {layout}: the empty snapshot");
            type_in(keys);
            let (rc, preedit, commit) = send(e, key(close, '\0'));
            assert!(rc == 0 && preedit.is_empty() && commit == "你好", "layout {layout}");
            type_in(&keys[..2]);
        }
        assert!(set_layout(e, 3) == empty);
        assert!(type_in("ni").1 == "ni", "the letters of Hanyu Pinyin");
        // Code 4 (injected panic after the change): NULL out, nothing left of the composition.
        ARMED.with(|a| a.set(true));
        assert!(set_layout(e, 0) == (4, true, 0, String::new(), String::new()));
        assert!(send(e, key(LEFT, '\0')).1.is_empty());
        // Freed while the thread of the last switch may still work.
        assert!(set_layout(e, 1).0 == 0 && set_layout(e, 2) == empty);
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_layout_through_the_c_abi() {
        let (ok, out, err) = run_child("child_set_layout", false);
        assert!(ok, "set_layout child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[test]
    fn child_flypy() {
        if !is_child("child_flypy") {
            return;
        }
        let dir = tiny_dir(
            "flypy",
            "\
ㄋㄧˇ 你 -1.5
ㄏㄠˇ 好 -1.4
ㄋㄧˇ-ㄏㄠˇ 你好 -1.0
".as_bytes(),
        );
        let dir_c = CString::new(dir.to_str().unwrap()).unwrap();
        let mut e: *mut ShanjieEngine = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 2, &mut e) }, 0);
        assert!(!e.is_null());

        let send_k = |ch: char, kind: u32| -> (i32, String, String, i32) {
            let mut o: *mut ShanjieOutput = ptr::null_mut();
            let k = ShanjieKey { kind, ch: ch as u32, modifiers: 0 };
            let rc = unsafe { shanjie_engine_key(e, k, &mut o) };
            assert_eq!(rc, 0);
            assert!(!o.is_null());
            let out = unsafe { &*o };
            let pre = unsafe { CStr::from_ptr(out.preedit) }.to_string_lossy().into_owned();
            let commit = unsafe { CStr::from_ptr(out.commit) }.to_string_lossy().into_owned();
            let sel = out.candidate_selected;
            unsafe { shanjie_output_free(o) };
            (rc, pre, commit, sel)
        };

        for ch in ['n', 'i', 'h', 'k'] {
            assert_eq!(send_k(ch, CHAR).0, 0);
        }
        let (rc, pre, commit, _) = send_k(' ', SPACE);
        assert_eq!(rc, 0);
        assert!(pre.is_empty());
        assert_eq!(commit, "你好");

        for ch in ['n', 'i', 'h', 'k'] {
            assert_eq!(send_k(ch, CHAR).0, 0);
        }
        let (rc, pre, commit, _) = send_k('\0', ENTER);
        assert_eq!(rc, 0);
        assert!(pre.is_empty());
        assert_eq!(commit, "nihk");

        // Switch to GB/T 34947-2017 (`scheme_id = 1`): `nihc` -> "你好".
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_scheme(e, 1, &mut o) }, 0);
        assert!(!o.is_null());
        unsafe { shanjie_output_free(o) };
        for ch in ['n', 'i', 'h', 'c'] {
            assert_eq!(send_k(ch, CHAR).0, 0);
        }
        let (rc, pre, commit, _) = send_k(' ', SPACE);
        assert_eq!(rc, 0);
        assert!(pre.is_empty());
        assert_eq!(commit, "你好");

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn flypy_through_the_c_abi() {
        let (ok, out, err) = run_child("child_flypy", false);
        assert!(ok, "flypy child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[test]
    fn child_shuangpin_r2_and_abi_guards() {
        if !is_child("child_shuangpin_r2_and_abi_guards") {
            return;
        }
        let dir = tiny_dir(
            "shuangpin-r2",
            "ㄋㄧˇ 你 -1.5\nㄏㄠˇ 好 -1.4\nㄋㄧˇ-ㄏㄠˇ 你好 -1.0\nㄅㄧㄥ 冰 -1.0\n".as_bytes(),
        );
        let dir_c = CString::new(dir.to_str().unwrap()).unwrap();
        let mut e: *mut ShanjieEngine = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_new(dir_c.as_ptr(), 2, &mut e) }, 0);
        assert!(!e.is_null());

        // Non-NULL sentinel proves `*out` is cleared even when `engine == NULL` or `data == NULL`.
        let mut dummy_val: usize = 0;
        let sentinel = (&mut dummy_val as *mut usize).cast::<ShanjieOutput>();

        let mut o = sentinel;
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_scheme(ptr::null_mut(), 0, &mut o) }, SHANJIE_ERR_NULL);
        assert!(o.is_null());
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_scheme(e, 0, ptr::null_mut()) }, SHANJIE_ERR_NULL);

        let mut o = sentinel;
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_scheme(e, 2, &mut o) }, SHANJIE_ERR_INVALID);
        assert!(o.is_null());

        let sample = b"{}";
        assert_eq!(unsafe { shanjie_shuangpin_validate(ptr::null(), 0) }, SHANJIE_ERR_NULL);
        assert_eq!(unsafe { shanjie_shuangpin_validate(ptr::null(), usize::MAX) }, SHANJIE_ERR_NULL);
        assert_eq!(unsafe { shanjie_shuangpin_validate(sample.as_ptr(), 0) }, SHANJIE_ERR_INVALID);
        assert_eq!(unsafe { shanjie_shuangpin_validate(sample.as_ptr(), crate::flypy::SCHEME_MAX_BYTES + 1) }, SHANJIE_ERR_INVALID);
        assert_eq!(unsafe { shanjie_shuangpin_validate(sample.as_ptr(), usize::MAX) }, SHANJIE_ERR_INVALID);

        let mut o = sentinel;
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_custom(ptr::null_mut(), sample.as_ptr(), sample.len(), &mut o) }, SHANJIE_ERR_NULL);
        assert!(o.is_null());
        let mut o = sentinel;
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_custom(e, ptr::null(), sample.len(), &mut o) }, SHANJIE_ERR_NULL);
        assert!(o.is_null());
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_custom(e, sample.as_ptr(), sample.len(), ptr::null_mut()) }, SHANJIE_ERR_NULL);
        let mut o = sentinel;
        assert_eq!(unsafe { shanjie_engine_set_shuangpin_custom(e, sample.as_ptr(), usize::MAX, &mut o) }, SHANJIE_ERR_INVALID);
        assert!(o.is_null());

        // Privacy R2 payloads carrying `R2MARKER` across all 4 formats (valid metadata & invalid inputs separated with exact expected codes).
        let cases: &[(&[u8], i32)] = &[
            // 1. vChewing JSON (valid metadata with R2MARKER -> 0; invalid unknown key with R2MARKER -> 2)
            (
                br#"{"rawID":"R2MARKER_id","rawTitle":"R2MARKER_title","initials":{"zh":"v","ch":"i","sh":"u"},"finals":{"ao":"k","ing":";"},"nullOnset":"o"}"#,
                SHANJIE_OK,
            ),
            (
                br#"{"rawID":"R2MARKER_bad","rawTitle":"R2MARKER_bad","R2MARKER_unknown":1,"initials":{},"finals":{},"nullOnset":"o"}"#,
                SHANJIE_ERR_INVALID,
            ),
            // 2. Shanjie Native JSON (valid -> 0; invalid body with R2MARKER -> 2)
            (
                r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"]}}"#.as_bytes(),
                SHANJIE_OK,
            ),
            (
                r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ"},"zero_starts":["o"],"pairs":{"ni":["R2MARKER_body"]}}"#.as_bytes(),
                SHANJIE_ERR_INVALID,
            ),
            // 3. Fcitx5 INI (valid comment/title with R2MARKER -> 0; invalid section with R2MARKER -> 2)
            (
                "# R2MARKER_comment\n[方案]\n方案名称=R2MARKER_ini\n[零声母标识]\n=o\n[声母]\nzh=v\n[韵母]\nao=k\n".as_bytes(),
                SHANJIE_OK,
            ),
            (
                "[R2MARKER_section]\na=b\n".as_bytes(),
                SHANJIE_ERR_INVALID,
            ),
            // 4. Rime YAML (valid metadata/comment with R2MARKER + valid rules -> 0; invalid rule/op with R2MARKER -> 2)
            (
                "schema:\n  name: R2MARKER_rime\n# R2MARKER_yaml_comment\nspeller:\n  algebra:\n    - xform/^zh/v/\n    - xform/^([bpmfdtnlgkhjqxrzcsywv])ao$/$1k/\n"
                    .as_bytes(),
                SHANJIE_OK,
            ),
            (
                "schema:\n  name: R2MARKER_rime\n# R2MARKER_yaml_comment\nspeller:\n  algebra:\n    - xform/R2MARKER_bad/x/\n    - R2MARKER_op/a/b/\n"
                    .as_bytes(),
                SHANJIE_ERR_INVALID,
            ),
        ];
        for &(p, expected_rc) in cases {
            assert_eq!(unsafe { shanjie_shuangpin_validate(p.as_ptr(), p.len()) }, expected_rc);
            let mut o = sentinel;
            let rc = unsafe { shanjie_engine_set_shuangpin_custom(e, p.as_ptr(), p.len(), &mut o) };
            assert_eq!(rc, expected_rc);
            if expected_rc == SHANJIE_OK {
                assert!(!o.is_null());
                unsafe { shanjie_output_free(o) };
            } else {
                assert!(o.is_null());
            }
        }

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shuangpin_r2_zero_leak_through_c_abi() {
        let (ok, out, err) = run_child("child_shuangpin_r2_and_abi_guards", false);
        assert!(ok, "shuangpin R2 child failed: {out}{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(!out.contains("R2MARKER") && !err.contains("R2MARKER"), "R2MARKER leaked to stdout/stderr");
        assert!(!out.contains("shanjie-ffi-") && !err.contains("shanjie-ffi-"), "a path leaked");
    }

    #[cfg(unix)]
    #[test]
    fn child_truncated_block_file_returns_internal_without_leak() {
        if !is_child("child_truncated_block_file_returns_internal_without_leak") {
            return;
        }
        let dir = tiny_dir("trunc-bc-secret-path", b"18 \xE5\x85\xAB -2\n");
        // Write valid lexicon row using real Zhuyin (`ㄅㄚ` = keys `1`, `8`, `space`) and synthetic SJLM0001 + SJCL0001.
        std::fs::write(dir.join("bopomola-data.txt"), "ㄅㄚ 八 -2\nㄆㄚ 怕 -2\n").unwrap();
        let lm_path = dir.join("bigram.sjlm");
        let cls_path = dir.join("classes.sjc");

        // Build minimal valid SJLM0001 with vocab ["<s>", "</s>", "八", "怕"] (UTF-8 ascending: E5 85 AB < E6 80 95).
        let mut model = Vec::new();
        model.extend_from_slice(b"SJLM0001");
        model.extend_from_slice(&4u32.to_le_bytes()); // V = 4
        model.extend_from_slice(&20u64.to_le_bytes()); // N = 20
        model.extend_from_slice(&1u64.to_le_bytes()); // eos_total = 1
        model.extend_from_slice(&0.75f64.to_le_bytes()); // D = 0.75
        for w in ["<s>", "</s>", "八", "怕"] {
            model.extend_from_slice(&(w.len() as u16).to_le_bytes());
            model.extend_from_slice(w.as_bytes());
        }
        for u in [0u64, 0, 10, 10] {
            model.extend_from_slice(&u.to_le_bytes());
        }
        model.extend_from_slice(&0u32.to_le_bytes()); // C = 0
        model.extend_from_slice(&0u32.to_le_bytes()); // off = [0]
        model.extend_from_slice(&0u32.to_le_bytes()); // E = 0
        std::fs::write(&lm_path, &model).unwrap();

        let classes = crate::lm::test_classes(
            &model,
            1,
            0.1,
            &[0xFFFF, 0xFFFF, 0, 0],
            &[1.0, 1.0, 0.5, 0.5],
            &[0.25; 16],
        );
        std::fs::write(&cls_path, &classes).unwrap();

        let e = new_engine(&dir, 0);
        let c_lm = CString::new(lm_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { shanjie_engine_load_lm(e, c_lm.as_ptr()) }, SHANJIE_OK, "load_lm");

        // Externally truncate bigram.sjlm and drop BlockCache so the next decode fails closed with a static panic.
        std::fs::OpenOptions::new().write(true).open(&lm_path).unwrap().set_len(0).unwrap();
        crate::block_cache::purge_all();

        let mut o = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_key(e, key(CHAR, '1'), &mut o) }, SHANJIE_OK);
        unsafe { shanjie_output_free(o) };
        let mut o = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_key(e, key(CHAR, '8'), &mut o) }, SHANJIE_OK);
        unsafe { shanjie_output_free(o) };

        let mut o = 1usize as *mut ShanjieOutput;
        let rc = unsafe { shanjie_engine_key(e, key(SPACE, ' '), &mut o) };
        assert_eq!(rc, SHANJIE_ERR_INTERNAL, "truncated BlockFile panic must map to SHANJIE_ERR_INTERNAL (4)");
        assert!(o.is_null(), "output pointer must be nulled on SHANJIE_ERR_INTERNAL");

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn truncated_block_file_r2_returns_internal_without_leak() {
        let (ok, out, err) = run_child("child_truncated_block_file_returns_internal_without_leak", false);
        assert!(ok, "truncated BlockFile R2 child failed:\nstdout:\n{out}\nstderr:\n{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(err.trim().is_empty(), "silent panic hook must emit zero bytes to stderr, got: {err}");
        assert!(!out.contains("trunc-bc-secret-path") && !err.contains("trunc-bc-secret-path"), "path leaked");
        assert!(!out.contains("bigram.sjlm") && !err.contains("bigram.sjlm"), "filename leaked");
        assert!(!out.contains("八") && !err.contains("八"), "user content leaked");
    }

    #[cfg(unix)]
    #[test]
    fn child_truncated_and_corrupted_v2_block_file_returns_internal_without_leak() {
        if !is_child("child_truncated_and_corrupted_v2_block_file_returns_internal_without_leak") {
            return;
        }
        let dir = tiny_dir("trunc-v2-secret-path", b"18 \xE5\x85\xAB -2\n");
        std::fs::write(dir.join("bopomola-data.txt"), "ㄅㄚ 八 -2\nㄆㄚ 怕 -2\n").unwrap();

        // Build minimal valid SJLM0002 with vocab ["<s>", "</s>", "八", "怕"] and non-empty context <s> -> 八, 怕.
        let v2_model = crate::lm::tests::lm_v2_bytes_full(
            &["<s>", "</s>", "八", "怕"],
            &[0, 0, 10, 10],
            20,
            1,
            0.75,
            &[(0, 10, &[(2, 4), (3, 3)])],
        );
        let classes = crate::lm::test_classes(
            &v2_model,
            1,
            0.1,
            &[0xFFFF, 0xFFFF, 0, 0],
            &[1.0, 1.0, 0.5, 0.5],
            &[0.25; 16],
        );

        let trigger_internal = |eng: *mut ShanjieEngine, label: &str| {
            let mut hit_internal = false;
            for k in [key(CHAR, '1'), key(CHAR, '8'), key(SPACE, ' ')] {
                let mut o = 1usize as *mut ShanjieOutput;
                let rc = unsafe { shanjie_engine_key(eng, k, &mut o) };
                if rc == SHANJIE_ERR_INTERNAL {
                    assert!(o.is_null(), "{label}: output pointer must be nulled on SHANJIE_ERR_INTERNAL");
                    hit_internal = true;
                    break;
                }
                assert_eq!(rc, SHANJIE_OK, "{label}: unexpected rc {rc}");
                unsafe { shanjie_output_free(o) };
            }
            assert!(hit_internal, "{label}: must return SHANJIE_ERR_INTERNAL (4)");
        };

        // Case 1: External truncation of SJLM0002.
        let lm_path = dir.join("bigram.sjlm");
        let cls_path = dir.join("classes.sjc");
        std::fs::write(&lm_path, &v2_model).unwrap();
        std::fs::write(&cls_path, &classes).unwrap();

        let e = new_engine(&dir, 0);
        let c_lm = CString::new(lm_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { shanjie_engine_load_lm(e, c_lm.as_ptr()) }, SHANJIE_OK, "load_lm v2");

        std::fs::OpenOptions::new().write(true).open(&lm_path).unwrap().set_len(0).unwrap();
        crate::block_cache::purge_all();
        trigger_internal(e, "truncated V2");
        unsafe { shanjie_engine_free(e) };

        // Case 2: Mid-use in-place corruption of SJLM0002 (corrupt body bytes -> triggers SEC-SJLM2-02 io_panic()).
        let lm_path2 = dir.join("bigram-corrupt.sjlm");
        std::fs::write(&lm_path2, &v2_model).unwrap();
        let e2 = new_engine(&dir, 0);
        let c_lm2 = CString::new(lm_path2.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { shanjie_engine_load_lm(e2, c_lm2.as_ptr()) }, SHANJIE_OK, "load_lm v2 #2");

        let mut bad = v2_model.clone();
        for b in &mut bad[96..] {
            *b = 0xFF;
        }
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(&lm_path2).unwrap();
            f.write_all(&bad).unwrap();
            f.sync_all().unwrap();
        }
        crate::block_cache::purge_all();
        trigger_internal(e2, "corrupted V2");
        unsafe { shanjie_engine_free(e2) };

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn truncated_and_corrupted_v2_block_file_r2_returns_internal_without_leak() {
        let (ok, out, err) = run_child("child_truncated_and_corrupted_v2_block_file_returns_internal_without_leak", false);
        assert!(ok, "V2 R2 child failed:\nstdout:\n{out}\nstderr:\n{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(err.trim().is_empty(), "silent panic hook must emit zero bytes to stderr, got: {err}");
        assert!(!out.contains("trunc-v2-secret-path") && !err.contains("trunc-v2-secret-path"), "path leaked");
        assert!(!out.contains("bigram.sjlm") && !err.contains("bigram.sjlm"), "filename leaked");
        assert!(!out.contains("bigram-corrupt.sjlm") && !err.contains("bigram-corrupt.sjlm"), "filename leaked");
        assert!(!out.contains("八") && !err.contains("八"), "user content leaked");
        assert!(!out.contains("怕") && !err.contains("怕"), "user content leaked");
    }

    /// SEC-3A-03: `shanjie_engine_trim_memory` returns 1 on NULL, 0 on valid engine, and on panic
    /// returns 4 silently (R2) WITHOUT calling `discard(engine)` (composition stays intact).
    #[test]
    fn child_trim_memory_ffi_null_valid_and_panic_preserves_composition() {
        if !is_child("child_trim_memory_ffi_null_valid_and_panic_preserves_composition") {
            return;
        }
        assert_eq!(unsafe { shanjie_engine_trim_memory(ptr::null_mut()) }, SHANJIE_ERR_NULL);

        let dir = tiny_dir("trim-ffi", "ㄒㄧㄣ 鑫 -1.0\nㄅㄣ 犇 -1.0\n".as_bytes());
        let e = new_engine(&dir, 0);
        // Idle trim returns 0.
        assert_eq!(unsafe { shanjie_engine_trim_memory(e) }, SHANJIE_OK);

        // Compose MARKER (`鑫犇` via `v u p space 1 p space`).
        for k in [key(CHAR, 'v'), key(CHAR, 'u'), key(CHAR, 'p'), key(SPACE, ' '), key(CHAR, '1'), key(CHAR, 'p'), key(SPACE, ' ')] {
            let mut o = ptr::null_mut();
            assert_eq!(unsafe { shanjie_engine_key(e, k, &mut o) }, SHANJIE_OK);
            unsafe { shanjie_output_free(o) };
        }
        // Normal mid-composition trim succeeds.
        assert_eq!(unsafe { shanjie_engine_trim_memory(e) }, SHANJIE_OK);

        // Armed panic inside trim_memory returns SHANJIE_ERR_INTERNAL (4) WITHOUT discarding composition.
        ARMED.with(|a| a.set(true));
        let rc = unsafe { shanjie_engine_trim_memory(e) };
        assert_eq!(rc, SHANJIE_ERR_INTERNAL, "panic inside trim_memory must return 4");

        // Pressing Enter immediately commits the intact MARKER (proving `discard` was NOT called).
        let mut o = ptr::null_mut();
        assert_eq!(unsafe { shanjie_engine_key(e, key(ENTER, '\0'), &mut o) }, SHANJIE_OK);
        assert!(!o.is_null());
        let committed = unsafe { CStr::from_ptr((*o).commit).to_str().unwrap().to_string() };
        unsafe { shanjie_output_free(o) };
        assert_eq!(committed, MARKER, "SEC-3A-03: rc == 4 from trim_memory must NOT discard composition");

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn trim_memory_ffi_null_valid_and_panic_preserves_composition() {
        let (ok, out, err) = run_child("child_trim_memory_ffi_null_valid_and_panic_preserves_composition", false);
        assert!(ok, "trim_memory FFI child failed:\nstdout:\n{out}\nstderr:\n{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(err.trim().is_empty(), "silent panic hook must emit zero bytes to stderr, got: {err}");
        assert!(!out.contains(MARKER) && !err.contains(MARKER), "MARKER leaked");
    }

    /// SEC-3A-02: post-load truncation of `lexicon-core.sjlx` (`CoreBytes::Cached`) fails closed
    /// at the C ABI boundary with `SHANJIE_ERR_INTERNAL` (4), `*out == NULL`, and zero path or
    /// user-input leakage on stdout/stderr (R2).
    #[cfg(unix)]
    #[test]
    fn child_truncated_lexicon_core_sjlx_returns_internal_without_leak() {
        if !is_child("child_truncated_lexicon_core_sjlx_returns_internal_without_leak") {
            return;
        }
        let dir = tiny_dir("trunc-sjlx-secret-path", b"");
        std::fs::write(dir.join("bopomola-data.txt"), "ㄅㄚ 八 -2\nㄆㄚ 怕 -2\n").unwrap();
        let bin = dir.join(crate::engine::LEXICON_BIN_FILE);
        let img = crate::lexbin::build_image(&dir).unwrap();
        crate::lexbin::write_atomic(&bin, &img).unwrap();

        let e = new_engine(&dir, 0);
        // Truncate lexicon-core.sjlx to 0 bytes and purge BlockCache.
        std::fs::OpenOptions::new().write(true).open(&bin).unwrap().set_len(0).unwrap();
        crate::block_cache::purge_all();

        let mut hit_internal = false;
        for k in [key(CHAR, '1'), key(CHAR, '8'), key(SPACE, ' ')] {
            let mut o = 1usize as *mut ShanjieOutput;
            let rc = unsafe { shanjie_engine_key(e, k, &mut o) };
            if rc == SHANJIE_ERR_INTERNAL {
                assert!(o.is_null(), "output pointer must be nulled on SHANJIE_ERR_INTERNAL");
                hit_internal = true;
                break;
            }
            assert_eq!(rc, SHANJIE_OK, "unexpected rc {rc}");
            unsafe { shanjie_output_free(o) };
        }
        assert!(hit_internal, "truncated lexicon-core.sjlx must return SHANJIE_ERR_INTERNAL (4)");

        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn truncated_lexicon_core_sjlx_r2_returns_internal_without_leak() {
        let (ok, out, err) = run_child("child_truncated_lexicon_core_sjlx_returns_internal_without_leak", false);
        assert!(ok, "truncated lexicon-core.sjlx R2 child failed:\nstdout:\n{out}\nstderr:\n{err}");
        assert!(out.contains("1 passed"), "child test actually ran");
        assert!(err.trim().is_empty(), "silent panic hook must emit zero bytes to stderr, got: {err}");
        assert!(!out.contains("trunc-sjlx-secret-path") && !err.contains("trunc-sjlx-secret-path"), "path leaked");
        assert!(!out.contains("lexicon-core.sjlx") && !err.contains("lexicon-core.sjlx"), "filename leaked");
        assert!(!out.contains("八") && !err.contains("八"), "user content leaked");
    }

    #[test]
    fn insert_symbol_ffi_bounds_null_invalid_and_emoji() {
        let dir = tiny_dir("insert-symbol-ffi", "ㄅㄚ 八 -2\n".as_bytes());
        let e = new_engine(&dir, 0);
        let sentinel = 1usize as *mut ShanjieOutput;

        // 1. NULL checks (and *out nulled whenever out != NULL).
        let mut o = sentinel;
        // SAFETY: `o` is a valid out-pointer; `shanjie_engine_insert_symbol` rejects NULL `engine`
        // and writes NULL to `out` without dereferencing the sentinel value in `o`.
        assert_eq!(unsafe { shanjie_engine_insert_symbol(ptr::null_mut(), b",".as_ptr(), 1, &mut o) }, SHANJIE_ERR_NULL);
        assert!(o.is_null());
        o = sentinel;
        // SAFETY: `e` is a live engine handle and `o` is a valid out-pointer; NULL `utf8` is rejected
        // before any read and `out` is cleared to NULL without dereferencing `sentinel`.
        assert_eq!(unsafe { shanjie_engine_insert_symbol(e, ptr::null(), 1, &mut o) }, SHANJIE_ERR_NULL);
        assert!(o.is_null());
        // SAFETY: `e` and `b","` are valid; NULL `out` is rejected before writing.
        assert_eq!(unsafe { shanjie_engine_insert_symbol(e, b",".as_ptr(), 1, ptr::null_mut()) }, SHANJIE_ERR_NULL);

        // 2. len == 0, len == 33, len == usize::MAX rejected strictly BEFORE slice::from_raw_parts (zero UB).
        for bad_len in [0usize, 33, usize::MAX] {
            o = sentinel;
            // SAFETY: `len == 0 || len > 32` is rejected prior to forming any slice from `utf8`,
            // so `b"!"` is never over-read and `sentinel` is overwritten with NULL without dereference.
            let rc = unsafe { shanjie_engine_insert_symbol(e, b"!".as_ptr(), bad_len, &mut o) };
            assert_eq!(rc, SHANJIE_ERR_INVALID, "len={bad_len} must return SHANJIE_ERR_INVALID");
            assert!(o.is_null());
        }

        // 3. Invalid UTF-8, > 8 scalars, C0, DEL, C1 (U+0085), U+2028, U+2029, BiDi (U+202E, U+2066).
        let invalid_cases: [&[u8]; 10] = [
            &[0xFF, 0xFE],
            b"123456789",
            b"\x00",
            b"\n",
            b"\x7F",
            "\u{0085}".as_bytes(),
            "\u{2028}".as_bytes(),
            "\u{2029}".as_bytes(),
            "\u{202E}".as_bytes(),
            "\u{2066}".as_bytes(),
        ];
        for bytes in invalid_cases {
            o = sentinel;
            // SAFETY: `bytes` is a live slice of `bytes.len() <= 32` bytes and `o` is a valid out-pointer;
            // invalid input writes NULL to `out` without dereferencing `sentinel`.
            let rc = unsafe { shanjie_engine_insert_symbol(e, bytes.as_ptr(), bytes.len(), &mut o) };
            assert_eq!(rc, SHANJIE_ERR_INVALID, "invalid symbol bytes must return SHANJIE_ERR_INVALID");
            assert!(o.is_null());
        }

        // 4. Valid full-width comma and surrogate-pair emoji (😀) commit cleanly in S0.
        for sym in ["，", "😀", "⋯"] {
            o = ptr::null_mut();
            // SAFETY: `e` is live, `sym` is valid UTF-8 with length in `1..=32`, and `o` is a valid out-pointer.
            let rc = unsafe { shanjie_engine_insert_symbol(e, sym.as_ptr(), sym.len(), &mut o) };
            assert_eq!(rc, SHANJIE_OK);
            assert!(!o.is_null());
            // SAFETY: `o` was returned by `shanjie_engine_insert_symbol` with `SHANJIE_OK`; its `commit` and
            // `preedit` fields are valid NUL-terminated UTF-8 C strings until `shanjie_output_free(o)` below.
            let commit = unsafe { CStr::from_ptr((*o).commit).to_str().unwrap().to_string() };
            let preedit = unsafe { CStr::from_ptr((*o).preedit).to_str().unwrap().to_string() };
            assert_eq!(commit, sym);
            assert!(preedit.is_empty());
            // SAFETY: `o` is freed exactly once after reading its fields.
            unsafe { shanjie_output_free(o) };
        }

        // SAFETY: `e` is freed exactly once at the end of the test.
        unsafe { shanjie_engine_free(e) };
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn child_user_words_import_ffi_boundary_and_validation() {
        if !is_child("child_user_words_import_ffi_boundary_and_validation") {
            return;
        }
        let (dir, _store, e) = user_words("import-boundary", None);
        assert_eq!(open_user_words(e, &_store), SHANJIE_OK);
        let sentinel = 1usize as *mut ShanjieUserWordsImportResult;
        let mut out = sentinel;

        // 1. NULL pointers -> 1, *out set to NULL.
        let sample = b"\xe3\x84\x95\xe3\x84\x8e\xe3\x84\x8b\t\xe9\x96\xb1\xe5\xbf\x83";
        // SAFETY: invalid pointers rejected before any dereference.
        unsafe {
            assert_eq!(shanjie_engine_user_words_import(ptr::null_mut(), sample.as_ptr(), sample.len(), 0, 0, 1, &mut out), SHANJIE_ERR_NULL);
            assert!(out.is_null());
            out = sentinel;
            assert_eq!(shanjie_engine_user_words_import(e, ptr::null(), sample.len(), 0, 0, 1, &mut out), SHANJIE_ERR_NULL);
            assert!(out.is_null());
            assert_eq!(shanjie_engine_user_words_import(e, sample.as_ptr(), sample.len(), 0, 0, 1, ptr::null_mut()), SHANJIE_ERR_NULL);
            // free(NULL) is a no-op.
            shanjie_user_words_import_free(ptr::null_mut());
        }

        // 2. Out-of-bounds lengths & invalid enums -> 2, *out set to NULL before slicing.
        for bad_len in [0usize, crate::user_words::MAX_BYTES as usize + 1, usize::MAX] {
            out = sentinel;
            // SAFETY: rejected before `from_raw_parts`.
            let rc = unsafe { shanjie_engine_user_words_import(e, sample.as_ptr(), bad_len, 0, 0, 1, &mut out) };
            assert_eq!(rc, SHANJIE_ERR_INVALID, "bad_len={bad_len}");
            assert!(out.is_null());
        }
        for (fmt, col, dry) in [(3, 0, 0), (0, 3, 0), (0, 0, 2), (99, 0, 0)] {
            out = sentinel;
            let rc = unsafe { shanjie_engine_user_words_import(e, sample.as_ptr(), sample.len(), fmt, col, dry, &mut out) };
            assert_eq!(rc, SHANJIE_ERR_INVALID);
            assert!(out.is_null());
        }

        // 3. Invalid UTF-8 & embedded NUL -> 2, *out set to NULL.
        for bad_bytes in [&[0xFFu8, 0xFE][..], b"ab\x00cd", b"\xEF\xBB\xBFab\x00cd"] {
            out = sentinel;
            let rc = unsafe { shanjie_engine_user_words_import(e, bad_bytes.as_ptr(), bad_bytes.len(), 0, 0, 1, &mut out) };
            assert_eq!(rc, SHANJIE_ERR_INVALID);
            assert!(out.is_null());
        }

        // 4. 1 MiB unclosed quote, multi-line quoted field, 500k short invalid lines -> bounded, error_count <= 64.
        let mut big_quote = vec![b'"'];
        big_quote.resize(crate::user_words::MAX_BYTES as usize, b'a');
        out = ptr::null_mut();
        let rc = unsafe { shanjie_engine_user_words_import(e, big_quote.as_ptr(), big_quote.len(), 2, 1, 1, &mut out) };
        assert_eq!(rc, SHANJIE_OK);
        unsafe {
            assert_eq!((*out).valid_new, 0);
            assert_eq!((*out).invalid, 1);
            assert_eq!((*out).error_count, 1);
            assert_eq!((*(*out).errors).reason_code, crate::user_words::IMPORT_ERR_RECORD_TOO_LONG);
            shanjie_user_words_import_free(out);
        }

        let multiline = b"\"\xe3\x84\x95\xe3\x84\x8e\n\xe9\x96\xb1\xe5\xbf\x83\"\n";
        out = ptr::null_mut();
        let rc = unsafe { shanjie_engine_user_words_import(e, multiline.as_ptr(), multiline.len(), 2, 1, 1, &mut out) };
        assert_eq!(rc, SHANJIE_OK);
        unsafe {
            assert_eq!((*out).invalid, 2);
            assert_eq!((*out).error_count, 2);
            assert_eq!((*(*out).errors).reason_code, crate::user_words::IMPORT_ERR_MALFORMED_QUOTE);
            shanjie_user_words_import_free(out);
        }

        let many_invalid = "x\n".repeat(500_000);
        out = ptr::null_mut();
        let rc = unsafe { shanjie_engine_user_words_import(e, many_invalid.as_ptr(), many_invalid.len(), 2, 1, 1, &mut out) };
        assert_eq!(rc, SHANJIE_OK);
        unsafe {
            assert_eq!((*out).invalid, 500_000);
            assert_eq!((*out).error_count, crate::user_words::IMPORT_MAX_ERRORS as u32);
            assert_eq!((*out).applied, 0);
            shanjie_user_words_import_free(out);
        }

        // 5. Formula injection, BiDi, C0/C1/DEL, unmapped compatibility ideographs -> rejected with numeric reason_code.
        let nasty = "=CMD|' /C calc'!A0,ㄆㄚ\n\u{202E}閱心,ㄆㄚ ㄆㄚ\n\u{F900}心,ㄆㄚ ㄆㄚ\n\u{0007}心,ㄆㄚ ㄆㄚ\n\u{007F}心,ㄆㄚ ㄆㄚ\n";
        out = ptr::null_mut();
        let rc = unsafe { shanjie_engine_user_words_import(e, nasty.as_ptr(), nasty.len(), 2, 2, 0, &mut out) };
        assert_eq!(rc, SHANJIE_OK);
        unsafe {
            assert_eq!((*out).valid_new, 0);
            assert_eq!((*out).invalid, 5);
            assert_eq!((*out).applied, 0);
            shanjie_user_words_import_free(out);
        }

        // 6. Auto-detection (header, headerless rw, headerless wr), FA0C/5140 dedupe, mixed valid+invalid.
        let csv_hdr = "word,reading\n閱心,ㄩㄝˋ ㄒㄧㄣ\n\u{FA0C}心,ㄩㄝˋ ㄒㄧㄣ\n\u{5140}心,ㄩㄝˋ ㄒㄧㄣ\n=bad,bad\n";
        let mut e2 = ptr::null_mut();
        let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon");
        let dc = CString::new(data_dir.to_str().unwrap()).unwrap();
        let store_real = std::env::temp_dir().join(format!("shanjie-imp-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_real);
        let sc = CString::new(store_real.to_str().unwrap()).unwrap();
        unsafe {
            assert_eq!(shanjie_engine_new(dc.as_ptr(), 0, &mut e2), SHANJIE_OK);
            assert_eq!(shanjie_engine_user_words_open(e2, sc.as_ptr()), SHANJIE_OK);
            out = ptr::null_mut();
            assert_eq!(shanjie_engine_user_words_import(e2, csv_hdr.as_ptr(), csv_hdr.len(), 0, 0, 1, &mut out), SHANJIE_OK);
            assert_eq!((*out).valid_new, 2);
            assert_eq!((*out).duplicate, 1);
            assert_eq!((*out).invalid, 1);
            assert_eq!((*out).applied, 0);
            shanjie_user_words_import_free(out);
            assert!(!store_real.join("userwords.tsv").exists(), "dry_run=1 must not create file");

            out = ptr::null_mut();
            assert_eq!(shanjie_engine_user_words_import(e2, csv_hdr.as_ptr(), csv_hdr.len(), 0, 0, 0, &mut out), SHANJIE_OK);
            assert_eq!((*out).valid_new, 2);
            assert_eq!((*out).duplicate, 1);
            assert_eq!((*out).invalid, 1);
            assert_eq!((*out).applied, 1);
            shanjie_user_words_import_free(out);
            let disk = std::fs::read_to_string(store_real.join("userwords.tsv")).unwrap();
            assert!(disk.contains("閱心") && disk.contains("兀心") && !disk.contains("=bad"));
            shanjie_engine_free(e2);
        }
        let _ = std::fs::remove_dir_all(&store_real);

        // 7. Headerless reading,word & word,reading auto-detect.
        let store2 = std::env::temp_dir().join(format!("shanjie-imp-auto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store2);
        let sc2 = CString::new(store2.to_str().unwrap()).unwrap();
        unsafe {
            assert_eq!(shanjie_engine_new(dc.as_ptr(), 0, &mut e2), SHANJIE_OK);
            assert_eq!(shanjie_engine_user_words_open(e2, sc2.as_ptr()), SHANJIE_OK);
            let rw = "ㄩㄝˋ ㄒㄧㄣ,閱心\n";
            out = ptr::null_mut();
            assert_eq!(shanjie_engine_user_words_import(e2, rw.as_ptr(), rw.len(), 0, 0, 1, &mut out), SHANJIE_OK);
            assert_eq!((*out).valid_new, 1);
            shanjie_user_words_import_free(out);
            let wr = "閱心,ㄩㄝˋ ㄒㄧㄣ\n";
            out = ptr::null_mut();
            assert_eq!(shanjie_engine_user_words_import(e2, wr.as_ptr(), wr.len(), 0, 0, 1, &mut out), SHANJIE_OK);
            assert_eq!((*out).valid_new, 1);
            shanjie_user_words_import_free(out);
            shanjie_engine_free(e2);
        }
        let _ = std::fs::remove_dir_all(&store2);

        unsafe { shanjie_engine_free(e) };
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&_store);
    }

    #[test]
    fn user_words_import_ffi_boundary_and_validation() {
        let (ok, out, err) = run_child("child_user_words_import_ffi_boundary_and_validation", false);
        assert!(ok, "child failed: stdout={out} stderr={err}");
        assert!(err.is_empty(), "stderr not silent: {err}");
    }

    #[test]
    fn child_import_and_inspect_r2_panic_preserves_composition() {
        if !is_child("child_import_and_inspect_r2_panic_preserves_composition") {
            return;
        }
        let (dir, _store, e) = user_words("r2-imp-insp", None);
        // Start an active composition before panicking.
        let mut o = ptr::null_mut();
        unsafe {
            assert_eq!(shanjie_engine_key(e, key(1, 'v'), &mut o), SHANJIE_OK);
            shanjie_output_free(o);
            o = ptr::null_mut();
            assert_eq!(shanjie_engine_key(e, key(1, 'u'), &mut o), SHANJIE_OK);
            shanjie_output_free(o);
        }
        let canary = "R2MARKER\tR2MARKER";
        let mut imp_out = 1usize as *mut ShanjieUserWordsImportResult;
        ARMED.with(|a| a.set(true));
        let rc = unsafe { shanjie_engine_user_words_import(e, canary.as_ptr(), canary.len(), 0, 0, 1, &mut imp_out) };
        assert_eq!(rc, SHANJIE_ERR_INTERNAL);
        assert!(imp_out.is_null());

        // Composition MUST NOT be discarded after code 4 from import.
        let mut insp_out = 1usize as *mut ShanjieInspectResult;
        ARMED.with(|a| a.set(true));
        let rc2 = unsafe { shanjie_engine_inspect_reading(e, b"R2MARKER".as_ptr(), 8, ptr::null(), 0, &mut insp_out) };
        assert_eq!(rc2, SHANJIE_ERR_INTERNAL);
        assert!(insp_out.is_null());

        // Verify composition is still intact (not discarded).
        o = ptr::null_mut();
        unsafe {
            assert_eq!(shanjie_engine_reset(e, 0, &mut o), SHANJIE_OK);
            let committed = CStr::from_ptr((*o).commit).to_str().unwrap().to_string();
            assert!(!committed.is_empty(), "code 4 on import/inspect must not discard composition");
            shanjie_output_free(o);
            shanjie_engine_free(e);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&_store);
    }

    #[test]
    fn import_and_inspect_r2_subprocess_silent() {
        let (ok, out, err) = run_child("child_import_and_inspect_r2_panic_preserves_composition", false);
        assert!(ok, "child failed: stdout={out} stderr={err}");
        assert!(!out.contains("R2MARKER") && !err.contains("R2MARKER"), "R2 canary leaked: stdout={out} stderr={err}");
        assert!(err.is_empty(), "stderr not silent: {err}");
    }

    #[test]
    fn child_inspect_ffi_boundary_and_wipe() {
        if !is_child("child_inspect_ffi_boundary_and_wipe") {
            return;
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lexicon");
        let dc = CString::new(dir.to_str().unwrap()).unwrap();
        let mut e = ptr::null_mut();
        unsafe { assert_eq!(shanjie_engine_new(dc.as_ptr(), 0, &mut e), SHANJIE_OK) };
        let sentinel = 1usize as *mut ShanjieInspectResult;
        let mut out = sentinel;

        // 1. NULL checks -> 1, *out == NULL, free(NULL) no-op.
        let q = "ㄧˋ ㄕㄡˇ";
        unsafe {
            assert_eq!(shanjie_engine_inspect_reading(ptr::null(), q.as_ptr(), q.len(), ptr::null(), 0, &mut out), SHANJIE_ERR_NULL);
            assert!(out.is_null());
            out = sentinel;
            assert_eq!(shanjie_engine_inspect_reading(e, ptr::null(), q.len(), ptr::null(), 0, &mut out), SHANJIE_ERR_NULL);
            assert!(out.is_null());
            out = sentinel;
            assert_eq!(shanjie_engine_inspect_reading(e, q.as_ptr(), q.len(), ptr::null(), 3, &mut out), SHANJIE_ERR_NULL);
            assert!(out.is_null());
            assert_eq!(shanjie_engine_inspect_reading(e, q.as_ptr(), q.len(), ptr::null(), 0, ptr::null_mut()), SHANJIE_ERR_NULL);
            shanjie_inspect_free(ptr::null_mut());
        }

        // 2. Oversized query_len/left_len/usize::MAX/invalid UTF-8/embedded NUL -> 2.
        for (ql, ll) in [(0, 0), (129, 0), (usize::MAX, 0), (q.len(), 65), (q.len(), usize::MAX)] {
            out = sentinel;
            let rc = unsafe { shanjie_engine_inspect_reading(e, q.as_ptr(), ql, q.as_ptr(), ll, &mut out) };
            assert_eq!(rc, SHANJIE_ERR_INVALID);
            assert!(out.is_null());
        }
        for bad in [&[0xFFu8, 0xFE][..], b"a\x00b"] {
            out = sentinel;
            let rc = unsafe { shanjie_engine_inspect_reading(e, bad.as_ptr(), bad.len(), ptr::null(), 0, &mut out) };
            assert_eq!(rc, SHANJIE_ERR_INVALID);
            assert!(out.is_null());
        }

        // 3. No LM -> SHANJIE_ERR_LOAD (3).
        out = sentinel;
        unsafe {
            assert_eq!(shanjie_engine_inspect_reading(e, q.as_ptr(), q.len(), ptr::null(), 0, &mut out), SHANJIE_ERR_LOAD);
            assert!(out.is_null());
        }

        // 4. Load LM, query, verify memory wipe via FREED hook.
        let lm_path = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data/lm/bigram.sjlm");
        let lmc = CString::new(lm_path.to_str().unwrap()).unwrap();
        unsafe { assert_eq!(shanjie_engine_load_lm(e, lmc.as_ptr()), SHANJIE_OK) };

        FREED.with_borrow_mut(Vec::clear);
        out = ptr::null_mut();
        unsafe {
            assert_eq!(shanjie_engine_inspect_reading(e, q.as_ptr(), q.len(), ptr::null(), 0, &mut out), SHANJIE_OK);
            assert!(!out.is_null());
            assert_eq!((*out).group_count, 1);
            assert!((*(*out).groups).candidate_count > 0);
            shanjie_inspect_free(out);
        }
        FREED.with_borrow(|buf| {
            assert!(!buf.is_empty(), "inspect flat buffer must be passed to wipe_text");
            assert!(buf.iter().all(|&b| b == 0), "freed inspect buffer must be zeroed");
        });

        unsafe { shanjie_engine_free(e) };
    }

    #[test]
    fn inspect_ffi_boundary_and_wipe() {
        let (ok, out, err) = run_child("child_inspect_ffi_boundary_and_wipe", false);
        assert!(ok, "child failed: stdout={out} stderr={err}");
        assert!(err.is_empty(), "stderr not silent: {err}");
    }
}
