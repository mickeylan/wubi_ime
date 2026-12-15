//! Process-wide YAML code-table loading for the text service, plus the
//! mixed-input data read from the local Microsoft Pinyin lexicon.

use crate::trace::trace;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use wubi_ime_core::Mix;
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

static LEXICON: OnceLock<Result<Arc<Lexicon>, String>> = OnceLock::new();
static MIX: OnceLock<Option<Arc<Mix>>> = OnceLock::new();

/// The Microsoft Pinyin lexicon. It is read in place and never shipped.
const PINYIN_FILE: &str = r"InputMethod\CHS\ChsPinyin.lex";

/// Return the loaded lexicon, attempting the one-time load on first use.
pub fn lexicon() -> Result<Arc<Lexicon>, String> {
    LEXICON.get_or_init(load).clone()
}

/// Mixed-input data if it has finished loading; `None` while loading or
/// when the Pinyin lexicon is missing.
pub fn mix_if_ready() -> Option<Arc<Mix>> {
    MIX.get().cloned().flatten()
}

/// Start loading the mixed-input data on a background thread (about half a
/// second), so the first key press does not wait for it.
pub fn warm_mix() {
    if MIX.get().is_none() {
        let _ = std::thread::Builder::new()
            .name("wubi-pinyin".into())
            .spawn(|| {
                MIX.get_or_init(load_mix);
            });
    }
}

fn load_mix() -> Option<Arc<Mix>> {
    let lex = lexicon().ok()?;
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
    let path = PathBuf::from(windir).join(PINYIN_FILE);
    let started = std::time::Instant::now();
    let pinyin = match PinyinLexicon::open(&path) {
        Ok(pinyin) => pinyin,
        Err(error) => {
            trace!("pinyin {} -> {error}", path.display());
            return None;
        }
    };
    let codes = ReverseIndex::new(&lex);
    trace!(
        "pinyin words={} codes={} in {:?}",
        pinyin.len(),
        codes.len(),
        started.elapsed()
    );
    Some(Arc::new(Mix { pinyin, codes }))
}

fn load() -> Result<Arc<Lexicon>, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["WUBI_YAML", "WUBI_TABLE"] {
        if let Ok(value) = std::env::var(var) {
            if !value.is_empty() {
                candidates.push(PathBuf::from(value));
            }
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = dll_dir() {
        dirs.push(dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("data"));
        dirs.push(cwd);
    }
    for dir in dirs {
        candidates.push(dir.join("wubi.yaml"));
        candidates.push(dir.join("wubi.yml"));
    }
    for path in &candidates {
        if path.is_file() {
            return match Lexicon::open_yaml(path) {
                Ok(lex) => Ok(Arc::new(lex)),
                Err(e) => Err(format!("failed to load {}: {e}", path.display())),
            };
        }
    }
    Err(format!(
        "no YAML code table found (set WUBI_YAML or place wubi.yaml next to wubi_tsf.dll; tried {})",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Directory containing this DLL (so an installed wubi_tsf.dll finds the
/// wubi.yaml copied next to it, independent of the host process directory).
pub(crate) fn dll_dir() -> Option<PathBuf> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    // GetModuleFileNameW(None) would name the host executable, so look up the
    // module that contains this function instead.
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(dll_dir as *const u16),
            &mut module,
        )
        .ok()?;
    }
    let mut buf = vec![0u16; 4096];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len]);
    PathBuf::from(path).parent().map(|p| p.to_path_buf())
}
