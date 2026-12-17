//! Asynchronous recorder for the local P6 learning file.
//!
//! The TSF thread only enqueues a task; one background thread loads the state
//! from the configured path, records the word with [`LearningStore::record`]
//! (which saves atomically) and drops every error after tracing it. Neither
//! the queue nor the worker can panic, and nothing is enqueued while the
//! setting is off.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use wubi_lex::learning::{
    classify_app, is_excluded_app, AppCategory, LearningStore, RecordRequest, SourceType,
};

use crate::trace::trace;

/// Bounded queue: a busy background writer must never block typing, so a full
/// queue drops the oldest pending observations' new ones instead.
const QUEUE: usize = 64;

static SINK: OnceLock<SyncSender<LearnTask>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LearnTask {
    pub path: PathBuf,
    pub word: String,
    pub source: SourceType,
    pub now: i64,
    pub enabled: bool,
    pub app: AppCategory,
}

/// Build one task. A disabled setting or a blank word yields `None`, so no
/// queue or file is touched at all.
fn task(
    path: &Path,
    word: &str,
    source: SourceType,
    now: i64,
    enabled: bool,
    app: AppCategory,
) -> Option<LearnTask> {
    if !enabled || word.trim().is_empty() || app == AppCategory::Excluded {
        return None;
    }
    Some(LearnTask {
        path: path.to_path_buf(),
        word: word.to_string(),
        source,
        now,
        enabled,
        app,
    })
}

/// Basename of the foreground process, used only for coarse category matching
/// and the user's exclusion list. Never persisted, logged or sent anywhere.
fn foreground_process_name() -> Option<String> {
    unsafe {
        let window = GetForegroundWindow();
        if window.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        if result.is_err() || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        Some(
            path.rsplit(['\\', '/'])
                .next()
                .unwrap_or(&path)
                .to_string(),
        )
    }
}

fn foreground_app(excluded: &str) -> AppCategory {
    let Some(name) = foreground_process_name() else {
        return AppCategory::Unknown;
    };
    if is_excluded_app(&name, excluded) {
        AppCategory::Excluded
    } else {
        classify_app(&name)
    }
}

/// Enqueue without blocking. `false` means the task was dropped (queue full or
/// worker gone); the caller never waits for disk I/O.
fn enqueue(sender: &SyncSender<LearnTask>, task: LearnTask) -> bool {
    match sender.try_send(task) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            trace!("learning queue full; dropping a record");
            false
        }
        Err(TrySendError::Disconnected(_)) => {
            trace!("learning worker stopped; dropping a record");
            false
        }
    }
}

/// Production entry point: queue one successful commit. Never blocks and never
/// reports an error to the input path.
pub(crate) fn record(path: &Path, word: &str, source: SourceType, excluded: &str) {
    let app = foreground_app(excluded);
    let Some(task) = task(path, word, source, now_epoch(), true, app) else {
        return;
    };
    let sender = SINK.get_or_init(spawn_worker);
    enqueue(sender, task);
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Start the single worker lazily. A failed spawn still returns the sender, so
/// later `try_send` calls report `Disconnected` instead of panicking.
fn spawn_worker() -> SyncSender<LearnTask> {
    let (sender, receiver) = sync_channel(QUEUE);
    let spawned = std::thread::Builder::new()
        .name("wubi-learning".to_string())
        .spawn(move || worker(receiver));
    if let Err(error) = spawned {
        trace!("learning worker spawn -> {error}");
    }
    sender
}

fn worker(receiver: Receiver<LearnTask>) {
    while let Ok(task) = receiver.recv() {
        apply(&task);
    }
}

/// One task: read the current state (a missing file is empty), then record and
/// save atomically. Every failure is traced and the worker keeps running.
fn apply(task: &LearnTask) {
    if !task.enabled {
        return;
    }
    let store = LearningStore::new(&task.path);
    if let Err(error) = store.load_or_recover() {
        trace!(
            "learning load {} -> {error}",
            store.path().display()
        );
        return;
    }
    let outcome = store.record(RecordRequest {
        word: &task.word,
        source: task.source,
        app: task.app,
        now: task.now,
        enabled: task.enabled,
        password: false,
    });
    if let Err(error) = outcome {
        trace!(
            "learning record {} -> {error}",
            store.path().display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_path(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/learning-sink-tests");
        fs::create_dir_all(&dir).expect("create test dir");
        dir.join(format!(
            "{name}-{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn cleanup(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(wubi_lex::learning::LearningStore::new(path).backup_path());
    }

    #[test]
    fn disabled_and_blank_commits_produce_no_task() {
        let path = PathBuf::from("unused.json");
        assert!(task(&path, "中国", SourceType::Candidate, 1, false, AppCategory::Other).is_none());
        assert!(task(&path, " \t\n", SourceType::Candidate, 1, true, AppCategory::Other).is_none());
        assert!(
            task(&path, "中国", SourceType::Candidate, 1, true, AppCategory::Excluded).is_none(),
            "an excluded application never enqueues a record"
        );
        let task = task(&path, "中国", SourceType::Candidate, 7, true, AppCategory::Other).expect("task");
        assert_eq!(task.path, path);
        assert_eq!(task.word, "中国");
        assert_eq!(task.source, SourceType::Candidate);
        assert_eq!(task.now, 7);
        assert_eq!(task.app, AppCategory::Other);
        assert!(task.enabled);
    }

    #[test]
    fn a_full_queue_drops_instead_of_blocking() {
        let (sender, receiver) = sync_channel(1);
        let path = PathBuf::from("unused.json");
        assert!(enqueue(
            &sender,
            task(&path, "甲", SourceType::Candidate, 1, true, AppCategory::Other).unwrap()
        ));
        assert!(
            !enqueue(
                &sender,
                task(&path, "乙", SourceType::Candidate, 2, true, AppCategory::Other).unwrap()
            ),
            "a full queue must report the drop without waiting"
        );
        assert_eq!(receiver.try_recv().expect("queued task").word, "甲");
    }

    #[test]
    fn worker_reads_then_records_and_list_sees_the_saved_words() {
        let path = temp_path("worker");
        let (sender, receiver) = sync_channel(4);
        let worker = std::thread::spawn(move || worker(receiver));
        assert!(enqueue(
            &sender,
            task(&path, "中国", SourceType::Candidate, 100, true, AppCategory::Other).unwrap()
        ));
        assert!(enqueue(
            &sender,
            task(&path, "工作", SourceType::Gloss, 200, true, AppCategory::Other).unwrap()
        ));
        // Disabled tasks are never enqueued by the production path.
        assert!(task(&path, "密码", SourceType::Candidate, 300, false, AppCategory::Other).is_none());
        drop(sender);
        worker.join().expect("worker exits after disconnect");

        let entries = LearningStore::new(&path)
            .list("", wubi_lex::learning::SortOrder::Word)
            .expect("list saved words");
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.word.as_str(), entry.last_source, entry.count))
                .collect::<Vec<_>>(),
            [
                ("中国", SourceType::Candidate, 1),
                ("工作", SourceType::Gloss, 1)
            ]
        );
        cleanup(&path);
    }

    #[test]
    fn a_corrupt_file_is_traced_and_left_untouched() {
        let path = temp_path("corrupt");
        fs::write(&path, b"broken").expect("write corrupt state");
        let before = fs::read(&path).expect("read corrupt state");
        let corrupted = task(&path, "中国", SourceType::Candidate, 1, true, AppCategory::Other).unwrap();
        apply(&corrupted);
        assert_eq!(fs::read(&path).expect("state still there"), before);
        cleanup(&path);
    }
}
