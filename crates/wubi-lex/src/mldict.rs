//! Minimal, versioned bilingual dictionary container (`.mldict` v1).
//!
//! This module is intentionally independent from the Wubi code-table reader.
//! It turns a UTF-8 TSV word list into a validated binary container and back.
//! One TSV row is one sense; consecutive (or later) rows with the same
//! `zh` headword are grouped while preserving their order.
//!
//! TSV columns (exact header required):
//!
//! ```text
//! zh	en	pos	pinyin	wubi	frequency	ipa	example
//! ```
//!
//! `pos`, `pinyin`, `wubi`, `frequency`, `ipa` and `example` may be empty.
//! The binary format records metadata, entry/sense counts, optional-field
//! coverage and FNV-1a 64 hashes of both the metadata and the body. Unknown
//! major/minor versions, truncated or corrupt files, invalid UTF-8 and
//! over-limit values are rejected before large allocations.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// File magic (`MLDICT` followed by two NUL bytes).
pub const MAGIC: [u8; 8] = *b"MLDICT\0\0";
/// Supported major format version.
pub const FORMAT_MAJOR: u32 = 1;
/// Supported minor format version.
pub const FORMAT_MINOR: u32 = 0;
/// Fixed header size in bytes.
pub const HEADER_SIZE: usize = 160;
/// Maximum accepted `.mldict` file size.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum accepted TSV input size.
pub const MAX_TSV_BYTES: usize = 64 * 1024 * 1024;
/// Maximum metadata section size.
pub const MAX_METADATA_BYTES: usize = 64 * 1024;
/// Maximum encoded body size.
pub const MAX_BODY_BYTES: usize = 256 * 1024 * 1024;
/// Maximum number of headwords.
pub const MAX_ENTRIES: usize = 1_000_000;
/// Maximum number of senses across all headwords.
pub const MAX_SENSES: usize = 2_000_000;
/// Maximum UTF-8 bytes in `zh`.
pub const MAX_ZH_BYTES: usize = 256;
/// Maximum UTF-8 bytes in `en`.
pub const MAX_EN_BYTES: usize = 1024;
/// Maximum UTF-8 bytes in `pos`.
pub const MAX_POS_BYTES: usize = 64;
/// Maximum UTF-8 bytes in `pinyin`.
pub const MAX_PINYIN_BYTES: usize = 256;
/// Maximum UTF-8 bytes in `wubi` (1..=4 ASCII letters a-y when non-empty).
pub const MAX_WUBI_BYTES: usize = 4;
/// Maximum UTF-8 bytes in `ipa`.
pub const MAX_IPA_BYTES: usize = 512;
/// Maximum UTF-8 bytes in `example`.
pub const MAX_EXAMPLE_BYTES: usize = 4096;
/// Maximum UTF-8 bytes in a metadata value.
pub const MAX_METADATA_VALUE_BYTES: usize = 2048;

const FORMAT_VERSION_TEXT: &str = "1";
const FREQUENCY_NONE: u32 = u32::MAX;

const OFF_MAJOR: usize = 8;
const OFF_MINOR: usize = 12;
const OFF_HEADER_SIZE: usize = 16;
const OFF_FLAGS: usize = 20;
const OFF_FILE_LEN: usize = 24;
const OFF_ENTRY_COUNT: usize = 32;
const OFF_SENSE_COUNT: usize = 40;
const OFF_METADATA_LEN: usize = 48;
const OFF_BODY_LEN: usize = 56;
const OFF_BODY_OFFSET: usize = 64;
const OFF_METADATA_HASH: usize = 72;
const OFF_BODY_HASH: usize = 80;
const OFF_WITH_WUBI: usize = 88;
const OFF_WITH_PINYIN: usize = 96;
const OFF_WITH_FREQUENCY: usize = 104;
const OFF_WITH_POS: usize = 112;
const OFF_WITH_IPA: usize = 120;
const OFF_WITH_EXAMPLE: usize = 128;
const RESERVED_START: usize = 136;

/// Required and optional provenance metadata stored inside the container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub source: String,
    pub source_url: Option<String>,
    pub license: String,
    pub license_version: String,
    pub generated: Option<String>,
    pub language: String,
}

impl Metadata {
    /// Build metadata with the defaults `language = zh-Hans` and no URL/time.
    pub fn new(
        source: impl Into<String>,
        license: impl Into<String>,
        license_version: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            source_url: None,
            license: license.into(),
            license_version: license_version.into(),
            generated: None,
            language: "zh-Hans".to_string(),
        }
    }

    fn validate(&self) -> Result<(), MldictError> {
        required_text(&self.source, "source", MAX_METADATA_VALUE_BYTES)?;
        required_text(&self.license, "license", MAX_METADATA_VALUE_BYTES)?;
        required_text(
            &self.license_version,
            "license_version",
            MAX_METADATA_VALUE_BYTES,
        )?;
        required_text(&self.language, "language", MAX_METADATA_VALUE_BYTES)?;
        if let Some(url) = &self.source_url {
            optional_text(url, "source_url", MAX_METADATA_VALUE_BYTES)?;
        }
        if let Some(generated) = &self.generated {
            optional_text(generated, "generated", MAX_METADATA_VALUE_BYTES)?;
        }
        Ok(())
    }

    fn to_text(&self) -> Result<String, MldictError> {
        self.validate()?;
        let mut out = String::new();
        out.push_str("format=mldict\n");
        out.push_str(&format!("format_version={FORMAT_VERSION_TEXT}\n"));
        out.push_str(&format!("language={}\n", self.language));
        out.push_str(&format!("source={}\n", self.source));
        if let Some(url) = &self.source_url {
            out.push_str(&format!("source_url={url}\n"));
        }
        out.push_str(&format!("license={}\n", self.license));
        out.push_str(&format!("license_version={}\n", self.license_version));
        if let Some(generated) = &self.generated {
            out.push_str(&format!("generated={generated}\n"));
        }
        Ok(out)
    }
}

/// Optional-field coverage counts (one count per headword that has the field
/// in at least one sense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub with_wubi: u64,
    pub with_pinyin: u64,
    pub with_frequency: u64,
    pub with_pos: u64,
    pub with_ipa: u64,
    pub with_examples: u64,
}

impl Coverage {
    fn compute(entries: &[Entry]) -> Self {
        let mut coverage = Coverage::default();
        for entry in entries {
            if entry.senses.iter().any(|s| !s.wubi.is_empty()) {
                coverage.with_wubi += 1;
            }
            if entry.senses.iter().any(|s| !s.pinyin.is_empty()) {
                coverage.with_pinyin += 1;
            }
            if entry.senses.iter().any(|s| s.frequency.is_some()) {
                coverage.with_frequency += 1;
            }
            if entry.senses.iter().any(|s| !s.pos.is_empty()) {
                coverage.with_pos += 1;
            }
            if entry.senses.iter().any(|s| !s.ipa.is_empty()) {
                coverage.with_ipa += 1;
            }
            if entry.senses.iter().any(|s| !s.example.is_empty()) {
                coverage.with_examples += 1;
            }
        }
        coverage
    }
}

/// One meaning of a headword.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sense {
    pub en: String,
    pub pos: String,
    pub pinyin: String,
    pub wubi: String,
    pub frequency: Option<u32>,
    pub ipa: String,
    pub example: String,
}

impl Sense {
    fn validate(&self) -> Result<(), MldictError> {
        required_text(&self.en, "en", MAX_EN_BYTES)?;
        optional_text(&self.pos, "pos", MAX_POS_BYTES)?;
        optional_text(&self.pinyin, "pinyin", MAX_PINYIN_BYTES)?;
        optional_text(&self.wubi, "wubi", MAX_WUBI_BYTES)?;
        if !self.wubi.is_empty() && !valid_wubi(&self.wubi) {
            return Err(MldictError::InvalidWubi);
        }
        optional_text(&self.ipa, "ipa", MAX_IPA_BYTES)?;
        optional_text(&self.example, "example", MAX_EXAMPLE_BYTES)?;
        Ok(())
    }
}

/// A Chinese headword with one or more ordered senses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub zh: String,
    pub senses: Vec<Sense>,
}

impl Entry {
    fn validate(&self) -> Result<(), MldictError> {
        required_text(&self.zh, "zh", MAX_ZH_BYTES)?;
        if self.senses.is_empty() {
            return Err(MldictError::EmptySense);
        }
        for sense in &self.senses {
            sense.validate()?;
        }
        Ok(())
    }
}

/// A parsed or freshly built bilingual dictionary.
#[derive(Clone, Debug)]
pub struct Dictionary {
    metadata: Metadata,
    entries: Vec<Entry>,
    metadata_hash: u64,
    body_hash: u64,
}

impl Dictionary {
    /// Parse a UTF-8 TSV word list. The first non-blank line must be the exact
    /// header; blank lines are ignored.
    pub fn from_tsv_bytes(bytes: &[u8], metadata: Metadata) -> Result<Self, MldictError> {
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: "TSV input",
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = std::str::from_utf8(bytes).map_err(|_| MldictError::InvalidText {
            field: "TSV input (not UTF-8)",
        })?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let entries = parse_tsv(text)?;
        let dictionary = Self {
            metadata,
            entries,
            metadata_hash: 0,
            body_hash: 0,
        };
        dictionary.validate()?;
        Ok(dictionary)
    }

    /// Read and parse a UTF-8 TSV word list, checking its size before reading.
    pub fn from_tsv_file(
        path: impl AsRef<Path>,
        metadata: Metadata,
    ) -> Result<Self, MldictError> {
        let bytes = read_file_limited(path.as_ref(), MAX_TSV_BYTES as u64, "TSV input")?;
        Self::from_tsv_bytes(&bytes, metadata)
    }

    /// Parse and fully validate an in-memory `.mldict` image.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MldictError> {
        if raw.len() < HEADER_SIZE {
            return Err(MldictError::Truncated { what: "header" });
        }
        let magic: [u8; 8] = raw[0..8].try_into().expect("8-byte header prefix");
        if magic != MAGIC {
            return Err(MldictError::BadMagic(magic));
        }
        let major = read_u32_at(raw, OFF_MAJOR)?;
        let minor = read_u32_at(raw, OFF_MINOR)?;
        if major != FORMAT_MAJOR || minor != FORMAT_MINOR {
            return Err(MldictError::UnsupportedVersion { major, minor });
        }
        if read_u32_at(raw, OFF_HEADER_SIZE)? as usize != HEADER_SIZE {
            return Err(MldictError::BadHeader("header size"));
        }
        if read_u32_at(raw, OFF_FLAGS)? != 0 {
            return Err(MldictError::BadHeader("flags"));
        }
        if raw[RESERVED_START..HEADER_SIZE].iter().any(|&b| b != 0) {
            return Err(MldictError::BadHeader("reserved bytes"));
        }

        let file_len = read_u64_at(raw, OFF_FILE_LEN)?;
        let entry_count = read_u64_at(raw, OFF_ENTRY_COUNT)?;
        let sense_count = read_u64_at(raw, OFF_SENSE_COUNT)?;
        let metadata_len = read_u64_at(raw, OFF_METADATA_LEN)?;
        let body_len = read_u64_at(raw, OFF_BODY_LEN)?;
        let body_offset = read_u64_at(raw, OFF_BODY_OFFSET)?;
        let declared_metadata_hash = read_u64_at(raw, OFF_METADATA_HASH)?;
        let declared_body_hash = read_u64_at(raw, OFF_BODY_HASH)?;
        let declared_coverage = Coverage {
            with_wubi: read_u64_at(raw, OFF_WITH_WUBI)?,
            with_pinyin: read_u64_at(raw, OFF_WITH_PINYIN)?,
            with_frequency: read_u64_at(raw, OFF_WITH_FREQUENCY)?,
            with_pos: read_u64_at(raw, OFF_WITH_POS)?,
            with_ipa: read_u64_at(raw, OFF_WITH_IPA)?,
            with_examples: read_u64_at(raw, OFF_WITH_EXAMPLE)?,
        };

        if entry_count > MAX_ENTRIES as u64 {
            return Err(MldictError::TooLarge {
                what: "entry count",
                size: entry_count,
                limit: MAX_ENTRIES as u64,
            });
        }
        if sense_count > MAX_SENSES as u64 {
            return Err(MldictError::TooLarge {
                what: "sense count",
                size: sense_count,
                limit: MAX_SENSES as u64,
            });
        }
        if metadata_len > MAX_METADATA_BYTES as u64 {
            return Err(MldictError::TooLarge {
                what: "metadata",
                size: metadata_len,
                limit: MAX_METADATA_BYTES as u64,
            });
        }
        if body_len > MAX_BODY_BYTES as u64 {
            return Err(MldictError::TooLarge {
                what: "body",
                size: body_len,
                limit: MAX_BODY_BYTES as u64,
            });
        }
        if raw.len() as u64 > MAX_FILE_BYTES {
            return Err(MldictError::TooLarge {
                what: "file",
                size: raw.len() as u64,
                limit: MAX_FILE_BYTES,
            });
        }
        if file_len > raw.len() as u64 {
            return Err(MldictError::Truncated { what: "file" });
        }
        if file_len != raw.len() as u64 {
            return Err(MldictError::SizeMismatch {
                declared: file_len,
                actual: raw.len() as u64,
            });
        }
        let expected_body_offset = HEADER_SIZE as u64 + metadata_len;
        if body_offset != expected_body_offset {
            return Err(MldictError::BadHeader("body offset"));
        }
        if file_len != body_offset + body_len {
            return Err(MldictError::BadHeader("section lengths"));
        }

        let meta_start = HEADER_SIZE;
        let meta_end = meta_start + metadata_len as usize;
        let body_start = body_offset as usize;
        let body_end = body_start + body_len as usize;
        let metadata_bytes = &raw[meta_start..meta_end];
        let body = &raw[body_start..body_end];

        if fnv1a64(metadata_bytes) != declared_metadata_hash {
            return Err(MldictError::HashMismatch { what: "metadata" });
        }
        if fnv1a64(body) != declared_body_hash {
            return Err(MldictError::HashMismatch { what: "body" });
        }
        let metadata_text =
            std::str::from_utf8(metadata_bytes).map_err(|_| MldictError::InvalidText {
                field: "metadata (not UTF-8)",
            })?;
        let metadata = parse_metadata(metadata_text)?;
        let entries = decode_body(body, entry_count as usize)?;
        let actual_senses: usize = entries.iter().map(|e| e.senses.len()).sum();
        if actual_senses as u64 != sense_count {
            return Err(MldictError::CountMismatch {
                what: "sense count",
                declared: sense_count,
                actual: actual_senses as u64,
            });
        }
        let actual_coverage = Coverage::compute(&entries);
        if actual_coverage != declared_coverage {
            return Err(MldictError::CoverageMismatch);
        }

        Ok(Self {
            metadata,
            entries,
            metadata_hash: declared_metadata_hash,
            body_hash: declared_body_hash,
        })
    }

    /// Read a `.mldict` file, checking its on-disk size before allocating.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MldictError> {
        let raw = read_file_limited(path.as_ref(), MAX_FILE_BYTES, ".mldict file")?;
        Self::from_bytes(&raw)
    }

    /// Serialize to the v1 binary container.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MldictError> {
        self.validate()?;
        let metadata = self.metadata.to_text()?.into_bytes();
        if metadata.len() > MAX_METADATA_BYTES {
            return Err(MldictError::TooLarge {
                what: "metadata",
                size: metadata.len() as u64,
                limit: MAX_METADATA_BYTES as u64,
            });
        }
        let body = encode_body(&self.entries)?;
        if body.len() > MAX_BODY_BYTES {
            return Err(MldictError::TooLarge {
                what: "body",
                size: body.len() as u64,
                limit: MAX_BODY_BYTES as u64,
            });
        }
        let body_offset = HEADER_SIZE as u64 + metadata.len() as u64;
        let file_len = body_offset + body.len() as u64;
        if file_len > MAX_FILE_BYTES {
            return Err(MldictError::TooLarge {
                what: "file",
                size: file_len,
                limit: MAX_FILE_BYTES,
            });
        }
        let coverage = Coverage::compute(&self.entries);
        let sense_count: u64 = self.entries.iter().map(|e| e.senses.len() as u64).sum();

        let mut out = vec![0u8; file_len as usize];
        out[0..8].copy_from_slice(&MAGIC);
        put_u32(&mut out, OFF_MAJOR, FORMAT_MAJOR);
        put_u32(&mut out, OFF_MINOR, FORMAT_MINOR);
        put_u32(&mut out, OFF_HEADER_SIZE, HEADER_SIZE as u32);
        put_u32(&mut out, OFF_FLAGS, 0);
        put_u64(&mut out, OFF_FILE_LEN, file_len);
        put_u64(&mut out, OFF_ENTRY_COUNT, self.entries.len() as u64);
        put_u64(&mut out, OFF_SENSE_COUNT, sense_count);
        put_u64(&mut out, OFF_METADATA_LEN, metadata.len() as u64);
        put_u64(&mut out, OFF_BODY_LEN, body.len() as u64);
        put_u64(&mut out, OFF_BODY_OFFSET, body_offset);
        put_u64(&mut out, OFF_METADATA_HASH, fnv1a64(&metadata));
        put_u64(&mut out, OFF_BODY_HASH, fnv1a64(&body));
        put_u64(&mut out, OFF_WITH_WUBI, coverage.with_wubi);
        put_u64(&mut out, OFF_WITH_PINYIN, coverage.with_pinyin);
        put_u64(&mut out, OFF_WITH_FREQUENCY, coverage.with_frequency);
        put_u64(&mut out, OFF_WITH_POS, coverage.with_pos);
        put_u64(&mut out, OFF_WITH_IPA, coverage.with_ipa);
        put_u64(&mut out, OFF_WITH_EXAMPLE, coverage.with_examples);
        out[HEADER_SIZE..HEADER_SIZE + metadata.len()].copy_from_slice(&metadata);
        out[body_offset as usize..].copy_from_slice(&body);
        Ok(out)
    }

    /// Export the dictionary as TSV (header plus one row per sense).
    pub fn to_tsv(&self) -> String {
        let mut out = String::from(TSV_HEADER);
        out.push('\n');
        for entry in &self.entries {
            for sense in &entry.senses {
                out.push_str(&entry.zh);
                out.push('\t');
                out.push_str(&sense.en);
                out.push('\t');
                out.push_str(&sense.pos);
                out.push('\t');
                out.push_str(&sense.pinyin);
                out.push('\t');
                out.push_str(&sense.wubi);
                out.push('\t');
                if let Some(frequency) = sense.frequency {
                    out.push_str(&frequency.to_string());
                }
                out.push('\t');
                out.push_str(&sense.ipa);
                out.push('\t');
                out.push_str(&sense.example);
                out.push('\n');
            }
        }
        out
    }

    /// Write a new `.mldict` file. Never overwrites an existing path.
    pub fn write_new(&self, path: impl AsRef<Path>) -> Result<(), MldictError> {
        write_new_bytes(path.as_ref(), &self.to_bytes()?)
    }

    /// Write a new TSV file. Never overwrites an existing path.
    pub fn write_tsv_new(&self, path: impl AsRef<Path>) -> Result<(), MldictError> {
        write_new_bytes(path.as_ref(), self.to_tsv().as_bytes())
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn sense_count(&self) -> usize {
        self.entries.iter().map(|e| e.senses.len()).sum()
    }

    pub fn coverage(&self) -> Coverage {
        Coverage::compute(&self.entries)
    }

    /// Exact match on the Chinese headword (no prefix/substring matching).
    pub fn query_exact(&self, zh: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.zh == zh)
    }

    /// Stored body hash; zero for a dictionary built from TSV but not parsed.
    pub fn body_hash(&self) -> u64 {
        self.body_hash
    }

    /// Stored metadata hash; zero for a dictionary built from TSV but not parsed.
    pub fn metadata_hash(&self) -> u64 {
        self.metadata_hash
    }

    fn validate(&self) -> Result<(), MldictError> {
        if self.entries.is_empty() {
            return Err(MldictError::EmptyDictionary);
        }
        if self.entries.len() > MAX_ENTRIES {
            return Err(MldictError::TooLarge {
                what: "entry count",
                size: self.entries.len() as u64,
                limit: MAX_ENTRIES as u64,
            });
        }
        let mut senses = 0usize;
        let mut seen: HashMap<&str, ()> = HashMap::new();
        for entry in &self.entries {
            entry.validate()?;
            if seen.insert(entry.zh.as_str(), ()).is_some() {
                return Err(MldictError::DuplicateHeadword {
                    zh: entry.zh.clone(),
                });
            }
            senses += entry.senses.len();
            if senses > MAX_SENSES {
                return Err(MldictError::TooLarge {
                    what: "sense count",
                    size: senses as u64,
                    limit: MAX_SENSES as u64,
                });
            }
        }
        self.metadata.validate()
    }
}

mod tsv {
    pub const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample";
    pub const COLUMNS: usize = 8;
}

const TSV_HEADER: &str = tsv::HEADER;

fn parse_tsv(text: &str) -> Result<Vec<Entry>, MldictError> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut header_seen = false;
    let mut sense_total = 0usize;

    for (line_index, raw_line) in text.split('\n').enumerate() {
        let line_no = line_index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if !header_seen {
            if line != TSV_HEADER {
                return Err(MldictError::Tsv {
                    line: line_no,
                    reason: format!("expected header `{TSV_HEADER}`"),
                });
            }
            header_seen = true;
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != tsv::COLUMNS {
            return Err(MldictError::Tsv {
                line: line_no,
                reason: format!("expected {} columns, found {}", tsv::COLUMNS, fields.len()),
            });
        }
        let zh = fields[0];
        let frequency = if fields[5].is_empty() {
            None
        } else {
            let value = fields[5].parse::<u32>().map_err(|_| MldictError::Tsv {
                line: line_no,
                reason: "frequency must be an unsigned 32-bit integer".to_string(),
            })?;
            if value == FREQUENCY_NONE {
                return Err(MldictError::Tsv {
                    line: line_no,
                    reason: format!("frequency must be at most {}", FREQUENCY_NONE - 1),
                });
            }
            Some(value)
        };
        let sense = Sense {
            en: fields[1].to_string(),
            pos: fields[2].to_string(),
            pinyin: fields[3].to_string(),
            wubi: fields[4].to_string(),
            frequency,
            ipa: fields[6].to_string(),
            example: fields[7].to_string(),
        };
        required_text(zh, "zh", MAX_ZH_BYTES).map_err(|error| MldictError::Tsv {
            line: line_no,
            reason: error.to_string(),
        })?;
        sense.validate().map_err(|error| MldictError::Tsv {
            line: line_no,
            reason: error.to_string(),
        })?;

        let entry_position = if let Some(&position) = index.get(zh) {
            position
        } else {
            if entries.len() >= MAX_ENTRIES {
                return Err(MldictError::TooLarge {
                    what: "entry count",
                    size: entries.len() as u64 + 1,
                    limit: MAX_ENTRIES as u64,
                });
            }
            let position = entries.len();
            entries.push(Entry {
                zh: zh.to_string(),
                senses: Vec::new(),
            });
            index.insert(zh.to_string(), position);
            position
        };
        entries[entry_position].senses.push(sense);
        sense_total += 1;
        if sense_total > MAX_SENSES {
            return Err(MldictError::TooLarge {
                what: "sense count",
                size: sense_total as u64,
                limit: MAX_SENSES as u64,
            });
        }
    }

    if !header_seen {
        return Err(MldictError::Tsv {
            line: 1,
            reason: format!("missing header `{TSV_HEADER}`"),
        });
    }
    if entries.is_empty() {
        return Err(MldictError::EmptyDictionary);
    }
    Ok(entries)
}

fn encode_body(entries: &[Entry]) -> Result<Vec<u8>, MldictError> {
    let mut body = Vec::new();
    for entry in entries {
        push_string(&mut body, &entry.zh, "zh", MAX_ZH_BYTES, true)?;
        let count = u32::try_from(entry.senses.len()).map_err(|_| MldictError::TooLarge {
            what: "sense count per headword",
            size: entry.senses.len() as u64,
            limit: u32::MAX as u64,
        })?;
        push_u32(&mut body, count);
        for sense in &entry.senses {
            push_string(&mut body, &sense.en, "en", MAX_EN_BYTES, true)?;
            push_string(&mut body, &sense.pos, "pos", MAX_POS_BYTES, false)?;
            push_string(&mut body, &sense.pinyin, "pinyin", MAX_PINYIN_BYTES, false)?;
            push_string(&mut body, &sense.wubi, "wubi", MAX_WUBI_BYTES, false)?;
            push_u32(&mut body, sense.frequency.unwrap_or(FREQUENCY_NONE));
            push_string(&mut body, &sense.ipa, "ipa", MAX_IPA_BYTES, false)?;
            push_string(
                &mut body,
                &sense.example,
                "example",
                MAX_EXAMPLE_BYTES,
                false,
            )?;
        }
    }
    Ok(body)
}

fn decode_body(body: &[u8], entry_count: usize) -> Result<Vec<Entry>, MldictError> {
    let mut entries = Vec::with_capacity(entry_count.min(1024));
    let mut position = 0usize;
    let mut sense_total = 0usize;
    for _ in 0..entry_count {
        let zh = read_string(body, &mut position, "zh", MAX_ZH_BYTES, true)?;
        let sense_count = read_u32(body, &mut position)? as usize;
        if sense_count == 0 {
            return Err(MldictError::EmptySense);
        }
        sense_total = sense_total
            .checked_add(sense_count)
            .ok_or(MldictError::TooLarge {
                what: "sense count",
                size: u64::MAX,
                limit: MAX_SENSES as u64,
            })?;
        if sense_total > MAX_SENSES {
            return Err(MldictError::TooLarge {
                what: "sense count",
                size: sense_total as u64,
                limit: MAX_SENSES as u64,
            });
        }
        let mut senses = Vec::with_capacity(sense_count.min(64));
        for _ in 0..sense_count {
            let en = read_string(body, &mut position, "en", MAX_EN_BYTES, true)?;
            let pos = read_string(body, &mut position, "pos", MAX_POS_BYTES, false)?;
            let pinyin =
                read_string(body, &mut position, "pinyin", MAX_PINYIN_BYTES, false)?;
            let wubi = read_string(body, &mut position, "wubi", MAX_WUBI_BYTES, false)?;
            if !wubi.is_empty() && !valid_wubi(&wubi) {
                return Err(MldictError::InvalidWubi);
            }
            let frequency_raw = read_u32(body, &mut position)?;
            let frequency = if frequency_raw == FREQUENCY_NONE {
                None
            } else {
                Some(frequency_raw)
            };
            let ipa = read_string(body, &mut position, "ipa", MAX_IPA_BYTES, false)?;
            let example =
                read_string(body, &mut position, "example", MAX_EXAMPLE_BYTES, false)?;
            senses.push(Sense {
                en,
                pos,
                pinyin,
                wubi,
                frequency,
                ipa,
                example,
            });
        }
        entries.push(Entry { zh, senses });
    }
    if position != body.len() {
        return Err(MldictError::BadBody("trailing bytes"));
    }
    Ok(entries)
}

fn parse_metadata(text: &str) -> Result<Metadata, MldictError> {
    let mut format = None;
    let mut format_version = None;
    let mut source = None;
    let mut source_url = None;
    let mut license = None;
    let mut license_version = None;
    let mut generated = None;
    let mut language = None;

    for (index, line) in text.split('\n').enumerate() {
        let line_no = index + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(MldictError::Metadata {
                line: line_no,
                reason: "expected key=value".to_string(),
            });
        };
        let slot = match key {
            "format" => &mut format,
            "format_version" => &mut format_version,
            "source" => &mut source,
            "source_url" => &mut source_url,
            "license" => &mut license,
            "license_version" => &mut license_version,
            "generated" => &mut generated,
            "language" => &mut language,
            other => {
                return Err(MldictError::Metadata {
                    line: line_no,
                    reason: format!("unknown key `{other}`"),
                })
            }
        };
        if slot.is_some() {
            return Err(MldictError::Metadata {
                line: line_no,
                reason: format!("duplicate key `{key}`"),
            });
        }
        optional_text(value, "metadata value", MAX_METADATA_VALUE_BYTES)?;
        *slot = Some(value.to_string());
    }

    let format = format.ok_or(MldictError::MissingMetadata("format"))?;
    if format != "mldict" {
        return Err(MldictError::Metadata {
            line: 0,
            reason: "format must be `mldict`".to_string(),
        });
    }
    let format_version =
        format_version.ok_or(MldictError::MissingMetadata("format_version"))?;
    if format_version != FORMAT_VERSION_TEXT {
        return Err(MldictError::Metadata {
            line: 0,
            reason: "format_version must be `1`".to_string(),
        });
    }
    let source = source.ok_or(MldictError::MissingMetadata("source"))?;
    let license = license.ok_or(MldictError::MissingMetadata("license"))?;
    let license_version =
        license_version.ok_or(MldictError::MissingMetadata("license_version"))?;
    let language = language.ok_or(MldictError::MissingMetadata("language"))?;
    required_text(&source, "source", MAX_METADATA_VALUE_BYTES)?;
    required_text(&license, "license", MAX_METADATA_VALUE_BYTES)?;
    required_text(
        &license_version,
        "license_version",
        MAX_METADATA_VALUE_BYTES,
    )?;
    required_text(&language, "language", MAX_METADATA_VALUE_BYTES)?;
    for value in [&source_url, &generated].into_iter().flatten() {
        optional_text(value, "metadata value", MAX_METADATA_VALUE_BYTES)?;
    }

    let metadata = Metadata {
        source,
        source_url,
        license,
        license_version,
        generated,
        language,
    };
    metadata.validate()?;
    Ok(metadata)
}

fn required_text(value: &str, field: &'static str, max: usize) -> Result<(), MldictError> {
    if value.is_empty() {
        return Err(MldictError::EmptyField { field });
    }
    optional_text(value, field, max)
}

fn optional_text(value: &str, field: &'static str, max: usize) -> Result<(), MldictError> {
    if value.len() > max {
        return Err(MldictError::TooLarge {
            what: field,
            size: value.len() as u64,
            limit: max as u64,
        });
    }
    if value
        .chars()
        .any(|character| character == '\u{fffd}' || character.is_control())
    {
        return Err(MldictError::InvalidText { field });
    }
    Ok(())
}

fn valid_wubi(value: &str) -> bool {
    (1..=4).contains(&value.len())
        && value
            .bytes()
            .all(|byte| (b'a'..=b'y').contains(&byte.to_ascii_lowercase()))
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_string(
    out: &mut Vec<u8>,
    value: &str,
    field: &'static str,
    max: usize,
    required: bool,
) -> Result<(), MldictError> {
    if required {
        required_text(value, field, max)?;
    } else {
        optional_text(value, field, max)?;
    }
    let len = u32::try_from(value.len()).map_err(|_| MldictError::TooLarge {
        what: field,
        size: value.len() as u64,
        limit: u32::MAX as u64,
    })?;
    let needed = out.len() as u64 + 4 + u64::from(len);
    if needed > MAX_BODY_BYTES as u64 {
        return Err(MldictError::TooLarge {
            what: "body",
            size: needed,
            limit: MAX_BODY_BYTES as u64,
        });
    }
    push_u32(out, len);
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn read_u32(raw: &[u8], position: &mut usize) -> Result<u32, MldictError> {
    let end = position
        .checked_add(4)
        .ok_or(MldictError::Truncated { what: "body" })?;
    if end > raw.len() {
        return Err(MldictError::Truncated { what: "body" });
    }
    let value = u32::from_le_bytes(raw[*position..end].try_into().expect("4 bytes"));
    *position = end;
    Ok(value)
}

fn read_string(
    raw: &[u8],
    position: &mut usize,
    field: &'static str,
    max: usize,
    required: bool,
) -> Result<String, MldictError> {
    let len = read_u32(raw, position)? as usize;
    if len > max {
        return Err(MldictError::TooLarge {
            what: field,
            size: len as u64,
            limit: max as u64,
        });
    }
    let end = position
        .checked_add(len)
        .ok_or(MldictError::Truncated { what: field })?;
    if end > raw.len() {
        return Err(MldictError::Truncated { what: field });
    }
    let value = std::str::from_utf8(&raw[*position..end])
        .map_err(|_| MldictError::InvalidText { field })?;
    *position = end;
    if required {
        required_text(value, field, max)?;
    } else {
        optional_text(value, field, max)?;
    }
    Ok(value.to_string())
}

fn read_u32_at(raw: &[u8], offset: usize) -> Result<u32, MldictError> {
    let bytes = raw
        .get(offset..offset + 4)
        .ok_or(MldictError::Truncated { what: "header" })?;
    Ok(u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
}

fn read_u64_at(raw: &[u8], offset: usize) -> Result<u64, MldictError> {
    let bytes = raw
        .get(offset..offset + 8)
        .ok_or(MldictError::Truncated { what: "header" })?;
    Ok(u64::from_le_bytes(bytes.try_into().expect("8 bytes")))
}

fn put_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn read_file_limited(
    path: &Path,
    limit: u64,
    what: &'static str,
) -> Result<Vec<u8>, MldictError> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > limit {
        return Err(MldictError::TooLarge {
            what,
            size,
            limit,
        });
    }
    let mut reader = file.take(limit + 1);
    let mut bytes = Vec::with_capacity(size as usize);
    reader.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(MldictError::TooLarge {
            what,
            size: bytes.len() as u64,
            limit,
        });
    }
    Ok(bytes)
}

fn write_new_bytes(path: &Path, bytes: &[u8]) -> Result<(), MldictError> {
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(MldictError::AlreadyExists(path.to_path_buf()))
        }
        Err(error) => return Err(MldictError::Io(error)),
    };
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(MldictError::Io(error));
    }
    Ok(())
}

/// Errors produced while building, reading or writing `.mldict` data.
#[derive(Debug)]
pub enum MldictError {
    Io(std::io::Error),
    TooLarge {
        what: &'static str,
        size: u64,
        limit: u64,
    },
    BadMagic([u8; 8]),
    UnsupportedVersion {
        major: u32,
        minor: u32,
    },
    BadHeader(&'static str),
    BadBody(&'static str),
    Truncated {
        what: &'static str,
    },
    SizeMismatch {
        declared: u64,
        actual: u64,
    },
    HashMismatch {
        what: &'static str,
    },
    CountMismatch {
        what: &'static str,
        declared: u64,
        actual: u64,
    },
    CoverageMismatch,
    InvalidText {
        field: &'static str,
    },
    InvalidWubi,
    EmptyField {
        field: &'static str,
    },
    EmptyDictionary,
    EmptySense,
    DuplicateHeadword {
        zh: String,
    },
    Metadata {
        line: usize,
        reason: String,
    },
    MissingMetadata(&'static str),
    Tsv {
        line: usize,
        reason: String,
    },
    AlreadyExists(PathBuf),
}

impl fmt::Display for MldictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MldictError::Io(error) => write!(f, "I/O error: {error}"),
            MldictError::TooLarge { what, size, limit } => {
                write!(f, "{what} too large: {size} (limit {limit})")
            }
            MldictError::BadMagic(magic) => write!(f, "bad magic: {magic:?}"),
            MldictError::UnsupportedVersion { major, minor } => {
                write!(f, "unsupported format version {major}.{minor}")
            }
            MldictError::BadHeader(reason) => write!(f, "bad header: {reason}"),
            MldictError::BadBody(reason) => write!(f, "bad body: {reason}"),
            MldictError::Truncated { what } => write!(f, "truncated {what}"),
            MldictError::SizeMismatch { declared, actual } => {
                write!(f, "declared size {declared} does not match actual size {actual}")
            }
            MldictError::HashMismatch { what } => write!(f, "{what} hash mismatch"),
            MldictError::CountMismatch {
                what,
                declared,
                actual,
            } => write!(f, "{what} mismatch: declared {declared}, actual {actual}"),
            MldictError::CoverageMismatch => write!(f, "coverage metadata mismatch"),
            MldictError::InvalidText { field } => {
                write!(f, "invalid UTF-8 or control characters in {field}")
            }
            MldictError::InvalidWubi => {
                write!(f, "wubi code must be 1-4 ASCII letters a-y")
            }
            MldictError::EmptyField { field } => write!(f, "empty required field {field}"),
            MldictError::EmptyDictionary => write!(f, "dictionary has no entries"),
            MldictError::EmptySense => write!(f, "headword has no senses"),
            MldictError::DuplicateHeadword { zh } => {
                write!(f, "headword appears more than once: {zh}")
            }
            MldictError::Metadata { line, reason } => {
                write!(f, "metadata line {line}: {reason}")
            }
            MldictError::MissingMetadata(key) => write!(f, "missing metadata key {key}"),
            MldictError::Tsv { line, reason } => write!(f, "TSV line {line}: {reason}"),
            MldictError::AlreadyExists(path) => {
                write!(f, "refusing to overwrite existing file: {}", path.display())
            }
        }
    }
}

impl std::error::Error for MldictError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MldictError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MldictError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TSV: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\tˈdɪkʃənəri\tA dictionary lists words.\n\
词典\tword list\tn\tci dian\tynya\t80\tˈdɪkʃənəri\tThis word list is short.\n\
学习\tstudy\tv\txue xi\tipnu\t900\tˈstʌdi\tWe study offline.\n\
学习\tlearn\tv\txue xi\tipnu\t800\tˈlɜːn\tLearn one word a day.\n";

    fn sample_metadata() -> Metadata {
        Metadata::new("hand-written test sample", "CC0-1.0", "1.0")
    }

    fn sample_dictionary() -> Dictionary {
        Dictionary::from_tsv_bytes(SAMPLE_TSV.as_bytes(), sample_metadata())
            .expect("sample TSV parses")
    }

    fn test_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
            PathBuf::from(dir).join("../../target/mldict-tests")
        } else {
            PathBuf::from("target/mldict-tests")
        }
    }

    #[test]
    fn tsv_parses_senses_in_order() {
        let dictionary = sample_dictionary();
        assert_eq!(dictionary.entry_count(), 2);
        assert_eq!(dictionary.sense_count(), 4);
        let entry = dictionary.query_exact("词典").expect("headword");
        let english: Vec<&str> = entry.senses.iter().map(|s| s.en.as_str()).collect();
        assert_eq!(english, ["dictionary", "word list"]);
        assert_eq!(entry.senses[0].frequency, Some(1200));
        assert_eq!(entry.senses[1].frequency, Some(80));
        assert!(dictionary.query_exact("词").is_none());
    }

    #[test]
    fn binary_and_tsv_roundtrip_are_stable() {
        let dictionary = sample_dictionary();
        let first = dictionary.to_bytes().expect("serialize");
        let second = sample_dictionary().to_bytes().expect("serialize");
        assert_eq!(first, second, "same input must produce identical bytes");

        let parsed = Dictionary::from_bytes(&first).expect("parse");
        assert_eq!(parsed.to_tsv(), SAMPLE_TSV);
        assert_eq!(parsed.metadata(), &sample_metadata());
        assert_eq!(parsed.coverage(), dictionary.coverage());
        assert_eq!(parsed.entry_count(), 2);
        assert_eq!(parsed.sense_count(), 4);
        assert_ne!(parsed.body_hash(), 0);
        assert_ne!(parsed.metadata_hash(), 0);
    }

    #[test]
    fn coverage_counts_optional_fields_per_headword() {
        let coverage = sample_dictionary().coverage();
        assert_eq!(
            coverage,
            Coverage {
                with_wubi: 2,
                with_pinyin: 2,
                with_frequency: 2,
                with_pos: 2,
                with_ipa: 2,
                with_examples: 2,
            }
        );
    }

    #[test]
    fn rejects_invalid_utf8_tsv() {
        let mut bytes = SAMPLE_TSV.as_bytes().to_vec();
        bytes.push(0xff);
        let error = Dictionary::from_tsv_bytes(&bytes, sample_metadata()).unwrap_err();
        assert!(matches!(error, MldictError::InvalidText { .. }));
    }

    #[test]
    fn rejects_malformed_tsv_rows() {
        let missing = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\tipa\n";
        let error = Dictionary::from_tsv_bytes(missing.as_bytes(), sample_metadata()).unwrap_err();
        match error {
            MldictError::Tsv { line, .. } => assert_eq!(line, 2),
            other => panic!("unexpected error: {other}"),
        }

        let bad_frequency = SAMPLE_TSV.replace("\t1200\t", "\tmany\t");
        let error =
            Dictionary::from_tsv_bytes(bad_frequency.as_bytes(), sample_metadata()).unwrap_err();
        assert!(matches!(error, MldictError::Tsv { line: 2, .. }));

        let bad_wubi = SAMPLE_TSV.replace("\tynya\t", "\tzzzzz\t");
        let error =
            Dictionary::from_tsv_bytes(bad_wubi.as_bytes(), sample_metadata()).unwrap_err();
        assert!(matches!(error, MldictError::Tsv { line: 2, .. }));

        let reserved_frequency = SAMPLE_TSV.replace("\t1200\t", "\t4294967295\t");
        let error =
            Dictionary::from_tsv_bytes(reserved_frequency.as_bytes(), sample_metadata()).unwrap_err();
        assert!(matches!(error, MldictError::Tsv { line: 2, .. }));
    }

    #[test]
    fn rejects_empty_required_metadata() {
        let error = Dictionary::from_tsv_bytes(
            SAMPLE_TSV.as_bytes(),
            Metadata::new("sample", "", "1.0"),
        )
        .unwrap_err();
        assert!(matches!(error, MldictError::EmptyField { field: "license" }));
    }

    #[test]
    fn rejects_empty_dictionary() {
        let error = Dictionary::from_tsv_bytes(TSV_HEADER.as_bytes(), sample_metadata())
            .unwrap_err();
        assert!(matches!(error, MldictError::EmptyDictionary));
    }

    #[test]
    fn rejects_unknown_version() {
        let mut bytes = sample_dictionary().to_bytes().expect("serialize");
        put_u32(&mut bytes, OFF_MAJOR, 2);
        let error = Dictionary::from_bytes(&bytes).unwrap_err();
        assert!(matches!(
            error,
            MldictError::UnsupportedVersion { major: 2, minor: 0 }
        ));
    }

    #[test]
    fn rejects_truncated_and_corrupt_files() {
        let bytes = sample_dictionary().to_bytes().expect("serialize");
        let truncated = Dictionary::from_bytes(&bytes[..HEADER_SIZE]).unwrap_err();
        assert!(matches!(truncated, MldictError::Truncated { .. }));

        let mut corrupt = bytes.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xff;
        let error = Dictionary::from_bytes(&corrupt).unwrap_err();
        assert!(matches!(error, MldictError::HashMismatch { what: "body" }));
    }

    #[test]
    fn rejects_oversized_entry_count_before_body_allocation() {
        let mut bytes = sample_dictionary().to_bytes().expect("serialize");
        put_u64(&mut bytes, OFF_ENTRY_COUNT, MAX_ENTRIES as u64 + 1);
        let error = Dictionary::from_bytes(&bytes).unwrap_err();
        match error {
            MldictError::TooLarge { what, .. } => assert_eq!(what, "entry count"),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn rejects_missing_metadata() {
        let text = "format=mldict\nformat_version=1\nlicense=CC0-1.0\nlicense_version=1.0\nlanguage=zh-Hans\n";
        let error = parse_metadata(text).unwrap_err();
        assert!(matches!(error, MldictError::MissingMetadata("source")));
    }

    #[test]
    fn write_new_never_overwrites() {
        let dir = test_dir();
        fs::create_dir_all(&dir).expect("create test dir");
        let path = dir.join(format!("mldict-write-{}.mldict", std::process::id()));
        let _ = fs::remove_file(&path);
        let dictionary = sample_dictionary();
        dictionary.write_new(&path).expect("first write");
        let error = dictionary.write_new(&path).unwrap_err();
        assert!(matches!(error, MldictError::AlreadyExists(_)));
        let open = Dictionary::open(&path).expect("read back");
        assert_eq!(open.to_tsv(), SAMPLE_TSV);
        fs::remove_file(&path).expect("cleanup");
    }
}
