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

const BORDER: i32 = 1;
/// Rounded corner radius of the popup and of the selected-candidate pill.
const CORNER: i32 = 6;
/// Bound work done in the UI; remaining candidates remain reachable by paging.
pub const EXPANDED_LIMIT: usize = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateAction {
    Select(usize),
    /// The selected candidate's painted translation slot; commits its English.
    Gloss(usize),
    Page(i32),
    Emoji,
    ToggleExpanded,
}

// TSF COM state is apartment-bound, just like the status-window handler.
type Handler = Arc<dyn Fn(u64, CandidateAction)>;

const NO_GLOSS: &str = "无英文释义";

#[derive(Default)]
struct Layout {
    width: i32,
    height: i32,
    header: RECT,
    /// One single-line cell per candidate: its number and candidate word.
    items: Vec<RECT>,
    buttons: Vec<(RECT, CandidateAction)>,
    /// Footer strip below the candidate row for the selected candidate's
    /// translation. It is `None` when no candidate has an annotation.
    detail_bar: Option<RECT>,
    detail_word: Option<RECT>,
    detail_sep: Option<RECT>,
    detail_note: Option<RECT>,
    detail_selected: Option<usize>,
    /// Only a real annotation slot commits a translation; the placeholder
    /// shown for an unannotated selection stays a plain candidate click.
    detail_gloss: Option<usize>,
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
                // Only a slot that was actually painted with a real annotation
                // can commit a translation.
                let index = self.detail_gloss?;
                self.detail_note
                    .filter(|rc| contains(rc, x, y))
                    .map(|_| CandidateAction::Gloss(index))
            })
            .or_else(|| {
                self.items
                    .iter()
                    .position(|rc| contains(rc, x, y))
                    .map(CandidateAction::Select)
            })
            .or_else(|| {
                self.detail_bar
                    .filter(|rc| contains(rc, x, y))
                    .and_then(|_| self.detail_selected)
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

fn split_label(item: &str) -> (&str, &str) {
    item.split_once(". ").unwrap_or(("", item))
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
    layout_with_detail(code_width, widths, row, None, max_width, max_height, expanded)
}

#[derive(Clone, Copy, Debug)]
struct DetailSpec {
    selected: usize,
    row: i32,
    inset: i32,
    word_width: i32,
    sep_width: i32,
    note_width: i32,
    desired_note_width: i32,
    gloss: bool,
}

/// Single-line candidate geometry plus an optional fixed-height detail strip
/// for the selected candidate. Candidate widths are independent of annotation
/// length; only the popup width may grow (up to `max_width`) so the footer has
/// room to show the selected English gloss. The footer is placed below every
/// candidate row, adds its height once, and never competes with a candidate
/// label for horizontal space.
#[cfg(test)]
fn layout_with_detail(
    code_width: i32,
    widths: &[i32],
    row: i32,
    detail: Option<DetailSpec>,
    max_width: i32,
    max_height: i32,
    expanded: bool,
) -> Layout {
    layout_styled(
        code_width,
        widths,
        row,
        detail,
        max_width,
        max_height,
        expanded,
        false,
        false,
    )
}

/// Layout with configurable horizontal/vertical candidate flow and expanded
/// wrapping. The default flags reproduce the original single-row popup.
#[allow(clippy::too_many_arguments)]
fn layout_styled(
    code_width: i32,
    widths: &[i32],
    row: i32,
    detail: Option<DetailSpec>,
    max_width: i32,
    max_height: i32,
    expanded: bool,
    vertical: bool,
    expand_single_column: bool,
) -> Layout {
    let row = row.min((max_height - 2).max(1));
    // A collapsed vertical list still needs the header row above its items.
    let header_above_items = expanded || vertical || expand_single_column;
    let single_column = vertical || expand_single_column;
    // Reserve room for the footer without dropping the first candidate row.
    let max_detail_row = (max_height - 2 - row - if header_above_items { row } else { 0 }).max(0);
    let detail_row = detail.map(|d| d.row.max(0).min(max_detail_row)).unwrap_or(0);
    let detail = detail.filter(|_| detail_row > 0).map(|d| DetailSpec {
        row: detail_row,
        ..d
    });
    // Only compress controls on exceptionally narrow work areas; reserve
    // positive hit widths for the header and every collapsed-page candidate.
    let slots = 4 + if header_above_items {
        1
    } else {
        widths.len() as i32 + 1
    };
    let button = row.min(((max_width - 2) / slots).max(1));
    let controls = button * 4;
    let natural = if single_column {
        let widest = widths.iter().copied().max().unwrap_or(0);
        (code_width + controls + 2).max(widest + 2)
    } else {
        code_width + widths.iter().sum::<i32>() + controls + 2
    };
    let detail_desired = detail
        .map(|d| {
            d.word_width.max(0)
                + if d.note_width > 0 {
                    d.sep_width.max(0) + d.desired_note_width.max(0)
                } else {
                    0
                }
                + 2 * d.inset.max(0)
                + 2
        })
        .unwrap_or(0);
    let width = if expanded {
        natural.clamp(420, 1000)
    } else {
        natural.max(180)
    };
    let width = width
        .max(detail_desired.min(max_width))
        .min(max_width)
        .max(2);
    let content_right = width - BORDER;
    let button_left = content_right - controls;
    let header_width = code_width.min(if header_above_items || natural <= width {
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
    let mut x = if header_above_items {
        1
    } else {
        1 + header_width
    };
    let mut y = if header_above_items { row + 1 } else { 1 };
    let right = if header_above_items {
        content_right
    } else {
        button_left
    };
    let max_rows = if expanded {
        let available_bottom = max_height - BORDER - detail_row;
        (((available_bottom - (row + 1)).max(0)) / row.max(1))
            .max(1)
            .min(if single_column { i32::MAX } else { 6 })
    } else if single_column {
        let available_bottom = max_height - BORDER - detail_row;
        (((available_bottom - (row + 1)).max(0)) / row.max(1)).max(1)
    } else {
        1
    };
    let mut current_row = 0;
    let mut item_bottom = if header_above_items { row + 1 } else { 1 + row };
    for (i, &desired) in widths.iter().enumerate() {
        let width = if single_column {
            desired
                .max(0)
                .min((right - 1).max(1))
        } else if expanded {
            desired.min((right - 1).max(1))
        } else if natural <= out.width {
            desired
        } else {
            desired.min((right - x) / (widths.len() - i) as i32)
        };
        if single_column {
            if current_row >= max_rows {
                break;
            }
            if y + row + BORDER > max_height - detail_row {
                break;
            }
            let item = rect(1, y, 1 + width, y + row);
            out.items.push(item);
            item_bottom = item_bottom.max(item.bottom);
            out.height = out.height.max(item.bottom + BORDER);
            y += row;
            current_row += 1;
            continue;
        }
        if expanded && x > 1 && x + width > right {
            if current_row + 1 >= max_rows {
                break;
            }
            x = 1;
            y += row;
            current_row += 1;
        }
        if expanded && y + row + BORDER > max_height - detail_row {
            break;
        }
        let item = rect(x, y, x + width, y + row);
        out.items.push(item);
        item_bottom = item_bottom.max(item.bottom);
        out.height = out.height.max(item.bottom + BORDER);
        x += width;
    }
    if !out.items.is_empty() {
        out.height = out.height.max(row + 2);
    }
    if let Some(d) = detail {
        let top = item_bottom;
        let bar = rect(BORDER, top, width - BORDER, top + d.row);
        let text_top = top + BORDER;
        let text_bottom = top + d.row;
        let left = bar.left + d.inset;
        let right_limit = bar.right - d.inset;
        let inner = (right_limit - left).max(0);
        let word_width = d.word_width.max(0).min(inner);
        let word = rect(left, text_top, left + word_width, text_bottom);
        out.detail_bar = Some(bar);
        out.detail_word = Some(word);
        out.detail_selected = Some(d.selected);
        let sep = d.sep_width.max(0);
        let note_available = (right_limit - (word.right + sep)).max(0);
        let shown = d.note_width.max(0).min(note_available);
        let min_note = (d.inset * 2).max(1);
        if d.note_width > 0 && shown >= min_note {
            let sep_rc = rect(word.right, text_top, word.right + sep, text_bottom);
            let note_rc = rect(
                word.right + sep,
                text_top,
                word.right + sep + shown,
                text_bottom,
            );
            out.detail_sep = Some(sep_rc);
            out.detail_note = Some(note_rc);
            if d.gloss {
                out.detail_gloss = Some(d.selected);
            }
        }
        out.height = top + d.row + BORDER;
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
    /// Stored font-family index and logical size (0 keeps the scaled stock
    /// font), plus layout/expansion choices from the user configuration.
    font: u32,
    font_size: u32,
    vertical: bool,
    expand_single_column: bool,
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
            font: 0,
            font_size: 0,
            vertical: false,
            expand_single_column: false,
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

/// Candidate and annotation text share the selected face and size, with the
/// annotation kept proportionally smaller. Size 0 keeps the original scaled
/// system-font heuristic so untouched configurations are pixel-identical.
#[derive(Clone, Copy)]
enum FontRole {
    Candidate,
    Annotation,
}

fn font_logical_height(role: FontRole, configured: u32, stock: i32) -> i32 {
    match (configured, role) {
        (0, FontRole::Candidate) => stock + 2,
        (0, FontRole::Annotation) => ((stock * 5) / 6).max(8),
        (size, FontRole::Candidate) => size as i32,
        (size, FontRole::Annotation) => ((size as i32 * 5) / 6).max(8),
    }
}

// Use the configured face or the system GUI font for layout and drawing.
unsafe fn select_scaled_font(
    hdc: HDC,
    dpi: u32,
    font_index: u32,
    font_size: u32,
    role: FontRole,
) -> (HGDIOBJ, Option<HGDIOBJ>) {
    use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, GetObjectW, LOGFONTW};
    let stock = GetStockObject(DEFAULT_GUI_FONT);
    let mut desc = LOGFONTW::default();
    let size = std::mem::size_of::<LOGFONTW>() as i32;
    if GetObjectW(stock, size, Some((&mut desc as *mut LOGFONTW).cast())) == size {
        // DEFAULT_GUI_FONT is a legacy, non-scaling stock font. Always
        // start from its original metrics, never from a previous frame.
        let height = px(font_logical_height(role, font_size, desc.lfHeight.abs()), dpi);
        desc.lfHeight = if desc.lfHeight < 0 { -height } else { height };
        if let Some(face) = wubi_ime_core::config::candidate_font_face(font_index) {
            desc.lfFaceName = [0; 32];
            for (slot, unit) in desc.lfFaceName.iter_mut().zip(face.encode_utf16()).take(31) {
                *slot = unit;
            }
        }
        let font = CreateFontIndirectW(&desc);
        if !font.is_invalid() {
            let obj = HGDIOBJ(font.0);
            return (SelectObject(hdc, obj), Some(obj));
        }
    }
    (SelectObject(hdc, stock), None)
}

#[cfg(test)]
unsafe fn select_candidate_font(hdc: HDC, dpi: u32) -> (HGDIOBJ, Option<HGDIOBJ>) {
    select_scaled_font(hdc, dpi, 0, 0, FontRole::Candidate)
}

/// The selected detail bar is deliberately smaller than the candidate word
/// while still scaling with the popup's DPI.
unsafe fn select_candidate_font_for(
    hdc: HDC,
    dpi: u32,
    font: u32,
    font_size: u32,
) -> (HGDIOBJ, Option<HGDIOBJ>) {
    select_scaled_font(hdc, dpi, font, font_size, FontRole::Candidate)
}

unsafe fn select_annotation_font_for(
    hdc: HDC,
    dpi: u32,
    font: u32,
    font_size: u32,
) -> (HGDIOBJ, Option<HGDIOBJ>) {
    select_scaled_font(hdc, dpi, font, font_size, FontRole::Annotation)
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
    if let Some(bar) = ui.layout.detail_bar {
        fill(hdc, &bar, p.surface_alt.colorref());
    }
    let old_font = select_candidate_font_for(hdc, ui.dpi, ui.font, ui.font_size);
    let inset = px(5, ui.dpi);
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
    for (index, item) in ui.layout.items.iter().enumerate() {
        let selected = index == ui.selected;
        let hovered = ui.hover == Some(CandidateAction::Select(index));
        // The first candidate is highlighted by selection, never by hover, so
        // the primary choice always reads stronger than the pointer.
        let label = if selected {
            pill(
                hdc,
                rect(item.left + 1, item.top + 1, item.right - 1, item.bottom - 1),
                4,
                p.accent_soft.colorref(),
            );
            (p.accent.colorref(), p.accent_text.colorref())
        } else {
            if hovered {
                pill(
                    hdc,
                    rect(item.left + 1, item.top + 1, item.right - 1, item.bottom - 1),
                    4,
                    p.surface_alt.colorref(),
                );
            }
            (p.text_muted.colorref(), p.text.colorref())
        };
        if ui.group_starts.get(index) == Some(&true) {
            fill(
                hdc,
                &rect(item.left, item.top + 5, item.left + 1, item.bottom - 5),
                p.border.colorref(),
            );
        }
        // Labels originate in the engine. Splitting only affects paint;
        // selection always uses the layout's numeric offset, never text.
        let (number, word) = split_label(&ui.items[index]);
        let main_right = item.right - inset;
        let number_width = measure(hdc, &format!("{number}. ")).cx;
        let number_right = (item.left + inset + number_width)
            .min(main_right)
            .max(item.left + inset);
        text(
            hdc,
            &format!("{number}."),
            rect(item.left + inset, item.top, number_right, item.bottom),
            label.0,
            false,
        );
        text(
            hdc,
            word,
            rect(number_right, item.top, main_right, item.bottom),
            label.1,
            false,
        );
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
    restore_font(hdc, old_font);
    if let Some(bar) = ui.layout.detail_bar {
        let old_note = select_annotation_font_for(hdc, ui.dpi, ui.font, ui.font_size);
        fill(
            hdc,
            &rect(bar.left + inset, bar.top, bar.right - inset, bar.top + BORDER),
            p.border.colorref(),
        );
        let selected = ui.layout.detail_selected.unwrap_or(ui.selected);
        if let Some(word_rect) = ui.layout.detail_word {
            let word = ui
                .items
                .get(selected)
                .map(|item| split_label(item).1)
                .unwrap_or("");
            text(hdc, word, word_rect, p.accent_text.colorref(), false);
        }
        if let (Some(sep_rect), Some(note_rect)) = (ui.layout.detail_sep, ui.layout.detail_note) {
            text(hdc, "·", sep_rect, p.text_muted.colorref(), true);
            let note = ui
                .annotations
                .get(selected)
                .map(String::as_str)
                .filter(|note| !note.is_empty())
                .unwrap_or(NO_GLOSS);
            text(hdc, note, note_rect, p.text_muted.colorref(), false);
        }
        restore_font(hdc, old_note);
    }
    outline(
        hdc,
        rect(rc.left, rc.top, rc.right, rc.bottom),
        CORNER,
        p.border_strong.colorref(),
    );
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

    /// Applies configured font family, logical size and layout. The current
    /// popup reflows immediately when it is visible so a setting change never
    /// waits for the next query.
    pub fn set_style(
        &mut self,
        font: u32,
        font_size: u32,
        vertical: bool,
        expand_single_column: bool,
    ) {
        let (changed, visible) = {
            let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            let changed = ui.font != font
                || ui.font_size != font_size
                || ui.vertical != vertical
                || ui.expand_single_column != expand_single_column;
            ui.font = font;
            ui.font_size = font_size;
            ui.vertical = vertical;
            ui.expand_single_column = expand_single_column;
            if changed {
                ui.invalidate_actions();
            }
            (changed, ui.visible)
        };
        if changed && visible && self.hwnd != 0 {
            unsafe {
                reflow(HWND(self.hwnd as *mut c_void), &self.ui);
            }
        }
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
    let candidate_font = select_candidate_font_for(hdc, dpi, ui.font, ui.font_size);
    let row = (measure(hdc, "候选Ag").cy + px(12, dpi)).max(px(28, dpi));
    let code_width = measure(hdc, &ui.code).cx + px(16, dpi);
    let pad = px(16, dpi);
    // Candidate cells depend only on the Chinese labels. Annotation length
    // must not change candidate widths or squeeze labels out of the top row.
    let widths: Vec<i32> = ui
        .items
        .iter()
        .map(|item| measure(hdc, item).cx + pad)
        .collect();
    let has_any_note = ui.annotations.iter().any(|note| !note.is_empty());
    let detail = if has_any_note {
        restore_font(hdc, candidate_font);
        let note_font = select_annotation_font_for(hdc, dpi, ui.font, ui.font_size);
        let detail_row = (measure(hdc, "Ag").cy + px(6, dpi)).max(px(20, dpi));
        let inset = px(5, dpi);
        let sep_width = measure(hdc, " · ").cx;
        let selected = ui.selected.min(ui.items.len().saturating_sub(1));
        let word = ui
            .items
            .get(selected)
            .map(|item| split_label(item).1)
            .unwrap_or("");
        let word_width = measure(hdc, word).cx;
        let note = ui
            .annotations
            .get(selected)
            .map(String::as_str)
            .filter(|note| !note.is_empty());
        let note_width = measure(hdc, note.unwrap_or(NO_GLOSS)).cx;
        let desired_note_width = note_width.min(px(360, dpi));
        restore_font(hdc, note_font);
        Some(DetailSpec {
            selected,
            row: detail_row,
            inset,
            word_width,
            sep_width,
            note_width,
            desired_note_width,
            gloss: note.is_some(),
        })
    } else {
        restore_font(hdc, candidate_font);
        None
    };
    layout_styled(
        code_width,
        &widths,
        row,
        detail,
        bounds.0,
        bounds.1,
        ui.expanded,
        ui.vertical,
        ui.expand_single_column,
    )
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

    fn test_detail(selected: usize, word_width: i32, note_width: i32) -> DetailSpec {
        DetailSpec {
            selected,
            row: 20,
            inset: 5,
            word_width,
            sep_width: 10,
            note_width,
            desired_note_width: note_width,
            gloss: true,
        }
    }

    fn center(rc: RECT) -> (i32, i32) {
        ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2)
    }

    #[test]
    fn selected_annotation_uses_a_smaller_detail_bar_instead_of_widening_cells() {
        let items = vec!["1. 工作".to_string(), "2. 工伤".to_string()];
        let (plain, noted, second) = unsafe {
            let hdc = GetDC(None);
            let plain = CandUi {
                code: "gong".into(),
                items: items.clone(),
                ..CandUi::default()
            };
            let noted = CandUi {
                code: "gong".into(),
                items: items.clone(),
                annotations: vec!["a longer English definition".into(), "injury".into()],
                selected: 0,
                ..CandUi::default()
            };
            let second = CandUi {
                code: "gong".into(),
                items: items.clone(),
                annotations: vec!["work".into(), "injury".into()],
                selected: 1,
                ..CandUi::default()
            };
            let frames = (
                measure_popup(hdc, &plain, 96, (1920, 1040)),
                measure_popup(hdc, &noted, 96, (1920, 1040)),
                measure_popup(hdc, &second, 96, (1920, 1040)),
            );
            ReleaseDC(None, hdc);
            frames
        };
        assert_eq!(plain.detail_bar, None);
        assert!(noted.detail_bar.is_some());
        // Annotation length never changes candidate widths: all candidates stay
        // on the same single-line horizontal row.
        assert_eq!(noted.items, plain.items);
        assert_eq!(second.items, plain.items);
        assert_eq!(noted.items[0].bottom - noted.items[0].top, plain.items[0].bottom - plain.items[0].top);
        // One fixed footer adds height once and sits under the whole row.
        let bar = noted.detail_bar.unwrap();
        assert_eq!(bar.top, noted.items[0].bottom);
        assert_eq!(noted.height, bar.bottom + 1);
        assert!(noted.height > plain.height);
        assert!(bar.bottom - bar.top - 1 < noted.items[0].bottom - noted.items[0].top);
        assert_eq!(bar.left, 1);
        assert_eq!(bar.right, noted.width - 1);
        let word = noted.detail_word.expect("selected word in footer");
        let sep = noted.detail_sep.expect("separator in footer");
        let note = noted.detail_note.expect("selected annotation in footer");
        assert!(word.top >= bar.top && word.bottom <= bar.bottom);
        assert!(note.top >= bar.top && note.bottom <= bar.bottom);
        assert_eq!(sep.left, word.right);
        assert_eq!(note.left, sep.right);
        assert!(sep.right > sep.left);
        assert!(note.right <= bar.right - 5);
        assert_eq!(noted.detail_gloss, Some(0));
        assert_eq!(noted.detail_selected, Some(0));
        assert_eq!(
            noted.hit(note.left + 1, note.top + 1),
            Some(CandidateAction::Gloss(0))
        );
        assert_eq!(
            noted.hit(noted.items[1].left + 1, noted.items[1].top + 1),
            Some(CandidateAction::Select(1))
        );
        assert_eq!(
            noted.hit(bar.left + 1, bar.top + 3),
            Some(CandidateAction::Select(0))
        );
        // Moving the selection swaps the footer target without touching the
        // horizontal candidate row.
        assert_eq!(second.detail_gloss, Some(1));
        let second_note = second.detail_note.unwrap();
        let second_word = second.detail_word.unwrap();
        let second_sep = second.detail_sep.unwrap();
        assert_eq!(second_sep.left, second_word.right);
        assert_eq!(second_note.left, second_sep.right);
        assert!(
            second_note.right - second_note.left < note.right - note.left,
            "the footer follows the newly selected annotation"
        );
        assert_eq!(
            second.hit(second_note.left + 1, second_note.top + 1),
            Some(CandidateAction::Gloss(1))
        );
    }

    #[test]
    fn detail_bar_commits_only_the_selected_translation_and_plain_rows_still_select() {
        let l = layout_with_detail(
            40,
            &[120, 120],
            28,
            Some(test_detail(0, 30, 80)),
            800,
            600,
            false,
        );
        let bar = l.detail_bar.expect("footer bar");
        let note = l.detail_note.expect("annotation slot");
        assert_eq!(bar.top, l.items[0].bottom);
        assert_eq!(l.height, bar.bottom + 1);
        assert_eq!(l.detail_gloss, Some(0));
        assert_eq!(l.hit(center(note).0, center(note).1), Some(CandidateAction::Gloss(0)));
        assert_eq!(
            l.hit(bar.left + 1, bar.top + 2),
            Some(CandidateAction::Select(0))
        );
        assert_eq!(l.hit(l.items[1].left + 1, l.items[1].top + 1), Some(CandidateAction::Select(1)));

        // No annotations: the popup stays one row and every cell selects.
        let plain = layout(40, &[120, 120], 28, 800, 600, false);
        assert_eq!(plain.detail_bar, None);
        assert_eq!(plain.height, plain.items[0].bottom + 1);
        for (index, item) in plain.items.iter().enumerate() {
            for x in [item.left, (item.left + item.right) / 2, item.right - 1] {
                assert_eq!(plain.hit(x, item.bottom - 1), Some(CandidateAction::Select(index)));
            }
        }

        // A placeholder for an unannotated selection is not a translation slot.
        let mut placeholder = test_detail(1, 30, 60);
        placeholder.gloss = false;
        let l = layout_with_detail(40, &[120, 120], 28, Some(placeholder), 800, 600, false);
        let note = l.detail_note.expect("placeholder slot");
        assert_eq!(l.detail_gloss, None);
        assert_eq!(
            l.hit(center(note).0, center(note).1),
            Some(CandidateAction::Select(1))
        );
    }

    #[test]
    fn detail_bar_survives_narrow_and_expanded_layouts_without_covering_controls() {
        // A narrow work area drops the footer annotation when no readable room
        // remains; an invisible slot must never commit a translation.
        let narrow = layout_with_detail(
            80,
            &[600; 9],
            28,
            Some(test_detail(0, 600, 120)),
            240,
            150,
            false,
        );
        assert_eq!(narrow.items.len(), 9);
        assert!(narrow.detail_note.is_none());
        assert_eq!(narrow.detail_gloss, None);
        for (index, item) in narrow.items.iter().enumerate() {
            assert_eq!(narrow.hit(item.left, item.top), Some(CandidateAction::Select(index)));
        }
        let bar = narrow.detail_bar.expect("footer still present");
        assert_eq!(narrow.hit(bar.left + 1, bar.top + 2), Some(CandidateAction::Select(0)));

        // Expanded candidates wrap as single-line cells, while one detail bar
        // stays below the last candidate row and reserves its own height.
        let expanded = layout_with_detail(
            100,
            &[140; 20],
            28,
            Some(test_detail(3, 60, 50)),
            700,
            400,
            true,
        );
        assert!(expanded.items.len() > 9);
        assert!(expanded.height <= 400);
        for (index, item) in expanded.items.iter().enumerate() {
            assert_eq!(item.bottom - item.top, 28);
            assert_eq!(expanded.hit(item.left, item.top), Some(CandidateAction::Select(index)));
        }
        let last_bottom = expanded.items.iter().map(|item| item.bottom).max().unwrap();
        let bar = expanded.detail_bar.expect("expanded footer");
        assert_eq!(bar.top, last_bottom);
        assert_eq!(expanded.height, bar.bottom + 1);
        assert_eq!(bar.left, 1);
        assert_eq!(bar.right, expanded.width - 1);
        let note = expanded.detail_note.expect("expanded annotation slot");
        assert!(note.left >= bar.left && note.right <= bar.right);
        assert_eq!(expanded.hit(center(note).0, center(note).1), Some(CandidateAction::Gloss(3)));
    }

    #[test]
    fn selected_detail_bar_keeps_full_candidate_width_and_draws_footer() {
        let items = vec!["1. 中华人民共和国".into(), "2. 尼".into()];
        let annotations = vec!["People's Republic of China (PRC)".into(), "nun".into()];
        let (plain, noted) = unsafe {
            let hdc = GetDC(None);
            let plain = CandUi {
                code: "kwwl".into(),
                items: items.clone(),
                ..CandUi::default()
            };
            let noted = CandUi {
                code: "kwwl".into(),
                items: items.clone(),
                annotations: annotations.clone(),
                selected: 0,
                ..CandUi::default()
            };
            let frames = (
                measure_popup(hdc, &plain, 96, (1920, 1040)),
                measure_popup(hdc, &noted, 96, (1920, 1040)),
            );
            ReleaseDC(None, hdc);
            frames
        };
        // Even the very long Chinese candidate keeps its measured width: the
        // English gloss moved to the footer instead of taking cell width.
        assert_eq!(noted.items, plain.items);
        assert_eq!(noted.items[0].right - noted.items[0].left, plain.items[0].right - plain.items[0].left);
        for (index, item) in noted.items.iter().enumerate() {
            assert_eq!(
                noted.hit(item.left + 1, item.top + 1),
                Some(CandidateAction::Select(index))
            );
        }
        let bar = noted.detail_bar.unwrap();
        assert_eq!(bar.top, noted.items[0].bottom);
        let note = noted.detail_note.unwrap();
        assert_eq!(noted.hit(note.left + 1, note.top + 1), Some(CandidateAction::Gloss(0)));

        let ui = CandUi {
            visible: true,
            code: "kwwl".into(),
            items,
            annotations,
            selected: 0,
            layout: noted,
            ..CandUi::default()
        };
        let item = ui.layout.items[0];
        assert_eq!(
            unsafe { frame_pixel(&ui, item.left + 2, item.top + 2) },
            ui_theme::palette_for(false).accent_soft.colorref(),
            "selection still highlights the top-row candidate"
        );
        let bar = ui.layout.detail_bar.unwrap();
        assert_eq!(
            unsafe { frame_pixel(&ui, bar.left + 2, bar.top + 3) },
            ui_theme::palette_for(false).surface_alt.colorref(),
            "the selected detail bar has its own footer surface"
        );
    }

    #[test]
    fn long_cc_cedict_gloss_uses_selected_footer_without_squeezing_candidates() {
        let items = vec![
            "1. 中华人民共和国".to_string(),
            "2. 中体倍力".to_string(),
            "3. 哪个位置".to_string(),
            "4. 中华人民共和国".to_string(),
        ];
        let long_gloss = "People's Republic of China (PRC); a very long English \
            dictionary definition that must be ellipsized on its own line";
        let annotations = vec![
            long_gloss.to_string(),
            String::new(),
            String::new(),
            long_gloss.to_string(),
        ];
        for (dpi, bounds) in [(96, (1920, 1040)), (144, (1920, 1080)), (192, (3840, 2160))] {
            let (plain, selected, unannotated, widest_label) = unsafe {
                let hdc = GetDC(None);
                let make = |notes: Vec<String>, selected: usize| CandUi {
                    code: "kwwl".into(),
                    items: items.clone(),
                    annotations: notes,
                    selected,
                    ..CandUi::default()
                };
                let plain = measure_popup(hdc, &make(Vec::new(), 0), dpi, bounds);
                let selected = measure_popup(hdc, &make(annotations.clone(), 0), dpi, bounds);
                let unannotated = measure_popup(hdc, &make(annotations.clone(), 1), dpi, bounds);
                let old = select_candidate_font(hdc, dpi);
                let widest = items
                    .iter()
                    .map(|item| measure(hdc, item).cx + px(16, dpi))
                    .max()
                    .unwrap_or(0);
                restore_font(hdc, old);
                ReleaseDC(None, hdc);
                (plain, selected, unannotated, widest)
            };
            assert!(
                selected.width <= bounds.0,
                "the footer popup fits the work area at {dpi} DPI"
            );
            assert_eq!(selected.items, plain.items);
            assert_eq!(unannotated.items, plain.items);
            assert!(selected.height > plain.height);
            let bar = selected.detail_bar.expect("footer");
            assert!(unannotated.detail_bar.is_some(), "footer height stays stable");
            assert_eq!(bar.top, selected.items.iter().map(|item| item.bottom).max().unwrap());
            assert_eq!(selected.detail_gloss, Some(0));
            assert_eq!(unannotated.detail_gloss, None);
            for item in &selected.items {
                assert!(
                    item.right - item.left <= widest_label,
                    "candidate cells stay at their measured label width"
                );
                assert_eq!(item.bottom - item.top, plain.items[0].bottom - plain.items[0].top);
                assert_eq!(
                    selected.hit(item.left + 1, item.top + 1),
                    Some(CandidateAction::Select(selected.items.iter().position(|rc| rc == item).unwrap()))
                );
            }
            let note = selected.detail_note.expect("annotation slot");
            assert_eq!(selected.hit(center(note).0, center(note).1), Some(CandidateAction::Gloss(0)));
            let placeholder = unannotated.detail_note.expect("placeholder slot");
            assert_eq!(
                unannotated.hit(center(placeholder).0, center(placeholder).1),
                Some(CandidateAction::Select(1))
            );
        }
    }

    #[test]
    fn vertical_layout_stacks_candidates_below_the_header_and_controls() {
        let l = layout_styled(60, &[140, 120, 160], 28, None, 800, 600, false, true, false);
        assert_eq!(l.items.len(), 3);
        assert_eq!(l.header.top, 1);
        assert_eq!(l.buttons.len(), 4);
        for (i, rc) in l.items.iter().enumerate() {
            assert_eq!(rc.top, 29 + i as i32 * 28);
            assert_eq!(rc.bottom - rc.top, 28);
            assert_eq!(l.hit(rc.left + 1, rc.top + 1), Some(CandidateAction::Select(i)));
            assert!(rc.right <= l.width - 1);
        }
        assert!(l.items.windows(2).all(|pair| pair[1].top >= pair[0].bottom));
        assert_eq!(l.height, l.items.last().unwrap().bottom + 1);
        for (rc, action) in &l.buttons {
            assert_eq!(l.hit(rc.left + 1, rc.top + 1), Some(*action));
        }
    }

    #[test]
    fn expanded_can_stay_single_column_or_wrap_as_a_grid() {
        let widths = [120; 12];
        let grid = layout_styled(60, &widths, 28, None, 700, 500, true, false, false);
        let column = layout_styled(60, &widths, 28, None, 700, 500, true, false, true);
        let vertical = layout_styled(60, &widths, 28, None, 700, 500, true, true, false);
        assert!(grid.items.len() > 6);
        assert!(grid.items.iter().skip(1).any(|rc| rc.top == grid.items[0].top));
        for stacked in [&column, &vertical] {
            assert!(stacked.items.len() > 9);
            assert!(stacked.items.windows(2).all(|pair| pair[1].top > pair[0].top));
            for (i, rc) in stacked.items.iter().enumerate() {
                assert_eq!(stacked.hit(rc.left + 1, rc.top + 1), Some(CandidateAction::Select(i)));
            }
        }
    }

    #[test]
    fn configured_font_family_and_size_scale_with_dpi() {
        use windows::Win32::Graphics::Gdi::{GetObjectW, LOGFONTW};
        assert_eq!(font_logical_height(FontRole::Candidate, 0, 11), 13);
        assert_eq!(font_logical_height(FontRole::Annotation, 0, 11), 9);
        assert_eq!(font_logical_height(FontRole::Candidate, 20, 11), 20);
        assert_eq!(font_logical_height(FontRole::Annotation, 20, 11), 16);
        unsafe {
            let hdc = GetDC(None);
            let (old, owned) = select_candidate_font_for(hdc, 192, 1, 20);
            let mut desc = LOGFONTW::default();
            let size = std::mem::size_of::<LOGFONTW>() as i32;
            assert_eq!(GetObjectW(owned.unwrap_or(old), size, Some((&mut desc as *mut LOGFONTW).cast())), size);
            assert_eq!(desc.lfHeight.abs(), px(20, 192));
            let face = String::from_utf16_lossy(&desc.lfFaceName[..desc.lfFaceName.iter().position(|&c| c == 0).unwrap_or(32)]);
            assert_eq!(face, "Microsoft YaHei");
            restore_font(hdc, (old, owned));
            let (old, owned) = select_annotation_font_for(hdc, 192, 4, 20);
            let mut desc = LOGFONTW::default();
            assert_eq!(GetObjectW(owned.unwrap_or(old), size, Some((&mut desc as *mut LOGFONTW).cast())), size);
            assert_eq!(desc.lfHeight.abs(), px(16, 192));
            let face = String::from_utf16_lossy(&desc.lfFaceName[..desc.lfFaceName.iter().position(|&c| c == 0).unwrap_or(32)]);
            assert_eq!(face, "SimHei");
            restore_font(hdc, (old, owned));
            ReleaseDC(None, hdc);
        }
    }

    #[test]
    fn set_style_updates_visible_popup_layout_and_defaults_stay_unchanged() {
        let mut window = CandidateWindow::new();
        let items: Vec<String> = (1..=5).map(|i| format!("{i}. 候选")).collect();
        window.show("ab", &items, 0, Some(caret(100, 100)));
        {
            let ui = window.ui.lock().unwrap();
            assert!(!ui.vertical);
            assert_eq!(ui.layout.items.iter().map(|rc| rc.top).collect::<std::collections::HashSet<_>>().len(), 1);
        }
        window.set_style(2, 18, true, true);
        {
            let ui = window.ui.lock().unwrap();
            assert_eq!(ui.font, 2);
            assert_eq!(ui.font_size, 18);
            assert!(ui.vertical && ui.expand_single_column);
            assert!(ui.layout.items.windows(2).all(|pair| pair[1].top > pair[0].top));
            assert!(ui.layout.height > ui.layout.items[0].bottom);
        }
        window.destroy();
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
            let bar = ui.layout.detail_bar.expect("selected detail bar");
            assert_eq!(bar.top, ui.layout.items[0].bottom);
            assert_eq!(ui.layout.detail_gloss, Some(0));
            assert_eq!(ui.layout.detail_note.is_some(), true);
        }
        // Moving the selection updates which annotation the footer targets.
        window.show_grouped_with_annotations(
            "ni",
            &items,
            1,
            Some(caret(100, 100)),
            vec![false, false],
            notes.clone(),
        );
        assert_eq!(window.ui.lock().unwrap().layout.detail_gloss, Some(1));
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
            assert_eq!(ui.layout.detail_bar, None);
            assert_eq!(ui.layout.detail_gloss, None);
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
