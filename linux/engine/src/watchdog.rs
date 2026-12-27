//! The worker's watchdog (LINUX-C2S §2.4 item 2, "stuck"): every D-Bus method holds a [`Busy`] while it runs; a thread checks
//! once a second and aborts the process when one has been running longer than [`LIMIT`] (no core dump: the process is not
//! dumpable and `RLIMIT_CORE` is 0). The supervisor then restarts the worker. Without it, a stuck call (for example a learning
//! write on a network file system) would hold every input context until D-Bus timed out.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

pub const LIMIT: Duration = Duration::from_secs(5);

static NEXT: AtomicU64 = AtomicU64::new(0);
static INFLIGHT: Mutex<BTreeMap<u64, Instant>> = Mutex::new(BTreeMap::new());

/// One running D-Bus method; dropping it (return, or the future being dropped) ends it.
pub struct Busy(u64);

impl Busy {
    pub fn enter() -> Busy {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        INFLIGHT.lock().unwrap_or_else(PoisonError::into_inner).insert(id, Instant::now());
        Busy(id)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        INFLIGHT.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
    }
}

/// Whether a method has been running longer than `limit` at `now`.
pub fn stuck(now: Instant, limit: Duration) -> bool {
    INFLIGHT.lock().unwrap_or_else(PoisonError::into_inner).values().any(|t| now.saturating_duration_since(*t) > limit)
}

/// Starts the checking thread.
pub fn spawn() {
    let _ = std::thread::Builder::new().spawn(|| loop {
        std::thread::sleep(Duration::from_secs(1));
        if stuck(Instant::now(), LIMIT) {
            crate::say!("bopomola-engine: a D-Bus call is stuck; aborting so the supervisor restarts the engine");
            std::process::abort();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_call_counts_until_it_ends() {
        let b = Busy::enter();
        let later = Instant::now() + Duration::from_secs(10);
        assert!(stuck(later, LIMIT));
        assert!(!stuck(Instant::now(), LIMIT));
        drop(b);
        assert!(!stuck(later, LIMIT));
    }
}
