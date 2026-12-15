//! Testable user-table application layer. Paths are injected except for the two
//! small Windows path helpers used by the settings executable.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use wubi_lex::user_table::UserTable;
use wubi_lex::user_table_store::{UserTableSnapshot, UserTableStore};
#[cfg(test)]
use wubi_lex::user_table_store::ValidatedBackup;
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

pub struct TableManager {
    pub store: UserTableStore,
    pub snapshot: UserTableSnapshot,
    pub system: Lexicon,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub code: String,
    pub word: String,
    pub user: bool,
}

impl TableManager {
    pub fn open(user_path: PathBuf, system_path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(system_path)?;
        let system = Lexicon::from_yaml(&text)
            .map_err(|e| io::Error::new(ErrorKind::InvalidData, e.to_string()))?;
        let store = UserTableStore::new(user_path);
        let snapshot = store.load()?;
        Ok(Self {
            store,
            snapshot,
            system,
        })
    }

    pub fn rows(&self, query: &str) -> Vec<Row> {
        let query = query.trim().to_lowercase();
        let combined = self.snapshot.table.apply(&self.system);
        let added = self.snapshot.table.additions();
        let mut rows: Vec<Row> = combined
            .entries()
            .iter()
            .filter_map(|entry| {
                let code = combined.code(entry);
                let word = combined.word(entry);
                (query.is_empty() || code.contains(&query) || word.contains(&query)).then(|| Row {
                    user: added.get(&code).is_some_and(|words| words.contains(&word)),
                    code,
                    word,
                })
            })
            .collect();
        // Stable sort keeps the effective candidate order within each code.
        rows.sort_by(|a, b| (a.code != query, &a.code).cmp(&(b.code != query, &b.code)));
        rows
    }

    pub fn add(&mut self, code: &str, word: &str) -> io::Result<()> {
        self.snapshot.table.add(code.trim(), word.trim())?;
        self.save()
    }
    pub fn replace(&mut self, old: &Row, code: &str, word: &str) -> io::Result<()> {
        self.snapshot
            .table
            .replace(&old.code, &old.word, code.trim(), word.trim())?;
        self.save()
    }
    pub fn delete(&mut self, row: &Row) -> io::Result<()> {
        self.snapshot.table.delete(&row.code, &row.word)?;
        self.save()
    }
    pub fn move_by(&mut self, row: &Row, delta: isize) -> io::Result<()> {
        let mut words: Vec<String> = self
            .snapshot
            .table
            .apply(&self.system)
            .lookup_exact(&row.code)
            .into_iter()
            .map(|c| c.word)
            .collect();
        let Some(at) = words.iter().position(|w| w == &row.word) else {
            return Ok(());
        };
        let to = (at as isize + delta).clamp(0, words.len().saturating_sub(1) as isize) as usize;
        words.swap(at, to);
        self.snapshot.table.set_order(&row.code, words)?;
        self.save()
    }
    pub fn generated_wubi(&self, word: &str) -> Option<String> {
        let index = ReverseIndex::new(&self.system);
        let word = word.trim();
        if let Some(code) = index.code(word) { return Some(code); }
        let chars: Vec<_> = word.chars().collect();
        let parts = match chars.len() {
            0 | 1 => return None,
            2 => [(0, 2), (1, 2), (0, 0), (0, 0)],
            3 => [(0, 1), (1, 1), (2, 2), (0, 0)],
            n => [(0, 1), (1, 1), (2, 1), (n - 1, 1)],
        };
        let mut result = String::new();
        for (i, count) in parts {
            if count > 0 { result.push_str(index.code(&chars[i].to_string())?.get(..count)?); }
        }
        Some(result)
    }
    /// Generate jianpin through the public Microsoft-pinyin reverse lookup API.
    pub fn generated_jianpin(word: &str) -> Option<String> {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        let lex = PinyinLexicon::open(PathBuf::from(windir).join(r"InputMethod\CHS\ChsPinyin.lex"))
            .ok()?;
        Self::initials(&lex, word.trim())
    }
    fn initials(lex: &PinyinLexicon, word: &str) -> Option<String> {
        if word.is_empty() { return None; }
        if let Some(full) = lex.pinyin_of(word) {
            if let Some(code) = lex.initials_for(full, word) { return Some(code.to_owned()); }
        }
        word.chars().map(|c| lex.pinyin_of(&c.to_string())?.chars().next()).collect()
    }
    pub fn export_tsv(&self, path: &Path) -> io::Result<()> {
        let mut text = String::from("# WubiIME visible entries\n");
        for row in self.rows("") {
            text.push_str(&format!("{}\t{}\n", row.code, row.word));
        }
        fs::write(path, text)
    }
    pub fn import_tsv(&mut self, path: &Path) -> io::Result<usize> {
        let text = fs::read_to_string(path)?;
        let mut staged = self.snapshot.table.clone();
        let mut count = 0;
        for (line_no, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (code, word) = line.split_once('\t').ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("第 {} 行缺少制表符", line_no + 1),
                )
            })?;
            staged.add(code.trim(), word.trim())?;
            count += 1;
        }
        self.snapshot.table = staged;
        self.save()?;
        Ok(count)
    }
    #[cfg(test)]
    pub fn backup(&self, path: &Path) -> io::Result<()> {
        self.store.backup_to(path)
    }
    #[cfg(test)]
    pub fn restore(&mut self, path: &Path) -> io::Result<Option<PathBuf>> {
        let backup = ValidatedBackup::open(path)?;
        let target = self.store.prepare_restore()?;
        let preserved = self.store.restore(&target, &backup)?;
        self.snapshot = self.store.load()?;
        Ok(preserved)
    }
    #[cfg(test)]
    pub fn reset(&mut self) -> io::Result<()> {
        self.snapshot.table = UserTable::default();
        self.save()
    }
    fn save(&mut self) -> io::Result<()> {
        if let Err(e) = self.store.save(&mut self.snapshot) {
            self.snapshot = self.store.load()?;
            return Err(e);
        }
        Ok(())
    }
    pub fn summary(table: &UserTable) -> String {
        let count = |m: &BTreeMap<String, Vec<String>>| m.values().map(Vec::len).sum::<usize>();
        format!(
            "新增 {} 条，删除 {} 条，排序 {} 组",
            count(table.additions()),
            count(table.deletions()),
            table.ordering().len()
        )
    }
}

pub fn user_table_path() -> io::Result<PathBuf> {
    let root = std::env::var_os("APPDATA")
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "找不到 APPDATA"))?;
    Ok(PathBuf::from(root).join("WubiIME").join("user_dict.yaml"))
}

pub fn system_table_path() -> io::Result<PathBuf> {
    let installed = std::env::current_exe()?
        .parent()
        .unwrap_or(Path::new("."))
        .join("wubi.yaml");
    if installed.is_file() {
        return Ok(installed);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/wubi.yaml");
    if dev.is_file() {
        Ok(dev)
    } else {
        Err(io::Error::new(
            ErrorKind::NotFound,
            "找不到系统码表 wubi.yaml",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/settings-table-tests")
                .join(format!(
                    "{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn edit_search_order_backup_restore_reset() {
        let t = Temp::new();
        let sys = t.0.join("wubi.yaml");
        fs::write(&sys, "a: [工, 式]\nwq: 你\n").unwrap();
        let mut m = TableManager::open(t.0.join("user.yaml"), &sys).unwrap();
        m.add("a", "新").unwrap();
        assert!(m.rows("新")[0].user);
        assert_eq!(m.generated_wubi("你").as_deref(), Some("wq"));
        m.move_by(&m.rows("新")[0], -1).unwrap();
        assert_eq!(
            m.snapshot.table.apply(&m.system).lookup_exact("a")[1].word,
            "新"
        );
        assert_eq!(m.rows("a")[1].word, "新");
        assert_eq!(m.generated_wubi("你你").as_deref(), Some("wqwq"));
        let lex = PinyinLexicon::from_words(&[("shang hai", "上海")]);
        assert_eq!(TableManager::initials(&lex, "上海").as_deref(), Some("sh"));
        let backup = t.0.join("backup.yaml");
        m.backup(&backup).unwrap();
        m.delete(&m.rows("新")[0]).unwrap();
        assert!(m.rows("新").is_empty());
        assert!(m.restore(&backup).unwrap().is_some());
        assert!(!m.rows("新").is_empty());
        m.reset().unwrap();
        assert!(m.rows("新").is_empty());
    }
    #[test]
    fn tsv_round_trip_imports_visible_entries() {
        let t = Temp::new();
        let sys = t.0.join("wubi.yaml");
        fs::write(&sys, "wq: 你\n").unwrap();
        let mut m = TableManager::open(t.0.join("user.yaml"), &sys).unwrap();
        let out = t.0.join("entries.tsv");
        fs::write(&out, "ab\t新\ninvalid").unwrap();
        assert!(m.import_tsv(&out).is_err());
        assert!(m.rows("新").is_empty());
        m.export_tsv(&out).unwrap();
        m.import_tsv(&out).unwrap();
        assert_eq!(m.rows("你").len(), 1);
    }
}
