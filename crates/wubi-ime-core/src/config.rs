//! User options as saved by the settings app: registry DWORDs under
//! `HKCU\Software\WubiIME\Settings`. Value names follow Microsoft Wubi where
//! an option matches one of its own, and defaults are Microsoft's where they
//! are known; the rest are the replica's.

use wubi_lex::mldict_layered::LayerOrder;

use crate::{CandidateOrder, EnterAction, FourCodePolicy, Settings};

mod english;
pub use english::EnglishStore;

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

pub const ENGLISH_ENABLE: &str = "EnglishEnable";
pub const ENGLISH_RAW: &str = "EnglishRawEnable";
pub const ENGLISH_CANDIDATES: &str = "EnglishCandidatesEnable";
pub const ENGLISH_PROTECT: &str = "EnglishProtectEnable";
pub const ENGLISH_LEARN: &str = "EnglishLearnEnable";
pub const ENGLISH_SPACE: &str = "EnglishSpaceEnable";
pub const ENGLISH_CASE: &str = "EnglishCaseEnable";
pub const ENGLISH_MODE: &str = "EnglishMode";

/// Per-candidate bilingual glossary in the candidate popup (default off).
pub const BI_GLOSS_ENABLE: &str = "BiGlossEnable";
/// Ctrl+digit commits the highlighted candidate's translation (default off).
pub const BI_GLOSS_CTRL: &str = "BiGlossCtrlSelect";
/// Clicking a candidate's translation commits it (default off).
pub const BI_GLOSS_MOUSE: &str = "BiGlossMouseSelect";
/// How much of the first sense the candidate annotation shows:
/// 0 concise (part of speech and English), 1 standard (pinyin and English),
/// 2 detailed (pinyin, part of speech, IPA and example), 3 coding (Wubi code
/// and pinyin). Other values fall back to 0.
pub const BI_GLOSS_MODE: &str = "BiGlossMode";
/// Priority among personal, industry and base dictionaries; 0 is the default
/// personal > industry > base. Other values fall back to 0.
pub const BI_GLOSS_ORDER: &str = "BiGlossLayerOrder";
/// Per-layer switches (default on when absent). Disabling keeps the path.
pub const BI_GLOSS_PERSONAL_ENABLE: &str = "BiGlossPersonalEnable";
pub const BI_GLOSS_INDUSTRY_ENABLE: &str = "BiGlossIndustryEnable";
pub const BI_GLOSS_BASE_ENABLE: &str = "BiGlossBaseEnable";
/// Count successfully committed words in the local P6 learning record
/// (default off). The record path itself is a TSF setting, not a `Config`
/// option, so this crate never chooses a file location.
pub const BI_LEARN_ENABLE: &str = "BiLearnEnable";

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

/// Candidate popup appearance. Every new value keeps the pre-configuration
/// default when absent, so existing installations look exactly as before.
pub const CANDIDATE_FONT: &str = "CandidateFont";
/// Logical pixel height; 0 keeps the scaled system GUI font metrics.
pub const CANDIDATE_FONT_SIZE: &str = "CandidateFontSize";
/// 0 follows Windows, 1 forces light, 2 forces dark. This is the existing
/// `SettingsTheme` value used by the IME popups and the settings footer.
pub const SETTINGS_THEME: &str = "SettingsTheme";
/// 0 horizontal single row, 1 vertical list below the code header.
pub const CANDIDATE_LAYOUT: &str = "CandidateLayout";
/// Expanded list: 0 wraps into a grid, 1 stays a single column.
pub const CANDIDATE_EXPAND: &str = "CandidateExpandLayout";
/// Show IPA in candidate annotations independently of the glossary switch.
pub const CANDIDATE_SHOW_IPA: &str = "CandidateShowIpa";

/// Offered font-family choices, in settings combo order. The stored DWORD is
/// the index; 0 keeps the system GUI face.
pub const CANDIDATE_FONTS: [&str; 5] = ["系统默认", "微软雅黑", "宋体", "等线", "黑体"];
/// Offered candidate font sizes, in settings combo order. 0 means default.
pub const CANDIDATE_FONT_SIZES: [u32; 7] = [0, 12, 14, 16, 18, 20, 24];
pub const MIN_CANDIDATE_FONT_SIZE: u32 = 8;
pub const MAX_CANDIDATE_FONT_SIZE: u32 = 48;

/// Resolves a stored font-family index to a GDI face name. None keeps the
/// stock `DEFAULT_GUI_FONT` face.
pub fn candidate_font_face(index: u32) -> Option<&'static str> {
    match index {
        1 => Some("Microsoft YaHei"),
        2 => Some("SimSun"),
        3 => Some("DengXian"),
        4 => Some("SimHei"),
        _ => None,
    }
}

/// Local AI features through `wubi-ai.exe` (replica's own).
pub const AI_ENABLE: &str = "AiEnable";
pub const AI_HOTKEY_ENABLE: &str = "AiHotkeyEnable";
/// Hotkey that translates the selection: [`HOTKEY_CTRL`] etc. plus a VK code.
pub const AI_TRANSLATE_KEY: &str = "AiTranslateKey";
/// Hotkey that translates the selection and commits it (P2; stored only).
pub const AI_COMMIT_KEY: &str = "AiTranslateCommitKey";
/// Process-global screenshot hotkey, encoded as [`HOTKEY_CTRL`] etc. plus a VK code.
pub const SCREENSHOT_HOTKEY: &str = "ScreenshotHotkey";

pub const HOTKEY_CTRL: u32 = 0x100;
pub const HOTKEY_SHIFT: u32 = 0x200;
pub const HOTKEY_ALT: u32 = 0x400;

/// Ctrl+Shift+F2. Alt+A collided with WeChat's screenshot shortcut and is no
/// longer the default.
pub const DEFAULT_SCREENSHOT_HOTKEY: u32 = HOTKEY_CTRL | HOTKEY_SHIFT | 0x71;
/// The previous default. Configurations saved before the change (the settings
/// app writes every value) are migrated to [`DEFAULT_SCREENSHOT_HOTKEY`], while
/// any other explicit choice is kept.
pub const LEGACY_SCREENSHOT_HOTKEY: u32 = HOTKEY_ALT | 'A' as u32;

/// GGUF model file for the AI process (REG_SZ; replica's own).
pub const AI_MODEL_PATH: &str = "AiModelPath";
/// Keep the model on the CPU even when a GPU backend is installed.
pub const AI_CPU_ONLY: &str = "AiCpuOnly";
/// Model used when [`AI_MODEL_PATH`] is not set.
pub const DEFAULT_AI_MODEL: &str = r"E:\Users\Administrator\Downloads\Hy-MT3-1.8B-Q8_0.gguf";
/// Seconds an on-demand model may stay unused before it is freed. `0` never
/// frees it automatically. Both the AI service and the screenshot worker read
/// this same value.
pub const AI_IDLE_SECONDS: &str = "AiIdleSeconds";
/// Accepted choices, shown in the settings combo in this order.
pub const AI_IDLE_SECONDS_VALUES: [u32; 6] = [0, 30, 60, 120, 300, 600];
pub const DEFAULT_AI_IDLE_SECONDS: u32 = 60;

pub fn valid_ai_idle_seconds(seconds: u32) -> bool {
    AI_IDLE_SECONDS_VALUES.contains(&seconds)
}

/// A hotkey needs Ctrl (Alt combinations reach the text service as system
/// keys, if at all) and a letter or digit.
pub fn valid_hotkey(key: u32) -> bool {
    let vk = key & 0xFF;
    key & !0x7FF == 0
        && key & HOTKEY_CTRL != 0
        && (matches!(vk, 0x30..=0x39) || matches!(vk, 0x41..=0x5A))
}

/// A global hotkey needs at least one modifier and a letter, digit, or F1–F24.
pub fn valid_global_hotkey(key: u32) -> bool {
    let vk = key & 0xFF;
    key & !0x7FF == 0
        && key & (HOTKEY_CTRL | HOTKEY_SHIFT | HOTKEY_ALT) != 0
        && (matches!(vk, 0x30..=0x39) || matches!(vk, 0x41..=0x5A) || matches!(vk, 0x70..=0x87))
}

/// Resolves the stored screenshot hotkey. Missing, malformed, and the previous
/// Alt+A default all become [`DEFAULT_SCREENSHOT_HOTKEY`]; every other valid
/// custom combination is preserved.
pub fn resolve_screenshot_hotkey(stored: Option<u32>) -> u32 {
    stored
        .filter(|&key| valid_global_hotkey(key) && key != LEGACY_SCREENSHOT_HOTKEY)
        .unwrap_or(DEFAULT_SCREENSHOT_HOTKEY)
}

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
    /// Candidate popup appearance; defaults preserve the existing layout,
    /// system font, follow-system theme and annotations with IPA.
    pub candidate_font: u32,
    pub candidate_font_size: u32,
    pub candidate_theme: u32,
    pub candidate_layout: u32,
    pub candidate_expand: u32,
    pub candidate_show_ipa: bool,
    pub association: bool,
    pub association_chain: bool,
    pub association_learn: bool,
    pub association_single: bool,
    pub association_size: u32,
    pub ai_enabled: bool,
    pub ai_cpu_only: bool,
    pub ai_idle_seconds: u32,
    pub ai_hotkey_enabled: bool,
    pub ai_translate_key: u32,
    pub ai_commit_key: u32,
    pub screenshot_hotkey: u32,
    pub english_enabled: bool,
    pub english_raw: bool,
    pub english_candidates: bool,
    pub english_protect: bool,
    pub english_learn: bool,
    pub english_space: bool,
    pub english_case: bool,
    /// 0 Wubi, 1 smart, 2 English.
    pub english_mode: u32,
    /// Windows 中英文混输策略：似英文单词/缩略语的编码作为原文候选，有中文
    /// 候选时排在第 2 位、否则首位，重复字母如 `jjjj` 不显示原文；四码/五码
    /// 不自动提交，继续输入保留字母。由 Windows TSF 依 `english_enabled`
    /// 派生，不写入共享选项表、也不从选项表读取，因此 macOS FFI 与纯五笔保持
    /// 旧行为。
    pub english_mixed_raw: bool,
    /// Show a short bilingual definition beside each candidate. Off by
    /// default; no dictionary is opened while it is off.
    pub bi_gloss: bool,
    /// Ctrl+digit commits the translation instead of the Chinese candidate.
    /// Off by default, so displaying definitions never changes a key.
    pub bi_gloss_ctrl: bool,
    /// Clicking a candidate's translation commits it. Off by default, so a
    /// click on the definition is ignored and never changes the input.
    pub bi_gloss_mouse: bool,
    /// How much of the first sense the annotation shows; 0 concise.
    pub bi_gloss_mode: u32,
    /// Lookup priority among personal, industry and base dictionaries.
    pub bi_gloss_order: LayerOrder,
    /// Per-layer switches; a disabled layer retains its path but is not read.
    pub bi_gloss_personal_enable: bool,
    pub bi_gloss_industry_enable: bool,
    pub bi_gloss_base_enable: bool,
    /// Record successfully committed words locally. Off by default; while it
    /// is off nothing is read from or written to the learning file.
    pub bi_learn_enable: bool,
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
            candidate_font: 0,
            candidate_font_size: 0,
            candidate_theme: 0,
            candidate_layout: 0,
            candidate_expand: 0,
            candidate_show_ipa: true,
            association: true,
            association_chain: true,
            association_learn: false,
            association_single: true,
            association_size: 5,
            ai_enabled: true,
            ai_cpu_only: false,
            ai_idle_seconds: DEFAULT_AI_IDLE_SECONDS,
            ai_hotkey_enabled: true,
            ai_translate_key: HOTKEY_CTRL | HOTKEY_SHIFT | 'T' as u32,
            ai_commit_key: HOTKEY_CTRL | HOTKEY_SHIFT | 'Y' as u32,
            screenshot_hotkey: DEFAULT_SCREENSHOT_HOTKEY,
            english_enabled: true,
            english_raw: true,
            english_candidates: true,
            english_protect: false,
            english_learn: false,
            english_space: false,
            english_case: false,
            english_mode: 0,
            english_mixed_raw: false,
            bi_gloss: false,
            bi_gloss_ctrl: false,
            bi_gloss_mouse: false,
            bi_gloss_mode: 0,
            bi_gloss_order: LayerOrder::default(),
            bi_gloss_personal_enable: true,
            bi_gloss_industry_enable: true,
            bi_gloss_base_enable: true,
            bi_learn_enable: false,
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
            candidate_font: get(CANDIDATE_FONT)
                .filter(|&index| (index as usize) < CANDIDATE_FONTS.len())
                .unwrap_or(d.candidate_font),
            candidate_font_size: get(CANDIDATE_FONT_SIZE)
                .filter(|&size| {
                    size == 0 || (MIN_CANDIDATE_FONT_SIZE..=MAX_CANDIDATE_FONT_SIZE).contains(&size)
                })
                .unwrap_or(d.candidate_font_size),
            candidate_theme: get(SETTINGS_THEME)
                .filter(|&mode| mode <= 2)
                .unwrap_or(d.candidate_theme),
            candidate_layout: get(CANDIDATE_LAYOUT)
                .filter(|&layout| layout <= 1)
                .unwrap_or(d.candidate_layout),
            candidate_expand: get(CANDIDATE_EXPAND)
                .filter(|&expand| expand <= 1)
                .unwrap_or(d.candidate_expand),
            candidate_show_ipa: flag(CANDIDATE_SHOW_IPA, d.candidate_show_ipa),
            association: flag(ASSOCIATION, d.association),
            association_chain: flag(ASSOCIATION_CHAIN, d.association_chain),
            association_learn: flag(ASSOCIATION_LEARN, d.association_learn),
            association_single: flag(ASSOCIATION_SINGLE, d.association_single),
            association_size: get(ASSOCIATION_SIZE)
                .filter(|n| (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT).contains(n))
                .unwrap_or(d.association_size),
            ai_enabled: flag(AI_ENABLE, d.ai_enabled),
            ai_cpu_only: flag(AI_CPU_ONLY, d.ai_cpu_only),
            ai_idle_seconds: get(AI_IDLE_SECONDS)
                .filter(|&seconds| valid_ai_idle_seconds(seconds))
                .unwrap_or(d.ai_idle_seconds),
            ai_hotkey_enabled: flag(AI_HOTKEY_ENABLE, d.ai_hotkey_enabled),
            ai_translate_key: get(AI_TRANSLATE_KEY)
                .filter(|&k| valid_hotkey(k))
                .unwrap_or(d.ai_translate_key),
            ai_commit_key: get(AI_COMMIT_KEY)
                .filter(|&k| valid_hotkey(k))
                .unwrap_or(d.ai_commit_key),
            screenshot_hotkey: resolve_screenshot_hotkey(get(SCREENSHOT_HOTKEY)),
            english_enabled: flag(ENGLISH_ENABLE, d.english_enabled),
            english_raw: flag(ENGLISH_RAW, d.english_raw),
            english_candidates: flag(ENGLISH_CANDIDATES, d.english_candidates),
            english_protect: flag(ENGLISH_PROTECT, d.english_protect),
            english_learn: flag(ENGLISH_LEARN, d.english_learn),
            english_space: flag(ENGLISH_SPACE, d.english_space),
            english_case: flag(ENGLISH_CASE, d.english_case),
            english_mode: get(ENGLISH_MODE)
                .filter(|&mode| mode <= 2)
                .unwrap_or(d.english_mode),
            // Derived by the Windows TSF only; never accepted from stored
            // options so macOS keeps the old English behavior.
            english_mixed_raw: false,
            bi_gloss: flag(BI_GLOSS_ENABLE, d.bi_gloss),
            bi_gloss_ctrl: flag(BI_GLOSS_CTRL, d.bi_gloss_ctrl),
            bi_gloss_mouse: flag(BI_GLOSS_MOUSE, d.bi_gloss_mouse),
            bi_gloss_mode: get(BI_GLOSS_MODE)
                .filter(|&mode| mode <= 3)
                .unwrap_or(d.bi_gloss_mode),
            bi_gloss_order: get(BI_GLOSS_ORDER)
                .and_then(LayerOrder::from_code)
                .unwrap_or(d.bi_gloss_order),
            bi_gloss_personal_enable: flag(
                BI_GLOSS_PERSONAL_ENABLE,
                d.bi_gloss_personal_enable,
            ),
            bi_gloss_industry_enable: flag(
                BI_GLOSS_INDUSTRY_ENABLE,
                d.bi_gloss_industry_enable,
            ),
            bi_gloss_base_enable: flag(BI_GLOSS_BASE_ENABLE, d.bi_gloss_base_enable),
            bi_learn_enable: flag(BI_LEARN_ENABLE, d.bi_learn_enable),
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
            (CANDIDATE_FONT, self.candidate_font),
            (CANDIDATE_FONT_SIZE, self.candidate_font_size),
            (SETTINGS_THEME, self.candidate_theme),
            (CANDIDATE_LAYOUT, self.candidate_layout),
            (CANDIDATE_EXPAND, self.candidate_expand),
            (CANDIDATE_SHOW_IPA, self.candidate_show_ipa as u32),
            (ASSOCIATION, self.association as u32),
            (ASSOCIATION_CHAIN, self.association_chain as u32),
            (ASSOCIATION_LEARN, self.association_learn as u32),
            (ASSOCIATION_SINGLE, self.association_single as u32),
            (ASSOCIATION_SIZE, self.association_size),
            (AI_ENABLE, self.ai_enabled as u32),
            (AI_CPU_ONLY, self.ai_cpu_only as u32),
            (AI_IDLE_SECONDS, self.ai_idle_seconds),
            (AI_HOTKEY_ENABLE, self.ai_hotkey_enabled as u32),
            (AI_TRANSLATE_KEY, self.ai_translate_key),
            (AI_COMMIT_KEY, self.ai_commit_key),
            (SCREENSHOT_HOTKEY, self.screenshot_hotkey),
            (ENGLISH_ENABLE, self.english_enabled as u32),
            (ENGLISH_RAW, self.english_raw as u32),
            (ENGLISH_CANDIDATES, self.english_candidates as u32),
            (ENGLISH_PROTECT, self.english_protect as u32),
            (ENGLISH_LEARN, self.english_learn as u32),
            (ENGLISH_SPACE, self.english_space as u32),
            (ENGLISH_CASE, self.english_case as u32),
            (ENGLISH_MODE, self.english_mode),
            (BI_GLOSS_ENABLE, self.bi_gloss as u32),
            (BI_GLOSS_CTRL, self.bi_gloss_ctrl as u32),
            (BI_GLOSS_MOUSE, self.bi_gloss_mouse as u32),
            (BI_GLOSS_MODE, self.bi_gloss_mode),
            (BI_GLOSS_ORDER, self.bi_gloss_order.code()),
            (BI_GLOSS_PERSONAL_ENABLE, self.bi_gloss_personal_enable as u32),
            (BI_GLOSS_INDUSTRY_ENABLE, self.bi_gloss_industry_enable as u32),
            (BI_GLOSS_BASE_ENABLE, self.bi_gloss_base_enable as u32),
            (BI_LEARN_ENABLE, self.bi_learn_enable as u32),
        ]
    }

    /// The input session settings these options select.
    pub fn settings(&self) -> Settings {
        Settings {
            max_candidates: self.max_candidates as usize,
            auto_finalize: self.auto_finalize,
            candidate_order: self.order,
            four_code_policy: if self.always_commit {
                FourCodePolicy::Always
            } else {
                FourCodePolicy::Unique
            },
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
            candidate_font: 4,
            candidate_font_size: 20,
            candidate_theme: 2,
            candidate_layout: 1,
            candidate_expand: 1,
            candidate_show_ipa: false,
            association: false,
            association_chain: false,
            association_learn: true,
            association_single: false,
            association_size: 8,
            english_enabled: false,
            english_raw: false,
            english_candidates: false,
            english_protect: true,
            english_learn: true,
            english_space: true,
            english_case: true,
            english_mode: 2,
            bi_gloss: true,
            bi_gloss_ctrl: true,
            bi_gloss_mouse: true,
            bi_gloss_mode: 2,
            bi_learn_enable: true,
            ai_enabled: false,
            ai_cpu_only: true,
            ai_hotkey_enabled: false,
            ai_translate_key: HOTKEY_CTRL | HOTKEY_ALT | 'Q' as u32,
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
            // No Ctrl, and an F-key.
            AI_TRANSLATE_KEY => Some(HOTKEY_ALT | 'T' as u32),
            AI_COMMIT_KEY => Some(HOTKEY_CTRL | 0x70),
            ENTER_KEY => Some(7),
            ENGLISH_MODE => Some(3),
            BI_GLOSS_MODE => Some(4),
            CANDIDATE_FONT => Some(9),
            CANDIDATE_FONT_SIZE => Some(7),
            SETTINGS_THEME => Some(4),
            CANDIDATE_LAYOUT => Some(2),
            CANDIDATE_EXPAND => Some(2),
            _ => None,
        });
        assert_eq!(bad, Config::default());
    }

    #[test]
    fn candidate_appearance_defaults_and_round_trips() {
        let default = Config::default();
        assert_eq!(default.candidate_font, 0);
        assert_eq!(default.candidate_font_size, 0);
        assert_eq!(default.candidate_theme, 0);
        assert_eq!(default.candidate_layout, 0);
        assert_eq!(default.candidate_expand, 0);
        assert!(default.candidate_show_ipa);
        assert_eq!(candidate_font_face(0), None);
        assert_eq!(candidate_font_face(1), Some("Microsoft YaHei"));
        assert_eq!(candidate_font_face(4), Some("SimHei"));
        assert_eq!(candidate_font_face(5), None);

        for (index, face) in CANDIDATE_FONTS.iter().enumerate() {
            let config = Config::from_values(|name| {
                (name == CANDIDATE_FONT).then_some(index as u32)
            });
            assert_eq!(config.candidate_font, index as u32);
            assert_eq!(candidate_font_face(index as u32).is_some(), *face != CANDIDATE_FONTS[0]);
        }
        for size in CANDIDATE_FONT_SIZES {
            let config = Config::from_values(|name| {
                (name == CANDIDATE_FONT_SIZE).then_some(size)
            });
            assert_eq!(config.candidate_font_size, size);
        }
        for theme in 0..=2 {
            let config = Config::from_values(|name| {
                (name == SETTINGS_THEME).then_some(theme)
            });
            assert_eq!(config.candidate_theme, theme);
            let stored: HashMap<_, _> = config.values().into_iter().collect();
            assert_eq!(stored.get(SETTINGS_THEME).copied(), Some(theme));
        }
        assert_eq!(CANDIDATE_FONT_SIZES[0], 0);
        let changed = Config::from_values(|name| match name {
            CANDIDATE_FONT => Some(3),
            CANDIDATE_FONT_SIZE => Some(24),
            SETTINGS_THEME => Some(2),
            CANDIDATE_LAYOUT => Some(1),
            CANDIDATE_EXPAND => Some(1),
            CANDIDATE_SHOW_IPA => Some(0),
            _ => None,
        });
        assert_eq!(changed.candidate_font, 3);
        assert_eq!(changed.candidate_font_size, 24);
        assert_eq!(changed.candidate_theme, 2);
        assert_eq!(changed.candidate_layout, 1);
        assert_eq!(changed.candidate_expand, 1);
        assert!(!changed.candidate_show_ipa);
        let stored: HashMap<_, _> = changed.values().into_iter().collect();
        assert_eq!(Config::from_values(|name| stored.get(name).copied()), changed);
    }

    #[test]
    fn bilingual_glossary_is_off_unless_explicitly_enabled() {
        assert!(!Config::default().bi_gloss);
        assert!(!Config::from_values(|_| None).bi_gloss);
        let enabled = Config::from_values(|name| (name == BI_GLOSS_ENABLE).then_some(1));
        assert!(enabled.bi_gloss);
        let disabled = Config::from_values(|name| (name == BI_GLOSS_ENABLE).then_some(0));
        assert!(!disabled.bi_gloss);
        let stored: HashMap<_, _> = enabled.values().into_iter().collect();
        assert_eq!(stored.get(BI_GLOSS_ENABLE).copied(), Some(1));
    }

    #[test]
    fn glossary_selection_switches_default_to_passthrough() {
        let default = Config::default();
        assert!(!default.bi_gloss_ctrl);
        assert!(!default.bi_gloss_mouse);
        assert_eq!(Config::from_values(|_| None), default);

        let ctrl = Config::from_values(|name| (name == BI_GLOSS_CTRL).then_some(1));
        assert!(ctrl.bi_gloss_ctrl);
        assert!(!ctrl.bi_gloss_mouse);
        let mouse = Config::from_values(|name| (name == BI_GLOSS_MOUSE).then_some(1));
        assert!(mouse.bi_gloss_mouse);
        assert!(!mouse.bi_gloss_ctrl);

        let stored: HashMap<_, _> = Config::default().values().into_iter().collect();
        assert_eq!(stored.get(BI_GLOSS_CTRL).copied(), Some(0));
        assert_eq!(stored.get(BI_GLOSS_MOUSE).copied(), Some(0));
    }

    #[test]
    fn glossary_layers_default_on_with_fixed_order_and_round_trip() {
        let default = Config::default();
        assert_eq!(default.bi_gloss_order, LayerOrder::PersonalIndustryBase);
        assert!(default.bi_gloss_personal_enable);
        assert!(default.bi_gloss_industry_enable);
        assert!(default.bi_gloss_base_enable);
        assert_eq!(Config::from_values(|_| None), default);

        let changed = Config::from_values(|name| match name {
            BI_GLOSS_ORDER => Some(5),
            BI_GLOSS_PERSONAL_ENABLE => Some(0),
            BI_GLOSS_INDUSTRY_ENABLE => Some(1),
            BI_GLOSS_BASE_ENABLE => Some(0),
            _ => None,
        });
        assert_eq!(changed.bi_gloss_order, LayerOrder::BaseIndustryPersonal);
        assert!(!changed.bi_gloss_personal_enable);
        assert!(changed.bi_gloss_industry_enable);
        assert!(!changed.bi_gloss_base_enable);
        let stored: HashMap<_, _> = changed.values().into_iter().collect();
        assert_eq!(stored.get(BI_GLOSS_ORDER).copied(), Some(5));
        assert_eq!(Config::from_values(|name| stored.get(name).copied()), changed);

        let invalid = Config::from_values(|name| match name {
            BI_GLOSS_ORDER => Some(99),
            _ => None,
        });
        assert_eq!(invalid.bi_gloss_order, LayerOrder::PersonalIndustryBase);
    }

    #[test]
    fn glossary_display_mode_accepts_only_four_choices_and_round_trips() {
        assert_eq!(Config::default().bi_gloss_mode, 0);
        assert_eq!(Config::from_values(|_| None).bi_gloss_mode, 0);
        for mode in 0..=3 {
            let config = Config::from_values(|name| (name == BI_GLOSS_MODE).then_some(mode));
            assert_eq!(config.bi_gloss_mode, mode);
            let stored: HashMap<_, _> = config.values().into_iter().collect();
            assert_eq!(stored.get(BI_GLOSS_MODE).copied(), Some(mode));
            assert_eq!(
                Config::from_values(|name| stored.get(name).copied()).bi_gloss_mode,
                mode
            );
        }
        for mode in [4, 5, 100, u32::MAX] {
            let config = Config::from_values(|name| (name == BI_GLOSS_MODE).then_some(mode));
            assert_eq!(
                config.bi_gloss_mode, 0,
                "an out-of-range mode falls back to concise"
            );
        }
        let stored: HashMap<_, _> = Config::default().values().into_iter().collect();
        assert_eq!(stored.get(BI_GLOSS_MODE).copied(), Some(0));
    }

    #[test]
    fn learning_record_is_off_unless_explicitly_enabled() {
        assert!(!Config::default().bi_learn_enable);
        assert!(!Config::from_values(|_| None).bi_learn_enable);
        let enabled = Config::from_values(|name| (name == BI_LEARN_ENABLE).then_some(1));
        assert!(enabled.bi_learn_enable);
        let disabled = Config::from_values(|name| (name == BI_LEARN_ENABLE).then_some(0));
        assert!(!disabled.bi_learn_enable);
        let stored: HashMap<_, _> = enabled.values().into_iter().collect();
        assert_eq!(stored.get(BI_LEARN_ENABLE).copied(), Some(1));
        let stored: HashMap<_, _> = Config::default().values().into_iter().collect();
        assert_eq!(stored.get(BI_LEARN_ENABLE).copied(), Some(0));
    }

    #[test]
    fn screenshot_hotkey_defaults_and_legacy_value_migrate_but_custom_keys_stay() {
        assert_eq!(
            Config::default().screenshot_hotkey,
            HOTKEY_CTRL | HOTKEY_SHIFT | 0x71
        );
        assert_eq!(
            resolve_screenshot_hotkey(None),
            DEFAULT_SCREENSHOT_HOTKEY
        );
        assert_eq!(
            resolve_screenshot_hotkey(Some(LEGACY_SCREENSHOT_HOTKEY)),
            DEFAULT_SCREENSHOT_HOTKEY,
            "a previously saved default must not keep the WeChat collision"
        );
        for custom in [
            HOTKEY_CTRL | HOTKEY_SHIFT | 'J' as u32,
            HOTKEY_CTRL | HOTKEY_ALT | 'A' as u32,
            HOTKEY_ALT | 0x7B,
        ] {
            assert_eq!(resolve_screenshot_hotkey(Some(custom)), custom);
        }
        assert_eq!(
            resolve_screenshot_hotkey(Some(HOTKEY_ALT | 0x01)),
            DEFAULT_SCREENSHOT_HOTKEY,
            "malformed values fall back to the default"
        );
        assert!(valid_global_hotkey(HOTKEY_CTRL | 0x70));
        assert!(valid_global_hotkey(HOTKEY_CTRL | 0x87));
        assert!(!valid_global_hotkey(HOTKEY_CTRL | 0x88));
        let migrated = Config::from_values(|name| {
            (name == SCREENSHOT_HOTKEY).then_some(LEGACY_SCREENSHOT_HOTKEY)
        });
        assert_eq!(migrated.screenshot_hotkey, DEFAULT_SCREENSHOT_HOTKEY);
        let custom = HOTKEY_CTRL | HOTKEY_SHIFT | 'J' as u32;
        let kept = Config::from_values(|name| (name == SCREENSHOT_HOTKEY).then_some(custom));
        assert_eq!(kept.screenshot_hotkey, custom);
    }

    #[test]
    fn idle_seconds_accept_only_the_offered_choices() {
        for seconds in AI_IDLE_SECONDS_VALUES {
            let config = Config::from_values(|name| (name == AI_IDLE_SECONDS).then_some(seconds));
            assert_eq!(config.ai_idle_seconds, seconds);
        }
        for seconds in [1, 15, 59, 61, 3600, u32::MAX] {
            let config = Config::from_values(|name| (name == AI_IDLE_SECONDS).then_some(seconds));
            assert_eq!(config.ai_idle_seconds, DEFAULT_AI_IDLE_SECONDS);
        }
        assert_eq!(
            Config::from_values(|_| None).ai_idle_seconds,
            DEFAULT_AI_IDLE_SECONDS
        );
        let stored: HashMap<_, _> = Config::default().values().into_iter().collect();
        assert_eq!(
            stored.get(AI_IDLE_SECONDS).copied(),
            Some(DEFAULT_AI_IDLE_SECONDS)
        );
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
