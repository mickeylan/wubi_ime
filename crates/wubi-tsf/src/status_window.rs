//! Draggable status bar initially at the primary work area's bottom-right,
//! modelled on the Microsoft IME bar: grip, Chinese/English mode, half/full
//! width shape, punctuation mode, optional emoji and a root chart shortcut.
//! Mode cells toggle, emoji opens the emoji panel, and the root chart opens in
//! the system's associated image viewer. Chinese balloon tips explain each
//! cell; the status window and tips never take focus.

use crate::trace::trace;
use crate::ui_theme;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW, GetStockObject, InvalidateRect,
    MonitorFromPoint, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FW_NORMAL, HDC, HGDIOBJ, LOGPIXELSY, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_DELTOOLW, TTM_POP, TTS_ALWAYSTIP, TTS_BALLOON, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, LoadCursorW, RegisterClassExW, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE,
    SM_CXDRAG, SM_CYDRAG, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_STYLE,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SHOWWINDOW, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaStatusWindow");
// Installed alongside the DLL, independent of the host executable or working directory.
const ROOT_CHART_FILE: &str = "wubi-roots.jpg";
// TTTOOLINFOW_V1_SIZE: hosts need not opt into Common Controls v6. The
// full modern struct (including lpReserved) is rejected by legacy controls.
// No lParam/reserved fields are used, so the original prefix suffices.
const TOOL_INFO_SIZE: u32 = std::mem::offset_of!(TTTOOLINFOW, lParam) as u32;
/// Layout at 96 DPI; scaled by the screen DPI.
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, PostMessageW, SetTimer, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE,
    WM_TIMER,
};
const REFRESH_SCALE: u32 = WM_APP + 52;
const SHIFT_RELEASE_TIMER: usize = 11;
const GRIP_WIDTH: i32 = 12;
const CELL_WIDTH: i32 = 34;
const HEIGHT: i32 = 34;
const MARGIN: i32 = 4;
/// Rounded corner radius at 96 DPI.
const CORNER: i32 = 8;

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

/// UI-only actions stay here rather than expanding the engine's StatusItem API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Mode,
    Shape,
    Punct,
    Emoji,
    RootChart,
}

impl Cell {
    fn status_item(self) -> Option<StatusItem> {
        match self {
            Self::Mode => Some(StatusItem::Mode),
            Self::Shape => Some(StatusItem::Shape),
            Self::Punct => Some(StatusItem::Punct),
            Self::Emoji => Some(StatusItem::Emoji),
            Self::RootChart => None,
        }
    }
}

fn cells(emoji: bool) -> &'static [Cell] {
    if emoji {
        &[
            Cell::Mode,
            Cell::Shape,
            Cell::Punct,
            Cell::Emoji,
            Cell::RootChart,
        ]
    } else {
        &[Cell::Mode, Cell::Shape, Cell::Punct, Cell::RootChart]
    }
}

fn tooltip_text(cell: Cell, chinese: bool, full_shape: bool, full_width_punct: bool) -> PCWSTR {
    match cell {
        Cell::Mode if chinese => w!("中英文切换：当前中文，点击切换到英文；右键打开菜单"),
        Cell::Mode => w!("中英文切换：当前英文，点击切换到中文；右键打开菜单"),
        Cell::Shape if full_shape => w!("全半角切换：当前全角，点击切换到半角；右键打开菜单"),
        Cell::Shape => w!("全半角切换：当前半角，点击切换到全角；右键打开菜单"),
        Cell::Punct if full_width_punct => {
            w!("标点切换：当前中文标点，点击切换到英文标点；右键打开菜单")
        }
        Cell::Punct => w!("标点切换：当前英文标点，点击切换到中文标点；右键打开菜单"),
        Cell::Emoji => w!("打开表情面板；右键打开菜单"),
        Cell::RootChart => w!("打开五笔字型字根表；右键打开菜单"),
    }
}

fn root_chart_path() -> Option<PathBuf> {
    crate::lexicon::dll_dir().map(|dir| dir.join(ROOT_CHART_FILE))
}

fn open_root_chart(hwnd: HWND) {
    let Some(path) = root_chart_path() else {
        trace!("open root chart failed: DLL directory unavailable");
        return;
    };
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Shell file association handles spaces/Unicode without a command interpreter.
    // Do not wait for a viewer process on the TSF thread. A restricted host or a
    // missing image/association may reject the launch; leave input state intact.
    let result = unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            PCWSTR(path_wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        trace!("open root chart failed: shell code {}", result.0 as isize);
    }
}

/// One left-button gesture. Once dragged, returning to the start cannot click.
#[derive(Clone, Copy)]
struct Press {
    screen: POINT,
    origin: POINT,
    threshold: (i32, i32),
    cell: Option<Cell>,
    dragging: bool,
}

impl Press {
    fn advance(&mut self, screen: POINT) -> Option<POINT> {
        let dx = screen.x - self.screen.x;
        let dy = screen.y - self.screen.y;
        self.dragging |= dx.abs() > self.threshold.0 || dy.abs() > self.threshold.1;
        self.dragging.then_some(POINT {
            x: self.origin.x + dx,
            y: self.origin.y + dy,
        })
    }
}

struct StatusUi {
    chinese: bool,
    full_shape: bool,
    full_width_punct: bool,
    emoji: bool,
    scale: f32,
    /// Appearance resolved by the last `show`.
    dark: bool,
    visible: bool,
    /// Cell under the pointer, for the hover highlight only.
    hover: Option<Cell>,
    on_click: Option<ClickHandler>,
    on_display: Option<Arc<dyn Fn()>>,
    shift_check: Option<Arc<dyn Fn() -> bool>>,
    press: Option<Press>,
    // Only a successful user move sets this; no settings or cross-window lifetime.
    position: Option<POINT>,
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

/// Emoji remains optional; the root chart is always the final cell.
fn cell_count(emoji: bool) -> i32 {
    cells(emoji).len() as i32
}

/// One geometry definition for drawing, hit testing and native tooltip tools.
/// Scale boundaries, not individual widths, to avoid fractional-DPI gaps.
fn cell_rect(index: usize, scale: f32) -> RECT {
    RECT {
        left: scaled(GRIP_WIDTH + CELL_WIDTH * index as i32, scale),
        top: 0,
        right: scaled(GRIP_WIDTH + CELL_WIDTH * (index as i32 + 1), scale),
        bottom: scaled(HEIGHT, scale),
    }
}

fn cell_at(x: i32, scale: f32, emoji: bool) -> Option<Cell> {
    cells(emoji).iter().enumerate().find_map(|(index, cell)| {
        let rect = cell_rect(index, scale);
        (x >= rect.left && x < rect.right).then_some(*cell)
    })
}

fn hit_cell(point: POINT, scale: f32, emoji: bool) -> Option<Cell> {
    (point.y >= 0 && point.y < scaled(HEIGHT, scale))
        .then(|| cell_at(point.x, scale, emoji))
        .flatten()
}

fn mouse_point(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam.0 as u16 as i16 as i32,
        y: (lparam.0 >> 16) as u16 as i16 as i32,
    }
}

/// Signed screen coordinates are needed for monitors left/above the primary.
fn work_area(point: Option<POINT>) -> Option<RECT> {
    unsafe {
        if let Some(point) = point {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            return GetMonitorInfoW(monitor, &mut info)
                .as_bool()
                .then_some(info.rcWork);
        }
        let mut work = RECT::default();
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()
        .map(|()| work)
    }
}

fn clamp_position(point: POINT, width: i32, height: i32, work: RECT) -> POINT {
    POINT {
        x: point
            .x
            .clamp(work.left, (work.right - width).max(work.left)),
        y: point
            .y
            .clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

unsafe fn cancel_press(hwnd: HWND, release: bool) {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
    if !raw.is_null() {
        if let Ok(mut ui) = (*raw).lock() {
            ui.press = None;
        }
    }
    // ReleaseCapture synchronously sends WM_CAPTURECHANGED. Never hold ui here,
    // nor release capture belonging to another window.
    if release && GetCapture() == hwnd {
        let _ = ReleaseCapture();
    }
}

unsafe fn move_pointer(hwnd: HWND, screen: POINT) {
    if GetCapture() != hwnd {
        cancel_press(hwnd, false);
        return;
    }
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
    if raw.is_null() {
        return;
    }
    let target = {
        let Ok(mut ui) = (*raw).lock() else {
            return;
        };
        ui.press.as_mut().and_then(|press| press.advance(screen))
    };
    let Some(target) = target else {
        return;
    };
    let Some(work) = work_area(Some(screen)) else {
        return;
    };
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return;
    }
    // Clip only on work areas smaller than the bar (also used by show()).
    let width = (rect.right - rect.left).min((work.right - work.left).max(1));
    let height = (rect.bottom - rect.top).min((work.bottom - work.top).max(1));
    let point = clamp_position(target, width, height, work);
    if SetWindowPos(
        hwnd,
        None,
        point.x,
        point.y,
        width,
        height,
        SWP_NOACTIVATE | SWP_NOZORDER,
    )
    .is_ok()
    {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
        if !raw.is_null() {
            if let Ok(mut ui) = (*raw).lock() {
                ui.position = Some(point);
            }
        }
    }
}

unsafe extern "system" fn status_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The buffered frame covers every pixel it invalidates.
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            // A move can change DPI synchronously while the engine owns its lock.
            let _ = PostMessageW(Some(hwnd), REFRESH_SCALE, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        REFRESH_SCALE => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if !raw.is_null() {
                let refresh = (*raw).lock().ok().and_then(|ui| ui.on_display.clone());
                if let Some(refresh) = refresh {
                    refresh();
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SHIFT_RELEASE_TIMER => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if !raw.is_null() {
                let check = (*raw).lock().ok().and_then(|ui| ui.shift_check.clone());
                // Run outside the UI lock: a mode switch redraws this bar.
                if check.is_some_and(|check| check()) {
                    return LRESULT(0);
                }
            }
            let _ = KillTimer(Some(hwnd), SHIFT_RELEASE_TIMER);
            LRESULT(0)
        }
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            cancel_press(hwnd, true);
            let client = mouse_point(lparam);
            let mut screen = client;
            let mut rect = RECT::default();
            if !ClientToScreen(hwnd, &mut screen).as_bool()
                || GetWindowRect(hwnd, &mut rect).is_err()
            {
                return LRESULT(0);
            }
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if raw.is_null() {
                return LRESULT(0);
            }
            {
                let Ok(mut ui) = (*raw).lock() else {
                    return LRESULT(0);
                };
                ui.press = Some(Press {
                    screen,
                    origin: POINT {
                        x: rect.left,
                        y: rect.top,
                    },
                    threshold: (
                        GetSystemMetrics(SM_CXDRAG).max(1),
                        GetSystemMetrics(SM_CYDRAG).max(1),
                    ),
                    cell: hit_cell(client, ui.scale, ui.emoji),
                    dragging: false,
                });
            }
            SetCapture(hwnd);
            if GetCapture() != hwnd {
                cancel_press(hwnd, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONUP => {
            let client = mouse_point(lparam);
            let mut screen = client;
            if !ClientToScreen(hwnd, &mut screen).as_bool() {
                cancel_press(hwnd, true);
                return LRESULT(0);
            }
            // Also check the release point: a fast drag may have no move message.
            move_pointer(hwnd, screen);
            if msg == WM_MOUSEMOVE {
                // Hover only changes the cell under the pointer, never the drag.
                let changed = {
                    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
                    if raw.is_null() {
                        false
                    } else if let Ok(mut ui) = (*raw).lock() {
                        let next = if ui.press.as_ref().is_some_and(|press| press.dragging) {
                            None
                        } else {
                            hit_cell(client, ui.scale, ui.emoji)
                        };
                        if ui.hover == next {
                            false
                        } else {
                            ui.hover = next;
                            true
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tracking);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            let callback = if raw.is_null() {
                None
            } else {
                let Ok(mut ui) = (*raw).lock() else {
                    return LRESULT(0);
                };
                let press = ui.press.take();
                press
                    .filter(|p| !p.dragging)
                    .and_then(|p| p.cell)
                    .filter(|cell| Some(*cell) == hit_cell(client, ui.scale, ui.emoji))
                    .map(|cell| (cell, ui.on_click.clone()))
            };
            // Clear gesture and release capture before callbacks, which refresh us.
            cancel_press(hwnd, true);
            if let Some((cell, handler)) = callback {
                if cell == Cell::RootChart {
                    open_root_chart(hwnd);
                } else if let (Some(item), Some(handler)) = (cell.status_item(), handler) {
                    handler(item);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            let changed = if raw.is_null() {
                false
            } else if let Ok(mut ui) = (*raw).lock() {
                ui.hover.take().is_some()
            } else {
                false
            };
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            cancel_press(hwnd, msg == WM_CANCELMODE);
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            cancel_press(hwnd, true);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_RBUTTONDOWN => {
            cancel_press(hwnd, true);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            cancel_press(hwnd, true);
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
            cancel_press(hwnd, true);
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
            if !raw.is_null() {
                if let Ok(mut ui) = (*raw).lock() {
                    ui.position = None;
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Arc::from_raw(raw));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Everything the frame needs; copied out of the shared state so painting
/// never holds the mutex across GDI work.
#[derive(Clone, Copy)]
struct Frame {
    chinese: bool,
    full_shape: bool,
    full_width_punct: bool,
    emoji: bool,
    scale: f32,
    dark: bool,
    hover: Option<Cell>,
    pressed: Option<Cell>,
}

unsafe fn round_fill(hdc: HDC, rc: RECT, radius: i32, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = RoundRect(
        hdc,
        rc.left,
        rc.top,
        rc.right,
        rc.bottom,
        radius.max(1),
        radius.max(1),
    );
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn round_outline(hdc: HDC, rc: RECT, radius: i32, color: u32) {
    let pen = CreatePen(PS_SOLID, 1, COLORREF(color));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let _ = RoundRect(
        hdc,
        rc.left,
        rc.top,
        rc.right,
        rc.bottom,
        radius.max(1),
        radius.max(1),
    );
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

/// One complete frame: a jade-washed mode cell, a hover/press pill per cell
/// and the same grip the Microsoft bar shows. Geometry comes only from
/// `cell_rect`, so drawing, hit testing and tooltips cannot drift apart.
unsafe fn paint_frame(hdc: HDC, frame: &Frame) {
    let p = ui_theme::palette_for(frame.dark);
    let scale = frame.scale;
    let width = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(frame.emoji), scale);
    let height = scaled(HEIGHT, scale);
    let surface = p.surface.colorref();
    let brush = CreateSolidBrush(COLORREF(surface));
    FillRect(
        hdc,
        &RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        brush,
    );
    let _ = DeleteObject(HGDIOBJ(brush.0));

    let grip = CreateSolidBrush(COLORREF(p.border_strong.colorref()));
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

    let inset = scaled(2, scale);
    let pill_top = scaled(3, scale);
    let pill_bottom = height - scaled(3, scale);
    for (index, cell) in cells(frame.emoji).iter().enumerate() {
        let rc = cell_rect(index, scale);
        let active = matches!(cell, Cell::Mode) && frame.chinese;
        let pressed = frame.pressed == Some(*cell);
        if active || pressed || frame.hover == Some(*cell) {
            let color = if active || pressed {
                p.accent_soft
            } else {
                p.surface_alt
            };
            round_fill(
                hdc,
                RECT {
                    left: rc.left + inset,
                    top: pill_top,
                    right: (rc.right - inset).max(rc.left + inset + 1),
                    bottom: pill_bottom,
                },
                scaled(CORNER, scale),
                color.colorref(),
            );
        }
    }

    let _ = SetBkMode(hdc, TRANSPARENT);
    let font_height = -scaled(18, scale);
    let text_font = CreateFontW(
        font_height,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Microsoft YaHei UI"),
    );
    let symbol_font = CreateFontW(
        font_height,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI Symbol"),
    );
    let mode = if frame.chinese { "中" } else { "英" };
    let punct = if frame.full_width_punct { "°," } else { ".," };
    // Half width shows a moon, full width a filled circle.
    let shape = if frame.full_shape {
        "\u{25CF}"
    } else {
        "\u{263D}"
    };
    let old_font = SelectObject(hdc, HGDIOBJ(text_font.0));
    for (index, cell) in cells(frame.emoji).iter().enumerate() {
        let (text, font) = match cell {
            Cell::Mode => (mode, text_font),
            Cell::Shape => (shape, symbol_font),
            Cell::Punct => (punct, text_font),
            Cell::Emoji => ("\u{263A}", symbol_font),
            Cell::RootChart => ("根", text_font),
        };
        SelectObject(hdc, HGDIOBJ(font.0));
        let color = match cell {
            Cell::Mode if frame.chinese => p.accent_text,
            _ => p.text,
        };
        SetTextColor(hdc, COLORREF(color.colorref()));
        let mut rc = cell_rect(index, scale);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
    SelectObject(hdc, old_font);
    let _ = DeleteObject(HGDIOBJ(text_font.0));
    let _ = DeleteObject(HGDIOBJ(symbol_font.0));
    round_outline(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        scaled(CORNER, scale),
        p.border.colorref(),
    );
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<StatusUi>;
    let frame = if raw.is_null() {
        None
    } else {
        (*raw).lock().ok().map(|ui| Frame {
            chinese: ui.chinese,
            full_shape: ui.full_shape,
            full_width_punct: ui.full_width_punct,
            emoji: ui.emoji,
            scale: ui.scale,
            dark: ui.dark,
            hover: ui.hover,
            pressed: ui
                .press
                .as_ref()
                .filter(|press| !press.dragging)
                .and_then(|press| press.cell),
        })
    };
    let empty = ps.rcPaint.right <= ps.rcPaint.left || ps.rcPaint.bottom <= ps.rcPaint.top;
    if let Some(frame) = frame {
        if !empty && rc.right > 0 && rc.bottom > 0 {
            let mem = CreateCompatibleDC(Some(hdc));
            let mut buffered = false;
            if !mem.is_invalid() {
                let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
                if !bmp.is_invalid() {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    paint_frame(mem, &frame);
                    let _ = BitBlt(
                        hdc,
                        ps.rcPaint.left,
                        ps.rcPaint.top,
                        ps.rcPaint.right - ps.rcPaint.left,
                        ps.rcPaint.bottom - ps.rcPaint.top,
                        Some(mem),
                        ps.rcPaint.left,
                        ps.rcPaint.top,
                        SRCCOPY,
                    );
                    SelectObject(mem, old);
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    buffered = true;
                }
                let _ = DeleteDC(mem);
            }
            if !buffered {
                paint_frame(hdc, &frame);
            }
        }
    }
    let _ = EndPaint(hwnd, &ps);
}

/// Rounded window region so the bar has no square grey corners on any
/// backdrop; the frame outline follows the same radius.
unsafe fn round_region(hwnd: HWND, width: i32, height: i32, radius: i32) {
    let region = CreateRoundRectRgn(
        0,
        0,
        width + 1,
        height + 1,
        radius.max(1) * 2,
        radius.max(1) * 2,
    );
    if !region.is_invalid() {
        let _ = SetWindowRgn(hwnd, Some(region), true);
    }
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
    tooltip: isize,
    ui: Arc<Mutex<StatusUi>>,
}

impl StatusWindow {
    pub fn new() -> Self {
        StatusWindow {
            hwnd: 0,
            tooltip: 0,
            ui: Arc::new(Mutex::new(StatusUi {
                chinese: true,
                full_shape: false,
                full_width_punct: true,
                emoji: true,
                scale: 1.0,
                dark: false,
                visible: false,
                hover: None,
                on_click: None,
                on_display: None,
                shift_check: None,
                press: None,
                position: None,
            })),
        }
    }

    pub fn watch_shift_release(&self, check: Arc<dyn Fn() -> bool>) {
        if self.hwnd == 0 {
            return;
        }
        self.ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shift_check = Some(check);
        unsafe {
            SetTimer(
                Some(HWND(self.hwnd as *mut c_void)),
                SHIFT_RELEASE_TIMER,
                16,
                None,
            );
        }
    }

    pub fn set_display_handler(&self, handler: Arc<dyn Fn()>) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).on_display = Some(handler);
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
        unsafe {
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            if InitCommonControlsEx(&controls).as_bool() {
                if let Ok(tooltip) = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    TOOLTIPS_CLASSW,
                    None,
                    WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_BALLOON | TTS_NOPREFIX),
                    0,
                    0,
                    0,
                    0,
                    Some(hwnd),
                    None,
                    Some(HINSTANCE(hinstance.0)),
                    None,
                ) {
                    self.tooltip = tooltip.0 as isize;
                }
            }
        }
        Some(hwnd)
    }

    fn update_tooltips(&self) {
        if self.tooltip == 0 {
            return;
        }
        // Release the mutex before sending messages: TTF_SUBCLASS hooks the
        // status window, whose procedure may in turn access the same state.
        let (chinese, full_shape, punct, emoji, scale) = {
            let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            (
                ui.chinese,
                ui.full_shape,
                ui.full_width_punct,
                ui.emoji,
                ui.scale,
            )
        };
        let tooltip = HWND(self.tooltip as *mut c_void);
        unsafe {
            SendMessageW(tooltip, TTM_POP, None, None);
            // Remove all possible old regions, including the optional emoji.
            for index in 0..cells(true).len() {
                let tool = TTTOOLINFOW {
                    cbSize: TOOL_INFO_SIZE,
                    hwnd: HWND(self.hwnd as *mut c_void),
                    uId: index + 1,
                    ..Default::default()
                };
                SendMessageW(
                    tooltip,
                    TTM_DELTOOLW,
                    None,
                    Some(LPARAM(&tool as *const _ as isize)),
                );
            }
            for (index, cell) in cells(emoji).iter().enumerate() {
                let tool = TTTOOLINFOW {
                    cbSize: TOOL_INFO_SIZE,
                    uFlags: TTF_SUBCLASS,
                    hwnd: HWND(self.hwnd as *mut c_void),
                    uId: index + 1,
                    rect: cell_rect(index, scale),
                    // w! strings have static lifetime. The control retains this
                    // pointer; never point it at a temporary UTF-16 buffer.
                    lpszText: PWSTR(tooltip_text(*cell, chinese, full_shape, punct).0.cast_mut()),
                    ..Default::default()
                };
                SendMessageW(
                    tooltip,
                    TTM_ADDTOOLW,
                    None,
                    Some(LPARAM(&tool as *const _ as isize)),
                );
            }
        }
    }

    /// Show/refresh without resetting a user move. `emoji` adds the emoji button.
    pub fn show(&mut self, chinese: bool, full_shape: bool, full_width_punct: bool, emoji: bool) {
        let Some(hwnd) = self.ensure() else {
            return;
        };
        let scale = match unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } {
            0 => screen_scale(),
            dpi => dpi as f32 / 96.0,
        };
        let layout_changed = {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            let changed = ui.emoji != emoji || ui.scale != scale;
            ui.chinese = chinese;
            ui.full_shape = full_shape;
            ui.full_width_punct = full_width_punct;
            ui.emoji = emoji;
            ui.scale = scale;
            // The appearance is resolved on focus changes, not here.
            ui.dark = ui_theme::is_dark();
            ui.visible = true;
            changed
        };
        if layout_changed {
            unsafe {
                cancel_press(hwnd, true);
            }
            self.ui.lock().unwrap_or_else(|e| e.into_inner()).hover = None;
        }
        self.update_tooltips();
        let width = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(emoji), scale);
        let height = scaled(HEIGHT, scale);
        let position = self.ui.lock().unwrap_or_else(|e| e.into_inner()).position;
        let Some(work) = work_area(position) else {
            return;
        };
        let width = width.min((work.right - work.left).max(1));
        let height = height.min((work.bottom - work.top).max(1));
        let margin = scaled(MARGIN, scale);
        let point = clamp_position(
            position.unwrap_or(POINT {
                x: work.right - width - margin,
                y: work.bottom - height - margin,
            }),
            width,
            height,
            work,
        );
        unsafe {
            if SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                point.x,
                point.y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .is_ok()
                && position.is_some()
            {
                self.ui.lock().unwrap_or_else(|e| e.into_inner()).position = Some(point);
            }
            round_region(hwnd, width, height, scaled(CORNER, scale));
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub fn hide(&mut self) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).hover = None;
        if self.hwnd != 0 {
            unsafe {
                cancel_press(HWND(self.hwnd as *mut c_void), true);
            }
        }
        if self.tooltip != 0 {
            unsafe {
                SendMessageW(HWND(self.tooltip as *mut c_void), TTM_POP, None, None);
            }
        }
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.visible = false;
        }
        if self.hwnd != 0 {
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut c_void), SW_HIDE);
            }
        }
    }

    /// Whether the bar is currently shown; the fullscreen guard uses it to
    /// avoid redundant window calls.
    pub fn is_visible(&self) -> bool {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).visible
    }

    pub fn destroy(&mut self) {
        self.hide();
        // Destroy the subclassing tooltip before its owner and user data.
        if self.tooltip != 0 {
            let tooltip = HWND(self.tooltip as *mut c_void);
            self.tooltip = 0;
            unsafe {
                let _ = DestroyWindow(tooltip);
            }
        }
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

    fn pos(x: i32, y: i32) -> LPARAM {
        LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize)
    }

    #[test]
    fn threshold_is_sticky_and_signed_coordinates_clamp_to_work_area() {
        let mut press = Press {
            screen: POINT { x: -100, y: -200 },
            origin: POINT { x: -120, y: -210 },
            threshold: (4, 6),
            cell: Some(Cell::Mode),
            dragging: false,
        };
        assert!(press.advance(POINT { x: -96, y: -194 }).is_none());
        assert_eq!(press.advance(POINT { x: -95, y: -200 }).unwrap().x, -115);
        assert!(
            press.advance(press.screen).is_some(),
            "returning cannot click"
        );
        let work = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 840,
        };
        for (input, expected) in [
            ((-2000, -300), (-1920, -200)),
            ((20, 900), (-182, 806)),
            ((-1000, 100), (-1000, 100)),
        ] {
            let result = clamp_position(
                POINT {
                    x: input.0,
                    y: input.1,
                },
                182,
                34,
                work,
            );
            assert_eq!((result.x, result.y), expected);
        }
        let tiny = clamp_position(
            POINT { x: 100, y: 100 },
            182,
            34,
            RECT {
                left: 0,
                top: 0,
                right: 50,
                bottom: 20,
            },
        );
        assert_eq!((tiny.x, tiny.y), (0, 0));
        let signed = mouse_point(pos(-50, -100));
        assert_eq!((signed.x, signed.y), (-50, -100));
        assert_eq!(hit_cell(POINT { x: 20, y: -1 }, 1.0, true), None);
        assert_eq!(hit_cell(POINT { x: 20, y: HEIGHT }, 1.0, true), None);
    }

    #[test]
    fn native_drag_preserves_position_focus_and_cancels_without_clicks() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GWL_EXSTYLE};

        let mut window = StatusWindow::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let result = calls.clone();
        let state = Arc::downgrade(&window.ui);
        window.set_handler(Arc::new(move |item| {
            assert!(state.upgrade().unwrap().try_lock().is_ok());
            assert_eq!(unsafe { GetCapture() }, HWND::default());
            result.lock().unwrap().push(item);
        }));
        let focus = unsafe { GetFocus() };
        let foreground = unsafe { GetForegroundWindow() };
        window.show(true, false, true, true);
        let hwnd = HWND(window.hwnd as *mut c_void);
        let mut rect = RECT::default();
        unsafe {
            assert_ne!(
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize,
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0,
                MA_NOACTIVATE as isize
            );
            // A real down/up click still dispatches exactly once; stray up cannot.
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            assert!(calls.lock().unwrap().is_empty());
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            assert_eq!(GetCapture(), hwnd);
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            assert_eq!(*calls.lock().unwrap(), [StatusItem::Mode]);
            calls.lock().unwrap().clear();

            // Move left/up from the default bottom-right, beyond both thresholds.
            GetWindowRect(hwnd, &mut rect).unwrap();
            let dx = -(GetSystemMetrics(SM_CXDRAG).max(1) + 30);
            let dy = -(GetSystemMetrics(SM_CYDRAG).max(1) + 30);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                Some(WPARAM(1)),
                Some(pos(20 + dx, 10 + dy)),
            );
            let saved = window.ui.lock().unwrap().position.unwrap();
            assert_eq!((saved.x, saved.y), (rect.left + dx, rect.top + dy));
            // Window moved beneath the mouse; release uses the new client origin.
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            assert!(calls.lock().unwrap().is_empty());
            assert_eq!(GetCapture(), HWND::default());
            for emoji in [true, false, true] {
                window.hide();
                window.show(false, true, false, emoji);
                GetWindowRect(hwnd, &mut rect).unwrap();
                assert_eq!((rect.left, rect.top), (saved.x, saved.y));
            }

            // No move message: release alone must still disqualify a drag.
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20 + dx, 10 + dy)));
            assert!(calls.lock().unwrap().is_empty());

            // Lost capture belongs to the other window and must not be released.
            let mut other = StatusWindow::new();
            let other_hwnd = other.ensure().unwrap();
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            SetCapture(other_hwnd);
            assert!(window.ui.lock().unwrap().press.is_none());
            assert_eq!(GetCapture(), other_hwnd);
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            assert_eq!(GetCapture(), other_hwnd);
            cancel_press(other_hwnd, true);

            for cancel in [WM_CANCELMODE, WM_RBUTTONDOWN] {
                SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
                SendMessageW(hwnd, cancel, None, None);
                assert_eq!(GetCapture(), HWND::default());
                assert!(window.ui.lock().unwrap().press.is_none());
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            }
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            window.hide();
            assert!(window.ui.lock().unwrap().press.is_none());
            assert_eq!(GetCapture(), HWND::default());
            window.show(true, false, true, true);
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos(20, 10)));
            assert!(calls.lock().unwrap().is_empty());
            SendMessageW(hwnd, WM_RBUTTONUP, None, None);
            assert_eq!(*calls.lock().unwrap(), [StatusItem::Settings]);

            // Drag outside every edge of the current monitor work area.
            for (x, y) in [(-30000, -30000), (30000, 30000)] {
                SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(2, 2)));
                let mut screen = mouse_point(pos(x, y));
                assert!(ClientToScreen(hwnd, &mut screen).as_bool());
                let work = work_area(Some(screen)).unwrap();
                SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(pos(x, y)));
                GetWindowRect(hwnd, &mut rect).unwrap();
                assert!(rect.left >= work.left && rect.right <= work.right);
                assert!(rect.top >= work.top && rect.bottom <= work.bottom);
                SendMessageW(hwnd, WM_CANCELMODE, None, None);
            }
            assert_eq!(GetFocus(), focus);
            assert_eq!(GetForegroundWindow(), foreground);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos(20, 10)));
            window.destroy();
            assert_eq!(GetCapture(), HWND::default());
            assert!(window.ui.lock().unwrap().press.is_none());
            assert!(window.ui.lock().unwrap().position.is_none());
        }
    }

    #[test]
    fn clicks_map_to_cells() {
        assert_eq!(cell_at(5, 1.0, true), None);
        assert_eq!(cell_at(12, 1.0, true), Some(Cell::Mode));
        assert_eq!(cell_at(45, 1.0, true), Some(Cell::Mode));
        assert_eq!(cell_at(46, 1.0, true), Some(Cell::Shape));
        assert_eq!(cell_at(80, 1.0, true), Some(Cell::Punct));
        assert_eq!(cell_at(114, 1.0, true), Some(Cell::Emoji));
        // The new shortcut follows, rather than replacing, existing buttons.
        assert_eq!(cell_at(148, 1.0, true), Some(Cell::RootChart));
        assert_eq!(cell_at(182, 1.0, true), None);
        // Without emoji, the root chart follows punctuation directly.
        assert_eq!(cell_at(80, 1.0, false), Some(Cell::Punct));
        assert_eq!(cell_at(114, 1.0, false), Some(Cell::RootChart));
        assert_eq!(cell_at(148, 1.0, false), None);
        // 150% DPI: grip 18, cells 51 wide.
        assert_eq!(cell_at(70, 1.5, true), Some(Cell::Shape));
    }

    #[test]
    fn drawing_hit_testing_and_tooltips_share_scaled_boundaries() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for emoji in [false, true] {
                assert_eq!(cell_count(emoji), if emoji { 5 } else { 4 });
                assert_eq!(cell_at(-1, scale, emoji), None);
                assert_eq!(cell_at(scaled(GRIP_WIDTH, scale) - 1, scale, emoji), None);
                for (index, cell) in cells(emoji).iter().enumerate() {
                    let rect = cell_rect(index, scale);
                    assert_eq!(rect.top, 0);
                    assert_eq!(rect.bottom, scaled(HEIGHT, scale));
                    for x in rect.left..rect.right {
                        assert_eq!(cell_at(x, scale, emoji), Some(*cell));
                    }
                    if index > 0 {
                        assert_eq!(cell_rect(index - 1, scale).right, rect.left);
                    }
                }
                let end = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(emoji), scale);
                assert_eq!(cell_rect(cells(emoji).len() - 1, scale).right, end);
                assert_eq!(cell_at(end, scale, emoji), None);
            }
        }
    }

    #[test]
    fn mode_cell_and_hover_use_the_jade_palette() {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, GetPixel, CLR_INVALID,
        };
        unsafe fn pixel(frame: &Frame, x: i32, y: i32) -> u32 {
            let (width, height) = (
                scaled(
                    GRIP_WIDTH + CELL_WIDTH * cell_count(frame.emoji),
                    frame.scale,
                ),
                scaled(HEIGHT, frame.scale),
            );
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            assert!(!mem.is_invalid());
            let bmp = CreateCompatibleBitmap(screen, width, height);
            assert!(!bmp.is_invalid());
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            paint_frame(mem, frame);
            let color = GetPixel(mem, x, y).0;
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            assert_ne!(color, CLR_INVALID);
            color
        }
        let base = Frame {
            chinese: true,
            full_shape: false,
            full_width_punct: true,
            emoji: true,
            scale: 1.0,
            dark: false,
            hover: None,
            pressed: None,
        };
        let p = ui_theme::palette_for(false);
        // Left part of the mode pill, above the glyph.
        assert_eq!(unsafe { pixel(&base, 16, 6) }, p.accent_soft.colorref());
        // English mode has no jade wash.
        let english = Frame {
            chinese: false,
            ..base
        };
        assert_eq!(unsafe { pixel(&english, 16, 6) }, p.surface.colorref());
        // Hover paints only the cell under the pointer.
        let hover = Frame {
            hover: Some(Cell::Shape),
            ..base
        };
        assert_eq!(unsafe { pixel(&hover, 50, 6) }, p.surface_alt.colorref());
        assert_eq!(unsafe { pixel(&hover, 16, 6) }, p.accent_soft.colorref());
        // Pressed cells keep the jade wash, and dark mode uses its own tokens.
        let pressed = Frame {
            pressed: Some(Cell::Punct),
            ..base
        };
        assert_eq!(unsafe { pixel(&pressed, 84, 6) }, p.accent_soft.colorref());
        let dark = Frame { dark: true, ..base };
        assert_eq!(
            unsafe { pixel(&dark, 16, 6) },
            ui_theme::palette_for(true).accent_soft.colorref()
        );
    }

    #[test]
    fn chinese_tips_describe_each_action_and_current_mode() {
        unsafe {
            for chinese in [false, true] {
                for shape in [false, true] {
                    for punct in [false, true] {
                        for cell in cells(true) {
                            let text = tooltip_text(*cell, chinese, shape, punct)
                                .to_string()
                                .unwrap();
                            assert!(text.contains("右键打开菜单"));
                            let expected = match cell {
                                Cell::Mode if chinese => "当前中文，点击切换到英文",
                                Cell::Mode => "当前英文，点击切换到中文",
                                Cell::Shape if shape => "当前全角，点击切换到半角",
                                Cell::Shape => "当前半角，点击切换到全角",
                                Cell::Punct if punct => "当前中文标点，点击切换到英文标点",
                                Cell::Punct => "当前英文标点，点击切换到中文标点",
                                Cell::Emoji => "打开表情面板",
                                Cell::RootChart => "打开五笔字型字根表",
                            };
                            assert!(text.contains(expected), "{text}");
                        }
                    }
                }
            }
        }
        assert_eq!(Cell::RootChart.status_item(), None);
    }

    #[test]
    fn root_chart_is_next_to_the_loaded_module() {
        // In unit tests this code lives in the test executable, not an installed DLL.
        // Only resolve the path: never launch a viewer or require the image to exist.
        let module = std::env::current_exe().unwrap();
        assert_eq!(
            root_chart_path().unwrap(),
            module.with_file_name("wubi-roots.jpg")
        );
    }

    #[test]
    fn native_tools_preserve_callbacks_and_are_destroyed_with_the_bar() {
        use windows::Win32::UI::Controls::{TTM_GETTOOLCOUNT, TTM_GETTOOLINFOW};
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GWL_STYLE};

        // Hidden windows only: never install the IME or launch the user's image.
        let mut window = StatusWindow::new();
        let clicks = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&clicks);
        window.set_handler(Arc::new(move |item| captured.lock().unwrap().push(item)));
        let hwnd = window.ensure().expect("create status window");
        assert_ne!(window.tooltip, 0, "create native tooltip");
        assert_eq!(Arc::strong_count(&window.ui), 2);
        let tooltip = HWND(window.tooltip as *mut c_void);
        unsafe {
            for handle in [hwnd, tooltip] {
                assert_ne!(
                    GetWindowLongPtrW(handle, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize,
                    0
                );
            }
            // Only the status bar has our custom WM_MOUSEACTIVATE handler.
            // The native tooltip uses WS_EX_NOACTIVATE, not that handler.
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0,
                MA_NOACTIVATE as isize
            );
            assert_ne!(
                GetWindowLongPtrW(tooltip, GWL_STYLE) & TTS_BALLOON as isize,
                0
            );
            for emoji in [true, false, true] {
                {
                    let mut ui = window.ui.lock().unwrap();
                    ui.emoji = emoji;
                    ui.scale = 1.25;
                    ui.chinese = emoji;
                    ui.full_shape = !emoji;
                    ui.full_width_punct = emoji;
                }
                window.update_tooltips();
                assert_eq!(
                    SendMessageW(tooltip, TTM_GETTOOLCOUNT, None, None).0,
                    cell_count(emoji) as isize
                );
                clicks.lock().unwrap().clear();
                let mut expected_clicks = Vec::new();
                for (index, cell) in cells(emoji).iter().enumerate() {
                    let mut text = [0u16; 256];
                    let mut tool = TTTOOLINFOW {
                        cbSize: TOOL_INFO_SIZE,
                        hwnd,
                        uId: index + 1,
                        lpszText: PWSTR(text.as_mut_ptr()),
                        ..Default::default()
                    };
                    assert_ne!(
                        SendMessageW(
                            tooltip,
                            TTM_GETTOOLINFOW,
                            None,
                            Some(LPARAM(&mut tool as *mut _ as isize))
                        )
                        .0,
                        0
                    );
                    let rect = cell_rect(index, 1.25);
                    assert_eq!(
                        (
                            tool.rect.left,
                            tool.rect.top,
                            tool.rect.right,
                            tool.rect.bottom
                        ),
                        (rect.left, rect.top, rect.right, rect.bottom)
                    );
                    assert_eq!(
                        tool.lpszText.to_string().unwrap(),
                        tooltip_text(*cell, emoji, !emoji, emoji)
                            .to_string()
                            .unwrap()
                    );
                    assert_eq!(tool.uFlags & TTF_SUBCLASS, TTF_SUBCLASS);
                    // Do not click RootChart: that would open the external viewer.
                    if let Some(item) = cell.status_item() {
                        SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(LPARAM(rect.left as isize)));
                        SendMessageW(hwnd, WM_LBUTTONUP, None, Some(LPARAM(rect.left as isize)));
                        expected_clicks.push(item);
                    }
                }
                // Grip and the right boundary remain inert; right click still opens settings.
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(LPARAM(0)));
                let end = cell_rect(cells(emoji).len() - 1, 1.25).right;
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(LPARAM(end as isize)));
                SendMessageW(hwnd, WM_RBUTTONUP, None, None);
                expected_clicks.push(StatusItem::Settings);
                assert_eq!(*clicks.lock().unwrap(), expected_clicks);
            }
        }
        window.hide();
        window.destroy();
        assert_eq!(window.hwnd, 0);
        assert_eq!(window.tooltip, 0);
        assert_eq!(Arc::strong_count(&window.ui), 1);
        window.ensure().expect("recreate after destruction");
        assert_ne!(window.tooltip, 0);
        window.destroy();
        window.destroy(); // Idempotent, including Drop.
        assert_eq!(Arc::strong_count(&window.ui), 1);
    }
}
