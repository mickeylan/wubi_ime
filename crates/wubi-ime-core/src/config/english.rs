use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAX_WORD_BYTES: usize = 64;
const MAX_WORDS: usize = 10_000;
const MAX_FILE_BYTES: u64 = (MAX_WORD_BYTES as u64 + 1) * MAX_WORDS as u64;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Persistent, per-user English word list, separate from registry settings.
#[derive(Clone, Debug)]
pub struct EnglishStore {
    path: PathBuf,
}

impl EnglishStore {
    /// Store under `%APPDATA%\WubiIME`, or `None` when AppData is unavailable.
    pub fn user() -> Option<Self> {
        let base = std::env::var_os("APPDATA").filter(|value| !value.is_empty())?;
        Some(Self { path: PathBuf::from(base).join("WubiIME").join("english.txt") })
    }

    pub fn load(&self) -> io::Result<Vec<String>> {
        // Writers publish by atomic rename. Never block a TSF focus change on their lock.
        read_words(&self.path).or_else(|err| {
            if err.kind() == io::ErrorKind::NotFound { Ok(Vec::new()) } else { Err(err) }
        })
    }

    pub fn record(&self, word: &str) -> io::Result<()> {
        validate_word(word)?;
        let _lock = Lock::acquire(&self.path)?;
        let mut words = self.load()?;
        if !words.iter().any(|existing| existing.eq_ignore_ascii_case(word)) {
            if words.len() == MAX_WORDS {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "English word limit exceeded"));
            }
            words.push(word.to_owned());
            atomic_write(&self.path, &words)?;
        }
        Ok(())
    }

    pub fn replace(&self, words: &[String]) -> io::Result<()> {
        validate_words(words)?;
        let _lock = Lock::acquire(&self.path)?;
        atomic_write(&self.path, words)
    }

    pub fn clear(&self) -> io::Result<()> {
        self.replace(&[])
    }

    pub fn import(&self, path: &Path) -> io::Result<()> {
        let words = read_words(path)?;
        self.replace(&words)
    }

    pub fn export(&self, path: &Path) -> io::Result<()> {
        let words = self.load()?;
        atomic_write(path, &words)
    }
}

fn validate_word(word: &str) -> io::Result<()> {
    let valid = !word.is_empty()
        && word.len() <= MAX_WORD_BYTES
        && word.is_ascii()
        && word.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\'' || b == b'-')
        && word.bytes().any(|b| b.is_ascii_alphabetic());
    if valid { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid English word")) }
}

fn validate_words(words: &[String]) -> io::Result<()> {
    if words.len() > MAX_WORDS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "English word limit exceeded"));
    }
    words.iter().try_for_each(|word| validate_word(word))
}

fn read_words(path: &Path) -> io::Result<Vec<String>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "English word file is too large"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "English word file is too large"));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "English word file is not UTF-8"))?;
    let words: Vec<String> = text.lines().map(str::to_owned).collect();
    validate_words(&words).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "English word file is invalid"))?;
    Ok(words)
}

fn atomic_write(path: &Path, words: &[String]) -> io::Result<()> {
    validate_words(words)?;
    let parent = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".english-{}-{id}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| {
        for word in words {
            file.write_all(word.as_bytes())?;
            file.write_all(b"\n")?;
        }
        file.sync_all()?;
        drop(file);
        replace_file(&temp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&temp); }
    result
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> { fs::rename(from, to) }

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    const MOVEFILE_REPLACE_EXISTING: u32 = 1;
    const MOVEFILE_WRITE_THROUGH: u32 = 8;
    #[link(name = "kernel32")]
    extern "system" { fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32; }
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        Err(io::Error::last_os_error())
    } else { Ok(()) }
}

struct Lock { path: PathBuf }
impl Lock {
    fn acquire(data: &Path) -> io::Result<Self> {
        let parent = data.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
        fs::create_dir_all(parent)?;
        let path = parent.join("english.lock");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Err(error) => return Err(error),
            }
        }
    }
}
impl Drop for Lock { fn drop(&mut self) { let _ = fs::remove_file(&self.path); } }

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (EnglishStore, PathBuf) {
        let root = std::env::temp_dir().join(format!("wubi-english-test-{}-{name}-{}", std::process::id(), TEMP_ID.fetch_add(1, Ordering::Relaxed)));
        (EnglishStore { path: root.join("english.txt") }, root)
    }

    #[test]
    fn lifecycle_and_validation() {
        let (store, root) = store("lifecycle");
        assert!(store.load().unwrap().is_empty());
        store.record("Hello").unwrap();
        store.record("Hello").unwrap();
        store.record("can't").unwrap();
        assert_eq!(store.load().unwrap(), ["Hello", "can't"]);
        assert_eq!(store.record("bad word").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        store.clear().unwrap();
        assert!(store.load().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_export_and_invalid_data() {
        let (store, root) = store("transfer");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.txt");
        fs::write(&source, b"alpha\nbeta\n").unwrap();
        store.import(&source).unwrap();
        assert!(store.import(&root.join("absent.txt")).is_err());
        let exported = root.join("out.txt");
        store.export(&exported).unwrap();
        assert_eq!(fs::read_to_string(exported).unwrap(), "alpha\nbeta\n");
        fs::write(&source, b"not a word\n").unwrap();
        assert_eq!(store.import(&source).unwrap_err().kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(root).unwrap();
    }
}
