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
#[derive(Clone, Debug)]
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

struct EnglishRuntime {
    builtin: EnglishLexicon,
    personal: EnglishLexicon,
    raw: bool,
    candidates: bool,
    protect: bool,
    learn: bool,
    space: bool,
    customary_case: bool,
    mode: u32,
}

/// Mutable input session for one text service / context.
pub struct Session {
    settings: Settings,
    buffer: String,
    candidates: Vec<Candidate>,
    /// Syllable initials aligned with `candidates`; empty for Wubi/unknown readings.
    candidate_initials: Vec<String>,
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
    candidate_english: Vec<bool>,
    english_learning: Option<String>,
}

impl Session {
    pub fn new(settings: Settings) -> Self {
        Session {
            settings,
            buffer: String::new(),
            candidates: Vec::new(),
            candidate_initials: Vec::new(),
            staged: Vec::new(),
            selected: 0,
            composing: false,
            inline_ascii: false,
            inline_from: String::new(),
            mix: None,
            learning: Learning::new(),
            english: None,
            candidate_english: Vec::new(),
            english_learning: None,
        }
    }

    /// Opt into English arbitration using a snapshot of the current settings and
    /// personal vocabulary. Invalid personal snapshots are safely ignored.
    pub fn configure_english(&mut self, config: &config::Config, personal: &[String]) {
        self.english = config.english_enabled.then(|| EnglishRuntime {
            builtin: EnglishLexicon::builtin(),
            personal: EnglishLexicon::from_words(personal).unwrap_or_default(),
            raw: config.english_raw,
            candidates: config.english_candidates,
            protect: config.english_protect,
            learn: config.english_learn,
            space: config.english_space,
            customary_case: config.english_case,
            mode: config.english_mode.min(2),
        });
        self.english_learning = None;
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
        self.active_mix().is_some_and(|mix| {
            mix.pinyin.has_prefix(letters) || !self.learning.phrases(letters).is_empty()
        })
    }

    /// True when a `z` typed with no composition starts pinyin.
    pub fn z_starts_pinyin(&self) -> bool {
        self.pinyin_prefix("z")
    }

    /// Whether a complete four-letter Wubi code commits by itself. Each input
    /// mode has its own option, as in Microsoft Wubi (`Wubi Auto-finalize
    /// Enable` and `WubiAutoFinalizeForMixEnable`).
    fn auto_finalize_now(&self) -> bool {
        if !self.staged.is_empty() || self.settings.four_code_policy == FourCodePolicy::Never {
            false
        } else if self.active_mix().is_some() {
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

    /// Visible page, numbered locally from 1 for both TSF and CLI consumers.
    pub fn candidates(&self) -> &[Candidate] {
        let start = self.page_start();
        &self.candidates[start..(start + self.page_size()).min(self.candidates.len())]
    }

    /// Candidates starting at the current keyboard page, for expanded views.
    /// The view limit never changes keyboard page size or candidate ordering.
    pub fn display_candidates(&self, limit: usize) -> &[Candidate] {
        let start = self.page_start();
        &self.candidates[start..start.saturating_add(limit).min(self.candidates.len())]
    }

    /// Separate Wubi from pinyin without adding selectable entries.
    pub fn candidate_group_start(&self, offset: usize) -> bool {
        if !self.settings.group_candidates || offset == 0 { return false; }
        let Some(i) = self.page_start().checked_add(offset) else { return false; };
        self.candidates.get(i).is_some_and(|c| c.pinyin != self.candidates[i - 1].pinyin)
    }

    /// Whether the active candidate list spans more than one page.
    pub fn has_multiple_pages(&self) -> bool {
        self.composing && self.candidates.len() > self.page_size()
    }

    /// Page-local index of the selected candidate.
    pub fn selected(&self) -> usize {
        self.selected % self.page_size()
    }

    /// Recompute candidates for the current buffer.
    pub fn refresh(&mut self, lex: &Lexicon) {
        if self.buffer.is_empty() || self.inline_ascii {
            self.candidates.clear();
            self.candidate_initials.clear();
            self.candidate_english.clear();
            self.selected = 0;
            return;
        }
        // With wildcard_z enabled `lookup` treats a non-leading 'z' as a
        // wildcard (see `wubi_lex::normalize_code`); without it `type_letter`
        // only appends 'z' for pinyin. Pinyin longer than a code finds no
        // Wubi words.
        let wubi = lex.lookup_with_dedup(&self.buffer, self.settings.dedup_candidates);
        let list = match self.active_mix() {
            Some(mix) => self.mixed(wubi, mix),
            None => wubi.into_iter().map(|c| {
                let source = if c.exact { CandidateSource::WubiExact } else { CandidateSource::WubiPrefix };
                (c, String::new(), source)
            }).collect(),
        };
        let len = list.len();
        self.candidates.clear();
        self.candidates.reserve(len);
        self.candidate_initials.clear();
        self.candidate_initials.reserve(len);
        self.candidate_english.clear();
        self.candidate_english.resize(len, false);
        for (candidate, initials, _) in list {
            self.candidates.push(candidate);
            self.candidate_initials.push(initials);
        }
        self.add_english_candidates();
        // A new query starts on page one; no candidate is lost to a UI limit.
        self.selected = 0;
    }

    fn add_english_candidates(&mut self) {
        let Some(e) = self.english.as_ref().filter(|e| e.candidates) else { return; };
        if !self.staged.is_empty() { return; }
        // A prefix is not a completed word: never turn `hel` into `hello` on Space.
        let personal = e.personal.exact(&self.buffer);
        let hit = personal.or_else(|| e.builtin.exact(&self.buffer));
        if hit.is_none() && (!e.raw || (!self.candidates.is_empty() && !e.learn)) { return; }
        let word = hit.filter(|_| e.customary_case).map_or(self.buffer.as_str(), |m| m.spelling);
        if self.candidates.iter().any(|c| c.word == word) { return; }
        let at = if hit.is_some() && e.mode == 2 {
            0
        } else if hit.is_some() && (e.mode == 1 || personal.is_some()) && self.buffer.len() > 2 {
            self.candidates.iter().rposition(|c| !c.pinyin && c.exact).map_or(0, |i| i + 1)
        } else {
            self.candidates.len()
        };
        self.candidates.insert(at, Candidate {
            code: String::new(), word: word.to_owned(), weight: 0, exact: true, pinyin: false,
        });
        self.candidate_initials.insert(at, String::new());
        self.candidate_english.insert(at, true);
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

    /// Rank the full pool before paging. Source and actual reading travel together.
    /// Stable sorts preserve Wubi code-table order under every ranking policy.
    fn mixed(&self, wubi: Vec<Candidate>, mix: &Mix) -> Vec<(Candidate, String, CandidateSource)> {
        let (wubi_exact, wubi_prefix): (Vec<_>, Vec<_>) = wubi.into_iter().partition(|c| c.exact);
        // Rank and deduplicate before paging, including words beyond the
        // former fixed pool. Carry the actual reading, not a reverse guess.
        let mut pinyin_exact = Vec::new();
        let mut pinyin_prefix = Vec::new();
        mix.pinyin.visit_matches(&self.buffer, usize::MAX, |m| {
            let candidate = Candidate {
                code: String::new(),
                word: m.word.to_owned(),
                weight: m.rank,
                exact: m.exact,
                pinyin: true,
            };
            let initials = m.initials.to_owned();
            if m.exact {
                let source = if self.learning.count(m.word) > 0 {
                    CandidateSource::LearnedPinyin
                } else if m.preferred_reading {
                    CandidateSource::FullPinyin
                } else if !m.initials.is_empty() && m.initials == self.buffer {
                    CandidateSource::Initials
                } else {
                    CandidateSource::MixedPinyin
                };
                pinyin_exact.push((candidate, initials, source));
            } else {
                pinyin_prefix.push((candidate, initials, CandidateSource::PinyinPrefix));
            }
        });
        let (user_exact, user_prefix): (Vec<_>, Vec<_>) = self
            .learning
            .phrases(&self.buffer)
            .into_iter()
            .map(|(initials, word, _)| {
                (
                    Candidate {
                        code: String::new(),
                        word: word.to_string(),
                        weight: 0,
                        exact: initials == self.buffer,
                        pinyin: true,
                    },
                    initials.to_string(),
                )
            })
            .partition(|(c, _)| c.exact);
        let mut list = Vec::with_capacity(
            wubi_exact.len() + wubi_prefix.len() + pinyin_exact.len() + pinyin_prefix.len()
                + user_exact.len() + user_prefix.len(),
        );
        list.extend(wubi_exact.into_iter().map(|c| (c, String::new(), CandidateSource::WubiExact)));
        list.extend(wubi_prefix.into_iter().map(|c| (c, String::new(), CandidateSource::WubiPrefix)));
        list.extend(user_exact.into_iter().map(|(c, i)| (c, i, CandidateSource::LearnedPinyin)));
        list.extend(pinyin_exact);
        list.extend(user_prefix.into_iter().map(|(c, i)| (c, i, CandidateSource::PinyinPrefix)));
        list.extend(pinyin_prefix);
        // One stable sort below preserves the lexicon order for ties.
        list.sort_by_cached_key(|(c, _, source)| {
            let rank = *source as u8;
            let count = if c.pinyin { self.learning.count(&c.word) } else { 0 };
            match self.settings.candidate_order {
                CandidateOrder::WubiFirst => (0, rank, Reverse(count)),
                CandidateOrder::PinyinFirst => (0, if c.pinyin { rank - 2 } else { rank + 5 }, Reverse(count)),
                CandidateOrder::Frequency => (u32::MAX - count, rank, Reverse(0)),
            }
        });
        if self.settings.dedup_candidates {
            let keep: Vec<bool> = {
                let mut seen: HashSet<&str> = HashSet::with_capacity(list.len());
                list.iter().map(|(c, _, _)| seen.insert(c.word.as_str())).collect()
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
            && list.iter().take(size).any(|(_, _, s)| *s == CandidateSource::WubiPrefix)
            && list.iter().take(size).all(|(c, _, _)| !c.pinyin)
        {
            if let Some(index) = list.iter().position(|(c, _, _)| c.pinyin) {
                if index >= size {
                    let candidate = list.remove(index);
                    list.insert(size - 1, candidate);
                }
            }
        }
        // Only surviving pinyin rows need their reverse Wubi code. Computing
        // it after ranking/dedup avoids lookups for words that were dropped.
        if self.settings.candidate_encoding {
            for (candidate, _, _) in &mut list {
                if candidate.pinyin {
                    candidate.code = mix.codes.code(&candidate.word).unwrap_or_default();
                }
            }
        }
        list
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
        let next = format!("{}{lower}", self.buffer);
        let pinyin_next = self.pinyin_prefix(&next);
        let english_continuation = self.staged.is_empty() && self.english.as_ref().is_some_and(|e| {
            let known = e.candidates && (e.builtin.has_prefix(&next) || e.personal.has_prefix(&next));
            let wubi = self.buffer.len() == MAX_CODE_LEN && self.candidates.iter()
                .zip(&self.candidate_english).any(|(c, en)| !c.pinyin && !en);
            if wubi { e.mode != 0 && e.protect && known } else { e.raw || known }
        });
        if lower == 'z' && !self.settings.wildcard_z && !pinyin_next && !english_continuation {
            return if self.buffer.is_empty() {
                Outcome::ignored()
            } else {
                Outcome::consumed_only()
            };
        }
        // 'z' cannot start a code; unless it starts pinyin, leave the key
        // unconsumed so the application receives the literal character.
        if self.buffer.is_empty() && lower == 'z' && !pinyin_next && !english_continuation {
            return Outcome::ignored();
        }
        // Only Wubi can finalize on overflow. Keep a mistyped pinyin tail
        // editable instead of selecting the previous match on the user's behalf.
        let pinyin_top = self.candidates.first().is_some_and(|c| c.pinyin);
        if self.buffer.len() >= MAX_CODE_LEN && (pinyin_next || pinyin_top || english_continuation) {
            let limit = if english_continuation { wubi_lex::english::MAX_ENGLISH_WORD_LEN } else { MAX_PINYIN_LEN };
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
            if self.candidates.is_empty() {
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
                if self.candidates[self.selected].pinyin {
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
                if let Some(top) = self.candidates.get(self.selected).cloned() {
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
        let protected = self.english.as_ref().is_some_and(|e| e.mode != 0 && e.protect && e.candidates
            && (e.builtin.has_prefix(&self.buffer) || e.personal.has_prefix(&self.buffer)));
        if self.buffer.len() == MAX_CODE_LEN && self.auto_finalize_now() && !protected {
            // Query independently of ranking/display dedup: pinyin-first may
            // hide an identical Wubi word, and later pages still count.
            let exact = lex.lookup_exact(&self.buffer);
            if let Some(top) = exact.first().filter(|_| {
                self.settings.four_code_policy == FourCodePolicy::Always || exact.len() == 1
            }) {
                self.reset();
                return Outcome {
                    consumed: true,
                    commit: Some(top.word.clone()),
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
        if self.candidates.is_empty() {
            if self.staged.is_empty() && self.english.as_ref().is_some_and(|e| e.raw) {
                let mut raw = self.buffer.clone();
                if self.english.as_ref().is_some_and(|e| e.space) { raw.push(' '); }
                return self.commit_word(raw);
            }
            return if self.staged.is_empty() { Outcome::ignored() } else { Outcome::consumed_only() };
        }
        let word = self.candidates[self.selected].word.clone();
        let append_space = self.candidate_english.get(self.selected).copied().unwrap_or(false)
            && self.candidates[self.selected].exact
            && self.english.as_ref().is_some_and(|e| e.space);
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
        match self.candidates.get(index) {
            Some(c) => {
                if self.candidate_english.get(index).copied().unwrap_or(false) {
                    let word = c.word.clone();
                    let learn = self.english.as_ref().is_some_and(|e| e.learn);
                    let text = if self.english.as_ref().is_some_and(|e| e.space) { format!("{word} ") } else { word.clone() };
                    let out = self.commit_word(text);
                    if learn { self.english_learning = Some(word); }
                    return out;
                }
                if c.pinyin || !self.staged.is_empty() {
                    self.stage(index)
                } else {
                    let word = c.word.clone();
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
        let len = self.candidates.len() as i64;
        let next = (self.selected as i64 + delta as i64).rem_euclid(len);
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
        if !self.composing || self.candidates.is_empty() {
            return Outcome::ignored();
        }
        let size = self.page_size();
        let pages = self.candidates.len().div_ceil(size);
        let page =
            ((self.selected / size) as i64 + direction as i64).rem_euclid(pages as i64) as usize;
        let start = page * size;
        let row = self.selected % size;
        let next = start + row.min(self.candidates.len() - start - 1);
        let changed = next != self.selected;
        self.selected = next;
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
        let word = match self.candidates.get(self.selected) {
            Some(c) => c.word.clone(),
            None => self.buffer.clone(),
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

    /// Turns the composition into literal English text: the typed code
    /// letters, followed by `ch` when given. Space or Enter then commits it
    /// (librime `inline_uppercase` and the Shift_L `inline_ascii` switch).
    pub fn enter_inline_ascii(&mut self, ch: Option<char>) -> Outcome {
        self.inline_from = self.buffer.clone();
        self.inline_ascii = true;
        self.composing = true;
        self.candidates.clear();
        self.candidate_initials.clear();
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
        if self.candidates.iter().any(|c| c.pinyin && c.word == word) {
            self.learning.record(word);
        }
    }

    /// Select without committing or learning. Wubi selections only enter this
    /// path when a pinyin phrase is already being assembled.
    fn stage(&mut self, index: usize) -> Outcome {
        let candidate = &self.candidates[index];
        self.staged.push(Staged {
            word: candidate.word.clone(),
            input: std::mem::take(&mut self.buffer),
            initials: self.candidate_initials[index].clone(),
            pinyin: candidate.pinyin,
        });
        self.candidates.clear();
        self.candidate_initials.clear();
        self.selected = 0;
        Outcome {
            consumed: true,
            changed: true,
            ..Outcome::default()
        }
    }

    fn commit_word(&mut self, word: String) -> Outcome {
        let final_initials = self
            .candidates
            .iter()
            .position(|c| c.pinyin && c.word == word)
            .map(|i| self.candidate_initials[i].clone());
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

    fn reset(&mut self) {
        self.english_learning = None;
        self.buffer.clear();
        self.candidates.clear();
        self.candidate_initials.clear();
        self.candidate_english.clear();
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
            assert_eq!(s.candidates.len(), 7);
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
}
