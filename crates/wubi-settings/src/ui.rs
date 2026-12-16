//! Thin GDI helpers for the Fluent-inspired settings chrome.
//!
//! Native controls stay native: only window backgrounds, cards, navigation
//! rows and push buttons are painted here. That keeps the tab order, access
//! keys, wheel protection and IME behaviour of the original windows intact.

use crate::theme::{Metrics, Palette, Rgb, DARK as DARK_PALETTE, LIGHT};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FillRect, GetDC,
    GetDeviceCaps, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN,
    LOGPIXELSY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetClientRect, GetWindowTextLengthW, GetWindowTextW, DI_NORMAL, HICON,
};

thread_local! {
    static DARK_MODE: Cell<bool> = const { Cell::new(false) };
    static BRUSHES: RefCell<Vec<(u32, HBRUSH)>> = const { RefCell::new(Vec::new()) };
    static PENS: RefCell<Vec<(u32, i32, HPEN)>> = const { RefCell::new(Vec::new()) };
    static FONTS: RefCell<Option<(i32, Fonts)>> = const { RefCell::new(None) };
}

/// The palette currently used by every settings window on this thread.
pub fn palette() -> &'static Palette {
    if DARK_MODE.with(Cell::get) {
        &DARK_PALETTE
    } else {
        &LIGHT
    }
}

pub fn is_dark() -> bool {
    DARK_MODE.with(Cell::get)
}

pub fn set_dark(dark: bool) {
    DARK_MODE.with(|slot| slot.set(dark));
}

/// Reads Windows' app appearance. Anything other than an explicit "light"
/// value is treated as dark, matching the Settings app's presentation.
pub fn system_is_dark() -> bool {
    let mut value = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            &HSTRING::from("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

pub fn metrics(hwnd: HWND) -> Metrics {
    let dpi = unsafe {
        let dc = GetDC(Some(hwnd));
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY);
        ReleaseDC(Some(hwnd), dc);
        dpi.max(96) as u32
    };
    Metrics::from_dpi(dpi)
}

pub fn solid_brush(color: Rgb) -> HBRUSH {
    let key = color.colorref();
    BRUSHES.with(|cache| {
        if let Some((_, brush)) = cache.borrow().iter().find(|(c, _)| *c == key) {
            return *brush;
        }
        let brush = unsafe { CreateSolidBrush(COLORREF(key)) };
        cache.borrow_mut().push((key, brush));
        brush
    })
}

fn pen(color: Rgb, width: i32) -> HPEN {
    let key = color.colorref();
    PENS.with(|cache| {
        if let Some((_, _, cached)) = cache
            .borrow()
            .iter()
            .find(|(c, w, _)| *c == key && *w == width)
        {
            return *cached;
        }
        let pen = unsafe { CreatePen(PS_SOLID, width, COLORREF(color.colorref())) };
        cache.borrow_mut().push((key, width, pen));
        pen
    })
}

#[derive(Clone, Copy)]
pub struct Fonts {
    pub title: HFONT,
    pub section: HFONT,
    pub body: HFONT,
    pub body_bold: HFONT,
    pub small: HFONT,
}

impl Fonts {
    /// Builds (once per DPI) the small type scale used by both windows.
    pub fn for_scale(scale: f32) -> Self {
        let key = (scale * 100.0).round() as i32;
        FONTS.with(|cache| {
            if let Some((cached, fonts)) = *cache.borrow() {
                if cached == key {
                    return fonts;
                }
            }
            let font = |size: i32, weight: i32| unsafe {
                CreateFontW(
                    -(size as f32 * scale).round() as i32,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Microsoft YaHei UI"),
                )
            };
            let fonts = Self {
                title: font(22, FW_BOLD.0 as i32),
                section: font(15, FW_BOLD.0 as i32),
                body: font(14, FW_NORMAL.0 as i32),
                body_bold: font(14, FW_BOLD.0 as i32),
                small: font(12, FW_NORMAL.0 as i32),
            };
            *cache.borrow_mut() = Some((key, fonts));
            fonts
        })
    }
}

pub fn text(
    hdc: HDC,
    value: &str,
    mut rect: RECT,
    color: Rgb,
    font: HFONT,
    flags: DRAW_TEXT_FORMAT,
) -> RECT {
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    unsafe {
        SetTextColor(hdc, COLORREF(color.colorref()));
        SetBkMode(hdc, TRANSPARENT);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        DrawTextW(hdc, &mut wide, &mut rect, flags);
        SelectObject(hdc, old);
    }
    rect
}

/// One line of interface text, vertically centred in `rect`.
pub fn line(hdc: HDC, value: &str, rect: RECT, color: Rgb, font: HFONT) -> RECT {
    text(
        hdc,
        value,
        rect,
        color,
        font,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    )
}

pub fn fill(hdc: HDC, rect: RECT, color: Rgb) {
    unsafe {
        FillRect(hdc, &rect, solid_brush(color));
    }
}

/// Rounded card / pill. `radius` is already in physical pixels.
pub fn rounded(
    hdc: HDC,
    rect: RECT,
    radius: i32,
    fill_color: Rgb,
    border_color: Rgb,
    border_width: i32,
) {
    let brush = solid_brush(fill_color);
    let pen = pen(border_color, border_width.max(1));
    unsafe {
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = RoundRect(
            hdc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
    }
}

pub fn hairline(hdc: HDC, x: i32, top: i32, bottom: i32, color: Rgb) {
    fill(
        hdc,
        RECT {
            left: x,
            top,
            right: x + 1,
            bottom,
        },
        color,
    );
}

/// A double-buffered paint session, so scrolling and theme changes do not
/// flicker between the canvas and the cards.
pub struct Buffer {
    pub hdc: HDC,
    pub rect: RECT,
    pub paint: PAINTSTRUCT,
    window_dc: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    old: HGDIOBJ,
}

impl Buffer {
    pub fn begin(hwnd: HWND) -> Option<Self> {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if hdc.is_invalid() {
                return None;
            }
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let width = (rect.right - rect.left).max(1);
            let height = (rect.bottom - rect.top).max(1);
            let memory = CreateCompatibleDC(Some(hdc));
            let bitmap = CreateCompatibleBitmap(hdc, width, height);
            let old = SelectObject(memory, HGDIOBJ(bitmap.0));
            // Callers draw into the bitmap. Only finish writes to the window.
            Some(Self {
                hdc: memory,
                rect,
                paint,
                window_dc: hdc,
                bitmap,
                old,
            })
        }
    }

    pub fn finish(self, hwnd: HWND) {
        unsafe {
            let _ = BitBlt(
                self.window_dc,
                self.rect.left,
                self.rect.top,
                self.rect.right - self.rect.left,
                self.rect.bottom - self.rect.top,
                Some(self.hdc),
                0,
                0,
                SRCCOPY,
            );
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.hdc);
            let _ = EndPaint(hwnd, &self.paint);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Danger,
}

/// Paints an owner-draw push button with a rounded Fluent silhouette.
pub fn push_button(
    hdc: HDC,
    hwnd: HWND,
    text_value: &str,
    kind: ButtonKind,
    focused: bool,
    pressed: bool,
    disabled: bool,
    fonts: Fonts,
) {
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    let p = palette();
    fill(hdc, rect, p.surface);

    let body = RECT {
        left: rect.left + 1,
        top: rect.top + 1,
        right: rect.right - 1,
        bottom: rect.bottom - 1,
    };
    let (fill_color, border_color, text_color) = if disabled {
        (p.surface_alt, p.border, p.text_muted)
    } else {
        match kind {
            ButtonKind::Primary => (
                if pressed { p.accent_hover } else { p.accent },
                p.accent,
                Rgb::hex(0xFFFFFF),
            ),
            ButtonKind::Secondary => (
                if pressed {
                    p.accent_soft
                } else {
                    p.surface_alt
                },
                p.border_strong,
                p.text,
            ),
            ButtonKind::Danger => (p.danger_soft, p.danger, p.danger),
        }
    };
    rounded(hdc, body, 9, fill_color, border_color, 1);
    let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
    text(hdc, text_value, body, text_color, fonts.body_bold, flags);
    if focused && !disabled {
        let focus = RECT {
            left: body.left + 4,
            top: body.top + 4,
            right: body.right - 4,
            bottom: body.bottom - 4,
        };
        let _ = unsafe { DrawFocusRect(hdc, &focus) };
    }
}

/// Paints the brand plate at the top of the navigation rail.
pub fn brand(hdc: HDC, rect: RECT, icon: isize, title: &str, subtitle: &str, fonts: Fonts) {
    let p = palette();
    if icon != 0 {
        unsafe {
            let _ = DrawIconEx(
                hdc,
                rect.left + 20,
                rect.top + 20,
                HICON(icon as *mut c_void),
                32,
                32,
                0,
                None,
                DI_NORMAL,
            );
        }
    }
    line(
        hdc,
        title,
        RECT {
            left: rect.left + 62,
            top: rect.top + 16,
            right: rect.right - 12,
            bottom: rect.top + 44,
        },
        p.text,
        fonts.section,
    );
    line(
        hdc,
        subtitle,
        RECT {
            left: rect.left + 62,
            top: rect.top + 40,
            right: rect.right - 12,
            bottom: rect.top + 64,
        },
        p.text_muted,
        fonts.small,
    );
}

/// Draws a navigation row; active rows get the jade indicator and wash.
pub fn nav_item(
    hdc: HDC,
    hwnd: HWND,
    text_value: &str,
    active: bool,
    focused: bool,
    pressed: bool,
    fonts: Fonts,
) {
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    let p = palette();
    fill(hdc, rect, p.sidebar);
    let body = RECT {
        left: rect.left + 2,
        top: rect.top + 2,
        right: rect.right - 2,
        bottom: rect.bottom - 2,
    };
    if active {
        rounded(hdc, body, 8, p.accent_soft, p.accent_soft, 1);
        let indicator = RECT {
            left: body.left,
            top: body.top + 10,
            right: body.left + 3,
            bottom: body.bottom - 10,
        };
        rounded(hdc, indicator, 2, p.accent, p.accent, 1);
    } else if pressed {
        rounded(hdc, body, 8, p.surface_alt, p.surface_alt, 1);
    }
    let color = if active { p.accent_text } else { p.text };
    let font = if active { fonts.body_bold } else { fonts.body };
    line(
        hdc,
        text_value,
        RECT {
            left: body.left + 18,
            top: body.top,
            right: body.right - 8,
            bottom: body.bottom,
        },
        color,
        font,
    );
    if focused {
        let focus = RECT {
            left: body.left + 5,
            top: body.top + 5,
            right: body.right - 5,
            bottom: body.bottom - 5,
        };
        let _ = unsafe { DrawFocusRect(hdc, &focus) };
    }
}

/// Disables visual styles for a native check box in dark mode, so its glyph
/// and text use the parent's `WM_CTLCOLORBTN` colours instead of the light
/// theme's fixed palette. Passing `None` restores the system theme.
pub fn set_classic_theme(hwnd: HWND, classic: bool) {
    let theme = if classic { w!("") } else { PCWSTR::null() };
    unsafe {
        let _ = SetWindowTheme(hwnd, theme, theme);
    }
}

pub fn window_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut wide = vec![0u16; length + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut wide) }.max(0) as usize;
    String::from_utf16_lossy(&wide[..copied.min(wide.len())])
}

pub fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
    }
}

/// Child windows that paint their own background still need a nudge after a
/// theme switch; native controls keep their themed interior.
pub fn invalidate_children(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_CHILD, GW_HWNDNEXT};
    let mut child = unsafe { GetWindow(hwnd, GW_CHILD) }.ok();
    while let Some(window) = child {
        invalidate(window);
        child = unsafe { GetWindow(window, GW_HWNDNEXT) }.ok();
    }
}
