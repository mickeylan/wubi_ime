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

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::ptr;
use std::sync::Arc;
use wubi_ime_core::config::Config;
use wubi_ime_core::punct::{full_shape, has_full_width, Punctuator};
use wubi_ime_core::{Mix, Outcome, Session};
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

pub const WUBI_OUTCOME_CONSUMED: u32 = 1;
pub const WUBI_OUTCOME_CANCELLED: u32 = 2;
pub const WUBI_OUTCOME_CHANGED: u32 = 4;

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
}

/// A loaded code table shared between engines/controllers.
pub struct WubiLexicon {
    lexicon: Arc<Lexicon>,
}

/// Pinyin word list plus the Wubi reverse index used for mixed input.
pub struct WubiMix {
    mix: Arc<Mix>,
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

fn flags(outcome: Outcome, pending: &mut Option<String>) -> u32 {
    if let Some(commit) = outcome.commit {
        if !commit.is_empty() {
            *pending = Some(commit);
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

impl WubiEngine {
    fn build(lexicon: Arc<Lexicon>, config_values: HashMap<String, u32>) -> Self {
        let config = Config::from_values(|k| config_values.get(k).copied());
        let session = Session::new(config.settings());
        let chinese = !config.default_english;
        WubiEngine {
            session,
            lexicon,
            config,
            config_values,
            pending_commit: None,
            mix: None,
            chinese,
            full_width_punct: true,
            full_shape: false,
            punctuator: Punctuator::new(),
            last_char_was_digit: false,
        }
    }

    fn rebuild_config(&mut self) {
        let values = &self.config_values;
        self.config = Config::from_values(|k| values.get(k).copied());
        self.session.set_settings(self.config.settings());
        self.apply_mix();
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

    fn toggle_mode(&mut self) -> Outcome {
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
        Ok(lexicon) => Box::into_raw(Box::new(WubiLexicon {
            lexicon: Arc::new(lexicon),
        })),
        Err(err) => {
            write_error(error, error_len, &format!("{path}: {err}"));
            ptr::null_mut()
        }
    }
}

/// # Safety
/// `lexicon` must come from `wubi_lexicon_load` and not have been freed.
#[no_mangle]
pub unsafe extern "C" fn wubi_lexicon_free(lexicon: *mut WubiLexicon) {
    if !lexicon.is_null() {
        drop(Box::from_raw(lexicon));
    }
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
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(err) => {
            write_error(error, error_len, &format!("{path}: {err}"));
            return ptr::null_mut();
        }
    };
    let pinyin = if raw.starts_with(b"IMED") {
        match PinyinLexicon::from_bytes(&raw) {
            Ok(pinyin) => pinyin,
            Err(err) => {
                write_error(error, error_len, &format!("{path}: {err}"));
                return ptr::null_mut();
            }
        }
    } else {
        match String::from_utf8(raw) {
            Ok(text) => parse_pinyin_text(&text),
            Err(_) => {
                write_error(error, error_len, &format!("{path}: not UTF-8 text"));
                return ptr::null_mut();
            }
        }
    };
    let codes = ReverseIndex::new(&lexicon.lexicon);
    Box::into_raw(Box::new(WubiMix {
        mix: Arc::new(Mix { pinyin, codes }),
    }))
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
    Box::into_raw(Box::new(WubiEngine::build(
        Arc::clone(&lexicon.lexicon),
        HashMap::new(),
    )))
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
    flags(outcome, &mut engine.pending_commit)
}

/// Character-level input: letters, digits, punctuation and space. Handles
/// Chinese/English mode, full-width punctuation, digit-punctuation and
/// full/half shape the way the Windows TSF layer does.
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
    flags(outcome, &mut engine.pending_commit)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_backspace(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.backspace(&engine.lexicon);
    flags(outcome, &mut engine.pending_commit)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_space(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.space();
    flags(outcome, &mut engine.pending_commit)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_enter(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.enter();
    flags(outcome, &mut engine.pending_commit)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_escape(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.escape();
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_composition_terminated(engine: *mut WubiEngine) -> u32 {
    let Some(engine) = engine.as_mut() else {
        return 0;
    };
    engine.reset_digit_tracking();
    let outcome = engine.session.composition_terminated();
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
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
    flags(outcome, &mut engine.pending_commit)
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

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_has_multiple_pages(engine: *mut WubiEngine) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| engine.session.has_multiple_pages())
}

/// # Safety
/// `engine` must be a live pointer from `wubi_engine_new`.
#[no_mangle]
pub unsafe extern "C" fn wubi_engine_is_inline_ascii(engine: *mut WubiEngine) -> bool {
    engine
        .as_ref()
        .is_some_and(|engine| engine.session.is_inline_ascii())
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
