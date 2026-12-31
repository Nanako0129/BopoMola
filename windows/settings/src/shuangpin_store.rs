//! Import, reset and presence check of the custom Double Pinyin scheme for `shanjie-settings.exe` (SHUANGPIN-SCHEME-2,
//! SEC-01 / SEC-03 / SEC-05 / SEC-06).
//!
//! Source (the file the user picked): the UTF-16 path is scanned within `1..32_768` units and must be a plain local drive path
//! (`X:\…`, no `/`, no `:` after the drive, no empty / `.` / `..` component, no trailing `\`, no DOS device stem). It is opened in two
//! stages: a metadata-only probe with `FILE_FLAG_OPEN_REPARSE_POINT` (refuses directories and every reparse point but the Cloud Files /
//! OneDrive placeholder tags), then the read handle (non-reparse files keep `FILE_FLAG_OPEN_REPARSE_POINT`, so a symlink swapped in
//! after the probe is opened as itself and refused); both must be disk files whose final path is `\\?\X:\…`, never `\\?\UNC\`. Size
//! `1..=65536`, read bounded at 65537, then `shanjie_shuangpin_validate` must answer 0.
//!
//! Destination `%LOCALAPPDATA%\<IDS.timing_dir>\shuangpin-custom.dat`, the same three layers as the host's reader (`shuangpin_io.rs`):
//! Layer 1 `<LocalAppData>` real directory (owner not checked); Layer 2 `<IDS.timing_dir>` created with `D:P(A;;FA;;;<TokenUser>)(A;;FA;;;SY)`
//! if absent and pinned without `FILE_SHARE_DELETE`, owned by `TokenUser` or `TokenOwner`; Layer 3 written as `.tmp` (`CREATE_NEW`,
//! share none, the same DACL, Medium label `S:(ML;;NRNW;;;ME)` set on the handle), flushed, and renamed onto `.dat` through the still
//! open handle (`FileRenameInfoEx`, replace + POSIX semantics). Any failure before the rename deletes the `.tmp` through its handle; the
//! handle is closed right after the rename, before the registry is written (R3 item 2).
//!
//! R2: no path, file name or file content reaches a log; the error texts are fixed strings.

use shanjie_win_proto::settings::sanitize_shuangpin_custom_name;

/// The custom scheme's file name under `<IDS.timing_dir>` (shared with the host's `shuangpin_io.rs` and the uninstaller).
pub(crate) const CUSTOM_FILE_NAME: &str = "shuangpin-custom.dat";
/// The temporary name an import writes before the atomic rename.
pub(crate) const TMP_FILE_NAME: &str = "shuangpin-custom.dat.tmp";
/// `SHANJIE_SHUANGPIN_MAX_BYTES` (shanjie.h).
pub(crate) const MAX_BYTES: usize = 65_536;
/// Exclusive upper bound on the UTF-16 units of a source path (the Win32 long-path limit).
pub(crate) const PATH_MAX_UNITS: usize = 32_768;
/// Reset result bit: the registry now selects Microsoft Double Pinyin.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const RESET_REGISTRY_WRITTEN: i32 = 1;
/// Reset result bit: `.dat` and `.tmp` are gone (or were never there).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const RESET_FILES_REMOVED: i32 = 2;

/// Why an import failed; the message is a fixed zh-TW string with no path or file content.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ImportError {
    NotAllowed,
    BadPath,
    Unreadable,
    Size,
    Invalid,
    Store,
    Registry,
}

impl ImportError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NotAllowed => "目前的執行身分不能匯入方案。",
            Self::BadPath => "只能匯入本機磁碟上的一般檔案。",
            Self::Unreadable => "無法讀取這個檔案。",
            Self::Size => "檔案是空的或超過 64 KiB。",
            Self::Invalid => "檔案格式不符：支援善解 JSON、唯音 JSON、fcitx5 INI 與 Rime YAML。",
            Self::Store => "無法儲存方案檔。",
            Self::Registry => "無法寫入設定。",
        }
    }
}

/// Reads a NUL-terminated UTF-16 path of `1..32_768` units (NULL, empty or unterminated within the bound refuses).
///
/// # Safety
/// `p` is NULL or points to readable UTF-16 units up to its NUL terminator or `PATH_MAX_UNITS` units, whichever comes first.
pub(crate) unsafe fn scan_path(p: *const u16) -> Option<Vec<u16>> {
    if p.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: caller contract; never reads past the first NUL or `PATH_MAX_UNITS` units.
    while len < PATH_MAX_UNITS && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len >= PATH_MAX_UNITS {
        return None;
    }
    // SAFETY: the `len` units just read.
    Some(unsafe { std::slice::from_raw_parts(p, len) }.to_vec())
}

const BACKSLASH: u16 = b'\\' as u16;

/// Whether a path component's stem (the part before the first `.`, trailing spaces dropped) is a DOS device name.
fn is_dos_device(component: &[u16]) -> bool {
    let Ok(c) = String::from_utf16(component) else {
        return true;
    };
    let stem = c.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.chars().count() == 4
            && stem.chars().nth(3).is_some_and(|d| matches!(d, '1'..='9' | '¹' | '²' | '³')))
}

/// SEC-03 path shape: `[A-Za-z]:\` then components separated by single `\`; no `/`, no `:` after index 1, no trailing `\`, no empty,
/// `.` or `..` component, no component ending in `.` or space (Win32 would strip it), and no DOS device stem in any component.
pub(crate) fn validate_source_path(p: &[u16]) -> bool {
    if p.len() < 4 || p.len() >= PATH_MAX_UNITS || !(p[0] < 128 && (p[0] as u8).is_ascii_alphabetic()) || p[1] != u16::from(b':') || p[2] != BACKSLASH {
        return false;
    }
    if p.contains(&u16::from(b'/')) || p[2..].contains(&u16::from(b':')) || p.contains(&0) || p.last() == Some(&BACKSLASH) {
        return false;
    }
    p[3..].split(|&u| u == BACKSLASH).all(|c| {
        !c.is_empty()
            && c != [u16::from(b'.')]
            && c != [u16::from(b'.'), u16::from(b'.')]
            && c.last().is_none_or(|&u| u != u16::from(b'.') && u != u16::from(b' '))
            && !is_dos_device(c)
    })
}

/// The display name of an already validated path: its last component, converted strictly (an unpaired surrogate gives `None`), then
/// `sanitize_shuangpin_custom_name`.
pub(crate) fn source_basename(p: &[u16]) -> Option<String> {
    let last = p.rsplit(|&u| u == BACKSLASH).next()?;
    String::from_utf16(last).ok().and_then(|s| sanitize_shuangpin_custom_name(&s))
}

/// SHUANGPIN-SCHEME-2 test data: one custom mapping in the four supported formats. `q` is the initial ㄅ, so `q;` reads ㄅㄧㄥ (並) where both
/// built-in schemes read ㄑㄧㄥ. The Shanjie JSON is `core/tests/c/abi_smoke.c` (`run_shuangpin_scheme`); the other three are the Microsoft
/// fixtures of `core/tests/engine_flypy.rs` with the `b` and `q` initial keys swapped.
#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) const SHANJIE_JSON: &str = r#"{"format":"shanjie.shuangpin.v1","initials":{"n":"ㄋ","h":"ㄏ","q":"ㄅ"},"zero_starts":["o"],"pairs":{"ni":["ㄋㄧ"],"hk":["ㄏㄠ"],"q;":["ㄅㄧㄥ"]}}"#;
    pub(crate) const VCHEWING_JSON: &str = r#"{"rawID":"qb_sp","rawTitle":"QB","initials":{"zh":"v","ch":"i","sh":"u","b":"q","p":"p","m":"m","f":"f","d":"d","t":"t","n":"n","l":"l","g":"g","k":"k","h":"h","j":"j","q":"b","x":"x","r":"r","z":"z","c":"c","s":"s","y":"y","w":"w"},"finals":{"a":"a","o":"o","uo":"o","e":"e","i":"i","u":"u","iu":"q","ia":"w","ua":"w","er":"r","uan":"r","ue":"t","uai":"y","v":"y","un":"p","ong":"s","iong":"s","iang":"d","uang":"d","en":"f","eng":"g","ang":"h","an":"j","ao":"k","ai":"l","ing":";","ei":"z","ie":"x","iao":"c","ui":"v","ve":"v","ou":"b","in":"n","ian":"m"},"nullOnset":{"fixedKey":"o"},"aliases":{"nt":"nve","lt":"lve","jv":"jue","bv":"que","xv":"xue","yv":"yue","jy":"ju","by":"qu","xy":"xu","yy":"yu"}}"#;
    pub(crate) const FCITX5_INI: &str = "[方案]\n方案名称=q-b\n[零声母标识]\n=o\n[声母]\nb=Q\nq=B\nzh=V\nch=I\nsh=U\n[韵母]\niu=Q\nia=W\nua=w\nuan=R\nue=t\nuai=Y\nv=y\nun=P\nong=s\niong=S\niang=d\nuang=D\nen=f\neng=g\nang=h\nan=j\nao=k\nai=l\ning=;\nei=z\nie=x\niao=c\nui=v\nve=V\nou=b\nin=n\nian=m\nuo=o\n[音节]\ner=OR\nnve=nv,nt\nlve=lv,lt\njue=jt,jv\nque=bt,bv\nxue=xt,xv\nyue=yt,yv\nju=ju,jy\nqu=bu,by\nxu=xu,xy\nyu=yu,yy\n";
    pub(crate) const RIME_YAML: &str = "---\nschema:\n  schema_id: double_pinyin_qb\n  name: Microsoft Double Pinyin\n  description: |\n    Block scalar text that mentions speller: and &anchor safely.\n    speller:\n      __include: fake_inside_block\n\npunctuator:\n  import_preset: default\n  half_shape:\n    '*': '＊'\n    '!': '！'\n\nspeller:\n  alphabet: zyxwvutsrqponmlkjihgfedcba;\n  delimiter: \" '\"\n  algebra:\n    - xform/^b/Q/\n    - xform/^q/B/\n    - 'erase/^xx$/'\n    - \"derive/^([jqxy])u$/$1v/\"\n    - xform/^([aoe].*)$/O$1/\n    - xform/iu$/Q/\n    - xform/[iu]a$/W/\n    - xform/er$|[uv]an$/R/\n    - xform/[uv]e$/T/\n    - xform/v$|uai$/Y/\n    - xform/^sh/U/\n    - xform/^ch/I/\n    - xform/^zh/V/\n    - xform/uo$/O/\n    - xform/[uv]n$/P/\n    - xform/i?ong$/S/\n    - xform/[iu]ang$/D/\n    - xform/(.)en$/$1F/\n    - xform/(.)eng$/$1G/\n    - xform/(.)ang$/$1H/\n    - xform/ian$/M/\n    - xform/(.)an$/$1J/\n    - xform/iao$/C/\n    - xform/(.)ao$/$1K/\n    - xform/(.)ai$/$1L/\n    - xform/(.)ei$/$1Z/\n    - xform/ie$/X/\n    - xform/ui$/V/\n    - derive/T$/V/\n    - xform/(.)ou$/$1B/\n    - xform/in$/N/\n    - 'xform/ing$/;/'\n    - abbrev/^([a-z]).+$/$1/\n    - xlit/QWRTYUIOPSDFGHJKLZXCVBNM/qwrtyuiopsdfghjklzxcvbnm/\n";

    pub(crate) fn four_formats() -> [(&'static str, &'static str); 4] {
        [("shanjie.json", SHANJIE_JSON), ("vchewing.json", VCHEWING_JSON), ("fcitx5.ini", FCITX5_INI), ("double_pinyin_qb.schema.yaml", RIME_YAML)]
    }
}

#[cfg(windows)]
pub(crate) use imp::{import, installed_name, open_source, read_bounded, reset};

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::clear_offline::{handle_file_info, handle_owner_sid, local_app_data, mark_delete, wide_nul, CallerSids, OwnedHandle, OwnedSd};
    use crate::pipeio;
    use crate::reg;
    use shanjie_win_proto::ids::IDS;
    use shanjie_win_proto::wipe::Zeroed;
    use std::path::{Path, PathBuf};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, GENERIC_READ, GENERIC_WRITE,
        HANDLE,
    };
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{SetKernelObjectSecurity, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FileAttributeTagInfo, FileRenameInfo, FileRenameInfoEx, FlushFileBuffers, GetFileInformationByHandleEx, GetFileSizeEx, GetFileType,
        GetFinalPathNameByHandleW, ReadFile, SetFileInformationByHandle, WriteFile, CREATE_NEW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_TAG_INFO, FILE_CREATION_DISPOSITION, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, FILE_WRITE_ATTRIBUTES, GETFINALPATHNAMEBYHANDLE_FLAGS, OPEN_EXISTING,
        READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_DOS, WRITE_DAC, WRITE_OWNER,
    };
    use windows::Win32::System::Registry::{HKEY, KEY_READ, KEY_WRITE};

    // `Win32_System_WindowsProgramming` is not a feature of this crate (shanjie.h-independent Win32 constants).
    const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x2;
    /// `IO_REPARSE_TAG_ONEDRIVE`.
    const TAG_ONEDRIVE: u32 = 0x8000_0021;
    /// `IO_REPARSE_TAG_CLOUD` .. `IO_REPARSE_TAG_CLOUD_F` (bits 12..15 are the sub-tag).
    const TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;
    const TAG_CLOUD: u32 = 0x9000_001A;
    const LABEL_SDDL: &str = "S:(ML;;NRNW;;;ME)";

    fn win32_of(e: &windows::core::Error) -> u32 {
        pipeio::win32(e)
    }

    fn nul_terminated(p: &[u16]) -> Vec<u16> {
        let mut v = p.to_vec();
        v.push(0);
        v
    }

    fn create(w: &[u16], access: u32, share: FILE_SHARE_MODE, disp: FILE_CREATION_DISPOSITION, flags: FILE_FLAGS_AND_ATTRIBUTES, sa: Option<&SECURITY_ATTRIBUTES>) -> Result<OwnedHandle, u32> {
        // SAFETY: `w` is NUL-terminated; `sa` (when given) outlives the call; the handle is closed by `OwnedHandle`.
        unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, share, sa.map(|s| s as *const _), disp, flags, None) }
            .map(OwnedHandle)
            .map_err(|e| win32_of(&e))
    }

    fn open_path(path: &Path, access: u32, share: FILE_SHARE_MODE, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<OwnedHandle, u32> {
        let w = wide_nul(path).ok_or(ERROR_PATH_NOT_FOUND.0)?;
        create(&w, access, share, OPEN_EXISTING, flags, None)
    }

    fn missing(code: u32) -> bool {
        code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0
    }

    fn tag_info(h: HANDLE) -> Option<FILE_ATTRIBUTE_TAG_INFO> {
        let mut t = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: valid handle with `FILE_READ_ATTRIBUTES`; `t` has the size passed.
        unsafe { GetFileInformationByHandleEx(h, FileAttributeTagInfo, (&mut t as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32) }.ok()?;
        Some(t)
    }

    fn is_cloud_tag(tag: u32) -> bool {
        (tag & TAG_CLOUD_MASK) == TAG_CLOUD || tag == TAG_ONEDRIVE
    }

    /// `\\?\X:\…` and never `\\?\UNC\…` (a mapped or redirected drive resolves to UNC and is refused).
    fn final_path_is_local_drive(h: HANDLE) -> bool {
        let mut buf = vec![0u16; PATH_MAX_UNITS];
        // SAFETY: valid handle; `buf` is writable for its length.
        let n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0)) } as usize;
        if n < 7 || n >= buf.len() {
            return false;
        }
        let p = &buf[..n];
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        p.starts_with(&prefix) && p[4] < 128 && (p[4] as u8).is_ascii_alphabetic() && p[5] == u16::from(b':') && p[6] == BACKSLASH
    }

    /// Size `1..=max`, then reads at most `max + 1` bytes: 0 bytes or more than `max` refuses. Zeroed: the words of the user are read with it too.
    pub(crate) fn read_bounded(h: HANDLE, max: usize) -> Result<Zeroed<Vec<u8>>, ImportError> {
        let mut size = 0i64;
        // SAFETY: valid handle and out pointer.
        unsafe { GetFileSizeEx(h, &mut size) }.map_err(|_| ImportError::Unreadable)?;
        if !(1..=max as i64).contains(&size) {
            return Err(ImportError::Size);
        }
        let mut buf = Zeroed::new(vec![0u8; max + 1]);
        let mut total = 0usize;
        while total < buf.len() {
            let mut n = 0u32;
            // SAFETY: synchronous handle; `buf[total..]` is writable; `n` is a valid out pointer.
            unsafe { ReadFile(h, Some(&mut buf[total..]), Some(&mut n), None) }.map_err(|_| ImportError::Unreadable)?;
            if n == 0 {
                break;
            }
            total += n as usize;
        }
        if total == 0 || total > max {
            return Err(ImportError::Size);
        }
        buf.truncate(total);
        Ok(buf)
    }

    fn validate_scheme(bytes: &[u8]) -> bool {
        // SAFETY: `bytes` is a live slice of `bytes.len()` (1..=65536) readable bytes for the call.
        unsafe { shanjie_core::ffi::shanjie_shuangpin_validate(bytes.as_ptr(), bytes.len()) == 0 }
    }

    /// SEC-03: reads the picked file (path already validated) through the two-stage reparse-aware open.
    fn read_source(path: &[u16]) -> Result<Vec<u8>, ImportError> {
        let bytes = read_bounded(open_source(path)?.0, MAX_BYTES)?.into_inner();
        if !validate_scheme(&bytes) {
            return Err(ImportError::Invalid);
        }
        Ok(bytes)
    }

    /// SEC-03: opens a file the user picked (path already validated) for reading, in two stages.
    pub(crate) fn open_source(path: &[u16]) -> Result<OwnedHandle, ImportError> {
        let w = nul_terminated(path);
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // Stage 1: metadata-only probe (no symlink followed, no SMB, no cloud hydration). `FILE_FLAG_BACKUP_SEMANTICS`: a directory opens too, so that
        // it is refused for what it is and not as a file that cannot be read.
        let probe = create(&w, FILE_READ_ATTRIBUTES.0, share, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None).map_err(|_| ImportError::Unreadable)?;
        let t = tag_info(probe.0).ok_or(ImportError::Unreadable)?;
        if (t.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
            return Err(ImportError::BadPath);
        }
        let cloud = (t.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
        if cloud && !is_cloud_tag(t.ReparseTag) {
            return Err(ImportError::BadPath);
        }
        drop(probe);
        // Stage 2: the read handle. A plain file keeps `FILE_FLAG_OPEN_REPARSE_POINT` (a symlink swapped in after the probe opens as itself and
        // is refused below); a Cloud Files placeholder opens normally so OneDrive hydrates it.
        let flags = if cloud { FILE_ATTRIBUTE_NORMAL } else { FILE_FLAG_OPEN_REPARSE_POINT };
        let h = create(&w, GENERIC_READ.0, share, OPEN_EXISTING, flags, None).map_err(|_| ImportError::Unreadable)?;
        // SAFETY: valid handle.
        if unsafe { GetFileType(h.0) } != FILE_TYPE_DISK {
            return Err(ImportError::BadPath);
        }
        let t2 = tag_info(h.0).ok_or(ImportError::Unreadable)?;
        if (t2.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 || (!cloud && (t2.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0) {
            return Err(ImportError::BadPath);
        }
        if !final_path_is_local_drive(h.0) {
            return Err(ImportError::BadPath);
        }
        Ok(h)
    }

    fn dir_ok(h: &OwnedHandle, sids: Option<&CallerSids>) -> bool {
        let Some(info) = handle_file_info(h.0) else {
            return false;
        };
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
            && sids.is_none_or(|s| handle_owner_sid(h.0).as_deref().is_some_and(|o| s.owns(o)))
    }

    /// A regular single-link disk file owned by the caller (`TokenUser` or `TokenOwner`).
    fn file_ok(h: &OwnedHandle, sids: &CallerSids) -> bool {
        let Some(info) = handle_file_info(h.0) else {
            return false;
        };
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0
            && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
            && info.nNumberOfLinks == 1
            && handle_owner_sid(h.0).as_deref().is_some_and(|o| sids.owns(o))
    }

    /// The pinned `<LocalAppData>\<timing_dir>` (Layers 1 and 2) and the caller's SIDs.
    struct Pinned {
        _base: OwnedHandle,
        _dir: OwnedHandle,
        dir: PathBuf,
        sids: CallerSids,
    }

    /// Opens Layers 1 and 2; with `create`, makes Layer 2 (protected DACL) when absent. `Ok(None)`: Layer 2 absent and not created.
    fn pin(local_app_data: &Path, timing_dir_name: &str, create_dir: bool) -> Result<Option<Pinned>, ()> {
        if timing_dir_name.is_empty() || timing_dir_name.contains(['\\', '/', ':']) || timing_dir_name == "." || timing_dir_name == ".." {
            return Err(());
        }
        let sids = CallerSids::current().ok_or(())?;
        let base = open_path(
            local_app_data,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .map_err(|_| ())?;
        if !dir_ok(&base, None) {
            return Err(());
        }
        let dir = local_app_data.join(timing_dir_name);
        if create_dir {
            let sd = sids.strict_sd().ok_or(())?;
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
            let w = wide_nul(&dir).ok_or(())?;
            // SAFETY: NUL-terminated path and live `SECURITY_ATTRIBUTES`.
            if let Err(e) = unsafe { CreateDirectoryW(PCWSTR(w.as_ptr()), Some(&sa)) } {
                if win32_of(&e) != ERROR_ALREADY_EXISTS.0 {
                    return Err(());
                }
            }
        }
        // Pinned: no `FILE_SHARE_DELETE`, so Layer 2 cannot be swapped for a junction while it is open.
        let pinned = match open_path(&dir, FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0, FILE_SHARE_READ | FILE_SHARE_WRITE, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT) {
            Ok(h) => h,
            Err(code) if missing(code) && !create_dir => return Ok(None),
            Err(_) => return Err(()),
        };
        if !dir_ok(&pinned, Some(&sids)) {
            return Err(());
        }
        Ok(Some(Pinned { _base: base, _dir: pinned, dir, sids }))
    }

    /// Deletes `dir\name` through its own verified handle; absent counts as done.
    fn delete_checked(p: &Pinned, name: &str) -> Result<(), ()> {
        let h = match open_path(
            &p.dir.join(name),
            DELETE.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_FLAG_OPEN_REPARSE_POINT,
        ) {
            Ok(h) => h,
            Err(code) if missing(code) => return Ok(()),
            Err(_) => return Err(()),
        };
        if file_ok(&h, &p.sids) && mark_delete(h.0) {
            Ok(())
        } else {
            Err(())
        }
    }

    fn label_sd() -> Option<OwnedSd> {
        let w: Vec<u16> = LABEL_SDDL.encode_utf16().chain([0]).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: NUL-terminated SDDL; the descriptor is freed by `OwnedSd`.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.ok()?;
        (!sd.0.is_null()).then_some(OwnedSd(sd))
    }

    fn write_all(h: HANDLE, mut bytes: &[u8]) -> Result<(), ()> {
        while !bytes.is_empty() {
            let mut n = 0u32;
            // SAFETY: synchronous handle with write access; `bytes` is readable; `n` is a valid out pointer.
            unsafe { WriteFile(h, Some(bytes), Some(&mut n), None) }.map_err(|_| ())?;
            if n == 0 {
                return Err(());
            }
            bytes = &bytes[n as usize..];
        }
        Ok(())
    }

    /// Atomic replace through the open handle (`FileRenameInfoEx`, replace + POSIX), falling back to `FileRenameInfo` only where the
    /// filesystem does not know the Ex class (`core/src/learn_store.rs` `rename_by_handle`).
    fn rename_by_handle(h: HANDLE, dst: &Path) -> Result<(), ()> {
        let wide = wide_nul(dst).ok_or(())?;
        let name_bytes = u32::try_from((wide.len() - 1) * 2).map_err(|_| ())?;
        let header = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let total = header + wide.len() * 2;
        let total_u32 = u32::try_from(total).map_err(|_| ())?;
        // `Vec<u64>`: aligned for `FILE_RENAME_INFO` on 32- and 64-bit targets.
        let mut buf = vec![0u64; total.div_ceil(8)];
        // SAFETY: zeroed, aligned, at least `total` bytes.
        unsafe {
            let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
            (*info).RootDirectory = HANDLE::default();
            (*info).FileNameLength = name_bytes;
            std::ptr::copy_nonoverlapping(wide.as_ptr(), buf.as_mut_ptr().cast::<u8>().add(header).cast::<u16>(), wide.len());
        }
        // SAFETY: `h` has `DELETE`; `buf` holds a valid `FILE_RENAME_INFO` of `total_u32` bytes.
        match unsafe { SetFileInformationByHandle(h, FileRenameInfoEx, buf.as_ptr().cast(), total_u32) } {
            Ok(()) => Ok(()),
            Err(e) => {
                let code = win32_of(&e);
                if code != ERROR_INVALID_FUNCTION.0 && code != ERROR_NOT_SUPPORTED.0 && code != ERROR_INVALID_PARAMETER.0 {
                    return Err(());
                }
                // SAFETY: the same buffer; the union is cleared before `ReplaceIfExists` is set.
                unsafe {
                    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
                    (*info).Anonymous.Flags = 0;
                    (*info).Anonymous.ReplaceIfExists = true;
                }
                // SAFETY: as above.
                unsafe { SetFileInformationByHandle(h, FileRenameInfo, buf.as_ptr().cast(), total_u32) }.map_err(|_| ())
            }
        }
    }

    /// SEC-01 / SEC-05: writes `bytes` to `<timing_dir>\shuangpin-custom.dat` by handle-based atomic replace.
    pub(super) fn store_in(local_app_data: &Path, timing_dir_name: &str, bytes: &[u8]) -> Result<(), ImportError> {
        let p = pin(local_app_data, timing_dir_name, true).map_err(|_| ImportError::Store)?.ok_or(ImportError::Store)?;
        delete_checked(&p, TMP_FILE_NAME).map_err(|_| ImportError::Store)?;
        let sd = p.sids.strict_sd().ok_or(ImportError::Store)?;
        let label = label_sd().ok_or(ImportError::Store)?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0 .0, bInheritHandle: false.into() };
        let tmp_w = wide_nul(&p.dir.join(TMP_FILE_NAME)).ok_or(ImportError::Store)?;
        let access = DELETE.0 | GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0 | SYNCHRONIZE.0;
        let h_tmp = create(&tmp_w, access, FILE_SHARE_NONE, CREATE_NEW, FILE_FLAG_OPEN_REPARSE_POINT | FILE_ATTRIBUTE_NORMAL, Some(&sa)).map_err(|_| ImportError::Store)?;
        let dat = p.dir.join(CUSTOM_FILE_NAME);
        let res = (|| -> Result<(), ()> {
            if !file_ok(&h_tmp, &p.sids) {
                return Err(());
            }
            // SAFETY: `h_tmp` has `WRITE_OWNER` (needed for the label); `label` is a live descriptor.
            unsafe { SetKernelObjectSecurity(h_tmp.0, LABEL_SECURITY_INFORMATION, label.0) }.map_err(|_| ())?;
            write_all(h_tmp.0, bytes)?;
            // SAFETY: valid handle with write access.
            unsafe { FlushFileBuffers(h_tmp.0) }.map_err(|_| ())?;
            // An existing `.dat` must be ours before it is replaced (probe only; closed before the rename).
            match open_path(&dat, FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_FLAG_OPEN_REPARSE_POINT) {
                Ok(probe) => {
                    if !file_ok(&probe, &p.sids) {
                        return Err(());
                    }
                }
                Err(code) if missing(code) => {}
                Err(_) => return Err(()),
            }
            rename_by_handle(h_tmp.0, &dat)
        })();
        if res.is_err() {
            let _ = mark_delete(h_tmp.0);
            drop(h_tmp);
            return Err(ImportError::Store);
        }
        // R3 item 2: `h_tmp` was opened with share none; close it now, before the registry write wakes the host's reader.
        drop(h_tmp);
        Ok(())
    }

    /// The import with every location given (tests use a temporary base and a volatile registry key).
    pub(super) fn import_in(path: &[u16], local_app_data: &Path, timing_dir_name: &str, reg_root: HKEY, reg_subkey: &str) -> Result<Option<String>, ImportError> {
        if !validate_source_path(path) {
            return Err(ImportError::BadPath);
        }
        let name = source_basename(path);
        let bytes = read_source(path)?;
        // The settings key must open for writing before the file is replaced: a readable but not writable key refuses the import here,
        // with the stored file and the registry still matching. Should a value write fail after the replace anyway, the new file stays
        // under the earlier registry values (or a prefix of the three writes); another import or Restore default brings both in line.
        let key = reg::open_shuangpin_key_under(reg_root, reg_subkey).map_err(|_| ImportError::Registry)?;
        store_in(local_app_data, timing_dir_name, &bytes)?;
        reg::write_shuangpin_import(&key, name.as_deref()).map_err(|_| ImportError::Registry)?;
        Ok(name)
    }

    /// Imports `path` for the current user: returns the sanitized display name (`None` when the basename sanitizes to nothing).
    pub(crate) fn import(path: &[u16]) -> Result<Option<String>, ImportError> {
        let base = local_app_data().ok_or(ImportError::Store)?;
        let hkcu = reg::open_hkcu(KEY_READ | KEY_WRITE).map_err(|_| ImportError::Registry)?;
        import_in(path, &base, IDS.timing_dir, hkcu.0, IDS.settings_key)
    }

    /// Deletes `.dat` and `.tmp` (absent is fine) and writes the Microsoft default to the registry. The registry is written even when a
    /// file was refused (the safe default). The answer is [`RESET_REGISTRY_WRITTEN`] | [`RESET_FILES_REMOVED`] for what succeeded.
    pub(super) fn reset_in(local_app_data: &Path, timing_dir_name: &str, reg_root: HKEY, reg_subkey: &str) -> i32 {
        // Registry first: when it cannot be written, the stored file stays, so the registry (still scheme 2) and the file agree and
        // the user can retry; deleting first would leave scheme 2 pointing at no file.
        let reg_ok = reg::write_shuangpin_reset_under(reg_root, reg_subkey).is_ok();
        if !reg_ok {
            return 0;
        }
        let files_ok = match pin(local_app_data, timing_dir_name, false) {
            Ok(Some(p)) => delete_checked(&p, CUSTOM_FILE_NAME).is_ok() & delete_checked(&p, TMP_FILE_NAME).is_ok(),
            Ok(None) => true,
            Err(()) => false,
        };
        (if reg_ok { RESET_REGISTRY_WRITTEN } else { 0 }) | (if files_ok { RESET_FILES_REMOVED } else { 0 })
    }

    pub(crate) fn reset() -> i32 {
        let Some(base) = local_app_data() else {
            return 0;
        };
        let Ok(hkcu) = reg::open_hkcu(KEY_READ | KEY_WRITE) else {
            return 0;
        };
        reset_in(&base, IDS.timing_dir, hkcu.0, IDS.settings_key)
    }

    /// The stored scheme as the host would accept it: same three layers and checks as `shuangpin_io.rs`, plus `shanjie_shuangpin_validate`.
    pub(super) fn installed_bytes_in(local_app_data: &Path, timing_dir_name: &str) -> Option<Vec<u8>> {
        let p = pin(local_app_data, timing_dir_name, false).ok()??;
        let h = open_path(
            &p.dir.join(CUSTOM_FILE_NAME),
            GENERIC_READ.0 | READ_CONTROL.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .ok()?;
        if !file_ok(&h, &p.sids) {
            return None;
        }
        let bytes = read_bounded(h.0, MAX_BYTES).ok()?.into_inner();
        validate_scheme(&bytes).then_some(bytes)
    }

    /// `Some(display name or None)` when a valid custom scheme is stored for the current user, `None` when not.
    pub(crate) fn installed_name() -> Option<Option<String>> {
        let base = local_app_data()?;
        installed_bytes_in(&base, IDS.timing_dir)?;
        Some(reg::read_shuangpin_custom_name())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::token;
        use std::process::Command;
        use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
        use windows::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_FILE_OBJECT};
        use windows::Win32::Security::DACL_SECURITY_INFORMATION;
        use windows::Win32::System::Registry::{RegCreateKeyExW, RegDeleteTreeW, REG_OPTION_VOLATILE};

        use crate::shuangpin_store::fixtures::{four_formats, SHANJIE_JSON};

        struct Fixture {
            base: PathBuf,
            reg_rel: String,
            hkcu: reg::RegKey,
        }

        impl Fixture {
            fn new(tag: &str) -> Self {
                let pid = std::process::id();
                let base = std::env::temp_dir().join(format!("shanjie-settings-sp-{tag}-{pid}"));
                let _ = std::fs::remove_dir_all(&base);
                std::fs::create_dir_all(base.join("src")).expect("create temp base");
                let reg_rel = format!(r"Software\shanjie-settings-sp-{tag}-{pid}");
                let hkcu = reg::open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
                let w: Vec<u16> = reg_rel.encode_utf16().chain([0]).collect();
                let mut h = HKEY::default();
                // SAFETY: volatile test key under the current user's HKCU, deleted on drop.
                let rc = unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_WRITE, None, &mut h, None) };
                assert_eq!(rc, ERROR_SUCCESS);
                drop(reg::RegKey(h));
                Self { base, reg_rel, hkcu }
            }

            fn src(&self, name: &str, bytes: &[u8]) -> Vec<u16> {
                let p = self.base.join("src").join(name);
                std::fs::write(&p, bytes).expect("write source");
                p.as_os_str().to_string_lossy().encode_utf16().collect()
            }

            fn import(&self, path: &[u16]) -> Result<Option<String>, ImportError> {
                import_in(path, &self.base, "ShanjieSp", self.hkcu.0, &self.reg_rel)
            }

            fn dat(&self) -> PathBuf {
                self.base.join("ShanjieSp").join(CUSTOM_FILE_NAME)
            }

            fn reg_settings(&self) -> shanjie_win_proto::settings::Settings {
                reg::read_settings_under(self.hkcu.0, &self.reg_rel)
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let w: Vec<u16> = self.reg_rel.encode_utf16().chain([0]).collect();
                // SAFETY: deletes only this fixture's volatile key.
                unsafe {
                    let _ = RegDeleteTreeW(self.hkcu.0, PCWSTR(w.as_ptr()));
                }
                let _ = std::fs::remove_dir_all(&self.base);
            }
        }

        /// R3 item 2 / 收尾審查 item 1: right after a successful import the file opens with the host reader's flags (no sharing violation from
        /// a still-open `h_tmp`) and holds the imported bytes; the registry carries scheme 2, a bumped generation and the sanitized name.
        #[test]
        fn import_closes_tmp_handle_then_host_flags_read_the_same_bytes() {
            let f = Fixture::new("readback");
            let src = f.src("微軟\u{202E}雙拼.json", SHANJIE_JSON.as_bytes());
            assert_eq!(f.import(&src).expect("import").as_deref(), Some("微軟雙拼.json"));
            let w = wide_nul(&f.dat()).unwrap();
            let h = create(&w, GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, None).expect("host flags open the file");
            assert_eq!(read_bounded(h.0, MAX_BYTES).ok().expect("read").as_slice(), SHANJIE_JSON.as_bytes(), "byte-for-byte the imported file");
            drop(h);
            let s = f.reg_settings();
            assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (2, 1));
            assert_eq!(reg::read_shuangpin_custom_name_under(f.hkcu.0, &f.reg_rel).as_deref(), Some("微軟雙拼.json"));
            assert!(!f.base.join("ShanjieSp").join(TMP_FILE_NAME).exists(), "no .tmp left");

            // While a host-style read handle stays open, a second import still replaces the file (POSIX rename) and bumps the generation.
            let reader = create(&w, GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, None).expect("reader");
            assert!(f.import(&src).is_ok(), "replace succeeds while the host holds a read handle");
            drop(reader);
            assert_eq!(f.reg_settings().shuangpin_custom_gen, 2);
            assert_eq!(installed_bytes_in(&f.base, "ShanjieSp").as_deref(), Some(SHANJIE_JSON.as_bytes()));
        }

        /// SEC-01 / SEC-05: the stored file carries the protected DACL and the Medium label `S:(ML;;NRNW;;;ME)`.
        #[test]
        fn stored_file_has_protected_dacl_and_medium_label() {
            let f = Fixture::new("label");
            let src = f.src("a.json", SHANJIE_JSON.as_bytes());
            f.import(&src).expect("import");
            let w = wide_nul(&f.dat()).unwrap();
            let h = create(&w, READ_CONTROL.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, None).expect("open");
            let mut sd = PSECURITY_DESCRIPTOR::default();
            // SAFETY: valid handle with READ_CONTROL; the descriptor is freed below.
            let rc = unsafe { GetSecurityInfo(h.0, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION, None, None, None, None, Some(&mut sd)) };
            assert_eq!(rc, ERROR_SUCCESS);
            let mut text = windows::core::PWSTR::null();
            // SAFETY: live descriptor; the string is freed below.
            unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION, &mut text, None) }.expect("to SDDL");
            // SAFETY: NUL-terminated string from the call above.
            let sddl = unsafe { text.to_string() }.unwrap();
            // SAFETY: both allocated by the calls above.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
            let facts = token::process_facts().unwrap();
            let user = token::sid_string(&facts.user).unwrap();
            // core's FFI installs a silent process-wide panic hook on first use (core/src/ffi.rs), so a failed assert here prints
            // nothing once another test in this binary has called core; print the descriptor up front.
            eprintln!("stored .dat SDDL: {sddl} (user {user})");
            assert!(sddl.contains("D:P"), "protected DACL: {sddl}");
            // The SDDL writer prints well-known SIDs as their alias: the built-in Administrator (RID 500, the CI runner's account)
            // comes back as `LA` (measured in the release MSI job: `D:P(A;;FA;;;LA)(A;;FA;;;SY)S:(ML;;NWNR;;;ME)`).
            let user_tok = if user.ends_with("-500") { "LA".to_string() } else { user.clone() };
            assert!(sddl.contains(&format!("(A;;FA;;;{user_tok})")) && sddl.contains("(A;;FA;;;SY)"), "user {user} and SYSTEM only: {sddl}");
            // ConvertSecurityDescriptorToStringSecurityDescriptorW prints the label mask in bit order (NW = 0x1, NR = 0x2), so the
            // `NRNW` written in LABEL_SDDL reads back as `NWNR` (measured on Windows 11 ARM64: `S:(ML;;NRNW;;;ME)` round-trips to
            // `S:(ML;;NWNR;;;ME)`).
            assert!(sddl.contains("ML;;NWNR;;;ME"), "Medium mandatory label: {sddl}");
        }

        /// The four formats import; empty, oversize and malformed files are refused and leave the stored scheme as it was.
        #[test]
        fn four_formats_import_and_bad_files_never_touch_the_stored_scheme() {
            let f = Fixture::new("formats");
            for (name, text) in four_formats() {
                let src = f.src(name, text.as_bytes());
                assert!(f.import(&src).is_ok(), "{name} imports");
                assert_eq!(installed_bytes_in(&f.base, "ShanjieSp").as_deref(), Some(text.as_bytes()), "{name} stored");
            }
            let gen = f.reg_settings().shuangpin_custom_gen;
            let before = std::fs::read(f.dat()).unwrap();
            for (name, bytes, want) in [
                ("empty.json", Vec::new(), ImportError::Size),
                ("big.json", vec![b' '; MAX_BYTES + 1], ImportError::Size),
                ("bad.json", br#"{"format":"shanjie.shuangpin.v1","unknown":1}"#.to_vec(), ImportError::Invalid),
            ] {
                let src = f.src(name, &bytes);
                assert_eq!(f.import(&src), Err(want), "{name}");
            }
            assert_eq!(std::fs::read(f.dat()).unwrap(), before, "refused files leave the stored scheme");
            assert_eq!(f.reg_settings().shuangpin_custom_gen, gen, "and the generation");
        }

        /// SEC-03: UNC, NT device, `\\?\`, ADS, `..`, DOS device and directory sources are refused; so is a symlink source.
        #[test]
        fn bad_sources_are_refused() {
            let f = Fixture::new("paths");
            for bad in [r"\\server\share\a.json", r"\\.\pipe\x", r"\\?\C:\a.json", r"C:\a.json:stream", r"C:\tmp\..\a.json", r"C:\tmp\NUL", r"C:\tmp\nul.json", r"C:\tmp\COM1.txt", r"C:\a/b.json"] {
                let w: Vec<u16> = bad.encode_utf16().collect();
                assert_eq!(f.import(&w), Err(ImportError::BadPath), "{bad}");
            }
            let dir: Vec<u16> = f.base.join("src").as_os_str().to_string_lossy().encode_utf16().collect();
            assert_eq!(f.import(&dir), Err(ImportError::BadPath), "a directory is refused");

            let target = f.src("real.json", SHANJIE_JSON.as_bytes());
            let link = f.base.join("src").join("link.json");
            match std::os::windows::fs::symlink_file(String::from_utf16_lossy(&target), &link) {
                Ok(()) => {
                    let w: Vec<u16> = link.as_os_str().to_string_lossy().encode_utf16().collect();
                    assert_eq!(f.import(&w), Err(ImportError::BadPath), "a symlink source is refused");
                }
                Err(_) => eprintln!("NOTE: symlink source case not run (this account cannot create symlinks)"),
            }
        }

        /// SEC-01 / SEC-05: a Layer 2 junction or a hard-linked / symlinked `.dat` is refused on import, read and reset.
        #[test]
        fn destination_links_and_junctions_are_refused() {
            let f = Fixture::new("dest");
            let src = f.src("a.json", SHANJIE_JSON.as_bytes());
            // Layer 2 junction.
            let target = f.base.join("junction-target");
            std::fs::create_dir_all(&target).unwrap();
            let junc = f.base.join("ShanjieJunc");
            let st = Command::new("cmd").args(["/C", "mklink", "/J", &junc.to_string_lossy(), &target.to_string_lossy()]).status().expect("mklink /J");
            assert!(st.success());
            assert_eq!(store_in(&f.base, "ShanjieJunc", SHANJIE_JSON.as_bytes()), Err(ImportError::Store), "junction Layer 2 refused");
            assert!(!target.join(CUSTOM_FILE_NAME).exists() && !target.join(TMP_FILE_NAME).exists(), "nothing written through the junction");
            let _ = std::fs::remove_dir(&junc);

            // Hard-linked `.dat` (nNumberOfLinks == 2): import, read and reset all refuse it.
            f.import(&src).expect("first import");
            let other = f.base.join("elsewhere.dat");
            std::fs::hard_link(f.dat(), &other).unwrap();
            assert_eq!(f.import(&src), Err(ImportError::Store), "a hard-linked .dat is not replaced");
            assert!(installed_bytes_in(&f.base, "ShanjieSp").is_none(), "a hard-linked .dat does not count as installed");
            assert_eq!(reset_in(&f.base, "ShanjieSp", f.hkcu.0, &f.reg_rel), RESET_REGISTRY_WRITTEN, "reset refuses to delete a hard-linked .dat");
            assert!(f.dat().exists() && other.exists());
            assert_eq!(f.reg_settings().shuangpin_scheme, 0, "the registry still goes back to Microsoft");
            std::fs::remove_file(&other).unwrap();

            // Symlinked `.dat`.
            std::fs::remove_file(f.dat()).unwrap();
            match std::os::windows::fs::symlink_file(&other, f.dat()) {
                Ok(()) => {
                    assert!(installed_bytes_in(&f.base, "ShanjieSp").is_none(), "a symlinked .dat is not read");
                    assert_eq!(f.import(&src), Err(ImportError::Store), "a symlinked .dat is not replaced");
                    let _ = std::fs::remove_file(f.dat());
                }
                Err(_) => eprintln!("NOTE: symlinked .dat case not run (this account cannot create symlinks)"),
            }
        }

        /// Reset deletes `.dat` and `.tmp`, treats absence as success, and writes the Microsoft default. The generation is kept, so the
        /// next import is a generation the host has never seen (failure: reset wrote 0, the next import wrote 1 again, and a host that
        /// missed the reset saw `(2, 1)` twice and kept the old file's scheme).
        #[test]
        fn reset_deletes_files_and_writes_microsoft_default() {
            let all = RESET_REGISTRY_WRITTEN | RESET_FILES_REMOVED;
            let f = Fixture::new("reset");
            assert_eq!(reset_in(&f.base, "ShanjieSp", f.hkcu.0, &f.reg_rel), all, "nothing stored: success");
            let src = f.src("a.json", SHANJIE_JSON.as_bytes());
            f.import(&src).expect("import");
            assert_eq!(f.reg_settings().shuangpin_custom_gen, 1);
            std::fs::write(f.base.join("ShanjieSp").join(TMP_FILE_NAME), b"x").unwrap();
            assert_eq!(reset_in(&f.base, "ShanjieSp", f.hkcu.0, &f.reg_rel), all);
            assert!(!f.dat().exists() && !f.base.join("ShanjieSp").join(TMP_FILE_NAME).exists());
            let s = f.reg_settings();
            assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (0, 1), "Microsoft, generation kept");
            assert!(reg::read_shuangpin_custom_name_under(f.hkcu.0, &f.reg_rel).is_none());
            f.import(&src).expect("import after reset");
            let s = f.reg_settings();
            assert_eq!((s.shuangpin_scheme, s.shuangpin_custom_gen), (2, 2), "the import after a reset never reuses a generation");
        }

        /// A settings key that is readable but not writable refuses the import before the stored file is replaced (failure: the new file
        /// was published, the registry kept the old name and generation, and the next host start read a file the UI did not show).
        #[test]
        fn read_only_settings_key_refuses_import_before_the_file_is_replaced() {
            use windows::Win32::System::Registry::{RegSetKeySecurity, REG_SAM_FLAGS};
            let f = Fixture::new("rokey");
            let src = f.src("a.json", SHANJIE_JSON.as_bytes());
            f.import(&src).expect("first import");
            let before = std::fs::read(f.dat()).unwrap();
            let user = token::sid_string(&token::process_facts().unwrap().user).unwrap();
            let sd_of = |sddl: String| {
                let w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
                let mut sd = PSECURITY_DESCRIPTOR::default();
                // SAFETY: NUL-terminated SDDL; freed by `OwnedSd`.
                unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.expect("SDDL");
                OwnedSd(sd)
            };
            // A volatile child key whose DACL grants the user read only.
            let ro = sd_of(format!("D:P(A;;KR;;;{user})"));
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: ro.0 .0, bInheritHandle: false.into() };
            let child = format!(r"{}\ro", f.reg_rel);
            let wchild: Vec<u16> = child.encode_utf16().chain([0]).collect();
            let mut h = HKEY::default();
            // SAFETY: volatile key under the fixture's volatile key.
            let rc = unsafe { RegCreateKeyExW(f.hkcu.0, PCWSTR(wchild.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_READ, Some(&sa), &mut h, None) };
            assert_eq!(rc, ERROR_SUCCESS);
            drop(reg::RegKey(h));
            assert!(reg::open_path_nolink(f.hkcu.0, &child, KEY_READ).is_ok(), "the key is readable");

            let other = f.src("b.json", four_formats()[1].1.as_bytes());
            assert_eq!(import_in(&other, &f.base, "ShanjieSp", f.hkcu.0, &child), Err(ImportError::Registry));
            assert_eq!(std::fs::read(f.dat()).unwrap(), before, "the stored file is untouched");
            assert!(!f.base.join("ShanjieSp").join(TMP_FILE_NAME).exists(), "no .tmp left");

            // Give the key back to the user (the owner keeps WRITE_DAC) so the fixture can delete it.
            let full = sd_of(format!("D:P(A;;KA;;;{user})(A;;KA;;;BA)"));
            let key = reg::open_path_nolink(f.hkcu.0, &child, REG_SAM_FLAGS(WRITE_DAC.0)).expect("owner opens for WRITE_DAC");
            // SAFETY: live key opened with WRITE_DAC; live descriptor.
            assert_eq!(unsafe { RegSetKeySecurity(key.0, DACL_SECURITY_INFORMATION, full.0) }, ERROR_SUCCESS);
        }

        /// SEC-06: the FFIs clear their out-pointers before anything else and refuse NULL paths.
        #[test]
        fn ffi_clears_out_pointers_and_refuses_null() {
            use std::ffi::c_char;
            let mut name = 1usize as *mut c_char;
            let mut err = 1usize as *mut c_char;
            assert_eq!(crate::ffi::sj_settings_import_shuangpin_file(std::ptr::null(), &mut name, &mut err), 0);
            assert!(name.is_null(), "out name cleared");
            assert!(!err.is_null(), "an error text is given");
            crate::ffi::sj_settings_free_str(err);
            assert_eq!(crate::ffi::sj_settings_import_shuangpin_file(std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
        }

        /// Something else by the name of the temporary or of the stored file: nothing is stored, and what was there stays.
        #[test]
        fn store_refuses_a_tmp_or_dat_that_is_not_a_plain_file() {
            let f = Fixture::new("odd");
            f.import(&f.src("a.json", SHANJIE_JSON.as_bytes())).expect("import");
            let tmp = f.dat().with_file_name(TMP_FILE_NAME);
            let store = || store_in(&f.base, "ShanjieSp", b"new");

            std::fs::create_dir(&tmp).expect("a directory by the name of the temporary");
            assert_eq!(store(), Err(ImportError::Store), ".tmp is a directory");
            assert!(tmp.is_dir() && std::fs::read(f.dat()).unwrap() == SHANJIE_JSON.as_bytes());
            std::fs::remove_dir(&tmp).expect("remove dir");

            let other = f.base.join("other-file");
            std::fs::write(&other, b"precious").expect("write the other file");
            std::fs::hard_link(&other, &tmp).expect("hard link");
            assert_eq!(store(), Err(ImportError::Store), ".tmp is a hard link");
            assert!(tmp.exists() && std::fs::read(&other).unwrap() == b"precious" && std::fs::read(f.dat()).unwrap() == SHANJIE_JSON.as_bytes());
            std::fs::remove_file(&tmp).expect("remove link");

            std::fs::remove_file(f.dat()).expect("remove .dat");
            std::fs::create_dir(f.dat()).expect("a directory by the name of the stored file");
            assert_eq!(store(), Err(ImportError::Store), ".dat is a directory");
            assert!(f.dat().is_dir() && !tmp.exists(), "no .tmp left");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn source_path_shape_follows_sec03() {
        for ok in [r"C:\a.json", r"d:\x\y\微軟雙拼.yaml", r"Z:\a b\c.d.ini", r"C:\x\nul2.json", r"C:\x\console.json"] {
            assert!(validate_source_path(&w(ok)), "{ok}");
        }
        for bad in [
            "",
            "C:",
            r"C:\",
            r"\\server\share\a.json",
            r"\\.\pipe\x",
            r"\\?\C:\a.json",
            r"C:\a.json:stream",
            r"C:a.json",
            r"C:/a.json",
            r"C:\a/b.json",
            r"C:\a\",
            r"C:\a\\b.json",
            r"C:\.\a.json",
            r"C:\x\..\a.json",
            r"C:\tmp\NUL",
            r"C:\tmp\nul.json",
            r"C:\tmp\NUL .txt",
            r"C:\tmp\Com1.txt",
            r"C:\tmp\LPT9",
            r"C:\tmp\COM¹",
            r"C:\tmp\CONIN$",
            r"C:\con\a.json",
            r"C:\tmp\a.json.",
            r"C:\tmp\a.json ",
            "1:\\a.json",
        ] {
            assert!(!validate_source_path(&w(bad)), "{bad:?}");
        }
        let mut with_nul = w(r"C:\a.json");
        with_nul.insert(4, 0);
        assert!(!validate_source_path(&with_nul), "embedded NUL");
        let long: Vec<u16> = w(r"C:\").into_iter().chain(std::iter::repeat_n(u16::from(b'a'), PATH_MAX_UNITS)).collect();
        assert!(!validate_source_path(&long), "too long");
    }

    #[test]
    fn basename_is_strict_and_sanitized() {
        assert_eq!(source_basename(&w(r"C:\x\微軟雙拼.json")).as_deref(), Some("微軟雙拼.json"));
        assert_eq!(source_basename(&w("C:\\x\\a\u{202E}b.json")).as_deref(), Some("ab.json"));
        let mut lone = w(r"C:\x\a");
        lone.push(0xD800);
        assert_eq!(source_basename(&lone), None, "an unpaired surrogate gives no name");
    }

    #[test]
    fn scan_path_bounds() {
        // SAFETY: NULL is allowed.
        assert!(unsafe { scan_path(std::ptr::null()) }.is_none());
        let empty = [0u16];
        // SAFETY: a NUL-terminated buffer.
        assert!(unsafe { scan_path(empty.as_ptr()) }.is_none());
        let p: Vec<u16> = w(r"C:\a.json").into_iter().chain([0, b'x' as u16, 0]).collect();
        // SAFETY: NUL-terminated within the buffer.
        assert_eq!(unsafe { scan_path(p.as_ptr()) }, Some(w(r"C:\a.json")), "stops at the first NUL");
        let unterminated = vec![u16::from(b'a'); PATH_MAX_UNITS];
        // SAFETY: readable for PATH_MAX_UNITS units; the scan stops there.
        assert!(unsafe { scan_path(unterminated.as_ptr()) }.is_none(), "no NUL within 32 768 units");
    }

    /// The four fixtures are what the core accepts, and each maps `q;` to ㄅㄧㄥ (the VM check types `q;` and expects 並).
    #[test]
    fn four_format_fixtures_validate_and_map_q_to_b() {
        use shanjie_core::flypy::ShuangpinScheme;
        for (name, text) in fixtures::four_formats() {
            // SAFETY: a live slice of `text.len()` bytes.
            assert_eq!(unsafe { shanjie_core::ffi::shanjie_shuangpin_validate(text.as_ptr(), text.len()) }, 0, "{name} validates");
            let s = ShuangpinScheme::from_bytes(text.as_bytes()).unwrap_or_else(|_| panic!("{name} parses"));
            assert_eq!(s.parse_syllable('q', ';'), Some(["ㄅㄧㄥ"].as_slice()), "{name}: q; is ㄅㄧㄥ");
        }
        let ms = ShuangpinScheme::builtin_microsoft();
        assert_ne!(ms.parse_syllable('q', ';'), Some(["ㄅㄧㄥ"].as_slice()), "Microsoft reads q; otherwise");
    }

    #[test]
    fn error_texts_carry_no_path() {
        for e in [ImportError::NotAllowed, ImportError::BadPath, ImportError::Unreadable, ImportError::Size, ImportError::Invalid, ImportError::Store, ImportError::Registry] {
            assert!(!e.message().contains('\\') && !e.message().is_empty());
        }
    }

    #[test]
    fn source_paths_at_the_length_limit_and_with_odd_device_names() {
        let long = |n: usize| -> Vec<u16> { w(r"C:\").into_iter().chain(std::iter::repeat_n(u16::from(b'a'), n - 3)).collect() };
        assert!(validate_source_path(&long(PATH_MAX_UNITS - 1)));
        assert!(!validate_source_path(&long(PATH_MAX_UNITS)));
        for bad in [r"C:\x\CONIN$.json", r"C:\x\com².yaml", r"C:\x\aux.tar.gz", "\u{212A}:\\a.json"] {
            assert!(!validate_source_path(&w(bad)), "{bad:?}");
        }
        let mut lone = w(r"C:\a");
        lone.push(0xDC00);
        lone.extend(w(r"\b.json"));
        assert!(!validate_source_path(&lone), "a lone surrogate in a folder name");
    }

    /// A path that passes names a plain file below a drive, and its display name is short and clean.
    #[test]
    fn any_units_that_pass_are_a_plain_drive_path() {
        let mut r = crate::test_rng::Rng::new(0xCA41_7918_B8DB_38EF);
        const PIECES: [&str; 16] = ["\\", "\\", "a", "雙", "\u{1F600}", " ", ".", "..", "nul", "com1", ":", "/", "\u{202E}", "\u{200B}", ".json", "\0"];
        let (mut passed, mut refused, mut named) = (0, 0, 0);
        for i in 0..60_000 {
            r.round = i;
            let mut p: Vec<u16> = w(r.pick(&["C:\\", "C:\\", "C:\\", "z:\\", "C:", "\\\\", "1:\\"]));
            if r.below(2) == 0 {
                (0..r.below(12)).for_each(|_| p.extend(w(r.pick(&PIECES))));
            } else {
                // Folder and file names of harmless pieces, now and then with a unit of any kind.
                for n in 0..1 + r.below(4) {
                    if n > 0 {
                        p.push(BACKSLASH);
                    }
                    (0..1 + r.below(40)).for_each(|_| p.extend(w(r.pick(&["a", "雙", "\u{1F600}", ".j", " b", "\u{202E}x"]))));
                    if r.below(8) == 0 {
                        p.push(r.next() as u16);
                    }
                }
            }
            if !validate_source_path(&p) {
                refused += 1;
                continue;
            }
            passed += 1;
            let unit = |c: char| c as u16;
            assert!(p.iter().filter(|&&u| u == unit(':')).count() == 1 && !p.contains(&unit('/')) && !p.contains(&0));
            assert!(p.split(|&u| u == BACKSLASH).all(|c| !c.is_empty()));
            if let Some(n) = source_basename(&p) {
                assert!(sanitize_shuangpin_custom_name(&n).as_ref() == Some(&n));
                assert!(n.chars().count() <= 64 && n.len() <= 128 && !n.contains(['\\', '/', ':']));
                named += 1;
            }
        }
        assert!(passed > 3_000 && refused > 3_000 && named > 3_000, "{passed} pass, {refused} do not, {named} have a name");
    }
}
