//! The supervisor's pure rules (LINUX-C2S §2.4 item 2; docs/spec/linux.md §2.1): which environment variables reach the
//! worker, and when an abnormal exit is restarted. Tested on every platform; the process side is `supervisor` (Linux).

use std::time::{Duration, Instant};

/// Backoff before the 1st, 2nd, 3rd and 4th restart within the window.
pub const BACKOFF: [Duration; 4] = [Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];
/// The 5th abnormal exit within this window is not restarted; a worker that ran this long resets the count.
pub const WINDOW: Duration = Duration::from_secs(60);

/// Whether the worker gets this variable: `IBUS_ADDRESS`, `HOME`, `LANG`, `XDG_*`, `LC_*`;
/// `BOPOMOLA_DATA`, `BOPOMOLA_TEST_LOAD_DELAY_MS`, and `BOPOMOLA_TEST_BUF_TTL_MS` in a development build only.
/// Everything else (`LD_*`, `PATH`, `RUST_LOG`, ...) is cleared.
pub fn passes_env(name: &[u8], dev: bool) -> bool {
    matches!(name, b"IBUS_ADDRESS" | b"HOME" | b"LANG")
        || (name.starts_with(b"XDG_") && name.len() > 4)
        || (name.starts_with(b"LC_") && name.len() > 3)
        || (dev && matches!(name, b"BOPOMOLA_DATA" | b"BOPOMOLA_TEST_LOAD_DELAY_MS" | b"BOPOMOLA_TEST_BUF_TTL_MS"))
}

/// The IBus address the supervisor hands to the worker (LINUX-C2S §2.4 item 2, as revised after probe P1: ibus-daemon does not
/// set `IBUS_ADDRESS` for the `<exec>` it starts). `env`: `IBUS_ADDRESS`, used when set and non-empty; otherwise `ibus_output`
/// runs `/usr/bin/ibus address` (absolute path, no `PATH` lookup) and its trimmed stdout must start with `unix:`. `None`: no
/// address (the supervisor exits with a fixed code).
pub fn resolve_ibus_address(env: Option<std::ffi::OsString>, ibus_output: impl FnOnce() -> Option<Vec<u8>>) -> Option<String> {
    if let Some(a) = env.and_then(|a| a.into_string().ok()).filter(|a| !a.is_empty()) {
        return Some(a);
    }
    let out = String::from_utf8(ibus_output()?).ok()?;
    let a = out.trim();
    (a.starts_with("unix:") && !a.contains('\n')).then(|| a.to_string())
}

/// Abnormal exits within the window.
#[derive(Default)]
pub struct Restarts {
    exits: Vec<Instant>,
}

impl Restarts {
    /// The worker that started at `started` exited abnormally at `now`: the delay before the next one, or `None` to give up
    /// (the 5th abnormal exit within [`WINDOW`]).
    pub fn abnormal_exit(&mut self, started: Instant, now: Instant) -> Option<Duration> {
        if now.saturating_duration_since(started) >= WINDOW {
            // It ran stably for the whole window: backoff and count start over.
            self.exits.clear();
        }
        self.exits.retain(|t| now.saturating_duration_since(*t) < WINDOW);
        self.exits.push(now);
        BACKOFF.get(self.exits.len() - 1).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_allow_list() {
        for n in ["IBUS_ADDRESS", "HOME", "LANG", "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "LC_ALL", "LC_CTYPE"] {
            assert!(passes_env(n.as_bytes(), false), "{n}");
        }
        for n in [
            "LD_PRELOAD", "LD_LIBRARY_PATH", "PATH", "RUST_LOG", "RUST_BACKTRACE",
            "XDG_", "LC_", "BOPOMOLA_DATA", "BOPOMOLA_TEST_LOAD_DELAY_MS", "BOPOMOLA_TEST_BUF_TTL_MS",
            "DISPLAY", "home", "LANGUAGE",
        ] {
            assert!(!passes_env(n.as_bytes(), false), "{n}");
        }
        assert!(passes_env(b"BOPOMOLA_DATA", true));
        assert!(passes_env(b"BOPOMOLA_TEST_LOAD_DELAY_MS", true));
        assert!(!passes_env(b"BOPOMOLA_TEST_LOAD_DELAY_MS", false));
        assert!(passes_env(b"BOPOMOLA_TEST_BUF_TTL_MS", true));
        assert!(!passes_env(b"BOPOMOLA_TEST_BUF_TTL_MS", false));
        assert!(!passes_env(b"LD_PRELOAD", true));
    }

    #[test]
    fn ibus_address_resolution() {
        let never = || -> Option<Vec<u8>> { panic!("ibus must not run when IBUS_ADDRESS is set") };
        assert_eq!(resolve_ibus_address(Some("unix:path=/x".into()), never).as_deref(), Some("unix:path=/x"));
        let run = |out: &'static [u8]| move || Some(out.to_vec());
        assert_eq!(resolve_ibus_address(None, run(b"unix:abstract=/tmp/a,guid=1\n")).as_deref(), Some("unix:abstract=/tmp/a,guid=1"));
        assert_eq!(resolve_ibus_address(Some("".into()), run(b"  unix:path=/y  \n")).as_deref(), Some("unix:path=/y"));
        assert_eq!(resolve_ibus_address(None, run(b"(null)\n")), None);
        assert_eq!(resolve_ibus_address(None, run(b"")), None);
        assert_eq!(resolve_ibus_address(None, run(b"tcp:host=x")), None);
        assert_eq!(resolve_ibus_address(None, run(b"unix:path=/a\nunix:path=/b")), None);
        assert_eq!(resolve_ibus_address(None, run(b"unix:\xFF")), None);
        assert_eq!(resolve_ibus_address(None, || None), None);
    }

    #[test]
    fn four_restarts_then_give_up_within_the_window() {
        let t0 = Instant::now();
        let mut r = Restarts::default();
        let s = |n: u64| t0 + Duration::from_secs(n);
        assert_eq!(r.abnormal_exit(s(0), s(1)), Some(BACKOFF[0]));
        assert_eq!(r.abnormal_exit(s(2), s(3)), Some(BACKOFF[1]));
        assert_eq!(r.abnormal_exit(s(4), s(5)), Some(BACKOFF[2]));
        assert_eq!(r.abnormal_exit(s(7), s(8)), Some(BACKOFF[3]));
        assert_eq!(r.abnormal_exit(s(12), s(13)), None, "5th within 60 s");
    }

    #[test]
    fn a_stable_minute_resets() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut r = Restarts::default();
        for i in 0..4 {
            assert!(r.abnormal_exit(s(i * 2), s(i * 2 + 1)).is_some());
        }
        assert_eq!(r.abnormal_exit(s(10), s(70)), Some(BACKOFF[0]), "ran 60 s: count and backoff start over");
    }

    #[test]
    fn exits_spread_over_more_than_a_minute_keep_restarting() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut r = Restarts::default();
        // Each worker lives 20 s: never stable for 60 s, but never 5 exits within 60 s either.
        let mut start = 0;
        for _ in 0..10 {
            let end = start + 20;
            assert!(r.abnormal_exit(s(start), s(end)).is_some());
            start = end + 1;
        }
    }
}
