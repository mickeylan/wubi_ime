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

use wubi_lex::{Candidate, Lexicon};

/// Maximum Wubi code length.
pub const MAX_CODE_LEN: usize = 4;

/// What Enter does while a composition is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterAction {
    /// Commit the currently selected (or first) candidate.
    CommitTopCandidate,
    /// Commit the raw typed letters as ASCII text.
    CommitRaw,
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
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            max_candidates: 5,
            auto_finalize: true,
            auto_finalize_at_5th_key: false,
            enter_action: EnterAction::CommitTopCandidate,
            wildcard_z: true,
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
}

impl Session {
    pub fn new(settings: Settings) -> Self {
        Session {
            settings,
            buffer: String::new(),
            candidates: Vec::new(),
            selected: 0,
            composing: false,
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
        if self.buffer.is_empty() {
            self.candidates.clear();
            self.selected = 0;
            return;
        }
        // With wildcard_z enabled `lookup` treats a non-leading 'z' as a
        // wildcard (see `wubi_lex::normalize_code`); without it `type_letter`
        // refuses to append 'z', so the buffer never contains one.
        let mut list = lex.lookup(&self.buffer);
        let limit = self.settings.max_candidates.max(1);
        list.truncate(limit);
        self.candidates = list;
        if self.selected >= self.candidates.len() {
            self.selected = 0;
        }
    }

    /// Feed a letter key. Non-letter keys return `consumed = false`.
    pub fn type_letter(&mut self, ch: char, lex: &Lexicon) -> Outcome {
        if !ch.is_ascii_alphabetic() {
            return Outcome::ignored();
        }
        let lower = ch.to_ascii_lowercase();
        if lower == 'z' && !self.settings.wildcard_z {
            return if self.buffer.is_empty() {
                Outcome::ignored()
            } else {
                Outcome::consumed_only()
            };
        }
        // 'z' cannot start a code; leave the key unconsumed so the
        // application receives the literal character.
        if self.buffer.is_empty() && lower == 'z' {
            return Outcome::ignored();
        }
        if self.buffer.len() >= MAX_CODE_LEN {
            // Buffer full: optional 5th-key auto-finalize, then start over
            // with the new letter as the first code letter.
            if self.settings.auto_finalize || self.settings.auto_finalize_at_5th_key {
                if let Some(top) = self.candidates.first().cloned() {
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
        if self.buffer.len() == MAX_CODE_LEN && self.settings.auto_finalize {
            if let Some(top) = self.candidates.iter().find(|c| c.exact).cloned() {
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
        if !self.composing || self.candidates.is_empty() {
            return Outcome::ignored();
        }
        let word = self.candidates[self.selected].word.clone();
        self.commit_word(word)
    }

    /// Feed a digit `1..=9` selecting the n-th candidate.
    pub fn digit(&mut self, digit: u32) -> Outcome {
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
        let word = match self.settings.enter_action {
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

    fn commit_word(&mut self, word: String) -> Outcome {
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
