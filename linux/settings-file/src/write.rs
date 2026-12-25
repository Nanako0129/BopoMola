//! Writing `settings.conf` (LINUX-C7 §2.3 items 2-6; docs/spec/linux.md §10.3).
//!
//! - Folder: with an absolute `XDG_CONFIG_HOME` only the last level `bopomola` is created (0700) and a missing
//!   `XDG_CONFIG_HOME` means no write; otherwise `.config` and `bopomola` are created under the `$HOME` descriptor (owner
//!   checked) with `mkdirat(0700)`. `bopomola` is opened `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and checked on the
//!   descriptor: a directory owned by the effective uid with no group or other write bit. Everything after that goes through
//!   this descriptor.
//! - The current file is read through the same checks as the engine's reader (`read_open`): a symlink, a non-regular file,
//!   another owner or a second link is refused (never replaced); content the reader refuses (too large, not UTF-8, NUL) is
//!   renamed to `settings.conf.invalid` (one copy) once its replacement is on the disk, and renamed back when the replacement
//!   cannot be put in its place.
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
const TMP_PREFIX: &str = ".settings.conf";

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

/// Applies `changes` to the settings file of this environment (`XDG_CONFIG_HOME`, `HOME`). Tells whether it had to start a new file, with only
/// `changes` in it, because the reader refuses the content of the old one.
pub fn write_reporting(changes: &[(&str, u32)]) -> Result<bool, WriteError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    write_reporting_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() }, changes)
}

/// [`write_reporting`] for a program that keeps the settings of the last file it could read: `in_use` is that file's text. When the reader refuses the
/// content of the present file, the new one is `in_use` with `changes`, so that nothing else changes with them.
pub fn write_keeping(changes: &[(&str, u32)], in_use: &str) -> Result<(), WriteError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    write_keeping_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() }, changes, in_use)
}

/// [`write_keeping`] with the environment and the owner given, as in [`write_with`].
pub fn write_keeping_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, changes: &[(&str, u32)], in_use: &str) -> Result<(), WriteError> {
    write_checked(xdg, home, uid, changes, in_use).map(|_| ())
}

/// [`write_reporting`] without the answer, with the environment and the owner every check expects (`uid`, the effective uid outside tests) given.
pub fn write_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, changes: &[(&str, u32)]) -> Result<(), WriteError> {
    write_reporting_with(xdg, home, uid, changes).map(|_| ())
}

pub(crate) fn write_reporting_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, changes: &[(&str, u32)]) -> Result<bool, WriteError> {
    write_checked(xdg, home, uid, changes, "")
}

fn write_checked(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, changes: &[(&str, u32)], in_use: &str) -> Result<bool, WriteError> {
    if running_as_root() {
        return Err(WriteError::Root);
    }
    if changes.iter().any(|&(n, v)| !valid(n, v)) {
        return Err(WriteError::Invalid);
    }
    let dir = config_dir(xdg, home, uid)?;
    update(&dir, uid, changes, true, in_use)
}

/// Opens the verified `bopomola` config directory read-only without calling `mkdirat` (LINUX-W2-PARITY §3.1).
/// Returns `Ok(None)` when `XDG_CONFIG_HOME`, `.config`, or `bopomola` does not exist.
pub fn open_config_dir_ro() -> Result<Option<OwnedFd>, WriteError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    open_config_dir_ro_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() })
}

pub(crate) fn cstr(name: &str) -> CString {
    CString::new(name).expect("fixed names hold no NUL")
}

pub(crate) fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: a fresh descriptor this module just opened and nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

pub(crate) fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid value for the out parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor owned by the caller; `st` is a valid out pointer.
    if unsafe { libc::fstat(fd, &mut st) } == 0 {
        Ok(st)
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn fstatat_nofollow(dir: &OwnedFd, name: &CStr) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid value for the out parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is an open directory descriptor; `name` is NUL-terminated; `st` is a valid out pointer.
    if unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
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

/// Opens an existing child directory without creating it (`O_NOFOLLOW` when `nofollow`).
fn open_sub_dir_ro(dir: &OwnedFd, name: &str, nofollow: bool) -> io::Result<OwnedFd> {
    let n = cstr(name);
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 };
    // SAFETY: `dir` is an open directory descriptor, `n` NUL-terminated.
    owned(unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), flags) })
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
    open_sub_dir_ro(dir, name, nofollow)
}

fn verify_bopomola_dir(dir: &OwnedFd, uid: u32) -> Result<(), WriteError> {
    let st = fstat(dir.as_raw_fd()).map_err(|_| WriteError::Io)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR || st.st_uid != uid || st.st_mode & 0o022 != 0 {
        return Err(WriteError::UnsafeFolder);
    }
    Ok(())
}

/// Read-only path to the verified `bopomola` folder descriptor without any `mkdirat` (LINUX-W2-PARITY §3.1).
pub(crate) fn open_config_dir_ro_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<Option<OwnedFd>, WriteError> {
    if running_as_root() {
        return Err(WriteError::Root);
    }
    let absolute = |v: &&OsStr| v.as_bytes().first() == Some(&b'/');
    let cpath = |v: &OsStr| CString::new(v.as_bytes()).map_err(|_| WriteError::NoFolder);
    let parent = match (xdg.filter(absolute), home.filter(absolute)) {
        (Some(x), _) => match open_dir(&cpath(x)?) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(_) => return Err(WriteError::UnsafeFolder),
        },
        (None, Some(h)) => {
            let home_fd = match open_dir(&cpath(h)?) {
                Ok(fd) => fd,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Err(WriteError::NoFolder),
                Err(_) => return Err(WriteError::UnsafeFolder),
            };
            let st = fstat(home_fd.as_raw_fd()).map_err(|_| WriteError::Io)?;
            if st.st_mode & libc::S_IFMT != libc::S_IFDIR || st.st_uid != uid {
                return Err(WriteError::UnsafeFolder);
            }
            match open_sub_dir_ro(&home_fd, CONFIG_SUBDIR, false) {
                Ok(fd) => fd,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
                Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => return Err(WriteError::UnsafeFolder),
                Err(_) => return Err(WriteError::Io),
            }
        }
        (None, None) => return Err(WriteError::NoFolder),
    };
    let dir = match open_sub_dir_ro(&parent, DIR_NAME, true) {
        Ok(fd) => fd,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => return Err(WriteError::UnsafeFolder),
        Err(_) => return Err(WriteError::Io),
    };
    verify_bopomola_dir(&dir, uid)?;
    Ok(Some(dir))
}

/// The checked `bopomola` folder descriptor (§2.3 item 2), creating `bopomola` (and `.config` under `$HOME`) when needed.
pub(crate) fn config_dir(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<OwnedFd, WriteError> {
    let absolute = |v: &&OsStr| v.as_bytes().first() == Some(&b'/');
    let cpath = |v: &OsStr| CString::new(v.as_bytes()).map_err(|_| WriteError::NoFolder);
    let parent = match (xdg.filter(absolute), home.filter(absolute)) {
        // Only the last level is created: a missing XDG_CONFIG_HOME means no write.
        (Some(x), _) => open_dir(&cpath(x)?).map_err(|_| WriteError::NoFolder)?,
        (None, Some(h)) => {
            let home = open_dir(&cpath(h)?).map_err(|_| WriteError::NoFolder)?;
            let st = fstat(home.as_raw_fd()).map_err(|_| WriteError::Io)?;
            if st.st_mode & libc::S_IFMT != libc::S_IFDIR || st.st_uid != uid {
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
    verify_bopomola_dir(&dir, uid)?;
    Ok(dir)
}

pub(crate) enum CurrentSettings {
    Missing,
    Valid(String),
    InvalidContent,
}

/// Inspects `settings.conf` inside `dir` without modifying anything on disk (no `.invalid` rename yet).
pub(crate) fn read_current_inspect(dir: &OwnedFd, uid: u32) -> Result<CurrentSettings, WriteError> {
    let name = cstr(FILE_NAME);
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let read = || {
        // SAFETY: open directory descriptor, NUL-terminated name.
        let fd = match owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) }) {
            Ok(fd) => fd,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOENT) => Ok(Ok(CurrentSettings::Missing)),
                    // ELOOP: a symlink (O_NOFOLLOW); ENXIO: a socket.
                    Some(libc::ELOOP) | Some(libc::ENXIO) => Ok(Err(WriteError::NotOurs)),
                    _ => Ok(Err(WriteError::Io)),
                };
            }
        };
        match read_open(&std::fs::File::from(fd), uid) {
            Ok((text, _)) => Ok(Ok(CurrentSettings::Valid(text))),
            Err(Refused::Changed) => Err(Refused::Changed),
            Err(Refused::NotOurs) => Ok(Err(WriteError::NotOurs)),
            Err(Refused::TooLarge) | Err(Refused::NotText) => Ok(Ok(CurrentSettings::InvalidContent)),
            Err(Refused::Unreadable) | Err(Refused::Temporary) => Ok(Err(WriteError::Io)),
        }
    };
    crate::settled(read).unwrap_or(Err(WriteError::Io))
}

/// Validated `settings.conf` update ready to commit atomically inside the same `dir_fd`.
pub(crate) struct PreparedSettings {
    move_invalid: bool,
    unchanged: bool,
    next: String,
}

/// Read-only preflight of `settings.conf` inside `dir`: inspects the file, computes changes via `make_changes` on the
/// current valid text (`""` when missing or invalid), applies them in memory, and validates size/line bounds without
/// touching disk.
pub(crate) fn preflight_settings<F>(dir: &OwnedFd, uid: u32, make_changes: F) -> Result<PreparedSettings, WriteError>
where
    F: FnOnce(&str) -> Vec<(&'static str, u32)>,
{
    let state = read_current_inspect(dir, uid)?;
    let (current, move_invalid) = match state {
        CurrentSettings::Missing => (String::new(), false),
        CurrentSettings::Valid(text) => (text, false),
        CurrentSettings::InvalidContent => (String::new(), true),
    };
    let changes = make_changes(&current);
    if changes.iter().any(|&(n, v)| !valid(n, v)) {
        return Err(WriteError::Invalid);
    }
    let next = apply(&current, &changes);
    if next.len() as u64 > FILE_MAX || lines(&next).any(|l| l.len() > LINE_MAX) {
        return Err(WriteError::TooLarge);
    }
    let unchanged = !move_invalid && next == current;
    Ok(PreparedSettings { move_invalid, unchanged, next })
}

#[cfg(test)]
thread_local! {
    /// Run once by the next commit of this thread that replaces an invalid file, between the new content on the disk and the renames.
    pub(crate) static BEFORE_SWAP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Commits a preflighted `settings.conf` update inside the same `dir_fd`: whether it replaced a file with invalid content. Such a file is moved
/// aside only when the new content is on the disk, so a full disk leaves it where it was. Writing takes a while, and the user may have repaired the
/// file by then: it is read again right before, and `None` (nothing done) is returned when it is not invalid any more.
pub(crate) fn commit_settings(dir: &OwnedFd, uid: u32, prep: &PreparedSettings) -> Result<Option<bool>, WriteError> {
    if prep.unchanged {
        return Ok(Some(false));
    }
    if !prep.move_invalid {
        return replace_file(dir, FILE_NAME, TMP_PREFIX, prep.next.as_bytes()).map(|()| Some(false));
    }
    let tmp = write_temporary(dir, TMP_PREFIX, prep.next.as_bytes())?;
    #[cfg(test)]
    BEFORE_SWAP.with(|f| f.take().map(|f| f()));
    match read_current_inspect(dir, uid) {
        Ok(CurrentSettings::InvalidContent) => place(dir, &tmp, || swap_invalid(dir, |name| rename_in(dir, &tmp, name))).map(|()| Some(true)),
        other => {
            unlink_temporary(dir, &tmp);
            other.map(|_| None)
        }
    }
}

/// Moves the invalid `settings.conf` to `settings.conf.invalid` and calls `place_new` with the free name; moves it back when
/// that fails.
fn swap_invalid(dir: &OwnedFd, place_new: impl FnOnce(&CStr) -> io::Result<()>) -> io::Result<()> {
    let (name, invalid) = (cstr(FILE_NAME), cstr(INVALID_NAME));
    rename_in(dir, &name, &invalid)?;
    place_new(&name).inspect_err(|_| {
        // Nothing more can be done when this fails too; the content is still there under the other name.
        let _ = rename_in(dir, &invalid, &name);
    })
}

/// Applies `changes` to `settings.conf` inside `dir_fd` ONLY if `settings.conf` already exists (missing file stays missing).
pub(crate) fn write_in_dir_if_exists(dir: &OwnedFd, uid: u32, changes: &[(&str, u32)]) -> Result<bool, WriteError> {
    update(dir, uid, changes, false, "")
}

/// Applies `changes` to `settings.conf` inside an already verified `dir_fd`; the result is that of [`write_reporting`]. `in_use`: what a file with
/// invalid content is replaced by, before `changes`. Without `create` a missing file stays missing.
fn update(dir: &OwnedFd, uid: u32, changes: &[(&str, u32)], create: bool, in_use: &str) -> Result<bool, WriteError> {
    if changes.iter().any(|&(n, v)| !valid(n, v)) {
        return Err(WriteError::Invalid);
    }
    start_over(|| {
        let (current, move_invalid) = match read_current_inspect(dir, uid)? {
            CurrentSettings::Missing if !create => return Ok(Some(false)),
            CurrentSettings::Missing => (String::new(), false),
            CurrentSettings::Valid(text) => (text, false),
            CurrentSettings::InvalidContent => (in_use.to_owned(), true),
        };
        let next = apply(&current, changes);
        if next.len() as u64 > FILE_MAX || lines(&next).any(|l| l.len() > LINE_MAX) {
            return Err(WriteError::TooLarge);
        }
        commit_settings(dir, uid, &PreparedSettings { move_invalid, unchanged: !move_invalid && next == current, next })
    })
}

/// Runs `attempt` (read, change, [`commit_settings`]) again while it finds the file changed under it.
pub(crate) fn start_over(mut attempt: impl FnMut() -> Result<Option<bool>, WriteError>) -> Result<bool, WriteError> {
    for _ in 0..5 {
        if let Some(replaced) = attempt()? {
            return Ok(replaced);
        }
    }
    Err(WriteError::Io)
}

fn random64() -> io::Result<u64> {
    let mut b = [0u8; 8];
    // SAFETY: `b` is a valid buffer of the length given (getentropy takes at most 256 bytes).
    if unsafe { libc::getentropy(b.as_mut_ptr().cast(), b.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from_ne_bytes(b))
}

fn rename_in(dir: &OwnedFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: open directory descriptor, NUL-terminated names.
    if unsafe { libc::renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Temporary file (`<tmp_prefix>.<pid>.<rand64>.tmp`), `fsync`, `renameat` over `target`, `fsync` of the folder (§2.3 item 3).
pub(crate) fn replace_file(dir: &OwnedFd, target: &str, tmp_prefix: &str, bytes: &[u8]) -> Result<(), WriteError> {
    let tmp = write_temporary(dir, tmp_prefix, bytes)?;
    place(dir, &tmp, || rename_in(dir, &tmp, &cstr(target)))
}

/// Creates the temporary file with `bytes` in it, synced; returns its name. On failure it is unlinked.
fn write_temporary(dir: &OwnedFd, tmp_prefix: &str, bytes: &[u8]) -> Result<CString, WriteError> {
    let tmp = cstr(&format!("{tmp_prefix}.{}.{}.tmp", std::process::id(), random64().map_err(|_| WriteError::Io)?));
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: open directory descriptor, NUL-terminated name; the mode is the variadic third argument.
    let fd = owned(unsafe { libc::openat(dir.as_raw_fd(), tmp.as_ptr(), flags, 0o600 as libc::c_uint) }).map_err(|_| WriteError::Io)?;
    let mut f = std::fs::File::from(fd);
    if f.write_all(bytes).and_then(|()| f.sync_all()).is_err() {
        unlink_temporary(dir, &tmp);
        return Err(WriteError::Io);
    }
    Ok(tmp)
}

/// `tmp` is a name [`write_temporary`] created with `O_EXCL`.
fn unlink_temporary(dir: &OwnedFd, tmp: &CStr) {
    // SAFETY: open directory descriptor, NUL-terminated name.
    unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
}

/// Runs the renames that put `tmp` in place, then `fsync`s the folder; unlinks `tmp` when they fail.
fn place(dir: &OwnedFd, tmp: &CStr, renames: impl FnOnce() -> io::Result<()>) -> Result<(), WriteError> {
    if renames().is_err() {
        unlink_temporary(dir, tmp);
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
        // CandidateForward 1 and 0 round-trip through write_with -> read_hardened -> parse.
        put(&x, &[("CandidateForward", 1)]).unwrap();
        let (text, _) = crate::read_hardened(&conf(&x)).unwrap();
        assert!(parse(&text).candidate_forward);
        put(&x, &[("CandidateForward", 0)]).unwrap();
        let (text, _) = crate::read_hardened(&conf(&x)).unwrap();
        assert!(!parse(&text).candidate_forward);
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
        assert_eq!(read_current_inspect(&dir, euid() + 1).err(), Some(WriteError::NotOurs));
        assert!(matches!(read_current_inspect(&dir, euid()), Ok(CurrentSettings::Valid(ref t)) if t == "KeyScheme=0\n"));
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
        for c in [("KeyScheme", 3), ("PunctLayout", 4), ("Layout", 4), ("ShiftToggle", 2), ("CandidateForward", 2), ("Bogus", 0), ("Key\nScheme", 0), ("KeyScheme\n# x", 1), ("FuzzyFlags", 64)] {
            assert_eq!(put(&x, &[c]), Err(WriteError::Invalid), "{c:?}");
        }
        assert!(!x.join("bopomola").exists(), "refused before anything is created");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn open_config_dir_ro_never_creates_and_enforces_checks() {
        let x = scratch();
        // Missing XDG_CONFIG_HOME -> Ok(None), nothing created.
        let gone = x.join("gone");
        assert!(open_config_dir_ro_with(Some(gone.as_os_str()), None, euid()).unwrap().is_none());
        assert!(!gone.exists());
        // Existing XDG_CONFIG_HOME but missing bopomola -> Ok(None), nothing created.
        assert!(open_config_dir_ro_with(Some(x.as_os_str()), None, euid()).unwrap().is_none());
        assert!(!x.join("bopomola").exists());
        // HOME fallback: missing .config -> Ok(None), nothing created.
        assert!(open_config_dir_ro_with(None, Some(x.as_os_str()), euid()).unwrap().is_none());
        assert!(!x.join(".config").exists());
        // HOME fallback: .config exists, missing bopomola -> Ok(None), nothing created.
        std::fs::create_dir(x.join(".config")).unwrap();
        assert!(open_config_dir_ro_with(Some(OsStr::new("rel")), Some(x.as_os_str()), euid()).unwrap().is_none());
        assert!(!x.join(".config/bopomola").exists());
        // Neither usable (unset or relative) -> Err(NoFolder).
        assert_eq!(open_config_dir_ro_with(None, None, euid()).err(), Some(WriteError::NoFolder));
        assert_eq!(open_config_dir_ro_with(Some(OsStr::new("rel")), Some(OsStr::new("rel")), euid()).err(), Some(WriteError::NoFolder));
        // XDG_CONFIG_HOME is a regular file -> Err(UnsafeFolder).
        let reg = x.join("not-a-dir");
        std::fs::write(&reg, "x").unwrap();
        assert_eq!(open_config_dir_ro_with(Some(reg.as_os_str()), None, euid()).err(), Some(WriteError::UnsafeFolder));
        // bopomola is a symlink -> Err(UnsafeFolder).
        let real = x.join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, x.join("bopomola")).unwrap();
        assert_eq!(open_config_dir_ro_with(Some(x.as_os_str()), None, euid()).err(), Some(WriteError::UnsafeFolder));
        std::fs::remove_file(x.join("bopomola")).unwrap();
        // bopomola owned by another uid or group/other writable -> Err(UnsafeFolder).
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(open_config_dir_ro_with(Some(x.as_os_str()), None, euid() + 1).err(), Some(WriteError::UnsafeFolder));
        for bad_mode in [0o770, 0o702, 0o777] {
            std::fs::set_permissions(&b, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            assert_eq!(open_config_dir_ro_with(Some(x.as_os_str()), None, euid()).err(), Some(WriteError::UnsafeFolder), "{bad_mode:o}");
        }
        // Safe 0755 and 0700 succeed.
        for ok_mode in [0o755, 0o700] {
            std::fs::set_permissions(&b, std::fs::Permissions::from_mode(ok_mode)).unwrap();
            assert!(open_config_dir_ro_with(Some(x.as_os_str()), None, euid()).unwrap().is_some(), "{ok_mode:o}");
        }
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

#[cfg(test)]
mod hostile_tests {
    use super::*;
    use crate::test_support::{euid, hex, mkfifo, random_changes, random_text, scratch, Rng};
    use crate::{parse, read_hardened};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn put(xdg: &Path, changes: &[(&str, u32)]) -> Result<(), WriteError> {
        write_with(Some(xdg.as_os_str()), None, euid(), changes)
    }

    /// A fresh `XDG_CONFIG_HOME` holding `bopomola/settings.conf` with `bytes`; returns both paths.
    fn with_conf(tag: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
        let x = scratch(tag);
        std::fs::create_dir(x.join(DIR_NAME)).unwrap();
        let f = x.join(DIR_NAME).join(FILE_NAME);
        std::fs::write(&f, bytes).unwrap();
        (x, f)
    }

    fn no_temporary_file(dir: &Path) {
        for e in std::fs::read_dir(dir).unwrap() {
            assert!(!e.unwrap().file_name().to_string_lossy().ends_with(".tmp"), "a temporary file was left");
        }
    }

    #[test]
    fn what_sits_at_the_invalid_name_is_replaced_or_the_file_stays() {
        let bad = b"KeyScheme=0\n\0";
        // A folder with something in it cannot be replaced: nothing changes.
        let (x, f) = with_conf("inv-dir", bad);
        let inv = x.join(DIR_NAME).join(INVALID_NAME);
        std::fs::create_dir(&inv).unwrap();
        std::fs::write(inv.join("mine"), b"keep").unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1)]), Err(WriteError::Io));
        assert_eq!(std::fs::read(&f).unwrap(), bad);
        assert_eq!(std::fs::read(inv.join("mine")).unwrap(), b"keep");
        no_temporary_file(&x.join(DIR_NAME));
        std::fs::remove_dir_all(&inv).unwrap();
        // A symlink and a FIFO are replaced themselves, never followed.
        let target = x.join("target");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, &inv).unwrap();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert_eq!(std::fs::read(&inv).unwrap(), bad);
        std::fs::remove_file(&inv).unwrap();
        mkfifo(&inv);
        std::fs::write(&f, bad).unwrap();
        put(&x, &[("KeyScheme", 1)]).unwrap();
        assert_eq!(std::fs::read(&inv).unwrap(), bad);
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=1\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_file_repaired_while_its_replacement_is_written_is_kept() {
        let (x, f) = with_conf("repaired", b"KeyScheme=0\n\0");
        let inv = x.join(DIR_NAME).join(INVALID_NAME);
        let told = |c: &[(&str, u32)]| write_reporting_with(Some(x.as_os_str()), None, euid(), c);
        let repaired = f.clone();
        BEFORE_SWAP.with(|b| *b.borrow_mut() = Some(Box::new(move || std::fs::write(repaired, b"KeyScheme=1\nRerank=0\n").unwrap())));
        assert_eq!(told(&[("Prediction", 0)]), Ok(false));
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=1\nRerank=0\nPrediction=0\n");
        assert!(!inv.exists());
        no_temporary_file(&x.join(DIR_NAME));

        // Left as it is, it is replaced, and that is told.
        std::fs::write(&f, b"KeyScheme=0\n\0").unwrap();
        assert_eq!(told(&[("Prediction", 0)]), Ok(true));
        assert_eq!((std::fs::read(&f).unwrap(), std::fs::read(&inv).unwrap()), (b"Prediction=0\n".to_vec(), b"KeyScheme=0\n\0".to_vec()));
        assert_eq!(told(&[("Prediction", 1)]), Ok(false));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn the_settings_in_use_replace_invalid_content_only() {
        let (x, f) = with_conf("in-use", b"KeyScheme=2\n\0");
        let inv = x.join(DIR_NAME).join(INVALID_NAME);
        let keep = |c: &[(&str, u32)]| write_keeping_with(Some(x.as_os_str()), None, euid(), c, "# mine\nKeyScheme=0\nLayout=2\n");
        keep(&[("Rerank", 0)]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"# mine\nKeyScheme=0\nLayout=2\nRerank=0\n");
        assert_eq!(std::fs::read(&inv).unwrap(), b"KeyScheme=2\n\0");

        // The user repaired it meanwhile, it is valid, or there is none: only the change.
        std::fs::write(&f, b"\xFF").unwrap();
        let repaired = f.clone();
        BEFORE_SWAP.with(|b| *b.borrow_mut() = Some(Box::new(move || std::fs::write(repaired, b"KeyScheme=1\n").unwrap())));
        keep(&[("Rerank", 0)]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=1\nRerank=0\n");
        keep(&[("Rerank", 1)]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=1\nRerank=1\n");
        std::fs::remove_file(&f).unwrap();
        keep(&[("Rerank", 0)]).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"Rerank=0\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn an_invalid_file_comes_back_when_its_replacement_cannot_be_placed() {
        let bad = b"KeyScheme=0\n\0";
        let (x, f) = with_conf("inv-back", bad);
        let inv = x.join(DIR_NAME).join(INVALID_NAME);
        let dir = config_dir(Some(x.as_os_str()), None, euid()).unwrap();
        let tmp = write_temporary(&dir, TMP_PREFIX, b"KeyScheme=1\n").unwrap();
        let got = place(&dir, &tmp, || {
            swap_invalid(&dir, |_| {
                assert!(!f.exists() && inv.exists(), "moved aside by now");
                Err(io::Error::from_raw_os_error(libc::EIO))
            })
        });
        assert_eq!(got, Err(WriteError::Io));
        assert_eq!(std::fs::read(&f).unwrap(), bad);
        assert!(!inv.exists());
        no_temporary_file(&x.join(DIR_NAME));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_socket_in_place_of_the_file_is_refused() {
        let (x, f) = with_conf("sock", b"");
        std::fs::remove_file(&f).unwrap();
        let _l = std::os::unix::net::UnixListener::bind(&f).unwrap();
        let got = put(&x, &[("KeyScheme", 1)]);
        if cfg!(target_os = "linux") {
            assert_eq!(got, Err(WriteError::NotOurs));
        } else {
            // Opening a socket fails with another error number here.
            assert!(got.is_err());
        }
        use std::os::unix::fs::FileTypeExt;
        assert!(std::fs::symlink_metadata(&f).unwrap().file_type().is_socket());
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn odd_home_and_dot_config() {
        let ro = |h: &Path| open_config_dir_ro_with(None, Some(h.as_os_str()), euid());
        let wr = |h: &Path| write_with(None, Some(h.as_os_str()), euid(), &[("Rerank", 0)]);
        // `.config` is the user's own symlink: followed.
        let h = scratch("home-link");
        std::fs::create_dir(h.join("dotfiles")).unwrap();
        std::os::unix::fs::symlink(h.join("dotfiles"), h.join(".config")).unwrap();
        wr(&h).unwrap();
        assert_eq!(std::fs::read(h.join("dotfiles/bopomola/settings.conf")).unwrap(), b"Rerank=0\n");
        assert!(ro(&h).unwrap().is_some());
        // HOME itself through a symlink.
        let via = h.join("via");
        std::os::unix::fs::symlink(&h, &via).unwrap();
        wr(&via).unwrap();
        std::fs::remove_dir_all(&h).unwrap();
        // `.config` is a regular file.
        let h = scratch("home-file");
        std::fs::write(h.join(".config"), b"mine").unwrap();
        assert!(wr(&h).is_err() && ro(&h).is_err());
        assert_eq!(std::fs::read(h.join(".config")).unwrap(), b"mine");
        std::fs::remove_dir_all(&h).unwrap();
        // `.config` is a dangling symlink: nothing to read, and its target is not created.
        let h = scratch("home-dangling");
        std::os::unix::fs::symlink(h.join("gone"), h.join(".config")).unwrap();
        assert!(wr(&h).is_err() && matches!(ro(&h), Ok(None)));
        assert!(!h.join("gone").exists());
        std::fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn odd_config_home_paths() {
        let x = scratch("xdg");
        std::fs::create_dir(x.join("sub")).unwrap();
        let conf = x.join("bopomola/settings.conf");
        for (i, p) in [x.join("sub/..").into_os_string(), format!("{}///", x.display()).into()].into_iter().enumerate() {
            write_with(Some(&p), None, euid(), &[("KeyScheme", i as u32)]).unwrap();
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), format!("KeyScheme={i}\n"));
        }
        // Empty is unset: HOME is used.
        let h = scratch("xdg-home");
        write_with(Some(OsStr::new("")), Some(h.as_os_str()), euid(), &[("KeyScheme", 1)]).unwrap();
        assert!(h.join(".config/bopomola/settings.conf").exists());
        std::fs::remove_dir_all(&h).unwrap();
        // A NUL in the path, and a regular file in its place: an error, and HOME is not used instead.
        let h = scratch("xdg-nohome");
        let nul = [x.as_os_str().as_bytes(), b"\0x"].concat();
        std::fs::write(x.join("plain"), b"mine").unwrap();
        for p in [OsStr::from_bytes(&nul), x.join("plain").as_os_str()] {
            assert!(write_with(Some(p), Some(h.as_os_str()), euid(), &[("KeyScheme", 1)]).is_err());
        }
        assert!(std::fs::read_dir(&h).unwrap().next().is_none());
        assert_eq!(std::fs::read(x.join("plain")).unwrap(), b"mine");
        std::fs::remove_dir_all(&h).unwrap();
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn folder_modes() {
        let (x, f) = with_conf("dirmode", b"KeyScheme=0\n");
        let b = x.join(DIR_NAME);
        let set = |m: u32| std::fs::set_permissions(&b, std::fs::Permissions::from_mode(m)).unwrap();
        for (m, v) in [(0o1755, 1), (0o2755, 2)] {
            set(m);
            assert_eq!(put(&x, &[("KeyScheme", v)]), Ok(()), "{m:o}");
        }
        set(0o722);
        assert_eq!(put(&x, &[("KeyScheme", 0)]), Err(WriteError::UnsafeFolder));
        set(0o500);
        if euid() != 0 {
            assert_eq!(put(&x, &[("KeyScheme", 0)]), Err(WriteError::Io));
        }
        set(0o700);
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=2\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn the_size_limits_are_exact() {
        // The result is exactly 64 KiB, then one byte more.
        let added = "KeyScheme=1\n";
        for (over, want) in [(0, Ok(())), (1, Err(WriteError::TooLarge))] {
            let mut body = "#".repeat(99);
            body.push('\n');
            let mut body = body.repeat(FILE_MAX as usize / 100);
            while body.len() + added.len() > FILE_MAX as usize + over {
                body.remove(0);
            }
            while body.len() + added.len() < FILE_MAX as usize + over {
                body.insert(0, '#');
            }
            let (x, f) = with_conf("size", body.as_bytes());
            assert_eq!(put(&x, &[("KeyScheme", 1)]), want, "{over}");
            let len = std::fs::metadata(&f).unwrap().len();
            assert_eq!(len, if want.is_ok() { FILE_MAX } else { body.len() as u64 });
            std::fs::remove_dir_all(&x).unwrap();
        }
        // A line that is not changed: 256 bytes pass, 257 do not.
        for (n, want) in [(LINE_MAX, Ok(())), (LINE_MAX + 1, Err(WriteError::TooLarge))] {
            let text = format!("{}\n", "#".repeat(n));
            let (x, f) = with_conf("line", text.as_bytes());
            assert_eq!(put(&x, &[("KeyScheme", 1)]), want, "{n}");
            assert!(std::fs::read_to_string(&f).unwrap().starts_with(&text));
            std::fs::remove_dir_all(&x).unwrap();
        }
    }

    #[test]
    fn two_writers_never_leave_a_broken_file() {
        const WRITES: u32 = 100;
        let (x, f) = with_conf("two", b"KeyScheme=0\nRerankLevel=0\n");
        let written = std::thread::scope(|s| {
            let writer = |name: &'static str| {
                let x = &x;
                // Another writer's rename between the open and the checks is waited for; an attempt that still fails changes nothing.
                move || (0..WRITES).filter(|i| put(x, &[(name, i % 3)]).is_ok()).count()
            };
            let hs = [s.spawn(writer("KeyScheme")), s.spawn(writer("RerankLevel"))];
            while hs.iter().any(|h| !h.is_finished()) {
                if let Ok((text, _)) = read_hardened(&f) {
                    assert_eq!(text.lines().count(), 2, "{text:?}");
                    assert!(crate::lines(&text).all(|l| crate::entry(l).is_some_and(|(n, v)| valid(n, v))), "{text:?}");
                }
            }
            hs.map(|h| h.join().unwrap())
        });
        assert!(written.iter().all(|&n| n > WRITES as usize / 2), "{written:?}");
        no_temporary_file(&x.join(DIR_NAME));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn no_change_and_a_mixed_change() {
        let x = scratch("nochange");
        assert_eq!(put(&x, &[]), Ok(()));
        assert!(!x.join("bopomola/settings.conf").exists());
        // Nothing to change in a file the reader refuses: it still makes way for a new, empty one.
        let f = x.join("bopomola/settings.conf");
        std::fs::write(&f, b"\xFF").unwrap();
        assert_eq!(put(&x, &[]), Ok(()));
        assert_eq!(std::fs::read(&f).unwrap(), b"");
        assert_eq!(std::fs::read(x.join("bopomola/settings.conf.invalid")).unwrap(), b"\xFF");
        // One valid and one invalid change: neither is written.
        std::fs::write(&f, b"KeyScheme=0\n").unwrap();
        assert_eq!(put(&x, &[("KeyScheme", 1), ("Rerank", 2)]), Err(WriteError::Invalid));
        assert_eq!(std::fs::read(&f).unwrap(), b"KeyScheme=0\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn random_files_are_written_whole_or_not_at_all() {
        const SEED: u64 = 0x3817E;
        let mut rng = Rng(SEED);
        let (x, f) = with_conf("random", b"");
        let (mut ok, mut refused) = (0, 0);
        for round in 0..ROUNDS {
            let text = random_text(&mut rng);
            let changes = random_changes(&mut rng);
            std::fs::write(&f, &text).unwrap();
            let read = read_hardened(&f).unwrap().0;
            let at = || format!("seed {SEED:#x} round {round} changes {changes:?} text {}", hex(text.as_bytes()));
            match put(&x, &changes) {
                Ok(()) => {
                    ok += 1;
                    let now = read_hardened(&f).unwrap().0;
                    assert_eq!(now, apply(&read, &changes), "{}", at());
                    let _ = parse(&now);
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(e, WriteError::TooLarge, "{}", at());
                    assert_eq!(std::fs::read(&f).unwrap(), text.as_bytes(), "{}", at());
                }
            }
            no_temporary_file(&x.join(DIR_NAME));
        }
        assert!(ok > ROUNDS / 4 && refused > ROUNDS / 20, "{ok} {refused}");
        std::fs::remove_dir_all(&x).unwrap();
    }

    /// Every written round syncs the file and its folder, which takes milliseconds on a real disk.
    const ROUNDS: usize = 200;
}
