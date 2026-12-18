//! Reader and lookup engine for the Microsoft Wubi `imscwubi` lexicon files.
//!
//! Layout (little-endian), verified against `ChsWubi.lex` and `ChsWubiNew.lex`:
//!
//! ```text
//! 0x00  8    magic "imscwubi"
//! 0x08  u32  format version (0x0001_0001)
//! 0x0c  u32  bucket table offset (usually 0x40)
//! 0x10  u32  record area base (usually 0xa8)
//! 0x14  u32  declared file length (must equal actual length)
//! 0x18  u32  checksum (algorithm not identified, kept opaque)
//! bucket table: 26 x u32; entries[0..25] are record-area-relative offsets for
//! letters 'a'..'y', entries[25] is the end-of-records sentinel.
//! record:
//!   u16 size        total record size = 14 + (word_units + 1) * 2
//!   u16 weight      per-word weight value (opaque ordering key)
//!   u16 code_len    1..=4
//!   u16 code[4]     UTF-16 code units, letters 'a'..'y'
//!   u16 word[]      NUL-terminated UTF-16LE word
//! ```
//!
//! Records inside a bucket are *not* sorted by code in the shipped files, so
//! `Lexicon` keeps a packed-code order index: non-wildcard lookups scan only
//! the contiguous range matching the query prefix, while wildcard lookups
//! fall back to scanning the first-letter bucket.

mod association;
pub mod english;
mod format;
pub mod hash;
pub mod learning;
mod lookup;
pub mod mldict;
pub mod mldict_import;
pub mod mldict_layered;
pub mod mldict_store;
mod pinyin;
mod reverse;
pub mod user_table;
pub mod user_table_store;
mod yaml;

pub use association::AssociationIndex;
pub use format::{
    build_lexicon, Entry, LexError, Lexicon, BUCKET_COUNT, FORMAT_VERSION, HEADER_SIZE, MAGIC,
};
pub use learning::{
    AppCategory, LearningEntry, LearningError, LearningStats, LearningStore, RecordOutcome,
    RecordRequest, SortOrder, SourceType, MAX_WORDS,
};
pub use lookup::{normalize_code, Candidate, CodeError, CompactCandidate, NormalizedCode};
pub use pinyin::{PinyinCandidate, PinyinLexicon, PinyinMatch};
pub use reverse::ReverseIndex;
