use crate::format::{Entry, Lexicon, BUCKET_COUNT};
use std::collections::HashSet;
use std::fmt;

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
        let Ok(code) = normalize_code(input) else {
            return Vec::new();
        };
        if code.bucket >= BUCKET_COUNT {
            return Vec::new();
        }
        let mut exact: Vec<Candidate> = Vec::new();
        let mut prefix: Vec<Candidate> = Vec::new();
        for entry in self.bucket(code.bucket) {
            if (entry.code_len as usize) < code.len || !matches_at(entry, &code) {
                continue;
            }
            let candidate = Candidate {
                word: self.word(entry),
                code: self.code(entry),
                weight: entry.weight,
                exact: entry.code_len as usize == code.len,
                pinyin: false,
            };
            if candidate.exact {
                exact.push(candidate);
            } else {
                prefix.push(candidate);
            }
        }
        sort_and_dedup(&mut exact);
        sort_and_dedup(&mut prefix);
        let total = exact.len() + prefix.len();
        let mut out = Vec::with_capacity(total);
        if dedup {
            // Borrow words while choosing survivors; only the final candidates
            // own their strings. Hash the existing allocations instead of
            // cloning every word into the dedup set.
            let keep: Vec<bool> = {
                let mut seen: HashSet<&str> = HashSet::with_capacity(total);
                exact
                    .iter()
                    .chain(prefix.iter())
                    .map(|candidate| seen.insert(candidate.word.as_str()))
                    .collect()
            };
            for (candidate, keep) in exact.into_iter().chain(prefix).zip(keep) {
                if keep {
                    out.push(candidate);
                }
            }
        } else {
            out.extend(exact);
            out.extend(prefix);
        }
        out
    }

    /// Only same-length matches (full code + wildcards).
    pub fn lookup_exact(&self, input: &str) -> Vec<Candidate> {
        self.lookup(input).into_iter().filter(|c| c.exact).collect()
    }
}

fn sort_and_dedup(items: &mut Vec<Candidate>) {
    items.sort_by(|a, b| {
        a.weight
            .cmp(&b.weight)
            .then_with(|| a.code.len().cmp(&b.code.len()))
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.word.cmp(&b.word))
    });
    items.dedup_by(|a, b| a.code == b.code && a.word == b.word);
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
}
