//! Process-wide YAML code-table loading for the text service, plus the
//! mixed-input data read from the local Microsoft Pinyin lexicon.
//!
//! The key path only clones the current snapshot. User-table polling and
//! mixed-input loading run on one background worker and replace the paired
//! `(lexicon, mix)` snapshot atomically when new data is ready.

use crate::trace::trace;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wubi_ime_core::Mix;
use wubi_lex::user_table_store::{UserTableCache, UserTableStore};
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

const USER_TABLE_POLL: Duration = Duration::from_secs(1);

/// The Microsoft Pinyin lexicon. It is read in place and never shipped.
const PINYIN_FILE: &str = r"InputMethod\CHS\ChsPinyin.lex";

struct LiveSnapshot {
    lex: Arc<Lexicon>,
    mix: Option<Arc<Mix>>,
    /// Monotonic identifier for this paired snapshot; prevents allocator
    /// address reuse from making a stale association index look current.
    generation: u64,
}

struct WorkerState {
    cache: Option<UserTableCache>,
    store: UserTableStore,
    last_poll: Instant,
    running: bool,
    want_poll: bool,
    want_mix: bool,
    /// A warm-up request is queued or being served; repeated Activate calls
    /// must not queue another full load.
    mix_pending: bool,
    /// Set when local mixed-input data is not needed (service handles queries
    /// or the option is off); an in-flight load must not publish a Mix after
    /// this is set.
    suppress_mix: bool,
}

struct Runtime {
    live: Mutex<LiveSnapshot>,
    worker: Mutex<WorkerState>,
    pinyin_path: PathBuf,
}

static RUNTIME: OnceLock<Result<Arc<Runtime>, String>> = OnceLock::new();

impl LiveSnapshot {
    fn pair(&self) -> (Arc<Lexicon>, Option<Arc<Mix>>) {
        (self.lex.clone(), self.mix.clone())
    }

    fn pair_with_generation(&self) -> (Arc<Lexicon>, Option<Arc<Mix>>, u64) {
        (self.lex.clone(), self.mix.clone(), self.generation)
    }
}

impl Runtime {
    fn new(cache: UserTableCache, store: UserTableStore, pinyin_path: PathBuf) -> Self {
        let lex = cache.lexicon();
        Self {
            live: Mutex::new(LiveSnapshot {
                lex,
                mix: None,
                generation: 0,
            }),
            worker: Mutex::new(WorkerState {
                cache: Some(cache),
                store,
                last_poll: Instant::now(),
                running: false,
                want_poll: false,
                want_mix: false,
                mix_pending: false,
                suppress_mix: false,
            }),
            pinyin_path,
        }
    }

    fn current(&self) -> (Arc<Lexicon>, Option<Arc<Mix>>) {
        self.live
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pair()
    }

    fn current_with_generation(&self) -> (Arc<Lexicon>, Option<Arc<Mix>>, u64) {
        self.live
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pair_with_generation()
    }

    /// Schedule a user-table poll at most once per interval. The caller never
    /// reads or decodes the user table; a background worker does that.
    fn request_poll(self: &Arc<Self>) {
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if worker.last_poll.elapsed() < USER_TABLE_POLL {
            return;
        }
        worker.last_poll = Instant::now();
        worker.want_poll = true;
        kick_worker_locked(self, &mut worker);
    }

    /// Start loading mixed-input data in the background once. The ready
    /// snapshot is published only after the whole mix has been built.
    fn warm_mix(self: &Arc<Self>) {
        if self
            .live
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mix
            .is_some()
        {
            return;
        }
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if worker.mix_pending {
            return;
        }
        worker.suppress_mix = false;
        worker.mix_pending = true;
        worker.want_mix = true;
        kick_worker_locked(self, &mut worker);
    }

    /// Drop the local mixed-input snapshot when it is not required (the
    /// service handles mixed queries, or both pinyin mix and association are
    /// off). Existing pools keep their own Arc until they are replaced.
    fn release_mix(&self) {
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        worker.want_mix = false;
        worker.mix_pending = false;
        worker.suppress_mix = true;
        if live.mix.take().is_some() {
            live.generation = live.generation.wrapping_add(1);
            trace!("local mix released");
        }
    }

    fn load_mix_for(&self, lex: &Lexicon) -> Option<Arc<Mix>> {
        let started = Instant::now();
        let pinyin = match PinyinLexicon::open(&self.pinyin_path) {
            Ok(pinyin) => pinyin,
            Err(error) => {
                trace!("pinyin {} -> {error}", self.pinyin_path.display());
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

    fn run_worker(self: &Arc<Self>) {
        loop {
            let (want_poll, want_mix, mut cache, store) = {
                let mut worker = self
                    .worker
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if !worker.want_poll && !worker.want_mix {
                    worker.running = false;
                    return;
                }
                let want_poll = std::mem::take(&mut worker.want_poll);
                let want_mix = std::mem::take(&mut worker.want_mix);
                let cache = worker
                    .cache
                    .take()
                    .expect("lexicon worker cache must be present");
                (want_poll, want_mix, cache, worker.store.clone())
            };

            let current_mix = self
                .live
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .mix
                .clone();
            let mut changed = false;
            if want_poll {
                match cache.refresh(&store) {
                    Ok(true) => changed = true,
                    Ok(false) => {}
                    Err(error) => {
                        trace!("user table {} -> {error}", store.path().display());
                    }
                }
            }

            let lex = cache.lexicon();
            let rebuild_mix = want_mix || (changed && current_mix.is_some());
            let next_mix = if rebuild_mix {
                self.load_mix_for(&lex)
            } else {
                current_mix.clone()
            };
            let mix_changed = match (&current_mix, &next_mix) {
                (None, None) => false,
                (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
                _ => true,
            };
            let mut live = self
                .live
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut worker = self
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let publish_mix = !worker.suppress_mix;
            let effective_mix_changed = publish_mix && mix_changed;
            if changed || effective_mix_changed {
                live.lex = lex;
                if publish_mix {
                    live.mix = next_mix;
                }
                live.generation = live.generation.wrapping_add(1);
                trace!(
                    "lexicon snapshot updated (user table changed={changed}, mix ready={})",
                    live.mix.is_some()
                );
            }
            worker.cache = Some(cache);
            if want_mix {
                worker.mix_pending = false;
            }
        }
    }
}

fn kick_worker_locked(runtime: &Arc<Runtime>, worker: &mut WorkerState) {
    if worker.running || (!worker.want_poll && !worker.want_mix) {
        return;
    }
    worker.running = true;
    let thread_runtime = Arc::clone(runtime);
    if let Err(error) = std::thread::Builder::new()
        .name("wubi-lexicon".into())
        .spawn(move || thread_runtime.run_worker())
    {
        worker.running = false;
        if worker.want_mix {
            worker.want_mix = false;
            worker.mix_pending = false;
        }
        trace!("lexicon worker spawn -> {error}");
    }
}

fn runtime() -> Result<Arc<Runtime>, String> {
    RUNTIME
        .get_or_init(load_runtime)
        .as_ref()
        .map(Arc::clone)
        .map_err(Clone::clone)
}

/// Return the loaded lexicon, attempting the one-time load on first use.
pub fn lexicon() -> Result<Arc<Lexicon>, String> {
    Ok(runtime()?.current().0)
}

/// Return the current paired `(lexicon, mix)` snapshot and its generation
/// without performing disk or Pinyin work on the caller's thread. A bounded
/// background poll is scheduled when the user-table poll interval has elapsed.
pub fn snapshot() -> Result<(Arc<Lexicon>, Option<Arc<Mix>>, u64), String> {
    let runtime = runtime()?;
    runtime.request_poll();
    Ok(runtime.current_with_generation())
}

/// Start loading the mixed-input data on a background thread, so the first key
/// press does not wait for it. Repeated calls while loading are no-ops.
pub fn warm_mix() {
    if let Ok(runtime) = runtime() {
        runtime.warm_mix();
    }
}

/// Release the local mixed-input snapshot when the lexicon service handles
/// mixed queries or mixed input is disabled. The editable code table stays
/// loaded for key routing and fallback.
pub fn release_mix() {
    if let Ok(runtime) = runtime() {
        runtime.release_mix();
    }
}

fn pinyin_path() -> PathBuf {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(windir).join(PINYIN_FILE)
}

fn load_runtime() -> Result<Arc<Runtime>, String> {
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
    Ok(Arc::new(Runtime::new(cache, store, pinyin_path())))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "wubi-tsf-lexicon-{tag}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn runtime_with_overlay(temp: &Temp) -> (Arc<Runtime>, UserTableStore) {
        let store_path = temp.0.join("WubiIME").join("user_dict.yaml");
        fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        let store = UserTableStore::new(store_path);
        let base = Arc::new(Lexicon::from_yaml("a: [工, 式]\n").unwrap());
        let mut cache = UserTableCache::new(base);
        assert!(!cache.refresh(&store).unwrap());
        let runtime = Arc::new(Runtime::new(
            cache,
            store.clone(),
            temp.0.join("missing-pinyin.lex"),
        ));
        (runtime, store)
    }

    fn wait_until_idle(runtime: &Arc<Runtime>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let idle = {
                let worker = runtime
                    .worker
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                !worker.running
                    && !worker.want_poll
                    && !worker.want_mix
                    && !worker.mix_pending
            };
            if idle {
                return;
            }
            assert!(Instant::now() < deadline, "lexicon worker did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn make_poll_due(runtime: &Arc<Runtime>) {
        let mut worker = runtime
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        worker.last_poll = Instant::now()
            .checked_sub(USER_TABLE_POLL + Duration::from_millis(1))
            .expect("monotonic clock has enough history");
    }

    #[test]
    fn background_poll_publishes_user_overlay_and_keeps_old_snapshot_on_bad_update() {
        let temp = Temp::new("refresh");
        let (runtime, store) = runtime_with_overlay(&temp);
        assert_eq!(runtime.current().0.lookup("a")[0].word, "工");

        let mut snapshot = store.load().unwrap();
        snapshot.table.delete("a", "工").unwrap();
        snapshot.table.add("a", "新").unwrap();
        snapshot.table.set_order("a", vec!["新".into()]).unwrap();
        store.save(&mut snapshot).unwrap();

        make_poll_due(&runtime);
        runtime.request_poll();
        wait_until_idle(&runtime);
        let (lex, mix) = runtime.current();
        assert_eq!(lex.lookup("a")[0].word, "新");
        assert!(mix.is_none());
        let good = lex;

        fs::write(store.path(), "broken update").unwrap();
        make_poll_due(&runtime);
        runtime.request_poll();
        wait_until_idle(&runtime);
        let (lex, mix) = runtime.current();
        assert!(
            Arc::ptr_eq(&lex, &good),
            "a failed refresh must leave the last valid snapshot published"
        );
        assert!(mix.is_none());
    }

    #[test]
    fn user_table_poll_keeps_the_loaded_mix_snapshot() {
        let temp = Temp::new("poll-mix");
        let (runtime, _store) = runtime_with_overlay(&temp);
        let lex = runtime.current().0.clone();
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你")]),
            codes: ReverseIndex::new(&lex),
        });
        runtime.live.lock().unwrap().mix = Some(mix.clone());

        make_poll_due(&runtime);
        runtime.request_poll();
        wait_until_idle(&runtime);
        let (_, current) = runtime.current();
        assert!(
            current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &mix)),
            "a no-change user-table poll must keep the loaded mix"
        );
    }

    #[test]
    fn release_mix_drops_local_data_and_advances_generation() {
        let temp = Temp::new("release-mix");
        let (runtime, _store) = runtime_with_overlay(&temp);
        let lex = runtime.current().0.clone();
        let mix = Arc::new(Mix {
            pinyin: PinyinLexicon::from_words(&[("ni", "你")]),
            codes: ReverseIndex::new(&lex),
        });
        {
            let mut live = runtime.live.lock().unwrap();
            live.mix = Some(Arc::clone(&mix));
            live.generation = 3;
        }
        runtime.release_mix();
        let (_, current, generation) = runtime.current_with_generation();
        assert!(current.is_none());
        assert!(generation > 3);
        assert!(runtime.worker.lock().unwrap().suppress_mix);
        // A later explicit warm clears suppression again.
        runtime.warm_mix();
        assert!(!runtime.worker.lock().unwrap().suppress_mix);
    }

    #[test]
    fn warm_mix_failure_leaves_lexicon_and_allows_a_later_attempt() {
        let temp = Temp::new("mix");
        let (runtime, _store) = runtime_with_overlay(&temp);
        let before = runtime.current().0;
        runtime.warm_mix();
        wait_until_idle(&runtime);
        let (lex, mix) = runtime.current();
        assert!(Arc::ptr_eq(&lex, &before));
        assert!(mix.is_none());
        assert!(
            !runtime
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .mix_pending
        );

        runtime.warm_mix();
        wait_until_idle(&runtime);
        assert!(runtime.current().1.is_none());
    }
}
