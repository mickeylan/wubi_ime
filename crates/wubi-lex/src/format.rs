use std::fmt;
use std::fs;
use std::ops::Range;
use std::path::Path;

/// File magic.
pub const MAGIC: &[u8; 8] = b"imscwubi";
/// Format version stored at offset 0x08.
pub const FORMAT_VERSION: u32 = 0x0001_0001;
/// Fixed header size up to the canonical bucket table.
pub const HEADER_SIZE: usize = 0xa8;
/// Number of letter buckets ('a'..'y').
pub const BUCKET_COUNT: usize = 25;
/// Record header bytes before the NUL-terminated word.
pub const RECORD_HEADER: usize = 14;

/// Errors produced while reading or validating a lexicon or code table.
#[derive(Debug)]
pub enum LexError {
    Io(std::io::Error),
    TooShort(usize),
    BadMagic([u8; 8]),
    BadVersion(u32),
    BadLayout { table1: u32, table2: u32 },
    SizeMismatch { declared: u32, actual: usize },
    BadBuckets,
    Record { offset: usize, reason: &'static str },
    Line { line: usize, reason: String },
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LexError::Io(e) => write!(f, "I/O error: {e}"),
            LexError::TooShort(n) => write!(f, "file too short: {n} bytes"),
            LexError::BadMagic(m) => write!(f, "bad magic: {m:?}"),
            LexError::BadVersion(v) => write!(f, "unsupported format version: 0x{v:08x}"),
            LexError::BadLayout { table1, table2 } => {
                write!(
                    f,
                    "bad table layout: table1=0x{table1:x} table2=0x{table2:x}"
                )
            }
            LexError::SizeMismatch { declared, actual } => {
                write!(
                    f,
                    "declared size {declared} does not match file size {actual}"
                )
            }
            LexError::BadBuckets => write!(f, "bucket table is not monotonic or out of range"),
            LexError::Record { offset, reason } => {
                write!(f, "malformed record at offset 0x{offset:x}: {reason}")
            }
            LexError::Line { line, reason } => {
                write!(f, "code table line {line}: {reason}")
            }
        }
    }
}

impl std::error::Error for LexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LexError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for LexError {
    fn from(value: std::io::Error) -> Self {
        LexError::Io(value)
    }
}

/// One parsed lexicon record. The word text lives in the raw file buffer at
/// `word_off` (UTF-16LE, `word_len` code units, no terminator).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub word_off: u32,
    pub code: [u8; 4],
    pub code_len: u8,
    pub weight: u32,
    pub word_len: u16,
}

impl Entry {
    /// Lowercase ASCII code string.
    pub fn code_str(&self) -> String {
        self.code[..self.code_len as usize]
            .iter()
            .map(|&b| b as char)
            .collect()
    }
}

/// A parsed lexicon (from an `imscwubi` image or a YAML code table).
pub struct Lexicon {
    pub(crate) raw: Vec<u8>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) buckets: [Range<usize>; BUCKET_COUNT],
    /// Entry indices sorted by packed code, so a non-wildcard prefix query
    /// scans only the matching range instead of its whole first-letter bucket.
    pub(crate) code_order: Vec<u32>,
    pub(crate) checksum: u32,
    pub(crate) format_version: u32,
}

/// Pack `a..=y` as 1..=25 in 5-bit slots; missing trailing letters are zero,
/// so numeric order matches code order and every prefix is a contiguous range.
pub(crate) fn packed_code_key(entry: &Entry) -> u32 {
    let mut key = 0u32;
    for i in 0..4 {
        let value = if i < entry.code_len as usize {
            u32::from(entry.code[i].wrapping_sub(b'a')) + 1
        } else {
            0
        };
        key |= value << (15 - i * 5);
    }
    key
}

pub(crate) fn build_code_order(entries: &[Entry]) -> Vec<u32> {
    let len = entries.len();
    if len == 0 {
        return Vec::new();
    }
    // Two stable 10-bit LSD radix passes over the 20-bit packed code. This is
    // several times faster than comparison-sorting half a million entries.
    const RADIX: usize = 1 << 10;
    const MASK: u32 = (RADIX as u32) - 1;
    let mut offsets = [0u32; RADIX];
    for entry in entries {
        offsets[(packed_code_key(entry) & MASK) as usize] += 1;
    }
    let mut sum = 0u32;
    for slot in &mut offsets {
        let count = *slot;
        *slot = sum;
        sum += count;
    }
    let mut temp = vec![0u32; len];
    for (index, entry) in entries.iter().enumerate() {
        let bucket = (packed_code_key(entry) & MASK) as usize;
        temp[offsets[bucket] as usize] = index as u32;
        offsets[bucket] += 1;
    }
    let mut offsets = [0u32; RADIX];
    for &index in &temp {
        offsets[(packed_code_key(&entries[index as usize]) >> 10) as usize] += 1;
    }
    let mut sum = 0u32;
    for slot in &mut offsets {
        let count = *slot;
        *slot = sum;
        sum += count;
    }
    let mut order = vec![0u32; len];
    for &index in &temp {
        let bucket = (packed_code_key(&entries[index as usize]) >> 10) as usize;
        order[offsets[bucket] as usize] = index;
        offsets[bucket] += 1;
    }
    order
}

fn rd_u16(raw: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([raw[off], raw[off + 1]])
}

fn rd_u32(raw: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
}

impl Lexicon {
    /// Read and validate a Microsoft `imscwubi` lexicon file from disk.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LexError> {
        let raw = fs::read(path.as_ref())?;
        Self::from_bytes(raw)
    }

    /// Parse and validate an in-memory `imscwubi` image.
    pub fn from_bytes(raw: Vec<u8>) -> Result<Self, LexError> {
        let len = raw.len();
        if len < HEADER_SIZE {
            return Err(LexError::TooShort(len));
        }
        let magic: [u8; 8] = raw[0..8].try_into().expect("8 bytes");
        if &magic != MAGIC {
            return Err(LexError::BadMagic(magic));
        }
        let format_version = rd_u32(&raw, 0x08);
        if format_version != FORMAT_VERSION {
            return Err(LexError::BadVersion(format_version));
        }
        let table1 = rd_u32(&raw, 0x0c) as usize;
        let table2 = rd_u32(&raw, 0x10) as usize;
        let declared = rd_u32(&raw, 0x14);
        let checksum = rd_u32(&raw, 0x18);
        if declared as usize != len {
            return Err(LexError::SizeMismatch {
                declared,
                actual: len,
            });
        }
        if table1 < 0x1c || table2 <= table1 || table2 > len || table2 - table1 < 26 * 4 {
            return Err(LexError::BadLayout {
                table1: table1 as u32,
                table2: table2 as u32,
            });
        }
        let mut starts = [0u32; 26];
        for (i, slot) in starts.iter_mut().enumerate() {
            *slot = rd_u32(&raw, table1 + i * 4);
        }
        let record_area_len = (len - table2) as u32;
        let mut prev = 0u32;
        for &s in &starts {
            if s < prev || s > record_area_len {
                return Err(LexError::BadBuckets);
            }
            prev = s;
        }
        if starts[0] != 0 {
            return Err(LexError::BadBuckets);
        }

        let mut entries: Vec<Entry> = Vec::with_capacity(1024);
        let mut buckets: [Range<usize>; BUCKET_COUNT] = std::array::from_fn(|_| 0..0);
        for bucket in 0..BUCKET_COUNT {
            let first = entries.len();
            let begin = table2 + starts[bucket] as usize;
            let end = table2 + starts[bucket + 1] as usize;
            if begin > end || end > len {
                return Err(LexError::BadBuckets);
            }
            let mut off = begin;
            while off < end {
                if off + RECORD_HEADER > end {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "truncated record header",
                    });
                }
                let size = rd_u16(&raw, off) as usize;
                if size < RECORD_HEADER {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "record size smaller than header",
                    });
                }
                if off + size > end {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "record crosses bucket end",
                    });
                }
                let weight = u32::from(rd_u16(&raw, off + 2));
                let code_len = rd_u16(&raw, off + 4);
                if !(1..=4).contains(&code_len) {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "code length not in 1..=4",
                    });
                }
                let code_len = code_len as u8;
                let mut code = [0u8; 4];
                for (i, slot) in code.iter_mut().enumerate().take(code_len as usize) {
                    let unit = rd_u16(&raw, off + 6 + i * 2);
                    if !(u16::from(b'a')..=u16::from(b'y')).contains(&unit) {
                        return Err(LexError::Record {
                            offset: off,
                            reason: "code character outside 'a'..='y'",
                        });
                    }
                    *slot = unit as u8;
                }
                if code[0] != b'a' + bucket as u8 {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "record does not belong to its bucket",
                    });
                }
                let word_start = off + RECORD_HEADER;
                let mut units = 0usize;
                loop {
                    let pos = word_start + units * 2;
                    if pos + 2 > off + size {
                        return Err(LexError::Record {
                            offset: off,
                            reason: "unterminated word",
                        });
                    }
                    if rd_u16(&raw, pos) == 0 {
                        break;
                    }
                    units += 1;
                }
                let expected = RECORD_HEADER + (units + 1) * 2;
                if expected != size {
                    return Err(LexError::Record {
                        offset: off,
                        reason: "record size does not match word length",
                    });
                }
                entries.push(Entry {
                    word_off: word_start as u32,
                    code,
                    code_len,
                    weight,
                    word_len: units as u16,
                });
                off += size;
            }
            if off != end {
                return Err(LexError::Record {
                    offset: off,
                    reason: "bucket does not end on a record boundary",
                });
            }
            buckets[bucket] = first..entries.len();
        }

        let code_order = build_code_order(&entries);
        Ok(Lexicon {
            raw,
            entries,
            buckets,
            code_order,
            checksum,
            format_version,
        })
    }

    /// Raw file size in bytes (for a YAML table: the UTF-16 word buffer size).
    pub fn raw_len(&self) -> usize {
        self.raw.len()
    }

    /// Opaque checksum field from the header (0 for YAML-built tables).
    pub fn checksum(&self) -> u32 {
        self.checksum
    }

    /// Format version from the header (`0x0001_0001` for `imscwubi`, 0 for
    /// YAML-built tables).
    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    /// Total record count.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// All records.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Records belonging to a bucket index `0..25` (letter `'a' + bucket`).
    pub fn bucket(&self, bucket: usize) -> &[Entry] {
        match self.buckets.get(bucket) {
            Some(range) => &self.entries[range.clone()],
            None => &[],
        }
    }

    /// Decode the word of a record as UTF-8.
    pub fn word(&self, entry: &Entry) -> String {
        let start = entry.word_off as usize;
        let end = start + entry.word_len as usize * 2;
        let bytes = &self.raw[start..end];
        let mut word = String::with_capacity(entry.word_len as usize * 3);
        for decoded in char::decode_utf16(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]])),
        ) {
            word.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        word
    }

    /// Decode the code of a record as lowercase ASCII.
    pub fn code(&self, entry: &Entry) -> String {
        entry.code_str()
    }

    /// Number of records per bucket `0..25` (`'a'..'y'`).
    pub fn bucket_sizes(&self) -> [usize; BUCKET_COUNT] {
        std::array::from_fn(|b| self.buckets[b].len())
    }
}

/// Build an `imscwubi` image from `(code, weight, word)` triples. Used by
/// tests and tooling; records are grouped by first letter and kept in the
/// order given within each bucket.
pub fn build_lexicon(records: &[(&str, u32, &str)]) -> Vec<u8> {
    let table1 = 0x40usize;
    let table2 = HEADER_SIZE;
    let mut bucket_bytes: Vec<Vec<u8>> = vec![Vec::new(); BUCKET_COUNT];
    for &(code, weight, word) in records {
        let bytes = code.as_bytes();
        assert!(!bytes.is_empty() && bytes.len() <= 4, "bad code");
        assert!(
            bytes.iter().all(|b| (b'a'..=b'y').contains(b)),
            "code chars must be a..y"
        );
        let bucket = (bytes[0] - b'a') as usize;
        assert!(bucket < BUCKET_COUNT);
        let units: Vec<u16> = word.encode_utf16().collect();
        let size = (RECORD_HEADER + (units.len() + 1) * 2) as u16;
        let mut rec = Vec::with_capacity(size as usize);
        assert!(weight <= u32::from(u16::MAX), "weight must fit in u16");
        rec.extend_from_slice(&size.to_le_bytes());
        rec.extend_from_slice(&(weight as u16).to_le_bytes());
        rec.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        let mut code_units = [0u16; 4];
        for (i, &b) in bytes.iter().enumerate() {
            code_units[i] = u16::from(b);
        }
        for unit in code_units {
            rec.extend_from_slice(&unit.to_le_bytes());
        }
        for unit in &units {
            rec.extend_from_slice(&unit.to_le_bytes());
        }
        rec.extend_from_slice(&0u16.to_le_bytes());
        bucket_bytes[bucket].extend_from_slice(&rec);
    }
    let mut starts = [0u32; 26];
    let mut offset = 0usize;
    for (b, slot) in starts.iter_mut().enumerate().take(BUCKET_COUNT) {
        *slot = offset as u32;
        offset += bucket_bytes[b].len();
    }
    starts[BUCKET_COUNT] = offset as u32;
    let total = table2 + offset;
    let mut out = vec![0u8; total];
    out[0..8].copy_from_slice(MAGIC);
    out[0x08..0x0c].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    out[0x0c..0x10].copy_from_slice(&(table1 as u32).to_le_bytes());
    out[0x10..0x14].copy_from_slice(&(table2 as u32).to_le_bytes());
    out[0x14..0x18].copy_from_slice(&(total as u32).to_le_bytes());
    for (i, &s) in starts.iter().enumerate() {
        let pos = table1 + i * 4;
        out[pos..pos + 4].copy_from_slice(&s.to_le_bytes());
    }
    let mut pos = table2;
    for bucket in bucket_bytes {
        out[pos..pos + bucket.len()].copy_from_slice(&bucket);
        pos += bucket.len();
    }
    out
}
