//! Hardened storage and reading of custom Double Pinyin scheme files (LINUX-W2-PARITY §3.2).
//!
//! Files live under the verified `$XDG_CONFIG_HOME/bopomola/` (or `$HOME/.config/bopomola/`) directory descriptor:
//! - `shuangpin-custom.dat`: raw scheme bytes (`1..=65536` bytes, mode `0600`), read by both `bopomola-engine` and `bopomola-settings`.
//! - `shuangpin-custom.name`: sanitized UTF-8 display name (`1..=128` bytes, no NUL, mode `0600`), read ONLY by `bopomola-settings`.
//!
//! R2: nothing here prints, and no error carries a path, file name, byte count, or OS errno.

use crate::write::{
    commit_settings, config_dir, cstr, fstatat_nofollow, open_config_dir_ro_with, owned, preflight_settings, replace_file, start_over,
    write_in_dir_if_exists,
};
use crate::{running_as_root, Stamp, WriteError};
use shanjie_win_proto::settings as ws;
use std::ffi::{CString, OsStr};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Stored custom Double Pinyin scheme file name inside `bopomola/`.
pub const CUSTOM_FILE_NAME: &str = "shuangpin-custom.dat";
/// Stored sanitized display name file inside `bopomola/` (UI only; never read by the engine).
pub const CUSTOM_NAME_FILE: &str = "shuangpin-custom.name";
/// Maximum valid scheme size (`SHANJIE_SHUANGPIN_MAX_BYTES` in `shanjie.h`).
pub const MAX_SCHEME_BYTES: usize = 65_536;
/// Maximum UTF-8 byte length of a sanitized custom display name.
pub const MAX_NAME_BYTES: usize = ws::SHUANGPIN_NAME_MAX_BYTES;

/// Why reading `shuangpin-custom.dat` failed. Fieldless (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ShuangpinReadError {
    /// Running as root or set-uid.
    Root,
    /// Neither `XDG_CONFIG_HOME` nor `HOME` is usable.
    NoFolder,
    /// Config directory failed safety checks (symlink, wrong owner, group/other writable).
    UnsafeFolder,
    /// Target file is not a regular single-link file owned by `euid` with `mode & 0o022 == 0`.
    UnsafeFile,
    /// File is empty or larger than the allowed bound.
    Size,
    /// File metadata changed while reading (torn read).
    Changed,
    /// System call failed.
    Io,
}

/// Why reading an import source file failed. Fieldless (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ImportReadError {
    /// Cannot open, not a regular file (directory, FIFO, device, socket), or read error.
    Unreadable,
    /// File is empty (`st_size == 0`, including `/proc` and `/sys` virtual files) or larger than 64 KiB.
    Size,
}

/// Why storing a custom Double Pinyin scheme failed. Fieldless (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StoreError {
    /// Running as root or set-uid.
    Root,
    /// Input bytes out of `1..=65536` or display name not already sanitized.
    Invalid,
    /// Config directory could not be found.
    NoFolder,
    /// Config directory failed safety checks.
    UnsafeFolder,
    /// Existing `.dat` or `.name` failed safety checks before write.
    UnsafeFile,
    /// `settings.conf` preflight or write failed.
    Settings(WriteError),
    /// System call failed.
    Io,
}

impl StoreError {
    /// The fixed line of the `settings.conf` failure behind this error; `None` when the scheme files are what failed.
    pub fn settings_message(self) -> Option<&'static str> {
        match self {
            StoreError::Settings(e) => Some(e.message()),
            _ => None,
        }
    }
}

/// Why resetting the custom Double Pinyin scheme failed. Fieldless (R2).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ResetError {
    /// Running as root or set-uid.
    Root,
    /// Neither `XDG_CONFIG_HOME` nor `HOME` is usable.
    NoFolder,
    /// Config directory failed safety checks.
    UnsafeFolder,
    /// `settings.conf` update failed (custom files left untouched).
    Settings(WriteError),
    /// System call failed.
    Io,
}

/// Outcome of a successful [`reset_custom_scheme`] call.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ResetOutcome {
    /// Settings reverted (or no settings file existed) and both `.dat` and `.name` are gone.
    Clean,
    /// Settings reverted to Microsoft (`0`), but at least one custom file could not be safely removed.
    SettingsResetFilesKept,
}

fn file_stat_ok(st: &libc::stat, uid: u32) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG && st.st_uid == uid && st.st_nlink == 1 && (st.st_mode & 0o022) == 0
}

fn map_ro_dir_err(e: WriteError) -> ShuangpinReadError {
    match e {
        WriteError::Root => ShuangpinReadError::Root,
        WriteError::NoFolder => ShuangpinReadError::NoFolder,
        WriteError::UnsafeFolder => ShuangpinReadError::UnsafeFolder,
        _ => ShuangpinReadError::Io,
    }
}

fn map_store_dir_err(e: WriteError) -> StoreError {
    match e {
        WriteError::Root => StoreError::Root,
        WriteError::NoFolder => StoreError::NoFolder,
        WriteError::UnsafeFolder => StoreError::UnsafeFolder,
        other => StoreError::Settings(other),
    }
}

fn map_reset_dir_err(e: WriteError) -> ResetError {
    match e {
        WriteError::Root => ResetError::Root,
        WriteError::NoFolder => ResetError::NoFolder,
        WriteError::UnsafeFolder => ResetError::UnsafeFolder,
        other => ResetError::Settings(other),
    }
}

/// Hardened read of `name` inside an already verified `dir_fd`:
/// `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, pre-read `fstat` (`S_IFREG`, `uid`, `nlink == 1`, `mode & 0o022 == 0`,
/// `1 <= size <= max_bytes`), bounded read of `max_bytes + 1`, and post-read `Stamp` equality check.
fn read_hardened_bytes_in_dir(dir: &OwnedFd, name: &str, uid: u32, max_bytes: usize) -> Result<Option<Vec<u8>>, ShuangpinReadError> {
    let cname = cstr(name);
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `dir` is an open directory descriptor; `cname` is NUL-terminated.
    let fd = match owned(unsafe { libc::openat(dir.as_raw_fd(), cname.as_ptr(), flags) }) {
        Ok(fd) => fd,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::ENOENT) => Ok(None),
                Some(libc::ELOOP) | Some(libc::ENXIO) => Err(ShuangpinReadError::UnsafeFile),
                _ => Err(ShuangpinReadError::Io),
            };
        }
    };
    let f = std::fs::File::from(fd);
    let md = f.metadata().map_err(|_| ShuangpinReadError::Io)?;
    if !md.is_file() || md.uid() != uid || md.nlink() != 1 || (md.mode() & 0o022) != 0 {
        return Err(ShuangpinReadError::UnsafeFile);
    }
    let max_u64 = max_bytes as u64;
    if md.size() == 0 || md.size() > max_u64 {
        return Err(ShuangpinReadError::Size);
    }
    let before = Stamp::of(&md);
    let mut bytes = Vec::with_capacity(md.size() as usize);
    (&f).take(max_u64 + 1).read_to_end(&mut bytes).map_err(|_| ShuangpinReadError::Io)?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(ShuangpinReadError::Size);
    }
    let after = f.metadata().map(|m| Stamp::of(&m)).map_err(|_| ShuangpinReadError::Io)?;
    if after != before {
        return Err(ShuangpinReadError::Changed);
    }
    Ok(Some(bytes))
}

/// Reads `$XDG_CONFIG_HOME/bopomola/shuangpin-custom.dat` (or `$HOME/.config/...`) with full security checks.
/// Used by both `bopomola-engine` and `bopomola-settings`.
pub fn read_custom_scheme() -> Result<Option<Vec<u8>>, ShuangpinReadError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    read_custom_scheme_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() })
}

/// [`read_custom_scheme`] with explicit `XDG_CONFIG_HOME`, `HOME`, and expected owner `uid`.
pub fn read_custom_scheme_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<Option<Vec<u8>>, ShuangpinReadError> {
    read_custom_scheme_inner(xdg, home, uid, running_as_root())
}

fn read_custom_scheme_inner(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, is_root: bool) -> Result<Option<Vec<u8>>, ShuangpinReadError> {
    if is_root {
        return Err(ShuangpinReadError::Root);
    }
    let Some(dir) = open_config_dir_ro_with(xdg, home, uid).map_err(map_ro_dir_err)? else {
        return Ok(None);
    };
    read_hardened_bytes_in_dir(&dir, CUSTOM_FILE_NAME, uid, MAX_SCHEME_BYTES)
}

/// Reads and re-sanitizes `shuangpin-custom.name` for `bopomola-settings` UI display. Never called by `bopomola-engine`.
pub fn read_custom_name() -> Option<String> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    read_custom_name_with(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() })
}

/// [`read_custom_name`] with explicit `XDG_CONFIG_HOME`, `HOME`, and expected owner `uid`.
pub fn read_custom_name_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Option<String> {
    read_custom_name_inner(xdg, home, uid, running_as_root())
}

fn read_custom_name_inner(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, is_root: bool) -> Option<String> {
    if is_root {
        return None;
    }
    let dir = open_config_dir_ro_with(xdg, home, uid).ok()??;
    let bytes = read_hardened_bytes_in_dir(&dir, CUSTOM_NAME_FILE, uid, MAX_NAME_BYTES).ok()??;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    ws::sanitize_shuangpin_custom_name(&text)
}

/// Reads a user-picked import source file with `O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY` (symlinks allowed to match macOS).
/// Enforces regular file (`S_IFREG`) and size `1..=65536` both before and after a bounded `65537`-byte read.
/// Extracts the display name strictly via `to_str()` (never `to_string_lossy()`) and `ws::sanitize_shuangpin_custom_name`.
pub fn read_import_source(path: &Path) -> Result<(Vec<u8>, Option<String>), ImportReadError> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| ImportReadError::Unreadable)?;
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY;
    // SAFETY: `cpath` is a valid NUL-terminated path.
    let fd = owned(unsafe { libc::open(cpath.as_ptr(), flags) }).map_err(|_| ImportReadError::Unreadable)?;
    let f = std::fs::File::from(fd);
    let md = f.metadata().map_err(|_| ImportReadError::Unreadable)?;
    if !md.is_file() {
        return Err(ImportReadError::Unreadable);
    }
    let max_u64 = MAX_SCHEME_BYTES as u64;
    if md.size() == 0 || md.size() > max_u64 {
        return Err(ImportReadError::Size);
    }
    let mut bytes = Vec::with_capacity(md.size() as usize);
    f.take(max_u64 + 1).read_to_end(&mut bytes).map_err(|_| ImportReadError::Unreadable)?;
    if bytes.is_empty() || bytes.len() > MAX_SCHEME_BYTES {
        return Err(ImportReadError::Size);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(ws::sanitize_shuangpin_custom_name);
    Ok((bytes, name))
}

fn check_existing_regular_file(dir: &OwnedFd, name: &str, uid: u32) -> Result<(), StoreError> {
    let cname = cstr(name);
    match fstatat_nofollow(dir, &cname) {
        Ok(st) if file_stat_ok(&st, uid) => Ok(()),
        Ok(_) => Err(StoreError::UnsafeFile),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        Err(_) => Err(StoreError::Io),
    }
}

/// Preflights `.dat`, `.name`, and `settings.conf` inside a single verified `dir_fd`, then atomically writes
/// `.dat` -> `.name` (or unlinks `.name` when `None`) -> `settings.conf` (`ShuangpinScheme=2`, bumped `ShuangpinCustomGen`).
/// The caller must validate `bytes` with `shanjie_shuangpin_validate` before calling this function.
/// The result is that of [`crate::write_reporting`].
pub fn store_custom_scheme(bytes: &[u8], clean_name: Option<&str>) -> Result<bool, StoreError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    store_custom_scheme_inner(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() }, bytes, clean_name, running_as_root())
}

/// [`store_custom_scheme`] with explicit `XDG_CONFIG_HOME`, `HOME`, and expected owner `uid`.
pub fn store_custom_scheme_with(
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
    uid: u32,
    bytes: &[u8],
    clean_name: Option<&str>,
) -> Result<(), StoreError> {
    store_custom_scheme_inner(xdg, home, uid, bytes, clean_name, running_as_root()).map(|_| ())
}

fn store_custom_scheme_inner(
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
    uid: u32,
    bytes: &[u8],
    clean_name: Option<&str>,
    is_root: bool,
) -> Result<bool, StoreError> {
    if is_root {
        return Err(StoreError::Root);
    }
    if bytes.is_empty() || bytes.len() > MAX_SCHEME_BYTES {
        return Err(StoreError::Invalid);
    }
    if let Some(name) = clean_name {
        if ws::sanitize_shuangpin_custom_name(name).as_deref() != Some(name) {
            return Err(StoreError::Invalid);
        }
    }
    let dir = config_dir(xdg, home, uid).map_err(map_store_dir_err)?;
    // Full preflight before any disk write: unsafe `.dat`/`.name` or failing `settings.conf` leaves disk untouched.
    check_existing_regular_file(&dir, CUSTOM_FILE_NAME, uid)?;
    check_existing_regular_file(&dir, CUSTOM_NAME_FILE, uid)?;
    let preflight = || {
        preflight_settings(&dir, uid, |current| {
            let next_gen = crate::parse(current).shuangpin_custom_gen.wrapping_add(1).max(1);
            vec![(ws::VAL_SHUANGPIN_SCHEME, 2), (ws::VAL_SHUANGPIN_CUSTOM_GEN, next_gen)]
        })
    };
    let mut prep = Some(preflight().map_err(StoreError::Settings)?);

    replace_file(&dir, CUSTOM_FILE_NAME, ".shuangpin-custom", bytes).map_err(|_| StoreError::Io)?;
    if let Some(name) = clean_name {
        replace_file(&dir, CUSTOM_NAME_FILE, ".shuangpin-custom", name.as_bytes()).map_err(|_| StoreError::Io)?;
    } else {
        let cname = cstr(CUSTOM_NAME_FILE);
        // SAFETY: `dir` is an open directory descriptor; `cname` is NUL-terminated.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ENOENT) {
                return Err(StoreError::Io);
            }
        }
        // SAFETY: `dir` is an open directory descriptor.
        if unsafe { libc::fsync(dir.as_raw_fd()) } != 0 {
            return Err(StoreError::Io);
        }
    }
    start_over(|| {
        let prep = prep.take().map_or_else(preflight, Ok)?;
        commit_settings(&dir, uid, &prep)
    })
    .map_err(StoreError::Settings)
}

/// Resets `ShuangpinScheme=0` (keeping `ShuangpinCustomGen` and never creating missing dirs/files) and removes
/// verified `shuangpin-custom.dat` and `shuangpin-custom.name` inside a single read-only opened `dir_fd`.
/// The second value is that of [`crate::write_reporting`].
pub fn reset_custom_scheme() -> Result<(ResetOutcome, bool), ResetError> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    // SAFETY: geteuid has no preconditions and cannot fail.
    reset_custom_scheme_inner(xdg.as_deref(), home.as_deref(), unsafe { libc::geteuid() }, running_as_root())
}

/// [`reset_custom_scheme`] with explicit `XDG_CONFIG_HOME`, `HOME`, and expected owner `uid`.
pub fn reset_custom_scheme_with(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32) -> Result<ResetOutcome, ResetError> {
    reset_custom_scheme_inner(xdg, home, uid, running_as_root()).map(|(outcome, _)| outcome)
}

fn reset_custom_scheme_inner(xdg: Option<&OsStr>, home: Option<&OsStr>, uid: u32, is_root: bool) -> Result<(ResetOutcome, bool), ResetError> {
    if is_root {
        return Err(ResetError::Root);
    }
    let Some(dir) = open_config_dir_ro_with(xdg, home, uid).map_err(map_reset_dir_err)? else {
        return Ok((ResetOutcome::Clean, false));
    };
    // Update `settings.conf` first (only if it exists); if that fails, leave custom files untouched.
    let replaced = write_in_dir_if_exists(&dir, uid, &[(ws::VAL_SHUANGPIN_SCHEME, 0)]).map_err(ResetError::Settings)?;

    let mut all_removed = true;
    let mut unlinked_any = false;
    for name in [CUSTOM_FILE_NAME, CUSTOM_NAME_FILE] {
        let cname = cstr(name);
        match fstatat_nofollow(&dir, &cname) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
            Ok(st) if file_stat_ok(&st, uid) => {
                // SAFETY: `dir` is an open directory descriptor; `cname` is NUL-terminated.
                if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } == 0 {
                    unlinked_any = true;
                } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
                    all_removed = false;
                }
            }
            _ => {
                all_removed = false;
            }
        }
    }
    if unlinked_any {
        // SAFETY: `dir` is an open directory descriptor.
        if unsafe { libc::fsync(dir.as_raw_fd()) } != 0 {
            all_removed = false;
        }
    }
    Ok((if all_removed { ResetOutcome::Clean } else { ResetOutcome::SettingsResetFilesKept }, replaced))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse, FILE_MAX};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    const SAMPLE_SCHEME: &[u8] = r#"{"format":"shanjie.shuangpin.v1","initials":{"q":"ㄅ"},"zero_starts":["o"],"pairs":{"q;":["ㄅㄧㄥ"]}}"#.as_bytes();

    fn scratch() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("bopomola-sf-sp-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        d
    }

    fn euid() -> u32 {
        // SAFETY: no preconditions.
        unsafe { libc::geteuid() }
    }

    #[test]
    fn a_replaced_settings_file_is_told_and_a_repaired_one_is_kept() {
        let x = scratch();
        std::fs::create_dir(x.join("bopomola")).unwrap();
        let conf = x.join("bopomola").join(crate::FILE_NAME);
        let store = || store_custom_scheme_inner(Some(x.as_os_str()), None, euid(), SAMPLE_SCHEME, None, false);
        let reset = || reset_custom_scheme_inner(Some(x.as_os_str()), None, euid(), false);
        let read = || std::fs::read_to_string(&conf).unwrap();

        assert_eq!(store(), Ok(false), "a new file replaces nothing");
        std::fs::write(&conf, b"KeyScheme=0\n\0").unwrap();
        assert_eq!(store(), Ok(true));
        std::fs::write(&conf, b"KeyScheme=0\n\0").unwrap();
        assert_eq!(reset(), Ok((ResetOutcome::Clean, true)));
        assert_eq!(read(), "ShuangpinScheme=0\n");

        // Repaired while the new file is written: the plan is made again from what is there now.
        for by_store in [true, false] {
            std::fs::write(&conf, b"KeyScheme=0\n\0").unwrap();
            let repaired = conf.clone();
            crate::write::BEFORE_SWAP
                .with(|b| *b.borrow_mut() = Some(Box::new(move || std::fs::write(repaired, "KeyScheme=1\nShuangpinScheme=1\nShuangpinCustomGen=7\n").unwrap())));
            if by_store {
                assert_eq!(store(), Ok(false));
                assert_eq!(read(), "KeyScheme=1\nShuangpinScheme=2\nShuangpinCustomGen=8\n");
            } else {
                assert_eq!(reset(), Ok((ResetOutcome::Clean, false)));
                assert_eq!(read(), "KeyScheme=1\nShuangpinScheme=0\nShuangpinCustomGen=7\n");
            }
        }
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn read_custom_scheme_and_name_enforce_hardening() {
        let x = scratch();
        // Missing dir -> Ok(None) / None without creating anything.
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(None));
        assert_eq!(read_custom_name_with(Some(x.as_os_str()), None, euid()), None);
        assert!(!x.join("bopomola").exists());

        // Safe 0755 dir, test file permission bits 0660 / 0666 refused, 0600 / 0644 accepted.
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dat = b.join(CUSTOM_FILE_NAME);
        let name = b.join(CUSTOM_NAME_FILE);

        std::fs::write(&dat, SAMPLE_SCHEME).unwrap();
        std::fs::write(&name, "my\u{202E}scheme\x07.json").unwrap();
        for bad_mode in [0o660, 0o666, 0o602] {
            std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            std::fs::set_permissions(&name, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ShuangpinReadError::UnsafeFile), "{bad_mode:o}");
            assert_eq!(read_custom_name_with(Some(x.as_os_str()), None, euid()), None, "{bad_mode:o}");
        }
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(Some(SAMPLE_SCHEME.to_vec())));
        assert_eq!(read_custom_name_with(Some(x.as_os_str()), None, euid()).as_deref(), Some("myscheme.json"));

        // Hard link refused.
        let hard = x.join("hard.dat");
        std::fs::hard_link(&dat, &hard).unwrap();
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ShuangpinReadError::UnsafeFile));
        std::fs::remove_file(&hard).unwrap();

        // Wrong owner refused (simulated via uid + 1 on dir_fd directly).
        let dir = open_config_dir_ro_with(Some(x.as_os_str()), None, euid()).unwrap().unwrap();
        assert_eq!(read_hardened_bytes_in_dir(&dir, CUSTOM_FILE_NAME, euid() + 1, MAX_SCHEME_BYTES), Err(ShuangpinReadError::UnsafeFile));
        assert_eq!(read_hardened_bytes_in_dir(&dir, CUSTOM_NAME_FILE, euid() + 1, MAX_NAME_BYTES), Err(ShuangpinReadError::UnsafeFile));
        drop(dir);

        // Symlink refused.
        let target = x.join("target.dat");
        std::fs::write(&target, SAMPLE_SCHEME).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&dat).unwrap();
        std::os::unix::fs::symlink(&target, &dat).unwrap();
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ShuangpinReadError::UnsafeFile));
        std::fs::remove_file(&dat).unwrap();

        // 0 bytes and 65537 bytes refused.
        std::fs::write(&dat, b"").unwrap();
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ShuangpinReadError::Size));
        std::fs::write(&dat, vec![b'a'; MAX_SCHEME_BYTES + 1]).unwrap();
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ShuangpinReadError::Size));

        // `.name` containing NUL returns None.
        std::fs::write(&name, b"good\0bad.json").unwrap();
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_custom_name_with(Some(x.as_os_str()), None, euid()), None);

        // Root / set-uid fail-closed.
        assert_eq!(read_custom_scheme_inner(Some(x.as_os_str()), None, euid(), true), Err(ShuangpinReadError::Root));
        assert_eq!(read_custom_name_inner(Some(x.as_os_str()), None, euid(), true), None);

        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn read_import_source_checks_types_sizes_symlinks_and_names() {
        let x = scratch();
        // Valid file and symlink to valid file.
        let src = x.join("微軟\u{202E}自訂.json");
        std::fs::write(&src, SAMPLE_SCHEME).unwrap();
        let (bytes, name) = read_import_source(&src).unwrap();
        assert_eq!(bytes, SAMPLE_SCHEME);
        assert_eq!(name.as_deref(), Some("微軟自訂.json"));

        let link = x.join("dotfile-link.json");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        let (lbytes, lname) = read_import_source(&link).unwrap();
        assert_eq!(lbytes, SAMPLE_SCHEME);
        assert_eq!(lname.as_deref(), Some("dotfile-link.json"));

        // Non-UTF-8 filename -> None display name (never lossy).
        let raw_name = OsStr::from_bytes(b"bad\xFFname.json");
        let non_utf8 = x.join(raw_name);
        if std::fs::write(&non_utf8, SAMPLE_SCHEME).is_ok() {
            let (nbytes, nname) = read_import_source(&non_utf8).unwrap();
            assert_eq!(nbytes, SAMPLE_SCHEME);
            assert_eq!(nname, None);
        }

        // Empty (0 B) and oversize (65537 B) refused with Size.
        let empty = x.join("empty.json");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(read_import_source(&empty), Err(ImportReadError::Size));
        let big = x.join("big.json");
        std::fs::write(&big, vec![b'x'; MAX_SCHEME_BYTES + 1]).unwrap();
        assert_eq!(read_import_source(&big), Err(ImportReadError::Size));

        // Directory, FIFO, /dev/null refused.
        assert_eq!(read_import_source(&x), Err(ImportReadError::Unreadable));
        let fifo = x.join("src.fifo");
        let cfifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(cfifo.as_ptr(), 0o600) }, 0);
        assert_eq!(read_import_source(&fifo), Err(ImportReadError::Unreadable));
        assert_eq!(read_import_source(Path::new("/dev/null")), Err(ImportReadError::Unreadable));

        // Linux /proc/self/stat (st_size == 0) refused.
        #[cfg(target_os = "linux")]
        assert_eq!(read_import_source(Path::new("/proc/self/stat")), Err(ImportReadError::Size));

        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn store_custom_scheme_preflights_before_touching_disk_and_bumps_gen() {
        let x = scratch();
        // Root refused.
        assert_eq!(store_custom_scheme_inner(Some(x.as_os_str()), None, euid(), SAMPLE_SCHEME, Some("a.json"), true), Err(StoreError::Root));
        // Unsanitized name refused.
        assert_eq!(store_custom_scheme_with(Some(x.as_os_str()), None, euid(), SAMPLE_SCHEME, Some("a/b.json")), Err(StoreError::Invalid));
        assert_eq!(store_custom_scheme_with(Some(x.as_os_str()), None, euid(), b"", Some("a.json")), Err(StoreError::Invalid));

        // First clean import: creates dir, writes .dat (0600), .name (0600), and settings.conf (ShuangpinScheme=2, ShuangpinCustomGen=1).
        store_custom_scheme_with(Some(x.as_os_str()), None, euid(), SAMPLE_SCHEME, Some("first.json")).unwrap();
        let b = x.join("bopomola");
        let dat = b.join(CUSTOM_FILE_NAME);
        let name = b.join(CUSTOM_NAME_FILE);
        let conf = b.join("settings.conf");
        assert_eq!(std::fs::read(&dat).unwrap(), SAMPLE_SCHEME);
        assert_eq!(std::fs::symlink_metadata(&dat).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&name).unwrap(), "first.json");
        assert_eq!(std::fs::symlink_metadata(&name).unwrap().mode() & 0o777, 0o600);
        let s = parse(&std::fs::read_to_string(&conf).unwrap());
        assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (2, 1));

        // Preflight failure 1: settings.conf is a symlink -> returns Err, existing .dat untouched.
        let other_payload = b"{\"format\":\"shanjie.shuangpin.v1\",\"other\":true}";
        let real_conf = x.join("real.conf");
        std::fs::write(&real_conf, "ShuangpinScheme=2\nShuangpinCustomGen=1\n").unwrap();
        std::fs::remove_file(&conf).unwrap();
        std::os::unix::fs::symlink(&real_conf, &conf).unwrap();
        assert_eq!(
            store_custom_scheme_with(Some(x.as_os_str()), None, euid(), other_payload, Some("second.json")),
            Err(StoreError::Settings(WriteError::NotOurs))
        );
        assert_eq!(std::fs::read(&dat).unwrap(), SAMPLE_SCHEME, ".dat untouched on settings symlink failure");
        assert_eq!(std::fs::read_to_string(&name).unwrap(), "first.json");
        std::fs::remove_file(&conf).unwrap();

        // Preflight failure 2: settings.conf is just under 64 KiB so adding Shuangpin keys exceeds FILE_MAX -> .dat untouched.
        let line = "#".repeat(200) + "\n";
        let big = line.repeat(FILE_MAX as usize / line.len());
        std::fs::write(&conf, &big).unwrap();
        assert_eq!(
            store_custom_scheme_with(Some(x.as_os_str()), None, euid(), other_payload, Some("second.json")),
            Err(StoreError::Settings(WriteError::TooLarge))
        );
        assert_eq!(std::fs::read(&dat).unwrap(), SAMPLE_SCHEME, ".dat untouched on TooLarge failure");
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), big);

        // Restore normal settings.conf with gen=1, then test Preflight failure 3: .name is a symlink -> .dat untouched.
        std::fs::write(&conf, "ShuangpinScheme=2\nShuangpinCustomGen=1\n").unwrap();
        let target_name = x.join("name.target");
        std::fs::write(&target_name, "x").unwrap();
        std::fs::remove_file(&name).unwrap();
        std::os::unix::fs::symlink(&target_name, &name).unwrap();
        assert_eq!(
            store_custom_scheme_with(Some(x.as_os_str()), None, euid(), other_payload, Some("second.json")),
            Err(StoreError::UnsafeFile)
        );
        assert_eq!(std::fs::read(&dat).unwrap(), SAMPLE_SCHEME, ".dat untouched on .name symlink failure");
        std::fs::remove_file(&name).unwrap();

        // Second clean import with None name -> removes .name (already absent is ok), updates .dat, bumps gen to 2.
        std::fs::write(&name, "old.json").unwrap();
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600)).unwrap();
        store_custom_scheme_with(Some(x.as_os_str()), None, euid(), other_payload, None).unwrap();
        assert_eq!(std::fs::read(&dat).unwrap(), other_payload);
        assert!(!name.exists(), ".name unlinked when clean_name is None");
        let s2 = parse(&std::fs::read_to_string(&conf).unwrap());
        assert_eq!((s2.shuangpin_scheme, s2.shuangpin_custom_gen), (2, 2));

        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn reset_custom_scheme_respects_no_mkdir_no_new_conf_and_partial_failure() {
        let x = scratch();
        // Root refused.
        assert_eq!(reset_custom_scheme_inner(Some(x.as_os_str()), None, euid(), true), Err(ResetError::Root));

        // Missing bopomola dir -> Clean, does NOT create dir.
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(ResetOutcome::Clean));
        assert!(!x.join("bopomola").exists());

        // Dir exists without settings.conf -> removes .dat/.name and does NOT create settings.conf.
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dat = b.join(CUSTOM_FILE_NAME);
        let name = b.join(CUSTOM_NAME_FILE);
        let conf = b.join("settings.conf");
        std::fs::write(&dat, SAMPLE_SCHEME).unwrap();
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(ResetOutcome::Clean));
        assert!(!dat.exists());
        assert!(!conf.exists(), "settings.conf must not be created when absent");

        // Normal scenario with settings.conf: sets ShuangpinScheme=0, preserves ShuangpinCustomGen, deletes .dat and .name.
        store_custom_scheme_with(Some(x.as_os_str()), None, euid(), SAMPLE_SCHEME, Some("mine.json")).unwrap();
        assert_eq!(parse(&std::fs::read_to_string(&conf).unwrap()).shuangpin_custom_gen, 1);
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(ResetOutcome::Clean));
        let s = parse(&std::fs::read_to_string(&conf).unwrap());
        assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (0, 1));
        assert!(!dat.exists() && !name.exists());

        // .dat is a symlink: settings.conf still resets to 0, symlink is NOT removed, returns SettingsResetFilesKept.
        std::fs::write(&conf, "ShuangpinScheme=2\nShuangpinCustomGen=5\n").unwrap();
        let target = x.join("keep-me.dat");
        std::fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, &dat).unwrap();
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(ResetOutcome::SettingsResetFilesKept));
        let s = parse(&std::fs::read_to_string(&conf).unwrap());
        assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (0, 5));
        assert!(std::fs::symlink_metadata(&dat).unwrap().file_type().is_symlink(), "symlink refused and kept");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");

        // settings.conf write failure (symlink) returns Err and leaves safe .dat untouched.
        std::fs::remove_file(&dat).unwrap();
        std::fs::write(&dat, SAMPLE_SCHEME).unwrap();
        std::fs::set_permissions(&dat, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&conf).unwrap();
        std::os::unix::fs::symlink(&target, &conf).unwrap();
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ResetError::Settings(WriteError::NotOurs)));
        assert!(dat.exists(), ".dat untouched when settings.conf fails");

        std::fs::remove_dir_all(&x).unwrap();
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::*;
    use crate::test_support::{euid, hex, mkfifo, scratch, Rng};
    use crate::{parse, LINE_MAX};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const OLD: &[u8] = b"old scheme";

    fn put(p: &Path, bytes: &[u8]) {
        std::fs::write(p, bytes).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// A fresh `XDG_CONFIG_HOME` with a stored scheme, its name and a settings file; returns it and its `bopomola` folder.
    fn stored(tag: &str) -> (PathBuf, PathBuf) {
        let x = scratch(tag);
        let b = x.join("bopomola");
        std::fs::create_dir(&b).unwrap();
        put(&b.join(CUSTOM_FILE_NAME), OLD);
        put(&b.join(CUSTOM_NAME_FILE), b"old.json");
        put(&b.join("settings.conf"), b"ShuangpinScheme=2\nShuangpinCustomGen=4\n");
        (x, b)
    }

    fn remove(p: &Path) {
        if std::fs::symlink_metadata(p).unwrap().is_dir() { std::fs::remove_dir(p) } else { std::fs::remove_file(p) }.unwrap();
    }

    /// Replaces `p` with something the checks refuse.
    fn spoil(p: &Path, how: &str) {
        match how {
            "0666" => std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o666)).unwrap(),
            "hard link" => std::fs::hard_link(p, p.with_extension("hard")).unwrap(),
            "fifo" => {
                remove(p);
                mkfifo(p);
            }
            "folder" => {
                remove(p);
                std::fs::create_dir(p).unwrap();
            }
            _ => unreachable!(),
        }
    }

    fn no_temporary_file(dir: &Path) {
        for e in std::fs::read_dir(dir).unwrap() {
            assert!(!e.unwrap().file_name().to_string_lossy().ends_with(".tmp"), "a temporary file was left");
        }
    }

    #[test]
    fn special_files_in_place_of_the_scheme_are_refused_at_once() {
        let (x, b) = stored("sp-types");
        let (dat, name) = (b.join(CUSTOM_FILE_NAME), b.join(CUSTOM_NAME_FILE));
        let read = || (read_custom_scheme_with(Some(x.as_os_str()), None, euid()), read_custom_name_with(Some(x.as_os_str()), None, euid()));
        assert_eq!(read(), (Ok(Some(OLD.to_vec())), Some("old.json".into())));
        let t0 = Instant::now();
        for how in ["fifo", "folder"] {
            spoil(&dat, how);
            spoil(&name, how);
            assert_eq!(read(), (Err(ShuangpinReadError::UnsafeFile), None), "{how}");
        }
        remove(&dat);
        remove(&name);
        let _l = [&dat, &name].map(|p| std::os::unix::net::UnixListener::bind(p).unwrap());
        let (scheme, shown) = read();
        assert!(shown.is_none());
        if cfg!(target_os = "linux") {
            assert_eq!(scheme, Err(ShuangpinReadError::UnsafeFile));
        } else {
            // Opening a socket fails with another error number here.
            assert!(scheme.is_err());
        }
        assert!(t0.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn the_size_limits_and_names_nothing_can_be_made_of() {
        let (x, b) = stored("sp-size");
        for n in [1, MAX_SCHEME_BYTES] {
            put(&b.join(CUSTOM_FILE_NAME), &vec![b'a'; n]);
            assert_eq!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()).unwrap().unwrap().len(), n);
        }
        let name = |bytes: &[u8]| {
            put(&b.join(CUSTOM_NAME_FILE), bytes);
            read_custom_name_with(Some(x.as_os_str()), None, euid())
        };
        assert!(name(&[b'a'; MAX_NAME_BYTES]).is_some());
        for bad in [&[b'a'; MAX_NAME_BYTES + 1][..], b"\xFF", "\u{200B}\u{2060}".as_bytes(), b"..", b"a/b", b"a:b"] {
            assert_eq!(name(bad), None, "{}", hex(bad));
        }
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn odd_import_sources() {
        let x = scratch("sp-import");
        let full = x.join("full.json");
        std::fs::write(&full, vec![b'a'; MAX_SCHEME_BYTES]).unwrap();
        assert_eq!(read_import_source(&full).unwrap().0.len(), MAX_SCHEME_BYTES);
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, x.join(name)).unwrap();
            x.join(name)
        };
        mkfifo(&x.join("fifo"));
        let nul = PathBuf::from(OsStr::from_bytes(b"/tmp/a\0b"));
        for p in [nul, link(&x.join("loop"), "loop"), link(&x.join("fifo"), "to-fifo"), link(&x, "to-folder")] {
            assert_eq!(read_import_source(&p), Err(ImportReadError::Unreadable));
        }
        std::fs::write(x.join("locked"), b"a").unwrap();
        std::fs::set_permissions(x.join("locked"), std::fs::Permissions::from_mode(0)).unwrap();
        if euid() != 0 {
            assert_eq!(read_import_source(&x.join("locked")), Err(ImportReadError::Unreadable));
        }
        std::fs::write(x.join("a:b.json"), b"content").unwrap();
        assert_eq!(read_import_source(&x.join("a:b.json")), Ok((b"content".to_vec(), None)));
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn an_unsafe_existing_file_stops_the_import_before_anything_is_written() {
        for victim in [CUSTOM_FILE_NAME, CUSTOM_NAME_FILE] {
            for how in ["fifo", "0666", "hard link", "folder"] {
                let (x, b) = stored("sp-unsafe");
                spoil(&b.join(victim), how);
                let others: Vec<_> = [CUSTOM_FILE_NAME, CUSTOM_NAME_FILE, "settings.conf"].into_iter().filter(|n| *n != victim).map(|n| b.join(n)).collect();
                let before: Vec<_> = others.iter().map(|p| std::fs::read(p).unwrap()).collect();
                let got = store_custom_scheme_with(Some(x.as_os_str()), None, euid(), b"new scheme", Some("new.json"));
                assert_eq!(got, Err(StoreError::UnsafeFile), "{victim} {how}");
                assert_eq!(others.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), before, "{victim} {how}");
                no_temporary_file(&b);
                std::fs::remove_dir_all(&x).unwrap();
            }
        }
    }

    #[test]
    fn an_import_over_a_refused_settings_file_moves_it_aside() {
        let (x, b) = stored("sp-nul");
        let bad = b"ShuangpinCustomGen=9\n\0";
        put(&b.join("settings.conf"), bad);
        store_custom_scheme_with(Some(x.as_os_str()), None, euid(), b"new", None).unwrap();
        assert_eq!(std::fs::read(b.join("settings.conf.invalid")).unwrap(), bad);
        assert_eq!(std::fs::read(b.join("settings.conf")).unwrap(), b"ShuangpinScheme=2\nShuangpinCustomGen=1\n");
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn the_generation_after_odd_values() {
        for (conf, want, kept) in [
            ("ShuangpinCustomGen=4294967295\n", 1, ""),
            ("ShuangpinCustomGen=4294967296\n", 1, "ShuangpinCustomGen=4294967296\n"),
            ("ShuangpinCustomGen=5 # x\n", 1, "ShuangpinCustomGen=5 # x\n"),
            ("ShuangpinCustomGen=3\nShuangpinCustomGen=9\n", 10, "ShuangpinCustomGen=10\nShuangpinCustomGen=10\n"),
        ] {
            let (x, b) = stored("sp-gen");
            put(&b.join("settings.conf"), conf.as_bytes());
            store_custom_scheme_with(Some(x.as_os_str()), None, euid(), b"new", None).unwrap();
            let now = std::fs::read_to_string(b.join("settings.conf")).unwrap();
            assert_eq!(parse(&now).shuangpin_custom_gen, want, "{conf:?}");
            assert!(now.starts_with(kept), "{conf:?} {now:?}");
            std::fs::remove_dir_all(&x).unwrap();
        }
    }

    #[test]
    fn a_reset_keeps_what_it_may_not_remove() {
        for (victim, how) in [(CUSTOM_FILE_NAME, "fifo"), (CUSTOM_FILE_NAME, "hard link"), (CUSTOM_FILE_NAME, "0666"), (CUSTOM_NAME_FILE, "folder")] {
            let (x, b) = stored("sp-reset");
            spoil(&b.join(victim), how);
            assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Ok(ResetOutcome::SettingsResetFilesKept), "{victim} {how}");
            assert!(std::fs::symlink_metadata(b.join(victim)).is_ok());
            assert_eq!(parse(&std::fs::read_to_string(b.join("settings.conf")).unwrap()).shuangpin_scheme, 0);
            std::fs::remove_dir_all(&x).unwrap();
        }
        let (x, b) = stored("sp-reset-long");
        put(&b.join("settings.conf"), format!("{}\n", "#".repeat(LINE_MAX + 1)).as_bytes());
        assert_eq!(reset_custom_scheme_with(Some(x.as_os_str()), None, euid()), Err(ResetError::Settings(WriteError::TooLarge)));
        assert_eq!(std::fs::read(b.join(CUSTOM_FILE_NAME)).unwrap(), OLD);
        assert!(b.join(CUSTOM_NAME_FILE).exists());
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn a_failed_import_says_what_is_wrong_with_the_settings_file() {
        let (x, b) = stored("sp-why");
        put(&b.join("settings.conf"), format!("{}\n", "#".repeat(LINE_MAX + 1)).as_bytes());
        let e = store_custom_scheme_with(Some(x.as_os_str()), None, euid(), b"new", None).unwrap_err();
        assert_eq!(e.settings_message(), Some(WriteError::TooLarge.message()));
        assert_eq!(StoreError::UnsafeFile.settings_message(), None);
        std::fs::remove_dir_all(&x).unwrap();
    }

    #[test]
    fn random_schemes_come_back_as_they_were() {
        const SEED: u64 = 0x5C4E3E;
        // Each round syncs three files and their folder.
        const ROUNDS: usize = 60;
        let mut rng = Rng(SEED);
        let x = scratch("sp-random");
        let mut named = 0;
        for round in 0..ROUNDS {
            let n = if round % 10 == 0 { MAX_SCHEME_BYTES - rng.below(2) } else { 1 + rng.below(2_000) };
            let bytes = rng.bytes(n);
            let name = ws::sanitize_shuangpin_custom_name(&random_name(&mut rng));
            named += usize::from(name.is_some());
            store_custom_scheme_with(Some(x.as_os_str()), None, euid(), &bytes, name.as_deref()).unwrap();
            assert!(read_custom_scheme_with(Some(x.as_os_str()), None, euid()).unwrap().unwrap() == bytes, "seed {SEED:#x} round {round}");
            assert_eq!(read_custom_name_with(Some(x.as_os_str()), None, euid()), name, "seed {SEED:#x} round {round}");
        }
        assert!(named > ROUNDS / 5 && named < ROUNDS, "{named}");
        std::fs::remove_dir_all(&x).unwrap();
    }

    fn random_name(rng: &mut Rng) -> String {
        const CHARS: [char; 16] = ['a', 'Z', '.', '.', ' ', '\t', '\0', '字', '😀', '\u{200B}', '\u{202E}', '\u{FEFF}', '\u{2028}', '\u{3000}', 'é', '-'];
        let mut s: String = (0..rng.below(90)).map(|_| *rng.pick(&CHARS)).collect();
        if rng.below(5) == 0 {
            s.push(*rng.pick(&['/', '\\', ':']));
        }
        s
    }

    #[test]
    fn cleaning_a_clean_name_changes_nothing() {
        const SEED: u64 = 0xC1EA;
        let mut rng = Rng(SEED);
        let mut kept = 0;
        for round in 0..50_000 {
            let raw = random_name(&mut rng);
            let Some(clean) = ws::sanitize_shuangpin_custom_name(&raw) else { continue };
            kept += 1;
            let at = || format!("seed {SEED:#x} round {round} name {}", hex(raw.as_bytes()));
            assert!(clean.chars().count() <= ws::SHUANGPIN_NAME_MAX_CHARS && clean.len() <= MAX_NAME_BYTES, "{}", at());
            assert_eq!(ws::sanitize_shuangpin_custom_name(&clean).as_deref(), Some(clean.as_str()), "{}", at());
        }
        assert!(kept > 20_000, "{kept}");
    }
}
