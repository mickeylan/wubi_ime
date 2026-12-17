//! Interactive, in-memory screen selection used by the standalone AI process.
//! The caller must invoke `run` on its GUI/main thread.

use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc, Mutex,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GlobalFree, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETLIMITTEXT, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = windows::core::w!("WubiAiScreenSelection");
const DONE: u32 = WM_APP + 41;
const ID_COPY: usize = 101;
const ID_CANCEL: usize = 102;

const ID_OCR: usize = 201;
const ID_TRANSLATE: usize = 202;
const ID_TABLE: usize = 203;
const ID_ASK: usize = 204;
const ID_IMAGE: usize = 205;
const ID_SAVE: usize = 206;
const ID_VISION: usize = 207;
const ID_OVERLAY: usize = 208;
const ID_PIN_IMAGE: usize = 209;
const ID_ANNOTATE: usize = 210;
const ID_LONGSHOT: usize = 211;
const ID_ADJUST: usize = 212;
const ID_TOGGLE: usize = 301;
const ID_PIN: usize = 302;
const ID_RESULT_IMAGE: usize = 303;
const ID_RESULT_SAVE: usize = 304;
const ID_FORMAT: usize = 305;
const ID_EXPORT: usize = 306;
const ID_LS_CAPTURE: usize = 401;
const ID_LS_FINISH: usize = 402;
const ID_LS_CANCEL: usize = 403;
const ID_LS_TOP: usize = 404;
const ID_LS_BOTTOM: usize = 405;
const ID_ADJUST_OK: usize = 501;
const ID_ADJUST_CANCEL: usize = 502;
const ACTIONS: [(usize, &str, i32); 13] = [
    (ID_OCR, "识字", 62),
    (ID_TRANSLATE, "翻译", 62),
    (ID_TABLE, "表格", 62),
    (ID_ASK, "文字问答", 94),
    (ID_VISION, "视觉问答", 94),
    (ID_OVERLAY, "原位翻译", 94),
    (ID_IMAGE, "复制图片", 96),
    (ID_SAVE, "另存图片", 94),
    (ID_PIN_IMAGE, "钉图", 62),
    (ID_ANNOTATE, "标注", 62),
    (ID_ADJUST, "调整", 62),
    (ID_LONGSHOT, "长截图", 62),
    (ID_CANCEL, "取消", 62),
];

const PIN_CLASS: PCWSTR = windows::core::w!("WubiAiPinnedImage");
const LS_FRAME_CLASS: PCWSTR = windows::core::w!("WubiAiLongshotFrame");
const MAGNIFIER_MIN: i32 = 90;
const MAGNIFIER_MAX: i32 = 260;
const MAGNIFIER_ZOOM: i32 = 4;
const PIN_MIN_SCALE: f64 = 0.05;
const PIN_MAX_SCALE: f64 = 4.0;
const PIN_MAX_DISPLAY_PIXELS: f64 = 40_000_000.0;
/// Ctrl+wheel stops here so a pinned image can never be dialled to invisibility.
const PIN_MIN_ALPHA: u8 = 64;
const PIN_TIMER: usize = 1;
const MK_CONTROL_KEY: usize = 0x0008;

type JobResult = Result<(String, String, Option<Vec<u8>>), String>;

/// An immutable snapshot. Every operation consumes these pixels, never the desktop again.
struct Image {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Image {
    fn dib(&self) -> Result<Vec<u8>, String> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        if self.width < 2
            || self.height < 2
            || self.width > 16384
            || self.height > 16384
            || pixels > 40_000_000
            || pixels * 3 != self.rgb.len() as u64
        {
            return Err("无效截图数据".into());
        }
        let mut out = Vec::with_capacity(40 + pixels as usize * 4);
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(self.width as i32).to_le_bytes());
        out.extend_from_slice(&(-(self.height as i32)).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB, top-down BGRX rows
        out.extend_from_slice(&(pixels as u32 * 4).to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        for rgb in self.rgb.chunks_exact(3) {
            out.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
        Ok(out)
    }

    fn bmp(&self) -> Result<Vec<u8>, String> {
        let dib = self.dib()?;
        let mut out = Vec::with_capacity(14 + dib.len());
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&dib);
        Ok(out)
    }

    /// Encode before opening/truncating the destination; never infer the format
    /// from a dialog filter while writing a different file extension.
    fn encode_for_path(&self, path: &Path) -> Result<Vec<u8>, String> {
        match path.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("png") => {
                crate::screen_png::encode_rgb(self.width, self.height, &self.rgb)
                    .map_err(|_| "无法编码 PNG 图片（数据无效或内存不足）".into())
            }
            Some(ext) if ext.eq_ignore_ascii_case("bmp") => self.bmp(),
            _ => Err("请使用 .png 或 .bmp 扩展名保存图片".into()),
        }
    }
}

// Existence of this per-user/session kernel object serializes hotkey, tray and
// legacy direct-mode processes. It changes no persistent system configuration.
struct SessionGuard(windows::Win32::Foundation::HANDLE);
impl SessionGuard {
    fn acquire() -> Result<Option<Self>, String> {
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        let user = wubi_ai_proto::win::CurrentUser::get().map_err(|e| e.to_string())?;
        let name = HSTRING::from(format!("Local\\WubiIME.Screen.{}", user.sid));
        let handle = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, &name) }
            .map_err(|e| e.to_string())?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            Ok(None)
        } else {
            Ok(Some(Self(handle)))
        }
    }
}
impl Drop for SessionGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[derive(Debug)]
struct ToolbarLayout {
    dpi: u32,
    rect: RECT,
    buttons: Vec<(usize, RECT)>,
    question: RECT,
    hint: RECT,
}

/// Pure physical-pixel layout, wrapping on narrow displays and clamping to work area.
fn toolbar_layout(selection: RECT, work: RECT, dpi: u32) -> ToolbarLayout {
    let mut effective = dpi.clamp(72, 768);
    loop {
        let layout = toolbar_layout_at(selection, work, effective);
        if layout.rect.bottom - layout.rect.top <= work.bottom - work.top || effective == 72 {
            return layout;
        }
        // On a tiny/high-scale work area, keep all actions reachable rather than
        // clipping the lower rows. Fonts use this same effective scale (minimum
        // 12pt at 96 DPI / compact rows below that).
        effective = effective.saturating_sub(12).max(72);
    }
}

fn toolbar_layout_at(selection: RECT, work: RECT, dpi: u32) -> ToolbarLayout {
    let scale = |n: i32| ((i64::from(n) * i64::from(dpi.clamp(72, 768)) + 48) / 96) as i32;
    let gap = scale(8);
    let row = scale(34);
    let width = scale(800).min((work.right - work.left).max(1));
    let mut x = gap;
    let mut y = gap;
    let mut buttons = Vec::new();
    for (id, _, logical_width) in ACTIONS {
        let w = scale(logical_width).min((width - 2 * gap).max(1));
        if x > gap && x + w + gap > width {
            x = gap;
            y += row + gap;
        }
        buttons.push((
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
    y += row + gap;
    let question = RECT {
        left: gap,
        top: y,
        right: (width - gap).max(gap + 1),
        bottom: y + row,
    };
    y += row + gap;
    let hint = RECT {
        left: gap,
        top: y,
        right: (width - gap).max(gap + 1),
        bottom: y + scale(26),
    };
    let height = hint.bottom + gap;
    let left = selection
        .left
        .clamp(work.left, (work.right - width).max(work.left));
    let preferred = if selection.bottom + gap + height <= work.bottom {
        selection.bottom + gap
    } else {
        selection.top - gap - height
    };
    let top = preferred.clamp(work.top, (work.bottom - height).max(work.top));
    ToolbarLayout {
        dpi,
        rect: RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        },
        buttons,
        question,
        hint,
    }
}

fn scaled_px(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi.clamp(96, 768)) + 48) / 96) as i32
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MagnifierLayout {
    rect: RECT,
    view: RECT,
    label: RECT,
    /// Source rectangle in snapshot-local pixels.
    source: RECT,
    zoom: i32,
}

/// Physical-pixel magnification window. The viewport size is adjustable while
/// the magnification factor stays fixed; the window is placed beside the
/// selection so it never covers the pixels being chosen, then clamped to the
/// monitor work area (including negative-coordinate monitors).
fn magnifier_layout(
    cursor: POINT,
    selection: RECT,
    work: RECT,
    snapshot: RECT,
    view_logical: i32,
    dpi: u32,
) -> MagnifierLayout {
    let dpi = dpi.clamp(96, 768);
    let border = scaled_px(2, dpi).max(1);
    let label_h = scaled_px(22, dpi).max(12);
    let gap = scaled_px(12, dpi).max(4);
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let max_view_w = (work_w - 2 * border - 2).max(32);
    let max_view_h = (work_h - 2 * border - label_h - 2).max(32);
    let requested = scaled_px(view_logical.clamp(MAGNIFIER_MIN, MAGNIFIER_MAX), dpi);
    let view_box = requested.clamp(32, 640).min(max_view_w).min(max_view_h);

    let snap_w = (snapshot.right - snapshot.left).max(1);
    let snap_h = (snapshot.bottom - snapshot.top).max(1);
    let side = (view_box / MAGNIFIER_ZOOM).max(1).min(snap_w).min(snap_h);
    let view_px = (side * MAGNIFIER_ZOOM).max(1);
    let local_x = (cursor.x - snapshot.left).clamp(0, snap_w - 1);
    let local_y = (cursor.y - snapshot.top).clamp(0, snap_h - 1);
    let sx = (local_x - side / 2).clamp(0, snap_w - side);
    let sy = (local_y - side / 2).clamp(0, snap_h - side);

    let total_w = view_px + 2 * border;
    let total_h = view_px + 2 * border + label_h;
    let right = selection.right.saturating_add(gap);
    let left = selection.left.saturating_sub(gap).saturating_sub(total_w);
    let centred_y = cursor.y - total_h / 2;
    let (mut x, mut y) = if right + total_w <= work.right {
        (right, centred_y)
    } else if left >= work.left {
        (left, centred_y)
    } else {
        let x = (cursor.x - total_w / 2).clamp(work.left, (work.right - total_w).max(work.left));
        let below = selection.bottom.saturating_add(gap);
        let above = selection.top.saturating_sub(gap).saturating_sub(total_h);
        let y = if below + total_h <= work.bottom {
            below
        } else if above >= work.top {
            above
        } else {
            centred_y
        };
        (x, y)
    };
    x = x.clamp(work.left, (work.right - total_w).max(work.left));
    y = y.clamp(work.top, (work.bottom - total_h).max(work.top));
    let rect = RECT {
        left: x,
        top: y,
        right: x + total_w,
        bottom: y + total_h,
    };
    let view = RECT {
        left: x + border,
        top: y + border,
        right: x + border + view_px,
        bottom: y + border + view_px,
    };
    let label = RECT {
        left: view.left,
        top: view.bottom + border,
        right: view.right,
        bottom: rect.bottom - border,
    };
    MagnifierLayout {
        rect,
        view,
        label,
        source: RECT {
            left: sx,
            top: sy,
            right: sx + side,
            bottom: sy + side,
        },
        zoom: MAGNIFIER_ZOOM,
    }
}

/// Nearest-neighbour sample for the magnifier. Returns a top-down BGRA buffer
/// sized to the view; transparency is forced to opaque so the desktop cannot
/// show through.
fn magnifier_pixels(
    image: &Image,
    source: RECT,
    view_width: i32,
    view_height: i32,
    zoom: i32,
) -> Vec<u8> {
    let vw = view_width.max(1) as usize;
    let vh = view_height.max(1) as usize;
    let zoom = zoom.max(1);
    let sw = (source.right - source.left).max(0) as usize;
    let sh = (source.bottom - source.top).max(0) as usize;
    if sw == 0
        || sh == 0
        || source.left < 0
        || source.top < 0
        || source.right as u32 > image.width
        || source.bottom as u32 > image.height
    {
        return vec![0; vw * vh * 4];
    }
    let image_stride = image.width as usize * 3;
    let mut out = vec![255u8; vw * vh * 4];
    for y in 0..vh {
        let sy = source.top as usize + (y as i32 / zoom) as usize;
        let sy = sy.min(source.top as usize + sh - 1);
        for x in 0..vw {
            let sx = source.left as usize + (x as i32 / zoom) as usize;
            let sx = sx.min(source.left as usize + sw - 1);
            let src = sy * image_stride + sx * 3;
            let dst = (y * vw + x) * 4;
            out[dst] = image.rgb[src + 2];
            out[dst + 1] = image.rgb[src + 1];
            out[dst + 2] = image.rgb[src];
            out[dst + 3] = 255;
        }
    }
    out
}

fn selection_size_text(width: i32, height: i32) -> String {
    format!("{} × {} px", width.max(0), height.max(0))
}

/// Size badge in client coordinates, kept inside the screen bounds. It prefers
/// the selection's lower-right interior and moves outside only for tiny areas.
fn size_badge_rect(selection: RECT, text: SIZE, pad: i32, bounds: RECT) -> RECT {
    let pad = pad.max(1);
    let w = text.cx + 2 * pad;
    let h = text.cy + 2 * pad;
    let sel_w = (selection.right - selection.left).max(0);
    let sel_h = (selection.bottom - selection.top).max(0);
    let mut rect = if w <= sel_w && h <= sel_h {
        RECT {
            left: selection.right - pad - w,
            top: selection.bottom - pad - h,
            right: selection.right - pad,
            bottom: selection.bottom - pad,
        }
    } else {
        let below = selection.bottom + pad;
        let top = if below + h <= bounds.bottom {
            below
        } else {
            selection.top - pad - h
        };
        RECT {
            left: selection.right - w,
            top,
            right: selection.right,
            bottom: top + h,
        }
    };
    rect.left = rect
        .left
        .clamp(bounds.left, (bounds.right - w).max(bounds.left));
    rect.top = rect
        .top
        .clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    rect.right = rect.left + w;
    rect.bottom = rect.top + h;
    rect
}

// ---------------------------------------------------------------------------
// Re-adjusting the frozen selection
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdjustGrip {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
    Move,
}

/// Everything needed to grow/shrink/move the selection over the *same* frozen
/// desktop snapshot. `rect` and `original` are physical screen coordinates.
struct AdjustState {
    rect: RECT,
    original: RECT,
    grip: Option<AdjustGrip>,
    start: POINT,
    start_rect: RECT,
    confirm: HWND,
    cancel: HWND,
}

/// Confirm/cancel buttons plus the instruction strip, in client coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AdjustBar {
    confirm: RECT,
    cancel: RECT,
    hint: RECT,
}

fn offset_rect(rect: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: rect.left.saturating_add(dx),
        top: rect.top.saturating_add(dy),
        right: rect.right.saturating_add(dx),
        bottom: rect.bottom.saturating_add(dy),
    }
}

fn snapshot_bounds(origin: POINT, width: u32, height: u32) -> RECT {
    RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x.saturating_add(width as i32),
        bottom: origin.y.saturating_add(height as i32),
    }
}

fn adjust_handle(dpi: u32) -> i32 {
    scaled_px(10, dpi).clamp(6, 24)
}

/// Hit test for the eight resize grips and the move interior. The handle band
/// is scaled by DPI and clamped to half the rectangle; a selection too small
/// for a separate band is split at its centre so every corner stays reachable.
fn adjust_grip_at(rect: RECT, point: POINT, dpi: u32) -> Option<AdjustGrip> {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return None;
    }
    let size = adjust_handle(dpi)
        .min((width / 2).max(1))
        .min((height / 2).max(1));
    // The handles are drawn centred on the frame, so half of each one lies
    // outside the rectangle and must still respond to clicks.
    let half = (size / 2).max(1);
    if point.x < rect.left - half
        || point.x > rect.right + half
        || point.y < rect.top - half
        || point.y > rect.bottom + half
    {
        return None;
    }
    let near_left = point.x - rect.left <= half;
    let near_right = rect.right - point.x <= half;
    let near_top = point.y - rect.top <= half;
    let near_bottom = rect.bottom - point.y <= half;
    // A rectangle thinner than a handle has no interior band; split it at the
    // centre so all four corners stay reachable.
    let mid_x = rect.left + width / 2;
    let mid_y = rect.top + height / 2;
    let (near_left, near_right) = if near_left && near_right {
        (point.x < mid_x, point.x >= mid_x)
    } else {
        (near_left, near_right)
    };
    let (near_top, near_bottom) = if near_top && near_bottom {
        (point.y < mid_y, point.y >= mid_y)
    } else {
        (near_top, near_bottom)
    };
    Some(match (near_top, near_bottom, near_left, near_right) {
        (true, _, true, _) => AdjustGrip::NorthWest,
        (true, _, _, true) => AdjustGrip::NorthEast,
        (_, true, true, _) => AdjustGrip::SouthWest,
        (_, true, _, true) => AdjustGrip::SouthEast,
        (true, _, _, _) => AdjustGrip::North,
        (_, true, _, _) => AdjustGrip::South,
        (_, _, true, _) => AdjustGrip::West,
        (_, _, _, true) => AdjustGrip::East,
        _ => AdjustGrip::Move,
    })
}

/// Applies a pointer delta to the dragged grip and keeps the result inside
/// `bounds` with at least `min` pixels per side. Negative origins need no
/// special case because everything stays in physical screen pixels.
fn adjust_drag(rect: RECT, grip: AdjustGrip, delta: POINT, bounds: RECT, min: i32) -> RECT {
    let min = min.max(1);
    let max_w = (bounds.right - bounds.left).max(min);
    let max_h = (bounds.bottom - bounds.top).max(min);
    if grip == AdjustGrip::Move {
        let w = (rect.right - rect.left).clamp(min, max_w);
        let h = (rect.bottom - rect.top).clamp(min, max_h);
        let left = rect
            .left
            .saturating_add(delta.x)
            .clamp(bounds.left, (bounds.right - w).max(bounds.left));
        let top = rect
            .top
            .saturating_add(delta.y)
            .clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
        return RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
    }
    let west = matches!(
        grip,
        AdjustGrip::NorthWest | AdjustGrip::West | AdjustGrip::SouthWest
    );
    let east = matches!(
        grip,
        AdjustGrip::NorthEast | AdjustGrip::East | AdjustGrip::SouthEast
    );
    let north = matches!(
        grip,
        AdjustGrip::NorthWest | AdjustGrip::North | AdjustGrip::NorthEast
    );
    let south = matches!(
        grip,
        AdjustGrip::SouthWest | AdjustGrip::South | AdjustGrip::SouthEast
    );
    let mut r = rect;
    if west {
        r.left = r.left.saturating_add(delta.x);
    }
    if east {
        r.right = r.right.saturating_add(delta.x);
    }
    if north {
        r.top = r.top.saturating_add(delta.y);
    }
    if south {
        r.bottom = r.bottom.saturating_add(delta.y);
    }
    r.right = r
        .right
        .clamp(bounds.left.saturating_add(min), bounds.right.max(bounds.left));
    r.bottom = r
        .bottom
        .clamp(bounds.top.saturating_add(min), bounds.bottom.max(bounds.top));
    r.left = r
        .left
        .clamp(bounds.left, (bounds.right - min).max(bounds.left));
    r.top = r
        .top
        .clamp(bounds.top, (bounds.bottom - min).max(bounds.top));
    if r.right - r.left < min {
        if west {
            r.left = r.right - min;
        } else {
            r.right = r.left + min;
        }
    }
    if r.bottom - r.top < min {
        if north {
            r.top = r.bottom - min;
        } else {
            r.bottom = r.top + min;
        }
    }
    r
}

fn clamp_rect(rect: RECT, bounds: RECT, min: i32) -> RECT {
    let min = min.max(1);
    let max_w = (bounds.right - bounds.left).max(min);
    let max_h = (bounds.bottom - bounds.top).max(min);
    let w = (rect.right - rect.left).clamp(min, max_w);
    let h = (rect.bottom - rect.top).clamp(min, max_h);
    let left = rect
        .left
        .clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let top = rect
        .top
        .clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// A frozen selection may only be re-cropped while the image is still the
/// untouched screen capture: annotations, dropped files and stitched long
/// screenshots clear `from_screen`, and the snapshot must still exist.
fn adjust_allowed(
    from_screen: bool,
    has_frozen: bool,
    image: (u32, u32),
    selection: RECT,
) -> bool {
    let width = selection.right - selection.left;
    let height = selection.bottom - selection.top;
    from_screen
        && has_frozen
        && width > 0
        && height > 0
        && image == (width as u32, height as u32)
}

fn adjust_bar_layout(rect: RECT, bounds: RECT, dpi: u32) -> AdjustBar {
    let dpi = dpi.clamp(96, 768);
    let gap = scaled_px(6, dpi).max(2);
    let margin = scaled_px(6, dpi).max(2);
    let row = scaled_px(30, dpi).max(16);
    let hint_h = scaled_px(22, dpi).max(12);
    let available = (bounds.right - bounds.left).max(1);
    let button_w = scaled_px(96, dpi).max(24).min(((available - gap) / 2).max(1));
    let total_w = button_w * 2 + gap;
    let total_h = row + gap + hint_h;
    let mut block = if rect.bottom + margin + total_h <= bounds.bottom {
        RECT {
            left: rect.left,
            top: rect.bottom + margin,
            right: rect.left + total_w,
            bottom: rect.bottom + margin + total_h,
        }
    } else {
        RECT {
            left: rect.left,
            top: rect.top - margin - total_h,
            right: rect.left + total_w,
            bottom: rect.top - margin,
        }
    };
    block.left = block
        .left
        .clamp(bounds.left, (bounds.right - total_w).max(bounds.left));
    block.top = block
        .top
        .clamp(bounds.top, (bounds.bottom - total_h).max(bounds.top));
    block.right = block.left + total_w;
    block.bottom = block.top + total_h;
    let hint = RECT {
        left: block.left,
        top: block.top,
        right: block.right,
        bottom: block.top + hint_h,
    };
    let confirm = RECT {
        left: block.left,
        top: hint.bottom + gap,
        right: block.left + button_w,
        bottom: hint.bottom + gap + row,
    };
    let cancel = RECT {
        left: confirm.right + gap,
        top: confirm.top,
        right: confirm.right + gap + button_w,
        bottom: confirm.bottom,
    };
    AdjustBar {
        confirm,
        cancel,
        hint,
    }
}

fn pin_scale_limit(image_width: u32, image_height: u32) -> f64 {
    let pixels = u64::from(image_width.max(1)) * u64::from(image_height.max(1));
    let fit = (PIN_MAX_DISPLAY_PIXELS / pixels as f64).sqrt();
    PIN_MAX_SCALE.min(fit).max(PIN_MIN_SCALE)
}

fn pin_size(image_width: u32, image_height: u32, scale: f64) -> (i32, i32) {
    let clamp = |value: u32| {
        ((f64::from(value) * scale).round() as i64).clamp(1, 16_384) as i32
    };
    (clamp(image_width), clamp(image_height))
}

fn pin_initial_scale(image_width: u32, image_height: u32, work: RECT) -> f64 {
    let work_w = (work.right - work.left).max(1) as f64;
    let work_h = (work.bottom - work.top).max(1) as f64;
    let fit = (work_w / f64::from(image_width.max(1)))
        .min(work_h / f64::from(image_height.max(1)))
        .min(1.0);
    fit.clamp(PIN_MIN_SCALE, pin_scale_limit(image_width, image_height))
}

fn pin_position(selection: RECT, width: i32, height: i32, work: RECT) -> POINT {
    POINT {
        x: selection
            .left
            .clamp(work.left, (work.right - width).max(work.left)),
        y: selection
            .top
            .clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

/// Keeps the pixel under the wheel anchor fixed while zooming. Works in
/// physical screen coordinates, so negative-origin monitors need no special
/// case.
fn pin_zoom(
    image_width: u32,
    image_height: u32,
    old_scale: f64,
    factor: f64,
    anchor: POINT,
    window: RECT,
) -> Option<(f64, RECT)> {
    let old_w = (window.right - window.left).max(1);
    let old_h = (window.bottom - window.top).max(1);
    let scale = (old_scale * factor).clamp(PIN_MIN_SCALE, pin_scale_limit(image_width, image_height));
    if (scale - old_scale).abs() < f64::EPSILON {
        return None;
    }
    let (width, height) = pin_size(image_width, image_height, scale);
    let rel_x = ((anchor.x - window.left) as f64 / f64::from(old_w)).clamp(0.0, 1.0);
    let rel_y = ((anchor.y - window.top) as f64 / f64::from(old_h)).clamp(0.0, 1.0);
    let left = (f64::from(anchor.x) - rel_x * f64::from(width)).round() as i32;
    let top = (f64::from(anchor.y) - rel_y * f64::from(height)).round() as i32;
    Some((
        scale,
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        },
    ))
}

/// How a wheel event on a pinned image is interpreted.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PinWheel {
    Opacity(u8),
    Zoom(f64),
}

/// Ctrl+wheel nudges opacity in 12/255 steps per notch; a plain wheel keeps the
/// existing zoom. Both are display-only and never touch the pinned pixels.
fn pin_wheel_action(keys: usize, delta: i32, alpha: u8) -> Option<PinWheel> {
    if delta == 0 {
        return None;
    }
    if keys & MK_CONTROL_KEY != 0 {
        let step = (f64::from(delta) / 120.0 * 12.0).round() as i32;
        Some(PinWheel::Opacity(pin_opacity(alpha, step)))
    } else {
        Some(PinWheel::Zoom(
            1.1f64.powf((f64::from(delta) / 120.0).clamp(-4.0, 4.0)),
        ))
    }
}

fn pin_opacity(alpha: u8, step: i32) -> u8 {
    (i32::from(alpha) + step).clamp(i32::from(PIN_MIN_ALPHA), 255) as u8
}

fn pin_opacity_text(alpha: u8) -> String {
    let percent = ((u32::from(alpha) * 100 + 127) / 255).min(100);
    format!("不透明度 {percent}%（Ctrl+滚轮）")
}

const PIN_NOTICE: Duration = Duration::from_millis(1800);

fn pin_notice_active(shown: Instant, now: Instant) -> bool {
    now.saturating_duration_since(shown) < PIN_NOTICE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinButton {
    Topmost,
    Reset,
    Close,
}

/// Three non-activating hit targets drawn only while the pointer is over the
/// pinned image. Widths shrink together on tiny images so Close stays usable.
fn pin_toolbar(client_width: i32, client_height: i32, dpi: u32) -> [(PinButton, RECT); 3] {
    let dpi = dpi.clamp(96, 768);
    let margin = scaled_px(4, dpi).max(1);
    let gap = scaled_px(2, dpi).max(0);
    let height = scaled_px(24, dpi)
        .max(12)
        .min((client_height - margin * 2).max(1));
    let available = (client_width - margin * 2).max(3);
    let desired = [
        scaled_px(76, dpi),
        scaled_px(40, dpi),
        scaled_px(30, dpi),
    ];
    let desired_total: i32 = desired.iter().sum::<i32>() + gap * 2;
    let widths = if desired_total <= available {
        desired
    } else {
        let usable = (available - gap * 2).max(3);
        let base = usable / 3;
        [base, base, (usable - base * 2).max(1)]
    };
    let mut right = client_width - margin;
    let mut rects = [RECT::default(); 3];
    for index in (0..3).rev() {
        let width = widths[index];
        rects[index] = RECT {
            left: right - width,
            top: margin,
            right,
            bottom: margin + height,
        };
        right = right - width - gap;
    }
    [
        (PinButton::Topmost, rects[0]),
        (PinButton::Reset, rects[1]),
        (PinButton::Close, rects[2]),
    ]
}

fn pin_hit(point: POINT, client_width: i32, client_height: i32, dpi: u32) -> Option<PinButton> {
    pin_toolbar(client_width, client_height, dpi)
        .into_iter()
        .find(|(_, rect)| {
            point.x >= rect.left
                && point.x < rect.right
                && point.y >= rect.top
                && point.y < rect.bottom
        })
        .map(|(button, _)| button)
}

/// Padded 24-bit DIB pixels, built once per pinned image. `Image::rgb` is
/// tightly packed for inference; GDI scanlines must be DWORD-aligned.
struct PinDib {
    data: Vec<u8>,
    info: BITMAPINFO,
}

fn pin_dib(image: &Image) -> PinDib {
    let stride = (image.width as usize * 3 + 3) & !3;
    let mut data = vec![0u8; stride * image.height as usize];
    let width = image.width as usize;
    for row in 0..image.height as usize {
        let src = row * width * 3;
        let dst = row * stride;
        for x in 0..width {
            let from = src + x * 3;
            let to = dst + x * 3;
            data[to] = image.rgb[from + 2];
            data[to + 1] = image.rgb[from + 1];
            data[to + 2] = image.rgb[from];
        }
    }
    PinDib {
        info: BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: image.width as i32,
                biHeight: -(image.height as i32),
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB.0,
                biSizeImage: data.len() as u32,
                ..Default::default()
            },
            ..Default::default()
        },
        data,
    }
}

/// Where the current pixels came from. This is independent of `from_screen`
/// (which tracks whether the frozen desktop still matches the crop): annotating
/// or stitching clears `from_screen` but keeps `Screen`, so a later copy still
/// autosaves the confirmed final image. Imported pixels never autosave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageOrigin {
    Screen,
    Imported,
}

struct State {
    task: String,
    dll_dir: PathBuf,
    image: Option<Arc<Image>>,
    toolbar: bool,
    selection: RECT,
    question: HWND,
    toolbar_hint: String,
    controls: Vec<(usize, HWND)>,
    origin: POINT,
    start: Option<POINT>,
    current: POINT,
    cancel: Arc<AtomicBool>,
    edit: HWND,
    body_font: HFONT,
    status: HWND,
    button: HWND,
    busy: bool,
    result_window: bool,
    closing: bool,
    receiver: Option<Receiver<JobResult>>,
    original: Option<Arc<Image>>,
    translated: Option<Arc<Image>>,
    show_translated: bool,
    pinned: bool,
    desktop: Option<Arc<Image>>,
    magnifier: i32,
    result_text: String,
    formatted: bool,
    result_ready: bool,
    longshot: Option<LongshotState>,
    adjust: Option<AdjustState>,
    from_screen: bool,
    image_origin: ImageOrigin,
}

/// Manual scrolling capture. The original snapshot is retained here and is the
/// only thing restored when the session is cancelled or fails before finishing.
struct LongshotState {
    stitched: Option<crate::longshot::Stitched>,
    original: Arc<Image>,
    selection: RECT,
    target: HWND,
    top_edit: HWND,
    bottom_edit: HWND,
    status: HWND,
    top_label: HWND,
    bottom_label: HWND,
    overlay: Vec<HWND>,
    last_failed: bool,
}

const MASK: COLORREF = COLORREF(0x00e8e8e8);

// The initial translucent mask accepts clicks. Once captured, make only the
// background transparent; the frame itself is fully opaque on any desktop.
unsafe fn draw_frame(dc: HDC, mut r: RECT, dpi: u32) {
    let unit = ((dpi + 48) / 96).clamp(1, 4) as i32;
    for (color, width) in [(0x000000, unit), (0xff8800, 3 * unit), (0xffffff, unit)] {
        let brush = CreateSolidBrush(COLORREF(color));
        for _ in 0..width {
            if r.left >= r.right || r.top >= r.bottom {
                break;
            }
            FrameRect(dc, &r, brush);
            r.left += 1;
            r.top += 1;
            r.right -= 1;
            r.bottom -= 1;
        }
        let _ = DeleteObject(brush.into());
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
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }
}

fn dpi_for_point(point: POINT) -> u32 {
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(
            monitor,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        );
        dx.clamp(96, 768)
    }
}

unsafe fn draw_magnifier(
    dc: HDC,
    font: HFONT,
    origin: POINT,
    cursor_client: POINT,
    selection_client: RECT,
    desktop: &Image,
    view_logical: i32,
) {
    let cursor = POINT {
        x: origin.x + cursor_client.x,
        y: origin.y + cursor_client.y,
    };
    let selection = RECT {
        left: origin.x + selection_client.left,
        top: origin.y + selection_client.top,
        right: origin.x + selection_client.right,
        bottom: origin.y + selection_client.bottom,
    };
    let work = monitor_work(selection);
    let dpi = dpi_for_point(cursor);
    let temporary = font.is_invalid();
    let font = if temporary { pin_font(dpi) } else { font };
    let snapshot = RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + desktop.width as i32,
        bottom: origin.y + desktop.height as i32,
    };
    let layout = magnifier_layout(cursor, selection, work, snapshot, view_logical, dpi);
    let rect = RECT {
        left: layout.rect.left - origin.x,
        top: layout.rect.top - origin.y,
        right: layout.rect.right - origin.x,
        bottom: layout.rect.bottom - origin.y,
    };
    let view = RECT {
        left: layout.view.left - origin.x,
        top: layout.view.top - origin.y,
        right: layout.view.right - origin.x,
        bottom: layout.view.bottom - origin.y,
    };
    let label = RECT {
        left: layout.label.left - origin.x,
        top: layout.label.top - origin.y,
        right: layout.label.right - origin.x,
        bottom: layout.label.bottom - origin.y,
    };
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let border = CreateSolidBrush(COLORREF(0x202020));
    FillRect(dc, &rect, border);
    let _ = DeleteObject(border.into());

    let vw = (view.right - view.left).max(1);
    let vh = (view.bottom - view.top).max(1);
    let pixels = magnifier_pixels(desktop, layout.source, vw, vh, layout.zoom);
    if !pixels.is_empty() {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vw,
                biHeight: -vh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        StretchDIBits(
            dc,
            view.left,
            view.top,
            vw,
            vh,
            0,
            0,
            vw,
            vh,
            Some(pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }

    let saved = SaveDC(dc);
    SelectObject(dc, font.into());
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0xffffff));
    let mut text: Vec<u16> =
        format!("{}× · 视窗 {} px", layout.zoom, vw)
            .encode_utf16()
            .collect();
    let mut at = label;
    DrawTextW(
        dc,
        &mut text,
        &mut at,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    let _ = RestoreDC(dc, saved);
    if temporary && !font.is_invalid() {
        let _ = DeleteObject(font.into());
    }
}
unsafe fn draw_size_badge(
    dc: HDC,
    font: HFONT,
    selection_client: RECT,
    bounds: RECT,
    dpi: u32,
) {
    let width = selection_client.right - selection_client.left;
    let height = selection_client.bottom - selection_client.top;
    let temporary = font.is_invalid();
    let font = if temporary { pin_font(dpi) } else { font };
    let mut text: Vec<u16> = selection_size_text(width, height).encode_utf16().collect();
    let mut measured = RECT::default();
    let measure_saved = SaveDC(dc);
    SelectObject(dc, font.into());
    let _ = DrawTextW(
        dc,
        &mut text,
        &mut measured,
        DT_CALCRECT | DT_SINGLELINE,
    );
    let _ = RestoreDC(dc, measure_saved);
    let measured = SIZE {
        cx: measured.right - measured.left,
        cy: measured.bottom - measured.top,
    };
    let pad = scaled_px(6, dpi).max(2);
    let rect = size_badge_rect(selection_client, measured, pad, bounds);
    let brush = CreateSolidBrush(COLORREF(0x202020));
    FillRect(dc, &rect, brush);
    let _ = DeleteObject(brush.into());
    let border = CreateSolidBrush(COLORREF(0x808080));
    FrameRect(dc, &rect, border);
    let _ = DeleteObject(border.into());
    let saved = SaveDC(dc);
    SelectObject(dc, font.into());
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0xffffff));
    let mut text = text;
    let mut at = rect;
    DrawTextW(
        dc,
        &mut text,
        &mut at,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    let _ = RestoreDC(dc, saved);
    if temporary && !font.is_invalid() {
        let _ = DeleteObject(font.into());
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.body_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.body_font.into());
            }
        }
    }
}

fn body_height(dpi: u32) -> i32 {
    -((12 * dpi.clamp(96, 768) + 36) as i32 / 72)
}

unsafe fn update_body_font(hwnd: HWND, dpi: u32) {
    let dpi = if state(hwnd).is_some_and(|s| s.toolbar) {
        current_toolbar_layout(hwnd, dpi).dpi
    } else {
        dpi
    };
    let Some(s) = state(hwnd).filter(|s| (s.result_window || s.toolbar) && !s.edit.is_invalid())
    else {
        return;
    };
    let mut desc = LOGFONTW {
        lfHeight: body_height(dpi),
        lfWeight: 400,
        ..Default::default()
    };
    let face = if s.result_window {
        "Consolas"
    } else {
        "Microsoft YaHei UI"
    };
    for (dst, ch) in desc.lfFaceName.iter_mut().zip(face.encode_utf16()) {
        *dst = ch;
    }
    let font = CreateFontIndirectW(&desc);
    if font.is_invalid() {
        return;
    }
    let old = std::mem::replace(&mut s.body_font, font);
    let edit = s.edit;
    let controls = s.controls.clone();
    SendMessageW(
        edit,
        WM_SETFONT,
        Some(WPARAM(font.0 as usize)),
        Some(LPARAM(1)),
    );
    for (_, control) in controls {
        SendMessageW(
            control,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
    if !old.is_invalid() {
        let _ = DeleteObject(old.into());
    }
}

/// One font shared by the selector badge and magnifier. The toolbar/result
/// path has its own `update_body_font` because it also forwards WM_SETFONT.
unsafe fn update_selection_font(hwnd: HWND, dpi: u32) {
    let font = pin_font(dpi);
    if font.is_invalid() {
        return;
    }
    if let Some(s) = state(hwnd) {
        let old = std::mem::replace(&mut s.body_font, font);
        if !old.is_invalid() {
            unsafe {
                let _ = DeleteObject(old.into());
            }
        }
    }
}

fn normalized(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }
}

fn client_point(lp: LPARAM) -> POINT {
    POINT {
        x: (lp.0 as u32 & 0xffff) as i16 as i32,
        y: ((lp.0 as u32 >> 16) & 0xffff) as i16 as i32,
    }
}

unsafe fn state(hwnd: HWND) -> Option<&'static mut State> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
    unsafe { p.as_mut() }
}

fn capture(rect: RECT) -> Result<(u32, u32, Vec<u8>), String> {
    grab(rect, true)
}

/// One screen read. The whole-desktop snapshot deliberately omits `CAPTUREBLT`
/// so layered windows (including our own selection overlay) cannot enter it.
fn grab(rect: RECT, layered: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w < 2 || h < 2 {
        return Err("选择区域太小".into());
    }
    if w > 16384 || h > 16384 || i64::from(w) * i64::from(h) > 40_000_000 {
        return Err("选区过大，请缩小范围".into());
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("无法访问屏幕".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let mut bits: *mut c_void = std::ptr::null_mut();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let bmp = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| {
                let _ = DeleteDC(mem);
                let _ = ReleaseDC(None, screen);
                format!("截图失败: {e}")
            })?;
        let old = SelectObject(mem, bmp.into());
        let copied = BitBlt(
            mem,
            0,
            0,
            w,
            h,
            Some(screen),
            rect.left,
            rect.top,
            if layered {
                SRCCOPY | CAPTUREBLT
            } else {
                SRCCOPY
            },
        )
        .is_ok();
        // Ensure the DIB writes are visible before the worker-owned RGB buffer is filled.
        let _ = GdiFlush();
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        if copied {
            let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize);
            for (src, dst) in bgra.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
                dst.copy_from_slice(&[src[2], src[1], src[0]]);
            }
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = ReleaseDC(None, screen);
        if copied {
            Ok((w as u32, h as u32, rgb))
        } else {
            Err("截图失败".into())
        }
    }
}

/// Capture the virtual desktop once, before the overlay exists. The selector
/// magnifier and the final crop both reuse these same physical pixels.
fn snapshot_desktop(origin: POINT, width: i32, height: i32) -> Option<Arc<Image>> {
    let rect = RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x.checked_add(width)?,
        bottom: origin.y.checked_add(height)?,
    };
    let (width, height, rgb) = grab(rect, false).ok()?;
    Some(Arc::new(Image {
        width,
        height,
        rgb,
    }))
}

/// Copies a physical-pixel selection out of the pre-captured desktop. `None`
/// means the rectangle was not inside the snapshot and the caller must fall
/// back to a live screen read.
fn crop_from_snapshot(
    snapshot: &Image,
    origin: POINT,
    rect: RECT,
) -> Option<(u32, u32, Vec<u8>)> {
    let left = rect.left.checked_sub(origin.x)?;
    let top = rect.top.checked_sub(origin.y)?;
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    if width < 2 || height < 2 || left < 0 || top < 0 {
        return None;
    }
    let (left, top, width, height) = (
        left as u64,
        top as u64,
        width as u64,
        height as u64,
    );
    if left + width > u64::from(snapshot.width) || top + height > u64::from(snapshot.height) {
        return None;
    }
    let (left, top, width, height) = (left as usize, top as usize, width as usize, height as usize);
    let stride = snapshot.width as usize * 3;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in 0..height {
        let start = (top + row) * stride + left * 3;
        rgb.extend_from_slice(&snapshot.rgb[start..start + width * 3]);
    }
    Some((width as u32, height as u32, rgb))
}

fn image_from_clipboard(owner: HWND) -> Result<Arc<Image>, String> {
    unsafe {
        OpenClipboard(Some(owner)).map_err(|e| format!("无法打开剪贴板：{e}"))?;
        let _guard = ClipboardGuard;
        const CF_DIB: u32 = 8;
        const CF_DIBV5: u32 = 17;
        let format = if IsClipboardFormatAvailable(CF_DIBV5).is_ok() {
            CF_DIBV5
        } else if IsClipboardFormatAvailable(CF_DIB).is_ok() {
            CF_DIB
        } else {
            return Err("剪贴板中没有 DIB 图片".into());
        };
        let handle = GetClipboardData(format).map_err(|_| "无法读取剪贴板图片")?;
        let size = GlobalSize(windows::Win32::Foundation::HGLOBAL(handle.0));
        if !(40..=200_000_000).contains(&size) {
            return Err("剪贴板图片数据大小无效".into());
        }
        let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0));
        if ptr.is_null() {
            return Err("无法锁定剪贴板图片".into());
        }
        struct Unlock(windows::Win32::Foundation::HGLOBAL);
        impl Drop for Unlock {
            fn drop(&mut self) {
                unsafe {
                    let _ = GlobalUnlock(self.0);
                }
            }
        }
        let _unlock = Unlock(windows::Win32::Foundation::HGLOBAL(handle.0));
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size);
        decode_clipboard_dib(bytes)
    }
}

fn decode_clipboard_dib(bytes: &[u8]) -> Result<Arc<Image>, String> {
    if bytes.len() < 40 {
        return Err("剪贴板图片数据不完整".into());
    }
    let header = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    if !matches!(header, 40 | 52 | 56 | 108 | 124)
        || header > bytes.len()
        || bytes[32..36] != [0; 4]
        || (header == 124 && bytes[112..120] != [0; 8])
    {
        return Err("不支持的剪贴板 DIB 头".into());
    }
    let width = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let signed_height = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let planes = u16::from_le_bytes(bytes[12..14].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
    let compression = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let height = signed_height.checked_abs().ok_or("剪贴板图片高度无效")?;
    let standard_v5_masks = header >= 56
        && compression == 3
        && bpp == 32
        && u32::from_le_bytes(bytes[40..44].try_into().unwrap()) == 0x00ff0000
        && u32::from_le_bytes(bytes[44..48].try_into().unwrap()) == 0x0000ff00
        && u32::from_le_bytes(bytes[48..52].try_into().unwrap()) == 0x000000ff;
    if width < 2
        || height < 2
        || width > 16384
        || height > 16384
        || i64::from(width) * i64::from(height) > 40_000_000
        || planes != 1
        || (!matches!((bpp, compression), (24, 0) | (32, 0)) && !standard_v5_masks)
    {
        return Err("仅支持安全范围内的 24/32 位 RGB 剪贴板图片".into());
    }
    let row = ((width as usize * bpp as usize + 31) / 32) * 4;
    let needed = row
        .checked_mul(height as usize)
        .and_then(|n| header.checked_add(n))
        .ok_or("剪贴板图片尺寸溢出")?;
    if needed > bytes.len() {
        return Err("剪贴板图片数据不完整".into());
    }
    let mut rgb = vec![0; width as usize * height as usize * 3];
    for y in 0..height as usize {
        let sy = if signed_height > 0 {
            height as usize - 1 - y
        } else {
            y
        };
        let src = &bytes[header + sy * row..header + (sy + 1) * row];
        for (x, dst) in rgb[y * width as usize * 3..(y + 1) * width as usize * 3]
            .chunks_exact_mut(3)
            .enumerate()
        {
            let i = x * (bpp as usize / 8);
            dst.copy_from_slice(&[src[i + 2], src[i + 1], src[i]]);
        }
    }
    Ok(Arc::new(Image {
        width: width as u32,
        height: height as u32,
        rgb,
    }))
}

#[test]
fn clipboard_dib_roundtrip_and_bounds() {
    let image = Image {
        width: 2,
        height: 2,
        rgb: (0..12).collect(),
    };
    let mut dib = image.dib().unwrap();
    assert_eq!(decode_clipboard_dib(&dib).unwrap().rgb, image.rgb);
    for n in 0..dib.len() {
        assert!(decode_clipboard_dib(&dib[..n]).is_err());
    }
    dib[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
    assert!(decode_clipboard_dib(&dib).is_err());
}

unsafe fn set_text(hwnd: HWND, text: &str) {
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(text));
    }
}

unsafe fn window_text(hwnd: HWND) -> String {
    let n = GetWindowTextLengthW(hwnd).clamp(0, 4096) as usize;
    let mut wide = vec![0u16; n + 1];
    let read = GetWindowTextW(hwnd, &mut wide).max(0) as usize;
    String::from_utf16_lossy(&wide[..read])
}

unsafe fn current_toolbar_layout(hwnd: HWND, dpi: u32) -> ToolbarLayout {
    let selection = state(hwnd).map(|s| s.selection).unwrap_or_default();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = MonitorFromRect(&selection, MONITOR_DEFAULTTONEAREST);
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        info.rcWork = RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        };
    }
    toolbar_layout(selection, info.rcWork, dpi)
}

unsafe fn layout_toolbar(hwnd: HWND, dpi: u32) {
    let layout = current_toolbar_layout(hwnd, dpi);
    let Some(s) = state(hwnd) else { return };
    let controls = s.controls.clone();
    let edit = s.question;
    SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        layout.rect.left,
        layout.rect.top,
        layout.rect.right - layout.rect.left,
        layout.rect.bottom - layout.rect.top,
        SWP_NOACTIVATE,
    )
    .ok();
    for (id, control) in controls {
        if let Some((_, r)) = layout.buttons.iter().find(|(key, _)| *key == id) {
            MoveWindow(
                control,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                true,
            )
            .ok();
        }
    }
    let r = layout.question;
    MoveWindow(
        edit,
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        true,
    )
    .ok();
    let _ = InvalidateRect(Some(hwnd), None, true);
}

unsafe fn finish_selection(hwnd: HWND, rect: RECT) {
    let _ = ShowWindow(hwnd, SW_HIDE);
    // Capture before creating or showing any toolbar: neither it nor the mask enters the snapshot.
    // Prefer the same frozen desktop pixels the magnifier showed; the live read
    // remains only as a fallback when no snapshot could be taken.
    let frozen = unsafe { state(hwnd) }.and_then(|s| {
        let origin = s.origin;
        s.desktop
            .as_ref()
            .and_then(|desktop| crop_from_snapshot(desktop, origin, rect))
            .map(|(width, height, rgb)| Arc::new(Image {
                width,
                height,
                rgb,
            }))
    });
    if frozen.is_none() {
        // Only a live fallback capture is available, so there is no frozen
        // frame to re-crop later.
        if let Some(s) = unsafe { state(hwnd) } {
            s.desktop = None;
        }
    }
    // While the action bar owns an untouched screen capture the frozen desktop
    // stays alive so "调整" can re-crop it; every path that changes the pixels
    // (annotation, import, longshot, inference) releases it first.
    let image = match frozen {
        Some(image) => image,
        None => match capture(rect) {
            Ok((width, height, rgb)) => Arc::new(Image { width, height, rgb }),
            Err(error) => {
                MessageBoxW(
                    Some(hwnd),
                    &HSTRING::from(error),
                    windows::core::w!("牧龙截图"),
                    MB_ICONERROR,
                );
                request_close(hwnd);
                return;
            }
        },
    };
    if let Some(s) = state(hwnd) {
        s.from_screen = true;
        s.image_origin = ImageOrigin::Screen;
    }
    show_toolbar_or_job(hwnd, image, rect);
}

unsafe fn handle_drop(hwnd: HWND, drop: HDROP) {
    use std::os::windows::ffi::OsStringExt;
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    let outcome = if count != 1 {
        Err(if count == 0 {
            "拖入内容中没有图片文件".to_string()
        } else {
            "一次只能拖入一张图片".to_string()
        })
    } else {
        let length = unsafe { DragQueryFileW(drop, 0, None) };
        if length == 0 {
            Err("无法读取拖入的文件路径".to_string())
        } else {
            let mut buffer = vec![0u16; length as usize + 1];
            let written = unsafe { DragQueryFileW(drop, 0, Some(&mut buffer)) };
            if written == 0 {
                Err("无法读取拖入的文件路径".to_string())
            } else {
                buffer.truncate(written as usize);
                let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer));
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("图片");
                crate::image_file::decode(&path)
                    .map(|decoded| {
                        Arc::new(Image {
                            width: decoded.width,
                            height: decoded.height,
                            rgb: decoded.rgb,
                        })
                    })
                    .map_err(|error| format!("无法载入“{name}”：{error}"))
            }
        }
    };
    match outcome {
        Ok(image) => unsafe { accept_dropped_image(hwnd, image) },
        Err(error) => unsafe { show_drop_error(hwnd, &error) },
    }
    unsafe { DragFinish(drop) };
}

unsafe fn accept_dropped_image(hwnd: HWND, image: Arc<Image>) {
    let (busy, toolbar, result_window, selection) = match unsafe { state(hwnd) } {
        Some(s) => (s.busy, s.toolbar, s.result_window, s.selection),
        None => return,
    };
    if busy || result_window {
        unsafe { show_drop_error(hwnd, "正在处理当前图片，完成前不替换") };
        return;
    }
    if toolbar {
        if let Some(s) = unsafe { state(hwnd) } {
            // Keep the original snapshot until the new one has decoded
            // successfully, then drop every derivation of the old pixels.
            s.image = Some(image);
            s.original = None;
            s.translated = None;
            s.show_translated = false;
            s.from_screen = false;
            s.image_origin = ImageOrigin::Imported;
            // The imported pixels no longer match the frozen desktop, so a later
            // re-adjust must not crop over them.
            s.desktop = None;
            s.toolbar_hint = "已载入拖入的图片".into();
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        return;
    }
    let rect = if selection.right > selection.left && selection.bottom > selection.top {
        selection
    } else {
        let mut cursor = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor) };
        RECT {
            left: cursor.x - 1,
            top: cursor.y - 1,
            right: cursor.x + 1,
            bottom: cursor.y + 1,
        }
    };
    unsafe {
        if let Some(s) = state(hwnd) {
            // The frozen desktop is no longer relevant once a local file is loaded.
            s.desktop = None;
            s.start = None;
            s.from_screen = false;
            s.image_origin = ImageOrigin::Imported;
        }
        show_toolbar_or_job(hwnd, image, rect);
    }
}

unsafe fn show_drop_error(hwnd: HWND, error: &str) {
    if let Some(s) = unsafe { state(hwnd) } {
        if s.toolbar {
            s.toolbar_hint = error.to_string();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
        }
    }
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(error),
            windows::core::w!("牧龙截图"),
            MB_ICONERROR,
        );
    }
}

unsafe fn show_toolbar_or_job(hwnd: HWND, image: Arc<Image>, rect: RECT) {
    let unified = {
        let Some(s) = state(hwnd) else { return };
        s.image = Some(image);
        s.selection = rect;
        matches!(s.task.as_str(), "unified" | "clipboard")
    };
    if !unified {
        // A one-shot job window never offers re-adjust, so release the frozen
        // desktop before the inference window takes over.
        if let Some(s) = state(hwnd) {
            s.desktop = None;
        }
        begin_job(hwnd);
        return;
    }
    if let Some(s) = state(hwnd) {
        s.toolbar = true;
    }
    SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
    SetWindowLongPtrW(
        hwnd,
        GWL_EXSTYLE,
        (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT).0 as isize,
    );
    set_text(hwnd, "牧龙截图 · 选择操作");
    let mut controls = Vec::new();
    for (id, label, _) in ACTIONS {
        match CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            &HSTRING::from(label),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0,
            0,
            1,
            1,
            Some(hwnd),
            Some(HMENU(id as *mut c_void)),
            None,
            None,
        ) {
            Ok(control) => controls.push((id, control)),
            Err(_) => {
                request_close(hwnd);
                return;
            }
        }
    }
    let edit = match CreateWindowExW(
        WS_EX_CLIENTEDGE,
        windows::core::w!("EDIT"),
        windows::core::w!("请概括这段文字，并说明主要信息。"),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        0,
        0,
        1,
        1,
        Some(hwnd),
        None,
        None,
        None,
    ) {
        Ok(edit) => edit,
        Err(_) => {
            request_close(hwnd);
            return;
        }
    };
    SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(512)), None);
    if let Some(s) = state(hwnd) {
        s.controls = controls;
        s.question = edit;
        s.edit = edit;
    }
    // Use the selected monitor's DPI before showing the former full-desktop window.
    let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96, 96);
    let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(
        monitor,
        windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
        &mut dx,
        &mut dy,
    );
    layout_toolbar(hwnd, dx);
    update_body_font(hwnd, dx);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(Some(edit));
}

unsafe fn draw_toolbar_button(hwnd: HWND, item: &DRAWITEMSTRUCT) {
    let Some((_, label, _)) = ACTIONS.iter().find(|(id, _, _)| *id == item.CtlID as usize) else {
        return;
    };
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let brush = CreateSolidBrush(COLORREF(if pressed { 0xffe4c8 } else { 0xf7f7f7 }));
    FillRect(item.hDC, &item.rcItem, brush);
    let _ = DeleteObject(brush.into());
    let border = CreateSolidBrush(COLORREF(0x707070));
    FrameRect(item.hDC, &item.rcItem, border);
    let _ = DeleteObject(border.into());
    let saved = SaveDC(item.hDC);
    if let Some(s) = state(hwnd) {
        SelectObject(item.hDC, s.body_font.into());
    }
    SetBkMode(item.hDC, TRANSPARENT);
    SetTextColor(item.hDC, COLORREF(0x202020));
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut rect = item.rcItem;
    DrawTextW(
        item.hDC,
        &mut text,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    if item.itemState.0 & ODS_FOCUS.0 != 0 {
        rect.left += 3;
        rect.top += 3;
        rect.right -= 3;
        rect.bottom -= 3;
        let _ = DrawFocusRect(item.hDC, &rect);
    }
    let _ = RestoreDC(item.hDC, saved);
}

/// Resolves the screen rectangle the in-place editor should cover. A real user
/// selection is used as-is; a dropped/clipboard image only has a 2 px cursor
/// anchor, so the editor gets a rectangle matching the image instead.
fn annotation_selection(selection: RECT, width: u32, height: u32) -> RECT {
    annotation_selection_in(selection, width, height, monitor_work(selection))
}

fn annotation_selection_in(selection: RECT, width: u32, height: u32, work: RECT) -> RECT {
    let w = selection.right - selection.left;
    let h = selection.bottom - selection.top;
    if w >= 8 && h >= 8 {
        return selection;
    }
    // A dropped file or clipboard image has no user selection; the palette was
    // anchored at the cursor with a 2 px placeholder. Give the editor a real
    // rectangle for the image, centred on that anchor and clamped to the work
    // area so the preview is not a thumbnail of two pixels.
    let sw = (width as i32)
        .min(work.right - work.left)
        .max(2);
    let sh = (height as i32)
        .min(work.bottom - work.top)
        .max(2);
    let cx = (selection.left + selection.right) / 2;
    let cy = (selection.top + selection.bottom) / 2;
    let left = (cx - sw / 2).clamp(work.left, (work.right - sw).max(work.left));
    let top = (cy - sh / 2).clamp(work.top, (work.bottom - sh).max(work.top));
    RECT {
        left,
        top,
        right: left + sw,
        bottom: top + sh,
    }
}

/// Runs the modal in-place annotation editor. Only an explicit confirmation
/// replaces the snapshot; cancel leaves it untouched. This is where the
/// floating palette hands the flattened pixels back to preview/copy/save/pin.
unsafe fn annotate_selection(
    hwnd: HWND,
    image: Arc<Image>,
    selection: RECT,
) -> Result<String, String> {
    if !crate::annotate::supported(image.width, image.height) {
        return Err("图片尺寸不支持标注（上限约 1677 万像素，如 4096 × 4096）".into());
    }
    let selection = annotation_selection(selection, image.width, image.height);
    // The selection palette owns the frozen desktop while annotating; hide it
    // so the borderless editor window shows exactly the selected pixels.
    let was_visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    if was_visible {
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
    let edited =
        crate::annotate::edit_in_place(hwnd, selection, image.width, image.height, &image.rgb);
    if was_visible {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
    }
    match edited? {
        None => Ok("已取消标注，图片未修改".into()),
        Some((width, height, rgb)) => {
            if let Some(s) = state(hwnd) {
                s.image = Some(Arc::new(Image { width, height, rgb }));
                // Derivations of the old pixels would no longer match the snapshot.
                s.original = None;
                s.translated = None;
                s.show_translated = false;
                // The flattened annotations are no longer the live screen, so a
                // long screenshot must not silently discard them later.
                s.from_screen = false;
                // The frozen desktop no longer corresponds to the snapshot and
                // must never be re-cropped over the annotations.
                s.desktop = None;
            }
            Ok("已应用标注，复制、另存与钉图使用标注后的图片".into())
        }
    }
}

/// Paints the frozen snapshot rectangle 1:1. The 32-bit DIB is top-down and
/// opaque, so GDI never resamples or blends the captured pixels.
unsafe fn blit_rgb(dc: HDC, image: &Image, dest: RECT) {
    let width = dest.right - dest.left;
    let height = dest.bottom - dest.top;
    if width <= 0 || height <= 0 || width as u32 != image.width || height as u32 != image.height {
        return;
    }
    let Ok(dib) = image.dib() else { return };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: image.width as i32,
            biHeight: -(image.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        StretchDIBits(
            dc,
            dest.left,
            dest.top,
            width,
            height,
            0,
            0,
            width,
            height,
            Some(dib[40..].as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

unsafe fn draw_adjust_handles(dc: HDC, rect: RECT, dpi: u32) {
    let size = adjust_handle(dpi);
    let half = size / 2;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width < size * 2 || height < size * 2 {
        return;
    }
    let mid_x = rect.left + width / 2;
    let mid_y = rect.top + height / 2;
    let white = unsafe { CreateSolidBrush(COLORREF(0xffffff)) };
    let black = unsafe { CreateSolidBrush(COLORREF(0x202020)) };
    for (x, y) in [
        (rect.left, rect.top),
        (mid_x, rect.top),
        (rect.right, rect.top),
        (rect.left, mid_y),
        (rect.right, mid_y),
        (rect.left, rect.bottom),
        (mid_x, rect.bottom),
        (rect.right, rect.bottom),
    ] {
        let square = RECT {
            left: x - half,
            top: y - half,
            right: x - half + size,
            bottom: y - half + size,
        };
        unsafe {
            FillRect(dc, &square, white);
            FrameRect(dc, &square, black);
        }
    }
    unsafe {
        let _ = DeleteObject(white.into());
        let _ = DeleteObject(black.into());
    }
}

unsafe fn draw_adjust_hint(dc: HDC, font: HFONT, rect: RECT, dpi: u32) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let brush = unsafe { CreateSolidBrush(COLORREF(0x202020)) };
    unsafe {
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
    let temporary = font.is_invalid();
    let font = if temporary { pin_font(dpi) } else { font };
    let saved = unsafe { SaveDC(dc) };
    unsafe {
        SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0xffffff));
        let mut text: Vec<u16> = "拖动边角调整大小，拖动内部移动 · Enter 确认 · Esc 取消"
            .encode_utf16()
            .collect();
        let mut at = rect;
        DrawTextW(
            dc,
            &mut text,
            &mut at,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let _ = RestoreDC(dc, saved);
    }
    if temporary && !font.is_invalid() {
        unsafe {
            let _ = DeleteObject(font.into());
        }
    }
}

/// Adjust mode shows the same frozen pixels as the first selection. While a
/// grip is being dragged only the frame moves, so resizing stays responsive.
unsafe fn draw_adjust(hwnd: HWND, dc: HDC, client: RECT) {
    let Some((rect, origin, desktop, font, dragging)) = (unsafe { state(hwnd) }).and_then(|s| {
        let adjust = s.adjust.as_ref()?;
        Some((
            adjust.rect,
            s.origin,
            s.desktop.clone(),
            s.body_font,
            adjust.grip.is_some(),
        ))
    }) else {
        return;
    };
    let view = offset_rect(rect, -origin.x, -origin.y);
    let dpi = dpi_for_point(POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    });
    if !dragging {
        if let Some(desktop) = desktop.as_deref() {
            if let Some((width, height, rgb)) = crop_from_snapshot(desktop, origin, rect) {
                unsafe {
                    blit_rgb(
                        dc,
                        &Image {
                            width,
                            height,
                            rgb,
                        },
                        view,
                    );
                }
            }
        }
    }
    unsafe {
        draw_frame(dc, view, dpi);
        draw_adjust_handles(dc, view, dpi);
        draw_size_badge(dc, font, view, client, dpi);
    }
    let bounds = RECT {
        left: 0,
        top: 0,
        right: client.right.max(1),
        bottom: client.bottom.max(1),
    };
    let bar = adjust_bar_layout(view, bounds, dpi);
    unsafe { draw_adjust_hint(dc, font, bar.hint, dpi) };
}

unsafe fn layout_adjust(hwnd: HWND, dpi: u32) {
    let Some((rect, origin, size, confirm, cancel)) = (unsafe { state(hwnd) }).and_then(|s| {
        let adjust = s.adjust.as_ref()?;
        let desktop = s.desktop.as_ref()?;
        Some((
            adjust.rect,
            s.origin,
            (desktop.width, desktop.height),
            adjust.confirm,
            adjust.cancel,
        ))
    }) else {
        return;
    };
    let bounds = RECT {
        left: 0,
        top: 0,
        right: size.0 as i32,
        bottom: size.1 as i32,
    };
    let view = offset_rect(rect, -origin.x, -origin.y);
    let bar = adjust_bar_layout(view, bounds, dpi);
    for (window, rect) in [(confirm, bar.confirm), (cancel, bar.cancel)] {
        if !window.is_invalid() {
            unsafe {
                let _ = MoveWindow(
                    window,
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

/// Re-opens the frozen desktop around the current selection. The image itself
/// is untouched until the user confirms; Cancel leaves the pixels as they were.
unsafe fn enter_adjust(hwnd: HWND) -> Result<(), String> {
    let (selection, image_size, desktop, origin, from_screen) = (unsafe { state(hwnd) })
        .map(|s| {
            (
                s.selection,
                s.image.as_ref().map(|image| (image.width, image.height)),
                s.desktop.clone(),
                s.origin,
                s.from_screen,
            )
        })
        .ok_or("截图窗口不可用")?;
    let Some(image_size) = image_size else {
        return Err("没有可调整的截图".into());
    };
    let allowed = unsafe {
        state(hwnd).is_some_and(|s| s.toolbar && !s.busy && !s.closing && s.longshot.is_none())
    };
    if !allowed {
        return Err("当前无法调整选区".into());
    }
    let Some(desktop) = desktop else {
        return Err("冻结画面已释放，无法调整；请重新框选".into());
    };
    if !from_screen || !adjust_allowed(from_screen, true, image_size, selection) {
        return Err("只有未经标注、导入或拼接的屏幕选区可以调整；请重新框选".into());
    }
    let bounds = snapshot_bounds(origin, desktop.width, desktop.height);
    let rect = clamp_rect(selection, bounds, 2);
    let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
    let confirm = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            windows::core::w!("确认调整"),
            style,
            0,
            0,
            1,
            1,
            Some(hwnd),
            Some(HMENU(ID_ADJUST_OK as *mut c_void)),
            None,
            None,
        )
    }
    .map_err(|_| "无法创建调整按钮".to_string())?;
    let cancel = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            windows::core::w!("取消调整"),
            style,
            0,
            0,
            1,
            1,
            Some(hwnd),
            Some(HMENU(ID_ADJUST_CANCEL as *mut c_void)),
            None,
            None,
        )
    };
    let cancel = match cancel {
        Ok(cancel) => cancel,
        Err(_) => {
            unsafe {
                let _ = DestroyWindow(confirm);
            }
            return Err("无法创建调整按钮".into());
        }
    };
    if let Some(s) = unsafe { state(hwnd) } {
        s.start = None;
        s.current = POINT::default();
        s.toolbar = false;
        s.adjust = Some(AdjustState {
            rect,
            original: selection,
            grip: None,
            start: POINT::default(),
            start_rect: rect,
            confirm,
            cancel,
        });
        let controls = s.controls.clone();
        for (_, control) in controls {
            unsafe {
                let _ = ShowWindow(control, SW_HIDE);
            }
        }
        let question = s.question;
        if !question.is_invalid() {
            unsafe {
                let _ = ShowWindow(question, SW_HIDE);
            }
        }
    }
    let dpi = dpi_for_point(POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED).0 as isize,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            origin.x,
            origin.y,
            desktop.width as i32,
            desktop.height as i32,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        let _ = SetLayeredWindowAttributes(hwnd, MASK, 255, LWA_COLORKEY | LWA_ALPHA);
        set_text(hwnd, "牧龙截图 · 调整冻结选区（Enter 确认，Esc 取消）");
        update_selection_font(hwnd, dpi);
        layout_adjust(hwnd, dpi);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    Ok(())
}

/// Restores the action bar. `image`/`rect` are `None` when the original pixels
/// and selection must stay exactly as they were (cancel or failed crop).
unsafe fn leave_adjust(hwnd: HWND, image: Option<Arc<Image>>, rect: Option<RECT>, hint: String) {
    let Some(adjust) = (unsafe { state(hwnd) }).and_then(|s| s.adjust.take()) else {
        return;
    };
    for window in [adjust.confirm, adjust.cancel] {
        if !window.is_invalid() {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
    let selection = rect.unwrap_or(adjust.original);
    if let Some(s) = unsafe { state(hwnd) } {
        if let Some(image) = image {
            s.image = Some(image);
        }
        if rect.is_some() {
            s.selection = selection;
        }
        s.toolbar = true;
        s.original = None;
        s.translated = None;
        s.show_translated = false;
        s.toolbar_hint = hint;
    }
    let dpi = dpi_for_point(POINT {
        x: selection.left + (selection.right - selection.left) / 2,
        y: selection.top + (selection.bottom - selection.top) / 2,
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT).0 as isize,
        );
        // Apply the style change (dropping WS_EX_LAYERED) before the bar is
        // moved back into place.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        if let Some(s) = state(hwnd) {
            let controls = s.controls.clone();
            for (_, control) in controls {
                let _ = ShowWindow(control, SW_SHOW);
            }
            let question = s.question;
            if !question.is_invalid() {
                let _ = ShowWindow(question, SW_SHOW);
            }
        }
        layout_toolbar(hwnd, dpi);
        update_body_font(hwnd, dpi);
        let _ = SetForegroundWindow(hwnd);
        if let Some(s) = state(hwnd) {
            let _ = SetFocus(Some(s.question));
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// Crops the adjusted rectangle out of the same frozen snapshot. Nothing is
/// written to disk or the clipboard here, and a rectangle that fell outside the
/// snapshot falls back to keeping the original image.
unsafe fn confirm_adjust(hwnd: HWND) {
    let Some((rect, origin, desktop)) = (unsafe { state(hwnd) }).and_then(|s| {
        let adjust = s.adjust.as_ref()?;
        Some((adjust.rect, s.origin, s.desktop.clone()))
    }) else {
        return;
    };
    let Some(desktop) = desktop else {
        unsafe { leave_adjust(hwnd, None, None, "冻结画面已释放，已保留原图".into()) };
        return;
    };
    let bounds = snapshot_bounds(origin, desktop.width, desktop.height);
    let rect = clamp_rect(rect, bounds, 2);
    match crop_from_snapshot(&desktop, origin, rect) {
        Some((width, height, rgb)) => unsafe {
            leave_adjust(
                hwnd,
                Some(Arc::new(Image {
                    width,
                    height,
                    rgb,
                })),
                Some(rect),
                format!("已调整选区：{width} × {height} px（来自同一冻结画面）"),
            )
        },
        None => unsafe {
            leave_adjust(hwnd, None, None, "调整区域超出冻结画面，已保留原图".into())
        },
    }
}

unsafe fn cancel_adjust(hwnd: HWND) {
    unsafe { leave_adjust(hwnd, None, None, "已取消调整，图片未修改".into()) };
}

fn copy_image(owner: HWND, image: &Image) -> Result<(), String> {
    let dib = image.dib()?;
    unsafe {
        // Allocate first, so allocation failure cannot clear the clipboard.
        let mem = GlobalAlloc(GMEM_MOVEABLE, dib.len()).map_err(|_| "无法分配图片内存")?;
        let p = GlobalLock(mem);
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("无法锁定图片内存".into());
        }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), p.cast(), dib.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = OpenClipboard(Some(owner)) {
            let _ = GlobalFree(Some(mem));
            return Err(format!("无法打开剪贴板：{e}"));
        }
        let _guard = ClipboardGuard;
        if EmptyClipboard().is_err()
            || SetClipboardData(8, Some(windows::Win32::Foundation::HANDLE(mem.0))).is_err()
        {
            let _ = GlobalFree(Some(mem));
            return Err("复制图片失败".into());
        }
    }
    Ok(())
}

fn save_image(owner: HWND, image: &Image) -> Result<bool, String> {
    let mut path = vec![0u16; 32768];
    for (dst, src) in path.iter_mut().zip("牧龙截图.png".encode_utf16()) {
        *dst = src;
    }
    // One filter avoids implying that a dropdown selection overrides the
    // filename. The explicit extension selects the encoder; no extension = PNG.
    let filter: Vec<u16> = "PNG / BMP 图片 (*.png;*.bmp)\0*.png;*.bmp\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        nFilterIndex: 1,
        lpstrDefExt: windows::core::w!("png"),
        lpstrTitle: windows::core::w!("另存图片（默认 PNG，也可指定 .bmp）"),
        Flags: OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        return if unsafe { CommDlgExtendedError() }.0 == 0 {
            Ok(false)
        } else {
            Err("无法打开另存图片对话框".into())
        };
    }
    use std::os::windows::ffi::OsStringExt;
    let n = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..n]));
    let bytes = image.encode_for_path(&path)?;
    std::fs::write(path, bytes).map_err(|_| "保存图片失败".to_string())?;
    Ok(true)
}

const AUTOSAVE_MAX_ATTEMPTS: u32 = 1000;

fn autosave_stamp(time: &SYSTEMTIME) -> String {
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

fn local_stamp() -> String {
    let time = unsafe { GetLocalTime() };
    autosave_stamp(&time)
}

fn autosave_file_name(stamp: &str, attempt: u32) -> String {
    if attempt <= 1 {
        format!("牧龙截图_{stamp}.png")
    } else {
        format!("牧龙截图_{stamp}_{attempt}.png")
    }
}

/// Automatic saving accepts only an existing local folder. Network shares and
/// mapped network drives are refused here as well as in the settings app.
fn validate_autosave_dir(dir: &Path) -> Result<(), String> {
    let raw = dir.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("未设置自动保存目录".into());
    }
    if raw.starts_with(r"\\") || raw.starts_with("//") || raw.contains("://") {
        return Err("自动保存目录必须是本机文件夹，不能使用网络路径".into());
    }
    let meta = std::fs::metadata(dir)
        .map_err(|_| "自动保存目录不存在或不可访问".to_string())?;
    if !meta.is_dir() {
        return Err("自动保存目录不是文件夹".into());
    }
    crate::image_file::reject_remote(dir)
        .map_err(|_| "自动保存目录不能位于网络驱动器".to_string())?;
    Ok(())
}

/// Writes the PNG with an exclusive create and never replaces an existing file.
/// A failed write removes its new, partial file.
fn write_autosave_png(dir: &Path, stamp: &str, png: &[u8]) -> Result<PathBuf, String> {
    for attempt in 1..=AUTOSAVE_MAX_ATTEMPTS {
        let path = dir.join(autosave_file_name(stamp, attempt));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(png) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("无法写入自动保存图片：{error}"));
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("无法创建自动保存文件：{error}")),
        }
    }
    Err("同名文件过多，未自动保存".into())
}

/// Encodes exactly the pixels that were just copied, using the existing
/// dependency-free PNG encoder.
fn autosave_png(image: &Image, dir: &Path) -> Result<PathBuf, String> {
    validate_autosave_dir(dir)?;
    let png = crate::screen_png::encode_rgb(image.width, image.height, &image.rgb)
        .map_err(|_| "无法编码自动保存的 PNG（数据无效或内存不足）".to_string())?;
    write_autosave_png(dir, &local_stamp(), &png)
}

/// Imported/unknown pixels are never eligible, even when autosave is enabled.
fn autosave_target(origin: ImageOrigin, configured: Option<PathBuf>) -> Option<PathBuf> {
    (origin == ImageOrigin::Screen).then_some(configured).flatten()
}

/// Called only after the clipboard copy succeeded, and only for screen-derived
/// pixels. `None` means the opt-in is off or the image came from a file or the
/// clipboard. A save failure becomes a status suffix, never a copy failure.
fn autosave_notice(image: &Image, origin: ImageOrigin) -> Option<String> {
    let dir = autosave_target(origin, crate::settings::screenshot_autosave_dir())?;
    Some(match autosave_png(image, &dir) {
        Ok(path) => format!("，已自动保存：{}", path.display()),
        Err(error) => format!("；自动保存失败：{error}（图片已复制）"),
    })
}

unsafe fn control(hwnd: HWND, id: usize) -> Option<HWND> {
    unsafe { state(hwnd) }.and_then(|s| {
        s.controls
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, control)| *control)
    })
}

fn edit_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

fn save_result(owner: HWND, markdown_text: &str) -> Result<bool, String> {
    if markdown_text.trim().is_empty() {
        return Err("没有可导出的分析结果".into());
    }
    let mut path = vec![0u16; 32768];
    for (dst, src) in path.iter_mut().zip("牧龙分析.md".encode_utf16()) {
        *dst = src;
    }
    let filter: Vec<u16> =
        "Markdown (*.md)\0*.md\0纯文本 (*.txt)\0*.txt\0\0".encode_utf16().collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        nFilterIndex: 1,
        lpstrDefExt: windows::core::w!("md"),
        lpstrTitle: windows::core::w!("导出分析结果（.md 保留结构，.txt 为纯文本）"),
        Flags: OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        return if unsafe { CommDlgExtendedError() }.0 == 0 {
            Ok(false)
        } else {
            Err("无法打开导出对话框".into())
        };
    }
    use std::os::windows::ffi::OsStringExt;
    let n = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..n]));
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let bytes = match extension.as_str() {
        "md" => crate::markdown::structured(markdown_text),
        "txt" => crate::markdown::plain(markdown_text),
        _ => return Err("导出文件请使用 .md 或 .txt 扩展名".into()),
    };
    // This is the only place a result file is written, and only after the
    // user confirms an explicit path in the Save dialog.
    std::fs::write(&path, bytes.as_bytes()).map_err(|error| format!("导出失败：{error}"))?;
    Ok(true)
}

unsafe fn toolbar_action(hwnd: HWND, id: usize) {
    if id == ID_CANCEL {
        request_close(hwnd);
        return;
    }
    let Some(s) = state(hwnd).filter(|s| s.toolbar && !s.busy && !s.closing && s.longshot.is_none()) else {
        return;
    };
    let Some(image) = s.image.clone() else { return };
    let question = s.question;
    let selection = s.selection;
    let origin = s.image_origin;
    let hint = match id {
        ID_IMAGE => copy_image(hwnd, &image).map(|_| {
            let mut message = String::from("已复制图片");
            if let Some(extra) = autosave_notice(&image, origin) {
                message.push_str(&extra);
            }
            message
        }),
        ID_SAVE => save_image(hwnd, &image).map(|saved| {
            if saved {
                "已保存图片".into()
            } else {
                "已取消保存，图片仍在内存中".into()
            }
        }),
        ID_PIN_IMAGE => match spawn_pin(image.clone(), selection) {
            Ok(()) => {
                request_close(hwnd);
                return;
            }
            Err(error) => Err(error),
        },
        ID_ANNOTATE => {
            // The editor is modal and owns the flattened result; disable the
            // palette so no second action can start from inside its loop.
            let _ = EnableWindow(hwnd, false);
            let result = annotate_selection(hwnd, image, selection);
            let _ = EnableWindow(hwnd, true);
            let _ = SetForegroundWindow(hwnd);
            if let Some(s) = state(hwnd) {
                let _ = SetFocus(Some(s.question));
            }
            result
        }
        ID_LONGSHOT => {
            if let Err(error) = start_longshot(hwnd) {
                if let Some(s) = state(hwnd) {
                    s.toolbar_hint = error;
                }
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return;
        }
        ID_ADJUST => {
            // Re-enter the frozen selection. The image stays untouched until the
            // user confirms the new rectangle.
            if let Err(error) = enter_adjust(hwnd) {
                if let Some(s) = state(hwnd) {
                    s.toolbar_hint = error;
                }
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return;
        }
        ID_OCR | ID_TRANSLATE | ID_TABLE | ID_ASK | ID_VISION | ID_OVERLAY => {
            if matches!(id, ID_ASK | ID_VISION)
                && wubi_ai_proto::validate_ocr_question("OCR", &window_text(question)).is_err()
            {
                Err("请输入问题（最多 2048 UTF-8 字节）".into())
            } else {
                if let Some(s) = state(hwnd) {
                    s.task = match id {
                        ID_OCR => "ocr",
                        ID_TRANSLATE => "translate",
                        ID_TABLE => "table",
                        ID_VISION => "vision",
                        ID_OVERLAY => "overlay",
                        _ => "ask",
                    }
                    .into();
                }
                begin_job(hwnd);
                return;
            }
        }
        _ => return,
    };
    if let Some(s) = state(hwnd) {
        s.toolbar_hint = hint.unwrap_or_else(|e| e);
    }
    let _ = InvalidateRect(Some(hwnd), None, true);
}

/// Parses one fixed-strip height from a numeric edit. Empty means zero.
unsafe fn parse_fixed_px(edit: HWND) -> Result<u32, String> {
    if edit.is_invalid() {
        return Ok(0);
    }
    let text = unsafe { window_text(edit) };
    let value = text.trim();
    if value.is_empty() {
        return Ok(0);
    }
    let parsed = value
        .parse::<u32>()
        .map_err(|_| "固定头尾请填写 0–4096 的整数".to_string())?;
    if parsed > 4096 {
        return Err("固定头尾请填写 0–4096 的整数".into());
    }
    Ok(parsed)
}

fn window_title_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return "未命名窗口".into();
    }
    let mut buffer = vec![0u16; (length as usize + 1).min(160)];
    let written = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
    let mut title = String::from_utf16_lossy(&buffer[..written.min(buffer.len())]);
    if title.chars().count() > 60 {
        title = title.chars().take(60).collect::<String>() + "…";
    }
    title
}

/// Resolves the single top-level window under a selected region. Every sampled
/// point must belong to the same visible, non-local window that contains the
/// whole selection, so a later capture can reject a switched or covered target.
fn longshot_target(selection: RECT, self_hwnd: HWND) -> Result<(HWND, String), String> {
    let width = selection.right - selection.left;
    let height = selection.bottom - selection.top;
    if width < 2 || height < 2 {
        return Err("选区太小，无法进行长截图".into());
    }
    let points = [
        POINT {
            x: selection.left + width / 2,
            y: selection.top + height / 2,
        },
        POINT {
            x: selection.left + width / 8,
            y: selection.top + height / 8,
        },
        POINT {
            x: selection.left + width / 2,
            y: selection.top + height / 8,
        },
        POINT {
            x: selection.left + width * 7 / 8,
            y: selection.top + height / 8,
        },
        POINT {
            x: selection.left + width / 8,
            y: selection.top + height / 2,
        },
        POINT {
            x: selection.left + width * 7 / 8,
            y: selection.top + height / 2,
        },
        POINT {
            x: selection.left + width / 8,
            y: selection.top + height * 7 / 8,
        },
        POINT {
            x: selection.left + width / 2,
            y: selection.top + height * 7 / 8,
        },
        POINT {
            x: selection.left + width * 7 / 8,
            y: selection.top + height * 7 / 8,
        },
    ];
    let mut root = HWND::default();
    for point in points {
        let hit = unsafe { WindowFromPoint(point) };
        if hit.is_invalid() {
            return Err("选区中没有可采集的窗口".into());
        }
        let candidate = unsafe { GetAncestor(hit, GA_ROOT) };
        if candidate.is_invalid() {
            return Err("无法确定选区的目标窗口".into());
        }
        if root.is_invalid() {
            root = candidate;
        } else if root != candidate {
            return Err("选区跨越了多个窗口，请只选择一个目标窗口".into());
        }
    }
    if root.is_invalid() || root == self_hwnd {
        return Err("请选择其他应用的窗口进行长截图".into());
    }
    unsafe {
        if !IsWindowVisible(root).as_bool() {
            return Err("目标窗口不可见，未采集".into());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == windows::Win32::System::Threading::GetCurrentProcessId() {
            return Err("长截图需要选择其他应用的窗口".into());
        }
        let mut window = RECT::default();
        if GetWindowRect(root, &mut window).is_err()
            || selection.left < window.left
            || selection.top < window.top
            || selection.right > window.right
            || selection.bottom > window.bottom
        {
            return Err("选区超出了目标窗口范围，请重新框选".into());
        }
    }
    Ok((root, window_title_text(root)))
}

fn register_longshot_frame_class() -> Result<(), String> {
    let module =
        unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }
            .map_err(|e| e.to_string())?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(longshot_frame_proc),
        hInstance: windows::Win32::Foundation::HINSTANCE(module.0),
        lpszClassName: LS_FRAME_CLASS,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS};
        if unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err("无法注册长截图边框窗口".into());
        }
    }
    Ok(())
}

/// Click-through paint-only strips placed just outside the selection. They
/// never cover selected pixels, never activate, and pass mouse input to the
/// window underneath; no input is synthesized.
unsafe extern "system" fn longshot_frame_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                let brush = CreateSolidBrush(COLORREF(0xff8800));
                FillRect(dc, &rc, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // HTTRANSPARENT: the frame must not intercept clicks meant for the
        // scrolling target.
        WM_NCHITTEST => LRESULT(-1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe fn show_longshot_overlay(selection: RECT, dpi: u32) -> Result<Vec<HWND>, String> {
    register_longshot_frame_class()?;
    let thickness = scaled_px(3, dpi).max(1);
    let candidates = [
        RECT {
            left: selection.left - thickness,
            top: selection.top - thickness,
            right: selection.right + thickness,
            bottom: selection.top,
        },
        RECT {
            left: selection.left - thickness,
            top: selection.bottom,
            right: selection.right + thickness,
            bottom: selection.bottom + thickness,
        },
        RECT {
            left: selection.left - thickness,
            top: selection.top,
            right: selection.left,
            bottom: selection.bottom,
        },
        RECT {
            left: selection.right,
            top: selection.top,
            right: selection.right + thickness,
            bottom: selection.bottom,
        },
    ];
    let mut overlay = Vec::new();
    for rect in candidates {
        if rect.right <= rect.left || rect.bottom <= rect.top {
            continue;
        }
        let created = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                LS_FRAME_CLASS,
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                None,
                None,
                None,
                None,
            )
        };
        match created {
            Ok(window) => overlay.push(window),
            Err(_) => {
                for window in overlay {
                    unsafe {
                        let _ = DestroyWindow(window);
                    }
                }
                return Err("无法显示长截图范围边框".into());
            }
        }
    }
    Ok(overlay)
}

unsafe fn destroy_longshot_overlay(overlay: &mut Vec<HWND>) {
    for window in overlay.drain(..) {
        if !window.is_invalid() {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
}

unsafe fn longshot_report(hwnd: HWND, text: &str, failed: bool) {
    if let Some(ls) = unsafe { state(hwnd) }.and_then(|s| s.longshot.as_mut()) {
        ls.last_failed = failed;
        if !ls.status.is_invalid() {
            unsafe { set_text(ls.status, text) };
        }
    }
    if let Some(s) = unsafe { state(hwnd) } {
        s.toolbar_hint = text.to_string();
    }
}

unsafe fn ls_child(
    parent: HWND,
    class: PCWSTR,
    text: PCWSTR,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    id: usize,
) -> Result<HWND, String> {
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            text,
            style,
            0,
            0,
            1,
            1,
            Some(parent),
            if id == 0 {
                None
            } else {
                Some(HMENU(id as *mut c_void))
            },
            None,
            None,
        )
    }
    .map_err(|_| "无法创建长截图控制栏".to_string())
}

unsafe fn destroy_handles(handles: &[HWND]) {
    for window in handles {
        if !window.is_invalid() {
            unsafe {
                let _ = DestroyWindow(*window);
            }
        }
    }
}

/// Moves the control panel and its children to a non-occluding position.
unsafe fn layout_longshot_panel(hwnd: HWND, dpi: u32) {
    let Some((selection, status, top_label, bottom_label, top_edit, bottom_edit)) =
        (unsafe { state(hwnd) }).and_then(|s| {
            s.longshot.as_ref().map(|l| {
                (
                    l.selection,
                    l.status,
                    l.top_label,
                    l.bottom_label,
                    l.top_edit,
                    l.bottom_edit,
                )
            })
        })
    else {
        return;
    };
    let work = monitor_work(selection);
    let width = scaled_px(660, dpi).min((work.right - work.left).max(1));
    let height = scaled_px(118, dpi);
    let Some(panel) = crate::longshot::panel_rect(
        selection,
        work,
        width,
        height,
        scaled_px(8, dpi).max(2),
    ) else {
        return;
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            panel.left,
            panel.top,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    let layout = crate::longshot::panel_layout(width, height, dpi);
    let controls = unsafe { state(hwnd) }.map(|s| s.controls.clone()).unwrap_or_default();
    for (id, rect) in [
        (ID_LS_TOP, layout.top_edit),
        (ID_LS_BOTTOM, layout.bottom_edit),
        (ID_LS_CAPTURE, layout.capture),
        (ID_LS_FINISH, layout.finish),
        (ID_LS_CANCEL, layout.cancel),
    ] {
        if let Some((_, control)) = controls.iter().find(|(key, _)| *key == id) {
            unsafe {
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
    for (control, rect) in [
        (status, layout.status),
        (top_label, layout.top_label),
        (bottom_label, layout.bottom_label),
        (top_edit, layout.top_edit),
        (bottom_edit, layout.bottom_edit),
    ] {
        if !control.is_invalid() {
            unsafe {
                let _ = MoveWindow(
                    control,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    true,
                );
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// Explicit toolbar action: hide the palette and enter manual scrolling mode.
/// The original snapshot is kept untouched until the user confirms Finish.
unsafe fn start_longshot(hwnd: HWND) -> Result<(), String> {
    let (selection, original, from_screen) = {
        let Some(s) = (unsafe { state(hwnd) }) else {
            return Err("截图窗口不可用".into());
        };
        if s.longshot.is_some() {
            return Err("长截图已在进行中".into());
        }
        (
            s.selection,
            s.image.clone().ok_or("没有可用的截图")?,
            s.from_screen,
        )
    };
    if !from_screen {
        return Err("长截图仅用于屏幕选区；拖入或粘贴的图片没有可滚动目标窗口".into());
    }
    let center = POINT {
        x: selection.left + (selection.right - selection.left) / 2,
        y: selection.top + (selection.bottom - selection.top) / 2,
    };
    let (target, title) = longshot_target(selection, hwnd)?;
    let work = monitor_work(selection);
    let dpi = dpi_for_point(center);
    let width = scaled_px(660, dpi).min((work.right - work.left).max(1));
    let height = scaled_px(118, dpi);
    if crate::longshot::panel_rect(
        selection,
        work,
        width,
        height,
        scaled_px(8, dpi).max(2),
    )
    .is_none()
    {
        return Err("屏幕上没有不遮挡选区的位置可放置长截图控制栏".into());
    }

    let mut created: Vec<HWND> = Vec::new();
    let mut controls: Vec<(usize, HWND)> = Vec::new();
    macro_rules! child {
        ($class:expr, $text:expr, $style:expr, $ex:expr, $id:expr) => {
            match unsafe { ls_child(hwnd, $class, $text, $style, $ex, $id) } {
                Ok(window) => {
                    created.push(window);
                    window
                }
                Err(error) => {
                    unsafe { destroy_handles(&created) };
                    return Err(error);
                }
            }
        };
    }

    let initial_text = HSTRING::from(format!(
        "目标：{title} · 手动滚动后点“继续采集”（不模拟输入）· 上限 32768 px / 1600 万像素"
    ));
    let status = child!(
        windows::core::w!("STATIC"),
        PCWSTR(initial_text.as_ptr()),
        WS_CHILD | WS_VISIBLE,
        Default::default(),
        0
    );
    let top_label = child!(
        windows::core::w!("STATIC"),
        windows::core::w!("固定顶部"),
        WS_CHILD | WS_VISIBLE,
        Default::default(),
        0
    );
    let bottom_label = child!(
        windows::core::w!("STATIC"),
        windows::core::w!("固定底部"),
        WS_CHILD | WS_VISIBLE,
        Default::default(),
        0
    );
    let top_edit = child!(
        windows::core::w!("EDIT"),
        windows::core::w!("0"),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        WS_EX_CLIENTEDGE,
        ID_LS_TOP
    );
    let bottom_edit = child!(
        windows::core::w!("EDIT"),
        windows::core::w!("0"),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        WS_EX_CLIENTEDGE,
        ID_LS_BOTTOM
    );
    for edit in [top_edit, bottom_edit] {
        unsafe {
            SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(5)), None);
        }
        controls.push((
            if edit == top_edit {
                ID_LS_TOP
            } else {
                ID_LS_BOTTOM
            },
            edit,
        ));
    }
    for (id, label) in [
        (ID_LS_CAPTURE, "继续采集"),
        (ID_LS_FINISH, "完成"),
        (ID_LS_CANCEL, "取消"),
    ] {
        let button = child!(
            windows::core::w!("BUTTON"),
            PCWSTR(HSTRING::from(label).as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            Default::default(),
            id
        );
        controls.push((id, button));
    }
    let overlay = match unsafe { show_longshot_overlay(selection, dpi) } {
        Ok(overlay) => overlay,
        Err(error) => {
            unsafe { destroy_handles(&created) };
            return Err(error);
        }
    };

    let old_controls = unsafe { state(hwnd) }
        .map(|s| std::mem::take(&mut s.controls))
        .unwrap_or_default();
    unsafe { destroy_handles(&old_controls.iter().map(|(_, h)| *h).collect::<Vec<_>>()) };
    if let Some(s) = unsafe { state(hwnd) } {
        s.longshot = Some(LongshotState {
            stitched: None,
            original,
            selection,
            target,
            top_edit,
            bottom_edit,
            status,
            top_label,
            bottom_label,
            overlay,
            last_failed: false,
        });
        // Frames are captured live from here on; the frozen desktop must not be
        // reused over the stitched result.
        s.desktop = None;
        s.controls = controls;
        s.question = HWND::default();
        s.edit = HWND::default();
        s.status = HWND::default();
        s.button = HWND::default();
    }
    unsafe {
        set_text(
            hwnd,
            "牧龙长截图 · 手动滚动目标窗口（不模拟滚轮、不使用全局钩子）",
        );
        layout_longshot_panel(hwnd, dpi);
        update_body_font(hwnd, dpi);
        if let Some(font) = state(hwnd).map(|s| s.body_font) {
            for control in [status, top_label, bottom_label] {
                SendMessageW(
                    control,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    Ok(())
}

/// Captures one frame after the user has scrolled. A failed attempt never
/// changes the stitched image and blocks Finish until a later attempt succeeds.
unsafe fn capture_longshot(hwnd: HWND) {
    let Some((selection, target, first, top_edit, bottom_edit)) =
        (unsafe { state(hwnd) }).and_then(|s| {
            s.longshot.as_ref().map(|l| {
                (
                    l.selection,
                    l.target,
                    l.stitched.is_none(),
                    l.top_edit,
                    l.bottom_edit,
                )
            })
        })
    else {
        return;
    };
    match longshot_target(selection, hwnd) {
        Ok((root, _)) if root == target => {}
        Ok(_) => {
            unsafe {
                longshot_report(
                    hwnd,
                    "目标窗口已切换；未追加。请回到原窗口后重试，或取消并保留原图",
                    true,
                )
            };
            return;
        }
        Err(error) => {
            unsafe { longshot_report(hwnd, &error, true) };
            return;
        }
    }
    let fixed = if first {
        match (unsafe { parse_fixed_px(top_edit) }, unsafe {
            parse_fixed_px(bottom_edit)
        }) {
            (Ok(top), Ok(bottom)) => (top, bottom),
            (Err(error), _) | (_, Err(error)) => {
                unsafe { longshot_report(hwnd, &error, true) };
                return;
            }
        }
    } else {
        let Some(ls) = (unsafe { state(hwnd) }).and_then(|s| s.longshot.as_ref()) else {
            return;
        };
        match ls.stitched.as_ref() {
            Some(stitched) => (stitched.fixed_top(), stitched.fixed_bottom()),
            None => (0, 0),
        }
    };
    let (width, height, rgb) = match grab(selection, true) {
        Ok(frame) => frame,
        Err(error) => {
            unsafe { longshot_report(hwnd, &format!("采集失败：{error}"), true) };
            return;
        }
    };
    let Some(ls) = (unsafe { state(hwnd) }).and_then(|s| s.longshot.as_mut()) else {
        return;
    };
    let hint_update: String;
    if let Some(stitched) = ls.stitched.as_mut() {
        match stitched.append(width, height, &rgb) {
            Ok(overlap) => {
                let message = format!(
                    "已采集 {} 帧 · 长图 {} × {} px · 本次重叠 {} px · 追加 {} px",
                    stitched.frames(),
                    stitched.width(),
                    stitched.height(),
                    overlap.verified,
                    overlap.skip
                );
                ls.last_failed = false;
                if !ls.status.is_invalid() {
                    unsafe { set_text(ls.status, &message) };
                }
                hint_update = message;
            }
            Err(error) => {
                ls.last_failed = true;
                if !ls.status.is_invalid() {
                    unsafe { set_text(ls.status, error.message()) };
                }
                hint_update = error.message().to_string();
            }
        }
    } else {
        match crate::longshot::Stitched::new(width, height, rgb, fixed.0, fixed.1) {
            Ok(stitched) => {
                let message = format!(
                    "第 1 帧已采集（{} × {} px）。请手动滚动目标窗口，再点“继续采集”；固定头尾 {} / {} px",
                    width,
                    height,
                    fixed.0,
                    fixed.1
                );
                ls.stitched = Some(stitched);
                ls.last_failed = false;
                unsafe {
                    let _ = EnableWindow(ls.top_edit, false);
                    let _ = EnableWindow(ls.bottom_edit, false);
                }
                if !ls.status.is_invalid() {
                    unsafe { set_text(ls.status, &message) };
                }
                hint_update = message;
            }
            Err(error) => {
                ls.last_failed = true;
                if !ls.status.is_invalid() {
                    unsafe { set_text(ls.status, error.message()) };
                }
                hint_update = error.message().to_string();
            }
        }
    }
    if let Some(s) = unsafe { state(hwnd) } {
        s.toolbar_hint = hint_update;
    }
}

/// Ends a session and rebuilds the normal palette around `image`. This is the
/// only path that replaces the snapshot; cancellation passes the original.
unsafe fn leave_longshot(hwnd: HWND, image: Arc<Image>, hint: String) {
    let selection = unsafe { state(hwnd) }
        .map(|s| {
            s.longshot
                .as_ref()
                .map(|l| l.selection)
                .unwrap_or(s.selection)
        })
        .unwrap_or_default();
    if let Some(mut ls) = unsafe { state(hwnd) }.and_then(|s| s.longshot.take()) {
        unsafe { destroy_longshot_overlay(&mut ls.overlay) };
        for control in [ls.status, ls.top_label, ls.bottom_label] {
            if !control.is_invalid() {
                unsafe {
                    let _ = DestroyWindow(control);
                }
            }
        }
    }
    let old_controls = unsafe { state(hwnd) }
        .map(|s| std::mem::take(&mut s.controls))
        .unwrap_or_default();
    for (_, control) in old_controls {
        if !control.is_invalid() {
            unsafe {
                let _ = DestroyWindow(control);
            }
        }
    }
    if let Some(s) = unsafe { state(hwnd) } {
        s.question = HWND::default();
        s.edit = HWND::default();
        s.status = HWND::default();
        s.button = HWND::default();
    }
    unsafe { show_toolbar_or_job(hwnd, image, selection) };
    if let Some(s) = unsafe { state(hwnd) } {
        s.toolbar_hint = hint;
        s.from_screen = false;
        s.image_origin = ImageOrigin::Screen;
        s.original = None;
        s.translated = None;
        s.show_translated = false;
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

unsafe fn finish_longshot(hwnd: HWND) {
    let Some((failed, frames)) = (unsafe { state(hwnd) }).and_then(|s| {
        s.longshot
            .as_ref()
            .map(|l| (l.last_failed, l.stitched.as_ref().map(|st| st.frames())))
    }) else {
        return;
    };
    if failed {
        unsafe {
            longshot_report(
                hwnd,
                "最近一次采集失败，未追加；请重试或取消（取消保留原图）",
                true,
            )
        };
        return;
    }
    let frames = frames.unwrap_or(0);
    if frames < 2 {
        unsafe {
            longshot_report(
                hwnd,
                crate::longshot::StitchError::NotEnoughFrames.message(),
                false,
            )
        };
        return;
    }
    let Some(stitched) = (unsafe { state(hwnd) })
        .and_then(|s| s.longshot.as_mut())
        .and_then(|l| l.stitched.take())
    else {
        return;
    };
    let (width, height, rgb) = stitched.into_image();
    let message = format!("长截图完成：{frames} 帧，{width} × {height} px。可复制、保存或标注。");
    unsafe {
        leave_longshot(
            hwnd,
            Arc::new(Image {
                width,
                height,
                rgb,
            }),
            message,
        )
    };
}

unsafe fn cancel_longshot(hwnd: HWND) {
    let Some((original, _)) = (unsafe { state(hwnd) }).and_then(|s| {
        s.longshot
            .as_ref()
            .map(|l| (l.original.clone(), l.selection))
    }) else {
        return;
    };
    unsafe {
        leave_longshot(
            hwnd,
            original,
            "已取消长截图，原图已保留；未写入文件或剪贴板".into(),
        )
    };
    // The restored image is still the live screen selection, so the user may
    // immediately start a new attempt.
    if let Some(s) = unsafe { state(hwnd) } {
        s.from_screen = true;
    }
}

unsafe fn longshot_action(hwnd: HWND, id: usize) {
    match id {
        ID_LS_CAPTURE => unsafe { capture_longshot(hwnd) },
        ID_LS_FINISH => unsafe { finish_longshot(hwnd) },
        ID_LS_CANCEL => unsafe { cancel_longshot(hwnd) },
        _ => {}
    }
}

unsafe fn setup_image_preview(hwnd: HWND) {
    let labels = [
        (ID_TOGGLE, "原图 / 译图", 16),
        (ID_PIN, "取消置顶", 132),
        (ID_PIN_IMAGE, "钉在桌面", 248),
        (ID_RESULT_IMAGE, "复制当前图", 364),
        (ID_RESULT_SAVE, "保存当前图", 480),
    ];
    let mut controls = Vec::new();
    for (id, label, x) in labels {
        if let Ok(control) = CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            &HSTRING::from(label),
            WS_CHILD | WS_VISIBLE,
            x,
            349,
            110,
            32,
            Some(hwnd),
            Some(HMENU(id as *mut c_void)),
            None,
            None,
        ) {
            controls.push((id, control));
        }
    }
    if let Some(s) = state(hwnd) {
        let (edit, button, status) = (s.edit, s.button, s.status);
        for id in [ID_FORMAT, ID_EXPORT] {
            if let Some((_, control)) = s.controls.iter().find(|(key, _)| *key == id) {
                let _ = ShowWindow(*control, SW_HIDE);
            }
        }
        s.controls = controls;
        let _ = MoveWindow(status, 16, 315, 540, 30, true);
        let _ = ShowWindow(edit, SW_HIDE);
        let _ = ShowWindow(button, SW_HIDE);
    }
    let _ = InvalidateRect(Some(hwnd), None, true);
}

unsafe fn displayed_image(s: &State) -> Option<Arc<Image>> {
    if s.show_translated {
        s.translated.clone().or_else(|| s.original.clone())
    } else {
        s.original.clone()
    }
}

unsafe fn begin_job(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    if unsafe { state(hwnd) }.is_none() {
        return;
    }
    let (image, question) = {
        let Some(s) = state(hwnd) else { return };
        let Some(image) = s.image.take() else { return };
        s.original = (s.task == "overlay").then(|| image.clone());
        // The live/frozen screen pixels are no longer needed once inference owns
        // this snapshot.
        s.desktop = None;
        let question = if matches!(s.task.as_str(), "ask" | "vision") {
            window_text(s.question)
        } else {
            String::new()
        };
        (image, question)
    };
    let result = CreateWindowExW(
        WS_EX_TOPMOST,
        CLASS,
        windows::core::w!("五笔 AI 截图"),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        620,
        460,
        None,
        None,
        None,
        None,
    )
    .unwrap_or_default();
    if result.is_invalid() {
        unsafe {
            DestroyWindow(hwnd).ok();
        }
        return;
    }
    unsafe {
        SetWindowLongPtrW(
            result,
            GWLP_USERDATA,
            GetWindowLongPtrW(hwnd, GWLP_USERDATA),
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd).ok();
    }
    let edit = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            windows::core::w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32),
            16,
            16,
            570,
            300,
            Some(result),
            None,
            None,
            None,
        )
        .unwrap_or_default()
    };
    let status = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("STATIC"),
            windows::core::w!("处理中…"),
            WS_CHILD | WS_VISIBLE,
            16,
            362,
            570,
            28,
            Some(result),
            None,
            None,
            None,
        )
        .unwrap_or_default()
    };
    let button = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            windows::core::w!("取消"),
            WS_CHILD | WS_VISIBLE,
            480,
            324,
            106,
            30,
            Some(result),
            Some(HMENU(ID_CANCEL as *mut c_void)),
            None,
            None,
        )
        .unwrap_or_default()
    };
    let format = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            windows::core::w!("纯文本"),
            WS_CHILD | WS_VISIBLE,
            16,
            324,
            110,
            30,
            Some(result),
            Some(HMENU(ID_FORMAT as *mut c_void)),
            None,
            None,
        )
        .unwrap_or_default()
    };
    let export = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("BUTTON"),
            windows::core::w!("导出 Markdown"),
            WS_CHILD | WS_VISIBLE,
            132,
            324,
            140,
            30,
            Some(result),
            Some(HMENU(ID_EXPORT as *mut c_void)),
            None,
            None,
        )
        .unwrap_or_default()
    };
    unsafe {
        let _ = EnableWindow(format, false);
        let _ = EnableWindow(export, false);
    }
    let (sender, receiver) = mpsc::channel();
    let (task, dir, cancel) = {
        let Some(s) = (unsafe { state(result) }) else {
            return;
        };
        s.busy = true;
        s.result_window = true;
        s.toolbar = false;
        s.question = HWND::default();
        s.controls.clear();
        if !format.is_invalid() {
            s.controls.push((ID_FORMAT, format));
        }
        if !export.is_invalid() {
            s.controls.push((ID_EXPORT, export));
        }
        s.start = None;
        s.edit = edit;
        s.status = status;
        s.button = button;
        s.receiver = Some(receiver);
        (s.task.clone(), s.dll_dir.clone(), s.cancel.clone())
    };
    update_body_font(result, windows::Win32::UI::HiDpi::GetDpiForWindow(result));
    let target = result.0 as usize;
    crate::screen_job::dispatch(move || {
        let answer = std::panic::catch_unwind(|| {
            if matches!(task.as_str(), "vision" | "overlay") {
                crate::screen_job::special(
                    &task,
                    &dir,
                    image.width,
                    image.height,
                    &image.rgb,
                    &question,
                    &cancel,
                )
            } else if task == "ask" {
                crate::screen_job::process_question(
                    &dir,
                    image.width,
                    image.height,
                    &image.rgb,
                    &question,
                    &cancel,
                )
                .map(|(text, hint)| (text, hint, None))
            } else {
                crate::screen_job::process(
                    &task,
                    &dir,
                    image.width,
                    image.height,
                    &image.rgb,
                    &cancel,
                )
                .map(|(text, hint)| (text, hint, None))
            }
        })
        .unwrap_or_else(|_| Err("截图处理异常退出".into()));
        // DONE is only a wake-up. The result never crosses the window-message boundary,
        // so a forged or stale message cannot supply a pointer for us to dereference.
        if sender.send(answer).is_ok() {
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut c_void)),
                    DONE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    });
}

fn copy_unicode(owner: HWND, text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        OpenClipboard(Some(owner)).map_err(|e| e.to_string())?;
        let _guard = ClipboardGuard;
        EmptyClipboard().map_err(|e| e.to_string())?;
        let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|e| e.to_string())?;
        let p = GlobalLock(mem);
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("无法分配剪贴板内存".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p.cast(), wide.len());
        let _ = GlobalUnlock(mem);
        if SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return Err("复制失败".into());
        }
    }
    Ok(())
}
struct ClipboardGuard;
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

// ---------------------------------------------------------------------------
// Independent pinned image
// ---------------------------------------------------------------------------

struct PinState {
    width: u32,
    height: u32,
    dib: PinDib,
    scale: f64,
    topmost: bool,
    dragging: Option<(POINT, RECT)>,
    hover: bool,
    tracking: bool,
    font: HFONT,
    /// Display-only opacity; the DIB itself is never modified.
    alpha: u8,
    notice: Option<Instant>,
}

impl Drop for PinState {
    fn drop(&mut self) {
        if !self.font.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

static PIN_THREADS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

fn prune_pin_threads() {
    if let Ok(mut threads) = PIN_THREADS.lock() {
        let mut live = Vec::new();
        for handle in std::mem::take(&mut *threads) {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                live.push(handle);
            }
        }
        *threads = live;
    }
}

/// Direct `--screen` invocations have no service loop behind them, so `main`
/// calls this to keep the process alive until every pin is closed. Worker
/// sessions deliberately do not call it: their next command must not wait.
pub fn wait_for_pins() {
    loop {
        let handle = PIN_THREADS
            .lock()
            .ok()
            .and_then(|mut threads| threads.pop());
        match handle {
            Some(handle) => {
                let _ = handle.join();
            }
            None => break,
        }
    }
}

/// The pin gets its own thread and message loop: the screenshot window can be
/// destroyed without destroying it, and closing it releases the image, padded
/// DIB and font with the thread.
fn spawn_pin(image: Arc<Image>, selection: RECT) -> Result<(), String> {
    prune_pin_threads();
    let handle = std::thread::Builder::new()
        .name("wubi-pinned-image".into())
        .spawn(move || pin_thread(image, selection))
        .map_err(|e| format!("无法启动钉图：{e}"))?;
    if let Ok(mut threads) = PIN_THREADS.lock() {
        threads.push(handle);
    }
    Ok(())
}

fn pin_font(dpi: u32) -> HFONT {
    unsafe {
        let mut desc = LOGFONTW {
            lfHeight: body_height(dpi),
            lfWeight: 400,
            ..Default::default()
        };
        for (dst, ch) in desc
            .lfFaceName
            .iter_mut()
            .zip("Microsoft YaHei UI".encode_utf16())
        {
            *dst = ch;
        }
        CreateFontIndirectW(&desc)
    }
}

unsafe fn update_pin_font(hwnd: HWND, dpi: u32) {
    let Some(s) = pin_state(hwnd) else { return };
    let font = pin_font(dpi);
    if font.is_invalid() {
        return;
    }
    let old = std::mem::replace(&mut s.font, font);
    if !old.is_invalid() {
        unsafe {
            let _ = DeleteObject(old.into());
        }
    }
}

unsafe fn pin_state(hwnd: HWND) -> Option<&'static mut PinState> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PinState;
    unsafe { p.as_mut() }
}

fn register_pin_class() -> Result<(), String> {
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pin_wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: PIN_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS};
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册钉图窗口".into());
            }
        }
    }
    Ok(())
}

fn pin_thread(image: Arc<Image>, selection: RECT) {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        if register_pin_class().is_err() {
            return;
        }
        let work = monitor_work(selection);
        let scale = pin_initial_scale(image.width, image.height, work);
        let (width, height) = pin_size(image.width, image.height, scale);
        let at = pin_position(selection, width, height, work);
        let dib = pin_dib(&image);
        let state = Box::new(PinState {
            width: image.width,
            height: image.height,
            dib,
            scale,
            topmost: true,
            dragging: None,
            hover: false,
            tracking: false,
            font: HFONT::default(),
            alpha: 255,
            notice: None,
        });
        // The padded DIB is now the only pixel copy the pin needs.
        drop(image);
        let ptr = Box::into_raw(state);
        let module = match windows::Win32::System::LibraryLoader::GetModuleHandleW(None) {
            Ok(module) => module,
            Err(_) => {
                drop(Box::from_raw(ptr));
                return;
            }
        };
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            PIN_CLASS,
            windows::core::w!("牧龙钉图"),
            WS_POPUP,
            at.x,
            at.y,
            width,
            height,
            None,
            None,
            Some(module.into()),
            Some(ptr.cast()),
        ) {
            Ok(hwnd) => hwnd,
            Err(_) => {
                drop(Box::from_raw(ptr));
                return;
            }
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        // A layered window stays unpainted until its attributes are set; full
        // opacity here keeps the original look, Ctrl+wheel lowers it later.
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        update_pin_font(hwnd, windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn pin_paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let black = CreateSolidBrush(COLORREF(0));
        FillRect(dc, &client, black);
        let _ = DeleteObject(black.into());
        if let Some(s) = pin_state(hwnd) {
            StretchDIBits(
                dc,
                0,
                0,
                client.right,
                client.bottom,
                0,
                0,
                s.width as i32,
                s.height as i32,
                Some(s.dib.data.as_ptr().cast()),
                &s.dib.info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            if s.hover {
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
                let font = s.font;
                let topmost = s.topmost;
                for (button, rect) in pin_toolbar(client.right, client.bottom, dpi) {
                    let active = button == PinButton::Topmost && topmost;
                    let brush = CreateSolidBrush(COLORREF(if active { 0xe07a00 } else { 0x303030 }));
                    FillRect(dc, &rect, brush);
                    let _ = DeleteObject(brush.into());
                    let border = CreateSolidBrush(COLORREF(0x808080));
                    FrameRect(dc, &rect, border);
                    let _ = DeleteObject(border.into());
                    let label = match button {
                        PinButton::Topmost => {
                            if topmost {
                                "取消置顶"
                            } else {
                                "置顶"
                            }
                        }
                        PinButton::Reset => "1:1",
                        PinButton::Close => "×",
                    };
                    let saved = SaveDC(dc);
                    SelectObject(dc, font.into());
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, COLORREF(0xffffff));
                    let mut text: Vec<u16> = label.encode_utf16().collect();
                    let mut at = rect;
                    DrawTextW(
                        dc,
                        &mut text,
                        &mut at,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    let _ = RestoreDC(dc, saved);
                }
            }
            if s.notice
                .is_some_and(|shown| pin_notice_active(shown, Instant::now()))
            {
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
                let margin = scaled_px(4, dpi).max(1);
                let height = scaled_px(22, dpi).max(12).min(client.bottom.max(12));
                let width = scaled_px(210, dpi)
                    .max(60)
                    .min((client.right - margin * 2).max(1));
                let rect = RECT {
                    left: margin,
                    top: margin,
                    right: margin + width,
                    bottom: margin + height,
                };
                let brush = CreateSolidBrush(COLORREF(0x202020));
                FillRect(dc, &rect, brush);
                let _ = DeleteObject(brush.into());
                let border = CreateSolidBrush(COLORREF(0x808080));
                FrameRect(dc, &rect, border);
                let _ = DeleteObject(border.into());
                let saved = SaveDC(dc);
                SelectObject(dc, s.font.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0xffffff));
                let mut text: Vec<u16> = pin_opacity_text(s.alpha).encode_utf16().collect();
                let mut at = rect;
                DrawTextW(
                    dc,
                    &mut text,
                    &mut at,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                let _ = RestoreDC(dc, saved);
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn pin_reset(hwnd: HWND) {
    let Some(s) = pin_state(hwnd) else { return };
    s.scale = 1.0;
    let (width, height) = pin_size(s.width, s.height, 1.0);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

unsafe fn pin_toggle_topmost(hwnd: HWND) {
    let Some(s) = pin_state(hwnd) else { return };
    s.topmost = !s.topmost;
    let top = if s.topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(top),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe extern "system" fn pin_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        // Clicking a pinned image must not move keyboard focus away from the
        // application the user is working in.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            unsafe { pin_paint(hwnd) };
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut at = POINT::default();
            let mut client = RECT::default();
            let over_button = unsafe {
                GetCursorPos(&mut at).is_ok()
                    && ScreenToClient(hwnd, &mut at).as_bool()
                    && GetClientRect(hwnd, &mut client).is_ok()
                    && pin_hit(
                        at,
                        client.right,
                        client.bottom,
                        windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd),
                    )
                    .is_some()
            };
            let cursor = if over_button { IDC_HAND } else { IDC_SIZEALL };
            unsafe {
                let _ = SetCursor(Some(LoadCursorW(None, cursor).unwrap_or_default()));
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let at = client_point(lp);
            let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
            let button = unsafe { pin_state(hwnd) }
                .filter(|s| s.hover)
                .and_then(|_s| {
                    let mut client = RECT::default();
                    unsafe { GetClientRect(hwnd, &mut client).ok() };
                    pin_hit(at, client.right, client.bottom, dpi)
                });
            match button {
                Some(PinButton::Close) => {
                    unsafe { DestroyWindow(hwnd).ok() };
                }
                Some(PinButton::Reset) => unsafe { pin_reset(hwnd) },
                Some(PinButton::Topmost) => unsafe { pin_toggle_topmost(hwnd) },
                None => {
                    let mut cursor = POINT::default();
                    let mut rect = RECT::default();
                    if unsafe { GetCursorPos(&mut cursor).is_ok() }
                        && unsafe { GetWindowRect(hwnd, &mut rect).is_ok() }
                    {
                        if let Some(s) = unsafe { pin_state(hwnd) } {
                            s.dragging = Some((cursor, rect));
                        }
                        unsafe {
                            SetCapture(hwnd);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(s) = unsafe { pin_state(hwnd) } {
                s.dragging = None;
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(s) = unsafe { pin_state(hwnd) } {
                s.dragging = None;
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let Some(s) = (unsafe { pin_state(hwnd) }) else {
                return LRESULT(0);
            };
            if let Some((from, window)) = s.dragging {
                let mut now = POINT::default();
                if unsafe { GetCursorPos(&mut now).is_ok() } {
                    let left = window.left + now.x - from.x;
                    let top = window.top + now.y - from.y;
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            left,
                            top,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            } else {
                let first = !s.hover;
                s.hover = true;
                if !s.tracking {
                    s.tracking = true;
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = unsafe { TrackMouseEvent(&mut tracking) };
                }
                if first {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(s) = unsafe { pin_state(hwnd) } {
                if s.hover {
                    s.hover = false;
                    s.tracking = false;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16 as i32;
            let keys = (wp.0 & 0xffff) as usize;
            let Some(s) = (unsafe { pin_state(hwnd) }) else {
                return LRESULT(0);
            };
            let Some(action) = pin_wheel_action(keys, delta, s.alpha) else {
                return LRESULT(0);
            };
            if let PinWheel::Opacity(alpha) = action {
                let changed = alpha != s.alpha;
                s.alpha = alpha;
                // Keep the notice even at the floor so the clamp is visible.
                s.notice = Some(Instant::now());
                unsafe {
                    if changed {
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                    }
                    let _ = SetTimer(Some(hwnd), PIN_TIMER, 120, None);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            let PinWheel::Zoom(factor) = action else {
                return LRESULT(0);
            };
            let anchor = POINT {
                x: (lp.0 as u32 & 0xffff) as i16 as i32,
                y: ((lp.0 as u32 >> 16) & 0xffff) as i16 as i32,
            };
            let mut window = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut window) }.is_err() {
                return LRESULT(0);
            }
            if let Some((scale, rect)) = pin_zoom(
                s.width,
                s.height,
                s.scale,
                factor,
                anchor,
                window,
            ) {
                s.scale = scale;
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == PIN_TIMER => {
            if let Some(s) = unsafe { pin_state(hwnd) } {
                if !s
                    .notice
                    .is_some_and(|shown| pin_notice_active(shown, Instant::now()))
                {
                    s.notice = None;
                    unsafe {
                        let _ = KillTimer(Some(hwnd), PIN_TIMER);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            unsafe {
                update_pin_font(hwnd, dpi);
                // The image is physical pixels; keep 1:1 mapping instead of the
                // DPI-suggested resize.
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut PinState;
            if !p.is_null() {
                unsafe {
                    drop(Box::from_raw(p));
                }
            }
            unsafe {
                let _ = PostQuitMessage(0);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Pointer shape for the eight resize grips. Visual only; the hit test itself
/// is `adjust_grip_at`, so the cursor and the drag always agree.
unsafe fn adjust_cursor(hwnd: HWND) -> PCWSTR {
    let Some((view, dpi)) = (unsafe { state(hwnd) }).and_then(|s| {
        let adjust = s.adjust.as_ref()?;
        Some((
            offset_rect(adjust.rect, -s.origin.x, -s.origin.y),
            windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd),
        ))
    }) else {
        return IDC_ARROW;
    };
    let mut at = POINT::default();
    if unsafe { GetCursorPos(&mut at) }.is_err()
        || !unsafe { ScreenToClient(hwnd, &mut at) }.as_bool()
    {
        return IDC_ARROW;
    }
    match adjust_grip_at(view, at, dpi) {
        Some(AdjustGrip::NorthWest | AdjustGrip::SouthEast) => IDC_SIZENWSE,
        Some(AdjustGrip::NorthEast | AdjustGrip::SouthWest) => IDC_SIZENESW,
        Some(AdjustGrip::North | AdjustGrip::South) => IDC_SIZENS,
        Some(AdjustGrip::West | AdjustGrip::East) => IDC_SIZEWE,
        Some(AdjustGrip::Move) => IDC_SIZEALL,
        None => IDC_ARROW,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let p = client_point(lp);
            if let Some(s) = unsafe { state(hwnd) } {
                if s.adjust.is_some() {
                    let origin = s.origin;
                    let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
                    if let Some(adjust) = s.adjust.as_mut() {
                        let view = offset_rect(adjust.rect, -origin.x, -origin.y);
                        if let Some(grip) = adjust_grip_at(view, p, dpi) {
                            adjust.grip = Some(grip);
                            adjust.start = p;
                            adjust.start_rect = adjust.rect;
                            unsafe { SetCapture(hwnd) };
                        }
                    }
                    return LRESULT(0);
                }
            }
            let selecting = if let Some(s) = unsafe { state(hwnd) } {
                if !s.result_window && !s.toolbar {
                    s.start = Some(p);
                    s.current = p;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if selecting {
                unsafe {
                    SetCapture(hwnd);
                    let _ = SetLayeredWindowAttributes(hwnd, MASK, 255, LWA_COLORKEY | LWA_ALPHA);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                let point = client_point(lp);
                let mut moved = false;
                if let Some(s) = unsafe { state(hwnd) } {
                    s.current = point;
                    let origin = s.origin;
                    let bounds = s
                        .desktop
                        .as_ref()
                        .map(|d| snapshot_bounds(origin, d.width, d.height));
                    if wp.0 & 1 != 0 {
                        if let (Some(adjust), Some(bounds)) = (s.adjust.as_mut(), bounds) {
                            if let Some(grip) = adjust.grip {
                                let delta = POINT {
                                    x: point.x - adjust.start.x,
                                    y: point.y - adjust.start.y,
                                };
                                let next =
                                    adjust_drag(adjust.start_rect, grip, delta, bounds, 2);
                                moved = next != adjust.rect;
                                adjust.rect = next;
                            }
                        }
                    }
                }
                if moved {
                    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                    unsafe {
                        layout_adjust(hwnd, dpi);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            let repaint = if wp.0 & 1 != 0 {
                if let Some(s) = unsafe { state(hwnd) } {
                    if !s.result_window && !s.toolbar {
                        s.current = client_point(lp);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let handled = if let Some(s) = unsafe { state(hwnd) } {
                if !s.result_window && !s.toolbar && s.start.is_some() {
                    let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
                    let step = if delta >= 0 { 16 } else { -16 };
                    s.magnifier = (s.magnifier + step).clamp(MAGNIFIER_MIN, MAGNIFIER_MAX);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if handled {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                if let Some(adjust) = unsafe { state(hwnd) }.and_then(|s| s.adjust.as_mut()) {
                    adjust.grip = None;
                }
                return LRESULT(0);
            }
            if unsafe { state(hwnd) }
                .is_some_and(|s| !s.result_window && !s.toolbar && s.start.take().is_some())
            {
                unsafe {
                    request_close(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                unsafe {
                    show_drop_error(hwnd, "正在调整选区，请先确认或取消");
                    DragFinish(HDROP(wp.0 as *mut c_void));
                }
            } else if unsafe { state(hwnd) }.is_some_and(|s| s.longshot.is_some()) {
                unsafe {
                    show_drop_error(hwnd, "长截图进行中，请先完成或取消");
                    DragFinish(HDROP(wp.0 as *mut c_void));
                }
            } else {
                unsafe { handle_drop(hwnd, HDROP(wp.0 as *mut c_void)) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                if let Some(adjust) = unsafe { state(hwnd) }.and_then(|s| s.adjust.as_mut()) {
                    adjust.grip = None;
                }
                let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                unsafe {
                    let _ = ReleaseCapture();
                    layout_adjust(hwnd, dpi);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                return LRESULT(0);
            }
            let mut r = None;
            if let Some(s) = unsafe { state(hwnd) } {
                if let Some(a) = s.start.take().filter(|_| !s.result_window && !s.toolbar) {
                    let b = client_point(lp);
                    let mut x = normalized(a, b);
                    x.left += s.origin.x;
                    x.right += s.origin.x;
                    x.top += s.origin.y;
                    x.bottom += s.origin.y;
                    r = Some(x);
                }
            }
            if let Some(x) = r {
                unsafe {
                    let _ = ReleaseCapture();
                    finish_selection(hwnd, x);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                unsafe { cancel_adjust(hwnd) };
            } else if unsafe { state(hwnd) }.is_some_and(|s| s.longshot.is_some()) {
                unsafe { cancel_longshot(hwnd) };
            } else {
                unsafe { request_close(hwnd) };
            }
            LRESULT(0)
        }
        WM_KEYDOWN
            if wp.0 == VK_RETURN.0 as usize
                && unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) =>
        {
            unsafe { confirm_adjust(hwnd) };
            LRESULT(0)
        }
        WM_COMMAND => {
            if unsafe { state(hwnd) }.is_some_and(|s| s.adjust.is_some()) {
                let target = unsafe { state(hwnd) }
                    .and_then(|s| s.adjust.as_ref().map(|a| (a.confirm, a.cancel)));
                if let Some((confirm, cancel)) = target {
                    let id = wp.0 & 0xffff;
                    let from = HWND(lp.0 as *mut c_void);
                    if id == ID_ADJUST_OK && from == confirm {
                        unsafe { confirm_adjust(hwnd) };
                    } else if id == ID_ADJUST_CANCEL && from == cancel {
                        unsafe { cancel_adjust(hwnd) };
                    }
                }
                return LRESULT(0);
            }
            let id = wp.0 & 0xffff;
            if unsafe { state(hwnd) }.is_some_and(|s| s.longshot.is_some()) {
                // Longshot controls only; ignore edit notifications and any
                // command that did not come from a current child control.
                let valid = unsafe { state(hwnd) }.is_some_and(|s| {
                    s.controls
                        .iter()
                        .any(|(key, h)| *key == id && h.0 as isize == lp.0)
                });
                if valid {
                    unsafe { longshot_action(hwnd, id) };
                }
                return LRESULT(0);
            }
            if state(hwnd).is_some_and(|s| s.toolbar) {
                // Only accept a click from a current child button, never an arbitrary ID.
                let valid = state(hwnd).is_some_and(|s| {
                    s.controls
                        .iter()
                        .any(|(key, h)| *key == id && h.0 as isize == lp.0)
                });
                if valid {
                    toolbar_action(hwnd, id);
                }
                return LRESULT(0);
            }
            if matches!(
                id,
                ID_TOGGLE | ID_PIN | ID_PIN_IMAGE | ID_RESULT_IMAGE | ID_RESULT_SAVE
            ) {
                let valid = state(hwnd).is_some_and(|s| {
                    s.result_window
                        && !s.busy
                        && s.controls
                            .iter()
                            .any(|(key, h)| *key == id && h.0 as isize == lp.0)
                });
                if valid {
                    if id == ID_TOGGLE {
                        if let Some(s) = state(hwnd) {
                            s.show_translated = !s.show_translated;
                        }
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    } else if id == ID_PIN {
                        if let Some(s) = state(hwnd) {
                            s.pinned = !s.pinned;
                            let pinned = s.pinned;
                            let top = if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST };
                            let _ = SetWindowPos(
                                hwnd,
                                Some(top),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                            set_text(
                                HWND(lp.0 as *mut c_void),
                                if pinned { "取消置顶" } else { "置顶" },
                            );
                        }
                    } else if id == ID_PIN_IMAGE {
                        let image = state(hwnd).and_then(|s| displayed_image(s));
                        let selection = state(hwnd).map(|s| s.selection).unwrap_or_default();
                        let status = state(hwnd).map(|s| s.status);
                        if let (Some(image), Some(status)) = (image, status) {
                            let message = match spawn_pin(image, selection) {
                                Ok(()) => "已钉在桌面".into(),
                                Err(error) => error,
                            };
                            set_text(status, &message);
                        }
                    } else if let Some((image, origin)) =
                        state(hwnd).and_then(|s| displayed_image(s).map(|image| (image, s.image_origin)))
                    {
                        let message = if id == ID_RESULT_IMAGE {
                            copy_image(hwnd, &image).map(|_| {
                                let mut message = String::from("已复制");
                                if let Some(extra) = autosave_notice(&image, origin) {
                                    message.push_str(&extra);
                                }
                                message
                            })
                        } else {
                            save_image(hwnd, &image).map(|ok| {
                                if ok {
                                    "已保存".into()
                                } else {
                                    "已取消保存".into()
                                }
                            })
                        };
                        if let Some(status) = state(hwnd).map(|s| s.status) {
                            set_text(status, &message.unwrap_or_else(|e| e));
                        }
                    }
                }
            } else if id == ID_CANCEL {
                unsafe { request_close(hwnd) };
            } else if id == ID_FORMAT {
                let data = unsafe { state(hwnd) }
                    .filter(|s| {
                        s.result_window
                            && !s.busy
                            && !s.closing
                            && s.result_ready
                            && s.controls
                                .iter()
                                .any(|(key, h)| *key == id && h.0 as isize == lp.0)
                    })
                    .map(|s| (s.edit, s.result_text.clone(), s.formatted));
                if let Some((edit, raw, formatted)) = data {
                    let next = !formatted;
                    let shown = if next {
                        crate::markdown::render(&raw)
                    } else {
                        crate::markdown::plain(&raw)
                    };
                    unsafe { set_text(edit, &edit_text(&shown)) };
                    if let Some(s) = unsafe { state(hwnd) } {
                        s.formatted = next;
                    }
                    if let Some(control) = unsafe { control(hwnd, ID_FORMAT) } {
                        unsafe {
                            set_text(control, if next { "纯文本" } else { "Markdown 排版" })
                        };
                    }
                }
            } else if id == ID_EXPORT {
                let data = unsafe { state(hwnd) }
                    .filter(|s| {
                        s.result_window
                            && !s.busy
                            && !s.closing
                            && s.result_ready
                            && s.controls
                                .iter()
                                .any(|(key, h)| *key == id && h.0 as isize == lp.0)
                    })
                    .map(|s| (s.result_text.clone(), s.status));
                if let Some((raw, status_handle)) = data {
                    let message = match save_result(hwnd, &raw) {
                        Ok(true) => "已导出分析结果".to_string(),
                        Ok(false) => "已取消导出，未写入文件".to_string(),
                        Err(error) => error,
                    };
                    unsafe { set_text(status_handle, &message) };
                }
            } else if id == ID_COPY {
                let data = unsafe { state(hwnd) }
                    .filter(|s| {
                        s.result_window && !s.busy && !s.closing && s.button.0 as isize == lp.0
                    })
                    .map(|s| (s.result_text.clone(), s.status));
                if let Some((raw, status_handle)) = data {
                    let status = if raw.trim().is_empty() {
                        "没有可复制的结果"
                    } else {
                        match copy_unicode(hwnd, &crate::markdown::structured(&raw)) {
                            Ok(()) => "已复制结构化 Markdown",
                            Err(_) => "复制失败",
                        }
                    };
                    unsafe { set_text(status_handle, status) };
                }
            }
            LRESULT(0)
        }
        DONE => {
            let completed = if let Some(s) = unsafe { state(hwnd) } {
                match s.receiver.as_ref().map(Receiver::try_recv) {
                    Some(Ok(answer)) => {
                        s.receiver = None;
                        s.busy = false;
                        Some((answer, s.closing, s.edit, s.status, s.button))
                    }
                    Some(Err(TryRecvError::Empty)) | None => None,
                    Some(Err(TryRecvError::Disconnected)) => {
                        s.receiver = None;
                        s.busy = false;
                        Some((
                            Err("截图工作线程异常退出".into()),
                            s.closing,
                            s.edit,
                            s.status,
                            s.button,
                        ))
                    }
                }
            } else {
                None
            };
            if let Some((answer, closing, edit, status, button)) = completed {
                if closing {
                    unsafe { DestroyWindow(hwnd).ok() };
                } else {
                    match answer {
                        Ok((text, hint, translated)) => unsafe {
                            if let Some(rgb) = translated {
                                let dimensions = state(hwnd)
                                    .and_then(|s| s.original.as_ref())
                                    .map(|i| (i.width, i.height));
                                if let Some((width, height)) = dimensions.filter(|(w, h)| {
                                    u64::from(*w) * u64::from(*h) * 3 == rgb.len() as u64
                                }) {
                                    if let Some(s) = state(hwnd) {
                                        s.translated = Some(Arc::new(Image { width, height, rgb }));
                                        s.show_translated = true;
                                    }
                                    setup_image_preview(hwnd);
                                }
                            }
                            if let Some(s) = state(hwnd) {
                                s.result_text = text.clone();
                                s.result_ready = true;
                                s.formatted = true;
                            }
                            set_text(edit, &edit_text(&crate::markdown::render(&text)));
                            for id in [ID_FORMAT, ID_EXPORT] {
                                if let Some(control) = control(hwnd, id) {
                                    let _ = EnableWindow(control, true);
                                }
                            }
                            if let Some(control) = control(hwnd, ID_FORMAT) {
                                set_text(control, "纯文本");
                            }
                            set_text(status, &hint);
                            set_text(button, "复制 Markdown");
                            let _ = SetWindowLongPtrW(button, GWLP_ID, ID_COPY as isize);
                        },
                        Err(e) => unsafe {
                            if let Some(s) = state(hwnd) {
                                s.result_text.clear();
                                s.result_ready = false;
                            }
                            for id in [ID_FORMAT, ID_EXPORT] {
                                if let Some(control) = control(hwnd, id) {
                                    let _ = EnableWindow(control, false);
                                }
                            }
                            set_text(edit, &edit_text(&e));
                            set_text(status, &e);
                            set_text(button, "关闭");
                            let _ = SetWindowLongPtrW(button, GWLP_ID, ID_CANCEL as isize);
                        },
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            if state(hwnd)
                .is_some_and(|s| s.toolbar && s.longshot.is_none())
            {
                layout_toolbar(hwnd, dpi);
            }
            if state(hwnd).is_some_and(|s| s.longshot.is_some()) {
                unsafe { layout_longshot_panel(hwnd, dpi) };
            }
            if state(hwnd).is_some_and(|s| s.adjust.is_some()) {
                unsafe { layout_adjust(hwnd, dpi) };
            }
            if state(hwnd).is_some_and(|s| !s.toolbar && !s.result_window) {
                update_selection_font(hwnd, dpi);
            }
            update_body_font(hwnd, dpi);
            LRESULT(0)
        }
        WM_SETCURSOR if state(hwnd).is_some_and(|s| s.adjust.is_some()) => {
            unsafe {
                let cursor = LoadCursorW(None, adjust_cursor(hwnd)).unwrap_or_default();
                let _ = SetCursor(Some(cursor));
            }
            LRESULT(1)
        }
        WM_SETCURSOR if state(hwnd).is_some_and(|s| s.toolbar) => {
            SetCursor(LoadCursorW(None, IDC_ARROW).ok());
            LRESULT(1)
        }
        WM_DRAWITEM if state(hwnd).is_some_and(|s| s.toolbar) => {
            if lp.0 != 0 {
                draw_toolbar_button(hwnd, &*(lp.0 as *const DRAWITEMSTRUCT));
            }
            LRESULT(1)
        }
        WM_CTLCOLOREDIT if state(hwnd).is_some_and(|s| s.toolbar) => {
            let dc = HDC(wp.0 as *mut c_void);
            SetTextColor(dc, COLORREF(0x202020));
            SetBkColor(dc, COLORREF(0xffffff));
            LRESULT(GetStockObject(WHITE_BRUSH).0 as isize)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rc).ok() };
            let toolbar = state(hwnd).is_some_and(|s| s.toolbar);
            let brush =
                unsafe { CreateSolidBrush(if toolbar { COLORREF(0xffffff) } else { MASK }) };
            unsafe {
                FillRect(dc, &rc, brush);
                let _ = DeleteObject(brush.into());
            };
            if state(hwnd).is_some_and(|s| s.result_window && s.translated.is_some()) {
                if let Some(image) = state(hwnd).and_then(|s| displayed_image(s)) {
                    let dib = image.dib().unwrap_or_default();
                    let info = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: image.width as i32,
                            biHeight: -(image.height as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let margin = 16;
                    let area_w = (rc.right - 2 * margin).max(1);
                    let area_h = (rc.bottom - 110).clamp(1, 290);
                    let scale = (area_w as f64 / image.width as f64)
                        .min(area_h as f64 / image.height as f64);
                    let dw = (image.width as f64 * scale) as i32;
                    let dh = (image.height as f64 * scale) as i32;
                    StretchDIBits(
                        dc,
                        margin + (area_w - dw) / 2,
                        margin + (area_h - dh) / 2,
                        dw,
                        dh,
                        0,
                        0,
                        image.width as i32,
                        image.height as i32,
                        dib.get(40..).map(|p| p.as_ptr().cast()),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
            }
            if toolbar && state(hwnd).is_some_and(|s| s.longshot.is_none()) {
                if let Some((font, hint_text)) =
                    state(hwnd).map(|s| (s.body_font, s.toolbar_hint.clone()))
                {
                    let layout = current_toolbar_layout(
                        hwnd,
                        windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd),
                    );
                    let saved = SaveDC(dc);
                    SelectObject(dc, font.into());
                    SetTextColor(dc, COLORREF(0x202020));
                    SetBkMode(dc, TRANSPARENT);
                    let mut text: Vec<u16> = hint_text.encode_utf16().collect();
                    let mut hint = layout.hint;
                    DrawTextW(
                        dc,
                        &mut text,
                        &mut hint,
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    let _ = RestoreDC(dc, saved);
                }
            }
            if state(hwnd).is_some_and(|s| s.adjust.is_some()) {
                unsafe { draw_adjust(hwnd, dc, rc) };
            }
            let selection = unsafe { state(hwnd) }.and_then(|s| {
                (!s.toolbar && !s.result_window).then_some((
                    s.start,
                    s.current,
                    s.origin,
                    s.desktop.clone(),
                    s.magnifier,
                    s.body_font,
                ))
            });
            if let Some((Some(a), current, origin, desktop, magnifier, font)) = selection {
                let r = normalized(a, current);
                let cursor = POINT {
                    x: origin.x + current.x,
                    y: origin.y + current.y,
                };
                let dpi = dpi_for_point(cursor);
                unsafe {
                    draw_frame(dc, r, dpi);
                    if let Some(desktop) = desktop.as_deref() {
                        draw_magnifier(dc, font, origin, current, r, desktop, magnifier);
                    }
                    draw_size_badge(dc, font, r, rc, dpi);
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe { request_close(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if let Some(mut ls) = unsafe { state(hwnd) }.and_then(|s| s.longshot.take()) {
                unsafe { destroy_longshot_overlay(&mut ls.overlay) };
            }
            let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut State;
            if !p.is_null() {
                unsafe {
                    drop(Box::from_raw(p));
                    PostQuitMessage(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe fn request_close(hwnd: HWND) {
    let action = if let Some(s) = unsafe { state(hwnd) } {
        s.cancel.store(true, Ordering::Release);
        if s.busy {
            s.closing = true;
            Some(s.status)
        } else {
            None
        }
    } else {
        return;
    };
    if let Some(status) = action {
        // Keep pumping messages until DONE, but hide the window while cancellation finishes.
        unsafe {
            set_text(status, "正在取消…");
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        unsafe { DestroyWindow(hwnd).ok() };
    }
}

/// Shows the selector and runs its modal message loop. Pixels stay in memory
/// unless the user explicitly confirms the Save Image dialog.
pub fn run(task: &str, dll_dir: PathBuf) -> Result<(), String> {
    if !matches!(
        task,
        "unified" | "clipboard" | "ocr" | "translate" | "table"
    ) {
        return Err("未知截图任务".into());
    }
    let Some(_session) = SessionGuard::acquire()? else {
        return Ok(());
    };
    unsafe {
        // Keep virtual-screen metrics and mouse coordinates in physical pixels on mixed-DPI monitors.
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        let mut class_atom = RegisterClassW(&wc);
        if class_atom == 0 {
            use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS};
            if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册截图窗口".into());
            }
            // The class is process-global and may have been registered by an earlier run.
            // Its atom is recovered from the newly created window below.
            class_atom = 0;
        }
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        // Freeze the desktop before the translucent overlay exists; this one
        // buffer feeds both the magnifier and the final crop.
        let desktop = if task == "clipboard" {
            None
        } else {
            snapshot_desktop(POINT { x, y }, w, h)
        };
        let st = Box::new(State {
            task: task.into(),
            dll_dir,
            image: None,
            toolbar: false,
            selection: RECT::default(),
            question: HWND::default(),
            toolbar_hint: "文字问答使用 OCR 文本，视觉问答分析原图。框选时滚轮调整放大镜；也可拖入一张本机图片；Esc 取消"
                .into(),
            controls: Vec::new(),
            origin: POINT { x, y },
            start: None,
            current: POINT::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            edit: HWND::default(),
            body_font: HFONT::default(),
            status: HWND::default(),
            button: HWND::default(),
            busy: false,
            result_window: false,
            closing: false,
            receiver: None,
            original: None,
            translated: None,
            show_translated: false,
            pinned: true,
            desktop,
            magnifier: 160,
            result_text: String::new(),
            formatted: true,
            result_ready: false,
            longshot: None,
            adjust: None,
            from_screen: false,
            // Anything not produced by `finish_selection` (clipboard, drop)
            // starts as imported and can never autosave.
            image_origin: ImageOrigin::Imported,
        });
        let ptr = Box::into_raw(st);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            CLASS,
            windows::core::w!("选择截图区域"),
            WS_POPUP
                | if task == "clipboard" {
                    WINDOW_STYLE(0)
                } else {
                    WS_VISIBLE
                },
            x,
            y,
            w,
            h,
            None,
            None,
            Some(module.into()),
            Some(ptr.cast()),
        )
        .map_err(|e| {
            drop(Box::from_raw(ptr));
            e.to_string()
        })?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        DragAcceptFiles(hwnd, true);
        update_selection_font(hwnd, windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd));
        if class_atom == 0 {
            class_atom = GetClassLongPtrW(hwnd, GCW_ATOM) as u16;
        }
        if task == "clipboard" {
            let image = match image_from_clipboard(hwnd) {
                Ok(image) => image,
                Err(error) => {
                    DestroyWindow(hwnd).ok();
                    return Err(error);
                }
            };
            let rect = RECT {
                left: x,
                top: y,
                right: x + image.width as i32,
                bottom: y + image.height as i32,
            };
            show_toolbar_or_job(hwnd, image, rect);
        } else {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 45, LWA_ALPHA)
                .map_err(|e| e.to_string())?;
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                if !root.is_invalid() && GetClassLongPtrW(root, GCW_ATOM) == class_atom as usize {
                    if state(root).is_some_and(|s| s.adjust.is_some()) {
                        cancel_adjust(root);
                    } else if state(root).is_some_and(|s| s.longshot.is_some()) {
                        cancel_longshot(root);
                    } else {
                        request_close(root);
                    }
                    continue;
                }
            }
            // Other thread windows (including IME helpers) own their own GWLP_USERDATA.
            if GetAncestor(msg.hwnd, GA_ROOT) == hwnd
                && state(hwnd).is_some_and(|s| s.toolbar)
                && IsDialogMessageW(hwnd, &msg).as_bool()
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_has_contrast_and_a_clear_interior() {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bitmap = CreateBitmap(64, 64, 1, 32, None);
            let old = SelectObject(dc, bitmap.into());
            let rect = RECT {
                left: 0,
                top: 0,
                right: 64,
                bottom: 64,
            };
            let bg = CreateSolidBrush(MASK);
            for scale in [1, 2] {
                FillRect(dc, &rect, bg);
                draw_frame(dc, rect, 96 * scale);
                assert_eq!(GetPixel(dc, 0, 32), COLORREF(0));
                assert_eq!(GetPixel(dc, scale as i32, 32), COLORREF(0xff8800));
                assert_eq!(GetPixel(dc, 4 * scale as i32, 32), COLORREF(0xffffff));
                assert_eq!(GetPixel(dc, 32, 32), MASK);
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bg.into());
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
        }
    }

    #[test]
    fn toolbar_wraps_scales_and_stays_on_negative_coordinate_monitors() {
        for dpi in [96, 120, 144, 192] {
            for work in [
                RECT {
                    left: -1920,
                    top: -200,
                    right: 0,
                    bottom: 880,
                },
                RECT {
                    left: 200,
                    top: 100,
                    right: 840,
                    bottom: 580,
                },
                RECT {
                    left: -320,
                    top: -240,
                    right: 0,
                    bottom: 0,
                },
            ] {
                for selection in [
                    RECT {
                        left: work.left,
                        top: work.top,
                        right: work.left + 50,
                        bottom: work.top + 50,
                    },
                    RECT {
                        left: work.right - 40,
                        top: work.bottom - 30,
                        right: work.right,
                        bottom: work.bottom,
                    },
                ] {
                    let layout = toolbar_layout(selection, work, dpi);
                    assert!(layout.rect.left >= work.left && layout.rect.right <= work.right);
                    assert!(layout.rect.top >= work.top && layout.rect.bottom <= work.bottom);
                    assert_eq!(layout.buttons.len(), ACTIONS.len());
                    let width = layout.rect.right - layout.rect.left;
                    let height = layout.rect.bottom - layout.rect.top;
                    for (_, r) in &layout.buttons {
                        assert!(
                            r.left >= 0 && r.right <= width && r.top >= 0 && r.bottom <= height
                        );
                    }
                    assert!(layout.question.bottom <= height && layout.hint.bottom <= height);
                    for (i, (_, a)) in layout.buttons.iter().enumerate() {
                        for (_, b) in &layout.buttons[i + 1..] {
                            assert!(
                                a.right <= b.left
                                    || b.right <= a.left
                                    || a.bottom <= b.top
                                    || b.bottom <= a.top
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn synthetic_snapshot_encodes_the_same_pixels_for_copy_and_save() {
        let image = Arc::new(Image {
            width: 2,
            height: 2,
            rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 34, 56],
        });
        let shared = image.clone();
        assert!(Arc::ptr_eq(&image, &shared));
        let dib = shared.dib().unwrap();
        let bmp = image.bmp().unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(
            u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize,
            bmp.len()
        );
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert_eq!(&bmp[14..], dib);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), -2);
        assert_eq!(
            &dib[40..],
            &[0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 56, 34, 12, 255]
        );
        assert_eq!(image.rgb, [255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 34, 56]);
        // Encoding tests intentionally never open a clipboard, file dialog or desktop DC.
        for (width, height, rgb) in [
            (0, 2, vec![]),
            (2, 2, vec![0; 11]),
            (u32::MAX, u32::MAX, vec![]),
        ] {
            let bad = Image { width, height, rgb };
            assert!(bad.dib().is_err());
            assert!(bad.bmp().is_err());
        }
    }

    #[test]
    fn synthetic_png_and_bmp_exports_follow_explicit_extension() {
        let image = Image {
            width: 2,
            height: 2,
            rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 34, 56],
        };
        let original = image.rgb.clone();
        let png = image.encode_for_path(Path::new("合成截图.PNG")).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(png, crate::screen_png::encode_rgb(2, 2, &original).unwrap());
        assert_eq!(
            image.encode_for_path(Path::new("合成截图.BmP")).unwrap(),
            image.bmp().unwrap()
        );
        for path in ["无扩展名", "图片.jpg", "图片.png.exe", "图片.png."] {
            assert!(image.encode_for_path(Path::new(path)).is_err());
        }
        assert_eq!(
            image.rgb, original,
            "export must not alter the shared snapshot"
        );
        let invalid = Image {
            width: 2,
            height: 2,
            rgb: vec![0; 11],
        };
        assert!(invalid.encode_for_path(Path::new("合成截图.png")).is_err());
        // Only memory encoding; no dialog, filesystem or clipboard interaction.
    }

    #[test]
    fn screenshot_body_scales_at_twelve_points() {
        assert_eq!([96, 120, 144, 192].map(body_height), [-16, -20, -24, -32]);
    }

    #[test]
    fn normalize_all_directions() {
        assert_eq!(
            normalized(POINT { x: 9, y: -2 }, POINT { x: -3, y: 8 }),
            RECT {
                left: -3,
                top: -2,
                right: 9,
                bottom: 8
            }
        );
    }
    #[test]
    fn signed_mouse_coordinates() {
        assert_eq!(
            client_point(LPARAM(0xfffe_fffd_u32 as isize)),
            POINT { x: -3, y: -2 }
        );
    }

    #[test]
    fn magnifier_samples_nearest_physical_pixels() {
        let image = Image {
            width: 2,
            height: 2,
            rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30],
        };
        let pixels = magnifier_pixels(&image, RECT { left: 0, top: 0, right: 2, bottom: 2 }, 4, 4, 2);
        assert_eq!(pixels.len(), 64);
        assert_eq!(&pixels[0..4], &[0u8, 0, 255, 255]);
        assert_eq!(&pixels[8..12], &[0u8, 255, 0, 255]);
        assert_eq!(&pixels[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4], &[30u8, 20, 10, 255]);
        // Rejecting an out-of-bounds source yields an opaque black buffer, not a panic.
        assert!(magnifier_pixels(&image, RECT { left: -1, top: 0, right: 1, bottom: 2 }, 4, 4, 2)
            .iter()
            .all(|byte| *byte == 0));
    }

    #[test]
    fn magnifier_flips_at_edges_and_keeps_adjustable_viewport_inside_work() {
        let work = RECT { left: -1920, top: -200, right: 0, bottom: 880 };
        let snapshot = work;
        let selection = RECT { left: -700, top: 100, right: -300, bottom: 300 };
        let cursor = POINT { x: -310, y: 290 };
        for dpi in [96, 144, 192] {
            let layout = magnifier_layout(cursor, selection, work, snapshot, 160, dpi);
            assert!(layout.rect.left >= work.left && layout.rect.right <= work.right);
            assert!(layout.rect.top >= work.top && layout.rect.bottom <= work.bottom);
            assert!(layout.view.left >= layout.rect.left && layout.view.right <= layout.rect.right);
            assert!(layout.label.top >= layout.view.bottom && layout.label.bottom <= layout.rect.bottom);
            assert!(layout.source.left >= 0 && layout.source.right <= 1920);
            assert!(layout.source.top >= 0 && layout.source.bottom <= 1080);
            assert_eq!(layout.zoom, 4);
            // It is beside the selection rather than over the chosen pixels.
            assert!(layout.rect.left >= selection.right || layout.rect.right <= selection.left);
        }
        let small = magnifier_layout(cursor, selection, work, snapshot, MAGNIFIER_MIN, 96);
        let large = magnifier_layout(cursor, selection, work, snapshot, MAGNIFIER_MAX, 96);
        assert!(
            large.view.right - large.view.left > small.view.right - small.view.left,
            "the viewport, not the magnification, is what changes"
        );
        assert_eq!(large.zoom, small.zoom);
    }

    #[test]
    fn selection_badge_reports_physical_size_and_stays_visible() {
        assert_eq!(selection_size_text(1234, 567), "1234 × 567 px");
        let bounds = RECT { left: 0, top: 0, right: 800, bottom: 600 };
        let text = SIZE { cx: 70, cy: 16 };
        let inside = RECT { left: 100, top: 100, right: 300, bottom: 200 };
        let badge = size_badge_rect(inside, text, 6, bounds);
        assert!(badge.left >= inside.left && badge.right <= inside.right);
        assert!(badge.top >= inside.top && badge.bottom <= inside.bottom);
        let tiny = RECT { left: 780, top: 580, right: 790, bottom: 590 };
        let badge = size_badge_rect(tiny, text, 6, bounds);
        assert!(badge.left >= 0 && badge.right <= 800);
        assert!(badge.top >= 0 && badge.bottom <= 600);
    }

    #[test]
    fn snapshot_crop_reads_physical_origin_without_resampling() {
        let snapshot = Image {
            width: 4,
            height: 3,
            rgb: (0u8..36).collect(),
        };
        let origin = POINT { x: -6, y: -5 };
        let rect = RECT { left: -5, top: -4, right: -3, bottom: -2 };
        let (width, height, rgb) = crop_from_snapshot(&snapshot, origin, rect).unwrap();
        assert_eq!((width, height), (2, 2));
        assert_eq!(rgb, vec![15, 16, 17, 18, 19, 20, 27, 28, 29, 30, 31, 32]);
        assert!(crop_from_snapshot(
            &snapshot,
            origin,
            RECT { left: -7, top: -4, right: -5, bottom: -2 }
        )
        .is_none());
        assert!(crop_from_snapshot(
            &snapshot,
            origin,
            RECT { left: -2, top: -2, right: -1, bottom: -1 }
        )
        .is_none());
    }

    #[test]
    fn pin_initial_geometry_fits_negative_coordinate_monitor() {
        let work = RECT { left: -1920, top: -200, right: 0, bottom: 880 };
        let scale = pin_initial_scale(4000, 3000, work);
        let (width, height) = pin_size(4000, 3000, scale);
        assert!(width <= 1920 && height <= 1080);
        let at = pin_position(
            RECT { left: -1900, top: 700, right: -500, bottom: 1000 },
            width,
            height,
            work,
        );
        assert!(at.x >= -1920 && at.x + width <= 0);
        assert!(at.y >= -200 && at.y + height <= 880);
        assert_eq!(pin_initial_scale(300, 200, work), 1.0);
    }

    #[test]
    fn pin_zoom_keeps_the_pointer_anchor_and_clamps() {
        let window = RECT { left: -500, top: 300, right: -300, bottom: 400 };
        let anchor = POINT { x: -450, y: 350 };
        let (scale, rect) = pin_zoom(200, 100, 1.0, 1.1, anchor, window).unwrap();
        assert!((scale - 1.1).abs() < 1e-9);
        assert_eq!(
            (rect.right - rect.left, rect.bottom - rect.top),
            (220, 110)
        );
        let rel_x = f64::from(anchor.x - rect.left) / f64::from(rect.right - rect.left);
        let rel_y = f64::from(anchor.y - rect.top) / f64::from(rect.bottom - rect.top);
        assert!((rel_x - 0.25).abs() < 0.01);
        assert!((rel_y - 0.5).abs() < 0.01);
        assert!(rect.left < 0);
        let (clamped, _) = pin_zoom(200, 100, 3.9, 10.0, anchor, window).unwrap();
        assert!(clamped <= pin_scale_limit(200, 100));
    }

    #[test]
    fn pin_toolbar_hit_targets_stay_inside_and_scale() {
        for dpi in [96, 144, 192] {
            for (width, height) in [(620, 400), (64, 40), (160, 120)] {
                let buttons = pin_toolbar(width, height, dpi);
                for (_, rect) in buttons {
                    assert!(rect.left >= 0 && rect.right <= width);
                    assert!(rect.top >= 0 && rect.bottom <= height);
                }
                for (button, rect) in buttons {
                    let center = POINT {
                        x: (rect.left + rect.right) / 2,
                        y: (rect.top + rect.bottom) / 2,
                    };
                    assert_eq!(pin_hit(center, width, height, dpi), Some(button));
                }
            }
        }
        assert_eq!(pin_hit(POINT { x: 0, y: 0 }, 620, 400, 96), None);
    }

    #[test]
    fn pin_dib_scanlines_are_dword_aligned_without_reordering() {
        let image = Image {
            width: 3,
            height: 2,
            rgb: (0u8..18).collect(),
        };
        let dib = pin_dib(&image);
        assert_eq!(dib.info.bmiHeader.biWidth, 3);
        assert_eq!(dib.info.bmiHeader.biHeight, -2);
        assert_eq!(dib.info.bmiHeader.biBitCount, 24);
        assert_eq!(dib.data.len(), 24);
        assert_eq!(&dib.data[0..3], &[2u8, 1, 0]);
        assert_eq!(&dib.data[3..6], &[5u8, 4, 3]);
        assert_eq!(&dib.data[6..9], &[8u8, 7, 6]);
        assert_eq!(&dib.data[12..15], &[11u8, 10, 9]);
    }

    #[test]
    fn pinned_window_is_created_without_activation_messages() {
        unsafe {
            register_pin_class().expect("pin class");
            let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                PIN_CLASS,
                windows::core::w!("钉图合成测试"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(module.into()),
                None,
            )
            .expect("synthetic pin window");
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None).0,
                MA_NOACTIVATE as isize
            );
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as isize;
            assert_ne!(style & WS_EX_NOACTIVATE.0 as isize, 0);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn annotation_keeps_a_real_selection_and_rebuilds_drop_placeholders() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: -960,
            bottom: 1040,
        };
        let selection = RECT {
            left: -1700,
            top: 120,
            right: -1500,
            bottom: 320,
        };
        assert_eq!(
            annotation_selection_in(selection, 200, 200, work),
            selection
        );

        // A 2×2 drop placeholder expands to the image, centred on the cursor
        // and clamped into the negative-coordinate work area.
        let placeholder = RECT {
            left: -1500,
            top: 500,
            right: -1498,
            bottom: 502,
        };
        let image = annotation_selection_in(placeholder, 800, 600, work);
        assert_eq!((image.right - image.left, image.bottom - image.top), (800, 600));
        assert_eq!((image.left + image.right) / 2, placeholder.left + 1);
        assert_eq!((image.top + image.bottom) / 2, placeholder.top + 1);
        assert!(image.left >= work.left && image.right <= work.right);
        assert!(image.top >= work.top && image.bottom <= work.bottom);
    }

    #[test]
    fn adjust_drag_moves_resizes_and_clamps_inside_frozen_bounds() {
        // A negative-origin monitor: nothing may leave the frozen snapshot.
        let bounds = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        let rect = RECT {
            left: -1000,
            top: 100,
            right: -600,
            bottom: 400,
        };
        assert_eq!(
            adjust_drag(rect, AdjustGrip::Move, POINT { x: -5, y: 7 }, bounds, 2),
            RECT {
                left: -1005,
                top: 107,
                right: -605,
                bottom: 407
            }
        );
        let moved = adjust_drag(rect, AdjustGrip::Move, POINT { x: -9000, y: -9000 }, bounds, 2);
        assert_eq!((moved.left, moved.top), (bounds.left, bounds.top));
        assert_eq!((moved.right - moved.left, moved.bottom - moved.top), (400, 300));
        let nw = adjust_drag(rect, AdjustGrip::NorthWest, POINT { x: -9000, y: -9000 }, bounds, 2);
        assert_eq!((nw.left, nw.top), (bounds.left, bounds.top));
        assert_eq!((nw.right, nw.bottom), (rect.right, rect.bottom));
        let se = adjust_drag(rect, AdjustGrip::SouthEast, POINT { x: 9000, y: 9000 }, bounds, 2);
        assert_eq!((se.right, se.bottom), (bounds.right, bounds.bottom));
        // Dragging a grip past the opposite edge stops at the 2 px capture minimum.
        let tiny = adjust_drag(rect, AdjustGrip::SouthEast, POINT { x: -9000, y: -9000 }, bounds, 2);
        assert_eq!((tiny.right - tiny.left, tiny.bottom - tiny.top), (2, 2));
        assert!(tiny.left >= bounds.left && tiny.top >= bounds.top);
        // Edges only move the edge that was grabbed.
        let west = adjust_drag(rect, AdjustGrip::West, POINT { x: 50, y: 50 }, bounds, 2);
        assert_eq!((west.left, west.top, west.right, west.bottom), (-950, 100, -600, 400));
        let north = adjust_drag(rect, AdjustGrip::North, POINT { x: 50, y: 50 }, bounds, 2);
        assert_eq!((north.left, north.top, north.right, north.bottom), (-1000, 150, -600, 400));
    }

    #[test]
    fn adjust_grips_scale_with_dpi_and_cover_every_pointer_position() {
        for dpi in [96, 120, 144, 192] {
            let rect = RECT {
                left: -700,
                top: 120,
                right: -300,
                bottom: 320,
            };
            let cases = [
                (POINT { x: -700, y: 120 }, AdjustGrip::NorthWest),
                (POINT { x: -300, y: 120 }, AdjustGrip::NorthEast),
                (POINT { x: -700, y: 320 }, AdjustGrip::SouthWest),
                (POINT { x: -300, y: 320 }, AdjustGrip::SouthEast),
                (POINT { x: -500, y: 120 }, AdjustGrip::North),
                (POINT { x: -500, y: 320 }, AdjustGrip::South),
                (POINT { x: -700, y: 220 }, AdjustGrip::West),
                (POINT { x: -300, y: 220 }, AdjustGrip::East),
                (POINT { x: -500, y: 220 }, AdjustGrip::Move),
            ];
            for (point, grip) in cases {
                assert_eq!(adjust_grip_at(rect, point, dpi), Some(grip), "dpi {dpi}");
            }
            // Just outside the handle band is never a grip.
            assert_eq!(adjust_grip_at(rect, POINT { x: -900, y: 220 }, dpi), None);
            assert_eq!(adjust_grip_at(rect, POINT { x: -500, y: 400 }, dpi), None);
        }
        // A rectangle smaller than two handles still resolves to a corner.
        let tiny = RECT {
            left: 0,
            top: 0,
            right: 3,
            bottom: 3,
        };
        assert_eq!(
            adjust_grip_at(tiny, POINT { x: 0, y: 0 }, 192),
            Some(AdjustGrip::NorthWest)
        );
        assert_eq!(
            adjust_grip_at(tiny, POINT { x: 2, y: 2 }, 192),
            Some(AdjustGrip::SouthEast)
        );
    }

    #[test]
    fn adjust_bar_sits_beside_the_selection_and_never_leaves_the_client() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let rect = RECT {
            left: 100,
            top: 100,
            right: 700,
            bottom: 500,
        };
        for dpi in [96, 144, 192] {
            let bar = adjust_bar_layout(rect, bounds, dpi);
            assert!(bar.confirm.top >= rect.bottom, "prefers below the selection");
            assert!(bar.confirm.left >= 0 && bar.cancel.right <= bounds.right);
            assert!(bar.hint.top >= 0 && bar.hint.bottom <= bar.confirm.top);
            assert!(bar.confirm.right <= bar.cancel.left);
        }
        // Near the bottom edge the block flips above and is clamped horizontally.
        let bottom = RECT {
            left: 1900,
            top: 900,
            right: 1920,
            bottom: 1070,
        };
        let bar = adjust_bar_layout(bottom, bounds, 144);
        assert!(bar.confirm.bottom <= bottom.top);
        assert!(bar.confirm.left >= bounds.left);
        assert!(bar.cancel.right <= bounds.right);
        assert!(bar.confirm.top >= bounds.top);
    }

    #[test]
    fn frozen_readjust_uses_the_snapshot_and_refuses_modified_images() {
        let snapshot = Image {
            width: 4,
            height: 3,
            rgb: (0u8..36).collect(),
        };
        let origin = POINT { x: -6, y: -5 };
        let bounds = snapshot_bounds(origin, 4, 3);
        assert_eq!(
            bounds,
            RECT {
                left: -6,
                top: -5,
                right: -2,
                bottom: -2
            }
        );
        // Anything dragged outside is clamped before cropping.
        let clamped = clamp_rect(
            RECT {
                left: -20,
                top: -20,
                right: 20,
                bottom: 20,
            },
            bounds,
            2,
        );
        assert_eq!(clamped, bounds);
        let (width, height, rgb) = crop_from_snapshot(&snapshot, origin, clamped).unwrap();
        assert_eq!((width, height), (4, 3));
        assert_eq!(rgb, snapshot.rgb, "the frozen pixels are reused unchanged");

        let selection = RECT {
            left: -5,
            top: -4,
            right: -3,
            bottom: -2,
        };
        assert!(adjust_allowed(true, true, (2, 2), selection));
        assert_eq!(
            crop_from_snapshot(&snapshot, origin, selection).unwrap().0,
            2
        );
        // An annotated, imported or stitched image is never re-cropped over.
        assert!(!adjust_allowed(false, true, (2, 2), selection));
        assert!(!adjust_allowed(true, false, (2, 2), selection));
        assert!(!adjust_allowed(true, true, (3, 2), selection));
        assert!(!adjust_allowed(
            true,
            true,
            (2, 2),
            RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 40
            }
        ));
    }

    #[test]
    fn pin_ctrl_wheel_nudges_opacity_while_plain_wheel_keeps_zooming() {
        assert_eq!(pin_opacity(255, -1000), PIN_MIN_ALPHA);
        assert_eq!(pin_opacity(PIN_MIN_ALPHA, -1), PIN_MIN_ALPHA);
        assert_eq!(pin_opacity(128, 1000), 255);
        assert_eq!(pin_opacity(255, -12), 243);
        assert!(PIN_MIN_ALPHA >= 32, "the floor must stay visible");

        assert_eq!(pin_opacity_text(255), "不透明度 100%（Ctrl+滚轮）");
        assert_eq!(pin_opacity_text(PIN_MIN_ALPHA), "不透明度 25%（Ctrl+滚轮）");

        match pin_wheel_action(0, 120, 200) {
            Some(PinWheel::Zoom(factor)) => assert!((factor - 1.1).abs() < 1e-12),
            other => panic!("plain wheel must zoom, got {other:?}"),
        }
        match pin_wheel_action(0, -120, 200) {
            Some(PinWheel::Zoom(factor)) => assert!((factor - 1.1f64.powf(-1.0)).abs() < 1e-12),
            other => panic!("plain wheel must zoom, got {other:?}"),
        }
        assert_eq!(
            pin_wheel_action(MK_CONTROL_KEY, 120, 200),
            Some(PinWheel::Opacity(212))
        );
        assert_eq!(
            pin_wheel_action(MK_CONTROL_KEY, -120, 200),
            Some(PinWheel::Opacity(188))
        );
        assert_eq!(pin_wheel_action(MK_CONTROL_KEY, 0, 200), None);
        for delta in [-2400, 2400] {
            let value = match pin_wheel_action(MK_CONTROL_KEY, delta, 255).unwrap() {
                PinWheel::Opacity(value) => value,
                other => panic!("ctrl wheel must change opacity, got {other:?}"),
            };
            assert!((PIN_MIN_ALPHA..=255).contains(&value));
        }

        let shown = Instant::now();
        assert!(pin_notice_active(shown, shown));
        assert!(pin_notice_active(shown, shown + Duration::from_millis(500)));
        assert!(!pin_notice_active(shown, shown + PIN_NOTICE));
    }

    fn autosave_test_dir(name: &str) -> PathBuf {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("wubi-ai-autosave-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn autosave_names_are_stamped_and_numbered_without_overwriting() {
        let time = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 17,
            wHour: 17,
            wMinute: 33,
            wSecond: 4,
            ..Default::default()
        };
        assert_eq!(autosave_stamp(&time), "20261217_173304");
        assert_eq!(
            autosave_file_name("20261217_173304", 1),
            "牧龙截图_20261217_173304.png"
        );
        assert_eq!(
            autosave_file_name("20261217_173304", 2),
            "牧龙截图_20261217_173304_2.png"
        );
    }

    #[test]
    fn autosave_is_opt_in_and_never_accepts_imported_pixels() {
        let configured = Some(PathBuf::from(r"D:\shots"));
        assert_eq!(
            autosave_target(ImageOrigin::Imported, configured.clone()),
            None,
            "a dropped or clipboard image must never be written"
        );
        assert_eq!(
            autosave_target(ImageOrigin::Screen, None),
            None,
            "the setting defaults to off"
        );
        assert_eq!(
            autosave_target(ImageOrigin::Screen, configured.clone()),
            configured
        );
        // Provenance outlives `from_screen`: annotation/stitching clears the
        // latter but must still be eligible after an explicit copy.
        assert_ne!(ImageOrigin::Screen, ImageOrigin::Imported);
    }

    #[test]
    fn autosave_writes_the_final_png_and_never_replaces_an_existing_file() {
        let dir = autosave_test_dir("write");
        let image = Image {
            width: 2,
            height: 1,
            rgb: vec![255, 0, 0, 0, 255, 0],
        };
        assert!(validate_autosave_dir(&dir).is_ok());
        let expected = crate::screen_png::encode_rgb(2, 1, &image.rgb).unwrap();
        let first = autosave_png(&image, &dir).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), expected);
        assert!(first
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".png"));

        let sentinel = dir.join("牧龙截图_20200101_010101.png");
        std::fs::write(&sentinel, b"sentinel").unwrap();
        let second = write_autosave_png(&dir, "20200101_010101", b"new").unwrap();
        assert_eq!(
            second.file_name().unwrap().to_string_lossy(),
            "牧龙截图_20200101_010101_2.png"
        );
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"sentinel");
        assert_eq!(std::fs::read(&second).unwrap(), b"new");
        let third = write_autosave_png(&dir, "20200101_010101", b"third").unwrap();
        assert_eq!(
            third.file_name().unwrap().to_string_lossy(),
            "牧龙截图_20200101_010101_3.png"
        );

        let again = autosave_png(&image, &dir).unwrap();
        assert_ne!(again, first, "a second copy must use a fresh file");
        assert_eq!(std::fs::read(&again).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autosave_directory_must_exist_locally_and_be_a_folder() {
        let dir = autosave_test_dir("validation");
        assert!(validate_autosave_dir(&dir).is_ok());
        for network in [r"\\server\share", r"//server/share", r"\\?\UNC\server\share"] {
            let error = validate_autosave_dir(Path::new(network)).unwrap_err();
            assert!(error.contains("网络"), "{network}: {error}");
        }
        let missing = dir.join("missing");
        assert!(validate_autosave_dir(&missing).is_err());
        let file = dir.join("not-a-folder.png");
        std::fs::write(&file, b"x").unwrap();
        assert!(validate_autosave_dir(&file).is_err());
        assert!(validate_autosave_dir(Path::new("")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
