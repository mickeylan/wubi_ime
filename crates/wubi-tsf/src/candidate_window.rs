//! Non-activating Win32 candidate popup. Painting and hit testing share one
//! measured layout; callbacks run on the TSF thread, outside the UI lock.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, InvalidateRect, MonitorFromRect,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, DEFAULT_GUI_FONT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    LoadCursorW, RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaCandidateWindow");
const GAP: i32 = 2;
const BORDER: i32 = 1;
/// Bound work done in the UI; remaining candidates remain reachable by paging.
pub const EXPANDED_LIMIT: usize = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateAction {
    Select(usize),
    Page(i32),
    Emoji,
    ToggleExpanded,
}

// TSF COM state is apartment-bound, just like the status-window handler.
type Handler = Arc<dyn Fn(u64, CandidateAction)>;

#[derive(Default)]
struct Layout {
    width: i32,
    height: i32,
    header: RECT,
    items: Vec<RECT>,
    buttons: Vec<(RECT, CandidateAction)>,
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}

fn contains(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

impl Layout {
    fn hit(&self, x: i32, y: i32) -> Option<CandidateAction> {
        self.buttons.iter().find(|(rc, _)| contains(rc, x, y)).map(|(_, a)| *a)
            .or_else(|| self.items.iter().position(|rc| contains(rc, x, y)).map(CandidateAction::Select))
    }
}

/// Geometry uses measured pixel widths, not character counts. Collapsed mode
/// keeps every keyboard-page candidate on one row; long text is ellipsized.
fn layout(code_width: i32, widths: &[i32], row: i32, max_width: i32, max_height: i32, expanded: bool) -> Layout {
    let row = row.min((max_height - 2).max(1));
    // Only compress controls on exceptionally narrow work areas; reserve
    // positive hit widths for the header and every collapsed-page candidate.
    let slots = 4 + if expanded { 1 } else { widths.len() as i32 + 1 };
    let button = row.min(((max_width - 2) / slots).max(1));
    let controls = button * 4;
    let natural = code_width + widths.iter().sum::<i32>() + controls + 2;
    let width = if expanded { natural.clamp(420, 1000) } else { natural.max(180) }
        .min(max_width).max(2);
    let content_right = width - BORDER;
    let button_left = content_right - controls;
    let header_width = code_width.min(if expanded || natural <= width {
        (button_left - 1).max(0)
    } else {
        (button_left / 3).max(0)
    });
    let mut out = Layout {
        width,
        height: row + 2,
        header: rect(1, 1, 1 + header_width, 1 + row),
        ..Layout::default()
    };
    for (i, action) in [CandidateAction::Page(-1), CandidateAction::Page(1), CandidateAction::Emoji, CandidateAction::ToggleExpanded].into_iter().enumerate() {
        let x = button_left + i as i32 * button;
        out.buttons.push((rect(x, 1, x + button, row + 1), action));
    }
    let mut x = if expanded { 1 } else { 1 + header_width };
    let mut y = if expanded { row + 1 } else { 1 };
    let right = if expanded { content_right } else { button_left };
    let rows = ((max_height - 2) / row).clamp(1, 7);
    for (i, desired) in widths.iter().enumerate() {
        let width = if expanded {
            (*desired).min(right - 1)
        } else if natural <= out.width {
            *desired
        } else {
            (*desired).min((right - x) / (widths.len() - i) as i32)
        };
        if expanded && x > 1 && x + width > right {
            x = 1;
            y += row;
        }
        if y + row + BORDER > (rows * row + 2).min(max_height) { break; }
        out.items.push(rect(x, y, x + width, y + row));
        x += width;
        out.height = out.height.max(y + row + 1);
    }
    out
}

struct CandUi {
    code: String,
    items: Vec<String>,
    group_starts: Vec<bool>,
    selected: usize,
    expanded: bool,
    visible: bool,
    generation: u64,
    hover: Option<CandidateAction>,
    pressed: Option<(u64, CandidateAction)>,
    wheel: i32,
    layout: Layout,
    handler: Option<Handler>,
}

impl Default for CandUi {
    fn default() -> Self {
        Self {
            code: String::new(), items: Vec::new(), group_starts: Vec::new(), selected: 0, expanded: false,
            visible: false, generation: 0, hover: None, pressed: None,
            wheel: 0, layout: Layout::default(), handler: None,
        }
    }
}

impl CandUi {
    fn invalidate_actions(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.hover = None;
        self.pressed = None;
    }

    fn wheel_pages(&mut self, delta: i32) -> i32 {
        self.wheel += delta;
        let pages = -self.wheel / 120;
        self.wheel %= 120;
        pages
    }
}

static CLASS_ONCE: OnceLock<bool> = OnceLock::new();

fn ensure_class() -> bool {
    *CLASS_ONCE.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(cand_wnd_proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

unsafe extern "system" fn cand_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => { paint(hwnd); LRESULT(0) }
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEWHEEL => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
            if raw.is_null() { return LRESULT(0); }
            // Never call the engine with this mutex held: it refreshes us.
            let callback = {
                let Ok(mut ui) = (*raw).lock() else { return LRESULT(0); };
                if !ui.visible { return LRESULT(0); }
                let x = lparam.0 as u16 as i16 as i32;
                let y = (lparam.0 >> 16) as u16 as i16 as i32;
                let hit = ui.layout.hit(x, y);
                let action = match msg {
                    WM_MOUSEMOVE => {
                        ui.hover = hit;
                        let mut tracking = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tracking);
                        None
                    }
                    WM_MOUSELEAVE => { ui.hover = None; ui.pressed = None; None }
                    WM_LBUTTONDOWN => { ui.pressed = hit.map(|a| (ui.generation, a)); None }
                    WM_LBUTTONUP => {
                        let pressed = ui.pressed.take();
                        hit.filter(|a| pressed == Some((ui.generation, *a)))
                    }
                    WM_MOUSEWHEEL => {
                        let delta = (wparam.0 >> 16) as u16 as i16 as i32;
                        let pages = ui.wheel_pages(delta);
                        (pages != 0).then_some(CandidateAction::Page(pages))
                    }
                    _ => None,
                };
                action.and_then(|a| ui.handler.clone().map(|h| (h, ui.generation, a)))
            };
            let _ = InvalidateRect(Some(hwnd), None, false);
            if let Some((handler, generation, action)) = callback { handler(generation, action); }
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

unsafe fn fill(hdc: HDC, rc: &RECT, color: u32) {
    let brush: HBRUSH = CreateSolidBrush(COLORREF(color));
    FillRect(hdc, rc, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn text(hdc: HDC, value: &str, mut rc: RECT, color: u32, centered: bool) {
    SetTextColor(hdc, COLORREF(color));
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    DrawTextW(hdc, &mut wide, &mut rc, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | if centered { DT_CENTER } else { DT_LEFT });
}

// Use the same enlarged system font for layout and drawing.
unsafe fn select_candidate_font(hdc: HDC) -> (HGDIOBJ, Option<HGDIOBJ>) {
    use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, GetObjectW, LOGFONTW};
    let stock = GetStockObject(DEFAULT_GUI_FONT);
    let mut desc = LOGFONTW::default();
    let size = std::mem::size_of::<LOGFONTW>() as i32;
    if GetObjectW(stock, size, Some((&mut desc as *mut LOGFONTW).cast())) == size {
        desc.lfHeight += if desc.lfHeight < 0 { -2 } else { 2 };
        let font = CreateFontIndirectW(&desc);
        if !font.is_invalid() {
            let obj = HGDIOBJ(font.0);
            return (SelectObject(hdc, obj), Some(obj));
        }
    }
    (SelectObject(hdc, stock), None)
}

unsafe fn restore_font(hdc: HDC, (old, owned): (HGDIOBJ, Option<HGDIOBJ>)) {
    SelectObject(hdc, old);
    if let Some(font) = owned {
        let _ = DeleteObject(font);
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    fill(hdc, &rc, 0x00C8_C8C8);
    fill(hdc, &rect(1, 1, rc.right - 1, rc.bottom - 1), 0x00FF_FFFF);
    let old_font = select_candidate_font(hdc);
    let _ = SetBkMode(hdc, TRANSPARENT);
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
    if !raw.is_null() {
        if let Ok(ui) = (*raw).lock() {
            let mut header = ui.layout.header;
            header.left += 5;
            text(hdc, &ui.code, header, 0x0060_6060, false);
            for (index, rc) in ui.layout.items.iter().enumerate() {
                if index == ui.selected || ui.hover == Some(CandidateAction::Select(index)) {
                    fill(hdc, rc, 0x00FF_EBD9);
                }
                if ui.group_starts.get(index) == Some(&true) {
                    fill(hdc, &rect(rc.left, rc.top + 5, rc.left + 1, rc.bottom - 5), 0x00DD_DDDD);
                }
                // Labels originate in the engine. Splitting only affects paint;
                // selection always uses the layout's numeric offset, never text.
                let (number, word) = ui.items[index].split_once(". ").unwrap_or(("", &ui.items[index]));
                let number_width = measure(hdc, &format!("{number}. ")).cx;
                text(hdc, &format!("{number}."), rect(rc.left + 5, rc.top, (rc.left + 5 + number_width).min(rc.right), rc.bottom), 0x0080_8080, false);
                text(hdc, word, rect((rc.left + 5 + number_width).min(rc.right), rc.top, rc.right - 5, rc.bottom), 0x0000_0000, false);
            }
            for (index, (rc, action)) in ui.layout.buttons.iter().enumerate() {
                if ui.hover == Some(*action) { fill(hdc, rc, 0x00FF_EBD9); }
                let glyph = match index { 0 => "‹", 1 => "›", 2 => "☺", _ if ui.expanded => "▴", _ => "▾" };
                text(hdc, glyph, *rc, 0x0060_6060, true);
            }
        }
    }
    restore_font(hdc, old_font);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn measure(hdc: HDC, value: &str) -> SIZE {
    let wide: Vec<u16> = value.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
    size
}

/// Owned only by the TSF thread; HWND is an integer to match SharedState.
pub struct CandidateWindow {
    hwnd: isize,
    ui: Arc<Mutex<CandUi>>,
    above: bool,
}

impl CandidateWindow {
    pub fn new() -> Self {
        Self { hwnd: 0, ui: Arc::new(Mutex::new(CandUi::default())), above: false }
    }

    pub fn set_handler(&mut self, handler: Handler) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).handler = Some(handler);
    }

    pub fn is_expanded(&self) -> bool {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).expanded
    }

    pub fn toggle_expanded(&mut self) {
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.expanded = !ui.expanded;
        ui.invalidate_actions();
    }

    pub fn is_current(&self, generation: u64) -> bool {
        let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.visible && ui.generation == generation
    }

    fn ensure(&mut self) -> Option<HWND> {
        if self.hwnd != 0 { return Some(HWND(self.hwnd as *mut c_void)); }
        if !ensure_class() { return None; }
        let module = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let hwnd = unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, CLASS_NAME, w!(""), WS_POPUP,
                0, 0, 200, 32, None, None, Some(HINSTANCE(module.0)), None).ok()?
        };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(Arc::clone(&self.ui)) as isize); }
        self.hwnd = hwnd.0 as isize;
        Some(hwnd)
    }

    #[cfg(test)]
    pub fn show(&mut self, code: &str, items: &[String], selected: usize, anchor: Option<RECT>) {
        self.show_grouped(code, items, selected, anchor, Vec::new());
    }

    pub fn show_grouped(&mut self, code: &str, items: &[String], selected: usize, anchor: Option<RECT>, group_starts: Vec<bool>) {
        let Some(hwnd) = self.ensure() else { return; };
        let anchor = anchor.unwrap_or(rect(200, 180, 200, 198));
        let work = work_area(&anchor);
        let (max_width, max_height) = work.map_or((1100, 700), |rc| (rc.right - rc.left, rc.bottom - rc.top));
        let (width, height) = {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            if ui.code != code { ui.wheel = 0; }
            ui.code = code.to_string();
            ui.items = items.to_vec();
            ui.group_starts = group_starts;
            ui.selected = selected;
            ui.visible = true;
            ui.invalidate_actions();
            unsafe {
                let hdc = GetDC(Some(hwnd));
                let old = select_candidate_font(hdc);
                let row = (measure(hdc, "候选Ag").cy + 12).max(28);
                let widths: Vec<_> = items.iter().map(|s| measure(hdc, s).cx + 16).collect();
                ui.layout = layout(measure(hdc, code).cx + 16, &widths, row, max_width, max_height, ui.expanded);
                restore_font(hdc, old);
                ReleaseDC(Some(hwnd), hdc);
            }
            (ui.layout.width, ui.layout.height)
        };
        let (x, y, above) = place(anchor, width, height, work, self.above);
        self.above = above;
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub fn forget_side(&mut self) {
        self.above = false;
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.expanded = false;
        ui.invalidate_actions();
    }

    pub fn hide(&mut self) {
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.visible = false;
            ui.wheel = 0;
            ui.invalidate_actions();
        }
        if self.hwnd != 0 { unsafe { let _ = ShowWindow(HWND(self.hwnd as *mut c_void), SW_HIDE); } }
    }

    pub fn destroy(&mut self) {
        self.hide();
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut c_void);
            self.hwnd = 0;
            unsafe { let _ = DestroyWindow(hwnd); }
        }
    }
}

impl Default for CandidateWindow { fn default() -> Self { Self::new() } }
impl Drop for CandidateWindow { fn drop(&mut self) { self.destroy(); } }

fn work_area(anchor: &RECT) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromRect(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcWork)
    }
}

fn place(anchor: RECT, width: i32, height: i32, work: Option<RECT>, keep_above: bool) -> (i32, i32, bool) {
    let below = anchor.bottom + GAP;
    let Some(work) = work else { return (anchor.left, below, false); };
    let above = anchor.top - GAP - height;
    let fits_above = above >= work.top;
    let go_above = fits_above && (keep_above || below + height > work.bottom);
    let x = anchor.left.min(work.right - width).max(work.left);
    let y = (if go_above { above } else { below }).min(work.bottom - height).max(work.top);
    (x, y, go_above)
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORK: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
    fn caret(left: i32, top: i32) -> RECT { rect(left, top, left + 40, top + 20) }

    #[test]
    fn placement_preserves_side_and_clamps_every_edge() {
        assert_eq!(place(caret(100, 300), 200, 150, Some(WORK), false), (100, 322, false));
        assert_eq!(place(caret(100, 1000), 200, 150, Some(WORK), false), (100, 848, true));
        assert_eq!(place(caret(100, 900), 200, 60, Some(WORK), true), (100, 838, true));
        assert_eq!(place(caret(100, 900), 200, 60, Some(WORK), false), (100, 922, false));
        assert_eq!(place(caret(100, 50), 200, 150, Some(WORK), true), (100, 72, false));
        assert_eq!(place(caret(1850, 300), 200, 150, Some(WORK), false), (1720, 322, false));
        // New edge-avoidance contract: clamp when neither side fits.
        assert_eq!(place(caret(100, 100), 200, 150, Some(rect(0, 0, 1920, 200)), false), (100, 50, false));
        assert_eq!(place(caret(-1900, -40), 400, 100, Some(rect(-1920, -200, 0, 800)), false), (-1900, -18, false));
    }

    #[test]
    fn layout_has_one_row_fixed_buttons_and_shared_hit_rects() {
        for row in [28, 42, 56] {
            let l = layout(50, &[100; 9], row, 800, 600, false);
            assert_eq!(l.height, row + 2);
            assert_eq!(l.items.len(), 9);
            assert!(l.width <= 800);
            for (i, rc) in l.items.iter().enumerate() {
                assert!(rc.right > rc.left);
                assert_eq!(l.hit(rc.left, rc.top), Some(CandidateAction::Select(i)));
                assert!(rc.right <= l.buttons[0].0.left);
            }
            for (rc, action) in &l.buttons {
                assert_eq!(l.hit(rc.left, rc.top), Some(*action));
            }
            assert_eq!(l.buttons.last().unwrap().0.right, l.width - 1);
            assert_eq!(l.hit(-1, 5), None);
            assert_eq!(l.hit(l.width, 5), None);
        }
    }

    #[test]
    fn fitting_text_uses_full_measured_widths_instead_of_equal_columns() {
        let l = layout(70, &[300, 20], 28, 800, 600, false);
        assert_eq!(l.header.right - l.header.left, 70);
        assert_eq!(l.items[0].right - l.items[0].left, 300);
        assert_eq!(l.items[1].right - l.items[1].left, 20);
        assert_eq!(l.items[1].right, l.buttons[0].0.left);
    }

    #[test]
    fn narrow_work_areas_keep_controls_and_candidates_inside() {
        for width in [80, 120, 160, 240] {
            for row in [28, 56] {
                let l = layout(500, &[2000; 9], row, width, 150, false);
                assert!(l.width <= width);
                assert_eq!(l.items.len(), 9);
                for (i, rc) in l.items.iter().enumerate() {
                    assert!(rc.right > rc.left);
                    assert_eq!(l.hit(rc.left, rc.top), Some(CandidateAction::Select(i)));
                }
                assert!(l.buttons.iter().all(|(rc, _)| rc.left >= 1 && rc.right <= width - 1));
            }
        }
    }

    #[test]
    fn expanded_wraps_more_candidates_without_covering_controls() {
        let l = layout(100, &[120; 36], 28, 600, 200, true);
        assert!(l.items.len() > 9);
        assert!(l.height <= 200);
        assert!(l.items.iter().all(|rc| rc.top >= 29 && rc.right <= l.width - 1));
        for (i, rc) in l.items.iter().enumerate() {
            assert_eq!(l.hit(rc.left, rc.top), Some(CandidateAction::Select(i)));
        }
    }

    #[test]
    fn wheel_accumulates_partial_detents_and_invalidates_stale_clicks() {
        let mut ui = CandUi::default();
        assert_eq!(ui.wheel_pages(60), 0);
        assert_eq!(ui.wheel_pages(60), -1);
        assert_eq!(ui.wheel_pages(-240), 2);
        ui.pressed = Some((ui.generation, CandidateAction::Select(0)));
        ui.invalidate_actions();
        assert!(ui.pressed.is_none());
        let mut window = CandidateWindow::new();
        window.ui.lock().unwrap().visible = true;
        assert!(window.is_current(0));
        window.hide();
        assert!(!window.is_current(0));
        window.toggle_expanded();
        assert!(window.is_expanded());
        window.forget_side();
        assert!(!window.is_expanded());
    }

    #[test]
    fn native_clicks_preserve_nonactivation_and_dispatch_outside_lock() {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let mut window = CandidateWindow::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let result = calls.clone();
        let ui = Arc::downgrade(&window.ui);
        window.set_handler(Arc::new(move |generation, action| {
            assert!(ui.upgrade().unwrap().try_lock().is_ok());
            result.lock().unwrap().push((generation, action));
        }));
        window.show("ni", &["1. 你(wq)".into(), "2. 尼".into()], 0, Some(caret(100, 100)));
        assert_ne!(window.hwnd, 0);
        let hwnd = HWND(window.hwnd as *mut c_void);
        let (generation, rc) = { let ui = window.ui.lock().unwrap(); (ui.generation, ui.layout.items[1]) };
        let pos = LPARAM((((rc.top + 2) as u32) << 16 | (rc.left + 2) as u32) as isize);
        unsafe {
            assert_eq!(SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0, MA_NOACTIVATE as isize);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos));
        }
        assert_eq!(*calls.lock().unwrap(), [(generation, CandidateAction::Select(1))]);
        unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos)); }
        window.show("new", &["1. 新".into()], 0, None);
        unsafe { SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos)); }
        assert_eq!(calls.lock().unwrap().len(), 1);
        let buttons = window.ui.lock().unwrap().layout.buttons.clone();
        for (rc, action) in buttons {
            let pos = LPARAM((((rc.top + 2) as u32) << 16 | (rc.left + 2) as u32) as isize);
            unsafe {
                SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(pos));
                assert_eq!(window.ui.lock().unwrap().hover, Some(action));
                SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos));
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos));
                SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
            }
            assert_eq!(calls.lock().unwrap().last().unwrap().1, action);
            assert!(window.ui.lock().unwrap().hover.is_none());
        }
        let count = calls.lock().unwrap().len();
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(60 << 16)), None);
            assert_eq!(calls.lock().unwrap().len(), count);
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(WPARAM(60 << 16)), None);
        }
        assert_eq!(calls.lock().unwrap().last().unwrap().1, CandidateAction::Page(-1));
        // Page redraws preserve sub-detent remainders; new queries reset them.
        window.ui.lock().unwrap().wheel = 30;
        window.show("new", &["1. 新".into()], 0, None);
        assert_eq!(window.ui.lock().unwrap().wheel, 30);
        window.hide();
        assert_eq!(window.ui.lock().unwrap().wheel, 0);
        window.destroy();
    }
}
