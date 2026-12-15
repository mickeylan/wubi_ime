//! Immutable Chinese text-prefix index for local post-commit associations.
//!
//! This is separate from code lookup: building or querying it never changes
//! Wubi/Pinyin candidate ordering. Callers supply only confirmed committed text,
//! gate sensitive contexts, and drop their context on focus/caret changes.

use crate::{Lexicon, PinyinLexicon};
use std::collections::BinaryHeap;

/// One owned copy per distinct Chinese phrase, sorted by text. A prefix range
/// is found by binary search; no list of every possible prefix is materialized.
/// Rebuild this alongside a changed lexicon snapshot, not on each keystroke.
#[derive(Debug, Default)]
pub struct AssociationIndex {
    words: Vec<(String, u32)>,
}

impl AssociationIndex {
    /// Index the effective Wubi snapshot (including user overrides) and,
    /// optionally, the local pinyin word list. Each source's existing rank is
    /// used as a deterministic baseline, not as a calibrated probability.
    /// Source-local numbers are compared directly (overlay ranks may start at
    /// zero); ties use text, not source priority. This does not rank code input.
    /// A missing/disabled pinyin source does not disable Wubi associations.
    pub fn new(wubi: &Lexicon, pinyin: Option<&PinyinLexicon>) -> Self {
        let wubi = wubi.entries().iter().map(|entry| (wubi.word(entry), entry.weight));
        let pinyin = pinyin.into_iter().flat_map(|lex| lex.ranked_words())
            .map(|(word, rank)| (word.to_string(), rank));
        Self::from_words(wubi.chain(pinyin))
    }

    /// Build from `(word, rank)` pairs. Lower ranks win; duplicate words keep
    /// their best rank. Input order and alternate codes/readings do not matter.
    /// Single characters and non-Chinese phrases have no indexed continuation.
    pub fn from_words<S: Into<String>>(words: impl IntoIterator<Item = (S, u32)>) -> Self {
        let mut words: Vec<_> = words
            .into_iter()
            .map(|(word, rank)| (word.into(), rank))
            .filter(|(word, _)| chinese(word) && word.chars().nth(1).is_some())
            .collect();
        words.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        words.dedup_by(|a, b| a.0 == b.0);
        Self { words }
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Return only the nonempty text AFTER the committed `prefix`, not the
    /// original phrase. Results are unique, ordered by rank then text.
    /// `allow_single_char` permits a one-character trigger (it does NOT filter
    /// one-character continuations). Empty/mixed/ASCII triggers yield nothing.
    ///
    /// Query cost is O(log N + M log(limit + 1)), with O(min(M, limit)) scratch
    /// space, where M is the matching range; unrelated words are not scanned.
    pub fn suggest(&self, prefix: &str, allow_single_char: bool, limit: usize) -> Vec<&str> {
        if limit == 0 || !chinese(prefix)
            || (!allow_single_char && prefix.chars().nth(1).is_none())
        {
            return Vec::new();
        }
        let start = self.words.partition_point(|(word, _)| word.as_str() < prefix);
        let mut best = BinaryHeap::new();
        for (word, rank) in self.words[start..]
            .iter()
            .take_while(|(word, _)| word.starts_with(prefix))
        {
            let suffix = &word[prefix.len()..];
            if suffix.is_empty() {
                continue;
            }
            best.push((*rank, suffix));
            if best.len() > limit {
                best.pop();
            }
        }
        best.into_sorted_vec().into_iter().map(|(_, suffix)| suffix).collect()
    }
}

fn chinese(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| matches!(c,
        '\u{3007}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2a6df}'
        | '\u{2a700}'..='\u{2b73f}' | '\u{2b740}'..='\u{2b81f}'
        | '\u{2b820}'..='\u{2ceaf}' | '\u{2ceb0}'..='\u{2ebef}'
        | '\u{2ebf0}'..='\u{2ee5f}' | '\u{2f800}'..='\u{2fa1f}'
        | '\u{30000}'..='\u{3134f}' | '\u{31350}'..='\u{323af}'
        | '\u{323b0}'..='\u{3347f}'
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_sources_merge_without_changing_code_lookup() {
        let wubi = Lexicon::from_bytes(crate::build_lexicon(&[
            ("a", 5, "工作室"), ("b", 2, "工作站"), ("c", 9, "工作室"),
        ])).unwrap();
        let pinyin = PinyinLexicon::from_words(&[
            ("gong zuo zu", "工作组"), ("gong zuo shi", "工作室"),
        ]);
        let before_wubi = wubi.lookup("a");
        let before_pinyin = pinyin.lookup("gong", 9);
        let index = AssociationIndex::new(&wubi, Some(&pinyin));
        assert_eq!(index.len(), 3);
        assert_eq!(index.suggest("工作", false, 5), ["组", "室", "站"]);
        assert_eq!(AssociationIndex::new(&wubi, None).suggest("工作", false, 5), ["站", "室"]);
        let empty = Lexicon::from_bytes(crate::build_lexicon(&[])).unwrap();
        assert_eq!(AssociationIndex::new(&empty, Some(&pinyin)).suggest("工作", false, 5), ["组", "室"]);
        assert_eq!(wubi.lookup("a"), before_wubi);
        assert_eq!(pinyin.lookup("gong", 9), before_pinyin);
    }

    #[test]
    fn cross_source_and_overlay_rank_ties_use_text_not_input_priority() {
        let base = Lexicon::from_bytes(crate::build_lexicon(&[
            ("a", 0, "工作站"), ("b", 8000, "工作组"),
        ])).unwrap();
        let pinyin = PinyinLexicon::from_words(&[("gong zuo shi", "工作室")]);
        let mut overlay = crate::user_table::UserTable::default();
        overlay.set_order("b", vec!["工作组".into()]).unwrap();
        let effective = overlay.apply(&base); // touched code's local rank is zero
        let before = AssociationIndex::new(&base, Some(&pinyin));
        let after = AssociationIndex::new(&effective, Some(&pinyin));
        assert_eq!(before.suggest("工作", true, 5), ["室", "站", "组"]);
        assert_eq!(after.suggest("工作", true, 5), ["室", "站", "组"]);
        assert_eq!(after.suggest("工作", true, 1), ["室"]);
        assert_eq!(effective.lookup_exact("a")[0].weight, 0);
        assert_eq!(effective.lookup_exact("b")[0].weight, 0);
        assert_eq!(base.lookup_exact("b")[0].weight, 8000);
    }

    #[test]
    fn rebuilding_uses_effective_overlay_and_keeps_old_snapshot_valid() {
        let base = Lexicon::from_bytes(crate::build_lexicon(&[("a", 0, "工作室")])).unwrap();
        let old = AssociationIndex::new(&base, None);
        let mut overlay = crate::user_table::UserTable::default();
        overlay.delete("a", "工作室").unwrap();
        overlay.add("b", "工作站").unwrap();
        let effective = overlay.apply(&base);
        let current = AssociationIndex::new(&effective, None);
        drop(effective); // the index owns text, not references into mutable storage
        assert_eq!(current.suggest("工作", true, 5), ["站"]);
        assert_eq!(old.suggest("工作", true, 5), ["室"]);
        assert_eq!(base.lookup_exact("a")[0].word, "工作室");
    }

    #[test]
    fn only_returns_following_text_and_excludes_exact_phrase() {
        let index = AssociationIndex::from_words([
            ("中国", 0), ("中国人", 2), ("中国人民", 1), ("外国人", 0),
        ]);
        assert_eq!(index.suggest("中国", true, 5), ["人民", "人"]);
        assert_eq!(index.suggest("中国人", true, 5), ["民"]);
        assert!(index.suggest("中国人民", true, 5).is_empty());
        assert!(index.suggest("国", true, 5).is_empty()); // prefix, not substring
    }

    #[test]
    fn single_character_switch_controls_trigger_not_completion() {
        let index = AssociationIndex::from_words([("中国", 0), ("中国人", 1)]);
        assert_eq!(index.suggest("中", true, 5), ["国", "国人"]);
        assert!(index.suggest("中", false, 5).is_empty());
        assert_eq!(index.suggest("中国", false, 5), ["人"]);
    }

    #[test]
    fn duplicate_words_keep_best_rank_independent_of_source_order() {
        let words = [("工作室", 20), ("工作站", 10), ("工作室", 5), ("工作组", 10)];
        let a = AssociationIndex::from_words(words);
        let b = AssociationIndex::from_words(words.into_iter().rev());
        assert_eq!(a.len(), 3);
        assert!(!a.is_empty());
        assert_eq!(a.suggest("工作", true, 9), ["室", "站", "组"]);
        assert_eq!(a.suggest("工作", true, 9), b.suggest("工作", true, 9));
        assert_eq!(a.suggest("工作", true, 1), ["室"]);
        assert!(a.suggest("工作", true, 0).is_empty());
    }

    #[test]
    fn ignores_non_chinese_entries_and_triggers() {
        let index = AssociationIndex::from_words([
            ("", 0), ("中", 0), ("中国", 1), ("中国A", 0), ("中国1", 0),
            ("中国。", 0), ("中 国", 0), ("中国\n", 0), ("中国\0", 0), ("abc", 0),
        ]);
        assert_eq!(index.len(), 1);
        assert_eq!(index.suggest("中", true, 5), ["国"]);
        for prefix in ["", "a", "中国A", "中国1", "中 国", "中国。", "\0", "🙂"] {
            assert!(index.suggest(prefix, true, 5).is_empty(), "{prefix:?}");
        }
        assert!(AssociationIndex::default().is_empty());
        assert!(AssociationIndex::default().suggest("中国", true, 5).is_empty());
    }

    #[test]
    fn unicode_boundaries_include_supplementary_ideographs() {
        let index = AssociationIndex::from_words([
            ("𠀀中国", 1), ("𠀀中", 2), ("〇年", 0), ("㐀字", 0),
        ]);
        assert_eq!(index.suggest("𠀀", true, 5), ["中国", "中"]);
        assert_eq!(index.suggest("𠀀中", false, 5), ["国"]);
        assert!(index.suggest("𠀀", false, 5).is_empty());
        assert_eq!(index.suggest("〇", true, 5), ["年"]);
        assert_eq!(index.suggest("㐀", true, 5), ["字"]);
    }

    #[test]
    fn bounded_query_matches_exhaustive_reference_for_every_prefix() {
        let mut words = Vec::new();
        for i in 0..256u32 {
            let tail = char::from_u32(0x4e00 + i).unwrap();
            words.push((format!("中国{tail}"), (i * 71) % 101));
            words.push((format!("中国{tail}"), 200)); // worse duplicate
            words.push((format!("外国{tail}"), 0));
        }
        let index = AssociationIndex::from_words(words.clone());
        for prefix in ["中", "中国", "中国一", "外", "外国", "无"] {
            let mut expected: Vec<_> = words.iter()
                .filter_map(|(word, rank)| word.strip_prefix(prefix)
                    .filter(|suffix| !suffix.is_empty()).map(|suffix| (*rank, suffix)))
                .collect();
            expected.sort_unstable();
            let mut seen = std::collections::HashSet::new();
            expected.retain(|(_, suffix)| seen.insert(*suffix));
            for limit in [0, 1, 5, 9, 300, usize::MAX] {
                assert_eq!(index.suggest(prefix, true, limit), expected.iter()
                    .take(limit).map(|(_, suffix)| *suffix).collect::<Vec<_>>());
            }
        }
    }
}
