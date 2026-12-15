//! Process-wide YAML code-table loading for the text service.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use wubi_lex::Lexicon;

static LEXICON: OnceLock<Result<Arc<Lexicon>, String>> = OnceLock::new();

/// Return the loaded lexicon, attempting the one-time load on first use.
pub fn lexicon() -> Result<Arc<Lexicon>, String> {
    LEXICON.get_or_init(load).clone()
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
fn dll_dir() -> Option<PathBuf> {
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    let mut buf = vec![0u16; 4096];
    let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len]);
    PathBuf::from(path).parent().map(|p| p.to_path_buf())
}
