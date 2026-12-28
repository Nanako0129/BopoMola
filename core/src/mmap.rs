//! Read-only file mapping primitives (docs/spec/decoder.md §3.5, docs/spec/semantic-rerank.md §2.2):
//! - `StagedMapped` -> `seal(self) -> Mapped`: consuming typestate for persistent read-only mappings, used in speed first
//!   (docs/spec/c-abi.md §5.6) by `tinylm.sjtl` (`tinylm.rs`), `lexicon-core.sjlx` (`lexbin.rs`) and the other model/index files listed below
//!   (`trigram::StagedBytes::open_staged_mode`, `predidx::open_mode`; kept as `BlockFile::from_mapped`). The loader validates
//!   and hashes the file through `&StagedMapped`, then calls `seal()`
//!   to close any staged descriptor/section handle and make a best-effort release of post-verification PTEs back to the
//!   OS page cache / Standby List while retaining clean pages in kernel cache.
//! - `open_regular_file` + `TempMapped`: in memory first, load-time temporary read-only mapping over an already-opened regular
//!   `File` used by the 8 block-cached model/index assets (`lexicon-core.sjlx`, `bigram.sjlm`, `bigram.sjli`, `classes.sjc`, `kn.sjkn`,
//!   `trigram*.sjt3`, `colloquial.sjlm`, `predidx-core.sjpi`). After validation, `TempMapped` is dropped (unmapping the VMA
//!   completely) and the exact same open `File` handle is handed to `block_cache::BlockFile`.
//!
//! One open, the checks on that same handle, then one mapping of exactly the length checked, so the file checked is the
//! file mapped. R2: errors carry a kind only; `seal()` is infallible and emits no logs or paths.
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
#[cfg(unix)]
use std::ptr::NonNull;

/// `O_NONBLOCK`: opening a FIFO for reading must not wait for a writer (it is rejected right after, as not a regular file).
#[cfg(target_os = "linux")]
pub(crate) const O_NONBLOCK: i32 = 0o4000;
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) const O_NONBLOCK: i32 = 0x0004; // macOS, iOS and the BSDs

// <sys/mman.h>: PROT_READ, PROT_WRITE and MAP_PRIVATE have the same values on macOS, iOS, BSDs, x86_64 Linux and aarch64 Linux (the generic values;
// this block is Unix only); `off_t` is 64 bits on all supported targets. std has no names for them and the crate has no libc dependency.
#[cfg(unix)]
const PROT_READ: i32 = 1;
#[cfg(unix)]
const PROT_WRITE: i32 = 2;
#[cfg(unix)]
const MAP_PRIVATE: i32 = 2;
#[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
const MAP_ANON: i32 = 0x1000;
/// Linux `MAP_ANONYMOUS`: `0x20` on generic Linux architectures (explicitly guarded so non-generic
/// arches such as `mips`/`mips64` = `0x0800` or `alpha` = `0x10` hit `compile_error!`).
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x",
    )
))]
const MAP_ANON: i32 = 0x20;
#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm",
                target_arch = "riscv64",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "s390x",
            )
        ),
    ))
))]
compile_error!("verify MAP_ANON ABI constant for this Unix target");
/// `mmap` returns this (all bits set), not null, on failure.
#[cfg(unix)]
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

/// Linux `MADV_DONTNEED`: `4` on generic Linux architectures (explicitly guarded so non-generic arches such as `alpha` = `6` cannot
/// silently pass the wrong constant). On a read-only `MAP_PRIVATE` file-backed mapping, `madvise(MADV_DONTNEED)` zaps PTEs immediately
/// while clean pages stay in the kernel Page Cache and reload from the file on next read.
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x",
        target_arch = "mips",
        target_arch = "mips64",
    )
))]
const MADV_DONTNEED: i32 = 4;

#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x",
        target_arch = "mips",
        target_arch = "mips64",
    ))
))]
compile_error!("verify MADV_DONTNEED ABI constant for this Linux target_arch");

#[cfg(unix)]
extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    #[cfg(target_os = "linux")]
    fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
}

#[cfg(all(test, not(target_os = "linux")))]
thread_local! {
    /// Test-only fault-injection flag: when set, the next `StagedMapped::seal()` simulates a remap failure (`MAP_FAILED` / `NULL`)
    /// so the map-new-first fallback path is exercised deterministically without UB.
    static INJECT_REMAP_FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, not(target_os = "linux")))]
fn take_remap_fail_for_test() -> bool {
    INJECT_REMAP_FAIL.with(|c| c.replace(false))
}

/// Why `StagedMapped::open_bounded` refused. `Io`: the file cannot be opened, is not a regular (disk) file, or the mapping failed; `Empty`: 0
/// bytes; `TooLarge`: over the caller's cap, or over `isize::MAX` (what a slice may span; on a 32-bit target a length that does not fit is refused
/// here, never truncated).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapError {
    Io,
    Empty,
    TooLarge,
}

/// The length checks of `open_bounded`, on the 64-bit length the file system reported: 0 is `Empty`, past `max` or past `isize::MAX` is
/// `TooLarge`; otherwise the length as `usize`. Separate so the bounds a host cannot make a file for (`isize::MAX`) are tested.
fn checked_len(len64: u64, max: Option<u64>) -> Result<usize, MapError> {
    if len64 == 0 {
        return Err(MapError::Empty);
    }
    if max.is_some_and(|m| len64 > m) {
        return Err(MapError::TooLarge);
    }
    let len = isize::try_from(len64).map_err(|_| MapError::TooLarge)?;
    usize::try_from(len).map_err(|_| MapError::TooLarge)
}

/// Opens `path` once with all SEC-05/07/R2 regular-file and length checks:
/// - Unix: `O_NONBLOCK` (so a FIFO does not block; stdlib sets `O_CLOEXEC`), `meta.is_file()`, and `checked_len`.
/// - Windows: `GENERIC_READ` with `FILE_SHARE_READ` only (non-inheritable handle), `meta.is_file()`,
///   `GetFileType == FILE_TYPE_DISK`, and `checked_len`.
/// No `O_NOFOLLOW`: development checkouts symlink model files.
#[cfg(unix)]
pub(crate) fn open_regular_file(path: &Path, max: Option<u64>) -> Result<(std::fs::File, usize), MapError> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(path).map_err(|_| MapError::Io)?;
    let meta = f.metadata().map_err(|_| MapError::Io)?;
    if !meta.is_file() {
        return Err(MapError::Io);
    }
    let len = checked_len(meta.len(), max)?;
    Ok((f, len))
}

/// Windows `open_regular_file`: preserves `FILE_SHARE_READ` and `FILE_TYPE_DISK` verification.
#[cfg(windows)]
pub(crate) fn open_regular_file(path: &Path, max: Option<u64>) -> Result<(std::fs::File, usize), MapError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_SHARE_READ, FILE_TYPE_DISK};
    let f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).map_err(|_| MapError::Io)?;
    let meta = f.metadata().map_err(|_| MapError::Io)?;
    let h = f.as_raw_handle();
    // SAFETY: `h` is the open handle owned by `f`.
    if !meta.is_file() || unsafe { GetFileType(h) } != FILE_TYPE_DISK {
        return Err(MapError::Io);
    }
    let len = checked_len(meta.len(), max)?;
    Ok((f, len))
}

/// Temporary read-only mapping over an already-opened regular `File` for load-time validation and hashing only.
/// Distinct from `StagedMapped`: neither `Send` nor `Sync` (raw pointer field), non-sealable (`SEC-BC-01`),
/// and `Drop` unmaps the view only without closing the caller's `File`.
pub(crate) struct TempMapped {
    ptr: *mut c_void,
    len: usize,
    /// Speed first (`from_block_file` over a whole-file mapping): a view into that mapping, kept alive by this reference and not unmapped here.
    keep: Option<std::sync::Arc<Mapped>>,
}

impl TempMapped {
    /// Maps `0..len` of an already-opened regular `file` read-only for validation before switching to `BlockFile`.
    /// Defensively rejects `len == 0` (`MapError::Empty`) and `len > isize::MAX as usize` (`MapError::TooLarge`).
    ///
    /// # Safety
    /// The file must not be truncated or rewritten in place while `TempMapped` is alive.
    #[cfg(unix)]
    pub(crate) unsafe fn from_open_file(file: &std::fs::File, len: usize) -> Result<TempMapped, MapError> {
        if len == 0 {
            return Err(MapError::Empty);
        }
        if len > isize::MAX as usize {
            return Err(MapError::TooLarge);
        }
        // SAFETY: `file` is a valid open descriptor and `0 < len <= isize::MAX`.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) };
        if ptr == MAP_FAILED || ptr.is_null() {
            return Err(MapError::Io);
        }
        Ok(TempMapped { ptr, len, keep: None })
    }

    /// Windows `TempMapped::from_open_file`: creates a read-only section for `len` bytes, maps one view, and
    /// immediately closes the section handle (the active view holds its own kernel reference). `Drop` unmaps the view only.
    ///
    /// # Safety
    /// As the Unix `from_open_file`.
    #[cfg(windows)]
    pub(crate) unsafe fn from_open_file(file: &std::fs::File, len: usize) -> Result<TempMapped, MapError> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY};
        if len == 0 {
            return Err(MapError::Empty);
        }
        if len > isize::MAX as usize {
            return Err(MapError::TooLarge);
        }
        let len64 = len as u64;
        let h = file.as_raw_handle();
        // SAFETY: `h` is a valid open read-only file handle; `len64` is non-zero and `<= isize::MAX`.
        let map = unsafe { CreateFileMappingW(h, std::ptr::null(), PAGE_READONLY, (len64 >> 32) as u32, len64 as u32, std::ptr::null()) };
        if map.is_null() {
            return Err(MapError::Io);
        }
        // SAFETY: `map` is a valid read-only section of `len` bytes.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, len) };
        // SAFETY: `map` is uniquely owned here and closed immediately once the view is created.
        let _ = unsafe { CloseHandle(map) };
        if view.Value.is_null() {
            return Err(MapError::Io);
        }
        Ok(TempMapped { ptr: view.Value, len, keep: None })
    }

    /// Transient load/startup-time direct read-only view over a validated `BlockFile`'s open
    /// regular `File` descriptor (unmapped immediately on `Drop`; `!Send + !Sync`).
    /// Mirrors `Lm::startup_view()` so one-shot startup/build sweeps read in-memory without
    /// populating or fragmenting the global `BlockCache`.
    /// A whole-file mapped `BlockFile` (speed first) gives a view into its own mapping, which the view keeps alive; nothing is mapped again.
    pub(crate) fn from_block_file(bf: &crate::block_cache::BlockFile) -> Option<TempMapped> {
        if let Some(m) = bf.mapped_arc() {
            return Some(TempMapped { ptr: m.as_ptr() as *mut c_void, len: m.len(), keep: Some(m.clone()) });
        }
        #[cfg(test)]
        if test_util::views_refused() {
            return None;
        }
        // SAFETY: `bf` holds the exact validated regular immutable file opened at load time under
        // the caller's no-in-place-mutation contract; `TempMapped` is `!Send + !Sync` and drops
        // with the load-time view that holds it, which borrows the owner of `bf`.
        unsafe { Self::from_open_file(bf.file_ref(), bf.len()) }.ok()
    }
}

impl Deref for TempMapped {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` readable bytes until `drop`; `0 < len <= isize::MAX`.
        unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }
}

impl Drop for TempMapped {
    fn drop(&mut self) {
        if self.keep.is_some() {
            return; // a view into a `Mapped` this does not own
        }
        // SAFETY: unmaps only the temporary mapping; never closes the caller's `File`.
        #[cfg(unix)]
        let _ = unsafe { munmap(self.ptr, self.len) };
        #[cfg(windows)]
        let _ = unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr })
        };
    }
}

/// RAII wrapper around a Windows file-mapping section handle (`CreateFileMappingW`) kept during `StagedMapped` verification so `seal()`
/// can remap the exact same section without re-opening the path, and any error or panic deterministically closes the handle.
#[cfg(windows)]
struct OwnedSection(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for OwnedSection {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid non-null section handle owned uniquely by `OwnedSection`.
        let _ = unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// A read-only mapping in its pre-seal verification/hashing phase (loading thread only; neither `Send` nor `Sync`).
///
/// The caller validates headers, invariants, and any file SHA-256 through `&StagedMapped`, then consumes it via `seal(self) -> Mapped`.
/// Rust's move semantics guarantee at compile time that no `&[u8]` derived from `StagedMapped` can outlive `seal()`, and that the long-lived
/// `Mapped` returned afterwards retains no open file descriptor or section handle (on Windows it keeps the checked `File` handle, `Mapped`).
pub(crate) struct StagedMapped {
    ptr: *mut c_void,
    len: usize,
    /// Apple/BSD: open file descriptor retained until `seal()` remaps the same inode and drops it.
    #[cfg(all(unix, not(target_os = "linux")))]
    file: std::fs::File,
    /// Windows: section handle retained until `seal()` maps a fresh view and closes it.
    #[cfg(windows)]
    section: OwnedSection,
    /// Windows: the checked `File` handle (`FILE_SHARE_READ` only), moved into the `Mapped` that `seal()` returns, so no other process can
    /// open the file for writing while it is mapped (MEM-MODE-SWITCH-1 §7 F2).
    #[cfg(windows)]
    file: std::fs::File,
}

impl StagedMapped {
    /// `open_bounded` without a cap (test-only uncapped helper): with no cap `TooLarge` can only mean past `isize::MAX`.
    ///
    /// # Safety
    /// As `open_bounded`.
    #[allow(dead_code)]
    pub(crate) unsafe fn open(path: &Path) -> Result<StagedMapped, MapError> {
        // SAFETY: the caller's promise, passed on.
        unsafe { Self::open_bounded(path, None) }
    }

    /// Maps the regular file at `path` read-only for verification before `seal()`. Opened once (Unix: `O_NONBLOCK`, so a FIFO does not block,
    /// and no `O_NOFOLLOW`: a development checkout links its model files; Windows: `GENERIC_READ` with `FILE_SHARE_READ` only), then that handle
    /// is checked (a regular file, on Windows also `FILE_TYPE_DISK`) and its 64-bit length bounded (`checked_len`) before anything is mapped;
    /// Windows maps exactly the checked length.
    ///
    /// # Safety
    /// The file must not be truncated or rewritten in place while the mapping (or the `Mapped` produced by `seal()`) is alive: a page past a new
    /// end is a SIGBUS, and bytes that change after the caller's parse checked them break the invariants its lookups rely on. Replacing the file
    /// by rename is fine (the mapping and same-inode `seal()` keep the old inode). Windows refuses deletion, truncation and replacement while a
    /// view exists, but not an in-place write by a process that opens the file for writing later; that stays the caller's promise.
    #[cfg(unix)]
    pub(crate) unsafe fn open_bounded(path: &Path, max: Option<u64>) -> Result<StagedMapped, MapError> {
        let (f, len) = open_regular_file(path, max)?;
        // SAFETY: a valid descriptor and a checked non-zero length.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, f.as_raw_fd(), 0) };
        if ptr == MAP_FAILED || ptr.is_null() {
            return Err(MapError::Io);
        }
        #[cfg(target_os = "linux")]
        {
            // Linux drops PTEs via `madvise(MADV_DONTNEED)` on the VMA, so the descriptor is closed immediately.
            drop(f);
            Ok(StagedMapped { ptr, len })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(StagedMapped { ptr, len, file: f })
        }
    }

    /// Windows: the same contract through a file mapping: `CreateFileMappingW(PAGE_READONLY)` of the checked length (high and low
    /// 32 bits) and `MapViewOfFile(FILE_MAP_READ)` of that many bytes. The section handle is wrapped in `OwnedSection` until `seal()`
    /// remaps and closes it; the `File` handle is kept and handed to the `Mapped`, which closes it after unmapping.
    ///
    /// # Safety
    /// As the Unix `open_bounded`.
    #[cfg(windows)]
    pub(crate) unsafe fn open_bounded(path: &Path, max: Option<u64>) -> Result<StagedMapped, MapError> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY};
        let (f, len) = open_regular_file(path, max)?;
        let len64 = len as u64;
        let h = f.as_raw_handle();
        // SAFETY: a valid read-only handle; the size is the checked non-zero length of the file; no name, default security.
        let map = unsafe { CreateFileMappingW(h, std::ptr::null(), PAGE_READONLY, (len64 >> 32) as u32, len64 as u32, std::ptr::null()) };
        if map.is_null() {
            return Err(MapError::Io);
        }
        let section = OwnedSection(map);
        // SAFETY: `section.0` is the mapping object just created, of `len` bytes; the view is exactly those bytes from offset 0.
        let view = unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            // `section` and `f` drop here and close their handles.
            return Err(MapError::Io);
        }
        Ok(StagedMapped { ptr: view.Value, len, section, file: f })
    }

    /// Consumes the staged mapping, closes any staged descriptor/section handle, makes a best-effort release of post-verification
    /// page-table entries back to the OS page cache / Standby List, and returns a valid immutable `Mapped` handle.
    ///
    /// Infallible and silent (Privacy R2: zero logs, paths, or errno): mapping validity and handle release are guaranteed, whereas
    /// resident-page reclamation is best-effort. On Linux, `madvise(MADV_DONTNEED)` failures (e.g. `EINVAL` on locked pages) are
    /// ignored while keeping the valid mapping; on Apple/BSD and Windows, the fresh view is mapped **first** while the old mapping
    /// stays live (SEC-RSS-01), and if remapping fails, the existing valid mapping is retained (without clearing its resident PTEs)
    /// while the descriptor/section handle is still closed.
    pub(crate) fn seal(self) -> Mapped {
        let me = ManuallyDrop::new(self);
        let old_ptr = me.ptr;
        let len = me.len;

        #[cfg(all(unix, not(target_os = "linux")))]
        {
            // SAFETY: `me` is wrapped in `ManuallyDrop`, so moving `me.file` out via `ptr::read` takes unique ownership once;
            // `file` is dropped at the end of this block in both success and fallback paths.
            let file = unsafe { std::ptr::read(&me.file) };
            #[cfg(test)]
            let injected_fail = take_remap_fail_for_test();
            #[cfg(not(test))]
            let injected_fail = false;
            // SAFETY: `file` is the exact open descriptor checked in `open_bounded`, with exact checked `len`.
            // Map-new-first while `old_ptr` is still live so a remap failure cannot leave a dangling pointer (SEC-RSS-01).
            let new_ptr = if injected_fail {
                MAP_FAILED
            } else {
                unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) }
            };
            let ptr = if new_ptr != MAP_FAILED && !new_ptr.is_null() && new_ptr != old_ptr {
                // SAFETY: `old_ptr` is live and non-overlapping with `new_ptr`; unmap it once.
                let _ = unsafe { munmap(old_ptr, len) };
                new_ptr
            } else {
                old_ptr
            };
            drop(file);
            Mapped { ptr, len }
        }

        #[cfg(target_os = "linux")]
        {
            // SAFETY: `old_ptr..old_ptr+len` is a valid read-only `MAP_PRIVATE` file-backed mapping;
            // `MADV_DONTNEED` zaps PTEs immediately while clean pages stay in the kernel Page Cache.
            let _ = unsafe { madvise(old_ptr, len, MADV_DONTNEED) };
            Mapped { ptr: old_ptr, len }
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Memory::{MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS};
            // SAFETY: `me` is wrapped in `ManuallyDrop`, so moving `me.section` out via `ptr::read` takes unique ownership once;
            // `section` is dropped (closing the handle) at the end of this block in both success and fallback paths.
            let section = unsafe { std::ptr::read(&me.section) };
            // SAFETY: as `section` above: `me` is `ManuallyDrop`, so `file` is moved out exactly once, into the returned `Mapped`.
            let file = unsafe { std::ptr::read(&me.file) };
            #[cfg(test)]
            let injected_fail = take_remap_fail_for_test();
            #[cfg(not(test))]
            let injected_fail = false;
            // SAFETY: `section.0` is the checked read-only section of `len` bytes.
            // Map-new-first while `old_ptr` is still live so a remap failure cannot leave a dangling pointer (SEC-RSS-01).
            let new_ptr = if injected_fail {
                std::ptr::null_mut()
            } else {
                unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, len).Value }
            };
            let ptr = if !new_ptr.is_null() {
                // SAFETY: `old_ptr` is live and non-overlapping with `new_ptr`; unmap it once.
                let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: old_ptr }) };
                new_ptr
            } else {
                old_ptr
            };
            drop(section);
            Mapped { ptr, len, _file: file }
        }
    }
}

impl Deref for StagedMapped {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` readable bytes until `seal` or `drop`; `len <= isize::MAX` (`checked_len`).
        unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }
}

impl Drop for StagedMapped {
    fn drop(&mut self) {
        // SAFETY: exactly the range `mmap` returned, unmapped once (`file` on Apple/BSD drops afterwards).
        #[cfg(unix)]
        let _ = unsafe { munmap(self.ptr, self.len) };
        // SAFETY: exactly the view `MapViewOfFile` returned, unmapped once (`section` drops afterwards).
        #[cfg(windows)]
        let _ = unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr })
        };
    }
}

/// A whole file mapped read-only, sealed after verification. The pages are clean file-backed pages: the system can drop them under memory
/// pressure and read them back, and they are not part of the process's phys_footprint (docs/spec/decoder.md §3.5).
/// Holds `{ ptr, len }` and no interior mutability; on Unix no file descriptor and no section handle. On Windows it also keeps the checked
/// `File` handle (`FILE_SHARE_READ` only) until it is dropped, after the view is unmapped, so the file cannot be opened for writing while it
/// is mapped (MEM-MODE-SWITCH-1 §7 F2). If the file is truncated or rewritten in place while it is mapped, reading a page past the new
/// end is a SIGBUS on Linux; the development Macs kept serving the old pages (measured, not promised by the system). The install paths
/// never do that (docs/spec/models.md §2.2): the macOS installer, scripts/install-ime.sh and the Homebrew cask replace the whole bundle by
/// rename; the Windows MSI first tries to end `shanjie-host.exe`, then renames a file still in use aside; Linux packages rename a new file in.
pub(crate) struct Mapped {
    ptr: *mut c_void,
    len: usize,
    #[cfg(windows)]
    _file: std::fs::File,
}

// SAFETY: this handle only reads, so sharing it between threads is a plain shared read; that the bytes stay the same is the
// caller's contract (`StagedMapped::open_bounded`: no in-place rewrite or truncation while mapped).
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Deref for Mapped {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` readable bytes until `drop`; `len <= isize::MAX` (`checked_len`).
        unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: exactly the range `mmap` returned, unmapped once.
        #[cfg(unix)]
        let _ = unsafe { munmap(self.ptr, self.len) };
        // SAFETY: exactly the view `MapViewOfFile` returned, unmapped once.
        #[cfg(windows)]
        let _ = unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr })
        };
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u32 {}
    impl Sealed for f32 {}
    impl Sealed for f64 {}
}

/// Sealed marker for element types whose all-zero bit pattern is valid (`AnonBuf` elements).
pub(crate) trait Zeroable: sealed::Sealed + Copy {
    #[cfg(not(unix))]
    const ZERO: Self;
}

impl Zeroable for u8 {
    #[cfg(not(unix))]
    const ZERO: Self = 0;
}
impl Zeroable for u32 {
    #[cfg(not(unix))]
    const ZERO: Self = 0;
}
impl Zeroable for f32 {
    #[cfg(not(unix))]
    const ZERO: Self = 0.0;
}
impl Zeroable for f64 {
    #[cfg(not(unix))]
    const ZERO: Self = 0.0;
}

/// Anonymous private RW buffer backed by `mmap(MAP_PRIVATE | MAP_ANON)` / `munmap` on Unix
/// (and an exact-sized `Box<[T]>` on non-Unix targets).
///
/// Bypasses system malloc deferred-reclaim rings (notably macOS `xzone_malloc`, where
/// `malloc_zone_pressure_relief` reclaims 0 bytes from `phys_footprint`) so dropping large
/// reclaimable or transient startup buffers returns 100% of their pages to the OS immediately.
#[cfg(unix)]
pub(crate) struct AnonBuf<T: Zeroable> {
    ptr: NonNull<T>,
    len: usize,
    byte_len: usize,
}

#[cfg(not(unix))]
pub(crate) struct AnonBuf<T: Zeroable> {
    buf: Box<[T]>,
}

impl<T: Zeroable> AnonBuf<T> {
    /// Allocate a demand-zeroed anonymous buffer of `len` elements.
    /// Returns `None` on byte-size overflow, `byte_len > isize::MAX`, or OS allocation failure.
    pub(crate) fn try_new_zeroed(len: usize) -> Option<AnonBuf<T>> {
        const {
            assert!(std::mem::align_of::<T>() <= 4096);
            assert!(std::mem::size_of::<T>() > 0);
        }
        let byte_len = len.checked_mul(std::mem::size_of::<T>())?;
        if byte_len > isize::MAX as usize {
            return None;
        }
        #[cfg(unix)]
        {
            if len == 0 {
                return Some(AnonBuf { ptr: NonNull::dangling(), len: 0, byte_len: 0 });
            }
            // SAFETY: anonymous private mapping (`fd = -1`, `off = 0`) with `0 < byte_len <= isize::MAX`.
            // Kernel returns page-aligned zeroed pages or `MAP_FAILED`.
            let raw = unsafe { mmap(std::ptr::null_mut(), byte_len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0) };
            if raw == MAP_FAILED || raw.is_null() {
                return None;
            }
            let ptr = NonNull::new(raw.cast::<T>())?;
            debug_assert_eq!(ptr.as_ptr() as usize % std::mem::align_of::<T>(), 0);
            Some(AnonBuf { ptr, len, byte_len })
        }
        #[cfg(not(unix))]
        {
            let mut v = Vec::new();
            v.try_reserve_exact(len).ok()?;
            v.resize(len, T::ZERO);
            Some(AnonBuf { buf: v.into_boxed_slice() })
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        #[cfg(unix)]
        {
            if self.len == 0 {
                return &[];
            }
            // SAFETY: `self.ptr` points to `self.len` initialized (`MAP_ANON` zeroed) elements of
            // `Zeroable` `T`, page-aligned (`align_of::<T>() <= 4096`), `byte_len <= isize::MAX`,
            // valid for `&self`.
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
        #[cfg(not(unix))]
        {
            &self.buf
        }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        #[cfg(unix)]
        {
            if self.len == 0 {
                return &mut [];
            }
            // SAFETY: exclusive `&mut self` access to `self.len` initialized page-aligned elements
            // of `Zeroable` `T`, `byte_len <= isize::MAX`.
            unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
        #[cfg(not(unix))]
        {
            &mut self.buf
        }
    }
}

impl<T: Zeroable> Deref for AnonBuf<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: Zeroable> DerefMut for AnonBuf<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

#[cfg(unix)]
impl<T: Zeroable> Drop for AnonBuf<T> {
    fn drop(&mut self) {
        if self.byte_len > 0 {
            // SAFETY: exact `(ptr, byte_len)` returned by `mmap`, unmapped once.
            let _ = unsafe { munmap(self.ptr.as_ptr().cast::<c_void>(), self.byte_len) };
        }
    }
}

// SAFETY: `AnonBuf<T>` owns its private anonymous mapping exclusively (matching `Box<[T]>`).
#[cfg(unix)]
unsafe impl<T: Zeroable + Send> Send for AnonBuf<T> {}
// SAFETY: `&AnonBuf<T>` permits shared read-only access to the owned slice (matching `Box<[T]>`).
#[cfg(unix)]
unsafe impl<T: Zeroable + Sync> Sync for AnonBuf<T> {}

#[cfg(test)]
pub(crate) mod test_util {
    thread_local! {
        static VIEWS_REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    /// Whether `refuse_views` is in force on this thread.
    pub(crate) fn views_refused() -> bool {
        VIEWS_REFUSED.with(|c| c.get())
    }
    /// Runs `f` with every load-time view over a cached file refused its mapping on this thread, as when the system has no room for one: the views
    /// then read through the block cache. The files' own checks at open map as always.
    pub(crate) fn refuse_views<T>(f: impl FnOnce() -> T) -> T {
        struct Back(bool);
        impl Drop for Back {
            fn drop(&mut self) {
                VIEWS_REFUSED.with(|c| c.set(self.0));
            }
        }
        let _back = Back(VIEWS_REFUSED.with(|c| c.replace(true)));
        f()
    }

    /// Shared macOS `proc_pid_rusage(RUSAGE_INFO_V4)` helper (`docs/spec/unsafe.md`).
    /// Strictly `target_os = "macos"` (not `target_vendor = "apple"`) so iOS `cargo check --lib --tests` stays clean.
    #[cfg(target_os = "macos")]
    fn macos_rusage_info_v4() -> [u64; 64] {
        const RUSAGE_INFO_V4: i32 = 4;
        extern "C" {
            fn getpid() -> i32;
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
        }
        // `rusage_info_v4` is 296 bytes (16-byte uuid + 35 u64s); 64 u64s = 512 bytes with 8-byte alignment.
        let mut buf = [0u64; 64];
        // SAFETY: `buf` is 8-byte aligned and larger than `sizeof(rusage_info_v4)`.
        let rc = unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, buf.as_mut_ptr()) };
        assert_eq!(rc, 0, "proc_pid_rusage(RUSAGE_INFO_V4) failed");
        buf
    }

    /// Current process resident size (`ri_resident_size`, byte offset 64 = `buf[8]`).
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_resident_bytes() -> u64 {
        macos_rusage_info_v4()[8]
    }

    /// Current process physical footprint (`ri_phys_footprint`, byte offset 72 = `buf[9]`, verified against `<sys/resource.h>`).
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_phys_footprint_bytes() -> u64 {
        macos_rusage_info_v4()[9]
    }

    /// Exact resident bytes (`Rss:`) for the VMA(s) overlapping `[ptr, ptr + len)` from `/proc/self/smaps`.
    #[cfg(target_os = "linux")]
    pub(crate) fn linux_vma_rss_bytes(ptr: *const u8, len: usize) -> u64 {
        let start = ptr as usize;
        let end = start + len;
        let smaps = std::fs::read_to_string("/proc/self/smaps").expect("read /proc/self/smaps");
        let mut in_vma = false;
        let mut rss_kib = 0u64;
        for line in smaps.lines() {
            if let Some(first) = line.split_whitespace().next() {
                if let Some((a, b)) = first.split_once('-') {
                    if let (Ok(v_start), Ok(v_end)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) {
                        in_vma = v_start < end && v_end > start;
                        continue;
                    }
                }
            }
            if in_vma {
                if let Some(rest) = line.strip_prefix("Rss:") {
                    if let Some(num) = rest.split_whitespace().next() {
                        if let Ok(kb) = num.parse::<u64>() {
                            rss_kib += kb;
                        }
                    }
                }
            }
        }
        rss_kib * 1024
    }

    /// Counts `(valid_pages, total_pages)` in the process Working Set across `[ptr, ptr + len)` via `K32QueryWorkingSetEx`.
    #[cfg(windows)]
    pub(crate) fn windows_working_set_valid_pages(ptr: *const u8, len: usize) -> (usize, usize) {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct WorkingSetExInfo {
            virtual_address: *mut c_void,
            virtual_attributes: usize,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn K32QueryWorkingSetEx(hprocess: HANDLE, pv: *mut c_void, cb: u32) -> i32;
        }

        let mut si = std::mem::MaybeUninit::<SYSTEM_INFO>::zeroed();
        // SAFETY: `si` points to a valid `SYSTEM_INFO`.
        let page = unsafe {
            GetSystemInfo(si.as_mut_ptr());
            si.assume_init().dwPageSize.max(4096) as usize
        };
        let base = (ptr as usize) & !(page - 1);
        let end = (ptr as usize + len).div_ceil(page) * page;
        let total = (end - base) / page;
        let mut info: Vec<WorkingSetExInfo> = (0..total)
            .map(|i| WorkingSetExInfo { virtual_address: (base + i * page) as *mut c_void, virtual_attributes: 0 })
            .collect();
        // SAFETY: `info` is a valid contiguous array of `WorkingSetExInfo`; `cb` is its exact byte length.
        let ok = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr() as *mut c_void,
                (info.len() * std::mem::size_of::<WorkingSetExInfo>()) as u32,
            )
        };
        assert_ne!(ok, 0, "K32QueryWorkingSetEx failed");
        let valid = info.iter().filter(|e| (e.virtual_attributes & 1) != 0).count();
        (valid, total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("shanjie-mmap-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mapped_layout_holds_no_fd_or_handle() {
        // Windows keeps the checked `File` handle on purpose (MEM-MODE-SWITCH-1 §7 F2); Unix holds no descriptor.
        #[cfg(not(windows))]
        assert_eq!(std::mem::size_of::<Mapped>(), 2 * std::mem::size_of::<usize>());
        #[cfg(windows)]
        assert_eq!(std::mem::size_of::<Mapped>(), 2 * std::mem::size_of::<usize>() + std::mem::size_of::<std::fs::File>());
        // `TempMapped`: the view and, over a speed-first `BlockFile`, an `Arc` of the `Mapped` it borrows (one pointer; no descriptor of its own).
        assert_eq!(std::mem::size_of::<TempMapped>(), 3 * std::mem::size_of::<usize>());
    }

    #[test]
    fn temp_mapped_from_open_file_drop_preserves_file_for_positioned_io() {
        let dir = temp_dir("temp-mapped");
        let path = dir.join("sample.bin");
        let payload: Vec<u8> = (0..16_384usize).map(|i| ((i * 41) ^ (i >> 4)) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let (file, len) = open_regular_file(&path, Some(payload.len() as u64)).unwrap();
        assert_eq!(len, payload.len());
        // SAFETY: invalid length 0 is rejected by `TempMapped::from_open_file` before any OS mapping call.
        assert_eq!(unsafe { TempMapped::from_open_file(&file, 0) }.err(), Some(MapError::Empty));
        // SAFETY: invalid length > `isize::MAX` is rejected by `TempMapped::from_open_file` before any OS mapping call.
        assert_eq!(
            unsafe { TempMapped::from_open_file(&file, (isize::MAX as usize).saturating_add(1)) }.err(),
            Some(MapError::TooLarge)
        );

        // SAFETY: `len` was checked on this exact open handle `file`, and the test never mutates or truncates `path` while `temp` is alive.
        let temp = unsafe { TempMapped::from_open_file(&file, len) }.unwrap();
        assert_eq!(&*temp, &payload[..]);
        drop(temp);

        // After `TempMapped` drops, the exact same `File` handle stays open and readable via positioned I/O.
        let mut buf = vec![0u8; payload.len()];
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut off = 0usize;
            while off < buf.len() {
                let n = file.read_at(&mut buf[off..], off as u64).unwrap();
                assert!(n > 0);
                off += n;
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut off = 0usize;
            while off < buf.len() {
                let n = file.seek_read(&mut buf[off..], off as u64).unwrap();
                assert!(n > 0);
                off += n;
            }
        }
        assert_eq!(buf, payload);

        drop(file);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn temp_mapped_no_fd_leak_across_512_open_and_failure_paths() {
        let dir = temp_dir("temp-fdleak");
        let ok = dir.join("ok.bin");
        let empty = dir.join("empty.bin");
        let missing = dir.join("missing.bin");
        let payload = b"temp-mapped-fd-leak-check";
        std::fs::write(&ok, payload).unwrap();
        std::fs::write(&empty, b"").unwrap();

        // 512 iterations (> macOS default RLIMIT_NOFILE = 256) covering both success drop and failure paths.
        for _ in 0..512 {
            let (f, len) = open_regular_file(&ok, Some(payload.len() as u64)).unwrap();
            // SAFETY: `len` was checked on this exact open handle `f`, and `ok` is immutable for the lifetime of `temp`.
            let temp = unsafe { TempMapped::from_open_file(&f, len) }.unwrap();
            assert_eq!(&*temp, payload);
            drop(temp);
            drop(f);

            assert_eq!(open_regular_file(&ok, Some(4)).err(), Some(MapError::TooLarge));
            assert_eq!(open_regular_file(&empty, None).err(), Some(MapError::Empty));
            assert_eq!(open_regular_file(&dir, None).err(), Some(MapError::Io));
            assert_eq!(open_regular_file(&missing, None).err(), Some(MapError::Io));
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// SEC-05, SEC-07: the length bounds (0 is `Empty`; past the cap or past `isize::MAX`, which no test host can make a file of, is `TooLarge`;
    /// at the cap it passes), then the handle checks on real files: a directory and a FIFO are `Io`, an empty file `Empty`, a sparse file over the cap
    /// `TooLarge`, and a symlink to a good file maps (no `O_NOFOLLOW`: a development checkout links its models), with the same bytes.
    #[test]
    fn mapped_open_bounded_validates_u64_and_isize_max_bounds() {
        assert_eq!(checked_len(0, None), Err(MapError::Empty));
        assert_eq!(checked_len(10, Some(9)), Err(MapError::TooLarge));
        assert_eq!(checked_len(9, Some(9)), Ok(9));
        assert_eq!(checked_len(isize::MAX as u64 + 1, None), Err(MapError::TooLarge));
        assert_eq!(checked_len(u64::MAX, None), Err(MapError::TooLarge));
        assert_eq!(checked_len(isize::MAX as u64, None), Ok(isize::MAX as usize));

        let dir = temp_dir("bounds");
        let ok = dir.join("ok.bin");
        std::fs::write(&ok, b"abcdef").unwrap();
        let open = |p: &Path, max: Option<u64>| unsafe { StagedMapped::open_bounded(p, max) }.map(|m| m.seal().to_vec());
        assert_eq!(open(&ok, Some(6)), Ok(b"abcdef".to_vec()), "at the cap");
        assert_eq!(open(&ok, Some(5)).err(), Some(MapError::TooLarge), "over the cap");
        assert_eq!(open(&dir, None).err(), Some(MapError::Io), "a directory");
        let empty = dir.join("empty.bin");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(open(&empty, None).err(), Some(MapError::Empty), "empty");
        // `open` (the n-gram files): the same checks with no cap.
        assert_eq!(unsafe { StagedMapped::open(&empty) }.err(), Some(MapError::Empty), "open: empty");
        assert_eq!(unsafe { StagedMapped::open(&dir) }.err(), Some(MapError::Io), "open: a directory");
        assert_eq!(unsafe { StagedMapped::open(&ok) }.map(|m| m.seal().to_vec()), Ok(b"abcdef".to_vec()), "open: no cap");
        let big = dir.join("big.bin");
        std::fs::File::create(&big).unwrap().set_len((64 << 20) + 1).unwrap();
        assert_eq!(open(&big, Some(64 << 20)).err(), Some(MapError::TooLarge), "sparse, over the cap");
        assert_eq!(open(&dir.join("missing"), None).err(), Some(MapError::Io), "missing");
        #[cfg(unix)]
        {
            let link = dir.join("link.bin");
            std::os::unix::fs::symlink(&ok, &link).unwrap();
            assert_eq!(open(&link, None), Ok(b"abcdef".to_vec()), "a symlink is followed");
            let fifo = dir.join("fifo");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success(), "mkfifo");
            assert_eq!(open(&fifo, None).err(), Some(MapError::Io), "a FIFO, refused without blocking");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staged_mapped_seal_byte_parity() {
        let dir = temp_dir("parity");
        let path = dir.join("data.bin");
        let payload: Vec<u8> = (0..131_072usize).map(|i| ((i * 73) ^ (i >> 5) ^ 0xA5) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let staged = unsafe { StagedMapped::open_bounded(&path, Some(payload.len() as u64)) }.unwrap();
        assert_eq!(staged.len(), payload.len());
        let sha_before = crate::eval::sha256(&staged);
        let mapped = staged.seal();
        assert_eq!(mapped.len(), payload.len());
        assert_eq!(crate::eval::sha256(&mapped), sha_before);
        assert_eq!(&*mapped, &payload[..]);
        drop(mapped);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn staged_mapped_same_inode_after_unlink_and_replace() {
        let dir = temp_dir("inode");
        let path = dir.join("target.bin");
        let orig = vec![0x11u8; 65_536];
        let replacement = vec![0xEEu8; 65_536];
        std::fs::write(&path, &orig).unwrap();
        let staged = unsafe { StagedMapped::open_bounded(&path, Some(orig.len() as u64)) }.unwrap();
        assert_eq!(&*staged, &orig[..]);
        // Unlink and recreate the path with completely different bytes before `seal()`.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &replacement).unwrap();
        let mapped = staged.seal();
        assert_eq!(mapped.len(), orig.len());
        assert_eq!(&*mapped, &orig[..], "seal() must remap the original inode, never re-open the path");
        drop(mapped);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staged_mapped_no_fd_or_handle_leak_on_drop_and_seal() {
        let dir = temp_dir("fdleak");
        let path = dir.join("small.bin");
        let data = b"fd-and-handle-leak-check-payload";
        std::fs::write(&path, data).unwrap();

        // (a) Open and drop without seal 512 times (exceeds macOS default soft RLIMIT_NOFILE = 256).
        for _ in 0..512 {
            let staged = unsafe { StagedMapped::open_bounded(&path, Some(data.len() as u64)) }.unwrap();
            assert_eq!(&*staged, data);
            drop(staged);
        }

        // (b) Open and seal 512 times while keeping all 512 `Mapped` instances alive simultaneously.
        let mut live = Vec::with_capacity(512);
        for _ in 0..512 {
            let staged = unsafe { StagedMapped::open_bounded(&path, Some(data.len() as u64)) }.unwrap();
            let mapped = staged.seal();
            assert_eq!(&*mapped, data);
            live.push(mapped);
        }
        for m in &live {
            assert_eq!(&**m, data);
        }
        drop(live);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn staged_mapped_remap_failure_keeps_old_mapping() {
        #[cfg(unix)]
        if std::env::var_os("SHANJIE_TEST_REMAP_FAIL_FD_CHILD").is_none() {
            let exe = std::env::current_exe().unwrap();
            let out = std::process::Command::new(exe)
                .args(["--exact", "mmap::tests::staged_mapped_remap_failure_keeps_old_mapping", "--test-threads=1", "--nocapture"])
                .env("SHANJIE_TEST_REMAP_FAIL_FD_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "isolated remap-failure fd-check child failed: status={:?}\nstdout:\n{}\nstderr:\n{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        #[cfg(unix)]
        let open_fd_count = || -> usize {
            std::fs::read_dir("/dev/fd").unwrap().count()
        };

        let dir = temp_dir("remap-fail");
        let path = dir.join("fallback.bin");
        let payload: Vec<u8> = (0..65_536usize).map(|i| (i.wrapping_mul(37) ^ 0x5A) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        #[cfg(unix)]
        let fds_before = open_fd_count();

        // Inject remap failure repeatedly (512x) to prove both fallback safety AND zero fd/handle leak on fallback.
        let mut live = Vec::with_capacity(64);
        for i in 0..512 {
            let staged = unsafe { StagedMapped::open_bounded(&path, Some(payload.len() as u64)) }.unwrap();
            let old_ptr = staged.ptr;
            INJECT_REMAP_FAIL.with(|c| c.set(true));
            let mapped = staged.seal();
            assert_eq!(mapped.ptr, old_ptr, "fallback must keep the original live mapping");
            assert_eq!(&*mapped, &payload[..]);
            if i < 64 {
                live.push(mapped);
            }
        }
        #[cfg(unix)]
        assert_eq!(open_fd_count(), fds_before, "remap-failure fallback must release every staged fd");
        for m in &live {
            assert_eq!(&**m, &payload[..]);
        }
        drop(live);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mapped_arc_concurrent_reads_after_seal() {
        let dir = temp_dir("concurrent");
        let path = dir.join("shared.bin");
        let payload: Vec<u8> = (0..262_144usize).map(|i| ((i * 29) ^ (i >> 3)) as u8).collect();
        let want = crate::eval::sha256(&payload);
        std::fs::write(&path, &payload).unwrap();
        let staged = unsafe { StagedMapped::open_bounded(&path, Some(payload.len() as u64)) }.unwrap();
        assert_eq!(crate::eval::sha256(&staged), want);
        let mapped = Arc::new(staged.seal());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let m = Arc::clone(&mapped);
                std::thread::spawn(move || {
                    for _ in 0..4 {
                        assert_eq!(crate::eval::sha256(&m), want);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        drop(mapped);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// OS-level residency drop verification across `seal()` on a 32 MiB file of non-zero bytes:
    /// - macOS (`target_os = "macos"`): isolated single-threaded child subprocess measuring `proc_pid_rusage(RUSAGE_INFO_V4)` `ri_resident_size`
    ///   (drops >= 16 MiB across `seal()`, jumps back >= 16 MiB on full re-read).
    /// - Linux (`target_os = "linux"`): `/proc/self/smaps` VMA `Rss:` drops from >= 28 MiB to < 1 MiB.
    /// - Windows (`windows`): `K32QueryWorkingSetEx` valid pages drop from >= 90% to < 5%.
    #[test]
    fn staged_mapped_seal_drops_resident_pages() {
        #[cfg(target_os = "macos")]
        {
            if std::env::var_os("SHANJIE_MMAP_RSS_CHILD").is_none() {
                let exe = std::env::current_exe().expect("current_exe");
                let out = std::process::Command::new(exe)
                    .args(["--exact", "mmap::tests::staged_mapped_seal_drops_resident_pages", "--test-threads=1", "--nocapture"])
                    .env("SHANJIE_MMAP_RSS_CHILD", "1")
                    .output()
                    .expect("spawn isolated RSS test child");
                assert!(
                    out.status.success(),
                    "isolated macOS RSS child failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr),
                );
                return;
            }
        }

        const SIZE: usize = 32 << 20;
        let dir = temp_dir("rss32m");
        let path = dir.join("payload32m.bin");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&path).unwrap();
            let block: Vec<u8> = (0..(1 << 20)).map(|i| (((i * 131) ^ (i >> 7)) as u8) | 1).collect();
            for _ in 0..32 {
                f.write_all(&block).unwrap();
            }
            f.flush().unwrap();
        }

        let staged = unsafe { StagedMapped::open_bounded(&path, Some(SIZE as u64)) }.unwrap();
        let sha_before = crate::eval::sha256(&staged);

        #[cfg(target_os = "macos")]
        {
            let rss_before = test_util::macos_resident_bytes();
            let mapped = staged.seal();
            let rss_after = test_util::macos_resident_bytes();
            let drop_bytes = rss_before.saturating_sub(rss_after);
            assert!(
                drop_bytes >= (16 << 20),
                "macOS ri_resident_size did not drop by >= 16 MiB across seal(): before={} after={} drop={}",
                rss_before,
                rss_after,
                drop_bytes
            );
            let sha_after = crate::eval::sha256(&mapped);
            assert_eq!(sha_after, sha_before);
            let rss_retouch = test_util::macos_resident_bytes();
            let gain_bytes = rss_retouch.saturating_sub(rss_after);
            assert!(
                gain_bytes >= (16 << 20),
                "macOS ri_resident_size did not jump back by >= 16 MiB on re-read: after={} retouch={} gain={}",
                rss_after,
                rss_retouch,
                gain_bytes
            );
            drop(mapped);
        }

        #[cfg(target_os = "linux")]
        {
            let rss_before = test_util::linux_vma_rss_bytes(staged.as_ptr(), staged.len());
            assert!(rss_before >= (28 << 20), "Linux VMA Rss before seal expected >= 28 MiB, got {rss_before}");
            let mapped = staged.seal();
            let rss_after = test_util::linux_vma_rss_bytes(mapped.as_ptr(), mapped.len());
            assert!(
                rss_after < (1 << 20) && rss_before.saturating_sub(rss_after) >= (16 << 20),
                "Linux VMA Rss did not drop across seal(): before={rss_before} after={rss_after}"
            );
            assert_eq!(crate::eval::sha256(&mapped), sha_before);
            drop(mapped);
        }

        #[cfg(windows)]
        {
            let (valid_before, total_before) = test_util::windows_working_set_valid_pages(staged.as_ptr(), staged.len());
            assert!(
                valid_before * 100 >= total_before * 90,
                "Windows valid WS pages before seal expected >= 90%, got {valid_before}/{total_before}"
            );
            let mapped = staged.seal();
            let (valid_after, total_after) = test_util::windows_working_set_valid_pages(mapped.as_ptr(), mapped.len());
            assert!(
                valid_after * 100 < total_after * 5,
                "Windows valid WS pages after seal expected < 5%, got {valid_after}/{total_after}"
            );
            assert_eq!(crate::eval::sha256(&mapped), sha_before);
            drop(mapped);
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let mapped = staged.seal();
            assert_eq!(crate::eval::sha256(&mapped), sha_before);
            drop(mapped);
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn assert_linux_zero_vmas_for(label: &str, filenames: &[&str]) {
        let maps = std::fs::read_to_string("/proc/self/maps").expect("read /proc/self/maps");
        for line in maps.lines() {
            for &name in filenames {
                let suffix = format!("/{name}");
                assert!(
                    !line.ends_with(&suffix) && !line.contains(&format!("{suffix} (deleted)")),
                    "{label}: unexpected persistent VMA for {name} in /proc/self/maps"
                );
            }
        }
    }

    #[allow(dead_code)]
    fn assert_sealed_cold(label: &str, bytes: &[u8]) {
        assert!(!bytes.is_empty(), "{label}: empty mapping");
        #[cfg(target_os = "macos")]
        {
            let before = test_util::macos_resident_bytes();
            let mut acc = 0u64;
            for chunk in bytes.chunks(4096) {
                acc = acc.wrapping_add(std::hint::black_box(chunk[0]) as u64);
            }
            std::hint::black_box(acc);
            let after = test_util::macos_resident_bytes();
            let gain = after.saturating_sub(before);
            let min_gain = (bytes.len() as u64 * 85) / 100;
            assert!(
                gain >= min_gain,
                "{label}: macOS re-touch ri_resident_size gain {gain} < 85% of {} ({min_gain}) (before={before}, after={after})",
                bytes.len()
            );
        }
        #[cfg(target_os = "linux")]
        {
            let rss = test_util::linux_vma_rss_bytes(bytes.as_ptr(), bytes.len());
            let max_rss = (bytes.len() as u64 * 5) / 100;
            assert!(
                rss <= max_rss,
                "{label}: Linux VMA Rss {rss} > 5% of {} ({max_rss})",
                bytes.len()
            );
        }
        #[cfg(windows)]
        {
            let (valid, total) = test_util::windows_working_set_valid_pages(bytes.as_ptr(), bytes.len());
            assert!(
                valid * 100 < total * 5,
                "{label}: Windows valid Working Set pages {valid}/{total} >= 5%"
            );
        }
    }

    fn synth_sjlm(v: usize) -> Vec<u8> {
        let mut b = Vec::with_capacity(v * 18 + 64);
        b.extend_from_slice(b"SJLM0001");
        b.extend_from_slice(&(v as u32).to_le_bytes());
        let n = (v as u64).saturating_sub(2).max(1) * 10;
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes()); // eos_total
        b.extend_from_slice(&0.75f64.to_le_bytes());
        // vocab: 0="<s>", 1="</s>", 2..v="w000000".. (strictly ascending UTF-8)
        for s in ["<s>", "</s>"] {
            b.extend_from_slice(&(s.len() as u16).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        for i in 2..v {
            let w = format!("w{i:06}");
            b.extend_from_slice(&(w.len() as u16).to_le_bytes());
            b.extend_from_slice(w.as_bytes());
        }
        // unigram u64[v]
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        for _ in 2..v {
            b.extend_from_slice(&10u64.to_le_bytes());
        }
        // C = 0, off = [0], E = 0
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b
    }

    fn synth_classes(model: &[u8], v: usize) -> Vec<u8> {
        let k = 1u32;
        let k3 = (k + 3) as usize;
        let mut b = Vec::with_capacity(56 + v * 10 + k3 * k3 * 8);
        b.extend_from_slice(b"SJCL0001");
        b.extend_from_slice(&crate::eval::sha256(model));
        b.extend_from_slice(&k.to_le_bytes());
        b.extend_from_slice(&0.1f64.to_le_bytes());
        b.extend_from_slice(&(v as u32).to_le_bytes());
        for i in 0..v {
            let cid: u16 = if i < 2 { 0xFFFF } else { 0 };
            b.extend_from_slice(&cid.to_le_bytes());
        }
        for i in 0..v {
            let emit: f64 = if i < 2 { 1.0 } else { 1.0 / (v - 2) as f64 };
            b.extend_from_slice(&emit.to_le_bytes());
        }
        for _ in 0..(k3 * k3) {
            b.extend_from_slice(&0.25f64.to_le_bytes());
        }
        b
    }

    fn synth_kn(model: &[u8], v: usize) -> Vec<u8> {
        let mut b = Vec::with_capacity(64 + v * 4);
        b.extend_from_slice(b"SJKN0002");
        b.extend_from_slice(&(v as u32).to_le_bytes());
        b.extend_from_slice(&crate::eval::sha256(model));
        b.extend_from_slice(&1u32.to_le_bytes()); // theta
        b.extend_from_slice(&0.5f64.to_le_bytes()); // beta
        let total = ((v - 2) as u64) * 2; // each N=1 => N'=2
        b.extend_from_slice(&total.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for _ in 2..v {
            b.extend_from_slice(&1u32.to_le_bytes());
        }
        b
    }

    fn synth_tri(model: &[u8], v: usize, c: usize, per_ctx: usize) -> Vec<u8> {
        let e = c * per_ctx;
        let mut b = Vec::with_capacity(64 + c * 20 + e * 8);
        b.extend_from_slice(b"SJT30001");
        b.extend_from_slice(&(v as u32).to_le_bytes());
        b.extend_from_slice(&0.75f64.to_le_bytes());
        b.extend_from_slice(&crate::eval::sha256(model));
        b.extend_from_slice(&(c as u32).to_le_bytes());
        b.extend_from_slice(&(e as u32).to_le_bytes());
        for i in 0..c {
            let key = (2 + i) as u64 * (v as u64) + 2;
            b.extend_from_slice(&key.to_le_bytes());
        }
        let tot = (per_ctx as u64) * 2;
        for _ in 0..c {
            b.extend_from_slice(&tot.to_le_bytes());
        }
        for i in 0..=c {
            b.extend_from_slice(&((i * per_ctx) as u32).to_le_bytes());
        }
        for _ in 0..c {
            for j in 0..per_ctx {
                b.extend_from_slice(&((2 + j) as u32).to_le_bytes());
            }
        }
        for _ in 0..e {
            b.extend_from_slice(&1u32.to_le_bytes());
        }
        b
    }

    fn synth_sjtl_v4(model: &[u8], kn: &[u8]) -> Vec<u8> {
        let (n_layer, n_head, d, ctx, v) = (2usize, 4usize, 256usize, 16usize, 4096usize);
        let n_chars = v - 3;
        let mut b = Vec::with_capacity(3 << 20);
        b.extend_from_slice(b"SJTL0004");
        b.extend_from_slice(&4u32.to_le_bytes()); // version 4
        b.extend_from_slice(&1u32.to_le_bytes()); // wtype = 1 (int8)
        for x in [n_layer, n_head, d, ctx, v] {
            b.extend_from_slice(&(x as u32).to_le_bytes());
        }
        // chat_std (alpha, tau), formal_std (alpha, tau) at offsets 36..68
        for x in [1.0f64, 2.0, 1.0, 2.0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&crate::eval::sha256(model)); // ng_sha at 68..100
        // chat_delta, formal_delta at 100..116
        b.extend_from_slice(&0.0f64.to_le_bytes());
        b.extend_from_slice(&0.0f64.to_le_bytes());
        // 4 triples (chat_cons, chat_agg, formal_cons, formal_agg) at 116..212
        for _ in 0..4 {
            for x in [1.0f64, 2.0, 0.0] {
                b.extend_from_slice(&x.to_le_bytes());
            }
        }
        b.extend_from_slice(&crate::eval::sha256(kn)); // kn_sha at 212..244
        assert_eq!(b.len(), 244);
        // vocab: n_chars distinct valid Unicode scalars starting at U+4E00
        for i in 0..n_chars {
            b.extend_from_slice(&((0x4E00u32) + i as u32).to_le_bytes());
        }
        let push_q8 = |out: &mut Vec<u8>, rows: usize, cols: usize| {
            let start = out.len();
            out.resize(start + rows * cols, 1u8);
            for _ in 0..rows {
                out.extend_from_slice(&0.01f32.to_le_bytes());
            }
        };
        let push_f32 = |out: &mut Vec<u8>, n: usize| {
            for _ in 0..n {
                out.extend_from_slice(&0.01f32.to_le_bytes());
            }
        };
        // emb(v, d), pos(ctx, d), lnf_w(d), lnf_b(d)
        push_q8(&mut b, v, d);
        push_q8(&mut b, ctx, d);
        push_f32(&mut b, d);
        push_f32(&mut b, d);
        for _ in 0..n_layer {
            push_f32(&mut b, d); // ln1_w
            push_f32(&mut b, d); // ln1_b
            push_q8(&mut b, d, 3 * d); // qkv_w
            push_f32(&mut b, 3 * d); // qkv_b
            push_q8(&mut b, d, d); // proj_w
            push_f32(&mut b, d); // proj_b
            push_f32(&mut b, d); // ln2_w
            push_f32(&mut b, d); // ln2_b
            push_q8(&mut b, d, 4 * d); // fc1_w
            push_f32(&mut b, 4 * d); // fc1_b
            push_q8(&mut b, 4 * d, d); // fc2_w
            push_f32(&mut b, d); // fc2_b
        }
        b
    }

    fn write_synth_lexicon_dir(dir: &Path, lm: &crate::lm::Lm) {
        let initials = ["ㄅ", "ㄆ", "ㄇ", "ㄈ", "ㄉ", "ㄊ", "ㄋ", "ㄌ", "ㄍ", "ㄎ", "ㄏ", "ㄐ", "ㄑ", "ㄒ", "ㄓ", "ㄔ", "ㄕ", "ㄖ", "ㄗ", "ㄘ"];
        let finals = ["ㄚ", "ㄛ", "ㄜ", "ㄝ", "ㄞ", "ㄟ", "ㄠ", "ㄡ", "ㄢ", "ㄣ", "ㄤ", "ㄥ", "ㄦ", "ㄧ", "ㄨ", "ㄩ"];
        let mut syls = Vec::new();
        for i in initials {
            for f in finals {
                syls.push(format!("{i}{f}"));
            }
        }
        // 320 readings x 240 words = 76,800 entries => ~2.1 MiB .sjlx and ~3.7 MiB .sjpi.
        let mut base_text = String::with_capacity(2 << 20);
        for (ri, s1) in syls.iter().take(20).enumerate() {
            for (rj, s2) in syls.iter().take(16).enumerate() {
                let r_idx = ri * 16 + rj;
                let c1 = char::from_u32(0x4E00 + r_idx as u32).unwrap();
                for wi in 0..240u32 {
                    let c2 = char::from_u32(0x5200 + wi).unwrap();
                    let score = -2.0 - (wi as f64) * 0.01;
                    use std::fmt::Write;
                    let _ = writeln!(base_text, "{s1}-{s2} {c1}{c2} {score:.4}");
                }
            }
        }
        for (f, t) in [
            ("bopomola-data.txt", base_text.as_str()),
            ("overlay-add.tsv", ""),
            ("sandhi-add.tsv", ""),
            ("names-add.tsv", ""),
            ("variant-order.tsv", ""),
            ("rerank-protect.tsv", ""),
            ("demote.tsv", ""),
        ] {
            std::fs::write(dir.join(f), t).unwrap();
        }
        let sjlx = crate::lexbin::build_image(dir).unwrap();
        crate::lexbin::write_atomic(&dir.join(crate::engine::LEXICON_BIN_FILE), &sjlx).unwrap();
        let sjpi = crate::predidx::build_image_with(dir, lm, "shanjie rss test").unwrap();
        crate::lexbin::write_atomic(&dir.join(crate::engine::PREDIDX_BIN_FILE), &sjpi).unwrap();
    }

    /// Per-loader residency & lazy-hash regression test across all 9 mapped assets on multi-MiB synthetic fixtures (runs on macOS, Linux, Windows CI).
    #[test]
    fn all_nine_loaders_drop_resident_pages_synthetic() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            if std::env::var_os("SHANJIE_MMAP_RSS_CHILD").is_none() {
                let exe = std::env::current_exe().expect("current_exe");
                let out = std::process::Command::new(exe)
                    .args(["--exact", "mmap::tests::all_nine_loaders_drop_resident_pages_synthetic", "--test-threads=1", "--nocapture"])
                    .env("SHANJIE_MMAP_RSS_CHILD", "1")
                    .output()
                    .expect("spawn isolated RSS test child");
                assert!(
                    out.status.success(),
                    "isolated 9-loader synthetic RSS child failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr),
                );
                return;
            }
        }

        let dir = temp_dir("all9-synth");
        let v = 393_216usize; // ~6.5 MiB bigram, ~3.75 MiB classes, ~1.5 MiB kn, ~1.5 MiB sjli
        let model_bytes = synth_sjlm(v);
        let classes_bytes = synth_classes(&model_bytes, v);
        let kn_bytes = synth_kn(&model_bytes, v);
        let tri_chat_bytes = synth_tri(&model_bytes, v, 256, 1024); // ~2.0 MiB
        let tri_formal_bytes = synth_tri(&model_bytes, v, 256, 1024); // ~2.0 MiB
        let sjtl_bytes = synth_sjtl_v4(&model_bytes, &kn_bytes); // ~2.6 MiB

        let model_path = dir.join("bigram.sjlm");
        let colloq_path = dir.join("colloquial.sjlm");
        let sjtl_path = dir.join("tinylm.sjtl");
        std::fs::write(&model_path, &model_bytes).unwrap();
        std::fs::write(dir.join("classes.sjc"), &classes_bytes).unwrap();
        std::fs::write(dir.join("kn.sjkn"), &kn_bytes).unwrap();
        std::fs::write(dir.join("trigram-chat.sjt3"), &tri_chat_bytes).unwrap();
        std::fs::write(dir.join("trigram.sjt3"), &tri_formal_bytes).unwrap();
        std::fs::write(&colloq_path, &model_bytes).unwrap();
        std::fs::write(&sjtl_path, &sjtl_bytes).unwrap();
        drop((model_bytes, classes_bytes, kn_bytes, tri_chat_bytes, tri_formal_bytes, sjtl_bytes));
        let sjli_bytes = crate::lmidx::build_image(&model_path).unwrap();
        crate::lexbin::write_atomic(&dir.join("bigram.sjli"), &sjli_bytes).unwrap();
        drop(sjli_bytes);

        // 1-6: bigram.sjlm, bigram.sjli, classes.sjc, kn.sjkn, active trigram-chat.sjt3 + tinylm.sjtl via load_paired (exercises kn_sha256 + file_sha!)
        let lm = crate::lm::Lm::load_indexed_for_profile(&model_path, crate::lm::LmIdxFrom::Beside, crate::lm::Profile::Chat).unwrap();
        assert_eq!(lm.index_source(), "mmap");
        let tl = crate::tinylm::TinyLm::load_paired(&sjtl_path, &lm).unwrap();
        assert!(!tl.file_sha256().is_empty());
        assert!(lm.kn_sha256().is_some());

        assert!(lm.is_block_cached(), "synth bigram.sjlm must be block-cached");
        assert!(lm.lmidx_is_block_cached(), "synth bigram.sjli must be block-cached");
        assert_eq!(lm.classes_is_block_cached(), Some(true), "synth classes.sjc must be block-cached");
        assert_eq!(lm.kn_is_block_cached(), Some(true), "synth kn.sjkn must be block-cached");
        assert_eq!(lm.tri_is_block_cached(crate::lm::Profile::Chat), Some(true), "synth trigram-chat.sjt3 must be block-cached");
        assert!(tl.is_file_backed(), "synth tinylm.sjtl must be file-backed (0-VMA BlockFile)");

        // 7: deferred trigram.sjt3 via Lm::ensure_tri(Formal)
        assert!(lm.tri_deferred_pending(crate::lm::Profile::Formal));
        lm.ensure_tri(crate::lm::Profile::Formal).unwrap();
        assert_eq!(lm.tri_is_block_cached(crate::lm::Profile::Formal), Some(true), "synth trigram.sjt3 (deferred ensure_tri) must be block-cached");

        // 8: colloquial.sjlm (via Lm::load_opts(..., false, false, &[]) which ColloquialTable::load delegates to, plus ColloquialTable::load)
        let colloq_lm = crate::lm::Lm::load_opts(&colloq_path, false, false, &[]).unwrap();
        assert!(colloq_lm.is_block_cached(), "synth colloquial.sjlm must be block-cached");
        let colloq_tbl = crate::colloquial::ColloquialTable::load(&colloq_path).unwrap();
        assert!(colloq_tbl.is_mapped());

        // 9-10 (lexicon + predidx): lexicon-core.sjlx & predidx-core.sjpi (both block-cached)
        let lex_dir = dir.join("lex");
        std::fs::create_dir_all(&lex_dir).unwrap();
        write_synth_lexicon_dir(&lex_dir, &lm);

        let core = crate::lexbin::open(
            &lex_dir.join(crate::engine::LEXICON_BIN_FILE),
            &lex_dir,
            true,
            crate::tone3::neutral_delta(),
            true,
            crate::engine::AssetMode::MemoryFirst,
        )
        .unwrap();
        assert!(core.is_block_cached(), "synth lexicon-core.sjlx must be block-cached");

        let base = Arc::new(crate::Lexicon::over(Arc::new(core)));
        let capped = crate::predidx::open(
            &lex_dir.join(crate::engine::PREDIDX_BIN_FILE),
            base.clone(),
            &lm,
            None,
        )
        .unwrap();
        assert!(capped.is_block_cached(), "synth predidx-core.sjpi capped_ents must be block-cached");
        assert!(capped.index().unwrap().is_block_cached(), "synth predidx-core.sjpi index must be block-cached");
        assert!(
            crate::block_cache::resident_bytes() <= crate::block_cache::cap_bytes(),
            "BlockCache resident_bytes exceeded cap_bytes"
        );
        #[cfg(target_os = "linux")]
        assert_linux_zero_vmas_for(
            "synth 9 0-VMA assets",
            &[
                "lexicon-core.sjlx",
                "bigram.sjlm",
                "bigram.sjli",
                "classes.sjc",
                "kn.sjkn",
                "trigram-chat.sjt3",
                "trigram.sjt3",
                "colloquial.sjlm",
                "predidx-core.sjpi",
                "tinylm.sjtl",
            ],
        );

        drop((capped, base, colloq_tbl, colloq_lm, tl, lm));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Real shipped `data/lm/*` + built `lexicon-core.sjlx` / `predidx-core.sjpi` per-loader residency test (skips cleanly if `data/lm` is absent).
    #[test]
    fn real_shipped_models_drop_resident_pages_when_present() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let lm_dir = root.join("data/lm");
        let required = [
            "bigram.sjlm",
            "classes.sjc",
            "kn.sjkn",
            "trigram.sjt3",
            "tinylm.sjtl",
        ];
        if !required.iter().all(|f| lm_dir.join(f).exists()) {
            return;
        }
        let model_path = lm_dir.join("bigram.sjlm");

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            if std::env::var_os("SHANJIE_MMAP_RSS_CHILD").is_none() {
                let exe = std::env::current_exe().expect("current_exe");
                let out = std::process::Command::new(exe)
                    .args(["--exact", "mmap::tests::real_shipped_models_drop_resident_pages_when_present", "--test-threads=1", "--nocapture"])
                    .env("SHANJIE_MMAP_RSS_CHILD", "1")
                    .output()
                    .expect("spawn isolated real-model RSS child");
                assert!(
                    out.status.success(),
                    "isolated real-model RSS child failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr),
                );
                return;
            }
        }

        let sjtl_path = lm_dir.join("tinylm.sjtl");

        // Build real lexicon-core.sjlx & predidx-core.sjpi in a temp dir (never writing into data/lm/).
        // SJLM0002 embeds its own index (no bigram.sjli).
        let dir = temp_dir("real-lex");

        let lm = crate::lm::Lm::load_indexed_for_profile(&model_path, crate::lm::LmIdxFrom::Beside, crate::lm::Profile::Chat).unwrap();
        assert_eq!(lm.index_source(), "mmap");
        let tl = crate::tinylm::TinyLm::load_paired(&sjtl_path, &lm).unwrap();
        assert!(lm.is_block_cached(), "real bigram.sjlm must be block-cached");
        assert_eq!(lm.classes_is_block_cached(), Some(true), "real classes.sjc must be block-cached");
        assert_eq!(lm.kn_is_block_cached(), Some(true), "real kn.sjkn must be block-cached");
        assert_eq!(lm.tri_is_block_cached(crate::lm::Profile::Chat), Some(true), "real unified trigram.sjt3 must be block-cached for Chat");
        assert!(tl.is_file_backed(), "real tinylm.sjtl must be file-backed (0-VMA BlockFile)");

        lm.ensure_tri(crate::lm::Profile::Formal).unwrap();
        assert_eq!(lm.tri_is_block_cached(crate::lm::Profile::Formal), Some(true), "real unified trigram.sjt3 must be block-cached for Formal");

        for entry in std::fs::read_dir(root.join("data/lexicon")).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == crate::engine::LEXICON_BIN_FILE || name == crate::engine::PREDIDX_BIN_FILE {
                continue;
            }
            std::fs::copy(entry.path(), dir.join(name)).unwrap();
        }
        let sjlx = crate::lexbin::build_image(&dir).unwrap();
        crate::lexbin::write_atomic(&dir.join(crate::engine::LEXICON_BIN_FILE), &sjlx).unwrap();
        let sjpi = crate::predidx::build_image_with(&dir, &lm, crate::predidx::TOOL).unwrap();
        crate::lexbin::write_atomic(&dir.join(crate::engine::PREDIDX_BIN_FILE), &sjpi).unwrap();
        drop((sjlx, sjpi));

        let core = crate::lexbin::open(&dir.join(crate::engine::LEXICON_BIN_FILE), &dir, true, crate::tone3::neutral_delta(), true, crate::engine::AssetMode::MemoryFirst).unwrap();
        assert!(core.is_block_cached(), "real lexicon-core.sjlx must be block-cached");

        let base = Arc::new(crate::Lexicon::over(Arc::new(core)));
        let demote_text = std::fs::read_to_string(dir.join("demote.tsv")).unwrap();
        let demote = crate::lm::Demote::parse(&demote_text).unwrap();
        let capped = crate::predidx::open(&dir.join(crate::engine::PREDIDX_BIN_FILE), base.clone(), &lm, Some(&demote)).unwrap();
        assert!(capped.is_block_cached(), "real predidx-core.sjpi capped_ents must be block-cached");
        assert!(capped.index().unwrap().is_block_cached(), "real predidx-core.sjpi index must be block-cached");
        assert!(
            crate::block_cache::resident_bytes() <= crate::block_cache::cap_bytes(),
            "BlockCache resident_bytes exceeded cap_bytes"
        );
        #[cfg(target_os = "linux")]
        assert_linux_zero_vmas_for(
            "real 7 0-VMA assets",
            &[
                "lexicon-core.sjlx",
                "bigram.sjlm",
                "classes.sjc",
                "kn.sjkn",
                "trigram.sjt3",
                "predidx-core.sjpi",
                "tinylm.sjtl",
            ],
        );

        drop((capped, base, tl, lm));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn unix_open_fd_count() -> usize {
        #[cfg(target_os = "linux")]
        let p = "/proc/self/fd";
        #[cfg(not(target_os = "linux"))]
        let p = "/dev/fd";
        std::fs::read_dir(p).unwrap().count()
    }

    /// FD hygiene test (`RLIMIT_NOFILE = 256` guard):
    /// - Steady-state FD delta for full `Engine::new_with_packs` + `load_lm` + `load_tinylm` + `load_colloquial` is `<= 9` (`tinylm.sjtl` is a `BlockFile` too).
    /// - 100 consecutive `Engine::new_shared` pack switches add `0` FDs; 100 more with a `packs-default.sjpk` hold one while such an engine lives.
    #[cfg(unix)]
    #[test]
    fn engine_fd_hygiene_and_100_shared_pack_switches() {
        if std::env::var_os("SHANJIE_FD_HYGIENE_CHILD").is_none() {
            let exe = std::env::current_exe().expect("current_exe");
            let out = std::process::Command::new(exe)
                .args(["--exact", "mmap::tests::engine_fd_hygiene_and_100_shared_pack_switches", "--test-threads=1", "--nocapture"])
                .env("SHANJIE_FD_HYGIENE_CHILD", "1")
                .output()
                .expect("spawn isolated FD hygiene child");
            assert!(
                out.status.success(),
                "isolated FD hygiene child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        let dir = temp_dir("fd-hygiene");
        let lm_dir = dir.join("lm");
        let lex_dir = dir.join("lex");
        let packs_dir = dir.join("packs");
        std::fs::create_dir_all(&lm_dir).unwrap();
        std::fs::create_dir_all(&lex_dir).unwrap();
        std::fs::create_dir_all(&packs_dir).unwrap();
        std::fs::write(packs_dir.join("acg-add.tsv"), "ㄅㄚ-ㄅㄚ\t測試\t-5.0\tacg\n").unwrap();

        // Compact synthetic fixtures covering all 9 asset files.
        let v = 4096usize;
        let model_bytes = synth_sjlm(v);
        let classes_bytes = synth_classes(&model_bytes, v);
        let kn_bytes = synth_kn(&model_bytes, v);
        let tri_chat_bytes = synth_tri(&model_bytes, v, 16, 16);
        let tri_formal_bytes = synth_tri(&model_bytes, v, 16, 16);
        let sjtl_bytes = synth_sjtl_v4(&model_bytes, &kn_bytes);

        let model_path = lm_dir.join("bigram.sjlm");
        let colloq_path = lm_dir.join("colloquial.sjlm");
        let sjtl_path = lm_dir.join("tinylm.sjtl");
        std::fs::write(&model_path, &model_bytes).unwrap();
        std::fs::write(lm_dir.join("classes.sjc"), &classes_bytes).unwrap();
        std::fs::write(lm_dir.join("kn.sjkn"), &kn_bytes).unwrap();
        std::fs::write(lm_dir.join("trigram-chat.sjt3"), &tri_chat_bytes).unwrap();
        std::fs::write(lm_dir.join("trigram.sjt3"), &tri_formal_bytes).unwrap();
        std::fs::write(&colloq_path, &model_bytes).unwrap();
        std::fs::write(&sjtl_path, &sjtl_bytes).unwrap();
        let sjli_bytes = crate::lmidx::build_image(&model_path).unwrap();
        crate::lexbin::write_atomic(&lm_dir.join("bigram.sjli"), &sjli_bytes).unwrap();

        {
            let tmp_lm = crate::lm::Lm::load(&model_path).unwrap();
            write_synth_lexicon_dir(&lex_dir, &tmp_lm);
            std::fs::write(lex_dir.join("std-exempt.tsv"), "").unwrap();
        }
        drop((model_bytes, classes_bytes, kn_bytes, tri_chat_bytes, tri_formal_bytes, sjtl_bytes, sjli_bytes));

        let fds_baseline = unix_open_fd_count();

        let mut eng = crate::engine::Engine::new_with_packs(&lex_dir, crate::engine::Layout::Standard, None).unwrap();
        eng.load_lm(&model_path).unwrap();
        eng.load_tinylm(&sjtl_path).unwrap();
        eng.load_colloquial(&colloq_path).unwrap();

        let fds_loaded = unix_open_fd_count();
        let delta = fds_loaded.saturating_sub(fds_baseline);
        assert!(
            delta <= 9,
            "steady-state FD delta for full engine load must be <= 9 (got {delta}: baseline={fds_baseline}, loaded={fds_loaded})"
        );

        let shared = eng.share().expect("engine with LM loaded must produce Shared");
        let fds_before_switches = unix_open_fd_count();
        for i in 0..100usize {
            let packs = if i % 2 == 0 { Some((packs_dir.as_path(), 1u32)) } else { Some((packs_dir.as_path(), 0u32)) };
            let e2 = crate::engine::Engine::new_shared(&shared, crate::engine::Layout::Standard, packs).unwrap();
            let fds_live = unix_open_fd_count();
            assert_eq!(
                fds_live, fds_before_switches,
                "live Engine::new_shared pack switch #{i} must add 0 FDs (before={fds_before_switches}, live={fds_live})"
            );
            drop(e2);
        }
        let fds_after_switches = unix_open_fd_count();
        assert_eq!(
            fds_after_switches, fds_before_switches,
            "100 consecutive Engine::new_shared pack switches must add 0 FDs (before={fds_before_switches}, after={fds_after_switches})"
        );

        // The default packs with `packs-default.sjpk`: one more for each engine that reads it, given back with the engine.
        let default_packs = dir.join("default-packs");
        std::fs::create_dir_all(&default_packs).unwrap();
        for (i, (_, file)) in crate::engine::PACK_FILES.iter().filter(|p| p.0 & crate::engine::PACK_DEFAULT != 0).enumerate() {
            std::fs::write(default_packs.join(file), format!("ㄅㄚ-ㄅㄚ\t測{}\t-5.0\tx\n", ["一", "二", "三", "四"][i])).unwrap();
        }
        let image = crate::packimg::build_image_with(&lex_dir, &default_packs, &crate::lm::Lm::load(&model_path).unwrap(), "shanjie fd test").unwrap();
        crate::lexbin::write_atomic(&lex_dir.join(crate::engine::PACKIMG_BIN_FILE), &image).unwrap();
        assert_eq!(unix_open_fd_count(), fds_before_switches, "building the file leaves nothing open");
        for i in 0..100usize {
            let mask = if i % 2 == 0 { crate::engine::PACK_DEFAULT } else { 0 };
            let e2 = crate::engine::Engine::new_shared(&shared, crate::engine::Layout::Standard, Some((default_packs.as_path(), mask))).unwrap();
            assert_eq!(e2.packimg_source(), if mask == 0 { "text" } else { "mmap" }, "premise: {:?}", e2.packimg_error());
            assert_eq!(unix_open_fd_count(), fds_before_switches + (mask != 0) as usize, "live pack switch #{i} with the file");
        }
        assert_eq!(unix_open_fd_count(), fds_before_switches, "100 pack switches with the file must add 0 FDs");

        drop((shared, eng));
        assert_eq!(
            unix_open_fd_count(),
            fds_baseline,
            "dropping engine and Shared must release all opened FDs"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anon_buf_zero_init_overflow_and_macos_phys_footprint_reclaim() {
        // 1. Zero-length buffers never call `mmap` and safely deref to empty slices.
        let mut z8 = AnonBuf::<u8>::try_new_zeroed(0).expect("zero-len u8");
        assert!(z8.is_empty());
        assert!(z8.as_mut_slice().is_empty());
        let z64 = AnonBuf::<f64>::try_new_zeroed(0).expect("zero-len f64");
        assert!(z64.is_empty());

        // 2. Overflow / `> isize::MAX` byte lengths return `None`.
        assert!(AnonBuf::<u32>::try_new_zeroed(usize::MAX).is_none());
        assert!(AnonBuf::<u8>::try_new_zeroed((isize::MAX as usize) + 1).is_none());

        // 3. Non-zero buffers are zero-initialized and writable/readable across all Zeroable types.
        let mut b8 = AnonBuf::<u8>::try_new_zeroed(8192).expect("8 KiB u8");
        assert!(b8.iter().all(|&x| x == 0));
        b8[0] = 0xAB;
        b8[8191] = 0xCD;
        assert_eq!((b8[0], b8[8191]), (0xAB, 0xCD));

        let mut b32 = AnonBuf::<u32>::try_new_zeroed(2048).expect("8 KiB u32");
        assert!(b32.iter().all(|&x| x == 0));
        b32[1024] = 0xDEAD_BEEF;
        assert_eq!(b32[1024], 0xDEAD_BEEF);

        let mut bf32 = AnonBuf::<f32>::try_new_zeroed(1024).expect("4 KiB f32");
        assert!(bf32.iter().all(|&x| x.to_bits() == 0));
        bf32[512] = 3.25;
        assert_eq!(bf32[512], 3.25);

        let mut bf64 = AnonBuf::<f64>::try_new_zeroed(1024).expect("8 KiB f64");
        assert!(bf64.iter().all(|&x| x.to_bits() == 0));
        bf64[512] = -7.5;
        assert_eq!(bf64[512], -7.5);

        // 4. On macOS, touching 16 MiB in `AnonBuf<u8>` and dropping it immediately reclaims >= 12 MiB
        //    from `ri_phys_footprint` (run in an isolated child process so parallel tests cannot interfere).
        #[cfg(target_os = "macos")]
        {
            const CHILD_ENV: &str = "SHANJIE_ANONBUF_FOOTPRINT_CHILD";
            if std::env::var_os(CHILD_ENV).is_some() {
                const SIZE: usize = 16 * 1024 * 1024;
                const MIN_RECLAIM: u64 = 12 * 1024 * 1024;
                let mut big = AnonBuf::<u8>::try_new_zeroed(SIZE).expect("16 MiB AnonBuf");
                for off in (0..SIZE).step_by(4096) {
                    big[off] = (off >> 12) as u8 ^ 0x5A;
                }
                std::hint::black_box(&big[..]);
                let before = test_util::macos_phys_footprint_bytes();
                drop(big);
                let after = test_util::macos_phys_footprint_bytes();
                let reclaimed = before.saturating_sub(after);
                assert!(
                    reclaimed >= MIN_RECLAIM,
                    "AnonBuf drop must immediately reclaim >= 12 MiB phys_footprint (before={before}, after={after}, reclaimed={reclaimed})"
                );
                return;
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mmap::tests::anon_buf_zero_init_overflow_and_macos_phys_footprint_reclaim", "--nocapture"])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "macOS AnonBuf phys_footprint child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
