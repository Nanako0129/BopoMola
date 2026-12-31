//! The core's C ABI as `engine` calls it in the tests: the same functions, with two things around those that see typed text or learn.
//!
//! - What the core frees is not the host's to zero (docs/spec/windows-tip.md §5.5 item 9), so `freed` does not search it.
//! - `learning()` tells with which learning rights each call that can write a learned choice ran.
use crate::freed;
pub use shanjie_core::ffi::*;
use shanjie_core::ffi as core_ffi;
use std::collections::HashMap;
use std::os::raw::c_char;
use std::sync::{Mutex, PoisonError};

macro_rules! watched {
    ($($name:ident($($a:ident: $t:ty),*) $(-> $r:ty)?;)*) => {$(
        /// # Safety
        /// As the core's.
        pub unsafe fn $name($($a: $t),*) $(-> $r)? {
            let _p = freed::pause();
            // SAFETY: caller contract.
            unsafe { core_ffi::$name($($a),*) }
        }
    )*};
}

watched! {
    shanjie_engine_reset(e: *mut ShanjieEngine, mode: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_full_width(e: *mut ShanjieEngine, on: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_left_context(e: *mut ShanjieEngine, utf8: *const c_char) -> i32;
    shanjie_engine_set_profile(e: *mut ShanjieEngine, profile: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_symbol_menu(e: *mut ShanjieEngine, on: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_candidate_vertical(e: *mut ShanjieEngine, on: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_vertical_expand(e: *mut ShanjieEngine, on: i32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_set_full_width_keys(e: *mut ShanjieEngine, on: u32, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_engine_rerank_take(e: *mut ShanjieEngine, j: *mut *mut ShanjieRerankJob) -> i32;
    shanjie_engine_rerank_apply(e: *mut ShanjieEngine, j: *mut ShanjieRerankJob, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_rerank_free(j: *mut ShanjieRerankJob);
    shanjie_engine_pred_take(e: *mut ShanjieEngine, j: *mut *mut ShanjiePredJob) -> i32;
    shanjie_engine_pred_apply(e: *mut ShanjieEngine, j: *mut ShanjiePredJob, o: *mut *mut ShanjieOutput) -> i32;
    shanjie_pred_free(j: *mut ShanjiePredJob);
    shanjie_output_free(o: *mut ShanjieOutput);
    shanjie_engine_user_words_list(e: *mut ShanjieEngine, offset: u32, limit: u32, o: *mut *mut ShanjieUserWords) -> i32;
    shanjie_user_words_free(p: *mut ShanjieUserWords);
    shanjie_engine_user_word_remove(e: *mut ShanjieEngine, reading: *const c_char, word: *const c_char) -> i32;
    shanjie_engine_user_words_discard(e: *mut ShanjieEngine, version: u64, what: u32) -> i32;
    shanjie_engine_user_words_clear(e: *mut ShanjieEngine) -> i32;
    shanjie_engine_user_words_import(e: *mut ShanjieEngine, data: *const u8, len: usize, format: u32, col_order: u32, dry_run: u32, o: *mut *mut ShanjieUserWordsImportResult) -> i32;
    shanjie_user_words_import_free(p: *mut ShanjieUserWordsImportResult);
    shanjie_engine_inspect_reading(e: *const ShanjieEngine, query: *const u8, query_len: usize, left: *const u8, left_len: usize, o: *mut *mut ShanjieInspectResult) -> i32;
    shanjie_inspect_free(p: *mut ShanjieInspectResult);
}

/// One call that can write a learned choice, with the rights its engine had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Call {
    pub what: &'static str,
    pub write: bool,
    pub read: bool,
}

/// Write and read of every engine, by its address; the core starts with both on.
static RIGHTS: Mutex<Option<HashMap<usize, (bool, bool)>>> = Mutex::new(None);
/// The calls, each with the address of its engine.
static CALLS: Mutex<Vec<(usize, Call)>> = Mutex::new(Vec::new());

fn rights(e: *mut ShanjieEngine, set: impl FnOnce(&mut (bool, bool))) -> (bool, bool) {
    let mut g = RIGHTS.lock().unwrap_or_else(PoisonError::into_inner);
    let r = g.get_or_insert_default().entry(e as usize).or_insert((true, true));
    set(r);
    *r
}

/// The calls on the installed engine since the last time, the oldest first, for a test that holds `ONE_AT_A_TIME`. Others run beside it on engines of
/// their own.
pub fn learning() -> Vec<Call> {
    let installed = crate::engine::probe::eng_addr();
    let calls = std::mem::take(&mut *CALLS.lock().unwrap_or_else(PoisonError::into_inner));
    calls.into_iter().filter(|(e, _)| *e == installed).map(|(_, c)| c).collect()
}

fn note(what: &'static str, e: *mut ShanjieEngine) {
    let (write, read) = rights(e, |_| {});
    let mut calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
    // Tests that do not ask do not pile them up; the newest stay for one that does.
    if calls.len() == 1 << 16 {
        calls.drain(..1 << 15);
    }
    calls.push((e as usize, Call { what, write, read }));
}

/// # Safety
/// As the core's.
pub unsafe fn shanjie_engine_set_learning(e: *mut ShanjieEngine, on: u32) -> i32 {
    let _p = freed::pause();
    // SAFETY: caller contract.
    let rc = unsafe { core_ffi::shanjie_engine_set_learning(e, on) };
    if rc == 0 {
        rights(e, |r| r.0 = on == 1);
    }
    rc
}

/// # Safety
/// As the core's.
pub unsafe fn shanjie_engine_set_learning_read(e: *mut ShanjieEngine, on: u32) -> i32 {
    let _p = freed::pause();
    // SAFETY: caller contract.
    let rc = unsafe { core_ffi::shanjie_engine_set_learning_read(e, on) };
    if rc == 0 {
        rights(e, |r| r.1 = on == 1);
    }
    rc
}

macro_rules! learning {
    ($($what:literal $name:ident(e $(, $a:ident: $t:ty)*);)*) => {$(
        /// # Safety
        /// As the core's.
        pub unsafe fn $name(e: *mut ShanjieEngine $(, $a: $t)*) -> i32 {
            note($what, e);
            let _p = freed::pause();
            // SAFETY: caller contract.
            unsafe { core_ffi::$name(e $(, $a)*) }
        }
    )*};
}

learning! {
    "key" shanjie_engine_key(e, k: ShanjieKey, o: *mut *mut ShanjieOutput);
    "pick" shanjie_engine_pick(e, index: u32, o: *mut *mut ShanjieOutput);
    "page" shanjie_engine_page(e, delta: i32, o: *mut *mut ShanjieOutput);
    "ascii" shanjie_engine_set_ascii(e, on: u32, o: *mut *mut ShanjieOutput);
    "symbol" shanjie_engine_insert_symbol(e, utf8: *const u8, len: usize, o: *mut *mut ShanjieOutput);
    "clear" shanjie_engine_learning_clear(e);
}
