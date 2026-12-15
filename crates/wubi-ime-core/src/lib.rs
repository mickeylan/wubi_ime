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

use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Arc;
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

/// Replica settings. Defaults are the replica's choices; they are not claimed
/// to match Microsoft's shipped defaults.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Maximum number of candidates shown and selectable.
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
        }
    }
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

/// Mutable input session for one text service / context.
pub struct Session {
    settings: Settings,
    buffer: String,
    candidates: Vec<Candidate>,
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
}

impl Session {
    pub fn new(settings: Settings) -> Self {
        Session {
            settings,
            buffer: String::new(),
            candidates: Vec::new(),
            selected: 0,
            composing: false,
            inline_ascii: false,
            inline_from: String::new(),
            mix: None,
            learning: Learning::new(),
        }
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
        self.mix = mix;
    }

    /// True when mixed-input data is attached.
    pub fn has_mix(&self) -> bool {
        self.mix.is_some()
    }

    /// Mixed-input data when mixed input is enabled.
    fn active_mix(&self) -> Option<&Mix> {
        self.mix.as_deref().filter(|_| self.settings.pinyin_mix)
    }

    /// True when `letters` start some pinyin word and mixed input is on.
    fn pinyin_prefix(&self, letters: &str) -> bool {
        self.active_mix()
            .is_some_and(|mix| mix.pinyin.has_prefix(letters))
    }

    /// True when a `z` typed with no composition starts pinyin.
    pub fn z_starts_pinyin(&self) -> bool {
        self.pinyin_prefix("z")
    }

    /// Whether a complete four-letter Wubi code commits by itself. Each input
    /// mode has its own option, as in Microsoft Wubi (`Wubi Auto-finalize
    /// Enable` and `WubiAutoFinalizeForMixEnable`).
    fn auto_finalize_now(&self) -> bool {
        if self.active_mix().is_some() {
            self.settings.auto_finalize_for_mix
        } else {
            self.settings.auto_finalize
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Replace settings. If a composition is active the caller should call
    /// [`Session::refresh`] with the lexicon to apply candidate-count changes.
    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
        if self.candidates.len() > self.settings.max_candidates {
            self.candidates.truncate(self.settings.max_candidates);
            if self.selected >= self.candidates.len() {
                self.selected = self.candidates.len().saturating_sub(1);
            }
        }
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

    /// Current candidate list.
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// Index of the selected candidate.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Recompute candidates for the current buffer.
    pub fn refresh(&mut self, lex: &Lexicon) {
        if self.buffer.is_empty() || self.inline_ascii {
            self.candidates.clear();
            self.selected = 0;
            return;
        }
        // With wildcard_z enabled `lookup` treats a non-leading 'z' as a
        // wildcard (see `wubi_lex::normalize_code`); without it `type_letter`
        // only appends 'z' for pinyin. Pinyin longer than a code finds no
        // Wubi words.
        let limit = self.settings.max_candidates.max(1);
        let wubi = lex.lookup(&self.buffer);
        let mut list = match self.active_mix() {
            Some(mix) => self.mixed(wubi, mix, limit),
            None => wubi,
        };
        list.truncate(limit);
        self.candidates = list;
        if self.selected >= self.candidates.len() {
            self.selected = 0;
        }
    }

    /// Code shown after a candidate (编码互查): the pinyin of a Wubi word, the
    /// Wubi code of a pinyin word. `None` when the option is off, the pinyin
    /// data is not loaded, or the word has no such code.
    pub fn hint(&self, candidate: &Candidate) -> Option<String> {
        if candidate.pinyin {
            let show = self.settings.candidate_encoding && !candidate.code.is_empty();
            return show.then(|| candidate.code.clone());
        }
        if !self.settings.pinyin_hint {
            return None;
        }
        let mix = self.mix.as_deref()?;
        mix.pinyin.pinyin_of(&candidate.word).map(str::to_string)
    }

    /// Wubi and pinyin candidates in the order: exact Wubi codes, whole
    /// pinyin, longer Wubi codes, longer pinyin. A word is listed once.
    /// Pinyin words carry their Wubi code in `code` for display. Within each
    /// pinyin tier, words committed more often come first (Wubi order never
    /// changes).
    fn mixed(&self, wubi: Vec<Candidate>, mix: &Mix, limit: usize) -> Vec<Candidate> {
        let (wubi_exact, wubi_prefix): (Vec<_>, Vec<_>) = wubi.into_iter().partition(|c| c.exact);
        // A larger pool lets a learned word rise from just below the page.
        let pool = limit.saturating_mul(4);
        let pinyin: Vec<Candidate> = mix
            .pinyin
            .lookup(&self.buffer, pool)
            .into_iter()
            .map(|p| Candidate {
                code: if self.settings.candidate_encoding {
                    mix.codes.code(&p.word).unwrap_or_default()
                } else {
                    String::new()
                },
                word: p.word,
                weight: p.rank,
                exact: p.exact,
                pinyin: true,
            })
            .collect();
        let (mut pinyin_exact, mut pinyin_prefix): (Vec<_>, Vec<_>) =
            pinyin.into_iter().partition(|c| c.exact);
        // Stable: ties keep the lexicon's frequency order.
        pinyin_exact.sort_by_key(|c| Reverse(self.learning.count(&c.word)));
        pinyin_prefix.sort_by_key(|c| Reverse(self.learning.count(&c.word)));
        let mut seen = HashSet::new();
        wubi_exact
            .into_iter()
            .chain(pinyin_exact)
            .chain(wubi_prefix)
            .chain(pinyin_prefix)
            .filter(|c| seen.insert(c.word.clone()))
            .collect()
    }

    /// Feed a letter key. Non-letter keys return `consumed = false`.
    pub fn type_letter(&mut self, ch: char, lex: &Lexicon) -> Outcome {
        if !ch.is_ascii_alphabetic() {
            return Outcome::ignored();
        }
        if self.inline_ascii {
            return self.push_ascii(ch);
        }
        let lower = ch.to_ascii_lowercase();
        let pinyin_next = self.pinyin_prefix(&format!("{}{lower}", self.buffer));
        if lower == 'z' && !self.settings.wildcard_z && !pinyin_next {
            return if self.buffer.is_empty() {
                Outcome::ignored()
            } else {
                Outcome::consumed_only()
            };
        }
        // 'z' cannot start a code; unless it starts pinyin, leave the key
        // unconsumed so the application receives the literal character.
        if self.buffer.is_empty() && lower == 'z' && !pinyin_next {
            return Outcome::ignored();
        }
        // Pinyin may run past the Wubi code length.
        if self.buffer.len() >= MAX_CODE_LEN && pinyin_next && self.buffer.len() < MAX_PINYIN_LEN {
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
            if self.candidates.is_empty() {
                self.reset();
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
            if self.settings.auto_finalize || self.settings.auto_finalize_at_5th_key {
                if let Some(top) = self.candidates.first().cloned() {
                    self.learn(&top.word);
                    self.reset();
                    self.buffer.push(lower);
                    self.composing = true;
                    self.refresh(lex);
                    return Outcome {
                        consumed: true,
                        commit: Some(top.word),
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
        if self.buffer.len() == MAX_CODE_LEN && self.auto_finalize_now() {
            if let Some(top) = self.candidates.iter().find(|c| c.exact && !c.pinyin).cloned() {
                self.reset();
                return Outcome {
                    consumed: true,
                    commit: Some(top.word),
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
        if !self.composing || self.buffer.is_empty() {
            return Outcome::ignored();
        }
        self.buffer.pop();
        if self.buffer.is_empty() {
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

    /// Feed Space: commits the selected candidate while composing.
    pub fn space(&mut self) -> Outcome {
        if self.inline_ascii {
            let text = format!("{} ", self.buffer);
            return self.commit_word(text);
        }
        if !self.composing || self.candidates.is_empty() {
            return Outcome::ignored();
        }
        let word = self.candidates[self.selected].word.clone();
        self.commit_word(word)
    }

    /// Feed a digit `1..=9` selecting the n-th candidate.
    pub fn digit(&mut self, digit: u32) -> Outcome {
        if self.inline_ascii {
            return match char::from_digit(digit, 10) {
                Some(ch) => self.push_ascii(ch),
                None => Outcome::ignored(),
            };
        }
        if !self.composing || digit == 0 {
            return Outcome::ignored();
        }
        let index = (digit - 1) as usize;
        match self.candidates.get(index) {
            Some(c) => {
                let word = c.word.clone();
                self.commit_word(word)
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
            EnterAction::CommitTopCandidate => match self.candidates.get(self.selected) {
                Some(c) => c.word.clone(),
                None => self.buffer.clone(),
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
        if !self.composing || self.candidates.is_empty() {
            return Outcome::ignored();
        }
        let len = self.candidates.len() as i32;
        let next = ((self.selected as i32 + delta) % len + len) % len;
        let changed = next as usize != self.selected;
        self.selected = next as usize;
        Outcome {
            consumed: true,
            commit: None,
            cancelled: false,
            changed,
        }
    }

    /// Page through candidates by `direction` (+1 next page, -1 previous page).
    pub fn page(&mut self, direction: i32) -> Outcome {
        let step = self.settings.max_candidates.max(1) as i32;
        self.move_selection(direction * step)
    }

    /// End the composition, returning the selected candidate, or the typed
    /// code when nothing matches. Used before punctuation and Shift+letter.
    pub fn take_selection(&mut self) -> Option<String> {
        if !self.composing {
            return None;
        }
        let word = match self.candidates.get(self.selected) {
            Some(c) => c.word.clone(),
            None => self.buffer.clone(),
        };
        self.learn(&word);
        self.reset();
        Some(word)
    }

    /// End the composition, returning the typed code letters. Used when
    /// switching to English mode mid-code.
    pub fn take_raw(&mut self) -> Option<String> {
        if !self.composing {
            return None;
        }
        let code = std::mem::take(&mut self.buffer);
        self.reset();
        Some(code)
    }

    /// Turns the composition into literal English text: the typed code
    /// letters, followed by `ch` when given. Space or Enter then commits it
    /// (librime `inline_uppercase` and the Shift_L `inline_ascii` switch).
    pub fn enter_inline_ascii(&mut self, ch: Option<char>) -> Outcome {
        self.inline_from = self.buffer.clone();
        self.inline_ascii = true;
        self.composing = true;
        self.candidates.clear();
        self.selected = 0;
        if let Some(ch) = ch {
            self.buffer.push(ch);
        }
        if self.buffer.is_empty() {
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
        if self.candidates.iter().any(|c| c.pinyin && c.word == word) {
            self.learning.record(word);
        }
    }

    fn commit_word(&mut self, word: String) -> Outcome {
        self.learn(&word);
        self.reset();
        Outcome {
            consumed: true,
            commit: Some(word),
            cancelled: false,
            changed: true,
        }
    }

    fn reset(&mut self) {
        self.buffer.clear();
        self.candidates.clear();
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
        // Wubi words stay first and keep their order; the longer pinyin
        // 某词 (aawtxx) does not push them off the page.
        let plain = lex.lookup("a");
        let wubi: Vec<&str> = plain.iter().take(5).map(|c| c.word.as_str()).collect();
        assert_eq!(words(&s), wubi);
        assert!(s.candidates().iter().all(|c| !c.pinyin));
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
        let lex = test_lexicon();
        // Default (Microsoft WubiAutoFinalizeForMixEnable = 1): aawt commits.
        let mut s = mixed_session(Settings::default(), &lex);
        let commits: Vec<_> = "aawt".chars().filter_map(|ch| s.type_letter(ch, &lex).commit).collect();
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
        let commits: Vec<_> = "aawt".chars().filter_map(|ch| s.type_letter(ch, &lex).commit).collect();
        assert_eq!(commits, ["工作"]);
        let mut s = Session::new(Settings {
            auto_finalize_for_mix: false,
            ..Settings::default()
        });
        let commits: Vec<_> = "aawt".chars().filter_map(|ch| s.type_letter(ch, &lex).commit).collect();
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
        assert_eq!(s.digit(2).commit.as_deref(), Some("尼"));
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
        assert_eq!(words(&s), before.iter().map(String::as_str).collect::<Vec<_>>());
    }

    #[test]
    fn hints_show_pinyin_for_wubi_and_codes_for_pinyin() {
        let lex = test_lexicon();
        let mut s = mixed_session(Settings::default(), &lex);
        for ch in "aaw".chars() {
            s.type_letter(ch, &lex);
        }
        let hints: Vec<_> = s.candidates().iter().map(|c| (c.word.as_str(), s.hint(c))).collect();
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
    fn four_letters_auto_finalize_commits_top_exact() {
        let lex = test_lexicon();
        let mut s = Session::new(Settings::default());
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
}
