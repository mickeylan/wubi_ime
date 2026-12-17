//! Non-activating Win32 candidate popup. Painting and hit testing share one
//! measured layout; callbacks run on the TSF thread, outside the UI lock.

use crate::ui_theme::{self, Palette};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, InvalidateRect, MonitorFromRect,
    ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, DEFAULT_GUI_FONT,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC,
    HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_BRUSH, NULL_PEN, PS_SOLID, SRCCOPY,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, LoadCursorW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE,
};

const CLASS_NAME: PCWSTR = w!("WubiReplicaCandidateWindow");
const REFLOW: u32 = WM_APP + 51;
const GAP: i32 = 2;

// Use the popup's coordinate space: unaware hosts already get Windows bitmap
// scaling. Never change DPI awareness on the application's thread.
fn px(value: i32, dpi: u32) -> i32 {
    (value * dpi.clamp(96, 768) as i32 + 48) / 96
}

/// Space between a candidate label and its per-item annotation. It is also
/// used to place the separating hairline, so both come from one number.
fn annotation_gap(dpi: u32) -> i32 {
    px(8, dpi).max(2)
}
const BORDER: i32 = 1;
/// Rounded corner radius of the popup and of the selected-candidate pill.
const CORNER: i32 = 6;
/// Bound work done in the UI; remaining candidates remain reachable by paging.
pub const EXPANDED_LIMIT: usize = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateAction {
    Select(usize),
    /// The translation slot of a candidate; commits its English text.
    Gloss(usize),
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
    /// Annotation text slot for each item; `None` when the item has none or
    /// the work area is too narrow to keep the label readable.
    details: Vec<Option<RECT>>,
    buttons: Vec<(RECT, CandidateAction)>,
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn contains(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

impl Layout {
    fn hit(&self, x: i32, y: i32) -> Option<CandidateAction> {
        self.buttons
            .iter()
            .find(|(rc, _)| contains(rc, x, y))
            .map(|(_, a)| *a)
            .or_else(|| {
                // Only a slot that was actually painted can commit a
                // translation; a narrow layout without slots keeps selecting
                // the Chinese candidate everywhere.
                self.details
                    .iter()
                    .position(|slot| slot.is_some_and(|rc| contains(&rc, x, y)))
                    .map(CandidateAction::Gloss)
            })
            .or_else(|| {
                self.items
                    .iter()
                    .position(|rc| contains(rc, x, y))
                    .map(CandidateAction::Select)
            })
    }
}

/// An annotation list is trusted only when it is exactly item-aligned;
/// anything else is discarded so a stale list can never decorate the wrong
/// candidate. Empty entries mean "no annotation" for that item.
fn annotations_for(items: usize, annotations: Vec<String>) -> Vec<String> {
    if annotations.len() == items {
        annotations
    } else {
        Vec::new()
    }
}

/// Geometry uses measured pixel widths, not character counts. Collapsed mode
/// keeps every keyboard-page candidate on one row; long text is ellipsized.
/// This pure-width entry point remains the reference used by the layout tests.
#[cfg(test)]
fn layout(
    code_width: i32,
    widths: &[i32],
    row: i32,
    max_width: i32,
    max_height: i32,
    expanded: bool,
) -> Layout {
    let cells: Vec<(i32, i32)> = widths.iter().map(|width| (*width, 0)).collect();
    layout_annotated(
        code_width, &cells, row, max_width, max_height, expanded, 0, 0,
    )
}

/// Same geometry with one measured annotation width per item. The cell width
/// already includes the annotation, so the popup grows to reserve it; the
/// returned `details` rects are the exact paint slots, which keeps hit testing
/// and painting aligned. `inset`/`gap` are physical pixels supplied by the
/// measured caller; zero disables annotation slots entirely.
fn layout_annotated(
    code_width: i32,
    cells: &[(i32, i32)],
    row: i32,
    max_width: i32,
    max_height: i32,
    expanded: bool,
    inset: i32,
    gap: i32,
) -> Layout {
    let row = row.min((max_height - 2).max(1));
    // Only compress controls on exceptionally narrow work areas; reserve
    // positive hit widths for the header and every collapsed-page candidate.
    let slots = 4 + if expanded { 1 } else { cells.len() as i32 + 1 };
    let button = row.min(((max_width - 2) / slots).max(1));
    let controls = button * 4;
    let natural = code_width + cells.iter().map(|(width, _)| *width).sum::<i32>() + controls + 2;
    let width = if expanded {
        natural.clamp(420, 1000)
    } else {
        natural.max(180)
    }
    .min(max_width)
    .max(2);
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
    for (i, action) in [
        CandidateAction::Page(-1),
        CandidateAction::Page(1),
        CandidateAction::Emoji,
        CandidateAction::ToggleExpanded,
    ]
    .into_iter()
    .enumerate()
    {
        let x = button_left + i as i32 * button;
        out.buttons.push((rect(x, 1, x + button, row + 1), action));
    }
    let mut x = if expanded { 1 } else { 1 + header_width };
    let mut y = if expanded { row + 1 } else { 1 };
    let right = if expanded { content_right } else { button_left };
    let rows = ((max_height - 2) / row).clamp(1, 7);
    for (i, &(desired, detail_width)) in cells.iter().enumerate() {
        let width = if expanded {
            desired.min(right - 1)
        } else if natural <= out.width {
            desired
        } else {
            desired.min((right - x) / (cells.len() - i) as i32)
        };
        if expanded && x > 1 && x + width > right {
            x = 1;
            y += row;
        }
        if y + row + BORDER > (rows * row + 2).min(max_height) {
            break;
        }
        let item = rect(x, y, x + width, y + row);
        out.items.push(item);
        // The label keeps priority: an annotation is only carved out when at
        // least one row-height of label still fits beside it. When it does
        // not fit it is omitted from paint, never moved to another item.
        let inner = width - 2 * inset;
        let shown = detail_width.min((inner - gap - row).max(0));
        out.details.push(
            (detail_width > 0 && shown > 0 && inner > 0)
                .then(|| rect(item.right - inset - shown, y, item.right - inset, y + row)),
        );
        x += width;
        out.height = out.height.max(y + row + 1);
    }
    out
}

struct CandUi {
    dpi: u32,
    anchor: RECT,
    above: bool,
    code: String,
    items: Vec<String>,
    /// Either empty or exactly one entry per item; see `annotations_for`.
    annotations: Vec<String>,
    group_starts: Vec<bool>,
    selected: usize,
    expanded: bool,
    visible: bool,
    /// Appearance resolved when the popup was last shown.
    dark: bool,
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
            dpi: 96,
            anchor: RECT::default(),
            above: false,
            code: String::new(),
            items: Vec::new(),
            annotations: Vec::new(),
            group_starts: Vec::new(),
            selected: 0,
            expanded: false,
            visible: false,
            dark: false,
            generation: 0,
            hover: None,
            pressed: None,
            wheel: 0,
            layout: Layout::default(),
            handler: None,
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

unsafe extern "system" fn cand_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The buffered frame covers every pixel it invalidates, so erasing the
        // background here would only show a flash.
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            // A move can synchronously deliver WM_DPICHANGED. Wait for the
            // move to finish, then use the current DPI, not a stale message.
            let _ = PostMessageW(Some(hwnd), REFLOW, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        REFLOW => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
            if !raw.is_null() {
                reflow(hwnd, &*raw);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEWHEEL => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
            if raw.is_null() {
                return LRESULT(0);
            }
            // Never call the engine with this mutex held: it refreshes us.
            let callback = {
                let Ok(mut ui) = (*raw).lock() else {
                    return LRESULT(0);
                };
                if !ui.visible {
                    return LRESULT(0);
                }
                let x = lparam.0 as u16 as i16 as i32;
                let y = (lparam.0 >> 16) as u16 as i16 as i32;
                let hit = ui.layout.hit(x, y);
                let action = match msg {
                    WM_MOUSEMOVE => {
                        ui.hover = hit;
                        let mut tracking = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tracking);
                        None
                    }
                    WM_MOUSELEAVE => {
                        ui.hover = None;
                        ui.pressed = None;
                        None
                    }
                    WM_LBUTTONDOWN => {
                        ui.pressed = hit.map(|a| (ui.generation, a));
                        None
                    }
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
            if let Some((handler, generation, action)) = callback {
                handler(generation, action);
            }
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

/// Filled pill; used for the code header, the selected/hovered candidate and
/// the hovered controls.
unsafe fn pill(hdc: HDC, rc: RECT, radius: i32, color: u32) {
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

/// One-pixel rounded outline; the window region already clips the corners.
unsafe fn outline(hdc: HDC, rc: RECT, radius: i32, color: u32) {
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

unsafe fn text(hdc: HDC, value: &str, mut rc: RECT, color: u32, centered: bool) {
    SetTextColor(hdc, COLORREF(color));
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    DrawTextW(
        hdc,
        &mut wide,
        &mut rc,
        DT_SINGLELINE
            | DT_VCENTER
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if centered { DT_CENTER } else { DT_LEFT },
    );
}

// Use the same enlarged system font for layout and drawing.
unsafe fn select_candidate_font(hdc: HDC, dpi: u32) -> (HGDIOBJ, Option<HGDIOBJ>) {
    use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, GetObjectW, LOGFONTW};
    let stock = GetStockObject(DEFAULT_GUI_FONT);
    let mut desc = LOGFONTW::default();
    let size = std::mem::size_of::<LOGFONTW>() as i32;
    if GetObjectW(stock, size, Some((&mut desc as *mut LOGFONTW).cast())) == size {
        // DEFAULT_GUI_FONT is a legacy, non-scaling stock font. Always
        // start from its original metrics, never from a previous frame.
        let height = px(desc.lfHeight.abs() + 2, dpi);
        desc.lfHeight = if desc.lfHeight < 0 { -height } else { height };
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

/// Composes one complete frame. The caller paints into an offscreen bitmap, so
/// a hover or selection change never flashes the background.
unsafe fn paint_frame(hdc: HDC, rc: RECT, ui: &CandUi) {
    let p: &Palette = ui_theme::palette_for(ui.dark);
    fill(hdc, &rc, p.surface.colorref());
    let old_font = select_candidate_font(hdc, ui.dpi);
    let inset = px(5, ui.dpi);
    let gap = annotation_gap(ui.dpi);
    let _ = SetBkMode(hdc, TRANSPARENT);
    // The code header gets a pale jade pill, so the pinyin reading stays
    // legible without competing with the selected candidate.
    let mut header = ui.layout.header;
    let radius = ((header.bottom - header.top) / 2).max(2);
    if header.right - header.left > 2 {
        pill(hdc, header, radius, p.accent_soft.colorref());
        header.left += inset;
        text(hdc, &ui.code, header, p.accent_text.colorref(), false);
    }
    for (index, rc) in ui.layout.items.iter().enumerate() {
        let selected = index == ui.selected;
        let hovered = ui.hover == Some(CandidateAction::Select(index));
        // The first candidate is highlighted by selection, never by hover, so
        // the primary choice always reads stronger than the pointer.
        let label = if selected {
            pill(
                hdc,
                rect(rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1),
                4,
                p.accent_soft.colorref(),
            );
            (p.accent.colorref(), p.accent_text.colorref())
        } else {
            if hovered {
                pill(
                    hdc,
                    rect(rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1),
                    4,
                    p.surface_alt.colorref(),
                );
            }
            (p.text_muted.colorref(), p.text.colorref())
        };
        if ui.group_starts.get(index) == Some(&true) {
            fill(
                hdc,
                &rect(rc.left, rc.top + 5, rc.left + 1, rc.bottom - 5),
                p.border.colorref(),
            );
        }
        // Labels originate in the engine. Splitting only affects paint;
        // selection always uses the layout's numeric offset, never text.
        let (number, word) = ui.items[index]
            .split_once(". ")
            .unwrap_or(("", &ui.items[index]));
        let detail = ui.layout.details.get(index).copied().flatten();
        // With an annotation the label is clipped before its slot, so the two
        // texts can never overlap even when both are ellipsized.
        let main_right = detail.map_or(rc.right - inset, |slot| {
            (slot.left - gap).max(rc.left + inset)
        });
        let number_width = measure(hdc, &format!("{number}. ")).cx;
        let number_right = (rc.left + inset + number_width)
            .min(main_right)
            .max(rc.left + inset);
        text(
            hdc,
            &format!("{number}."),
            rect(rc.left + inset, rc.top, number_right, rc.bottom),
            label.0,
            false,
        );
        text(
            hdc,
            word,
            rect(number_right, rc.top, main_right, rc.bottom),
            label.1,
            false,
        );
        if let (Some(slot), Some(note)) = (detail, ui.annotations.get(index)) {
            // A hairline plus a muted tone keeps the translation visually
            // separate from the candidate word in every selection state.
            let x = (slot.left - gap / 2).max(rc.left + inset);
            let v = px(5, ui.dpi);
            fill(hdc, &rect(x, slot.top + v, x + 1, slot.bottom - v), label.0);
            text(hdc, note, slot, p.text_muted.colorref(), false);
        }
    }
    for (index, (rc, action)) in ui.layout.buttons.iter().enumerate() {
        let hovered = ui.hover == Some(*action);
        if hovered {
            pill(
                hdc,
                rect(rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1),
                4,
                p.accent_soft.colorref(),
            );
        }
        let glyph = match index {
            0 => "‹",
            1 => "›",
            2 => "☺",
            _ if ui.expanded => "▴",
            _ => "▾",
        };
        let color = if hovered {
            p.accent_text.colorref()
        } else {
            p.text_muted.colorref()
        };
        text(hdc, glyph, *rc, color, true);
    }
    outline(
        hdc,
        rect(rc.left, rc.top, rc.right, rc.bottom),
        CORNER,
        p.border_strong.colorref(),
    );
    restore_font(hdc, old_font);
}

/// Double-buffered paint: compose off screen, then copy only the invalidated
/// slice. Clicks and hovers repaint without any visible intermediate frame.
unsafe fn paint(hwnd: HWND) {
    let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let empty = ps.rcPaint.right <= ps.rcPaint.left || ps.rcPaint.bottom <= ps.rcPaint.top;
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<CandUi>;
    if !empty && !raw.is_null() && rc.right > 0 && rc.bottom > 0 {
        if let Ok(ui) = (*raw).lock() {
            let mem = CreateCompatibleDC(Some(hdc));
            let mut buffered = false;
            if !mem.is_invalid() {
                let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
                if !bmp.is_invalid() {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    paint_frame(mem, rc, &ui);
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
                paint_frame(hdc, rc, &ui);
            }
        }
    }
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn measure(hdc: HDC, value: &str) -> SIZE {
    let wide: Vec<u16> = value.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
    size
}

/// Rounded window region: the corners are clipped away instead of being
/// painted, so the popup sits on any backdrop without a square grey corner.
unsafe fn round_region(hwnd: HWND, width: i32, height: i32) {
    let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, CORNER * 2, CORNER * 2);
    if !region.is_invalid() {
        let _ = SetWindowRgn(hwnd, Some(region), true);
    }
}

/// Owned only by the TSF thread; HWND is an integer to match SharedState.
pub struct CandidateWindow {
    hwnd: isize,
    ui: Arc<Mutex<CandUi>>,
}

impl CandidateWindow {
    pub fn new() -> Self {
        Self {
            hwnd: 0,
            ui: Arc::new(Mutex::new(CandUi::default())),
        }
    }

    pub fn set_handler(&mut self, handler: Handler) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).handler = Some(handler);
    }

    pub fn is_expanded(&self) -> bool {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).expanded
    }

    /// Read-only visibility of the popup; key handling uses it to stay
    /// transparent while no candidate list is on screen.
    pub fn is_visible(&self) -> bool {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).visible
    }

    /// Test observation: the item-aligned annotations currently shown.
    #[cfg(test)]
    pub fn shown_annotations(&self) -> Vec<String> {
        self.ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .annotations
            .clone()
    }

    /// Test observation: the labels currently shown and their visibility.
    #[cfg(test)]
    pub fn shown_items(&self) -> (Vec<String>, bool) {
        let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        (ui.items.clone(), ui.visible)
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
        if self.hwnd != 0 {
            return Some(HWND(self.hwnd as *mut c_void));
        }
        if !ensure_class() {
            return None;
        }
        let module = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS_NAME,
                w!(""),
                WS_POPUP,
                0,
                0,
                200,
                32,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .ok()?
        };
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                Arc::into_raw(Arc::clone(&self.ui)) as isize,
            );
        }
        self.hwnd = hwnd.0 as isize;
        Some(hwnd)
    }

    #[cfg(test)]
    pub fn show(&mut self, code: &str, items: &[String], selected: usize, anchor: Option<RECT>) {
        self.show_grouped(code, items, selected, anchor, Vec::new());
    }

    /// Shows candidates without annotations, exactly as before.
    pub fn show_grouped(
        &mut self,
        code: &str,
        items: &[String],
        selected: usize,
        anchor: Option<RECT>,
        group_starts: Vec<bool>,
    ) {
        self.show_grouped_with_annotations(code, items, selected, anchor, group_starts, Vec::new());
    }

    /// Shows candidates with an optional per-item annotation (for example a
    /// translation). The list must be exactly parallel to `items`; an empty
    /// list means no annotations and any other length clears them all, so an
    /// outdated list can never decorate the wrong candidate. The popup only
    /// paints what it is given and never reads a dictionary itself.
    pub fn show_grouped_with_annotations(
        &mut self,
        code: &str,
        items: &[String],
        selected: usize,
        anchor: Option<RECT>,
        group_starts: Vec<bool>,
        annotations: Vec<String>,
    ) {
        let Some(hwnd) = self.ensure() else {
            return;
        };
        let anchor = anchor.unwrap_or(rect(200, 180, 200, 198));
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.anchor = anchor;
            if ui.code != code {
                ui.wheel = 0;
            }
            ui.code = code.to_string();
            ui.items = items.to_vec();
            ui.annotations = annotations_for(ui.items.len(), annotations);
            ui.group_starts = group_starts;
            ui.selected = selected;
            ui.visible = true;
            ui.dark = ui_theme::is_dark();
        }
        unsafe {
            reflow(hwnd, &self.ui);
        }
    }

    pub fn forget_side(&mut self) {
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.above = false;
        ui.expanded = false;
        ui.invalidate_actions();
    }

    pub fn hide(&mut self) {
        {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.visible = false;
            ui.wheel = 0;
            // Do not keep annotations from a query that is no longer shown;
            // the next show supplies a freshly aligned list or none at all.
            ui.annotations.clear();
            ui.invalidate_actions();
        }
        if self.hwnd != 0 {
            unsafe {
                let _ = ShowWindow(HWND(self.hwnd as *mut c_void), SW_HIDE);
            }
        }
    }

    pub fn destroy(&mut self) {
        self.hide();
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

unsafe fn measure_popup(hdc: HDC, ui: &CandUi, dpi: u32, bounds: (i32, i32)) -> Layout {
    let old = select_candidate_font(hdc, dpi);
    let row = (measure(hdc, "候选Ag").cy + px(12, dpi)).max(px(28, dpi));
    let width = |s: &str| measure(hdc, s).cx + px(16, dpi);
    let inset = px(5, dpi);
    let gap = annotation_gap(dpi);
    let pad = px(16, dpi);
    let cells: Vec<(i32, i32)> = ui
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let main = measure(hdc, item).cx;
            match ui.annotations.get(index).filter(|note| !note.is_empty()) {
                // Reserve room for the annotation plus its separator gap so
                // the collapsed row grows instead of truncating either side.
                Some(note) => {
                    let detail = measure(hdc, note).cx;
                    (main + pad + gap + detail, detail)
                }
                None => (main + pad, 0),
            }
        })
        .collect();
    let result = layout_annotated(
        width(&ui.code),
        &cells,
        row,
        bounds.0,
        bounds.1,
        ui.expanded,
        inset,
        gap,
    );
    restore_font(hdc, old);
    result
}

unsafe fn reflow(hwnd: HWND, state: &Mutex<CandUi>) {
    let (x, y, width, height) = {
        let mut ui = state.lock().unwrap_or_else(|e| e.into_inner());
        if !ui.visible {
            return;
        }
        let work = work_area(&ui.anchor);
        let bounds = work.map_or((1100, 700), |rc| (rc.right - rc.left, rc.bottom - rc.top));
        ui.invalidate_actions();
        ui.dpi = GetDpiForWindow(hwnd).max(96);
        let hdc = GetDC(Some(hwnd));
        ui.layout = measure_popup(hdc, &ui, ui.dpi, bounds);
        ReleaseDC(Some(hwnd), hdc);
        let (width, height) = (ui.layout.width, ui.layout.height);
        let (x, y, above) = place(ui.anchor, width, height, work, ui.above);
        ui.above = above;
        (x, y, width, height)
    };
    // Window management can re-enter the popup; never hold the UI lock here.
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        x,
        y,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    round_region(hwnd, width, height);
    let _ = InvalidateRect(Some(hwnd), None, false);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
}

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
    let y = (if go_above { above } else { below })
        .min(work.bottom - height)
        .max(work.top);
    (x, y, go_above)
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    fn caret(left: i32, top: i32) -> RECT {
        rect(left, top, left + 40, top + 20)
    }

    #[test]
    fn placement_preserves_side_and_clamps_every_edge() {
        assert_eq!(
            place(caret(100, 300), 200, 150, Some(WORK), false),
            (100, 322, false)
        );
        assert_eq!(
            place(caret(100, 1000), 200, 150, Some(WORK), false),
            (100, 848, true)
        );
        assert_eq!(
            place(caret(100, 900), 200, 60, Some(WORK), true),
            (100, 838, true)
        );
        assert_eq!(
            place(caret(100, 900), 200, 60, Some(WORK), false),
            (100, 922, false)
        );
        assert_eq!(
            place(caret(100, 50), 200, 150, Some(WORK), true),
            (100, 72, false)
        );
        assert_eq!(
            place(caret(1850, 300), 200, 150, Some(WORK), false),
            (1720, 322, false)
        );
        // New edge-avoidance contract: clamp when neither side fits.
        assert_eq!(
            place(
                caret(100, 100),
                200,
                150,
                Some(rect(0, 0, 1920, 200)),
                false
            ),
            (100, 50, false)
        );
        assert_eq!(
            place(
                caret(-1900, -40),
                400,
                100,
                Some(rect(-1920, -200, 0, 800)),
                false
            ),
            (-1900, -18, false)
        );
    }

    #[test]
    fn game_display_round_trip_restores_popup_metrics_and_hits() {
        let ui = CandUi {
            code: "aa".into(),
            items: vec!["1. 工作".into(), "2. 工伤".into()],
            ..Default::default()
        };
        let [desktop, game, restored] = unsafe {
            let hdc = GetDC(None);
            let frames = [192, 96, 192].map(|dpi| measure_popup(hdc, &ui, dpi, (3840, 2160)));
            ReleaseDC(None, hdc);
            frames
        };
        assert!(desktop.height > game.height && desktop.width > game.width);
        assert_eq!(restored.items, desktop.items);
        assert_eq!(restored.buttons, desktop.buttons);
        let item = restored.items[1];
        assert_eq!(
            restored.hit(item.right - 1, item.bottom - 1),
            Some(CandidateAction::Select(1))
        );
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
                assert!(l
                    .buttons
                    .iter()
                    .all(|(rc, _)| rc.left >= 1 && rc.right <= width - 1));
            }
        }
    }

    #[test]
    fn expanded_wraps_more_candidates_without_covering_controls() {
        let l = layout(100, &[120; 36], 28, 600, 200, true);
        assert!(l.items.len() > 9);
        assert!(l.height <= 200);
        assert!(l
            .items
            .iter()
            .all(|rc| rc.top >= 29 && rc.right <= l.width - 1));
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

    /// Render one complete frame into a memory DC and read back one pixel,
    /// which is exactly what the buffered paint copies to the screen.
    unsafe fn frame_pixel(ui: &CandUi, x: i32, y: i32) -> u32 {
        use windows::Win32::Graphics::Gdi::{GetPixel, CLR_INVALID};
        let (width, height) = (ui.layout.width.max(1), ui.layout.height.max(1));
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        assert!(!mem.is_invalid(), "memory DC");
        let bmp = CreateCompatibleBitmap(screen, width, height);
        assert!(!bmp.is_invalid(), "frame bitmap");
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        paint_frame(mem, rect(0, 0, width, height), ui);
        let color = GetPixel(mem, x, y).0;
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        assert_ne!(color, CLR_INVALID, "pixel {x},{y} outside the frame");
        color
    }

    #[test]
    fn first_candidate_and_hover_use_the_jade_accent_in_both_appearances() {
        let row = 28;
        let mut ui = CandUi {
            visible: true,
            code: "ni".into(),
            items: vec!["1. 你".into(), "2. 尼".into()],
            group_starts: vec![false, true],
            selected: 0,
            layout: layout(40, &[60, 60], row, 800, 600, false),
            ..CandUi::default()
        };
        let first = ui.layout.items[0];
        let second = ui.layout.items[1];
        // Inside the pill but above the glyphs, away from the text.
        let spot = |rc: RECT| (rc.left + 2, rc.top + 2);
        let (x, y) = spot(first);
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            ui_theme::palette_for(false).accent_soft.colorref(),
            "the selected candidate carries the jade wash"
        );
        // The first candidate is the primary choice even before any hover.
        assert_eq!(ui.selected, 0);
        let (x, y) = spot(second);
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            ui_theme::palette_for(false).surface.colorref()
        );
        ui.hover = Some(CandidateAction::Select(1));
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            ui_theme::palette_for(false).surface_alt.colorref(),
            "hovering only lifts the row under the pointer"
        );
        // A dark appearance keeps the same hierarchy with its own tokens.
        ui.dark = true;
        let (x, y) = spot(first);
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            ui_theme::palette_for(true).accent_soft.colorref()
        );
        // The selected pill never grows over its neighbour's hit area.
        let l = layout(40, &[60, 60], row, 800, 600, false);
        assert_eq!(
            l.hit(first.left, first.top),
            Some(CandidateAction::Select(0))
        );
        assert_eq!(
            l.hit(second.left, second.top),
            Some(CandidateAction::Select(1))
        );
    }

    #[test]
    fn annotations_reserve_measured_width_and_one_slot_per_item() {
        let items = vec!["1. 工作".to_string(), "2. 工伤".to_string()];
        let (plain, noted) = unsafe {
            let hdc = GetDC(None);
            let plain = CandUi {
                code: "gong".into(),
                items: items.clone(),
                ..CandUi::default()
            };
            let noted = CandUi {
                code: "gong".into(),
                items: items.clone(),
                annotations: vec!["work".into(), "injury".into()],
                ..CandUi::default()
            };
            let frames = (
                measure_popup(hdc, &plain, 96, (1920, 1040)),
                measure_popup(hdc, &noted, 96, (1920, 1040)),
            );
            ReleaseDC(None, hdc);
            frames
        };
        assert_eq!(plain.details, vec![None, None]);
        assert_eq!(noted.details.len(), items.len());
        // Painting an annotation reserves room instead of truncating text.
        assert!(noted.width - plain.width >= 2 * annotation_gap(96));
        assert_eq!(noted.height, plain.height, "collapsed mode stays one row");
        for (index, item) in noted.items.iter().enumerate() {
            let slot = noted.details[index].expect("annotation slot");
            assert!(slot.left >= item.left + px(5, 96));
            assert_eq!(slot.right, item.right - px(5, 96));
            assert!(slot.right > slot.left);
            // The annotation slot commits its translation; the label beside
            // it still selects the candidate.
            assert_eq!(
                noted.hit(slot.left, slot.top),
                Some(CandidateAction::Gloss(index))
            );
            assert_eq!(
                noted.hit(item.left + 1, item.top + 1),
                Some(CandidateAction::Select(index))
            );
        }
    }

    #[test]
    fn painted_translation_slots_hit_gloss_and_absent_slots_keep_selecting() {
        let l = layout_annotated(40, &[(160, 80), (150, 70)], 28, 800, 600, false, 5, 8);
        for (index, slot) in l.details.iter().enumerate() {
            let slot = slot.expect("painted slot");
            let center = ((slot.left + slot.right) / 2, (slot.top + slot.bottom) / 2);
            assert_eq!(l.hit(center.0, center.1), Some(CandidateAction::Gloss(index)));
            let item = l.items[index];
            // The Chinese label is left of the slot and still selects.
            assert_eq!(
                l.hit(item.left + 1, item.top + 1),
                Some(CandidateAction::Select(index))
            );
            // Padding right of the slot belongs to no translation.
            assert_eq!(
                l.hit(item.right - 1, item.top + 1),
                Some(CandidateAction::Select(index))
            );
        }

        // No annotations: every point in the cell selects, as before.
        let plain = layout(40, &[120, 120], 28, 800, 600, false);
        assert_eq!(plain.details, vec![None, None]);
        for (index, item) in plain.items.iter().enumerate() {
            for x in [item.left, (item.left + item.right) / 2, item.right - 1] {
                assert_eq!(plain.hit(x, item.top + 1), Some(CandidateAction::Select(index)));
            }
        }

        // Too narrow to paint a slot: no invisible translation target.
        let narrow = layout_annotated(80, &[(600, 120); 9], 28, 240, 150, false, 5, 8);
        assert!(narrow.details.iter().all(Option::is_none));
        for (index, item) in narrow.items.iter().enumerate() {
            assert_eq!(
                narrow.hit((item.left + item.right) / 2, item.top + 1),
                Some(CandidateAction::Select(index))
            );
        }
    }

    #[test]
    fn annotation_slots_stay_inside_their_item_when_narrow_or_expanded() {
        // A narrow work area drops the annotation from paint but keeps item
        // identity: no slot may be borrowed by a neighbour.
        let narrow = layout_annotated(80, &[(600, 120); 9], 28, 240, 150, false, 5, 8);
        assert_eq!(narrow.items.len(), 9);
        assert_eq!(narrow.details.len(), 9);
        assert!(narrow.details.iter().all(Option::is_none));
        for (index, item) in narrow.items.iter().enumerate() {
            assert_eq!(
                narrow.hit(item.left, item.top),
                Some(CandidateAction::Select(index))
            );
        }
        // Expanded rows wrap; every wrapped cell keeps its own slot.
        let expanded = layout_annotated(100, &[(140, 50); 20], 28, 700, 400, true, 5, 8);
        assert!(expanded.items.len() > 9);
        assert_eq!(expanded.details.len(), expanded.items.len());
        for (index, (item, slot)) in expanded.items.iter().zip(&expanded.details).enumerate() {
            let slot = slot.expect("expanded item keeps its annotation");
            assert!(slot.left >= item.left + 5 && slot.right <= item.right - 5);
            assert!(slot.right - slot.left <= 50);
            assert_eq!(
                expanded.hit(item.left, item.top),
                Some(CandidateAction::Select(index))
            );
        }
        // A fitting collapsed row leaves a gap before the next candidate.
        let row = layout_annotated(40, &[(100, 30), (90, 20)], 28, 800, 600, false, 5, 8);
        let first = row.details[0].expect("first slot");
        assert!(first.left >= row.items[0].left + 5);
        assert!(first.right <= row.items[0].right - 5);
        assert!(first.right < row.items[1].left);
    }

    #[test]
    fn annotation_hairline_takes_the_item_colour_and_stays_out_of_the_label() {
        let ui = CandUi {
            visible: true,
            code: "ni".into(),
            items: vec!["1. 你".into(), "2. 尼".into()],
            annotations: vec!["you".into(), "nun".into()],
            layout: layout_annotated(40, &[(60, 24), (60, 24)], 28, 800, 600, false, 5, 8),
            ..CandUi::default()
        };
        let gap = annotation_gap(ui.dpi);
        for (index, color) in [
            (0, ui_theme::palette_for(false).accent.colorref()),
            (1, ui_theme::palette_for(false).text_muted.colorref()),
        ] {
            let slot = ui.layout.details[index].unwrap();
            let item = ui.layout.items[index];
            // The hairline sits in the gap, beyond the label's clipped end.
            let x = slot.left - gap / 2;
            assert!(x >= item.left + px(5, ui.dpi));
            assert!(x + 1 <= slot.left);
            let y = (slot.top + slot.bottom) / 2;
            assert_eq!(unsafe { frame_pixel(&ui, x, y) }, color);
            assert_eq!(
                ui.layout.hit(item.left, item.top),
                Some(CandidateAction::Select(index))
            );
        }
    }

    #[test]
    fn annotations_are_item_aligned_and_cleared_when_stale_or_hidden() {
        let mut window = CandidateWindow::new();
        let items = vec!["1. 你".to_string(), "2. 尼".to_string()];
        let notes = vec!["you".to_string(), "nun".to_string()];
        window.show_grouped_with_annotations(
            "ni",
            &items,
            0,
            Some(caret(100, 100)),
            vec![false, false],
            notes.clone(),
        );
        assert_ne!(window.hwnd, 0);
        {
            let ui = window.ui.lock().unwrap();
            assert_eq!(ui.annotations, notes);
            assert_eq!(ui.layout.details.len(), items.len());
            assert!(ui.layout.details.iter().all(Option::is_some));
        }
        // A list of the wrong length is discarded wholesale: no mispairing.
        window.show_grouped_with_annotations(
            "ni",
            &items,
            0,
            None,
            vec![false, false],
            vec!["only one".into()],
        );
        {
            let ui = window.ui.lock().unwrap();
            assert!(ui.annotations.is_empty());
            assert!(ui.layout.details.iter().all(Option::is_none));
        }
        // The old entry point explicitly clears previous annotations.
        window.show_grouped_with_annotations(
            "ni",
            &items,
            0,
            None,
            vec![false, false],
            notes.clone(),
        );
        window.show_grouped("ni", &items, 0, None, vec![false, false]);
        assert!(window.ui.lock().unwrap().annotations.is_empty());
        // Hiding drops the annotations together with the visible query.
        window.show_grouped_with_annotations("ni", &items, 0, None, vec![false, false], notes);
        window.hide();
        assert!(window.ui.lock().unwrap().annotations.is_empty());
        window.destroy();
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
        window.show(
            "ni",
            &["1. 你(wq)".into(), "2. 尼".into()],
            0,
            Some(caret(100, 100)),
        );
        assert_ne!(window.hwnd, 0);
        let hwnd = HWND(window.hwnd as *mut c_void);
        let (generation, rc) = {
            let ui = window.ui.lock().unwrap();
            (ui.generation, ui.layout.items[1])
        };
        let pos = LPARAM((((rc.top + 2) as u32) << 16 | (rc.left + 2) as u32) as isize);
        unsafe {
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0,
                MA_NOACTIVATE as isize
            );
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos));
        }
        assert_eq!(
            *calls.lock().unwrap(),
            [(generation, CandidateAction::Select(1))]
        );
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(pos));
        }
        window.show("new", &["1. 新".into()], 0, None);
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(pos));
        }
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
        assert_eq!(
            calls.lock().unwrap().last().unwrap().1,
            CandidateAction::Page(-1)
        );
        // Page redraws preserve sub-detent remainders; new queries reset them.
        window.ui.lock().unwrap().wheel = 30;
        window.show("new", &["1. 新".into()], 0, None);
        assert_eq!(window.ui.lock().unwrap().wheel, 30);
        window.hide();
        assert_eq!(window.ui.lock().unwrap().wheel, 0);
        window.destroy();
    }
}
