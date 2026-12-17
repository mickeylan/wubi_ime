//! Screenshot annotation: an immutable pixel snapshot, a small undoable model,
//! coordinate mapping for a zoomed-out editor, and a native Win32 editor window.
//!
//! All coordinates stored here are image pixels. The editor's client rectangle
//! is a *view* of that image; `View` is the only place that converts between
//! the two, so a scaled display cannot shift annotations. Copy, save and pin
//! all receive the flattened pixels returned by [`edit`], so no consumer can
//! observe un-annotated pixels (or the annotation model) after editing.

use std::ffi::c_void;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Hard cap on the editor's three pixel buffers (base, flattened, display DIB).
/// 16 Mi px covers 4K UHD (8.3 Mi px) and keeps the peak well below 200 MB.
pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
pub const MAX_ITEMS: usize = 256;
pub const MAX_TEXT_CHARS: usize = 200;
pub const MOSAIC_BLOCK: i32 = 12;
const TEXT_FONT_PX: i32 = 28;
const TEXT_MASK_MAX_WIDTH: u32 = 1024;
const STROKE: i32 = 3;
const ARROW_HEAD: i32 = 16;
const MIN_SCALE: f64 = 0.05;

const EDITOR_CLASS: PCWSTR = windows::core::w!("WubiAiAnnotationEditor");
const ID_RECT: usize = 401;
const ID_ARROW: usize = 402;
const ID_TEXT: usize = 403;
const ID_MOSAIC: usize = 404;
const ID_UNDO: usize = 405;
const ID_DONE: usize = 406;
const ID_CANCEL: usize = 407;
const BUTTONS: [(usize, &str, i32); 7] = [
    (ID_RECT, "矩形", 64),
    (ID_ARROW, "箭头", 64),
    (ID_TEXT, "文字", 64),
    (ID_MOSAIC, "马赛克", 78),
    (ID_UNDO, "撤销", 64),
    (ID_DONE, "完成", 72),
    (ID_CANCEL, "取消", 64),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Rect,
    Arrow,
    Text,
    Mosaic,
}

impl Tool {
    fn color(self) -> [u8; 3] {
        // Opaque red stays legible on screenshots without an alpha channel.
        match self {
            Tool::Rect | Tool::Arrow | Tool::Text => [220, 32, 32],
            Tool::Mosaic => [0, 0, 0],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tool::Rect => "矩形",
            Tool::Arrow => "箭头",
            Tool::Text => "文字",
            Tool::Mosaic => "马赛克",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub tool: Tool,
    /// Anchor in image pixels (top-left for rectangles/mosaic, tail for arrows).
    pub start: POINT,
    /// Opposite corner (or arrow tip). Equal to `start` for text.
    pub end: POINT,
    pub text: String,
}

/// Undoable list of annotations. Every geometry is validated and clipped to the
/// image once, so flattening can never index outside the pixel buffer.
pub struct Overlay {
    width: u32,
    height: u32,
    items: Vec<Annotation>,
}

impl Overlay {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        let pixels = u64::from(width) * u64::from(height);
        if width < 2 || height < 2 || width > 16384 || height > 16384 || pixels > MAX_IMAGE_PIXELS {
            return Err("图片尺寸超出标注上限".into());
        }
        Ok(Self {
            width,
            height,
            items: Vec::new(),
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn push(&mut self, annotation: Annotation) -> Result<(), String> {
        if self.items.len() >= MAX_ITEMS {
            return Err("标注数量已达上限".into());
        }
        let clipped = self.clip(annotation)?;
        self.items.push(clipped);
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        self.items.pop().is_some()
    }

    fn clip(&self, mut a: Annotation) -> Result<Annotation, String> {
        let w = self.width as i32;
        let h = self.height as i32;
        match a.tool {
            Tool::Rect | Tool::Mosaic => {
                let l = a.start.x.min(a.end.x).clamp(0, w);
                let t = a.start.y.min(a.end.y).clamp(0, h);
                let r = a.start.x.max(a.end.x).clamp(0, w);
                let b = a.start.y.max(a.end.y).clamp(0, h);
                if r - l < 2 || b - t < 2 {
                    return Err("标注区域太小".into());
                }
                a.start = POINT { x: l, y: t };
                a.end = POINT { x: r, y: b };
            }
            Tool::Arrow => {
                a.start.x = a.start.x.clamp(0, w - 1);
                a.end.x = a.end.x.clamp(0, w - 1);
                a.start.y = a.start.y.clamp(0, h - 1);
                a.end.y = a.end.y.clamp(0, h - 1);
                let dx = i64::from(a.end.x - a.start.x);
                let dy = i64::from(a.end.y - a.start.y);
                if dx * dx + dy * dy < 9 {
                    return Err("箭头太短".into());
                }
            }
            Tool::Text => {
                let text = a.text.trim_end().to_string();
                if text.is_empty() {
                    return Err("文字不能为空".into());
                }
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("文字超过长度上限".into());
                }
                if a.start.x < 0 || a.start.y < 0 || a.start.x >= w || a.start.y >= h {
                    return Err("文字位置在图片之外".into());
                }
                a.text = text;
            }
        }
        Ok(a)
    }

    /// Applies every annotation, in order, to a copy of `base` and returns only
    /// RGB bytes: the buffer has no alpha channel, so a flattened image cannot
    /// carry transparency out of the editor.
    pub fn flatten(&self, base: &[u8], text: &mut dyn TextRasterizer) -> Result<Vec<u8>, String> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        if base.len() as u64 != pixels * 3 {
            return Err("像素缓冲与图片尺寸不一致".into());
        }
        let mut out = base.to_vec();
        for annotation in &self.items {
            match annotation.tool {
                Tool::Rect => stroke_rect(&mut out, self.width, self.height, annotation),
                Tool::Arrow => stroke_arrow(&mut out, self.width, self.height, annotation),
                Tool::Mosaic => mosaic(&mut out, self.width, self.height, annotation),
                Tool::Text => blend_text(
                    &mut out,
                    self.width,
                    self.height,
                    annotation,
                    text,
                ),
            }
        }
        Ok(out)
    }
}

fn client_point(lp: LPARAM) -> POINT {
    POINT {
        x: (lp.0 & 0xffff) as u16 as i16 as i32,
        y: ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32,
    }
}

fn set_pixel(buffer: &mut [u8], width: u32, x: i32, y: i32, color: [u8; 3]) {
    if x < 0 || y < 0 || x >= width as i32 {
        return;
    }
    let index = (y as usize * width as usize + x as usize) * 3;
    if index + 3 <= buffer.len() {
        buffer[index] = color[0];
        buffer[index + 1] = color[1];
        buffer[index + 2] = color[2];
    }
}

fn thick_point(buffer: &mut [u8], width: u32, height: u32, x: i32, y: i32, color: [u8; 3]) {
    let radius = STROKE / 2;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let (px, py) = (x + dx, y + dy);
            if py >= 0 && py < height as i32 && px >= 0 && px < width as i32 {
                set_pixel(buffer, width, px, py, color);
            }
        }
    }
}

fn stroke_rect(buffer: &mut [u8], width: u32, height: u32, a: &Annotation) {
    let color = a.tool.color();
    let (l, t, r, b) = (a.start.x, a.start.y, a.end.x, a.end.y);
    for step in 0..STROKE {
        for x in l..r {
            thick_point(buffer, width, height, x, t + step, color);
            thick_point(buffer, width, height, x, b - 1 - step, color);
        }
        for y in t..b {
            thick_point(buffer, width, height, l + step, y, color);
            thick_point(buffer, width, height, r - 1 - step, y, color);
        }
    }
}

fn line(buffer: &mut [u8], width: u32, height: u32, from: POINT, to: POINT, color: [u8; 3]) {
    let (mut x, mut y) = (from.x, from.y);
    let dx = (to.x - x).abs();
    let dy = -(to.y - y).abs();
    let sx = if x < to.x { 1 } else { -1 };
    let sy = if y < to.y { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        thick_point(buffer, width, height, x, y, color);
        if x == to.x && y == to.y {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

fn stroke_arrow(buffer: &mut [u8], width: u32, height: u32, a: &Annotation) {
    let color = a.tool.color();
    let (from, tip) = (a.start, a.end);
    line(buffer, width, height, from, tip, color);
    let angle = ((tip.y - from.y) as f64).atan2((tip.x - from.x) as f64);
    for spread in [2.6, -2.6] {
        let head = POINT {
            x: tip.x - (ARROW_HEAD as f64 * (angle + spread).cos()).round() as i32,
            y: tip.y - (ARROW_HEAD as f64 * (angle + spread).sin()).round() as i32,
        };
        line(buffer, width, height, tip, head, color);
    }
}

/// Replaces the region with block averages aligned to its own origin. Every
/// source pixel is overwritten by the block average, so no original detail
/// survives and there is no alpha channel to leak the source through.
fn mosaic(buffer: &mut [u8], width: u32, height: u32, a: &Annotation) {
    let (l, t) = (a.start.x.max(0), a.start.y.max(0));
    let (r, b) = (
        a.end.x.min(width as i32),
        a.end.y.min(height as i32),
    );
    let mut y = t;
    while y < b {
        let y2 = (y + MOSAIC_BLOCK).min(b);
        let mut x = l;
        while x < r {
            let x2 = (x + MOSAIC_BLOCK).min(r);
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for yy in y..y2 {
                for xx in x..x2 {
                    let i = (yy as usize * width as usize + xx as usize) * 3;
                    if i + 3 <= buffer.len() {
                        sum[0] += u32::from(buffer[i]);
                        sum[1] += u32::from(buffer[i + 1]);
                        sum[2] += u32::from(buffer[i + 2]);
                        count += 1;
                    }
                }
            }
            if count > 0 {
                let average = [
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                ];
                for yy in y..y2 {
                    for xx in x..x2 {
                        set_pixel(buffer, width, xx, yy, average);
                    }
                }
            }
            x = x2;
        }
        y = y2;
    }
}

fn blend_text(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    a: &Annotation,
    rasterizer: &mut dyn TextRasterizer,
) {
    let (x0, y0) = (a.start.x, a.start.y);
    if x0 < 0 || y0 < 0 || x0 >= width as i32 || y0 >= height as i32 {
        return;
    }
    let max_width = (width as i32 - x0).clamp(1, TEXT_MASK_MAX_WIDTH as i32) as u32;
    let Some(mask) = rasterizer.rasterize(&a.text, max_width) else {
        return;
    };
    if mask.alpha.len() != mask.width as usize * mask.height as usize {
        return;
    }
    let color = a.tool.color();
    for my in 0..mask.height.min(height as u32 - y0 as u32) {
        for mx in 0..mask.width.min(width as u32 - x0 as u32) {
            let alpha = u32::from(mask.alpha[(my * mask.width + mx) as usize]);
            if alpha == 0 {
                continue;
            }
            let index = ((y0 as u32 + my) as usize * width as usize + (x0 as u32 + mx) as usize) * 3;
            if index + 3 > buffer.len() {
                continue;
            }
            for channel in 0..3 {
                let under = u32::from(buffer[index + channel]);
                let over = u32::from(color[channel]);
                buffer[index + channel] = ((under * (255 - alpha) + over * alpha + 127) / 255) as u8;
            }
        }
    }
}

pub struct TextMask {
    pub width: u32,
    pub height: u32,
    /// Coverage 0..=255, one byte per pixel.
    pub alpha: Vec<u8>,
}

/// Text is rasterized outside the model so the model stays pure and testable.
pub trait TextRasterizer {
    fn rasterize(&mut self, text: &str, max_width: u32) -> Option<TextMask>;
}

/// Display transform between image pixels and editor client pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub left: i32,
    pub top: i32,
    pub scale: f64,
    pub width: u32,
    pub height: u32,
}

impl View {
    /// Fits the image into `area` without ever enlarging it (1 image pixel is
    /// never stretched over less than one client pixel), centred in the area.
    pub fn fit(width: u32, height: u32, area: RECT) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let area_w = f64::from((area.right - area.left).max(1));
        let area_h = f64::from((area.bottom - area.top).max(1));
        let scale = (area_w / f64::from(width))
            .min(area_h / f64::from(height))
            .clamp(MIN_SCALE, 1.0);
        let (display_w, display_h) = Self::display_size(width, height, scale);
        Self {
            left: area.left + ((area.right - area.left) - display_w) / 2,
            top: area.top + ((area.bottom - area.top) - display_h) / 2,
            scale,
            width,
            height,
        }
    }

    fn display_size(width: u32, height: u32, scale: f64) -> (i32, i32) {
        let w = ((f64::from(width) * scale).round() as i64).clamp(1, 16384) as i32;
        let h = ((f64::from(height) * scale).round() as i64).clamp(1, 16384) as i32;
        (w, h)
    }

    pub fn display(&self) -> (i32, i32) {
        Self::display_size(self.width, self.height, self.scale)
    }

    /// Client point to image pixel, or `None` outside the displayed image.
    pub fn to_image(&self, point: POINT) -> Option<POINT> {
        let (dw, dh) = self.display();
        if point.x < self.left || point.y < self.top || point.x >= self.left + dw || point.y >= self.top + dh {
            return None;
        }
        Some(POINT {
            x: ((i64::from(point.x - self.left) * i64::from(self.width)) / i64::from(dw)) as i32,
            y: ((i64::from(point.y - self.top) * i64::from(self.height)) / i64::from(dh)) as i32,
        })
    }

    /// Drags that leave the image clamp to its border instead of being lost.
    pub fn to_image_clamped(&self, point: POINT) -> POINT {
        let (dw, dh) = self.display();
        let x = (point.x - self.left).clamp(0, (dw - 1).max(0));
        let y = (point.y - self.top).clamp(0, (dh - 1).max(0));
        POINT {
            x: ((i64::from(x) * i64::from(self.width)) / i64::from(dw)) as i32,
            y: ((i64::from(y) * i64::from(self.height)) / i64::from(dh)) as i32,
        }
    }

    pub fn to_client(&self, point: POINT) -> POINT {
        let (dw, dh) = self.display();
        POINT {
            x: self.left + ((i64::from(point.x) * i64::from(dw)) / i64::from(self.width)) as i32,
            y: self.top + ((i64::from(point.y) * i64::from(dh)) / i64::from(self.height)) as i32,
        }
    }
}

// ---------------------------------------------------------------------------
// GDI text rasterizer (mask only: white background, black glyphs)
// ---------------------------------------------------------------------------

struct GdiText;

fn face_name() -> [u16; 32] {
    let mut face = [0u16; 32];
    for (slot, ch) in face.iter_mut().zip("Microsoft YaHei UI".encode_utf16()) {
        *slot = ch;
    }
    face
}

impl TextRasterizer for GdiText {
    fn rasterize(&mut self, text: &str, max_width: u32) -> Option<TextMask> {
        let max_width = max_width.clamp(1, TEXT_MASK_MAX_WIDTH) as i32;
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let logfont = LOGFONTW {
                lfHeight: -TEXT_FONT_PX,
                lfWeight: 400,
                lfFaceName: face_name(),
                ..Default::default()
            };
            let font = CreateFontIndirectW(&logfont);
            if font.is_invalid() {
                let _ = DeleteDC(dc);
                return None;
            }
            let old_font = SelectObject(dc, font.into());
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut measured = RECT {
                left: 0,
                top: 0,
                right: max_width,
                bottom: TEXT_FONT_PX * 2,
            };
            DrawTextW(
                dc,
                &mut wide,
                &mut measured,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            let width = measured.right.clamp(1, max_width);
            let height = measured.bottom.clamp(1, TEXT_FONT_PX * 2);
            let result = draw_mask(dc, wide, width, height);
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            result
        }
    }
}

unsafe fn draw_mask(dc: HDC, mut text: Vec<u16>, width: i32, height: i32) -> Option<TextMask> {
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(dib.into());
            return None;
        }
        let old = SelectObject(dc, dib.into());
        let white = CreateSolidBrush(COLORREF(0x00ff_ffff));
        let canvas = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        FillRect(dc, &canvas, white);
        let _ = DeleteObject(white.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0));
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        DrawTextW(
            dc,
            &mut text,
            &mut rect,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        let len = (width as usize) * (height as usize) * 4;
        let pixels = std::slice::from_raw_parts(bits as *const u8, len);
        let mut alpha = vec![0u8; (width as usize) * (height as usize)];
        for (index, pixel) in pixels.chunks_exact(4).enumerate() {
            let luminance = (u32::from(pixel[0]) + u32::from(pixel[1]) + u32::from(pixel[2])) / 3;
            alpha[index] = if luminance >= 250 {
                0
            } else {
                (255 - luminance) as u8
            };
        }
        SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        Some(TextMask {
            width: width as u32,
            height: height as u32,
            alpha,
        })
    }
}

// ---------------------------------------------------------------------------
// Editor window
// ---------------------------------------------------------------------------

fn scaled_px(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi.clamp(96, 768)) + 48) / 96) as i32
}

fn button_layout(width: i32, dpi: u32) -> (Vec<(usize, RECT)>, i32) {
    let pad = scaled_px(6, dpi).max(2);
    let gap = scaled_px(6, dpi).max(2);
    let row = scaled_px(30, dpi).max(18);
    let mut x = pad;
    let mut y = pad;
    let mut out = Vec::new();
    for (id, _, logical) in BUTTONS {
        let w = scaled_px(logical, dpi).min((width - 2 * pad).max(1));
        if x > pad && x + w + pad > width {
            x = pad;
            y += row + gap;
        }
        out.push((
            id,
            RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + row,
            },
        ));
        x += w + gap;
    }
    (out, y + row + pad)
}

fn hint_rect(client_width: i32, client_height: i32, dpi: u32) -> RECT {
    let pad = scaled_px(8, dpi).max(2);
    RECT {
        left: pad,
        top: (client_height - scaled_px(20, dpi).max(12)).max(0),
        right: (client_width - pad).max(pad + 1),
        bottom: client_height,
    }
}

fn image_area(client_w: i32, client_h: i32, toolbar_h: i32, dpi: u32) -> RECT {
    let pad = scaled_px(8, dpi).max(2);
    let hint_h = scaled_px(20, dpi).max(12);
    RECT {
        left: pad,
        top: toolbar_h + pad,
        right: (client_w - pad).max(pad + 1),
        bottom: (client_h - hint_h - pad).max(toolbar_h + pad + 1),
    }
}

/// Window client size and the transform that will be used inside it.
fn editor_size(
    image_width: u32,
    image_height: u32,
    work: RECT,
    dpi: u32,
) -> (i32, i32, View) {
    let pad = scaled_px(8, dpi).max(2);
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let min_width = scaled_px(560, dpi).min(work_w);
    let client_w = (image_width as i32).max(min_width).min(work_w).max(1);
    let (_, toolbar_h) = button_layout(client_w, dpi);
    let hint_h = scaled_px(20, dpi).max(12);
    let avail_h = (work_h - toolbar_h - hint_h - 2 * pad).max(64);
    let probe_area = RECT {
        left: pad,
        top: toolbar_h + pad,
        right: (client_w - pad).max(pad + 1),
        bottom: toolbar_h + pad + avail_h,
    };
    let display_h = View::fit(image_width, image_height, probe_area).display().1;
    let client_h = (toolbar_h + 2 * pad + display_h + hint_h).min(work_h);
    let view = View::fit(
        image_width,
        image_height,
        image_area(client_w, client_h, toolbar_h, dpi),
    );
    (client_w, client_h.max(toolbar_h + hint_h + pad), view)
}

struct Editor {
    width: u32,
    height: u32,
    base: Vec<u8>,
    preview: Vec<u8>,
    /// Padded 24-bit DIB of `preview`, rebuilt only when annotations change.
    dib: Vec<u8>,
    overlay: Overlay,
    view: View,
    work: RECT,
    dpi: u32,
    toolbar_h: i32,
    tool: Tool,
    drag: Option<(POINT, POINT)>,
    edit: HWND,
    text_anchor: POINT,
    buttons: Vec<(usize, HWND)>,
    font: HFONT,
    hint: String,
    result: *mut Option<(u32, u32, Vec<u8>)>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        if !self.font.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

fn build_dib(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let stride = (width as usize * 3 + 3) & !3;
    let mut out = vec![0u8; stride * height as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let from = (y * width as usize + x) * 3;
            let to = y * stride + x * 3;
            if from + 3 <= rgb.len() {
                out[to] = rgb[from + 2];
                out[to + 1] = rgb[from + 1];
                out[to + 2] = rgb[from];
            }
        }
    }
    out
}

fn dib_info(width: u32, height: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

unsafe fn editor_state(hwnd: HWND) -> Option<&'static mut Editor> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Editor;
    unsafe { p.as_mut() }
}

fn editor_font(dpi: u32) -> HFONT {
    unsafe {
        let logfont = LOGFONTW {
            lfHeight: -((i64::from(dpi.clamp(96, 768)) * 12 + 36) / 72) as i32,
            lfWeight: 400,
            lfFaceName: face_name(),
            ..Default::default()
        };
        CreateFontIndirectW(&logfont)
    }
}

pub fn supported(width: u32, height: u32) -> bool {
    Overlay::new(width, height).is_ok()
}

fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF(u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16))
}

unsafe fn set_window_text(hwnd: HWND, text: &str) {
    let _ = SetWindowTextW(hwnd, &HSTRING::from(text));
}

unsafe fn rebuild_preview(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    let mut rasterizer = GdiText;
    match e.overlay.flatten(&e.base, &mut rasterizer) {
        Ok(flat) => {
            e.dib = build_dib(e.width, e.height, &flat);
            e.preview = flat;
        }
        Err(error) => e.hint = error,
    }
}

unsafe fn refresh_tool_buttons(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    for (id, label, _) in BUTTONS {
        if let Some((_, button)) = e.buttons.iter().find(|(key, _)| *key == id) {
            let prefix = match id {
                ID_RECT if e.tool == Tool::Rect => "◆ ",
                ID_ARROW if e.tool == Tool::Arrow => "◆ ",
                ID_TEXT if e.tool == Tool::Text => "◆ ",
                ID_MOSAIC if e.tool == Tool::Mosaic => "◆ ",
                _ => "",
            };
            unsafe { set_window_text(*button, &format!("{prefix}{label}")) };
        }
    }
    let count = if e.overlay.is_empty() {
        "尚无标注".to_string()
    } else {
        format!("已标注 {} 处", e.overlay.len())
    };
    let hint = format!(
        "工具：{}　{}　拖动绘制，Esc 取消，Ctrl+Z 撤销　图片 {} × {} px",
        e.tool.label(),
        count,
        e.width,
        e.height
    );
    e.hint = hint;
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn apply_layout(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let (buttons, toolbar_h) = button_layout(client.right, e.dpi);
    e.toolbar_h = toolbar_h;
    for (id, rect) in &buttons {
        if let Some((_, control)) = e.buttons.iter().find(|(key, _)| key == id) {
            let _ = MoveWindow(
                *control,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                true,
            );
        }
    }
    let area = image_area(client.right, client.bottom, toolbar_h, e.dpi);
    e.view = View::fit(e.width, e.height, area);
    let _ = InvalidateRect(Some(hwnd), None, true);
}

unsafe fn open_text_editor(hwnd: HWND, anchor: POINT) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        if !e.edit.is_invalid() {
            return;
        }
        let dpi = e.dpi;
        let height = scaled_px(24, dpi).max(18);
        let left = e.view.to_client(anchor).x;
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let width = scaled_px(240, dpi)
            .min((client.right - left - scaled_px(8, dpi)).max(scaled_px(64, dpi)));
        let edit = match CreateWindowExW(
            WS_EX_CLIENTEDGE,
            windows::core::w!("EDIT"),
            windows::core::w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            left,
            e.view.to_client(anchor).y,
            width,
            height,
            Some(hwnd),
            None,
            None,
            None,
        ) {
            Ok(edit) => edit,
            Err(_) => {
                e.hint = "无法创建文字输入框".into();
                return;
            }
        };
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(e.font.0 as usize)), None);
        SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(MAX_TEXT_CHARS)), None);
        e.edit = edit;
        e.text_anchor = anchor;
        let _ = SetFocus(Some(edit));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn commit_text(hwnd: HWND) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        let edit = std::mem::take(&mut e.edit);
        if edit.is_invalid() {
            return;
        }
        let len = GetWindowTextLengthW(edit);
        let mut buffer = vec![0u16; len as usize + 1];
        GetWindowTextW(edit, &mut buffer);
        let text = String::from_utf16_lossy(&buffer[..len as usize]);
        let _ = DestroyWindow(edit);
        let _ = SetFocus(Some(hwnd));
        if text.trim_end().is_empty() {
            e.hint = "未输入文字，已取消".into();
            let _ = InvalidateRect(Some(hwnd), None, false);
            return;
        }
        let annotation = Annotation {
            tool: Tool::Text,
            start: e.text_anchor,
            end: e.text_anchor,
            text,
        };
        match e.overlay.push(annotation) {
            Ok(()) => rebuild_preview(hwnd),
            Err(error) => e.hint = error,
        }
        refresh_tool_buttons(hwnd);
    }
}

unsafe fn cancel_text(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    let edit = std::mem::take(&mut e.edit);
    if !edit.is_invalid() {
        unsafe {
            let _ = DestroyWindow(edit);
            let _ = SetFocus(Some(hwnd));
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
    e.hint = "已取消文字输入".into();
}

/// True when the message was consumed by the editor's own shortcut handling.
unsafe fn handle_shortcut(hwnd: HWND, msg: &MSG) -> bool {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return false };
    let in_edit = !e.edit.is_invalid() && msg.hwnd == e.edit;
    let own = in_edit
        || msg.hwnd == hwnd
        || unsafe { IsChild(hwnd, msg.hwnd) }.as_bool();
    if !own {
        return false;
    }
    if in_edit && msg.message == WM_KEYDOWN {
        if msg.wParam.0 == VK_RETURN.0 as usize {
            unsafe { commit_text(hwnd) };
            return true;
        }
        if msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe { cancel_text(hwnd) };
            return true;
        }
    }
    if in_edit && msg.message == WM_CHAR && matches!(msg.wParam.0, 13 | 27) {
        return true;
    }
    if !in_edit
        && msg.message == WM_KEYDOWN
        && msg.wParam.0 == VK_Z.0 as usize
        && GetKeyState(VK_CONTROL.0 as i32) < 0
    {
        if let Some(e) = unsafe { editor_state(hwnd) } {
            if e.overlay.undo() {
                unsafe { rebuild_preview(hwnd) };
                if let Some(e) = editor_state(hwnd) {
                    e.hint = "已撤销上一步标注".into();
                }
            } else if let Some(e) = editor_state(hwnd) {
                e.hint = "没有可撤销的标注".into();
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        return true;
    }
    if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
        if let Some(e) = unsafe { editor_state(hwnd) } {
            if !e.edit.is_invalid() {
                unsafe { cancel_text(hwnd) };
                return true;
            }
        }
        unsafe { finish(hwnd, false) };
        return true;
    }
    false
}

unsafe fn finish(hwnd: HWND, apply: bool) {
    unsafe {
        let pending_text = editor_state(hwnd).is_some_and(|e| !e.edit.is_invalid());
        if apply && pending_text {
            commit_text(hwnd);
        }
        if apply {
            if let Some(e) = editor_state(hwnd) {
                if !e.result.is_null() {
                    // The preview is exactly what copy/save/pin will receive.
                    *e.result = Some((e.width, e.height, e.preview.clone()));
                }
            }
        }
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn editor_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            // A pending text box is committed, never silently discarded.
            if unsafe { editor_state(hwnd) }.is_some_and(|e| !e.edit.is_invalid()) {
                unsafe { commit_text(hwnd) };
            }
            let point = client_point(lp);
            let started = if let Some(e) = unsafe { editor_state(hwnd) } {
                if e.view.to_image(point).is_some() {
                    e.drag = Some((point, point));
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if started {
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if wp.0 & 1 != 0 {
                if let Some(e) = unsafe { editor_state(hwnd) } {
                    if let Some((_, end)) = e.drag.as_mut() {
                        *end = client_point(lp);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if e.drag.take().is_some() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut action = None;
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if let Some((start, end)) = e.drag.take() {
                    let _ = ReleaseCapture();
                    let a = e.view.to_image_clamped(start);
                    let b = e.view.to_image_clamped(end);
                    action = Some((e.tool, a, b));
                }
            }
            if let Some((tool, a, b)) = action {
                if tool == Tool::Text {
                    unsafe { open_text_editor(hwnd, a) };
                } else {
                    let annotation = Annotation {
                        tool,
                        start: a,
                        end: b,
                        text: String::new(),
                    };
                    let pushed = if let Some(e) = unsafe { editor_state(hwnd) } {
                        match e.overlay.push(annotation) {
                            Ok(()) => Ok(()),
                            Err(error) => Err(error),
                        }
                    } else {
                        Err(String::new())
                    };
                    match pushed {
                        Ok(()) => unsafe {
                            rebuild_preview(hwnd);
                            if let Some(e) = editor_state(hwnd) {
                                e.hint = format!("已添加{}", tool.label());
                            }
                        },
                        Err(error) => {
                            if let Some(e) = unsafe { editor_state(hwnd) } {
                                e.hint = error;
                            }
                        }
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xffff;
            let valid = unsafe { editor_state(hwnd) }
                .is_some_and(|e| e.buttons.iter().any(|(key, h)| *key == id && h.0 as isize == lp.0));
            if valid {
                unsafe {
                    if !editor_state(hwnd).is_some_and(|e| e.edit.is_invalid()) {
                        commit_text(hwnd);
                    }
                }
                match id {
                    ID_RECT | ID_ARROW | ID_TEXT | ID_MOSAIC => {
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.tool = match id {
                                ID_RECT => Tool::Rect,
                                ID_ARROW => Tool::Arrow,
                                ID_TEXT => Tool::Text,
                                _ => Tool::Mosaic,
                            };
                        }
                        unsafe { refresh_tool_buttons(hwnd) };
                    }
                    ID_UNDO => {
                        let changed = unsafe { editor_state(hwnd) }
                            .is_some_and(|e| e.overlay.undo());
                        if changed {
                            unsafe { rebuild_preview(hwnd) };
                        }
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.hint = if changed {
                                "已撤销上一步标注".into()
                            } else {
                                "没有可撤销的标注".into()
                            };
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_DONE => unsafe { finish(hwnd, true) },
                    ID_CANCEL => unsafe { finish(hwnd, false) },
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut point = POINT::default();
            let over_image = unsafe {
                let _ = GetCursorPos(&mut point);
                let _ = ScreenToClient(hwnd, &mut point);
                editor_state(hwnd).is_some_and(|e| e.view.to_image(point).is_some())
            };
            if over_image {
                unsafe { SetCursor(LoadCursorW(None, IDC_CROSS).ok()) };
            } else {
                unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()) };
            }
            LRESULT(1)
        }
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let background = CreateSolidBrush(COLORREF(0x0020_2020));
                FillRect(dc, &client, background);
                let _ = DeleteObject(background.into());

                let Some(e) = editor_state(hwnd) else {
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                };
                let (dw, dh) = e.view.display();
                if !e.dib.is_empty() && dw > 0 && dh > 0 {
                    StretchDIBits(
                        dc,
                        e.view.left,
                        e.view.top,
                        dw,
                        dh,
                        0,
                        0,
                        e.width as i32,
                        e.height as i32,
                        Some(e.dib.as_ptr().cast()),
                        &dib_info(e.width, e.height),
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
                let frame = CreateSolidBrush(COLORREF(0x0080_8080));
                FrameRect(
                    dc,
                    &RECT {
                        left: e.view.left - 1,
                        top: e.view.top - 1,
                        right: e.view.left + dw + 1,
                        bottom: e.view.top + dh + 1,
                    },
                    frame,
                );
                let _ = DeleteObject(frame.into());

                if let Some((start, end)) = e.drag {
                    let color = colorref(e.tool.color());
                    let pen = CreatePen(PS_SOLID, scaled_px(1, e.dpi).max(1), color);
                    let old = SelectObject(dc, pen.into());
                    let to = |p: POINT| -> POINT { e.view.to_client(e.view.to_image_clamped(p)) };
                    let (a, b) = (to(start), to(end));
                    match e.tool {
                        Tool::Rect | Tool::Mosaic => {
                            let _ = MoveToEx(dc, a.x, a.y, None);
                            let _ = LineTo(dc, b.x, a.y);
                            let _ = LineTo(dc, b.x, b.y);
                            let _ = LineTo(dc, a.x, b.y);
                            let _ = LineTo(dc, a.x, a.y);
                        }
                        Tool::Arrow => {
                            let _ = MoveToEx(dc, a.x, a.y, None);
                            let _ = LineTo(dc, b.x, b.y);
                        }
                        Tool::Text => {}
                    }
                    SelectObject(dc, old);
                    let _ = DeleteObject(pen.into());
                }

                let hint = hint_rect(client.right, client.bottom, e.dpi);
                let saved = SaveDC(dc);
                SelectObject(dc, e.font.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00e0_e0e0));
                let mut text: Vec<u16> = e.hint.encode_utf16().collect();
                let mut rect = hint;
                DrawTextW(
                    dc,
                    &mut text,
                    &mut rect,
                    DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let _ = RestoreDC(dc, saved);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            let suggested = unsafe { &*(lp.0 as *const RECT) };
            let Some(e) = (unsafe { editor_state(hwnd) }) else {
                return LRESULT(0);
            };
            let work = monitor_work(*suggested);
            e.work = work;
            e.dpi = dpi;
            let (cw, ch, view) = editor_size(e.width, e.height, work, dpi);
            e.view = view;
            let font = editor_font(dpi);
            if !font.is_invalid() {
                let old = std::mem::replace(&mut e.font, font);
                if !old.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(old.into());
                    }
                }
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    suggested.left,
                    suggested.top,
                    cw,
                    ch,
                    SWP_NOACTIVATE,
                );
                apply_layout(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe { finish(hwnd, false) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Editor;
            if !p.is_null() {
                unsafe {
                    drop(Box::from_raw(p));
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn monitor_work(rect: RECT) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }
}

fn register_editor_class() -> Result<(), String> {
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(editor_wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: EDITOR_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS};
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册标注窗口".into());
            }
        }
        Ok(())
    }
}

/// Opens the modal annotation editor. Returns the flattened pixels only when
/// the user confirms; cancelling leaves `rgb` and the caller's image untouched.
/// Runs entirely in memory: no file, clipboard or desktop access.
pub fn edit(
    owner: HWND,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    let overlay = Overlay::new(width, height)?;
    if rgb.len() as u64 != u64::from(width) * u64::from(height) * 3 {
        return Err("像素缓冲与图片尺寸不一致".into());
    }
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        register_editor_class()?;
        let work = monitor_work(owner_rect(owner));
        let dpi = dpi_for_owner(owner, work);
        let (client_w, client_h, view) = editor_size(width, height, work, dpi);
        let left = work.left + ((work.right - work.left) - client_w).max(0) / 2;
        let top = work.top + ((work.bottom - work.top) - client_h).max(0) / 2;
        let mut result: Option<(u32, u32, Vec<u8>)> = None;
        let result_ptr: *mut Option<(u32, u32, Vec<u8>)> = &mut result;

        let base = rgb.to_vec();
        let dib = build_dib(width, height, &base);
        let state = Box::new(Editor {
            width,
            height,
            preview: base.clone(),
            base,
            dib,
            overlay,
            view,
            work,
            dpi,
            toolbar_h: 0,
            tool: Tool::Rect,
            drag: None,
            edit: HWND::default(),
            text_anchor: POINT::default(),
            buttons: Vec::new(),
            font: editor_font(dpi),
            hint: String::new(),
            result: result_ptr,
        });
        let state_ptr = Box::into_raw(state);
        let module = match windows::Win32::System::LibraryLoader::GetModuleHandleW(None) {
            Ok(module) => module,
            Err(error) => {
                drop(Box::from_raw(state_ptr));
                return Err(error.to_string());
            }
        };
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            EDITOR_CLASS,
            windows::core::w!("牧龙截图 · 标注"),
            WS_POPUP,
            left,
            top,
            client_w,
            client_h,
            Some(owner),
            None,
            Some(module.into()),
            None,
        ) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                drop(Box::from_raw(state_ptr));
                return Err(format!("无法创建标注窗口：{error}"));
            }
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let mut buttons = Vec::new();
        for (id, label, _) in BUTTONS {
            let Ok(button) = CreateWindowExW(
                Default::default(),
                windows::core::w!("BUTTON"),
                &HSTRING::from(label),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                0,
                0,
                1,
                1,
                Some(hwnd),
                Some(HMENU(id as *mut c_void)),
                None,
                None,
            ) else {
                DestroyWindow(hwnd).ok();
                return Err("无法创建标注工具栏".into());
            };
            SendMessageW(
                button,
                WM_SETFONT,
                Some(WPARAM(editor_state(hwnd).map(|e| e.font.0 as usize).unwrap_or(0))),
                None,
            );
            buttons.push((id, button));
        }
        if let Some(e) = editor_state(hwnd) {
            e.buttons = buttons;
        }
        apply_layout(hwnd);
        refresh_tool_buttons(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));

        let mut msg = MSG::default();
        while IsWindow(Some(hwnd)).as_bool() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if handle_shortcut(hwnd, &msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(result)
    }
}

fn owner_rect(owner: HWND) -> RECT {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    if !owner.is_invalid() {
        unsafe {
            let _ = GetWindowRect(owner, &mut rect);
        }
    }
    rect
}

fn dpi_for_owner(owner: HWND, work: RECT) -> u32 {
    if !owner.is_invalid() {
        let dpi = unsafe { GetDpiForWindow(owner) };
        if dpi >= 96 {
            return dpi.clamp(96, 768);
        }
    }
    // No usable owner: probe an invisible window on the target monitor.
    unsafe {
        let probe = CreateWindowExW(
            Default::default(),
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            work.left,
            work.top,
            1,
            1,
            None,
            None,
            None,
            None,
        );
        match probe {
            Ok(hwnd) => {
                let dpi = GetDpiForWindow(hwnd).clamp(96, 768);
                let _ = DestroyWindow(hwnd);
                dpi
            }
            Err(_) => 96,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedMask {
        alpha: Vec<u8>,
        width: u32,
        height: u32,
    }

    impl TextRasterizer for FixedMask {
        fn rasterize(&mut self, _text: &str, _max_width: u32) -> Option<TextMask> {
            Some(TextMask {
                width: self.width,
                height: self.height,
                alpha: self.alpha.clone(),
            })
        }
    }

    fn overlay(width: u32, height: u32) -> Overlay {
        Overlay::new(width, height).unwrap()
    }

    fn rect(tool: Tool, l: i32, t: i32, r: i32, b: i32) -> Annotation {
        Annotation {
            tool,
            start: POINT { x: l, y: t },
            end: POINT { x: r, y: b },
            text: String::new(),
        }
    }

    fn pixel(buffer: &[u8], width: u32, x: i32, y: i32) -> [u8; 3] {
        let i = (y as usize * width as usize + x as usize) * 3;
        [buffer[i], buffer[i + 1], buffer[i + 2]]
    }

    #[test]
    fn view_maps_between_client_and_image_pixels_at_any_scale() {
        let image = (400u32, 300u32);
        // 1:1 when the area is large enough; centred.
        let view = View::fit(
            image.0,
            image.1,
            RECT { left: 16, top: 40, right: 816, bottom: 640 },
        );
        assert_eq!(view.scale, 1.0);
        assert_eq!(view.to_client(POINT { x: 0, y: 0 }), POINT { x: 216, y: 190 });
        assert_eq!(
            view.to_image(POINT { x: 216, y: 190 }),
            Some(POINT { x: 0, y: 0 })
        );
        assert_eq!(
            view.to_image(POINT { x: 615, y: 489 }),
            Some(POINT { x: 399, y: 299 })
        );
        assert_eq!(view.to_image(POINT { x: 215, y: 190 }), None);
        assert_eq!(view.to_image(POINT { x: 616, y: 190 }), None);

        // Scaled down: every image corner maps inside the displayed rect and
        // round-trips without drifting outside the image.
        let view = View::fit(
            image.0,
            image.1,
            RECT { left: -300, top: -120, right: -100, bottom: 100 },
        );
        assert!(view.scale < 1.0 && view.scale >= MIN_SCALE);
        let (dw, dh) = view.display();
        for (x, y) in [(0, 0), (399, 0), (0, 299), (399, 299)] {
            let client = view.to_client(POINT { x, y });
            assert!(client.x >= view.left && client.x <= view.left + dw);
            assert!(client.y >= view.top && client.y <= view.top + dh);
            let back = view.to_image(client).expect("inside display");
            assert!(back.x >= 0 && back.x < 400 && back.y >= 0 && back.y < 300);
        }
        let outside = view.to_image_clamped(POINT { x: -10_000, y: -10_000 });
        assert_eq!(outside, POINT { x: 0, y: 0 });
        let outside = view.to_image_clamped(POINT { x: 10_000, y: 10_000 });
        // A shrunk view maps the last client pixel to the first pixel of its
        // 2x2 block; it still lands inside the image.
        assert_eq!(outside, POINT { x: 398, y: 298 });
    }

    #[test]
    fn rectangle_stroke_keeps_the_interior_and_everything_outside() {
        let mut model = overlay(20, 20);
        let base = vec![10u8; 20 * 20 * 3];
        model.push(rect(Tool::Rect, 4, 4, 16, 16)).unwrap();
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(out.len(), base.len());
        assert_eq!(pixel(&out, 20, 4, 4), Tool::Rect.color());
        assert_eq!(pixel(&out, 20, 15, 15), Tool::Rect.color());
        assert_eq!(pixel(&out, 20, 10, 10), [10, 10, 10], "interior untouched");
        assert_eq!(pixel(&out, 20, 0, 0), [10, 10, 10]);
        assert_eq!(pixel(&out, 20, 19, 19), [10, 10, 10]);
    }

    #[test]
    fn arrow_reaches_the_tip_and_stays_bounded() {
        let mut model = overlay(40, 40);
        let base = vec![0u8; 40 * 40 * 3];
        model
            .push(Annotation {
                tool: Tool::Arrow,
                start: POINT { x: 5, y: 5 },
                end: POINT { x: 34, y: 22 },
                text: String::new(),
            })
            .unwrap();
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(pixel(&out, 40, 5, 5), Tool::Arrow.color());
        assert_eq!(pixel(&out, 40, 20, 13), Tool::Arrow.color());
        // The shaft does not paint the opposite corner or outside the buffer.
        assert_eq!(pixel(&out, 40, 39, 0), [0, 0, 0]);
        let extreme = Annotation {
            tool: Tool::Arrow,
            start: POINT { x: -100, y: -100 },
            end: POINT { x: 900, y: 900 },
            text: String::new(),
        };
        model.push(extreme).unwrap();
        assert!(model.flatten(&base, &mut text).is_ok(), "clipped, never panics");
    }

    #[test]
    fn undo_removes_exactly_the_last_annotation() {
        let mut model = overlay(16, 16);
        let base = vec![7u8; 16 * 16 * 3];
        model.push(rect(Tool::Rect, 2, 2, 10, 10)).unwrap();
        model.push(rect(Tool::Rect, 5, 5, 14, 14)).unwrap();
        assert_eq!(model.len(), 2);
        assert!(model.undo());
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(pixel(&out, 16, 12, 12), [7, 7, 7]);
        assert_eq!(pixel(&out, 16, 2, 2), Tool::Rect.color());
        assert!(model.undo());
        assert!(!model.undo());
        assert!(model.is_empty());
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(out, base, "cancelling all edits restores the original pixels");
    }

    #[test]
    fn mosaic_destroys_detail_and_writes_no_alpha_channel() {
        let (w, h) = (64u32, 48u32);
        let mut base = vec![0u8; (w * h * 3) as usize];
        // High-frequency checkerboard: any surviving original pixel is visible.
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let value = if (x + y) % 2 == 0 { 0 } else { 255 };
                let i = (y as usize * w as usize + x as usize) * 3;
                base[i] = value;
                base[i + 1] = 255 - value;
                base[i + 2] = value;
            }
        }
        let mut model = overlay(w, h);
        model.push(rect(Tool::Mosaic, 8, 8, 40, 32)).unwrap();
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(out.len(), base.len(), "RGB only, never RGBA");
        assert_eq!(
            pixel(&base, w, 8, 8),
            [0, 255, 0],
            "the source snapshot is never mutated in place"
        );

        // Every block is uniform, and the region is fully covered by blocks.
        let mut y = 8;
        while y < 32 {
            let y2 = (y + MOSAIC_BLOCK).min(32);
            let mut x = 8;
            while x < 40 {
                let x2 = (x + MOSAIC_BLOCK).min(40);
                let first = pixel(&out, w, x, y);
                for yy in y..y2 {
                    for xx in x..x2 {
                        assert_eq!(pixel(&out, w, xx, yy), first, "block is fully flattened");
                    }
                }
                x = x2;
            }
            y = y2;
        }
        // The checkerboard's two original colours cannot both survive inside a block.
        assert_eq!(pixel(&out, w, 8, 8), pixel(&out, w, 19, 19));
        assert_ne!(pixel(&out, w, 8, 8), [255, 0, 255]);
        assert_ne!(pixel(&out, w, 8, 8), [0, 255, 0]);
        // Outside the mosaic the original detail is untouched.
        assert_eq!(pixel(&out, w, 0, 0), pixel(&base, w, 0, 0));
        assert_eq!(pixel(&out, w, 63, 47), pixel(&base, w, 63, 47));
    }

    #[test]
    fn model_enforces_size_item_and_text_limits() {
        assert!(Overlay::new(0, 10).is_err());
        assert!(Overlay::new(20_000, 20_000).is_err());
        assert!(Overlay::new(4096, 4096).is_ok());
        assert!(!supported(16_384, 16_384));

        let mut model = overlay(8, 8);
        for _ in 0..MAX_ITEMS {
            model.push(rect(Tool::Rect, 0, 0, 8, 8)).unwrap();
        }
        assert!(model.push(rect(Tool::Rect, 0, 0, 8, 8)).is_err());
        assert_eq!(model.len(), MAX_ITEMS);

        let mut model = overlay(8, 8);
        assert!(model.push(rect(Tool::Rect, 3, 3, 4, 4)).is_err());
        let mut too_long = String::new();
        for _ in 0..=MAX_TEXT_CHARS {
            too_long.push('字');
        }
        assert!(model
            .push(Annotation {
                tool: Tool::Text,
                start: POINT { x: 0, y: 0 },
                end: POINT { x: 0, y: 0 },
                text: too_long,
            })
            .is_err());
        assert!(model
            .push(Annotation {
                tool: Tool::Text,
                start: POINT { x: 0, y: 0 },
                end: POINT { x: 0, y: 0 },
                text: "  ".into(),
            })
            .is_err());
        assert!(model.flatten(&[0; 10], &mut FixedMask {
            alpha: vec![],
            width: 0,
            height: 0
        })
        .is_err());
    }

    #[test]
    fn text_blends_only_where_the_mask_has_coverage() {
        let mut model = overlay(24, 12);
        model
            .push(Annotation {
                tool: Tool::Text,
                start: POINT { x: 4, y: 2 },
                end: POINT { x: 4, y: 2 },
                text: "标注".into(),
            })
            .unwrap();
        let base = vec![200u8; 24 * 12 * 3];
        let mut full = FixedMask {
            alpha: vec![255; 3 * 2],
            width: 3,
            height: 2,
        };
        let out = model.flatten(&base, &mut full).unwrap();
        assert_eq!(pixel(&out, 24, 4, 2), Tool::Text.color());
        assert_eq!(pixel(&out, 24, 6, 3), Tool::Text.color());
        assert_eq!(pixel(&out, 24, 7, 3), [200, 200, 200]);
        assert_eq!(pixel(&out, 24, 4, 4), [200, 200, 200]);

        // A mask larger than the remaining image is clipped, not indexed past the end.
        let mut oversized = FixedMask {
            alpha: vec![255; 24 * 12],
            width: 24,
            height: 12,
        };
        let out = model.flatten(&base, &mut oversized).unwrap();
        assert_eq!(out.len(), base.len());
        assert_eq!(pixel(&out, 24, 23, 11), Tool::Text.color());
    }

    #[test]
    fn editor_window_class_creates_a_hidden_sized_window() {
        // Synthetic window only: it is never shown, painted, or focused.
        unsafe {
            register_editor_class().expect("annotation editor class");
            let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                EDITOR_CLASS,
                windows::core::w!("标注合成测试"),
                WS_POPUP,
                0,
                0,
                400,
                300,
                None,
                None,
                Some(module.into()),
                None,
            )
            .expect("synthetic annotation window");
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            assert_eq!((client.right, client.bottom), (400, 300));
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn narrow_editor_wraps_buttons_inside_the_client_width() {
        for (width, dpi) in [(220, 96), (560, 96), (600, 144), (300, 192)] {
            let (buttons, height) = button_layout(width, dpi);
            assert_eq!(buttons.len(), BUTTONS.len());
            let mut rows = 0;
            let mut last_top = -1;
            for (_, rect) in &buttons {
                assert!(rect.left >= 0 && rect.right <= width);
                assert!(rect.right - rect.left > 0);
                if rect.top != last_top {
                    rows += 1;
                    last_top = rect.top;
                }
            }
            assert!(height > 0 && rows >= 1);
            assert!(height >= rows * rect_height(&buttons[0].1));
        }
        let (buttons, height) = button_layout(220, 96);
        for (i, (_, a)) in buttons.iter().enumerate() {
            for (_, b) in &buttons[i + 1..] {
                assert!(
                    a.right <= b.left
                        || b.right <= a.left
                        || a.bottom <= b.top
                        || b.bottom <= a.top,
                    "buttons never overlap"
                );
            }
        }
        assert!(height >= 30);
    }

    fn rect_height(rect: &RECT) -> i32 {
        rect.bottom - rect.top
    }

    #[test]
    fn editor_size_fits_the_work_area_and_keeps_the_image_inside() {
        for work in [
            RECT { left: -1920, top: -200, right: 0, bottom: 880 },
            RECT { left: 0, top: 0, right: 1600, bottom: 900 },
        ] {
            for (w, h) in [(320u32, 200u32), (3840, 2160)] {
                let (cw, ch, view) = editor_size(w, h, work, 96);
                assert!(cw <= work.right - work.left && cw > 0);
                assert!(ch <= work.bottom - work.top && ch > 0);
                let (dw, dh) = view.display();
                assert!(dw <= cw && dh <= ch);
                assert!(view.scale <= 1.0 && view.scale >= MIN_SCALE);
            }
        }
    }
}
