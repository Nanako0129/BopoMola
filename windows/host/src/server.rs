//! Startup and the pipe server of the resident host (docs/spec/windows-tip.md §5; WIN-W1 §1.3).
//!
//! - `run`: self-check (exactly Medium, no AppContainer, not restricted, not elevated, not session 0,
//!   not a service account, no package identity), `SetDefaultDllDirectories(SYSTEM32)`, `--logon`
//!   profile check, WER exclusion, pipe creation, anti-symlink HKCU read, model load + warm-up,
//!   `ShanjieShared` extraction, install, and `settings_reg` watcher thread.
//! - `Client` records `restricted: bool` and verified non-zero `pid: Option<u32>`.
//! - `T_GET_DIAG` allows ONLY `!app_container && !restricted && !elevated && integrity == MEDIUM_RID`
//!   and verified `pid` image == `<install_dir>\shanjie-settings.exe`; all others disconnect silently.
//! - `T_CLEAR_LEARNING` allows ONLY `!app_container && !restricted && integrity >= MEDIUM_RID`; all
//!   others disconnect silently (W4 calls `engine::clear_learning()` and returns `Cleared { ok }`).

use crate::diag;
use crate::engine::{self, Answer, LearnAuth, Owner};
use crate::guard;
use crate::learn_lock::{self, LockOutcome};
use crate::pipeio::{self, Pipe};
use crate::profile::{self, AppIdentity, ClientPolicy};
use crate::settings_reg;
use crate::startup::{self, Launch};
pub use crate::startup::exit;
use crate::timing;
use crate::token::{self, Facts};
use shanjie_win_proto::ids::IDS;
use shanjie_win_proto::settings;
use shanjie_win_proto::{self as proto, Accept, ClientMsg, HostSession, MenuAction, ServerMsg};
use std::collections::{BTreeMap, HashSet};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{RevertToSelf, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_DUPLICATE, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    GetFileType, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_TYPE_DISK, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::ErrorReporting::WerAddExcludedApplication;
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Memory::{
    CreateFileMappingW, CreateMemoryResourceNotification, LowMemoryResourceNotification, MapViewOfFile, PrefetchVirtualMemory, UnmapViewOfFile, FILE_MAP_READ, PAGE_READONLY,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetCurrentProcess, GetCurrentThread, GetPriorityClass, GetProcessInformation, OpenProcess, OpenProcessToken, OpenThreadToken, ProcessMemoryPriority,
    ProcessPowerThrottling, QueryFullProcessImageNameW, ResetEvent, SetEvent, SetPriorityClass, SetProcessInformation, WaitForMultipleObjects, WaitForSingleObject, INFINITE, MEMORY_PRIORITY_INFORMATION,
    MEMORY_PRIORITY_NORMAL, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::TextServices::{CLSID_TF_InputProcessorProfiles, ITfInputProcessorProfiles};

const MENU_LAUNCH_MIN_GAP: Duration = Duration::from_secs(2);
const MENU_WRITE_MIN_GAP: Duration = Duration::from_millis(150);
static MENU_LAUNCH_LAST: Mutex<Option<Instant>> = Mutex::new(None);
static MENU_WRITE_LAST: Mutex<Option<Instant>> = Mutex::new(None);

pub const INSTANCES: u32 = 64;
const PER_CLIENT: u32 = 4;
const HELLO: Duration = Duration::from_secs(1);
const WRITE: Duration = Duration::from_secs(1);
const LINGER: Duration = Duration::from_secs(1);
const BUFFER: u32 = 4096;

pub const EXIT_SELF_CHECK: i32 = 2;
pub const EXIT_SETUP: i32 = 3;
pub const EXIT_PIPE: i32 = 4;
pub const EXIT_LOAD: i32 = 5;
pub const EXIT_REVERT: i32 = 7;
pub const EXIT_NOT_ENABLED: i32 = 8;
const LANGID_ZH_TW: u16 = 0x0404;

fn sddl(user_sid: &str) -> String {
    format!("D:P(A;;0x12019F;;;{user_sid})(A;;0x120083;;;AC)(A;;0x120083;;;S-1-15-2-2)S:(ML;;NW;;;LW)")
}

fn soon(d: Duration) -> Option<Instant> {
    Some(Instant::now() + d)
}

fn exe_path() -> Option<PathBuf> {
    let mut cap = 512usize;
    loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: `buf` holds `cap` units.
        let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if n == 0 {
            return None;
        }
        if n < cap {
            return Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])));
        }
        if cap >= 65536 {
            return None;
        }
        cap *= 2;
    }
}

fn self_check(f: &Facts) -> bool {
    f.integrity == token::MEDIUM_RID && f.app_container.is_none() && !f.restricted && !f.elevated && f.session != 0 && !token::is_service_account(&f.user) && !token::has_package()
}

pub fn key_scheme_from(rc: u32, data: u32) -> (u32, u64) {
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;
    match rc {
        ERROR_SUCCESS if data <= 1 => (data, 1),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => (1, 0),
        _ => (1, 2),
    }
}

fn profile_enabled() -> bool {
    // SAFETY: plain COM calls with live arguments; `CoUninitialize` pairs successful `CoInitializeEx`.
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return false;
        }
        let (clsid, profile) = (GUID::from_u128(IDS.clsid), GUID::from_u128(IDS.profile));
        let profiles: windows::core::Result<ITfInputProcessorProfiles> = CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER);
        let answer = profiles.and_then(|p| p.IsEnabledLanguageProfile(&clsid, LANGID_ZH_TW, &profile)).is_ok_and(|b| b.as_bool());
        CoUninitialize();
        answer
    }
}

/// Verifies whether `pid` (must be `Some(non-zero)`) has an OS Win32 image path matching `want_utf16`
/// (ASCII case-insensitive, failing closed on any query error).
fn pid_image_matches(pid: Option<u32>, want_utf16: &[u16]) -> bool {
    let Some(pid) = pid.filter(|&p| p != 0) else {
        return false;
    };
    if want_utf16.is_empty() {
        return false;
    }
    // SAFETY: query-only process handle, closed below.
    let Ok(proc_h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 code units.
    let ok = unsafe { QueryFullProcessImageNameW(proc_h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(proc_h);
    }
    ok && len > 0 && startup::same_path(&buf[..len as usize], want_utf16)
}

/// Queries the OS Win32 image path for `pid` (strictly non-zero) and extracts a sanitized lowercase ASCII
/// executable basename via `startup::extract_exe_basename` (WIN-W12 S3; NEVER falls back to `Hello.app_id`).
fn query_pid_exe_basename(pid: Option<u32>) -> Option<String> {
    let pid = pid.filter(|&p| p != 0)?;
    // SAFETY: query-only process handle, closed below.
    let proc_h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 code units.
    let ok = unsafe { QueryFullProcessImageNameW(proc_h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(proc_h);
    }
    if !ok || len == 0 || (len as usize) > buf.len() {
        return None;
    }
    startup::extract_exe_basename(&buf[..len as usize])
}

/// Spawns `<host_dir>\shanjie-settings.exe` with zero inherited handles, clean user environment block,
/// `CREATE_UNICODE_ENVIRONMENT | CREATE_BREAKAWAY_FROM_JOB` (single fallback without breakaway on
/// `ERROR_ACCESS_DENIED`), and compile-time literal argument only (WIN-W12 S1, S4, S5).
fn spawn_settings_child(host_dir: &Path, literal_arg: Option<&'static str>) -> bool {
    let exe = host_dir.join("shanjie-settings.exe");
    let app_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let dir_w: Vec<u16> = host_dir.as_os_str().encode_wide().chain([0]).collect();
    let mut cmd_w: Option<Vec<u16>> = literal_arg.map(|arg| {
        let q = u16::from(b'"');
        std::iter::once(q)
            .chain(exe.as_os_str().encode_wide())
            .chain([q, u16::from(b' ')])
            .chain(arg.encode_utf16())
            .chain([0])
            .collect()
    });

    let mut htok = HANDLE::default();
    // SAFETY: pseudo handle of current process; closed immediately after `CreateEnvironmentBlock`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut htok) }.is_err() {
        return false;
    }
    let mut env_block: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `htok` has TOKEN_QUERY | TOKEN_DUPLICATE; `bInherit = false`; freed below.
    let env_ok = unsafe { CreateEnvironmentBlock(&mut env_block, Some(htok), false) };
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(htok);
    }
    if env_ok.is_err() || env_block.is_null() {
        return false;
    }

    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let primary = PROCESS_CREATION_FLAGS(startup::host_settings_launch_flags());
    // SAFETY: pinned app path, NUL-terminated optional writable command line, clean user env block, bInheritHandles = false.
    let started = unsafe {
        let cmd_ptr = cmd_w.as_mut().map(|v| PWSTR(v.as_mut_ptr()));
        if CreateProcessW(PCWSTR(app_w.as_ptr()), cmd_ptr, None, None, false, primary, Some(env_block), PCWSTR(dir_w.as_ptr()), &si, &mut pi).is_ok() {
            true
        } else {
            let last_err = GetLastError().0;
            if let Some(fb) = startup::host_settings_launch_fallback_flags(last_err) {
                pi = PROCESS_INFORMATION::default();
                let cmd_ptr_fb = cmd_w.as_mut().map(|v| PWSTR(v.as_mut_ptr()));
                CreateProcessW(PCWSTR(app_w.as_ptr()), cmd_ptr_fb, None, None, false, PROCESS_CREATION_FLAGS(fb), Some(env_block), PCWSTR(dir_w.as_ptr()), &si, &mut pi).is_ok()
            } else {
                false
            }
        }
    };
    // SAFETY: allocated by `CreateEnvironmentBlock` above.
    unsafe {
        let _ = DestroyEnvironmentBlock(env_block);
    }
    if started {
        // SAFETY: handles returned by `CreateProcessW`.
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
    }
    started
}

struct HostPrioReadback {
    prio_class: u32,
    mem_prio: u32,
    mem_ok: bool,
    eco_ctrl: u32,
    eco_state: u32,
    eco_err: u32,
}

fn normalize_process_priority() -> HostPrioReadback {
    // SAFETY: pseudo handle of current process and POD local structs with explicit byte sizes.
    unsafe {
        let h = GetCurrentProcess();
        let _ = SetPriorityClass(h, NORMAL_PRIORITY_CLASS);
        let power = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            h,
            ProcessPowerThrottling,
            (&power as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let mem_in = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_NORMAL,
        };
        let _ = SetProcessInformation(
            h,
            ProcessMemoryPriority,
            (&mem_in as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        );

        let prio_class = GetPriorityClass(h);
        let mut mem_out = MEMORY_PRIORITY_INFORMATION::default();
        let mem_ok = GetProcessInformation(
            h,
            ProcessMemoryPriority,
            (&mut mem_out as *mut MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
        .is_ok();
        let mem_prio = if mem_ok { mem_out.MemoryPriority.0 } else { 0 };

        let mut power_out = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        let (eco_ctrl, eco_state, eco_err) = match GetProcessInformation(
            h,
            ProcessPowerThrottling,
            (&mut power_out as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) {
            Ok(()) => (power_out.ControlMask, power_out.StateMask, 0),
            Err(e) => (0, 0, pipeio::win32(&e)),
        };
        HostPrioReadback { prio_class, mem_prio, mem_ok, eco_ctrl, eco_state, eco_err }
    }
}

const PREFETCH_MAX_BYTES: u64 = 256 * 1024 * 1024;
const PREFETCH_BASE_FILES: [&str; 6] = [
    r"lexicon\lexicon-core.sjlx",
    r"lm\bigram.sjlm",
    r"lm\classes.sjc",
    r"lm\kn.sjkn",
    r"lm\tinylm.sjtl",
    r"lm\colloquial.sjlm",
];

fn prefetch_models(dir: &Path, profile_mode: u8) {
    let data = dir.join("data");
    // TRIGRAM-SLIM-2A (A0a): prefetch only the initial profile's trigram table (2 = forced formal; 0/1 start in chat).
    let active_tri = if profile_mode == 2 { r"lm\trigram.sjt3" } else { r"lm\trigram-chat.sjt3" };
    for rel in PREFETCH_BASE_FILES.into_iter().chain(std::iter::once(active_tri)) {
        let path = data.join(rel);
        let Ok(f) = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&path) else {
            continue;
        };
        let Ok(meta) = f.metadata() else {
            continue;
        };
        let len64 = meta.len();
        if !meta.is_file() || len64 == 0 || len64 > PREFETCH_MAX_BYTES {
            continue;
        }
        let Ok(len) = usize::try_from(len64) else {
            continue;
        };
        let h = HANDLE(f.as_raw_handle());
        // SAFETY: `h` is a live read-only handle owned by `f` for the duration of this block;
        // `view` is unmapped before leaving the block and `map` is closed once.
        unsafe {
            if GetFileType(h) != FILE_TYPE_DISK {
                continue;
            }
            let Ok(map) = CreateFileMappingW(h, None, PAGE_READONLY, (len64 >> 32) as u32, len64 as u32, PCWSTR::null()) else {
                continue;
            };
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, len);
            let _ = CloseHandle(map);
            if view.Value.is_null() {
                continue;
            }
            let entries = [WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: view.Value, NumberOfBytes: len }];
            let _ = PrefetchVirtualMemory(GetCurrentProcess(), &entries, 0);
            let _ = UnmapViewOfFile(view);
        }
    }
}

fn spawn_prefetch_models(dir: PathBuf, profile_mode: u8) {
    let _ = std::thread::Builder::new().name("prefetch".into()).spawn(move || {
        guard::run((), || prefetch_models(&dir, profile_mode));
    });
}

pub fn run(launch: Launch) -> ! {
    guard::install_hook();
    let me = token::process_facts().filter(self_check).unwrap_or_else(|| exit(EXIT_SELF_CHECK));
    // SAFETY: plain call with constant flag.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.unwrap_or_else(|_| exit(EXIT_SETUP));
    if launch == Launch::Logon && !profile_enabled() {
        exit(EXIT_NOT_ENABLED);
    }
    let exe = exe_path().unwrap_or_else(|| exit(EXIT_SETUP));
    let exe_name: Vec<u16> = exe.file_name().unwrap_or_else(|| exit(EXIT_SETUP)).encode_wide().chain([0]).collect();
    // SAFETY: NUL-terminated.
    unsafe { WerAddExcludedApplication(PCWSTR(exe_name.as_ptr()), false) }.unwrap_or_else(|_| exit(EXIT_SETUP));
    timing::init("host");
    let prio = normalize_process_priority();
    let (c1, c2) = timing::pack_host_prio(prio.prio_class, prio.mem_prio, prio.mem_ok, prio.eco_ctrl, prio.eco_state, prio.eco_err);
    timing::record(timing::EV_HOST_PRIO, c1, c2);
    let sid = token::sid_string(&me.user).unwrap_or_else(|| exit(EXIT_SETUP));
    let name = proto::pipe_name(&sid, me.session);
    let dir = exe.parent().map(PathBuf::from).unwrap_or_else(|| exit(EXIT_SETUP));
    let settings_exe: Vec<u16> = dir.join("shanjie-settings.exe").as_os_str().encode_wide().collect();
    if !start_with_settings_exe(&name, INSTANCES, me, settings_exe) {
        exit(EXIT_PIPE);
    }
    // Anti-symlink HKCU read of all settings and validated Update subkey (W1-03, W12 S5).
    let initial = settings_reg::read_initial_settings();
    let initial_update_avail = settings_reg::read_update_avail();
    timing::record(timing::EV_KEY_SCHEME, u64::from(initial.settings.key_scheme), initial.key_scheme_source);
    timing::record(timing::EV_RERANK_SETTING, u64::from(initial.settings.rerank), initial.rerank_source);
    diag::init(initial.settings.diag_log);
    diag::set_startup_priority(prio.prio_class, prio.mem_prio, prio.mem_ok, prio.eco_ctrl, prio.eco_state, prio.eco_err);
    engine::init_data_dir(&dir);
    // OPENCC-PIN-1: dropped right after `install_with_learning` publishes the setting (this function never returns).
    let simplified_pin = engine::preload_simplified(initial.settings.simplified_output);

    // SHUANGPIN-SCHEME-2: the custom Double Pinyin file is read once here, before any lock exists; both loads carry it.
    let shuangpin = engine::load_shuangpin_payload(&initial.settings);
    let t0 = timing::now_us();
    let e = engine::load_with_settings_with_payload(&dir, &initial.settings, &shuangpin).unwrap_or_else(|| exit(EXIT_LOAD));
    let t1 = timing::now_us();
    let e = engine::warmed_with_settings_with_payload(&dir, &initial.settings, e, &shuangpin).unwrap_or_else(|| exit(EXIT_LOAD));
    drop(shuangpin);
    // MEM-MODE-SWITCH-1: the load mode the start-up engine took, for measurements (`asset_mode_sink`).
    engine::set_asset_mode_sink(asset_mode_sink);
    // SAFETY: `e` is live and used by this thread only, not installed yet.
    unsafe { engine::report_asset_mode(e, &initial.settings, "startup") };
    // Acquire the process's sole `ShanjieShared` before installing `e` (held exclusively by the watcher thread).
    // SAFETY: `e` is live and not yet shared with any other thread.
    let shared = unsafe { engine::share(e) };
    // WIN-W4 §1.1 (F9, F12): acquire cross-session `host.lock` and open learning AFTER `WerAddExcludedApplication`
    // and `warmed_with_settings`, BEFORE `install_with_learning`. Any lock contention or open failure keeps
    // the host running in memory-only mode with `learning_unavailable = true`.
    let (_host_lock, learning_dir) = match learn_lock::acquire_default() {
        LockOutcome::Acquired { lock, learning_dir } => {
            // SAFETY: `e` is warmed and not yet exposed to any client thread.
            let opened = unsafe { engine::open_learning_raw(e, &learning_dir) };
            (Some(lock), opened)
        }
        LockOutcome::AlreadyHeld | LockOutcome::Failed => (None, None),
    };
    engine::install_with_learning(e, &initial.settings, learning_dir);
    drop(simplified_pin);
    let _ = engine::set_update_avail(initial_update_avail);
    timing::record(timing::EV_LOAD, t0, t1);
    engine::trim_process_working_set();
    spawn_prefetch_models(dir.clone(), initial.settings.profile_mode);
    crate::update_sched::spawn(dir.clone());
    settings_reg::spawn_watcher(dir, shared, initial.settings, initial_update_avail);
    run_memory_trim_loop();
}

/// How long the loop waits before it asks again after `trim_memory(false)` refused an idle trim, or after a failed wait.
const IDLE_TRIM_RETRY: Duration = Duration::from_secs(30);
const IDLE_TRIM_AFTER_SECS: u64 = 60;
const LOW_MEM_COOLDOWN: Duration = Duration::from_secs(10);
/// LOWMEM-DEFER-1: a low-memory trim waits until the last activity is more than this many whole seconds old (so at least 5 s).
const LOW_MEM_QUIET_SECS: u64 = 5;
/// LOWMEM-DEFER-1: how often an owed low-memory trim is retried. The notification is a persistent signal, so the owed loop
/// sleeps instead of waiting on it (waiting would return at once for as long as memory stays low).
const LOW_MEM_OWED_POLL: Duration = Duration::from_secs(1);

/// Resident memory-trim loop (`SEC-3B-06`): handles Win32 `LowMemoryResourceNotification` (deferred while the user is typing and
/// retried once a second, LOWMEM-DEFER-1) and the idle trim, wrapping each iteration in `guard::run`. It sleeps until the idle trim
/// is due and, once the last activity is trimmed, until the next activity, so an unused host does not wake up. Never unwraps or
/// busy-spins.
fn run_memory_trim_loop() -> ! {
    // SAFETY: Win32 `CreateMemoryResourceNotification` returns an owned kernel handle on success
    // (wrapped in RAII `OwnedHandle`) or an error (clean fallback to periodic sleep loop).
    let low_mem = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }
        .ok()
        .filter(|h| !h.is_invalid())
        .map(learn_lock::OwnedHandle);
    let activity = activity_event();
    if activity.is_some() {
        engine::set_trim_waker(signal_activity);
    }
    // The low-memory notification comes first: `WaitForMultipleObjects` reports the lowest signalled index.
    let handles: Vec<HANDLE> = low_mem.iter().map(|h| h.0).chain(activity).collect();
    let mut last_trimmed_activity: Option<u64> = None;
    // LOWMEM-DEFER-1: `Some(since)` while a low-memory trim is owed (since: the first notification that found the user typing, µs).
    let mut owed: Option<u64> = None;

    loop {
        guard::run((), || {
            if owed.is_some() {
                // Owed even if memory is no longer low: the notification came and the trim has not run yet.
                std::thread::sleep(LOW_MEM_OWED_POLL);
                low_mem_check(&mut owed, &mut last_trimmed_activity);
                return;
            }
            let timeout = idle_trim_timeout(last_trimmed_activity);
            if handles.is_empty() {
                // Without the event `idle_trim_timeout` never asks for an endless wait.
                std::thread::sleep(Duration::from_millis(u64::from(timeout)));
                idle_trim_tick(&mut last_trimmed_activity);
                return;
            }
            // SAFETY: every handle is valid for the loop lifetime: `low_mem` owns the first, a static the activity event.
            match unsafe { WaitForMultipleObjects(&handles, false, timeout) } {
                WAIT_FAILED => std::thread::sleep(IDLE_TRIM_RETRY), // rather than busy-spinning (`SEC-3B-06`)
                WAIT_OBJECT_0 if low_mem.is_some() => low_mem_check(&mut owed, &mut last_trimmed_activity),
                // The trim is due, or an activity ended the endless wait: the tick decides from the clock.
                _ => idle_trim_tick(&mut last_trimmed_activity),
            }
        });
    }
}

/// Auto-reset event that an activity sets while the trim loop is parked (`engine::park_trim_loop`).
static ACTIVITY_EVENT: OnceLock<OwnedHandle> = OnceLock::new();

/// The activity event, created on first use. `None` when Windows refuses: the loop then never waits without a timeout.
fn activity_event() -> Option<HANDLE> {
    if ACTIVITY_EVENT.get().is_none() {
        // SAFETY: plain call: no name, default security, auto-reset, not signalled.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()?;
        // SAFETY: `event` was just created and has no other owner.
        let _ = ACTIVITY_EVENT.set(unsafe { OwnedHandle::from_raw_handle(event.0) });
    }
    ACTIVITY_EVENT.get().map(|e| HANDLE(e.as_raw_handle()))
}

fn signal_activity() {
    if let Some(event) = ACTIVITY_EVENT.get() {
        // SAFETY: the static owns the event for the process lifetime. `SetEvent` does not block.
        let _ = unsafe { SetEvent(HANDLE(event.as_raw_handle())) };
    }
}

/// How long the trim loop may sleep, in milliseconds; `INFINITE` when the last activity is already trimmed and the next one wakes it.
fn idle_trim_timeout(last_trimmed_activity: Option<u64>) -> u32 {
    let seq = engine::activity_seq();
    let trimmed = last_trimmed_activity == Some(seq);
    if trimmed && engine::park_trim_loop(seq) {
        return INFINITE;
    }
    let quiet_secs = engine::now_secs().saturating_sub(engine::last_activity_secs());
    idle_trim_delay(trimmed, quiet_secs).as_millis() as u32
}

/// The timed wait: until the last activity is `IDLE_TRIM_AFTER_SECS` old. Past that the trim was refused (a composition left open,
/// a job in flight) and is asked for again later. `trimmed`: any later activity is trimmed at least a whole period from now.
fn idle_trim_delay(trimmed: bool, quiet_secs: u64) -> Duration {
    if trimmed {
        return Duration::from_secs(IDLE_TRIM_AFTER_SECS);
    }
    match IDLE_TRIM_AFTER_SECS.saturating_sub(quiet_secs) {
        0 => IDLE_TRIM_RETRY,
        left => Duration::from_secs(left),
    }
}

/// LOWMEM-DEFER-1: what one low-memory check did.
#[derive(Debug, PartialEq, Eq)]
enum LowMemStep {
    /// Not trimmed (the user is typing, or `trim_memory(false)` refused): owed since this time, µs.
    Owed(u64),
    /// Trimmed. `Some(since)` when it had been owed since `since` (event 85), `None` when it ran at the first notification.
    Trimmed(Option<u64>),
}

/// LOWMEM-DEFER-1: the low-memory trim runs only after more than `LOW_MEM_QUIET_SECS` whole seconds without activity, and only if
/// `try_trim` (`trim_memory(false)`: not composing, no parked engine, rerank and prediction quiet) agrees; otherwise it stays owed
/// from the first time it was refused. `quiet_secs` is the whole-second gap since the last activity.
fn low_mem_step(owed: Option<u64>, now_us: u64, quiet_secs: u64, try_trim: impl FnOnce() -> bool) -> LowMemStep {
    if quiet_secs > LOW_MEM_QUIET_SECS && try_trim() {
        LowMemStep::Trimmed(owed)
    } else {
        LowMemStep::Owed(owed.unwrap_or(now_us))
    }
}

/// One low-memory check (a notification, or a retry while owed). A trim that ran empties the working set, records 85 (if it had
/// been owed) and then 84, both keyed on the same `t0`, and cools down. The activity sequence number is read before the trim:
/// activity after it rebuilds caches and keeps its own idle trim; an activity between this read and the trim only costs a redundant
/// one. Recorded by sequence number, not seconds: an activity in the same second as the trim stays untrimmed.
fn low_mem_check(owed: &mut Option<u64>, last_trimmed_activity: &mut Option<u64>) {
    let covered = engine::activity_seq();
    let quiet_secs = engine::now_secs().saturating_sub(engine::last_activity_secs());
    let t0 = timing::now_us();
    match low_mem_step(*owed, t0, quiet_secs, || engine::trim_memory(false)) {
        LowMemStep::Owed(since) => *owed = Some(since),
        LowMemStep::Trimmed(deferred) => {
            engine::trim_process_working_set();
            if let Some(since) = deferred {
                timing::record(timing::EV_TRIM_LOW_MEM_DEFERRED, since, t0);
            }
            timing::record(timing::EV_TRIM_LOW_MEM, t0, timing::now_us());
            *last_trimmed_activity = Some(covered);
            *owed = None;
            std::thread::sleep(LOW_MEM_COOLDOWN);
        }
    }
}

/// One idle-trim check: trims once per activity after `IDLE_TRIM_AFTER_SECS` of quiet. The sequence number is read before
/// the stamp, so an activity between the two reads makes the stamp new and this check skips (`SEC-3B-06`).
fn idle_trim_tick(last_trimmed_activity: &mut Option<u64>) {
    let seq = engine::activity_seq();
    let last = engine::last_activity_secs();
    let t0 = timing::now_us();
    if engine::now_secs().saturating_sub(last) >= IDLE_TRIM_AFTER_SECS
        && *last_trimmed_activity != Some(seq)
        && engine::trim_memory(false)
    {
        engine::trim_process_working_set();
        timing::record(timing::EV_TRIM_IDLE, t0, timing::now_us());
        *last_trimmed_activity = Some(seq);
    }
}

struct ServerCtx {
    me: Facts,
    /// Host install directory (`<host_dir>`), used strictly to locate sibling `shanjie-settings.exe` (WIN-W12 S1).
    host_dir: PathBuf,
    /// Full Win32 UTF-16 path (no NUL) of `<install_dir>\shanjie-settings.exe` authorized for `T_GET_DIAG`.
    settings_exe: Vec<u16>,
}

/// Starts `n` pipe instances using `<this_exe_dir>\shanjie-settings.exe` as the authorized diag client path.
#[cfg_attr(not(test), allow(dead_code))]
pub fn start(name: &str, n: u32, me: Facts) -> bool {
    let settings_exe = exe_path()
        .and_then(|p| p.parent().map(|d| d.join("shanjie-settings.exe").as_os_str().encode_wide().collect()))
        .unwrap_or_default();
    start_with_settings_exe(name, n, me, settings_exe)
}

/// Starts `n` pipe instances with an explicit expected `shanjie-settings.exe` UTF-16 path.
pub fn start_with_settings_exe(name: &str, n: u32, me: Facts, settings_exe: Vec<u16>) -> bool {
    let host_dir = PathBuf::from(std::ffi::OsString::from_wide(&settings_exe))
        .parent()
        .map(PathBuf::from)
        .or_else(|| exe_path().and_then(|p| p.parent().map(PathBuf::from)))
        .unwrap_or_default();
    let ctx: &'static ServerCtx = Box::leak(Box::new(ServerCtx { me, host_dir, settings_exe }));
    let Some(sid) = token::sid_string(&ctx.me.user) else { return false };
    let sddl: Vec<u16> = sddl(&sid).encode_utf16().chain([0]).collect();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: NUL-terminated; the descriptor is LocalAlloc memory, freed below.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.is_err() {
        return false;
    }
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let mut pipes = Vec::with_capacity(n as usize);
    for i in 0..n {
        let first = if i == 0 { FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 };
        let open = FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0 | first);
        // SAFETY: NUL-terminated name, live security attributes.
        let h = unsafe { CreateNamedPipeW(PCWSTR(name.as_ptr()), open, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, n, BUFFER, BUFFER, 0, Some(&sa)) };
        match (h != INVALID_HANDLE_VALUE).then(|| Pipe::new(h)).flatten() {
            Some(p) => pipes.push(p),
            None => break,
        }
    }
    // SAFETY: allocated by the conversion above, freed once.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if pipes.len() != n as usize {
        return false;
    }
    pipes.into_iter().all(|p| std::thread::Builder::new().spawn(move || instance(p, ctx)).is_ok())
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
static LIVE: AtomicU32 = AtomicU32::new(0);
static PEAK: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
pub fn live() -> u32 {
    LIVE.load(Ordering::Acquire)
}

fn instance(p: Pipe, ctx: &'static ServerCtx) {
    loop {
        if accept(&p) {
            let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
            let live = LIVE.fetch_add(1, Ordering::AcqRel) + 1;
            if live > PEAK.fetch_max(live, Ordering::AcqRel) {
                timing::record(timing::EV_HOST_PEAK, u64::from(live), u64::from(live));
            }
            guard::run((), || serve(&p, conn, ctx));
            engine::drop_connection(conn);
            LIVE.fetch_sub(1, Ordering::AcqRel);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the instance's own handle.
        unsafe {
            let _ = DisconnectNamedPipe(p.handle());
        }
    }
}

fn accept(p: &Pipe) -> bool {
    let mut ov = OVERLAPPED { hEvent: p.event(), ..Default::default() };
    // SAFETY: `ov` stays alive until the connect completes.
    unsafe {
        let _ = ResetEvent(p.event());
        match ConnectNamedPipe(p.handle(), Some(&mut ov)) {
            Ok(()) => true,
            Err(e) => match pipeio::win32(&e) {
                c if c == ERROR_PIPE_CONNECTED.0 => true,
                c if c == ERROR_IO_PENDING.0 => {
                    let _ = WaitForSingleObject(p.event(), INFINITE);
                    let mut n = 0u32;
                    GetOverlappedResult(p.handle(), &ov, &mut n, false).is_ok()
                }
                _ => false,
            },
        }
    }
}

fn send(p: &Pipe, seq: u64, m: &ServerMsg) -> bool {
    proto::encode_server(seq, m).is_some_and(|f| p.write_all(&f, soon(WRITE)).is_ok())
}

fn last_word(p: &Pipe, seq: u64, m: &ServerMsg) {
    if send(p, seq, m) {
        let mut b = [0u8; 1];
        let _ = p.read_exact(&mut b, soon(LINGER));
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    AppContainer(Vec<u8>),
    Pid(u32),
}

static PER: Mutex<BTreeMap<Who, u32>> = Mutex::new(BTreeMap::new());

struct Slot(Who);

impl Slot {
    fn take(who: Who) -> Option<Slot> {
        let mut m = PER.lock().unwrap_or_else(PoisonError::into_inner);
        let n = m.entry(who.clone()).or_insert(0);
        if *n >= PER_CLIENT {
            return None;
        }
        *n += 1;
        Some(Slot(who))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = PER.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = m.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

/// Verified client token facts and OS-verified PID, kept on the connection (WIN-W1 §1.3, W1-02; WIN-W12 S3).
struct Client {
    who: Who,
    app_container: bool,
    restricted: bool,
    integrity: u32,
    elevated: bool,
    /// Non-zero PID from `GetNamedPipeClientProcessId`; `None` on failure or 0 (never falls back to 0).
    pid: Option<u32>,
    /// Per-boot hashed OS-verified exe identity ONLY when `may_toggle_app_chat` passed and exe is non-blocked (WIN-W12 S3 / W5 F8).
    /// `None` for AppContainer, Low, Restricted, Elevated, password managers, `shanjie-settings.exe`, `shanjie-host.exe`, or unresolved PID.
    verified_app_chat: Option<AppIdentity>,
}

fn check_client(p: &Pipe, me: &Facts) -> Option<Client> {
    let mut t = HANDLE::default();
    // SAFETY: impersonation lasts only for the token query; token is closed below; failed revert exits process.
    let facts = unsafe {
        let f = if ImpersonateNamedPipeClient(p.handle()).is_ok() && OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t).is_ok() {
            let f = token::facts(t);
            let _ = CloseHandle(t);
            f
        } else {
            None
        };
        if RevertToSelf().is_err() {
            exit(EXIT_REVERT);
        }
        f
    }?;
    if facts.user != me.user || facts.session != me.session {
        return None;
    }
    let mut raw_pid = 0u32;
    // SAFETY: valid out pointer; failure or 0 yields `None`.
    let pid = unsafe { GetNamedPipeClientProcessId(p.handle(), &mut raw_pid) }.ok().and_then(|()| (raw_pid != 0).then_some(raw_pid));
    let who = match &facts.app_container {
        Some(sid) => Who::AppContainer(sid.clone()),
        None => Who::Pid(pid.unwrap_or(0)),
    };
    let app_container = facts.app_container.is_some();
    let verified_app_chat = if startup::may_toggle_app_chat(app_container, facts.restricted, facts.elevated, facts.integrity) {
        query_pid_exe_basename(pid)
            .as_deref()
            .filter(|exe| !startup::is_app_chat_blocked(exe))
            .map(AppIdentity::from_name)
    } else {
        None
    };
    Some(Client {
        who,
        app_container,
        restricted: facts.restricted,
        integrity: facts.integrity,
        elevated: facts.elevated,
        pid,
        verified_app_chat,
    })
}

/// Returns global `ClientConfig` with this connection's OS-verified `app_chat_state` overlaid from `CONFIG_CACHE` (never locks `SHARED`; WIN-W12 §1.3, S3).
fn client_config_for(client: &Client) -> proto::ClientConfig {
    engine::client_config_for(client.verified_app_chat)
}

/// Handles an authorized `ClientMsg::MenuAction` (WIN-W12 S1, S3, S4, S5, S7, S8).
/// Connection threads NEVER touch `SharedHandle`; all HKCU writes are serialized and rate-limited (`>= 150 ms`),
/// and UI launches are globally rate-limited (`>= 2 s`).
fn handle_menu_action(client: &Client, sctx: &ServerCtx, action: MenuAction) {
    let live_cfg = engine::client_config();
    let may_toggle_chat = startup::may_toggle_app_chat(client.app_container, client.restricted, client.elevated, client.integrity);
    if !startup::menu_action_precondition_ok(
        action,
        &live_cfg,
        may_toggle_chat,
        cfg!(feature = "release-ids"),
        cfg!(feature = "timing"),
        proto::APP_VERSION.tuple(),
    ) {
        return;
    }

    match action {
        MenuAction::OpenSettings | MenuAction::OpenClearLearning | MenuAction::OpenUpdatePage => {
            {
                let mut last = MENU_LAUNCH_LAST.lock().unwrap_or_else(PoisonError::into_inner);
                if !startup::rate_limit_allow(&mut last, Instant::now(), MENU_LAUNCH_MIN_GAP) {
                    return;
                }
            }
            let arg = match action {
                MenuAction::OpenSettings => None,
                MenuAction::OpenClearLearning => Some("--clear-learning"),
                MenuAction::OpenUpdatePage => Some("--open-update"),
                _ => return,
            };
            let _ = spawn_settings_child(&sctx.host_dir, arg);
        }
        MenuAction::SetLayoutStandard
        | MenuAction::SetLayoutEten
        | MenuAction::SetLayoutFlypy
        | MenuAction::SetLayoutPinyin
        | MenuAction::ToggleSimplifiedOutput
        | MenuAction::ToggleDemoteSensitive
        | MenuAction::TogglePrediction
        | MenuAction::ToggleAbbreviation
        | MenuAction::ToggleEnglish
        | MenuAction::ToggleRerank
        | MenuAction::ToggleThisAppChat => {
            // Single mutex serializes ALL HKCU toggle writes and enforces >= 150 ms global monotonic rate limit (S7).
            let mut last = MENU_WRITE_LAST.lock().unwrap_or_else(PoisonError::into_inner);
            if !startup::rate_limit_allow(&mut last, Instant::now(), MENU_WRITE_MIN_GAP) {
                return;
            }
            // Re-read authoritative `live_cfg` inside the write mutex so back-to-back toggles never race.
            let cfg = engine::client_config();
            if !startup::menu_action_precondition_ok(
                action,
                &cfg,
                may_toggle_chat,
                cfg!(feature = "release-ids"),
                cfg!(feature = "timing"),
                proto::APP_VERSION.tuple(),
            ) {
                return;
            }
            match action {
                MenuAction::SetLayoutStandard => {
                    // Layout rebuild is performed exclusively by the single `settings_reg` watcher thread (S7).
                    let _ = settings_reg::write_dword(settings::VAL_LAYOUT, 0);
                }
                MenuAction::SetLayoutEten => {
                    let _ = settings_reg::write_dword(settings::VAL_LAYOUT, 1);
                }
                MenuAction::SetLayoutFlypy => {
                    let _ = settings_reg::write_dword(settings::VAL_LAYOUT, 2);
                }
                MenuAction::SetLayoutPinyin => {
                    let _ = settings_reg::write_dword(settings::VAL_LAYOUT, 3);
                }
                MenuAction::ToggleSimplifiedOutput => {
                    let next = !cfg.simplified_output;
                    if settings_reg::write_dword(settings::VAL_SIMPLIFIED_OUTPUT, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.simplified_output = next);
                    }
                }
                MenuAction::ToggleDemoteSensitive => {
                    let next = !cfg.demote_sensitive;
                    if settings_reg::write_dword(settings::VAL_DEMOTE_SENSITIVE, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.demote_sensitive = next);
                    }
                }
                MenuAction::TogglePrediction => {
                    let next = !cfg.prediction;
                    if settings_reg::write_dword(settings::VAL_PREDICTION, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.prediction = next);
                    }
                }
                MenuAction::ToggleAbbreviation => {
                    let next = !cfg.abbreviation;
                    if settings_reg::write_dword(settings::VAL_ABBREVIATION, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.abbreviation = next);
                    }
                }
                MenuAction::ToggleEnglish => {
                    let next = !cfg.english;
                    if settings_reg::write_dword(settings::VAL_ENGLISH, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.english = next);
                    }
                }
                MenuAction::ToggleRerank => {
                    let next = !cfg.rerank;
                    if settings_reg::write_dword(settings::VAL_RERANK, u32::from(next)).is_ok() {
                        engine::update_in_place_field(|s| s.rerank = next);
                    }
                }
                MenuAction::ToggleThisAppChat => {
                    // S3: OS-verified client PID image basename ONLY; NEVER fall back to `Hello.app_id`.
                    let Some(exe) = query_pid_exe_basename(client.pid) else {
                        return;
                    };
                    if startup::is_app_chat_blocked(&exe) {
                        return;
                    }
                    if let Ok(Some(updated_map)) = settings_reg::toggle_app_profile(&exe) {
                        engine::update_app_profiles(updated_map);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Per-connection cap on tracked `ctx` full-width entries (`WIN-S1-FW-CAPSHIFT-1`, SEC-03).
const FULL_WIDTH_MAX: usize = 4096;

/// Zeroes a temporary UTF-16 buffer on every exit path (R2 / `[F8]`).
struct ZeroU16Buf(Vec<u16>);

impl Drop for ZeroU16Buf {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

/// Clears per-connection `full_width` when `out_gen` advances past `fw_cfg_gen`, and returns
/// whether the live configuration allows full-width (`key_scheme ∈ {1, 2} && layout <= 1`).
fn sync_full_width_gen(full_width: &mut HashSet<u64>, fw_cfg_gen: &mut u64, out_gen: u64) -> bool {
    if out_gen != 0 && out_gen != *fw_cfg_gen {
        full_width.clear();
        *fw_cfg_gen = out_gen;
    }
    engine::full_width_allowed()
}

/// Stamps authoritative `Out.full_width` for `ctx` on any `Out`-bearing reply (`SEC-06`).
fn stamp_out_full_width(full_width: &mut HashSet<u64>, fw_cfg_gen: &mut u64, ctx: u64, out: &mut proto::Out) {
    let allowed = sync_full_width_gen(full_width, fw_cfg_gen, out.config_gen);
    if !allowed {
        full_width.remove(&ctx);
    }
    out.full_width = allowed && full_width.contains(&ctx);
}

/// Updates per-connection `full_width` after `engine::key_with_full_width` returns `(ans, fw)`
/// and returns the authoritative post-key full-width flag for `ctx`.
#[allow(clippy::too_many_arguments)]
fn apply_post_key_full_width(
    full_width: &mut HashSet<u64>,
    fw_cfg_gen: &mut u64,
    ctx: u64,
    fw_in: bool,
    fw: bool,
    layout_ok: bool,
    out_config_gen: Option<u64>,
    post_layout_ok: impl FnOnce() -> bool,
) -> bool {
    let mut post_fw_ok = layout_ok;
    let mut post_fw = fw;
    if let Some(out_gen) = out_config_gen {
        if out_gen != 0 && out_gen != *fw_cfg_gen {
            full_width.clear();
            *fw_cfg_gen = out_gen;
            post_fw_ok = post_layout_ok();
            post_fw = fw != fw_in;
        }
    }
    if post_fw_ok && post_fw {
        if full_width.len() >= FULL_WIDTH_MAX && !full_width.contains(&ctx) {
            full_width.clear();
        }
        full_width.insert(ctx);
        true
    } else {
        full_width.remove(&ctx);
        false
    }
}

fn serve(p: &Pipe, conn: u64, sctx: &ServerCtx) {
    let Ok(first) = p.read_frame(soon(HELLO)) else { return };
    let mut session = HostSession::default();
    let (seq, app_id) = match session.accept(&first) {
        Accept::Msg(seq, ClientMsg::Hello { app_id, .. }) => (seq, app_id),
        Accept::VersionMismatch(seq) => return last_word(p, seq, &ServerMsg::Refuse { reason: proto::REFUSE_PROTO }),
        _ => return,
    };
    // F8: hash `Hello.app_id` immediately using per-boot random key and discard plaintext before storing connection state.
    let identity = AppIdentity::from_hello_app_id(&app_id);
    drop(app_id);
    let Some(client) = check_client(p, &sctx.me) else { return last_word(p, seq, &ServerMsg::Refuse { reason: proto::REFUSE_CLIENT }) };
    if !engine::ready() {
        return last_word(p, seq, &ServerMsg::NotReady);
    }
    let Some(_slot) = Slot::take(client.who.clone()) else { return last_word(p, seq, &ServerMsg::Refuse { reason: proto::REFUSE_LIMIT }) };
    if client.app_container {
        timing::record(timing::EV_HOST_APPCONTAINER, 1, 1);
    }
    let policy = ClientPolicy {
        allow_left_context: profile::token_allows_left_context(client.elevated, client.integrity, client.app_container, client.restricted),
        is_app_container: client.app_container,
        identity,
    };
    // W1-02: host derives sanitized process basename strictly from verified `client.pid`, never `Hello.app_id`.
    // Skip recording `shanjie-settings.exe` itself so opening/focusing/polling settings never fabricates diag entries.
    if !pid_image_matches(client.pid, &sctx.settings_exe) {
        diag::record_app_switch(&diag::process_basename(client.pid));
    }
    if !send(p, seq, &ServerMsg::Welcome { build_hash: proto::BUILD_HASH, config: client_config_for(&client) }) {
        return;
    }
    // F2/F3/F6/F7: derive per-connection base learning read/write authority strictly from verified client token;
    // `ClientMsg::Key.allow_learning`, `Pick.allow_learning`, `SetAscii.allow_learning` (and `g.ctx_allow_learning` for `Pick`/`Page`)
    // may only narrow write authority, never widen it.
    let may_learn_write = startup::may_learn_write(client.app_container, client.restricted, client.elevated, client.integrity);
    let may_learn_read = startup::may_learn_read(client.app_container, client.restricted, client.integrity);
    let mut full_width: HashSet<u64> = HashSet::new();
    let mut fw_cfg_gen: u64 = engine::config_gen();
    loop {
        let Ok(f) = p.read_frame(None) else { return };
        let t0 = timing::now_us();
        match session.accept(&f) {
            Accept::Msg(seq, ClientMsg::Key { ctx, key, allow_learning, mut left_context }) => {
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let sanitized = proto::Key { modifiers: startup::sanitize_modifiers(key.modifiers), ..key };
                let cur_gen = engine::config_gen();
                if cur_gen != fw_cfg_gen {
                    full_width.clear();
                    fw_cfg_gen = cur_gen;
                }
                let fw_ok = engine::full_width_allowed();
                let fw_in = fw_ok && full_width.contains(&ctx);
                let (ans, fw_out) = engine::key_with_full_width(Owner { conn, ctx }, sanitized, policy, &left_context, auth, fw_in);
                let m = match ans {
                    Answer::Out(mut o) => {
                        let eff = apply_post_key_full_width(
                            &mut full_width,
                            &mut fw_cfg_gen,
                            ctx,
                            fw_in,
                            fw_out,
                            fw_ok,
                            Some(o.config_gen),
                            engine::full_width_allowed,
                        );
                        o.full_width = eff;
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                left_context.fill(0);
                std::hint::black_box(&left_context);
                drop(left_context);
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::Poll { ctx, snap }) => {
                let mut polled = engine::poll(Owner { conn, ctx }, snap);
                if let proto::PollResult::Snapshot { ref mut out, .. } = polled.what {
                    stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, out);
                }
                if !send(p, seq, &ServerMsg::Polled(polled)) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::GetConfig) => {
                if !send(p, seq, &ServerMsg::Config(client_config_for(&client))) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::Pick { ctx, index, allow_learning }) => {
                // PROTO 10: the client's flag only narrows the token's gate (the text service sends `true`).
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let m = match engine::pick_with_auth(Owner { conn, ctx }, index, auth) {
                    Answer::Out(mut o) => {
                        stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, &mut o);
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::Page { ctx, delta }) => {
                let auth = LearnAuth { write: may_learn_write, read: may_learn_read };
                let m = match engine::page_with_auth(Owner { conn, ctx }, delta, auth) {
                    Answer::Out(mut o) => {
                        stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, &mut o);
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::SetAscii { ctx, on, allow_learning }) => {
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let m = match engine::set_ascii_with_auth(Owner { conn, ctx }, on, auth) {
                    Answer::Out(mut o) => {
                        if !o.core_error && !o.took_over {
                            diag::record_ascii(if on { "ascii_on" } else { "ascii_off" });
                        }
                        stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, &mut o);
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::SetFullWidth { ctx, on }) => {
                // SEC-03: per-context volatile input state; zero learning/disk/diag writes; allowed for all authenticated clients.
                let m = match engine::set_full_width(Owner { conn, ctx }, on) {
                    Answer::Out(mut o) => {
                        let allowed = sync_full_width_gen(&mut full_width, &mut fw_cfg_gen, o.config_gen);
                        let eff = allowed && !o.core_error && o.full_width;
                        if eff {
                            if full_width.len() >= FULL_WIDTH_MAX && !full_width.contains(&ctx) {
                                full_width.clear();
                            }
                            full_width.insert(ctx);
                        } else {
                            full_width.remove(&ctx);
                        }
                        o.full_width = eff;
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::InsertSymbol { ctx, symbol_utf16, allow_learning }) => {
                // WIN-PUNCT-KEYPAD-1 (`[F2]`, `[F8]`): narrow learning write by token gate, stamp Out.full_width,
                // and zero `symbol_utf16` on every exit path via `ZeroU16Buf`.
                let symbol_utf16 = ZeroU16Buf(symbol_utf16);
                let auth = LearnAuth { write: may_learn_write && allow_learning, read: may_learn_read };
                let m = match engine::insert_symbol_with_auth(Owner { conn, ctx }, &symbol_utf16.0, auth) {
                    Answer::Out(mut o) => {
                        stamp_out_full_width(&mut full_width, &mut fw_cfg_gen, ctx, &mut o);
                        ServerMsg::Out(o)
                    }
                    Answer::Busy => ServerMsg::Busy,
                    Answer::NotReady => ServerMsg::NotReady,
                };
                drop(symbol_utf16);
                timing::record(timing::EV_KEY, t0, timing::now_us());
                if !send(p, seq, &m) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::GetDiag) => {
                // W1-02: strictly medium, non-AC, non-restricted, non-elevated, verified PID == `<install_dir>\shanjie-settings.exe`.
                let image_ok = pid_image_matches(client.pid, &sctx.settings_exe);
                if !startup::may_get_diag(client.app_container, client.restricted, client.elevated, client.integrity, image_ok) {
                    return;
                }
                let (clear_gen, empty, text) = diag::export();
                if !send(p, seq, &ServerMsg::Diag { clear_gen, empty, text }) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::ClearLearning) => {
                // Self-contained authorization gate (WIN-W1 §1.2, WIN-W4 §1.2, F3):
                // only !app_container && !restricted && integrity >= MEDIUM_RID.
                if !startup::may_clear_learning(client.app_container, client.restricted, client.integrity) {
                    return;
                }
                let ok = engine::clear_learning();
                if !send(p, seq, &ServerMsg::Cleared { ok }) {
                    return;
                }
            }
            Accept::Msg(seq, ClientMsg::MenuAction { action }) => {
                // WIN-W12 S2: unauthorized clients silently disconnect with zero reply and zero side effect.
                if !startup::may_menu_action(client.app_container, client.restricted, client.integrity) {
                    return;
                }
                let Some(act) = MenuAction::from_u8(action) else {
                    return;
                };
                handle_menu_action(&client, sctx, act);
                if !send(p, seq, &ServerMsg::Config(client_config_for(&client))) {
                    return;
                }
            }
            Accept::Msg(_, ClientMsg::Release { ctx }) => engine::release(Owner { conn, ctx }),
            Accept::Msg(_, ClientMsg::Reset { .. }) => {
                full_width.clear();
                engine::drop_connection(conn);
            }
            _ => return,
        }
    }
}

/// MEM-MODE-SWITCH-1 (docs/spec/windows-tip.md §5.8): appends one `ASSET-MODE` line to
/// `%LOCALAPPDATA%\<IDS.timing_dir>\timing\asset-mode-<pid>.txt`, only when that folder exists (a measurement driver makes it, as for the
/// timing files; the host never creates it, so a user's machine gets no file). ASCII and numbers only (R2); any failure is skipped.
fn asset_mode_sink(line: &str) {
    use std::io::Write;
    let Some(base) = crate::learn_lock::local_app_data() else { return };
    let dir = base.join(shanjie_win_proto::ids::IDS.timing_dir).join("timing");
    if !dir.is_dir() {
        return;
    }
    let path = dir.join(format!("asset-mode-{}.txt", std::process::id()));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod idle_trim_tests {
    use super::{activity_event, idle_trim_delay, signal_activity, IDLE_TRIM_RETRY};
    use std::time::Duration;
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};

    #[test]
    fn an_activity_ends_an_endless_wait_once() {
        let handles = [activity_event().expect("CreateEventW")];
        // SAFETY: the event lives for the whole process.
        let wait = |ms| unsafe { WaitForMultipleObjects(&handles, false, ms) };
        assert_eq!(wait(0), WAIT_TIMEOUT);
        let waker = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            signal_activity();
        });
        assert_eq!(wait(INFINITE), WAIT_OBJECT_0);
        assert_eq!(wait(0), WAIT_TIMEOUT, "the event resets itself");
        waker.join().unwrap();
    }

    #[test]
    fn the_loop_sleeps_until_the_trim_is_due() {
        assert_eq!(idle_trim_delay(false, 0), Duration::from_secs(60));
        assert_eq!(idle_trim_delay(false, 59), Duration::from_secs(1));
        // Due and still not trimmed: it was refused, so ask again later instead of spinning.
        assert_eq!(idle_trim_delay(false, 60), IDLE_TRIM_RETRY);
        assert_eq!(idle_trim_delay(false, 4_000), IDLE_TRIM_RETRY);
        // Trimmed but not parked (no event, or an activity just arrived).
        assert_eq!(idle_trim_delay(true, 4_000), Duration::from_secs(60));
    }
}

#[cfg(test)]
mod low_mem_tests {
    use super::{low_mem_step, LowMemStep};
    use std::cell::Cell;

    /// A `try_trim` that answers `ok` and counts its calls.
    fn trim(calls: &Cell<u32>, ok: bool) -> impl FnOnce() -> bool + '_ {
        move || {
            calls.set(calls.get() + 1);
            ok
        }
    }

    #[test]
    fn a_low_memory_trim_waits_while_the_user_is_typing() {
        let calls = Cell::new(0);
        // (a) 2 s since the last key: owed from now, the trim is not even tried.
        assert_eq!(low_mem_step(None, 100, 2, trim(&calls, true)), LowMemStep::Owed(100));
        // (a2) exactly 5 whole seconds is not quiet yet (the threshold is "more than 5").
        assert_eq!(low_mem_step(None, 100, 5, trim(&calls, true)), LowMemStep::Owed(100));
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn a_refused_trim_stays_owed_from_its_first_time() {
        let calls = Cell::new(0);
        // (b) quiet, but `trim_memory(false)` refuses (composing, parked engine, rerank or prediction busy).
        assert_eq!(low_mem_step(None, 100, 6, trim(&calls, false)), LowMemStep::Owed(100));
        assert_eq!(low_mem_step(Some(100), 200, 6, trim(&calls, false)), LowMemStep::Owed(100));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_quiet_notification_trims_at_once_without_event_85() {
        let calls = Cell::new(0);
        // (c), (e) quiet and allowed: trimmed, never owed, so only 84 is written.
        assert_eq!(low_mem_step(None, 100, 6, trim(&calls, true)), LowMemStep::Trimmed(None));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn an_owed_trim_runs_once_when_quiet_and_reports_when_it_was_first_owed() {
        // (d) the notification comes 1 s after a key, then one retry a second: the trim runs once, at the first quiet check, and
        // 85 starts at the first notification.
        let calls = Cell::new(0);
        let mut owed = None;
        let mut trimmed = Vec::new();
        for (i, quiet) in (1..=8u64).enumerate() {
            let now = 1_000 + i as u64 * 1_000_000;
            match low_mem_step(owed, now, quiet, trim(&calls, true)) {
                LowMemStep::Owed(since) => owed = Some(since),
                LowMemStep::Trimmed(since) => {
                    trimmed.push((quiet, since));
                    owed = None;
                    break;
                }
            }
        }
        assert_eq!(trimmed, vec![(6, Some(1_000))]);
        assert_eq!(calls.get(), 1);
        assert_eq!(owed, None);
    }
}
