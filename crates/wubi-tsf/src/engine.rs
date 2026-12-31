//! TSF text service: key sink, composition edit sessions, and candidate UI.

use crate::candidate_window::{CandidateAction, EXPANDED_LIMIT};
use crate::fullscreen;
use crate::glossary::GlossStyle;
use crate::learn_sink;
use crate::learning_store;
use crate::lexicon::{dll_dir, lexicon, release_mix, snapshot, warm_mix};
use crate::service_query::ServiceBackend;
use crate::settings_store;
use crate::state::{lock, AssociationKey, SharedState, State};
use crate::status_window::StatusItem;
use crate::trace::trace;
use crate::ui_theme;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use windows::core::{implement, IUnknown, Interface, Ref, Result, BOOL};
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    ITfCompartmentMgr, ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
    ITfContextComposition, ITfEditRecord, ITfEditSession, ITfEditSession_Impl,
    ITfInsertAtSelection, ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfRange,
    ITfSource, ITfTextEditSink, ITfTextEditSink_Impl, ITfTextInputProcessor,
    ITfTextInputProcessor_Impl, ITfThreadFocusSink, ITfThreadFocusSink_Impl, ITfThreadMgr,
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START,
    TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_ES_ASYNCDONTCARE, TF_ES_READWRITE, TF_ES_SYNC,
    TF_IAS_QUERYONLY, TF_SELECTION, TF_SELECTIONSTYLE,
};
use wubi_ime_core::punct::{full_shape, has_full_width, Punctuator};
use wubi_ime_core::{Outcome, Session};
use wubi_lex::user_table_store::UserTableStore;
use wubi_lex::{AssociationIndex, Candidate, Lexicon};
use wubi_lex::learning::SourceType;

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
const VK_ADD: u16 = 0x6B;
const VK_SUBTRACT: u16 = 0x6D;
const VK_OEM_PLUS: u16 = 0xBB;
const VK_OEM_MINUS: u16 = 0xBD;
const VK_OEM_PERIOD: u16 = 0xBE;
/// Scan code of the right Shift key.
const RIGHT_SHIFT_SCAN: isize = 0x36;
/// A Shift held longer than this does not switch modes (librime ascii_composer).
const SHIFT_TAP: Duration = Duration::from_millis(500);
/// Personal English vocabulary is checked between compositions, never by
/// blocking the key handler on filesystem I/O.
const ENGLISH_REFRESH: Duration = Duration::from_secs(5);

/// What asked for a glossary translation: a key chord or a mouse click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlossaryTrigger {
    Key,
    Mouse,
}

/// Document-side work performed inside a TSF edit session.
#[derive(Clone, Debug)]
pub enum DocOp {
    None,
    /// Resolve a mouse selection only after TSF grants a document write lock.
    CandidateSelect {
        generation: u64,
        offset: usize,
    },
    /// Commit the English text of a displayed candidate's sense instead of the
    /// Chinese word. Validated again under the document write lock.
    GlossarySelect {
        index: usize,
        sense: usize,
        trigger: GlossaryTrigger,
        generation: Option<u64>,
        /// Keyboard selections have no popup generation to match, so the word
        /// captured on key-down must still be at the same displayed index.
        expected_word: Option<String>,
    },
    /// Replace the composition text with the typed code letters.
    Update {
        text: String,
    },
    /// Replace the composition text with `text` and end the composition;
    /// optionally start a new composition containing `next`.
    Commit {
        text: String,
        next: Option<String>,
    },
    /// Close only the document preedit; keep selected words in the popup.
    Stage,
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
        trace!(
            "Activate tid={tid} AdviseKeyEventSink={:?}",
            advised.as_ref().map_err(|e| e.code())
        );
        advised?;
        // A Chinese keyboard TIP starts in the open (Chinese input) state, as
        // SampleIME and Weasel do; TSF and CUAS treat a closed IME as English mode.
        let opened = set_keyboard_open(&tm, tid, Some(1));
        trace!("Activate OPENCLOSE=1 -> {:?}", opened.map_err(|e| e.code()));
        trace!(
            "Activate lexicon -> {:?}",
            lexicon().err().map(|e| e.to_string())
        );
        // Local Mix/English data stay unloaded while the lexicon service
        // handles queries; on service failure they are loaded lazily as the
        // local fallback.
        // Start the optional lexicon service off the activation/key path; the
        // bilingual path falls back to the embedded local copy until it is ready.
        if let Some(dir) = crate::lexicon::dll_dir() {
            std::thread::spawn(move || {
                let _ = wubi_lexd::client::ensure_started(&dir);
            });
        }
        let focus_cookie = tm
            .cast::<ITfSource>()
            .and_then(|source| unsafe { source.AdviseSink(&ITfThreadFocusSink::IID, &key_sink) });
        trace!(
            "Activate ThreadFocusSink={:?}",
            focus_cookie.as_ref().map_err(|e| e.code())
        );
        let focused = unsafe { tm.IsThreadFocus() }
            .map(|f| f.as_bool())
            .unwrap_or(false);
        let mut st = lock(&self.state);
        attach_tables(&mut st);
        learning_store::load(st.session.learning_mut());
        apply_config(&mut st, true);
        st.tid = tid;
        st.thread_mgr = Some(tm);
        st.key_sink = Some(key_sink);
        st.focus_cookie = focus_cookie.ok();
        st.thread_focus = focused;
        let weak = Arc::downgrade(&self.state);
        st.candidate_window
            .set_handler(Arc::new(move |generation, action| {
                on_candidate_action(&weak, generation, action);
            }));
        let weak = Arc::downgrade(&self.state);
        st.status_window
            .set_handler(Arc::new(move |item| on_status_click(&weak, item)));
        let weak = Arc::downgrade(&self.state);
        st.status_window.set_display_handler(Arc::new(move || {
            if let Some(state) = weak.upgrade() {
                if let Ok(mut st) = state.try_lock() {
                    refresh_status(&mut st);
                }
            }
        }));
        refresh_status(&mut st);
        drop(st);
        // The selection button lives in the TSF thread and probes metadata only.
        crate::ai::activate(Arc::clone(&self.state));
        Ok(())
    }

    fn Deactivate(&self) -> Result<()> {
        trace!("Deactivate");
        // Drop the popup, its timer and any pending translation first.
        crate::ai::deactivate();
        cancel_active_composition(&self.state);
        // Call back into TSF without holding the state lock: a sink may be
        // invoked synchronously and lock it.
        let (tm, tid, focus_cookie, edit_sink) = {
            let mut st = lock(&self.state);
            (
                st.thread_mgr.clone(),
                st.tid,
                st.focus_cookie.take(),
                st.edit_sink.take(),
            )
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
        // Take the learning snapshot under the lock, then do disk I/O after
        // releasing it so UI/AI threads never wait on file writes.
        let mut learning = {
            let mut st = lock(&self.state);
            if let Some(backend) = st.service_backend.take() {
                backend.close_async();
            }
            let mut old_session = std::mem::replace(
                &mut st.session,
                Session::new(wubi_ime_core::Settings::default()),
            );
            let learning = std::mem::take(old_session.learning_mut());
            st.key_sink = None;
            st.composition = None;
            st.range = None;
            st.context = None;
            st.thread_mgr = None;
            st.tid = 0;
            st.english_config = wubi_ime_core::config::Config::default();
            st.english_personal.clear();
            st.english_refresh_at = None;
            st.english_refresh = None;
            st.lexicon = None;
            st.mix = None;
            st.lexicon_generation = 0;
            st.service_backend = None;
            st.association_index = None;
            st.association_index_key = None;
            st.association_build = None;
            st.association_build_key = None;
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
            learning
        };
        learning_store::save(&mut learning);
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
        reset_association(&mut st);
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
                english: None,
                learn_word: None,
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
#[implement(
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfThreadFocusSink,
    ITfTextEditSink
)]
pub struct EventSink {
    pub state: SharedState,
}

impl ITfKeyEventSink_Impl for EventSink_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        trace!("OnSetFocus({})", fforeground.as_bool());
        if !fforeground.as_bool() {
            lock(&self.state).shift_pending = false;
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
            let mut st = lock(&self.state);
            st.shift_pending = false;
            reset_association(&mut st);
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (input disabled)");
            return Ok(BOOL(0));
        }
        if is_shift(vk) && watch_mintty_shift(&self.state) {
            return Ok(BOOL(0)); // Keep Shift available to the terminal.
        }
        if is_punct_toggle(vk) && lock(&self.state).punct_key {
            return Ok(BOOL(1));
        }
        if let Some(context) = _pic.as_ref() {
            if crate::ai::wants_key(&self.state, context, vk) {
                return Ok(BOOL(1));
            }
        }
        if {
            let st = lock(&self.state);
            glossary_key_target(&st, vk, ctrl_down(), shift_down(), alt_down(), win_down())
        }
        .is_some()
        {
            return Ok(BOOL(1));
        }
        if modifiers_down() {
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (modifier down)");
            return Ok(BOOL(0));
        }
        let mut st = lock(&self.state);
        attach_tables(&mut st);
        if st.lexicon.is_none() {
            trace!("OnTestKeyDown vk={vk:#x} -> 0 (no lexicon)");
            return Ok(BOOL(0));
        }
        refresh_association_index(&mut st);
        let eaten = would_consume(&st, vk);
        note_service_state(&mut st);
        if !eaten && !is_shift(vk) {
            reset_association(&mut st);
        }
        trace!(
            "OnTestKeyDown vk={vk:#x} pic={} -> {eaten}",
            !_pic.is_null()
        );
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
        Ok(BOOL((is_shift(vk) && shift_tap_ready(&st)) as i32))
    }

    fn OnKeyDown(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        // Some hosts (e.g. Chromium) call OnKeyDown without OnTestKeyDown.
        note_key_down(&self.state, vk, lparam);
        if input_disabled(&self.state, pic.as_ref()) {
            let mut st = lock(&self.state);
            st.shift_pending = false;
            reset_association(&mut st);
            return Ok(BOOL(0));
        }
        if is_shift(vk) && watch_mintty_shift(&self.state) {
            return Ok(BOOL(0)); // Keep Shift available to the terminal.
        }
        if is_punct_toggle(vk) && lock(&self.state).punct_key {
            toggle_punct(&mut lock(&self.state));
            return Ok(BOOL(1));
        }
        if let Some(context) = pic.as_ref() {
            if crate::ai::on_key(&self.state, context, vk) {
                return Ok(BOOL(1));
            }
        }
        let glossary_target = {
            let st = lock(&self.state);
            glossary_key_target(&st, vk, ctrl_down(), shift_down(), alt_down(), win_down())
                .and_then(|(index, sense)| {
                    glossary_word_at(&st, index).map(|word| (index, sense, word))
                })
        };
        if let Some((index, sense, expected_word)) = glossary_target {
            let Some(context) = pic.cloned() else {
                return Ok(BOOL(0));
            };
            let tid = {
                let mut st = lock(&self.state);
                st.context = Some(context.clone());
                st.tid
            };
            watch_context(&self.state, &context);
            let edited = run_edit(
                &self.state,
                &context,
                tid,
                DocOp::GlossarySelect {
                    index,
                    sense,
                    trigger: GlossaryTrigger::Key,
                    generation: None,
                    expected_word: Some(expected_word),
                },
                TF_ES_ASYNCDONTCARE,
            );
            if !edited {
                refresh_window(&mut lock(&self.state));
            }
            return Ok(BOOL(1));
        }
        if modifiers_down() {
            return Ok(BOOL(0));
        }
        let ctx = pic.cloned();
        refresh_english_before_composition(&self.state, vk);
        trace!("OnKeyDown vk={vk:#x} pic={}", ctx.is_some());
        let (consumed, op, tid, was_inline) = {
            let mut st = lock(&self.state);
            if let Some(context) = &ctx {
                st.context = Some(context.clone());
            }
            attach_tables(&mut st);
            refresh_association_index(&mut st);
            let Some(lex) = st.lexicon.clone() else {
                return Ok(BOOL(0));
            };
            let was_inline = st.session.is_inline_ascii();
            let (consumed, op) = process_key(&mut st, &lex, vk);
            note_service_state(&mut st);
            if consumed {
                // Invalidate mouse targets from the old query while a document
                // edit is pending. Expansion itself survives normal typing.
                st.candidate_window.hide();
            }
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
    fn OnKeyUp(&self, pic: Ref<'_, ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        let right = vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_RSHIFT.0
            || (lparam.0 >> 16) & 0xFF == RIGHT_SHIFT_SCAN;
        let (context, tid, op) = {
            let mut st = lock(&self.state);
            st.last_key = None;
            if !is_shift(vk) || !st.shift_pending {
                return Ok(BOOL(0));
            }
            let ready = shift_tap_ready(&st);
            st.shift_pending = false;
            if !ready {
                trace!("Shift held too long, no switch");
                return Ok(BOOL(0));
            }
            let op = match st.lexicon.clone() {
                Some(lex) => shift_tap(&mut st, right, &lex),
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
        refresh_window(&mut st);
        refresh_status(&mut st);
        Ok(())
    }

    fn OnKillThreadFocus(&self) -> Result<()> {
        let mut learning = {
            let mut st = lock(&self.state);
            st.thread_focus = false;
            reset_association(&mut st);
            st.candidate_window.hide();
            st.shift_pending = false;
            st.last_key = None;
            let learning = std::mem::take(st.session.learning_mut());
            refresh_status(&mut st);
            learning
        };
        // Pending answers belong to the document that just lost focus.
        crate::ai::cancel();
        // Merge other processes' counts into the saved snapshot outside the
        // lock, then publish them back into the session.
        learning_store::save(&mut learning);
        let mut st = lock(&self.state);
        st.session.learning_mut().merge(&learning);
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
        // Our own SetSelection also raises OnEndEdit.
        let (active, caret) = {
            let st = lock(&self.state);
            (st.range.clone(), st.association_caret.clone())
        };
        let Some(range) = active else {
            if caret.is_none_or(|end| caret_outside(context, ecreadonly, &end)) {
                reset_association(&mut lock(&self.state));
            }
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
        run_edit(
            &self.state,
            context,
            tid,
            DocOp::Cancel,
            TF_ES_ASYNCDONTCARE,
        );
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
    english: Option<String>,
    /// Original Chinese word of a glossary commit, which the English text in
    /// `Commit` no longer carries. `None` for every other edit session.
    learn_word: Option<String>,
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let result = self.apply(ec);
        if let Err(error) = &result {
            reset_association(&mut lock(&self.state));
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
            DocOp::CandidateSelect { generation, offset } => {
                let op = {
                    let mut st = lock(&self.state);
                    if !candidate_action_allowed(&st, *generation)
                        || st.context.as_ref().map(Interface::as_raw) != Some(self.context.as_raw())
                    {
                        return Ok(());
                    }
                    let op = state_candidate_selection(&mut st, *offset);
                    // A second queued click must not select from the next query.
                    st.candidate_window.hide();
                    op
                };
                let english = lock(&self.state).session.take_english_learning();
                EditSession {
                    state: Arc::clone(&self.state),
                    context: self.context.clone(),
                    english,
                    learn_word: None,
                    op,
                }
                .apply(ec)?;
                return Ok(());
            }
            DocOp::GlossarySelect {
                index,
                sense,
                trigger,
                generation,
                expected_word,
            } => {
                let (text, word) = {
                    let mut st = lock(&self.state);
                    if st.context.as_ref().map(Interface::as_raw) != Some(self.context.as_raw())
                        || !glossary_select_allowed(&st, *trigger, *generation)
                    {
                        return Ok(());
                    }
                    let Some(word) = glossary_word_at(&st, *index) else {
                        return Ok(());
                    };
                    if expected_word.as_deref().is_some_and(|expected| expected != word) {
                        return Ok(());
                    }
                    let Some(text) = glossary_translation(&st, &word, *sense) else {
                        return Ok(());
                    };
                    // Cancel the typed code (and any staged selection); the
                    // translation is what reaches the document. No association
                    // word and no separator is added.
                    let _ = st.session.take_raw();
                    st.candidate_window.hide();
                    (text, word)
                };
                EditSession {
                    state: Arc::clone(&self.state),
                    context: self.context.clone(),
                    english: None,
                    learn_word: Some(word),
                    op: DocOp::Commit { text, next: None },
                }
                .apply(ec)?;
                return Ok(());
            }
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
                let caret = unsafe { range.Clone() }
                    .ok()
                    .filter(|r| unsafe { r.Collapse(ec, TF_ANCHOR_END).is_ok() });
                let sensitive = crate::ai::sensitive_range(&self.context, ec, &range);
                let eligible = self.english.as_deref().is_some_and(|w| text.trim_end() == w)
                    && !sensitive;
                let (learning, learn) = {
                    let mut st = lock(&self.state);
                    if st.thread_focus
                        && st.chinese
                        && st.context.as_ref().map(Interface::as_raw) == Some(self.context.as_raw())
                    {
                        st.association_caret = caret;
                        let learning = self.english.clone().filter(|_| st.english_config.english_learn);
                        if is_chinese_word(text) {
                            association_commit_success(&mut st, text);
                        } else {
                            reset_association(&mut st);
                        }
                        if next.is_some() || st.session.is_composing() {
                            clear_association(&mut st);
                        }
                        let learn =
                            commit_learning(&st, text, self.learn_word.as_deref(), sensitive, true)
                                .map(|(path, word, source)| {
                                    (path, word, source, st.bi_learn_excluded.clone())
                                });
                        (learning, learn)
                    } else {
                        reset_association(&mut st);
                        (None, None)
                    }
                };
                // Enqueued after the state lock is released: the key path never
                // waits for the learning file.
                if let Some((path, word, source, excluded)) = learn {
                    learn_sink::record(&path, &word, source, &excluded);
                }
                if eligible {
                    if let (Some(store), Some(word)) =
                        (wubi_ime_core::config::EnglishStore::user(), learning)
                    {
                        std::thread::spawn(move || {
                            if let Err(error) = store.record(&word) {
                                trace!("English record -> {error}");
                            }
                        });
                    }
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
            DocOp::Stage | DocOp::Cancel => {
                // Detach before clearing: Notepad can terminate an empty
                // composition synchronously. Its callback must not reset the
                // staged session. The next letter or commit starts a new range.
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
        trace!(
            "anchor -> {:?}",
            anchor.map(|rc| (rc.left, rc.top, rc.right, rc.bottom))
        );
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
pub(crate) fn move_caret_to_end(context: &ITfContext, ec: u32, range: &ITfRange) {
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

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

fn alt_down() -> bool {
    unsafe { GetKeyState(VK_MENU.0 as i32) < 0 }
}

fn win_down() -> bool {
    unsafe { [VK_LWIN, VK_RWIN].iter().any(|key| GetKeyState(key.0 as i32) < 0) }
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

fn is_shift(vk: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LSHIFT, VK_RSHIFT};
    [VK_SHIFT.0, VK_LSHIFT.0, VK_RSHIFT.0].contains(&vk)
}

// Mintty may handle the release itself. Check just the focused UI thread's
// Shift state during a tap already observed by TSF, never a global hook.
fn watch_mintty_shift(state: &SharedState) -> bool {
    static MINTTY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*MINTTY.get_or_init(|| {
        std::env::current_exe().is_ok_and(|exe| {
            exe.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("mintty.exe"))
        })
    }) {
        return false;
    }
    let st = lock(state);
    if !st.shift_pending || st.session.is_composing() {
        return false;
    }
    let weak = Arc::downgrade(state);
    st.status_window.watch_shift_release(Arc::new(move || {
        let Some(state) = weak.upgrade() else {
            return false;
        };
        let Ok(mut st) = state.try_lock() else {
            return true;
        };
        check_mintty_shift(&mut st)
    }));
    true
}

fn check_mintty_shift(st: &mut State) -> bool {
    if !st.shift_pending {
        return false;
    } // Already handled by OnKeyUp or a chord.
    if !st.thread_focus || !shift_tap_ready(st) || modifiers_down() || st.session.is_composing() {
        st.shift_pending = false;
        st.last_key = None;
        return false;
    }
    if shift_down() {
        return true;
    }
    st.last_key = None;
    toggle_mode(st);
    false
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
    if is_shift(vk) && !modifiers_down() {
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
    st.shift_pending
        && st
            .shift_since
            .is_some_and(|since| since.elapsed() < SHIFT_TAP)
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
    reset_association(st);
    st.chinese = !st.chinese;
    trace!("mode -> {}", if st.chinese { "chinese" } else { "english" });
    let op = if st.chinese {
        DocOp::None
    } else {
        st.session
            .take_raw()
            .map_or(DocOp::None, |code| DocOp::Commit {
                text: code,
                next: None,
            })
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
    if st.session.mixed_raw_active() {
        // 中英文混输: a quick Shift tap commits the typed raw text and stays in
        // Chinese mode. Idle taps toggle above; chords never reach a tap.
        let op = st.session.take_raw().map_or(DocOp::None, |text| {
            DocOp::Commit {
                text,
                next: None,
            }
        });
        trace!("shift tap mixed raw -> chinese={} right={right}", st.chinese);
        refresh_window(st);
        refresh_status(st);
        return op;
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
    trace!(
        "shift tap right={right} -> chinese={} inline={}",
        st.chinese,
        st.session.is_inline_ascii()
    );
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
        english: lock(state).session.take_english_learning(),
        learn_word: None,
        op,
    }
    .into();
    let hr = unsafe { context.RequestEditSession(tid, &es, flags | TF_ES_READWRITE) };
    // Ok(0x40300) is TF_S_ASYNC: the session was queued.
    trace!(
        "RequestEditSession -> {:?}",
        hr.as_ref().map(|h| h.0).map_err(|e| e.code())
    );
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
    trace!(
        "TextEditSink -> {:?}",
        cookie.as_ref().map_err(|e| e.code())
    );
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
        if context
            .GetSelection(ec, 0, &mut selections, &mut fetched)
            .is_err()
            || fetched == 0
        {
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
pub(crate) fn input_disabled(state: &SharedState, pic: Option<&ITfContext>) -> bool {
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
    [
        GUID_COMPARTMENT_KEYBOARD_DISABLED,
        GUID_COMPARTMENT_EMPTYCONTEXT,
    ]
    .iter()
    .any(|guid| unsafe {
        mgr.GetCompartment(guid)
            .and_then(|compartment| compartment.GetValue())
            .ok()
            .and_then(|value| i32::try_from(&value).ok())
            .is_some_and(|value| value != 0)
    })
}

fn candidate_action_allowed(st: &State, generation: u64) -> bool {
    st.thread_focus
        && st.chinese
        && (st.session.is_composing() || !st.association_items.is_empty())
        && st.candidate_window.is_current(generation)
}

/// The word shown at `index` in the current popup: the expanded view uses its
/// own bound, the collapsed popup shows exactly the current keyboard page.
fn glossary_word_at(st: &State, index: usize) -> Option<String> {
    let limit = if st.candidate_window.is_expanded() {
        EXPANDED_LIMIT
    } else {
        st.session.candidates().len()
    };
    st.session
        .display_candidates(limit)
        .get(index)
        .map(|candidate| candidate.word.clone())
}

/// Every non-configuration precondition for committing a translation. The
/// configured switch differs by trigger, and a mouse click additionally has to
/// match the generation of the list it was drawn from.
fn glossary_select_allowed(
    st: &State,
    trigger: GlossaryTrigger,
    generation: Option<u64>,
) -> bool {
    st.thread_focus
        && st.chinese
        && (st.glossary.is_active() || st.bi_gloss_enabled)
        && st.session.is_composing()
        && st.association_items.is_empty()
        && !st.session.is_inline_ascii()
        && st.candidate_window.is_visible()
        && match trigger {
            GlossaryTrigger::Key => st.bi_gloss_ctrl,
            GlossaryTrigger::Mouse => {
                st.bi_gloss_mouse && generation.is_some_and(|g| candidate_action_allowed(st, g))
            }
        }
}

/// Pure Ctrl+digit decision, with the modifier state passed in so tests never
/// depend on the user's keyboard. Returns `(candidate index, sense)` only when
/// the popup is visible, the switch is on, the list has that entry, and the
/// dictionary really has that sense; otherwise the key is left alone.
fn glossary_key_target(
    st: &State,
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
    win: bool,
) -> Option<(usize, usize)> {
    if !ctrl || alt || win || !((VK_0 + 1)..=VK_9).contains(&vk) {
        return None;
    }
    if !glossary_select_allowed(st, GlossaryTrigger::Key, None) {
        return None;
    }
    let index = (vk - VK_0 - 1) as usize;
    let sense = usize::from(shift);
    let word = glossary_word_at(st, index)?;
    glossary_translation(st, &word, sense)?;
    Some((index, sense))
}

/// The English text to commit for a displayed candidate. An active `.mldict`
/// layer wins for any word it knows; otherwise, while bilingual display is on,
/// the embedded reverse glossary supplies the single word shown for a Chinese
/// candidate. Derived alternatives beyond the first are never hidden commits.
fn glossary_translation(st: &State, word: &str, sense: usize) -> Option<String> {
    if let Some(text) = st.glossary.translation(word, sense) {
        return Some(text);
    }
    if sense != 0 || !st.bi_gloss_enabled || !is_chinese_word(word) {
        return None;
    }
    if st.glossary.translation(word, 0).is_some() {
        return None;
    }
    crate::glossary::chinese_english_translation(word)
}

fn candidate_selection(session: &mut Session, offset: usize) -> DocOp {
    let out = session.select_candidate(offset);
    outcome_to_op(out, session).1
}

fn state_candidate_selection(st: &mut State, offset: usize) -> DocOp {
    if !st.association_items.is_empty() {
        association_selection(st, offset)
    } else {
        candidate_selection(&mut st.session, offset)
    }
}

/// Window callbacks never write the document directly. Selection is resolved
/// under a TSF edit lock; paging and expansion only refresh the popup.
fn on_candidate_action(state: &Weak<Mutex<State>>, generation: u64, action: CandidateAction) {
    let Some(state) = state.upgrade() else {
        return;
    };
    let (context, tid, op) = {
        let Ok(mut st) = state.try_lock() else {
            return;
        };
        if !candidate_action_allowed(&st, generation) {
            return;
        }
        match action {
            CandidateAction::Select(offset) => {
                let Some(context) = st.context.clone() else {
                    return;
                };
                (
                    context,
                    st.tid,
                    DocOp::CandidateSelect { generation, offset },
                )
            }
            CandidateAction::Gloss(index) => {
                // With the mouse switch off, a click on the definition stays a
                // no-op; it must never fall back to selecting the Chinese word.
                if !st.bi_gloss_mouse {
                    return;
                }
                let Some(context) = st.context.clone() else {
                    return;
                };
                (
                    context,
                    st.tid,
                    DocOp::GlossarySelect {
                        index,
                        sense: 0,
                        trigger: GlossaryTrigger::Mouse,
                        generation: Some(generation),
                        expected_word: None,
                    },
                )
            }
            CandidateAction::Page(direction) => {
                if !st.association_items.is_empty() {
                    association_page(&mut st, direction);
                } else {
                    st.session.page(direction);
                }
                refresh_window(&mut st);
                return;
            }
            CandidateAction::ToggleExpanded => {
                st.candidate_window.toggle_expanded();
                refresh_window(&mut st);
                return;
            }
            CandidateAction::Emoji => {
                drop(st);
                open_emoji_panel();
                return;
            }
        }
    };
    if !run_edit(&state, &context, tid, op, TF_ES_ASYNCDONTCARE) {
        // Nothing was mutated: keep the composition, but replace old mouse
        // targets so queued actions cannot reuse a failed selection request.
        refresh_window(&mut lock(&state));
    }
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
pub(crate) fn open_settings() {
    let Some(exe) = dll_dir().map(|dir| dir.join("wubi-settings.exe")) else {
        return;
    };
    let result = std::process::Command::new(&exe).spawn();
    trace!(
        "open_settings {} -> {:?}",
        exe.display(),
        result.map(|child| child.id())
    );
}

/// Whether the status bar belongs on screen: only for a focused thread, and
/// never over an exclusive Direct3D full-screen app.
fn status_visible(focused: bool, fullscreen: bool) -> bool {
    focused && !fullscreen
}

fn refresh_status(st: &mut State) {
    let focused = st.thread_focus;
    // Cached: the shell is asked at most once per probe interval, and this is
    // only a refresh of already-visible chrome, never a key or paint path.
    if status_visible(focused, fullscreen::suppress()) {
        let chinese = st.chinese && !st.session.is_inline_ascii();
        let (full_shape, full_width_punct) = (st.full_shape, st.full_width_punct);
        let emoji = st.emoji_button;
        st.status_window
            .show(chinese, full_shape, full_width_punct, emoji);
    } else {
        st.status_window.hide();
    }
}

/// Applies the options saved by the settings app. Read on activation and
/// whenever the thread gets the focus, so a change takes effect when the user
/// returns to the application. `activating` also sets the default mode.
fn apply_config(st: &mut State, activating: bool) {
    let mut config = settings_store::load();
    // Windows only: 中英文混输 enables the literal raw candidate policy in the
    // shared core. The macOS FFI never sets this derived flag and keeps its
    // behavior.
    config.english_mixed_raw = config.english_enabled;
    // The appearance is a user choice too; read it here, off every key and
    // paint path, so the popups pick it up with the rest of the options.
    ui_theme::refresh();
    let settings = config.settings();
    st.session.set_settings(settings);
    if let Some(store) = wubi_ime_core::config::EnglishStore::user() {
        match store.load() {
            Ok(personal) => st.english_personal = personal,
            Err(error) => trace!("English load -> {error}"),
        }
    }
    st.english_config = config.clone();
    st.session
        .configure_english(&st.english_config, &st.english_personal);
    st.english_refresh_at = Some(Instant::now());
    st.shape_key = config.shape_key;
    st.punct_key = config.punct_key;
    st.digit_punct = config.digit_punct;
    st.emoji_button = config.emoji_button;
    st.association_enabled = config.association;
    st.association_single = config.association_single;
    st.association_chain = config.association_chain;
    st.association_learn = config.association_learn;
    st.association_size = config.association_size.max(1) as usize;
    st.ai_enabled = config.ai_enabled;
    st.ai_translate_key = if config.ai_hotkey_enabled {
        config.ai_translate_key
    } else {
        0
    };
    // While the option is off, neither the registry paths nor the files are read.
    let (personal_path, industry_path, base_path) = if config.bi_gloss {
        (
            settings_store::bi_gloss_personal_path(),
            settings_store::bi_gloss_industry_path(),
            settings_store::bi_gloss_path(),
        )
    } else {
        (None, None, None)
    };
    st.glossary.apply_layers(
        config.bi_gloss,
        personal_path.as_deref(),
        industry_path.as_deref(),
        base_path.as_deref(),
        config.bi_gloss_order,
        [
            config.bi_gloss_personal_enable,
            config.bi_gloss_industry_enable,
            config.bi_gloss_base_enable,
        ],
    );
    st.bi_gloss_enabled = config.bi_gloss;
    // Stored separately from the display switch: with both off, showing
    // definitions changes no key and no mouse action.
    st.bi_gloss_ctrl = config.bi_gloss_ctrl;
    st.bi_gloss_mouse = config.bi_gloss_mouse;
    st.bi_gloss_style = GlossStyle::from_u32(config.bi_gloss_mode);
    st.candidate_show_ipa = config.candidate_show_ipa;
    st.candidate_window.set_style(
        config.candidate_font,
        config.candidate_font_size,
        config.candidate_layout == 1,
        config.candidate_expand == 1,
    );
    st.bi_learn_enable = config.bi_learn_enable;
    // While off, neither the registry path nor the learning file is read.
    st.bi_learn_path = if config.bi_learn_enable {
        settings_store::bi_learn_path()
    } else {
        None
    };
    st.bi_learn_excluded = if config.bi_learn_enable {
        settings_store::bi_learn_excluded_apps()
    } else {
        String::new()
    };
    if !st.association_enabled {
        clear_association(st);
    }
    if !st.session.settings().pinyin_mix && !st.association_enabled {
        st.mix = None;
        st.session.set_mix(None);
        release_mix();
    }
    refresh_association_index(st);
    if activating {
        st.chinese = !config.default_english;
    }
}

/// Gives the session the mixed-input data once the background load is done.
/// A composition in progress keeps its current candidates until the next key.
fn refresh_english_before_composition(state: &SharedState, vk: u16) {
    if !(VK_A..=VK_Z).contains(&vk) {
        return;
    }
    let Some(store) = wubi_ime_core::config::EnglishStore::user() else {
        return;
    };
    let should_load = {
        let mut st = lock(state);
        if !st.chinese || st.session.is_composing() || !st.english_config.english_enabled {
            return;
        }
        if let Some(result) = st
            .english_refresh
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok())
        {
            match result {
                Ok(words) if words != st.english_personal => {
                    let config = st.english_config.clone();
                    st.session.configure_english(&config, &words);
                    st.english_personal = words;
                }
                Ok(_) => {}
                Err(error) => trace!("English refresh -> {error}"),
            }
            st.english_refresh = None;
        }
        st.english_refresh.is_none()
            && st
                .english_refresh_at
                .is_none_or(|at| at.elapsed() >= ENGLISH_REFRESH)
    };
    if !should_load {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    {
        let mut st = lock(state);
        // A nested key dispatch may already have started the refresh.
        if st.english_refresh.is_some() {
            return;
        }
        st.english_refresh = Some(receiver);
        st.english_refresh_at = Some(Instant::now());
    }
    std::thread::spawn(move || {
        let _ = sender.send(store.load());
    });
}

fn ensure_service_backend(st: &mut State) {
    if st.service_backend.is_none() {
        let backend = Arc::new(ServiceBackend::new());
        st.service_backend = Some(Arc::clone(&backend));
        st.session.set_query_backend(Some(backend));
    }
}

/// Apply the local Mix loading/release policy after service health changes.
/// While the service is healthy, the local Mix is not needed; when the service
/// fails, warm it in the background and build the local association index as
/// fallback.
fn note_service_state(st: &mut State) {
    let Some(backend) = st.service_backend.as_ref() else {
        return;
    };
    if backend.failed() {
        let need_mix = st.session.settings().pinyin_mix || st.association_enabled;
        if need_mix && st.mix.is_none() {
            warm_mix();
        }
        refresh_association_index(st);
    } else if backend.healthy() && !st.session.is_composing() && st.mix.is_some() {
        st.mix = None;
        st.session.set_mix(None);
        release_mix();
    }
}

fn attach_tables(st: &mut State) {
    // Never swap lookup data while candidates from the old table are active.
    if st.session.is_composing() {
        return;
    }
    ensure_service_backend(st);
    match snapshot() {
        Ok((lex, mix, generation)) => {
            let changed = st
                .lexicon
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, &lex));
            st.lexicon = Some(lex);
            st.lexicon_generation = generation;
            if changed && st.association_store.is_none() {
                if let Some(appdata) = std::env::var_os("APPDATA") {
                    st.association_store = Some(
                        UserTableStore::new(
                            std::path::PathBuf::from(appdata)
                                .join("WubiIME")
                                .join("user_dict.yaml"),
                        )
                        .association_store(),
                    );
                }
            }
            let (healthy, failed) = st
                .service_backend
                .as_ref()
                .map(|backend| (backend.healthy(), backend.failed()))
                .unwrap_or((false, false));
            let pinyin_mix = st.session.settings().pinyin_mix;
            if healthy && !failed {
                if st.mix.is_some() {
                    st.mix = None;
                    st.session.set_mix(None);
                    release_mix();
                }
                return;
            }
            if failed {
                let need_mix = pinyin_mix || st.association_enabled;
                if need_mix {
                    let mix_changed = match (&st.mix, &mix) {
                        (None, None) => false,
                        (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
                        _ => true,
                    };
                    if mix_changed {
                        st.session.set_mix(mix.clone());
                        st.mix = mix;
                    }
                    if st.mix.is_none() {
                        warm_mix();
                    }
                } else {
                    if st.mix.is_some() {
                        st.mix = None;
                        st.session.set_mix(None);
                        release_mix();
                    }
                }
                return;
            }
            // Backend not attempted/healthy yet: accept an already-loaded
            // local Mix snapshot only as fallback data, never warm it here.
            let mix_changed = match (&st.mix, &mix) {
                (None, None) => false,
                (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
                _ => true,
            };
            if mix_changed {
                st.session.set_mix(mix.clone());
                st.mix = mix;
            }
        }
        Err(error) => {
            trace!("lexicon snapshot -> {error}");
            if st.lexicon.is_none() {
                st.lexicon = lexicon().ok();
            }
        }
    }
}

fn association_snapshot_key(st: &State) -> Option<AssociationKey> {
    let lex = st.lexicon.as_ref()?;
    Some((
        st.lexicon_generation,
        Arc::as_ptr(lex) as usize,
        st.mix.as_ref().map(|mix| Arc::as_ptr(mix) as usize),
    ))
}

/// Poll an in-flight association build and start one for the current paired
/// lexicon snapshot only when associations are enabled. Building is never done
/// on the key path; the previous index stays available until its replacement
/// is complete.
fn refresh_association_index(st: &mut State) {
    if st.service_backend.as_ref().is_some_and(|backend| !backend.failed()) {
        // The service-side association index is authoritative while the
        // service is available; avoid building another local Mix-derived index.
        st.association_index = None;
        st.association_index_key = None;
        st.association_build = None;
        st.association_build_key = None;
        return;
    }
    if let Some(receiver) = st.association_build.as_ref() {
        match receiver.try_recv() {
            Ok((key, index)) => {
                st.association_build = None;
                st.association_build_key = None;
                if st.association_enabled && association_snapshot_key(st) == Some(key) {
                    st.association_index = Some(index);
                    st.association_index_key = Some(key);
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                st.association_build = None;
                st.association_build_key = None;
            }
        }
    }
    if !st.association_enabled {
        st.association_index = None;
        st.association_index_key = None;
        st.association_build = None;
        st.association_build_key = None;
        return;
    }
    let Some(key) = association_snapshot_key(st) else {
        return;
    };
    if st.association_index_key == Some(key)
        || st.association_build_key == Some(key)
        || st.association_build.is_some()
    {
        return;
    }
    let lex = st.lexicon.clone().expect("association key requires lexicon");
    let mix = st.mix.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    st.association_build = Some(receiver);
    st.association_build_key = Some(key);
    if let Err(error) = std::thread::Builder::new()
        .name("wubi-association".into())
        .spawn(move || {
            let index = Arc::new(AssociationIndex::new(
                &lex,
                mix.as_ref().map(|mix| &mix.pinyin),
            ));
            let _ = sender.send((key, index));
        })
    {
        st.association_build = None;
        st.association_build_key = None;
        trace!("association build spawn -> {error}");
    }
}

/// Paging aliases precede punctuation only for a multi-page candidate list.
/// The key sinks have already passed Ctrl/Alt/Win shortcuts through.
fn paging_key(session: &Session, vk: u16) -> u16 {
    if !session.has_multiple_pages() {
        return vk;
    }
    match vk {
        VK_OEM_PLUS | VK_ADD => VK_NEXT, // both '=' and Shift+'='
        VK_SUBTRACT => VK_PRIOR,
        VK_OEM_MINUS if !shift_down() => VK_PRIOR, // keep '_' as punctuation
        _ => vk,
    }
}

/// Whether OnTestKeyDown should report that the IME will handle `vk`.
fn would_consume(st: &State, vk: u16) -> bool {
    if !st.chinese {
        return false;
    }
    if !st.association_items.is_empty() {
        if association_key(st, vk) {
            return true;
        }
    }
    let vk = paging_key(&st.session, vk);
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
        VK_Z => composing
            || st.session.mixed_raw_active()
            || st.session.z_starts_pinyin()
            || (st.english_config.english_enabled
                && (st.english_config.english_raw || st.english_config.english_candidates)),
        _ => false,
    }
}

/// Feed `vk` into the session and translate the outcome into a document op.
fn process_key(st: &mut State, lex: &Lexicon, vk: u16) -> (bool, DocOp) {
    if !st.chinese {
        return (false, DocOp::None);
    }
    if !st.association_items.is_empty() && association_key(st, vk) {
        match vk {
            VK_ESCAPE | VK_SPACE => {
                reset_association(st);
                return (true, DocOp::None);
            }
            VK_UP => {
                association_move(st, -1);
                return (true, DocOp::None);
            }
            VK_DOWN => {
                association_move(st, 1);
                return (true, DocOp::None);
            }
            VK_PRIOR | VK_SUBTRACT | VK_OEM_MINUS => {
                association_page(st, -1);
                return (true, DocOp::None);
            }
            VK_NEXT | VK_ADD | VK_OEM_PLUS => {
                association_page(st, 1);
                return (true, DocOp::None);
            }
            v if (0x31..=0x39).contains(&v) => {
                return (true, association_selection(st, (v - VK_0 - 1) as usize))
            }
            VK_A..=VK_Z => clear_association(st),
            _ => unreachable!(),
        }
    } else if !(VK_A..=VK_Z).contains(&vk) && !st.session.is_composing() && !is_shift(vk) {
        reset_association(st);
    }
    let vk = paging_key(&st.session, vk);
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
        if session.buffer().is_empty() && !session.staged_text().is_empty() {
            return (true, DocOp::Stage);
        }
        return (
            true,
            DocOp::Update {
                text: session.buffer().to_string(),
            },
        );
    }
    (true, DocOp::None)
}

fn association_key(st: &State, vk: u16) -> bool {
    matches!(
        vk,
        VK_SPACE | VK_ESCAPE | VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_A..=VK_Z
    ) || (st.association_items.len() > st.association_size
        && (matches!(vk, VK_ADD | VK_SUBTRACT | VK_OEM_PLUS)
            || (vk == VK_OEM_MINUS && !shift_down())))
        || ((VK_0 + 1)..=VK_9).contains(&vk)
            && !shift_down()
            && (vk - VK_0) as usize <= st.association_size
            && st.association_page * st.association_size + (vk - VK_0) as usize
                <= st.association_items.len()
}

fn reset_association(st: &mut State) {
    if !st.association_items.is_empty() {
        st.candidate_window.hide();
    }
    clear_association(st);
    st.association_committing = false;
    st.association_prefix = None;
    st.association_context.clear();
    st.association_caret = None;
}

fn clear_association(st: &mut State) {
    st.association_items.clear();
    st.association_selected = 0;
    st.association_page = 0;
}

fn association_move(st: &mut State, delta: isize) {
    if st.association_items.is_empty() {
        return;
    }
    let len = st.association_items.len() as isize;
    st.association_selected = (st.association_selected as isize + delta).rem_euclid(len) as usize;
    st.association_page = st.association_selected / st.association_size;
}

fn association_page(st: &mut State, delta: i32) {
    if st.association_items.is_empty() {
        return;
    }
    let pages = st.association_items.len().div_ceil(st.association_size) as i32;
    st.association_page = (st.association_page as i32 + delta).rem_euclid(pages) as usize;
    st.association_selected = st.association_page * st.association_size;
}

fn association_selection(st: &mut State, offset: usize) -> DocOp {
    let index = st.association_page * st.association_size + offset;
    let Some(text) = st.association_items.get(index).cloned() else {
        return DocOp::None;
    };
    st.association_committing = true;
    clear_association(st);
    DocOp::Commit { text, next: None }
}

fn is_chinese_word(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            matches!(c,
        '\u{3007}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{3347f}')
        })
}

/// What one successful commit may add to the local P6 learning record.
/// `sensitive` is the fail-closed input-scope result (unknown counts as
/// sensitive, so no password or unidentified field is ever recorded) and
/// `same_context` says the document is still the one that was composed in.
/// The decision is pure so tests never need a live text store.
fn commit_learning(
    st: &State,
    text: &str,
    learn_word: Option<&str>,
    sensitive: bool,
    same_context: bool,
) -> Option<(std::path::PathBuf, String, SourceType)> {
    if sensitive || !same_context || !st.thread_focus || !st.bi_learn_enable {
        return None;
    }
    let path = st.bi_learn_path.clone()?;
    let (word, source) = match learn_word {
        // A glossary commit typed English; the original Chinese candidate is
        // the word being learned.
        Some(word) => (word, SourceType::Gloss),
        None if is_chinese_word(text) => (text, SourceType::Candidate),
        // English, digits and punctuation are not candidate words.
        None => return None,
    };
    Some((path, word.to_string(), source))
}

/// Called only after EndComposition succeeds, so failed/read-only edits neither
/// learn nor expose document text through association suggestions.
fn association_commit_success(st: &mut State, word: &str) {
    refresh_association_index(st);
    let from_association = std::mem::take(&mut st.association_committing);
    if !st.association_enabled || !is_chinese_word(word) {
        reset_association(st);
        return;
    }
    if st.association_learn {
        if let (Some(previous), Some(store)) = (
            st.association_prefix.as_deref(),
            st.association_store.as_ref(),
        ) {
            if let Err(error) = store.record(previous, word) {
                trace!("association record -> {error}");
            }
        }
    }
    st.association_prefix = Some(word.to_string());
    if !from_association || st.association_context.len() > 128 {
        st.association_context.clear();
    }
    st.association_context.push_str(word);
    if (from_association && !st.association_chain)
        || (!st.association_single && st.association_context.chars().count() == 1)
    {
        clear_association(st);
        return;
    }
    let limit = st.association_size * 10;
    let mut items = st
        .association_store
        .as_ref()
        .filter(|_| st.association_learn)
        .and_then(|store| store.suggest(word, limit).ok())
        .unwrap_or_default();
    let backend = st
        .service_backend
        .as_ref()
        .filter(|backend| !backend.failed())
        .cloned();
    let service_used = if let Some(backend) = backend.as_ref() {
        let mut service_items = Vec::new();
        let mut prefixes = vec![st.association_context.as_str(), word];
        if prefixes[0] == prefixes[1] {
            prefixes.pop();
        }
        let mut service_ok = true;
        for prefix in prefixes {
            let Some(hits) = backend.associate(prefix, st.association_single, limit) else {
                service_ok = false;
                break;
            };
            for suffix in hits {
                if service_items.len() >= limit {
                    break;
                }
                if !service_items.iter().any(|item| item == &suffix) {
                    service_items.push(suffix);
                }
            }
        }
        if service_ok {
            for suffix in service_items {
                if items.len() >= limit {
                    break;
                }
                if !items.iter().any(|item| item == &suffix) {
                    items.push(suffix);
                }
            }
            true
        } else {
            false
        }
    } else {
        false
    };
    if !service_used {
        if let Some(index) = &st.association_index {
            for prefix in [st.association_context.as_str(), word] {
                for suffix in index.suggest(prefix, st.association_single, limit) {
                    if items.len() >= limit {
                        break;
                    }
                    if !items.iter().any(|item| item == suffix) {
                        items.push(suffix.to_string());
                    }
                }
                if prefix == word {
                    break;
                }
            }
        } else if backend.is_some() {
            warm_mix();
            refresh_association_index(st);
        }
    }
    st.association_items = items;
    st.association_selected = 0;
    st.association_page = 0;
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

/// Keep staged selections visible even between syllables, when there are no
/// active candidates. Staged text stays in this popup until the final commit;
/// document Update operations continue to contain only the active raw letters.
fn candidate_view(session: &Session) -> Option<(String, Vec<String>, usize)> {
    candidate_view_limit(session, session.candidates().len())
}

fn candidate_view_limit(session: &Session, limit: usize) -> Option<(String, Vec<String>, usize)> {
    if !session.is_composing()
        || (session.candidates().is_empty() && session.staged_text().is_empty())
    {
        return None;
    }
    let items = session
        .display_candidates(limit)
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            if session.candidate_is_original(index) {
                format!("{}. {}（原文）", index + 1, candidate.word)
            } else {
                candidate_label(index, candidate, session.hint(candidate))
            }
        })
        .collect();
    Some((session.candidate_text(), items, session.selected()))
}

fn refresh_window(st: &mut State) {
    if st.thread_focus && !st.association_items.is_empty() {
        let start = st.association_page * st.association_size;
        let items: Vec<_> = st
            .association_items
            .iter()
            .skip(start)
            .take(st.association_size)
            .enumerate()
            .map(|(i, word)| format!("{}. {}", i + 1, word))
            .collect();
        let selected = st
            .association_selected
            .saturating_sub(start)
            .min(items.len().saturating_sub(1));
        st.candidate_window.show_grouped(
            "联想",
            &items,
            selected,
            st.anchor,
            vec![false; items.len()],
        );
        return;
    }
    let expanded = st.candidate_window.is_expanded();
    let view = if !st.thread_focus {
        None
    } else if expanded {
        candidate_view_limit(&st.session, EXPANDED_LIMIT)
    } else {
        candidate_view(&st.session)
    };
    if let Some((code, items, selected)) = view {
        let anchor = st.anchor;
        let groups = (0..items.len())
            .map(|i| st.session.candidate_group_start(i))
            .collect();
        // Annotations only decorate the ordinary candidate view. Order,
        // selection and paging stay in the unchanged item list; a missing
        // definition is an empty string. English candidates use the embedded
        // English glossary while the bilingual display switch is on, even
        // when no .mldict layer is configured.
        let limit = if expanded {
            EXPANDED_LIMIT
        } else {
            st.session.candidates().len()
        };
        let words: Vec<String> = st
            .session
            .display_candidates(limit)
            .iter()
            .map(|candidate| candidate.word.clone())
            .collect();
        let english: Vec<bool> = st
            .session
            .display_candidates(limit)
            .iter()
            .map(|candidate| candidate.is_english())
            .collect();
        if st.glossary.is_active() || st.bi_gloss_enabled {
            let mut annotations = if st.glossary.is_active() {
                st.glossary.annotations_styled_with_ipa(
                    &words,
                    st.bi_gloss_style,
                    st.candidate_show_ipa,
                )
            } else {
                vec![String::new(); words.len()]
            };
            if st.bi_gloss_enabled {
                annotations = crate::glossary::bilingual_annotations_with_ipa(
                    &words,
                    &english,
                    &annotations,
                    st.bi_gloss_style,
                    st.candidate_show_ipa,
                );
            }
            if st.glossary.is_active() || annotations.iter().any(|note| !note.is_empty()) {
                st.candidate_window.show_grouped_with_annotations(
                    &code, &items, selected, anchor, groups, annotations,
                );
            } else {
                st.candidate_window
                    .show_grouped(&code, &items, selected, anchor, groups);
            }
        } else {
            st.candidate_window
                .show_grouped(&code, &items, selected, anchor, groups);
        }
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
    fn status_bar_yields_to_focus_and_fullscreen_games() {
        assert!(status_visible(true, false));
        assert!(
            !status_visible(true, true),
            "no chrome over a D3D full-screen app"
        );
        assert!(!status_visible(false, false));
        assert!(!status_visible(false, true));
    }

    #[test]
    fn popup_theme_registry_name_matches_core_config() {
        assert_eq!(
            ui_theme::THEME_VALUE,
            wubi_ime_core::config::SETTINGS_THEME
        );
    }

    #[test]
    fn expanded_pointer_selection_preserves_hints_staging_and_keyboard_pages() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("wq", 1, "你"), ("wq", 2, "您")]))
            .unwrap();
        let mut s = Session::new(wubi_ime_core::Settings {
            max_candidates: 1,
            ..wubi_ime_core::Settings::default()
        });
        s.set_mix(Some(Arc::new(wubi_ime_core::Mix {
            pinyin: wubi_lex::PinyinLexicon::from_words(&[("ni", "你"), ("ni", "尼")]),
            codes: wubi_lex::ReverseIndex::new(&lex),
        })));
        for ch in "ni".chars() {
            s.type_letter(ch, &lex);
        }
        assert_eq!(candidate_view(&s).unwrap().1, ["1. 你(wq)"]);
        assert_eq!(
            candidate_view_limit(&s, EXPANDED_LIMIT).unwrap().1,
            ["1. 你(wq)", "2. 尼"]
        );
        assert!(matches!(candidate_selection(&mut s, 1), DocOp::Stage));
        assert_eq!(candidate_view(&s).unwrap().0, "尼");
        assert_eq!(s.learning().count("尼"), 0);
        let out = s.space();
        assert!(
            matches!(outcome_to_op(out, &s).1, DocOp::Commit { text, next: None } if text == "尼")
        );
        assert_eq!(s.learning().count("尼"), 1);
        assert!(matches!(candidate_selection(&mut s, 0), DocOp::None));

        for ch in "wq".chars() {
            s.type_letter(ch, &lex);
        }
        s.page(1);
        assert_eq!(candidate_view(&s).unwrap().1[0], "1. 您");
        assert!(
            matches!(candidate_selection(&mut s, 0), DocOp::Commit { text, next: None } if text == "您")
        );
    }

    #[test]
    fn candidate_actions_require_current_visible_focused_composition() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("a", 1, "工")])).unwrap();
        let mut st = State::new();
        st.session.type_letter('a', &lex);
        st.candidate_window.show("a", &["1. 工".into()], 0, None);
        // First show uses generation 1.
        assert!(!candidate_action_allowed(&st, 1));
        st.thread_focus = true;
        assert!(candidate_action_allowed(&st, 1));
        assert!(!candidate_action_allowed(&st, 0));
        st.chinese = false;
        assert!(!candidate_action_allowed(&st, 1));
        st.chinese = true;
        st.thread_focus = false;
        // A delayed edit completion must not redisplay an unfocused popup.
        refresh_window(&mut st);
        assert!(!st.candidate_window.is_current(1));
        assert!(!candidate_action_allowed(&st, 1));
        assert!(st.session.is_composing());
        st.thread_focus = true;
        refresh_window(&mut st);
        assert!(candidate_action_allowed(&st, 3));
    }

    #[test]
    fn glossary_annotations_align_with_candidates_and_never_touch_the_plain_view() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aa", 1, "工作"),
            ("aa", 2, "工伤"),
            ("aa", 3, "工"),
        ]))
        .unwrap();
        let path = crate::glossary::write_dictionary(
            "engine",
            &[
                ("工作", "n.", "work"),
                ("工伤", "", "injury"),
            ],
        );
        let mut st = State::new();
        st.thread_focus = true;
        st.glossary.apply(true, Some(&path));
        for letter in "aa".chars() {
            st.session.type_letter(letter, &lex);
        }
        refresh_window(&mut st);
        let (items, visible) = st.candidate_window.shown_items();
        let notes = st.candidate_window.shown_annotations();
        assert!(visible);
        assert_eq!(items, ["1. 工作", "2. 工伤", "3. 工"]);
        assert_eq!(notes.len(), items.len());
        assert_eq!(notes, ["n. work", "injury", ""]);

        // The association page keeps its old, annotation-free presentation.
        st.association_items = vec!["工人".into()];
        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        assert_eq!(st.candidate_window.shown_items().0, ["1. 工人"]);
        st.association_items.clear();

        // Turning the option off drops the dictionary and the annotations;
        // the candidate list itself is unchanged.
        st.glossary.apply(false, Some(&path));
        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        assert_eq!(st.candidate_window.shown_items().0, items);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn glossary_style_switch_changes_annotations_and_off_hides_them() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("aa", 1, "工作")])).unwrap();
        let path = crate::glossary::write_dictionary_with_fields(
            "engine-style",
            &[(
                "工作", "work", "n.", "gōngzuò", "awu", "/ɡɒn/", "I work",
            )],
        );
        let mut st = State::new();
        assert_eq!(st.bi_gloss_style, GlossStyle::Concise);
        st.thread_focus = true;
        st.glossary.apply(true, Some(&path));
        for letter in "aa".chars() {
            st.session.type_letter(letter, &lex);
        }
        for (style, expected) in [
            (GlossStyle::Concise, "n. work"),
            (GlossStyle::Standard, "gōngzuò work"),
            (
                GlossStyle::Detailed,
                "gōngzuò · n. work · /ɡɒn/ · I work",
            ),
            (GlossStyle::Coding, "awu gōngzuò"),
        ] {
            st.bi_gloss_style = style;
            refresh_window(&mut st);
            assert_eq!(
                st.candidate_window.shown_annotations(),
                [expected],
                "{style:?}"
            );
            assert_eq!(
                st.candidate_window.shown_items().0,
                ["1. 工作"],
                "the style must not change candidates"
            );
        }

        st.glossary.apply(false, Some(&path));
        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        assert_eq!(st.candidate_window.shown_items().0, ["1. 工作"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn english_candidate_annotations_follow_the_bilingual_display_switch_and_style() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("aa", 1, "工作")])).unwrap();
        let mut config = wubi_ime_core::config::Config::default();
        config.english_mode = 2;
        config.english_raw = false;
        config.english_candidates = true;
        let mut st = State::new();
        st.thread_focus = true;
        st.session.configure_english(&config, &[]);
        for letter in "compu".chars() {
            st.session.type_letter(letter, &lex);
        }

        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        let items = st.candidate_window.shown_items().0;
        assert!(items[0].contains("computer"), "{items:?}");

        st.bi_gloss_enabled = true;
        st.bi_gloss_style = GlossStyle::Concise;
        refresh_window(&mut st);
        let annotations = st.candidate_window.shown_annotations();
        assert_eq!(annotations.len(), items.len());
        assert_eq!(annotations[0], "/kəmˈpjutɚ/ · n. 电脑");
        assert_eq!(st.candidate_window.shown_items().0, items);

        st.bi_gloss_style = GlossStyle::Detailed;
        refresh_window(&mut st);
        let detailed = st.candidate_window.shown_annotations();
        assert_eq!(detailed[0], "/kəmˈpjutɚ/ · n. 电脑");
        assert!(detailed[0].contains('/'), "{detailed:?}");

        st.bi_gloss_enabled = false;
        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        assert_eq!(st.candidate_window.shown_items().0, items);
    }

    #[test]
    fn chinese_candidates_use_embedded_reverse_annotations_and_mldict_overrides() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aa", 1, "工作"),
            ("aa", 2, "电脑"),
            ("aa", 3, "你好"),
        ]))
        .unwrap();
        let mut st = State::new();
        st.thread_focus = true;
        for letter in "aa".chars() {
            st.session.type_letter(letter, &lex);
        }
        refresh_window(&mut st);
        let items = st.candidate_window.shown_items().0;
        assert_eq!(items, ["1. 工作", "2. 电脑", "3. 你好"]);
        assert!(st.candidate_window.shown_annotations().is_empty());

        st.bi_gloss_enabled = true;
        st.bi_gloss_style = GlossStyle::Concise;
        refresh_window(&mut st);
        assert_eq!(
            st.candidate_window.shown_annotations(),
            [
                "n. work · /ˈwɝk/",
                "n. computer · /kəmˈpjutɚ/",
                "int. hello · /həˈloʊ/",
            ]
        );
        assert_eq!(st.candidate_window.shown_items().0, items);

        st.bi_gloss_style = GlossStyle::Detailed;
        refresh_window(&mut st);
        assert_eq!(
            st.candidate_window.shown_annotations(),
            [
                "n. work · /ˈwɝk/",
                "n. computer · /kəmˈpjutɚ/",
                "int. hello · /həˈloʊ/",
            ]
        );

        st.bi_gloss_style = GlossStyle::Concise;
        let path = crate::glossary::write_dictionary(
            "engine-reverse",
            &[("工作", "n.", "dictionary work")],
        );
        st.glossary.apply(true, Some(&path));
        refresh_window(&mut st);
        assert_eq!(
            st.candidate_window.shown_annotations(),
            [
                "n. dictionary work",
                "n. computer · /kəmˈpjutɚ/",
                "int. hello · /həˈloʊ/",
            ]
        );
        assert_eq!(
            glossary_translation(&st, "工作", 0).as_deref(),
            Some("dictionary work")
        );
        assert_eq!(
            glossary_translation(&st, "电脑", 0).as_deref(),
            Some("computer")
        );
        st.glossary.apply(false, Some(&path));
        let _ = std::fs::remove_file(path);

        st.bi_gloss_enabled = false;
        refresh_window(&mut st);
        assert!(st.candidate_window.shown_annotations().is_empty());
        assert_eq!(st.candidate_window.shown_items().0, items);
    }

    #[test]
    fn builtin_reverse_annotations_allow_ctrl_and_mouse_commits_without_mldict() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aa", 1, "工作"),
            ("aa", 2, "电脑"),
        ]))
        .unwrap();
        let mut st = State::new();
        st.thread_focus = true;
        st.bi_gloss_ctrl = true;
        st.bi_gloss_mouse = true;
        for letter in "aa".chars() {
            st.session.type_letter(letter, &lex);
        }
        refresh_window(&mut st);
        assert!(!glossary_select_allowed(&st, GlossaryTrigger::Key, None));

        st.bi_gloss_enabled = true;
        refresh_window(&mut st);
        assert!(glossary_select_allowed(&st, GlossaryTrigger::Key, None));
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            Some((0, 0))
        );
        assert_eq!(
            glossary_key_target(&st, VK_0 + 2, true, false, false, false),
            Some((1, 0))
        );
        assert_eq!(glossary_translation(&st, "工作", 0).as_deref(), Some("work"));
        assert_eq!(
            glossary_translation(&st, "电脑", 0).as_deref(),
            Some("computer")
        );
        // Only the displayed first word is committed; derived alternatives are
        // not hidden second senses.
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, true, false, false),
            None
        );
        assert_eq!(glossary_translation(&st, "工作", 1), None);

        let generation = (0..64)
            .find(|&generation| st.candidate_window.is_current(generation))
            .expect("visible generation");
        assert!(glossary_select_allowed(
            &st,
            GlossaryTrigger::Mouse,
            Some(generation)
        ));
        st.bi_gloss_enabled = false;
        assert!(!glossary_select_allowed(&st, GlossaryTrigger::Key, None));
        assert!(!glossary_select_allowed(
            &st,
            GlossaryTrigger::Mouse,
            Some(generation)
        ));
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            None
        );
        assert_eq!(glossary_translation(&st, "工作", 0), None);
    }

    #[test]
    fn ctrl_digits_choose_translations_only_while_every_condition_holds() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aa", 1, "工作"),
            ("aa", 2, "工伤"),
        ]))
        .unwrap();
        let path = crate::glossary::write_dictionary(
            "engine-select",
            &[("工作", "n.", "work"), ("工作", "v.", "do work")],
        );
        let mut st = State::new();
        st.thread_focus = true;
        st.glossary.apply(true, Some(&path));
        st.bi_gloss_ctrl = true;
        for letter in "aa".chars() {
            st.session.type_letter(letter, &lex);
        }
        refresh_window(&mut st);
        assert!(st.candidate_window.is_visible());

        // Ctrl+1 takes the first sense; Ctrl+Shift+1 takes the second.
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            Some((0, 0))
        );
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, true, false, false),
            Some((0, 1))
        );
        assert_eq!(st.glossary.translation("工作", 1).as_deref(), Some("do work"));
        // A candidate without an entry, and an index past the page, pass through.
        assert_eq!(
            glossary_key_target(&st, VK_0 + 2, true, false, false, false),
            None
        );
        assert_eq!(
            glossary_key_target(&st, VK_0 + 9, true, false, false, false),
            None
        );
        // Alt, Win, and no Ctrl are shortcuts or plain input, never this chord.
        for (ctrl, alt, win) in [(true, true, false), (true, false, true), (false, false, false)] {
            assert_eq!(
                glossary_key_target(&st, VK_0 + 1, ctrl, false, alt, win),
                None
            );
        }
        // The switch keeps Ctrl+1 transparent while it is off.
        st.bi_gloss_ctrl = false;
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            None
        );
        st.bi_gloss_ctrl = true;
        // An invisible popup has no target.
        st.candidate_window.hide();
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            None
        );
        refresh_window(&mut st);
        assert!(st.candidate_window.is_visible());
        // The association page keeps its old presentation and behavior.
        st.association_items = vec!["工人".into()];
        refresh_window(&mut st);
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            None
        );
        st.association_items.clear();
        refresh_window(&mut st);

        // A missing dictionary is a miss even with the popup visible.
        st.glossary.apply(false, Some(&path));
        refresh_window(&mut st);
        assert_eq!(
            glossary_key_target(&st, VK_0 + 1, true, false, false, false),
            None
        );

        // Mouse clicks need their own switch and the current generation.
        st.glossary.apply(true, Some(&path));
        refresh_window(&mut st);
        let generation = (0..64)
            .find(|&g| st.candidate_window.is_current(g))
            .expect("visible generation");
        st.bi_gloss_mouse = false;
        assert!(!glossary_select_allowed(
            &st,
            GlossaryTrigger::Mouse,
            Some(generation)
        ));
        st.bi_gloss_mouse = true;
        assert!(glossary_select_allowed(
            &st,
            GlossaryTrigger::Mouse,
            Some(generation)
        ));
        assert!(!glossary_select_allowed(
            &st,
            GlossaryTrigger::Mouse,
            Some(generation + 1)
        ));
        // Inline English never commits a translation.
        st.session.enter_inline_ascii(None);
        assert!(!glossary_select_allowed(
            &st,
            GlossaryTrigger::Key,
            None
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn staged_pinyin_stays_in_popup_until_a_single_document_commit() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("wq", 1, "你")])).unwrap();
        let mut session = Session::new(wubi_ime_core::Settings::default());
        session.set_mix(Some(Arc::new(wubi_ime_core::Mix {
            pinyin: wubi_lex::PinyinLexicon::from_words(&[("ni", "你"), ("zai", "在")]),
            codes: wubi_lex::ReverseIndex::new(&lex),
        })));
        for key in "ni".chars() {
            session.type_letter(key, &lex);
        }
        let out = session.digit(1);
        let (consumed, op) = outcome_to_op(out, &session);
        assert!(consumed);
        assert!(matches!(op, DocOp::Stage));
        let (header, items, _) = candidate_view(&session).unwrap();
        assert_eq!(header, "你");
        assert!(items.is_empty());
        for key in "zai".chars() {
            session.type_letter(key, &lex);
        }
        let (header, items, _) = candidate_view(&session).unwrap();
        assert_eq!(header, "你zai");
        assert_eq!(items, ["1. 在"]);
        let out = session.digit(1);
        assert!(matches!(outcome_to_op(out, &session), (true, DocOp::Stage)));
        assert_eq!(candidate_view(&session).unwrap().0, "你在");
        let out = session.space();
        let (_, op) = outcome_to_op(out, &session);
        assert!(matches!(op, DocOp::Commit { text, next: None } if text == "你在"));
        assert!(candidate_view(&session).is_none());
    }

    #[test]
    fn paged_mixed_candidates_use_local_numbers_and_one_final_commit() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("sh", 1, "甲"),
            ("sh", 2, "乙"),
            ("sh", 3, "丙"),
            ("sh", 4, "丁"),
            ("sh", 5, "戊"),
            ("iphg", 6, "上海"),
        ]))
        .unwrap();
        let mut session = Session::new(wubi_ime_core::Settings::default());
        session.set_mix(Some(Arc::new(wubi_ime_core::Mix {
            pinyin: wubi_lex::PinyinLexicon::from_words(&[("shang hai", "上海")]),
            codes: wubi_lex::ReverseIndex::new(&lex),
        })));
        for key in "sh".chars() {
            session.type_letter(key, &lex);
        }
        let (_, items, selected) = candidate_view(&session).unwrap();
        assert_eq!(items, ["1. 甲", "2. 乙", "3. 丙", "4. 丁", "5. 戊"]);
        assert_eq!(selected, 0);
        session.page(1);
        let (header, items, selected) = candidate_view(&session).unwrap();
        assert_eq!(header, "sh");
        assert_eq!(items, ["1. 上海(iphg)"]);
        assert_eq!(selected, 0);
        let out = session.digit(1);
        assert!(matches!(outcome_to_op(out, &session), (true, DocOp::Stage)));
        assert_eq!(candidate_view(&session).unwrap().0, "上海");
        assert!(session.learning().is_empty());
        let out = session.space();
        assert!(matches!(outcome_to_op(out, &session),
            (true, DocOp::Commit { text, next: None }) if text == "上海"));
        assert_eq!(session.learning().phrases("sh"), [("sh", "上海", 1)]);
        assert!(candidate_view(&session).is_none());
    }

    #[test]
    fn inline_ascii_undo_restores_code_document_and_popup_candidates() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[])).unwrap();
        let mut session = Session::new(wubi_ime_core::Settings::default());
        session.set_mix(Some(Arc::new(wubi_ime_core::Mix {
            pinyin: wubi_lex::PinyinLexicon::from_words(&[("ni", "你")]),
            codes: wubi_lex::ReverseIndex::new(&lex),
        })));
        for key in "ni".chars() {
            session.type_letter(key, &lex);
        }
        session.digit(1);
        session.enter_inline_ascii(Some('A'));
        session.backspace(&lex);
        let out = session.backspace(&lex);
        assert!(!session.is_inline_ascii());
        assert!(matches!(outcome_to_op(out, &session),
            (true, DocOp::Update { text }) if text == "ni"));
        let (header, items, selected) = candidate_view(&session).unwrap();
        assert_eq!(header, "ni");
        assert_eq!(items, ["1. 你"]);
        assert_eq!(selected, 0);
        assert!(session.learning().is_empty());
        let out = session.space();
        assert!(matches!(outcome_to_op(out, &session),
            (true, DocOp::Commit { text, next: None }) if text == "你"));
    }

    #[test]
    fn cancelling_staged_pinyin_clears_document_composition_and_popup() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[])).unwrap();
        let mut session = Session::new(wubi_ime_core::Settings::default());
        session.set_mix(Some(Arc::new(wubi_ime_core::Mix {
            pinyin: wubi_lex::PinyinLexicon::from_words(&[("ni", "你")]),
            codes: wubi_lex::ReverseIndex::new(&lex),
        })));
        for key in "ni".chars() {
            session.type_letter(key, &lex);
        }
        session.digit(1);
        let out = session.escape();
        assert!(matches!(
            outcome_to_op(out, &session),
            (true, DocOp::Cancel)
        ));
        assert!(candidate_view(&session).is_none());
        assert!(session.learning().is_empty());
    }

    // SetKeyboardState affects only this test thread, not the user's keyboard.
    struct TestKeyboard([u8; 256]);

    impl TestKeyboard {
        fn new() -> Self {
            let mut saved = [0; 256];
            unsafe {
                windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardState(&mut saved).unwrap();
            }
            let keyboard = Self(saved);
            keyboard.set(&[]);
            keyboard
        }

        fn set(&self, keys: &[u16]) {
            let mut state = [0; 256];
            for &key in keys {
                state[key as usize] = 0x80;
            }
            unsafe {
                windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState(&state).unwrap();
            }
        }
    }

    impl Drop for TestKeyboard {
        fn drop(&mut self) {
            unsafe {
                windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState(&self.0).unwrap();
            }
        }
    }

    #[test]
    fn mintty_shift_without_keyup_toggles_once_and_ignores_chords() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LSHIFT, VK_RSHIFT};
        let keyboard = TestKeyboard::new();
        let state = Arc::new(std::sync::Mutex::new(State::new()));
        lock(&state).thread_focus = true;
        for key in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT] {
            let before = lock(&state).chinese;
            keyboard.set(&[VK_SHIFT.0]);
            note_key_down(&state, key.0, LPARAM(1));
            assert!(check_mintty_shift(&mut lock(&state)));
            keyboard.set(&[]);
            assert!(!check_mintty_shift(&mut lock(&state)));
            assert!(!check_mintty_shift(&mut lock(&state)));
            assert_ne!(before, lock(&state).chinese);
        }
        let before = lock(&state).chinese;
        note_key_down(&state, VK_SHIFT.0, LPARAM(1));
        note_key_down(&state, VK_A, LPARAM(1));
        assert!(!check_mintty_shift(&mut lock(&state)));
        note_key_down(&state, VK_SHIFT.0, LPARAM(1));
        lock(&state).shift_since = Some(Instant::now() - SHIFT_TAP);
        assert!(!check_mintty_shift(&mut lock(&state)));
        assert_eq!(before, lock(&state).chinese);
    }

    #[test]
    fn mixed_raw_shift_tap_commits_raw_and_idle_shift_still_toggles() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aawt", 1, "工作"),
            ("aawt", 2, "工伤"),
            ("jjjj", 1, "某"),
            ("test", 1, "试"),
        ]))
        .unwrap();
        let mut config = wubi_ime_core::config::Config::default();
        config.english_mixed_raw = true;
        for right in [false, true] {
            let mut st = State::new();
            st.thread_focus = true;
            st.session.configure_english(&config, &[]);
            for ch in "aawt".chars() {
                st.session.type_letter(ch, &lex);
            }
            assert!(st.chinese && st.session.is_composing());
            let (_, items, selected) = candidate_view(&st.session).unwrap();
            assert_eq!(items[0], "1. 工作");
            assert_eq!(items[1], "2. aawt（原文）");
            assert_eq!(selected, 0);
            assert_eq!(items[selected], "1. 工作");
            let op = shift_tap(&mut st, right, &lex);
            assert!(
                matches!(op, DocOp::Commit { ref text, next: None } if text == "aawt"),
                "tap commits raw text (right={right})"
            );
            assert!(st.chinese, "tap keeps Chinese mode");
            assert!(!st.session.is_composing());
            let op = shift_tap(&mut st, right, &lex);
            assert!(matches!(op, DocOp::None));
            assert!(!st.chinese, "idle Shift still toggles mode");
        }

        let mut repeated = State::new();
        repeated.thread_focus = true;
        repeated.session.configure_english(&config, &[]);
        for ch in "jjjj".chars() {
            repeated.session.type_letter(ch, &lex);
        }
        assert_eq!(repeated.session.buffer(), "jjjj");
        let (_, repeated_items, repeated_selected) =
            candidate_view(&repeated.session).unwrap();
        assert_eq!(repeated_items, ["1. 某"]);
        assert_eq!(repeated_selected, 0);
        let op = shift_tap(&mut repeated, false, &lex);
        assert!(
            matches!(op, DocOp::Commit { ref text, next: None } if text == "jjjj")
        );
        assert!(repeated.chinese && !repeated.session.is_composing());

        let keyboard = TestKeyboard::new();
        keyboard.set(&[]);
        let mut exact = State::new();
        exact.session.configure_english(&config, &[]);
        for ch in "test".chars() {
            exact.session.type_letter(ch, &lex);
        }
        let (_, items, selected) = candidate_view(&exact.session).unwrap();
        assert_eq!(&items[..2], ["1. 试", "2. test"]);
        assert_eq!(selected, 0);
        let (consumed, op) = process_key(&mut exact, &lex, VK_0 + 2);
        assert!(consumed && matches!(op, DocOp::Commit { ref text, next: None } if text == "test"));

        let mut leading_z = State::new();
        config.english_raw = false;
        config.english_candidates = false;
        leading_z.english_config = config.clone();
        leading_z.session.configure_english(&config, &[]);
        assert!(would_consume(&leading_z, VK_Z));
        let (consumed, op) = process_key(&mut leading_z, &lex, VK_Z);
        assert!(consumed && matches!(op, DocOp::Update { ref text } if text == "z"));
        assert_eq!(candidate_view(&leading_z.session).unwrap().1, ["1. z（原文）"]);
        let (consumed, op) = process_key(&mut leading_z, &lex, VK_0 + 1);
        assert!(consumed && matches!(op, DocOp::Commit { ref text, next: None } if text == "z"));

        // Shift+letter is still a chord: it starts inline English, not a tap.
        keyboard.set(&[VK_SHIFT.0]);
        let mut st = State::new();
        st.thread_focus = true;
        st.session.configure_english(&config, &[]);
        let (consumed, op) = process_key(&mut st, &lex, VK_A);
        assert!(consumed);
        assert!(matches!(op, DocOp::Update { ref text } if text == "A"));
        assert!(st.session.is_inline_ascii());
        assert!(st.chinese);
        keyboard.set(&[]);

        // Pure Wubi keeps the previous left-Shift inline toggle.
        let mut plain = State::new();
        plain.thread_focus = true;
        plain.session.set_settings(wubi_ime_core::Settings {
            auto_finalize: false,
            ..wubi_ime_core::Settings::default()
        });
        plain
            .session
            .configure_english(&wubi_ime_core::config::Config::default(), &[]);
        for ch in "aa".chars() {
            plain.session.type_letter(ch, &lex);
        }
        let op = shift_tap(&mut plain, false, &lex);
        assert!(matches!(op, DocOp::Update { ref text } if text == "aa"));
        assert!(plain.chinese && plain.session.is_inline_ascii());
        assert!(plain.session.is_composing());
    }

    fn paging_test_state(count: usize) -> (State, Lexicon) {
        let records = [
            ("aa", 1, "甲"),
            ("aa", 2, "乙"),
            ("aa", 3, "丙"),
            ("aa", 4, "丁"),
            ("aa", 5, "戊"),
            ("aa", 6, "己"),
        ];
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&records[..count])).unwrap();
        let mut st = State::new();
        st.session.type_letter('a', &lex);
        (st, lex)
    }

    #[test]
    fn paging_aliases_match_page_keys_in_both_directions_and_wrap() {
        let keyboard = TestKeyboard::new();
        for shift in [false, true] {
            keyboard.set(if shift { &[VK_SHIFT.0] } else { &[] });
            for (alias, page) in [
                (VK_OEM_PLUS, VK_NEXT),
                (VK_ADD, VK_NEXT),
                (VK_OEM_MINUS, VK_PRIOR),
                (VK_SUBTRACT, VK_PRIOR),
            ] {
                if shift && alias == VK_OEM_MINUS {
                    continue;
                }
                let (mut st, lex) = paging_test_state(6);
                let (mut reference, _) = paging_test_state(6);
                st.session.move_selection(3);
                reference.session.move_selection(3);
                for _ in 0..3 {
                    assert!(would_consume(&st, alias));
                    assert!(matches!(
                        process_key(&mut st, &lex, alias),
                        (true, DocOp::None)
                    ));
                    assert!(matches!(
                        process_key(&mut reference, &lex, page),
                        (true, DocOp::None)
                    ));
                    assert_eq!(
                        candidate_view(&st.session),
                        candidate_view(&reference.session)
                    );
                    assert_eq!(st.session.buffer(), "a");
                    assert!(st.session.is_composing());
                    assert!(st.session.learning().is_empty());
                }
            }
        }
    }

    #[test]
    fn paging_aliases_preserve_punctuation_and_passthrough_without_multiple_pages() {
        let keyboard = TestKeyboard::new();
        for shift in [false, true] {
            keyboard.set(if shift { &[VK_SHIFT.0] } else { &[] });
            for count in [0, 1, 5] {
                for (key, punctuation) in [
                    (VK_OEM_PLUS, if shift { "+" } else { "=" }),
                    (VK_OEM_MINUS, if shift { "——" } else { "-" }),
                ] {
                    let (mut st, lex) = paging_test_state(count);
                    assert!(would_consume(&st, key));
                    let prefix = if count == 0 { "a" } else { "甲" };
                    assert!(matches!(process_key(&mut st, &lex, key),
                        (true, DocOp::Commit { text, next: None }) if text == format!("{prefix}{punctuation}")));
                    assert!(!st.session.is_composing());
                    // Outside composition, retain existing punctuation handling.
                    assert_eq!(would_consume(&st, key), shift && key == VK_OEM_MINUS);
                    if shift && key == VK_OEM_MINUS {
                        assert!(matches!(process_key(&mut st, &lex, key),
                            (true, DocOp::Commit { text, next: None }) if text == "——"));
                    } else {
                        assert!(matches!(
                            process_key(&mut st, &lex, key),
                            (false, DocOp::None)
                        ));
                    }
                }
                for key in [VK_ADD, VK_SUBTRACT] {
                    let (mut st, lex) = paging_test_state(count);
                    assert!(!would_consume(&st, key));
                    assert!(matches!(
                        process_key(&mut st, &lex, key),
                        (false, DocOp::None)
                    ));
                    assert_eq!(st.session.buffer(), "a");
                }
            }
        }
        keyboard.set(&[VK_SHIFT.0]);
        let (mut st, lex) = paging_test_state(6);
        assert!(would_consume(&st, VK_OEM_MINUS));
        assert!(matches!(process_key(&mut st, &lex, VK_OEM_MINUS),
            (true, DocOp::Commit { text, next: None }) if text == "甲——"));
    }

    #[test]
    fn paging_aliases_do_not_override_english_modes_or_shortcut_guard() {
        let keyboard = TestKeyboard::new();
        let (mut st, lex) = paging_test_state(6);
        st.chinese = false;
        for key in [VK_OEM_PLUS, VK_OEM_MINUS, VK_ADD, VK_SUBTRACT] {
            assert!(!would_consume(&st, key));
            assert!(matches!(
                process_key(&mut st, &lex, key),
                (false, DocOp::None)
            ));
        }
        st.chinese = true;
        st.session.enter_inline_ascii(None);
        for key in [VK_OEM_PLUS, VK_OEM_MINUS] {
            assert!(would_consume(&st, key));
            assert!(matches!(
                process_key(&mut st, &lex, key),
                (true, DocOp::Update { .. })
            ));
        }
        assert_eq!(st.session.buffer(), "a=-");
        for key in [VK_ADD, VK_SUBTRACT] {
            assert!(!would_consume(&st, key));
            assert!(matches!(
                process_key(&mut st, &lex, key),
                (false, DocOp::None)
            ));
        }
        for modifier in [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN] {
            for shift in [false, true] {
                let keys = if shift {
                    vec![modifier.0, VK_SHIFT.0]
                } else {
                    vec![modifier.0]
                };
                keyboard.set(&keys);
                assert!(
                    modifiers_down(),
                    "shortcut guard must reject modifier {modifier:?}"
                );
            }
        }
    }

    /// Regression: an exclusive D3D full-screen game loses only the status bar.
    /// The key sink keeps claiming chat keys, paging and page-local numbers, and
    /// still ends the composition in one `Commit`; a bare Enter stays the game's.
    #[test]
    fn fullscreen_game_keeps_chat_paging_number_selection_and_bare_enter() {
        let _keyboard = TestKeyboard::new();
        let _game = fullscreen::SimulatedFullScreen::new(true);
        let (mut st, lex) = paging_test_state(6);
        st.thread_focus = true;
        assert!(fullscreen::suppress());
        assert!(!status_visible(st.thread_focus, fullscreen::suppress()));
        let (header, items, _) = candidate_view(&st.session).unwrap();
        assert_eq!(header, "a");
        assert_eq!(items, ["1. 甲", "2. 乙", "3. 丙", "4. 丁", "5. 戊"]);
        // Next page, then the page-local number 1 of the second page.
        assert!(would_consume(&st, VK_NEXT));
        assert!(matches!(
            process_key(&mut st, &lex, VK_NEXT),
            (true, DocOp::None)
        ));
        let (header, items, _) = candidate_view(&st.session).unwrap();
        assert_eq!(header, "a");
        assert_eq!(items, ["1. 己"]);
        assert!(would_consume(&st, VK_0 + 1));
        let (consumed, op) = process_key(&mut st, &lex, VK_0 + 1);
        assert!(consumed);
        assert!(matches!(op, DocOp::Commit { text, next: None } if text == "己"));
        assert!(candidate_view(&st.session).is_none());
        // Nothing is being composed, so Enter passes through to the game.
        assert!(!would_consume(&st, VK_RETURN));
        assert!(matches!(
            process_key(&mut st, &lex, VK_RETURN),
            (false, DocOp::None)
        ));
        assert!(st.session.buffer().is_empty());
    }

    /// Regression: leaving the game restores the status bar and normal typing,
    /// so the same key sequence commits as it does on an ordinary desktop.
    #[test]
    fn leaving_fullscreen_restores_chat_input_and_status() {
        let _keyboard = TestKeyboard::new();
        {
            let _game = fullscreen::SimulatedFullScreen::new(true);
            assert!(!status_visible(true, fullscreen::suppress()));
        }
        let _windowed = fullscreen::SimulatedFullScreen::new(false);
        let (mut st, lex) = paging_test_state(6);
        st.thread_focus = true;
        assert!(status_visible(st.thread_focus, fullscreen::suppress()));
        assert!(would_consume(&st, VK_A));
        assert!(matches!(process_key(&mut st, &lex, VK_A),
            (true, DocOp::Update { text }) if text == "aa"));
        assert_eq!(st.session.buffer(), "aa");
        let (_, items, _) = candidate_view(&st.session).unwrap();
        assert_eq!(items, ["1. 甲", "2. 乙", "3. 丙", "4. 丁", "5. 戊"]);
        assert!(would_consume(&st, VK_SPACE));
        assert!(matches!(process_key(&mut st, &lex, VK_SPACE),
            (true, DocOp::Commit { text, next: None }) if text == "甲"));
        assert!(!st.session.is_composing());
    }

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
    fn association_chain_preserves_long_prefix_and_configured_page_size() {
        let mut st = State::new();
        st.association_size = 3;
        st.association_enabled = true;
        st.association_chain = true;
        st.association_index = Some(Arc::new(AssociationIndex::from_words([
            ("中华民族", 1),
            ("中华文化", 2),
            ("中华儿女", 3),
            ("中华人民", 4),
            ("中华人民共和国", 5),
        ])));
        association_commit_success(&mut st, "中华");
        association_page(&mut st, 1);
        assert!(
            matches!(association_selection(&mut st, 0), DocOp::Commit { text, .. } if text == "人民")
        );
        association_commit_success(&mut st, "人民");
        assert_eq!(st.association_items, ["共和国"]);
        reset_association(&mut st);
        assert!(st.association_prefix.is_none());
    }

    #[test]
    fn association_uses_suffixes_and_letters_start_new_code() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
            ("aa", 1, "中国"),
            ("ab", 2, "中国人民"),
            ("ac", 3, "中国人"),
        ]))
        .unwrap();
        let mut st = State::new();
        st.association_enabled = true;
        st.association_single = true;
        st.association_size = 9;
        st.association_index = Some(Arc::new(AssociationIndex::new(&lex, None)));
        association_commit_success(&mut st, "中国");
        assert!(st
            .association_items
            .iter()
            .all(|item| !item.starts_with("中国")));
        assert!(st.association_items.contains(&"人民".to_string()));
        assert!(would_consume(&st, VK_A));
        assert!(matches!(
            process_key(&mut st, &lex, VK_A),
            (true, DocOp::Update { .. })
        ));
        assert!(st.association_items.is_empty());
        assert_eq!(st.session.buffer(), "a");
    }

    #[test]
    fn association_index_builds_off_the_key_path_and_replaces_stale_results() {
        let first = Arc::new(
            Lexicon::from_bytes(wubi_lex::build_lexicon(&[
                ("aa", 1, "中国"),
                ("ab", 2, "中国人民"),
            ]))
            .unwrap(),
        );
        let second = Arc::new(
            Lexicon::from_bytes(wubi_lex::build_lexicon(&[("aa", 1, "甲乙")])).unwrap(),
        );
        let mut st = State::new();
        st.lexicon = Some(first);
        st.association_enabled = true;
        refresh_association_index(&mut st);
        assert!(
            st.association_index.is_none(),
            "association construction must not run inline"
        );
        assert!(st.association_build.is_some());

        // Replacing the snapshot while the first build is in flight must discard
        // that result and eventually install an index for the new snapshot.
        st.lexicon = Some(second);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            refresh_association_index(&mut st);
            if st.association_index_key == association_snapshot_key(&st)
                && st.association_index.is_some()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "background association build did not finish"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(st.association_build.is_none());

        st.association_enabled = false;
        refresh_association_index(&mut st);
        assert!(st.association_index.is_none());
        assert!(st.association_index_key.is_none());
        assert!(st.association_build.is_none());
        assert!(st.association_build_key.is_none());
    }

    #[test]
    fn association_navigation_selects_page_local_number_and_chain_respects_setting() {
        let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[("aa", 1, "甲乙")])).unwrap();
        let mut st = State::new();
        st.association_items = (0..12).map(|i| format!("词{i}")).collect();
        association_page(&mut st, 1);
        assert!(matches!(association_selection(&mut st, 1),
            DocOp::Commit { text, next: None } if text == "词10"));
        assert!(st.association_committing);
        st.association_enabled = true;
        st.association_chain = false;
        st.association_index = Some(Arc::new(AssociationIndex::new(&lex, None)));
        association_commit_success(&mut st, "甲");
        assert!(st.association_items.is_empty());
    }

    #[test]
    fn commit_learning_records_only_enabled_known_whitelisted_commits() {
        let path = std::path::PathBuf::from(r"C:\tmp\wubi-learning.json");
        let mut st = State::new();
        st.bi_learn_path = Some(path.clone());
        assert!(
            commit_learning(&st, "中国", None, false, true).is_none(),
            "the record stays off by default"
        );
        st.bi_learn_enable = true;
        assert!(
            commit_learning(&st, "中国", None, false, true).is_none(),
            "an unfocused thread never records"
        );
        st.thread_focus = true;
        assert_eq!(
            commit_learning(&st, "中国", None, false, true),
            Some((path.clone(), "中国".to_string(), SourceType::Candidate))
        );
        for text in ["work", "中国，", "，", "123", ""] {
            assert!(
                commit_learning(&st, text, None, false, true).is_none(),
                "{text:?} is not a plain Chinese candidate"
            );
        }
        assert_eq!(
            commit_learning(&st, "work", Some("工作"), false, true),
            Some((path.clone(), "工作".to_string(), SourceType::Gloss)),
            "a glossary commit learns the original Chinese word"
        );

        // Password fields and fields whose input scope cannot be identified
        // are both reported as sensitive by the fail-closed check.
        assert!(commit_learning(&st, "中国", None, true, true).is_none());
        st.thread_focus = false;
        assert!(commit_learning(&st, "中国", None, false, true).is_none());
        st.thread_focus = true;
        assert!(commit_learning(&st, "中国", None, false, false).is_none());
        st.bi_learn_enable = false;
        assert!(commit_learning(&st, "中国", None, false, true).is_none());
        st.bi_learn_enable = true;
        st.bi_learn_path = None;
        assert!(
            commit_learning(&st, "中国", None, false, true).is_none(),
            "no configured path means no record, never a guessed location"
        );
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
        assert!(
            key.is_err(),
            "text service itself is not the key sink object"
        );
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
