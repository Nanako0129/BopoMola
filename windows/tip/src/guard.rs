//! The COM boundary wrapper (docs/spec/windows-tip.md §3.9). Every COM method body, every `Dll*` export, every
//! `IClassFactory` method and `DoEditSession` runs inside it: a silent panic hook installed on first entry (`DllMain` does nothing, so it
//! cannot be installed there), `catch_unwind`, and a bare failure code. Failures are `Error::from_hresult`, never an error with a message
//! (which would hang an `IErrorInfo` on the thread or hand text to a debugger).
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Once;
use windows::Win32::Foundation::E_FAIL;
use windows_core::{Error, Result};

/// Same idea as `quiet_panics` in core/src/ffi.rs: the payload of a panic may hold typed text (R2), so nothing is printed.
fn install_hook() {
    // A test says why it failed. That nothing is printed is checked in processes of its own (`r2_tests`), which have the hook.
    #[cfg(test)]
    if !crate::r2_tests::in_child() {
        return;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::panic::set_hook(Box::new(|_| {})));
}

/// No message, no `IErrorInfo`.
pub fn fail() -> Error {
    Error::from_hresult(E_FAIL)
}

/// Runs `f`; on a panic runs `cleanup` (itself guarded) and returns `fail`.
pub fn run<T>(fail: T, f: impl FnOnce() -> T, cleanup: impl FnOnce()) -> T {
    install_hook();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            let _ = catch_unwind(AssertUnwindSafe(cleanup));
            fail
        }
    }
}

/// The default wrapper: after a caught panic the host is told to reset this connection's state (discard) and the connection closes.
pub fn com<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    com_with(f, || {})
}

/// `com` plus the instance's own cleanup (it drops the composition object it holds).
pub fn com_with<T>(f: impl FnOnce() -> Result<T>, cleanup: impl FnOnce()) -> Result<T> {
    com_run(f, || {
        crate::client::reset_after_panic();
        cleanup();
    })
}

/// Like `com_with`, except `cleanup` decides whether `client::reset_after_panic()` runs.
/// Used by `TextService_Impl` so unactivated / secure-mode instances never touch `client::LINK` TLS
/// on a caught panic even if another thread already latched process-global `client::attempted()`.
pub fn com_run<T>(f: impl FnOnce() -> Result<T>, cleanup: impl FnOnce()) -> Result<T> {
    run(Err(fail()), f, cleanup)
}
