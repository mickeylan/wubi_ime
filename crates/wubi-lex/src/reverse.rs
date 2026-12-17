//! Word -> Wubi code index (编码互查), used to show the Wubi code of a word
//! typed in pinyin.

use crate::format::Lexicon;
use std::collections::HashMap;

/// Maps each word in a [`Lexicon`] to its full Wubi code.
pub struct ReverseIndex {
    codes: HashMap<String, ([u8; 4], u8, u32)>,
}

impl ReverseIndex {
    /// Index every record. A word with several codes keeps its longest one
    /// (the full code rather than a short code); equal lengths keep the
    /// best-ranked (lowest weight) record.
    pub fn new(lex: &Lexicon) -> Self {
        let mut codes: HashMap<String, ([u8; 4], u8, u32)> = HashMap::new();
        for entry in lex.entries() {
            let candidate = (entry.code, entry.code_len, entry.weight);
            codes
                .entry(lex.word(entry))
                .and_modify(|best| {
                    if (entry.code_len, std::cmp::Reverse(entry.weight))
                        > (best.1, std::cmp::Reverse(best.2))
                    {
                        *best = candidate;
                    }
                })
                .or_insert(candidate);
        }
        ReverseIndex { codes }
    }

    /// The Wubi code of `word`, if the table contains it.
    pub fn code(&self, word: &str) -> Option<String> {
        self.codes.get(word).map(|(code, len, _)| {
            let mut text = String::with_capacity(*len as usize);
            for &byte in &code[..*len as usize] {
                text.push(byte as char);
            }
            text
        })
    }

    /// Number of indexed words.
    pub fn len(&self) -> usize {
        self.codes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }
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
}
