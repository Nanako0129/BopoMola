//! Anti-symlink HKCU settings reader and writer for `shanjie-settings.exe` (WIN-W1 §1.4, W1-03).
//!
//! Opens `HKCU` via `RegOpenCurrentUser`, traverses every subkey layer using `REG_OPTION_OPEN_LINK`,
//! and rejects any layer carrying a `SymbolicLinkValue` of type `REG_LINK` before reading or writing.

use crate::updater::{UpdateState, UpdateStatus};
use shanjie_win_proto::ids::IDS;
use shanjie_win_proto::settings::{self, Settings};
use shanjie_win_proto::winres::parse_version;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumValueW, RegOpenCurrentUser, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, KEY_CREATE_SUB_KEY, KEY_QUERY_VALUE,
    KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_CREATE_KEY_DISPOSITION, REG_DWORD, REG_LINK, REG_OPENED_EXISTING_KEY, REG_OPTION_NON_VOLATILE, REG_OPTION_OPEN_LINK, REG_QWORD, REG_SAM_FLAGS,
    REG_SZ, REG_VALUE_TYPE,
};

const MAX_ENUM_VALUES: u32 = 2048;

pub struct RegKey(pub HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle opened by this module, closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn open_hkcu(sam: REG_SAM_FLAGS) -> Result<RegKey, u32> {
    let mut h = HKEY::default();
    // SAFETY: valid out pointer; closed by `RegKey`.
    let rc = unsafe { RegOpenCurrentUser(sam.0, &mut h) };
    if rc == ERROR_SUCCESS {
        Ok(RegKey(h))
    } else {
        Err(rc.0)
    }
}

pub fn is_symlink(h: HKEY) -> bool {
    let mut ty = REG_VALUE_TYPE::default();
    let mut cb = 0u32;
    // SAFETY: `h` opened with `KEY_QUERY_VALUE`; querying only type and size.
    let rc = unsafe { RegQueryValueExW(h, w!("SymbolicLinkValue"), None, Some(&mut ty), None, Some(&mut cb)) };
    (rc == ERROR_SUCCESS || rc == ERROR_MORE_DATA) && ty == REG_LINK
}

pub fn open_layer_nolink(parent: HKEY, layer: &str, sam: REG_SAM_FLAGS) -> Result<RegKey, u32> {
    let wname = wide_nul(layer);
    let mut h = HKEY::default();
    // SAFETY: `REG_OPTION_OPEN_LINK` opens a symlink key itself rather than following it.
    let rc = unsafe { RegOpenKeyExW(parent, PCWSTR(wname.as_ptr()), Some(REG_OPTION_OPEN_LINK.0), sam | KEY_QUERY_VALUE, &mut h) };
    if rc != ERROR_SUCCESS {
        return Err(rc.0);
    }
    let key = RegKey(h);
    if is_symlink(key.0) {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    Ok(key)
}

/// Opens a `\`-separated path layer by layer without following any `REG_LINK`.
pub fn open_path_nolink(root: HKEY, subkey_path: &str, final_sam: REG_SAM_FLAGS) -> Result<RegKey, u32> {
    let layers: Vec<&str> = subkey_path.split('\\').collect();
    if layers.is_empty() || layers.iter().any(|s| s.is_empty()) {
        return Err(ERROR_PATH_NOT_FOUND.0);
    }
    let mut cur: Option<RegKey> = None;
    let last = layers.len() - 1;
    for (i, layer) in layers.iter().enumerate() {
        let parent = cur.as_ref().map_or(root, |k| k.0);
        let sam = if i == last { final_sam } else { KEY_QUERY_VALUE };
        cur = Some(open_layer_nolink(parent, layer, sam)?);
    }
    cur.ok_or(ERROR_PATH_NOT_FOUND.0)
}

/// Opens or creates `subkey_path` layer by layer without following any `REG_LINK`.
/// Refuses to traverse or write through any existing `REG_LINK` layer (including closing a TOCTOU race
/// if another process created a link between open and create).
pub fn create_or_open_path_nolink(root: HKEY, subkey_path: &str, final_sam: REG_SAM_FLAGS) -> Result<RegKey, u32> {
    let layers: Vec<&str> = subkey_path.split('\\').collect();
    if layers.is_empty() || layers.iter().any(|s| s.is_empty()) {
        return Err(ERROR_PATH_NOT_FOUND.0);
    }
    let mut cur: Option<RegKey> = None;
    let last = layers.len() - 1;
    for (i, layer) in layers.iter().enumerate() {
        let parent = cur.as_ref().map_or(root, |k| k.0);
        let sam = if i == last { final_sam | KEY_QUERY_VALUE } else { KEY_QUERY_VALUE | KEY_CREATE_SUB_KEY };
        match open_layer_nolink(parent, layer, sam) {
            Ok(k) => cur = Some(k),
            Err(rc) if rc == ERROR_FILE_NOT_FOUND.0 || rc == ERROR_PATH_NOT_FOUND.0 => {
                let wname = wide_nul(layer);
                let mut h = HKEY::default();
                let mut disp = REG_CREATE_KEY_DISPOSITION::default();
                // SAFETY: `wname` is NUL-terminated; `h` closed by `RegKey`.
                let crc = unsafe { RegCreateKeyExW(parent, PCWSTR(wname.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, sam, None, &mut h, Some(&mut disp)) };
                if crc != ERROR_SUCCESS {
                    return Err(crc.0);
                }
                let created = RegKey(h);
                if disp == REG_OPENED_EXISTING_KEY {
                    // Another process raced us: close and re-open strictly via `REG_OPTION_OPEN_LINK` to reject links.
                    drop(created);
                    cur = Some(open_layer_nolink(parent, layer, sam)?);
                } else {
                    if is_symlink(created.0) {
                        return Err(ERROR_ACCESS_DENIED.0);
                    }
                    cur = Some(created);
                }
            }
            Err(rc) => return Err(rc),
        }
    }
    cur.ok_or(ERROR_PATH_NOT_FOUND.0)
}

fn query_dword(key: HKEY, name: &str) -> (u32, u32) {
    let wname = wide_nul(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut data = 0u32;
    let mut cb = std::mem::size_of::<u32>() as u32;
    // SAFETY: `data` is 4 bytes; `wname` is NUL-terminated.
    let rc = unsafe { RegQueryValueExW(key, PCWSTR(wname.as_ptr()), None, Some(&mut ty), Some((&mut data as *mut u32).cast::<u8>()), Some(&mut cb)) };
    if rc != ERROR_SUCCESS {
        return (rc.0, 0);
    }
    if ty != REG_DWORD || cb != 4 {
        return (ERROR_UNSUPPORTED_TYPE.0, 0);
    }
    (ERROR_SUCCESS.0, data)
}

fn read_app_profiles(settings_key: HKEY) -> Vec<(String, u32)> {
    let Ok(sub) = open_layer_nolink(settings_key, settings::SUBKEY_APP_PROFILES, KEY_READ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut name_buf = vec![0u16; 256];
    for idx in 0..MAX_ENUM_VALUES {
        let mut name_len = name_buf.len() as u32;
        let mut ty = 0u32;
        let mut data = 0u32;
        let mut data_len = std::mem::size_of::<u32>() as u32;
        // SAFETY: live buffers and out pointers.
        let rc = unsafe {
            RegEnumValueW(
                sub.0,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some((&mut data as *mut u32).cast::<u8>()),
                Some(&mut data_len),
            )
        };
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc == ERROR_SUCCESS && ty == REG_DWORD.0 && data_len == 4 {
            out.push((String::from_utf16_lossy(&name_buf[..name_len as usize]), data));
        }
    }
    out
}

pub fn read_settings_under(root: HKEY, subkey_path: &str) -> Settings {
    let Ok(key) = open_path_nolink(root, subkey_path, KEY_READ) else {
        return Settings::default();
    };
    let profiles = read_app_profiles(key.0);
    Settings::from_lookup(
        |name| {
            let (rc, data) = query_dword(key.0, name);
            (rc == ERROR_SUCCESS.0).then_some(data)
        },
        profiles,
    )
}

pub fn write_dword_under(root: HKEY, subkey_path: &str, name: &str, value: u32) -> Result<(), u32> {
    let key = create_or_open_path_nolink(root, subkey_path, KEY_SET_VALUE)?;
    let wname = wide_nul(name);
    let bytes = value.to_le_bytes();
    // SAFETY: NUL-terminated name and 4-byte DWORD slice.
    let rc = unsafe { RegSetValueExW(key.0, PCWSTR(wname.as_ptr()), None, REG_DWORD, Some(&bytes)) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(rc.0)
    }
}

/// Reads current settings from `HKCU\<IDS.settings_key>` without following symlinks.
pub fn read_settings() -> Settings {
    match open_hkcu(KEY_READ) {
        Ok(hkcu) => read_settings_under(hkcu.0, IDS.settings_key),
        Err(_) => Settings::default(),
    }
}

/// Writes one `REG_DWORD` value to `HKCU\<IDS.settings_key>` without following symlinks.
pub fn write_dword(name: &str, value: u32) -> Result<(), u32> {
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_dword_under(hkcu.0, IDS.settings_key, name, value)
}

/// Writes one entry to `HKCU\<IDS.settings_key>\AppProfiles` without following symlinks (`mode` must be `0` or `1`).
pub fn write_app_profile(name: &str, mode: u8) -> Result<(), u32> {
    if mode > 1 {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    let Some(clean) = settings::sanitize_app_profile_name(name) else {
        return Err(ERROR_ACCESS_DENIED.0);
    };
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    let subkey = format!(r"{}\{}", IDS.settings_key, settings::SUBKEY_APP_PROFILES);
    write_dword_under(hkcu.0, &subkey, &clean, u32::from(mode))
}

/// Deletes one entry from `HKCU\<IDS.settings_key>\AppProfiles` without following symlinks.
pub fn delete_app_profile(name: &str) -> Result<(), u32> {
    let Some(clean) = settings::sanitize_app_profile_name(name) else {
        return Err(ERROR_ACCESS_DENIED.0);
    };
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    let subkey = format!(r"{}\{}", IDS.settings_key, settings::SUBKEY_APP_PROFILES);
    let key = open_path_nolink(hkcu.0, &subkey, KEY_SET_VALUE)?;
    let wname = wide_nul(&clean);
    // SAFETY: NUL-terminated sanitized value name.
    let rc = unsafe { RegDeleteValueW(key.0, PCWSTR(wname.as_ptr())) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(rc.0)
    }
}

/// Reads Windows light/dark app theme (`true` = dark mode).
#[allow(dead_code)]
pub fn is_dark_mode() -> bool {
    let Ok(hkcu) = open_hkcu(KEY_READ) else { return false };
    let Ok(key) = open_path_nolink(hkcu.0, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", KEY_READ) else {
        return false;
    };
    let (rc, data) = query_dword(key.0, "AppsUseLightTheme");
    rc == ERROR_SUCCESS.0 && data == 0
}

/// Strictly read-only, anti-symlink reader for Windows `Keyboard Layout\Toggle` hotkey settings.
pub fn read_win_shift_hotkey_mode_under(root: HKEY, subkey_path: &str) -> &'static str {
    let Ok(key) = open_path_nolink(root, subkey_path, KEY_READ) else {
        return "none";
    };
    let lang = query_sz_bounded(key.0, "Language Hotkey", 32);
    let legacy = query_sz_bounded(key.0, "Hotkey", 32);
    let layout = query_sz_bounded(key.0, "Layout Hotkey", 32);
    crate::helpers::classify_win_shift_hotkey(lang.as_deref(), legacy.as_deref(), layout.as_deref())
}

/// Reads Windows system Shift hotkey mode from `HKCU\Keyboard Layout\Toggle` (strictly read-only,
/// anti-symlink) and maps it to a closed static enum string (`"alt_shift"`, `"ctrl_shift"`, `"both"`, or `"none"`).
pub fn read_win_shift_hotkey_mode() -> &'static str {
    #[cfg(windows)]
    {
        match open_hkcu(KEY_READ) {
            Ok(hkcu) => read_win_shift_hotkey_mode_under(hkcu.0, r"Keyboard Layout\Toggle"),
            Err(_) => "none",
        }
    }
    #[cfg(not(windows))]
    {
        "none"
    }
}

// ---- Update subkey (`HKCU\<IDS.settings_key>\Update`, anti-symlink, NEVER stores URLs, W9-02) ----

pub const SUBKEY_UPDATE: &str = settings::SUBKEY_UPDATE;
pub const VAL_UPDATE_AUTO_CHECK: &str = settings::VAL_UPDATE_AUTO_CHECK;
pub const VAL_UPDATE_NOTIFY: &str = settings::VAL_UPDATE_NOTIFY;
pub const VAL_UPDATE_LAST_CHECK: &str = settings::VAL_UPDATE_LAST_CHECK;
pub const VAL_UPDATE_STATUS: &str = settings::VAL_UPDATE_STATUS;
pub const VAL_UPDATE_AVAILABLE_VERSION: &str = settings::VAL_UPDATE_AVAILABLE_VERSION;
pub const VAL_UPDATE_CHECKED_BY_VERSION: &str = settings::VAL_UPDATE_CHECKED_BY_VERSION;
pub const VAL_UPDATE_CHECK_INTERVAL: &str = settings::VAL_UPDATE_CHECK_INTERVAL;
pub const VAL_UPDATE_LAST_NOTIFIED_VERSION: &str = settings::VAL_UPDATE_LAST_NOTIFIED_VERSION;
pub const VAL_UPDATE_LAST_NOTIFIED_UNIX: &str = settings::VAL_UPDATE_LAST_NOTIFIED_UNIX;

fn query_qword(key: HKEY, name: &str) -> (u32, u64) {
    let wname = wide_nul(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut data = 0u64;
    let mut cb = std::mem::size_of::<u64>() as u32;
    // SAFETY: `data` is 8 bytes; `wname` is NUL-terminated.
    let rc = unsafe { RegQueryValueExW(key, PCWSTR(wname.as_ptr()), None, Some(&mut ty), Some((&mut data as *mut u64).cast::<u8>()), Some(&mut cb)) };
    if rc != ERROR_SUCCESS {
        return (rc.0, 0);
    }
    if ty != REG_QWORD || cb != 8 {
        return (ERROR_UNSUPPORTED_TYPE.0, 0);
    }
    (ERROR_SUCCESS.0, data)
}

/// Reads a bounded `REG_SZ` (SHUANGPIN-SCHEME-2, SEC-06): at most `max_bytes`, and what the second read gave must pass `settings::decode_reg_sz`.
fn query_sz_bounded(key: HKEY, name: &str, max_bytes: u32) -> Option<String> {
    let wname = wide_nul(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut cb = 0u32;
    // SAFETY: querying value type and byte length first.
    let rc = unsafe { RegQueryValueExW(key, PCWSTR(wname.as_ptr()), None, Some(&mut ty), None, Some(&mut cb)) };
    if rc != ERROR_SUCCESS || ty != REG_SZ || cb == 0 || cb > max_bytes || cb % 2 != 0 {
        return None;
    }
    let mut buf = vec![0u16; (cb / 2) as usize];
    // SAFETY: `buf` holds `cb` bytes.
    let rc2 = unsafe { RegQueryValueExW(key, PCWSTR(wname.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr().cast::<u8>()), Some(&mut cb)) };
    if rc2 != ERROR_SUCCESS || ty != REG_SZ {
        return None;
    }
    settings::decode_reg_sz(&buf, cb as usize)
}

/// Bytes read at most for `ShuangpinCustomName` (64 scalars of up to 2 UTF-16 units plus the NUL fit well inside).
const SHUANGPIN_NAME_MAX_REG_BYTES: u32 = 512;

/// The custom Double Pinyin display name under `root\subkey_path`, re-sanitized on every read (never trusted as stored).
pub fn read_shuangpin_custom_name_under(root: HKEY, subkey_path: &str) -> Option<String> {
    let key = open_path_nolink(root, subkey_path, KEY_READ).ok()?;
    query_sz_bounded(key.0, settings::VAL_SHUANGPIN_CUSTOM_NAME, SHUANGPIN_NAME_MAX_REG_BYTES).and_then(|s| settings::sanitize_shuangpin_custom_name(&s))
}

/// [`read_shuangpin_custom_name_under`] for `HKCU\<IDS.settings_key>`.
pub fn read_shuangpin_custom_name() -> Option<String> {
    let hkcu = open_hkcu(KEY_READ).ok()?;
    read_shuangpin_custom_name_under(hkcu.0, IDS.settings_key)
}

fn delete_value_key(key: HKEY, name: &str) -> Result<(), u32> {
    let wname = wide_nul(name);
    // SAFETY: NUL-terminated value name on a verified non-link key.
    let rc = unsafe { RegDeleteValueW(key, PCWSTR(wname.as_ptr())) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(rc.0)
    }
}

/// The settings key the import writes, opened (and created when absent) as ONE verified non-link key with `KEY_SET_VALUE |
/// KEY_QUERY_VALUE` BEFORE the custom file is replaced, so a key that is readable but not writable refuses the import up front.
pub fn open_shuangpin_key_under(root: HKEY, subkey_path: &str) -> Result<RegKey, u32> {
    create_or_open_path_nolink(root, subkey_path, KEY_SET_VALUE)
}

/// After a stored import, through the key from [`open_shuangpin_key_under`]: `ShuangpinCustomName` (the sanitized basename, deleted when
/// there is none), `ShuangpinScheme = 2`, then `ShuangpinCustomGen = previous + 1` (never 0), last so the host sees a complete change.
/// Restore default keeps the generation, so the first import after it still gets a new one. An unreadable previous value counts as 0 and
/// the value wraps to 1 after `u32::MAX`. The host can see the same `(2, generation)` for two different files in those two cases, and
/// when the file was replaced but this write then failed (the import reports failure; the spec records that path).
pub fn write_shuangpin_import(key: &RegKey, name: Option<&str>) -> Result<(), u32> {
    let (rc, prev) = query_dword(key.0, settings::VAL_SHUANGPIN_CUSTOM_GEN);
    let prev = if rc == ERROR_SUCCESS.0 { prev } else { 0 };
    match name.and_then(settings::sanitize_shuangpin_custom_name) {
        Some(clean) => write_sz_key(key.0, settings::VAL_SHUANGPIN_CUSTOM_NAME, &clean)?,
        None => delete_value_key(key.0, settings::VAL_SHUANGPIN_CUSTOM_NAME)?,
    }
    write_dword_key(key.0, settings::VAL_SHUANGPIN_SCHEME, 2)?;
    write_dword_key(key.0, settings::VAL_SHUANGPIN_CUSTOM_GEN, prev.wrapping_add(1).max(1))
}

/// "Restore default", through ONE verified non-link key: `ShuangpinScheme = 0`, no `ShuangpinCustomName`. `ShuangpinCustomGen` is
/// kept as it is: the next import goes on from it, so a host that misses the reset still sees a new generation.
pub fn write_shuangpin_reset_under(root: HKEY, subkey_path: &str) -> Result<(), u32> {
    let key = create_or_open_path_nolink(root, subkey_path, KEY_SET_VALUE)?;
    // Scheme first: if it fails, nothing changed (the display name of the still-active custom scheme stays).
    write_dword_key(key.0, settings::VAL_SHUANGPIN_SCHEME, 0)?;
    delete_value_key(key.0, settings::VAL_SHUANGPIN_CUSTOM_NAME)
}

fn write_qword_key(key: HKEY, name: &str, val: u64) -> Result<(), u32> {
    let wname = wide_nul(name);
    let bytes = val.to_le_bytes();
    // SAFETY: 8-byte QWORD slice and NUL-terminated name.
    let rc = unsafe { RegSetValueExW(key, PCWSTR(wname.as_ptr()), None, REG_QWORD, Some(&bytes)) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(rc.0)
    }
}

fn write_dword_key(key: HKEY, name: &str, val: u32) -> Result<(), u32> {
    let wname = wide_nul(name);
    let bytes = val.to_le_bytes();
    // SAFETY: 4-byte DWORD slice and NUL-terminated name.
    let rc = unsafe { RegSetValueExW(key, PCWSTR(wname.as_ptr()), None, REG_DWORD, Some(&bytes)) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(rc.0)
    }
}

fn write_sz_key(key: HKEY, name: &str, val: &str) -> Result<(), u32> {
    let wname = wide_nul(name);
    let wval: Vec<u8> = wide_nul(val).into_iter().flat_map(u16::to_le_bytes).collect();
    // SAFETY: NUL-terminated UTF-16LE REG_SZ bytes.
    let rc = unsafe { RegSetValueExW(key, PCWSTR(wname.as_ptr()), None, REG_SZ, Some(&wval)) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(rc.0)
    }
}

fn update_subkey_path() -> String {
    format!(r"{}\{SUBKEY_UPDATE}", IDS.settings_key)
}

/// Reads update state from `HKCU\<IDS.settings_key>\Update` without following symlinks.
/// If `UpdateCheckedByVersion` does not match the running `APP_VERSION_STR`, stale status and
/// available version are discarded (WIN-W9 §1.5). The automatic check follows `settings::update_auto_check`, like the host's scheduler.
pub fn read_update_state_under(root: HKEY, subkey_path: &str, current_version_str: &str) -> UpdateState {
    let mut st = UpdateState::default();
    let key = match open_path_nolink(root, subkey_path, KEY_READ) {
        Ok(k) => k,
        Err(rc) => {
            st.auto_check = settings::update_auto_check(rc, 0);
            return st;
        }
    };
    let (rc_auto, auto) = query_dword(key.0, VAL_UPDATE_AUTO_CHECK);
    st.auto_check = settings::update_auto_check(rc_auto, auto);
    let (rc_notify, notify) = query_dword(key.0, VAL_UPDATE_NOTIFY);
    if rc_notify == ERROR_SUCCESS.0 {
        st.notify = notify != 0;
    }
    let (rc_interval, raw_interval) = query_dword(key.0, VAL_UPDATE_CHECK_INTERVAL);
    st.check_interval_secs = settings::normalize_update_check_interval((rc_interval == ERROR_SUCCESS.0).then_some(raw_interval));
    let (rc_last, last) = query_qword(key.0, VAL_UPDATE_LAST_CHECK);
    if rc_last == ERROR_SUCCESS.0 {
        st.last_check_unix = last;
    }
    let checked_by = query_sz_bounded(key.0, VAL_UPDATE_CHECKED_BY_VERSION, 64);
    if checked_by.as_deref() != Some(current_version_str) {
        // Stale check from another installed version: clear cached status/available version.
        st.status = UpdateStatus::Never;
        st.available_version = None;
        st.last_notified_version = None;
        st.last_notified_unix = 0;
        return st;
    }
    st.last_notified_version = query_sz_bounded(key.0, VAL_UPDATE_LAST_NOTIFIED_VERSION, 64).and_then(|s| parse_version(&s).ok());
    let (rc_notified_at, notified_at) = query_qword(key.0, VAL_UPDATE_LAST_NOTIFIED_UNIX);
    if rc_notified_at == ERROR_SUCCESS.0 {
        st.last_notified_unix = notified_at;
    }
    let (rc_status, status_raw) = query_dword(key.0, VAL_UPDATE_STATUS);
    if rc_status == ERROR_SUCCESS.0 {
        st.status = UpdateStatus::from_u32(status_raw);
    }
    if st.status == UpdateStatus::Available {
        st.available_version = query_sz_bounded(key.0, VAL_UPDATE_AVAILABLE_VERSION, 64).and_then(|s| parse_version(&s).ok());
        if st.available_version.is_none() {
            st.status = UpdateStatus::Never;
        }
    }
    st
}

pub fn read_update_state() -> UpdateState {
    match open_hkcu(KEY_READ) {
        Ok(hkcu) => read_update_state_under(hkcu.0, &update_subkey_path(), shanjie_win_proto::APP_VERSION_STR),
        Err(_) => UpdateState { auto_check: false, ..UpdateState::default() },
    }
}

pub fn write_update_auto_check(on: bool) -> Result<(), u32> {
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_dword_under(hkcu.0, &update_subkey_path(), VAL_UPDATE_AUTO_CHECK, u32::from(on))
}

pub fn write_update_notify(on: bool) -> Result<(), u32> {
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_dword_under(hkcu.0, &update_subkey_path(), VAL_UPDATE_NOTIFY, u32::from(on))
}

/// Writes `UpdateCheckInterval` (`REG_DWORD`) under `HKCU\<IDS.settings_key>\Update` (anti-symlink; closed presets only).
pub fn write_update_check_interval_under(root: HKEY, subkey_path: &str, secs: u32) -> Result<(), u32> {
    if !settings::is_valid_update_check_interval(secs) {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    write_dword_under(root, subkey_path, VAL_UPDATE_CHECK_INTERVAL, secs)
}

pub fn write_update_check_interval(secs: u32) -> Result<(), u32> {
    if !settings::is_valid_update_check_interval(secs) {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_update_check_interval_under(hkcu.0, &update_subkey_path(), secs)
}

/// Records the last actually-posted update notification version (`REG_SZ`, strict `M.m.p`) and timestamp (`REG_QWORD`).
pub fn write_update_last_notified_under(root: HKEY, subkey_path: &str, ver: (u16, u16, u16), now_unix: u64) -> Result<(), u32> {
    let key = create_or_open_path_nolink(root, subkey_path, KEY_SET_VALUE)?;
    let ver_str = format!("{}.{}.{}", ver.0, ver.1, ver.2);
    write_sz_key(key.0, VAL_UPDATE_LAST_NOTIFIED_VERSION, &ver_str)?;
    write_qword_key(key.0, VAL_UPDATE_LAST_NOTIFIED_UNIX, now_unix)
}

pub fn write_update_last_notified(ver: (u16, u16, u16), now_unix: u64) -> Result<(), u32> {
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_update_last_notified_under(hkcu.0, &update_subkey_path(), ver, now_unix)
}

/// Clears `UpdateLastNotifiedVersion` and `UpdateLastNotifiedUnix` under `root\subkey_path` without following symlinks.
pub fn clear_update_last_notified_under(root: HKEY, subkey_path: &str) -> Result<(), u32> {
    let key = match open_path_nolink(root, subkey_path, KEY_SET_VALUE) {
        Ok(k) => k,
        Err(rc) if rc == ERROR_FILE_NOT_FOUND.0 || rc == ERROR_PATH_NOT_FOUND.0 => return Ok(()),
        Err(rc) => return Err(rc),
    };
    delete_value_key(key.0, VAL_UPDATE_LAST_NOTIFIED_VERSION)?;
    delete_value_key(key.0, VAL_UPDATE_LAST_NOTIFIED_UNIX)
}

/// Persists update check results under `HKCU\<IDS.settings_key>\Update` (anti-symlink; strictly numeric version, NEVER a URL).
/// Clears `UpdateLastNotifiedVersion` / `UpdateLastNotifiedUnix` when `status == UpdateStatus::UpToDate` (`S8-SEC-08`).
pub fn write_update_result_under(root: HKEY, subkey_path: &str, current_version_str: &str, last_check_unix: u64, status: UpdateStatus, available: Option<(u16, u16, u16)>) -> Result<(), u32> {
    let key = create_or_open_path_nolink(root, subkey_path, KEY_SET_VALUE)?;
    write_qword_key(key.0, VAL_UPDATE_LAST_CHECK, last_check_unix)?;
    write_dword_key(key.0, VAL_UPDATE_STATUS, status as u32)?;
    let avail_str = match available {
        Some((ma, mi, pa)) => format!("{ma}.{mi}.{pa}"),
        None => String::new(),
    };
    write_sz_key(key.0, VAL_UPDATE_AVAILABLE_VERSION, &avail_str)?;
    write_sz_key(key.0, VAL_UPDATE_CHECKED_BY_VERSION, current_version_str)?;
    if status == UpdateStatus::UpToDate {
        let _ = clear_update_last_notified_under(root, subkey_path);
    }
    Ok(())
}

pub fn write_update_result(last_check_unix: u64, status: UpdateStatus, available: Option<(u16, u16, u16)>) -> Result<(), u32> {
    let hkcu = open_hkcu(KEY_READ | KEY_WRITE)?;
    write_update_result_under(hkcu.0, &update_subkey_path(), shanjie_win_proto::APP_VERSION_STR, last_check_unix, status, available)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token;
    use windows::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW, KEY_ALL_ACCESS, REG_BINARY, REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_CREATE_LINK, REG_OPTION_VOLATILE};

    /// WIN-W1 §3.1 (W1-03): writing through a `REG_LINK` key in HKCU is refused and never mutates the target.
    #[test]
    fn reg_link_write_is_rejected_and_target_stays_untouched() {
        let pid = std::process::id();
        let hkcu = open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
        let target_rel = format!(r"Software\shanjie-settings-test-target-{pid}");
        let link_rel = format!(r"Software\shanjie-settings-test-link-{pid}");
        let target_w = wide_nul(&target_rel);
        let link_w = wide_nul(&link_rel);

        let mut h_target = HKEY::default();
        // SAFETY: volatile test key under current user's HKCU, cleaned up below.
        let rc = unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(target_w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_WRITE, None, &mut h_target, None) };
        assert_eq!(rc, ERROR_SUCCESS);
        let one = 1u32.to_le_bytes();
        // SAFETY: 4-byte DWORD.
        assert_eq!(unsafe { RegSetValueExW(h_target, w!("KeyScheme"), None, REG_DWORD, Some(&one)) }, ERROR_SUCCESS);
        // SAFETY: opened above.
        unsafe {
            let _ = RegCloseKey(h_target);
        }

        let facts = token::process_facts().expect("own token");
        let sid = token::sid_string(&facts.user).expect("user sid");
        let sym_target: Vec<u8> = format!(r"\Registry\User\{sid}\{target_rel}").encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut h_link = HKEY::default();
        // SAFETY: volatile REG_LINK key under current user's HKCU, cleaned up safely below.
        let rc_link = unsafe {
            RegCreateKeyExW(hkcu.0, PCWSTR(link_w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE | REG_OPTION_CREATE_LINK, KEY_WRITE, None, &mut h_link, None)
        };
        assert_eq!(rc_link, ERROR_SUCCESS, "create volatile REG_LINK");
        // SAFETY: UTF-16LE bytes without trailing NUL.
        assert_eq!(unsafe { RegSetValueExW(h_link, w!("SymbolicLinkValue"), None, REG_LINK, Some(&sym_target)) }, ERROR_SUCCESS);

        // Attempting to write through the REG_LINK MUST fail with ERROR_ACCESS_DENIED.
        assert_eq!(write_dword_under(hkcu.0, &link_rel, "KeyScheme", 0), Err(ERROR_ACCESS_DENIED.0));
        // Target must still hold KeyScheme = 1.
        assert_eq!(read_settings_under(hkcu.0, &target_rel).key_scheme, 1);

        // Clean up link safely without following it.
        // SAFETY: neutralise link value first, then delete the volatile key.
        unsafe {
            let _ = RegDeleteValueW(h_link, w!("SymbolicLinkValue"));
            let _ = RegCloseKey(h_link);
            let _ = RegDeleteKeyW(hkcu.0, PCWSTR(link_w.as_ptr()));
            let _ = RegDeleteTreeW(hkcu.0, PCWSTR(target_w.as_ptr()));
        }
    }

    #[test]
    fn update_state_clears_stale_version_and_rejects_url_in_available_version() {
        let pid = std::process::id();
        let hkcu = open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
        let rel = format!(r"Software\shanjie-update-test-{pid}");
        let rel_w = wide_nul(&rel);
        let mut h = HKEY::default();
        // SAFETY: volatile key under HKCU, deleted below.
        assert_eq!(
            unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(rel_w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_WRITE, None, &mut h, None) },
            ERROR_SUCCESS
        );
        let key = RegKey(h);
        assert!(write_dword_key(key.0, VAL_UPDATE_AUTO_CHECK, 1).is_ok());
        assert!(write_dword_key(key.0, VAL_UPDATE_NOTIFY, 0).is_ok());
        assert!(write_qword_key(key.0, VAL_UPDATE_LAST_CHECK, 1_700_000_000).is_ok());
        assert!(write_dword_key(key.0, VAL_UPDATE_STATUS, UpdateStatus::Available as u32).is_ok());
        assert!(write_sz_key(key.0, VAL_UPDATE_AVAILABLE_VERSION, "2.0.0").is_ok());
        assert!(write_sz_key(key.0, VAL_UPDATE_CHECKED_BY_VERSION, "1.0.0").is_ok());

        // Matching version reads Available(2.0.0).
        let st_match = read_update_state_under(hkcu.0, &rel, "1.0.0");
        assert!(st_match.auto_check);
        assert!(!st_match.notify);
        assert_eq!(st_match.status, UpdateStatus::Available);
        assert_eq!(st_match.available_version, Some((2, 0, 0)));

        // Mismatched running version clears stale status & available_version.
        let st_stale = read_update_state_under(hkcu.0, &rel, "2.0.0");
        assert_eq!(st_stale.status, UpdateStatus::Never);
        assert_eq!(st_stale.available_version, None);

        // Poisoned URL string in UpdateAvailableVersion is rejected (W9-02).
        assert!(write_sz_key(key.0, VAL_UPDATE_AVAILABLE_VERSION, "https://evil.example/a.msi").is_ok());
        let st_url = read_update_state_under(hkcu.0, &rel, "1.0.0");
        assert_eq!(st_url.status, UpdateStatus::Never);
        assert_eq!(st_url.available_version, None);

        drop(key);
        // SAFETY: volatile test key cleanup.
        unsafe {
            let _ = RegDeleteTreeW(hkcu.0, PCWSTR(rel_w.as_ptr()));
        }
    }

    #[test]
    fn win_shift_hotkey_mode_reads_toggle_values_and_rejects_reg_link() {
        let pid = std::process::id();
        let hkcu = open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
        let target_rel = format!(r"Software\shanjie-toggle-test-{pid}");
        let link_rel = format!(r"Software\shanjie-toggle-link-{pid}");
        let target_w = wide_nul(&target_rel);
        let link_w = wide_nul(&link_rel);

        // Missing key returns "none".
        assert_eq!(read_win_shift_hotkey_mode_under(hkcu.0, &target_rel), "none");

        let mut h_target = HKEY::default();
        // SAFETY: volatile key under HKCU, cleaned up below.
        assert_eq!(
            unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(target_w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_WRITE, None, &mut h_target, None) },
            ERROR_SUCCESS
        );
        let key = RegKey(h_target);
        assert!(write_sz_key(key.0, "Language Hotkey", "1").is_ok());
        assert!(write_sz_key(key.0, "Layout Hotkey", "2").is_ok());
        assert_eq!(read_win_shift_hotkey_mode_under(hkcu.0, &target_rel), "both");

        assert!(write_sz_key(key.0, "Language Hotkey", "3").is_ok());
        assert!(write_sz_key(key.0, "Hotkey", "1").is_ok());
        // Language Hotkey "3" overrides legacy Hotkey "1"; Layout Hotkey is still "2" -> "ctrl_shift".
        assert_eq!(read_win_shift_hotkey_mode_under(hkcu.0, &target_rel), "ctrl_shift");

        // Empty Language Hotkey falls back to legacy Hotkey "1"; Layout Hotkey "3" is unassigned -> "alt_shift".
        assert!(write_sz_key(key.0, "Language Hotkey", "").is_ok());
        assert!(write_sz_key(key.0, "Layout Hotkey", "3").is_ok());
        assert_eq!(read_win_shift_hotkey_mode_under(hkcu.0, &target_rel), "alt_shift");

        // REG_LINK pointing to target must be rejected and return "none".
        let facts = token::process_facts().expect("own token");
        let sid = token::sid_string(&facts.user).expect("user sid");
        let sym_target: Vec<u8> = format!(r"\Registry\User\{sid}\{target_rel}").encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut h_link = HKEY::default();
        // SAFETY: volatile REG_LINK key under current user's HKCU, cleaned up safely below.
        assert_eq!(
            unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(link_w.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE | REG_OPTION_CREATE_LINK, KEY_WRITE, None, &mut h_link, None) },
            ERROR_SUCCESS
        );
        // SAFETY: UTF-16LE bytes without trailing NUL.
        assert_eq!(unsafe { RegSetValueExW(h_link, w!("SymbolicLinkValue"), None, REG_LINK, Some(&sym_target)) }, ERROR_SUCCESS);
        assert_eq!(read_win_shift_hotkey_mode_under(hkcu.0, &link_rel), "none");

        drop(key);
        // SAFETY: neutralise link value first, then delete volatile test keys.
        unsafe {
            let _ = RegDeleteValueW(h_link, w!("SymbolicLinkValue"));
            let _ = RegCloseKey(h_link);
            let _ = RegDeleteKeyW(hkcu.0, PCWSTR(link_w.as_ptr()));
            let _ = RegDeleteTreeW(hkcu.0, PCWSTR(target_w.as_ptr()));
        }
    }

    /// Deletes the link key itself, by its handle (all access). `RegDeleteKeyW` does not: by name it ends in "not found" and leaves the key.
    fn delete_link(link: RegKey) {
        #[link(name = "ntdll")]
        extern "system" {
            fn NtDeleteKey(key: HKEY) -> i32;
        }
        // SAFETY: a live key handle with DELETE access; closed by `RegKey` afterwards.
        assert_eq!(unsafe { NtDeleteKey(link.0) }, 0, "NtDeleteKey");
    }

    /// A volatile key of its own under HKCU, deleted with everything below it.
    struct TestKey {
        hkcu: RegKey,
        rel: String,
        key: RegKey,
    }

    impl TestKey {
        fn new(tag: &str) -> Self {
            let hkcu = open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
            let rel = format!(r"Software\shanjie-settings-hostile-{tag}-{}", std::process::id());
            let key = Self::create(&hkcu, &rel, REG_OPTION_VOLATILE);
            Self { hkcu, rel, key }
        }

        fn create(hkcu: &RegKey, rel: &str, options: windows::Win32::System::Registry::REG_OPEN_CREATE_OPTIONS) -> RegKey {
            let w = wide_nul(rel);
            let mut h = HKEY::default();
            // SAFETY: a volatile test key under the current user's HKCU; closed by `RegKey`, deleted by the drop of `TestKey`.
            let rc = unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(w.as_ptr()), None, PCWSTR::null(), options, KEY_ALL_ACCESS, None, &mut h, None) };
            assert_eq!(rc, ERROR_SUCCESS);
            RegKey(h)
        }

        fn sub(&self, name: &str) -> RegKey {
            Self::create(&self.hkcu, &format!(r"{}\{name}", self.rel), REG_OPTION_VOLATILE)
        }

        /// `name` below this key as a registry link to `target`, another path under HKCU. Delete it with [`delete_link`].
        fn link(&self, name: &str, target: &str) -> RegKey {
            let sid = token::sid_string(&token::process_facts().expect("own token").user).expect("user sid");
            let link = Self::create(&self.hkcu, &format!(r"{}\{name}", self.rel), REG_OPTION_VOLATILE | REG_OPTION_CREATE_LINK);
            set(&link, "SymbolicLinkValue", REG_LINK, &wide_bytes(&format!(r"\Registry\User\{sid}\{target}")));
            link
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            let w = wide_nul(&self.rel);
            // SAFETY: deletes only this test's key.
            let rc = unsafe { RegDeleteTreeW(self.hkcu.0, PCWSTR(w.as_ptr())) };
            assert!(rc == ERROR_SUCCESS || std::thread::panicking(), "the test key stays: {rc:?}");
        }
    }

    fn wide_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn set(key: &RegKey, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) {
        let w = wide_nul(name);
        // For text without a NUL at its end the API stores one more character when a NUL happens to follow it in memory.
        let guarded = [data, &[0xFF; 4]].concat();
        // SAFETY: a live key handle, a NUL-terminated name and the bytes as given.
        assert_eq!(unsafe { RegSetValueExW(key.0, PCWSTR(w.as_ptr()), None, ty, Some(&guarded[..data.len()])) }, ERROR_SUCCESS);
    }

    /// The same cases as in the other program's reader of these values.
    #[test]
    fn query_sz_bounded_takes_whole_bounded_text_only() {
        let t = TestKey::new("sz");
        let read = |ty: REG_VALUE_TYPE, data: &[u8]| {
            set(&t.key, "V", ty, data);
            query_sz_bounded(t.key.0, "V", 64)
        };
        assert_eq!(read(REG_SZ, &wide_bytes("1.2.3")).as_deref(), Some("1.2.3"), "without a NUL at the end");
        assert_eq!(read(REG_SZ, &wide_bytes("1.2.3\0")).as_deref(), Some("1.2.3"));
        assert_eq!(read(REG_SZ, &wide_bytes(&"a".repeat(32))).map(|s| s.len()), Some(32), "64 bytes");
        assert_eq!(read(REG_SZ, &wide_bytes("1.2.3\0")[..11]), None, "an odd byte count");
        assert_eq!(read(REG_SZ, &wide_bytes("a\0b\0")), None, "a NUL inside");
        assert_eq!(read(REG_SZ, &[0x61, 0x00, 0x00, 0xD8]), None, "a lone surrogate");
        assert_eq!(read(REG_SZ, &wide_bytes(&"a".repeat(33))), None, "66 bytes");
        assert_eq!(read(REG_SZ, &[]), None, "no bytes");
        for ty in [REG_EXPAND_SZ, REG_MULTI_SZ, REG_BINARY] {
            assert_eq!(read(ty, &wide_bytes("1.2.3")), None, "type {}", ty.0);
        }
        assert_eq!(query_sz_bounded(t.key.0, "Missing", 64), None);
    }

    #[test]
    fn numbers_of_another_type_or_length_are_not_read() {
        let t = TestKey::new("num");
        for (ty, len) in [(REG_DWORD, 3), (REG_DWORD, 5), (REG_BINARY, 4), (REG_QWORD, 8), (REG_SZ, 4)] {
            set(&t.key, "D", ty, &vec![1u8; len]);
            let (rc, v) = query_dword(t.key.0, "D");
            assert!(rc != ERROR_SUCCESS.0 && v == 0, "type {}, {len} bytes as a DWORD", ty.0);
        }
        for (ty, len) in [(REG_QWORD, 4), (REG_QWORD, 9), (REG_BINARY, 8), (REG_DWORD, 4)] {
            set(&t.key, "Q", ty, &vec![1u8; len]);
            let (rc, v) = query_qword(t.key.0, "Q");
            assert!(rc != ERROR_SUCCESS.0 && v == 0, "type {}, {len} bytes as a QWORD", ty.0);
        }
    }

    /// Values nobody can use in `AppProfiles` are skipped one by one; the good ones behind them are still read.
    #[test]
    fn app_profiles_skip_garbage_and_keep_the_rest() {
        let t = TestKey::new("prof");
        let sub = t.sub(settings::SUBKEY_APP_PROFILES);
        set(&sub, &"x".repeat(300), REG_DWORD, &0u32.to_le_bytes());
        set(&sub, "binary.exe", REG_BINARY, &[0; 8]);
        set(&sub, "", REG_DWORD, &0u32.to_le_bytes());
        set(&sub, "a.exe", REG_DWORD, &0u32.to_le_bytes());
        set(&sub, "Z.exe", REG_DWORD, &1u32.to_le_bytes());
        let got: Vec<(String, u8)> = read_settings_under(t.hkcu.0, &t.rel).app_profiles.into_iter().collect();
        assert_eq!(got, [("a.exe".to_owned(), 0), ("z.exe".to_owned(), 1)]);
    }

    #[test]
    fn a_linked_app_profiles_key_reads_as_empty_and_the_rest_is_read() {
        let t = TestKey::new("proflink");
        let target = t.sub("Elsewhere");
        set(&target, "a.exe", REG_DWORD, &0u32.to_le_bytes());
        set(&t.key, settings::VAL_KEY_SCHEME, REG_DWORD, &0u32.to_le_bytes());
        let link = t.link(settings::SUBKEY_APP_PROFILES, &format!(r"{}\Elsewhere", t.rel));
        let s = read_settings_under(t.hkcu.0, &t.rel);
        delete_link(link);
        assert!(s.app_profiles.is_empty());
        assert_eq!(s.key_scheme, 0, "the other settings are read");
    }

    /// The switch in the window shows what the host's scheduler goes by: on only for a missing key or value, or a nonzero DWORD.
    #[test]
    fn auto_check_reads_off_when_the_value_or_the_key_cannot_be_read() {
        let t = TestKey::new("auto");
        let read = |sub: &str| read_update_state_under(t.hkcu.0, &format!(r"{}\{sub}", t.rel), "1.0.0").auto_check;
        assert!(read("Missing"), "no key");
        let key = t.sub("Update");
        assert!(read("Update"), "no value");
        set(&key, VAL_UPDATE_AUTO_CHECK, REG_SZ, &wide_bytes("0\0"));
        assert!(!read("Update"), "a value of another type");
        set(&key, VAL_UPDATE_AUTO_CHECK, REG_DWORD, &0u32.to_le_bytes());
        assert!(!read("Update"));
        set(&key, VAL_UPDATE_AUTO_CHECK, REG_DWORD, &1u32.to_le_bytes());
        assert!(read("Update"));
        let link = t.link("Linked", &format!(r"{}\Update", t.rel));
        let linked = read("Linked");
        delete_link(link);
        assert!(!linked, "a link");
    }

    #[test]
    fn update_check_interval_and_last_notified_enforce_presets_anti_symlink_and_up_to_date_clear() {
        let t = TestKey::new("interval");
        let sub = format!(r"{}\Update", t.rel);
        // Default interval when missing is daily (86_400).
        assert_eq!(read_update_state_under(t.hkcu.0, &sub, "1.0.0").check_interval_secs, 86_400);
        // Non-preset writes are rejected before creating or mutating any key.
        assert_eq!(write_update_check_interval_under(t.hkcu.0, &sub, 123), Err(ERROR_ACCESS_DENIED.0));
        assert_eq!(write_update_check_interval_under(t.hkcu.0, &sub, 0), Err(ERROR_ACCESS_DENIED.0));
        // Create volatile `Update` child under volatile `TestKey` so Windows does not reject
        // `REG_OPTION_NON_VOLATILE` child creation with `ERROR_CHILD_MUST_BE_VOLATILE` (1021).
        let _upd = t.sub("Update");
        // Valid preset persists and survives version change.
        assert!(write_update_check_interval_under(t.hkcu.0, &sub, 3_600).is_ok());
        assert_eq!(read_update_state_under(t.hkcu.0, &sub, "1.0.0").check_interval_secs, 3_600);
        assert_eq!(read_update_state_under(t.hkcu.0, &sub, "2.0.0").check_interval_secs, 3_600);

        // Record Available + last notified, verify read back, then UpToDate clears last_notified.
        assert!(write_update_result_under(t.hkcu.0, &sub, "1.0.0", 1_700_000_000, UpdateStatus::Available, Some((1, 4, 1))).is_ok());
        assert!(write_update_last_notified_under(t.hkcu.0, &sub, (1, 4, 1), 1_700_000_010).is_ok());
        let st = read_update_state_under(t.hkcu.0, &sub, "1.0.0");
        assert_eq!(st.last_notified_version, Some((1, 4, 1)));
        assert_eq!(st.last_notified_unix, 1_700_000_010);

        assert!(write_update_result_under(t.hkcu.0, &sub, "1.0.0", 1_700_000_100, UpdateStatus::UpToDate, None).is_ok());
        let st2 = read_update_state_under(t.hkcu.0, &sub, "1.0.0");
        assert_eq!(st2.status, UpdateStatus::UpToDate);
        assert_eq!(st2.last_notified_version, None);
        assert_eq!(st2.last_notified_unix, 0);

        // Symlinked Update subkey rejects writes.
        let link = t.link("LinkedUpd", &sub);
        let link_sub = format!(r"{}\LinkedUpd", t.rel);
        let res = write_update_check_interval_under(t.hkcu.0, &link_sub, 21_600);
        delete_link(link);
        assert_eq!(res, Err(ERROR_ACCESS_DENIED.0));
        assert_eq!(read_update_state_under(t.hkcu.0, &sub, "1.0.0").check_interval_secs, 3_600);
    }
}
