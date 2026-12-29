//! Focusless layered Win32 popup for the temporary ASCII / Zhuyin mode hint (`「中」` / `「英」`, WIN-W3 §1.3).
//!
//! - Uses `WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED`.
//! - Renders Shanjie's signature Vermilion Seal（朱紅印章）visual style:
//!   - Chinese (`「中」`, `U+4E2D`): filled vermilion seal with crisp white glyph.
//!   - English (`「英」`, `U+82F1`): hollow 2-DIP vermilion seal frame with warm paper/ink fill and vermilion glyph.
//! - Auto-hides after 1.0 s via `WM_TIMER`.
//! - Never logs any text, never sets a window title, and is completely suppressed on `PASSWORD_OR_PIN`
//!   input scopes, Edit/RichEdit `ES_PASSWORD`, `FAIL_CLOSED` sampling errors, `PASSWORD_MANAGERS`, and `TF_TMAE_SECUREMODE`.
//! - Protected against DLL unload via `modehint::attempted()` in `dll::DllCanUnloadNow()` and cleaned up
//!   via `modehint::destroy()` in `tip::deactivate()`.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::candlayout::Rect;

/// How long the seal stays. What became of a marked word is shown as long (`cand::Hint::WordResult`).
pub const AUTO_HIDE_MS: u32 = 1000;

/// `'中'` (`U+4E2D`) shown for Chinese mode (`ascii == false`), matching macOS §9.4.
pub const GLYPH_CHINESE: u16 = 0x4E2D;
/// `'英'` (`U+82F1`) shown for English mode (`ascii == true`), matching macOS §9.4.
pub const GLYPH_ENGLISH: u16 = 0x82F1;
/// `'簡'` (`U+7C21`) shown when toggling Simplified Chinese output on (`Ctrl+Alt+G`).
pub const GLYPH_SIMPLIFIED: u16 = 0x7C21;
/// `'繁'` (`U+7E41`) shown when toggling Simplified Chinese output off (`Ctrl+Alt+G`).
pub const GLYPH_TRADITIONAL: u16 = 0x7E41;
/// `'全'` (`U+5168`) shown when toggling full-width mode on (`Shift+Space` / taskbar menu).
pub const GLYPH_FULL_WIDTH: u16 = 0x5168;
/// `'半'` (`U+534A`) shown when toggling full-width mode off (`Shift+Space` / taskbar menu).
pub const GLYPH_HALF_WIDTH: u16 = 0x534A;

/// Shanjie light-theme vermilion seal color (`#B83A2E`, matched to `windows/setup-ui/src/theme.rs`).
pub const SEAL_VERMILION_LIGHT: u32 = 0xB83A2E;
/// Subtle darker vermilion rim (`#9A2F25`) so the filled light seal keeps crisp edge contrast against light surfaces.
pub const SEAL_VERMILION_LIGHT_RIM: u32 = 0x9A2F25;
/// Shanjie dark-theme vermilion seal color (`#D4553F`, matched to `windows/setup-ui/src/theme.rs`).
pub const SEAL_VERMILION_DARK: u32 = 0xD4553F;
/// Warm luminous rim (`#E6735F`) so the filled dark seal separates cleanly from dark backgrounds.
pub const SEAL_VERMILION_DARK_RIM: u32 = 0xE6735F;
/// Crisp white glyph color (`#FFFFFF`) on the filled vermilion Chinese seal.
pub const SEAL_FILLED_FG: u32 = 0xFFFFFF;
/// Warm paper background (`#FFF9F7`) inside the hollow light-theme English seal, avoiding harsh pure white.
pub const SEAL_HOLLOW_BG_LIGHT: u32 = 0xFFF9F7;
/// Warm dark ink background (`#241D1C`) inside the hollow dark-theme English seal.
pub const SEAL_HOLLOW_BG_DARK: u32 = 0x241D1C;
/// 1-DIP border thickness for the filled Chinese seal rim.
pub const SEAL_FILLED_BORDER_DIP: i32 = 1;
/// 2-DIP vermilion frame thickness for the hollow English seal so it stays unmistakable at 100%+ DPI.
pub const SEAL_HOLLOW_BORDER_DIP: i32 = 2;

/// Visual style of the vermilion seal popup for `(ascii, light)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SealStyle {
    pub bg: u32,
    pub border: u32,
    pub fg: u32,
    pub border_dip: i32,
}

/// Returns the UTF-16 code unit for the mode hint glyph (`'英'` when `ascii`, `'中'` otherwise).
pub const fn mode_hint_glyph(ascii: bool) -> u16 {
    if ascii {
        GLYPH_ENGLISH
    } else {
        GLYPH_CHINESE
    }
}

/// Returns the UTF-16 code unit for the Simplified/Traditional output toggle glyph (`'簡'` when `simplified`, `'繁'` otherwise).
pub const fn simplified_hint_glyph(simplified: bool) -> u16 {
    if simplified {
        GLYPH_SIMPLIFIED
    } else {
        GLYPH_TRADITIONAL
    }
}

/// Returns the UTF-16 code unit for the full-width / half-width toggle glyph (`'全'` when `full_width`, `'半'` otherwise).
pub const fn full_width_hint_glyph(full_width: bool) -> u16 {
    if full_width {
        GLYPH_FULL_WIDTH
    } else {
        GLYPH_HALF_WIDTH
    }
}

/// Returns Shanjie's Vermilion Seal style for `(ascii, light)`.
pub const fn seal_style(ascii: bool, light: bool) -> SealStyle {
    match (ascii, light) {
        (false, true) => SealStyle {
            bg: SEAL_VERMILION_LIGHT,
            border: SEAL_VERMILION_LIGHT_RIM,
            fg: SEAL_FILLED_FG,
            border_dip: SEAL_FILLED_BORDER_DIP,
        },
        (false, false) => SealStyle {
            bg: SEAL_VERMILION_DARK,
            border: SEAL_VERMILION_DARK_RIM,
            fg: SEAL_FILLED_FG,
            border_dip: SEAL_FILLED_BORDER_DIP,
        },
        (true, true) => SealStyle {
            bg: SEAL_HOLLOW_BG_LIGHT,
            border: SEAL_VERMILION_LIGHT,
            fg: SEAL_VERMILION_LIGHT,
            border_dip: SEAL_HOLLOW_BORDER_DIP,
        },
        (true, false) => SealStyle {
            bg: SEAL_HOLLOW_BG_DARK,
            border: SEAL_VERMILION_DARK,
            fg: SEAL_VERMILION_DARK,
            border_dip: SEAL_HOLLOW_BORDER_DIP,
        },
    }
}

/// Places the `w x h` mode hint above `anchor` whenever `work` has room above (avoiding overlap with
/// candidate/prediction popups below the caret), falling back below `anchor` near the top edge of `work`.
pub fn place_mode_hint(anchor: Rect, w: i32, h: i32, work: Rect) -> (i32, i32) {
    let above = anchor.top.saturating_sub(h);
    let y = if above >= work.top {
        above
    } else {
        anchor.bottom.min(work.bottom.saturating_sub(h))
    }
    .max(work.top);
    let x = if anchor.left.saturating_add(w) > work.right {
        work.right.saturating_sub(w)
    } else {
        anchor.left
    };
    (x.max(work.left), y)
}

#[cfg(windows)]
mod win_impl {
    use super::{full_width_hint_glyph, mode_hint_glyph, place_mode_hint, seal_style, simplified_hint_glyph, AUTO_HIDE_MS};
    use crate::candlayout::{self, Metrics, Rect};
    use crate::dll;
    use crate::guard;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
    use std::sync::{Mutex, Once, PoisonError};
    use windows::core::{w, BOOL, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F};
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Factory, ID2D1SolidColorBrush, D2D1_DEBUG_LEVEL_NONE, D2D1_DRAW_TEXT_OPTIONS, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
        D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromRect, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::TextServices::{ITfComposition, ITfContext, TF_AE_NONE, TF_DEFAULT_SELECTION, TF_SELECTION, TF_SELECTIONSTYLE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetAncestor, GetWindowThreadProcessId, IsWindow, KillTimer, RegisterClassExW, SetTimer, SetWindowPos, ShowWindow, UpdateLayeredWindow,
        CS_IME, GA_ROOT, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WM_MOUSEACTIVATE, WM_NCDESTROY,
        WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    #[cfg(feature = "release-ids")]
    const CLASS_NAME: PCWSTR = w!("ShanjieModeHint");
    #[cfg(not(feature = "release-ids"))]
    const CLASS_NAME: PCWSTR = w!("ShanjieDevModeHint");

    const FONT: PCWSTR = w!("Microsoft JhengHei UI");
    const LOCALE: PCWSTR = w!("zh-TW");
    const HIDE_TIMER: usize = 1;

    /// Target screen position and owner window read inside an edit session.
    pub struct HintTarget {
        pub rect: RECT,
        pub owner: HWND,
    }

    /// Captures the caret/composition rectangle inside an edit session (`comp.is_none()` reads `GetSelection`
    /// and cleanly releases `ManuallyDrop`). Suppresses `GetTextExt` and returns `None` in password/PIN fields,
    /// Win32 Edit/RichEdit `ES_PASSWORD` controls, fail-closed `InputScope` errors, and password-manager processes
    /// (`privacy_gate` + `appinfo`).
    pub fn capture_from_context(ec: u32, ctx: &ITfContext, comp: Option<&ITfComposition>) -> Option<HintTarget> {
        if crate::appinfo::process_info().is_none_or(|i| i.privacy_blocked) {
            return None;
        }
        // SAFETY: live TSF interfaces inside a valid edit session `ec`.
        unsafe {
            let comp_range = comp.and_then(|c| c.GetRange().ok());
            if comp.is_some() && comp_range.is_none() {
                return None;
            }
            if crate::privacy_gate::sample_context(ec, ctx, comp_range.as_ref()).blocks_hint() {
                return None;
            }
            let range = match comp_range {
                Some(r) => r,
                None => {
                    let mut sel = [TF_SELECTION {
                        range: ManuallyDrop::new(None),
                        style: TF_SELECTIONSTYLE { ase: TF_AE_NONE, fInterimChar: false.into() },
                    }];
                    let mut fetched = 0u32;
                    let ok = ctx.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched).is_ok();
                    let r = ManuallyDrop::take(&mut sel[0].range);
                    if !ok || fetched == 0 {
                        return None;
                    }
                    r?
                }
            };
            let view = ctx.GetActiveView().ok()?;
            let mut rect = RECT::default();
            let mut clipped = BOOL(0);
            view.GetTextExt(ec, &range, &mut rect, &mut clipped).ok()?;
            let owner = view.GetWnd().unwrap_or_default();
            Some(HintTarget { rect, owner })
        }
    }

    static LIGHT_THEME: AtomicI8 = AtomicI8::new(-1);

    fn light_theme() -> bool {
        match LIGHT_THEME.load(Ordering::Relaxed) {
            -1 => {
                let mut data = 1u32;
                let mut size = std::mem::size_of::<u32>() as u32;
                // SAFETY: `data` and `size` are valid locals sized for one DWORD; strings are NUL-terminated.
                let rc = unsafe {
                    RegGetValueW(
                        HKEY_CURRENT_USER,
                        w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                        w!("AppsUseLightTheme"),
                        RRF_RT_REG_DWORD,
                        None,
                        Some((&mut data as *mut u32).cast::<c_void>()),
                        Some(&mut size),
                    )
                };
                let light = rc.is_err() || data != 0;
                LIGHT_THEME.store(light as i8, Ordering::Relaxed);
                light
            }
            v => v == 1,
        }
    }

    fn color(rgb: u32) -> D2D1_COLOR_F {
        let c = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
        D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a: 1.0 }
    }

    fn rect_f(r: Rect) -> D2D_RECT_F {
        D2D_RECT_F { left: r.left as f32, top: r.top as f32, right: r.right as f32, bottom: r.bottom as f32 }
    }

    fn rounded(r: Rect, radius: i32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT { rect: rect_f(r), radiusX: radius.max(0) as f32, radiusY: radius.max(0) as f32 }
    }

    fn origin<T>(x: f32, y: f32) -> T {
        const { assert!(std::mem::size_of::<T>() == 8) };
        // SAFETY: `T` is `windows_numerics::Vector2` (two `f32`, `repr(C)`).
        unsafe { std::mem::transmute_copy(&[x, y]) }
    }

    struct State {
        hwnd: HWND,
        owner: HWND,
        shown: bool,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    static CLASS: Once = Once::new();
    static CLASS_OK: AtomicBool = AtomicBool::new(false);

    /// Returns `true` once the mode hint window class registration has been attempted (guards `DllCanUnloadNow`).
    pub fn attempted() -> bool {
        CLASS.is_completed()
    }

    fn mine(h: HWND) -> bool {
        // SAFETY: plain queries on a handle that may be stale.
        unsafe { !h.0.is_null() && IsWindow(Some(h)).as_bool() && GetWindowThreadProcessId(h, None) == GetCurrentThreadId() }
    }

    fn state() -> Option<(HWND, HWND, bool)> {
        STATE.with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.owner, st.shown))))
    }

    fn set_shown(shown: bool) {
        STATE.with(|s| {
            if let Ok(mut g) = s.try_borrow_mut() {
                if let Some(st) = g.as_mut() {
                    st.shown = shown;
                }
            }
        });
    }

    fn pick_owner(hint: HWND) -> HWND {
        let root = |h: HWND| -> HWND {
            if h.0.is_null() {
                return HWND::default();
            }
            // SAFETY: plain query.
            let r = unsafe { GetAncestor(h, GA_ROOT) };
            if mine(r) { r } else { HWND::default() }
        };
        let a = root(hint);
        if !a.0.is_null() {
            return a;
        }
        // SAFETY: plain query.
        root(unsafe { GetFocus() })
    }

    struct DpiScope(DPI_AWARENESS_CONTEXT);

    impl DpiScope {
        fn enter() -> Self {
            // SAFETY: returns previous DPI awareness context.
            Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
        }
    }

    impl Drop for DpiScope {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                // SAFETY: restores previous thread DPI awareness context.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    fn register_class() -> bool {
        CLASS.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_IME,
                lpfnWndProc: Some(wnd_proc),
                hInstance: dll::module().into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: class belongs to this DLL, never unregistered while DLL stays loaded (`attempted()`).
            CLASS_OK.store(unsafe { RegisterClassExW(&wc) } != 0, Ordering::Release);
        });
        CLASS_OK.load(Ordering::Acquire)
    }

    const fn utf16<const N: usize>(s: [u8; N]) -> [u16; N] {
        let mut o = [0u16; N];
        let mut i = 0;
        while i < N {
            o[i] = s[i] as u16;
            i += 1;
        }
        o
    }

    fn is_immersive_color_set(lparam: LPARAM) -> bool {
        const NAME: [u16; 17] = utf16(*b"ImmersiveColorSet");
        let p = lparam.0 as *const u16;
        if p.is_null() {
            return false;
        }
        for (i, want) in NAME.iter().enumerate() {
            // SAFETY: system-provided NUL-terminated string.
            if unsafe { *p.add(i) } != *want {
                return false;
            }
        }
        // SAFETY: all 17 prefix units matched.
        unsafe { *p.add(NAME.len()) == 0 }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        guard::run(
            LRESULT(0),
            || match msg {
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                WM_NCDESTROY => {
                    STATE.with(|s| {
                        if let Ok(mut g) = s.try_borrow_mut() {
                            if g.as_ref().is_some_and(|st| st.hwnd == hwnd) {
                                *g = None;
                            }
                        }
                    });
                    // SAFETY: default procedure for this window message.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
                WM_SETTINGCHANGE => {
                    if is_immersive_color_set(lparam) {
                        LIGHT_THEME.store(-1, Ordering::Relaxed);
                        crate::langbar::notify_theme_changed_on_thread();
                    }
                    // SAFETY: default procedure.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
                WM_TIMER if wparam.0 == HIDE_TIMER => {
                    // SAFETY: own timer.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), HIDE_TIMER);
                    }
                    hide_now();
                    LRESULT(0)
                }
                // SAFETY: default procedure.
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            },
            || {},
        )
    }

    struct Factories {
        d2d: ID2D1Factory,
        dw: IDWriteFactory,
    }

    static FACTORIES: Mutex<Option<Factories>> = Mutex::new(None);

    fn factories() -> Option<(ID2D1Factory, IDWriteFactory)> {
        let mut g = FACTORIES.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
            // SAFETY: plain factory creation with debug layer off.
            let made = unsafe {
                let d2d = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_MULTI_THREADED, Some(&opts)).ok();
                let dw = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok();
                d2d.zip(dw)
            };
            *g = made.map(|(d2d, dw)| Factories { d2d, dw });
        }
        g.as_ref().map(|f| (f.d2d.clone(), f.dw.clone()))
    }

    struct Frame {
        dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        w: i32,
        h: i32,
    }

    impl Frame {
        fn new(w: i32, h: i32) -> Option<Self> {
            if w <= 0 || h <= 0 {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: creates a compatible memory DC + 32-bpp DIB section; cleaned up on any failure or drop.
            unsafe {
                let dc = CreateCompatibleDC(None);
                if dc.is_invalid() {
                    return None;
                }
                let mut bits: *mut c_void = std::ptr::null_mut();
                let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    let _ = DeleteDC(dc);
                    return None;
                };
                let old = SelectObject(dc, bitmap.into());
                Some(Self { dc, bitmap, old, w, h })
            }
        }
    }

    impl Drop for Frame {
        fn drop(&mut self) {
            // SAFETY: restores old bitmap and deletes DC/bitmap once.
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }

    fn text_format(dw: &IDWriteFactory, px: i32) -> Option<IDWriteTextFormat> {
        // SAFETY: DirectWrite calls with live arguments.
        unsafe {
            let f = dw.CreateTextFormat(FONT, None, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px.max(1) as f32, LOCALE).ok()?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER).ok()?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
            Some(f)
        }
    }

    #[derive(Clone, Copy)]
    enum HintKind {
        Mode { ascii: bool },
        Simplified { simplified: bool },
        FullWidth { full_width: bool },
    }

    fn draw(d2d: &ID2D1Factory, dw: &IDWriteFactory, m: &Metrics, dpi: u32, kind: HintKind, light: bool) -> Option<Frame> {
        let (style, glyph_u16) = match kind {
            HintKind::Mode { ascii } => (seal_style(ascii, light), mode_hint_glyph(ascii)),
            HintKind::Simplified { simplified } => (seal_style(false, light), simplified_hint_glyph(simplified)),
            HintKind::FullWidth { full_width } => (seal_style(!full_width, light), full_width_hint_glyph(full_width)),
        };
        let border_px = candlayout::scale(style.border_dip, dpi).max(1);
        let (w, h) = m.mode_hint_size();
        let frame = Frame::new(w, h)?;
        let glyph: [u16; 1] = [glyph_u16];
        let fmt = text_format(dw, m.number_font_px)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: software DC render target bound to `frame.dc` within this function.
        unsafe {
            let layout = dw.CreateTextLayout(&glyph, &fmt, w as f32, h as f32).ok()?;
            let rt = d2d.CreateDCRenderTarget(&props).ok()?;
            rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: w, bottom: h }).ok()?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(style.border), None).ok()?;
            let opts = D2D1_DRAW_TEXT_OPTIONS(D2D1_DRAW_TEXT_OPTIONS_CLIP.0 | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT.0);
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F::default()));
            let outer = Rect { left: 0, top: 0, right: w, bottom: h };
            rt.FillRoundedRectangle(&rounded(outer, m.window_radius), &brush);
            brush.SetColor(&color(style.bg));
            let inner = Rect { left: border_px, top: border_px, right: w - border_px, bottom: h - border_px };
            rt.FillRoundedRectangle(&rounded(inner, (m.window_radius - border_px).max(0)), &brush);
            brush.SetColor(&color(style.fg));
            rt.DrawTextLayout(origin(0.0, 0.0), &layout, &brush, opts);
            rt.EndDraw(None, None).ok()?;
        }
        Some(frame)
    }

    fn present(hwnd: HWND, frame: &Frame, x: i32, y: i32) -> bool {
        let dst = POINT { x, y };
        let size = SIZE { cx: frame.w, cy: frame.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        // SAFETY: live window of this thread and live memory DC.
        unsafe { UpdateLayeredWindow(hwnd, None, Some(&dst), Some(&size), Some(frame.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA) }.is_ok()
    }

    fn destroy_window() {
        let taken = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take()));
        if let Some(st) = taken {
            if mine(st.hwnd) {
                // SAFETY: window of this thread.
                unsafe {
                    let _ = KillTimer(Some(st.hwnd), HIDE_TIMER);
                    let _ = DestroyWindow(st.hwnd);
                }
            }
        }
    }

    fn ensure_window(owner: HWND, x: i32, y: i32) -> Option<HWND> {
        if let Some((h, o, _)) = state() {
            if mine(h) && o == owner {
                return Some(h);
            }
            destroy_window();
        }
        if !register_class() {
            return None;
        }
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        // SAFETY: window of this DLL's class, empty title (R2), no creation param.
        let hwnd = unsafe { CreateWindowExW(ex, CLASS_NAME, PCWSTR::null(), WS_POPUP, x, y, 1, 1, (!owner.0.is_null()).then_some(owner), None, Some(dll::module().into()), None) }.ok()?;
        STATE.with(|s| {
            if let Ok(mut g) = s.try_borrow_mut() {
                *g = Some(State { hwnd, owner, shown: false });
            }
        });
        Some(hwnd)
    }

    /// Shows `"英"` (`ascii == true`) or `"中"` (`ascii == false`) near `target`, auto-hiding after 1.0 s.
    pub fn show(target: HintTarget, ascii: bool) {
        if !guard::run(false, || show_inner(target, HintKind::Mode { ascii }), hide_now) {
            hide();
        }
    }

    /// Shows `"簡"` (`simplified == true`) or `"繁"` (`simplified == false`) in filled Vermilion Seal style
    /// near `target`, auto-hiding after 1.0 s (closed API; R2 / S11).
    pub fn show_simplified(target: HintTarget, simplified: bool) {
        if !guard::run(false, || show_inner(target, HintKind::Simplified { simplified }), hide_now) {
            hide();
        }
    }

    /// Shows `"全"` (`full_width == true`, filled Vermilion Seal) or `"半"` (`full_width == false`, hollow seal)
    /// near `target` (which MUST come from `capture_from_context`), auto-hiding after 1.0 s (closed API; R2 / S11).
    pub fn show_full_width(target: HintTarget, full_width: bool) {
        if !guard::run(false, || show_inner(target, HintKind::FullWidth { full_width }), hide_now) {
            hide();
        }
    }

    fn show_inner(target: HintTarget, kind: HintKind) -> bool {
        if let Some((h, _, _)) = state() {
            if mine(h) {
                // SAFETY: own window timer.
                unsafe {
                    let _ = KillTimer(Some(h), HIDE_TIMER);
                }
            }
        }
        let _dpi = DpiScope::enter();
        let Some((d2d, dw)) = factories() else { return false };
        let owner = pick_owner(target.owner);
        let Some(hwnd) = ensure_window(owner, target.rect.left, target.rect.bottom) else { return false };
        // SAFETY: moves window to target monitor to read DPI and monitor work area.
        let (work, dpi) = unsafe {
            let _ = SetWindowPos(hwnd, None, target.rect.left, target.rect.bottom, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW);
            let mon = MonitorFromRect(&target.rect, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return false;
            }
            (mi.rcWork, GetDpiForWindow(hwnd))
        };
        let work = Rect { left: work.left, top: work.top, right: work.right, bottom: work.bottom };
        let dpi = candlayout::sane_dpi(dpi);
        let m = Metrics::new(dpi);
        let Some(frame) = draw(&d2d, &dw, &m, dpi, kind, light_theme()) else { return false };
        let anchor = Rect { left: target.rect.left, top: target.rect.top, right: target.rect.right, bottom: target.rect.bottom };
        let (x, y) = place_mode_hint(anchor, frame.w, frame.h, work);
        if !present(hwnd, &frame, x, y) {
            return false;
        }
        let was_shown = state().is_some_and(|(_, _, s)| s);
        if !was_shown {
            // SAFETY: non-activating topmost show.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
            set_shown(true);
        }
        // SAFETY: own window timer.
        unsafe {
            let _ = SetTimer(Some(hwnd), HIDE_TIMER, AUTO_HIDE_MS, None);
        }
        true
    }

    /// Hides the mode hint popup if currently visible.
    pub fn hide() {
        guard::run((), hide_now, || {});
    }

    fn hide_now() {
        let Some((h, _, shown)) = state() else { return };
        if !shown || !mine(h) {
            return;
        }
        set_shown(false);
        // SAFETY: own timer and window.
        unsafe {
            let _ = KillTimer(Some(h), HIDE_TIMER);
        }
        if let Some(blank) = Frame::new(1, 1) {
            let size = SIZE { cx: blank.w, cy: blank.h };
            let src = POINT { x: 0, y: 0 };
            let b = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            // SAFETY: own window and blank DIB DC.
            unsafe {
                let _ = UpdateLayeredWindow(h, None, None, Some(&size), Some(blank.dc), Some(&src), COLORREF(0), Some(&b), ULW_ALPHA);
            }
        }
        // SAFETY: own window.
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }

    /// Stops timers and destroys this thread's mode hint popup on `Deactivate`.
    pub fn destroy() {
        guard::run((), || {
            hide_now();
            destroy_window();
        }, || {});
    }

    /// For `r2_tests`: returns `(hwnd, shown)` if the window currently exists on this thread.
    #[cfg(test)]
    pub fn window_for_test() -> Option<(HWND, bool)> {
        state().map(|(h, _, s)| (h, s))
    }
}

#[cfg(windows)]
pub use win_impl::{attempted, capture_from_context, destroy, hide, show, show_full_width, show_simplified, HintTarget};
#[cfg(all(windows, test))]
pub use win_impl::window_for_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_hint_glyph_returns_chinese_and_english_chars() {
        assert_eq!(mode_hint_glyph(false), 0x4E2D);
        assert_eq!(char::from_u32(u32::from(mode_hint_glyph(false))), Some('中'));
        assert_eq!(mode_hint_glyph(true), 0x82F1);
        assert_eq!(char::from_u32(u32::from(mode_hint_glyph(true))), Some('英'));
    }

    #[test]
    fn simplified_hint_glyph_returns_simplified_and_traditional_chars() {
        assert_eq!(GLYPH_SIMPLIFIED, 0x7C21);
        assert_eq!(GLYPH_TRADITIONAL, 0x7E41);
        assert_eq!(simplified_hint_glyph(true), GLYPH_SIMPLIFIED);
        assert_eq!(char::from_u32(u32::from(simplified_hint_glyph(true))), Some('簡'));
        assert_eq!(simplified_hint_glyph(false), GLYPH_TRADITIONAL);
        assert_eq!(char::from_u32(u32::from(simplified_hint_glyph(false))), Some('繁'));
        // Distinct from Chinese/English mode glyphs.
        assert_ne!(GLYPH_SIMPLIFIED, GLYPH_CHINESE);
        assert_ne!(GLYPH_SIMPLIFIED, GLYPH_ENGLISH);
        assert_ne!(GLYPH_TRADITIONAL, GLYPH_CHINESE);
        assert_ne!(GLYPH_TRADITIONAL, GLYPH_ENGLISH);
    }

    #[test]
    fn full_width_hint_glyph_returns_full_and_half_chars() {
        assert_eq!(GLYPH_FULL_WIDTH, 0x5168);
        assert_eq!(GLYPH_HALF_WIDTH, 0x534A);
        assert_eq!(full_width_hint_glyph(true), GLYPH_FULL_WIDTH);
        assert_eq!(char::from_u32(u32::from(full_width_hint_glyph(true))), Some('全'));
        assert_eq!(full_width_hint_glyph(false), GLYPH_HALF_WIDTH);
        assert_eq!(char::from_u32(u32::from(full_width_hint_glyph(false))), Some('半'));
        for other in [GLYPH_CHINESE, GLYPH_ENGLISH, GLYPH_SIMPLIFIED, GLYPH_TRADITIONAL] {
            assert_ne!(GLYPH_FULL_WIDTH, other);
            assert_ne!(GLYPH_HALF_WIDTH, other);
        }
    }

    #[test]
    fn seal_style_vermilion_filled_vs_hollow_across_themes() {
        let zh_light = seal_style(false, true);
        assert_eq!(zh_light, SealStyle { bg: 0xB83A2E, border: 0x9A2F25, fg: 0xFFFFFF, border_dip: 1 });

        let zh_dark = seal_style(false, false);
        assert_eq!(zh_dark, SealStyle { bg: 0xD4553F, border: 0xE6735F, fg: 0xFFFFFF, border_dip: 1 });

        let en_light = seal_style(true, true);
        assert_eq!(en_light, SealStyle { bg: 0xFFF9F7, border: 0xB83A2E, fg: 0xB83A2E, border_dip: 2 });

        let en_dark = seal_style(true, false);
        assert_eq!(en_dark, SealStyle { bg: 0x241D1C, border: 0xD4553F, fg: 0xD4553F, border_dip: 2 });

        // Filled vs hollow styles are distinctly separated in background, foreground, and rim thickness.
        assert_ne!(zh_light.bg, en_light.bg);
        assert_ne!(zh_light.fg, en_light.fg);
        assert_ne!(zh_light.border_dip, en_light.border_dip);
        assert_ne!(zh_dark.bg, en_dark.bg);
        assert_ne!(zh_dark.fg, en_dark.fg);
        assert_ne!(zh_dark.border_dip, en_dark.border_dip);
    }

    #[test]
    fn place_mode_hint_prefers_above_caret_and_clamps_to_work_area() {
        let work = Rect { left: 0, top: 0, right: 1920, bottom: 1040 };
        // Room above caret: places above anchor.top (never overlapping candidate window below anchor.bottom).
        let anchor = Rect { left: 300, top: 200, right: 320, bottom: 220 };
        assert_eq!(place_mode_hint(anchor, 28, 28, work), (300, 172));

        // Near top edge: falls back below anchor.bottom.
        let top_anchor = Rect { left: 300, top: 10, right: 320, bottom: 30 };
        assert_eq!(place_mode_hint(top_anchor, 28, 28, work), (300, 30));

        // Near right edge: clamps horizontally inside work.
        let right_anchor = Rect { left: 1910, top: 200, right: 1915, bottom: 220 };
        assert_eq!(place_mode_hint(right_anchor, 28, 28, work), (1892, 172));
    }
}
