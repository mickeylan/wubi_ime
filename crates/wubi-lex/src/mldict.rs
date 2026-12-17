//! Minimal, versioned bilingual dictionary container (`.mldict` v1).
//!
//! This module is intentionally independent from the Wubi code-table reader.
//! It turns a UTF-8 word list into a validated binary container and back.
//! One input row is one sense; consecutive (or later) rows with the same
//! `zh` headword are grouped while preserving their order.
//!
//! TSV and CSV columns (exact 8-column header required):
//!
//! ```text
//! zh	en	pos	pinyin	wubi	frequency	ipa	example
//! ```
//!
//! TXT has no header: 2–5 tab-separated columns `zh`, `en`, `pinyin`, `wubi`,
//! `frequency`; blank lines and lines starting with `#` are ignored.
//!
//! Rime `*.dict.yaml` input reads only the local YAML header (`columns`,
//! `name`, ...) and its tab-separated data rows. It never executes YAML and
//! never follows `import_tables`. Rime dictionaries normally carry no English,
//! so `from_rime_bytes` requires a bilingual word list and matches it by the
//! exact Chinese `text`; unmatched headwords are reported, never guessed.
//!
//! CC-CEDICT input is a local UTF-8 text export only (`from_cedict_bytes`);
//! nothing is downloaded or fetched. `#` lines are comments; `#! key=value`
//! header values (version, subversion, declared entries, date) are reported as
//! read, never invented. Each `/sense/` becomes its own `en`, pinyin keeps its
//! tone digits (it is not IPA), and `pos`/`ipa`/`example` stay empty.
//!
//! `pos`, `pinyin`, `wubi`, `frequency`, `ipa` and `example` may be empty.
//! The binary format records metadata, entry/sense counts, optional-field
//! coverage and FNV-1a 64 hashes of both the metadata and the body. Unknown
//! major/minor versions, truncated or corrupt files, invalid UTF-8 and
//! over-limit values are rejected before large allocations.

use std::collections::{BTreeMap, HashMap, HashSet};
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

/// Word-list input formats accepted by `mldict build`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFormat {
    /// Eight-column TSV with the fixed header.
    Tsv,
    /// Eight-column CSV with the fixed header (RFC 4180 quoting).
    Csv,
    /// Header-less 2–5 column tab-separated text; `#` starts a comment line.
    Txt,
    /// Rime `*.dict.yaml` header plus tab-separated data rows.
    Rime,
    /// Local CC-CEDICT text export (`TRAD SIMP [pinyin] /sense/`).
    Cedict,
}

impl InputFormat {
    /// Parse a CLI name (`tsv`, `csv`, `txt`, `rime`).
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "tsv" => Some(Self::Tsv),
            "csv" => Some(Self::Csv),
            "txt" => Some(Self::Txt),
            "rime" => Some(Self::Rime),
            "cedict" => Some(Self::Cedict),
            _ => None,
        }
    }

    /// Stable CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tsv => "tsv",
            Self::Csv => "csv",
            Self::Txt => "txt",
            Self::Rime => "rime",
            Self::Cedict => "cedict",
        }
    }

    fn decode_error(self) -> &'static str {
        match self {
            Self::Tsv => "TSV input (not UTF-8)",
            Self::Csv => "CSV input (not UTF-8)",
            Self::Txt => "TXT input (not UTF-8)",
            Self::Rime => "Rime input (not UTF-8)",
            Self::Cedict => "CC-CEDICT input (not UTF-8)",
        }
    }

    fn size_label(self) -> &'static str {
        match self {
            Self::Tsv => "TSV input",
            Self::Csv => "CSV input",
            Self::Txt => "TXT input",
            Self::Rime => "Rime input",
            Self::Cedict => "CC-CEDICT input",
        }
    }
}

/// Output formats accepted by `mldict export`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    /// Eight-column TSV with the fixed header (the default).
    Tsv,
    /// Eight-column CSV with the fixed header.
    Csv,
    /// Header-less 5-column tab-separated text.
    Txt,
    /// Rime `*.dict.yaml` projection (`text`, one code, `weight`).
    Rime,
    /// Wubi code-table YAML projection (`code: [word, ...]`).
    Yaml,
}

impl OutputFormat {
    /// Parse a CLI name (`tsv`, `csv`, `txt`, `rime`, `yaml`).
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "tsv" => Some(Self::Tsv),
            "csv" => Some(Self::Csv),
            "txt" => Some(Self::Txt),
            "rime" => Some(Self::Rime),
            "yaml" => Some(Self::Yaml),
            _ => None,
        }
    }

    /// Stable CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tsv => "tsv",
            Self::Csv => "csv",
            Self::Txt => "txt",
            Self::Rime => "rime",
            Self::Yaml => "yaml",
        }
    }
}

/// Which `.mldict` code field a Rime `code` column maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RimeCode {
    /// Rime `code` is a Wubi code and is stored in `Sense::wubi`.
    Wubi,
    /// Rime `code` is a pinyin string and is stored in `Sense::pinyin`.
    Pinyin,
}

impl RimeCode {
    /// Parse a CLI name (`wubi`, `pinyin`).
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "wubi" => Some(Self::Wubi),
            "pinyin" => Some(Self::Pinyin),
            _ => None,
        }
    }

    /// Stable CLI name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Wubi => "wubi",
            Self::Pinyin => "pinyin",
        }
    }
}

/// Summary of a Rime import. Samples are capped to keep output bounded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RimeReport {
    /// Data rows read from the Rime file.
    pub data_rows: usize,
    /// Headwords that found an English entry in the bilingual list.
    pub matched_headwords: usize,
    /// Headwords skipped because the bilingual list had no exact `zh` match.
    pub skipped_no_english: usize,
    /// Later rows with an already-seen `zh` that were skipped.
    pub skipped_duplicate_headwords: usize,
    /// Whether the header declared `import_tables` (never followed).
    pub ignored_import_tables: bool,
    /// Up to eight unmatched or duplicate headwords, for the CLI report.
    pub samples: Vec<String>,
}

/// A successfully imported Rime dictionary plus its report.
#[derive(Clone, Debug)]
pub struct RimeBuild {
    pub dictionary: Dictionary,
    pub report: RimeReport,
}

/// Summary of a local CC-CEDICT import. Every header value is copied from the
/// file's `#!` lines (or left `None`); nothing is guessed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CedictReport {
    /// `#! version=` (1 or 2 when present).
    pub version: Option<u32>,
    /// `#! subversion=` when present.
    pub subversion: Option<u32>,
    /// `#! entries=` declared by the header, not a verified count.
    pub declared_entries: Option<u64>,
    /// `#! date=` when present.
    pub date: Option<String>,
    /// Data lines parsed from the body.
    pub data_rows: usize,
    /// Grouped headwords written to the dictionary.
    pub entries: usize,
    /// Senses written to the dictionary.
    pub senses: usize,
}

/// A successfully imported CC-CEDICT file plus its report.
#[derive(Clone, Debug)]
pub struct CedictBuild {
    pub dictionary: Dictionary,
    pub report: CedictReport,
}

/// Counts for a lossy projection export.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectionReport {
    /// Rows actually written.
    pub exported_rows: usize,
    /// Senses skipped because the chosen code field was empty.
    pub skipped_missing_code: usize,
    /// Senses skipped because the same code/text pair was already written.
    pub skipped_duplicate: usize,
}

const FORMAT_VERSION_TEXT: &str = "1";
const FREQUENCY_NONE: u32 = u32::MAX;

pub(crate) const OFF_MAJOR: usize = 8;
pub(crate) const OFF_MINOR: usize = 12;
pub(crate) const OFF_HEADER_SIZE: usize = 16;
pub(crate) const OFF_FLAGS: usize = 20;
pub(crate) const OFF_FILE_LEN: usize = 24;
pub(crate) const OFF_ENTRY_COUNT: usize = 32;
pub(crate) const OFF_SENSE_COUNT: usize = 40;
pub(crate) const OFF_METADATA_LEN: usize = 48;
pub(crate) const OFF_BODY_LEN: usize = 56;
pub(crate) const OFF_BODY_OFFSET: usize = 64;
pub(crate) const OFF_METADATA_HASH: usize = 72;
pub(crate) const OFF_BODY_HASH: usize = 80;
pub(crate) const OFF_WITH_WUBI: usize = 88;
pub(crate) const OFF_WITH_PINYIN: usize = 96;
pub(crate) const OFF_WITH_FREQUENCY: usize = 104;
pub(crate) const OFF_WITH_POS: usize = 112;
pub(crate) const OFF_WITH_IPA: usize = 120;
pub(crate) const OFF_WITH_EXAMPLE: usize = 128;
const RESERVED_START: usize = 136;

/// Validated fixed header of an `.mldict` v1 image.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeaderInfo {
    pub(crate) entry_count: u64,
    pub(crate) sense_count: u64,
    pub(crate) metadata_len: u64,
    pub(crate) body_len: u64,
    pub(crate) body_offset: u64,
    pub(crate) metadata_hash: u64,
    pub(crate) body_hash: u64,
    pub(crate) coverage: Coverage,
}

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

    /// Parse a UTF-8 CSV word list with the fixed eight-column header.
    /// Quoted fields may contain commas, doubled quotes and line breaks; a
    /// line break inside a field is still rejected later as a control
    /// character, with the record's starting line number.
    pub fn from_csv_bytes(bytes: &[u8], metadata: Metadata) -> Result<Self, MldictError> {
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: "CSV input",
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = decode_text(bytes, InputFormat::Csv)?;
        let entries = parse_csv(text)?;
        Self::from_parsed(entries, metadata)
    }

    /// Read and parse a CSV word list, checking its size before reading.
    pub fn from_csv_file(
        path: impl AsRef<Path>,
        metadata: Metadata,
    ) -> Result<Self, MldictError> {
        let bytes = read_file_limited(path.as_ref(), MAX_TSV_BYTES as u64, "CSV input")?;
        Self::from_csv_bytes(&bytes, metadata)
    }

    /// Parse a header-less UTF-8 TXT word list (2–5 tab-separated columns).
    pub fn from_txt_bytes(bytes: &[u8], metadata: Metadata) -> Result<Self, MldictError> {
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: "TXT input",
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = decode_text(bytes, InputFormat::Txt)?;
        let entries = parse_txt(text)?;
        Self::from_parsed(entries, metadata)
    }

    /// Read and parse a TXT word list, checking its size before reading.
    pub fn from_txt_file(
        path: impl AsRef<Path>,
        metadata: Metadata,
    ) -> Result<Self, MldictError> {
        let bytes = read_file_limited(path.as_ref(), MAX_TSV_BYTES as u64, "TXT input")?;
        Self::from_txt_bytes(&bytes, metadata)
    }

    /// Read a TSV/CSV/TXT word list and return its grouped entries without
    /// metadata. Used for the bilingual list that supplies English senses to
    /// Rime dictionaries.
    pub fn parse_wordlist_file(
        path: impl AsRef<Path>,
        format: InputFormat,
    ) -> Result<Vec<Entry>, MldictError> {
        if matches!(format, InputFormat::Rime | InputFormat::Cedict) {
            return Err(MldictError::UnsupportedFormat {
                format: format.name(),
            });
        }
        let bytes = read_file_limited(
            path.as_ref(),
            MAX_TSV_BYTES as u64,
            format.size_label(),
        )?;
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: format.size_label(),
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = decode_text(&bytes, format)?;
        match format {
            InputFormat::Tsv => parse_tsv(text),
            InputFormat::Csv => parse_csv(text),
            InputFormat::Txt => parse_txt(text),
            InputFormat::Rime => unreachable!("rejected above"),
            InputFormat::Cedict => unreachable!("rejected above"),
        }
    }

    /// Import a Rime `*.dict.yaml` file. The local header is read as plain
    /// text (never executed); `import_tables` is recorded and ignored.
    /// `bilingual` must provide English senses keyed by the exact Chinese
    /// `text`. Rime `code` fills empty `wubi`/`pinyin` slots and its `weight`
    /// fills missing `frequency`; bilingual values win on conflict.
    pub fn from_rime_bytes(
        bytes: &[u8],
        metadata: Metadata,
        code: RimeCode,
        bilingual: &[Entry],
    ) -> Result<RimeBuild, MldictError> {
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: "Rime input",
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = decode_text(bytes, InputFormat::Rime)?;
        let (ignored_import_tables, rows) = parse_rime(text, code)?;

        let mut lookup: HashMap<&str, &Entry> = HashMap::new();
        for entry in bilingual {
            lookup.entry(entry.zh.as_str()).or_insert(entry);
        }

        let mut report = RimeReport {
            data_rows: rows.len(),
            ignored_import_tables,
            ..RimeReport::default()
        };
        let mut seen: HashSet<String> = HashSet::new();
        let mut entries: Vec<Entry> = Vec::new();
        for row in rows {
            if !seen.insert(row.text.clone()) {
                report.skipped_duplicate_headwords += 1;
                push_sample(&mut report.samples, format!("{} (duplicate row)", row.text));
                continue;
            }
            let Some(source) = lookup.get(row.text.as_str()) else {
                report.skipped_no_english += 1;
                push_sample(&mut report.samples, row.text.clone());
                continue;
            };
            let mut senses = source.senses.clone();
            for sense in &mut senses {
                let slot = match code {
                    RimeCode::Wubi => &mut sense.wubi,
                    RimeCode::Pinyin => &mut sense.pinyin,
                };
                if slot.is_empty() {
                    slot.clone_from(&row.code);
                }
                if sense.frequency.is_none() {
                    sense.frequency = row.weight;
                }
            }
            report.matched_headwords += 1;
            entries.push(Entry {
                zh: row.text.clone(),
                senses,
            });
        }

        if entries.is_empty() {
            return Err(MldictError::RimeNoMatch {
                skipped: report.skipped_no_english,
            });
        }
        let dictionary = Self::from_parsed(entries, metadata)?;
        Ok(RimeBuild { dictionary, report })
    }

    /// Read and import a Rime dictionary, checking its size before reading.
    pub fn from_rime_file(
        path: impl AsRef<Path>,
        metadata: Metadata,
        code: RimeCode,
        bilingual: &[Entry],
    ) -> Result<RimeBuild, MldictError> {
        let bytes = read_file_limited(path.as_ref(), MAX_TSV_BYTES as u64, "Rime input")?;
        Self::from_rime_bytes(&bytes, metadata, code, bilingual)
    }

    /// Import a local CC-CEDICT text export. Only the given bytes are read:
    /// no network access and no adjacent data. `#` lines are comments and
    /// `#! key=value` header values are reported, not invented. Each
    /// slash-delimited sense becomes its own `en`; a `;` stays inside that
    /// sense. Pinyin keeps its tone digits and is never rewritten as IPA;
    /// `pos`, `wubi`, `frequency`, `ipa` and `example` stay empty.
    pub fn from_cedict_bytes(
        bytes: &[u8],
        metadata: Metadata,
    ) -> Result<CedictBuild, MldictError> {
        if bytes.len() > MAX_TSV_BYTES {
            return Err(MldictError::TooLarge {
                what: "CC-CEDICT input",
                size: bytes.len() as u64,
                limit: MAX_TSV_BYTES as u64,
            });
        }
        let text = decode_text(bytes, InputFormat::Cedict)?;
        let (header, entries) = parse_cedict(text)?;
        let dictionary = Self::from_parsed(entries, metadata)?;
        let report = CedictReport {
            version: header.version,
            subversion: header.subversion,
            declared_entries: header.declared_entries,
            date: header.date,
            data_rows: header.data_rows,
            entries: dictionary.entry_count(),
            senses: dictionary.sense_count(),
        };
        Ok(CedictBuild { dictionary, report })
    }

    /// Read and import a CC-CEDICT file, checking its size before reading.
    pub fn from_cedict_file(
        path: impl AsRef<Path>,
        metadata: Metadata,
    ) -> Result<CedictBuild, MldictError> {
        let bytes = read_file_limited(path.as_ref(), MAX_TSV_BYTES as u64, "CC-CEDICT input")?;
        Self::from_cedict_bytes(&bytes, metadata)
    }

    fn from_parsed(entries: Vec<Entry>, metadata: Metadata) -> Result<Self, MldictError> {
        let dictionary = Self {
            metadata,
            entries,
            metadata_hash: 0,
            body_hash: 0,
        };
        dictionary.validate()?;
        Ok(dictionary)
    }

    /// Parse and fully validate an in-memory `.mldict` image.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, MldictError> {
        let header = parse_header(raw, raw.len() as u64)?;
        let meta_start = HEADER_SIZE;
        let meta_end = meta_start + header.metadata_len as usize;
        let body_start = header.body_offset as usize;
        let body_end = body_start + header.body_len as usize;
        let metadata_bytes = &raw[meta_start..meta_end];
        let body = &raw[body_start..body_end];

        if fnv1a64(metadata_bytes) != header.metadata_hash {
            return Err(MldictError::HashMismatch { what: "metadata" });
        }
        if fnv1a64(body) != header.body_hash {
            return Err(MldictError::HashMismatch { what: "body" });
        }
        let metadata_text =
            std::str::from_utf8(metadata_bytes).map_err(|_| MldictError::InvalidText {
                field: "metadata (not UTF-8)",
            })?;
        let metadata = parse_metadata(metadata_text)?;
        let entries = decode_body(body, header.entry_count as usize)?;
        let actual_senses: usize = entries.iter().map(|e| e.senses.len()).sum();
        if actual_senses as u64 != header.sense_count {
            return Err(MldictError::CountMismatch {
                what: "sense count",
                declared: header.sense_count,
                actual: actual_senses as u64,
            });
        }
        let actual_coverage = Coverage::compute(&entries);
        if actual_coverage != header.coverage {
            return Err(MldictError::CoverageMismatch);
        }

        Ok(Self {
            metadata,
            entries,
            metadata_hash: header.metadata_hash,
            body_hash: header.body_hash,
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

    /// Export as eight-column CSV (RFC 4180 quoting, LF line endings).
    pub fn to_csv(&self) -> String {
        let mut out = String::from(CSV_HEADER);
        out.push('\n');
        for entry in &self.entries {
            for sense in &entry.senses {
                push_csv_field(&mut out, &entry.zh);
                out.push(',');
                push_csv_field(&mut out, &sense.en);
                out.push(',');
                push_csv_field(&mut out, &sense.pos);
                out.push(',');
                push_csv_field(&mut out, &sense.pinyin);
                out.push(',');
                push_csv_field(&mut out, &sense.wubi);
                out.push(',');
                if let Some(frequency) = sense.frequency {
                    out.push_str(&frequency.to_string());
                }
                out.push(',');
                push_csv_field(&mut out, &sense.ipa);
                out.push(',');
                push_csv_field(&mut out, &sense.example);
                out.push('\n');
            }
        }
        out
    }

    /// Export as header-less TXT: five tab-separated columns
    /// `zh`, `en`, `pinyin`, `wubi`, `frequency`.
    pub fn to_txt(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            for sense in &entry.senses {
                out.push_str(&entry.zh);
                out.push('\t');
                out.push_str(&sense.en);
                out.push('\t');
                out.push_str(&sense.pinyin);
                out.push('\t');
                out.push_str(&sense.wubi);
                out.push('\t');
                if let Some(frequency) = sense.frequency {
                    out.push_str(&frequency.to_string());
                }
                out.push('\n');
            }
        }
        out
    }

    /// Project to a Rime `*.dict.yaml` dictionary using one code column.
    /// The result is self-contained (no `import_tables`) and keeps only
    /// `text`, the chosen code and `weight` (frequency, 0 when absent).
    pub fn to_rime(&self, code: RimeCode, name: &str) -> (String, ProjectionReport) {
        let mut report = ProjectionReport::default();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut rows: Vec<(String, String, u32)> = Vec::new();
        for entry in &self.entries {
            for sense in &entry.senses {
                let value = match code {
                    RimeCode::Wubi => &sense.wubi,
                    RimeCode::Pinyin => &sense.pinyin,
                };
                if value.is_empty() {
                    report.skipped_missing_code += 1;
                    continue;
                }
                if !seen.insert((entry.zh.clone(), value.clone())) {
                    report.skipped_duplicate += 1;
                    continue;
                }
                rows.push((
                    entry.zh.clone(),
                    value.clone(),
                    sense.frequency.unwrap_or(0),
                ));
            }
        }
        report.exported_rows = rows.len();

        let mut out = String::new();
        out.push_str("# Rime dictionary projected from .mldict v1\n");
        out.push_str("# Kept: text, code, weight (frequency; 0 when absent).\n");
        out.push_str("# Dropped: en, pos, the other code column, ipa, example, provenance metadata.\n");
        out.push_str("---\n");
        out.push_str(&format!("name: {}\n", crate::yaml::quote_if_needed(name)));
        out.push_str("version: \"1\"\n");
        out.push_str("sort: by_weight\n");
        out.push_str("columns:\n  - text\n  - code\n  - weight\n");
        out.push_str("...\n");
        for (text, value, weight) in rows {
            out.push_str(&text);
            out.push('\t');
            out.push_str(&value);
            out.push('\t');
            out.push_str(&weight.to_string());
            out.push('\n');
        }
        (out, report)
    }

    /// Project to the standard Wubi code-table YAML (`code: [word, ...]`).
    /// Only senses with a `wubi` code are kept; all other fields are lost.
    pub fn to_table_yaml(&self) -> (String, ProjectionReport) {
        let mut report = ProjectionReport::default();
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for entry in &self.entries {
            for sense in &entry.senses {
                if sense.wubi.is_empty() {
                    report.skipped_missing_code += 1;
                    continue;
                }
                if !seen.insert((sense.wubi.clone(), entry.zh.clone())) {
                    report.skipped_duplicate += 1;
                    continue;
                }
                grouped
                    .entry(sense.wubi.clone())
                    .or_default()
                    .push(entry.zh.clone());
            }
        }
        let mut out = String::new();
        out.push_str("# Wubi code table projected from .mldict v1\n");
        out.push_str("# Kept: wubi code + Chinese word (candidate order preserved).\n");
        out.push_str("# Dropped: en, pos, pinyin, frequency, ipa, example, provenance metadata.\n");
        for (code, words) in &grouped {
            report.exported_rows += words.len();
            out.push_str(code);
            out.push_str(": [");
            for (index, word) in words.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&crate::yaml::quote_if_needed(word));
            }
            out.push_str("]\n");
        }
        (out, report)
    }

    /// Write a new CSV file. Never overwrites an existing path.
    pub fn write_csv_new(&self, path: impl AsRef<Path>) -> Result<(), MldictError> {
        write_new_bytes(path.as_ref(), self.to_csv().as_bytes())
    }

    /// Write a new TXT file. Never overwrites an existing path.
    pub fn write_txt_new(&self, path: impl AsRef<Path>) -> Result<(), MldictError> {
        write_new_bytes(path.as_ref(), self.to_txt().as_bytes())
    }

    /// Write a new Rime dictionary. Never overwrites an existing path.
    pub fn write_rime_new(
        &self,
        path: impl AsRef<Path>,
        code: RimeCode,
        name: &str,
    ) -> Result<ProjectionReport, MldictError> {
        let (text, report) = self.to_rime(code, name);
        write_new_bytes(path.as_ref(), text.as_bytes())?;
        Ok(report)
    }

    /// Write a new Wubi code-table YAML file. Never overwrites an existing path.
    pub fn write_table_yaml_new(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ProjectionReport, MldictError> {
        let (text, report) = self.to_table_yaml();
        write_new_bytes(path.as_ref(), text.as_bytes())?;
        Ok(report)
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
const CSV_HEADER: &str = "zh,en,pos,pinyin,wubi,frequency,ipa,example";

fn decode_text<'a>(bytes: &'a [u8], format: InputFormat) -> Result<&'a str, MldictError> {
    let text = std::str::from_utf8(bytes).map_err(|_| MldictError::InvalidText {
        field: format.decode_error(),
    })?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn input_error(
    format: InputFormat,
    line: usize,
    reason: impl Into<String>,
) -> MldictError {
    let reason = reason.into();
    match format {
        InputFormat::Tsv => MldictError::Tsv { line, reason },
        InputFormat::Csv => MldictError::Csv { line, reason },
        InputFormat::Txt => MldictError::Txt { line, reason },
        InputFormat::Rime => MldictError::Rime { line, reason },
        InputFormat::Cedict => MldictError::Cedict { line, reason },
    }
}

fn cedict_error(line: usize, reason: impl Into<String>) -> MldictError {
    MldictError::Cedict {
        line,
        reason: reason.into(),
    }
}

/// One validated-by-the-builder input row.
struct RawRow {
    line: usize,
    zh: String,
    en: String,
    pos: String,
    pinyin: String,
    wubi: String,
    frequency: Option<u32>,
    ipa: String,
    example: String,
}

fn parse_frequency(
    value: &str,
    format: InputFormat,
    line: usize,
) -> Result<Option<u32>, MldictError> {
    if value.is_empty() {
        return Ok(None);
    }
    let value = value.parse::<u32>().map_err(|_| {
        input_error(
            format,
            line,
            "frequency must be an unsigned 32-bit integer",
        )
    })?;
    if value == FREQUENCY_NONE {
        return Err(input_error(
            format,
            line,
            format!("frequency must be at most {}", FREQUENCY_NONE - 1),
        ));
    }
    Ok(Some(value))
}

fn push_sample(samples: &mut Vec<String>, value: String) {
    if samples.len() < 8 {
        samples.push(value);
    }
}

fn push_csv_field(out: &mut String, value: &str) {
    if !value
        .bytes()
        .any(|byte| matches!(byte, b',' | b'"' | b'\n' | b'\r'))
    {
        out.push_str(value);
        return;
    }
    out.push('"');
    for character in value.chars() {
        if character == '"' {
            out.push('"');
        }
        out.push(character);
    }
    out.push('"');
}

/// Group rows by exact `zh` and validate each sense with its input line.
fn build_entries(rows: Vec<RawRow>, format: InputFormat) -> Result<Vec<Entry>, MldictError> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut sense_total = 0usize;
    for row in rows {
        let sense = Sense {
            en: row.en,
            pos: row.pos,
            pinyin: row.pinyin,
            wubi: row.wubi,
            frequency: row.frequency,
            ipa: row.ipa,
            example: row.example,
        };
        required_text(&row.zh, "zh", MAX_ZH_BYTES)
            .map_err(|error| input_error(format, row.line, error.to_string()))?;
        sense
            .validate()
            .map_err(|error| input_error(format, row.line, error.to_string()))?;
        let position = if let Some(&position) = index.get(&row.zh) {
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
                zh: row.zh.clone(),
                senses: Vec::new(),
            });
            index.insert(row.zh, position);
            position
        };
        entries[position].senses.push(sense);
        sense_total += 1;
        if sense_total > MAX_SENSES {
            return Err(MldictError::TooLarge {
                what: "sense count",
                size: sense_total as u64,
                limit: MAX_SENSES as u64,
            });
        }
    }
    if entries.is_empty() {
        return Err(MldictError::EmptyDictionary);
    }
    Ok(entries)
}

struct CsvRecord {
    line: usize,
    fields: Vec<String>,
}

fn parse_csv_records(text: &str) -> Result<Vec<CsvRecord>, MldictError> {
    let mut records: Vec<CsvRecord> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.char_indices().peekable();
    let mut line = 1usize;
    let mut record_line = 1usize;
    let mut in_quotes = false;
    let mut quote_closed = false;

    while let Some((_, ch)) = chars.next() {
        if in_quotes {
            match ch {
                '"' => {
                    if chars.peek().map(|&(_, next)| next) == Some('"') {
                        chars.next();
                        field.push('"');
                    } else {
                        in_quotes = false;
                        quote_closed = true;
                    }
                }
                '\n' => {
                    field.push('\n');
                    line += 1;
                }
                '\r' => {
                    field.push('\r');
                    if chars.peek().map(|&(_, next)| next) == Some('\n') {
                        chars.next();
                        field.push('\n');
                    }
                    line += 1;
                }
                other => field.push(other),
            }
            continue;
        }
        match ch {
            '"' => {
                if !field.is_empty() || quote_closed {
                    return Err(input_error(
                        InputFormat::Csv,
                        line,
                        "quote inside an unquoted field",
                    ));
                }
                in_quotes = true;
            }
            ',' => {
                fields.push(std::mem::take(&mut field));
                quote_closed = false;
            }
            '\r' | '\n' => {
                if ch == '\r'
                    && chars.peek().map(|&(_, next)| next) == Some('\n')
                {
                    chars.next();
                }
                if quote_closed || !field.is_empty() || !fields.is_empty() {
                    fields.push(std::mem::take(&mut field));
                    records.push(CsvRecord {
                        line: record_line,
                        fields: std::mem::take(&mut fields),
                    });
                }
                field.clear();
                in_quotes = false;
                quote_closed = false;
                line += 1;
                record_line = line;
            }
            other => {
                if quote_closed {
                    return Err(input_error(
                        InputFormat::Csv,
                        line,
                        "unexpected text after closing quote",
                    ));
                }
                field.push(other);
            }
        }
    }

    if in_quotes {
        return Err(input_error(
            InputFormat::Csv,
            record_line,
            "unterminated quoted field",
        ));
    }
    if quote_closed || !field.is_empty() || !fields.is_empty() {
        fields.push(field);
        records.push(CsvRecord {
            line: record_line,
            fields,
        });
    }
    Ok(records)
}

fn parse_csv(text: &str) -> Result<Vec<Entry>, MldictError> {
    let mut records = parse_csv_records(text)?;
    if records.is_empty() {
        return Err(input_error(
            InputFormat::Csv,
            1,
            format!("missing header `{TSV_HEADER}`"),
        ));
    }
    let header = records.remove(0);
    let expected: Vec<&str> = TSV_HEADER.split('\t').collect();
    if header.fields.len() != expected.len()
        || header
            .fields
            .iter()
            .zip(&expected)
            .any(|(field, want)| field != want)
    {
        return Err(input_error(
            InputFormat::Csv,
            header.line,
            format!("expected header `{CSV_HEADER}`"),
        ));
    }

    let mut rows: Vec<RawRow> = Vec::with_capacity(records.len());
    for record in records {
        if record.fields.len() != tsv::COLUMNS {
            return Err(input_error(
                InputFormat::Csv,
                record.line,
                format!(
                    "expected {} columns, found {}",
                    tsv::COLUMNS,
                    record.fields.len()
                ),
            ));
        }
        let frequency = parse_frequency(&record.fields[5], InputFormat::Csv, record.line)?;
        rows.push(RawRow {
            line: record.line,
            zh: record.fields[0].clone(),
            en: record.fields[1].clone(),
            pos: record.fields[2].clone(),
            pinyin: record.fields[3].clone(),
            wubi: record.fields[4].clone(),
            frequency,
            ipa: record.fields[6].clone(),
            example: record.fields[7].clone(),
        });
    }
    build_entries(rows, InputFormat::Csv)
}

fn parse_txt(text: &str) -> Result<Vec<Entry>, MldictError> {
    let mut rows: Vec<RawRow> = Vec::new();
    for (line_index, raw_line) in text.split('\n').enumerate() {
        let line_no = line_index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if !(2..=5).contains(&fields.len()) {
            return Err(input_error(
                InputFormat::Txt,
                line_no,
                format!("expected 2 to 5 columns, found {}", fields.len()),
            ));
        }
        let frequency = if fields.len() == 5 {
            parse_frequency(fields[4], InputFormat::Txt, line_no)?
        } else {
            None
        };
        rows.push(RawRow {
            line: line_no,
            zh: fields[0].to_string(),
            en: fields[1].to_string(),
            pos: String::new(),
            pinyin: fields.get(2).copied().unwrap_or("").to_string(),
            wubi: fields.get(3).copied().unwrap_or("").to_string(),
            frequency,
            ipa: String::new(),
            example: String::new(),
        });
    }
    build_entries(rows, InputFormat::Txt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RimeColumn {
    Text,
    Code,
    Weight,
}

struct RimeRow {
    text: String,
    code: String,
    weight: Option<u32>,
}

fn rime_column(name: &str) -> Option<RimeColumn> {
    match name {
        "text" => Some(RimeColumn::Text),
        "code" => Some(RimeColumn::Code),
        "weight" => Some(RimeColumn::Weight),
        _ => None,
    }
}

fn add_rime_column(
    list: &mut Vec<RimeColumn>,
    name: &str,
    line: usize,
) -> Result<(), MldictError> {
    if name.is_empty() {
        return Err(input_error(InputFormat::Rime, line, "empty column name"));
    }
    let Some(column) = rime_column(name) else {
        return Err(input_error(
            InputFormat::Rime,
            line,
            format!("unsupported column `{name}` (expected text, code, weight)"),
        ));
    };
    if list.contains(&column) {
        return Err(input_error(
            InputFormat::Rime,
            line,
            format!("duplicate column `{name}`"),
        ));
    }
    list.push(column);
    Ok(())
}

fn parse_rime_inline_columns(
    value: &str,
    line: usize,
) -> Result<Vec<RimeColumn>, MldictError> {
    let Some(inner) = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return Err(input_error(
            InputFormat::Rime,
            line,
            "`columns:` must be a `- item` block or an inline [text, code, weight] list",
        ));
    };
    let mut columns = Vec::new();
    for item in inner.split(',') {
        let name = item.trim();
        if name.starts_with('"') || name.starts_with('\'') {
            return Err(input_error(
                InputFormat::Rime,
                line,
                "column names must be plain scalars",
            ));
        }
        add_rime_column(&mut columns, name, line)?;
    }
    Ok(columns)
}

fn parse_rime_weight(value: &str, line: usize) -> Result<Option<u32>, MldictError> {
    if value.is_empty() {
        return Ok(None);
    }
    let weight = value.parse::<u32>().map_err(|_| {
        input_error(
            InputFormat::Rime,
            line,
            "weight must be an unsigned 32-bit integer",
        )
    })?;
    if weight == FREQUENCY_NONE {
        return Err(input_error(
            InputFormat::Rime,
            line,
            format!("weight must be at most {}", FREQUENCY_NONE - 1),
        ));
    }
    Ok(Some(weight))
}

/// Parse only the local Rime header and its tab-separated rows. The header is
/// read as plain text; values are never executed and `import_tables` is not
/// opened. Returns `(declared import_tables, rows)`.
fn parse_rime(text: &str, code_kind: RimeCode) -> Result<(bool, Vec<RimeRow>), MldictError> {
    let mut columns: Option<Vec<RimeColumn>> = None;
    let mut data_columns: Option<Vec<RimeColumn>> = None;
    let mut columns_line = 1usize;
    let mut ignored_import_tables = false;
    let mut block_key: Option<String> = None;
    let mut in_data = false;
    let mut last_line = 0usize;
    let mut rows: Vec<RimeRow> = Vec::new();

    for (index, raw_line) in text.split('\n').enumerate() {
        let line_no = index + 1;
        last_line = line_no;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if !in_data {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed == "..." {
                let Some(parsed_columns) = columns.take() else {
                    return Err(input_error(
                        InputFormat::Rime,
                        1,
                        "missing `columns:`; text and code are required",
                    ));
                };
                if !parsed_columns.contains(&RimeColumn::Text) {
                    return Err(input_error(
                        InputFormat::Rime,
                        columns_line,
                        "`columns:` must include `text`",
                    ));
                }
                if !parsed_columns.contains(&RimeColumn::Code) {
                    return Err(input_error(
                        InputFormat::Rime,
                        columns_line,
                        "`columns:` must include `code`",
                    ));
                }
                data_columns = Some(parsed_columns);
                in_data = true;
                continue;
            }
            if trimmed == "---" {
                continue;
            }
            if line.starts_with(char::is_whitespace) {
                match block_key.as_deref() {
                    Some("columns") => {
                        let Some(name) = trimmed.strip_prefix('-') else {
                            return Err(input_error(
                                InputFormat::Rime,
                                line_no,
                                "expected `- column` under `columns:`",
                            ));
                        };
                        let name = name.trim();
                        let list = columns.get_or_insert_with(Vec::new);
                        add_rime_column(list, name, line_no)?;
                    }
                    Some(_) => {}
                    None => {
                        return Err(input_error(
                            InputFormat::Rime,
                            line_no,
                            "unexpected indented line before a top-level key",
                        ))
                    }
                }
                continue;
            }
            let Some(colon) = line.find(':') else {
                return Err(input_error(
                    InputFormat::Rime,
                    line_no,
                    "expected `key: value` in the YAML header",
                ));
            };
            let key = line[..colon].trim();
            let value = line[colon + 1..].trim();
            block_key = None;
            match key {
                "columns" => {
                    if columns.is_some() {
                        return Err(input_error(
                            InputFormat::Rime,
                            line_no,
                            "duplicate `columns:` key",
                        ));
                    }
                    columns_line = line_no;
                    if value.starts_with('[') {
                        columns = Some(parse_rime_inline_columns(value, line_no)?);
                    } else if value.is_empty() {
                        columns = Some(Vec::new());
                        block_key = Some("columns".to_string());
                    } else {
                        return Err(input_error(
                            InputFormat::Rime,
                            line_no,
                            "`columns:` must be a `- item` block or an inline [text, code, weight] list",
                        ));
                    }
                }
                "import_tables" => {
                    ignored_import_tables = true;
                    if value.is_empty() {
                        block_key = Some("import_tables".to_string());
                    }
                }
                _ => {
                    if value.is_empty() {
                        block_key = Some(key.to_string());
                    }
                }
            }
            continue;
        }

        if line.trim().is_empty() {
            continue;
        }
        let columns = data_columns
            .as_ref()
            .expect("columns are validated before data rows");
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != columns.len() {
            return Err(input_error(
                InputFormat::Rime,
                line_no,
                format!(
                    "expected {} columns, found {}",
                    columns.len(),
                    fields.len()
                ),
            ));
        }
        let mut text: Option<&str> = None;
        let mut code: Option<&str> = None;
        let mut weight: Option<u32> = None;
        for (column, field) in columns.iter().zip(fields) {
            match column {
                RimeColumn::Text => text = Some(field),
                RimeColumn::Code => code = Some(field),
                RimeColumn::Weight => weight = parse_rime_weight(field, line_no)?,
            }
        }
        let text = text.expect("text column validated");
        let code = code.expect("code column validated");
        if text.is_empty() {
            return Err(input_error(
                InputFormat::Rime,
                line_no,
                "text column must not be empty",
            ));
        }
        if code.is_empty() {
            return Err(input_error(
                InputFormat::Rime,
                line_no,
                "code column must not be empty",
            ));
        }
        required_text(text, "zh", MAX_ZH_BYTES)
            .map_err(|error| input_error(InputFormat::Rime, line_no, error.to_string()))?;
        match code_kind {
            RimeCode::Wubi => {
                if !valid_wubi(code) {
                    return Err(input_error(
                        InputFormat::Rime,
                        line_no,
                        "wubi code must be 1-4 ASCII letters a-y",
                    ));
                }
            }
            RimeCode::Pinyin => {
                optional_text(code, "pinyin", MAX_PINYIN_BYTES)
                    .map_err(|error| input_error(InputFormat::Rime, line_no, error.to_string()))?;
            }
        }
        rows.push(RimeRow {
            text: text.to_string(),
            code: code.to_string(),
            weight,
        });
    }

    if !in_data {
        return Err(input_error(
            InputFormat::Rime,
            last_line.max(1),
            "missing `...` line ending the YAML header",
        ));
    }
    Ok((ignored_import_tables, rows))
}

#[derive(Default)]
struct CedictHeader {
    version: Option<u32>,
    subversion: Option<u32>,
    declared_entries: Option<u64>,
    date: Option<String>,
    data_rows: usize,
}

/// Parse local CC-CEDICT text. `#` lines are comments; recognised `#! key=value`
/// values are kept for the report. Everything else must be an entry line.
fn parse_cedict(text: &str) -> Result<(CedictHeader, Vec<Entry>), MldictError> {
    let mut header = CedictHeader::default();
    let mut rows: Vec<RawRow> = Vec::new();

    for (index, raw_line) in text.split('\n').enumerate() {
        let line_no = index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('#') {
            parse_cedict_header(line, line_no, &mut header)?;
            continue;
        }
        let (zh, pinyin, senses) = parse_cedict_entry(line, line_no)?;
        header.data_rows += 1;
        for en in senses {
            rows.push(RawRow {
                line: line_no,
                zh: zh.clone(),
                en,
                pos: String::new(),
                pinyin: pinyin.clone(),
                wubi: String::new(),
                frequency: None,
                ipa: String::new(),
                example: String::new(),
            });
        }
    }

    let entries = build_entries(rows, InputFormat::Cedict)?;
    Ok((header, entries))
}

fn parse_cedict_header(
    line: &str,
    line_no: usize,
    header: &mut CedictHeader,
) -> Result<(), MldictError> {
    let Some(rest) = line.strip_prefix("#!") else {
        return Ok(());
    };
    let Some((key, value)) = rest.split_once('=') else {
        return Ok(());
    };
    let key = key.trim();
    let value = value.trim();
    match key {
        "version" => {
            let version = value.parse::<u32>().map_err(|_| {
                cedict_error(line_no, format!("version must be 1 or 2, found `{value}`"))
            })?;
            if !matches!(version, 1 | 2) {
                return Err(cedict_error(
                    line_no,
                    format!("unsupported version {version} (expected 1 or 2)"),
                ));
            }
            header.version = Some(version);
        }
        "subversion" => {
            let subversion = value.parse::<u32>().map_err(|_| {
                cedict_error(
                    line_no,
                    format!("subversion must be an integer, found `{value}`"),
                )
            })?;
            header.subversion = Some(subversion);
        }
        "entries" => {
            let entries = value.parse::<u64>().map_err(|_| {
                cedict_error(
                    line_no,
                    format!("entries must be an integer, found `{value}`"),
                )
            })?;
            header.declared_entries = Some(entries);
        }
        "date" if !value.is_empty() => header.date = Some(value.to_string()),
        _ => {}
    }
    Ok(())
}

/// Parse one `TRAD SIMP [pinyin] /sense/sense/` line. A single headword column
/// (`SIMP [pinyin] /.../`) is accepted as TRAD = SIMP; `[[pinyin]]` is accepted
/// as well. Returns `(simplified headword, pinyin, senses in file order)`.
fn parse_cedict_entry(
    line: &str,
    line_no: usize,
) -> Result<(String, String, Vec<String>), MldictError> {
    let open = line
        .find('[')
        .ok_or_else(|| cedict_error(line_no, "missing `[pinyin]`"))?;
    // Accept the `[[pinyin]]` spelling as well as `[pinyin]`.
    let mut pinyin_start = open + 1;
    while line[pinyin_start..].starts_with('[') {
        pinyin_start += 1;
    }
    let close = line[pinyin_start..]
        .find(']')
        .map(|index| pinyin_start + index)
        .ok_or_else(|| cedict_error(line_no, "missing closing `]` after pinyin"))?;
    let head = line[..open].trim();
    let pinyin = line[pinyin_start..close].trim();
    let mut after = close;
    while line[after + 1..].trim_start().starts_with(']') {
        let tail = line[after + 1..].trim_start();
        after += line[after + 1..].len() - tail.len() + 1;
    }
    let rest = line[after + 1..].trim();

    if pinyin.is_empty() {
        return Err(cedict_error(line_no, "empty pinyin"));
    }
    optional_text(pinyin, "pinyin", MAX_PINYIN_BYTES)
        .map_err(|error| cedict_error(line_no, error.to_string()))?;

    let tokens: Vec<&str> = head.split_whitespace().collect();
    let zh = match tokens.as_slice() {
        [_traditional, simplified] => *simplified,
        [single] => *single,
        _ => {
            return Err(cedict_error(
                line_no,
                format!(
                    "expected TRAD SIMP before `[pinyin]`, found {} headword columns",
                    tokens.len()
                ),
            ))
        }
    };
    required_text(zh, "zh", MAX_ZH_BYTES)
        .map_err(|error| cedict_error(line_no, error.to_string()))?;

    if !rest.starts_with('/') {
        return Err(cedict_error(
            line_no,
            "expected `/sense/` definitions after `[pinyin]`",
        ));
    }
    if rest.len() < 2 || !rest.ends_with('/') {
        return Err(cedict_error(
            line_no,
            "definitions must end with a closing `/`",
        ));
    }
    let mut senses: Vec<String> = Vec::new();
    for sense in rest[1..rest.len() - 1].split('/') {
        if sense.trim().is_empty() {
            return Err(cedict_error(line_no, "empty definition between `/`"));
        }
        required_text(sense, "en", MAX_EN_BYTES)
            .map_err(|error| cedict_error(line_no, error.to_string()))?;
        senses.push(sense.to_string());
    }
    Ok((zh.to_string(), pinyin.to_string(), senses))
}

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

/// Decode one entry starting at `position`, leaving `position` just past it.
/// Every string is re-validated (UTF-8, controls, length limits).
pub(crate) fn decode_entry_at(
    body: &[u8],
    position: &mut usize,
) -> Result<Entry, MldictError> {
    let zh = read_string(body, position, "zh", MAX_ZH_BYTES, true)?;
    let sense_count = read_u32(body, position)? as usize;
    if sense_count == 0 {
        return Err(MldictError::EmptySense);
    }
    if sense_count > MAX_SENSES {
        return Err(MldictError::TooLarge {
            what: "sense count",
            size: sense_count as u64,
            limit: MAX_SENSES as u64,
        });
    }
    let mut senses = Vec::with_capacity(sense_count.min(64));
    for _ in 0..sense_count {
        let en = read_string(body, position, "en", MAX_EN_BYTES, true)?;
        let pos = read_string(body, position, "pos", MAX_POS_BYTES, false)?;
        let pinyin = read_string(body, position, "pinyin", MAX_PINYIN_BYTES, false)?;
        let wubi = read_string(body, position, "wubi", MAX_WUBI_BYTES, false)?;
        if !wubi.is_empty() && !valid_wubi(&wubi) {
            return Err(MldictError::InvalidWubi);
        }
        let frequency_raw = read_u32(body, position)?;
        let frequency = if frequency_raw == FREQUENCY_NONE {
            None
        } else {
            Some(frequency_raw)
        };
        let ipa = read_string(body, position, "ipa", MAX_IPA_BYTES, false)?;
        let example = read_string(body, position, "example", MAX_EXAMPLE_BYTES, false)?;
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
    Ok(Entry { zh, senses })
}

fn decode_body(body: &[u8], entry_count: usize) -> Result<Vec<Entry>, MldictError> {
    let mut entries = Vec::with_capacity(entry_count.min(1024));
    let mut position = 0usize;
    let mut sense_total = 0usize;
    for _ in 0..entry_count {
        let entry = decode_entry_at(body, &mut position)?;
        sense_total = sense_total
            .checked_add(entry.senses.len())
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
        entries.push(entry);
    }
    if position != body.len() {
        return Err(MldictError::BadBody("trailing bytes"));
    }
    Ok(entries)
}

/// Validate a mapped body without materializing entries and return each entry's
/// byte offset. The returned offsets are the entire read index: headwords and
/// senses are decoded from the mapping only when a query asks for them.
pub(crate) fn scan_body(
    body: &[u8],
    header: &HeaderInfo,
) -> Result<Vec<u32>, MldictError> {
    let entry_count = header.entry_count as usize;
    let mut offsets = Vec::with_capacity(entry_count.min(MAX_ENTRIES));
    let mut position = 0usize;
    let mut sense_total = 0usize;
    let mut coverage = Coverage::default();

    for _ in 0..entry_count {
        let offset = u32::try_from(position).map_err(|_| MldictError::TooLarge {
            what: "body offset",
            size: position as u64,
            limit: u64::from(u32::MAX),
        })?;
        offsets.push(offset);
        let _zh = read_str_slice(body, &mut position, "zh", MAX_ZH_BYTES, true)?;
        let sense_count = read_u32(body, &mut position)? as usize;
        if sense_count == 0 {
            return Err(MldictError::EmptySense);
        }
        if sense_count > MAX_SENSES {
            return Err(MldictError::TooLarge {
                what: "sense count",
                size: sense_count as u64,
                limit: MAX_SENSES as u64,
            });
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

        let mut has_wubi = false;
        let mut has_pinyin = false;
        let mut has_frequency = false;
        let mut has_pos = false;
        let mut has_ipa = false;
        let mut has_example = false;
        for _ in 0..sense_count {
            let _en = read_str_slice(body, &mut position, "en", MAX_EN_BYTES, true)?;
            let pos = read_str_slice(body, &mut position, "pos", MAX_POS_BYTES, false)?;
            let pinyin =
                read_str_slice(body, &mut position, "pinyin", MAX_PINYIN_BYTES, false)?;
            let wubi = read_str_slice(body, &mut position, "wubi", MAX_WUBI_BYTES, false)?;
            if !wubi.is_empty() && !valid_wubi(wubi) {
                return Err(MldictError::InvalidWubi);
            }
            let frequency = read_u32(body, &mut position)?;
            let ipa = read_str_slice(body, &mut position, "ipa", MAX_IPA_BYTES, false)?;
            let example =
                read_str_slice(body, &mut position, "example", MAX_EXAMPLE_BYTES, false)?;
            has_wubi |= !wubi.is_empty();
            has_pinyin |= !pinyin.is_empty();
            has_frequency |= frequency != FREQUENCY_NONE;
            has_pos |= !pos.is_empty();
            has_ipa |= !ipa.is_empty();
            has_example |= !example.is_empty();
        }
        coverage.with_wubi += u64::from(has_wubi);
        coverage.with_pinyin += u64::from(has_pinyin);
        coverage.with_frequency += u64::from(has_frequency);
        coverage.with_pos += u64::from(has_pos);
        coverage.with_ipa += u64::from(has_ipa);
        coverage.with_examples += u64::from(has_example);
    }

    if position != body.len() {
        return Err(MldictError::BadBody("trailing bytes"));
    }
    if sense_total as u64 != header.sense_count {
        return Err(MldictError::CountMismatch {
            what: "sense count",
            declared: header.sense_count,
            actual: sense_total as u64,
        });
    }
    if coverage != header.coverage {
        return Err(MldictError::CoverageMismatch);
    }
    Ok(offsets)
}

/// Read the headword at an offset previously returned by [`scan_body`].
pub(crate) fn body_headword<'a>(
    body: &'a [u8],
    offset: usize,
) -> Result<&'a str, MldictError> {
    let mut position = offset;
    read_str_slice(body, &mut position, "zh", MAX_ZH_BYTES, true)
}

pub(crate) fn parse_metadata(text: &str) -> Result<Metadata, MldictError> {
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

fn read_str_slice<'a>(
    raw: &'a [u8],
    position: &mut usize,
    field: &'static str,
    max: usize,
    required: bool,
) -> Result<&'a str, MldictError> {
    let len = read_u32(raw, position)? as usize;
    if len > max {
        return Err(MldictError::TooLarge {
            what: field,
            size: len as u64,
            limit: max as u64,
        });
    }
    let start = *position;
    let end = start
        .checked_add(len)
        .ok_or(MldictError::Truncated { what: field })?;
    if end > raw.len() {
        return Err(MldictError::Truncated { what: field });
    }
    let value = std::str::from_utf8(&raw[start..end])
        .map_err(|_| MldictError::InvalidText { field })?;
    *position = end;
    if required {
        required_text(value, field, max)?;
    } else {
        optional_text(value, field, max)?;
    }
    Ok(value)
}

fn read_string(
    raw: &[u8],
    position: &mut usize,
    field: &'static str,
    max: usize,
    required: bool,
) -> Result<String, MldictError> {
    Ok(read_str_slice(raw, position, field, max, required)?.to_string())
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

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Validate the fixed v1 header and its size/offset invariants. This performs
/// no hashing and no body decoding, so it can run directly on a memory map.
pub(crate) fn parse_header(raw: &[u8], actual_len: u64) -> Result<HeaderInfo, MldictError> {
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
    let metadata_hash = read_u64_at(raw, OFF_METADATA_HASH)?;
    let body_hash = read_u64_at(raw, OFF_BODY_HASH)?;
    let coverage = Coverage {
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
    if actual_len > MAX_FILE_BYTES {
        return Err(MldictError::TooLarge {
            what: "file",
            size: actual_len,
            limit: MAX_FILE_BYTES,
        });
    }
    if file_len > actual_len {
        return Err(MldictError::Truncated { what: "file" });
    }
    if file_len != actual_len {
        return Err(MldictError::SizeMismatch {
            declared: file_len,
            actual: actual_len,
        });
    }
    let expected_body_offset = HEADER_SIZE as u64 + metadata_len;
    if body_offset != expected_body_offset {
        return Err(MldictError::BadHeader("body offset"));
    }
    let declared_end = body_offset
        .checked_add(body_len)
        .ok_or(MldictError::BadHeader("section lengths"))?;
    if file_len != declared_end {
        return Err(MldictError::BadHeader("section lengths"));
    }

    Ok(HeaderInfo {
        entry_count,
        sense_count,
        metadata_len,
        body_len,
        body_offset,
        metadata_hash,
        body_hash,
        coverage,
    })
}

pub(crate) fn read_file_limited(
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

/// Write UTF-8 text to a new file. Never overwrites an existing path.
pub fn write_text_new(path: impl AsRef<Path>, text: &str) -> Result<(), MldictError> {
    write_new_bytes(path.as_ref(), text.as_bytes())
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
    Csv {
        line: usize,
        reason: String,
    },
    Txt {
        line: usize,
        reason: String,
    },
    Rime {
        line: usize,
        reason: String,
    },
    Cedict {
        line: usize,
        reason: String,
    },
    RimeNoMatch {
        skipped: usize,
    },
    UnsupportedFormat {
        format: &'static str,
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
            MldictError::Csv { line, reason } => write!(f, "CSV line {line}: {reason}"),
            MldictError::Txt { line, reason } => write!(f, "TXT line {line}: {reason}"),
            MldictError::Rime { line, reason } => write!(f, "Rime line {line}: {reason}"),
            MldictError::Cedict { line, reason } => write!(f, "CEDICT line {line}: {reason}"),
            MldictError::RimeNoMatch { skipped } => write!(
                f,
                "Rime input has no headword with English in the bilingual list ({skipped} skipped); \
                 provide a bilingual word list matched by exact Chinese"
            ),
            MldictError::UnsupportedFormat { format } => {
                write!(f, "unsupported input format: {format}")
            }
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

    const SAMPLE_CSV: &str = "zh,en,pos,pinyin,wubi,frequency,ipa,example\n\
词典,\"dictionary, abridged\",n,ci dian,ynya,1200,,\"A \"\"dictionary\"\" lists words.\"\n\
学习,study,v,xue xi,ipnu,900,,We study offline.\n";

    const SAMPLE_TXT: &str = "# hand-written TXT\n\
词典\tdictionary\n\
学习\tstudy\txue xi\tipnu\t900\n\
\n";

    const RIME_BILINGUAL_TSV: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\t\t\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\t\t\t\tWe study offline.\n";

    const RIME_WUBI: &str = "# comment\n---\n\
name: wubi86\n\
version: \"0.1\"\n\
sort: by_weight\n\
columns:\n  - text\n  - code\n  - weight\n\
import_tables:\n  - ../never-read\n\
...\n\
词典\tynma\t1200\n\
学习\tipnu\t900\n\
未收录\tabcd\t10\n";

    fn sample_bilingual() -> Dictionary {
        Dictionary::from_tsv_bytes(RIME_BILINGUAL_TSV.as_bytes(), sample_metadata())
            .expect("bilingual TSV parses")
    }

    #[test]
    fn csv_parses_quotes_bom_crlf_and_roundtrips() {
        let csv = format!("\u{feff}{}", SAMPLE_CSV.replace('\n', "\r\n"));
        let dictionary = Dictionary::from_csv_bytes(csv.as_bytes(), sample_metadata())
            .expect("CSV parses");
        assert_eq!(dictionary.entry_count(), 2);
        assert_eq!(dictionary.sense_count(), 2);
        let entry = dictionary.query_exact("词典").expect("headword");
        assert_eq!(entry.senses[0].en, "dictionary, abridged");
        assert_eq!(entry.senses[0].example, "A \"dictionary\" lists words.");

        let exported = dictionary.to_csv();
        let reparsed = Dictionary::from_csv_bytes(exported.as_bytes(), sample_metadata())
            .expect("exported CSV parses");
        assert_eq!(reparsed.to_tsv(), dictionary.to_tsv());
        assert!(exported.contains("\"dictionary, abridged\""));
        assert!(exported.contains("\"A \"\"dictionary\"\" lists words.\""));
    }

    #[test]
    fn csv_rejects_malformed_rows_with_record_line() {
        let bad_columns = format!("{CSV_HEADER}\n词典,dictionary\n");
        match Dictionary::from_csv_bytes(bad_columns.as_bytes(), sample_metadata()).unwrap_err() {
            MldictError::Csv { line, reason } => {
                assert_eq!(line, 2);
                assert!(reason.contains("expected 8 columns"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let unterminated = format!("{CSV_HEADER}\n词典,\"dictionary\n");
        match Dictionary::from_csv_bytes(unterminated.as_bytes(), sample_metadata()).unwrap_err() {
            MldictError::Csv { line, reason } => {
                assert_eq!(line, 2);
                assert!(reason.contains("unterminated"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let multiline = format!("{CSV_HEADER}\n词典,\"line one\nline two\",,,,,,\n");
        match Dictionary::from_csv_bytes(multiline.as_bytes(), sample_metadata()).unwrap_err() {
            MldictError::Csv { line, reason } => {
                assert_eq!(line, 2);
                assert!(reason.contains("control"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let bad_frequency = format!("{CSV_HEADER}\n词典,dictionary,n,xue xi,ipnu,many,,\n");
        assert!(matches!(
            Dictionary::from_csv_bytes(bad_frequency.as_bytes(), sample_metadata()).unwrap_err(),
            MldictError::Csv { line: 2, .. }
        ));

        let bad_header = format!("zh,en\n词典,dictionary\n");
        match Dictionary::from_csv_bytes(bad_header.as_bytes(), sample_metadata()).unwrap_err() {
            MldictError::Csv { line, reason } => {
                assert_eq!(line, 1);
                assert!(reason.contains("header"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn txt_parses_comments_optional_columns_and_roundtrips() {
        let txt = format!("\u{feff}{}", SAMPLE_TXT.replace('\n', "\r\n"));
        let dictionary =
            Dictionary::from_txt_bytes(txt.as_bytes(), sample_metadata()).expect("TXT parses");
        assert_eq!(dictionary.entry_count(), 2);
        let study = dictionary.query_exact("学习").expect("headword");
        assert_eq!(study.senses[0].pinyin, "xue xi");
        assert_eq!(study.senses[0].wubi, "ipnu");
        assert_eq!(study.senses[0].frequency, Some(900));
        assert!(study.senses[0].pos.is_empty());
        assert!(dictionary.query_exact("# hand-written TXT").is_none());

        let exported = dictionary.to_txt();
        assert_eq!(
            exported,
            "词典\tdictionary\t\t\t\n学习\tstudy\txue xi\tipnu\t900\n"
        );
        let reparsed = Dictionary::from_txt_bytes(exported.as_bytes(), sample_metadata())
            .expect("exported TXT parses");
        assert_eq!(reparsed.to_txt(), exported);
    }

    #[test]
    fn txt_rejects_bad_column_counts_and_frequency() {
        match Dictionary::from_txt_bytes(
            "词典\n".as_bytes(),
            sample_metadata(),
        )
        .unwrap_err()
        {
            MldictError::Txt { line, reason } => {
                assert_eq!(line, 1);
                assert!(reason.contains("2 to 5"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(matches!(
            Dictionary::from_txt_bytes(
                "# comment\n词典\tdictionary\tn\tci dian\tynya\t1\textra\n".as_bytes(),
                sample_metadata()
            )
            .unwrap_err(),
            MldictError::Txt { line: 2, .. }
        ));
        assert!(matches!(
            Dictionary::from_txt_bytes(
                "词典\tdictionary\t\t\tnope\n".as_bytes(),
                sample_metadata()
            )
            .unwrap_err(),
            MldictError::Txt { line: 1, .. }
        ));
    }

    #[test]
    fn rime_imports_wubi_code_and_weight_through_bilingual_match() {
        let bilingual = sample_bilingual();
        let build = Dictionary::from_rime_bytes(
            RIME_WUBI.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .expect("Rime import succeeds");
        assert_eq!(build.report.data_rows, 3);
        assert_eq!(build.report.matched_headwords, 2);
        assert_eq!(build.report.skipped_no_english, 1);
        assert!(build.report.ignored_import_tables);
        assert_eq!(build.report.samples, vec!["未收录".to_string()]);

        let dictionary = build.dictionary;
        assert_eq!(dictionary.entry_count(), 2);
        let entry = dictionary.query_exact("词典").expect("matched headword");
        assert_eq!(entry.senses[0].wubi, "ynma");
        assert_eq!(entry.senses[0].frequency, Some(1200));
        assert_eq!(entry.senses[0].en, "dictionary");
        assert_eq!(entry.senses[0].pos, "n");
        assert_eq!(entry.senses[0].example, "A dictionary lists words.");
        assert!(dictionary.query_exact("未收录").is_none());
    }

    #[test]
    fn rime_pinyin_code_and_duplicate_rows() {
        let bilingual = Dictionary::from_txt_bytes(
            "词典\tdictionary\n".as_bytes(),
            sample_metadata(),
        )
        .expect("TXT bilingual parses");
        let rime = "---\n\
columns: [text, code, weight]\n\
...\n\
词典\tci dian\t1200\n\
词典\tci dian\t1200\n";
        let build = Dictionary::from_rime_bytes(
            rime.as_bytes(),
            sample_metadata(),
            RimeCode::Pinyin,
            bilingual.entries(),
        )
        .expect("Rime pinyin import succeeds");
        assert_eq!(build.report.matched_headwords, 1);
        assert_eq!(build.report.skipped_duplicate_headwords, 1);
        let sense = &build.dictionary.query_exact("词典").unwrap().senses[0];
        assert_eq!(sense.pinyin, "ci dian");
        assert!(sense.wubi.is_empty());
        assert_eq!(sense.frequency, Some(1200));
    }

    #[test]
    fn rime_never_follows_import_tables_or_executes_yaml() {
        let rime = "---\n\
name: never-read\n\
columns:\n  - text\n  - code\n\
import_tables:\n  - ../does-not-exist\n\
...\n\
词典\tynma\n";
        let bilingual = sample_bilingual();
        let build = Dictionary::from_rime_bytes(
            rime.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .expect("missing import_tables is not an error");
        assert!(build.report.ignored_import_tables);
        assert_eq!(build.report.matched_headwords, 1);
        assert_eq!(build.report.data_rows, 1);
    }

    #[test]
    fn rime_rejects_bad_headers_and_rows_with_line_numbers() {
        let bilingual = sample_bilingual();
        let missing_columns = "---\nname: x\n...\n词典\tynma\t1\n";
        match Dictionary::from_rime_bytes(
            missing_columns.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .unwrap_err()
        {
            MldictError::Rime { line, reason } => {
                assert_eq!(line, 1);
                assert!(reason.contains("columns"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let unknown_column = "---\ncolumns:\n  - text\n  - code\n  - tone\n...\n词典\tynma\t1\n";
        match Dictionary::from_rime_bytes(
            unknown_column.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .unwrap_err()
        {
            MldictError::Rime { line, reason } => {
                assert_eq!(line, 5);
                assert!(reason.contains("unsupported column"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let bad_weight = "---\ncolumns: [text, code, weight]\n...\n词典\tynma\tmany\n";
        match Dictionary::from_rime_bytes(
            bad_weight.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .unwrap_err()
        {
            MldictError::Rime { line, reason } => {
                assert_eq!(line, 4);
                assert!(reason.contains("weight"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let bad_columns = "---\ncolumns: [text, code]\n...\n词典\tynma\textra\n";
        match Dictionary::from_rime_bytes(
            bad_columns.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .unwrap_err()
        {
            MldictError::Rime { line, reason } => {
                assert_eq!(line, 4);
                assert!(reason.contains("expected 2 columns"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let bad_code = "---\ncolumns: [text, code]\n...\n词典\tzzzzz\n";
        match Dictionary::from_rime_bytes(
            bad_code.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .unwrap_err()
        {
            MldictError::Rime { line, reason } => {
                assert_eq!(line, 4);
                assert!(reason.contains("wubi code"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        let no_terminator = "---\ncolumns: [text, code]\n词典\tynma\n";
        assert!(matches!(
            Dictionary::from_rime_bytes(
                no_terminator.as_bytes(),
                sample_metadata(),
                RimeCode::Wubi,
                bilingual.entries()
            )
            .unwrap_err(),
            MldictError::Rime { .. }
        ));
    }

    #[test]
    fn rime_without_bilingual_match_is_reported_not_invented() {
        let error = Dictionary::from_rime_bytes(
            RIME_WUBI.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            error,
            MldictError::RimeNoMatch { skipped: 3 }
        ));
        assert!(error.to_string().contains("no headword with English"));
    }

    #[test]
    fn yaml_projection_keeps_only_wubi_code_and_word() {
        let tsv = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
工 作\twork\tn\t\tgong\t10\t\t\n\
工作\twork\tn\t\tgong\t9\t\t\n";
        let dictionary =
            Dictionary::from_tsv_bytes(tsv.as_bytes(), sample_metadata()).expect("TSV parses");
        let (yaml, report) = dictionary.to_table_yaml();
        assert_eq!(report.exported_rows, 2);
        assert!(yaml.contains("gong: [\"工 作\", 工作]"), "{yaml}");
        let lex = crate::Lexicon::from_yaml(&yaml).expect("projected table parses");
        let words: Vec<String> = lex
            .lookup_exact("gong")
            .into_iter()
            .map(|candidate| candidate.word)
            .collect();
        assert_eq!(words, vec!["工 作", "工作"]);
    }

    #[test]
    fn yaml_projection_counts_missing_codes() {
        let dictionary = sample_dictionary();
        let (yaml, report) = dictionary.to_table_yaml();
        assert_eq!(report.exported_rows, 2);
        assert_eq!(report.skipped_missing_code, 0);
        assert!(yaml.contains("ynya: [词典]"), "{yaml}");
        assert!(yaml.contains("ipnu: [学习]"), "{yaml}");

        let no_codes = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\t\t\t\t\t\n";
        let dictionary =
            Dictionary::from_tsv_bytes(no_codes.as_bytes(), sample_metadata()).expect("TSV parses");
        let (_, report) = dictionary.to_table_yaml();
        assert_eq!(report.exported_rows, 0);
        assert_eq!(report.skipped_missing_code, 1);
    }

    #[test]
    fn rime_projection_roundtrips_through_bilingual_fill() {
        let dictionary = sample_dictionary();
        let (rime, report) = dictionary.to_rime(RimeCode::Wubi, "mldict-test");
        assert_eq!(report.exported_rows, 2);
        assert!(!rime.contains("import_tables"));
        assert!(rime.contains("name: mldict-test"));
        assert!(rime.contains("columns:\n  - text\n  - code\n  - weight"));
        assert!(rime.contains("词典\tynya\t1200"));

        let bilingual = sample_bilingual();
        let build = Dictionary::from_rime_bytes(
            rime.as_bytes(),
            sample_metadata(),
            RimeCode::Wubi,
            bilingual.entries(),
        )
        .expect("exported Rime imports again");
        assert_eq!(build.report.matched_headwords, 2);
        let entry = build.dictionary.query_exact("词典").expect("headword");
        assert_eq!(entry.senses[0].wubi, "ynya");
        assert_eq!(entry.senses[0].frequency, Some(1200));
    }

    #[test]
    fn rime_projection_reports_missing_and_duplicate_codes() {
        let tsv = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\t\t\t7\t\t\n\
词典\tword list\tn\t\t\t\t\t\n";
        let dictionary =
            Dictionary::from_tsv_bytes(tsv.as_bytes(), sample_metadata()).expect("TSV parses");
        let (rime, report) = dictionary.to_rime(RimeCode::Wubi, "mldict");
        assert_eq!(report.exported_rows, 0);
        assert_eq!(report.skipped_missing_code, 2);
        assert!(!rime.contains("词典\t"));
        assert!(rime.ends_with("...\n"), "{rime}");
    }

    const CEDICT_V1: &str = "\u{feff}# CC-CEDICT (synthetic)\n\
#! version=1\n\
#! subversion=0\n\
#! entries=3\n\
#! date=2024-01-01\n\
詞 词 [ci2] /word; term/vocabulary/\n\
詞 词 [[ci2]] /phrase/\n\
詞典 词典 [ci2 dian3] /dictionary/\n";

    #[test]
    fn cedict_v1_groups_by_simplified_and_keeps_each_slash_sense() {
        let build = Dictionary::from_cedict_bytes(CEDICT_V1.as_bytes(), sample_metadata())
            .expect("CC-CEDICT V1 parses");
        let report = &build.report;
        assert_eq!(report.version, Some(1));
        assert_eq!(report.subversion, Some(0));
        assert_eq!(report.declared_entries, Some(3));
        assert_eq!(report.date.as_deref(), Some("2024-01-01"));
        assert_eq!(report.data_rows, 3);
        assert_eq!(report.entries, 2);
        assert_eq!(report.senses, 4);

        let dictionary = &build.dictionary;
        assert_eq!(dictionary.metadata(), &sample_metadata());
        let entry = dictionary.query_exact("词").expect("simplified headword");
        let english: Vec<&str> = entry.senses.iter().map(|sense| sense.en.as_str()).collect();
        assert_eq!(english, ["word; term", "vocabulary", "phrase"]);
        assert!(entry.senses.iter().all(|sense| sense.pinyin == "ci2"));
        assert!(entry.senses.iter().all(|sense| {
            sense.pos.is_empty()
                && sense.wubi.is_empty()
                && sense.frequency.is_none()
                && sense.ipa.is_empty()
                && sense.example.is_empty()
        }));
        assert!(dictionary.query_exact("詞").is_none());
        let second = dictionary.query_exact("词典").expect("second headword");
        assert_eq!(second.senses[0].pinyin, "ci2 dian3");
        assert_eq!(second.senses[0].en, "dictionary");
        assert_eq!(
            dictionary.coverage(),
            Coverage {
                with_pinyin: 2,
                ..Coverage::default()
            }
        );

        let bytes = dictionary.to_bytes().expect("serialize");
        let reparsed = Dictionary::from_bytes(&bytes).expect("binary roundtrip");
        assert_eq!(reparsed.entry_count(), 2);
        assert_eq!(reparsed.query_exact("词").unwrap().senses[1].en, "vocabulary");
    }

    #[test]
    fn cedict_v2_accepts_a_single_headword_column() {
        let text = "#! version=2\n词典 [ci2 dian3] /dictionary/\n";
        let build = Dictionary::from_cedict_bytes(text.as_bytes(), sample_metadata())
            .expect("CC-CEDICT V2 parses");
        assert_eq!(build.report.version, Some(2));
        assert_eq!(build.report.subversion, None);
        assert_eq!(build.report.declared_entries, None);
        assert_eq!(build.report.date, None);
        let entry = build.dictionary.query_exact("词典").expect("headword");
        assert_eq!(entry.senses[0].pinyin, "ci2 dian3");
        assert_eq!(entry.senses[0].en, "dictionary");
        assert!(entry.senses[0].pos.is_empty());
    }

    #[test]
    fn cedict_reports_malformed_lines_with_numbers() {
        let cases = [
            ("#! version=1\n词典 /dictionary/\n", 2, "missing `[pinyin]`"),
            ("词典 [ci2]\n", 1, "expected `/sense/`"),
            ("词典 [ci2] /unterminated\n", 1, "must end with"),
            ("词典 [ci2] //\n", 1, "empty definition"),
            ("词典 [ci2] /a//\n", 1, "empty definition"),
            ("词典 [ci2] /a/ /b/\n", 1, "empty definition"),
            (
                "词典 词典 extra [ci2] /x/\n",
                1,
                "headword columns",
            ),
            ("词典 [] /x/\n", 1, "empty pinyin"),
        ];
        for (text, expected_line, needle) in cases {
            match Dictionary::from_cedict_bytes(text.as_bytes(), sample_metadata()).unwrap_err() {
                MldictError::Cedict { line, reason } => {
                    assert_eq!(line, expected_line, "{text}");
                    assert!(reason.contains(needle), "{text}: {reason}");
                }
                other => panic!("{text}: unexpected error {other}"),
            }
        }
    }

    #[test]
    fn cedict_rejects_unknown_version_and_bad_header_counts() {
        match Dictionary::from_cedict_bytes(
            "#! version=3\n词典 [ci2] /x/\n".as_bytes(),
            sample_metadata(),
        )
        .unwrap_err()
        {
            MldictError::Cedict { line, reason } => {
                assert_eq!(line, 1);
                assert!(reason.contains("unsupported version 3"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        match Dictionary::from_cedict_bytes(
            "#! version=1\n#! entries=many\n词典 [ci2] /x/\n".as_bytes(),
            sample_metadata(),
        )
        .unwrap_err()
        {
            MldictError::Cedict { line, reason } => {
                assert_eq!(line, 2);
                assert!(reason.contains("entries must be an integer"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        match Dictionary::from_cedict_bytes(
            "#! subversion=?\n词典 [ci2] /x/\n".as_bytes(),
            sample_metadata(),
        )
        .unwrap_err()
        {
            MldictError::Cedict { line, reason } => {
                assert_eq!(line, 1);
                assert!(reason.contains("subversion must be an integer"), "{reason}");
            }
            other => panic!("unexpected error: {other}"),
        }

        assert!(matches!(
            Dictionary::from_cedict_bytes(b"# comment only\n", sample_metadata()).unwrap_err(),
            MldictError::EmptyDictionary
        ));
    }

    #[test]
    fn cedict_rejects_non_utf8_and_files_over_the_limit() {
        let error = Dictionary::from_cedict_bytes(b"#\xff\n", sample_metadata()).unwrap_err();
        assert!(matches!(
            error,
            MldictError::InvalidText {
                field: "CC-CEDICT input (not UTF-8)"
            }
        ));

        let dir = test_dir();
        fs::create_dir_all(&dir).expect("create test dir");
        let path = dir.join(format!("cedict-too-large-{}.u8", std::process::id()));
        let _ = fs::remove_file(&path);
        let file = File::create(&path).expect("create sparse file");
        file.set_len(MAX_TSV_BYTES as u64 + 1)
            .expect("extend sparse file");
        drop(file);
        match Dictionary::from_cedict_file(&path, sample_metadata()).unwrap_err() {
            MldictError::TooLarge { what, limit, .. } => {
                assert_eq!(what, "CC-CEDICT input");
                assert_eq!(limit, MAX_TSV_BYTES as u64);
            }
            other => panic!("unexpected error: {other}"),
        }
        fs::remove_file(&path).expect("cleanup");
    }
}
