//! Win32 user-table editor window, sharing the settings palette and
//! owner-draw buttons so the two windows look like one product.
use crate::ui;
use crate::user_tables::{self, Row, TableManager};
use std::{cell::RefCell, ffi::c_void, path::PathBuf};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, GetSysColorBrush, ReleaseDC, SetBkColor, SetBkMode, SetTextColor,
    COLOR_WINDOW, HDC, LOGPIXELSY, OPAQUE, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("WubiUserTableEditor");
const SEARCH: i32 = 201;
const LIST: i32 = 202;
const CODE: i32 = 203;
const WORD: i32 = 204;
const ADD: i32 = 205;
const CHANGE: i32 = 206;
const DELETE: i32 = 207;
const UP: i32 = 208;
const DOWN: i32 = 209;
const AUTO_WUBI: i32 = 210;
const AUTO_JP: i32 = 211;
const IMPORT: i32 = 212;
const EXPORT: i32 = 213;

/// Design grid at 96 DPI.
const WINDOW_W: i32 = 760;
const WINDOW_H: i32 = 560;
const MARGIN: i32 = 24;
const CARD_W: i32 = WINDOW_W - 2 * MARGIN;
const LIST_CARD: (i32, i32, i32, i32) = (MARGIN, 108, CARD_W, 276);
const FORM_CARD: (i32, i32, i32, i32) = (MARGIN, 398, CARD_W, 80);
const ACTION_CARD: (i32, i32, i32, i32) = (MARGIN, 492, CARD_W, 56);

struct State {
    manager: TableManager,
    rows: Vec<Row>,
}
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static STOPS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}
fn item(h: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(h), id) }.unwrap_or_default()
}
fn text(h: HWND, id: i32) -> String {
    let c = item(h, id);
    let n = unsafe { GetWindowTextLengthW(c) };
    let mut b = vec![0u16; n as usize + 1];
    unsafe { GetWindowTextW(c, &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}
fn set(h: HWND, id: i32, s: &str) {
    unsafe {
        SetWindowTextW(item(h, id), &HSTRING::from(s)).ok();
    }
}
fn selected(h: HWND) -> Option<usize> {
    let n = unsafe { SendMessageW(item(h, LIST), LB_GETCURSEL, None, None) }.0;
    (n >= 0).then_some(n as usize)
}
fn refresh(h: HWND) {
    let q = text(h, SEARCH);
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.rows = st.manager.rows(&q);
            // Avoid inserting half a million strings into a Win32 list box.
            let total = st.rows.len();
            st.rows.truncate(1000);
            let title = format!("码表管理 — 显示 {} / {total} 条，输入编码或汉字缩小范围", st.rows.len());
            unsafe { let _ = SetWindowTextW(h, &HSTRING::from(title)); }
            unsafe {
                SendMessageW(item(h, LIST), LB_RESETCONTENT, None, None);
                for r in &st.rows {
                    let label = HSTRING::from(format!(
                        "{:<6} {}{}",
                        r.code,
                        r.word,
                        if r.user { "  [用户]" } else { "" }
                    ));
                    SendMessageW(
                        item(h, LIST),
                        LB_ADDSTRING,
                        None,
                        Some(LPARAM(label.as_ptr() as isize)),
                    );
                }
            }
        }
    });
}
fn error(h: HWND, e: impl std::fmt::Display) {
    unsafe {
        MessageBoxW(
            Some(h),
            &HSTRING::from(e.to_string()),
            w!("用户码表管理"),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn choose(h: HWND, save: bool) -> Option<PathBuf> {
    let mut b = [0u16; 32768];
    let mut f: Vec<u16> = "词条文件 (*.tsv)\0*.tsv\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut d = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: h,
        lpstrFilter: PCWSTR(f.as_mut_ptr()),
        lpstrFile: PWSTR(b.as_mut_ptr()),
        nMaxFile: b.len() as u32,
        lpstrDefExt: w!("tsv"),
        Flags: OFN_PATHMUSTEXIST
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut d)
        } else {
            GetOpenFileNameW(&mut d)
        }
    }
    .as_bool();
    ok.then(|| {
        let n = b.iter().position(|x| *x == 0).unwrap_or(b.len());
        PathBuf::from(String::from_utf16_lossy(&b[..n]))
    })
}
fn act(h: HWND, id: i32) {
    let result = STATE.with(|cell| -> std::io::Result<()> {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut().unwrap();
        let code = text(h, CODE);
        let word = text(h, WORD);
        let row = selected(h).and_then(|i| st.rows.get(i).cloned());
        match id {
            ADD => st.manager.add(&code, &word)?,
            CHANGE => {
                if let Some(r) = row {
                    st.manager.replace(&r, &code, &word)?
                }
            }
            DELETE => {
                if let Some(r) = row {
                    st.manager.delete(&r)?
                }
            }
            UP => {
                if let Some(r) = row {
                    st.manager.move_by(&r, -1)?
                }
            }
            DOWN => {
                if let Some(r) = row {
                    st.manager.move_by(&r, 1)?
                }
            }
            AUTO_WUBI => {
                let v = st.manager.generated_wubi(&word)
                    .ok_or_else(|| std::io::Error::other("未查到五笔编码，请手动输入编码"))?;
                set(h, CODE, &v)
            }
            AUTO_JP => {
                let v = TableManager::generated_jianpin(&word)
                    .ok_or_else(|| std::io::Error::other("未查到拼音，请手动输入编码"))?;
                set(h, CODE, &v)
            }
            IMPORT => {
                if let Some(p) = choose(h, false) {
                    st.manager.import_tsv(&p)?;
                }
            }
            EXPORT => {
                if let Some(p) = choose(h, true) {
                    st.manager.export_tsv(&p)?;
                }
            }
            _ => {}
        }
        Ok(())
    });
    if let Err(e) = result {
        error(h, e)
    }
    if !matches!(id, AUTO_JP | AUTO_WUBI | EXPORT) {
        refresh(h)
    }
}

fn scale_for(h: HWND) -> f32 {
    unsafe {
        let dc = GetDC(Some(h));
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY).max(96);
        ReleaseDC(Some(h), dc);
        dpi as f32 / 96.0
    }
}

#[allow(clippy::too_many_arguments)]
fn control(
    h: HWND,
    class: PCWSTR,
    label: &str,
    style: WINDOW_STYLE,
    id: i32,
    x: i32,
    y: i32,
    wid: i32,
    hei: i32,
    scale: f32,
    font: windows::Win32::Graphics::Gdi::HFONT,
) {
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let created = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(label),
            WS_CHILD | WS_VISIBLE | style,
            px(x),
            px(y),
            px(wid),
            px(hei),
            Some(h),
            Some(HMENU(id as isize as *mut c_void)),
            None,
            None,
        )
    }
    .unwrap_or_default();
    unsafe {
        SendMessageW(created, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    if style.0 & WS_TABSTOP.0 != 0 {
        STOPS.with(|stops| stops.borrow_mut().push(created));
    }
}

fn create_controls(h: HWND, scale: f32) {
    let fonts = ui::Fonts::for_scale(scale);
    STOPS.with(|stops| stops.borrow_mut().clear());
    let edit = WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER | WS_TABSTOP;
    control(h, w!("EDIT"), "", edit, SEARCH, 88, 68, 648, 30, scale, fonts.body);
    control(
        h,
        w!("LISTBOX"),
        "",
        WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32),
        LIST,
        36,
        120,
        688,
        252,
        scale,
        fonts.body,
    );
    let label = WINDOW_STYLE(0);
    control(h, w!("STATIC"), "编码", label, 0, 44, 416, 40, 22, scale, fonts.body);
    control(h, w!("EDIT"), "", edit, CODE, 88, 410, 120, 30, scale, fonts.body);
    control(h, w!("STATIC"), "词条", label, 0, 226, 416, 40, 22, scale, fonts.body);
    control(h, w!("EDIT"), "", edit, WORD, 270, 410, 250, 30, scale, fonts.body);
    let button = WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP;
    control(h, w!("BUTTON"), "自动五笔", button, AUTO_WUBI, 532, 410, 82, 30, scale, fonts.body_bold);
    control(h, w!("BUTTON"), "自动简拼", button, AUTO_JP, 622, 410, 82, 30, scale, fonts.body_bold);
    for (id, title, x, width) in [
        (ADD, "新增", 44, 66),
        (CHANGE, "修改", 114, 66),
        (DELETE, "删除", 184, 66),
        (UP, "上移", 254, 66),
        (DOWN, "下移", 324, 66),
        (IMPORT, "导入…", 410, 86),
        (EXPORT, "导出…", 504, 86),
    ] {
        control(h, w!("BUTTON"), title, button, id, x, 500, width, 32, scale, fonts.body_bold);
    }
}

fn draw_card(hdc: HDC, scale: f32, card: (i32, i32, i32, i32)) {
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let palette = ui::palette();
    ui::rounded(
        hdc,
        RECT {
            left: px(card.0),
            top: px(card.1),
            right: px(card.0 + card.2),
            bottom: px(card.1 + card.3),
        },
        px(12),
        palette.surface,
        palette.border,
        1,
    );
}

fn paint(h: HWND) {
    let Some(buffer) = ui::Buffer::begin(h) else {
        return;
    };
    paint_scene(buffer.hdc, buffer.rect, h);
    buffer.finish(h);
}

fn paint_scene(hdc: HDC, rect: RECT, h: HWND) {
    let scale = ui::metrics(h).scale();
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let fonts = ui::Fonts::for_scale(scale);
    let palette = ui::palette();
    ui::fill(hdc, rect, palette.canvas);
    draw_card(hdc, scale, LIST_CARD);
    draw_card(hdc, scale, FORM_CARD);
    draw_card(hdc, scale, ACTION_CARD);
    ui::line(
        hdc,
        "用户码表",
        RECT { left: px(24), top: px(16), right: px(400), bottom: px(46) },
        palette.text,
        fonts.title,
    );
    ui::line(
        hdc,
        "输入编码或汉字筛选；双击列表可直接填入下方编辑框。",
        RECT { left: px(24), top: px(46), right: px(736), bottom: px(64) },
        palette.text_muted,
        fonts.small,
    );
    ui::line(
        hdc,
        "搜索编码或汉字：",
        RECT { left: px(24), top: px(68), right: px(88), bottom: px(98) },
        palette.text,
        fonts.body,
    );
}

fn on_control_color(_msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hdc = HDC(wparam.0 as *mut c_void);
    let control = HWND(lparam.0 as *mut c_void);
    let mut class = [0u16; 32];
    let length = unsafe { GetClassNameW(control, &mut class) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..length.min(class.len())]);
    let palette = ui::palette();
    let (background, foreground, opaque) = if class.eq_ignore_ascii_case("Edit") {
        (palette.surface_alt, palette.text, true)
    } else if class.eq_ignore_ascii_case("ListBox") {
        (palette.surface, palette.text, true)
    } else {
        (palette.surface, palette.text, true)
    };
    unsafe {
        SetTextColor(hdc, COLORREF(foreground.colorref()));
        SetBkColor(hdc, COLORREF(background.colorref()));
        SetBkMode(hdc, if opaque { OPAQUE } else { TRANSPARENT });
    }
    LRESULT(ui::solid_brush(background).0 as isize)
}

fn on_draw_item(h: HWND, lparam: LPARAM) {
    let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
    let id = item.CtlID as i32;
    let text = ui::window_text(item.hwndItem);
    let scale = scale_for(h);
    let fonts = ui::Fonts::for_scale(scale);
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let kind = match id {
        ADD => ui::ButtonKind::Primary,
        DELETE => ui::ButtonKind::Danger,
        _ => ui::ButtonKind::Secondary,
    };
    ui::push_button(item.hDC, item.hwndItem, &text, kind, focused, pressed, disabled, fonts);
}

fn next_stop(focus: HWND, forward: bool) -> Option<HWND> {
    STOPS.with(|stops| {
        let stops = stops.borrow();
        if stops.is_empty() {
            return None;
        }
        let current = stops.iter().position(|stop| *stop == focus);
        let index = match current {
            Some(index) if forward => (index + 1) % stops.len(),
            Some(index) => (index + stops.len() - 1) % stops.len(),
            None if forward => 0,
            None => stops.len().checked_sub(1)?,
        };
        stops.get(index).copied()
    })
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CREATE => {
            create_controls(h, scale_for(h));
            refresh(h);
            LRESULT(0)
        }
        WM_PAINT => {
            paint(h);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DRAWITEM => {
            on_draw_item(h, l);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            on_control_color(m, w, l)
        }
        WM_NEXTDLGCTL => {
            let target = if l.0 != 0 {
                Some(HWND(w.0 as *mut c_void))
            } else {
                next_stop(GetFocus(), w.0 == 0)
            };
            if let Some(target) = target {
                let _ = SetFocus(Some(target));
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xffff) as i32;
            let code = ((w.0 >> 16) & 0xffff) as u32;
            if id == SEARCH && code == EN_CHANGE {
                refresh(h)
            } else if id == LIST && code == LBN_SELCHANGE {
                if let Some(i) = selected(h) {
                    STATE.with(|s| {
                        if let Some(r) = s.borrow().as_ref().and_then(|x| x.rows.get(i)) {
                            set(h, CODE, &r.code);
                            set(h, WORD, &r.word)
                        }
                    })
                }
            } else if code == BN_CLICKED {
                act(h, id)
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            STATE.with(|s| *s.borrow_mut() = None);
            STOPS.with(|s| s.borrow_mut().clear());
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

pub fn open(owner: HWND) {
    unsafe {
        if let Ok(existing) = FindWindowW(CLASS, PCWSTR::null()) {
            if !existing.is_invalid() {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
    }
    let result = (|| -> std::io::Result<()> {
        let manager = TableManager::open(
            user_tables::user_table_path()?,
            &user_tables::system_table_path()?,
        )?;
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                manager,
                rows: Vec::new(),
            })
        });
        unsafe {
            let module = GetModuleHandleW(None).unwrap_or_default();
            let scale = {
                let dc = GetDC(None);
                let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY).max(96);
                ReleaseDC(None, dc);
                dpi as f32 / 96.0
            };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: HINSTANCE(module.0),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: (WINDOW_W as f32 * scale).round() as i32,
                bottom: (WINDOW_H as f32 * scale).round() as i32,
            };
            let _ = AdjustWindowRect(&mut rect, style, false);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("用户码表管理"),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(owner),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            let (x, y, width, height) = crate::place_on_work_area(
                hwnd,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
            let _ = SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(item(hwnd, SEARCH)));
        }
        Ok(())
    })();
    if let Err(e) = result {
        error(owner, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Controls::InitCommonControlsEx;
    use windows::Win32::UI::Controls::{ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, IsWindowVisible, UnregisterClassW,
    };

    #[test]
    fn editor_builds_every_control_in_tab_order() {
        unsafe {
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_STANDARD_CLASSES,
            };
            let _ = InitCommonControlsEx(&controls);
            let name = w!("WubiUserTableEditorTest");
            let module = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: module,
                lpszClassName: name,
                ..Default::default()
            };
            assert_ne!(RegisterClassExW(&class), 0);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                name,
                w!("码表"),
                WS_OVERLAPPED | WS_CAPTION | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                Some(module),
                None,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            for id in SEARCH..=EXPORT {
                let child = item(hwnd, id);
                assert!(!child.is_invalid(), "missing editor control {id}");
                assert!(IsWindowVisible(child).as_bool(), "hidden editor control {id}");
            }
            let stops = STOPS.with(|stops| stops.borrow().clone());
            assert!(stops.len() >= 13, "only {} tab stops", stops.len());
            assert_eq!(stops[0], item(hwnd, SEARCH));
            assert!(stops.contains(&item(hwnd, EXPORT)));
            assert_eq!(next_stop(stops[stops.len() - 1], true), Some(stops[0]));
            assert_eq!(next_stop(stops[0], false), Some(stops[stops.len() - 1]));

            // The editor paints real cards on the canvas, not the old flat
            // system-colour client area.
            use windows::Win32::Graphics::Gdi::{
                CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetPixel,
                SelectObject,
            };
            let scale = ui::metrics(hwnd).scale();
            let px = |value: i32| (value as f32 * scale).round() as i32;
            let (width, height) = (px(WINDOW_W), px(WINDOW_H));
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let old = SelectObject(memory, bitmap.into());
            paint_scene(memory, RECT { left: 0, top: 0, right: width, bottom: height }, hwnd);
            let sample = |x: i32, y: i32| GetPixel(memory, x, y).0;
            let palette = ui::palette();
            assert_eq!(sample(px(6), px(6)), palette.canvas.colorref());
            assert_eq!(sample(px(30), px(120)), palette.surface.colorref());
            assert_eq!(sample(px(30), px(400)), palette.surface.colorref());
            SelectObject(memory, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);

            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(name, Some(module)).unwrap();
        }
    }
}
