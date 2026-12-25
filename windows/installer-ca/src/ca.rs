//! The five exports and their Windows calls (`AskKeep`, `KillHost`, `InstallTipLayout`, `DeleteSettings`, `DeleteMemory`).
//! Every export runs inside `guarded`: a silent panic hook installed on first entry (not in `DllMain`,
//! which this DLL does not define), `catch_unwind`, and the export's own failure value. Nothing here prints;
//! what each action did goes to the MSI log (`log`), in fixed ASCII words and numbers (never paths, usernames, or SIDs).
//!
//! Imports: strictly the 6-DLL allowlist `msi, kernel32, user32, advapi32, imm32, ntdll` (scripts/windows/check-msi.ps1).
//! No `shell32.dll`, no `ole32.dll`, no `comctl32.dll`, no static/delay-load `input.dll`, and no `HRESULT::ok()`/`?` on an
//! `HRESULT` (which asks `oleaut32.dll` for `IErrorInfo`). `SetDefaultDllDirectories` is never called (it would affect the CA
//! host process); `InstallTipLayout` dynamically loads System32 `input.dll` via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)`.
use crate::{
    answer, build_ask_keep_template, expand_profile_image_path, is_host_path, memory_timing_dir, parse_pid, release_tip_layout_string, same_path, settings_layers, token, Answer, CANCEL_BUTTON,
    ID_KEEP_MEMORY, ID_KEEP_SETTINGS, MEMORY_FILES, UNINSTALL_BUTTON,
};
use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Once;
use windows::core::{s, w, BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{NtOpenFile, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
use windows::Wdk::System::Registry::NtDeleteKey;
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, LocalFree, ERROR_INSTALL_USEREXIT, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, ERROR_NO_MORE_ITEMS,
    ERROR_NO_TOKEN, ERROR_SUCCESS, HANDLE, HINSTANCE, HLOCAL, HMODULE, HWND, LPARAM, NTSTATUS, OBJ_CASE_INSENSITIVE, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, UNICODE_STRING,
    WIN32_ERROR, WPARAM,
};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle, GetFileType, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE as FILE_DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, READ_CONTROL, SYNCHRONIZE,
};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    ActivateActCtx, CreateActCtxW, DeactivateActCtx, MsiCloseHandle, MsiCreateRecord, MsiGetPropertyW, MsiProcessMessage, MsiRecordSetStringW, MsiSetPropertyW, ReleaseActCtx, ACTCTXW,
    INSTALLMESSAGE_INFO, MSIHANDLE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenCurrentUser, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_READ, REG_OPTION_OPEN_LINK,
    REG_SAM_FLAGS, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::StationsAndDesktops::{GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenProcess, OpenThreadToken, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::System::WindowsProgramming::{ACTCTX_FLAG_HMODULE_VALID, ACTCTX_FLAG_RESOURCE_NAME_VALID};
use windows::Win32::UI::Controls::{CheckDlgButton, IsDlgButtonChecked, BST_CHECKED};
use windows::Win32::UI::Input::Ime::{ImmAssociateContextEx, HIMC, IACE_CHILDREN};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DialogBoxIndirectParamW, EndDialog, GetForegroundWindow, GetWindowThreadProcessId, KillTimer, SendMessageTimeoutW, SetForegroundWindow, SetTimer, SetWindowPos, BN_CLICKED,
    DLGTEMPLATE, HWND_TOPMOST, SMTO_ABORTIFHUNG, SMTO_BLOCK, SWP_NOMOVE, SWP_NOSIZE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_INITDIALOG, WM_NULL, WM_TIMER, WSF_VISIBLE,
};

/// The manifest resource build.rs embeds (ISOLATIONAWARE_MANIFEST_RESOURCE_ID).
const MANIFEST_RESOURCE: usize = 2;
/// DELETE (winnt.h): the right `NtDeleteKey` needs on the handle.
const DELETE: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0001_0000);
/// How deep `delete_key` goes below `Software\Shanjie` (the program writes one level; a deeper tree is left as it is).
const MAX_DEPTH: usize = 32;
/// How many subkeys one level may have before `delete_key` gives up (it never loops for ever on a key that keeps a child).
const MAX_CHILDREN: u32 = 4096;
/// The longest property value read (`KillHost`'s CustomActionData is one path).
const MAX_PROPERTY: usize = 32768;
/// One-shot timer ID in `AskKeep`'s native dialog for bringing the visible window to the foreground.
const ASK_FRONT_TIMER: usize = 1;
const ASK_FRONT_DELAY_MS: u32 = 150;
/// How long the foreground window has to answer WM_NULL before the attach.
const FRONT_PROBE_MS: u32 = 500;

fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::panic::set_hook(Box::new(|_| {})));
}

/// Runs `f`; a panic is logged as one word and gives `fail`.
fn guarded(h: MSIHANDLE, name: &str, fail: u32, f: impl FnOnce(MSIHANDLE) -> u32) -> u32 {
    install_hook();
    match catch_unwind(AssertUnwindSafe(|| f(h))) {
        Ok(v) => v,
        Err(_) => {
            let _ = catch_unwind(AssertUnwindSafe(|| log(h, &format!("{name}: panic"))));
            fail
        }
    }
}

/// One INFO line in the MSI log. The text has no `[` or `{` (record formatting), and never paths or usernames.
fn log(h: MSIHANDLE, text: &str) {
    let wide: Vec<u16> = format!("shanjie-ca {text}").encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the calls; the record is closed here.
    unsafe {
        let rec = MsiCreateRecord(1);
        if rec.is_invalid() {
            return;
        }
        if MsiRecordSetStringW(rec, 0, PCWSTR(wide.as_ptr())) == ERROR_SUCCESS.0 {
            let _ = MsiProcessMessage(h, INSTALLMESSAGE_INFO, rec);
        }
        let _ = MsiCloseHandle(rec);
    }
}

/// A property's value without the NUL; `None` if it cannot be read.
fn property(h: MSIHANDLE, name: PCWSTR) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 1024];
    for _ in 0..2 {
        let mut n = buf.len() as u32;
        // SAFETY: `buf` holds `n` units; on ERROR_MORE_DATA `n` is the length needed without the NUL.
        let r = unsafe { MsiGetPropertyW(h, name, Some(PWSTR(buf.as_mut_ptr())), Some(&mut n)) };
        if r == ERROR_SUCCESS.0 {
            buf.truncate(n as usize);
            return Some(buf);
        }
        if r != ERROR_MORE_DATA.0 || n as usize >= MAX_PROPERTY {
            return None;
        }
        buf = vec![0u16; n as usize + 1];
    }
    None
}

/// The thread's impersonation token's facts: `Some(None)` when the thread has no token, `None` when a query failed.
fn thread_facts() -> Option<Option<token::Facts>> {
    let mut t = HANDLE::default();
    // SAFETY: the pseudo handle of this thread; the token is closed below.
    match unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t) } {
        Ok(()) => {
            let f = token::facts(t);
            // SAFETY: opened above.
            unsafe {
                let _ = CloseHandle(t);
            }
            f.map(Some)
        }
        Err(e) if e.code() == HRESULT::from_win32(ERROR_NO_TOKEN.0) => Some(None),
        Err(_) => None,
    }
}

/// Neither the process token nor the thread's token (if any) is SYSTEM, LocalService or NetworkService, and `extra` holds for both.
/// Any failed query answers false.
fn tokens_are_a_users(extra: impl Fn(&token::Facts) -> bool) -> bool {
    let ok = |f: &token::Facts| !token::is_service_account(&f.user) && extra(f);
    let Some(p) = token::process_facts() else {
        return false;
    };
    match thread_facts() {
        Some(Some(t)) => ok(&p) && ok(&t),
        Some(None) => ok(&p),
        None => false,
    }
}

/// Returns the uninstalling user's `TokenUser` SID bytes iff neither process nor thread token is a
/// service account (SYSTEM/LocalService/NetworkService), both are readable, and (when a thread token
/// is present) its user SID matches the process token's user SID.
fn effective_user_sid() -> Option<Vec<u8>> {
    let p = token::process_facts()?;
    if token::is_service_account(&p.user) {
        return None;
    }
    match thread_facts()? {
        Some(t) => {
            if token::is_service_account(&t.user) || t.user != p.user {
                return None;
            }
            Some(t.user)
        }
        None => Some(p.user),
    }
}

/// The process's window station is the interactive one (WSF_VISIBLE).
fn interactive_station() -> bool {
    // SAFETY: the station handle belongs to the process and is not closed; `flags` is the buffer of its size.
    unsafe {
        let Ok(ws) = GetProcessWindowStation() else {
            return false;
        };
        let mut flags = USEROBJECTFLAGS::default();
        let size = std::mem::size_of::<USEROBJECTFLAGS>() as u32;
        GetUserObjectInformationW(HANDLE(ws.0), UOI_FLAGS, Some((&mut flags as *mut USEROBJECTFLAGS).cast()), size, None).is_ok() && flags.dwFlags & WSF_VISIBLE as u32 != 0
    }
}

// ---- AskKeep (WIN-W4 §1.5, F10: pure-Rust DLGTEMPLATE + DialogBoxIndirectParamW) ----

/// Immediate action, basic or reduced UI uninstall (the sequence's condition). Shows the dual-checkbox native
/// dialog when this is a user's process on the interactive desktop (not a service account, not session 0);
/// otherwise, or when the dialog fails/panics, leaves `KEEPSETTINGS` and `KEEPMEMORY` alone (both kept fail-closed).
/// Returns ERROR_INSTALL_USEREXIT only when the user cancels.
#[no_mangle]
pub extern "system" fn AskKeep(h: MSIHANDLE) -> u32 {
    guarded(h, "AskKeep", ERROR_SUCCESS.0, ask_keep)
}

fn ask_keep(h: MSIHANDLE) -> u32 {
    if !(tokens_are_a_users(|f| f.session != 0) && interactive_station()) {
        log(h, "AskKeep: no interactive user desktop, nothing asked, both kept");
        return ERROR_SUCCESS.0;
    }
    let (shown, button, keep_settings, keep_memory) = ask(h);
    match answer(shown, button, keep_settings, keep_memory) {
        Answer::Cancel => {
            log(h, "AskKeep: cancelled");
            ERROR_INSTALL_USEREXIT.0
        }
        Answer::Keep { settings, memory } => {
            // SAFETY: literal NUL-terminated strings.
            let r1 = unsafe { MsiSetPropertyW(h, w!("KEEPSETTINGS"), if settings { w!("1") } else { w!("0") }) };
            let r2 = unsafe { MsiSetPropertyW(h, w!("KEEPMEMORY"), if memory { w!("1") } else { w!("0") }) };
            log(h, &format!("AskKeep: KEEPSETTINGS {} KEEPMEMORY {} rc {} {}", u8::from(settings), u8::from(memory), r1, r2));
            ERROR_SUCCESS.0
        }
        Answer::AsIfNoDialog => {
            log(h, &format!("AskKeep: dialog failed or unknown answer {button}, both kept"));
            ERROR_SUCCESS.0
        }
    }
}

/// This DLL's module handle (from an address inside it; no `DllMain` records it).
fn this_module() -> Option<HMODULE> {
    let mut m = HMODULE::default();
    // SAFETY: the address of one of this DLL's functions; UNCHANGED_REFCOUNT, so nothing to free.
    unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(AskKeep as *const () as *const u16), &mut m) }.ok()?;
    Some(m)
}

/// The full path of `m`, NUL-terminated. A path that does not fit 32768 units gives `None`.
fn module_path(m: HMODULE) -> Option<Vec<u16>> {
    let mut cap = 512usize;
    loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: `buf` is a live buffer of `cap` units.
        let n = unsafe { GetModuleFileNameW(Some(m), &mut buf) } as usize;
        if n == 0 {
            return None;
        }
        if n < cap {
            buf.truncate(n);
            buf.push(0);
            return Some(buf);
        }
        if cap >= 32768 {
            return None;
        }
        cap *= 2;
    }
}

/// The activation context of this DLL's ComCtl v6 manifest, active from `activate` until drop (also on unwind).
struct ActCtx {
    ctx: HANDLE,
    cookie: Option<usize>,
}

impl ActCtx {
    fn activate(h: MSIHANDLE) -> Option<ActCtx> {
        let module = this_module()?;
        let path = module_path(module)?;
        let ac = ACTCTXW {
            cbSize: std::mem::size_of::<ACTCTXW>() as u32,
            dwFlags: ACTCTX_FLAG_HMODULE_VALID | ACTCTX_FLAG_RESOURCE_NAME_VALID,
            lpSource: PCWSTR(path.as_ptr()),
            lpResourceName: PCWSTR(MANIFEST_RESOURCE as *const u16),
            hModule: module,
            ..Default::default()
        };
        // SAFETY: `ac` and `path` outlive the call.
        let ctx = match unsafe { CreateActCtxW(&ac) } {
            Ok(c) => c,
            Err(e) => {
                log(h, &format!("AskKeep: CreateActCtxW error {:#x}", e.code().0));
                return None;
            }
        };
        let mut a = ActCtx { ctx, cookie: None };
        let mut cookie = 0usize;
        // SAFETY: a context created above; the cookie is kept for the deactivation.
        match unsafe { ActivateActCtx(Some(ctx), &mut cookie) } {
            Ok(()) => a.cookie = Some(cookie),
            Err(e) => {
                log(h, &format!("AskKeep: ActivateActCtx error {:#x}", e.code().0));
                return None;
            }
        }
        Some(a)
    }
}

impl Drop for ActCtx {
    fn drop(&mut self) {
        // SAFETY: the cookie and the context are this object's.
        unsafe {
            if let Some(c) = self.cookie {
                let _ = DeactivateActCtx(0, c);
            }
            ReleaseActCtx(self.ctx);
        }
    }
}

struct AskState {
    msi: MSIHANDLE,
    hwnd: Option<HWND>,
    front_done: bool,
    keep_settings: bool,
    keep_memory: bool,
}

thread_local! {
    /// Active modal `AskKeep` dialog state on this thread, matched strictly by `HWND` (zero raw pointers in dialog userdata).
    static ASK_STATE: RefCell<Option<AskState>> = const { RefCell::new(None) };
}

struct AskStateGuard;

impl Drop for AskStateGuard {
    fn drop(&mut self) {
        ASK_STATE.with(|cell| {
            if let Ok(mut g) = cell.try_borrow_mut() {
                *g = None;
            }
        });
    }
}

/// Shows the native Win32 dual-checkbox dialog inside this DLL's ComCtl v6 activation context.
/// Returns `(shown, button, keep_settings, keep_memory)`. Fail-closed keeps both on any error.
fn ask(h: MSIHANDLE) -> (bool, i32, bool, bool) {
    let Some(_ctx) = ActCtx::activate(h) else {
        return (false, 0, true, true);
    };
    let hinst = this_module().map(|m| HINSTANCE(m.0));
    let template = build_ask_keep_template();

    ASK_STATE.with(|cell| {
        *cell.borrow_mut() = Some(AskState {
            msi: h,
            hwnd: None,
            front_done: false,
            keep_settings: true,
            keep_memory: true,
        });
    });
    let _guard = AskStateGuard;

    // SAFETY: `template` is 4-byte aligned (`Vec<u32>`) and outlives the modal `DialogBoxIndirectParamW` call;
    // `ask_dlg_proc` catches all panics and never unwinds across FFI.
    let ret = unsafe { DialogBoxIndirectParamW(hinst, template.as_ptr().cast::<DLGTEMPLATE>(), None, Some(ask_dlg_proc), LPARAM(0)) };
    if ret <= 0 {
        log(h, &format!("AskKeep: DialogBoxIndirectParamW returned {ret}"));
        return (false, 0, true, true);
    }
    let (ks, km) = ASK_STATE.with(|cell| cell.borrow().as_ref().map_or((true, true), |s| (s.keep_settings, s.keep_memory)));
    (true, ret as i32, ks, km)
}

unsafe extern "system" fn ask_dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM) -> isize {
    catch_unwind(AssertUnwindSafe(|| handle_ask_msg(hwnd, msg, wparam))).unwrap_or(0)
}

fn handle_ask_msg(hwnd: HWND, msg: u32, wparam: WPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            let claimed = ASK_STATE.with(|cell| {
                let Ok(mut g) = cell.try_borrow_mut() else { return false };
                let Some(st) = g.as_mut() else { return false };
                if st.hwnd.is_none() {
                    st.hwnd = Some(hwnd);
                    true
                } else {
                    false
                }
            });
            if !claimed {
                return 0;
            }
            // SAFETY: live dialog window; zero `ASK_STATE` borrow held.
            unsafe {
                let _ = CheckDlgButton(hwnd, i32::from(ID_KEEP_SETTINGS), BST_CHECKED);
                let _ = CheckDlgButton(hwnd, i32::from(ID_KEEP_MEMORY), BST_CHECKED);
                // Disable IME on dialog controls so space toggles checkboxes cleanly even when Zhuyin is active.
                let _ = ImmAssociateContextEx(hwnd, HIMC::default(), IACE_CHILDREN);
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                let _ = SetForegroundWindow(hwnd);
                let _ = SetTimer(Some(hwnd), ASK_FRONT_TIMER, ASK_FRONT_DELAY_MS, None);
            }
            1
        }
        WM_TIMER if wparam.0 == ASK_FRONT_TIMER => {
            let msi = ASK_STATE.with(|cell| {
                let Ok(mut g) = cell.try_borrow_mut() else { return None };
                let st = g.as_mut()?;
                if st.hwnd != Some(hwnd) || st.front_done {
                    return None;
                }
                st.front_done = true;
                Some(st.msi)
            });
            // SAFETY: dialog's own timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), ASK_FRONT_TIMER);
            }
            if let Some(h) = msi {
                bring_ask_front(h, hwnd);
            }
            1
        }
        WM_COMMAND => {
            let ours = ASK_STATE.with(|cell| cell.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|s| s.hwnd == Some(hwnd))));
            if !ours {
                return 0;
            }
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == UNINSTALL_BUTTON && code == BN_CLICKED {
                // SAFETY: live dialog controls; zero `ASK_STATE` borrow held.
                let (ks, km) = unsafe {
                    (
                        IsDlgButtonChecked(hwnd, i32::from(ID_KEEP_SETTINGS)) == BST_CHECKED.0,
                        IsDlgButtonChecked(hwnd, i32::from(ID_KEEP_MEMORY)) == BST_CHECKED.0,
                    )
                };
                ASK_STATE.with(|cell| {
                    if let Ok(mut g) = cell.try_borrow_mut() {
                        if let Some(st) = g.as_mut().filter(|s| s.hwnd == Some(hwnd)) {
                            st.keep_settings = ks;
                            st.keep_memory = km;
                        }
                    }
                });
                // SAFETY: live modal dialog.
                unsafe {
                    let _ = EndDialog(hwnd, UNINSTALL_BUTTON as isize);
                }
                return 1;
            }
            if id == CANCEL_BUTTON {
                // SAFETY: live modal dialog (Cancel button or Esc).
                unsafe {
                    let _ = EndDialog(hwnd, CANCEL_BUTTON as isize);
                }
                return 1;
            }
            0
        }
        WM_CLOSE => {
            let ours = ASK_STATE.with(|cell| cell.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|s| s.hwnd == Some(hwnd))));
            if !ours {
                return 0;
            }
            // SAFETY: live modal dialog.
            unsafe {
                let _ = EndDialog(hwnd, CANCEL_BUTTON as isize);
            }
            1
        }
        WM_DESTROY => {
            // SAFETY: dialog's own timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), ASK_FRONT_TIMER);
            }
            0
        }
        _ => 0,
    }
}

/// Brings the visible `AskKeep` dialog to the foreground using `CLIENTPROCESSID` + 500 ms `WM_NULL` probe
/// before `AttachThreadInput`, matching the measured VM workaround for files-in-use dialogs.
fn bring_ask_front(h: MSIHANDLE, hwnd: HWND) {
    // SAFETY: `hwnd` is our live dialog; any attach is immediately detached before returning.
    unsafe {
        let client = property(h, w!("CLIENTPROCESSID")).and_then(|v| parse_pid(&v));
        let fg = GetForegroundWindow();
        if fg == hwnd {
            log(h, "AskKeep: front already");
            return;
        }
        let mut fg_pid = 0u32;
        let fg_thread = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        let me = GetCurrentThreadId();
        let why = if fg.0.is_null() {
            Some("fg=none")
        } else if client.is_none() {
            Some("client=none")
        } else if fg_thread == 0 || fg_thread == me || client != Some(fg_pid) {
            Some("client=other")
        } else if SendMessageTimeoutW(fg, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, FRONT_PROBE_MS, None).0 == 0 {
            Some("busy")
        } else {
            None
        };
        if let Some(why) = why {
            let set = SetForegroundWindow(hwnd).as_bool();
            log(h, &format!("AskKeep: front attach=0 {why} set={}", set as u8));
            return;
        }
        let attached = AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let set = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        log(h, &format!("AskKeep: front attach={} set={}", attached as u8, set as u8));
    }
}

// ---- KillHost ----

/// Deferred, system. Ends every process, in every session, whose full image path is the CustomActionData (the installed
/// `shanjie-host.exe`), comparing paths ignoring case; the path is read and the process ended through the same handle. Always returns success.
#[no_mangle]
pub extern "system" fn KillHost(h: MSIHANDLE) -> u32 {
    guarded(h, "KillHost", ERROR_SUCCESS.0, kill_host)
}

fn kill_host(h: MSIHANDLE) -> u32 {
    let Some(target) = property(h, w!("CustomActionData")).filter(|p| is_host_path(p)) else {
        log(h, "KillHost: the parameter is not the host's path, nothing ended");
        return ERROR_SUCCESS.0;
    };
    // SAFETY: a process snapshot, closed below.
    let snap = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(s) => s,
        Err(e) => {
            log(h, &format!("KillHost: snapshot error {:#x}", e.code().0));
            return ERROR_SUCCESS.0;
        }
    };
    let me = unsafe { GetCurrentProcessId() };
    let (mut ended, mut failed) = (0u32, 0u32);
    let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: `e` carries its size; the snapshot is open.
    let mut more = unsafe { Process32FirstW(snap, &mut e) }.is_ok();
    while more {
        if e.th32ProcessID != 0 && e.th32ProcessID != me {
            match end_if_host(e.th32ProcessID, &target) {
                Some(true) => ended += 1,
                Some(false) => failed += 1,
                None => {}
            }
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap, &mut e) }.is_ok();
    }
    // SAFETY: opened above.
    unsafe {
        let _ = CloseHandle(snap);
    }
    log(h, &format!("KillHost: ended {ended} failed {failed}"));
    ERROR_SUCCESS.0
}

/// `Some(ended)` when `pid`'s image is `target`; `None` when it is not, or cannot be opened or asked. One handle for the path and the end,
/// so a reused process id cannot be ended by mistake.
fn end_if_host(pid: u32, target: &[u16]) -> Option<bool> {
    // SAFETY: the handle is closed below.
    let p = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    // SAFETY: `buf` holds `n` units; on success `n` is the length without the NUL.
    let ours = unsafe { QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n) }.is_ok() && same_path(&buf[..n as usize], target);
    // SAFETY: the process handle opened above.
    let r = ours.then(|| unsafe { TerminateProcess(p, 1) }.is_ok());
    unsafe {
        let _ = CloseHandle(p);
    }
    r
}

// ---- DeleteSettings ----

/// Deferred, impersonated. Deletes `HKCU\Software\Shanjie` of the user the action runs as (`RegOpenCurrentUser`), every layer opened with
/// REG_OPTION_OPEN_LINK so a link is deleted as itself and never followed; enumeration and deletion go through the opened handles
/// (`NtDeleteKey`), never a name looked up again. Does nothing for SYSTEM, LocalService or NetworkService. Always returns success.
#[no_mangle]
pub extern "system" fn DeleteSettings(h: MSIHANDLE) -> u32 {
    guarded(h, "DeleteSettings", ERROR_SUCCESS.0, delete_settings)
}

fn delete_settings(h: MSIHANDLE) -> u32 {
    if !tokens_are_a_users(|_| true) {
        log(h, "DeleteSettings: a service account or an unreadable token, nothing deleted");
        return ERROR_SUCCESS.0;
    }
    let Some(layers) = settings_layers() else {
        log(h, "DeleteSettings: no settings key, nothing deleted");
        return ERROR_SUCCESS.0;
    };
    let mut root = HKEY::default();
    // SAFETY: closed below.
    let r = unsafe { RegOpenCurrentUser(KEY_READ.0, &mut root) };
    if r != ERROR_SUCCESS {
        log(h, &format!("DeleteSettings: RegOpenCurrentUser error {}", r.0));
        return ERROR_SUCCESS.0;
    }
    let outcome = delete_path(root, &layers);
    // SAFETY: opened above.
    unsafe {
        let _ = RegCloseKey(root);
    }
    log(h, &format!("DeleteSettings: {outcome}"));
    delete_shuangpin_files(h);
    ERROR_SUCCESS.0
}

/// The custom Double Pinyin scheme is a setting (SHUANGPIN-SCHEME-2, SEC-04): `DeleteSettings` also removes `shuangpin-custom.dat` and its
/// `.tmp` from `<LocalAppData>\<memory_timing_dir()>`, keeping `host.lock` and `learning\` (those belong to `DeleteMemory`). Only for the
/// effective user (thread token user == process token user, never a service account); handle-relative deletes with the same checks as
/// `DeleteMemory`; the directory itself goes only if it is then empty. Logs fixed ASCII counts only.
fn delete_shuangpin_files(h: MSIHANDLE) {
    let Some(user_sid) = effective_user_sid() else {
        log(h, "DeleteSettings: shuangpin bad-token");
        return;
    };
    let shanjie_h = match open_user_shanjie_dir(&user_sid) {
        Ok(d) => d,
        Err(word) => {
            log(h, &format!("DeleteSettings: shuangpin {word}"));
            return;
        }
    };
    let (mut del, mut absent, mut rejected, mut skipped) = (0u32, 0u32, 0u32, 0u32);
    for name in ["shuangpin-custom.dat", "shuangpin-custom.dat.tmp"] {
        match delete_file_rel(shanjie_h.0, name, &user_sid) {
            FileDel::Deleted => del += 1,
            FileDel::Absent => absent += 1,
            FileDel::Rejected => rejected += 1,
            FileDel::Skipped => skipped += 1,
        }
    }
    // Best effort: succeeds only when the directory is now empty (no `host.lock`, no `learning`).
    let _ = mark_delete(shanjie_h.0);
    drop(shanjie_h);
    log(h, &format!("DeleteSettings: shuangpin del={del} absent={absent} rejected={rejected} skipped={skipped}"));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `parent\name`, opened as itself if it is a link. `name` is NUL-terminated.
fn open_link(parent: HKEY, name: &[u16], access: REG_SAM_FLAGS) -> Result<HKEY, WIN32_ERROR> {
    let mut k = HKEY::default();
    // SAFETY: `name` is NUL-terminated; the caller closes the key.
    let r = unsafe { RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), Some(REG_OPTION_OPEN_LINK.0), access, &mut k) };
    if r == ERROR_SUCCESS {
        Ok(k)
    } else {
        Err(r)
    }
}

fn close(k: HKEY) {
    // SAFETY: a key this module opened.
    unsafe {
        let _ = RegCloseKey(k);
    }
}

/// Opens the layers down to the last and deletes the last with everything under it. Returns a log word.
fn delete_path(root: HKEY, layers: &[&str]) -> String {
    let (last, parents) = layers.split_last().expect("settings_layers has two or more layers");
    let mut opened: Vec<HKEY> = Vec::new();
    let mut parent = root;
    let mut outcome = None;
    for name in parents {
        match open_link(parent, &wide(name), KEY_QUERY_VALUE) {
            Ok(k) => {
                opened.push(k);
                parent = k;
            }
            Err(e) => {
                outcome = Some(if e == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND { "absent".to_string() } else { format!("open error {}", e.0) });
                break;
            }
        }
    }
    let outcome = outcome.unwrap_or_else(|| match open_link(parent, &wide(last), KEY_ENUMERATE_SUB_KEYS | DELETE) {
        Ok(k) => {
            let ok = delete_key(k, 0);
            close(k);
            if ok { "deleted".to_string() } else { "not all deleted".to_string() }
        }
        Err(e) if e == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND => "absent".to_string(),
        Err(e) => format!("open error {}", e.0),
    });
    for k in opened.into_iter().rev() {
        close(k);
    }
    outcome
}

/// Deletes every subkey of `key` (each opened with REG_OPTION_OPEN_LINK relative to `key`), then `key` itself through its handle. A link key
/// has no subkeys of its own, so only the link goes. False if anything stayed.
fn delete_key(key: HKEY, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let mut index = 0u32;
    for _ in 0..MAX_CHILDREN {
        // A key name is at most 255 units.
        let mut name = [0u16; 256];
        let mut n = name.len() as u32;
        // SAFETY: `name` holds `n` units; on success it is NUL-terminated and `n` is the length without the NUL.
        let r = unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None) };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return false;
        }
        let gone = match open_link(key, &name[..=n as usize], KEY_ENUMERATE_SUB_KEYS | DELETE) {
            Ok(child) => {
                let ok = delete_key(child, depth + 1);
                close(child);
                ok
            }
            Err(_) => false,
        };
        if !gone {
            // It stays: step over it so the enumeration ends.
            index += 1;
        }
    }
    // SAFETY: a registry handle opened with DELETE; a key with subkeys left is not deleted (the call fails).
    unsafe { NtDeleteKey(HANDLE(key.0)) }.is_ok()
}

// ---- DeleteMemory (WIN-W4 §1.5, F1, F12) ----

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle opened by `NtOpenFile` in this module, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Deferred, impersonated, `TerminalServerAware="yes"`, `Return="ignore"`, scheduled `DeleteSettings > DeleteMemory > InstallFinalize`
/// when `REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE AND KEEPMEMORY="0"`.
/// Zero `shell32`/`ole32` imports: resolves `HKLM\...\ProfileList\<user_sid>\ProfileImagePath`, expands ONLY leading
/// `%SystemDrive%` via `GetSystemWindowsDirectoryW`, walks `\??\<profile_root>\AppData\Local\Shanjie\learning`
/// layer-by-layer with `NtOpenFile` (`FILE_OPEN_REPARSE_POINT`), verifies `!REPARSE_POINT` on every layer and strict
/// `Owner == user_sid` (`TokenUser` ONLY) on `Shanjie`, `learning`, and the 4 whitelisted files, then handle-relative deletes them.
/// MSI log contains ONLY fixed ASCII status codes (zero paths, zero usernames, zero SIDs).
#[no_mangle]
pub extern "system" fn DeleteMemory(h: MSIHANDLE) -> u32 {
    guarded(h, "DeleteMemory", ERROR_SUCCESS.0, delete_memory)
}

fn read_profile_image_path_nt(user_sid: &[u8]) -> Option<Vec<u16>> {
    let sid_str = token::sid_string(user_sid)?;
    if sid_str.is_empty() || !sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let subkey: Vec<u16> = format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid_str}")
        .encode_utf16()
        .chain([0])
        .collect();
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut cb = 0u32;
    // SAFETY: size query on HKLM ProfileList key with `RRF_NOEXPAND`.
    let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr()), w!("ProfileImagePath"), flags, None, None, Some(&mut cb)) };
    if rc != ERROR_SUCCESS || cb < 2 || cb as usize > 65_536 || cb % 2 != 0 {
        return None;
    }
    let mut raw = vec![0u16; (cb as usize) / 2];
    // SAFETY: `raw` holds `cb` bytes.
    let rc2 = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            w!("ProfileImagePath"),
            flags,
            None,
            Some(raw.as_mut_ptr().cast()),
            Some(&mut cb),
        )
    };
    if rc2 != ERROR_SUCCESS {
        return None;
    }
    raw.truncate((cb as usize) / 2);

    let mut sys_win = vec![0u16; 512];
    // SAFETY: `sys_win` holds 512 UTF-16 code units.
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut sys_win)) } as usize;
    if n < 2 || n >= sys_win.len() {
        return None;
    }
    expand_profile_image_path(&raw, &sys_win[..n])
}

fn nt_open_rel(root: HANDLE, name_utf16: &[u16], access: u32, share: u32, options: u32) -> Result<OwnedHandle, NTSTATUS> {
    let byte_len = name_utf16.len().checked_mul(2).and_then(|n| u16::try_from(n).ok()).ok_or(STATUS_OBJECT_PATH_NOT_FOUND)?;
    let mut buf = name_utf16.to_vec();
    let us = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: PWSTR(buf.as_mut_ptr()),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root,
        ObjectName: &us,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut iosb = IO_STATUS_BLOCK::default();
    let mut h = HANDLE::default();
    // SAFETY: `us`, `buf`, `oa`, `iosb` stay alive for the synchronous `NtOpenFile` call; returned handle closed by `OwnedHandle`.
    let st = unsafe { NtOpenFile(&mut h, access, &oa, &mut iosb, share, options) };
    if st.is_ok() && !h.is_invalid() {
        Ok(OwnedHandle(h))
    } else {
        Err(st)
    }
}

fn handle_file_info(h: HANDLE) -> Option<BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: live handle from `NtOpenFile`.
    if unsafe { GetFileType(h) } != FILE_TYPE_DISK {
        return None;
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid out struct.
    unsafe { GetFileInformationByHandle(h, &mut info) }.ok()?;
    Some(info)
}

fn handle_owner_sid(h: HANDLE) -> Option<Vec<u8>> {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid out pointers; LocalAlloc SD freed after copying SID bytes.
    unsafe {
        if GetSecurityInfo(h, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd)) != ERROR_SUCCESS {
            return None;
        }
        let sid = token::sid_bytes(owner);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        sid
    }
}

fn verify_dir(h: HANDLE, require_user_sid: Option<&[u8]>) -> bool {
    let Some(info) = handle_file_info(h) else {
        return false;
    };
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return false;
    }
    if let Some(expected_user) = require_user_sid {
        // Strict `Owner == user_sid` (`TokenUser` ONLY: spares SYSTEM and BUILTIN\Administrators objects!).
        if handle_owner_sid(h).as_deref() != Some(expected_user) {
            return false;
        }
    }
    true
}

fn mark_delete(h: HANDLE) -> bool {
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0),
    };
    // SAFETY: valid handle with `FILE_DELETE` access.
    match unsafe {
        SetFileInformationByHandle(
            h,
            FileDispositionInfoEx,
            (&ex as *const FILE_DISPOSITION_INFO_EX).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    } {
        Ok(()) => true,
        Err(e) => {
            let c = e.code();
            if c == HRESULT::from_win32(ERROR_INVALID_FUNCTION.0)
                || c == HRESULT::from_win32(ERROR_NOT_SUPPORTED.0)
                || c == HRESULT::from_win32(ERROR_INVALID_PARAMETER.0)
            {
                let legacy = FILE_DISPOSITION_INFO { DeleteFile: true };
                // SAFETY: fallback on filesystems without POSIX disposition semantics.
                unsafe {
                    SetFileInformationByHandle(
                        h,
                        FileDispositionInfo,
                        (&legacy as *const FILE_DISPOSITION_INFO).cast(),
                        std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                    )
                }
                .is_ok()
            } else {
                false
            }
        }
    }
}

enum FileDel {
    Deleted,
    Absent,
    Rejected,
    Skipped,
}

fn delete_file_rel(parent: HANDLE, name: &str, user_sid: &[u8]) -> FileDel {
    let name_w: Vec<u16> = name.encode_utf16().collect();
    let access = (FILE_DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE).0;
    let share = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    let opts = (FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT).0;
    let fh = match nt_open_rel(parent, &name_w, access, share, opts) {
        Ok(h) => h,
        Err(st) if st == STATUS_OBJECT_NAME_NOT_FOUND || st == STATUS_OBJECT_PATH_NOT_FOUND => return FileDel::Absent,
        Err(_) => return FileDel::Skipped,
    };
    let Some(info) = handle_file_info(fh.0) else {
        return FileDel::Rejected;
    };
    // Strict checks: disk file, not directory, not reparse point, single link, Owner == TokenUser ONLY.
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || info.nNumberOfLinks != 1
        || handle_owner_sid(fh.0).as_deref() != Some(user_sid)
    {
        return FileDel::Rejected;
    }
    if mark_delete(fh.0) {
        FileDel::Deleted
    } else {
        FileDel::Skipped
    }
}

/// Opens `<profile>\AppData\Local\<memory_timing_dir()>` of `user_sid` handle-relative from `ProfileList`'s `ProfileImagePath`: every
/// layer with `FILE_OPEN_REPARSE_POINT` and checked not to be a reparse point; the last layer pinned (`DELETE`, no `FILE_SHARE_DELETE`) and
/// owned by `user_sid` (`TokenUser` only). `Err` carries the fixed ASCII log word (`absent`, `bad-profile`, `open-…-err`, `rejected-…`).
fn open_user_shanjie_dir(user_sid: &[u8]) -> Result<OwnedHandle, &'static str> {
    let profile_nt = read_profile_image_path_nt(user_sid).ok_or("bad-profile")?;
    let dir_opts = (FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT).0;
    let traverse_access = (FILE_READ_ATTRIBUTES | SYNCHRONIZE).0;
    let traverse_share = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    let absent = |st: NTSTATUS| st == STATUS_OBJECT_NAME_NOT_FOUND || st == STATUS_OBJECT_PATH_NOT_FOUND;

    // Layer 1: `\??\<profile_root>`
    let profile_h = nt_open_rel(HANDLE::default(), &profile_nt, traverse_access, traverse_share, dir_opts).map_err(|st| if absent(st) { "absent" } else { "open-profile-err" })?;
    if !verify_dir(profile_h.0, None) {
        return Err("rejected-profile");
    }
    // Layer 2: `AppData`
    let appdata_w: Vec<u16> = "AppData".encode_utf16().collect();
    let appdata_h = nt_open_rel(profile_h.0, &appdata_w, traverse_access, traverse_share, dir_opts).map_err(|st| if absent(st) { "absent" } else { "open-appdata-err" })?;
    if !verify_dir(appdata_h.0, None) {
        return Err("rejected-appdata");
    }
    // Layer 3: `Local`
    let local_w: Vec<u16> = "Local".encode_utf16().collect();
    let local_h = nt_open_rel(appdata_h.0, &local_w, traverse_access, traverse_share, dir_opts).map_err(|st| if absent(st) { "absent" } else { "open-local-err" })?;
    if !verify_dir(local_h.0, None) {
        return Err("rejected-local");
    }
    // Layer 4: `Shanjie` (pinned: `DELETE`, no `FILE_SHARE_DELETE`; strict `Owner == user_sid`)
    let pin_access = (FILE_DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE).0;
    let pin_share = (FILE_SHARE_READ | FILE_SHARE_WRITE).0;
    let shanjie_w: Vec<u16> = memory_timing_dir().encode_utf16().collect();
    let shanjie_h = nt_open_rel(local_h.0, &shanjie_w, pin_access, pin_share, dir_opts).map_err(|st| if absent(st) { "absent" } else { "open-shanjie-err" })?;
    if !verify_dir(shanjie_h.0, Some(user_sid)) {
        return Err("rejected-shanjie");
    }
    Ok(shanjie_h)
}

/// Deletes the files in `learning`, and `learning` itself when that leaves it empty.
fn delete_memory_files(learning_h: OwnedHandle, user_sid: &[u8], count: &mut impl FnMut(FileDel)) {
    for name in MEMORY_FILES {
        count(delete_file_rel(learning_h.0, name, user_sid));
    }
    // Through its pinned handle (succeeds only if empty).
    let _ = mark_delete(learning_h.0);
}

fn delete_memory(h: MSIHANDLE) -> u32 {
    let Some(user_sid) = effective_user_sid() else {
        log(h, "DeleteMemory: bad-token");
        return ERROR_SUCCESS.0;
    };
    let shanjie_h = match open_user_shanjie_dir(&user_sid) {
        Ok(d) => d,
        Err(word) => {
            log(h, &format!("DeleteMemory: {word}"));
            return ERROR_SUCCESS.0;
        }
    };
    let dir_opts = (FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT).0;
    // Pinned handle for `learning`: `DELETE`, NO `FILE_SHARE_DELETE`.
    let pin_access = (FILE_DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE).0;
    let pin_share = (FILE_SHARE_READ | FILE_SHARE_WRITE).0;

    let (mut del, mut absent, mut rejected, mut skipped) = (0u32, 0u32, 0u32, 0u32);
    let mut count = |r: FileDel| match r {
        FileDel::Deleted => del += 1,
        FileDel::Absent => absent += 1,
        FileDel::Rejected => rejected += 1,
        FileDel::Skipped => skipped += 1,
    };

    // Layer 5: `learning` (pinned, no `FILE_SHARE_DELETE`, strict `Owner == user_sid`)
    let learning_w: Vec<u16> = "learning".encode_utf16().collect();
    let mut learning_ok = true;
    match nt_open_rel(shanjie_h.0, &learning_w, pin_access, pin_share, dir_opts) {
        Ok(learning_h) => {
            if !verify_dir(learning_h.0, Some(&user_sid)) {
                log(h, "DeleteMemory: rejected-learning");
                return ERROR_SUCCESS.0;
            }
            delete_memory_files(learning_h, &user_sid, &mut count);
        }
        Err(st) if st == STATUS_OBJECT_NAME_NOT_FOUND || st == STATUS_OBJECT_PATH_NOT_FOUND => {}
        Err(_) => {
            learning_ok = false;
        }
    }

    // Whitelisted file 4: `Shanjie\host.lock` (handle-relative to pinned `shanjie_h`).
    count(delete_file_rel(shanjie_h.0, "host.lock", &user_sid));

    // Try removing empty `Shanjie` via its pinned handle (only if `learning` did not fail unexpectedly).
    if learning_ok {
        let _ = mark_delete(shanjie_h.0);
    }
    drop(shanjie_h);

    log(h, &format!("DeleteMemory: done del={del} absent={absent} rejected={rejected} skipped={skipped}"));
    ERROR_SUCCESS.0
}

// ---- InstallTipLayout (WIN-INSTALL-LAYOUT-TIP) ----

/// Returns the installing user's SID string (`S-1-5-...`) iff:
/// - Both process token and (when present) thread token are readable.
/// - Neither is a service account (`SYSTEM`, `LocalService`, `NetworkService`).
/// - Neither is a restricted token (`!restricted`) or an AppContainer token (`app_container.is_none()`).
/// - When a thread token is present, its `TokenUser` SID matches the process token's `TokenUser` SID (`t.user == p.user`).
/// - `token::sid_string` yields a non-empty string of ASCII alphanumeric characters and `-`.
fn install_user_sid() -> Option<String> {
    let ok = |f: &token::Facts| !token::is_service_account(&f.user) && !f.restricted && f.app_container.is_none();
    let p = token::process_facts()?;
    if !ok(&p) {
        return None;
    }
    let user_sid = match thread_facts()? {
        Some(t) => {
            if !ok(&t) || t.user != p.user {
                return None;
            }
            t.user
        }
        None => p.user,
    };
    let sid_str = token::sid_string(&user_sid)?;
    if sid_str.is_empty() || !sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(sid_str)
}

/// Returns `true` iff `HKEY_USERS\<sid>` is currently loaded and openable with `KEY_QUERY_VALUE`.
/// Rejects non-SID strings (including `.DEFAULT`) and never falls back to `HKEY_USERS\.DEFAULT`.
fn user_hive_loaded(sid: &str) -> bool {
    if sid.is_empty() || !sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let sid_w = wide(sid);
    let mut k = HKEY::default();
    // SAFETY: `sid_w` is NUL-terminated; `k` is closed immediately on success.
    let rc = unsafe { RegOpenKeyExW(HKEY_USERS, PCWSTR(sid_w.as_ptr()), Some(0), KEY_QUERY_VALUE, &mut k) };
    if rc == ERROR_SUCCESS {
        close(k);
        true
    } else {
        false
    }
}

/// Deferred, impersonated, `TerminalServerAware="yes"`, `Return="ignore"`, scheduled right after `Register`
/// on first-time install only (`NOT Installed AND NOT WIX_UPGRADE_DETECTED`).
/// Verifies the installing user's token and loaded `HKEY_USERS\<SID>` hive, then dynamically loads System32
/// `input.dll` (`LOAD_LIBRARY_SEARCH_SYSTEM32`) and calls `InstallLayoutOrTip("0x0404:{CLSID}{Profile}", 0)`.
/// Keeps `input.dll` mapped for the short-lived MSI CA host lifetime after invoking `InstallLayoutOrTip`.
/// Logs fixed ASCII tokens and numeric error codes only; always returns `ERROR_SUCCESS`.
#[no_mangle]
pub extern "system" fn InstallTipLayout(h: MSIHANDLE) -> u32 {
    guarded(h, "InstallTipLayout", ERROR_SUCCESS.0, install_tip_layout)
}

fn install_tip_layout(h: MSIHANDLE) -> u32 {
    let Some(sid) = install_user_sid() else {
        log(h, "InstallTipLayout: skip-token");
        return ERROR_SUCCESS.0;
    };
    if !user_hive_loaded(&sid) {
        log(h, "InstallTipLayout: skip-hive");
        return ERROR_SUCCESS.0;
    }

    // SAFETY: `w!("input.dll")` is a static NUL-terminated UTF-16 literal; `LOAD_LIBRARY_SEARCH_SYSTEM32`
    // restricts DLL resolution to System32 without modifying the CA host process search path.
    let lib = match unsafe { LoadLibraryExW(w!("input.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        Ok(m) => m,
        Err(e) => {
            let code = e.code().0 as u32;
            let err = if (code & 0xFFFF_0000) == 0x8007_0000 { code & 0xFFFF } else { code };
            log(h, &format!("InstallTipLayout: load-err {err}"));
            return ERROR_SUCCESS.0;
        }
    };

    // SAFETY: `lib` is a live HMODULE loaded above; `s!("InstallLayoutOrTip")` is a static NUL-terminated ASCII literal.
    let Some(proc) = (unsafe { GetProcAddress(lib, s!("InstallLayoutOrTip")) }) else {
        // SAFETY: reads the calling thread's last error before `FreeLibrary` can overwrite it.
        let err = unsafe { GetLastError() }.0;
        // SAFETY: `lib` was loaded above and `InstallLayoutOrTip` was never invoked, so unloading is safe.
        unsafe {
            let _ = FreeLibrary(lib);
        }
        log(h, &format!("InstallTipLayout: proc-err {err}"));
        return ERROR_SUCCESS.0;
    };

    // SAFETY: `InstallLayoutOrTip` in System32 `input.dll` has ABI `BOOL WINAPI InstallLayoutOrTip(LPCWSTR psz, DWORD dwFlags)`.
    let func = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(PCWSTR, u32) -> BOOL>(proc) };
    let layout_w = wide(&release_tip_layout_string());
    // SAFETY: `layout_w` is NUL-terminated UTF-16 and stays alive across the synchronous call.
    // `lib` is intentionally kept mapped until the short-lived MSI CA host exits (no `FreeLibrary` after calling
    // `InstallLayoutOrTip`, avoiding async WinRT/RPC callback AVs on Win11 during module unload).
    let ok = unsafe { func(PCWSTR(layout_w.as_ptr()), 0) };
    if ok.as_bool() {
        log(h, "InstallTipLayout: ok");
    } else {
        // SAFETY: reads the calling thread's last Win32 error set by `InstallLayoutOrTip`.
        let err = unsafe { GetLastError() }.0;
        log(h, &format!("InstallTipLayout: call-err {err}"));
    }
    ERROR_SUCCESS.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format_guid_braced;
    use shanjie_win_proto::ids::RELEASE;
    use windows::core::GUID;

    #[test]
    fn format_guid_braced_matches_windows_guid_debug() {
        assert_eq!(format_guid_braced(RELEASE.clsid), format!("{{{:?}}}", GUID::from_u128(RELEASE.clsid)));
        assert_eq!(format_guid_braced(RELEASE.profile), format!("{{{:?}}}", GUID::from_u128(RELEASE.profile)));
    }

    /// `learning` with everything the core can leave there, and a file that is not ours.
    #[test]
    fn uninstall_deletes_user_words() {
        let dir = std::env::temp_dir().join(format!("shanjie-uninstall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let ours = [
            "learning.tsv", "learning.tsv.tmp", "learning.tsv.corrupt", "learning.tsv.prev", "userwords.tsv", "userwords.tsv.tmp", "userwords.tsv.corrupt",
        ];
        for name in ours.into_iter().chain(["notes.txt"]) {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let path: Vec<u16> = format!(r"\??\{}", dir.display()).encode_utf16().collect();
        let delete = || {
            let access = (FILE_DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE).0;
            let options = (FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT).0;
            let h = nt_open_rel(HANDLE::default(), &path, access, (FILE_SHARE_READ | FILE_SHARE_WRITE).0, options).ok().unwrap();
            // Of an elevated account the owner can be the group of administrators.
            let owner = handle_owner_sid(h.0).unwrap();
            let mut deleted = 0;
            delete_memory_files(h, &owner, &mut |r: FileDel| deleted += usize::from(matches!(r, FileDel::Deleted)));
            deleted
        };
        assert_eq!(delete(), ours.len());
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
        assert_eq!(left, ["notes.txt"]);
        std::fs::remove_file(dir.join("notes.txt")).unwrap();
        assert_eq!(delete(), 0);
        assert!(!dir.exists(), "an empty folder goes too");
    }

    #[test]
    fn user_hive_loaded_rejects_unloaded_and_accepts_current_user() {
        assert!(!user_hive_loaded("S-1-5-21-0-0-0-999999"), "unloaded fake SID must be rejected");
        assert!(!user_hive_loaded(".DEFAULT"), ".DEFAULT must never be accepted as a user SID");
        if let Some(sid) = install_user_sid() {
            assert!(user_hive_loaded(&sid), "loaded hive for current install_user_sid must be openable");
        }
    }

    #[test]
    fn system32_input_dll_exports_install_layout_or_tip() {
        // SAFETY: static NUL-terminated UTF-16 literal; restricted to System32; freed below without invoking the export.
        let lib = unsafe { LoadLibraryExW(w!("input.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.expect("System32 input.dll must load");
        // SAFETY: `lib` is a valid HMODULE loaded above; static NUL-terminated ASCII literal.
        let proc = unsafe { GetProcAddress(lib, s!("InstallLayoutOrTip")) };
        // SAFETY: `lib` was loaded above and `InstallLayoutOrTip` was never invoked.
        let freed = unsafe { FreeLibrary(lib) };
        assert!(proc.is_some(), "input.dll must export InstallLayoutOrTip");
        assert!(freed.is_ok(), "FreeLibrary(input.dll) must succeed cleanly");
    }
}
