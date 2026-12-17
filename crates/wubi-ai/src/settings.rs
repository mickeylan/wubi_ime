//! AI options stored by `wubi-settings.exe` under `HKCU\Software\WubiIME\Settings`.

use std::path::PathBuf;
use std::time::Duration;

use windows::core::HSTRING;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

// Same key and names as `wubi_ime_core::config`.
const KEY: &str = r"Software\WubiIME\Settings";
pub const MODEL_PATH: &str = "AiModelPath";
/// Qwen3 GGUF used by catalog commands.
pub const GENERAL_MODEL_PATH: &str = "AiGeneralModelPath";
/// Qwen vision projector GGUF selected independently from Paddle OCR assets.
pub const VISION_PROJECTOR_PATH: &str = "AiVisionProjectorPath";
/// Process-global screenshot hotkey, encoded as modifier bits plus a virtual key.
pub const SCREENSHOT_HOTKEY: &str = "ScreenshotHotkey";
pub const HOTKEY_CTRL: u32 = 0x100;
pub const HOTKEY_SHIFT: u32 = 0x200;
pub const HOTKEY_ALT: u32 = 0x400;
/// Ctrl+Shift+F2. The previous Alt+A default collided with WeChat.
pub const DEFAULT_SCREENSHOT_HOTKEY: u32 = HOTKEY_CTRL | HOTKEY_SHIFT | 0x71;
/// Saved Alt+A from older versions; treated as the default so the collision
/// does not survive an upgrade. Other custom combinations are preserved.
pub const LEGACY_SCREENSHOT_HOTKEY: u32 = HOTKEY_ALT | b'A' as u32;
/// Off by default. Only a successful copy of screen-derived pixels writes a
/// PNG, and only when this is `1` and [`SCREENSHOT_AUTOSAVE_DIR`] is set.
pub const SCREENSHOT_AUTOSAVE: &str = "ScreenshotAutosave";
/// Existing local folder chosen in the settings app; never a network path.
pub const SCREENSHOT_AUTOSAVE_DIR: &str = "ScreenshotAutosaveDir";
const AI_ENABLE: &str = "AiEnable";
/// Keep the model on the CPU even when a GPU backend is installed.
pub const CPU_ONLY: &str = "AiCpuOnly";
/// Seconds an on-demand model may stay unused before it is freed. `0` disables
/// the automatic release. The settings app offers exactly these choices.
pub const IDLE_SECONDS: &str = "AiIdleSeconds";
pub const IDLE_SECONDS_VALUES: [u32; 6] = [0, 30, 60, 120, 300, 600];
pub const DEFAULT_IDLE_SECONDS: u32 = 60;
/// Used when the settings do not name a model file (`DEFAULT_AI_MODEL`).
pub const DEFAULT_MODEL: &str = r"E:\Users\Administrator\Downloads\Hy-MT3-1.8B-Q8_0.gguf";
/// Optional Hy-MT3 marker overrides. Missing or invalid values fall back to the
/// compiled-in 1.8B template; no other model's convention is guessed.
pub const HY_MT_BOS_MARKER: &str = "AiHyMtBosMarker";
pub const HY_MT_USER_MARKER: &str = "AiHyMtUserMarker";
pub const HY_MT_ASSISTANT_MARKER: &str = "AiHyMtAssistantMarker";

/// The exact chat-template markers used for a Hy-MT translation model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HyMtTemplate {
    pub bos: String,
    pub user: String,
    pub assistant: String,
}

impl Default for HyMtTemplate {
    fn default() -> Self {
        Self {
            bos: wubi_ai_proto::HY_MT_BOS.to_owned(),
            user: wubi_ai_proto::HY_MT_USER.to_owned(),
            assistant: wubi_ai_proto::HY_MT_ASSISTANT.to_owned(),
        }
    }
}

/// A marker must be a single printable literal; it is never trimmed or edited.
/// The actual model vocabulary decides later whether it is one special token.
pub fn valid_hy_mt_marker(marker: &str) -> bool {
    !marker.is_empty()
        && marker.len() <= 128
        && !marker.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn parse_hy_mt_template(
    bos: Option<&str>,
    user: Option<&str>,
    assistant: Option<&str>,
) -> HyMtTemplate {
    let default = HyMtTemplate::default();
    let pick = |value: Option<&str>, fallback: String| {
        value
            .filter(|value| valid_hy_mt_marker(value))
            .map_or(fallback, str::to_owned)
    };
    HyMtTemplate {
        bos: pick(bos, default.bos),
        user: pick(user, default.user),
        assistant: pick(assistant, default.assistant),
    }
}

/// Reads overrides from the settings key. An absent or malformed override keeps
/// the original template for that marker instead of failing translation.
pub fn hy_mt_template() -> HyMtTemplate {
    parse_hy_mt_template(
        read_string(HY_MT_BOS_MARKER).as_deref(),
        read_string(HY_MT_USER_MARKER).as_deref(),
        read_string(HY_MT_ASSISTANT_MARKER).as_deref(),
    )
}

pub(crate) fn read_string(name: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.trim().is_empty())
}

fn read_dword(name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// AI features are on unless the settings turned them off.
pub fn enabled() -> bool {
    read_dword(AI_ENABLE) != Some(0)
}

/// The user asked to keep every model layer on the CPU (no GPU offload).
pub fn cpu_only() -> bool {
    read_dword(CPU_ONLY).is_some_and(|value| value != 0)
}

/// How long an on-demand cache may stay unused, or `None` when automatic
/// release is disabled (`0`). A missing or unexpected value uses 60 seconds.
pub fn idle_seconds() -> Option<Duration> {
    parse_idle_seconds(read_dword(IDLE_SECONDS))
}

fn parse_idle_seconds(value: Option<u32>) -> Option<Duration> {
    match value {
        Some(seconds) if IDLE_SECONDS_VALUES.contains(&seconds) => {
            (seconds != 0).then(|| Duration::from_secs(seconds as u64))
        }
        Some(_) | None => Some(Duration::from_secs(DEFAULT_IDLE_SECONDS as u64)),
    }
}

pub fn model_path() -> PathBuf {
    PathBuf::from(read_string(MODEL_PATH).unwrap_or_else(|| DEFAULT_MODEL.to_string()))
}

/// No bundled/default general model: commands remain unavailable until configured.
pub fn general_model_path() -> Option<PathBuf> {
    read_string(GENERAL_MODEL_PATH).map(PathBuf::from)
}

/// Configured vision projector, or `None` when the path is blank or absent.
pub fn vision_projector_path() -> Option<PathBuf> {
    read_string(VISION_PROJECTOR_PATH).map(PathBuf::from)
}

/// Configured process-global screenshot hotkey, defaulting to Ctrl+Shift+F2.
/// Missing, malformed, and the legacy Alt+A default all resolve to the new
/// default; any other valid custom combination is kept.
pub fn screenshot_hotkey() -> u32 {
    resolve_screenshot_hotkey(read_dword(SCREENSHOT_HOTKEY))
}

fn resolve_screenshot_hotkey(stored: Option<u32>) -> u32 {
    stored
        .filter(|&key| valid_global_hotkey(key) && key != LEGACY_SCREENSHOT_HOTKEY)
        .unwrap_or(DEFAULT_SCREENSHOT_HOTKEY)
}

fn valid_global_hotkey(key: u32) -> bool {
    let vk = key & 0xff;
    key & !0x7ff == 0
        && key & (HOTKEY_CTRL | HOTKEY_SHIFT | HOTKEY_ALT) != 0
        && (matches!(vk, 0x30..=0x39) || matches!(vk, 0x41..=0x5a) || matches!(vk, 0x70..=0x87))
}

/// Automatic PNG saving is opt-in and needs both a flag and a non-blank folder.
/// Directory validation and the write itself happen in the screenshot process,
/// so a stale setting can only produce a hint, never a failed clipboard copy.
pub fn screenshot_autosave_dir() -> Option<PathBuf> {
    resolve_screenshot_autosave(
        read_dword(SCREENSHOT_AUTOSAVE),
        read_string(SCREENSHOT_AUTOSAVE_DIR),
    )
}

fn resolve_screenshot_autosave(enabled: Option<u32>, dir: Option<String>) -> Option<PathBuf> {
    if enabled != Some(1) {
        return None;
    }
    dir.filter(|dir| !dir.trim().is_empty())
        .map(|dir| PathBuf::from(dir.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_setting_uses_only_the_offered_values() {
        assert_eq!(parse_idle_seconds(Some(0)), None);
        for seconds in [30, 60, 120, 300, 600] {
            assert_eq!(
                parse_idle_seconds(Some(seconds)),
                Some(Duration::from_secs(seconds as u64))
            );
        }
        for seconds in [1, 15, 59, 61, 3600, u32::MAX] {
            assert_eq!(
                parse_idle_seconds(Some(seconds)),
                Some(Duration::from_secs(DEFAULT_IDLE_SECONDS as u64))
            );
        }
        assert_eq!(
            parse_idle_seconds(None),
            Some(Duration::from_secs(DEFAULT_IDLE_SECONDS as u64))
        );
    }

    #[test]
    fn screenshot_hotkey_resolves_default_legacy_and_custom_values() {
        assert_eq!(
            DEFAULT_SCREENSHOT_HOTKEY,
            HOTKEY_CTRL | HOTKEY_SHIFT | 0x71
        );
        assert_eq!(resolve_screenshot_hotkey(None), DEFAULT_SCREENSHOT_HOTKEY);
        assert_eq!(
            resolve_screenshot_hotkey(Some(LEGACY_SCREENSHOT_HOTKEY)),
            DEFAULT_SCREENSHOT_HOTKEY
        );
        for custom in [
            HOTKEY_CTRL | HOTKEY_SHIFT | b'J' as u32,
            HOTKEY_CTRL | HOTKEY_ALT | b'A' as u32,
            HOTKEY_ALT | 0x7b,
        ] {
            assert_eq!(resolve_screenshot_hotkey(Some(custom)), custom);
        }
        assert_eq!(
            resolve_screenshot_hotkey(Some(HOTKEY_CTRL | 0x01)),
            DEFAULT_SCREENSHOT_HOTKEY
        );
        assert!(valid_global_hotkey(HOTKEY_CTRL | 0x70));
        assert!(valid_global_hotkey(HOTKEY_CTRL | 0x87));
        assert!(!valid_global_hotkey(HOTKEY_CTRL | 0x88));
    }

    #[test]
    fn screenshot_autosave_requires_the_opt_in_and_a_folder() {
        assert_eq!(resolve_screenshot_autosave(None, None), None);
        assert_eq!(
            resolve_screenshot_autosave(Some(0), Some(r"D:\shots".into())),
            None,
            "off by default and an explicit 0 stays off"
        );
        assert_eq!(
            resolve_screenshot_autosave(Some(1), None),
            None,
            "enabled without a folder writes nothing"
        );
        assert_eq!(
            resolve_screenshot_autosave(Some(1), Some("   ".into())),
            None
        );
        assert_eq!(
            resolve_screenshot_autosave(Some(1), Some(r" D:\shots ".into())),
            Some(PathBuf::from(r"D:\shots"))
        );
        assert_eq!(
            resolve_screenshot_autosave(Some(2), Some(r"D:\shots".into())),
            None,
            "only the settings app's enabled value is accepted"
        );
    }

    #[test]
    fn absent_or_malformed_template_overrides_keep_the_original_markers() {
        assert_eq!(parse_hy_mt_template(None, None, None), HyMtTemplate::default());
        assert_eq!(
            parse_hy_mt_template(Some(""), Some("has space"), Some("<x>\n")),
            HyMtTemplate::default(),
            "a malformed override must not become a guessed template"
        );
        let custom = parse_hy_mt_template(Some("<a>"), Some("<b>"), None);
        assert_eq!(custom.bos, "<a>");
        assert_eq!(custom.user, "<b>");
        assert_eq!(custom.assistant, wubi_ai_proto::HY_MT_ASSISTANT);
    }
}
