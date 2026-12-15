//! User options as saved by the settings app: registry DWORDs under
//! `HKCU\Software\WubiIME\Settings`. Value names follow Microsoft Wubi where
//! an option matches one of its own, and defaults are Microsoft's where they
//! are known; the rest are the replica's.

use crate::{CandidateOrder, EnterAction, FourCodePolicy, Settings};

const ORDER: &str = "CandidateOrder";
const ALWAYS: &str = "AlwaysCommitFourCode";
const FIFTH: &str = "FinalizeAtFifthKey";
const GROUP: &str = "GroupCandidates";
const DEDUP: &str = "DedupCandidates";
const ASSOCIATION: &str = "AssociationEnable";
const ASSOCIATION_CHAIN: &str = "AssociationChainEnable";
const ASSOCIATION_LEARN: &str = "AssociationLearnEnable";
const ASSOCIATION_SINGLE: &str = "AssociationSingleEnable";
const ASSOCIATION_SIZE: &str = "AssociationSize";

/// Registry key under `HKEY_CURRENT_USER`.
pub const KEY: &str = r"Software\WubiIME\Settings";

/// 五笔拼音混输 (Microsoft default 1).
pub const PINYIN_MIX: &str = "PinyinMixEnable";
/// Four-letter auto-finalize in Wubi-only mode (Microsoft default 1).
pub const AUTO_FINALIZE: &str = "Wubi Auto-finalize Enable";
/// Four-letter auto-finalize in mixed mode (Microsoft default 1).
pub const AUTO_FINALIZE_FOR_MIX: &str = "WubiAutoFinalizeForMixEnable";
/// Wubi code after pinyin candidates. Microsoft's default is unknown.
pub const PINYIN_CAND_CODE: &str = "WubiCodingForPinyinCandEnabled";
/// Pinyin after Wubi candidates. Replica option, not in Microsoft Wubi.
pub const WUBI_CAND_PINYIN: &str = "WubiPinyinForWubiCandEnabled";
/// `.` and `:` stay ASCII after a digit. Microsoft's default is unknown.
pub const DIGIT_PUNCT: &str = "Enable Wubi Intelligent Punctuation Adjustment";
/// Enter while composing: 0 commits the code, 1 clears it, 2 commits the
/// selected candidate (replica addition, the replica's default).
pub const ENTER_KEY: &str = "WubiEnterKeyAction";
/// Mode on activation: 0 Chinese, 1 English (Microsoft default 0).
pub const DEFAULT_MODE: &str = "Default Mode";
/// Shift+Space switches half/full width (Microsoft default 0).
pub const SHAPE_KEY: &str = "EnableFullHalfWidthSwitchKey";
/// Ctrl+. switches Chinese/English punctuation (Microsoft default 1).
pub const PUNCT_KEY: &str = "EnableChineseEnglishPunctuationSwitch";
/// Candidates per page, 3 to 9.
pub const MAX_CANDIDATES: &str = "MaxCandidates";
/// Emoji button on the status bar (Microsoft default 1).
pub const EMOJI_BUTTON: &str = "ShowSymbolViewActionButton";

pub const MIN_CANDIDATES: u32 = 3;
pub const MAX_CANDIDATES_LIMIT: u32 = 9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub pinyin_mix: bool,
    pub auto_finalize: bool,
    pub order: CandidateOrder,
    pub always_commit: bool,
    pub fifth: bool,
    pub group: bool,
    pub dedup: bool,
    pub auto_finalize_for_mix: bool,
    pub pinyin_cand_code: bool,
    pub wubi_cand_pinyin: bool,
    pub digit_punct: bool,
    pub enter_action: EnterAction,
    pub default_english: bool,
    pub shape_key: bool,
    pub punct_key: bool,
    pub max_candidates: u32,
    pub emoji_button: bool,
    pub association: bool,
    pub association_chain: bool,
    pub association_learn: bool,
    pub association_single: bool,
    pub association_size: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            pinyin_mix: true,
            auto_finalize: true,
            order: CandidateOrder::WubiFirst,
            always_commit: false,
            fifth: true,
            group: true,
            dedup: true,
            auto_finalize_for_mix: true,
            pinyin_cand_code: true,
            wubi_cand_pinyin: true,
            digit_punct: true,
            enter_action: EnterAction::CommitTopCandidate,
            default_english: false,
            shape_key: false,
            punct_key: true,
            max_candidates: 5,
            emoji_button: true,
            association: true,
            association_chain: true,
            association_learn: false,
            association_single: true,
            association_size: 5,
        }
    }
}

fn enter_code(action: EnterAction) -> u32 {
    match action {
        EnterAction::CommitRaw => 0,
        EnterAction::Clear => 1,
        EnterAction::CommitTopCandidate => 2,
    }
}

impl Config {
    /// Build from stored values; a missing or out-of-range value keeps its
    /// default.
    pub fn from_values(get: impl Fn(&str) -> Option<u32>) -> Config {
        let d = Config::default();
        let flag = |name: &str, default: bool| get(name).map_or(default, |v| v != 0);
        Config {
            pinyin_mix: flag(PINYIN_MIX, d.pinyin_mix),
            auto_finalize: flag(AUTO_FINALIZE, d.auto_finalize),
            order: match get(ORDER) {
                Some(1) => CandidateOrder::PinyinFirst,
                Some(2) => CandidateOrder::Frequency,
                _ => d.order,
            },
            always_commit: flag(ALWAYS, d.always_commit),
            fifth: flag(FIFTH, get(AUTO_FINALIZE).map_or(d.fifth, |v| v != 0)),
            group: flag(GROUP, d.group),
            dedup: flag(DEDUP, d.dedup),
            auto_finalize_for_mix: flag(AUTO_FINALIZE_FOR_MIX, d.auto_finalize_for_mix),
            pinyin_cand_code: flag(PINYIN_CAND_CODE, d.pinyin_cand_code),
            wubi_cand_pinyin: flag(WUBI_CAND_PINYIN, d.wubi_cand_pinyin),
            digit_punct: flag(DIGIT_PUNCT, d.digit_punct),
            enter_action: match get(ENTER_KEY) {
                Some(0) => EnterAction::CommitRaw,
                Some(1) => EnterAction::Clear,
                Some(2) => EnterAction::CommitTopCandidate,
                _ => d.enter_action,
            },
            default_english: get(DEFAULT_MODE).map_or(d.default_english, |v| v == 1),
            shape_key: flag(SHAPE_KEY, d.shape_key),
            punct_key: flag(PUNCT_KEY, d.punct_key),
            max_candidates: get(MAX_CANDIDATES)
                .filter(|n| (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT).contains(n))
                .unwrap_or(d.max_candidates),
            emoji_button: flag(EMOJI_BUTTON, d.emoji_button),
            association: flag(ASSOCIATION, d.association),
            association_chain: flag(ASSOCIATION_CHAIN, d.association_chain),
            association_learn: flag(ASSOCIATION_LEARN, d.association_learn),
            association_single: flag(ASSOCIATION_SINGLE, d.association_single),
            association_size: get(ASSOCIATION_SIZE)
                .filter(|n| (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT).contains(n))
                .unwrap_or(d.association_size),
        }
    }

    /// Every option as a `(value name, DWORD)` pair, for saving.
    pub fn values(&self) -> Vec<(&'static str, u32)> {
        vec![
            (PINYIN_MIX, self.pinyin_mix as u32),
            (AUTO_FINALIZE, self.auto_finalize as u32),
            (ORDER, self.order as u32),
            (ALWAYS, self.always_commit as u32),
            (FIFTH, self.fifth as u32),
            (GROUP, self.group as u32),
            (DEDUP, self.dedup as u32),
            (AUTO_FINALIZE_FOR_MIX, self.auto_finalize_for_mix as u32),
            (PINYIN_CAND_CODE, self.pinyin_cand_code as u32),
            (WUBI_CAND_PINYIN, self.wubi_cand_pinyin as u32),
            (DIGIT_PUNCT, self.digit_punct as u32),
            (ENTER_KEY, enter_code(self.enter_action)),
            (DEFAULT_MODE, self.default_english as u32),
            (SHAPE_KEY, self.shape_key as u32),
            (PUNCT_KEY, self.punct_key as u32),
            (MAX_CANDIDATES, self.max_candidates),
            (EMOJI_BUTTON, self.emoji_button as u32),
            (ASSOCIATION, self.association as u32),
            (ASSOCIATION_CHAIN, self.association_chain as u32),
            (ASSOCIATION_LEARN, self.association_learn as u32),
            (ASSOCIATION_SINGLE, self.association_single as u32),
            (ASSOCIATION_SIZE, self.association_size),
        ]
    }

    /// The input session settings these options select.
    pub fn settings(&self) -> Settings {
        Settings {
            max_candidates: self.max_candidates as usize,
            auto_finalize: self.auto_finalize,
            candidate_order: self.order,
            four_code_policy: if self.always_commit { FourCodePolicy::Always } else { FourCodePolicy::Unique },
            auto_finalize_at_5th_key: self.fifth,
            group_candidates: self.group,
            dedup_candidates: self.dedup,
            enter_action: self.enter_action,
            pinyin_mix: self.pinyin_mix,
            auto_finalize_for_mix: self.auto_finalize_for_mix,
            candidate_encoding: self.pinyin_cand_code,
            pinyin_hint: self.wubi_cand_pinyin,
            ..Settings::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn values_round_trip_and_bad_values_keep_defaults() {
        let changed = Config {
            pinyin_mix: false,
            auto_finalize_for_mix: false,
            enter_action: EnterAction::Clear,
            default_english: true,
            max_candidates: 9,
            emoji_button: false,
            association: false,
            association_chain: false,
            association_learn: true,
            association_single: false,
            association_size: 8,
            order: CandidateOrder::PinyinFirst,
            always_commit: true,
            fifth: false,
            group: false,
            dedup: false,
            ..Config::default()
        };
        let stored: HashMap<_, _> = changed.values().into_iter().collect();
        assert_eq!(
            Config::from_values(|name| stored.get(name).copied()),
            changed
        );

        assert_eq!(Config::from_values(|_| None), Config::default());
        let bad = Config::from_values(|name| match name {
            MAX_CANDIDATES | ASSOCIATION_SIZE => Some(12),
            ENTER_KEY => Some(7),
            _ => None,
        });
        assert_eq!(bad, Config::default());
    }

    #[test]
    fn settings_follow_the_options() {
        let config = Config {
            pinyin_cand_code: false,
            wubi_cand_pinyin: false,
            max_candidates: 7,
            enter_action: EnterAction::CommitRaw,
            ..Config::default()
        };
        let settings = config.settings();
        assert!(!settings.candidate_encoding);
        assert!(!settings.pinyin_hint);
        assert_eq!(settings.max_candidates, 7);
        assert_eq!(settings.enter_action, EnterAction::CommitRaw);
        assert!(settings.wildcard_z);
    }
}
