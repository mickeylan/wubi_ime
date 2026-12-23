//! C ABI around a Wubi [`Session`] for native input-method hosts (the macOS
//! InputMethodKit bundle). The host owns an opaque `WubiEngine` pointer; key
//! calls return an outcome bitfield and may leave text in the engine's
//! pending-commit slot, retrieved with `wubi_engine_take_commit`.
//!
//! The engine also owns the mode state the Windows TSF layer kept in its
//! `State`: Chinese/English mode, full-width punctuation, full/half shape and
//! the digit-punctuation rule. Character events go through
//! `wubi_engine_handle_char`, which mirrors the TSF `process_key` punctuation
//! and full-shape path.
//!
//! Beyond the key loop the FFI exposes the core modules that are shared with
//! the Windows layer: pinyin learning persistence, the user-table overlay,
//! post-commit associations, English arbitration and the optional pinyin
//! word list used for mixed input.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wubi_ime_core::config::Config;
use wubi_ime_core::punct::{full_shape, has_full_width, Punctuator};
use wubi_ime_core::{Learning, Mix, Outcome, Session};
use wubi_lex::user_table_store::{AssociationStore, UserTableCache, UserTableStore};
use wubi_lex::{AssociationIndex, Lexicon, PinyinLexicon, ReverseIndex};

pub const WUBI_OUTCOME_CONSUMED: u32 = 1;
pub const WUBI_OUTCOME_CANCELLED: u32 = 2;
pub const WUBI_OUTCOME_CHANGED: u32 = 4;

/// How often the user-table file is polled when a host asks for changes.
const USER_TABLE_POLL: Duration = Duration::from_secs(1);

struct UserTableState {
    cache: UserTableCache,
    store: UserTableStore,
    last_poll: Instant,
}

/// A loaded code table shared between engines/controllers.
pub struct WubiLexicon {
    lexicon: Arc<Lexicon>,
    /// System YAML snapshot the user table overlay is applied to.
    base: Arc<Lexicon>,
    user_table: Option<UserTableState>,
    /// Shared post-commit association index built once per lexicon snapshot.
    association: Arc<AssociationIndexCache>,
}

/// Shared post-commit association index cache. The key pairs the lexicon
/// snapshot (a store is replaced whenever the lexicon changes) with the
/// pinyin word list, matching the Windows TSF snapshot key.
#[derive(Default)]
struct AssociationIndexCache {
    state: Mutex<AssociationCacheState>,
}

#[derive(Default)]
struct AssociationCacheState {
    index: Option<Arc<AssociationIndex>>,
    /// Outer `None` means no index yet; `Some(key)` records the pinyin
    /// snapshot (`Arc<Mix>` address, `None` when built without a word list).
    index_key: Option<Option<usize>>,
    building_key: Option<Option<usize>>,
    token: u64,
}

/// Whether a cached/building index built for `built` also satisfies a request
/// for `requested`: an index that already includes a pinyin word list is a
/// superset of one built without it, so engines without a mix can reuse it.
fn association_key_satisfies(built: Option<Option<usize>>, requested: Option<usize>) -> bool {
    match built {
        Some(key) => key == requested || (key.is_some() && requested.is_none()),
        None => false,
    }
}

impl AssociationIndexCache {
    fn ensure(self: &Arc<Self>, lexicon: Arc<Lexicon>, mix: Option<Arc<Mix>>) {
        let mix_key = mix.as_ref().map(|mix| Arc::as_ptr(mix) as usize);
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return,
        };
        if state.index.is_some()
            && association_key_satisfies(state.index_key, mix_key)
        {
            return;
        }
        if state.building_key.is_some()
            && association_key_satisfies(state.building_key, mix_key)
        {
            return;
        }
        state.token = state.token.wrapping_add(1);
        let token = state.token;
        state.building_key = Some(mix_key);
        drop(state);
        let cache = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("wubi-association".into())
            .spawn(move || {
                let index =
                    AssociationIndex::new(&lexicon, mix.as_ref().map(|mix| &mix.pinyin));
                if let Ok(mut state) = cache.state.lock() {
                    if state.token == token {
                        state.index = Some(Arc::new(index));
                        state.index_key = Some(mix_key);
                        state.building_key = None;
                    }
                }
            });
        if spawned.is_err() {
            if let Ok(mut state) = self.state.lock() {
                if state.token == token {
                    state.building_key = None;
                }
            }
        }
    }

    fn current(&self) -> Option<Arc<AssociationIndex>> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.index.clone())
    }
}

/// Pinyin word list plus the Wubi reverse index used for mixed input.
pub struct WubiMix {
    mix: Arc<Mix>,
    pinyin_path: PathBuf,
}

pub struct WubiEngine {
    session: Session,
    lexicon: Arc<Lexicon>,
    config: Config,
    config_values: HashMap<String, u32>,
    pending_commit: Option<String>,
    mix: Option<Arc<Mix>>,
    chinese: bool,
    full_width_punct: bool,
    full_shape: bool,
    punctuator: Punctuator,
    last_char_was_digit: bool,
    association_cache: Arc<AssociationIndexCache>,
    association_items: Vec<String>,
    association_selected: usize,
    association_page: usize,
    association_committing: bool,
    association_prefix: Option<String>,
    association_context: String,
    association_store: Option<AssociationStore>,
    english_personal_path: Option<PathBuf>,
    english_personal: Vec<String>,
}

fn write_error(error: *mut c_char, error_len: usize, message: &str) {
    if !error.is_null() && error_len > 0 {
        let bytes = message.as_bytes();
        let take = bytes.len().min(error_len - 1);
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), error as *mut u8, take);
            *error.add(take) = 0;
        }
    }
}

fn to_c_string(value: &str) -> *mut c_char {
    match CString::new(value) {
        Ok(text) => text.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

fn commit_outcome(text: String) -> Outcome {
    if text.is_empty() {
        Outcome::default()
    } else {
        Outcome {
            consumed: true,
            commit: Some(text),
            cancelled: false,
            changed: true,
        }
    }
}

fn is_chinese_word(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            matches!(c,
                '\u{3007}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
                | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{3347f}')
        })
}

fn valid_english_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 64
        && word.is_ascii()
        && word.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\'' || b == b'-')
        && word.bytes().any(|b| b.is_ascii_alphabetic())
}

fn read_english_words(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| valid_english_word(line))
        .map(str::to_string)
        .collect()
}

fn parse_pinyin_text(text: &str) -> PinyinLexicon {
    let mut owned: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, word) = match line.split_once('\t') {
            Some((key, word)) => (key.trim(), word.trim()),
            None => {
                let mut fields = line.split_whitespace();
                match (fields.next(), fields.next()) {
                    (Some(key), Some(word)) => (key, word),
                    _ => continue,
                }
            }
        };
        if key.is_empty() || word.is_empty() {
            continue;
        }
        owned.push((key.to_string(), word.to_string()));
    }
    let pairs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(key, word)| (key.as_str(), word.as_str()))
        .collect();
    PinyinLexicon::from_words(&pairs)
}

fn load_pinyin(path: &str) -> Result<PinyinLexicon, String> {
    let raw = std::fs::read(path).map_err(|err| format!("{path}: {err}"))?;
    if raw.starts_with(b"IMED") {
        PinyinLexicon::from_bytes(&raw).map_err(|err| format!("{path}: {err}"))
    } else {
        let text = String::from_utf8(raw).map_err(|_| format!("{path}: not UTF-8 text"))?;
        Ok(parse_pinyin_text(&text))
    }
}

impl WubiLexicon {
    /// Drop a cached association index when the effective lexicon changed.
    fn reset_association(&mut self) {
        self.association = Arc::new(AssociationIndexCache::default());
    }
}

impl WubiEngine {
    fn build(lexicon: &WubiLexicon, config_values: HashMap<String, u32>) -> Self {
        let config = Config::from_values(|k| config_values.get(k).copied());
        let session = Session::new(config.settings());
        let chinese = !config.default_english;
        WubiEngine {
            session,
            lexicon: Arc::clone(&lexicon.lexicon),
            config,
            config_values,
            pending_commit: None,
            mix: None,
            chinese,
            full_width_punct: true,
            full_shape: false,
            punctuator: Punctuator::new(),
            last_char_was_digit: false,
            association_cache: Arc::clone(&lexicon.association),
            association_items: Vec::new(),
            association_selected: 0,
            association_page: 0,
            association_committing: false,
            association_prefix: None,
            association_context: String::new(),
            association_store: None,
            english_personal_path: None,
            english_personal: Vec::new(),
        }
    }

    fn rebuild_config(&mut self) {
        let values = &self.config_values;
        self.config = Config::from_values(|k| values.get(k).copied());
        self.session.set_settings(self.config.settings());
        self.apply_mix();
        if !self.config.association {
            self.reset_association();
        }
        self.ensure_association_index();
        self.refresh_after_settings();
    }

    /// `Session::set_settings` keeps the existing pool; lookup/ranking options
    /// only take effect on the active composition after a refresh.
    fn refresh_after_settings(&mut self) {
        if self.session.is_composing() && !self.session.is_inline_ascii() {
            self.session.refresh(&self.lexicon);
        }
    }

    fn apply_mix(&mut self) {
        if self.config.pinyin_mix {
            self.session.set_mix(self.mix.clone());
        } else {
            self.session.set_mix(None);
        }
    }

    fn reset_digit_tracking(&mut self) {
        self.last_char_was_digit = false;
    }

    fn reset_association(&mut self) {
        self.clear_association();
        self.association_committing = false;
        self.association_prefix = None;
        self.association_context.clear();
    }

    fn clear_association(&mut self) {
        self.association_items.clear();
        self.association_selected = 0;
        self.association_page = 0;
    }

    fn association_size(&self) -> usize {
        self.config.association_size.max(1) as usize
    }

    fn association_page_len(&self) -> usize {
        let start = self.association_page * self.association_size();
        self.association_items
            .len()
            .saturating_sub(start)
            .min(self.association_size())
    }

    fn association_index(&self) -> Option<Arc<AssociationIndex>> {
        self.association_cache.current()
    }

    /// Build the association index once per lexicon + pinyin snapshot in a
    /// worker thread so a commit never waits for the full table scan.
    fn ensure_association_index(&mut self) {
        if !self.config.association {
            return;
        }
        self.association_cache
            .ensure(Arc::clone(&self.lexicon), self.mix.clone());
    }

    fn association_commit_success(&mut self, word: &str) {
        self.ensure_association_index();
        let from_association = std::mem::take(&mut self.association_committing);
        if !self.config.association || !is_chinese_word(word) {
            self.reset_association();
            return;
        }
        if self.config.association_learn {
            if let (Some(previous), Some(store)) = (
                self.association_prefix.as_deref(),
                self.association_store.as_ref(),
            ) {
                let _ = store.record(previous, word);
            }
        }
        self.association_prefix = Some(word.to_string());
        if !from_association || self.association_context.len() > 128 {
            self.association_context.clear();
        }
        self.association_context.push_str(word);
        if (from_association && !self.config.association_chain)
            || (!self.config.association_single && self.association_context.chars().count() == 1)
        {
            self.clear_association();
            return;
        }
        let limit = self.association_size() * 10;
        let mut items: Vec<String> = Vec::new();
        if self.config.association_learn {
            if let Some(store) = self.association_store.as_ref() {
                if let Ok(found) = store.suggest(word, limit) {
                    items = found;
                }
            }
        }
        if let Some(index) = self.association_index() {
            let context = self.association_context.clone();
            let mut prefixes = vec![context.as_str(), word];
            if prefixes[0] == prefixes[1] {
                prefixes.pop();
            }
            for prefix in prefixes {
                for suffix in index.suggest(prefix, self.config.association_single, limit) {
                    if items.len() >= limit {
                        break;
                    }
                    if !items.iter().any(|item| item.as_str() == suffix) {
                        items.push(suffix.to_string());
                    }
                }
            }
        }
        self.association_items = items;
        self.association_selected = 0;
        self.association_page = 0;
    }

    fn association_move(&mut self, delta: i32) -> bool {
        if self.association_items.is_empty() {
            return false;
        }
        let len = self.association_items.len() as i64;
        let next = (self.association_selected as i64 + delta as i64).rem_euclid(len) as usize;
        let changed = next != self.association_selected;
        self.association_selected = next;
        self.association_page = self.association_selected / self.association_size();
        changed
    }

    fn association_page_move(&mut self, direction: i32) -> bool {
        if self.association_items.is_empty() {
            return false;
        }
        let size = self.association_size();
        let pages = self.association_items.len().div_ceil(size) as i32;
        let next = (self.association_page as i32 + direction).rem_euclid(pages.max(1)) as usize;
        let changed = next != self.association_page;
        self.association_page = next;
        self.association_selected = (next * size).min(self.association_items.len() - 1);
        changed
    }

    fn association_select(&mut self, offset: usize) -> Option<Outcome> {
        let size = self.association_size();
        if offset >= size {
            return None;
        }
        let index = self.association_page * size + offset;
        let text = self.association_items.get(index)?.clone();
        self.association_committing = true;
        self.clear_association();
        Some(commit_outcome(text))
    }

    /// Record a pending commit and update the post-commit association state,
    /// mirroring the Windows TSF commit handler.
    fn record_outcome(&mut self, outcome: Outcome) -> u32 {
        if let Some(commit) = outcome.commit.as_ref().filter(|text| !text.is_empty()) {
            let text = commit.clone();
            self.pending_commit = Some(text.clone());
            if self.chinese {
                if is_chinese_word(&text) {
                    self.association_commit_success(&text);
                } else {
                    self.reset_association();
                }
                if self.session.is_composing() {
                    self.clear_association();
                }
            } else {
                self.reset_association();
            }
        }
        let mut bits = 0;
        if outcome.consumed {
            bits |= WUBI_OUTCOME_CONSUMED;
        }
        if outcome.cancelled {
            bits |= WUBI_OUTCOME_CANCELLED;
        }
        if outcome.changed {
            bits |= WUBI_OUTCOME_CHANGED;
        }
        bits
    }

    fn toggle_mode(&mut self) -> Outcome {
        self.reset_association();
        self.chinese = !self.chinese;
        if !self.chinese {
            if let Some(raw) = self.session.take_raw() {
                if !raw.is_empty() {
                    return commit_outcome(raw);
                }
            }
        }
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed: true,
        }
    }

    fn handle_char(&mut self, ch: char) -> Outcome {
        let after_digit = self.last_char_was_digit;
        self.last_char_was_digit = false;
        if !self.chinese {
            return Outcome::default();
        }
        if !self.association_items.is_empty() {
            if ch.is_ascii_digit() {
                let digit = (ch as u32) - ('0' as u32);
                let size = self.association_size();
                if digit >= 1 && (digit as usize) <= size {
                    if let Some(outcome) = self.association_select(digit as usize - 1) {
                        return outcome;
                    }
                }
                self.reset_association();
            } else if ch == ' ' {
                self.reset_association();
                return Outcome {
                    consumed: true,
                    commit: None,
                    cancelled: false,
                    changed: true,
                };
            } else if ch.is_ascii_alphabetic() {
                self.clear_association();
            } else {
                self.reset_association();
            }
        }
        if self.session.is_inline_ascii() {
            if ch.is_ascii_alphanumeric() || ch.is_ascii_punctuation() || ch == ' ' {
                return self.session.push_ascii(ch);
            }
            return Outcome::default();
        }
        let composing = self.session.is_composing();

        // Full-width shape outside a composition: space, digits, uppercase.
        if self.full_shape
            && !composing
            && (ch == ' ' || ch.is_ascii_digit() || ch.is_ascii_uppercase())
        {
            return commit_outcome(full_shape(ch).to_string());
        }

        if ch.is_ascii_punctuation() {
            let full = self.full_width_punct
                && has_full_width(ch)
                && !(self.config.digit_punct && after_digit && matches!(ch, '.' | ':'));
            if !composing && !full && !self.full_shape {
                return Outcome::default();
            }
            // Punctuation first commits the selected candidate, as Space would.
            let mut text = self.session.take_selection().unwrap_or_default();
            if full {
                text.push_str(&self.punctuator.convert(ch));
            } else if self.full_shape {
                text.push(full_shape(ch));
            } else {
                text.push(ch);
            }
            return commit_outcome(text);
        }

        if ch.is_ascii_digit() {
            if composing {
                if let Some(digit) = ch.to_digit(10) {
                    return self.session.digit(digit);
                }
                return Outcome::default();
            }
            self.last_char_was_digit = true;
            return Outcome::default();
        }

        if ch.is_ascii_alphabetic() {
            if ch.is_ascii_uppercase() && !composing {
                return Outcome::default();
            }
            let lower = ch.to_ascii_lowercase();
            return self.session.type_letter(lower, &self.lexicon);
        }

        Outcome::default()
    }

    fn shift_tap(&mut self, right: bool) -> Outcome {
        if !self.chinese || !self.session.is_composing() {
            return self.toggle_mode();
        }
        let inline = self.session.is_inline_ascii();
        if right {
            if !inline {
                self.chinese = false;
            }
            match self.session.take_selection() {
                Some(text) if !text.is_empty() => commit_outcome(text),
                _ => Outcome {
                    consumed: true,
                    commit: None,
                    cancelled: false,
                    changed: true,
                },
            }
        } else if inline {
            self.session.leave_inline_ascii(&self.lexicon)
        } else {
            self.session.enter_inline_ascii(None)
        }
    }
}

/// Load a YAML code table once so several sessions can share it. Returns
/// null on failure and writes a UTF-8 message into `error` when non-null.
///
/// # Safety
/// `yaml_path` must be a valid NUL-terminated string; `error` must point to
/// at least `error_len` writable bytes (or be null).
#[no_mangle]
pub unsafe extern "C" fn wubi_lexicon_load(
    yaml_path: *const c_char,
    error: *mut c_char,
    error_len: usize,
) -> *mut WubiLexicon {
    if yaml_path.is_null() {
        write_error(error, error_len, "yaml path is null");
        return ptr::null_mut();
    }
    let path = match CStr::from_ptr(yaml_path).to_str() {
        Ok(path) => path,
        Err(_) => {
            write_error(error, error_len, "yaml path is not valid UTF-8");
            return ptr::null_mut();
        }
    };
    match Lexicon::open_yaml(path) {
        Ok(lexicon) => {
            let lexicon = Arc::new(lexicon);
            Box::into_raw(Box::new(WubiLexicon {
                base: Arc::clone(&lexicon),
                lexicon,
                user_table: None,
                association: Arc::new(AssociationIndexCache::default()),
            }))
        }
        Err(err) => {
            write_error(error, error_len, &format!("{path}: {err}"));
            ptr::null_mut()
        }
    }
}

/// Attach the per-user overlay file to a loaded code table and apply it now.
/// Returns false (with a message in `error`) when the file exists but cannot be
/// parsed; the current snapshot stays active and polling keeps watching it.
///
/// # Safety
/// `lexicon` must be live; `path` a NUL-terminated string; `error` at least
/// `error_len` writable bytes (or null).
#[no_mangle]
pub unsafe extern "C" fn wubi_lexicon_set_user_table(
    lexicon: *mut WubiLexicon,
    path: *const c_char,
    error: *mut c_char,
    error_len: usize,
) -> bool {
    let Some(lexicon) = lexicon.as_mut() else {
        return false;
    };
    if path.is_null() {
        write_error(error, error_len, "user table path is null");
        return false;
    }
    let Ok(path) = CStr::from_ptr(path).to_str() else {
        write_error(error, error_len, "user table path is not valid UTF-8");
        return false;
    };
    let store = UserTableStore::new(path);
    let mut cache = UserTableCache::new(Arc::clone(&lexicon.base));
    match cache.refresh(&store) {
        Ok(_) => {
            let current = cache.lexicon();
            lexicon.lexicon = current;
            lexicon.user_table = Some(UserTableState {
                cache,
                store,
                last_poll: Instant::now(),
            });
            lexicon.reset_association();
            true
        }
        Err(err) => {
            write_error(error, error_len, &format!("{path}: {err}"));
            lexicon.user_table = Some(UserTableState {
                cache,
                store,
                last_poll: Instant::now(),
            });
            false
        }
    }
}

/// Poll the user-table file at most once per second (or now when `force`).
/// Returns true when the effective lexicon snapshot changed; the caller must
/// then rebuild mixed-input data and swap both into live engines.
///
/// # Safety
/// `lexicon` must be live.
#[no_mangle]
pub unsafe extern "C" fn wubi_lexicon_poll_user_table(
    lexicon: *mut WubiLexicon,
    force: bool,
) -> bool {
    let Some(lexicon) = lexicon.as_mut() else {
        return false;
    };
    let changed = {
        let Some(state) = lexicon.user_table.as_mut() else {
            return false;
        };
        if !force && state.last_poll.elapsed() < USER_TABLE_POLL {
            return false;
        }
        state.last_poll = Instant::now();
        matches!(state.cache.refresh(&state.store), Ok(true))
    };
    if !changed {
        return false;
    }
    let current = lexicon.user_table.as_ref().map(|state| state.cache.lexicon());
    if let Some(current) = current {
        lexicon.lexicon = current;
    }
    lexicon.reset_association();
    true
}

/// # Safety
/// `lexicon` must come from `wubi_lexicon_load` and not have been freed.
#[no_mangle]
pub unsafe extern "C" fn wubi_lexicon_free(lexicon: *mut WubiLexicon) {
    if !lexicon.is_null() {
        drop(Box::from_raw(lexicon));
    }
}

/// Load the pinyin word list for mixed input. Accepts the Microsoft
/// `ChsPinyin.lex` (`IMED`) image or a UTF-8 text table with one
/// `pinyin<TAB>word` (or whitespace separated) pair per line.
///
/// # Safety
/// `lexicon` must be live; `pinyin_path` a NUL-terminated string;
/// `error` at least `error_len` writable bytes (or null).
#[no_mangle]
pub unsafe extern "C" fn wubi_mix_load(
    lexicon: *const WubiLexicon,
    pinyin_path: *const c_char,
    error: *mut c_char,
    error_len: usize,
) -> *mut WubiMix {
    let Some(lexicon) = lexicon.as_ref() else {
        write_error(error, error_len, "lexicon is null");
        return ptr::null_mut();
    };
    if pinyin_path.is_null() {
        write_error(error, error_len, "pinyin path is null");
        return ptr::null_mut();
    }
    let path = match CStr::from_ptr(pinyin_path).to_str() {
        Ok(path) => path,
        Err(_) => {
            write_error(error, error_len, "pinyin path is not valid UTF-8");
            return ptr::null_mut();
        }
    };
    let pinyin = match load_pinyin(path) {
        Ok(pinyin) => pinyin,
        Err(message) => {
            write_error(error, error_len, &message);
            return ptr::null_mut();
        }
    };
    let codes = ReverseIndex::new(&lexicon.lexicon);
    Box::into_raw(Box::new(WubiMix {
        mix: Arc::new(Mix { pinyin, codes }),
        pinyin_path: PathBuf::from(path),
    }))
}

/// Rebuild the reverse (word -> Wubi code) index after the lexicon snapshot
/// changed, keeping the already loaded pinyin word list.
///
/// # Safety
/// `mix` must be live; `lexicon` must be live.
#[no_mangle]
pub unsafe extern "C" fn wubi_mix_rebuild(
    mix: *mut WubiMix,
    lexicon: *const WubiLexicon,
) -> bool {
    let (Some(mix), Some(lexicon)) = (mix.as_mut(), lexicon.as_ref()) else {
        return false;
    };
    let Some(path) = mix.pinyin_path.to_str() else {
        return false;
    };
    let Ok(pinyin) = load_pinyin(path) else {
        return false;
    };
    let codes = ReverseIndex::new(&lexicon.lexicon);
    mix.mix = Arc::new(Mix { pinyin, codes });
    true
}

/// Number of pinyin words in the loaded word list.
///
/// # Safety
/// `mix` must be a live pointer from `wubi_mix_load`.
#[no_mangle]
pub unsafe extern "C" fn wubi_mix_word_count(mix: *const WubiMix) -> usize {
    mix.as_ref().map_or(0, |mix| mix.mix.pinyin.len())
}

/// # Safety
/// `mix` must come from `wubi_mix_load` and not have been freed.
#[no_mangle]
pub unsafe extern "C" fn wubi_mix_free(mix: *mut WubiMix) {
    if !mix.is_null() {
        drop(Box::from_raw(mix));
    }
}

/// Attach (or clear, when null) the pinyin word list used by mixed input.
/// The list only takes effect while the `PinyinMixEnable` option is on.
///
/// # Safety
/// `engine` must be live; `mix` null or a live pointer from `wubi_mix_load`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_set_mix(engine: *mut WubiEngine, mix: *const WubiMix) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    engine.mix = mix.as_ref().map(|mix| Arc::clone(&mix.mix));
    engine.apply_mix();
    engine.ensure_association_index();
    true
}

/// Create an engine using an already loaded code table. The engine keeps the
/// lexicon alive on its own. Returns null when `lexicon` is null.
///
/// # Safety
/// `lexicon` must be a live pointer from `wubi_lexicon_load`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_new_with_lexicon(
    lexicon: *const WubiLexicon,
) -> *mut WubiEngine {
    let Some(lexicon) = lexicon.as_ref() else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(WubiEngine::build(lexicon, HashMap::new())))
}

/// Swaps in a newly loaded code table when no composition is active.
///
/// # Safety
/// Both pointers must be live handles from this library.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_replace_lexicon(
    engine: *mut WubiEngine,
    lexicon: *const WubiLexicon,
) -> bool {
    let (Some(engine), Some(lexicon)) = (engine.as_mut(), lexicon.as_ref()) else {
        return false;
    };
    if engine.session.is_composing() {
        return false;
    }
    engine.lexicon = Arc::clone(&lexicon.lexicon);
    engine.association_cache = Arc::clone(&lexicon.association);
    engine.reset_association();
    engine.ensure_association_index();
    true
}

/// Load the YAML code table and create an engine. Returns null on failure and
/// writes a UTF-8 message into `error` when it is non-null.
///
/// # Safety
/// `yaml_path` must be a valid NUL-terminated string; `error` must point to
/// at least `error_len` writable bytes (or be null).
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_new(
    yaml_path: *const c_char,
    error: *mut c_char,
    error_len: usize,
) -> *mut WubiEngine {
    let lexicon = wubi_lexicon_load(yaml_path, error, error_len);
    if lexicon.is_null() {
        return ptr::null_mut();
    }
    let engine = wubi_engine_new_with_lexicon(lexicon);
    wubi_lexicon_free(lexicon);
    engine
}

/// # Safety
/// `engine` must come from `wubi_engine_new` and not have been freed.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_free(engine: *mut WubiEngine) {
    if !engine.is_null() {
        drop(Box::from_raw(engine));
    }
}

/// Current value of one `Config` option, or 0 when the key is unknown.
///
/// # Safety
/// `engine` must be a live pointer; `key` a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_config_value(
    engine: *mut WubiEngine,
    key: *const c_char,
) -> u32 {
    let Some(engine) = engine.as_ref() else {
        return 0;
    };
    if key.is_null() {
        return 0;
    }
    let Ok(key) = CStr::from_ptr(key).to_str() else {
        return 0;
    };
    engine
        .config
        .values()
        .into_iter()
        .find(|(name, _)| *name == key)
        .map_or(0, |(_, value)| value)
}

/// Sets one `Config` option and applies it. Returns false when the key is
/// unknown.
///
/// # Safety
/// `engine` must be a live pointer; `key` a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_config_set(
    engine: *mut WubiEngine,
    key: *const c_char,
    value: u32,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    if key.is_null() {
        return false;
    }
    let Ok(key) = CStr::from_ptr(key).to_str() else {
        return false;
    };
    if !engine.config.values().iter().any(|(name, _)| *name == key) {
        return false;
    }
    engine.config_values.insert(key.to_string(), value);
    engine.rebuild_config();
    true
}

/// Merge saved pinyin learning counts from `path` into the engine. Missing
/// files are ignored. Returns true when a file was read.
///
/// # Safety
/// `engine` must be live; `path` a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_learning_load(
    engine: *mut WubiEngine,
    path: *const c_char,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    if path.is_null() {
        return false;
    }
    let Ok(path) = CStr::from_ptr(path).to_str() else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let saved = Learning::parse(&text);
    engine.session.learning_mut().merge(&saved);
    true
}

/// Save dirty pinyin learning counts to `path`, merging whatever is already
/// stored there so concurrent sessions do not lose each other's commits.
///
/// # Safety
/// `engine` must be live; `path` a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_learning_save(
    engine: *mut WubiEngine,
    path: *const c_char,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    if !engine.session.learning_mut().take_dirty() {
        return true;
    }
    if path.is_null() {
        return false;
    }
    let Ok(path) = CStr::from_ptr(path).to_str() else {
        return false;
    };
    if let Ok(text) = std::fs::read_to_string(path) {
        let saved = Learning::parse(&text);
        engine.session.learning_mut().merge(&saved);
    }
    let path = PathBuf::from(path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let result = std::fs::write(&tmp, engine.session.learning().to_text())
        .and_then(|()| std::fs::rename(&tmp, &path));
    match result {
        Ok(()) => true,
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            false
        }
    }
}

/// Opt the session into English arbitration using the current config and the
/// personal word list at `personal_path` (one English word per line, optional;
/// the path is remembered for `wubi_engine_save_english_learning`).
///
/// # Safety
/// `engine` must be live; `personal_path` null or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_configure_english(
    engine: *mut WubiEngine,
    personal_path: *const c_char,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    let path = if personal_path.is_null() {
        None
    } else {
        CStr::from_ptr(personal_path)
            .to_str()
            .ok()
            .map(PathBuf::from)
    };
    let words = path
        .as_deref()
        .map(read_english_words)
        .unwrap_or_default();
    engine.english_personal_path = path;
    engine.english_personal = words.clone();
    engine.session.configure_english(&engine.config, &words);
    engine.refresh_after_settings();
    true
}

/// Persist a word the user explicitly selected from the English candidate
/// list. Returns true when a word was added to the personal list.
///
/// # Safety
/// `engine` must be live.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_save_english_learning(engine: *mut WubiEngine) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    let Some(word) = engine.session.take_english_learning() else {
        return false;
    };
    if !valid_english_word(&word) {
        return false;
    }
    let Some(path) = engine.english_personal_path.clone() else {
        return false;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut words = read_english_words(&path);
    let mut changed = false;
    if !words.iter().any(|existing| existing.eq_ignore_ascii_case(&word)) {
        words.push(word);
        changed = true;
        let text: String = words.iter().map(|word| format!("{word}\n")).collect();
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let result = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
    }
    if changed {
        engine.english_personal = words.clone();
        engine.session.configure_english(&engine.config, &words);
        engine.refresh_after_settings();
    }
    changed
}

/// Set the adjacent-word learning store used when `AssociationLearnEnable` is
/// on.
///
/// # Safety
/// `engine` must be live; `path` a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_set_association_store(
    engine: *mut WubiEngine,
    path: *const c_char,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    if path.is_null() {
        return false;
    }
    let Ok(path) = CStr::from_ptr(path).to_str() else {
        return false;
    };
    engine.association_store = Some(AssociationStore::new(path));
    true
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_type_letter(
    engine: *mut WubiEngine,
    ch: c_char,
) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let byte = ch as u8;
    let ch = match byte {
        b'a'..=b'z' => byte as char,
        b'A'..=b'Z' => (byte + 32) as char,
        _ => return 0,
    };
    if !engine.chinese {
        return 0;
    }
    let outcome = engine.session.type_letter(ch, &engine.lexicon);
    engine.record_outcome(outcome)
}

/// Character-level input: letters, digits, punctuation and space. Handles
/// Chinese/English mode, full-width punctuation, digit-punctuation, full/half
/// shape and post-commit association selection the way the Windows TSF layer
/// does.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_handle_char(engine: *mut WubiEngine, code_point: u32) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    let Some(ch) = char::from_u32(code_point) else {
        return 0;
    };
    let outcome = engine.handle_char(ch);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_backspace(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    if !engine.session.is_composing() && !engine.association_items.is_empty() {
        // Backspace closes the association list and reaches the application.
        engine.reset_association();
        return 0;
    }
    let outcome = engine.session.backspace(&engine.lexicon);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_space(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    if !engine.association_items.is_empty() {
        engine.reset_association();
        return WUBI_OUTCOME_CONSUMED | WUBI_OUTCOME_CHANGED;
    }
    let outcome = engine.session.space();
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_enter(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    if !engine.session.is_composing() && !engine.association_items.is_empty() {
        engine.reset_association();
        return 0;
    }
    let outcome = engine.session.enter();
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_escape(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let had_association = !engine.association_items.is_empty();
    if had_association {
        engine.reset_association();
    }
    let outcome = engine.session.escape();
    let outcome = if !outcome.consumed && had_association {
        Outcome {
            consumed: true,
            commit: None,
            cancelled: true,
            changed: true,
        }
    } else {
        outcome
    };
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_digit(engine: *mut WubiEngine, digit: u32) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.digit(digit);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_select_candidate(
    engine: *mut WubiEngine,
    offset: usize,
) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.select_candidate(offset);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_move_selection(engine: *mut WubiEngine, delta: i32) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.move_selection(delta);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_page(engine: *mut WubiEngine, direction: i32) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.page(direction);
    engine.record_outcome(outcome)
}

/// Commit the current composition (selected candidate, or raw inline text)
/// and return the text. Used when the client asks to commit a composition.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_commit(engine: *mut WubiEngine) -> *mut c_char {
    let Some(engine) = engine.as_mut() else {
        return ptr::null_mut();
    };
    engine.reset_digit_tracking();
    let Some(text) = engine.session.take_selection() else {
        return ptr::null_mut();
    };
    engine.record_outcome(commit_outcome(text));
    match engine.pending_commit.take() {
        Some(text) => to_c_string(&text),
        None => ptr::null_mut(),
    }
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_composition_terminated(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    engine.reset_association();
    let outcome = engine.session.composition_terminated();
    engine.record_outcome(outcome)
}

/// A quick Shift tap: toggles Chinese/English outside a composition, turns an
/// active composition into inline English (left Shift) or commits it and
/// switches to English (right Shift).
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_shift_tap(engine: *mut WubiEngine, right: bool) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.shift_tap(right);
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_chinese(engine: *mut WubiEngine) -> bool {
    engine.as_ref().is_some_and(|engine| engine.chinese)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_set_chinese(engine: *mut WubiEngine, chinese: bool) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    if engine.chinese == chinese {
        return 0;
    }
    let outcome = engine.toggle_mode();
    engine.record_outcome(outcome)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_full_shape(engine: *mut WubiEngine) -> bool {
    engine.as_ref().is_some_and(|engine| engine.full_shape)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_toggle_shape(engine: *mut WubiEngine) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    engine.full_shape = !engine.full_shape;
    engine.full_shape
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_full_width_punct(engine: *mut WubiEngine) -> bool {
    engine.as_ref().is_some_and(|engine| engine.full_width_punct)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_toggle_punct(engine: *mut WubiEngine) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    engine.full_width_punct = !engine.full_width_punct;
    engine.full_width_punct
}

/// Pending committed text, or null. The caller owns the returned string and
/// releases it with `wubi_string_free`.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_take_commit(engine: *mut WubiEngine) -> *mut c_char {
    let Some(engine) = engine.as_mut() else {
        return ptr::null_mut();
    };
    match engine.pending_commit.take() {
        Some(text) => to_c_string(&text),
        None => ptr::null_mut(),
    }
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_composing(engine: *mut WubiEngine) -> bool {
    engine.as_ref().is_some_and(|engine| engine.session.is_composing())
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_buffer(engine: *mut WubiEngine) -> *mut c_char {
    match engine.as_ref() {
        Some(engine) => to_c_string(engine.session.buffer()),
        None => ptr::null_mut(),
    }
}

/// Text currently shown in the composition (staged selection + active code).
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_marked_text(engine: *mut WubiEngine) -> *mut c_char {
    match engine.as_ref() {
        Some(engine) => to_c_string(&engine.session.candidate_text()),
        None => ptr::null_mut(),
    }
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_candidate_count(engine: *mut WubiEngine) -> usize {
    engine
        .as_ref()
        .map_or(0, |engine| engine.session.candidates().len())
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_candidate_word(
    engine: *mut WubiEngine,
    index: usize,
) -> *mut c_char {
    let Some(engine) = engine.as_ref() else {
        return ptr::null_mut();
    };
    match engine.session.candidates().get(index) {
        Some(candidate) => to_c_string(&candidate.word),
        None => ptr::null_mut(),
    }
}

/// Optional annotation shown after the candidate word.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_candidate_hint(
    engine: *mut WubiEngine,
    index: usize,
) -> *mut c_char {
    let Some(engine) = engine.as_ref() else {
        return ptr::null_mut();
    };
    match engine.session.candidates().get(index) {
        Some(candidate) => match engine.session.hint(candidate) {
            Some(hint) => to_c_string(&hint),
            None => ptr::null_mut(),
        },
        None => ptr::null_mut(),
    }
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_selected(engine: *mut WubiEngine) -> usize {
    engine.as_ref().map_or(0, |engine| engine.session.selected())
}

/// Whether the candidate at `index` starts a new source group (Wubi -> pinyin).
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_candidate_group_start(
    engine: *mut WubiEngine,
    index: usize,
) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| engine.session.candidate_group_start(index))
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_has_multiple_pages(engine: *mut WubiEngine) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| engine.session.has_multiple_pages())
}

/// Zero-based index of the current candidate page.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_page_index(engine: *mut WubiEngine) -> usize {
    engine
        .as_ref()
        .map_or(0, |engine| engine.session.page_index())
}

/// Total number of candidate pages (0 without candidates).
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_page_count(engine: *mut WubiEngine) -> usize {
    engine
        .as_ref()
        .map_or(0, |engine| engine.session.page_count())
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_inline_ascii(engine: *mut WubiEngine) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| engine.session.is_inline_ascii())
}

/// Whether a post-commit association list is currently shown.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_has_association(engine: *mut WubiEngine) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| !engine.association_items.is_empty())
}

/// Close the association list. Returns true when one was visible.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_close_association(engine: *mut WubiEngine) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    let had = !engine.association_items.is_empty();
    engine.reset_association();
    had
}

/// Number of association items on the visible page.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_count(engine: *mut WubiEngine) -> usize {
    engine
        .as_ref()
        .map_or(0, |engine| engine.association_page_len())
}

/// Association suffix at a page-local index (null when out of range).
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_word(
    engine: *mut WubiEngine,
    index: usize,
) -> *mut c_char {
    let Some(engine) = engine.as_ref() else {
        return ptr::null_mut();
    };
    if index >= engine.association_page_len() {
        return ptr::null_mut();
    }
    let start = engine.association_page * engine.association_size();
    match engine.association_items.get(start + index) {
        Some(word) => to_c_string(word),
        None => ptr::null_mut(),
    }
}

/// Page-local index of the selected association item.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_selected(engine: *mut WubiEngine) -> usize {
    engine.as_ref().map_or(0, |engine| {
        let len = engine.association_page_len();
        if len == 0 {
            return 0;
        }
        let start = engine.association_page * engine.association_size();
        engine
            .association_selected
            .saturating_sub(start)
            .min(len - 1)
    })
}

/// Move the association selection; returns true when it changed.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_move(
    engine: *mut WubiEngine,
    delta: i32,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    engine.association_move(delta)
}

/// Page the association list; returns true when it changed.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_page(
    engine: *mut WubiEngine,
    direction: i32,
) -> bool {
    let Some(engine) = engine.as_mut() else {
        return false;
    };
    engine.association_page_move(direction)
}

/// Select an association item at a page-local offset. Returns the outcome
/// bitfield; committed text is taken with `wubi_engine_take_commit`.
///
/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_association_select(
    engine: *mut WubiEngine,
    offset: usize,
) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    match engine.association_select(offset) {
        Some(outcome) => engine.record_outcome(outcome),
        None => 0,
    }
}

/// Release a string returned by this library.
///
/// # Safety
/// `text` must be null or a pointer returned by this library and not freed.
#[no_mangle]
pub unsafe extern "C" fn wubi_string_free(text: *mut c_char) {
    if !text.is_null() {
        drop(CString::from_raw(text));
    }
}
