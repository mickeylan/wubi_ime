//! Win32 user-table editor window.
use crate::user_tables::{self, Row, TableManager};
use std::{cell::RefCell, ffi::c_void, path::PathBuf};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, COLOR_WINDOW};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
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
struct State {
    manager: TableManager,
    rows: Vec<Row>,
}
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }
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
) {
    unsafe {
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(label),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            wid,
            hei,
            Some(h),
            Some(HMENU(id as isize as *mut c_void)),
            None,
            None,
        );
    }
}
unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CREATE => {
            control(
                h,
                w!("STATIC"),
                "搜索编码或汉字：",
                WINDOW_STYLE(0),
                0,
                16,
                14,
                130,
                22,
            );
            control(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                SEARCH,
                145,
                10,
                430,
                26,
            );
            control(
                h,
                w!("LISTBOX"),
                "",
                WS_BORDER | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32),
                LIST,
                16,
                45,
                559,
                280,
            );
            control(h, w!("STATIC"), "编码", WINDOW_STYLE(0), 0, 16, 340, 45, 22);
            control(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                CODE,
                62,
                336,
                100,
                26,
            );
            control(
                h,
                w!("STATIC"),
                "词条",
                WINDOW_STYLE(0),
                0,
                178,
                340,
                45,
                22,
            );
            control(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                WORD,
                224,
                336,
                200,
                26,
            );
            for (id, t, x, wid) in [
                (AUTO_WUBI, "自动五笔", 434, 68),
                (AUTO_JP, "自动简拼", 507, 68),
            ] {
                control(
                    h,
                    w!("BUTTON"),
                    t,
                    WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                    id,
                    x,
                    336,
                    wid,
                    27,
                )
            }
            for (id, t, x, wid) in [
                (ADD, "新增", 16, 65),
                (CHANGE, "修改", 86, 65),
                (DELETE, "删除", 156, 65),
                (UP, "上移", 236, 65),
                (DOWN, "下移", 306, 65),
                (IMPORT, "导入…", 416, 75),
                (EXPORT, "导出…", 496, 79),
            ] {
                control(
                    h,
                    w!("BUTTON"),
                    t,
                    WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                    id,
                    x,
                    380,
                    wid,
                    29,
                )
            }
            refresh(h);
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
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("用户码表管理"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                610,
                470,
                Some(owner),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        error(owner, e)
    }
}
