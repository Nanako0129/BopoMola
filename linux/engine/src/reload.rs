//! Settings hot reload, the file side (LINUX-C2S §2.3 item 3; docs/spec/linux.md §4.1): one background thread stats the file
//! every second with `fstatat(AT_SYMLINK_NOFOLLOW)` (`symlink_metadata`). A change of (device, inode, size, mtime ns, ctime ns)
//! is read only when the next poll sees the same values again (worst case about 2 s), so a file an editor is still writing is
//! not read; a vanished file returns the defaults only after two polls too. Applying is the caller's (the engine side's
//! `Reloader`, which mirrors the Windows host's).

use crate::config;
use shanjie_win_proto::settings::Settings;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

pub const POLL: Duration = Duration::from_secs(1);

/// What identifies one version of the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl Stamp {
    pub fn of(md: &std::fs::Metadata) -> Stamp {
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        Stamp { dev: md.dev(), ino: md.ino(), size: md.size(), mtime_ns: ns(md.mtime(), md.mtime_nsec()), ctime_ns: ns(md.ctime(), md.ctime_nsec()) }
    }

    /// The path's own stamp, not following a symlink; `Ok(None)` only when it does not exist (`NotFound`). Any other error
    /// (e.g. `EACCES` on a parent folder) is `Err`: the file's state is unknown, not gone.
    pub fn at(p: &Path) -> std::io::Result<Option<Stamp>> {
        match std::fs::symlink_metadata(p) {
            Ok(m) => Ok(Some(Stamp::of(&m))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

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

/// One poll's work: `Some(settings)` to apply. The stamp check around the read lives here so it is tested with the poller.
pub fn poll_once(path: &Path, poller: &mut Poller) -> Option<Settings> {
    let Ok(now) = Stamp::at(path) else {
        poller.unknown();
        return None;
    };
    match poller.observe(now) {
        Step::Nothing => None,
        Step::Defaults => {
            poller.done(None);
            Some(config::parse(""))
        }
        Step::Read(s) => match config::read_hardened(path) {
            // The descriptor's stamp differs from the two polls: the file changed in between; read again next poll.
            Ok((_, read)) if read != s => None,
            Ok((text, _)) => {
                poller.done(Some(s));
                Some(config::parse(&text))
            }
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
pub fn watch(path: &Path, initial: Option<Stamp>, mut apply: impl FnMut(Settings)) -> ! {
    let mut poller = Poller::new(initial);
    loop {
        std::thread::sleep(POLL);
        if let Some(s) = poll_once(path, &mut poller) {
            apply(s);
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
        assert_eq!(poll_once(&f, &mut p).map(|s| s.key_scheme), Some(crate::config::parse("").key_scheme), "NotFound twice: defaults");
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
        assert_eq!(poll_once(&f, &mut p).map(|s| s.key_scheme), Some(1));
        assert!(poll_once(&f, &mut p).is_none(), "unchanged");
        // Refused content keeps the current settings (no snapshot), and is not re-read every poll.
        std::fs::write(&f, b"KeyScheme=0\n\0").unwrap();
        assert!(poll_once(&f, &mut p).is_none());
        assert!(poll_once(&f, &mut p).is_none());
        assert!(poll_once(&f, &mut p).is_none());
        // Gone: defaults after two polls.
        std::fs::remove_file(&f).unwrap();
        assert!(poll_once(&f, &mut p).is_none());
        assert_eq!(poll_once(&f, &mut p).map(|s| s.key_scheme), Some(crate::config::parse("").key_scheme));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
