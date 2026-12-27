//! Pure-Win32 installer & maintenance UI matching the rendered macOS `ShanjieInstaller` screens (WIN-W11 §1.1–§1.2).
//!
//! Soundness & security invariants:
//! - Window state lives strictly in `thread_local! { RefCell<Option<UiState>> }` (zero raw pointers in `GWLP_USERDATA`).
//! - Every `RefCell` borrow is dropped BEFORE any Win32 call that can synchronously dispatch messages
//!   (`CreateWindowExW`, `DestroyWindow`, `MoveWindow`, `SetWindowPos`, `SendMessageW`, `MessageBoxW`, `ShowWindow`).
//! - `wnd_proc` is wrapped in `guard::run` (`catch_unwind` + silent panic hook, S6).
//! - During an active MSI operation (`Progress` page), `WM_CLOSE` asks confirmation, sets the shared
//!   atomic cancel flag, and waits for the worker thread to finish MSI rollback before allowing exit (S10).

use crate::cli::{self, CliAction};
use crate::extract;
use crate::guard;
use crate::headings;
use crate::msi::{MsiApi, UiCallbacks, IDCANCEL, IDIGNORE, IDRETRY};
use crate::progress::{
    self, ErrorDisplay, OperationKind, ERROR_INSTALL_USEREXIT_CODE,
    ERROR_SUCCESS_REBOOT_REQUIRED_CODE,
};
use crate::progress::{EscAction, PageKind, Role};
use crate::sys_win::{self, wide_nul, TokenFacts};
use crate::theme::{
    self, Palette, AFTER_INDICATOR_DIP, BODY_PT, BUTTON_GAP_DIP, BUTTON_HEIGHT_DIP,
    BUTTON_RADIUS_DIP, DETAILS_EXPANDED_EXTRA_DIP, DETAIL_HEIGHT_DIP, DETAIL_PT,
    DOT_LABEL_SPACING_DIP, HEADER_GAP_DIP, INDICATOR_SPACING_DIP, MARGIN_DIP, PROGRESS_HEIGHT_DIP,
    ROW_GAP_DIP, SEAL_SIZE_DIP, SMALL_PT, STEP_DOT_SIZE_DIP, TITLE_PT, VERTICAL_INSET_DIP,
    WINDOW_HEIGHT_DIP, WINDOW_WIDTH_DIP,
};
use crate::title_font::{EmbeddedTitleFont, TITLE_FONT_FACE, TITLE_FONT_FALLBACK_FACE};
use crate::version::{self, InstallRelation, Version};
use crate::AppMode;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW, Ellipse, EndPaint,
    FillRect, GetStockObject, InvalidateRect, RedrawWindow, RoundRect, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    FF_DONTCARE, HBRUSH, HDC, HFONT, HGDIOBJ, NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS,
    OUT_OUTLINE_PRECIS, PAINTSTRUCT, PS_SOLID, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE, SRCCOPY,
    TRANSPARENT,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, DRAWITEMSTRUCT, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES,
    INITCOMMONCONTROLSEX, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, PBM_SETMARQUEE, PBM_SETPOS,
    PBM_SETRANGE32, PBS_MARQUEE, PBS_SMOOTH, PROGRESS_CLASSW,
};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos, DestroyIcon,
    DestroyWindow, DispatchMessageW, DrawIconEx, EndDeferWindowPos, EnumChildWindows,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowRect, IsWindow, LoadCursorW,
    LoadImageW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, BM_GETCHECK, BM_SETCHECK,
    BN_CLICKED, BS_AUTOCHECKBOX, BS_OWNERDRAW, DI_NORMAL, ES_MULTILINE, ES_READONLY, HICON,
    HMENU, IDC_ARROW, IDCONTINUE, IDTRYAGAIN, IDYES, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
    MB_CANCELTRYCONTINUE, MB_DEFBUTTON3, MB_ICONWARNING, MB_YESNO, MSG, SM_CXICON, SM_CXSCREEN,
    SM_CXSMICON, SM_CYICON, SM_CYSCREEN, SM_CYSMICON, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_NCDESTROY, WM_PAINT, WM_SETFONT,
    WM_SETREDRAW, WM_SETTINGCHANGE, WM_SIZE, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VSCROLL,
};

const APP_ICON_RES_ID: usize = 1;

const CF_UNICODETEXT: u32 = 13;
const WM_APP_PROGRESS: u32 = WM_APP + 1;
const WM_APP_OP_DONE: u32 = WM_APP + 2;
const WM_APP_FILES_IN_USE: u32 = WM_APP + 3;

const ID_BTN_PRIMARY: usize = 101;
const ID_BTN_SECONDARY: usize = 102;
const ID_BTN_TERTIARY: usize = 103;
const ID_BTN_DISCLOSURE: usize = 104;
const ID_BTN_COPY_ERR: usize = 105;
const ID_CHK_KEEP_SETTINGS: usize = 106;
const ID_CHK_KEEP_MEMORY: usize = 107;
const ID_PROGRESS_BAR: usize = 108;
const ID_DETAIL_EDIT: usize = 109;

use windows_sys::Win32::UI::Controls::{
    CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_SKIPDEFAULT,
    NMCUSTOMDRAW, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, IsChild, IsDialogMessageW, IsWindowVisible, BM_CLICK, DLGC_HASSETSEL, DLGC_WANTARROWS,
    DLGC_WANTCHARS, GWLP_WNDPROC, UISF_HIDEACCEL, UISF_HIDEFOCUS, UIS_CLEAR, UIS_INITIALIZE, UIS_SET, WA_INACTIVE,
    WM_ACTIVATE, WM_CHANGEUISTATE, WM_GETDLGCODE, WM_KEYDOWN, WM_NOTIFY, WM_QUERYUISTATE, WM_UPDATEUISTATE,
    WNDPROC, WS_EX_CONTROLPARENT,
};

/// `ODS_NOFOCUSRECT` (DRAWITEMSTRUCT.itemState): the keyboard-cue state says to hide the focus rectangle.
const ODS_NOFOCUSRECT: u32 = 0x0200;

const STEP_FIRST: &str = "歡迎";
const STEP_LAST: &str = "完成";

const WELCOME_DETAILS_TEXT: &str = "安裝位置：C:\\Program Files\\Shanjie\\（供這台電腦的所有使用者使用，安裝與移除時會由系統請求管理員權限）。\r\n升級與修復會保留原有的設定、選字記憶與自訂詞；隨時可於「設定 → 應用程式 → 已安裝的應用程式」中修復或解除安裝。\r\n授權：程式 Apache-2.0；詞庫 MIT（小麥注音）；語言模型與擴充詞庫 CC BY-SA 4.0；介面字型 SIL OFL 1.1（Noto Serif TC）。";

/// Configuration handed to `ui::run`.
pub struct UiConfig {
    pub mode: AppMode,
    pub action: CliAction,
    pub bundled_version: Version,
    pub embedded_msi_sha256: Option<[u8; 32]>,
    pub test_fail: bool,
    pub facts: TokenFacts,
}

#[derive(Debug, Clone)]
enum Page {
    WelcomeInstall {
        expanded: bool,
    },
    WelcomeUpgrade {
        installed_ver: String,
        expanded: bool,
    },
    WelcomeMaintain {
        heading: String,
        body: String,
        product_code: String,
    },
    NewerInstalled {
        installed_ver: String,
    },
    NotInstalledNotice,
    UninstallConfirm {
        product_code: String,
        can_back: bool,
        keep_settings: bool,
        keep_memory: bool,
    },
    Progress {
        op: OperationKind,
        percent: Option<u8>,
        is_rollback: bool,
        cancel_pending: bool,
    },
    Finish {
        op: OperationKind,
        /// MSI returned `3010`: files are replaced on restart, so say so instead of dropping it.
        reboot_required: bool,
    },
    Error {
        op: OperationKind,
        display: ErrorDisplay,
        copied: bool,
    },
}

impl Page {
    fn step_index(&self) -> usize {
        match self {
            Self::WelcomeInstall { .. }
            | Self::WelcomeUpgrade { .. }
            | Self::WelcomeMaintain { .. }
            | Self::NewerInstalled { .. }
            | Self::NotInstalledNotice
            | Self::UninstallConfirm { .. } => 0,
            Self::Progress { .. } | Self::Error { .. } => 1,
            Self::Finish { .. } => 2,
        }
    }

    fn kind(&self) -> PageKind {
        match self {
            Self::WelcomeInstall { .. } => PageKind::WelcomeInstall,
            Self::WelcomeUpgrade { .. } => PageKind::WelcomeUpgrade,
            Self::WelcomeMaintain { .. } => PageKind::WelcomeMaintain,
            Self::NewerInstalled { .. } => PageKind::NewerInstalled,
            Self::NotInstalledNotice => PageKind::NotInstalled,
            Self::UninstallConfirm { .. } => PageKind::UninstallConfirm,
            Self::Progress { op, .. } => PageKind::Progress(*op),
            Self::Finish { op, .. } => PageKind::Finish(*op),
            Self::Error { op, .. } => PageKind::Error(*op),
        }
    }

    fn shows_header_icon(&self) -> bool {
        matches!(
            self,
            Self::WelcomeInstall { .. }
                | Self::WelcomeUpgrade { .. }
                | Self::WelcomeMaintain { .. }
                | Self::NewerInstalled { .. }
                | Self::NotInstalledNotice
                | Self::UninstallConfirm { .. }
        )
    }

    fn is_expanded(&self) -> bool {
        matches!(
            self,
            Self::WelcomeInstall { expanded: true } | Self::WelcomeUpgrade { expanded: true, .. }
        )
    }
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    small_bold: HFONT,
    detail: HFONT,
}

impl Fonts {
    fn create(dpi: u32, title_face: &str, title_outline_only: bool) -> Self {
        let make = |pt: i32, weight: i32, face: &str, out_precis: u8| -> HFONT {
            let h = theme::pt_to_lf_height(pt, dpi);
            let face_w = wide_nul(face);
            // SAFETY: Win32 GDI font creation with NUL-terminated face name.
            unsafe {
                CreateFontW(
                    h,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    out_precis as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    (DEFAULT_PITCH | FF_DONTCARE) as u32,
                    face_w.as_ptr(),
                )
            }
        };
        let title_precis = if title_outline_only {
            OUT_OUTLINE_PRECIS
        } else {
            OUT_DEFAULT_PRECIS
        };
        let mut title = make(TITLE_PT, 700, title_face, title_precis);
        if title.is_null() && title_face != TITLE_FONT_FALLBACK_FACE {
            title = make(TITLE_PT, 700, TITLE_FONT_FALLBACK_FACE, OUT_DEFAULT_PRECIS);
        }
        Self {
            title,
            body: make(BODY_PT, 400, "Microsoft JhengHei UI", OUT_DEFAULT_PRECIS),
            small: make(SMALL_PT, 400, "Microsoft JhengHei UI", OUT_DEFAULT_PRECIS),
            small_bold: make(SMALL_PT, 700, "Microsoft JhengHei UI", OUT_DEFAULT_PRECIS),
            detail: make(DETAIL_PT, 400, "Consolas", OUT_DEFAULT_PRECIS),
        }
    }

    fn destroy(&mut self) {
        for f in [&mut self.title, &mut self.body, &mut self.small, &mut self.small_bold, &mut self.detail] {
            if !f.is_null() {
                // SAFETY: GDI font created by CreateFontW above.
                unsafe { DeleteObject(*f as HGDIOBJ) };
                *f = std::ptr::null_mut();
            }
        }
    }
}

struct Brushes {
    bg: HBRUSH,
    detail_bg: HBRUSH,
}

impl Brushes {
    fn create(pal: &Palette) -> Self {
        // SAFETY: Win32 GDI solid brush creation.
        unsafe {
            Self {
                bg: CreateSolidBrush(pal.bg),
                detail_bg: CreateSolidBrush(pal.detail_bg),
            }
        }
    }

    fn destroy(&mut self) {
        for b in [&mut self.bg, &mut self.detail_bg] {
            if !b.is_null() {
                // SAFETY: brush created by CreateSolidBrush above.
                unsafe { DeleteObject(*b as HGDIOBJ) };
                *b = std::ptr::null_mut();
            }
        }
    }
}

/// Shared synchronization slot for `WM_APP_FILES_IN_USE` prompt between MSI worker thread and UI thread.
static FILES_IN_USE_PROMPT: Mutex<Option<Vec<String>>> = Mutex::new(None);
/// Completed operation outcome sent from worker thread to UI thread (`WM_APP_OP_DONE`).
static PENDING_OP_RESULT: Mutex<Option<(OperationKind, u32)>> = Mutex::new(None);
/// Latest progress snapshot sent from worker thread to UI thread (`WM_APP_PROGRESS`).
static PENDING_PROGRESS: Mutex<(Option<u8>, bool)> = Mutex::new((None, false));

struct UiState {
    cfg: UiConfig,
    hinst: HINSTANCE,
    hwnd: HWND,
    dpi: u32,
    palette: Palette,
    fonts: Fonts,
    embedded_title_font: Option<EmbeddedTitleFont>,
    title_face: &'static str,
    title_outline_only: bool,
    brushes: Brushes,
    header_icon: HICON,
    page: Page,
    installed_info: Option<(String, Option<Version>)>,
    children: Vec<(usize, HWND)>,
    worker: Option<JoinHandle<()>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress_marquee: bool,
    window_title: &'static str,
    /// Page kind the current controls were built for (to keep focus across same-page rebuilds).
    focus_kind: Option<PageKind>,
    /// Control id that had keyboard focus when the window was last deactivated (restored on reactivation).
    /// Cleared whenever the controls are rebuilt (page change), since the controls it names are gone.
    saved_focus: Option<usize>,
    /// Unified reentrancy guard covering `handle_dpi_changed`, `relayout_page_controls`, and
    /// `rebuild_page_controls`. While true, reentrant calls only record pending state.
    layout_busy: bool,
    /// Latest-wins pending DPI change queued while `layout_busy` is true.
    pending_dpi: Option<(u32, Option<RECT>)>,
    /// Pending full page control rebuild queued while `layout_busy` is true.
    pending_rebuild: bool,
    /// Pending in-place control relayout queued while `layout_busy` is true.
    pending_relayout: bool,
    /// Deferred GDI font handles destroyed only after the convergence loop finishes.
    retired_fonts: Vec<HFONT>,
    /// Deferred header icon handles destroyed only after the convergence loop finishes.
    retired_icons: Vec<HICON>,
    /// Last status line rendered on `Page::Progress` so unchanged progress ticks skip repainting text.
    last_progress_status: Option<String>,
}

impl UiState {
    fn destroy_header_icon(&mut self) {
        if !self.header_icon.is_null() {
            // SAFETY: `header_icon` was loaded without `LR_SHARED` via `LoadImageW`.
            unsafe { DestroyIcon(self.header_icon) };
            self.header_icon = std::ptr::null_mut();
        }
    }

    fn retire_fonts(&mut self, fonts: Fonts) {
        for f in [
            fonts.title,
            fonts.body,
            fonts.small,
            fonts.small_bold,
            fonts.detail,
        ] {
            if !f.is_null() {
                self.retired_fonts.push(f);
            }
        }
    }

    fn retire_header_icon(&mut self, icon: HICON) {
        if !icon.is_null() {
            self.retired_icons.push(icon);
        }
    }
}

/// RAII guard for the unified `UiState::layout_busy` reentrancy lock.
struct LayoutBusyGuard;

impl LayoutBusyGuard {
    fn try_acquire() -> Option<Self> {
        UI.with(|cell| {
            let mut g = cell.borrow_mut();
            let st = g.as_mut()?;
            if st.layout_busy {
                return None;
            }
            st.layout_busy = true;
            Some(Self)
        })
    }
}

impl Drop for LayoutBusyGuard {
    fn drop(&mut self) {
        UI.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.layout_busy = false;
            }
        });
    }
}

/// RAII guard pairing `WM_SETREDRAW(0)` with `WM_SETREDRAW(1)` during page control rebuild.
/// Only suspends already-visible windows: Win32 `DefWindowProcW` handles `WM_SETREDRAW(1)` by
/// unconditionally setting `WS_VISIBLE` without activation, which would break `ShowWindow(SW_SHOW)`
/// initial focus on startup and expose hidden test windows.
struct RedrawGuard(HWND);

impl RedrawGuard {
    fn suspend(hwnd: HWND) -> Self {
        if !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) != 0 } {
            // SAFETY: suspends redraw on our live visible window until drop restores it.
            unsafe { SendMessageW(hwnd, WM_SETREDRAW, 0, 0) };
            Self(hwnd)
        } else {
            Self(std::ptr::null_mut())
        }
    }
}

impl Drop for RedrawGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: matches suspend call above and refreshes client + non-client frame on visible window.
            unsafe {
                SendMessageW(self.0, WM_SETREDRAW, 1, 0);
                RedrawWindow(
                    self.0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
                );
            }
        }
    }
}

fn drain_retired_gdi_outside_borrow() {
    let (fonts, icons) = UI.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|st| {
                (
                    std::mem::take(&mut st.retired_fonts),
                    std::mem::take(&mut st.retired_icons),
                )
            })
            .unwrap_or_default()
    });
    for f in fonts {
        if !f.is_null() {
            // SAFETY: no live child control references retired fonts once layout convergence finishes.
            unsafe { DeleteObject(f as HGDIOBJ) };
        }
    }
    for icon in icons {
        if !icon.is_null() {
            // SAFETY: retired unshared icon handle loaded via LoadImageW.
            unsafe { DestroyIcon(icon) };
        }
    }
}

unsafe fn load_app_icon(hinst: HINSTANCE, cx: i32, cy: i32, flags: u32) -> HICON {
    // SAFETY: `MAKEINTRESOURCEW(1)` integer resource identifier for `RT_GROUP_ICON` ID 1.
    unsafe { LoadImageW(hinst, APP_ICON_RES_ID as *const u16, IMAGE_ICON, cx, cy, flags) as HICON }
}

unsafe fn load_header_icon(hinst: HINSTANCE, dpi: u32) -> HICON {
    let size = theme::scale_dip(SEAL_SIZE_DIP, dpi);
    // SAFETY: loads an unshared DPI-sized icon handle owned by `UiState` (freed via `DestroyIcon`).
    unsafe { load_app_icon(hinst, size, size, LR_DEFAULTCOLOR) }
}

thread_local! {
    static UI: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

pub fn window_class_name(mode: AppMode) -> &'static str {
    match mode {
        AppMode::Setup => {
            if cfg!(feature = "release-ids") {
                "ShanjieSetupMain"
            } else {
                "ShanjieDevSetupMain"
            }
        }
        AppMode::Maintain => {
            if cfg!(feature = "release-ids") {
                "ShanjieMaintainMain"
            } else {
                "ShanjieDevMaintainMain"
            }
        }
    }
}

pub fn window_title_for(mode: AppMode, action: CliAction) -> &'static str {
    match mode {
        AppMode::Maintain => "管理善解輸入法",
        AppMode::Setup => match action {
            CliAction::Modify | CliAction::Uninstall | CliAction::Repair | CliAction::UninstallQuiet => "管理善解輸入法",
            CliAction::Default => "安裝善解輸入法",
        },
    }
}

fn register_class(hinst: HINSTANCE, class_name: &str) {
    static ONCE: Once = Once::new();
    let cls_w = wide_nul(class_name);
    ONCE.call_once(|| {
        // SAFETY: registers main Win32 window class once with shared app icons from `RT_GROUP_ICON` ID 1.
        unsafe {
            let cursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
            let h_icon = load_app_icon(
                hinst,
                GetSystemMetrics(SM_CXICON),
                GetSystemMetrics(SM_CYICON),
                LR_DEFAULTCOLOR | LR_SHARED,
            );
            let h_icon_sm = load_app_icon(
                hinst,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR | LR_SHARED,
            );
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: h_icon,
                hCursor: cursor,
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: cls_w.as_ptr(),
                hIconSm: h_icon_sm,
            };
            RegisterClassExW(&wc);
        }
    });
}

fn compute_initial_page(cfg: &UiConfig, installed: &Option<(String, Option<Version>)>) -> (Page, Option<StartOp>) {
    match cfg.mode {
        AppMode::Maintain => match (cfg.action, installed) {
            (_, None) => (Page::NotInstalledNotice, None),
            (CliAction::Uninstall, Some((pc, _))) => (
                Page::UninstallConfirm {
                    product_code: pc.clone(),
                    can_back: false,
                    keep_settings: true,
                    keep_memory: true,
                },
                None,
            ),
            (CliAction::Repair, Some((pc, _))) => (
                Page::Progress {
                    op: OperationKind::Repair,
                    percent: None,
                    is_rollback: false,
                    cancel_pending: false,
                },
                Some(StartOp::MaintainRepair { product_code: pc.clone() }),
            ),
            (CliAction::Default | CliAction::Modify | CliAction::UninstallQuiet, Some((pc, ver))) => {
                let ver_s = ver.map(|v| v.display()).unwrap_or_else(|| cfg.bundled_version.display());
                (
                    Page::WelcomeMaintain {
                        heading: headings::WELCOME_MAINTAIN_HEADING.to_owned(),
                        body: format!("目前已安裝善解輸入法 {ver_s}。\r\n選擇要修復或解除安裝善解輸入法。"),
                        product_code: pc.clone(),
                    },
                    None,
                )
            }
        },
        AppMode::Setup => {
            if cfg.action == CliAction::Uninstall {
                return match installed {
                    Some((pc, _)) => (
                        Page::UninstallConfirm {
                            product_code: pc.clone(),
                            can_back: false,
                            keep_settings: true,
                            keep_memory: true,
                        },
                        None,
                    ),
                    None => (Page::NotInstalledNotice, None),
                };
            }
            let rel = version::classify_for_setup(cfg.bundled_version, installed.clone());
            match rel {
                InstallRelation::NotInstalled => {
                    if cfg.action == CliAction::Modify {
                        (Page::NotInstalledNotice, None)
                    } else {
                        (Page::WelcomeInstall { expanded: false }, None)
                    }
                }
                InstallRelation::OlderInstalled { installed: old_v, .. } => (
                    Page::WelcomeUpgrade {
                        installed_ver: old_v.display(),
                        expanded: false,
                    },
                    None,
                ),
                InstallRelation::NewerInstalled { installed: new_v, .. } => (
                    Page::NewerInstalled {
                        installed_ver: new_v.display(),
                    },
                    None,
                ),
                InstallRelation::SameInstalled { product_code, .. } => {
                    if cfg.action == CliAction::Repair {
                        (
                            Page::Progress {
                                op: OperationKind::Repair,
                                percent: None,
                                is_rollback: false,
                                cancel_pending: false,
                            },
                            Some(StartOp::SetupRepair),
                        )
                    } else {
                        (
                            Page::WelcomeMaintain {
                                heading: headings::SAME_INSTALLED_HEADING.to_owned(),
                                body: format!(
                                    "這台電腦已經安裝善解輸入法 {}。\r\n你可以修復缺失或損毀的檔案，或從這台電腦解除安裝。",
                                    cfg.bundled_version.display()
                                ),
                                product_code,
                            },
                            None,
                        )
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum StartOp {
    SetupInstall,
    SetupUpgrade,
    SetupRepair,
    MaintainRepair { product_code: String },
    Uninstall { product_code: String, keep_settings: bool, keep_memory: bool },
}

impl StartOp {
    fn kind(&self) -> OperationKind {
        match self {
            Self::SetupInstall => OperationKind::Install,
            Self::SetupUpgrade => OperationKind::Upgrade,
            Self::SetupRepair | Self::MaintainRepair { .. } => OperationKind::Repair,
            Self::Uninstall { .. } => OperationKind::Uninstall,
        }
    }
}

fn page_texts(page: &Page, bundled_ver: &str) -> (String, String) {
    match page {
        Page::WelcomeInstall { .. } => (
            headings::welcome_install_heading(bundled_ver),
            "開源的 Windows 注音輸入法，將安裝給這台電腦的所有使用者。".to_owned(),
        ),
        Page::WelcomeUpgrade { installed_ver, .. } => (
            headings::welcome_upgrade_heading(bundled_ver),
            format!("目前已安裝版本 {installed_ver}。\r\n更新過程會保留原有的設定、選字記憶與自訂詞。"),
        ),
        Page::WelcomeMaintain { heading, body, .. } => (heading.clone(), body.clone()),
        Page::NewerInstalled { installed_ver } => (
            headings::NEWER_INSTALLED_HEADING.to_owned(),
            format!("這台電腦目前已安裝善解輸入法 {installed_ver}，較這個安裝程式（{bundled_ver}）更新。\r\n不支援降級安裝；如需改回舊版，請先解除安裝現有版本。"),
        ),
        Page::NotInstalledNotice => (
            headings::NOT_INSTALLED_HEADING.to_owned(),
            "這台電腦目前沒有安裝善解輸入法。".to_owned(),
        ),
        Page::UninstallConfirm { .. } => (
            headings::UNINSTALL_CONFIRM_HEADING.to_owned(),
            "將從這台電腦移除善解輸入法與輸入法登錄項目。請選擇要保留的個人資料：".to_owned(),
        ),
        Page::Progress { op, is_rollback, cancel_pending, .. } => (
            op.progress_heading().to_owned(),
            if *cancel_pending {
                "正在取消並還原先前的狀態…".to_owned()
            } else {
                op.progress_status(*is_rollback).to_owned()
            },
        ),
        Page::Finish { op, reboot_required } => (
            op.finish_heading().to_owned(),
            if *reboot_required {
                op.finish_body_reboot().to_owned()
            } else {
                op.finish_body().to_owned()
            },
        ),
        Page::Error { display, .. } => (display.heading.to_owned(), display.summary.to_owned()),
    }
}

fn target_window_height_dip(page: &Page) -> i32 {
    if page.is_expanded() {
        WINDOW_HEIGHT_DIP + DETAILS_EXPANDED_EXTRA_DIP
    } else {
        WINDOW_HEIGHT_DIP
    }
}

fn resize_window_keep_top(hwnd: HWND, dpi: u32, client_w_dip: i32, client_h_dip: i32) {
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: theme::scale_dip(client_w_dip, dpi),
        bottom: theme::scale_dip(client_h_dip, dpi),
    };
    // SAFETY: computes window frame size for the exact DIP client rect while keeping top-left pinned.
    unsafe {
        AdjustWindowRectExForDpi(&mut rc, style, 0, 0, dpi);
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            w,
            h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn destroy_children_outside_borrow(parent: HWND) {
    let handles: Vec<HWND> = UI.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|s| {
                s.progress_marquee = false;
                s.children.drain(..).map(|(_, h)| h).collect()
            })
            .unwrap_or_default()
    });
    for h in handles {
        if !h.is_null() {
            // SAFETY: child control owned by our main window; no UI RefCell borrow is held.
            unsafe {
                if IsWindow(h) != 0 {
                    DestroyWindow(h);
                }
            }
        }
    }
    // Defensive sweep: ensure no untracked child HWND survives a page change.
    if !parent.is_null() {
        unsafe extern "system" fn collect_child(child: HWND, lparam: LPARAM) -> BOOL {
            let out = &mut *(lparam as *mut Vec<HWND>);
            out.push(child);
            1
        }
        let mut leftovers: Vec<HWND> = Vec::new();
        // SAFETY: `leftovers` outlives the synchronous `EnumChildWindows` call.
        unsafe {
            if IsWindow(parent) != 0 {
                EnumChildWindows(
                    parent,
                    Some(collect_child),
                    (&mut leftovers as *mut Vec<HWND>) as LPARAM,
                );
            }
        }
        for h in leftovers {
            // SAFETY: guard with IsWindow because destroying a child destroys any descendants.
            unsafe {
                if IsWindow(h) != 0 {
                    DestroyWindow(h);
                }
            }
        }
    }
}

fn create_child(
    hinst: HINSTANCE,
    parent: HWND,
    class_w: *const u16,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: HFONT,
) -> HWND {
    let text_w = wide_nul(text);
    // SAFETY: creates Win32 child control with no UI RefCell borrow held.
    unsafe {
        let hwnd = CreateWindowExW(
            ex_style,
            class_w,
            text_w.as_ptr(),
            style,
            x,
            y,
            w,
            h,
            parent,
            id as HMENU,
            hinst,
            std::ptr::null(),
        );
        if !hwnd.is_null() && !font.is_null() {
            SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1 as LPARAM);
        }
        hwnd
    }
}

fn role_id(r: Role) -> usize {
    match r {
        Role::Primary => ID_BTN_PRIMARY,
        Role::Secondary => ID_BTN_SECONDARY,
        Role::Tertiary => ID_BTN_TERTIARY,
        Role::Disclosure => ID_BTN_DISCLOSURE,
        Role::CopyError => ID_BTN_COPY_ERR,
        Role::KeepSettings => ID_CHK_KEEP_SETTINGS,
        Role::KeepMemory => ID_CHK_KEEP_MEMORY,
    }
}

fn id_role(id: usize) -> Option<Role> {
    [
        Role::Primary,
        Role::Secondary,
        Role::Tertiary,
        Role::Disclosure,
        Role::CopyError,
        Role::KeepSettings,
        Role::KeepMemory,
    ]
    .into_iter()
    .find(|&r| role_id(r) == id)
}

/// Role of the control that currently has keyboard focus (None when focus is elsewhere).
fn focused_role() -> Option<Role> {
    // SAFETY: plain query of the calling thread's focus window.
    let f = unsafe { GetFocus() };
    if f.is_null() {
        return None;
    }
    UI.with(|cell| {
        let g = cell.borrow();
        let st = g.as_ref()?;
        st.children.iter().find(|&&(_, h)| h == f).and_then(|&(id, _)| id_role(id))
    })
}

/// Presses the control with this role (BM_CLICK keeps the normal WM_COMMAND path). Returns whether it existed.
fn click_role(r: Role) -> bool {
    let h = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|st| st.children.iter().find(|&&(id, _)| id == role_id(r)).map(|&(_, h)| h))
    });
    match h {
        Some(h) if !h.is_null() => {
            // SAFETY: live child button; no UI RefCell borrow held (BM_CLICK dispatches WM_COMMAND synchronously).
            unsafe { SendMessageW(h, BM_CLICK, 0, 0) };
            true
        }
        _ => false,
    }
}

fn child_by_id(id: usize) -> Option<HWND> {
    UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|st| st.children.iter().find(|&&(cid, _)| cid == id).map(|&(_, h)| h))
    })
}

/// A plain top-level window (unlike a dialog, whose `DefDlgProc` does this) never initialises the keyboard-cue
/// state, so every child starts with focus rectangles shown even after a mouse launch. `UIS_INITIALIZE` lets the
/// system pick from the last input device and the "show keyboard cues" setting; Tab / Alt later clear
/// `UISF_HIDEFOCUS` (`IsDialogMessageW` sends `WM_CHANGEUISTATE` to the window, `DefWindowProc` forwards it as
/// `WM_UPDATEUISTATE` to every child, which repaints).
fn init_ui_state(hwnd: HWND) {
    // SAFETY: plain message to our own window; `MAKEWPARAM(UIS_INITIALIZE, 0)` = `UIS_INITIALIZE`.
    unsafe { SendMessageW(hwnd, WM_CHANGEUISTATE, UIS_INITIALIZE as usize, 0) };
}

/// Controls created after `init_ui_state` (page changes) copy the window's current keyboard-cue state explicitly,
/// so they never start with a different state than the controls already on screen.
fn sync_ui_state(parent: HWND, child: HWND) {
    // SAFETY: `parent` / `child` are live windows of this thread.
    unsafe {
        let st = SendMessageW(parent, WM_QUERYUISTATE, 0, 0) as u32;
        for flag in [UISF_HIDEFOCUS, UISF_HIDEACCEL] {
            let action = if st & flag != 0 { UIS_SET } else { UIS_CLEAR };
            SendMessageW(child, WM_UPDATEUISTATE, (action | (flag << 16)) as usize, 0);
        }
    }
}

/// WM_ACTIVATE. Deactivation remembers which of our controls had focus; activation puts focus back on it (see
/// `progress::activation_focus`), which also covers the first activation and a closed `MessageBoxW`. `DefWindowProc`
/// would otherwise move focus to the window itself. True = handled (caller returns 0).
fn handle_activate(hwnd: HWND, wparam: WPARAM) -> bool {
    if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
        // SAFETY: plain focus query on the UI thread.
        let f = unsafe { GetFocus() };
        // SAFETY: `hwnd` is our live window.
        let ours = !f.is_null() && unsafe { IsChild(hwnd, f) } != 0;
        UI.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.saved_focus = if ours {
                    st.children.iter().find(|&&(_, h)| h == f).map(|&(id, _)| id)
                } else {
                    None
                };
            }
        });
        return true;
    }
    if (wparam >> 16) & 0xFFFF != 0 {
        return true; // activated while minimised: leave focus alone (as DefWindowProc does)
    }
    let Some((saved, initial)) = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|st| (st.saved_focus, st.page.kind().initial_focus().map(role_id)))
    }) else {
        return false;
    };
    // SAFETY: visibility / enabled queries on a live child.
    let usable = saved
        .and_then(child_by_id)
        .is_some_and(|h| unsafe { IsWindowVisible(h) != 0 && IsWindowEnabled(h) != 0 });
    match progress::activation_focus(saved, usable, initial).and_then(child_by_id) {
        Some(h) => {
            // SAFETY: focuses a live child of the main window; no UI RefCell borrow is held.
            unsafe { SetFocus(h) };
            true
        }
        None => false,
    }
}

/// Original window procedure of the (single) error-code box, kept for `detail_edit_proc`.
static DETAIL_EDIT_PREV_PROC: AtomicIsize = AtomicIsize::new(0);

/// The read-only multi-line error-code box must not swallow Tab: otherwise a keyboard user who tabs into it to select
/// the text cannot tab out again (the main window is not a dialog, so nothing handles the Tab the box keeps).
/// Reporting only arrows / chars / select-all-on-focus lets `IsDialogMessageW` own Tab and Shift+Tab, while arrows
/// still scroll the text and Tab focus still selects it all for copying. Everything else is the stock EDIT behaviour.
unsafe extern "system" fn detail_edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_GETDLGCODE {
        return (DLGC_HASSETSEL | DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT;
    }
    let prev = DETAIL_EDIT_PREV_PROC.load(Ordering::Acquire);
    // SAFETY: `prev` is the EDIT class's own window procedure, stored before this one was installed.
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), hwnd, msg, wparam, lparam) }
}

fn subclass_detail_edit(ed: HWND) {
    if ed.is_null() {
        return;
    }
    // SAFETY: subclasses a window of this thread; the original procedure is stored before the new one is installed
    // (the UI thread dispatches no message in between).
    unsafe {
        let prev = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(ed, GWLP_WNDPROC);
        DETAIL_EDIT_PREV_PROC.store(prev, Ordering::Release);
        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(ed, GWLP_WNDPROC, detail_edit_proc as *const () as isize);
    }
}

/// Enter / Esc for the current page (see `PageKind::enter_target` / `esc_action`). True = key consumed.
fn handle_page_key(vk: u16, hwnd: HWND) -> bool {
    let Some(kind) = UI.with(|cell| cell.borrow().as_ref().map(|st| st.page.kind())) else {
        return false;
    };
    if vk == VK_ESCAPE {
        match kind.esc_action() {
            EscAction::Click(r) => click_role(r),
            EscAction::CloseWindow => {
                // SAFETY: routes through the normal close path (which asks for confirmation mid-operation).
                unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                true
            }
            EscAction::Nothing => false,
        }
    } else {
        kind.enter_target(focused_role()).is_some_and(click_role)
    }
}

fn is_valid_dpi(dpi: u32) -> bool {
    (48..=960).contains(&dpi)
}

fn rects_equal(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn progress_status_text_rect(client: &RECT, dpi: u32) -> RECT {
    let sc = |d: i32| theme::scale_dip(d, dpi);
    let margin = sc(MARGIN_DIP);
    let content_w = (client.right - client.left - 2 * margin).max(sc(200));
    let body_y = sc(VERTICAL_INSET_DIP + 18 + AFTER_INDICATOR_DIP + 42 + ROW_GAP_DIP);
    let bar_y = sc(VERTICAL_INSET_DIP + 18 + AFTER_INDICATOR_DIP + 42 + ROW_GAP_DIP + 32);
    RECT {
        left: margin,
        top: body_y,
        right: margin + content_w,
        bottom: bar_y,
    }
}

fn compute_control_rects(
    page: &Page,
    cw: i32,
    ch: i32,
    dpi: u32,
    is_medium: bool,
) -> Vec<(usize, i32, i32, i32, i32)> {
    let sc = |d: i32| theme::scale_dip(d, dpi);
    let margin = sc(MARGIN_DIP);
    let btn_h = sc(BUTTON_HEIGHT_DIP);
    let btn_gap = sc(BUTTON_GAP_DIP);
    let bottom_y = ch - sc(VERTICAL_INSET_DIP) - btn_h;
    let content_w = (cw - 2 * margin).max(sc(200));
    let body_end_y_dip =
        VERTICAL_INSET_DIP + 18 + AFTER_INDICATOR_DIP + SEAL_SIZE_DIP + ROW_GAP_DIP + 54;

    let mut out = Vec::new();
    let push_btn_row = |out: &mut Vec<(usize, i32, i32, i32, i32)>, items: &[(usize, i32)]| {
        let total: i32 =
            items.iter().map(|&(_, w)| sc(w)).sum::<i32>() + btn_gap * (items.len() as i32 - 1);
        let mut x = cw - margin - total;
        for &(id, w_dip) in items {
            let bw = sc(w_dip);
            out.push((id, x, bottom_y, bw, btn_h));
            x += bw + btn_gap;
        }
    };

    match page {
        Page::WelcomeInstall { .. } => {
            out.push((ID_BTN_DISCLOSURE, margin, sc(body_end_y_dip), sc(104), sc(24)));
            push_btn_row(&mut out, &[(ID_BTN_SECONDARY, 84), (ID_BTN_PRIMARY, 92)]);
        }
        Page::WelcomeUpgrade { .. } => {
            out.push((
                ID_BTN_DISCLOSURE,
                margin,
                sc(body_end_y_dip + 12),
                sc(104),
                sc(24),
            ));
            push_btn_row(&mut out, &[(ID_BTN_SECONDARY, 84), (ID_BTN_PRIMARY, 92)]);
        }
        Page::WelcomeMaintain { .. } => {
            push_btn_row(
                &mut out,
                &[
                    (ID_BTN_TERTIARY, 84),
                    (ID_BTN_SECONDARY, 96),
                    (ID_BTN_PRIMARY, 92),
                ],
            );
        }
        Page::NewerInstalled { .. } | Page::NotInstalledNotice => {
            push_btn_row(&mut out, &[(ID_BTN_PRIMARY, 92)]);
        }
        Page::UninstallConfirm { .. } => {
            let chk_y = sc(body_end_y_dip + 6);
            out.push((ID_CHK_KEEP_SETTINGS, margin, chk_y, content_w, sc(24)));
            out.push((ID_CHK_KEEP_MEMORY, margin, chk_y + sc(30), content_w, sc(24)));
            push_btn_row(&mut out, &[(ID_BTN_SECONDARY, 84), (ID_BTN_PRIMARY, 96)]);
        }
        Page::Progress { .. } => {
            let bar_y = sc(VERTICAL_INSET_DIP + 18 + AFTER_INDICATOR_DIP + 42 + ROW_GAP_DIP + 32);
            out.push((ID_PROGRESS_BAR, margin, bar_y, content_w, sc(PROGRESS_HEIGHT_DIP)));
        }
        Page::Finish { op, .. } => {
            let show_lang_btn =
                matches!(op, OperationKind::Install | OperationKind::Upgrade) && is_medium;
            if show_lang_btn {
                push_btn_row(&mut out, &[(ID_BTN_SECONDARY, 124), (ID_BTN_PRIMARY, 92)]);
            } else {
                push_btn_row(&mut out, &[(ID_BTN_PRIMARY, 92)]);
            }
        }
        Page::Error { .. } => {
            let box_y = sc(VERTICAL_INSET_DIP + 18 + AFTER_INDICATOR_DIP + 42 + ROW_GAP_DIP + 56);
            let box_h = sc(DETAIL_HEIGHT_DIP);
            out.push((ID_DETAIL_EDIT, margin, box_y, content_w, box_h));
            out.push((
                ID_BTN_COPY_ERR,
                margin,
                box_y + box_h + sc(ROW_GAP_DIP),
                sc(118),
                btn_h,
            ));
            push_btn_row(&mut out, &[(ID_BTN_PRIMARY, 92)]);
        }
    }
    out
}

enum LayoutStep {
    Dpi(u32, Option<RECT>, HWND, u32),
    Rebuild,
    Relayout,
}

fn rebuild_page_controls() {
    UI.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.pending_rebuild = true;
        }
    });
    run_layout_convergence();
}

#[allow(dead_code)]
fn relayout_page_controls() {
    UI.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.pending_relayout = true;
        }
    });
    run_layout_convergence();
}

fn run_layout_convergence() {
    let Some(_busy) = LayoutBusyGuard::try_acquire() else {
        return;
    };

    let mut did_work = false;
    loop {
        let step = UI.with(|cell| {
            let mut g = cell.borrow_mut();
            let st = g.as_mut()?;
            if let Some((new_dpi, suggested)) = st.pending_dpi.take() {
                return Some(LayoutStep::Dpi(new_dpi, suggested, st.hwnd, st.dpi));
            }
            if st.pending_rebuild {
                st.pending_rebuild = false;
                st.pending_relayout = false;
                return Some(LayoutStep::Rebuild);
            }
            if st.pending_relayout {
                st.pending_relayout = false;
                return Some(LayoutStep::Relayout);
            }
            None
        });

        let Some(step) = step else {
            break;
        };

        match step {
            LayoutStep::Dpi(new_dpi, suggested, hwnd, cur_dpi) => {
                if !is_valid_dpi(new_dpi) {
                    continue;
                }
                let mut cur_rect = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                // SAFETY: queries current window rectangle of live window.
                let has_rect =
                    !hwnd.is_null() && unsafe { GetWindowRect(hwnd, &mut cur_rect) != 0 };
                if new_dpi == cur_dpi {
                    match suggested {
                        None => continue,
                        Some(r) if has_rect && rects_equal(cur_rect, r) => continue,
                        Some(_) => {}
                    }
                }

                let page_for_resize = if new_dpi != cur_dpi {
                    let meta = UI.with(|cell| {
                        cell.borrow().as_ref().map(|st| {
                            (
                                st.hinst,
                                st.title_face,
                                st.title_outline_only,
                                st.page.clone(),
                            )
                        })
                    });
                    let Some((hinst, title_face, title_outline_only, page)) = meta else {
                        continue;
                    };
                    let new_fonts = Fonts::create(new_dpi, title_face, title_outline_only);
                    // SAFETY: loads an unshared DPI-sized icon handle owned by `UiState`.
                    let new_icon = unsafe { load_header_icon(hinst, new_dpi) };
                    UI.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            st.dpi = new_dpi;
                            let old_fonts = std::mem::replace(&mut st.fonts, new_fonts);
                            st.retire_fonts(old_fonts);
                            let old_icon = std::mem::replace(&mut st.header_icon, new_icon);
                            st.retire_header_icon(old_icon);
                            st.pending_relayout = true;
                        }
                    });
                    Some(page)
                } else {
                    UI.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            st.pending_relayout = true;
                        }
                    });
                    None
                };

                if !hwnd.is_null() {
                    if let Some(r) = suggested.filter(|r| r.right > r.left && r.bottom > r.top) {
                        // SAFETY: apply OS-suggested window rect directly (NO SWP_NOMOVE).
                        unsafe {
                            SetWindowPos(
                                hwnd,
                                std::ptr::null_mut(),
                                r.left,
                                r.top,
                                r.right - r.left,
                                r.bottom - r.top,
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                    } else if let Some(page) = page_for_resize {
                        resize_window_keep_top(
                            hwnd,
                            new_dpi,
                            WINDOW_WIDTH_DIP,
                            target_window_height_dip(&page),
                        );
                    }
                }
                did_work = true;
            }
            LayoutStep::Rebuild => {
                rebuild_page_controls_inner();
                did_work = true;
            }
            LayoutStep::Relayout => {
                relayout_page_controls_inner();
                did_work = true;
            }
        }
    }

    if did_work {
        let hwnd = UI.with(|cell| cell.borrow().as_ref().map(|st| st.hwnd));
        if let Some(h) = hwnd.filter(|h| !h.is_null()) {
            // SAFETY: single non-erasing repaint once convergence finishes.
            unsafe { InvalidateRect(h, std::ptr::null(), 0) };
        }
    }

    // Drain retired GDI objects only after every live control holds the final fonts/icons.
    drain_retired_gdi_outside_borrow();
}

fn relayout_page_controls_inner() {
    let snapshot = UI.with(|cell| {
        cell.borrow().as_ref().map(|s| {
            (
                s.hwnd,
                s.dpi,
                s.page.clone(),
                s.fonts.small,
                s.fonts.detail,
                s.cfg.facts.is_plain_medium_user(),
                s.children.clone(),
            )
        })
    });
    let Some((hwnd, dpi, page, small_font, detail_font, is_medium, children)) = snapshot else {
        return;
    };
    if hwnd.is_null() {
        return;
    }

    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: queries client rectangle of live window.
    unsafe { GetClientRect(hwnd, &mut client) };
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let rects = compute_control_rects(&page, cw, ch, dpi, is_medium);

    let mut updates: Vec<(usize, HWND, i32, i32, i32, i32)> = Vec::new();
    for (id, h) in children {
        if h.is_null() || unsafe { IsWindow(h) == 0 } {
            continue;
        }
        if let Some(&(_, x, y, w, bh)) = rects.iter().find(|&&(rid, _, _, _, _)| rid == id) {
            updates.push((id, h, x, y, w, bh));
        }
    }

    if !updates.is_empty() {
        // SAFETY: batch-repositions existing child controls without destroying or recreating them.
        let mut hdwp = unsafe { BeginDeferWindowPos(updates.len() as i32) };
        if !hdwp.is_null() {
            for &(_, h, x, y, w, bh) in &updates {
                hdwp = unsafe {
                    DeferWindowPos(
                        hdwp,
                        h,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        bh,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                if hdwp.is_null() {
                    break;
                }
            }
        }
        if !hdwp.is_null() {
            // SAFETY: valid HDWP containing all deferred child updates.
            unsafe { EndDeferWindowPos(hdwp) };
        } else {
            for &(_, h, x, y, w, bh) in &updates {
                // SAFETY: fallback per-control resize/move when DeferWindowPos is unavailable.
                unsafe {
                    SetWindowPos(
                        h,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        bh,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    for (id, h, _, _, _, _) in updates {
        if id == ID_PROGRESS_BAR {
            continue;
        }
        let font = if id == ID_DETAIL_EDIT {
            detail_font
        } else {
            small_font
        };
        if !font.is_null() {
            // SAFETY: updates font on live BUTTON/EDIT control; repaint queued without erasing bg.
            unsafe {
                SendMessageW(h, WM_SETFONT, font as WPARAM, 0);
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
    }
}

fn rebuild_page_controls_inner() {
    // Keep focus on the same control when only the page's contents change (e.g. the details disclosure).
    let prev = UI
        .with(|cell| cell.borrow().as_ref().map(|st| st.focus_kind))
        .flatten();
    let prev_role = focused_role();

    let snapshot = UI.with(|cell| {
        cell.borrow().as_ref().map(|s| {
            (
                s.hwnd,
                s.hinst,
                s.dpi,
                s.page.clone(),
                s.fonts.small,
                s.fonts.detail,
                s.cfg.facts.is_plain_medium_user(),
            )
        })
    });
    let Some((hwnd, hinst, dpi, page, small_font, detail_font, is_medium)) = snapshot else {
        return;
    };

    let redraw_guard = RedrawGuard::suspend(hwnd);
    destroy_children_outside_borrow(hwnd);

    let want_h_dip = target_window_height_dip(&page);
    resize_window_keep_top(hwnd, dpi, WINDOW_WIDTH_DIP, want_h_dip);

    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: queries client rectangle of live window.
    unsafe { GetClientRect(hwnd, &mut client) };
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let rects = compute_control_rects(&page, cw, ch, dpi, is_medium);
    let rect_of = |target_id: usize| -> (i32, i32, i32, i32) {
        rects
            .iter()
            .find(|&&(id, _, _, _, _)| id == target_id)
            .map(|&(_, x, y, w, h)| (x, y, w, h))
            .unwrap_or((0, 0, 0, 0))
    };

    let btn_cls = wide_nul("BUTTON");
    let edit_cls = wide_nul("EDIT");

    let mut created: Vec<(usize, HWND)> = Vec::new();
    let add_btn_row = |out: &mut Vec<(usize, HWND)>, items: &[(usize, &str)]| {
        // Created left-to-right (hidden) so Tab (z-)order matches visual order before showing.
        for &(id, label) in items {
            let (x, y, bw, bh) = rect_of(id);
            let h = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                label,
                WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                x,
                y,
                bw,
                bh,
                id,
                small_font,
            );
            out.push((id, h));
        }
    };

    match &page {
        Page::WelcomeInstall { expanded } => {
            let disc_label = if *expanded { "v 詳細資訊" } else { "> 詳細資訊" };
            let (x, y, w, h) = rect_of(ID_BTN_DISCLOSURE);
            let dh = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                disc_label,
                WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                x,
                y,
                w,
                h,
                ID_BTN_DISCLOSURE,
                small_font,
            );
            created.push((ID_BTN_DISCLOSURE, dh));
            add_btn_row(&mut created, &[(ID_BTN_SECONDARY, "取消"), (ID_BTN_PRIMARY, "安裝")]);
        }
        Page::WelcomeUpgrade { expanded, .. } => {
            let disc_label = if *expanded { "v 詳細資訊" } else { "> 詳細資訊" };
            let (x, y, w, h) = rect_of(ID_BTN_DISCLOSURE);
            let dh = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                disc_label,
                WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                x,
                y,
                w,
                h,
                ID_BTN_DISCLOSURE,
                small_font,
            );
            created.push((ID_BTN_DISCLOSURE, dh));
            add_btn_row(&mut created, &[(ID_BTN_SECONDARY, "取消"), (ID_BTN_PRIMARY, "更新")]);
        }
        Page::WelcomeMaintain { .. } => {
            add_btn_row(
                &mut created,
                &[
                    (ID_BTN_TERTIARY, "取消"),
                    (ID_BTN_SECONDARY, "解除安裝"),
                    (ID_BTN_PRIMARY, "修復"),
                ],
            );
        }
        Page::NewerInstalled { .. } | Page::NotInstalledNotice => {
            add_btn_row(&mut created, &[(ID_BTN_PRIMARY, "關閉")]);
        }
        Page::UninstallConfirm {
            can_back,
            keep_settings,
            keep_memory,
            ..
        } => {
            let (x1, y1, w1, h1) = rect_of(ID_CHK_KEEP_SETTINGS);
            let chk1 = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                "保留設定",
                WS_CHILD | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                0,
                x1,
                y1,
                w1,
                h1,
                ID_CHK_KEEP_SETTINGS,
                small_font,
            );
            let (x2, y2, w2, h2) = rect_of(ID_CHK_KEEP_MEMORY);
            let chk2 = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                crate::KEEP_MEMORY_LABEL,
                WS_CHILD | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                0,
                x2,
                y2,
                w2,
                h2,
                ID_CHK_KEEP_MEMORY,
                small_font,
            );
            // SAFETY: sets checkbox initial checked states (both default true = fail-closed).
            unsafe {
                if !chk1.is_null() {
                    SendMessageW(
                        chk1,
                        BM_SETCHECK,
                        if *keep_settings { BST_CHECKED as usize } else { 0 },
                        0,
                    );
                }
                if !chk2.is_null() {
                    SendMessageW(
                        chk2,
                        BM_SETCHECK,
                        if *keep_memory { BST_CHECKED as usize } else { 0 },
                        0,
                    );
                }
            }
            created.push((ID_CHK_KEEP_SETTINGS, chk1));
            created.push((ID_CHK_KEEP_MEMORY, chk2));
            let back_label = if *can_back { "返回" } else { "取消" };
            add_btn_row(
                &mut created,
                &[(ID_BTN_SECONDARY, back_label), (ID_BTN_PRIMARY, "解除安裝")],
            );
        }
        Page::Progress { percent, .. } => {
            let (x, y, w, h) = rect_of(ID_PROGRESS_BAR);
            let style = WS_CHILD | PBS_SMOOTH | if percent.is_none() { PBS_MARQUEE } else { 0 };
            let pb = create_child(
                hinst,
                hwnd,
                PROGRESS_CLASSW,
                "",
                style,
                0,
                x,
                y,
                w,
                h,
                ID_PROGRESS_BAR,
                std::ptr::null_mut(),
            );
            if !pb.is_null() {
                sys_win::apply_window_theme(pb, "Explorer");
                // SAFETY: initializes progress bar range/marquee.
                unsafe {
                    if let Some(p) = percent {
                        SendMessageW(pb, PBM_SETRANGE32, 0, 100);
                        SendMessageW(pb, PBM_SETPOS, *p as usize, 0);
                    } else {
                        SendMessageW(pb, PBM_SETMARQUEE, 1, 30);
                    }
                }
            }
            created.push((ID_PROGRESS_BAR, pb));
        }
        Page::Finish { op, .. } => {
            let show_lang_btn =
                matches!(op, OperationKind::Install | OperationKind::Upgrade) && is_medium;
            if show_lang_btn {
                add_btn_row(
                    &mut created,
                    &[(ID_BTN_SECONDARY, "打開語言設定"), (ID_BTN_PRIMARY, "完成")],
                );
            } else {
                add_btn_row(&mut created, &[(ID_BTN_PRIMARY, "完成")]);
            }
        }
        Page::Error {
            display, copied, ..
        } => {
            let (ex, ey, ew, eh) = rect_of(ID_DETAIL_EDIT);
            let ed = create_child(
                hinst,
                hwnd,
                edit_cls.as_ptr(),
                &display.detail_code_only,
                WS_CHILD
                    | WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | ES_MULTILINE as u32
                    | ES_READONLY as u32,
                0,
                ex,
                ey,
                ew,
                eh,
                ID_DETAIL_EDIT,
                detail_font,
            );
            subclass_detail_edit(ed);
            created.push((ID_DETAIL_EDIT, ed));

            let copy_label = if *copied { "已拷貝" } else { "拷貝錯誤代碼" };
            let (cx, cy, cw_btn, ch_btn) = rect_of(ID_BTN_COPY_ERR);
            let copy_btn = create_child(
                hinst,
                hwnd,
                btn_cls.as_ptr(),
                copy_label,
                WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                cx,
                cy,
                cw_btn,
                ch_btn,
                ID_BTN_COPY_ERR,
                small_font,
            );
            created.push((ID_BTN_COPY_ERR, copy_btn));
            add_btn_row(&mut created, &[(ID_BTN_PRIMARY, "完成")]);
        }
    }

    let is_marquee = matches!(page, Page::Progress { percent: None, .. });
    let kind = page.kind();
    let focus_role = match prev_role {
        Some(r) if prev == Some(kind) && created.iter().any(|&(id, _)| id == role_id(r)) => Some(r),
        _ => kind.initial_focus(),
    };
    let focus_h = focus_role
        .and_then(|r| created.iter().find(|&&(id, _)| id == role_id(r)).map(|&(_, h)| h));
    let to_show: Vec<HWND> = created.iter().map(|&(_, h)| h).collect();
    let initial_progress_status = match &page {
        Page::Progress {
            op,
            is_rollback,
            cancel_pending,
            ..
        } => Some(if *cancel_pending {
            "正在取消並還原先前的狀態…".to_owned()
        } else {
            op.progress_status(*is_rollback).to_owned()
        }),
        _ => None,
    };

    // Track ALL created child handles in `st.children` before syncing state or revealing them.
    UI.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.saved_focus = None;
            st.children = created;
            st.progress_marquee = is_marquee;
            st.focus_kind = Some(kind);
            st.last_progress_status = initial_progress_status;
        }
    });
    for &h in &to_show {
        if !h.is_null() {
            sync_ui_state(hwnd, h);
        }
    }
    drop(redraw_guard);
    for h in to_show {
        if !h.is_null() {
            // SAFETY: reveal tracked child after batch creation completes.
            unsafe { ShowWindow(h, SW_SHOW) };
        }
    }
    if let Some(h) = focus_h.filter(|h| !h.is_null()) {
        // SAFETY: focuses a live visible child of the main window; no UI RefCell borrow is held.
        unsafe { SetFocus(h) };
    }
}

fn start_operation(start_op: StartOp) {
    let op_kind = start_op.kind();
    let cancel_flag = Arc::new(AtomicBool::new(false));

    let ctx = UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let st = g.as_mut()?;
        st.page = Page::Progress {
            op: op_kind,
            percent: None,
            is_rollback: false,
            cancel_pending: false,
        };
        st.cancel_flag = Some(Arc::clone(&cancel_flag));
        Some((
            st.hwnd as usize,
            st.cfg.mode,
            st.cfg.bundled_version,
            st.cfg.embedded_msi_sha256,
            st.cfg.test_fail,
            st.cfg.facts.clone(),
            st.window_title,
        ))
    });
    let Some((hwnd_raw, mode, bundled_version, embedded_sha, test_fail, facts, window_title)) = ctx else {
        return;
    };

    if let Ok(mut g) = PENDING_PROGRESS.lock() {
        *g = (None, false);
    }
    rebuild_page_controls();

    let self_exe_name = match mode {
        AppMode::Setup => "shanjie-setup.exe",
        AppMode::Maintain => "shanjie-maintain.exe",
    };

    // Allow the upcoming elevated consent prompt to take foreground (UI thread user action).
    // Do NOT call EnableWindow(hwnd, 0) so S10 WM_CLOSE cancel and window dragging keep working.
    let _ = sys_win::allow_set_foreground_any();

    let worker = std::thread::spawn(move || {
        let owner_hwnd = if hwnd_raw != 0 {
            Some(hwnd_raw as HWND)
        } else {
            None
        };
        let rc = guard::run(progress::ERROR_INSTALL_FAILURE_CODE, || {
            let api = match MsiApi::load() {
                Ok(a) => a,
                Err(code) => return code,
            };

            let make_callbacks = || {
                let cf = Arc::clone(&cancel_flag);
                UiCallbacks {
                    quiet: false,
                    self_exe_name,
                    self_window_title: window_title,
                    cancel_flag: cf,
                    on_progress: Box::new(move |pct, rollback| {
                        if let Ok(mut g) = PENDING_PROGRESS.lock() {
                            *g = (pct, rollback);
                        }
                        // SAFETY: posts notification to UI window.
                        unsafe {
                            PostMessageW(hwnd_raw as HWND, WM_APP_PROGRESS, 0, 0);
                        }
                    }),
                    on_files_in_use: Box::new(move |apps| {
                        if let Ok(mut g) = FILES_IN_USE_PROMPT.lock() {
                            *g = Some(apps.to_vec());
                        }
                        // SAFETY: synchronous SendMessageW lets the UI thread display the modal prompt cleanly.
                        let resp = unsafe { SendMessageW(hwnd_raw as HWND, WM_APP_FILES_IN_USE, 0, 0) };
                        resp as i32
                    }),
                }
            };

            match start_op {
                StartOp::SetupInstall | StartOp::SetupUpgrade => {
                    let Some(expected) = embedded_sha else {
                        return progress::ERR_EXTRACT_RESOURCE_MISSING;
                    };
                    let extracted = match extract::extract_embedded_msi(
                        bundled_version,
                        &expected,
                        facts.elevated,
                        &facts.user_sid,
                        &facts.user_sid_str,
                    ) {
                        Ok(e) => e,
                        Err(code) => return code,
                    };
                    let props = cli::install_properties(test_fail);
                    // Re-grant foreground permission right before MSI spawns the UAC prompt.
                    let _ = sys_win::allow_set_foreground_any();
                    let code = api.install_msi(
                        extracted.msi_path_wide(),
                        props,
                        owner_hwnd,
                        make_callbacks(),
                    );
                    drop(extracted); // Explicitly ensure cleanup before signalling completion.
                    code
                }
                StartOp::SetupRepair => {
                    let Some(expected) = embedded_sha else {
                        return progress::ERR_EXTRACT_RESOURCE_MISSING;
                    };
                    let extracted = match extract::extract_embedded_msi(
                        bundled_version,
                        &expected,
                        facts.elevated,
                        &facts.user_sid,
                        &facts.user_sid_str,
                    ) {
                        Ok(e) => e,
                        Err(code) => return code,
                    };
                    let props = cli::setup_repair_properties(test_fail);
                    let _ = sys_win::allow_set_foreground_any();
                    let code = api.install_msi(
                        extracted.msi_path_wide(),
                        props,
                        owner_hwnd,
                        make_callbacks(),
                    );
                    drop(extracted);
                    code
                }
                StartOp::MaintainRepair { product_code } => {
                    let _ = sys_win::allow_set_foreground_any();
                    api.configure_product(
                        &product_code,
                        false,
                        cli::maintain_repair_properties(),
                        owner_hwnd,
                        make_callbacks(),
                    )
                }
                StartOp::Uninstall {
                    product_code,
                    keep_settings,
                    keep_memory,
                } => {
                    let _ = sys_win::allow_set_foreground_any();
                    api.configure_product(
                        &product_code,
                        true,
                        cli::uninstall_properties(keep_settings, keep_memory, test_fail),
                        owner_hwnd,
                        make_callbacks(),
                    )
                }
            }
        });

        if let Ok(mut g) = PENDING_OP_RESULT.lock() {
            *g = Some((op_kind, rc));
        }
        // SAFETY: notifies UI thread that MSI operation (and any rollback + temp cleanup) is fully finished.
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_OP_DONE, 0, 0);
        }
    });

    UI.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.worker = Some(worker);
        }
    });
}

fn handle_command(ctrl_id: usize, notify: u16) {
    if notify != BN_CLICKED as u16 {
        return;
    }
    enum Action {
        Close,
        ToggleDisclosure,
        Start(StartOp),
        GoUninstallConfirm { product_code: String, can_back: bool },
        GoBackToMaintain,
        ToggleCheck(usize),
        CopyError(String),
        OpenLangSettings,
        None,
    }

    let action = UI.with(|cell| {
        let g = cell.borrow();
        let Some(st) = g.as_ref() else { return Action::None };
        match (&st.page, ctrl_id) {
            (Page::WelcomeInstall { .. }, ID_BTN_DISCLOSURE)
            | (Page::WelcomeUpgrade { .. }, ID_BTN_DISCLOSURE) => Action::ToggleDisclosure,
            (Page::WelcomeInstall { .. }, ID_BTN_PRIMARY) => Action::Start(StartOp::SetupInstall),
            (Page::WelcomeUpgrade { .. }, ID_BTN_PRIMARY) => Action::Start(StartOp::SetupUpgrade),
            (Page::WelcomeInstall { .. } | Page::WelcomeUpgrade { .. }, ID_BTN_SECONDARY) => Action::Close,
            (Page::WelcomeMaintain { product_code, .. }, ID_BTN_PRIMARY) => {
                if st.cfg.mode == AppMode::Setup {
                    Action::Start(StartOp::SetupRepair)
                } else {
                    Action::Start(StartOp::MaintainRepair {
                        product_code: product_code.clone(),
                    })
                }
            }
            (Page::WelcomeMaintain { product_code, .. }, ID_BTN_SECONDARY) => Action::GoUninstallConfirm {
                product_code: product_code.clone(),
                can_back: true,
            },
            (Page::WelcomeMaintain { .. }, ID_BTN_TERTIARY) => Action::Close,
            (Page::NewerInstalled { .. } | Page::NotInstalledNotice | Page::Finish { .. } | Page::Error { .. }, ID_BTN_PRIMARY) => {
                Action::Close
            }
            (Page::Finish { .. }, ID_BTN_SECONDARY) => Action::OpenLangSettings,
            (Page::Error { display, .. }, ID_BTN_COPY_ERR) => Action::CopyError(display.detail_code_only.clone()),
            (
                Page::UninstallConfirm {
                    product_code,
                    keep_settings,
                    keep_memory,
                    ..
                },
                ID_BTN_PRIMARY,
            ) => Action::Start(StartOp::Uninstall {
                product_code: product_code.clone(),
                keep_settings: *keep_settings,
                keep_memory: *keep_memory,
            }),
            (Page::UninstallConfirm { can_back, .. }, ID_BTN_SECONDARY) => {
                if *can_back {
                    Action::GoBackToMaintain
                } else {
                    Action::Close
                }
            }
            (Page::UninstallConfirm { .. }, ID_CHK_KEEP_SETTINGS) => Action::ToggleCheck(ID_CHK_KEEP_SETTINGS),
            (Page::UninstallConfirm { .. }, ID_CHK_KEEP_MEMORY) => Action::ToggleCheck(ID_CHK_KEEP_MEMORY),
            _ => Action::None,
        }
    });

    match action {
        Action::None => {}
        Action::Close => {
            let hwnd = UI.with(|cell| cell.borrow().as_ref().map(|s| s.hwnd));
            if let Some(h) = hwnd {
                // SAFETY: closes main window.
                unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
            }
        }
        Action::ToggleDisclosure => {
            UI.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    match &mut st.page {
                        Page::WelcomeInstall { expanded } | Page::WelcomeUpgrade { expanded, .. } => {
                            *expanded = !*expanded;
                        }
                        _ => {}
                    }
                }
            });
            rebuild_page_controls();
        }
        Action::Start(op) => start_operation(op),
        Action::GoUninstallConfirm { product_code, can_back } => {
            UI.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.page = Page::UninstallConfirm {
                        product_code,
                        can_back,
                        keep_settings: true,
                        keep_memory: true,
                    };
                }
            });
            rebuild_page_controls();
        }
        Action::GoBackToMaintain => {
            UI.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    let (p, _) = compute_initial_page(&st.cfg, &st.installed_info);
                    st.page = p;
                }
            });
            rebuild_page_controls();
        }
        Action::ToggleCheck(id) => {
            let chk_hwnd = UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .and_then(|s| s.children.iter().find(|(cid, _)| *cid == id).map(|(_, h)| *h))
            });
            if let Some(h) = chk_hwnd {
                // SAFETY: reads checkbox state.
                let checked = unsafe { SendMessageW(h, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
                UI.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if let Page::UninstallConfirm {
                            keep_settings,
                            keep_memory,
                            ..
                        } = &mut st.page
                        {
                            if id == ID_CHK_KEEP_SETTINGS {
                                *keep_settings = checked;
                            } else if id == ID_CHK_KEEP_MEMORY {
                                *keep_memory = checked;
                            }
                        }
                    }
                });
            }
        }
        Action::CopyError(text) => {
            let hwnd = UI.with(|cell| cell.borrow().as_ref().map(|s| s.hwnd));
            if let Some(h) = hwnd {
                copy_to_clipboard(h, &text);
                UI.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if let Page::Error { copied, .. } = &mut st.page {
                            *copied = true;
                        }
                    }
                });
                let btn = UI.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|s| s.children.iter().find(|(cid, _)| *cid == ID_BTN_COPY_ERR).map(|(_, h)| *h))
                });
                if let Some(b) = btn {
                    let lbl = wide_nul("已拷貝");
                    // SAFETY: updates button label and repaints.
                    unsafe {
                        SetWindowTextW(b, lbl.as_ptr());
                        InvalidateRect(b, std::ptr::null(), 1);
                    }
                }
            }
        }
        Action::OpenLangSettings => {
            let info = UI.with(|cell| cell.borrow().as_ref().map(|s| (s.hwnd, s.cfg.facts.clone())));
            if let Some((hwnd, facts)) = info {
                let _ = sys_win::open_language_settings_if_medium(hwnd, &facts);
            }
        }
    }
}

fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let w = wide_nul(text);
    let byte_len = w.len() * std::mem::size_of::<u16>();
    // SAFETY: standard Win32 clipboard copy of UTF-16 NUL-terminated text.
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                    windows_sys::Win32::Foundation::GlobalFree(hmem);
                }
            } else {
                windows_sys::Win32::Foundation::GlobalFree(hmem);
            }
        }
        CloseClipboard();
    }
}

fn handle_progress_update() {
    let (pct, rollback) = PENDING_PROGRESS.lock().map(|g| *g).unwrap_or((None, false));
    let info = UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let st = g.as_mut()?;
        let (op, cancel_pending) = match &mut st.page {
            Page::Progress {
                op,
                percent,
                is_rollback,
                cancel_pending,
            } => {
                *percent = pct;
                *is_rollback = rollback;
                (*op, *cancel_pending)
            }
            _ => return None,
        };
        let pb = st
            .children
            .iter()
            .find(|(id, _)| *id == ID_PROGRESS_BAR)
            .map(|(_, h)| *h)?;
        let was_marquee = st.progress_marquee;
        if pct.is_some() {
            st.progress_marquee = false;
        }
        let status_text = if cancel_pending {
            "正在取消並還原先前的狀態…"
        } else {
            op.progress_status(rollback)
        };
        let status_changed = st.last_progress_status.as_deref() != Some(status_text);
        if status_changed {
            st.last_progress_status = Some(status_text.to_owned());
        }
        Some((st.hwnd, pb, was_marquee, st.dpi, status_changed))
    });
    let Some((hwnd, pb, was_marquee, dpi, status_changed)) = info else {
        return;
    };
    // SAFETY: updates Win32 progress bar outside RefCell borrow.
    unsafe {
        if let Some(p) = pct {
            if was_marquee {
                SendMessageW(pb, PBM_SETMARQUEE, 0, 0);
                // Clear PBS_MARQUEE style bit by setting range and pos.
                let style = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    pb,
                    windows_sys::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                );
                windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    pb,
                    windows_sys::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                    style & !(PBS_MARQUEE as isize),
                );
                SendMessageW(pb, PBM_SETRANGE32, 0, 100);
            }
            SendMessageW(pb, PBM_SETPOS, p as usize, 0);
        }
        if status_changed {
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetClientRect(hwnd, &mut client);
            let status_rc = progress_status_text_rect(&client, dpi);
            InvalidateRect(hwnd, &status_rc, 0);
        }
    }
}

fn handle_op_done() {
    let res = PENDING_OP_RESULT.lock().ok().and_then(|mut g| g.take());
    let worker = UI.with(|cell| {
        cell.borrow_mut().as_mut().and_then(|st| {
            st.cancel_flag = None;
            st.worker.take()
        })
    });
    if let Some(w) = worker {
        let _ = w.join();
    }
    let Some((op, code)) = res else { return };

    if progress::is_msi_success(code) {
        let reboot_required = code == ERROR_SUCCESS_REBOOT_REQUIRED_CODE;
        // S3: start shanjie-host.exe ONLY on install/upgrade/repair AND ONLY if plain Medium non-elevated user.
        if matches!(op, OperationKind::Install | OperationKind::Upgrade | OperationKind::Repair) {
            let facts = UI.with(|cell| cell.borrow().as_ref().map(|s| s.cfg.facts.clone()));
            if let Some(f) = facts {
                let _ = sys_win::launch_host_if_medium_user(&f);
            }
        }
        UI.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.page = Page::Finish { op, reboot_required };
            }
        });
    } else if code == ERROR_INSTALL_USEREXIT_CODE {
        UI.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.page = Page::Error {
                    op,
                    display: progress::format_error(op, code),
                    copied: false,
                };
            }
        });
    } else {
        UI.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.page = Page::Error {
                    op,
                    display: progress::format_error(op, code),
                    copied: false,
                };
            }
        });
    }
    rebuild_page_controls();
}

fn handle_files_in_use(hwnd: HWND) -> i32 {
    let apps = FILES_IN_USE_PROMPT
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .unwrap_or_default();
    if apps.is_empty() {
        return IDIGNORE;
    }
    let list = apps.join("\r\n• ");
    let msg = format!(
        "下列程式正在使用善解輸入法：\r\n\r\n• {list}\r\n\r\n請先關閉這些程式後按「重試」，或按「繼續」略過（程式重新開啟後會自動完成更新或清除），或按「取消」中止操作。"
    );
    let msg_w = wide_nul(&msg);
    let cap_w = wide_nul("檔案正在使用中");
    // SAFETY: modal native MessageBoxW owned by the main window on the UI thread; no RefCell borrow held.
    // MB_DEFBUTTON3 keeps the focus off 取消, matching the .msi path's Ignore-by-default behaviour (#439 review).
    let ans = unsafe {
        MessageBoxW(
            hwnd,
            msg_w.as_ptr(),
            cap_w.as_ptr(),
            MB_CANCELTRYCONTINUE | MB_ICONWARNING | MB_DEFBUTTON3,
        )
    };
    match ans {
        IDTRYAGAIN => IDRETRY,
        IDCONTINUE => IDIGNORE,
        _ => IDCANCEL,
    }
}

fn paint_header_icon(hdc: HDC, x: i32, y: i32, dpi: u32, icon: HICON) {
    if icon.is_null() {
        return;
    }
    let size = theme::scale_dip(SEAL_SIZE_DIP, dpi);
    // SAFETY: `icon` is a valid DPI-sized HICON owned by `UiState`.
    unsafe {
        DrawIconEx(hdc, x, y, icon, size, size, 0, std::ptr::null_mut(), DI_NORMAL);
    }
}

fn paint_step_indicator(hdc: HDC, x0: i32, y0: i32, dpi: u32, pal: &Palette, fonts: &Fonts, current: usize, step_mid: &str) {
    let dot = theme::scale_dip(STEP_DOT_SIZE_DIP, dpi);
    let dot_gap = theme::scale_dip(DOT_LABEL_SPACING_DIP, dpi);
    let item_gap = theme::scale_dip(INDICATOR_SPACING_DIP, dpi);
    let ring_w = theme::scale_dip(1, dpi).max(1);
    let mut x = x0;

    // SAFETY: standard GDI drawing with matched object cleanup.
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        for (idx, label) in [STEP_FIRST, step_mid, STEP_LAST].into_iter().enumerate() {
            let label_w = wide_nul(label);
            let font = if idx == current { fonts.small_bold } else { fonts.small };
            let old_f = SelectObject(hdc, font as HGDIOBJ);

            let mut calc = RECT { left: 0, top: 0, right: 200, bottom: 32 };
            DrawTextW(hdc, label_w.as_ptr(), -1, &mut calc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            let text_w = calc.right - calc.left;
            let text_h = calc.bottom - calc.top;
            let dot_y = y0 + (text_h - dot) / 2;

            if idx == current {
                let b = CreateSolidBrush(pal.seal);
                let old_b = SelectObject(hdc, b as HGDIOBJ);
                let old_p = SelectObject(hdc, GetStockObject(NULL_PEN));
                Ellipse(hdc, x, dot_y, x + dot + 1, dot_y + dot + 1);
                SelectObject(hdc, old_p);
                SelectObject(hdc, old_b);
                DeleteObject(b as HGDIOBJ);
            } else if idx < current {
                let b = CreateSolidBrush(pal.dot_done);
                let old_b = SelectObject(hdc, b as HGDIOBJ);
                let old_p = SelectObject(hdc, GetStockObject(NULL_PEN));
                Ellipse(hdc, x, dot_y, x + dot + 1, dot_y + dot + 1);
                SelectObject(hdc, old_p);
                SelectObject(hdc, old_b);
                DeleteObject(b as HGDIOBJ);
            } else {
                let p = CreatePen(PS_SOLID, ring_w, pal.dot_done);
                let old_b = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                let old_p = SelectObject(hdc, p as HGDIOBJ);
                Ellipse(hdc, x, dot_y, x + dot, dot_y + dot);
                SelectObject(hdc, old_p);
                SelectObject(hdc, old_b);
                DeleteObject(p as HGDIOBJ);
            }

            SetTextColor(hdc, if idx == current { pal.fg } else { pal.secondary });
            let mut trc = RECT {
                left: x + dot + dot_gap,
                top: y0,
                right: x + dot + dot_gap + text_w + 4,
                bottom: y0 + text_h + 2,
            };
            DrawTextW(hdc, label_w.as_ptr(), -1, &mut trc, DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(hdc, old_f);
            x = trc.right + item_gap;
        }
    }
}

fn paint_contents(hdc: HDC, client: &RECT, st: &UiState) {
    // SAFETY: caller provides a valid HDC and matching client rect.
    unsafe {
        FillRect(hdc, client, st.brushes.bg);
    }
    let dpi = st.dpi;
    let sc = |d: i32| theme::scale_dip(d, dpi);
    let margin = sc(MARGIN_DIP);
    let top_y = sc(VERTICAL_INSET_DIP);
    let content_w = (client.right - client.left - 2 * margin).max(sc(200));

    paint_step_indicator(
        hdc,
        margin,
        top_y,
        dpi,
        &st.palette,
        &st.fonts,
        st.page.step_index(),
        st.page.kind().step_label(),
    );

    let header_y = top_y + sc(18 + AFTER_INDICATOR_DIP);
    let (heading, body) = page_texts(&st.page, &st.cfg.bundled_version.display());
    let heading_w = wide_nul(&heading);
    let body_w = wide_nul(&body);

    let show_icon = st.page.shows_header_icon();
    let title_x = if show_icon {
        paint_header_icon(hdc, margin, header_y, dpi, st.header_icon);
        margin + sc(SEAL_SIZE_DIP + HEADER_GAP_DIP)
    } else {
        margin
    };
    let header_h = if show_icon {
        sc(SEAL_SIZE_DIP)
    } else {
        sc(42)
    };

    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, st.palette.fg);
        let old_f = SelectObject(hdc, st.fonts.title as HGDIOBJ);
        let mut hrc = RECT {
            left: title_x,
            top: header_y,
            right: margin + content_w,
            bottom: header_y + header_h,
        };
        DrawTextW(
            hdc,
            heading_w.as_ptr(),
            -1,
            &mut hrc,
            DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        let body_y = header_y + header_h + sc(ROW_GAP_DIP);
        SelectObject(hdc, st.fonts.body as HGDIOBJ);
        SetTextColor(hdc, st.palette.fg);
        let mut brc = RECT {
            left: margin,
            top: body_y,
            right: margin + content_w,
            bottom: client.bottom - sc(VERTICAL_INSET_DIP + BUTTON_HEIGHT_DIP + ROW_GAP_DIP),
        };
        DrawTextW(hdc, body_w.as_ptr(), -1, &mut brc, DT_WORDBREAK | DT_NOPREFIX);

        if st.page.is_expanded() {
            let det_y = sc(VERTICAL_INSET_DIP
                + 18
                + AFTER_INDICATOR_DIP
                + SEAL_SIZE_DIP
                + ROW_GAP_DIP
                + 94);
            let det_w = wide_nul(WELCOME_DETAILS_TEXT);
            SelectObject(hdc, st.fonts.small as HGDIOBJ);
            SetTextColor(hdc, st.palette.secondary);
            let mut drc = RECT {
                left: margin,
                top: det_y,
                right: margin + content_w,
                bottom: client.bottom - sc(VERTICAL_INSET_DIP + BUTTON_HEIGHT_DIP + ROW_GAP_DIP),
            };
            DrawTextW(hdc, det_w.as_ptr(), -1, &mut drc, DT_WORDBREAK | DT_NOPREFIX);
        }

        SelectObject(hdc, old_f);
    }
}

fn handle_paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: BeginPaint/EndPaint pair on WM_PAINT.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    UI.with(|cell| {
        let g = cell.borrow();
        let Some(st) = g.as_ref() else { return };
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: queries client rectangle of live window.
        unsafe { GetClientRect(hwnd, &mut client) };
        let w = client.right - client.left;
        let h = client.bottom - client.top;
        if w > 0 && h > 0 {
            // SAFETY: off-screen GDI double buffer; falls back to direct `hdc` on allocation failure.
            unsafe {
                let mem_dc = CreateCompatibleDC(hdc);
                if !mem_dc.is_null() {
                    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
                    if !mem_bmp.is_null() {
                        let old_bmp = SelectObject(mem_dc, mem_bmp as HGDIOBJ);
                        paint_contents(mem_dc, &client, st);
                        BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                        SelectObject(mem_dc, old_bmp);
                        DeleteObject(mem_bmp as HGDIOBJ);
                        DeleteDC(mem_dc);
                        return;
                    }
                    DeleteDC(mem_dc);
                }
            }
        }
        paint_contents(hdc, &client, st);
    });
    // SAFETY: matches BeginPaint above.
    unsafe { EndPaint(hwnd, &ps) };
}

fn handle_draw_item(dis: &DRAWITEMSTRUCT) {
    UI.with(|cell| {
        let g = cell.borrow();
        let Some(st) = g.as_ref() else { return };
        let ctrl_id = dis.CtlID as usize;
        let is_primary = ctrl_id == ID_BTN_PRIMARY;
        let is_disclosure = ctrl_id == ID_BTN_DISCLOSURE;
        let selected = (dis.itemState & ODS_SELECTED) != 0;
        let disabled = (dis.itemState & ODS_DISABLED) != 0;
        let focused = (dis.itemState & ODS_FOCUS) != 0 && (dis.itemState & ODS_NOFOCUSRECT) == 0;

        let mut text_buf = [0u16; 128];
        // SAFETY: reads button text from valid child HWND.
        let len = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                dis.hwndItem,
                text_buf.as_mut_ptr(),
                text_buf.len() as i32,
            )
        } as usize;

        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let rad = theme::scale_dip(BUTTON_RADIUS_DIP, st.dpi) * 2;

        // SAFETY: standard Win32 GDI owner-draw button painting.
        unsafe {
            FillRect(hdc, &rc, st.brushes.bg);
            if is_disclosure {
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, st.palette.secondary);
                let old_f = SelectObject(hdc, st.fonts.small as HGDIOBJ);
                let mut trc = rc;
                DrawTextW(
                    hdc,
                    text_buf.as_ptr(),
                    len as i32,
                    &mut trc,
                    DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(hdc, old_f);
                if focused {
                    DrawFocusRect(hdc, &rc);
                }
                return;
            }

            let fill_col = if is_primary {
                if selected {
                    st.palette.accent_hover
                } else {
                    st.palette.accent
                }
            } else if selected {
                st.palette.btn_pressed
            } else {
                st.palette.btn_bg
            };
            let border_col = if is_primary { fill_col } else { st.palette.border };
            let txt_col = if disabled {
                st.palette.secondary
            } else if is_primary {
                st.palette.accent_fg
            } else {
                st.palette.fg
            };

            let brush = CreateSolidBrush(fill_col);
            let pen = CreatePen(PS_SOLID, 1, border_col);
            let old_b = SelectObject(hdc, brush as HGDIOBJ);
            let old_p = SelectObject(hdc, pen as HGDIOBJ);
            RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, rad);

            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, txt_col);
            let old_f = SelectObject(hdc, st.fonts.small as HGDIOBJ);
            let mut trc = rc;
            DrawTextW(
                hdc,
                text_buf.as_ptr(),
                len as i32,
                &mut trc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old_f);
            SelectObject(hdc, old_p);
            SelectObject(hdc, old_b);
            DeleteObject(pen as HGDIOBJ);
            DeleteObject(brush as HGDIOBJ);

            if focused {
                let frc = RECT {
                    left: rc.left + 3,
                    top: rc.top + 3,
                    right: rc.right - 3,
                    bottom: rc.bottom - 3,
                };
                DrawFocusRect(hdc, &frc);
            }
        }
    });
}

/// Dark mode only: draws a themed checkbox with the system square and palette-coloured label (comctl32 v6 draws
/// the label of a themed checkbox itself, in black, ignoring `SetTextColor`). Light mode and any failure fall
/// through to the system drawing (`CDRF_DODEFAULT`).
fn paint_dark_checkbox(nm: &NMCUSTOMDRAW) -> LRESULT {
    if nm.dwDrawStage != CDDS_PREPAINT {
        return 0;
    }
    UI.with(|cell| {
        let g = cell.borrow();
        let Some(st) = g.as_ref() else { return 0 };
        if !st.palette.dark {
            return 0;
        }
        let h = nm.hdr.hwndFrom;
        let hdc = nm.hdc;
        let rc = nm.rc;
        // SAFETY: queries the live control; drawing uses the DC handed to us for this notification.
        unsafe {
            // Checked state comes from BM_GETCHECK (CDIS_CHECKED is not reliably set for checkboxes).
            let checked = SendMessageW(h, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED as u32;
            let disabled = nm.uItemState & CDIS_DISABLED != 0;
            let state = theme::checkbox_state(
                checked,
                nm.uItemState & CDIS_HOT != 0,
                nm.uItemState & CDIS_SELECTED != 0,
                disabled,
            );
            FillRect(hdc, &rc, st.brushes.bg);
            let Some(box_w) = sys_win::draw_themed_checkbox_box(h, hdc, &rc, state) else { return 0 };

            let mut text = [0u16; 128];
            let len = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, text.as_mut_ptr(), text.len() as i32);
            let mut trc = RECT {
                left: rc.left + box_w + theme::scale_dip(theme::CHECKBOX_TEXT_GAP_DIP, st.dpi),
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, if disabled { st.palette.secondary } else { st.palette.fg });
            let old_f = SelectObject(hdc, st.fonts.small as HGDIOBJ);
            DrawTextW(hdc, text.as_ptr(), len, &mut trc, DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            // Focus rectangle around the label, unless keyboard cues are hidden (no keyboard use yet).
            let hide_focus = SendMessageW(h, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS != 0;
            if nm.uItemState & CDIS_FOCUS != 0 && !hide_focus {
                let mut calc = trc;
                DrawTextW(hdc, text.as_ptr(), len, &mut calc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                let frc = RECT { left: trc.left - 2, top: trc.top, right: calc.right + 2, bottom: trc.bottom };
                DrawFocusRect(hdc, &frc);
            }
            SelectObject(hdc, old_f);
        }
        CDRF_SKIPDEFAULT as LRESULT
    })
}

fn handle_close(hwnd: HWND) {
    let active_progress = UI.with(|cell| {
        cell.borrow().as_ref().and_then(|st| match &st.page {
            Page::Progress { cancel_pending, .. } => Some((*cancel_pending, st.cancel_flag.clone())),
            _ => None,
        })
    });

    if let Some((already_cancelling, flag)) = active_progress {
        if already_cancelling {
            // Already waiting for MSI rollback to complete; ignore repeated close clicks (S10).
            return;
        }
        let msg = wide_nul("操作正在進行中。確定要取消並還原先前的狀態嗎？");
        let cap = wide_nul("取消操作");
        // SAFETY: modal confirmation outside RefCell borrow.
        let ans = unsafe { MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONWARNING) };
        if ans == IDYES {
            if let Some(f) = flag {
                f.store(true, Ordering::Release);
            }
            let dpi = UI.with(|cell| {
                let mut g = cell.borrow_mut();
                let st = g.as_mut()?;
                if let Page::Progress { cancel_pending, .. } = &mut st.page {
                    *cancel_pending = true;
                    st.last_progress_status = Some("正在取消並還原先前的狀態…".to_owned());
                }
                Some(st.dpi)
            });
            if let Some(dpi) = dpi {
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                // SAFETY: invalidate only the status text region to show "正在取消並還原…".
                unsafe {
                    GetClientRect(hwnd, &mut client);
                    let status_rc = progress_status_text_rect(&client, dpi);
                    InvalidateRect(hwnd, &status_rc, 0);
                }
            }
        }
        return;
    }

    // SAFETY: no active operation; destroy main window cleanly.
    unsafe { DestroyWindow(hwnd) };
}

fn handle_theme_refresh(hwnd: HWND) {
    let dark = sys_win::is_dark_mode();
    let accent = sys_win::system_accent_color();
    let pal = Palette::for_theme(dark, accent);
    sys_win::apply_dark_title_bar(hwnd, dark);
    let checks = UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(st) = g.as_mut() else { return Vec::new() };
        st.brushes.destroy();
        st.palette = pal;
        st.brushes = Brushes::create(&pal);
        st.children
            .iter()
            .filter(|(id, _)| matches!(*id, ID_CHK_KEEP_SETTINGS | ID_CHK_KEEP_MEMORY))
            .map(|&(_, h)| h)
            .collect::<Vec<_>>()
    });
    for chk in checks {
        // SAFETY: repaints a live checkbox so the self-drawn text picks up the new palette (or the system look).
        unsafe { InvalidateRect(chk, std::ptr::null(), 1) };
    }
    // SAFETY: repaints window with updated palette.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
}

fn handle_dpi_changed(_hwnd: HWND, new_dpi: u32, suggested: Option<RECT>) {
    UI.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            // Latest-wins: if `layout_busy` is held, `run_layout_convergence` returns immediately.
            st.pending_dpi = Some((new_dpi, suggested));
        }
    });
    run_layout_convergence();
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    guard::run(0, || match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            handle_paint(hwnd);
            0
        }
        WM_DRAWITEM => {
            if lparam != 0 {
                // SAFETY: `lparam` points to a valid `DRAWITEMSTRUCT` for the duration of WM_DRAWITEM.
                let dis = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
                handle_draw_item(dis);
            }
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => UI.with(|cell| {
            let g = cell.borrow();
            let Some(st) = g.as_ref() else { return 0 };
            let hdc = wparam as HDC;
            let ctrl = lparam as HWND;
            let is_detail_edit = st.children.iter().any(|&(id, h)| id == ID_DETAIL_EDIT && h == ctrl);
            let (bg, brush) = if is_detail_edit {
                (st.palette.detail_bg, st.brushes.detail_bg)
            } else {
                (st.palette.bg, st.brushes.bg)
            };
            // SAFETY: sets text & background colors for checkboxes / static controls / ES_READONLY edit box.
            unsafe {
                SetTextColor(hdc, st.palette.fg as COLORREF);
                SetBkColor(hdc, bg as COLORREF);
            }
            brush as LRESULT
        }),
        WM_NOTIFY => {
            // SAFETY: for WM_NOTIFY `lparam` points to a valid NMHDR (an NMCUSTOMDRAW for NM_CUSTOMDRAW) during the call.
            let hdr = unsafe { &*(lparam as *const windows_sys::Win32::UI::Controls::NMHDR) };
            if hdr.code == NM_CUSTOMDRAW && matches!(hdr.idFrom, ID_CHK_KEEP_SETTINGS | ID_CHK_KEEP_MEMORY) {
                // SAFETY: see above.
                let nm = unsafe { &*(lparam as *const NMCUSTOMDRAW) };
                return paint_dark_checkbox(nm);
            }
            // SAFETY: default handling for every other notification.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT => UI.with(|cell| {
            let g = cell.borrow();
            let Some(st) = g.as_ref() else { return 0 };
            let hdc = wparam as HDC;
            // SAFETY: sets text & background colors for read-only error detail box.
            unsafe {
                SetTextColor(hdc, st.palette.fg as COLORREF);
                SetBkColor(hdc, st.palette.detail_bg as COLORREF);
            }
            st.brushes.detail_bg as LRESULT
        }),
        WM_COMMAND => {
            let ctrl_id = wparam & 0xFFFF;
            let notify = ((wparam >> 16) & 0xFFFF) as u16;
            handle_command(ctrl_id, notify);
            0
        }
        WM_APP_PROGRESS => {
            handle_progress_update();
            0
        }
        WM_APP_OP_DONE => {
            handle_op_done();
            0
        }
        WM_APP_FILES_IN_USE => handle_files_in_use(hwnd) as LRESULT,
        WM_SETTINGCHANGE => {
            handle_theme_refresh(hwnd);
            0
        }
        WM_SIZE => {
            // With CS_HREDRAW | CS_VREDRAW removed, queue a non-erasing repaint on resize.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            let suggested = if lparam != 0 {
                // SAFETY: `lparam` points to a valid OS-suggested `RECT` during WM_DPICHANGED.
                Some(unsafe { *(lparam as *const RECT) })
            } else {
                None
            };
            handle_dpi_changed(hwnd, new_dpi, suggested);
            0
        }
        WM_ACTIVATE => {
            if handle_activate(hwnd, wparam) {
                0
            } else {
                // SAFETY: nothing to focus (e.g. the progress page): default handling.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_CLOSE => {
            handle_close(hwnd);
            0
        }
        WM_DESTROY => {
            // SAFETY: exits message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_NCDESTROY => {
            drain_retired_gdi_outside_borrow();
            UI.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.hwnd = std::ptr::null_mut();
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    })
}

/// Runs the interactive Win32 installer / maintenance UI until the user closes it.
pub fn run(cfg: UiConfig) -> i32 {
    // SAFETY: standard Win32 initialization, window creation, message loop, and teardown.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(std::ptr::null());
        if hinst.is_null() {
            return 3;
        }
        let class_name = window_class_name(cfg.mode);
        let title_str = window_title_for(cfg.mode, cfg.action);
        register_class(hinst, class_name);

        let installed = match MsiApi::load() {
            Ok(api) => match api.detect_installed() {
                Ok(info) => info,
                Err(_) => None,
            },
            Err(_) => None,
        };
        let (initial_page, auto_start) = compute_initial_page(&cfg, &installed);

        let cls_w = wide_nul(class_name);
        let title_w = wide_nul(title_str);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            style,
            0,
            0,
            WINDOW_WIDTH_DIP,
            WINDOW_HEIGHT_DIP,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return 3;
        }

        let dpi = GetDpiForWindow(hwnd).max(96);
        let dark = sys_win::is_dark_mode();
        let accent = sys_win::system_accent_color();
        let pal = Palette::for_theme(dark, accent);
        sys_win::apply_dark_title_bar(hwnd, dark);

        resize_window_keep_top(hwnd, dpi, WINDOW_WIDTH_DIP, WINDOW_HEIGHT_DIP);
        // Center on primary screen.
        let mut wr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        GetWindowRect(hwnd, &mut wr);
        let ww = wr.right - wr.left;
        let wh = wr.bottom - wr.top;
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let sy = GetSystemMetrics(SM_CYSCREEN);
        let x = ((sx - ww) / 2).max(0);
        let y = ((sy - wh) / 2).max(0);
        SetWindowPos(hwnd, std::ptr::null_mut(), x, y, ww, wh, SWP_NOZORDER);

        let embedded_title_font = EmbeddedTitleFont::load();
        let (title_face, title_outline_only) = if embedded_title_font.is_some() {
            (TITLE_FONT_FACE, true)
        } else {
            (TITLE_FONT_FALLBACK_FACE, false)
        };
        let fonts = Fonts::create(dpi, title_face, title_outline_only);
        let brushes = Brushes::create(&pal);
        let header_icon = load_header_icon(hinst, dpi);

        UI.with(|cell| {
            *cell.borrow_mut() = Some(UiState {
                cfg,
                hinst,
                hwnd,
                dpi,
                palette: pal,
                fonts,
                embedded_title_font,
                title_face,
                title_outline_only,
                brushes,
                header_icon,
                page: initial_page,
                installed_info: installed,
                children: Vec::new(),
                worker: None,
                cancel_flag: None,
                progress_marquee: false,
                window_title: title_str,
                focus_kind: None,
                saved_focus: None,
                layout_busy: false,
                pending_dpi: None,
                pending_rebuild: false,
                pending_relayout: false,
                retired_fonts: Vec::new(),
                retired_icons: Vec::new(),
                last_progress_status: None,
            });
        });

        init_ui_state(hwnd);
        rebuild_page_controls();
        // Showing activates the window; `WM_ACTIVATE` then puts focus on the page's initial control (the
        // `SetFocus` inside the rebuild above ran while the window was not yet active).
        ShowWindow(hwnd, SW_SHOW);
        let _ = EnableWindow(hwnd, 1);

        if let Some(op) = auto_start {
            let _ = sys_win::set_foreground_window(hwnd);
            let _ = sys_win::allow_set_foreground_any();
            start_operation(op);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            // Keyboard navigation: Enter / Esc per page, then the system's Tab / arrow / Space handling.
            // Only messages for our window or its children are touched; MessageBoxW runs its own loop.
            if IsWindow(hwnd) != 0 && (msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd) != 0) {
                if msg.message == WM_KEYDOWN
                    && (msg.wParam == VK_RETURN as usize || msg.wParam == VK_ESCAPE as usize)
                    && handle_page_key(msg.wParam as u16, hwnd)
                {
                    continue;
                }
                if IsDialogMessageW(hwnd, &msg) != 0 {
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Wait for any worker thread (if still finishing) and release GDI/icon objects cleanly
        // before removing the process-private embedded font resource.
        drain_retired_gdi_outside_borrow();
        let leftover = UI.with(|cell| {
            cell.borrow_mut().take().map(|mut st| {
                st.fonts.destroy();
                st.brushes.destroy();
                st.destroy_header_icon();
                (st.hwnd, st.worker, st.embedded_title_font)
            })
        });
        if let Some((live_hwnd, worker, embedded_title_font)) = leftover {
            if !live_hwnd.is_null() && IsWindow(live_hwnd) != 0 {
                DestroyWindow(live_hwnd);
            }
            if let Some(w) = worker {
                let _ = w.join();
            }
            drop(embedded_title_font);
        }
        0
    }
}

#[cfg(test)]
mod win_dpi_tests {
    use super::*;
    use std::cell::Cell;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetParent, GetWindowLongPtrW, SetWindowLongPtrW, WM_GETFONT,
        WM_WINDOWPOSCHANGING,
    };

    static WIN_UI_TEST_LOCK: Mutex<()> = Mutex::new(());

    thread_local! {
        static TEST_PREV_PROC: Cell<isize> = const { Cell::new(0) };
        static INJECT_ON_SWP: Cell<Option<(u32, RECT)>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn inject_dpi_subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING {
            if let Some((dpi, rect)) = INJECT_ON_SWP.with(|c| c.take()) {
                let wp = ((dpi as usize) << 16) | (dpi as usize);
                SendMessageW(hwnd, WM_DPICHANGED, wp, (&rect as *const RECT) as LPARAM);
            }
        }
        let prev = TEST_PREV_PROC.with(|c| c.get());
        CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), hwnd, msg, wparam, lparam)
    }

    struct TestWindowGuard {
        hwnd: HWND,
        subclassed: bool,
    }

    impl TestWindowGuard {
        fn new(page: Page, dpi: u32) -> Self {
            // SAFETY: creates a hidden real main installer window using the production class & wnd_proc.
            let hwnd = unsafe {
                let icc = INITCOMMONCONTROLSEX {
                    dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                    dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS,
                };
                InitCommonControlsEx(&icc);
                let hinst = GetModuleHandleW(std::ptr::null());
                assert!(!hinst.is_null(), "hinst");
                let class_name = window_class_name(AppMode::Setup);
                register_class(hinst, class_name);
                let cls_w = wide_nul(class_name);
                let title_w = wide_nul("test");
                let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
                let hwnd = CreateWindowExW(
                    WS_EX_CONTROLPARENT,
                    cls_w.as_ptr(),
                    title_w.as_ptr(),
                    style,
                    100,
                    100,
                    WINDOW_WIDTH_DIP,
                    WINDOW_HEIGHT_DIP,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null(),
                );
                assert!(!hwnd.is_null(), "CreateWindowExW");

                let pal = Palette::for_theme(false, theme::ACCENT_FALLBACK);
                let fonts = Fonts::create(dpi, TITLE_FONT_FALLBACK_FACE, false);
                let brushes = Brushes::create(&pal);
                let header_icon = load_header_icon(hinst, dpi);
                let facts = TokenFacts {
                    user_sid: vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0],
                    user_sid_str: "S-1-5-18".to_owned(),
                    session: 1,
                    integrity: sys_win::MEDIUM_RID,
                    elevated: false,
                    restricted: false,
                    is_app_container: false,
                    is_service: false,
                    has_package: false,
                };
                let cfg = UiConfig {
                    mode: AppMode::Setup,
                    action: CliAction::Default,
                    bundled_version: Version {
                        major: 1,
                        minor: 0,
                        patch: 0,
                    },
                    embedded_msi_sha256: None,
                    test_fail: false,
                    facts,
                };

                UI.with(|cell| {
                    *cell.borrow_mut() = Some(UiState {
                        cfg,
                        hinst,
                        hwnd,
                        dpi,
                        palette: pal,
                        fonts,
                        embedded_title_font: None,
                        title_face: TITLE_FONT_FALLBACK_FACE,
                        title_outline_only: false,
                        brushes,
                        header_icon,
                        page,
                        installed_info: None,
                        children: Vec::new(),
                        worker: None,
                        cancel_flag: None,
                        progress_marquee: false,
                        window_title: "test",
                        focus_kind: None,
                        saved_focus: None,
                        layout_busy: false,
                        pending_dpi: None,
                        pending_rebuild: false,
                        pending_relayout: false,
                        retired_fonts: Vec::new(),
                        retired_icons: Vec::new(),
                        last_progress_status: None,
                    });
                });
                hwnd
            };
            Self {
                hwnd,
                subclassed: false,
            }
        }

        fn install_subclass(&mut self) {
            // SAFETY: subclasses our own test window on the UI thread.
            unsafe {
                let prev = GetWindowLongPtrW(self.hwnd, GWLP_WNDPROC);
                TEST_PREV_PROC.with(|c| c.set(prev));
                SetWindowLongPtrW(
                    self.hwnd,
                    GWLP_WNDPROC,
                    inject_dpi_subclass as *const () as isize,
                );
            }
            self.subclassed = true;
        }
    }

    impl Drop for TestWindowGuard {
        fn drop(&mut self) {
            INJECT_ON_SWP.with(|c| c.set(None));
            if self.subclassed && !self.hwnd.is_null() {
                let prev = TEST_PREV_PROC.with(|c| c.get());
                if prev != 0 {
                    // SAFETY: restores original wnd_proc before destruction.
                    unsafe {
                        SetWindowLongPtrW(self.hwnd, GWLP_WNDPROC, prev);
                    }
                }
            }
            destroy_children_outside_borrow(self.hwnd);
            drain_retired_gdi_outside_borrow();
            let leftover = UI.with(|cell| {
                cell.borrow_mut().take().map(|mut st| {
                    st.fonts.destroy();
                    st.brushes.destroy();
                    st.destroy_header_icon();
                    st.hwnd
                })
            });
            if let Some(h) = leftover.filter(|h| !h.is_null()) {
                // SAFETY: destroys test window cleanly.
                unsafe {
                    if IsWindow(h) != 0 {
                        DestroyWindow(h);
                    }
                }
            }
        }
    }

    fn direct_children(parent: HWND) -> Vec<HWND> {
        struct Ctx {
            parent: HWND,
            out: Vec<HWND>,
        }
        unsafe extern "system" fn cb(child: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam as *mut Ctx);
            if GetParent(child) == ctx.parent {
                ctx.out.push(child);
            }
            1
        }
        let mut ctx = Ctx {
            parent,
            out: Vec::new(),
        };
        // SAFETY: `ctx` outlives the synchronous `EnumChildWindows` call.
        unsafe {
            EnumChildWindows(parent, Some(cb), (&mut ctx as *mut Ctx) as LPARAM);
        }
        ctx.out
    }

    fn class_name_upper(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        // SAFETY: writes into bounded buffer.
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize]).to_ascii_uppercase()
    }

    fn assert_text_controls_match_current_fonts(hwnd: HWND) {
        let (small_font, detail_font) = UI.with(|cell| {
            let g = cell.borrow();
            let st = g.as_ref().expect("UI state");
            (st.fonts.small, st.fonts.detail)
        });
        for child in direct_children(hwnd) {
            let cls = class_name_upper(child);
            if cls == "BUTTON" || cls == "EDIT" {
                // SAFETY: queries assigned HFONT of live child control.
                let got = unsafe { SendMessageW(child, WM_GETFONT, 0, 0) } as HFONT;
                assert!(!got.is_null(), "control class {cls} had null WM_GETFONT");
                if cls == "EDIT" {
                    assert_eq!(got, detail_font, "EDIT font mismatch");
                } else {
                    assert_eq!(got, small_font, "BUTTON font mismatch");
                }
            }
        }
    }

    #[test]
    fn dpi_reentrant_nested_dpichanged_keeps_progress_hwnd_and_converges_fifo() {
        let _lock = WIN_UI_TEST_LOCK.lock().unwrap();
        let mut tw = TestWindowGuard::new(
            Page::Progress {
                op: OperationKind::Upgrade,
                percent: None,
                is_rollback: false,
                cancel_pending: false,
            },
            96,
        );
        rebuild_page_controls();
        assert_eq!(
            unsafe { IsWindowVisible(tw.hwnd) },
            0,
            "rebuild_page_controls must keep hidden window hidden (no WM_SETREDRAW(1) leak)"
        );
        let pbs_before: Vec<HWND> = direct_children(tw.hwnd)
            .into_iter()
            .filter(|&h| class_name_upper(h) == "MSCTLS_PROGRESS32")
            .collect();
        assert_eq!(pbs_before.len(), 1);
        let pb_orig = pbs_before[0];

        tw.install_subclass();
        let rect_144 = RECT {
            left: 300,
            top: 200,
            right: 300 + 860,
            bottom: 200 + 680,
        };
        let rect_96 = RECT {
            left: 120,
            top: 100,
            right: 120 + 576,
            bottom: 100 + 469,
        };
        INJECT_ON_SWP.with(|c| c.set(Some((96, rect_96))));

        // SAFETY: sends real WM_DPICHANGED with OS-style RECT pointer.
        unsafe {
            SendMessageW(
                tw.hwnd,
                WM_DPICHANGED,
                (144usize << 16) | 144usize,
                (&rect_144 as *const RECT) as LPARAM,
            );
        }
        assert!(
            INJECT_ON_SWP.with(|c| c.get()).is_none(),
            "reentrant WM_DPICHANGED injection did not fire"
        );

        let pbs_after: Vec<HWND> = direct_children(tw.hwnd)
            .into_iter()
            .filter(|&h| class_name_upper(h) == "MSCTLS_PROGRESS32")
            .collect();
        assert_eq!(pbs_after.len(), 1);
        assert_eq!(pbs_after[0], pb_orig, "progress bar must be relaid out in-place");

        let mut wr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: reads final window rect.
        unsafe { assert_ne!(GetWindowRect(tw.hwnd, &mut wr), 0) };
        assert_eq!(
            (wr.left, wr.top, wr.right, wr.bottom),
            (rect_96.left, rect_96.top, rect_96.right, rect_96.bottom)
        );
        UI.with(|cell| {
            let g = cell.borrow();
            let st = g.as_ref().unwrap();
            assert_eq!(st.dpi, 96);
            assert!(st.retired_fonts.is_empty());
            assert!(st.retired_icons.is_empty());
        });

        let expected_btns = UI.with(|cell| {
            let mut g = cell.borrow_mut();
            let st = g.as_mut().unwrap();
            st.page = Page::Finish {
                op: OperationKind::Upgrade,
                reboot_required: false,
            };
            if st.cfg.facts.is_plain_medium_user() {
                2
            } else {
                1
            }
        });
        rebuild_page_controls();

        let children = direct_children(tw.hwnd);
        assert_eq!(
            children
                .iter()
                .filter(|&&h| class_name_upper(h) == "MSCTLS_PROGRESS32")
                .count(),
            0
        );
        assert_eq!(
            children
                .iter()
                .filter(|&&h| class_name_upper(h) == "BUTTON")
                .count(),
            expected_btns
        );
        assert_text_controls_match_current_fonts(tw.hwnd);
    }

    #[test]
    fn dpi_reentrant_during_rebuild_leaves_zero_orphans_and_fresh_fonts() {
        let _lock = WIN_UI_TEST_LOCK.lock().unwrap();
        let mut tw = TestWindowGuard::new(
            Page::Progress {
                op: OperationKind::Upgrade,
                percent: None,
                is_rollback: false,
                cancel_pending: false,
            },
            96,
        );
        rebuild_page_controls();
        assert_eq!(unsafe { IsWindowVisible(tw.hwnd) }, 0);
        assert_eq!(
            direct_children(tw.hwnd)
                .iter()
                .filter(|&&h| class_name_upper(h) == "MSCTLS_PROGRESS32")
                .count(),
            1
        );

        let expected_btns = UI.with(|cell| {
            let mut g = cell.borrow_mut();
            let st = g.as_mut().unwrap();
            st.page = Page::Finish {
                op: OperationKind::Upgrade,
                reboot_required: false,
            };
            if st.cfg.facts.is_plain_medium_user() {
                2
            } else {
                1
            }
        });
        tw.install_subclass();
        let rect_144 = RECT {
            left: 240,
            top: 160,
            right: 240 + 860,
            bottom: 160 + 680,
        };
        INJECT_ON_SWP.with(|c| c.set(Some((144, rect_144))));

        rebuild_page_controls();
        assert!(
            INJECT_ON_SWP.with(|c| c.get()).is_none(),
            "reentrant WM_DPICHANGED injection did not fire during rebuild"
        );

        let children = direct_children(tw.hwnd);
        assert_eq!(
            children
                .iter()
                .filter(|&&h| class_name_upper(h) == "MSCTLS_PROGRESS32")
                .count(),
            0
        );
        assert_eq!(
            children
                .iter()
                .filter(|&&h| class_name_upper(h) == "BUTTON")
                .count(),
            expected_btns
        );
        UI.with(|cell| {
            let g = cell.borrow();
            let st = g.as_ref().unwrap();
            assert_eq!(st.dpi, 144);
            assert!(st.retired_fonts.is_empty());
            assert!(st.retired_icons.is_empty());
        });
        assert_text_controls_match_current_fonts(tw.hwnd);
    }

    #[test]
    fn dpi_changed_applies_suggested_rect_and_skips_noop() {
        let _lock = WIN_UI_TEST_LOCK.lock().unwrap();
        let tw = TestWindowGuard::new(Page::WelcomeInstall { expanded: false }, 96);
        rebuild_page_controls();
        assert_eq!(unsafe { IsWindowVisible(tw.hwnd) }, 0);

        let suggested = RECT {
            left: 260,
            top: 180,
            right: 260 + 860,
            bottom: 180 + 680,
        };
        // SAFETY: sends real WM_DPICHANGED with explicit suggested rect.
        unsafe {
            SendMessageW(
                tw.hwnd,
                WM_DPICHANGED,
                (144usize << 16) | 144usize,
                (&suggested as *const RECT) as LPARAM,
            );
        }
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: verifies window moved and resized to suggested rect (no SWP_NOMOVE).
        unsafe { assert_ne!(GetWindowRect(tw.hwnd, &mut wr), 0) };
        assert_eq!(
            (wr.left, wr.top, wr.right, wr.bottom),
            (suggested.left, suggested.top, suggested.right, suggested.bottom)
        );
        let (fonts_before, icon_before) = UI.with(|cell| {
            let g = cell.borrow();
            let st = g.as_ref().unwrap();
            assert_eq!(st.dpi, 144);
            (
                (
                    st.fonts.title,
                    st.fonts.body,
                    st.fonts.small,
                    st.fonts.small_bold,
                    st.fonts.detail,
                ),
                st.header_icon,
            )
        });

        // Re-send identical DPI & rect: must be a true no-op (no font/icon churn).
        unsafe {
            SendMessageW(
                tw.hwnd,
                WM_DPICHANGED,
                (144usize << 16) | 144usize,
                (&suggested as *const RECT) as LPARAM,
            );
        }
        UI.with(|cell| {
            let g = cell.borrow();
            let st = g.as_ref().unwrap();
            assert_eq!(st.dpi, 144);
            assert_eq!(
                (
                    st.fonts.title,
                    st.fonts.body,
                    st.fonts.small,
                    st.fonts.small_bold,
                    st.fonts.detail,
                ),
                fonts_before
            );
            assert_eq!(st.header_icon, icon_before);
            assert!(st.retired_fonts.is_empty());
            assert!(st.retired_icons.is_empty());
        });
    }
}
