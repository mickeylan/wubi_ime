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
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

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
    /// Every syllable was supplied, in full or by its first letter.
    pub exact: bool,
}

#[derive(Clone, Copy, Debug)]
struct Word {
    key_start: u32,
    key_len: u8,
    word_start: u32,
    word_len: u8,
    rank: u32,
    initials_start: u32,
    initials_len: u8,
    /// Entry index of this word's lowest-rank reading; the reading
    /// `pinyin_of` returns. Keeping the index avoids a binary search per
    /// match when computing `preferred_reading`.
    preferred_entry: u32,
    /// Shared id for entries with identical word text, used for query-time
    /// deduplication without hashing every word string.
    word_group: u32,
}

/// Borrowed match metadata for callers that rank pinyin candidates without
/// materializing the full reading string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinyinMatch<'a> {
    pub word: &'a str,
    pub pinyin: &'a str,
    pub rank: u32,
    pub exact: bool,
    pub initials: &'a str,
    /// True when the word's preferred reading equals the typed input, i.e.
    /// `pinyin_of(word) == Some(input)`.
    pub preferred_reading: bool,
}

/// One node per syllable prefix, not per full/abbreviated spelling variant.
/// This avoids generating 2^N mixed spellings for an N-syllable word.
#[derive(Default)]
struct PinyinNode {
    /// Sorted by syllable; most nodes have very few children, so a compact
    /// sorted vector avoids a heap-allocated B-tree node per trie node.
    children: Vec<(String, usize)>,
    entries: Vec<u32>,
}

/// Reusable per-lexicon lookup workspace, guarded so the immutable lexicon can
/// stay `Sync`. Generation stamps replace zeroing dense marker arrays for every
/// keystroke.
#[derive(Default)]
struct QueryScratch {
    generation: u32,
    entry_stamp: Vec<u32>,
    entry_state: Vec<u8>,
    node_stamp: Vec<u32>,
    node_state: Vec<u8>,
    word_stamp: Vec<u32>,
    matched: Vec<u32>,
    exact_bits: Vec<u64>,
    prefix_bits: Vec<u64>,
    roots_pending: Vec<(usize, usize)>,
    roots_seen: HashSet<(usize, usize)>,
    roots: Vec<(usize, bool)>,
}

impl QueryScratch {
    fn next_generation(&mut self) -> u32 {
        if self.generation == u32::MAX {
            self.entry_stamp.fill(0);
            self.node_stamp.fill(0);
            self.word_stamp.fill(0);
            self.generation = 1;
        } else {
            self.generation += 1;
        }
        self.generation
    }
}

/// The pinyin word list with a syllable trie and reverse word index.
pub struct PinyinLexicon {
    keys: String,
    words: String,
    /// First letter of each actual syllable, not a guessed split of the key.
    initials: String,
    entries: Vec<Word>,
    /// Indexes into `entries` sorted by `(word, rank)`, for word -> pinyin.
    by_word: Vec<u32>,
    /// Entry index per original file rank, for rank-ordered lookup output.
    by_rank: Vec<u32>,
    /// Number of distinct word groups in `entries`.
    word_groups: u32,
    index: Vec<PinyinNode>,
    /// True when any entry has unknown syllable boundaries and needs the
    /// legacy full-key prefix scan.
    legacy: bool,
    scratch: Mutex<QueryScratch>,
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
            initials: String::new(),
            entries: Vec::new(),
            by_word: Vec::new(),
            by_rank: Vec::new(),
            word_groups: 0,
            index: vec![PinyinNode::default()],
            legacy: false,
            scratch: Mutex::new(QueryScratch::default()),
        };
        for (rank, (key, word)) in words.iter().enumerate() {
            let key_start = lex.keys.len();
            let word_start = lex.words.len();
            let syllables: Vec<_> = key.split_whitespace().collect();
            lex.keys.push_str(&syllables.concat());
            lex.words.push_str(word);
            // Unseparated multi-character fixture keys have no known boundary.
            let initials = if syllables.len() == word.chars().count() {
                syllables
                    .iter()
                    .filter_map(|s| s.chars().next())
                    .collect::<String>()
            } else {
                String::new()
            };
            lex.push(key_start, word_start, rank as u32, &initials, &syllables);
        }
        lex.sort();
        lex
    }

    /// Record the word whose key and text end the `keys` and `words` buffers.
    fn push(
        &mut self,
        key_start: usize,
        word_start: usize,
        rank: u32,
        initials: &str,
        syllables: &[&str],
    ) {
        let key_len = self.keys.len() - key_start;
        let word_len = self.words.len() - word_start;
        if key_len <= u8::MAX as usize && word_len <= u8::MAX as usize {
            self.entries.push(Word {
                key_start: key_start as u32,
                key_len: key_len as u8,
                word_start: word_start as u32,
                word_len: word_len as u8,
                rank,
                initials_start: self.initials.len() as u32,
                initials_len: initials.len() as u8,
                preferred_entry: u32::MAX,
                word_group: u32::MAX,
            });
            self.initials.push_str(initials);
            if initials.is_empty() {
                self.legacy = true;
            }
            // Unknown fixture boundaries retain full-pinyin prefix lookup only.
            if !initials.is_empty() {
                let mut node = 0;
                for &syllable in syllables {
                    let position = self.index[node]
                        .children
                        .binary_search_by(|(name, _)| name.as_str().cmp(syllable));
                    node = match position {
                        Ok(position) => self.index[node].children[position].1,
                        Err(position) => {
                            let child = self.index.len();
                            self.index.push(PinyinNode::default());
                            self.index[node]
                                .children
                                .insert(position, (syllable.to_string(), child));
                            child
                        }
                    };
                }
                // Ranks are stable while entries are subsequently sorted.
                self.index[node].entries.push(rank);
            }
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
        let PinyinLexicon { words, entries, by_word, .. } = self;
        let mut previous: Option<usize> = None;
        let mut preferred = 0u32;
        let mut group = 0u32;
        for &entry in by_word.iter() {
            let idx = entry as usize;
            let same = previous.is_some_and(|p| {
                let a = &entries[p];
                let b = &entries[idx];
                words[a.word_start as usize..][..a.word_len as usize]
                    == words[b.word_start as usize..][..b.word_len as usize]
            });
            if !same {
                if previous.is_some() {
                    group += 1;
                }
                preferred = idx as u32;
            }
            entries[idx].preferred_entry = preferred;
            entries[idx].word_group = group;
            previous = Some(idx);
        }
        self.word_groups = if previous.is_some() { group + 1 } else { 0 };
        // Ranks are sparse only when malformed/oversized records were skipped;
        // a direct rank-indexed table is much smaller and faster than hashing
        // every rank while sorting the trie.
        let max_rank = self
            .entries
            .iter()
            .map(|entry| entry.rank as usize + 1)
            .max()
            .unwrap_or(0);
        self.by_rank = vec![u32::MAX; max_rank];
        for (i, entry) in self.entries.iter().enumerate() {
            self.by_rank[entry.rank as usize] = i as u32;
        }
        let by_rank = &self.by_rank;
        for node in &mut self.index {
            for entry in &mut node.entries {
                let rank = *entry as usize;
                *entry = by_rank[rank];
            }
        }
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

    /// Initials of the reading actually offered for `input` and `word`.
    /// In particular, a polyphonic word is not assigned its default reading.
    pub fn initials_for(&self, input: &str, word: &str) -> Option<&str> {
        let mut matches = Vec::new();
        self.matching_entries_into(input, &mut matches);
        let entry = matches
            .into_iter()
            .map(|(i, _)| &self.entries[i as usize])
            .find(|entry| self.word(entry) == word)?;
        let start = entry.initials_start as usize;
        let initials = &self.initials[start..start + entry.initials_len as usize];
        (!initials.is_empty()).then_some(initials)
    }

    /// Borrow every word and its original file rank for text-prefix indexing.
    /// Multiple readings remain separate; callers may deduplicate by word.
    /// Iteration follows internal key order, not frequency order.
    pub fn ranked_words(&self) -> impl Iterator<Item = (&str, u32)> {
        self.entries.iter().map(|entry| (self.word(entry), entry.rank))
    }

    /// Number of words.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Borrow a word by its internal entry index, so a ranked pool can keep
    /// only compact entry references instead of cloning every word string.
    pub fn entry_word(&self, entry_index: u32) -> Option<&str> {
        self.entries
            .get(entry_index as usize)
            .map(|entry| self.word(entry))
    }

    /// Initials of the reading stored at a stable internal entry index. The
    /// entry index already identifies the selected reading, so hot paths can
    /// reuse the initials carried by the match instead of running the lookup
    /// again for every displayed candidate.
    pub fn entry_initials(&self, entry_index: u32) -> Option<&str> {
        let entry = self.entries.get(entry_index as usize)?;
        let start = entry.initials_start as usize;
        Some(&self.initials[start..start + entry.initials_len as usize])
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

    /// Up to `limit` words, complete syllable matches before prefixes, then
    /// file frequency. Each syllable accepts its full spelling or first letter;
    /// the final syllable may also be partially typed. A word is listed once.
    pub fn lookup(&self, input: &str, limit: usize) -> Vec<PinyinCandidate> {
        let mut out = Vec::new();
        self.visit_matches(input, limit, |m| {
            out.push(PinyinCandidate {
                word: m.word.to_string(),
                pinyin: m.pinyin.to_string(),
                rank: m.rank,
                exact: m.exact,
            });
        });
        out
    }

    /// Borrowed matches for callers that only need words, ranks and readings,
    /// not owned `PinyinCandidate` strings. Ordering and deduplication match
    /// [`PinyinLexicon::lookup_with_initials`].
    pub fn lookup_matches(&self, input: &str, limit: usize) -> Vec<PinyinMatch<'_>> {
        let mut out = Vec::new();
        self.visit_matches(input, limit, |m| out.push(m));
        out
    }

    /// Visit up to `limit` matches without allocating an intermediate result
    /// list. Useful when the caller only maps or ranks the matches.
    pub fn visit_matches<'a>(
        &'a self,
        input: &str,
        limit: usize,
        mut visit: impl FnMut(PinyinMatch<'a>),
    ) {
        self.each_match(input, limit, |_, m| visit(m));
    }

    /// Like [`PinyinLexicon::visit_matches`], also handing out the stable
    /// internal entry index so callers can retrieve the word lazily with
    /// [`PinyinLexicon::entry_word`].
    pub fn visit_indexed_matches<'a>(
        &'a self,
        input: &str,
        limit: usize,
        visit: impl FnMut(u32, PinyinMatch<'a>),
    ) {
        self.each_match(input, limit, visit);
    }

    /// Keep the selected reading's initials attached through deduplication.
    /// Consumers must not infer a polyphonic word's reading from its text.
    pub fn lookup_with_initials(
        &self,
        input: &str,
        limit: usize,
    ) -> Vec<(PinyinCandidate, String)> {
        let mut out = Vec::new();
        self.visit_matches(input, limit, |m| {
            out.push((
                PinyinCandidate {
                    word: m.word.to_string(),
                    pinyin: m.pinyin.to_string(),
                    rank: m.rank,
                    exact: m.exact,
                },
                m.initials.to_string(),
            ));
        });
        out
    }

    fn each_match<'a>(
        &'a self,
        input: &str,
        limit: usize,
        mut visit: impl FnMut(u32, PinyinMatch<'a>),
    ) {
        if input.is_empty() || limit == 0 {
            return;
        }
        let mut entries = Vec::new();
        self.matching_entries_into(input, &mut entries);
        for (visited, (i, exact)) in entries.into_iter().enumerate() {
            if visited == limit {
                break;
            }
            let w = &self.entries[i as usize];
            let word = self.word(w);
            let start = w.initials_start as usize;
            visit(i, PinyinMatch {
                word,
                pinyin: self.key(w),
                rank: w.rank,
                exact,
                initials: &self.initials[start..start + w.initials_len as usize],
                preferred_reading: self.preferred_is(w, input),
            });
        }
    }

    fn preferred_is(&self, entry: &Word, input: &str) -> bool {
        self.key(&self.entries[entry.preferred_entry as usize]) == input
    }

    /// True when full, abbreviated or mixed input can reach an indexed word.
    pub fn has_prefix(&self, input: &str) -> bool {
        let has_roots = {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            self.fill_matching_roots(input, &mut scratch);
            !scratch.roots.is_empty()
        };
        if has_roots {
            return true;
        }
        self.legacy_prefix(input).next().is_some()
    }

    /// Trie roots reached after consuming input, written into `scratch.roots`.
    /// `true` means a syllable boundary; `false` means input ended inside that
    /// root's incoming edge.
    fn fill_matching_roots(&self, input: &str, scratch: &mut QueryScratch) {
        scratch.roots.clear();
        scratch.roots_pending.clear();
        scratch.roots_seen.clear();
        if input.is_empty() || !input.bytes().all(|b| b.is_ascii_lowercase()) {
            return;
        }
        scratch.roots_pending.push((0, 0));
        while let Some((node, offset)) = scratch.roots_pending.pop() {
            if !scratch.roots_seen.insert((node, offset)) {
                continue;
            }
            if offset == input.len() {
                scratch.roots.push((node, true));
                continue;
            }
            let remaining = &input[offset..];
            let first = &remaining[..1];
            // Only edges with this initial are examined, never the word list.
            let children = &self.index[node].children;
            let start = children.partition_point(|(syllable, _)| syllable.as_str() < first);
            for entry in &children[start..] {
                let syllable = entry.0.as_str();
                let child = entry.1;
                if !syllable.starts_with(first) {
                    break;
                }
                scratch.roots_pending.push((child, offset + 1));
                if syllable.len() > 1 && remaining.starts_with(syllable) {
                    scratch.roots_pending.push((child, offset + syllable.len()));
                } else if remaining.len() > 1 && syllable.starts_with(remaining) {
                    scratch.roots.push((child, false));
                }
            }
        }
    }

    fn legacy_prefix<'a>(&'a self, input: &'a str) -> impl Iterator<Item = u32> + 'a {
        let start = if self.legacy {
            self.entries.partition_point(|w| self.key(w) < input)
        } else {
            self.entries.len()
        };
        self.entries[start..]
            .iter()
            .enumerate()
            .take_while(move |(_, w)| !input.is_empty() && self.key(w).starts_with(input))
            .filter(|(_, w)| w.initials_len == 0)
            .map(move |(i, _)| (start + i) as u32)
    }

    fn matching_entries_into(&self, input: &str, out: &mut Vec<(u32, bool)>) {
        out.clear();
        if input.is_empty() || !input.bytes().all(|b| b.is_ascii_lowercase()) {
            return;
        }
        let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let generation = scratch.next_generation();
        if scratch.entry_stamp.len() < self.entries.len() {
            scratch.entry_stamp.resize(self.entries.len(), 0);
            scratch.entry_state.resize(self.entries.len(), 0);
        }
        if scratch.node_stamp.len() < self.index.len() {
            scratch.node_stamp.resize(self.index.len(), 0);
            scratch.node_state.resize(self.index.len(), 0);
        }
        if scratch.word_stamp.len() < self.word_groups as usize {
            scratch.word_stamp.resize(self.word_groups as usize, 0);
        }
        let bit_words = self.by_rank.len().div_ceil(64);
        if scratch.exact_bits.len() < bit_words {
            scratch.exact_bits.resize(bit_words, 0);
            scratch.prefix_bits.resize(bit_words, 0);
        }
        scratch.exact_bits[..bit_words].fill(0);
        scratch.prefix_bits[..bit_words].fill(0);
        self.fill_matching_roots(input, &mut scratch);
        scratch.matched.clear();
        // Bit 0/1 marks a prefix/exact visit to a node; 1/2 marks an entry's
        // prefix-only/exact state. Generation stamps avoid zeroing both dense
        // marker arrays on every keystroke.
        while let Some((node, exact)) = scratch.roots.pop() {
            let bit = if exact { 2u8 } else { 1u8 };
            if scratch.node_stamp[node] == generation {
                if scratch.node_state[node] & bit != 0 {
                    continue;
                }
                scratch.node_state[node] |= bit;
            } else {
                scratch.node_stamp[node] = generation;
                scratch.node_state[node] = bit;
            }
            for &entry in &self.index[node].entries {
                let slot = entry as usize;
                if scratch.entry_stamp[slot] != generation {
                    scratch.entry_stamp[slot] = generation;
                    scratch.entry_state[slot] = if exact { 2 } else { 1 };
                    scratch.matched.push(entry);
                } else if exact {
                    scratch.entry_state[slot] = 2;
                }
            }
            for child in &self.index[node].children {
                scratch.roots.push((child.1, false));
            }
        }
        if self.legacy {
            for i in self.legacy_prefix(input) {
                let slot = i as usize;
                let exact = self.key(&self.entries[slot]) == input;
                if scratch.entry_stamp[slot] != generation {
                    scratch.entry_stamp[slot] = generation;
                    scratch.matched.push(i);
                }
                scratch.entry_state[slot] = if exact { 2 } else { 1 };
            }
        }
        // File ranks are unique. Bucket matches by rank so exact-then-prefix
        // output is emitted in order without sorting every keystroke.
        {
            let QueryScratch {
                matched,
                entry_state,
                exact_bits,
                prefix_bits,
                ..
            } = &mut *scratch;
            for &i in matched.iter() {
                let rank = self.entries[i as usize].rank as usize;
                let word = rank >> 6;
                let mask = 1u64 << (rank & 63);
                if entry_state[i as usize] == 2 {
                    exact_bits[word] |= mask;
                } else {
                    prefix_bits[word] |= mask;
                }
            }
        }
        out.reserve(scratch.matched.len());
        let QueryScratch {
            exact_bits,
            prefix_bits,
            word_stamp,
            ..
        } = &mut *scratch;
        for (word_index, &bits) in exact_bits[..bit_words].iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let index = self.by_rank[word_index * 64 + bit];
                if index != u32::MAX {
                    let group = self.entries[index as usize].word_group as usize;
                    if word_stamp[group] != generation {
                        word_stamp[group] = generation;
                        out.push((index, true));
                    }
                }
                bits &= bits - 1;
            }
        }
        for (word_index, &bits) in prefix_bits[..bit_words].iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let index = self.by_rank[word_index * 64 + bit];
                if index != u32::MAX {
                    let group = self.entries[index as usize].word_group as usize;
                    if word_stamp[group] != generation {
                        word_stamp[group] = generation;
                        out.push((index, false));
                    }
                }
                bits &= bits - 1;
            }
        }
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
        initials: String::new(),
        entries: Vec::new(),
        by_word: Vec::new(),
        by_rank: Vec::new(),
        word_groups: 0,
        index: vec![PinyinNode::default()],
        legacy: false,
        scratch: Mutex::new(QueryScratch::default()),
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
            let mut initials = String::new();
            let mut reading = Vec::with_capacity(len);
            for index in 0..len {
                let id = rd_u16(raw, off + 4 + index * 2).unwrap_or(0) as usize;
                let (ch, syllable) = chars
                    .get(id)
                    .copied()
                    .flatten()
                    .ok_or(malformed(off, "unknown char id"))?;
                lex.words.push(ch);
                let syllable = &syllables[syllable as usize];
                lex.keys.push_str(syllable);
                reading.push(syllable.as_str());
                if let Some(initial) = syllable.chars().next() {
                    initials.push(initial);
                }
            }
            lex.push(key_start, word_start, rank, &initials, &reading);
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
        let chars = [
            ('你', 1),
            ('尼', 1),
            ('工', 0),
            ('作', 2),
            ('共', 0),
            ('做', 2),
        ];
        // Group order is frequency order: 你 before 尼, 工作 before 共做.
        let image = image(
            &syllables,
            &chars,
            &[&[&[0], &[1]], &[&[2, 3], &[4, 5], &[2]]],
        );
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
        let lex = PinyinLexicon::from_words(&[("de", "的"), ("gongzuo", "工作"), ("di", "的")]);
        assert_eq!(lex.pinyin_of("的"), Some("de"));
        assert_eq!(lex.pinyin_of("工作"), Some("gongzuo"));
        assert_eq!(lex.pinyin_of("工"), None);
        assert_eq!(sample().pinyin_of("共做"), Some("gongzuo"));
    }

    #[test]
    fn borrowed_matches_preserve_dedup_order_and_preferred_reading() {
        let lex = PinyinLexicon::from_words(&[
            ("de", "的"),
            ("di", "的"),
            ("gong", "工"),
            ("gong", "工"),
            ("zhong", "重"),
            ("chong", "重"),
            ("chong qing", "重庆"),
        ]);
        for input in ["de", "di", "d", "gong", "g", "zhong", "chong", "ch", "cq", "x"] {
            let owned = lex.lookup_with_initials(input, usize::MAX);
            let borrowed = lex.lookup_matches(input, usize::MAX);
            assert_eq!(borrowed.len(), owned.len(), "{input}");
            for (m, (candidate, initials)) in borrowed.iter().zip(&owned) {
                assert_eq!(m.word, candidate.word);
                assert_eq!(m.pinyin, candidate.pinyin);
                assert_eq!(m.rank, candidate.rank);
                assert_eq!(m.exact, candidate.exact);
                assert_eq!(m.initials, initials);
                assert_eq!(lex.entry_initials(lex.entries.iter().position(|entry| {
                    lex.word(entry) == m.word && lex.key(entry) == m.pinyin && entry.rank == m.rank
                }).unwrap() as u32), Some(m.initials));
                assert_eq!(
                    m.preferred_reading,
                    lex.pinyin_of(&candidate.word) == Some(input),
                    "{input} / {}",
                    candidate.word
                );
            }
        }
    }

    #[test]
    fn ranked_words_keeps_original_rank_and_all_readings() {
        let lex = PinyinLexicon::from_words(&[
            ("zhong guo", "中国"),
            ("chong qing", "重庆"),
            ("zhong", "重"),
            ("chong", "重"),
        ]);
        let mut ranked: Vec<_> = lex.ranked_words().collect();
        assert_eq!(ranked.len(), lex.len());
        ranked.sort_unstable_by_key(|&(_, rank)| rank);
        assert_eq!(ranked, [("中国", 0), ("重庆", 1), ("重", 2), ("重", 3)]);
        assert_eq!(lex.initials_for("cq", "重庆"), Some("cq"));
        assert_eq!(lex.pinyin_of("重"), Some("zhong"));
        assert_eq!(sample().ranked_words().count(), 5);
        assert_eq!(PinyinLexicon::from_words(&[]).ranked_words().count(), 0);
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
    fn initials_follow_syllables_and_the_selected_reading() {
        let parsed = sample();
        assert_eq!(parsed.initials_for("gongz", "工作"), Some("gz"));
        assert_eq!(parsed.initials_for("ni", "你"), Some("n"));
        let lex = PinyinLexicon::from_words(&[
            ("zhong guo", "中国"),
            ("zhong", "重"),
            ("chong", "重"),
            ("chong qing", "重庆"),
        ]);
        assert_eq!(lex.initials_for("zhongguo", "中国"), Some("zg"));
        assert_eq!(lex.initials_for("ch", "重"), Some("c"));
        assert_eq!(lex.initials_for("chongqing", "重庆"), Some("cq"));
        assert_eq!(lex.initials_for("zh", "重庆"), None);
    }

    #[test]
    fn indexed_initials_full_and_mixed_spellings_preserve_actual_readings() {
        let raw = image(
            &["shang", "hai", "zhong", "guo", "chong", "qing"],
            &[
                ('上', 0),
                ('海', 1),
                ('中', 2),
                ('国', 3),
                ('重', 2),
                ('重', 4),
                ('庆', 5),
            ],
            &[&[&[0, 1]], &[&[2, 3]], &[&[4]], &[&[5]], &[&[5, 6]]],
        );
        let lex = PinyinLexicon::from_bytes(&raw).unwrap();
        for (inputs, word, initials) in [
            (vec!["sh", "shanghai", "shangh", "shai"], "上海", "sh"),
            (vec!["zg", "zhongguo", "zhongg", "zguo"], "中国", "zg"),
            (vec!["cq", "chongqing", "chongq", "cqing"], "重庆", "cq"),
        ] {
            for input in inputs {
                assert!(lex.has_prefix(input), "{input}");
                let found = lex.lookup(input, 20);
                let candidate = found.iter().find(|c| c.word == word).unwrap();
                assert!(candidate.exact, "{input}");
                assert_eq!(lex.initials_for(input, word), Some(initials));
                assert_eq!(lex.initials_for(&candidate.pinyin, word), Some(initials));
                assert_eq!(found.iter().filter(|c| c.word == word).count(), 1);
            }
        }
        assert_eq!(lex.initials_for("c", "重"), Some("c"));
        assert_eq!(lex.initials_for("z", "重"), Some("z"));
        for input in ["", "ZG", "zgx", "zhg", "xg", "中国"] {
            assert!(lex.lookup(input, 20).is_empty(), "{input}");
            assert!(!lex.has_prefix(input), "{input}");
        }
        assert!(lex.lookup("zg", 0).is_empty());
        assert!(!lex.lookup("zhonggu", 1)[0].exact);
        // Two words sharing a full key can have different syllable boundaries.
        let split = PinyinLexicon::from_words(&[("xian", "先"), ("xi an", "西安")]);
        assert_eq!(words(&split.lookup("xa", 9)), ["西安"]);
        assert_eq!(split.initials_for("xa", "西安"), Some("xa"));
        assert_eq!(words(&split.lookup("xian", 9)), ["先", "西安"]);
        let readings = split.lookup_with_initials("xian", 9);
        assert_eq!(
            readings
                .iter()
                .map(|(_, initials)| initials.as_str())
                .collect::<Vec<_>>(),
            ["x", "xa"]
        );
    }

    #[test]
    fn long_words_do_not_materialize_mixed_spelling_combinations() {
        let lex = PinyinLexicon::from_words(&[(
            "zhong zhong zhong zhong zhong zhong zhong zhong zhong zhong zhong zhong",
            "中中中中中中中中中中中中",
        )]);
        assert_eq!(lex.index.len(), 13); // root plus one node per syllable
        assert!(lex.lookup("zzhongzzhongzzhongzzhongzzhongzzhong", 1)[0].exact);
    }

    #[test]
    fn rejects_other_files() {
        let mut raw = image(&["a"], &[], &[]);
        raw[0] = b'X';
        assert!(matches!(
            PinyinLexicon::from_bytes(&raw),
            Err(LexError::BadMagic(_))
        ));
    }
}
