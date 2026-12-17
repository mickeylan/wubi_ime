//! Local English vocabulary for mixed input, independent of Wubi/Pinyin data.
//!
//! The built-in list is hand-curated for this project, not imported from a
//! third-party dictionary. This immutable index does no I/O, logging or learning.
//! Prefix/exact matches are evidence for the session's arbitration policy, NOT
//! permission to override Chinese candidates or to learn text. Callers must gate
//! sensitive contexts and decide whether to preserve typed or customary casing.

/// Bounds for a vocabulary snapshot, including any future personal overlay.
pub const MAX_ENGLISH_WORDS: usize = 32_768;
pub const MAX_ENGLISH_WORD_LEN: usize = 64;

// Original selection of everyday words and software terminology. Casing is
// metadata only; matching is ASCII case-insensitive. No usage history is stored.
const BUILTIN_WORDS: &str = "
a about add after again all also an and any app application are array as ask at
back be because before best between big bit book both branch buffer bug build
but by byte cache call can case change check child class clear click client
close code color column command commit common compile config connect console
const continue control copy core count create current cursor custom cut data
database date day debug default delete desktop dialog dictionary directory do
document done double down download draw drive each edit editor else email empty
end engine English enter enum error event example export false fast field file
filter find first fix flag focus folder font for format forward free from full
function get give go good group had handle has hash have header hello help here
high history home hook host hotkey how icon if image import in index info input
insert install instance int interface into is issue it item join JSON just keep
key keyboard kind know language last later layout learn left length let library
like line link list load local lock log long look loop low main make map match
max memory menu message method min mode model module more mouse move much must
my name need network new next no node not note now null number object of off
OK old on once one only open option or order other our out output over own
package page pair panel parse part password path people picture place please
plugin point pointer port position prefix press print private process profile
project property public push put query queue range rank raw read ready record
redo ref refresh release remove render request reset resize response restore
result return right root row run Rust safe same save screen script scroll search
second select self send server session set setting shared shift short should show
simple size skip small snapshot so some sort source space start state static
status stop store string struct style success switch system table take target
task test text than thank that the their them then there these they thing this
thread time to today token tool top true try type undo Unicode union update
upload use user value vector version view virtual wait want was way we web week
well were what when where which while white who why width will window Windows
with word work world would write year yes you your zero zoom
API ASCII async await backend Bash Boolean browser callback Cargo ChatGPT
Chrome CLI CSS Docker frontend Git GitHub Google HTML HTTP HTTPS Java JavaScript
Linux Markdown Microsoft mutex offline online OpenAI PowerShell Python README
regex repository rollback runtime SDK shell SQL terminal timeout TOML TSF
TypeScript UI URL UTF Win WinUI XML YAML zip
ComfyUI CUDA GGUF llama Qwen GPU CPU NVIDIA Linux Ubuntu macOS Android iPhone
WeChat VSCode TensorFlow PyTorch JavaScript npm pip CMake Excel Chrome Firefox
";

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
}

/// Case-insensitive sorted index. Each spelling is stored once; prefixes are
/// found by binary search rather than materializing every possible prefix.
#[derive(Debug, Default)]
pub struct EnglishLexicon {
    words: Vec<Word>,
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
    pub fn builtin() -> Self {
        Self::from_words(BUILTIN_WORDS.split_ascii_whitespace())
            .expect("built-in English vocabulary must be valid")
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
            });
        }
        // Stable sort preserves the first supplied spelling for duplicate keys.
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        entries.dedup_by(|a, b| a.key == b.key);
        Ok(Self { words: entries })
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

    /// Complete words beginning with `prefix`, exact word first and then in
    /// lexical order. This deterministic order is not a frequency estimate or
    /// the final mixed-input ranking. No unrelated range is scanned, and result
    /// allocation is bounded by min(limit, matching words).
    pub fn lookup(&self, prefix: &str, limit: usize) -> Vec<EnglishCandidate<'_>> {
        if limit == 0 {
            return Vec::new();
        }
        let Some((key, start)) = self.prefix_start(prefix) else {
            return Vec::new();
        };
        self.words[start..].iter()
            .take_while(|word| word.key.starts_with(&key))
            .take(limit)
            .map(|word| EnglishCandidate {
                key: &word.key,
                spelling: &word.spelling,
                exact: word.key == key,
            })
            .collect()
    }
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
}
