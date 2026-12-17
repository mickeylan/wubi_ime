//! Native editor for the per-user English word list.
use crate::ui;
use std::{
    ffi::c_void,
    path::{Path, PathBuf},
};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, COLOR_WINDOW};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use wubi_ime_core::config::EnglishStore;

const CLASS: PCWSTR = w!("WubiEnglishEditor");
const WORDS: i32 = 501;
const SAVE: i32 = 502;

fn item(h: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(h), id) }.unwrap_or_default()
}
fn message(h: HWND, text: impl std::fmt::Display, warning: bool) {
    unsafe {
        MessageBoxW(
            Some(h),
            &HSTRING::from(text.to_string()),
            w!("英语词库"),
            MB_OK
                | if warning {
                    MB_ICONWARNING
                } else {
                    MB_ICONINFORMATION
                },
        );
    }
}
fn text(h: HWND) -> String {
    let c = item(h, WORDS);
    let n = unsafe { GetWindowTextLengthW(c) }.max(0) as usize;
    let mut b = vec![0; n + 1];
    unsafe { GetWindowTextW(c, &mut b) };
    String::from_utf16_lossy(&b[..n])
}
fn store() -> Result<EnglishStore, String> {
    EnglishStore::user().ok_or_else(|| "无法确定用户数据目录。".into())
}
fn save(h: HWND) {
    let result = (|| {
        let words: Vec<String> = text(h).lines().map(str::to_owned).collect();
        store()?.replace(&words).map_err(|e| e.to_string())
    })();
    match result {
        Ok(()) => message(h, "英语词库已保存。", false),
        Err(e) => message(h, e, true),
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
    font: windows::Win32::Graphics::Gdi::HFONT,
) {
    let c = unsafe {
        CreateWindowExW(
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
        )
    }
    .unwrap_or_default();
    unsafe {
        SendMessageW(
            c,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}
fn create(h: HWND) {
    let f = ui::Fonts::for_scale(1.0);
    control(
        h,
        w!("STATIC"),
        "每行一个英语单词（仅字母、撇号或连字符）",
        WINDOW_STYLE(0),
        0,
        18,
        14,
        480,
        24,
        f.body,
    );
    control(
        h,
        w!("EDIT"),
        "",
        WS_BORDER
            | WS_TABSTOP
            | WS_VSCROLL
            | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
        WORDS,
        18,
        42,
        480,
        350,
        f.body,
    );
    control(
        h,
        w!("BUTTON"),
        "验证并保存",
        WS_TABSTOP,
        SAVE,
        378,
        405,
        120,
        34,
        f.body,
    );
    match store().and_then(|s| s.load().map_err(|e| e.to_string())) {
        Ok(words) => unsafe {
            let _ = SetWindowTextW(item(h, WORDS), &HSTRING::from(words.join("\r\n")));
        },
        Err(e) => message(h, e, true),
    }
}
unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CREATE => {
            create(h);
            LRESULT(0)
        }
        WM_COMMAND => {
            if (w.0 & 0xffff) as i32 == SAVE && ((w.0 >> 16) & 0xffff) as u32 == BN_CLICKED {
                save(h)
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}
pub fn open(owner: HWND) {
    unsafe {
        if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
            if !h.is_invalid() {
                let _ = SetForegroundWindow(h);
                return;
            }
        }
        let module = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        });
        if let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("英语词库编辑"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            535,
            500,
            Some(owner),
            None,
            Some(HINSTANCE(module.0)),
            None,
        ) {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
}
fn internal_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("WubiIME")
            .join("english.txt"),
    )
}
fn same_path(path: &Path) -> bool {
    internal_path().is_some_and(|p| {
        let Some(dir) = p.parent() else { return true; };
        let Some(parent) = path.parent() else { return true; };
        let base = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
        let destination = parent.canonicalize().unwrap_or_else(|_| parent.to_owned());
        destination.ancestors().any(|a| a.to_string_lossy().eq_ignore_ascii_case(&base.to_string_lossy()))
    })
}
fn choose(h: HWND, save: bool) -> Option<PathBuf> {
    let mut b = [0u16; 32768];
    let mut f: Vec<u16> = "英语词库 (*.txt)\0*.txt\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut d = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: h,
        lpstrFilter: PCWSTR(f.as_mut_ptr()),
        lpstrFile: PWSTR(b.as_mut_ptr()),
        nMaxFile: b.len() as u32,
        lpstrDefExt: w!("txt"),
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
pub fn transfer(owner: HWND, export: bool) {
    let Some(path) = choose(owner, export) else {
        return;
    };
    if same_path(&path) {
        message(owner, "不能选择输入法内部词库文件。", true);
        return;
    }
    if !export && unsafe { MessageBoxW(Some(owner), w!("导入将替换全部个人英语词语，是否继续？"), w!("导入英语词库"), MB_OKCANCEL | MB_ICONQUESTION) } != IDOK {
        return;
    }
    let result = store().and_then(|s| {
        if export {
            s.export(&path)
        } else {
            s.import(&path)
        }
        .map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => message(
            owner,
            if export {
                "导出完成。"
            } else {
                "导入完成。"
            },
            false,
        ),
        Err(e) => message(owner, e, true),
    }
}
pub fn clear(owner: HWND) {
    let answer = unsafe {
        MessageBoxW(
            Some(owner),
            w!("将永久清除全部个人英语词语，是否继续？"),
            w!("清除英语词库"),
            MB_OKCANCEL | MB_ICONQUESTION,
        )
    };
    if answer != IDOK {
        return;
    }
    match store().and_then(|s| s.clear().map_err(|e| e.to_string())) {
        Ok(()) => message(owner, "英语词库已清除。", false),
        Err(e) => message(owner, e, true),
    }
}
