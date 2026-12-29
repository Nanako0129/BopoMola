//! Non-activating 2D floating punctuation/symbol keypad (`Ctrl+Alt+,`, `WIN-PUNCT-KEYPAD-1` §2.1, §2.4).
//!
//! Architecture & security invariants (`[F4]`, `[F6]`, `[F7]`, `[F8]`):
//! - `WS_POPUP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED` + `WM_MOUSEACTIVATE => MA_NOACTIVATE`
//!   so opening, dragging, clicking, scrolling, and closing never steals focus from the foreground app.
//! - Zero `GWLP_USERDATA`, zero `cbWndExtra`, zero `SetPropW`, NEVER `ChangeWindowMessageFilter(Ex)`,
//!   NEVER `WM_USER`/`WM_APP`, empty window title (`PCWSTR::null()`, R2), zero `#[derive(Debug)]` on symbol structs.
//! - Manual `SetCapture`/`ReleaseCapture` drag on title bar (NEVER `HTCAPTION`/`WM_NCLBUTTONDOWN`); every abort,
//!   cancel, capture-change, hide, destroy, `WM_NCDESTROY`, and panic path clears state and releases capture.
//! - `STATE` `RefCell` borrow is dropped before every Win32 call and callback; `DISPATCHING` guards re-entrancy;
//!   `wnd_proc` is wrapped in `guard::run`.
//! - `attempted()` (`AtomicBool`, set strictly before class registration / window creation) protects `DllCanUnloadNow()`.
//! - `chewing-symbols.dat` is loaded through `dll::module_path()?.parent()` with step-by-step anti-reparse-point
//!   checks (`FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_TYPE_DISK`, `GetFileInformationByHandle`, `FILE_SHARE_READ | FILE_SHARE_DELETE`,
//!   `1..=65536` size check, `65537`-byte read cap), closing all handles before caching into `OnceLock`.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::candlayout::{self, Rect, MAX_FRAME_DIM};
use crate::keys::KeypadNavKey;
use shanjie_win_proto::symbols::{KeypadCategory, KeypadPage, KEYPAD_ROWS, KEYPAD_SLOTS};

// ---- Named visual & layout constants (all DIPs at 96 DPI, scaled by clamped DPI 96..=480) ----

/// Minimum clamped DPI (100% scale, protects against forged 0/tiny `WM_DPICHANGED`).
pub const MIN_DPI: u32 = 96;
/// Maximum clamped DPI (500% scale, bounds DIB allocation well below `MAX_FRAME_DIM = 8192`).
pub const MAX_DPI: u32 = 480;
/// Outer Fluent rounded-corner border thickness in DIPs (matches `cand.rs` 1 DIP).
const BORDER_DIP: i32 = 1;
/// Outer Fluent window corner radius in DIPs (matches `cand.rs` 8 DIP).
const WINDOW_RADIUS_DIP: i32 = 8;
/// Inner horizontal/vertical content padding in DIPs.
const PAD_DIP: i32 = 8;
/// Title bar height in DIPs (drag handle + `×` close button).
const TITLE_H_DIP: i32 = 30;
/// Close button (`×`) square hit size in DIPs.
const CLOSE_BTN_DIP: i32 = 24;
/// Category tab strip height in DIPs; every tab is in it.
const TAB_BAR_H_DIP: i32 = 28;
/// Gap between adjacent category tabs in DIPs.
const TAB_GAP_DIP: i32 = 4;
/// Vertical gap between title/tab bar and the 2D grid in DIPs.
const SECTION_GAP_DIP: i32 = 6;
/// Square symbol cell size in DIPs (sized for CJK full-width marks & color Emoji).
const CELL_SIZE_DIP: i32 = 34;
/// Gap between adjacent symbol cells in DIPs.
const CELL_GAP_DIP: i32 = 2;
/// Corner radius for highlighted/hovered cells and active category pills in DIPs.
const CELL_RADIUS_DIP: i32 = 4;
/// Left edge of each key row in quarters of a key: the stagger of a keyboard.
const ROW_OFFSET_QUARTERS: [i32; 4] = [0, 2, 3, 5];
/// Height of the line below the keys (page number and the keys that change what is shown) in DIPs.
const HINT_H_DIP: i32 = 20;
/// Key cap and hint line font size in DIPs.
const CAP_FONT_DIP: i32 = 9;
const HINT_FONT_DIP: i32 = 11;
/// How far the symbol is moved down and right in its cell to leave the corner to the key cap, in DIPs.
const SYMBOL_INSET_DIP: i32 = 6;
/// Title label font size in DIPs.
const TITLE_FONT_DIP: i32 = 12;
/// Category tab label font size in DIPs.
const TAB_FONT_DIP: i32 = 12;
/// Symbol cell glyph font size in DIPs.
const CELL_FONT_DIP: i32 = 17;
/// Wheel notch threshold matching Windows `WHEEL_DELTA` (120).
const WHEEL_DELTA: i32 = 120;

/// Clamps raw DPI into `[MIN_DPI, MAX_DPI]` (`96..=480`) to guard against forged/extreme `WM_DPICHANGED`.
pub const fn clamp_dpi(dpi: u32) -> u32 {
    if dpi < MIN_DPI {
        MIN_DPI
    } else if dpi > MAX_DPI {
        MAX_DPI
    } else {
        dpi
    }
}

/// Scales a DIP value by `dpi` (clamped to `96..=480`) with round-half-up.
pub const fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let d = clamp_dpi(dpi) as i64;
    let scaled = (dip as i64 * d + 48) / 96;
    if scaled < 0 {
        0
    } else if scaled > MAX_FRAME_DIM as i64 {
        MAX_FRAME_DIM
    } else {
        scaled as i32
    }
}

/// Action emitted by the keypad window callback (`R2`: omits `Debug`; zeroes symbol buffer on drop).
pub enum KeypadAction {
    Insert(SymbolUnits),
    Close,
    /// Emitted when an in-window redraw/present fails fail-closed so the TIP clears any `Suspended` candidate state.
    Aborted,
}

/// Owned UTF-16 symbol buffer that zeroes itself on `Drop` (`R2` defense-in-depth, omits `Debug`).
pub struct SymbolUnits(Vec<u16>);

impl SymbolUnits {
    pub fn new(units: Vec<u16>) -> Self {
        Self(units)
    }
    pub fn as_slice(&self) -> &[u16] {
        &self.0
    }
}

impl Drop for SymbolUnits {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

/// What the keypad shows (no `Debug`, no symbol strings stored here). A page is one board; a slot is one key of it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct KeypadNavState {
    pub cat_idx: usize,
    pub page_idx: usize,
    /// The highlighted slot, the one Enter types.
    pub sel_idx: usize,
    /// The pin: a symbol typed with a key leaves the keypad open, as a click always does.
    pub pinned: bool,
}

/// The slots of each key row: its first slot and its length.
fn row_span(row: usize) -> (usize, usize) {
    let len = |r: usize| KEYPAD_ROWS[r].len(); // ASCII
    ((0..row).map(len).sum(), len(row))
}

/// The row of a slot and the left edge of its key, in quarters of a key (the unit of the stagger).
fn slot_place(slot: usize) -> (usize, i32) {
    for row in 0..KEYPAD_ROWS.len() {
        let (first, len) = row_span(row);
        if slot < first + len {
            return (row, ROW_OFFSET_QUARTERS[row] + 4 * slot.saturating_sub(first) as i32);
        }
    }
    (KEYPAD_ROWS.len() - 1, 0)
}

fn filled(page: &KeypadPage, slot: usize) -> bool {
    page.slots.get(slot).is_some_and(Option::is_some)
}

impl KeypadNavState {
    pub fn page<'a>(&self, cats: &'a [KeypadCategory]) -> Option<&'a KeypadPage> {
        cats.get(self.cat_idx)?.pages.get(self.page_idx)
    }

    /// Brings every index into range; the highlight goes to the first symbol of the page when its own key has none.
    pub fn clamp_to(&mut self, cats: &[KeypadCategory]) {
        if self.cat_idx >= cats.len() {
            (self.cat_idx, self.page_idx) = (0, 0);
        }
        if self.page_idx >= cats.get(self.cat_idx).map_or(0, |c| c.pages.len()) {
            self.page_idx = 0;
        }
        self.sel_idx = match self.page(cats) {
            Some(p) if !filled(p, self.sel_idx) => (0..KEYPAD_SLOTS).find(|&i| filled(p, i)).unwrap_or(0),
            Some(_) => self.sel_idx,
            None => 0,
        };
    }

    fn turn_to(&mut self, cat: usize, page: usize, cats: &[KeypadCategory]) {
        (self.cat_idx, self.page_idx, self.sel_idx) = (cat, page, 0);
        self.clamp_to(cats);
    }

    pub fn select_category(&mut self, idx: usize, cats: &[KeypadCategory]) {
        if !cats.is_empty() {
            self.turn_to(idx.min(cats.len() - 1), 0, cats);
        }
    }

    /// Applies one key that only changes what is shown (returns `true` if it did). `Enter`, `Escape` and the character keys are the
    /// caller's.
    pub fn apply_nav(&mut self, nav: KeypadNavKey, cats: &[KeypadCategory]) -> bool {
        let before = *self;
        let Some(page) = self.page(cats) else { return false };
        let pages = cats[self.cat_idx].pages.len();
        match nav {
            KeypadNavKey::Left | KeypadNavKey::Right => {
                let step = if matches!(nav, KeypadNavKey::Left) { KEYPAD_SLOTS - 1 } else { 1 };
                let next = (1..KEYPAD_SLOTS).map(|n| (self.sel_idx + n * step) % KEYPAD_SLOTS).find(|&i| filled(page, i));
                self.sel_idx = next.unwrap_or(self.sel_idx);
            }
            KeypadNavKey::Up | KeypadNavKey::Down => {
                let (row, x) = slot_place(self.sel_idx);
                // The nearest symbol of the next row that has one; of two as near, the left one.
                let nearest = |r: usize| {
                    let (first, len) = row_span(r);
                    (first..first + len).filter(|&i| filled(page, i)).min_by_key(|&i| (slot_place(i).1 - x).abs())
                };
                let next = if matches!(nav, KeypadNavKey::Up) {
                    (0..row).rev().find_map(nearest)
                } else {
                    (row + 1..KEYPAD_ROWS.len()).find_map(nearest)
                };
                self.sel_idx = next.unwrap_or(self.sel_idx);
            }
            KeypadNavKey::NextCategory => self.turn_to((self.cat_idx + 1) % cats.len(), 0, cats),
            KeypadNavKey::PrevCategory => self.turn_to((self.cat_idx + cats.len() - 1) % cats.len(), 0, cats),
            KeypadNavKey::NextPage if pages > 1 => self.turn_to(self.cat_idx, (self.page_idx + 1) % pages, cats),
            KeypadNavKey::PrevPage if pages > 1 => self.turn_to(self.cat_idx, (self.page_idx + pages - 1) % pages, cats),
            KeypadNavKey::Pin => self.pinned = !self.pinned,
            _ => {}
        }
        *self != before
    }

    /// Applies one `WM_MOUSEWHEEL` raw `i16` delta with saturating accumulation, turning AT MOST one page per message (even on
    /// forged `i16::MAX` / `i16::MIN` deltas, `[F7]`) and stopping at the first and the last page. Returns `(next_accum, changed)`.
    pub fn apply_wheel(&mut self, accum: i32, delta_raw: i16, cats: &[KeypadCategory]) -> (i32, bool) {
        let pages = cats.get(self.cat_idx).map_or(0, |c| c.pages.len());
        let next = accum.saturating_add(i32::from(delta_raw));
        if pages <= 1 {
            return (0, false);
        }
        if next.abs() < WHEEL_DELTA {
            return (next, false);
        }
        let to = if next > 0 { self.page_idx.saturating_sub(1) } else { (self.page_idx + 1).min(pages - 1) };
        let changed = to != self.page_idx;
        if changed {
            self.turn_to(self.cat_idx, to, cats);
        }
        (0, changed)
    }
}

/// Interactive hit targets inside the keypad client area.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeypadHit {
    TitleBar,
    Pin,
    Close,
    Tab(usize),
    /// A key of the board, by slot; it may have no symbol on this page.
    Cell(usize),
}

/// Pixel geometry computed for one DPI and number of tabs.
#[derive(Clone)]
pub struct KeypadLayout {
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    pub border: i32,
    pub radius: i32,
    pub cell_radius: i32,
    pub title_font_px: i32,
    pub tab_font_px: i32,
    pub cell_font_px: i32,
    pub cap_font_px: i32,
    pub hint_font_px: i32,
    pub symbol_inset: i32,
    pub title_bar: Rect,
    pub title_text: Rect,
    pub pin_btn: Rect,
    pub close_btn: Rect,
    pub divider_y: i32,
    pub tabs: Vec<(usize, Rect)>,
    pub cells: Vec<(usize, Rect)>,
    pub hint: Rect,
}

impl KeypadLayout {
    pub fn compute(dpi: u32, cat_count: usize) -> Self {
        let dpi = clamp_dpi(dpi);
        let s = |dip: i32| scale_dip(dip, dpi);
        let border = s(BORDER_DIP).max(1);
        let pad = s(PAD_DIP);
        let title_h = s(TITLE_H_DIP);
        let close_sz = s(CLOSE_BTN_DIP);
        let tab_h = s(TAB_BAR_H_DIP);
        let tab_gap = s(TAB_GAP_DIP);
        let sec_gap = s(SECTION_GAP_DIP);
        let cell = s(CELL_SIZE_DIP);
        let gap = s(CELL_GAP_DIP);
        let hint_h = s(HINT_H_DIP);

        let rows = KEYPAD_ROWS.len();
        let row_left = |r: usize| s(ROW_OFFSET_QUARTERS[r] * (CELL_SIZE_DIP + CELL_GAP_DIP) / 4);
        let row_w = |r: usize| row_left(r) + KEYPAD_ROWS[r].len() as i32 * (cell + gap) - gap;
        let grid_w = (0..rows).map(row_w).max().unwrap_or(0);
        let grid_h = rows as i32 * (cell + gap) - gap;
        let w = (border * 2 + pad * 2 + grid_w).min(MAX_FRAME_DIM);
        let h = (border * 2 + title_h + 1 + sec_gap + tab_h + sec_gap + grid_h + hint_h + pad / 2).min(MAX_FRAME_DIM);

        let inner_left = border + pad;
        let inner_right = w - border - pad;

        let close_btn = Rect {
            left: inner_right - close_sz,
            top: border + (title_h - close_sz) / 2,
            right: inner_right,
            bottom: border + (title_h - close_sz) / 2 + close_sz,
        };
        let pin_btn = Rect {
            left: close_btn.left - pad / 2 - close_sz,
            right: close_btn.left - pad / 2,
            ..close_btn
        };
        let title_bar = Rect {
            left: border,
            top: border,
            right: pin_btn.left,
            bottom: border + title_h,
        };
        let title_text = Rect {
            left: inner_left,
            top: border,
            right: pin_btn.left - pad / 2,
            bottom: border + title_h,
        };
        let divider_y = border + title_h;

        let tab_top = divider_y + 1 + sec_gap;
        // Every tab is shown; the edges are cut from the whole width so that rounding leaves no gap at the right.
        let n = cat_count as i32;
        let span = inner_right - inner_left + tab_gap;
        let tabs = (0..n)
            .map(|i| {
                let left = inner_left + span * i / n;
                let right = (inner_left + span * (i + 1) / n - tab_gap).max(left + 1);
                (i as usize, Rect { left, top: tab_top, right, bottom: tab_top + tab_h })
            })
            .collect();

        let grid_top = tab_top + tab_h + sec_gap;
        let mut cells = Vec::with_capacity(KEYPAD_SLOTS);
        for row in 0..rows {
            let (first, len) = row_span(row);
            for col in 0..len {
                let left = inner_left + row_left(row) + col as i32 * (cell + gap);
                let top = grid_top + row as i32 * (cell + gap);
                cells.push((first + col, Rect { left, top, right: left + cell, bottom: top + cell }));
            }
        }
        let hint = Rect { left: inner_left, top: grid_top + grid_h, right: inner_right, bottom: grid_top + grid_h + hint_h };

        Self {
            w,
            h,
            dpi,
            border,
            radius: s(WINDOW_RADIUS_DIP),
            cell_radius: s(CELL_RADIUS_DIP),
            title_font_px: s(TITLE_FONT_DIP).max(1),
            tab_font_px: s(TAB_FONT_DIP).max(1),
            cell_font_px: s(CELL_FONT_DIP).max(1),
            cap_font_px: s(CAP_FONT_DIP).max(1),
            hint_font_px: s(HINT_FONT_DIP).max(1),
            symbol_inset: s(SYMBOL_INSET_DIP),
            title_bar,
            title_text,
            pin_btn,
            close_btn,
            divider_y,
            tabs,
            cells,
            hint,
        }
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<KeypadHit> {
        if contains(self.close_btn, x, y) {
            return Some(KeypadHit::Close);
        }
        if contains(self.pin_btn, x, y) {
            return Some(KeypadHit::Pin);
        }
        if contains(self.title_bar, x, y) {
            return Some(KeypadHit::TitleBar);
        }
        for &(ci, r) in &self.tabs {
            if contains(r, x, y) {
                return Some(KeypadHit::Tab(ci));
            }
        }
        for &(idx, r) in &self.cells {
            if contains(r, x, y) {
                return Some(KeypadHit::Cell(idx));
            }
        }
        None
    }
}

const fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Clamps `(x, y)` so a `w x h` keypad stays completely inside `work` (`rcWork`).
pub fn clamp_to_work(x: i32, y: i32, w: i32, h: i32, work: Rect) -> (i32, i32) {
    let max_x = work.right.saturating_sub(w).max(work.left);
    let max_y = work.bottom.saturating_sub(h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

/// Places the keypad initially (near caret if `anchor` is `Some`, else bottom-right margin of `work`),
/// or restores a remembered `(x, y)` always clamped to `work`.
pub fn place_keypad(remembered: Option<(i32, i32)>, anchor: Option<Rect>, w: i32, h: i32, work: Rect) -> (i32, i32) {
    if let Some((rx, ry)) = remembered {
        return clamp_to_work(rx, ry, w, h, work);
    }
    if let Some(a) = anchor {
        let (x, y) = candlayout::place(a, w, h, work);
        return clamp_to_work(x, y, w, h, work);
    }
    let margin = 24;
    let x = work.right.saturating_sub(w).saturating_sub(margin);
    let y = work.bottom.saturating_sub(h).saturating_sub(margin);
    clamp_to_work(x, y, w, h, work)
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use crate::dll;
    use crate::guard;
    use shanjie_win_proto::symbols::{SymbolMenu, FILE_MAX};
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
    use std::sync::{Mutex, Once, OnceLock, PoisonError};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F};
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_DEBUG_LEVEL_NONE, D2D1_DRAW_TEXT_OPTIONS,
        D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_MULTI_THREADED,
        D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
        D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
        MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, GetFileSizeEx, GetFileType, ReadFile, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, OPEN_EXISTING,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetAncestor, GetCursorPos, GetWindowRect, GetWindowThreadProcessId, IsWindow,
        RegisterClassExW, SetWindowPos, ShowWindow, UpdateLayeredWindow, CS_IME, GA_ROOT, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    /// `WM_MOUSELEAVE` (`WinUser.h`, `0x02A3`).
    const WM_MOUSELEAVE: u32 = 0x02A3;

    #[cfg(feature = "release-ids")]
    const CLASS_NAME: PCWSTR = w!("ShanjiePunctKeypad");
    #[cfg(not(feature = "release-ids"))]
    const CLASS_NAME: PCWSTR = w!("ShanjieDevPunctKeypad");

    const FONT: PCWSTR = w!("Microsoft JhengHei UI");
    const LOCALE: PCWSTR = w!("zh-TW");
    const TRIM: DWRITE_TRIMMING = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0,
        delimiterCount: 0,
    };

    /// Window header title rendered on canvas (NOT Win32 window text — `GetWindowTextLengthW == 0`, R2): `"標點符號小鍵盤"`.
    const HEADER_TITLE: [u16; 7] = [0x6A19, 0x9EDE, 0x7B26, 0x865F, 0x5C0F, 0x9375, 0x76E4];
    /// The icon font of Windows 10 and 11, and its Pin and Unpin glyphs.
    const ICON_FONT: PCWSTR = w!("Segoe MDL2 Assets");
    const ICON_PIN: [u16; 1] = [0xE718];
    const ICON_UNPIN: [u16; 1] = [0xE77A];

    pub type ActionCb = Rc<dyn Fn(KeypadAction)>;

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: owned handle opened by `CreateFileW`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn wide_nul(path: &Path) -> Option<Vec<u16>> {
        let mut w: Vec<u16> = path.as_os_str().encode_wide().collect();
        if w.is_empty() || w.contains(&0) {
            return None;
        }
        w.push(0);
        Some(w)
    }

    fn open_path(path: &Path, access: u32, share: FILE_SHARE_MODE, dir: bool) -> Option<OwnedHandle> {
        let w = wide_nul(path)?;
        let flags = if dir {
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT
        };
        // SAFETY: NUL-terminated path; handle closed by `OwnedHandle`.
        unsafe { CreateFileW(PCWSTR(w.as_ptr()), access, share, None, OPEN_EXISTING, flags, None) }
            .ok()
            .map(OwnedHandle)
    }

    fn handle_file_info(h: HANDLE) -> Option<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: live handle from `CreateFileW`.
        if unsafe { GetFileType(h) } != FILE_TYPE_DISK {
            return None;
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: live handle and valid out struct.
        unsafe { GetFileInformationByHandle(h, &mut info) }.ok()?;
        Some(info)
    }

    fn is_non_reparse_dir(h: HANDLE) -> bool {
        let Some(info) = handle_file_info(h) else {
            return false;
        };
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
    }

    /// Loads and parses `<install_dir>\data\lexicon\chewing-symbols.dat` with step-by-step
    /// anti-reparse-point verification (`[F6]`):
    /// 1. Verifies `data` and `data\lexicon` are `FILE_TYPE_DISK`, `DIRECTORY`, and `!REPARSE_POINT`.
    /// 2. Opens `chewing-symbols.dat` with `FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_READ_DATA | FILE_READ_ATTRIBUTES`,
    ///    and `FILE_SHARE_READ | FILE_SHARE_DELETE`.
    /// 3. Verifies `FILE_TYPE_DISK`, `!DIRECTORY && !REPARSE_POINT`, `GetFileSizeEx` in `1..=65536`.
    /// 4. Reads at most `FILE_MAX + 1` (65537) bytes via `ReadFile` and rejects `0` or `> 65536`.
    /// 5. Closes all handles immediately before returning parsed categories.
    pub(crate) fn load_categories_from_dir(install_dir: &Path) -> Option<Vec<KeypadCategory>> {
        let dir_share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let data_dir = install_dir.join("data");
        let data_h = open_path(&data_dir, FILE_READ_ATTRIBUTES.0, dir_share, true)?;
        if !is_non_reparse_dir(data_h.0) {
            return None;
        }
        let lex_dir = data_dir.join("lexicon");
        let lex_h = open_path(&lex_dir, FILE_READ_ATTRIBUTES.0, dir_share, true)?;
        if !is_non_reparse_dir(lex_h.0) {
            return None;
        }
        let file_path = lex_dir.join("chewing-symbols.dat");
        let fh = open_path(
            &file_path,
            FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            false,
        )?;
        let info = handle_file_info(fh.0)?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        {
            return None;
        }
        let mut size = 0i64;
        // SAFETY: live disk file handle and valid out pointer.
        if unsafe { GetFileSizeEx(fh.0, &mut size) }.is_err() || !(1..=FILE_MAX as i64).contains(&size) {
            return None;
        }
        let mut buf = vec![0u8; FILE_MAX + 1];
        let mut total = 0usize;
        while total < buf.len() {
            let mut n = 0u32;
            // SAFETY: synchronous file handle; `buf[total..]` is writable and `n` is a valid out pointer.
            if unsafe { ReadFile(fh.0, Some(&mut buf[total..]), Some(&mut n), None) }.is_err() {
                return None;
            }
            if n == 0 {
                break;
            }
            total += n as usize;
        }
        // Close all OS handles immediately before parsing/caching.
        drop(fh);
        drop(lex_h);
        drop(data_h);
        if total == 0 || total > FILE_MAX {
            return None;
        }
        buf.truncate(total);
        let menu = SymbolMenu::parse(&buf)?;
        let cats = menu.to_keypad_categories();
        (!cats.is_empty()).then_some(cats)
    }

    static SYMBOLS: OnceLock<Option<Vec<KeypadCategory>>> = OnceLock::new();

    #[cfg(test)]
    thread_local! {
        static TEST_CATEGORIES: RefCell<Option<Option<Vec<KeypadCategory>>>> = const { RefCell::new(None) };
    }

    #[cfg(test)]
    pub(crate) fn set_test_categories(cats: Option<Vec<KeypadCategory>>) {
        TEST_CATEGORIES.with(|c| {
            *c.borrow_mut() = Some(cats);
        });
    }

    #[cfg(test)]
    pub(crate) fn clear_test_categories() {
        TEST_CATEGORIES.with(|c| {
            *c.borrow_mut() = None;
        });
    }

    fn with_categories<R>(f: impl FnOnce(&[KeypadCategory]) -> R) -> Option<R> {
        let mut f = Some(f);
        #[cfg(test)]
        {
            let override_res = TEST_CATEGORIES.with(|c| {
                c.borrow().as_ref().map(|opt| opt.as_deref().map(|cats| f.take().unwrap()(cats)))
            });
            if let Some(res) = override_res {
                return res;
            }
        }
        let cats = SYMBOLS.get_or_init(|| {
            let dir = dll::module_path().and_then(|p| p.parent().map(|d| d.to_path_buf()))?;
            load_categories_from_dir(&dir)
        });
        cats.as_deref().map(f.take().unwrap())
    }

    /// True iff `data\lexicon\chewing-symbols.dat` loaded and parsed at least one category.
    pub fn symbols_loaded() -> bool {
        with_categories(|c| !c.is_empty()).unwrap_or(false)
    }

    // ---- Theme palette (aligned with `cand.rs` Fluent light/dark) ----

    struct Theme {
        window: u32,
        border: u32,
        divider: u32,
        selected: u32,
        hover: u32,
        accent: u32,
        text: u32,
        muted: u32,
        /// The cap of a key without a symbol: readable, but behind the others.
        cap_empty: u32,
        tab_active_bg: u32,
        tab_active_fg: u32,
    }

    const LIGHT: Theme = Theme {
        window: 0xF9F9F9,
        border: 0xE0E0E0,
        divider: 0xEFEBEF,
        selected: 0xE5F1FB,
        hover: 0xF0F0F0,
        accent: 0x0067C0,
        text: 0x1A1A1A,
        muted: 0x5F5F5F,
        cap_empty: 0x949494,
        tab_active_bg: 0x0067C0,
        tab_active_fg: 0xFFFFFF,
    };

    const DARK: Theme = Theme {
        window: 0x2C2C2C,
        border: 0x1F1F1F,
        divider: 0x393C39,
        selected: 0x3A4A5A,
        hover: 0x383838,
        accent: 0x4CC2FF,
        text: 0xFFFFFF,
        muted: 0xCFCFCF,
        cap_empty: 0x828282,
        tab_active_bg: 0x4CC2FF,
        tab_active_fg: 0x111111,
    };

    static LIGHT_THEME: AtomicI8 = AtomicI8::new(-1);

    fn light_theme() -> bool {
        match LIGHT_THEME.load(Ordering::Relaxed) {
            -1 => {
                let mut data = 1u32;
                let mut size = std::mem::size_of::<u32>() as u32;
                // SAFETY: `data` and `size` are live locals sized for one DWORD.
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
        D2D_RECT_F {
            left: r.left as f32,
            top: r.top as f32,
            right: r.right as f32,
            bottom: r.bottom as f32,
        }
    }

    fn rounded(r: Rect, radius: i32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: rect_f(r),
            radiusX: radius.max(0) as f32,
            radiusY: radius.max(0) as f32,
        }
    }

    fn origin<T>(x: f32, y: f32) -> T {
        const { assert!(std::mem::size_of::<T>() == 8) };
        // SAFETY: `T` is `windows_numerics::Vector2` (`[f32; 2]`, `repr(C)`) at every call site.
        unsafe { std::mem::transmute_copy(&[x, y]) }
    }

    // ---- Factories & DIB Frame ----

    struct Factories {
        d2d: ID2D1Factory,
        dw: IDWriteFactory,
    }

    static FACTORIES: Mutex<Option<Factories>> = Mutex::new(None);

    fn factories() -> Option<(ID2D1Factory, IDWriteFactory)> {
        let mut g = FACTORIES.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            let opts = D2D1_FACTORY_OPTIONS { debugLevel: D2D1_DEBUG_LEVEL_NONE };
            // SAFETY: plain factory creation; no debug layer in any build.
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
            if w <= 0 || h <= 0 || w > MAX_FRAME_DIM || h > MAX_FRAME_DIM {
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
            // SAFETY: memory DC and zeroed DIB section within `1..=8192`.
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
            // SAFETY: DC and bitmap created in `new`, released once.
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }

    struct DpiScope(DPI_AWARENESS_CONTEXT);

    impl DpiScope {
        fn enter() -> Self {
            // SAFETY: no preconditions; restores previous context on drop.
            Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
        }
    }

    impl Drop for DpiScope {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                // SAFETY: restores the context captured in `enter`.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    fn make_text_format(dw: &IDWriteFactory, font: PCWSTR, px: i32, centered: bool, bold: bool) -> Option<IDWriteTextFormat> {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        // SAFETY: plain DirectWrite calls with live arguments.
        unsafe {
            let f = dw
                .CreateTextFormat(font, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px.max(1) as f32, LOCALE)
                .ok()?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
            f.SetTextAlignment(if centered { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING }).ok()?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
            let sign = dw.CreateEllipsisTrimmingSign(&f).ok()?;
            f.SetTrimming(&TRIM, &sign).ok()?;
            Some(f)
        }
    }

    fn draw_keypad(
        d2d: &ID2D1Factory,
        dw: &IDWriteFactory,
        layout: &KeypadLayout,
        nav: &KeypadNavState,
        hover: Option<KeypadHit>,
        cats: &[KeypadCategory],
        light: bool,
    ) -> Option<Frame> {
        let theme = if light { &LIGHT } else { &DARK };
        let frame = Frame::new(layout.w, layout.h)?;
        let title_fmt = make_text_format(dw, FONT, layout.title_font_px, false, true)?;
        let tab_fmt = make_text_format(dw, FONT, layout.tab_font_px, true, false)?;
        let cell_fmt = make_text_format(dw, FONT, layout.cell_font_px, true, false)?;
        let cap_fmt = make_text_format(dw, FONT, layout.cap_font_px, false, false)?;
        let hint_fmt = make_text_format(dw, FONT, layout.hint_font_px, true, false)?;
        let icon_fmt = make_text_format(dw, ICON_FONT, layout.title_font_px, true, false)?;

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let opts = D2D1_DRAW_TEXT_OPTIONS(D2D1_DRAW_TEXT_OPTIONS_CLIP.0 | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT.0);

        // SAFETY: software DC render target bound to `frame.dc` strictly inside this function.
        unsafe {
            let rt: ID2D1DCRenderTarget = d2d.CreateDCRenderTarget(&props).ok()?;
            rt.BindDC(frame.dc, &RECT { left: 0, top: 0, right: frame.w, bottom: frame.h }).ok()?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(&color(theme.border), None).ok()?;

            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F::default()));

            // Outer border & Fluent background.
            let outer = Rect { left: 0, top: 0, right: layout.w, bottom: layout.h };
            rt.FillRoundedRectangle(&rounded(outer, layout.radius), &brush);
            brush.SetColor(&color(theme.window));
            let inner = Rect {
                left: layout.border,
                top: layout.border,
                right: layout.w - layout.border,
                bottom: layout.h - layout.border,
            };
            rt.FillRoundedRectangle(&rounded(inner, (layout.radius - layout.border).max(0)), &brush);

            // Title bar text & divider.
            brush.SetColor(&color(theme.text));
            rt.DrawText(&HEADER_TITLE, &title_fmt, &rect_f(layout.title_text), &brush, opts, Default::default());

            // Pin button: filled while pinned.
            if nav.pinned || hover == Some(KeypadHit::Pin) {
                brush.SetColor(&color(if nav.pinned { theme.tab_active_bg } else { theme.hover }));
                rt.FillRoundedRectangle(&rounded(layout.pin_btn, layout.cell_radius), &brush);
            }
            brush.SetColor(&color(if nav.pinned { theme.tab_active_fg } else { theme.muted }));
            let icon = if nav.pinned { &ICON_UNPIN } else { &ICON_PIN };
            rt.DrawText(icon, &icon_fmt, &rect_f(layout.pin_btn), &brush, opts, Default::default());

            // Close button (`×`).
            if hover == Some(KeypadHit::Close) {
                brush.SetColor(&color(theme.hover));
                rt.FillRoundedRectangle(&rounded(layout.close_btn, layout.cell_radius), &brush);
            }
            brush.SetColor(&color(theme.muted));
            let cx = (layout.close_btn.left + layout.close_btn.right) as f32 * 0.5;
            let cy = (layout.close_btn.top + layout.close_btn.bottom) as f32 * 0.5;
            let half = ((layout.close_btn.right - layout.close_btn.left) as f32 * 0.22).max(3.0);
            let stroke = (layout.dpi as f32 / 96.0).max(1.0) * 1.25;
            rt.DrawLine(origin(cx - half, cy - half), origin(cx + half, cy + half), &brush, stroke, None::<&ID2D1StrokeStyle>);
            rt.DrawLine(origin(cx + half, cy - half), origin(cx - half, cy + half), &brush, stroke, None::<&ID2D1StrokeStyle>);

            // Header divider line.
            brush.SetColor(&color(theme.divider));
            let dy = layout.divider_y as f32 + 0.5;
            rt.DrawLine(
                origin(layout.border as f32, dy),
                origin((layout.w - layout.border) as f32, dy),
                &brush,
                1.0,
                None::<&ID2D1StrokeStyle>,
            );

            // Category tab pills.
            for &(ci, r) in &layout.tabs {
                let active = ci == nav.cat_idx;
                if active {
                    brush.SetColor(&color(theme.tab_active_bg));
                    rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                    brush.SetColor(&color(theme.tab_active_fg));
                } else {
                    if hover == Some(KeypadHit::Tab(ci)) {
                        brush.SetColor(&color(theme.hover));
                        rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                    }
                    brush.SetColor(&color(theme.text));
                }
                if let Some(cat) = cats.get(ci) {
                    rt.DrawText(&cat.name_utf16, &tab_fmt, &rect_f(r), &brush, opts, Default::default());
                }
            }

            // The board: every key with its cap in the corner; a key without a symbol has only the cap.
            if let Some(page) = nav.page(cats) {
                for (&(idx, r), cap) in layout.cells.iter().zip(KEYPAD_ROWS.iter().flat_map(|row| row.encode_utf16())) {
                    let sym = page.slots.get(idx).and_then(Option::as_ref);
                    if sym.is_some() && idx == nav.sel_idx {
                        brush.SetColor(&color(theme.selected));
                        rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                        brush.SetColor(&color(theme.accent));
                        rt.DrawRoundedRectangle(&rounded(r, layout.cell_radius), &brush, 1.25, None::<&ID2D1StrokeStyle>);
                    } else {
                        if sym.is_some() && hover == Some(KeypadHit::Cell(idx)) {
                            brush.SetColor(&color(theme.hover));
                            rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                        }
                        brush.SetColor(&color(theme.divider));
                        rt.DrawRoundedRectangle(&rounded(r, layout.cell_radius), &brush, 1.0, None::<&ID2D1StrokeStyle>);
                    }
                    let corner = Rect { left: r.left + layout.symbol_inset / 2, bottom: r.top + layout.cap_font_px * 3 / 2, ..r };
                    brush.SetColor(&color(if sym.is_some() { theme.accent } else { theme.cap_empty }));
                    rt.DrawText(&[cap], &cap_fmt, &rect_f(corner), &brush, opts, Default::default());
                    if let Some(sym) = sym {
                        let body = Rect { left: r.left + layout.symbol_inset, top: r.top + layout.symbol_inset, ..r };
                        brush.SetColor(&color(theme.text));
                        rt.DrawText(sym, &cell_fmt, &rect_f(body), &brush, opts, Default::default());
                    }
                }
            }

            // Where in the tab this is, and the keys that change what is shown.
            let pages = cats.get(nav.cat_idx).map_or(0, |c| c.pages.len());
            let pin = if nav.pinned { "取消釘住" } else { "釘住" };
            let hint = if pages > 1 {
                format!("第 {}／{pages} 頁　空白鍵：下一頁　Tab：換分類　`：{pin}", nav.page_idx + 1)
            } else {
                format!("Tab：換分類　`：{pin}　Esc：關閉")
            };
            let hint: Vec<u16> = hint.encode_utf16().collect();
            brush.SetColor(&color(theme.muted));
            rt.DrawText(&hint, &hint_fmt, &rect_f(layout.hint), &brush, opts, Default::default());

            rt.EndDraw(None, None).ok()?;
        }
        Some(frame)
    }

    // ---- Thread-local window state, drag, and re-entrancy protection ----

    #[derive(Clone, Copy)]
    struct DragState {
        offset_x: i32,
        offset_y: i32,
    }

    struct State {
        hwnd: HWND,
        owner: HWND,
        shown: bool,
        x: i32,
        y: i32,
        dpi: u32,
        nav: KeypadNavState,
        layout: KeypadLayout,
        hover: Option<KeypadHit>,
        pressed: Option<KeypadHit>,
        dragging: Option<DragState>,
        tracking_leave: bool,
        wheel_accum: i32,
        remembered_pos: Option<(i32, i32)>,
        on_action: Option<ActionCb>,
    }

    impl State {
        fn clear_transient(&mut self) {
            self.hover = None;
            self.pressed = None;
            self.dragging = None;
            self.tracking_leave = false;
            self.wheel_accum = 0;
        }
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
        static DISPATCHING: Cell<bool> = const { Cell::new(false) };
        static IN_DPI_CHANGE: Cell<bool> = const { Cell::new(false) };
    }

    struct DispatchGuard;

    impl DispatchGuard {
        fn enter() -> Option<Self> {
            DISPATCHING.with(|d| {
                if d.get() {
                    None
                } else {
                    d.set(true);
                    Some(Self)
                }
            })
        }
    }

    impl Drop for DispatchGuard {
        fn drop(&mut self) {
            DISPATCHING.with(|d| d.set(false));
        }
    }

    /// Separate re-entrancy guard for `WM_DPICHANGED` so `abort_on_redraw_failure(true)` can still
    /// deliver `KeypadAction::Aborted` through `DispatchGuard` without self-blocking.
    struct DpiChangeGuard;

    impl DpiChangeGuard {
        fn enter() -> Option<Self> {
            IN_DPI_CHANGE.with(|d| {
                if d.get() {
                    None
                } else {
                    d.set(true);
                    Some(Self)
                }
            })
        }
    }

    impl Drop for DpiChangeGuard {
        fn drop(&mut self) {
            IN_DPI_CHANGE.with(|d| d.set(false));
        }
    }

    /// Set strictly BEFORE any `STATE` TLS touch or class registration / window creation to lock `DllCanUnloadNow()` (`[F4]`, S5-SECURE F1).
    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    static CLASS: Once = Once::new();
    static CLASS_OK: AtomicBool = AtomicBool::new(false);

    pub fn attempted() -> bool {
        ATTEMPTED.load(Ordering::Acquire)
    }

    #[cfg(test)]
    thread_local! {
        /// Per-thread `!needs_drop` probe recording whether this thread has ever accessed `STATE` TLS.
        static THREAD_STATE_TOUCHED: Cell<bool> = const { Cell::new(false) };
    }

    #[cfg(test)]
    pub(crate) fn thread_touched_for_test() -> bool {
        THREAD_STATE_TOUCHED.with(Cell::get)
    }

    fn with_state<R>(f: impl FnOnce(&RefCell<Option<State>>) -> R) -> R {
        ATTEMPTED.store(true, Ordering::Release);
        #[cfg(test)]
        THREAD_STATE_TOUCHED.with(|c| c.set(true));
        STATE.with(f)
    }

    fn mine(h: HWND) -> bool {
        // SAFETY: plain queries on a possibly stale handle.
        unsafe { !h.0.is_null() && IsWindow(Some(h)).as_bool() && GetWindowThreadProcessId(h, None) == GetCurrentThreadId() }
    }

    fn release_capture_if_owned(hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }
        // SAFETY: thread-local capture query/release; called strictly outside any `STATE` borrow.
        unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
    }

    fn pick_owner(hint: HWND) -> HWND {
        let root = |h: HWND| -> HWND {
            if h.0.is_null() {
                return HWND::default();
            }
            // SAFETY: plain query.
            let r = unsafe { GetAncestor(h, GA_ROOT) };
            if mine(r) {
                r
            } else {
                HWND::default()
            }
        };
        let a = root(hint);
        if !a.0.is_null() {
            return a;
        }
        // SAFETY: plain query.
        root(unsafe { GetFocus() })
    }

    fn register_class() -> bool {
        ATTEMPTED.store(true, Ordering::Release);
        CLASS.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_IME,
                lpfnWndProc: Some(wnd_proc),
                hInstance: dll::module().into(),
                lpszClassName: CLASS_NAME,
                cbWndExtra: 0,
                ..Default::default()
            };
            // SAFETY: fully initialized DLL-private class; never unregistered (`attempted()`).
            CLASS_OK.store(unsafe { RegisterClassExW(&wc) } != 0, Ordering::Release);
        });
        CLASS_OK.load(Ordering::Acquire)
    }

    fn present(hwnd: HWND, frame: &Frame, x: i32, y: i32) -> bool {
        let dst = POINT { x, y };
        let size = SIZE { cx: frame.w, cy: frame.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: window of this thread and live memory DC.
        unsafe {
            UpdateLayeredWindow(hwnd, None, Some(&dst), Some(&size), Some(frame.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA)
        }
        .is_ok()
    }

    fn client_xy(lparam: LPARAM) -> (i32, i32) {
        let raw = lparam.0;
        let x = (raw & 0xFFFF) as i16 as i32;
        let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    fn monitor_work_for_point(pt: POINT) -> Option<Rect> {
        // SAFETY: plain Win32 monitor query.
        unsafe {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                Some(Rect {
                    left: mi.rcWork.left,
                    top: mi.rcWork.top,
                    right: mi.rcWork.right,
                    bottom: mi.rcWork.bottom,
                })
            } else {
                None
            }
        }
    }

    fn monitor_work_for_hwnd(hwnd: HWND) -> Option<Rect> {
        // SAFETY: plain Win32 monitor query.
        unsafe {
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                Some(Rect {
                    left: mi.rcWork.left,
                    top: mi.rcWork.top,
                    right: mi.rcWork.right,
                    bottom: mi.rcWork.bottom,
                })
            } else {
                None
            }
        }
    }

    fn abort_on_redraw_failure(notify: bool) {
        let cb = if notify {
            with_state(|s| s.try_borrow().ok().and_then(|g| g.as_ref().and_then(|st| st.on_action.clone())))
        } else {
            None
        };
        // Fail closed: hide the keypad first so stale `st.layout` can never be clicked against mutated `st.nav`.
        hide();
        if let Some(cb) = cb {
            dispatch_action(cb, KeypadAction::Aborted);
        }
    }

    fn redraw_current(notify_on_abort: bool) -> bool {
        let snap = with_state(|s| {
            let Ok(g) = s.try_borrow() else { return None };
            let st = g.as_ref()?;
            if !st.shown || !mine(st.hwnd) {
                return None;
            }
            Some((st.hwnd, st.x, st.y, st.dpi, st.nav, st.hover))
        });
        let Some((hwnd, x, y, dpi, mut nav, hover)) = snap else {
            return false;
        };
        let _dpi = DpiScope::enter();
        let Some((d2d, dw)) = factories() else {
            abort_on_redraw_failure(notify_on_abort);
            return false;
        };
        let light = light_theme();
        let built = with_categories(|cats| {
            nav.clamp_to(cats);
            let layout = KeypadLayout::compute(dpi, cats.len());
            let frame = draw_keypad(&d2d, &dw, &layout, &nav, hover, cats, light)?;
            Some((layout, frame, nav))
        })
        .flatten();
        let Some((layout, frame, nav)) = built else {
            abort_on_redraw_failure(notify_on_abort);
            return false;
        };
        if present(hwnd, &frame, x, y) {
            with_state(|s| {
                if let Ok(mut g) = s.try_borrow_mut() {
                    if let Some(st) = g.as_mut() {
                        if st.hwnd == hwnd {
                            st.nav = nav;
                            st.layout = layout;
                        }
                    }
                }
            });
            true
        } else {
            abort_on_redraw_failure(notify_on_abort);
            false
        }
    }

    fn dispatch_action(cb: ActionCb, action: KeypadAction) {
        let Some(_guard) = DispatchGuard::enter() else { return };
        cb(action);
    }

    fn is_immersive_color_set(lparam: LPARAM) -> bool {
        const NAME: [u16; 17] = [
            b'I' as u16, b'm' as u16, b'm' as u16, b'e' as u16, b'r' as u16, b's' as u16, b'i' as u16, b'v' as u16,
            b'e' as u16, b'C' as u16, b'o' as u16, b'l' as u16, b'o' as u16, b'r' as u16, b'S' as u16, b'e' as u16,
            b't' as u16,
        ];
        let p = lparam.0 as *const u16;
        if p.is_null() {
            return false;
        }
        for (i, want) in NAME.iter().enumerate() {
            // SAFETY: OS passes a NUL-terminated string; mismatch or NUL stops before end.
            if unsafe { *p.add(i) } != *want {
                return false;
            }
        }
        // SAFETY: 17 units matched, so next unit is at least NUL.
        unsafe { *p.add(NAME.len()) == 0 }
    }

    /// Hardened non-activating window procedure (`[F7]`):
    /// - `WM_MOUSEACTIVATE => MA_NOACTIVATE`
    /// - Manual `SetCapture`/`ReleaseCapture` drag on title bar (NEVER `HTCAPTION`)
    /// - Paired `WM_LBUTTONDOWN` -> `WM_LBUTTONUP` on identical hit target
    /// - `WM_MOUSEWHEEL` saturating `i16 -> i32`, turning AT MOST 1 page per message
    /// - `WM_DPICHANGED` clamped to `96..=480`, never dereferencing `lparam`, zero `RefCell` borrow across Win32 calls
    /// - `WM_CANCELMODE` / `WM_CAPTURECHANGED` / `WM_NCDESTROY` / panic paths clear state & release capture.
    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        guard::run(
            LRESULT(0),
            || match msg {
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                WM_LBUTTONDOWN => {
                    let (x, y) = client_xy(lparam);
                    let start_drag = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return false };
                        let Some(st) = g.as_mut() else { return false };
                        if st.hwnd != hwnd || !st.shown {
                            st.pressed = None;
                            st.dragging = None;
                            return false;
                        }
                        match st.layout.hit_test(x, y) {
                            Some(KeypadHit::TitleBar) => {
                                st.pressed = None;
                                st.dragging = Some(DragState { offset_x: x, offset_y: y });
                                true
                            }
                            other => {
                                st.dragging = None;
                                st.pressed = other;
                                false
                            }
                        }
                    });
                    if start_drag {
                        // SAFETY: called strictly outside `STATE` borrow.
                        unsafe {
                            let _ = SetCapture(hwnd);
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSEMOVE => {
                    let drag_info = with_state(|s| {
                        let Ok(g) = s.try_borrow() else { return None };
                        let st = g.as_ref()?;
                        if st.hwnd != hwnd || !st.shown {
                            return None;
                        }
                        st.dragging.map(|d| (d, st.layout.w, st.layout.h))
                    });
                    if let Some((drag, w, h)) = drag_info {
                        let mut pt = POINT::default();
                        // SAFETY: plain Win32 query outside `STATE` borrow.
                        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                            let raw_x = pt.x.saturating_sub(drag.offset_x);
                            let raw_y = pt.y.saturating_sub(drag.offset_y);
                            let (nx, ny) = match monitor_work_for_point(pt) {
                                Some(work) => clamp_to_work(raw_x, raw_y, w, h, work),
                                None => (raw_x, raw_y),
                            };
                            with_state(|s| {
                                if let Ok(mut g) = s.try_borrow_mut() {
                                    if let Some(st) = g.as_mut() {
                                        if st.hwnd == hwnd {
                                            st.x = nx;
                                            st.y = ny;
                                            st.remembered_pos = Some((nx, ny));
                                        }
                                    }
                                }
                            });
                            // SAFETY: move outside `STATE` borrow (safe if `WM_DPICHANGED` fires synchronously!).
                            unsafe {
                                let _ = SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
                            }
                        }
                        return LRESULT(0);
                    }
                    let (x, y) = client_xy(lparam);
                    let (need_track, need_redraw) = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return (false, false) };
                        let Some(st) = g.as_mut() else { return (false, false) };
                        if st.hwnd != hwnd || !st.shown {
                            return (false, false);
                        }
                        let track = !st.tracking_leave;
                        if track {
                            st.tracking_leave = true;
                        }
                        let next = st.layout.hit_test(x, y);
                        let changed = next != st.hover;
                        if changed {
                            st.hover = next;
                        }
                        (track, changed)
                    });
                    if need_track {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: valid local `TRACKMOUSEEVENT` outside `STATE` borrow.
                        if unsafe { TrackMouseEvent(&mut tme) }.is_err() {
                            with_state(|s| {
                                if let Ok(mut g) = s.try_borrow_mut() {
                                    if let Some(st) = g.as_mut() {
                                        if st.hwnd == hwnd {
                                            st.tracking_leave = false;
                                        }
                                    }
                                }
                            });
                        }
                    }
                    if need_redraw {
                        let _ = redraw_current(true);
                    }
                    LRESULT(0)
                }
                WM_MOUSELEAVE => {
                    let need_redraw = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return false };
                        let Some(st) = g.as_mut() else { return false };
                        if st.hwnd != hwnd {
                            return false;
                        }
                        st.tracking_leave = false;
                        st.hover.take().is_some() && st.shown
                    });
                    if need_redraw {
                        let _ = redraw_current(true);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let was_dragging = with_state(|s| {
                        s.try_borrow_mut()
                            .ok()
                            .and_then(|mut g| g.as_mut().filter(|st| st.hwnd == hwnd).and_then(|st| st.dragging.take()))
                            .is_some()
                    });
                    if was_dragging {
                        release_capture_if_owned(hwnd);
                        return LRESULT(0);
                    }
                    let (x, y) = client_xy(lparam);
                    enum ClickOutcome {
                        None,
                        LocalRedraw,
                        Dispatch(ActionCb, KeypadAction),
                    }
                    let outcome = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return ClickOutcome::None };
                        let Some(st) = g.as_mut() else { return ClickOutcome::None };
                        let Some(down) = st.pressed.take() else { return ClickOutcome::None };
                        if st.hwnd != hwnd || !st.shown || st.layout.hit_test(x, y) != Some(down) {
                            return ClickOutcome::None;
                        }
                        match down {
                            KeypadHit::Close => match st.on_action.clone() {
                                Some(cb) => ClickOutcome::Dispatch(cb, KeypadAction::Close),
                                None => ClickOutcome::None,
                            },
                            KeypadHit::Pin => {
                                st.nav.pinned = !st.nav.pinned;
                                ClickOutcome::LocalRedraw
                            }
                            KeypadHit::Tab(ci) => {
                                let _ = with_categories(|cats| st.nav.select_category(ci, cats));
                                ClickOutcome::LocalRedraw
                            }
                            KeypadHit::Cell(idx) => {
                                let Some(units) = with_categories(|cats| symbol_at(&st.nav, idx, cats)).flatten() else {
                                    return ClickOutcome::None; // a key without a symbol
                                };
                                st.nav.sel_idx = idx;
                                match st.on_action.clone() {
                                    Some(cb) => ClickOutcome::Dispatch(cb, KeypadAction::Insert(units)),
                                    None => ClickOutcome::LocalRedraw,
                                }
                            }
                            KeypadHit::TitleBar => ClickOutcome::None,
                        }
                    });
                    match outcome {
                        ClickOutcome::None => {}
                        ClickOutcome::LocalRedraw => {
                            let _ = redraw_current(true);
                        }
                        ClickOutcome::Dispatch(cb, action) => match action {
                            KeypadAction::Close | KeypadAction::Aborted => dispatch_action(cb, action),
                            KeypadAction::Insert(_) => {
                                if redraw_current(true) {
                                    dispatch_action(cb, action);
                                }
                            }
                        },
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => {
                    let delta_raw = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    let changed = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return false };
                        let Some(st) = g.as_mut() else { return false };
                        if st.hwnd != hwnd || !st.shown {
                            return false;
                        }
                        let (next_accum, moved) =
                            with_categories(|cats| st.nav.apply_wheel(st.wheel_accum, delta_raw, cats)).unwrap_or((0, false));
                        st.wheel_accum = next_accum;
                        moved
                    });
                    if changed {
                        let _ = redraw_current(true);
                    }
                    LRESULT(0)
                }
                WM_DPICHANGED => {
                    let Some(_dpi_guard) = DpiChangeGuard::enter() else {
                        return LRESULT(0);
                    };
                    // Clamp DPI strictly to 96..=480; never dereference `lparam` so forged messages cannot crash (`[F7]`).
                    let new_dpi = clamp_dpi(((wparam.0 >> 16) & 0xFFFF) as u32);
                    let cur_pos = with_state(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return None };
                        let st = g.as_mut()?;
                        if st.hwnd != hwnd {
                            return None;
                        }
                        st.dpi = new_dpi;
                        Some((st.x, st.y, st.shown))
                    });
                    if let Some((mut x, mut y, shown)) = cur_pos {
                        if shown {
                            let mut wr = RECT::default();
                            // SAFETY: live window handle, outside `STATE` borrow.
                            if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                                x = wr.left;
                                y = wr.top;
                            }
                            let new_layout = KeypadLayout::compute(new_dpi, with_categories(<[_]>::len).unwrap_or(0));
                            if let Some(work) = monitor_work_for_hwnd(hwnd) {
                                (x, y) = clamp_to_work(x, y, new_layout.w, new_layout.h, work);
                            }
                            with_state(|s| {
                                if let Ok(mut g) = s.try_borrow_mut() {
                                    if let Some(st) = g.as_mut() {
                                        if st.hwnd == hwnd {
                                            st.x = x;
                                            st.y = y;
                                            st.layout = new_layout;
                                        }
                                    }
                                }
                            });
                            let _ = redraw_current(true);
                        }
                    }
                    LRESULT(0)
                }
                WM_CANCELMODE | WM_CAPTURECHANGED => {
                    with_state(|s| {
                        if let Ok(mut g) = s.try_borrow_mut() {
                            if let Some(st) = g.as_mut() {
                                if st.hwnd == hwnd {
                                    st.clear_transient();
                                }
                            }
                        }
                    });
                    if msg == WM_CANCELMODE {
                        release_capture_if_owned(hwnd);
                    }
                    // SAFETY: default procedure outside `STATE` borrow.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
                WM_NCDESTROY => {
                    with_state(|s| {
                        if let Ok(mut g) = s.try_borrow_mut() {
                            if g.as_ref().is_some_and(|st| st.hwnd == hwnd) {
                                if let Some(mut st) = g.take() {
                                    st.clear_transient();
                                    st.on_action = None;
                                }
                            }
                        }
                    });
                    release_capture_if_owned(hwnd);
                    // SAFETY: default procedure outside `STATE` borrow.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
                WM_SETTINGCHANGE => {
                    if is_immersive_color_set(lparam) {
                        LIGHT_THEME.store(-1, Ordering::Relaxed);
                        let _ = redraw_current(true);
                    }
                    // SAFETY: default procedure outside `STATE` borrow.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
                // SAFETY: default procedure for all other messages.
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            },
            || {
                with_state(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if let Some(st) = g.as_mut() {
                            st.clear_transient();
                        }
                    }
                });
                release_capture_if_owned(hwnd);
            },
        )
    }

    fn ensure_window(owner: HWND, x: i32, y: i32) -> Option<HWND> {
        let existing = with_state(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.owner)))
        });
        let remembered = with_state(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().and_then(|st| st.remembered_pos))
        });
        if let Some((h, o)) = existing {
            if mine(h) && o == owner {
                return Some(h);
            }
            destroy_window_keep_none();
        }
        if !register_class() {
            return None;
        }
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED;
        // SAFETY: DLL-private class, empty window title (R2), zero `GWLP_USERDATA` / `cbWndExtra`.
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                CLASS_NAME,
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                1,
                1,
                (!owner.0.is_null()).then_some(owner),
                None,
                Some(dll::module().into()),
                None,
            )
        }
        .ok()?;
        let dummy_layout = KeypadLayout::compute(MIN_DPI, 0);
        with_state(|s| {
            if let Ok(mut g) = s.try_borrow_mut() {
                *g = Some(State {
                    hwnd,
                    owner,
                    shown: false,
                    x,
                    y,
                    dpi: MIN_DPI,
                    nav: KeypadNavState::default(),
                    layout: dummy_layout,
                    hover: None,
                    pressed: None,
                    dragging: None,
                    tracking_leave: false,
                    wheel_accum: 0,
                    remembered_pos: remembered,
                    on_action: None,
                });
            }
        });
        Some(hwnd)
    }

    fn destroy_window_keep_none() {
        let taken = with_state(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take()));
        if let Some(mut st) = taken {
            st.clear_transient();
            st.on_action = None;
            let hwnd = st.hwnd;
            release_capture_if_owned(hwnd);
            if mine(hwnd) {
                // SAFETY: window of this thread, destroyed strictly outside `STATE` borrow.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    pub fn is_open() -> bool {
        with_state(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|st| st.shown && mine(st.hwnd))))
    }

    /// Shows the floating non-activating 2D punctuation keypad. Returns `true` iff drawn & presented.
    pub fn show(anchor: Option<RECT>, owner_hint: HWND, on_action: Option<ActionCb>) -> bool {
        guard::run(
            false,
            || show_inner(anchor, owner_hint, on_action),
            || {
                hide();
            },
        )
    }

    fn show_inner(anchor: Option<RECT>, owner_hint: HWND, on_action: Option<ActionCb>) -> bool {
        if !symbols_loaded() {
            return false;
        }
        let _dpi = DpiScope::enter();
        let Some((d2d, dw)) = factories() else { return false };
        let owner = pick_owner(owner_hint);

        let anchor_rect = anchor.map(|r| Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        });
        let remembered = with_state(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().and_then(|st| st.remembered_pos))
        });

        let (park_x, park_y, work) = if let Some((rx, ry)) = remembered {
            let w = monitor_work_for_point(POINT { x: rx, y: ry }).unwrap_or(Rect { left: 0, top: 0, right: 1920, bottom: 1080 });
            (rx, ry, w)
        } else if let Some(r) = anchor {
            // SAFETY: plain Win32 monitor query.
            let w = unsafe {
                let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    Rect {
                        left: mi.rcWork.left,
                        top: mi.rcWork.top,
                        right: mi.rcWork.right,
                        bottom: mi.rcWork.bottom,
                    }
                } else {
                    Rect { left: 0, top: 0, right: 1920, bottom: 1080 }
                }
            };
            (r.left, r.bottom, w)
        } else {
            let mut pt = POINT::default();
            // SAFETY: plain query; falls back to (0, 0).
            let _ = unsafe { GetCursorPos(&mut pt) };
            let w = monitor_work_for_point(pt).unwrap_or(Rect { left: 0, top: 0, right: 1920, bottom: 1080 });
            (w.left, w.top, w)
        };

        let Some(hwnd) = ensure_window(owner, park_x, park_y) else {
            return false;
        };
        // Park at target monitor before reading DPI so `GetDpiForWindow` returns the target monitor's DPI.
        // SAFETY: move outside `STATE` borrow.
        unsafe {
            let _ = SetWindowPos(hwnd, None, park_x, park_y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW);
        }
        // SAFETY: live window handle.
        let dpi = clamp_dpi(unsafe { GetDpiForWindow(hwnd) });
        // Always the first tab, not pinned: the keys mean the same every time it opens.
        let mut nav = KeypadNavState::default();
        let light = light_theme();
        let built = with_categories(|cats| {
            nav.clamp_to(cats);
            let layout = KeypadLayout::compute(dpi, cats.len());
            let frame = draw_keypad(&d2d, &dw, &layout, &nav, None, cats, light)?;
            Some((layout, frame, nav))
        })
        .flatten();
        let Some((layout, frame, nav)) = built else {
            return false;
        };
        let (x, y) = place_keypad(remembered, anchor_rect, frame.w, frame.h, work);
        if !present(hwnd, &frame, x, y) {
            return false;
        }
        let was_shown = with_state(|s| {
            let Ok(mut g) = s.try_borrow_mut() else { return false };
            let Some(st) = g.as_mut() else { return false };
            let prev = st.shown;
            st.shown = true;
            st.x = x;
            st.y = y;
            st.dpi = dpi;
            st.nav = nav;
            st.layout = layout;
            st.clear_transient();
            st.on_action = on_action;
            prev
        });
        if !was_shown {
            // SAFETY: shown strictly without activation (`SWP_NOACTIVATE`), outside `STATE` borrow.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        }
        true
    }

    pub fn hide() {
        guard::run(
            (),
            || {
                let hwnd = with_state(|s| {
                    let Ok(mut g) = s.try_borrow_mut() else { return None };
                    let st = g.as_mut()?;
                    let was = st.shown;
                    st.shown = false;
                    st.clear_transient();
                    st.on_action = None;
                    was.then_some(st.hwnd)
                });
                if let Some(h) = hwnd {
                    release_capture_if_owned(h);
                    if mine(h) {
                        // SAFETY: window of this thread, outside `STATE` borrow.
                        unsafe {
                            let _ = ShowWindow(h, SW_HIDE);
                        }
                    }
                }
            },
            || {
                with_state(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if let Some(st) = g.as_mut() {
                            st.shown = false;
                            st.clear_transient();
                            st.on_action = None;
                        }
                    }
                });
            },
        );
    }

    pub fn destroy() {
        guard::run((), destroy_window_keep_none, || {});
    }

    /// Applies one key that only changes what is shown (arrows, `Tab`, `Shift+Tab`, `Space`, `PageUp`, `PageDown`, `` ` ``)
    /// and redraws (zero IPC). Returns `false` if redraw failed and the keypad was closed fail-closed.
    pub fn handle_nav(nav_key: KeypadNavKey) -> bool {
        let changed = with_state(|s| {
            let Ok(mut g) = s.try_borrow_mut() else { return false };
            let Some(st) = g.as_mut() else { return false };
            if !st.shown {
                return false;
            }
            with_categories(|cats| st.nav.apply_nav(nav_key, cats)).unwrap_or(false)
        });
        if changed {
            redraw_current(false)
        } else {
            is_open()
        }
    }

    fn symbol_at(nav: &KeypadNavState, slot: usize, cats: &[KeypadCategory]) -> Option<SymbolUnits> {
        nav.page(cats)?.slots.get(slot)?.clone().map(SymbolUnits::new)
    }

    /// A fresh `SymbolUnits` copy of what a key types on the shown page, or of the highlighted symbol without a `slot`;
    /// `None` when closed or when the key has no symbol.
    pub fn symbol(slot: Option<usize>) -> Option<SymbolUnits> {
        let nav = with_state(|s| {
            let Ok(g) = s.try_borrow() else { return None };
            let st = g.as_ref()?;
            st.shown.then_some(st.nav)
        })?;
        with_categories(|cats| symbol_at(&nav, slot.unwrap_or(nav.sel_idx), cats)).flatten()
    }

    /// True iff the keypad is open and pinned: a symbol typed with a key does not close it.
    pub fn is_pinned() -> bool {
        with_state(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|st| st.shown && st.nav.pinned)))
    }

    #[cfg(test)]
    pub(crate) fn window_for_test() -> Option<(HWND, bool)> {
        with_state(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.shown))))
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use win_impl::{attempted, destroy, handle_nav, hide, is_open, is_pinned, show, symbol, symbols_loaded, ActionCb};
#[cfg(all(windows, test))]
#[allow(unused_imports)]
pub(crate) use win_impl::{clear_test_categories, load_categories_from_dir, set_test_categories, thread_touched_for_test, window_for_test};

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto::symbols::SymbolMenu;

    fn sample_cats() -> Vec<KeypadCategory> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        let bytes = std::fs::read(&path).expect("read chewing-symbols.dat");
        SymbolMenu::parse(&bytes).unwrap().to_keypad_categories()
    }

    /// The slot of a key cap.
    fn key(cap: char) -> usize {
        KEYPAD_ROWS.concat().chars().position(|c| c == cap).unwrap()
    }

    #[test]
    fn arrows_follow_the_key_rows_and_skip_empty_keys() {
        let cats = sample_cats();
        let mut nav = KeypadNavState::default();
        let go = |nav: &mut KeypadNavState, k, to: char| {
            nav.apply_nav(k, &cats);
            assert!(nav.sel_idx == key(to), "expected {to}, got slot {}", nav.sel_idx);
        };
        go(&mut nav, KeypadNavKey::Right, '2');
        // `2` sits between Q and W, half a key from both: the left one; `Q` is a quarter key from A.
        go(&mut nav, KeypadNavKey::Down, 'Q');
        go(&mut nav, KeypadNavKey::Down, 'A');
        go(&mut nav, KeypadNavKey::Down, 'Z');
        assert!(!nav.apply_nav(KeypadNavKey::Down, &cats), "the last row");
        go(&mut nav, KeypadNavKey::Left, '\'');
        go(&mut nav, KeypadNavKey::Up, '[');
        go(&mut nav, KeypadNavKey::Up, '-');
        nav.sel_idx = 0;
        go(&mut nav, KeypadNavKey::Left, '/');
        go(&mut nav, KeypadNavKey::Right, '1');

        // Brackets: the last row has four symbols (Z to V), so Down from the right end goes to V, and Right from V wraps to `1`.
        nav.select_category(1, &cats);
        nav.sel_idx = key(';');
        go(&mut nav, KeypadNavKey::Down, 'V');
        go(&mut nav, KeypadNavKey::Right, '1');
        // Greek: the number row is empty, so the first symbol is E (ε) and Up stays.
        nav.select_category(2, &cats);
        nav.apply_nav(KeypadNavKey::NextPage, &cats);
        assert!((nav.page_idx, nav.sel_idx) == (1, key('E')));
        assert!(!nav.apply_nav(KeypadNavKey::Up, &cats));
    }

    #[test]
    fn tabs_and_pages_turn_and_the_pin_stays() {
        let cats = sample_cats();
        assert_eq!(cats.len(), 12);
        let mut nav = KeypadNavState::default();
        let at = |n: &KeypadNavState| (n.cat_idx, n.page_idx, n.sel_idx);
        assert!(!nav.apply_nav(KeypadNavKey::NextPage, &cats), "one page: nothing to turn");
        nav.sel_idx = 5;
        assert!(nav.apply_nav(KeypadNavKey::PrevCategory, &cats));
        assert_eq!(at(&nav), (11, 0, 0));
        assert!(nav.apply_nav(KeypadNavKey::PrevPage, &cats));
        assert_eq!(at(&nav), (11, 2, 0));
        assert!(nav.apply_nav(KeypadNavKey::Pin, &cats) && nav.pinned);
        assert!(nav.apply_nav(KeypadNavKey::NextPage, &cats));
        assert_eq!(at(&nav), (11, 0, 0));
        assert!(nav.apply_nav(KeypadNavKey::NextCategory, &cats));
        assert!(at(&nav) == (0, 0, 0) && nav.pinned, "a new tab keeps the pin");
        assert!(nav.apply_nav(KeypadNavKey::Pin, &cats) && !nav.pinned);
        for k in [KeypadNavKey::Enter, KeypadNavKey::Escape, KeypadNavKey::Slot(3)] {
            assert!(!nav.apply_nav(k, &cats), "the caller's keys change nothing here");
        }
        // Nothing to show: no key does anything, and nothing panics.
        nav = KeypadNavState { cat_idx: 9, page_idx: 9, sel_idx: 9, pinned: false };
        nav.clamp_to(&[]);
        assert!(at(&nav) == (0, 0, 0) && !nav.apply_nav(KeypadNavKey::NextCategory, &[]));
        nav.select_category(3, &[]);
        assert_eq!(nav.apply_wheel(0, -120, &[]), (0, false));
    }

    #[test]
    fn the_wheel_turns_one_page_a_message_and_stops_at_the_ends() {
        let cats = sample_cats();
        let mut nav = KeypadNavState::default();
        assert_eq!(nav.apply_wheel(0, -120, &cats), (0, false), "one page");
        nav.select_category(5, &cats);
        assert_eq!(cats[5].pages.len(), 4);
        for (delta, page) in [(-32760, 1), (i16::MIN, 2), (32760, 1), (120, 0)] {
            assert!(nav.apply_wheel(0, delta, &cats) == (0, true) && nav.page_idx == page, "{delta}: at most one page");
        }
        assert_eq!(nav.apply_wheel(0, i16::MAX, &cats), (0, false), "the first page");
        let (acc, moved) = nav.apply_wheel(0, -70, &cats);
        assert!(!moved && nav.apply_wheel(acc, -70, &cats) == (0, true), "small deltas add up");
        nav.turn_to(5, 3, &cats);
        assert_eq!(nav.apply_wheel(0, -120, &cats), (0, false), "the last page");
    }

    #[test]
    fn dpi_clamping_layout_bounds_hit_testing_and_work_area_clamping() {
        assert_eq!(clamp_dpi(0), MIN_DPI);
        assert_eq!(clamp_dpi(48), MIN_DPI);
        assert_eq!(clamp_dpi(96), 96);
        assert_eq!(clamp_dpi(144), 144);
        assert_eq!(clamp_dpi(480), 480);
        assert_eq!(clamp_dpi(u32::MAX), MAX_DPI);

        for dpi in [0u32, 96, 120, 144, 192, 480, 9999] {
            let l = KeypadLayout::compute(dpi, 12);
            assert!(l.w > 0 && l.w <= MAX_FRAME_DIM && l.h > 0 && l.h <= MAX_FRAME_DIM);
            assert!(l.tabs.len() == 12 && l.cells.len() == KEYPAD_SLOTS);
            // Every target is inside the window, answers for itself at its corners, and overlaps no other.
            let mut all = vec![(KeypadHit::TitleBar, l.title_bar), (KeypadHit::Pin, l.pin_btn), (KeypadHit::Close, l.close_btn)];
            all.extend(l.tabs.iter().map(|&(i, r)| (KeypadHit::Tab(i), r)));
            all.extend(l.cells.iter().map(|&(i, r)| (KeypadHit::Cell(i), r)));
            for &(hit, r) in &all {
                assert!(r.left >= l.border && r.top >= l.border && r.right <= l.w - l.border && r.bottom <= l.h - l.border);
                assert!(l.hit_test(r.left, r.top) == Some(hit) && l.hit_test(r.right - 1, r.bottom - 1) == Some(hit));
            }
            assert!(l.hint.top >= l.cells[KEYPAD_SLOTS - 1].1.bottom && l.hint.bottom <= l.h - l.border);
            // Two Chinese characters fit a tab.
            assert!(l.tabs.iter().all(|&(_, r)| r.right - r.left >= 2 * l.tab_font_px));
        }
        // More tabs than the shipped file gives, and none.
        assert!(KeypadLayout::compute(96, 76).tabs.iter().all(|(_, r)| r.right > r.left));
        assert!(KeypadLayout::compute(96, 0).tabs.is_empty());

        let work = Rect { left: 0, top: 0, right: 1920, bottom: 1040 };
        let (cx, cy) = clamp_to_work(-500, 9999, 400, 300, work);
        assert_eq!((cx, cy), (0, 740));
        let (cx2, cy2) = place_keypad(Some((5000, -100)), None, 400, 300, work);
        assert_eq!((cx2, cy2), (1520, 0));
    }

    #[cfg(windows)]
    #[test]
    fn windows_anti_reparse_loader_bounds_and_missing_fail_closed() {
        let base = std::env::temp_dir().join(format!("shanjie-keypad-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lex = base.join("data").join("lexicon");
        std::fs::create_dir_all(&lex).unwrap();

        // Missing file -> fails closed (None).
        assert!(load_categories_from_dir(&base).is_none());

        // Oversized 65537-byte file -> fails closed (None).
        std::fs::write(lex.join("chewing-symbols.dat"), vec![b'a'; 65537]).unwrap();
        assert!(load_categories_from_dir(&base).is_none());

        // Valid real chewing-symbols.dat -> loads the 12 tabs.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        std::fs::copy(&src, lex.join("chewing-symbols.dat")).unwrap();
        let cats = load_categories_from_dir(&base).expect("valid chewing-symbols.dat loads");
        assert_eq!(cats.len(), 12);

        // Junction directory (`mklink /J`) must be rejected (`[F6]`).
        let jbase = std::env::temp_dir().join(format!("shanjie-keypad-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&jbase);
        std::fs::create_dir_all(&jbase).unwrap();
        let jdata = jbase.join("data");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &jdata.to_string_lossy(), &base.join("data").to_string_lossy()])
            .status();
        if status.is_ok_and(|s| s.success()) {
            assert!(load_categories_from_dir(&jbase).is_none(), "junction data dir must be rejected");
            let _ = std::process::Command::new("cmd").args(["/C", "rmdir", &jdata.to_string_lossy()]).status();
        }

        // Symlink file (when developer mode / privilege allows creating one) must also be rejected (`[F6]`).
        let sbase = std::env::temp_dir().join(format!("shanjie-keypad-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sbase);
        std::fs::create_dir_all(sbase.join("data").join("lexicon")).unwrap();
        let sym_target = sbase.join("data").join("lexicon").join("chewing-symbols.dat");
        if std::os::windows::fs::symlink_file(lex.join("chewing-symbols.dat"), &sym_target).is_ok() {
            assert!(load_categories_from_dir(&sbase).is_none(), "symlink chewing-symbols.dat must be rejected");
        }

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&jbase);
        let _ = std::fs::remove_dir_all(&sbase);
    }

    #[cfg(all(windows, target_pointer_width = "64"))]
    unsafe fn keypad_userdata_and_extra(hwnd: windows::Win32::Foundation::HWND) -> (isize, usize) {
        use windows::Win32::UI::WindowsAndMessaging::{GetClassLongPtrW, GetWindowLongPtrW, GCL_CBWNDEXTRA, GWLP_USERDATA};
        (GetWindowLongPtrW(hwnd, GWLP_USERDATA), GetClassLongPtrW(hwnd, GCL_CBWNDEXTRA))
    }

    #[cfg(all(windows, target_pointer_width = "32"))]
    unsafe fn keypad_userdata_and_extra(hwnd: windows::Win32::Foundation::HWND) -> (isize, usize) {
        use windows::Win32::UI::WindowsAndMessaging::{GetClassLongW, GetWindowLongW, GCL_CBWNDEXTRA, GWLP_USERDATA};
        (GetWindowLongW(hwnd, GWLP_USERDATA) as isize, GetClassLongW(hwnd, GCL_CBWNDEXTRA) as usize)
    }

    #[cfg(windows)]
    #[test]
    fn windows_keypad_window_security_invariants_capture_wheel_dpi_and_dll_unload() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowTextLengthW, SendMessageW, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, MA_NOACTIVATE,
        };

        let _lock = crate::GDI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_test_categories(Some(sample_cats()));
        let hits = std::rc::Rc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        let aborts = std::rc::Rc::new(AtomicUsize::new(0));
        let aborts2 = aborts.clone();
        let ok = show(
            Some(RECT { left: 100, top: 100, right: 120, bottom: 120 }),
            windows::Win32::Foundation::HWND::default(),
            Some(std::rc::Rc::new(move |act| {
                if matches!(act, KeypadAction::Aborted) {
                    aborts2.fetch_add(1, Ordering::Relaxed);
                } else {
                    hits2.fetch_add(1, Ordering::Relaxed);
                }
            })),
        );
        assert!(ok && is_open());
        assert!(attempted(), "keypad::attempted() must be true once window class was registered");
        assert_eq!(crate::dll::DllCanUnloadNow(), windows::Win32::Foundation::S_FALSE, "DllCanUnloadNow must return S_FALSE after keypad");

        let (hwnd, shown) = window_for_test().expect("window exists");
        assert!(shown);
        // SAFETY: plain read-only queries on this thread's test window.
        unsafe {
            let (userdata, cbwndextra) = keypad_userdata_and_extra(hwnd);
            assert_eq!(userdata, 0, "GWLP_USERDATA must be 0");
            assert_eq!(cbwndextra, 0, "cbWndExtra must be 0");
            assert_eq!(GetWindowTextLengthW(hwnd), 0, "window title must be empty (R2)");
            assert_eq!(SendMessageW(hwnd, WM_MOUSEACTIVATE, Some(WPARAM(0)), Some(LPARAM(0))).0, MA_NOACTIVATE as isize);

            // Unpaired WM_LBUTTONUP must NOT dispatch any callback.
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM((80 << 16) | 30)));
            assert_eq!(hits.load(Ordering::Relaxed), 0, "unpaired UP must not fire callback");

            // Title bar drag sets capture; WM_CANCELMODE and WM_CAPTURECHANGED clear capture cleanly.
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM((10 << 16) | 20)));
            let _ = SendMessageW(hwnd, WM_CANCELMODE, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_ne!(GetCapture(), hwnd, "WM_CANCELMODE must release capture");
            let _ = SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_ne!(GetCapture(), hwnd);

            // A click on the pin pins; one on a key with a symbol calls back once and leaves the keypad open; a key without a
            // symbol does nothing. The next opening starts on the first tab, not pinned.
            let click = |r: Rect| {
                let at = LPARAM((((r.top + r.bottom) / 2) as isize) << 16 | ((r.left + r.right) / 2) as isize);
                let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(at));
                let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(at));
            };
            let l = KeypadLayout::compute(windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd), sample_cats().len());
            assert!(!is_pinned());
            click(l.pin_btn);
            assert!(is_pinned() && hits.load(Ordering::Relaxed) == 0);
            click(l.cells[key('A')].1);
            assert!(hits.load(Ordering::Relaxed) == 1 && is_open());
            assert!(symbol(None).is_some_and(|u| u.as_slice() == [0x300A]), "the clicked key is the highlighted one");
            click(l.tabs[1].1);
            assert!(symbol(Some(key('1'))).is_some_and(|u| u.as_slice() == [0xFF08]) && symbol(Some(key('/'))).is_none());
            click(l.cells[key('/')].1);
            assert_eq!(hits.load(Ordering::Relaxed), 1, "a key without a symbol");
            hide();
            assert!(!is_pinned() && symbol(None).is_none(), "closed");
            let aborts3 = aborts.clone();
            assert!(show(None, windows::Win32::Foundation::HWND::default(), Some(std::rc::Rc::new(move |act| {
                if matches!(act, KeypadAction::Aborted) {
                    aborts3.fetch_add(1, Ordering::Relaxed);
                }
            }))));
            assert!(!is_pinned() && symbol(None).is_some_and(|u| u.as_slice() == [0xFF01]), "the first tab again");

            // Forged extreme WM_MOUSEWHEEL (32760 / i16::MIN) and extreme WM_DPICHANGED (0 / 0xFFFF, LPARAM(0)) must not panic or crash.
            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(((32760i16 as u16) as usize) << 16)), Some(LPARAM(0)));
            let _ = SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(((i16::MIN as u16) as usize) << 16)), Some(LPARAM(0)));
            let _ = SendMessageW(hwnd, WM_DPICHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(hwnd, WM_DPICHANGED, Some(WPARAM(0xFFFF_FFFF)), Some(LPARAM(0)));
            assert_eq!(aborts.load(Ordering::Relaxed), 0, "healthy WM_DPICHANGED must not abort");

            // Redraw failure inside WM_DPICHANGED must hide keypad AND deliver KeypadAction::Aborted (not blocked by DispatchGuard).
            set_test_categories(None);
            let _ = SendMessageW(hwnd, WM_DPICHANGED, Some(WPARAM((144usize << 16) | 144)), Some(LPARAM(0)));
            assert!(!is_open(), "failed WM_DPICHANGED redraw must hide keypad");
            assert_eq!(aborts.load(Ordering::Relaxed), 1, "failed WM_DPICHANGED redraw must emit KeypadAction::Aborted");
        }

        destroy();
        assert!(!is_open());
        clear_test_categories();
    }
}
