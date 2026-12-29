//! Service-backed bounded candidate queries for the TSF session.
//!
//! The service owns the code table, user-table overlay, Mix and association
//! index. This adapter only sends the current query intent/configuration and
//! receives a bounded page; failures open a short circuit breaker so the key
//! path falls back to the local session without paying the pipe timeout on
//! every key.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wubi_ime_core::{
    CandidateOrder, Learning, QueryBackend, QueryCandidate, QueryEnglishConfig, QueryPage,
    QueryProbe, QueryProbeRequest, QueryRequest, Settings,
};
use wubi_lexd::client::{self, LexError, QUERY_TIMEOUT};
use wubi_lexd::protocol::{
    ErrorCode, QueryEnglish, QuerySettings, MAX_ASSOCIATION_LIMIT, MAX_QUERY_WINDOW,
};

/// After a failure, skip the service long enough that one stalled or stopped
/// process cannot add a pipe timeout to every keystroke.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(1);

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn new_session_id() -> u64 {
    let pid = std::process::id() as u64;
    let counter = NEXT_SESSION.fetch_add(1, Ordering::Relaxed) & 0xFFFF_FFFF;
    (pid << 32) | counter.max(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EnglishKey {
    raw: bool,
    candidates: bool,
    protect: bool,
    learn: bool,
    space: bool,
    customary_case: bool,
    mode: u32,
    mixed_raw: bool,
    personal_ptr: usize,
    personal_len: usize,
}

impl EnglishKey {
    fn of(config: Option<&QueryEnglishConfig>) -> Option<Self> {
        config.map(|config| Self {
            raw: config.raw,
            candidates: config.candidates,
            protect: config.protect,
            learn: config.learn,
            space: config.space,
            customary_case: config.customary_case,
            mode: config.mode,
            mixed_raw: config.mixed_raw,
            personal_ptr: config.personal_words.as_ptr() as usize,
            personal_len: config.personal_words.len(),
        })
    }
}

struct BackendState {
    configured: bool,
    generation: u64,
    settings: Option<Settings>,
    learning: Option<Learning>,
    english: Option<EnglishKey>,
}

impl BackendState {
    fn matches(
        &self,
        settings: &Settings,
        learning: &Learning,
        english: Option<&QueryEnglishConfig>,
    ) -> bool {
        self.configured
            && self.settings.as_ref() == Some(settings)
            && self.learning.as_ref() == Some(learning)
            && self.english == EnglishKey::of(english)
    }
}

pub struct ServiceBackend {
    session: u64,
    state: Mutex<BackendState>,
    failed: AtomicBool,
    healthy: AtomicBool,
    last_failure: Mutex<Option<Instant>>,
}

impl ServiceBackend {
    pub fn new() -> Self {
        Self {
            session: new_session_id(),
            state: Mutex::new(BackendState {
                configured: false,
                generation: 0,
                settings: None,
                learning: None,
                english: None,
            }),
            failed: AtomicBool::new(false),
            healthy: AtomicBool::new(false),
            last_failure: Mutex::new(None),
        }
    }

    /// True after at least one successful service query since the last failure.
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    /// True when the latest service attempt failed (the circuit breaker is
    /// open until the cooldown elapses).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn session_id(&self) -> u64 {
        self.session
    }

    fn circuit_open(&self) -> bool {
        self.last_failure
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some_and(|at| at.elapsed() < FAILURE_COOLDOWN)
    }

    fn mark_success(&self, generation: u64) {
        self.failed.store(false, Ordering::Release);
        self.healthy.store(true, Ordering::Release);
        *self
            .last_failure
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.generation = generation;
    }

    fn mark_failure(&self) {
        self.failed.store(true, Ordering::Release);
        self.healthy.store(false, Ordering::Release);
        *self
            .last_failure
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Instant::now());
    }

    fn configure_locked(
        &self,
        state: &mut BackendState,
        settings: &Settings,
        learning: &Learning,
        english: Option<&QueryEnglishConfig>,
    ) -> Result<(), LexError> {
        let wire_settings = wire_settings(settings);
        let wire_english = english.map(wire_english);
        let learning_text = learning.to_text();
        let generation = client::query_configure(
            self.session,
            &wire_settings,
            wire_english.as_ref(),
            &learning_text,
            QUERY_TIMEOUT,
        )?;
        state.configured = true;
        state.generation = generation;
        state.settings = Some(settings.clone());
        state.learning = Some(learning.clone());
        state.english = EnglishKey::of(english);
        Ok(())
    }

    fn ensure_configured(
        &self,
        state: &mut BackendState,
        settings: &Settings,
        learning: &Learning,
        english: Option<&QueryEnglishConfig>,
    ) -> Result<(), LexError> {
        if state.matches(settings, learning, english) {
            return Ok(());
        }
        self.configure_locked(state, settings, learning, english)
    }

    fn query_locked(
        &self,
        request: &QueryRequest<'_>,
    ) -> Result<QueryPage, LexError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        self.ensure_configured(&mut state, request.settings, request.learning, request.english)?;
        let start = u32::try_from(request.start).unwrap_or(u32::MAX);
        let limit = request.limit.clamp(1, MAX_QUERY_WINDOW) as u32;
        let refresh = || {
            client::query_refresh(
                self.session,
                request.buffer,
                request.staged_nonempty,
                start,
                limit,
                QUERY_TIMEOUT,
            )
        };
        let page = match refresh() {
            Err(LexError::Server(ErrorCode::SessionUnknown)) => {
                state.configured = false;
                self.ensure_configured(
                    &mut state,
                    request.settings,
                    request.learning,
                    request.english,
                )?;
                refresh()?
            }
            other => other?,
        };
        let generation = page.generation;
        let page = convert_page(page);
        drop(state);
        self.mark_success(generation);
        Ok(page)
    }

    fn probe_locked(&self, request: &QueryProbeRequest<'_>) -> Result<QueryProbe, LexError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        self.ensure_configured(&mut state, request.settings, request.learning, request.english)?;
        let probe = |session| {
            client::query_probe(session, request.buffer, QUERY_TIMEOUT)
        };
        let result = match probe(self.session) {
            Err(LexError::Server(ErrorCode::SessionUnknown)) => {
                state.configured = false;
                self.ensure_configured(
                    &mut state,
                    request.settings,
                    request.learning,
                    request.english,
                )?;
                probe(self.session)?
            }
            other => other?,
        };
        let generation = result.generation;
        let probe = QueryProbe {
            pinyin_prefix: result.pinyin_prefix,
            english_prefix: result.english_prefix,
        };
        drop(state);
        self.mark_success(generation);
        Ok(probe)
    }

    /// Ask the service for associations for one prefix. Returns `None` when the
    /// service is unavailable, unconfigured, or the bounded call fails, so the
    /// caller can merge/fall back locally.
    pub fn associate(
        &self,
        prefix: &str,
        allow_single: bool,
        limit: usize,
    ) -> Option<Vec<String>> {
        if self.circuit_open() {
            self.failed.store(true, Ordering::Release);
            return None;
        }
        let configured = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.configured
        };
        if !configured {
            return None;
        }
        let limit = limit.clamp(1, MAX_ASSOCIATION_LIMIT as usize) as u32;
        match client::associate(self.session, prefix, allow_single, limit, QUERY_TIMEOUT) {
            Ok(hits) => {
                let generation = self
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .generation;
                self.mark_success(generation);
                Some(hits)
            }
            Err(LexError::Server(ErrorCode::SessionUnknown)) => {
                let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
                state.configured = false;
                self.mark_failure();
                None
            }
            Err(_) => {
                self.mark_failure();
                None
            }
        }
    }

    /// Best-effort session close for Deactivate; runs off the TSF thread.
    pub fn close_async(self: &Arc<Self>) {
        let configured = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.configured
        };
        if !configured {
            return;
        }
        let session = self.session;
        std::thread::spawn(move || {
            let _ = client::query_close(session, QUERY_TIMEOUT);
        });
    }
}

impl Default for ServiceBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryBackend for ServiceBackend {
    fn query(&self, request: &QueryRequest<'_>) -> Option<QueryPage> {
        if self.circuit_open() {
            self.failed.store(true, Ordering::Release);
            return None;
        }
        match self.query_locked(request) {
            Ok(page) => Some(page),
            Err(_) => {
                self.mark_failure();
                None
            }
        }
    }

    fn probe(&self, request: &QueryProbeRequest<'_>) -> Option<QueryProbe> {
        if self.circuit_open() {
            self.failed.store(true, Ordering::Release);
            return None;
        }
        match self.probe_locked(request) {
            Ok(probe) => Some(probe),
            Err(_) => {
                self.mark_failure();
                None
            }
        }
    }
}

fn wire_settings(settings: &Settings) -> QuerySettings {
    QuerySettings {
        pinyin_mix: settings.pinyin_mix,
        max_candidates: settings.max_candidates.clamp(1, 9) as u32,
        candidate_order: match settings.candidate_order {
            CandidateOrder::WubiFirst => 0,
            CandidateOrder::PinyinFirst => 1,
            CandidateOrder::Frequency => 2,
        },
        candidate_encoding: settings.candidate_encoding,
        pinyin_hint: settings.pinyin_hint,
        dedup_candidates: settings.dedup_candidates,
        group_candidates: settings.group_candidates,
    }
}

fn wire_english(config: &QueryEnglishConfig) -> QueryEnglish {
    QueryEnglish {
        enabled: config.enabled,
        raw: config.raw,
        candidates: config.candidates,
        protect: config.protect,
        learn: config.learn,
        space: config.space,
        customary_case: config.customary_case,
        mode: config.mode,
        mixed_raw: config.mixed_raw,
        personal: config.personal_words.clone(),
    }
}

fn convert_candidate(candidate: wubi_lexd::protocol::QueryCandidate) -> QueryCandidate {
    QueryCandidate {
        word: candidate.word,
        code: candidate.code,
        weight: candidate.weight,
        exact: candidate.exact,
        pinyin: candidate.pinyin,
        english: candidate.english,
        initials: candidate.initials,
        hint: candidate.hint,
    }
}

fn convert_page(page: wubi_lexd::protocol::QueryPage) -> QueryPage {
    QueryPage {
        total: page.total as usize,
        start: page.start as usize,
        candidates: page.candidates.into_iter().map(convert_candidate).collect(),
        exact_count: page.exact_count as usize,
        exact_top: page.exact_top,
        has_wubi: page.has_wubi,
        top_pinyin: page.top_pinyin,
        mix_available: page.mix_available,
        english_prefix: page.english_prefix,
        generation: page.generation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_settings_mirrors_core_options() {
        let settings = Settings {
            max_candidates: 12,
            pinyin_mix: false,
            candidate_order: CandidateOrder::PinyinFirst,
            candidate_encoding: false,
            pinyin_hint: false,
            dedup_candidates: false,
            group_candidates: false,
            ..Settings::default()
        };
        let wire = wire_settings(&settings);
        assert!(!wire.pinyin_mix);
        assert_eq!(wire.max_candidates, 9);
        assert_eq!(wire.candidate_order, 1);
        assert!(!wire.candidate_encoding);
        assert!(!wire.pinyin_hint);
        assert!(!wire.dedup_candidates);
        assert!(!wire.group_candidates);
    }

    #[test]
    fn failed_service_opens_the_circuit_without_touching_the_pipe() {
        let backend = ServiceBackend::new();
        backend.mark_failure();
        assert!(backend.failed());
        assert!(!backend.healthy());
        let settings = Settings::default();
        let learning = Learning::new();
        let page = backend.query(&QueryRequest {
            buffer: "a",
            settings: &settings,
            learning: &learning,
            staged_nonempty: false,
            english: None,
            start: 0,
            limit: 36,
        });
        assert!(page.is_none());
        assert!(backend.associate("中", false, 8).is_none());
        backend.mark_success(3);
        assert!(backend.healthy());
        assert!(!backend.failed());
    }

    #[test]
    fn english_key_changes_when_personal_words_are_replaced() {
        let mut config = QueryEnglishConfig {
            enabled: true,
            raw: false,
            candidates: true,
            protect: false,
            learn: false,
            space: true,
            customary_case: false,
            mode: 1,
            mixed_raw: false,
            personal_words: vec!["one".into()],
        };
        let first = EnglishKey::of(Some(&config));
        config.personal_words = vec!["two".into()];
        let second = EnglishKey::of(Some(&config));
        assert_ne!(first, second);
        assert_eq!(second, EnglishKey::of(Some(&config)));
        config.mixed_raw = true;
        assert_ne!(second, EnglishKey::of(Some(&config)));
    }
}
