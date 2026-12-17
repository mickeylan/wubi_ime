//! Selection translation for browser pages, chat message bodies and foreground
//! terminals.
//!
//! TSF only sees a browser's editable controls, not the page selection, so this
//! watcher uses UI Automation from the AI process instead. It runs on its own
//! COM apartment with a message loop, checks the foreground document, chat
//! message or focused terminal, and reads no selected text until the user
//! clicks the button. Before that click only the selection's range identity and
//! screen rectangle are inspected. After it, the same document, foreground
//! window and selection endpoints must still match before a bounded `GetText`
//! feeds the local model. WeChat's built-in browser runs in its own renderer
//! process, so that path is accepted only while the renderer window is owned by
//! a WeChat main window. Nothing is logged or persisted, no keys are simulated,
//! and the clipboard is written only when the user clicks copy. A WeChat message
//! the user copied by hand is offered through that same clipboard path; its
//! owner window, process and sequence number are re-checked after the click
//! before a bounded read, and no key is ever simulated.

use crate::ai_panel::{Action, Mode, Panel};
use crate::settings;
use std::collections::HashMap;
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
    CloseClipboard, EmptyClipboard, GetClipboardOwner, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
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
    IUIAutomationTextRange, IUIAutomationTreeWalker, TextPatternRangeEndpoint_End,
    TextPatternRangeEndpoint_Start, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_CustomControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_PaneControlTypeId, UIA_TextControlTypeId, UIA_TextPatternId,
    UIA_WindowControlTypeId,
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
    DispatchMessageW, GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, KillTimer, LoadIconW, LoadImageW, PostMessageW, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, TrackPopupMenu, TranslateMessage,
    WindowFromPoint, GA_ROOT, GA_ROOTOWNER, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE,
    MB_ICONWARNING, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
    WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_HOTKEY, WM_NULL, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSEXW, WS_POPUP,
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
/// WeChat 4.2's self-drawn main window answers point queries with only its root
/// Window, so the fallback walks the RawView instead. The walk is bounded in
/// depth, node count and frequency so a 400 ms probe never turns into an
/// unbounded traversal of the chat window.
const RAW_MAX_DEPTH: usize = 8;
const RAW_MAX_NODES: usize = 200;
const RAW_RETRY: Duration = Duration::from_millis(1000);
/// A selection rectangle may be painted this far from the cursor and still be
/// the text the user selected under it.
const RAW_POINT_RADIUS: i32 = 2;
/// How long a manual copy made in the foreground WeChat main window is offered
/// for translation. Before the click only the clipboard owner, process, format
/// and sequence number are inspected, so an old or replaced copy expires.
const WECHAT_COPY_TTL: Duration = Duration::from_secs(8);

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

/// Chat applications whose message-body selection we may translate. WeChat 4.x
/// ships as Weixin.exe, older builds as WeChat.exe; Feishu and its international
/// Lark build are Chromium/Electron apps. A chat message body may be a native
/// Text control, a Chromium Document, or a self-drawn Pane, so the selection is
/// anchored to the element under the mouse instead of a fixed document role.
const CHAT_EXES: &[&str] = &["wechat.exe", "weixin.exe", "feishu.exe", "lark.exe"];

/// WeChat's proprietary renderer images. They are never treated as general
/// browsers or chat apps: a page selection is accepted only while the renderer
/// window is owned by a WeChat main window, or while the provider is
/// hit-tested inside a WeChat main window (see `chat_provider_ok`).
const WECHAT_MAIN_EXES: &[&str] = &["wechat.exe", "weixin.exe"];
const WECHAT_RENDERER_EXES: &[&str] = &["wechatappex.exe", "weixinappex.exe"];

/// Which selection path the foreground window uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Browser,
    Chat,
    Terminal,
    /// A page rendered by WeChat's own browser process (`WeChatAppEx.exe` /
    /// `WeixinAppEx.exe`), proved to be owned by a WeChat main window.
    WeChatBrowser,
}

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

/// The element under the mouse that owns a chat window's text selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChatFacts {
    /// The element belongs to the chat app (main image or a same-image helper).
    same_app: bool,
    control_type: i32,
    is_password: Option<bool>,
}

/// Chat message bodies are not one fixed role: WeChat exposes native Text
/// controls, Feishu/Lark expose Chromium Documents, and some builds draw their
/// own Pane/Group/Custom subtrees that still provide TextPattern.
fn chat_control_allowed(control_type: i32) -> bool {
    [
        UIA_DocumentControlTypeId.0,
        UIA_TextControlTypeId.0,
        UIA_PaneControlTypeId.0,
        UIA_GroupControlTypeId.0,
        UIA_CustomControlTypeId.0,
    ]
    .contains(&control_type)
}

/// Fail closed on editable or password providers. There is no positive text
/// content check here; the caller must also prove the element was hit-tested
/// under the mouse inside the foreground chat window.
fn chat_source_allowed(facts: ChatFacts) -> bool {
    facts.same_app && facts.is_password != Some(true) && chat_control_allowed(facts.control_type)
}

/// Whether two screen rectangles share any pixel. Empty or inverted rectangles
/// never intersect, which is the conservative answer for a failed query.
fn rect_intersects(first: &RECT, second: &RECT) -> bool {
    first.left < second.right
        && second.left < first.right
        && first.top < second.bottom
        && second.top < first.bottom
}

/// The pre-click selection: the page document or chat text provider, one text
/// range and its screen rectangle. No page text is stored here.
#[derive(Clone)]
struct BrowserSelection {
    window: HWND,
    kind: TargetKind,
    source: SelectionSource,
    anchor: RECT,
    /// The WeChat main window that owns a WeChat renderer window. It must be
    /// re-derived and unchanged before the clicked selection can be read.
    owner: Option<(HWND, u32)>,
    /// The original cursor point of a RawView-found WeChat chat selection. The
    /// pointer has usually moved onto the button by the time the text is read,
    /// so the same point must be reused to re-verify the selection.
    raw: Option<POINT>,
}

/// One manual copy observed in the foreground WeChat main window. The clipboard
/// owner window, its process and the sequence number are captured before any
/// text is read, and all three must still match when the button is clicked.
#[derive(Clone)]
struct CopyTicket {
    owner: HWND,
    pid: u32,
    seq: u32,
    since: std::time::Instant,
}

#[derive(Clone)]
enum SelectionSource {
    Range(IUIAutomationElement, IUIAutomationTextRange),
    Copied(u32, std::time::Instant),
    WeChatCopy(CopyTicket),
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

/// Whether an executable image basename is one of the chat apps we watch.
fn is_chat_exe(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    CHAT_EXES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

fn exe_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Weixin.exe (4.x) or WeChat.exe (older builds), matched by basename.
fn is_wechat_main_exe(path: &str) -> bool {
    let name = exe_name(path);
    WECHAT_MAIN_EXES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

/// WeChat's own embedded-browser renderer. This image is never accepted on its
/// own; it only counts when a WeChat main window is proven to own the renderer.
fn is_wechat_renderer_exe(path: &str) -> bool {
    let name = exe_name(path);
    WECHAT_RENDERER_EXES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

/// Which accessibility providers may describe text inside a chat window. Every
/// chat app may use its own main image or a helper running the exact same
/// image. A WeChat main window may additionally host WeChat's proprietary
/// renderer, which is how WeChat's built-in browser exposes page text.
fn wechat_provider_allowed(main_path: &str, provider_path: &str) -> bool {
    provider_path.eq_ignore_ascii_case(main_path)
        || (is_wechat_main_exe(main_path) && is_wechat_renderer_exe(provider_path))
}

fn chat_provider_ok(main_path: &str, main_pid: u32, element_pid: u32) -> bool {
    chat_pid_ok(main_path, main_pid, element_pid)
        || (element_pid != 0
            && process_image(element_pid)
                .is_some_and(|path| wechat_provider_allowed(main_path, &path)))
}

/// Chat renderers (Chromium/Electron) may expose accessibility from a helper
/// process, so accept the main image or exactly the same executable path.
fn chat_pid_ok(main_path: &str, main_pid: u32, element_pid: u32) -> bool {
    element_pid != 0
        && (element_pid == main_pid
            || process_image(element_pid)
                .is_some_and(|path| path.eq_ignore_ascii_case(main_path)))
}

/// Bind standalone AppEx pages to the foreground renderer itself. An owned
/// page must instead have a verified WeChat main window as root owner.
fn wechat_renderer_main(window: HWND, renderer_pid: u32) -> Option<(HWND, u32)> {
    if renderer_pid == 0 || renderer_pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    if !process_image(renderer_pid).is_some_and(|path| is_wechat_renderer_exe(&path)) {
        return None;
    }
    unsafe {
        if GetAncestor(window, GA_ROOT) != window {
            return None;
        }
        let owner = GetAncestor(window, GA_ROOTOWNER);
        if owner == window && GetForegroundWindow() == window {
            let mut actual = 0;
            GetWindowThreadProcessId(window, Some(&mut actual));
            return (actual == renderer_pid).then_some((window, renderer_pid));
        }
        if owner.is_invalid() || owner == window || GetAncestor(owner, GA_ROOT) != owner {
            return None;
        }
        let mut main_pid = 0u32;
        GetWindowThreadProcessId(owner, Some(&mut main_pid));
        if main_pid == 0 || main_pid == renderer_pid || main_pid == GetCurrentProcessId() {
            return None;
        }
        let main_path = process_image(main_pid)?;
        if !is_wechat_main_exe(&main_path) {
            return None;
        }
        Some((owner, main_pid))
    }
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
    last_wechat: Option<(HWND, u32)>,
    raw_probe: Option<std::time::Instant>,
}

impl Watcher {
    fn probe(&mut self) {
        // An exclusive full-screen game gets neither the automatic button nor
        // any UI Automation probing. A result the user asked for is left
        // alone, and the watcher resumes when the game is gone.
        if crate::fullscreen::suppress() {
            self.last_terminal = None;
            self.last_wechat = None;
            if matches!(self.panel.mode(), None | Some(Mode::Button)) {
                self.dismiss();
            }
            return;
        }
        if !settings::enabled() {
            self.last_terminal = None;
            self.last_wechat = None;
            self.dismiss();
            return;
        }
        if matches!(
            self.panel.mode(),
            Some(Mode::Busy | Mode::Result | Mode::CopyResult)
        ) {
            self.last_terminal = None;
            self.last_wechat = None;
            let keep = self
                .selection
                .as_ref()
                .is_some_and(|selection| result_current(&self.uia, selection));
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
                && old.kind == found.kind
                && old.owner == found.owner
                && old.raw == found.raw
                && old.anchor == found.anchor
                && match (&old.source, &found.source) {
                    (SelectionSource::Range(a, _), SelectionSource::Range(b, _)) => same_document(&self.uia, a, b),
                    (SelectionSource::Copied(a, _), SelectionSource::Copied(b, _)) => a == b,
                    (SelectionSource::WeChatCopy(a), SelectionSource::WeChatCopy(b)) => same_copy(a, b),
                    _ => false,
                }
        });
        self.selection = Some(found.clone());
        if !unchanged {
            if matches!(
                found.source,
                SelectionSource::Copied(..) | SelectionSource::WeChatCopy(..)
            ) {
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
        let before = self.last_wechat.take();
        let (window, pid, kind) = foreground_target()?;
        if kind != TargetKind::Terminal {
            let wechat_main = kind == TargetKind::Chat
                && process_image(pid).is_some_and(|path| is_wechat_main_exe(&path));
            if !wechat_main {
                self.last_wechat = None;
                return self.detect_range(window, pid, kind);
            }
            // Record every observed sequence number while WeChat's main window
            // is foreground. Only a copy that appears after this baseline and
            // is owned by WeChat may offer the button.
            let seq = unsafe { GetClipboardSequenceNumber() };
            self.last_wechat = Some((window, seq));
            // A real text selection always wins over the clipboard shortcut.
            if let Some(found) = self.detect_range(window, pid, kind) {
                return Some(found);
            }
            return self.wechat_copy(window, pid, before, seq);
        }
        self.last_wechat = None;
        let seq = unsafe { GetClipboardSequenceNumber() };
        self.last_terminal = Some((window, seq));
        if let Some(found) = self.detect_range(window, pid, kind) { return Some(found); }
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
        Some(BrowserSelection {
            window,
            kind: TargetKind::Terminal,
            source: SelectionSource::Copied(seq, std::time::Instant::now()),
            anchor,
            owner: None,
            raw: None,
        })
    }

    /// Offers translation for Unicode text that WeChat's main window itself put
    /// on the clipboard while it was foreground. Only the owner, process, format
    /// and sequence number are inspected here; the text is read after the click.
    /// No key is simulated and the clipboard is never opened before the click.
    fn wechat_copy(
        &self,
        window: HWND,
        pid: u32,
        before: Option<(HWND, u32)>,
        seq: u32,
    ) -> Option<BrowserSelection> {
        // Keep the button at the copy point instead of following the pointer,
        // and drop it once the copy is too old.
        if let Some(old) = self
            .selection
            .as_ref()
            .filter(|selection| selection.window == window && selection.kind == TargetKind::Chat)
        {
            if let SelectionSource::WeChatCopy(ticket) = &old.source {
                if ticket.seq == seq && !copy_expired(ticket.since, std::time::Instant::now()) {
                    return Some(old.clone());
                }
            }
        }
        // The sequence number must have changed after this window became
        // foreground, so old content and copies made elsewhere never qualify.
        if !fresh_copy(before, window, seq) {
            return None;
        }
        let owner = unsafe { GetClipboardOwner() }.ok()?;
        if !copy_owner_ok(window, owner, pid, seq) {
            return None;
        }
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.ok()?;
        let anchor = RECT {
            left: point.x,
            top: point.y,
            right: point.x + 1,
            bottom: point.y + 1,
        };
        Some(BrowserSelection {
            window,
            kind: TargetKind::Chat,
            source: SelectionSource::WeChatCopy(CopyTicket {
                owner,
                pid,
                seq,
                since: std::time::Instant::now(),
            }),
            anchor,
            owner: None,
            raw: None,
        })
    }

    /// Chat apps keep keyboard focus in the input box while the mouse selects a
    /// message, so the selection is taken from the element under the cursor. Only
    /// metadata (element role, process, rectangles, range endpoints) is probed
    /// here; no text is read until the user clicks the button.
    fn detect_chat_range(&mut self, window: HWND, pid: u32) -> Option<BrowserSelection> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.ok()?;
        // The point must physically belong to the chat window. A point over our
        // own no-activate panel means the user is aiming at the button, not
        // starting a new selection, so keep the button in place.
        let under = unsafe { WindowFromPoint(point) };
        let top = unsafe { GetAncestor(under, GA_ROOT) };
        if top != window {
            return self.same_window_selection(window, top);
        }
        let main_path = process_image(pid)?;
        if !is_chat_exe(&main_path) { return None; }
        let root = unsafe { self.uia.ElementFromHandle(window) }.ok()?;
        let hit = unsafe { self.uia.ElementFromPoint(point) }.ok()?;
        let Ok(hit_pid) = (unsafe { hit.CurrentProcessId() }) else { return None; };
        let hit_pid = hit_pid as u32;
        if hit_pid == unsafe { GetCurrentProcessId() } {
            return self.keep_chat_selection(window);
        }
        if !chat_provider_ok(&main_path, pid, hit_pid) { return None; }
        let Ok(hit_rect) = (unsafe { hit.CurrentBoundingRectangle() }) else { return None; };
        if is_wechat_main_exe(&main_path)
            && unsafe { hit.CurrentControlType() }.ok() == Some(UIA_WindowControlTypeId)
        {
            return self.detect_raw_chat_range(window, pid, &main_path, &root, point);
        }
        let (element, range, anchor) = chat_selection(&self.uia, &hit, &root, &hit_rect)?;
        if !chat_focus_allows(&self.uia, &main_path, pid, &anchor) { return None; }
        Some(BrowserSelection {
            window,
            kind: TargetKind::Chat,
            source: SelectionSource::Range(element, range),
            anchor,
            owner: None,
            raw: None,
        })
    }

    /// WeChat 4.2 draws its main window itself: a point query returns only the
    /// root Window, which has no TextPattern, while the RawView below it still
    /// describes the messages. Look a bounded distance and breadth down that
    /// RawView for a visible, non-edit, non-password message control whose
    /// selection is painted at the cursor. Every node must belong to a provider
    /// accepted for this WeChat window. No text is read here.
    fn detect_raw_chat_range(
        &mut self,
        window: HWND,
        pid: u32,
        main_path: &str,
        raw_root: &IUIAutomationElement,
        point: POINT,
    ) -> Option<BrowserSelection> {
        if !self.raw_due() {
            return self.keep_chat_selection(window);
        }
        let (element, range, anchor) =
            raw_chat_selection(&self.uia, raw_root, main_path, pid, point)?;
        if !chat_focus_allows(&self.uia, main_path, pid, &anchor) {
            return None;
        }
        Some(BrowserSelection {
            window,
            kind: TargetKind::Chat,
            source: SelectionSource::Range(element, range),
            anchor,
            owner: None,
            raw: Some(point),
        })
    }

    /// Rate-limits the RawView fallback without slowing the ordinary paths.
    fn raw_due(&mut self) -> bool {
        let now = std::time::Instant::now();
        if self
            .raw_probe
            .is_some_and(|last| now.duration_since(last) < RAW_RETRY)
        {
            return false;
        }
        self.raw_probe = Some(now);
        true
    }

    /// Keeps the current chat selection while the cursor is over the panel.
    fn same_window_selection(&self, window: HWND, top: HWND) -> Option<BrowserSelection> {
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(top, Some(&mut owner)) };
        if owner != unsafe { GetCurrentProcessId() } {
            return None;
        }
        self.keep_chat_selection(window)
    }

    fn keep_chat_selection(&self, window: HWND) -> Option<BrowserSelection> {
        self.selection.clone().filter(|selection| {
            selection.window == window && selection.kind == TargetKind::Chat
                && matches!(selection.source, SelectionSource::Range(..))
        })
    }

    fn detect_range(&mut self, window: HWND, pid: u32, kind: TargetKind) -> Option<BrowserSelection> {
        if kind == TargetKind::Chat { return self.detect_chat_range(window, pid); }
        let terminal = kind == TargetKind::Terminal;
        // Keep the same renderer or verified root owner through the click.
        let owner = match kind {
            TargetKind::WeChatBrowser => Some(wechat_renderer_main(window, pid)?),
            _ => None,
        };
        let document = match kind {
            TargetKind::WeChatBrowser => selection_element_wechat(&self.uia, window, pid),
            _ => selection_element(&self.uia, window, pid, terminal),
        }?;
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
                kind,
                source: SelectionSource::Range(document, range),
                anchor,
                owner,
                raw: None,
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
            SelectionSource::WeChatCopy(ticket) if command.is_none() => read_wechat_copy(&self.uia, &selection, ticket),
            SelectionSource::Copied(..) | SelectionSource::WeChatCopy(..) => None,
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
                Ok(Response::Pong { .. })
                | Ok(Response::Released { .. })
                | Ok(Response::Status { .. })
                | Ok(Response::Managed { .. })
                | Err(_) => Err(ErrorCode::Failed),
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
        if !result_current(&self.uia, &selection) {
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
        // A failed probe also dismisses the panel. Keep its timestamp so an
        // empty selection cannot trigger a full tree walk every timer tick.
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
                last_wechat: None,
                raw_probe: None,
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
    let vk = setting & 0xff;
    parts.push(match vk {
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        _ => char::from_u32(vk).unwrap_or('?').to_string(),
    });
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
#[cfg(test)]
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
    if let Some(mode) = mode {
        let Some(index) = crate::SCREEN_MODES.iter().position(|&m| m == mode) else {
            return;
        };
        // The worker process is shared by screenshots and management. The
        // launch is off the message thread so the tray stays responsive.
        let _ = std::thread::Builder::new().spawn(move || {
            crate::screen_worker::run_mode(index);
        });
    } else {
        let mut command = std::process::Command::new(dir.join(program));
        command.current_dir(dir);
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

/// The selection path an executable image uses. A WeChat renderer is still
/// provisional: `foreground_target` must also prove window ownership.
fn target_kind(path: &str) -> Option<TargetKind> {
    if terminal_exe(path) {
        Some(TargetKind::Terminal)
    } else if is_browser_exe(path) {
        Some(TargetKind::Browser)
    } else if is_chat_exe(path) {
        Some(TargetKind::Chat)
    } else if is_wechat_renderer_exe(path) {
        Some(TargetKind::WeChatBrowser)
    } else {
        None
    }
}

fn foreground_target() -> Option<(HWND, u32, TargetKind)> {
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
    let kind = target_kind(&path)?;
    if kind == TargetKind::WeChatBrowser {
        // Reject renderers hosted by unrelated applications.
        wechat_renderer_main(window, pid)?;
    }
    Some((window, pid, kind))
}

fn fresh_copy(previous: Option<(HWND, u32)>, window: HWND, seq: u32) -> bool {
    previous.is_some_and(|(w, n)| w == window && n != 0 && seq != 0 && seq != n)
}

/// Whether two clipboard tickets describe the same manual copy. The sequence
/// number only identifies the copy together with its owner and process.
fn same_copy(first: &CopyTicket, second: &CopyTicket) -> bool {
    first.owner == second.owner && first.pid == second.pid && first.seq == second.seq
}

fn copy_expired(since: std::time::Instant, now: std::time::Instant) -> bool {
    now.duration_since(since) >= WECHAT_COPY_TTL
}

/// The clipboard must still belong to the same process, still hold Unicode
/// text, still carry the same sequence number, and the same window must still
/// be foreground. Nothing is read here.
fn copy_owner_ok(window: HWND, owner: HWND, pid: u32, seq: u32) -> bool {
    if owner.is_invalid() || pid == 0 || seq == 0 {
        return false;
    }
    unsafe {
        let mut actual = 0u32;
        GetWindowThreadProcessId(owner, Some(&mut actual));
        GetForegroundWindow() == window
            && actual == pid
            && GetClipboardOwner().is_ok_and(|current| current == owner)
            && GetClipboardSequenceNumber() == seq
            && IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok()
    }
}

/// Click-time focus requirements for manually copied WeChat text. Keyboard
/// focus must stay in the chat app, report non-password explicitly (unknown
/// sensitivity fails closed), and be visible. Focus may sit in the chat input
/// only when the copied point is outside that input. TextPattern is not
/// required because the copied message itself may be self-drawn.
fn copied_focus_allowed(
    facts: FocusFacts,
    offscreen: bool,
    anchor: &RECT,
    edit: Option<&RECT>,
) -> bool {
    if !facts.same_process || facts.is_password != Some(false) || offscreen {
        return false;
    }
    facts.control_type != UIA_EditControlTypeId.0
        || edit.is_some_and(|edit| !rect_intersects(edit, anchor))
}

fn wechat_focus_safe(uia: &IUIAutomation, main_path: &str, pid: u32, anchor: &RECT) -> bool {
    let Ok(focused) = (unsafe { uia.GetFocusedElement() }) else {
        return false;
    };
    let focused_pid = unsafe { focused.CurrentProcessId() }.ok().unwrap_or(0) as u32;
    let Ok(control_type) = (unsafe { focused.CurrentControlType() }) else {
        return false;
    };
    let Ok(offscreen) = (unsafe { focused.CurrentIsOffscreen() }) else {
        return false;
    };
    let facts = FocusFacts {
        same_process: chat_provider_ok(main_path, pid, focused_pid),
        control_type: control_type.0,
        is_password: unsafe { focused.CurrentIsPassword() }
            .ok()
            .map(|value| value.as_bool()),
    };
    let edit = if facts.control_type == UIA_EditControlTypeId.0 {
        unsafe { focused.CurrentBoundingRectangle() }.ok()
    } else {
        None
    };
    copied_focus_allowed(facts, offscreen.as_bool(), anchor, edit.as_ref())
}

/// Re-verifies the foreground WeChat main window, its process, the clipboard
/// owner and sequence number, the copy's age, and a safe focus before the
/// copied text may be read.
fn wechat_copy_still_selected(
    uia: &IUIAutomation,
    selection: &BrowserSelection,
    ticket: &CopyTicket,
) -> bool {
    !copy_expired(ticket.since, std::time::Instant::now())
        && wechat_context_current(uia, selection, ticket)
}

// The offer expires after eight seconds, not the user's accepted translation.
// No clipboard text is read while waiting for or displaying a result.
fn result_current(uia: &IUIAutomation, selection: &BrowserSelection) -> bool {
    match &selection.source {
        SelectionSource::WeChatCopy(ticket) => wechat_context_current(uia, selection, ticket),
        _ => still_selected(uia, selection),
    }
}

fn wechat_context_current(
    uia: &IUIAutomation,
    selection: &BrowserSelection,
    ticket: &CopyTicket,
) -> bool {
    if unsafe { GetForegroundWindow() } != selection.window {
        return false;
    }
    let Some((window, pid, kind)) = foreground_target() else {
        return false;
    };
    if window != selection.window || kind != TargetKind::Chat || pid != ticket.pid {
        return false;
    }
    let Some(main_path) = process_image(pid) else {
        return false;
    };
    is_wechat_main_exe(&main_path)
        && copy_owner_ok(window, ticket.owner, pid, ticket.seq)
        && wechat_focus_safe(uia, &main_path, pid, &selection.anchor)
}

/// Reads the clicked manual copy, bounded by the protocol text limit. The
/// clipboard is opened only here, and every identity check is repeated while
/// it is held so a replaced copy can never be sent to the model.
fn read_wechat_copy(
    uia: &IUIAutomation,
    selection: &BrowserSelection,
    ticket: &CopyTicket,
) -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::{DataExchange::GetClipboardData, Memory::GlobalSize};
    if !wechat_copy_still_selected(uia, selection, ticket) {
        return None;
    }
    unsafe {
        OpenClipboard(None).ok()?;
        let result = (|| {
            // Never call into another application's UIA while holding the clipboard.
            if !copy_owner_ok(selection.window, ticket.owner, ticket.pid, ticket.seq) {
                return None;
            }
            let handle = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
            let len = GlobalSize(handle) / 2;
            if len == 0 {
                return None;
            }
            let data = GlobalLock(handle).cast::<u16>();
            if data.is_null() {
                return None;
            }
            // Never materialise more than the limit plus a possible terminator.
            let text = decode_copy(std::slice::from_raw_parts(
                data,
                len.min(MAX_UIA_TEXT as usize),
            ));
            let _ = GlobalUnlock(handle);
            text
        })();
        let _ = CloseClipboard();
        result
    }
}

fn terminal_copy_current(window: HWND, pid: u32, seq: u32) -> bool {
    use windows::Win32::System::DataExchange::*;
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
    let (current, pid, kind) = foreground_target()?;
    if kind != TargetKind::Terminal || window != current { return None; }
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

/// The page document inside a WeChat renderer window. The window's UIA root and
/// the document provider must both belong to WeChat's renderer image, the
/// document must be a non-password page, and keyboard focus must stay in that
/// same renderer outside editable controls.
fn selection_element_wechat(
    uia: &IUIAutomation,
    window: HWND,
    pid: u32,
) -> Option<IUIAutomationElement> {
    let renderer = process_image(pid)?;
    if !is_wechat_renderer_exe(&renderer) {
        return None;
    }
    let root = unsafe { uia.ElementFromHandle(window) }.ok()?;
    if unsafe { root.CurrentProcessId() }.ok()? != pid as i32 {
        return None;
    }
    let document = find_document_where(uia, &root, |element| {
        unsafe { element.CurrentProcessId() }
            .ok()
            .and_then(|pid| process_image(pid as u32))
            .is_some_and(|path| path.eq_ignore_ascii_case(&renderer))
    })?;
    if !document_allowed(document_facts(&document)?) {
        return None;
    }
    focus_allowed(focused_facts_wechat(uia, &renderer)?).then_some(document)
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
    find_document_where(uia, root, |element| {
        unsafe { element.CurrentProcessId() }.ok() == Some(pid as i32)
    })
}

/// The nearest descendant Document accepted by `owned`. The predicate receives
/// every candidate before its text or selection is touched.
fn find_document_where(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
    owned: impl Fn(&IUIAutomationElement) -> bool,
) -> Option<IUIAutomationElement> {
    if unsafe { root.CurrentControlType() }.ok() == Some(UIA_DocumentControlTypeId) {
        return owned(root).then(|| root.clone());
    }
    let condition = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_DocumentControlTypeId.0),
        )
    }
    .ok()?;
    let document = unsafe { root.FindFirst(TreeScope_Descendants, &condition) }.ok()?;
    owned(&document).then_some(document)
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

/// Focus facts for a WeChat renderer window: the provider must belong to the
/// renderer image (Chromium splits accessibility across same-image helpers).
fn focused_facts_wechat(uia: &IUIAutomation, renderer: &str) -> Option<FocusFacts> {
    let focused = unsafe { uia.GetFocusedElement() }.ok()?;
    let pid = unsafe { focused.CurrentProcessId() }.ok()? as u32;
    Some(FocusFacts {
        same_process: pid != 0
            && process_image(pid)
                .is_some_and(|path| path.eq_ignore_ascii_case(renderer)),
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

/// The TextPattern a chat element actually implements.
fn text_pattern(element: &IUIAutomationElement) -> Option<IUIAutomationTextPattern> {
    unsafe { element.GetCurrentPattern(UIA_TextPatternId) }
        .ok()?
        .cast()
        .ok()
}

/// The element's single, non-empty text selection, still without reading text.
fn selected_range(element: &IUIAutomationElement) -> Option<IUIAutomationTextRange> {
    let pattern = text_pattern(element)?;
    let ranges = unsafe { pattern.GetSelection() }.ok()?;
    if unsafe { ranges.Length() }.ok()? != 1 {
        return None;
    }
    let range = unsafe { ranges.GetElement(0) }.ok()?;
    let order = unsafe {
        range.CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            &range,
            TextPatternRangeEndpoint_End,
        )
    }
    .ok()?;
    (order < 0).then_some(range)
}

/// Walks from the mouse-hit element up to the window root and only then picks
/// the nearest candidate with a TextPattern selection. The whole ancestor chain
/// is inspected first, so a Text node inside an edit or rich-text control can
/// never be mistaken for message text merely because the hit itself looks safe.
/// The selection must also be painted over the hit element: a page-wide
/// provider may otherwise return a selection made in the chat input while the
/// pointer rests on a message.
fn chat_selection(
    uia: &IUIAutomation,
    hit: &IUIAutomationElement,
    root: &IUIAutomationElement,
    hit_rect: &RECT,
) -> Option<(IUIAutomationElement, IUIAutomationTextRange, RECT)> {
    let walker = unsafe { uia.ControlViewWalker() }.ok()?;
    let mut chain = Vec::new();
    let mut current = hit.clone();
    let mut reached_root = false;
    // Deep DOM ancestry is normal in Electron chats, so allow a generous walk.
    for _ in 0..64 {
        let control_type = unsafe { current.CurrentControlType() }.ok()?.0;
        let is_password = unsafe { current.CurrentIsPassword() }
            .ok()
            .map(|value| value.as_bool());
        if control_type == UIA_EditControlTypeId.0 || is_password == Some(true) {
            return None;
        }
        reached_root = same_document(uia, &current, root);
        chain.push((current.clone(), control_type, is_password));
        if reached_root {
            break;
        }
        let Ok(parent) = (unsafe { walker.GetParentElement(&current) }) else {
            return None;
        };
        if parent.as_raw().is_null() {
            return None;
        }
        current = parent;
    }
    if !reached_root {
        return None;
    }
    chain.into_iter().find_map(|(element, control_type, is_password)| {
        let facts = ChatFacts {
            same_app: true,
            control_type,
            is_password,
        };
        if !chat_source_allowed(facts) {
            return None;
        }
        let range = selected_range(&element)?;
        let anchor = unsafe { range_anchor(&range, hit_rect) }?;
        Some((element, range, anchor))
    })
}

/// A small square around the cursor. A selection made in the chat input cannot
/// be attributed to a message merely because both live in the same window: part
/// of the message's selection must be painted on or next to this square.
fn point_rect(point: POINT) -> RECT {
    RECT {
        left: point.x - RAW_POINT_RADIUS,
        top: point.y - RAW_POINT_RADIUS,
        right: point.x + RAW_POINT_RADIUS + 1,
        bottom: point.y + RAW_POINT_RADIUS + 1,
    }
}

/// Whether a half-open element rectangle really contains the cursor. Empty or
/// inverted rectangles never contain it.
fn rect_covers_point(rect: &RECT, point: POINT) -> bool {
    rect.left < rect.right
        && rect.top < rect.bottom
        && point.x >= rect.left
        && point.x < rect.right
        && point.y >= rect.top
        && point.y < rect.bottom
}

/// Safety gate for entering one RawView node. Edit controls, password fields
/// and anything not visibly on screen are never entered, so their descendants
/// are never considered either.
fn raw_walk_allowed(control_type: i32, is_password: Option<bool>, offscreen: bool) -> bool {
    !offscreen
        && is_password != Some(true)
        && control_type != UIA_EditControlTypeId.0
}

/// A RawView node may donate text only if it is a known message control, visible
/// and still neither editable nor password-protected. The root Window itself is
/// never a candidate because its control type is not in the message allowlist.
fn raw_candidate_allowed(facts: ChatFacts, offscreen: bool) -> bool {
    !offscreen && chat_source_allowed(facts)
}

/// The bounded depth-first RawView fallback for WeChat's self-drawn window.
/// Every visited node must belong to a provider accepted for this WeChat window,
/// and no candidate is touched until it is visible, covers the cursor, is not an
/// edit or password field, and paints a selection over the cursor. No text is
/// read here.
fn raw_chat_selection(
    uia: &IUIAutomation,
    raw_root: &IUIAutomationElement,
    main_path: &str,
    main_pid: u32,
    point: POINT,
) -> Option<(IUIAutomationElement, IUIAutomationTextRange, RECT)> {
    let walker = unsafe { uia.RawViewWalker() }.ok()?;
    let near = point_rect(point);
    let mut providers: HashMap<u32, bool> = HashMap::new();
    let mut stack: Vec<(IUIAutomationElement, usize)> =
        raw_children(&walker, raw_root, RAW_MAX_NODES)
            .into_iter()
            .rev()
            .map(|child| (child, 1))
            .collect();
    let mut visited = 0usize;
    while let Some((element, depth)) = stack.pop() {
        if visited >= RAW_MAX_NODES {
            break;
        }
        visited += 1;
        let Ok(pid) = (unsafe { element.CurrentProcessId() }) else {
            continue;
        };
        let pid = pid as u32;
        if pid == 0 {
            continue;
        }
        let provider_ok = *providers
            .entry(pid)
            .or_insert_with(|| chat_provider_ok(main_path, main_pid, pid));
        if !provider_ok {
            continue;
        }
        let Ok(control_type) = (unsafe { element.CurrentControlType() }) else {
            continue;
        };
        let Ok(password) = (unsafe { element.CurrentIsPassword() }) else {
            continue;
        };
        let Ok(offscreen) = (unsafe { element.CurrentIsOffscreen() }) else {
            continue;
        };
        let control_type = control_type.0;
        let password = Some(password.as_bool());
        let offscreen = offscreen.as_bool();
        if !raw_walk_allowed(control_type, password, offscreen) {
            continue;
        }
        let rect = unsafe { element.CurrentBoundingRectangle() }.ok();
        let at_point = rect
            .as_ref()
            .is_some_and(|rect| rect_covers_point(rect, point));
        let facts = ChatFacts {
            same_app: true,
            control_type,
            is_password: password,
        };
        if at_point && raw_candidate_allowed(facts, offscreen) {
            if let Some(range) = selected_range(&element) {
                if let Some(anchor) = unsafe { range_anchor(&range, &near) } {
                    return Some((element, range, anchor));
                }
            }
        }
        if depth < RAW_MAX_DEPTH && raw_descend_allowed(rect.as_ref(), point) {
            let remaining = RAW_MAX_NODES.saturating_sub(visited + stack.len());
            if remaining == 0 {
                break;
            }
            let mut children = raw_children(&walker, &element, remaining);
            children.reverse();
            stack.extend(children.into_iter().map(|child| (child, depth + 1)));
        }
    }
    None
}

/// Descend only through elements painted at the cursor. A rectangle that was
/// queried but is empty or misses the cursor proves nothing below it can be
/// there; an unavailable rectangle is still walked, because the eventual
/// candidate must itself prove coverage before any selection is inspected.
fn raw_descend_allowed(rect: Option<&RECT>, point: POINT) -> bool {
    match rect {
        Some(rect) if rect.left < rect.right && rect.top < rect.bottom => {
            rect_covers_point(rect, point)
        }
        _ => true,
    }
}

/// Reads at most `limit` RawView children, so one node with a huge sibling list
/// cannot exceed the global node budget.
fn raw_children(
    walker: &IUIAutomationTreeWalker,
    parent: &IUIAutomationElement,
    limit: usize,
) -> Vec<IUIAutomationElement> {
    let mut children = Vec::new();
    let Ok(mut child) = (unsafe { walker.GetFirstChildElement(parent) }) else {
        return children;
    };
    while !child.as_raw().is_null() && children.len() < limit {
        children.push(child.clone());
        let Ok(next) = (unsafe { walker.GetNextSiblingElement(&child) }) else {
            break;
        };
        child = next;
    }
    children
}

/// Keyboard focus usually stays in the chat input after selecting a message.
/// That is accepted only when the focused control is not a password field and
/// the selected rectangle lies outside a focused edit box, so a selection made
/// inside an edit or rich-text control is never treated as message text.
fn chat_focus_allows(uia: &IUIAutomation, main_path: &str, pid: u32, anchor: &RECT) -> bool {
    let Ok(focused) = (unsafe { uia.GetFocusedElement() }) else {
        return false;
    };
    let focused_pid = unsafe { focused.CurrentProcessId() }
        .ok()
        .unwrap_or(0) as u32;
    if !chat_provider_ok(main_path, pid, focused_pid) {
        // Focus is not in the chat app; the mouse anchor still gates the path.
        return true;
    }
    if unsafe { focused.CurrentIsPassword() }.is_ok_and(|value| value.as_bool()) {
        return false;
    }
    if unsafe { focused.CurrentControlType() }.ok() != Some(UIA_EditControlTypeId) {
        return true;
    }
    let Ok(edit) = (unsafe { focused.CurrentBoundingRectangle() }) else {
        return false;
    };
    !rect_intersects(&edit, anchor)
}

/// Whether the stored element is still inside the window's control view.
fn descends_from(
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
    root: &IUIAutomationElement,
) -> bool {
    let Ok(walker) = (unsafe { uia.ControlViewWalker() }) else {
        return false;
    };
    let mut current = element.clone();
    for _ in 0..64 {
        if same_document(uia, &current, root) {
            return true;
        }
        let Ok(parent) = (unsafe { walker.GetParentElement(&current) }) else {
            return false;
        };
        if parent.as_raw().is_null() {
            return false;
        }
        current = parent;
    }
    false
}

/// Confirms the still-foreground chat window, the same selection provider, the
/// same range endpoints, and that focus has not moved into the selection.
fn chat_still_selected(
    uia: &IUIAutomation,
    selection: &BrowserSelection,
    element: &IUIAutomationElement,
    range: &IUIAutomationTextRange,
    pid: u32,
) -> bool {
    let Some(main_path) = process_image(pid) else {
        return false;
    };
    let Ok(element_pid) = (unsafe { element.CurrentProcessId() }) else {
        return false;
    };
    if !chat_provider_ok(&main_path, pid, element_pid as u32) {
        return false;
    }
    if unsafe { element.CurrentIsOffscreen() }.is_ok_and(|value| value.as_bool()) {
        return false;
    }
    if unsafe { element.CurrentIsPassword() }.is_ok_and(|value| value.as_bool()) {
        return false;
    }
    if !chat_focus_allows(uia, &main_path, pid, &selection.anchor) {
        return false;
    }
    let Ok(root) = (unsafe { uia.ElementFromHandle(selection.window) }) else {
        return false;
    };
    if !descends_from(uia, element, &root) {
        return false;
    }
    let Some(current) = selected_range(element) else {
        return false;
    };
    let (Ok(start), Ok(end)) = (
        unsafe {
            current.CompareEndpoints(
                TextPatternRangeEndpoint_Start,
                range,
                TextPatternRangeEndpoint_Start,
            )
        },
        unsafe {
            current.CompareEndpoints(
                TextPatternRangeEndpoint_End,
                range,
                TextPatternRangeEndpoint_End,
            )
        },
    ) else {
        return false;
    };
    selection_matches(true, true, start, end, true)
}

/// Re-runs the same bounded, safety-checked RawView search at the original
/// cursor point, then requires the identical element and both selection
/// endpoints. This is the click-time re-verification for WeChat's main window;
/// it never falls back to the Window itself or to an unchecked provider.
fn raw_chat_still_selected(
    uia: &IUIAutomation,
    selection: &BrowserSelection,
    element: &IUIAutomationElement,
    range: &IUIAutomationTextRange,
    pid: u32,
    point: POINT,
) -> bool {
    let Some(main_path) = process_image(pid) else {
        return false;
    };
    if !is_wechat_main_exe(&main_path) {
        return false;
    }
    if unsafe { element.CurrentIsOffscreen() }.is_ok_and(|value| value.as_bool()) {
        return false;
    }
    if unsafe { element.CurrentIsPassword() }.is_ok_and(|value| value.as_bool()) {
        return false;
    }
    if !chat_focus_allows(uia, &main_path, pid, &selection.anchor) {
        return false;
    }
    let Ok(root) = (unsafe { uia.ElementFromHandle(selection.window) }) else {
        return false;
    };
    let Some((found, current, _)) = raw_chat_selection(uia, &root, &main_path, pid, point) else {
        return false;
    };
    if !same_document(uia, &found, element) {
        return false;
    }
    let (Ok(start), Ok(end)) = (
        unsafe {
            current.CompareEndpoints(
                TextPatternRangeEndpoint_Start,
                range,
                TextPatternRangeEndpoint_Start,
            )
        },
        unsafe {
            current.CompareEndpoints(
                TextPatternRangeEndpoint_End,
                range,
                TextPatternRangeEndpoint_End,
            )
        },
    ) else {
        return false;
    };
    selection_matches(true, true, start, end, true)
}

/// True while the clicked selection is still the same page selection.
fn still_selected(uia: &IUIAutomation, selection: &BrowserSelection) -> bool {
    if unsafe { GetForegroundWindow() } != selection.window {
        return false;
    }
    let Some((window, pid, kind)) = foreground_target() else {
        return false;
    };
    if window != selection.window {
        return false;
    }
    if selection.kind == TargetKind::Chat {
        if kind != TargetKind::Chat {
            return false;
        }
        if let SelectionSource::WeChatCopy(ticket) = &selection.source {
            return wechat_copy_still_selected(uia, selection, ticket);
        }
        let SelectionSource::Range(element, range) = &selection.source else {
            return false;
        };
        return match selection.raw {
            Some(point) => raw_chat_still_selected(uia, selection, element, range, pid, point),
            None => chat_still_selected(uia, selection, element, range, pid),
        };
    }
    if selection.kind == TargetKind::WeChatBrowser {
        let SelectionSource::Range(element, range) = &selection.source else {
            return false;
        };
        if kind != TargetKind::WeChatBrowser {
            return false;
        }
        // Both the root owner and the selected document must still match.
        let Some(owner) = wechat_renderer_main(window, pid) else {
            return false;
        };
        if selection.owner != Some(owner) {
            return false;
        }
        let Some(document) = selection_element_wechat(uia, window, pid) else {
            return false;
        };
        return same_document(uia, &document, element)
            && range_still_selected(&document, range, false);
    }
    let (original, selected) = match &selection.source {
        SelectionSource::Copied(seq, _) => {
            return kind == TargetKind::Terminal
                && terminal_copy_current(window, pid, *seq)
                && selection_element(uia, window, pid, true).is_some()
        }
        SelectionSource::WeChatCopy(_) => return false,
        SelectionSource::Range(element, range) => (element, range),
    };
    let terminal = kind == TargetKind::Terminal;
    let Some(document) = selection_element(uia, window, pid, terminal) else { return false; };
    same_document(uia, &document, original)
        && range_still_selected(&document, selected, terminal)
}

/// Re-reads the document's selection and requires both range endpoints to be
/// unchanged. No text is read here.
fn range_still_selected(
    document: &IUIAutomationElement,
    selected: &IUIAutomationTextRange,
    terminal: bool,
) -> bool {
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
    selection_matches(true, true, start, end, true)
}

/// Runs `read` over the range's (x, y, width, height) quadruples. The caller
/// has an STA and the returned array is released immediately.
unsafe fn with_rect_values<T>(
    range: &IUIAutomationTextRange,
    read: impl FnOnce(&[f64]) -> Option<T>,
) -> Option<T> {
    let array = unsafe { range.GetBoundingRectangles() }.ok()?;
    if array.is_null() {
        return None;
    }
    let mut data: *mut c_void = std::ptr::null_mut();
    if unsafe { SafeArrayAccessData(array, &mut data) }.is_err() {
        let _ = unsafe { SafeArrayDestroy(array) };
        return None;
    }
    let result = (|| {
        let lower = unsafe { SafeArrayGetLBound(array, 1) }.ok()?;
        let upper = unsafe { SafeArrayGetUBound(array, 1) }.ok()?;
        let count = upper.checked_sub(lower)?.checked_add(1)?;
        if count < 4 || data.is_null() {
            return None;
        }
        let values = unsafe { std::slice::from_raw_parts(data as *const f64, count as usize) };
        read(values)
    })();
    let _ = unsafe { SafeArrayUnaccessData(array) };
    let _ = unsafe { SafeArrayDestroy(array) };
    result
}

/// The bounding rectangle of the first visible piece of `range`.
unsafe fn range_rect(range: &IUIAutomationTextRange) -> Option<RECT> {
    unsafe { with_rect_values(range, first_rect) }
}

/// The first painted piece of `range` that overlaps `near`, used to anchor a
/// chat selection at the mouse and to prove it is painted over the hit element.
unsafe fn range_anchor(range: &IUIAutomationTextRange, near: &RECT) -> Option<RECT> {
    unsafe {
        with_rect_values(range, |values| {
            values.chunks_exact(4).find_map(|quad| {
                let rect = first_rect(quad)?;
                rect_intersects(&rect, near).then_some(rect)
            })
        })
    }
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
        assert_eq!(key, 0x71);
        assert_eq!(mods, MOD_CONTROL | MOD_SHIFT);
        assert!(screenshot_tip(true, setting).contains("Ctrl+Shift+F2"));
        assert!(screenshot_tip(false, setting).contains("不可用"));
        assert!(screenshot_tip(false, setting).contains("右键选择统一截图"));
        assert_eq!(
            hotkey_name(settings::HOTKEY_CTRL | 0x7b),
            "Ctrl+F12",
            "function keys are named, not shown as a control character"
        );
        assert_eq!(
            hotkey_name(settings::HOTKEY_CTRL | settings::HOTKEY_SHIFT | b'J' as u32),
            "Ctrl+Shift+J"
        );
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
    fn manual_wechat_copies_need_the_same_owner_process_and_sequence() {
        let ticket = CopyTicket {
            owner: HWND(7 as _),
            pid: 42,
            seq: 9,
            since: std::time::Instant::now(),
        };
        assert!(same_copy(&ticket, &ticket.clone()));
        assert!(!same_copy(
            &ticket,
            &CopyTicket {
                owner: HWND(8 as _),
                ..ticket.clone()
            }
        ));
        assert!(!same_copy(
            &ticket,
            &CopyTicket {
                pid: 43,
                ..ticket.clone()
            }
        ));
        assert!(!same_copy(
            &ticket,
            &CopyTicket {
                seq: 10,
                ..ticket.clone()
            }
        ));
        // A copy expires on its own even while the same content stays put.
        let now = std::time::Instant::now();
        assert!(!copy_expired(now, now));
        assert!(!copy_expired(
            now,
            now + WECHAT_COPY_TTL - Duration::from_millis(1)
        ));
        assert!(copy_expired(now, now + WECHAT_COPY_TTL));
        assert!(WECHAT_COPY_TTL >= Duration::from_secs(5));
        assert!(WECHAT_COPY_TTL <= Duration::from_secs(30));
    }

    #[test]
    fn copied_wechat_focus_requires_explicit_non_password_and_safe_visibility() {
        let anchor = RECT {
            left: 200,
            top: 200,
            right: 201,
            bottom: 201,
        };
        let input = RECT {
            left: 0,
            top: 300,
            right: 900,
            bottom: 360,
        };
        let inside_input = RECT {
            left: 200,
            top: 320,
            right: 201,
            bottom: 321,
        };
        let base = FocusFacts {
            same_process: true,
            control_type: UIA_PaneControlTypeId.0,
            is_password: Some(false),
        };
        assert!(copied_focus_allowed(base, false, &anchor, None));
        // Unknown and true sensitivity both fail closed.
        assert!(!copied_focus_allowed(
            FocusFacts {
                is_password: None,
                ..base
            },
            false,
            &anchor,
            None
        ));
        assert!(!copied_focus_allowed(
            FocusFacts {
                is_password: Some(true),
                ..base
            },
            false,
            &anchor,
            None
        ));
        assert!(!copied_focus_allowed(
            FocusFacts {
                same_process: false,
                ..base
            },
            false,
            &anchor,
            None
        ));
        assert!(!copied_focus_allowed(base, true, &anchor, None));
        let edit = FocusFacts {
            control_type: UIA_EditControlTypeId.0,
            ..base
        };
        // Edit focus is the chat input only when the copy point is outside it.
        assert!(copied_focus_allowed(edit, false, &anchor, Some(&input)));
        assert!(!copied_focus_allowed(
            edit,
            false,
            &inside_input,
            Some(&input)
        ));
        assert!(!copied_focus_allowed(edit, false, &anchor, None));
    }

    #[test]
    fn only_known_chat_images_are_watched() {
        assert!(is_chat_exe(
            r"C:\Program Files\Tencent\WeChat\WeChat.exe"
        ));
        assert!(is_chat_exe(
            r"C:\Program Files\Tencent\Weixin\Weixin.exe"
        ));
        assert!(is_chat_exe(r"C:\Program Files\Feishu\Feishu.exe"));
        assert!(is_chat_exe("/opt/lark/LARK.EXE"));
        assert!(!is_chat_exe("notfeishu.exe"));
        assert!(!is_chat_exe("wechat.exe.bak"));
        assert!(!is_chat_exe(r"C:\Windows\System32\notepad.exe"));
        assert!(!is_chat_exe(""));
        assert!(!is_browser_exe("weixin.exe"));
        assert!(!is_chat_exe("chrome.exe"));
    }

    #[test]
    fn wechat_renderers_are_neither_general_browsers_nor_chat_apps() {
        let renderer = r"C:\Program Files\Tencent\Weixin\4.0.1\WeixinAppEx.exe";
        assert!(is_wechat_renderer_exe(renderer));
        assert!(is_wechat_renderer_exe(
            r"C:\Program Files\Tencent\WeChat\WeChatAppEx.exe"
        ));
        assert!(is_wechat_main_exe(
            r"C:\Program Files\Tencent\Weixin\Weixin.exe"
        ));
        assert!(!is_wechat_main_exe(renderer));
        assert!(!is_wechat_renderer_exe("Weixin.exe"));
        assert!(!is_wechat_renderer_exe("wechatappex.exe.bak"));
        assert!(!is_browser_exe(renderer));
        assert!(!is_chat_exe(renderer));
        assert_eq!(target_kind(renderer), Some(TargetKind::WeChatBrowser));
        assert_eq!(
            target_kind(r"C:\Program Files\Tencent\WeChat\WeChatAppEx.exe"),
            Some(TargetKind::WeChatBrowser)
        );
        assert_eq!(
            target_kind(r"C:\Program Files\Tencent\Weixin\Weixin.exe"),
            Some(TargetKind::Chat)
        );
        assert_eq!(
            target_kind(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some(TargetKind::Browser)
        );
        assert_eq!(
            target_kind(r"C:\Program Files\Feishu\Feishu.exe"),
            Some(TargetKind::Chat)
        );
        assert_eq!(target_kind(r"C:\Windows\System32\notepad.exe"), None);
    }

    #[test]
    fn wechat_renderer_providers_require_a_wechat_main_window() {
        let main = r"C:\Program Files\Tencent\Weixin\Weixin.exe";
        let renderer = r"C:\Program Files\Tencent\Weixin\4.0.1\WeixinAppEx.exe";
        assert!(wechat_provider_allowed(main, renderer));
        assert!(wechat_provider_allowed(
            r"C:\Program Files\Tencent\WeChat\WeChat.exe",
            r"C:\Program Files\Tencent\WeChat\WeChatAppEx.exe"
        ));
        // An identical image is still accepted for WeChat's own helper.
        assert!(wechat_provider_allowed(
            main,
            r"c:\program files\tencent\weixin\weixin.exe"
        ));
        // A WeChat renderer image alone never authorises a provider.
        assert!(!wechat_provider_allowed(
            r"C:\Program Files\Tencent\Feishu\Feishu.exe",
            renderer
        ));
        assert!(!wechat_provider_allowed(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            renderer
        ));
        assert!(!wechat_provider_allowed(main, ""));
        assert!(!wechat_provider_allowed(
            main,
            r"C:\Program Files\Tencent\Weixin\Weixin.exe.bak"
        ));
        assert!(!wechat_provider_allowed(
            main,
            r"C:\Program Files\Tencent\WeChat\WeChat.exe"
        ));
        assert!(!wechat_provider_allowed("", renderer));
    }

    fn chat(control_type: i32, password: Option<bool>) -> ChatFacts {
        ChatFacts {
            same_app: true,
            control_type,
            is_password: password,
        }
    }

    #[test]
    fn chat_message_providers_fail_closed_on_editable_or_password_controls() {
        assert!(chat_source_allowed(chat(
            UIA_DocumentControlTypeId.0,
            Some(false)
        )));
        assert!(chat_source_allowed(chat(UIA_TextControlTypeId.0, None)));
        assert!(chat_source_allowed(chat(UIA_PaneControlTypeId.0, None)));
        assert!(chat_source_allowed(chat(UIA_GroupControlTypeId.0, Some(false))));
        assert!(chat_source_allowed(chat(
            UIA_CustomControlTypeId.0,
            Some(false)
        )));
        assert!(!chat_source_allowed(chat(UIA_TextControlTypeId.0, Some(true))));
        assert!(!chat_source_allowed(chat(
            UIA_EditControlTypeId.0,
            Some(false)
        )));
        assert!(!chat_source_allowed(chat(
            UIA_DocumentControlTypeId.0 + 1,
            None
        )));
        let mut helper = chat(UIA_TextControlTypeId.0, None);
        helper.same_app = false;
        assert!(!chat_source_allowed(helper));
    }

    #[test]
    fn a_selection_inside_the_focused_edit_box_is_not_message_text() {
        let edit = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        assert!(rect_intersects(
            &edit,
            &RECT {
                left: 10,
                top: 10,
                right: 20,
                bottom: 20
            }
        ));
        assert!(!rect_intersects(
            &edit,
            &RECT {
                left: 0,
                top: 200,
                right: 100,
                bottom: 220
            }
        ));
        // Touching edges and empty rectangles never count as overlap.
        assert!(!rect_intersects(
            &edit,
            &RECT {
                left: 100,
                top: 100,
                right: 200,
                bottom: 200
            }
        ));
        assert!(!rect_intersects(&edit, &RECT::default()));
    }

    #[test]
    fn raw_view_fallback_is_bounded_in_depth_nodes_and_frequency() {
        assert!(RAW_MAX_DEPTH <= 8);
        assert!(RAW_MAX_NODES <= 256);
        assert!(RAW_RETRY >= Duration::from_millis(500));
        assert!(RAW_POINT_RADIUS >= 1 && RAW_POINT_RADIUS <= 4);
    }

    #[test]
    fn raw_walk_never_enters_edits_passwords_or_offscreen_nodes() {
        assert!(raw_walk_allowed(UIA_WindowControlTypeId.0, None, false));
        assert!(raw_walk_allowed(UIA_PaneControlTypeId.0, Some(false), false));
        assert!(raw_walk_allowed(UIA_TextControlTypeId.0, None, false));
        assert!(!raw_walk_allowed(UIA_EditControlTypeId.0, Some(false), false));
        assert!(!raw_walk_allowed(UIA_EditControlTypeId.0, None, false));
        assert!(!raw_walk_allowed(UIA_TextControlTypeId.0, Some(true), false));
        assert!(!raw_walk_allowed(UIA_TextControlTypeId.0, None, true));
        assert!(!raw_walk_allowed(UIA_WindowControlTypeId.0, Some(true), false));
    }

    #[test]
    fn raw_candidates_are_visible_known_message_controls_only() {
        assert!(raw_candidate_allowed(chat(UIA_TextControlTypeId.0, None), false));
        assert!(raw_candidate_allowed(chat(UIA_PaneControlTypeId.0, None), false));
        assert!(raw_candidate_allowed(
            chat(UIA_DocumentControlTypeId.0, Some(false)),
            false
        ));
        // The Window itself and unknown roles never donate text.
        assert!(!raw_candidate_allowed(
            chat(UIA_WindowControlTypeId.0, Some(false)),
            false
        ));
        assert!(!raw_candidate_allowed(
            chat(UIA_TextControlTypeId.0 + 1, None),
            false
        ));
        // Editable, password-protected, offscreen and foreign nodes all fail.
        assert!(!raw_candidate_allowed(
            chat(UIA_EditControlTypeId.0, Some(false)),
            false
        ));
        assert!(!raw_candidate_allowed(
            chat(UIA_TextControlTypeId.0, Some(true)),
            false
        ));
        assert!(!raw_candidate_allowed(chat(UIA_TextControlTypeId.0, None), true));
        let mut foreign = chat(UIA_TextControlTypeId.0, None);
        foreign.same_app = false;
        assert!(!raw_candidate_allowed(foreign, false));
    }

    #[test]
    fn a_raw_candidate_must_cover_the_cursor_and_select_text_next_to_it() {
        let point = POINT { x: 120, y: 80 };
        let near = point_rect(point);
        let message = RECT {
            left: 100,
            top: 60,
            right: 400,
            bottom: 100,
        };
        assert!(rect_covers_point(&message, point));
        assert!(!rect_covers_point(
            &RECT {
                left: 0,
                top: 0,
                right: 120,
                bottom: 80
            },
            point
        ));
        assert!(!rect_covers_point(&RECT::default(), point));
        // The selection must be painted at the cursor, not somewhere else.
        assert!(rect_intersects(
            &near,
            &RECT {
                left: 100,
                top: 70,
                right: 130,
                bottom: 90
            }
        ));
        assert!(!rect_intersects(
            &near,
            &RECT {
                left: 200,
                top: 70,
                right: 230,
                bottom: 90
            }
        ));
    }

    #[test]
    fn raw_descent_is_pruned_to_rectangles_that_cover_the_cursor() {
        let point = POINT { x: 120, y: 80 };
        let covering = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        let elsewhere = RECT {
            left: 300,
            top: 0,
            right: 400,
            bottom: 300,
        };
        assert!(raw_descend_allowed(Some(&covering), point));
        assert!(!raw_descend_allowed(Some(&elsewhere), point));
        // Unknown and empty rectangles are still walked; any candidate found
        // below them must prove coverage again before its selection is touched.
        assert!(raw_descend_allowed(None, point));
        assert!(raw_descend_allowed(Some(&RECT::default()), point));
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
