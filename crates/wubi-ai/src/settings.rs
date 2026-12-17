//! AI options stored by `wubi-settings.exe` under `HKCU\Software\WubiIME\Settings`.

use std::path::PathBuf;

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
