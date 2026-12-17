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
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Controls::{EM_GETLINECOUNT, EM_SETSEL, EM_SETLIMITTEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DELETE, VK_ESCAPE,
    VK_Y, VK_Z,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Hard cap on the editor's three pixel buffers (base, flattened, display DIB).
/// 16 Mi px covers 4K UHD (8.3 Mi px) and keeps the peak well below 200 MB.
pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
pub const MAX_ITEMS: usize = 256;
pub const MAX_TEXT_CHARS: usize = 200;
pub const MOSAIC_BLOCK: i32 = 12;
const TEXT_FONT_PX: i32 = 28;
const TEXT_MASK_MAX_WIDTH: u32 = 1024;
const TEXT_MASK_MAX_HEIGHT: i32 = 4096;
const STROKE: i32 = 3;
const ARROW_HEAD: i32 = 16;
const MIN_SCALE: f64 = 0.05;
/// The floating palette is capped to this logical width and wraps its buttons.
/// Keeping it narrower than typical selections means it can still sit fully
/// beside the frozen pixels instead of being clamped over the work-area edge.
const TOOLBAR_MAX_LOGICAL_WIDTH: i32 = 840;

const EDITOR_CLASS: PCWSTR = windows::core::w!("WubiAiAnnotationEditor");
const EDIT_SUBCLASS_ID: usize = 1;
/// Borderless floating palette used only by the in-place editor. It is a real
/// top-level window so it can sit outside the selection instead of shrinking
/// the frozen pixels to make room inside the editor window.
const TOOLBAR_CLASS: PCWSTR = windows::core::w!("WubiAiAnnotationToolbar");
const ID_RECT: usize = 401;
const ID_ARROW: usize = 402;
const ID_TEXT: usize = 403;
const ID_MOSAIC: usize = 404;
const ID_UNDO: usize = 405;
const ID_DONE: usize = 406;
const ID_CANCEL: usize = 407;
const ID_SIZE: usize = 408;
const ID_RED: usize = 409;
const ID_WHITE: usize = 410;
const ID_BLACK: usize = 411;
const ID_YELLOW: usize = 412;
const ID_CUSTOM: usize = 413;
const ID_ELLIPSE: usize = 414;
const ID_PEN: usize = 415;
const ID_HIGHLIGHT: usize = 416;
const ID_NUMBER: usize = 417;
const ID_WIDTH: usize = 418;
const ID_REDO: usize = 419;
const FONT_SIZES: [i32; 6] = [18, 24, 28, 36, 48, 64];
/// Selectable stroke widths in image pixels. The initial 3 matches the legacy
/// rectangle/arrow stroke, so existing images keep the same appearance.
const STROKE_WIDTHS: [i32; 6] = [2, 3, 5, 8, 12, 18];
const MAX_STROKE_WIDTH: i32 = 24;
/// A freehand stroke keeps at most this many points; once full, the last point
/// follows the pointer so the stroke still reaches it without growing memory.
const MAX_STROKE_POINTS: usize = 1024;
/// History snapshots clone every item (including stroke points). Keeping the
/// budget below ~0.5 MB of point data bounds undo memory even with wide strokes.
const MAX_HISTORY_POINTS: usize = 65_536;
/// Coverage of one highlighter stroke: composited once per stroke, so a stroke
/// crossing itself never darkens its own overlap.
const HIGHLIGHT_ALPHA: u8 = 96;
const TEXT_COLORS: [(usize, &str, [u8; 3]); 4] = [
    (ID_RED, "红", [220, 32, 32]),
    (ID_WHITE, "白", [255, 255, 255]),
    (ID_BLACK, "黑", [0, 0, 0]),
    (ID_YELLOW, "黄", [255, 214, 0]),
];
const BUTTONS: [(usize, &str, i32); 19] = [
    (ID_RECT, "矩形", 64),
    (ID_ELLIPSE, "椭圆", 64),
    (ID_ARROW, "箭头", 64),
    (ID_PEN, "画笔", 64),
    (ID_HIGHLIGHT, "荧光笔", 78),
    (ID_NUMBER, "序号", 64),
    (ID_TEXT, "文字", 64),
    (ID_SIZE, "字号", 72),
    (ID_WIDTH, "线宽", 72),
    (ID_RED, "红", 40),
    (ID_WHITE, "白", 40),
    (ID_BLACK, "黑", 40),
    (ID_YELLOW, "黄", 40),
    (ID_CUSTOM, "自定义色", 84),
    (ID_MOSAIC, "马赛克", 78),
    (ID_UNDO, "撤销", 64),
    (ID_REDO, "重做", 64),
    (ID_DONE, "完成", 72),
    (ID_CANCEL, "取消", 64),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Rect,
    Ellipse,
    Arrow,
    Pen,
    Highlight,
    Number,
    Text,
    Mosaic,
}

impl Tool {
    fn color(self) -> [u8; 3] {
        // Opaque default stroke. The highlighter defaults to translucent yellow;
        // the toolbar can still override every tool's colour.
        match self {
            Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Pen | Tool::Number | Tool::Text => {
                [220, 32, 32]
            }
            Tool::Highlight => [255, 214, 0],
            Tool::Mosaic => [0, 0, 0],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tool::Rect => "矩形",
            Tool::Ellipse => "椭圆",
            Tool::Arrow => "箭头",
            Tool::Pen => "画笔",
            Tool::Highlight => "荧光笔",
            Tool::Number => "序号",
            Tool::Text => "文字",
            Tool::Mosaic => "马赛克",
        }
    }

    /// True for tools that collect freehand points between press and release.
    fn freehand(self) -> bool {
        matches!(self, Tool::Pen | Tool::Highlight)
    }

    /// True for tools that sweep a rectangle between press and release.
    fn sweeping(self) -> bool {
        matches!(self, Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Mosaic)
    }
}

/// Toolbar button id to tool, if the button is a tool selector.
fn tool_for_button(id: usize) -> Option<Tool> {
    match id {
        ID_RECT => Some(Tool::Rect),
        ID_ELLIPSE => Some(Tool::Ellipse),
        ID_ARROW => Some(Tool::Arrow),
        ID_PEN => Some(Tool::Pen),
        ID_HIGHLIGHT => Some(Tool::Highlight),
        ID_NUMBER => Some(Tool::Number),
        ID_TEXT => Some(Tool::Text),
        ID_MOSAIC => Some(Tool::Mosaic),
        _ => None,
    }
}

/// Colour and width shared by shapes, freehand strokes and number labels.
/// Text keeps its own [`TextStyle`], which also carries the font size and wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrokeStyle {
    pub color: [u8; 3],
    pub width: i32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            color: Tool::Rect.color(),
            width: STROKE,
        }
    }
}

impl StrokeStyle {
    fn normalized(self) -> Self {
        Self {
            color: self.color,
            width: self.width.clamp(1, MAX_STROKE_WIDTH),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Annotation {
    pub tool: Tool,
    /// Anchor in image pixels (top-left for rectangles/mosaic, tail for arrows).
    pub start: POINT,
    /// Opposite corner (or arrow tip). Equal to `start` for text.
    pub end: POINT,
    pub text: String,
}

/// Text appearance in image pixels. `wrap == 0` keeps the legacy behaviour:
/// the text is laid out once up to the remaining image width (capped by the
/// mask limit). A non-zero `wrap` is the soft-wrap width adjusted by the right
/// handle, so preview and export always use the same layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextStyle {
    pub font_px: i32,
    pub color: [u8; 3],
    pub wrap: u32,
}

pub const DEFAULT_TEXT_WRAP: u32 = 360;
pub const MIN_FONT_PX: i32 = 12;
pub const MAX_FONT_PX: i32 = 96;

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_px: TEXT_FONT_PX,
            color: [220, 32, 32],
            wrap: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    annotation: Annotation,
    style: TextStyle,
    /// Only meaningful for rectangles, ellipses, arrows, freehand strokes and
    /// number labels; text uses `style` instead.
    stroke: StrokeStyle,
    /// Freehand points in image pixels. Empty for every other tool.
    points: Vec<POINT>,
}

/// One immutable RGB result plus the measured rectangle of every text item.
/// `text_bounds[i]` is `None` when item `i` is hidden or not text.
pub struct Composed {
    pub rgb: Vec<u8>,
    pub text_bounds: Vec<Option<RECT>>,
}

/// Undoable list of annotations. Every geometry is validated and clipped to the
/// image once, so flattening can never index outside the pixel buffer.
/// Structural edits, text replacement, moves, colour changes and wrap changes
/// all push one snapshot, so Ctrl+Z is uniform for every kind of change.
pub struct Overlay {
    width: u32,
    height: u32,
    items: Vec<Item>,
    history: Vec<Vec<Item>>,
    redo: Vec<Vec<Item>>,
    gesture: bool,
}

const MAX_HISTORY: usize = 64;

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
            history: Vec::new(),
            redo: Vec::new(),
            gesture: false,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn push(&mut self, annotation: Annotation) -> Result<(), String> {
        self.push_styled(annotation, TextStyle::default())
            .map(|_| ())
    }

    /// Adds one rectangle/ellipse/arrow/mosaic with an explicit stroke style.
    /// Text is rejected here because it must carry a [`TextStyle`] instead.
    pub fn push_shaped(
        &mut self,
        annotation: Annotation,
        stroke: &StrokeStyle,
    ) -> Result<usize, String> {
        if annotation.tool == Tool::Text {
            return Err("请使用文字接口添加文字".into());
        }
        let stroke = stroke.normalized();
        self.push_styled(annotation, TextStyle::default())?;
        let index = self.items.len() - 1;
        self.items[index].stroke = stroke;
        Ok(index)
    }

    /// Adds a freehand pen or highlighter stroke. Points are clipped to the
    /// image and capped; a stroke that is too dense is downsampled instead of
    /// growing the model without bound.
    pub fn push_stroke(
        &mut self,
        tool: Tool,
        points: &[POINT],
        stroke: &StrokeStyle,
    ) -> Result<usize, String> {
        if !tool.freehand() {
            return Err("该工具不支持自由笔迹".into());
        }
        let points = self.clip_points(points);
        if points.is_empty() {
            return Err("笔迹为空".into());
        }
        let annotation = Annotation {
            tool,
            start: points[0],
            end: *points.last().unwrap_or(&points[0]),
            text: String::new(),
        };
        let stroke = stroke.normalized();
        self.push_styled(annotation, TextStyle::default())?;
        let index = self.items.len() - 1;
        self.items[index].stroke = stroke;
        self.items[index].points = points;
        Ok(index)
    }

    /// Click-to-number: the visible ordinal is derived from the number items in
    /// order, so deleting or undoing one renumbers the rest 1..n automatically.
    pub fn push_number(&mut self, at: POINT, stroke: &StrokeStyle) -> Result<usize, String> {
        let annotation = Annotation {
            tool: Tool::Number,
            start: at,
            end: at,
            text: String::new(),
        };
        let stroke = stroke.normalized();
        self.push_styled(annotation, TextStyle::default())?;
        let index = self.items.len() - 1;
        self.items[index].stroke = stroke;
        Ok(index)
    }

    /// Adds a text item and returns its index. The text is validated with the
    /// same rules as [`push`], never duplicated in the model.
    pub fn push_text(
        &mut self,
        start: POINT,
        text: &str,
        style: &TextStyle,
    ) -> Result<usize, String> {
        let annotation = Annotation {
            tool: Tool::Text,
            start,
            end: start,
            text: text.to_string(),
        };
        self.push_styled(annotation, style.clone())?;
        Ok(self.items.len() - 1)
    }

    fn push_styled(&mut self, annotation: Annotation, style: TextStyle) -> Result<(), String> {
        if self.items.len() >= MAX_ITEMS {
            return Err("标注数量已达上限".into());
        }
        let annotation = self.clip(annotation)?;
        let style = self.normalize_style(style);
        self.record();
        self.items.push(Item {
            annotation,
            style,
            stroke: StrokeStyle::default(),
            points: Vec::new(),
        });
        Ok(())
    }

    /// Clamps every point into the image and enforces the per-stroke point cap.
    fn clip_points(&self, points: &[POINT]) -> Vec<POINT> {
        let (w, h) = (self.width as i32, self.height as i32);
        let mut kept: Vec<POINT> = Vec::with_capacity(points.len().min(MAX_STROKE_POINTS));
        for point in points {
            let point = POINT {
                x: point.x.clamp(0, w - 1),
                y: point.y.clamp(0, h - 1),
            };
            if kept.last() == Some(&point) {
                continue;
            }
            if kept.len() >= MAX_STROKE_POINTS {
                // Keep reaching the pointer while holding the memory cap: the
                // last kept point is moved instead of appending another one.
                if let Some(last) = kept.last_mut() {
                    *last = point;
                }
                continue;
            }
            kept.push(point);
        }
        kept
    }

    fn normalize_style(&self, mut style: TextStyle) -> TextStyle {
        style.font_px = style.font_px.clamp(MIN_FONT_PX, MAX_FONT_PX);
        if style.wrap > 0 {
            style.wrap = style
                .wrap
                .clamp(8, TEXT_MASK_MAX_WIDTH.min(self.width.max(8)));
        }
        style
    }

    fn history_points(&self, history: &[Vec<Item>]) -> usize {
        history
            .iter()
            .flat_map(|snapshot| snapshot.iter())
            .map(|item| item.points.len())
            .sum()
    }

    fn push_history(&mut self, snapshot: Vec<Item>) {
        if self.history.len() >= MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(snapshot);
        while self.history.len() > 1
            && self.history_points(&self.history) > MAX_HISTORY_POINTS
        {
            self.history.remove(0);
        }
    }

    fn push_redo(&mut self, snapshot: Vec<Item>) {
        if self.redo.len() >= MAX_HISTORY {
            self.redo.remove(0);
        }
        self.redo.push(snapshot);
        while self.redo.len() > 1 && self.history_points(&self.redo) > MAX_HISTORY_POINTS {
            self.redo.remove(0);
        }
    }

    fn record(&mut self) {
        if self.gesture {
            return;
        }
        // Any new operation invalidates the redo branch.
        self.redo.clear();
        self.push_history(self.items.clone());
    }

    /// Starts a mouse gesture: one snapshot is taken for the whole drag, not one
    /// per mouse-move. Call [`end_gesture`] on release.
    pub fn begin_gesture(&mut self) -> bool {
        if self.gesture {
            return false;
        }
        self.record();
        self.gesture = true;
        true
    }

    pub fn end_gesture(&mut self) {
        if !self.gesture {
            return;
        }
        self.gesture = false;
        if self.history.last() == Some(&self.items) {
            self.history.pop();
        }
    }

    pub fn undo(&mut self) -> bool {
        self.gesture = false;
        match self.history.pop() {
            Some(previous) => {
                let current = std::mem::replace(&mut self.items, previous);
                self.push_redo(current);
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        if self.gesture {
            return false;
        }
        match self.redo.pop() {
            Some(next) => {
                let current = std::mem::replace(&mut self.items, next);
                self.push_history(current);
                true
            }
            None => false,
        }
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.record();
        self.items.remove(index);
        true
    }

    pub fn annotation(&self, index: usize) -> Option<&Annotation> {
        self.items.get(index).map(|item| &item.annotation)
    }

    pub fn style(&self, index: usize) -> Option<TextStyle> {
        self.items.get(index).map(|item| item.style.clone())
    }

    /// Replaces the text of an existing text item, keeping its style and
    /// position; the validated value is stored, never the caller's raw string.
    pub fn replace_text(&mut self, index: usize, text: &str) -> Result<(), String> {
        let mut annotation = self
            .items
            .get(index)
            .ok_or_else(|| "标注不存在".to_string())?
            .annotation
            .clone();
        if annotation.tool != Tool::Text {
            return Err("只能编辑文字标注".into());
        }
        annotation.text = text.to_string();
        let annotation = self.clip(annotation)?;
        if self.items[index].annotation.text == annotation.text {
            return Ok(());
        }
        self.record();
        self.items[index].annotation = annotation;
        Ok(())
    }

    pub fn set_text_style(
        &mut self,
        index: usize,
        font_px: i32,
        color: [u8; 3],
    ) -> Result<(), String> {
        let item = self
            .items
            .get(index)
            .ok_or_else(|| "标注不存在".to_string())?;
        if item.annotation.tool != Tool::Text {
            return Err("只能设置文字样式".into());
        }
        let font_px = font_px.clamp(MIN_FONT_PX, MAX_FONT_PX);
        if item.style.font_px == font_px && item.style.color == color {
            return Ok(());
        }
        self.record();
        let item = &mut self.items[index];
        item.style.font_px = font_px;
        item.style.color = color;
        Ok(())
    }

    /// Sets the soft-wrap width of one text item. Narrowing wraps the measured
    /// mask, so dragging the handle changes the exported pixels exactly as the
    /// live preview shows them.
    pub fn set_text_wrap(&mut self, index: usize, wrap: u32) -> Result<(), String> {
        let item = self
            .items
            .get(index)
            .ok_or_else(|| "标注不存在".to_string())?;
        if item.annotation.tool != Tool::Text {
            return Err("只能调整文字宽度".into());
        }
        let wrap = self.normalize_style(TextStyle { font_px: item.style.font_px, color: item.style.color, wrap }).wrap;
        if item.style.wrap == wrap {
            return Ok(());
        }
        self.record();
        self.items[index].style.wrap = wrap;
        Ok(())
    }

    /// Moves one item's anchor, clipped so its top-left stays on the image.
    pub fn move_to(&mut self, index: usize, start: POINT) -> Result<(), String> {
        let item = self
            .items
            .get(index)
            .ok_or_else(|| "标注不存在".to_string())?;
        if item.annotation.tool != Tool::Text {
            return Err("只能移动文字标注".into());
        }
        let start = POINT {
            x: start.x.clamp(0, self.width as i32 - 1),
            y: start.y.clamp(0, self.height as i32 - 1),
        };
        if item.annotation.start == start {
            return Ok(());
        }
        self.record();
        self.items[index].annotation.start = start;
        self.items[index].annotation.end = start;
        Ok(())
    }

    /// Gesture-internal move: updates without a new snapshot.
    fn move_to_raw(&mut self, index: usize, start: POINT) {
        if let Some(item) = self.items.get_mut(index) {
            let start = POINT {
                x: start.x.clamp(0, self.width as i32 - 1),
                y: start.y.clamp(0, self.height as i32 - 1),
            };
            item.annotation.start = start;
            item.annotation.end = start;
        }
    }

    fn set_wrap_raw(&mut self, index: usize, wrap: u32) {
        let Some(mut style) = self.items.get(index).map(|item| item.style.clone()) else {
            return;
        };
        style.wrap = wrap;
        let wrap = self.normalize_style(style).wrap;
        if let Some(item) = self.items.get_mut(index) {
            item.style.wrap = wrap;
        }
    }

    /// Topmost text item under an image point, using the bounds produced by the
    /// last composition (the same geometry that was drawn).
    pub fn hit_test(&self, point: POINT, bounds: &[Option<RECT>]) -> Option<usize> {
        self.items
            .iter()
            .enumerate()
            .rev()
            .find(|(index, item)| {
                item.annotation.tool == Tool::Text
                    && bounds.get(*index).copied().flatten().is_some_and(|r| {
                        point.x >= r.left
                            && point.x < r.right
                            && point.y >= r.top
                            && point.y < r.bottom
                    })
            })
            .map(|(index, _)| index)
    }

    fn clip(&self, mut a: Annotation) -> Result<Annotation, String> {
        let w = self.width as i32;
        let h = self.height as i32;
        match a.tool {
            Tool::Rect | Tool::Ellipse | Tool::Mosaic => {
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
            Tool::Pen | Tool::Highlight => {
                // Points are clipped and capped by `clip_points`; the stored
                // endpoints only describe the stroke's extent.
                if a.start.x < 0
                    || a.start.y < 0
                    || a.start.x >= w
                    || a.start.y >= h
                    || a.end.x < 0
                    || a.end.y < 0
                    || a.end.x >= w
                    || a.end.y >= h
                {
                    return Err("笔迹位置在图片之外".into());
                }
            }
            Tool::Number => {
                a.start.x = a.start.x.clamp(0, w - 1);
                a.start.y = a.start.y.clamp(0, h - 1);
                a.end = a.start;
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
        self.compose(base, text, None).map(|composed| composed.rgb)
    }

    /// Composes `base` with every item except `skip` (used to hide a text item
    /// that is being edited in place) and reports the drawn text rectangles.
    pub fn compose(
        &self,
        base: &[u8],
        text: &mut dyn TextRasterizer,
        skip: Option<usize>,
    ) -> Result<Composed, String> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        if base.len() as u64 != pixels * 3 {
            return Err("像素缓冲与图片尺寸不一致".into());
        }
        let mut out = base.to_vec();
        let mut text_bounds = Vec::with_capacity(self.items.len());
        let mut number_ordinal = 0usize;
        for (index, item) in self.items.iter().enumerate() {
            if item.annotation.tool == Tool::Number {
                number_ordinal += 1;
            }
            if skip == Some(index) {
                text_bounds.push(None);
                continue;
            }
            let bounds = match item.annotation.tool {
                Tool::Rect => {
                    stroke_rect(
                        &mut out,
                        self.width,
                        self.height,
                        &item.annotation,
                        item.stroke,
                    );
                    None
                }
                Tool::Ellipse => {
                    stroke_ellipse(
                        &mut out,
                        self.width,
                        self.height,
                        &item.annotation,
                        item.stroke,
                    );
                    None
                }
                Tool::Arrow => {
                    stroke_arrow(
                        &mut out,
                        self.width,
                        self.height,
                        &item.annotation,
                        item.stroke,
                    );
                    None
                }
                Tool::Pen => {
                    stroke_path(
                        &mut out,
                        self.width,
                        self.height,
                        &item.points,
                        item.stroke,
                    );
                    None
                }
                Tool::Highlight => {
                    highlight_path(
                        &mut out,
                        self.width,
                        self.height,
                        &item.points,
                        item.stroke,
                    );
                    None
                }
                Tool::Number => {
                    let label = Annotation {
                        tool: Tool::Text,
                        start: item.annotation.start,
                        end: item.annotation.start,
                        text: number_ordinal.to_string(),
                    };
                    let style = TextStyle {
                        font_px: number_font(item.stroke.width),
                        color: item.stroke.color,
                        wrap: 0,
                    };
                    blend_text(&mut out, self.width, self.height, &label, &style, text)
                }
                Tool::Mosaic => {
                    mosaic(&mut out, self.width, self.height, &item.annotation);
                    None
                }
                Tool::Text => blend_text(
                    &mut out,
                    self.width,
                    self.height,
                    &item.annotation,
                    &item.style,
                    text,
                ),
            };
            text_bounds.push(bounds);
        }
        Ok(Composed {
            rgb: out,
            text_bounds,
        })
    }
}

fn client_point(lp: LPARAM) -> POINT {
    POINT {
        x: (lp.0 & 0xffff) as u16 as i16 as i32,
        y: ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32,
    }
}

fn union_rect(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

/// Client rectangle that can contain the transient drag preview. Only this
/// region is invalidated while the pointer moves; the image itself is composed
/// off-screen, so old and new previews never flash the window background.
fn drag_preview_rect(view: &View, start: POINT, end: POINT, dpi: u32) -> RECT {
    let to = |point: POINT| view.to_client(view.to_image_clamped(point));
    let (a, b) = (to(start), to(end));
    let pad = scaled_px(STROKE + 2, dpi).max(2);
    RECT {
        left: a.x.min(b.x) - pad,
        top: a.y.min(b.y) - pad,
        right: a.x.max(b.x) + pad,
        bottom: a.y.max(b.y) + pad,
    }
}

/// Appends one freehand point, ignoring sub-pixel jitter and, once the cap is
/// reached, extending the last point instead of allocating another. Returns the
/// segment that actually changed so only that part of the window is invalidated.
fn add_stroke_point(points: &mut Vec<POINT>, point: POINT) -> Option<(POINT, POINT)> {
    let last = *points.last()?;
    if (point.x - last.x).abs() + (point.y - last.y).abs() < 2 {
        return None;
    }
    if points.len() >= MAX_STROKE_POINTS {
        // The segment start is the second-to-last kept point: the last one is
        // about to move, so the dirty rectangle must cover the old segment too.
        let from = points
            .get(points.len().saturating_sub(2))
            .copied()
            .unwrap_or(last);
        if let Some(last) = points.last_mut() {
            *last = point;
        }
        Some((from, point))
    } else {
        points.push(point);
        Some((last, point))
    }
}

/// Client rectangle covering one new segment plus its stroke width; the window
/// repaints the scene off-screen, so the old preview is replaced without an
/// erase flicker.
fn stroke_segment_rect(view: &View, from: POINT, to: POINT, width: i32, dpi: u32) -> RECT {
    let a = view.to_client(view.to_image_clamped(from));
    let b = view.to_client(view.to_image_clamped(to));
    let pad = scaled_px(width.max(1) + 3, dpi).max(3);
    RECT {
        left: a.x.min(b.x) - pad,
        top: a.y.min(b.y) - pad,
        right: a.x.max(b.x) + pad,
        bottom: a.y.max(b.y) + pad,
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

fn thick_point(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    radius: i32,
    color: [u8; 3],
) {
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let (px, py) = (x + dx, y + dy);
            if py >= 0 && py < height as i32 && px >= 0 && px < width as i32 {
                set_pixel(buffer, width, px, py, color);
            }
        }
    }
}

fn stroke_radius(line_width: i32) -> i32 {
    line_width.max(1) / 2
}

fn stroke_rect(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    a: &Annotation,
    stroke: StrokeStyle,
) {
    let (l, t, r, b) = (a.start.x, a.start.y, a.end.x, a.end.y);
    if r <= l || b <= t {
        return;
    }
    let radius = stroke_radius(stroke.width);
    let color = stroke.color;
    // Four edges with round caps: the interior stays untouched and corners are
    // covered by the end caps instead of being missed by an inward inset.
    line(buffer, width, height, POINT { x: l, y: t }, POINT { x: r - 1, y: t }, radius, color);
    line(buffer, width, height, POINT { x: l, y: b - 1 }, POINT { x: r - 1, y: b - 1 }, radius, color);
    line(buffer, width, height, POINT { x: l, y: t }, POINT { x: l, y: b - 1 }, radius, color);
    line(buffer, width, height, POINT { x: r - 1, y: t }, POINT { x: r - 1, y: b - 1 }, radius, color);
}

fn line(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    from: POINT,
    to: POINT,
    radius: i32,
    color: [u8; 3],
) {
    let (mut x, mut y) = (from.x, from.y);
    let dx = (to.x - x).abs();
    let dy = -(to.y - y).abs();
    let sx = if x < to.x { 1 } else { -1 };
    let sy = if y < to.y { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        thick_point(buffer, width, height, x, y, radius, color);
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

fn stroke_arrow(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    a: &Annotation,
    stroke: StrokeStyle,
) {
    let (from, tip) = (a.start, a.end);
    let radius = stroke_radius(stroke.width);
    line(buffer, width, height, from, tip, radius, stroke.color);
    let head = ARROW_HEAD.max(stroke.width * 3);
    let angle = ((tip.y - from.y) as f64).atan2((tip.x - from.x) as f64);
    for spread in [2.6, -2.6] {
        let point = POINT {
            x: tip.x - (head as f64 * (angle + spread).cos()).round() as i32,
            y: tip.y - (head as f64 * (angle + spread).sin()).round() as i32,
        };
        line(buffer, width, height, tip, point, radius, stroke.color);
    }
}

/// Outline ellipse inside the drag rectangle. Parametric sampling with round
/// stamps is dense enough that a width-1 outline has no visible gaps, and every
/// stamp is clipped by `set_pixel`.
fn stroke_ellipse(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    a: &Annotation,
    stroke: StrokeStyle,
) {
    let (l, t, r, b) = (a.start.x, a.start.y, a.end.x - 1, a.end.y - 1);
    if r - l < 1 || b - t < 1 {
        return;
    }
    let cx = (l + r) as f64 / 2.0;
    let cy = (t + b) as f64 / 2.0;
    let rx = (r - l) as f64 / 2.0;
    let ry = (b - t) as f64 / 2.0;
    let perimeter = std::f64::consts::PI
        * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
    let steps = (perimeter.ceil() as i64).clamp(64, 8192) as i32;
    let radius = stroke_radius(stroke.width);
    for step in 0..steps {
        let angle = std::f64::consts::TAU * f64::from(step) / f64::from(steps);
        let x = (cx + rx * angle.cos()).round() as i32;
        let y = (cy + ry * angle.sin()).round() as i32;
        thick_point(buffer, width, height, x, y, radius, stroke.color);
    }
}

/// Opaque freehand stroke: each segment plus round end caps. A single click
/// still paints a dot.
fn stroke_path(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    points: &[POINT],
    stroke: StrokeStyle,
) {
    let Some(first) = points.first().copied() else {
        return;
    };
    let radius = stroke_radius(stroke.width);
    if points.len() == 1 {
        thick_point(buffer, width, height, first.x, first.y, radius, stroke.color);
        return;
    }
    for pair in points.windows(2) {
        line(buffer, width, height, pair[0], pair[1], radius, stroke.color);
    }
}

fn mask_pixel(mask: &mut [u8], width: usize, height: usize, x: i32, y: i32) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    mask[y as usize * width + x as usize] = 1;
}

fn mask_stamp(mask: &mut [u8], width: usize, height: usize, x: i32, y: i32, radius: i32) {
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            mask_pixel(mask, width, height, x + dx, y + dy);
        }
    }
}

fn mask_line(
    mask: &mut [u8],
    width: usize,
    height: usize,
    from: POINT,
    to: POINT,
    radius: i32,
) {
    let (mut x, mut y) = (from.x, from.y);
    let dx = (to.x - x).abs();
    let dy = -(to.y - y).abs();
    let sx = if x < to.x { 1 } else { -1 };
    let sy = if y < to.y { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        mask_stamp(mask, width, height, x, y, radius);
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

/// Translucent highlighter. The whole stroke is rasterized into one binary
/// coverage mask first and blended exactly once, so a stroke crossing itself
/// (or a retraced segment) never stacks its own alpha. The mask is limited to
/// the stroke's bounding box, which is never larger than the image.
fn highlight_path(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    points: &[POINT],
    stroke: StrokeStyle,
) {
    let Some(first) = points.first().copied() else {
        return;
    };
    let radius = stroke_radius(stroke.width);
    let mut left = first.x;
    let mut top = first.y;
    let mut right = first.x;
    let mut bottom = first.y;
    for point in points {
        left = left.min(point.x);
        top = top.min(point.y);
        right = right.max(point.x);
        bottom = bottom.max(point.y);
    }
    left = left.saturating_sub(radius).max(0);
    top = top.saturating_sub(radius).max(0);
    right = right.saturating_add(radius).min(width as i32 - 1);
    bottom = bottom.saturating_add(radius).min(height as i32 - 1);
    if right < left || bottom < top {
        return;
    }
    let mask_w = (right - left + 1) as usize;
    let mask_h = (bottom - top + 1) as usize;
    let mut mask = vec![0u8; mask_w * mask_h];
    let offset = |point: POINT| POINT {
        x: point.x - left,
        y: point.y - top,
    };
    for point in points {
        let point = offset(*point);
        mask_stamp(&mut mask, mask_w, mask_h, point.x, point.y, radius);
    }
    for pair in points.windows(2) {
        mask_line(
            &mut mask,
            mask_w,
            mask_h,
            offset(pair[0]),
            offset(pair[1]),
            radius,
        );
    }
    let alpha = u32::from(HIGHLIGHT_ALPHA);
    for my in 0..mask_h {
        for mx in 0..mask_w {
            if mask[my * mask_w + mx] == 0 {
                continue;
            }
            let x = left + mx as i32;
            let y = top + my as i32;
            let index = (y as usize * width as usize + x as usize) * 3;
            if index + 3 > buffer.len() {
                continue;
            }
            for channel in 0..3 {
                let under = u32::from(buffer[index + channel]);
                let over = u32::from(stroke.color[channel]);
                buffer[index + channel] = ((under * (255 - alpha) + over * alpha + 127) / 255) as u8;
            }
        }
    }
}

/// Number labels scale with the selected stroke width so a wide shape and its
/// badge stay visually related; the value is autonumbered by composition order.
fn number_font(line_width: i32) -> i32 {
    (line_width.clamp(1, MAX_STROKE_WIDTH) * 6 + 10).clamp(MIN_FONT_PX, MAX_FONT_PX)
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

/// Blends one text mask and returns the image rectangle it actually covered.
/// The same mask is used for preview and export, so the reported bounds are the
/// exact hit-test/handle geometry for the visible pixels.
fn blend_text(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    a: &Annotation,
    style: &TextStyle,
    rasterizer: &mut dyn TextRasterizer,
) -> Option<RECT> {
    let (x0, y0) = (a.start.x, a.start.y);
    if x0 < 0 || y0 < 0 || x0 >= width as i32 || y0 >= height as i32 {
        return None;
    }
    let remaining = (width as i32 - x0).clamp(1, TEXT_MASK_MAX_WIDTH as i32) as u32;
    let max_width = if style.wrap == 0 {
        remaining
    } else {
        remaining.min(style.wrap.max(1))
    };
    let mask = rasterizer.rasterize_styled(&a.text, style, max_width)?;
    if mask.alpha.len() != mask.width as usize * mask.height as usize {
        return None;
    }
    let draw_w = mask.width.min(width - x0 as u32);
    let draw_h = mask.height.min(height - y0 as u32);
    if draw_w == 0 || draw_h == 0 {
        return None;
    }
    let color = style.color;
    for my in 0..draw_h {
        for mx in 0..draw_w {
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
    Some(RECT {
        left: x0,
        top: y0,
        right: x0 + draw_w as i32,
        bottom: y0 + draw_h as i32,
    })
}

pub struct TextMask {
    pub width: u32,
    pub height: u32,
    /// Coverage 0..=255, one byte per pixel.
    pub alpha: Vec<u8>,
}

/// Text is rasterized outside the model so the model stays pure and testable.
/// The default styled entry point forwards to the legacy single-style method,
/// keeping existing test doubles source-compatible.
pub trait TextRasterizer {
    fn rasterize(&mut self, text: &str, max_width: u32) -> Option<TextMask>;

    fn rasterize_styled(
        &mut self,
        text: &str,
        _style: &TextStyle,
        max_width: u32,
    ) -> Option<TextMask> {
        self.rasterize(text, max_width)
    }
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
        rasterize_gdi(text, max_width, TEXT_FONT_PX)
    }

    fn rasterize_styled(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: u32,
    ) -> Option<TextMask> {
        rasterize_gdi(text, max_width, style.font_px)
    }
}

/// GDI rasterization keeps the model pixel-free: only a coverage mask leaves
/// this function. Multiline layout uses `DT_WORDBREAK`, so explicit `\n` and
/// the soft-wrap width both produce exactly the drawn line breaks.
fn rasterize_gdi(text: &str, max_width: u32, font_px: i32) -> Option<TextMask> {
    let font_px = font_px.clamp(MIN_FONT_PX, MAX_FONT_PX);
    let max_width = max_width.clamp(1, TEXT_MASK_MAX_WIDTH) as i32;
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let logfont = LOGFONTW {
            lfHeight: -font_px,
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
            bottom: TEXT_MASK_MAX_HEIGHT,
        };
        DrawTextW(
            dc,
            &mut wide,
            &mut measured,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        let width = measured.right.clamp(1, max_width);
        let height = measured
            .bottom
            .clamp(font_px, TEXT_MASK_MAX_HEIGHT.min(font_px * MAX_TEXT_CHARS as i32));
        let result = draw_mask(dc, wide, width, height);
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        result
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
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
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

/// In-place editor geometry: the window hugs the frozen selection at 1:1 when
/// it fits the work area, is clamped back onto that area (negative virtual
/// coordinates included), and only scales down when the selected pixels are
/// larger than the monitor. The returned view maps client pixels to those
/// visible image pixels, so annotation coordinates stay in image space.
fn inline_geometry(width: u32, height: u32, selection: RECT, work: RECT) -> (RECT, View) {
    let width = width.max(1);
    let height = height.max(1);
    let selection_w = (selection.right - selection.left).max(1);
    let selection_h = (selection.bottom - selection.top).max(1);
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let scale = (f64::from(selection_w) / f64::from(width))
        .min(f64::from(selection_h) / f64::from(height))
        .min(f64::from(work_w) / f64::from(width))
        .min(f64::from(work_h) / f64::from(height))
        .clamp(MIN_SCALE, 1.0);
    let (dw, dh) = View::display_size(width, height, scale);
    let left = selection
        .left
        .min(work.right.saturating_sub(dw))
        .max(work.left);
    let top = selection
        .top
        .min(work.bottom.saturating_sub(dh))
        .max(work.top);
    (
        RECT {
            left,
            top,
            right: left + dw,
            bottom: top + dh,
        },
        View {
            left: 0,
            top: 0,
            scale,
            width,
            height,
        },
    )
}

/// One-row width the palette would like, including padding and gaps.
fn toolbar_natural_width(dpi: u32) -> i32 {
    let pad = scaled_px(6, dpi).max(2);
    let gap = scaled_px(6, dpi).max(2);
    let buttons: i32 = BUTTONS.iter().map(|(_, _, logical)| scaled_px(*logical, dpi)).sum();
    (pad * 2 + buttons + gap * (BUTTONS.len().saturating_sub(1) as i32))
        .min(scaled_px(TOOLBAR_MAX_LOGICAL_WIDTH, dpi))
}

/// Places the floating palette just outside the selection: above first, below
/// second, and only overlapping its bottom edge when neither side has room
/// (for example a selection covering the whole work area). The rectangle is
/// always fully inside the work area, with negative origins supported.
fn toolbar_geometry(selection: RECT, work: RECT, dpi: u32) -> (RECT, i32) {
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let width = toolbar_natural_width(dpi).min(work_w).max(1);
    let (_, height) = button_layout(width, dpi);
    let height = height.min(work_h).max(1);
    let gap = scaled_px(8, dpi).max(2);
    let mut top = selection.top - gap - height;
    if top < work.top {
        top = selection.bottom + gap;
    }
    if top + height > work.bottom {
        top = (selection.bottom - height).max(work.top);
    }
    top = top.clamp(work.top, work.bottom.saturating_sub(height).max(work.top));
    let left = selection
        .left
        .min(work.right.saturating_sub(width))
        .max(work.left);
    (
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        },
        width,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextDragKind {
    Move,
    Resize,
}

#[derive(Clone, Copy)]
struct TextDrag {
    index: usize,
    kind: TextDragKind,
    /// Image-pixel offset from the text origin to the grab point.
    grab: POINT,
    origin: POINT,
    moved: bool,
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
    edit_target: Option<usize>,
    edit_origin: POINT,
    /// Client-space top-left of the live EDIT, used to align its backdrop.
    edit_client_origin: POINT,
    edit_wrap: u32,
    edit_font: HFONT,
    edit_client_font: i32,
    edit_brush: HBRUSH,
    edit_background: COLORREF,
    composing: bool,
    style: TextStyle,
    /// Current width for shapes, freehand strokes and number badges. Text uses
    /// `style.font_px` instead.
    stroke_width: i32,
    /// Pending freehand points between button-down and button-up. Kept out of
    /// the model until release, so one stroke is one undo step.
    points: Option<Vec<POINT>>,
    selected: Option<usize>,
    /// Bounds from the last composition; exactly what was drawn.
    text_bounds: Vec<Option<RECT>>,
    text_drag: Option<TextDrag>,
    buttons: Vec<(usize, HWND)>,
    font: HFONT,
    hint: String,
    /// True for the borderless selection-hugging editor; its tools live in the
    /// separate floating palette and the image itself is never letterboxed.
    inline: bool,
    selection: RECT,
    toolbar: HWND,
    result: *mut Option<(u32, u32, Vec<u8>)>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
            if !self.edit_font.is_invalid() {
                let _ = DeleteObject(self.edit_font.into());
            }
            if !self.edit_brush.is_invalid() {
                let _ = DeleteObject(self.edit_brush.into());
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
    let skip = e.edit_target;
    match e.overlay.compose(&e.base, &mut rasterizer, skip) {
        Ok(composed) => {
            e.dib = build_dib(e.width, e.height, &composed.rgb);
            e.preview = composed.rgb;
            e.text_bounds = composed.text_bounds;
        }
        Err(error) => e.hint = error,
    }
    if !e.edit.is_invalid() {
        unsafe { refresh_edit_background(hwnd) };
    }
}

unsafe fn refresh_tool_buttons(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    for (id, label, _) in BUTTONS {
        if let Some((_, button)) = e.buttons.iter().find(|(key, _)| *key == id) {
            let text = if let Some(tool) = tool_for_button(id) {
                if e.tool == tool {
                    format!("◆ {label}")
                } else {
                    label.to_string()
                }
            } else {
                match id {
                    ID_SIZE => format!("字号 {}", e.style.font_px),
                    ID_WIDTH => format!("线宽 {}", e.stroke_width),
                    ID_RED | ID_WHITE | ID_BLACK | ID_YELLOW => {
                        let active = TEXT_COLORS
                            .iter()
                            .find(|(key, _, _)| *key == id)
                            .is_some_and(|(_, _, color)| *color == e.style.color);
                        format!("{} {label}", if active { "●" } else { "○" })
                    }
                    ID_CUSTOM => {
                        let custom = !TEXT_COLORS
                            .iter()
                            .any(|(_, _, color)| *color == e.style.color);
                        format!("{} {label}", if custom { "●" } else { "○" })
                    }
                    ID_REDO => format!("{label}{}", if e.overlay.can_redo() { "" } else { "×" }),
                    _ => label.to_string(),
                }
            };
            unsafe { set_window_text(*button, &text) };
        }
    }
    let count = if e.overlay.is_empty() {
        "尚无标注".to_string()
    } else {
        format!("已标注 {} 处", e.overlay.len())
    };
    let selection = e.selected.map_or_else(String::new, |index| {
        format!("　已选文字 #{}：拖动移动，双击编辑，手柄调宽，Delete 删除", index + 1)
    });
    let hint = format!(
        "工具：{}　{}　Ctrl+Z 撤销 / Ctrl+Y 重做{}　图片 {} × {} px",
        e.tool.label(),
        count,
        selection,
        e.width,
        e.height
    );
    e.hint = hint;
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn apply_layout(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    if e.inline {
        // The in-place window is sized from the selection; there is no
        // internal toolbar strip and no letterboxing to recompute.
        let _ = InvalidateRect(Some(hwnd), None, false);
        return;
    }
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
    let _ = InvalidateRect(Some(hwnd), None, false);
}

/// Cheap background sample so the in-place EDIT blends with the screenshot
/// instead of covering it with a white box. Averaging a small region is enough
/// for flat UI and keeps the borderless control readable on screenshots.
fn sample_background(e: &Editor, origin: POINT, wrap: u32, font_px: i32) -> [u8; 3] {
    let left = origin.x.clamp(0, e.width as i32 - 1) as u32;
    let top = origin.y.clamp(0, e.height as i32 - 1) as u32;
    let right = (left + wrap.max(8)).min(e.width);
    let bottom = (top + (font_px * 3).max(8) as u32).min(e.height);
    let mut sum = [0u64; 3];
    let mut count = 0u64;
    let step = ((right - left).max(1) as u64 * (bottom - top).max(1) as u64 / 4096).max(1);
    let mut seen = 0u64;
    for y in top..bottom {
        for x in left..right {
            seen += 1;
            if seen % step != 0 {
                continue;
            }
            let i = (y as usize * e.width as usize + x as usize) * 3;
            if i + 3 <= e.base.len() {
                sum[0] += u64::from(e.base[i]);
                sum[1] += u64::from(e.base[i + 1]);
                sum[2] += u64::from(e.base[i + 2]);
                count += 1;
            }
        }
    }
    if count == 0 {
        return [32, 32, 32];
    }
    [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
    ]
}

/// Crops the preview under the in-place text box and resamples it to
/// `client_w × client_h` BGRA pixels (top-down). The edit's client origin maps
/// to `origin` in image pixels, so a pattern brush made from this crop lands on
/// exactly the screenshot pixels the flat colour used to hide.
fn preview_texture(
    preview: &[u8],
    width: u32,
    height: u32,
    origin: POINT,
    scale: f64,
    client_w: i32,
    client_h: i32,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || client_w <= 0 || client_h <= 0 {
        return None;
    }
    if client_w > 8192 || client_h > 8192 {
        return None;
    }
    if u64::from(client_w as u32) * u64::from(client_h as u32) > 4_000_000 {
        return None;
    }
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    if preview.len() < width as usize * height as usize * 3 {
        return None;
    }
    let stride = client_w as usize * 4;
    let mut out = vec![0u8; stride * client_h as usize];
    let last_x = width as i32 - 1;
    let last_y = height as i32 - 1;
    for y in 0..client_h {
        let sy = (origin.y + (f64::from(y) / scale).floor() as i32).clamp(0, last_y) as usize;
        for x in 0..client_w {
            let sx = (origin.x + (f64::from(x) / scale).floor() as i32).clamp(0, last_x) as usize;
            let i = (sy * width as usize + sx) * 3;
            let o = y as usize * stride + x as usize * 4;
            if i + 3 <= preview.len() {
                out[o] = preview[i + 2];
                out[o + 1] = preview[i + 1];
                out[o + 2] = preview[i];
                out[o + 3] = 255;
            }
        }
    }
    Some(out)
}

/// Turns a BGRA crop into a pattern brush. GDI copies the bitmap when the
/// brush is created, so the DIB section is released immediately; on any failure
/// the caller keeps the solid fallback brush.
unsafe fn texture_brush_from_bgra(pixels: &[u8], client_w: i32, client_h: i32) -> Option<HBRUSH> {
    if client_w <= 0 || client_h <= 0 {
        return None;
    }
    let expected = client_w as usize * client_h as usize * 4;
    if pixels.len() < expected {
        return None;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: client_w,
            biHeight: -client_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap =
        unsafe { CreateDIBSection(None::<HDC>, &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        let _ = unsafe { DeleteObject(bitmap.into()) };
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), expected);
        // Make the DIB writes visible to GDI before the bitmap is consumed.
        let _ = GdiFlush();
    }
    let brush = unsafe { CreatePatternBrush(bitmap) };
    let _ = unsafe { DeleteObject(bitmap.into()) };
    if brush.is_invalid() {
        None
    } else {
        Some(brush)
    }
}

unsafe fn edit_texture_brush(e: &Editor, client_w: i32, client_h: i32) -> Option<HBRUSH> {
    // Use the placed box origin, not the anchor, so the crop still lines up if
    // the box had to be nudged back inside the editor near an edge.
    let origin = e
        .view
        .to_image(e.edit_client_origin)
        .unwrap_or(e.edit_origin);
    let pixels = preview_texture(
        &e.preview,
        e.width,
        e.height,
        origin,
        e.view.scale.clamp(MIN_SCALE, 1.0),
        client_w,
        client_h,
    )?;
    unsafe { texture_brush_from_bgra(&pixels, client_w, client_h) }
}

/// Rebuilds the EDIT's background texture after the box moved, resized or the
/// preview changed. The previous brush is always released; when the crop or the
/// pattern brush cannot be built, the existing (solid average) brush stays.
unsafe fn refresh_edit_background(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    if e.edit.is_invalid() {
        return;
    }
    let mut rect = RECT::default();
    if unsafe { GetClientRect(e.edit, &mut rect) }.is_err() || rect.right <= 0 || rect.bottom <= 0 {
        return;
    }
    let Some(brush) = (unsafe { edit_texture_brush(e, rect.right, rect.bottom) }) else {
        return;
    };
    let old = std::mem::replace(&mut e.edit_brush, brush);
    if !old.is_invalid() {
        unsafe {
            let _ = DeleteObject(old.into());
        }
    }
}

/// Subclass of the native EDIT. `WM_IME_STARTCOMPOSITION`/`ENDCOMPOSITION`
/// are sent straight to the focused control instead of being posted to the
/// message queue, so the editor's `GetMessage` loop never observes them. This
/// subclass records composition state on the editor before the control sees the
/// message, and removes itself when the box is destroyed.
unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let editor = HWND(data as *mut c_void);
    match msg {
        WM_IME_STARTCOMPOSITION => {
            if let Some(e) = unsafe { editor_state(editor) } {
                if e.edit == hwnd {
                    e.composing = true;
                }
            }
        }
        WM_IME_ENDCOMPOSITION => {
            if let Some(e) = unsafe { editor_state(editor) } {
                if e.edit == hwnd {
                    e.composing = false;
                }
            }
        }
        WM_NCDESTROY => {
            if let Some(e) = unsafe { editor_state(editor) } {
                if e.edit == hwnd {
                    e.composing = false;
                }
            }
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(edit_subclass_proc), EDIT_SUBCLASS_ID) };
        }
        // Losing focus always ends composition; clearing here also covers IMEs
        // that cancel a composition without an ENDCOMPOSITION message.
        WM_KILLFOCUS => {
            if let Some(e) = unsafe { editor_state(editor) } {
                if e.edit == hwnd {
                    e.composing = false;
                }
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

unsafe fn destroy_edit_assets(e: &mut Editor) {
    unsafe {
        if !e.edit_font.is_invalid() {
            let _ = DeleteObject(e.edit_font.into());
            e.edit_font = HFONT::default();
        }
        if !e.edit_brush.is_invalid() {
            let _ = DeleteObject(e.edit_brush.into());
            e.edit_brush = HBRUSH::default();
        }
    }
}

unsafe fn open_text_editor(hwnd: HWND, anchor: POINT, target: Option<usize>) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        if !e.edit.is_invalid() {
            return;
        }
        let (origin, mut style, initial, wrap) = match target {
            Some(index) => match (e.overlay.annotation(index), e.overlay.style(index)) {
                (Some(annotation), Some(style)) => {
                    let wrap = if style.wrap == 0 {
                        DEFAULT_TEXT_WRAP
                            .min(e.width.saturating_sub(annotation.start.x as u32).max(8))
                    } else {
                        style.wrap
                    };
                    (
                        annotation.start,
                        style,
                        annotation.text.clone(),
                        wrap,
                    )
                }
                _ => return,
            },
            None => {
                let remaining = e
                    .width
                    .saturating_sub(anchor.x.max(0) as u32)
                    .max(8);
                (
                    anchor,
                    e.style.clone(),
                    String::new(),
                    DEFAULT_TEXT_WRAP.min(remaining).max(8),
                )
            }
        };
        style.wrap = wrap;
        e.style = style.clone();
        e.selected = target;
        let scale = e.view.scale.clamp(MIN_SCALE, 1.0);
        let client_font = ((style.font_px as f64 * scale).round() as i32)
            .clamp(9, MAX_FONT_PX);
        let logfont = LOGFONTW {
            lfHeight: -client_font,
            lfWeight: 400,
            lfFaceName: face_name(),
            ..Default::default()
        };
        let font = CreateFontIndirectW(&logfont);
        if font.is_invalid() {
            e.hint = "无法创建文字输入字体".into();
            return;
        }
        let background = sample_background(e, origin, wrap, style.font_px);
        let brush = CreateSolidBrush(colorref(background));
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let pad = scaled_px(8, e.dpi).max(2);
        let left = e.view.to_client(origin).x.min((client.right - pad).max(0));
        let top = e.view.to_client(origin).y.min((client.bottom - pad).max(0));
        let width = ((f64::from(wrap) * scale).round() as i32)
            .max(48)
            .min((client.right - left - pad).max(48));
        let height = (client_font * 3 + pad * 2).max(client_font + pad);
        let edit = match CreateWindowExW(
            Default::default(),
            windows::core::w!("EDIT"),
            windows::core::w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WINDOW_STYLE(
                    (ES_MULTILINE
                        | ES_AUTOVSCROLL
                        | ES_WANTRETURN
                        | ES_NOHIDESEL) as u32,
                ),
            left,
            top,
            width,
            height,
            Some(hwnd),
            None,
            None,
            None,
        ) {
            Ok(edit) => edit,
            Err(_) => {
                let _ = DeleteObject(font.into());
                let _ = DeleteObject(brush.into());
                e.hint = "无法创建文字输入框".into();
                return;
            }
        };
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
        SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(MAX_TEXT_CHARS)), None);
        // Observe IME composition, which is sent to the control and never
        // reaches the editor's own message loop.
        let _ = SetWindowSubclass(
            edit,
            Some(edit_subclass_proc),
            EDIT_SUBCLASS_ID,
            hwnd.0 as usize,
        );
        if !initial.is_empty() {
            let _ = SetWindowTextW(edit, &HSTRING::from(initial));
        }
        e.edit = edit;
        e.edit_target = target;
        e.edit_origin = origin;
        e.edit_client_origin = POINT { x: left, y: top };
        e.edit_wrap = wrap;
        e.edit_font = font;
        e.edit_client_font = client_font;
        e.edit_brush = brush;
        e.edit_background = colorref(background);
        e.composing = false;
        rebuild_preview(hwnd);
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1)));
        fit_edit_height(hwnd);
        refresh_tool_buttons(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Grows the borderless EDIT to its wrapped line count so a multi-line label
/// stays fully visible while typing. Width stays at the soft-wrap width.
unsafe fn fit_edit_height(hwnd: HWND) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        if e.edit.is_invalid() {
            return;
        }
        let mut rect = RECT::default();
        if GetClientRect(e.edit, &mut rect).is_err() {
            return;
        }
        let lines = SendMessageW(e.edit, EM_GETLINECOUNT, None, None).0.max(1) as i32;
        let line = (e.edit_client_font + e.edit_client_font / 2 + 2).max(10);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let top = e.view.to_client(e.edit_origin).y;
        let max_h = (client.bottom - top - scaled_px(8, e.dpi)).max(line * 2);
        let height = (lines * line + scaled_px(6, e.dpi)).clamp(line * 2, max_h);
        if rect.bottom == height {
            return;
        }
        let _ = SetWindowPos(
            e.edit,
            None,
            0,
            0,
            rect.right,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        refresh_edit_background(hwnd);
    }
}

unsafe fn commit_text(hwnd: HWND) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        let edit = std::mem::take(&mut e.edit);
        if edit.is_invalid() {
            e.edit_target = None;
            return;
        }
        let len = GetWindowTextLengthW(edit);
        let mut buffer = vec![0u16; len as usize + 1];
        GetWindowTextW(edit, &mut buffer);
        let text = String::from_utf16_lossy(&buffer[..len as usize]);
        let _ = DestroyWindow(edit);
        let _ = SetFocus(Some(hwnd));
        destroy_edit_assets(e);
        e.composing = false;
        let target = e.edit_target.take();
        let origin = e.edit_origin;
        let wrap = e.edit_wrap;
        let style = e.style.clone();
        if text.trim_end().is_empty() {
            e.hint = if target.is_some() {
                "文字不能为空，已保留原文".into()
            } else {
                "未输入文字，已取消".into()
            };
            rebuild_preview(hwnd);
            refresh_tool_buttons(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            return;
        }
        match target {
            Some(index) => {
                // Text, width and any toolbar size/colour chosen while the box
                // was open are one undo step.
                e.overlay.begin_gesture();
                let replaced = e.overlay.replace_text(index, &text);
                if replaced.is_ok() {
                    let _ = e.overlay.set_text_wrap(index, wrap);
                    let _ = e.overlay.set_text_style(index, style.font_px, style.color);
                }
                e.overlay.end_gesture();
                match replaced {
                    Ok(()) => {
                        e.selected = Some(index);
                        e.style = e.overlay.style(index).unwrap_or_default();
                        e.hint = "已更新文字，Ctrl+Z 可撤销".into();
                    }
                    Err(error) => e.hint = error,
                }
            }
            None => {
                let mut style = e.style.clone();
                style.wrap = wrap;
                match e.overlay.push_text(origin, &text, &style) {
                    Ok(index) => {
                        e.selected = Some(index);
                        e.style = style;
                        e.hint = "已添加文字，Ctrl+Z 可撤销".into();
                    }
                    Err(error) => e.hint = error,
                }
            }
        }
        rebuild_preview(hwnd);
        refresh_tool_buttons(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn cancel_text(hwnd: HWND) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    let edit = std::mem::take(&mut e.edit);
    if !edit.is_invalid() {
        unsafe {
            let _ = DestroyWindow(edit);
            let _ = SetFocus(Some(hwnd));
        }
    }
    if e.edit_target.is_none() && edit.is_invalid() {
        return;
    }
    e.edit_target = None;
    e.composing = false;
    unsafe {
        destroy_edit_assets(e);
        rebuild_preview(hwnd);
        refresh_tool_buttons(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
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
    if in_edit {
        // IME composition owns Enter/Escape until it ends: Enter must select a
        // candidate or insert a newline, never commit the annotation.
        if msg.message == WM_IME_STARTCOMPOSITION {
            e.composing = true;
            return false;
        }
        if msg.message == WM_IME_ENDCOMPOSITION {
            e.composing = false;
            return false;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            if e.composing {
                return false;
            }
            unsafe { cancel_text(hwnd) };
            return true;
        }
        if msg.message == WM_CHAR && msg.wParam.0 == 27 && !e.composing {
            return true;
        }
        // Deliberately no VK_RETURN branch: TranslateMessage turns it into the
        // newline the multiline EDIT inserts, and IME sees it first.
    }
    if !in_edit
        && msg.message == WM_KEYDOWN
        && msg.wParam.0 == VK_Z.0 as usize
        && GetKeyState(VK_CONTROL.0 as i32) < 0
    {
        if let Some(e) = unsafe { editor_state(hwnd) } {
            if e.text_drag.take().is_some() || e.points.take().is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if e.overlay.undo() {
                e.selected = None;
                unsafe { rebuild_preview(hwnd) };
                if let Some(e) = editor_state(hwnd) {
                    e.hint = "已撤销上一步操作".into();
                }
            } else if let Some(e) = editor_state(hwnd) {
                e.hint = "没有可撤销的操作".into();
            }
            unsafe {
                refresh_tool_buttons(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        return true;
    }
    if !in_edit
        && msg.message == WM_KEYDOWN
        && msg.wParam.0 == VK_Y.0 as usize
        && GetKeyState(VK_CONTROL.0 as i32) < 0
    {
        if let Some(e) = unsafe { editor_state(hwnd) } {
            if e.points.take().is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if e.overlay.redo() {
                e.selected = None;
                unsafe { rebuild_preview(hwnd) };
                if let Some(e) = editor_state(hwnd) {
                    e.hint = "已重做上一步操作".into();
                }
            } else if let Some(e) = editor_state(hwnd) {
                e.hint = "没有可重做的操作".into();
            }
            unsafe {
                refresh_tool_buttons(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        return true;
    }
    if !in_edit
        && msg.message == WM_KEYDOWN
        && msg.wParam.0 == VK_DELETE.0 as usize
        && unsafe { editor_state(hwnd) }.is_some_and(|e| e.selected.is_some())
    {
        if let Some(e) = unsafe { editor_state(hwnd) } {
            if let Some(index) = e.selected.take() {
                if e.overlay.remove(index) {
                    unsafe { rebuild_preview(hwnd) };
                    if let Some(e) = editor_state(hwnd) {
                        e.hint = "已删除选中的文字，Ctrl+Z 可撤销".into();
                    }
                }
            }
            unsafe {
                refresh_tool_buttons(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        return true;
    }
    if !in_edit && msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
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
        if let Some(e) = editor_state(hwnd) {
            let toolbar = std::mem::take(&mut e.toolbar);
            if !toolbar.is_invalid() {
                let _ = DestroyWindow(toolbar);
            }
        }
        let _ = DestroyWindow(hwnd);
    }
}

/// Draws the flattened snapshot into `dc` in one StretchDIBits call. Kept
/// separate so a synthetic DIB target can verify the compositor without a
/// visible window or a screen capture.
unsafe fn blit_image(dc: HDC, view: &View, width: u32, height: u32, dib: &[u8]) {
    let (dw, dh) = view.display();
    if dib.is_empty() || dw <= 0 || dh <= 0 {
        return;
    }
    unsafe {
        let _ = StretchDIBits(
            dc,
            view.left,
            view.top,
            dw,
            dh,
            0,
            0,
            width as i32,
            height as i32,
            Some(dib.as_ptr().cast()),
            &dib_info(width, height),
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn fill_background(dc: HDC, client: RECT) {
    unsafe {
        let background = CreateSolidBrush(COLORREF(0x0020_2020));
        FillRect(dc, &client, background);
        let _ = DeleteObject(background.into());
    }
}

/// Client-space right-handle for adjusting a text item's wrap width.
fn text_handle_rect(view: &View, bounds: RECT, right: i32, dpi: u32) -> RECT {
    let mid = (bounds.top + bounds.bottom) / 2;
    let center = view.to_client(POINT {
        x: right.max(bounds.left + 1) - 1,
        y: mid,
    });
    let side = scaled_px(9, dpi).max(6);
    RECT {
        left: center.x - side / 2,
        top: center.y - side / 2,
        right: center.x + side / 2 + 1,
        bottom: center.y + side / 2 + 1,
    }
}

/// The handle follows the configured soft-wrap edge, not merely the longest
/// rendered line, so it can widen a short paragraph as well as narrow it.
fn selection_right(e: &Editor, index: usize, bounds: RECT) -> i32 {
    let wrap = e.overlay.style(index).map_or(0, |style| style.wrap);
    if wrap == 0 {
        return bounds.right;
    }
    e.overlay
        .annotation(index)
        .map_or(bounds.right, |annotation| {
            (annotation.start.x + wrap as i32).min(e.width as i32)
        })
}

/// Selection chrome is drawn only in the scene, never into `preview`, so the
/// exported image contains exactly the text and nothing from the editor UI.
unsafe fn draw_selection(dc: HDC, e: &Editor) {
    let Some(index) = e.selected else { return };
    if e.edit_target == Some(index) {
        return;
    }
    let Some(bounds) = e.text_bounds.get(index).copied().flatten() else {
        return;
    };
    let top_left = e.view.to_client(POINT {
        x: bounds.left,
        y: bounds.top,
    });
    let bottom_right = e.view.to_client(POINT {
        x: bounds.right - 1,
        y: bounds.bottom - 1,
    });
    let outline = RECT {
        left: top_left.x - 1,
        top: top_left.y - 1,
        right: bottom_right.x + 1,
        bottom: bottom_right.y + 1,
    };
    unsafe {
        let brush = CreateSolidBrush(colorref([32, 160, 255]));
        FrameRect(dc, &outline, brush);
        let handle = text_handle_rect(&e.view, bounds, selection_right(e, index, bounds), e.dpi);
        FillRect(dc, &handle, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Applies the current toolbar size/colour to the selected text (when any) and
/// refreshes the preview, so the style buttons affect both new and existing
/// text without hidden state. While the in-place box is open the style is shown
/// live in that box and committed with its text instead of being pushed early.
unsafe fn apply_text_style(hwnd: HWND) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        let style = e.style.clone();
        let editing = !e.edit.is_invalid();
        if !editing {
            if let Some(index) = e.selected {
                let _ = e.overlay.set_text_style(index, style.font_px, style.color);
            }
            rebuild_preview(hwnd);
        }
        refresh_tool_buttons(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    if unsafe { editor_state(hwnd) }.is_some_and(|e| !e.edit.is_invalid()) {
        unsafe { refresh_edit_font(hwnd) };
    }
}

/// Resizes and recolours the live EDIT from `e.style`. Returns keyboard focus to
/// the box, because the palette is a separate top-level window.
unsafe fn refresh_edit_font(hwnd: HWND) {
    unsafe {
        let Some(e) = editor_state(hwnd) else { return };
        if e.edit.is_invalid() {
            return;
        }
        let scale = e.view.scale.clamp(MIN_SCALE, 1.0);
        let client_font = ((e.style.font_px as f64 * scale).round() as i32).clamp(9, MAX_FONT_PX);
        if client_font != e.edit_client_font {
            let logfont = LOGFONTW {
                lfHeight: -client_font,
                lfWeight: 400,
                lfFaceName: face_name(),
                ..Default::default()
            };
            let font = CreateFontIndirectW(&logfont);
            if !font.is_invalid() {
                SendMessageW(e.edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
                let old = std::mem::replace(&mut e.edit_font, font);
                if !old.is_invalid() {
                    let _ = DeleteObject(old.into());
                }
                e.edit_client_font = client_font;
            }
        }
        fit_edit_height(hwnd);
        let _ = InvalidateRect(Some(e.edit), None, true);
        let _ = SetFocus(Some(e.edit));
    }
}

fn choose_custom_color(hwnd: HWND, initial: [u8; 3]) -> Option<[u8; 3]> {
    let mut custom = [COLORREF(0); 16];
    let mut dialog = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: colorref(initial),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    if unsafe { ChooseColorW(&mut dialog) }.as_bool() {
        let value = dialog.rgbResult.0;
        Some([
            (value & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            ((value >> 16) & 0xff) as u8,
        ])
    } else {
        None
    }
}

/// Paints one complete frame into `dc`. No window DC is touched here, so the
/// caller can present the result in a single BitBlt.
unsafe fn draw_editor_scene(dc: HDC, e: &Editor, client: RECT) {
    unsafe {
        if !e.inline {
            fill_background(dc, client);
        }
        blit_image(dc, &e.view, e.width, e.height, &e.dib);

        let (dw, dh) = e.view.display();
        if !e.inline {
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
        }

        draw_selection(dc, e);

        if let Some((start, end)) = e.drag {
            let color = colorref(e.style.color);
            let preview_width = if e.tool == Tool::Mosaic {
                1
            } else {
                scaled_px(e.stroke_width, e.dpi).max(1)
            };
            let pen = CreatePen(PS_SOLID, preview_width, color);
            let old = SelectObject(dc, pen.into());
            let to = |p: POINT| -> POINT { e.view.to_client(e.view.to_image_clamped(p)) };
            let (a, b) = (to(start), to(end));
            match e.tool {
                Tool::Rect | Tool::Mosaic | Tool::Ellipse => {
                    if e.tool == Tool::Ellipse {
                        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                        let (left, top) = (a.x.min(b.x), a.y.min(b.y));
                        let (right, bottom) = (a.x.max(b.x) - 1, a.y.max(b.y) - 1);
                        if right > left && bottom > top {
                            let _ = Ellipse(dc, left, top, right, bottom);
                        }
                        SelectObject(dc, old_brush);
                    } else {
                        let _ = MoveToEx(dc, a.x, a.y, None);
                        let _ = LineTo(dc, b.x, a.y);
                        let _ = LineTo(dc, b.x, b.y);
                        let _ = LineTo(dc, a.x, b.y);
                        let _ = LineTo(dc, a.x, a.y);
                    }
                }
                Tool::Arrow => {
                    let _ = MoveToEx(dc, a.x, a.y, None);
                    let _ = LineTo(dc, b.x, b.y);
                }
                Tool::Pen | Tool::Highlight | Tool::Number | Tool::Text => {}
            }
            SelectObject(dc, old);
            let _ = DeleteObject(pen.into());
        }

        // Freehand preview is drawn from the pending points only; the committed
        // pixels are composed from the same points through the model rasterizer.
        if let Some(points) = e.points.as_ref() {
            if !points.is_empty() {
                let color = colorref(e.style.color);
                let width = scaled_px(e.stroke_width, e.dpi).max(1);
                let pen = CreatePen(PS_SOLID, width, color);
                let old = SelectObject(dc, pen.into());
                let client_points: Vec<POINT> = points
                    .iter()
                    .map(|point| e.view.to_client(*point))
                    .collect();
                if client_points.len() >= 2 {
                    let _ = Polyline(dc, &client_points);
                } else if let Some(point) = client_points.first() {
                    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                    let radius = width / 2 + 1;
                    let _ = Ellipse(
                        dc,
                        point.x - radius,
                        point.y - radius,
                        point.x + radius,
                        point.y + radius,
                    );
                    SelectObject(dc, old_brush);
                }
                SelectObject(dc, old);
                let _ = DeleteObject(pen.into());
            }
        }

        let hint = hint_rect(client.right, client.bottom, e.dpi);
        if !e.inline {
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
        }
        let _ = hint;
    }
}

/// Composes the whole client into an off-screen bitmap and presents it with a
/// single BitBlt over the invalidated region. On the rare allocation failure it
/// falls back to drawing directly, but still never erases the window first.
unsafe fn paint_editor(hwnd: HWND, dc: HDC, paint: RECT) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let Some(e) = (unsafe { editor_state(hwnd) }) else {
        fill_background(dc, client);
        return;
    };
    if client.right <= client.left || client.bottom <= client.top {
        return;
    }
    unsafe {
        let memory = CreateCompatibleDC(Some(dc));
        if !memory.is_invalid() {
            let bitmap = CreateCompatibleBitmap(dc, client.right, client.bottom);
            if !bitmap.is_invalid() {
                let old = SelectObject(memory, bitmap.into());
                let saved = SaveDC(memory);
                // Compose only the invalidated area; the single BitBlt below
                // presents exactly that region.
                let _ = IntersectClipRect(memory, paint.left, paint.top, paint.right, paint.bottom);
                draw_editor_scene(memory, e, client);
                let _ = RestoreDC(memory, saved);
                let (pw, ph) = (paint.right - paint.left, paint.bottom - paint.top);
                if pw > 0 && ph > 0 {
                    let _ = BitBlt(
                        dc,
                        paint.left,
                        paint.top,
                        pw,
                        ph,
                        Some(memory),
                        paint.left,
                        paint.top,
                        SRCCOPY,
                    );
                }
                SelectObject(memory, old);
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(memory);
                return;
            }
            let _ = DeleteDC(memory);
        }
        draw_editor_scene(dc, e, client);
    }
}

/// Commits the pending freehand stroke as one undoable item. Called on button
/// release and when capture is lost, so a stroke is never silently discarded.
unsafe fn finish_stroke(hwnd: HWND, commit: bool) {
    let Some(e) = (unsafe { editor_state(hwnd) }) else { return };
    let Some(points) = e.points.take() else { return };
    if commit && e.tool.freehand() {
        let style = StrokeStyle {
            color: e.style.color,
            width: e.stroke_width,
        };
        match e.overlay.push_stroke(e.tool, &points, &style) {
            Ok(_) => e.hint = format!("已添加{}，Ctrl+Z 可撤销", e.tool.label()),
            Err(error) => e.hint = error,
        }
    }
    unsafe {
        rebuild_preview(hwnd);
        refresh_tool_buttons(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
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
            // A pending text box is committed, never silently discarded. The
            // same click only dismisses the box; it must not start a new one.
            if unsafe { editor_state(hwnd) }.is_some_and(|e| !e.edit.is_invalid()) {
                unsafe { commit_text(hwnd) };
                return LRESULT(0);
            }
            let point = client_point(lp);
            let mut capture = false;
            let mut rectangle = false;
            let mut numbered = false;
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if let Some(image) = e.view.to_image(point) {
                    if e.tool == Tool::Text {
                        if let Some(index) = e.selected {
                            if let Some(bounds) = e.text_bounds.get(index).copied().flatten() {
                                let handle = text_handle_rect(
                                    &e.view,
                                    bounds,
                                    selection_right(e, index, bounds),
                                    e.dpi,
                                );
                                if point.x >= handle.left
                                    && point.x < handle.right
                                    && point.y >= handle.top
                                    && point.y < handle.bottom
                                {
                                    if let Some(annotation) = e.overlay.annotation(index) {
                                        e.text_drag = Some(TextDrag {
                                            index,
                                            kind: TextDragKind::Resize,
                                            grab: POINT { x: 0, y: 0 },
                                            origin: annotation.start,
                                            moved: false,
                                        });
                                        capture = true;
                                    }
                                }
                            }
                        }
                        if !capture {
                            if let Some(index) = e.overlay.hit_test(image, &e.text_bounds) {
                                if let (Some(annotation), Some(style)) = (
                                    e.overlay.annotation(index),
                                    e.overlay.style(index),
                                ) {
                                    e.selected = Some(index);
                                    e.style = style;
                                    e.text_drag = Some(TextDrag {
                                        index,
                                        kind: TextDragKind::Move,
                                        grab: POINT {
                                            x: image.x - annotation.start.x,
                                            y: image.y - annotation.start.y,
                                        },
                                        origin: annotation.start,
                                        moved: false,
                                    });
                                    capture = true;
                                }
                            }
                        }
                        if !capture {
                            e.selected = None;
                            e.drag = Some((point, point));
                            capture = true;
                            rectangle = true;
                        }
                    } else if e.tool == Tool::Number {
                        e.selected = None;
                        e.drag = None;
                        let style = StrokeStyle {
                            color: e.style.color,
                            width: e.stroke_width,
                        };
                        match e.overlay.push_number(image, &style) {
                            Ok(_) => {
                                e.hint = "已添加序号，Ctrl+Z 可撤销".into();
                                numbered = true;
                            }
                            Err(error) => e.hint = error,
                        }
                    } else if e.tool.freehand() {
                        e.selected = None;
                        e.drag = None;
                        // One press = one point; the model turns a click into a
                        // round dot and a drag into a connected stroke.
                        e.points = Some(vec![image]);
                        capture = true;
                    } else if e.tool.sweeping() {
                        e.selected = None;
                        e.drag = Some((point, point));
                        capture = true;
                        rectangle = true;
                    }
                }
            }
            if capture {
                unsafe {
                    SetCapture(hwnd);
                    refresh_tool_buttons(hwnd);
                    let dirty = if rectangle {
                        editor_state(hwnd).and_then(|e| {
                            e.drag
                                .map(|(start, end)| drag_preview_rect(&e.view, start, end, e.dpi))
                        })
                    } else {
                        None
                    };
                    let _ = InvalidateRect(
                        Some(hwnd),
                        dirty.as_ref().map(|rect| rect as *const RECT),
                        false,
                    );
                }
            }
            if numbered {
                unsafe {
                    rebuild_preview(hwnd);
                    refresh_tool_buttons(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if unsafe { editor_state(hwnd) }.is_some_and(|e| !e.edit.is_invalid()) {
                unsafe { commit_text(hwnd) };
                return LRESULT(0);
            }
            let point = client_point(lp);
            let mut open = None;
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if e.tool == Tool::Text {
                    if let Some(image) = e.view.to_image(point) {
                        if let Some(index) = e.overlay.hit_test(image, &e.text_bounds) {
                            if let Some(annotation) = e.overlay.annotation(index) {
                                open = Some((annotation.start, index));
                            }
                        }
                    }
                }
                e.text_drag = None;
            }
            if let Some((origin, index)) = open {
                unsafe {
                    let _ = ReleaseCapture();
                    open_text_editor(hwnd, origin, Some(index));
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if wp.0 & 1 != 0 {
                if let Some(e) = unsafe { editor_state(hwnd) } {
                    if let Some(mut points) = e.points.take() {
                        let image = e.view.to_image_clamped(client_point(lp));
                        if let Some((from, to)) = add_stroke_point(&mut points, image) {
                            let dirty =
                                stroke_segment_rect(&e.view, from, to, e.stroke_width, e.dpi);
                            e.points = Some(points);
                            let _ = InvalidateRect(Some(hwnd), Some(&dirty), false);
                        } else {
                            e.points = Some(points);
                        }
                        return LRESULT(0);
                    }
                    if let Some(mut drag) = e.text_drag {
                        let image = e.view.to_image_clamped(client_point(lp));
                        if !drag.moved {
                            let dx = image.x - (drag.origin.x + drag.grab.x);
                            let dy = image.y - (drag.origin.y + drag.grab.y);
                            if dx.abs() + dy.abs() > 2 {
                                e.overlay.begin_gesture();
                                drag.moved = true;
                            }
                        }
                        if drag.moved {
                            match drag.kind {
                                TextDragKind::Move => e.overlay.move_to_raw(
                                    drag.index,
                                    POINT {
                                        x: image.x - drag.grab.x,
                                        y: image.y - drag.grab.y,
                                    },
                                ),
                                TextDragKind::Resize => e.overlay.set_wrap_raw(
                                    drag.index,
                                    (image.x - drag.origin.x).max(24) as u32,
                                ),
                            }
                            e.text_drag = Some(drag);
                            unsafe {
                                rebuild_preview(hwnd);
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                        return LRESULT(0);
                    }
                    let (view, dpi) = (e.view, e.dpi);
                    let old = e
                        .drag
                        .map(|(start, end)| drag_preview_rect(&view, start, end, dpi));
                    if let Some(drag) = e.drag.as_mut() {
                        drag.1 = client_point(lp);
                        let start = drag.0;
                        let new = drag_preview_rect(&view, start, drag.1, dpi);
                        let dirty = old.map_or(new, |old| union_rect(old, new));
                        let _ = InvalidateRect(Some(hwnd), Some(&dirty), false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if unsafe { editor_state(hwnd) }.is_some_and(|e| e.points.is_some()) {
                unsafe { finish_stroke(hwnd, true) };
                return LRESULT(0);
            }
            if let Some(e) = unsafe { editor_state(hwnd) } {
                let dirty = e
                    .drag
                    .map(|(start, end)| drag_preview_rect(&e.view, start, end, e.dpi));
                e.drag = None;
                if let Some(drag) = e.text_drag.take() {
                    if drag.moved {
                        e.overlay.end_gesture();
                        unsafe { rebuild_preview(hwnd) };
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if let Some(dirty) = dirty {
                    let _ = InvalidateRect(Some(hwnd), Some(&dirty), false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if unsafe { editor_state(hwnd) }.is_some_and(|e| e.points.is_some()) {
                let _ = unsafe { ReleaseCapture() };
                unsafe { finish_stroke(hwnd, true) };
                return LRESULT(0);
            }
            let mut released_text = None;
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if let Some(drag) = e.text_drag.take() {
                    let _ = ReleaseCapture();
                    if drag.moved {
                        e.overlay.end_gesture();
                        e.hint = match drag.kind {
                            TextDragKind::Move => "已移动文字，Ctrl+Z 可撤销".into(),
                            TextDragKind::Resize => "已调整文字宽度，自动换行".into(),
                        };
                        released_text = Some(drag.index);
                    }
                }
            }
            if released_text.is_some() {
                unsafe {
                    rebuild_preview(hwnd);
                    refresh_tool_buttons(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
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
                    unsafe { open_text_editor(hwnd, a, None) };
                } else {
                    let annotation = Annotation {
                        tool,
                        start: a,
                        end: b,
                        text: String::new(),
                    };
                    let pushed = if let Some(e) = unsafe { editor_state(hwnd) } {
                        let style = StrokeStyle {
                            color: e.style.color,
                            width: e.stroke_width,
                        };
                        match e.overlay.push_shaped(annotation, &style) {
                            Ok(_) => Ok(()),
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
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            // Multiline EDIT notifications resize the in-place box; they are
            // not toolbar commands and must not be mistaken for one.
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if !e.edit.is_invalid() && lp.0 == e.edit.0 as isize {
                    if (wp.0 >> 16) as u32 == EN_CHANGE {
                        unsafe { fit_edit_height(hwnd) };
                    }
                    return LRESULT(0);
                }
            }
            let id = wp.0 & 0xffff;
            let valid = unsafe { editor_state(hwnd) }
                .is_some_and(|e| e.buttons.iter().any(|(key, h)| *key == id && h.0 as isize == lp.0));
            if valid {
                // Size/colour stay live on a text box that is being edited
                // instead of committing it first; every other command still
                // commits pending text before it runs.
                let live_style = matches!(
                    id,
                    ID_SIZE | ID_RED | ID_WHITE | ID_BLACK | ID_YELLOW | ID_CUSTOM
                );
                if !live_style {
                    unsafe {
                        if !editor_state(hwnd).is_some_and(|e| e.edit.is_invalid()) {
                            commit_text(hwnd);
                        }
                    }
                }
                match id {
                    ID_RECT | ID_ELLIPSE | ID_ARROW | ID_PEN | ID_HIGHLIGHT | ID_NUMBER
                    | ID_TEXT | ID_MOSAIC => {
                        if let Some(tool) = tool_for_button(id) {
                            if let Some(e) = unsafe { editor_state(hwnd) } {
                                e.tool = tool;
                                e.points = None;
                                e.drag = None;
                            }
                        }
                        unsafe { refresh_tool_buttons(hwnd) };
                    }
                    ID_WIDTH => {
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            let current = e.stroke_width;
                            e.stroke_width = STROKE_WIDTHS
                                .iter()
                                .copied()
                                .find(|width| *width > current)
                                .unwrap_or(STROKE_WIDTHS[0]);
                        }
                        unsafe {
                            refresh_tool_buttons(hwnd);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_SIZE => {
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            let current = e.style.font_px;
                            e.style.font_px = FONT_SIZES
                                .iter()
                                .copied()
                                .find(|size| *size > current)
                                .unwrap_or(FONT_SIZES[0]);
                        }
                        unsafe { apply_text_style(hwnd) };
                    }
                    ID_RED | ID_WHITE | ID_BLACK | ID_YELLOW => {
                        if let Some((_, _, color)) =
                            TEXT_COLORS.iter().find(|(key, _, _)| *key == id)
                        {
                            if let Some(e) = unsafe { editor_state(hwnd) } {
                                e.style.color = *color;
                            }
                            unsafe { apply_text_style(hwnd) };
                        }
                    }
                    ID_CUSTOM => {
                        let initial = unsafe { editor_state(hwnd) }
                            .map(|e| e.style.color)
                            .unwrap_or([220, 32, 32]);
                        if let Some(color) = choose_custom_color(hwnd, initial) {
                            if let Some(e) = unsafe { editor_state(hwnd) } {
                                e.style.color = color;
                            }
                            unsafe { apply_text_style(hwnd) };
                        }
                        // The modal dialog may have moved focus off a live text
                        // box even when the user cancelled.
                        if let Some(edit) = unsafe { editor_state(hwnd) }
                            .map(|e| e.edit)
                            .filter(|edit| !edit.is_invalid())
                        {
                            unsafe {
                                let _ = SetFocus(Some(edit));
                            }
                        }
                    }
                    ID_UNDO => {
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.text_drag = None;
                            e.selected = None;
                            if e.points.take().is_some() {
                                let _ = ReleaseCapture();
                            }
                        }
                        let changed = unsafe { editor_state(hwnd) }
                            .is_some_and(|e| e.overlay.undo());
                        if changed {
                            unsafe { rebuild_preview(hwnd) };
                        }
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.hint = if changed {
                                "已撤销上一步操作".into()
                            } else {
                                "没有可撤销的操作".into()
                            };
                        }
                        unsafe {
                            refresh_tool_buttons(hwnd);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    ID_REDO => {
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.text_drag = None;
                            e.selected = None;
                            if e.points.take().is_some() {
                                let _ = ReleaseCapture();
                            }
                        }
                        let changed = unsafe { editor_state(hwnd) }
                            .is_some_and(|e| e.overlay.redo());
                        if changed {
                            unsafe { rebuild_preview(hwnd) };
                        }
                        if let Some(e) = unsafe { editor_state(hwnd) } {
                            e.hint = if changed {
                                "已重做上一步操作".into()
                            } else {
                                "没有可重做的操作".into()
                            };
                        }
                        unsafe {
                            refresh_tool_buttons(hwnd);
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
        WM_CTLCOLOREDIT => {
            if let Some(e) = unsafe { editor_state(hwnd) } {
                if !e.edit.is_invalid()
                    && lp.0 == e.edit.0 as isize
                    && !e.edit_brush.is_invalid()
                {
                    let hdc = HDC(wp.0 as *mut c_void);
                    unsafe {
                        SetTextColor(hdc, colorref(e.style.color));
                        SetBkColor(hdc, e.edit_background);
                    }
                    return LRESULT(e.edit_brush.0 as isize);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_SETCURSOR => {
            let mut point = POINT::default();
            let cursor = unsafe {
                let _ = GetCursorPos(&mut point);
                let _ = ScreenToClient(hwnd, &mut point);
                let mut cursor = IDC_ARROW;
                if let Some(e) = editor_state(hwnd) {
                    if let Some(image) = e.view.to_image(point) {
                        cursor = IDC_CROSS;
                        if e.tool == Tool::Text {
                            if let Some(index) = e.selected {
                                if let Some(bounds) = e.text_bounds.get(index).copied().flatten() {
                                    let handle = text_handle_rect(
                                        &e.view,
                                        bounds,
                                        selection_right(e, index, bounds),
                                        e.dpi,
                                    );
                                    if point.x >= handle.left
                                        && point.x < handle.right
                                        && point.y >= handle.top
                                        && point.y < handle.bottom
                                    {
                                        cursor = IDC_SIZEWE;
                                    }
                                }
                            }
                            if cursor == IDC_CROSS
                                && e.overlay.hit_test(image, &e.text_bounds).is_some()
                            {
                                cursor = IDC_SIZEALL;
                            }
                        }
                    }
                }
                cursor
            };
            unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
            LRESULT(1)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                paint_editor(hwnd, dc, ps.rcPaint);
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
            if e.inline {
                let (window, view) = inline_geometry(e.width, e.height, e.selection, work);
                e.view = view;
                let font = editor_font(dpi);
                if !font.is_invalid() {
                    let old = std::mem::replace(&mut e.font, font);
                    let buttons = e.buttons.clone();
                    for (_, button) in buttons {
                        unsafe {
                            SendMessageW(
                                button,
                                WM_SETFONT,
                                Some(WPARAM(font.0 as usize)),
                                None,
                            );
                        }
                    }
                    if !old.is_invalid() {
                        unsafe {
                            let _ = DeleteObject(old.into());
                        }
                    }
                }
                let toolbar = e.toolbar;
                let (palette, _) = toolbar_geometry(e.selection, work, dpi);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOP),
                        window.left,
                        window.top,
                        window.right - window.left,
                        window.bottom - window.top,
                        SWP_NOACTIVATE,
                    );
                    if !toolbar.is_invalid() {
                        let _ = SetWindowPos(
                            toolbar,
                            Some(HWND_TOP),
                            palette.left,
                            palette.top,
                            palette.right - palette.left,
                            palette.bottom - palette.top,
                            SWP_NOACTIVATE,
                        );
                        let _ = InvalidateRect(Some(toolbar), None, true);
                    }
                    apply_layout(hwnd);
                }
                return LRESULT(0);
            }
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
                    let toolbar = (*p).toolbar;
                    if !toolbar.is_invalid() {
                        let _ = DestroyWindow(toolbar);
                        (*p).toolbar = HWND::default();
                    }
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
            style: CS_DBLCLKS,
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

fn register_toolbar_class() -> Result<(), String> {
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toolbar_wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: TOOLBAR_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS};
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册标注工具条".into());
            }
        }
        Ok(())
    }
}

unsafe extern "system" fn toolbar_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            unsafe {
                let editor = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut c_void);
                if !editor.is_invalid() {
                    SendMessageW(editor, WM_COMMAND, Some(wp), Some(lp));
                    // "完成"/"取消" destroy both windows inside the forwarded
                    // command; never touch either handle afterwards.
                    if !IsWindow(Some(editor)).as_bool() || !IsWindow(Some(hwnd)).as_bool() {
                        return LRESULT(0);
                    }
                    // Commands that open the in-place text box hand focus to
                    // it; every other command must return focus to the canvas
                    // so Ctrl+Z/Delete/Escape keep working.
                    let focus = GetFocus();
                    if focus.0.is_null()
                        || focus == hwnd
                        || IsChild(hwnd, focus).as_bool()
                    {
                        let _ = SetForegroundWindow(editor);
                        let _ = SetFocus(Some(editor));
                    }
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let brush = CreateSolidBrush(COLORREF(0x00f0_f0f0));
                FillRect(dc, &client, brush);
                let _ = DeleteObject(brush.into());
                let border = CreateSolidBrush(COLORREF(0x0070_7070));
                FrameRect(dc, &client, border);
                let _ = DeleteObject(border.into());
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Creates the palette as a real top-level, borderless popup owned by the
/// editor. Child buttons therefore keep their native theming and send
/// `WM_COMMAND` to the palette, which forwards it to the editor.
unsafe fn create_palette(
    editor: HWND,
    selection: RECT,
    work: RECT,
    dpi: u32,
) -> Result<(HWND, Vec<(usize, HWND)>), String> {
    unsafe {
        register_toolbar_class()?;
        let (rect, _) = toolbar_geometry(selection, work, dpi);
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| e.to_string())?;
        let toolbar = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            TOOLBAR_CLASS,
            windows::core::w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            Some(editor),
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| format!("无法创建标注工具条：{e}"))?;
        SetWindowLongPtrW(toolbar, GWLP_USERDATA, editor.0 as isize);
        let font = editor_state(editor).map(|e| e.font).unwrap_or_default();
        let mut buttons = Vec::new();
        for (id, label, _) in BUTTONS {
            let button = CreateWindowExW(
                Default::default(),
                windows::core::w!("BUTTON"),
                &HSTRING::from(label),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                0,
                0,
                1,
                1,
                Some(toolbar),
                Some(HMENU(id as *mut c_void)),
                None,
                None,
            )
            .map_err(|e| format!("无法创建标注工具按钮：{e}"))?;
            if !font.is_invalid() {
                SendMessageW(
                    button,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    None,
                );
            }
            buttons.push((id, button));
        }
        apply_palette_layout(toolbar, dpi, rect.right - rect.left, &buttons);
        Ok((toolbar, buttons))
    }
}

/// Buttons always wrap inside the palette width, even when the selection sits
/// against a screen edge and the natural one-row width had to be clamped.
unsafe fn apply_palette_layout(
    toolbar: HWND,
    dpi: u32,
    width: i32,
    controls: &[(usize, HWND)],
) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(toolbar, &mut client);
        let width = if client.right > 0 { client.right } else { width };
        let (buttons, _) = button_layout(width, dpi);
        for (id, rect) in buttons {
            if let Some((_, control)) = controls.iter().find(|(key, _)| *key == id) {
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
    }
}

/// Shared modal loop for both presentations. `inline` is `Some(selection)` for
/// the borderless selection-hugging editor and `None` for the legacy centred
/// editor window (kept for callers that have no screen rectangle).
fn run_editor(
    owner: HWND,
    width: u32,
    height: u32,
    rgb: &[u8],
    window: RECT,
    view: View,
    work: RECT,
    dpi: u32,
    inline: Option<RECT>,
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
            edit_target: None,
            edit_origin: POINT::default(),
            edit_client_origin: POINT::default(),
            edit_wrap: DEFAULT_TEXT_WRAP,
            edit_font: HFONT::default(),
            edit_client_font: 16,
            edit_brush: HBRUSH::default(),
            edit_background: COLORREF(0x0020_2020),
            composing: false,
            style: TextStyle::default(),
            stroke_width: STROKE,
            points: None,
            selected: None,
            text_bounds: Vec::new(),
            text_drag: None,
            buttons: Vec::new(),
            font: editor_font(dpi),
            hint: String::new(),
            inline: inline.is_some(),
            selection: inline.unwrap_or_default(),
            toolbar: HWND::default(),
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
        let title = windows::core::w!("牧龙截图 · 标注");
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            EDITOR_CLASS,
            title,
            WS_POPUP | WS_CLIPCHILDREN,
            window.left,
            window.top,
            (window.right - window.left).max(2),
            (window.bottom - window.top).max(2),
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

        if let Some(selection) = inline {
            match create_palette(hwnd, selection, work, dpi) {
                Ok((toolbar, buttons)) => {
                    if let Some(e) = editor_state(hwnd) {
                        e.toolbar = toolbar;
                        e.buttons = buttons;
                    }
                }
                Err(error) => {
                    DestroyWindow(hwnd).ok();
                    return Err(error);
                }
            }
            refresh_tool_buttons(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            if let Some(toolbar) = editor_state(hwnd).map(|e| e.toolbar) {
                if !toolbar.is_invalid() {
                    let _ = ShowWindow(toolbar, SW_SHOWNOACTIVATE);
                }
            }
        } else {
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
        }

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

/// Opens the modal annotation editor. Returns the flattened pixels only when
/// the user confirms; cancelling leaves `rgb` and the caller's image untouched.
/// Runs entirely in memory: no file, clipboard or desktop access.
pub fn edit(
    owner: HWND,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let work = monitor_work(owner_rect(owner));
        let dpi = dpi_for_owner(owner, work);
        let (client_w, client_h, view) = editor_size(width, height, work, dpi);
        let left = work.left + ((work.right - work.left) - client_w).max(0) / 2;
        let top = work.top + ((work.bottom - work.top) - client_h).max(0) / 2;
        run_editor(
            owner,
            width,
            height,
            rgb,
            RECT {
                left,
                top,
                right: left + client_w,
                bottom: top + client_h,
            },
            view,
            work,
            dpi,
            None,
        )
    }
}

/// In-place variant used by the screenshot selection toolbar: a borderless
/// window sits exactly on the frozen selection (scaled only if the pixels
/// exceed the monitor) and the palette floats just outside it. Edge-clamping,
/// negative virtual-screen origins and per-monitor DPI are all resolved from
/// `selection`, so no second centred, titled editor window is involved.
pub fn edit_in_place(
    owner: HWND,
    selection: RECT,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let work = monitor_work(selection);
        let dpi = dpi_for_rect(selection, work);
        let (window, view) = inline_geometry(width, height, selection, work);
        run_editor(
            owner,
            width,
            height,
            rgb,
            window,
            view,
            work,
            dpi,
            Some(selection),
        )
    }
}

fn dpi_for_rect(rect: RECT, work: RECT) -> u32 {
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        if windows::Win32::UI::HiDpi::GetDpiForMonitor(
            monitor,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        )
        .is_ok()
        {
            return dx.clamp(96, 768);
        }
        let _ = work;
        96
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
    fn drag_invalidation_covers_old_and_new_previews_without_repainting_everything() {
        let view = View {
            left: 20,
            top: 30,
            scale: 1.0,
            width: 400,
            height: 300,
        };
        let old = drag_preview_rect(&view, POINT { x: 50, y: 60 }, POINT { x: 80, y: 90 }, 96);
        let new = drag_preview_rect(&view, POINT { x: 120, y: 140 }, POINT { x: 160, y: 180 }, 96);
        let dirty = union_rect(old, new);
        for rect in [old, new] {
            assert!(dirty.left <= rect.left && dirty.top <= rect.top);
            assert!(dirty.right >= rect.right && dirty.bottom >= rect.bottom);
        }
        assert!(
            dirty.right - dirty.left < 220,
            "the update region stays around the two previews"
        );
        let outside = drag_preview_rect(
            &view,
            POINT {
                x: -10_000,
                y: -10_000,
            },
            POINT {
                x: 10_000,
                y: 10_000,
            },
            96,
        );
        assert_eq!(outside.left, 15);
        assert_eq!(outside.top, 25);
        assert_eq!(outside.right, 20 + 399 + 5);
        assert_eq!(outside.bottom, 30 + 299 + 5);
    }

    #[test]
    fn offscreen_composition_blits_the_snapshot_to_a_synthetic_dib() {
        // Memory DC + DIB section only: no window, screen capture or clipboard.
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 8,
                    biHeight: -8,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                    .expect("synthetic composition target");
            assert!(!bits.is_null());
            let old = SelectObject(dc, bitmap.into());
            let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
            let dib = build_dib(2, 2, &rgb);
            let view = View {
                left: 3,
                top: 2,
                scale: 1.0,
                width: 2,
                height: 2,
            };
            blit_image(dc, &view, 2, 2, &dib);
            let pixels = std::slice::from_raw_parts(bits as *const u8, 8 * 8 * 4);
            let pixel = |x: usize, y: usize| {
                let i = (y * 8 + x) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2]]
            };
            assert_eq!(pixel(3, 2), [0, 0, 255], "red source becomes BGR in the DIB");
            assert_eq!(pixel(4, 2), [0, 255, 0]);
            assert_eq!(pixel(3, 3), [255, 0, 0]);
            assert_eq!(pixel(7, 7), [0, 0, 0], "outside the image stays untouched");
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
        }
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
    fn inline_editor_hugs_selection_on_negative_coordinate_work_area() {
        let selection = RECT {
            left: -1700,
            top: 120,
            right: -1300,
            bottom: 420,
        };
        let work = RECT {
            left: -1920,
            top: 0,
            right: -960,
            bottom: 1040,
        };
        let (window, view) = inline_geometry(400, 300, selection, work);
        assert_eq!(
            window,
            RECT {
                left: -1700,
                top: 120,
                right: -1300,
                bottom: 420
            }
        );
        assert_eq!(view.scale, 1.0);
        assert_eq!((view.left, view.top), (0, 0));
        assert_eq!(view.display(), (400, 300));
    }

    #[test]
    fn inline_editor_scales_oversized_pixels_back_into_the_work_area() {
        let selection = RECT {
            left: -500,
            top: -200,
            right: 1500,
            bottom: 1200,
        };
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let (window, view) = inline_geometry(2000, 1400, selection, work);
        assert!(window.left >= work.left && window.right <= work.right);
        assert!(window.top >= work.top && window.bottom <= work.bottom);
        assert!(view.scale < 1.0);
        assert_eq!(
            view.display(),
            (window.right - window.left, window.bottom - window.top)
        );
    }

    #[test]
    fn floating_palette_prefers_outside_the_selection_and_never_leaves_work() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: -960,
            bottom: 1040,
        };
        let selection = RECT {
            left: -1900,
            top: 300,
            right: -1000,
            bottom: 700,
        };
        let (above, _) = toolbar_geometry(selection, work, 96);
        assert_eq!(above.bottom + 8, selection.top);
        assert_eq!(above.left, selection.left);
        assert!(above.left >= work.left && above.right <= work.right);

        // No room above: the palette moves below instead of covering the pixels.
        let high = RECT {
            left: -1900,
            top: 2,
            right: -1000,
            bottom: 400,
        };
        let (below, _) = toolbar_geometry(high, work, 96);
        assert_eq!(below.top, high.bottom + 8);

        // Selection filling the work area: still fully inside the monitor.
        let (inside, _) = toolbar_geometry(work, work, 192);
        assert!(inside.left >= work.left && inside.right <= work.right);
        assert!(inside.top >= work.top && inside.bottom <= work.bottom);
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

    struct CapturingMask {
        width: u32,
        height: u32,
        seen: Vec<(String, TextStyle, u32)>,
    }

    impl CapturingMask {
        fn new(width: u32, height: u32) -> Self {
            Self {
                width,
                height,
                seen: Vec::new(),
            }
        }
    }

    impl TextRasterizer for CapturingMask {
        fn rasterize(&mut self, _text: &str, _max_width: u32) -> Option<TextMask> {
            Some(TextMask {
                width: self.width,
                height: self.height,
                alpha: vec![255; (self.width * self.height) as usize],
            })
        }

        fn rasterize_styled(
            &mut self,
            text: &str,
            style: &TextStyle,
            max_width: u32,
        ) -> Option<TextMask> {
            self.seen.push((text.to_string(), style.clone(), max_width));
            self.rasterize(text, max_width)
        }
    }

    #[test]
    fn styled_multiline_text_uses_wrap_colour_and_reports_exact_bounds() {
        let mut model = overlay(80, 40);
        let style = TextStyle {
            font_px: 40,
            color: [1, 2, 3],
            wrap: 30,
        };
        let index = model
            .push_text(POINT { x: 5, y: 4 }, "一行\n第二行", &style)
            .unwrap();
        assert_eq!(index, 0);
        assert_eq!(model.style(index), Some(style.clone()));

        let base = vec![200u8; 80 * 40 * 3];
        let mut raster = CapturingMask::new(20, 6);
        let composed = model.compose(&base, &mut raster, None).unwrap();
        assert_eq!(raster.seen.len(), 1);
        assert_eq!(raster.seen[0].0, "一行\n第二行");
        assert_eq!(raster.seen[0].1, style);
        assert_eq!(raster.seen[0].2, 30, "wrap width reaches the rasterizer");
        assert_eq!(pixel(&composed.rgb, 80, 5, 4), [1, 2, 3]);
        assert_eq!(
            composed.text_bounds[index],
            Some(RECT {
                left: 5,
                top: 4,
                right: 25,
                bottom: 10
            })
        );
        assert_eq!(
            model.hit_test(POINT { x: 5, y: 4 }, &composed.text_bounds),
            Some(index)
        );
        assert_eq!(
            model.hit_test(POINT { x: 4, y: 4 }, &composed.text_bounds),
            None
        );

        // An item being edited in place is omitted from both pixels and bounds.
        let mut hidden_raster = CapturingMask::new(20, 6);
        let hidden = model
            .compose(&base, &mut hidden_raster, Some(index))
            .unwrap();
        assert_eq!(hidden.text_bounds, vec![None]);
        assert_eq!(hidden.rgb, base);
        assert!(hidden_raster.seen.is_empty());
    }

    #[test]
    fn wrap_is_clamped_and_bounds_shrink_with_the_right_handle() {
        let mut model = overlay(80, 40);
        let index = model
            .push_text(
                POINT { x: 10, y: 10 },
                "wrap me",
                &TextStyle {
                    wrap: 30,
                    ..Default::default()
                },
            )
            .unwrap();
        model.set_text_wrap(index, 500).unwrap();
        assert_eq!(model.style(index).unwrap().wrap, 80);
        model.set_text_wrap(index, 24).unwrap();
        let base = vec![0u8; 80 * 40 * 3];
        let mut raster = CapturingMask::new(24, 5);
        let _ = model.compose(&base, &mut raster, None).unwrap();
        assert_eq!(raster.seen[0].2, 24);
        // The reported drawn rectangle is what the handle is anchored to.
        let bounds = model
            .compose(&base, &mut CapturingMask::new(24, 5), None)
            .unwrap()
            .text_bounds[index]
            .unwrap();
        assert_eq!((bounds.left, bounds.right), (10, 34));
    }

    #[test]
    fn move_wrap_style_replace_delete_and_gestures_share_undo_history() {
        let mut model = overlay(100, 60);
        let a = model
            .push_text(
                POINT { x: 10, y: 10 },
                "hello",
                &TextStyle {
                    wrap: 40,
                    ..Default::default()
                },
            )
            .unwrap();
        let b = model
            .push_text(POINT { x: 20, y: 20 }, "world", &TextStyle::default())
            .unwrap();
        model.move_to(a, POINT { x: 30, y: 12 }).unwrap();
        model.set_text_wrap(a, 50).unwrap();
        model.set_text_style(a, 48, [9, 8, 7]).unwrap();
        model.replace_text(a, "hello\nagain").unwrap();
        assert!(model.remove(b));
        assert_eq!(model.len(), 1);
        assert_eq!(model.annotation(a).unwrap().start, POINT { x: 30, y: 12 });
        assert_eq!(model.annotation(a).unwrap().text, "hello\nagain");
        assert_eq!(model.style(a).unwrap().wrap, 50);
        assert_eq!(model.style(a).unwrap().font_px, 48);
        assert_eq!(model.style(a).unwrap().color, [9, 8, 7]);

        assert!(model.undo(), "delete");
        assert_eq!(model.len(), 2);
        assert!(model.undo(), "text replacement");
        assert_eq!(model.annotation(a).unwrap().text, "hello");
        assert!(model.undo(), "style");
        assert_eq!(model.style(a).unwrap().font_px, TEXT_FONT_PX);
        assert_eq!(model.style(a).unwrap().color, [220, 32, 32]);
        assert!(model.undo(), "wrap");
        assert_eq!(model.style(a).unwrap().wrap, 40);
        assert!(model.undo(), "move");
        assert_eq!(model.annotation(a).unwrap().start, POINT { x: 10, y: 10 });
        assert!(model.undo(), "second item");
        assert_eq!(model.len(), 1);
        assert!(model.undo(), "first item");
        assert!(model.is_empty());
        assert!(!model.undo());

        // One mouse gesture records one snapshot even across move+resize.
        let mut model = overlay(100, 60);
        let index = model
            .push_text(
                POINT { x: 5, y: 6 },
                "drag",
                &TextStyle {
                    wrap: 60,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(model.begin_gesture());
        model.move_to_raw(index, POINT { x: 40, y: 30 });
        model.set_wrap_raw(index, 20);
        model.end_gesture();
        assert_eq!(model.annotation(index).unwrap().start, POINT { x: 40, y: 30 });
        assert!(model.undo());
        assert_eq!(model.annotation(index).unwrap().start, POINT { x: 5, y: 6 });
        assert_eq!(model.style(index).unwrap().wrap, 60);
        assert!(model.undo(), "the push itself is still one step");
        assert!(model.is_empty());

        // A gesture with no change collapses instead of adding an empty step.
        let mut model = overlay(40, 40);
        model
            .push_text(POINT { x: 2, y: 2 }, "same", &TextStyle::default())
            .unwrap();
        assert!(model.begin_gesture());
        model.end_gesture();
        assert!(model.undo());
        assert!(model.is_empty());
    }

    #[test]
    fn handle_is_anchored_to_the_soft_wrap_edge_not_the_longest_glyph() {
        let view = View {
            left: 10,
            top: 20,
            scale: 1.0,
            width: 100,
            height: 100,
        };
        let bounds = RECT {
            left: 10,
            top: 30,
            right: 50,
            bottom: 50,
        };
        let handle = text_handle_rect(&view, bounds, 60, 96);
        assert!(handle.left > 49, "handle sits at the wrap edge, not the text edge");
        assert!(handle.left <= 69 && 69 < handle.right);
        assert!(handle.top <= 60 && 60 < handle.bottom);

        let scaled = View {
            scale: 0.5,
            ..view
        };
        let handle = text_handle_rect(&scaled, bounds, 60, 96);
        let expected = scaled.to_client(POINT { x: 59, y: 40 });
        assert!(handle.left <= expected.x && expected.x < handle.right);
        assert!(handle.top <= expected.y && expected.y < handle.bottom);
    }

    #[test]
    fn preview_texture_crops_and_resamples_at_the_edit_origin() {
        let (w, h) = (4u32, 3u32);
        let mut preview = vec![0u8; (w * h * 3) as usize];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let i = (y as usize * w as usize + x as usize) * 3;
                preview[i] = (x * 10) as u8;
                preview[i + 1] = (y * 10) as u8;
                preview[i + 2] = 100;
            }
        }
        // 1:1 crop starting exactly at the edit origin, BGRA top-down.
        let out = preview_texture(&preview, w, h, POINT { x: 1, y: 1 }, 1.0, 2, 2).unwrap();
        assert_eq!(&out[0..4], &[100, 10, 10, 255]);
        assert_eq!(&out[4..8], &[100, 10, 20, 255]);
        assert_eq!(&out[8..12], &[100, 20, 10, 255]);
        assert_eq!(&out[12..16], &[100, 20, 20, 255]);

        // A zoomed-out view samples origin + floor(client / scale); the last
        // sample clamps to the image edge instead of reading past it.
        let scaled = preview_texture(&preview, w, h, POINT { x: 0, y: 0 }, 0.5, 3, 2).unwrap();
        assert_eq!(&scaled[0..4], &[100, 0, 0, 255]);
        assert_eq!(&scaled[4..8], &[100, 0, 20, 255]);
        assert_eq!(&scaled[8..12], &[100, 0, 30, 255]);
        assert_eq!(&scaled[12..16], &[100, 20, 0, 255]);

        // A box partly outside the image clamps instead of panicking.
        let clamped = preview_texture(&preview, w, h, POINT { x: 99, y: 99 }, 1.0, 2, 2).unwrap();
        assert_eq!(&clamped[0..3], &[100, 20, 30]);
        assert!(preview_texture(&preview, w, h, POINT { x: 0, y: 0 }, 0.0, 2, 2).is_none());
        assert!(preview_texture(&preview, w, h, POINT { x: 0, y: 0 }, 1.0, 0, 2).is_none());
        assert!(preview_texture(&[], w, h, POINT { x: 0, y: 0 }, 1.0, 2, 2).is_none());
    }

    #[test]
    fn pattern_brush_for_the_edit_backdrop_is_created_and_released() {
        // Off-screen GDI only: a DIB section becomes a pattern brush and is
        // released again, so the backdrop path never depends on the screen.
        unsafe {
            let pixels = vec![17u8; 24 * 8 * 4];
            let brush = texture_brush_from_bgra(&pixels, 24, 8).expect("pattern brush");
            assert!(!brush.is_invalid());
            let _ = DeleteObject(brush.into());
            assert!(texture_brush_from_bgra(&pixels, 0, 8).is_none());
            assert!(texture_brush_from_bgra(&pixels[..10], 24, 8).is_none());
        }
    }

    #[test]
    fn gdi_rasterizer_honours_newlines_wrap_and_font_size() {
        let mut gdi = GdiText;
        let small = TextStyle {
            font_px: 20,
            ..Default::default()
        };
        let one = gdi.rasterize_styled("one", &small, 200).expect("one line");
        let two = gdi
            .rasterize_styled("one\ntwo", &small, 200)
            .expect("two lines");
        assert!(two.height > one.height, "explicit newline adds a line");
        let wrapped = gdi
            .rasterize_styled("aaaa aaaa aaaa aaaa", &small, 40)
            .expect("wrapped");
        assert!(wrapped.height > one.height, "soft wrap adds a line");
        assert!(wrapped.width <= 40);
        let large = TextStyle {
            font_px: 40,
            ..Default::default()
        };
        let big = gdi.rasterize_styled("one", &large, 200).expect("large");
        assert!(big.height > one.height, "font size changes the mask");
    }

    #[test]
    fn ellipse_outline_keeps_the_interior_and_is_clipped_to_the_image() {
        let mut model = overlay(40, 40);
        let style = StrokeStyle {
            color: [1, 2, 3],
            width: 3,
        };
        model
            .push_shaped(
                rect(Tool::Ellipse, 5, 5, 35, 25),
                &style,
            )
            .unwrap();
        let base = vec![9u8; 40 * 40 * 3];
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(pixel(&out, 40, 5, 14), style.color, "left edge drawn");
        assert_eq!(pixel(&out, 40, 19, 5), style.color, "top edge drawn");
        assert_eq!(pixel(&out, 40, 19, 14), [9, 9, 9], "centre untouched");
        assert_eq!(pixel(&out, 40, 0, 0), [9, 9, 9], "outside untouched");
        assert_eq!(pixel(&out, 40, 5, 5), [9, 9, 9], "corner outside the curve");

        // Huge coordinates are clipped, never indexed outside the buffer.
        let extreme = Annotation {
            tool: Tool::Ellipse,
            start: POINT { x: -500, y: -500 },
            end: POINT { x: 900, y: 900 },
            text: String::new(),
        };
        model.push_shaped(extreme, &style).unwrap();
        assert_eq!(model.flatten(&base, &mut text).unwrap().len(), base.len());
    }

    #[test]
    fn pen_stroke_caps_points_and_still_reaches_the_pointer() {
        let mut model = overlay(120, 120);
        let style = StrokeStyle {
            color: [250, 10, 10],
            width: 3,
        };
        let mut points = Vec::new();
        for index in 0..(MAX_STROKE_POINTS * 2) {
            points.push(POINT {
                x: (index % 100) as i32,
                y: ((index / 100) % 100) as i32,
            });
        }
        points.push(POINT { x: 110, y: 110 });
        model.push_stroke(Tool::Pen, &points, &style).unwrap();
        assert_eq!(
            model.items[0].points.len(),
            MAX_STROKE_POINTS,
            "the model never stores more than the point cap"
        );
        assert_eq!(
            *model.items[0].points.last().unwrap(),
            POINT { x: 110, y: 110 },
            "the capped stroke still follows the final pointer position"
        );
        let base = vec![0u8; 120 * 120 * 3];
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(pixel(&out, 120, 110, 110), style.color);
        assert!(model.push_stroke(Tool::Rect, &[POINT { x: 1, y: 1 }], &style).is_err());
        assert!(model.push_stroke(Tool::Pen, &[], &style).is_err());
    }

    #[test]
    fn freehand_points_filter_jitter_and_keep_the_dirty_rect_over_the_moved_tail() {
        let mut points = vec![POINT { x: 5, y: 5 }];
        assert!(add_stroke_point(&mut points, POINT { x: 6, y: 5 }).is_none());
        assert_eq!(
            add_stroke_point(&mut points, POINT { x: 10, y: 5 }),
            Some((POINT { x: 5, y: 5 }, POINT { x: 10, y: 5 }))
        );
        while points.len() < MAX_STROKE_POINTS {
            let index = points.len() as i32;
            points.push(POINT {
                x: index % 90,
                y: index / 90,
            });
        }
        let second_last = points[points.len() - 2];
        let tail = POINT { x: 60, y: 40 };
        let segment = add_stroke_point(&mut points, tail).unwrap();
        assert_eq!(points.len(), MAX_STROKE_POINTS);
        assert_eq!(*points.last().unwrap(), tail);
        assert_eq!(
            segment.0, second_last,
            "the dirty rect must include the segment whose endpoint moved"
        );
        let view = View {
            left: 0,
            top: 0,
            scale: 1.0,
            width: 100,
            height: 100,
        };
        let dirty = stroke_segment_rect(&view, segment.0, segment.1, 12, 96);
        for point in [segment.0, segment.1] {
            let client = view.to_client(point);
            assert!(dirty.left <= client.x && client.x < dirty.right);
            assert!(dirty.top <= client.y && client.y < dirty.bottom);
        }
        assert!(dirty.right - dirty.left > 12, "stroke width is padded");
    }

    #[test]
    fn highlighter_blends_once_even_where_one_stroke_crosses_itself() {
        let style = StrokeStyle {
            color: [220, 32, 32],
            width: 9,
        };
        let mut model = overlay(60, 60);
        let points = [
            POINT { x: 10, y: 30 },
            POINT { x: 50, y: 30 },
            POINT { x: 30, y: 10 },
            POINT { x: 30, y: 50 },
        ];
        model.push_stroke(Tool::Highlight, &points, &style).unwrap();
        let base = vec![200u8; 60 * 60 * 3];
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        // 200 * (255 - 96) + 220 * 96, rounded once.
        assert_eq!(pixel(&out, 60, 30, 30), [208, 137, 137]);
        // The crossing is exactly as dark as a single pass, not stacked.
        assert_eq!(pixel(&out, 60, 20, 30), [208, 137, 137]);
        // A separate highlighter item is a separate blend and is therefore
        // slightly darker, which is the expected, documented difference.
        model.push_stroke(Tool::Highlight, &points, &style).unwrap();
        let twice = model.flatten(&base, &mut text).unwrap();
        assert_ne!(pixel(&twice, 60, 30, 30), [208, 137, 137]);
    }

    #[test]
    fn numbers_autonumber_in_order_and_renumber_after_a_delete() {
        let mut model = overlay(100, 60);
        let style = StrokeStyle {
            color: [11, 22, 33],
            width: 3,
        };
        for at in [(10, 10), (30, 10), (50, 10)] {
            model
                .push_number(POINT { x: at.0, y: at.1 }, &style)
                .unwrap();
        }
        let base = vec![0u8; 100 * 60 * 3];
        let mut labels = CapturingMask::new(8, 8);
        let _ = model.compose(&base, &mut labels, None).unwrap();
        let seen: Vec<&str> = labels.seen.iter().map(|entry| entry.0.as_str()).collect();
        assert_eq!(seen, ["1", "2", "3"]);
        assert_eq!(labels.seen[0].1.color, style.color);
        assert!(labels.seen[0].1.wrap == 0);

        assert!(model.remove(1));
        let mut renumbered = CapturingMask::new(8, 8);
        let _ = model.compose(&base, &mut renumbered, None).unwrap();
        let seen: Vec<&str> = renumbered
            .seen
            .iter()
            .map(|entry| entry.0.as_str())
            .collect();
        assert_eq!(seen, ["1", "2"], "remaining badges are numbered 1..n");

        assert!(model.undo());
        let mut restored = CapturingMask::new(8, 8);
        let _ = model.compose(&base, &mut restored, None).unwrap();
        assert_eq!(restored.seen.len(), 3);
    }

    #[test]
    fn redo_restores_undo_and_new_operations_discard_the_redo_branch() {
        let mut model = overlay(20, 20);
        model.push(rect(Tool::Rect, 1, 1, 10, 10)).unwrap();
        model.push(rect(Tool::Rect, 3, 3, 12, 12)).unwrap();
        assert!(!model.can_redo());
        assert!(model.undo());
        assert_eq!(model.len(), 1);
        assert!(model.can_redo());
        assert!(model.redo());
        assert_eq!(model.len(), 2);
        assert!(!model.redo(), "the redo branch is consumed");
        assert!(!model.can_redo());

        // Undo, then draw something new: the old future is unreachable.
        assert!(model.undo());
        assert!(model.can_redo());
        model.push(rect(Tool::Ellipse, 2, 2, 18, 18)).unwrap();
        assert!(!model.can_redo());
        assert!(!model.redo());
        assert_eq!(model.len(), 2);

        // A drag gesture also clears redo once it records its snapshot.
        assert!(model.undo());
        assert!(model.can_redo());
        assert!(model.begin_gesture());
        model.end_gesture();
        assert!(!model.can_redo());

        // Text edits and styles stay in the same undo/redo history.
        let mut text = overlay(80, 40);
        let index = text
            .push_text(POINT { x: 4, y: 4 }, "one", &TextStyle::default())
            .unwrap();
        text.replace_text(index, "two").unwrap();
        text.set_text_style(index, 48, [4, 5, 6]).unwrap();
        assert!(text.undo());
        assert_eq!(text.style(index).unwrap().font_px, TEXT_FONT_PX);
        assert!(text.undo());
        assert_eq!(text.annotation(index).unwrap().text, "one");
        assert!(text.redo());
        assert_eq!(text.annotation(index).unwrap().text, "two");
        assert!(text.redo());
        assert_eq!(text.style(index).unwrap().font_px, 48);
    }

    #[test]
    fn stroke_width_and_colour_reach_the_flattened_pixels() {
        let mut model = overlay(40, 40);
        let style = StrokeStyle {
            color: [3, 200, 90],
            width: 9,
        };
        model
            .push_shaped(rect(Tool::Rect, 6, 6, 34, 34), &style)
            .unwrap();
        let base = vec![100u8; 40 * 40 * 3];
        let mut text = FixedMask {
            alpha: vec![],
            width: 0,
            height: 0,
        };
        let out = model.flatten(&base, &mut text).unwrap();
        assert_eq!(pixel(&out, 40, 6, 20), style.color);
        assert_eq!(pixel(&out, 40, 9, 20), style.color, "wide stroke covers");
        assert_eq!(pixel(&out, 40, 20, 20), [100, 100, 100], "interior intact");
        // The default width is unchanged, so legacy items keep their look.
        assert_eq!(StrokeStyle::default().width, STROKE);
        assert_eq!(StrokeStyle::default().color, Tool::Rect.color());
    }

    #[test]
    fn compose_preview_matches_flatten_for_every_new_tool() {
        let mut model = overlay(80, 60);
        let style = StrokeStyle {
            color: [40, 120, 220],
            width: 5,
        };
        model
            .push_shaped(rect(Tool::Rect, 2, 2, 20, 20), &style)
            .unwrap();
        model
            .push_shaped(rect(Tool::Ellipse, 10, 10, 40, 40), &style)
            .unwrap();
        model
            .push_shaped(
                Annotation {
                    tool: Tool::Arrow,
                    start: POINT { x: 4, y: 50 },
                    end: POINT { x: 60, y: 30 },
                    text: String::new(),
                },
                &style,
            )
            .unwrap();
        model
            .push_stroke(
                Tool::Pen,
                &[POINT { x: 5, y: 55 }, POINT { x: 30, y: 35 }, POINT { x: 70, y: 58 }],
                &style,
            )
            .unwrap();
        model
            .push_stroke(
                Tool::Highlight,
                &[POINT { x: 6, y: 8 }, POINT { x: 70, y: 8 }],
                &style,
            )
            .unwrap();
        model.push_number(POINT { x: 50, y: 45 }, &style).unwrap();
        let base = vec![25u8; 80 * 60 * 3];
        let mut first = CapturingMask::new(8, 8);
        let composed = model.compose(&base, &mut first, None).unwrap();
        let mut second = CapturingMask::new(8, 8);
        let flattened = model.flatten(&base, &mut second).unwrap();
        assert_eq!(composed.rgb, flattened, "commit receives the preview exactly");
        assert_eq!(composed.text_bounds.len(), model.len());
        assert_eq!(composed.rgb.len(), base.len());
    }

    #[test]
    fn capped_palette_wraps_new_controls_inside_its_width() {
        for dpi in [96u32, 144, 192] {
            let width = toolbar_natural_width(dpi);
            assert!(width > 0);
            assert!(width <= scaled_px(TOOLBAR_MAX_LOGICAL_WIDTH, dpi));
            let (buttons, height) = button_layout(width, dpi);
            assert_eq!(buttons.len(), BUTTONS.len());
            for (_, rect) in &buttons {
                assert!(rect.left >= 0 && rect.right <= width);
                assert!(rect.bottom <= height);
            }
            assert_eq!(
                BUTTONS.iter().filter(|(id, _, _)| tool_for_button(*id).is_some()).count(),
                8,
                "all drawing tools are present"
            );
            assert!(WIDTH_TEST_IDS.iter().all(|id| BUTTONS.iter().any(|(key, _, _)| key == id)));
        }
        // Narrow work areas keep the palette fully on-screen and wrapped.
        let work = RECT {
            left: 0,
            top: 0,
            right: 420,
            bottom: 900,
        };
        let selection = RECT {
            left: 40,
            top: 300,
            right: 400,
            bottom: 600,
        };
        let (palette, width) = toolbar_geometry(selection, work, 96);
        assert!(width <= work.right - work.left);
        assert!(palette.left >= work.left && palette.right <= work.right);
        assert!(palette.top >= work.top && palette.bottom <= work.bottom);
    }

    const WIDTH_TEST_IDS: [usize; 3] = [ID_WIDTH, ID_REDO, ID_NUMBER];
}
