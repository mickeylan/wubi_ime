//! Selection translation for browser pages and foreground terminals.
//!
//! TSF only sees a browser's editable controls, not the page selection, so this
//! watcher uses UI Automation from the AI process instead. It runs on its own
//! COM apartment with a message loop, checks the foreground document or
//! focused terminal, and reads no selected text until the user clicks the
//! button. Before that click only the selection's range identity and screen
//! rectangle are inspected. After it, the same document, foreground window and
//! selection endpoints must still match before a bounded `GetText` feeds the
//! local model. Nothing is logged or persisted, no keys are simulated, and the
//! clipboard is written only when the user clicks copy.

use crate::ai_panel::{Action, Mode, Panel};
use crate::settings;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextRange, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
    TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    KillTimer, LoadIconW, LoadImageW, PostMessageW, RegisterClassExW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, TrackPopupMenu, TranslateMessage, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTSIZE, LR_LOADFROMFILE, MB_ICONWARNING, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_HOTKEY,
    WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_POPUP,
};
use wubi_ai_proto::{ErrorCode, Request, Response, Target, MAX_TEXT};

#[cfg(not(test))]
const CLASS_NAME: PCWSTR = windows::core::w!("WubiReplicaBrowserWatch");
#[cfg(test)]
const CLASS_NAME: PCWSTR = windows::core::w!("WubiReplicaBrowserWatchTest");
const PROBE_TIMER: usize = 1;
/// How often the foreground browser's selection metadata is inspected.
const PROBE_MS: u32 = 400;
const WM_BROWSER_ACTION: u32 = WM_APP + 1;
const WM_BROWSER_DONE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const TRAY_ID: u32 = 1;
const MENU_OCR: usize = 1;
const MENU_TRANSLATE: usize = 2;
const MENU_TABLE: usize = 3;
const MENU_SETTINGS: usize = 4;
const MENU_SCREEN: usize = 5;
const MENU_CLIPBOARD: usize = 6;
const SCREEN_HOTKEY: i32 = 0x5301;
/// A translation slower than this is dropped; the server allows 60 s per job.
const CALL_TIMEOUT: Duration = Duration::from_secs(70);
/// CF_UNICODETEXT: the clipboard format `SetClipboardData` expects.
const CF_UNICODETEXT: u32 = 13;
/// Never ask UIA for more than one character beyond the protocol limit, so an
/// oversized selection is refused without materialising all of it.
const MAX_UIA_TEXT: i32 = MAX_TEXT as i32 + 1;

/// Browser executables whose page selection we may translate. The name is
/// matched case-insensitively against the foreground window's image.
const BROWSER_EXES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "iexplore.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "chromium.exe",
];

/// What UI Automation reports about the document, before any page text is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DocumentFacts {
    control_type: i32,
    is_password: Option<bool>,
}

/// Fail closed unless the element is a non-password page document.
fn document_allowed(facts: DocumentFacts) -> bool {
    facts.control_type == UIA_DocumentControlTypeId.0 && facts.is_password == Some(false)
}

/// The focused element, used to prove the selection is page text rather than
/// an editable control. An input, textarea or contenteditable host is exposed
/// as an Edit, never as the page Document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FocusFacts {
    same_process: bool,
    control_type: i32,
    is_password: Option<bool>,
}

fn focus_allowed(facts: FocusFacts) -> bool {
    facts.same_process
        && facts.control_type != UIA_EditControlTypeId.0
        && facts.is_password != Some(true)
}

/// The pre-click selection: the page document, one text range and its screen
/// rectangle. No page text is stored here.
#[derive(Clone)]
struct BrowserSelection {
    window: HWND,
    source: SelectionSource,
    anchor: RECT,
}

#[derive(Clone)]
enum SelectionSource {
    Range(IUIAutomationElement, IUIAutomationTextRange),
    Copied(u32, std::time::Instant),
}

/// Confirmation after the click: still foreground, same document, same range,
/// and focus still outside any editable control.
fn selection_matches(
    same_window: bool,
    same_document: bool,
    start: i32,
    end: i32,
    focus_ok: bool,
) -> bool {
    same_window && same_document && start == 0 && end == 0 && focus_ok
}

/// Whether a selection's text may be sent to the model.
fn text_allowed(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_TEXT
}

/// Whether an executable image basename is one of the browsers we watch.
fn is_browser_exe(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    BROWSER_EXES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

/// Reloaded for every newly detected selection so settings changes are visible
/// without restarting the long-lived browser watcher. Invalid catalogs fail
/// closed to translation-only rather than exposing stale instructions.
fn enabled_commands() -> Vec<(String, String)> {
    wubi_ai_proto::commands::load_catalog()
        .map(|catalog| {
            catalog
                .commands()
                .iter()
                .filter(|command| command.enabled())
                .map(|command| (command.id().to_owned(), command.name().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

struct Job {
    id: u32,
    command: Option<String>,
    receiver: mpsc::Receiver<std::result::Result<String, ErrorCode>>,
}

struct Answer {
    text: String,
    anchor: RECT,
    command: Option<String>,
}

struct Watcher {
    uia: IUIAutomation,
    hwnd: HWND,
    panel: Panel,
    selection: Option<BrowserSelection>,
    answer: Option<Answer>,
    job: Option<Job>,
    commands: Vec<(String, String)>,
    last_terminal: Option<(HWND, u32)>,
}

impl Watcher {
    fn probe(&mut self) {
        // An exclusive full-screen game gets neither the automatic button nor
        // any UI Automation probing. A result the user asked for is left
        // alone, and the watcher resumes when the game is gone.
        if crate::fullscreen::suppress() {
            self.last_terminal = None;
            if matches!(self.panel.mode(), None | Some(Mode::Button)) {
                self.dismiss();
            }
            return;
        }
        if !settings::enabled() {
            self.last_terminal = None;
            self.dismiss();
            return;
        }
        if matches!(
            self.panel.mode(),
            Some(Mode::Busy | Mode::Result | Mode::CopyResult)
        ) {
            self.last_terminal = None;
            let keep = self
                .selection
                .as_ref()
                .is_some_and(|selection| still_selected(&self.uia, selection));
            if !keep {
                self.dismiss();
            }
            return;
        }
        let Some(found) = self.detect() else {
            self.dismiss();
            return;
        };
        let unchanged = self.selection.as_ref().is_some_and(|old| {
            old.window == found.window
                && old.anchor == found.anchor
                && match (&old.source, &found.source) {
                    (SelectionSource::Range(a, _), SelectionSource::Range(b, _)) => same_document(&self.uia, a, b),
                    (SelectionSource::Copied(a, _), SelectionSource::Copied(b, _)) => a == b,
                    _ => false,
                }
        });
        self.selection = Some(found.clone());
        if !unchanged {
            if matches!(found.source, SelectionSource::Copied(..)) {
                self.commands.clear();
                self.panel.show_copied_translation(found.anchor);
                return;
            }
            self.commands = enabled_commands();
            let names: Vec<String> = self
                .commands
                .iter()
                .map(|command| command.1.clone())
                .collect();
            self.panel.show_tools(&names, found.anchor);
        }
    }

    fn detect(&mut self) -> Option<BrowserSelection> {
        let previous = self.last_terminal.take();
        let (window, pid, terminal) = foreground_target()?;
        if !terminal { return self.detect_range(window, pid, false); }
        let seq = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        self.last_terminal = Some((window, seq));
        if let Some(found) = self.detect_range(window, pid, true) { return Some(found); }
        // Mintty may expose only a window. Never simulate Copy or read stale clipboard data.
        if !terminal_copy_current(window, pid, seq) { return None; }
        selection_element(&self.uia, window, pid, true)?;
        if let Some(old) = self.selection.as_ref().filter(|s| s.window == window) {
            if let SelectionSource::Copied(n, since) = old.source {
                if n == seq && since.elapsed() < Duration::from_secs(8) { return Some(old.clone()); }
            }
        }
        if !fresh_copy(previous, window, seq) { return None; }
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.ok()?;
        let anchor = RECT { left:p.x, top:p.y, right:p.x+1, bottom:p.y+1 };
        Some(BrowserSelection { window, source: SelectionSource::Copied(seq, std::time::Instant::now()), anchor })
    }

    fn detect_range(&self, window: HWND, pid: u32, terminal: bool) -> Option<BrowserSelection> {
        let document = selection_element(&self.uia, window, pid, terminal)?;
        let pattern: IUIAutomationTextPattern =
            unsafe { document.GetCurrentPattern(UIA_TextPatternId) }
                .ok()?
                .cast()
                .ok()?;
        let ranges = unsafe { pattern.GetSelection() }.ok()?;
        let count = unsafe { ranges.Length() }.ok()?;
        // Never translate only the first row of a rectangular terminal selection.
        if terminal && count != 1 { return None; }
        for index in 0..count.min(4) {
            let range = unsafe { ranges.GetElement(index) }.ok()?;
            let non_empty = unsafe {
                range.CompareEndpoints(
                    TextPatternRangeEndpoint_Start,
                    &range,
                    TextPatternRangeEndpoint_End,
                )
            }
            .ok()?;
            if non_empty >= 0 {
                continue;
            }
            let anchor = unsafe { range_rect(&range) }?;
            return Some(BrowserSelection {
                window,
                source: SelectionSource::Range(document, range),
                anchor,
            });
        }
        None
    }

    fn execute_current(&mut self, command: Option<String>) {
        if !settings::enabled() {
            self.dismiss();
            return;
        }
        let Some(selection) = self.selection.clone() else {
            return;
        };
        if !still_selected(&self.uia, &selection) {
            self.dismiss();
            return;
        }
        if crate::fullscreen::suppress() { self.dismiss(); return; }
        let Some(text) = (match &selection.source {
            SelectionSource::Range(_, range) => unsafe { range.GetText(MAX_UIA_TEXT) }.ok().map(|text| text.to_string()),
            SelectionSource::Copied(seq, _) if command.is_none() => read_terminal_copy(selection.window, *seq),
            SelectionSource::Copied(..) => None,
        })
        else {
            beep();
            return;
        };
        if !text_allowed(&text) || !still_selected(&self.uia, &selection) {
            beep();
            return;
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, receiver) = mpsc::channel();
        self.answer = None;
        self.job = Some(Job {
            id,
            command: command.clone(),
            receiver,
        });
        self.panel.show_busy(selection.anchor);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let request = match command {
                Some(command) => Request::Execute { id, command, text },
                None => Request::Translate {
                    id,
                    target: Target::Auto,
                    text,
                },
            };
            let result = match wubi_ai_proto::win::call(request, CALL_TIMEOUT) {
                Ok(Response::Text { text, .. }) => Ok(text),
                Ok(Response::Error { code, .. }) => Err(code),
                Ok(Response::Pong { .. }) | Ok(Response::Released { .. }) | Err(_) => {
                    Err(ErrorCode::Failed)
                }
            };
            if tx.send(result).is_err() {
                return;
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_BROWSER_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn drain_done(&mut self) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        let Ok(result) = job.receiver.try_recv() else {
            return;
        };
        let command = job.command.clone();
        self.job = None;
        let Some(selection) = self.selection.clone() else {
            self.dismiss();
            return;
        };
        if !still_selected(&self.uia, &selection) {
            self.dismiss();
            return;
        }
        match result {
            Ok(text) if text_allowed(&text) => {
                self.answer = Some(Answer {
                    text: text.clone(),
                    anchor: selection.anchor,
                    command,
                });
                self.panel.show_result(&text, "", selection.anchor);
            }
            _ => {
                beep();
                self.dismiss();
            }
        }
    }

    fn regenerate(&mut self) {
        let Some(answer) = self.answer.as_ref() else {
            return;
        };
        self.execute_current(answer.command.clone());
    }

    fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            std::thread::spawn(move || {
                let _ = wubi_ai_proto::win::call(Request::Cancel { id: job.id }, CALL_TIMEOUT);
            });
        }
        self.dismiss();
    }

    fn copy_answer(&mut self) {
        let Some((text, anchor)) = self
            .answer
            .as_ref()
            .map(|answer| (answer.text.clone(), answer.anchor))
        else {
            return;
        };
        let note = if copy_text(&text, self.hwnd) {
            "已复制"
        } else {
            "复制失败"
        };
        self.panel.show_result(&text, note, anchor);
    }

    fn dismiss(&mut self) {
        self.panel.hide();
        self.selection = None;
        self.answer = None;
        if let Some(job) = self.job.take() {
            std::thread::spawn(move || {
                let _ = wubi_ai_proto::win::call(Request::Cancel { id: job.id }, CALL_TIMEOUT);
            });
        }
    }
}

thread_local! {
    static WATCHER: std::cell::RefCell<Option<Watcher>> = const { std::cell::RefCell::new(None) };
    static HOTKEY_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SCREEN_HOTKEY_SETTING: std::cell::Cell<u32> = const { std::cell::Cell::new(settings::DEFAULT_SCREENSHOT_HOTKEY) };
    // All tray and hotkey launches share this message thread, including legacy modes.
    static SCREEN_CHILD: std::cell::RefCell<Option<std::thread::JoinHandle<Option<std::process::Child>>>> = const { std::cell::RefCell::new(None) };
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static CLASS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Starts the watcher on its own COM apartment. Failure simply leaves the TSF
/// selection path unchanged.
pub fn start() {
    let _ = std::thread::Builder::new()
        .name("wubi-ai-browser".into())
        .spawn(run);
}

fn run() {
    let com_ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let uia: Option<IUIAutomation> = if com_ready {
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()
    } else {
        None
    };
    // The screenshot hotkey/tray must still work if browser UI Automation is unavailable.
    if !ensure_class() {
        return;
    }
    let module = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            windows::core::w!(""),
            // Hidden top-level owner: message-only windows miss TaskbarCreated broadcasts.
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(HINSTANCE(module.0)),
            None,
        )
    } {
        Ok(hwnd) => hwnd,
        Err(_) => return,
    };
    let mut panel = Panel::new();
    let raw = hwnd.0 as isize;
    panel.set_handler(std::sync::Arc::new(move |action| unsafe {
        let _ = PostMessageW(
            Some(HWND(raw as *mut c_void)),
            WM_BROWSER_ACTION,
            WPARAM(action_code(action)),
            LPARAM(0),
        );
    }));
    TASKBAR_CREATED.store(
        unsafe { RegisterWindowMessageW(windows::core::w!("TaskbarCreated")) },
        Ordering::Relaxed,
    );
    let hotkey = settings::screenshot_hotkey();
    SCREEN_HOTKEY_SETTING.set(hotkey);
    let (modifiers, key) = global_hotkey_parts(hotkey);
    HOTKEY_ACTIVE.set(
        unsafe { RegisterHotKey(Some(hwnd), SCREEN_HOTKEY, modifiers | MOD_NOREPEAT, key) }.is_ok(),
    );
    add_tray_icon(hwnd);
    if let Some(uia) = uia {
        WATCHER.with_borrow_mut(|slot| {
            *slot = Some(Watcher {
                uia,
                hwnd,
                panel,
                selection: None,
                answer: None,
                job: None,
                commands: enabled_commands(),
                last_terminal: None,
            });
        });
    }
    unsafe {
        SetTimer(Some(hwnd), PROBE_TIMER, PROBE_MS, None);
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if HOTKEY_ACTIVE.replace(false) {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), SCREEN_HOTKEY);
        }
    }
    delete_tray_icon(hwnd);
    WATCHER.with_borrow_mut(|slot| {
        if let Some(mut watcher) = slot.take() {
            watcher.panel.destroy();
        }
    });
    unsafe {
        let _ = KillTimer(Some(hwnd), PROBE_TIMER);
        let _ = DestroyWindow(hwnd);
    }
    if com_ready {
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}

fn action_code(action: Action) -> usize {
    match action {
        Action::Translate => 1,
        Action::Copy => 2,
        Action::Regenerate => 3,
        Action::Stop => 4,
        Action::Close => 5,
        Action::Execute(index) => 0x100 + index as usize,
    }
}

fn action_from(code: usize) -> Option<Action> {
    Some(match code {
        1 => Action::Translate,
        2 => Action::Copy,
        3 => Action::Regenerate,
        4 => Action::Stop,
        5 => Action::Close,
        0x100..=0x1ff => Action::Execute((code - 0x100) as u8),
        _ => return None,
    })
}

fn on_action(action: Action) {
    WATCHER.with_borrow_mut(|slot| {
        let Some(watcher) = slot.as_mut() else {
            return;
        };
        match action {
            Action::Translate => watcher.execute_current(None),
            Action::Execute(index) => {
                let command = watcher
                    .commands
                    .get(index as usize)
                    .map(|command| command.0.clone());
                if let Some(command) = command {
                    watcher.execute_current(Some(command));
                }
            }
            Action::Copy => watcher.copy_answer(),
            Action::Regenerate => watcher.regenerate(),
            Action::Stop => watcher.stop(),
            Action::Close => watcher.dismiss(),
        }
    });
}

fn on_tick() {
    WATCHER.with_borrow_mut(|slot| {
        if let Some(watcher) = slot.as_mut() {
            watcher.probe();
        }
    });
}

fn on_done() {
    WATCHER.with_borrow_mut(|slot| {
        if let Some(watcher) = slot.as_mut() {
            watcher.drain_done();
        }
    });
}

unsafe extern "system" fn watch_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == PROBE_TIMER => {
            on_tick();
            LRESULT(0)
        }
        WM_BROWSER_ACTION => {
            if let Some(action) = action_from(wparam.0) {
                on_action(action);
            }
            LRESULT(0)
        }
        WM_BROWSER_DONE => {
            on_done();
            LRESULT(0)
        }
        WM_TRAY if lparam.0 as u32 == WM_RBUTTONUP || lparam.0 as u32 == WM_CONTEXTMENU => {
            show_tray_menu(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == SCREEN_HOTKEY as usize => {
            launch_tray_action(MENU_SCREEN);
            LRESULT(0)
        }
        WM_COMMAND => {
            launch_tray_action(wparam.0 & 0xffff);
            LRESULT(0)
        }
        _ if msg == TASKBAR_CREATED.load(Ordering::Relaxed) && msg != 0 => {
            add_tray_icon(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn global_hotkey_parts(setting: u32) -> (HOT_KEY_MODIFIERS, u32) {
    let mut modifiers = HOT_KEY_MODIFIERS(0);
    if setting & settings::HOTKEY_CTRL != 0 {
        modifiers |= MOD_CONTROL;
    }
    if setting & settings::HOTKEY_SHIFT != 0 {
        modifiers |= MOD_SHIFT;
    }
    if setting & settings::HOTKEY_ALT != 0 {
        modifiers |= MOD_ALT;
    }
    (modifiers, setting & 0xff)
}

fn hotkey_name(setting: u32) -> String {
    let mut parts = Vec::new();
    if setting & settings::HOTKEY_CTRL != 0 {
        parts.push("Ctrl".to_owned());
    }
    if setting & settings::HOTKEY_SHIFT != 0 {
        parts.push("Shift".to_owned());
    }
    if setting & settings::HOTKEY_ALT != 0 {
        parts.push("Alt".to_owned());
    }
    parts.push(char::from_u32(setting & 0xff).unwrap_or('?').to_string());
    parts.join("+")
}

fn screenshot_tip(registered: bool, setting: u32) -> String {
    let key = hotkey_name(setting);
    if registered {
        format!("牧龙五笔 · {key} 截图；右键更多操作")
    } else {
        format!("牧龙五笔 · {key} 不可用（可能被占用），请右键选择统一截图")
    }
}

fn tray_data(hwnd: HWND) -> (NOTIFYICONDATAW, bool) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    let icon_path = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join("mulong.ico")));
    let owned = icon_path.and_then(|path| {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            LoadImageW(
                None,
                PCWSTR(wide.as_ptr()),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            )
            .ok()
            .map(|handle| windows::Win32::UI::WindowsAndMessaging::HICON(handle.0))
        }
    });
    data.hIcon = owned
        .or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).ok() })
        .unwrap_or_default();
    let tip: Vec<u16> = screenshot_tip(HOTKEY_ACTIVE.get(), SCREEN_HOTKEY_SETTING.get())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let len = tip.len().min(data.szTip.len());
    data.szTip[..len].copy_from_slice(&tip[..len]);
    (data, owned.is_some())
}

fn add_tray_icon(hwnd: HWND) {
    let (data, owned) = tray_data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
        if owned {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(data.hIcon);
        }
    }
}

fn delete_tray_icon(hwnd: HWND) {
    let data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn tray_action(command: usize) -> Option<(&'static str, Option<&'static str>)> {
    match command {
        MENU_SCREEN => Some(("wubi-ai.exe", Some("unified"))),
        MENU_CLIPBOARD => Some(("wubi-ai.exe", Some("clipboard"))),
        MENU_OCR => Some(("wubi-ai.exe", Some("ocr"))),
        MENU_TRANSLATE => Some(("wubi-ai.exe", Some("translate"))),
        MENU_TABLE => Some(("wubi-ai.exe", Some("table"))),
        MENU_SETTINGS => Some(("wubi-settings.exe", None)),
        _ => None,
    }
}

/// A pure single-flight gate, also testable without spawning a real process.
fn launch_if_idle<T>(
    slot: &mut Option<T>,
    finished: impl FnOnce(&mut T) -> bool,
    spawn: impl FnOnce() -> Option<T>,
) {
    if let Some(current) = slot.as_mut() {
        if !finished(current) {
            return;
        }
    }
    *slot = spawn();
}

fn launch_tray_action(command: usize) {
    let Some((program, mode)) = tray_action(command) else {
        return;
    };
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(ToOwned::to_owned))
    else {
        return;
    };
    let mut command = std::process::Command::new(dir.join(program));
    command.current_dir(dir);
    if let Some(mode) = mode {
        let Some(index) = crate::SCREEN_MODES.iter().position(|&m| m == mode) else { return };
        SCREEN_CHILD.with_borrow_mut(|slot| {
            if slot.as_ref().is_some_and(|handle| !handle.is_finished()) { return; }
            let previous = slot.take().and_then(|handle| handle.join().ok().flatten());
            launch_if_idle(slot, |handle| handle.is_finished(), || {
                std::thread::Builder::new().spawn(move || {
                    use std::io::{Read, Write};
                    use std::process::Stdio;
                    let mut child = match previous.and_then(|mut c| c.try_wait().ok()?.is_none().then_some(c)) {
                        Some(child) => child,
                        _ => command.arg("--screen-worker").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?,
                    };
                    child.stdin.as_mut()?.write_all(&[index as u8]).ok()?;
                    let mut done = [0];
                    child.stdout.as_mut()?.read_exact(&mut done).ok()?;
                    (done == *b"!").then_some(child)
                }).ok()
            });
        });
    } else {
        let _ = command.spawn();
    }
}

fn show_tray_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let key = hotkey_name(SCREEN_HOTKEY_SETTING.get());
    let unified = if HOTKEY_ACTIVE.get() {
        format!("统一截图（{key}）")
    } else {
        format!("统一截图（{key} 不可用）")
    };
    let entries = [
        (MENU_SCREEN, unified.as_str()),
        (MENU_CLIPBOARD, "从剪贴板截图"),
        (MENU_OCR, "截图识字"),
        (MENU_TRANSLATE, "截图翻译"),
        (MENU_TABLE, "截图表格"),
    ];
    unsafe {
        for (id, label) in entries {
            let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let settings: Vec<u16> = "打开牧龙五笔设置".encode_utf16().chain(Some(0)).collect();
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, PCWSTR(settings.as_ptr()));
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_ok() {
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyMenu(menu);
    }
}

fn ensure_class() -> bool {
    *CLASS.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(watch_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

fn terminal_exe(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or("");
    ["WindowsTerminal.exe", "WindowsTerminalPreview.exe", "mintty.exe"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

fn foreground_target() -> Option<(HWND, u32, bool)> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
    }
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    let path = process_image(pid)?;
    let terminal = terminal_exe(&path);
    (terminal || is_browser_exe(&path)).then_some((window, pid, terminal))
}

fn fresh_copy(previous: Option<(HWND, u32)>, window: HWND, seq: u32) -> bool {
    previous.is_some_and(|(w, n)| w == window && n != 0 && seq != 0 && seq != n)
}

fn terminal_copy_current(window: HWND, pid: u32, seq: u32) -> bool {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    unsafe {
        let Ok(owner) = GetClipboardOwner() else { return false; };
        let mut actual = 0;
        GetWindowThreadProcessId(owner, Some(&mut actual));
        seq != 0 && GetForegroundWindow() == window && actual == pid
            && GetAncestor(owner, GA_ROOT) == window && GetClipboardSequenceNumber() == seq
            && IsClipboardFormatAvailable(13).is_ok()
    }
}

fn decode_copy(units: &[u16]) -> Option<String> {
    let end = units.iter().take(MAX_UIA_TEXT as usize).position(|&c| c == 0)?;
    String::from_utf16(&units[..end]).ok().filter(|s| text_allowed(s))
}

fn read_terminal_copy(window: HWND, seq: u32) -> Option<String> {
    use windows::Win32::System::{DataExchange::GetClipboardData, Memory::GlobalSize};
    use windows::Win32::Foundation::HGLOBAL;
    let (current, pid, true) = foreground_target()? else { return None; };
    if window != current { return None; }
    unsafe {
        OpenClipboard(None).ok()?;
        let result = (|| {
            if !terminal_copy_current(window, pid, seq) { return None; }
            let h = HGLOBAL(GetClipboardData(13).ok()?.0);
            let len = GlobalSize(h) / 2;
            if len == 0 { return None; }
            let p = GlobalLock(h).cast::<u16>();
            if p.is_null() { return None; }
            let text = decode_copy(std::slice::from_raw_parts(p, len.min(MAX_UIA_TEXT as usize)));
            let _ = GlobalUnlock(h);
            text
        })();
        let _ = CloseClipboard();
        result
    }
}

fn selection_element(uia: &IUIAutomation, window: HWND, pid: u32, terminal: bool) -> Option<IUIAutomationElement> {
    if terminal {
        // Use the active pane, not the first text provider from an inactive tab/split.
        let focused = unsafe { uia.GetFocusedElement() }.ok()?;
        let facts = document_facts(&focused)?;
        if unsafe { focused.CurrentProcessId() }.ok()? != pid as i32
            || facts.is_password != Some(false) || facts.control_type == UIA_EditControlTypeId.0
            || unsafe { focused.CurrentIsOffscreen() }.ok()?.as_bool() { return None; }
        return Some(focused);
    }
    let root = unsafe { uia.ElementFromHandle(window) }.ok()?;
    let document = find_document(uia, &root, pid)?;
    (document_allowed(document_facts(&document)?) && focus_allowed(focused_facts(uia, pid)?)).then_some(document)
}

fn process_image(pid: u32) -> Option<String> {
    let handle: HANDLE =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// The page document under the browser window, owned by the same process.
fn find_document(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
    pid: u32,
) -> Option<IUIAutomationElement> {
    let same_process = |element: &IUIAutomationElement| {
        unsafe { element.CurrentProcessId() }.ok() == Some(pid as i32)
    };
    if unsafe { root.CurrentControlType() }.ok() == Some(UIA_DocumentControlTypeId) {
        return same_process(root).then(|| root.clone());
    }
    let condition = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_DocumentControlTypeId.0),
        )
    }
    .ok()?;
    let document = unsafe { root.FindFirst(TreeScope_Descendants, &condition) }.ok()?;
    same_process(&document).then_some(document)
}

/// Reads the document's negative safety facts. No text is touched.
fn document_facts(element: &IUIAutomationElement) -> Option<DocumentFacts> {
    Some(DocumentFacts {
        control_type: unsafe { element.CurrentControlType() }.ok()?.0,
        is_password: unsafe { element.CurrentIsPassword() }
            .ok()
            .map(|v| v.as_bool()),
    })
}

/// Reads the focused element's control type and password state, still without
/// touching any text.
fn focused_facts(uia: &IUIAutomation, pid: u32) -> Option<FocusFacts> {
    let focused = unsafe { uia.GetFocusedElement() }.ok()?;
    Some(FocusFacts {
        same_process: unsafe { focused.CurrentProcessId() }.ok() == Some(pid as i32),
        control_type: unsafe { focused.CurrentControlType() }.ok()?.0,
        is_password: unsafe { focused.CurrentIsPassword() }
            .ok()
            .map(|v| v.as_bool()),
    })
}

fn same_document(
    uia: &IUIAutomation,
    first: &IUIAutomationElement,
    second: &IUIAutomationElement,
) -> bool {
    unsafe { uia.CompareElements(first, second) }.is_ok_and(|same| same.as_bool())
}

/// True while the clicked selection is still the same page selection.
fn still_selected(uia: &IUIAutomation, selection: &BrowserSelection) -> bool {
    if unsafe { GetForegroundWindow() } != selection.window {
        return false;
    }
    let Some((window, pid, terminal)) = foreground_target() else {
        return false;
    };
    if window != selection.window {
        return false;
    }
    let (original, selected) = match &selection.source {
        SelectionSource::Copied(seq, _) => return terminal && terminal_copy_current(window, pid, *seq)
            && selection_element(uia, window, pid, true).is_some(),
        SelectionSource::Range(element, range) => (element, range),
    };
    let Some(document) = selection_element(uia, window, pid, terminal) else { return false; };
    let same = same_document(uia, &document, original);
    if !same {
        return false;
    }
    let Some(pattern) = (unsafe { document.GetCurrentPattern(UIA_TextPatternId) })
        .ok()
        .and_then(|pattern| pattern.cast::<IUIAutomationTextPattern>().ok())
    else {
        return false;
    };
    let Ok(ranges) = (unsafe { pattern.GetSelection() }) else {
        return false;
    };
    let Ok(count) = (unsafe { ranges.Length() }) else {
        return false;
    };
    if count < 1 || (terminal && count != 1) {
        return false;
    }
    let Ok(range) = (unsafe { ranges.GetElement(0) }) else {
        return false;
    };
    let (Ok(start), Ok(end)) = (
        unsafe {
            range.CompareEndpoints(
                TextPatternRangeEndpoint_Start,
                selected,
                TextPatternRangeEndpoint_Start,
            )
        },
        unsafe {
            range.CompareEndpoints(
                TextPatternRangeEndpoint_End,
                selected,
                TextPatternRangeEndpoint_End,
            )
        },
    ) else {
        return false;
    };
    selection_matches(true, same, start, end, true)
}

/// The bounding rectangle of the first visible piece of `range`. The caller
/// has an STA and frees the returned array immediately.
unsafe fn range_rect(range: &IUIAutomationTextRange) -> Option<RECT> {
    let array = unsafe { range.GetBoundingRectangles() }.ok()?;
    if array.is_null() {
        return None;
    }
    let mut data: *mut c_void = std::ptr::null_mut();
    if unsafe { SafeArrayAccessData(array, &mut data) }.is_err() {
        let _ = unsafe { SafeArrayDestroy(array) };
        return None;
    }
    let rect = (|| {
        let lower = unsafe { SafeArrayGetLBound(array, 1) }.ok()?;
        let upper = unsafe { SafeArrayGetUBound(array, 1) }.ok()?;
        let count = upper.checked_sub(lower)?.checked_add(1)?;
        if count < 4 || data.is_null() {
            return None;
        }
        let values = unsafe { std::slice::from_raw_parts(data as *const f64, count as usize) };
        first_rect(values)
    })();
    let _ = unsafe { SafeArrayUnaccessData(array) };
    let _ = unsafe { SafeArrayDestroy(array) };
    rect
}

/// UIA returns quadruples of (x, y, width, height) in screen pixels.
fn first_rect(values: &[f64]) -> Option<RECT> {
    let (x, y, width, height) = (
        values.first()?,
        values.get(1)?,
        values.get(2)?,
        values.get(3)?,
    );
    if ![x, y, width, height].iter().all(|value| value.is_finite())
        || *width <= 0.0
        || *height <= 0.0
    {
        return None;
    }
    Some(RECT {
        left: x.round() as i32,
        top: y.round() as i32,
        right: (x + width).round() as i32,
        bottom: (y + height).round() as i32,
    })
}

fn beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONWARNING);
    }
}

/// Copies an explicitly requested translation to the clipboard.
fn copy_text(text: &str, owner: HWND) -> bool {
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let copied = (|| {
            EmptyClipboard().ok()?;
            let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let ptr = GlobalLock(mem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
            let _ = GlobalUnlock(mem);
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        copied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_panel_actions_round_trip_without_a_replace_action() {
        for action in [
            Action::Translate,
            Action::Execute(0),
            Action::Execute(127),
            Action::Copy,
            Action::Regenerate,
            Action::Stop,
            Action::Close,
        ] {
            assert_eq!(action_from(action_code(action)), Some(action));
        }
        assert_eq!(action_from(0), None);
        assert_eq!(action_from(0x200), None);
    }

    #[test]
    fn tray_commands_map_to_expected_sibling_processes() {
        assert_eq!(tray_action(MENU_OCR), Some(("wubi-ai.exe", Some("ocr"))));
        assert_eq!(
            tray_action(MENU_CLIPBOARD),
            Some(("wubi-ai.exe", Some("clipboard")))
        );
        assert_eq!(
            tray_action(MENU_TRANSLATE),
            Some(("wubi-ai.exe", Some("translate")))
        );
        assert_eq!(
            tray_action(MENU_TABLE),
            Some(("wubi-ai.exe", Some("table")))
        );
        assert_eq!(
            tray_action(MENU_SETTINGS),
            Some(("wubi-settings.exe", None))
        );
        assert_eq!(tray_action(0), None);
    }

    #[test]
    fn repeated_hotkey_or_tray_requests_launch_only_one_synthetic_session() {
        let mut slot = None;
        let mut launches = 0;
        for _ in 0..10 {
            launch_if_idle(
                &mut slot,
                |_: &mut bool| false,
                || {
                    launches += 1;
                    Some(false)
                },
            );
        }
        assert_eq!(launches, 1);
        assert_eq!(slot, Some(false));
        // Once the child has exited a fresh session can be launched.
        launch_if_idle(
            &mut slot,
            |_| true,
            || {
                launches += 1;
                Some(false)
            },
        );
        assert_eq!(launches, 2);
        // A failed spawn leaves no busy latch and can be retried.
        launch_if_idle(&mut slot, |_| true, || None);
        assert!(slot.is_none());
        launch_if_idle(
            &mut slot,
            |_| false,
            || {
                launches += 1;
                Some(false)
            },
        );
        assert_eq!(launches, 3);
    }

    #[test]
    fn screenshot_entry_and_conflict_fallback_are_explicit() {
        assert_eq!(
            tray_action(MENU_SCREEN),
            Some(("wubi-ai.exe", Some("unified")))
        );
        let setting = settings::DEFAULT_SCREENSHOT_HOTKEY;
        let (mods, key) = global_hotkey_parts(setting);
        assert_eq!(key, 0x41);
        assert_eq!(mods, MOD_ALT);
        assert!(screenshot_tip(true, setting).contains("Alt+A"));
        assert!(screenshot_tip(false, setting).contains("不可用"));
        assert!(screenshot_tip(false, setting).contains("右键选择统一截图"));
    }

    #[test]
    fn terminals_require_exact_names_and_fresh_copies() {
        assert!(terminal_exe(r"C:\Apps\WindowsTerminal.exe"));
        assert!(terminal_exe("/usr/bin/MINTTY.EXE"));
        assert!(!terminal_exe("notmintty.exe"));
        assert!(!terminal_exe("wt.exe"));
        let w = HWND(1 as _);
        assert!(!fresh_copy(None, w, 7));
        assert!(!fresh_copy(Some((w,7)), w, 7));
        assert!(!fresh_copy(Some((w,7)), HWND(2 as _), 8));
        assert!(fresh_copy(Some((w,7)), w, 8));
        assert_eq!(decode_copy(&[65, 0, 66]).as_deref(), Some("A"));
        for bad in [&[32,0][..], &[65], &[0xd800,0]] { assert!(decode_copy(bad).is_none()); }
        assert!(decode_copy(&vec![65; MAX_TEXT+2]).is_none());
    }

    #[test]
    fn only_known_browser_images_are_watched() {
        assert!(is_browser_exe(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        ));
        assert!(is_browser_exe(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\MSEDGE.EXE"
        ));
        assert!(is_browser_exe("/usr/share/firefox.exe"));
        assert!(!is_browser_exe(r"C:\Windows\System32\notepad.exe"));
        assert!(!is_browser_exe(""));
        assert!(!is_browser_exe(r"C:\tools\chrome.exe.bak"));
    }

    fn facts(control_type: i32, password: Option<bool>) -> DocumentFacts {
        DocumentFacts {
            control_type,
            is_password: password,
        }
    }

    #[test]
    fn page_documents_fail_closed_on_password_or_control_type() {
        let document = UIA_DocumentControlTypeId.0;
        assert!(document_allowed(facts(document, Some(false))));
        assert!(!document_allowed(facts(document, Some(true))));
        assert!(!document_allowed(facts(document, None)));
        assert!(!document_allowed(facts(
            UIA_DocumentControlTypeId.0 + 1,
            Some(false)
        )));
    }

    fn focus(control_type: i32, password: Option<bool>) -> FocusFacts {
        FocusFacts {
            same_process: true,
            control_type,
            is_password: password,
        }
    }

    #[test]
    fn focus_must_stay_outside_editable_and_password_controls() {
        assert!(focus_allowed(focus(
            UIA_DocumentControlTypeId.0,
            Some(false)
        )));
        assert!(focus_allowed(focus(UIA_DocumentControlTypeId.0, None)));
        assert!(!focus_allowed(focus(UIA_EditControlTypeId.0, Some(false))));
        assert!(!focus_allowed(focus(UIA_EditControlTypeId.0, Some(true))));
        assert!(!focus_allowed(focus(
            UIA_DocumentControlTypeId.0,
            Some(true)
        )));
        let mut other_process = focus(UIA_DocumentControlTypeId.0, Some(false));
        other_process.same_process = false;
        assert!(!focus_allowed(other_process));
    }

    #[test]
    fn a_selection_must_match_window_document_range_and_focus() {
        assert!(selection_matches(true, true, 0, 0, true));
        for (window, document, start, end, focus_ok) in [
            (false, true, 0, 0, true),
            (true, false, 0, 0, true),
            (true, true, -1, 0, true),
            (true, true, 0, 1, true),
            (true, true, 0, 0, false),
        ] {
            assert!(!selection_matches(window, document, start, end, focus_ok));
        }
    }

    #[test]
    fn only_bounded_non_blank_text_reaches_the_model() {
        assert!(text_allowed("Hello world"));
        assert!(!text_allowed("  \r\n\t"));
        assert!(!text_allowed(""));
        assert!(text_allowed(&"字".repeat(MAX_TEXT / 3)));
        assert!(!text_allowed(&"字".repeat(MAX_TEXT / 3 + 1)));
        assert!(!text_allowed(&"a".repeat(MAX_TEXT + 1)));
    }

    #[test]
    fn bounding_rectangles_use_the_first_finite_positive_rectangle() {
        assert_eq!(
            first_rect(&[10.0, 20.0, 30.0, 40.0]),
            Some(RECT {
                left: 10,
                top: 20,
                right: 40,
                bottom: 60
            })
        );
        // Additional rectangles from a wrapped selection are ignored.
        assert_eq!(
            first_rect(&[1.0, 2.0, 3.0, 4.0, 100.0, 200.0, 300.0, 400.0]),
            Some(RECT {
                left: 1,
                top: 2,
                right: 4,
                bottom: 6
            })
        );
        assert_eq!(first_rect(&[]), None);
        assert_eq!(first_rect(&[1.0, 2.0, 0.0, 4.0]), None);
        assert_eq!(first_rect(&[f64::NAN, 2.0, 3.0, 4.0]), None);
        assert_eq!(first_rect(&[1.0, 2.0, 3.0]), None);
    }
}
