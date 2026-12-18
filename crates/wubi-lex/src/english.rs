//! Local English vocabulary for mixed input, independent of Wubi/Pinyin data.
//!
//! The built-in list is the project-owner-authorized qingjian-dicts English
//! wordlist (with wordfreq frequencies, Chinese glosses and General American
//! IPA), embedded at build time. See `data/english/README.md` and
//! `licenses/qingjian-dicts-NOTICE.txt` for provenance and licenses. This
//! immutable index does no I/O, logging or learning. Prefix/exact matches are
//! evidence for the session's arbitration policy, NOT permission to override
//! Chinese candidates or to learn text. Callers must gate sensitive contexts
//! and decide whether to preserve typed or customary casing.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Bounds for a vocabulary snapshot, including any future personal overlay.
pub const MAX_ENGLISH_WORDS: usize = 131_072;
pub const MAX_ENGLISH_WORD_LEN: usize = 64;

const BUILTIN_TSV: &str = include_str!("../data/english/english.tsv");
const GLOSSARY_TSV: &str = include_str!("../data/english/glossary-zh.tsv");
const IPA_TSV: &str = include_str!("../data/english/english-ipa.tsv");

// Software terms present in the original hand-curated snapshot that the
// authorized qingjian wordlist does not contain. They keep their original
// casing and have no frequency score (0), so they never outrank scored words.
const SUPPLEMENTAL_WORDS: &[&str] = &[
    "async", "TOML", "TSF", "UTF", "WinUI", "ComfyUI", "CUDA", "GGUF", "Qwen", "WeChat",
];

static BUILTIN: OnceLock<EnglishLexicon> = OnceLock::new();

/// A malformed snapshot is rejected as a whole, never partially accepted.
/// Error messages deliberately exclude the supplied word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnglishLexiconError {
    InvalidWord { index: usize },
    TooManyWords,
}

impl std::fmt::Display for EnglishLexiconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidWord { index } => write!(f, "invalid English word at index {index}"),
            Self::TooManyWords => f.write_str("English vocabulary exceeds word limit"),
        }
    }
}

impl std::error::Error for EnglishLexiconError {}

#[derive(Debug)]
struct Word {
    key: String,
    spelling: String,
    /// Wordfreq Zipf score times 1000; 0 for a personal word without one.
    frequency: u32,
    /// Chinese gloss senses joined for display; absent when the data has none.
    gloss: Option<Box<str>>,
    /// General American IPA enclosed in slashes; absent when unavailable.
    ipa: Option<Box<str>>,
}

/// Read-only word vector shared by cheap clones. Deref keeps indexing and
/// slices identical to a plain `Vec<Word>`.
#[derive(Debug, Default)]
struct Words(Arc<Vec<Word>>);

impl std::ops::Deref for Words {
    type Target = Vec<Word>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Clone for Words {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<'a> IntoIterator for &'a Words {
    type Item = &'a Word;
    type IntoIter = std::slice::Iter<'a, Word>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Case-insensitive sorted index. Each spelling is stored once; prefixes are
/// found by binary search rather than materializing every possible prefix.
/// The backing vector is shared, so cloning the built-in snapshot is cheap.
#[derive(Debug, Default, Clone)]
pub struct EnglishLexicon {
    words: Words,
}

/// A borrowed match, independent of Chinese candidate representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnglishCandidate<'a> {
    /// Lowercase lookup form, also usable when case restoration is disabled.
    pub key: &'a str,
    /// Customary spelling; applying it is an explicit session setting.
    pub spelling: &'a str,
    pub exact: bool,
}

fn valid_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= MAX_ENGLISH_WORD_LEN
        && word.bytes().all(|c| c.is_ascii_alphabetic())
}

impl EnglishLexicon {
    /// The embedded qingjian-dicts vocabulary, parsed once per process.
    pub fn builtin() -> Self {
        BUILTIN.get_or_init(load_builtin).clone()
    }

    /// Build a complete immutable snapshot without accessing user data.
    /// Allow personal spellings with apostrophes/hyphens, keyed by letters only.
    /// Case-insensitive duplicates keep the first supplied spelling. The input
    /// record limit applies before deduplication to bound untrusted input work.
    pub fn from_words<S: AsRef<str>>(
        words: impl IntoIterator<Item = S>,
    ) -> Result<Self, EnglishLexiconError> {
        let mut entries = Vec::new();
        for (index, word) in words.into_iter().enumerate() {
            if index >= MAX_ENGLISH_WORDS {
                return Err(EnglishLexiconError::TooManyWords);
            }
            let word = word.as_ref();
            let letters = word.replace(['-', '\''], "");
            if word.len() > MAX_ENGLISH_WORD_LEN || !valid_word(&letters) {
                return Err(EnglishLexiconError::InvalidWord { index });
            }
            entries.push(Word {
                key: letters.to_ascii_lowercase(),
                spelling: word.to_owned(),
                frequency: 0,
                gloss: None,
                ipa: None,
            });
        }
        // Stable sort preserves the first supplied spelling for duplicate keys.
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        entries.dedup_by(|a, b| a.key == b.key);
        Ok(Self { words: Words(Arc::new(entries)) })
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn prefix_start(&self, prefix: &str) -> Option<(String, usize)> {
        if !valid_word(prefix) {
            return None;
        }
        let key = prefix.to_ascii_lowercase();
        let start = self.words.partition_point(|word| word.key < key);
        Some((key, start))
    }

    /// Whether the letters can still become a complete English word. Exact
    /// words also count, including on a fourth or fifth input key.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.prefix_start(prefix).is_some_and(|(key, start)| {
            self.words.get(start).is_some_and(|word| word.key.starts_with(&key))
        })
    }

    /// An exact vocabulary match, not a decision to prioritize English. For
    /// example, `an` may be an exact English word but still prefer Chinese.
    pub fn exact(&self, letters: &str) -> Option<EnglishCandidate<'_>> {
        let (key, start) = self.prefix_start(letters)?;
        let word = self.words.get(start).filter(|word| word.key == key)?;
        Some(EnglishCandidate { key: &word.key, spelling: &word.spelling, exact: true })
    }

    /// Complete words beginning with `prefix`: an exact word first, then by
    /// wordfreq score descending and lexical key ascending. Personal snapshots
    /// have score 0, so their order stays lexical. The score orders English
    /// suggestions only; it is not the final mixed-input ranking. No unrelated
    /// range is scanned, and result allocation is bounded by min(limit, matches).
    pub fn lookup(&self, prefix: &str, limit: usize) -> Vec<EnglishCandidate<'_>> {
        if limit == 0 {
            return Vec::new();
        }
        let Some((key, start)) = self.prefix_start(prefix) else {
            return Vec::new();
        };
        let mut matches: Vec<&Word> = self.words[start..]
            .iter()
            .take_while(|word| word.key.starts_with(&key))
            .collect();
        matches.sort_by(|a, b| {
            (b.key == key)
                .cmp(&(a.key == key))
                .then_with(|| b.frequency.cmp(&a.frequency))
                .then_with(|| a.key.cmp(&b.key))
        });
        matches
            .into_iter()
            .take(limit)
            .map(|word| EnglishCandidate {
                key: &word.key,
                spelling: &word.spelling,
                exact: word.key == key,
            })
            .collect()
    }

    /// Chinese gloss of an exact word, without the display truncation applied
    /// by the candidate popup. Casing is ignored.
    pub fn gloss(&self, letters: &str) -> Option<&str> {
        self.find_exact(letters)?.gloss.as_deref()
    }

    /// Stored IPA of an exact word, without display truncation.
    pub fn ipa(&self, letters: &str) -> Option<&str> {
        self.find_exact(letters)?.ipa.as_deref()
    }

    fn find_exact(&self, letters: &str) -> Option<&Word> {
        let (key, start) = self.prefix_start(letters)?;
        self.words.get(start).filter(|word| word.key == key)
    }
}

/// Parse the embedded files once. Rows are trusted build inputs, but every
/// column is still validated so a corrupted file fails loudly at first use.
fn load_builtin() -> EnglishLexicon {
    let mut glosses: HashMap<&str, String> = HashMap::new();
    for line in GLOSSARY_TSV.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let key = fields.next().expect("glossary key");
        let senses: Vec<&str> = fields.filter(|sense| !sense.is_empty()).collect();
        assert!(!key.is_empty() && !senses.is_empty(), "malformed glossary row");
        glosses.insert(key, senses.join("；"));
    }
    let mut pronunciations: HashMap<&str, String> = HashMap::new();
    for line in IPA_TSV.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, ipa) = line.split_once('\t').expect("ipa row");
        assert!(!key.is_empty() && ipa.starts_with('/') && ipa.ends_with('/'), "malformed ipa row");
        pronunciations.insert(key, ipa.to_owned());
    }
    let mut entries = Vec::new();
    for line in BUILTIN_TSV.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let spelling = fields.next().expect("english spelling");
        let listed_key = fields.next().expect("english key");
        let frequency = fields.next().expect("english frequency");
        let letters = spelling.replace(['-', '\''], "");
        assert!(valid_word(&letters) && spelling.len() <= MAX_ENGLISH_WORD_LEN, "invalid english word");
        let key = letters.to_ascii_lowercase();
        assert_eq!(key, listed_key, "english key mismatch");
        let frequency: u32 = frequency.parse().expect("english frequency");
        assert!(entries.len() < MAX_ENGLISH_WORDS, "too many english words");
        entries.push(Word {
            gloss: glosses.remove(key.as_str()).map(String::into_boxed_str),
            ipa: pronunciations.remove(key.as_str()).map(String::into_boxed_str),
            key,
            spelling: spelling.to_owned(),
            frequency,
        });
    }
    for spelling in SUPPLEMENTAL_WORDS {
        let key = spelling.to_ascii_lowercase();
        if entries.iter().any(|word| word.key == key) {
            continue;
        }
        entries.push(Word {
            key,
            spelling: (*spelling).to_owned(),
            frequency: 0,
            gloss: None,
            ipa: None,
        });
    }
    assert!(!entries.is_empty(), "empty english wordlist");
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    entries.dedup_by(|a, b| a.key == b.key);
    EnglishLexicon { words: Words(Arc::new(entries)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_has_original_common_and_technical_vocabulary() {
        let lex = EnglishLexicon::builtin();
        assert!(lex.len() > 300);
        assert!(!lex.is_empty());
        for word in ["hello", "windows", "python", "github", "chatgpt", "an", "keyboard", "async"] {
            assert!(lex.exact(word).is_some(), "missing {word}");
        }
        for word in ["nihao", "zhongguo"] {
            assert!(!lex.has_prefix(word));
        }
        for word in &lex.words {
            assert!(valid_word(&word.spelling));
            assert_eq!(word.key, word.spelling.to_ascii_lowercase());
        }
        assert!(lex.words.windows(2).all(|pair| pair[0].key < pair[1].key));
    }

    #[test]
    fn required_words_remain_prefixes_at_fourth_fifth_and_final_key() {
        let lex = EnglishLexicon::builtin();
        for word in ["hello", "windows", "python", "github", "chatgpt"] {
            for end in 1..=word.len() {
                assert!(lex.has_prefix(&word[..end]), "lost {word} at {end}");
            }
            assert!(lex.exact(word).is_some());
            assert!(!lex.has_prefix(&format!("{word}qq")));
        }
        assert!(lex.has_prefix("z"));
        assert!(lex.has_prefix("zoom"));
    }

    #[test]
    fn case_insensitive_match_retains_customary_spelling_separately() {
        let lex = EnglishLexicon::builtin();
        let hit = lex.exact("cHaTgPt").unwrap();
        assert_eq!(hit, EnglishCandidate { key: "chatgpt", spelling: "ChatGPT", exact: true });
        assert_eq!(lex.exact("GITHUB").unwrap().spelling, "GitHub");
        assert_eq!(lex.lookup("PYTH", 1)[0].key, "python");
    }

    #[test]
    fn exact_precedes_extensions_limits_and_unrelated_ranges() {
        let lex = EnglishLexicon::from_words(["zebra", "hello", "help", "he", "apple"]).unwrap();
        let hits = lex.lookup("HE", usize::MAX);
        assert_eq!(hits.iter().map(|hit| hit.key).collect::<Vec<_>>(), ["he", "hello", "help"]);
        assert!(hits[0].exact);
        assert!(hits[1..].iter().all(|hit| !hit.exact));
        assert_eq!(lex.lookup("he", 2), hits[..2]);
        assert!(lex.lookup("he", 0).is_empty());
        assert!(lex.exact("hel").is_none());
        assert!(lex.lookup("zz", 5).is_empty());
    }

    #[test]
    fn duplicates_keep_first_supplied_spelling() {
        let lex = EnglishLexicon::from_words(["GitHub", "hello", "GITHUB", "Hello"]).unwrap();
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.exact("github").unwrap().spelling, "GitHub");
        assert_eq!(lex.exact("hello").unwrap().spelling, "hello");
    }

    #[test]
    fn personal_spellings_keep_their_punctuation() {
        let words = EnglishLexicon::from_words(["can't", "Wi-Fi", "Mulong"]).unwrap();
        assert_eq!(words.exact("wifi").unwrap().spelling, "Wi-Fi");
        assert!(words.exact("mulong").is_some());
    }

    #[test]
    fn malformed_snapshot_is_rejected_without_echoing_input() {
        for invalid in ["", "two words", "line\nbreak", "secret123", "a\0b", "你好", "café", "C:\\private", "user@example"] {
            assert!(matches!(EnglishLexicon::from_words(["valid", invalid]),
                Err(EnglishLexiconError::InvalidWord { index: 1 })));
            let lex = EnglishLexicon::builtin();
            assert!(!lex.has_prefix(invalid));
            assert!(lex.exact(invalid).is_none());
            assert!(lex.lookup(invalid, 9).is_empty());
        }
        let error = EnglishLexicon::from_words(["sensitive123"]).unwrap_err();
        assert_eq!(error.to_string(), "invalid English word at index 0");
    }

    #[test]
    fn word_and_record_bounds_are_enforced() {
        let longest = "a".repeat(MAX_ENGLISH_WORD_LEN);
        let lex = EnglishLexicon::from_words([longest.as_str()]).unwrap();
        assert!(lex.exact(&longest).is_some());
        let too_long = format!("{longest}a");
        assert!(matches!(EnglishLexicon::from_words([too_long.as_str()]),
            Err(EnglishLexiconError::InvalidWord { index: 0 })));
        assert!(!lex.has_prefix(&too_long));
        assert_eq!(EnglishLexicon::from_words(std::iter::repeat_n("word", MAX_ENGLISH_WORDS))
            .unwrap().len(), 1);
        assert!(matches!(EnglishLexicon::from_words(std::iter::repeat_n("word", MAX_ENGLISH_WORDS + 1)),
            Err(EnglishLexiconError::TooManyWords)));
    }

    #[test]
    fn empty_snapshot_does_not_claim_any_prefix() {
        let lex = EnglishLexicon::default();
        assert!(lex.is_empty());
        assert_eq!(lex.len(), 0);
        assert!(!lex.has_prefix("a"));
        assert!(lex.exact("a").is_none());
        assert!(lex.lookup("a", usize::MAX).is_empty());
        assert!(EnglishLexicon::from_words(std::iter::empty::<&str>()).unwrap().is_empty());
    }

    #[test]
    fn builtin_uses_authorized_qingjian_words_glosses_and_ipa() {
        let lex = EnglishLexicon::builtin();
        assert_eq!(lex.len(), 94_568 + SUPPLEMENTAL_WORDS.len());
        for word in ["computer", "apple", "developer", "openai", "api", "github", "async", "gguf"] {
            assert!(lex.exact(word).is_some(), "missing {word}");
        }
        assert_eq!(lex.exact("github").unwrap().spelling, "GitHub");
        assert_eq!(lex.exact("openai").unwrap().spelling, "OpenAI");
        assert_eq!(lex.gloss("hello"), Some("int. 你好"));
        assert_eq!(lex.gloss("HELLO"), Some("int. 你好"));
        assert_eq!(lex.gloss("computer"), Some("n. 电脑"));
        assert_eq!(lex.gloss("chatgpt"), None);
        assert_eq!(lex.gloss("async"), None);
        assert_eq!(lex.ipa("hello"), Some("/həˈloʊ/"));
        assert_eq!(lex.ipa("computer"), Some("/kəmˈpjutɚ/"));
        assert_eq!(lex.ipa("chatgpt"), None);
        assert_eq!(lex.ipa("zzzznotaword"), None);
        // Frequency orders built-in prefix candidates; exact still leads.
        assert_eq!(
            lex.lookup("compu", 3).iter().map(|hit| hit.key).collect::<Vec<_>>(),
            ["computer", "computers", "computing"]
        );
        assert_eq!(lex.lookup("pyth", 1)[0].key, "python");
        let he = lex.lookup("he", 2);
        assert_eq!((he[0].key, he[0].exact), ("he", true));
        assert!(!he[1].exact);
    }
}
