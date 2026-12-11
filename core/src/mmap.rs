//! A whole file mapped read-only (docs/spec/decoder.md §3.5, docs/spec/semantic-rerank.md §2.2): the n-gram model and its side files
//! (bigram/colloquial `.sjlm`, `classes.sjc`, `kn.sjkn`, the trigram tables, the model index `.sjli`; `StagedMapped::open`, re-exported by
//! `trigram.rs` next to `MappedBytes` / `StagedBytes` for `lm.rs`), the small model's `.sjtl` (`tinylm.rs`), and the prebuilt
//! lexicon/prediction/index binaries (`lexbin.rs`, `predidx.rs`, `lmidx.rs`; `StagedMapped::open_bounded` with a cap). The only read-only
//! mapping in the crate.
//!
//! Loading uses a consuming typestate (`StagedMapped` -> `seal(self) -> Mapped`): the loader validates and hashes the file through
//! `&StagedMapped`, then calls `seal()` to close any staged descriptor/section handle and make a best-effort release of
//! post-verification PTEs back to the OS page cache / Standby List while retaining clean pages in kernel cache. `seal()` always
//! returns a valid immutable `Mapped` handle holding only `{ ptr, len }` with zero retained file descriptors or section handles and
//! no interior mutability, even when the OS reclamation hint fails (Linux `madvise`) or remapping falls back to retaining the
//! existing view (Apple/BSD, Windows). One open, the checks on that same handle, then one mapping of exactly the length checked, so
//! the file checked is the file mapped. R2: errors carry a kind only; `seal()` is infallible and emits no logs or paths.
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ops::Deref;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;

/// `O_NONBLOCK`: opening a FIFO for reading must not wait for a writer (it is rejected right after, as not a regular file).
#[cfg(target_os = "linux")]
pub(crate) const O_NONBLOCK: i32 = 0o4000;
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) const O_NONBLOCK: i32 = 0x0004; // macOS, iOS and the BSDs

// <sys/mman.h>: PROT_READ and MAP_PRIVATE have the same values on macOS, iOS, BSDs, x86_64 Linux and aarch64 Linux (the generic values;
// this block is Unix only); `off_t` is 64 bits on all supported targets. std has no names for them and the crate has no libc dependency.
#[cfg(unix)]
const PROT_READ: i32 = 1;
#[cfg(unix)]
const MAP_PRIVATE: i32 = 2;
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
/// `Mapped` returned afterwards retains no open file descriptor or section handle.
pub(crate) struct StagedMapped {
    ptr: *mut c_void,
    len: usize,
    /// Apple/BSD: open file descriptor retained until `seal()` remaps the same inode and drops it.
    #[cfg(all(unix, not(target_os = "linux")))]
    file: std::fs::File,
    /// Windows: section handle retained until `seal()` maps a fresh view and closes it; the `File` handle is already closed.
    #[cfg(windows)]
    section: OwnedSection,
}

impl StagedMapped {
    /// `open_bounded` without a cap, for the n-gram files (`lm.rs`): with no cap `TooLarge` can only mean past `isize::MAX`. Each caller
    /// names the error for its file: `staged_or_empty` turns `Empty` into an empty buffer (the parser reports `Format`, as a `std::fs::read`
    /// of it did) and `Io` or `TooLarge` into `LmError::Io`; `kn.sjkn` is `KnSide` and the trigram tables `TriTable` for any refusal.
    ///
    /// # Safety
    /// As `open_bounded`.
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
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(path).map_err(|_| MapError::Io)?;
        let meta = f.metadata().map_err(|_| MapError::Io)?;
        if !meta.is_file() {
            return Err(MapError::Io);
        }
        let len = checked_len(meta.len(), max)?;
        // SAFETY: a valid descriptor and a checked non-zero length.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, f.as_raw_fd(), 0) };
        if ptr == MAP_FAILED {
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
    /// 32 bits) and `MapViewOfFile(FILE_MAP_READ)` of that many bytes. The `File` handle is closed immediately after `CreateFileMappingW`;
    /// the section handle is wrapped in `OwnedSection` until `seal()` remaps and closes it.
    ///
    /// # Safety
    /// As the Unix `open_bounded`.
    #[cfg(windows)]
    pub(crate) unsafe fn open_bounded(path: &Path, max: Option<u64>) -> Result<StagedMapped, MapError> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_SHARE_READ, FILE_TYPE_DISK};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY};
        let f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).map_err(|_| MapError::Io)?;
        let meta = f.metadata().map_err(|_| MapError::Io)?;
        let h = f.as_raw_handle();
        // SAFETY: `h` is the open handle `f` owns until `drop(f)` below.
        if !meta.is_file() || unsafe { GetFileType(h) } != FILE_TYPE_DISK {
            return Err(MapError::Io);
        }
        let len64 = meta.len();
        let len = checked_len(len64, max)?;
        // SAFETY: a valid read-only handle; the size is the checked non-zero length of the file; no name, default security.
        let map = unsafe { CreateFileMappingW(h, std::ptr::null(), PAGE_READONLY, (len64 >> 32) as u32, len64 as u32, std::ptr::null()) };
        if map.is_null() {
            return Err(MapError::Io);
        }
        let section = OwnedSection(map);
        drop(f);
        // SAFETY: `section.0` is the mapping object just created, of `len` bytes; the view is exactly those bytes from offset 0.
        let view = unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            // `section` drops here and calls `CloseHandle`.
            return Err(MapError::Io);
        }
        Ok(StagedMapped { ptr: view.Value, len, section })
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
            Mapped { ptr, len }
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
/// Holds only `{ ptr, len }` — zero file descriptors, zero section handles, no interior mutability.
/// If the file is truncated or rewritten in place while it is mapped, reading a page past the new end is a SIGBUS. The install
/// paths never do that: scripts/install-ime.sh, the installer and the Homebrew cask replace the whole bundle by rename; the Windows
/// installer stops the host before it replaces a file.
pub(crate) struct Mapped {
    ptr: *mut c_void,
    len: usize,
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

#[cfg(test)]
pub(crate) mod test_util {
    /// Current process resident size (`ri_resident_size`) via `proc_pid_rusage(RUSAGE_INFO_V4)`.
    /// Strictly `target_os = "macos"` (not `target_vendor = "apple"`) so iOS `cargo check --lib --tests` stays clean.
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_resident_bytes() -> u64 {
        const RUSAGE_INFO_V4: i32 = 4;
        extern "C" {
            fn getpid() -> i32;
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
        }
        // `rusage_info_v4` is 296 bytes (16-byte uuid + 35 u64s); 64 u64s = 512 bytes with 8-byte alignment.
        // `ri_resident_size` sits at byte offset 64 (`buf[8]`).
        let mut buf = [0u64; 64];
        // SAFETY: `buf` is 8-byte aligned and larger than `sizeof(rusage_info_v4)`.
        let rc = unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, buf.as_mut_ptr()) };
        assert_eq!(rc, 0, "proc_pid_rusage(RUSAGE_INFO_V4) failed");
        buf[8]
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
        assert_eq!(std::mem::size_of::<Mapped>(), 2 * std::mem::size_of::<usize>());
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
            ("mcbpmf-data.txt", base_text.as_str()),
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
        #[cfg(target_os = "macos")]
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
                    "isolated macOS 9-loader synthetic RSS child failed:\nstdout:\n{}\nstderr:\n{}",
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

        assert_sealed_cold("synth bigram.sjlm", lm.raw_bytes());
        assert_sealed_cold("synth bigram.sjli", lm.lmidx_raw_bytes().unwrap());
        assert_sealed_cold("synth classes.sjc", lm.classes_raw_bytes().unwrap());
        assert_sealed_cold("synth kn.sjkn (after TinyLm::load_paired)", lm.kn_raw_bytes().unwrap());
        assert_sealed_cold("synth trigram-chat.sjt3 (active)", lm.tri_raw_bytes(crate::lm::Profile::Chat).unwrap());
        assert_sealed_cold("synth tinylm.sjtl (after load_paired)", tl.raw_bytes());

        // 7: deferred trigram.sjt3 via Lm::ensure_tri(Formal)
        assert!(lm.tri_deferred_pending(crate::lm::Profile::Formal));
        lm.ensure_tri(crate::lm::Profile::Formal).unwrap();
        assert_sealed_cold("synth trigram.sjt3 (deferred ensure_tri)", lm.tri_raw_bytes(crate::lm::Profile::Formal).unwrap());

        // 8: colloquial.sjlm (via Lm::load_opts(..., false, false, &[]) which ColloquialTable::load delegates to, plus ColloquialTable::load)
        let colloq_lm = crate::lm::Lm::load_opts(&colloq_path, false, false, &[]).unwrap();
        assert_sealed_cold("synth colloquial.sjlm", colloq_lm.raw_bytes());
        let colloq_tbl = crate::colloquial::ColloquialTable::load(&colloq_path).unwrap();
        assert!(colloq_tbl.is_mapped());

        // 9-10 (lexicon + predidx): lexicon-core.sjlx & predidx-core.sjpi (the 8th and 9th mapped asset families alongside trigram)
        let lex_dir = dir.join("lex");
        std::fs::create_dir_all(&lex_dir).unwrap();
        write_synth_lexicon_dir(&lex_dir, &lm);

        let core = crate::lexbin::open(
            &lex_dir.join(crate::engine::LEXICON_BIN_FILE),
            &lex_dir,
            true,
            crate::tone3::neutral_delta(),
            true,
        )
        .unwrap();
        assert_sealed_cold("synth lexicon-core.sjlx", core.image());

        let base = Arc::new(crate::Lexicon::over(Arc::new(core)));
        let capped = crate::predidx::open(
            &lex_dir.join(crate::engine::PREDIDX_BIN_FILE),
            base.clone(),
            &lm,
            None,
        )
        .unwrap();
        assert_sealed_cold("synth predidx-core.sjpi", capped.index().unwrap().mapped_image_bytes().unwrap());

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
            "trigram-chat.sjt3",
            "trigram.sjt3",
            "colloquial.sjlm",
            "tinylm.sjtl",
        ];
        if !required.iter().all(|f| lm_dir.join(f).exists()) {
            return;
        }
        let model_path = lm_dir.join("bigram.sjlm");

        #[cfg(target_os = "macos")]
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
                    "isolated macOS real-model RSS child failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr),
                );
                return;
            }
        }

        let sjtl_path = lm_dir.join("tinylm.sjtl");
        let colloq_path = lm_dir.join("colloquial.sjlm");

        // Build real bigram.sjli, lexicon-core.sjlx & predidx-core.sjpi in a temp dir (never writing into data/lm/).
        let dir = temp_dir("real-lex");
        let sjli_path = dir.join("bigram.sjli");
        let sjli = crate::lmidx::build_image(&model_path).unwrap();
        crate::lexbin::write_atomic(&sjli_path, &sjli).unwrap();
        drop(sjli);

        let lm = crate::lm::Lm::load_indexed_for_profile(&model_path, crate::lm::LmIdxFrom::File(&sjli_path), crate::lm::Profile::Chat).unwrap();
        assert_eq!(lm.index_source(), "mmap");
        let tl = crate::tinylm::TinyLm::load_paired(&sjtl_path, &lm).unwrap();
        assert_sealed_cold("real bigram.sjlm", lm.raw_bytes());
        assert_sealed_cold("real bigram.sjli", lm.lmidx_raw_bytes().unwrap());
        assert_sealed_cold("real classes.sjc", lm.classes_raw_bytes().unwrap());
        assert_sealed_cold("real kn.sjkn (after TinyLm::load_paired)", lm.kn_raw_bytes().unwrap());
        assert_sealed_cold("real trigram-chat.sjt3 (active)", lm.tri_raw_bytes(crate::lm::Profile::Chat).unwrap());
        assert_sealed_cold("real tinylm.sjtl (after load_paired)", tl.raw_bytes());

        lm.ensure_tri(crate::lm::Profile::Formal).unwrap();
        assert_sealed_cold("real trigram.sjt3 (deferred ensure_tri)", lm.tri_raw_bytes(crate::lm::Profile::Formal).unwrap());

        let colloq_lm = crate::lm::Lm::load_opts(&colloq_path, false, false, &[]).unwrap();
        assert_sealed_cold("real colloquial.sjlm", colloq_lm.raw_bytes());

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

        let core = crate::lexbin::open(&dir.join(crate::engine::LEXICON_BIN_FILE), &dir, true, crate::tone3::neutral_delta(), true).unwrap();
        assert_sealed_cold("real lexicon-core.sjlx", core.image());

        let base = Arc::new(crate::Lexicon::over(Arc::new(core)));
        let demote_text = std::fs::read_to_string(dir.join("demote.tsv")).unwrap();
        let demote = crate::lm::Demote::parse(&demote_text).unwrap();
        let capped = crate::predidx::open(&dir.join(crate::engine::PREDIDX_BIN_FILE), base.clone(), &lm, Some(&demote)).unwrap();
        assert_sealed_cold("real predidx-core.sjpi", capped.index().unwrap().mapped_image_bytes().unwrap());

        drop((capped, base, colloq_lm, tl, lm));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
