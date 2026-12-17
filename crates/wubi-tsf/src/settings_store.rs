//! Reads the user options saved by `wubi-settings.exe`.

use std::ffi::OsString;
use std::path::PathBuf;
use windows::core::HSTRING;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use wubi_ime_core::config::{Config, KEY};

/// Optional local `.mldict` path; this value is never stored in `Config`.
pub const BI_GLOSS_PATH: &str = "BiGlossPath";
/// Optional local P6 learning-state path; this value is never stored in
/// `Config` either.
pub const BI_LEARN_PATH: &str = "BiLearnPath";

fn read_dword(name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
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

fn read_string(name: &str) -> Option<String> {
    let key = HSTRING::from(KEY);
    let value = HSTRING::from(name);
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status.is_err() || size < 2 {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    let mut size = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer);
    let text = text.trim_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Base glossary path for the candidate popup. A configured `BiGlossPath`
/// wins; otherwise the per-user default under `%APPDATA%` is used. The path is
/// local only and is never sent anywhere.
pub fn bi_gloss_path() -> Option<PathBuf> {
    read_string(BI_GLOSS_PATH)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("APPDATA").map(|base| {
                PathBuf::from(base)
                    .join("WubiIME")
                    .join("bilingual")
                    .join("base.mldict")
            })
        })
}

/// Per-user default for the P6 learning record. `None` when Windows does not
/// report an `%APPDATA%`, so nothing is written to a guessed location.
fn default_bi_learn_path(appdata: Option<OsString>) -> Option<PathBuf> {
    appdata.map(|base| PathBuf::from(base).join("WubiIME").join("learning.json"))
}

/// A configured path wins over the default; a blank or absent value falls back
/// to it. The path is local only and is never sent anywhere.
fn configured_path(
    value: Option<String>,
    default: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(default)
}

/// State file for the local P6 learning record. A configured `BiLearnPath`
/// wins; otherwise `%APPDATA%\WubiIME\learning.json` is used.
pub fn bi_learn_path() -> Option<PathBuf> {
    configured_path(read_string(BI_LEARN_PATH), || {
        default_bi_learn_path(std::env::var_os("APPDATA"))
    })
}

/// The saved options; anything missing keeps its default.
pub fn load() -> Config {
    Config::from_values(read_dword)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn appdata() -> Option<String> {
        Some(r"C:\Users\me\AppData\Roaming".to_string())
    }

    #[test]
    fn learning_path_defaults_under_appdata_and_needs_it() {
        assert_eq!(
            default_bi_learn_path(appdata().map(OsString::from)),
            Some(PathBuf::from(
                r"C:\Users\me\AppData\Roaming\WubiIME\learning.json"
            ))
        );
        assert_eq!(
            default_bi_learn_path(None),
            None,
            "no %APPDATA% means no guessed state path"
        );
    }

    #[test]
    fn blank_learning_path_falls_back_and_a_local_path_wins() {
        let default = || default_bi_learn_path(appdata().map(OsString::from));
        let expected = default();
        assert_eq!(configured_path(None, default), expected);
        assert_eq!(configured_path(Some(String::new()), default), expected);

        let local = r"C:\tmp\wubi-learning.json";
        assert_eq!(
            configured_path(Some(local.to_string()), default),
            Some(PathBuf::from(local)),
            "a configured local path is read as-is"
        );
        assert_eq!(
            configured_path(Some(local.to_string()), || None),
            Some(PathBuf::from(local)),
            "a configured path does not depend on %APPDATA%"
        );
        assert_eq!(configured_path(None, || None), None);
    }
}
