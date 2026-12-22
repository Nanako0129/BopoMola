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
use shanjie_win_proto::symbols::KeypadCategory;

// ---- Named visual & layout constants (all DIPs at 96 DPI, scaled by clamped DPI 96..=480) ----

/// 10-column 2D symbol grid matching §1.1 & §2.4 (32 common symbols fit cleanly in 4 rows).
pub const GRID_COLS: usize = 10;
/// 5 visible symbol rows per page so compact punctuation categories avoid scrollbars while Emoji scrolls cleanly.
pub const VISIBLE_ROWS: usize = 5;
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
/// Category tab strip height in DIPs (prev arrow + visible category pills + next arrow).
const TAB_BAR_H_DIP: i32 = 28;
/// Width of the `<` / `>` tab strip scroll arrows in DIPs.
const TAB_ARROW_W_DIP: i32 = 22;
/// Fixed width of each visible category tab pill in DIPs (4 tabs fit cleanly across the 10-column width).
const VISIBLE_TABS: usize = 4;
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
/// Right-edge vertical scrollbar track width in DIPs (plus 4 DIP gap from grid).
const SCROLLBAR_GAP_DIP: i32 = 4;
const SCROLLBAR_W_DIP: i32 = 5;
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

/// Pure 2D grid & category navigation state (no `Debug`, no symbol strings stored here).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct KeypadNavState {
    pub cat_idx: usize,
    pub sel_idx: usize,
    pub scroll_row: usize,
    pub tab_scroll: usize,
}

impl KeypadNavState {
    /// Clamps indices and scroll offsets to valid ranges WITHOUT snapping the viewport back to the selection
    /// (so mouse-wheel scrolling and tab-strip arrow clicks stay where the user scrolled them).
    pub fn clamp_bounds(&mut self, cat_count: usize, item_count: usize) {
        if cat_count == 0 {
            *self = Self::default();
            return;
        }
        if self.cat_idx >= cat_count {
            self.cat_idx = 0;
        }
        if item_count == 0 {
            self.sel_idx = 0;
            self.scroll_row = 0;
        } else {
            if self.sel_idx >= item_count {
                self.sel_idx = item_count - 1;
            }
            let max_scroll = total_rows(item_count).saturating_sub(VISIBLE_ROWS);
            if self.scroll_row > max_scroll {
                self.scroll_row = max_scroll;
            }
        }
        let max_tab = cat_count.saturating_sub(VISIBLE_TABS);
        if self.tab_scroll > max_tab {
            self.tab_scroll = max_tab;
        }
    }

    pub fn clamp_to(&mut self, cat_count: usize, item_count: usize) {
        self.clamp_bounds(cat_count, item_count);
        if cat_count == 0 {
            return;
        }
        if item_count > 0 {
            self.ensure_sel_visible(item_count);
        }
        self.ensure_tab_visible(cat_count);
    }

    pub fn ensure_sel_visible(&mut self, item_count: usize) {
        if item_count == 0 {
            self.scroll_row = 0;
            return;
        }
        let sel_row = self.sel_idx / GRID_COLS;
        if sel_row < self.scroll_row {
            self.scroll_row = sel_row;
        } else if sel_row >= self.scroll_row + VISIBLE_ROWS {
            self.scroll_row = sel_row + 1 - VISIBLE_ROWS;
        }
        let max_scroll = total_rows(item_count).saturating_sub(VISIBLE_ROWS);
        if self.scroll_row > max_scroll {
            self.scroll_row = max_scroll;
        }
    }

    pub fn ensure_tab_visible(&mut self, cat_count: usize) {
        if cat_count <= VISIBLE_TABS {
            self.tab_scroll = 0;
            return;
        }
        if self.cat_idx < self.tab_scroll {
            self.tab_scroll = self.cat_idx;
        } else if self.cat_idx >= self.tab_scroll + VISIBLE_TABS {
            self.tab_scroll = self.cat_idx + 1 - VISIBLE_TABS;
        }
        let max_tab = cat_count.saturating_sub(VISIBLE_TABS);
        if self.tab_scroll > max_tab {
            self.tab_scroll = max_tab;
        }
    }

    pub fn select_category(&mut self, idx: usize, cat_count: usize) {
        if cat_count == 0 {
            return;
        }
        self.cat_idx = idx.min(cat_count - 1);
        self.sel_idx = 0;
        self.scroll_row = 0;
        self.ensure_tab_visible(cat_count);
    }

    pub fn step_tab_strip(&mut self, delta: i32, cat_count: usize) {
        if cat_count <= VISIBLE_TABS {
            self.tab_scroll = 0;
            return;
        }
        let max_tab = cat_count - VISIBLE_TABS;
        if delta < 0 {
            self.tab_scroll = self.tab_scroll.saturating_sub(1);
        } else if delta > 0 {
            self.tab_scroll = (self.tab_scroll + 1).min(max_tab);
        }
    }

    /// Applies one keyboard navigation step (returns `true` if visual state changed).
    pub fn apply_nav(&mut self, nav: KeypadNavKey, cats: &[KeypadCategory]) -> bool {
        let cat_count = cats.len();
        if cat_count == 0 {
            return false;
        }
        let before = *self;
        let item_count = cats.get(self.cat_idx).map_or(0, |c| c.items_utf16.len());
        match nav {
            KeypadNavKey::Left => {
                if item_count > 0 {
                    self.sel_idx = if self.sel_idx == 0 { item_count - 1 } else { self.sel_idx - 1 };
                    self.ensure_sel_visible(item_count);
                }
            }
            KeypadNavKey::Right => {
                if item_count > 0 {
                    self.sel_idx = if self.sel_idx + 1 >= item_count { 0 } else { self.sel_idx + 1 };
                    self.ensure_sel_visible(item_count);
                }
            }
            KeypadNavKey::Up => {
                if item_count > 0 && self.sel_idx >= GRID_COLS {
                    self.sel_idx -= GRID_COLS;
                    self.ensure_sel_visible(item_count);
                }
            }
            KeypadNavKey::Down => {
                if item_count > 0 {
                    let next = self.sel_idx + GRID_COLS;
                    if next < item_count {
                        self.sel_idx = next;
                    } else if self.sel_idx / GRID_COLS + 1 < total_rows(item_count) {
                        self.sel_idx = item_count - 1;
                    }
                    self.ensure_sel_visible(item_count);
                }
            }
            KeypadNavKey::NextCategory => {
                let next = (self.cat_idx + 1) % cat_count;
                self.select_category(next, cat_count);
            }
            KeypadNavKey::PrevCategory => {
                let prev = if self.cat_idx == 0 { cat_count - 1 } else { self.cat_idx - 1 };
                self.select_category(prev, cat_count);
            }
            KeypadNavKey::Enter | KeypadNavKey::Escape => {}
        }
        *self != before
    }

    /// Applies one `WM_MOUSEWHEEL` raw `i16` delta with saturating accumulation, stepping AT MOST
    /// 1 grid row per message (even on forged `i16::MAX` / `i16::MIN` deltas, `[F7]`).
    /// Returns `(next_accum, changed)`.
    pub fn apply_wheel(&mut self, accum: i32, delta_raw: i16, item_count: usize) -> (i32, bool) {
        let max_scroll = total_rows(item_count).saturating_sub(VISIBLE_ROWS);
        if max_scroll == 0 {
            return (0, false);
        }
        let next = accum.saturating_add(i32::from(delta_raw));
        if next >= WHEEL_DELTA {
            // Wheel up -> scroll up by at most 1 row; discard excess to prevent forged-delta storms.
            let old = self.scroll_row;
            self.scroll_row = self.scroll_row.saturating_sub(1);
            (0, self.scroll_row != old)
        } else if next <= -WHEEL_DELTA {
            // Wheel down -> scroll down by at most 1 row; discard excess.
            let old = self.scroll_row;
            self.scroll_row = (self.scroll_row + 1).min(max_scroll);
            (0, self.scroll_row != old)
        } else {
            (next, false)
        }
    }
}

pub const fn total_rows(item_count: usize) -> usize {
    if item_count == 0 {
        0
    } else {
        (item_count + GRID_COLS - 1) / GRID_COLS
    }
}

/// Interactive hit targets inside the keypad client area.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeypadHit {
    TitleBar,
    Close,
    TabPrev,
    TabNext,
    Tab(usize),
    Cell(usize),
}

/// Pixel geometry computed for one DPI and current `(nav, cats)` snapshot.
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
    pub title_bar: Rect,
    pub title_text: Rect,
    pub close_btn: Rect,
    pub divider_y: i32,
    pub tab_prev: Rect,
    pub tab_next: Rect,
    pub tabs: Vec<(usize, Rect)>,
    pub cells: Vec<(usize, Rect)>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub scrollbar_track: Option<Rect>,
    pub scrollbar_thumb: Option<Rect>,
}

impl KeypadLayout {
    pub fn compute(dpi: u32, nav: &KeypadNavState, cat_count: usize, item_count: usize) -> Self {
        let dpi = clamp_dpi(dpi);
        let s = |dip: i32| scale_dip(dip, dpi);
        let border = s(BORDER_DIP).max(1);
        let pad = s(PAD_DIP);
        let title_h = s(TITLE_H_DIP);
        let close_sz = s(CLOSE_BTN_DIP);
        let tab_h = s(TAB_BAR_H_DIP);
        let arrow_w = s(TAB_ARROW_W_DIP);
        let tab_gap = s(TAB_GAP_DIP);
        let sec_gap = s(SECTION_GAP_DIP);
        let cell = s(CELL_SIZE_DIP);
        let gap = s(CELL_GAP_DIP);
        let sb_gap = s(SCROLLBAR_GAP_DIP);
        let sb_w = s(SCROLLBAR_W_DIP);

        let grid_w = GRID_COLS as i32 * cell + (GRID_COLS as i32 - 1) * gap;
        let grid_h = VISIBLE_ROWS as i32 * cell + (VISIBLE_ROWS as i32 - 1) * gap;
        let content_w = grid_w + sb_gap + sb_w;
        let w = (border * 2 + pad * 2 + content_w).min(MAX_FRAME_DIM);
        let h = (border * 2 + title_h + 1 + sec_gap + tab_h + sec_gap + grid_h + pad).min(MAX_FRAME_DIM);

        let inner_left = border + pad;
        let inner_right = w - border - pad;

        let close_btn = Rect {
            left: inner_right - close_sz,
            top: border + (title_h - close_sz) / 2,
            right: inner_right,
            bottom: border + (title_h - close_sz) / 2 + close_sz,
        };
        let title_bar = Rect {
            left: border,
            top: border,
            right: close_btn.left,
            bottom: border + title_h,
        };
        let title_text = Rect {
            left: inner_left,
            top: border,
            right: close_btn.left - pad / 2,
            bottom: border + title_h,
        };
        let divider_y = border + title_h;

        let tab_top = divider_y + 1 + sec_gap;
        let tab_prev = Rect {
            left: inner_left,
            top: tab_top,
            right: inner_left + arrow_w,
            bottom: tab_top + tab_h,
        };
        let tab_next = Rect {
            left: inner_right - arrow_w,
            top: tab_top,
            right: inner_right,
            bottom: tab_top + tab_h,
        };
        let visible_tab_count = cat_count.min(VISIBLE_TABS);
        let mut tabs = Vec::with_capacity(visible_tab_count);
        if visible_tab_count > 0 {
            let strip_left = tab_prev.right + tab_gap;
            let strip_right = tab_next.left - tab_gap;
            let strip_w = (strip_right - strip_left).max(1);
            let total_gaps = tab_gap * (VISIBLE_TABS as i32 - 1);
            let tab_w = ((strip_w - total_gaps) / VISIBLE_TABS as i32).max(1);
            for slot in 0..visible_tab_count {
                let ci = nav.tab_scroll + slot;
                if ci >= cat_count {
                    break;
                }
                let x = strip_left + slot as i32 * (tab_w + tab_gap);
                tabs.push((
                    ci,
                    Rect {
                        left: x,
                        top: tab_top,
                        right: (x + tab_w).min(strip_right),
                        bottom: tab_top + tab_h,
                    },
                ));
            }
        }

        let grid_top = tab_top + tab_h + sec_gap;
        let mut cells = Vec::with_capacity(GRID_COLS * VISIBLE_ROWS);
        let first_idx = nav.scroll_row.saturating_mul(GRID_COLS);
        for row in 0..VISIBLE_ROWS {
            for col in 0..GRID_COLS {
                let idx = first_idx + row * GRID_COLS + col;
                if idx >= item_count {
                    break;
                }
                let x = inner_left + col as i32 * (cell + gap);
                let y = grid_top + row as i32 * (cell + gap);
                cells.push((
                    idx,
                    Rect {
                        left: x,
                        top: y,
                        right: x + cell,
                        bottom: y + cell,
                    },
                ));
            }
        }

        let rows_total = total_rows(item_count);
        let (scrollbar_track, scrollbar_thumb) = if rows_total > VISIBLE_ROWS {
            let track = Rect {
                left: inner_left + grid_w + sb_gap,
                top: grid_top,
                right: inner_left + grid_w + sb_gap + sb_w,
                bottom: grid_top + grid_h,
            };
            let thumb_h = ((grid_h as usize * VISIBLE_ROWS) / rows_total).max(s(20).max(8) as usize) as i32;
            let max_scroll = rows_total - VISIBLE_ROWS;
            let avail = (grid_h - thumb_h).max(0);
            let thumb_y = grid_top + if max_scroll > 0 { (avail as usize * nav.scroll_row) / max_scroll } else { 0 } as i32;
            let thumb = Rect {
                left: track.left,
                top: thumb_y,
                right: track.right,
                bottom: (thumb_y + thumb_h).min(track.bottom),
            };
            (Some(track), Some(thumb))
        } else {
            (None, None)
        };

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
            title_bar,
            title_text,
            close_btn,
            divider_y,
            tab_prev,
            tab_next,
            tabs,
            cells,
            scrollbar_track,
            scrollbar_thumb,
        }
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<KeypadHit> {
        if contains(self.close_btn, x, y) {
            return Some(KeypadHit::Close);
        }
        if contains(self.title_bar, x, y) {
            return Some(KeypadHit::TitleBar);
        }
        if contains(self.tab_prev, x, y) {
            return Some(KeypadHit::TabPrev);
        }
        if contains(self.tab_next, x, y) {
            return Some(KeypadHit::TabNext);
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
        RegisterClassExW, SetWindowPos, ShowWindow, UpdateLayeredWindow, GA_ROOT, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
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
    const PREV_ARROW: [u16; 1] = [0x2039]; // ‹
    const NEXT_ARROW: [u16; 1] = [0x203A]; // ›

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
        tab_active_bg: u32,
        tab_active_fg: u32,
        scroll_thumb: u32,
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
        tab_active_bg: 0x0067C0,
        tab_active_fg: 0xFFFFFF,
        scroll_thumb: 0xC2C2C2,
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
        tab_active_bg: 0x4CC2FF,
        tab_active_fg: 0x111111,
        scroll_thumb: 0x6A6A6A,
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

    fn make_text_format(dw: &IDWriteFactory, px: i32, centered: bool, bold: bool) -> Option<IDWriteTextFormat> {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        // SAFETY: plain DirectWrite calls with live arguments.
        unsafe {
            let f = dw
                .CreateTextFormat(FONT, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px.max(1) as f32, LOCALE)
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
        let title_fmt = make_text_format(dw, layout.title_font_px, false, true)?;
        let tab_fmt = make_text_format(dw, layout.tab_font_px, true, false)?;
        let cell_fmt = make_text_format(dw, layout.cell_font_px, true, false)?;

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

            // Category tab arrows.
            for (hit, r, glyph) in [
                (KeypadHit::TabPrev, layout.tab_prev, &PREV_ARROW[..]),
                (KeypadHit::TabNext, layout.tab_next, &NEXT_ARROW[..]),
            ] {
                if hover == Some(hit) {
                    brush.SetColor(&color(theme.hover));
                    rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                }
                brush.SetColor(&color(theme.muted));
                rt.DrawText(glyph, &tab_fmt, &rect_f(r), &brush, opts, Default::default());
            }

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

            // 10-column x 5-row symbol cells.
            if let Some(cat) = cats.get(nav.cat_idx) {
                for &(idx, r) in &layout.cells {
                    let is_sel = idx == nav.sel_idx;
                    let is_hov = hover == Some(KeypadHit::Cell(idx));
                    if is_sel {
                        brush.SetColor(&color(theme.selected));
                        rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                        brush.SetColor(&color(theme.accent));
                        rt.DrawRoundedRectangle(&rounded(r, layout.cell_radius), &brush, 1.25, None::<&ID2D1StrokeStyle>);
                    } else if is_hov {
                        brush.SetColor(&color(theme.hover));
                        rt.FillRoundedRectangle(&rounded(r, layout.cell_radius), &brush);
                    }
                    if let Some(sym) = cat.items_utf16.get(idx) {
                        brush.SetColor(&color(theme.text));
                        rt.DrawText(sym, &cell_fmt, &rect_f(r), &brush, opts, Default::default());
                    }
                }
            }

            // Optional vertical scrollbar thumb.
            if let Some(thumb) = layout.scrollbar_thumb {
                brush.SetColor(&color(theme.scroll_thumb));
                rt.FillRoundedRectangle(&rounded(thumb, (thumb.right - thumb.left) / 2), &brush);
            }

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

    /// Set strictly BEFORE class registration / window creation to lock `DllCanUnloadNow()` (`[F4]`).
    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    static CLASS: Once = Once::new();
    static CLASS_OK: AtomicBool = AtomicBool::new(false);

    pub fn attempted() -> bool {
        ATTEMPTED.load(Ordering::Acquire)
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
            STATE.with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().and_then(|st| st.on_action.clone())))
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
        let snap = STATE.with(|s| {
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
            let item_count = cats.get(nav.cat_idx).map_or(0, |c| c.items_utf16.len());
            nav.clamp_bounds(cats.len(), item_count);
            let item_count = cats.get(nav.cat_idx).map_or(0, |c| c.items_utf16.len());
            let layout = KeypadLayout::compute(dpi, &nav, cats.len(), item_count);
            let frame = draw_keypad(&d2d, &dw, &layout, &nav, hover, cats, light)?;
            Some((layout, frame, nav))
        })
        .flatten();
        let Some((layout, frame, nav)) = built else {
            abort_on_redraw_failure(notify_on_abort);
            return false;
        };
        if present(hwnd, &frame, x, y) {
            STATE.with(|s| {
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
    /// - `WM_MOUSEWHEEL` saturating `i16 -> i32`, stepping AT MOST 1 row per message
    /// - `WM_DPICHANGED` clamped to `96..=480`, never dereferencing `lparam`, zero `RefCell` borrow across Win32 calls
    /// - `WM_CANCELMODE` / `WM_CAPTURECHANGED` / `WM_NCDESTROY` / panic paths clear state & release capture.
    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        guard::run(
            LRESULT(0),
            || match msg {
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                WM_LBUTTONDOWN => {
                    let (x, y) = client_xy(lparam);
                    let start_drag = STATE.with(|s| {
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
                    let drag_info = STATE.with(|s| {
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
                            STATE.with(|s| {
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
                    let (need_track, need_redraw) = STATE.with(|s| {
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
                            STATE.with(|s| {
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
                    let need_redraw = STATE.with(|s| {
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
                    let was_dragging = STATE.with(|s| {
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
                    let outcome = STATE.with(|s| {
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
                            KeypadHit::TabPrev => {
                                let cat_count = with_categories(|c| c.len()).unwrap_or(0);
                                st.nav.step_tab_strip(-1, cat_count);
                                ClickOutcome::LocalRedraw
                            }
                            KeypadHit::TabNext => {
                                let cat_count = with_categories(|c| c.len()).unwrap_or(0);
                                st.nav.step_tab_strip(1, cat_count);
                                ClickOutcome::LocalRedraw
                            }
                            KeypadHit::Tab(ci) => {
                                let cat_count = with_categories(|c| c.len()).unwrap_or(0);
                                st.nav.select_category(ci, cat_count);
                                ClickOutcome::LocalRedraw
                            }
                            KeypadHit::Cell(idx) => {
                                st.nav.sel_idx = idx;
                                let units = with_categories(|cats| {
                                    cats.get(st.nav.cat_idx)
                                        .and_then(|c| c.items_utf16.get(idx))
                                        .cloned()
                                })
                                .flatten();
                                match (st.on_action.clone(), units) {
                                    (Some(cb), Some(u)) => ClickOutcome::Dispatch(cb, KeypadAction::Insert(SymbolUnits::new(u))),
                                    _ => ClickOutcome::LocalRedraw,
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
                    let changed = STATE.with(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return false };
                        let Some(st) = g.as_mut() else { return false };
                        if st.hwnd != hwnd || !st.shown {
                            return false;
                        }
                        let item_count = with_categories(|cats| {
                            cats.get(st.nav.cat_idx).map_or(0, |c| c.items_utf16.len())
                        })
                        .unwrap_or(0);
                        let (next_accum, moved) = st.nav.apply_wheel(st.wheel_accum, delta_raw, item_count);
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
                    let cur_pos = STATE.with(|s| {
                        let Ok(mut g) = s.try_borrow_mut() else { return None };
                        let st = g.as_mut()?;
                        if st.hwnd != hwnd {
                            return None;
                        }
                        st.dpi = new_dpi;
                        Some((st.x, st.y, st.shown, st.nav))
                    });
                    if let Some((mut x, mut y, shown, nav)) = cur_pos {
                        if shown {
                            let mut wr = RECT::default();
                            // SAFETY: live window handle, outside `STATE` borrow.
                            if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                                x = wr.left;
                                y = wr.top;
                            }
                            let (cat_count, item_count) = with_categories(|cats| {
                                (cats.len(), cats.get(nav.cat_idx).map_or(0, |c| c.items_utf16.len()))
                            })
                            .unwrap_or((0, 0));
                            let new_layout = KeypadLayout::compute(new_dpi, &nav, cat_count, item_count);
                            if let Some(work) = monitor_work_for_hwnd(hwnd) {
                                (x, y) = clamp_to_work(x, y, new_layout.w, new_layout.h, work);
                            }
                            STATE.with(|s| {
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
                    STATE.with(|s| {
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
                    STATE.with(|s| {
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
                STATE.with(|s| {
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
        let existing = STATE.with(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.owner)))
        });
        let remembered = STATE.with(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().and_then(|st| st.remembered_pos))
        });
        let prev_nav = STATE.with(|s| {
            s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| st.nav))
        })
        .unwrap_or_default();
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
        let dummy_layout = KeypadLayout::compute(MIN_DPI, &prev_nav, 0, 0);
        STATE.with(|s| {
            if let Ok(mut g) = s.try_borrow_mut() {
                *g = Some(State {
                    hwnd,
                    owner,
                    shown: false,
                    x,
                    y,
                    dpi: MIN_DPI,
                    nav: prev_nav,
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
        let taken = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take()));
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
        STATE.with(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|st| st.shown && mine(st.hwnd))))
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
        let remembered = STATE.with(|s| {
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
        let mut nav = STATE
            .with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| st.nav)))
            .unwrap_or_default();
        let light = light_theme();
        let built = with_categories(|cats| {
            let item_count = cats.get(nav.cat_idx).map_or(0, |c| c.items_utf16.len());
            nav.clamp_to(cats.len(), item_count);
            let item_count = cats.get(nav.cat_idx).map_or(0, |c| c.items_utf16.len());
            let layout = KeypadLayout::compute(dpi, &nav, cats.len(), item_count);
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
        let was_shown = STATE.with(|s| {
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
                let hwnd = STATE.with(|s| {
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
                STATE.with(|s| {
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

    /// Applies one local keyboard navigation step (`Left`/`Right`/`Up`/`Down`/`Tab`/`Shift+Tab`/`PageUp`/`PageDown`)
    /// and redraws (zero IPC). Returns `false` if redraw failed and the keypad was closed fail-closed.
    pub fn handle_nav(nav_key: KeypadNavKey) -> bool {
        let changed = STATE.with(|s| {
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

    /// Returns a fresh `SymbolUnits` copy of the currently highlighted symbol (or `None` when closed).
    pub fn selected_symbol() -> Option<SymbolUnits> {
        let nav = STATE.with(|s| {
            let Ok(g) = s.try_borrow() else { return None };
            let st = g.as_ref()?;
            st.shown.then_some(st.nav)
        })?;
        with_categories(|cats| {
            cats.get(nav.cat_idx)
                .and_then(|c| c.items_utf16.get(nav.sel_idx))
                .cloned()
                .map(SymbolUnits::new)
        })
        .flatten()
    }

    #[cfg(test)]
    pub(crate) fn window_for_test() -> Option<(HWND, bool)> {
        STATE.with(|s| s.try_borrow().ok().and_then(|g| g.as_ref().map(|st| (st.hwnd, st.shown))))
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use win_impl::{attempted, destroy, handle_nav, hide, is_open, selected_symbol, show, symbols_loaded, ActionCb};
#[cfg(all(windows, test))]
#[allow(unused_imports)]
pub(crate) use win_impl::{clear_test_categories, load_categories_from_dir, set_test_categories, window_for_test};

#[cfg(test)]
mod tests {
    use super::*;
    use shanjie_win_proto::symbols::SymbolMenu;

    fn sample_cats() -> Vec<KeypadCategory> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        let bytes = std::fs::read(&path).expect("read chewing-symbols.dat");
        SymbolMenu::parse(&bytes).unwrap().to_keypad_categories()
    }

    #[test]
    fn nav_2d_grid_category_switching_and_wheel_single_step_cap() {
        let cats = sample_cats();
        assert_eq!(cats.len(), 20);
        assert_eq!(cats[0].items_utf16.len(), 32);

        let mut nav = KeypadNavState::default();
        assert!(nav.apply_nav(KeypadNavKey::Right, &cats));
        assert_eq!(nav.sel_idx, 1);
        assert!(nav.apply_nav(KeypadNavKey::Down, &cats));
        assert_eq!(nav.sel_idx, 11);
        assert!(nav.apply_nav(KeypadNavKey::Up, &cats));
        assert_eq!(nav.sel_idx, 1);
        assert!(nav.apply_nav(KeypadNavKey::Left, &cats));
        assert_eq!(nav.sel_idx, 0);
        assert!(nav.apply_nav(KeypadNavKey::Left, &cats));
        assert_eq!(nav.sel_idx, 31, "Left wraps from 0 to last item in category");

        // Tab / Shift+Tab cycle through categories and reset sel_idx & scroll_row.
        assert!(nav.apply_nav(KeypadNavKey::NextCategory, &cats));
        assert_eq!((nav.cat_idx, nav.sel_idx, nav.scroll_row), (1, 0, 0));
        assert!(nav.apply_nav(KeypadNavKey::PrevCategory, &cats));
        assert_eq!((nav.cat_idx, nav.sel_idx, nav.scroll_row), (0, 0, 0));
        assert!(nav.apply_nav(KeypadNavKey::PrevCategory, &cats));
        assert_eq!(nav.cat_idx, 19);

        // Find Emoji category (> 50 items) and verify forged extreme wheel deltas move AT MOST 1 row per message!
        let emoji_cat = cats.iter().position(|c| c.items_utf16.len() > GRID_COLS * VISIBLE_ROWS).expect("emoji category");
        nav.select_category(emoji_cat, cats.len());
        let n = cats[emoji_cat].items_utf16.len();
        let (acc, moved) = nav.apply_wheel(0, -32760, n);
        assert!(moved && acc == 0 && nav.scroll_row == 1, "forged -32760 wheel steps AT MOST 1 row");
        let (acc, moved) = nav.apply_wheel(0, i16::MIN, n);
        assert!(moved && acc == 0 && nav.scroll_row == 2, "forged i16::MIN wheel steps AT MOST 1 row");
        let (acc, moved) = nav.apply_wheel(0, 32760, n);
        assert!(moved && acc == 0 && nav.scroll_row == 1, "forged +32760 wheel steps AT MOST 1 row back");

        // Redraw clamping (`clamp_bounds`) must NOT snap wheel `scroll_row` or tab-strip `tab_scroll` back to `sel_idx`/`cat_idx`.
        nav.select_category(emoji_cat, cats.len());
        assert_eq!((nav.sel_idx, nav.scroll_row), (0, 0));
        let (_, moved) = nav.apply_wheel(0, -120, n);
        assert!(moved && nav.scroll_row == 1);
        nav.clamp_bounds(cats.len(), n);
        assert_eq!(nav.scroll_row, 1, "clamp_bounds must preserve mouse-wheel scroll_row while sel_idx == 0");

        nav.select_category(0, cats.len());
        assert_eq!((nav.cat_idx, nav.tab_scroll), (0, 0));
        nav.step_tab_strip(1, cats.len());
        assert_eq!(nav.tab_scroll, 1);
        nav.clamp_bounds(cats.len(), cats[0].items_utf16.len());
        assert_eq!(nav.tab_scroll, 1, "clamp_bounds must preserve tab-arrow tab_scroll while cat_idx == 0");
    }

    #[test]
    fn dpi_clamping_layout_bounds_hit_testing_and_work_area_clamping() {
        assert_eq!(clamp_dpi(0), MIN_DPI);
        assert_eq!(clamp_dpi(48), MIN_DPI);
        assert_eq!(clamp_dpi(96), 96);
        assert_eq!(clamp_dpi(144), 144);
        assert_eq!(clamp_dpi(480), 480);
        assert_eq!(clamp_dpi(u32::MAX), MAX_DPI);

        let nav = KeypadNavState::default();
        for dpi in [0u32, 96, 144, 192, 480, 9999] {
            let l = KeypadLayout::compute(dpi, &nav, 20, 120);
            assert!(l.w > 0 && l.w <= MAX_FRAME_DIM);
            assert!(l.h > 0 && l.h <= MAX_FRAME_DIM);
            assert_eq!(l.cells.len(), GRID_COLS * VISIBLE_ROWS);
            assert!(l.scrollbar_track.is_some() && l.scrollbar_thumb.is_some());
            assert!(l.hit_test(l.close_btn.left + 1, l.close_btn.top + 1) == Some(KeypadHit::Close));
            assert!(l.hit_test(l.title_bar.left + 2, l.title_bar.top + 2) == Some(KeypadHit::TitleBar));
            assert!(l.hit_test(l.cells[0].1.left + 1, l.cells[0].1.top + 1) == Some(KeypadHit::Cell(0)));
        }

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

        // Valid real chewing-symbols.dat -> loads 20 categories / 1297 symbols.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/lexicon/chewing-symbols.dat");
        std::fs::copy(&src, lex.join("chewing-symbols.dat")).unwrap();
        let cats = load_categories_from_dir(&base).expect("valid chewing-symbols.dat loads");
        assert_eq!(cats.len(), 20);
        assert_eq!(cats[0].items_utf16.len(), 32);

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
