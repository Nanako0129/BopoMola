//! Settings hot reload, the file side (LINUX-C2S §2.3 item 3; docs/spec/linux.md §4.1): one background thread stats the file
//! every second with `fstatat(AT_SYMLINK_NOFOLLOW)` (`symlink_metadata`). A change of (device, inode, size, mtime ns, ctime ns)
//! is read only when the next poll sees the same values again (worst case about 2 s), so a file an editor is still writing is
//! not read; a vanished file returns the defaults only after two polls too. Applying is the caller's (the engine side's
//! `Reloader`, which mirrors the Windows host's).

use crate::config;
use shanjie_win_proto::settings::Settings;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const POLL: Duration = Duration::from_secs(1);

/// What identifies one version of the file (the shared reader's, `bopomola_settings_file::Stamp`).
pub use bopomola_settings_file::Stamp;

/// What a poll asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Nothing,
    /// Read the file and apply it if it reads and its descriptor still has this stamp.
    Read(Stamp),
    /// The file is gone: apply the defaults.
    Defaults,
}

/// The two-poll debounce. `applied` is the version the settings came from (`None`: no file).
pub struct Poller {
    applied: Option<Stamp>,
    pending: Option<Option<Stamp>>,
}

impl Poller {
    pub fn new(applied: Option<Stamp>) -> Poller {
        Poller { applied, pending: None }
    }

    pub fn observe(&mut self, now: Option<Stamp>) -> Step {
        if now == self.applied {
            self.pending = None;
            return Step::Nothing;
        }
        if self.pending != Some(now) {
            self.pending = Some(now);
            return Step::Nothing;
        }
        // Same new value on two polls in a row. `pending` stays: a read that fails the stamp check retries next poll.
        match now {
            Some(s) => Step::Read(s),
            None => Step::Defaults,
        }
    }

    /// The path could not be stat'ed for a reason other than `NotFound`: keep the current settings and forget any pending
    /// change or vanish, so a later one needs two fresh polls.
    pub fn unknown(&mut self) {
        self.pending = None;
    }

    /// The version `now` was dealt with: applied, or refused (a refused file keeps the current settings until it changes).
    pub fn done(&mut self, now: Option<Stamp>) {
        self.applied = now;
        self.pending = None;
    }
}

/// One poll's work: `Some((settings, extras))` to apply.
pub fn poll_once(path: &Path, poller: &mut Poller) -> Option<(Settings, config::LinuxExtras)> {
    poll_text(path, poller).map(|text| config::parse_all(&text))
}

/// The text of the settings to apply (empty: the defaults). The stamp check around the read lives here so it is tested with the poller.
fn poll_text(path: &Path, poller: &mut Poller) -> Option<String> {
    let Ok(now) = Stamp::at(path) else {
        poller.unknown();
        return None;
    };
    match poller.observe(now) {
        Step::Nothing => None,
        Step::Defaults => {
            poller.done(None);
            Some(String::new())
        }
        Step::Read(s) => match config::read_hardened(path) {
            // The descriptor's stamp differs from the two polls: the file changed in between; read again next poll.
            Ok((_, read)) if read != s => None,
            Ok((text, _)) => {
                poller.done(Some(s));
                Some(text)
            }
            // Nothing wrong with the file itself (being saved, no free descriptor, an I/O error): not dealt with, read again next poll.
            Err(config::Refused::Changed | config::Refused::Temporary) => None,
            // Refused (symlink, too large, not text, not ours): keep the current settings until the file changes.
            Err(config::Refused::Unreadable) if Stamp::at(path).ok().flatten() != Some(s) => None,
            Err(_) => {
                poller.done(Some(s));
                None
            }
        },
    }
}

/// The watcher loop, forever: polls `path` every [`POLL`] and hands each settings snapshot to read to `apply`.
pub fn watch(path: &Path, initial: Option<Stamp>, mut apply: impl FnMut(Settings, config::LinuxExtras)) -> ! {
    let mut poller = Poller::new(initial);
    loop {
        std::thread::sleep(POLL);
        if let Some((s, extras)) = poll_once(path, &mut poller) {
            apply(s, extras);
        }
    }
}

struct WriteSlot<V, M> {
    pending: Option<(V, M)>,
    in_flight: Option<V>,
    #[cfg(test)]
    closed: bool,
}

/// Non-blocking latest-value coalescing channel from D-Bus handlers to the settings reloader thread (`SEC-01`).
pub struct WriteChannel<V, M> {
    inner: Arc<(Mutex<WriteSlot<V, M>>, Condvar)>,
}

impl<V, M> Clone for WriteChannel<V, M> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<V, M> WriteChannel<V, M> {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(WriteSlot {
                    pending: None,
                    in_flight: None,
                    #[cfg(test)]
                    closed: false,
                }),
                Condvar::new(),
            )),
        }
    }

    /// Enqueues the latest request without blocking on disk I/O (O(1) latest-value coalescing) and wakes the reloader.
    pub fn enqueue(&self, req: (V, M)) {
        let (lock, cv) = &*self.inner;
        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.pending = Some(req);
        }
        cv.notify_one();
    }

    #[cfg(test)]
    fn close(&self) {
        let (lock, cv) = &*self.inner;
        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.closed = true;
        }
        cv.notify_one();
    }
}

impl<M> WriteChannel<bool, M> {
    /// Atomically computes the next toggled boolean target against any queued `pending` or active `in_flight` write
    /// (falling back to `live()` only when idle) so rapid hotkey double-toggles never drop or snap back (`SEC-01`).
    pub fn enqueue_toggle(&self, live: impl FnOnce() -> bool, meta: M) -> bool {
        let (lock, cv) = &*self.inner;
        let next = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let base = g.pending.as_ref().map(|(v, _)| *v).or(g.in_flight).unwrap_or_else(live);
            let next = !base;
            g.pending = Some((next, meta));
            next
        };
        cv.notify_one();
        next
    }
}

impl<V, M> Default for WriteChannel<V, M> {
    fn default() -> Self {
        Self::new()
    }
}

/// Wakeable settings watcher (`SEC-01`, `SEC-03`): sleeps until monotonic `next_poll` or an enqueued write request.
/// Write wakeups run `write_fn` -> `config::read_hardened` -> `config::parse_all` -> `poller.done(Some(read_stamp))` -> `apply`,
/// never advancing `poller` on write/read errors and never accelerating or starving the [`POLL`] cadence for external edits.
/// `write_fn` also gets the text of the settings in use, for a file whose content is refused by then (`write_keeping`).
/// `notify` always runs after handling a write request so callers converge to the actual persisted state.
pub fn watch_with_writes<V: Copy, M, E>(
    path: &Path,
    initial: Option<Stamp>,
    channel: WriteChannel<V, M>,
    mut write_fn: impl FnMut(V, &str) -> Result<(), E>,
    mut apply: impl FnMut(Settings, config::LinuxExtras),
    mut notify: impl FnMut(M),
) -> ! {
    watch_with_writes_inner(path, initial, POLL, &channel, &mut write_fn, &mut apply, &mut notify);
    unreachable!("watch_with_writes_inner only returns when channel is closed in tests")
}

fn watch_with_writes_inner<V: Copy, M, E>(
    path: &Path,
    initial: Option<Stamp>,
    poll_interval: Duration,
    channel: &WriteChannel<V, M>,
    write_fn: &mut impl FnMut(V, &str) -> Result<(), E>,
    apply: &mut impl FnMut(Settings, config::LinuxExtras),
    notify: &mut impl FnMut(M),
) {
    let mut poller = Poller::new(initial);
    // Another file than the one the settings came from is not in use yet: a poll reads it.
    let mut in_use = match config::read_hardened(path) {
        Ok((text, stamp)) if Some(stamp) == initial => text,
        _ => String::new(),
    };
    let mut next_poll = Instant::now() + poll_interval;
    let (lock, cv) = &*channel.inner;
    loop {
        let req = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some((desired, meta)) = g.pending.take() {
                    g.in_flight = Some(desired);
                    break Some((desired, meta));
                }
                #[cfg(test)]
                if g.closed {
                    return;
                }
                let wait = next_poll.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    break None;
                }
                let (ng, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                g = ng;
            }
        };

        if let Some((desired, meta)) = req {
            if write_fn(desired, &in_use).is_ok() {
                if let Ok((text, read_stamp)) = config::read_hardened(path) {
                    let (parsed, extras) = config::parse_all(&text);
                    poller.done(Some(read_stamp));
                    in_use = text;
                    apply(parsed, extras);
                }
            }
            {
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                g.in_flight = None;
            }
            notify(meta);
        }

        if Instant::now() >= next_poll {
            if let Some(text) = poll_text(path, &mut poller) {
                let (s, extras) = config::parse_all(&text);
                in_use = text;
                apply(s, extras);
            }
            next_poll = Instant::now() + poll_interval;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(n: u64) -> Option<Stamp> {
        Some(Stamp { dev: 1, ino: 2, size: n, mtime_ns: 0, ctime_ns: 0 })
    }

    #[test]
    fn a_change_is_read_on_the_second_poll_only() {
        let mut p = Poller::new(st(1));
        assert_eq!(p.observe(st(1)), Step::Nothing);
        assert_eq!(p.observe(st(2)), Step::Nothing);
        assert_eq!(p.observe(st(3)), Step::Nothing, "still being written");
        assert_eq!(p.observe(st(3)), Step::Read(st(3).unwrap()));
        // Not marked done (descriptor mismatch): asks again on the next poll.
        assert_eq!(p.observe(st(3)), Step::Read(st(3).unwrap()));
        p.done(st(3));
        assert_eq!(p.observe(st(3)), Step::Nothing);
    }

    #[test]
    fn a_vanished_file_needs_two_polls() {
        let mut p = Poller::new(st(1));
        assert_eq!(p.observe(None), Step::Nothing);
        assert_eq!(p.observe(st(1)), Step::Nothing, "back before the second poll: nothing happened");
        assert_eq!(p.observe(None), Step::Nothing);
        assert_eq!(p.observe(None), Step::Defaults);
        p.done(None);
        assert_eq!(p.observe(None), Step::Nothing);
    }

    #[test]
    fn a_stat_error_is_not_a_vanish() {
        let mut p = Poller::new(st(1));
        p.unknown();
        p.unknown();
        assert_eq!(p.observe(st(1)), Step::Nothing, "two errors change nothing");
        assert_eq!(p.observe(None), Step::Nothing);
        p.unknown();
        assert_eq!(p.observe(None), Step::Nothing, "an error in between restarts the two-poll count");
        assert_eq!(p.observe(None), Step::Defaults);
    }

    #[test]
    fn poll_once_keeps_settings_when_the_folder_cannot_be_searched() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("bopomola-reload-eacces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        let f = d.join("settings.conf");
        std::fs::write(&f, "KeyScheme=1\n").unwrap();
        let mut p = Poller::new(Stamp::at(&f).unwrap());
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o000)).unwrap();
        let denied = Stamp::at(&f).is_err();
        let polls = [poll_once(&f, &mut p).is_none(), poll_once(&f, &mut p).is_none(), poll_once(&f, &mut p).is_none()];
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        if denied {
            // ponytail: skipped when run as root (search permission is not enforced, the stat succeeds).
            assert_eq!(polls, [true; 3], "EACCES must not return the defaults");
        }
        std::fs::remove_file(&f).unwrap();
        assert!(poll_once(&f, &mut p).is_none(), "NotFound: first poll");
        assert_eq!(poll_once(&f, &mut p).map(|(s, _)| s.key_scheme), Some(crate::config::parse("").key_scheme), "NotFound twice: defaults");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn poll_once_reads_debounces_and_refuses() {
        let d = std::env::temp_dir().join(format!("bopomola-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        let f = d.join("settings.conf");
        let mut p = Poller::new(None);
        assert!(poll_once(&f, &mut p).is_none());
        std::fs::write(&f, "KeyScheme=1\n").unwrap();
        assert!(poll_once(&f, &mut p).is_none(), "first poll after the change");
        assert_eq!(poll_once(&f, &mut p).map(|(s, _)| s.key_scheme), Some(1));
        assert!(poll_once(&f, &mut p).is_none(), "unchanged");
        // Refused content keeps the current settings (no snapshot), and is not re-read every poll.
        std::fs::write(&f, b"KeyScheme=0\n\0").unwrap();
        assert!(poll_once(&f, &mut p).is_none());
        assert!(poll_once(&f, &mut p).is_none());
        assert!(poll_once(&f, &mut p).is_none());
        // Gone: defaults after two polls.
        std::fs::remove_file(&f).unwrap();
        assert!(poll_once(&f, &mut p).is_none());
        assert_eq!(poll_once(&f, &mut p).map(|(s, _)| s.key_scheme), Some(crate::config::parse("").key_scheme));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn poll_once_delivers_shift_enter_only_change_and_not_found_reset() {
        let d = tmp_dir("shift-enter-only");
        let f = d.join("settings.conf");
        let mut p = Poller::new(None);
        let default_settings = crate::config::parse("");
        // Write only ShiftEnterCommitOnly=1 (default_settings has shift_enter_commit_only=false).
        std::fs::write(&f, "ShiftEnterCommitOnly=1\n").unwrap();
        assert!(poll_once(&f, &mut p).is_none(), "first poll debounced");
        let got = poll_once(&f, &mut p).expect("second poll delivers snapshot");
        assert!(got.0 == shanjie_win_proto::settings::Settings { shift_enter_commit_only: true, ..default_settings.clone() });
        assert_eq!(got.1, config::LinuxExtras { shift_enter_commit_only: true });
        assert!(poll_once(&f, &mut p).is_none(), "unchanged");
        // Remove file: two NotFound polls reset ShiftEnterCommitOnly to false.
        std::fs::remove_file(&f).unwrap();
        assert!(poll_once(&f, &mut p).is_none(), "first NotFound debounced");
        let reset = poll_once(&f, &mut p).expect("second NotFound delivers defaults");
        assert!(reset.0 == default_settings);
        assert_eq!(reset.1, config::LinuxExtras { shift_enter_commit_only: false });
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("bopomola-reload-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        d
    }

    #[test]
    fn write_channel_enqueue_is_nonblocking_and_coalesces_under_slow_writer() {
        use std::sync::mpsc;

        let d = tmp_dir("coalesce");
        let f = d.join("settings.conf");
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let applied = Arc::new(Mutex::new(Vec::new()));
        let notified = Arc::new(Mutex::new(Vec::new()));
        let written_w = Arc::clone(&written);
        let applied_w = Arc::clone(&applied);
        let notified_w = Arc::clone(&notified);
        let f_w = f.clone();

        let h = std::thread::spawn(move || {
            let mut first = true;
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_secs(60),
                &ch_w,
                &mut |val: bool, _: &str| -> Result<(), ()> {
                    written_w.lock().unwrap().push(val);
                    if first {
                        first = false;
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    }
                    std::fs::write(&f_w, format!("SimplifiedOutput={}\n", u32::from(val))).map_err(|_| ())
                },
                &mut |s, _| applied_w.lock().unwrap().push(s.simplified_output),
                &mut |meta| {
                    notified_w.lock().unwrap().push(meta);
                    let _ = done_tx.send(meta);
                },
            );
        });

        // (a) Enqueue first request and wait until writer is blocked inside write_fn.
        ch.enqueue((true, 1));
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("writer entered");

        // (a) & (b) Multiple toggles while writer is blocked must return immediately (<1 ms in steady state) and coalesce to latest.
        let t0 = Instant::now();
        ch.enqueue((false, 2));
        ch.enqueue((true, 3));
        ch.enqueue((false, 4));
        let enqueue_elapsed = t0.elapsed();
        assert!(enqueue_elapsed < Duration::from_millis(50), "enqueue blocked: {enqueue_elapsed:?}");

        release_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 4);
        ch.close();
        h.join().unwrap();

        assert_eq!(*written.lock().unwrap(), vec![true, false], "intermediate toggles 2 & 3 coalesced");
        assert_eq!(*applied.lock().unwrap(), vec![true, false]);
        assert_eq!(*notified.lock().unwrap(), vec![1, 4]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_write_over_a_refused_file_gets_the_settings_in_use() {
        use std::sync::mpsc;

        let d = tmp_dir("in-use");
        let f = d.join("settings.conf");
        std::fs::write(&f, "KeyScheme=0\n").unwrap();
        for (loaded, polled) in [(true, false), (false, false), (true, true)] {
            std::fs::write(&f, "KeyScheme=0\n").unwrap();
            let initial = if loaded { Stamp::at(&f).unwrap() } else { None };
            let ch: WriteChannel<bool, ()> = WriteChannel::new();
            let (ch_w, f_w) = (ch.clone(), f.clone());
            let (given_tx, given_rx) = mpsc::channel();
            let (applied_tx, applied_rx) = mpsc::channel();
            let poll = if polled { Duration::from_millis(20) } else { Duration::from_secs(60) };
            let h = std::thread::spawn(move || {
                watch_with_writes_inner(
                    &f_w,
                    initial,
                    poll,
                    &ch_w,
                    &mut |_: bool, in_use: &str| -> Result<(), ()> {
                        given_tx.send(in_use.to_owned()).unwrap();
                        Err(())
                    },
                    &mut |s, _| {
                        let _ = applied_tx.send(s.key_scheme);
                    },
                    &mut |()| {},
                );
            });
            let ask = |v| {
                ch.enqueue((v, ()));
                given_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            };
            let mut want = if loaded { "KeyScheme=0\n" } else { "" };
            assert_eq!(ask(true), want, "loaded {loaded}: what the engine started with");
            if polled {
                want = "KeyScheme=1\nRerank=0\n";
                std::fs::write(d.join("next"), want).unwrap();
                std::fs::rename(d.join("next"), &f).unwrap();
                assert_eq!(applied_rx.recv_timeout(Duration::from_secs(5)), Ok(1));
            }
            std::fs::write(&f, b"KeyScheme=2\n\0").unwrap();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(ask(false), want, "loaded {loaded} polled {polled}: the refused file changes nothing");
            ch.close();
            h.join().unwrap();
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_a_write_leaves_is_in_use_for_the_next() {
        use std::sync::mpsc;

        let d = tmp_dir("own-write");
        let f = d.join("settings.conf");
        let ch: WriteChannel<bool, ()> = WriteChannel::new();
        let (ch_w, f_w) = (ch.clone(), f.clone());
        let (given_tx, given_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_secs(60),
                &ch_w,
                &mut |_: bool, in_use: &str| {
                    given_tx.send(in_use.to_owned()).unwrap();
                    std::fs::write(&f_w, "SimplifiedOutput=1\n")
                },
                &mut |_, _| {},
                &mut |()| done_tx.send(()).unwrap(),
            );
        });
        for want in ["", "SimplifiedOutput=1\n"] {
            ch.enqueue((true, ()));
            assert_eq!(given_rx.recv_timeout(Duration::from_secs(5)).unwrap(), want);
            done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            std::fs::write(&f, b"\xFF").unwrap();
        }
        ch.close();
        h.join().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn write_readback_detects_concurrent_external_edit_via_two_poll_debounce() {
        use std::sync::mpsc;

        let d = tmp_dir("extedit");
        let f = d.join("settings.conf");
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let (notified_tx, notified_rx) = mpsc::channel();
        let (ext_tx, ext_rx) = mpsc::channel();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let applied_w = Arc::clone(&applied);
        let f_w = f.clone();

        let h = std::thread::spawn(move || {
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_millis(40),
                &ch_w,
                &mut |val: bool, _: &str| -> Result<(), ()> {
                    let tmp = f_w.with_extension("tmp");
                    std::fs::write(&tmp, format!("SimplifiedOutput={}\n", u32::from(val))).map_err(|_| ())?;
                    std::fs::rename(&tmp, &f_w).map_err(|_| ())
                },
                &mut |s, _| {
                    applied_w.lock().unwrap().push((s.simplified_output, s.key_scheme, s.punct_layout, s.shift_toggle));
                    if s.key_scheme == 1 {
                        let _ = ext_tx.send(());
                    }
                },
                &mut |meta| {
                    let _ = notified_tx.send(meta);
                },
            );
        });

        ch.enqueue((true, 1));
        assert_eq!(notified_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);

        // Concurrent external edit immediately after write+read_hardened: must still be detected after 2 polls.
        let tmp = f.with_extension("ext");
        std::fs::write(&tmp, "SimplifiedOutput=1\nKeyScheme=1\n").unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        ext_rx.recv_timeout(Duration::from_secs(5)).expect("external edit detected by 2-poll debounce");

        ch.close();
        h.join().unwrap();

        let snap = applied.lock().unwrap().clone();
        // (f) Minimal `SimplifiedOutput=1\n` preserves Linux defaults (KeyScheme=2, PunctLayout=2, ShiftToggle=false).
        assert_eq!(snap[0], (true, 2, 2, false));
        assert_eq!(snap.last().copied(), Some((true, 1, 2, false)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rapid_write_wakeups_do_not_fire_poll_once_early() {
        use std::sync::mpsc;

        let d = tmp_dir("cadence");
        let f = d.join("settings.conf");
        std::fs::write(&f, "KeyScheme=1\n").unwrap();
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let (notified_tx, notified_rx) = mpsc::channel();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let applied_w = Arc::clone(&applied);
        let f_w = f.clone();

        // Start with initial = None while file already exists with KeyScheme=1:
        // if write wakeups accelerated poll_once, 2 wakeups would erroneously fire 2 polls and apply KeyScheme=1 immediately.
        let h = std::thread::spawn(move || {
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_secs(60),
                &ch_w,
                &mut |_val: bool, _: &str| -> Result<(), ()> { Err(()) },
                &mut |s, _| applied_w.lock().unwrap().push(s.key_scheme),
                &mut |meta| {
                    let _ = notified_tx.send(meta);
                },
            );
        });

        for i in 1..=5 {
            ch.enqueue((true, i));
            assert_eq!(notified_rx.recv_timeout(Duration::from_secs(5)).unwrap(), i);
        }
        ch.close();
        h.join().unwrap();

        // Neither the failed writes nor any early poll_once may have applied anything.
        assert!(applied.lock().unwrap().is_empty(), "poll_once fired early or failed write applied");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn failed_write_leaves_poller_and_live_state_unchanged_and_still_notifies() {
        use std::sync::mpsc;

        let d = tmp_dir("fail");
        let f = d.join("settings.conf");
        std::fs::write(&f, "SimplifiedOutput=0\n").unwrap();
        let initial = Stamp::at(&f).unwrap();
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let (notified_tx, notified_rx) = mpsc::channel();
        let (ext_tx, ext_rx) = mpsc::channel();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let applied_w = Arc::clone(&applied);
        let f_w = f.clone();

        let h = std::thread::spawn(move || {
            watch_with_writes_inner(
                &f_w,
                initial,
                Duration::from_millis(40),
                &ch_w,
                &mut |_val: bool, _: &str| -> Result<(), ()> { Err(()) },
                &mut |s, _| {
                    applied_w.lock().unwrap().push(s.simplified_output);
                    if s.simplified_output {
                        let _ = ext_tx.send(());
                    }
                },
                &mut |meta| {
                    let _ = notified_tx.send(meta);
                },
            );
        });

        ch.enqueue((true, 7));
        assert_eq!(notified_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 7);
        assert!(applied.lock().unwrap().is_empty(), "failed write must not mutate live state");

        // External file change afterwards is still detected by the untouched poller.
        let tmp = f.with_extension("ext");
        std::fs::write(&tmp, "SimplifiedOutput=1\n").unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        ext_rx.recv_timeout(Duration::from_secs(5)).expect("poller still detects external change");

        ch.close();
        h.join().unwrap();
        assert_eq!(*applied.lock().unwrap(), vec![true]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn enqueue_toggle_tracks_in_flight_target_across_rapid_double_toggle() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        let d = tmp_dir("toggle-inflight");
        let f = d.join("settings.conf");
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let live = Arc::new(AtomicBool::new(false));
        let live_w = Arc::clone(&live);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let applied = Arc::new(Mutex::new(Vec::new()));
        let written_w = Arc::clone(&written);
        let applied_w = Arc::clone(&applied);
        let f_w = f.clone();

        let h = std::thread::spawn(move || {
            let mut first = true;
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_secs(60),
                &ch_w,
                &mut |val: bool, _: &str| -> Result<(), ()> {
                    written_w.lock().unwrap().push(val);
                    if first {
                        first = false;
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    }
                    std::fs::write(&f_w, format!("SimplifiedOutput={}\n", u32::from(val))).map_err(|_| ())
                },
                &mut |s, _| {
                    live_w.store(s.simplified_output, Ordering::Release);
                    applied_w.lock().unwrap().push(s.simplified_output);
                },
                &mut |meta| {
                    let _ = done_tx.send(meta);
                },
            );
        });

        // First toggle: false -> true; wait until worker holds `in_flight = Some(true)` inside write_fn.
        assert!(ch.enqueue_toggle(|| live.load(Ordering::Acquire), 1));
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("writer entered");
        assert!(!live.load(Ordering::Acquire), "live atomic is still false while first write is blocked");

        // Second rapid toggle while first is in flight must observe `in_flight == Some(true)` and enqueue `false`.
        assert!(!ch.enqueue_toggle(|| live.load(Ordering::Acquire), 2));

        release_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        ch.close();
        h.join().unwrap();

        assert_eq!(*written.lock().unwrap(), vec![true, false]);
        assert_eq!(*applied.lock().unwrap(), vec![true, false]);
        assert!(!live.load(Ordering::Acquire));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn enqueue_toggle_clears_in_flight_on_write_error_and_retries_same_target() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        let d = tmp_dir("toggle-err");
        let f = d.join("settings.conf");
        let ch: WriteChannel<bool, u32> = WriteChannel::new();
        let ch_w = ch.clone();
        let live = Arc::new(AtomicBool::new(false));
        let live_w = Arc::clone(&live);
        let (done_tx, done_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let written_w = Arc::clone(&written);
        let f_w = f.clone();

        let h = std::thread::spawn(move || {
            let mut attempt = 0u32;
            watch_with_writes_inner(
                &f_w,
                None,
                Duration::from_secs(60),
                &ch_w,
                &mut |val: bool, _: &str| -> Result<(), ()> {
                    attempt += 1;
                    written_w.lock().unwrap().push(val);
                    if attempt == 1 {
                        return Err(());
                    }
                    std::fs::write(&f_w, format!("SimplifiedOutput={}\n", u32::from(val))).map_err(|_| ())
                },
                &mut |s, _| {
                    live_w.store(s.simplified_output, Ordering::Release);
                },
                &mut |meta| {
                    let _ = done_tx.send(meta);
                },
            );
        });

        // First toggle fails in write_fn; `in_flight` must be cleared before notify.
        assert!(ch.enqueue_toggle(|| live.load(Ordering::Acquire), 1));
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert!(!live.load(Ordering::Acquire));

        // Next toggle must retry `true` (not invert to `false`).
        assert!(ch.enqueue_toggle(|| live.load(Ordering::Acquire), 2));
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        ch.close();
        h.join().unwrap();

        assert_eq!(*written.lock().unwrap(), vec![true, true]);
        assert!(live.load(Ordering::Acquire));
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;

    /// SplitMix64: the same numbers on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn refused_files_change_nothing_until_a_valid_one_is_back() {
        let d = std::env::temp_dir().join(format!("bopomola-reload-hostile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        let f = d.join("settings.conf");
        std::fs::write(&f, "KeyScheme=0\n").unwrap();
        let mut p = Poller::new(Stamp::at(&f).unwrap());
        std::fs::write(d.join("target"), "KeyScheme=1\n").unwrap();
        let bad: [(&str, fn(&Path)); 5] = [
            ("symlink", |f| std::os::unix::fs::symlink(f.with_file_name("target"), f).unwrap()),
            ("fifo", |f| {
                let c = std::ffi::CString::new(f.to_str().unwrap()).unwrap();
                // SAFETY: valid NUL-terminated path.
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            }),
            ("folder", |f| std::fs::create_dir(f).unwrap()),
            ("too large", |f| std::fs::write(f, vec![b'#'; config::FILE_MAX as usize + 1]).unwrap()),
            ("not UTF-8", |f| std::fs::write(f, b"KeyScheme=1\n\xFF").unwrap()),
        ];
        for (what, make) in bad {
            if f.is_dir() { std::fs::remove_dir(&f) } else { std::fs::remove_file(&f) }.unwrap();
            make(&f);
            for _ in 0..3 {
                assert!(poll_once(&f, &mut p).is_none(), "{what}");
            }
        }
        std::fs::write(&f, "KeyScheme=1\n").unwrap();
        assert!(poll_once(&f, &mut p).is_none(), "first poll");
        assert_eq!(poll_once(&f, &mut p).map(|(s, _)| s.key_scheme), Some(1));
        // A second hard link, then only one again: the same content is read once more.
        std::fs::hard_link(&f, d.join("hard")).unwrap();
        for _ in 0..3 {
            assert!(poll_once(&f, &mut p).is_none(), "hard link");
        }
        // Linux stamps a change with the time of the last timer tick (up to 10 ms old): two changes in one tick look like one. The engine polls
        // once a second.
        std::thread::sleep(Duration::from_millis(30));
        std::fs::remove_file(d.join("hard")).unwrap();
        assert!(poll_once(&f, &mut p).is_none());
        assert_eq!(poll_once(&f, &mut p).map(|(s, _)| s.key_scheme), Some(1));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn random_polls_ask_only_for_what_was_seen_twice_in_a_row() {
        const SEED: u64 = 0x9011;
        let mut rng = Rng(SEED);
        let stamp = |n: u64| Some(Stamp { dev: 1, ino: n, size: 1, mtime_ns: 0, ctime_ns: 0 });
        let mut p = Poller::new(None);
        // What is applied, and the observation just before this one (`None` after an unknown one).
        let (mut applied, mut last) = (None, None);
        let (mut reads, mut defaults, mut unknown) = (0, 0, 0);
        for round in 0..10_000 {
            if rng.below(6) == 0 {
                p.unknown();
                last = None;
                unknown += 1;
                continue;
            }
            let now = [None, stamp(1), stamp(2)][rng.below(3)];
            let twice = last == Some(now);
            let step = p.observe(now);
            let want = match now {
                _ if now == applied || !twice => Step::Nothing,
                Some(s) => Step::Read(s),
                None => Step::Defaults,
            };
            assert_eq!(step, want, "seed {SEED:#x} round {round}");
            last = Some(now);
            match step {
                Step::Nothing => continue,
                Step::Read(_) => reads += 1,
                Step::Defaults => defaults += 1,
            }
            // Now and then the read fails for a passing reason: not done, asked for again.
            if rng.below(3) > 0 {
                p.done(now);
                applied = now;
            }
        }
        assert!(reads > 500 && defaults > 200 && unknown > 1_000, "{reads} {defaults} {unknown}");
    }
}
