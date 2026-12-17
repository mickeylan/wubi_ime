//! Background import jobs for building or copying `.mldict` files.
//!
//! A job runs entirely on its own worker thread. The worker streams the source
//! in bounded chunks, parses or validates it there, and commits through
//! [`DictionaryFile`] (validate, temporary file, read-back, backup, atomic
//! replacement). The caller thread only spawns the job, polls progress events
//! and may request cancellation; it never parses or writes the dictionary.
//!
//! TSV, CSV and TXT sources are parsed into a [`Dictionary`] and serialized on
//! the worker. An already compiled `.mldict` source is copied byte for byte;
//! the writer validates that image before it inspects or touches the target,
//! so a compiled import reports `Reading` then `Committing` and has no
//! separate `Parsing`/`Writing` stage. A malformed compiled image therefore
//! fails at `Committing`, not `Parsing`.
//!
//! # Cancellation latency
//!
//! Cancellation is cooperative and pre-commit. It is checked before the job
//! starts, before every read chunk (at most one 256 KiB read of extra work),
//! after reading, after text parsing, after serialization, and again inside
//! [`DictionaryFile::write_image_with_cancel`] before the target is inspected,
//! after the temporary file is validated, and immediately before the atomic
//! rename.
//!
//! The parsers and the writer's image validation are **not** instrumented per
//! row. A cancel issued while one of them is running is observed only when the
//! call returns, so the worst-case latency is one full parse or one full image
//! validation, not one chunk. Reading is the only stage with incremental byte
//! progress; parsing, serialization and the durable commit are single calls
//! with stage transitions around them.
//!
//! Once the atomic rename has succeeded the job reports
//! [`ImportOutcome::Finished`]; a later cancel cannot roll it back. A cancel
//! observed before the rename leaves the target bytes unchanged and drops the
//! writer's temporary and lock files. The writer may have refreshed
//! `<target>.bak` with a copy of the previous target bytes in the small window
//! between writing the backup and the final cancellation check; the target
//! itself is not modified in that case.
//!
//! No global state is shared between jobs: each job owns its event channel and
//! its cancellation flag (or a caller-supplied flag via
//! [`ImportJob::spawn_with_cancel`]).

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvError, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::mldict::{Dictionary, Metadata, MldictError, MAX_FILE_BYTES, MAX_TSV_BYTES};
use crate::mldict_store::{DictionaryFile, StoreError, UpdateReport, WriteMode};

/// Read granularity used by the worker.
const READ_CHUNK_BYTES: usize = 256 * 1024;

/// Source formats accepted by the background importer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportFormat {
    /// Eight-column TSV with the fixed header.
    Tsv,
    /// Eight-column CSV with the fixed header.
    Csv,
    /// Header-less 2–5 column tab-separated text.
    Txt,
    /// An already compiled `.mldict` v1 image.
    Mldict,
}

impl ImportFormat {
    /// Detect the format from the source path extension.
    ///
    /// Matching is ASCII case-insensitive; anything else returns `None`.
    pub fn from_path(path: impl AsRef<Path>) -> Option<Self> {
        let extension = path.as_ref().extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("tsv") {
            Some(Self::Tsv)
        } else if extension.eq_ignore_ascii_case("csv") {
            Some(Self::Csv)
        } else if extension.eq_ignore_ascii_case("txt") {
            Some(Self::Txt)
        } else if extension.eq_ignore_ascii_case("mldict") {
            Some(Self::Mldict)
        } else {
            None
        }
    }

    /// Stable name for logs and events.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tsv => "tsv",
            Self::Csv => "csv",
            Self::Txt => "txt",
            Self::Mldict => "mldict",
        }
    }

    /// True for an already compiled container that is copied, not parsed from
    /// text.
    pub fn is_compiled(self) -> bool {
        matches!(self, Self::Mldict)
    }
}

/// One import request.
#[derive(Clone, Debug)]
pub struct ImportRequest {
    pub source: PathBuf,
    pub target: PathBuf,
    pub format: ImportFormat,
    /// `Create` requires an absent target; `Update` requires a valid existing
    /// `.mldict` and asks the writer to keep a backup.
    pub mode: WriteMode,
    /// Required for TSV/CSV/TXT. Ignored for `.mldict` sources, whose metadata
    /// is already inside the container.
    pub metadata: Option<Metadata>,
}

impl ImportRequest {
    pub fn new(
        source: impl Into<PathBuf>,
        target: impl Into<PathBuf>,
        format: ImportFormat,
        mode: WriteMode,
        metadata: Option<Metadata>,
    ) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            format,
            mode,
            metadata,
        }
    }

    /// Build a request by detecting the format from the source extension.
    pub fn detect(
        source: impl Into<PathBuf>,
        target: impl Into<PathBuf>,
        mode: WriteMode,
        metadata: Option<Metadata>,
    ) -> Result<Self, ImportError> {
        let source = source.into();
        let format = ImportFormat::from_path(&source)
            .ok_or_else(|| ImportError::UnknownFormat(source.clone()))?;
        Ok(Self::new(source, target, format, mode, metadata))
    }

    fn validate(&self) -> Result<(), ImportError> {
        if self.source == self.target {
            return Err(ImportError::SourceEqualsTarget(self.source.clone()));
        }
        if !self.format.is_compiled() && self.metadata.is_none() {
            return Err(ImportError::MetadataRequired(self.format));
        }
        Ok(())
    }
}

/// A request that cannot be turned into a job at all.
///
/// Runtime problems (unreadable source, malformed input, commit failure) are
/// reported through [`ImportEvent`]/[`ImportOutcome`] instead.
#[derive(Debug)]
pub enum ImportError {
    UnknownFormat(PathBuf),
    MetadataRequired(ImportFormat),
    SourceEqualsTarget(PathBuf),
    Thread(std::io::Error),
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat(path) => write!(
                formatter,
                "cannot detect an import format from {} (expected .tsv, .csv, .txt or .mldict)",
                path.display()
            ),
            Self::MetadataRequired(format) => write!(
                formatter,
                "metadata (source, license) is required for a {} import",
                format.name()
            ),
            Self::SourceEqualsTarget(path) => write!(
                formatter,
                "import source and target are the same path: {}",
                path.display()
            ),
            Self::Thread(error) => write!(formatter, "could not start the import worker: {error}"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread(error) => Some(error),
            _ => None,
        }
    }
}

/// Where a job currently is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportStage {
    /// Stream the source into memory in bounded chunks.
    Reading,
    /// Parse TSV/CSV/TXT text into a dictionary.
    Parsing,
    /// Serialize and validate the new container in memory.
    Writing,
    /// Write a temporary file, validate it, back up the old target and
    /// atomically replace it.
    Committing,
}

impl ImportStage {
    pub fn name(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Parsing => "parsing",
            Self::Writing => "writing",
            Self::Committing => "committing",
        }
    }
}

/// A progress sample.
///
/// `bytes` counts source bytes read so far. Only [`ImportStage::Reading`] is
/// incremental; later stages repeat the final source size once when the stage
/// starts. The byte counts are not entry counts and do not imply per-row
/// cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportProgress {
    pub stage: ImportStage,
    pub bytes: u64,
    pub bytes_total: Option<u64>,
}

/// A successful import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSummary {
    pub source: PathBuf,
    pub target: PathBuf,
    pub format: ImportFormat,
    /// Source bytes read by the worker.
    pub bytes_read: u64,
    /// Entries in the committed target (from the writer's validation).
    pub entries: usize,
    /// Senses in the committed target.
    pub senses: usize,
    /// Create/update kind, previous version and backup path.
    pub update: UpdateReport,
}

/// A runtime failure, tagged with the stage that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportFailure {
    pub stage: ImportStage,
    pub message: String,
}

/// Events sent from the worker to the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportEvent {
    Progress(ImportProgress),
    Finished(ImportSummary),
    Failed(ImportFailure),
    /// The job stopped before committing. The stage is the last checkpoint
    /// reached; it is not a claim that every row before it was processed.
    Cancelled(ImportStage),
}

/// Terminal result of a job.
///
/// `Cancelled(stage)` mirrors [`ImportEvent::Cancelled`]. `Panicked` means the
/// worker thread unwound; the channel then closes without a terminal event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    Finished(ImportSummary),
    Failed(ImportFailure),
    Cancelled(ImportStage),
    Panicked(String),
}

/// Handle for one background import.
///
/// Dropping an unfinished job requests cancellation and waits for the worker
/// to reach its next checkpoint. Parsing and image validation are monolithic,
/// so this wait can last as long as one parse; call [`ImportJob::wait`] in
/// normal shutdown paths instead of relying on `Drop`.
#[derive(Debug)]
pub struct ImportJob {
    cancel: Arc<AtomicBool>,
    receiver: Receiver<ImportEvent>,
    join: Option<JoinHandle<ImportOutcome>>,
}

impl ImportJob {
    /// Start a job with its own cancellation flag.
    pub fn spawn(request: ImportRequest) -> Result<Self, ImportError> {
        Self::spawn_with_cancel(request, Arc::new(AtomicBool::new(false)))
    }

    /// Start a job that also observes a caller-owned cancellation flag.
    ///
    /// This lets a host cancel a whole group of jobs with one flag without
    /// introducing any process-global state. The job still returns its own
    /// [`ImportJob::cancel`] handle.
    pub fn spawn_with_cancel(
        request: ImportRequest,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, ImportError> {
        request.validate()?;
        let (sender, receiver) = mpsc::channel();
        let worker_cancel = Arc::clone(&cancel);
        let join = thread::Builder::new()
            .name("mldict-import".to_string())
            .spawn(move || run(request, worker_cancel, sender))
            .map_err(ImportError::Thread)?;
        Ok(Self {
            cancel,
            receiver,
            join: Some(join),
        })
    }

    /// Request cancellation. The worker stops at its next checkpoint.
    ///
    /// A cancel that arrives after the last pre-commit checkpoint cannot stop
    /// the atomic rename; that job still reports [`ImportOutcome::Finished`].
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Events sent so far. The channel stays open until the worker finishes.
    pub fn receiver(&self) -> &Receiver<ImportEvent> {
        &self.receiver
    }

    pub fn try_recv(&self) -> Result<ImportEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn recv(&self) -> Result<ImportEvent, RecvError> {
        self.receiver.recv()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<ImportEvent, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    /// Join the worker and return its terminal result.
    pub fn wait(mut self) -> ImportOutcome {
        match self.join.take() {
            Some(handle) => join_outcome(handle),
            None => ImportOutcome::Panicked("import job was already joined".to_string()),
        }
    }
}

impl Drop for ImportJob {
    fn drop(&mut self) {
        self.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

enum JobError {
    Cancelled(ImportStage),
    Failed(ImportFailure),
}

enum ReadError {
    Cancelled,
    TooLarge { size: u64, limit: u64 },
    NotRegularFile,
    Io(std::io::Error),
}

fn run(
    request: ImportRequest,
    cancel: Arc<AtomicBool>,
    sender: Sender<ImportEvent>,
) -> ImportOutcome {
    match import(&request, cancel.as_ref(), &sender) {
        Ok(summary) => {
            let _ = sender.send(ImportEvent::Finished(summary.clone()));
            ImportOutcome::Finished(summary)
        }
        Err(JobError::Cancelled(stage)) => {
            let _ = sender.send(ImportEvent::Cancelled(stage));
            ImportOutcome::Cancelled(stage)
        }
        Err(JobError::Failed(failure)) => {
            let _ = sender.send(ImportEvent::Failed(failure.clone()));
            ImportOutcome::Failed(failure)
        }
    }
}

fn import(
    request: &ImportRequest,
    cancel: &AtomicBool,
    sender: &Sender<ImportEvent>,
) -> Result<ImportSummary, JobError> {
    check_cancel(cancel, ImportStage::Reading)?;

    let limit = if request.format.is_compiled() {
        MAX_FILE_BYTES
    } else {
        MAX_TSV_BYTES as u64
    };
    let bytes = read_streaming(&request.source, limit, cancel, |bytes, total| {
        send_progress(sender, ImportStage::Reading, bytes, total);
    })
    .map_err(|error| read_failure(&request.source, error))?;
    let bytes_read = bytes.len() as u64;

    let image = match request.format {
        ImportFormat::Mldict => {
            // The writer validates this image before inspecting the target.
            check_cancel(cancel, ImportStage::Committing)?;
            send_progress(sender, ImportStage::Committing, bytes_read, Some(bytes_read));
            bytes
        }
        format => {
            check_cancel(cancel, ImportStage::Parsing)?;
            send_progress(sender, ImportStage::Parsing, bytes_read, Some(bytes_read));
            let metadata = request.metadata.clone().ok_or_else(|| {
                failure(
                    ImportStage::Parsing,
                    ImportError::MetadataRequired(format),
                )
            })?;
            let dictionary = parse_text(format, &bytes, metadata)
                .map_err(|error| failure(ImportStage::Parsing, error))?;

            check_cancel(cancel, ImportStage::Writing)?;
            send_progress(sender, ImportStage::Writing, bytes_read, Some(bytes_read));
            let image = dictionary
                .to_bytes()
                .map_err(|error| failure(ImportStage::Writing, error))?;

            check_cancel(cancel, ImportStage::Committing)?;
            send_progress(sender, ImportStage::Committing, bytes_read, Some(bytes_read));
            image
        }
    };

    let file = DictionaryFile::new(&request.target)
        .map_err(|error| failure(ImportStage::Committing, error))?;
    let update = file
        .write_image_with_cancel(&image, request.mode, cancel)
        .map_err(|error| match error {
            StoreError::Cancelled => JobError::Cancelled(ImportStage::Committing),
            other => failure(ImportStage::Committing, other),
        })?;

    Ok(ImportSummary {
        source: request.source.clone(),
        target: request.target.clone(),
        format: request.format,
        bytes_read,
        entries: update.new.entries,
        senses: update.new.senses,
        update,
    })
}

fn parse_text(
    format: ImportFormat,
    bytes: &[u8],
    metadata: Metadata,
) -> Result<Dictionary, MldictError> {
    match format {
        ImportFormat::Tsv => Dictionary::from_tsv_bytes(bytes, metadata),
        ImportFormat::Csv => Dictionary::from_csv_bytes(bytes, metadata),
        ImportFormat::Txt => Dictionary::from_txt_bytes(bytes, metadata),
        ImportFormat::Mldict => unreachable!("compiled images are not parsed as text"),
    }
}

/// Read `path` in bounded chunks, checking `cancel` before every chunk.
///
/// `on_progress` receives `(bytes_read, Some(total))` once with zero bytes as
/// soon as the size is known, then after every chunk. At most `limit` bytes are
/// returned; a larger file is rejected from its metadata before reading.
fn read_streaming(
    path: &Path,
    limit: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, ReadError> {
    let file = File::open(path).map_err(ReadError::Io)?;
    let metadata = file.metadata().map_err(ReadError::Io)?;
    if !metadata.is_file() {
        return Err(ReadError::NotRegularFile);
    }
    let total = metadata.len();
    if total > limit {
        return Err(ReadError::TooLarge { size: total, limit });
    }
    on_progress(0, Some(total));

    let mut reader = file.take(limit + 1);
    let mut bytes = Vec::with_capacity(total as usize);
    let mut buffer = vec![0u8; READ_CHUNK_BYTES];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ReadError::Cancelled);
        }
        let read = reader.read(&mut buffer).map_err(ReadError::Io)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if bytes.len() as u64 > limit {
            return Err(ReadError::TooLarge {
                size: bytes.len() as u64,
                limit,
            });
        }
        on_progress(bytes.len() as u64, Some(total));
    }
    Ok(bytes)
}

fn read_failure(path: &Path, error: ReadError) -> JobError {
    match error {
        ReadError::Cancelled => JobError::Cancelled(ImportStage::Reading),
        ReadError::TooLarge { size, limit } => failure(
            ImportStage::Reading,
            MldictError::TooLarge {
                what: "import source",
                size,
                limit,
            },
        ),
        ReadError::NotRegularFile => failure(
            ImportStage::Reading,
            format!("import source is not a regular file: {}", path.display()),
        ),
        ReadError::Io(error) => failure(ImportStage::Reading, error),
    }
}

fn check_cancel(cancel: &AtomicBool, stage: ImportStage) -> Result<(), JobError> {
    if cancel.load(Ordering::Relaxed) {
        Err(JobError::Cancelled(stage))
    } else {
        Ok(())
    }
}

fn failure(stage: ImportStage, error: impl fmt::Display) -> JobError {
    JobError::Failed(ImportFailure {
        stage,
        message: error.to_string(),
    })
}

fn send_progress(
    sender: &Sender<ImportEvent>,
    stage: ImportStage,
    bytes: u64,
    bytes_total: Option<u64>,
) {
    let _ = sender.send(ImportEvent::Progress(ImportProgress {
        stage,
        bytes,
        bytes_total,
    }));
}

fn join_outcome(handle: JoinHandle<ImportOutcome>) -> ImportOutcome {
    match handle.join() {
        Ok(outcome) => outcome,
        Err(payload) => ImportOutcome::Panicked(panic_message(payload.as_ref())),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "import worker panicked".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufWriter, Write};
    use std::sync::atomic::AtomicU64;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use crate::mldict_layered::MappedDictionary;
    use crate::mldict_store::UpdateKind;

    const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";
    const CSV_HEADER: &str = "zh,en,pos,pinyin,wubi,frequency,ipa,example\n";

    fn test_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
            PathBuf::from(dir).join("../../target/mldict-import-tests")
        } else {
            PathBuf::from("target/mldict-import-tests")
        }
    }

    fn unique(name: &str, extension: &str) -> PathBuf {
        let dir = test_dir();
        fs::create_dir_all(&dir).expect("create test dir");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(
            "{name}-{}-{stamp}-{sequence}.{extension}",
            std::process::id()
        ))
    }

    fn metadata() -> Metadata {
        Metadata::new("synthetic", "CC0-1.0", "1.0")
    }

    fn dictionary(zh: &str, en: &str) -> Dictionary {
        let tsv = format!("{HEADER}{zh}\t{en}\t\t\t\t\t\t\n");
        Dictionary::from_tsv_bytes(tsv.as_bytes(), metadata()).expect("synthetic dictionary")
    }

    fn write_tsv(path: &Path, rows: &[(&str, &str)]) -> u64 {
        let mut text = String::from(HEADER);
        for (zh, en) in rows {
            text.push_str(zh);
            text.push('\t');
            text.push_str(en);
            text.push_str("\t\t\t\t\t\t\n");
        }
        fs::write(path, text.as_bytes()).expect("write TSV source");
        text.len() as u64
    }

    fn write_large_tsv(path: &Path, target_bytes: usize) -> u64 {
        let mut file = BufWriter::new(File::create(path).expect("create large TSV"));
        file.write_all(HEADER.as_bytes()).expect("write header");
        let mut written = HEADER.len();
        let mut index = 0u64;
        while written < target_bytes {
            let row = format!("词{index}\tword{index}\t\t\t\t\t\t\n");
            file.write_all(row.as_bytes()).expect("write row");
            written += row.len();
            index += 1;
        }
        file.flush().expect("flush large TSV");
        written as u64
    }

    fn english(path: &Path, zh: &str) -> Option<String> {
        let dictionary = MappedDictionary::open(path).ok()?;
        dictionary
            .query_exact(zh)
            .ok()
            .flatten()
            .map(|entry| entry.senses[0].en.clone())
    }

    fn temp_prefix(path: &Path) -> String {
        format!(
            ".{}.tmp-",
            path.file_name().expect("file name").to_string_lossy()
        )
    }

    fn assert_no_leftovers(path: &Path) {
        let handle = DictionaryFile::new(path).expect("handle");
        assert!(
            !handle.lock_path().exists(),
            "lock file was not cleaned up: {}",
            handle.lock_path().display()
        );
        let prefix = temp_prefix(path);
        let parent = path.parent().expect("test path has a parent");
        let leftovers: Vec<String> = fs::read_dir(parent)
            .expect("read test dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with(&prefix))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files were not cleaned up: {leftovers:?}"
        );
    }

    fn cleanup(path: &Path) {
        if let Ok(handle) = DictionaryFile::new(path) {
            let _ = fs::remove_file(handle.backup_path());
            let _ = fs::remove_file(handle.lock_path());
        }
        let prefix = temp_prefix(path);
        if let Some(parent) = path.parent() {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().starts_with(&prefix) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
        let _ = fs::remove_file(path);
    }

    fn collect_events(job: ImportJob) -> (Vec<ImportEvent>, ImportOutcome) {
        let mut events = Vec::new();
        loop {
            match job.recv_timeout(Duration::from_secs(120)) {
                Ok(event) => {
                    let terminal = matches!(
                        event,
                        ImportEvent::Finished(_)
                            | ImportEvent::Failed(_)
                            | ImportEvent::Cancelled(_)
                    );
                    events.push(event);
                    if terminal {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("import job did not report for 120s"),
            }
        }
        let outcome = job.wait();
        (events, outcome)
    }

    fn stages(events: &[ImportEvent]) -> Vec<ImportStage> {
        let mut stages = Vec::new();
        for event in events {
            if let ImportEvent::Progress(progress) = event {
                if stages.last() != Some(&progress.stage) {
                    stages.push(progress.stage);
                }
            }
        }
        stages
    }

    fn finished(outcome: ImportOutcome) -> ImportSummary {
        match outcome {
            ImportOutcome::Finished(summary) => summary,
            other => panic!("expected a finished import, got {other:?}"),
        }
    }

    #[test]
    fn tsv_import_streams_reads_and_commits_on_a_worker() {
        let source = unique("tsv-source", "tsv");
        let target = unique("tsv-target", "mldict");
        cleanup(&target);
        let len = write_tsv(&source, &[("词典", "dictionary"), ("学习", "study")]);

        let job = ImportJob::spawn(ImportRequest::new(
            &source,
            &target,
            ImportFormat::Tsv,
            WriteMode::Create,
            Some(metadata()),
        ))
        .expect("spawn");
        let (events, outcome) = collect_events(job);
        let summary = finished(outcome);

        assert_eq!(summary.entries, 2);
        assert_eq!(summary.senses, 2);
        assert_eq!(summary.bytes_read, len);
        assert_eq!(summary.update.kind, UpdateKind::Created);
        assert!(summary.update.previous.is_none());
        assert_eq!(summary.update.backup, None);
        assert_eq!(
            stages(&events),
            vec![
                ImportStage::Reading,
                ImportStage::Parsing,
                ImportStage::Writing,
                ImportStage::Committing
            ]
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                ImportEvent::Progress(ImportProgress {
                    stage: ImportStage::Reading,
                    bytes,
                    bytes_total: Some(total),
                }) if *bytes == len && *total == len
            )),
            "the final reading progress must report the full source size"
        );
        assert_eq!(english(&target, "词典").as_deref(), Some("dictionary"));
        assert_eq!(english(&target, "学习").as_deref(), Some("study"));
        assert!(!DictionaryFile::new(&target)
            .expect("handle")
            .backup_path()
            .exists());
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&source);
    }

    #[test]
    fn csv_and_txt_imports_use_their_own_parsers() {
        let csv_source = unique("csv-source", "csv");
        let csv_target = unique("csv-target", "mldict");
        let txt_source = unique("txt-source", "txt");
        let txt_target = unique("txt-target", "mldict");
        cleanup(&csv_target);
        cleanup(&txt_target);

        let csv = format!("{CSV_HEADER}词典,dictionary,n,ci dian,ynya,1200,ipa,example\n");
        fs::write(&csv_source, csv.as_bytes()).expect("write CSV source");
        let txt = "学习\tstudy\txue xi\tipnu\n";
        fs::write(&txt_source, txt.as_bytes()).expect("write TXT source");

        let (_, csv_outcome) = collect_events(
            ImportJob::spawn(
                ImportRequest::detect(&csv_source, &csv_target, WriteMode::Create, Some(metadata()))
                    .expect("detect CSV"),
            )
            .expect("spawn CSV"),
        );
        assert_eq!(finished(csv_outcome).format, ImportFormat::Csv);
        assert_eq!(english(&csv_target, "词典").as_deref(), Some("dictionary"));

        let (_, txt_outcome) = collect_events(
            ImportJob::spawn(
                ImportRequest::detect(&txt_source, &txt_target, WriteMode::Create, Some(metadata()))
                    .expect("detect TXT"),
            )
            .expect("spawn TXT"),
        );
        assert_eq!(finished(txt_outcome).format, ImportFormat::Txt);
        assert_eq!(english(&txt_target, "学习").as_deref(), Some("study"));

        assert_no_leftovers(&csv_target);
        assert_no_leftovers(&txt_target);
        cleanup(&csv_target);
        cleanup(&txt_target);
        let _ = fs::remove_file(&csv_source);
        let _ = fs::remove_file(&txt_source);
    }

    #[test]
    fn compiled_import_copies_validated_images_and_updates_with_a_backup() {
        let source_v1 = unique("compiled-v1", "mldict");
        let source_v2 = unique("compiled-v2", "mldict");
        let target = unique("compiled-target", "mldict");
        cleanup(&target);
        fs::write(
            &source_v1,
            dictionary("词典", "old").to_bytes().expect("serialize v1"),
        )
        .expect("write v1");
        fs::write(
            &source_v2,
            dictionary("词典", "new").to_bytes().expect("serialize v2"),
        )
        .expect("write v2");

        let (created_events, created) = collect_events(
            ImportJob::spawn(ImportRequest::new(
                &source_v1,
                &target,
                ImportFormat::Mldict,
                WriteMode::Create,
                None,
            ))
            .expect("spawn create"),
        );
        let created = finished(created);
        assert_eq!(created.entries, 1);
        assert_eq!(created.update.kind, UpdateKind::Created);
        assert_eq!(
            stages(&created_events),
            vec![ImportStage::Reading, ImportStage::Committing],
            "a compiled source is validated by the writer, not parsed as text"
        );
        assert_eq!(english(&target, "词典").as_deref(), Some("old"));

        let (updated_events, updated) = collect_events(
            ImportJob::spawn(ImportRequest::new(
                &source_v2,
                &target,
                ImportFormat::Mldict,
                WriteMode::Update,
                None,
            ))
            .expect("spawn update"),
        );
        let updated = finished(updated);
        assert_eq!(updated.update.kind, UpdateKind::Updated);
        assert_eq!(updated.update.backup.as_deref(), Some(
            DictionaryFile::new(&target)
                .expect("handle")
                .backup_path()
        ));
        assert_eq!(
            stages(&updated_events),
            vec![ImportStage::Reading, ImportStage::Committing]
        );
        assert_eq!(english(&target, "词典").as_deref(), Some("new"));
        assert_eq!(
            english(
                DictionaryFile::new(&target)
                    .expect("handle")
                    .backup_path(),
                "词典"
            )
            .as_deref(),
            Some("old")
        );
        assert_no_leftovers(&target);

        // A pre-cancelled compiled import must not create the target.
        let cancelled_target = unique("compiled-cancelled", "mldict");
        cleanup(&cancelled_target);
        let flag = Arc::new(AtomicBool::new(true));
        let (cancelled_events, cancelled) = collect_events(
            ImportJob::spawn_with_cancel(
                ImportRequest::new(
                    &source_v1,
                    &cancelled_target,
                    ImportFormat::Mldict,
                    WriteMode::Create,
                    None,
                ),
                Arc::clone(&flag),
            )
            .expect("spawn cancelled"),
        );
        assert_eq!(
            cancelled,
            ImportOutcome::Cancelled(ImportStage::Reading)
        );
        assert!(matches!(
            cancelled_events.last(),
            Some(ImportEvent::Cancelled(ImportStage::Reading))
        ));
        assert!(!cancelled_target.exists());
        assert_no_leftovers(&cancelled_target);

        cleanup(&target);
        cleanup(&cancelled_target);
        let _ = fs::remove_file(&source_v1);
        let _ = fs::remove_file(&source_v2);
    }

    #[test]
    fn pre_cancelled_job_leaves_an_existing_target_and_backup_untouched() {
        let source = unique("cancel-source", "tsv");
        let target = unique("cancel-target", "mldict");
        cleanup(&target);
        write_tsv(&source, &[("词典", "new")]);
        DictionaryFile::new(&target)
            .expect("handle")
            .create(&dictionary("词典", "old"))
            .expect("seed target");

        let flag = Arc::new(AtomicBool::new(true));
        let job = ImportJob::spawn_with_cancel(
            ImportRequest::new(
                &source,
                &target,
                ImportFormat::Tsv,
                WriteMode::Update,
                Some(metadata()),
            ),
            Arc::clone(&flag),
        )
        .expect("spawn");
        assert!(job.is_cancelled());
        let (_, outcome) = collect_events(job);

        assert_eq!(outcome, ImportOutcome::Cancelled(ImportStage::Reading));
        assert_eq!(english(&target, "词典").as_deref(), Some("old"));
        assert!(!DictionaryFile::new(&target)
            .expect("handle")
            .backup_path()
            .exists());
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&source);
    }

    #[test]
    fn a_cancel_observed_during_the_job_stops_before_the_commit() {
        // 4 MiB is still a bounded synthetic input, but large enough that the
        // worker cannot finish before the first progress event is observed.
        let source = unique("racy-cancel-source", "tsv");
        let target = unique("racy-cancel-target", "mldict");
        cleanup(&target);
        write_large_tsv(&source, 4 * 1024 * 1024);

        let job = ImportJob::spawn(ImportRequest::new(
            &source,
            &target,
            ImportFormat::Tsv,
            WriteMode::Create,
            Some(metadata()),
        ))
        .expect("spawn");

        // Wait for the first Reading sample, then cancel from the caller
        // thread while the worker is still reading or parsing.
        loop {
            match job.recv_timeout(Duration::from_secs(120)) {
                Ok(ImportEvent::Progress(progress)) if progress.stage == ImportStage::Reading => {
                    break;
                }
                Ok(_) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("no progress event for 120s"),
            }
        }
        job.cancel();

        let (events, outcome) = collect_events(job);
        assert!(
            matches!(outcome, ImportOutcome::Cancelled(_)),
            "expected cancellation, got {outcome:?}"
        );
        assert!(matches!(
            events.last(),
            Some(ImportEvent::Cancelled(_))
        ));
        assert!(!target.exists(), "a cancelled first import must not create the target");
        assert_no_leftovers(&target);

        let _ = fs::remove_file(&source);
        cleanup(&target);
    }

    #[test]
    fn malformed_text_reports_the_parsing_stage_and_keeps_the_target() {
        let source = unique("malformed-source", "tsv");
        let target = unique("malformed-target", "mldict");
        cleanup(&target);
        fs::write(&source, format!("{HEADER}词典\tdictionary\n").as_bytes())
            .expect("write malformed TSV");
        DictionaryFile::new(&target)
            .expect("handle")
            .create(&dictionary("词典", "old"))
            .expect("seed target");

        let (_, outcome) = collect_events(
            ImportJob::spawn(ImportRequest::new(
                &source,
                &target,
                ImportFormat::Tsv,
                WriteMode::Update,
                Some(metadata()),
            ))
            .expect("spawn"),
        );
        match outcome {
            ImportOutcome::Failed(failure) => {
                assert_eq!(failure.stage, ImportStage::Parsing);
                assert!(failure.message.contains("TSV line"), "{failure:?}");
            }
            other => panic!("expected a parsing failure, got {other:?}"),
        }
        assert_eq!(english(&target, "词典").as_deref(), Some("old"));
        assert!(!DictionaryFile::new(&target)
            .expect("handle")
            .backup_path()
            .exists());
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&source);
    }

    #[test]
    fn commit_failure_reports_the_commit_stage_and_cleans_up() {
        let source = unique("commit-fail-source", "mldict");
        let target = unique("commit-fail-target", "mldict");
        let _ = fs::remove_file(&target);
        fs::write(
            &source,
            dictionary("词典", "new").to_bytes().expect("serialize"),
        )
        .expect("write source");
        fs::write(&target, b"user data, not a dictionary").expect("write unrelated target");

        let (_, outcome) = collect_events(
            ImportJob::spawn(ImportRequest::new(
                &source,
                &target,
                ImportFormat::Mldict,
                WriteMode::Update,
                None,
            ))
            .expect("spawn"),
        );
        match outcome {
            ImportOutcome::Failed(failure) => {
                assert_eq!(failure.stage, ImportStage::Committing);
                assert!(failure.message.contains("valid .mldict"), "{failure:?}");
            }
            other => panic!("expected a commit failure, got {other:?}"),
        }
        assert_eq!(
            fs::read(&target).expect("read target"),
            b"user data, not a dictionary"
        );
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&source);
    }

    #[test]
    fn two_jobs_use_independent_cancellation_flags() {
        let source_a = unique("independent-a", "tsv");
        let source_b = unique("independent-b", "tsv");
        let target_a = unique("independent-target-a", "mldict");
        let target_b = unique("independent-target-b", "mldict");
        cleanup(&target_a);
        cleanup(&target_b);
        write_tsv(&source_a, &[("词典", "cancelled")]);
        write_tsv(&source_b, &[("学习", "studied")]);
        DictionaryFile::new(&target_a)
            .expect("handle")
            .create(&dictionary("词典", "original"))
            .expect("seed target A");

        let flag = Arc::new(AtomicBool::new(true));
        let job_a = ImportJob::spawn_with_cancel(
            ImportRequest::new(
                &source_a,
                &target_a,
                ImportFormat::Tsv,
                WriteMode::Update,
                Some(metadata()),
            ),
            Arc::clone(&flag),
        )
        .expect("spawn A");
        let job_b = ImportJob::spawn(ImportRequest::new(
            &source_b,
            &target_b,
            ImportFormat::Tsv,
            WriteMode::Create,
            Some(metadata()),
        ))
        .expect("spawn B");

        let (_, outcome_a) = collect_events(job_a);
        let (_, outcome_b) = collect_events(job_b);
        assert_eq!(outcome_a, ImportOutcome::Cancelled(ImportStage::Reading));
        assert!(matches!(outcome_b, ImportOutcome::Finished(_)));
        assert_eq!(english(&target_a, "词典").as_deref(), Some("original"));
        assert_eq!(english(&target_b, "学习").as_deref(), Some("studied"));
        assert_no_leftovers(&target_a);
        assert_no_leftovers(&target_b);

        cleanup(&target_a);
        cleanup(&target_b);
        let _ = fs::remove_file(&source_a);
        let _ = fs::remove_file(&source_b);
    }

    #[test]
    fn bounded_reader_stops_at_a_chunk_boundary_and_enforces_the_limit() {
        let path = unique("stream", "txt");
        let total = (READ_CHUNK_BYTES * 3) as u64;
        fs::write(&path, vec![b'a'; READ_CHUNK_BYTES * 3]).expect("write source");

        let cancel = AtomicBool::new(false);
        let mut samples = 0usize;
        let mut last = 0u64;
        let error = read_streaming(&path, 1 << 30, &cancel, |bytes, source_total| {
            samples += 1;
            last = bytes;
            assert_eq!(source_total, Some(total));
            if samples == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap_err();
        assert!(matches!(error, ReadError::Cancelled));
        assert_eq!(samples, 2, "the cancel must be observed after one chunk");
        assert!(last > 0 && last <= READ_CHUNK_BYTES as u64);

        let error = read_streaming(&path, 1024, &AtomicBool::new(false), |_, _| {
            panic!("an oversized source must be rejected before reading");
        })
        .unwrap_err();
        assert!(matches!(
            error,
            ReadError::TooLarge { size, limit: 1024 } if size == total
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn background_import_reports_incremental_progress_to_the_caller() {
        // Bounded stress input: 4 MiB of unique synthetic headwords. This is a
        // library-level responsiveness check, not an input-method latency
        // measurement.
        let source = unique("stress-source", "tsv");
        let target = unique("stress-target", "mldict");
        cleanup(&target);
        let len = write_large_tsv(&source, 4 * 1024 * 1024);

        let started = Instant::now();
        let job = ImportJob::spawn(ImportRequest::new(
            &source,
            &target,
            ImportFormat::Tsv,
            WriteMode::Create,
            Some(metadata()),
        ))
        .expect("spawn");
        let spawn_elapsed = started.elapsed();

        let mut reading_events = 0usize;
        let mut saw_intermediate = false;
        let mut caller_work = 0u64;
        let mut events = Vec::new();
        loop {
            match job.recv_timeout(Duration::from_secs(120)) {
                Ok(ImportEvent::Progress(progress)) => {
                    if progress.stage == ImportStage::Reading {
                        reading_events += 1;
                        if let Some(total) = progress.bytes_total {
                            if progress.bytes > 0 && progress.bytes < total {
                                saw_intermediate = true;
                            }
                        }
                    }
                    // Caller-side work between events: the main thread is not
                    // parked on the import itself.
                    caller_work = caller_work.wrapping_add(progress.bytes).wrapping_add(1);
                    events.push(ImportEvent::Progress(progress));
                }
                Ok(terminal @ (ImportEvent::Finished(_)
                | ImportEvent::Failed(_)
                | ImportEvent::Cancelled(_))) => {
                    events.push(terminal);
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("no progress event for 120s"),
            }
        }
        let outcome = job.wait();
        let total_elapsed = started.elapsed();
        let summary = finished(outcome);

        eprintln!(
            "mldict import stress: source={len} bytes, entries={}, reading_samples={reading_events}, \
             spawn={spawn_elapsed:?}, total={total_elapsed:?}",
            summary.entries
        );

        assert_eq!(summary.bytes_read, len);
        let mapped = MappedDictionary::open(&target).expect("open result");
        assert_eq!(summary.entries, mapped.entry_count());
        assert_eq!(summary.senses, mapped.sense_count());
        assert!(summary.entries > 50_000, "stress source must be non-trivial");
        assert!(
            spawn_elapsed < Duration::from_secs(2),
            "spawn must not run the import inline: {spawn_elapsed:?}"
        );
        assert!(
            reading_events >= 2,
            "expected chunked reading progress, got {reading_events} samples"
        );
        assert!(
            saw_intermediate,
            "expected at least one 0 < bytes < total sample before completion"
        );
        assert!(caller_work > 0);
        assert_eq!(
            english(&target, "词0").as_deref(),
            Some("word0")
        );
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&source);
    }

    #[test]
    fn static_request_errors_are_rejected_before_spawning() {
        let source = unique("bad-request", "md");
        let target = unique("bad-request-target", "mldict");
        fs::write(&source, b"not a dictionary").expect("write source");

        match ImportRequest::detect(&source, &target, WriteMode::Create, None) {
            Err(ImportError::UnknownFormat(path)) => assert_eq!(path, source),
            other => panic!("expected an unknown format, got {other:?}"),
        }

        let tsv_source = unique("bad-request", "tsv");
        match ImportJob::spawn(ImportRequest::new(
            &tsv_source,
            &target,
            ImportFormat::Tsv,
            WriteMode::Create,
            None,
        )) {
            Err(ImportError::MetadataRequired(ImportFormat::Tsv)) => {}
            other => panic!("expected missing metadata, got {other:?}"),
        }

        match ImportJob::spawn(ImportRequest::new(
            &tsv_source,
            &tsv_source,
            ImportFormat::Tsv,
            WriteMode::Create,
            Some(metadata()),
        )) {
            Err(ImportError::SourceEqualsTarget(path)) => assert_eq!(path, tsv_source),
            other => panic!("expected source == target rejection, got {other:?}"),
        }

        assert!(!target.exists());
        let _ = fs::remove_file(&source);
    }
}
