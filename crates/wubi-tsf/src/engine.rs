//! TSF text service: key sink, composition edit sessions, and candidate UI.

use crate::lexicon::lexicon;
use crate::state::{lock, SharedState, State};
use std::sync::Arc;
use wubi_ime_core::{Outcome, Session};
use wubi_lex::Lexicon;
use windows::core::{implement, Interface, IUnknown, Ref, Result, BOOL};
use windows::Win32::Foundation::{RECT, WPARAM};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_MENU,
};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
    ITfContextComposition, ITfEditSession, ITfEditSession_Impl, ITfKeyEventSink,
    ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfRange, ITfTextInputProcessor,
    ITfTextInputProcessor_Impl, ITfThreadMgr, TF_ES_READWRITE, TF_ES_SYNC, TF_SELECTION,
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
        unsafe {
            keystroke_mgr.AdviseKeyEventSink(tid, &key_sink, true)?;
        }
        let mut st = lock(&self.state);
        st.tid = tid;
        st.thread_mgr = Some(tm);
        Ok(())
    }

    fn Deactivate(&self) -> Result<()> {
        cancel_active_composition(&self.state);
        let mut st = lock(&self.state);
        if let Some(tm) = st.thread_mgr.clone() {
            if let Ok(keystroke_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                unsafe {
                    let _ = keystroke_mgr.UnadviseKeyEventSink(st.tid);
                }
            }
        }
        st.composition = None;
        st.range = None;
        st.context = None;
        st.thread_mgr = None;
        st.tid = 0;
        st.session = Session::new(wubi_ime_core::Settings::default());
        st.candidate_window.hide();
        st.candidate_window.destroy();
        Ok(())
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
}

/// Sink object: receives key events and composition termination.
#[implement(ITfKeyEventSink, ITfCompositionSink)]
pub struct EventSink {
    pub state: SharedState,
}

impl ITfKeyEventSink_Impl for EventSink_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        if !fforeground.as_bool() {
            cancel_active_composition(&self.state);
        }
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        if modifiers_down() {
            return Ok(BOOL(0));
        }
        if lexicon().is_err() {
            return Ok(BOOL(0));
        }
        let st = lock(&self.state);
        Ok(BOOL(would_consume(&st, vk) as i32))
    }

    fn OnTestKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> Result<BOOL> {
        Ok(BOOL(0))
    }

    fn OnKeyDown(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> Result<BOOL> {
        let vk = (wparam.0 & 0xFF) as u16;
        if modifiers_down() {
            return Ok(BOOL(0));
        }
        let lex = match lexicon() {
            Ok(lex) => lex,
            Err(_) => return Ok(BOOL(0)),
        };
        let ctx = pic.cloned();
        let (consumed, op, tid) = {
            let mut st = lock(&self.state);
            if let Some(context) = &ctx {
                st.context = Some(context.clone());
            }
            let (consumed, op) = process_key(&mut st, &lex, vk);
            (consumed, op, st.tid)
        };
        if !consumed {
            return Ok(BOOL(0));
        }
        if !matches!(&op, DocOp::None) {
            if let Some(context) = &ctx {
                let es: ITfEditSession = EditSession {
                    state: Arc::clone(&self.state),
                    context: context.clone(),
                    op,
                }
                .into();
                unsafe {
                    let _ = context.RequestEditSession(tid, &es, TF_ES_SYNC | TF_ES_READWRITE);
                }
            }
        }
        let mut st = lock(&self.state);
        refresh_window(&mut st);
        Ok(BOOL(1))
    }

    fn OnKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> Result<BOOL> {
        Ok(BOOL(0))
    }

    fn OnPreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _rguid: *const windows::core::GUID,
    ) -> Result<BOOL> {
        Ok(BOOL(0))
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
            }
            DocOp::Commit { text, next } => {
                let (comp, range) = {
                    let mut st = lock(&self.state);
                    (st.composition.take(), st.range.take())
                };
                if let (Some(comp), Some(range)) = (comp, range) {
                    let wide: Vec<u16> = text.encode_utf16().collect();
                    unsafe {
                        let _ = range.SetText(ec, 0, &wide);
                        let _ = comp.EndComposition(ec);
                    }
                }
                if let Some(next_text) = next {
                    let (comp, range) =
                        start_composition(Arc::clone(&self.state), &self.context, ec)?;
                    let wide: Vec<u16> = next_text.encode_utf16().collect();
                    unsafe {
                        let _ = range.SetText(ec, 0, &wide);
                    }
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
        let anchor = compute_anchor(&self.context, ec);
        let mut st = lock(&self.state);
        st.anchor = anchor;
        Ok(())
    }
}

fn start_composition(
    state: SharedState,
    context: &ITfContext,
    ec: u32,
) -> Result<(ITfComposition, ITfRange)> {
    let comp_mgr: ITfContextComposition = context.cast()?;
    let sink: ITfCompositionSink = EventSink { state }.into();
    let comp = unsafe { comp_mgr.StartComposition(ec, None::<&ITfRange>, &sink)? };
    let range = unsafe { comp.GetRange()? };
    Ok((comp, range))
}

fn modifiers_down() -> bool {
    unsafe {
        GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_MENU.0 as i32) < 0
    }
}

/// Whether OnTestKeyDown should report that the IME will handle `vk`.
fn would_consume(st: &State, vk: u16) -> bool {
    let composing = st.session.is_composing();
    match vk {
        VK_BACK | VK_SPACE | VK_RETURN | VK_ESCAPE | VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT => {
            composing
        }
        VK_0..=VK_9 if (1..=9).contains(&(vk - VK_0)) => {
            composing && (vk - VK_0) as usize <= st.session.candidates().len()
        }
        VK_A..=VK_Y => true,
        VK_Z => composing,
        _ => false,
    }
}

/// Feed `vk` into the session and translate the outcome into a document op.
fn process_key(st: &mut State, lex: &Lexicon, vk: u16) -> (bool, DocOp) {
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

fn refresh_window(st: &mut State) {
    if st.session.is_composing() && !st.session.candidates().is_empty() {
        let items: Vec<String> = st
            .session
            .candidates()
            .iter()
            .enumerate()
            .map(|(index, candidate)| format!("{}. {}", index + 1, candidate.word))
            .collect();
        let selected = st.session.selected();
        let anchor = st.anchor;
        st.candidate_window.show(&items, selected, anchor);
    } else {
        st.candidate_window.hide();
    }
}

#[cfg(test)]
mod com_object_tests {
    use super::*;
    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::Win32::System::Com::IClassFactory;
    use windows::Win32::UI::TextServices::ITfCompositionSink;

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
        let unknown_iid = windows::core::GUID::from_u128(0x1111_1111_2222_3333_4444_5555_5555_5555);
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { unknown.query(&unknown_iid, &mut out) };
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out.is_null());
    }
}

/// Screen rectangle of the caret / active selection in `context`.
fn compute_anchor(context: &ITfContext, ec: u32) -> Option<RECT> {
    unsafe {
        let mut selections: [TF_SELECTION; 1] = std::array::from_fn(|_| TF_SELECTION::default());
        let mut fetched = 0u32;
        if context
            .GetSelection(ec, 0, &mut selections, &mut fetched)
            .is_ok()
            && fetched > 0
        {
            let range = std::mem::ManuallyDrop::take(&mut selections[0].range);
            if let Some(range) = range {
                if let Ok(view) = context.GetActiveView() {
                    let mut rc = RECT::default();
                    let mut clipped = BOOL(0);
                    if view
                        .GetTextExt(ec, &range, &mut rc, &mut clipped)
                        .is_ok()
                        && rc.right > rc.left
                        && rc.bottom > rc.top
                    {
                        return Some(rc);
                    }
                    if let Ok(rc) = view.GetScreenExt() {
                        if rc.right > rc.left && rc.bottom > rc.top {
                            return Some(rc);
                        }
                    }
                }
            }
        }
        None
    }
}
