//! Shared mutable state of one activated text service.

use crate::candidate_window::CandidateWindow;
use std::sync::{Arc, Mutex, MutexGuard};
use wubi_ime_core::{Session, Settings};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::TextServices::{ITfComposition, ITfContext, ITfRange, ITfThreadMgr};

pub type SharedState = Arc<Mutex<State>>;

pub struct State {
    pub tid: u32,
    pub thread_mgr: Option<ITfThreadMgr>,
    pub context: Option<ITfContext>,
    pub composition: Option<ITfComposition>,
    pub range: Option<ITfRange>,
    pub session: Session,
    pub anchor: Option<RECT>,
    pub candidate_window: CandidateWindow,
}

impl State {
    pub fn new() -> Self {
        State {
            tid: 0,
            thread_mgr: None,
            context: None,
            composition: None,
            range: None,
            session: Session::new(Settings::default()),
            anchor: None,
            candidate_window: CandidateWindow::new(),
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

/// Lock the shared state, recovering from poisoning (the release profile uses
/// `panic = "abort"`, so poisoning cannot normally happen).
pub fn lock(state: &SharedState) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}
