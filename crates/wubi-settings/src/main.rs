//! Settings window of the Wubi replica. Labels follow the Microsoft Wubi
//! settings page for the options the replica implements; every change is
//! saved at once to `HKCU\Software\WubiIME\Settings` and takes effect when the
//! user returns to the application they type in.

#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, GetDC, GetDeviceCaps, GetSysColorBrush, ReleaseDC, SetBkMode, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, COLOR_WINDOW, DEFAULT_CHARSET, FW_BOLD, FW_NORMAL, HDC, HFONT,
    LOGPIXELSY, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetDlgItem,
    GetMessageW, IsDialogMessageW, LoadCursorW, MessageBoxW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetForegroundWindow, SetProcessDPIAware, SetWindowPos, ShowWindow,
    TranslateMessage, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON,
    CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CW_USEDEFAULT,
    HMENU, IDC_ARROW, IDOK, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MSG,
    SWP_NOMOVE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use wubi_ime_core::config::{Config, KEY, MAX_CANDIDATES_LIMIT, MIN_CANDIDATES};
use wubi_ime_core::EnterAction;

const CLASS_NAME: PCWSTR = w!("WubiReplicaSettings");
const TITLE: &str = "五笔复刻 设置";

const ID_DEFAULT_MODE: i32 = 101;
const ID_INPUT_MODE: i32 = 102;
const ID_AUTO_FINALIZE: i32 = 103;
const ID_ENTER: i32 = 104;
const ID_PINYIN_CAND_CODE: i32 = 105;
const ID_WUBI_CAND_PINYIN: i32 = 106;
const ID_DIGIT_PUNCT: i32 = 107;
const ID_PUNCT_KEY: i32 = 108;
const ID_SHAPE_KEY: i32 = 109;
const ID_CANDIDATES: i32 = 110;
const ID_EMOJI: i32 = 111;
const ID_RESTORE: i32 = 112;

/// Layout at 96 DPI.
const MARGIN: i32 = 20;
const WIDTH: i32 = 560;
const COMBO_WIDTH: i32 = 220;

/// Enter key choices in list order: Microsoft's two, then the replica's.
const ENTER_ACTIONS: [EnterAction; 3] =
    [EnterAction::CommitRaw, EnterAction::Clear, EnterAction::CommitTopCandidate];

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
}

fn read_dword(name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// Writes every option; false when any value could not be written.
fn save(config: &Config) -> bool {
    config.values().into_iter().all(|(name, value)| unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            REG_DWORD.0,
            Some(&value as *const u32 as *const c_void),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    })
}

/// Builds the controls top to bottom, scaled for the screen DPI.
struct Layout {
    parent: HWND,
    scale: f32,
    font: HFONT,
    bold: HFONT,
    y: i32,
}

impl Layout {
    fn px(&self, value: i32) -> i32 {
        (value as f32 * self.scale).round() as i32
    }

    fn control(&self, class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32, rect: (i32, i32, i32, i32), bold: bool) -> HWND {
        let (x, y, width, height) = rect;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                self.px(x),
                self.px(y),
                self.px(width),
                self.px(height),
                Some(self.parent),
                Some(HMENU(id as isize as *mut c_void)),
                None,
                None,
            )
        }
        .unwrap_or_default();
        let font = if bold { self.bold } else { self.font };
        unsafe {
            SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
        hwnd
    }

    fn header(&mut self, text: &str) {
        self.y += 10;
        self.control(w!("STATIC"), text, WINDOW_STYLE(0), 0, (MARGIN, self.y, WIDTH - 2 * MARGIN, 24), true);
        self.y += 30;
    }

    fn label(&mut self, text: &str) {
        self.control(w!("STATIC"), text, WINDOW_STYLE(0), 0, (MARGIN, self.y, WIDTH - 2 * MARGIN, 20), false);
        self.y += 22;
    }

    fn check(&mut self, id: i32, text: &str) {
        let style = WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP;
        self.control(w!("BUTTON"), text, style, id, (MARGIN, self.y, WIDTH - 2 * MARGIN, 24), false);
        self.y += 30;
    }

    fn combo(&mut self, id: i32, label: &str, items: &[&str]) {
        self.label(label);
        let style = WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL;
        let combo = self.control(w!("COMBOBOX"), "", style, id, (MARGIN, self.y, COMBO_WIDTH, 240), false);
        for item in items {
            let text = HSTRING::from(*item);
            unsafe {
                SendMessageW(combo, CB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
            }
        }
        self.y += 38;
    }
}

fn item(hwnd: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id) }.unwrap_or_default()
}

fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe { SendMessageW(item(hwnd, id), BM_GETCHECK, None, None) }.0 == BST_CHECKED.0 as isize
}

fn set_checked(hwnd: HWND, id: i32, on: bool) {
    let state = if on { BST_CHECKED } else { BST_UNCHECKED };
    unsafe {
        SendMessageW(item(hwnd, id), BM_SETCHECK, Some(WPARAM(state.0 as usize)), None);
    }
}

fn selection(hwnd: HWND, id: i32) -> usize {
    unsafe { SendMessageW(item(hwnd, id), CB_GETCURSEL, None, None) }.0.max(0) as usize
}

fn select(hwnd: HWND, id: i32, index: usize) {
    unsafe {
        SendMessageW(item(hwnd, id), CB_SETCURSEL, Some(WPARAM(index)), None);
    }
}

/// Microsoft shows one auto-finalize option whose value belongs to the
/// selected input mode.
fn auto_finalize(config: &Config) -> bool {
    if config.pinyin_mix {
        config.auto_finalize_for_mix
    } else {
        config.auto_finalize
    }
}

fn show_config(hwnd: HWND, config: &Config) {
    select(hwnd, ID_DEFAULT_MODE, config.default_english as usize);
    select(hwnd, ID_INPUT_MODE, config.pinyin_mix as usize);
    set_checked(hwnd, ID_AUTO_FINALIZE, auto_finalize(config));
    let enter = ENTER_ACTIONS.iter().position(|a| *a == config.enter_action).unwrap_or(2);
    select(hwnd, ID_ENTER, enter);
    set_checked(hwnd, ID_PINYIN_CAND_CODE, config.pinyin_cand_code);
    set_checked(hwnd, ID_WUBI_CAND_PINYIN, config.wubi_cand_pinyin);
    set_checked(hwnd, ID_DIGIT_PUNCT, config.digit_punct);
    set_checked(hwnd, ID_PUNCT_KEY, config.punct_key);
    set_checked(hwnd, ID_SHAPE_KEY, config.shape_key);
    select(hwnd, ID_CANDIDATES, (config.max_candidates - MIN_CANDIDATES) as usize);
    set_checked(hwnd, ID_EMOJI, config.emoji_button);
}

fn build(hwnd: HWND) -> i32 {
    let scale = unsafe {
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        ReleaseDC(None, hdc);
        if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
    };
    let font = |weight: i32| unsafe {
        CreateFontW(
            -(15.0 * scale).round() as i32, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0,
            w!("Microsoft YaHei UI"),
        )
    };
    let mut ui = Layout { parent: hwnd, scale, font: font(FW_NORMAL.0 as i32), bold: font(FW_BOLD.0 as i32), y: 6 };

    ui.header("常规");
    ui.combo(ID_DEFAULT_MODE, "选择输入法默认模式", &["中文", "英语"]);
    ui.combo(ID_INPUT_MODE, "选择输入模式", &["五笔输入", "五笔拼音混输"]);
    ui.check(ID_AUTO_FINALIZE, "如果候选项是唯一与 4 字母编码匹配的候选项，则自动完成该候选项");
    ui.combo(ID_ENTER, "Enter 键", &["上屏五笔编码", "清除五笔编码", "上屏候选项"]);
    ui.check(ID_PINYIN_CAND_CODE, "显示拼音候选项的五笔编码");
    ui.check(ID_WUBI_CAND_PINYIN, "显示五笔候选项的拼音");
    ui.check(ID_DIGIT_PUNCT, "在数字字符串中输入时，自动调整句点和冒号");

    ui.header("按键");
    ui.check(ID_PUNCT_KEY, "中/英文标点切换：Ctrl + 句点");
    ui.check(ID_SHAPE_KEY, "全/半角切换：Shift + 空格");

    ui.header("外观");
    let counts: Vec<String> = (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT).map(|n| n.to_string()).collect();
    let counts: Vec<&str> = counts.iter().map(String::as_str).collect();
    ui.combo(ID_CANDIDATES, "候选词数", &counts);
    ui.check(ID_EMOJI, "显示表情及符号面板按钮");

    ui.header("还原输入法默认设置");
    ui.label("这将还原为输入法的默认设置");
    ui.y += 4;
    let button = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
    ui.control(w!("BUTTON"), "还原", button, ID_RESTORE, (MARGIN, ui.y, 100, 30), false);
    ui.y += 44;
    ui.label("更改后，回到正在打字的程序即可生效。");
    ui.y += MARGIN - 10;

    CONFIG.with(|config| show_config(hwnd, &config.borrow()));
    ui.px(ui.y)
}

fn on_command(hwnd: HWND, id: i32, code: u32) {
    let changed = CONFIG.with(|config| {
        let mut config = config.borrow_mut();
        let picked = code == CBN_SELCHANGE;
        let clicked = code == BN_CLICKED;
        match id {
            ID_DEFAULT_MODE if picked => config.default_english = selection(hwnd, id) == 1,
            ID_INPUT_MODE if picked => {
                config.pinyin_mix = selection(hwnd, id) == 1;
                set_checked(hwnd, ID_AUTO_FINALIZE, auto_finalize(&config));
            }
            ID_AUTO_FINALIZE if clicked => {
                let on = checked(hwnd, id);
                if config.pinyin_mix {
                    config.auto_finalize_for_mix = on;
                } else {
                    config.auto_finalize = on;
                }
            }
            ID_ENTER if picked => {
                config.enter_action = ENTER_ACTIONS[selection(hwnd, id).min(ENTER_ACTIONS.len() - 1)];
            }
            ID_PINYIN_CAND_CODE if clicked => config.pinyin_cand_code = checked(hwnd, id),
            ID_WUBI_CAND_PINYIN if clicked => config.wubi_cand_pinyin = checked(hwnd, id),
            ID_DIGIT_PUNCT if clicked => config.digit_punct = checked(hwnd, id),
            ID_PUNCT_KEY if clicked => config.punct_key = checked(hwnd, id),
            ID_SHAPE_KEY if clicked => config.shape_key = checked(hwnd, id),
            ID_CANDIDATES if picked => {
                config.max_candidates = (MIN_CANDIDATES + selection(hwnd, id) as u32).min(MAX_CANDIDATES_LIMIT);
            }
            ID_EMOJI if clicked => config.emoji_button = checked(hwnd, id),
            ID_RESTORE if clicked => {
                let answer = unsafe {
                    MessageBoxW(
                        Some(hwnd),
                        &HSTRING::from("这将还原为输入法的默认设置"),
                        &HSTRING::from("还原输入法默认设置"),
                        MB_OKCANCEL | MB_ICONQUESTION,
                    )
                };
                if answer != IDOK {
                    return None;
                }
                *config = Config::default();
                show_config(hwnd, &config);
            }
            _ => return None,
        }
        Some(config.clone())
    });
    if let Some(config) = changed {
        if !save(&config) {
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    &HSTRING::from("无法保存设置。"),
                    &HSTRING::from(TITLE),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            on_command(hwnd, id, code);
            LRESULT(0)
        }
        // Labels and check boxes on the window background colour.
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetBkMode(HDC(wparam.0 as *mut c_void), TRANSPARENT);
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDPIAware();
        // One window: a second start brings the first to the front.
        if let Ok(existing) = FindWindowW(CLASS_NAME, PCWSTR::null()) {
            if !existing.is_invalid() {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
    }
    CONFIG.with(|config| *config.borrow_mut() = Config::from_values(read_dword));
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(module.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            &HSTRING::from(TITLE),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            None,
            None,
            Some(HINSTANCE(module.0)),
            None,
        ) else {
            return;
        };
        let height = build(hwnd);
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY).max(96);
        ReleaseDC(None, hdc);
        let mut rect = RECT { left: 0, top: 0, right: WIDTH * dpi / 96, bottom: height };
        let _ = AdjustWindowRect(&mut rect, style, false);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // Tab moves between the controls.
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
