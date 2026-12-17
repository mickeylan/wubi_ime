//! Word -> Wubi code index (编码互查), used to show the Wubi code of a word
//! typed in pinyin.

use crate::format::Lexicon;
use std::cmp::Reverse;

#[derive(Clone, Copy)]
struct ReverseEntry {
    word_off: u32,
    word_len: u32,
    code: [u8; 4],
    code_len: u8,
    weight: u32,
}

/// Maps each word in a [`Lexicon`] to its full Wubi code.
///
/// Words are stored once in one contiguous buffer and looked up through a
/// compact open-addressed table. This avoids cloning every word into a
/// `HashMap<String, _>` allocation while keeping lookups allocation-free.
pub struct ReverseIndex {
    words: String,
    entries: Vec<ReverseEntry>,
    /// 0 means empty; otherwise it stores the entry index plus one.
    table: Vec<u32>,
}

impl ReverseIndex {
    /// Index every record. A word with several codes keeps its longest one
    /// (the full code rather than a short code); equal lengths keep the
    /// best-ranked (lowest weight) record.
    pub fn new(lex: &Lexicon) -> Self {
        let record_count = lex.entries().len();
        // Keep the load factor at or below 0.7. A power-of-two table makes
        // linear probing a single mask instead of a division.
        let table_len = (record_count
            .saturating_mul(10)
            .saturating_div(7)
            .max(8))
            .next_power_of_two();
        let mut words = String::new();
        let mut entries: Vec<ReverseEntry> = Vec::with_capacity(record_count);
        let mut table = vec![0u32; table_len];
        let mask = table_len - 1;

        for entry in lex.entries() {
            let word = lex.word(entry);
            let mut slot = hash_word(&word) & mask;
            loop {
                let encoded = table[slot];
                if encoded == 0 {
                    assert!(
                        entries.len() < u32::MAX as usize,
                        "reverse index exceeds u32 entries"
                    );
                    let word_off = words.len() as u32;
                    let word_len = u32::try_from(word.len()).expect("reverse word length fits u32");
                    words.push_str(&word);
                    entries.push(ReverseEntry {
                        word_off,
                        word_len,
                        code: entry.code,
                        code_len: entry.code_len,
                        weight: entry.weight,
                    });
                    table[slot] = entries.len() as u32;
                    break;
                }
                let index = (encoded - 1) as usize;
                let existing = entries[index];
                let same = &words
                    [existing.word_off as usize..existing.word_off as usize + existing.word_len as usize]
                    == word;
                if same {
                    if (entry.code_len, Reverse(entry.weight))
                        > (existing.code_len, Reverse(existing.weight))
                    {
                        entries[index].code = entry.code;
                        entries[index].code_len = entry.code_len;
                        entries[index].weight = entry.weight;
                    }
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }
        words.shrink_to_fit();
        entries.shrink_to_fit();
        ReverseIndex {
            words,
            entries,
            table,
        }
    }

    fn word(&self, index: usize) -> &str {
        let entry = &self.entries[index];
        let start = entry.word_off as usize;
        &self.words[start..start + entry.word_len as usize]
    }

    fn find(&self, word: &str) -> Option<&ReverseEntry> {
        let mask = self.table.len() - 1;
        let mut slot = hash_word(word) & mask;
        loop {
            let encoded = self.table[slot];
            if encoded == 0 {
                return None;
            }
            let index = (encoded - 1) as usize;
            if self.word(index) == word {
                return Some(&self.entries[index]);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// The Wubi code of `word`, if the table contains it.
    pub fn code(&self, word: &str) -> Option<String> {
        self.find(word).map(|entry| {
            let code = &entry.code[..entry.code_len as usize];
            std::str::from_utf8(code)
                .expect("validated code is ASCII")
                .to_string()
        })
    }

    /// Number of indexed words.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn hash_word(word: &str) -> usize {
    // FNV-1a with the high bits folded into the low bits; keys are short
    // UTF-8 words and the table size is a power of two.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in word.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash ^ (hash >> 32)) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::build_lexicon;

    #[test]
    fn longest_code_then_best_weight() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("a", 10, "工"),
            ("aaaa", 30, "工"),
            ("wq", 5, "你"),
            ("wqiy", 70, "你"),
            ("wqiy", 60, "伱"),
            ("wqix", 50, "伱"),
            ("aawt", 20, "工作"),
        ]))
        .unwrap();
        let index = ReverseIndex::new(&lex);
        assert_eq!(index.len(), 4);
        assert_eq!(index.code("工").as_deref(), Some("aaaa"));
        assert_eq!(index.code("你").as_deref(), Some("wqiy"));
        assert_eq!(index.code("伱").as_deref(), Some("wqix"));
        assert_eq!(index.code("工作").as_deref(), Some("aawt"));
        assert_eq!(index.code("我"), None);
    }

    #[test]
    fn compact_index_handles_empty_and_many_probed_entries() {
        let empty = Lexicon::from_bytes(build_lexicon(&[])).unwrap();
        let index = ReverseIndex::new(&empty);
        assert!(index.is_empty());
        assert_eq!(index.len(), 0);
        assert_eq!(index.code(""), None);

        let words: Vec<String> = (0..512).map(|i| format!("词{i}")).collect();
        let records: Vec<(&str, u32, &str)> = words
            .iter()
            .enumerate()
            .map(|(i, word)| ("a", i as u32, word.as_str()))
            .collect();
        let lex = Lexicon::from_bytes(build_lexicon(&records)).unwrap();
        let index = ReverseIndex::new(&lex);
        assert_eq!(index.len(), words.len());
        for word in &words {
            assert_eq!(index.code(word).as_deref(), Some("a"));
        }
        assert_eq!(index.code("不存在"), None);
    }
}
