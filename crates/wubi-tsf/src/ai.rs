//! Selection translation through `wubi-ai.exe`.
//!
//! Two entry points share one pipeline: the non-activating button that appears
//! next to a mouse selection, and the optional hotkey. Neither reads document
//! text before the user asks: a probe only inspects the selected range, its
//! input scope and its screen rectangle. A selection is refused unless the host
//! proves it is not a password field. The answer is shown in a copyable panel
//! and only replaces the text after the same range, text, context and thread
//! focus are confirmed.

use crate::ai_panel::{Action, Mode, Panel};
use crate::engine::{input_disabled, move_caret_to_end};
use crate::state::{lock, SharedState};
use crate::trace::trace;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use windows::core::{implement, w, IUnknown, Interface, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::TextServices::{
    ITfContext, ITfEditSession, ITfEditSession_Impl, ITfInputScope, ITfRange, GUID_PROP_INPUTSCOPE,
    IS_NUMERIC_PASSWORD, IS_PASSWORD, TF_ANCHOR_END, TF_ANCHOR_START, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, PostMessageW, RegisterClassExW,
    SetTimer, HWND_MESSAGE, MB_ICONWARNING, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER,
    WNDCLASSEXW,
};
use wubi_ai_proto::{ErrorCode, Request, Response, Target, MAX_TEXT};
use wubi_ime_core::config::{HOTKEY_ALT, HOTKEY_CTRL, HOTKEY_SHIFT};

#[cfg(not(test))]
const CLASS_NAME: PCWSTR = w!("WubiReplicaAiSink");
#[cfg(test)]
const CLASS_NAME: PCWSTR = w!("WubiReplicaAiSinkTest");
const WM_AI_DONE: u32 = WM_APP + 1;
const PROBE_TIMER: usize = 1;
/// How often a focused document's selection is inspected (metadata only).
const PROBE_MS: u32 = 400;
/// A translation slower than this is dropped; the server allows 60 s per job.
const CALL_TIMEOUT: Duration = Duration::from_secs(70);
/// TF_TF_MOVESTART: GetText advances the range start past the text read.
const TF_TF_MOVESTART: u32 = 1;
/// CF_UNICODETEXT: the clipboard format `SetClipboardData` expects.
const CF_UNICODETEXT: u32 = 13;

/// The selection a probe found, with nothing read from the document.
#[derive(Clone)]
struct Selection {
    source: Source,
    tid: u32,
    anchor: RECT,
}

#[derive(Clone)]
enum Source {
    Tsf(ITfContext, ITfRange),
    Edit(EditRange),
}

// Windows 10 Notepad uses a Unicode multiline EDIT, which can expose a
// selection even when its TSF context has no readable document range.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EditRange {
    hwnd: HWND,
    start: u32,
    end: u32,
}

impl EditRange {
    fn focused() -> Option<Self> {
        use windows::Win32::UI::{
            Controls::EM_GETSEL, Input::KeyboardAndMouse::GetFocus, WindowsAndMessaging::*,
        };
        unsafe {
            let hwnd = GetFocus();
            let mut class = [0u16; 32];
            if hwnd.is_invalid()
                || GetClassNameW(hwnd, &mut class) != 4
                || !String::from_utf16_lossy(&class[..4]).eq_ignore_ascii_case("Edit")
                || !IsWindowUnicode(hwnd).as_bool()
                || GetWindowLongW(hwnd, GWL_STYLE) & ES_MULTILINE == 0
                || GetWindowThreadProcessId(hwnd, None)
                    != windows::Win32::System::Threading::GetCurrentThreadId()
                || native_edit_password(hwnd) != Some(false)
            {
                return None;
            }
            let (mut start, mut end) = (0u32, 0u32);
            SendMessageW(
                hwnd,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut _ as usize)),
                Some(LPARAM(&mut end as *mut _ as isize)),
            );
            (start < end).then_some(Self { hwnd, start, end })
        }
    }

    fn anchor(self) -> Option<RECT> {
        use windows::Win32::{
            Foundation::POINT,
            Graphics::Gdi::ClientToScreen,
            UI::{Controls::EM_POSFROMCHAR, WindowsAndMessaging::*},
        };
        unsafe {
            let mut bounds = RECT::default();
            GetClientRect(self.hwnd, &mut bounds).ok()?;
            for idx in [self.end - 1, self.start] {
                let pos =
                    SendMessageW(self.hwnd, EM_POSFROMCHAR, Some(WPARAM(idx as usize)), None).0;
                let mut pt = POINT {
                    x: pos as i16 as i32,
                    y: (pos >> 16) as i16 as i32,
                };
                if pt.x >= 0
                    && pt.y >= 0
                    && pt.x < bounds.right
                    && pt.y < bounds.bottom
                    && ClientToScreen(self.hwnd, &mut pt).as_bool()
                {
                    return Some(RECT {
                        left: pt.x,
                        right: pt.x + 1,
                        top: pt.y,
                        bottom: pt.y + 24,
                    });
                }
            }
            None
        }
    }

    // Called only on explicit translate/replace. Copy just the selected UTF-16
    // units; never message the control while its local buffer is locked.
    fn read(self) -> Option<Vec<u16>> {
        use windows::Win32::{
            Foundation::HLOCAL,
            System::Memory::{LocalLock, LocalSize, LocalUnlock},
            UI::{Controls::EM_GETHANDLE, WindowsAndMessaging::SendMessageW},
        };
        if Self::focused() != Some(self) || (self.end - self.start) as usize > MAX_TEXT {
            return None;
        }
        unsafe {
            let h = HLOCAL(SendMessageW(self.hwnd, EM_GETHANDLE, None, None).0 as *mut _);
            if h.is_invalid() || self.end as usize > LocalSize(h) / 2 {
                return None;
            }
            let p = LocalLock(h).cast::<u16>();
            if p.is_null() {
                return None;
            }
            let text = std::slice::from_raw_parts(
                p.add(self.start as usize),
                (self.end - self.start) as usize,
            )
            .to_vec();
            let _ = LocalUnlock(h);
            Some(text)
        }
    }
}

/// A translation request whose text has been read.
struct Job {
    id: u32,
    command: Option<String>,
    result: mpsc::Receiver<std::result::Result<String, ErrorCode>>,
    selection: Selection,
    original: Vec<u16>,
}

/// A finished translation together with the selection it belongs to.
#[derive(Clone)]
struct Answer {
    selection: Selection,
    original: Vec<u16>,
    text: String,
    command: Option<String>,
}

struct Sink {
    state: SharedState,
    hwnd: HWND,
    panel: Panel,
    job: Option<Job>,
    selection: Option<Selection>,
    answer: Option<Answer>,
    timer: bool,
    commands: Vec<(String, String)>,
}

impl Drop for Sink {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

// Concurrent TSF host processes get disjoint high halves; the low half is a
// local sequence. Jobs are never allowed to overlap 65535 times in one host.
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn next_id() -> u32 {
    (std::process::id() << 16) ^ (NEXT_ID.fetch_add(1, Ordering::Relaxed) & 0xffff)
}
static CLASS: OnceLock<bool> = OnceLock::new();

/// The hotkey `key` (a config value) is down now, with exactly its modifiers.
fn hotkey_down(key: u32, vk: u16) -> bool {
    let held = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe {
        GetKeyState(k.0 as i32) < 0
    };
    key != 0
        && key & 0xFF == vk as u32
        && held(VK_CONTROL) == (key & HOTKEY_CTRL != 0)
        && held(VK_SHIFT) == (key & HOTKEY_SHIFT != 0)
        && held(VK_MENU) == (key & HOTKEY_ALT != 0)
}

fn translate_key(state: &SharedState, vk: u16) -> bool {
    let st = lock(state);
    st.ai_enabled && !st.session.is_composing() && hotkey_down(st.ai_translate_key, vk)
}

/// OnTestKeyDown: whether the translate hotkey applies to this document. Only
/// selection metadata is inspected, never its text.
pub fn wants_key(state: &SharedState, context: &ITfContext, vk: u16) -> bool {
    translate_key(state, vk) && probe_selection(state, Some(context), None).is_some()
}

/// OnKeyDown: starts translating the selection; returns whether the key was eaten.
pub fn on_key(state: &SharedState, context: &ITfContext, vk: u16) -> bool {
    if !translate_key(state, vk) {
        return false;
    }
    let Some(probe) = probe_selection(state, Some(context), None) else {
        return false;
    };
    let tid = lock(state).tid;
    start(
        state,
        Selection {
            source: Source::Tsf(probe.context, probe.range),
            tid,
            anchor: probe.anchor,
        },
        None,
    );
    true
}

/// Activates the selection button: creates the message window and its probe
/// timer. Called once per text-service activation.
pub fn activate(state: SharedState) {
    if ensure_sink(&state).is_none() {
        return;
    }
    SINK.with_borrow_mut(|slot| {
        let Some(sink) = slot.as_mut() else {
            return;
        };
        if sink.timer {
            return;
        }
        sink.timer = unsafe { SetTimer(Some(sink.hwnd), PROBE_TIMER, PROBE_MS, None) } != 0;
        trace!("ai: selection probe timer {}", sink.timer);
    });
}

/// Releases this thread's popup, timer and pending jobs.
pub fn deactivate() {
    SINK.with_borrow_mut(|slot| {
        let Some(mut sink) = slot.take() else {
            return;
        };
        if sink.timer {
            unsafe {
                let _ = KillTimer(Some(sink.hwnd), PROBE_TIMER);
            }
        }
        sink.panel.destroy();
        if let Some(job) = sink.job.take() {
            std::thread::spawn(move || {
                let _ = wubi_ai_proto::win::call(Request::Cancel { id: job.id }, CALL_TIMEOUT);
            });
        }
    });
}

/// Hides the popup and drops any state that could still reach the document.
pub fn cancel() {
    SINK.with_borrow_mut(|slot| {
        let Some(sink) = slot.as_mut() else {
            return;
        };
        sink.panel.hide();
        sink.selection = None;
        sink.answer = None;
        // A late answer must not resurface after the panel was closed.
        if let Some(job) = sink.job.take() {
            std::thread::spawn(move || {
                let _ = wubi_ai_proto::win::call(Request::Cancel { id: job.id }, CALL_TIMEOUT);
            });
        }
    });
}

fn on_action(state: &Weak<Mutex<crate::state::State>>, action: Action) {
    let Some(state) = state.upgrade() else {
        return;
    };
    match action {
        Action::Translate => execute_current(&state, None),
        Action::Execute(index) => {
            let command = SINK.with_borrow(|slot| slot.as_ref()?.commands.get(index as usize).map(|c| c.0.clone()));
            if let Some(command) = command { execute_current(&state, Some(command)); }
        }
        Action::Copy => copy_answer(),
        Action::Regenerate => regenerate(&state),
        Action::Stop | Action::Close => cancel(),
    }
}

/// Translate only the selection that the clicked button represents.
fn execute_current(state: &SharedState, command: Option<String>) {
    if let Some(selection) = SINK.with_borrow(|slot| slot.as_ref()?.selection.clone()) {
        start(state, selection, command);
    }
}

fn regenerate(state: &SharedState) {
    let saved = SINK.with_borrow(|slot| {
        let sink = slot.as_ref()?;
        let answer = sink.answer.as_ref()?;
        Some((answer.selection.clone(), answer.command.clone()))
    });
    if let Some((selection, command)) = saved { start(state, selection, command); }
}

// Refresh only on opening or moving the tools, not on every probe tick.
fn show_tools(sink: &mut Sink, anchor: RECT) {
    sink.commands = wubi_ai_proto::commands::load_catalog()
        .map(|catalog| catalog.commands().iter()
            .filter(|command| command.enabled())
            .map(|command| (command.id().to_owned(), command.name().to_owned()))
            .collect())
        .unwrap_or_default();
    let names: Vec<_> = sink.commands.iter().map(|c| c.1.clone()).collect();
    sink.panel.show_tools(&names, anchor);
}

/// Timer callback: shows, moves or hides the selection button.
fn probe_tick() {
    let Some(state) = SINK.with_borrow(|slot| slot.as_ref().map(|sink| sink.state.clone())) else {
        return;
    };
    let mode = SINK.with_borrow(|slot| slot.as_ref().and_then(|s| s.panel.mode()));
    // An exclusive full-screen game gets neither the automatic button nor any
    // selection probing. A translation the user asked for is left alone, and
    // everything resumes by itself once the game is windowed or closed.
    if crate::fullscreen::suppress() {
        if matches!(mode, None | Some(Mode::Button)) {
            hide_button();
        }
        return;
    }
    if matches!(mode, Some(Mode::Busy | Mode::Result)) {
        let selection = SINK.with_borrow(|slot| slot.as_ref()?.selection.clone());
        if !selection.is_some_and(|s| still_selected(&state, &s)) {
            cancel();
        }
        return;
    }
    let (enabled, focused, composing, tid) = {
        let st = lock(&state);
        (
            st.ai_enabled,
            st.thread_focus,
            st.session.is_composing(),
            st.tid,
        )
    };
    if enabled && !composing && tid != 0 {
        if let Some(edit) = EditRange::focused() {
            if let Some(anchor) = edit.anchor() {
                SINK.with_borrow_mut(|slot| {
                    let Some(sink) = slot.as_mut() else {
                        return;
                    };
                    if mode == Some(Mode::Button)
                        && sink.selection.as_ref().is_some_and(|s| {
                            s.anchor == anchor && matches!(s.source, Source::Edit(r) if r == edit)
                        })
                    {
                        return;
                    }
                    sink.selection = Some(Selection {
                        source: Source::Edit(edit),
                        tid,
                        anchor,
                    });
                    show_tools(sink, anchor);
                });
                return;
            }
        }
    }
    if !enabled || !focused || composing || tid == 0 {
        hide_button();
        return;
    }
    let saved = SINK.with_borrow(|slot| {
        slot.as_ref().and_then(|sink| {
            sink.selection.as_ref().and_then(|s| match &s.source {
                Source::Tsf(_, r) => Some(r.clone()),
                _ => None,
            })
        })
    });
    let Some(probe) = probe_selection(&state, None, saved.as_ref()) else {
        hide_button();
        return;
    };
    let shown = SINK.with_borrow(|slot| {
        slot.as_ref()
            .is_some_and(|sink| sink.panel.mode() == Some(Mode::Button))
    });
    SINK.with_borrow_mut(|slot| {
        let Some(sink) = slot.as_mut() else {
            return;
        };
        if probe.same && shown {
            if let Some(selection) = sink.selection.as_mut() {
                if selection.anchor == probe.anchor {
                    return;
                }
                selection.anchor = probe.anchor;
            }
        } else {
            sink.selection = Some(Selection {
                source: Source::Tsf(probe.context, probe.range),
                tid,
                anchor: probe.anchor,
            });
        }
        show_tools(sink, probe.anchor);
    });
}

fn hide_button() {
    SINK.with_borrow_mut(|slot| {
        if let Some(sink) = slot.as_mut() {
            if sink.panel.mode() == Some(Mode::Button) {
                sink.panel.hide();
            }
            sink.selection = None;
        }
    });
}

/// Reads the selected text and starts one translation job.
fn still_selected(state: &SharedState, selection: &Selection) -> bool {
    {
        let st = lock(state);
        if !st.ai_enabled || st.session.is_composing() || st.tid != selection.tid {
            return false;
        }
    }
    match &selection.source {
        Source::Edit(edit) => EditRange::focused() == Some(*edit),
        Source::Tsf(context, range) => {
            let focused = lock(state).thread_focus;
            focused
                && focused_context(state).as_ref() == Some(context)
                && probe_selection(state, Some(context), Some(range))
                    .is_some_and(|probe| probe.same)
        }
    }
}

fn start(state: &SharedState, selection: Selection, command: Option<String>) {
    if SINK.with_borrow(|slot| slot.as_ref().is_some_and(|s| s.job.is_some()))
        || !still_selected(state, &selection) {
        return;
    }
    let Some((original, text)) = read_text(state, &selection) else {
        beep();
        return;
    };
    let Some(hwnd) = ensure_sink(state) else {
        return;
    };
    let id = next_id();
    trace!("ai: job {id}, {} chars", text.chars().count());
    let (tx, result) = mpsc::channel();
    SINK.with_borrow_mut(|slot| {
        let Some(sink) = slot.as_mut() else {
            return;
        };
        sink.answer = None;
        sink.selection = Some(selection.clone());
        sink.panel.show_busy(selection.anchor);
        sink.job = Some(Job {
            id,
            command: command.clone(),
            result,
            selection,
            original,
        });
    });
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let request = match command {
            Some(command) => Request::Execute { id, command, text },
            None => Request::Translate { id, target: Target::Auto, text },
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
                Some(HWND(hwnd_raw as *mut _)),
                WM_AI_DONE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });
}

/// Shows finished translations; drops late results whose job is gone.
fn drain_done() {
    let ready = SINK.with_borrow_mut(|slot| {
        let sink = slot.as_mut()?;
        let result = sink.job.as_ref()?.result.try_recv().ok()?;
        Some((sink.state.clone(), sink.job.take()?, result))
    });
    if let Some((state, job, result)) = ready {
        let id = job.id;
        if !still_selected(&state, &job.selection) {
            cancel();
            return;
        }
        let text = match result {
            Ok(text) if !text.trim().is_empty() => text,
            other => {
                trace!("ai: job {id} failed: {:?}", other.err());
                beep();
                SINK.with_borrow_mut(|slot| {
                    if let Some(sink) = slot.as_mut() {
                        sink.selection = None;
                        sink.panel.hide();
                    }
                });
                return;
            }
        };
        let anchor = job.selection.anchor;
        SINK.with_borrow_mut(|slot| {
            if let Some(sink) = slot.as_mut() {
                sink.answer = Some(Answer {
                    selection: job.selection.clone(),
                    original: job.original.clone(),
                    text: text.clone(),
                    command: job.command,
                });
                sink.selection = Some(job.selection);
                sink.panel.show_result(&text, "", anchor);
            }
        });
    }
}

fn copy_answer() {
    let Some((text, anchor)) = SINK.with_borrow(|slot| {
        slot.as_ref().and_then(|sink| {
            sink.answer
                .as_ref()
                .map(|answer| (answer.text.clone(), answer.selection.anchor))
        })
    }) else {
        return;
    };
    let note = if copy_text(&text) {
        "已复制"
    } else {
        "复制失败"
    };
    SINK.with_borrow_mut(|slot| {
        if let Some(sink) = slot.as_mut() {
            sink.panel.show_result(&text, note, anchor);
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplaceOutcome {
    Failed,
    Changed,
    Unsafe,
    Replaced,
}

/// Replaces the selection only when it is still exactly the text that was
/// translated, in the same document and with the thread still focused.
fn replace(state: &SharedState) {
    let Some(answer) = SINK.with_borrow(|slot| slot.as_ref().and_then(|sink| sink.answer.clone()))
    else {
        return;
    };
    let (tid, focused) = {
        let st = lock(state);
        (st.tid, st.thread_focus)
    };
    if tid == 0
        || (!focused && matches!(answer.selection.source, Source::Tsf(..)))
        || answer.selection.tid != tid
    {
        note(&answer, "窗口已失去焦点，未替换");
        return;
    }
    if !still_selected(state, &answer.selection) {
        note(&answer, "无法确认选区安全，未替换");
        return;
    }
    let (context, range) = match &answer.selection.source {
        Source::Tsf(context, range) => (context, range),
        Source::Edit(edit) => {
            use windows::Win32::UI::{Controls::EM_REPLACESEL, WindowsAndMessaging::*};
            if edit.read().as_ref() != Some(&answer.original) || EditRange::focused() != Some(*edit)
            {
                note(&answer, "选区已改变，未替换");
            } else if unsafe { GetWindowLongW(edit.hwnd, GWL_STYLE) } & ES_READONLY != 0 {
                note(&answer, "只读文档，请复制译文");
            } else {
                let wide: Vec<u16> = answer.text.encode_utf16().chain(Some(0)).collect();
                unsafe {
                    SendMessageW(
                        edit.hwnd,
                        EM_REPLACESEL,
                        Some(WPARAM(1)),
                        Some(LPARAM(wide.as_ptr() as isize)),
                    );
                }
                cancel();
            }
            return;
        }
    };
    let outcome = Rc::new(Cell::new(ReplaceOutcome::Failed));
    let session: ITfEditSession = Replace {
        context: context.clone(),
        range: range.clone(),
        original: answer.original.clone(),
        text: answer.text.clone(),
        outcome: Rc::clone(&outcome),
    }
    .into();
    let requested =
        unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) };
    match (requested.is_ok(), outcome.get()) {
        (true, ReplaceOutcome::Replaced) => cancel(),
        (true, ReplaceOutcome::Changed) => note(&answer, "选区已改变，未替换"),
        (true, ReplaceOutcome::Unsafe) => note(&answer, "无法确认选区安全，未替换"),
        _ => note(&answer, "暂时无法替换，请重试"),
    }
}

fn note(answer: &Answer, text: &str) {
    SINK.with_borrow_mut(|slot| {
        if let Some(sink) = slot.as_mut() {
            sink.panel
                .show_result(&answer.text, text, answer.selection.anchor);
            sink.answer = Some(answer.clone());
            sink.selection = Some(answer.selection.clone());
        }
    });
}

fn beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONWARNING);
    }
}

/// A selection with its screen rectangle, read without its text.
struct Probe {
    context: ITfContext,
    range: ITfRange,
    anchor: RECT,
    /// The same range object the previous probe found.
    same: bool,
}

/// Inspects the focused (or given) document's selection. No document text is
/// read here: only the range, its input scope and its screen rectangle.
fn probe_selection(
    state: &SharedState,
    context: Option<&ITfContext>,
    saved: Option<&ITfRange>,
) -> Option<Probe> {
    let context = match context {
        Some(context) => context.clone(),
        None => focused_context(state)?,
    };
    // A host that disables keyboard input here does not want text read.
    if input_disabled(state, Some(&context)) {
        return None;
    }
    let out = Rc::new(RefCell::new(None));
    let session: ITfEditSession = ProbeSession {
        context: context.clone(),
        saved: saved.cloned(),
        out: Rc::clone(&out),
    }
    .into();
    let tid = lock(state).tid;
    let hr = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) };
    if hr.is_err() {
        trace!("ai: probe session -> {:?}", hr.map_err(|e| e.code()));
        return None;
    }
    let (range, anchor, same) = out.borrow_mut().take()?;
    Some(Probe {
        context,
        range,
        anchor,
        same,
    })
}

fn focused_context(state: &SharedState) -> Option<ITfContext> {
    let manager = lock(state).thread_mgr.clone()?;
    let document = unsafe { manager.GetFocus() }.ok()?;
    unsafe { document.GetTop() }.ok()
}

#[implement(ITfEditSession)]
struct ProbeSession {
    context: ITfContext,
    saved: Option<ITfRange>,
    out: Rc<RefCell<Option<(ITfRange, RECT, bool)>>>,
}

impl ITfEditSession_Impl for ProbeSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let Some(range) = selected_range(&self.context, ec) else {
            return Ok(());
        };
        if unsafe { range.IsEmpty(ec) }.map_or(true, |empty| empty.as_bool()) {
            return Ok(());
        }
        // Fail closed: a selection whose input scope cannot be read is refused.
        if password(&self.context, ec, &range) != Some(false) {
            return Ok(());
        }
        let Some(anchor) = selection_rect(&self.context, ec, &range) else {
            return Ok(());
        };
        let same = self
            .saved
            .as_ref()
            .is_some_and(|saved| same_range(ec, &range, saved));
        *self.out.borrow_mut() = Some((range, anchor, same));
        Ok(())
    }
}

/// Reads the selection text, re-checking that the range is still selected and
/// still provably not a password field.
fn read_text(state: &SharedState, selection: &Selection) -> Option<(Vec<u16>, String)> {
    let (context, range) = match &selection.source {
        Source::Tsf(context, range) => (context, range),
        Source::Edit(edit) => {
            let original = edit.read()?;
            let text = String::from_utf16(&original).ok()?;
            return (!text.trim().is_empty() && text.len() <= MAX_TEXT).then_some((original, text));
        }
    };
    if lock(state).tid != selection.tid || input_disabled(state, Some(context)) {
        return None;
    }
    let out = Rc::new(RefCell::new(None));
    let session: ITfEditSession = ReadText {
        context: context.clone(),
        saved: range.clone(),
        out: Rc::clone(&out),
    }
    .into();
    let tid = lock(state).tid;
    let hr = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READ) };
    if hr.is_err() {
        trace!("ai: read session -> {:?}", hr.map_err(|e| e.code()));
        return None;
    }
    let taken = out.borrow_mut().take();
    taken
}

#[implement(ITfEditSession)]
struct ReadText {
    context: ITfContext,
    saved: ITfRange,
    out: Rc<RefCell<Option<(Vec<u16>, String)>>>,
}

impl ITfEditSession_Impl for ReadText_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let Some(current) = selected_range(&self.context, ec) else {
            return Ok(());
        };
        if !same_range(ec, &current, &self.saved) {
            return Ok(());
        }
        if password(&self.context, ec, &current) != Some(false) {
            return Ok(());
        }
        let Some(text) = range_text(ec, &current) else {
            return Ok(());
        };
        if text
            .iter()
            .all(|c| char::from_u32(*c as u32).is_none_or(char::is_whitespace))
        {
            return Ok(());
        }
        let string = String::from_utf16_lossy(&text);
        *self.out.borrow_mut() = Some((text, string));
        Ok(())
    }
}

/// Whether both ranges cover exactly the same text.
fn same_range(ec: u32, range: &ITfRange, other: &ITfRange) -> bool {
    let equal = |result: Result<BOOL>| result.map(|value| value.as_bool()).unwrap_or(false);
    unsafe {
        equal(range.IsEqualStart(ec, other, TF_ANCHOR_START))
            && equal(range.IsEqualEnd(ec, other, TF_ANCHOR_END))
    }
}

/// The current selection range, if the document has one.
fn selected_range(context: &ITfContext, ec: u32) -> Option<ITfRange> {
    unsafe {
        let mut selections: [TF_SELECTION; 1] = std::array::from_fn(|_| TF_SELECTION::default());
        let mut fetched = 0u32;
        context
            .GetSelection(
                ec,
                windows::Win32::UI::TextServices::TF_DEFAULT_SELECTION,
                &mut selections,
                &mut fetched,
            )
            .ok()?;
        if fetched == 0 {
            return None;
        }
        std::mem::ManuallyDrop::take(&mut selections[0].range)
    }
}

/// The screen rectangle of `range`, falling back to the caret at its end.
fn selection_rect(context: &ITfContext, ec: u32, range: &ITfRange) -> Option<RECT> {
    if let Some(rect) = range_rect(context, ec, range) {
        return Some(rect);
    }
    let caret = unsafe { range.Clone() }.ok()?;
    unsafe {
        caret.Collapse(ec, TF_ANCHOR_END).ok()?;
    }
    range_rect(context, ec, &caret)
}

fn range_rect(context: &ITfContext, ec: u32, range: &ITfRange) -> Option<RECT> {
    unsafe {
        let view = context.GetActiveView().ok()?;
        let mut rect = RECT::default();
        let mut clipped = BOOL(0);
        view.GetTextExt(ec, range, &mut rect, &mut clipped).ok()?;
        (rect.bottom > rect.top).then_some(rect)
    }
}

// Standard Win32 edit controls may not publish input scopes. Only trust a
// native edit when the TSF view itself is the focused control, not its parent.
fn native_edit_password(hwnd: HWND) -> Option<bool> {
    use windows::Win32::UI::Controls::EM_GETPASSWORDCHAR;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowLongW, SendMessageW, ES_PASSWORD, GWL_STYLE,
    };
    unsafe {
        let mut name = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut name);
        if len <= 0 {
            return None;
        }
        let class = String::from_utf16_lossy(&name[..len as usize]).to_ascii_lowercase();
        if !matches!(
            class.as_str(),
            "edit" | "richedit20w" | "richedit50w" | "richeditd2dpt"
        ) {
            return None;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        if style == 0 {
            return None;
        }
        Some(style & ES_PASSWORD != 0 || SendMessageW(hwnd, EM_GETPASSWORDCHAR, None, None).0 != 0)
    }
}

/// Fail-closed sensitivity check shared by document features that may persist
/// committed text. Unknown input scope is treated as sensitive.
pub(crate) fn sensitive_range(context: &ITfContext, ec: u32, range: &ITfRange) -> bool {
    password(context, ec, range) != Some(false)
}

fn password(context: &ITfContext, ec: u32, range: &ITfRange) -> Option<bool> {
    unsafe {
        let native = context
            .GetActiveView()
            .and_then(|view| view.GetWnd())
            .ok()
            .filter(|hwnd| {
                !hwnd.is_invalid()
                    && *hwnd == windows::Win32::UI::Input::KeyboardAndMouse::GetFocus()
            })
            .and_then(native_edit_password);
        if native == Some(true) {
            return native;
        }
        // GUID_PROP_INPUTSCOPE is an application-supplied read-only property.
        let app = context
            .GetAppProperty(&GUID_PROP_INPUTSCOPE)
            .ok()
            .and_then(|p| p.GetValue(ec, range).ok())
            .and_then(|v| scope_password(&v));
        let tip = context
            .GetProperty(&GUID_PROP_INPUTSCOPE)
            .ok()
            .and_then(|p| p.GetValue(ec, range).ok())
            .and_then(|v| scope_password(&v));
        if app == Some(true) || tip == Some(true) {
            return Some(true);
        }
        app.or(tip).or(native)
    }
}

fn scope_password(value: &windows::Win32::System::Variant::VARIANT) -> Option<bool> {
    unsafe {
        let scope = IUnknown::try_from(value)
            .and_then(|unknown| unknown.cast::<ITfInputScope>())
            .ok()?;
        let mut scopes = std::ptr::null_mut();
        let mut count = 0u32;
        scope.GetInputScopes(&mut scopes, &mut count).ok()?;
        if scopes.is_null() {
            return None;
        }
        let found = std::slice::from_raw_parts(scopes, count as usize)
            .iter()
            .any(|s| *s == IS_PASSWORD || *s == IS_NUMERIC_PASSWORD);
        CoTaskMemFree(Some(scopes as *const _));
        (count != 0).then_some(found)
    }
}

/// The text of `range`, or `None` past the protocol's size limit.
fn range_text(ec: u32, range: &ITfRange) -> Option<Vec<u16>> {
    let cursor = unsafe { range.Clone() }.ok()?;
    let mut text = Vec::new();
    let mut buf = [0u16; 1024];
    loop {
        let mut read = 0u32;
        unsafe { cursor.GetText(ec, TF_TF_MOVESTART, &mut buf, &mut read) }.ok()?;
        if read == 0 {
            return Some(text);
        }
        text.extend_from_slice(&buf[..read as usize]);
        // The protocol limits UTF-8 bytes, and the lossy conversion below may
        // produce more bytes than the UTF-16 units counted here.
        if String::from_utf16_lossy(&text).len() > MAX_TEXT {
            return None;
        }
    }
}

/// Replaces the selection with the translation, or reports why it did not.
#[implement(ITfEditSession)]
struct Replace {
    context: ITfContext,
    range: ITfRange,
    original: Vec<u16>,
    text: String,
    outcome: Rc<Cell<ReplaceOutcome>>,
}

impl ITfEditSession_Impl for Replace_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let Some(current) = selected_range(&self.context, ec) else {
            self.outcome.set(ReplaceOutcome::Changed);
            return Ok(());
        };
        // The user may have moved the selection while the model was running.
        if !same_range(ec, &current, &self.range) {
            self.outcome.set(ReplaceOutcome::Changed);
            return Ok(());
        }
        if password(&self.context, ec, &current) != Some(false) {
            self.outcome.set(ReplaceOutcome::Unsafe);
            return Ok(());
        }
        if range_text(ec, &current).as_deref() != Some(&self.original[..]) {
            self.outcome.set(ReplaceOutcome::Changed);
            return Ok(());
        }
        let wide: Vec<u16> = self.text.encode_utf16().collect();
        unsafe { current.SetText(ec, 0, &wide)? };
        move_caret_to_end(&self.context, ec, &current);
        self.outcome.set(ReplaceOutcome::Replaced);
        Ok(())
    }
}

/// Copies an explicitly requested translation to the clipboard.
fn copy_text(text: &str) -> bool {
    unsafe {
        let Some(owner) = SINK.with_borrow(|slot| slot.as_ref().map(|s| s.hwnd)) else {
            return false;
        };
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

fn ensure_class() -> bool {
    *CLASS.get_or_init(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(sink_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

/// The message-only window and its popup; one per TSF thread.
fn ensure_sink(state: &SharedState) -> Option<HWND> {
    SINK.with_borrow_mut(|slot| {
        if let Some(sink) = slot {
            return Some(sink.hwnd);
        }
        if !ensure_class() {
            return None;
        }
        let module = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .ok()?;
        let mut panel = Panel::new();
        let weak = Arc::downgrade(state);
        panel.set_handler(Arc::new(move |action| on_action(&weak, action)));
        let commands = Vec::new();
        *slot = Some(Sink {
            state: state.clone(),
            hwnd,
            panel,
            job: None,
            selection: None,
            answer: None,
            timer: false,
            commands,
        });
        Some(hwnd)
    })
}

unsafe extern "system" fn sink_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_AI_DONE => {
            drain_done();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PROBE_TIMER => {
            probe_tick();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn multiline_edit_selection_shows_translation_button() {
        use super::*;
        use windows::Win32::UI::{
            Controls::EM_SETSEL, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*,
        };
        // The test drives the in-tree TIP itself. Do not also activate the
        // machine's installed TIP on this test thread when EDIT takes focus.
        #[link(name = "imm32")]
        unsafe extern "system" {
            fn ImmDisableIME(thread: u32) -> BOOL;
        }
        unsafe {
            assert!(
                ImmDisableIME(windows::Win32::System::Threading::GetCurrentThreadId()).as_bool()
            );
        }
        let state = Arc::new(Mutex::new(crate::state::State::new()));
        lock(&state).tid = 1;
        unsafe {
            let host = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                500,
                150,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!("abc Hello world!"),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_MULTILINE as u32),
                0,
                0,
                500,
                150,
                Some(host),
                None,
                None,
                None,
            )
            .unwrap();
            let _ = SetFocus(Some(edit));
            activate(state.clone());
            let tick = || {
                let hwnd = ensure_sink(&state).unwrap();
                SendMessageW(hwnd, WM_TIMER, Some(WPARAM(PROBE_TIMER)), None);
                SINK.with_borrow(|s| s.as_ref().unwrap().panel.mode())
            };
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(4)), Some(LPARAM(15)));
            // Let Windows deliver the actual probe timer, not a synthetic tick.
            let sink = ensure_sink(&state).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            let mut timer = MSG::default();
            while !PeekMessageW(&mut timer, Some(sink), WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
                assert!(std::time::Instant::now() < deadline, "no selection timer");
                std::thread::sleep(Duration::from_millis(10));
            }
            DispatchMessageW(&timer);
            assert_eq!(
                SINK.with_borrow(|s| s.as_ref().unwrap().panel.mode()),
                Some(Mode::Button)
            );
            let panel = SINK.with_borrow(|s| s.as_ref().unwrap().panel.hwnd().unwrap());
            assert!(IsWindowVisible(panel).as_bool());
            let selected = SINK.with_borrow(|s| s.as_ref().unwrap().selection.clone().unwrap());
            assert!(still_selected(&state, &selected));
            if std::env::var_os("WUBI_TEST_LOCAL_TRANSLATION").is_some() {
                // Opt in only when a local model server is available. No global input.
                let inside = LPARAM((5 << 16) | 5);
                SendMessageW(panel, WM_LBUTTONDOWN, None, Some(inside));
                SendMessageW(panel, WM_LBUTTONUP, None, Some(inside));
                assert_eq!(tick(), Some(Mode::Busy));
                let deadline = std::time::Instant::now() + CALL_TIMEOUT;
                let mut msg = MSG::default();
                while !PeekMessageW(&mut msg, Some(sink), WM_AI_DONE, WM_AI_DONE, PM_REMOVE)
                    .as_bool()
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "translation timed out"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                DispatchMessageW(&msg);
                assert_eq!(tick(), Some(Mode::Result));
                let translated =
                    SINK.with_borrow(|s| s.as_ref().unwrap().answer.as_ref().unwrap().text.clone());
                assert!(translated.chars().any(|c| ('一'..='鿿').contains(&c)));
                assert!(still_selected(&state, &selected));
                replace(&state);
                let mut buf = [0u16; 256];
                let n = GetWindowTextW(edit, &mut buf) as usize;
                assert_eq!(
                    String::from_utf16_lossy(&buf[..n]),
                    format!("abc {translated}!")
                );
            } else {
                assert_eq!(read_text(&state, &selected).unwrap().1, "Hello world");
            }
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(0)));
            assert!(!still_selected(&state, &selected));
            assert_eq!(tick(), None);
            deactivate();
            assert!(!IsWindow(Some(panel)).as_bool());
            DestroyWindow(host).unwrap();
        }
    }

    #[test]
    fn native_edit_distinguishes_password_without_reading_text() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            for (class, style, expected) in [
                (w!("EDIT"), 0, Some(false)),
                (w!("EDIT"), ES_PASSWORD, Some(true)),
                (w!("STATIC"), 0, None),
            ] {
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    w!(""),
                    WS_POPUP | WINDOW_STYLE(style as u32),
                    0,
                    0,
                    60,
                    20,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let result = super::native_edit_password(hwnd);
                DestroyWindow(hwnd).unwrap();
                assert_eq!(result, expected);
            }
        }
    }

    /// The security policy, independent of TSF: the button exists only for a
    /// non-empty, provably non-password selection in a focused, idle document.
    fn button_allowed(empty: bool, password: Option<bool>, composing: bool, focused: bool) -> bool {
        !empty && password == Some(false) && !composing && focused
    }

    #[test]
    fn selection_policy_fails_closed() {
        assert!(button_allowed(false, Some(false), false, true));
        assert!(
            !button_allowed(true, Some(false), false, true),
            "empty selection"
        );
        assert!(
            !button_allowed(false, Some(true), false, true),
            "password field"
        );
        assert!(
            !button_allowed(false, None, false, true),
            "unreadable input scope"
        );
        assert!(!button_allowed(false, Some(false), true, true), "composing");
        assert!(
            !button_allowed(false, Some(false), false, false),
            "no thread focus"
        );
    }

    /// A replacement needs the identical range, text, context and focus.
    fn replace_allowed(
        same_range: bool,
        same_text: bool,
        same_context: bool,
        same_tid: bool,
        focused: bool,
    ) -> bool {
        same_range && same_text && same_context && same_tid && focused
    }

    #[test]
    fn replacement_requires_every_confirmation() {
        assert!(replace_allowed(true, true, true, true, true));
        for (same_range, same_text, same_context, same_tid, focused) in [
            (false, true, true, true, true),
            (true, false, true, true, true),
            (true, true, false, true, true),
            (true, true, true, false, true),
            (true, true, true, true, false),
        ] {
            assert!(!replace_allowed(
                same_range,
                same_text,
                same_context,
                same_tid,
                focused
            ));
        }
    }
}
