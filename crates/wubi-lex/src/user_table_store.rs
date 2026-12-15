//! Path-injected persistence for `UserTable`. No environment variables, registry
//! or learning files are accessed here. Settings/TSF integration supplies paths.
//!
//! Writers cooperate through a sibling create-new lock and compare the exact
//! loaded bytes before committing. Stale locks are reported, never removed by
//! another writer. A restore accepts the already inspected backup, not a path
//! that could change after confirmation. File sync + sibling rename avoids a
//! truncate/delete window, including when replacing an existing Windows file.
//! Do not remove a lock while any writer may be active. This is a cooperative
//! protocol, not protection against external editors. Directory entries are not
//! flushed: atomic IO-failure protection is not a power-loss durability promise.

use crate::user_table::{invalid, UserTable, MAX_USER_TABLE_BYTES};
use crate::Lexicon;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct UserTableStore {
    path: PathBuf,
}

#[derive(Debug)]
pub struct UserTableSnapshot {
    pub table: UserTable,
    path: PathBuf,
    original: Option<Vec<u8>>,
}

/// Raw destination revision captured before confirmation. Unlike `load`, this
/// does not need a valid live table, so a corrupt live file is recoverable too.
#[derive(Debug)]
pub struct RestoreTarget {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

/// Immutable validated content suitable for displaying a restore confirmation.
#[derive(Debug)]
pub struct ValidatedBackup {
    table: UserTable,
    bytes: Vec<u8>,
}

impl ValidatedBackup {
    pub fn table(&self) -> &UserTable {
        &self.table
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let bytes = read_optional(path.as_ref())?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "找不到备份文件"))?;
        let table = decode(&bytes)?;
        Ok(Self { table, bytes })
    }
}

impl UserTableStore {
    /// This API deliberately does not choose/create an APPDATA location.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> io::Result<UserTableSnapshot> {
        let original = read_optional(&self.path)?;
        let table = match &original {
            Some(bytes) => decode(bytes)?,
            None => UserTable::default(),
        };
        Ok(UserTableSnapshot {
            table,
            path: self.path.clone(),
            original,
        })
    }

    pub fn save(&self, snapshot: &mut UserTableSnapshot) -> io::Result<()> {
        let bytes = encode(&snapshot.table)?;
        let _lock = self.lock()?;
        self.check_revision(&snapshot.path, &snapshot.original)?;
        atomic_write(&self.path, &bytes)?;
        snapshot.original = Some(bytes);
        Ok(())
    }

    /// Back up the persisted overlay only. This never rewrites the source or
    /// includes the system table, pinyin learning, settings or other user files.
    pub fn backup_to(&self, destination: impl AsRef<Path>) -> io::Result<()> {
        let destination = destination.as_ref();
        if same_location(destination, &self.path)?
            || same_location(destination, &sibling(&self.path, ".lock"))?
        {
            return Err(invalid("备份位置不能覆盖当前用户码表或写入锁"));
        }
        let snapshot = self.load()?;
        let bytes = encode(&snapshot.table)?;
        atomic_write(destination, &bytes)
    }

    pub fn prepare_restore(&self) -> io::Result<RestoreTarget> {
        Ok(RestoreTarget {
            path: self.path.clone(),
            original: read_optional(&self.path)?,
        })
    }

    /// Call only AFTER the UI has confirmed the inspected `backup` and captured
    /// `target`. Returns the preserved original's path, or None for a previously
    /// missing user table. Reload editable snapshots after success. A failure
    /// may leave a safety copy, but never changes any caller snapshot.
    pub fn restore(
        &self,
        target: &RestoreTarget,
        backup: &ValidatedBackup,
    ) -> io::Result<Option<PathBuf>> {
        let _lock = self.lock()?;
        self.check_revision(&target.path, &target.original)?;
        let previous = match &target.original {
            Some(bytes) => Some(write_unique(&self.path, "before-restore.yaml", bytes)?),
            None => None,
        };
        atomic_write(&self.path, &backup.bytes)?;
        Ok(previous)
    }

    fn lock(&self) -> io::Result<WriteLock> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let path = sibling(&self.path, ".lock");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    io::Error::new(
                        ErrorKind::WouldBlock,
                        "用户码表正在写入或存在遗留锁，请先检查后重试",
                    )
                } else {
                    e
                }
            })?;
        Ok(WriteLock {
            path,
            file: Some(file),
        })
    }

    fn check_revision(&self, path: &Path, original: &Option<Vec<u8>>) -> io::Result<()> {
        if self.path != path {
            return Err(invalid("快照不属于此用户码表"));
        }
        if &read_optional(&self.path)? != original {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "用户码表已被其他窗口修改，请重新加载",
            ));
        }
        Ok(())
    }
}

/// A refreshable reader for a single base/overlay pair. A corrupt or unreadable
/// update returns an error without changing the last valid Arc. Consumers can
/// keep an old Arc during composition, then rebuild reverse/mix indexes from
/// the new Arc together at a safe boundary. Poll scheduling belongs to TSF.
pub struct UserTableCache {
    base: Arc<Lexicon>,
    current: Arc<Lexicon>,
    original: Option<Vec<u8>>,
}

impl UserTableCache {
    pub fn new(base: Arc<Lexicon>) -> Self {
        Self {
            current: base.clone(),
            base,
            original: None,
        }
    }
    pub fn lexicon(&self) -> Arc<Lexicon> {
        self.current.clone()
    }

    pub fn refresh(&mut self, store: &UserTableStore) -> io::Result<bool> {
        let snapshot = store.load()?;
        if snapshot.original == self.original {
            return Ok(false);
        }
        let next = if snapshot.table == UserTable::default() {
            self.base.clone()
        } else {
            Arc::new(snapshot.table.apply(&self.base))
        };
        self.current = next;
        self.original = snapshot.original;
        Ok(true)
    }
}

struct WriteLock {
    path: PathBuf,
    file: Option<File>,
}
impl Drop for WriteLock {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn decode(bytes: &[u8]) -> io::Result<UserTable> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("用户码表不是 UTF-8"))?;
    UserTable::from_yaml(text)
}

fn encode(table: &UserTable) -> io::Result<Vec<u8>> {
    let bytes = table.to_yaml().into_bytes();
    if bytes.len() > MAX_USER_TABLE_BYTES {
        return Err(invalid("用户码表过大"));
    }
    Ok(bytes)
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_USER_TABLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_USER_TABLE_BYTES {
        return Err(invalid("用户码表过大"));
    }
    Ok(Some(bytes))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().into();
    name.push(suffix);
    PathBuf::from(name)
}

fn same_location(a: &Path, b: &Path) -> io::Result<bool> {
    fn resolve(path: &Path) -> io::Result<PathBuf> {
        if path.exists() {
            fs::canonicalize(path)
        } else {
            std::path::absolute(path)
        }
    }
    let a = resolve(a)?;
    let b = resolve(b)?;
    #[cfg(windows)]
    {
        Ok(a.as_os_str().to_string_lossy().to_uppercase()
            == b.as_os_str().to_string_lossy().to_uppercase())
    }
    #[cfg(not(windows))]
    {
        Ok(a == b)
    }
}

fn write_unique(path: &Path, kind: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    // create_new prevents collisions with stale staging/safety files. No file
    // created by another process is ever removed or truncated.
    for _ in 0..32 {
        let serial = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let tmp = sibling(path, &format!(".{}-{serial}.{kind}", std::process::id()));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        return Ok(tmp);
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "无法创建唯一码表临时文件",
    ))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = write_unique(path, "tmp", bytes)?;
    // std::fs::rename replaces an existing file on Windows as well as Unix.
    // Never remove the destination first. Closing tmp before rename also
    // avoids Windows sharing violations from our own write handle.
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            // All fixtures stay under the workspace, not real APPDATA/TEMP.
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/user-table-tests");
            fs::create_dir_all(&root).unwrap();
            loop {
                let path = root.join(format!(
                    "{}-{}",
                    std::process::id(),
                    NEXT_FILE.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            }
        }
        fn store(&self) -> UserTableStore {
            UserTableStore::new(self.0.join("WubiIME/user_table.yaml"))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn backup_restore_round_trip_preserves_tombstones_order_and_original() {
        let tmp = Temp::new();
        let store = tmp.store();
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("aa", "自定义").unwrap();
        snapshot.table.delete("a", "工").unwrap();
        snapshot
            .table
            .set_order("aa", vec!["自定义".into(), "式".into()])
            .unwrap();
        store.save(&mut snapshot).unwrap();
        let wanted = snapshot.table.clone();
        let saved = fs::read(store.path()).unwrap();
        let backup = tmp.0.join("我的备份.yaml");
        fs::write(&backup, "旧备份").unwrap();
        store.backup_to(&backup).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), saved);
        snapshot.table = UserTable::default();
        snapshot.table.add("b", "另一份").unwrap();
        store.save(&mut snapshot).unwrap(); // Overwrite an existing live file.
        let before_restore = fs::read(store.path()).unwrap();
        let inspected = ValidatedBackup::open(&backup).unwrap();
        assert_eq!(inspected.table(), &wanted);
        let target = store.prepare_restore().unwrap();
        let previous = store.restore(&target, &inspected).unwrap().unwrap();
        snapshot = store.load().unwrap();
        assert_eq!(snapshot.table, wanted);
        assert_eq!(store.load().unwrap().table, wanted);
        assert_eq!(fs::read(store.path()).unwrap(), saved);
        assert_eq!(fs::read(previous).unwrap(), before_restore);
        let base = Lexicon::from_yaml("a: 工\naa: 式\n").unwrap();
        let combined = snapshot.table.apply(&base);
        assert!(combined.lookup_exact("a").is_empty());
        assert_eq!(
            combined
                .lookup_exact("aa")
                .iter()
                .map(|c| c.word.as_str())
                .collect::<Vec<_>>(),
            ["自定义", "式"]
        );
    }

    #[test]
    fn corrupt_truncated_and_unknown_backups_do_not_touch_live_data() {
        let tmp = Temp::new();
        let store = tmp.store();
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("a", "用户").unwrap();
        store.save(&mut snapshot).unwrap();
        let before = fs::read(store.path()).unwrap();
        let text = String::from_utf8(before.clone()).unwrap();
        let backup = tmp.0.join("broken.yaml");
        for broken in [
            text.replace("用户", "损坏"),
            text[..text.len() - 1].to_string(),
            text.replace("v1", "v2"),
            "a: 非备份".into(),
        ] {
            fs::write(&backup, broken).unwrap();
            assert!(ValidatedBackup::open(&backup).is_err());
            assert_eq!(fs::read(store.path()).unwrap(), before);
            assert_eq!(
                fs::read_dir(store.path().parent().unwrap())
                    .unwrap()
                    .count(),
                1
            );
        }
        fs::write(&backup, [0xff, 0xfe]).unwrap();
        assert!(ValidatedBackup::open(&backup).is_err());
        assert_eq!(fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn validated_backup_does_not_change_after_confirmation_and_restore_handles_missing_live() {
        let tmp = Temp::new();
        let store = tmp.store();
        let backup = tmp.0.join("backup.yaml");
        let mut table = UserTable::default();
        table.add("a", "原备份").unwrap();
        fs::write(&backup, table.to_yaml()).unwrap();
        let inspected = ValidatedBackup::open(&backup).unwrap();
        fs::write(&backup, "changed after inspection").unwrap();
        let target = store.prepare_restore().unwrap();
        assert_eq!(store.restore(&target, &inspected).unwrap(), None);
        assert_eq!(store.load().unwrap().table, table);
    }

    #[test]
    fn stale_snapshots_and_locks_reject_writes_without_losing_data() {
        let tmp = Temp::new();
        let store = tmp.store();
        let mut first = store.load().unwrap();
        let mut stale = store.load().unwrap();
        let stale_target = store.prepare_restore().unwrap();
        first.table.add("a", "先保存").unwrap();
        store.save(&mut first).unwrap();
        let before = fs::read(store.path()).unwrap();
        stale.table.add("b", "冲突").unwrap();
        assert_eq!(
            store.save(&mut stale).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        let backup = tmp.0.join("backup.yaml");
        store.backup_to(&backup).unwrap();
        let inspected = ValidatedBackup::open(&backup).unwrap();
        assert_eq!(
            store.restore(&stale_target, &inspected).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        assert_eq!(fs::read(store.path()).unwrap(), before);
        let lock = store.lock().unwrap();
        assert_eq!(
            store.save(&mut first).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        drop(lock);
        store.save(&mut first).unwrap();
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert!(!sibling(store.path(), ".lock").exists());
    }

    #[test]
    fn refresh_is_content_based_and_keeps_last_valid_snapshot_on_failure() {
        let tmp = Temp::new();
        let store = tmp.store();
        let base = Arc::new(Lexicon::from_yaml("a: [工, 式]\n").unwrap());
        let mut cache = UserTableCache::new(base.clone());
        assert!(!cache.refresh(&store).unwrap());
        let mut snapshot = store.load().unwrap();
        snapshot.table.delete("a", "工").unwrap();
        snapshot.table.add("a", "新").unwrap();
        snapshot.table.set_order("a", vec!["新".into()]).unwrap();
        store.save(&mut snapshot).unwrap();
        assert!(cache.refresh(&store).unwrap());
        assert!(!cache.refresh(&store).unwrap());
        let old = cache.lexicon();
        assert_eq!(old.lookup("a")[0].word, "新");
        fs::write(store.path(), "corrupted update").unwrap();
        assert!(cache.refresh(&store).is_err());
        assert!(Arc::ptr_eq(&cache.lexicon(), &old));
        // Returning to a missing overlay (default) creates no learning/settings writes.
        fs::remove_file(store.path()).unwrap();
        assert!(cache.refresh(&store).unwrap());
        assert!(Arc::ptr_eq(&cache.lexicon(), &base));
        assert_eq!(old.lookup("a")[0].word, "新");
        assert_eq!(base.lookup("a")[0].word, "工");
    }

    #[test]
    fn backup_cannot_target_live_file_and_failed_destination_preserves_existing_data() {
        let tmp = Temp::new();
        let store = tmp.store();
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("a", "工").unwrap();
        store.save(&mut snapshot).unwrap();
        let before = fs::read(store.path()).unwrap();
        assert!(store.backup_to(store.path()).is_err());
        assert!(store.backup_to(sibling(store.path(), ".lock")).is_err());
        let directory = tmp.0.join("directory");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("keep"), "保留").unwrap();
        assert!(store.backup_to(&directory).is_err());
        assert_eq!(fs::read_to_string(directory.join("keep")).unwrap(), "保留");
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 2); // WubiIME + directory, no tmp leak.
    }

    #[test]
    fn corrupt_live_table_can_be_restored_without_losing_the_corrupt_original() {
        let tmp = Temp::new();
        let store = tmp.store();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        let corrupt = [0xff, 0xfe, 0, 42];
        fs::write(store.path(), corrupt).unwrap();
        assert!(store.load().is_err());
        let backup = tmp.0.join("backup.yaml");
        let mut wanted = UserTable::default();
        wanted.add("a", "恢复").unwrap();
        fs::write(&backup, wanted.to_yaml()).unwrap();
        let inspected = ValidatedBackup::open(&backup).unwrap();
        let target = store.prepare_restore().unwrap();
        let previous = store.restore(&target, &inspected).unwrap().unwrap();
        assert_eq!(store.load().unwrap().table, wanted);
        assert_eq!(fs::read(previous).unwrap(), corrupt);
    }

    #[cfg(windows)]
    #[test]
    fn failed_windows_replace_keeps_live_and_pre_restore_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = Temp::new();
        let store = tmp.store();
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("a", "原数据").unwrap();
        store.save(&mut snapshot).unwrap();
        let before = fs::read(store.path()).unwrap();
        let backup = tmp.0.join("backup.yaml");
        fs::write(&backup, UserTable::default().to_yaml()).unwrap();
        let inspected = ValidatedBackup::open(&backup).unwrap();
        // Permit reading the live file but deny delete/rename sharing.
        let target = store.prepare_restore().unwrap();
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(store.path())
            .unwrap();
        assert!(store.restore(&target, &inspected).is_err());
        assert_eq!(snapshot.table.additions()["a"], ["原数据"]);
        assert_eq!(fs::read(store.path()).unwrap(), before);
        drop(handle);
        let files: Vec<_> = fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 2); // live + preserved original; staging/lock cleaned.
        let previous = files.iter().find(|p| *p != store.path()).unwrap();
        assert_eq!(fs::read(previous).unwrap(), before);
    }
}
