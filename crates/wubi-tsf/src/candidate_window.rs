//! Minimal non-activating popup window that displays the candidate list.
//!
//! Keyboard selection only (M2): mouse clicks are ignored
//! (`WM_MOUSEACTIVATE` -> `MA_NOACTIVATE`) and the window never takes focus.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW,
    GetStockObject, InvalidateRect, MonitorFromRect, SelectObject, SetBkMode, SetTextColor,
    DEFAULT_GUI_FONT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBRUSH, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_MOUSEACTIVATE,
    WM_NCDESTROY, WM_PAINT, WNDCLASSEXW, WS_BORDER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaCandidateWindow");
const ROW_HEIGHT: i32 = 24;
const PADDING: i32 = 4;
/// Gap between the composition text and the window.
const GAP: i32 = 2;

struct CandUi {
    /// Typed code, drawn on the first row above the candidates.
    code: String,
    items: Vec<String>,
    selected: usize,
}

static CLASS_ONCE: OnceLock<bool> = OnceLock::new();

fn ensure_class() -> bool {
    *CLASS_ONCE.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: Default::default(),
            lpfnWndProc: Some(cand_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(module.0),
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: CLASS_NAME,
            hIconSm: Default::default(),
        };
        let atom = RegisterClassExW(&wc);
        // 0 means failure; a repeated registration is prevented by OnceLock.
        atom != 0
    })
}

unsafe extern "system" fn cand_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
            if !raw.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Arc::from_raw(raw));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);

    let bg: HBRUSH = CreateSolidBrush(COLORREF(0x00FF_FFFF));
    FillRect(hdc, &rc, bg);
    let _ = DeleteObject(HGDIOBJ(bg.0));

    let old_font = SelectObject(hdc, GetStockObject(DEFAULT_GUI_FONT));
    let _ = SetBkMode(hdc, TRANSPARENT);

    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
    if !raw.is_null() {
        let ui = &*raw;
        if let Ok(guard) = ui.lock() {
            let highlight = CreateSolidBrush(COLORREF(0x00D7_7800));
            let mut code_rc = RECT {
                left: PADDING + 6,
                top: PADDING,
                right: (rc.right - PADDING - 4).max(PADDING + 1),
                bottom: PADDING + ROW_HEIGHT,
            };
            SetTextColor(hdc, COLORREF(0x0080_4000));
            let mut code: Vec<u16> = guard.code.encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut code,
                &mut code_rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
            let separator = RECT {
                left: PADDING,
                top: PADDING + ROW_HEIGHT,
                right: rc.right - PADDING,
                bottom: PADDING + ROW_HEIGHT + 1,
            };
            let line = CreateSolidBrush(COLORREF(0x00C0_C0C0));
            FillRect(hdc, &separator, line);
            let _ = DeleteObject(HGDIOBJ(line.0));
            for (index, item) in guard.items.iter().enumerate() {
                let top = PADDING + (index as i32 + 1) * ROW_HEIGHT;
                let row = RECT {
                    left: PADDING,
                    top,
                    right: (rc.right - PADDING).max(PADDING + 1),
                    bottom: top + ROW_HEIGHT,
                };
                let selected = index == guard.selected;
                if selected {
                    FillRect(hdc, &row, highlight);
                    SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                } else {
                    SetTextColor(hdc, COLORREF(0x0000_0000));
                }
                let mut text_rc = RECT {
                    left: row.left + 6,
                    right: row.right - 4,
                    ..row
                };
                let mut wide: Vec<u16> = item.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut wide,
                    &mut text_rc,
                    DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                );
            }
            let _ = DeleteObject(HGDIOBJ(highlight.0));
        }
    }

    SelectObject(hdc, old_font);
    let _ = EndPaint(hwnd, &ps);
}

/// Owned popup window state. `hwnd` is stored as an integer so the enclosing
/// state can be moved across threads (the window is only touched on the TSF
/// thread that created it).
pub struct CandidateWindow {
    hwnd: isize,
    ui: Arc<Mutex<CandUi>>,
    /// The window went above the caret during this composition; it stays
    /// there rather than jumping back below as the list changes size.
    above: bool,
}

impl CandidateWindow {
    pub fn new() -> Self {
        CandidateWindow {
            hwnd: 0,
            ui: Arc::new(Mutex::new(CandUi {
                code: String::new(),
                items: Vec::new(),
                selected: 0,
            })),
            above: false,
        }
    }

    fn ensure(&mut self) -> Option<HWND> {
        if self.hwnd != 0 {
            return Some(HWND(self.hwnd as *mut c_void));
        }
        if !ensure_class() {
            return None;
        }
        let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let created = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS_NAME,
                w!(""),
                WS_POPUP | WS_BORDER,
                0,
                0,
                200,
                100,
                None,
                None,
                Some(HINSTANCE(hinstance.0)),
                None,
            )
        };
        match created {
            Ok(hwnd) => {
                let raw = Arc::into_raw(Arc::clone(&self.ui)) as isize;
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw);
                }
                self.hwnd = hwnd.0 as isize;
                Some(hwnd)
            }
            Err(_) => None,
        }
    }

    /// Update contents and show (or move) the window near `anchor`.
    pub fn show(&mut self, code: &str, items: &[String], selected: usize, anchor: Option<RECT>) {
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.code.clear();
            ui.code.push_str(code);
            ui.items.clear();
            ui.items.extend(items.iter().cloned());
            ui.selected = selected;
        }
        let Some(hwnd) = self.ensure() else {
            return;
        };
        let width = window_width(code, items);
        let height = window_height(items.len() + 1);
        let (x, y) = match anchor {
            Some(rc) => {
                let (x, y, above) = place(rc, width, height, work_area(&rc), self.above);
                self.above = above;
                (x, y)
            }
            None => (200, 200),
        };
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Forget the above/below choice; called when the composition ends.
    pub fn forget_side(&mut self) {
        self.above = false;
    }

    pub fn hide(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut c_void), SW_HIDE);
            }
        }
    }

    pub fn destroy(&mut self) {
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut c_void);
            self.hwnd = 0;
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

impl Default for CandidateWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Work area (screen minus taskbar) of the monitor showing `anchor`.
fn work_area(anchor: &RECT) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromRect(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}

/// Top-left corner for a `width` x `height` window next to `anchor`, and
/// whether it is above: below the anchor when it fits in `work`, otherwise
/// above it, and shifted left to stay on screen. `keep_above` keeps an
/// earlier above placement while it still fits.
fn place(
    anchor: RECT,
    width: i32,
    height: i32,
    work: Option<RECT>,
    keep_above: bool,
) -> (i32, i32, bool) {
    let below = anchor.bottom + GAP;
    let Some(work) = work else {
        return (anchor.left, below, false);
    };
    let above = anchor.top - GAP - height;
    let fits_above = above >= work.top;
    let go_above = fits_above && (keep_above || below + height > work.bottom);
    let x = anchor.left.min(work.right - width).max(work.left);
    (x, if go_above { above } else { below }, go_above)
}

fn window_width(code: &str, items: &[String]) -> i32 {
    let max_chars = items
        .iter()
        .map(|item| item.chars().count())
        .chain(std::iter::once(code.chars().count()))
        .max()
        .unwrap_or(4) as i32;
    (max_chars * 16 + 32).clamp(140, 640)
}

fn window_height(item_count: usize) -> i32 {
    item_count as i32 * ROW_HEIGHT + PADDING * 2
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    fn caret(left: i32, top: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + 40,
            bottom: top + 20,
        }
    }

    #[test]
    fn below_the_caret_when_it_fits() {
        assert_eq!(
            place(caret(100, 300), 200, 150, Some(WORK), false),
            (100, 322, false)
        );
    }

    #[test]
    fn flips_above_near_the_bottom() {
        // 1000 + 20 + 2 + 150 > 1040, so the window goes above: 1000 - 2 - 150.
        assert_eq!(
            place(caret(100, 1000), 200, 150, Some(WORK), false),
            (100, 848, true)
        );
    }

    #[test]
    fn stays_above_once_flipped_while_it_fits() {
        // A shorter list would fit below, but the window keeps its side.
        assert_eq!(
            place(caret(100, 900), 200, 60, Some(WORK), true),
            (100, 838, true)
        );
        assert_eq!(
            place(caret(100, 900), 200, 60, Some(WORK), false),
            (100, 922, false)
        );
        // Above no longer fits: fall back to below.
        assert_eq!(
            place(caret(100, 50), 200, 150, Some(WORK), true),
            (100, 72, false)
        );
    }

    #[test]
    fn shifts_left_at_the_right_edge() {
        assert_eq!(
            place(caret(1850, 300), 200, 150, Some(WORK), false),
            (1720, 322, false)
        );
    }

    #[test]
    fn stays_below_when_neither_side_fits() {
        let short = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 200,
        };
        assert_eq!(
            place(caret(100, 100), 200, 150, Some(short), false),
            (100, 122, false)
        );
    }
}
