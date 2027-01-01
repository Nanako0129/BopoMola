//! The host's one engine (docs/spec/windows-tip.md §5.2 and §5.3; WIN-W1 §1.3). One engine behind
//! one lock (`SHARED`); its owner is assigned by the host as `(connection id, ctx)`, so a client's `ctx`
//! means nothing on any other connection. Only the core's C ABI is used.
//!
//! Non-blocking hot-swap and UAF safety (WIN-W1 §1.3, W1-04):
//! - Background pack rebuilds run `shanjie_engine_new_shared` completely OUTSIDE `SHARED`.
//! - Installing a rebuilt engine takes `SHARED` briefly and NEVER waits for an active composition:
//!   if `g.owner.is_none()` it swaps into `g.eng` immediately; otherwise it parks the rebuilt engine in
//!   `g.pending_eng` to be promoted at the next idle boundary (`release`, `drop_connection`, composition end,
//!   or error reset).
//! - Old engines (`EngineBox`) are ALWAYS dropped AFTER releasing `SHARED`.
//! - `catch_up()` and `key()` NEVER hold a raw `*mut ShanjieEngine` across `drop(g)`: after re-acquiring
//!   `SHARED`, they check `g.eng_gen` and re-read `g.eng`.
//! - Lock order is always `SHARED` -> `RR`, `SHARED` -> `PRED`, and `SHARED` -> `CONFIG_CACHE`;
//!   `SHARED` is never taken while `RR`, `PRED`, or `CONFIG_CACHE` is held, and `RR` and `PRED` are never nested.

use crate::guard;
use crate::pred::{self, PredJob};
use crate::profile::{self, ClientPolicy};
pub use crate::rerank::Owner;
use crate::rerank::Slots;
use crate::simplified::SimplifiedConverter;
use crate::startup::{exit, EXIT_POISONED, EXIT_RERANK};
use crate::timing;
#[cfg(test)]
use crate::core_watch as core_ffi;
#[cfg(not(test))]
use shanjie_core::ffi as core_ffi;
use shanjie_core::ffi::{
    ShanjieEngine, ShanjieInspectGroup, ShanjieInspectResult, ShanjieKey, ShanjieOutput, ShanjiePredJob, ShanjieRerankJob, ShanjieShared, ShanjieUserWord, ShanjieUserWords,
    ShanjieUserWordsImportResult,
};
use shanjie_win_proto::compat::WireVer;
use shanjie_win_proto::settings::{self, Settings};
use shanjie_win_proto::inspect::{self, InspectCandidate, InspectGroup, InspectReadingResult};
use shanjie_win_proto::user_words::{self, ImportUserWordsResult, UserWord, UserWords};
use shanjie_win_proto::wipe::{utf16_of, utf8_of, Zeroed};
use shanjie_win_proto::{ClientConfig, ClientMsg, Key, Out, PollResult, Polled, ServerMsg, CAND_MAX_UTF16, LEARNING_STATUS_CANNOT_SAVE, LEARNING_STATUS_UNAVAILABLE};
/// Full 9-pack mask (`SHANJIE_PACK_ACG | SHANJIE_PACK_QUOTES | SHANJIE_PACK_IT | SHANJIE_PACK_MEME | SHANJIE_PACK_BEAUTY | SHANJIE_PACK_MEDICAL | SHANJIE_PACK_LEGAL | SHANJIE_PACK_ASTRO | SHANJIE_PACK_ACGMEME`).
pub const PACK_ALL: u32 = 0x1FF;
const _: () = assert!(
    PACK_ALL
        == settings::PACK_ACG
            | settings::PACK_QUOTES
            | settings::PACK_IT
            | settings::PACK_MEME
            | settings::PACK_BEAUTY
            | settings::PACK_MEDICAL
            | settings::PACK_LEGAL
            | settings::PACK_ASTRO
            | settings::PACK_ACGMEME
);
const _: () = assert!(PACK_ALL == shanjie_win_proto::LOADED_PACKS_MAX_MASK);

/// Effective 9-pack mask from `Settings` (`0..=0x1FF`, default `29` = ACG + IT + Meme + Beauty).
pub fn active_packs_mask(settings: &Settings) -> u32 {
    settings.packs_mask() & PACK_ALL
}

/// The Double Pinyin scheme an engine must load (SHUANGPIN-SCHEME-2, SEC-02): a built-in id, or the bytes of the custom file read
/// OUTSIDE `SHARED` (`load_shuangpin_payload`). R2: the bytes are never logged; this type does not derive `Debug`.
pub enum ShuangpinPayload {
    /// `0` Microsoft Double Pinyin, `1` GB/T 34947-2017.
    Builtin(u32),
    /// The custom scheme file as read (validated again by the core when applied).
    Custom(Vec<u8>),
}

impl ShuangpinPayload {
    /// The payload of `s` without reading any file: its built-in scheme (custom falls back to Microsoft). Used by the five
    /// signature-stable entry points that tests and Linux call.
    pub fn builtin_of(s: &Settings) -> Self {
        Self::Builtin(s.shuangpin_builtin())
    }
}

/// Reads the Double Pinyin payload for `s`. ALWAYS called outside `SHARED`: on Windows the custom scheme (`ShuangpinScheme = 2`) is read from
/// `%LOCALAPPDATA%\<IDS.timing_dir>\shuangpin-custom.dat` through the hardened reader; a missing or rejected file fails closed to Microsoft.
/// Off Windows (Linux shares this file) no file is read.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn load_shuangpin_payload(s: &Settings) -> ShuangpinPayload {
    #[cfg(windows)]
    {
        if s.shuangpin_scheme == 2 {
            return crate::shuangpin_io::read_custom_scheme().map_or(ShuangpinPayload::Builtin(0), ShuangpinPayload::Custom);
        }
    }
    ShuangpinPayload::builtin_of(s)
}

/// Applies `payload` to one engine. A custom scheme the core refuses falls back to built-in Microsoft (fail-closed: no earlier scheme
/// survives, nothing is logged). Returns `false` only when even the built-in switch failed.
///
/// # Safety
/// `e` is a live engine handle, used exclusively on the calling thread or under `SHARED`.
unsafe fn apply_shuangpin_payload_raw(e: *mut ShanjieEngine, payload: &ShuangpinPayload) -> bool {
    // SAFETY: caller contract; `bytes` stays alive and unchanged for the call; snapshots are freed by `snap`.
    unsafe {
        match payload {
            ShuangpinPayload::Builtin(id) => snap(|o| core_ffi::shanjie_engine_set_shuangpin_scheme(e, (*id).min(1), o)),
            ShuangpinPayload::Custom(bytes) => {
                snap(|o| core_ffi::shanjie_engine_set_shuangpin_custom(e, bytes.as_ptr(), bytes.len(), o))
                    || snap(|o| core_ffi::shanjie_engine_set_shuangpin_scheme(e, 0, o))
            }
        }
    }
}

/// [`apply_shuangpin_payload_raw`] for a freshly created engine, which already starts on built-in Microsoft (shanjie.h): skips that no-op
/// switch so a layout 2 engine does not rebuild its first-key table twice.
///
/// # Safety
/// `e` is a live, uniquely owned engine handle not yet installed.
unsafe fn apply_fresh_shuangpin_raw(e: *mut ShanjieEngine, payload: &ShuangpinPayload) -> bool {
    // ponytail: relies on the core's documented default (scheme 0 on a new engine); apply unconditionally if that default ever changes.
    // SAFETY: caller contract.
    matches!(payload, ShuangpinPayload::Builtin(0)) || unsafe { apply_shuangpin_payload_raw(e, payload) }
}

/// Under `SHARED`: puts `payload` on the live engine (and on the parked one when `pending` is set) and clears the composition bookkeeping.
fn apply_shuangpin_locked(g: &mut Shared, payload: &ShuangpinPayload, pending: bool) {
    if let Some(eng) = g.eng.as_ref() {
        // SAFETY: live engine under `SHARED`.
        let _ = unsafe { apply_shuangpin_payload_raw(eng.as_ptr(), payload) };
    }
    if pending {
        if let Some(p) = g.pending_eng.as_ref() {
            // SAFETY: live parked engine under `SHARED`.
            let _ = unsafe { apply_shuangpin_payload_raw(p.eng.as_ptr(), payload) };
        }
    }
    clear_after_shuangpin_switch(g);
}

/// Clears the owner's composition bookkeeping after a Double Pinyin scheme switch (the core cleared the composition and its jobs).
fn clear_after_shuangpin_switch(g: &mut Shared) {
    let marking = g.marking;
    g.nothing_shown();
    g.marking = marking; // no client hears of it now
    g.snap = None;
    drop(rr().discard());
    RR_CHANGED.notify_all();
    pred::discard();
}
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, TryLockError};
use std::time::{Duration, Instant};

/// Owned engine handle; freed on drop (ALWAYS outside the `SHARED` lock).
pub struct EngineBox {
    ptr: *mut ShanjieEngine,
    layout: u8,
    loaded_packs_mask: u32,
}
const _: () = {
    fn assert_send<T: Send>() {}
    #[allow(dead_code)]
    fn engine_is_send() {
        assert_send::<ShanjieEngine>();
    }
};
// SAFETY: `ShanjieEngine` is `Send` (asserted above); every call uses the engine exclusively under `SHARED`
// or while unshared before install / after swap-out.
unsafe impl Send for EngineBox {}

impl EngineBox {
    /// Wraps a raw handle returned by `load` / `warmed` / `rebuild_from_shared` together with its `layout` (0..=3)
    /// and loaded 9-pack mask (`0..=0x1FF`).
    ///
    /// # Safety
    /// `p` must be a live, uniquely owned `ShanjieEngine` handle created with `layout.min(3)` and `loaded_packs_mask & 0x1FF`.
    pub unsafe fn from_raw_layout_packs(p: *mut ShanjieEngine, layout: u8, loaded_packs_mask: u32) -> Self {
        Self { ptr: p, layout: layout.min(3), loaded_packs_mask: loaded_packs_mask & shanjie_win_proto::LOADED_PACKS_MAX_MASK }
    }

    /// Wraps a raw handle with `layout` and default pack mask (`0`).
    ///
    /// # Safety
    /// `p` must be a live, uniquely owned `ShanjieEngine` handle created with `layout.min(3)`.
    #[allow(dead_code)]
    pub unsafe fn from_raw_layout(p: *mut ShanjieEngine, layout: u8) -> Self {
        Self { ptr: p, layout: layout.min(3), loaded_packs_mask: 0 }
    }

    /// Wraps a raw handle with default layout `0` and pack mask `0`.
    ///
    /// # Safety
    /// `p` must be a live, uniquely owned `ShanjieEngine` handle from the core C ABI.
    #[allow(dead_code)]
    pub unsafe fn from_raw(p: *mut ShanjieEngine) -> Self {
        Self { ptr: p, layout: 0, loaded_packs_mask: 0 }
    }

    pub fn as_ptr(&self) -> *mut ShanjieEngine {
        self.ptr
    }

    pub fn layout(&self) -> u8 {
        self.layout
    }

    pub fn loaded_packs_mask(&self) -> u32 {
        self.loaded_packs_mask
    }

    #[cfg(test)]
    pub(crate) fn into_raw(mut self) -> *mut ShanjieEngine {
        let p = self.ptr;
        self.ptr = ptr::null_mut();
        p
    }
}

impl Drop for EngineBox {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: uniquely owned handle, freed once outside `SHARED`.
            unsafe { core_ffi::shanjie_engine_free(self.ptr) };
            self.ptr = ptr::null_mut();
            #[cfg(test)]
            probe::ENGINE_FREES.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Owned `ShanjieShared` handle held exclusively by the single settings watcher thread (or test caller), with the load mode
/// (docs/spec/c-abi.md §5.6) of the engine it was taken from: every engine `new_shared` builds from it gets that mode.
pub struct SharedHandle(*mut ShanjieShared, u32);
// SAFETY: `shanjie.h`: `shanjie_engine_new_shared` and `shanjie_shared_free` may run on any thread,
// one call at a time on a given handle; `SharedHandle` is not `Sync` and is held by a single thread.
unsafe impl Send for SharedHandle {}

impl Drop for SharedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: uniquely owned `ShanjieShared` from `shanjie_engine_share`, freed once after all `new_shared` calls return.
            unsafe { core_ffi::shanjie_shared_free(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}

/// One rerank job of the core. Dropping it frees it, and a job is in one place at a time.
struct Job(*mut ShanjieRerankJob);
// SAFETY: `shanjie.h`: run and free take no engine and may be called on any thread.
unsafe impl Send for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: a job `shanjie_engine_rerank_take` handed out, not running, freed once.
        unsafe { core_ffi::shanjie_rerank_free(self.0) };
        #[cfg(test)]
        probe::FREES.fetch_add(1, Ordering::SeqCst);
    }
}

/// The stretches with a kept score in the job's own tray, and the characters they hold (docs/spec/semantic-rerank.md §6.3).
#[cfg(test)]
fn job_scores(job: &Job) -> (usize, usize) {
    // SAFETY: a live job; the core makes only shared references to it.
    unsafe { core_ffi::kept_job_probe(job.0) }
}

/// The composition as the last applied rerank or prediction job left it, kept until its owner confirms it wrote it (`poll`) or anything else happens;
/// zeroed then.
struct Snapshot {
    owner: Owner,
    id: u64,
    from_rerank: bool,
    out: Zeroed<Out>,
}

struct PendingEngine {
    eng: EngineBox,
    levels_mask: u8,
}

pub struct Shared {
    eng: Option<EngineBox>,
    /// Keyboard layout (`0`, `1`, `2`, or `3`) of the currently installed live `eng` (never reflects a parked `pending_eng`).
    live_layout: u8,
    /// 9-bit pack mask actually loaded in the currently installed live `eng` (never reflects a parked `pending_eng`).
    live_packs_mask: u32,
    /// Validated newer release version from `HKCU\<IDS.settings_key>\Update`, or `(0, 0, 0)` when none (WIN-W12 S5).
    update_avail: (u16, u16, u16),
    /// Rebuilt engine parked while an active composition owns `eng`; promoted at the next idle boundary.
    pending_eng: Option<PendingEngine>,
    /// Monotonic counter incremented every time `eng` is replaced, so `catch_up()` detects swaps across `drop(g)`.
    eng_gen: u64,
    owner: Option<Owner>,
    /// The owner's DLL (WIN-PROTO-COMPAT §4.3.1): the core runs with `core_settings(_, owner_dll)`. Set by `own`, which puts it back to
    /// the current one when nobody owns the core.
    owner_dll: OwnerDll,
    /// The owner currently has an open composition (`!preedit.is_empty() || candidate_selected >= 0`).
    composing: bool,
    /// The owner's last output had the candidate window open: an Enter then picks a row and does not wait for the rerank.
    window: bool,
    /// UTF-8 byte length of the owner's last `preedit` (no text retained; used by `ShiftEnterCommitOnly` to detect a Pinyin `PunctPopup::Window` cancel).
    preedit_len: usize,
    /// True when the candidate bar is open on page 0 at item 0 without grid expansion (Flypy/Pinyin awaits rerank before Space commit).
    selected_top: bool,
    /// True when Zhuyin composition is at end-of-composition with no open window and no unfinished syllable (awaits rerank on plain Space when `space_behavior == 1`).
    space_commits_ready: bool,
    /// The owner was last shown a part of the composition as marked, and that Enter adds it; so Enter does not wait for the rerank. The core may have
    /// taken the mark away since, for a settings call or anything else whose output no client gets: `key_inner` asks it before a key that is for a mark.
    marking: bool,
    /// The one applied snapshot of the process; stored and cleared only under this lock.
    snap: Option<Snapshot>,
    /// The number of the last snapshot: counts up for the life of the process.
    snaps: u64,
    /// Text a settings call sent for the owner's composition (`apply_changed_setters_raw`): no answer was waiting to carry it, so it goes out in
    /// front of the `commit` of the owner's next answer whose text the client writes (`hand_over`). Gone with the owner, or with an
    /// engine replaced before that answer: the Windows client then keeps the composition it shows, which still has this text; others may
    /// draw the next one over it.
    held_commit: Option<Zeroed<String>>,
    /// Current validated HKCU settings (with plaintext `app_profiles` stripped after hashing; F8;
    /// reflects desired non-rebuild settings even while `pending_eng` is parked).
    settings: Option<Settings>,
    /// Per-boot random-keyed `AppProfiles` override map (<= 256 entries, zero plaintext app names; F8).
    app_profiles_hashed: Option<HashMap<u64, u8>>,
    /// Profile currently active on `eng` (`0` chat / `1` formal); reset to `0` on every engine install/swap (F7).
    profile: u32,
    /// Supported rerank strengths bitmask reported by the loaded small model (`0..=7`).
    rerank_levels_mask: u8,
    /// Monotonic configuration generation; incremented when `ClientConfig` or active engine state changes.
    config_gen: u64,
    /// Latest wire `ClientConfig` served in `Welcome` and `T_CONFIG` (`layout` strictly matches live `eng`).
    client_config: ClientConfig,
    /// The folder of `learning.tsv` and `userwords.tsv` (UTF-8 CString) iff this host holds `host.lock`, whether or not either file could be opened.
    learning_dir: Option<CString>,
    /// True when `host.lock` was not acquired or `shanjie_engine_learning_open` failed on the engine in use (bit0 of `learning_status_flags`).
    /// What is wrong with the words the user added is the engine's to say (`shanjie_engine_user_words_list`).
    learning_unavailable: bool,
    /// Whether `eng` reads what was learned and the words the user added (`shanjie_engine_set_learning_read`): what the last call set, `true` on a new engine.
    /// A key of an app that may not see them turns it off, and nothing but the next key or an idle moment (`read_learned_when_idle`) turns it on again.
    learning_read: bool,
    /// Whether the active owner's composition permits learning writes on subsequent mouse `pick` calls.
    /// Set to `auth.write` in `key_with_context_and_auth`; cleared unconditionally on `own(...)`, engine install/swap,
    /// composition end, `release`, `drop_connection`, and core errors.
    ctx_allow_learning: bool,
    /// The core's left text is known to be empty, so the next key of a client that gives none need not set it empty again (docs/spec/privacy.md §5.2:
    /// each time it is set empty, what the small model keeps for the next key goes). `false`, the default, sends it. True only after a key that set it
    /// empty (the core answered 0), sent no text and left the composition open; everything else that could put text there makes it false.
    left_known_empty: bool,
}

const DEFAULT_CLIENT_CONFIG: ClientConfig = ClientConfig {
    config_gen: 0,
    key_scheme: 1,
    layout: 0,
    punct_layout: 0,
    half_punct_mask: 0,
    english: true,
    shift_toggle: true,
    shift_side: 0,
    cjk_spacing: false,
    prediction: true,
    browser_first_syllable: false,
    abbreviation: false,
    candidate_vertical: true,
    profile_mode: 0,
    diag_log: true,
    rerank_levels_mask: 0,
    learning_status_flags: LEARNING_STATUS_UNAVAILABLE,
    demote_sensitive: true,
    rerank: true,
    loaded_packs_mask: 0,
    app_chat_state: shanjie_win_proto::APP_CHAT_HIDDEN,
    update_avail: (0, 0, 0),
    candidate_size: 0,
    ctrl_punct: false,
    space_behavior: 0,
    simplified_output: false,
    shift_punct: 0,
    ctrl_punct_mode: 0,
};

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    eng: None,
    live_layout: 0,
    live_packs_mask: 0,
    update_avail: (0, 0, 0),
    pending_eng: None,
    eng_gen: 0,
    owner: None,
    owner_dll: OwnerDll::CURRENT,
    composing: false,
    window: false,
    preedit_len: 0,
    selected_top: false,
    space_commits_ready: false,
    marking: false,
    snap: None,
    held_commit: None,
    snaps: 0,
    settings: None,
    app_profiles_hashed: None,
    profile: 0,
    rerank_levels_mask: 0,
    config_gen: 0,
    client_config: DEFAULT_CLIENT_CONFIG,
    learning_dir: None,
    learning_unavailable: true,
    learning_read: true,
    ctx_allow_learning: false,
    left_known_empty: false,
});
/// The rerank lock: taken after `SHARED` or alone, never before it.
static RR: Mutex<Slots<Job>> = Mutex::new(Slots::new());
/// Signalled when a job is queued (the rerank thread waits on it) and when a run returns (an Enter waits on it).
static RR_CHANGED: Condvar = Condvar::new();
/// Lock-free copy of `Shared.owner` for `poll`.
static OWNER_CONN: AtomicU64 = AtomicU64::new(0);
static OWNER_CTX: AtomicU64 = AtomicU64::new(0);
/// Lock-free mirror of `Shared.config_gen` for non-owner `poll` and `empty_out`.
static CONFIG_GEN: AtomicU64 = AtomicU64::new(0);
/// Whether rerank is currently enabled on the engine.
static RERANK: AtomicBool = AtomicBool::new(false);
/// How long an Enter waits for the rerank of its composition (`ENTER_RERANK_WAIT_MS`).
const ENTER_WAIT: Duration = Duration::from_millis(100);
/// `ShanjieKey.kind` (shanjie.h).
const KIND_SPACE: u32 = 2;
const KIND_ENTER: u32 = 3;
const KIND_BACKSPACE: u32 = 4;
const KIND_DELETE: u32 = 5;
const KIND_ESC: u32 = 6;
/// `ShanjieKey.modifiers` bit for Shift (shanjie.h).
const MOD_SHIFT: u32 = 1;
/// The model is loaded (the pipe exists before it is: until then every `Hello` and `Key` gets `NotReady`).
static READY: AtomicBool = AtomicBool::new(false);
/// Lock-free copy of the active `key_scheme` (0 or 1).
static KEY_SCHEME: AtomicU8 = AtomicU8::new(1);
/// Lock-free mirror of `Shared.client_config.simplified_output` (F1, F6).
static SIMPLIFIED_OUTPUT: AtomicBool = AtomicBool::new(false);

/// Monotonic clock epoch for idle memory trimming (`SEC-3B-06`).
static START: OnceLock<Instant> = OnceLock::new();
/// Monotonic seconds (since `START`) of the last authorized user activity (`SEC-3B-06`).
static LAST_ACTIVITY_SECS: AtomicU64 = AtomicU64::new(0);

/// Monotonic seconds elapsed since `START` (never goes backward on wall-clock jumps, `SEC-3B-06`).
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn now_secs() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_secs()
}

/// Count of authorized activities: tells "this activity was already trimmed" apart across activities in the same
/// `now_secs()` second, which the seconds stamp alone cannot (`SEC-3B-06`).
static ACTIVITY: ActivityGate = ActivityGate::new();
/// Wakes the parked trim loop (Windows sets an event); never set where the loop polls.
static TRIM_WAKER: OnceLock<fn()> = OnceLock::new();

/// The activity count, and whether the trim loop sleeps until it or `INPUT_SEQ` changes. A side that counts and the side that parks each write their
/// own field and then read the other one, all `SeqCst`, so at least one of them sees the other: nothing leaves the loop asleep.
struct ActivityGate {
    seq: AtomicU64,
    parked: AtomicBool,
}

impl ActivityGate {
    const fn new() -> Self {
        Self { seq: AtomicU64::new(0), parked: AtomicBool::new(false) }
    }

    /// After something was counted. `true`: the loop was parked and the caller must wake it (once per park, so typing costs a load).
    fn unpark(&self) -> bool {
        self.parked.load(Ordering::SeqCst) && self.parked.swap(false, Ordering::SeqCst)
    }

    /// Announces that the loop sleeps until something is counted. `false`: something was since `unchanged` was worked out, do not sleep.
    fn park(&self, unchanged: impl FnOnce() -> bool) -> bool {
        self.parked.store(true, Ordering::SeqCst);
        if unchanged() {
            return true;
        }
        self.parked.store(false, Ordering::SeqCst);
        false
    }
}

fn wake_trim_loop() {
    if ACTIVITY.unpark() {
        if let Some(wake) = TRIM_WAKER.get() {
            wake();
        }
    }
}

fn touch_activity() {
    LAST_ACTIVITY_SECS.store(now_secs(), Ordering::Release);
    ACTIVITY.seq.fetch_add(1, Ordering::SeqCst);
    wake_trim_loop();
}

/// Registers what wakes the parked trim loop. `f` runs under `SHARED` on the key path: it must not block or take a lock.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn set_trim_waker(f: fn()) {
    let _ = TRIM_WAKER.set(f);
}

/// Monotonic seconds of the last key, pick or inserted symbol. Polls are not in it, unlike `LAST_ACTIVITY_SECS`: a client polls for as long as a job is
/// owed, for ever after one that failed.
static LAST_INPUT_SECS: AtomicU64 = AtomicU64::new(0);
/// Counts keys, picks, inserted symbols, jobs handed to a background thread and changed settings: whatever may leave something for `clear_open` to take,
/// text kept in the core or, after a setting that ended the composition, all that an open one had kept back. Moves only under `SHARED`.
static INPUT_SEQ: AtomicU64 = AtomicU64::new(0);

/// A key, a pick or an inserted symbol of the owner; also an activity. Under `SHARED`.
fn touch_input() {
    touch_activity();
    LAST_INPUT_SECS.store(now_secs(), Ordering::Release);
    count_input();
}

/// Moves `INPUT_SEQ` on, and wakes a trim loop that thought it was done: a changed setting and a job handed out are no activity.
fn count_input() {
    INPUT_SEQ.fetch_add(1, Ordering::SeqCst);
    wake_trim_loop();
}

/// Sequence number of the last authorized activity; the trim loops record it as "trimmed" (`SEC-3B-06`).
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn activity_seq() -> u64 {
    ACTIVITY.seq.load(Ordering::Acquire)
}

/// Monotonic timestamp (in `now_secs()` units) of the last authorized activity (`SEC-3B-06`).
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn last_activity_secs() -> u64 {
    LAST_ACTIVITY_SECS.load(Ordering::Acquire)
}

const MAX_CONVERTED_COMMIT_UTF16: usize = 8_192;

enum SimplifiedState {
    Unloaded,
    Loaded(Arc<SimplifiedConverter>),
    Failed,
}

struct SimplifiedLoader {
    dir: OnceLock<PathBuf>,
    state: Mutex<SimplifiedState>,
}

/// OPENCC-PIN-1: settings paths turning Simplified output on, each counted from before its OpenCC preload until after its
/// commit has published `simplified_output == true`. While it is above 0 a trim leaves the converter loaded, so a commit
/// after the setting is published always finds it and the reply path never reads the tables.
static SIMPLIFIED_PIN: AtomicUsize = AtomicUsize::new(0);

/// One count of `SIMPLIFIED_PIN`, released on drop.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub struct SimplifiedPin(());

impl SimplifiedPin {
    /// Takes the pin when `on` (the settings value being committed turns Simplified output on), else nothing.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn when(on: bool) -> Option<Self> {
        on.then(|| {
            SIMPLIFIED_PIN.fetch_add(1, Ordering::SeqCst);
            Self(())
        })
    }
}

impl Drop for SimplifiedPin {
    fn drop(&mut self) {
        SIMPLIFIED_PIN.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SimplifiedLoader {
    const fn new() -> Self {
        Self {
            dir: OnceLock::new(),
            state: Mutex::new(SimplifiedState::Unloaded),
        }
    }

    fn init_dir(&self, dir: &Path) {
        let _ = self.dir.set(dir.to_path_buf());
    }

    fn lock_state(&self) -> MutexGuard<'_, SimplifiedState> {
        self.state.lock().unwrap_or_else(|_| exit(EXIT_POISONED))
    }

    /// Loads bundled OpenCC tables strictly outside `SIMPLIFIED` and `SHARED` locks (`SEC-3B-04`).
    /// Missing/corrupt tables transition to single-shot `Failed` with one `record_opencc_load_failed()`.
    /// Called only at start-up (before any trim runs) and by settings paths holding a `SimplifiedPin`, so no trim can
    /// unload the converter between this read and its use (OPENCC-PIN-1).
    fn ensure_loaded(&self) -> bool {
        self.ensure_loaded_with(|dir| {
            #[cfg(test)]
            probe::on_table_load();
            SimplifiedConverter::load_from_install_dir(dir)
        })
    }

    /// `ensure_loaded` with the table read passed in (tests drive it with their own tables).
    fn ensure_loaded_with<E>(&self, load: impl FnOnce(&Path) -> Result<SimplifiedConverter, E>) -> bool {
        let Some(dir) = self.dir.get() else {
            return false;
        };
        {
            let g = self.lock_state();
            match &*g {
                SimplifiedState::Loaded(_) => return true,
                SimplifiedState::Failed => return false,
                SimplifiedState::Unloaded => {}
            }
        }
        let loaded = load(dir);
        let mut record_failed = false;
        let (ok, displaced) = {
            let mut g = self.lock_state();
            match &*g {
                SimplifiedState::Loaded(_) => (true, loaded.ok().map(Arc::new)),
                SimplifiedState::Failed => (false, loaded.ok().map(Arc::new)),
                SimplifiedState::Unloaded => match loaded {
                    Ok(conv) => {
                        *g = SimplifiedState::Loaded(Arc::new(conv));
                        (true, None)
                    }
                    Err(_) => {
                        *g = SimplifiedState::Failed;
                        record_failed = true;
                        (false, None)
                    }
                },
            }
        };
        // Drop any redundant converter strictly outside `SIMPLIFIED`.
        drop(displaced);
        if record_failed {
            crate::diag::record_opencc_load_failed();
        }
        ok
    }

    fn get(&self) -> Option<Arc<SimplifiedConverter>> {
        let g = self.lock_state();
        match &*g {
            SimplifiedState::Loaded(arc) => Some(Arc::clone(arc)),
            SimplifiedState::Unloaded | SimplifiedState::Failed => None,
        }
    }

    #[cfg(test)]
    fn is_unloaded(&self) -> bool {
        matches!(*self.lock_state(), SimplifiedState::Unloaded)
    }

    /// Transitions `Loaded(arc) -> Unloaded`, leaving `Failed` untouched (`SEC-3B-04`), unless a settings path is turning
    /// Simplified output on (`SIMPLIFIED_PIN` above 0, read under `state`; OPENCC-PIN-1).
    /// Returns the displaced `Arc` so the caller drops it strictly outside `SIMPLIFIED` and `SHARED`.
    fn unload_if_loaded(&self) -> Option<Arc<SimplifiedConverter>> {
        let mut g = self.lock_state();
        if SIMPLIFIED_PIN.load(Ordering::SeqCst) > 0 {
            return None;
        }
        match std::mem::replace(&mut *g, SimplifiedState::Unloaded) {
            SimplifiedState::Loaded(arc) => Some(arc),
            SimplifiedState::Failed => {
                *g = SimplifiedState::Failed;
                None
            }
            SimplifiedState::Unloaded => None,
        }
    }
}

static SIMPLIFIED: SimplifiedLoader = SimplifiedLoader::new();

/// Registers `<install_dir>` once at startup for lazy OpenCC table loading (F1).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn init_data_dir(dir: &Path) {
    SIMPLIFIED.init_dir(dir);
}

/// Loads bundled OpenCC tables strictly outside `SHARED` (`SEC-3B-04`, F1). Shipped code reaches it only through
/// `preload_simplified`; tests call it directly to set up interleavings.
#[cfg(test)]
pub fn ensure_simplified_loaded() {
    let _ = SIMPLIFIED.ensure_loaded();
}
#[cfg(not(test))]
fn ensure_simplified_loaded() {
    let _ = SIMPLIFIED.ensure_loaded();
}

/// OPENCC-PIN-1: the only way to preload the converter. When `on` (the settings value about to be committed turns Simplified
/// output on), takes a `SimplifiedPin` and loads the tables strictly outside `SHARED`. The caller holds the pin until that setting
/// is committed, so a trim in between cannot unload the converter; every path (Windows menu, registry watcher and start-up; Linux
/// reload and start-up) goes through here, so none can preload without the pin.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[must_use = "hold the pin until the setting is committed"]
pub fn preload_simplified(on: bool) -> Option<SimplifiedPin> {
    let pin = SimplifiedPin::when(on);
    if on {
        ensure_simplified_loaded();
    }
    pin
}

/// Asks Windows to empty the current process's working set (`SEC-3B-06`).
/// Must be called strictly OUTSIDE `SHARED`.
#[cfg(windows)]
pub fn trim_process_working_set() {
    use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: `GetCurrentProcess()` is the current-process pseudo-handle; `(usize::MAX, usize::MAX)`
    // with flags `0` requests working-set trimming without imposing hard limits.
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

/// Reclaims freed OS working set / glibc heap pages strictly when an old engine was displaced
/// (`displaced_any == true`, `SEC-3B-06`, `SEC-3B-07`). Must be called strictly OUTSIDE `SHARED`.
fn trim_os_after_engine_drop(displaced_any: bool) {
    if !displaced_any {
        return;
    }
    #[cfg(test)]
    probe::OS_TRIM_AFTER_DROP_CALLS.fetch_add(1, Ordering::SeqCst);
    #[cfg(windows)]
    trim_process_working_set();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free heap pages to the OS.
        unsafe {
            let _ = libc::malloc_trim(0);
        }
    }
}

/// Drops displaced engines strictly OUTSIDE `SHARED` and triggers OS reclaim iff at least one
/// engine was actually displaced (`SEC-3B-06`, `SEC-3B-07`).
fn drop_displaced_engines(a: Option<EngineBox>, b: Option<EngineBox>) {
    let displaced_any = a.is_some() || b.is_some();
    drop(a);
    drop(b);
    trim_os_after_engine_drop(displaced_any);
}

/// Reclaims cached core working memory (`shanjie_engine_trim_memory`) and, when Simplified Chinese
/// output is disabled, unloads the OpenCC converter (`SEC-3B-04`).
/// - `!force` (periodic idle trim): uses `SHARED.try_lock()` and skips if an active composition,
///   parked rebuild engine, or any queued/running/unapplied `RR`/`PRED` job is present. A focused
///   owner alone does not block it: after a commit the owner stays set until focus leaves, and
///   `shanjie_engine_trim_memory` leaves composition, context and ownership untouched.
/// - `force`: acquires `SHARED.lock()` and trims non-destructively. Only tests call it now: the OS low-memory notification waits
///   for a quiet moment and goes through `!force` (LOWMEM-DEFER-1, `server.rs::low_mem_check`).
/// Returns `true` when trim ran, `false` when skipped (busy or not idle) or when the core's trim failed: what it keeps of the text is then still there, so
/// the memory loops must not record it as done.
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn trim_memory(force: bool) -> bool {
    let mut trimmed = true;
    let displaced_simplified = {
        let g = if force {
            lock_wait()
        } else {
            match SHARED.try_lock() {
                Ok(g) => g,
                Err(TryLockError::WouldBlock) => return false,
                Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
            }
        };
        if !force {
            // SEC-3B-04: evaluate `RR` and `PRED` in separate statements (strictly non-nested lock order).
            let rr_quiet = rr().is_quiet();
            let pred_quiet = pred::is_quiet();
            if g.composing || g.pending_eng.is_some() || !rr_quiet || !pred_quiet {
                return false;
            }
        }
        if let Some(ref e) = g.eng {
            // SAFETY: live engine under `SHARED`; `shanjie_engine_trim_memory` is non-destructive and
            // safe even while background rerank or prediction jobs are in flight.
            trimmed = unsafe { core_trim_raw(e.as_ptr()) } == 0;
        }
        if !g.client_config.simplified_output {
            SIMPLIFIED.unload_if_loaded()
        } else {
            None
        }
    };
    // Drop any displaced `Arc<SimplifiedConverter>` strictly OUTSIDE both `SIMPLIFIED` and `SHARED` (`SEC-3B-04`).
    drop(displaced_simplified);
    trimmed
}

/// How long a memory loop leaves the last activity (full trim) or the last key or pick (`clear_open`) alone.
const IDLE_AFTER_SECS: u64 = 60;
/// How long a loop waits before it tries again what was due and refused (a composition left open, a job in flight, `SHARED` in use) or after a wait that
/// failed, and at most at a time while something is to come: a timed wait does not count the time the computer sleeps, and a changed setting does not
/// end it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub const ROUND_RETRY: Duration = Duration::from_secs(30);
/// `clear_open`: tries for `SHARED`, and the wait between two.
const CLEAR_OPEN_TRIES: u32 = 10;
const CLEAR_OPEN_RETRY: Duration = Duration::from_millis(100);

/// What a shell's memory loop has already done, by sequence number.
#[derive(Default)]
pub struct IdleMarks {
    /// `ACTIVITY.seq` of the last full trim.
    trimmed: Option<u64>,
    /// `INPUT_SEQ` of the last time the prediction row's prefix of an open composition was cleared (a full trim clears it too).
    cleared: Option<u64>,
}

impl IdleMarks {
    /// A full trim covered the activity `seq` (`activity_seq`, read before the trim).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn trimmed(&mut self, seq: u64) {
        self.trimmed = Some(seq);
    }
}

/// What one `memory_round` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// The full trim ran.
    Trimmed,
    /// It did not, and the prediction row's prefix of an open composition was cleared.
    Cleared,
    Nothing,
}

/// One round of a shell's memory loop, after its wait (Windows `server.rs`, Linux `ibus.rs`): `full` is the shell's own full trim and says whether it ran.
/// It is refused for as long as a composition is open, however long ago the user walked away, so a refusal goes on to `clear_open`. `now` is
/// `now_secs()`; the tests give their own.
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn memory_round(marks: &mut IdleMarks, now: u64, full: impl FnOnce(&mut IdleMarks) -> bool) -> Round {
    let seq = INPUT_SEQ.load(Ordering::Acquire);
    if full(marks) {
        marks.cleared = Some(seq);
        Round::Trimmed
    } else if clear_open(marks, now) {
        Round::Cleared
    } else {
        Round::Nothing
    }
}

/// How long a loop may sleep before its next `memory_round`: until the last activity (full trim) or the last key or pick (`clear_open`) is
/// `IDLE_AFTER_SECS` old, whichever comes first, and no longer than `ROUND_RETRY`. Not by the activity alone: a client that polls on after a failed job is one every time, and would put
/// off the clear of the composition it left open. `None`: both are done, and what comes next wakes the loop (`set_trim_waker`); without a waker it
/// looks again after `ROUND_RETRY`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn next_round_in(marks: &IdleMarks, now: u64) -> Option<Duration> {
    // Before the stamps, as in `idle_trim`.
    let (activity, input) = (ACTIVITY.seq.load(Ordering::SeqCst), INPUT_SEQ.load(Ordering::SeqCst));
    let due = |done: Option<u64>, seq: u64, last: u64| {
        (done != Some(seq)).then(|| match IDLE_AFTER_SECS.saturating_sub(now.saturating_sub(last)) {
            0 => ROUND_RETRY,
            left => Duration::from_secs(left).min(ROUND_RETRY),
        })
    };
    let trim = due(marks.trimmed, activity, last_activity_secs());
    let clear = due(marks.cleared, input, LAST_INPUT_SECS.load(Ordering::Acquire));
    if let Some(wait) = trim.into_iter().chain(clear).min() {
        return Some(wait);
    }
    #[cfg(test)]
    probe::run_before_park();
    let unchanged = || ACTIVITY.seq.load(Ordering::SeqCst) == activity && INPUT_SEQ.load(Ordering::SeqCst) == input;
    (TRIM_WAKER.get().is_none() || !ACTIVITY.park(unchanged)).then_some(ROUND_RETRY)
}

/// `memory_round`'s full trim of an idle round: once per activity, `IDLE_AFTER_SECS` after it, and only if `trim_memory(false)` agrees; `after` then gives
/// the memory back to the system, each platform its own way. The sequence number is read before the stamp, so an activity between the two reads makes
/// the stamp new and this round skips (`SEC-3B-06`).
#[cfg_attr(not(any(windows, unix, test)), allow(dead_code))]
pub fn idle_trim(marks: &mut IdleMarks, now: u64, after: impl FnOnce()) -> bool {
    let seq = activity_seq();
    let quiet = now.saturating_sub(last_activity_secs()) >= IDLE_AFTER_SECS;
    let run = quiet && marks.trimmed != Some(seq) && trim_memory(false);
    if run {
        after();
        marks.trimmed(seq);
    }
    run
}

/// docs/spec/privacy.md §5.2: the prefix the core keeps of an open composition for its next prediction row goes `IDLE_AFTER_SECS` after the last key or
/// pick, once for each, and once more after a changed setting (`apply_changed_setters_raw`). The composition, its decode caches, the block cache, its window and its jobs stay (`shanjie_engine_trim_memory`), and nothing else is unloaded: the
/// next key only computes again. It looks at nothing but the time: an open composition, a parked engine and a finished job nobody fetches are all still there an hour after the
/// user walked away. Recorded in its own mark, or the full trim would not be tried again once the composition is closed.
fn clear_open(marks: &mut IdleMarks, now: u64) -> bool {
    let seq = INPUT_SEQ.load(Ordering::Acquire);
    let quiet = now.saturating_sub(LAST_INPUT_SECS.load(Ordering::Acquire)) >= IDLE_AFTER_SECS;
    if !quiet || marks.cleared == Some(seq) {
        return false;
    }
    for n in 0..CLEAR_OPEN_TRIES {
        if n > 0 {
            std::thread::sleep(CLEAR_OPEN_RETRY);
        }
        let g = match SHARED.try_lock() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
        };
        // A key came while this waited: its own minute starts now.
        if INPUT_SEQ.load(Ordering::Acquire) != seq {
            return false;
        }
        let Some(e) = g.eng.as_ref() else { return false };
        // SAFETY: live engine under `SHARED`; safe while a composition is open and jobs are in flight.
        let done = unsafe { core_trim_raw(e.as_ptr()) } == 0;
        if done {
            marks.cleared = Some(seq);
        }
        return done;
    }
    false
}

/// `shanjie_engine_trim_memory`.
///
/// # Safety
/// `e` is a live engine handle, used under `SHARED`.
unsafe fn core_trim_raw(e: *mut ShanjieEngine) -> i32 {
    #[cfg(test)]
    if probe::FAIL_NEXT_TRIM.swap(false, Ordering::SeqCst) {
        return core_ffi::SHANJIE_ERR_INTERNAL;
    }
    // SAFETY: caller contract.
    unsafe { core_ffi::shanjie_engine_trim_memory(e) }
}

/// Sets the core's left text empty; whether the core did.
///
/// # Safety
/// `e` is a live engine handle, used under `SHARED`.
unsafe fn empty_left_raw(e: *mut ShanjieEngine) -> bool {
    #[cfg(test)]
    {
        probe::EMPTY_LEFTS.fetch_add(1, Ordering::SeqCst);
        if probe::FAIL_NEXT_EMPTY_LEFT.swap(false, Ordering::SeqCst) {
            return false;
        }
    }
    // SAFETY: caller contract.
    unsafe { core_ffi::shanjie_engine_set_left_context(e, ptr::null()) == 0 }
}

/// Current lock-free `SIMPLIFIED_OUTPUT` mirror (for tests).
#[cfg(test)]
pub fn simplified_output_enabled() -> bool {
    SIMPLIFIED_OUTPUT.load(Ordering::Acquire)
}

/// Lock-free-from-`SHARED` config snapshot for `Welcome`, `T_GET_CONFIG`, and `T_MENU_ACTION` responses.
/// Strict lock order: `SHARED -> CONFIG_CACHE` (never acquire `SHARED` while holding `CONFIG_CACHE`,
/// and never hold `CONFIG_CACHE` write lock across core FFI calls).
struct ConfigCache {
    client_config: ClientConfig,
    profile_mode: u8,
    app_profiles_hashed: Option<HashMap<u64, u8>>,
}

static CONFIG_CACHE: OnceLock<RwLock<ConfigCache>> = OnceLock::new();

fn config_cache() -> &'static RwLock<ConfigCache> {
    CONFIG_CACHE.get_or_init(|| {
        RwLock::new(ConfigCache {
            client_config: DEFAULT_CLIENT_CONFIG,
            profile_mode: 0,
            app_profiles_hashed: None,
        })
    })
}

/// Refreshes `CONFIG_CACHE` from `Shared` (MUST be called strictly under `SHARED`).
fn sync_config_cache(g: &Shared) {
    let was = SIMPLIFIED_OUTPUT.swap(g.client_config.simplified_output, Ordering::AcqRel);
    if was && !g.client_config.simplified_output {
        // Turning Simplified output off counts as activity: the idle-trim loops skip an activity stamp they already trimmed (one
        // that kept OpenCC while it was on), and this new stamp gives the next idle trim its chance to unload it (`SEC-3B-04`).
        touch_activity();
    }
    let mut cache = config_cache().write().unwrap_or_else(|_| exit(EXIT_POISONED));
    cache.client_config = g.client_config;
    cache.profile_mode = g.settings.as_ref().map_or(0, |s| s.profile_mode);
    cache.app_profiles_hashed = g.app_profiles_hashed.clone();
}

/// Refreshes `learning_status_flags` and `CONFIG_CACHE` iff the live core status changed (MUST be called under `SHARED`).
fn sync_learning_flags_if_changed(g: &mut Shared) {
    let flags = compute_learning_status_flags(g);
    if flags != g.client_config.learning_status_flags {
        g.client_config.learning_status_flags = flags;
        sync_config_cache(g);
    }
}

pub fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

fn lock_wait() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|_| exit(EXIT_POISONED))
}

fn rr() -> MutexGuard<'static, Slots<Job>> {
    RR.lock().unwrap_or_else(|_| exit(EXIT_POISONED))
}

/// The active key scheme (0 or 1).
#[cfg(test)]
pub fn key_scheme() -> u8 {
    KEY_SCHEME.load(Ordering::Acquire)
}

/// Current monotonic configuration generation.
pub fn config_gen() -> u64 {
    CONFIG_GEN.load(Ordering::Acquire)
}

/// Per-key learning read/write authority derived strictly from the verified client token and narrowed by
/// `ClientMsg::Key.allow_learning` (WIN-W4 §1.2, F3, F4, F6, F7).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LearnAuth {
    pub write: bool,
    pub read: bool,
}

/// Computes live `ClientConfig.learning_status_flags` under `SHARED` (WIN-W4 §1.2):
/// bit0 = `learning_unavailable`, bit1 = `(shanjie_engine_learning_status(e, &flags) & 1 != 0)`.
fn compute_learning_status_flags(g: &Shared) -> u8 {
    let mut out = if g.learning_unavailable { LEARNING_STATUS_UNAVAILABLE } else { 0 };
    if !g.learning_unavailable {
        if let Some(eng) = g.eng.as_ref() {
            let mut flags = 0u32;
            // SAFETY: live engine under `SHARED`; `flags` is a valid out pointer.
            let rc = unsafe { core_ffi::shanjie_engine_learning_status(eng.as_ptr(), &mut flags) };
            if rc == 0 && (flags & 1 != 0) {
                out |= LEARNING_STATUS_CANNOT_SAVE;
            }
        }
    }
    out
}

fn resolve_app_chat_state(cache: &ConfigCache, identity: Option<profile::AppIdentity>) -> u8 {
    let Some(id) = identity else {
        return shanjie_win_proto::APP_CHAT_HIDDEN;
    };
    if id.app_id_hash.is_none() {
        return shanjie_win_proto::APP_CHAT_HIDDEN;
    }
    let policy = ClientPolicy { allow_left_context: false, is_app_container: false, identity: id };
    let resolved = profile::resolve_profile_opt(cache.profile_mode, cache.app_profiles_hashed.as_ref(), policy);
    if resolved == profile::PROFILE_CHAT {
        shanjie_win_proto::APP_CHAT_CHAT
    } else {
        shanjie_win_proto::APP_CHAT_FORMAL
    }
}

/// Current wire `ClientConfig` snapshot read strictly from `CONFIG_CACHE` (never locks `SHARED`).
pub fn client_config() -> ClientConfig {
    config_cache().read().unwrap_or_else(|_| exit(EXIT_POISONED)).client_config
}

/// Updates `ClientConfig.update_avail` under `SHARED` without touching any engine handle or setter (WIN-W12 §1.3, S5).
/// Bumps `config_gen` and returns `true` iff `update_avail` changed.
pub fn set_update_avail(avail: (u16, u16, u16)) -> bool {
    let mut g = lock_wait();
    if g.update_avail == avail && g.client_config.update_avail == avail {
        return false;
    }
    g.update_avail = avail;
    g.client_config.update_avail = avail;
    g.config_gen = g.config_gen.wrapping_add(1).max(1);
    g.client_config.config_gen = g.config_gen;
    CONFIG_GEN.store(g.config_gen, Ordering::Release);
    sync_config_cache(&g);
    true
}

/// Computes the per-connection `ClientConfig.app_chat_state` overlay strictly from `CONFIG_CACHE` (never locks `SHARED`; WIN-W12 §1.3, S3):
/// returns `0` (`APP_CHAT_HIDDEN`) when `identity` is `None` or unhashed; otherwise resolves the effective
/// profile for `identity` against cached `profile_mode` + `app_profiles_hashed` (`1` formal / `2` chat).
#[cfg(test)]
pub fn app_chat_state_for(identity: Option<profile::AppIdentity>) -> u8 {
    let Some(id) = identity else {
        return shanjie_win_proto::APP_CHAT_HIDDEN;
    };
    if id.app_id_hash.is_none() {
        return shanjie_win_proto::APP_CHAT_HIDDEN;
    }
    let cache = config_cache().read().unwrap_or_else(|_| exit(EXIT_POISONED));
    resolve_app_chat_state(&cache, Some(id))
}

/// Returns a consistent `ClientConfig` snapshot with per-connection `app_chat_state` overlaid from ONE
/// `CONFIG_CACHE` read guard (never locks `SHARED`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn client_config_for(identity: Option<profile::AppIdentity>) -> ClientConfig {
    let cache = config_cache().read().unwrap_or_else(|_| exit(EXIT_POISONED));
    let mut cfg = cache.client_config;
    cfg.app_chat_state = resolve_app_chat_state(&cache, identity);
    cfg
}

/// Applies an in-place single-field mutation to the live `Settings` without touching `SharedHandle` (WIN-W12 S7).
/// `mutate` runs twice: once on a snapshot (only to start worker threads outside `SHARED`), then on the
/// latest `g.settings` under the same lock that writes it back, so a field the watcher changed in between
/// (e.g. `ShuangpinScheme`/`ShuangpinCustomGen`) is never overwritten by a stale copy.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn update_in_place_field(mutate: impl Fn(&mut Settings)) -> u64 {
    let mut probe = {
        let g = lock_wait();
        g.settings.clone().unwrap_or_default()
    };
    mutate(&mut probe);
    if probe.rerank {
        ensure_rerank_thread();
    }
    if probe.prediction {
        pred::ensure_pred_thread();
    }
    let _pin = preload_simplified(probe.simplified_output);
    #[cfg(test)]
    probe::run_before_update_in_place_lock();
    let config_gen = {
        let mut g = lock_wait();
        let old = g.settings.clone().unwrap_or_default();
        let mut updated = old.clone();
        // If the watcher turned rerank/prediction on in between, its own path already started that thread.
        mutate(&mut updated);
        let setters_changed = affects_in_place_setter(&old, &updated);
        let flags = compute_learning_status_flags(&g);
        let mut next_cfg = updated.to_client_config(g.client_config.config_gen, g.rerank_levels_mask, flags);
        next_cfg.layout = g.live_layout;
        next_cfg.loaded_packs_mask = g.live_packs_mask;
        next_cfg.update_avail = g.update_avail;
        let cfg_changed = next_cfg != g.client_config;
        if setters_changed {
            g.left_known_empty = false;
            if let Some(eng) = g.eng.as_ref() {
                // SAFETY: live engine under `SHARED`.
                let sent = unsafe { apply_changed_setters_raw(eng.as_ptr(), &core_settings(&old, g.owner_dll), &core_settings(&updated, g.owner_dll)) };
                hold_commit(&mut g, sent);
            }
            if let Some(pending) = g.pending_eng.as_ref() {
                // SAFETY: live parked engine under `SHARED`. It has no composition, so nothing to send.
                let _ = unsafe { apply_changed_setters_raw(pending.eng.as_ptr(), &core_settings(&old, OwnerDll::CURRENT), &core_settings(&updated, OwnerDll::CURRENT)) };
            }
            // Re-read after setters: `set_english(false)` / `set_abbreviation(true)` can flush an open run and rewrite the learning store.
            next_cfg.learning_status_flags = compute_learning_status_flags(&g);
            if !updated.rerank {
                drop(rr().discard());
                RR_CHANGED.notify_all();
            }
            if !updated.prediction {
                pred::discard();
                if g.snap.as_ref().is_some_and(|s| !s.from_rerank) {
                    g.snap = None;
                }
            }
        }
        g.settings = Some(strip_plaintext_profiles(&updated));
        if setters_changed || cfg_changed {
            g.config_gen = g.config_gen.wrapping_add(1).max(1);
            next_cfg.config_gen = g.config_gen;
            g.client_config = next_cfg;
            CONFIG_GEN.store(g.config_gen, Ordering::Release);
            KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
            RERANK.store(updated.rerank, Ordering::Release);
        }
        sync_config_cache(&g);
        g.config_gen
    };
    #[cfg(test)]
    probe::run_after_commit_unlocked();
    config_gen
}

/// Refreshes per-boot hashed `AppProfiles` in place without touching `SharedHandle` or other settings (WIN-W12 S3/S7).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn update_app_profiles(app_profiles: BTreeMap<String, u8>) -> u64 {
    let new_hashed = profile::build_hashed_profiles(&app_profiles);
    let mut g = lock_wait();
    let changed = g.app_profiles_hashed.as_ref().map_or(!new_hashed.is_empty(), |old_h| *old_h != new_hashed);
    g.app_profiles_hashed = Some(new_hashed);
    if changed {
        g.config_gen = g.config_gen.wrapping_add(1).max(1);
        g.client_config.config_gen = g.config_gen;
        CONFIG_GEN.store(g.config_gen, Ordering::Release);
        sync_config_cache(&g);
    }
    g.config_gen
}

/// The folder of the user's files, and whether learning could be opened there.
pub struct UserDir {
    path: CString,
    learning_open: bool,
}

/// Opens what was learned and the words the user added in `learning_dir`, on a freshly warmed, unexposed engine before `install_with_learning`
/// (WIN-W4 §1.1). `None` only for a path the core cannot be given.
///
/// # Safety
/// `e` is a live, uniquely owned engine handle not yet shared with any other thread.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub unsafe fn open_user_files_raw(e: *mut ShanjieEngine, learning_dir: &Path) -> Option<UserDir> {
    let path = CString::new(learning_dir.to_str()?).ok()?;
    // SAFETY: caller contract.
    let learning_open = unsafe { open_user_files(e, &path) };
    Some(UserDir { path, learning_open })
}

/// Each file is opened whatever happened to the other one, and the next engine tries both again. Returns whether learning is open.
///
/// # Safety
/// As `open_user_files_raw`.
unsafe fn open_user_files(e: *mut ShanjieEngine, dir: &CStr) -> bool {
    // SAFETY: caller contract; `dir` is NUL-terminated UTF-8.
    unsafe {
        let learning = core_ffi::shanjie_engine_learning_open(e, dir.as_ptr()) == 0;
        // The engine keeps the outcome for `shanjie_engine_user_words_list`.
        let _ = core_ffi::shanjie_engine_user_words_open(e, dir.as_ptr());
        learning
    }
}

/// Clears learned choice memory (memory, pending learns, and files on disk) under `SHARED` (WIN-W4 §1.2, F3).
/// Returns `true` iff `shanjie_engine_learning_clear` returned 0.
pub fn clear_learning() -> bool {
    let mut g = lock_wait();
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return false;
    };
    // SAFETY: live engine under `SHARED`.
    let ok = unsafe { core_ffi::shanjie_engine_learning_clear(e) == 0 };
    g.client_config.learning_status_flags = compute_learning_status_flags(&g);
    sync_config_cache(&g);
    ok
}

/// A page of the words the user added as the core gave it; the core zeroes its strings when this goes.
struct CorePage(*mut ShanjieUserWords);

impl CorePage {
    /// `None`: the core gave none, which it does whatever the state of the file is, unless it is broken itself.
    ///
    /// # Safety
    /// `e` is a live engine handle under `SHARED`.
    unsafe fn of(e: *mut ShanjieEngine, offset: u32, limit: u32) -> Option<CorePage> {
        let mut p = ptr::null_mut();
        // SAFETY: caller contract; `p` is a valid out pointer.
        let rc = unsafe { core_ffi::shanjie_engine_user_words_list(e, offset, limit, &mut p) };
        (rc == 0 && !p.is_null()).then_some(CorePage(p))
    }

    fn get(&self) -> &ShanjieUserWords {
        // SAFETY: a page of the core, live until `drop`.
        unsafe { &*self.0 }
    }

    fn words(&self) -> &[ShanjieUserWord] {
        let p = self.get();
        if p.items.is_null() {
            return &[];
        }
        // SAFETY: `count` words of a live page.
        unsafe { std::slice::from_raw_parts(p.items, p.count as usize) }
    }

    fn message(&self) -> UserWords {
        // SAFETY: NUL-terminated UTF-8 of a live page. The text is borrowed, so the one copy is that of the message.
        let text = |s: *const std::os::raw::c_char| utf16_of(unsafe { CStr::from_ptr(s) }.to_str().unwrap_or_default());
        let p = self.get();
        UserWords {
            status: user_words::Status {
                version: p.version,
                state: p.state as u8,
                reason: p.reason as u8,
                total: p.total,
                unreadable: p.unreadable,
                has_corrupt: p.has_corrupt != 0,
            },
            items: self.words().iter().map(|w| UserWord { unfinished: w.flags & 1 != 0, reading: text(w.reading), word: text(w.word) }).collect(),
        }
    }
}

impl Drop for CorePage {
    fn drop(&mut self) {
        // SAFETY: a page of the core, freed once; any thread may do that.
        unsafe { core_ffi::shanjie_user_words_free(self.0) };
    }
}

/// The numbers of the core about a file of words.
struct CoreImport(*mut ShanjieUserWordsImportResult);

impl CoreImport {
    fn message(&self) -> ImportUserWordsResult {
        // SAFETY: NULL or a result of the core, live until `drop`.
        let Some(r) = (unsafe { self.0.as_ref() }) else { return ImportUserWordsResult::failed(user_words::IMPORT_INTERNAL) };
        // SAFETY: `error_count` rows of a live result.
        let rows = if r.errors.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(r.errors, r.error_count as usize) } };
        ImportUserWordsResult {
            code: user_words::IMPORT_DONE,
            valid_new: r.valid_new,
            duplicate: r.duplicate,
            invalid: r.invalid,
            over_cap: r.over_cap,
            applied: r.applied != 0,
            errors: rows.iter().take(user_words::IMPORT_ERRORS_MAX).map(|e| (e.line_no, e.reason_code)).collect(),
        }
    }
}

impl Drop for CoreImport {
    fn drop(&mut self) {
        // SAFETY: NULL or a result of the core, freed once; any thread may do that.
        unsafe { core_ffi::shanjie_user_words_import_free(self.0) };
    }
}

/// How the core ranks the words of a reading; it zeroes its strings when this goes.
struct CoreInspect(*mut ShanjieInspectResult);

/// `InspectReadingResult::learning_read` and `learning_unavailable`. The switch hides all that is the user's; the file of what was learned is one of two,
/// and without it the core still ranks with the words the user added.
fn learned_of(g: &Shared) -> (bool, bool) {
    (g.learning_read && !g.learning_unavailable, g.learning_read && g.learning_unavailable)
}

impl CoreInspect {
    fn message(&self, learning_read: bool) -> Zeroed<InspectReadingResult> {
        // SAFETY: NULL or a result of the core, live until `drop`.
        match unsafe { self.0.as_ref() } {
            // SAFETY: as above.
            Some(r) => unsafe { inspect_message(r, learning_read) },
            None => Zeroed::new(InspectReadingResult::failed(inspect::FAILED, learning_read)),
        }
    }
}

/// The first readings of `r`, each with the same number of words at most, so that all of it fits in one message. What the message cannot hold, or its reader
/// would not take, is left out and said to be (`truncated`). A number that is none is a failure of the whole.
///
/// # Safety
/// `r` is as the core gives it: `group_count` groups of `candidate_count` words (NULL for none), with NUL-terminated texts, all of them live.
pub(crate) unsafe fn inspect_message(r: &ShanjieInspectResult, learning_read: bool) -> Zeroed<InspectReadingResult> {
    // SAFETY: caller contract.
    let all = if r.groups.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(r.groups, r.group_count as usize) } };
    let words = |g: &ShanjieInspectGroup| {
        // SAFETY: caller contract.
        if g.candidates.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(g.candidates, g.candidate_count as usize) } }
    };
    // SAFETY: caller contract. The text is borrowed, so the one copy is that of the message.
    let text = |s: *const std::os::raw::c_char| Zeroed::new(utf16_of(unsafe { CStr::from_ptr(s) }.to_str().unwrap_or_default()));
    let first = &all[..all.len().min(inspect::GROUPS_MAX)];
    let each = inspect::words_each(&first.iter().map(|g| words(g).len()).collect::<Vec<_>>());
    let mut m = Zeroed::new(InspectReadingResult {
        code: inspect::DONE,
        learning_read,
        learning_unavailable: false,
        truncated: all.len() > first.len(),
        groups: Vec::with_capacity(first.len()),
    });
    for g in first {
        let reading = text(g.reading);
        if !inspect::reading_ok(&reading) {
            m.truncated = true;
            continue;
        }
        let (all, kept) = (words(g), words(g).len().min(each));
        m.truncated |= kept < all.len();
        let mut candidates = Zeroed::new(Vec::with_capacity(kept));
        for c in &all[..kept] {
            if ![c.base_score, c.effective_score, c.learned_weight].iter().all(|n| n.is_finite()) {
                return Zeroed::new(InspectReadingResult::failed(inspect::FAILED, learning_read));
            }
            let word = text(c.word);
            let source = u8::try_from(c.source).ok().filter(|s| *s <= inspect::SRC_MAX);
            let context_match = u8::try_from(c.context_match).ok().filter(|m| *m <= inspect::CTX_MAX);
            let (Some(source), Some(context_match), true) = (source, context_match, inspect::word_ok(&word) && c.rank != 0) else {
                m.truncated = true;
                continue;
            };
            candidates.push(InspectCandidate {
                word: word.into_inner(),
                rank: c.rank,
                source,
                rule_flags: c.rule_flags & inspect::RULES_MASK,
                context_match,
                base_score: c.base_score,
                effective_score: c.effective_score,
                learned_weight: c.learned_weight,
                last_used_day: c.last_used_day,
            });
        }
        m.groups.push(InspectGroup { reading: reading.into_inner(), candidates: candidates.into_inner() });
    }
    m
}

impl Drop for CoreInspect {
    fn drop(&mut self) {
        // SAFETY: NULL or a result of the core, freed once; any thread may do that.
        unsafe { core_ffi::shanjie_inspect_free(self.0) };
    }
}

/// The answer to `ImportUserWords`. While someone composes where nothing may be learned the core refuses it (`IMPORT_NOT_NOW`), a preview too.
fn import_user_words(format: u8, col_order: u8, dry_run: bool, data: &[u8]) -> Option<ImportUserWordsResult> {
    let mut p = ptr::null_mut();
    let (rc, result) = {
        let mut g = lock_wait();
        let e = g.eng.as_ref()?.as_ptr();
        read_learned_when_idle(&mut g);
        // SAFETY: live engine under `SHARED`; `data` is a live slice and `p` a valid out pointer.
        let rc = unsafe {
            core_ffi::shanjie_engine_user_words_import(e, data.as_ptr(), data.len(), u32::from(format), u32::from(col_order), u32::from(dry_run), &mut p)
        };
        (rc, CoreImport(p))
    };
    Some(match rc {
        0 => result.message(),
        core_ffi::SHANJIE_ERR_INVALID => ImportUserWordsResult::failed(user_words::IMPORT_INVALID),
        core_ffi::SHANJIE_ERR_LOAD => ImportUserWordsResult::failed(user_words::IMPORT_FAILED),
        core_ffi::SHANJIE_NO_CHANGE => ImportUserWordsResult::failed(user_words::IMPORT_NOT_NOW),
        core_ffi::SHANJIE_FULL => ImportUserWordsResult::failed(user_words::IMPORT_FULL),
        core_ffi::SHANJIE_UNAVAILABLE => ImportUserWordsResult::failed(user_words::IMPORT_UNAVAILABLE),
        _ => ImportUserWordsResult::failed(user_words::IMPORT_INTERNAL),
    })
}

/// The answer to `InspectReading`. While someone composes where what was learned may not be seen it is not looked at here either, and the answer says so.
fn inspect_reading(query: &[u8], left_ctx: &[u8]) -> Option<Zeroed<InspectReadingResult>> {
    let mut p = ptr::null_mut();
    let (rc, result, (learning_read, learning_unavailable)) = {
        let mut g = lock_wait();
        let e = g.eng.as_ref()?.as_ptr();
        read_learned_when_idle(&mut g);
        // SAFETY: live engine under `SHARED`; both are live slices and `p` a valid out pointer.
        let rc = unsafe { core_ffi::shanjie_engine_inspect_reading(e, query.as_ptr(), query.len(), left_ctx.as_ptr(), left_ctx.len(), &mut p) };
        (rc, CoreInspect(p), learned_of(&g))
    };
    let mut answer = match rc {
        0 => result.message(learning_read),
        core_ffi::SHANJIE_ERR_INVALID => Zeroed::new(InspectReadingResult::failed(inspect::INVALID, learning_read)),
        core_ffi::SHANJIE_ERR_LOAD => Zeroed::new(InspectReadingResult::failed(inspect::NO_MODEL, learning_read)),
        _ => Zeroed::new(InspectReadingResult::failed(inspect::FAILED, learning_read)),
    };
    answer.learning_unavailable = learning_unavailable;
    Some(answer)
}

/// The answer to a message about the words the user added (docs/spec/user-words.md §6.1) or how words are ranked, for a client the caller has let in. `None`
/// ends the connection: another message, or no page from the core. `SHARED` is held only for the core; the message is made after it.
pub fn user_words(m: &ClientMsg) -> Option<Zeroed<ServerMsg>> {
    let done = |rc: i32| ServerMsg::UserWordsDone {
        code: match rc {
            0 => user_words::DONE,
            core_ffi::SHANJIE_UNAVAILABLE => user_words::UNAVAILABLE,
            core_ffi::SHANJIE_STALE => user_words::STALE,
            _ => user_words::FAILED,
        },
    };
    let answer = match *m {
        ClientMsg::ListUserWords { offset, limit } => {
            // The core has no page of no words, but there are none that far.
            let (offset, limit) = if limit == 0 { (u32::MAX, 1) } else { (offset, u32::from(limit)) };
            let page = {
                let g = lock_wait();
                // SAFETY: live engine under `SHARED`.
                unsafe { CorePage::of(g.eng.as_ref()?.as_ptr(), offset, limit) }
            }?;
            ServerMsg::UserWords(page.message())
        }
        // SAFETY: `change_user_words` gives them the live engine under `SHARED`.
        ClientMsg::RemoveUserWord { version, index } => done(change_user_words(|e| unsafe { remove_user_word(e, version, index) })?),
        // SAFETY: as above.
        ClientMsg::DiscardUnreadable { version, what } => done(change_user_words(|e| unsafe { core_ffi::shanjie_engine_user_words_discard(e, version, u32::from(what)) })?),
        // SAFETY: as above.
        ClientMsg::ClearUserWords => done(change_user_words(|e| unsafe { core_ffi::shanjie_engine_user_words_clear(e) })?),
        ClientMsg::ImportUserWords { format, col_order, dry_run, ref data } => ServerMsg::ImportUserWordsResult(import_user_words(format, col_order, dry_run, data)?),
        ClientMsg::InspectReading { ref query, ref left_ctx } => ServerMsg::InspectReadingResult(inspect_reading(query, left_ctx)?.into_inner()),
        _ => return None,
    };
    Some(Zeroed::new(answer))
}

/// `change` with the live engine under `SHARED`. A removal also writes what was learned.
fn change_user_words(change: impl FnOnce(*mut ShanjieEngine) -> i32) -> Option<i32> {
    let mut g = lock_wait();
    let rc = change(g.eng.as_ref()?.as_ptr());
    sync_learning_flags_if_changed(&mut g);
    Some(rc)
}

/// Removes the word at position `index` of the list with this version: the one the user was shown there. The code of the core.
///
/// # Safety
/// `e` is a live engine handle under `SHARED`.
unsafe fn remove_user_word(e: *mut ShanjieEngine, version: u64, index: u32) -> i32 {
    // SAFETY: caller contract.
    let Some(page) = (unsafe { CorePage::of(e, index, 1) }) else { return core_ffi::SHANJIE_ERR_INTERNAL };
    let p = page.get();
    match page.words().first() {
        _ if p.state == u32::from(user_words::STATE_CLOSED) => core_ffi::SHANJIE_UNAVAILABLE,
        // SAFETY: caller contract; the strings are those of a live page.
        Some(w) if p.version == version => unsafe { core_ffi::shanjie_engine_user_word_remove(e, w.reading, w.word) },
        _ => core_ffi::SHANJIE_STALE,
    }
}

/// Lazy one-time spawn of the background rerank thread (called at initial install when `rerank` is on,
/// or on hot-reload when `Rerank` transitions `0 -> 1`).
pub fn ensure_rerank_thread() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        #[cfg(test)]
        probe::RERANK_THREAD_STARTS.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().spawn(|| {
            guard::run((), || rerank_thread());
            exit(EXIT_RERANK)
        });
        if spawned.is_err() {
            exit(EXIT_RERANK);
        }
    });
}

/// Queries the loaded small model's supported rerank strengths bitmask (`0..=7`).
///
/// # Safety
/// `e` is a live engine handle used exclusively on the calling thread or under `SHARED`.
unsafe fn query_rerank_levels(e: *mut ShanjieEngine) -> u8 {
    let mut mask = 0u32;
    // SAFETY: caller contract; `mask` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_rerank_levels(e, &mut mask) };
    if rc == 0 {
        (mask & 0x07) as u8
    } else {
        0
    }
}

/// Extracts a `ShanjieShared` handle from a freshly loaded engine (before `install`).
///
/// # Safety
/// `e` is a live engine handle with a loaded n-gram model, used exclusively on this thread.
pub unsafe fn share(e: *mut ShanjieEngine) -> Option<SharedHandle> {
    let mut s: *mut ShanjieShared = ptr::null_mut();
    // SAFETY: caller contract; `s` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_share(e, &mut s) };
    if rc == 0 && !s.is_null() {
        // SAFETY: caller contract (live engine on this thread); MEM-MODE-SWITCH-1 thread rule: read where the engine is used.
        Some(SharedHandle(s, unsafe { core_ffi::shanjie_engine_asset_mode(e) }))
    } else {
        None
    }
}

impl SharedHandle {
    /// The load mode of the engines this handle builds (0 memory first, 1 speed first).
    pub fn asset_mode(&self) -> u32 {
        self.1
    }
}

/// Clones `settings` without plaintext `app_profiles` so `Shared` stores only per-boot hashed overrides (F8).
fn strip_plaintext_profiles(settings: &Settings) -> Settings {
    let mut s = settings.clone();
    s.app_profiles.clear();
    s
}

/// Puts a loaded engine in place with `settings` and what `open_user_files_raw` opened on it (WIN-W4 §1.1);
/// from now on clients are welcome.
pub fn install_with_learning(e: *mut ShanjieEngine, settings: &Settings, user_dir: Option<UserDir>) {
    if settings.rerank {
        ensure_rerank_thread();
    }
    let layout = settings.layout.min(3);
    let packs_mask = active_packs_mask(settings);
    if settings.prediction {
        pred::ensure_pred_thread();
    }
    // SAFETY: `e` is not yet shared with any other thread.
    let levels_mask = unsafe { query_rerank_levels(e) };
    let hashed_profiles = profile::build_hashed_profiles(&settings.app_profiles);
    // SAFETY: uniquely owned handle from `load_with_settings` / `warmed_with_settings`, created with `layout` and `packs_mask`.
    let eng_box = unsafe { EngineBox::from_raw_layout_packs(e, layout, packs_mask) };
    let (old, old_pending) = {
        let mut g = lock_wait();
        let old_pending = g.pending_eng.take().map(|p| p.eng);
        g.live_layout = layout;
        g.live_packs_mask = packs_mask;
        // New core engine always starts at profile 0 (chat); reset tracker so next key re-applies formal if needed.
        g.profile = 0;
        g.space_commits_ready = false;
        g.marking = false;
        g.ctx_allow_learning = false;
        g.rerank_levels_mask = levels_mask;
        g.config_gen = g.config_gen.wrapping_add(1).max(1);
        g.learning_unavailable = !user_dir.as_ref().is_some_and(|d| d.learning_open);
        g.learning_dir = user_dir.map(|d| d.path);
        g.learning_read = true; // the core starts with it
        g.eng_gen = g.eng_gen.wrapping_add(1);
        let old = g.eng.replace(eng_box);
        let flags = compute_learning_status_flags(&g);
        g.client_config = settings.to_client_config(g.config_gen, levels_mask, flags);
        g.client_config.layout = layout;
        g.client_config.loaded_packs_mask = packs_mask;
        g.client_config.update_avail = g.update_avail;
        g.settings = Some(strip_plaintext_profiles(settings));
        g.app_profiles_hashed = Some(hashed_profiles);
        CONFIG_GEN.store(g.config_gen, Ordering::Release);
        KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
        RERANK.store(settings.rerank, Ordering::Release);
        sync_config_cache(&g);
        (old, old_pending)
    };
    // Old engines (if any, e.g. in tests) dropped strictly OUTSIDE `SHARED`.
    drop_displaced_engines(old, old_pending);
    touch_activity();
    READY.store(true, Ordering::Release);
}

/// Puts a loaded engine in place with `settings` (no persistent learning store); from now on clients are welcome.
#[cfg(test)]
pub fn install_with_settings(e: *mut ShanjieEngine, settings: &Settings) {
    install_with_learning(e, settings, None);
}

/// Compatibility wrapper for W0/W1 tests (`scheme`, `rerank`, `prediction = false`).
#[cfg(test)]
pub fn install(e: *mut ShanjieEngine, scheme: u32, rerank: bool) {
    let s = Settings { key_scheme: (scheme as u8).min(2), rerank, prediction: false, ..Settings::default() };
    install_with_settings(e, &s);
}

/// Whether `a` and `b` differ in a rebuild-requiring setting (`Packs & 0x1FF`, `Layout`, or `chewing_lists`: the Windows
/// punctuation table is installed only when the engine is built (`configure_engine_raw`), so a switch into or out of libchewing's
/// lists takes a rebuild to match a fresh start; the registry clamps `KeyScheme` and `PunctLayout` to 1, so on Windows it never changes).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn affects_rebuild(a: &Settings, b: &Settings) -> bool {
    active_packs_mask(a) != active_packs_mask(b)
        || a.layout.min(3) != b.layout.min(3)
        || chewing_lists(a) != chewing_lists(b)
        || asset_mode_of(a) != asset_mode_of(b)
}

/// The load mode `s` asks for (docs/spec/c-abi.md §5.6): 1 speed first; 0 memory first for 0 and for anything out of range, the
/// same rule `Settings::from_lookup` applies to the stored value.
pub(crate) fn asset_mode_of(s: &Settings) -> u32 {
    u32::from(s.asset_mode == settings::ASSET_MODE_MAX)
}

/// Whether the core lists libchewing's `↓` rows (docs/spec/keys-and-composition.md §8.3: key scheme 2 with punctuation layout 2,
/// or punctuation layout 3 on Zhuyin layouts where it falls back to layout 2), so no Windows punctuation table goes in;
/// with any other combination the Windows table brings `—` and `…` (LINUX-C8 review F2 and F-A).
pub(crate) fn chewing_lists(s: &Settings) -> bool {
    s.key_scheme >= 2
        && (s.punct_layout == 2
            || (s.punct_layout >= 3 && !matches!(s.layout.min(3), 2 | 3)))
}

/// Whether any W3-active English engine setter changed (`English`, `EnglishReversalGuard`, `EnglishKeyOrder`, `EnglishOverwrite`, `EnglishRawPreedit`, `EnglishLowerFirst`).
pub(crate) fn affects_w3_english_setter(old: &Settings, new: &Settings) -> bool {
    old.english != new.english
        || old.english_reversal_guard != new.english_reversal_guard
        || old.english_key_order != new.english_key_order
        || old.english_overwrite != new.english_overwrite
        || old.english_raw_preedit != new.english_raw_preedit
        || old.english_lower_first != new.english_lower_first
}

/// Whether `a` and `b` differ in any in-place engine setter active in WIN-W1/W2/W3/W7/W8.
pub(crate) fn affects_in_place_setter(a: &Settings, b: &Settings) -> bool {
    a.affects_w1_engine_setter(b)
        || a.candidate_forward != b.candidate_forward
        || a.selection_keys != b.selection_keys
        || a.prediction != b.prediction
        || a.candidate_vertical != b.candidate_vertical
        || (a.fuzzy_flags & settings::FUZZY_ALL_MASK) != (b.fuzzy_flags & settings::FUZZY_ALL_MASK)
        || a.tone3_sandhi != b.tone3_sandhi
        || a.abbreviation != b.abbreviation
        || a.punct_layout.min(3) != b.punct_layout.min(3)
        || a.ctrl_punct_choice() != b.ctrl_punct_choice()
        || a.symbol_menu_on() != b.symbol_menu_on()
        || a.backtick_key_code() != b.backtick_key_code()
        || a.shift_punct != b.shift_punct
        || a.shift_letter != b.shift_letter
        || a.user_word_marking_on() != b.user_word_marking_on()
        || a.space_behavior.min(2) != b.space_behavior.min(2)
        || a.effective_half_punct_mask() != b.effective_half_punct_mask()
        || affects_w3_english_setter(a, b)
        || a.affects_shuangpin(b)
}

/// Whether any host-relevant setting (rebuild setting, in-place engine setters, `ClientConfig`, diagnostics, or `ShiftEnterCommitOnly`) changed.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn affects_anything(a: &Settings, b: &Settings) -> bool {
    affects_rebuild(a, b)
        || affects_in_place_setter(a, b)
        || a.affects_client_config(b)
        || a.diag_log != b.diag_log
        || a.shift_enter_commit_only != b.shift_enter_commit_only
}

/// Resets core `self.ascii` to 0 under `SHARED` so a subsequent owner or session never inherits `ascii = 1`.
///
/// # Safety
/// `e` is a live engine handle under `SHARED` or exclusively owned before install.
unsafe fn reset_ascii_raw(e: *mut ShanjieEngine) {
    // SAFETY: caller contract; snapshot freed at once.
    let _ = unsafe { snap(|o| core_ffi::shanjie_engine_set_ascii(e, 0, o)) };
}

/// Resets core `self.full_width` to 0 under `SHARED` so a subsequent owner or session never inherits `full_width = 1`.
///
/// # Safety
/// `e` is a live engine handle under `SHARED` or exclusively owned before install.
unsafe fn reset_full_width_raw(e: *mut ShanjieEngine) {
    // SAFETY: caller contract; snapshot freed at once.
    let _ = unsafe { snap(|o| core_ffi::shanjie_engine_set_full_width(e, 0, o)) };
}

/// Whether the current live `Settings` / `ClientConfig` allows full-width (`key_scheme ∈ {1, 2}` and Zhuyin `layout <= 1`).
/// Lock-free from `SHARED` (reads `CONFIG_CACHE` only).
pub fn full_width_allowed() -> bool {
    let cfg = client_config();
    matches!(cfg.key_scheme, 1 | 2) && cfg.layout <= 1
}

/// Same predicate evaluated under `SHARED` from live settings and `g.live_layout`.
fn full_width_allowed_locked(g: &Shared) -> bool {
    let scheme = g.settings.as_ref().map_or(g.client_config.key_scheme, |s| s.key_scheme);
    matches!(scheme, 1 | 2) && g.live_layout <= 1
}

/// The DLL at the other end of a connection (on Linux the fcitx5 addon, which has the same `client.rs`), as its `Hello` names it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OwnerDll {
    pub ver: WireVer,
    /// `Hello.build_hash` is this host's own. The DLL compares the same two numbers when it reads `Welcome`.
    pub same_build: bool,
}

impl OwnerDll {
    /// A DLL that came with this host.
    pub const CURRENT: OwnerDll = OwnerDll { ver: WireVer::V21, same_build: true };

    /// Whether it draws in its degraded mode (`sanitize_mismatched_out`): every DLL does in front of a host of another build, one that speaks this
    /// protocol included. An old protocol is another build whatever its hash says.
    pub const fn degraded(self) -> bool {
        self.ver.is_old() || !self.same_build
    }
}

/// What the core runs with: the user's settings, but for the eight below (`core_settings` decides them).
struct CoreSettings<'a> {
    user: &'a Settings,
    symbol_menu: bool,
    vertical_expand: bool,
    candidate_vertical: bool,
    full_width_keys: bool,
    ctrl_punct: u8,
    shift_punct: u8,
    selection_keys: u8,
    user_word_marking: bool,
}

/// The settings the core runs with while a connection owns it: the one place that knows about old DLLs (WIN-PROTO-COMPAT §4.3.1). A DLL of another build
/// (`OwnerDll::degraded`) draws every candidate window as one column of at most 9, and none over an empty composition: up to 1.3.1 it refuses the answer,
/// from 1.3.2 on it takes it and drops the window (`sanitize_mismatched_out`), which leaves the core in a menu nobody sees. With these three as the user
/// set them, a digit or Enter would send a candidate it does not show. Nothing is marked for one either (`user_word_marking`): it does not say that Enter
/// adds a word now, and would send the composition with the Enter that repeats while the key is held down. The other four go by the protocol, whatever the
/// build: three of them by whether it has the fields of 1.4.0 (`WireVer::knows_v20_habits`). 1.3.0 and older do not know the full-width state either:
/// `Shift+Space` would change nothing they can show and the space would be lost, so it stays the space it is in those versions (`full_width_keys`). A DLL
/// older than 1.4.0 also decides by the key scheme alone which Ctrl and Shift symbol keys are the core's with nothing composed: with the Ctrl keys off
/// (`CtrlPunctMode` 2) it would take one the core passes on, and the app would lose it, and full-width Shift symbols (`ShiftPunct` 1) would work in a
/// composition only. Both follow the key scheme for it, as in its own version. It numbers the cells 1-9 whatever the answer says, so the letters of
/// `SelectionKeys` 1 pick nothing for it and go on typing (`selection_keys`); that of 1.4.0, and one of another build that speaks this protocol, draws the
/// letters (`Out.candidate_keys`). Everything else, the prediction row included, stays the user's. Without an owner, and for a current one, all of it is
/// the user's (`vertical_expand` and `full_width_keys` have no setting: they are on).
fn core_settings(user: &Settings, owner: OwnerDll) -> CoreSettings<'_> {
    let (by_scheme, degraded) = (!owner.ver.knows_v20_habits(), owner.degraded());
    CoreSettings {
        user,
        symbol_menu: user.symbol_menu_on() && !degraded,
        vertical_expand: !degraded,
        candidate_vertical: user.candidate_vertical || degraded,
        full_width_keys: owner.ver.knows_full_width(),
        ctrl_punct: match user.ctrl_punct_choice() {
            2 if by_scheme => 0,
            c => c,
        },
        shift_punct: if by_scheme { 0 } else { user.shift_punct },
        selection_keys: if by_scheme { 0 } else { user.selection_keys },
        user_word_marking: user.user_word_marking_on() && !degraded,
    }
}

/// Applies the eight settings that depend on the owner, right after `own(Some)` in the same `SHARED` hold. On every takeover, not only when the
/// kind of owner changed: nothing puts them back when an owner leaves.
///
/// # Safety
/// `e` is `g.eng`'s live handle under `SHARED`.
unsafe fn apply_owner_settings_raw(e: *mut ShanjieEngine, s: &CoreSettings) -> bool {
    // SAFETY: caller contract; snapshots returned by setters are freed immediately by `snap`.
    unsafe {
        snap(|o| core_ffi::shanjie_engine_set_vertical_expand(e, i32::from(s.vertical_expand), o))
            && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, u32::from(s.candidate_vertical), o))
            && snap(|o| core_ffi::shanjie_engine_set_symbol_menu(e, u32::from(s.symbol_menu), o))
            && snap(|o| core_ffi::shanjie_engine_set_full_width_keys(e, u32::from(s.full_width_keys), o))
            && snap(|o| core_ffi::shanjie_engine_set_ctrl_punct(e, u32::from(s.ctrl_punct), o))
            && snap(|o| core_ffi::shanjie_engine_set_shift_punct(e, u32::from(s.shift_punct), o))
            && snap(|o| core_ffi::shanjie_engine_set_selection_keys(e, u32::from(s.selection_keys), o))
            && snap(|o| core_ffi::shanjie_engine_set_user_word_marking(e, u32::from(s.user_word_marking), o))
    }
}

/// Applies all active in-place setters (`VerticalExpand`, `KeyScheme`, `CandidateForward`, `SelectionKeys`, `UserWordMarking`, `DemoteSensitive`, `Rerank`, `RerankLevel`,
/// `Prediction`, `CandidateVertical`, `FuzzyFlags`, `Tone3Sandhi`, `Abbreviation`, `PunctLayout`, `HalfPunct`/`HalfPunctMask`,
/// `English`, `EnglishReversalGuard`, `EnglishKeyOrder`, `EnglishOverwrite`, `EnglishRawPreedit`, `EnglishLowerFirst`) to a single engine.
///
/// # Safety
/// `e` is a live engine handle, used exclusively on the calling thread or under `SHARED`.
unsafe fn apply_active_setters_raw(e: *mut ShanjieEngine, cs: &CoreSettings) -> bool {
    let s = cs.user;
    // LINUX-C8: the core accepts key scheme 2 and punctuation layouts 2 and 3 (docs/spec/linux.md).
    let scheme = u32::from(s.key_scheme.min(2));
    let forward = u32::from(s.candidate_forward);
    let selection_keys = u32::from(cs.selection_keys);
    let marking = u32::from(cs.user_word_marking);
    let demote = u32::from(s.demote_sensitive);
    let rerank = u32::from(s.rerank);
    let level = u32::from(s.rerank_level.min(2));
    let pred = u32::from(s.prediction);
    let expand = i32::from(cs.vertical_expand);
    let vertical = u32::from(cs.candidate_vertical);
    let fuzzy = s.fuzzy_flags & settings::FUZZY_ALL_MASK;
    let tone3 = u32::from(s.tone3_sandhi);
    let abbr = u32::from(s.abbreviation);
    let punct_layout = u32::from(s.punct_layout.min(3));
    let ctrl_punct = u32::from(cs.ctrl_punct);
    let shift_punct = u32::from(cs.shift_punct);
    let backtick_key = u32::from(s.backtick_key_code());
    let shift_letter = u32::from(s.shift_letter);
    let symbol_menu = u32::from(cs.symbol_menu);
    let full_width_keys = u32::from(cs.full_width_keys);
    let space_behavior = u32::from(s.space_behavior.min(2));
    let half_punct = s.effective_half_punct_mask();
    let english = u32::from(s.english);
    let rev_guard = u32::from(s.english_reversal_guard);
    let key_order = u32::from(s.english_key_order);
    let overwrite = u32::from(s.english_overwrite);
    let raw_preedit = u32::from(s.english_raw_preedit);
    let lower_first = u32::from(s.english_lower_first);
    // SAFETY: caller contract; snapshots returned by setters are freed immediately by `snap`.
    unsafe {
        snap(|o| core_ffi::shanjie_engine_set_vertical_expand(e, expand, o))
            && snap(|o| core_ffi::shanjie_engine_set_demote(e, demote, o))
            && snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, scheme, o))
            && snap(|o| core_ffi::shanjie_engine_set_candidate_forward(e, forward, o))
            && snap(|o| core_ffi::shanjie_engine_set_selection_keys(e, selection_keys, o))
            && snap(|o| core_ffi::shanjie_engine_set_user_word_marking(e, marking, o))
            && snap(|o| core_ffi::shanjie_engine_set_rerank(e, rerank, o))
            && snap(|o| core_ffi::shanjie_engine_set_rerank_level(e, level, o))
            && snap(|o| core_ffi::shanjie_engine_set_prediction(e, pred, o))
            && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, vertical, o))
            && snap(|o| core_ffi::shanjie_engine_set_fuzzy(e, fuzzy, o))
            && snap(|o| core_ffi::shanjie_engine_set_tone3(e, tone3, o))
            && snap(|o| core_ffi::shanjie_engine_set_abbreviation(e, abbr, o))
            && snap(|o| core_ffi::shanjie_engine_set_punct_layout(e, punct_layout, o))
            && snap(|o| core_ffi::shanjie_engine_set_ctrl_punct(e, ctrl_punct, o))
            && snap(|o| core_ffi::shanjie_engine_set_symbol_menu(e, symbol_menu, o))
            && snap(|o| core_ffi::shanjie_engine_set_backtick_key(e, backtick_key, o))
            && snap(|o| core_ffi::shanjie_engine_set_shift_punct(e, shift_punct, o))
            && snap(|o| core_ffi::shanjie_engine_set_shift_letter(e, shift_letter, o))
            && snap(|o| core_ffi::shanjie_engine_set_full_width_keys(e, full_width_keys, o))
            && snap(|o| core_ffi::shanjie_engine_set_space_behavior(e, space_behavior, o))
            && snap(|o| core_ffi::shanjie_engine_set_half_punct(e, half_punct, o))
            && snap(|o| core_ffi::shanjie_engine_set_english(e, english, o))
            && snap(|o| core_ffi::shanjie_engine_set_english_reversal_guard(e, rev_guard, o))
            && snap(|o| core_ffi::shanjie_engine_set_english_key_order(e, key_order, o))
            && snap(|o| core_ffi::shanjie_engine_set_english_overwrite(e, overwrite, o))
            && snap(|o| core_ffi::shanjie_engine_set_english_raw_preedit(e, raw_preedit, o))
            && snap(|o| core_ffi::shanjie_engine_set_english_lower_first(e, lower_first, o))
    }
}

/// Built-in Windows punctuation candidate table (`shanjie_engine_set_punctuation`,
/// `docs/spec/keys-and-composition.md` §8.3, `docs/spec/windows-tip.md` §3.4).
///
/// Preserves all 10 rows of `core::engine::DEFAULT_PUNCT` verbatim (`，`, `。`, `：`, `「`, `」`,
/// `、`, `『`, `』`, `‘`, `“`), extends with public MIT-sourced `……` / `⋯⋯` / `…` / `——` / `—`
/// from `data/lexicon/bopomola-data.txt`, and adds the 7 `MS_DEFAULT_PUNCT` rows (`【`, `】`, `；`,
/// `｛`, `｝`, `［`, `］`) so Windows default `key_scheme == 1` reaches all 19 everyday Taiwan marks
/// within page 1 (both via `Ctrl+`/`Ctrl+Shift+` and via backtick leader `` ` ``+`[`/`]`):
/// - `。` appends `……` (U+2026 U+2026), `⋯⋯` (U+22EF U+22EF), and `…` (U+2026)
/// - `、` appends `——` (U+2014 U+2014) and `—` (U+2014)
/// - `～` adds `——` (U+2014 U+2014) and `—` (U+2014)
/// - `【` / `】` / `；` / `｛` / `｝` / `［` / `］` mirror `core::engine::MS_DEFAULT_PUNCT`
const WINDOWS_PUNCT_TABLE_BYTES: &[u8] = concat!(
    "，\t〈\t《\t︿\t︽\n",
    "。\t．\t〉\t》\t﹀\t︾\t……\t⋯⋯\t…\n",
    "：\t；\n",
    "「\t『\t《\t〔\t｛\t〈\t【\t〖\n",
    "」\t』\t》\t〕\t｝\t〉\t】\t〗\n",
    "、\t＼\t／\t——\t—\n",
    "『\t「\t《\t〔\t｛\t〈\t【\t〖\n",
    "』\t」\t》\t〕\t｝\t〉\t】\t〗\n",
    "‘\t’\n",
    "“\t”\n",
    "～\t——\t—\n",
    "【\t「\t『\t（\t《\t〔\t｛\t〈\t〖\n",
    "】\t」\t』\t）\t》\t〕\t｝\t〉\t〗\n",
    "；\t：\n",
    "｛\t（\t「\t『\t【\t《\t〔\t〈\n",
    "｝\t）\t」\t』\t】\t》\t〕\t〉\n",
    "［\t「\t『\t【\t（\t《\t〔\t｛\t〈\n",
    "］\t」\t』\t】\t）\t》\t〕\t｝\t〉\n\0",
)
.as_bytes();

const WINDOWS_PUNCT_TABLE_CSTR: &CStr = match CStr::from_bytes_with_nul(WINDOWS_PUNCT_TABLE_BYTES) {
    Ok(s) => s,
    Err(_) => panic!("WINDOWS_PUNCT_TABLE_BYTES must not contain interior NULs"),
};

#[cfg(test)]
pub const WINDOWS_PUNCT_TABLE: &str = match WINDOWS_PUNCT_TABLE_CSTR.to_str() {
    Ok(s) => s,
    Err(_) => panic!("WINDOWS_PUNCT_TABLE_BYTES must be valid UTF-8"),
};

/// Validates a punctuation candidate table against `docs/spec/keys-and-composition.md` §8.3:
/// non-empty, <= 64 KiB, <= 1,000 non-empty lines, col 0 = single Unicode scalar key,
/// cols 1+ = one or more non-empty alternatives.
#[cfg(test)]
pub fn validate_punct_table(table: &str) -> Result<Vec<(char, Vec<&str>)>, &'static str> {
    const MAX_BYTES: usize = 64 * 1024;
    const MAX_LINES: usize = 1000;
    if table.len() > MAX_BYTES {
        return Err("punctuation table exceeds 64 KiB");
    }
    let lines: Vec<&str> = table.split('\n').filter(|l| !l.is_empty()).collect();
    if lines.is_empty() || lines.len() > MAX_LINES {
        return Err("punctuation table line count out of range");
    }
    let mut rows = Vec::with_capacity(lines.len());
    for line in lines {
        let mut fields = line.split('\t');
        let mut key_chars = fields.next().unwrap_or("").chars();
        let (Some(mark), None) = (key_chars.next(), key_chars.next()) else {
            return Err("punctuation key must be a single Unicode scalar");
        };
        let alts: Vec<&str> = fields.collect();
        if alts.is_empty() || alts.iter().any(|s| s.is_empty()) {
            return Err("punctuation row must have non-empty alternatives");
        }
        rows.push((mark, alts));
    }
    Ok(rows)
}

/// Installs the built-in Windows punctuation candidate table on `e`.
///
/// # Safety
/// `e` is a live engine handle, used exclusively on the calling thread or under `SHARED`.
pub unsafe fn apply_windows_punctuation_raw(e: *mut ShanjieEngine) -> bool {
    // SAFETY: caller contract; `WINDOWS_PUNCT_TABLE_CSTR` is static, valid UTF-8, and NUL-terminated.
    unsafe { core_ffi::shanjie_engine_set_punctuation(e, WINDOWS_PUNCT_TABLE_CSTR.as_ptr()) == 0 }
}

/// Applies async prediction, vertical expand, active W1/W2/W3/W6/W7/W8 settings, ascii=0,
/// learning off, and the built-in Windows punctuation candidate table to a newly created engine handle.
///
/// # Safety
/// `e` is a live, uniquely owned `ShanjieEngine` handle not yet installed.
unsafe fn configure_engine_raw(e: *mut ShanjieEngine, settings: &Settings) -> bool {
    // SAFETY: caller contract; snapshots returned by setters are freed immediately by `snap`.
    unsafe {
        core_ffi::shanjie_engine_set_pred_async(e, 1) == 0
            && apply_active_setters_raw(e, &core_settings(settings, OwnerDll::CURRENT))
            && snap(|o| core_ffi::shanjie_engine_set_ascii(e, 0, o))
            && core_ffi::shanjie_engine_set_learning(e, 0) == 0
            // LINUX-C8: key scheme 2 with punctuation layout 2 (Linux only) brings libchewing's own `↓` lists, which an installed table would replace.
            && (chewing_lists(settings) || apply_windows_punctuation_raw(e))
    }
}

/// Applies only the active in-place setters that differ between `old` and `new` to a single live engine. Both are what the core runs with under the
/// same owner, so `vertical_expand` never differs.
///
/// Turning the abbreviation composer on or English mixing off ends an open run as a token, and a composition that reaches its cap so sends its leading
/// part in `commit` of that call's output, never in a later one (shanjie.h, `shanjie_engine_set_english`). That output is returned, with the text of
/// both calls; the caller of the owner's engine gives it to `hold_commit`.
///
/// # Safety
/// `e` is a live engine handle under `SHARED`.
#[must_use]
unsafe fn apply_changed_setters_raw(e: *mut ShanjieEngine, old_cs: &CoreSettings, new_cs: &CoreSettings) -> Option<CoreOut> {
    let (old, new) = (old_cs.user, new_cs.user);
    let mut sent: Option<CoreOut> = None;
    let mut may_send = |f: &dyn Fn(*mut *mut ShanjieOutput) -> i32| {
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        let _ = f(&mut o);
        // SAFETY: an output of `e` for its present state, copied and freed once.
        if let Some(mut out) = unsafe { copy_out(e, o) } {
            if let Some(before) = sent.take() {
                out.commit = joined(&before.commit, &out.commit);
            }
            sent = (!out.commit.is_empty()).then_some(out);
        }
    };
    // SAFETY: caller contract; snapshots returned by setters are freed immediately by `snap`, or copied and freed by `may_send`.
    unsafe {
        if old.demote_sensitive != new.demote_sensitive {
            let _ = snap(|o| core_ffi::shanjie_engine_set_demote(e, u32::from(new.demote_sensitive), o));
        }
        if old.key_scheme.min(2) != new.key_scheme.min(2) {
            let _ = snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, u32::from(new.key_scheme.min(2)), o));
        }
        if old.candidate_forward != new.candidate_forward {
            let _ = snap(|o| core_ffi::shanjie_engine_set_candidate_forward(e, u32::from(new.candidate_forward), o));
        }
        if old_cs.selection_keys != new_cs.selection_keys {
            let _ = snap(|o| core_ffi::shanjie_engine_set_selection_keys(e, u32::from(new_cs.selection_keys), o));
        }
        if old_cs.user_word_marking != new_cs.user_word_marking {
            let _ = snap(|o| core_ffi::shanjie_engine_set_user_word_marking(e, u32::from(new_cs.user_word_marking), o));
        }
        if old.rerank != new.rerank {
            let _ = snap(|o| core_ffi::shanjie_engine_set_rerank(e, u32::from(new.rerank), o));
        }
        if old.rerank_level.min(2) != new.rerank_level.min(2) {
            let _ = snap(|o| core_ffi::shanjie_engine_set_rerank_level(e, u32::from(new.rerank_level.min(2)), o));
        }
        if old.prediction != new.prediction {
            let _ = snap(|o| core_ffi::shanjie_engine_set_prediction(e, u32::from(new.prediction), o));
        }
        if old_cs.candidate_vertical != new_cs.candidate_vertical {
            let _ = snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, u32::from(new_cs.candidate_vertical), o));
        }
        let old_fuzzy = old.fuzzy_flags & settings::FUZZY_ALL_MASK;
        let new_fuzzy = new.fuzzy_flags & settings::FUZZY_ALL_MASK;
        if old_fuzzy != new_fuzzy {
            let _ = snap(|o| core_ffi::shanjie_engine_set_fuzzy(e, new_fuzzy, o));
        }
        if old.tone3_sandhi != new.tone3_sandhi {
            let _ = snap(|o| core_ffi::shanjie_engine_set_tone3(e, u32::from(new.tone3_sandhi), o));
        }
        if old.abbreviation != new.abbreviation {
            may_send(&|o| core_ffi::shanjie_engine_set_abbreviation(e, u32::from(new.abbreviation), o));
        }
        if old.punct_layout.min(3) != new.punct_layout.min(3) {
            let _ = snap(|o| core_ffi::shanjie_engine_set_punct_layout(e, u32::from(new.punct_layout.min(3)), o));
        }
        if old_cs.ctrl_punct != new_cs.ctrl_punct {
            let _ = snap(|o| core_ffi::shanjie_engine_set_ctrl_punct(e, u32::from(new_cs.ctrl_punct), o));
        }
        if old_cs.symbol_menu != new_cs.symbol_menu {
            let _ = snap(|o| core_ffi::shanjie_engine_set_symbol_menu(e, u32::from(new_cs.symbol_menu), o));
        }
        if old.backtick_key_code() != new.backtick_key_code() {
            let _ = snap(|o| core_ffi::shanjie_engine_set_backtick_key(e, u32::from(new.backtick_key_code()), o));
        }
        if old_cs.shift_punct != new_cs.shift_punct {
            let _ = snap(|o| core_ffi::shanjie_engine_set_shift_punct(e, u32::from(new_cs.shift_punct), o));
        }
        if old.shift_letter != new.shift_letter {
            let _ = snap(|o| core_ffi::shanjie_engine_set_shift_letter(e, u32::from(new.shift_letter), o));
        }
        if old.space_behavior.min(2) != new.space_behavior.min(2) {
            let _ = snap(|o| core_ffi::shanjie_engine_set_space_behavior(e, u32::from(new.space_behavior.min(2)), o));
        }
        let old_hp = old.effective_half_punct_mask();
        let new_hp = new.effective_half_punct_mask();
        if old_hp != new_hp {
            let _ = snap(|o| core_ffi::shanjie_engine_set_half_punct(e, new_hp, o));
        }
        if old.english != new.english {
            may_send(&|o| core_ffi::shanjie_engine_set_english(e, u32::from(new.english), o));
        }
        if old.english_reversal_guard != new.english_reversal_guard {
            let _ = snap(|o| core_ffi::shanjie_engine_set_english_reversal_guard(e, u32::from(new.english_reversal_guard), o));
        }
        if old.english_key_order != new.english_key_order {
            let _ = snap(|o| core_ffi::shanjie_engine_set_english_key_order(e, u32::from(new.english_key_order), o));
        }
        if old.english_overwrite != new.english_overwrite {
            let _ = snap(|o| core_ffi::shanjie_engine_set_english_overwrite(e, u32::from(new.english_overwrite), o));
        }
        if old.english_raw_preedit != new.english_raw_preedit {
            let _ = snap(|o| core_ffi::shanjie_engine_set_english_raw_preedit(e, u32::from(new.english_raw_preedit), o));
        }
        if old.english_lower_first != new.english_lower_first {
            let _ = snap(|o| core_ffi::shanjie_engine_set_english_lower_first(e, u32::from(new.english_lower_first), o));
        }
    }
    // A setter can end the composition in the core (abbreviations off with only initials open) while `Shared::composing` stays true, which refuses the full
    // trim. If the open composition was cleared before, `clear_open` runs once more: with nothing open the core gives everything back.
    count_input();
    sent
}

/// `a` then `b`, in one allocation of its own (the parts are zeroed where they are dropped).
fn joined(a: &str, b: &str) -> Zeroed<String> {
    let mut s = String::with_capacity(a.len() + b.len());
    s.push_str(a);
    s.push_str(b);
    s.into()
}

/// Keeps what a settings call sent for the owner's composition until its next answer, and the rest of the composition as the core has it now.
fn hold_commit(g: &mut Shared, sent: Option<CoreOut>) {
    let Some(o) = sent.filter(|_| g.owner.is_some()) else { return };
    g.held_commit = Some(joined(g.held_commit.as_deref().map_or("", |h| h), &o.commit));
    g.shown(&o);
    g.snap = None;
}

/// The held text of the owner goes out in front of what this answer sends. Only for an answer whose text the client writes: the Windows client
/// writes no text from the answer to `SetFullWidth`, and leaves the document alone for a page turn that was not `handled`.
fn hand_over(g: &mut Shared, out: &mut CoreOut) {
    if let Some(held) = g.held_commit.take() {
        out.commit = joined(&held, &out.commit);
    }
}

/// Hot-applies non-rebuild settings changes in place (WIN-W1 §1.3, WIN-W2 §1.1, WIN-W3 §1.1–1.2, WIN-W5 §1.3, WIN-W7 §1.1, WIN-W8 §1.1).
/// Starts `rerank_thread` / `pred_thread` lazily via `Once` when `Rerank` / `Prediction` flips `0 -> 1`.
/// Updates BOTH `g.eng` and `g.pending_eng` (if queued) so a pending swap never reverts settings,
/// and refreshes per-boot hashed `AppProfiles` immediately for live open connections
/// (while leaving per-document ASCII mode untouched; WIN-W12 §1.1).
/// Invariant (b): `ClientConfig.layout` strictly preserves `g.live_layout` (never changes while `pending_eng` is parked).
/// Increments `config_gen` only when `ClientConfig` (at `g.live_layout`) or active engine setters changed.
// The signature-stable wrapper (tests and Linux call it; the Windows host passes a payload read outside `SHARED`).
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn apply_settings_in_place(new: &Settings) -> u64 {
    apply_settings_in_place_with_payload(new, &ShuangpinPayload::builtin_of(new))
}

/// [`apply_settings_in_place`] with the Double Pinyin `payload` read outside `SHARED` (SHUANGPIN-SCHEME-2): when the scheme (or the custom
/// file's generation) changed, `payload` goes onto `g.eng` and `g.pending_eng` inside `SHARED`, and the composition bookkeeping is cleared.
pub(crate) fn apply_settings_in_place_with_payload(new: &Settings, payload: &ShuangpinPayload) -> u64 {
    if new.rerank {
        ensure_rerank_thread();
    }
    if new.prediction {
        pred::ensure_pred_thread();
    }
    let new_hashed = profile::build_hashed_profiles(&new.app_profiles);
    let config_gen = {
        let mut g = lock_wait();
        let old = g.settings.clone().unwrap_or_default();
        let setters_changed = affects_in_place_setter(&old, new);
        let flags = compute_learning_status_flags(&g);
        let mut next_cfg = new.to_client_config(g.client_config.config_gen, g.rerank_levels_mask, flags);
        // Invariant (b): `ClientConfig.layout` and `loaded_packs_mask` always reflect the currently installed `g.eng`.
        next_cfg.layout = g.live_layout;
        next_cfg.loaded_packs_mask = g.live_packs_mask;
        next_cfg.update_avail = g.update_avail;
        let cfg_changed = next_cfg != g.client_config;
        let profiles_changed = g.app_profiles_hashed.as_ref().map_or(!new_hashed.is_empty(), |old_h| *old_h != new_hashed);
        if !setters_changed && !cfg_changed && !profiles_changed {
            g.settings = Some(strip_plaintext_profiles(new));
            g.config_gen
        } else {
            if setters_changed {
                g.left_known_empty = false;
                if let Some(eng) = g.eng.as_ref() {
                    // SAFETY: live engine under `SHARED`.
                    let sent = unsafe { apply_changed_setters_raw(eng.as_ptr(), &core_settings(&old, g.owner_dll), &core_settings(new, g.owner_dll)) };
                    hold_commit(&mut g, sent);
                }
                if let Some(pending) = g.pending_eng.as_ref() {
                    // SAFETY: live parked engine under `SHARED`. It has no composition, so nothing to send.
                    let _ = unsafe { apply_changed_setters_raw(pending.eng.as_ptr(), &core_settings(&old, OwnerDll::CURRENT), &core_settings(new, OwnerDll::CURRENT)) };
                }
                if old.affects_shuangpin(new) {
                    apply_shuangpin_locked(&mut g, payload, true);
                }
                // SEC-SM-04: turning off `symbol_menu` closes an S0 symbol menu (`c.sym != 0`) inside the core,
                // so clear host composition/window/snapshot bookkeeping when preedit is empty.
                if !new.symbol_menu_on() && g.preedit_len == 0 && g.window {
                    g.composing = false;
                    g.window = false;
                    g.snap = None;
                }
                // Re-read after setters: `set_english(false)` / `set_abbreviation(true)` can flush an open run and rewrite the learning store.
                next_cfg.learning_status_flags = compute_learning_status_flags(&g);
                if !new.rerank {
                    drop(rr().discard());
                    RR_CHANGED.notify_all();
                }
                if !new.prediction {
                    pred::discard();
                    if g.snap.as_ref().is_some_and(|s| !s.from_rerank) {
                        g.snap = None;
                    }
                }
            }
            g.app_profiles_hashed = Some(new_hashed);
            g.settings = Some(strip_plaintext_profiles(new));
            if setters_changed || cfg_changed {
                g.config_gen = g.config_gen.wrapping_add(1).max(1);
                next_cfg.config_gen = g.config_gen;
                g.client_config = next_cfg;
                CONFIG_GEN.store(g.config_gen, Ordering::Release);
                KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
                RERANK.store(new.rerank, Ordering::Release);
            }
            sync_config_cache(&g);
            g.config_gen
        }
    };
    #[cfg(test)]
    probe::run_after_commit_unlocked();
    config_gen
}

/// Builds a replacement engine from `shared` OUTSIDE the `SHARED` lock (WIN-W1 §1.3, W1-04; WIN-W2 §1.1; WIN-W3; WIN-W6; WIN-W7 §1.1).
/// Uses `settings.layout.min(3)` and full 9-pack mask (`active_packs_mask(settings) & 0x1FF`), then applies all active settings
/// and enables async prediction (`set_pred_async(1)`). Returns `None` on any failure without affecting the live engine.
// The signature-stable wrapper (tests and Linux call it; the Windows host passes a payload read outside `SHARED`).
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn rebuild_from_shared(shared: &SharedHandle, dir: &Path, settings: &Settings) -> Option<EngineBox> {
    rebuild_from_shared_with_payload(shared, dir, settings, &ShuangpinPayload::builtin_of(settings))
}

/// [`rebuild_from_shared`] that also loads the Double Pinyin `payload` (read outside `SHARED`) onto the new engine.
pub(crate) fn rebuild_from_shared_with_payload(shared: &SharedHandle, dir: &Path, settings: &Settings, payload: &ShuangpinPayload) -> Option<EngineBox> {
    let packs_dir = CString::new(dir.join("data").join("packs").to_str()?).ok()?;
    let packs = active_packs_mask(settings);
    let layout = settings.layout.min(3);
    let mut e: *mut ShanjieEngine = ptr::null_mut();
    // SAFETY: `shared.0` is a valid `ShanjieShared` used on one thread at a time; `packs_dir` is NUL-terminated.
    let rc = unsafe { core_ffi::shanjie_engine_new_shared(shared.0, u32::from(layout), packs_dir.as_ptr(), packs, &mut e) };
    if rc != 0 || e.is_null() {
        return None;
    }
    // SAFETY: uniquely owned fresh engine, not yet installed.
    let ok = unsafe { configure_engine_raw(e, settings) && apply_fresh_shuangpin_raw(e, payload) };
    if !ok {
        // SAFETY: failed fresh engine, freed once outside `SHARED`.
        unsafe { core_ffi::shanjie_engine_free(e) };
        return None;
    }
    // SAFETY: live, uniquely owned engine handle created with `layout` and `packs`.
    Some(unsafe { EngineBox::from_raw_layout_packs(e, layout, packs) })
}

/// MEM-MODE-SWITCH-1 (docs/spec/c-abi.md §5.6): the engine a settings change installs. When `shared` builds engines in
/// `settings.asset_mode`, this is [`rebuild_from_shared_with_payload`]; otherwise it is a full load in the new mode (`new_packs` and the
/// three `load_*`), whose tables then replace `shared` so later rebuilds stay in that mode. `None` on any failure leaves `shared` as it was.
/// Runs outside `SHARED`; the caller installs the result (parked while composing, `install_rebuilt_with_payload`).
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub(crate) fn rebuild_for_settings(shared: &mut SharedHandle, dir: &Path, settings: &Settings, payload: &ShuangpinPayload) -> Option<EngineBox> {
    if shared.asset_mode() == asset_mode_of(settings) {
        let b = rebuild_from_shared_with_payload(shared, dir, settings, payload)?;
        // SAFETY: fresh engine on this thread, not installed.
        unsafe { report_asset_mode(b.as_ptr(), settings, "rebuild") };
        return Some(b);
    }
    let e = load_with_settings_with_payload(dir, settings, payload)?;
    // SAFETY: `e` is the fresh engine just loaded on this thread, not installed.
    let Some(next) = (unsafe { share(e) }) else {
        // SAFETY: failed fresh engine, freed once, never installed.
        unsafe { core_ffi::shanjie_engine_free(e) };
        return None;
    };
    *shared = next;
    // SAFETY: fresh engine on this thread, not installed.
    unsafe { report_asset_mode(e, settings, "rebuild") };
    // SAFETY: live, uniquely owned engine created with these layout and packs.
    Some(unsafe { EngineBox::from_raw_layout_packs(e, settings.layout.min(3), active_packs_mask(settings)) })
}

/// Serializes setting the process-wide load mode with the `new_packs` that reads it (the start-up load and the watcher's full rebuild).
static ASSET_MODE_LOAD: Mutex<()> = Mutex::new(());

/// MEM-MODE-SWITCH-1: where the `ASSET-MODE` line goes (set once by the platform entry: a file in the measurement folder on Windows,
/// stderr and the journal on Linux). Unset, nothing is written.
static ASSET_MODE_SINK: OnceLock<fn(&str)> = OnceLock::new();

/// Sets the sink of the `ASSET-MODE` line (the first call wins).
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub fn set_asset_mode_sink(f: fn(&str)) {
    let _ = ASSET_MODE_SINK.set(f);
}

/// The line a measurement reads to see the load mode an engine actually took: ASCII, numbers and a fixed site word only (R2).
pub(crate) fn asset_mode_line(engine: u32, setting: u32, site: &str) -> String {
    format!("ASSET-MODE engine={engine} setting={setting} site={site}")
}

/// Writes the `ASSET-MODE` line for `e` (built for `settings`; `site` is `startup` or `rebuild`) to the sink.
///
/// # Safety
/// `e` is a live engine used on this thread only (the thread rule of `shanjie_engine_asset_mode`), not installed yet.
pub(crate) unsafe fn report_asset_mode(e: *const ShanjieEngine, settings: &Settings, site: &str) {
    if let Some(f) = ASSET_MODE_SINK.get() {
        // SAFETY: caller contract.
        let engine = unsafe { core_ffi::shanjie_engine_asset_mode(e) };
        f(&asset_mode_line(engine, asset_mode_of(settings), site));
    }
}

/// Single unified engine swap helper executed strictly under `SHARED` (WIN-W4 §1.1):
/// covers BOTH immediate idle replacement (`install_rebuilt`) and deferred replacement (`promote_pending`).
/// If this host holds `host.lock` (`g.learning_dir` is `Some`), opens the user's files on the unexposed `new_eng`
/// INSIDE `SHARED` BEFORE publishing it via `g.eng.replace(new_eng)`. Displaced `old` engine is returned
/// so the caller drops it strictly OUTSIDE `SHARED`.
fn swap_engine_locked(g: &mut Shared, new_eng: EngineBox) -> Option<EngineBox> {
    if let Some(dir) = g.learning_dir.as_ref() {
        // SAFETY: `new_eng` is uniquely owned and not yet exposed in `g.eng`.
        // `WIN-W4-CORE` `LearnStore` pins `learning` with `FILE_SHARE_READ | FILE_SHARE_WRITE` and closes
        // `learning.tsv` before returning, so idle `old` poses no lock conflict. `UserStore` does the same with `userwords.tsv`.
        g.learning_unavailable = unsafe { !open_user_files(new_eng.as_ptr(), dir) };
    }
    // Fail-closed: freshly swapped engine starts with learning write off until an authorized key runs.
    g.ctx_allow_learning = false;
    // SAFETY: `new_eng` is live under `SHARED`.
    unsafe {
        let _ = core_ffi::shanjie_engine_set_learning(new_eng.as_ptr(), 0);
    }
    g.learning_read = true; // the core starts with it
    g.eng_gen = g.eng_gen.wrapping_add(1);
    g.eng.replace(new_eng)
}

/// Installs a rebuilt engine non-blockingly (WIN-W1 §1.3, W1-04; WIN-W2 §1.1; WIN-W3; WIN-W4 §1.1; WIN-W7 §1.1; WIN-W8 §1.1):
/// - If `g.owner.is_none() || !g.composing`, opens learning on `new_eng` inside `SHARED` via `swap_engine_locked`
///   and swaps into `g.eng` at once, updates `ClientConfig.layout` and `config_gen` atomically, and discards rerank/pred/snap state.
/// - If `g.owner.is_some() && g.composing`, parks it in `g.pending_eng` (replacing any earlier parked engine)
///   while keeping `ClientConfig.layout` at `g.live_layout`, to be promoted via `promote_pending` -> `swap_engine_locked`.
/// - Old engines (swapped-out `eng` or superseded `pending_eng`) are ALWAYS dropped AFTER releasing `SHARED`.
// The signature-stable wrapper (tests and Linux call it; the Windows host passes a payload read outside `SHARED`).
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn install_rebuilt(new_eng: EngineBox, settings: &Settings) -> u64 {
    install_rebuilt_with_payload(new_eng, settings, &ShuangpinPayload::builtin_of(settings))
}

/// [`install_rebuilt`] with the Double Pinyin `payload` read outside `SHARED`. `new_eng` already carries it (built by
/// `rebuild_from_shared_with_payload`); when the engine is parked behind an active composition and the scheme changed, `payload`
/// also goes onto the live `g.eng` so the new scheme takes effect at once.
pub(crate) fn install_rebuilt_with_payload(new_eng: EngineBox, settings: &Settings, payload: &ShuangpinPayload) -> u64 {
    if settings.rerank {
        ensure_rerank_thread();
    }
    if settings.prediction {
        pred::ensure_pred_thread();
    }
    // SAFETY: `new_eng` is uniquely owned before entering `SHARED`.
    let levels_mask = unsafe { query_rerank_levels(new_eng.as_ptr()) };
    let new_layout = new_eng.layout();
    let new_packs_mask = new_eng.loaded_packs_mask();
    let hashed_profiles = profile::build_hashed_profiles(&settings.app_profiles);
    let (config_gen, old_a, old_b) = {
        let mut g = lock_wait();
        let old_settings = g.settings.clone().unwrap_or_default();
        if g.owner.is_none() || !g.composing {
            own(&mut g, None);
            let old_pending = g.pending_eng.take().map(|p| p.eng);
            g.live_layout = new_layout;
            g.live_packs_mask = new_packs_mask;
            // Fresh rebuilt engine starts at core default profile 0 (chat); reset so next key re-applies formal if needed (WIN-W5 §1.3).
            g.profile = 0;
            g.rerank_levels_mask = levels_mask;
            let old_eng = swap_engine_locked(&mut g, new_eng);
            g.config_gen = g.config_gen.wrapping_add(1).max(1);
            let flags = compute_learning_status_flags(&g);
            g.client_config = settings.to_client_config(g.config_gen, levels_mask, flags);
            g.client_config.layout = g.live_layout;
            g.client_config.loaded_packs_mask = g.live_packs_mask;
            g.client_config.update_avail = g.update_avail;
            g.settings = Some(strip_plaintext_profiles(settings));
            g.app_profiles_hashed = Some(hashed_profiles);
            CONFIG_GEN.store(g.config_gen, Ordering::Release);
            KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
            RERANK.store(settings.rerank, Ordering::Release);
            sync_config_cache(&g);
            (g.config_gen, old_eng, old_pending)
        } else {
            // While active composition keeps `g.eng` live, sync any changed non-rebuild setters onto `g.eng`
            // without changing `ClientConfig.layout` or `loaded_packs_mask` (Invariant (b)).
            let setters_changed = affects_in_place_setter(&old_settings, settings);
            if setters_changed {
                g.left_known_empty = false;
                if let Some(eng) = g.eng.as_ref() {
                    // SAFETY: live engine under `SHARED`.
                    let sent = unsafe { apply_changed_setters_raw(eng.as_ptr(), &core_settings(&old_settings, g.owner_dll), &core_settings(settings, g.owner_dll)) };
                    hold_commit(&mut g, sent);
                }
                if old_settings.affects_shuangpin(settings) {
                    // The engine being parked already carries `payload`; any earlier parked engine is replaced below.
                    apply_shuangpin_locked(&mut g, payload, false);
                }
                if !settings.rerank {
                    drop(rr().discard());
                    RR_CHANGED.notify_all();
                }
                if !settings.prediction {
                    pred::discard();
                    if g.snap.as_ref().is_some_and(|s| !s.from_rerank) {
                        g.snap = None;
                    }
                }
            }
            let flags = compute_learning_status_flags(&g);
            let mut next_cfg = settings.to_client_config(g.client_config.config_gen, g.rerank_levels_mask, flags);
            next_cfg.layout = g.live_layout;
            next_cfg.loaded_packs_mask = g.live_packs_mask;
            next_cfg.update_avail = g.update_avail;
            let cfg_changed = next_cfg != g.client_config;
            if setters_changed || cfg_changed {
                g.config_gen = g.config_gen.wrapping_add(1).max(1);
                next_cfg.config_gen = g.config_gen;
                g.client_config = next_cfg;
                CONFIG_GEN.store(g.config_gen, Ordering::Release);
                KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
                RERANK.store(settings.rerank, Ordering::Release);
            }
            g.app_profiles_hashed = Some(hashed_profiles);
            g.settings = Some(strip_plaintext_profiles(settings));
            sync_config_cache(&g);
            let old_pending = g.pending_eng.replace(PendingEngine { eng: new_eng, levels_mask }).map(|p| p.eng);
            (g.config_gen, old_pending, None)
        }
    };
    // Drop old engines strictly OUTSIDE `SHARED`.
    drop_displaced_engines(old_a, old_b);
    #[cfg(test)]
    probe::run_after_commit_unlocked();
    config_gen
}

/// Promotes `g.pending_eng` into `g.eng` via `swap_engine_locked` when no owner holds an active composition.
/// Invariant (b): atomically updates `ClientConfig.layout` and `config_gen` inside `SHARED` at the exact swap.
/// Invariant (c): re-applies the latest `g.settings` non-rebuild setters onto `pending.eng` before swap.
/// Resets `g.profile = 0` and refreshes `rerank_levels_mask` from the newly promoted engine (WIN-W5 §1.3).
/// Returns the displaced old engine so the caller drops it strictly AFTER releasing `SHARED`.
fn promote_pending(g: &mut Shared) -> Option<EngineBox> {
    if g.owner.is_some() {
        return None;
    }
    let pending = g.pending_eng.take()?;
    g.profile = 0;
    g.nothing_shown();
    g.snap = None;
    drop(rr().discard());
    RR_CHANGED.notify_all();
    pred::discard();
    let s = g.settings.clone().unwrap_or_default();
    // SAFETY: `pending.eng` is uniquely owned and being installed under `SHARED`.
    unsafe {
        let _ = apply_active_setters_raw(pending.eng.as_ptr(), &core_settings(&s, OwnerDll::CURRENT));
    }
    let new_layout = pending.eng.layout();
    let new_packs_mask = pending.eng.loaded_packs_mask();
    g.live_layout = new_layout;
    g.live_packs_mask = new_packs_mask;
    g.rerank_levels_mask = pending.levels_mask;
    let old = swap_engine_locked(g, pending.eng);
    let flags = compute_learning_status_flags(g);
    let mut next_cfg = s.to_client_config(g.config_gen, g.rerank_levels_mask, flags);
    next_cfg.layout = new_layout;
    next_cfg.loaded_packs_mask = new_packs_mask;
    next_cfg.update_avail = g.update_avail;
    if next_cfg != g.client_config {
        g.config_gen = g.config_gen.wrapping_add(1).max(1);
        next_cfg.config_gen = g.config_gen;
        g.client_config = next_cfg;
        CONFIG_GEN.store(g.config_gen, Ordering::Release);
        KEY_SCHEME.store(g.client_config.key_scheme, Ordering::Release);
        RERANK.store(s.rerank, Ordering::Release);
    }
    sync_config_cache(g);
    old
}

// ---- the finished-job sink ----

/// Which background job finished (`set_job_done_sink`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    Rerank,
    Pred,
}

static JOB_DONE: OnceLock<fn(JobKind, Owner)> = OnceLock::new();

/// Has `f` called each time a background job finished and its result is kept for its owner, so an entry can ask (`poll`) at once
/// instead of at its next timer tick. The first call wins; with none set nothing is called.
///
/// `f` runs on the job's thread with none of `SHARED`, `RR` and `PRED` held. It must not block, panic or take those locks. The owner
/// may have changed by the time it runs: it means "worth asking now", not "there is a result".
#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_job_done_sink(f: fn(JobKind, Owner)) {
    let _ = JOB_DONE.set(f);
}

/// Tells the sink, if there is one. Call with no lock held.
pub(crate) fn job_done(kind: JobKind, owner: Owner) {
    if let Some(f) = JOB_DONE.get() {
        f(kind, owner);
    }
}

// ---- the rerank thread ----

/// The one rerank thread: takes the waiting job, runs it with no lock held, and puts it back as finished, or frees it when unwanted. Runs at `THREAD_PRIORITY_NORMAL`.
fn rerank_thread() -> ! {
    loop {
        let (token, job) = {
            let mut s = rr();
            loop {
                if let Some(next) = s.start() {
                    break next;
                }
                s = RR_CHANGED.wait(s).unwrap_or_else(|_| exit(EXIT_POISONED));
            }
        };
        #[cfg(test)]
        let _running = probe::Running::enter();
        #[cfg(test)]
        let found = job_scores(&job);
        let t0 = timing::now_us();
        // SAFETY: a live job that only this thread holds.
        let _ = unsafe { core_ffi::shanjie_rerank_run(job.0) };
        timing::record(timing::EV_RERANK_RUN, t0, timing::now_us());
        #[cfg(test)]
        {
            probe::RUN_SCORES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((found, job_scores(&job)));
            drop(_running);
        }
        let mut s = rr();
        let unwanted = s.finish(token, job);
        let kept_for = if unwanted.is_none() { s.owner() } else { None };
        drop(unwanted);
        drop(s);
        RR_CHANGED.notify_all();
        if let Some(owner) = kept_for {
            job_done(JobKind::Rerank, owner);
        }
    }
}

// ---- loading ----

/// Calls a setter that returns a snapshot; the snapshot is freed at once.
///
/// # Safety
/// `f` calls a core export with a valid engine and the given out pointer.
unsafe fn snap(f: impl FnOnce(*mut *mut ShanjieOutput) -> i32) -> bool {
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    let rc = f(&mut o);
    if !o.is_null() {
        // SAFETY: an output of the core, freed once.
        unsafe { core_ffi::shanjie_output_free(o) };
    }
    rc == 0
}

/// Loads the engine of `dir/data` using all active settings (`Layout`, `KeyScheme`, `DemoteSensitive`,
/// `Rerank`, `RerankLevel`, `Prediction`, `CandidateVertical`, `FuzzyFlags`, `Tone3Sandhi`, `Abbreviation`,
/// `PunctLayout`, `HalfPunct`/`HalfPunctMask`, `Packs & 0x1FF`, `English`, `EnglishReversalGuard`,
/// `EnglishKeyOrder`, `EnglishOverwrite` [default 0]) with async prediction (`set_pred_async(1)`),
/// vertical 3-column expand (`set_vertical_expand(1)`), `ascii = 0`, and `Learning = 0`.
// The signature-stable wrapper (tests and Linux call it; the Windows host passes a payload read outside `SHARED`).
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn load_with_settings(dir: &Path, settings: &Settings) -> Option<*mut ShanjieEngine> {
    load_with_settings_with_payload(dir, settings, &ShuangpinPayload::builtin_of(settings))
}

/// [`load_with_settings`] that also loads the Double Pinyin `payload` (read outside `SHARED`).
pub(crate) fn load_with_settings_with_payload(dir: &Path, settings: &Settings, payload: &ShuangpinPayload) -> Option<*mut ShanjieEngine> {
    fn c(p: PathBuf) -> Option<CString> {
        CString::new(p.to_str()?).ok()
    }
    let data = dir.join("data");
    let (lexicon, packs_dir) = (c(data.join("lexicon"))?, c(data.join("packs"))?);
    let (lm, tiny) = (c(data.join("lm").join("bigram.sjlm"))?, c(data.join("lm").join("tinylm.sjtl"))?);
    let colloquial_path = data.join("lm").join("colloquial.sjlm");
    let colloquial = colloquial_path.is_file().then(|| c(colloquial_path)).flatten();
    let packs = active_packs_mask(settings);
    let layout = u32::from(settings.layout.min(3));
    let mut e: *mut ShanjieEngine = ptr::null_mut();
    // SAFETY: valid NUL-terminated strings and a live handle; freed on the first failing call.
    unsafe {
        // MEM-MODE-SWITCH-1: the engine takes the process-wide mode at `new_packs` (docs/spec/c-abi.md §5.6).
        let rc = {
            let _g = ASSET_MODE_LOAD.lock().unwrap_or_else(|p| p.into_inner());
            if core_ffi::shanjie_set_asset_mode(asset_mode_of(settings)) != 0 {
                return None;
            }
            core_ffi::shanjie_engine_new_packs(lexicon.as_ptr(), layout, packs_dir.as_ptr(), packs, &mut e)
        };
        if rc != 0 || e.is_null() {
            return None;
        }
        let ok = core_ffi::shanjie_engine_load_lm(e, lm.as_ptr()) == 0
            && core_ffi::shanjie_engine_load_tinylm(e, tiny.as_ptr()) == 0
            && colloquial.as_ref().is_none_or(|p| core_ffi::shanjie_engine_load_colloquial(e, p.as_ptr()) == 0)
            && configure_engine_raw(e, settings)
            && apply_fresh_shuangpin_raw(e, payload);
        if !ok {
            core_ffi::shanjie_engine_free(e);
            return None;
        }
    }
    Some(e)
}

/// Compatibility wrapper used by existing tests (`scheme`, `rerank`, `prediction = false`, default W6 packs `ACG | IT | MEME | BEAUTY = 29`).
#[cfg(test)]
pub fn load(dir: &Path, scheme: u32, rerank: bool) -> Option<*mut ShanjieEngine> {
    let s = Settings { key_scheme: (scheme as u8).min(2), rerank, prediction: false, ..Settings::default() };
    load_with_settings(dir, &s)
}

// ---- warm-up ----

const fn chr(c: char) -> Key {
    Key { kind: 1, ch: c as u32, modifiers: 0 }
}

pub(crate) const WARM_KEYS: [Key; 14] = [
    chr('a'),
    chr('u'),
    chr('/'),
    chr('6'),
    chr('w'),
    chr('u'),
    chr('0'),
    Key { kind: 2, ch: 0, modifiers: 0 },
    chr('y'),
    chr('l'),
    chr('3'),
    chr('g'),
    chr(';'),
    chr('4'),
];

pub(crate) const WARM_KEYS_FLYPY: [Key; 4] = [chr('n'), chr('i'), chr('h'), chr('k')];
pub(crate) const WARM_KEYS_PINYIN: [Key; 5] = [chr('n'), chr('i'), chr('h'), chr('a'), chr('o')];

#[cfg(feature = "timing")]
fn warm_disabled() -> bool {
    std::env::var_os("SHANJIE_HOST_NO_WARM").is_some_and(|v| v == "1")
}
#[cfg(not(feature = "timing"))]
fn warm_disabled() -> bool {
    false
}

/// Feeds `keys` to `e`, then discards state (reset mode 1).
///
/// # Safety
/// `e` is a live engine handle that no other thread uses.
pub unsafe fn warm_with(e: *mut ShanjieEngine, keys: &[Key]) -> bool {
    for (n, k) in keys.iter().enumerate() {
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        // SAFETY: caller contract; `o` is a valid out pointer, freed at once.
        let rc = unsafe {
            let rc = core_ffi::shanjie_engine_key(e, ShanjieKey { kind: k.kind, ch: k.ch, modifiers: k.modifiers }, &mut o);
            if !o.is_null() {
                core_ffi::shanjie_output_free(o);
            }
            rc
        };
        if rc != 0 {
            timing::record(timing::EV_WARM_FAILED, n as u64, u64::from(rc as u32));
            break;
        }
    }
    let mut j: *mut ShanjieRerankJob = ptr::null_mut();
    // SAFETY: caller contract; a job handed out is freed once, by `Job`.
    if unsafe { core_ffi::shanjie_engine_rerank_take(e, &mut j) } == 0 && !j.is_null() {
        #[cfg(test)]
        probe::TAKES.fetch_add(1, Ordering::SeqCst);
        drop(Job(j));
    }
    let mut pj: *mut ShanjiePredJob = ptr::null_mut();
    // SAFETY: caller contract; a job handed out is freed once, by `PredJob`.
    if unsafe { core_ffi::shanjie_engine_pred_take(e, &mut pj) } == 0 && !pj.is_null() {
        #[cfg(test)]
        probe::PRED_TAKES.fetch_add(1, Ordering::SeqCst);
        drop(PredJob(pj));
    }
    // SAFETY: caller contract.
    unsafe { reset(e) }
}

pub fn warmed_with_settings(dir: &Path, settings: &Settings, e: *mut ShanjieEngine) -> Option<*mut ShanjieEngine> {
    warmed_with_settings_with_payload(dir, settings, e, &ShuangpinPayload::builtin_of(settings))
}

/// [`warmed_with_settings`] whose fallback reload carries the same Double Pinyin `payload` as the engine it replaces.
pub(crate) fn warmed_with_settings_with_payload(dir: &Path, settings: &Settings, e: *mut ShanjieEngine, payload: &ShuangpinPayload) -> Option<*mut ShanjieEngine> {
    if warm_disabled() {
        return Some(e);
    }
    let t0 = timing::now_us();
    let warm_keys: &[Key] = match settings.layout {
        2 => &WARM_KEYS_FLYPY,
        3 => &WARM_KEYS_PINYIN,
        _ => &WARM_KEYS,
    };
    // SAFETY: `e` is the engine `load_with_settings` just made; nothing else holds it.
    let clean = unsafe { warm_with(e, warm_keys) };
    timing::record(timing::EV_WARM, t0, timing::now_us());
    if clean {
        return Some(e);
    }
    // SAFETY: freed once, never installed.
    unsafe { core_ffi::shanjie_engine_free(e) };
    load_with_settings_with_payload(dir, settings, payload)
}

#[allow(dead_code)]
pub fn warmed(dir: &Path, scheme: u32, rerank: bool, e: *mut ShanjieEngine) -> Option<*mut ShanjieEngine> {
    let s = Settings { key_scheme: (scheme as u8).min(2), rerank, prediction: false, ..Settings::default() };
    warmed_with_settings(dir, &s, e)
}

// ---- keys ----

/// The host's copy of one answer of the core; its texts are zeroed with it.
struct CoreOut {
    handled: bool,
    commit: Zeroed<String>,
    preedit: Zeroed<String>,
    cursor: u32,
    candidate_selected: i32,
    candidate_first: u32,
    candidate_total: u32,
    candidate_vertical: u8,
    candidate_columns: u8,
    english_run_utf16_start: u32,
    english_run_utf16_len: u32,
    active_span_utf16_start: u32,
    active_span_utf16_len: u32,
    unfinished_span_utf16_start: u32,
    unfinished_span_utf16_len: u32,
    candidate_keys: u8,
    user_word_marking: bool,
    user_word_result: u8,
    candidates: Vec<Zeroed<String>>,
}

/// Copies and frees one output of the core; `None` for NULL.
/// Passes through both open windows (`candidate_selected >= 0`) and passive prediction rows
/// (`candidate_selected == -1 && candidate_count > 0`, `candidate_vertical ∈ {0, 2}`), and queries
/// `shanjie_engine_unfinished_span` on `e` (clamped against `preedit` UTF-16 length so the host never
/// emits an `Out` that fails `proto::out_ok`).
///
/// # Safety
/// `e` is NULL or a live engine handle under `SHARED` whose state matches `o`;
/// `o` is NULL or a live output of the core that nothing else frees.
unsafe fn copy_out(e: *mut ShanjieEngine, o: *mut ShanjieOutput) -> Option<CoreOut> {
    if o.is_null() {
        return None;
    }
    // SAFETY: a live output of the core; its strings are valid NUL-terminated UTF-8 until freed.
    let out = unsafe {
        let r = &*o;
        let s = |p: *const std::os::raw::c_char| Zeroed::new(CStr::from_ptr(p).to_string_lossy().into_owned());
        let has_cands = r.candidate_count > 0 && !r.candidates.is_null();
        let candidates = if has_cands { (0..r.candidate_count as usize).map(|i| s(*r.candidates.add(i))).collect() } else { Vec::new() };
        let vertical = if has_cands { (r.candidate_vertical.min(2)) as u8 } else { 0 };
        let cols = if r.candidate_selected >= 0 && matches!(r.candidate_columns, 0 | 3 | 9) { r.candidate_columns as u8 } else { 0 };
        let candidate_keys = if has_cands && r.candidate_selected >= 0 { r.candidate_keys.min(u32::from(settings::SELECTION_KEYS_MAX)) as u8 } else { 0 };
        let preedit = s(r.preedit);
        let pre_u16_len = preedit.encode_utf16().count() as u64;
        let mut u_start = 0u32;
        let mut u_len = 0u32;
        let (unfinished_span_utf16_start, unfinished_span_utf16_len) =
            if !e.is_null()
                && core_ffi::shanjie_engine_unfinished_span(e, &mut u_start, &mut u_len) == 0
                && u_len > 0
                && u64::from(u_start) + u64::from(u_len) <= pre_u16_len
            {
                (u_start, u_len)
            } else {
                (0, 0)
            };
        CoreOut {
            handled: r.handled != 0,
            commit: s(r.commit),
            preedit,
            cursor: r.cursor_utf16,
            candidate_selected: r.candidate_selected,
            candidate_first: if has_cands { r.candidate_first } else { 0 },
            candidate_total: if has_cands { r.candidate_total } else { 0 },
            candidate_vertical: vertical,
            candidate_columns: cols,
            english_run_utf16_start: r.english_run_utf16_start,
            english_run_utf16_len: r.english_run_utf16_len,
            active_span_utf16_start: r.active_span_utf16_start,
            active_span_utf16_len: r.active_span_utf16_len,
            unfinished_span_utf16_start,
            unfinished_span_utf16_len,
            candidate_keys,
            user_word_marking: r.user_word_marking != 0,
            user_word_result: r.user_word_result.min(u32::from(user_words::RESULT_MAX)) as u8,
            candidates,
        }
    };
    // SAFETY: freed once, right after the copy.
    unsafe { core_ffi::shanjie_output_free(o) };
    Some(out)
}

/// # Safety
/// `e` is a live engine handle, used under `SHARED`.
unsafe fn send(e: *mut ShanjieEngine, k: Key) -> Option<CoreOut> {
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: caller contract; `o` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_key(e, ShanjieKey { kind: k.kind, ch: k.ch, modifiers: k.modifiers }, &mut o) };
    // SAFETY: the output of the call above, on the same live `e` under `SHARED`.
    let out = unsafe { copy_out(e, o) };
    out.filter(|_| rc == 0)
}

/// # Safety
/// `e` is a live engine handle, used under `SHARED`.
unsafe fn reset(e: *mut ShanjieEngine) -> bool {
    // SAFETY: caller contract.
    unsafe { snap(|o| core_ffi::shanjie_engine_reset(e, 1, o)) }
}

pub enum Answer {
    NotReady,
    Busy,
    Out(Out),
}

/// Empty valid PROTO 5 `Out` for W1 stubs (`T_PICK`, `T_PAGE`).
pub fn empty_out(handled: bool) -> Out {
    Out {
        config_gen: config_gen(),
        ran: true,
        core_error: false,
        took_over: false,
        handled,
        pending: false,
        pred_pending: false,
        full_width: false,
        commit: Vec::new(),
        preedit: Vec::new(),
        cursor_utf16: 0,
        candidate_selected: -1,
        candidate_first: 0,
        candidate_total: 0,
        candidate_vertical: 0,
        candidate_columns: 0,
        english_run_utf16_start: 0,
        english_run_utf16_len: 0,
        active_span_utf16_start: 0,
        active_span_utf16_len: 0,
        unfinished_span_utf16_start: 0,
        unfinished_span_utf16_len: 0,
        candidate_keys: 0,
        user_word_marking: false,
        user_word_result: 0,
        candidates: Vec::new(),
    }
}

fn convert_commit_utf16(raw_commit: &str, simplified_on: bool, conv: Option<&SimplifiedConverter>) -> Vec<u16> {
    if simplified_on && !raw_commit.is_empty() {
        if let Some(conv) = conv {
            let converted = Zeroed::new(conv.convert(raw_commit));
            let u16_commit = Zeroed::new(utf16_of(&converted));
            if u16_commit.len() <= MAX_CONVERTED_COMMIT_UTF16 && shanjie_win_proto::text_ok(&u16_commit) {
                return u16_commit.into_inner();
            }
        }
    }
    utf16_of(raw_commit)
}

fn wire_with(config_gen: u64, took_over: bool, out: Option<CoreOut>, pending: bool, pred_pending: bool, simplified_on: bool, conv: Option<&SimplifiedConverter>) -> Out {
    match out {
        Some(o) => Out {
            config_gen,
            ran: true,
            core_error: false,
            took_over,
            handled: o.handled,
            pending,
            pred_pending,
            full_width: false,
            commit: convert_commit_utf16(&o.commit, simplified_on, conv),
            preedit: utf16_of(&o.preedit),
            cursor_utf16: o.cursor,
            candidate_selected: o.candidate_selected,
            candidate_first: o.candidate_first,
            candidate_total: o.candidate_total,
            candidate_vertical: o.candidate_vertical,
            candidate_columns: o.candidate_columns,
            english_run_utf16_start: o.english_run_utf16_start,
            english_run_utf16_len: o.english_run_utf16_len,
            active_span_utf16_start: o.active_span_utf16_start,
            active_span_utf16_len: o.active_span_utf16_len,
            unfinished_span_utf16_start: o.unfinished_span_utf16_start,
            unfinished_span_utf16_len: o.unfinished_span_utf16_len,
            candidate_keys: o.candidate_keys,
            user_word_marking: o.user_word_marking,
            user_word_result: o.user_word_result,
            candidates: o.candidates.iter().map(|c| candidate_utf16(c)).collect(),
        },
        None => Out {
            config_gen,
            ran: true,
            core_error: true,
            took_over,
            handled: false,
            pending,
            pred_pending,
            full_width: false,
            commit: Vec::new(),
            preedit: Vec::new(),
            cursor_utf16: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: Vec::new(),
        },
    }
}

/// One candidate as the clients show it. A client refuses an answer with a candidate over `CAND_MAX_UTF16` and closes the connection, and the first
/// candidate of Double Pinyin is the whole sentence (up to 128 syllables): a longer one is cut between two characters and ends in "…". Only what is
/// shown: a candidate is picked by its position.
fn candidate_utf16(c: &str) -> Vec<u16> {
    let mut v = utf16_of(c);
    if v.len() > CAND_MAX_UTF16 {
        let mut end = CAND_MAX_UTF16 - 1;
        if (0xDC00..0xE000).contains(&v[end]) {
            end -= 1;
        }
        v[end..].fill(0);
        v.truncate(end);
        v.push(0x2026);
    }
    v
}

fn wire(config_gen: u64, took_over: bool, out: Option<CoreOut>, pending: bool, pred_pending: bool) -> Out {
    let simplified_on = SIMPLIFIED_OUTPUT.load(Ordering::Acquire);
    let conv = if simplified_on { SIMPLIFIED.get() } else { None };
    // Copies the `Arc` only: a settings path that turns Simplified output on keeps the converter pinned until its commit has
    // published the setting (OPENCC-PIN-1), so the reply path never reads the tables. `None` here means the tables failed to
    // load: the commit is sent in Traditional (`SEC-3B-04`).
    let o = wire_with(config_gen, took_over, out, pending, pred_pending, simplified_on, conv.as_deref());
    #[cfg(test)]
    let o = Out { candidate_vertical: if probe::SPOIL_ANSWER.swap(false, Ordering::SeqCst) { 3 } else { o.candidate_vertical }, ..o };
    o
}

fn space_commits_ready_from(o: &CoreOut) -> bool {
    !o.preedit.is_empty()
        && o.candidate_selected < 0
        && o.unfinished_span_utf16_len == 0
        && (o.cursor as usize) == o.preedit.encode_utf16().count()
}

impl Shared {
    /// Keeps what the next key needs to know of the owner's composition as `o` shows it.
    fn shown(&mut self, o: &CoreOut) {
        self.composing = !o.preedit.is_empty() || o.candidate_selected >= 0;
        self.window = o.candidate_selected >= 0;
        self.preedit_len = o.preedit.len();
        self.selected_top = o.candidate_selected == 0 && o.candidate_first == 0 && o.candidate_columns == 0;
        self.space_commits_ready = space_commits_ready_from(o);
        self.marking = o.user_word_marking;
    }

    /// The same without a composition.
    fn nothing_shown(&mut self) {
        self.composing = false;
        self.window = false;
        self.preedit_len = 0;
        self.selected_top = false;
        self.space_commits_ready = false;
        self.marking = false;
    }
}

/// Whether the core reads what was learned from here on, and `Shared::learning_read` with it: the only place that sets either. When the core refuses, nobody
/// may take it for on.
///
/// # Safety
/// `e` is `g.eng`'s live handle under `SHARED`.
unsafe fn set_learning_read(g: &mut Shared, e: *mut ShanjieEngine, on: bool) {
    // SAFETY: caller contract.
    let rc = unsafe { core_ffi::shanjie_engine_set_learning_read(e, u32::from(on)) };
    g.learning_read = on && rc == 0;
}

/// Turns the reading of what was learned on again after an app that may not see it has typed. Never while a composition is open: it could be that app's,
/// and its candidates would then show what was learned.
fn read_learned_when_idle(g: &mut Shared) {
    if g.composing || g.learning_read {
        return;
    }
    if let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) {
        // SAFETY: live engine under `SHARED`.
        unsafe { set_learning_read(g, e, true) };
    }
}

/// Changes the owner under `SHARED`. Unconditionally clears `ctx_allow_learning` and, whenever clearing the
/// owner (`None`), resets core `self.ascii` to `0` and `set_learning(0)` fail-closed (W3 / W4 F4), and lets the core
/// read what was learned again (`read_learned_when_idle`); every key sets that anew.
/// A new owner comes with its DLL; its caller applies `apply_owner_settings_raw` next.
fn own(g: &mut Shared, owner: Option<(Owner, OwnerDll)>) {
    g.owner_dll = owner.map_or(OwnerDll::CURRENT, |(_, dll)| dll);
    let owner = owner.map(|(o, _)| o);
    g.owner = owner;
    OWNER_CTX.store(owner.map_or(0, |o| o.ctx), Ordering::SeqCst);
    OWNER_CONN.store(owner.map_or(0, |o| o.conn), Ordering::SeqCst);
    g.nothing_shown();
    g.snap = None;
    g.held_commit = None;
    g.ctx_allow_learning = false;
    g.left_known_empty = false;
    if owner.is_none() {
        if let Some(eng) = g.eng.as_ref() {
            // SAFETY: live engine under `SHARED`.
            unsafe {
                reset_ascii_raw(eng.as_ptr());
                reset_full_width_raw(eng.as_ptr());
                let _ = core_ffi::shanjie_engine_set_learning(eng.as_ptr(), 0);
            }
        }
        read_learned_when_idle(g);
    }
    drop(rr().discard());
    RR_CHANGED.notify_all();
    pred::discard();
}

/// Queries `shanjie_engine_pred_pending(e)` under `SHARED`.
///
/// # Safety
/// `e` is `g.eng`'s current live handle under `SHARED`.
unsafe fn pred_pending_raw(e: *mut ShanjieEngine) -> bool {
    let mut p = 0u32;
    // SAFETY: caller contract; `p` is a valid out pointer.
    unsafe { core_ffi::shanjie_engine_pred_pending(e, &mut p) == 0 && p != 0 }
}

/// Applies a finished rerank job and frees it. Returns `(changed_out, displaced_old_engine)` — if a core error
/// cleared the owner and promoted `pending_eng`, the caller MUST drop `displaced_old_engine` AFTER releasing `SHARED`.
///
/// # Safety
/// `e` is `g.eng`'s current live handle and `g` is the guard of `SHARED`.
unsafe fn apply(g: &mut Shared, e: *mut ShanjieEngine, job: Job) -> (Option<CoreOut>, Option<EngineBox>) {
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: caller contract; the job's run has returned and it is freed right after apply.
    let rc = unsafe { core_ffi::shanjie_engine_rerank_apply(e, job.0, &mut o) };
    let out = unsafe { copy_out(e, o) };
    drop(job);
    match rc {
        0 => (out, None),
        core_ffi::SHANJIE_NO_CHANGE => (None, None),
        _ => {
            // SAFETY: `e` is live under `SHARED`; clear left context on core error (F4).
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            own(g, None);
            (None, promote_pending(g))
        }
    }
}

/// Applies a finished prediction job and frees it. `SHANJIE_NO_CHANGE` (5) is discarded without clearing waiting state.
///
/// # Safety
/// `e` is `g.eng`'s current live handle and `g` is the guard of `SHARED`.
unsafe fn apply_pred(g: &mut Shared, e: *mut ShanjieEngine, job: PredJob) -> (Option<CoreOut>, Option<EngineBox>) {
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: caller contract; the job's run has returned and it is freed right after apply.
    let rc = unsafe { core_ffi::shanjie_engine_pred_apply(e, job.as_ptr(), &mut o) };
    let out = unsafe { copy_out(e, o) };
    drop(job);
    match rc {
        0 => (out, None),
        core_ffi::SHANJIE_NO_CHANGE => (None, None),
        _ => {
            // SAFETY: `e` is live under `SHARED`; clear left context on core error (F4).
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            own(g, None);
            (None, promote_pending(g))
        }
    }
}

/// Takes any planned `PredJob` into `PRED` under `SHARED`, or discards stale `PRED` if nothing is owed.
///
/// # Safety
/// `e` is `g.eng`'s current live handle under `SHARED`.
unsafe fn take_pred_only(g: &mut Shared, e: *mut ShanjieEngine, me: Owner, ended: bool) -> (bool, Option<EngineBox>) {
    let mut pj: *mut ShanjiePredJob = ptr::null_mut();
    // SAFETY: `e` is live under `SHARED`.
    #[cfg(test)]
    probe::PRED_TAKE_CALLS.fetch_add(1, Ordering::SeqCst);
    let rc = unsafe { core_ffi::shanjie_engine_pred_take(e, &mut pj) };
    if !pj.is_null() {
        #[cfg(test)]
        probe::PRED_TAKES.fetch_add(1, Ordering::SeqCst);
        count_input();
        pred::put(me, pj);
        (true, None)
    } else if rc != 0 {
        // SAFETY: `e` is live under `SHARED`; clear left context on error (F4).
        unsafe {
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
        }
        own(g, None);
        (false, promote_pending(g))
    } else {
        if ended || !unsafe { pred_pending_raw(e) } {
            pred::discard();
        }
        (true, None)
    }
}

/// Pairs `rerank_take` and `pred_take` after `key` or `pick`, clears left context on end/error (F4),
/// and promotes `pending_eng` if the composition ended cleanly.
///
/// # Safety
/// `e` is `g.eng`'s current live handle under `SHARED`.
unsafe fn take_jobs_after_engine_call(g: &mut Shared, e: *mut ShanjieEngine, me: Owner, out: Option<&CoreOut>) -> (bool, Option<EngineBox>) {
    let ended = out.is_none_or(|o| o.preedit.is_empty() && o.candidate_selected < 0);
    let mut j: *mut ShanjieRerankJob = ptr::null_mut();
    // SAFETY: `e` is still the live `g.eng` under `SHARED`.
    #[cfg(test)]
    probe::RERANK_TAKE_CALLS.fetch_add(1, Ordering::SeqCst);
    let rc = unsafe { core_ffi::shanjie_engine_rerank_take(e, &mut j) };
    if !j.is_null() {
        #[cfg(test)]
        probe::TAKES.fetch_add(1, Ordering::SeqCst);
        count_input();
        drop(rr().put(me, Job(j)));
        RR_CHANGED.notify_all();
    } else if rc != 0 {
        // SAFETY: `e` is still the live `g.eng` under `SHARED`; clear left context on error (F4).
        unsafe {
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
        }
        own(g, None);
        return (false, promote_pending(g));
    } else if ended {
        drop(rr().discard());
    }
    let (pred_ok, displaced) = unsafe { take_pred_only(g, e, me, ended) };
    if !pred_ok {
        return (false, displaced);
    }
    if ended {
        // Composition ended cleanly: reset ascii, clear left context and learning write authority before any pending swap (W3/W4/W5 F4).
        g.ctx_allow_learning = false;
        // SAFETY: `e` is still the live `g.eng` under `SHARED`.
        unsafe {
            reset_ascii_raw(e);
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            let _ = core_ffi::shanjie_engine_set_learning(e, 0);
        }
        if g.pending_eng.is_some() {
            own(g, None);
            return (true, promote_pending(g));
        }
    }
    (true, None)
}

/// Waits for an in-flight rerank job before Enter, releasing `SHARED` during the wait.
/// NEVER holds a raw `*mut ShanjieEngine` across `drop(g)`: after re-locking `SHARED`,
/// checks `g.owner == Some(me) && g.eng_gen == eng_gen` and re-reads `g.eng`.
/// Any displaced engine from an error-induced pending promotion is returned for the caller to drop AFTER `drop(g)`.
fn catch_up(mut g: MutexGuard<'static, Shared>, me: Owner) -> (MutexGuard<'static, Shared>, Option<EngineBox>) {
    let eng_gen = g.eng_gen;
    let mut s = rr();
    if let Some(job) = s.take_done(me) {
        drop(s);
        let old = if let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) {
            // SAFETY: live engine read under `SHARED`.
            unsafe { apply(&mut g, e, job) }.1
        } else {
            drop(job);
            None
        };
        return (g, old);
    }
    if !s.in_flight(me) {
        return (g, None);
    }
    // Release `SHARED` while waiting for the rerank job; no raw engine pointer is carried across this line.
    drop(g);
    #[cfg(test)]
    probe::ENTER_WAITS.fetch_add(1, Ordering::SeqCst);
    let until = Instant::now() + ENTER_WAIT;
    while s.in_flight(me) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        s = RR_CHANGED.wait_timeout(s, left).unwrap_or_else(|_| exit(EXIT_POISONED)).0;
    }
    drop(s);
    let mut g = lock_wait();
    let mut old = None;
    // Re-check owner AND engine generation, and re-read `g.eng` fresh under `SHARED` (UAF-free).
    if g.owner == Some(me) && g.eng_gen == eng_gen {
        let done = rr().take_done(me);
        if let Some(job) = done {
            if let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) {
                // SAFETY: freshly read live engine under `SHARED`, same generation as the job.
                old = unsafe { apply(&mut g, e, job) }.1;
            } else {
                drop(job);
            }
        }
    }
    (g, old)
}

/// One key for `me` with per-connection profile/left-context policy (WIN-W5 §1.3, F1, F2, F4, F7, F10, F11)
/// and verified per-key learning authority (WIN-W4 §1.2, F2, F4, F6, F7).
/// Never holds a raw `*mut ShanjieEngine` across `drop(g)`, sanitizes `modifiers` to the allowlist,
/// sets `set_learning_read` and `set_learning` AFTER `catch_up()`, `took_over` `reset(e)`, and `set_profile`
/// immediately before `send(e, k)` inside the same `SHARED` lock hold, and drops any displaced engine
/// strictly AFTER releasing `SHARED`.
pub fn key_with_context_and_auth(
    me: Owner,
    k: Key,
    policy: ClientPolicy,
    left_context: &[u16],
    auth: LearnAuth,
) -> Answer {
    key_inner(me, k, policy, left_context, auth, None, OwnerDll::CURRENT)
}

/// `key_with_context_and_auth` for the Linux IBus entry (LINUX-C8 §2.1 item 4): the owner's full-width state is set in the core under the same `SHARED` hold, right before the key, and
/// read back right after it (`Shift+Space` toggles it under key scheme 2). The state lives in the shell, one per owner; the core only holds the one of the key in flight.
#[allow(dead_code)]
pub fn key_with_full_width(me: Owner, k: Key, policy: ClientPolicy, left_context: &[u16], auth: LearnAuth, full_width: bool) -> (Answer, bool) {
    let mut fw = full_width;
    let a = key_inner(me, k, policy, left_context, auth, Some(&mut fw), OwnerDll::CURRENT);
    (a, fw)
}

/// `key_with_full_width` for a connection whose `Hello` named its DLL (WIN-PROTO-COMPAT §4.3.1): when it takes over the engine and `dll` is of another
/// build, the core runs with the settings that one can draw until the next takeover.
pub fn key_from_dll(
    dll: OwnerDll,
    me: Owner,
    k: Key,
    policy: ClientPolicy,
    left_context: &[u16],
    auth: LearnAuth,
    full_width: bool,
) -> (Answer, bool) {
    let mut fw = full_width;
    let a = key_inner(me, k, policy, left_context, auth, Some(&mut fw), dll);
    (a, fw)
}

/// Prepares a key for the core under `ShiftEnterCommitOnly` (docs/spec/keys-and-composition.md §7.1).
/// Returns `(core_key, commit_only, pinyin_fallback)`:
/// - `commit_only` is true iff `enabled && composing_before && k.kind == KIND_ENTER && k.modifiers == MOD_SHIFT`.
/// - `pinyin_fallback` is true iff `commit_only && layout == 3`: the host sends `Shift+Enter` with `MOD_SHIFT`
///   intact first so an open key-scheme-1 `PunctPopup::Window` still cancels without committing; if the core eats
///   `Shift+Enter` as a pure normal-Pinyin no-op (empty commit and unchanged non-empty preedit), the host
///   immediately follows up with plain `Enter` (`modifiers = 0`) under the same `SHARED` hold so normal Pinyin
///   composition (including Chinese candidates) still commits picked text + raw letters. Zhuyin (`0`/`1`) and
///   Shuangpin (`2`) keep `MOD_SHIFT` intact without fallback so MS Zhuyin K23/S1/S2 and candidate/prediction rules stay untouched.
fn shift_enter_prepare(k: Key, composing_before: bool, layout: u8, enabled: bool) -> (Key, bool, bool) {
    let commit_only = enabled && composing_before && k.kind == KIND_ENTER && k.modifiers == MOD_SHIFT;
    let pinyin_fallback = commit_only && layout == 3;
    (k, commit_only, pinyin_fallback)
}

/// True when `Shift+Enter` in Hanyu Pinyin was eaten as a pure normal-composition no-op (did not commit and
/// did not close a `PunctPopup::Window`, which removes the trailing punctuation mark from `preedit`).
fn shift_enter_needs_pinyin_fallback(o: &CoreOut, preedit_len_before: usize) -> bool {
    o.commit.is_empty() && !o.preedit.is_empty() && o.preedit.len() == preedit_len_before
}

/// Suppresses unhandled passthrough when `commit_only` produced a non-empty commit.
fn shift_enter_apply(o: &mut CoreOut, commit_only: bool) {
    if commit_only && !o.commit.is_empty() {
        o.handled = true;
    }
}

/// Enter adds the marked word, Esc takes the mark back, Backspace and Delete take the marked text out (docs/spec/keys-and-composition.md §4.1.7). Without a
/// mark the same keys send the composition, clear it, or take one character out.
fn for_a_mark(k: Key) -> bool {
    matches!(k.kind, KIND_ENTER | KIND_BACKSPACE | KIND_DELETE | KIND_ESC) && k.modifiers & !MOD_SHIFT == 0
}

/// Such a key, pressed on a mark that is on the screen. Nearly every setting takes the mark away in the core, and so do another profile and another
/// full-width state, which go to it right before a key; no client hears of that before its next answer. Then the key does nothing: the answer is the
/// composition as it is now, without the mark, and to an Enter that the word was not saved (which also keeps the repeats of a held one from the app).
///
/// # Safety
/// `e` is `g.eng`'s live handle under `SHARED`.
unsafe fn send_to_mark(e: *mut ShanjieEngine, k: Key) -> Option<CoreOut> {
    let (mut on, mut o) = (0, ptr::null_mut());
    // SAFETY: caller contract; both out pointers are writable. The state it is in already changes nothing and gives the output of now.
    let rc = unsafe {
        core_ffi::shanjie_engine_full_width(e, &mut on);
        core_ffi::shanjie_engine_set_full_width(e, on, &mut o)
    };
    // SAFETY: the output of the call above, copied and freed once.
    let mut now = unsafe { copy_out(e, o) }.filter(|_| rc == 0)?;
    if now.user_word_marking {
        // SAFETY: caller contract.
        return unsafe { send(e, k) };
    }
    if k.kind == KIND_ENTER {
        now.user_word_result = user_words::RESULT_FAILED;
    }
    Some(now)
}

/// # Safety
/// `e` is `g.eng`'s live handle under `SHARED`.
unsafe fn set_profile_raw(e: *mut ShanjieEngine, profile: u32) -> bool {
    #[cfg(test)]
    if probe::FAIL_PROFILE.swap(false, Ordering::SeqCst) {
        return false;
    }
    // SAFETY: caller contract; the snapshot is freed immediately by `snap`.
    unsafe { snap(|o| core_ffi::shanjie_engine_set_profile(e, profile, o)) }
}

/// A setting could not be applied before the key: clears the left context and the owner (and learning write off), promotes a parked engine and answers
/// a core error. The next key takes over again and applies everything again.
///
/// # Safety
/// `e` is `g.eng`'s live handle under `SHARED`.
unsafe fn fail_before_key(mut g: MutexGuard<'static, Shared>, e: *mut ShanjieEngine, old_a: Option<EngineBox>, took_over: bool) -> Answer {
    // SAFETY: caller contract.
    unsafe {
        let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
    }
    own(&mut g, None);
    let old_b = promote_pending(&mut g);
    let cfg_gen = g.config_gen;
    drop(g);
    drop_displaced_engines(old_a, old_b);
    Answer::Out(wire(cfg_gen, took_over, None, false, false))
}

/// The left context as the core takes it: NUL-terminated UTF-8, without the spaces at its end when `trim_spaces`. One buffer, zeroed when it is dropped.
/// `None` when there is nothing to hand over.
fn left_context_utf8(left_context: &[u16], trim_spaces: bool) -> Option<Zeroed<Vec<u8>>> {
    let mut text = utf8_of(left_context)?;
    if trim_spaces {
        let kept = std::str::from_utf8(&text)
            .ok()?
            .trim_end_matches(|c: char| c.is_whitespace() && !matches!(c, '\n' | '\r' | '\x0B' | '\x0C' | '\u{0085}' | '\u{2028}' | '\u{2029}'))
            .len();
        text.truncate(kept);
    }
    if text.is_empty() {
        return None;
    }
    text.push(0);
    Some(text)
}

fn key_inner(
    me: Owner,
    k: Key,
    policy: ClientPolicy,
    left_context: &[u16],
    auth: LearnAuth,
    mut full_width: Option<&mut bool>,
    dll: OwnerDll,
) -> Answer {
    #[cfg(test)]
    probe::asked("key", me, auth);
    // F2: strip all non-allowlisted modifier bits (notably MOD_COMMAND) before touching the core.
    let k = Key { modifiers: crate::startup::sanitize_modifiers(k.modifiers), ..k };
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    if g.eng.is_none() {
        return Answer::NotReady;
    }
    touch_input();
    g.snap = None;
    let mut old_a: Option<EngineBox> = None;
    let wait_rerank = if matches!(g.live_layout, 2 | 3) {
        k.kind == KIND_SPACE && k.modifiers == 0 && g.selected_top
    } else {
        !g.window
            && ((k.kind == KIND_ENTER && !g.marking)
                || (k.kind == KIND_SPACE
                    && k.modifiers == 0
                    && g.space_commits_ready
                    && g.settings.as_ref().is_some_and(|s| s.space_behavior == 1)))
    };
    if g.owner == Some(me) && wait_rerank {
        let (g2, old) = catch_up(g, me);
        g = g2;
        old_a = old;
    }
    // Always re-read `g.eng` fresh after `catch_up` (which may have released `SHARED`).
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        drop(g);
        drop_displaced_engines(old_a, None);
        return Answer::NotReady;
    };
    let took_over = g.owner != Some(me);
    if took_over {
        // F4: unconditional `reset(e)`, `reset_ascii_raw(e)`, and `reset_full_width_raw(e)` on owner change even if previous `g.owner` was `None`.
        // SAFETY: `e` was just read from `g.eng` under `SHARED`.
        unsafe {
            reset(e);
            reset_ascii_raw(e);
            reset_full_width_raw(e);
        }
        own(&mut g, Some((me, dll)));
        let defaults;
        let user = match g.settings.as_ref() {
            Some(s) => s,
            None => {
                defaults = Settings::default();
                &defaults
            }
        };
        // Asked here and not in the function: tests that drive an engine of their own call that beside the one that asked for the failure.
        #[cfg(test)]
        let fails = probe::FAIL_OWNER_SETTINGS.swap(false, Ordering::SeqCst);
        #[cfg(not(test))]
        let fails = false;
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        if fails || !unsafe { apply_owner_settings_raw(e, &core_settings(user, dll)) } {
            // SAFETY: as above.
            return unsafe { fail_before_key(g, e, old_a, took_over) };
        }
    }
    let composing_before = !took_over && g.composing;
    let preedit_len_before = if took_over { 0 } else { g.preedit_len };
    let shift_enter_commit_only = g.settings.as_ref().is_some_and(|s| s.shift_enter_commit_only);
    let (core_key, commit_only, pinyin_fallback) = shift_enter_prepare(k, composing_before, g.live_layout, shift_enter_commit_only);
    // F7 & F10: synchronize profile under `SHARED` against live `Settings.profile_mode` + hashed `AppProfiles`.
    let profile_mode = g.settings.as_ref().map_or(0, |s| s.profile_mode);
    let desired_profile = profile::resolve_profile_opt(profile_mode, g.app_profiles_hashed.as_ref(), policy);
    if desired_profile != g.profile {
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        if unsafe { set_profile_raw(e, desired_profile) } {
            g.profile = desired_profile;
            if !took_over {
                drop(rr().discard());
                RR_CHANGED.notify_all();
                pred::discard();
            }
        } else {
            // `g.profile` stays as it was.
            // SAFETY: `e` is the live `g.eng` under `SHARED`.
            return unsafe { fail_before_key(g, e, old_a, took_over) };
        }
    }
    // F1, F2, F4: three-branch left-context handling.
    // CRITICAL: when token-allowed and `left_context` is empty (Key 2+ of a composition), NEVER call
    // `shanjie_engine_set_left_context(e, NULL)` — that would wipe Key 1's left context!
    if !policy.allow_left_context {
        #[cfg(test)]
        if probe::ALWAYS_EMPTY_LEFT.load(Ordering::SeqCst) {
            g.left_known_empty = false;
        }
        // Pinyin writes the picked text into the left text itself, so it is emptied before every key there.
        if !g.left_known_empty || g.live_layout == 3 {
            // SAFETY: `e` is the live `g.eng` under `SHARED`.
            g.left_known_empty = unsafe { empty_left_raw(e) };
        }
        #[cfg(test)]
        probe::LAST_LEFT_CTX_LEN.store(usize::MAX, Ordering::SeqCst);
        timing::record(timing::EV_LEFT_CTX, 0, 1);
    } else if !left_context.is_empty() {
        g.left_known_empty = false;
        let mut applied = false;
        #[cfg(test)]
        let mut applied_len = 0usize;
        let trim_spaces = !matches!(g.live_layout, 2 | 3) && g.settings.as_ref().is_some_and(|s| s.space_behavior == 1);
        if let Some(text) = left_context_utf8(left_context, trim_spaces) {
            if let Ok(cstr) = CStr::from_bytes_with_nul(&text) {
                // SAFETY: `e` is live under `SHARED` and `cstr` is valid NUL-terminated UTF-8.
                applied = unsafe { core_ffi::shanjie_engine_set_left_context(e, cstr.as_ptr()) } == 0;
                #[cfg(test)]
                if applied {
                    applied_len = cstr.count_bytes();
                }
            }
        }
        if !applied {
            // SAFETY: `e` is live under `SHARED`.
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            #[cfg(test)]
            probe::LAST_LEFT_CTX_LEN.store(usize::MAX, Ordering::SeqCst);
        } else {
            #[cfg(test)]
            probe::LAST_LEFT_CTX_LEN.store(applied_len, Ordering::SeqCst);
        }
        timing::record(timing::EV_LEFT_CTX, u64::from(applied), 0);
    } else {
        timing::record(timing::EV_LEFT_CTX, 0, 0);
    }

    // F4/F6/F7: race-free per-key learning read/write gate in the same `SHARED` lock hold as `send(e, k)`.
    g.ctx_allow_learning = auth.write;
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    unsafe {
        set_learning_read(&mut g, e, auth.read);
        let _ = core_ffi::shanjie_engine_set_learning(e, u32::from(auth.write));
    }

    if let Some(fw) = full_width.as_deref() {
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        unsafe {
            let _ = snap(|o| core_ffi::shanjie_engine_set_full_width(e, u32::from(*fw), o));
        }
    }
    #[cfg(test)]
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    probe::LEFT_AT_KEY.store(unsafe { core_ffi::kept_probe(e) }.left_chars, Ordering::SeqCst);
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    let mut out = unsafe { if g.marking && for_a_mark(core_key) { send_to_mark(e, core_key) } else { send(e, core_key) } };
    if pinyin_fallback && out.as_ref().is_some_and(|o| shift_enter_needs_pinyin_fallback(o, preedit_len_before)) {
        // SAFETY: `e` is still the live `g.eng` under `SHARED`.
        out = unsafe { send(e, Key { modifiers: 0, ..core_key }) };
    }
    if let Some(fw) = full_width.as_deref_mut() {
        let mut on = u32::from(*fw);
        // SAFETY: `e` is the live `g.eng` under `SHARED`; `on` is writable.
        let _ = unsafe { core_ffi::shanjie_engine_full_width(e, &mut on) };
        *fw = on != 0;
    }
    sync_learning_flags_if_changed(&mut g);
    let Some(mut o) = out else {
        // F4 & F11: core returned non-zero — immediately clear left context, learning write, owner, and residual rerank/pred jobs.
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        unsafe {
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
        }
        own(&mut g, None);
        let old_b = promote_pending(&mut g);
        let cfg_gen = g.config_gen;
        drop(g);
        drop_displaced_engines(old_a, old_b);
        return Answer::Out(wire(cfg_gen, took_over, None, false, false));
    };
    shift_enter_apply(&mut o, commit_only);
    hand_over(&mut g, &mut o);
    g.shown(&o);
    // A commit ends the composition the empty left text was set for: the next one gets its own, also when it began in the same call.
    g.left_known_empty &= o.commit.is_empty() && g.composing;
    // SAFETY: `e` is still the live `g.eng` under `SHARED`.
    let (jobs_ok, old_b) = unsafe { take_jobs_after_engine_call(&mut g, e, me, Some(&o)) };
    let pending = rr().pending(me);
    let pred_pending = if jobs_ok && old_b.is_none() { (unsafe { pred_pending_raw(e) }) || pred::pending(me) } else { false };
    let cfg_gen = g.config_gen;
    drop(g);
    // Old engines dropped strictly OUTSIDE `SHARED`.
    drop_displaced_engines(old_a, old_b);
    Answer::Out(wire(cfg_gen, took_over, Some(o), pending, pred_pending))
}

/// Test convenience wrapper for W5 profile/left-context tests (fail-closed learning write = false, read = true).
#[cfg(test)]
pub fn key_with_context(me: Owner, k: Key, policy: ClientPolicy, left_context: &[u16]) -> Answer {
    key_with_context_and_auth(me, k, policy, left_context, LearnAuth { write: false, read: true })
}

/// Test convenience wrapper for W4 Windows learning-authority tests (chat desktop policy, no left context).
#[cfg(all(windows, test))]
pub fn key_with_auth(me: Owner, k: Key, auth: LearnAuth) -> Answer {
    key_with_context_and_auth(me, k, ClientPolicy::chat_desktop(), &[], auth)
}

/// Test convenience wrapper for pre-W5 chat-profile tests (no left context, fail-closed learning write = false).
#[cfg(test)]
pub fn key(me: Owner, k: Key) -> Answer {
    key_with_context_and_auth(me, k, ClientPolicy::chat_desktop(), &[], LearnAuth { write: false, read: true })
}

/// Inserts a validated punctuation/symbol UTF-16 slice for `me` with verified learning authority (`WIN-PUNCT-KEYPAD-1` §2.3, `[F2]`, `[F8]`):
/// - If `g.owner != Some(me)`: zero side effects (does NOT call `touch_activity()`), returns
///   `Out { ran: true, core_error: true, took_over: true, handled: false, .. }`.
/// - Monotonically narrows `LearnAuth`: `set_learning_read(auth.read)` and
///   `set_learning(auth.write && g.ctx_allow_learning)` so overflow commits in sensitive/private fields never learn.
/// - Converts `symbol_utf16` to a temporary UTF-8 buffer (`Zeroed`: zeroed on every exit path),
///   calls `shanjie_engine_insert_symbol`, drains `RR`/`PRED` and promotes `pending_eng` outside `SHARED` via
///   `take_jobs_after_engine_call`.
pub fn insert_symbol_with_auth(me: Owner, symbol_utf16: &[u16], auth: LearnAuth) -> Answer {
    #[cfg(test)]
    probe::asked("insert_symbol", me, auth);
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    if g.eng.is_none() {
        return Answer::NotReady;
    }
    if g.owner != Some(me) {
        let mut o = empty_out(false);
        o.config_gen = g.config_gen;
        o.core_error = true;
        o.took_over = true;
        return Answer::Out(o);
    }
    g.snap = None;
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return Answer::NotReady;
    };
    touch_input();
    g.left_known_empty = false;
    if !shanjie_win_proto::symbol_utf16_ok(symbol_utf16) {
        let pred_owed = unsafe { pred_pending_raw(e) };
        let pending = rr().pending(me);
        let pred_pending = pred_owed || pred::pending(me);
        let cfg_gen = g.config_gen;
        drop(g);
        return Answer::Out(wire(cfg_gen, false, None, pending, pred_pending));
    }
    let Some(utf8) = utf8_of(symbol_utf16) else {
        let pred_owed = unsafe { pred_pending_raw(e) };
        let pending = rr().pending(me);
        let pred_pending = pred_owed || pred::pending(me);
        let cfg_gen = g.config_gen;
        drop(g);
        return Answer::Out(wire(cfg_gen, false, None, pending, pred_pending));
    };
    let allow_write = auth.write && g.ctx_allow_learning;
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    unsafe {
        set_learning_read(&mut g, e, auth.read);
        let _ = core_ffi::shanjie_engine_set_learning(e, u32::from(allow_write));
    }
    let mut o_ptr: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: `e` is the live `g.eng` under `SHARED`; `utf8` is valid UTF-8 of 1..=32 bytes; `o_ptr` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_insert_symbol(e, utf8.as_ptr(), utf8.len(), &mut o_ptr) };
    drop(utf8);
    // SAFETY: output of the call above, copied and freed once.
    let mut out = unsafe { copy_out(e, o_ptr) };
    sync_learning_flags_if_changed(&mut g);
    match rc {
        0 => {
            if let Some(o) = &mut out {
                hand_over(&mut g, o);
            }
            if let Some(o) = &out {
                g.shown(o);
            } else {
                g.nothing_shown();
            }
            // SAFETY: `e` is still the live `g.eng` under `SHARED`.
            let (jobs_ok, old_eng) = unsafe { take_jobs_after_engine_call(&mut g, e, me, out.as_ref()) };
            let pending = rr().pending(me);
            let pred_pending = if jobs_ok && old_eng.is_none() { (unsafe { pred_pending_raw(e) }) || pred::pending(me) } else { false };
            let cfg_gen = g.config_gen;
            drop(g);
            drop_displaced_engines(old_eng, None);
            Answer::Out(wire(cfg_gen, false, out, pending, pred_pending))
        }
        2 => {
            let pred_owed = unsafe { pred_pending_raw(e) };
            if !pred_owed {
                pred::discard();
            }
            let pending = rr().pending(me);
            let pred_pending = pred_owed || pred::pending(me);
            let cfg_gen = g.config_gen;
            drop(g);
            Answer::Out(wire(cfg_gen, false, None, pending, pred_pending))
        }
        _ => {
            // SAFETY: `e` is live under `SHARED`.
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            own(&mut g, None);
            let old_eng = promote_pending(&mut g);
            let cfg_gen = g.config_gen;
            drop(g);
            drop_displaced_engines(old_eng, None);
            Answer::Out(wire(cfg_gen, false, None, false, false))
        }
    }
}

/// Mouse pick of index `index` for `me` with verified learning authority (WIN-W2 §1.1, WIN-W4 §1.2):
/// - If `g.owner != Some(me)`: touches nothing and returns `Out { ran: true, core_error: true, took_over: true, handled: false, .. }`.
/// - If `g.owner == Some(me)`: NEVER calls `catch_up()`; enforces `set_learning_read(auth.read)` and
///   `set_learning(auth.write && g.ctx_allow_learning)` immediately before `shanjie_engine_pick` under `SHARED`
///   so clicking a candidate in a `PRIVATE_ONLY` field (`ctx_allow_learning == false`) NEVER persists to `learning.tsv`.
/// - Clears `ctx_allow_learning` and `set_learning(0)` on composition end (`take_jobs_after_engine_call`) or core error (`own(None)`).
pub fn pick_with_auth(me: Owner, index: u32, auth: LearnAuth) -> Answer {
    #[cfg(test)]
    probe::asked("pick", me, auth);
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    if g.eng.is_none() {
        return Answer::NotReady;
    }
    if g.owner != Some(me) {
        let mut o = empty_out(false);
        o.config_gen = g.config_gen;
        o.core_error = true;
        o.took_over = true;
        return Answer::Out(o);
    }
    g.snap = None;
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return Answer::NotReady;
    };
    touch_input();
    g.left_known_empty = false;
    let allow_write = auth.write && g.ctx_allow_learning;
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    unsafe {
        set_learning_read(&mut g, e, auth.read);
        let _ = core_ffi::shanjie_engine_set_learning(e, u32::from(allow_write));
    }
    let mut o_ptr: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: `e` is the live `g.eng` under `SHARED`; `o_ptr` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_pick(e, index, &mut o_ptr) };
    // SAFETY: output of the call above, copied and freed once.
    let mut out = unsafe { copy_out(e, o_ptr) };
    sync_learning_flags_if_changed(&mut g);
    match rc {
        0 => {
            if let Some(o) = &mut out {
                hand_over(&mut g, o);
            }
            if let Some(o) = &out {
                g.shown(o);
            } else {
                g.nothing_shown();
            }
            // SAFETY: `e` is still the live `g.eng` under `SHARED`.
            let (jobs_ok, old_eng) = unsafe { take_jobs_after_engine_call(&mut g, e, me, out.as_ref()) };
            let pending = rr().pending(me);
            let pred_pending = if jobs_ok && old_eng.is_none() { (unsafe { pred_pending_raw(e) }) || pred::pending(me) } else { false };
            let cfg_gen = g.config_gen;
            drop(g);
            drop_displaced_engines(old_eng, None);
            Answer::Out(wire(cfg_gen, false, out, pending, pred_pending))
        }
        2 => {
            // No prediction row / window or index out of range: state unchanged, never reset.
            // If `pick` caught up an owed prediction row to empty before returning 2, discard any stale PRED slot.
            let pred_owed = unsafe { pred_pending_raw(e) };
            if !pred_owed {
                pred::discard();
            }
            let pending = rr().pending(me);
            let pred_pending = pred_owed || pred::pending(me);
            let cfg_gen = g.config_gen;
            drop(g);
            Answer::Out(wire(cfg_gen, false, None, pending, pred_pending))
        }
        _ => {
            // Core returned 4 (or unexpected error) and reset itself in discard mode; clear left context and learning write defensively (F4).
            // SAFETY: `e` is live under `SHARED`.
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            own(&mut g, None);
            let old_eng = promote_pending(&mut g);
            let cfg_gen = g.config_gen;
            drop(g);
            drop_displaced_engines(old_eng, None);
            Answer::Out(wire(cfg_gen, false, None, false, false))
        }
    }
}

/// Test convenience wrapper for pre-W4 `pick` tests (fail-closed learning write = false, read = true).
#[cfg(test)]
pub fn pick(me: Owner, index: u32) -> Answer {
    pick_with_auth(me, index, LearnAuth { write: false, read: true })
}

/// Candidate page turn (`delta` ∈ {-1, +1}) for `me` with verified learning authority (WIN-W8 §1.1, W8-05, WIN-W4 §1.2):
/// - First verifies `g.owner == Some(me)`: a non-owner touches NOTHING (neither `g.snap`, `RR`, `PRED` nor engine)
///   and returns the fixed empty `Out { ran: true, core_error: true, took_over: true, handled: false, pending: false, pred_pending: false, candidate_selected: -1, .. }`.
/// - Defensively verifies `delta ∈ {-1, 1}` (invalid returns `core_error: true, handled: false` without resetting).
/// - NEVER calls `catch_up()`, NEVER clears in-flight `RR`/`PRED` on valid or `rc == 2` calls.
/// - Enforces `set_learning_read(auth.read)` and `set_learning(auth.write && g.ctx_allow_learning)` before `shanjie_engine_page`
///   (`shanjie_engine_page` never writes to `LearnStore`, while enforcing `0` on any unauthorized/private context without
///   corrupting `paused`/`fixed.pre` of an active authorized composition).
/// - `rc == 0`: when `handled`, updates `g.composing`/`g.window` and clears `g.snap = None`; returns `Out` truthfully.
/// - `rc == 2`: never resets engine; returns `core_error: true, handled: false`.
/// - `rc == 4` (or other): calls `own(&mut g, None)` (clears `RR`/`PRED`/`g.snap`/`ctx_allow_learning`/`set_learning(0)`) and promotes `pending_eng` outside `SHARED`.
pub fn page_with_auth(me: Owner, delta: i8, auth: LearnAuth) -> Answer {
    #[cfg(test)]
    probe::asked("page", me, auth);
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    if g.eng.is_none() {
        return Answer::NotReady;
    }
    if g.owner != Some(me) {
        let mut o = empty_out(false);
        o.config_gen = g.config_gen;
        o.core_error = true;
        o.took_over = true;
        return Answer::Out(o);
    }
    if delta != -1 && delta != 1 {
        let mut o = empty_out(false);
        o.config_gen = g.config_gen;
        o.core_error = true;
        return Answer::Out(o);
    }
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return Answer::NotReady;
    };
    touch_activity();
    let allow_write = auth.write && g.ctx_allow_learning;
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    unsafe {
        set_learning_read(&mut g, e, auth.read);
        let _ = core_ffi::shanjie_engine_set_learning(e, u32::from(allow_write));
    }
    let mut o_ptr: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: `e` is the live `g.eng` under `SHARED`; `o_ptr` is a valid out pointer.
    let rc = unsafe { core_ffi::shanjie_engine_page(e, i32::from(delta), &mut o_ptr) };
    // SAFETY: output of the call above, copied and freed once.
    let mut out = unsafe { copy_out(e, o_ptr) };
    sync_learning_flags_if_changed(&mut g);
    match rc {
        0 => {
            if let Some(o) = &mut out {
                // Not handled: the client leaves its document alone, so held text waits for the next answer.
                if o.handled {
                    hand_over(&mut g, o);
                    g.shown(o);
                    g.snap = None;
                }
            }
            let pending = rr().pending(me);
            // SAFETY: `e` is still the live `g.eng` under `SHARED`.
            let pred_pending = (unsafe { pred_pending_raw(e) }) || pred::pending(me);
            let cfg_gen = g.config_gen;
            drop(g);
            Answer::Out(wire(cfg_gen, false, out, pending, pred_pending))
        }
        2 => {
            // Closed window or invalid input: state unchanged, never reset engine or clear RR/PRED.
            let pending = rr().pending(me);
            // SAFETY: `e` is still the live `g.eng` under `SHARED`.
            let pred_pending = (unsafe { pred_pending_raw(e) }) || pred::pending(me);
            let cfg_gen = g.config_gen;
            drop(g);
            Answer::Out(wire(cfg_gen, false, None, pending, pred_pending))
        }
        _ => {
            // Core returned 4 (or unexpected error) and reset itself in discard mode; clear left context and learning write defensively (F4).
            // SAFETY: `e` is live under `SHARED`.
            unsafe {
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            own(&mut g, None);
            let old_eng = promote_pending(&mut g);
            let cfg_gen = g.config_gen;
            drop(g);
            drop_displaced_engines(old_eng, None);
            Answer::Out(wire(cfg_gen, false, None, false, false))
        }
    }
}

/// Handles `T_SET_ASCII { ctx, on }` for `me` with verified learning authority (WIN-W3 §1.2, WIN-W4 §1.2, WIN-W5 F4):
/// - Non-owner (`g.owner != Some(me)`): leaves current owner and engine untouched and returns
///   `Out { ran: true, core_error: true, took_over: true, handled: false, .. }`.
/// - Owner (`g.owner == Some(me)`): enforces `set_learning_read(auth.read)` and
///   `set_learning(auth.write && g.ctx_allow_learning)` immediately before the core call under `SHARED`;
///   when `effective_on && !((layout == 0 && !abbreviation) || layout == 2)`, runs `shanjie_engine_reset(e, 2, ...)`
///   to discard unfinished syllables and commit completed ones (empty `preedit`); otherwise runs
///   `shanjie_engine_set_ascii(e, effective_on, ...)`.
/// - Drains BOTH `shanjie_engine_rerank_take` and `shanjie_engine_pred_take`.
/// - Core error (`rc != 0`): clears left context (`set_left_context(NULL)`), calls `own(&mut g, None)`,
///   promotes any parked engine outside `SHARED`, and returns `core_error: true`.
/// - Composition end (`!g.composing`): resets `ascii = 0`, clears `ctx_allow_learning`, `set_learning(0)`,
///   `set_left_context(NULL)`, discards `PRED`, and promotes any parked engine outside `SHARED`.
pub fn set_ascii_with_auth(me: Owner, on: bool, auth: LearnAuth) -> Answer {
    #[cfg(test)]
    probe::asked("set_ascii", me, auth);
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return Answer::NotReady;
    };
    let cfg_gen = g.config_gen;
    if g.owner != Some(me) {
        return Answer::Out(wire(cfg_gen, true, None, false, false));
    }
    touch_activity();
    g.left_known_empty = false;
    g.snap = None;
    drop(rr().discard());
    RR_CHANGED.notify_all();
    pred::discard();
    let allow_write = auth.write && g.ctx_allow_learning;
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    unsafe {
        set_learning_read(&mut g, e, auth.read);
        let _ = core_ffi::shanjie_engine_set_learning(e, u32::from(allow_write));
    }
    // Taskbar left-click `OnClick` toggles Chinese/English freely via `T_SET_ASCII` (WIN-W12 §1.1).
    let effective_on = on;
    let ascii_on = g.client_config.ascii_on();
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: `e` is the live `g.eng` under `SHARED`; `o` is freed by `copy_out`.
    let rc = unsafe {
        if effective_on && !ascii_on {
            core_ffi::shanjie_engine_reset(e, 2, &mut o)
        } else {
            core_ffi::shanjie_engine_set_ascii(e, u32::from(effective_on), &mut o)
        }
    };
    // SAFETY: output of the call above.
    let mut out = unsafe { copy_out(e, o) }.filter(|_| rc == 0);
    if let Some(o) = &mut out {
        hand_over(&mut g, o);
    }
    sync_learning_flags_if_changed(&mut g);
    let mut j: *mut ShanjieRerankJob = ptr::null_mut();
    // SAFETY: `e` is still the live `g.eng` under `SHARED`.
    let j_rc = unsafe { core_ffi::shanjie_engine_rerank_take(e, &mut j) };
    if !j.is_null() {
        #[cfg(test)]
        probe::TAKES.fetch_add(1, Ordering::SeqCst);
        drop(Job(j));
    }
    let mut pj: *mut ShanjiePredJob = ptr::null_mut();
    // SAFETY: `e` is still the live `g.eng` under `SHARED`.
    let pj_rc = unsafe { core_ffi::shanjie_engine_pred_take(e, &mut pj) };
    if !pj.is_null() {
        #[cfg(test)]
        probe::PRED_TAKES.fetch_add(1, Ordering::SeqCst);
        drop(PredJob(pj));
    }
    if rc != 0 || out.is_none() || j_rc != 0 || pj_rc != 0 {
        // SAFETY: `e` is live under `SHARED`; clear left context BEFORE `own(None)` (W5 F4).
        unsafe {
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
        }
        own(&mut g, None);
        let old_b = promote_pending(&mut g);
        let cfg_gen = g.config_gen;
        drop(g);
        drop_displaced_engines(old_b, None);
        return Answer::Out(wire(cfg_gen, false, None, false, false));
    }
    let mut old_b: Option<EngineBox> = None;
    if let Some(ref co) = out {
        g.shown(co);
        if !g.composing {
            g.ctx_allow_learning = false;
            // SAFETY: composition ended cleanly; ensure `self.ascii`, learning write, and left context do not linger (W3/W4/W5 F4).
            unsafe {
                reset_ascii_raw(e);
                let _ = core_ffi::shanjie_engine_set_learning(e, 0);
                let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
            }
            pred::discard();
            if g.pending_eng.is_some() {
                own(&mut g, None);
                old_b = promote_pending(&mut g);
            }
        }
    }
    let pred_pending = if old_b.is_none() {
        // SAFETY: `e` is still the live `g.eng` under `SHARED`.
        (unsafe { pred_pending_raw(e) }) || pred::pending(me)
    } else {
        false
    };
    let cfg_gen = g.config_gen;
    drop(g);
    drop_displaced_engines(old_b, None);
    Answer::Out(wire(cfg_gen, false, out, false, pred_pending))
}

/// Test convenience wrapper for pre-W4 `set_ascii` tests (fail-closed learning write = false, read = true).
#[cfg(test)]
pub fn set_ascii(me: Owner, on: bool) -> Answer {
    set_ascii_with_auth(me, on, LearnAuth { write: false, read: true })
}

/// `SetFullWidth { ctx, on }` of `me` (WIN-S1-FW-CAPSHIFT-1, SEC-03, SEC-05):
/// strictly mirrors `poll` (`SEC-3B-06`) — checks `OWNER_CONN`/`OWNER_CTX` locklessly first so a non-owner
/// never locks `SHARED` and never calls `touch_activity()`. Only when `g.owner == Some(me)` under `try_lock()`
/// does it touch activity and call `shanjie_engine_set_full_width`, returning the core's real snapshot
/// (preserving active `preedit` so the client never drops `ConnState.composing`).
/// `drawn`: the caller shows the owner what is composed as this answer has it. The text service on Windows and the fcitx5 addon take only the state from
/// it, so a mark that this call takes away in the core stays on their screens (`Shared::marking`).
pub fn set_full_width(me: Owner, on: bool, drawn: bool) -> Answer {
    if !ready() {
        return Answer::NotReady;
    }
    if OWNER_CONN.load(Ordering::SeqCst) != me.conn || OWNER_CTX.load(Ordering::SeqCst) != me.ctx {
        let cfg = client_config();
        let allowed = matches!(cfg.key_scheme, 1 | 2) && cfg.layout <= 1;
        let mut out = empty_out(true);
        out.config_gen = cfg.config_gen;
        out.full_width = allowed && on;
        return Answer::Out(out);
    }
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => return Answer::Busy,
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else {
        return Answer::NotReady;
    };
    let cfg_gen = g.config_gen;
    let allowed = full_width_allowed_locked(&g);
    if g.owner != Some(me) {
        let mut out = empty_out(true);
        out.config_gen = cfg_gen;
        out.full_width = allowed && on;
        return Answer::Out(out);
    }
    // SEC-03 / SEC-3B-06: update idle activity strictly after verifying `g.owner == Some(me)`.
    touch_activity();
    let eff = allowed && on;
    let mut o: *mut ShanjieOutput = ptr::null_mut();
    // SAFETY: `e` is the live `g.eng` under `SHARED`.
    let rc = unsafe { core_ffi::shanjie_engine_set_full_width(e, u32::from(eff), &mut o) };
    // SAFETY: output of the call above. The client writes no text from this answer, so held text stays held (`hand_over`).
    let out = unsafe { copy_out(e, o) }.filter(|_| rc == 0);
    if rc != 0 || out.is_none() {
        // SAFETY: `e` is live under `SHARED`; fail-closed cleanup mirrors `set_ascii_with_auth`.
        unsafe {
            let _ = core_ffi::shanjie_engine_set_left_context(e, ptr::null());
        }
        own(&mut g, None);
        let old_b = promote_pending(&mut g);
        let cfg_gen = g.config_gen;
        drop(g);
        drop_displaced_engines(old_b, None);
        return Answer::Out(wire(cfg_gen, false, None, false, false));
    }
    if let Some(o) = out.as_ref().filter(|_| drawn) {
        g.marking = o.user_word_marking;
    }
    let pending = rr().pending(me);
    // SAFETY: `e` is still the live `g.eng` under `SHARED`.
    let pred_pending = (unsafe { pred_pending_raw(e) }) || pred::pending(me);
    drop(g);
    let mut w = wire(cfg_gen, false, out, pending, pred_pending);
    w.full_width = eff;
    Answer::Out(w)
}

fn not_yours(config_gen: u64) -> Polled {
    Polled { config_gen, pending: false, pred_pending: false, what: PollResult::Idle }
}

/// `Poll { ctx, snap }` of `me`. Never waits for `SHARED`.
/// Checks `RR` first, then `PRED`; returns `Running` if EITHER `RR` or `PRED` is pending/in-flight.
pub fn poll(me: Owner, acked: u64) -> Polled {
    if OWNER_CONN.load(Ordering::SeqCst) != me.conn || OWNER_CTX.load(Ordering::SeqCst) != me.ctx {
        return not_yours(CONFIG_GEN.load(Ordering::Acquire));
    }
    let mut g = match SHARED.try_lock() {
        Ok(g) => g,
        Err(TryLockError::WouldBlock) => {
            return Polled { config_gen: CONFIG_GEN.load(Ordering::Acquire), pending: true, pred_pending: false, what: PollResult::Running };
        }
        Err(TryLockError::Poisoned(_)) => exit(EXIT_POISONED),
    };
    let mut cfg_gen = g.config_gen;
    let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else { return not_yours(cfg_gen) };
    if g.owner != Some(me) {
        return not_yours(cfg_gen);
    }
    // SEC-3B-06: update idle activity strictly after verifying `g.owner == Some(me)`.
    touch_activity();
    // A snapshot carries no `commit` (`snapshot_ok`): shown now, it would take the held text off the screen until the next answer brings it.
    if g.held_commit.is_some() {
        return not_yours(cfg_gen);
    }
    match &g.snap {
        Some(s) if s.owner == me && s.id != acked => {
            let pending = s.from_rerank || rr().pending(me);
            let pred_pending = unsafe { pred_pending_raw(e) } || pred::pending(me);
            return Polled { config_gen: cfg_gen, pending, pred_pending, what: PollResult::Snapshot { snap: s.id, out: Out::clone(&s.out) } };
        }
        Some(_) => g.snap = None,
        None => {}
    }
    let mut old_eng: Option<EngineBox> = None;
    // 1. Check RR first.
    if let Some(job) = rr().take_done(me) {
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        let (applied, displaced) = unsafe { apply(&mut g, e, job) };
        old_eng = displaced;
        cfg_gen = g.config_gen;
        if let Some(o) = applied {
            g.shown(&o);
            let ended = o.preedit.is_empty() && o.candidate_selected < 0;
            // SAFETY: `e` is still live under `SHARED`; immediately take any newly planned PredJob.
            let (pred_ok, displaced2) = unsafe { take_pred_only(&mut g, e, me, ended) };
            if !pred_ok {
                cfg_gen = g.config_gen;
                drop(g);
                drop_displaced_engines(old_eng, displaced2);
                return not_yours(cfg_gen);
            }
            let pred_pending = unsafe { pred_pending_raw(e) } || pred::pending(me);
            g.snaps += 1;
            let (id, out) = (g.snaps, wire(cfg_gen, false, Some(o), true, pred_pending));
            g.snap = Some(Snapshot { owner: me, id, from_rerank: true, out: Zeroed::new(out.clone()) });
            drop(g);
            drop_displaced_engines(old_eng, displaced2);
            return Polled { config_gen: cfg_gen, pending: true, pred_pending, what: PollResult::Snapshot { snap: id, out } };
        }
        if g.owner != Some(me) {
            drop(g);
            drop_displaced_engines(old_eng, None);
            return not_yours(cfg_gen);
        }
    }
    // 2. Check PRED second (if RR had nothing applied).
    if let Some(pjob) = pred::take_done(me) {
        // SAFETY: `e` is the live `g.eng` under `SHARED`.
        let (applied, displaced) = unsafe { apply_pred(&mut g, e, pjob) };
        if displaced.is_some() {
            old_eng = displaced;
        }
        cfg_gen = g.config_gen;
        if let Some(o) = applied {
            g.shown(&o);
            let pending = rr().pending(me);
            let pred_pending = unsafe { pred_pending_raw(e) } || pred::pending(me);
            g.snaps += 1;
            let (id, out) = (g.snaps, wire(cfg_gen, false, Some(o), pending, pred_pending));
            g.snap = Some(Snapshot { owner: me, id, from_rerank: false, out: Zeroed::new(out.clone()) });
            drop(g);
            drop_displaced_engines(old_eng, None);
            return Polled { config_gen: cfg_gen, pending, pred_pending, what: PollResult::Snapshot { snap: id, out } };
        }
        if g.owner != Some(me) {
            drop(g);
            drop_displaced_engines(old_eng, None);
            return not_yours(cfg_gen);
        }
    }
    // 3. Running if EITHER RR or PRED is pending/in-flight (or core pred_pending != 0).
    let rr_pending = rr().pending(me);
    let pred_owed = unsafe { pred_pending_raw(e) };
    let pred_pending = pred_owed || pred::pending(me);
    let res = if rr_pending || pred_pending {
        Polled { config_gen: cfg_gen, pending: rr_pending, pred_pending, what: PollResult::Running }
    } else {
        not_yours(cfg_gen)
    };
    drop(g);
    drop_displaced_engines(old_eng, None);
    res
}

/// `Release { ctx }`: discards the owner's state, resets learning write off (F4), and promotes any parked rebuilt engine.
pub fn release(me: Owner) {
    let old = {
        let mut g = lock_wait();
        g.snap = None;
        if g.owner == Some(me) {
            touch_activity();
            if let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) {
                // SAFETY: live engine, lock held.
                unsafe {
                    let _ = core_ffi::shanjie_engine_set_learning(e, 0);
                    reset(e);
                }
            }
            own(&mut g, None);
            promote_pending(&mut g)
        } else {
            None
        }
    };
    // Dropped strictly OUTSIDE `SHARED`; OS trim runs ONLY when an engine was displaced (`SEC-3B-06`, `SEC-3B-07`).
    drop_displaced_engines(old, None);
}

/// `Reset` or connection close: discards this connection's state, resets learning write off (F4), and promotes any parked rebuilt engine.
pub fn drop_connection(conn: u64) {
    let old = {
        let mut g = lock_wait();
        if g.owner.is_some_and(|o| o.conn == conn) {
            g.snap = None;
            if let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) {
                // SAFETY: live engine, lock held.
                unsafe {
                    let _ = core_ffi::shanjie_engine_set_learning(e, 0);
                    reset(e);
                }
            }
            own(&mut g, None);
            promote_pending(&mut g)
        } else {
            None
        }
    };
    // Dropped strictly OUTSIDE `SHARED`; OS trim runs ONLY when an engine was displaced (`SEC-3B-06`, `SEC-3B-07`).
    drop_displaced_engines(old, None);
}

/// Test probes (docs/spec/windows-tip.md §5.11, WIN-W1 §3.1).
#[cfg(test)]
pub mod probe {
    use super::*;

    /// Moves with every input (the 60 s until an open composition is cleared start anew).
    pub fn input_seq() -> u64 {
        INPUT_SEQ.load(Ordering::SeqCst)
    }

    pub static TAKES: AtomicU64 = AtomicU64::new(0);
    pub static RERANK_TAKE_CALLS: AtomicU64 = AtomicU64::new(0);
    pub static FREES: AtomicU64 = AtomicU64::new(0);
    pub static RUNNING: AtomicU64 = AtomicU64::new(0);
    pub static RUNNING_MAX: AtomicU64 = AtomicU64::new(0);
    pub static RUNS: AtomicU64 = AtomicU64::new(0);
    pub static ENTER_WAITS: AtomicU64 = AtomicU64::new(0);
    pub static ENGINE_FREES: AtomicU64 = AtomicU64::new(0);
    pub static RERANK_THREAD_STARTS: AtomicU64 = AtomicU64::new(0);
    pub static PRED_TAKES: AtomicU64 = AtomicU64::new(0);
    pub static PRED_TAKE_CALLS: AtomicU64 = AtomicU64::new(0);
    pub static PRED_FREES: AtomicU64 = AtomicU64::new(0);
    pub static PRED_RUNNING: AtomicU64 = AtomicU64::new(0);
    pub static PRED_RUNS: AtomicU64 = AtomicU64::new(0);
    pub static PRED_THREAD_STARTS: AtomicU64 = AtomicU64::new(0);
    pub static GATE: Mutex<()> = Mutex::new(());
    pub static PRED_GATE: Mutex<()> = Mutex::new(());
    pub static LAST_LEFT_CTX_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
    pub static OS_TRIM_AFTER_DROP_CALLS: AtomicU64 = AtomicU64::new(0);
    /// Calls that set the core's left text empty before a key (`empty_left_raw`).
    pub static EMPTY_LEFTS: AtomicU64 = AtomicU64::new(0);
    /// The next one fails without reaching the core.
    pub static FAIL_NEXT_EMPTY_LEFT: AtomicBool = AtomicBool::new(false);
    /// Every key of a client that gives no left text sets it empty, as before `Shared::left_known_empty`.
    pub static ALWAYS_EMPTY_LEFT: AtomicBool = AtomicBool::new(false);
    /// Characters of the core's left text when the last key reached the core.
    pub static LEFT_AT_KEY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    /// The next prediction job ends without a result, as one that panicked does: its row stays owed, and its owner polls on.
    pub static FAIL_NEXT_PRED_RUN: AtomicBool = AtomicBool::new(false);
    /// The next `trim_memory` or `clear_open` that reaches the core's trim finds it failing.
    pub static FAIL_NEXT_TRIM: AtomicBool = AtomicBool::new(false);
    /// The next takeover cannot apply its settings (`apply_owner_settings_raw`); the next profile switch fails.
    pub static FAIL_OWNER_SETTINGS: AtomicBool = AtomicBool::new(false);
    /// The next `Out` or snapshot is one no DLL takes (`wire`): the defect the last check of an answer is there for.
    pub static SPOIL_ANSWER: AtomicBool = AtomicBool::new(false);
    pub static FAIL_PROFILE: AtomicBool = AtomicBool::new(false);
    /// Puts `text` where a settings call leaves what it sent (`Shared::held_commit`).
    pub fn hold_text(text: &str) {
        lock_wait().held_commit = Some(String::from(text).into());
    }

    /// For each run of a rerank job, the scores in its tray (`job_scores`) right before it and right after it.
    pub static RUN_SCORES: Mutex<Vec<((usize, usize), (usize, usize))>> = Mutex::new(Vec::new());
    static BEFORE_UPDATE_IN_PLACE_LOCK: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
    static BEFORE_PARK: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
    static AFTER_COMMIT_UNLOCKED: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
    static AFTER_PRELOAD_BEFORE_COMMIT: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
    /// OPENCC-PIN-1: delay injected into every OpenCC table read (`SimplifiedLoader::ensure_loaded`), in milliseconds.
    pub static TABLE_LOAD_DELAY_MS: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static TABLE_LOADS_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    fn take_hook(slot: &Mutex<Option<Box<dyn FnOnce() + Send>>>) -> Option<Box<dyn FnOnce() + Send>> {
        slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    /// OPENCC-PIN-1 seam (i): runs once, on the settings thread, after a settings commit released `SHARED` and before the
    /// commit function returns.
    pub fn set_after_commit_unlocked(hook: impl FnOnce() + Send + 'static) {
        *AFTER_COMMIT_UNLOCKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    pub fn run_after_commit_unlocked() {
        if let Some(f) = take_hook(&AFTER_COMMIT_UNLOCKED) {
            f();
        }
    }

    /// OPENCC-PIN-1 seam (ii): runs once in `ReloadDriver::apply_with_payload` after the OpenCC preload, before the commit.
    pub fn set_after_preload_before_commit(hook: impl FnOnce() + Send + 'static) {
        *AFTER_PRELOAD_BEFORE_COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    pub fn run_after_preload_before_commit() {
        if let Some(f) = take_hook(&AFTER_PRELOAD_BEFORE_COMMIT) {
            f();
        }
    }

    /// OPENCC-PIN-1 seam (iii): counts a table read on the calling thread and sleeps for the injected delay.
    pub fn on_table_load() {
        TABLE_LOADS_HERE.with(|c| c.set(c.get() + 1));
        let ms = TABLE_LOAD_DELAY_MS.load(Ordering::SeqCst);
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }

    /// Table reads made on the calling thread so far.
    pub fn table_loads_here() -> u64 {
        TABLE_LOADS_HERE.with(std::cell::Cell::get)
    }

    /// What happens between the moment the trim loop finds nothing left to do and the moment it announces its sleep.
    pub fn set_before_park(hook: impl FnOnce() + Send + 'static) {
        *BEFORE_PARK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }
    pub fn run_before_park() {
        let hook = BEFORE_PARK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(f) = hook {
            f();
        }
    }
    pub fn set_before_update_in_place_lock(hook: impl FnOnce() + Send + 'static) {
        *BEFORE_UPDATE_IN_PLACE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    pub fn run_before_update_in_place_lock() {
        let hook = BEFORE_UPDATE_IN_PLACE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(f) = hook {
            f();
        }
    }

    pub fn simplified_is_loaded() -> bool {
        SIMPLIFIED.get().is_some()
    }

    pub fn simplified_is_unloaded() -> bool {
        SIMPLIFIED.is_unloaded()
    }

    pub fn set_last_activity_secs(secs: u64) {
        LAST_ACTIVITY_SECS.store(secs, Ordering::SeqCst);
    }

    pub fn set_last_input_secs(secs: u64) {
        LAST_INPUT_SECS.store(secs, Ordering::SeqCst);
    }

    pub fn last_input_secs() -> u64 {
        LAST_INPUT_SECS.load(Ordering::SeqCst)
    }

    /// How long the core's own composition is: a setter that changes nothing gives the snapshot.
    pub fn core_preedit_len() -> usize {
        let g = lock_wait();
        let Some(e) = g.eng.as_ref().map(EngineBox::as_ptr) else { return usize::MAX };
        let raw = u32::from(g.settings.as_ref().is_some_and(|s| s.english_raw_preedit));
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        // SAFETY: live engine under `SHARED`; `copy_out` frees the output.
        unsafe {
            let _ = core_ffi::shanjie_engine_set_english_raw_preedit(e, raw, &mut o);
            copy_out(e, o).map_or(usize::MAX, |o| o.preedit.len())
        }
    }

    /// A key as `clear_open` sees it, by a thread that holds `SHARED`.
    pub fn input_under(_held: &MutexGuard<'static, Shared>) {
        touch_input();
    }

    /// The live composition as the host knows it, for a before-and-after comparison.
    pub fn view() -> (bool, bool, usize, bool, bool, usize) {
        let g = lock_wait();
        // SAFETY: live engine under `SHARED`.
        let left = g.eng.as_ref().map_or(0, |e| unsafe { core_ffi::kept_probe(e.as_ptr()) }.left_chars);
        (g.composing, g.window, g.preedit_len, g.selected_top, g.pending_eng.is_some(), left)
    }

    pub fn left_known_empty() -> bool {
        lock_wait().left_known_empty
    }

    /// What the live engine and its small model keep of the text, in numbers.
    pub fn kept() -> shanjie_core::engine::KeptProbe {
        let g = lock_wait();
        let e = g.eng.as_ref().map(EngineBox::as_ptr).unwrap_or(ptr::null_mut());
        assert!(!e.is_null(), "an installed engine");
        // SAFETY: live engine under `SHARED`.
        unsafe { core_ffi::kept_probe(e) }
    }

    /// The prediction row ordered by the small model on the live engine, which no shell but macOS's turns on: something is kept across keys then.
    pub fn set_pred_model(on: bool) {
        let g = lock_wait();
        let e = g.eng.as_ref().map(EngineBox::as_ptr).unwrap_or(ptr::null_mut());
        // SAFETY: live engine under `SHARED`.
        assert!(!e.is_null() && unsafe { core_ffi::shanjie_engine_set_pred_model(e, u32::from(on)) } == 0, "set_pred_model");
    }

    pub fn rr_quiet() -> bool {
        rr().is_quiet()
    }

    pub fn pred_quiet() -> bool {
        pred::is_quiet()
    }

    /// Puts a core driven directly into the state of a takeover: the settings `s` for an owner with the DLL `dll`.
    ///
    /// # Safety
    /// `e` is a live engine of the calling thread.
    pub unsafe fn owned_by(e: *mut ShanjieEngine, s: &Settings, dll: OwnerDll) -> bool {
        // SAFETY: caller contract.
        unsafe { apply_owner_settings_raw(e, &core_settings(s, dll)) }
    }

    pub struct Running;
    impl Running {
        pub fn enter() -> Running {
            let n = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
            RUNNING_MAX.fetch_max(n, Ordering::SeqCst);
            drop(GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            Running
        }
    }
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::SeqCst);
            RUNS.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub struct PredRunning;
    impl PredRunning {
        pub fn enter() -> PredRunning {
            PRED_RUNNING.fetch_add(1, Ordering::SeqCst);
            drop(PRED_GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            PredRunning
        }
    }
    impl Drop for PredRunning {
        fn drop(&mut self) {
            PRED_RUNNING.fetch_sub(1, Ordering::SeqCst);
            PRED_RUNS.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn hold() -> MutexGuard<'static, Shared> {
        lock_wait()
    }
    pub fn has_done(me: Owner) -> bool {
        rr().has_done(me)
    }
    /// The scores in the tray of the waiting job and of the finished one; `None` where there is no such job.
    pub fn waiting_and_done_scores() -> [Option<(usize, usize)>; 2] {
        rr().waiting_and_done().map(|j| j.map(super::job_scores))
    }
    pub fn in_flight(me: Owner) -> bool {
        rr().in_flight(me)
    }
    pub fn queued() -> bool {
        rr().has_queued()
    }
    pub fn idle() -> bool {
        rr().is_idle()
    }
    pub fn pred_has_done(me: Owner) -> bool {
        pred::has_done(me)
    }
    pub fn pred_queued() -> bool {
        pred::has_queued()
    }
    pub fn pred_idle() -> bool {
        pred::is_idle()
    }
    pub fn owner() -> Option<Owner> {
        lock_wait().owner
    }
    /// The rights each connection asked the engine with, before the engine narrows them to those of the composition.
    static ASKED: Mutex<Vec<(&'static str, u64, bool)>> = Mutex::new(Vec::new());
    pub(super) fn asked(what: &'static str, me: Owner, auth: super::LearnAuth) {
        let mut asked = ASKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Tests that do not ask do not pile them up; the newest stay for one that does.
        if asked.len() == 1 << 12 {
            asked.drain(..1 << 11);
        }
        asked.push((what, me.conn, auth.write));
    }
    /// What `conn` asked for and whether it may write a learned choice, the oldest first.
    pub fn asked_by(conn: u64) -> Vec<(&'static str, bool)> {
        ASKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().filter(|(_, c, _)| *c == conn).map(|(what, _, write)| (*what, *write)).collect()
    }
    /// Whether clients are welcome (`ready`).
    pub fn set_ready(on: bool) {
        READY.store(on, Ordering::Release);
    }
    /// The address of the installed engine.
    pub fn eng_addr() -> usize {
        lock_wait().eng.as_ref().map_or(0, |e| e.ptr as usize)
    }
    pub fn eng_gen() -> u64 {
        lock_wait().eng_gen
    }
    pub fn has_pending_eng() -> bool {
        lock_wait().pending_eng.is_some()
    }
    pub fn window() -> bool {
        lock_wait().window
    }
    pub fn space_commits_ready() -> bool {
        lock_wait().space_commits_ready
    }
    pub fn current_profile() -> u32 {
        lock_wait().profile
    }
    pub fn rerank_levels_mask() -> u8 {
        lock_wait().rerank_levels_mask
    }
    #[allow(dead_code)]
    pub fn set_test_rerank_levels_mask(mask: u8) {
        let mut g = lock_wait();
        g.rerank_levels_mask = mask & 0x07;
        g.client_config.rerank_levels_mask = g.rerank_levels_mask;
        sync_config_cache(&g);
    }
    pub fn learning_unavailable() -> bool {
        lock_wait().learning_unavailable
    }
    #[allow(dead_code)]
    pub fn learning_status_flags() -> u8 {
        compute_learning_status_flags(&lock_wait())
    }
    /// Whether the engine in use reads what was learned.
    pub fn learning_read() -> bool {
        lock_wait().learning_read
    }

    pub fn ctx_allow_learning() -> bool {
        lock_wait().ctx_allow_learning
    }
    /// Directly flips `shanjie_engine_set_learning` on the live engine under `SHARED` (for F4 `catch_up()` race regression tests).
    pub fn force_set_learning(enabled: bool) {
        let g = lock_wait();
        if let Some(eng) = g.eng.as_ref() {
            // SAFETY: live engine under `SHARED`.
            unsafe {
                let _ = core_ffi::shanjie_engine_set_learning(eng.as_ptr(), u32::from(enabled));
            }
        }
    }
    pub fn set_test_layout_abbr(layout: u8, abbreviation: bool) {
        let mut g = lock_wait();
        g.client_config.layout = layout;
        g.client_config.abbreviation = abbreviation;
        sync_config_cache(&g);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testkit::{check, chr, kind, parse_keys, repo_root, Need, DOWN, ENTER, ESC};

    const EXPECTED_ROWS: &[(char, &[&str])] = &[
        ('，', &["〈", "《", "︿", "︽"]),
        ('。', &["．", "〉", "》", "﹀", "︾", "……", "⋯⋯", "…"]),
        ('：', &["；"]),
        ('「', &["『", "《", "〔", "｛", "〈", "【", "〖"]),
        ('」', &["』", "》", "〕", "｝", "〉", "】", "〗"]),
        ('、', &["＼", "／", "——", "—"]),
        ('『', &["「", "《", "〔", "｛", "〈", "【", "〖"]),
        ('』', &["」", "》", "〕", "｝", "〉", "】", "〗"]),
        ('‘', &["’"]),
        ('“', &["”"]),
        ('～', &["——", "—"]),
        ('【', &["「", "『", "（", "《", "〔", "｛", "〈", "〖"]),
        ('】', &["」", "』", "）", "》", "〕", "｝", "〉", "〗"]),
        ('；', &["："]),
        ('｛', &["（", "「", "『", "【", "《", "〔", "〈"]),
        ('｝', &["）", "」", "』", "】", "》", "〕", "〉"]),
        ('［', &["「", "『", "【", "（", "《", "〔", "｛", "〈"]),
        ('］', &["」", "』", "】", "）", "》", "〕", "｝", "〉"]),
    ];

    fn send_key(e: *mut ShanjieEngine, k: Key) -> CoreOut {
        let mut o: *mut ShanjieOutput = ptr::null_mut();
        // SAFETY: live engine owned by this test; `o` is valid out pointer and freed by `copy_out`.
        let rc = unsafe { core_ffi::shanjie_engine_key(e, ShanjieKey { kind: k.kind, ch: k.ch, modifiers: k.modifiers }, &mut o) };
        // SAFETY: output returned by the core call above.
        let out = unsafe { copy_out(e, o) };
        check(rc == 0, "core accepts key");
        out.need("non-NULL output")
    }

    fn open_candidates(e: *mut ShanjieEngine, seq: &str) -> Vec<String> {
        // SAFETY: live engine owned by this test.
        check(unsafe { reset(e) }, "reset engine");
        for k in parse_keys(seq) {
            let _ = send_key(e, k);
        }
        let o = send_key(e, kind(DOWN));
        check(o.candidate_selected == 0 && !o.candidates.is_empty(), "down opens punctuation candidates");
        o.candidates.into_iter().map(Zeroed::into_inner).collect()
    }

    fn pick_and_commit(e: *mut ShanjieEngine, seq: &str, target: &str) -> String {
        let cands = open_candidates(e, seq);
        let pos = cands.iter().position(|c| c == target).need("target alternative present in candidates");
        let digit = char::from_digit((pos + 1) as u32, 10).need("candidate within single-digit page");
        let picked = send_key(e, chr(digit));
        check(picked.candidate_selected == -1 && *picked.preedit == target, "digit pick updates preedit");
        let committed = send_key(e, kind(ENTER));
        check(committed.preedit.is_empty(), "enter clears preedit");
        committed.commit.into_inner()
    }

    #[test]
    fn windows_punct_table_matches_spec_and_validates() {
        check(WINDOWS_PUNCT_TABLE.len() <= 64 * 1024, "table fits 64 KiB limit");
        let rows = validate_punct_table(WINDOWS_PUNCT_TABLE).need("WINDOWS_PUNCT_TABLE validates");
        check(rows.len() == EXPECTED_ROWS.len(), "table has 18 rows");
        for ((got_mark, got_alts), (want_mark, want_alts)) in rows.iter().zip(EXPECTED_ROWS.iter()) {
            check(got_mark == want_mark, "row mark matches spec");
            check(got_alts.as_slice() == *want_alts, "row alternatives match spec");
        }
        check(EXPECTED_ROWS[1].1.contains(&"\u{2026}\u{2026}"), "period includes …… (U+2026 U+2026)");
        check(EXPECTED_ROWS[1].1.contains(&"\u{22EF}\u{22EF}"), "period includes ⋯⋯ (U+22EF U+22EF)");
        check(EXPECTED_ROWS[1].1.contains(&"\u{2026}"), "period includes … (U+2026)");
        check(EXPECTED_ROWS[5].1.contains(&"\u{2014}\u{2014}"), "enumeration comma includes —— (U+2014 U+2014)");
        check(EXPECTED_ROWS[5].1.contains(&"\u{2014}"), "enumeration comma includes — (U+2014)");
        check(EXPECTED_ROWS[10].1.contains(&"\u{2014}\u{2014}"), "tilde includes —— (U+2014 U+2014)");
        check(EXPECTED_ROWS[10].1.contains(&"\u{2014}"), "tilde includes — (U+2014)");

        check(validate_punct_table("").is_err(), "empty table rejected");
        check(validate_punct_table("ab\tcd\n").is_err(), "multi-char key rejected");
        check(validate_punct_table("，\n").is_err(), "row with no alternatives rejected");
        check(validate_punct_table("，\t\n").is_err(), "empty alternative rejected");
    }

    #[test]
    fn windows_punct_table_applies_to_core_and_serves_candidates() {
        struct RawEngine(*mut shanjie_core::ffi::ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created by `shanjie_engine_new` and is uniquely owned here.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }

        let lexicon = CString::new(repo_root().join("data").join("lexicon").to_str().need("utf8 path")).need("cstring");
        let mut raw: *mut ShanjieEngine = ptr::null_mut();
        // SAFETY: `lexicon` is a valid NUL-terminated path to `data/lexicon`; `raw` is wrapped immediately in `RawEngine`.
        let rc = unsafe { core_ffi::shanjie_engine_new(lexicon.as_ptr(), 0, &mut raw) };
        check(rc == 0 && !raw.is_null(), "lexicon-only engine initializes");
        let eng = RawEngine(raw);
        let e = eng.0;

        // SAFETY: single-threaded exclusive access to `e` in this test.
        let applied = unsafe {
            apply_windows_punctuation_raw(e)
                && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, 1, o))
                && snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, 0, o))
        };
        check(applied, "shanjie_engine_set_punctuation and scheme 0 setup succeed");

        // Scheme 0 (Mac): `S+.` produces `。` with `……`, `⋯⋯`, and `…`; picking `……` commits exact `……`.
        let period_cands = open_candidates(e, "S+.");
        check(period_cands == ["。", "．", "〉", "》", "﹀", "︾", "\u{2026}\u{2026}", "\u{22EF}\u{22EF}", "\u{2026}"], "scheme 0 period candidates");
        check(pick_and_commit(e, "S+.", "\u{2026}\u{2026}") == "\u{2026}\u{2026}", "scheme 0 picking …… commits exact ……");

        // Scheme 0: `\` and `C+\` produce `、`, `S+`` produces `～`; all offer `——` and commit exact `——`.
        for (seq, head) in [("\\", "、"), ("C+\\", "、"), ("S+`", "～")] {
            let cands = open_candidates(e, seq);
            check(cands.first().map(String::as_str) == Some(head), "head matches typed mark");
            check(cands.contains(&"\u{2014}\u{2014}".to_string()), "candidates include ——");
            check(pick_and_commit(e, seq, "\u{2014}\u{2014}") == "\u{2014}\u{2014}", "picking —— commits exact ——");
        }

        // Scheme 0: all existing DEFAULT_PUNCT marks keep their original alternatives intact.
        for (seq, want) in [
            ("S+,", &["，", "〈", "《", "︿", "︽"][..]),
            ("S+;", &["：", "；"][..]),
            ("[", &["「", "『", "《", "〔", "｛", "〈", "【", "〖"][..]),
            ("]", &["」", "』", "》", "〕", "｝", "〉", "】", "〗"][..]),
            ("S+[", &["『", "「", "《", "〔", "｛", "〈", "【", "〖"][..]),
            ("S+]", &["』", "」", "》", "〕", "｝", "〉", "】", "〗"][..]),
            ("'", &["‘", "’"][..]),
            ("S+'", &["“", "”"][..]),
        ] {
            let cands = open_candidates(e, seq);
            check(cands.iter().map(String::as_str).collect::<Vec<_>>() == want, "existing DEFAULT_PUNCT alternatives preserved");
            let _ = send_key(e, kind(ESC));
        }

        // Scheme 1 (Windows MS default): Rule 1m `Ctrl+<symbol>` (6 keys) + `Ctrl+Shift+<symbol>` (5 keys)
        // expand WINDOWS_PUNCT_TABLE on `Down`, reaching all 19 everyday Taiwan marks within page 1;
        // `Ctrl+\` passes through; `Rule 2m` symbols pass through in S0 and list only half-width ASCII in S2.
        // SAFETY: exclusive access to `e`.
        check(unsafe { snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, 1, o)) }, "switch to scheme 1");
        for (seq, target) in [
            ("C+,", "，"),
            ("C+.", "。"),
            ("C+'", "、"),
            ("C+;", "；"),
            ("C+S+;", "："),
            ("C+S+/", "？"),
            ("C+S+1", "！"),
            ("C+[", "【"),
            ("C+]", "】"),
            ("C+[", "「"),
            ("C+]", "」"),
            ("C+[", "『"),
            ("C+]", "』"),
            ("C+[", "（"),
            ("C+]", "）"),
            ("C+S+[", "（"),
            ("C+S+]", "）"),
            ("C+[", "《"),
            ("C+]", "》"),
            ("C+'", "—"),
            ("C+'", "——"),
            ("C+.", "…"),
            ("C+.", "……"),
            ("C+.", "⋯⋯"),
            ("` [", "［"),
            ("` [", "「"),
            ("` ]", "］"),
            ("` ]", "」"),
        ] {
            check(pick_and_commit(e, seq, target) == target, "scheme 1 reaches everyday Taiwan punctuation mark");
        }
        // SAFETY: live engine owned by this test.
        check(unsafe { reset(e) }, "reset engine");
        let cbs = send_key(e, parse_keys("C+\\")[0]);
        check(!cbs.handled && cbs.commit.is_empty(), "scheme 1 Ctrl+\\ passes through");
        for (seq, want) in [("\\", "\\"), ("S+`", "~")] {
            // SAFETY: live engine owned by this test.
            check(unsafe { reset(e) }, "reset engine");
            let s0_out = send_key(e, parse_keys(seq)[0]);
            check(!s0_out.handled && s0_out.commit.is_empty(), "scheme 1 symbol passes through in S0");
            let cands = open_candidates(e, &format!("s u 3 {seq}"));
            check(cands == [want], "scheme 1 half-width Down lists only typed ASCII");
            let _ = send_key(e, kind(ESC));
        }
    }

    #[test]
    fn may_eat_flypy_matches_core_without_lm() {
        use crate::keys::{map_key, may_eat, may_eat_either, passthrough_ascii, Mods};
        use crate::testkit::SPACE;
        use shanjie_win_proto::settings::{HALF_PUNCT_ALL_MASK, HALF_PUNCT_DEFAULT_MASK};

        struct RawEngine(*mut ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created by `shanjie_engine_new` and is uniquely owned here.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }

        let lexicon = CString::new(repo_root().join("data").join("lexicon").to_str().need("utf8 path")).need("cstring");
        let mut raw: *mut ShanjieEngine = ptr::null_mut();
        // SAFETY: `lexicon` points to `data/lexicon`; `raw` is owned by `RawEngine`.
        let rc = unsafe { core_ffi::shanjie_engine_new(lexicon.as_ptr(), 2, &mut raw) };
        check(rc == 0 && !raw.is_null(), "Flypy lexicon-only engine initializes");
        let eng = RawEngine(raw);
        let e = eng.0;

        let mut vks: Vec<u32> = vec![0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x26, 0x27, 0x28, 0x24, 0x23, 0x09, 0x21, 0x22, 0x70, 0xA0, 0x10];
        vks.extend(0x30..=0x39);
        vks.extend(0x41..=0x5A);
        vks.extend(0xBA..=0xC0);
        vks.extend(0xDB..=0xDE);

        let mut configs = Vec::new();
        for scheme in [0u8, 1] {
            for punct_layout in [0u8, 1, 3] {
                for hp_mask in [0u32, HALF_PUNCT_DEFAULT_MASK, HALF_PUNCT_ALL_MASK] {
                    let mut s = Settings::default();
                    s.layout = 2;
                    s.key_scheme = scheme;
                    s.punct_layout = punct_layout;
                    s.half_punct = hp_mask != 0;
                    s.half_punct_mask = hp_mask;
                    configs.push(s);
                }
            }
            for english in [false, true] {
                for abbreviation in [false, true] {
                    let mut s = Settings::default();
                    s.layout = 2;
                    s.key_scheme = scheme;
                    s.english = english;
                    s.abbreviation = abbreviation;
                    configs.push(s);
                }
            }
            if scheme == 0 {
                let mut s = Settings::default();
                s.layout = 2;
                s.key_scheme = 0;
                s.ctrl_punct = true;
                configs.push(s);
            }
            for ctrl_punct_mode in 0..=2 {
                configs.push(Settings { layout: 2, key_scheme: scheme, ctrl_punct_mode: Some(ctrl_punct_mode), ..Settings::default() });
            }
            // The other three key-habit details do nothing here (docs/spec/keys-and-composition.md §4.1.5): the DLL and the core agree with any value.
            for (backtick_key, shift_letter) in [(1, 1), (2, 2), (3, 2)] {
                configs.push(Settings { layout: 2, key_scheme: scheme, shift_punct: 1, backtick_key: Some(backtick_key), shift_letter, ..Settings::default() });
            }
        }

        let prep_empty = |e| {
            // SAFETY: live engine owned by this test.
            check(unsafe { snap(|o| core_ffi::shanjie_engine_set_ascii(e, 0, o)) && reset(e) }, "Flypy reset succeeds");
        };
        let prep_initial = |e| {
            prep_empty(e);
            let _ = send_key(e, chr('n'));
        };
        let prep_comp = |e| {
            prep_empty(e);
            for c in ['n', 'i', 'h', 'k'] {
                let _ = send_key(e, chr(c));
            }
        };
        let prep_moved = |e| {
            prep_comp(e);
            let o = send_key(e, kind(DOWN));
            check(o.candidate_selected == 1 && !o.candidates.is_empty(), "Flypy Down moves selection to 1");
        };
        let prep_en_run = |e| {
            prep_empty(e);
            let _ = send_key(e, shanjie_win_proto::Key { modifiers: 1, ..chr('c') });
        };
        let prep_ascii_comp = |e| {
            prep_comp(e);
            // SAFETY: live engine owned by this test.
            check(unsafe { snap(|o| core_ffi::shanjie_engine_set_ascii(e, 1, o)) }, "Flypy set_ascii(1) succeeds");
        };
        let prep_backtick_leader = |e| {
            prep_empty(e);
            let out = send_key(e, chr('`'));
            check(out.handled && *out.preedit == "`" && out.candidate_selected < 0, "Flypy empty ` opens backtick leader");
        };
        let prep_punct_window = |e| {
            prep_empty(e);
            let _ = send_key(e, chr('`'));
            let out = send_key(e, chr('['));
            check(out.handled && !out.candidates.is_empty() && out.candidate_selected >= 0, "Flypy ` + [ opens punctuation window");
        };

        for s in configs {
            // SAFETY: exclusive access to `e`.
            let applied = unsafe {
                snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, u32::from(s.key_scheme), o))
                    && snap(|o| core_ffi::shanjie_engine_set_ctrl_punct(e, u32::from(s.ctrl_punct_choice()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_symbol_menu(e, u32::from(s.symbol_menu_on()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_backtick_key(e, u32::from(s.backtick_key_code()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_shift_punct(e, u32::from(s.shift_punct), o))
                    && snap(|o| core_ffi::shanjie_engine_set_shift_letter(e, u32::from(s.shift_letter), o))
                    && snap(|o| core_ffi::shanjie_engine_set_punct_layout(e, u32::from(s.punct_layout), o))
                    && snap(|o| core_ffi::shanjie_engine_set_half_punct(e, s.effective_half_punct_mask(), o))
                    && snap(|o| core_ffi::shanjie_engine_set_english(e, u32::from(s.english), o))
                    && snap(|o| core_ffi::shanjie_engine_set_abbreviation(e, u32::from(s.abbreviation), o))
                    && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, 1, o))
            };
            check(applied, "Flypy config setters succeed");
            let cfg = s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE);

            // Concrete empty pass-through & Space/Enter commit checks on Flypy.
            for c in ('1'..='9').chain(['0', '-', '=']) {
                prep_empty(e);
                let k = chr(c);
                let out = send_key(e, k);
                check(!may_eat(&cfg, false, false, false, k) && !out.handled && out.commit.is_empty(), "empty digit/-/= passes through without eating");
            }
            prep_comp(e);
            let space_commit = send_key(e, kind(SPACE));
            check(space_commit.handled && *space_commit.commit == "你好" && space_commit.preedit.is_empty(), "Flypy nihk + Space commits 你好");
            prep_comp(e);
            let enter_commit = send_key(e, kind(ENTER));
            check(enter_commit.handled && *enter_commit.commit == "nihk" && enter_commit.preedit.is_empty(), "Flypy nihk + Enter commits raw nihk");

            let mut states: Vec<(&str, &dyn Fn(*mut ShanjieEngine), bool, bool)> = vec![
                ("empty", &prep_empty, false, false),
                ("initial", &prep_initial, true, true),
                ("composition", &prep_comp, true, true),
                ("window_moved", &prep_moved, true, true),
                ("ascii_comp", &prep_ascii_comp, true, false),
            ];
            if s.english {
                states.push(("en_run", &prep_en_run, true, false));
            }
            if s.key_scheme == 1 || (s.effective_half_punct_mask() & (1 << 21)) == 0 {
                states.push(("backtick_leader", &prep_backtick_leader, true, false));
                states.push(("punct_window", &prep_punct_window, true, true));
            }

            for (name, prepare, composing, window) in states {
                for &vk in &vks {
                    for bits in 0..8u32 {
                        let mods = Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, caps: bits & 4 != 0, ..Mods::default() };
                        let Some(k) = map_key(vk, mods, window) else { continue };
                        prepare(e);
                        let out = send_key(e, k);
                        let core_takes = out.handled || !out.commit.is_empty();
                        let eat = may_eat(&cfg, composing, window, false, k);
                        let what = format!(
                            "flypy scheme {}, cp={}, punct {}, hp {:#x}, en={}, abbr={}, {name}, vk {vk:#x}, mods {bits}",
                            s.key_scheme, s.ctrl_punct, s.punct_layout, cfg.half_punct_mask, s.english, s.abbreviation
                        );
                        check(!core_takes || eat, &format!("{what}: core takes key, may_eat must be true"));
                        if mods.caps {
                            check(!eat && !core_takes, &format!("{what}: CapsLock must never be eaten or taken"));
                        }
                        if !composing && !window {
                            check(!eat || core_takes, &format!("{what}: empty may_eat must not eat key core passes through"));
                            check(may_eat_either(k) || !eat, &format!("{what}: may_eat_either must be true when empty may_eat eats"));
                        } else if eat && !out.handled && out.preedit.is_empty() && out.candidate_selected < 0 && !mods.ctrl && !mods.alt && !mods.win {
                            let is_printable_vk = (0x41..=0x5A).contains(&vk)
                                || (0x30..=0x39).contains(&vk)
                                || matches!(vk, 0x20 | 0xBA | 0xBF | 0xC0 | 0xDB | 0xDC | 0xDD | 0xDE | 0xBB | 0xBD | 0xBC | 0xBE);
                            if is_printable_vk {
                                check(
                                    passthrough_ascii(vk, mods).is_some(),
                                    &format!("{what}: Rule 21 printable ASCII passthrough must map via passthrough_ascii"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// docs/spec/keys-and-composition.md §4.1.5, docs/spec/windows-tip.md §3.6: with nothing composed, `OnTestKeyDown` says yes exactly for the keys the core
    /// takes, under every choice of the key-habit details in the Zhuyin layouts: Shift marks and Ctrl marks over the mark layouts and half-width sets they
    /// read, then the backtick and Shift+letter. Double Pinyin and Hanyu Pinyin are in the two tests around this one.
    #[test]
    fn the_key_habit_details_decide_what_a_dll_takes() {
        use crate::compat_matrix::presses;
        use crate::keys::{map_key, may_eat, may_eat_either, Mods};
        use crate::testkit::Direct;
        use shanjie_win_proto::settings::HALF_PUNCT_ALL_MASK;

        let mut configs = Vec::new();
        for (key_scheme, layout) in [(0u8, 0u8), (0, 1), (1, 0), (1, 1)] {
            let base = Settings { key_scheme, layout, rerank: false, prediction: false, ..Settings::default() };
            for shift_punct in 0..=1 {
                for ctrl_punct_mode in 0..=2 {
                    for punct_layout in [0u8, 1, 3] {
                        for mask in [0, HALF_PUNCT_ALL_MASK] {
                            configs.push(Settings { shift_punct, ctrl_punct_mode: Some(ctrl_punct_mode), punct_layout, half_punct: mask != 0, half_punct_mask: mask, ..base.clone() });
                        }
                    }
                }
            }
            for backtick_key in 0..=3 {
                for shift_letter in 0..=2 {
                    configs.push(Settings { backtick_key: Some(backtick_key), shift_letter, ..base.clone() });
                }
            }
        }
        // With Caps Lock every key passes on with nothing composed, whatever is set (`may_eat_flypy_matches_core_without_lm` and the matrix in `tests.rs`).
        let presses: Vec<_> = presses().into_iter().filter(|p| !p.caps).collect();
        let mut taken = 0;
        for s in &configs {
            let core = Direct::with_settings(s);
            let cfg = s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE);
            for full_width in [false, true] {
                for p in &presses {
                    let mods = Mods { shift: p.shift, ctrl: p.ctrl, ..Mods::default() };
                    let Some(k) = map_key(p.vk, mods, false) else { continue };
                    core.reset();
                    // SAFETY: a live engine of this test.
                    check(unsafe { snap(|o| core_ffi::shanjie_engine_set_full_width(core.0, u32::from(full_width), o)) }, "the full-width state is set");
                    let o = core.key(k);
                    let takes = o.handled || !o.commit.is_empty();
                    taken += usize::from(takes);
                    let what = || {
                        format!(
                            "scheme {} layout {} sp {} cp {} bt {} sl {} punct {} hp {:#x} fw {full_width} vk {:#x} shift {} ctrl {}",
                            s.key_scheme, s.layout, s.shift_punct, s.ctrl_punct_choice(), s.backtick_choice(), s.shift_letter, s.punct_layout, cfg.half_punct_mask, p.vk, p.shift, p.ctrl
                        )
                    };
                    check(may_eat(&cfg, false, false, full_width, k) == takes, &format!("{}: the core takes it: {takes}", what()));
                    check(full_width || !takes || may_eat_either(k), &format!("{}: a key some config takes connects", what()));
                }
            }
        }
        check(taken > 0, "some keys are the core's");
    }

    /// docs/spec/windows-tip.md §3.6, rule 1 of docs/spec/keys-and-composition.md §4.1: with something composed, `OnTestKeyDown` claims a key with Ctrl exactly
    /// when the core takes it. Claimed and then let go, an IMM32 app loses it; let go though the core wants it, a mark is missing. In all layouts and both
    /// key schemes, for every choice of the Ctrl marks, in Chinese and in English inside the composition, half and full width. The chords that the text
    /// service settles the composition for (`keys::edit_chord`) are all among those the core lets go, and the core does not touch its text on them.
    #[test]
    fn ctrl_chords_with_something_composed_match_the_core() {
        use crate::compat_matrix::presses;
        use crate::keys::{edit_chord, map_key, may_eat_in_mode, Mods};
        use crate::testkit::{chr, kind, Direct, DOWN};

        let presses: Vec<_> = presses().into_iter().filter(|p| p.ctrl).collect();
        let on = |layout: u8| {
            let (mut taken, mut passed, mut settled) = (0, 0, 0);
            // An unfinished syllable, a composition and its window.
            let (syllable, composed) = match layout {
                0 => ("s", "su3"),
                1 => ("n", "ne3"),
                _ => ("n", "ni"),
            };
            for key_scheme in 0u8..=1 {
                for ctrl_punct_mode in 0..=2 {
                    let s = Settings { key_scheme, layout, ctrl_punct_mode: Some(ctrl_punct_mode), rerank: false, prediction: false, ..Settings::default() };
                    let core = Direct::with_settings(&s);
                    let cfg = s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE);
                    for (state, typed, open, ascii) in [("syllable", syllable, false, false), ("composition", composed, false, false), ("window", composed, true, false), ("English", composed, false, true)] {
                        // The host sends the composition where the core keeps no English in it.
                        if ascii && !cfg.ascii_on() {
                            continue;
                        }
                        // Only the Microsoft habit has the full-width state, on the Zhuyin layouts.
                        for full_width in [false, true].into_iter().take(if key_scheme == 1 && layout <= 1 { 2 } else { 1 }) {
                            // With Caps Lock every chord passes on, whatever else is set: once is enough.
                            for p in presses.iter().filter(|p| !p.caps || (state == "composition" && ctrl_punct_mode == 0)) {
                                let mods = Mods { shift: p.shift, ctrl: true, caps: p.caps, ..Mods::default() };
                                let Some(k) = map_key(p.vk, mods, open) else { continue };
                                core.reset();
                                // SAFETY: a live engine of this test.
                                check(unsafe { snap(|o| core_ffi::shanjie_engine_set_ascii(core.0, 0, o)) }, "Chinese");
                                // SAFETY: as above.
                                check(unsafe { snap(|o| core_ffi::shanjie_engine_set_full_width(core.0, u32::from(full_width), o)) }, "the full-width state is set");
                                let mut before = Vec::new();
                                for c in typed.chars() {
                                    before = core.key(chr(c)).preedit;
                                }
                                if open {
                                    check(core.key(kind(DOWN)).selected >= 0, "the window opens");
                                }
                                if ascii {
                                    // SAFETY: as above.
                                    check(unsafe { snap(|o| core_ffi::shanjie_engine_set_ascii(core.0, 1, o)) }, "English");
                                    before = core.key(chr('x')).preedit;
                                }
                                check(!before.is_empty(), "something is composed");
                                let o = core.key(k);
                                let takes = o.handled || !o.commit.is_empty();
                                let what = || {
                                    format!(
                                        "layout {layout} scheme {key_scheme} cp {ctrl_punct_mode} fw {full_width} {state} vk {:#x} shift {} caps {}",
                                        p.vk, p.shift, p.caps
                                    )
                                };
                                check(may_eat_in_mode(&cfg, true, open, full_width, ascii, k) == takes, &format!("{}: the core takes it: {takes}", what()));
                                if !takes {
                                    check(o.preedit == before, &format!("{}: let go, and the text is as it was", what()));
                                }
                                if edit_chord(p.vk, mods).is_some() {
                                    settled += 1;
                                    check(!takes, &format!("{}: settled by the text service, so no key of the core's", what()));
                                }
                                taken += usize::from(takes);
                                passed += usize::from(!takes);
                            }
                        }
                    }
                }
            }
            [taken, passed, settled]
        };
        let sums = std::thread::scope(|t| {
            let layouts: Vec<_> = (0u8..=3).map(|layout| t.spawn(move || (layout, on(layout)))).collect();
            layouts.into_iter().map(|h| h.join().unwrap_or_else(|_| exit(1))).collect::<Vec<_>>()
        });
        for (layout, [taken, passed, settled]) in sums {
            println!("layout {layout}: {taken} taken, {passed} let go, {settled} of them settled first");
            check(taken > 50 && passed > 1_000 && settled > 50, "both sides came up");
        }
    }

    /// The settings change the key scheme while a candidate window is open (`apply_settings_in_place`): the core keeps the window to the scheme it was opened
    /// under, so `Ctrl+,` still is a mark there, or still is none, and the text service has to say the same in `OnTestKeyDown` (`keys::window_scheme`). In all
    /// layouts, both ways, upright and flat windows, for every choice of the Ctrl marks, and after more keys in the same window. What the core takes is always
    /// claimed; what it lets go is let go where the answers tell which scheme it goes by (`keys::may_eat_under_window`).
    #[test]
    fn ctrl_chords_follow_the_scheme_the_window_was_opened_under() {
        use crate::keys::{map_key, may_eat_in_mode, may_eat_under_window, window_scheme, Mods, WindowScheme};
        use crate::testkit::{chr, kind, Direct, Snap, DOWN, ESC};

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum When {
            /// With the window open.
            Open,
            /// Before the key that opens it, whose answer came while the settings at hand were the old ones still.
            Unseen,
            /// With the window open, and back again after the keys that follow.
            Twice,
        }
        let out = |s: &Snap, config_gen: u64| Out { config_gen, candidate_selected: s.selected, candidate_vertical: s.vertical, ..empty_out(true) };
        // , . ; ' [ ] \ b, and with Shift 1 / ; \
        let chords = [0xBC, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD, 0xDC, 0x42].map(|vk| (vk, false)).into_iter().chain([0x31, 0xBF, 0xBA, 0xDC].map(|vk| (vk, true)));
        let on = |layout: u8, typed: &str| {
            // How often the scheme of now would have said something else than the core, either way; and claimed for nothing.
            let (mut more, mut less, mut for_nothing) = (0, 0, 0);
            for (from, vertical) in [(0u8, false), (0, true), (1, false), (1, true)] {
                let to = 1 - from;
                for (ctrl_punct_mode, when) in [(0, When::Open), (1, When::Open), (2, When::Open), (0, When::Unseen), (0, When::Twice)] {
                    let s = Settings { key_scheme: from, layout, candidate_vertical: vertical, ctrl_punct_mode: Some(ctrl_punct_mode), rerank: false, prediction: false, ..Settings::default() };
                    let core = Direct::with_settings(&s);
                    let cfg = |key_scheme, config_gen| Settings { key_scheme, ..s.clone() }.to_client_config(config_gen, 0, LEARNING_STATUS_UNAVAILABLE);
                    let (first, second, third) = (cfg(from, 1), cfg(to, 2), cfg(from, 3));
                    // The window as it is, after it was moved in, after typing on (in the pinyin layouts it stays open then), and after it closed.
                    for then in [&[][..], &[kind(DOWN)], &[kind(DOWN), kind(DOWN)], &[chr('n'), chr('i')], &[kind(ESC)]] {
                        for (vk, shift) in chords.clone() {
                            core.reset();
                            let scheme = |n: u8| {
                                // SAFETY: a live engine of this test.
                                check(unsafe { snap(|o| core_ffi::shanjie_engine_set_key_scheme(core.0, u32::from(n), o)) }, "the scheme is set");
                            };
                            scheme(from);
                            let mut latched = None;
                            for k in typed.chars().map(chr) {
                                latched = window_scheme(latched, &out(&core.key(k), 1), Some(first));
                            }
                            if when == When::Unseen {
                                scheme(to);
                            }
                            let mut last = core.key(kind(DOWN));
                            latched = window_scheme(latched, &out(&last, if when == When::Unseen { 2 } else { 1 }), Some(first));
                            let opened = if when == When::Unseen { WindowScheme::Unknown } else { WindowScheme::Known { scheme: from, config_gen: 1 } };
                            check(last.selected >= 0 && latched == Some(opened), "the window is open");
                            scheme(to);
                            for k in then {
                                last = core.key(*k);
                                latched = window_scheme(latched, &out(&last, 2), Some(second));
                            }
                            let mut now = second;
                            if when == When::Twice {
                                scheme(from);
                                now = third;
                            }
                            if last.preedit.is_empty() {
                                continue;
                            }
                            let window = last.selected >= 0;
                            let Some(k) = map_key(vk, Mods { shift, ctrl: true, ..Mods::default() }, false) else { continue };
                            let o = core.key(k);
                            let takes = o.handled || !o.commit.is_empty();
                            let what = format!("layout {layout} scheme {from} to {to} {when:?} vertical {vertical} cp {ctrl_punct_mode} then {} vk {vk:#x} shift {shift}", then.len());
                            let eat = may_eat_under_window(&now, latched, window && last.vertical == 1, true, window, false, false, k);
                            let told = !window || (vertical && layout <= 1 && when != When::Unseen);
                            check(eat == takes || (eat && !told), &format!("{what}: the core takes it: {takes}"));
                            for_nothing += usize::from(eat && !takes);
                            let plain = may_eat_in_mode(&now, true, window, false, false, k);
                            more += usize::from(takes && !plain);
                            less += usize::from(!takes && plain);
                        }
                    }
                }
            }
            [more, less, for_nothing]
        };
        let sums = std::thread::scope(|t| {
            let on = &on;
            let layouts: Vec<_> = [(0u8, "su3cl3"), (1, "ne3hz3"), (2, "nihk"), (3, "nihao")].map(|(layout, typed)| t.spawn(move || (layout, on(layout, typed)))).into_iter().collect();
            layouts.into_iter().map(|h| h.join().unwrap_or_else(|_| exit(1))).collect::<Vec<_>>()
        });
        for (layout, [more, less, for_nothing]) in sums {
            println!("layout {layout}: taken where the scheme of now lets go {more}, let go where it takes {less}, claimed for nothing {for_nothing}");
            check(more > 50 && less > 50, "the window's scheme mattered both ways");
        }
    }

    /// Caps+Shift+letter, which key scheme 1 takes in the Zhuyin layouts, when the scheme changes under an open window. In the symbol menu with nothing composed the
    /// core goes by the settings of now, and so does `may_eat_under_window`, exactly. In a candidate window it goes by the window's; a menu opened inside a
    /// composition looks the same, so there the key is claimed if either takes it. The Ctrl keys of the menu are all claimed, as the core takes them.
    #[test]
    fn caps_shift_letters_follow_the_scheme_of_now_in_the_symbol_menu() {
        use crate::keys::{map_key, may_eat_under_window, window_scheme, Mods};
        use crate::testkit::{chr, kind, Direct, Snap, DOWN};

        let out = |s: &Snap, config_gen: u64| Out { config_gen, candidate_selected: s.selected, candidate_vertical: s.vertical, ..empty_out(true) };
        let caps_shift_b = map_key(0x42, Mods { caps: true, shift: true, ..Mods::default() }, false).need("a key");
        let ctrl_comma = map_key(0xBC, Mods { ctrl: true, ..Mods::default() }, false).need("a key");
        for layout in [0u8, 1] {
            for (from, vertical) in [(0u8, false), (0, true), (1, false), (1, true)] {
                let to = 1 - from;
                let s = Settings { key_scheme: from, layout, candidate_vertical: vertical, symbol_menu: true, rerank: false, prediction: false, ..Settings::default() };
                let core = Direct::with_settings(&s);
                let cfg = |key_scheme, config_gen| Settings { key_scheme, ..s.clone() }.to_client_config(config_gen, 0, LEARNING_STATUS_UNAVAILABLE);
                let composed = if layout == 0 { "su3" } else { "ne3" };
                for menu in [true, false] {
                    for k in [caps_shift_b, ctrl_comma] {
                        let what = format!("layout {layout} scheme {from} to {to} vertical {vertical} menu {menu} modifiers {}", k.modifiers);
                        let scheme = |n: u8| {
                            // SAFETY: a live engine of this test.
                            check(unsafe { snap(|o| core_ffi::shanjie_engine_set_key_scheme(core.0, u32::from(n), o)) }, "the scheme is set");
                        };
                        core.reset();
                        scheme(from);
                        let opened = if menu {
                            core.key(chr('`'))
                        } else {
                            composed.chars().for_each(|c| drop(core.key(chr(c))));
                            core.key(kind(DOWN))
                        };
                        check(opened.selected >= 0 && opened.preedit.is_empty() == menu, &format!("{what}: it is open"));
                        let latched = window_scheme(None, &out(&opened, 1), Some(cfg(from, 1)));
                        scheme(to);
                        let eat = may_eat_under_window(&cfg(to, 2), latched, opened.vertical == 1, !menu, true, false, false, k);
                        let o = core.key(k);
                        let takes = o.handled || !o.commit.is_empty();
                        check(eat == takes || (eat && !menu), &format!("{what}: the core takes it: {takes}"));
                        if k == caps_shift_b {
                            check(takes == (if menu { to } else { from } == 1), &format!("{what}: the core goes by the menu's settings of now, or the window's scheme"));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn may_eat_pinyin_matches_core() {
        use crate::keys::{map_key, may_eat, may_eat_either, passthrough_ascii, Mods};
        use crate::testkit::SPACE;
        use shanjie_win_proto::settings::{HALF_PUNCT_ALL_MASK, HALF_PUNCT_DEFAULT_MASK};

        struct RawEngine(*mut ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created by `shanjie_engine_new` and is uniquely owned here.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }

        let lexicon = CString::new(repo_root().join("data").join("lexicon").to_str().need("utf8 path")).need("cstring");
        let lm = CString::new(repo_root().join("data").join("lm").join("bigram.sjlm").to_str().need("utf8 path")).need("cstring");
        let mut raw: *mut ShanjieEngine = ptr::null_mut();
        // SAFETY: `lexicon` points to `data/lexicon`; `raw` is owned by `RawEngine`.
        let rc = unsafe { core_ffi::shanjie_engine_new(lexicon.as_ptr(), 3, &mut raw) };
        check(rc == 0 && !raw.is_null(), "Pinyin engine initializes");
        let eng = RawEngine(raw);
        let e = eng.0;
        // SAFETY: `lm` points to `data/lm/bigram.sjlm`; `e` is exclusively owned by this test.
        let lm_rc = unsafe { core_ffi::shanjie_engine_load_lm(e, lm.as_ptr()) };
        check(lm_rc == 0, "Pinyin engine loads bigram LM");

        let mut vks: Vec<u32> = vec![0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x26, 0x27, 0x28, 0x24, 0x23, 0x09, 0x21, 0x22, 0x70, 0xA0, 0x10];
        vks.extend(0x30..=0x39);
        vks.extend(0x41..=0x5A);
        vks.extend(0xBA..=0xC0);
        vks.extend(0xDB..=0xDE);

        let mut configs = Vec::new();
        for scheme in [0u8, 1] {
            for punct_layout in [0u8, 1, 3] {
                for hp_mask in [0u32, HALF_PUNCT_DEFAULT_MASK, HALF_PUNCT_ALL_MASK] {
                    let mut s = Settings::default();
                    s.layout = 3;
                    s.key_scheme = scheme;
                    s.punct_layout = punct_layout;
                    s.half_punct = hp_mask != 0;
                    s.half_punct_mask = hp_mask;
                    configs.push(s);
                }
            }
            for english in [false, true] {
                for abbreviation in [false, true] {
                    let mut s = Settings::default();
                    s.layout = 3;
                    s.key_scheme = scheme;
                    s.english = english;
                    s.abbreviation = abbreviation;
                    configs.push(s);
                }
            }
            if scheme == 0 {
                let mut s = Settings::default();
                s.layout = 3;
                s.key_scheme = 0;
                s.ctrl_punct = true;
                configs.push(s);
            }
            for ctrl_punct_mode in 0..=2 {
                configs.push(Settings { layout: 3, key_scheme: scheme, ctrl_punct_mode: Some(ctrl_punct_mode), ..Settings::default() });
            }
            // The other three key-habit details do nothing here (docs/spec/keys-and-composition.md §4.1.5): the DLL and the core agree with any value.
            for (backtick_key, shift_letter) in [(1, 1), (2, 2), (3, 2)] {
                configs.push(Settings { layout: 3, key_scheme: scheme, shift_punct: 1, backtick_key: Some(backtick_key), shift_letter, ..Settings::default() });
            }
        }

        let prep_empty = |e| {
            // SAFETY: live engine owned by this test.
            check(unsafe { reset(e) }, "Pinyin reset succeeds");
        };
        let prep_initial = |e| {
            prep_empty(e);
            let _ = send_key(e, chr('n'));
        };
        let prep_comp = |e| {
            prep_empty(e);
            for c in ['n', 'i', 'h', 'a', 'o'] {
                let _ = send_key(e, chr(c));
            }
        };
        let prep_moved = |e| {
            prep_comp(e);
            let o = send_key(e, kind(DOWN));
            check(o.candidate_selected == 1 && !o.candidates.is_empty(), "Pinyin Down moves selection to 1");
        };
        let prep_backtick_leader = |e| {
            prep_empty(e);
            let out = send_key(e, chr('`'));
            check(out.handled && *out.preedit == "`" && out.candidate_selected < 0, "Pinyin empty ` opens backtick leader");
        };
        let prep_punct_window = |e| {
            prep_empty(e);
            let _ = send_key(e, chr('`'));
            let out = send_key(e, chr('['));
            check(out.handled && !out.candidates.is_empty() && out.candidate_selected >= 0, "Pinyin ` + [ opens punctuation window");
        };

        for s in configs {
            // SAFETY: exclusive access to `e`.
            let applied = unsafe {
                snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, u32::from(s.key_scheme), o))
                    && snap(|o| core_ffi::shanjie_engine_set_ctrl_punct(e, u32::from(s.ctrl_punct_choice()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_symbol_menu(e, u32::from(s.symbol_menu_on()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_backtick_key(e, u32::from(s.backtick_key_code()), o))
                    && snap(|o| core_ffi::shanjie_engine_set_shift_punct(e, u32::from(s.shift_punct), o))
                    && snap(|o| core_ffi::shanjie_engine_set_shift_letter(e, u32::from(s.shift_letter), o))
                    && snap(|o| core_ffi::shanjie_engine_set_punct_layout(e, u32::from(s.punct_layout), o))
                    && snap(|o| core_ffi::shanjie_engine_set_half_punct(e, s.effective_half_punct_mask(), o))
                    && snap(|o| core_ffi::shanjie_engine_set_english(e, u32::from(s.english), o))
                    && snap(|o| core_ffi::shanjie_engine_set_abbreviation(e, u32::from(s.abbreviation), o))
                    && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, 1, o))
            };
            check(applied, "Pinyin config setters succeed");
            let cfg = s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE);

            // Concrete empty pass-through & Space/Enter commit checks on Pinyin.
            for c in ('1'..='9').chain(['0', '-', '=']) {
                prep_empty(e);
                let k = chr(c);
                let out = send_key(e, k);
                check(!may_eat(&cfg, false, false, false, k) && !out.handled && out.commit.is_empty(), "empty digit/-/= passes through without eating");
            }
            prep_comp(e);
            let space_commit = send_key(e, kind(SPACE));
            check(space_commit.handled && *space_commit.commit == "你好" && space_commit.preedit.is_empty(), "Pinyin nihao + Space commits 你好");
            prep_comp(e);
            let enter_commit = send_key(e, kind(ENTER));
            check(enter_commit.handled && *enter_commit.commit == "nihao" && enter_commit.preedit.is_empty(), "Pinyin nihao + Enter commits raw nihao");

            let mut states: Vec<(&str, &dyn Fn(*mut ShanjieEngine), bool, bool)> = vec![
                ("empty", &prep_empty, false, false),
                ("initial", &prep_initial, true, true),
                ("composition", &prep_comp, true, true),
                ("window_moved", &prep_moved, true, true),
            ];
            if s.key_scheme == 1 || (s.effective_half_punct_mask() & (1 << 21)) == 0 {
                states.push(("backtick_leader", &prep_backtick_leader, true, false));
                states.push(("punct_window", &prep_punct_window, true, true));
            }

            for (name, prepare, composing, window) in states {
                for &vk in &vks {
                    for bits in 0..8u32 {
                        let mods = Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, caps: bits & 4 != 0, ..Mods::default() };
                        let Some(k) = map_key(vk, mods, window) else { continue };
                        prepare(e);
                        let out = send_key(e, k);
                        let core_takes = out.handled || !out.commit.is_empty();
                        let eat = may_eat(&cfg, composing, window, false, k);
                        let what = format!(
                            "pinyin scheme {}, cp={}, punct {}, hp {:#x}, en={}, abbr={}, {name}, vk {vk:#x}, mods {bits}",
                            s.key_scheme, s.ctrl_punct, s.punct_layout, cfg.half_punct_mask, s.english, s.abbreviation
                        );
                        check(!core_takes || eat, &format!("{what}: core takes key, may_eat must be true"));
                        if mods.caps {
                            check(!eat && !core_takes, &format!("{what}: CapsLock must never be eaten or taken"));
                        }
                        if !composing && !window {
                            check(!eat || core_takes, &format!("{what}: empty may_eat must not eat key core passes through"));
                            check(may_eat_either(k) || !eat, &format!("{what}: may_eat_either must be true when empty may_eat eats"));
                        } else if eat && !out.handled && out.preedit.is_empty() && out.candidate_selected < 0 && !mods.ctrl && !mods.alt && !mods.win {
                            let is_printable_vk = (0x41..=0x5A).contains(&vk)
                                || (0x30..=0x39).contains(&vk)
                                || matches!(vk, 0x20 | 0xBA | 0xBF | 0xC0 | 0xDB | 0xDC | 0xDD | 0xDE | 0xBB | 0xBD | 0xBC | 0xBE);
                            if is_printable_vk {
                                check(
                                    passthrough_ascii(vk, mods).is_some(),
                                    &format!("{what}: Rule 21 printable ASCII passthrough must map via passthrough_ascii"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// The strings on the way to a Simplified commit are zeroed, one that is thrown away for its length included.
    #[test]
    fn a_conversion_leaves_no_text_behind() {
        let conv = SimplifiedConverter::from_tables("乾隆\t乾隆", "測\t测测测测\n試\t试").ok().need("tables");
        let conv = Some(&conv);
        let _w = crate::freed::Watch::new(&["測試", "测测"]);
        let short = Zeroed::new(utf16_of(&Zeroed::new(["測試", &"a".repeat(200)].concat())));
        let short_utf8 = utf8_of(&short).need("well-formed");
        let sent = Zeroed::new(convert_commit_utf16(std::str::from_utf8(&short_utf8).need("UTF-8"), true, conv));
        check(sent.starts_with(&Zeroed::new(utf16_of("测测测测试"))), "converted");
        let long = Zeroed::new("測試".repeat(MAX_CONVERTED_COMMIT_UTF16 / 4));
        let kept = Zeroed::new(convert_commit_utf16(&long, true, conv));
        check(kept.starts_with(&Zeroed::new(utf16_of("測試"))), "too long: sent as it was");
        drop((short, short_utf8, sent, long, kept));
        check(crate::freed::seen() == 0, "no freed block with text");
    }

    #[test]
    fn simplified_loader_attempts_once_and_never_retries_after_failure() {
        let base = std::env::temp_dir().join(format!("shanjie-loader-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("data").join("opencc")).expect("create temp opencc");
        // Write invalid table so initial load fails.
        std::fs::write(base.join("data").join("opencc").join("TSPhrases.txt"), "bad_no_tab\n").expect("write bad phrases");
        std::fs::write(base.join("data").join("opencc").join("TSCharacters.txt"), "乾\t干\n").expect("write chars");

        let loader = SimplifiedLoader::new();
        loader.init_dir(&base);
        check(!loader.ensure_loaded() && loader.get().is_none(), "corrupted table fails load");

        // Replace with valid tables: OnceLock must NOT retry per commit / subsequent call.
        std::fs::write(base.join("data").join("opencc").join("TSPhrases.txt"), "乾隆\t乾隆\n").expect("write valid phrases");
        check(!loader.ensure_loaded() && loader.get().is_none(), "OnceLock never retries after initial failure");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A client takes no candidate over `CAND_MAX_UTF16`: a longer one is cut between two characters and marked.
    #[test]
    fn a_long_candidate_is_cut_to_what_a_client_takes() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        for text in ["測試".to_owned(), "字".repeat(64), "𠀀".repeat(32)] {
            check(candidate_utf16(&text) == units(&text), "within the limit: as it is");
        }
        check(candidate_utf16(&"字".repeat(65)) == units(&format!("{}…", "字".repeat(63))), "one over: 63 and the mark");
        // The 64th unit is the second half of a pair: the whole character goes.
        check(candidate_utf16(&"𠀀".repeat(33)) == units(&format!("{}…", "𠀀".repeat(31))), "no half of a pair is left");
        check(candidate_utf16(&format!("a{}", "𠀀".repeat(32))) == units(&format!("a{}…", "𠀀".repeat(31))), "a pair that ends at the limit stays whole");
    }

    #[test]
    fn wire_with_converts_commit_only_and_enforces_f3_fallback() {
        let conv = SimplifiedConverter::from_tables("回覆\t回复\n乾隆\t乾隆", "乾\t干\n裡\t里\n劍\t剑")
            .ok()
            .expect("test converter");

        let sample = || CoreOut {
            handled: true,
            commit: "回覆乾隆乾燥".to_owned().into(),
            preedit: "回覆乾隆".to_owned().into(),
            cursor: 4,
            candidate_selected: 0,
            candidate_first: 0,
            candidate_total: 2,
            candidate_vertical: 1,
            candidate_columns: 0,
            english_run_utf16_start: 1,
            english_run_utf16_len: 2,
            active_span_utf16_start: 0,
            active_span_utf16_len: 4,
            unfinished_span_utf16_start: 2,
            unfinished_span_utf16_len: 2,
            candidate_keys: 1,
            user_word_marking: false,
            user_word_result: 0,
            candidates: vec!["回覆".to_owned().into(), "回復".to_owned().into()],
        };

        // Disabled -> commit stays Traditional.
        let off = wire_with(1, false, Some(sample()), false, false, false, Some(&conv));
        check(off.commit == "回覆乾隆乾燥".encode_utf16().collect::<Vec<u16>>(), "disabled leaves commit Traditional");

        // Enabled -> ONLY commit is converted; preedit, candidates, and all UTF-16 spans stay untouched.
        let on = wire_with(1, false, Some(sample()), false, false, true, Some(&conv));
        check(on.commit == "回复乾隆干燥".encode_utf16().collect::<Vec<u16>>(), "enabled converts commit to Simplified");
        check(on.preedit == "回覆乾隆".encode_utf16().collect::<Vec<u16>>(), "preedit stays Traditional");
        check(on.candidates == vec!["回覆".encode_utf16().collect::<Vec<u16>>(), "回復".encode_utf16().collect::<Vec<u16>>()], "candidates stay Traditional");
        check(
            (on.cursor_utf16, on.english_run_utf16_start, on.english_run_utf16_len, on.active_span_utf16_start, on.active_span_utf16_len, on.unfinished_span_utf16_start, on.unfinished_span_utf16_len)
                == (4, 1, 2, 0, 4, 2, 2),
            "UTF-16 span offsets stay untouched",
        );
        check(off.candidate_keys == 1 && on.candidate_keys == 1, "candidate_keys is the core's");
        check(wire_with(1, false, None, false, false, false, None).candidate_keys == 0 && empty_out(true).candidate_keys == 0, "0 without an answer of the core");

        // Missing converter (`None`) -> falls back cleanly to unconverted commit.
        let no_conv = wire_with(1, false, Some(sample()), false, false, true, None);
        check(no_conv.commit == off.commit, "missing converter falls back to Traditional");

        // Oversized converted commit (> 8,192 UTF-16 code units) -> falls back to unconverted commit.
        let expand_conv = SimplifiedConverter::from_tables("乾隆\t乾隆", "乾\t干干干干")
            .ok()
            .expect("expanding converter");
        let big_raw = "乾".repeat(2_049); // 2049 * 4 = 8196 > 8192 UTF-16 code units after conversion
        let big_u16 = convert_commit_utf16(&big_raw, true, Some(&expand_conv));
        check(big_u16 == big_raw.encode_utf16().collect::<Vec<u16>>(), "converted commit > 8192 UTF-16 units falls back to unconverted");

        // `simplified_output` is NOT an in-place core setter and NEVER triggers rebuild, while `affects_anything` sees it.
        let mut a = Settings::default();
        let mut b = Settings::default();
        b.simplified_output = true;
        check(!affects_in_place_setter(&a, &b), "simplified_output is not an in-place core setter");
        check(!affects_rebuild(&a, &b), "simplified_output never triggers rebuild");
        check(affects_anything(&a, &b), "simplified_output change affects host");
        a.simplified_output = true;
        check(!affects_anything(&a, &b), "unchanged simplified_output is a no-op");
    }

    /// docs/spec/keys-and-composition.md §4.1.6: `candidate_keys` goes with numbered cells only. An open window and an entered prediction row have what the core
    /// says, held to the range the wire takes; a row that is only shown, and no candidates at all, have 0 whatever it says.
    #[test]
    fn copy_out_takes_candidate_keys_only_where_a_cell_is_numbered() {
        let core = crate::testkit::Direct::with_settings(&Settings { key_scheme: 0, rerank: false, selection_keys: 1, ..Settings::default() });
        core.set_pred_async(false);
        // The answer to the last key, with `said` in the place of the core's own value.
        let last = |keys: &str, said: Option<u32>| {
            core.reset();
            let mut o: *mut ShanjieOutput = ptr::null_mut();
            for k in parse_keys(keys) {
                // SAFETY: a live engine of this thread; every output is freed once, the last by `copy_out`.
                unsafe {
                    core_ffi::shanjie_output_free(o);
                    o = ptr::null_mut();
                    check(core_ffi::shanjie_engine_key(core.0, ShanjieKey { kind: k.kind, ch: k.ch, modifiers: k.modifiers }, &mut o) == 0 && !o.is_null(), "the core answers");
                }
            }
            // SAFETY: `o` is the live output of the last key on `core.0`.
            unsafe {
                if let Some(said) = said {
                    (*o).candidate_keys = said;
                }
                copy_out(core.0, o)
            }
            .need("a copy")
        };
        for (keys, selected, cells) in [("s u 3 c l 3 down", 0, true), ("s u 3 c l 3 tab", 0, true), ("s u 3 c l 3", -1, true), ("esc", -1, false)] {
            for said in [None, Some(0), Some(1), Some(2), Some(u32::MAX)] {
                let c = last(keys, said);
                check(c.candidate_selected == selected && c.candidates.is_empty() != cells, keys);
                let want = if selected >= 0 { said.unwrap_or(1).min(1) as u8 } else { 0 };
                check(c.candidate_keys == want, &format!("{keys}: {said:?} is sent as {want}"));
                let o = wire_with(1, false, Some(c), false, false, false, None);
                check(o.candidate_keys == want && shanjie_win_proto::out_ok(&o), "and passes the client's check");
            }
        }
    }

    #[test]
    fn shift_enter_prepare_apply_truth_table_and_affects_anything() {
        const KIND_CHAR: u32 = 1;
        const MOD_CONTROL: u32 = 2;
        const MOD_CAPS: u32 = 16;

        for layout in 0u8..=3 {
            for enabled in [false, true] {
                for composing_before in [false, true] {
                    for mods in [0u32, MOD_SHIFT, MOD_SHIFT | MOD_CONTROL, MOD_SHIFT | MOD_CAPS] {
                        for (kind, ch) in [(KIND_ENTER, 0), (KIND_SPACE, 0), (KIND_CHAR, u32::from('a'))] {
                            let input = Key { kind, ch, modifiers: mods };
                            let (core_key, commit_only, pinyin_fallback) =
                                shift_enter_prepare(input, composing_before, layout, enabled);
                            let want_commit_only = enabled && composing_before && kind == KIND_ENTER && mods == MOD_SHIFT;
                            assert_eq!(commit_only, want_commit_only, "layout={layout} enabled={enabled} comp={composing_before} kind={kind} mods={mods}");
                            assert_eq!(pinyin_fallback, want_commit_only && layout == 3, "layout={layout} enabled={enabled} comp={composing_before} kind={kind} mods={mods}");
                            assert_eq!(core_key.kind, input.kind);
                            assert_eq!(core_key.ch, input.ch);
                            // `MOD_SHIFT` stays intact on the first core call so key-scheme-1 `PunctPopup::Window` still cancels.
                            assert_eq!(core_key.modifiers, mods, "layout={layout} enabled={enabled} comp={composing_before} kind={kind} mods={mods}");
                        }
                    }
                }
            }
        }

        let blank_out = || CoreOut {
            handled: false,
            commit: String::new().into(),
            preedit: String::new().into(),
            cursor: 0,
            candidate_selected: -1,
            candidate_first: 0,
            candidate_total: 0,
            candidate_vertical: 0,
            candidate_columns: 0,
            english_run_utf16_start: 0,
            english_run_utf16_len: 0,
            active_span_utf16_start: 0,
            active_span_utf16_len: 0,
            unfinished_span_utf16_start: 0,
            unfinished_span_utf16_len: 0,
            candidate_keys: 0,
            user_word_marking: false,
            user_word_result: 0,
            candidates: Vec::new(),
        };

        // Non-empty commit + commit_only -> handled flips to true.
        let mut o = blank_out();
        o.commit = "測試".to_owned().into();
        shift_enter_apply(&mut o, true);
        assert!(o.handled);

        // Empty commit + commit_only -> handled stays false (preserves MS Zhuyin S1 no-op).
        let mut o_empty = blank_out();
        shift_enter_apply(&mut o_empty, true);
        assert!(!o_empty.handled);

        // commit_only == false -> handled stays false even with non-empty commit.
        let mut o_off = blank_out();
        o_off.commit = "測試".to_owned().into();
        shift_enter_apply(&mut o_off, false);
        assert!(!o_off.handled);

        // Already handled + empty commit (e.g. MS Zhuyin K23 candidate-window close) -> stays true.
        let mut o_already = blank_out();
        o_already.handled = true;
        shift_enter_apply(&mut o_already, true);
        assert!(o_already.handled);

        // `shift_enter_needs_pinyin_fallback`: true only for pure normal-Pinyin no-op (empty commit, unchanged non-empty preedit).
        let mut o_noop = blank_out();
        o_noop.preedit = "你好".to_owned().into();
        assert!(shift_enter_needs_pinyin_fallback(&o_noop, "你好".len()));
        assert!(!shift_enter_needs_pinyin_fallback(&o_noop, "你好［".len()), "popup cancel shrank preedit");
        o_noop.commit = "你好［".to_owned().into();
        assert!(!shift_enter_needs_pinyin_fallback(&o_noop, "你好".len()), "non-empty commit skips fallback");
        let o_cleared = blank_out();
        assert!(!shift_enter_needs_pinyin_fallback(&o_cleared, 0), "empty preedit skips fallback");

        // `shift_enter_commit_only` is NOT an in-place core setter and NEVER triggers rebuild, while `affects_anything` sees it.
        let mut a = Settings::default();
        let mut b = Settings::default();
        b.shift_enter_commit_only = true;
        check(!affects_in_place_setter(&a, &b), "shift_enter_commit_only is not an in-place core setter");
        check(!affects_rebuild(&a, &b), "shift_enter_commit_only never triggers rebuild");
        check(affects_anything(&a, &b), "shift_enter_commit_only change affects host");
        a.shift_enter_commit_only = true;
        check(!affects_anything(&a, &b), "unchanged shift_enter_commit_only is a no-op");
    }

    /// OPENCC-PIN-1 §1.1 (b), (d): while a `SimplifiedPin` is held a trim leaves the converter loaded, also when the trim
    /// lands during a pinned load; two pins keep it until both are released; with none, a trim unloads it.
    #[test]
    fn simplified_pin_keeps_the_converter_through_trims() {
        // `SIMPLIFIED_PIN` is process-wide: hold the lock the installed-engine tests hold, so none of them trims meanwhile.
        let _one = crate::testkit::ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tables = || SimplifiedConverter::from_tables("乾隆\t乾隆", "乾\t干");
        let loader = SimplifiedLoader::new();
        loader.init_dir(Path::new("/unused"));

        let pin = SimplifiedPin::when(true);
        let raced = |_: &Path| {
            assert!(loader.unload_if_loaded().is_none(), "nothing loaded yet");
            tables()
        };
        assert!(loader.ensure_loaded_with(raced), "a pinned load publishes even when a trim lands during it");
        assert!(loader.unload_if_loaded().is_none(), "(b) a trim leaves the converter while pinned");
        assert!(loader.get().is_some());

        let second = SimplifiedPin::when(true);
        drop(pin);
        assert!(loader.unload_if_loaded().is_none(), "(d) one of two pins released: still pinned");
        assert!(loader.get().is_some());
        drop(second);
        assert!(loader.unload_if_loaded().is_some(), "no pin: the trim unloads");
        assert!(loader.is_unloaded());

        assert!(SimplifiedPin::when(false).is_none(), "turning Simplified off takes no pin");
        assert_eq!(SIMPLIFIED_PIN.load(Ordering::SeqCst), 0, "every pin released");
    }

    /// `SEC-3B-04`: missing OpenCC directory transitions `SimplifiedLoader` to single-shot `Failed`,
    /// never resets on `unload_if_loaded()`, and records `record_opencc_load_failed()` only once.
    #[test]
    fn simplified_loader_missing_dir_is_single_shot_failed() {
        let loader = SimplifiedLoader::new();
        loader.init_dir(Path::new("/nonexistent/shanjie-opencc-missing-dir"));

        assert!(loader.is_unloaded());
        assert!(loader.get().is_none());

        assert!(!loader.ensure_loaded(), "missing dir returns false");
        assert!(!loader.is_unloaded(), "state transitioned from Unloaded to Failed");
        assert!(loader.get().is_none());

        // `trim_memory` (`unload_if_loaded`) MUST leave `Failed` untouched.
        assert!(loader.unload_if_loaded().is_none());
        assert!(!loader.is_unloaded(), "Failed state survives unload_if_loaded()");

        // Subsequent `ensure_loaded()` stays `Failed` without retrying disk I/O.
        assert!(!loader.ensure_loaded());
        assert!(!loader.is_unloaded());
        assert!(loader.get().is_none());
    }

    #[test]
    fn flypy_and_pinyin_windows_punct_table_candidates() {
        struct RawEngine(*mut ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created by `shanjie_engine_new` and is uniquely owned here.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }

        let lexicon = CString::new(repo_root().join("data").join("lexicon").to_str().need("utf8 path")).need("cstring");
        for layout in [2u32, 3] {
            let mut raw: *mut ShanjieEngine = ptr::null_mut();
            // SAFETY: `lexicon` points to `data/lexicon`; `raw` is owned by `RawEngine`.
            let rc = unsafe { core_ffi::shanjie_engine_new(lexicon.as_ptr(), layout, &mut raw) };
            check(rc == 0 && !raw.is_null(), "Flypy/Pinyin engine initializes");
            let eng = RawEngine(raw);
            let e = eng.0;
            // SAFETY: exclusive access to `e` in this test.
            let ok = unsafe {
                apply_windows_punctuation_raw(e) && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, 1, o))
            };
            check(ok, "apply_windows_punctuation_raw succeeds on Flypy/Pinyin");

            let open_and_pick = |e, seq: &str, target: &str| {
                // SAFETY: live engine owned by this test.
                check(unsafe { reset(e) }, "reset succeeds");
                let mut last = None;
                for k in parse_keys(seq) {
                    last = Some(send_key(e, k));
                }
                let out = last.need("non-empty key sequence");
                check(out.candidate_selected == 0 && !out.candidates.is_empty(), "backtick leader opens punctuation window");
                let pos = out.candidates.iter().position(|c| **c == target).need("target present in WINDOWS_PUNCT_TABLE row");
                let digit = char::from_digit((pos + 1) as u32, 10).need("target within page 1");
                let committed = send_key(e, chr(digit));
                check(committed.handled && *committed.commit == target && committed.preedit.is_empty(), "digit picks target cleanly");
            };

            // Key scheme 1: backtick leader + WINDOWS_PUNCT_TABLE.
            // SAFETY: exclusive access to `e`.
            check(unsafe { snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, 1, o)) }, "scheme 1 succeeds");
            for (seq, target) in [
                ("` .", "\u{2026}\u{2026}"),
                ("` '", "\u{2014}\u{2014}"),
                ("` S+`", "\u{2014}\u{2014}"),
                ("` [", "「"),
                ("` [", "『"),
                ("` [", "【"),
                ("` [", "《"),
            ] {
                open_and_pick(e, seq, target);
            }

            // Key scheme 0: backtick leader + WINDOWS_PUNCT_TABLE.
            // SAFETY: exclusive access to `e`.
            check(unsafe { snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, 0, o)) }, "scheme 0 succeeds");
            for (seq, target) in [
                ("` .", "\u{2026}\u{2026}"),
                ("` \\", "\u{2014}\u{2014}"),
                ("` [", "「"),
                ("` [", "『"),
                ("` [", "【"),
                ("` [", "《"),
            ] {
                open_and_pick(e, seq, target);
            }
        }
    }

    #[test]
    fn pinyin_shift_enter_commit_only_cancels_punct_popup_and_commits_composition() {
        struct RawEngine(*mut ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: `self.0` was created by `shanjie_engine_new` and is uniquely owned here.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }

        let lexicon = CString::new(repo_root().join("data").join("lexicon").to_str().need("utf8 path")).need("cstring");
        let mut raw: *mut ShanjieEngine = ptr::null_mut();
        // SAFETY: `lexicon` points to `data/lexicon`; `raw` is owned by `RawEngine`.
        let rc = unsafe { core_ffi::shanjie_engine_new(lexicon.as_ptr(), 3, &mut raw) };
        check(rc == 0 && !raw.is_null(), "Pinyin engine initializes");
        let eng = RawEngine(raw);
        let e = eng.0;
        // SAFETY: exclusive access to `e` in this test.
        let ok = unsafe {
            apply_windows_punctuation_raw(e)
                && snap(|o| core_ffi::shanjie_engine_set_candidate_vertical(e, 1, o))
                && snap(|o| core_ffi::shanjie_engine_set_key_scheme(e, 1, o))
        };
        check(ok, "Pinyin scheme 1 setup succeeds");

        let mut last = send_key(e, chr('n'));
        for ch in ['i', 'h', 'a', 'o', '`', '['] {
            last = send_key(e, chr(ch));
        }
        check(last.preedit.ends_with('［') && last.candidate_selected == 0, "Pinyin scheme 1 PunctPopup::Window is open");
        let preedit_len_before = last.preedit.len();

        // Under ShiftEnterCommitOnly, Shift+Enter cancels the scheme-1 punctuation popup without committing.
        let shift_enter = Key { kind: KIND_ENTER, ch: 0, modifiers: MOD_SHIFT };
        let (core_key, commit_only, pinyin_fallback) = shift_enter_prepare(shift_enter, true, 3, true);
        check(commit_only && pinyin_fallback, "Shift+Enter prepares Pinyin fallback");
        let mut after_cancel = send_key(e, core_key);
        if pinyin_fallback && shift_enter_needs_pinyin_fallback(&after_cancel, preedit_len_before) {
            after_cancel = send_key(e, Key { modifiers: 0, ..core_key });
        }
        shift_enter_apply(&mut after_cancel, commit_only);
        check(
            after_cancel.handled && after_cancel.commit.is_empty() && !after_cancel.preedit.is_empty() && !after_cancel.preedit.ends_with('［'),
            "Shift+Enter cancels punctuation window and keeps Pinyin composition",
        );

        // Pressing Shift+Enter again on the normal Pinyin composition (with Chinese candidates open) commits raw letters.
        let comp_len_before = after_cancel.preedit.len();
        let (core_key2, commit_only2, pinyin_fallback2) = shift_enter_prepare(shift_enter, true, 3, true);
        let mut after_commit = send_key(e, core_key2);
        check(
            pinyin_fallback2 && shift_enter_needs_pinyin_fallback(&after_commit, comp_len_before),
            "normal Pinyin Shift+Enter triggers plain Enter fallback",
        );
        after_commit = send_key(e, Key { modifiers: 0, ..core_key2 });
        shift_enter_apply(&mut after_commit, commit_only2);
        check(
            after_commit.handled && *after_commit.commit == "nihao" && after_commit.preedit.is_empty(),
            "normal Pinyin Shift+Enter still commits raw letters under ShiftEnterCommitOnly",
        );
    }

    /// An engine in use with the user's files of a new folder, which `files` writes first. The ordinary one is back when this goes.
    pub(crate) struct WithUserFiles {
        pub dir: PathBuf,
        settings: Settings,
        shared: SharedHandle,
        _one: MutexGuard<'static, ()>,
    }

    impl WithUserFiles {
        pub fn new(name: &str, files: impl FnOnce(&Path)) -> WithUserFiles {
            let one = crate::testkit::ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::testkit::installed();
            crate::testkit::quiet();
            let dir = std::env::temp_dir().join(format!("shanjie-user-files-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            files(&dir);
            let settings = Settings { key_scheme: 0, rerank: false, prediction: false, ..Settings::default() };
            let e = load_with_settings(repo_root(), &settings).need("load engine");
            // SAFETY: `e` is live and not shared with any other thread yet.
            let (shared, user_dir) = unsafe { (share(e).need("share engine"), open_user_files_raw(e, &dir).need("a path the core takes")) };
            install_with_learning(e, &settings, Some(user_dir));
            WithUserFiles { dir, settings, shared, _one: one }
        }

        /// A changed setting that takes a new engine.
        pub fn swap(&mut self) {
            self.settings.pack_it = !self.settings.pack_it;
            let gen = lock_wait().eng_gen;
            self.rebuild(&self.settings);
            check(lock_wait().eng_gen == gen + 1, "the new engine is in use");
        }

        /// A new engine for `settings`: in use at once, or when the open composition ends.
        pub fn rebuild(&self, settings: &Settings) {
            install_rebuilt(rebuild_from_shared(&self.shared, repo_root(), settings).need("rebuild"), settings);
        }

        /// Opens the files again as `swap` does, on the engine that is in use: many times faster.
        pub fn reopen(&self) {
            let g = lock_wait();
            let dir = CString::new(self.dir.to_str().unwrap()).unwrap();
            // SAFETY: the live engine under `SHARED`.
            unsafe { open_user_files(g.eng.as_ref().need("an engine").as_ptr(), &dir) };
        }

        /// Whether learning is open, the state of the words the user added (`ShanjieUserWords::state`), and what the keys of 閱心 give.
        fn now(&self) -> (bool, u32, String) {
            let (learning, state) = {
                let g = lock_wait();
                let mut list = ptr::null_mut();
                // SAFETY: the live engine under `SHARED`; the list is read before it is freed.
                let state = unsafe {
                    check(core_ffi::shanjie_engine_user_words_list(g.eng.as_ref().need("an engine").as_ptr(), 0, 1, &mut list) == 0, "the list is given");
                    let state = (*list).state;
                    core_ffi::shanjie_user_words_free(list);
                    state
                };
                (compute_learning_status_flags(&g) & LEARNING_STATUS_UNAVAILABLE == 0, state)
            };
            let me = Owner { conn: 9401, ctx: 1 };
            let mut preedit = Vec::new();
            for k in parse_keys("m , 4 v u p space") {
                match key(me, k) {
                    Answer::Out(o) => preedit = o.preedit.clone(),
                    _ => crate::testkit::fail("the engine answers"),
                }
            }
            release(me);
            (learning, state, String::from_utf16(&preedit).unwrap())
        }
    }

    impl Drop for WithUserFiles {
        fn drop(&mut self) {
            install(load(repo_root(), 0, true).need("reload the ordinary engine"), 0, true);
            crate::testkit::restore_test_baseline();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const A_WORD: &str = "#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n";

    #[test]
    fn swap_reopens_both_files() {
        let mut e = WithUserFiles::new("swap", |d| std::fs::write(d.join("userwords.tsv"), A_WORD).unwrap());
        check(e.now() == (true, 1, "閱心".into()), "both are open at the start");
        e.swap();
        check(e.now() == (true, 1, "閱心".into()), "both are open on the next engine");
        check(clear_learning(), "learning can be cleared there");
        check(e.now().1 == 1 && e.dir.join("userwords.tsv").is_file(), "which leaves the words the user added");
    }

    /// What is wrong with one file does not keep the other from being used, on this engine and on the next; and the next one tries both again.
    #[test]
    fn a_bad_user_file_does_not_disable_learning() {
        let mut e = WithUserFiles::new("bad-words", |d| std::fs::write(d.join("userwords.tsv"), "#shanjie-userwords v99\n").unwrap());
        for _ in 0..2 {
            let (learning, state, _) = e.now();
            check(learning && state == 2, "learning is open without the other file");
            e.swap();
        }
        std::fs::write(e.dir.join("userwords.tsv"), A_WORD).unwrap();
        e.swap();
        check(e.now() == (true, 1, "閱心".into()), "a file that is good again is used");
    }

    #[test]
    fn a_bad_learning_file_does_not_disable_user_words() {
        let mut e = WithUserFiles::new("bad-learning", |d| {
            std::fs::write(d.join("userwords.tsv"), A_WORD).unwrap();
            // A broken file is moved out of the way, which this keeps from working.
            std::fs::write(d.join("learning.tsv"), "broken\n").unwrap();
            std::fs::create_dir(d.join("learning.tsv.corrupt")).unwrap();
        });
        for _ in 0..2 {
            check(e.now() == (false, 1, "閱心".into()), "the words are used without learning");
            e.swap();
        }
        std::fs::remove_dir(e.dir.join("learning.tsv.corrupt")).unwrap();
        e.swap();
        check(e.now() == (true, 1, "閱心".into()), "learning is open again");
    }

    /// docs/spec/keys-and-composition.md §4.1.5: which of the 19 everyday Taiwan marks key scheme 1 still reaches, typed or behind Down on a typed mark, for every
    /// choice of the three details that type marks. One of the Ctrl keys and the leader is enough for all of them.
    #[test]
    fn everyday_marks_stay_reachable_with_the_ctrl_keys_or_the_leader() {
        use shanjie_core::engine::{Engine, Key, KeyKind, Layout, Output, MOD_CONTROL, MOD_SHIFT};
        const MARKS: &str = "，。、；：？！「」『』（）【】《》—…";
        const KEYS: &str = "`1234567890-=[]\\;',./";
        let lex = std::sync::Arc::new(shanjie_core::Lexicon::parse("ㄋㄧˇ 你 -0.5\n").unwrap());
        let missing = |layout: Layout, shift: u32, ctrl: u32, backtick: u32| -> String {
            let mut found = String::new();
            let one = |o: &Output| o.preedit.clone() + &o.commit;
            for first in [None, Some(Key::ch('`', 0))] {
                for key in KEYS.chars().flat_map(|c| [0, MOD_SHIFT, MOD_CONTROL, MOD_CONTROL | MOD_SHIFT].map(|m| Key::ch(c, m))) {
                    let mut e = Engine::with_lexicon(lex.clone(), layout);
                    e.set_key_scheme(1).unwrap().unwrap();
                    assert!(e.set_punctuation(WINDOWS_PUNCT_TABLE));
                    e.set_candidate_vertical(true).unwrap(); // as on Windows, where Down goes to the next item
                    e.set_shift_punct(shift).unwrap().unwrap();
                    e.set_ctrl_punct_mode(ctrl).unwrap().unwrap();
                    e.set_backtick_key(backtick).unwrap().unwrap();
                    if let Some(f) = first {
                        e.key(f).unwrap();
                    }
                    let typed = one(&e.key(key).unwrap());
                    if typed.chars().count() != 1 || !typed.chars().all(|c| MARKS.contains(c) || "·｛｝［］～".contains(c)) {
                        continue; // a Zhuyin symbol, a half-width mark, a key passed on
                    }
                    found.push_str(&typed);
                    let mut o = e.key(Key::new(KeyKind::Down)).unwrap();
                    for _ in 0..o.total {
                        found.push_str(&o.candidates[o.selected.expect("a window")]);
                        o = e.key(Key::new(KeyKind::Down)).unwrap();
                    }
                }
            }
            MARKS.chars().filter(|&m| !found.contains(m)).collect()
        };
        for (layout, name) in [(Layout::Standard, "standard"), (Layout::Eten, "eten")] {
            for shift in 0..2 {
                for ctrl in 0..3 {
                    for backtick in 0..3 {
                        let want = match (ctrl != 2 || backtick != 1, shift) {
                            (true, _) => "",
                            (false, 1) => "、",
                            _ => MARKS,
                        };
                        let got = missing(layout, shift, ctrl, backtick);
                        assert_eq!(got, want, "{name}: Shift {shift}, Ctrl {ctrl}, backtick {backtick}");
                    }
                }
            }
        }
    }

    #[test]
    fn symbol_menu_in_place_hot_reload_and_s0_may_eat() {
        use crate::keys::{map_key, may_eat, may_eat_either, passthrough_ascii, Mods};

        // 1. Settings classification: `symbol_menu` is in-place only (not rebuild, not ClientConfig).
        let a = Settings::default();
        let mut b = a.clone();
        b.symbol_menu = true;
        check(affects_in_place_setter(&a, &b), "symbol_menu affects in-place setter");
        check(!affects_rebuild(&a, &b), "symbol_menu does not trigger engine rebuild");
        check(!a.affects_client_config(&b), "symbol_menu does not alter ClientConfig (no field of the wire)");

        // 2. Live host in-place hot-reload: does not bump eng_gen, and turning off while S0 symbol menu
        //    is open clears g.composing and g.window (SEC-SM-04).
        let dir = repo_root().join("data").join("lexicon");
        let mut s = Settings::default();
        s.key_scheme = 1;
        s.layout = 0;
        s.symbol_menu = false;
        let _serial = crate::testkit::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut raw_e: *mut ShanjieEngine = ptr::null_mut();
        let c_dir = CString::new(dir.to_str().need("utf8")).need("cstr");
        // SAFETY: `c_dir` points to `data/lexicon`; `raw_e` is wrapped in `EngineBox` and installed under `SHARED`.
        let rc = unsafe { core_ffi::shanjie_engine_new(c_dir.as_ptr(), 0, &mut raw_e) };
        check(rc == 0 && !raw_e.is_null(), "engine_new succeeds");
        // SAFETY: live engine handle exclusively owned here before installing into `SHARED`.
        check(unsafe { apply_active_setters_raw(raw_e, &core_settings(&s, OwnerDll::CURRENT)) }, "initial setters succeed");
        let eng_box = EngineBox { ptr: raw_e, layout: 0, loaded_packs_mask: 0 };
        let prev_state = {
            let mut g = lock_wait();
            let prev = (
                g.eng.take(),
                g.settings.take(),
                g.owner.take(),
                g.composing,
                g.window,
                g.preedit_len,
                g.live_layout,
            );
            g.eng = Some(eng_box);
            g.settings = Some(s.clone());
            g.owner = None;
            g.composing = false;
            g.window = false;
            g.preedit_len = 0;
            g.live_layout = 0;
            g.client_config = s.to_client_config(g.config_gen, g.rerank_levels_mask, 0);
            prev
        };
        let eng_gen_before = {
            let g = lock_wait();
            g.eng_gen
        };
        // Turn symbol_menu on in place -> eng_gen unchanged; pressing ` opens S0 symbol menu (preedit empty, window true).
        s.symbol_menu = true;
        let _ = apply_settings_in_place(&s);
        {
            let g = lock_wait();
            check(g.eng_gen == eng_gen_before, "enabling symbol_menu does not increment eng_gen");
        }
        let open_out = match key(Owner { conn: 1, ctx: 1 }, chr('`')) {
            Answer::Out(o) => o,
            _ => panic!("S0 ` must return Answer::Out"),
        };
        check(shanjie_win_proto::out_ok(&open_out), "S0 ` symbol menu Out must pass wire proto::out_ok");
        check(open_out.handled && open_out.preedit.is_empty() && open_out.candidate_selected == 0, "S0 ` opens symbol menu");
        {
            let g = lock_wait();
            check(g.composing && g.window && g.preedit_len == 0, "host tracks S0 symbol menu as composing=true, window=true, preedit_len=0");
        }
        // Descend into category 3 (`常用符號`) -> Level 2 Out must also pass proto::out_ok.
        let lvl2_out = match key(Owner { conn: 1, ctx: 1 }, chr('3')) {
            Answer::Out(o) => o,
            _ => panic!("S0 category 3 must return Answer::Out"),
        };
        check(shanjie_win_proto::out_ok(&lvl2_out), "S0 level-2 symbol menu Out must pass wire proto::out_ok");
        check(lvl2_out.handled && lvl2_out.preedit.is_empty() && lvl2_out.candidate_selected == 0, "S0 category 3 opens level 2");
        // The same menu by `BacktickKey` 3 (docs/spec/keys-and-composition.md §4.1.5): another setting's change leaves it open, whatever `SymbolMenu` says.
        s.symbol_menu = false;
        s.backtick_key = Some(3);
        s.tone3_sandhi = !s.tone3_sandhi;
        let _ = apply_settings_in_place(&s);
        {
            let g = lock_wait();
            check(g.composing && g.window && g.preedit_len == 0, "the open symbol menu stays tracked");
        }
        // Turn symbol_menu off in place while S0 symbol menu is open -> eng_gen unchanged AND g.composing/g.window cleared (SEC-SM-04)!
        s.symbol_menu = true;
        s.backtick_key = Some(2);
        let _ = apply_settings_in_place(&s);
        {
            let mut g = lock_wait();
            check(g.eng_gen == eng_gen_before, "disabling symbol_menu does not increment eng_gen");
            check(!g.composing && !g.window && g.preedit_len == 0, "SEC-SM-04: disabling symbol_menu clears S0 g.composing and g.window");
            // Restore prior SHARED state for sibling tests.
            g.eng = prev_state.0;
            g.settings = prev_state.1;
            g.owner = prev_state.2;
            g.composing = prev_state.3;
            g.window = prev_state.4;
            g.preedit_len = prev_state.5;
            g.live_layout = prev_state.6;
        }

        // 3. Full `may_eat` vs core parity matrix for `symbol_menu = true` in both empty (S0) and open S0 symbol menu
        //    (`composing = false, window = true`) across scheme 0/1, Standard/ETen, and half/full width (SEC-SM-02).
        struct RawEngine(*mut ShanjieEngine);
        impl Drop for RawEngine {
            fn drop(&mut self) {
                // SAFETY: owned by this test.
                unsafe { core_ffi::shanjie_engine_free(self.0) };
            }
        }
        let mut vks: Vec<u32> = vec![0x20, 0x0D, 0x08, 0x2E, 0x1B, 0x25, 0x26, 0x27, 0x28, 0x24, 0x23, 0x09, 0x21, 0x22, 0x70, 0xA0, 0x10];
        vks.extend(0x30..=0x39);
        vks.extend(0x41..=0x5A);
        vks.extend(0x60..=0x6F);
        vks.extend(0xBA..=0xC0);
        vks.extend(0xDB..=0xDE);

        for layout in [0u8, 1] {
            let mut raw: *mut ShanjieEngine = ptr::null_mut();
            // SAFETY: `c_dir` points to `data/lexicon`.
            let rc = unsafe { core_ffi::shanjie_engine_new(c_dir.as_ptr(), u32::from(layout), &mut raw) };
            check(rc == 0 && !raw.is_null(), "Zhuyin engine initializes");
            let eng = RawEngine(raw);
            let e = eng.0;
            for scheme in [0u8, 1] {
                let mut cfg_s = Settings::default();
                cfg_s.layout = layout;
                cfg_s.key_scheme = scheme;
                cfg_s.symbol_menu = true;
                cfg_s.candidate_vertical = true;
                // SAFETY: exclusive ownership of `e`.
                check(unsafe { apply_active_setters_raw(e, &core_settings(&cfg_s, OwnerDll::CURRENT)) }, "apply_active_setters_raw succeeds");
                let cfg = cfg_s.to_client_config(1, 0, LEARNING_STATUS_UNAVAILABLE);
                for full_width in [false, true] {
                    for (state_name, open_menu, window) in [("empty", false, false), ("s0_symbol_menu", true, true)] {
                        for &vk in &vks {
                            for bits in 0..8u32 {
                                let mods = Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, caps: bits & 4 != 0, ..Mods::default() };
                                let Some(k) = map_key(vk, mods, window) else { continue };
                                // SAFETY: exclusive ownership of `e`.
                                check(unsafe { reset(e) }, "reset succeeds");
                                check(unsafe { snap(|o| core_ffi::shanjie_engine_set_full_width(e, u32::from(full_width), o)) }, "set_full_width succeeds");
                                if open_menu {
                                    let opened = send_key(e, chr('`'));
                                    check(opened.handled && opened.preedit.is_empty() && opened.candidate_selected == 0, "S0 symbol menu opens");
                                }
                                let out = send_key(e, k);
                                let core_takes = out.handled || !out.commit.is_empty();
                                let eat = may_eat(&cfg, false, window, full_width, k);
                                let what = format!("symbol_menu=true scheme={scheme} layout={layout} fw={full_width} {state_name} vk={vk:#x} mods={bits}");
                                check(!core_takes || eat, &format!("{what}: core takes key, may_eat must say true"));
                                let allow_caps_shift_letter = scheme == 1 && window && mods.shift && !mods.ctrl && (0x41..=0x5A).contains(&vk);
                                if mods.caps {
                                    if allow_caps_shift_letter {
                                        check(eat && core_takes, &format!("{what}: SEC-SM-02 scheme 1 S0 symbol menu Caps+Shift+letter must be eaten"));
                                    } else {
                                        check(!eat && !core_takes, &format!("{what}: Rule 1 CapsLock must pass through"));
                                    }
                                }
                                if !window {
                                    check(!eat || core_takes, &format!("{what}: empty may_eat must not eat key core passes through"));
                                    if !full_width {
                                        check(may_eat_either(k) || !eat, &format!("{what}: may_eat_either must match"));
                                    }
                                } else if eat && !out.handled && out.preedit.is_empty() && out.candidate_selected < 0 && !mods.ctrl && !mods.alt && !mods.win {
                                    let is_printable_vk = (0x41..=0x5A).contains(&vk)
                                        || (0x30..=0x39).contains(&vk)
                                        || matches!(vk, 0x20 | 0xBA | 0xBF | 0xC0 | 0xDB | 0xDC | 0xDD | 0xDE | 0xBB | 0xBD | 0xBC | 0xBE);
                                    if is_printable_vk {
                                        check(passthrough_ascii(vk, mods).is_some(), &format!("{what}: Rule 21 passthrough mapped"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4. WIN-PUNCT-KEYPAD-1 (§4(1)): cross-crate chewing-symbols.dat parser parity, insert_symbol_with_auth
        //    owner/activity_seq guard, overflow allow_learning=false zero learning write, pred_owed/drun drain,
        //    and simplified_output=true preservation of punctuation & surrogate-pair emoji.
        {
            let sym_path = dir.join("chewing-symbols.dat");
            let sym_bytes = std::fs::read(&sym_path).expect("read data/lexicon/chewing-symbols.dat");
            let core_menu = shanjie_core::symbols::SymbolMenu::parse(&sym_bytes).expect("core parses chewing-symbols.dat");
            let proto_menu = shanjie_win_proto::symbols::SymbolMenu::parse(&sym_bytes).expect("proto parses chewing-symbols.dat");
            check(core_menu.entries.len() == proto_menu.entries.len(), "core and proto SymbolMenu entry count parity");
            for (c, p) in core_menu.entries.iter().zip(proto_menu.entries.iter()) {
                check(c.name == p.name && c.items == p.items, "core and proto SymbolMenu entry/item 100% parity");
            }
        }
        {
            let install_root = repo_root();
            let conv = SimplifiedConverter::load_from_install_dir(&install_root).ok().expect("load real OpenCC tables");
            for sym in ["，", "。", "「", "」", "⋯", "※", "😀", "👍", "台灣，😀"] {
                let out = wire_with(
                    1,
                    false,
                    Some(CoreOut {
                        handled: true,
                        commit: sym.to_string().into(),
                        preedit: String::new().into(),
                        cursor: 0,
                        candidate_selected: -1,
                        candidate_first: 0,
                        candidate_total: 0,
                        candidate_vertical: 0,
                        candidate_columns: 0,
                        english_run_utf16_start: 0,
                        english_run_utf16_len: 0,
                        active_span_utf16_start: 0,
                        active_span_utf16_len: 0,
                        unfinished_span_utf16_start: 0,
                        unfinished_span_utf16_len: 0,
                        candidate_keys: 0,
                        user_word_marking: false,
                        user_word_result: 0,
                        candidates: vec![],
                    }),
                    false,
                    false,
                    true,
                    Some(&conv),
                );
                let got = String::from_utf16_lossy(&out.commit);
                if sym == "台灣，😀" {
                    check(got == "台湾，😀", "simplified_output converts Han while keeping punctuation & emoji intact");
                } else {
                    check(got == sym, "simplified_output leaves punctuation and surrogate-pair emoji unchanged");
                }
            }
        }
        {
            let lm_path = repo_root().join("data").join("lm").join("bigram.sjlm");
            let c_lm = std::ffi::CString::new(lm_path.to_str().unwrap()).unwrap();
            let mut raw: *mut ShanjieEngine = ptr::null_mut();
            let rc = unsafe { core_ffi::shanjie_engine_new(c_dir.as_ptr(), 0, &mut raw) };
            check(rc == 0 && !raw.is_null(), "insert_symbol host test engine new");
            check(unsafe { core_ffi::shanjie_engine_load_lm(raw, c_lm.as_ptr()) } == 0, "insert_symbol host test load_lm");
            let mut s = Settings::default();
            s.key_scheme = 1;
            s.layout = 0;
            s.english = true;
            s.prediction = true;
            check(unsafe { apply_active_setters_raw(raw, &core_settings(&s, OwnerDll::CURRENT)) }, "apply settings");
            check(unsafe { core_ffi::shanjie_engine_set_pred_async(raw, 1) } == 0, "enable pred_async");

            let learn_dir = std::env::temp_dir().join(format!("shanjie-host-ins-sym-learn-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&learn_dir);
            std::fs::create_dir_all(&learn_dir).unwrap();
            let c_learn = std::ffi::CString::new(learn_dir.to_str().unwrap()).unwrap();
            check(unsafe { core_ffi::shanjie_engine_learning_open(raw, c_learn.as_ptr()) } == 0, "learning_open");

            let prev_state = {
                let mut g = lock_wait();
                let prev = (g.eng.take(), g.settings.clone(), g.owner, g.composing, g.window, g.preedit_len, g.live_layout, g.ctx_allow_learning);
                g.eng = Some(unsafe { EngineBox::from_raw(raw) });
                g.settings = Some(s.clone());
                g.owner = None;
                g.composing = false;
                g.window = false;
                g.preedit_len = 0;
                g.live_layout = 0;
                g.ctx_allow_learning = false;
                prev
            };
            let me = Owner { conn: 77, ctx: 1 };
            let other = Owner { conn: 88, ctx: 2 };
            let auth_no_write = LearnAuth { write: false, read: true };
            let auth_write = LearnAuth { write: true, read: true };
            let comma: Vec<u16> = "，".encode_utf16().collect();
            let emoji: Vec<u16> = "😀".encode_utf16().collect();

            let mut last_ni = None;
            for c in ['s', 'u', '3'] {
                last_ni = Some(key_with_context_and_auth(me, chr(c), ClientPolicy::chat_desktop(), &[], auth_write));
            }
            match last_ni.unwrap() {
                Answer::Out(o) => check(o.pred_pending, "pre-condition: completed syllable has pred_pending == true before insert_symbol"),
                _ => panic!("expected Out for su3"),
            }
            let act_before = activity_seq();
            let non_owner_ans = insert_symbol_with_auth(other, &comma, auth_write);
            let act_after = activity_seq();
            check(act_before == act_after, "non-owner insert_symbol_with_auth must NOT refresh touch_activity()");
            match non_owner_ans {
                Answer::Out(o) => check(o.took_over && o.core_error && !o.handled, "non-owner gets took_over + core_error"),
                _ => panic!("non-owner insert_symbol_with_auth must return Answer::Out"),
            }

            let ans = insert_symbol_with_auth(me, &emoji, auth_write);
            match ans {
                Answer::Out(o) => {
                    check(o.handled && !o.core_error && !o.took_over, "owner insert_symbol succeeds");
                    check(!o.pred_pending, "insert_symbol drains PRED and returns pred_pending == false");
                    check(String::from_utf16_lossy(&o.preedit) == "你😀", "emoji inserted into preedit");
                }
                _ => panic!("owner insert_symbol must return Answer::Out"),
            }
            let p_after = poll(me, 0);
            check(!p_after.pred_pending && matches!(p_after.what, PollResult::Idle), "PRED job is fully drained after insert_symbol");

            let mut last_drun = None;
            for c in ['2', '0', '2', '6'] {
                last_drun = Some(key_with_context_and_auth(me, chr(c), ClientPolicy::chat_desktop(), &[], auth_write));
            }
            match last_drun.unwrap() {
                Answer::Out(o) => check(!o.preedit.is_empty(), "drun 2026 active in preedit before insert_symbol"),
                _ => panic!("expected Out for drun 2026"),
            }
            let ans_drun = insert_symbol_with_auth(me, &comma, auth_write);
            match ans_drun {
                Answer::Out(o) => {
                    check(o.handled && !o.pred_pending, "drun insert_symbol returns pred_pending == false");
                    let pre = String::from_utf16_lossy(&o.preedit);
                    check(pre.contains("2026，"), "drun visible digits kept immediately before comma");
                }
                _ => panic!("drun insert_symbol must return Answer::Out"),
            }

            // Falsifying 3-way monotonic LearnAuth narrowing check on the commit of the 128th unit:
            // teaches a non-top-1 candidate at unit 0 (via `DOWN` + `pick(1)`) so `learn_commit` WILL write
            // `learning.tsv` whenever `self.learning == true`, proving both narrowed `false` paths truly suppress writes.
            let down_key = Key { kind: 10, ch: 0, modifiers: 0 };
            let fill_127_with_taught_pick = |key_auth: LearnAuth| {
                release(me);
                for c in ['s', 'u', '3'] {
                    let _ = key_with_context_and_auth(me, chr(c), ClientPolicy::chat_desktop(), &[], key_auth);
                }
                match key_with_context_and_auth(me, down_key, ClientPolicy::chat_desktop(), &[], key_auth) {
                    Answer::Out(o) => check(o.candidate_selected >= 0 && o.candidates.len() >= 2, "opens candidate window for taught pick"),
                    _ => panic!("expected Out for DOWN"),
                }
                match pick_with_auth(me, 1, auth_write) {
                    Answer::Out(o) => check(!o.core_error, "taught pick_with_auth(1) succeeds"),
                    _ => panic!("expected Out for pick_with_auth"),
                }
                for _ in 0..126 {
                    for c in ['s', 'u', '3'] {
                        let _ = key_with_context_and_auth(me, chr(c), ClientPolicy::chat_desktop(), &[], key_auth);
                    }
                }
            };
            let learn_file = learn_dir.join("learning.tsv");

            // (a) `ctx_allow_learning == true && auth.write == false` -> MUST NOT write learning.tsv.
            fill_127_with_taught_pick(auth_write);
            check(probe::ctx_allow_learning(), "case (a): ctx_allow_learning is true before insert_symbol");
            match insert_symbol_with_auth(me, &comma, auth_no_write) {
                Answer::Out(o) => check(o.handled && !o.commit.is_empty() && !o.pred_pending, "case (a): the 128th unit commits"),
                _ => panic!("case (a): overflow insert_symbol must return Answer::Out"),
            }
            check(std::fs::read(&learn_file).unwrap_or_default().is_empty(), "case (a): auth.write=false overflow writes zero learning data");

            // (b) `ctx_allow_learning == false && auth.write == true` -> MUST NOT write learning.tsv.
            fill_127_with_taught_pick(auth_no_write);
            check(!probe::ctx_allow_learning(), "case (b): ctx_allow_learning stays false on private composition");
            match insert_symbol_with_auth(me, &comma, auth_write) {
                Answer::Out(o) => check(o.handled && !o.commit.is_empty() && !o.pred_pending, "case (b): the 128th unit commits"),
                _ => panic!("case (b): overflow insert_symbol must return Answer::Out"),
            }
            check(std::fs::read(&learn_file).unwrap_or_default().is_empty(), "case (b): ctx_allow_learning=false overflow writes zero learning data");

            // (c) Positive control (`ctx_allow_learning == true && auth.write == true`) -> MUST persist to learning.tsv.
            fill_127_with_taught_pick(auth_write);
            check(probe::ctx_allow_learning(), "case (c): ctx_allow_learning is true for authorized composition");
            match insert_symbol_with_auth(me, &comma, auth_write) {
                Answer::Out(o) => check(o.handled && !o.commit.is_empty() && !o.pred_pending, "case (c): the 128th unit commits"),
                _ => panic!("case (c): overflow insert_symbol must return Answer::Out"),
            }
            let learned_text = std::fs::read_to_string(&learn_file).unwrap_or_default();
            check(!learned_text.is_empty() && learned_text.contains('\t'), "case (c) positive control: authorized overflow persists learning.tsv");

            {
                let mut g = lock_wait();
                let test_eng = g.eng.take();
                g.eng = prev_state.0;
                g.settings = prev_state.1;
                g.owner = prev_state.2;
                g.composing = prev_state.3;
                g.window = prev_state.4;
                g.preedit_len = prev_state.5;
                g.live_layout = prev_state.6;
                g.ctx_allow_learning = prev_state.7;
                drop(g);
                drop(test_eng);
            }
            let _ = std::fs::remove_dir_all(&learn_dir);
        }
    }
}
