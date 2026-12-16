//! AI options stored by `wubi-settings.exe` under `HKCU\Software\WubiIME\Settings`.

use std::path::PathBuf;

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::HSTRING;

// Same key and names as `wubi_ime_core::config`.
const KEY: &str = r"Software\WubiIME\Settings";
pub const MODEL_PATH: &str = "AiModelPath";
/// Qwen3 GGUF used by catalog commands.
pub const GENERAL_MODEL_PATH: &str = "AiGeneralModelPath";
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
