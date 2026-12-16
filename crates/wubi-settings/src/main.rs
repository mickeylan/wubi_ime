//! Settings window of the Wubi replica. Labels follow the Microsoft Wubi
//! settings page for the options the replica implements; every change is
//! saved at once to `HKCU\Software\WubiIME\Settings` and takes effect when the
//! user returns to the application they type in.

#![windows_subsystem = "windows"]

mod editor;
mod icon;
mod theme;
mod ui;
mod user_tables;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, GetMonitorInfoW, GetSysColorBrush, InvalidateRect, MonitorFromWindow,
    ReleaseDC, SetBkColor, SetBkMode, SetTextColor, COLOR_WINDOW, HDC, HFONT, LOGPIXELSY, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OPAQUE, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, SetScrollInfo, BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, HKCOMB_A,
    HKCOMB_NONE, HKCOMB_S, HKCOMB_SA, HKM_GETHOTKEY, HKM_SETHOTKEY, HKM_SETRULES, HOTKEYF_ALT,
    HOTKEYF_CONTROL, HOTKEYF_SHIFT, HOTKEY_CLASSW, ICC_HOTKEY_CLASS, INITCOMMONCONTROLSEX,
    ODS_DISABLED, ODS_FOCUS, ODS_SELECTED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW,
    GetAncestor, GetClassNameW, GetClientRect, GetDlgCtrlID, GetDlgItem, GetMessageW, GetScrollInfo,
    GetSystemMetrics, GetWindowRect, IsDialogMessageW, LoadCursorW, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetProcessDPIAware, SetWindowPos,
    ShowWindow, UnregisterClassW, SetWindowTextW, TranslateMessage, BM_GETCHECK, BM_SETCHECK,
    BN_CLICKED, BS_AUTOCHECKBOX, BS_OWNERDRAW, EN_CHANGE,
    ES_AUTOHSCROLL, ES_READONLY, WM_CTLCOLORBTN, GA_PARENT, GET_ANCESTOR_FLAGS,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WS_BORDER, CBN_SELCHANGE,
    CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_GETDROPPEDSTATE, CB_SETCURSEL, CW_USEDEFAULT,
    HMENU, IDC_ARROW, IDOK, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MSG, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP,
    SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLBAR_COMMAND,
    SCROLLINFO, SIF_DISABLENOSCROLL, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WHEEL_DELTA,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND,
    WM_MOUSEWHEEL, WM_NEXTDLGCTL, WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED,
    WM_VSCROLL, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use wubi_ime_core::config::{
    valid_hotkey, Config, AI_MODEL_PATH, DEFAULT_AI_MODEL, HOTKEY_ALT, HOTKEY_CTRL, HOTKEY_SHIFT, KEY,
    MAX_CANDIDATES_LIMIT, MIN_CANDIDATES,
};
use wubi_ime_core::{CandidateOrder, EnterAction};
use wubi_ai_proto::{ErrorCode, Response};
use theme::ThemeMode;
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

/// Persistent left navigation. `ID_NAV_BASE + index` is the category button.
const ID_NAV_BASE: i32 = 301;
const ID_THEME: i32 = 307;
const NAV_SECTIONS: [&str; 6] = ["常规", "按键", "外观", "词语联想", "AI 功能", "码表与还原"];

/// Layout at 96 DPI: a 208 px navigation rail plus a 656 px page.
const NAV_WIDTH: i32 = 208;
const VIEW_WIDTH: i32 = 656;
const WIDTH: i32 = NAV_WIDTH + VIEW_WIDTH;
const PAGE_MARGIN: i32 = 24;
const CARD_WIDTH: i32 = VIEW_WIDTH - 2 * PAGE_MARGIN;
const CARD_PAD: i32 = 24;
const CARD_X: i32 = NAV_WIDTH + PAGE_MARGIN;
const INNER_X: i32 = CARD_X + CARD_PAD;
const INNER_WIDTH: i32 = CARD_WIDTH - 2 * CARD_PAD;
const PAGE_TOP: i32 = 22;
const CARD_GAP: i32 = 14;
const CARD_HEADER: i32 = 54;
const CARD_BOTTOM: i32 = 18;
const COMBO_WIDTH: i32 = 220;
const NAV_PAD: i32 = 14;
const NAV_TOP: i32 = 96;
const NAV_ITEM_HEIGHT: i32 = 42;
const NAV_ITEM_GAP: i32 = 5;

/// `SS_RIGHT` from winuser.h; the bindings omit this static style.
const SS_RIGHT_STYLE: i32 = 0x0000_0002;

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
}

#[derive(Default)]
struct NavState {
    buttons: Vec<HWND>,
    theme: HWND,
}

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
    static NAV: RefCell<NavState> = RefCell::new(NavState::default());
    static FOCUS: Cell<isize> = const { Cell::new(0) };
    static ACTIVE: Cell<usize> = const { Cell::new(0) };
    static THEME_MODE: Cell<ThemeMode> = const { Cell::new(ThemeMode::System) };
    static BRAND_ICON: Cell<isize> = const { Cell::new(0) };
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
    if key & HOTKEY_CTRL != 0 { mods |= HOTKEYF_CONTROL; }
    if key & HOTKEY_SHIFT != 0 { mods |= HOTKEYF_SHIFT; }
    if key & HOTKEY_ALT != 0 { mods |= HOTKEYF_ALT; }
    ((key & 0xFF) | mods << 8) as usize
}

fn from_hotkey_control(value: usize) -> u32 {
    let (vk, mods) = (value as u32 & 0xFF, (value as u32 >> 8) & 0xFF);
    let mut key = vk;
    if mods & HOTKEYF_CONTROL != 0 { key |= HOTKEY_CTRL; }
    if mods & HOTKEYF_SHIFT != 0 { key |= HOTKEY_SHIFT; }
    if mods & HOTKEYF_ALT != 0 { key |= HOTKEY_ALT; }
    key
}

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default()
}

/// One line on the installed AI parts, the model file and the compute mode.
fn ai_state(model: &str, cpu_only: bool) -> String {
    let dir = exe_dir();
    if !dir.join("wubi-ai.exe").is_file() {
        return "未安装 AI 组件".into();
    }
    let model = if std::path::Path::new(model).is_file() { "模型文件可用" } else { "找不到模型文件" };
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
    let running = wubi_ai_proto::win::call(wubi_ai_proto::Request::Ping, std::time::Duration::from_secs(2)).is_ok();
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
        Ok(Response::Error { code: ErrorCode::Busy | ErrorCode::Loading, .. }) => {
            ("正在翻译或加载模型，请稍后再试。", true)
        }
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
            MB_OK | if warning { MB_ICONWARNING } else { MB_ICONINFORMATION },
        );
    }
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
        let height = if rect.bottom > rect.top { rect.bottom - rect.top } else { self.px(height) };
        self.children.push(Child {
            hwnd,
            x: self.px(x),
            y: self.px(y),
            height,
            tab: style.0 & WS_TABSTOP.0 != 0,
        });
        hwnd
    }

    /// Opens a rounded group card with a section title and an optional hint.
    fn begin_card(&mut self, title: &str, hint: &str, anchor: usize) {
        if !self.cards.is_empty() {
            self.y += CARD_GAP;
        }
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
        self.cards.push(Card { y: self.card_top, height, anchor: self.anchor });
        self.y = self.card_top + height;
    }

    /// A muted explanatory line inside the current card.
    fn label(&mut self, text: &str) {
        self.control(
            w!("STATIC"),
            text,
            WINDOW_STYLE(0),
            ID_MUTED,
            (INNER_X, self.y, INNER_WIDTH, 18),
            self.fonts.small,
        );
        self.y += 20;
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
            SendMessageW(control, HKM_SETRULES, Some(WPARAM(invalid as usize)),
                Some(LPARAM(HOTKEYF_CONTROL as isize)));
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
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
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
    let _ = unsafe { SetScrollInfo(hwnd, SB_VERT, &info, true) };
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
        for child in &page.children {
            let _ = unsafe {
                SetWindowPos(
                    child.hwnd,
                    None,
                    child.x,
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
    let _ = unsafe { SetScrollInfo(hwnd, SB_VERT, &info, true) };
    if moved {
        // Only the uncovered strip needs erasing; WS_CLIPCHILDREN keeps the
        // controls themselves from being painted over.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
    }
    update_active(hwnd);
}

/// The section whose card is under the top of the viewport. Keeping this in
/// sync with the scroll position makes the rail a real location indicator.
fn update_active(hwnd: HWND) {
    let (cards, offset) = PAGE.with(|page| {
        let page = page.borrow();
        (page.cards.clone(), page.offset)
    });
    if cards.is_empty() {
        return;
    }
    let threshold = offset + ui::metrics(hwnd).px(52);
    let active = cards
        .iter()
        .rposition(|card| card.y <= threshold)
        .map(|index| cards[index].anchor)
        .unwrap_or(0);
    let previous = ACTIVE.with(|slot| slot.replace(active));
    if previous != active {
        NAV.with(|nav| {
            for button in &nav.borrow().buttons {
                ui::invalidate(*button);
            }
        });
    }
}

/// Jump to one navigation category; the selected row is updated even when the
/// page is already at (or clamped before) the requested position.
fn scroll_to_section(hwnd: HWND, index: usize) {
    let target = PAGE.with(|page| {
        page.borrow()
            .cards
            .get(index)
            .map(|card| card.y - ui::metrics(hwnd).px(8))
    });
    if let Some(target) = target {
        scroll_to(hwnd, target);
        ACTIVE.with(|slot| slot.set(index));
        NAV.with(|nav| {
            for button in &nav.borrow().buttons {
                ui::invalidate(*button);
            }
        });
    }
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
            let _ = unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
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
            page.children.iter().copied().find(|c| c.hwnd == child),
            page.offset,
            page.margin,
        )
    });
    let Some(child) = found else {
        return;
    };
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
    if unsafe { GetAncestor(focus, GA_PARENT) } != hwnd {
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
            .filter(|child| child.tab)
            .map(|child| child.hwnd)
            .collect()
    })
}

/// The rail comes first in the keyboard order, then the page fields.
fn tab_stops() -> Vec<HWND> {
    let mut stops = NAV.with(|nav| {
        let nav = nav.borrow();
        let mut stops = nav.buttons.clone();
        if !nav.theme.is_invalid() {
            stops.push(nav.theme);
        }
        stops
    });
    stops.extend(page_tab_stops());
    stops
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
    unsafe { GetDlgItem(Some(hwnd), id) }.unwrap_or_default()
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
    let enabled = if config.pinyin_mix { config.auto_finalize_for_mix } else { config.auto_finalize };
    if !enabled { 2 } else { config.always_commit as usize }
}

fn show_config(hwnd: HWND, config: &Config) {
    select(hwnd, ID_DEFAULT_MODE, config.default_english as usize);
    select(hwnd, ID_INPUT_MODE, config.pinyin_mix as usize);
    select(hwnd, ID_AUTO_FINALIZE, auto_finalize(config));
    select(hwnd, ID_ORDER, config.order as usize);
    set_checked(hwnd, ID_FIFTH, config.fifth);
    set_checked(hwnd, ID_GROUP, config.group);
    set_checked(hwnd, ID_DEDUP, config.dedup);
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
    set_checked(hwnd, ID_AI_HOTKEY_ENABLE, config.ai_hotkey_enabled);
    unsafe {
        SendMessageW(item(hwnd, ID_AI_TRANSLATE_KEY), HKM_SETHOTKEY,
            Some(WPARAM(to_hotkey_control(config.ai_translate_key))), None);
    }
    show_model(hwnd, &model_path(), config.ai_cpu_only);
}

fn show_model(hwnd: HWND, model: &str, cpu_only: bool) {
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_AI_MODEL), &HSTRING::from(model));
        let _ = SetWindowTextW(item(hwnd, ID_AI_STATE), &HSTRING::from(ai_state(model, cpu_only)));
    }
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
    ui::set_dark(current_mode().is_dark(ui::system_is_dark()));
    let fonts = ui::Fonts::for_scale(scale);
    create_navigation(hwnd, scale, fonts);
    let mut ui = Layout::new(hwnd, scale, fonts);

    ui.begin_card("常规", "输入模式、候选与上屏", 0);
    ui.combo(ID_DEFAULT_MODE, "选择输入法默认模式", &["中文", "英语"]);
    ui.combo(ID_INPUT_MODE, "选择输入模式", &["五笔输入", "五笔拼音混输"]);
    ui.combo(ID_ORDER, "候选排序", &["五笔优先", "拼音优先", "按使用频率"]);
    ui.combo(ID_AUTO_FINALIZE, "四码自动上屏", &["五笔唯一码自动上屏", "始终上屏首个五笔候选", "从不自动上屏"]);
    for (i, (id, label)) in [(ID_FIFTH, "第五码顶屏"), (ID_GROUP, "五笔拼音分组"), (ID_DEDUP, "候选去重")].into_iter().enumerate() {
        ui.control(w!("BUTTON"), label, WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            id, (INNER_X + i as i32 * 170, ui.y, 165, 24), ui.fonts.body);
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
    ui.button(ID_ASSOCIATION_CLEAR, "清除联想学习记录…", (INNER_X, ui.y, 180, 32));
    ui.y += 42;
    ui.end_card();

    ui.begin_card("AI 功能", "本机运行，不联网", 4);
    ui.control(w!("BUTTON"), "启用 AI 划词翻译", WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_ENABLE, (INNER_X, ui.y, 240, 24), ui.fonts.body);
    ui.control(w!("BUTTON"), "启用翻译快捷键", WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_HOTKEY_ENABLE, (INNER_X + 250, ui.y, 220, 24), ui.fonts.body);
    ui.y += 30;
    ui.control(w!("BUTTON"), "仅使用 CPU（不占用显存，较慢）", WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        ID_AI_CPU_ONLY, (INNER_X, ui.y, 330, 24), ui.fonts.body);
    ui.button(ID_AI_RELEASE, "释放模型内存", (INNER_X + 340, ui.y - 2, 160, 30));
    ui.y += 36;
    ui.control(w!("STATIC"), "模型文件", WINDOW_STYLE(0), 0,
        (INNER_X, ui.y + 4, 80, 22), ui.fonts.body);
    ui.control(
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_AUTOHSCROLL | ES_READONLY) as u32) | WS_BORDER | WS_TABSTOP,
        ID_AI_MODEL,
        (INNER_X + 80, ui.y, INNER_WIDTH - 80 - 90, 28),
        ui.fonts.body,
    );
    ui.button(ID_AI_BROWSE, "浏览…", (INNER_X + INNER_WIDTH - 80, ui.y, 80, 28));
    ui.y += 38;
    ui.control(w!("STATIC"), "", WINDOW_STYLE(0), ID_AI_STATE,
        (INNER_X, ui.y, INNER_WIDTH, 20), ui.fonts.small);
    ui.y += 26;
    ui.hotkey(ID_AI_TRANSLATE_KEY, "翻译选中文字");
    ui.label("选中文字后点击“翻译”或按快捷键，预览译文后可复制或替换。");
    ui.label("总显存 ≥ 8 GB 且空闲充足时预加载并常驻；其他按需加载。");
    ui.label("按需加载的模型空闲 60 秒释放；手动释放后到下次翻译才加载。");
    ui.end_card();

    ui.begin_card("码表与还原", "数据只保存在本机", 5);
    ui.label("用户码表：%APPDATA%\\WubiIME\\user_dict.yaml（系统码表只读）");
    ui.button(ID_TABLE_MANAGE, "管理词条…", (INNER_X, ui.y, 110, 32));
    ui.button(ID_TABLE_BACKUP, "备份码表…", (INNER_X + 120, ui.y, 105, 32));
    ui.button(ID_TABLE_RESTORE, "恢复码表…", (INNER_X + 235, ui.y, 105, 32));
    ui.button(ID_TABLE_RESET, "清空用户码表", (INNER_X + 350, ui.y, 130, 32));
    ui.y += 44;
    ui.label("备份包含用户码表和联想学习数据；恢复前会校验并保留原文件。旧版纯码表备份仍可恢复。");
    ui.y += 8;
    ui.label("还原输入法默认设置：所有选项回到初始值，用户码表和联想学习数据不受影响。");
    ui.button(ID_RESTORE, "还原默认设置", (INNER_X, ui.y, 130, 32));
    ui.y += 42;
    ui.label("更改后，回到正在打字的程序即可生效。");
    ui.end_card();

    let initial = CONFIG.with(|config| config.borrow().clone());
    show_config(hwnd, &initial);
    let content = ui.px(ui.y);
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
    });
    update_theme_text(hwnd);
    update_theme_button(hwnd);
    update_native_controls(hwnd);
    content
}

/// Creates the persistent navigation rail. It is outside the scrolling page,
/// so every category stays one click (and a few Tab presses) away.
fn create_navigation(hwnd: HWND, scale: f32, fonts: ui::Fonts) {
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let mut buttons = Vec::new();
    for (index, title) in NAV_SECTIONS.iter().enumerate() {
        let button = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                &HSTRING::from(*title),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                px(NAV_PAD),
                px(NAV_TOP + index as i32 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)),
                px(NAV_WIDTH - 2 * NAV_PAD),
                px(NAV_ITEM_HEIGHT),
                Some(hwnd),
                Some(HMENU((ID_NAV_BASE + index as i32) as isize as *mut c_void)),
                None,
                None,
            )
        }
        .unwrap_or_default();
        unsafe {
            SendMessageW(button, WM_SETFONT, Some(WPARAM(fonts.body.0 as usize)), Some(LPARAM(1)));
            let _ = SetWindowSubclass(button, Some(wheel_to_page), 1, 0);
        }
        buttons.push(button);
    }
    let theme = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            &HSTRING::from(current_mode().footer_label()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            px(NAV_PAD),
            px(NAV_TOP + 7 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)),
            px(NAV_WIDTH - 2 * NAV_PAD),
            px(36),
            Some(hwnd),
            Some(HMENU(ID_THEME as isize as *mut c_void)),
            None,
            None,
        )
    }
    .unwrap_or_default();
    unsafe {
        SendMessageW(theme, WM_SETFONT, Some(WPARAM(fonts.body.0 as usize)), Some(LPARAM(1)));
        let _ = SetWindowSubclass(theme, Some(wheel_to_page), 1, 0);
    }
    NAV.with(|nav| {
        let mut nav = nav.borrow_mut();
        nav.buttons = buttons;
        nav.theme = theme;
    });
    update_theme_button(hwnd);
}

fn update_theme_button(hwnd: HWND) {
    let scale = ui::metrics(hwnd).scale();
    let px = |value: i32| (value as f32 * scale).round() as i32;
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    let height = px(36);
    let below = px(NAV_TOP + 7 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP));
    let y = (rect.bottom - height - px(16)).max(below);
    let theme = NAV.with(|nav| nav.borrow().theme);
    if !theme.is_invalid() {
        let _ = unsafe {
            SetWindowPos(
                theme,
                None,
                px(NAV_PAD),
                y,
                px(NAV_WIDTH - 2 * NAV_PAD),
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

fn update_theme_text(hwnd: HWND) {
    let text = current_mode().footer_label();
    unsafe {
        let _ = SetWindowTextW(item(hwnd, ID_THEME), &HSTRING::from(text));
    }
    ui::invalidate(item(hwnd, ID_THEME));
}

fn current_mode() -> ThemeMode {
    THEME_MODE.with(Cell::get)
}

fn apply_theme(hwnd: HWND) {
    ui::set_dark(current_mode().is_dark(ui::system_is_dark()));
    update_native_controls(hwnd);
    ui::invalidate(hwnd);
    ui::invalidate_children(hwnd);
}

/// Native check boxes keep their keyboard and BM_GETCHECK semantics, but the
/// themed glyph is only legible on a light card. Dark mode falls back to the
/// classic control, whose text and background honour `WM_CTLCOLORBTN`.
fn update_native_controls(hwnd: HWND) {
    for id in [
        ID_FIFTH, ID_GROUP, ID_DEDUP, ID_PINYIN_CAND_CODE, ID_WUBI_CAND_PINYIN,
        ID_DIGIT_PUNCT, ID_PUNCT_KEY, ID_SHAPE_KEY, ID_EMOJI, ID_ASSOCIATION,
        ID_ASSOCIATION_CHAIN, ID_ASSOCIATION_LEARN, ID_ASSOCIATION_SINGLE, ID_AI_ENABLE,
        ID_AI_HOTKEY_ENABLE, ID_AI_CPU_ONLY,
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
    let mut filter: Vec<u16> = "GGUF 模型 (*.gguf)\0*.gguf\0所有文件\0*.*\0\0".encode_utf16().collect();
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
            MessageBoxW(Some(hwnd), &HSTRING::from("无法保存设置。"), &HSTRING::from(TITLE), MB_OK | MB_ICONWARNING);
        }
        return;
    }
    show_model(hwnd, &path, CONFIG.with(|c| c.borrow().ai_cpu_only));
    ensure_ai_running(CONFIG.with(|c| c.borrow().ai_enabled));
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
                    Some(p) => format!("恢复成功。恢复前的用户数据已保留；原码表位于：\n{}", p.display()),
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
        MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(TITLE), flags);
    }
}

fn on_command(hwnd: HWND, id: i32, code: u32) {
    // SetWindowTextW on the read-only model edit sends synchronous notifications.
    // These are not user edits and must not re-enter the settings store.
    if id == ID_AI_MODEL || id == ID_AI_STATE {
        return;
    }
    if code == BN_CLICKED && (ID_NAV_BASE..ID_NAV_BASE + NAV_SECTIONS.len() as i32).contains(&id) {
        scroll_to_section(hwnd, (id - ID_NAV_BASE) as usize);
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
    if code == BN_CLICKED && id == ID_AI_RELEASE {
        release_model(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_TABLE_MANAGE {
        editor::open(hwnd);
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
            ID_ORDER if picked => config.order = match selection(hwnd, id) {
                1 => CandidateOrder::PinyinFirst,
                2 => CandidateOrder::Frequency,
                _ => CandidateOrder::WubiFirst,
            },
            ID_FIFTH if clicked => config.fifth = checked(hwnd, id),
            ID_GROUP if clicked => config.group = checked(hwnd, id),
            ID_DEDUP if clicked => config.dedup = checked(hwnd, id),
            ID_AUTO_FINALIZE if picked => {
                let policy = selection(hwnd, id);
                let on = policy != 2;
                if on { config.always_commit = policy == 1; }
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
            ID_AI_HOTKEY_ENABLE if clicked => config.ai_hotkey_enabled = checked(hwnd, id),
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
            }
            _ => return None,
        }
        Some(config.clone())
    });
    if let Some(config) = changed {
        if id == ID_RESTORE {
            show_config(hwnd, &config);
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

/// Repaints the canvas, the persistent rail and every visible card. Child
/// controls paint themselves; `WS_CLIPCHILDREN` keeps this pass underneath.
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
    let fonts = ui::Fonts::for_scale(scale);

    ui::fill(hdc, rect, palette.canvas);
    let rail = RECT { left: 0, top: 0, right: px(NAV_WIDTH), bottom: rect.bottom };
    ui::fill(hdc, rail, palette.sidebar);
    ui::brand(
        hdc,
        rail,
        BRAND_ICON.with(Cell::get),
        "牧龙五笔",
        "设置",
        fonts,
    );

    let (cards, offset, card_x, card_width) = PAGE.with(|page| {
        let page = page.borrow();
        (page.cards.clone(), page.offset, page.card_x, page.card_width)
    });
    for card in cards {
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
    ui::hairline(hdc, px(NAV_WIDTH) - 1, 0, rect.bottom, palette.border);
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
    } else if id == ID_MUTED || id == ID_HINT || id == ID_AI_STATE {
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
    if (ID_NAV_BASE..ID_NAV_BASE + NAV_SECTIONS.len() as i32).contains(&id) {
        let active = ACTIVE.with(Cell::get) == (id - ID_NAV_BASE) as usize;
        ui::nav_item(item.hDC, button, &text, active, focused, pressed, fonts);
    } else {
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
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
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
                if unsafe { SetFocus(Some(target)) }.is_ok() {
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
            update_theme_button(hwnd);
            update_scrollbar(hwnd);
            let offset = PAGE.with(|page| page.borrow().offset);
            scroll_to(hwnd, offset);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            if current_mode() == ThemeMode::System {
                apply_theme(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Fixed-size page with the native vertical scroll bar. `WS_CLIPCHILDREN` keeps
/// the background repaint from flashing through the controls as they scroll.
fn window_style() -> WINDOW_STYLE {
    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VSCROLL | WS_CLIPCHILDREN
}

/// Shrinks a window to the work area and keeps it inside, so neither the title
/// bar nor the bottom of the page can end up off screen.
fn fit_to_work_area(work: RECT, current: RECT, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let width = width.min(work.right - work.left).max(1);
    let height = height.min(work.bottom - work.top).max(1);
    let x = current.left.clamp(work.left, (work.right - width).max(work.left));
    let y = current.top.clamp(work.top, (work.bottom - height).max(work.top));
    (x, y, width, height)
}

fn place_on_work_area(hwnd: HWND, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut current = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut current) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe {
        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info)
    };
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
            dwICC: ICC_HOTKEY_CLASS,
        };
        assert!(InitCommonControlsEx(&controls).as_bool());
        let name = w!("WubiSettingsDialogTest");
        let module = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc), hInstance: module, lpszClassName: name,
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), name, w!(""), WS_OVERLAPPED | WS_CAPTION,
            0, 0, 600, 900, None, None, Some(module), None).unwrap();
        assert!(build(hwnd) > 0);
        let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE);
        for id in ID_DEFAULT_MODE..=ID_AI_RELEASE {
            let child = GetDlgItem(Some(hwnd), id).unwrap();
            assert!(IsWindowVisible(child).as_bool(), "missing control {id}");
        }
        for id in ID_NAV_BASE..=ID_THEME {
            let child = GetDlgItem(Some(hwnd), id).unwrap();
            assert!(IsWindowVisible(child).as_bool(), "missing navigation control {id}");
        }
        // The release button is reachable with Tab, not only by mouse.
        assert_ne!(
            GetWindowLongW(item(hwnd, ID_AI_RELEASE), GWL_STYLE) & WS_TABSTOP.0 as i32,
            0
        );
        assert_eq!(SendMessageW(item(hwnd, ID_INPUT_MODE), CB_GETCOUNT, None, None).0, 2);
        assert_eq!(SendMessageW(item(hwnd, ID_ENTER), CB_GETCOUNT, None, None).0, 3);
        DestroyWindow(hwnd).unwrap();
        UnregisterClassW(name, Some(module)).unwrap();
    }
}

/// A real settings window, smaller than its page, for the scroll tests.
#[cfg(test)]
fn open_test_window(name: PCWSTR, width: i32, height: i32) -> (HWND, HINSTANCE) {
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS,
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
            WINDOW_EX_STYLE(0), name, w!(""), window_style(),
            0, 0, width, height, None, None, Some(module), None,
        )
        .unwrap();
        assert!(build(hwnd) > 0);
        let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE);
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
    let (hwnd, module) = open_test_window(name, 600, 420);
    let content = PAGE.with(|page| page.borrow().content);
    let visible = page_height(hwnd);
    // The page is taller than the window, and the initial size is the small
    // window: what a 125% laptop screen forces.
    assert!(content > visible + 200, "content {content} vs client {visible}");
    assert_eq!(scroll_limit(hwnd), content - visible);
    assert_ne!(
        unsafe { GetWindowLongW(hwnd, GWL_STYLE) } & WS_VSCROLL.0 as i32,
        0,
        "the window must carry a native vertical scroll bar"
    );

    let before = screen_top(hwnd, ID_RESTORE);
    unsafe {
        SendMessageW(hwnd, WM_VSCROLL, Some(WPARAM(SB_BOTTOM.0 as usize)), Some(LPARAM(0)))
    };
    let limit = content - visible;
    assert_eq!(PAGE.with(|page| page.borrow().offset), limit);
    assert_eq!(
        before - screen_top(hwnd, ID_RESTORE),
        limit,
        "the controls must move by exactly one page"
    );

    // Everything, including the last line of the page, is inside the client area.
    let last = PAGE.with(|page| *page.borrow().children.last().unwrap());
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
    let bottom_top = screen_top(hwnd, ID_RESTORE);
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
    assert!(taller_limit < limit, "the taller window must need less scrolling");
    let moved = limit - taller_limit;
    assert_eq!(
        screen_top(hwnd, ID_RESTORE) - bottom_top,
        moved,
        "controls follow the clamped page offset"
    );
    // The size the window opens with is clamped to this monitor's work area.
    let (.., width, height) = place_on_work_area(hwnd, 560, 100_000);
    assert!(width > 0 && width <= 560);
    assert!(height > 0 && height < 100_000, "the work area must cap the height");
    close_test_window(hwnd, name, module);
}

#[test]
fn the_wheel_scrolls_the_page_and_not_the_combo_under_it() {
    let name = w!("WubiSettingsWheelTest");
    let (hwnd, module) = open_test_window(name, 600, 420);
    let combo = item(hwnd, ID_INPUT_MODE);
    select(hwnd, ID_INPUT_MODE, 1);
    let chosen = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
    assert_eq!(chosen, 1);

    let line = PAGE.with(|page| page.borrow().line);
    assert!(line > 0);
    unsafe {
        SendMessageW(combo, WM_MOUSEWHEEL, Some(wheel_wparam(-(WHEEL_DELTA as i32))), Some(LPARAM(0)))
    };
    assert_eq!(PAGE.with(|page| page.borrow().offset), line, "one notch is one line");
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
    let _ = unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
    assert_eq!(info.nPos, line, "the scroll bar thumb follows the page");

    // The wheel over any other control scrolls the page too, and up again.
    unsafe {
        SendMessageW(item(hwnd, ID_FIFTH), WM_MOUSEWHEEL, Some(wheel_wparam(WHEEL_DELTA as i32)), Some(LPARAM(0)))
    };
    assert_eq!(PAGE.with(|page| page.borrow().offset), 0);
    close_test_window(hwnd, name, module);
}

#[test]
fn a_control_below_the_page_is_scrolled_into_view() {
    let name = w!("WubiSettingsRevealTest");
    let (hwnd, module) = open_test_window(name, 600, 420);
    let visible = page_height(hwnd);
    let restore = page_of(item(hwnd, ID_RESTORE));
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
fn tab_walks_the_rail_and_page_and_wraps_at_both_ends() {
    let name = w!("WubiSettingsTabOrderTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let stops = tab_stops();
    assert!(stops.len() > 10, "only {} tab stops", stops.len());
    for (index, _) in NAV_SECTIONS.iter().enumerate() {
        assert_eq!(stops[index], item(hwnd, ID_NAV_BASE + index as i32));
    }
    assert_eq!(stops[NAV_SECTIONS.len()], item(hwnd, ID_THEME));
    let first_field = NAV_SECTIONS.len() + 1;
    assert_eq!(stops[first_field], item(hwnd, ID_DEFAULT_MODE), "Tab starts at the first field");
    assert_eq!(stops[first_field + 1], item(hwnd, ID_INPUT_MODE));
    assert!(stops.contains(&item(hwnd, ID_AI_RELEASE)));
    assert!(stops.contains(&item(hwnd, ID_RESTORE)));
    // Every stop leads to the next one in layout order, and the last wraps
    // back to the first: the page scrolls after the focus, so all are reachable.
    let mut focus = stops[0];
    for expected in &stops[1..] {
        let next = next_tab_stop(focus, true).expect("a next stop");
        assert_eq!(next, *expected);
        focus = next;
    }
    assert_eq!(next_tab_stop(focus, true), Some(stops[0]), "Tab wraps to the top");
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
fn navigation_jumps_between_cards_and_never_scrolls_away() {
    let name = w!("WubiSettingsNavigationTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let cards = PAGE.with(|page| page.borrow().cards.clone());
    assert_eq!(cards.len(), NAV_SECTIONS.len());
    for (index, card) in cards.iter().enumerate() {
        assert_eq!(card.anchor, index);
        assert!(card.height > 0);
        if index > 0 {
            assert!(card.y > cards[index - 1].y, "cards must stack downward");
        }
    }
    assert_eq!(ACTIVE.with(Cell::get), 0);

    let rail_top = screen_top(hwnd, ID_NAV_BASE + 5);
    let restore_top = screen_top(hwnd, ID_RESTORE);
    let last = ID_NAV_BASE + 5;
    unsafe {
        SendMessageW(
            hwnd,
            WM_COMMAND,
            Some(WPARAM((last as usize) | ((BN_CLICKED as usize) << 16))),
            Some(LPARAM(0)),
        );
    }
    assert_eq!(ACTIVE.with(Cell::get), 5, "the clicked category becomes active");
    assert!(PAGE.with(|page| page.borrow().offset) > 0, "the page jumped");
    assert_eq!(screen_top(hwnd, ID_NAV_BASE + 5), rail_top, "the rail did not scroll");
    assert!(screen_top(hwnd, ID_RESTORE) < restore_top, "the page did scroll");

    // The wheel over the rail belongs to the page; the rail itself stays put.
    unsafe {
        SendMessageW(hwnd, WM_VSCROLL, Some(WPARAM(SB_TOP.0 as usize)), Some(LPARAM(0)));
        let line = PAGE.with(|page| page.borrow().line);
        SendMessageW(
            item(hwnd, ID_NAV_BASE + 5),
            WM_MOUSEWHEEL,
            Some(wheel_wparam(-(WHEEL_DELTA as i32))),
            Some(LPARAM(0)),
        );
        assert_eq!(PAGE.with(|page| page.borrow().offset), line);
    }
    assert_eq!(screen_top(hwnd, ID_NAV_BASE + 5), rail_top);
    close_test_window(hwnd, name, module);
}

#[test]
fn manual_theme_selection_resolves_to_the_matching_palette() {
    let name = w!("WubiSettingsThemeTest");
    let (hwnd, module) = open_test_window(name, 900, 700);
    let original = current_mode();
    for mode in ThemeMode::ALL {
        THEME_MODE.with(|slot| slot.set(mode));
        apply_theme(hwnd);
        assert_eq!(ui::is_dark(), mode.is_dark(ui::system_is_dark()));
    }
    THEME_MODE.with(|slot| slot.set(original));
    apply_theme(hwnd);
    close_test_window(hwnd, name, module);
}

#[test]
fn the_painted_scene_uses_canvas_cards_and_a_persistent_rail_in_both_palettes() {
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
    for (mode, palette) in [(ThemeMode::Light, &theme::LIGHT), (ThemeMode::Dark, &theme::DARK)] {
        THEME_MODE.with(|slot| slot.set(mode));
        apply_theme(hwnd);
        paint_scene(memory, RECT { left: 0, top: 0, right: width, bottom: height }, hwnd);
        let sample = |x: i32, y: i32| unsafe { GetPixel(memory, x, y).0 };
        assert_eq!(sample(px(6), px(6)), palette.sidebar.colorref(), "rail {mode:?}");
        assert_eq!(sample(px(244), px(28)), palette.surface.colorref(), "card {mode:?}");
        assert_eq!(sample(px(214), px(6)), palette.canvas.colorref(), "canvas {mode:?}");
        assert_eq!(
            sample(px(NAV_WIDTH) - 1, px(400)),
            palette.border.colorref(),
            "rail separator {mode:?}"
        );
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
fn the_initial_window_fits_the_work_area() {
    assert_ne!(window_style().0 & WS_VSCROLL.0, 0);
    let work = RECT { left: 0, top: 0, right: 1024, bottom: 720 };
    // Taller than the screen: cut to the work area, so the scroll bar can
    // reach the rest instead of the window hanging off the bottom.
    let current = RECT { left: 300, top: 200, right: 0, bottom: 0 };
    assert_eq!(fit_to_work_area(work, current, 560, 1400), (300, 0, 560, 720));
    // A window that would open off the top left is pulled back inside.
    let current = RECT { left: -80, top: -50, right: 0, bottom: 0 };
    assert_eq!(fit_to_work_area(work, current, 700, 300), (0, 0, 700, 300));
    // And one near the far corner keeps all of itself on the screen.
    let current = RECT { left: 900, top: 600, right: 0, bottom: 0 };
    assert_eq!(fit_to_work_area(work, current, 700, 300), (324, 420, 700, 300));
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
    ui::set_dark(theme_mode.is_dark(ui::system_is_dark()));
    unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS,
        };
        let _ = InitCommonControlsEx(&controls);
        let module = GetModuleHandleW(None).unwrap_or_default();
        let icons = icon::WindowIcons::new();
        BRAND_ICON.with(|icon| icon.set(icons.small.0 as isize));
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
