use crate::format::{packed_code_key, Entry, Lexicon, BUCKET_COUNT};
use crate::hash::fast_set;
use std::fmt;

/// Compact match used before deciding which records survive dedup. Keeping
/// the word alongside its sort key avoids allocating the code string and
/// moving a full `Candidate` around during the large single-letter sort.
struct Pending {
    entry_index: u32,
    weight: u32,
    code_len: u8,
    code_key: u32,
    word: String,
}

/// A candidate returned by a lexicon query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub word: String,
    pub code: String,
    pub weight: u32,
    /// True when the record's code has the same length as the query (the
    /// query matched the full code, including any `z` wildcards).
    pub exact: bool,
    /// The word came from the pinyin table (mixed input); `code` then holds
    /// its Wubi code for display (编码互查), or is empty when unknown.
    pub pinyin: bool,
    /// The word came from the English lexicon or its raw-letter fallback.
    pub english: bool,
}

impl Candidate {
    pub fn is_english(&self) -> bool {
        self.english
    }
}

/// A lexicon match before allocating its display code string. Used by the
/// input session to keep only a compact ranked pool and materialize full
/// [`Candidate`] values for the visible window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactCandidate {
    pub word: String,
    pub code: [u8; 4],
    pub code_len: u8,
    pub weight: u32,
    /// True when the record's code has the same length as the query.
    pub exact: bool,
}

impl CompactCandidate {
    pub fn code_str(&self) -> String {
        self.code[..self.code_len as usize]
            .iter()
            .map(|&byte| byte as char)
            .collect()
    }

    pub fn into_candidate(self) -> Candidate {
        let code = self.code_str();
        Candidate {
            word: self.word,
            code,
            weight: self.weight,
            exact: self.exact,
            pinyin: false,
            english: false,
        }
    }
}

/// Why an input string is not a usable Wubi code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeError {
    Empty,
    TooLong(usize),
    BadFirst(char),
    BadChar(char),
}

impl fmt::Display for CodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodeError::Empty => write!(f, "empty code"),
            CodeError::TooLong(n) => write!(f, "code longer than 4 letters ({n})"),
            CodeError::BadFirst(c) => write!(f, "first letter must be a..y, got '{c}'"),
            CodeError::BadChar(c) => write!(f, "invalid code letter '{c}'"),
        }
    }
}

impl std::error::Error for CodeError {}

/// Normalized input code: bucket index and lowercase letter bytes (`'z'`
/// preserved as a wildcard).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NormalizedCode {
    pub bucket: usize,
    pub bytes: [u8; 4],
    pub len: usize,
}

impl NormalizedCode {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Validate and normalize a typed Wubi code.
///
/// Rules (mirrors `FUN_15048b358` in `ChsWubiDS.dll`):
/// - ASCII letters are lowercased;
/// - the first letter must be `a..=y` (`z` is rejected at position 0);
/// - later letters may be `a..=z`, where `z` is a wildcard matching any key;
/// - length is 1..=4.
pub fn normalize_code(input: &str) -> Result<NormalizedCode, CodeError> {
    let mut bytes = [0u8; 4];
    let mut len = 0usize;
    for ch in input.chars() {
        if ch.is_ascii_alphabetic() {
            let c = ch.to_ascii_lowercase() as u8;
            if len == 4 {
                return Err(CodeError::TooLong(input.chars().count()));
            }
            if len == 0 {
                if !(b'a'..=b'y').contains(&c) {
                    return Err(CodeError::BadFirst(c as char));
                }
            } else if !(b'a'..=b'z').contains(&c) {
                return Err(CodeError::BadChar(c as char));
            }
            bytes[len] = c;
            len += 1;
        } else {
            return Err(CodeError::BadChar(ch));
        }
    }
    if len == 0 {
        return Err(CodeError::Empty);
    }
    Ok(NormalizedCode {
        bucket: (bytes[0] - b'a') as usize,
        bytes,
        len,
    })
}

fn matches_at(entry: &Entry, code: &NormalizedCode) -> bool {
    if (entry.code_len as usize) < code.len {
        return false;
    }
    for (i, &q) in code.as_bytes().iter().enumerate() {
        if q != b'z' && entry.code[i] != q {
            return false;
        }
    }
    true
}

impl Lexicon {
    /// All candidates for `input`: exact-length matches first, then longer
    /// codes that start with the query prefix. Ordering is deterministic:
    /// exact matches by `(weight, code, word)`, then prefix matches by
    /// `(weight, code_len, code, word)`. A word is listed only once (its
    /// best-ranked record wins). Invalid input yields no candidates.
    pub fn lookup(&self, input: &str) -> Vec<Candidate> {
        self.lookup_with_dedup(input, true)
    }

    /// Query the full pool, optionally retaining the same word at different codes.
    /// Duplicate records at the same code are always collapsed.
    pub fn lookup_with_dedup(&self, input: &str, dedup: bool) -> Vec<Candidate> {
        self.lookup_compact(input, dedup)
            .into_iter()
            .map(CompactCandidate::into_candidate)
            .collect()
    }

    /// Same as [`Lexicon::lookup_with_dedup`], but defers code-string
    /// allocation and keeps each match in a compact form for the session's
    /// ranked pool.
    pub fn lookup_compact(&self, input: &str, dedup: bool) -> Vec<CompactCandidate> {
        let Ok(code) = normalize_code(input) else {
            return Vec::new();
        };
        if code.bucket >= BUCKET_COUNT {
            return Vec::new();
        }
        let mut exact: Vec<Pending> = Vec::new();
        let mut prefix: Vec<Pending> = Vec::new();
        let wildcard = code.as_bytes().contains(&b'z');
        // A non-wildcard single-letter query matches every record in its
        // bucket, so it can skip the per-record prefix comparison and reserve
        // the whole bucket up front.
        let whole_bucket = !wildcard && code.len == 1;
        if whole_bucket {
            prefix.reserve(self.buckets[code.bucket].len());
        }
        let mut collect = |index: u32, entry: &Entry| {
            if (entry.code_len as usize) < code.len
                || (!whole_bucket && !matches_at(entry, &code))
            {
                return;
            }
            let pending = Pending {
                entry_index: index,
                weight: entry.weight,
                code_len: entry.code_len,
                code_key: packed_code_key(entry),
                word: self.word(entry),
            };
            if entry.code_len as usize == code.len {
                exact.push(pending);
            } else {
                prefix.push(pending);
            }
        };
        if wildcard {
            let start = self.buckets[code.bucket].start;
            let end = self.buckets[code.bucket].end;
            for index in start..end {
                collect(index as u32, &self.entries[index]);
            }
        } else {
            let mut lower = 0u32;
            for (i, &byte) in code.as_bytes().iter().enumerate() {
                lower |= (u32::from(byte - b'a') + 1) << (15 - i * 5);
            }
            let upper = lower + (1u32 << (5 * (4 - code.len as u32)));
            let start = self
                .code_order
                .partition_point(|&index| packed_code_key(&self.entries[index as usize]) < lower);
            let end = self
                .code_order
                .partition_point(|&index| packed_code_key(&self.entries[index as usize]) < upper);
            for &index in &self.code_order[start..end] {
                collect(index, &self.entries[index as usize]);
            }
        }
        sort_and_dedup(&mut exact);
        sort_and_dedup(&mut prefix);
        let total = exact.len() + prefix.len();
        let keep: Vec<bool> = if dedup {
            // Choose surviving words while they are still compact records;
            // dropped duplicates never allocate a code string or Candidate.
            let mut seen = fast_set::<&str>(total);
            exact
                .iter()
                .chain(prefix.iter())
                .map(|pending| seen.insert(pending.word.as_str()))
                .collect()
        } else {
            vec![true; total]
        };
        let mut out = Vec::with_capacity(keep.iter().filter(|&&keep| keep).count());
        let exact = exact.into_iter().map(|pending| (pending, true));
        let prefix = prefix.into_iter().map(|pending| (pending, false));
        for ((pending, exact), keep) in exact.chain(prefix).zip(keep) {
            if keep {
                out.push(self.materialize_one(pending, exact));
            }
        }
        out
    }

    /// Only same-length matches (full code + wildcards).
    pub fn lookup_exact(&self, input: &str) -> Vec<Candidate> {
        self.lookup_exact_compact(input)
            .into_iter()
            .map(CompactCandidate::into_candidate)
            .collect()
    }

    /// Same as [`Lexicon::lookup_exact`] without building or sorting the
    /// much larger prefix pool. Exact metadata is requested on every service
    /// refresh, including single-letter buffers whose prefix bucket can hold
    /// tens of thousands of records.
    pub fn lookup_exact_compact(&self, input: &str) -> Vec<CompactCandidate> {
        let Ok(code) = normalize_code(input) else {
            return Vec::new();
        };
        if code.bucket >= BUCKET_COUNT {
            return Vec::new();
        }
        let wildcard = code.as_bytes().contains(&b'z');
        let mut exact: Vec<Pending> = Vec::new();
        let mut collect = |index: u32, entry: &Entry| {
            if entry.code_len as usize != code.len || (wildcard && !matches_at(entry, &code)) {
                return;
            }
            exact.push(Pending {
                entry_index: index,
                weight: entry.weight,
                code_len: entry.code_len,
                code_key: packed_code_key(entry),
                word: self.word(entry),
            });
        };
        if wildcard {
            let start = self.buckets[code.bucket].start;
            let end = self.buckets[code.bucket].end;
            for index in start..end {
                collect(index as u32, &self.entries[index]);
            }
        } else {
            let mut lower = 0u32;
            for (i, &byte) in code.as_bytes().iter().enumerate() {
                lower |= (u32::from(byte - b'a') + 1) << (15 - i * 5);
            }
            let start = self
                .code_order
                .partition_point(|&index| packed_code_key(&self.entries[index as usize]) < lower);
            let end = self
                .code_order
                .partition_point(|&index| packed_code_key(&self.entries[index as usize]) < lower + 1);
            for &index in &self.code_order[start..end] {
                collect(index, &self.entries[index as usize]);
            }
        }
        sort_and_dedup(&mut exact);
        let keep: Vec<bool> = {
            let mut seen = fast_set::<&str>(exact.len());
            exact
                .iter()
                .map(|pending| seen.insert(pending.word.as_str()))
                .collect()
        };
        exact
            .into_iter()
            .zip(keep)
            .filter_map(|(pending, keep)| keep.then(|| self.materialize_one(pending, true)))
            .collect()
    }

    fn materialize_one(&self, pending: Pending, exact: bool) -> CompactCandidate {
        let entry = &self.entries[pending.entry_index as usize];
        CompactCandidate {
            word: pending.word,
            code: entry.code,
            code_len: entry.code_len,
            weight: pending.weight,
            exact,
        }
    }
}

fn sort_and_dedup(items: &mut Vec<Pending>) {
    items.sort_unstable_by(|a, b| {
        a.weight
            .cmp(&b.weight)
            .then_with(|| a.code_len.cmp(&b.code_len))
            .then_with(|| a.code_key.cmp(&b.code_key))
            .then_with(|| a.word.cmp(&b.word))
    });
    items.dedup_by(|a, b| {
        a.code_len == b.code_len && a.code_key == b.code_key && a.word == b.word
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::build_lexicon;

    #[test]
    fn optional_word_dedup_keeps_code_order_and_exact_pool_unique() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("a", 1, "工"), ("aa", 2, "工"), ("aaaa", 3, "式"),
            ("aaaa", 4, "式"), ("aaaa", 5, "试"),
        ])).unwrap();
        assert_eq!(lex.lookup("a").len(), 3);
        let all = lex.lookup_with_dedup("a", false);
        assert_eq!(all.iter().map(|c| c.code.as_str()).collect::<Vec<_>>(),
                   ["a", "aa", "aaaa", "aaaa"]);
        assert_eq!(lex.lookup_exact("aaaa").len(), 2);
    }

    fn sample() -> Lexicon {
        let records = [
            ("a", 100, "工"),
            ("a", 50, "aa"),
            ("aa", 80, "式"),
            ("aawt", 60, "工作"),
            ("aawt", 30, "工伤"),
            ("wq", 70, "你"),
            ("w", 90, "人"),
        ];
        let bytes = build_lexicon(&records);
        Lexicon::from_bytes(bytes).expect("sample lexicon parses")
    }

    #[test]
    fn normalize_rules() {
        assert_eq!(normalize_code("AAWT").unwrap().as_bytes(), b"aawt");
        assert_eq!(normalize_code("wz").unwrap().as_bytes(), b"wz");
        assert_eq!(normalize_code("z"), Err(CodeError::BadFirst('z')));
        assert_eq!(normalize_code(""), Err(CodeError::Empty));
        assert_eq!(normalize_code("aaaaa"), Err(CodeError::TooLong(5)));
        assert_eq!(normalize_code("a1"), Err(CodeError::BadChar('1')));
    }

    #[test]
    fn exact_before_prefix_and_weight_order() {
        let lex = sample();
        let got = lex.lookup("aa");
        let codes: Vec<&str> = got.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, vec!["aa", "aawt", "aawt"]);
        assert_eq!(got[0].word, "式");
        assert_eq!(got[1].word, "工伤");
        assert_eq!(got[2].word, "工作");
        assert!(got[0].exact);
        assert!(!got[1].exact);
    }

    #[test]
    fn wildcard_matches_any_letter() {
        let lex = sample();
        let got = lex.lookup_exact("wz");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].word, "你");
        assert_eq!(got[0].code, "wq");
    }

    #[test]
    fn exact_lookup_matches_full_lookup_filter_without_prefix_work() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("a", 50, "甲"),
            ("a", 10, "乙"),
            ("ab", 5, "甲"),
            ("ab", 20, "丙"),
            ("ab", 30, "丙"),
            ("abc", 1, "丁"),
            ("b", 2, "戊"),
        ]))
        .unwrap();
        for input in ["a", "ab", "abc", "b", "az", "bd", "zz", "x", ""] {
            let full: Vec<_> = lex
                .lookup(input)
                .into_iter()
                .filter(|candidate| candidate.exact)
                .collect();
            assert_eq!(lex.lookup_exact(input), full, "{input}");
        }
    }

    #[test]
    fn invalid_first_letter_returns_nothing() {
        let lex = sample();
        assert!(lex.lookup("z").is_empty());
        assert!(lex.lookup("zzz").is_empty());
        assert!(lex.lookup("bb").is_empty());
    }

    #[test]
    fn words_are_deduplicated_best_rank_first() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("a", 10, "工"),
            ("ab", 20, "工"),
            ("aa", 30, "式"),
        ]))
        .unwrap();
        let got = lex.lookup("a");
        let words: Vec<&str> = got.iter().map(|c| c.word.as_str()).collect();
        assert_eq!(words, vec!["工", "式"]);
        assert_eq!(got[0].code, "a");
        assert!(got[0].exact);
    }

    #[test]
    fn code_index_ranges_match_prefix_and_wildcard_semantics() {
        let lex = Lexicon::from_bytes(build_lexicon(&[
            ("a", 10, "甲"),
            ("aa", 20, "乙"),
            ("aaa", 30, "丙"),
            ("aab", 40, "丁"),
            ("ab", 50, "戊"),
            ("b", 60, "己"),
        ]))
        .unwrap();
        let codes = |input: &str| {
            lex.lookup(input)
                .into_iter()
                .map(|c| c.code)
                .collect::<Vec<_>>()
        };
        assert_eq!(codes("aa"), ["aa", "aaa", "aab"]);
        assert_eq!(codes("aaz"), ["aaa", "aab"]);
        assert_eq!(codes("aaa"), ["aaa"]);
        assert_eq!(codes("a"), ["a", "aa", "aaa", "aab", "ab"]);
        assert!(codes("bb").is_empty());
    }
}
