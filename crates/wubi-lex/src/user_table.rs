//! User-only Wubi overrides. The system lexicon and pinyin learning stay separate.
//!
//! Identity is `(code, word)`: editing a system entry means deleting the old
//! identity and adding the new one. Ordering is explicit per concrete code;
//! `z` remains a query wildcard, never a stored code. The versioned YAML subset
//! includes additions, deletion tombstones and order, not just visible words.

use crate::{Entry, Lexicon, BUCKET_COUNT};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, ErrorKind};

const HEADER: &str = "# WubiIME user table v1\n# crc32: ";
pub const MAX_USER_TABLE_BYTES: usize = 32 * 1024 * 1024;
type Groups = BTreeMap<String, Vec<String>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserTable {
    added: Groups,
    deleted: Groups,
    order: Groups,
}

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn validate_code(code: &str) -> io::Result<()> {
    if code.is_empty() || code.len() > 4 || !code.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
        return Err(invalid("用户编码必须为 1～4 个小写 a-y 字母"));
    }
    Ok(())
}

fn validate_word(word: &str) -> io::Result<()> {
    if word.is_empty()
        || word.chars().any(char::is_control)
        || word.encode_utf16().count() > u16::MAX as usize
    {
        return Err(invalid(
            "词条不能为空、包含控制字符或超过 65535 个 UTF-16 单元",
        ));
    }
    Ok(())
}

fn remove(groups: &mut Groups, code: &str, word: &str) {
    if let Some(words) = groups.get_mut(code) {
        words.retain(|w| w != word);
        if words.is_empty() {
            groups.remove(code);
        }
    }
}

impl UserTable {
    pub fn additions(&self) -> &Groups {
        &self.added
    }
    pub fn deletions(&self) -> &Groups {
        &self.deleted
    }
    pub fn ordering(&self) -> &Groups {
        &self.order
    }

    /// Append a custom entry. Re-adding a deleted identity removes its tombstone.
    pub fn add(&mut self, code: &str, word: &str) -> io::Result<()> {
        validate_code(code)?;
        validate_word(word)?;
        remove(&mut self.deleted, code, word);
        let words = self.added.entry(code.into()).or_default();
        if !words.iter().any(|w| w == word) {
            words.push(word.into());
        }
        Ok(())
    }

    /// Hide only this concrete identity, including after a system-table upgrade.
    pub fn delete(&mut self, code: &str, word: &str) -> io::Result<()> {
        validate_code(code)?;
        validate_word(word)?;
        remove(&mut self.added, code, word);
        remove(&mut self.order, code, word);
        let words = self.deleted.entry(code.into()).or_default();
        if !words.iter().any(|w| w == word) {
            words.push(word.into());
            words.sort();
        }
        Ok(())
    }

    /// Validate both identities before changing anything.
    pub fn replace(
        &mut self,
        old_code: &str,
        old_word: &str,
        code: &str,
        word: &str,
    ) -> io::Result<()> {
        validate_code(old_code)?;
        validate_word(old_word)?;
        validate_code(code)?;
        validate_word(word)?;
        if (old_code, old_word) != (code, word) {
            self.delete(old_code, old_word)?;
            self.add(code, word)?;
        }
        Ok(())
    }

    /// Listed words come first. Unlisted/new system words retain their relative
    /// order and remain visible. Stale order references do not resurrect words.
    pub fn set_order(&mut self, code: &str, words: Vec<String>) -> io::Result<()> {
        validate_code(code)?;
        let mut seen = HashSet::new();
        for word in &words {
            validate_word(word)?;
            if !seen.insert(word) {
                return Err(invalid("同码排序包含重复词条"));
            }
        }
        if words.is_empty() {
            self.order.remove(code);
        } else {
            self.order.insert(code.into(), words);
        }
        Ok(())
    }

    /// Build a new snapshot, leaving the base untouched. Unaffected codes keep
    /// their original weights (including cross-code prefix/wildcard priority).
    /// Touched codes receive local ranks; exact-before-prefix and final word
    /// deduplication continue to be handled by the existing lookup engine.
    pub fn apply(&self, base: &Lexicon) -> Lexicon {
        let touched: BTreeSet<&str> = self
            .added
            .keys()
            .chain(self.deleted.keys())
            .chain(self.order.keys())
            .map(String::as_str)
            .collect();
        let mut result = Lexicon {
            raw: Vec::new(),
            entries: Vec::new(),
            buckets: std::array::from_fn(|_| 0..0),
            code_order: Vec::new(),
            checksum: 0,
            format_version: 0,
        };
        let mut changed: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
        for entry in base.entries() {
            let code = base.code(entry);
            let word = base.word(entry);
            if touched.contains(code.as_str()) {
                changed.entry(code).or_default().push((entry.weight, word));
            } else {
                append(&mut result, &code, &word, entry.weight);
            }
        }
        for code in touched {
            let mut words = changed.remove(code).unwrap_or_default();
            words.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            let mut seen = HashSet::new();
            let mut words: Vec<String> = words
                .into_iter()
                .map(|(_, w)| w)
                .filter(|w| seen.insert(w.clone()))
                .collect();
            if let Some(deleted) = self.deleted.get(code) {
                words.retain(|w| !deleted.contains(w));
            }
            if let Some(added) = self.added.get(code) {
                for word in added {
                    if !words.contains(word) {
                        words.push(word.clone());
                    }
                }
            }
            if let Some(order) = self.order.get(code) {
                words
                    .sort_by_key(|word| order.iter().position(|w| w == word).unwrap_or(usize::MAX));
            }
            for (rank, word) in words.iter().enumerate() {
                append(&mut result, code, word, rank as u32);
            }
        }
        result.entries.sort_by_key(|entry| entry.code[0]);
        let mut cursor = 0;
        for bucket in 0..BUCKET_COUNT {
            let start = cursor;
            while cursor < result.entries.len()
                && result.entries[cursor].code[0] == b'a' + bucket as u8
            {
                cursor += 1;
            }
            result.buckets[bucket] = start..cursor;
        }
        result.code_order = crate::format::build_code_order(&result.entries);
        result
    }

    /// A deterministic YAML subset. CRC32 detects accidental corruption, not
    /// malicious modifications/authenticity. All sections are mandatory.
    pub fn to_yaml(&self) -> String {
        let mut payload = String::from("version: 1\nadd:\n");
        write_groups(&mut payload, &self.added);
        payload.push_str("delete:\n");
        write_groups(&mut payload, &self.deleted);
        payload.push_str("order:\n");
        write_groups(&mut payload, &self.order);
        format!("{HEADER}{:08x}\n{payload}", crc32(payload.as_bytes()))
    }

    pub fn from_yaml(text: &str) -> io::Result<Self> {
        if text.len() > MAX_USER_TABLE_BYTES {
            return Err(invalid("用户码表过大"));
        }
        let rest = text
            .strip_prefix(HEADER)
            .ok_or_else(|| invalid("用户码表标识或版本不受支持"))?;
        let (sum, payload) = rest.split_once('\n').ok_or_else(|| invalid("缺少校验和"))?;
        if sum.len() != 8 || u32::from_str_radix(sum, 16).ok() != Some(crc32(payload.as_bytes())) {
            return Err(invalid("用户码表校验失败"));
        }
        let payload = payload
            .strip_prefix("version: 1\nadd:\n")
            .ok_or_else(|| invalid("用户码表版本或新增区无效"))?;
        let (added, rest) = payload
            .split_once("delete:\n")
            .ok_or_else(|| invalid("缺少删除区"))?;
        let (deleted, order) = rest
            .split_once("order:\n")
            .ok_or_else(|| invalid("缺少排序区"))?;
        let table = Self {
            added: read_groups(added)?,
            deleted: read_groups(deleted)?,
            order: read_groups(order)?,
        };
        for (code, words) in &table.added {
            if let Some(deleted) = table.deleted.get(code) {
                if words.iter().any(|w| deleted.contains(w)) {
                    return Err(invalid("同一词条不能同时新增和删除"));
                }
            }
        }
        Ok(table)
    }
}

fn append(lex: &mut Lexicon, code: &str, word: &str, weight: u32) {
    let offset = lex.raw.len() as u32;
    let mut len = 0;
    for unit in word.encode_utf16() {
        lex.raw.extend_from_slice(&unit.to_le_bytes());
        len += 1;
    }
    let mut bytes = [0; 4];
    bytes[..code.len()].copy_from_slice(code.as_bytes());
    lex.entries.push(Entry {
        word_off: offset,
        code: bytes,
        code_len: code.len() as u8,
        weight,
        word_len: len,
    });
}

fn write_groups(out: &mut String, groups: &Groups) {
    for (code, words) in groups {
        out.push_str(&format!("  {code}: ["));
        for (i, word) in words.iter().enumerate() {
            if i != 0 {
                out.push_str(", ");
            }
            out.push('"');
            for ch in word.chars() {
                if ch == '"' || ch == '\\' {
                    out.push('\\');
                }
                out.push(ch);
            }
            out.push('"');
        }
        out.push_str("]\n");
    }
}

fn read_groups(text: &str) -> io::Result<Groups> {
    let mut yaml = String::new();
    for line in text.lines() {
        let line = line
            .strip_prefix("  ")
            .ok_or_else(|| invalid("用户码表区内必须缩进两个空格"))?;
        if matches!(line.trim(), "---" | "...") {
            return Err(invalid("区内不支持文档标记"));
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    let lex = Lexicon::from_yaml(&yaml).map_err(|e| invalid(e.to_string()))?;
    let mut groups = Groups::new();
    for entry in lex.entries() {
        let code = lex.code(entry);
        let word = lex.word(entry);
        validate_word(&word)?;
        let words = groups.entry(code).or_default();
        if words.contains(&word) {
            return Err(invalid("用户码表包含重复词条"));
        }
        words.push(word);
    }
    // Backups use the writer's canonical subset. Besides rejecting ambiguous
    // YAML, this detects narrowing of oversized UTF-16 words in the legacy
    // system-table parser before those words can enter a user snapshot.
    let mut canonical = String::new();
    write_groups(&mut canonical, &groups);
    if canonical != text {
        return Err(invalid("用户码表不是受支持的规范 YAML 格式"));
    }
    Ok(groups)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320u32 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(lex: &Lexicon, code: &str) -> Vec<String> {
        lex.lookup(code).into_iter().map(|c| c.word).collect()
    }

    #[test]
    fn overlay_preserves_base_and_applies_edits_deletions_and_order() {
        let base = Lexicon::from_yaml("a: [工, 式]\naa: [工, 花]\nb: 也\n").unwrap();
        let mut table = UserTable::default();
        table.delete("a", "工").unwrap();
        table.replace("a", "式", "ab", "试").unwrap();
        table.add("aa", "新").unwrap();
        table
            .set_order("aa", vec!["新".into(), "花".into()])
            .unwrap();
        let combined = table.apply(&base);
        assert_eq!(words(&combined, "aa"), ["新", "花", "工"]);
        // Cross-code results interleave by rank, not by code group.
        assert_eq!(words(&combined, "az"), ["新", "试", "花", "工"]);
        assert_eq!(words(&combined, "a"), ["新", "试", "花", "工"]);
        assert_eq!(combined.lookup("b"), base.lookup("b"));
        assert_eq!(words(&base, "a"), ["工", "式", "花"]);
        assert_eq!(words(&combined, "ab"), ["试"]);
    }

    #[test]
    fn readd_and_stale_order_do_not_hide_future_base_words() {
        let mut table = UserTable::default();
        table.delete("a", "工").unwrap();
        table.add("a", "工").unwrap();
        table
            .set_order("a", vec!["式".into(), "不存在".into()])
            .unwrap();
        let base = Lexicon::from_yaml("a: [工, 式, 新]\naa: 前缀\n").unwrap();
        assert_eq!(words(&table.apply(&base), "a"), ["式", "工", "新", "前缀"]);
        assert!(table.deletions().is_empty());
        assert_eq!(table.apply(&base).lookup_exact("a").len(), 3);
    }

    #[test]
    fn versioned_yaml_round_trip_includes_tombstones_and_order() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let mut table = UserTable::default();
        for word in ["空 格", "反\\斜", "引\"号", "井#号", "单'引", "𠮷"] {
            table.add("abcd", word).unwrap();
        }
        table.delete("a", "工").unwrap();
        table
            .set_order("a", vec!["式".into(), "工".into()])
            .unwrap();
        let yaml = table.to_yaml();
        assert_eq!(UserTable::from_yaml(&yaml).unwrap(), table);
        assert_eq!(UserTable::from_yaml(&yaml).unwrap().to_yaml(), yaml);
        assert_eq!(
            UserTable::from_yaml(&UserTable::default().to_yaml()).unwrap(),
            UserTable::default()
        );
        assert!(UserTable::from_yaml(&yaml.replace("version: 1", "version: 2")).is_err());
        assert!(UserTable::from_yaml(&yaml[..yaml.len() - 1]).is_err());
        assert!(UserTable::from_yaml(&yaml.replace("工", "式")).is_err());
    }

    #[test]
    fn invalid_edits_leave_model_unchanged() {
        let mut table = UserTable::default();
        table.add("a", "工").unwrap();
        let before = table.clone();
        for code in ["", "A", "z", "az", "aaaaa", "啊"] {
            assert!(table.add(code, "工").is_err());
        }
        for word in ["", "行\n断", "\0", "\r", "\t"] {
            assert!(table.add("a", word).is_err());
        }
        assert!(table.add("a", &"𠮷".repeat(32768)).is_err());
        assert!(table.replace("a", "工", "z", "式").is_err());
        assert!(table
            .set_order("a", vec!["工".into(), "工".into()])
            .is_err());
        assert_eq!(table, before);
    }

    #[test]
    fn parser_rejects_semantically_invalid_payloads_even_with_valid_checksums() {
        for payload in [
            "version: 1\nadd:\n  a: [工, 工]\ndelete:\norder:\n",
            "version: 1\nadd:\n  a: 工\ndelete:\n  a: 工\norder:\n",
            "version: 1\nadd:\n  z: 工\ndelete:\norder:\n",
            "version: 1\nadd:\n  a: 工\ndelete:\norder:\nextra:\n",
            "version: 1\nadd:\n  ---\ndelete:\norder:\n",
        ] {
            let yaml = format!("{HEADER}{:08x}\n{payload}", crc32(payload.as_bytes()));
            assert!(UserTable::from_yaml(&yaml).is_err(), "{payload}");
        }
        let payload = format!(
            "version: 1\nadd:\n  a: [\"{}\"]\ndelete:\norder:\n",
            "字".repeat(65537)
        );
        let yaml = format!("{HEADER}{:08x}\n{payload}", crc32(payload.as_bytes()));
        assert!(UserTable::from_yaml(&yaml).is_err());
    }
}
