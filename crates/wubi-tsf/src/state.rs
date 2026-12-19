//! Shared mutable state of one activated text service.

use crate::candidate_window::CandidateWindow;
use crate::glossary::{GlossStyle, Glossary};
use crate::service_query::ServiceBackend;
use crate::status_window::StatusWindow;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Instant;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfContext, ITfKeyEventSink, ITfRange, ITfThreadMgr,
};
use wubi_ime_core::punct::Punctuator;
use wubi_ime_core::config::Config;
use wubi_ime_core::{Mix, Session, Settings};
use wubi_lex::user_table_store::AssociationStore;
use wubi_lex::{AssociationIndex, Lexicon};

pub type SharedState = Arc<Mutex<State>>;
pub type AssociationKey = (u64, usize, Option<usize>);

pub struct State {
    pub tid: u32,
    pub thread_mgr: Option<ITfThreadMgr>,
    /// The advised key sink, kept alive for the whole activation.
    pub key_sink: Option<ITfKeyEventSink>,
    pub context: Option<ITfContext>,
    /// Context watched by the text edit sink, with its `ITfSource` cookie.
    pub edit_sink: Option<(ITfContext, u32)>,
    pub composition: Option<ITfComposition>,
    pub range: Option<ITfRange>,
    pub session: Session,
    /// English arbitration configuration and the latest asynchronously loaded
    /// personal vocabulary snapshot.
    pub english_config: Config,
    pub english_personal: Vec<String>,
    pub english_refresh_at: Option<Instant>,
    pub english_refresh: Option<mpsc::Receiver<std::io::Result<Vec<String>>>>,
    /// Lexicon snapshot retained for the whole active composition.
    pub lexicon: Option<Arc<Lexicon>>,
    /// Mixed-input snapshot paired with the current reverse index.
    pub mix: Option<Arc<Mix>>,
    /// Generation of the paired lexicon/mix snapshot held by this state.
    pub lexicon_generation: u64,
    /// Bounded query session against `wubi-lexd.exe`; local data remains as
    /// fallback when the service is unavailable.
    pub service_backend: Option<Arc<ServiceBackend>>,
    /// Cached with the current lexicon; never rebuilt for each suggestion.
    pub association_index: Option<Arc<AssociationIndex>>,
    /// Snapshot pairing `(lexicon ptr, mix ptr)` the cached index was built for.
    pub association_index_key: Option<AssociationKey>,
    /// In-flight background association build and the snapshot it targets.
    pub association_build: Option<mpsc::Receiver<(AssociationKey, Arc<AssociationIndex>)>>,
    pub association_build_key: Option<AssociationKey>,
    pub association_store: Option<AssociationStore>,
    pub association_items: Vec<String>,
    pub association_selected: usize,
    pub association_page: usize,
    pub association_prefix: Option<String>,
    pub association_caret: Option<ITfRange>,
    pub association_context: String,
    pub association_committing: bool,
    pub association_enabled: bool,
    pub association_single: bool,
    pub association_chain: bool,
    pub association_learn: bool,
    pub association_size: usize,
    pub anchor: Option<RECT>,
    pub candidate_window: CandidateWindow,
    /// Optional local base dictionary for per-candidate definitions.
    pub glossary: Glossary,
    /// The saved bilingual-definition display switch. English candidates use
    /// the embedded English glossary while this is on, even without .mldict.
    pub bi_gloss_enabled: bool,
    /// Ctrl+digit commits a candidate's translation instead of the Chinese
    /// word. Off by default so the popup changes no input key.
    pub bi_gloss_ctrl: bool,
    /// Clicking a candidate's translation commits it. Off by default so the
    /// click still selects the Chinese word.
    pub bi_gloss_mouse: bool,
    /// How much of the first sense each annotation shows; concise by default.
    pub bi_gloss_style: GlossStyle,
    /// Include IPA in candidate annotations, independently of the glossary
    /// switch (default on, preserving the existing display).
    pub candidate_show_ipa: bool,
    /// Count successfully committed words in the local P6 learning record.
    /// Off by default; nothing is enqueued while it is off.
    pub bi_learn_enable: bool,
    /// The configured learning-state file, never a guessed path.
    pub bi_learn_path: Option<PathBuf>,
    /// Normalized process names excluded from P6 learning.
    pub bi_learn_excluded: String,
    /// Chinese input mode; false passes every key to the application.
    pub chinese: bool,
    /// Chinese mode converts punctuation to full width.
    pub full_width_punct: bool,
    /// Full-width shape (全角): digits, space, Caps Lock letters and ASCII
    /// symbols typed outside a composition become full-width forms.
    pub full_shape: bool,
    /// Shift+Space switches the shape. Off by default, as Microsoft's
    /// `EnableFullHalfWidthSwitchKey` (default 0); the moon cell always works.
    pub shape_key: bool,
    /// Ctrl+. switches punctuation (Microsoft
    /// `EnableChineseEnglishPunctuationSwitch`, default on).
    pub punct_key: bool,
    /// `.` and `:` right after a digit stay ASCII.
    pub digit_punct: bool,
    /// The status bar shows the emoji button.
    pub emoji_button: bool,
    /// Local AI features and the selection-translation hotkey (config encoding).
    pub ai_enabled: bool,
    pub ai_translate_key: u32,
    pub punctuator: Punctuator,
    /// Shift went down with no other key since; its release toggles the mode.
    pub shift_pending: bool,
    /// When the pending Shift went down; a release after 500 ms is ignored.
    pub shift_since: Option<Instant>,
    /// Last key-down event `(vk, lparam)`, so the OnTestKeyDown/OnKeyDown pair
    /// of one press is counted once.
    pub last_key: Option<(u16, isize)>,
    /// The last key press typed a digit into the document.
    pub typed_digit: bool,
    /// The key before the current one typed a digit, so `.` and `:` stay ASCII.
    pub after_digit: bool,
    /// This thread has the focus, so the status bar is shown.
    pub thread_focus: bool,
    /// `ITfSource` cookie of the advised thread focus sink.
    pub focus_cookie: Option<u32>,
    pub status_window: StatusWindow,
}

impl State {
    pub fn new() -> Self {
        State {
            tid: 0,
            thread_mgr: None,
            key_sink: None,
            context: None,
            edit_sink: None,
            composition: None,
            range: None,
            session: Session::new(Settings::default()),
            english_config: Config::default(),
            english_personal: Vec::new(),
            english_refresh_at: None,
            english_refresh: None,
            lexicon: None,
            mix: None,
            lexicon_generation: 0,
            service_backend: None,
            association_index: None,
            association_index_key: None,
            association_build: None,
            association_build_key: None,
            association_store: None,
            association_items: Vec::new(),
            association_selected: 0,
            association_page: 0,
            association_prefix: None,
            association_caret: None,
            association_context: String::new(),
            association_committing: false,
            association_enabled: false,
            association_single: false,
            association_chain: false,
            association_learn: false,
            association_size: 9,
            anchor: None,
            candidate_window: CandidateWindow::new(),
            glossary: Glossary::new(),
            bi_gloss_enabled: false,
            bi_gloss_ctrl: false,
            bi_gloss_mouse: false,
            bi_gloss_style: GlossStyle::Concise,
            candidate_show_ipa: true,
            bi_learn_enable: false,
            bi_learn_path: None,
            bi_learn_excluded: String::new(),
            chinese: true,
            full_width_punct: true,
            full_shape: false,
            shape_key: false,
            punct_key: true,
            digit_punct: true,
            emoji_button: true,
            ai_enabled: true,
            ai_translate_key: wubi_ime_core::config::Config::default().ai_translate_key,
            punctuator: Punctuator::new(),
            shift_pending: false,
            shift_since: None,
            last_key: None,
            typed_digit: false,
            after_digit: false,
            thread_focus: false,
            focus_cookie: None,
            status_window: StatusWindow::new(),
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
