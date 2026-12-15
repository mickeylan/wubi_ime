//! Status bar fixed at the bottom-right corner of the primary work area,
//! modelled on the Microsoft IME bar: grip, Chinese/English mode, half/full
//! width shape, punctuation mode, optional emoji and a root chart shortcut.
//! Mode cells toggle, emoji opens the emoji panel, and the root chart opens in
//! the system's associated image viewer. Chinese balloon tips explain each
//! cell; the status window and tips never take focus.

use crate::trace::trace;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetDeviceCaps, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FW_NORMAL, HGDIOBJ, LOGPIXELSY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_DELTOOLW, TTM_POP, TTS_ALWAYSTIP, TTS_BALLOON, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW,
    RegisterClassExW, SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_STYLE, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaStatusWindow");
// Installed alongside the DLL, independent of the host executable or working directory.
const ROOT_CHART_FILE: &str = "wubi-roots.jpg";
// TTTOOLINFOW_V1_SIZE: hosts need not opt into Common Controls v6. The
// full modern struct (including lpReserved) is rejected by legacy controls.
// No lParam/reserved fields are used, so the original prefix suffices.
const TOOL_INFO_SIZE: u32 = std::mem::offset_of!(TTTOOLINFOW, lParam) as u32;
/// Layout at 96 DPI; scaled by the screen DPI.
const GRIP_WIDTH: i32 = 12;
const CELL_WIDTH: i32 = 34;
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
        Cell::Mode if chinese => w!("中英文切换：当前中文，点击切换到英文；右键打开设置"),
        Cell::Mode => w!("中英文切换：当前英文，点击切换到中文；右键打开设置"),
        Cell::Shape if full_shape => w!("全半角切换：当前全角，点击切换到半角；右键打开设置"),
        Cell::Shape => w!("全半角切换：当前半角，点击切换到全角；右键打开设置"),
        Cell::Punct if full_width_punct => {
            w!("标点切换：当前中文标点，点击切换到英文标点；右键打开设置")
        }
        Cell::Punct => w!("标点切换：当前英文标点，点击切换到中文标点；右键打开设置"),
        Cell::Emoji => w!("打开表情面板；右键打开设置"),
        Cell::RootChart => w!("打开五笔字型字根表；右键打开设置"),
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
                if let Some(cell) = cell_at(x, scale, emoji) {
                    if cell == Cell::RootChart {
                        open_root_chart(hwnd);
                    } else if let (Some(item), Some(handler)) = (cell.status_item(), handler) {
                        handler(item);
                    }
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
        (*raw).lock().ok().map(|ui| {
            (
                ui.chinese,
                ui.full_shape,
                ui.full_width_punct,
                ui.emoji,
                ui.scale,
            )
        })
    };
    if let Some((chinese, full_shape, full_width_punct, emoji, scale)) = state {
        let width = scaled(GRIP_WIDTH + CELL_WIDTH * cell_count(emoji), scale);
        let height = scaled(HEIGHT, scale);
        let bg = CreateSolidBrush(COLORREF(0x00D3_CEC9));
        FillRect(
            hdc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            bg,
        );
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
        let mode = if chinese { "中" } else { "英" };
        let punct = if full_width_punct { "°," } else { ".," };
        // Half width shows a moon, full width a filled circle.
        let shape = if full_shape { "\u{25CF}" } else { "\u{263D}" };
        let old_font = SelectObject(hdc, HGDIOBJ(text_font.0));
        for (index, cell) in cells(emoji).iter().enumerate() {
            let (text, font) = match cell {
                Cell::Mode => (mode, text_font),
                Cell::Shape => (shape, symbol_font),
                Cell::Punct => (punct, text_font),
                Cell::Emoji => ("\u{263A}", symbol_font),
                Cell::RootChart => ("根", text_font),
            };
            SelectObject(hdc, HGDIOBJ(font.0));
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
        self.update_tooltips();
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
        if self.tooltip != 0 {
            unsafe {
                SendMessageW(HWND(self.tooltip as *mut c_void), TTM_POP, None, None);
            }
        }
        if self.hwnd != 0 {
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut c_void), SW_HIDE);
            }
        }
    }

    pub fn destroy(&mut self) {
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
    fn chinese_tips_describe_each_action_and_current_mode() {
        unsafe {
            for chinese in [false, true] {
                for shape in [false, true] {
                    for punct in [false, true] {
                        for cell in cells(true) {
                            let text = tooltip_text(*cell, chinese, shape, punct)
                                .to_string()
                                .unwrap();
                            assert!(text.contains("右键打开设置"));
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
