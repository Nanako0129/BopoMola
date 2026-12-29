//! `shanjie-host.exe`, the resident host (docs/spec/windows-tip.md §5): one per user and logon session, the only process that loads
//! the models and holds an engine. The text service DLL in every app is its client over a named pipe. Windows only; on other targets an
//! empty binary. R2: no composition, commit, candidate or key reaches a log, a file, an error or `OutputDebugString`; the only file is
//! the numbers-only timing file (`timing` feature).
//!
//! A windows-subsystem program (no console window when the installer's Run value or setup starts it; it never reads or writes the standard
//! streams). The command line is `--resident` or `--resident --logon` (`startup`).
#![cfg_attr(not(test), windows_subsystem = "windows")]

// The engine, its rerank bookkeeping and the connection wrapper have no Windows code (but one thread priority): built into the test binary on every
// platform, so the rerank tests run against the real core wherever the models are (`rerank_tests`). Outside the tests the binary is empty off Windows.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod bell;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod conn;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod diag;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod engine;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod guard;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod pred;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod profile;
#[cfg_attr(not(windows), allow(dead_code))]
mod rerank;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod simplified;
// The pipe I/O, the token checks and the timing file are the text service's own modules, shared by path (one copy of each).
#[cfg(windows)]
mod learn_lock;
#[cfg(windows)]
#[path = "../../tip/src/pipeio.rs"]
mod pipeio;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod settings_reg;
#[cfg(windows)]
mod shuangpin_io;
#[cfg_attr(not(windows), allow(dead_code))]
mod startup;
#[cfg(any(windows, test))]
#[allow(dead_code)]
#[path = "../../tip/src/timing.rs"]
mod timing;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../tip/src/token.rs"]
mod token;
#[cfg_attr(not(windows), allow(dead_code))]
mod update_sched;

// The text service's key predicate, built into the test binary only: `may_eat_flypy_matches_core_without_lm`, `may_eat_pinyin_matches_core` (all platforms), and `window_keys_match_the_core` (Windows) check it against the real core.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../tip/src/keys.rs"]
mod keys;

// Released DLLs in front of today's core (WIN-PROTO-COMPAT §6.1).
#[cfg(test)]
mod compat_keys_tests;
#[cfg(test)]
mod compat_matrix;
#[cfg(test)]
mod compat_tests;
#[cfg(test)]
mod conn_tests;
#[cfg(test)]
mod core_watch;
#[cfg(test)]
#[path = "../../proto/src/freed.rs"]
mod freed;
#[cfg(test)]
#[path = "../../proto/src/frozen/mod.rs"]
mod frozen;
#[cfg(test)]
mod marking_tests;
#[cfg(test)]
mod old_dll_tests;

#[cfg(all(windows, test))]
mod r2_tests;
#[cfg(test)]
mod rerank_tests;
#[cfg(test)]
mod state_fuzz_tests;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod user_words_tests;
#[cfg(all(windows, test))]
mod tests;

/// Marker exports for the build's CI check (`dumpbin /exports`), exported by `build.rs`; not `shanjie_`-prefixed. Present exactly when the feature is on.
#[cfg(all(windows, feature = "release-ids"))]
#[no_mangle]
pub extern "C" fn SjMarkReleaseIds() {}

#[cfg(all(windows, feature = "timing"))]
#[no_mangle]
pub extern "C" fn SjMarkTiming() {}

#[cfg(windows)]
fn main() {
    // `args_os`: a word that is not Unicode must not end the process either.
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    server::run(startup::parse_args(&args))
}

#[cfg(not(windows))]
fn main() {}
