//! Reader for the Microsoft Pinyin lexicon `ChsPinyin.lex` (`IMED` version 6),
//! used for Wubi/Pinyin mixed input.
//!
//! Layout (little-endian), worked out from the Windows 10 file (528,262 words):
//!
//! ```text
//! 0x00  4        magic "IMED"
//! 0x04  u32      version 6
//! 0xc0  8 x u32  absolute section offsets; a section ends where the next
//!                one starts, the last one at the end of the file
//! section 0  u32 count, then count x { u16 simplified char, u16 traditional
//!            char, u32 reading }; reading bits 0..12 = syllable id, bits
//!            12..16 = tone. Ids below 0x80 are unused (reading 0xffffffff).
//! section 2  word groups: { u16 count, u16 0xffff }, then count records
//!            { u16, u8, u8 flags (bits 6..8 = 1, bits 0..6 = length),
//!              u16 char id[length] } padded to a multiple of 4 bytes
//! section 6  "STX0", u32 count, then count x 16-byte NUL-padded UTF-16
//!            syllables ("a" .. "zuo"; u-umlaut is spelled `v`)
//! ```
//!
//! All words of one pinyin sequence lie in a single group, in frequency order
//! (`ni` -> 你 尼 拟, `shi` -> 是 时 十). The meaning of the first three record
//! bytes is not established, so candidates are ranked by their file order.

use crate::format::LexError;
use std::fs;
use std::path::Path;

const MAGIC: &[u8; 4] = b"IMED";
const VERSION: u32 = 6;
const SECTION_TABLE: usize = 0xc0;
const SECTION_COUNT: usize = 8;
const SYLLABLE_MAGIC: &[u8; 4] = b"STX0";
const SYLLABLE_SIZE: usize = 16;
/// Char ids below this are unused placeholders.
const FIRST_CHAR_ID: usize = 0x80;

/// A word found by a pinyin lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinyinCandidate {
    pub word: String,
    /// Pinyin letters without separators, e.g. `gongzuo`.
    pub pinyin: String,
    /// File order of the word; lower is more frequent within a pinyin sequence.
    pub rank: u32,
    /// The whole pinyin sequence was typed (not just a prefix of it).
    pub exact: bool,
}

#[derive(Clone, Copy, Debug)]
struct Word {
    key_start: u32,
    key_len: u8,
    word_start: u32,
    word_len: u8,
    rank: u32,
}

/// The pinyin word list, sorted by pinyin key for prefix lookups.
pub struct PinyinLexicon {
    keys: String,
    words: String,
    entries: Vec<Word>,
    /// Indexes into `entries` sorted by `(word, rank)`, for word -> pinyin.
    by_word: Vec<u32>,
}

fn rd_u16(raw: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(raw.get(off..off + 2)?.try_into().ok()?))
}

fn rd_u32(raw: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(raw.get(off..off + 4)?.try_into().ok()?))
}

fn malformed(offset: usize, reason: &'static str) -> LexError {
    LexError::Record { offset, reason }
}

impl PinyinLexicon {
    /// Read and parse `ChsPinyin.lex` from disk.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LexError> {
        Self::from_bytes(&fs::read(path.as_ref())?)
    }

    /// Parse an in-memory `IMED` image.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, LexError> {
        let header_end = SECTION_TABLE + SECTION_COUNT * 4;
        if raw.len() < header_end {
            return Err(LexError::TooShort(raw.len()));
        }
        if &raw[..4] != MAGIC {
            let mut magic = [0u8; 8];
            magic.copy_from_slice(&raw[..8]);
            return Err(LexError::BadMagic(magic));
        }
        let version = rd_u32(raw, 4).unwrap_or(0);
        if version != VERSION {
            return Err(LexError::BadVersion(version));
        }
        let mut bounds = [0usize; SECTION_COUNT + 1];
        for (index, bound) in bounds.iter_mut().take(SECTION_COUNT).enumerate() {
            *bound = rd_u32(raw, SECTION_TABLE + index * 4).unwrap_or(0) as usize;
        }
        bounds[SECTION_COUNT] = raw.len();
        if bounds[0] < header_end || bounds.windows(2).any(|pair| pair[0] > pair[1]) {
            return Err(malformed(SECTION_TABLE, "section table is not ordered"));
        }
        let syllables = read_syllables(raw, bounds[6], bounds[7])?;
        let chars = read_chars(raw, bounds[0], bounds[1], syllables.len())?;
        read_words(raw, bounds[2], bounds[3], &chars, &syllables)
    }

    /// Build a table from `(pinyin letters, word)` pairs in frequency order.
    /// Used by tests and tooling.
    pub fn from_words(words: &[(&str, &str)]) -> Self {
        let mut lex = PinyinLexicon {
            keys: String::new(),
            words: String::new(),
            entries: Vec::new(),
            by_word: Vec::new(),
        };
        for (rank, (key, word)) in words.iter().enumerate() {
            let key_start = lex.keys.len();
            let word_start = lex.words.len();
            lex.keys.push_str(key);
            lex.words.push_str(word);
            lex.push(key_start, word_start, rank as u32);
        }
        lex.sort();
        lex
    }

    /// Record the word whose key and text end the `keys` and `words` buffers.
    fn push(&mut self, key_start: usize, word_start: usize, rank: u32) {
        let key_len = self.keys.len() - key_start;
        let word_len = self.words.len() - word_start;
        if key_len <= u8::MAX as usize && word_len <= u8::MAX as usize {
            self.entries.push(Word {
                key_start: key_start as u32,
                key_len: key_len as u8,
                word_start: word_start as u32,
                word_len: word_len as u8,
                rank,
            });
        }
    }

    /// Sort entries by `(key, rank)` for prefix lookups, then build the
    /// word index.
    fn sort(&mut self) {
        let PinyinLexicon { keys, entries, .. } = self;
        entries.sort_by(|a, b| {
            let key_a = &keys[a.key_start as usize..][..a.key_len as usize];
            let key_b = &keys[b.key_start as usize..][..b.key_len as usize];
            key_a.cmp(key_b).then(a.rank.cmp(&b.rank))
        });
        let mut by_word: Vec<u32> = (0..self.entries.len() as u32).collect();
        by_word.sort_by(|&a, &b| {
            let (a, b) = (&self.entries[a as usize], &self.entries[b as usize]);
            self.word(a).cmp(self.word(b)).then(a.rank.cmp(&b.rank))
        });
        self.by_word = by_word;
    }

    /// Pinyin letters of `word` (编码互查). A word with several readings
    /// gives its most frequent one (的 -> `de`).
    pub fn pinyin_of(&self, word: &str) -> Option<&str> {
        let start = self
            .by_word
            .partition_point(|&i| self.word(&self.entries[i as usize]) < word);
        let entry = &self.entries[*self.by_word.get(start)? as usize];
        (self.word(entry) == word).then(|| self.key(entry))
    }

    /// Number of words.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn key(&self, word: &Word) -> &str {
        let start = word.key_start as usize;
        &self.keys[start..start + word.key_len as usize]
    }

    fn word(&self, word: &Word) -> &str {
        let start = word.word_start as usize;
        &self.words[start..start + word.word_len as usize]
    }

    /// Up to `limit` words for typed pinyin letters: words whose whole pinyin
    /// matches come first, then words whose pinyin starts with `input`, each
    /// in frequency order. A word is listed once.
    pub fn lookup(&self, input: &str, limit: usize) -> Vec<PinyinCandidate> {
        if input.is_empty() || limit == 0 {
            return Vec::new();
        }
        let start = self.entries.partition_point(|w| self.key(w) < input);
        let mut exact: Vec<&Word> = Vec::new();
        let mut prefix: Vec<&Word> = Vec::new();
        for word in &self.entries[start..] {
            let key = self.key(word);
            if !key.starts_with(input) {
                break;
            }
            if key.len() == input.len() {
                exact.push(word);
            } else {
                prefix.push(word);
            }
        }
        // Exact matches are already in rank order (entries sort by key, rank).
        prefix.sort_by_key(|w| w.rank);
        let mut seen = std::collections::HashSet::new();
        exact
            .into_iter()
            .chain(prefix)
            .filter(|w| seen.insert(self.word(w)))
            .take(limit)
            .map(|w| PinyinCandidate {
                word: self.word(w).to_string(),
                pinyin: self.key(w).to_string(),
                rank: w.rank,
                exact: w.key_len as usize == input.len(),
            })
            .collect()
    }

    /// True when some word's pinyin starts with `input`.
    pub fn has_prefix(&self, input: &str) -> bool {
        let start = self.entries.partition_point(|w| self.key(w) < input);
        self.entries
            .get(start)
            .is_some_and(|w| self.key(w).starts_with(input))
    }
}

fn read_syllables(raw: &[u8], start: usize, end: usize) -> Result<Vec<String>, LexError> {
    if raw.get(start..start + 4) != Some(SYLLABLE_MAGIC) {
        return Err(malformed(start, "syllable table magic is not STX0"));
    }
    let count = rd_u32(raw, start + 4).unwrap_or(0) as usize;
    let table = start + 8;
    if table + count * SYLLABLE_SIZE > end {
        return Err(malformed(start, "syllable table overruns its section"));
    }
    Ok((0..count)
        .map(|index| {
            let off = table + index * SYLLABLE_SIZE;
            let units: Vec<u16> = raw[off..off + SYLLABLE_SIZE]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16_lossy(&units)
        })
        .collect())
}

/// Char table: `(character, syllable id)` per char id; `None` for unused ids.
fn read_chars(
    raw: &[u8],
    start: usize,
    end: usize,
    syllables: usize,
) -> Result<Vec<Option<(char, u16)>>, LexError> {
    let count = rd_u32(raw, start).unwrap_or(0) as usize;
    if start + 4 + count * 8 > end {
        return Err(malformed(start, "char table overruns its section"));
    }
    Ok((0..count)
        .map(|id| {
            let off = start + 4 + id * 8;
            if id < FIRST_CHAR_ID {
                return None;
            }
            let ch = char::from_u32(rd_u16(raw, off)? as u32)?;
            let syllable = (rd_u32(raw, off + 4)? & 0xfff) as u16;
            ((syllable as usize) < syllables).then_some((ch, syllable))
        })
        .collect())
}

fn read_words(
    raw: &[u8],
    start: usize,
    end: usize,
    chars: &[Option<(char, u16)>],
    syllables: &[String],
) -> Result<PinyinLexicon, LexError> {
    let mut lex = PinyinLexicon {
        keys: String::new(),
        words: String::new(),
        entries: Vec::new(),
        by_word: Vec::new(),
    };
    let mut off = start;
    let mut rank = 0u32;
    while off < end {
        let count = rd_u16(raw, off).ok_or(malformed(off, "truncated group header"))?;
        if rd_u16(raw, off + 2) != Some(0xffff) {
            return Err(malformed(off, "missing group marker"));
        }
        off += 4;
        for _ in 0..count {
            let flags = *raw.get(off + 3).ok_or(malformed(off, "truncated record"))?;
            let len = (flags & 0x3f) as usize;
            if flags >> 6 != 1 || len == 0 {
                return Err(malformed(off, "bad record flags"));
            }
            let next = off + 4 + (2 * len).div_ceil(4) * 4;
            if next > end {
                return Err(malformed(off, "record overruns its section"));
            }
            let key_start = lex.keys.len();
            let word_start = lex.words.len();
            for index in 0..len {
                let id = rd_u16(raw, off + 4 + index * 2).unwrap_or(0) as usize;
                let (ch, syllable) = chars
                    .get(id)
                    .copied()
                    .flatten()
                    .ok_or(malformed(off, "unknown char id"))?;
                lex.words.push(ch);
                lex.keys.push_str(&syllables[syllable as usize]);
            }
            lex.push(key_start, word_start, rank);
            rank += 1;
            off = next;
        }
    }
    lex.sort();
    Ok(lex)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal `IMED` image: `syllables`, chars as `(char, syllable
    /// index)`, and groups of words given as char indexes into `chars`.
    fn image(syllables: &[&str], chars: &[(char, u16)], groups: &[&[&[usize]]]) -> Vec<u8> {
        let mut raw = vec![0u8; 0x100];
        raw[..4].copy_from_slice(MAGIC);
        raw[4..8].copy_from_slice(&VERSION.to_le_bytes());
        let mut bounds = [0u32; SECTION_COUNT];
        bounds[0] = raw.len() as u32;
        let total = FIRST_CHAR_ID + chars.len();
        raw.extend((total as u32).to_le_bytes());
        for id in 0..total {
            match id.checked_sub(FIRST_CHAR_ID).map(|i| chars[i]) {
                Some((ch, syllable)) => {
                    raw.extend((ch as u16).to_le_bytes());
                    raw.extend((ch as u16).to_le_bytes());
                    raw.extend((0x1000 | syllable as u32).to_le_bytes());
                }
                None => raw.extend([0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]),
            }
        }
        bounds[1] = raw.len() as u32;
        bounds[2] = raw.len() as u32;
        for group in groups {
            raw.extend((group.len() as u16).to_le_bytes());
            raw.extend([0xff, 0xff]);
            for word in *group {
                raw.extend([0, 0, 0, 0x40 | word.len() as u8]);
                for &index in *word {
                    raw.extend(((FIRST_CHAR_ID + index) as u16).to_le_bytes());
                }
                if word.len() % 2 == 1 {
                    raw.extend([0, 0]);
                }
            }
        }
        for bound in &mut bounds[3..6] {
            *bound = raw.len() as u32;
        }
        bounds[6] = raw.len() as u32;
        raw.extend(SYLLABLE_MAGIC);
        raw.extend((syllables.len() as u32).to_le_bytes());
        for syllable in syllables {
            let mut cell = [0u8; SYLLABLE_SIZE];
            for (i, unit) in syllable.encode_utf16().enumerate() {
                cell[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
            raw.extend(cell);
        }
        bounds[7] = raw.len() as u32;
        for (index, bound) in bounds.iter().enumerate() {
            let off = SECTION_TABLE + index * 4;
            raw[off..off + 4].copy_from_slice(&bound.to_le_bytes());
        }
        raw
    }

    fn sample() -> PinyinLexicon {
        let syllables = ["gong", "ni", "zuo"];
        let chars = [('你', 1), ('尼', 1), ('工', 0), ('作', 2), ('共', 0), ('做', 2)];
        // Group order is frequency order: 你 before 尼, 工作 before 共做.
        let image = image(&syllables, &chars, &[&[&[0], &[1]], &[&[2, 3], &[4, 5], &[2]]]);
        PinyinLexicon::from_bytes(&image).expect("sample parses")
    }

    fn words(found: &[PinyinCandidate]) -> Vec<&str> {
        found.iter().map(|c| c.word.as_str()).collect()
    }

    #[test]
    fn exact_pinyin_in_frequency_order() {
        let lex = sample();
        assert_eq!(lex.len(), 5);
        assert_eq!(words(&lex.lookup("ni", 9)), ["你", "尼"]);
        let found = lex.lookup("gongzuo", 9);
        assert_eq!(words(&found), ["工作", "共做"]);
        assert!(found.iter().all(|c| c.exact && c.pinyin == "gongzuo"));
    }

    #[test]
    fn exact_matches_come_before_longer_pinyin() {
        let lex = sample();
        let found = lex.lookup("gong", 9);
        assert_eq!(words(&found), ["工", "工作", "共做"]);
        assert!(found[0].exact && !found[1].exact);
        assert_eq!(words(&lex.lookup("gongz", 1)), ["工作"]);
    }

    #[test]
    fn word_to_pinyin_prefers_the_most_frequent_reading() {
        let lex = PinyinLexicon::from_words(&[
            ("de", "的"),
            ("gongzuo", "工作"),
            ("di", "的"),
        ]);
        assert_eq!(lex.pinyin_of("的"), Some("de"));
        assert_eq!(lex.pinyin_of("工作"), Some("gongzuo"));
        assert_eq!(lex.pinyin_of("工"), None);
        assert_eq!(sample().pinyin_of("共做"), Some("gongzuo"));
    }

    #[test]
    fn unknown_pinyin_finds_nothing() {
        let lex = sample();
        assert!(lex.lookup("xyz", 9).is_empty());
        assert!(lex.has_prefix("go"));
        assert!(!lex.has_prefix("xi"));
    }

    #[test]
    fn from_words_matches_a_parsed_image() {
        let lex = PinyinLexicon::from_words(&[
            ("ni", "你"),
            ("ni", "尼"),
            ("gongzuo", "工作"),
            ("gongzuo", "共做"),
            ("gong", "工"),
        ]);
        let parsed = sample();
        for input in ["ni", "gong", "gongzuo", "g"] {
            assert_eq!(lex.lookup(input, 9), parsed.lookup(input, 9), "{input}");
        }
    }

    #[test]
    fn rejects_other_files() {
        let mut raw = image(&["a"], &[], &[]);
        raw[0] = b'X';
        assert!(matches!(PinyinLexicon::from_bytes(&raw), Err(LexError::BadMagic(_))));
    }
}
