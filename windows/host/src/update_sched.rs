//! Background update-check scheduler for `shanjie-host.exe` (WIN-W9 §1.5, W9-04, S8-SEC-08).
//!
//! Security invariants:
//! - `shanjie-host.exe` NEVER imports any network DLL; it only launches `<install_dir>\shanjie-settings.exe --check-update`.
//! - Scheduling is enabled ONLY when `release-ids` is on, `timing` is off, and version is not `0.0.*`
//!   (excludes dev builds, `0.0.0`, timing builds, and CI test MSIs `0.0.<run>`).
//! - Launches child with `bInheritHandles = false`, literal `--check-update`, clean user environment via
//!   `CreateEnvironmentBlock(hToken, false)`, and `CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT`.
//! - Enforces anti-symlink HKCU read, configurable hourly-to-monthly preset interval (default 24h),
//!   >= 50-minute in-memory monotonic cooldown (`MONOTONIC_COOLDOWN_SECS = 3000` with `POLL_INTERVAL_SECS = 600`),
//!   and never spawns a second child while the previous child process handle is still alive.

use shanjie_win_proto::settings::{normalize_update_check_interval, UPDATE_CHECK_INTERVAL_DEFAULT_SECS};

pub const INITIAL_DELAY_SECS: u64 = 60;
pub const POLL_INTERVAL_SECS: u64 = 600;
pub const CHECK_INTERVAL_SECS: u64 = UPDATE_CHECK_INTERVAL_DEFAULT_SECS as u64;
pub const MONOTONIC_COOLDOWN_SECS: u64 = 3000;

/// Returns `true` only for shipping non-timing release builds with version `>= 0.1.0` (not `0.0.*`).
pub const fn scheduling_enabled(release_ids: bool, timing: bool, ver: (u16, u16, u16)) -> bool {
    release_ids && !timing && !(ver.0 == 0 && ver.1 == 0)
}

/// Pure configurable-interval scheduling predicate (normalizes `interval_secs` to the closed preset set).
pub const fn should_check(auto_check: bool, interval_secs: u32, last_check_unix: u64, now_unix: u64) -> bool {
    if !auto_check {
        return false;
    }
    if last_check_unix == 0 {
        return true;
    }
    let effective = normalize_update_check_interval(Some(interval_secs)) as u64;
    now_unix.saturating_sub(last_check_unix) >= effective
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use crate::guard;
    use crate::settings_reg;
    use shanjie_win_proto::ids::IDS;
    use shanjie_win_proto::settings::{
        normalize_update_check_interval, update_auto_check, SUBKEY_UPDATE, UPDATE_CHECK_INTERVAL_DEFAULT_SECS, VAL_UPDATE_AUTO_CHECK, VAL_UPDATE_CHECK_INTERVAL,
    };
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::Registry::{RegQueryValueExW, HKEY, KEY_READ, REG_QWORD, REG_VALUE_TYPE};
    use windows::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };

    fn query_qword(key: HKEY, name: PCWSTR) -> Option<u64> {
        let mut ty = REG_VALUE_TYPE::default();
        let mut data = 0u64;
        let mut cb = std::mem::size_of::<u64>() as u32;
        // SAFETY: 8-byte out buffer and static NUL-terminated value name.
        let rc = unsafe { RegQueryValueExW(key, name, None, Some(&mut ty), Some((&mut data as *mut u64).cast::<u8>()), Some(&mut cb)) };
        (rc == ERROR_SUCCESS && ty == REG_QWORD && cb == 8).then_some(data)
    }

    /// Reads `(auto_check, interval_secs, last_check_unix)` from `HKCU\<IDS.settings_key>\Update` without following symlinks;
    /// what cannot be read is off (`update_auto_check`), and an absent/invalid interval defaults to daily (`86_400`).
    fn read_schedule_state() -> (bool, u32, u64) {
        match settings_reg::open_hkcu(KEY_READ) {
            Ok(hkcu) => read_schedule_state_under(hkcu.0, &format!(r"{}\{SUBKEY_UPDATE}", IDS.settings_key)),
            Err(_) => (false, UPDATE_CHECK_INTERVAL_DEFAULT_SECS, 0),
        }
    }

    fn read_schedule_state_under(root: HKEY, subkey_path: &str) -> (bool, u32, u64) {
        let key = match settings_reg::open_path_nolink(root, subkey_path, KEY_READ) {
            Ok(k) => k,
            Err(rc) => return (update_auto_check(rc, 0), UPDATE_CHECK_INTERVAL_DEFAULT_SECS, 0),
        };
        let (rc, auto) = settings_reg::query_dword(key.0, VAL_UPDATE_AUTO_CHECK);
        let (rc_iv, raw_iv) = settings_reg::query_dword(key.0, VAL_UPDATE_CHECK_INTERVAL);
        let interval = normalize_update_check_interval((rc_iv == ERROR_SUCCESS.0).then_some(raw_iv));
        (update_auto_check(rc, auto), interval, query_qword(key.0, w!("UpdateLastCheck")).unwrap_or(0))
    }

    fn now_unix() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    /// Launches `<install_dir>\shanjie-settings.exe --check-update` with a clean user environment block
    /// and zero inherited handles (`bInheritHandles = false`). Returns the child process handle on success.
    pub(crate) fn spawn_check_update_child(install_dir: &Path) -> Option<HANDLE> {
        let exe = install_dir.join("shanjie-settings.exe");
        let app_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let dir_w: Vec<u16> = install_dir.as_os_str().encode_wide().chain([0]).collect();
        let mut cmd_w: Vec<u16> = format!("\"{}\" --check-update", exe.display()).encode_utf16().chain([0]).collect();

        let mut htok = HANDLE::default();
        // SAFETY: current process pseudo-handle; token closed immediately after `CreateEnvironmentBlock`.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut htok) }.is_err() {
            return None;
        }
        let mut env_block: *mut c_void = std::ptr::null_mut();
        // SAFETY: `htok` has TOKEN_QUERY | TOKEN_DUPLICATE; `bInherit = false`; freed below.
        let env_ok = unsafe { CreateEnvironmentBlock(&mut env_block, Some(htok), false) };
        // SAFETY: opened above.
        unsafe {
            let _ = CloseHandle(htok);
        }
        if env_ok.is_err() || env_block.is_null() {
            return None;
        }

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: pinned application path, writable NUL-terminated literal command line, bInheritHandles = false,
        // clean user environment block (freed immediately below).
        let started = unsafe {
            CreateProcessW(
                PCWSTR(app_w.as_ptr()),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                Some(env_block),
                PCWSTR(dir_w.as_ptr()),
                &si,
                &mut pi,
            )
            .is_ok()
        };
        // SAFETY: allocated by `CreateEnvironmentBlock` above.
        unsafe {
            let _ = DestroyEnvironmentBlock(env_block);
        }
        if !started {
            return None;
        }
        // SAFETY: thread handle is not needed; caller owns `pi.hProcess`.
        unsafe {
            let _ = CloseHandle(pi.hThread);
        }
        Some(pi.hProcess)
    }

    pub fn spawn(install_dir: PathBuf) {
        if !scheduling_enabled(cfg!(feature = "release-ids"), cfg!(feature = "timing"), shanjie_win_proto::APP_VERSION.tuple()) {
            return;
        }
        let _ = std::thread::Builder::new().spawn(move || {
            guard::run((), || {
                std::thread::sleep(Duration::from_secs(INITIAL_DELAY_SECS));
                let mut child: Option<HANDLE> = None;
                let mut last_launch: Option<Instant> = None;
                loop {
                    // Reap previous child if finished; skip if still running.
                    if let Some(h) = child {
                        // SAFETY: process handle returned by `CreateProcessW`.
                        let state = unsafe { WaitForSingleObject(h, 0) };
                        if state == WAIT_OBJECT_0 {
                            // SAFETY: closing exited process handle once.
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            child = None;
                        }
                    }
                    let cooled_down = last_launch.map_or(true, |t| t.elapsed() >= Duration::from_secs(MONOTONIC_COOLDOWN_SECS));
                    if child.is_none() && cooled_down {
                        let (auto_check, interval_secs, last_check) = read_schedule_state();
                        if should_check(auto_check, interval_secs, last_check, now_unix()) {
                            if let Some(h) = spawn_check_update_child(&install_dir) {
                                child = Some(h);
                                last_launch = Some(Instant::now());
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_secs(POLL_INTERVAL_SECS));
                }
            });
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Registry::{
            RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, KEY_ALL_ACCESS, KEY_WRITE, REG_DWORD, REG_LINK, REG_OPEN_CREATE_OPTIONS, REG_OPTION_CREATE_LINK, REG_OPTION_VOLATILE, REG_SZ,
        };

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain([0]).collect()
        }

        /// A value of the wrong type, and a key behind a link, never read as "switched on"; a missing key or value does.
        #[test]
        fn schedule_state_is_off_when_the_switch_cannot_be_read() {
            let hkcu = settings_reg::open_hkcu(KEY_READ | KEY_WRITE).expect("RegOpenCurrentUser");
            let rel = format!(r"Software\shanjie-host-sched-{}", std::process::id());
            let link_rel = format!("{rel}-link");
            assert_eq!(read_schedule_state_under(hkcu.0, &rel), (true, 86_400, 0), "no key");

            let create = |rel: &str, options: REG_OPEN_CREATE_OPTIONS| {
                let w = wide(rel);
                let mut h = HKEY::default();
                // SAFETY: a volatile test key under the current user's HKCU, deleted below.
                assert_eq!(unsafe { RegCreateKeyExW(hkcu.0, PCWSTR(w.as_ptr()), None, PCWSTR::null(), options, KEY_ALL_ACCESS, None, &mut h, None) }, ERROR_SUCCESS);
                settings_reg::RegKey(h)
            };
            let set = |key: &settings_reg::RegKey, name: PCWSTR, ty: REG_VALUE_TYPE, data: &[u8]| {
                // SAFETY: a live key handle, a static name and the bytes as given.
                assert_eq!(unsafe { RegSetValueExW(key.0, name, None, ty, Some(data)) }, ERROR_SUCCESS);
            };
            let key = create(&rel, REG_OPTION_VOLATILE);
            let read = || read_schedule_state_under(hkcu.0, &rel);
            assert_eq!(read(), (true, 86_400, 0), "no value");
            set(&key, w!("UpdateLastCheck"), REG_QWORD, &1_700_000_000u64.to_le_bytes());
            set(&key, w!("UpdateAutoCheck"), REG_DWORD, &1u32.to_le_bytes());
            set(&key, w!("UpdateCheckInterval"), REG_DWORD, &3_600u32.to_le_bytes());
            assert_eq!(read(), (true, 3_600, 1_700_000_000));
            // Non-preset DWORD falls back to daily (86_400).
            set(&key, w!("UpdateCheckInterval"), REG_DWORD, &42u32.to_le_bytes());
            assert_eq!(read(), (true, 86_400, 1_700_000_000));
            set(&key, w!("UpdateCheckInterval"), REG_DWORD, &3_600u32.to_le_bytes());

            let sid = crate::token::sid_string(&crate::token::process_facts().expect("own token").user).expect("user sid");
            let target: Vec<u8> = format!(r"\Registry\User\{sid}\{rel}").encode_utf16().flat_map(u16::to_le_bytes).collect();
            let link = create(&link_rel, REG_OPTION_VOLATILE | REG_OPTION_CREATE_LINK);
            set(&link, w!("SymbolicLinkValue"), REG_LINK, &target);
            let linked = read_schedule_state_under(hkcu.0, &link_rel);

            let zero: Vec<u8> = wide("0").into_iter().flat_map(u16::to_le_bytes).collect();
            set(&key, w!("UpdateAutoCheck"), REG_SZ, &zero);
            let text = read();
            set(&key, w!("UpdateLastCheck"), REG_DWORD, &1u32.to_le_bytes());
            let short = read();
            drop(key);
            settings_reg::delete_link(link);
            let rel_w = wide(&rel);
            // SAFETY: deletes only this test's key.
            assert_eq!(unsafe { RegDeleteTreeW(hkcu.0, PCWSTR(rel_w.as_ptr())) }, ERROR_SUCCESS);
            assert_eq!(linked, (false, 86_400, 0), "a link");
            assert_eq!(text, (false, 3_600, 1_700_000_000), "a switch that is text");
            assert_eq!(short, (false, 3_600, 0), "a time of another type");
        }
    }
}

#[cfg(windows)]
pub use win_impl::spawn;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduling_gate_matches_version_and_feature_rules() {
        assert!(scheduling_enabled(true, false, (1, 2, 3)));
        assert!(scheduling_enabled(true, false, (0, 1, 0)));
        assert!(!scheduling_enabled(true, false, (0, 0, 0)));
        assert!(!scheduling_enabled(true, false, (0, 0, 123)));
        assert!(!scheduling_enabled(true, true, (1, 2, 3)));
        assert!(!scheduling_enabled(false, false, (1, 2, 3)));
    }

    #[test]
    fn should_check_enforces_configurable_presets_cooldown_and_auto_check_flag() {
        assert_eq!(POLL_INTERVAL_SECS, 600);
        assert_eq!(MONOTONIC_COOLDOWN_SECS, 3000);
        assert!(!should_check(false, 3_600, 0, 1_700_000_000));
        assert!(should_check(true, 3_600, 0, 1_700_000_000));
        for preset in shanjie_win_proto::settings::UPDATE_CHECK_INTERVAL_PRESETS {
            let p = preset as u64;
            assert!(!should_check(true, preset, 1_700_000_000, 1_700_000_000 + p - 1), "preset {preset} - 1");
            assert!(should_check(true, preset, 1_700_000_000, 1_700_000_000 + p), "preset {preset}");
        }
        // Unknown / tampered non-preset interval falls back to daily (86_400).
        assert!(!should_check(true, 1, 1_700_000_000, 1_700_086_399));
        assert!(should_check(true, 1, 1_700_000_000, 1_700_086_400));
        // Backward clock jump does not spam checks.
        assert!(!should_check(true, 3_600, 1_700_086_400, 1_700_000_000));
    }
}
