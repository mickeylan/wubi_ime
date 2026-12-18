//! Pinyin frequency learning (动态调频): how often each pinyin candidate was
//! committed. Only pinyin candidates are reordered; Wubi order is fixed.
//!
//! Microsoft's own storage and rules are not known, so the rule is the
//! replica's: within a tier (whole pinyin, longer pinyin) a word committed
//! more often comes first, ties keep the lexicon's frequency order.
//!
//! Legacy frequency rows: `word<TAB>count`.
//! User phrases: `phrase<TAB>initials<TAB>word<TAB>count`.
//! Both coexist in the same file so existing frequency data remains readable.

use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Learning {
    counts: HashMap<String, u32>,
    phrases: BTreeMap<(String, String), u32>,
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
            let fields: Vec<_> = line.split('\t').collect();
            if let ["phrase", initials, word, count] = fields.as_slice() {
                if valid_phrase(initials, word) {
                    if let Ok(count) = count.trim().parse::<u32>() {
                        let entry = learning
                            .phrases
                            .entry((initials.to_string(), word.to_string()))
                            .or_insert(0);
                        *entry = (*entry).max(count);
                    }
                }
                continue;
            }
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
        let mut text: String = words
            .into_iter()
            .map(|(word, count)| format!("{word}\t{count}\n"))
            .collect();
        for ((initials, word), count) in &self.phrases {
            text.push_str(&format!("phrase\t{initials}\t{word}\t{count}\n"));
        }
        text
    }

    /// Count one commit of `word`.
    pub fn record(&mut self, word: &str) {
        let count = self.counts.entry(word.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        self.dirty = true;
    }

    /// Commits recorded for `word`.
    pub fn count(&self, word: &str) -> u32 {
        if self.counts.is_empty() {
            return 0;
        }
        self.counts.get(word).copied().unwrap_or(0)
    }

    /// Learn an explicitly committed phrase under its syllable initials.
    pub fn record_phrase(&mut self, initials: &str, word: &str) {
        if !valid_phrase(initials, word) {
            return;
        }
        let count = self
            .phrases
            .entry((initials.to_string(), word.to_string()))
            .or_insert(0);
        *count = count.saturating_add(1);
        self.dirty = true;
    }

    /// Recall phrases by initials: exact keys first, then frequency, with
    /// deterministic lexical tie-breaking. The base Wubi table is untouched.
    pub fn phrases(&self, input: &str) -> Vec<(&str, &str, u32)> {
        if input.is_empty() || self.phrases.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<_> = self
            .phrases
            .range((input.to_string(), String::new())..)
            .take_while(|((initials, _), _)| initials.starts_with(input))
            .map(|((initials, word), &count)| (initials.as_str(), word.as_str(), count))
            .collect();
        found.sort_by(|a, b| {
            (a.0 != input)
                .cmp(&(b.0 != input))
                .then(b.2.cmp(&a.2))
                .then(a.0.cmp(b.0))
                .then(a.1.cmp(b.1))
        });
        found
    }

    /// Keep the higher count of each word/reading. This is a best-effort
    /// snapshot merge, not an additive counter for concurrent commits.
    pub fn merge(&mut self, other: &Learning) {
        for (word, &count) in &other.counts {
            let entry = self.counts.entry(word.clone()).or_insert(0);
            *entry = (*entry).max(count);
        }
        for (key, &count) in &other.phrases {
            let entry = self.phrases.entry(key.clone()).or_insert(0);
            *entry = (*entry).max(count);
        }
    }

    /// True once after new commits were recorded (time to save).
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn len(&self) -> usize {
        self.counts.len() + self.phrases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty() && self.phrases.is_empty()
    }

    /// True when no word frequency counts are loaded or learned yet. Candidate
    /// ranking then has no frequency tie-break to compute.
    pub fn counts_is_empty(&self) -> bool {
        self.counts.is_empty()
    }
}

fn valid_phrase(initials: &str, word: &str) -> bool {
    (2..=32).contains(&initials.len())
        && initials.bytes().all(|b| b.is_ascii_lowercase())
        && word.chars().count() == initials.len()
        && !word.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_round_trip_merge_and_recall_without_losing_legacy_counts() {
        let mut learning = Learning::parse("你\t3\nphrase\tnh\t你好\t2\n");
        learning.record_phrase("nh", "你好");
        learning.record_phrase("nhm", "你好吗");
        learning.record_phrase("zg", "中国");
        learning.record_phrase("zhg", "中国"); // not one initial per syllable
        learning.record_phrase("n\th", "你好");
        assert_eq!(
            learning.phrases("nh"),
            [("nh", "你好", 3), ("nhm", "你好吗", 1)]
        );
        assert_eq!(learning.phrases("zg"), [("zg", "中国", 1)]);
        assert!(learning.phrases("").is_empty());
        assert!(learning.phrases("zhg").is_empty());
        assert_eq!(learning.count("你"), 3);
        assert!(learning.take_dirty());
        let text = learning.to_text();
        let mut restored = Learning::parse(&text);
        assert_eq!(restored, learning);
        restored.merge(&Learning::parse(
            "phrase\tnh\t你好\t1\nphrase\tcq\t重庆\t4\n",
        ));
        assert_eq!(restored.phrases("nh")[0].2, 3);
        assert_eq!(restored.phrases("cq"), [("cq", "重庆", 4)]);
        assert_eq!(
            Learning::parse("phrase\tNH\t你好\t2\nphrase\tnh\t你好\tx\n").len(),
            0
        );
    }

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
