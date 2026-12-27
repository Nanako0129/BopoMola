//! Waking the IBus entry when a background job finished (LINUX-WAKE-1, docs/spec/linux.md §2.2): a counter the job threads advance
//! and the loop an engine object's timer thread runs, which asks at once after each advance and otherwise every `limit`.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Counts finished jobs; a waiter sleeps until the count moves.
#[derive(Default)]
pub struct Done {
    n: Mutex<u64>,
    changed: Condvar,
}

impl Done {
    pub const fn new() -> Self {
        Done { n: Mutex::new(0), changed: Condvar::new() }
    }

    // Nothing panics while holding it, and a counter cannot be left half-changed.
    fn lock(&self) -> MutexGuard<'_, u64> {
        self.n.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn bump(&self) {
        *self.lock() += 1;
        self.changed.notify_all();
    }

    pub fn count(&self) -> u64 {
        *self.lock()
    }

    /// Returns as soon as the count is not `seen` (at once when it already moved on), or after `limit`.
    pub fn wait_past(&self, seen: u64, limit: Duration) {
        let g = self.lock();
        drop(self.changed.wait_timeout_while(g, limit, |n| *n == seen).unwrap_or_else(|e| e.into_inner()));
    }
}

/// Calls `ask` now, then after every finished job and at least every `limit`, until it returns false. The count is read before
/// each `ask`: a job that finishes while `ask` runs, or right after it, is asked for at once, never left for the next `limit`.
pub fn drive(done: &Done, limit: Duration, mut ask: impl FnMut() -> bool) {
    loop {
        let seen = done.count();
        if !ask() {
            return;
        }
        done.wait_past(seen, limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    const LONG: Duration = Duration::from_secs(20);
    /// Far below `LONG`: a wait that returns within it did not run to its limit, however slow the machine.
    const SOON: Duration = Duration::from_secs(5);

    #[test]
    fn a_count_that_moved_before_the_wait_returns_at_once() {
        let d = Done::new();
        let seen = d.count();
        d.bump();
        let t = Instant::now();
        d.wait_past(seen, LONG);
        assert!(t.elapsed() < SOON);
    }

    #[test]
    fn nothing_finished_waits_out_the_limit() {
        let d = Done::new();
        let t = Instant::now();
        d.wait_past(d.count(), Duration::from_millis(30));
        assert!(t.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn a_bump_wakes_every_waiter() {
        let d = Arc::new(Done::new());
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let d = Arc::clone(&d);
                std::thread::spawn(move || {
                    let t = Instant::now();
                    d.wait_past(0, LONG);
                    t.elapsed()
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        d.bump();
        for w in waiters {
            assert!(w.join().unwrap() < SOON);
        }
    }

    #[test]
    fn a_job_that_finishes_during_an_ask_is_asked_for_at_once() {
        let d = Done::new();
        let mut asks = 0;
        let t = Instant::now();
        drive(&d, LONG, || {
            asks += 1;
            if asks == 1 {
                d.bump();
            }
            asks < 2
        });
        assert_eq!(asks, 2);
        assert!(t.elapsed() < SOON, "the second ask did not wait for the limit");
    }

    #[test]
    fn without_a_finished_job_it_asks_every_limit_until_told_to_stop() {
        let d = Done::new();
        let mut asks = 0;
        let t = Instant::now();
        drive(&d, Duration::from_millis(20), || {
            asks += 1;
            asks < 4
        });
        assert_eq!(asks, 4);
        assert!(t.elapsed() >= Duration::from_millis(60), "three waits of 20 ms between four asks");
    }
}
