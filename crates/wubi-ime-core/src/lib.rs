//! Platform-independent Wubi input session state machine.
//!
//! The TSF layer (or the CLI simulator) drives a [`Session`] with key events
//! and applies the returned [`Outcome`] to the document and candidate window.
//!
//! Ranking note: the replica orders candidates by the lexicon's `weight`
//! field ascending, which matches the storage order of the shipped lexicons
//! and the commonly expected top candidate (`aawt` -> 工作). Exact-length
//! matches are always placed before prefix matches. Parity with the Microsoft
//! engine's final candidate ordering is not established.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;
use wubi_lex::english::EnglishLexicon;
use wubi_lex::{Candidate, Lexicon, PinyinLexicon, ReverseIndex};

pub mod config;
pub mod learning;
pub mod punct;

pub use learning::Learning;

/// Maximum Wubi code length.
pub const MAX_CODE_LEN: usize = 4;
/// Maximum pinyin letters in one mixed-input composition.
pub const MAX_PINYIN_LEN: usize = 32;

/// Data for Wubi/Pinyin mixed input: the pinyin word list and the Wubi code
/// of each word in the code table (编码互查).
pub struct Mix {
    pub pinyin: PinyinLexicon,
    pub codes: ReverseIndex,
}

/// What Enter does while a composition is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterAction {
    /// Commit the currently selected (or first) candidate.
    CommitTopCandidate,
    /// Commit the raw typed letters as ASCII text (Microsoft 上屏五笔编码).
    CommitRaw,
    /// Discard the typed letters (Microsoft 清除五笔编码).
    Clear,
}

/// Stable source groups used for ranking and presentation, never inferred from labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CandidateSource {
    WubiExact,
    WubiPrefix,
    LearnedPinyin,
    FullPinyin,
    MixedPinyin,
    Initials,
    PinyinPrefix,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CandidateOrder {
    #[default]
    WubiFirst,
    PinyinFirst,
    Frequency,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FourCodePolicy {
    #[default]
    Unique,
    Always,
    Never,
}

/// Replica settings. Defaults are the replica's choices; they are not claimed
/// to match Microsoft's shipped defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Candidates shown per page, clamped to 1..=9 for digit selection.
    /// This is not a cap on the retrievable candidate list.
    pub max_candidates: usize,
    /// Commit automatically when the fourth code letter yields an exact match.
    pub auto_finalize: bool,
    /// Commit the current candidate when a fifth letter is typed.
    pub auto_finalize_at_5th_key: bool,
    /// Enter behavior while composing.
    pub enter_action: EnterAction,
    /// Allow `z` as a wildcard after the first letter.
    pub wildcard_z: bool,
    /// Wubi/Pinyin mixed input (Microsoft `PinyinMixEnable`, default on):
    /// pinyin words follow the Wubi candidates.
    pub pinyin_mix: bool,
    /// With mixed input on, the fourth letter still auto-finalizes an exact
    /// Wubi code (Microsoft `WubiAutoFinalizeForMixEnable`, default on).
    /// Turning it off lets pinyin longer than four letters be typed.
    pub auto_finalize_for_mix: bool,
    /// Show the Wubi code after pinyin candidates (Microsoft
    /// `Wubi Candidate Encoding`, default on).
    pub candidate_encoding: bool,
    /// Show the pinyin after Wubi candidates (replica option, default on).
    pub pinyin_hint: bool,
    pub candidate_order: CandidateOrder,
    /// Refines, but never enables, the original mode-specific auto-finalize switch.
    pub four_code_policy: FourCodePolicy,
    pub group_candidates: bool,
    pub dedup_candidates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            max_candidates: 5,
            auto_finalize: true,
            auto_finalize_at_5th_key: false,
            enter_action: EnterAction::CommitTopCandidate,
            wildcard_z: true,
            pinyin_mix: true,
            auto_finalize_for_mix: true,
            candidate_encoding: true,
            pinyin_hint: true,
            candidate_order: CandidateOrder::WubiFirst,
            four_code_policy: FourCodePolicy::Unique,
            group_candidates: true,
            dedup_candidates: true,
        }
    }
}

/// English settings and personal words needed for a standalone candidate query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryEnglishConfig {
    pub enabled: bool,
    pub raw: bool,
    pub candidates: bool,
    pub protect: bool,
    pub learn: bool,
    pub space: bool,
    pub customary_case: bool,
    pub mode: u32,
    /// Windows mixed-input policy (see `Config::english_mixed_raw`).
    pub mixed_raw: bool,
    pub personal_words: Vec<String>,
}

/// One candidate in a bounded service query page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryCandidate {
    pub word: String,
    pub code: String,
    pub weight: u32,
    pub exact: bool,
    pub pinyin: bool,
    pub english: bool,
    pub initials: String,
    pub hint: Option<String>,
}

/// Bounded candidate page and metadata returned by a query backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryPage {
    pub total: usize,
    pub start: usize,
    pub candidates: Vec<QueryCandidate>,
    pub exact_count: usize,
    pub exact_top: Option<String>,
    pub has_wubi: bool,
    pub top_pinyin: bool,
    pub mix_available: bool,
    pub english_prefix: bool,
    pub generation: u64,
}

/// Prefix probes needed by key handling without transferring a candidate pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryProbe {
    pub pinyin_prefix: bool,
    pub english_prefix: bool,
}

/// Borrowed query intent passed to a [`QueryBackend`].
pub struct QueryRequest<'a> {
    pub buffer: &'a str,
    pub settings: &'a Settings,
    pub learning: &'a Learning,
    pub staged_nonempty: bool,
    pub english: Option<&'a QueryEnglishConfig>,
    pub start: usize,
    pub limit: usize,
}

/// Borrowed prefix-probe intent passed to a [`QueryBackend`].
pub struct QueryProbeRequest<'a> {
    pub buffer: &'a str,
    pub settings: &'a Settings,
    pub learning: &'a Learning,
    pub english: Option<&'a QueryEnglishConfig>,
}

/// Optional external query backend. A `None` result lets the session fall back
/// to its local lexicon path without changing the composition state machine.
pub trait QueryBackend: Send + Sync {
    fn query(&self, request: &QueryRequest<'_>) -> Option<QueryPage>;
    fn probe(&self, request: &QueryProbeRequest<'_>) -> Option<QueryProbe>;
}

/// Result of feeding one key to the session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The key was consumed by the IME.
    pub consumed: bool,
    /// Text to commit to the document, if any.
    pub commit: Option<String>,
    /// The composition was cancelled (Escape, Backspace past start, external
    /// termination).
    pub cancelled: bool,
    /// Composition text or candidate list changed and the UI should refresh.
    pub changed: bool,
}

impl Outcome {
    fn ignored() -> Self {
        Outcome::default()
    }

    fn consumed_only() -> Self {
        Outcome {
            consumed: true,
            ..Outcome::default()
        }
    }
}

/// A selection held in the candidate area until the phrase is committed.
struct Staged {
    word: String,
    input: String,
    initials: String,
    pinyin: bool,
}

/// Compact ranked-pool record. Words live in the Wubi lookup arena, the
/// pinyin lexicon (by internal entry index), or the small owned arena for user
/// phrases and English candidates; only the visible window is materialized as
/// `Candidate`.
#[derive(Clone, Copy)]
struct PoolEntry {
    index: u32,
    rank: u32,
    code: [u8; 4],
    flags: u8,
    code_len: u8,
}

const KIND_WUBI: u8 = 0;
const KIND_PINYIN: u8 = 1;
const KIND_OWNED: u8 = 2;
const KIND_ENGLISH: u8 = 3;
const KIND_MASK: u8 = 3;
const FLAG_EXACT: u8 = 4;

impl PoolEntry {
    fn wubi(index: u32, code: [u8; 4], code_len: u8, weight: u32, exact: bool) -> Self {
        PoolEntry {
            index,
            rank: weight,
            code,
            flags: KIND_WUBI | if exact { FLAG_EXACT } else { 0 },
            code_len,
        }
    }

    fn pinyin(index: u32, rank: u32, exact: bool) -> Self {
        PoolEntry {
            index,
            rank,
            code: [0; 4],
            flags: KIND_PINYIN | if exact { FLAG_EXACT } else { 0 },
            code_len: 0,
        }
    }

    fn owned(index: u32, exact: bool) -> Self {
        PoolEntry {
            index,
            rank: 0,
            code: [0; 4],
            flags: KIND_OWNED | if exact { FLAG_EXACT } else { 0 },
            code_len: 0,
        }
    }

    fn english(index: u32, exact: bool) -> Self {
        PoolEntry {
            index,
            rank: 0,
            code: [0; 4],
            flags: KIND_ENGLISH | if exact { FLAG_EXACT } else { 0 },
            code_len: 0,
        }
    }

    fn kind(self) -> u8 {
        self.flags & KIND_MASK
    }

    fn is_pinyin(self) -> bool {
        matches!(self.kind(), KIND_PINYIN | KIND_OWNED)
    }

    fn is_english(self) -> bool {
        self.kind() == KIND_ENGLISH
    }

    fn is_exact(self) -> bool {
        self.flags & FLAG_EXACT != 0
    }

    fn code_str(self) -> String {
        self.code[..self.code_len as usize]
            .iter()
            .map(|&byte| byte as char)
            .collect()
    }
}

struct OwnedPoolEntry {
    word: String,
    initials: String,
}

fn push_english_entry(
    entries: &mut Vec<(String, bool)>,
    seen: &mut Vec<String>,
    customary_case: bool,
    key: &str,
    spelling: &str,
    exact: bool,
) {
    if seen.iter().any(|existing| existing == key) {
        return;
    }
    seen.push(key.to_owned());
    entries.push((
        if customary_case { spelling.to_owned() } else { key.to_owned() },
        exact,
    ));
}

/// Conservative fallback for input not matched exactly by the English table.
/// Keep short abbreviations, but filter repeated codes and longer strings
/// without a vowel unless the English table knows the prefix.
fn mixed_original_visible(buffer: &str, english_prefix: bool) -> bool {
    let bytes = buffer.as_bytes();
    !bytes.is_empty()
        && !(bytes.len() > 1 && bytes.iter().all(|&byte| byte == bytes[0]))
        && (bytes.len() <= 4 || english_prefix || bytes.iter().any(|b| b"aeiouy".contains(b)))
}

/// One pool entry plus the ranking metadata used before the final stable sort.
struct RankedEntry {
    entry: PoolEntry,
    source: CandidateSource,
    count: u32,
}

/// Expanded UI views show at most this many candidates from the current page.
const VISIBLE_WINDOW: usize = 36;

/// Built-in English prefix completions offered for one composition.
const ENGLISH_SUGGESTION_LIMIT: usize = 8;

/// Materialize candidates for the visible page and expanded window only.
fn pool_entry_word<'a>(
    entry: &PoolEntry,
    wubi_words: &'a [String],
    owned: &'a [OwnedPoolEntry],
    mix: &'a Mix,
) -> &'a str {
    match entry.kind() {
        KIND_WUBI => wubi_words.get(entry.index as usize).map_or("", String::as_str),
        KIND_PINYIN => mix.pinyin.entry_word(entry.index).unwrap_or(""),
        KIND_OWNED | KIND_ENGLISH => {
            owned.get(entry.index as usize).map_or("", |item| item.word.as_str())
        }
        _ => "",
    }
}

struct EnglishRuntime {
    /// Loaded only when local ranking is used; a healthy query service keeps
    /// this process free of the parsed English vocabulary.
    builtin: Option<EnglishLexicon>,
    personal: Option<EnglishLexicon>,
    config: QueryEnglishConfig,
}

impl EnglishRuntime {
    fn ensure_local(&mut self) {
        if self.builtin.is_none() {
            self.builtin = Some(EnglishLexicon::builtin());
        }
        if self.personal.is_none() {
            self.personal = Some(
                EnglishLexicon::from_words(&self.config.personal_words).unwrap_or_default(),
            );
        }
    }

    fn release_local(&mut self) {
        self.builtin = None;
        self.personal = None;
    }

    fn builtin(&self) -> &EnglishLexicon {
        self.builtin
            .as_ref()
            .expect("local English lexicon must be loaded before use")
    }

    fn personal(&self) -> &EnglishLexicon {
        self.personal
            .as_ref()
            .expect("personal English lexicon must be loaded before use")
    }

    fn local_has_prefix(&self, letters: &str) -> bool {
        match (&self.builtin, &self.personal) {
            (Some(builtin), Some(personal)) => {
                builtin.has_prefix(letters) || personal.has_prefix(letters)
            }
            _ => false,
        }
    }
}

struct RemoteWindow {
    total: usize,
    start: usize,
    items: Vec<QueryCandidate>,
    has_wubi: bool,
    top_pinyin: bool,
    mix_available: bool,
    english_prefix: bool,
    exact_count: usize,
    exact_top: Option<String>,
    generation: u64,
}

/// Mutable input session for one text service / context.
pub struct Session {
    settings: Settings,
    buffer: String,
    /// Compact ranked candidate pool; full `Candidate`s are materialized only
    /// for the visible page/expanded window.
    pool: Vec<PoolEntry>,
    /// Wubi words referenced by `KIND_WUBI` pool entries.
    wubi_words: Vec<String>,
    /// User phrases and English candidates referenced by owned pool entries.
    owned: Vec<OwnedPoolEntry>,
    /// Snapshot of the mixed lexicon that owns the pinyin entry indexes in
    /// `pool`, so replacing `mix` mid-composition cannot remap existing words.
    pool_mix: Option<Arc<Mix>>,
    visible: Vec<Candidate>,
    visible_start: usize,
    staged: Vec<Staged>,
    selected: usize,
    composing: bool,
    /// The buffer holds literal English text instead of a code (librime
    /// inline ASCII).
    inline_ascii: bool,
    /// Code the inline English text started from, restored when it is unchanged.
    inline_from: String,
    /// Mixed-input data, once loaded.
    mix: Option<Arc<Mix>>,
    /// Commit counts that reorder pinyin candidates.
    learning: Learning,
    /// Absent for legacy callers: English integration is explicitly opt-in.
    english: Option<EnglishRuntime>,
    english_learning: Option<String>,
    /// When a healthy service backend is attached, candidate pools travel as
    /// bounded pages and the local Mix/English data may stay unloaded.
    backend: Option<Arc<dyn QueryBackend>>,
    remote: Option<RemoteWindow>,
    remote_hints: HashMap<(String, bool, bool), Option<String>>,
    /// Lazily filled display hints for the current page/window. A page turn
    /// reuses the hints of overlapping candidates instead of recomputing the
    /// reverse lookup for every entry in the 36-candidate service window.
    wubi_hints: RefCell<HashMap<String, Option<String>>>,
    pinyin_hints: RefCell<HashMap<String, Option<String>>>,
    /// Set while a service-side query engine builds a page for a staged flag.
    query_staged: bool,
    /// Exact total reported by a partial (top-N) service query build.
    query_total_override: Option<usize>,
    /// True while `pool` holds only the first window of a larger query pool.
    query_partial: bool,
    /// Reused by `type_letter` to test `buffer + next letter` without
    /// allocating a new `String` on every keystroke.
    next_buffer: String,
}

impl Session {
    pub fn new(settings: Settings) -> Self {
        Session {
            settings,
            buffer: String::new(),
            pool: Vec::new(),
            wubi_words: Vec::new(),
            owned: Vec::new(),
            pool_mix: None,
            visible: Vec::new(),
            visible_start: 0,
            staged: Vec::new(),
            selected: 0,
            composing: false,
            inline_ascii: false,
            inline_from: String::new(),
            mix: None,
            learning: Learning::new(),
            english: None,
            english_learning: None,
            backend: None,
            remote: None,
            remote_hints: HashMap::new(),
            wubi_hints: RefCell::new(HashMap::new()),
            pinyin_hints: RefCell::new(HashMap::new()),
            query_staged: false,
            query_total_override: None,
            query_partial: false,
            next_buffer: String::new(),
        }
    }

    /// Opt into English arbitration using a snapshot of the current settings and
    /// personal vocabulary. Invalid personal snapshots are safely ignored.
    pub fn configure_english(&mut self, config: &config::Config, personal: &[String]) {
        let mut runtime = config.english_enabled.then(|| EnglishRuntime {
            builtin: None,
            personal: None,
            config: QueryEnglishConfig {
                enabled: true,
                raw: config.english_raw,
                candidates: config.english_candidates,
                protect: config.english_protect,
                learn: config.english_learn,
                space: config.english_space,
                customary_case: config.english_case,
                mode: config.english_mode.min(2),
                mixed_raw: config.english_mixed_raw,
                personal_words: personal.to_vec(),
            },
        });
        if let Some(english) = runtime.as_mut() {
            if self.backend.is_none() {
                english.ensure_local();
            }
        }
        self.english = runtime;
        self.english_learning = None;
    }

    /// Attach or detach an external candidate-query backend. Detaching leaves
    /// the caller free to configure local Mix/English fallback data.
    pub fn set_query_backend(&mut self, backend: Option<Arc<dyn QueryBackend>>) {
        self.backend = backend;
        self.remote = None;
        self.remote_hints.clear();
        if let Some(english) = self.english.as_mut() {
            if self.backend.is_some() {
                english.release_local();
            }
        }
    }

    pub fn has_query_backend(&self) -> bool {
        self.backend.is_some()
    }

    /// Generation reported by the last service page, if any.
    pub fn query_generation(&self) -> Option<u64> {
        self.remote.as_ref().map(|remote| remote.generation)
    }

    /// Return a word selected explicitly from the English candidate list once.
    pub fn take_english_learning(&mut self) -> Option<String> {
        self.english_learning.take()
    }

    /// Pinyin commit counts, for saving.
    pub fn learning(&self) -> &Learning {
        &self.learning
    }

    /// Pinyin commit counts, for loading, merging and `take_dirty`.
    pub fn learning_mut(&mut self) -> &mut Learning {
        &mut self.learning
    }

    /// Attach (or detach) the mixed-input data.
    pub fn set_mix(&mut self, mix: Option<Arc<Mix>>) {
        let unchanged = match (&self.mix, &mix) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return;
        }
        self.mix = mix;
        self.clear_local_hints();
    }

    fn clear_local_hints(&self) {
        self.wubi_hints.borrow_mut().clear();
        self.pinyin_hints.borrow_mut().clear();
    }

    /// True when mixed-input data is attached.
    pub fn has_mix(&self) -> bool {
        self.mix.is_some()
            || self.remote.as_ref().is_some_and(|remote| remote.mix_available)
    }

    /// Mixed-input data when mixed input is enabled.
    fn active_mix(&self) -> Option<&Mix> {
        self.mix.as_deref().filter(|_| self.settings.pinyin_mix)
    }

    fn remote_mix_active(&self) -> bool {
        self.settings.pinyin_mix
            && self.backend.is_some()
            && self.remote.as_ref().is_some_and(|remote| remote.mix_available)
    }

    /// True when `letters` start some pinyin word and mixed input is on.
    fn pinyin_prefix(&self, letters: &str) -> bool {
        self.active_mix().is_some_and(|mix| {
            mix.pinyin.has_prefix(letters) || !self.learning.phrases(letters).is_empty()
        })
    }

    fn local_english_prefix(&self, letters: &str) -> bool {
        self.english
            .as_ref()
            .is_some_and(|english| english.local_has_prefix(letters))
    }

    fn probe_prefixes(&self, letters: &str) -> QueryProbe {
        if let Some(backend) = self.backend.as_ref() {
            if let Some(probe) = backend.probe(&QueryProbeRequest {
                buffer: letters,
                settings: &self.settings,
                learning: &self.learning,
                english: self.english.as_ref().map(|english| &english.config),
            }) {
                return probe;
            }
        }
        QueryProbe {
            pinyin_prefix: self.pinyin_prefix(letters),
            english_prefix: self.local_english_prefix(letters),
        }
    }

    fn current_english_prefix(&self) -> bool {
        if let Some(remote) = self.remote.as_ref() {
            return remote.english_prefix;
        }
        self.local_english_prefix(&self.buffer)
    }

    /// True when a `z` typed with no composition starts pinyin.
    pub fn z_starts_pinyin(&self) -> bool {
        self.probe_prefixes("z").pinyin_prefix
    }

    /// True while the Windows mixed-input policy is active: the raw typed
    /// letters stay a fixed first-page candidate, four/five-key auto-finalize
    /// is off and further letters keep extending the buffer. A Shift tap uses
    /// the same switch to commit the raw text and stay in Chinese mode.
    pub fn mixed_raw_active(&self) -> bool {
        self.english.as_ref().is_some_and(|e| e.config.mixed_raw)
    }

    /// Whether a complete four-letter Wubi code commits by itself. Each input
    /// mode has its own option, as in Microsoft Wubi (`Wubi Auto-finalize
    /// Enable` and `WubiAutoFinalizeForMixEnable`).
    fn auto_finalize_now(&self) -> bool {
        if !self.staged.is_empty() || self.settings.four_code_policy == FourCodePolicy::Never {
            false
        } else if self.remote_mix_active()
            || (self.remote.is_none() && self.active_mix().is_some())
        {
            self.settings.auto_finalize_for_mix
        } else {
            self.settings.auto_finalize
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Replace settings without discarding later pages. Call [`Session::refresh`]
    /// with the lexicon when lookup/ranking options change.
    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
        self.clear_local_hints();
        self.sync_visible();
    }

    /// True while a composition (typed code string) is active.
    pub fn is_composing(&self) -> bool {
        self.composing
    }

    /// True while the composition is literal English text.
    pub fn is_inline_ascii(&self) -> bool {
        self.inline_ascii
    }

    /// Current typed code letters (composition text).
    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    /// Selected text held only in the candidate area, not yet committed.
    pub fn staged_text(&self) -> String {
        self.staged.iter().map(|part| part.word.as_str()).collect()
    }

    /// Header of the candidate area: selected text followed by active letters.
    pub fn candidate_text(&self) -> String {
        format!("{}{}", self.staged_text(), self.buffer)
    }

    fn page_size(&self) -> usize {
        self.settings.max_candidates.clamp(1, 9)
    }

    fn page_start(&self) -> usize {
        self.selected / self.page_size() * self.page_size()
    }

    fn candidate_len(&self) -> usize {
        self.remote
            .as_ref()
            .map_or(self.pool.len(), |remote| remote.total)
    }

    fn remote_item(&self, index: usize) -> Option<&QueryCandidate> {
        let remote = self.remote.as_ref()?;
        let offset = index.checked_sub(remote.start)?;
        remote.items.get(offset)
    }

    fn pool_word_at(&self, index: usize) -> Option<&str> {
        if self.remote.is_some() {
            return self.remote_item(index).map(|item| item.word.as_str());
        }
        let entry = *self.pool.get(index)?;
        match entry.kind() {
            KIND_WUBI => self.wubi_words.get(entry.index as usize).map(String::as_str),
            KIND_PINYIN => self
                .pool_mix
                .as_deref()?
                .pinyin
                .entry_word(entry.index),
            KIND_OWNED | KIND_ENGLISH => self
                .owned
                .get(entry.index as usize)
                .map(|item| item.word.as_str()),
            _ => None,
        }
    }

    fn pool_is_pinyin_at(&self, index: usize) -> bool {
        if self.remote.is_some() {
            return self.remote_item(index).is_some_and(|item| item.pinyin);
        }
        self.pool.get(index).is_some_and(|entry| entry.is_pinyin())
    }

    fn pool_is_exact_at(&self, index: usize) -> bool {
        if self.remote.is_some() {
            return self.remote_item(index).is_some_and(|item| item.exact);
        }
        self.pool.get(index).is_some_and(|entry| entry.is_exact())
    }

    fn pool_is_english_at(&self, index: usize) -> bool {
        if self.remote.is_some() {
            return self.remote_item(index).is_some_and(|item| item.english);
        }
        self.pool.get(index).is_some_and(|entry| entry.is_english())
    }

    fn candidate_flags_at(&self, index: usize) -> Option<(bool, bool)> {
        if self.remote.is_some() {
            let item = self.remote_item(index)?;
            return Some((item.pinyin, item.english));
        }
        let entry = self.pool.get(index)?;
        Some((entry.is_pinyin(), entry.is_english()))
    }

    fn first_is_pinyin(&self) -> bool {
        if let Some(remote) = self.remote.as_ref() {
            return remote.top_pinyin;
        }
        self.pool.first().is_some_and(|entry| entry.is_pinyin())
    }

    fn any_wubi_candidate(&self) -> bool {
        if let Some(remote) = self.remote.as_ref() {
            return remote.has_wubi;
        }
        self.pool
            .iter()
            .any(|entry| !entry.is_pinyin() && !entry.is_english())
    }

    fn clear_pool(&mut self) {
        self.query_total_override = None;
        self.query_partial = false;
        self.pool.clear();
        self.wubi_words.clear();
        self.owned.clear();
        self.pool_mix = None;
        self.remote = None;
        self.remote_hints.clear();
        self.clear_local_hints();
        self.visible.clear();
        self.visible_start = 0;
    }

    /// Visible page, numbered locally from 1 for both TSF and CLI consumers.
    pub fn candidates(&self) -> &[Candidate] {
        let rel = self.page_start().saturating_sub(self.visible_start);
        let end = rel.saturating_add(self.page_size()).min(self.visible.len());
        self.visible.get(rel..end).unwrap_or(&[])
    }

    /// Candidates starting at the current keyboard page, for expanded views.
    /// The view limit never changes keyboard page size or candidate ordering.
    pub fn display_candidates(&self, limit: usize) -> &[Candidate] {
        let rel = self.page_start().saturating_sub(self.visible_start);
        let end = rel.saturating_add(limit).min(self.visible.len());
        self.visible.get(rel..end).unwrap_or(&[])
    }

    /// Separate Wubi from pinyin without adding selectable entries.
    pub fn candidate_group_start(&self, offset: usize) -> bool {
        if !self.settings.group_candidates || offset == 0 { return false; }
        let Some(i) = self.page_start().checked_add(offset) else { return false; };
        let Some(current) = self.candidate_flags_at(i) else { return false; };
        let Some(previous) = i.checked_sub(1).and_then(|p| self.candidate_flags_at(p)) else {
            return false;
        };
        current.0 != previous.0
    }

    /// Whether the active candidate list spans more than one page.
    pub fn has_multiple_pages(&self) -> bool {
        self.composing && self.candidate_len() > self.page_size()
    }

    /// Zero-based index of the page holding the selected candidate.
    pub fn page_index(&self) -> usize {
        if self.candidate_len() == 0 {
            0
        } else {
            self.selected / self.page_size()
        }
    }

    /// Number of candidate pages; 0 when there are no candidates.
    pub fn page_count(&self) -> usize {
        let len = self.candidate_len();
        if len == 0 {
            0
        } else {
            len.div_ceil(self.page_size())
        }
    }

    /// Page-local index of the selected candidate.
    pub fn selected(&self) -> usize {
        self.selected % self.page_size()
    }

    fn is_mixed_original_at(&self, index: usize) -> bool {
        // Only literal input equals the buffer without being an exact
        // dictionary match: prefix suggestions always extend the buffer.
        self.mixed_raw_active()
            && index <= 1
            && self.pool_is_english_at(index)
            && !self.pool_is_exact_at(index)
            && self.pool_word_at(index) == Some(self.buffer.as_str())
    }

    /// Whether the candidate at this page-relative offset is the literal input.
    pub fn candidate_is_original(&self, offset: usize) -> bool {
        self.page_start()
            .checked_add(offset)
            .is_some_and(|index| self.is_mixed_original_at(index))
    }

    fn apply_remote_page(&mut self, page: QueryPage) {
        self.pool.clear();
        self.wubi_words.clear();
        self.owned.clear();
        self.pool_mix = None;
        self.remote_hints.clear();
        for item in &page.candidates {
            self.remote_hints.insert(
                (item.word.clone(), item.pinyin, item.english),
                item.hint.clone(),
            );
        }
        self.remote = Some(RemoteWindow {
            total: page.total,
            start: page.start,
            items: page.candidates,
            has_wubi: page.has_wubi,
            top_pinyin: page.top_pinyin,
            mix_available: page.mix_available,
            english_prefix: page.english_prefix,
            exact_count: page.exact_count,
            exact_top: page.exact_top,
            generation: page.generation,
        });
        self.visible.clear();
        self.visible_start = page.start;
    }

    fn fetch_remote(&mut self, start: usize, limit: usize) -> bool {
        let Some(backend) = self.backend.clone() else {
            return false;
        };
        let request = QueryRequest {
            buffer: &self.buffer,
            settings: &self.settings,
            learning: &self.learning,
            staged_nonempty: !self.staged.is_empty() || self.query_staged,
            english: self.english.as_ref().map(|english| &english.config),
            start,
            limit,
        };
        match backend.query(&request) {
            Some(page) => {
                self.apply_remote_page(page);
                true
            }
            None => false,
        }
    }

    fn refresh_remote(&mut self) -> bool {
        if !self.fetch_remote(0, VISIBLE_WINDOW) {
            return false;
        }
        if let Some(remote) = self.remote.as_ref() {
            self.visible_start = remote.start;
        }
        self.materialize_remote_visible();
        true
    }

    /// Recompute candidates for the current buffer.
    pub fn refresh(&mut self, lex: &Lexicon) {
        self.query_total_override = None;
        self.query_partial = false;
        if self.buffer.is_empty() || self.inline_ascii {
            self.clear_pool();
            self.selected = 0;
            return;
        }
        if self.backend.is_some() {
            if self.refresh_remote() {
                // Service pages do not need the host-local parsed English
                // vocabulary; release it again after a fallback period.
                if let Some(english) = self.english.as_mut() {
                    english.release_local();
                }
                self.selected = 0;
                self.sync_visible();
                return;
            }
            // The service failed; keep the composition and fall back locally.
            self.remote = None;
            self.remote_hints.clear();
            if let Some(english) = self.english.as_mut() {
                english.ensure_local();
            }
        }
        // With wildcard_z enabled `lookup` treats a non-leading 'z' as a
        // wildcard (see `wubi_lex::normalize_code`); without it `type_letter`
        // only appends 'z' for pinyin. Pinyin longer than a code finds no
        // Wubi words.
        let compact = lex.lookup_compact(&self.buffer, self.settings.dedup_candidates);
        let mut wubi_words = std::mem::take(&mut self.wubi_words);
        wubi_words.clear();
        wubi_words.reserve(compact.len());
        let mut wubi_entries = Vec::with_capacity(compact.len());
        for candidate in compact {
            let index = wubi_words.len() as u32;
            wubi_words.push(candidate.word);
            wubi_entries.push(PoolEntry::wubi(
                index,
                candidate.code,
                candidate.code_len,
                candidate.weight,
                candidate.exact,
            ));
        }
        let (list, owned) = match self.active_mix() {
            Some(mix) => self.mixed(wubi_entries, &wubi_words, mix),
            None => (
                wubi_entries
                    .into_iter()
                    .map(|entry| {
                        let source = if entry.is_exact() {
                            CandidateSource::WubiExact
                        } else {
                            CandidateSource::WubiPrefix
                        };
                        RankedEntry {
                            entry,
                            source,
                            count: 0,
                        }
                    })
                    .collect(),
                Vec::new(),
            ),
        };
        self.wubi_words = wubi_words;
        self.owned = owned;
        self.clear_local_hints();
        self.pool.clear();
        self.pool.reserve(list.len());
        for item in list {
            self.pool.push(item.entry);
        }
        self.pool_mix = if self.settings.pinyin_mix {
            self.mix.clone()
        } else {
            None
        };
        self.add_english_candidates();
        // A new query starts on page one; no candidate is lost to a UI limit.
        self.selected = 0;
        self.materialize_visible();
    }

    /// Rebuild the materialized window when the keyboard page changes.
    fn sync_visible(&mut self) -> bool {
        if self.remote.is_some() {
            let start = self.page_start();
            let needs_fetch = self
                .remote
                .as_ref()
                .is_none_or(|remote| remote.start != start);
            if needs_fetch && !self.fetch_remote(start, VISIBLE_WINDOW) {
                return false;
            }
            self.materialize_remote_visible();
            return true;
        }
        if self.visible_start != self.page_start() || self.visible_start > self.pool.len() {
            self.materialize_visible();
        } else {
            self.resolve_visible_codes();
        }
        true
    }

    fn materialize_remote_visible(&mut self) {
        let start = self.page_start();
        let Some(remote) = self.remote.as_ref() else { return; };
        if remote.start != start {
            return;
        }
        let end = start.saturating_add(VISIBLE_WINDOW).min(remote.total);
        self.visible.clear();
        self.visible_start = start;
        for index in start..end {
            let Some(item) = self.remote_item(index) else { break; };
            self.visible.push(Candidate {
                word: item.word.clone(),
                code: item.code.clone(),
                weight: item.weight,
                exact: item.exact,
                pinyin: item.pinyin,
                english: item.english,
            });
        }
    }

    /// Materialize only the current page plus a bounded expanded-view window.
    fn materialize_visible(&mut self) {
        let start = self.page_start();
        let end = start.saturating_add(VISIBLE_WINDOW).min(self.pool.len());
        let mut visible = std::mem::take(&mut self.visible);
        visible.clear();
        visible.reserve(end.saturating_sub(start));
        for index in start..end {
            let entry = self.pool[index];
            let Some(word) = self.pool_word_at(index).map(str::to_owned) else {
                continue;
            };
            visible.push(Candidate {
                word,
                code: if entry.kind() == KIND_WUBI {
                    entry.code_str()
                } else {
                    String::new()
                },
                weight: entry.rank,
                exact: entry.is_exact(),
                pinyin: entry.is_pinyin(),
                english: entry.is_english(),
            });
        }
        self.visible = visible;
        self.visible_start = start;
        self.resolve_visible_codes();
    }

    /// Fill Wubi code hints only for the page that can currently be seen.
    /// Reverse lookups for the rest of the pool are deferred until the user
    /// pages to them or asks for a hint.
    fn resolve_visible_codes(&mut self) {
        if !self.settings.candidate_encoding {
            return;
        }
        let end = self.page_size().min(self.visible.len());
        let Some(mix) = self.mix.as_deref() else { return; };
        for candidate in &mut self.visible[..end] {
            if candidate.pinyin && candidate.code.is_empty() {
                candidate.code = mix.codes.code(&candidate.word).unwrap_or_default();
            }
        }
    }

    fn collect_english_entries(
        &self,
        pool_empty: bool,
    ) -> Option<(bool, u32, bool, Vec<(String, bool)>)> {
        let e = self.english.as_ref()?;
        if !self.staged.is_empty() || self.query_staged {
            return None;
        }
        let mixed_raw = e.config.mixed_raw;
        let candidates = e.config.candidates;
        if !candidates {
            return None;
        }
        let customary_case = e.config.customary_case;
        let personal_present = candidates && e.personal().exact(&self.buffer).is_some();
        let exact = if candidates {
            e.personal().exact(&self.buffer).or_else(|| e.builtin().exact(&self.buffer))
        } else {
            None
        };
        let mut entries: Vec<(String, bool)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut dictionary_matches = 0usize;
        if let Some(hit) = exact {
            push_english_entry(&mut entries, &mut seen, customary_case, hit.key, hit.spelling, true);
            dictionary_matches = 1;
        }
        if candidates {
            // Preserve the documented fallback: in Wubi-first mode a typed
            // prefix is never auto-completed on Space; raw text leads and the
            // suggestions stay explicitly selectable. In smart/English modes
            // the frequency-ranked completions lead and raw text follows.
            let raw_allowed = exact.is_none() && e.config.raw && (pool_empty || e.config.learn);
            let raw_first = raw_allowed && e.config.mode == 0;
            if raw_first && !mixed_raw {
                push_english_entry(&mut entries, &mut seen, customary_case, &self.buffer, &self.buffer, true);
            }
            if dictionary_matches < ENGLISH_SUGGESTION_LIMIT {
                for lexicon in [e.personal(), e.builtin()] {
                    for hit in lexicon.lookup(&self.buffer, ENGLISH_SUGGESTION_LIMIT) {
                        if dictionary_matches >= ENGLISH_SUGGESTION_LIMIT {
                            break;
                        }
                        if seen.iter().any(|existing| existing == hit.key) {
                            continue;
                        }
                        push_english_entry(&mut entries, &mut seen, customary_case, hit.key, hit.spelling, hit.exact);
                        dictionary_matches += 1;
                    }
                }
            }
            if raw_allowed && !raw_first && !mixed_raw && !seen.iter().any(|key| key == &self.buffer) {
                entries.push((self.buffer.clone(), true));
            }
        }
        let prioritized = dictionary_matches > 0 || personal_present;
        Some((personal_present, e.config.mode, prioritized, entries))
    }

    fn insert_english_entry(&mut self, at: usize, (word, exact): (String, bool)) -> bool {
        if self
            .pool
            .iter()
            .enumerate()
            .any(|(index, _)| self.pool_word_at(index) == Some(word.as_str()))
        {
            return false;
        }
        self.insert_distinct_english_entry(at, word, exact);
        true
    }

    fn insert_distinct_english_entry(&mut self, at: usize, word: String, exact: bool) {
        let owned_index = self.owned.len() as u32;
        self.owned.push(OwnedPoolEntry {
            word,
            initials: String::new(),
        });
        self.pool.insert(at, PoolEntry::english(owned_index, exact));
    }

    fn mixed_english_slot(
        &self,
        entries: &mut std::iter::Peekable<impl Iterator<Item = (String, bool)>>,
    ) -> Option<(String, bool)> {
        if !self.mixed_raw_active() {
            return None;
        }
        if entries.peek().is_some_and(|(_, exact)| *exact) {
            // A dictionary match takes the English slot, not a duplicate
            // literal candidate. Shift is still available for literal input.
            entries.next()
        } else if mixed_original_visible(&self.buffer, entries.peek().is_some()) {
            Some((self.buffer.clone(), false))
        } else {
            None
        }
    }

    fn add_english_candidates(&mut self) {
        let (personal_present, mode, prioritized, entries) = self
            .collect_english_entries(self.pool.is_empty())
            .unwrap_or_default();
        let mut entries = entries.into_iter().peekable();
        let mut front = usize::from(self.mixed_raw_active() && !self.pool.is_empty());
        if let Some((word, exact)) = self.mixed_english_slot(&mut entries) {
            // Keep the leading Chinese candidate even in English-first mode.
            // An English entry is a separate choice from a same-text Wubi entry.
            self.insert_distinct_english_entry(front, word, exact);
            front += 1;
        }
        let mut at = if prioritized && mode == 2 {
            front
        } else if prioritized && (mode == 1 || personal_present) && self.buffer.len() > 2 {
            self.pool
                .iter()
                .enumerate()
                .rev()
                .find(|(_, entry)| !entry.is_pinyin() && entry.is_exact())
                .map_or(front, |(index, _)| index + 1)
        } else {
            self.pool.len()
        }
        .max(front);
        for entry in entries {
            if self.insert_english_entry(at, entry) {
                at += 1;
            }
        }
    }

    /// Code shown after a candidate (编码互查): the pinyin of a Wubi word, the
    /// Wubi code of a pinyin word. `None` when the option is off, the pinyin
    /// data is not loaded, or the word has no such code.
    pub fn hint(&self, candidate: &Candidate) -> Option<String> {
        if self.remote.is_some() {
            return self
                .remote_hints
                .get(&(candidate.word.clone(), candidate.pinyin, candidate.english))
                .cloned()
                .flatten();
        }
        if candidate.pinyin {
            if !self.settings.candidate_encoding {
                return None;
            }
            if !candidate.code.is_empty() {
                return Some(candidate.code.clone());
            }
            if let Some(hint) = self.pinyin_hints.borrow().get(candidate.word.as_str()) {
                return hint.clone();
            }
            let hint = self
                .mix
                .as_deref()
                .and_then(|mix| mix.codes.code(&candidate.word));
            self.pinyin_hints
                .borrow_mut()
                .insert(candidate.word.clone(), hint.clone());
            return hint;
        }
        if !self.settings.pinyin_hint {
            return None;
        }
        if let Some(hint) = self.wubi_hints.borrow().get(candidate.word.as_str()) {
            return hint.clone();
        }
        let hint = self
            .mix
            .as_deref()
            .and_then(|mix| mix.pinyin.pinyin_of(&candidate.word))
            .map(str::to_string);
        self.wubi_hints
            .borrow_mut()
            .insert(candidate.word.clone(), hint.clone());
        hint
    }

    /// Rank the full pool before paging. Source and actual reading travel together.
    /// Stable sorts preserve Wubi code-table order under every ranking policy.
    fn mixed(
        &self,
        wubi: Vec<PoolEntry>,
        wubi_words: &[String],
        mix: &Mix,
    ) -> (Vec<RankedEntry>, Vec<OwnedPoolEntry>) {
        let (wubi_exact, wubi_prefix): (Vec<_>, Vec<_>) =
            wubi.into_iter().partition(|entry| entry.is_exact());
        let counts_empty = self.learning.counts_is_empty();
        let mut any_count = false;
        // Rank and deduplicate before paging, including words beyond the
        // former fixed pool. Carry the actual reading, not a reverse guess.
        // Exact matches are collected per source bucket; within each bucket
        // visit order is already frequency/rank order.
        let mut pinyin_learned = Vec::new();
        let mut pinyin_full = Vec::new();
        let mut pinyin_mixed = Vec::new();
        let mut pinyin_initials = Vec::new();
        let mut pinyin_prefix = Vec::new();
        mix.pinyin
            .visit_indexed_matches(&self.buffer, usize::MAX, |entry_index, m| {
                let count = if counts_empty { 0 } else { self.learning.count(m.word) };
                if count > 0 {
                    any_count = true;
                }
                let entry = PoolEntry::pinyin(entry_index, m.rank, m.exact);
                if m.exact {
                    let source = if count > 0 {
                        CandidateSource::LearnedPinyin
                    } else if m.preferred_reading {
                        CandidateSource::FullPinyin
                    } else if !m.initials.is_empty() && m.initials == self.buffer {
                        CandidateSource::Initials
                    } else {
                        CandidateSource::MixedPinyin
                    };
                    let item = RankedEntry {
                        entry,
                        source,
                        count,
                    };
                    match source {
                        CandidateSource::LearnedPinyin => pinyin_learned.push(item),
                        CandidateSource::FullPinyin => pinyin_full.push(item),
                        CandidateSource::MixedPinyin => pinyin_mixed.push(item),
                        CandidateSource::Initials => pinyin_initials.push(item),
                        _ => unreachable!(),
                    }
                } else {
                    pinyin_prefix.push(RankedEntry {
                        entry,
                        source: CandidateSource::PinyinPrefix,
                        count,
                    });
                }
            });
        let mut owned = Vec::new();
        let (user_exact, user_prefix): (Vec<_>, Vec<_>) = self
            .learning
            .phrases(&self.buffer)
            .into_iter()
            .map(|(initials, word, _)| {
                let count = if counts_empty { 0 } else { self.learning.count(word) };
                if count > 0 {
                    any_count = true;
                }
                let exact = initials == self.buffer;
                let owned_index = owned.len() as u32;
                owned.push(OwnedPoolEntry {
                    word: word.to_string(),
                    initials: initials.to_string(),
                });
                RankedEntry {
                    entry: PoolEntry::owned(owned_index, exact),
                    source: if exact {
                        CandidateSource::LearnedPinyin
                    } else {
                        CandidateSource::PinyinPrefix
                    },
                    count,
                }
            })
            .partition(|item| item.entry.is_exact());
        let capacity = wubi_exact.len()
            + wubi_prefix.len()
            + user_exact.len()
            + user_prefix.len()
            + pinyin_learned.len()
            + pinyin_full.len()
            + pinyin_mixed.len()
            + pinyin_initials.len()
            + pinyin_prefix.len();
        let mut list = Vec::with_capacity(capacity);
        // If this query has no learned counts at all, the stable sort key only
        // depends on source rank, so concatenate buckets directly instead of
        // sorting the full candidate pool.
        if counts_empty || !any_count {
            let pinyin_first = self.settings.candidate_order == CandidateOrder::PinyinFirst;
            if pinyin_first {
                list.extend(user_exact);
                list.extend(pinyin_learned);
                list.extend(pinyin_full);
                list.extend(pinyin_mixed);
                list.extend(pinyin_initials);
                list.extend(user_prefix);
                list.extend(pinyin_prefix);
                list.extend(wubi_exact.into_iter().map(|entry| RankedEntry {
                    entry,
                    source: CandidateSource::WubiExact,
                    count: 0,
                }));
                list.extend(wubi_prefix.into_iter().map(|entry| RankedEntry {
                    entry,
                    source: CandidateSource::WubiPrefix,
                    count: 0,
                }));
            } else {
                list.extend(wubi_exact.into_iter().map(|entry| RankedEntry {
                    entry,
                    source: CandidateSource::WubiExact,
                    count: 0,
                }));
                list.extend(wubi_prefix.into_iter().map(|entry| RankedEntry {
                    entry,
                    source: CandidateSource::WubiPrefix,
                    count: 0,
                }));
                list.extend(user_exact);
                list.extend(pinyin_learned);
                list.extend(pinyin_full);
                list.extend(pinyin_mixed);
                list.extend(pinyin_initials);
                list.extend(user_prefix);
                list.extend(pinyin_prefix);
            }
        } else {
            list.extend(wubi_exact.into_iter().map(|entry| RankedEntry {
                entry,
                source: CandidateSource::WubiExact,
                count: 0,
            }));
            list.extend(wubi_prefix.into_iter().map(|entry| RankedEntry {
                entry,
                source: CandidateSource::WubiPrefix,
                count: 0,
            }));
            list.extend(user_exact);
            list.extend(pinyin_learned);
            list.extend(pinyin_full);
            list.extend(pinyin_mixed);
            list.extend(pinyin_initials);
            list.extend(user_prefix);
            list.extend(pinyin_prefix);
            // One stable sort below preserves the lexicon order for ties.
            list.sort_by_cached_key(|item| {
                let rank = item.source as u8;
                let count = item.count;
                match self.settings.candidate_order {
                    CandidateOrder::WubiFirst => (0, rank, Reverse(count)),
                    CandidateOrder::PinyinFirst => {
                        (0, if item.entry.is_pinyin() { rank - 2 } else { rank + 5 }, Reverse(count))
                    }
                    CandidateOrder::Frequency => (u32::MAX - count, rank, Reverse(0)),
                }
            });
        }
        if self.settings.dedup_candidates {
            let keep: Vec<bool> = {
                let mut seen = wubi_lex::hash::fast_set::<&str>(list.len());
                list.iter()
                    .map(|item| {
                        seen.insert(pool_entry_word(&item.entry, wubi_words, &owned, mix))
                    })
                    .collect()
            };
            let mut index = 0;
            list.retain(|_| {
                let keep_item = keep[index];
                index += 1;
                keep_item
            });
        }
        // Reserve one first-page slot for pinyin only when Wubi *prefixes*
        // would fill it. Exact Wubi candidates never lose their priority.
        let size = self.page_size();
        if self.settings.candidate_order == CandidateOrder::WubiFirst
            && size > 1
            && list.iter().take(size).any(|item| item.source == CandidateSource::WubiPrefix)
            && list.iter().take(size).all(|item| !item.entry.is_pinyin())
        {
            if let Some(index) = list.iter().position(|item| item.entry.is_pinyin()) {
                if index >= size {
                    let candidate = list.remove(index);
                    list.insert(size - 1, candidate);
                }
            }
        }
        (list, owned)
    }

    /// Top-N form of [`Session::mixed`] for common single/double-letter
    /// queries without loaded frequency counts, Wubi-first order and word
    /// dedup. It computes the exact total and the requested prefix window in
    /// one pass over the matches while keeping only the bounded prefix entries.
    fn mixed_window(
        &self,
        wubi: Vec<PoolEntry>,
        wubi_words: &[String],
        mix: &Mix,
        window: usize,
    ) -> (Vec<PoolEntry>, Vec<OwnedPoolEntry>, usize) {
        let window = window.max(1);
        let phrases: Vec<(String, String, u32)> = self
            .learning
            .phrases(&self.buffer)
            .into_iter()
            .map(|(initials, word, count)| (initials.to_owned(), word.to_owned(), count))
            .collect();
        let mut owned = Vec::with_capacity(phrases.len() + ENGLISH_SUGGESTION_LIMIT);
        let mut phrase_refs: Vec<(usize, bool)> = Vec::with_capacity(phrases.len());
        for (index, (initials, word, _)) in phrases.iter().enumerate() {
            owned.push(OwnedPoolEntry {
                word: word.clone(),
                initials: initials.clone(),
            });
            phrase_refs.push((index, initials == &self.buffer));
        }
        let bucket_cap = window.saturating_add(phrases.len());
        let estimate = wubi
            .len()
            .saturating_mul(2)
            .saturating_add(phrases.len())
            .saturating_add(1024);
        // One set serves both the exact union total and WubiFirst dedup
        // precedence. Non-exact pinyin words that collide with a user prefix
        // are withheld until the user-prefix bucket has been processed, so
        // the older source wins exactly as in the full dedup pass.
        let mut user_prefix_words = wubi_lex::hash::fast_set::<&str>(phrases.len() + 1);
        for &(index, exact) in &phrase_refs {
            if !exact {
                user_prefix_words.insert(phrases[index].1.as_str());
            }
        }
        let mut seen = wubi_lex::hash::fast_set::<&str>(estimate);
        for word in wubi_words {
            seen.insert(word.as_str());
        }
        let mut user_exact = Vec::new();
        for &(index, exact) in &phrase_refs {
            if !exact {
                continue;
            }
            let word = phrases[index].1.as_str();
            if seen.insert(word) {
                user_exact.push(PoolEntry::owned(index as u32, true));
            }
        }
        let mut pinyin_full: Vec<PoolEntry> = Vec::new();
        let mut pinyin_mixed: Vec<PoolEntry> = Vec::new();
        let mut pinyin_initials: Vec<PoolEntry> = Vec::new();
        let mut pinyin_prefix_candidates: Vec<PoolEntry> = Vec::new();
        mix.pinyin
            .visit_indexed_matches(&self.buffer, usize::MAX, |entry_index, m| {
                if m.exact {
                    let source = if m.preferred_reading {
                        CandidateSource::FullPinyin
                    } else if !m.initials.is_empty() && m.initials == self.buffer {
                        CandidateSource::Initials
                    } else {
                        CandidateSource::MixedPinyin
                    };
                    if seen.insert(m.word) {
                        let entry = PoolEntry::pinyin(entry_index, m.rank, true);
                        let bucket = match source {
                            CandidateSource::FullPinyin => &mut pinyin_full,
                            CandidateSource::MixedPinyin => &mut pinyin_mixed,
                            CandidateSource::Initials => &mut pinyin_initials,
                            _ => unreachable!(),
                        };
                        if bucket.len() < bucket_cap {
                            bucket.push(entry);
                        }
                    }
                } else if !user_prefix_words.contains(m.word) {
                    let fresh = seen.insert(m.word);
                    if fresh && pinyin_prefix_candidates.len() < window {
                        pinyin_prefix_candidates.push(PoolEntry::pinyin(entry_index, m.rank, false));
                    }
                }
            });
        let mut user_prefix = Vec::new();
        for &(index, exact) in &phrase_refs {
            if exact {
                continue;
            }
            let word = phrases[index].1.as_str();
            if seen.insert(word) && user_prefix.len() < bucket_cap {
                user_prefix.push(PoolEntry::owned(index as u32, false));
            }
        }
        let pinyin_prefix = pinyin_prefix_candidates;
        let first_pinyin = user_exact
            .first()
            .or_else(|| pinyin_full.first())
            .or_else(|| pinyin_mixed.first())
            .or_else(|| pinyin_initials.first())
            .or_else(|| user_prefix.first())
            .or_else(|| pinyin_prefix.first())
            .copied();
        let mut prefix = Vec::with_capacity(window);
        for entry in &wubi {
            if prefix.len() >= window {
                break;
            }
            prefix.push(*entry);
        }
        for bucket in [
            &user_exact,
            &pinyin_full,
            &pinyin_mixed,
            &pinyin_initials,
            &user_prefix,
            &pinyin_prefix,
        ] {
            for &entry in bucket {
                if prefix.len() >= window {
                    break;
                }
                prefix.push(entry);
            }
            if prefix.len() >= window {
                break;
            }
        }
        // Wubi-first keeps an exact Wubi candidate ahead of pinyin, but when
        // the first page would otherwise be all Wubi prefixes, the first
        // pinyin candidate reserves the last slot of that page.
        let size = self.page_size();
        if self.settings.candidate_order == CandidateOrder::WubiFirst
            && size > 1
            && size <= window
            && wubi.len() >= size
            && wubi.iter().take(size).any(|entry| !entry.is_exact())
        {
            if let Some(first_pinyin) = first_pinyin {
                let index = wubi.len();
                if index < window && index < prefix.len() {
                    prefix.remove(index);
                    prefix.insert(size - 1, first_pinyin);
                } else {
                    prefix.insert(size - 1, first_pinyin);
                    prefix.truncate(window);
                }
            }
        }
        let mut total = seen.len();
        let (_, _, _, entries) = self.collect_english_entries(seen.is_empty()).unwrap_or_default();
        let mut entries = entries.into_iter().peekable();
        let mut seen_english = Vec::new();
        if let Some((word, exact)) = self.mixed_english_slot(&mut entries) {
            total += 1;
            let at = usize::from(!seen.is_empty());
            seen_english.push(word.clone());
            if at < window {
                let index = owned.len() as u32;
                owned.push(OwnedPoolEntry { word, initials: String::new() });
                prefix.insert(at, PoolEntry::english(index, exact));
                prefix.truncate(window);
            }
        }
        for (word, exact) in entries {
            if seen.contains(word.as_str()) || seen_english.iter().any(|seen| seen == &word) {
                continue;
            }
            seen_english.push(word.clone());
            total += 1;
            if prefix.len() < window {
                let owned_index = owned.len() as u32;
                owned.push(OwnedPoolEntry { word, initials: String::new() });
                prefix.push(PoolEntry::english(owned_index, exact));
            }
        }
        (prefix, owned, total)
    }

    /// Feed a letter key. Non-letter keys return `consumed = false`.
    pub fn type_letter(&mut self, ch: char, lex: &Lexicon) -> Outcome {
        self.english_learning = None;
        if !ch.is_ascii_alphabetic() {
            return Outcome::ignored();
        }
        if self.inline_ascii {
            return self.push_ascii(ch);
        }
        let lower = ch.to_ascii_lowercase();
        let mixed_raw = self.mixed_raw_active();
        self.next_buffer.clear();
        self.next_buffer.push_str(&self.buffer);
        self.next_buffer.push(lower);
        let probe = self.probe_prefixes(&self.next_buffer);
        let pinyin_next = probe.pinyin_prefix;
        let english_continuation = self.staged.is_empty() && self.english.as_ref().is_some_and(|e| {
            let known = e.config.candidates && probe.english_prefix;
            let wubi = self.buffer.len() == MAX_CODE_LEN && self.any_wubi_candidate();
            if wubi { e.config.mode != 0 && e.config.protect && known } else { e.config.raw || known }
        });
        if lower == 'z' && !self.settings.wildcard_z && !pinyin_next && !english_continuation && !mixed_raw {
            return if self.buffer.is_empty() {
                Outcome::ignored()
            } else {
                Outcome::consumed_only()
            };
        }
        // 'z' cannot start a code; unless it starts pinyin, leave the key
        // unconsumed so the application receives the literal character.
        if self.buffer.is_empty() && lower == 'z' && !pinyin_next && !english_continuation && !mixed_raw {
            return Outcome::ignored();
        }
        // Only Wubi can finalize on overflow. Keep a mistyped pinyin tail
        // editable instead of selecting the previous match on the user's behalf.
        let pinyin_top = self.first_is_pinyin();
        if self.buffer.len() >= MAX_CODE_LEN && (mixed_raw || pinyin_next || pinyin_top || english_continuation) {
            let limit = if mixed_raw || english_continuation {
                wubi_lex::english::MAX_ENGLISH_WORD_LEN
            } else {
                MAX_PINYIN_LEN
            };
            if self.buffer.len() >= limit {
                return Outcome::consumed_only();
            }
            self.buffer.push(lower);
            self.refresh(lex);
            return Outcome {
                consumed: true,
                commit: None,
                cancelled: false,
                changed: true,
            };
        }
        if self.buffer.len() >= MAX_CODE_LEN {
            // A full code with no match is dropped and the letter starts a new
            // code, so typing continues (librime `auto_clear: max_length`).
            if self.candidate_len() == 0 {
                // A staged phrase must not silently lose the unfinished tail.
                // Keep it editable; ordinary Wubi retains its auto-clear rule.
                if !self.staged.is_empty() {
                    if self.buffer.len() >= MAX_PINYIN_LEN {
                        return Outcome::consumed_only();
                    }
                    self.buffer.push(lower);
                    self.refresh(lex);
                    return Outcome {
                        consumed: true,
                        changed: true,
                        ..Outcome::default()
                    };
                }
                self.buffer.clear();
                self.buffer.push(lower);
                self.composing = true;
                self.refresh(lex);
                return Outcome {
                    consumed: true,
                    commit: None,
                    cancelled: false,
                    changed: true,
                };
            }
            // Buffer full: optional 5th-key auto-finalize, then start over
            // with the new letter as the first code letter.
            if self.settings.auto_finalize_at_5th_key {
                if self.pool_is_pinyin_at(self.selected) {
                    return Outcome::consumed_only();
                }
                if !self.staged.is_empty() {
                    self.stage(self.selected);
                    self.buffer.push(lower);
                    self.refresh(lex);
                    return Outcome {
                        consumed: true,
                        changed: true,
                        ..Outcome::default()
                    };
                }
                if self.selected < self.candidate_len() {
                    let top_word = self.pool_word_at(self.selected).unwrap_or_default().to_owned();
                    self.learn(&top_word);
                    self.reset();
                    self.buffer.push(lower);
                    self.composing = true;
                    self.refresh(lex);
                    return Outcome {
                        consumed: true,
                        commit: Some(top_word),
                        cancelled: false,
                        changed: true,
                    };
                }
            }
            return Outcome::consumed_only();
        }
        self.buffer.push(lower);
        self.composing = true;
        self.refresh(lex);
        let protected = self.english.as_ref().is_some_and(|e| {
            e.config.mode != 0
                && e.config.protect
                && e.config.candidates
                && self.current_english_prefix()
        });
        if self.buffer.len() == MAX_CODE_LEN && !mixed_raw && self.auto_finalize_now() && !protected {
            // Query independently of ranking/display dedup: pinyin-first may
            // hide an identical Wubi word, and later pages still count.
            let exact_top = if let Some(remote) = self.remote.as_ref() {
                remote.exact_top.clone().filter(|_| {
                    self.settings.four_code_policy == FourCodePolicy::Always
                        || remote.exact_count == 1
                })
            } else {
                let exact = lex.lookup_exact(&self.buffer);
                exact
                    .first()
                    .filter(|_| {
                        self.settings.four_code_policy == FourCodePolicy::Always
                            || exact.len() == 1
                    })
                    .map(|candidate| candidate.word.clone())
            };
            if let Some(top) = exact_top {
                self.reset();
                return Outcome {
                    consumed: true,
                    commit: Some(top),
                    cancelled: false,
                    changed: true,
                };
            }
        }
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    /// Feed Backspace.
    pub fn backspace(&mut self, lex: &Lexicon) -> Outcome {
        if !self.composing {
            return Outcome::ignored();
        }
        if self.buffer.is_empty() {
            if let Some(part) = self.staged.pop() {
                self.buffer = part.input;
                // Staged selections originated in code mode. Inline ASCII
                // must not suppress lookup or turn the restored code literal.
                self.inline_ascii = false;
                self.inline_from.clear();
                self.refresh(lex);
                return Outcome {
                    consumed: true,
                    changed: true,
                    ..Outcome::default()
                };
            }
            return Outcome::ignored();
        }
        self.buffer.pop();
        if self.buffer.is_empty() && self.staged.is_empty() {
            self.reset();
            return Outcome {
                consumed: true,
                commit: None,
                cancelled: true,
                changed: true,
            };
        }
        self.refresh(lex);
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    /// Feed Space: commit the staged phrase and current selection together.
    pub fn space(&mut self) -> Outcome {
        self.english_learning = None;
        if self.inline_ascii {
            let text = format!("{} ", self.buffer);
            return self.commit_word(text);
        }
        if !self.composing {
            return Outcome::ignored();
        }
        if self.buffer.is_empty() && !self.staged.is_empty() {
            return self.commit_word(String::new());
        }
        if self.candidate_len() == 0 {
            if self.staged.is_empty() && self.english.as_ref().is_some_and(|e| e.config.raw) {
                let mut raw = self.buffer.clone();
                if self.english.as_ref().is_some_and(|e| e.config.space) { raw.push(' '); }
                return self.commit_word(raw);
            }
            return if self.staged.is_empty() { Outcome::ignored() } else { Outcome::consumed_only() };
        }
        if self.is_mixed_original_at(self.selected) {
            return self.commit_original();
        }
        let word = self.pool_word_at(self.selected).unwrap_or_default().to_owned();
        let append_space = self.pool_is_english_at(self.selected)
            && self.pool_is_exact_at(self.selected)
            && self.english.as_ref().is_some_and(|e| e.config.space);
        self.commit_word(if append_space { format!("{word} ") } else { word })
    }

    /// Feed a digit `1..=9`: stage pinyin, but commit standalone Wubi as before.
    pub fn digit(&mut self, digit: u32) -> Outcome {
        self.english_learning = None;
        if self.inline_ascii {
            return match char::from_digit(digit, 10) {
                Some(ch) => self.push_ascii(ch),
                None => Outcome::ignored(),
            };
        }
        if !self.composing || !(1..=9).contains(&digit) || digit as usize > self.candidates().len()
        {
            return Outcome::ignored();
        }
        self.select_candidate((digit - 1) as usize)
    }

    /// Select an offset from the current page, including expanded-view items.
    /// Shares the digit path: pinyin/phrases stage, standalone Wubi commits.
    pub fn select_candidate(&mut self, offset: usize) -> Outcome {
        if !self.composing || self.inline_ascii {
            return Outcome::ignored();
        }
        let Some(index) = self.page_start().checked_add(offset) else {
            return Outcome::ignored();
        };
        if self.is_mixed_original_at(index) {
            return self.commit_original();
        }
        match self.candidate_flags_at(index) {
            Some((pinyin, english)) => {
                if english {
                    let word = self.pool_word_at(index).unwrap_or_default().to_owned();
                    let learn = self.english.as_ref().is_some_and(|e| e.config.learn);
                    let text = if self.english.as_ref().is_some_and(|e| e.config.space) {
                        format!("{word} ")
                    } else {
                        word.clone()
                    };
                    let out = self.commit_word(text);
                    if learn { self.english_learning = Some(word); }
                    return out;
                }
                if pinyin || !self.staged.is_empty() {
                    self.stage(index)
                } else {
                    let word = self.pool_word_at(index).unwrap_or_default().to_owned();
                    self.commit_word(word)
                }
            }
            None => Outcome::ignored(),
        }
    }

    /// Feed Enter.
    pub fn enter(&mut self) -> Outcome {
        if !self.composing {
            return Outcome::ignored();
        }
        if self.inline_ascii {
            let text = self.buffer.clone();
            return self.commit_word(text);
        }
        let word = match self.settings.enter_action {
            EnterAction::Clear => return self.escape(),
            EnterAction::CommitRaw => self.buffer.clone(),
            EnterAction::CommitTopCandidate => match self.candidate_len() > self.selected {
                true => self.pool_word_at(self.selected).unwrap_or_default().to_owned(),
                false => self.buffer.clone(),
            },
        };
        self.commit_word(word)
    }

    /// Feed Escape: cancels an active composition.
    pub fn escape(&mut self) -> Outcome {
        if !self.composing {
            return Outcome::ignored();
        }
        self.reset();
        Outcome {
            consumed: true,
            commit: None,
            cancelled: true,
            changed: true,
        }
    }

    /// Move candidate selection by `delta` (wraps within the candidate list).
    pub fn move_selection(&mut self, delta: i32) -> Outcome {
        if !self.composing || self.candidate_len() == 0 {
            return Outcome::ignored();
        }
        let len = self.candidate_len() as i64;
        let next = (self.selected as i64 + delta as i64).rem_euclid(len);
        let changed = next as usize != self.selected;
        let previous = self.selected;
        self.selected = next as usize;
        if changed && !self.sync_visible() {
            self.selected = previous;
            return Outcome::ignored();
        }
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed,
        }
    }

    /// Page through candidates by `direction` (+1 next page, -1 previous page).
    pub fn page(&mut self, direction: i32) -> Outcome {
        if !self.composing || self.candidate_len() == 0 {
            return Outcome::ignored();
        }
        let size = self.page_size();
        let pages = self.candidate_len().div_ceil(size);
        let page =
            ((self.selected / size) as i64 + direction as i64).rem_euclid(pages as i64) as usize;
        let start = page * size;
        let row = self.selected % size;
        let next = start + row.min(self.candidate_len() - start - 1);
        let changed = next != self.selected;
        let previous = self.selected;
        self.selected = next;
        if changed && !self.sync_visible() {
            self.selected = previous;
            return Outcome::ignored();
        }
        Outcome {
            consumed: true,
            changed,
            ..Outcome::default()
        }
    }

    /// End the composition, returning the selected candidate, or the typed
    /// code when nothing matches. Used before punctuation and Shift+letter.
    pub fn take_selection(&mut self) -> Option<String> {
        if !self.composing {
            return None;
        }
        if self.is_mixed_original_at(self.selected) {
            return self.take_raw();
        }
        let word = match self.candidate_len() > self.selected {
            true => self.pool_word_at(self.selected).unwrap_or_default().to_owned(),
            false => self.buffer.clone(),
        };
        self.commit_word(word).commit
    }

    /// End the composition, returning the typed code letters. Used when
    /// switching to English mode mid-code.
    pub fn take_raw(&mut self) -> Option<String> {
        if !self.composing {
            return None;
        }
        let text = self.candidate_text();
        self.reset();
        Some(text)
    }

    fn commit_original(&mut self) -> Outcome {
        Outcome {
            consumed: true,
            commit: self.take_raw(),
            changed: true,
            ..Outcome::default()
        }
    }

    /// Turns the composition into literal English text: the typed code
    /// letters, followed by `ch` when given. Space or Enter then commits it
    /// (librime `inline_uppercase` and the Shift_L `inline_ascii` switch).
    pub fn enter_inline_ascii(&mut self, ch: Option<char>) -> Outcome {
        self.inline_from = self.buffer.clone();
        self.inline_ascii = true;
        self.composing = true;
        self.clear_pool();
        self.selected = 0;
        if let Some(ch) = ch {
            self.buffer.push(ch);
        }
        if self.buffer.is_empty() && self.staged.is_empty() {
            self.reset();
            return Outcome::ignored();
        }
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    /// Appends a printable character to inline English text.
    pub fn push_ascii(&mut self, ch: char) -> Outcome {
        if !self.inline_ascii || !(ch.is_ascii_graphic() || ch == ' ') {
            return Outcome::ignored();
        }
        self.buffer.push(ch);
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    /// Leaves inline English: unchanged text turns back into the code it
    /// came from; edited text is committed.
    pub fn leave_inline_ascii(&mut self, lex: &Lexicon) -> Outcome {
        if !self.inline_ascii {
            return Outcome::ignored();
        }
        if self.inline_from.is_empty() || self.buffer != self.inline_from {
            let text = self.buffer.clone();
            return self.commit_word(text);
        }
        self.inline_ascii = false;
        self.inline_from.clear();
        self.refresh(lex);
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    /// The composition was terminated externally (e.g. focus change).
    pub fn composition_terminated(&mut self) -> Outcome {
        if !self.composing && self.buffer.is_empty() {
            return Outcome::ignored();
        }
        self.reset();
        Outcome {
            consumed: false,
            commit: None,
            cancelled: true,
            changed: true,
        }
    }

    /// Count a commit of `word` when it is one of the pinyin candidates.
    fn learn(&mut self, word: &str) {
        let len = if self.remote.is_some() {
            let remote = self.remote.as_ref().expect("remote checked");
            remote.start + remote.items.len()
        } else {
            self.pool.len()
        };
        if (0..len)
            .any(|i| self.pool_is_pinyin_at(i) && self.pool_word_at(i) == Some(word))
        {
            self.learning.record(word);
        }
    }

    /// Initials for a candidate: stored directly for user phrases, derived from
    /// the selected reading for lexicon candidates only when needed.
    fn candidate_initials_at(&self, index: usize) -> String {
        if self.remote.is_some() {
            return self.remote_item(index).map(|item| item.initials.clone()).unwrap_or_default();
        }
        let Some(entry) = self.pool.get(index).copied() else { return String::new(); };
        if entry.kind() == KIND_OWNED {
            let stored = self
                .owned
                .get(entry.index as usize)
                .map_or("", |item| item.initials.as_str());
            if !stored.is_empty() {
                return stored.to_owned();
            }
        }
        if !entry.is_pinyin() {
            return String::new();
        }
        if entry.kind() == KIND_PINYIN {
            if let Some(initials) = self
                .pool_mix
                .as_deref()
                .and_then(|mix| mix.pinyin.entry_initials(entry.index))
            {
                return initials.to_owned();
            }
        }
        let Some(word) = self.pool_word_at(index) else { return String::new(); };
        self.pool_mix
            .as_deref()
            .and_then(|mix| mix.pinyin.initials_for(&self.buffer, word))
            .unwrap_or_default()
            .to_string()
    }

    /// Select without committing or learning. Wubi selections only enter this
    /// path when a pinyin phrase is already being assembled.
    fn stage(&mut self, index: usize) -> Outcome {
        let Some((pinyin, _)) = self.candidate_flags_at(index) else {
            return Outcome::ignored();
        };
        let word = self.pool_word_at(index).unwrap_or_default().to_owned();
        let initials = self.candidate_initials_at(index);
        self.staged.push(Staged {
            word,
            input: std::mem::take(&mut self.buffer),
            initials,
            pinyin,
        });
        self.clear_pool();
        self.selected = 0;
        Outcome {
            consumed: true,
            changed: true,
            ..Outcome::default()
        }
    }

    fn commit_word(&mut self, word: String) -> Outcome {
        let len = if self.remote.is_some() {
            let remote = self.remote.as_ref().expect("remote checked");
            remote.start + remote.items.len()
        } else {
            self.pool.len()
        };
        let final_initials = (0..len)
            .find(|&i| self.pool_is_pinyin_at(i) && self.pool_word_at(i) == Some(word.as_str()))
            .map(|i| self.candidate_initials_at(i));
        let mut initials: String = self
            .staged
            .iter()
            .map(|part| part.initials.as_str())
            .collect();
        let complete = self
            .staged
            .iter()
            .all(|part| part.pinyin && !part.initials.is_empty())
            && (word.is_empty() || final_initials.as_ref().is_some_and(|s| !s.is_empty()));
        for part in &self.staged {
            if part.pinyin {
                self.learning.record(&part.word);
            }
        }
        self.learn(&word);
        if let Some(tail) = final_initials {
            initials.push_str(&tail);
        }
        let word = format!("{}{}", self.staged_text(), word);
        if complete {
            self.learning.record_phrase(&initials, &word);
        }
        self.reset();
        Outcome {
            consumed: true,
            commit: Some(word),
            cancelled: false,
            changed: true,
        }
    }

    /// Build the full candidate pool for a standalone query session (service-side
    /// engine or tests). Selection and staging are reset and not observed.
    pub fn query_build(&mut self, lex: &Lexicon, buffer: &str, staged_nonempty: bool) {
        self.buffer.clear();
        self.buffer.push_str(buffer);
        self.composing = !buffer.is_empty();
        self.inline_ascii = false;
        self.inline_from.clear();
        self.staged.clear();
        self.query_staged = staged_nonempty;
        self.refresh(lex);
        self.query_staged = false;
        self.query_total_override = None;
        self.query_partial = false;
    }

    fn can_build_query_window(&self, buffer: &str) -> bool {
        if buffer.is_empty() || !buffer.is_ascii() || buffer.len() > 2 {
            return false;
        }
        if self.settings.candidate_order != CandidateOrder::WubiFirst
            || !self.settings.dedup_candidates
            || !self.settings.pinyin_mix
            || self.active_mix().is_none()
            || !self.learning.counts_is_empty()
        {
            return false;
        }
        // Only modes that append English entries after the query pool can
        // reuse the bounded prefix; English-first mode falls back to a full
        // build because its entries prepend to the candidate list.
        self.english
            .as_ref()
            .filter(|english| english.config.candidates)
            .is_none_or(|english| english.config.mode != 2)
    }

    /// Build only the first `window` candidates while keeping the exact total
    /// for single/double-letter queries. Requests beyond that prefix complete
    /// the full pool on demand. Returns false when the caller must use
    /// [`Session::query_build`] instead.
    pub fn query_build_window(
        &mut self,
        lex: &Lexicon,
        buffer: &str,
        staged_nonempty: bool,
        window: usize,
    ) -> bool {
        if !self.can_build_query_window(buffer) {
            self.query_build(lex, buffer, staged_nonempty);
            return false;
        }
        self.buffer.clear();
        self.buffer.push_str(buffer);
        self.composing = !buffer.is_empty();
        self.inline_ascii = false;
        self.inline_from.clear();
        self.staged.clear();
        self.query_staged = staged_nonempty;
        let compact = lex.lookup_compact(&self.buffer, self.settings.dedup_candidates);
        let mut wubi_words = std::mem::take(&mut self.wubi_words);
        wubi_words.clear();
        wubi_words.reserve(compact.len());
        let mut wubi_entries = Vec::with_capacity(compact.len());
        for candidate in compact {
            let index = wubi_words.len() as u32;
            wubi_words.push(candidate.word);
            wubi_entries.push(PoolEntry::wubi(
                index,
                candidate.code,
                candidate.code_len,
                candidate.weight,
                candidate.exact,
            ));
        }
        let (prefix, owned, total) = {
            let mix = self.active_mix().expect("window query requires mix");
            self.mixed_window(wubi_entries, &wubi_words, mix, window)
        };
        self.wubi_words = wubi_words;
        self.owned = owned;
        self.clear_local_hints();
        self.pool.clear();
        self.pool.extend(prefix);
        self.pool_mix = if self.settings.pinyin_mix {
            self.mix.clone()
        } else {
            None
        };
        self.query_staged = false;
        self.query_total_override = Some(total);
        self.query_partial = self.pool.len() < total;
        self.selected = 0;
        self.materialize_visible();
        true
    }

    /// Number of candidates currently materialized in the compact pool.
    pub fn query_window_len(&self) -> usize {
        self.pool.len()
    }

    /// True when only the first query window is built and a later page must
    /// complete the full pool.
    pub fn query_is_partial(&self) -> bool {
        self.query_partial
    }

    pub fn query_total(&self) -> usize {
        self.query_total_override.unwrap_or_else(|| self.candidate_len())
    }

    pub fn query_has_wubi(&self) -> bool {
        self.any_wubi_candidate()
    }

    pub fn query_top_pinyin(&self) -> bool {
        self.first_is_pinyin()
    }

    /// Exact-match metadata independent of display dedup and paging.
    pub fn query_exact(&self, lex: &Lexicon, buffer: &str) -> (usize, Option<String>) {
        let exact = lex.lookup_exact(buffer);
        (
            exact.len(),
            exact.first().map(|candidate| candidate.word.clone()),
        )
    }

    /// Bounded candidate slice from the current local pool.
    pub fn query_candidates(&self, start: usize, limit: usize) -> Vec<QueryCandidate> {
        let end = start.saturating_add(limit).min(self.pool.len());
        (start..end)
            .filter_map(|index| self.local_query_candidate(index))
            .collect()
    }

    fn local_query_candidate(&self, index: usize) -> Option<QueryCandidate> {
        let entry = *self.pool.get(index)?;
        let word = self.pool_word_at(index)?.to_owned();
        let pinyin = entry.is_pinyin();
        let english = entry.is_english();
        let code = if entry.kind() == KIND_WUBI {
            entry.code_str()
        } else if pinyin && self.settings.candidate_encoding {
            self.mix
                .as_deref()
                .and_then(|mix| mix.codes.code(&word))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let candidate = Candidate {
            word: word.clone(),
            code: code.clone(),
            weight: entry.rank,
            exact: entry.is_exact(),
            pinyin,
            english,
        };
        let hint = self.hint(&candidate);
        let initials = self.candidate_initials_at(index);
        Some(QueryCandidate {
            word,
            code,
            weight: entry.rank,
            exact: entry.is_exact(),
            pinyin,
            english,
            initials,
            hint,
        })
    }

    /// Prefix metadata for a service-side query engine.
    pub fn query_probe_local(&self, letters: &str) -> QueryProbe {
        QueryProbe {
            pinyin_prefix: self.pinyin_prefix(letters),
            english_prefix: self.local_english_prefix(letters),
        }
    }

    fn reset(&mut self) {
        self.english_learning = None;
        self.buffer.clear();
        self.clear_pool();
        self.staged.clear();
        self.selected = 0;
        self.composing = false;
        self.inline_ascii = false;
        self.inline_from.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wubi_lex::build_lexicon;

    fn test_lexicon() -> Lexicon {
        let records = [
            ("a", 100, "工"),
            ("aa", 80, "式"),
            ("aawt", 10, "工作"),
            ("aawt", 20, "工伤"),
            ("aawt", 30, "芸芸众生"),
            ("wq", 70, "你"),
            ("w", 90, "人"),
        ];
        Lexicon::from_bytes(build_lexicon(&records)).expect("test lexicon")
    }

    /// Session with mixed input over `test_lexicon`. `aawt` is both a Wubi
    /// code and the start of the made-up pinyin `aawtxx`.
    fn mixed_session(settings: Settings, lex: &Lexicon) -> Session {
        let pinyin = PinyinLexicon::from_words(&[
            ("ni", "你"),
            ("ni", "尼"),
            ("gongzuo", "工作"),
            ("gong", "工"),
            ("zai", "在"),
            ("aawtxx", "某词"),
        ]);
        let mut s = Session::new(settings);
        s.set_mix(Some(Arc::new(Mix {
            pinyin,
            codes: ReverseIndex::new(lex),
        })));
        s
    }

    fn words(s: &Session) -> Vec<&str> {
        s.candidates().iter().map(|c| c.word.as_str()).collect()
    }

    #[test]
    fn mixed_lists_pinyin_after_wubi_with_codes() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        // No Wubi code "ni" in the test table: only pinyin, with Wubi codes.
        assert_eq!(words(&s), ["你", "尼"]);
        assert!(s.candidates()[0].pinyin);
        assert_eq!(s.candidates()[0].code, "wq");
        assert_eq!(s.candidates()[1].code, "");
        s.escape();
        s.type_letter('a', &lex);
        // Reserve the last slot for pinyin, keeping the displaced prefix reachable.
        assert_eq!(words(&s), ["工", "工作", "工伤", "芸芸众生", "某词"]);
        assert!(!s.candidate_group_start(1));
        assert!(s.candidate_group_start(4));
        s.page(1);
        assert_eq!(words(&s), ["式"]);
    }

    #[test]
    fn pointer_selection_matches_digits_and_expanded_pages() {
        let lex = test_lexicon();
        for pinyin in [false, true] {
            let mut digit = mixed_session(Settings::default(), &lex);
            let mut pointer = mixed_session(Settings::default(), &lex);
            for ch in if pinyin { "ni" } else { "a" }.chars() {
                digit.type_letter(ch, &lex);
                pointer.type_letter(ch, &lex);
            }
            let a = digit.digit(2);
            let b = pointer.select_candidate(1);
            assert_eq!((a.consumed, a.commit, a.changed), (b.consumed, b.commit, b.changed));
            assert_eq!(digit.candidate_text(), pointer.candidate_text());
            assert_eq!(digit.learning().to_text(), pointer.learning().to_text());
            assert_eq!(digit.space().commit, pointer.space().commit);
        }
        let mut s = mixed_session(Settings { max_candidates: 1, ..Settings::default() }, &lex);
        for ch in "ni".chars() { s.type_letter(ch, &lex); }
        assert_eq!(s.candidates().len(), 1);
        assert_eq!(s.display_candidates(10).len(), 2);
        assert!(!s.select_candidate(usize::MAX).consumed);
        assert!(s.select_candidate(1).commit.is_none());
        assert_eq!(s.staged_text(), "尼");
        assert_eq!(s.learning().count("尼"), 0);
        assert_eq!(s.space().commit.as_deref(), Some("尼"));
        assert_eq!(s.learning().count("尼"), 1);

        let mut s = Session::new(Settings { max_candidates: 1, ..Settings::default() });
        s.type_letter('a', &lex);
        s.page(1);
        let expected = s.candidates()[0].word.clone();
        assert_eq!(s.select_candidate(0).commit, Some(expected));
        assert!(!s.select_candidate(0).consumed);
    }

    #[test]
    fn mixed_pinyin_runs_past_four_letters() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for ch in "gongzuo".chars() {
            let out = s.type_letter(ch, &lex);
            assert!(out.consumed && out.commit.is_none(), "{ch}");
        }
        assert_eq!(s.buffer(), "gongzuo");
        assert_eq!(words(&s), ["工作"]);
        assert_eq!(s.candidates()[0].code, "aawt");
        assert_eq!(s.space().commit.as_deref(), Some("工作"));
    }

    #[test]
    fn mixed_z_starts_pinyin_only() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        assert!(s.z_starts_pinyin());
        assert!(s.type_letter('z', &lex).consumed);
        s.type_letter('a', &lex);
        s.type_letter('i', &lex);
        assert_eq!(words(&s), ["在"]);
        let mut plain = Session::new(Settings::default());
        assert!(!plain.z_starts_pinyin());
        assert!(!plain.type_letter('z', &lex).consumed);
    }

    #[test]
    fn mixed_fourth_letter_auto_finalize_follows_setting() {
        // A single exact Wubi word still commits despite competing pinyin.
        let lex = Lexicon::from_bytes(build_lexicon(&[("aawt", 10, "工作")])).unwrap();
        let mut s = mixed_session(Settings::default(), &lex);
        let commits: Vec<_> = "aawt"
            .chars()
            .filter_map(|ch| s.type_letter(ch, &lex).commit)
            .collect();
        assert_eq!(commits, ["工作"]);
        // Off: aawt stays open and pinyin aawtxx can be finished.
        let settings = Settings {
            auto_finalize_for_mix: false,
            ..Settings::default()
        };
        let mut s = mixed_session(settings, &lex);
        for ch in "aawtxx".chars() {
            assert!(s.type_letter(ch, &lex).commit.is_none(), "{ch}");
        }
        assert_eq!(words(&s), ["某词"]);
        // The Wubi-only option does not apply in mixed mode, and the other
        // way round.
        let mut s = mixed_session(
            Settings {
                auto_finalize: false,
                ..Settings::default()
            },
            &lex,
        );
        let commits: Vec<_> = "aawt"
            .chars()
            .filter_map(|ch| s.type_letter(ch, &lex).commit)
            .collect();
        assert_eq!(commits, ["工作"]);
        let mut s = Session::new(Settings {
            auto_finalize_for_mix: false,
            ..Settings::default()
        });
        let commits: Vec<_> = "aawt"
            .chars()
            .filter_map(|ch| s.type_letter(ch, &lex).commit)
            .collect();
        assert_eq!(commits, ["工作"]);
    }

    #[test]
    fn mixed_off_or_encoding_off() {
        let lex = test_lexicon();
        let mut s = mixed_session(
            Settings {
                pinyin_mix: false,
                ..Settings::default()
            },
            &lex,
        );
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert!(s.candidates().is_empty());
        let mut s = mixed_session(
            Settings {
                candidate_encoding: false,
                ..Settings::default()
            },
            &lex,
        );
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert_eq!(s.candidates()[0].code, "");
        assert_eq!(s.hint(&s.candidates()[0]), None);
    }

    #[test]
    fn committed_pinyin_words_move_up_but_wubi_order_is_fixed() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert_eq!(words(&s), ["你", "尼"]);
        assert!(s.digit(2).commit.is_none());
        assert_eq!(s.staged_text(), "尼");
        assert_eq!(s.learning().count("尼"), 0);
        assert_eq!(s.space().commit.as_deref(), Some("尼"));
        assert_eq!(s.learning().count("尼"), 1);
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert_eq!(words(&s), ["尼", "你"]);
        assert!(s.learning_mut().take_dirty());

        // Committing a Wubi word does not count, and Wubi order stays.
        s.escape();
        s.type_letter('a', &lex);
        let before: Vec<String> = s.candidates().iter().map(|c| c.word.clone()).collect();
        let second = before[1].clone();
        s.digit(2);
        s.type_letter('a', &lex);
        assert_eq!(s.learning().count(&second), 0);
        assert!(!s.learning_mut().take_dirty());
        assert_eq!(
            words(&s),
            before.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }

    #[test]
    fn unrelated_learning_counts_keep_candidate_order_under_every_policy() {
        let lex = test_lexicon();
        for candidate_order in [
            CandidateOrder::WubiFirst,
            CandidateOrder::PinyinFirst,
            CandidateOrder::Frequency,
        ] {
            let settings = Settings {
                candidate_order,
                ..Settings::default()
            };
            let mut plain = mixed_session(settings.clone(), &lex);
            let mut learned = mixed_session(settings, &lex);
            learned.learning_mut().record("无关词");
            for key in "ni".chars() {
                plain.type_letter(key, &lex);
                learned.type_letter(key, &lex);
            }
            assert_eq!(words(&plain), words(&learned));
            let plain_codes: Vec<_> = plain.candidates().iter().map(|c| c.code.clone()).collect();
            let learned_codes: Vec<_> = learned.candidates().iter().map(|c| c.code.clone()).collect();
            assert_eq!(plain_codes, learned_codes);
        }
    }

    #[test]
    fn pinyin_selections_stage_then_space_commits_and_recalls_a_new_phrase() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        let out = s.digit(1);
        assert!(out.consumed && out.changed && out.commit.is_none());
        assert!(s.is_composing() && s.buffer().is_empty());
        assert_eq!(s.candidate_text(), "你");
        assert!(s.learning().is_empty());
        for key in "zai".chars() {
            assert!(s.type_letter(key, &lex).commit.is_none());
        }
        assert_eq!(s.candidate_text(), "你zai");
        assert_eq!(s.space().commit.as_deref(), Some("你在"));
        assert!(!s.is_composing());
        assert_eq!(s.learning().phrases("nz"), [("nz", "你在", 1)]);
        let saved = s.learning().to_text();
        let mut restored = mixed_session(Settings::default(), &lex);
        *restored.learning_mut() = Learning::parse(&saved);
        for key in "nz".chars() {
            restored.type_letter(key, &lex);
        }
        assert_eq!(words(&restored), ["你在"]);
        assert!(restored.candidates()[0].pinyin);
        assert_eq!(restored.space().commit.as_deref(), Some("你在"));
        assert_eq!(restored.learning().phrases("nz")[0].2, 2);
    }

    #[test]
    fn stage_backspace_escape_and_external_termination_never_learn() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(2);
        s.type_letter('z', &lex);
        assert!(!s.backspace(&lex).cancelled);
        assert_eq!(s.staged_text(), "尼");
        assert!(s.backspace(&lex).changed);
        assert_eq!(s.buffer(), "ni");
        assert!(s.staged_text().is_empty());
        assert_eq!(words(&s), ["你", "尼"]);
        s.digit(1);
        assert!(s.escape().cancelled);
        assert!(s.staged_text().is_empty() && s.learning().is_empty());
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        assert!(s.composition_terminated().cancelled);
        assert!(!s.is_composing() && s.learning().is_empty());
    }

    #[test]
    fn staged_phrase_survives_wubi_codes_and_unmatched_letters() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        for key in "aawt".chars() {
            assert!(s.type_letter(key, &lex).commit.is_none());
        }
        assert!(s.digit(1).commit.is_none());
        assert_eq!(s.space().commit.as_deref(), Some("你工作"));
        assert!(s.learning().phrases("ngz").is_empty()); // not a pinyin selection
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        for key in "qqqq".chars() {
            s.type_letter(key, &lex);
        }
        assert!(s.space().commit.is_none()); // cannot silently lose raw letters
        s.type_letter('n', &lex);
        assert_eq!(s.candidate_text(), "你qqqqn");
        assert!(s.space().commit.is_none());
        for _ in 0..5 {
            s.backspace(&lex);
        }
        assert_eq!(s.staged_text(), "你");
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(s.space().commit.as_deref(), Some("你你"));
    }

    #[test]
    fn invalid_pinyin_continuation_never_selects_or_commits_the_previous_match() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你"), ("chong", "重")]),
            codes: ReverseIndex::new(&lex),
        })));
        for prefix in ["", "你"] {
            for code in ["chon", "chong"] {
                if !prefix.is_empty() {
                    for key in "ni".chars() {
                        s.type_letter(key, &lex);
                    }
                    assert!(s.digit(1).commit.is_none());
                }
                for key in code.chars() {
                    assert!(s.type_letter(key, &lex).commit.is_none());
                }
                assert_eq!(words(&s), ["重"]);
                assert!(s.type_letter('x', &lex).commit.is_none());
                assert_eq!(s.candidate_text(), format!("{prefix}{code}x"));
                assert_eq!(s.staged_text(), prefix);
                s.backspace(&lex);
                assert_eq!(words(&s), ["重"]);
                assert!(s.escape().commit.is_none());
                assert!(s.learning().is_empty());
            }
        }
    }

    #[test]
    fn multi_syllable_selections_learn_actual_readings_even_from_prefixes() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[
                ("ni", "你"),
                ("zhong", "重"),
                ("chong", "重"),
                ("chong qing", "重庆"),
            ]),
            codes: ReverseIndex::new(&lex),
        })));
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        for key in "chongqing".chars() {
            assert!(s.type_letter(key, &lex).commit.is_none());
        }
        assert_eq!(words(&s), ["重庆"]);
        assert!(s.digit(1).commit.is_none());
        assert_eq!(s.staged_text(), "你重庆");
        assert!(s.learning().is_empty());
        assert_eq!(s.space().commit.as_deref(), Some("你重庆"));
        assert_eq!(s.learning().phrases("ncq"), [("ncq", "你重庆", 1)]);
        assert!(s.learning().phrases("nzq").is_empty());
        for key in "nc".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(words(&s), ["你重庆"]);
        s.digit(1);
        assert_eq!(s.space().commit.as_deref(), Some("你重庆"));
        assert_eq!(s.learning().phrases("ncq")[0].2, 2);
        assert!(s
            .learning()
            .phrases("nc")
            .iter()
            .all(|(key, _, _)| *key == "ncq"));
        s.learning_mut().record_phrase("ncncn", "你重你重你");
        for key in "ncncn".chars() {
            assert!(s.type_letter(key, &lex).commit.is_none());
        }
        assert_eq!(s.buffer(), "ncncn");
        assert_eq!(s.space().commit.as_deref(), Some("你重你重你"));
    }

    #[test]
    fn learned_initials_keep_wubi_priority_and_obey_mixed_input_switch() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        s.learning_mut().record_phrase("aa", "阿啊");
        for key in "aa".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(words(&s), ["式", "工作", "工伤", "芸芸众生", "阿啊"]);
        assert!(!s.candidates()[0].pinyin);
        assert_eq!(s.digit(1).commit.as_deref(), Some("式"));
        let mut settings = s.settings().clone();
        settings.pinyin_mix = false;
        s.set_settings(settings);
        for key in "aa".chars() {
            s.type_letter(key, &lex);
        }
        assert!(!words(&s).contains(&"阿啊"));
    }

    #[test]
    fn inline_ascii_backspace_restores_staged_code_mode_and_reading() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        s.enter_inline_ascii(Some('A'));
        assert!(s.is_inline_ascii());
        assert!(s.backspace(&lex).changed);
        assert!(s.is_inline_ascii() && s.buffer().is_empty());
        assert!(s.backspace(&lex).changed);
        assert!(!s.is_inline_ascii());
        assert!(s.inline_from.is_empty());
        assert_eq!(s.buffer(), "ni");
        assert_eq!(words(&s), ["你", "尼"]);
        assert!(s.learning().is_empty());
        s.digit(2);
        for key in "zai".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(s.space().commit.as_deref(), Some("尼在"));
        assert_eq!(s.learning().phrases("nz"), [("nz", "尼在", 1)]);
        assert_eq!(s.learning().count("你"), 0);
    }

    #[test]
    fn builtin_spellings_stage_and_learn_actual_initials_without_mode_switches() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("sh", 1, "五笔"),
            ("iphg", 2, "上海"),
            ("khgy", 3, "中国"),
        ]))
        .unwrap();
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[
                ("shang hai", "上海"),
                ("zhong guo", "中国"),
                ("zhong", "重"),
                ("chong", "重"),
                ("qing", "庆"),
            ]),
            codes: ReverseIndex::new(&lex),
        });
        for (input, word, initials) in [
            ("sh", "上海", "sh"),
            ("shanghai", "上海", "sh"),
            ("zg", "中国", "zg"),
            ("zhongguo", "中国", "zg"),
            ("zhongg", "中国", "zg"),
            ("zguo", "中国", "zg"),
        ] {
            let mut s = Session::new(Settings::default());
            s.set_mix(Some(mix.clone()));
            for key in input.chars() {
                assert!(s.type_letter(key, &lex).commit.is_none());
            }
            let index = s.candidates().iter().position(|c| c.word == word).unwrap();
            assert!(s.candidates()[index].pinyin);
            assert_eq!(
                s.hint(&s.candidates()[index]).as_deref(),
                Some(if word == "上海" { "iphg" } else { "khgy" })
            );
            if input == "sh" {
                assert_eq!(words(&s)[0], "五笔");
                assert!(!s.candidates()[0].pinyin);
            }
            assert!(s.digit(index as u32 + 1).commit.is_none());
            assert!(s.learning().is_empty());
            assert_eq!(s.staged_text(), word);
            assert_eq!(s.space().commit.as_deref(), Some(word));
            let saved = s.learning().to_text();
            let restored = Learning::parse(&saved);
            assert_eq!(restored.phrases(initials), [(initials, word, 1)]);
        }
        // Abbreviated polyphonic selection learns chong, not default zhong.
        let mut s = Session::new(Settings::default());
        s.set_mix(Some(mix));
        s.type_letter('c', &lex);
        s.digit(1);
        s.type_letter('q', &lex);
        assert_eq!(s.space().commit.as_deref(), Some("重庆"));
        assert_eq!(s.learning().phrases("cq"), [("cq", "重庆", 1)]);
        assert!(s.learning().phrases("zq").is_empty());
    }

    #[test]
    fn later_pages_reach_user_and_builtin_pinyin_after_exact_wubi() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("sh", 1, "甲"),
            ("sh", 2, "乙"),
            ("sh", 3, "丙"),
            ("sh", 4, "丁"),
            ("sh", 5, "戊"),
        ]))
        .unwrap();
        let mut s = Session::new(Settings::default());
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("shang hai", "上海")]),
            codes: ReverseIndex::new(&lex),
        })));
        s.learning_mut().record_phrase("sh", "山河");
        for key in "sh".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(words(&s), ["甲", "乙", "丙", "丁", "戊"]);
        assert!(s.page(1).changed);
        assert_eq!(words(&s), ["山河", "上海"]);
        assert_eq!(s.selected(), 0);
        assert!(!s.digit(3).consumed); // no hidden selection off this page
        assert!(!s.digit(10).consumed);
        assert!(s.page(-1).changed);
        assert_eq!(words(&s), ["甲", "乙", "丙", "丁", "戊"]);
        s.move_selection(-1); // arrow wrap also changes the visible page
        assert_eq!(words(&s), ["山河", "上海"]);
        assert_eq!(s.selected(), 1);
        assert!(s.digit(2).commit.is_none());
        assert_eq!(s.staged_text(), "上海");
        assert_eq!(s.space().commit.as_deref(), Some("上海"));
        for key in "sh".chars() {
            s.type_letter(key, &lex);
        }
        s.page(1);
        // 上海 is now a learned phrase too; lexical ties may move 山河.
        let index = s
            .candidates()
            .iter()
            .position(|c| c.word == "山河")
            .unwrap();
        s.digit(index as u32 + 1);
        assert_eq!(s.space().commit.as_deref(), Some("山河"));
        assert_eq!(s.learning().phrases("sh")[0], ("sh", "山河", 2));
        // Changing page size never destroys later candidates or their readings.
        for key in "sh".chars() {
            s.type_letter(key, &lex);
        }
        for size in [0, 1, 9, usize::MAX] {
            let mut settings = s.settings().clone();
            settings.max_candidates = size;
            s.set_settings(settings);
            assert_eq!(s.pool.len(), 7);
            assert!(s.candidates().len() <= 9);
        }
    }

    #[test]
    fn pinyin_beyond_old_pool_is_reachable_and_can_be_learned() {
        let lex = test_lexicon();
        let entries: Vec<_> = (0..25)
            .map(|i| ("ni", char::from_u32(0x4e00 + i).unwrap().to_string()))
            .collect();
        let pairs: Vec<_> = entries
            .iter()
            .map(|(key, word)| (*key, word.as_str()))
            .collect();
        let mut s = Session::new(Settings::default());
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&pairs),
            codes: ReverseIndex::new(&lex),
        })));
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        for _ in 0..4 {
            assert!(s.page(1).changed);
        }
        let word = entries[24].1.as_str();
        assert_eq!(s.candidates()[4].word, word);
        assert!(s.digit(5).commit.is_none());
        assert_eq!(s.space().commit.as_deref(), Some(word));
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        assert_eq!(s.candidates()[0].word, word);
        assert_eq!(s.learning().count(word), 1);
    }

    #[test]
    fn staged_selections_are_preserved_by_enter_punctuation_and_ascii_switches() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        assert_eq!(s.take_selection().as_deref(), Some("你"));
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        s.enter_inline_ascii(Some('A'));
        assert_eq!(s.space().commit.as_deref(), Some("你A "));
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        s.type_letter('z', &lex);
        assert_eq!(s.take_raw().as_deref(), Some("你z"));
        assert!(s.staged_text().is_empty());
        for key in "ni".chars() {
            s.type_letter(key, &lex);
        }
        s.digit(1);
        assert_eq!(s.enter().commit.as_deref(), Some("你"));
    }

    #[test]
    fn hints_show_pinyin_for_wubi_and_codes_for_pinyin() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for ch in "aaw".chars() {
            s.type_letter(ch, &lex);
        }
        let hints: Vec<_> = s
            .candidates()
            .iter()
            .map(|c| (c.word.as_str(), s.hint(c)))
            .collect();
        // 工作 has pinyin in the test table, 工伤 does not.
        assert!(hints.contains(&("工作", Some("gongzuo".to_string()))));
        assert!(hints.contains(&("工伤", None)));
        s.escape();
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert_eq!(s.hint(&s.candidates()[0]).as_deref(), Some("wq"));
        // The pinyin hint does not need mixed input to be on.
        let mut s = mixed_session(
            Settings {
                pinyin_mix: false,
                ..Settings::default()
            },
            &lex,
        );
        s.type_letter('a', &lex);
        assert_eq!(s.hint(&s.candidates()[0]).as_deref(), Some("gong"));

        // The two hints switch independently.
        let mut s = mixed_session(
            Settings {
                pinyin_hint: false,
                ..Settings::default()
            },
            &lex,
        );
        s.type_letter('a', &lex);
        assert_eq!(s.hint(&s.candidates()[0]), None);
        s.escape();
        s.type_letter('n', &lex);
        s.type_letter('i', &lex);
        assert_eq!(s.hint(&s.candidates()[0]).as_deref(), Some("wq"));
        let mut s = mixed_session(
            Settings {
                candidate_encoding: false,
                ..Settings::default()
            },
            &lex,
        );
        s.type_letter('a', &lex);
        assert_eq!(s.hint(&s.candidates()[0]).as_deref(), Some("gong"));
    }

    #[test]
    fn local_hint_cache_is_reused_and_invalidated_by_mix_and_settings() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for ch in "aaw".chars() {
            s.type_letter(ch, &lex);
        }
        let wubi = s
            .candidates()
            .iter()
            .find(|c| c.word == "工作")
            .cloned()
            .expect("test lemma");
        assert_eq!(s.hint(&wubi).as_deref(), Some("gongzuo"));
        s.wubi_hints
            .borrow_mut()
            .insert("工作".into(), Some("cached".into()));
        assert_eq!(s.hint(&wubi).as_deref(), Some("cached"));

        // Reattaching the same Mix snapshot keeps cached hints; replacing it
        // clears them and recomputes from the new snapshot.
        let same = s.mix.clone().unwrap();
        s.set_mix(Some(same));
        assert_eq!(s.hint(&wubi).as_deref(), Some("cached"));
        let other = Lexicon::from_bytes(build_lexicon(&[("a", 100, "工")])).unwrap();
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你")]),
            codes: ReverseIndex::new(&other),
        })));
        assert!(s.wubi_hints.borrow().is_empty());
        assert_eq!(s.hint(&wubi), None);

        let mut p = mixed_session(Settings::default(), &lex);
        for ch in "ni".chars() {
            p.type_letter(ch, &lex);
        }
        let pinyin = p
            .candidates()
            .iter()
            .find(|c| c.word == "尼")
            .cloned()
            .expect("pinyin candidate");
        assert!(pinyin.code.is_empty());
        assert_eq!(p.hint(&pinyin), None);
        p.pinyin_hints
            .borrow_mut()
            .insert("尼".into(), Some("cached-code".into()));
        assert_eq!(p.hint(&pinyin).as_deref(), Some("cached-code"));
        p.wubi_hints
            .borrow_mut()
            .insert("工作".into(), Some("stale".into()));
        p.set_settings(Settings {
            candidate_encoding: false,
            ..Settings::default()
        });
        assert!(p.pinyin_hints.borrow().is_empty());
        assert!(p.wubi_hints.borrow().is_empty());
        assert_eq!(p.hint(&pinyin), None);
    }

    #[test]
    fn four_code_collisions_wait_across_pages_even_in_mixed_mode() {
        let lex = test_lexicon();
        for mixed in [false, true] {
            let settings = Settings { max_candidates: 1, ..Settings::default() };
            let mut s = if mixed { mixed_session(settings, &lex) } else { Session::new(settings) };
            for key in "aawt".chars() { assert!(s.type_letter(key, &lex).commit.is_none()); }
            assert_eq!(words(&s), ["工作"]);
            s.page(1);
            assert_eq!(s.space().commit.as_deref(), Some("工伤"));
            for key in "aawt".chars() { s.type_letter(key, &lex); }
            assert_eq!(s.select_candidate(2).commit.as_deref(), Some("芸芸众生"));
        }
    }

    #[test]
    fn four_letters_auto_finalize_commits_top_exact() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings { four_code_policy: FourCodePolicy::Always, ..Settings::default() });
        assert!(!s.type_letter('a', &lex).commit.is_some());
        assert!(!s.type_letter('a', &lex).commit.is_some());
        assert!(!s.type_letter('w', &lex).commit.is_some());
        let out = s.type_letter('t', &lex);
        assert!(out.consumed);
        assert_eq!(out.commit.as_deref(), Some("工作"));
        assert!(!s.is_composing());
        assert!(s.buffer().is_empty());
    }

    #[test]
    fn auto_finalize_off_allows_digit_selection() {
        let lex = test_lexicon();
        let settings = Settings {
            auto_finalize: false,
            ..Settings::default()
        };
        let mut s = Session::new(settings);
        for ch in "aawt".chars() {
            assert!(s.type_letter(ch, &lex).commit.is_none());
        }
        assert!(s.is_composing());
        assert_eq!(s.buffer(), "aawt");
        let words: Vec<&str> = s.candidates().iter().map(|c| c.word.as_str()).collect();
        assert_eq!(words, vec!["工作", "工伤", "芸芸众生"]);
        let out = s.digit(2);
        assert_eq!(out.commit.as_deref(), Some("工伤"));
        assert!(!s.is_composing());
    }

    #[test]
    fn space_commits_selected_and_digit_beyond_list_is_ignored() {
        let lex = test_lexicon();
        let settings = Settings {
            auto_finalize: false,
            ..Settings::default()
        };
        let mut s = Session::new(settings);
        s.type_letter('a', &lex);
        s.type_letter('a', &lex);
        // exact "aa" (式) first, then the three "aawt" prefix matches
        assert_eq!(s.candidates().len(), 4);
        assert_eq!(s.candidates()[0].word, "式");
        assert!(s.candidates()[0].exact);
        let ignored = s.digit(9);
        assert!(!ignored.consumed);
        assert!(s.is_composing());
        let out = s.space();
        assert_eq!(out.commit.as_deref(), Some("式"));
    }

    #[test]
    fn backspace_edits_and_cancels_at_start() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        assert!(!s.backspace(&lex).consumed);
        s.type_letter('a', &lex);
        let out = s.backspace(&lex);
        assert!(out.consumed && out.cancelled);
        assert!(!s.is_composing());
    }

    #[test]
    fn enter_raw_and_escape() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings {
            enter_action: EnterAction::CommitRaw,
            ..Settings::default()
        });
        s.type_letter('w', &lex);
        s.type_letter('q', &lex);
        let out = s.enter();
        assert_eq!(out.commit.as_deref(), Some("wq"));
        assert!(!s.is_composing());

        s.type_letter('a', &lex);
        let out = s.escape();
        assert!(out.cancelled && out.consumed);
        assert!(!s.is_composing());

        let mut s = Session::new(Settings {
            enter_action: EnterAction::Clear,
            ..Settings::default()
        });
        s.type_letter('w', &lex);
        let out = s.enter();
        assert!(out.consumed && out.cancelled && out.commit.is_none());
        assert!(!s.is_composing());
    }

    #[test]
    fn z_cannot_start_but_is_wildcard_later() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings {
            auto_finalize: false,
            ..Settings::default()
        });
        let out = s.type_letter('z', &lex);
        assert!(!out.consumed);
        assert!(s.buffer().is_empty());
        s.type_letter('w', &lex);
        let out = s.type_letter('z', &lex);
        assert!(out.consumed);
        assert_eq!(s.buffer(), "wz");
        assert!(s.candidates().iter().any(|c| c.word == "你"));
    }

    #[test]
    fn fifth_letter_commits_and_restarts_when_enabled() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings {
            auto_finalize: false,
            auto_finalize_at_5th_key: true,
            ..Settings::default()
        });
        for ch in "aawt".chars() {
            s.type_letter(ch, &lex);
        }
        assert!(s.is_composing());
        let out = s.type_letter('w', &lex);
        assert_eq!(out.commit.as_deref(), Some("工作"));
        assert_eq!(s.buffer(), "w");
        assert!(s.is_composing());
    }

    #[test]
    fn full_code_without_match_restarts_with_next_letter() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        for ch in "wwww".chars() {
            let out = s.type_letter(ch, &lex);
            assert!(out.commit.is_none());
        }
        assert_eq!(s.buffer(), "wwww");
        assert!(s.candidates().is_empty());
        let out = s.type_letter('a', &lex);
        assert!(out.consumed && out.changed);
        assert!(out.commit.is_none());
        assert_eq!(s.buffer(), "a");
        assert_eq!(s.candidates()[0].word, "工");
    }

    #[test]
    fn uppercase_letter_starts_english_until_space() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        assert!(s.enter_inline_ascii(Some('H')).changed);
        for ch in "ello".chars() {
            s.type_letter(ch, &lex);
        }
        s.digit(2);
        assert!(s.is_inline_ascii());
        assert!(s.candidates().is_empty());
        assert_eq!(s.space().commit.as_deref(), Some("Hello2 "));
        assert!(!s.is_composing() && !s.is_inline_ascii());
        assert_eq!(s.type_letter('a', &lex).commit, None);
        assert_eq!(s.candidates()[0].word, "工");
    }

    #[test]
    fn inline_english_after_code_keeps_the_letters() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        s.type_letter('a', &lex);
        s.type_letter('a', &lex);
        s.enter_inline_ascii(Some('B'));
        assert_eq!(s.buffer(), "aaB");
        assert_eq!(s.enter().commit.as_deref(), Some("aaB"));
    }

    #[test]
    fn unchanged_inline_english_restores_the_code() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        s.type_letter('w', &lex);
        s.type_letter('q', &lex);
        s.enter_inline_ascii(None);
        assert!(s.candidates().is_empty());
        let out = s.leave_inline_ascii(&lex);
        assert!(out.commit.is_none());
        assert!(!s.is_inline_ascii());
        assert_eq!(s.candidates()[0].word, "你");

        s.enter_inline_ascii(None);
        s.push_ascii('x');
        assert_eq!(s.leave_inline_ascii(&lex).commit.as_deref(), Some("wqx"));
        assert!(!s.is_composing());
    }

    #[test]
    fn backspace_in_inline_english_does_not_look_up() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        s.enter_inline_ascii(Some('A'));
        s.push_ascii('a');
        s.backspace(&lex);
        assert_eq!(s.buffer(), "A");
        assert!(s.candidates().is_empty());
        assert!(s.backspace(&lex).cancelled);
        assert!(!s.is_inline_ascii());
    }

    #[test]
    fn take_selection_and_take_raw_end_the_composition() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
        assert_eq!(s.take_selection(), None);
        s.type_letter('a', &lex);
        s.type_letter('a', &lex);
        assert_eq!(s.take_selection().as_deref(), Some("式"));
        assert!(!s.is_composing());
        s.type_letter('w', &lex);
        s.type_letter('q', &lex);
        assert_eq!(s.take_raw().as_deref(), Some("wq"));
        assert!(!s.is_composing());
        assert!(s.buffer().is_empty());
        assert_eq!(s.take_raw(), None);
    }

    #[test]
    fn multiple_pages_query_tracks_page_size_and_composition() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("aa", 1, "甲"),
            ("aa", 2, "乙"),
            ("aa", 3, "丙"),
            ("aa", 4, "丁"),
            ("aa", 5, "戊"),
            ("aa", 6, "己"),
        ]))
        .unwrap();
        let mut s = Session::new(Settings::default());
        assert!(!s.has_multiple_pages());
        s.type_letter('a', &lex);
        assert!(s.has_multiple_pages());
        s.page(1);
        assert_eq!(words(&s), ["己"]);
        assert!(s.has_multiple_pages()); // the short last page is still pageable
        for (size, multiple) in [
            (0, true),
            (1, true),
            (6, false),
            (9, false),
            (usize::MAX, false),
        ] {
            let mut settings = s.settings().clone();
            settings.max_candidates = size;
            s.set_settings(settings);
            assert_eq!(s.has_multiple_pages(), multiple, "page size {size}");
        }
        s.type_letter('x', &lex);
        assert!(s.is_composing() && s.candidates().is_empty());
        assert!(!s.has_multiple_pages());
        s.escape();
        s.type_letter('a', &lex);
        s.enter_inline_ascii(Some('A'));
        assert!(!s.has_multiple_pages());
        s.escape();
        assert!(!s.has_multiple_pages());
    }

    #[test]
    fn configured_english_is_opt_in_and_never_delays_four_code_wubi() {
        let lex = test_lexicon();
        let mut legacy = Session::new(Settings { auto_finalize: false, ..Settings::default() });
        legacy.type_letter('h', &lex);
        assert!(legacy.candidates().is_empty());

        let mut configured = Session::new(Settings {
            four_code_policy: FourCodePolicy::Always,
            ..Settings::default()
        });
        let mut config = config::Config::default();
        config.english_mode = 2;
        config.english_protect = true;
        configured.configure_english(&config, &[]);
        for ch in "aawt".chars() {
            let out = configured.type_letter(ch, &lex);
            if ch == 't' { assert_eq!(out.commit.as_deref(), Some("工作")); }
        }
    }

    #[test]
    fn wubi_beats_english_prefix_on_fourth_and_fifth_key() {
        let lex = Lexicon::from_bytes(build_lexicon(&[("hell", 1, "甲")])).unwrap();
        let cfg = config::Config::default();
        assert_eq!(cfg.english_mode, 0);
        for auto in [true, false] {
            let mut s = Session::new(Settings { auto_finalize: auto, auto_finalize_at_5th_key: true, ..Settings::default() });
            s.configure_english(&cfg, &[]);
            for c in "hel".chars() { s.type_letter(c, &lex); }
            let out = s.type_letter('l', &lex);
            if auto { assert_eq!(out.commit.as_deref(), Some("甲")); }
            else {
                assert!(out.commit.is_none());
                assert_eq!(s.type_letter('o', &lex).commit.as_deref(), Some("甲"));
                assert_eq!(s.buffer(), "o");
            }
        }
        let lex = test_lexicon();
        for word in ["hel", "hello", "windows", "github", "python", "chatgpt", "abcxyz"] {
            let mut s = Session::new(Settings::default());
            s.configure_english(&cfg, &[]);
            for c in word.chars() { s.type_letter(c, &lex); }
            assert_eq!(s.space().commit.as_deref(), Some(word));
        }
    }

    fn mixed_raw_config() -> config::Config {
        let mut config = config::Config::default();
        config.english_mixed_raw = true;
        config
    }

    #[test]
    fn mixed_raw_keeps_chinese_first_and_places_raw_second_without_auto_finalize() {
        let lex = test_lexicon();
        let config = mixed_raw_config();
        let mut s = Session::new(Settings {
            auto_finalize: true,
            auto_finalize_at_5th_key: true,
            four_code_policy: FourCodePolicy::Always,
            ..Settings::default()
        });
        s.configure_english(&config, &[]);
        for ch in "aawt".chars() {
            let out = s.type_letter(ch, &lex);
            assert!(out.commit.is_none(), "no four-code auto-finalize at {ch}");
        }
        assert!(s.is_composing());
        assert_eq!(s.buffer(), "aawt");
        assert_eq!(words(&s), ["工作", "aawt", "工伤", "芸芸众生"]);

        // The leading Chinese candidate stays first; the Chinese candidates
        // keep the pure-Wubi order around the literal second candidate.
        let mut plain = Session::new(Settings {
            auto_finalize: false,
            ..Settings::default()
        });
        for ch in "aawt".chars() {
            plain.type_letter(ch, &lex);
        }
        let chinese: Vec<&str> = words(&s).into_iter().filter(|word| *word != "aawt").collect();
        assert_eq!(chinese, words(&plain));
        assert_eq!(s.selected(), 0, "Space selects the leading Chinese candidate");
        assert!(!s.candidate_is_original(0));
        assert!(s.candidate_is_original(1));

        // More letters extend the raw text instead of clearing or finalizing.
        for ch in "xy".chars() {
            let out = s.type_letter(ch, &lex);
            assert!(out.commit.is_none());
        }
        assert_eq!(s.buffer(), "aawtxy");
        assert_eq!(words(&s)[0], "aawtxy");
        assert!(s.candidate_is_original(0));
        assert_eq!(s.digit(1).commit.as_deref(), Some("aawtxy"));
        assert!(!s.is_composing());
    }

    #[test]
    fn mixed_raw_keeps_a_leading_z_and_lets_digits_choose_chinese() {
        let lex = test_lexicon();
        let config = mixed_raw_config();
        let mut s = Session::new(Settings {
            auto_finalize: true,
            ..Settings::default()
        });
        s.configure_english(&config, &[]);
        for ch in "zero".chars() {
            assert!(s.type_letter(ch, &lex).consumed);
        }
        assert_eq!(s.buffer(), "zero");
        assert_eq!(words(&s)[0], "zero");
        s.escape();

        for ch in "aawt".chars() {
            s.type_letter(ch, &lex);
        }
        assert!(!s.candidate_is_original(0));
        assert!(s.candidate_is_original(1));
        assert_eq!(s.digit(1).commit.as_deref(), Some("工作"));
        assert!(!s.is_composing());
    }

    #[test]
    fn mixed_raw_selection_does_not_autocorrect_space_or_learn() {
        let lex = test_lexicon();
        let mut config = mixed_raw_config();
        config.english_space = true;
        config.english_case = true;
        config.english_learn = true;
        for by_digit in [false, true] {
            let mut s = Session::new(Settings::default());
            s.configure_english(&config, &[]);
            for ch in "aawtxy".chars() {
                s.type_letter(ch, &lex);
            }
            assert!(s.candidate_is_original(0));
            let out = if by_digit { s.digit(1) } else { s.space() };
            assert_eq!(out.commit.as_deref(), Some("aawtxy"));
            assert_eq!(s.take_english_learning(), None);
        }
    }

    #[test]
    fn mixed_raw_puts_the_exact_english_word_second_instead_of_original() {
        let lex = Arc::new(Lexicon::from_bytes(build_lexicon(&[
            ("test", 1, "甲"), ("test", 2, "乙"), ("ai", 1, "丙"), ("ai", 2, "丁"),
            ("jjjj", 1, "某"),
        ])).unwrap());
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("tai", "台")]),
            codes: ReverseIndex::new(&lex),
        });
        for mode in 0..=2 {
            let mut config = mixed_raw_config();
            config.english_case = true;
            config.english_mode = mode;
            let personal = ["Test".into(), "AI".into(), "JJJJ".into()];
            let backend = Arc::new(LocalBackend { lex: Arc::clone(&lex), mix: Some(Arc::clone(&mix)), fail: false });
            let mut local = Session::new(Settings::default());
            let mut remote = Session::new(Settings::default());
            local.set_mix(Some(Arc::clone(&mix)));
            remote.set_query_backend(Some(backend));
            local.configure_english(&config, &personal);
            remote.configure_english(&config, &personal);
            for (input, chinese, english) in [("test", "甲", "Test"), ("ai", "丙", "AI"), ("jjjj", "某", "JJJJ")] {
                local.query_build(&lex, input, false);
                if input == "ai" && mode != 2 {
                    let mut bounded = Session::new(Settings::default());
                    bounded.set_mix(Some(Arc::clone(&mix)));
                    bounded.configure_english(&config, &personal);
                    assert!(bounded.query_build_window(&lex, input, false, 2));
                    assert_eq!(bounded.query_total(), local.query_total());
                    assert_eq!(bounded.query_candidates(0, 2), local.query_candidates(0, 2));
                }
                local.escape();
                for ch in input.chars() {
                    assert_eq!(local.type_letter(ch, &lex), remote.type_letter(ch, &lex));
                }
                assert_same_view(&local, &remote);
                assert_eq!(&words(&local)[..2], &[chinese, english]);
                assert_eq!(local.selected(), 0);
                assert!(!local.candidate_is_original(1));
                assert_eq!(local.space().commit.as_deref(), Some(chinese));
                assert_eq!(remote.digit(2).commit.as_deref(), Some(english));
            }
        }
    }

    #[test]
    fn mixed_raw_remains_selectable_after_staging_pinyin() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings { pinyin_mix: true, ..Settings::default() });
        s.set_mix(Some(Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("mao", "猫")]),
            codes: ReverseIndex::new(&lex),
        })));
        s.configure_english(&mixed_raw_config(), &[]);
        for ch in "mao".chars() {
            s.type_letter(ch, &lex);
        }
        let offset = words(&s).iter().position(|word| *word == "猫").unwrap();
        assert!(s.select_candidate(offset).commit.is_none());
        assert_eq!(s.staged_text(), "猫");
        s.type_letter('z', &lex);
        assert!(s.candidate_is_original(0));
        assert_eq!(s.select_candidate(0).commit.as_deref(), Some("猫z"));
    }

    #[test]
    fn mixed_raw_remote_pages_match_the_local_session() {
        let lex = Arc::new(test_lexicon());
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("gong", "工"), ("gongzuo", "工作")]),
            codes: ReverseIndex::new(&lex),
        });
        let settings = Settings {
            max_candidates: 5,
            auto_finalize: true,
            auto_finalize_at_5th_key: true,
            four_code_policy: FourCodePolicy::Always,
            ..Settings::default()
        };
        let config = mixed_raw_config();
        let backend = Arc::new(LocalBackend {
            lex: Arc::clone(&lex),
            mix: Some(Arc::clone(&mix)),
            fail: false,
        });
        let mut remote = Session::new(settings.clone());
        remote.set_query_backend(Some(backend));
        remote.configure_english(&config, &[]);
        let mut local = Session::new(settings);
        local.set_mix(Some(mix));
        local.configure_english(&config, &[]);
        for ch in "gongzuo".chars() {
            assert_eq!(
                local.type_letter(ch, &lex),
                remote.type_letter(ch, &lex)
            );
            assert_same_view(&local, &remote);
        }
        assert_eq!(words(&local)[0], "工作");
        assert_eq!(words(&local)[1], "gongzuo");
        assert!(local.candidate_is_original(1));
        assert!(remote.candidate_is_original(1));
        assert_eq!(local.buffer(), "gongzuo");
        assert_eq!(local.digit(2).commit.as_deref(), Some("gongzuo"));
        assert_eq!(remote.digit(2).commit.as_deref(), Some("gongzuo"));
    }

    #[test]
    fn mixed_raw_hides_repeated_letter_codes_and_keeps_raw_commit() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("aawt", 1, "工作"),
            ("jjjj", 1, "某"),
        ]))
        .unwrap();
        let config = mixed_raw_config();
        let mut s = Session::new(Settings::default());
        s.configure_english(&config, &[]);
        for ch in "jjjj".chars() {
            assert!(s.type_letter(ch, &lex).consumed);
        }
        assert!(s.is_composing());
        assert_eq!(s.buffer(), "jjjj");
        assert_eq!(words(&s), ["某"]);
        assert!(!s.candidate_is_original(0));
        assert_eq!(s.take_raw().as_deref(), Some("jjjj"));

        // Even with no Chinese candidate the repeated code shows no 原文
        // candidate, while the literal text remains committable.
        let no_jjjj = Lexicon::from_bytes(build_lexicon(&[("aawt", 1, "工作")])).unwrap();
        let mut none = Session::new(Settings::default());
        none.configure_english(&config, &[]);
        for ch in "jjjj".chars() {
            none.type_letter(ch, &no_jjjj);
        }
        assert_eq!(none.buffer(), "jjjj");
        assert!(none.candidates().is_empty());
        assert_eq!(none.take_raw().as_deref(), Some("jjjj"));
    }

    #[test]
    fn mixed_raw_repeated_short_code_hidden_in_window_and_full_query() {
        let lex = Arc::new(
            Lexicon::from_bytes(build_lexicon(&[("jj", 1, "甲"), ("jj", 2, "乙")])).unwrap(),
        );
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ji", "机")]),
            codes: ReverseIndex::new(&lex),
        });
        let settings = Settings { max_candidates: 5, ..Settings::default() };
        let config = mixed_raw_config();
        let mut full = Session::new(settings.clone());
        full.configure_english(&config, &[]);
        full.set_mix(Some(Arc::clone(&mix)));
        full.query_build(&lex, "jj", false);
        let mut partial = Session::new(settings);
        partial.configure_english(&config, &[]);
        partial.set_mix(Some(Arc::clone(&mix)));
        assert!(partial.query_build_window(&lex, "jj", false, 36));
        assert_eq!(partial.query_total(), full.query_total());
        assert_eq!(full.query_total(), 2);
        let compare = 2.min(full.query_total());
        assert_eq!(
            partial.query_candidates(0, compare),
            full.query_candidates(0, compare)
        );
        let candidates = full.query_candidates(0, compare);
        let expected: Vec<&str> = candidates
            .iter()
            .map(|candidate| candidate.word.as_str())
            .collect();
        assert_eq!(expected, ["甲", "乙"]);
        assert!(!full.candidate_is_original(0));
        assert!(!full.candidate_is_original(1));
        assert!(!partial.candidate_is_original(0));

        let mut narrow = Session::new(Settings { max_candidates: 5, ..Settings::default() });
        narrow.configure_english(&config, &[]);
        narrow.set_mix(Some(Arc::clone(&mix)));
        assert!(narrow.query_build_window(&lex, "jj", false, 1));
        assert_eq!(narrow.query_total(), 2);
        assert!(narrow.query_is_partial());
        assert_eq!(narrow.query_candidates(0, 1), full.query_candidates(0, 1));

        let settings = Settings { max_candidates: 2, ..Settings::default() };
        let backend = Arc::new(LocalBackend {
            lex: Arc::clone(&lex),
            mix: Some(Arc::clone(&mix)),
            fail: false,
        });
        let mut local = Session::new(settings.clone());
        local.configure_english(&config, &[]);
        local.set_mix(Some(Arc::clone(&mix)));
        let mut remote = Session::new(settings);
        remote.set_query_backend(Some(backend));
        remote.configure_english(&config, &[]);
        for ch in "jj".chars() {
            assert_eq!(local.type_letter(ch, &lex), remote.type_letter(ch, &lex));
            assert_same_view(&local, &remote);
        }
        assert_eq!(words(&local), ["甲", "乙"]);
        assert_eq!(words(&remote), ["甲", "乙"]);
        assert!(!local.candidate_is_original(0));
        assert!(!remote.candidate_is_original(0));
    }

    #[test]
    fn mixed_raw_paging_keeps_original_second_and_matches_service() {
        let lex = Arc::new(
            Lexicon::from_bytes(build_lexicon(&[
                ("aawt", 1, "甲"),
                ("aawt", 2, "乙"),
                ("aawt", 3, "丙"),
                ("aawt", 4, "丁"),
                ("aawt", 5, "戊"),
            ]))
            .unwrap(),
        );
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你")]),
            codes: ReverseIndex::new(&lex),
        });
        let config = mixed_raw_config();
        for max_candidates in [1usize, 2] {
            let settings = Settings {
                max_candidates,
                auto_finalize: true,
                auto_finalize_at_5th_key: true,
                four_code_policy: FourCodePolicy::Always,
                ..Settings::default()
            };
            let backend = Arc::new(LocalBackend {
                lex: Arc::clone(&lex),
                mix: Some(Arc::clone(&mix)),
                fail: false,
            });
            let mut remote = Session::new(settings.clone());
            remote.set_query_backend(Some(backend));
            remote.configure_english(&config, &[]);
            let mut local = Session::new(settings);
            local.set_mix(Some(Arc::clone(&mix)));
            local.configure_english(&config, &[]);
            for ch in "aawt".chars() {
                assert_eq!(
                    local.type_letter(ch, &lex),
                    remote.type_letter(ch, &lex)
                );
                assert_same_view(&local, &remote);
            }
            assert!(!local.candidate_is_original(0));
            assert!(!remote.candidate_is_original(0));
            if max_candidates == 1 {
                assert_eq!(words(&local), ["甲"]);
                assert_eq!(local.page(1), remote.page(1));
                assert_same_view(&local, &remote);
                assert!(local.candidate_is_original(0));
                assert!(remote.candidate_is_original(0));
                assert_eq!(local.space().commit.as_deref(), Some("aawt"));
                assert_eq!(remote.space().commit.as_deref(), Some("aawt"));
            } else {
                assert_eq!(words(&local), ["甲", "aawt"]);
                assert!(local.candidate_is_original(1));
                assert!(remote.candidate_is_original(1));
                for _ in 0..5 {
                    assert_eq!(local.page(1), remote.page(1));
                    assert_same_view(&local, &remote);
                }
                local.escape();
                remote.escape();
                for ch in "aawt".chars() {
                    assert_eq!(
                        local.type_letter(ch, &lex),
                        remote.type_letter(ch, &lex)
                    );
                    assert_same_view(&local, &remote);
                }
                assert_eq!(local.digit(2).commit.as_deref(), Some("aawt"));
                assert_eq!(remote.digit(2).commit.as_deref(), Some("aawt"));
            }
        }
    }

    #[test]
    fn explicit_english_selection_exposes_one_shot_learning() {
        let lex = test_lexicon();
        let mut config = config::Config::default();
        config.english_mode = 2;
        config.english_learn = true;
        let mut s = Session::new(Settings { auto_finalize: false, ..Settings::default() });
        s.configure_english(&config, &["Howdy".to_string()]);
        for ch in "howdy".chars() { s.type_letter(ch, &lex); }
        let english = s.candidates().iter().position(|c| c.word == "howdy").unwrap();
        assert_eq!(s.select_candidate(english).commit.as_deref(), Some("howdy"));
        assert_eq!(s.take_english_learning().as_deref(), Some("howdy"));
        assert_eq!(s.take_english_learning(), None);
    }

    #[test]
    fn configured_raw_unknown_including_z_commits_on_space() {
        let lex = test_lexicon();
        let mut config = config::Config::default();
        config.english_mode = 0;
        let mut s = Session::new(Settings::default());
        s.configure_english(&config, &[]);
        for ch in "zunknownword".chars() { assert!(s.type_letter(ch, &lex).consumed); }
        assert_eq!(s.space().commit.as_deref(), Some("zunknownword"));
    }

    #[test]
    fn selection_moves_and_pages() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings {
            auto_finalize: false,
            max_candidates: 3,
            ..Settings::default()
        });
        for ch in "aawt".chars() {
            s.type_letter(ch, &lex);
        }
        assert_eq!(s.selected(), 0);
        let out = s.move_selection(1);
        assert!(out.consumed && out.changed);
        assert_eq!(s.selected(), 1);
        let out = s.page(1);
        assert!(out.consumed);
        assert_eq!(s.selected(), 1); // 3 candidates, +3 wraps to same index
    }

    #[test]
    fn english_prefix_completions_rank_by_frequency_and_selection_commits() {
        let lex = test_lexicon();
        let mut config = config::Config::default();
        config.english_mode = 2;
        config.english_raw = false;
        let mut s = Session::new(Settings { auto_finalize: true, ..Settings::default() });
        s.configure_english(&config, &[]);
        for ch in "compu".chars() {
            s.type_letter(ch, &lex);
        }
        let list = words(&s);
        assert_eq!(&list[..4], ["computer", "computers", "computing", "compulsory"]);
        assert!(s.candidates()[0].is_english());
        assert!(!s.candidates()[0].exact);
        assert_eq!(s.select_candidate(0).commit.as_deref(), Some("computer"));
    }

    #[test]
    fn english_wubi_first_prefix_keeps_raw_fallback_and_offers_explicit_completions() {
        let lex = test_lexicon();
        let mut config = config::Config::default();
        config.english_mode = 0;
        config.english_raw = true;
        config.english_candidates = true;
        let mut s = Session::new(Settings { auto_finalize: false, ..Settings::default() });
        s.configure_english(&config, &[]);
        for ch in "compu".chars() {
            s.type_letter(ch, &lex);
        }
        let list = words(&s);
        assert_eq!(list[0], "compu");
        assert!(list.contains(&"computer"));
        assert!(s.candidates()[0].is_english());
        assert!(s.candidates()[0].exact);
        // Space commits the typed prefix; the completion needs an explicit pick.
        let mut picked = Session::new(Settings { auto_finalize: false, ..Settings::default() });
        picked.configure_english(&config, &[]);
        for ch in "compu".chars() {
            picked.type_letter(ch, &lex);
        }
        assert_eq!(picked.space().commit.as_deref(), Some("compu"));
        for ch in "compu".chars() {
            picked.type_letter(ch, &lex);
        }
        let computer = picked.candidates().iter().position(|c| c.word == "computer").unwrap();
        assert_eq!(picked.select_candidate(computer).commit.as_deref(), Some("computer"));
    }

    #[test]
    fn english_customary_case_applies_to_completions_only_when_enabled() {
        let lex = test_lexicon();
        for (customary, expected) in [(false, "openai"), (true, "OpenAI")] {
            let mut config = config::Config::default();
            config.english_mode = 2;
            config.english_raw = false;
            config.english_case = customary;
            let mut s = Session::new(Settings { auto_finalize: false, ..Settings::default() });
            s.configure_english(&config, &[]);
            for ch in "openai".chars() {
                s.type_letter(ch, &lex);
            }
            assert_eq!(words(&s)[0], expected);
        }
    }

    struct LocalBackend {
        lex: Arc<Lexicon>,
        mix: Option<Arc<Mix>>,
        fail: bool,
    }

    impl LocalBackend {
        fn engine(&self, request_settings: &Settings, learning: &Learning, english: Option<&QueryEnglishConfig>) -> Session {
            let mut session = Session::new(request_settings.clone());
            session.set_mix(self.mix.clone());
            let mut config = config::Config::default();
            match english {
                Some(e) => {
                    config.english_enabled = e.enabled;
                    config.english_raw = e.raw;
                    config.english_candidates = e.candidates;
                    config.english_protect = e.protect;
                    config.english_learn = e.learn;
                    config.english_space = e.space;
                    config.english_case = e.customary_case;
                    config.english_mode = e.mode;
                    config.english_mixed_raw = e.mixed_raw;
                }
                None => config.english_enabled = false,
            }
            let personal = english.map(|e| e.personal_words.as_slice()).unwrap_or(&[]);
            session.configure_english(&config, personal);
            session.learning_mut().merge(learning);
            session
        }
    }

    impl QueryBackend for LocalBackend {
        fn query(&self, request: &QueryRequest<'_>) -> Option<QueryPage> {
            if self.fail {
                return None;
            }
            let mut session = self.engine(request.settings, request.learning, request.english);
            session.query_build(&self.lex, request.buffer, request.staged_nonempty);
            let total = session.query_total();
            let start = request.start.min(total);
            let candidates = session.query_candidates(start, request.limit);
            let (exact_count, exact_top) = session.query_exact(&self.lex, request.buffer);
            let probe = session.query_probe_local(request.buffer);
            Some(QueryPage {
                total,
                start,
                candidates,
                exact_count,
                exact_top,
                has_wubi: session.query_has_wubi(),
                top_pinyin: session.query_top_pinyin(),
                mix_available: self.mix.is_some(),
                english_prefix: probe.english_prefix,
                generation: 1,
            })
        }

        fn probe(&self, request: &QueryProbeRequest<'_>) -> Option<QueryProbe> {
            if self.fail {
                return None;
            }
            let session = self.engine(request.settings, request.learning, request.english);
            Some(session.query_probe_local(request.buffer))
        }
    }

    fn remote_session(
        settings: Settings,
        lex: &Arc<Lexicon>,
        mix: Option<Arc<Mix>>,
        fail: bool,
    ) -> Session {
        let backend = Arc::new(LocalBackend {
            lex: Arc::clone(lex),
            mix: mix.clone(),
            fail,
        });
        let mut s = Session::new(settings);
        s.set_query_backend(Some(backend));
        if !fail {
            s.set_mix(mix);
            s.set_mix(None);
        } else {
            s.set_mix(mix);
        }
        s
    }

    fn assert_same_view(local: &Session, remote: &Session) {
        assert_eq!(local.buffer(), remote.buffer());
        assert_eq!(local.is_composing(), remote.is_composing());
        assert_eq!(local.selected(), remote.selected());
        assert_eq!(local.has_multiple_pages(), remote.has_multiple_pages());
        assert_eq!(local.candidate_text(), remote.candidate_text());
        assert_eq!(local.candidates(), remote.candidates());
        for offset in 0..local.candidates().len() {
            assert_eq!(local.candidate_group_start(offset), remote.candidate_group_start(offset));
            assert_eq!(
                local.candidate_is_original(offset),
                remote.candidate_is_original(offset)
            );
            assert_eq!(
                local.hint(&local.candidates()[offset]),
                remote.hint(&remote.candidates()[offset])
            );
        }
    }

    #[test]
    fn remote_pages_match_local_mixed_input_paging_and_commit() {
        let lex = Arc::new(test_lexicon());
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[
                ("ni", "你"),
                ("ni", "尼"),
                ("gongzuo", "工作"),
                ("gong", "工"),
                ("zai", "在"),
                ("aawtxx", "某词"),
            ]),
            codes: ReverseIndex::new(&lex),
        });
        let settings = Settings { max_candidates: 3, ..Settings::default() };
        let mut local = mixed_session(settings.clone(), &lex);
        let mut remote = remote_session(settings.clone(), &lex, Some(mix), false);
        for key in "gongzuo".chars() {
            let a = local.type_letter(key, &lex);
            let b = remote.type_letter(key, &lex);
            assert_eq!(a, b);
            assert_same_view(&local, &remote);
            assert!(remote.query_generation().is_some());
        }
        for _ in 0..10 {
            assert_eq!(local.page(1), remote.page(1));
            assert_same_view(&local, &remote);
        }
        for _ in 0..5 {
            assert_eq!(local.move_selection(1), remote.move_selection(1));
            assert_same_view(&local, &remote);
        }
        let first_digit = local.digit(2);
        let second_digit = remote.digit(2);
        assert_eq!(first_digit, second_digit);
        assert_same_view(&local, &remote);
        for key in "ni".chars() {
            local.type_letter(key, &lex);
            remote.type_letter(key, &lex);
        }
        assert_same_view(&local, &remote);
        let a = local.space();
        let b = remote.space();
        assert_eq!(a, b);
        assert_eq!(local.learning().to_text(), remote.learning().to_text());
    }

    #[test]
    fn remote_probe_and_failure_fall_back_to_local_data() {
        let lex = Arc::new(test_lexicon());
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你"), ("zai", "在")]),
            codes: ReverseIndex::new(&lex),
        });
        let mut remote = remote_session(Settings::default(), &lex, Some(mix.clone()), false);
        assert!(remote.z_starts_pinyin());
        let mut config = config::Config::default();
        config.english_enabled = true;
        config.english_candidates = true;
        config.english_raw = true;
        remote.configure_english(&config, &[]);
        // A healthy backend leaves local English unparsed.
        assert!(remote.english.as_ref().unwrap().builtin.is_none());
        let failing = Arc::new(LocalBackend {
            lex: Arc::clone(&lex),
            mix: Some(Arc::new(Mix {
                pinyin: PinyinLexicon::from_words(&[("ni", "你"), ("zai", "在")]),
                codes: ReverseIndex::new(&lex),
            })),
            fail: true,
        });
        remote.set_query_backend(Some(failing));
        remote.set_mix(Some(mix.clone()));
        remote.configure_english(&config, &[]);
        let mut local = Session::new(Settings::default());
        local.set_mix(Some(mix));
        local.configure_english(&config, &[]);
        remote.type_letter('n', &lex);
        local.type_letter('n', &lex);
        assert_eq!(local.candidates(), remote.candidates());
        assert_eq!(words(&remote)[0], "你");
        assert!(remote.query_generation().is_none());
        assert!(remote.english.as_ref().unwrap().builtin.is_some());
    }

    #[test]
    fn window_query_matches_full_query_without_counts() {
        let pinyin_words: Vec<String> = (0..48)
            .map(|i| char::from_u32(0x5000 + i).unwrap().to_string())
            .collect();
        let wubi_words: Vec<String> = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"]
            .iter()
            .map(|word| (*word).to_string())
            .collect();
        let mut records: Vec<(&str, u32, &str)> = Vec::new();
        for (i, word) in wubi_words.iter().enumerate() {
            let code = if i < 4 { "y" } else { "ya" };
            records.push((code, 100 - i as u32, word.as_str()));
        }
        let lex = Lexicon::from_bytes(build_lexicon(&records)).expect("window lexicon");
        let mut pinyin_pairs: Vec<(&str, &str)> = pinyin_words
            .iter()
            .map(|word| ("yi", word.as_str()))
            .collect();
        // Exercise cross-source dedup: a pinyin word equal to a Wubi word.
        pinyin_pairs.push(("yi", wubi_words[0].as_str()));
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&pinyin_pairs),
            codes: ReverseIndex::new(&lex),
        });
        let settings = Settings { max_candidates: 5, ..Settings::default() };
        let config = config::Config::default();
        let mut full = Session::new(settings.clone());
        full.configure_english(&config, &[]);
        full.set_mix(Some(Arc::clone(&mix)));
        full.query_build(&lex, "y", false);
        let total = full.query_total();
        assert!(total > 36, "fixture needs a multi-page pool: {total}");
        let first_page = full.query_candidates(0, 5);
        assert!(first_page[..4].iter().all(|candidate| !candidate.pinyin));
        assert!(first_page[4].pinyin);
        assert!(!full.query_candidates(5, 1)[0].pinyin);
        for window in [5usize, 12, 36, 100] {
            let mut partial = Session::new(settings.clone());
            partial.configure_english(&config, &[]);
            partial.set_mix(Some(Arc::clone(&mix)));
            assert!(partial.query_build_window(&lex, "y", false, window));
            assert_eq!(partial.query_total(), total, "window {window}");
            assert_eq!(partial.query_is_partial(), total > window, "window {window}");
            assert_eq!(partial.query_has_wubi(), full.query_has_wubi());
            assert_eq!(partial.query_top_pinyin(), full.query_top_pinyin());
            let compare = window.min(total);
            assert_eq!(
                partial.query_candidates(0, compare),
                full.query_candidates(0, compare),
                "window {window}"
            );
            assert_eq!(
                partial.query_window_len(),
                compare,
                "window {window}"
            );
        }
        // Conditions outside the bounded-prefix fast path fall back to a
        // full query and still match the full result.
        for mutate in [
            ("pinyin-first", Box::new(|s: &mut Settings| {
                s.candidate_order = CandidateOrder::PinyinFirst;
            }) as Box<dyn Fn(&mut Settings)>),
            ("no-dedup", Box::new(|s: &mut Settings| s.dedup_candidates = false)),
            ("mix-off", Box::new(|s: &mut Settings| s.pinyin_mix = false)),
            ("page-size", Box::new(|s: &mut Settings| s.max_candidates = 9)),
        ] {
            let mut adjusted = settings.clone();
            mutate.1(&mut adjusted);
            let mut expected = Session::new(adjusted.clone());
            expected.configure_english(&config, &[]);
            expected.set_mix(Some(Arc::clone(&mix)));
            expected.query_build(&lex, "y", false);
            let mut actual = Session::new(adjusted);
            actual.configure_english(&config, &[]);
            actual.set_mix(Some(Arc::clone(&mix)));
            let partial = actual.query_build_window(&lex, "y", false, 36);
            if !matches!(mutate.0, "page-size") {
                assert!(!partial, "{}", mutate.0);
            }
            assert_eq!(actual.query_total(), expected.query_total(), "{}", mutate.0);
            let compare = 36.min(expected.query_total());
            assert_eq!(
                actual.query_candidates(0, compare),
                expected.query_candidates(0, compare),
                "{}",
                mutate.0
            );
        }
        // English-first mode must fall back to the full path.
        let mut english_first_config = config.clone();
        english_first_config.english_mode = 2;
        let mut english_expected = Session::new(settings.clone());
        english_expected.configure_english(&english_first_config, &[]);
        english_expected.set_mix(Some(Arc::clone(&mix)));
        english_expected.query_build(&lex, "y", false);
        let mut english_actual = Session::new(settings.clone());
        english_actual.configure_english(&english_first_config, &[]);
        english_actual.set_mix(Some(Arc::clone(&mix)));
        assert!(!english_actual.query_build_window(&lex, "y", false, 36));
        assert_eq!(english_actual.query_total(), english_expected.query_total());
        let compare = 36.min(english_expected.query_total());
        assert_eq!(
            english_actual.query_candidates(0, compare),
            english_expected.query_candidates(0, compare)
        );
        // Literal input also fits in the bounded prefix without changing total:
        // Chinese stays first and the literal `y` is second.
        let mut mixed_config = config.clone();
        mixed_config.english_mixed_raw = true;
        let mut mixed_expected = Session::new(settings.clone());
        mixed_expected.configure_english(&mixed_config, &[]);
        mixed_expected.set_mix(Some(Arc::clone(&mix)));
        mixed_expected.query_build(&lex, "y", false);
        let mut mixed_actual = Session::new(settings.clone());
        mixed_actual.configure_english(&mixed_config, &[]);
        mixed_actual.set_mix(Some(Arc::clone(&mix)));
        assert!(mixed_actual.query_build_window(&lex, "y", false, 36));
        assert_eq!(mixed_actual.query_total(), mixed_expected.query_total());
        let compare = 36.min(mixed_expected.query_total());
        assert_eq!(
            mixed_actual.query_candidates(0, compare),
            mixed_expected.query_candidates(0, compare)
        );
        let first = mixed_expected.query_candidates(0, 2);
        assert!(!first[0].pinyin);
        assert_ne!(first[0].word, "y");
        assert_eq!(first[1].word, "y");
        assert!(first[1].english);
        assert_eq!(mixed_actual.query_candidates(0, 2), first);
        let mut mixed_narrow = Session::new(settings.clone());
        mixed_narrow.configure_english(&mixed_config, &[]);
        mixed_narrow.set_mix(Some(Arc::clone(&mix)));
        assert!(mixed_narrow.query_build_window(&lex, "y", false, 1));
        assert_eq!(mixed_narrow.query_total(), mixed_expected.query_total());
        assert!(mixed_narrow.query_is_partial());
        assert_eq!(
            mixed_narrow.query_candidates(0, 1),
            mixed_expected.query_candidates(0, 1)
        );
        // Loaded frequency counts require the sort path.
        let mut counted = Session::new(settings.clone());
        counted.configure_english(&config, &[]);
        counted.set_mix(Some(Arc::clone(&mix)));
        counted.learning_mut().record(&pinyin_words[0]);
        let mut expected = Session::new(settings);
        expected.configure_english(&config, &[]);
        expected.set_mix(Some(mix));
        expected.learning_mut().record(&pinyin_words[0]);
        expected.query_build(&lex, "y", false);
        assert!(!counted.query_build_window(&lex, "y", false, 36));
        assert_eq!(counted.query_total(), expected.query_total());
        let compare = 36.min(expected.query_total());
        assert_eq!(
            counted.query_candidates(0, compare),
            expected.query_candidates(0, compare)
        );
        // Buffers longer than two letters always use the full path.
        assert!(!counted.query_build_window(&lex, "ya", true, 36));
    }
}
