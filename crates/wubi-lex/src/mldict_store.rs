//! Safe create/update/backup/rollback for `.mldict` files.
//!
//! The writer never edits the target in place. It:
//!
//! 1. validates the requested `.mldict` image;
//! 2. takes an exclusive lock next to the target;
//! 3. validates the existing target (or requires it to be absent);
//! 4. writes a unique temporary file in the target's own directory, flushes
//!    and syncs it, then reads it back and validates it again;
//! 5. copies the previous version to `<target>.bak` (only when an existing
//!    backup is itself a valid `.mldict`);
//! 6. re-checks that the target did not change and atomically renames the
//!    temporary file over it.
//!
//! Every failure, cancellation or concurrent writer leaves the target bytes
//! untouched and removes the temporary file. Lock files created by another
//! writer are never deleted, and an existing unrelated backup file is never
//! overwritten: the update fails instead.
//!
//! On Windows a live read-only
//! [`MappedDictionary`](crate::mldict_layered::MappedDictionary) keeps
//! `FILE_SHARE_DELETE`; a direct write is denied, but an atomic rename over
//! the target is allowed. The live mapping keeps serving the old bytes until
//! the reader reloads.
//!
//! Cancellation is a pre-commit check for background jobs: the callback is
//! consulted before any write, again after the temporary file is validated,
//! and once more immediately before the atomic replacement.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::mldict::{fnv1a64, read_file_limited, Dictionary, MldictError, MAX_FILE_BYTES};

/// Suffix appended to the target file name for the previous version.
pub const BACKUP_SUFFIX: &str = ".bak";
/// Suffix appended to the target file name for the cross-process write lock.
pub const LOCK_SUFFIX: &str = ".lock";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// How an existing target is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    /// The target must not exist yet (first creation).
    Create,
    /// The target must exist and be a valid `.mldict` v1 file.
    Update,
}

/// What a successful write actually did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    /// A new target was created.
    Created,
    /// An existing target was replaced and its old bytes were backed up.
    Updated,
    /// The target was replaced with the bytes from `<target>.bak`.
    Restored,
}

/// Compact identity of one validated `.mldict` image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion {
    pub len: u64,
    pub entries: usize,
    pub senses: usize,
    pub metadata_hash: u64,
    pub body_hash: u64,
}

impl FileVersion {
    fn from_dictionary(dictionary: &Dictionary, len: u64) -> Self {
        Self {
            len,
            entries: dictionary.entry_count(),
            senses: dictionary.sense_count(),
            metadata_hash: dictionary.metadata_hash(),
            body_hash: dictionary.body_hash(),
        }
    }
}

/// Result of a successful create/update/restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateReport {
    pub path: PathBuf,
    pub kind: UpdateKind,
    /// Validated version that was replaced, if any.
    pub previous: Option<FileVersion>,
    /// Validated version now stored at `path`.
    pub new: FileVersion,
    /// Backup written by this operation. `None` for first creation.
    pub backup: Option<PathBuf>,
}

/// Cancellation callback for a background import/update job.
///
/// `true` means "stop before committing". The callback is never called while
/// the target itself is locked or after the atomic replacement succeeded.
pub trait CancelCheck {
    fn is_cancelled(&self) -> bool;
}

impl<F> CancelCheck for F
where
    F: Fn() -> bool,
{
    fn is_cancelled(&self) -> bool {
        self()
    }
}

impl CancelCheck for std::sync::atomic::AtomicBool {
    fn is_cancelled(&self) -> bool {
        self.load(Ordering::Relaxed)
    }
}

/// A target path and its companion backup/lock files.
#[derive(Clone, Debug)]
pub struct DictionaryFile {
    path: PathBuf,
    file_name: OsString,
    backup: PathBuf,
    lock: PathBuf,
}

impl DictionaryFile {
    /// Build a handle for `path`. Parent directories are not created.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let file_name = path
            .file_name()
            .ok_or_else(|| StoreError::InvalidPath(path.clone()))?
            .to_os_string();

        let mut backup_name = file_name.clone();
        backup_name.push(BACKUP_SUFFIX);
        let mut lock_name = file_name.clone();
        lock_name.push(LOCK_SUFFIX);

        Ok(Self {
            backup: path.with_file_name(backup_name),
            lock: path.with_file_name(lock_name),
            file_name,
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `<target>.bak`, which stores the previous version after an update.
    pub fn backup_path(&self) -> &Path {
        &self.backup
    }

    /// `<target>.lock`, created exclusively for the duration of one write.
    pub fn lock_path(&self) -> &Path {
        &self.lock
    }

    /// `<target>.deleted.bak`, the explicit backup kept after the user removes
    /// a personal dictionary. It never overlaps the normal `.bak` used by
    /// update/restore, so an existing previous version is not overwritten.
    pub fn deleted_backup_path(&self) -> PathBuf {
        let mut name = self.file_name.clone();
        name.push(".deleted.bak");
        self.path.with_file_name(name)
    }

    /// Remove a fully validated dictionary after moving it to a separate
    /// `.deleted.bak` backup. The target must exist and parse as `.mldict`;
    /// an existing backup refuses the operation instead of being clobbered.
    pub fn remove_with_backup(&self) -> Result<PathBuf, StoreError> {
        let _lock = self.acquire_lock()?;
        let state = self.inspect_target(WriteMode::Update)?;
        let backup = self.deleted_backup_path();
        match fs::symlink_metadata(&backup) {
            Ok(_) => return Err(StoreError::BackupConflict(backup)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(MldictError::Io(error).into()),
        }
        self.verify_target_unchanged(&state)?;
        fs::rename(&self.path, &backup)?;
        Ok(backup)
    }

    /// Create a target that must not exist yet.
    pub fn create(&self, dictionary: &Dictionary) -> Result<UpdateReport, StoreError> {
        self.write(dictionary, WriteMode::Create)
    }

    /// Replace an existing, fully validated target.
    pub fn update(&self, dictionary: &Dictionary) -> Result<UpdateReport, StoreError> {
        self.write(dictionary, WriteMode::Update)
    }

    /// Serialize and write `dictionary` according to `mode`.
    pub fn write(
        &self,
        dictionary: &Dictionary,
        mode: WriteMode,
    ) -> Result<UpdateReport, StoreError> {
        self.write_with_cancel(dictionary, mode, &|| false)
    }

    /// Like [`Self::write`], with a pre-commit cancellation check.
    pub fn write_with_cancel(
        &self,
        dictionary: &Dictionary,
        mode: WriteMode,
        cancel: &dyn CancelCheck,
    ) -> Result<UpdateReport, StoreError> {
        check_cancel(cancel)?;
        let image = dictionary.to_bytes()?;
        self.write_image_with_cancel(&image, mode, cancel)
    }

    /// Write an already-serialized `.mldict` image.
    pub fn write_image(
        &self,
        image: &[u8],
        mode: WriteMode,
    ) -> Result<UpdateReport, StoreError> {
        self.write_image_with_cancel(image, mode, &|| false)
    }

    /// Write an already-serialized `.mldict` image after validating it.
    ///
    /// The image is parsed before the target is inspected, so an invalid new
    /// image cannot replace or damage a valid old dictionary.
    pub fn write_image_with_cancel(
        &self,
        image: &[u8],
        mode: WriteMode,
        cancel: &dyn CancelCheck,
    ) -> Result<UpdateReport, StoreError> {
        check_cancel(cancel)?;
        let new_version = {
            let dictionary = Dictionary::from_bytes(image)?;
            FileVersion::from_dictionary(&dictionary, image.len() as u64)
        };
        check_cancel(cancel)?;

        let _lock = self.acquire_lock()?;
        check_cancel(cancel)?;

        let state = self.inspect_target(mode)?;
        let previous = state.version().cloned();

        let mut temporary = write_validated_temp(
            parent_dir(&self.path),
            self.file_name.as_os_str(),
            image,
        )?;

        self.verify_target_unchanged(&state)?;
        check_cancel(cancel)?;

        let backup = match &state {
            TargetState::Present(snapshot) => {
                self.write_backup(&snapshot.bytes)?;
                Some(self.backup.clone())
            }
            TargetState::Absent => None,
        };

        self.verify_target_unchanged(&state)?;
        check_cancel(cancel)?;

        atomic_replace(temporary.path(), &self.path)?;
        temporary.disarm();

        Ok(UpdateReport {
            path: self.path.clone(),
            kind: match mode {
                WriteMode::Create => UpdateKind::Created,
                WriteMode::Update => UpdateKind::Updated,
            },
            previous,
            new: new_version,
            backup,
        })
    }

    /// Restore the target from `<target>.bak`.
    ///
    /// The backup and (when present) the current target must both be valid
    /// `.mldict` files. A missing target is allowed, so a backup can be used
    /// to recreate a dictionary that was moved away after an interrupted
    /// operation.
    pub fn restore(&self) -> Result<UpdateReport, StoreError> {
        self.restore_with_cancel(&|| false)
    }

    /// Like [`Self::restore`], with a pre-commit cancellation check.
    pub fn restore_with_cancel(
        &self,
        cancel: &dyn CancelCheck,
    ) -> Result<UpdateReport, StoreError> {
        check_cancel(cancel)?;
        let _lock = self.acquire_lock()?;
        check_cancel(cancel)?;

        let backup_meta = match fs::symlink_metadata(&self.backup) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(StoreError::NotFound(self.backup.clone()));
            }
            Err(error) => return Err(MldictError::Io(error).into()),
        };
        if backup_meta.file_type().is_symlink() || !backup_meta.file_type().is_file() {
            return Err(StoreError::NotRegularFile(self.backup.clone()));
        }
        let backup_bytes = read_file_limited(
            &self.backup,
            MAX_FILE_BYTES,
            "backup .mldict file",
        )?;
        let new_version = {
            let dictionary = Dictionary::from_bytes(&backup_bytes).map_err(|source| {
                StoreError::InvalidBackup {
                    path: self.backup.clone(),
                    source,
                }
            })?;
            FileVersion::from_dictionary(&dictionary, backup_bytes.len() as u64)
        };
        check_cancel(cancel)?;

        let state = self.inspect_existing()?;
        let previous = state.version().cloned();

        let mut temporary = write_validated_temp(
            parent_dir(&self.path),
            self.file_name.as_os_str(),
            &backup_bytes,
        )?;

        self.verify_target_unchanged(&state)?;
        check_cancel(cancel)?;

        atomic_replace(temporary.path(), &self.path)?;
        temporary.disarm();

        Ok(UpdateReport {
            path: self.path.clone(),
            kind: UpdateKind::Restored,
            previous,
            new: new_version,
            backup: Some(self.backup.clone()),
        })
    }

    /// Take the exclusive write lock next to the target.
    ///
    /// A second writer (in this or another process) gets
    /// [`StoreError::ConcurrentWrite`] instead of waiting. The lock file is
    /// removed by [`WriteLock`]'s destructor; a pre-existing lock file is
    /// never deleted automatically.
    pub fn acquire_lock(&self) -> Result<WriteLock, StoreError> {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.lock)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return Err(StoreError::ConcurrentWrite(self.lock.clone()));
            }
            Err(error) => return Err(MldictError::Io(error).into()),
        };
        // Diagnostic only; the exclusive create is the lock itself.
        let _ = writeln!(file, "pid={}", std::process::id());
        let _ = file.sync_all();
        Ok(WriteLock {
            path: self.lock.clone(),
            armed: true,
        })
    }

    fn inspect_target(&self, mode: WriteMode) -> Result<TargetState, StoreError> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    return Err(StoreError::NotRegularFile(self.path.clone()));
                }
                if mode == WriteMode::Create {
                    return Err(StoreError::AlreadyExists(self.path.clone()));
                }
                self.read_validated_target()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => match mode {
                WriteMode::Create => Ok(TargetState::Absent),
                WriteMode::Update => Err(StoreError::NotFound(self.path.clone())),
            },
            Err(error) => Err(MldictError::Io(error).into()),
        }
    }

    fn inspect_existing(&self) -> Result<TargetState, StoreError> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    return Err(StoreError::NotRegularFile(self.path.clone()));
                }
                self.read_validated_target()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(TargetState::Absent),
            Err(error) => Err(MldictError::Io(error).into()),
        }
    }

    fn read_validated_target(&self) -> Result<TargetState, StoreError> {
        let bytes = read_file_limited(&self.path, MAX_FILE_BYTES, ".mldict file")?;
        let dictionary =
            Dictionary::from_bytes(&bytes).map_err(|source| StoreError::InvalidTarget {
                path: self.path.clone(),
                source,
            })?;
        let version = FileVersion::from_dictionary(&dictionary, bytes.len() as u64);
        Ok(TargetState::Present(TargetSnapshot {
            digest: fnv1a64(&bytes),
            bytes,
            version,
        }))
    }

    fn verify_target_unchanged(&self, state: &TargetState) -> Result<(), StoreError> {
        match state {
            TargetState::Absent => match fs::symlink_metadata(&self.path) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(StoreError::ConcurrentWrite(self.path.clone())),
                Err(error) => Err(MldictError::Io(error).into()),
            },
            TargetState::Present(snapshot) => {
                let current = match read_file_limited(&self.path, MAX_FILE_BYTES, ".mldict file")
                {
                    Ok(bytes) => bytes,
                    Err(MldictError::Io(error)) if error.kind() == ErrorKind::NotFound => {
                        return Err(StoreError::ConcurrentWrite(self.path.clone()));
                    }
                    Err(error) => return Err(error.into()),
                };
                if current.len() != snapshot.bytes.len()
                    || fnv1a64(&current) != snapshot.digest
                {
                    return Err(StoreError::ConcurrentWrite(self.path.clone()));
                }
                Ok(())
            }
        }
    }

    fn write_backup(&self, bytes: &[u8]) -> Result<(), StoreError> {
        match fs::symlink_metadata(&self.backup) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    return Err(StoreError::BackupConflict(self.backup.clone()));
                }
                let current =
                    read_file_limited(&self.backup, MAX_FILE_BYTES, "backup .mldict file")?;
                if Dictionary::from_bytes(&current).is_err() {
                    return Err(StoreError::BackupConflict(self.backup.clone()));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(MldictError::Io(error).into()),
        }

        let backup_name = self
            .backup
            .file_name()
            .ok_or_else(|| StoreError::InvalidPath(self.backup.clone()))?;
        let mut temporary = write_validated_temp(parent_dir(&self.path), backup_name, bytes)?;
        atomic_replace(temporary.path(), &self.backup)?;
        temporary.disarm();
        Ok(())
    }
}

/// Exclusive lock returned by [`DictionaryFile::acquire_lock`].
#[derive(Debug)]
pub struct WriteLock {
    path: PathBuf,
    armed: bool,
}

impl WriteLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
            self.armed = false;
        }
    }
}

enum TargetState {
    Absent,
    Present(TargetSnapshot),
}

impl TargetState {
    fn version(&self) -> Option<&FileVersion> {
        match self {
            Self::Absent => None,
            Self::Present(snapshot) => Some(&snapshot.version),
        }
    }
}

struct TargetSnapshot {
    bytes: Vec<u8>,
    version: FileVersion,
    digest: u64,
}

struct TempFile {
    path: PathBuf,
    armed: bool,
}

impl TempFile {
    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_validated_temp(
    dir: &Path,
    file_name: &OsStr,
    bytes: &[u8],
) -> Result<TempFile, StoreError> {
    for _ in 0..64 {
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".tmp-{}-{sequence}", std::process::id()));
        let path = dir.join(name);

        let mut file = match OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(MldictError::Io(error).into()),
        };

        let temporary = TempFile { path, armed: true };
        if let Err(error) = file
            .write_all(bytes)
            .and_then(|_| file.flush())
            .and_then(|_| file.sync_all())
        {
            return Err(MldictError::Io(error).into());
        }
        drop(file);

        let readback = fs::read(temporary.path())?;
        if readback != bytes {
            return Err(StoreError::Verification {
                path: temporary.path().to_path_buf(),
                reason: "temporary file content differs from the requested image".to_string(),
            });
        }
        if let Err(error) = Dictionary::from_bytes(&readback) {
            return Err(StoreError::Verification {
                path: temporary.path().to_path_buf(),
                reason: error.to_string(),
            });
        }
        return Ok(temporary);
    }

    Err(StoreError::TempUnavailable)
}

fn atomic_replace(temporary: &Path, target: &Path) -> Result<(), StoreError> {
    fs::rename(temporary, target)?;
    // The file itself was already flushed and synced. Directory sync is a
    // best-effort durability extra and must not turn a committed rename into
    // a reported failure.
    #[cfg(unix)]
    if let Some(parent) = target.parent() {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn check_cancel(cancel: &dyn CancelCheck) -> Result<(), StoreError> {
    if cancel.is_cancelled() {
        Err(StoreError::Cancelled)
    } else {
        Ok(())
    }
}

/// Errors from the safe dictionary file writer.
#[derive(Debug)]
pub enum StoreError {
    Mldict(MldictError),
    InvalidPath(PathBuf),
    AlreadyExists(PathBuf),
    NotFound(PathBuf),
    NotRegularFile(PathBuf),
    InvalidTarget {
        path: PathBuf,
        source: MldictError,
    },
    InvalidBackup {
        path: PathBuf,
        source: MldictError,
    },
    BackupConflict(PathBuf),
    ConcurrentWrite(PathBuf),
    Cancelled,
    Verification {
        path: PathBuf,
        reason: String,
    },
    TempUnavailable,
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Mldict(error) => write!(formatter, "{error}"),
            StoreError::InvalidPath(path) => {
                write!(formatter, "invalid dictionary path: {}", path.display())
            }
            StoreError::AlreadyExists(path) => {
                write!(formatter, "dictionary target already exists: {}", path.display())
            }
            StoreError::NotFound(path) => {
                write!(formatter, "dictionary file does not exist: {}", path.display())
            }
            StoreError::NotRegularFile(path) => {
                write!(
                    formatter,
                    "refusing to touch a non-regular file: {}",
                    path.display()
                )
            }
            StoreError::InvalidTarget { path, source } => write!(
                formatter,
                "existing target is not a valid .mldict file ({}): {source}",
                path.display()
            ),
            StoreError::InvalidBackup { path, source } => write!(
                formatter,
                "backup is not a valid .mldict file ({}): {source}",
                path.display()
            ),
            StoreError::BackupConflict(path) => write!(
                formatter,
                "existing backup is not a valid .mldict file; refusing to overwrite it: {}",
                path.display()
            ),
            StoreError::ConcurrentWrite(path) => write!(
                formatter,
                "another writer holds the dictionary lock: {}",
                path.display()
            ),
            StoreError::Cancelled => write!(formatter, "dictionary write cancelled before commit"),
            StoreError::Verification { path, reason } => write!(
                formatter,
                "temporary dictionary verification failed ({}): {reason}",
                path.display()
            ),
            StoreError::TempUnavailable => {
                write!(formatter, "could not allocate a unique temporary dictionary file")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Mldict(error) => Some(error),
            StoreError::InvalidTarget { source, .. } | StoreError::InvalidBackup { source, .. } => {
                Some(source)
            }
            _ => None,
        }
    }
}

impl From<MldictError> for StoreError {
    fn from(value: MldictError) -> Self {
        Self::Mldict(value)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        Self::Mldict(MldictError::Io(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mldict::Metadata;
    use crate::mldict_layered::MappedDictionary;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";

    fn test_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
            PathBuf::from(dir).join("../../target/mldict-store-tests")
        } else {
            PathBuf::from("target/mldict-store-tests")
        }
    }

    fn unique(name: &str) -> PathBuf {
        let dir = test_dir();
        fs::create_dir_all(&dir).expect("create test dir");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(
            "{name}-{}-{stamp}-{sequence}.mldict",
            std::process::id()
        ))
    }

    fn dictionary(zh: &str, en: &str) -> Dictionary {
        let tsv = format!("{HEADER}{zh}\t{en}\t\t\t\t\t\t\n");
        Dictionary::from_tsv_bytes(
            tsv.as_bytes(),
            Metadata::new("synthetic", "CC0-1.0", "1.0"),
        )
        .expect("synthetic dictionary")
    }

    fn english(path: &Path, zh: &str) -> String {
        Dictionary::open(path)
            .expect("open dictionary")
            .query_exact(zh)
            .expect("headword")
            .senses[0]
            .en
            .clone()
    }

    fn temp_prefix(path: &Path) -> String {
        format!(
            ".{}.tmp-",
            path.file_name()
                .expect("file name")
                .to_string_lossy()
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
        let leftovers: Vec<String> = fs::read_dir(parent_dir(path))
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
        if let Ok(entries) = fs::read_dir(parent_dir(path)) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn create_then_update_writes_a_backup_and_cleans_temporary_files() {
        let path = unique("create-update");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");

        let created = file
            .create(&dictionary("词典", "dictionary"))
            .expect("first create");
        assert_eq!(created.kind, UpdateKind::Created);
        assert!(created.previous.is_none());
        assert!(created.backup.is_none());
        assert_eq!(english(&path, "词典"), "dictionary");
        assert!(!file.backup_path().exists());
        assert_no_leftovers(&path);

        let updated = file
            .update(&dictionary("词典", "lexicon"))
            .expect("explicit update");
        assert_eq!(updated.kind, UpdateKind::Updated);
        assert_eq!(updated.previous.as_ref().expect("previous").entries, 1);
        assert_eq!(updated.new.entries, 1);
        assert_eq!(updated.backup.as_deref(), Some(file.backup_path()));
        assert_eq!(english(&path, "词典"), "lexicon");
        assert_eq!(english(file.backup_path(), "词典"), "dictionary");
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn invalid_new_image_is_rejected_without_touching_the_old_dictionary() {
        let path = unique("invalid-new");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "old"))
            .expect("initial dictionary");

        let error = file
            .write_image(b"this is not an mldict image", WriteMode::Update)
            .unwrap_err();
        assert!(matches!(error, StoreError::Mldict(_)), "{error}");
        assert_eq!(english(&path, "词典"), "old");
        assert!(!file.backup_path().exists());
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn update_requires_a_valid_existing_target() {
        let missing = unique("missing");
        cleanup(&missing);
        let file = DictionaryFile::new(&missing).expect("handle");
        let error = file
            .update(&dictionary("词典", "new"))
            .unwrap_err();
        assert!(matches!(error, StoreError::NotFound(_)), "{error}");
        assert!(!missing.exists());
        assert_no_leftovers(&missing);

        let unrelated = unique("unrelated");
        cleanup(&unrelated);
        fs::write(&unrelated, b"user data, not a dictionary").expect("write unrelated file");
        let file = DictionaryFile::new(&unrelated).expect("handle");
        let error = file
            .update(&dictionary("词典", "new"))
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidTarget { .. }), "{error}");
        assert_eq!(
            fs::read(&unrelated).expect("read unrelated"),
            b"user data, not a dictionary"
        );

        let error = file
            .create(&dictionary("词典", "new"))
            .unwrap_err();
        assert!(matches!(error, StoreError::AlreadyExists(_)), "{error}");
        assert_no_leftovers(&unrelated);

        cleanup(&missing);
        cleanup(&unrelated);
    }

    #[test]
    fn an_unrelated_backup_file_aborts_the_update_and_survives() {
        let path = unique("backup-conflict");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "old"))
            .expect("initial dictionary");
        fs::write(file.backup_path(), b"user backup, not a dictionary")
            .expect("write unrelated backup");

        let error = file
            .update(&dictionary("词典", "new"))
            .unwrap_err();
        assert!(matches!(error, StoreError::BackupConflict(_)), "{error}");
        assert_eq!(english(&path, "词典"), "old");
        assert_eq!(
            fs::read(file.backup_path()).expect("read unrelated backup"),
            b"user backup, not a dictionary"
        );
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn explicit_restore_recovers_the_previous_version() {
        let path = unique("restore");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "v1"))
            .expect("initial dictionary");
        file.update(&dictionary("词典", "v2"))
            .expect("update to v2");
        assert_eq!(english(&path, "词典"), "v2");

        let restored = file.restore().expect("restore backup");
        assert_eq!(restored.kind, UpdateKind::Restored);
        assert!(restored.previous.is_some());
        assert_eq!(restored.backup.as_deref(), Some(file.backup_path()));
        assert_eq!(english(&path, "词典"), "v1");
        assert_eq!(english(file.backup_path(), "词典"), "v1");
        assert_no_leftovers(&path);

        // Restore can recreate a target that was moved away after a failure.
        fs::remove_file(&path).expect("remove target");
        let recovered = file.restore().expect("restore into missing target");
        assert!(recovered.previous.is_none());
        assert_eq!(english(&path, "词典"), "v1");
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn a_held_lock_rejects_a_second_writer_until_released() {
        let path = unique("lock");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "v1"))
            .expect("initial dictionary");

        let guard = file.acquire_lock().expect("take lock");
        assert!(file.lock_path().exists());

        let error = file
            .update(&dictionary("词典", "v2"))
            .unwrap_err();
        assert!(matches!(error, StoreError::ConcurrentWrite(_)), "{error}");
        assert_eq!(english(&path, "词典"), "v1");
        assert!(
            file.lock_path().exists(),
            "a foreign lock must not be removed"
        );

        drop(guard);
        assert!(!file.lock_path().exists(), "the guard removes its lock");
        file.update(&dictionary("词典", "v2"))
            .expect("update after release");
        assert_eq!(english(&path, "词典"), "v2");
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn concurrent_thread_writer_is_rejected_while_the_lock_is_held() {
        let path = unique("concurrent");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "v1"))
            .expect("initial dictionary");

        let guard = file.acquire_lock().expect("take lock");
        let thread_file = file.clone();
        let outcome = thread::spawn(move || thread_file.update(&dictionary("词典", "thread")))
            .join()
            .expect("writer thread");
        let error = outcome.unwrap_err();
        assert!(matches!(error, StoreError::ConcurrentWrite(_)), "{error}");
        drop(guard);

        assert_eq!(english(&path, "词典"), "v1");
        assert_no_leftovers(&path);
        cleanup(&path);
    }

    #[test]
    fn cancellation_after_temporary_validation_keeps_the_old_dictionary() {
        let path = unique("cancel");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "old"))
            .expect("initial dictionary");

        let prefix = temp_prefix(&path);
        let dir = parent_dir(&path).to_path_buf();
        let cancel = move || {
            fs::read_dir(&dir)
                .map(|entries| {
                    entries.flatten().any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(&prefix)
                    })
                })
                .unwrap_or(false)
        };

        let error = file
            .write_with_cancel(&dictionary("词典", "new"), WriteMode::Update, &cancel)
            .unwrap_err();
        assert!(matches!(error, StoreError::Cancelled), "{error}");
        assert_eq!(english(&path, "词典"), "old");
        assert!(!file.backup_path().exists());
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn a_live_mapped_reader_keeps_the_old_snapshot_across_an_update() {
        let path = unique("mapped-reader");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "old"))
            .expect("initial dictionary");

        let mapped = MappedDictionary::open(&path).expect("open mapping");
        assert_eq!(
            mapped
                .query_exact("词典")
                .expect("query")
                .expect("headword")
                .senses[0]
                .en,
            "old"
        );
        #[cfg(windows)]
        {
            assert!(mapped.is_memory_mapped());
            assert!(
                fs::write(&path, b"x").is_err(),
                "the live read-only mapping must deny direct writes"
            );
        }

        file.update(&dictionary("词典", "new"))
            .expect("atomic update while mapped");
        assert_eq!(
            mapped
                .query_exact("词典")
                .expect("query old mapping")
                .expect("headword")
                .senses[0]
                .en,
            "old",
            "the live mapping must keep the old bytes"
        );
        let refreshed = MappedDictionary::open(&path).expect("reopen mapping");
        assert_eq!(
            refreshed
                .query_exact("词典")
                .expect("query new mapping")
                .expect("headword")
                .senses[0]
                .en,
            "new"
        );

        drop(refreshed);
        drop(mapped);
        assert_no_leftovers(&path);
        cleanup(&path);
    }

    #[test]
    fn atomic_boolean_can_drive_cancellation() {
        let path = unique("cancel-bool");
        cleanup(&path);
        let file = DictionaryFile::new(&path).expect("handle");
        file.create(&dictionary("词典", "old"))
            .expect("initial dictionary");

        let cancelled = AtomicBool::new(true);
        let error = file
            .write_with_cancel(&dictionary("词典", "new"), WriteMode::Update, &cancelled)
            .unwrap_err();
        assert!(matches!(error, StoreError::Cancelled), "{error}");
        assert_eq!(english(&path, "词典"), "old");
        assert_no_leftovers(&path);

        cleanup(&path);
    }

    #[test]
    fn remove_with_backup_keeps_a_valid_deleted_copy_and_refuses_conflicts() {
        let path = unique("delete");
        let file = DictionaryFile::new(&path).unwrap();
        file.create(&dictionary("词典", "dictionary")).unwrap();
        let before = fs::read(&path).expect("read created dictionary");
        let backup = file.remove_with_backup().expect("remove to backup");
        assert_eq!(backup, file.deleted_backup_path());
        assert!(!path.exists(), "removed target must disappear");
        assert_eq!(fs::read(&backup).expect("read deleted backup"), before);
        assert!(file.backup_path().exists() == false);
        assert!(matches!(
            file.remove_with_backup(),
            Err(StoreError::NotFound(_))
        ));
        cleanup(&path);
        let _ = fs::remove_file(&backup);

        let path = unique("delete-conflict");
        let file = DictionaryFile::new(&path).unwrap();
        file.create(&dictionary("词典", "dictionary")).unwrap();
        fs::write(file.deleted_backup_path(), b"keep me").unwrap();
        assert!(matches!(
            file.remove_with_backup(),
            Err(StoreError::BackupConflict(_))
        ));
        assert!(path.exists(), "a conflicting backup leaves the target in place");
        assert_eq!(fs::read(file.deleted_backup_path()).unwrap(), b"keep me");
        cleanup(&path);
        let _ = fs::remove_file(file.deleted_backup_path());
    }

}
