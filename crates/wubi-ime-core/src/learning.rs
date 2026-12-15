//! Pinyin frequency learning (动态调频): how often each pinyin candidate was
//! committed. Only pinyin candidates are reordered; Wubi order is fixed.
//!
//! Microsoft's own storage and rules are not known, so the rule is the
//! replica's: within a tier (whole pinyin, longer pinyin) a word committed
//! more often comes first, ties keep the lexicon's frequency order.
//!
//! Text format, one word per line: `word<TAB>count`.

use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Learning {
    counts: HashMap<String, u32>,
    dirty: bool,
}

impl Learning {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse the text format; malformed lines are skipped.
    pub fn parse(text: &str) -> Self {
        let mut learning = Learning::new();
        for line in text.lines() {
            let Some((word, count)) = line.split_once('\t') else {
                continue;
            };
            if let (false, Ok(count)) = (word.is_empty(), count.trim().parse::<u32>()) {
                let entry = learning.counts.entry(word.to_string()).or_insert(0);
                *entry = (*entry).max(count);
            }
        }
        learning
    }

    /// Serialize, sorted by word so the file diffs cleanly.
    pub fn to_text(&self) -> String {
        let mut words: Vec<_> = self.counts.iter().collect();
        words.sort();
        words
            .into_iter()
            .map(|(word, count)| format!("{word}\t{count}\n"))
            .collect()
    }

    /// Count one commit of `word`.
    pub fn record(&mut self, word: &str) {
        let count = self.counts.entry(word.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        self.dirty = true;
    }

    /// Commits recorded for `word`.
    pub fn count(&self, word: &str) -> u32 {
        self.counts.get(word).copied().unwrap_or(0)
    }

    /// Keep the higher count of each word, so several processes sharing one
    /// file do not lose each other's learning.
    pub fn merge(&mut self, other: &Learning) {
        for (word, &count) in &other.counts {
            let entry = self.counts.entry(word.clone()).or_insert(0);
            *entry = (*entry).max(count);
        }
    }

    /// True once after new commits were recorded (time to save).
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trips_and_merges() {
        let mut learning = Learning::new();
        assert!(!learning.take_dirty());
        learning.record("尼");
        learning.record("尼");
        learning.record("你");
        assert!(learning.take_dirty());
        assert!(!learning.take_dirty());
        assert_eq!(learning.count("尼"), 2);
        assert_eq!(learning.count("拟"), 0);

        let text = learning.to_text();
        assert_eq!(text, "你\t1\n尼\t2\n");
        let mut parsed = Learning::parse(&format!("{text}bad line\n\t3\n拟\tx\n"));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed.count("尼"), 2);

        parsed.merge(&Learning::parse("尼\t1\n泥\t4\n"));
        assert_eq!(parsed.count("尼"), 2);
        assert_eq!(parsed.count("泥"), 4);
    }
}
