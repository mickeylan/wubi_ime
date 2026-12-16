//! Interactive, in-memory screen selection used by the standalone AI process.
//! The caller must invoke `run` on its GUI/main thread.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use windows::core::{HSTRING, PCWSTR};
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

type JobResult = Result<(String, String), String>;

struct State {
    task: String,
    dll_dir: PathBuf,
    origin: POINT,
    start: Option<POINT>,
    current: POINT,
    cancel: Arc<AtomicBool>,
    edit: HWND,
    status: HWND,
    button: HWND,
    busy: bool,
    result_window: bool,
    closing: bool,
    receiver: Option<Receiver<JobResult>>,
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

unsafe fn begin_job(hwnd: HWND, rect: RECT) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    if unsafe { state(hwnd) }.is_none() {
        return;
    }
    let image = capture(rect);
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
        s.start = None;
        s.edit = edit;
        s.status = status;
        s.button = button;
        s.receiver = Some(receiver);
        (s.task.clone(), s.dll_dir.clone(), s.cancel.clone())
    };
    let target = result.0 as usize;
    std::thread::spawn(move || {
        let answer = std::panic::catch_unwind(|| image
            .and_then(|(w, h, rgb)| crate::screen_job::process(&task, &dir, w, h, &rgb, &cancel)))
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
                if !s.result_window {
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
                unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let repaint = if wp.0 & 1 != 0 {
                if let Some(s) = unsafe { state(hwnd) } {
                    if !s.result_window {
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
        WM_LBUTTONUP => {
            unsafe { let _ = ReleaseCapture(); }
            let mut r = None;
            if let Some(s) = unsafe { state(hwnd) } {
                if let Some(a) = s.start.filter(|_| !s.result_window) {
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
                unsafe { begin_job(hwnd, x) }
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            unsafe { request_close(hwnd) };
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xffff;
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
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rc).ok() };
            let brush = unsafe { CreateSolidBrush(COLORREF(0x00e8e8e8)) };
            unsafe {
                FillRect(dc, &rc, brush);
                let _ = DeleteObject(brush.into());
            };
            let selection = unsafe { state(hwnd) }.and_then(|s| s.start.map(|a| (a, s.current)));
            if let Some((a, current)) = selection {
                let r = normalized(a, current);
                let pen = unsafe { CreatePen(PS_SOLID, 2, COLORREF(0x00ff7800)) };
                let old = unsafe { SelectObject(dc, pen.into()) };
                unsafe {
                    SelectObject(dc, GetStockObject(HOLLOW_BRUSH));
                    let _ = Rectangle(dc, r.left, r.top, r.right, r.bottom);
                    SelectObject(dc, old);
                    let _ = DeleteObject(pen.into());
                };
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

/// Shows the selector and runs its modal message loop. No image is written to disk.
pub fn run(task: &str, dll_dir: PathBuf) -> Result<(), String> {
    if !matches!(task, "ocr" | "translate" | "table") {
        return Err("未知截图任务".into());
    }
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
        RegisterClassW(&wc);
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let st = Box::new(State {
            task: task.into(),
            dll_dir,
            origin: POINT { x, y },
            start: None,
            current: POINT::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            edit: HWND::default(),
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
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                if !root.is_invalid() { request_close(root); }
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
