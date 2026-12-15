//! TSF text service: key sink, composition edit sessions, and candidate UI.

use crate::learning_store;
use crate::lexicon::{dll_dir, lexicon, mix_if_ready, warm_mix};
use crate::settings_store;
use crate::state::{lock, SharedState, State};
use crate::status_window::StatusItem;
use crate::trace::trace;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use wubi_ime_core::punct::{full_shape, has_full_width, Punctuator};
use wubi_ime_core::{Outcome, Session};
use wubi_lex::{Candidate, Lexicon};
use windows::core::{implement, Interface, IUnknown, Ref, Result, BOOL};
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    ITfCompartmentMgr, ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
    ITfContextComposition, ITfEditRecord, ITfEditSession, ITfEditSession_Impl,
    ITfInsertAtSelection, ITfKeyEventSink,
    ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfRange, ITfSource, ITfTextEditSink,
    ITfTextEditSink_Impl, ITfTextInputProcessor,
    ITfTextInputProcessor_Impl, ITfThreadFocusSink, ITfThreadFocusSink_Impl, ITfThreadMgr,
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START,
    TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_ES_ASYNCDONTCARE, TF_ES_READWRITE, TF_ES_SYNC,
    TF_IAS_QUERYONLY, TF_SELECTION, TF_SELECTIONSTYLE,
};

const VK_BACK: u16 = 0x08;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_UP: u16 = 0x26;
const VK_DOWN: u16 = 0x28;
const VK_0: u16 = 0x30;
const VK_9: u16 = 0x39;
const VK_A: u16 = 0x41;
const VK_Y: u16 = 0x59;
const VK_Z: u16 = 0x5A;
const VK_NUMPAD0: u16 = 0x60;
const VK_NUMPAD9: u16 = 0x69;
const VK_OEM_PERIOD: u16 = 0xBE;
/// Scan code of the right Shift key.
const RIGHT_SHIFT_SCAN: isize = 0x36;
/// A Shift held longer than this does not switch modes (librime ascii_composer).
const SHIFT_TAP: Duration = Duration::from_millis(500);

/// Document-side work performed inside a TSF edit session.
#[derive(Clone, Debug)]
pub enum DocOp {
    None,
    /// Replace the composition text with the typed code letters.
    Update { text: String },
    /// Replace the composition text with `text` and end the composition;
    /// optionally start a new composition containing `next`.
    Commit { text: String, next: Option<String> },
    /// Remove the composition text and end the composition.
    Cancel,
}

/// The text service object registered under CLSID_WUBI_TIP.
#[implement(ITfTextInputProcessor)]
pub struct TextService {
    pub state: SharedState,
}

impl TextService {
    pub fn new() -> Self {
        TextService {
            state: Arc::new(std::sync::Mutex::new(State::new())),
        }
    }
}

impl Default for TextService {
    fn default() -> Self {
        Self::new()
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
        let tm = ptim.ok()?.clone();
        let keystroke_mgr: ITfKeystrokeMgr = tm.cast()?;
        let key_sink: ITfKeyEventSink = EventSink {
            state: Arc::clone(&self.state),
        }
        .into();
        let advised = unsafe { keystroke_mgr.AdviseKeyEventSink(tid, &key_sink, true) };
        trace!("Activate tid={tid} AdviseKeyEventSink={:?}", advised.as_ref().map_err(|e| e.code()));
        advised?;
        // A Chinese keyboard TIP starts in the open (Chinese input) state, as
        // SampleIME and Weasel do; TSF and CUAS treat a closed IME as English mode.
        let opened = set_keyboard_open(&tm, tid, Some(1));
        trace!("Activate OPENCLOSE=1 -> {:?}", opened.map_err(|e| e.code()));
        trace!("Activate lexicon -> {:?}", lexicon().err().map(|e| e.to_string()));
        warm_mix();
        let focus_cookie = tm
            .cast::<ITfSource>()
            .and_then(|source| unsafe { source.AdviseSink(&ITfThreadFocusSink::IID, &key_sink) });
        trace!("Activate ThreadFocusSink={:?}", focus_cookie.as_ref().map_err(|e| e.code()));
        let focused = unsafe { tm.IsThreadFocus() }.map(|f| f.as_bool()).unwrap_or(false);
        let mut st = lock(&self.state);
        learning_store::load(st.session.learning_mut());
        apply_config(&mut st, true);
        st.tid = tid;
        st.thread_mgr = Some(tm);
        st.key_sink = Some(key_sink);
        st.focus_cookie = focus_cookie.ok();
        st.thread_focus = focused;
        let weak = Arc::downgrade(&self.state);
        st.status_window
            .set_handler(Arc::new(move |item| on_status_click(&weak, item)));
        refresh_status(&mut st);
        Ok(())
    }

    fn Deactivate(&self) -> Result<()> {
        trace!("Deactivate");
        cancel_active_composition(&self.state);
        // Call back into TSF without holding the state lock: a sink may be
        // invoked synchronously and lock it.
        let (tm, tid, focus_cookie, edit_sink) = {
            let mut st = lock(&self.state);
            (st.thread_mgr.clone(), st.tid, st.focus_cookie.take(), st.edit_sink.take())
        };
        unwatch(edit_sink);
        if let Some(tm) = tm {
            if let Ok(keystroke_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                unsafe {
                    let _ = keystroke_mgr.UnadviseKeyEventSink(tid);
                }
            }
            if let (Some(cookie), Ok(source)) = (focus_cookie, tm.cast::<ITfSource>()) {
                unsafe {
                    let _ = source.UnadviseSink(cookie);
                }
            }
            let _ = set_keyboard_open(&tm, tid, None);
        }
        let mut st = lock(&self.state);
        learning_store::save(st.session.learning_mut());
        st.key_sink = None;
        st.composition = None;
        st.range = None;
        st.context = None;
        st.thread_mgr = None;
        st.tid = 0;
        st.session = Session::new(wubi_ime_core::Settings::default());
        st.candidate_window.hide();
        st.candidate_window.destroy();
        st.status_window.destroy();
        st.chinese = true;
        st.full_width_punct = true;
        st.punctuator = Punctuator::new();
        st.shift_pending = false;
        st.shift_since = None;
        st.last_key = None;
        st.typed_digit = false;
        st.after_digit = false;
        st.thread_focus = false;
        Ok(())
    }
}

/// Sets the thread's keyboard open/close compartment, or clears it when `value` is `None`.
fn set_keyboard_open(tm: &ITfThreadMgr, tid: u32, value: Option<i32>) -> Result<()> {
    let mgr: ITfCompartmentMgr = tm.cast()?;
    unsafe {
        let compartment = mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)?;
        match value {
            Some(value) => compartment.SetValue(tid, &VARIANT::from(value)),
            None => mgr.ClearCompartment(tid, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE),
        }
    }
}

/// Requests a cancel edit session when a composition is active.
fn cancel_active_composition(state: &SharedState) {
    let (ctx, tid, active) = {
        let mut st = lock(state);
        let active = st.composition.is_some() || st.session.is_composing();
        if active {
            let _ = st.session.composition_terminated();
        }
        (st.context.clone(), st.tid, active)
    };
    if active {
        if let Some(ctx) = ctx {
            let es: ITfEditSession = EditSession {
                state: Arc::clone(state),
                context: ctx.clone(),
                op: DocOp::Cancel,
            }
            .into();
            unsafe {
                let _ = ctx.RequestEditSession(tid, &es, TF_ES_SYNC | TF_ES_READWRITE);
            }
        }
    }
    let mut st = lock(state);
    refresh_window(&mut st);
    refresh_status(&mut st);
}

/// Sink object: receives key events, composition termination, thread focus
/// and the end of document edits.
#[implement(ITfKeyEventSink, ITfCompositionSink, ITfThreadFocusSink, ITfTextEditSink)]
pub struct EventSink {
    pub state: SharedState,
}

impl ITfKeyEventSink_Impl for EventSink_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        trace!("OnSetFocus({})", fforeground.as_bool());
        if !fforeground.as_bool() {
            cancel_active_composition(&self.state);
        }
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        note_key_down(&self.state, vk, lparam);
        if input_disabled(&self.state, _pic.as_ref()) {
            lock(&self.state).shift_pending = false;
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (input disabled)");
            return Ok(BOOL(0));
        }
        if is_punct_toggle(vk) && lock(&self.state).punct_key {
            return Ok(BOOL(1));
        }
        if modifiers_down() {
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (modifier down)");
            return Ok(BOOL(0));
        }
        if let Err(error) = lexicon() {
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (lexicon: {error})");
            return Ok(BOOL(0));
        }
        let mut st = lock(&self.state);
        attach_mix(&mut st);
        let eaten = would_consume(&st, vk);
        trace!("OnTestKeyDown vk={vk:#x} pic={} -> {eaten}", !_pic.is_null());
        Ok(BOOL(eaten as i32))
    }

    fn OnTestKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        let mut st = lock(&self.state);
        st.last_key = None;
        Ok(BOOL((vk == VK_SHIFT.0 && shift_tap_ready(&st)) as i32))
    }

    fn OnKeyDown(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        // Some hosts (e.g. Chromium) call OnKeyDown without OnTestKeyDown.
        note_key_down(&self.state, vk, lparam);
        if input_disabled(&self.state, pic.as_ref()) {
            lock(&self.state).shift_pending = false;
            return Ok(BOOL(0));
        }
        if is_punct_toggle(vk) && lock(&self.state).punct_key {
            toggle_punct(&mut lock(&self.state));
            return Ok(BOOL(1));
        }
        if modifiers_down() {
            return Ok(BOOL(0));
        }
        let lex = match lexicon() {
            Ok(lex) => lex,
            Err(_) => return Ok(BOOL(0)),
        };
        let ctx = pic.cloned();
        trace!("OnKeyDown vk={vk:#x} pic={}", ctx.is_some());
        let (consumed, op, tid, was_inline) = {
            let mut st = lock(&self.state);
            if let Some(context) = &ctx {
                st.context = Some(context.clone());
            }
            attach_mix(&mut st);
            let was_inline = st.session.is_inline_ascii();
            let (consumed, op) = process_key(&mut st, &lex, vk);
            (consumed, op, st.tid, was_inline)
        };
        if !consumed {
            return Ok(BOOL(0));
        }
        // Asynchronous when the document cannot be locked right away, as in
        // Weasel; the edit session refreshes the window once the text is in place.
        let edited = match &ctx {
            Some(context) => {
                watch_context(&self.state, context);
                run_edit(&self.state, context, tid, op, TF_ES_ASYNCDONTCARE)
            }
            None => false,
        };
        let mut st = lock(&self.state);
        if !edited {
            refresh_window(&mut st);
        }
        // Inline English shows as English mode in the status bar.
        if st.session.is_inline_ascii() != was_inline {
            refresh_status(&mut st);
        }
        Ok(BOOL(1))
    }

    /// A quick Shift tap with no other key in between switches modes; see
    /// [`shift_tap`].
    fn OnKeyUp(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        let right = (lparam.0 >> 16) & 0xFF == RIGHT_SHIFT_SCAN;
        let lex = lexicon().ok();
        let (context, tid, op) = {
            let mut st = lock(&self.state);
            st.last_key = None;
            if vk != VK_SHIFT.0 || !st.shift_pending {
                return Ok(BOOL(0));
            }
            let ready = shift_tap_ready(&st);
            st.shift_pending = false;
            if !ready {
                trace!("Shift held too long, no switch");
                return Ok(BOOL(0));
            }
            let op = match &lex {
                Some(lex) => shift_tap(&mut st, right, lex),
                None => toggle_mode(&mut st),
            };
            (pic.cloned().or_else(|| st.context.clone()), st.tid, op)
        };
        if let Some(context) = context {
            run_edit(&self.state, &context, tid, op, TF_ES_ASYNCDONTCARE);
        }
        Ok(BOOL(1))
    }

    fn OnPreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _rguid: *const windows::core::GUID,
    ) -> Result<BOOL> {
        Ok(BOOL(0))
    }
}

impl ITfThreadFocusSink_Impl for EventSink_Impl {
    fn OnSetThreadFocus(&self) -> Result<()> {
        let mut st = lock(&self.state);
        apply_config(&mut st, false);
        st.thread_focus = true;
        refresh_status(&mut st);
        Ok(())
    }

    fn OnKillThreadFocus(&self) -> Result<()> {
        let mut st = lock(&self.state);
        st.thread_focus = false;
        st.shift_pending = false;
        st.last_key = None;
        learning_store::save(st.session.learning_mut());
        refresh_status(&mut st);
        Ok(())
    }
}

impl ITfTextEditSink_Impl for EventSink_Impl {
    /// Ends the composition when the caret leaves it, e.g. after a mouse
    /// click or an arrow key (Weasel `OnEndEdit`).
    fn OnEndEdit(
        &self,
        pic: Ref<'_, ITfContext>,
        ecreadonly: u32,
        peditrecord: Ref<'_, ITfEditRecord>,
    ) -> Result<()> {
        let (Some(context), Some(record)) = (pic.as_ref(), peditrecord.as_ref()) else {
            return Ok(());
        };
        let moved = unsafe { record.GetSelectionStatus() }.is_ok_and(|changed| changed.as_bool());
        if !moved {
            return Ok(());
        }
        let Some(range) = lock(&self.state).range.clone() else {
            return Ok(());
        };
        if !caret_outside(context, ecreadonly, &range) {
            return Ok(());
        }
        trace!("caret left the composition -> cancel");
        let tid = {
            let mut st = lock(&self.state);
            st.session.composition_terminated();
            refresh_window(&mut st);
            refresh_status(&mut st);
            st.tid
        };
        // The document is read-only here, so the cancel runs as a queued edit session.
        run_edit(&self.state, context, tid, DocOp::Cancel, TF_ES_ASYNCDONTCARE);
        Ok(())
    }
}

impl ITfCompositionSink_Impl for EventSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        pcomposition: Ref<'_, ITfComposition>,
    ) -> Result<()> {
        let target = pcomposition.as_ref().map(|c| c.as_raw());
        let mut st = lock(&self.state);
        let matches = match (&st.composition, target) {
            (Some(current), Some(raw)) => current.as_raw() == raw,
            _ => false,
        };
        if matches {
            st.composition = None;
            st.range = None;
            st.session.composition_terminated();
            st.candidate_window.hide();
            st.candidate_window.forget_side();
            refresh_status(&mut st);
        }
        Ok(())
    }
}

const CLASS_E_NOAGGREGATION: windows::core::HRESULT = windows::core::HRESULT(0x8004_0110u32 as i32);

/// Class factory returned by `DllGetClassObject`. Aggregation is not
/// supported; `CreateInstance` produces a [`TextService`] object.
#[implement(IClassFactory)]
pub struct ClassFactory;

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const windows::core::GUID,
        ppvobject: *mut *mut std::ffi::c_void,
    ) -> Result<()> {
        unsafe {
            if ppvobject.is_null() || riid.is_null() {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_POINTER,
                ));
            }
            *ppvobject = std::ptr::null_mut();
            if !punkouter.is_null() {
                return Err(windows::core::Error::from_hresult(CLASS_E_NOAGGREGATION));
            }
            let unknown: IUnknown = TextService::new().into();
            unknown.query(riid, ppvobject).ok()
        }
    }

    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Per-key edit session that mutates the document and updates the anchor.
#[implement(ITfEditSession)]
pub struct EditSession {
    pub state: SharedState,
    pub context: ITfContext,
    pub op: DocOp,
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let result = self.apply(ec);
        if let Err(error) = &result {
            trace!("DoEditSession {:?} failed: {:?}", self.op, error.code());
        }
        // Shown only now, so the window is placed at the updated text.
        refresh_window(&mut lock(&self.state));
        result
    }
}

impl EditSession {
    fn apply(&self, ec: u32) -> Result<()> {
        match &self.op {
            DocOp::None => {}
            DocOp::Update { text } => {
                let existing = lock(&self.state).range.clone();
                let range = match existing {
                    Some(range) => range,
                    None => {
                        let (comp, range) =
                            start_composition(Arc::clone(&self.state), &self.context, ec)?;
                        let mut st = lock(&self.state);
                        st.composition = Some(comp);
                        st.range = Some(range.clone());
                        range
                    }
                };
                let wide: Vec<u16> = text.encode_utf16().collect();
                unsafe {
                    range.SetText(ec, 0, &wide)?;
                }
                move_caret_to_end(&self.context, ec, &range);
            }
            DocOp::Commit { text, next } => {
                let existing = {
                    let mut st = lock(&self.state);
                    (st.composition.take(), st.range.take())
                };
                // A commit without an open composition (e.g. its start failed)
                // still goes through a short-lived composition so the text lands.
                let (comp, range) = match existing {
                    (Some(comp), Some(range)) => (comp, range),
                    _ => start_composition(Arc::clone(&self.state), &self.context, ec)?,
                };
                let wide: Vec<u16> = text.encode_utf16().collect();
                unsafe {
                    range.SetText(ec, 0, &wide)?;
                }
                move_caret_to_end(&self.context, ec, &range);
                unsafe {
                    comp.EndComposition(ec)?;
                }
                if let Some(next_text) = next {
                    let (comp, range) =
                        start_composition(Arc::clone(&self.state), &self.context, ec)?;
                    let wide: Vec<u16> = next_text.encode_utf16().collect();
                    unsafe {
                        range.SetText(ec, 0, &wide)?;
                    }
                    move_caret_to_end(&self.context, ec, &range);
                    let mut st = lock(&self.state);
                    st.composition = Some(comp);
                    st.range = Some(range);
                }
            }
            DocOp::Cancel => {
                let (comp, range) = {
                    let mut st = lock(&self.state);
                    (st.composition.take(), st.range.take())
                };
                if let (Some(comp), Some(range)) = (comp, range) {
                    unsafe {
                        let _ = range.SetText(ec, 0, &[]);
                        let _ = comp.EndComposition(ec);
                    }
                }
            }
        }
        let composition = lock(&self.state).range.clone();
        let anchor = compute_anchor(&self.context, ec, composition.as_ref());
        trace!("anchor -> {:?}", anchor.map(|rc| (rc.left, rc.top, rc.right, rc.bottom)));
        let mut st = lock(&self.state);
        // Keep the last good position when the layout cannot be measured, rather
        // than jumping to a fallback such as the edge of the document view.
        if anchor.is_some() {
            st.anchor = anchor;
        }
        Ok(())
    }
}

fn start_composition(
    state: SharedState,
    context: &ITfContext,
    ec: u32,
) -> Result<(ITfComposition, ITfRange)> {
    // StartComposition rejects a NULL range with E_INVALIDARG; compose over the
    // current selection, as SampleIME does.
    let insert: ITfInsertAtSelection = context.cast()?;
    let at = unsafe { insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[])? };
    let comp_mgr: ITfContextComposition = context.cast()?;
    let sink: ITfCompositionSink = EventSink { state }.into();
    let comp = unsafe { comp_mgr.StartComposition(ec, &at, &sink)? };
    let range = unsafe { comp.GetRange()? };
    Ok((comp, range))
}

/// Puts the caret after `range` so typing continues behind the composition.
fn move_caret_to_end(context: &ITfContext, ec: u32, range: &ITfRange) {
    unsafe {
        let Ok(caret) = range.Clone() else {
            return;
        };
        if caret.Collapse(ec, TF_ANCHOR_END).is_err() {
            return;
        }
        let mut selection = [TF_SELECTION {
            range: std::mem::ManuallyDrop::new(Some(caret)),
            style: TF_SELECTIONSTYLE {
                ase: TF_AE_NONE,
                fInterimChar: BOOL(0),
            },
        }];
        let _ = context.SetSelection(ec, &selection);
        std::mem::ManuallyDrop::drop(&mut selection[0].range);
    }
}

/// Ctrl, Alt or a Windows key is held: the key is a shortcut, not text.
fn modifiers_down() -> bool {
    unsafe {
        [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
            .iter()
            .any(|key| GetKeyState(key.0 as i32) < 0)
    }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

fn caps_lock_on() -> bool {
    unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 1 != 0 }
}

/// A letter key types uppercase: Shift XOR Caps Lock.
fn uppercase_letters() -> bool {
    shift_down() != caps_lock_on()
}

/// Shift+letter with Caps Lock off starts inline English (librime
/// `inline_uppercase`).
fn starts_inline_english() -> bool {
    shift_down() && !caps_lock_on()
}

/// The letter `vk` types, honouring Shift and Caps Lock.
fn letter_char(vk: u16) -> char {
    let upper = vk as u8 as char;
    if uppercase_letters() {
        upper
    } else {
        upper.to_ascii_lowercase()
    }
}

/// Ctrl+. switches between Chinese and English punctuation.
fn is_punct_toggle(vk: u16) -> bool {
    unsafe {
        vk == VK_OEM_PERIOD
            && GetKeyState(VK_CONTROL.0 as i32) < 0
            && GetKeyState(VK_MENU.0 as i32) >= 0
            && !shift_down()
    }
}

/// Tracks one key press: arms the Shift toggle on a plain Shift press (any
/// other key disarms it) and remembers whether a digit was just typed.
/// OnTestKeyDown and OnKeyDown both report the same press; a repeated
/// `(vk, lparam)` before the next key-up is that same press.
fn note_key_down(state: &SharedState, vk: u16, lparam: LPARAM) {
    let mut st = lock(state);
    if st.last_key == Some((vk, lparam.0)) {
        return;
    }
    st.last_key = Some((vk, lparam.0));
    if vk == VK_SHIFT.0 && !modifiers_down() {
        // Auto-repeat while held must not restart the tap timer.
        if !st.shift_pending {
            st.shift_pending = true;
            st.shift_since = Some(Instant::now());
        }
        return;
    }
    st.shift_pending = false;
    st.after_digit = st.typed_digit;
    // A digit outside a composition goes straight into the document.
    st.typed_digit = !st.session.is_composing()
        && ((VK_0..=VK_9).contains(&vk) && !shift_down()
            || (VK_NUMPAD0..=VK_NUMPAD9).contains(&vk));
}

fn shift_tap_ready(st: &State) -> bool {
    st.shift_pending && st.shift_since.is_some_and(|since| since.elapsed() < SHIFT_TAP)
}

/// Whether punctuation `ch` is typed full width. `.` and `:` right after a
/// typed digit stay ASCII so 3.14 and 12:30 come out intact (librime
/// `digit_separators`).
fn full_width_for(st: &State, ch: char) -> bool {
    st.full_width_punct
        && has_full_width(ch)
        && !(st.digit_punct && st.after_digit && matches!(ch, '.' | ':'))
}

/// ASCII punctuation produced by `vk` on the US layout, or `None`.
fn punct_char(vk: u16, shift: bool) -> Option<char> {
    let (plain, shifted) = match vk {
        0xBA => (';', ':'),
        0xBB => ('=', '+'),
        0xBC => (',', '<'),
        0xBD => ('-', '_'),
        0xBE => ('.', '>'),
        0xBF => ('/', '?'),
        0xC0 => ('`', '~'),
        0xDB => ('[', '{'),
        0xDC => ('\\', '|'),
        0xDD => (']', '}'),
        0xDE => ('\'', '"'),
        VK_0..=VK_9 if shift => return Some(b")!@#$%^&*("[(vk - VK_0) as usize] as char),
        _ => return None,
    };
    Some(if shift { shifted } else { plain })
}

/// Switches Chinese/English mode. Leaving Chinese mode commits the typed
/// code letters as English text.
fn toggle_mode(st: &mut State) -> DocOp {
    st.shift_pending = false;
    st.chinese = !st.chinese;
    trace!("mode -> {}", if st.chinese { "chinese" } else { "english" });
    let op = if st.chinese {
        DocOp::None
    } else {
        st.session
            .take_raw()
            .map_or(DocOp::None, |code| DocOp::Commit { text: code, next: None })
    };
    refresh_window(st);
    refresh_status(st);
    op
}

/// A quick Shift tap, following librime's default `switch_key`. With no
/// composition it toggles Chinese/English mode. While composing, left Shift
/// turns the typed code into inline English text (a second tap turns
/// unchanged text back into the code), and right Shift commits the selected
/// candidate and switches to English.
fn shift_tap(st: &mut State, right: bool, lex: &Lexicon) -> DocOp {
    st.shift_pending = false;
    if !st.chinese || !st.session.is_composing() {
        return toggle_mode(st);
    }
    let inline = st.session.is_inline_ascii();
    let op = if right {
        // Leaving inline English is itself the switch back to Chinese.
        if !inline {
            st.chinese = false;
        }
        st.session
            .take_selection()
            .map_or(DocOp::None, |text| DocOp::Commit { text, next: None })
    } else if inline {
        outcome_to_op(st.session.leave_inline_ascii(lex), &st.session).1
    } else {
        outcome_to_op(st.session.enter_inline_ascii(None), &st.session).1
    };
    trace!("shift tap right={right} -> chinese={} inline={}", st.chinese, st.session.is_inline_ascii());
    refresh_window(st);
    refresh_status(st);
    op
}

fn toggle_punct(st: &mut State) {
    st.full_width_punct = !st.full_width_punct;
    refresh_status(st);
}

/// Shift+Space or the moon cell: switches half/full-width shape.
fn toggle_shape(st: &mut State) {
    st.full_shape = !st.full_shape;
    trace!("shape -> {}", if st.full_shape { "full" } else { "half" });
    refresh_status(st);
}

/// Shift+Space outside a composition (Chinese mode only, as in Microsoft Wubi),
/// when the shape key is enabled.
fn is_shape_toggle(st: &State, vk: u16) -> bool {
    st.shape_key && vk == VK_SPACE && shift_down() && !st.session.is_composing()
}

/// Character that full-width shape converts for `vk` outside a composition:
/// space, digits and Caps Lock letters. Punctuation is handled with the other
/// punctuation; lowercase letters stay Wubi code letters.
fn shape_char(vk: u16) -> Option<char> {
    match vk {
        VK_SPACE if !shift_down() => Some(' '),
        VK_0..=VK_9 if !shift_down() => Some(vk as u8 as char),
        VK_NUMPAD0..=VK_NUMPAD9 => Some((b'0' + (vk - VK_NUMPAD0) as u8) as char),
        VK_A..=VK_Z if uppercase_letters() && !starts_inline_english() => Some(letter_char(vk)),
        _ => None,
    }
}

/// Opens the Windows emoji panel by sending Win+. to the focused window.
/// The status bar never takes the focus, so the panel inserts into the
/// document the user was typing in.
fn open_emoji_panel() {
    fn key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }
    let period = VIRTUAL_KEY(VK_OEM_PERIOD);
    let none = KEYBD_EVENT_FLAGS(0);
    let inputs = [
        key(VK_LWIN, none),
        key(period, none),
        key(period, KEYEVENTF_KEYUP),
        key(VK_LWIN, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    trace!("emoji panel: SendInput -> {sent}/{}", inputs.len());
}

/// Requests an edit session for `op`; returns whether one was requested.
/// The session refreshes the candidate window when it runs.
fn run_edit(
    state: &SharedState,
    context: &ITfContext,
    tid: u32,
    op: DocOp,
    flags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
) -> bool {
    if matches!(op, DocOp::None) {
        return false;
    }
    let es: ITfEditSession = EditSession {
        state: Arc::clone(state),
        context: context.clone(),
        op,
    }
    .into();
    let hr = unsafe { context.RequestEditSession(tid, &es, flags | TF_ES_READWRITE) };
    // Ok(0x40300) is TF_S_ASYNC: the session was queued.
    trace!("RequestEditSession -> {:?}", hr.as_ref().map(|h| h.0).map_err(|e| e.code()));
    hr.is_ok()
}

/// The cookie stored when advising the text edit sink failed.
const NO_COOKIE: u32 = u32::MAX;

/// Advises the text edit sink on `context`, replacing the previously watched
/// context. Compositions only start from key events, so watching the context
/// of the last consumed key covers every composition.
fn watch_context(state: &SharedState, context: &ITfContext) {
    let (old, sink) = {
        let mut st = lock(state);
        let watched = st.edit_sink.as_ref().map(|(watched, _)| watched.as_raw());
        if watched == Some(context.as_raw()) {
            return;
        }
        (st.edit_sink.take(), st.key_sink.clone())
    };
    unwatch(old);
    let Some(sink) = sink else {
        return;
    };
    let cookie = context
        .cast::<ITfSource>()
        .and_then(|source| unsafe { source.AdviseSink(&ITfTextEditSink::IID, &sink) });
    trace!("TextEditSink -> {:?}", cookie.as_ref().map_err(|e| e.code()));
    lock(state).edit_sink = Some((context.clone(), cookie.unwrap_or(NO_COOKIE)));
}

fn unwatch(watched: Option<(ITfContext, u32)>) {
    let Some((context, cookie)) = watched else {
        return;
    };
    if cookie == NO_COOKIE {
        return;
    }
    if let Ok(source) = context.cast::<ITfSource>() {
        unsafe {
            let _ = source.UnadviseSink(cookie);
        }
    }
}

/// Whether the selection certainly lies outside `composition`. Anything that
/// cannot be measured counts as inside, so a failed query never cancels.
fn caret_outside(context: &ITfContext, ec: u32, composition: &ITfRange) -> bool {
    unsafe {
        let mut selections: [TF_SELECTION; 1] = std::array::from_fn(|_| TF_SELECTION::default());
        let mut fetched = 0u32;
        if context.GetSelection(ec, 0, &mut selections, &mut fetched).is_err() || fetched == 0 {
            return false;
        }
        let Some(selection) = std::mem::ManuallyDrop::take(&mut selections[0].range) else {
            return false;
        };
        // The selection starts before the composition, or ends after it.
        let starts_before = composition
            .CompareStart(ec, &selection, TF_ANCHOR_START)
            .is_ok_and(|order| order > 0);
        let ends_after = composition
            .CompareEnd(ec, &selection, TF_ANCHOR_END)
            .is_ok_and(|order| order < 0);
        starts_before || ends_after
    }
}

/// True when the document does not take IME input: there is no focus
/// document, or it sets the KEYBOARD_DISABLED or EMPTYCONTEXT compartment
/// (e.g. password and read-only fields). Such keys go to the application.
fn input_disabled(state: &SharedState, pic: Option<&ITfContext>) -> bool {
    let context = match pic {
        Some(context) => context.clone(),
        None => {
            let Some(tm) = lock(state).thread_mgr.clone() else {
                return true;
            };
            match unsafe { tm.GetFocus().and_then(|doc| doc.GetTop()) } {
                Ok(context) => context,
                Err(_) => return true,
            }
        }
    };
    let Ok(mgr) = context.cast::<ITfCompartmentMgr>() else {
        return false;
    };
    [GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_EMPTYCONTEXT]
        .iter()
        .any(|guid| unsafe {
            mgr.GetCompartment(guid)
                .and_then(|compartment| compartment.GetValue())
                .ok()
                .and_then(|value| i32::try_from(&value).ok())
                .is_some_and(|value| value != 0)
        })
}

/// Status bar click, delivered by the window procedure on the TSF thread.
fn on_status_click(state: &Weak<Mutex<State>>, item: StatusItem) {
    let Some(state) = state.upgrade() else {
        return;
    };
    let (context, tid, op) = {
        let Ok(mut st) = state.try_lock() else {
            return;
        };
        let op = match item {
            StatusItem::Mode => toggle_mode(&mut st),
            StatusItem::Shape => {
                toggle_shape(&mut st);
                DocOp::None
            }
            StatusItem::Punct => {
                toggle_punct(&mut st);
                DocOp::None
            }
            StatusItem::Emoji if !st.emoji_button => return,
            StatusItem::Emoji => {
                drop(st);
                open_emoji_panel();
                return;
            }
            StatusItem::Settings => {
                drop(st);
                open_settings();
                return;
            }
        };
        (st.context.clone(), st.tid, op)
    };
    if let Some(context) = context {
        run_edit(&state, &context, tid, op, TF_ES_ASYNCDONTCARE);
    }
}

/// Starts `wubi-settings.exe` from the DLL's directory. Hosts that may not
/// start processes (AppContainer apps) simply get no window.
fn open_settings() {
    let Some(exe) = dll_dir().map(|dir| dir.join("wubi-settings.exe")) else {
        return;
    };
    let result = std::process::Command::new(&exe).spawn();
    trace!("open_settings {} -> {:?}", exe.display(), result.map(|child| child.id()));
}

fn refresh_status(st: &mut State) {
    if st.thread_focus {
        let chinese = st.chinese && !st.session.is_inline_ascii();
        let (full_shape, full_width_punct) = (st.full_shape, st.full_width_punct);
        let emoji = st.emoji_button;
        st.status_window.show(chinese, full_shape, full_width_punct, emoji);
    } else {
        st.status_window.hide();
    }
}

/// Applies the options saved by the settings app. Read on activation and
/// whenever the thread gets the focus, so a change takes effect when the user
/// returns to the application. `activating` also sets the default mode.
fn apply_config(st: &mut State, activating: bool) {
    let config = settings_store::load();
    let settings = config.settings();
    st.session.set_settings(settings);
    st.shape_key = config.shape_key;
    st.punct_key = config.punct_key;
    st.digit_punct = config.digit_punct;
    st.emoji_button = config.emoji_button;
    if activating {
        st.chinese = !config.default_english;
    }
}

/// Gives the session the mixed-input data once the background load is done.
/// A composition in progress keeps its current candidates until the next key.
fn attach_mix(st: &mut State) {
    if !st.session.has_mix() {
        if let Some(mix) = mix_if_ready() {
            st.session.set_mix(Some(mix));
        }
    }
}

/// Whether OnTestKeyDown should report that the IME will handle `vk`.
fn would_consume(st: &State, vk: u16) -> bool {
    if !st.chinese {
        return false;
    }
    let composing = st.session.is_composing();
    if st.session.is_inline_ascii() && matches!(vk, VK_A..=VK_Z | VK_0..=VK_9) {
        return true;
    }
    if is_shape_toggle(st, vk) {
        return true;
    }
    if st.full_shape && !composing && shape_char(vk).is_some() {
        return true;
    }
    if let Some(ch) = punct_char(vk, shift_down()) {
        return composing || full_width_for(st, ch) || st.full_shape;
    }
    match vk {
        VK_BACK | VK_SPACE | VK_RETURN | VK_ESCAPE | VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT => {
            composing
        }
        VK_0..=VK_9 if (1..=9).contains(&(vk - VK_0)) => {
            composing && (vk - VK_0) as usize <= st.session.candidates().len()
        }
        VK_A..=VK_Z if starts_inline_english() => true,
        // A Caps Lock letter is English: it only ends an open composition.
        VK_A..=VK_Z if uppercase_letters() => composing,
        VK_A..=VK_Y => true,
        VK_Z => composing || st.session.z_starts_pinyin(),
        _ => false,
    }
}

/// Feed `vk` into the session and translate the outcome into a document op.
fn process_key(st: &mut State, lex: &Lexicon, vk: u16) -> (bool, DocOp) {
    if !st.chinese {
        return (false, DocOp::None);
    }
    if st.session.is_inline_ascii() {
        let ch = match vk {
            VK_A..=VK_Z => Some(letter_char(vk)),
            VK_0..=VK_9 if !shift_down() => Some(vk as u8 as char),
            _ => punct_char(vk, shift_down()),
        };
        if let Some(ch) = ch {
            let out = st.session.push_ascii(ch);
            return outcome_to_op(out, &st.session);
        }
    }
    if is_shape_toggle(st, vk) {
        toggle_shape(st);
        return (true, DocOp::None);
    }
    if st.full_shape && !st.session.is_composing() {
        if let Some(ch) = shape_char(vk) {
            let text = full_shape(ch).to_string();
            return (true, DocOp::Commit { text, next: None });
        }
    }
    if let Some(ch) = punct_char(vk, shift_down()) {
        let full = full_width_for(st, ch);
        if !st.session.is_composing() && !full && !st.full_shape {
            return (false, DocOp::None);
        }
        // Punctuation first commits the selected candidate, as Space would.
        let mut text = st.session.take_selection().unwrap_or_default();
        if full {
            text.push_str(&st.punctuator.convert(ch));
        } else if st.full_shape {
            text.push(full_shape(ch));
        } else {
            text.push(ch);
        }
        return (true, DocOp::Commit { text, next: None });
    }
    match vk {
        VK_BACK => {
            let out = st.session.backspace(lex);
            outcome_to_op(out, &st.session)
        }
        VK_SPACE => {
            let out = st.session.space();
            outcome_to_op(out, &st.session)
        }
        VK_RETURN => {
            let out = st.session.enter();
            outcome_to_op(out, &st.session)
        }
        VK_ESCAPE => {
            let out = st.session.escape();
            outcome_to_op(out, &st.session)
        }
        VK_UP => {
            let out = st.session.move_selection(-1);
            (out.consumed, DocOp::None)
        }
        VK_DOWN => {
            let out = st.session.move_selection(1);
            (out.consumed, DocOp::None)
        }
        VK_PRIOR => {
            let out = st.session.page(-1);
            (out.consumed, DocOp::None)
        }
        VK_NEXT => {
            let out = st.session.page(1);
            (out.consumed, DocOp::None)
        }
        v if (0x31..=0x39).contains(&v) => {
            let out = st.session.digit((v - VK_0) as u32);
            outcome_to_op(out, &st.session)
        }
        v if (VK_A..=VK_Z).contains(&v) && starts_inline_english() => {
            let out = st.session.enter_inline_ascii(Some(v as u8 as char));
            outcome_to_op(out, &st.session)
        }
        v if (VK_A..=VK_Z).contains(&v) && uppercase_letters() => {
            match st.session.take_selection() {
                Some(mut text) => {
                    text.push(v as u8 as char);
                    (true, DocOp::Commit { text, next: None })
                }
                None => (false, DocOp::None),
            }
        }
        v if (VK_A..=VK_Z).contains(&v) => {
            let ch = (v as u8 + 32) as char;
            let out = st.session.type_letter(ch, lex);
            if !out.consumed {
                return (false, DocOp::None);
            }
            if let Some(commit) = out.commit {
                let next = if st.session.is_composing() {
                    Some(st.session.buffer().to_string())
                } else {
                    None
                };
                (true, DocOp::Commit { text: commit, next })
            } else if st.session.is_composing() {
                (
                    true,
                    DocOp::Update {
                        text: st.session.buffer().to_string(),
                    },
                )
            } else {
                (true, DocOp::None)
            }
        }
        _ => (false, DocOp::None),
    }
}

fn outcome_to_op(out: Outcome, session: &Session) -> (bool, DocOp) {
    if !out.consumed {
        return (false, DocOp::None);
    }
    if let Some(text) = out.commit {
        return (true, DocOp::Commit { text, next: None });
    }
    if out.cancelled {
        return (true, DocOp::Cancel);
    }
    if out.changed && session.is_composing() {
        return (
            true,
            DocOp::Update {
                text: session.buffer().to_string(),
            },
        );
    }
    (true, DocOp::None)
}

/// `1. 工作`, followed by the code hint when there is one (编码互查): the
/// pinyin of a Wubi word `1. 工作(gongzuo)`, the Wubi code of a pinyin word
/// `1. 工作(aawt)`.
fn candidate_label(index: usize, candidate: &Candidate, hint: Option<String>) -> String {
    match hint {
        Some(hint) => format!("{}. {}({hint})", index + 1, candidate.word),
        None => format!("{}. {}", index + 1, candidate.word),
    }
}

fn refresh_window(st: &mut State) {
    if st.session.is_composing() && !st.session.candidates().is_empty() {
        let items: Vec<String> = st
            .session
            .candidates()
            .iter()
            .enumerate()
            .map(|(index, candidate)| candidate_label(index, candidate, st.session.hint(candidate)))
            .collect();
        let selected = st.session.selected();
        let anchor = st.anchor;
        let code = st.session.buffer().to_string();
        st.candidate_window.show(&code, &items, selected, anchor);
    } else {
        st.candidate_window.hide();
        if !st.session.is_composing() {
            st.candidate_window.forget_side();
        }
    }
}

#[cfg(test)]
mod com_object_tests {
    use super::*;
    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::Win32::System::Com::IClassFactory;
    use windows::Win32::UI::TextServices::ITfCompositionSink;

    #[test]
    fn punctuation_keys_follow_the_us_layout() {
        assert_eq!(punct_char(0xBC, false), Some(','));
        assert_eq!(punct_char(0xBE, true), Some('>'));
        assert_eq!(punct_char(0xDE, true), Some('"'));
        assert_eq!(punct_char(0x31, true), Some('!'));
        assert_eq!(punct_char(0x36, true), Some('^'));
        assert_eq!(punct_char(0x31, false), None);
        assert_eq!(punct_char(0x41, false), None);
    }

    #[test]
    fn class_factory_is_a_com_object() {
        let factory: IClassFactory = ClassFactory.into();
        assert!(factory.cast::<IUnknown>().is_ok());
    }

    #[test]
    fn text_service_exposes_text_input_processor() {
        let service: IUnknown = TextService::new().into();
        let tip: ITfTextInputProcessor = service.cast().expect("QI ITfTextInputProcessor");
        let key: windows::core::Result<ITfKeyEventSink> = tip.cast();
        assert!(key.is_err(), "text service itself is not the key sink object");
    }

    #[test]
    fn event_sink_queries_both_sink_interfaces() {
        let state = TextService::new().state;
        let unknown: IUnknown = EventSink { state }.into();
        let key: ITfKeyEventSink = unknown.cast().expect("QI ITfKeyEventSink");
        let composition: ITfCompositionSink = key.cast().expect("QI ITfCompositionSink");
        assert!(composition.cast::<ITfCompositionSink>().is_ok());
        assert!(key.cast::<ITfTextEditSink>().is_ok(), "QI ITfTextEditSink");
        let unknown_iid = windows::core::GUID::from_u128(0x1111_1111_2222_3333_4444_5555_5555_5555);
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { unknown.query(&unknown_iid, &mut out) };
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out.is_null());
    }
}

/// Screen rectangle of the composition text, or of the caret when there is
/// no composition. A collapsed caret range measures zero width, so only the
/// height is required to be positive.
fn compute_anchor(context: &ITfContext, ec: u32, composition: Option<&ITfRange>) -> Option<RECT> {
    unsafe {
        let range = match composition {
            Some(range) => range.clone(),
            None => {
                let mut selections: [TF_SELECTION; 1] =
                    std::array::from_fn(|_| TF_SELECTION::default());
                let mut fetched = 0u32;
                context
                    .GetSelection(ec, 0, &mut selections, &mut fetched)
                    .ok()?;
                if fetched == 0 {
                    return None;
                }
                std::mem::ManuallyDrop::take(&mut selections[0].range)?
            }
        };
        let view = context.GetActiveView().ok()?;
        let mut rc = RECT::default();
        let mut clipped = BOOL(0);
        view.GetTextExt(ec, &range, &mut rc, &mut clipped).ok()?;
        (rc.bottom > rc.top).then_some(rc)
    }
}
