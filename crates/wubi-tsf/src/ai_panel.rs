//! Non-activating popup used by selection translation: the small button that
//! appears next to a selection and the progress/result panel. It only
//! reports clicks to the translation pipeline.

use crate::ui_theme;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_GUI_FONT, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, FW_NORMAL, FillRect, GetDC, GetMonitorInfoW, GetStockObject, HBRUSH, HDC, HGDIOBJ,
    IntersectClipRect, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RestoreDC,
    RoundRect, SRCCOPY, SaveDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HWND_TOPMOST, IDC_HAND, LoadCursorW, MA_NOACTIVATE, RegisterClassExW,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WHEEL_DELTA, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_SETCURSOR, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("WubiReplicaAiPanel");
const GAP: i32 = 6;
const PAD: i32 = 8;
/// Rounded corner radius at 96 DPI.
const CORNER: i32 = 8;
/// The light result row keeps these documented `COLORREF` literals; they are
/// not RGB triples and must stay byte-exact for the pixel contract.
const LIGHT_BUTTON: u32 = 0x00F0_F0F0;
const LIGHT_BUTTON_HOVER: u32 = 0x00FF_EBD9;
const LIGHT_TRACK: u32 = 0x00F2_F2F2;
const LIGHT_TRACK_EDGE: u32 = 0x00E0_E0E0;
const LIGHT_THUMB: u32 = 0x00B8_B8B8;
const TEXT_WIDTH: i32 = 420;
/// Longest result body kept on screen.
const MAX_TEXT_HEIGHT: i32 = 320;
const BUTTON_WIDTH: i32 = 92;
const BUTTON_HEIGHT: i32 = 30;
/// Width of the body scrollbar and the gutter between it and the text.
const SCROLLBAR_WIDTH: i32 = 10;
const SCROLLBAR_GAP: i32 = 4;
/// Shortest thumb that can still be grabbed.
const SCROLLBAR_MIN_THUMB: i32 = 24;
/// One wheel notch advances this many text lines.
const WHEEL_LINES: i32 = 3;
const LINE_HEIGHT: i32 = 22;

/// What the popup currently shows.
///
/// This module is compiled into both the TSF DLL and the AI process; each uses
/// one of the two result kinds, so the unused variants are expected per binary.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The small "翻译" button next to a selection.
    Button,
    /// A translation is running.
    Busy,
    /// A translation arrived; it can be copied or used to replace.
    Result,
    /// A read-only selection (a browser page) offers copy and close only.
    CopyResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Translate,
    Execute(u8),
    Copy,
    Regenerate,
    Stop,
    Close,
}

pub type Handler = Arc<dyn Fn(Action)>;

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

fn px(value: i32, scale: f32) -> i32 {
    ((value as f32 * scale).round() as i32).max(1)
}

#[derive(Default, Clone, Debug)]
struct Layout {
    width: i32,
    height: i32,
    text: RECT,
    note: RECT,
    buttons: Vec<(RECT, Action)>,
    /// Full height of the wrapped body, which may exceed the text viewport.
    content: i32,
    scroll: Option<ScrollBar>,
}

/// Vertical scrollbar of the body: a track, a thumb and the range they map.
#[derive(Clone, Copy, Debug)]
struct ScrollBar {
    track: RECT,
    thumb: RECT,
    /// Pixels of the body hidden above the viewport.
    offset: i32,
    /// Largest offset that still shows the last line.
    max: i32,
    /// Pixels moved per wheel notch.
    step: i32,
}

/// How far the body may be scrolled before its last line leaves the viewport.
fn max_offset(content: i32, view: i32) -> i32 {
    (content - view).max(0)
}

/// Thumb position inside the track for a given body offset.
fn thumb_rect(track: RECT, content: i32, view: i32, offset: i32, scale: f32) -> RECT {
    let track_h = (track.bottom - track.top).max(1);
    let content = content.max(1);
    let view = view.clamp(1, content);
    let min = px(SCROLLBAR_MIN_THUMB, scale).min(track_h);
    let proportional = (track_h as i64 * view as i64 / content as i64) as i32;
    let thumb_h = proportional.clamp(min, track_h);
    let travel = track_h - thumb_h;
    let max = max_offset(content, view);
    let top = if max > 0 {
        (travel as i64 * offset.clamp(0, max) as i64 / max as i64) as i32
    } else {
        0
    };
    rect(
        track.left,
        track.top + top,
        track.right,
        track.top + top + thumb_h,
    )
}

/// Body offset for a thumb dragged to `pos` pixels below the top of the track.
fn offset_for_thumb(track_h: i32, thumb_h: i32, pos: i32, max: i32) -> i32 {
    let travel = (track_h - thumb_h).max(0);
    if travel == 0 || max <= 0 {
        return 0;
    }
    (pos.clamp(0, travel) as i64 * max as i64 / travel as i64) as i32
}

/// Wrapping width of the body, identical whether or not the scrollbar shows.
fn text_area_width(scale: f32) -> i32 {
    px(TEXT_WIDTH, scale)
        - 2 * px(PAD, scale)
        - px(SCROLLBAR_WIDTH, scale)
        - px(SCROLLBAR_GAP, scale)
}

fn label(mode: Mode, action: Action) -> &'static str {
    match (mode, action) {
        (Mode::Button, Action::Translate) => "翻译",
        (_, Action::Translate) => "翻译",
        (_, Action::Execute(_)) => "指令",
        (_, Action::Copy) => "复制",
        (_, Action::Regenerate) => "重新生成",
        (_, Action::Stop) => "停止",
        (_, Action::Close) => "关闭",
    }
}

/// One geometry definition for drawing and hit testing.
#[cfg(test)]
fn layout(mode: Mode, content_height: i32, scale: f32) -> Layout {
    layout_at(mode, content_height, 0, scale)
}

/// Same, with the body already scrolled by `offset` pixels.
fn layout_at(mode: Mode, content_height: i32, offset: i32, scale: f32) -> Layout {
    let pad = px(PAD, scale);
    let button = px(BUTTON_HEIGHT, scale);
    match mode {
        Mode::Button => {
            let width = px(88, scale);
            Layout {
                width,
                height: button,
                buttons: vec![(rect(0, 0, width, button), Action::Translate)],
                ..Layout::default()
            }
        }
        Mode::Busy | Mode::Result | Mode::CopyResult => {
            let width = px(TEXT_WIDTH, scale);
            let button_width = px(BUTTON_WIDTH, scale);
            let content = content_height.max(1);
            let view = content.clamp(px(20, scale), px(MAX_TEXT_HEIGHT, scale));
            let max = max_offset(content, view);
            let offset = offset.clamp(0, max);
            let top = 1 + pad;
            let right = width - pad;
            // The scrollbar only exists when the body does not fit, and it
            // never overlaps the body or the fixed button row.
            let (text_right, scroll) = if max > 0 {
                let track = rect(right - px(SCROLLBAR_WIDTH, scale), top, right, top + view);
                (
                    track.left - px(SCROLLBAR_GAP, scale),
                    Some(ScrollBar {
                        track,
                        thumb: thumb_rect(track, content, view, offset, scale),
                        offset,
                        max,
                        step: px(LINE_HEIGHT, scale) * WHEEL_LINES,
                    }),
                )
            } else {
                (right, None)
            };
            let text_rect = rect(pad, top, text_right, top + view);
            let row_top = text_rect.bottom + pad;
            let row_bottom = row_top + button;
            let actions: &[Action] = match mode {
                Mode::Busy => &[Action::Stop, Action::Close],
                Mode::CopyResult => &[Action::Copy, Action::Close],
                _ => &[Action::Copy, Action::Regenerate, Action::Close],
            };
            let gap = px(6, scale);
            let count = actions.len() as i32;
            let start = (width - pad - count * button_width - (count - 1) * gap).max(pad);
            let mut buttons = Vec::with_capacity(actions.len());
            for (index, action) in actions.iter().enumerate() {
                let x = start + index as i32 * (button_width + gap);
                buttons.push((rect(x, row_top, x + button_width, row_bottom), *action));
            }
            Layout {
                width,
                height: row_bottom + pad,
                text: text_rect,
                note: rect(pad, row_top, (start - gap).max(pad), row_bottom),
                buttons,
                content,
                scroll,
            }
        }
    }
}

impl Layout {
    fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.buttons
            .iter()
            .find(|(rc, _)| contains(rc, x, y))
            .map(|(_, action)| *action)
    }

    /// True when `x, y` lands on the scrollbar track.
    fn scroll_hit(&self, x: i32, y: i32) -> Option<ScrollBar> {
        self.scroll.filter(|bar| contains(&bar.track, x, y))
    }
}

/// Prefer below the anchor, flip above when the work area is tight, then clamp.
fn place(anchor: RECT, width: i32, height: i32, work: Option<RECT>) -> (i32, i32) {
    let Some(work) = work else {
        return (anchor.left, anchor.bottom + GAP);
    };
    let below = anchor.bottom + GAP;
    let above = anchor.top - GAP - height;
    let fits_below = below + height <= work.bottom;
    let fits_above = above >= work.top;
    let y = if fits_below || !fits_above {
        below
    } else {
        above
    };
    let x = anchor.left.min(work.right - width).max(work.left);
    let y = y.min(work.bottom - height).max(work.top);
    (x, y)
}

fn work_area(anchor: RECT) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}

fn screen_scale() -> f32 {
    use windows::Win32::Graphics::Gdi::{GetDeviceCaps, LOGPIXELSY};
    unsafe {
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        ReleaseDC(None, hdc);
        if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
    }
}

struct Ui {
    visible: bool,
    mode: Mode,
    text: String,
    note: String,
    scale: f32,
    /// Appearance resolved when the panel was shown.
    dark: bool,
    anchor: RECT,
    layout: Layout,
    /// Full height of the wrapped body.
    content: i32,
    /// Body pixels hidden above the viewport.
    offset: i32,
    /// Grab distance inside the thumb while it is being dragged.
    drag: Option<i32>,
    hover: Option<Action>,
    pressed: Option<(u64, Action)>,
    generation: u64,
    handler: Option<Handler>,
    command_names: Vec<String>,
}

impl Ui {
    /// Move the body to `offset`, clamped to the current range, and rebuild
    /// the geometry that depends on it (thumb position only).
    fn set_offset(&mut self, offset: i32) {
        let max = self.layout.scroll.map(|bar| bar.max).unwrap_or(0);
        self.offset = offset.clamp(0, max);
        self.layout = layout_at(self.mode, self.content, self.offset, self.scale);
    }

    /// One wheel or keyboard step; returns whether anything moved.
    fn scroll_by(&mut self, delta: i32) -> bool {
        if self.layout.scroll.is_none() {
            return false;
        }
        let before = self.offset;
        self.set_offset(self.offset.saturating_add(delta));
        self.offset != before
    }

    /// Drag the thumb so its grabbed point follows the cursor at `y`.
    fn drag_to(&mut self, y: i32) {
        let Some(grab) = self.drag else {
            return;
        };
        let Some(bar) = self.layout.scroll else {
            return;
        };
        let track_h = bar.track.bottom - bar.track.top;
        let thumb_h = bar.thumb.bottom - bar.thumb.top;
        let pos = (y - grab - bar.track.top).clamp(0, (track_h - thumb_h).max(0));
        self.set_offset(offset_for_thumb(track_h, thumb_h, pos, bar.max));
    }

    /// Set the hovered action and return the button rects whose appearance
    /// changed. Hover never repaints the body, the note or the scrollbar.
    fn set_hover(&mut self, next: Option<Action>) -> Vec<RECT> {
        if self.hover == next {
            return Vec::new();
        }
        let old = std::mem::replace(&mut self.hover, next);
        [old, next]
            .into_iter()
            .flatten()
            .filter_map(|action| {
                self.layout
                    .buttons
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rc, _)| *rc)
            })
            .collect()
    }
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            visible: false,
            mode: Mode::Button,
            text: String::new(),
            note: String::new(),
            scale: 1.0,
            dark: false,
            anchor: RECT::default(),
            layout: Layout::default(),
            content: 0,
            offset: 0,
            drag: None,
            hover: None,
            pressed: None,
            generation: 0,
            handler: None,
            command_names: Vec::new(),
        }
    }
}

static CLASS_ONCE: OnceLock<bool> = OnceLock::new();

fn ensure_class() -> bool {
    *CLASS_ONCE.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(panel_proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

unsafe fn fill(hdc: HDC, rc: &RECT, color: u32) {
    let brush: HBRUSH = CreateSolidBrush(COLORREF(color));
    FillRect(hdc, rc, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn text(hdc: HDC, value: &str, mut rc: RECT, color: u32, format: DRAW_TEXT_FORMAT) {
    SetTextColor(hdc, COLORREF(color));
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    DrawTextW(hdc, &mut wide, &mut rc, format);
}

unsafe fn select_font(hdc: HDC, scale: f32) -> (HGDIOBJ, Option<HGDIOBJ>) {
    let font = CreateFontW(
        -px(15, scale),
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
    if font.is_invalid() {
        (SelectObject(hdc, GetStockObject(DEFAULT_GUI_FONT)), None)
    } else {
        let owned = HGDIOBJ(font.0);
        (SelectObject(hdc, owned), Some(owned))
    }
}

unsafe fn restore_font(hdc: HDC, (old, owned): (HGDIOBJ, Option<HGDIOBJ>)) {
    SelectObject(hdc, old);
    if let Some(font) = owned {
        let _ = DeleteObject(font);
    }
}

/// Height of `value` wrapped to `width`, measured with the panel font.
unsafe fn text_height(value: &str, width: i32, scale: f32) -> i32 {
    if value.is_empty() {
        return px(20, scale);
    }
    let hdc = GetDC(None);
    let font = select_font(hdc, scale);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: width.max(1),
        bottom: 0,
    };
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    DrawTextW(
        hdc,
        &mut wide,
        &mut rc,
        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
    );
    restore_font(hdc, font);
    ReleaseDC(None, hdc);
    (rc.bottom - rc.top).max(1)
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

/// Draw the complete frame into `hdc`. The caller paints the whole frame into
/// an offscreen buffer, so repainting one button never flashes the background.
unsafe fn paint_frame(hdc: HDC, rc: RECT, ui: &Ui) {
    let p = ui_theme::palette_for(ui.dark);
    let radius = px(CORNER, ui.scale);
    // The canvas ring is clipped away by the rounded window region; keeping
    // the outline inside the surface gives it a crisp edge.
    fill(hdc, &rc, p.canvas.colorref());
    round_fill(hdc, rc, radius, p.surface.colorref());
    if !ui.visible {
        return;
    }
    let old_font = select_font(hdc, ui.scale);
    let _ = SetBkMode(hdc, TRANSPARENT);
    match ui.mode {
        Mode::Button => {
            // The selection button is the primary action: a jade pill that
            // stays legible on any page behind it.
            for (rc, action) in &ui.layout.buttons {
                let fill_color = if ui.hover == Some(*action) {
                    p.accent_hover
                } else {
                    p.accent
                };
                round_fill(hdc, *rc, radius, fill_color.colorref());
                text(
                    hdc,
                    match action {
                        Action::Translate if !ui.text.is_empty() => ui.text.as_str(),
                        Action::Execute(index) => ui.command_names.get(*index as usize).map(String::as_str).unwrap_or("指令"),
                        _ => label(ui.mode, *action),
                    },
                    *rc,
                    0x00FF_FFFF,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CENTER,
                );
            }
        }
        Mode::Busy | Mode::Result | Mode::CopyResult => {
            // Only the body scrolls; buttons and the note never move.
            let body = ui.layout.text;
            let mut full = body;
            if let Some(bar) = ui.layout.scroll {
                full.top -= bar.offset;
            }
            full.bottom = full.top + ui.layout.content.max(1);
            let saved = SaveDC(hdc);
            let _ = IntersectClipRect(hdc, body.left, body.top, body.right, body.bottom);
            text(
                hdc,
                &ui.text,
                full,
                p.text.colorref(),
                DT_WORDBREAK | DT_NOPREFIX,
            );
            if saved != 0 {
                let _ = RestoreDC(hdc, saved);
            }
            if let Some(bar) = ui.layout.scroll {
                // The light appearance keeps the documented neutral scrollbar.
                let (track, line, thumb) = if ui.dark {
                    (
                        p.surface_alt.colorref(),
                        p.border.colorref(),
                        p.border_strong.colorref(),
                    )
                } else {
                    (LIGHT_TRACK, LIGHT_TRACK_EDGE, LIGHT_THUMB)
                };
                fill(hdc, &bar.track, track);
                fill(
                    hdc,
                    &rect(
                        bar.track.left,
                        bar.track.top,
                        bar.track.left + 1,
                        bar.track.bottom,
                    ),
                    line,
                );
                round_fill(hdc, bar.thumb, px(SCROLLBAR_WIDTH, ui.scale) / 2, thumb);
            }
            if !ui.note.is_empty() && ui.layout.note.right > ui.layout.note.left {
                text(
                    hdc,
                    &ui.note,
                    ui.layout.note,
                    p.accent_text.colorref(),
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_LEFT,
                );
            }
            for (rc, action) in &ui.layout.buttons {
                let fill_color = if ui.dark {
                    if ui.hover == Some(*action) {
                        p.accent_soft.colorref()
                    } else {
                        p.surface_alt.colorref()
                    }
                } else if ui.hover == Some(*action) {
                    LIGHT_BUTTON_HOVER
                } else {
                    LIGHT_BUTTON
                };
                round_fill(hdc, *rc, px(6, ui.scale), fill_color);
                round_outline(hdc, *rc, px(6, ui.scale), p.border.colorref());
                text(
                    hdc,
                    label(ui.mode, *action),
                    *rc,
                    p.text.colorref(),
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CENTER,
                );
            }
        }
    }
    round_outline(hdc, rc, radius, p.border_strong.colorref());
    restore_font(hdc, old_font);
}

/// Double-buffered paint: compose the frame off screen, then copy only the
/// slice the system asked for. A hover change invalidates two small button
/// rects, so those are the only pixels that reach the screen.
unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let empty = ps.rcPaint.right <= ps.rcPaint.left || ps.rcPaint.bottom <= ps.rcPaint.top;
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<Ui>;
    if !empty && !raw.is_null() && rc.right > 0 && rc.bottom > 0 {
        if let Ok(ui) = (*raw).lock() {
            let mem = CreateCompatibleDC(Some(hdc));
            if mem.is_invalid() {
                paint_frame(hdc, rc, &ui);
            } else {
                let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
                if bmp.is_invalid() {
                    paint_frame(hdc, rc, &ui);
                } else {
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
                }
                let _ = DeleteDC(mem);
            }
        }
    }
    let _ = EndPaint(hwnd, &ps);
}

/// Clear the panel contents before hiding the native window.
fn clear(ui: &mut Ui) {
    ui.visible = false;
    ui.hover = None;
    ui.pressed = None;
    ui.drag = None;
    ui.offset = 0;
    ui.content = 0;
    ui.text.clear();
    ui.note.clear();
}

unsafe fn hide_window(hwnd: HWND) {
    let _ = ShowWindow(hwnd, SW_HIDE);
}

/// Signed screen point carried by mouse messages.
fn point_of(lparam: LPARAM) -> POINT {
    POINT {
        x: lparam.0 as u16 as i16 as i32,
        y: (lparam.0 >> 16) as u16 as i16 as i32,
    }
}

/// Bounded repaint requested by one input message.
#[derive(Default)]
struct Redraw {
    /// The body or the thumb moved, so the whole panel needs painting.
    all: bool,
    /// Button rects whose hover appearance changed.
    rects: Vec<RECT>,
}

unsafe fn repaint(hwnd: HWND, redraw: &Redraw) {
    if redraw.all {
        let _ = InvalidateRect(Some(hwnd), None, false);
        return;
    }
    for rc in &redraw.rects {
        let _ = InvalidateRect(Some(hwnd), Some(rc), false);
    }
}

unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The buffered paint covers every pixel it invalidates, so erasing the
        // background here would only show a flash of white.
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<Ui>;
            let over_button =
                !raw.is_null() && (*raw).lock().map(|ui| ui.hover.is_some()).unwrap_or(false);
            if over_button {
                let _ = SetCursor(Some(LoadCursorW(None, IDC_HAND).unwrap_or_default()));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEWHEEL => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<Ui>;
            if raw.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            // The wheel reaches an inactive popup only while the pointer is
            // over it; elsewhere it must keep scrolling the document.
            let mut at = point_of(lparam);
            let mut client = RECT::default();
            if !ScreenToClient(hwnd, &mut at).as_bool()
                || GetClientRect(hwnd, &mut client).is_err()
                || !contains(&client, at.x, at.y)
            {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            let handled = {
                let Ok(mut ui) = (*raw).lock() else {
                    return LRESULT(0);
                };
                if !ui.visible {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let Some(bar) = ui.layout.scroll else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                // Forward rotation moves up; partial notches move less.
                let amount = -(delta as i64 * bar.step as i64 / WHEEL_DELTA as i64) as i32;
                amount != 0 && ui.scroll_by(amount)
            };
            if handled {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<Ui>;
            if raw.is_null() {
                return LRESULT(0);
            }
            // Never call the translation pipeline with this mutex held, and
            // never take or release capture while holding it.
            let (callback, capture, release, redraw) = {
                let Ok(mut ui) = (*raw).lock() else {
                    return LRESULT(0);
                };
                if !ui.visible && msg != WM_CAPTURECHANGED {
                    return LRESULT(0);
                }
                let at = point_of(lparam);
                let (x, y) = (at.x, at.y);
                let hit = ui.layout.hit(x, y);
                let mut capture = false;
                let mut release = false;
                let mut redraw = Redraw::default();
                let action = match msg {
                    WM_MOUSEMOVE => {
                        if ui.drag.is_some() {
                            // A drag keeps steering even outside the panel.
                            let before = ui.offset;
                            ui.drag_to(y);
                            redraw.all = ui.offset != before;
                        } else {
                            // Repeated moves over the same spot repaint nothing.
                            redraw.rects.extend(ui.set_hover(hit));
                            let mut tracking = TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            let _ = TrackMouseEvent(&mut tracking);
                        }
                        None
                    }
                    WM_MOUSELEAVE => {
                        redraw.rects.extend(ui.set_hover(None));
                        if ui.drag.is_none() {
                            ui.pressed = None;
                        }
                        None
                    }
                    WM_LBUTTONDOWN => {
                        if let Some(bar) = ui.layout.scroll_hit(x, y) {
                            let before = ui.offset;
                            let thumb_h = bar.thumb.bottom - bar.thumb.top;
                            if contains(&bar.thumb, x, y) {
                                ui.drag = Some(y - bar.thumb.top);
                            } else {
                                // Track click: centre the thumb on the cursor.
                                ui.drag = Some(thumb_h / 2);
                                ui.drag_to(y);
                            }
                            ui.pressed = None;
                            redraw.rects.extend(ui.set_hover(None));
                            redraw.all = ui.offset != before;
                            capture = true;
                            None
                        } else {
                            ui.pressed = hit.map(|action| (ui.generation, action));
                            None
                        }
                    }
                    WM_LBUTTONUP => {
                        if ui.drag.take().is_some() {
                            redraw.rects.extend(ui.set_hover(None));
                            release = true;
                            None
                        } else {
                            let pressed = ui.pressed.take();
                            hit.filter(|action| pressed == Some((ui.generation, *action)))
                        }
                    }
                    WM_CAPTURECHANGED => {
                        // Capture lost for any reason: stop the drag cleanly.
                        ui.drag = None;
                        None
                    }
                    _ => None,
                };
                let callback =
                    action.and_then(|action| ui.handler.clone().map(|handler| (handler, action)));
                (callback, capture, release, redraw)
            };
            if capture {
                SetCapture(hwnd);
            }
            if release {
                let _ = ReleaseCapture();
            }
            repaint(hwnd, &redraw);
            if let Some((handler, action)) = callback {
                handler(action);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Mutex<Ui>;
            if !raw.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Arc::from_raw(raw));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Rounded window region, consistent with the frame outline.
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

/// Owned by the TSF thread, like the candidate and status windows.
pub struct Panel {
    hwnd: isize,
    ui: Arc<Mutex<Ui>>,
}

impl Panel {
    pub fn new() -> Self {
        Self {
            hwnd: 0,
            ui: Arc::new(Mutex::new(Ui::default())),
        }
    }

    pub fn set_handler(&mut self, handler: Handler) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).handler = Some(handler);
    }

    pub fn mode(&self) -> Option<Mode> {
        let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.visible.then_some(ui.mode)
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
        }
        .ok()?;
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

    fn show(&mut self, mode: Mode, text: &str, note: &str, anchor: RECT) {
        let Some(hwnd) = self.ensure() else {
            return;
        };
        // Popup shows are not a key or paint path; this reads the saved
        // appearance at most once every couple of seconds.
        ui_theme::refresh_if_stale();
        let scale = screen_scale();
        // Measure at the width the body has when the scrollbar is visible, so
        // turning the scrollbar on never re-wraps or clips the text.
        let content = unsafe { text_height(text, text_area_width(scale), scale) };
        let mut layout = layout_at(mode, content, 0, scale);
        let (width, height) = (layout.width, layout.height);
        let (x, y) = place(anchor, width, height, work_area(anchor));
        {
            let Ok(mut ui) = self.ui.lock() else {
                return;
            };
            // A status note for the same translation keeps the body where the
            // user scrolled it; a new translation starts at the top.
            let keep = ui.visible
                && ui.mode == mode
                && matches!(mode, Mode::Result | Mode::CopyResult)
                && ui.text == text;
            let offset = if keep { ui.offset } else { 0 };
            let max = layout.scroll.map(|bar| bar.max).unwrap_or(0);
            let offset = offset.clamp(0, max);
            layout = layout_at(mode, content, offset, scale);
            ui.visible = true;
            ui.mode = mode;
            ui.text = text.to_owned();
            ui.note = note.to_owned();
            ui.scale = scale;
            // The AI tool surface deliberately stays light and predictable.
            ui.dark = false;
            ui.anchor = anchor;
            ui.content = content;
            ui.offset = offset;
            ui.drag = None;
            ui.generation = ui.generation.wrapping_add(1);
            ui.hover = None;
            ui.pressed = None;
            ui.layout = layout;
        }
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
            round_region(hwnd, width, height, px(CORNER, scale));
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub fn show_button(&mut self, anchor: RECT) {
        self.show_tools(&[], anchor);
    }

    /// Show translation plus every enabled catalog command in one light tool grid.
    pub fn show_tools(&mut self, commands: &[String], anchor: RECT) {
        self.tool_grid(commands, anchor, "");
    }

    pub fn show_copied_translation(&mut self, anchor: RECT) {
        self.tool_grid(&[], anchor, "翻译已复制文本");
    }

    fn tool_grid(&mut self, commands: &[String], anchor: RECT, caption: &str) {
        self.show(Mode::Button, caption, "", anchor);
        let scale = screen_scale();
        let button = px(BUTTON_HEIGHT, scale);
        let gap = px(4, scale);
        let item = px(if caption.is_empty() { 92 } else { 150 }, scale);
        let count = 1 + commands.len().min(u8::MAX as usize);
        let columns = count.min(4);
        let rows = count.div_ceil(columns);
        let width = columns as i32 * item + (columns as i32 - 1) * gap;
        let height = rows as i32 * button + (rows as i32 - 1) * gap;
        let Some(hwnd) = (self.hwnd != 0).then_some(HWND(self.hwnd as *mut c_void)) else { return; };
        let (x, y) = place(anchor, width, height, work_area(anchor));
        if let Ok(mut ui) = self.ui.lock() {
            ui.command_names = commands.iter().take(u8::MAX as usize).cloned().collect();
            ui.layout.width = width;
            ui.layout.height = height;
            ui.layout.buttons.clear();
            for position in 0..count {
                let left = (position % columns) as i32 * (item + gap);
                let top = (position / columns) as i32 * (button + gap);
                let action = if position == 0 { Action::Translate } else { Action::Execute((position - 1) as u8) };
                ui.layout.buttons.push((rect(left, top, left + item, top + button), action));
            }
        }
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            round_region(hwnd, width, height, px(CORNER, scale));
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub fn show_busy(&mut self, anchor: RECT) {
        self.show(Mode::Busy, "正在生成…", "", anchor);
    }

    #[allow(dead_code)]
    pub fn show_result(&mut self, text: &str, note: &str, anchor: RECT) {
        self.show(Mode::Result, text, note, anchor);
    }

    /// A result that can only be copied: the selection is not ours to replace.
    #[allow(dead_code)]
    pub fn show_copy_result(&mut self, text: &str, note: &str, anchor: RECT) {
        self.show(Mode::CopyResult, text, note, anchor);
    }

    pub fn hide(&mut self) {
        if self.hwnd == 0 {
            return;
        }
        let hwnd = HWND(self.hwnd as *mut c_void);
        let dragging = {
            let Ok(mut ui) = self.ui.lock() else {
                return;
            };
            let dragging = ui.drag.take().is_some();
            clear(&mut ui);
            dragging
        };
        unsafe {
            if dragging {
                let _ = ReleaseCapture();
            }
            hide_window(hwnd);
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

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> Option<HWND> {
        (self.hwnd != 0).then(|| HWND(self.hwnd as *mut c_void))
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::UpdateWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SendMessageW};

    fn pos(x: i32, y: i32) -> LPARAM {
        LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize)
    }

    #[test]
    fn layout_keeps_text_and_buttons_inside_the_window() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for mode in [Mode::Button, Mode::Busy, Mode::Result, Mode::CopyResult] {
                for text_height in [0, px(20, scale), px(MAX_TEXT_HEIGHT * 2, scale)] {
                    let out = layout(mode, text_height, scale);
                    assert!(out.width > 2 && out.height > 2);
                    for (rc, _) in &out.buttons {
                        assert!(rc.left >= 0 && rc.top >= 0, "{mode:?} {rc:?}");
                        assert!(rc.right <= out.width, "{mode:?} {rc:?}");
                        assert!(rc.bottom <= out.height, "{mode:?} {rc:?}");
                        assert!(rc.right - rc.left > 0 && rc.bottom - rc.top > 0);
                    }
                    for (index, (a, _)) in out.buttons.iter().enumerate() {
                        for (b, _) in out.buttons.iter().skip(index + 1) {
                            assert!(
                                a.right <= b.left
                                    || b.right <= a.left
                                    || a.bottom <= b.top
                                    || b.bottom <= a.top,
                                "overlapping buttons in {mode:?}"
                            );
                        }
                    }
                    if matches!(mode, Mode::Busy | Mode::Result | Mode::CopyResult) {
                        assert!(out.text.right > out.text.left);
                        assert!(out.text.bottom <= out.height);
                        assert!(out.buttons.iter().all(|(rc, _)| rc.top >= out.text.bottom));
                        assert_eq!(
                            out.hit(out.text.left, out.text.top),
                            None,
                            "text is not a button"
                        );
                    }
                }
            }
            // Results are copy-only with explicit regeneration; they never edit the host.
            let result = layout(Mode::Result, px(20, scale), scale);
            let actions: Vec<Action> = result.buttons.iter().map(|(_, action)| *action).collect();
            assert_eq!(actions, [Action::Copy, Action::Regenerate, Action::Close]);
            // A browser page result offers no write-back.
            let page = layout(Mode::CopyResult, px(20, scale), scale);
            let page_actions: Vec<Action> =
                page.buttons.iter().map(|(_, action)| *action).collect();
            assert_eq!(page_actions, [Action::Copy, Action::Close]);
            assert_eq!(label(Mode::Button, Action::Translate), "翻译");
        }
    }

    #[test]
    fn placement_prefers_below_then_flips_and_clamps() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let anchor = RECT {
            left: 100,
            top: 200,
            right: 300,
            bottom: 220,
        };
        assert_eq!(place(anchor, 200, 100, Some(work)), (100, 226));
        // Near the bottom edge the panel flips above the anchor.
        let low = RECT {
            left: 100,
            top: 1000,
            right: 300,
            bottom: 1020,
        };
        assert_eq!(place(low, 200, 100, Some(work)), (100, 894));
        // Right edge clamps; a work area smaller than the panel still starts inside.
        let right = RECT {
            left: 1850,
            top: 200,
            right: 1900,
            bottom: 220,
        };
        assert_eq!(place(right, 200, 100, Some(work)), (1720, 226));
        let tiny = RECT {
            left: 0,
            top: 0,
            right: 80,
            bottom: 60,
        };
        assert_eq!(place(anchor, 200, 100, Some(tiny)), (0, 0));
        assert_eq!(place(anchor, 200, 100, None), (100, 226));
    }

    #[test]
    fn native_panel_never_activates_and_dispatches_one_click() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus};
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetForegroundWindow};

        let mut panel = Panel::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&calls);
        panel.set_handler(Arc::new(move |action| {
            captured.lock().unwrap().push(action)
        }));
        let focus = unsafe { GetFocus() };
        let anchor = RECT {
            left: 100,
            top: 100,
            right: 200,
            bottom: 120,
        };
        panel.show_button(anchor);
        let hwnd = panel.hwnd().expect("create panel");
        unsafe {
            assert_ne!(
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize,
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0,
                MA_NOACTIVATE as isize
            );
            let (rect, _) = panel.ui.lock().unwrap().layout.buttons[0];
            let center = pos((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
            // A stray release cannot click, and a down/up pair clicks once.
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(center));
            assert!(calls.lock().unwrap().is_empty());
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(center));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(center));
            assert_eq!(*calls.lock().unwrap(), [Action::Translate]);
            panel.show_tools(&["纠错".into(), "摘要".into(), "回复".into(), "续写".into()], anchor);
            let (last, _) = panel.ui.lock().unwrap().layout.buttons[4];
            assert!(last.top >= rect.bottom);
            let point = pos((last.left + last.right) / 2, (last.top + last.bottom) / 2);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(point));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(point));
            assert_eq!(*calls.lock().unwrap(), [Action::Translate, Action::Execute(3)]);
            assert_eq!(panel.mode(), Some(Mode::Button));
            calls.lock().unwrap().clear();

            assert_eq!(GetCapture(), HWND::default());
            panel.hide();
            assert!(!IsWindowVisible(hwnd).as_bool());
            panel.show_result("示例译文", "已复制", anchor);
            assert_eq!(panel.mode(), Some(Mode::Result));
            assert_eq!(panel.ui.lock().unwrap().note, "已复制");
            panel.hide();
            assert_eq!(panel.mode(), None);
            panel.destroy();
            assert_eq!(GetFocus(), focus);
            // Tests in this binary run in parallel and one of them focuses its
            // own EDIT, which moves the shared foreground window. The property
            // this panel owns is that it never becomes the foreground window.
            assert_ne!(GetForegroundWindow(), hwnd);
        }
    }

    fn wheel(delta: i32) -> WPARAM {
        WPARAM(((delta as u16 as u32) << 16) as usize)
    }

    /// Screen point of a client coordinate, as a mouse message carries it.
    fn screen_point(hwnd: HWND, x: i32, y: i32) -> LPARAM {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
        pos(rc.left + x, rc.top + y)
    }

    fn window_rect(hwnd: HWND) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
        rc
    }

    /// Render one complete frame into a memory DC and read back one pixel,
    /// which is exactly what the buffered paint copies to the screen.
    unsafe fn frame_pixel(ui: &Ui, x: i32, y: i32) -> u32 {
        use windows::Win32::Graphics::Gdi::{
            CLR_INVALID, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetPixel,
        };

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
    fn hover_repaints_only_the_button_it_touches() {
        use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};

        let mut panel = Panel::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&calls);
        panel.set_handler(Arc::new(move |action| {
            captured.lock().unwrap().push(action)
        }));
        let anchor = RECT {
            left: 80,
            top: 120,
            right: 220,
            bottom: 140,
        };
        panel.show_result("示例译文", "", anchor);
        let hwnd = panel.hwnd().expect("create panel");
        let (copy, replace, text) = {
            let ui = panel.ui.lock().unwrap();
            (
                ui.layout.buttons[0].0,
                ui.layout.buttons[1].0,
                ui.layout.text,
            )
        };
        let center = |rc: RECT| pos((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
        let mut update = RECT::default();
        unsafe {
            assert_eq!(
                SendMessageW(hwnd, WM_ERASEBKGND, None, None).0,
                1,
                "the buffered paint owns the background"
            );

            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(center(copy)));
            assert!(GetUpdateRect(hwnd, Some(&mut update), false).as_bool());
            assert_eq!(update, copy, "hovering repaints just that button");
            assert!(update.top >= text.bottom, "hover never repaints the body");

            // The same spot again changes nothing, so it asks for no paint.
            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(center(copy)));
            assert!(!GetUpdateRect(hwnd, Some(&mut update), false).as_bool());

            // Leaving for the body clears the highlight locally.
            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                None,
                Some(pos(text.left + 4, text.top + 4)),
            );
            assert!(GetUpdateRect(hwnd, Some(&mut update), false).as_bool());
            assert_eq!(update, copy);

            // Moving between buttons repaints only the button row.
            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(center(replace)));
            assert!(GetUpdateRect(hwnd, Some(&mut update), false).as_bool());
            assert_eq!(update, replace);

            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(center(copy)));
            assert!(GetUpdateRect(hwnd, Some(&mut update), false).as_bool());
            assert_eq!(
                update,
                RECT {
                    left: copy.left,
                    top: copy.top,
                    right: replace.right,
                    bottom: copy.bottom
                },
                "a crossing between neighbours stays in the button row"
            );
            assert!(update.top >= text.bottom);

            // Hover repaints did not disturb click dispatch.
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(center(copy)));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(center(copy)));
            assert_eq!(*calls.lock().unwrap(), [Action::Copy]);
            panel.destroy();
        }
    }

    #[test]
    fn frames_keep_the_scrollbar_and_button_row_fixed() {
        let body = long_text();
        let content = unsafe { text_height(&body, text_area_width(1.0), 1.0) };
        let mut ui = Ui {
            visible: true,
            mode: Mode::Result,
            text: body,
            note: "已复制".to_owned(),
            scale: 1.0,
            layout: layout_at(Mode::Result, content, 0, 1.0),
            content,
            ..Ui::default()
        };
        let bar = ui.layout.scroll.expect("a long body gets a scrollbar");
        let buttons = ui.layout.buttons.clone();
        let (copy_x, copy_y) = (
            buttons[0].0.left + 4,
            (buttons[0].0.top + buttons[0].0.bottom) / 2,
        );
        let (replace_x, replace_y) = (
            buttons[1].0.left + 4,
            (buttons[1].0.top + buttons[1].0.bottom) / 2,
        );
        // The wrapped lines stop well before the right edge of the body.
        let (body_x, body_y) = (ui.layout.text.right - 4, ui.layout.text.top + 4);
        let (thumb_x, thumb_y) = ((bar.thumb.left + bar.thumb.right) / 2, bar.thumb.top + 2);

        assert_eq!(unsafe { frame_pixel(&ui, copy_x, copy_y) }, 0x00F0_F0F0);
        ui.hover = Some(Action::Copy);
        assert_eq!(
            unsafe { frame_pixel(&ui, copy_x, copy_y) },
            0x00FF_EBD9,
            "hover paints only the button under the cursor"
        );
        assert_eq!(
            unsafe { frame_pixel(&ui, replace_x, replace_y) },
            0x00F0_F0F0
        );
        assert_eq!(
            unsafe { frame_pixel(&ui, body_x, body_y) },
            0x00FF_FFFF,
            "hover never touches the body"
        );

        ui.hover = None;
        assert_eq!(
            unsafe { frame_pixel(&ui, thumb_x, thumb_y) },
            0x00B8_B8B8,
            "the thumb starts at the top of the track"
        );
        ui.set_offset(bar.max);
        assert_eq!(
            unsafe { frame_pixel(&ui, copy_x, copy_y) },
            0x00F0_F0F0,
            "the button row stays fixed while the body scrolls"
        );
        assert_eq!(
            unsafe { frame_pixel(&ui, replace_x, replace_y) },
            0x00F0_F0F0
        );
        assert_eq!(
            unsafe { frame_pixel(&ui, thumb_x, thumb_y) },
            0x00F2_F2F2,
            "scrolling moves the thumb off the top of the track"
        );
        let end = ui.layout.scroll.expect("bar");
        assert_eq!(end.offset, bar.max);
        assert_eq!(end.thumb.bottom, end.track.bottom);
        assert_eq!(ui.layout.buttons, buttons);
    }

    #[test]
    fn translate_button_uses_the_jade_accent_in_both_appearances() {
        let mut ui = Ui {
            visible: true,
            mode: Mode::Button,
            scale: 1.0,
            layout: layout(Mode::Button, 0, 1.0),
            ..Ui::default()
        };
        let rc = ui.layout.buttons[0].0;
        // Left of the centered label, at mid height: pure fill.
        let (x, y) = (rc.left + 2, (rc.top + rc.bottom) / 2);
        let light = ui_theme::palette_for(false);
        assert_eq!(unsafe { frame_pixel(&ui, x, y) }, light.accent.colorref());
        ui.hover = Some(Action::Translate);
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            light.accent_hover.colorref(),
            "hover deepens the same accent"
        );
        ui.dark = true;
        assert_eq!(
            unsafe { frame_pixel(&ui, x, y) },
            ui_theme::palette_for(true).accent_hover.colorref()
        );
        // The pill is still one whole click target.
        let hit = ui.layout.hit((rc.left + rc.right) / 2, y);
        assert_eq!(hit, Some(Action::Translate));
    }

    /// Synthetic body text: never real document content.
    fn long_text() -> String {
        (1..=40)
            .map(|line| format!("第{line}行：用于滚动测试的合成译文示例。\n"))
            .collect()
    }

    #[test]
    fn short_bodies_hide_the_scrollbar_and_long_ones_reach_the_end() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            // Text that fits needs no scrollbar and keeps the full width.
            let short = layout(Mode::Result, px(20, scale), scale);
            assert!(short.scroll.is_none());
            assert_eq!(short.text.right, short.width - px(PAD, scale));
            assert_eq!(short.content, px(20, scale));

            let content = px(MAX_TEXT_HEIGHT * 3, scale);
            let top = layout(Mode::Result, content, scale);
            let bar = top.scroll.expect("a long body gets a scrollbar");
            assert!(bar.max > 0 && bar.step > 0);
            assert_eq!(bar.offset, 0);
            assert_eq!(bar.thumb.top, bar.track.top);
            assert_eq!(bar.track.top, top.text.top);
            assert_eq!(bar.track.bottom, top.text.bottom);
            assert!(bar.track.left > top.text.left);
            assert!(bar.track.right <= top.width - px(PAD, scale));
            // The bar takes its own gutter; the body width matches the
            // width the text was measured at.
            assert!(top.text.right < bar.track.left);
            assert_eq!(top.text.right - top.text.left, text_area_width(scale));
            // The fixed button row stays below the body and never overlaps.
            assert!(top.buttons.iter().all(|(rc, _)| rc.top >= top.text.bottom));
            assert!(top.buttons.iter().all(|(rc, _)| rc.right <= top.width));

            // The end of the range puts the last line in view.
            let end = layout_at(Mode::Result, content, bar.max, scale);
            let end_bar = end.scroll.unwrap();
            assert_eq!(end_bar.offset, bar.max);
            assert_eq!(end_bar.thumb.bottom, end_bar.track.bottom);
            assert!(end_bar.thumb.top >= end_bar.track.top);
            assert!(
                end_bar.thumb.bottom - end_bar.thumb.top
                    >= px(SCROLLBAR_MIN_THUMB, scale).min(end_bar.track.bottom - end_bar.track.top)
            );

            // Offsets beyond either end clamp instead of overshooting.
            let past = layout_at(Mode::Result, content, bar.max * 4 + 99, scale);
            assert_eq!(past.scroll.unwrap().offset, bar.max);
            let before = layout_at(Mode::Result, content, -999, scale);
            assert_eq!(before.scroll.unwrap().offset, 0);
            assert_eq!(
                before.scroll.unwrap().thumb.top,
                before.scroll.unwrap().track.top
            );
            assert_eq!(end.buttons, top.buttons);
        }
    }

    #[test]
    fn thumb_drag_maps_onto_both_ends_of_the_range() {
        let track_h = 320;
        let thumb_h = 64;
        let max = 1280;
        assert_eq!(offset_for_thumb(track_h, thumb_h, 0, max), 0);
        assert_eq!(
            offset_for_thumb(track_h, thumb_h, track_h - thumb_h, max),
            max
        );
        assert_eq!(offset_for_thumb(track_h, thumb_h, 10_000, max), max);
        assert_eq!(offset_for_thumb(track_h, thumb_h, -10_000, max), 0);
        // A thumb as tall as its track, or an empty range, cannot move.
        assert_eq!(offset_for_thumb(track_h, track_h, 100, max), 0);
        assert_eq!(offset_for_thumb(track_h, thumb_h, 50, 0), 0);
        // Thumb geometry and drag mapping agree at every exact position.
        let track = rect(0, 0, px(SCROLLBAR_WIDTH, 1.0), track_h);
        let view = 320;
        let content = 1600;
        for offset in [0, 5, 250, 500, 995, 1275, 1280] {
            let thumb = thumb_rect(track, content, view, offset, 1.0);
            assert_eq!(thumb.bottom - thumb.top, thumb_h);
            assert!(thumb.top >= track.top && thumb.bottom <= track.bottom);
            assert_eq!(offset_for_thumb(track_h, thumb_h, thumb.top, max), offset);
        }
    }

    #[test]
    fn long_result_scrolls_by_wheel_and_drag_without_clicking() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus};
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

        let mut panel = Panel::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&calls);
        panel.set_handler(Arc::new(move |action| {
            captured.lock().unwrap().push(action)
        }));
        let focus = unsafe { GetFocus() };
        let anchor = RECT {
            left: 60,
            top: 80,
            right: 180,
            bottom: 100,
        };

        // A short translation shows no scrollbar and ignores the wheel.
        panel.show_result("示例译文", "", anchor);
        let hwnd = panel.hwnd().expect("create panel");
        let short_h = window_rect(hwnd).bottom - window_rect(hwnd).top;
        unsafe {
            assert!(panel.ui.lock().unwrap().layout.scroll.is_none());
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                Some(wheel(-(WHEEL_DELTA as i32))),
                Some(screen_point(hwnd, 20, 20)),
            );
            assert_eq!(panel.ui.lock().unwrap().offset, 0);
            assert!(calls.lock().unwrap().is_empty());
        }

        let body = long_text();
        panel.show_result(&body, "", anchor);
        let long_h = window_rect(hwnd).bottom - window_rect(hwnd).top;
        assert!(long_h > short_h);

        unsafe {
            let buttons = panel.ui.lock().unwrap().layout.buttons.clone();
            let down = screen_point(hwnd, 20, 20);
            let up = screen_point(hwnd, 20, 20);
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                Some(wheel(-(WHEEL_DELTA as i32))),
                Some(down),
            );
            let scrolled = panel.ui.lock().unwrap();
            assert!(scrolled.offset > 0, "the wheel scrolls a long body");
            assert_eq!(scrolled.layout.scroll.expect("bar").offset, scrolled.offset);
            assert_eq!(scrolled.layout.buttons, buttons, "buttons keep their place");
            drop(scrolled);
            assert_eq!(GetCapture(), HWND::default(), "the wheel grabs no mouse");

            // Wheel up returns to the top and stops there.
            for _ in 0..4 {
                SendMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    Some(wheel(WHEEL_DELTA as i32)),
                    Some(up),
                );
            }
            let top = panel.ui.lock().unwrap();
            assert_eq!(top.offset, 0);
            let bar = top.layout.scroll.expect("bar");
            assert_eq!(bar.thumb.top, bar.track.top);
            drop(top);

            // Wheel down past the end clamps at the last line.
            for _ in 0..64 {
                SendMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    Some(wheel(-(WHEEL_DELTA as i32))),
                    Some(down),
                );
            }
            let end = panel.ui.lock().unwrap();
            let end_bar = end.layout.scroll.expect("bar");
            assert_eq!(end.offset, end_bar.max);
            assert_eq!(end_bar.thumb.bottom, end_bar.track.bottom);
            assert!(end_bar.max > end_bar.step * 2);
            drop(end);
            // Painting a scrolled body must go through the clipped draw path.
            assert!(UpdateWindow(hwnd).as_bool(), "a scrolled body must repaint");

            // A status note keeps the offset, the text and the window frame.
            let before = window_rect(hwnd);
            panel.show_result(&body, "已复制", anchor);
            let noted = panel.ui.lock().unwrap();
            assert_eq!(noted.offset, end_bar.max);
            assert_eq!(noted.note, "已复制");
            assert_eq!(noted.text, body);
            drop(noted);
            assert_eq!(
                window_rect(hwnd),
                before,
                "a note update must not move or resize the panel"
            );

            // Dragging the thumb grabs the pointer only while dragging and is
            // not a button click.
            for _ in 0..64 {
                SendMessageW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    Some(wheel(WHEEL_DELTA as i32)),
                    Some(up),
                );
            }
            let at_top = panel.ui.lock().unwrap();
            assert_eq!(at_top.offset, 0);
            let bar = at_top.layout.scroll.expect("bar");
            drop(at_top);
            let grab = pos(
                (bar.thumb.left + bar.thumb.right) / 2,
                (bar.thumb.top + bar.thumb.bottom) / 2,
            );
            let past_end = pos(
                (bar.track.left + bar.track.right) / 2,
                bar.track.bottom + 400,
            );
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(grab));
            assert_eq!(GetCapture(), hwnd, "a thumb drag captures the mouse");
            SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(past_end));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(past_end));
            assert_eq!(GetCapture(), HWND::default(), "the drag releases the mouse");
            let dragged = panel.ui.lock().unwrap();
            assert_eq!(dragged.offset, dragged.layout.scroll.expect("bar").max);
            assert!(calls.lock().unwrap().is_empty(), "a drag is not a click");
            drop(dragged);

            // Clicking the body itself neither clicks nor captures.
            let text = panel.ui.lock().unwrap().layout.text;
            let body_point = pos(text.left + 4, text.top + 4);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(body_point));
            assert_eq!(GetCapture(), HWND::default());
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(body_point));
            assert!(calls.lock().unwrap().is_empty());

            // The fixed buttons still work after scrolling and act on the
            // whole body, which stayed intact.
            let (copy, _) = panel.ui.lock().unwrap().layout.buttons[0];
            let copy_point = pos((copy.left + copy.right) / 2, (copy.top + copy.bottom) / 2);
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(copy_point));
            SendMessageW(hwnd, WM_LBUTTONUP, None, Some(copy_point));
            assert_eq!(*calls.lock().unwrap(), [Action::Copy]);
            assert_eq!(panel.ui.lock().unwrap().text, body);
            calls.lock().unwrap().clear();

            // A new translation starts at the top and drops a needless bar.
            panel.show_result("新的短译文", "", anchor);
            let next = panel.ui.lock().unwrap();
            assert_eq!(next.offset, 0);
            assert!(next.layout.scroll.is_none());
            drop(next);

            assert_eq!(GetFocus(), focus);
            // Scrolling must not hand the panel the shared foreground window.
            assert_ne!(GetForegroundWindow(), hwnd);
            panel.destroy();
        }
    }
}
