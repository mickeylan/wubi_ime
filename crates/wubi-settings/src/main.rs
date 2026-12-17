//! Settings window of the Wubi replica. Labels follow the Microsoft Wubi
//! settings page for the options the replica implements; every change is
//! saved at once to `HKCU\Software\WubiIME\Settings` and takes effect when the
//! user returns to the application they type in.

#![windows_subsystem = "windows"]

mod ai_center;
mod command_editor;
mod editor;
mod english_editor;
mod icon;
mod model_center;
mod theme;
mod ui;
mod user_tables;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Component, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use theme::ThemeMode;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DrawTextW, GetDC, GetDeviceCaps, GetMonitorInfoW, GetSysColorBrush, InvalidateRect,
    MonitorFromWindow, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, COLOR_WINDOW,
    DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, HDC, HFONT, LOGPIXELSY, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OPAQUE, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, SetScrollInfo, BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, HKCOMB_A,
    HKCOMB_NONE, HKCOMB_S, HKCOMB_SA, HKM_GETHOTKEY, HKM_SETHOTKEY, HKM_SETRULES, HOTKEYF_ALT,
    HOTKEYF_CONTROL, HOTKEYF_SHIFT, HOTKEY_CLASSW, ICC_HOTKEY_CLASS, ICC_TAB_CLASSES,
    INITCOMMONCONTROLSEX, NMHDR, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, TCIF_TEXT, TCITEMW,
    TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE, TCS_MULTILINE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, BROWSEINFOW, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS, SHBrowseForFolderW, SHGetPathFromIDListW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetAncestor,
    GetClassNameW, GetClientRect, GetDlgCtrlID, GetDlgItem, GetMessageW, GetScrollInfo,
    GetSystemMetrics, GetWindowRect, IsDialogMessageW, LoadCursorW, MessageBoxW, PostMessageW,
    PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetProcessDPIAware, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, UnregisterClassW, BM_GETCHECK, BM_SETCHECK,
    BN_CLICKED, BS_AUTOCHECKBOX, BS_GROUPBOX, BS_OWNERDRAW, CBN_SELCHANGE, CBS_DROPDOWNLIST,
    CB_ADDSTRING, CB_GETCURSEL, CB_GETDROPPEDSTATE, CB_SETCURSEL, CW_USEDEFAULT, EN_CHANGE,
    ES_AUTOHSCROLL, ES_READONLY, GA_PARENT, GET_ANCESTOR_FLAGS, HMENU, HWND_BOTTOM, HWND_TOP,
    IDC_ARROW, IDOK, IsWindow,
    KillTimer, SetTimer, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK,
    MB_OKCANCEL, MSG, SB_BOTTOM,
    SB_HORZ, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
    SB_TOP, SB_VERT, SCROLLBAR_COMMAND, SCROLLINFO, SIF_DISABLENOSCROLL, SIF_PAGE, SIF_POS,
    SIF_RANGE, SIF_TRACKPOS, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER,
    SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WHEEL_DELTA, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_DRAWITEM, WM_ERASEBKGND, WM_HSCROLL, WM_KEYDOWN, WM_MOUSEWHEEL, WM_NEXTDLGCTL, WM_NOTIFY,
    WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED, WM_TIMER, WM_VSCROLL,
    WNDCLASSEXW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_CONTROLPARENT,
    WS_HSCROLL, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use wubi_ai_proto::{ErrorCode, ManageAction, Purpose, Response, StatusSnapshot};
use wubi_ime_core::config::{
    valid_global_hotkey, valid_hotkey, Config, AI_IDLE_SECONDS_VALUES, AI_MODEL_PATH,
    DEFAULT_AI_MODEL, HOTKEY_ALT, HOTKEY_CTRL, HOTKEY_SHIFT, KEY, MAX_CANDIDATES_LIMIT,
    MIN_CANDIDATES,
};
use wubi_ime_core::{CandidateOrder, EnterAction};
const ID_ORDER: i32 = 117;
const ID_FIFTH: i32 = 118;
const ID_GROUP: i32 = 119;
const ID_DEDUP: i32 = 120;
const ID_ASSOCIATION: i32 = 121;
const ID_ASSOCIATION_CHAIN: i32 = 122;
const ID_ASSOCIATION_LEARN: i32 = 123;
const ID_ASSOCIATION_SINGLE: i32 = 124;
const ID_ASSOCIATION_SIZE: i32 = 125;
const ID_ASSOCIATION_CLEAR: i32 = 126;
const ID_AI_ENABLE: i32 = 127;
const ID_AI_MODEL: i32 = 128;
const ID_AI_BROWSE: i32 = 129;
const ID_AI_STATE: i32 = 130;
const ID_AI_TRANSLATE_KEY: i32 = 131;
const ID_AI_HOTKEY_ENABLE: i32 = 132;
const ID_AI_CPU_ONLY: i32 = 133;
const ID_AI_RELEASE: i32 = 134;
const ID_AI_COMMANDS: i32 = 135;
const ID_AI_GENERAL_MODEL: i32 = 136;
const ID_AI_GENERAL_BROWSE: i32 = 137;
const AI_GENERAL_MODEL_PATH: &str = "AiGeneralModelPath";
const AI_OCR_MODEL_PATH: &str = "AiOcrModelPath";
const AI_OCR_PROJECTOR_PATH: &str = "AiOcrProjectorPath";
const AI_VISION_PROJECTOR_PATH: &str = "AiVisionProjectorPath";
const ID_AI_OCR_MODEL: i32 = 138;
const ID_AI_OCR_MODEL_BROWSE: i32 = 139;
const ID_AI_OCR_PROJECTOR: i32 = 140;
const ID_AI_OCR_PROJECTOR_BROWSE: i32 = 141;
const ID_SCREEN_OCR: i32 = 142;
const ID_SCREEN_TRANSLATE: i32 = 143;
const ID_SCREEN_TABLE: i32 = 144;
const ID_SCREEN_HOTKEY: i32 = 145;
const ID_SCREEN_AUTOSAVE: i32 = 215;
const ID_SCREEN_AUTOSAVE_DIR: i32 = 216;
const ID_SCREEN_AUTOSAVE_BROWSE: i32 = 217;
const ID_SCREEN_AUTOSAVE_STATE: i32 = 218;
const SCREENSHOT_AUTOSAVE: &str = "ScreenshotAutosave";
const SCREENSHOT_AUTOSAVE_DIR: &str = "ScreenshotAutosaveDir";
const DRIVE_REMOTE: u32 = 4;
const ID_AI_VISION_PROJECTOR: i32 = 146;
const ID_AI_VISION_PROJECTOR_BROWSE: i32 = 147;
const ID_ENGLISH_ENABLE: i32 = 148;
const ID_ENGLISH_RAW: i32 = 149;
const ID_ENGLISH_CANDIDATES: i32 = 150;
const ID_ENGLISH_PROTECT: i32 = 151;
const ID_ENGLISH_LEARN: i32 = 152;
const ID_ENGLISH_SPACE: i32 = 153;
const ID_ENGLISH_CASE: i32 = 154;
const ID_ENGLISH_MODE: i32 = 155;
const ID_ENGLISH_EDIT: i32 = 156;
const ID_ENGLISH_IMPORT: i32 = 157;
const ID_ENGLISH_EXPORT: i32 = 158;
const ID_ENGLISH_CLEAR: i32 = 159;
const ID_AI_PROBE: i32 = 162;
const ID_AI_PROBE_STATE: i32 = 163;
const ID_AI_META_TRANSLATION: i32 = 164;
const ID_AI_META_GENERAL: i32 = 165;
const ID_AI_META_OCR: i32 = 166;
const ID_AI_META_VISION: i32 = 167;
const ID_AI_IDLE: i32 = 174;
const ID_AI_STATUS_TRANSLATION: i32 = 175;
const ID_AI_STATUS_GENERAL: i32 = 176;
const ID_AI_STATUS_OCR: i32 = 177;
const ID_AI_STATUS_VISION: i32 = 178;
const ID_AI_STATUS_MEMORY: i32 = 179;
const ID_AI_STATUS_STATE: i32 = 180;
const ID_AI_MANAGE_STATE: i32 = 181;
const ID_AI_REFRESH: i32 = 182;
const ID_AI_LOAD_TRANSLATION: i32 = 183;
const ID_AI_LOAD_GENERAL: i32 = 184;
const ID_AI_LOAD_OCR: i32 = 185;
const ID_AI_LOAD_VISION: i32 = 186;
const ID_AI_UNLOAD_TRANSLATION: i32 = 187;
const ID_AI_UNLOAD_GENERAL: i32 = 188;
const ID_AI_UNLOAD_OCR: i32 = 189;
const ID_AI_UNLOAD_VISION: i32 = 190;
const ID_AI_TEST_TRANSLATION: i32 = 191;
const ID_AI_TEST_GENERAL: i32 = 192;
const ID_AI_TEST_OCR: i32 = 193;
const ID_AI_TEST_VISION: i32 = 194;
const ID_AI_HYMT_BOS: i32 = 195;
const ID_AI_HYMT_USER: i32 = 196;
const ID_AI_HYMT_ASSISTANT: i32 = 197;
const ID_AI_HYMT_SAVE: i32 = 198;
const ID_AI_HYMT_RESET: i32 = 199;
const ID_AI_HYMT_STATE: i32 = 200;
const AI_HYMT_BOS: &str = "AiHyMtBosMarker";
const AI_HYMT_USER: &str = "AiHyMtUserMarker";
const AI_HYMT_ASSISTANT: &str = "AiHyMtAssistantMarker";

const AI_STATUS_TIMER: usize = 1;
const AI_STATUS_INTERVAL_MS: u32 = 3_000;
const WM_AI_PROBE_DONE: u32 = 0x8000 + 1;
const WM_AI_STATUS_DONE: u32 = 0x8000 + 2;
const WM_AI_MANAGE_DONE: u32 = 0x8000 + 3;

const CLASS_NAME: PCWSTR = w!("WubiReplicaSettings");
const TITLE: &str = "牧龙五笔 设置";
const THEME_VALUE: &str = "SettingsTheme";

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
const ID_TABLE_BACKUP: i32 = 113;
const ID_TABLE_RESTORE: i32 = 114;
const ID_TABLE_RESET: i32 = 115;
const ID_TABLE_MANAGE: i32 = 116;

/// Secondary text: explanatory lines, card hints and the AI state line.
const ID_MUTED: i32 = 160;
const ID_HINT: i32 = 161;

const ID_TABS: i32 = 301;
const ID_VIEWPORT: i32 = 302;
const ID_THEME: i32 = 307;
const SECTIONS: [&str; 8] = [
    "常规",
    "按键",
    "外观",
    "词语联想",
    "AI 功能",
    "AI 指令",
    "截图识别",
    "码表与还原",
];

/// Logical pixels; the viewport scrolls only the selected category on small screens.
const VIEW_WIDTH: i32 = 656;
const WIDTH: i32 = VIEW_WIDTH + 48;
const PAGE_MARGIN: i32 = 12;
const CARD_WIDTH: i32 = VIEW_WIDTH - 2 * PAGE_MARGIN;
const CARD_PAD: i32 = 18;
const CARD_X: i32 = PAGE_MARGIN;
const INNER_X: i32 = CARD_X + CARD_PAD;
const INNER_WIDTH: i32 = CARD_WIDTH - 2 * CARD_PAD;
const PAGE_TOP: i32 = 12;
const CARD_HEADER: i32 = 54;
const CARD_BOTTOM: i32 = 18;
const COMBO_WIDTH: i32 = 220;

/// `SS_RIGHT` from winuser.h; the bindings omit this static style.
const SS_RIGHT_STYLE: i32 = 0x0000_0002;

/// Same order as [`AI_IDLE_SECONDS_VALUES`]; the stored value is the seconds.
const AI_IDLE_LABELS: [&str; 6] = [
    "不自动释放（0）",
    "30 秒",
    "60 秒（默认）",
    "120 秒",
    "300 秒",
    "600 秒",
];

/// Enter key choices in list order: Microsoft's two, then the replica's.
const ENTER_ACTIONS: [EnterAction; 3] = [
    EnterAction::CommitRaw,
    EnterAction::Clear,
    EnterAction::CommitTopCandidate,
];

/// One laid-out child, kept in page coordinates: scrolling only has to
/// subtract the offset instead of asking Windows where the control is.
#[derive(Clone, Copy)]
struct Child {
    hwnd: HWND,
    x: i32,
    y: i32,
    height: i32,
    width: i32,
    section: usize,
    /// Placed with `WS_TABSTOP`, in layout order.
    tab: bool,
}

/// One rounded group card; `y` and `height` are page pixels.
#[derive(Clone, Copy)]
struct Card {
    y: i32,
    height: i32,
    anchor: usize,
}

/// The page behind the native vertical scroll bar.
#[derive(Default)]
struct Page {
    children: Vec<Child>,
    cards: Vec<Card>,
    /// Height of everything placed by `Layout`, in pixels.
    content: i32,
    /// How far the page is scrolled up.
    offset: i32,
    /// One wheel notch, in pixels.
    line: i32,
    /// Empty border kept around a control that is scrolled into view.
    margin: i32,
    /// Card geometry in physical pixels.
    card_x: i32,
    card_width: i32,
    width: i32,
    x_offset: i32,
}

#[derive(Default)]
struct TabState {
    tab: HWND,
    viewport: HWND,
    theme: HWND,
    scale: f32,
}

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
    static TABS: RefCell<TabState> = RefCell::new(TabState::default());
    static FOCUS: Cell<isize> = const { Cell::new(0) };
    static ACTIVE: Cell<usize> = const { Cell::new(0) };
    static THEME_MODE: Cell<ThemeMode> = const { Cell::new(ThemeMode::System) };
    // UI notification tests capture saves in memory, never in the user's registry.
    #[cfg(test)]
    static TEST_SAVES: RefCell<Vec<Config>> = const { RefCell::new(Vec::new()) };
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

fn read_string(name: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.trim().is_empty())
}

fn save_string(name: &str, value: &str) -> bool {
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr() as *const c_void),
            (wide.len() * 2) as u32,
        )
        .is_ok()
    }
}

fn save_dword(name: &str, value: u32) -> bool {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            REG_DWORD.0,
            Some(&value as *const u32 as *const c_void),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    }
}

fn model_path() -> String {
    read_string(AI_MODEL_PATH).unwrap_or_else(|| DEFAULT_AI_MODEL.to_owned())
}

/// Config hotkey (`HOTKEY_*` | VK) to the hot key control's value.
fn to_hotkey_control(key: u32) -> usize {
    let mut mods = 0;
    if key & HOTKEY_CTRL != 0 {
        mods |= HOTKEYF_CONTROL;
    }
    if key & HOTKEY_SHIFT != 0 {
        mods |= HOTKEYF_SHIFT;
    }
    if key & HOTKEY_ALT != 0 {
        mods |= HOTKEYF_ALT;
    }
    ((key & 0xFF) | mods << 8) as usize
}

fn from_hotkey_control(value: usize) -> u32 {
    let (vk, mods) = (value as u32 & 0xFF, (value as u32 >> 8) & 0xFF);
    let mut key = vk;
    if mods & HOTKEYF_CONTROL != 0 {
        key |= HOTKEY_CTRL;
    }
    if mods & HOTKEYF_SHIFT != 0 {
        key |= HOTKEY_SHIFT;
    }
    if mods & HOTKEYF_ALT != 0 {
        key |= HOTKEY_ALT;
    }
    key
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_default()
}

/// One line on the installed AI parts, the model file and the compute mode.
fn ai_state(model: &str, cpu_only: bool) -> String {
    let dir = exe_dir();
    if !dir.join("wubi-ai.exe").is_file() {
        return "未安装 AI 组件".into();
    }
    let model = if std::path::Path::new(model).is_file() {
        "模型文件可用"
    } else {
        "找不到模型文件"
    };
    let gpu = if cpu_only {
        "纯 CPU 模式"
    } else if dir.join("ggml-cuda.dll").is_file() && dir.join("cudart64_12.dll").is_file() {
        "已安装 GPU 加速包"
    } else {
        "未安装 GPU 加速包（使用 CPU，较慢）"
    };
    format!("{model}；{gpu}")
}

/// Starts `wubi-ai.exe` when AI features are on and it is not running yet, so
/// a change takes effect without signing out. A second copy exits by itself.
fn ensure_ai_running(enabled: bool) {
    if !enabled {
        return;
    }
    let running = wubi_ai_proto::win::call(
        wubi_ai_proto::Request::Ping,
        std::time::Duration::from_secs(2),
    )
    .is_ok();
    let exe = exe_dir().join("wubi-ai.exe");
    if !running && exe.is_file() {
        let _ = std::process::Command::new(exe).spawn();
    }
}

/// Frees the loaded model on request. The server then stays idle until the
/// next translation, so this is a deliberate one-shot release.
fn release_model(hwnd: HWND) {
    let (text, warning) = match wubi_ai_proto::win::call(
        wubi_ai_proto::Request::Release,
        std::time::Duration::from_secs(10),
    ) {
        Ok(Response::Released { .. }) => ("已释放模型内存和显存。下次翻译时重新加载。", false),
        Ok(Response::Error {
            code: ErrorCode::Busy | ErrorCode::Loading,
            ..
        }) => ("正在翻译或加载模型，请稍后再试。", true),
        Ok(Response::Error { .. }) => ("释放失败，请稍后重试。", true),
        Ok(_) => ("本地翻译服务返回了意外响应，请重启后重试。", true),
        Err(_) => ("本地翻译服务未运行，没有可释放的模型。", false),
    };
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_AI_STATE), &HSTRING::from(text));
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            &HSTRING::from(TITLE),
            MB_OK
                | if warning {
                    MB_ICONWARNING
                } else {
                    MB_ICONINFORMATION
                },
        );
    }
}

/// Writes every option; false when any value could not be written.
fn save(config: &Config) -> bool {
    #[cfg(test)]
    {
        TEST_SAVES.with(|saves| saves.borrow_mut().push(config.clone()));
        true
    }
    #[cfg(not(test))]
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
    fonts: ui::Fonts,
    y: i32,
    children: Vec<Child>,
    cards: Vec<Card>,
    card_top: i32,
    anchor: usize,
}

impl Layout {
    fn new(parent: HWND, scale: f32, fonts: ui::Fonts) -> Self {
        Self {
            parent,
            scale,
            fonts,
            y: PAGE_TOP,
            children: Vec::new(),
            cards: Vec::new(),
            card_top: PAGE_TOP,
            anchor: 0,
        }
    }

    fn px(&self, value: i32) -> i32 {
        (value as f32 * self.scale).round() as i32
    }

    fn control(
        &mut self,
        class: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        id: i32,
        rect: (i32, i32, i32, i32),
        font: HFONT,
    ) -> HWND {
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
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            // The page owns the wheel, so spinning it over a control must not
            // reach that control: a combo box would change its selection.
            let _ = SetWindowSubclass(hwnd, Some(wheel_to_page), 1, 0);
        }
        // A combo box is created with the height of its open list, so ask the
        // control how tall it really is on the page.
        let mut rect = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
        let height = if rect.bottom > rect.top {
            rect.bottom - rect.top
        } else {
            self.px(height)
        };
        self.children.push(Child {
            hwnd,
            x: self.px(x),
            y: self.px(y),
            height,
            width: self.px(width),
            section: self.anchor,
            tab: style.0 & WS_TABSTOP.0 != 0,
        });
        hwnd
    }

    /// Opens a rounded group card with a section title and an optional hint.
    fn begin_card(&mut self, title: &str, hint: &str, anchor: usize) {
        self.y = PAGE_TOP;
        self.card_top = self.y;
        self.anchor = anchor;
        self.control(
            w!("STATIC"),
            title,
            WINDOW_STYLE(0),
            0,
            (INNER_X, self.card_top + 15, 360, 26),
            self.fonts.section,
        );
        if !hint.is_empty() {
            self.control(
                w!("STATIC"),
                hint,
                WINDOW_STYLE(SS_RIGHT_STYLE as u32),
                ID_HINT,
                (INNER_X + INNER_WIDTH - 300, self.card_top + 18, 300, 20),
                self.fonts.small,
            );
        }
        self.y = self.card_top + CARD_HEADER;
    }

    fn end_card(&mut self) {
        let height = self.y - self.card_top + CARD_BOTTOM;
        self.cards.push(Card {
            y: self.px(self.card_top),
            height: self.px(height),
            anchor: self.anchor,
        });
        self.y = self.card_top + height;
    }

    /// A muted explanatory line inside the current card.
    fn label(&mut self, text: &str) {
        // Use the actual font to wrap explanatory text instead of truncating it.
        let mut measured = RECT {
            right: self.px(INNER_WIDTH),
            ..Default::default()
        };
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let dc = GetDC(Some(self.parent));
            let old = SelectObject(dc, self.fonts.small.into());
            DrawTextW(
                dc,
                &mut wide,
                &mut measured,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(self.parent), dc);
        }
        let height = ((measured.bottom as f32 / self.scale).ceil() as i32).max(18);
        self.control(
            w!("STATIC"),
            text,
            WINDOW_STYLE(0),
            ID_MUTED,
            (INNER_X, self.y, INNER_WIDTH, height),
            self.fonts.small,
        );
        self.y += height + 4;
    }

    fn check(&mut self, id: i32, text: &str) {
        let style = WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP;
        self.control(
            w!("BUTTON"),
            text,
            style,
            id,
            (INNER_X, self.y, INNER_WIDTH, 24),
            self.fonts.body,
        );
        self.y += 30;
    }

    fn combo(&mut self, id: i32, label: &str, items: &[&str]) {
        self.control(
            w!("STATIC"),
            label,
            WINDOW_STYLE(0),
            0,
            (INNER_X, self.y + 3, 240, 22),
            self.fonts.body,
        );
        let style = WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL;
        let combo = self.control(
            w!("COMBOBOX"),
            "",
            style,
            id,
            (INNER_X + 250, self.y, COMBO_WIDTH, 240),
            self.fonts.body,
        );
        for item in items {
            let text = HSTRING::from(*item);
            unsafe {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    None,
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
        }
        self.y += 40;
    }

    /// A hot key control; Ctrl is added when the user presses no modifier.
    fn hotkey(&mut self, id: i32, label: &str) {
        self.control(
            w!("STATIC"),
            label,
            WINDOW_STYLE(0),
            0,
            (INNER_X, self.y + 3, 240, 22),
            self.fonts.body,
        );
        let control = self.control(
            HOTKEY_CLASSW,
            "",
            WS_TABSTOP | WS_BORDER,
            id,
            (INNER_X + 250, self.y, COMBO_WIDTH, 26),
            self.fonts.body,
        );
        let invalid = HKCOMB_NONE | HKCOMB_S | HKCOMB_A | HKCOMB_SA;
        unsafe {
            SendMessageW(
                control,
                HKM_SETRULES,
                Some(WPARAM(invalid as usize)),
                Some(LPARAM(HOTKEYF_CONTROL as isize)),
            );
        }
        self.y += 40;
    }

    fn button(&mut self, id: i32, text: &str, rect: (i32, i32, i32, i32)) {
        let style = WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP;
        self.control(w!("BUTTON"), text, style, id, rect, self.fonts.body_bold);
    }
}

/// Child windows forward the wheel to the page. A combo box handles it itself
/// and would silently change the selected value, so it is never asked; an open
/// drop list keeps its own scrolling.
unsafe extern "system" fn wheel_to_page(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let dropped = SendMessageW(hwnd, CB_GETDROPPEDSTATE, None, None).0 != 0;
        let parent = GetAncestor(hwnd, GA_PARENT);
        if !dropped && !parent.is_invalid() {
            SendMessageW(parent, WM_MOUSEWHEEL, Some(wparam), Some(lparam));
            return LRESULT(0);
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn page_height(hwnd: HWND) -> i32 {
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(viewport(hwnd), &mut rect) };
    rect.bottom.max(0)
}

/// How far the page can still scroll; zero when everything already fits.
fn scroll_limit(hwnd: HWND) -> i32 {
    let content = PAGE.with(|page| page.borrow().content);
    (content - page_height(hwnd)).max(0)
}

/// Publishes the range and the page height to the native scroll bar.
fn update_scrollbar(hwnd: HWND) -> i32 {
    let page_height = page_height(hwnd);
    let (content, offset) = PAGE.with(|page| {
        let page = page.borrow();
        (page.content, page.offset)
    });
    let limit = (content - page_height).max(0);
    let offset = offset.clamp(0, limit);
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMin: 0,
        nMax: content.max(1) - 1,
        nPage: page_height.max(0) as u32,
        nPos: offset,
        ..Default::default()
    };
    let _ = unsafe { SetScrollInfo(viewport(hwnd), SB_VERT, &info, true) };
    offset
}

/// Scrolls the page so that `target` is the first visible row.
fn scroll_to(hwnd: HWND, target: i32) {
    let target = target.clamp(0, scroll_limit(hwnd));
    let moved = PAGE.with(|page| {
        let mut page = page.borrow_mut();
        if page.offset == target {
            return false;
        }
        page.offset = target;
        for child in page
            .children
            .iter()
            .filter(|child| child.section == ACTIVE.with(Cell::get))
        {
            let _ = unsafe {
                SetWindowPos(
                    child.hwnd,
                    None,
                    child.x - page.x_offset,
                    child.y - target,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
        true
    });
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        nPos: target,
        ..Default::default()
    };
    let _ = unsafe { SetScrollInfo(viewport(hwnd), SB_VERT, &info, true) };
    if moved {
        // Only the uncovered strip needs erasing; WS_CLIPCHILDREN keeps the
        // controls themselves from being painted over.
        let _ = unsafe { InvalidateRect(Some(viewport(hwnd)), None, true) };
    }
}

fn viewport(hwnd: HWND) -> HWND {
    let page = TABS.with(|tabs| tabs.borrow().viewport);
    if page.is_invalid() {
        hwnd
    } else {
        page
    }
}

/// Retain controls: switching categories cannot lose state or send setting changes.
/// Hidden categories never enter the focus walk.
fn select_section(hwnd: HWND, index: usize) {
    if index >= SECTIONS.len() {
        return;
    }
    let (children, content) = PAGE.with(|page| {
        let mut page = page.borrow_mut();
        let Some(card) = page.cards.get(index).copied() else {
            return (Vec::new(), 0);
        };
        page.content = card.y + card.height + page.margin;
        page.offset = 0;
        page.x_offset = 0;
        (page.children.clone(), page.content)
    });
    if content == 0 {
        return;
    }
    ACTIVE.with(|active| active.set(index));
    // Poll only while the AI page is visible. Leaving the page invalidates an
    // in-flight answer so it cannot repaint a hidden page later.
    if index == AI_SECTION {
        start_status_timer(hwnd);
        refresh_status(hwnd);
    } else {
        stop_status_timer(hwnd);
        status_generation().fetch_add(1, Ordering::AcqRel);
    }
    let tab = TABS.with(|tabs| tabs.borrow().tab);
    unsafe {
        if SendMessageW(tab, TCM_GETCURSEL, None, None).0 != index as isize {
            SendMessageW(tab, TCM_SETCURSEL, Some(WPARAM(index)), None);
        }
    }
    let focus = unsafe { GetFocus() };
    if children
        .iter()
        .any(|child| child.hwnd == focus && child.section != index)
    {
        let _ = unsafe { SetFocus(Some(tab)) };
    }
    for child in children {
        unsafe {
            if child.section == index {
                let _ = SetWindowPos(
                    child.hwnd,
                    None,
                    child.x,
                    child.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = ShowWindow(
                child.hwnd,
                if child.section == index {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            );
        }
    }
    update_scrollbar(hwnd);
    scroll_horizontal(hwnd, 0);
    FOCUS.with(|focus| focus.set(0));
    ui::invalidate(viewport(hwnd));
}

fn scroll_horizontal(hwnd: HWND, target: i32) {
    let host = viewport(hwnd);
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(host, &mut rect) };
    let (children, offset, width) = PAGE.with(|page| {
        let page = page.borrow();
        (page.children.clone(), page.offset, page.width)
    });
    let target = target.clamp(0, (width - rect.right).max(0));
    PAGE.with(|page| page.borrow_mut().x_offset = target);
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMax: width.max(1) - 1,
        nPage: rect.right.max(0) as u32,
        nPos: target,
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(host, SB_HORZ, &info, true);
    }
    for child in children
        .iter()
        .filter(|child| child.section == ACTIVE.with(Cell::get))
    {
        let _ = unsafe {
            SetWindowPos(
                child.hwnd,
                None,
                child.x - target,
                child.y - offset,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
    ui::invalidate(host);
}

fn on_hscroll(hwnd: HWND, code: SCROLLBAR_COMMAND) {
    let offset = PAGE.with(|page| page.borrow().x_offset);
    let line = PAGE.with(|page| page.borrow().line).max(1);
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(viewport(hwnd), &mut rect) };
    let target = match code {
        c if c == SB_LINEUP => offset - line,
        c if c == SB_LINEDOWN => offset + line,
        c if c == SB_PAGEUP => offset - rect.right,
        c if c == SB_PAGEDOWN => offset + rect.right,
        c if c == SB_TOP => 0,
        c if c == SB_BOTTOM => i32::MAX,
        c if c == SB_THUMBTRACK || c == SB_THUMBPOSITION => {
            let mut info = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            let _ = unsafe { GetScrollInfo(viewport(hwnd), SB_HORZ, &mut info) };
            info.nTrackPos
        }
        _ => return,
    };
    scroll_horizontal(hwnd, target);
}

fn scroll_by(hwnd: HWND, delta: i32) {
    let offset = PAGE.with(|page| page.borrow().offset);
    scroll_to(hwnd, offset + delta);
}

fn on_wheel(hwnd: HWND, delta: i32) {
    let line = PAGE.with(|page| page.borrow().line);
    let notches = delta / WHEEL_DELTA as i32;
    if line > 0 && notches != 0 {
        scroll_by(hwnd, -notches * line);
    }
}

fn on_vscroll(hwnd: HWND, code: SCROLLBAR_COMMAND) {
    let line = PAGE.with(|page| page.borrow().line).max(1);
    let margin = PAGE.with(|page| page.borrow().margin);
    let page = (page_height(hwnd) - 2 * margin).max(line);
    match code {
        c if c == SB_LINEUP => scroll_by(hwnd, -line),
        c if c == SB_LINEDOWN => scroll_by(hwnd, line),
        c if c == SB_PAGEUP => scroll_by(hwnd, -page),
        c if c == SB_PAGEDOWN => scroll_by(hwnd, page),
        c if c == SB_TOP => scroll_to(hwnd, 0),
        c if c == SB_BOTTOM => scroll_to(hwnd, i32::MAX),
        // A 32-bit scroll bar keeps the drag position in the scroll info; the
        // 16-bit field of the message would saturate.
        c if c == SB_THUMBTRACK || c == SB_THUMBPOSITION => {
            let mut info = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            let _ = unsafe { GetScrollInfo(viewport(hwnd), SB_VERT, &mut info) };
            scroll_to(hwnd, info.nTrackPos);
        }
        _ => {}
    }
}

/// Scrolls just enough to show `child` with a small margin around it.
fn reveal(hwnd: HWND, child: HWND) {
    let (found, offset, margin) = PAGE.with(|page| {
        let page = page.borrow();
        (
            page.children
                .iter()
                .copied()
                .find(|c| c.hwnd == child && c.section == ACTIVE.with(Cell::get)),
            page.offset,
            page.margin,
        )
    });
    let Some(child) = found else {
        return;
    };
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(viewport(hwnd), &mut rect) };
    let x = PAGE.with(|page| page.borrow().x_offset);
    // An oversized field cannot fit both edges. Prefer its label/left edge;
    // the horizontal scrollbar still exposes the rest without focus oscillation.
    if child.width + 2 * margin > rect.right || child.x < x {
        scroll_horizontal(hwnd, child.x - margin);
    } else if child.x + child.width > x + rect.right {
        scroll_horizontal(hwnd, child.x + child.width - rect.right + margin);
    }
    let top = child.y - offset;
    let bottom = top + child.height;
    let page = page_height(hwnd);
    let target = if top < margin {
        child.y - margin
    } else if bottom > page - margin {
        child.y + child.height - page + margin
    } else {
        return;
    };
    scroll_to(hwnd, target);
}

/// Keeps the keyboard focus inside the page, so Tab never walks a control out
/// of sight. `IsDialogMessageW` moves the focus; this only follows it.
fn reveal_focused(hwnd: HWND) {
    let focus = unsafe { GetFocus() };
    if focus.is_invalid() {
        return;
    }
    let previous = FOCUS.with(|last| last.replace(focus.0 as isize));
    if previous == focus.0 as isize {
        return;
    }
    if unsafe { GetAncestor(focus, GA_PARENT) } != viewport(hwnd) {
        return;
    }
    reveal(hwnd, focus);
}

/// The tab stops of the scrolling page in layout order. A plain window class
/// has no dialog procedure, so `IsDialogMessageW` hands Tab to
/// `WM_NEXTDLGCTL` and expects the window to do this walk itself.
fn page_tab_stops() -> Vec<HWND> {
    PAGE.with(|page| {
        page.borrow()
            .children
            .iter()
            .filter(|child| child.tab && child.section == ACTIVE.with(Cell::get))
            .map(|child| child.hwnd)
            .collect()
    })
}

/// The native tab, the selected page's fields, then the persistent theme button.
fn tab_stops() -> Vec<HWND> {
    let (tab, theme) = TABS.with(|tabs| (tabs.borrow().tab, tabs.borrow().theme));
    let mut stops = vec![tab];
    stops.extend(page_tab_stops());
    stops.push(theme);
    stops.retain(|stop| !stop.is_invalid());
    stops
}

/// Handle main-window Tab only; native arrows and editor navigation remain native.
fn settings_key(hwnd: HWND, msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN || msg.wParam.0 != VK_TAB.0 as usize {
        return false;
    }
    let forward = unsafe { GetKeyState(VK_SHIFT.0 as i32) } >= 0;
    let control = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
    navigate_tab(hwnd, forward, control);
    true
}

fn navigate_tab(hwnd: HWND, forward: bool, control: bool) {
    if control {
        let current = ACTIVE.with(Cell::get);
        let next = (current + if forward { 1 } else { SECTIONS.len() - 1 }) % SECTIONS.len();
        select_section(hwnd, next);
        let tab = TABS.with(|tabs| tabs.borrow().tab);
        let _ = unsafe { SetFocus(Some(tab)) };
    } else {
        unsafe {
            SendMessageW(
                hwnd,
                WM_NEXTDLGCTL,
                Some(WPARAM((!forward) as usize)),
                Some(LPARAM(0)),
            );
        }
    }
}

/// The next (or previous) stop, wrapping at both ends. A control that is not a
/// tab stop enters the order at the edge in the direction of travel.
fn next_tab_stop(focus: HWND, forward: bool) -> Option<HWND> {
    let stops = tab_stops();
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
}

fn item(hwnd: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id) }
        .or_else(|_| unsafe { GetDlgItem(Some(viewport(hwnd)), id) })
        .unwrap_or_default()
}

fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe { SendMessageW(item(hwnd, id), BM_GETCHECK, None, None) }.0 == BST_CHECKED.0 as isize
}

fn set_checked(hwnd: HWND, id: i32, on: bool) {
    let state = if on { BST_CHECKED } else { BST_UNCHECKED };
    unsafe {
        SendMessageW(
            item(hwnd, id),
            BM_SETCHECK,
            Some(WPARAM(state.0 as usize)),
            None,
        );
    }
}

fn selection(hwnd: HWND, id: i32) -> usize {
    unsafe { SendMessageW(item(hwnd, id), CB_GETCURSEL, None, None) }
        .0
        .max(0) as usize
}

fn select(hwnd: HWND, id: i32, index: usize) {
    unsafe {
        SendMessageW(item(hwnd, id), CB_SETCURSEL, Some(WPARAM(index)), None);
    }
}

/// Microsoft shows one auto-finalize option whose value belongs to the
/// selected input mode.
fn auto_finalize(config: &Config) -> usize {
    let enabled = if config.pinyin_mix {
        config.auto_finalize_for_mix
    } else {
        config.auto_finalize
    };
    if !enabled {
        2
    } else {
        config.always_commit as usize
    }
}

/// Stored seconds to the combo index; an unknown value shows the default.
fn idle_index(seconds: u32) -> usize {
    AI_IDLE_SECONDS_VALUES
        .iter()
        .position(|value| *value == seconds)
        .unwrap_or(2)
}

fn show_config(hwnd: HWND, config: &Config) {
    select(hwnd, ID_DEFAULT_MODE, config.default_english as usize);
    select(hwnd, ID_INPUT_MODE, config.pinyin_mix as usize);
    select(hwnd, ID_AUTO_FINALIZE, auto_finalize(config));
    select(hwnd, ID_ORDER, config.order as usize);
    set_checked(hwnd, ID_FIFTH, config.fifth);
    set_checked(hwnd, ID_GROUP, config.group);
    set_checked(hwnd, ID_DEDUP, config.dedup);
    set_checked(hwnd, ID_ENGLISH_ENABLE, config.english_enabled);
    set_checked(hwnd, ID_ENGLISH_RAW, config.english_raw);
    set_checked(hwnd, ID_ENGLISH_CANDIDATES, config.english_candidates);
    set_checked(hwnd, ID_ENGLISH_PROTECT, config.english_protect);
    set_checked(hwnd, ID_ENGLISH_LEARN, config.english_learn);
    set_checked(hwnd, ID_ENGLISH_SPACE, config.english_space);
    set_checked(hwnd, ID_ENGLISH_CASE, config.english_case);
    select(hwnd, ID_ENGLISH_MODE, config.english_mode.min(2) as usize);
    let enter = ENTER_ACTIONS
        .iter()
        .position(|a| *a == config.enter_action)
        .unwrap_or(2);
    select(hwnd, ID_ENTER, enter);
    set_checked(hwnd, ID_PINYIN_CAND_CODE, config.pinyin_cand_code);
    set_checked(hwnd, ID_WUBI_CAND_PINYIN, config.wubi_cand_pinyin);
    set_checked(hwnd, ID_DIGIT_PUNCT, config.digit_punct);
    set_checked(hwnd, ID_PUNCT_KEY, config.punct_key);
    set_checked(hwnd, ID_SHAPE_KEY, config.shape_key);
    select(
        hwnd,
        ID_CANDIDATES,
        (config.max_candidates - MIN_CANDIDATES) as usize,
    );
    set_checked(hwnd, ID_EMOJI, config.emoji_button);
    set_checked(hwnd, ID_ASSOCIATION, config.association);
    set_checked(hwnd, ID_ASSOCIATION_CHAIN, config.association_chain);
    set_checked(hwnd, ID_ASSOCIATION_LEARN, config.association_learn);
    set_checked(hwnd, ID_ASSOCIATION_SINGLE, config.association_single);
    select(
        hwnd,
        ID_ASSOCIATION_SIZE,
        (config.association_size - MIN_CANDIDATES) as usize,
    );
    set_checked(hwnd, ID_AI_ENABLE, config.ai_enabled);
    set_checked(hwnd, ID_AI_CPU_ONLY, config.ai_cpu_only);
    select(hwnd, ID_AI_IDLE, idle_index(config.ai_idle_seconds));
    set_checked(hwnd, ID_AI_HOTKEY_ENABLE, config.ai_hotkey_enabled);
    unsafe {
        SendMessageW(
            item(hwnd, ID_AI_TRANSLATE_KEY),
            HKM_SETHOTKEY,
            Some(WPARAM(to_hotkey_control(config.ai_translate_key))),
            None,
        );
        SendMessageW(
            item(hwnd, ID_SCREEN_HOTKEY),
            HKM_SETHOTKEY,
            Some(WPARAM(to_hotkey_control(config.screenshot_hotkey))),
            None,
        );
    }
    show_model(hwnd, &model_path(), config.ai_cpu_only);
}

fn show_model(hwnd: HWND, model: &str, cpu_only: bool) {
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_AI_MODEL), &HSTRING::from(model));
        let _ = SetWindowTextW(
            item(hwnd, ID_AI_STATE),
            &HSTRING::from(ai_state(model, cpu_only)),
        );
    }
}

fn hy_mt_marker_valid(marker: &str) -> bool {
    !marker.is_empty()
        && marker.len() <= 128
        && !marker.chars().any(|c| c.is_whitespace() || c.is_control())
}

const HY_MT_FIELDS: [(i32, &str); 3] = [
    (ID_AI_HYMT_BOS, AI_HYMT_BOS),
    (ID_AI_HYMT_USER, AI_HYMT_USER),
    (ID_AI_HYMT_ASSISTANT, AI_HYMT_ASSISTANT),
];

/// Shows whether the built-in Hy-MT3 markers or explicit overrides are stored.
/// The values themselves are never logged or sent anywhere.
fn show_hy_mt_template(hwnd: HWND) {
    let mut configured = false;
    for (id, name) in HY_MT_FIELDS {
        let value = read_string(name).unwrap_or_default();
        configured |= !value.is_empty();
        unsafe {
            let _ = SetWindowTextW(item(hwnd, id), &HSTRING::from(value));
        }
    }
    set_text(
        hwnd,
        ID_AI_HYMT_STATE,
        if configured {
            "使用已保存的自定义标记；翻译时按所选模型词表校验，失败会明确提示。"
        } else {
            "使用内置 Hy-MT3 1.8B 默认模板；不套用其他 Hy-MT 版本的约定。"
        },
    );
}

fn delete_registry_value(name: &str) -> bool {
    unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
        )
        .is_ok()
    }
}

/// Empty fields restore the built-in defaults. A partial or malformed set is
/// rejected as a whole so a half-edited template never becomes active.
fn save_hy_mt_template(hwnd: HWND) {
    let values: Vec<String> = HY_MT_FIELDS
        .iter()
        .map(|(id, _)| ui::window_text(item(hwnd, *id)))
        .collect();
    let all_empty = values.iter().all(|value| value.trim().is_empty());
    if all_empty {
        for (_, name) in HY_MT_FIELDS {
            let _ = delete_registry_value(name);
        }
        set_text(hwnd, ID_AI_HYMT_STATE, "已恢复内置 Hy-MT3 默认模板。");
        return;
    }
    let values: Vec<&str> = values
        .iter()
        .map(|value| value.trim())
        .collect();
    if values.iter().any(|value| !hy_mt_marker_valid(value)) {
        unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("三个标记都必须填写为不含空白或控制字符的单个标记（最多 128 字节）。留空可恢复默认。"),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
        return;
    }
    let mut saved = true;
    for ((_, name), value) in HY_MT_FIELDS.iter().zip(values) {
        saved &= save_string(name, value);
    }
    set_text(
        hwnd,
        ID_AI_HYMT_STATE,
        if saved {
            "模板已保存；下一次翻译会按模型词表校验，建议再运行双向样例测试。"
        } else {
            "模板保存失败，原值未完整替换；请重试或恢复默认模板。"
        },
    );
}

fn reset_hy_mt_template(hwnd: HWND) {
    for (_, name) in HY_MT_FIELDS {
        let _ = delete_registry_value(name);
    }
    for (id, _) in HY_MT_FIELDS {
        set_text(hwnd, id, "");
    }
    set_text(hwnd, ID_AI_HYMT_STATE, "已恢复内置 Hy-MT3 默认模板。");
}

/// The management center's last completed probe, tagged with the generation
/// that produced it so a path change can discard a stale background result.
fn probe_result() -> &'static Mutex<Option<(u64, model_center::Report)>> {
    static RESULT: OnceLock<Mutex<Option<(u64, model_center::Report)>>> = OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

fn probe_generation() -> &'static AtomicU64 {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    &GENERATION
}

fn probe_running() -> &'static AtomicBool {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    &RUNNING
}

fn set_probe_state(hwnd: HWND, text: &str) {
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_AI_PROBE_STATE), &HSTRING::from(text));
    }
}

fn meta_control(role: model_center::Role) -> i32 {
    match role {
        model_center::Role::Translation => ID_AI_META_TRANSLATION,
        model_center::Role::General => ID_AI_META_GENERAL,
        model_center::Role::Ocr => ID_AI_META_OCR,
        model_center::Role::Vision => ID_AI_META_VISION,
    }
}

fn apply_probe(hwnd: HWND, report: &model_center::Report) {
    for role in model_center::Role::ALL {
        unsafe {
            let _ = SetWindowTextW(
                item(hwnd, meta_control(role)),
                &HSTRING::from(report.text(role)),
            );
        }
    }
    set_probe_state(hwnd, &report.state());
}

/// Reads the configured paths on a worker thread. Only the GGUF metadata
/// section is touched; the model is never loaded and the UI thread never
/// waits for the file system.
fn start_probe(hwnd: HWND) {
    if probe_running().swap(true, Ordering::AcqRel) {
        set_probe_state(hwnd, "正在后台检测，请稍候…");
        return;
    }
    let generation = probe_generation().fetch_add(1, Ordering::AcqRel);
    let general = read_string(AI_GENERAL_MODEL_PATH);
    let slots = model_center::Slots {
        translation: Some(model_path()),
        general: general.clone(),
        ocr_model: read_string(AI_OCR_MODEL_PATH),
        ocr_projector: read_string(AI_OCR_PROJECTOR_PATH),
        vision_model: general,
        vision_projector: read_string(AI_VISION_PROJECTOR_PATH),
    };
    set_probe_state(hwnd, "正在后台读取 GGUF 元数据（不加载模型）…");
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let report = model_center::Report::probe(&slots);
        if let Ok(mut slot) = probe_result().lock() {
            *slot = Some((generation, report));
        }
        probe_running().store(false, Ordering::Release);
        let _ = unsafe {
            PostMessageW(
                Some(HWND(target as *mut c_void)),
                WM_AI_PROBE_DONE,
                WPARAM(generation as usize),
                LPARAM(0),
            )
        };
    });
}

fn take_probe(generation: u64) -> Option<model_center::Report> {
    let mut slot = probe_result().lock().ok()?;
    match slot.as_ref() {
        Some((current, _)) if *current == generation => slot.take().map(|(_, report)| report),
        _ => None,
    }
}

/// Invalidate a completed or in-flight probe after the selected files change.
fn probe_stale(hwnd: HWND) {
    probe_generation().fetch_add(1, Ordering::AcqRel);
    set_probe_state(
        hwnd,
        if probe_running().load(Ordering::Acquire) {
            "模型路径已更改；当前检测完成后请重新检测。"
        } else {
            "模型路径已更改；请重新检测元数据。"
        },
    );
}

/// The AI page index in [`SECTIONS`]. Status polling only runs while it is shown.
const AI_SECTION: usize = 4;
/// One manual operation may take as long as the service's own management bound.
const MANAGE_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(125);

fn status_slot() -> &'static Mutex<Option<(u64, Result<[StatusSnapshot; 4], String>)>> {
    static RESULT: OnceLock<Mutex<Option<(u64, Result<[StatusSnapshot; 4], String>)>>> =
        OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

fn status_generation() -> &'static AtomicU64 {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    &GENERATION
}

fn status_running() -> &'static AtomicBool {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    &RUNNING
}

fn manage_slot() -> &'static Mutex<Option<(u64, ManageAction, Result<Response, String>)>> {
    static RESULT: OnceLock<Mutex<Option<(u64, ManageAction, Result<Response, String>)>>> =
        OnceLock::new();
    RESULT.get_or_init(|| Mutex::new(None))
}

fn manage_generation() -> &'static AtomicU64 {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    &GENERATION
}

fn manage_running() -> &'static AtomicBool {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    &RUNNING
}

fn manage_sequence() -> &'static AtomicU64 {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    &SEQUENCE
}

fn set_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        let _ = SetWindowTextW(item(hwnd, id), &HSTRING::from(text));
    }
}

fn status_control(purpose: Purpose) -> i32 {
    match purpose {
        Purpose::Translation => ID_AI_STATUS_TRANSLATION,
        Purpose::General => ID_AI_STATUS_GENERAL,
        Purpose::Ocr => ID_AI_STATUS_OCR,
        Purpose::Vision => ID_AI_STATUS_VISION,
    }
}

fn manage_control(purpose: Purpose, action: ManageAction) -> i32 {
    match action {
        ManageAction::Load => match purpose {
            Purpose::Translation => ID_AI_LOAD_TRANSLATION,
            Purpose::General => ID_AI_LOAD_GENERAL,
            Purpose::Ocr => ID_AI_LOAD_OCR,
            Purpose::Vision => ID_AI_LOAD_VISION,
        },
        ManageAction::Unload => match purpose {
            Purpose::Translation => ID_AI_UNLOAD_TRANSLATION,
            Purpose::General => ID_AI_UNLOAD_GENERAL,
            Purpose::Ocr => ID_AI_UNLOAD_OCR,
            Purpose::Vision => ID_AI_UNLOAD_VISION,
        },
        ManageAction::Test => match purpose {
            Purpose::Translation => ID_AI_TEST_TRANSLATION,
            Purpose::General => ID_AI_TEST_GENERAL,
            Purpose::Ocr => ID_AI_TEST_OCR,
            Purpose::Vision => ID_AI_TEST_VISION,
        },
    }
}

/// Map a button ID back to its purpose and action. The three ranges are the
/// same order as [`Purpose::ALL`].
fn manage_command(id: i32) -> Option<(Purpose, ManageAction)> {
    let (base, action) = if (ID_AI_LOAD_TRANSLATION..=ID_AI_LOAD_VISION).contains(&id) {
        (ID_AI_LOAD_TRANSLATION, ManageAction::Load)
    } else if (ID_AI_UNLOAD_TRANSLATION..=ID_AI_UNLOAD_VISION).contains(&id) {
        (ID_AI_UNLOAD_TRANSLATION, ManageAction::Unload)
    } else if (ID_AI_TEST_TRANSLATION..=ID_AI_TEST_VISION).contains(&id) {
        (ID_AI_TEST_TRANSLATION, ManageAction::Test)
    } else {
        return None;
    };
    let purpose = *Purpose::ALL.get((id - base) as usize)?;
    Some((purpose, action))
}

fn enable_control(hwnd: HWND, id: i32, enabled: bool) {
    let control = item(hwnd, id);
    if !control.is_invalid() {
        unsafe {
            let _ = EnableWindow(control, enabled);
        }
    }
}

fn disable_manage_buttons(hwnd: HWND) {
    for purpose in Purpose::ALL {
        for action in [
            ManageAction::Load,
            ManageAction::Unload,
            ManageAction::Test,
        ] {
            enable_control(hwnd, manage_control(purpose, action), false);
        }
    }
}

fn apply_status(hwnd: HWND, snapshots: &[StatusSnapshot; 4]) {
    for snapshot in snapshots {
        set_text(
            hwnd,
            status_control(snapshot.purpose),
            &ai_center::status_text(snapshot),
        );
        for action in [
            ManageAction::Load,
            ManageAction::Unload,
            ManageAction::Test,
        ] {
            enable_control(
                hwnd,
                manage_control(snapshot.purpose, action),
                ai_center::action_enabled(snapshot, action),
            );
        }
    }
    set_text(hwnd, ID_AI_STATUS_MEMORY, &ai_center::memory_text(snapshots));
    set_text(
        hwnd,
        ID_AI_STATUS_STATE,
        "状态已更新：文本模型来自 AI 服务；图像模型由截图进程上报，加载或样例测试会按需启动该进程。",
    );
}

fn apply_status_failure(hwnd: HWND) {
    for purpose in Purpose::ALL {
        set_text(
            hwnd,
            status_control(purpose),
            &format!("{}：状态未知（本地 AI 服务未运行）。", ai_center::role_name(purpose)),
        );
    }
    set_text(hwnd, ID_AI_STATUS_MEMORY, "本进程显存：服务未运行，无法读取。");
    set_text(
        hwnd,
        ID_AI_STATUS_STATE,
        "本地 AI 服务未运行；启用 AI 并启动服务后会自动刷新。",
    );
    disable_manage_buttons(hwnd);
}

fn take_status(generation: u64) -> Option<Result<[StatusSnapshot; 4], String>> {
    let mut slot = status_slot().lock().ok()?;
    match slot.as_ref() {
        Some((current, _)) if *current == generation => slot.take().map(|(_, result)| result),
        _ => None,
    }
}

fn take_manage(generation: u64) -> Option<(ManageAction, Result<Response, String>)> {
    let mut slot = manage_slot().lock().ok()?;
    match slot.as_ref() {
        Some((current, _, _)) if *current == generation => {
            slot.take().map(|(_, action, result)| (action, result))
        }
        _ => None,
    }
}

fn post_if_alive(target: isize, msg: u32, generation: u64) {
    let window = HWND(target as *mut c_void);
    if unsafe { IsWindow(Some(window)).as_bool() } {
        let _ = unsafe {
            PostMessageW(
                Some(window),
                msg,
                WPARAM(generation as usize),
                LPARAM(0),
            )
        };
    }
}

fn start_status_timer(hwnd: HWND) {
    unsafe {
        SetTimer(
            Some(hwnd),
            AI_STATUS_TIMER,
            AI_STATUS_INTERVAL_MS,
            None,
        );
    }
}

fn stop_status_timer(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), AI_STATUS_TIMER);
    }
}

/// Ask the service for its real cache state. Only one request may be in
/// flight; a skipped attempt is covered by the next timer tick. The pipe call
/// and the VRAM read happen on a worker thread, never on the UI thread.
fn refresh_status(hwnd: HWND) {
    if ACTIVE.with(Cell::get) != AI_SECTION {
        return;
    }
    if status_running().swap(true, Ordering::AcqRel) {
        set_text(hwnd, ID_AI_STATUS_STATE, "正在后台读取服务状态，请稍候…");
        return;
    }
    let generation = status_generation().load(Ordering::Acquire);
    set_text(hwnd, ID_AI_STATUS_STATE, "正在读取服务状态…");
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = wubi_ai_proto::win::call(
            wubi_ai_proto::Request::Status,
            std::time::Duration::from_secs(3),
        )
        .map_err(|error| error.to_string())
        .and_then(|response| match response {
            Response::Status { snapshots } => Ok(snapshots),
            _ => Err("本地 AI 服务返回了意外响应。".to_owned()),
        });
        if let Ok(mut slot) = status_slot().lock() {
            *slot = Some((generation, result));
        }
        status_running().store(false, Ordering::Release);
        post_if_alive(target, WM_AI_STATUS_DONE, generation);
    });
}

/// Starts a manual load, unload or synthetic test on a worker thread. Only the
/// fixed sample in `wubi-ai-proto` is used; no user text or path is sent.
fn start_manage(hwnd: HWND, purpose: Purpose, action: ManageAction) {
    if manage_running().swap(true, Ordering::AcqRel) {
        set_text(
            hwnd,
            ID_AI_MANAGE_STATE,
            "上一个操作仍在进行，请稍候…",
        );
        return;
    }
    let generation = manage_generation().load(Ordering::Acquire);
    let id = manage_sequence().fetch_add(1, Ordering::Relaxed) as u32;
    set_text(
        hwnd,
        ID_AI_MANAGE_STATE,
        &format!(
            "正在{} {}…（首次加载可能较慢）",
            ai_center::role_name(purpose),
            ai_center::action_name(action)
        ),
    );
    disable_manage_buttons(hwnd);
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = wubi_ai_proto::win::call(
            wubi_ai_proto::Request::Manage {
                id,
                purpose,
                action,
            },
            MANAGE_CALL_TIMEOUT,
        )
        .map_err(|error| error.to_string());
        if let Ok(mut slot) = manage_slot().lock() {
            *slot = Some((generation, action, result));
        }
        manage_running().store(false, Ordering::Release);
        post_if_alive(target, WM_AI_MANAGE_DONE, generation);
    });
}

fn apply_manage(hwnd: HWND, action: ManageAction, result: Result<Response, String>) {
    let text = match result {
        Ok(Response::Managed {
            purpose,
            state,
            error,
            elapsed_ms,
            ..
        }) => ai_center::manage_text(purpose, action, state, error, elapsed_ms),
        Ok(Response::Error { code, .. }) => {
            format!("操作失败：{}。", ai_center::error_text(code))
        }
        Ok(_) => "本地 AI 服务返回了意外响应。".to_owned(),
        Err(_) => "本地 AI 服务未运行或操作超时；模型状态未知。".to_owned(),
    };
    set_text(hwnd, ID_AI_MANAGE_STATE, &text);
    refresh_status(hwnd);
}

fn build(hwnd: HWND) -> i32 {
    let scale = unsafe {
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        ReleaseDC(None, hdc);
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    };
    build_at_scale(hwnd, scale)
}

fn build_at_scale(hwnd: HWND, scale: f32) -> i32 {
    ui::set_dark(false);
    let fonts = ui::Fonts::for_scale(scale);
    create_tabs(hwnd, scale, fonts);
    let mut ui = Layout::new(viewport(hwnd), scale, fonts);

    ui.begin_card("常规", "输入模式、候选与上屏", 0);
    ui.combo(ID_DEFAULT_MODE, "选择输入法默认模式", &["中文", "英语"]);
    ui.combo(ID_INPUT_MODE, "选择输入模式", &["五笔输入", "五笔拼音混输"]);
    ui.combo(
        ID_ORDER,
        "候选排序",
        &["五笔优先", "拼音优先", "按使用频率"],
    );
    ui.combo(
        ID_AUTO_FINALIZE,
        "四码自动上屏",
        &["五笔唯一码自动上屏", "始终上屏首个五笔候选", "从不自动上屏"],
    );
    for (i, (id, label)) in [
        (ID_FIFTH, "第五码顶屏"),
        (ID_GROUP, "五笔拼音分组"),
        (ID_DEDUP, "候选去重"),
    ]
    .into_iter()
    .enumerate()
    {
        ui.control(
            w!("BUTTON"),
            label,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            id,
            (INNER_X + i as i32 * 170, ui.y, 165, 24),
            ui.fonts.body,
        );
    }
    ui.y += 30;
    ui.combo(
        ID_ENTER,
        "Enter 键",
        &["上屏五笔编码", "清除五笔编码", "上屏候选项"],
    );
    ui.check(ID_PINYIN_CAND_CODE, "显示拼音候选项的五笔编码");
    ui.check(ID_WUBI_CAND_PINYIN, "显示五笔候选项的拼音");
    ui.check(ID_DIGIT_PUNCT, "在数字字符串中输入时，自动调整句点和冒号");
    ui.check(ID_ENGLISH_ENABLE, "启用中英文混输");
    ui.check(ID_ENGLISH_RAW, "无中文候选时按空格提交原文");
    ui.check(ID_ENGLISH_CANDIDATES, "显示英语候选");
    ui.check(ID_ENGLISH_PROTECT, "英文前缀暂缓四码上屏（五笔优先时无效）");
    ui.check(ID_ENGLISH_LEARN, "学习选中的英语词语");
    ui.check(ID_ENGLISH_SPACE, "英文上屏后追加空格");
    ui.check(ID_ENGLISH_CASE, "使用词库中的惯用大小写");
    ui.combo(
        ID_ENGLISH_MODE,
        "候选优先级",
        &["五笔优先（默认）", "智能优先", "英语优先"],
    );
    for (id, label, x, width) in [
        (ID_ENGLISH_EDIT, "编辑英文词库…", INNER_X, 120),
        (ID_ENGLISH_IMPORT, "导入…", INNER_X + 130, 100),
        (ID_ENGLISH_EXPORT, "导出…", INNER_X + 240, 100),
        (ID_ENGLISH_CLEAR, "清空…", INNER_X + 350, 100),
    ] {
        ui.button(id, label, (x, ui.y, width, 32));
    }
    ui.y += 42;
    ui.end_card();

    ui.begin_card("按键", "标点与全半角", 1);
    ui.check(ID_PUNCT_KEY, "中/英文标点切换：Ctrl + 句点");
    ui.check(ID_SHAPE_KEY, "全/半角切换：Shift + 空格");
    ui.end_card();

    ui.begin_card("外观", "候选窗口", 2);
    let counts: Vec<String> = (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT)
        .map(|n| n.to_string())
        .collect();
    let counts: Vec<&str> = counts.iter().map(String::as_str).collect();
    ui.combo(ID_CANDIDATES, "候选词数", &counts);
    ui.check(ID_EMOJI, "显示表情及符号面板按钮");
    ui.end_card();

    ui.begin_card("词语联想", "上屏后的候选", 3);
    for (i, (id, label)) in [
        (ID_ASSOCIATION, "启用联想"),
        (ID_ASSOCIATION_CHAIN, "连续联想"),
        (ID_ASSOCIATION_LEARN, "学习联想"),
    ]
    .into_iter()
    .enumerate()
    {
        ui.control(
            w!("BUTTON"),
            label,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            id,
            (INNER_X + i as i32 * 150, ui.y, 145, 24),
            ui.fonts.body,
        );
    }
    ui.y += 30;
    ui.check(ID_ASSOCIATION_SINGLE, "单字上屏后也显示联想");
    ui.combo(ID_ASSOCIATION_SIZE, "联想候选数", &counts);
    ui.button(
        ID_ASSOCIATION_CLEAR,
        "清除联想学习记录…",
        (INNER_X, ui.y, 180, 32),
    );
    ui.y += 42;
    ui.end_card();

    ui.begin_card("AI 功能", "本机运行，不联网", 4);
    ui.control(
        w!("BUTTON"),
        "启用 AI 划词助手",
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_ENABLE,
        (INNER_X, ui.y, 240, 24),
        ui.fonts.body,
    );
    ui.control(
        w!("BUTTON"),
        "启用翻译快捷键",
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_HOTKEY_ENABLE,
        (INNER_X + 250, ui.y, 220, 24),
        ui.fonts.body,
    );
    ui.y += 30;
    ui.control(
        w!("BUTTON"),
        "仅使用 CPU（不占用显存，较慢）",
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_CPU_ONLY,
        (INNER_X, ui.y, 330, 24),
        ui.fonts.body,
    );
    ui.button(
        ID_AI_RELEASE,
        "释放模型内存",
        (INNER_X + 340, ui.y - 2, 160, 30),
    );
    ui.y += 36;
    ui.control(
        w!("STATIC"),
        "翻译模型",
        WINDOW_STYLE(0),
        0,
        (INNER_X, ui.y + 4, 80, 22),
        ui.fonts.body,
    );
    ui.control(
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_AUTOHSCROLL | ES_READONLY) as u32) | WS_BORDER | WS_TABSTOP,
        ID_AI_MODEL,
        (INNER_X + 80, ui.y, INNER_WIDTH - 80 - 90, 28),
        ui.fonts.body,
    );
    ui.button(
        ID_AI_BROWSE,
        "浏览…",
        (INNER_X + INNER_WIDTH - 80, ui.y, 80, 28),
    );
    ui.y += 38;
    ui.control(
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        ID_AI_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 26;
    ui.hotkey(ID_AI_TRANSLATE_KEY, "翻译选中文字");
    ui.label("选中文字后点翻译或指令；快捷键仅翻译。结果可复制，不自动替换。");
    ui.label("总显存 ≥ 8 GB 且空闲充足时会预加载并常驻；其他模型按需加载。");
    ui.combo(ID_AI_IDLE, "空闲释放模型", &AI_IDLE_LABELS);
    ui.label("仅按需加载的模型受此设置影响；预加载的常驻模型不受影响，需手动释放。");
    ui.label("选择“不自动释放（0）”时，模型只在手动释放、关闭 AI 或更改模型设置时卸载。");

    // AI management center. Kept inside the existing AI page so later status
    // and operation controls can extend the same rows without a new window.
    // The controls are framed as their own group for faster scanning.
    ui.y += 6;
    let manage_top = ui.y - 4;
    ui.control(
        w!("STATIC"),
        "AI 管理中心",
        WINDOW_STYLE(0),
        0,
        (INNER_X, ui.y, INNER_WIDTH - 190, 24),
        ui.fonts.body_bold,
    );
    ui.button(
        ID_AI_PROBE,
        "检测模型元数据",
        (INNER_X + INNER_WIDTH - 170, ui.y - 3, 170, 30),
    );
    ui.y += 34;
    ui.control(
        w!("STATIC"),
        "尚未检测。仅读取元数据，不加载模型。",
        WINDOW_STYLE(0),
        ID_AI_PROBE_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 26;
    ui.label("Hy-MT3 翻译模板标记：留空即使用内置默认；不自动套用其他 Hy-MT 版本。");
    for (id, label, initial) in [
        (ID_AI_HYMT_BOS, "BOS", wubi_ai_proto::HY_MT_BOS),
        (ID_AI_HYMT_USER, "用户", wubi_ai_proto::HY_MT_USER),
        (ID_AI_HYMT_ASSISTANT, "助手", wubi_ai_proto::HY_MT_ASSISTANT),
    ] {
        ui.control(
            w!("STATIC"),
            label,
            WINDOW_STYLE(0),
            0,
            (INNER_X, ui.y + 4, 70, 22),
            ui.fonts.body,
        );
        ui.control(
            w!("EDIT"),
            initial,
            WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER | WS_TABSTOP,
            id,
            (INNER_X + 70, ui.y, INNER_WIDTH - 70, 28),
            ui.fonts.body,
        );
        ui.y += 34;
    }
    ui.button(ID_AI_HYMT_SAVE, "保存模板", (INNER_X, ui.y, 110, 30));
    ui.button(
        ID_AI_HYMT_RESET,
        "恢复默认模板",
        (INNER_X + 120, ui.y, 140, 30),
    );
    ui.y += 34;
    ui.control(
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        ID_AI_HYMT_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 28;
    for (id, role, height) in [
        (
            ID_AI_META_TRANSLATION,
            model_center::Role::Translation,
            72,
        ),
        (ID_AI_META_GENERAL, model_center::Role::General, 72),
        (ID_AI_META_OCR, model_center::Role::Ocr, 116),
        (ID_AI_META_VISION, model_center::Role::Vision, 116),
    ] {
        ui.control(
            w!("STATIC"),
            &model_center::placeholder(role),
            WINDOW_STYLE(0),
            id,
            (INNER_X, ui.y, INNER_WIDTH, height),
            ui.fonts.small,
        );
        ui.y += height + 4;
    }
    ui.label("元数据来自文件本身；未知字段显示为未知，不按文件名判断。初筛通过也不代表推理可用。");

    // Real cache state and manual operations from the AI service. The four
    // rows mirror the metadata rows above; image purposes are shown disabled.
    ui.y += 8;
    ui.control(
        w!("STATIC"),
        "服务状态（仅 AI 页自动刷新）",
        WINDOW_STYLE(0),
        0,
        (INNER_X, ui.y, INNER_WIDTH - 120, 24),
        ui.fonts.body_bold,
    );
    ui.button(
        ID_AI_REFRESH,
        "刷新状态",
        (INNER_X + INNER_WIDTH - 90, ui.y - 3, 90, 30),
    );
    ui.y += 32;
    ui.control(
        w!("STATIC"),
        "尚未读取服务状态。",
        WINDOW_STYLE(0),
        ID_AI_STATUS_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 22;
    ui.control(
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        ID_AI_STATUS_MEMORY,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 24;
    for purpose in Purpose::ALL {
        let placeholder = format!("{}：尚未读取服务状态。", ai_center::role_name(purpose));
        ui.control(
            w!("STATIC"),
            &placeholder,
            WINDOW_STYLE(0),
            status_control(purpose),
            (INNER_X, ui.y, INNER_WIDTH - 240, 34),
            ui.fonts.small,
        );
        for (index, action) in [
            ManageAction::Load,
            ManageAction::Unload,
            ManageAction::Test,
        ]
        .into_iter()
        .enumerate()
        {
            let id = manage_control(purpose, action);
            ui.button(
                id,
                ai_center::action_name(action),
                (INNER_X + INNER_WIDTH - 234 + index as i32 * 78, ui.y, 72, 30),
            );
            enable_control(hwnd, id, false);
        }
        ui.y += 38;
    }
    ui.control(
        w!("STATIC"),
        "手动操作结果显示在这里。",
        WINDOW_STYLE(0),
        ID_AI_MANAGE_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20),
        ui.fonts.small,
    );
    ui.y += 24;
    ui.label("状态与操作均在后台执行，不阻塞界面；图像模型由截图进程按需装卸，截图进行中不排队。");
    let group = ui.control(
        w!("BUTTON"),
        "",
        WINDOW_STYLE(BS_GROUPBOX as u32),
        0,
        (INNER_X - 8, manage_top, INNER_WIDTH + 16, ui.y - manage_top),
        ui.fonts.body,
    );
    // The frame is a visual separator only; it must sit behind its controls.
    unsafe {
        let _ = SetWindowPos(
            group,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    ui.end_card();

    ui.begin_card("AI 指令", "通用文本处理", 5);
    ui.label("为纠错、润色、摘要等指令选择通用 Qwen3 GGUF 模型，并管理提示词模板。");
    ui.control(
        w!("STATIC"),
        "通用模型",
        WINDOW_STYLE(0),
        0,
        (INNER_X, ui.y + 4, 80, 22),
        ui.fonts.body,
    );
    ui.control(
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_AUTOHSCROLL | ES_READONLY) as u32) | WS_BORDER | WS_TABSTOP,
        ID_AI_GENERAL_MODEL,
        (INNER_X + 80, ui.y, INNER_WIDTH - 80 - 90, 28),
        ui.fonts.body,
    );
    ui.button(
        ID_AI_GENERAL_BROWSE,
        "浏览…",
        (INNER_X + INNER_WIDTH - 80, ui.y, 80, 28),
    );
    ui.y += 42;
    ui.button(ID_AI_COMMANDS, "管理 AI 指令…", (INNER_X, ui.y, 160, 32));
    ui.y += 42;
    ui.label("模板必须包含一个 {{text}} 占位符；导入时会先完整校验，不会部分覆盖。");
    ui.end_card();

    ui.begin_card("截图识别", "浅色原生截图工具", 6);
    ui.label("为截图识字选择 Paddle 模型文件；Qwen 视觉理解另选独立的投影 GGUF。");
    ui.hotkey(ID_SCREEN_HOTKEY, "全局截图快捷键");
    ui.label("默认 Ctrl+Shift+F2；支持 F1–F24。修改后重启常驻服务生效。");
    ui.label("旧版默认 Alt+A 会自动迁移；自定义组合保留。注册失败不抢占，仍可用托盘“统一截图”。");
    ui.check(ID_SCREEN_AUTOSAVE, "复制图片成功后自动保存 PNG（默认关闭）");
    ui.control(
        w!("STATIC"),
        "保存目录",
        WINDOW_STYLE(0),
        0,
        (INNER_X, ui.y + 4, 80, 22),
        ui.fonts.body,
    );
    ui.control(
        w!("EDIT"),
        "",
        WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_BORDER | WS_TABSTOP,
        ID_SCREEN_AUTOSAVE_DIR,
        (INNER_X + 80, ui.y, INNER_WIDTH - 80 - 90, 28),
        ui.fonts.body,
    );
    ui.button(
        ID_SCREEN_AUTOSAVE_BROWSE,
        "浏览…",
        (INNER_X + INNER_WIDTH - 80, ui.y, 80, 28),
    );
    ui.y += 34;
    ui.control(
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        ID_SCREEN_AUTOSAVE_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 22),
        ui.fonts.small,
    );
    ui.y += 26;
    ui.label("仅在“复制图片”成功后保存最终图片（含标注/拼接）；框选、取消、拖入或剪贴板图片、仅识字都不会写盘。目录必须是本机已存在的文件夹。");
    for (label, edit_id, browse_id) in [
        ("识字模型", ID_AI_OCR_MODEL, ID_AI_OCR_MODEL_BROWSE),
        (
            "Paddle Projector",
            ID_AI_OCR_PROJECTOR,
            ID_AI_OCR_PROJECTOR_BROWSE,
        ),
        (
            "Qwen 视觉投影",
            ID_AI_VISION_PROJECTOR,
            ID_AI_VISION_PROJECTOR_BROWSE,
        ),
    ] {
        ui.control(
            w!("STATIC"),
            label,
            WINDOW_STYLE(0),
            0,
            (INNER_X, ui.y + 4, 80, 22),
            ui.fonts.body,
        );
        ui.control(
            w!("EDIT"),
            "",
            WINDOW_STYLE((ES_AUTOHSCROLL | ES_READONLY) as u32) | WS_BORDER | WS_TABSTOP,
            edit_id,
            (INNER_X + 80, ui.y, INNER_WIDTH - 80 - 90, 28),
            ui.fonts.body,
        );
        ui.button(
            browse_id,
            "浏览…",
            (INNER_X + INNER_WIDTH - 80, ui.y, 80, 28),
        );
        ui.y += 38;
    }
    ui.button(ID_SCREEN_OCR, "识字", (INNER_X, ui.y, 110, 32));
    ui.button(ID_SCREEN_TRANSLATE, "翻译", (INNER_X + 120, ui.y, 110, 32));
    ui.button(ID_SCREEN_TABLE, "表格", (INNER_X + 240, ui.y, 110, 32));
    ui.y += 42;
    ui.label("翻译需先在“AI 功能”中开启 AI 服务；启动截图时设置窗口会最小化。");
    ui.end_card();

    ui.begin_card("码表与还原", "数据只保存在本机", 7);
    ui.label("用户码表：%APPDATA%\\WubiIME\\user_dict.yaml（系统码表只读）");
    ui.button(ID_TABLE_MANAGE, "管理词条…", (INNER_X, ui.y, 110, 32));
    ui.button(ID_TABLE_BACKUP, "备份码表…", (INNER_X + 120, ui.y, 105, 32));
    ui.button(
        ID_TABLE_RESTORE,
        "恢复码表…",
        (INNER_X + 235, ui.y, 105, 32),
    );
    ui.button(
        ID_TABLE_RESET,
        "清空用户码表",
        (INNER_X + 350, ui.y, 130, 32),
    );
    ui.y += 44;
    ui.label("备份包含用户码表和联想学习数据；恢复前会校验并保留原文件。旧版纯码表备份仍可恢复。");
    ui.y += 8;
    ui.label("还原输入法默认设置：所有选项回到初始值，用户码表和联想学习数据不受影响。");
    ui.button(ID_RESTORE, "还原默认设置", (INNER_X, ui.y, 130, 32));
    ui.y += 42;
    ui.label("更改后，回到正在打字的程序即可生效。");
    ui.end_card();

    // The settings shell has no editable text. Keep focus changes between
    // tabs and native controls out of IME composition. This applies only to
    // existing children, not the separate dictionary editor or file picker.
    unsafe {
        use windows::Win32::UI::Input::Ime::{ImmAssociateContextEx, HIMC, IACE_CHILDREN};
        let _ = ImmAssociateContextEx(hwnd, HIMC::default(), IACE_CHILDREN);
    }
    let initial = CONFIG.with(|config| config.borrow().clone());
    show_config(hwnd, &initial);
    show_hy_mt_template(hwnd);
    unsafe {
        let _ = SetWindowTextW(
            item(hwnd, ID_AI_GENERAL_MODEL),
            &HSTRING::from(read_string(AI_GENERAL_MODEL_PATH).unwrap_or_default()),
        );
        let _ = SetWindowTextW(
            item(hwnd, ID_AI_OCR_MODEL),
            &HSTRING::from(read_string(AI_OCR_MODEL_PATH).unwrap_or_default()),
        );
        let _ = SetWindowTextW(
            item(hwnd, ID_AI_OCR_PROJECTOR),
            &HSTRING::from(read_string(AI_OCR_PROJECTOR_PATH).unwrap_or_default()),
        );
        let _ = SetWindowTextW(
            item(hwnd, ID_AI_VISION_PROJECTOR),
            &HSTRING::from(read_string(AI_VISION_PROJECTOR_PATH).unwrap_or_default()),
        );
        let autosave_dir = read_string(SCREENSHOT_AUTOSAVE_DIR).unwrap_or_default();
        let autosave_on = read_dword(SCREENSHOT_AUTOSAVE) == Some(1);
        set_checked(hwnd, ID_SCREEN_AUTOSAVE, autosave_on);
        let _ = SetWindowTextW(
            item(hwnd, ID_SCREEN_AUTOSAVE_DIR),
            &HSTRING::from(&autosave_dir),
        );
        set_text(
            hwnd,
            ID_SCREEN_AUTOSAVE_STATE,
            &autosave_state_text(autosave_on, &autosave_dir),
        );
    }
    let content = ui
        .cards
        .iter()
        .map(|card| card.y + card.height)
        .max()
        .unwrap_or(0)
        + ui.px(PAGE_MARGIN);
    let line = ui.px(64);
    let margin = ui.px(10);
    let card_x = ui.px(CARD_X);
    let card_width = ui.px(CARD_WIDTH);
    let children = ui.children;
    let cards = ui.cards;
    PAGE.with(|page| {
        let mut page = page.borrow_mut();
        page.children = children;
        page.cards = cards;
        page.content = content;
        page.offset = 0;
        page.line = line;
        page.margin = margin;
        page.card_x = card_x;
        page.card_width = card_width;
        page.width = (VIEW_WIDTH as f32 * scale).round() as i32;
        page.x_offset = 0;
    });
    update_theme_text(hwnd);
    layout_tabs(hwnd);
    select_section(hwnd, 0);
    update_native_controls(hwnd);
    content + (110.0 * scale).round() as i32
}

/// SysTabControl32 owns native selection, arrow navigation and accessibility.
/// A sibling viewport clips scrolled controls below the tab header and above the footer.
fn create_tabs(hwnd: HWND, scale: f32, fonts: ui::Fonts) {
    unsafe {
        let tab = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SysTabControl32"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_CLIPSIBLINGS | WINDOW_STYLE(TCS_MULTILINE),
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_TABS as *mut c_void)),
            None,
            None,
        )
        .expect("create native settings tabs");
        SendMessageW(
            tab,
            WM_SETFONT,
            Some(WPARAM(fonts.body.0 as usize)),
            Some(LPARAM(1)),
        );
        for (index, title) in SECTIONS.iter().enumerate() {
            let mut text: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                tab,
                TCM_INSERTITEMW,
                Some(WPARAM(index)),
                Some(LPARAM(&item as *const _ as isize)),
            );
        }
        let page = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VSCROLL | WS_HSCROLL,
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_VIEWPORT as *mut c_void)),
            None,
            None,
        )
        .expect("create settings viewport");
        assert!(SetWindowSubclass(page, Some(page_proc), 1, 0).as_bool());
        let theme = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            &HSTRING::from(ime_theme_label()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_THEME as *mut c_void)),
            None,
            None,
        )
        .expect("create theme button");
        SendMessageW(
            theme,
            WM_SETFONT,
            Some(WPARAM(fonts.body.0 as usize)),
            Some(LPARAM(1)),
        );
        TABS.with(|tabs| {
            *tabs.borrow_mut() = TabState {
                tab,
                viewport: page,
                theme,
                scale,
            }
        });
    }
}

fn layout_tabs(hwnd: HWND) {
    let (tab, page, theme, scale) = TABS.with(|tabs| {
        let tabs = tabs.borrow();
        (tabs.tab, tabs.viewport, tabs.theme, tabs.scale)
    });
    if tab.is_invalid() {
        return;
    }
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut client) };
    let gap = px(8);
    let width = (client.right - 2 * gap).max(1);
    let height = (client.bottom - px(52) - gap).max(1);
    let mut display = RECT {
        right: width,
        bottom: height,
        ..Default::default()
    };
    unsafe {
        let _ = SetWindowPos(
            tab,
            None,
            gap,
            gap,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SendMessageW(
            tab,
            TCM_ADJUSTRECT,
            Some(WPARAM(0)),
            Some(LPARAM(&mut display as *mut _ as isize)),
        );
        let _ = SetWindowPos(
            page,
            Some(HWND_TOP),
            gap + display.left,
            gap + display.top,
            (display.right - display.left).max(1),
            (display.bottom - display.top).max(1),
            SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            theme,
            None,
            gap,
            (client.bottom - px(44)).max(0),
            px(200).min(width),
            px(36),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    let x = PAGE.with(|page| page.borrow().x_offset);
    scroll_horizontal(hwnd, x);
    update_scrollbar(hwnd);
    let y = PAGE.with(|page| page.borrow().offset);
    scroll_to(hwnd, y);
}

unsafe extern "system" fn page_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_COMMAND | WM_NOTIFY | WM_DRAWITEM | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN
        | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_NEXTDLGCTL => SendMessageW(
            GetAncestor(hwnd, GA_PARENT),
            msg,
            Some(wparam),
            Some(lparam),
        ),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEWHEEL => {
            on_wheel(hwnd, ((wparam.0 >> 16) as u16 as i16) as i32);
            LRESULT(0)
        }
        WM_VSCROLL => {
            on_vscroll(hwnd, SCROLLBAR_COMMAND((wparam.0 & 0xffff) as i32));
            LRESULT(0)
        }
        WM_HSCROLL => {
            on_hscroll(hwnd, SCROLLBAR_COMMAND((wparam.0 & 0xffff) as i32));
            LRESULT(0)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

fn ime_theme_label() -> String {
    format!("输入法{}", current_mode().footer_label())
}

fn update_theme_text(hwnd: HWND) {
    let text = ime_theme_label();
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_THEME), &HSTRING::from(text));
    }
    ui::invalidate(item(hwnd, ID_THEME));
}

fn current_mode() -> ThemeMode {
    THEME_MODE.with(Cell::get)
}

fn apply_theme(hwnd: HWND) {
    ui::set_dark(false);
    update_native_controls(hwnd);
    ui::invalidate(hwnd);
    ui::invalidate_children(hwnd);
    ui::invalidate_children(viewport(hwnd));
}

/// Native check boxes keep their keyboard and BM_GETCHECK semantics, but the
/// themed glyph is only legible on a light card. Dark mode falls back to the
/// classic control, whose text and background honour `WM_CTLCOLORBTN`.
fn update_native_controls(hwnd: HWND) {
    for id in [
        ID_FIFTH,
        ID_GROUP,
        ID_DEDUP,
        ID_ENGLISH_ENABLE,
        ID_ENGLISH_RAW,
        ID_ENGLISH_CANDIDATES,
        ID_ENGLISH_PROTECT,
        ID_ENGLISH_LEARN,
        ID_ENGLISH_SPACE,
        ID_ENGLISH_CASE,
        ID_PINYIN_CAND_CODE,
        ID_WUBI_CAND_PINYIN,
        ID_DIGIT_PUNCT,
        ID_PUNCT_KEY,
        ID_SHAPE_KEY,
        ID_EMOJI,
        ID_ASSOCIATION,
        ID_ASSOCIATION_CHAIN,
        ID_ASSOCIATION_LEARN,
        ID_ASSOCIATION_SINGLE,
        ID_AI_ENABLE,
        ID_AI_HOTKEY_ENABLE,
        ID_AI_CPU_ONLY,
    ] {
        let control = item(hwnd, id);
        if !control.is_invalid() {
            ui::set_classic_theme(control, ui::is_dark());
        }
    }
}

fn cycle_theme(hwnd: HWND) {
    let next = current_mode().next();
    THEME_MODE.with(|mode| mode.set(next));
    let _ = save_dword(THEME_VALUE, next.setting());
    update_theme_text(hwnd);
    apply_theme(hwnd);
}

fn choose_yaml(hwnd: HWND, save: bool) -> Option<PathBuf> {
    let mut buffer = [0u16; 32768];
    let mut filter: Vec<u16> = "用户码表 (*.yaml)\0*.yaml\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("yaml"),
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
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    }
    .as_bool();
    if !ok {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

fn choose_model(hwnd: HWND) {
    let mut buffer = [0u16; 32768];
    let current: Vec<u16> = model_path().encode_utf16().collect();
    let n = current.len().min(buffer.len() - 1);
    buffer[..n].copy_from_slice(&current[..n]);
    let mut filter: Vec<u16> = "GGUF 模型 (*.gguf)\0*.gguf\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let path = String::from_utf16_lossy(&buffer[..len]);
    if !save_string(AI_MODEL_PATH, &path) {
        unsafe {
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from("无法保存设置。"),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
        return;
    }
    show_model(hwnd, &path, CONFIG.with(|c| c.borrow().ai_cpu_only));
    ensure_ai_running(CONFIG.with(|c| c.borrow().ai_enabled));
    probe_stale(hwnd);
}

fn choose_ocr_file(hwnd: HWND, value_name: &str, control_id: i32, description: &str) {
    let mut buffer = [0u16; 32768];
    if let Some(current) = read_string(value_name) {
        let wide: Vec<u16> = current.encode_utf16().collect();
        let n = wide.len().min(buffer.len() - 1);
        buffer[..n].copy_from_slice(&wide[..n]);
    }
    let mut filter: Vec<u16> = "GGUF 模型 (*.gguf)\0*.gguf\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let path = String::from_utf16_lossy(&buffer[..len]);
    if save_string(value_name, &path) {
        unsafe {
            let _ = SetWindowTextW(item(hwnd, control_id), &HSTRING::from(path));
        }
        probe_stale(hwnd);
    } else {
        unsafe {
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from(format!("无法保存{description}路径。")),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
}

fn launch_screen(hwnd: HWND, mode: &str) {
    if mode == "translate" {
        let enabled = CONFIG.with(|config| config.borrow().ai_enabled);
        if !enabled {
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    w!("翻译需要 AI 服务，请先在“AI 功能”中开启 AI。"),
                    &HSTRING::from(TITLE),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        ensure_ai_running(true);
    }
    let exe = exe_dir().join("wubi-ai.exe");
    if !exe.is_file() {
        unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("未找到同目录下的 wubi-ai.exe。"),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    let result = std::process::Command::new(exe)
        .args(["--screen", mode])
        .creation_flags(0x0800_0000)
        .spawn();
    if let Err(error) = result {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from(format!("无法启动截图工具：{error}")),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
}

/// The autosave folder must already exist and be on a local drive. The
/// screenshot process repeats this check before every write.
fn local_folder(text: &str) -> Result<PathBuf, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("请选择本机已存在的文件夹".into());
    }
    if text.starts_with(r"\\") || text.starts_with("//") || text.contains("://") {
        return Err("不支持网络路径".into());
    }
    let path = PathBuf::from(text);
    if !path.is_dir() {
        return Err("文件夹不存在或不是文件夹".into());
    }
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        if let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind() {
            let root = format!("{}:\\", letter as char);
            let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
            if unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) } == DRIVE_REMOTE {
                return Err("不支持网络驱动器上的文件夹".into());
            }
        }
    }
    Ok(path)
}

fn autosave_state_text(enabled: bool, dir: &str) -> String {
    if !enabled {
        return "自动保存已关闭：截图只留在内存和剪贴板。".into();
    }
    match local_folder(dir) {
        Ok(path) => format!("已开启：复制成功后保存到 {}", path.display()),
        Err(error) => format!("已开启，但目录不可用：{error}；复制时会提示且不会写盘。"),
    }
}

fn update_autosave_state(hwnd: HWND) {
    let enabled = checked(hwnd, ID_SCREEN_AUTOSAVE);
    let dir = ui::window_text(item(hwnd, ID_SCREEN_AUTOSAVE_DIR));
    set_text(
        hwnd,
        ID_SCREEN_AUTOSAVE_STATE,
        &autosave_state_text(enabled, &dir),
    );
}

fn autosave_enabled_changed(hwnd: HWND) {
    let enabled = checked(hwnd, ID_SCREEN_AUTOSAVE);
    if !save_dword(SCREENSHOT_AUTOSAVE, u32::from(enabled)) {
        unsafe {
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from("无法保存自动保存开关。"),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
    update_autosave_state(hwnd);
}

fn autosave_dir_changed(hwnd: HWND) {
    let dir = ui::window_text(item(hwnd, ID_SCREEN_AUTOSAVE_DIR));
    // Store the typed value even when it is not usable yet, so the warning and
    // the actual save attempt agree. The screenshot side refuses network paths.
    if dir.trim().is_empty() {
        let _ = delete_registry_value(SCREENSHOT_AUTOSAVE_DIR);
    } else {
        let _ = save_string(SCREENSHOT_AUTOSAVE_DIR, dir.trim());
    }
    update_autosave_state(hwnd);
}

fn choose_autosave_dir(hwnd: HWND) {
    let mut display = [0u16; 260];
    let title: Vec<u16> = "选择自动保存截图的文件夹\0".encode_utf16().collect();
    let info = BROWSEINFOW {
        hwndOwner: hwnd,
        pszDisplayName: PWSTR(display.as_mut_ptr()),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..Default::default()
    };
    let pidl = unsafe { SHBrowseForFolderW(&info) };
    if pidl.is_null() {
        return;
    }
    let mut buffer = [0u16; 260];
    let ok = unsafe { SHGetPathFromIDListW(pidl, &mut buffer) }.as_bool();
    unsafe { CoTaskMemFree(Some(pidl as *const c_void)) };
    if !ok {
        return;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    let path = match local_folder(&text) {
        Ok(path) => path,
        Err(error) => {
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    &HSTRING::from(format!("不能使用该文件夹：{error}")),
                    &HSTRING::from(TITLE),
                    MB_OK | MB_ICONWARNING,
                );
            }
            return;
        }
    };
    let text = path.to_string_lossy().to_string();
    unsafe {
        let _ = SetWindowTextW(
            item(hwnd, ID_SCREEN_AUTOSAVE_DIR),
            &HSTRING::from(&text),
        );
    }
    let _ = save_string(SCREENSHOT_AUTOSAVE_DIR, &text);
    set_checked(hwnd, ID_SCREEN_AUTOSAVE, true);
    let _ = save_dword(SCREENSHOT_AUTOSAVE, 1);
    update_autosave_state(hwnd);
}

fn choose_general_model(hwnd: HWND) {
    let mut buffer = [0u16; 32768];
    if let Some(current) = read_string(AI_GENERAL_MODEL_PATH) {
        let wide: Vec<u16> = current.encode_utf16().collect();
        let n = wide.len().min(buffer.len() - 1);
        buffer[..n].copy_from_slice(&wide[..n]);
    }
    let mut filter: Vec<u16> = "Qwen3 GGUF 模型 (*.gguf)\0*.gguf\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let path = String::from_utf16_lossy(&buffer[..len]);
        if save_string(AI_GENERAL_MODEL_PATH, &path) {
            unsafe {
                let _ = SetWindowTextW(item(hwnd, ID_AI_GENERAL_MODEL), &HSTRING::from(path));
            }
            probe_stale(hwnd);
        } else {
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    w!("无法保存通用模型路径。"),
                    &HSTRING::from(TITLE),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
}

fn table_action(hwnd: HWND, id: i32) {
    let result = (|| -> std::io::Result<String> {
        let user = user_tables::user_table_path()?;
        // Restoring must also work if the current user table is corrupt.
        let store = wubi_lex::user_table_store::UserTableStore::new(user);
        match id {
            ID_TABLE_BACKUP => {
                let Some(path) = choose_yaml(hwnd, true) else {
                    return Ok(String::new());
                };
                store.backup_to(&path)?;
                Ok(format!("用户码表和联想数据已备份到：\n{}", path.display()))
            }
            ID_TABLE_RESTORE => {
                let Some(path) = choose_yaml(hwnd, false) else {
                    return Ok(String::new());
                };
                let inspected = wubi_lex::user_table_store::ValidatedBackup::open(&path)?;
                let target = store.prepare_restore()?;
                let summary = user_tables::TableManager::summary(inspected.table());
                let answer = unsafe {
                    MessageBoxW(Some(hwnd),&HSTRING::from(format!("已通过格式与校验和校验。\n{summary}\n\n新版备份将同时恢复联想学习数据；旧版纯码表备份会保留现有联想数据。恢复前会保留当前文件，是否继续？")),&HSTRING::from("恢复用户数据"),MB_OKCANCEL|MB_ICONQUESTION)
                };
                if answer != IDOK {
                    return Ok(String::new());
                }
                let kept = store.restore(&target, &inspected)?;
                Ok(match kept {
                    Some(p) => format!(
                        "恢复成功。恢复前的用户数据已保留；原码表位于：\n{}",
                        p.display()
                    ),
                    None => "恢复成功（此前没有用户码表；联想数据如被替换也已另行保留）。".into(),
                })
            }
            ID_TABLE_RESET => {
                let mut snapshot = store.load()?;
                let answer = unsafe {
                    MessageBoxW(
                        Some(hwnd),
                        &HSTRING::from(
                            "将清空全部用户增删和排序记录。建议先使用“备份码表”。是否继续？",
                        ),
                        &HSTRING::from("清空用户码表"),
                        MB_OKCANCEL | MB_ICONQUESTION,
                    )
                };
                if answer != IDOK {
                    return Ok(String::new());
                }
                snapshot.table = Default::default();
                store.save(&mut snapshot)?;
                Ok("用户码表已恢复为空。".into())
            }
            _ => Ok(String::new()),
        }
    })();
    match result {
        Ok(s) if !s.is_empty() => unsafe {
            MessageBoxW(Some(hwnd), &HSTRING::from(s), &HSTRING::from(TITLE), MB_OK);
        },
        Err(e) => unsafe {
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from(e.to_string()),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        },
        _ => {}
    }
}

fn clear_association_learning(hwnd: HWND) {
    let answer = unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from("将永久清除全部联想学习记录，是否继续？"),
            &HSTRING::from("清除联想学习记录"),
            MB_OKCANCEL | MB_ICONQUESTION,
        )
    };
    if answer != IDOK {
        return;
    }
    let result = user_tables::user_table_path().and_then(|path| {
        wubi_lex::user_table_store::UserTableStore::new(path)
            .association_store()
            .clear()
    });
    let (text, flags) = match result {
        Ok(()) => ("联想学习记录已清除。".to_owned(), MB_OK),
        Err(e) => (e.to_string(), MB_OK | MB_ICONWARNING),
    };
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            &HSTRING::from(TITLE),
            flags,
        );
    }
}

fn on_command(hwnd: HWND, id: i32, code: u32) {
    // SetWindowTextW on the read-only model edit sends synchronous notifications.
    // These are not user edits and must not re-enter the settings store.
    if matches!(
        id,
        ID_AI_MODEL
            | ID_AI_STATE
            | ID_AI_GENERAL_MODEL
            | ID_AI_OCR_MODEL
            | ID_AI_OCR_PROJECTOR
            | ID_AI_VISION_PROJECTOR
    ) {
        return;
    }
    if code == BN_CLICKED && id == ID_THEME {
        cycle_theme(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_ASSOCIATION_CLEAR {
        clear_association_learning(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_BROWSE {
        choose_model(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_HYMT_SAVE {
        save_hy_mt_template(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_HYMT_RESET {
        reset_hy_mt_template(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_PROBE {
        start_probe(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_REFRESH {
        refresh_status(hwnd);
        return;
    }
    if code == BN_CLICKED {
        if let Some((purpose, action)) = manage_command(id) {
            start_manage(hwnd, purpose, action);
            return;
        }
    }
    if code == BN_CLICKED && id == ID_AI_RELEASE {
        release_model(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_GENERAL_BROWSE {
        choose_general_model(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_OCR_MODEL_BROWSE {
        choose_ocr_file(hwnd, AI_OCR_MODEL_PATH, ID_AI_OCR_MODEL, "识字模型");
        return;
    }
    if code == BN_CLICKED && id == ID_AI_OCR_PROJECTOR_BROWSE {
        choose_ocr_file(
            hwnd,
            AI_OCR_PROJECTOR_PATH,
            ID_AI_OCR_PROJECTOR,
            "Paddle Projector",
        );
        return;
    }
    if code == BN_CLICKED && id == ID_AI_VISION_PROJECTOR_BROWSE {
        choose_ocr_file(
            hwnd,
            AI_VISION_PROJECTOR_PATH,
            ID_AI_VISION_PROJECTOR,
            "Qwen 视觉投影",
        );
        return;
    }
    if code == BN_CLICKED && matches!(id, ID_SCREEN_OCR | ID_SCREEN_TRANSLATE | ID_SCREEN_TABLE) {
        let mode = match id {
            ID_SCREEN_TRANSLATE => "translate",
            ID_SCREEN_TABLE => "table",
            _ => "ocr",
        };
        launch_screen(hwnd, mode);
        return;
    }
    if code == BN_CLICKED && id == ID_SCREEN_AUTOSAVE {
        autosave_enabled_changed(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_SCREEN_AUTOSAVE_BROWSE {
        choose_autosave_dir(hwnd);
        return;
    }
    if code == EN_CHANGE && id == ID_SCREEN_AUTOSAVE_DIR {
        autosave_dir_changed(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_AI_COMMANDS {
        command_editor::open(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_TABLE_MANAGE {
        editor::open(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_ENGLISH_EDIT {
        english_editor::open(hwnd);
        return;
    }
    if code == BN_CLICKED && matches!(id, ID_ENGLISH_IMPORT | ID_ENGLISH_EXPORT) {
        english_editor::transfer(hwnd, id == ID_ENGLISH_EXPORT);
        return;
    }
    if code == BN_CLICKED && id == ID_ENGLISH_CLEAR {
        english_editor::clear(hwnd);
        return;
    }
    if code == BN_CLICKED && matches!(id, ID_TABLE_BACKUP | ID_TABLE_RESTORE | ID_TABLE_RESET) {
        table_action(hwnd, id);
        return;
    }
    let changed = CONFIG.with(|config| {
        let mut config = config.borrow_mut();
        let picked = code == CBN_SELCHANGE;
        let clicked = code == BN_CLICKED;
        match id {
            ID_DEFAULT_MODE if picked => config.default_english = selection(hwnd, id) == 1,
            ID_INPUT_MODE if picked => {
                config.pinyin_mix = selection(hwnd, id) == 1;
                select(hwnd, ID_AUTO_FINALIZE, auto_finalize(&config));
            }
            ID_ORDER if picked => {
                config.order = match selection(hwnd, id) {
                    1 => CandidateOrder::PinyinFirst,
                    2 => CandidateOrder::Frequency,
                    _ => CandidateOrder::WubiFirst,
                }
            }
            ID_FIFTH if clicked => config.fifth = checked(hwnd, id),
            ID_GROUP if clicked => config.group = checked(hwnd, id),
            ID_DEDUP if clicked => config.dedup = checked(hwnd, id),
            ID_ENGLISH_ENABLE if clicked => config.english_enabled = checked(hwnd, id),
            ID_ENGLISH_RAW if clicked => config.english_raw = checked(hwnd, id),
            ID_ENGLISH_CANDIDATES if clicked => config.english_candidates = checked(hwnd, id),
            ID_ENGLISH_PROTECT if clicked => config.english_protect = checked(hwnd, id),
            ID_ENGLISH_LEARN if clicked => config.english_learn = checked(hwnd, id),
            ID_ENGLISH_SPACE if clicked => config.english_space = checked(hwnd, id),
            ID_ENGLISH_CASE if clicked => config.english_case = checked(hwnd, id),
            ID_ENGLISH_MODE if picked => config.english_mode = selection(hwnd, id).min(2) as u32,
            ID_AUTO_FINALIZE if picked => {
                let policy = selection(hwnd, id);
                let on = policy != 2;
                if on {
                    config.always_commit = policy == 1;
                }
                if config.pinyin_mix {
                    config.auto_finalize_for_mix = on;
                } else {
                    config.auto_finalize = on;
                }
            }
            ID_ENTER if picked => {
                config.enter_action =
                    ENTER_ACTIONS[selection(hwnd, id).min(ENTER_ACTIONS.len() - 1)];
            }
            ID_PINYIN_CAND_CODE if clicked => config.pinyin_cand_code = checked(hwnd, id),
            ID_WUBI_CAND_PINYIN if clicked => config.wubi_cand_pinyin = checked(hwnd, id),
            ID_DIGIT_PUNCT if clicked => config.digit_punct = checked(hwnd, id),
            ID_PUNCT_KEY if clicked => config.punct_key = checked(hwnd, id),
            ID_SHAPE_KEY if clicked => config.shape_key = checked(hwnd, id),
            ID_CANDIDATES if picked => {
                config.max_candidates =
                    (MIN_CANDIDATES + selection(hwnd, id) as u32).min(MAX_CANDIDATES_LIMIT);
            }
            ID_EMOJI if clicked => config.emoji_button = checked(hwnd, id),
            ID_ASSOCIATION if clicked => config.association = checked(hwnd, id),
            ID_ASSOCIATION_CHAIN if clicked => config.association_chain = checked(hwnd, id),
            ID_ASSOCIATION_LEARN if clicked => config.association_learn = checked(hwnd, id),
            ID_ASSOCIATION_SINGLE if clicked => config.association_single = checked(hwnd, id),
            ID_ASSOCIATION_SIZE if picked => {
                config.association_size =
                    (MIN_CANDIDATES + selection(hwnd, id) as u32).min(MAX_CANDIDATES_LIMIT);
            }
            ID_AI_ENABLE if clicked => config.ai_enabled = checked(hwnd, id),
            ID_AI_CPU_ONLY if clicked => config.ai_cpu_only = checked(hwnd, id),
            ID_AI_IDLE if picked => {
                config.ai_idle_seconds = AI_IDLE_SECONDS_VALUES
                    [selection(hwnd, id).min(AI_IDLE_SECONDS_VALUES.len() - 1)];
            }
            ID_AI_HOTKEY_ENABLE if clicked => config.ai_hotkey_enabled = checked(hwnd, id),
            ID_SCREEN_HOTKEY if code == EN_CHANGE => {
                let value = unsafe { SendMessageW(item(hwnd, id), HKM_GETHOTKEY, None, None) }.0;
                let key = from_hotkey_control(value as usize);
                if !valid_global_hotkey(key) || key == config.screenshot_hotkey {
                    return None;
                }
                config.screenshot_hotkey = key;
            }
            ID_AI_TRANSLATE_KEY if code == EN_CHANGE => {
                let value = unsafe { SendMessageW(item(hwnd, id), HKM_GETHOTKEY, None, None) }.0;
                let key = from_hotkey_control(value as usize);
                // Half-typed combinations such as Ctrl alone are not saved.
                if !valid_hotkey(key) || key == config.ai_translate_key {
                    return None;
                }
                config.ai_translate_key = key;
            }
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
                let _ = delete_registry_value(SCREENSHOT_AUTOSAVE);
                let _ = delete_registry_value(SCREENSHOT_AUTOSAVE_DIR);
                set_checked(hwnd, ID_SCREEN_AUTOSAVE, false);
                unsafe {
                    let _ = SetWindowTextW(
                        item(hwnd, ID_SCREEN_AUTOSAVE_DIR),
                        &HSTRING::from(""),
                    );
                }
            }
            _ => return None,
        }
        Some(config.clone())
    });
    if let Some(config) = changed {
        if id == ID_RESTORE {
            show_config(hwnd, &config);
            update_autosave_state(hwnd);
        }
        if id == ID_AI_ENABLE {
            ensure_ai_running(config.ai_enabled);
        }
        if id == ID_AI_CPU_ONLY {
            show_model(hwnd, &model_path(), config.ai_cpu_only);
        }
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

/// Repaints only the selected category; native controls paint themselves.
fn paint(hwnd: HWND) {
    let Some(buffer) = ui::Buffer::begin(hwnd) else {
        return;
    };
    paint_scene(buffer.hdc, buffer.rect, hwnd);
    buffer.finish(hwnd);
}

fn paint_scene(hdc: HDC, rect: RECT, hwnd: HWND) {
    let palette = ui::palette();
    let scale = ui::metrics(hwnd).scale();
    let px = |value: i32| (value as f32 * scale).round() as i32;
    ui::fill(hdc, rect, palette.canvas);
    if hwnd != viewport(hwnd) {
        return;
    }
    let (cards, offset, card_x, card_width) = PAGE.with(|page| {
        let page = page.borrow();
        (
            page.cards.clone(),
            page.offset,
            page.card_x - page.x_offset,
            page.card_width,
        )
    });
    for card in cards
        .into_iter()
        .filter(|card| card.anchor == ACTIVE.with(Cell::get))
    {
        let top = card.y - offset;
        if top >= rect.bottom || top + card.height <= 0 {
            continue;
        }
        let card_rect = RECT {
            left: card_x,
            top,
            right: card_x + card_width,
            bottom: top + card.height,
        };
        ui::rounded(hdc, card_rect, px(12), palette.surface, palette.border, 1);
    }
}

fn on_control_color(_msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hdc = HDC(wparam.0 as *mut c_void);
    let control = HWND(lparam.0 as *mut c_void);
    let mut class = [0u16; 32];
    let length = unsafe { GetClassNameW(control, &mut class) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..length.min(class.len())]);
    let id = unsafe { GetDlgCtrlID(control) };
    let palette = ui::palette();
    let (background, foreground, opaque) = if class.eq_ignore_ascii_case("Edit") {
        (palette.surface_alt, palette.text, true)
    } else if class.eq_ignore_ascii_case("ListBox") {
        (palette.surface, palette.text, true)
    } else if id == ID_MUTED
        || id == ID_HINT
        || id == ID_AI_STATE
        || id == ID_AI_PROBE_STATE
        || id == ID_AI_STATUS_MEMORY
        || id == ID_AI_STATUS_STATE
        || id == ID_AI_MANAGE_STATE
        || (ID_AI_META_TRANSLATION..=ID_AI_META_VISION).contains(&id)
        || (ID_AI_STATUS_TRANSLATION..=ID_AI_STATUS_VISION).contains(&id)
    {
        (palette.surface, palette.text_muted, true)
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

fn button_kind(id: i32) -> ui::ButtonKind {
    match id {
        ID_TABLE_MANAGE => ui::ButtonKind::Primary,
        ID_ASSOCIATION_CLEAR | ID_TABLE_RESET | ID_RESTORE => ui::ButtonKind::Danger,
        _ => ui::ButtonKind::Secondary,
    }
}

fn on_draw_item(hwnd: HWND, lparam: LPARAM) {
    let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
    let id = item.CtlID as i32;
    let button = item.hwndItem;
    let text = ui::window_text(button);
    let scale = ui::metrics(hwnd).scale();
    let fonts = ui::Fonts::for_scale(scale);
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    ui::push_button(
        item.hDC,
        button,
        &text,
        button_kind(id),
        focused,
        pressed,
        disabled,
        fonts,
    );
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NOTIFY => {
            if lparam.0 != 0 {
                let notification = &*(lparam.0 as *const NMHDR);
                let tab = TABS.with(|tabs| tabs.borrow().tab);
                if notification.hwndFrom == tab && notification.code == TCN_SELCHANGE {
                    let index = SendMessageW(tab, TCM_GETCURSEL, None, None).0;
                    if index >= 0 {
                        select_section(hwnd, index as usize);
                    }
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            on_command(hwnd, id, code);
            LRESULT(0)
        }
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DRAWITEM => {
            on_draw_item(hwnd, lparam);
            LRESULT(0)
        }
        // Labels, check boxes and fields follow the active palette. Native
        // controls keep their own behaviour; only the surface colours change.
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            on_control_color(msg, wparam, lparam)
        }
        WM_VSCROLL => {
            on_vscroll(hwnd, SCROLLBAR_COMMAND((wparam.0 & 0xFFFF) as i32));
            LRESULT(0)
        }
        // `IsDialogMessageW` routes Tab here. A dialog procedure would move the
        // focus; a plain window class has none, so it is done here and the page
        // then follows the focus.
        WM_NEXTDLGCTL => {
            let target = if lparam.0 != 0 {
                Some(HWND(wparam.0 as *mut c_void))
            } else {
                next_tab_stop(unsafe { GetFocus() }, wparam.0 == 0)
            };
            if let Some(target) = target {
                let _ = SetFocus(Some(target));
                if GetFocus() == target {
                    reveal_focused(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            on_wheel(hwnd, ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32);
            LRESULT(0)
        }
        WM_SIZE => {
            layout_tabs(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            if current_mode() == ThemeMode::System {
                apply_theme(hwnd);
            }
            LRESULT(0)
        }
        WM_AI_PROBE_DONE => {
            let generation = wparam.0 as u64;
            if generation == probe_generation().load(Ordering::Acquire) {
                if let Some(report) = take_probe(generation) {
                    apply_probe(hwnd, &report);
                }
            }
            LRESULT(0)
        }
        WM_AI_STATUS_DONE => {
            let generation = wparam.0 as u64;
            if generation == status_generation().load(Ordering::Acquire)
                && ACTIVE.with(Cell::get) == AI_SECTION
            {
                if let Some(result) = take_status(generation) {
                    match result {
                        Ok(snapshots) => apply_status(hwnd, &snapshots),
                        Err(_) => apply_status_failure(hwnd),
                    }
                }
            }
            LRESULT(0)
        }
        WM_AI_MANAGE_DONE => {
            let generation = wparam.0 as u64;
            if generation == manage_generation().load(Ordering::Acquire) {
                if let Some((action, result)) = take_manage(generation) {
                    if ACTIVE.with(Cell::get) == AI_SECTION {
                        apply_manage(hwnd, action, result);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == AI_STATUS_TIMER && ACTIVE.with(Cell::get) == AI_SECTION {
                refresh_status(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // Discard background results that would otherwise post into a
            // recycled window handle after this settings window closes.
            stop_status_timer(hwnd);
            probe_generation().fetch_add(1, Ordering::AcqRel);
            status_generation().fetch_add(1, Ordering::AcqRel);
            manage_generation().fetch_add(1, Ordering::AcqRel);
            TABS.with(|tabs| *tabs.borrow_mut() = TabState::default());
            PAGE.with(|page| *page.borrow_mut() = Page::default());
            ACTIVE.with(|active| active.set(0));
            FOCUS.with(|focus| focus.set(0));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// A compact native tab shell; scrolling is confined to the category viewport.
fn window_style() -> WINDOW_STYLE {
    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
}

/// Shrinks a window to the work area and keeps it inside, so neither the title
/// bar nor the bottom of the page can end up off screen.
fn fit_to_work_area(work: RECT, current: RECT, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let width = width.min(work.right - work.left).max(1);
    let height = height.min(work.bottom - work.top).max(1);
    let x = current
        .left
        .clamp(work.left, (work.right - width).max(work.left));
    let y = current
        .top
        .clamp(work.top, (work.bottom - height).max(work.top));
    (x, y, width, height)
}

fn place_on_work_area(hwnd: HWND, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut current = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut current) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ =
        unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
    let work = info.rcWork;
    let work = if work.right > work.left && work.bottom > work.top {
        work
    } else {
        // Without monitor information the primary display is the best guess.
        RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(width),
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(height),
        }
    };
    fit_to_work_area(work, current, width, height)
}

#[test]
fn settings_dialog_builds_with_real_notifications() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetWindowLongW, IsWindowVisible, CB_GETCOUNT, GWL_STYLE,
    };
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS | ICC_TAB_CLASSES,
        };
        assert!(InitCommonControlsEx(&controls).as_bool());
        let name = w!("WubiSettingsDialogTest");
        let module = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: module,
            lpszClassName: name,
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            name,
            w!(""),
            WS_OVERLAPPED | WS_CAPTION,
            0,
            0,
            600,
            900,
            None,
            None,
            Some(module),
            None,
        )
        .unwrap();
        assert!(build(hwnd) > 0);
        let _ = ShowWindow(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
        // Every feature is still built; exactly one category is visible.
        for id in ID_DEFAULT_MODE..=ID_AI_RELEASE {
            assert!(!item(hwnd, id).is_invalid(), "missing control {id}");
        }
        for index in 0..SECTIONS.len() {
            select_section(hwnd, index);
            PAGE.with(|page| {
                for child in &page.borrow().children {
                    assert_eq!(
                        IsWindowVisible(child.hwnd).as_bool(),
                        child.section == index
                    );
                }
            });
        }
        for id in [ID_TABS, ID_THEME] {
            assert!(
                IsWindowVisible(item(hwnd, id)).as_bool(),
                "missing shell control {id}"
            );
        }
        // The release button is reachable with Tab, not only by mouse.
        assert_ne!(
            GetWindowLongW(item(hwnd, ID_AI_RELEASE), GWL_STYLE) & WS_TABSTOP.0 as i32,
            0
        );
        assert_eq!(
            SendMessageW(item(hwnd, ID_INPUT_MODE), CB_GETCOUNT, None, None).0,
            2
        );
        assert_eq!(
            SendMessageW(item(hwnd, ID_ENTER), CB_GETCOUNT, None, None).0,
            3
        );
        DestroyWindow(hwnd).unwrap();
        UnregisterClassW(name, Some(module)).unwrap();
    }
}

#[test]
fn ai_management_center_has_an_entry_and_four_role_rows() {
    let name = w!("WubiSettingsAiCenterTest");
    let (hwnd, module) = open_test_window(name, 720, 600);
    select_section(hwnd, 4);
    let probe = item(hwnd, ID_AI_PROBE);
    assert!(!probe.is_invalid());
    assert!(ui::window_text(probe).contains("检测模型元数据"));
    assert!(
        page_tab_stops().contains(&probe),
        "the detection entry must be keyboard reachable"
    );
    assert!(ui::window_text(item(hwnd, ID_AI_PROBE_STATE)).contains("尚未检测"));
    for (id, role) in [
        (ID_AI_META_TRANSLATION, "翻译"),
        (ID_AI_META_GENERAL, "通用指令"),
        (ID_AI_META_OCR, "OCR"),
        (ID_AI_META_VISION, "视觉理解"),
    ] {
        let row = item(hwnd, id);
        assert!(!row.is_invalid(), "missing row {id}");
        let text = ui::window_text(row);
        assert!(text.contains(role), "row {id} does not name its role");
        assert!(text.contains("尚未检测"));
    }
    close_test_window(hwnd, name, module);
}

#[test]
fn ai_management_center_has_status_rows_operations_and_idle_choice() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, CB_GETCOUNT, GWL_STYLE, WS_DISABLED,
    };
    let name = w!("WubiSettingsAiStatusTest");
    let (hwnd, module) = open_test_window(name, 720, 700);
    select_section(hwnd, 4);
    for purpose in Purpose::ALL {
        let row = item(hwnd, status_control(purpose));
        assert!(!row.is_invalid(), "missing status row for {purpose:?}");
        assert!(
            ui::window_text(row).contains(ai_center::role_name(purpose)),
            "status row for {purpose:?} does not name its role"
        );
        for action in [
            ManageAction::Load,
            ManageAction::Unload,
            ManageAction::Test,
        ] {
            let button = item(hwnd, manage_control(purpose, action));
            assert!(
                !button.is_invalid(),
                "missing {action:?} button for {purpose:?}"
            );
            assert_ne!(
                unsafe { GetWindowLongW(button, GWL_STYLE) } & WS_DISABLED.0 as i32,
                0,
                "{action:?}/{purpose:?} must start disabled until a status arrives"
            );
        }
    }
    let idle = item(hwnd, ID_AI_IDLE);
    assert!(!idle.is_invalid());
    assert_eq!(
        unsafe { SendMessageW(idle, CB_GETCOUNT, None, None) }.0,
        6
    );
    assert_eq!(selection(hwnd, ID_AI_IDLE), idle_index(60));
    assert_eq!(idle_index(0), 0);
    assert_eq!(idle_index(600), 5);
    assert_eq!(idle_index(15), 2, "an unknown value shows the 60 s default");
    close_test_window(hwnd, name, module);
}

#[test]
fn autosave_folder_accepts_only_existing_local_directories() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    assert!(local_folder(&dir.to_string_lossy()).is_ok());
    for bad in [r"\\server\share", r"//server/share", r"\\?\UNC\server\share"] {
        let error = local_folder(bad).unwrap_err();
        assert!(error.contains("网络"), "{bad}: {error}");
    }
    assert!(local_folder("").is_err());
    assert!(local_folder(&dir.join("missing-folder").to_string_lossy()).is_err());
    assert!(
        local_folder(&exe.to_string_lossy()).is_err(),
        "a file is not a save directory"
    );
    assert!(autosave_state_text(false, "").contains("已关闭"));
    assert!(autosave_state_text(true, &dir.to_string_lossy()).contains("已开启"));
}

#[test]
fn default_screenshot_hotkey_round_trips_through_the_hotkey_control() {
    let key = wubi_ime_core::config::DEFAULT_SCREENSHOT_HOTKEY;
    assert_eq!(from_hotkey_control(to_hotkey_control(key)), key);
    assert_eq!(to_hotkey_control(key) & 0xff, 0x71);
    assert!(valid_global_hotkey(key));
    let custom = HOTKEY_CTRL | HOTKEY_SHIFT | 'J' as u32;
    assert_eq!(from_hotkey_control(to_hotkey_control(custom)), custom);
    assert!(valid_global_hotkey(custom));
}

#[test]
fn management_buttons_map_to_one_purpose_and_action() {
    assert_eq!(
        manage_command(ID_AI_LOAD_OCR),
        Some((Purpose::Ocr, ManageAction::Load))
    );
    assert_eq!(
        manage_command(ID_AI_UNLOAD_GENERAL),
        Some((Purpose::General, ManageAction::Unload))
    );
    assert_eq!(
        manage_command(ID_AI_TEST_VISION),
        Some((Purpose::Vision, ManageAction::Test))
    );
    assert_eq!(manage_command(ID_AI_REFRESH), None);
    assert_eq!(manage_command(ID_AI_PROBE), None);
}

/// A real settings window, smaller than its page, for the scroll tests.
#[cfg(test)]
fn open_test_window(name: PCWSTR, width: i32, height: i32) -> (HWND, HINSTANCE) {
    open_scaled_test_window(name, width, height, None)
}

#[cfg(test)]
fn open_scaled_test_window(
    name: PCWSTR,
    width: i32,
    height: i32,
    scale: Option<f32>,
) -> (HWND, HINSTANCE) {
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS | ICC_TAB_CLASSES,
        };
        assert!(InitCommonControlsEx(&controls).as_bool());
        let module = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: module,
            lpszClassName: name,
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            name,
            w!(""),
            window_style(),
            0,
            0,
            width,
            height,
            None,
            None,
            Some(module),
            None,
        )
        .unwrap();
        assert!(scale.map_or_else(|| build(hwnd), |scale| build_at_scale(hwnd, scale)) > 0);
        let _ = ShowWindow(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
        (hwnd, module)
    }
}

#[cfg(test)]
fn close_test_window(hwnd: HWND, name: PCWSTR, module: HINSTANCE) {
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(name, Some(module));
    }
}

/// Screen top of a control; only differences are meaningful.
#[cfg(test)]
fn screen_top(hwnd: HWND, id: i32) -> i32 {
    let mut rect = RECT::default();
    let _ = unsafe { GetWindowRect(item(hwnd, id), &mut rect) };
    rect.top
}

#[cfg(test)]
fn page_of(control: HWND) -> Child {
    PAGE.with(|page| {
        *page
            .borrow()
            .children
            .iter()
            .find(|child| child.hwnd == control)
            .expect("control is part of the page")
    })
}

#[cfg(test)]
fn wheel_wparam(delta: i32) -> WPARAM {
    WPARAM(((delta as u16 as u32) as usize) << 16)
}

#[test]
fn a_narrow_screen_window_scrolls_to_the_last_control() {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE};
    let name = w!("WubiSettingsScrollTest");
    let (hwnd, module) = open_test_window(name, 600, 260);
    let content = PAGE.with(|page| page.borrow().content);
    let visible = page_height(hwnd);
    // The page is taller than the window, and the initial size is the small
    // window: what a 125% laptop screen forces.
    assert!(content > visible, "content {content} vs client {visible}");
    assert_eq!(scroll_limit(hwnd), content - visible);
    assert_ne!(
        unsafe { GetWindowLongW(viewport(hwnd), GWL_STYLE) } & WS_VSCROLL.0 as i32,
        0,
        "the category viewport must carry a native vertical scroll bar"
    );

    let before = screen_top(hwnd, ID_DIGIT_PUNCT);
    unsafe {
        SendMessageW(
            hwnd,
            WM_VSCROLL,
            Some(WPARAM(SB_BOTTOM.0 as usize)),
            Some(LPARAM(0)),
        )
    };
    let limit = content - visible;
    assert_eq!(PAGE.with(|page| page.borrow().offset), limit);
    assert_eq!(
        before - screen_top(hwnd, ID_DIGIT_PUNCT),
        limit,
        "the controls must move by exactly one page"
    );

    // Everything, including the last line of the page, is inside the client area.
    let last = PAGE.with(|page| {
        *page
            .borrow()
            .children
            .iter()
            .rfind(|child| child.section == 0)
            .unwrap()
    });
    let top = last.y - limit;
    assert!(top >= 0, "the last control starts above the client area");
    assert!(
        top + last.height <= visible,
        "the last control ends at {} in a {} px page",
        top + last.height,
        visible
    );
    assert_eq!(PAGE.with(|page| page.borrow().offset), scroll_limit(hwnd));
    // Growing the window clamps the page. The controls must follow that new
    // offset instead of staying at the old scrolled position.
    let bottom_top = screen_top(hwnd, ID_DIGIT_PUNCT);
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            hwnd,
            None,
            0,
            0,
            600,
            900,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
        )
        .unwrap();
    }
    let taller_limit = scroll_limit(hwnd);
    assert!(
        taller_limit < limit,
        "the taller window must need less scrolling"
    );
    let moved = limit - taller_limit;
    assert_eq!(
        screen_top(hwnd, ID_DIGIT_PUNCT) - bottom_top,
        moved,
        "controls follow the clamped page offset"
    );
    // The size the window opens with is clamped to this monitor's work area.
    let (.., width, height) = place_on_work_area(hwnd, 560, 100_000);
    assert!(width > 0 && width <= 560);
    assert!(
        height > 0 && height < 100_000,
        "the work area must cap the height"
    );
    close_test_window(hwnd, name, module);
}

#[test]
fn the_wheel_scrolls_the_page_and_not_the_combo_under_it() {
    let name = w!("WubiSettingsWheelTest");
    let (hwnd, module) = open_test_window(name, 600, 260);
    let combo = item(hwnd, ID_INPUT_MODE);
    select(hwnd, ID_INPUT_MODE, 1);
    let chosen = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
    assert_eq!(chosen, 1);

    let line = PAGE.with(|page| page.borrow().line);
    assert!(line > 0);
    unsafe {
        SendMessageW(
            combo,
            WM_MOUSEWHEEL,
            Some(wheel_wparam(-(WHEEL_DELTA as i32))),
            Some(LPARAM(0)),
        )
    };
    assert_eq!(
        PAGE.with(|page| page.borrow().offset),
        line,
        "one notch is one line"
    );
    // The combo has focus whenever the pointer is over it; the wheel must not
    // change the value the user picked.
    assert_eq!(
        unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0,
        chosen,
        "the wheel changed the combo selection"
    );

    let mut info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        ..Default::default()
    };
    let _ = unsafe { GetScrollInfo(viewport(hwnd), SB_VERT, &mut info) };
    assert_eq!(info.nPos, line, "the scroll bar thumb follows the page");

    // The wheel over any other control scrolls the page too, and up again.
    unsafe {
        SendMessageW(
            item(hwnd, ID_FIFTH),
            WM_MOUSEWHEEL,
            Some(wheel_wparam(WHEEL_DELTA as i32)),
            Some(LPARAM(0)),
        )
    };
    assert_eq!(PAGE.with(|page| page.borrow().offset), 0);
    close_test_window(hwnd, name, module);
}

#[test]
fn a_control_below_the_page_is_scrolled_into_view() {
    let name = w!("WubiSettingsRevealTest");
    let (hwnd, module) = open_test_window(name, 600, 260);
    let visible = page_height(hwnd);
    let restore = page_of(item(hwnd, ID_DIGIT_PUNCT));
    assert_eq!(PAGE.with(|page| page.borrow().offset), 0);
    assert!(restore.y > visible, "the button starts below the window");

    reveal(hwnd, restore.hwnd);
    let scrolled = PAGE.with(|page| page.borrow().offset);
    assert!(scrolled > 0, "revealing must scroll the page");
    let top = restore.y - scrolled;
    assert!(
        top >= 0 && top + restore.height <= visible,
        "the revealed control is at {top}..{} in {visible} px",
        top + restore.height
    );

    // Tab back to the top: the page follows the focus upwards as well.
    let first = page_of(item(hwnd, ID_DEFAULT_MODE));
    reveal(hwnd, first.hwnd);
    let offset = PAGE.with(|page| page.borrow().offset);
    assert!(offset < scrolled, "the page must follow the focus upwards");
    let top = first.y - offset;
    assert!(
        top >= 0 && top + first.height <= visible,
        "the top control is at {top}..{} in {visible} px",
        top + first.height
    );
    close_test_window(hwnd, name, module);
}

#[test]
fn tab_walks_only_the_selected_page_and_wraps_at_both_ends() {
    let name = w!("WubiSettingsTabOrderTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let stops = tab_stops();
    assert!(stops.len() > 10, "only {} tab stops", stops.len());
    assert_eq!(stops[0], item(hwnd, ID_TABS));
    assert_eq!(*stops.last().unwrap(), item(hwnd, ID_THEME));
    let first_field = 1;
    assert_eq!(
        stops[first_field],
        item(hwnd, ID_DEFAULT_MODE),
        "Tab starts at the first field"
    );
    assert_eq!(stops[first_field + 1], item(hwnd, ID_INPUT_MODE));
    assert!(!stops.contains(&item(hwnd, ID_AI_RELEASE)));
    assert!(!stops.contains(&item(hwnd, ID_RESTORE)));
    // Every stop leads to the next one in layout order, and the last wraps
    // back to the first: the page scrolls after the focus, so all are reachable.
    let mut focus = stops[0];
    for expected in &stops[1..] {
        let next = next_tab_stop(focus, true).expect("a next stop");
        assert_eq!(next, *expected);
        focus = next;
    }
    assert_eq!(
        next_tab_stop(focus, true),
        Some(stops[0]),
        "Tab wraps to the top"
    );
    assert_eq!(
        next_tab_stop(stops[0], false),
        Some(*stops.last().unwrap()),
        "Shift+Tab wraps to the bottom"
    );
    // A control that cannot take the focus enters at the edge you come from.
    let label = item(hwnd, ID_AI_STATE);
    assert_eq!(next_tab_stop(label, true), Some(stops[0]));
    close_test_window(hwnd, name, module);
}

#[test]
fn native_tab_notifications_select_one_category_without_scrolling_the_header() {
    use windows::Win32::UI::Controls::TCM_GETITEMCOUNT;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let name = w!("WubiSettingsNavigationTest");
    let (hwnd, module) = open_test_window(name, 700, 300);
    let tab = item(hwnd, ID_TABS);
    let mut class = [0u16; 32];
    let length = unsafe { GetClassNameW(tab, &mut class) } as usize;
    assert_eq!(
        String::from_utf16_lossy(&class[..length]),
        "SysTabControl32"
    );
    assert_eq!(
        unsafe { SendMessageW(tab, TCM_GETITEMCOUNT, None, None) }.0,
        SECTIONS.len() as isize
    );
    let cards = PAGE.with(|page| page.borrow().cards.clone());
    assert_eq!(cards.len(), SECTIONS.len());
    for (index, card) in cards.iter().enumerate() {
        assert_eq!(card.anchor, index);
        assert!(card.height > 0);
        assert_eq!(
            card.y, cards[0].y,
            "categories are separate pages, not stacked cards"
        );
    }
    let header_top = screen_top(hwnd, ID_TABS);
    let theme_top = screen_top(hwnd, ID_THEME);
    for index in 0..SECTIONS.len() {
        unsafe {
            SendMessageW(tab, TCM_SETCURSEL, Some(WPARAM(index)), None);
            let notification = NMHDR {
                hwndFrom: tab,
                idFrom: ID_TABS as usize,
                code: TCN_SELCHANGE,
            };
            SendMessageW(
                hwnd,
                WM_NOTIFY,
                Some(WPARAM(ID_TABS as usize)),
                Some(LPARAM(&notification as *const _ as isize)),
            );
        }
        assert_eq!(ACTIVE.with(Cell::get), index);
        assert_eq!(PAGE.with(|page| page.borrow().offset), 0);
        let stops = page_tab_stops();
        PAGE.with(|page| {
            for child in &page.borrow().children {
                assert_eq!(
                    unsafe { IsWindowVisible(child.hwnd) }.as_bool(),
                    child.section == index
                );
                assert_eq!(
                    stops.contains(&child.hwnd),
                    child.tab && child.section == index
                );
            }
        });
        scroll_to(hwnd, i32::MAX);
        assert_eq!(
            ACTIVE.with(Cell::get),
            index,
            "scrolling must not change category"
        );
        assert_eq!(screen_top(hwnd, ID_TABS), header_top);
        assert_eq!(screen_top(hwnd, ID_THEME), theme_top);
    }
    close_test_window(hwnd, name, module);
}

#[test]
fn ime_theme_selection_keeps_settings_light() {
    let name = w!("WubiSettingsThemeTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let original = current_mode();
    for mode in ThemeMode::ALL {
        THEME_MODE.with(|slot| slot.set(mode));
        apply_theme(hwnd);
        assert!(!ui::is_dark());
        assert_eq!(ime_theme_label(), format!("输入法{}", mode.footer_label()));
    }
    THEME_MODE.with(|slot| slot.set(original));
    apply_theme(hwnd);
    close_test_window(hwnd, name, module);
}

#[test]
fn selected_page_stays_light_for_both_ime_palettes() {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetPixel, SelectObject,
    };
    let name = w!("WubiSettingsPaintTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let scale = ui::metrics(hwnd).scale();
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let (width, height) = (px(WIDTH), px(640));
    let screen = unsafe { GetDC(None) };
    let memory = unsafe { CreateCompatibleDC(Some(screen)) };
    let bitmap = unsafe { CreateCompatibleBitmap(screen, width, height) };
    let old = unsafe { SelectObject(memory, bitmap.into()) };
    let original = current_mode();
    let palette = &theme::LIGHT;
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        THEME_MODE.with(|slot| slot.set(mode));
        apply_theme(hwnd);
        // Exercise the actual WM_PAINT buffer transfer, not only paint_scene.
        let page = viewport(hwnd);
        ui::invalidate(page);
        unsafe {
            SendMessageW(page, WM_PAINT, None, None);
            let dc = GetDC(Some(page));
            let canvas = GetPixel(dc, px(6), px(6));
            // WS_CLIPCHILDREN excludes the heading starting at INNER_X.
            let card = GetPixel(dc, px(CARD_X + CARD_PAD / 2), px(32));
            ReleaseDC(Some(page), dc);
            assert_eq!(
                canvas.0,
                palette.canvas.colorref(),
                "presented canvas {mode:?}"
            );
            assert_eq!(
                card.0,
                palette.surface.colorref(),
                "presented card {mode:?}"
            );
        }
        paint_scene(
            memory,
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            viewport(hwnd),
        );
        let sample = |x: i32, y: i32| unsafe { GetPixel(memory, x, y).0 };
        assert_eq!(
            sample(px(6), px(6)),
            palette.canvas.colorref(),
            "canvas {mode:?}"
        );
        assert_eq!(
            sample(px(36), px(32)),
            palette.surface.colorref(),
            "card {mode:?}"
        );
        // A shorter category must not paint the old page's card underneath it.
        select_section(hwnd, 1);
        paint_scene(
            memory,
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            viewport(hwnd),
        );
        assert_eq!(
            sample(px(36), px(300)),
            palette.canvas.colorref(),
            "inactive card {mode:?}"
        );
        select_section(hwnd, 0);
    }
    THEME_MODE.with(|slot| slot.set(original));
    apply_theme(hwnd);
    unsafe {
        SelectObject(memory, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
    }
    close_test_window(hwnd, name, module);
}

#[test]
fn page_notifications_save_immediately_and_switching_preserves_all_values() {
    let name = w!("WubiSettingsSaveTest");
    let (hwnd, module) = open_test_window(name, 720, 600);
    TEST_SAVES.with(|saves| saves.borrow_mut().clear());
    let original = CONFIG.with(|config| config.borrow().clone());
    let mut expected = original.clone();
    expected.default_english = !original.default_english;
    select(hwnd, ID_DEFAULT_MODE, expected.default_english as usize);
    // This is the notification path used by a real combo in the child viewport.
    unsafe {
        SendMessageW(
            viewport(hwnd),
            WM_COMMAND,
            Some(WPARAM(
                ID_DEFAULT_MODE as usize | ((CBN_SELCHANGE as usize) << 16),
            )),
            Some(LPARAM(item(hwnd, ID_DEFAULT_MODE).0 as isize)),
        );
    }
    assert_eq!(CONFIG.with(|config| config.borrow().clone()), expected);
    TEST_SAVES.with(|saves| assert_eq!(&*saves.borrow(), &[expected.clone()]));
    for index in (0..SECTIONS.len()).rev() {
        select_section(hwnd, index);
    }
    assert_eq!(
        selection(hwnd, ID_DEFAULT_MODE),
        expected.default_english as usize
    );
    assert_eq!(CONFIG.with(|config| config.borrow().clone()), expected);
    TEST_SAVES.with(|saves| assert_eq!(saves.borrow().len(), 1, "navigation must not save"));
    CONFIG.with(|config| *config.borrow_mut() = original);
    close_test_window(hwnd, name, module);
}

#[test]
fn keyboard_switches_categories_and_never_leaves_focus_on_a_hidden_control() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
    let name = w!("WubiSettingsKeyboardTest");
    let (hwnd, module) = open_test_window(name, 720, 500);
    let tab = item(hwnd, ID_TABS);
    for stop in tab_stops() {
        assert!(
            unsafe { windows::Win32::UI::Input::Ime::ImmGetContext(stop) }.is_invalid(),
            "non-text settings control still has an IME context"
        );
    }
    // SetFocus returns the previous HWND, which may be NULL on the first call.
    unsafe {
        let _ = SetFocus(Some(tab));
    }
    assert_eq!(unsafe { GetFocus() }, tab);
    navigate_tab(hwnd, true, false);
    assert_eq!(unsafe { GetFocus() }, item(hwnd, ID_DEFAULT_MODE));
    navigate_tab(hwnd, false, false);
    assert_eq!(unsafe { GetFocus() }, tab);
    // Let IsDialogMessage and the native tab handle arrows, as in the message loop.
    for (key, selected) in [(VK_RIGHT, 1), (VK_LEFT, 0)] {
        let msg = MSG {
            hwnd: tab,
            message: WM_KEYDOWN,
            wParam: WPARAM(key.0 as usize),
            ..Default::default()
        };
        unsafe {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        assert_eq!(
            ACTIVE.with(Cell::get),
            selected,
            "native arrow notification"
        );
    }
    unsafe {
        SetFocus(Some(item(hwnd, ID_DEFAULT_MODE))).unwrap();
    }
    for index in 1..=SECTIONS.len() {
        navigate_tab(hwnd, true, true);
        assert_eq!(ACTIVE.with(Cell::get), index % SECTIONS.len());
        assert_eq!(unsafe { GetFocus() }, tab);
    }
    navigate_tab(hwnd, false, true);
    assert_eq!(
        ACTIVE.with(Cell::get),
        SECTIONS.len() - 1,
        "Ctrl+Shift+Tab wraps backwards"
    );
    navigate_tab(hwnd, true, false);
    assert_eq!(unsafe { GetFocus() }, item(hwnd, ID_TABLE_MANAGE));
    navigate_tab(hwnd, false, true);
    assert_eq!(
        unsafe { GetFocus() },
        tab,
        "a hidden page must not retain focus"
    );
    close_test_window(hwnd, name, module);
}

#[test]
fn scaled_pages_keep_every_field_reachable_and_clip_below_the_tab_header() {
    // Retain the existing system-DPI-aware model. Exercise its layout at 96,
    // 144 and 192 DPI, including a work area narrower than the scaled content.
    for scale in [1.0, 1.5, 2.0] {
        let name = w!("WubiSettingsDpiLayoutTest");
        let (hwnd, module) = open_scaled_test_window(name, 600, 440, Some(scale));
        let host = viewport(hwnd);
        let mut shell = RECT::default();
        let mut page_rect = RECT::default();
        let mut theme_rect = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &mut shell).unwrap();
            GetWindowRect(host, &mut page_rect).unwrap();
            GetWindowRect(item(hwnd, ID_THEME), &mut theme_rect).unwrap();
        }
        assert!(page_rect.top > shell.top + (24.0 * scale) as i32);
        assert!(
            page_rect.bottom <= theme_rect.top,
            "viewport overlaps footer at {scale}"
        );
        assert!(theme_rect.bottom <= shell.bottom);
        assert_eq!(
            PAGE.with(|page| page.borrow().width),
            (VIEW_WIDTH as f32 * scale).round() as i32
        );
        for index in 0..SECTIONS.len() {
            select_section(hwnd, index);
            for field in page_tab_stops() {
                reveal(hwnd, field);
                let mut actual = RECT::default();
                let mut client = RECT::default();
                unsafe {
                    GetWindowRect(field, &mut actual).unwrap();
                    GetClientRect(host, &mut client).unwrap();
                }
                let child = page_of(field);
                let (x, y) = PAGE.with(|page| (page.borrow().x_offset, page.borrow().offset));
                assert!(
                    child.y - y >= 0 && child.y - y + child.height <= client.bottom,
                    "field {} vertically unreachable at {scale}",
                    unsafe { GetDlgCtrlID(field) }
                );
                assert!(
                    child.x - x >= 0 && child.x - x < client.right,
                    "field's label/left edge unreachable at {scale}"
                );
                let margin = PAGE.with(|page| page.borrow().margin);
                if child.width + 2 * margin <= client.right {
                    assert!(
                        child.x + child.width - x <= client.right,
                        "fitting field's right edge unreachable at {scale}"
                    );
                }
                assert!(actual.top >= page_rect.top && actual.bottom <= page_rect.bottom);
            }
        }
        unsafe {
            SendMessageW(host, WM_HSCROLL, Some(WPARAM(SB_BOTTOM.0 as usize)), None);
        }
        let right = PAGE.with(|page| page.borrow().x_offset);
        assert!(
            right > 0,
            "constrained width needs horizontal fallback at {scale}"
        );
        let mut client = RECT::default();
        unsafe {
            GetClientRect(host, &mut client).unwrap();
        }
        assert_eq!(
            PAGE.with(|page| page.borrow().width) - right,
            client.right,
            "the scrollbar must reach the content's right edge"
        );
        unsafe {
            SendMessageW(host, WM_HSCROLL, Some(WPARAM(SB_TOP.0 as usize)), None);
        }
        assert_eq!(PAGE.with(|page| page.borrow().x_offset), 0);
        close_test_window(hwnd, name, module);
    }
}

#[test]
fn the_initial_window_fits_the_work_area() {
    assert_eq!(
        window_style().0 & WS_VSCROLL.0,
        0,
        "only the selected viewport scrolls"
    );
    let work = RECT {
        left: 0,
        top: 0,
        right: 1024,
        bottom: 720,
    };
    // Taller than the screen: cut to the work area, so the scroll bar can
    // reach the rest instead of the window hanging off the bottom.
    let current = RECT {
        left: 300,
        top: 200,
        right: 0,
        bottom: 0,
    };
    assert_eq!(
        fit_to_work_area(work, current, 560, 1400),
        (300, 0, 560, 720)
    );
    // A window that would open off the top left is pulled back inside.
    let current = RECT {
        left: -80,
        top: -50,
        right: 0,
        bottom: 0,
    };
    assert_eq!(fit_to_work_area(work, current, 700, 300), (0, 0, 700, 300));
    // And one near the far corner keeps all of itself on the screen.
    let current = RECT {
        left: 900,
        top: 600,
        right: 0,
        bottom: 0,
    };
    assert_eq!(
        fit_to_work_area(work, current, 700, 300),
        (324, 420, 700, 300)
    );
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
    let theme_mode = ThemeMode::from_setting(read_dword(THEME_VALUE).unwrap_or(0));
    THEME_MODE.with(|mode| mode.set(theme_mode));
    // Settings always use a light surface. SettingsTheme belongs to the IME popups.
    ui::set_dark(false);
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS | ICC_TAB_CLASSES,
        };
        let _ = InitCommonControlsEx(&controls);
        let module = GetModuleHandleW(None).unwrap_or_default();
        let icons = icon::WindowIcons::new();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(module.0),
            hIcon: icons.large,
            hIconSm: icons.small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return;
        }
        let style = window_style();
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
            if UnregisterClassW(CLASS_NAME, Some(HINSTANCE(module.0))).is_err() {
                // A surviving class must retain its icons until process exit.
                std::mem::forget(icons);
            }
            return;
        };
        let height = build(hwnd);
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY).max(96);
        ReleaseDC(None, hdc);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: WIDTH * dpi / 96,
            bottom: height,
        };
        let _ = AdjustWindowRect(&mut rect, style, false);
        // A short screen keeps the window on the work area; the scroll bar
        // makes the rest of the page reachable instead of pushing it off.
        let (x, y, width, height) =
            place_on_work_area(hwnd, rect.right - rect.left, rect.bottom - rect.top);
        let _ = SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER);
        update_scrollbar(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(item(hwnd, ID_DEFAULT_MODE)));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // Tab moves between the controls of the focused top-level window.
            // The editor is modeless, so it gets its own dialog navigation.
            let root = GetAncestor(msg.hwnd, GET_ANCESTOR_FLAGS(2));
            let dialog = if root.is_invalid() { hwnd } else { root };
            if dialog == hwnd && settings_key(hwnd, &msg) {
                continue;
            }
            if IsDialogMessageW(dialog, &msg).as_bool() {
                if dialog == hwnd {
                    reveal_focused(hwnd);
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if dialog == hwnd {
                reveal_focused(hwnd);
            }
        }
        // Release the class before its icons; if Windows keeps the class alive,
        // keep its handles valid until process exit rather than destroying them.
        if UnregisterClassW(CLASS_NAME, Some(HINSTANCE(module.0))).is_err() {
            std::mem::forget(icons);
        }
    }
}
