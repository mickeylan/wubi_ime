//! Status bar fixed at the bottom-right corner of the primary work area,
//! modelled on the Microsoft IME bar: grip, Chinese/English mode, half/full
//! width shape, punctuation mode and emoji. Clicking a mode cell toggles it,
//! clicking the emoji cell opens the emoji panel; the window never takes focus.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetDC, GetDeviceCaps, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HGDIOBJ, LOGPIXELSY, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SPI_GETWORKAREA, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaStatusWindow");
/// Layout at 96 DPI; scaled by the screen DPI.
const GRIP_WIDTH: i32 = 12;
const CELL_WIDTH: i32 = 34;
const CELL_COUNT: i32 = 4;
const HEIGHT: i32 = 34;
const MARGIN: i32 = 4;

/// A clickable cell of the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusItem {
    Mode,
    Shape,
    Punct,
    Emoji,
    /// Right click anywhere on the bar: open the settings app.
    Settings,
}

pub type ClickHandler = Arc<dyn Fn(StatusItem)>;

struct StatusUi {
    chinese: bool,
    full_shape: bool,
    full_width_punct: bool,
    emoji: bool,
    scale: f32,
    on_click: Option<ClickHandler>,
}

static CLASS_ONCE: OnceLock<bool> = OnceLock::new();

fn ensure_class() -> bool {
    *CLASS_ONCE.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(status_wnd_proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

fn scaled(value: i32, scale: f32) -> i32 {
    (value as f32 * scale).round() as i32
}

/// Cells shown: the emoji cell is optional and always last.
fn cell_count(emoji: bool) -> i32 {
    if emoji {
        CELL_COUNT
    } else {
        CELL_COUNT - 1
    }
}

/// Cell under client x coordinate `x`: 0 = mode, 1 = shape, 2 = punctuation,
/// 3 = emoji.
fn cell_at(x: i32, scale: f32, emoji: bool) -> Option<i32> {
    let offset = x - scaled(GRIP_WIDTH, scale);
    if offset < 0 {
        return None;
    }
    let cell = offset / scaled(CELL_WIDTH, scale).max(1);
    (cell < cell_count(emoji)).then_some(cell)
}

unsafe extern "system" fn status_wnd_proc(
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
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if !raw.is_null() {
                // Clone the handler out of the lock: it updates this window again.
                let (scale, emoji, handler) = match (*raw).lock() {
                    Ok(ui) => (ui.scale, ui.emoji, ui.on_click.clone()),
                    Err(_) => return LRESULT(0),
                };
                let item = match cell_at(x, scale, emoji) {
                    Some(0) => Some(StatusItem::Mode),
                    Some(1) => Some(StatusItem::Shape),
                    Some(2) => Some(StatusItem::Punct),
                    Some(3) => Some(StatusItem::Emoji),
                    _ => None,
                };
                if let (Some(item), Some(handler)) = (item, handler) {
                    handler(item);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if !raw.is_null() {
                let handler = match (*raw).lock() {
                    Ok(ui) => ui.on_click.clone(),
                    Err(_) => return LRESULT(0),
                };
                if let Some(handler) = handler {
                    handler(StatusItem::Settings);
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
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
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
    let state = if raw.is_null() {
        None
    } else {
        (*raw)
            .lock()
            .ok()
            .map(|ui| (ui.chinese, ui.full_shape, ui.full_width_punct, ui.emoji, ui.scale))
    };
    if let Some((chinese, full_shape, full_width_punct, emoji, scale)) = state {
        let width = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(emoji), scale);
        let height = scaled(HEIGHT, scale);
        let bg = CreateSolidBrush(COLORREF(0x00D3_CEC9));
        FillRect(hdc, &RECT { left: 0, top: 0, right: width, bottom: height }, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        let grip = CreateSolidBrush(COLORREF(0x0094_8F8A));
        for offset in [4, 7] {
            let x = scaled(offset, scale);
            let line = RECT {
                left: x,
                top: scaled(8, scale),
                right: x + scaled(1, scale).max(1),
                bottom: height - scaled(8, scale),
            };
            FillRect(hdc, &line, grip);
        }
        let _ = DeleteObject(HGDIOBJ(grip.0));

        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x0000_0000));
        let font_height = -scaled(18, scale);
        let text_font = CreateFontW(
            font_height, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0,
            w!("Microsoft YaHei UI"),
        );
        let symbol_font = CreateFontW(
            font_height, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0,
            w!("Segoe UI Symbol"),
        );
        let mode = if chinese { "中" } else { "英" };
        let punct = if full_width_punct { "°," } else { ".," };
        // Half width shows a moon, full width a filled circle.
        let shape = if full_shape { "\u{25CF}" } else { "\u{263D}" };
        let cells = [
            (mode, text_font),
            (shape, symbol_font),
            (punct, text_font),
            ("\u{263A}", symbol_font),
        ];
        let old_font = SelectObject(hdc, HGDIOBJ(text_font.0));
        let shown = &cells[..cell_count(emoji) as usize];
        for (index, (text, font)) in shown.iter().enumerate() {
            SelectObject(hdc, HGDIOBJ(font.0));
            let left = scaled(GRIP_WIDTH + CELL_WIDTH * index as i32, scale);
            let mut rc = RECT {
                left,
                top: 0,
                right: left + scaled(CELL_WIDTH, scale),
                bottom: height,
            };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(hdc, &mut wide, &mut rc, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        }
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(text_font.0));
        let _ = DeleteObject(HGDIOBJ(symbol_font.0));
    }
    let _ = EndPaint(hwnd, &ps);
}

/// Screen DPI divided by 96.
fn screen_scale() -> f32 {
    unsafe {
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        ReleaseDC(None, hdc);
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    }
}

/// Owned status bar window; like the candidate window it is only touched on
/// the TSF thread that created it.
pub struct StatusWindow {
    hwnd: isize,
    ui: Arc<Mutex<StatusUi>>,
}

impl StatusWindow {
    pub fn new() -> Self {
        StatusWindow {
            hwnd: 0,
            ui: Arc::new(Mutex::new(StatusUi {
                chinese: true,
                full_shape: false,
                full_width_punct: true,
                emoji: true,
                scale: 1.0,
                on_click: None,
            })),
        }
    }

    pub fn set_handler(&mut self, handler: ClickHandler) {
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.on_click = Some(handler);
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
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(HINSTANCE(hinstance.0)),
                None,
            )
        };
        let hwnd = created.ok()?;
        let raw = Arc::into_raw(Arc::clone(&self.ui)) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw);
        }
        self.hwnd = hwnd.0 as isize;
        Some(hwnd)
    }

    /// Show the bar with the given modes at the bottom-right of the work area;
    /// `emoji` adds the emoji button.
    pub fn show(&mut self, chinese: bool, full_shape: bool, full_width_punct: bool, emoji: bool) {
        let scale = screen_scale();
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.chinese = chinese;
            ui.full_shape = full_shape;
            ui.full_width_punct = full_width_punct;
            ui.emoji = emoji;
            ui.scale = scale;
        }
        let Some(hwnd) = self.ensure() else {
            return;
        };
        let width = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(emoji), scale);
        let height = scaled(HEIGHT, scale);
        let mut work = RECT::default();
        unsafe {
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_err()
            {
                return;
            }
            let margin = scaled(MARGIN, scale);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                work.right - width - margin,
                work.bottom - height - margin,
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

impl Default for StatusWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for StatusWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_map_to_cells() {
        assert_eq!(cell_at(5, 1.0, true), None);
        assert_eq!(cell_at(12, 1.0, true), Some(0));
        assert_eq!(cell_at(45, 1.0, true), Some(0));
        assert_eq!(cell_at(46, 1.0, true), Some(1));
        assert_eq!(cell_at(80, 1.0, true), Some(2));
        assert_eq!(cell_at(114, 1.0, true), Some(3));
        assert_eq!(cell_at(148, 1.0, true), None);
        // Without the emoji button the bar ends after the punctuation cell.
        assert_eq!(cell_at(80, 1.0, false), Some(2));
        assert_eq!(cell_at(114, 1.0, false), None);
        // 150% DPI: grip 18, cells 51 wide.
        assert_eq!(cell_at(70, 1.5, true), Some(1));
    }
}
