//! Hardened embedded MSI extractor (WIN-W11 S2).
//!
//! Security properties:
//! - Reads `RT_RCDATA` ID 101 from the current module, checks size (`0 < len <= 256 MiB`) and OLE2 magic.
//! - Generates a 128-bit cryptographic random directory name (`shanjie-setup-<32-hex>`) via dynamically loaded `bcrypt.dll!BCryptGenRandom`.
//! - Creates the directory atomically with a protected DACL (`D:P`):
//!   - Elevated: `<SystemWindowsDirectory>\Temp` with `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`.
//!   - Non-elevated: `<LocalAppData>\Temp`, else `<LocalAppData>`, else `<ProgramData>`, with the owner set to the user and
//!     `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user_sid})S:(ML;;NW;;;ME)`. The folders come from
//!     `SHGetKnownFolderPath`; `TMP` and `TEMP` are not read.
//!   - Never reuses an existing directory.
//! - The parent is resolved to its final `X:\...` path first, and everything after uses that path: a junction above the
//!   directory can be pointed elsewhere later without changing what Windows Installer opens. A parent that is on the network,
//!   on a volume without a drive letter or on one without ACLs is not used.
//! - Pins the created directory with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` and NO `FILE_SHARE_DELETE`,
//!   verifies `!FILE_ATTRIBUTE_REPARSE_POINT` and directory owner.
//! - Writes `bopomola-<ver>-<arch>.msi` (`x64` or `arm64`, by the build target) with `CREATE_NEW | FILE_FLAG_OPEN_REPARSE_POINT` while streaming SHA-256; aborts and deletes on mismatch
//!   against compile-time `EMBEDDED_MSI_SHA256`.
//! - The file is created with an ACL that gives the user read access only, and `OWNER RIGHTS` without `WRITE_DAC`: between
//!   closing the write handle and taking the lock an ordinary write with the user's rights is refused.
//! - `ExtractedMsi` holds the file open with `FILE_SHARE_READ` only until the installation has ended (WIN-F01). With the lock
//!   held, the file is checked to be the one that was written (volume and file ID, one link, no reparse point, final path) and
//!   its SHA-256 is computed again from disk. The open handle also keeps every directory above it from being renamed.
//! - This is no boundary against a program of the same user that sets out to get past it: whatever a process without elevation
//!   holds or checks, another one of the same user can undo, in the end by writing to its memory. Only unpacking the MSI after
//!   elevation, where that user cannot write, would be one.
//! - RAII `Drop` removes the extracted MSI and directory on every exit path (success, cancel, failure, panic).

#[cfg(windows)]
use crate::progress::ERR_EXTRACT_TEMP_FAILED;
use crate::progress::{ERR_EXTRACT_HASH_MISMATCH, ERR_EXTRACT_RESOURCE_MISSING};
use crate::version::Version;
use shanjie_win_proto::sha256::{self, Sha256};

/// Embedded MSI resource type (`RT_RCDATA = 10`) and resource ID (`101`).
pub const RT_RCDATA_ID: u16 = 10;
pub const EMBEDDED_MSI_RES_ID: u16 = 101;

/// Maximum permitted embedded MSI size (256 MiB).
pub const MAX_EMBEDDED_MSI_BYTES: usize = 256 * 1024 * 1024;

/// Compound File Binary (OLE2) magic header required on every MSI file.
pub const MSI_OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Validates embedded MSI byte length and OLE2 magic header.
pub fn validate_msi_header(bytes: &[u8]) -> Result<(), u32> {
    if bytes.is_empty() || bytes.len() > MAX_EMBEDDED_MSI_BYTES || !bytes.starts_with(&MSI_OLE2_MAGIC) {
        return Err(ERR_EXTRACT_RESOURCE_MISSING);
    }
    Ok(())
}

/// Validates a canonical Windows SID string (`S-1-<authority>(-<subauthority>)+`) before embedding into SDDL.
pub fn is_valid_sid_string(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("S-1-") else {
        return false;
    };
    let mut parts = rest.split('-');
    let Some(auth) = parts.next() else {
        return false;
    };
    if auth.is_empty() || auth.len() > 12 || !auth.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut count = 0usize;
    for sub in parts {
        if sub.is_empty() || sub.len() > 10 || !sub.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count >= 1 && count <= 15
}

/// Builds the protected SDDL string for the extraction directory (S2).
pub fn build_temp_dir_sddl(elevated: bool, user_sid: &str) -> Result<String, ()> {
    if elevated {
        Ok("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_owned())
    } else {
        if !is_valid_sid_string(user_sid) {
            return Err(());
        }
        Ok(format!("O:{user_sid}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user_sid})S:(ML;;NW;;;ME)"))
    }
}

/// Builds the protected SDDL string for the extracted MSI. The user, who owns the file, may read it and nothing else: the
/// `OW` entry takes away the right to change the ACL that an owner has otherwise.
pub fn build_msi_file_sddl(elevated: bool, user_sid: &str) -> Result<String, ()> {
    if elevated {
        Ok("D:P(A;;FA;;;SY)(A;;FA;;;BA)".to_owned())
    } else {
        if !is_valid_sid_string(user_sid) {
            return Err(());
        }
        Ok(format!("O:{user_sid}D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{user_sid})(A;;RC;;;OW)S:(ML;;NW;;;ME)"))
    }
}

/// The `X:\...` form of a path from `GetFinalPathNameByHandleW` (`\\?\X:\...`), without a trailing backslash. Windows Installer
/// does not take the `\\?\` form. `None` for a network path, a volume without a drive letter and anything else.
pub fn local_drive_path(final_path: &str) -> Option<String> {
    let rest = final_path.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' || rest.contains('\0') {
        return None;
    }
    Some(rest.trim_end_matches('\\').to_owned())
}

/// Formats the 128-bit random directory name `shanjie-setup-<32-lowercase-hex>`.
pub fn format_temp_dir_name(random_16: &[u8; 16]) -> String {
    format!("shanjie-setup-{}", sha256::to_hex(random_16))
}

/// Architecture of the MSI a setup executable embeds (the build target of that executable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsiArch {
    X64,
    Arm64,
}

impl MsiArch {
    const fn as_str(self) -> &'static str {
        match self {
            MsiArch::X64 => "x64",
            MsiArch::Arm64 => "arm64",
        }
    }
}

/// The architecture this executable was built for. Chosen at compile time, never guessed at run time; any other Windows
/// target architecture does not build.
#[cfg(all(windows, target_arch = "x86_64"))]
pub const BUILD_MSI_ARCH: MsiArch = MsiArch::X64;
#[cfg(all(windows, target_arch = "aarch64"))]
pub const BUILD_MSI_ARCH: MsiArch = MsiArch::Arm64;
#[cfg(all(windows, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
compile_error!("shanjie-setup-ui supports only x86_64 and aarch64 Windows targets");

/// Formats the temporary MSI filename `bopomola-<major>.<minor>.<patch>-<arch>.msi`. Pure: the arch is a parameter, so the
/// tests give the same result on every host.
pub fn msi_temp_filename(version: Version, arch: MsiArch) -> String {
    format!("bopomola-{}-{}.msi", version.display(), arch.as_str())
}

/// Verifies streaming SHA-256 of `bytes` against `expected` in 64 KiB chunks.
pub fn verify_bytes_sha256(bytes: &[u8], expected: &[u8; 32]) -> Result<(), u32> {
    let mut hasher = Sha256::new();
    for chunk in bytes.chunks(65_536) {
        hasher.update(chunk);
    }
    let got = hasher.finalize();
    if sha256::ct_eq_32(&got, expected) {
        Ok(())
    } else {
        Err(ERR_EXTRACT_HASH_MISMATCH)
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use crate::sys_win::{self, wide_nul};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_SHARING_VIOLATION, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, IsValidSid, IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, DeleteFileW, FlushFileBuffers, GetDriveTypeW,
        GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW,
        GetVolumeInformationByHandleW, ReadFile, RemoveDirectoryW, WriteFile,
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_FLAG_SEQUENTIAL_SCAN, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_TYPE_DISK, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    const DELETE_RIGHT: u32 = 0x0001_0000;
    // `GetDriveTypeW` results and `FILE_PERSISTENT_ACLS`: windows-sys has them behind features this crate does not turn on.
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;
    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    /// How long taking the lock waits for another program that has just opened the new file (a virus scanner): 40 × 50 ms.
    const LOCK_TRIES: u32 = 40;
    const LOCK_WAIT_MS: u64 = 50;

    fn is_open(h: HANDLE) -> bool {
        !h.is_null() && h != INVALID_HANDLE_VALUE
    }

    /// RAII handle to an extracted MSI in a protected temporary directory.
    ///
    /// Until drop it keeps the directory open without `FILE_SHARE_DELETE` and the MSI open with `FILE_SHARE_READ` only: an
    /// ordinary write, delete or rename of either is refused while Windows Installer reads `bopomola-<ver>-<arch>.msi`. What that
    /// does not cover is at the top of this file.
    pub struct ExtractedMsi {
        dir_wide: Vec<u16>,
        file_wide: Vec<u16>,
        dir_handle: HANDLE,
        /// The verified MSI, open for reading; others may only read.
        lock_handle: HANDLE,
        file_created: bool,
    }

    impl ExtractedMsi {
        /// NUL-terminated UTF-16 path to the verified `bopomola-<ver>-<arch>.msi` file.
        pub fn msi_path_wide(&self) -> &[u16] {
            &self.file_wide
        }
    }

    impl Drop for ExtractedMsi {
        fn drop(&mut self) {
            // SAFETY: best-effort cleanup on every exit path; handles and buffers are owned by self.
            // `DeleteFileW` runs ONLY when `file_created` is true, and `ExtractedMsi` is constructed
            // ONLY after `verify_dir_handle_and_owner` has succeeded.
            unsafe {
                // Before the delete, which the lock would refuse too.
                if is_open(self.lock_handle) {
                    CloseHandle(self.lock_handle);
                    self.lock_handle = INVALID_HANDLE_VALUE;
                }
                if self.file_created && !self.file_wide.is_empty() {
                    DeleteFileW(self.file_wide.as_ptr());
                }
                if is_open(self.dir_handle) {
                    CloseHandle(self.dir_handle);
                    self.dir_handle = INVALID_HANDLE_VALUE;
                }
                if !self.dir_wide.is_empty() {
                    RemoveDirectoryW(self.dir_wide.as_ptr());
                }
            }
        }
    }

    fn read_embedded_resource() -> Result<&'static [u8], u32> {
        // SAFETY: reads read-only PE resource mapped into the current module image.
        unsafe {
            let hmod = GetModuleHandleW(std::ptr::null());
            if hmod.is_null() {
                return Err(ERR_EXTRACT_RESOURCE_MISSING);
            }
            let hres = FindResourceW(
                hmod,
                EMBEDDED_MSI_RES_ID as usize as *const u16,
                RT_RCDATA_ID as usize as *const u16,
            );
            if hres.is_null() {
                return Err(ERR_EXTRACT_RESOURCE_MISSING);
            }
            let size = SizeofResource(hmod, hres) as usize;
            if size == 0 || size > MAX_EMBEDDED_MSI_BYTES {
                return Err(ERR_EXTRACT_RESOURCE_MISSING);
            }
            let hglob = LoadResource(hmod, hres);
            if hglob.is_null() {
                return Err(ERR_EXTRACT_RESOURCE_MISSING);
            }
            let ptr = LockResource(hglob) as *const u8;
            if ptr.is_null() {
                return Err(ERR_EXTRACT_RESOURCE_MISSING);
            }
            let slice = std::slice::from_raw_parts(ptr, size);
            validate_msi_header(slice)?;
            Ok(slice)
        }
    }

    /// Where the directory may go, in order of preference.
    pub(super) fn parent_candidates(elevated: bool) -> Vec<String> {
        if elevated {
            let mut buf = vec![0u16; 512];
            // SAFETY: queries system Windows directory into bounded buffer.
            let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n == 0 || n >= buf.len() {
                return Vec::new();
            }
            match String::from_utf16(&buf[..n]) {
                Ok(win) => vec![format!("{}\\Temp", win.trim_end_matches('\\'))],
                Err(_) => Vec::new(),
            }
        } else {
            match sys_win::local_app_data() {
                // `Temp` may be missing, or a link to a volume that cannot be used: then the folder above it.
                Some(l) => vec![format!("{l}\\Temp"), l],
                None => Vec::new(),
            }
            .into_iter()
            // The whole profile may be on such a volume. Every user may make a folder here.
            .chain(sys_win::program_data())
            .collect()
        }
    }

    /// The final path of an open file or directory in its `X:\...` form; `None` when it is not on a drive of this computer.
    fn final_local_path(h: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: a live handle and a bounded buffer; flags 0 are FILE_NAME_NORMALIZED | VOLUME_NAME_DOS.
            let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
            if n == 0 || n > 32_768 {
                return None;
            }
            if n < buf.len() {
                return local_drive_path(&String::from_utf16(&buf[..n]).ok()?);
            }
            buf.resize(n + 1, 0);
        }
    }

    /// `candidate` with every link resolved, when it is an existing directory on a local volume that keeps ACLs.
    fn usable_parent(candidate: &str) -> Option<String> {
        let wide = wide_nul(candidate);
        // SAFETY: opens an existing directory for its attributes, following links; closed below.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if !is_open(h) {
            return None;
        }
        // SAFETY: queries through the live handle into locals; the name buffers are not asked for.
        let (is_dir, acls) = unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            let is_dir = GetFileInformationByHandle(h, &mut info) != 0
                && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
            let mut flags = 0u32;
            let ok = GetVolumeInformationByHandleW(
                h,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            );
            (is_dir, ok != 0 && (flags & FILE_PERSISTENT_ACLS) != 0)
        };
        let path = final_local_path(h);
        // SAFETY: the handle opened above.
        unsafe { CloseHandle(h) };
        let path = path?;
        let root = wide_nul(&format!("{}\\", &path[..2]));
        // SAFETY: a NUL-terminated `X:\` root.
        let drive = unsafe { GetDriveTypeW(root.as_ptr()) };
        (is_dir && acls && matches!(drive, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK)).then_some(path)
    }

    /// A security descriptor made from SDDL, freed on drop.
    struct OwnedSd(PSECURITY_DESCRIPTOR);

    impl OwnedSd {
        fn from_sddl(sddl: &str) -> Result<Self, u32> {
            let wide = wide_nul(sddl);
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: converts validated SDDL string into a self-relative security descriptor freed via LocalFree.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || sd.is_null() {
                return Err(ERR_EXTRACT_TEMP_FAILED);
            }
            Ok(Self(sd))
        }

        /// Valid while `self` lives.
        fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0 as *mut c_void,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for OwnedSd {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW, freed once.
            unsafe { LocalFree(self.0) };
        }
    }

    /// Volume serial number and file index: the same file, whatever its path says.
    type FileId = (u32, u32, u32);

    fn file_info(h: HANDLE) -> Option<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: fills a zeroed local through a live handle.
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            (GetFileInformationByHandle(h, &mut info) != 0).then_some(info)
        }
    }

    fn file_id(info: &BY_HANDLE_FILE_INFORMATION) -> FileId {
        (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow)
    }

    /// Opens the written MSI for reading and lets others only read it. The caller closes the handle.
    fn open_locked(file_wide: &[u16]) -> Result<HANDLE, u32> {
        for attempt in 0..LOCK_TRIES {
            // SAFETY: opens the file just written, not following a link in its place.
            let h = unsafe {
                CreateFileW(
                    file_wide.as_ptr(),
                    FILE_GENERIC_READ,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN,
                    std::ptr::null_mut(),
                )
            };
            if is_open(h) {
                return Ok(h);
            }
            // SAFETY: reads this thread's last error.
            if unsafe { GetLastError() } != ERROR_SHARING_VIOLATION {
                break;
            }
            if attempt + 1 < LOCK_TRIES {
                std::thread::sleep(std::time::Duration::from_millis(LOCK_WAIT_MS));
            }
        }
        Err(ERR_EXTRACT_TEMP_FAILED)
    }

    /// Whether the locked file is the one that was written, at the path Windows Installer gets, with the expected bytes on disk.
    fn verify_locked(h: HANDLE, written: FileId, len: usize, path: &str, expected: &[u8; 32]) -> Result<(), u32> {
        let info = file_info(h).ok_or(ERR_EXTRACT_TEMP_FAILED)?;
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        // SAFETY: a live handle.
        let on_disk = unsafe { GetFileType(h) } == FILE_TYPE_DISK;
        if !on_disk
            || (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) != 0
            || info.nNumberOfLinks != 1
            || file_id(&info) != written
            || size != len as u64
            || final_local_path(h).as_deref() != Some(path)
        {
            return Err(ERR_EXTRACT_TEMP_FAILED);
        }
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0usize;
        loop {
            let mut got = 0u32;
            // SAFETY: reads into a live buffer of the given length.
            if unsafe { ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, &mut got, std::ptr::null_mut()) } == 0 {
                return Err(ERR_EXTRACT_TEMP_FAILED);
            }
            if got == 0 {
                break;
            }
            total += got as usize;
            hasher.update(&buf[..got as usize]);
        }
        if total != len || !sha256::ct_eq_32(&hasher.finalize(), expected) {
            return Err(ERR_EXTRACT_HASH_MISMATCH);
        }
        Ok(())
    }

    fn verify_dir_handle_and_owner(
        dir_handle: HANDLE,
        dir_path: &str,
        elevated: bool,
        user_sid_bytes: &[u8],
    ) -> Result<(), u32> {
        // The parent was resolved before the directory was created: the same path now means that nothing above it was swapped.
        if final_local_path(dir_handle).as_deref() != Some(dir_path) {
            return Err(ERR_EXTRACT_TEMP_FAILED);
        }
        // SAFETY: queries metadata and owner SID of the pinned directory handle.
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(dir_handle, &mut info) == 0 {
                return Err(ERR_EXTRACT_TEMP_FAILED);
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
                || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(ERR_EXTRACT_TEMP_FAILED);
            }

            let mut owner_sid: PSID = std::ptr::null_mut();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let rc = GetSecurityInfo(
                dir_handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            if rc != 0 || sd.is_null() {
                if !sd.is_null() {
                    LocalFree(sd);
                }
                return Err(ERR_EXTRACT_TEMP_FAILED);
            }

            let owner_ok = if !owner_sid.is_null() && IsValidSid(owner_sid) != 0 {
                let user_psid = user_sid_bytes.as_ptr() as PSID;
                let matches_user = !user_sid_bytes.is_empty() && EqualSid(owner_sid, user_psid) != 0;
                if elevated {
                    matches_user
                        || IsWellKnownSid(owner_sid, WinBuiltinAdministratorsSid) != 0
                        || IsWellKnownSid(owner_sid, WinLocalSystemSid) != 0
                } else {
                    matches_user
                }
            } else {
                false
            };

            LocalFree(sd);
            if owner_ok {
                Ok(())
            } else {
                Err(ERR_EXTRACT_TEMP_FAILED)
            }
        }
    }

    /// Extracts embedded `RT_RCDATA` ID 101 into a freshly created protected directory and verifies
    /// its streaming SHA-256 against `expected_sha256`.
    pub fn extract_embedded_msi(
        bundled_version: Version,
        expected_sha256: &[u8; 32],
        elevated: bool,
        user_sid_bytes: &[u8],
        user_sid_str: &str,
    ) -> Result<ExtractedMsi, u32> {
        let msi_bytes = read_embedded_resource()?;
        extract_bytes_to_protected_dir(
            msi_bytes,
            bundled_version,
            expected_sha256,
            elevated,
            user_sid_bytes,
            user_sid_str,
        )
    }

    /// Core hardened extraction routine, separated so unit tests can exercise it with synthetic bytes
    /// and tampered SHA-256 hashes without needing an embedded resource.
    pub fn extract_bytes_to_protected_dir(
        msi_bytes: &[u8],
        bundled_version: Version,
        expected_sha256: &[u8; 32],
        elevated: bool,
        user_sid_bytes: &[u8],
        user_sid_str: &str,
    ) -> Result<ExtractedMsi, u32> {
        let token = (elevated, user_sid_bytes, user_sid_str);
        extract_under(&parent_candidates(elevated), msi_bytes, bundled_version, expected_sha256, token, |_| {})
    }

    /// `extract_bytes_to_protected_dir` under the first usable directory of `parents`. `unlocked` is called with the MSI's path in
    /// the one moment when it has no handle open, between writing and locking; the tests put another program's work there.
    /// `token` is whether the process is elevated, and the user's SID as bytes and as a string.
    pub(super) fn extract_under(
        parents: &[String],
        msi_bytes: &[u8],
        bundled_version: Version,
        expected_sha256: &[u8; 32],
        (elevated, user_sid_bytes, user_sid_str): (bool, &[u8], &str),
        unlocked: impl FnOnce(&str),
    ) -> Result<ExtractedMsi, u32> {
        validate_msi_header(msi_bytes)?;

        let mut rand_bytes = [0u8; 16];
        if !sys_win::bcrypt_random(&mut rand_bytes) {
            return Err(ERR_EXTRACT_TEMP_FAILED);
        }

        let sddl = build_temp_dir_sddl(elevated, user_sid_str).map_err(|_| ERR_EXTRACT_TEMP_FAILED)?;
        let dir_sd = OwnedSd::from_sddl(&sddl)?;
        let sddl = build_msi_file_sddl(elevated, user_sid_str).map_err(|_| ERR_EXTRACT_TEMP_FAILED)?;
        let file_sd = OwnedSd::from_sddl(&sddl)?;

        // Atomic creation with protected DACL; an existing directory is never used.
        let dir_name = format_temp_dir_name(&rand_bytes);
        let dir_str = parents
            .iter()
            .filter_map(|p| usable_parent(p))
            .map(|p| format!("{p}\\{dir_name}"))
            // SAFETY: valid NUL-terminated path and SECURITY_ATTRIBUTES.
            .find(|d| unsafe { CreateDirectoryW(wide_nul(d).as_ptr(), &dir_sd.attributes()) } != 0)
            .ok_or(ERR_EXTRACT_TEMP_FAILED)?;
        let file_str = format!("{dir_str}\\{}", msi_temp_filename(bundled_version, BUILD_MSI_ARCH));
        let dir_wide = wide_nul(&dir_str);
        let file_wide = wide_nul(&file_str);

        // Pin directory handle WITHOUT FILE_SHARE_DELETE and with OPEN_REPARSE_POINT.
        // SAFETY: opens the directory just created; closed by guard on error or ExtractedMsi::drop.
        let dir_handle = unsafe {
            CreateFileW(
                dir_wide.as_ptr(),
                READ_CONTROL | FILE_LIST_DIRECTORY | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if !is_open(dir_handle) {
            return Err(ERR_EXTRACT_TEMP_FAILED);
        }

        // Verify final path, handle attributes (!REPARSE_POINT) and owner BEFORE constructing ExtractedMsi.
        // On failure, ONLY CloseHandle — NEVER call DeleteFileW or RemoveDirectoryW
        // on an unverified or reparse directory.
        if let Err(code) = verify_dir_handle_and_owner(dir_handle, &dir_str, elevated, user_sid_bytes) {
            unsafe { CloseHandle(dir_handle) };
            return Err(code);
        }

        // Construct ExtractedMsi only after directory verification succeeds so Drop cleans up safely.
        let mut extracted = ExtractedMsi {
            dir_wide,
            file_wide,
            dir_handle,
            lock_handle: INVALID_HANDLE_VALUE,
            file_created: false,
        };

        // Create bopomola-<ver>-<arch>.msi with CREATE_NEW | FILE_FLAG_OPEN_REPARSE_POINT.
        // SAFETY: creates a brand-new regular file inside our pinned, owner-verified directory.
        let file_handle = unsafe {
            CreateFileW(
                extracted.file_wide.as_ptr(),
                FILE_GENERIC_WRITE | DELETE_RIGHT,
                FILE_SHARE_READ,
                &file_sd.attributes(),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };

        if !is_open(file_handle) {
            drop(extracted);
            return Err(ERR_EXTRACT_TEMP_FAILED);
        }
        extracted.file_created = true;

        // Stream-write in 64 KiB chunks while computing SHA-256.
        let mut hasher = Sha256::new();
        let mut write_ok = true;
        for chunk in msi_bytes.chunks(65_536) {
            hasher.update(chunk);
            let mut offset = 0usize;
            while offset < chunk.len() {
                let mut written = 0u32;
                let rem = &chunk[offset..];
                // SAFETY: writes from live slice into valid file handle.
                let ok = unsafe {
                    WriteFile(
                        file_handle,
                        rem.as_ptr(),
                        rem.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 || written == 0 {
                    write_ok = false;
                    break;
                }
                offset += written as usize;
            }
            if !write_ok {
                break;
            }
        }

        let written = file_info(file_handle).map(|i| file_id(&i));

        // SAFETY: flush and close the write handle: Windows Installer denies writing when it opens the file, so it would fail.
        unsafe {
            if write_ok {
                let _ = FlushFileBuffers(file_handle);
            }
            CloseHandle(file_handle);
        }

        let Some(written) = written.filter(|_| write_ok) else {
            drop(extracted);
            return Err(ERR_EXTRACT_TEMP_FAILED);
        };

        let computed = hasher.finalize();
        if !sha256::ct_eq_32(&computed, expected_sha256) {
            drop(extracted);
            return Err(ERR_EXTRACT_HASH_MISMATCH);
        }

        unlocked(&file_str);
        extracted.lock_handle = open_locked(&extracted.file_wide)?;
        verify_locked(extracted.lock_handle, written, msi_bytes.len(), &file_str, expected_sha256)?;
        Ok(extracted)
    }
}

#[cfg(windows)]
pub use win_impl::{extract_bytes_to_protected_dir, extract_embedded_msi, ExtractedMsi};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msi_header_validation_rejects_empty_oversize_and_non_ole2() {
        assert_eq!(validate_msi_header(&[]), Err(ERR_EXTRACT_RESOURCE_MISSING));
        assert_eq!(validate_msi_header(b"MZ\x90\x00\x03\x00\x00\x00"), Err(ERR_EXTRACT_RESOURCE_MISSING));
        assert_eq!(validate_msi_header(&MSI_OLE2_MAGIC[..7]), Err(ERR_EXTRACT_RESOURCE_MISSING));
        assert_eq!(validate_msi_header(&MSI_OLE2_MAGIC), Ok(()));
    }

    #[test]
    fn sddl_builder_validates_sid_and_separates_elevated_from_user() {
        assert_eq!(
            build_temp_dir_sddl(true, "ignored").unwrap(),
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        );
        assert_eq!(
            build_temp_dir_sddl(false, "S-1-5-21-100-200-300-1001").unwrap(),
            "O:S-1-5-21-100-200-300-1001D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-100-200-300-1001)S:(ML;;NW;;;ME)"
        );
        assert_eq!(build_msi_file_sddl(true, "ignored").unwrap(), "D:P(A;;FA;;;SY)(A;;FA;;;BA)");
        // The user reads the MSI and nothing more, as its owner too.
        assert_eq!(
            build_msi_file_sddl(false, "S-1-5-21-100-200-300-1001").unwrap(),
            "O:S-1-5-21-100-200-300-1001D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;S-1-5-21-100-200-300-1001)(A;;RC;;;OW)S:(ML;;NW;;;ME)"
        );
        for bad_sid in [
            "",
            "S-1-5-21-1)(A;;FA;;;WD",
            "WD",
            "S-2-5-21-1001",
            "S-1-5-",
            "S-1-5-abc",
        ] {
            assert!(build_temp_dir_sddl(false, bad_sid).is_err(), "must reject {bad_sid:?}");
            assert!(build_msi_file_sddl(false, bad_sid).is_err(), "must reject {bad_sid:?}");
        }
    }

    #[test]
    fn only_a_path_on_a_drive_letter_is_local() {
        assert_eq!(local_drive_path(r"\\?\C:\one\two\Temp").as_deref(), Some(r"C:\one\two\Temp"));
        assert_eq!(local_drive_path(r"\\?\d:\").as_deref(), Some("d:"));
        for no in [
            r"\\?\UNC\server\share\x",
            r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\x",
            r"\\?\GLOBALROOT\Device\HarddiskVolume3\x",
            r"\\server\share",
            r"C:\one\two",
            r"\\?\C:relative",
            r"\\?\C:",
            r"\\?\",
            "",
        ] {
            assert_eq!(local_drive_path(no), None, "must reject {no:?}");
        }
        assert_eq!(local_drive_path(&format!(r"\\?\C:\a{}b", '\0')), None);
    }

    #[test]
    fn random_dir_name_format_and_sha256_mismatch_abort() {
        let name = format_temp_dir_name(&[0xAB; 16]);
        assert_eq!(name, "shanjie-setup-abababababababababababababababab");

        let mut payload = MSI_OLE2_MAGIC.to_vec();
        payload.extend_from_slice(b"synthetic-msi-body");
        let good = sha256::digest(&payload);
        assert_eq!(verify_bytes_sha256(&payload, &good), Ok(()));

        let mut tampered = payload.clone();
        tampered[10] ^= 0x01;
        assert_eq!(verify_bytes_sha256(&tampered, &good), Err(ERR_EXTRACT_HASH_MISMATCH));
    }

    #[test]
    fn msi_temp_filename_formats_version_and_arch_without_separators_or_spaces() {
        // The arch is a parameter, so both names are asserted on any host (Apple Silicon Mac, x64 or ARM64 Windows).
        let v = Version { major: 1, minor: 2, patch: 3 };
        let edge = Version { major: 0, minor: 0, patch: 65535 };
        for (arch, tail) in [(MsiArch::X64, "x64"), (MsiArch::Arm64, "arm64")] {
            let name = msi_temp_filename(v, arch);
            assert_eq!(name, format!("bopomola-1.2.3-{tail}.msi"));
            assert!(!name.contains(['/', '\\', ' ']));
            let name = msi_temp_filename(edge, arch);
            assert_eq!(name, format!("bopomola-0.0.65535-{tail}.msi"));
            assert!(!name.contains(['/', '\\', ' ']));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_extract_verifies_hash_and_cleans_up_on_drop_and_mismatch() {
        use crate::sys_win;
        use std::path::PathBuf;

        let facts = sys_win::process_token_facts().expect("process token facts");
        let mut payload = MSI_OLE2_MAGIC.to_vec();
        payload.extend_from_slice(&[0x42u8; 4096]);
        let good_hash = sha256::digest(&payload);
        let ver = Version { major: 1, minor: 2, patch: 3 };

        // 1. Valid extraction creates file, and Drop removes both file and directory.
        let extracted = extract_bytes_to_protected_dir(
            &payload,
            ver,
            &good_hash,
            facts.elevated,
            &facts.user_sid,
            &facts.user_sid_str,
        )
        .expect("extract valid bytes");
        let msi_path_str = String::from_utf16_lossy(
            extracted.msi_path_wide().strip_suffix(&[0]).unwrap_or(extracted.msi_path_wide()),
        );
        assert!(
            msi_path_str.ends_with(&format!("\\bopomola-1.2.3-{}.msi", BUILD_MSI_ARCH.as_str())),
            "unexpected extracted path: {msi_path_str}"
        );
        let msi_path = PathBuf::from(&msi_path_str);
        let dir_path = msi_path.parent().expect("parent dir").to_path_buf();
        assert!(msi_path.is_file(), "extracted msi must exist while guard is live");
        drop(extracted);
        assert!(!msi_path.exists(), "extracted msi must be removed on Drop");
        assert!(!dir_path.exists(), "extracted dir must be removed on Drop");

        // 2. Hash mismatch fails with ERR_EXTRACT_HASH_MISMATCH and leaves no file.
        let mut wrong_hash = good_hash;
        wrong_hash[0] ^= 0xFF;
        let err = extract_bytes_to_protected_dir(
            &payload,
            ver,
            &wrong_hash,
            facts.elevated,
            &facts.user_sid,
            &facts.user_sid_str,
        )
        .err();
        assert_eq!(err, Some(ERR_EXTRACT_HASH_MISMATCH));
    }
}

/// WIN-F01: what another program of the same user can do to the MSI between its extraction and the end of the installation.
#[cfg(all(test, windows))]
mod lock_tests {
    use super::win_impl::extract_under;
    use super::*;
    use crate::sys_win::{self, TokenFacts};
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, CreateRestrictedToken, FreeSid, ImpersonateLoggedOnUser, RevertToSelf,
        DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_NT_AUTHORITY, SID_AND_ATTRIBUTES, TOKEN_ALL_ACCESS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const SHARE_ALL: u32 = 7;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const VER: Version = Version { major: 1, minor: 2, patch: 3 };

    /// A folder of this test, resolved, removed on drop.
    struct Base(PathBuf);

    impl Base {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("sj-lock-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            let full = fs::canonicalize(&d).unwrap();
            Self(PathBuf::from(local_drive_path(full.to_str().unwrap()).expect("the temp folder is on a local drive")))
        }

        fn dir(&self, sub: &str) -> PathBuf {
            let d = self.0.join(sub);
            fs::create_dir_all(&d).unwrap();
            d
        }
    }

    impl Drop for Base {
        fn drop(&mut self) {
            // A virus scanner may still have a new MSI open.
            for _ in 0..20 {
                if fs::remove_dir_all(&self.0).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    fn payload() -> Vec<u8> {
        let mut p = MSI_OLE2_MAGIC.to_vec();
        // More than one read of the check from disk.
        p.extend((0..2_500_000u32).map(|i| (i % 251) as u8));
        p
    }

    /// Calls `body` with the SID of the Administrators group.
    fn with_admins<T>(body: impl FnOnce(PSID) -> T) -> T {
        let mut admins = std::ptr::null_mut();
        // SAFETY: the well-known SID S-1-5-32-544, freed after use.
        unsafe {
            assert_ne!(AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 32, 544, 0, 0, 0, 0, 0, 0, &mut admins), 0);
            let r = body(admins);
            FreeSid(admins);
            r
        }
    }

    /// The facts of this process, `elevated` meaning that this thread has the rights of an administrator in fact.
    fn facts() -> TokenFacts {
        let mut f = sys_win::process_token_facts().expect("process token facts");
        let mut member = 0;
        // SAFETY: checks the token of this thread, or of the process.
        with_admins(|sid| assert_ne!(unsafe { CheckTokenMembership(std::ptr::null_mut(), sid, &mut member) }, 0));
        f.elevated = member != 0;
        f
    }

    /// Runs `body` without the rights of an administrator: as it is in a process that has none, else with a token of this thread
    /// whose Administrators group only denies and which has no privileges. So a run as administrator (CI) sees the refusals too.
    fn as_plain_user(body: impl FnOnce(&TokenFacts)) {
        struct Revert(HANDLE);
        impl Drop for Revert {
            fn drop(&mut self) {
                // SAFETY: ends the impersonation of this thread and closes its token.
                unsafe {
                    RevertToSelf();
                    CloseHandle(self.0);
                }
            }
        }
        let _revert = facts().elevated.then(|| {
            // SAFETY: live handles and SID; the token of the process is closed here, the restricted one by `Revert`.
            with_admins(|sid| unsafe {
                let (mut own, mut plain): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
                assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own), 0);
                let off = SID_AND_ATTRIBUTES { Sid: sid, Attributes: 0 };
                let made = CreateRestrictedToken(own, DISABLE_MAX_PRIVILEGE, 1, &off, 0, std::ptr::null(), 0, std::ptr::null(), &mut plain);
                CloseHandle(own);
                assert_ne!(made, 0);
                assert_ne!(ImpersonateLoggedOnUser(plain), 0);
                Revert(plain)
            })
        });
        let f = facts();
        assert!(!f.elevated, "premise: not an administrator");
        body(&f);
    }

    /// Runs `body` for each way to extract: that of an administrator when this process is one, and that of a plain user.
    fn each(body: impl Fn(bool, &TokenFacts)) {
        let f = facts();
        if f.elevated {
            body(true, &f);
        }
        as_plain_user(|f| body(false, f));
    }

    fn extract(f: &TokenFacts, elevated: bool, parents: &[&Path], unlocked: impl FnOnce(&str)) -> Result<ExtractedMsi, u32> {
        let parents: Vec<String> = parents.iter().map(|p| p.to_str().unwrap().to_owned()).collect();
        let data = payload();
        let hash = sha256::digest(&data);
        extract_under(&parents, &data, VER, &hash, (elevated, &f.user_sid, &f.user_sid_str), unlocked)
    }

    fn path_of(e: &ExtractedMsi) -> PathBuf {
        PathBuf::from(String::from_utf16(e.msi_path_wide().strip_suffix(&[0]).unwrap()).unwrap())
    }

    fn os_error<T>(r: std::io::Result<T>) -> i32 {
        r.err().expect("must be refused").raw_os_error().unwrap()
    }

    fn refused<T>(r: std::io::Result<T>) -> bool {
        matches!(os_error(r), ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
    }

    fn junction(link: &Path, target: &Path) {
        let (l, t) = (link.to_owned(), target.to_owned());
        // On another thread, which has the token of the process: this one may be a plain user's, that cannot start a process.
        let out = std::thread::spawn(move || Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(l).arg(t).output().unwrap());
        assert!(out.join().unwrap().status.success(), "mklink /J failed");
        assert!(fs::symlink_metadata(link).unwrap().file_attributes() & 0x400 != 0, "premise: a reparse point");
    }

    #[test]
    fn the_msi_cannot_be_written_deleted_or_renamed_until_drop() {
        each(|elevated, f| {
            let base = Base::new(&format!("held-{elevated}"));
            let parent = base.dir("a\\b");
            let e = extract(f, elevated, &[&parent], |_| {}).expect("extract");
            let msi = path_of(&e);
            let dir = msi.parent().unwrap().to_path_buf();
            assert_eq!(dir.parent().unwrap(), parent);

            // Sharing everything, so that only the lock (or the ACL) can refuse.
            assert!(refused(OpenOptions::new().write(true).share_mode(SHARE_ALL).open(&msi)), "write");
            assert!(refused(OpenOptions::new().append(true).share_mode(SHARE_ALL).open(&msi)), "append");
            assert_eq!(os_error(fs::remove_file(&msi)), ERROR_SHARING_VIOLATION, "delete");
            assert_eq!(os_error(fs::rename(&msi, dir.join("x.msi"))), ERROR_SHARING_VIOLATION, "rename");
            let evil = dir.join("evil.msi");
            fs::write(&evil, b"evil").unwrap();
            assert!(refused(fs::rename(&evil, &msi)), "replace");
            fs::remove_file(&evil).unwrap();
            assert!(refused(fs::rename(&dir, parent.join("moved"))), "rename the directory");
            assert!(refused(fs::rename(base.0.join("a"), base.0.join("moved"))), "rename a directory above");

            // Windows Installer reads it, denying others to write.
            let mut same = Vec::new();
            let mut r = OpenOptions::new().read(true).share_mode(1).open(&msi).expect("a reader that denies writing");
            std::io::Read::read_to_end(&mut r, &mut same).unwrap();
            assert!(same == payload(), "the bytes on disk");
            drop(r);

            drop(e);
            assert!(!msi.exists() && !dir.exists(), "removed on drop");
            fs::rename(base.0.join("a"), base.0.join("moved")).expect("nothing is held after drop");
        });
    }

    #[test]
    fn a_file_put_in_its_place_before_the_lock_is_refused() {
        each(|elevated, f| {
            let base = Base::new(&format!("swap-{elevated}"));
            let parent = base.dir("p");
            let mut other = payload();
            *other.last_mut().unwrap() ^= 1;
            // The same bytes in another file are refused too: its maker may still be able to write to it.
            for (what, bytes) in [("other bytes", other), ("the same bytes", payload())] {
                let mut called = false;
                let r = extract(f, elevated, &[&parent], |msi| {
                    called = true;
                    fs::remove_file(msi).unwrap();
                    fs::write(msi, &bytes).unwrap();
                });
                assert!(called, "premise: the moment without a handle was reached");
                assert_eq!(r.err(), Some(ERR_EXTRACT_TEMP_FAILED), "{what}");
                assert_eq!(fs::read_dir(&parent).unwrap().count(), 0, "{what}: cleaned up");
            }
            // A second name of the same file.
            let link = base.0.join("second.msi");
            let r = extract(f, elevated, &[&parent], |msi| {
                let _ = fs::hard_link(msi, &link);
            });
            assert_eq!(r.is_err(), link.exists(), "refused exactly when the link could be made");
        });
    }

    /// Owner and DACL of a security descriptor as Windows writes them, the descriptor freed.
    fn sddl_of(sd: PSECURITY_DESCRIPTOR) -> String {
        let mut text = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: a live LocalAlloc descriptor; the text is copied before both are freed.
        unsafe {
            let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
            assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, what, &mut text, &mut len), 0);
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len as usize)).trim_end_matches('\0').to_owned();
            LocalFree(text.cast());
            LocalFree(sd);
            s
        }
    }

    /// The ACL is what keeps a plain user out before the lock. Read back, so that a run as administrator (CI) checks it too.
    #[test]
    fn the_msi_has_its_own_acl_before_the_lock() {
        each(|elevated, f| {
            let base = Base::new(&format!("sddl-{elevated}"));
            let mut on_disk = String::new();
            let e = extract(f, elevated, &[&base.dir("p")], |msi| {
                let mut sd = std::ptr::null_mut();
                let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
                // SAFETY: a NUL-terminated path; only the descriptor is asked for.
                let rc = unsafe {
                    GetNamedSecurityInfoW(
                        sys_win::wide_nul(msi).as_ptr(),
                        SE_FILE_OBJECT,
                        what,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut sd,
                    )
                };
                assert_eq!(rc, 0);
                on_disk = sddl_of(sd);
            });
            assert!(e.is_ok());
            let want = sys_win::wide_nul(&build_msi_file_sddl(elevated, &f.user_sid_str).unwrap());
            let mut sd = std::ptr::null_mut();
            // SAFETY: NUL-terminated SDDL, freed in `sddl_of`.
            assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(want.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) }, 0);
            // The administrators' form names no owner.
            let dacl = |s: &str| s[s.find("D:").expect("a DACL")..].to_owned();
            let want = sddl_of(sd);
            assert_eq!(dacl(&on_disk), dacl(&want));
            if !elevated {
                assert_eq!(on_disk, want, "the owner too");
            }
        });
    }

    /// The same file with other bytes: only the second hash can tell. An administrator can write to it before the lock.
    #[test]
    fn a_change_in_place_before_the_lock_is_found_on_disk() {
        each(|elevated, f| {
            let base = Base::new(&format!("inplace-{elevated}"));
            let parent = base.dir("p");
            let mut wrote = Ok(());
            let r = extract(f, elevated, &[&parent], |msi| {
                wrote = OpenOptions::new().write(true).open(msi).and_then(|mut h| std::io::Write::write_all(&mut h, &[0xD1]));
            });
            if elevated {
                wrote.expect("premise: an administrator can write to it");
                assert_eq!(r.err(), Some(ERR_EXTRACT_HASH_MISMATCH));
                assert_eq!(fs::read_dir(&parent).unwrap().count(), 0, "cleaned up");
            } else {
                assert_eq!(os_error(wrote), ERROR_ACCESS_DENIED);
                assert!(r.is_ok());
            }
        });
    }

    #[test]
    fn a_plain_user_has_three_places_and_the_last_one_works() {
        let (local, program_data) = (sys_win::local_app_data().unwrap(), sys_win::program_data().unwrap());
        assert_eq!(super::win_impl::parent_candidates(false), [format!("{local}\\Temp"), local, program_data.clone()]);
        as_plain_user(|f| {
            let e = extract(f, false, &[Path::new(&program_data)], |_| {}).expect("extract under ProgramData");
            let msi = path_of(&e);
            drop(e);
            assert!(!msi.parent().unwrap().exists());
        });
    }

    #[test]
    fn a_plain_user_cannot_open_it_for_writing_before_the_lock() {
        // FILE_WRITE_DATA, FILE_APPEND_DATA, FILE_WRITE_ATTRIBUTES, WRITE_DAC, WRITE_OWNER.
        const RIGHTS: [u32; 5] = [0x2, 0x4, 0x100, 0x0004_0000, 0x0008_0000];
        as_plain_user(|f| {
            let base = Base::new("acl");
            let mut seen = Vec::new();
            let e = extract(f, false, &[&base.dir("p")], |msi| {
                for right in RIGHTS {
                    let r = OpenOptions::new().access_mode(right).share_mode(SHARE_ALL).open(msi);
                    seen.push((right, r.err().and_then(|e| e.raw_os_error())));
                }
            });
            assert!(e.is_ok());
            assert_eq!(seen.len(), RIGHTS.len(), "premise: the moment without a handle was reached");
            assert!(seen.iter().all(|(_, e)| *e == Some(ERROR_ACCESS_DENIED)), "{seen:?}");
        });
    }

    #[test]
    fn a_junction_above_it_is_resolved_and_can_be_moved_without_effect() {
        each(|elevated, f| {
            let base = Base::new(&format!("junction-{elevated}"));
            let (real, evil, link) = (base.dir("real"), base.dir("evil"), base.0.join("link"));
            junction(&link, &real);
            // With redirection guard on (an SSH session has it), Windows follows only junctions that an administrator made.
            const ERROR_UNTRUSTED_MOUNT_POINT: i32 = 448;
            if fs::read_dir(&link).err().and_then(|e| e.raw_os_error()) == Some(ERROR_UNTRUSTED_MOUNT_POINT) {
                println!("note: this process may not follow the junction, only the refusal was checked");
                assert_eq!(extract(f, elevated, &[&link], |_| {}).err(), Some(ERR_EXTRACT_TEMP_FAILED));
                fs::remove_dir(&link).unwrap();
                return;
            }
            let e = extract(f, elevated, &[&link], |_| {}).expect("extract through a junction");
            let msi = path_of(&e);
            assert_eq!(msi.parent().unwrap().parent().unwrap(), real, "the path has no link in it");

            let name = msi.strip_prefix(&real).unwrap().to_path_buf();
            fs::create_dir_all(evil.join(name.parent().unwrap())).unwrap();
            fs::write(evil.join(&name), b"evil").unwrap();
            fs::remove_dir(&link).unwrap();
            junction(&link, &evil);
            assert_eq!(fs::read(link.join(&name)).unwrap(), b"evil", "premise: the junction now leads elsewhere");
            assert!(fs::read(&msi).unwrap() == payload());
            drop(e);
            assert!(evil.join(&name).exists(), "drop removes only its own file");
            assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
            fs::remove_dir(&link).unwrap();
        });
    }

    #[test]
    fn a_parent_that_cannot_be_used_gives_way_to_the_next() {
        let f = facts();
        let base = Base::new("parents");
        let good = base.dir("good");
        let file = base.0.join("file");
        fs::write(&file, b"x").unwrap();
        let missing = base.0.join("missing");
        let e = extract(&f, false, &[&missing, &file, &good], |_| {}).expect("the third is usable");
        assert_eq!(path_of(&e).parent().unwrap().parent().unwrap(), good);
        drop(e);
        assert_eq!(extract(&f, false, &[&missing, &file], |_| {}).err(), Some(ERR_EXTRACT_TEMP_FAILED));
        assert_eq!(extract(&f, false, &[], |_| {}).err(), Some(ERR_EXTRACT_TEMP_FAILED));
    }

    #[test]
    fn tmp_and_temp_are_not_read() {
        let base = Base::new("tmpvar");
        // In a child process: the variables of this one are shared by all tests.
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "extract::lock_tests::child_shows_where_it_extracts", "--ignored", "--nocapture"]);
        for name in ["TMP", "TEMP", "LOCALAPPDATA"] {
            child.env(name, &base.0);
        }
        let text = String::from_utf8_lossy(&child.output().unwrap().stdout).into_owned();
        let at = text.lines().find_map(|l| l.split_once("extracted to ").map(|(_, p)| p.to_owned())).expect("the child extracted");
        assert!(!Path::new(&at).starts_with(&base.0), "{at}");
    }

    #[test]
    #[ignore = "run by tmp_and_temp_are_not_read"]
    fn child_shows_where_it_extracts() {
        let f = facts();
        let data = payload();
        let e = extract_bytes_to_protected_dir(&data, VER, &sha256::digest(&data), f.elevated, &f.user_sid, &f.user_sid_str).unwrap();
        println!("extracted to {}", path_of(&e).display());
    }

    /// The Windows Installer calls of these tests, from `System32\msi.dll`.
    mod msi_dll {
        use crate::sys_win::{load_system32_dll, wide_nul};
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

        macro_rules! call {
            ($name:literal, ($($t:ty),*), $($a:expr),*) => {{
                // SAFETY: the documented signature of the function named, with live arguments.
                unsafe {
                    let p = GetProcAddress(load_system32_dll("msi.dll"), concat!($name, "\0").as_ptr()).expect($name);
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn($($t),*) -> u32>(p)($($a),*)
                }
            }};
        }

        pub fn open(path: &[u16], persist: usize) -> Result<u32, u32> {
            let mut h = 0u32;
            match call!("MsiOpenDatabaseW", (*const u16, usize, *mut u32), path.as_ptr(), persist, &mut h) {
                0 => Ok(h),
                e => Err(e),
            }
        }
        pub fn close(h: u32) {
            call!("MsiCloseHandle", (u32), h);
        }
        pub fn commit(h: u32) {
            assert_eq!(call!("MsiDatabaseCommit", (u32), h), 0);
        }
        pub fn sql(db: u32, q: &str) {
            let (mut v, q_w) = (0u32, wide_nul(q));
            assert_eq!(call!("MsiDatabaseOpenViewW", (u32, *const u16, *mut u32), db, q_w.as_ptr(), &mut v), 0, "{q}");
            assert_eq!(call!("MsiViewExecute", (u32, u32), v, 0), 0, "{q}");
            close(v);
        }
        pub fn summary(db: u32, texts: &[(u32, &str)], numbers: &[(u32, i32)]) {
            let mut s = 0u32;
            assert_eq!(call!("MsiGetSummaryInformationW", (u32, *const u16, u32, *mut u32), db, std::ptr::null(), 20, &mut s), 0);
            let set = |id: u32, ty: u32, n: i32, t: *const u16| {
                call!("MsiSummaryInfoSetPropertyW", (u32, u32, u32, i32, *const u8, *const u16), s, id, ty, n, std::ptr::null(), t)
            };
            for (id, t) in texts {
                let t = wide_nul(t);
                assert_eq!(set(*id, 30, 0, t.as_ptr()), 0, "summary {id}");
            }
            for (id, n) in numbers {
                assert_eq!(set(*id, 3, *n, std::ptr::null()), 0, "summary {id}");
            }
            assert_eq!(call!("MsiSummaryInfoPersist", (u32), s), 0);
            close(s);
        }
        pub fn verify_package(path: &[u16]) -> u32 {
            call!("MsiVerifyPackageW", (*const u16), path.as_ptr())
        }
        pub fn install_silently(path: &[u16], props: &str) -> u32 {
            let props = wide_nul(props);
            call!("MsiSetInternalUI", (u32, *mut usize), 2, std::ptr::null_mut());
            call!("MsiInstallProductW", (*const u16, *const u16), path.as_ptr(), props.as_ptr())
        }
        pub fn product_state(code: &str) -> i32 {
            let code = wide_nul(code);
            call!("MsiQueryProductStateW", (*const u16), code.as_ptr()) as i32
        }
    }

    const NOTHING_PRODUCT: &str = "{6F1B1D0C-2E53-4B0E-9C55-0B6B7D3A9F01}";

    /// A package that installs nothing: no files, no components, and no action that registers a product. Without the empty tables
    /// the standard actions end in 1603.
    fn nothing_package(base: &Base) -> Vec<u8> {
        let p = base.0.join("nothing.msi");
        // 3 is MSIDBOPEN_CREATE.
        let db = msi_dll::open(&sys_win::wide_nul(p.to_str().unwrap()), 3).expect("create a database");
        msi_dll::sql(db, "CREATE TABLE `Property` (`Property` CHAR(72) NOT NULL, `Value` CHAR(0) NOT NULL LOCALIZABLE PRIMARY KEY `Property`)");
        for (k, v) in [
            ("ProductCode", NOTHING_PRODUCT),
            ("ProductName", "sj lock test"),
            ("ProductVersion", "1.0.0"),
            ("ProductLanguage", "1033"),
            ("Manufacturer", "test"),
            ("MSIFASTINSTALL", "7"),
        ] {
            msi_dll::sql(db, &format!("INSERT INTO `Property` (`Property`, `Value`) VALUES ('{k}', '{v}')"));
        }
        msi_dll::sql(
            db,
            "CREATE TABLE `InstallExecuteSequence` (`Action` CHAR(72) NOT NULL, `Condition` CHAR(255), `Sequence` SHORT PRIMARY KEY `Action`)",
        );
        for q in [
            "CREATE TABLE `Directory` (`Directory` CHAR(72) NOT NULL, `Directory_Parent` CHAR(72), `DefaultDir` CHAR(255) NOT NULL LOCALIZABLE PRIMARY KEY `Directory`)",
            "INSERT INTO `Directory` (`Directory`, `DefaultDir`) VALUES ('TARGETDIR', 'SourceDir')",
            "CREATE TABLE `Component` (`Component` CHAR(72) NOT NULL, `ComponentId` CHAR(38), `Directory_` CHAR(72) NOT NULL, `Attributes` SHORT NOT NULL, `Condition` CHAR(255), `KeyPath` CHAR(72) PRIMARY KEY `Component`)",
            "CREATE TABLE `Feature` (`Feature` CHAR(38) NOT NULL, `Feature_Parent` CHAR(38), `Title` CHAR(64) LOCALIZABLE, `Description` CHAR(255) LOCALIZABLE, `Display` SHORT, `Level` SHORT NOT NULL, `Directory_` CHAR(72), `Attributes` SHORT NOT NULL PRIMARY KEY `Feature`)",
            "CREATE TABLE `FeatureComponents` (`Feature_` CHAR(38) NOT NULL, `Component_` CHAR(72) NOT NULL PRIMARY KEY `Feature_`, `Component_`)",
            "CREATE TABLE `File` (`File` CHAR(72) NOT NULL, `Component_` CHAR(72) NOT NULL, `FileName` CHAR(255) NOT NULL LOCALIZABLE, `FileSize` LONG NOT NULL, `Version` CHAR(72), `Language` CHAR(20), `Attributes` SHORT, `Sequence` SHORT NOT NULL PRIMARY KEY `File`)",
        ] {
            msi_dll::sql(db, q);
        }
        for (a, n) in [("CostInitialize", 800), ("CostFinalize", 1000), ("InstallValidate", 1400), ("InstallInitialize", 1500), ("InstallFinalize", 6600)] {
            msi_dll::sql(db, &format!("INSERT INTO `InstallExecuteSequence` (`Action`, `Sequence`) VALUES ('{a}', {n})"));
        }
        let platform = if BUILD_MSI_ARCH == MsiArch::Arm64 { "Arm64;1033" } else { "x64;1033" };
        // Title, subject, author, template (platform) and package code; page count (schema) and word count (source type).
        msi_dll::summary(
            db,
            &[
                (2, "Installation Database"),
                (3, "sj lock test"),
                (4, "test"),
                (7, platform),
                (9, "{6F1B1D0C-2E53-4B0E-9C55-0B6B7D3A9F02}"),
            ],
            &[(14, 500), (15, 2)],
        );
        msi_dll::commit(db);
        msi_dll::close(db);
        fs::read(&p).unwrap()
    }

    fn extract_package(base: &Base, f: &TokenFacts) -> ExtractedMsi {
        let bytes = nothing_package(base);
        let parent = base.dir("p").to_str().unwrap().to_owned();
        let hash = sha256::digest(&bytes);
        extract_under(&[parent], &bytes, VER, &hash, (f.elevated, &f.user_sid, &f.user_sid_str), |_| {}).expect("extract")
    }

    #[test]
    fn windows_installer_opens_the_locked_package() {
        let f = facts();
        let base = Base::new("msi");
        let e = extract_package(&base, &f);
        // 0 is MSIDBOPEN_READONLY, 1 is MSIDBOPEN_TRANSACT.
        let db = msi_dll::open(e.msi_path_wide(), 0).expect("open read-only");
        msi_dll::close(db);
        assert_eq!(msi_dll::verify_package(e.msi_path_wide()), 0);
        assert!(msi_dll::open(e.msi_path_wide(), 1).is_err(), "not for writing");
    }

    /// The whole way through the Windows Installer service, with a package that leaves nothing behind.
    #[test]
    #[ignore = "starts the Windows Installer service; CI runs it, by hand only in a test VM"]
    fn windows_installer_runs_the_locked_package() {
        let f = facts();
        let base = Base::new("msirun");
        const ERROR_INSTALL_ALREADY_RUNNING: u32 = 1618;
        let install = |path: &[u16]| {
            for _ in 0..60 {
                match msi_dll::install_silently(path, "REBOOT=ReallySuppress") {
                    ERROR_INSTALL_ALREADY_RUNNING => std::thread::sleep(std::time::Duration::from_secs(1)),
                    rc => return rc,
                }
            }
            ERROR_INSTALL_ALREADY_RUNNING
        };
        let e = extract_package(&base, &f);
        // `extract_package` leaves the package it made in `base`.
        let plain = base.0.join("nothing.msi");
        assert_eq!(install(&sys_win::wide_nul(plain.to_str().unwrap())), 0, "premise: the package works when it is not locked");
        assert_eq!(install(e.msi_path_wide()), 0, "MsiInstallProductW");
        assert!(path_of(&e).exists());
        drop(e);
        assert_eq!(msi_dll::product_state(NOTHING_PRODUCT), -1, "no product was registered");
    }
}
