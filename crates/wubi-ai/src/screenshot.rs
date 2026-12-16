//! Interactive, in-memory screen selection used by the standalone AI process.
//! The caller must invoke `run` on its GUI/main thread.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETLIMITTEXT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::Foundation::{
    GlobalFree, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE,
};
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
const ACTIONS: [(usize, &str, i32); 7] = [
    (ID_OCR, "识字", 62), (ID_TRANSLATE, "翻译", 62), (ID_TABLE, "表格", 62),
    (ID_ASK, "AI问答（OCR文字）", 180), (ID_IMAGE, "复制图片", 96),
    (ID_SAVE, "另存图片…", 108), (ID_CANCEL, "取消", 62),
];

type JobResult = Result<(String, String), String>;

/// An immutable snapshot. Every operation consumes these pixels, never the desktop again.
struct Image {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Image {
    fn dib(&self) -> Result<Vec<u8>, String> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        if self.width < 2 || self.height < 2 || self.width > 16384 || self.height > 16384
            || pixels > 40_000_000 || pixels * 3 != self.rgb.len() as u64 {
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
            unsafe { let _ = CloseHandle(handle); }
            Ok(None)
        } else {
            Ok(Some(Self(handle)))
        }
    }
}
impl Drop for SessionGuard {
    fn drop(&mut self) { unsafe { let _ = windows::Win32::Foundation::CloseHandle(self.0); } }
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
    let mut effective = dpi.clamp(96, 768);
    loop {
        let layout = toolbar_layout_at(selection, work, effective);
        if layout.rect.bottom - layout.rect.top <= work.bottom - work.top || effective == 96 {
            return layout;
        }
        // On a tiny/high-scale work area, keep all actions reachable rather than
        // clipping the lower rows. Fonts use this same effective scale (minimum 12pt at 96 DPI).
        effective = effective.saturating_sub(12).max(96);
    }
}

fn toolbar_layout_at(selection: RECT, work: RECT, dpi: u32) -> ToolbarLayout {
    let scale = |n: i32| ((i64::from(n) * i64::from(dpi.clamp(96, 768)) + 48) / 96) as i32;
    let gap = scale(8);
    let row = scale(34);
    let width = scale(756).min((work.right - work.left).max(1));
    let mut x = gap;
    let mut y = gap;
    let mut buttons = Vec::new();
    for (id, _, logical_width) in ACTIONS {
        let w = scale(logical_width).min((width - 2 * gap).max(1));
        if x > gap && x + w + gap > width { x = gap; y += row + gap; }
        buttons.push((id, RECT { left: x, top: y, right: x + w, bottom: y + row }));
        x += w + gap;
    }
    y += row + gap;
    let question = RECT { left: gap, top: y, right: (width - gap).max(gap + 1), bottom: y + row };
    y += row + gap;
    let hint = RECT { left: gap, top: y, right: (width - gap).max(gap + 1), bottom: y + scale(26) };
    let height = hint.bottom + gap;
    let left = selection.left.clamp(work.left, (work.right - width).max(work.left));
    let preferred = if selection.bottom + gap + height <= work.bottom { selection.bottom + gap }
        else { selection.top - gap - height };
    let top = preferred.clamp(work.top, (work.bottom - height).max(work.top));
    ToolbarLayout { dpi, rect: RECT {left, top, right: left + width, bottom: top + height}, buttons, question, hint }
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
}

const MASK: COLORREF = COLORREF(0x00e8e8e8);

// The initial translucent mask accepts clicks. Once captured, make only the
// background transparent; the frame itself is fully opaque on any desktop.
unsafe fn draw_frame(dc: HDC, mut r: RECT, dpi: u32) {
    let unit = ((dpi + 48) / 96).clamp(1, 4) as i32;
    for (color, width) in [(0x000000, unit), (0xff8800, 3 * unit), (0xffffff, unit)] {
        let brush = CreateSolidBrush(COLORREF(color));
        for _ in 0..width {
            if r.left >= r.right || r.top >= r.bottom { break; }
            FrameRect(dc, &r, brush);
            r.left += 1;
            r.top += 1;
            r.right -= 1;
            r.bottom -= 1;
        }
        let _ = DeleteObject(brush.into());
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.body_font.is_invalid() {
            unsafe { let _ = DeleteObject(self.body_font.into()); }
        }
    }
}

fn body_height(dpi: u32) -> i32 {
    -((12 * dpi.clamp(96, 768) + 36) as i32 / 72)
}

unsafe fn update_body_font(hwnd: HWND, dpi: u32) {
    let dpi = if state(hwnd).is_some_and(|s| s.toolbar) { current_toolbar_layout(hwnd, dpi).dpi } else { dpi };
    let Some(s) = state(hwnd).filter(|s| (s.result_window || s.toolbar) && !s.edit.is_invalid()) else { return };
    let mut desc = LOGFONTW { lfHeight: body_height(dpi), lfWeight: 400, ..Default::default() };
    for (dst, ch) in desc.lfFaceName.iter_mut().zip("Microsoft YaHei UI".encode_utf16()) {
        *dst = ch;
    }
    let font = CreateFontIndirectW(&desc);
    if font.is_invalid() { return; }
    let old = std::mem::replace(&mut s.body_font, font);
    let edit = s.edit;
    let controls = s.controls.clone();
    SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    for (_, control) in controls {
        SendMessageW(control, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    if !old.is_invalid() { let _ = DeleteObject(old.into()); }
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
            SRCCOPY | CAPTUREBLT,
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
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = MonitorFromRect(&selection, MONITOR_DEFAULTTONEAREST);
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        info.rcWork = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
    }
    toolbar_layout(selection, info.rcWork, dpi)
}

unsafe fn layout_toolbar(hwnd: HWND, dpi: u32) {
    let layout = current_toolbar_layout(hwnd, dpi);
    let Some(s) = state(hwnd) else { return };
    let controls = s.controls.clone();
    let edit = s.question;
    SetWindowPos(hwnd, Some(HWND_TOPMOST), layout.rect.left, layout.rect.top,
        layout.rect.right - layout.rect.left, layout.rect.bottom - layout.rect.top,
        SWP_NOACTIVATE).ok();
    for (id, control) in controls {
        if let Some((_, r)) = layout.buttons.iter().find(|(key, _)| *key == id) {
            MoveWindow(control, r.left, r.top, r.right - r.left, r.bottom - r.top, true).ok();
        }
    }
    let r = layout.question;
    MoveWindow(edit, r.left, r.top, r.right - r.left, r.bottom - r.top, true).ok();
    let _ = InvalidateRect(Some(hwnd), None, true);
}

unsafe fn finish_selection(hwnd: HWND, rect: RECT) {
    let _ = ShowWindow(hwnd, SW_HIDE);
    // Capture before creating or showing any toolbar: neither it nor the mask enters the snapshot.
    let image = match capture(rect) {
        Ok((width, height, rgb)) => Arc::new(Image { width, height, rgb }),
        Err(error) => {
            MessageBoxW(Some(hwnd), &HSTRING::from(error), windows::core::w!("牧龙截图"), MB_ICONERROR);
            request_close(hwnd);
            return;
        }
    };
    let unified = {
        let Some(s) = state(hwnd) else { return };
        s.image = Some(image);
        s.selection = rect;
        s.task == "unified"
    };
    if !unified { begin_job(hwnd); return; }
    if let Some(s) = state(hwnd) { s.toolbar = true; }
    SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT).0 as isize);
    set_text(hwnd, "牧龙截图 · 选择操作");
    let mut controls = Vec::new();
    for (id, label, _) in ACTIONS {
        match CreateWindowExW(Default::default(), windows::core::w!("BUTTON"), &HSTRING::from(label),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0, 0, 1, 1, Some(hwnd), Some(HMENU(id as *mut c_void)), None, None) {
            Ok(control) => controls.push((id, control)),
            Err(_) => { request_close(hwnd); return; }
        }
    }
    let edit = match CreateWindowExW(WS_EX_CLIENTEDGE, windows::core::w!("EDIT"),
        windows::core::w!("请概括这段文字，并说明主要信息。"),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        0, 0, 1, 1, Some(hwnd), None, None, None) {
        Ok(edit) => edit,
        Err(_) => { request_close(hwnd); return; }
    };
    SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(512)), None);
    if let Some(s) = state(hwnd) { s.controls = controls; s.question = edit; s.edit = edit; }
    // Use the selected monitor's DPI before showing the former full-desktop window.
    let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96, 96);
    let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(monitor, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    layout_toolbar(hwnd, dx);
    update_body_font(hwnd, dx);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(Some(edit));
}

unsafe fn draw_toolbar_button(hwnd: HWND, item: &DRAWITEMSTRUCT) {
    let Some((_, label, _)) = ACTIONS.iter().find(|(id, _, _)| *id == item.CtlID as usize) else { return };
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let brush = CreateSolidBrush(COLORREF(if pressed { 0xffe4c8 } else { 0xf7f7f7 }));
    FillRect(item.hDC, &item.rcItem, brush);
    let _ = DeleteObject(brush.into());
    let border = CreateSolidBrush(COLORREF(0x707070));
    FrameRect(item.hDC, &item.rcItem, border);
    let _ = DeleteObject(border.into());
    let saved = SaveDC(item.hDC);
    if let Some(s) = state(hwnd) { SelectObject(item.hDC, s.body_font.into()); }
    SetBkMode(item.hDC, TRANSPARENT);
    SetTextColor(item.hDC, COLORREF(0x202020));
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut rect = item.rcItem;
    DrawTextW(item.hDC, &mut text, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    if item.itemState.0 & ODS_FOCUS.0 != 0 {
        rect.left += 3; rect.top += 3; rect.right -= 3; rect.bottom -= 3;
        let _ = DrawFocusRect(item.hDC, &rect);
    }
    let _ = RestoreDC(item.hDC, saved);
}

fn copy_image(owner: HWND, image: &Image) -> Result<(), String> {
    let dib = image.dib()?;
    unsafe {
        // Allocate first, so allocation failure cannot clear the clipboard.
        let mem = GlobalAlloc(GMEM_MOVEABLE, dib.len()).map_err(|_| "无法分配图片内存")?;
        let p = GlobalLock(mem);
        if p.is_null() { let _ = GlobalFree(Some(mem)); return Err("无法锁定图片内存".into()); }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), p.cast(), dib.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = OpenClipboard(Some(owner)) { let _ = GlobalFree(Some(mem)); return Err(format!("无法打开剪贴板：{e}")); }
        let _guard = ClipboardGuard;
        if EmptyClipboard().is_err()
            || SetClipboardData(8, Some(windows::Win32::Foundation::HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return Err("复制图片失败".into());
        }
    }
    Ok(())
}

fn save_image(owner: HWND, image: &Image) -> Result<bool, String> {
    let mut path = vec![0u16; 32768];
    for (dst, src) in path.iter_mut().zip("牧龙截图.bmp".encode_utf16()) { *dst = src; }
    let filter: Vec<u16> = "BMP 图片 (*.bmp)\0*.bmp\0\0".encode_utf16().collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner, lpstrFilter: PCWSTR(filter.as_ptr()), lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32, lpstrDefExt: windows::core::w!("bmp"),
        Flags: OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        return if unsafe { CommDlgExtendedError() }.0 == 0 { Ok(false) } else { Err("无法打开另存图片对话框".into()) };
    }
    use std::os::windows::ffi::OsStringExt;
    let n = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..n]));
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bmp")) {
        return Err("请使用 .bmp 扩展名保存图片".into());
    }
    std::fs::write(path, image.bmp()?).map_err(|_| "保存图片失败".to_string())?;
    Ok(true)
}

unsafe fn toolbar_action(hwnd: HWND, id: usize) {
    if id == ID_CANCEL { request_close(hwnd); return; }
    let Some(s) = state(hwnd).filter(|s| s.toolbar && !s.busy && !s.closing) else { return };
    let Some(image) = s.image.clone() else { return };
    let question = s.question;
    let hint = match id {
        ID_IMAGE => copy_image(hwnd, &image).map(|_| "已复制图片".into()),
        ID_SAVE => save_image(hwnd, &image).map(|saved| if saved { "已保存 BMP 图片".into() } else { "已取消保存，图片仍在内存中".into() }),
        ID_OCR | ID_TRANSLATE | ID_TABLE | ID_ASK => {
            if id == ID_ASK && wubi_ai_proto::validate_ocr_question("OCR", &window_text(question)).is_err() {
                Err("请输入问题（最多 2048 UTF-8 字节）".into())
            } else {
                if let Some(s) = state(hwnd) {
                    s.task = match id { ID_OCR => "ocr", ID_TRANSLATE => "translate", ID_TABLE => "table", _ => "ask" }.into();
                }
                begin_job(hwnd);
                return;
            }
        }
        _ => return,
    };
    if let Some(s) = state(hwnd) { s.toolbar_hint = hint.unwrap_or_else(|e| e); }
    let _ = InvalidateRect(Some(hwnd), None, true);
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
        let question = if s.task == "ask" { window_text(s.question) } else { String::new() };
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
            330,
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
            360,
            390,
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
            485,
            355,
            100,
            32,
            Some(result),
            Some(HMENU(ID_CANCEL as *mut c_void)),
            None,
            None,
        )
        .unwrap_or_default()
    };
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
        s.start = None;
        s.edit = edit;
        s.status = status;
        s.button = button;
        s.receiver = Some(receiver);
        (s.task.clone(), s.dll_dir.clone(), s.cancel.clone())
    };
    update_body_font(result, windows::Win32::UI::HiDpi::GetDpiForWindow(result));
    let target = result.0 as usize;
    std::thread::spawn(move || {
        let answer = std::panic::catch_unwind(|| {
            if task == "ask" {
                crate::screen_job::process_question(&dir, image.width, image.height, &image.rgb, &question, &cancel)
            } else {
                crate::screen_job::process(&task, &dir, image.width, image.height, &image.rgb, &cancel)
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let p = client_point(lp);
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
                unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if unsafe { state(hwnd) }.is_some_and(|s| !s.result_window && !s.toolbar && s.start.take().is_some()) {
                unsafe { request_close(hwnd); }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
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
            unsafe { request_close(hwnd) };
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xffff;
            if state(hwnd).is_some_and(|s| s.toolbar) {
                // Only accept a click from a current child button, never an arbitrary ID.
                let valid = state(hwnd).is_some_and(|s| s.controls.iter().any(|(key, h)| *key == id && h.0 as isize == lp.0));
                if valid { toolbar_action(hwnd, id); }
                return LRESULT(0);
            }
            if id == ID_CANCEL {
                unsafe { request_close(hwnd) };
            } else if id == ID_COPY {
                let handles = unsafe { state(hwnd) }.filter(|s| s.result_window && !s.busy && !s.closing && s.button.0 as isize == lp.0).map(|s| (s.edit, s.status));
                if let Some((edit, status_handle)) = handles {
                    let n = unsafe { GetWindowTextLengthW(edit) };
                    let mut v = vec![0u16; n as usize + 1];
                    unsafe { GetWindowTextW(edit, &mut v) };
                    let text = String::from_utf16_lossy(&v[..n as usize]);
                    let status = match copy_unicode(hwnd, &text) {
                        Ok(()) => "已复制",
                        Err(_) => "复制失败",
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
                        Ok((text, hint)) => unsafe {
                            set_text(edit, &text);
                            set_text(status, &hint);
                            set_text(button, "复制");
                            let _ = SetWindowLongPtrW(button, GWLP_ID, ID_COPY as isize);
                        },
                        Err(e) => unsafe {
                            set_text(status, &e);
                            set_text(button, "关闭");
                        },
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            if state(hwnd).is_some_and(|s| s.toolbar) { layout_toolbar(hwnd, dpi); }
            update_body_font(hwnd, dpi);
            LRESULT(0)
        }
        WM_SETCURSOR if state(hwnd).is_some_and(|s| s.toolbar) => {
            SetCursor(LoadCursorW(None, IDC_ARROW).ok());
            LRESULT(1)
        }
        WM_DRAWITEM if state(hwnd).is_some_and(|s| s.toolbar) => {
            if lp.0 != 0 { draw_toolbar_button(hwnd, &*(lp.0 as *const DRAWITEMSTRUCT)); }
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
            let brush = unsafe { CreateSolidBrush(if toolbar { COLORREF(0xffffff) } else { MASK }) };
            unsafe {
                FillRect(dc, &rc, brush);
                let _ = DeleteObject(brush.into());
            };
            if toolbar {
                if let Some((font, hint_text)) = state(hwnd).map(|s| (s.body_font, s.toolbar_hint.clone())) {
                    let layout = current_toolbar_layout(hwnd, windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd));
                    let saved = SaveDC(dc);
                    SelectObject(dc, font.into());
                    SetTextColor(dc, COLORREF(0x202020));
                    SetBkMode(dc, TRANSPARENT);
                    let mut text: Vec<u16> = hint_text.encode_utf16().collect();
                    let mut hint = layout.hint;
                    DrawTextW(dc, &mut text, &mut hint, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                    let _ = RestoreDC(dc, saved);
                }
            }
            let selection = unsafe { state(hwnd) }.and_then(|s| s.start.map(|a| (a, s.current)));
            if let Some((a, current)) = selection {
                let r = normalized(a, current);
                unsafe { draw_frame(dc, r, windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd)); }
            }
            unsafe { let _ = EndPaint(hwnd, &ps); }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe { request_close(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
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
    if !matches!(task, "unified" | "ocr" | "translate" | "table") {
        return Err("未知截图任务".into());
    }
    let Some(_session) = SessionGuard::acquire()? else { return Ok(()) };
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
        let class_atom = RegisterClassW(&wc);
        if class_atom == 0 { return Err("无法注册截图窗口".into()); }
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let st = Box::new(State {
            task: task.into(),
            dll_dir,
            image: None,
            toolbar: false,
            selection: RECT::default(),
            question: HWND::default(),
            toolbar_hint: "问题框可编辑；AI问答仅基于 OCR 文字，不分析原图。Esc 取消".into(),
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
        });
        let ptr = Box::into_raw(st);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            CLASS,
            windows::core::w!("选择截图区域"),
            WS_POPUP | WS_VISIBLE,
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
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 45, LWA_ALPHA).map_err(|e| e.to_string())?;
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                if !root.is_invalid() && GetClassLongPtrW(root, GCW_ATOM) == class_atom as usize {
                    request_close(root);
                    continue;
                }
            }
            // Other thread windows (including IME helpers) own their own GWLP_USERDATA.
            if GetAncestor(msg.hwnd, GA_ROOT) == hwnd
                && state(hwnd).is_some_and(|s| s.toolbar)
                && IsDialogMessageW(hwnd, &msg).as_bool() {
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
            let rect = RECT {left: 0, top: 0, right: 64, bottom: 64};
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
                RECT { left: -1920, top: -200, right: 0, bottom: 880 },
                RECT { left: 200, top: 100, right: 840, bottom: 580 },
                RECT { left: -320, top: -240, right: 0, bottom: 0 },
            ] {
                for selection in [
                    RECT { left: work.left, top: work.top, right: work.left + 50, bottom: work.top + 50 },
                    RECT { left: work.right - 40, top: work.bottom - 30, right: work.right, bottom: work.bottom },
                ] {
                    let layout = toolbar_layout(selection, work, dpi);
                    assert!(layout.rect.left >= work.left && layout.rect.right <= work.right);
                    assert!(layout.rect.top >= work.top && layout.rect.bottom <= work.bottom);
                    assert_eq!(layout.buttons.len(), 7);
                    let width = layout.rect.right - layout.rect.left;
                    let height = layout.rect.bottom - layout.rect.top;
                    for (_, r) in &layout.buttons {
                        assert!(r.left >= 0 && r.right <= width && r.top >= 0 && r.bottom <= height);
                    }
                    assert!(layout.question.bottom <= height && layout.hint.bottom <= height);
                    for (i, (_, a)) in layout.buttons.iter().enumerate() {
                        for (_, b) in &layout.buttons[i + 1..] {
                            assert!(a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn synthetic_snapshot_encodes_the_same_pixels_for_copy_and_save() {
        let image = Arc::new(Image { width: 2, height: 2,
            rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 34, 56] });
        let shared = image.clone();
        assert!(Arc::ptr_eq(&image, &shared));
        let dib = shared.dib().unwrap();
        let bmp = image.bmp().unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize, bmp.len());
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert_eq!(&bmp[14..], dib);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), -2);
        assert_eq!(&dib[40..], &[0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 56, 34, 12, 255]);
        assert_eq!(image.rgb, [255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 34, 56]);
        // Encoding tests intentionally never open a clipboard, file dialog or desktop DC.
        for (width, height, rgb) in [(0, 2, vec![]), (2, 2, vec![0; 11]), (u32::MAX, u32::MAX, vec![])] {
            let bad = Image { width, height, rgb };
            assert!(bad.dib().is_err());
            assert!(bad.bmp().is_err());
        }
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
}
