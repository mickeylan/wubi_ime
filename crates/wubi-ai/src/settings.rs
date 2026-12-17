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
pub const DEFAULT_SCREENSHOT_HOTKEY: u32 = HOTKEY_ALT | b'A' as u32;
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

/// Configured process-global screenshot hotkey, defaulting to Alt+A.
pub fn screenshot_hotkey() -> u32 {
    read_dword(SCREENSHOT_HOTKEY)
        .filter(|&key| valid_global_hotkey(key))
        .unwrap_or(DEFAULT_SCREENSHOT_HOTKEY)
}

fn valid_global_hotkey(key: u32) -> bool {
    let vk = key & 0xff;
    key & !0x7ff == 0
        && key & (HOTKEY_CTRL | HOTKEY_SHIFT | HOTKEY_ALT) != 0
        && (matches!(vk, 0x30..=0x39) || matches!(vk, 0x41..=0x5a))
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
}
