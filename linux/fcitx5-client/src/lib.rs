//! `bopomola-fcitx5-client` (LINUX-C5 §2.2 item 1; docs/spec/linux.md §7): the socket client of the fcitx5 addon, as a static
//! library with a C ABI (`ffi`, `include/bopomola_client.h`). The client state machine is the Windows text service's, shared
//! by path like `linux/engine` shares the host's: `client` (`ConnState`, `ClientPort`, `key_attempt_conn`,
//! `reap_pending_key_conn`, `poll_conn`), `poll` (`Late`, `Poller`), `timing` (event numbers), `shift_tap`; the key table and
//! the privacy gate are the IBus entry's (`linux/engine/src/keys.rs`, `privacy.rs`). Only the socket `ClientPort` (`addon`) and
//! the system calls (`sys`) are written here. Empty on non-Unix targets.
//! ponytail: #[path] sharing like linux/engine; extract a shared crate when a third user appears.

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/client.rs"]
mod client;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/poll.rs"]
mod poll;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/timing.rs"]
mod timing;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../../windows/tip/src/shift_tap.rs"]
mod shift_tap;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../engine/src/keys.rs"]
mod keys;
#[cfg(unix)]
#[path = "../../engine/src/marking.rs"]
mod marking;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../engine/src/privacy.rs"]
mod privacy;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../../engine/src/cjk_spacing.rs"]
mod cjk_spacing;
/// The one constant of the Windows candidate window that the shared `client` reads.
#[cfg(unix)]
mod cand {
    pub(crate) const MAX_VISIBLE_ROWS: usize = 9;
}

#[cfg(unix)]
pub mod addon;
#[cfg(unix)]
pub mod ffi;
#[cfg(unix)]
pub mod sys;

/// Tests only: what is left in freed memory (`windows/proto`), for the tests of the shared `client`.
#[cfg(all(unix, test))]
#[allow(dead_code)]
#[path = "../../../windows/proto/src/freed.rs"]
mod freed;
