//! Minimal non-activating popup window that displays the candidate list.
//!
//! Keyboard selection only (M2): mouse clicks are ignored
//! (`WM_MOUSEACTIVATE` -> `MA_NOACTIVATE`) and the window never takes focus.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject,
    InvalidateRect, SelectObject, SetBkMode, SetTextColor, DEFAULT_GUI_FONT, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, HBRUSH, HGDIOBJ, TRANSPARENT,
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

struct CandUi {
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
            for (index, item) in guard.items.iter().enumerate() {
                let top = PADDING + index as i32 * ROW_HEIGHT;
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
}

impl CandidateWindow {
    pub fn new() -> Self {
        CandidateWindow {
            hwnd: 0,
            ui: Arc::new(Mutex::new(CandUi {
                items: Vec::new(),
                selected: 0,
            })),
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
    pub fn show(&mut self, items: &[String], selected: usize, anchor: Option<RECT>) {
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.items.clear();
            ui.items.extend(items.iter().cloned());
            ui.selected = selected;
        }
        let Some(hwnd) = self.ensure() else {
            return;
        };
        let width = window_width(items);
        let height = window_height(items.len());
        let (x, y) = match anchor {
            Some(rc) => (rc.left, rc.bottom + 2),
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

fn window_width(items: &[String]) -> i32 {
    let max_chars = items
        .iter()
        .map(|item| item.chars().count())
        .max()
        .unwrap_or(4) as i32;
    (max_chars * 16 + 32).clamp(140, 640)
}

fn window_height(item_count: usize) -> i32 {
    item_count as i32 * ROW_HEIGHT + PADDING * 2
}
