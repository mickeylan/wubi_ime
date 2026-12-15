//! Process-wide YAML code-table loading for the text service, plus the
//! mixed-input data read from the local Microsoft Pinyin lexicon.

use crate::trace::trace;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wubi_ime_core::Mix;
use wubi_lex::user_table_store::{UserTableCache, UserTableStore};
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

struct Tables {
    cache: UserTableCache,
    store: UserTableStore,
    last_poll: Option<Instant>,
}

static TABLES: OnceLock<Result<Mutex<Tables>, String>> = OnceLock::new();
static MIX: OnceLock<Mutex<Option<Arc<Mix>>>> = OnceLock::new();
const USER_TABLE_POLL: Duration = Duration::from_secs(1);

/// The Microsoft Pinyin lexicon. It is read in place and never shipped.
const PINYIN_FILE: &str = r"InputMethod\CHS\ChsPinyin.lex";

/// Return the loaded lexicon, attempting the one-time load on first use.
pub fn lexicon() -> Result<Arc<Lexicon>, String> {
    let tables = TABLES
        .get_or_init(load_tables)
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(tables
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cache
        .lexicon())
}

/// Poll the user overlay at a bounded rate. A bad update leaves the cache and
/// its Arc untouched. Callers only use the returned Arc between compositions.
pub fn refresh_user_table() -> Result<Arc<Lexicon>, String> {
    let tables = TABLES
        .get_or_init(load_tables)
        .as_ref()
        .map_err(Clone::clone)?;
    let mut tables = tables.lock().unwrap_or_else(|e| e.into_inner());
    if tables
        .last_poll
        .is_some_and(|at| at.elapsed() < USER_TABLE_POLL)
    {
        return Ok(tables.cache.lexicon());
    }
    tables.last_poll = Some(Instant::now());
    let store = tables.store.clone();
    match tables.cache.refresh(&store) {
        Ok(true) => {
            let lex = tables.cache.lexicon();
            drop(tables);
            // Reverse lookup must describe the same overlay as direct lookup.
            if let Some(mix) = load_mix_for(&lex) {
                *MIX.get_or_init(|| Mutex::new(None))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(mix);
            }
            Ok(lex)
        }
        Ok(false) => Ok(tables.cache.lexicon()),
        Err(error) => {
            trace!("user table {} -> {error}", tables.store.path().display());
            Ok(tables.cache.lexicon())
        }
    }
}

/// Mixed-input data if it has finished loading; `None` while loading or
/// when the Pinyin lexicon is missing.
pub fn mix_if_ready() -> Option<Arc<Mix>> {
    MIX.get()
        .and_then(|mix| mix.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

/// Start loading the mixed-input data on a background thread (about half a
/// second), so the first key press does not wait for it.
pub fn warm_mix() {
    let mix = MIX.get_or_init(|| Mutex::new(None));
    if mix.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        let _ = std::thread::Builder::new()
            .name("wubi-pinyin".into())
            .spawn(|| {
                let loaded = lexicon().ok().and_then(|lex| load_mix_for(&lex));
                let mut slot = MIX
                    .get_or_init(|| Mutex::new(None))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = loaded;
                }
            });
    }
}

fn load_mix_for(lex: &Lexicon) -> Option<Arc<Mix>> {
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
    let codes = ReverseIndex::new(lex);
    trace!(
        "pinyin words={} codes={} in {:?}",
        pinyin.len(),
        codes.len(),
        started.elapsed()
    );
    Some(Arc::new(Mix { pinyin, codes }))
}

fn load_tables() -> Result<Mutex<Tables>, String> {
    let base = load_base()?;
    let appdata = std::env::var_os("APPDATA").ok_or_else(|| "APPDATA is not set".to_string())?;
    let store = UserTableStore::new(
        PathBuf::from(appdata)
            .join("WubiIME")
            .join("user_dict.yaml"),
    );
    let mut cache = UserTableCache::new(base);
    // Missing is an empty overlay; malformed data must not prevent the system table loading.
    if let Err(error) = cache.refresh(&store) {
        trace!("user table {} -> {error}", store.path().display());
    }
    Ok(Mutex::new(Tables {
        cache,
        store,
        last_poll: Some(Instant::now()),
    }))
}

fn load_base() -> Result<Arc<Lexicon>, String> {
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
