//! Writing `settings.conf` (LINUX-C7 §2.3 items 2-6; docs/spec/linux.md §10.3).
//!
//! - Folder: with an absolute `XDG_CONFIG_HOME` only the last level `bopomola` is created (0700) and a missing
//!   `XDG_CONFIG_HOME` means no write; otherwise `.config` and `bopomola` are created under the `$HOME` descriptor (owner
//!   checked) with `mkdirat(0700)`. `bopomola` is opened `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and checked on the
//!   descriptor: a directory owned by the effective uid with no group or other write bit. Everything after that goes through
//!   this descriptor.
//! - The current file is read through the same checks as the engine's reader (`read_open`): a symlink, a non-regular file,
//!   another owner or a second link is refused (never replaced); content the reader refuses (too large, not UTF-8, NUL) is
//!   renamed to `settings.conf.invalid` (one copy) and a new file is written.
//! - Only the names changed this time are applied to what was just read (`apply`); a result over 64 KiB or with a line over
//!   256 bytes is not written. No lock: the last writer wins.
//! - Temporary file `.settings.conf.<pid>.<random 64 bit>.tmp` with `O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC`, 0600; written,
//!   `fsync`, `renameat` over `settings.conf`, `fsync` of the folder; no `fchmod` after the rename; on failure the temporary
//!   name this call created is unlinked.
//! - Never as root or set-uid: `geteuid() == 0` or `geteuid() != getuid()` refuses before anything is read.

use crate::{apply, lines, read_open, valid, Refused, DIR_NAME, FILE_MAX, FILE_NAME, LINE_MAX};
use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;

const INVALID_NAME: &str = "settings.conf.invalid";
const CONFIG_SUBDIR: &str = ".config";

/// Why nothing was written. Carries no path or content (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum WriteError {
    /// Running as root or set-uid.
    Root,
    /// Not a known setting name, or a value out of its range.
    Invalid,
    /// No usable `XDG_CONFIG_HOME` or `HOME`, or `XDG_CONFIG_HOME` does not exist.
    NoFolder,
    /// The `bopomola` folder is a symlink, not a folder, not ours or writable by group or others; or `HOME` is not ours.
    UnsafeFolder,
    /// `settings.conf` is a symlink, not a regular file, not ours or has more than one link.
    NotOurs,
    /// The result would be over 64 KiB or hold a line over 256 bytes.
    TooLarge,
    /// A system call failed.
    Io,
}

impl WriteError {
    /// One fixed line for the settings window (no path).
    pub fn message(self) -> &'static str {
        match self {
            WriteError::Root => "不能以 root 執行善解設定。",
            WriteError::Invalid => "這個設定值無效，沒有存檔。",
            WriteError::NoFolder => "找不到設定資料夾（XDG_CONFIG_HOME 或 HOME），沒有存檔。",
            WriteError::UnsafeFolder => "設定資料夾不是你自己的、是符號連結，或別人也能寫入，沒有存檔。",
            WriteError::NotOurs => "settings.conf 是符號連結、不是一般檔案、不是你自己的，或有多個連結，沒有存檔。",
            WriteError::TooLarge => "settings.conf 超過 64 KiB 或有一行超過 256 位元組，沒有存檔。",
            WriteError::Io => "寫入設定檔失敗。",
        }
    }
}

/// Whether these ids refuse to run: root (`euid == 0`) or set-uid (`euid != uid`).
pub fn refuse_ids(euid: u32, uid: u32) -> bool {
    euid == 0 || euid != uid
}

/// [`refuse_ids`] for this process.
pub fn running_as_root() -> bool {
    // SAFETY: geteuid and getuid have no preconditions and cannot fail.
    refuse_ids(unsafe { libc::geteuid() }, unsafe { libc::getuid() })
}

/// Applies `changes` to the settings file of this environment (`XDG_CONFIG_HOME`, `HOME`).
pub fn write(changes: &[(&str, u32)]) -> Result<(), WriteError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    write_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() }, changes)
}

/// [`write`] with the environment and the owner every check expects (`uid`, the effective uid outside tests) given.
pub fn write_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, changes: &[(&str, u32)]) -> Result<(), WriteError> {
    if running_as_root() {
        return Err(WriteError::Root);
    }
    if changes.iter().any(|&(n, v)| !valid(n, v)) {
        return Err(WriteError::Invalid);
    }
    let dir = config_dir(xdg, home, uid)?;
    let current = read_current(&dir, uid)?;
    let next = apply(&current, changes);
    if next.len() as u64 > FILE_MAX || lines(&next).any(|l| l.len() > LINE_MAX) {
        return Err(WriteError::TooLarge);
    }
    if next == current {
        return Ok(());
    }
    replace(&dir, next.as_bytes())
}

fn cstr(name: &str) -> CString {
    CString::new(name).expect("fixed names hold no NUL")
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a fresh descriptor this module just opened and nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid value for the out parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor owned by the caller; `st` is a valid out pointer.
    if unsafe { libc::fstat(fd, &mut st) } == 0 {
        Ok(st)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Opens a directory by absolute path, following symlinks (the parent folders are the user's own choice).
fn open_dir(path: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: valid NUL-terminated path.
    owned(unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })
}

/// `mkdirat(dir, name, 0700)` (an existing entry is fine), then `openat` it as a directory (`O_NOFOLLOW` when `nofollow`).
fn sub_dir(dir: &OwnedFd, name: &str, nofollow: bool) -> io::Result<OwnedFd> {
    let n = cstr(name);
    // SAFETY: `dir` is an open directory descriptor, `n` NUL-terminated.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), n.as_ptr(), 0o700) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EEXIST) {
            return Err(e);
        }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 };
    // SAFETY: as above.
    owned(unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), flags) })
}

/// The checked `bopomola` folder descriptor (§2.3 item 2).
fn config_dir(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<OwnedFd, WriteError> {
    let absolute = |v: &&OsStr| v.as_bytes().first() == Some(&b'/');
    let cpath = |v: &OsStr| CString::new(v.as_bytes()).map_err(|_| WriteError::NoFolder);
    let parent = match (xdg.filter(absolute), home.filter(absolute)) {
        // Only the last level is created: a missing XDG_CONFIG_HOME means no write.
        (Some(x), _) => open_dir(&cpath(x)?).map_err(|_| WriteError::NoFolder)?,
        (None, Some(h)) => {
            let home = open_dir(&cpath(h)?).map_err(|_| WriteError::NoFolder)?;
            let st = fstat(home.as_raw_fd()).map_err(|_| WriteError::Io)?;
            if st.st_uid != uid {
                return Err(WriteError::UnsafeFolder);
            }
            // `.config` may be the user's own symlink (dotfile managers); the engine's path-based reader follows it too.
            sub_dir(&home, CONFIG_SUBDIR, false).map_err(|_| WriteError::Io)?
        }
        (None, None) => return Err(WriteError::NoFolder),
    };
    let dir = sub_dir(&parent, DIR_NAME, true).map_err(|e| match e.raw_os_error() {
        Some(libc::ELOOP) | Some(libc::ENOTDIR) => WriteError::UnsafeFolder,
        _ => WriteError::Io,
    })?;
    let st = fstat(dir.as_raw_fd()).map_err(|_| WriteError::Io)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR || st.st_uid != uid || st.st_mode & 0o022 != 0 {
        return Err(WriteError::UnsafeFolder);
    }
    Ok(dir)
}

/// The current text (`""` when there is no file); content the reader refuses is moved aside to `settings.conf.invalid`.
fn read_current(dir: &OwnedFd, uid: u32) -> Result<String, WriteError> {
    let name = cstr(FILE_NAME);
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: open directory descriptor, NUL-terminated name.
    let fd = match owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) }) {
        Ok(fd) => fd,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::ENOENT) => Ok(String::new()),
                // ELOOP: a symlink (O_NOFOLLOW); ENXIO: a socket.
                Some(libc::ELOOP) | Some(libc::ENXIO) => Err(WriteError::NotOurs),
                _ => Err(WriteError::Io),
            };
        }
    };
    match read_open(&std::fs::File::from(fd), uid) {
        Ok((text, _)) => Ok(text),
        Err(Refused::NotOurs) => Err(WriteError::NotOurs),
        Err(Refused::TooLarge) | Err(Refused::NotText) => {
            let to = cstr(INVALID_NAME);
            // SAFETY: open directory descriptor, NUL-terminated names.
            if unsafe { libc::renameat(dir.as_raw_fd(), name.as_ptr(), dir.as_raw_fd(), to.as_ptr()) } != 0 {
                return Err(WriteError::Io);
            }
            Ok(String::new())
        }
        Err(Refused::Unreadable) => Err(WriteError::Io),
    }
}

fn random64() -> io::Result<u64> {
    let mut b = [0u8; 8];
    // SAFETY: `b` is a valid buffer of the length given (getentropy takes at most 256 bytes).
    if unsafe { libc::getentropy(b.as_mut_ptr().cast(), b.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from_ne_bytes(b))
}

/// Temporary file, `fsync`, `renameat` over `settings.conf`, `fsync` of the folder (§2.3 item 3).
fn replace(dir: &OwnedFd, bytes: &[u8]) -> Result<(), WriteError> {
    let tmp = cstr(&format!(".settings.conf.{}.{}.tmp", std::process::id(), random64().map_err(|_| WriteError::Io)?));
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: open directory descriptor, NUL-terminated name; the mode is the variadic third argument.
    let fd = owned(unsafe { libc::openat(dir.as_raw_fd(), tmp.as_ptr(), flags, 0o600 as libc::c_uint) }).map_err(|_| WriteError::Io)?;
    let name = cstr(FILE_NAME);
    let done = (|| -> io::Result<()> {
        let mut f = std::fs::File::from(fd);
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        // SAFETY: open directory descriptor, NUL-terminated names.
        if unsafe { libc::renameat(dir.as_raw_fd(), tmp.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if done.is_err() {
        // SAFETY: open directory descriptor; only the name this call created with O_EXCL.
        unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
        return Err(WriteError::Io);
    }
    // SAFETY: open directory descriptor.
    if unsafe { libc::fsync(dir.as_raw_fd()) } != 0 {
        return Err(WriteError::Io);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder for one test, used as `XDG_CONFIG_HOME` (removed by the test at the end).
    fn scratch() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("bopomola-sf-write-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        d
    }

    fn euid() -> u32 {
        // SAFETY: no preconditions.
        unsafe { libc::geteuid() }
    }

    fn put(xdg: &Path, changes: &[(&str, u32)]) -> Result<(), WriteError> {
        write_with(Some(xdg.as_os_str()), None, euid(), changes)
    }

    fn conf(xdg: &Path) -> PathBuf {
        xdg.join("bopomola").join("settings.conf")
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().mode() & 0o777
    }

    #[test]
    fn writes_a_new_file_and_folder() {
        let x = scratch();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::read_to_string(conf(&x)).unwrap(), "KeyScheme=1\n");
        assert_eq!(mode(&conf(&x)), 0o600);
        assert_eq!(mode(&x.join("bopomola")), 0o700);
        // Read back through the engine's reader.
        let (text, _) = crate::read_hardened(&conf(&x)).unwrap();
        assert_eq!(parse(&text).key_scheme, 1);
        // Unchanged: no rewrite (same inode).
        let ino = std::fs::metadata(conf(&x)).unwrap().ino();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::metadata(conf(&x)).unwrap().ino(), ino);
        put(&x, &[("KeyScheme", 0)]).unwrap();
        assert_ne!(std::fs::metadata(conf(&x)).unwrap().ino(), ino, "a changed file is a new inode (rename)");
        // Linux C8 scheme 2, punctuation layout 2 & 3, and Layout=3 (Hanyu Pinyin) round-trip through write and read_hardened/parse.
        put(&x, &[("KeyScheme", 2), ("PunctLayout", 2), ("Layout", 3)]).unwrap();
        let (text, _) = crate::read_hardened(&conf(&x)).unwrap();
        let parsed = parse(&text);
        assert_eq!((parsed.key_scheme, parsed.punct_layout, parsed.layout), (2, 2, 3));
        put(&x, &[("PunctLayout", 3)]).unwrap();
        let (text, _) = crate::read_hardened(&conf(&x)).unwrap();
        assert_eq!(parse(&text).punct_layout, 3);
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn unsafe_folders_are_refused() {
        // A symlinked bopomola folder.
        let x = scratch();
        let real = x.join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, x.join("bopomola")).unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::UnsafeFolder));
        assert!(std::fs::read_dir(&real).unwrap().next().is_none(), "nothing written through the link");
        std::fs::remove_dir_all(&x).unwrap();

        // Owned by another uid (the checks run against `uid`; a real foreign folder needs root).
        let x = scratch();
        assert_eq!(write_with(Some(x.as_os_str()), None, euid() + 1, &[("KeyScheme", 1)]), Err(WriteError::UnsafeFolder));
        assert!(!conf(&x).exists());
        std::fs::remove_dir_all(&x).unwrap();

        // Group-writable (0770) and other-writable; read and execute bits alone are fine.
        let x = scratch();
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        for (m, ok) in [(0o770, false), (0o702, false), (0o755, true), (0o700, true)] {
            std::fs::set_permissions(&b, std::fs::Permissions::from_mode(m)).unwrap();
            assert_eq!(put(&x, &[("Rerank", u32::from(ok))]).is_ok(), ok, "{m:o}");
        }
        assert_eq!(std::fs::read_to_string(conf(&x)).unwrap(), "Rerank=1\n");
        // bopomola is a regular file.
        std::fs::remove_dir_all(&b).unwrap();
        std::fs::write(&b, "").unwrap();
        assert_eq!(put(&x, &[("Rerank", 0)]), Err(WriteError::UnsafeFolder));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn missing_or_relative_bases() {
        let x = scratch();
        let gone = x.join("gone");
        // A missing XDG_CONFIG_HOME: nothing created.
        assert_eq!(put(&gone, &[("Rerank", 0)]), Err(WriteError::NoFolder));
        assert!(!gone.exists());
        // Neither usable.
        assert_eq!(write_with(Some(OsStr::new("rel")), Some(OsStr::new("rel")), euid(), &[("Rerank", 0)]), Err(WriteError::NoFolder));
        assert_eq!(write_with(None, None, euid(), &[("Rerank", 0)]), Err(WriteError::NoFolder));
        // A relative XDG_CONFIG_HOME falls back to HOME/.config (created).
        write_with(Some(OsStr::new("rel")), Some(x.as_os_str()), euid(), &[("Rerank", 0)]).unwrap();
        assert_eq!(std::fs::read_to_string(x.join(".config/bopomola/settings.conf")).unwrap(), "Rerank=0\n");
        assert_eq!(mode(&x.join(".config")), 0o700);
        // HOME owned by someone else.
        assert_eq!(write_with(None, Some(x.as_os_str()), euid() + 1, &[("Rerank", 1)]), Err(WriteError::UnsafeFolder));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn foreign_settings_files_are_refused_not_replaced() {
        let x = scratch();
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        let f = conf(&x);
        // A symlink: the target stays as it was and the link stays a link.
        let target = x.join("target.conf");
        std::fs::write(&target, "KeyScheme=0\n").unwrap();
        std::os::unix::fs::symlink(&target, &f).unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::NotOurs));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "KeyScheme=0\n");
        assert!(std::fs::symlink_metadata(&f).unwrap().file_type().is_symlink());
        std::fs::remove_file(&f).unwrap();
        // A FIFO.
        let c = CString::new(f.to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::NotOurs));
        std::fs::remove_file(&f).unwrap();
        // A second hard link, a folder, another owner.
        std::fs::write(&f, "KeyScheme=0\n").unwrap();
        std::fs::hard_link(&f, x.join("hard.conf")).unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::NotOurs));
        std::fs::remove_file(x.join("hard.conf")).unwrap();
        // Owner check, simulated: the folder check passes for `uid` only when the folder is ours, so the file check is
        // reached through a folder owned by the test's uid and a file checked against another uid.
        let dir = config_dir(Some(x.as_os_str()), None, euid()).unwrap();
        assert_eq!(read_current(&dir, euid() + 1), Err(WriteError::NotOurs));
        assert_eq!(read_current(&dir, euid()).as_deref(), Ok("KeyScheme=0\n"));
        std::fs::remove_file(&f).unwrap();
        std::fs::create_dir(&f).unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::NotOurs));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn hand_written_lines_are_kept() {
        let x = scratch();
        std::fs::create_dir(x.join("bopomola")).unwrap();
        let f = conf(&x);
        // Every counting line of the name is updated; a missing final newline is added before a new name.
        std::fs::write(&f, "# mine\nKeyScheme=0\nKeyScheme = 0\nKeyScheme=x\r\nRerank=1").unwrap();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "# mine\nKeyScheme=1\nKeyScheme=1\nKeyScheme=x\r\nRerank=1");
        put(&x, &[("CandidateVertical", 0)]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "# mine\nKeyScheme=1\nKeyScheme=1\nKeyScheme=x\r\nRerank=1\nCandidateVertical=0\n");
        // A leading BOM is dropped.
        std::fs::write(&f, b"\xEF\xBB\xBFRerank=1\n").unwrap();
        put(&x, &[("Rerank", 0)]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"Rerank=0\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn too_large_results_are_not_written() {
        let x = scratch();
        std::fs::create_dir(x.join("bopomola")).unwrap();
        let f = conf(&x);
        // The file itself is within 64 KiB; adding a line would pass it.
        let big = "#".repeat(200) + "\n";
        let body = big.repeat(FILE_MAX as usize / big.len());
        std::fs::write(&f, &body).unwrap();
        assert!(body.len() as u64 <= FILE_MAX && body.len() as u64 + 12 > FILE_MAX);
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::TooLarge));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), body);
        // A line over 256 bytes.
        let long = format!("#{}\n", "x".repeat(LINE_MAX));
        std::fs::write(&f, &long).unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::TooLarge));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), long);
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn invalid_files_are_moved_aside() {
        let x = scratch();
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        let f = conf(&x);
        let inv = b.join("settings.conf.invalid");
        for (bad, _why) in [(b"KeyScheme=0\n\0".to_vec(), "NUL"), (b"\xFF\n".to_vec(), "not UTF-8"), (vec![b'#'; FILE_MAX as usize + 1], "too large")] {
            std::fs::write(&f, &bad).unwrap();
            put(&x, &[("KeyScheme", 1)]).unwrap();
            assert_eq!(std::fs::read(&inv).unwrap(), bad, "one copy: the latest invalid file");
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "KeyScheme=1\n");
        }
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_leftover_temporary_file_does_not_block() {
        let x = scratch();
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        let left = b.join(format!(".settings.conf.{}.1.tmp", std::process::id()));
        std::fs::write(&left, "junk").unwrap();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::read_to_string(conf(&x)).unwrap(), "KeyScheme=1\n");
        assert_eq!(std::fs::read_to_string(&left).unwrap(), "junk", "another writer's file is not touched");
        // Only our two files remain: no temporary file of this call is left.
        let mut names: Vec<_> = std::fs::read_dir(&b).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names.len(), 2);
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn invalid_names_and_values_are_refused() {
        let x = scratch();
        for c in [("KeyScheme", 3), ("PunctLayout", 4), ("Layout", 4), ("ShiftToggle", 2), ("Bogus", 0), ("Key\nScheme", 0), ("KeyScheme\n# x", 1), ("FuzzyFlags", 64)] {
            assert_eq!(put(&x, &[c]), Err(WriteError::Invalid), "{c:?}");
        }
        assert!(!x.join("bopomola").exists(), "refused before anything is created");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn root_and_setuid_refuse() {
        assert!(refuse_ids(0, 0));
        assert!(refuse_ids(0, 1000), "set-uid root");
        assert!(refuse_ids(1000, 0), "set-uid from root");
        assert!(refuse_ids(1001, 1000), "set-uid to another user");
        assert!(!refuse_ids(1000, 1000));
        // The test process itself is neither (CI and the Mac run tests as a normal user).
        assert_eq!(running_as_root(), euid() == 0);
    }
}
