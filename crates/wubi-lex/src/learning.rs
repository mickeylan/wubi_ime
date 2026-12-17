//! Local learning records for P6: seen words, favorites and explicit mastery.
//!
//! The store is deliberately path-injected. This module never chooses an
//! `%APPDATA%` location, never reads window titles or file paths, never talks
//! to the network and never records while the caller passes `enabled = false`.
//!
//! Only a word, first/last exposure time (epoch seconds), exposure count, the
//! last source type, the last coarse application category, a favorite flag and
//! an explicit mastered flag are kept. Exposure count never implies mastery;
//! only [`LearningStore::set_mastered`] changes that flag.
//!
//! The state file is a small hand-written JSON document with a stable key
//! order. Writes are atomic (sibling temp file + rename) and keep the previous
//! valid revision at `<path>.bak`. [`LearningStore::load_or_recover`] repairs a
//! corrupt main file from a valid backup; if no valid backup exists it reports
//! an error and leaves the corrupt file untouched.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Hard upper bound on distinct stored words.
pub const MAX_WORDS: usize = 20_000;
/// Hard upper bound on one word, in Unicode scalar values.
pub const MAX_WORD_CHARS: usize = 64;
/// Human-readable TSV header used by [`LearningStore::export_tsv`].
pub const EXPORT_HEADER: &str =
    "word\tfirst_seen_utc\tlast_seen_utc\texposures\tfavorite\tmastered\tsource";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Where a word was observed. Only the enum survives, never the surrounding
/// text or the application identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceType {
    Lookup,
    Candidate,
    Gloss,
    Favorite,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceType::Lookup => "lookup",
            SourceType::Candidate => "candidate",
            SourceType::Gloss => "gloss",
            SourceType::Favorite => "favorite",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "lookup" => Some(SourceType::Lookup),
            "candidate" => Some(SourceType::Candidate),
            "gloss" => Some(SourceType::Gloss),
            "favorite" => Some(SourceType::Favorite),
            _ => None,
        }
    }
}

/// Coarse application category. `Excluded` is accepted as an input signal and
/// rejected by [`LearningStore::record`]; it is never persisted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppCategory {
    #[default]
    Unknown,
    Office,
    Browser,
    Chat,
    Editor,
    Game,
    Other,
    Excluded,
}

impl AppCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            AppCategory::Unknown => "unknown",
            AppCategory::Office => "office",
            AppCategory::Browser => "browser",
            AppCategory::Chat => "chat",
            AppCategory::Editor => "editor",
            AppCategory::Game => "game",
            AppCategory::Other => "other",
            AppCategory::Excluded => "excluded",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "unknown" => Some(AppCategory::Unknown),
            "office" => Some(AppCategory::Office),
            "browser" => Some(AppCategory::Browser),
            "chat" => Some(AppCategory::Chat),
            "editor" => Some(AppCategory::Editor),
            "game" => Some(AppCategory::Game),
            "other" => Some(AppCategory::Other),
            "excluded" => Some(AppCategory::Excluded),
            _ => None,
        }
    }
}

/// Normalize a process basename for coarse application matching. A full path
/// is reduced to its final component, an `.exe` suffix is dropped and ASCII
/// letters are lowercased. Control characters, whitespace and empty names are
/// rejected; no window title or command line is accepted or stored.
pub fn normalize_app_name(raw: &str) -> Option<String> {
    let base = raw.trim().rsplit(['\\', '/']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control() && !ch.is_whitespace())
        .collect();
    let lower = cleaned.to_ascii_lowercase();
    let lower = lower.strip_suffix(".exe").unwrap_or(&lower);
    if lower.is_empty() || lower.chars().count() > 64 {
        None
    } else {
        Some(lower.to_string())
    }
}

/// Normalize a user-edited exclusion list to comma-separated process names.
/// Duplicates and invalid fragments are dropped without guessing.
pub fn normalize_excluded_apps(raw: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    for part in raw.split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace()) {
        if let Some(name) = normalize_app_name(part) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names.join(",")
}

/// True when `process_name` is in the normalized exclusion list.
pub fn is_excluded_app(process_name: &str, excluded: &str) -> bool {
    let Some(name) = normalize_app_name(process_name) else {
        return false;
    };
    normalize_excluded_apps(excluded)
        .split(',')
        .any(|item| !item.is_empty() && item == name)
}

/// Map a process basename to a coarse category. Only the category is stored;
/// the process name itself is never persisted in the learning file.
pub fn classify_app(process_name: &str) -> AppCategory {
    let Some(name) = normalize_app_name(process_name) else {
        return AppCategory::Unknown;
    };
    const OFFICE: &[&str] = &[
        "winword", "excel", "powerpnt", "outlook", "msaccess", "onenote", "wps", "et",
        "wpp", "kingsoft",
    ];
    const BROWSER: &[&str] = &[
        "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc", "iexplore",
        "360se", "360chrome", "sogouexplorer",
    ];
    const CHAT: &[&str] = &[
        "wechat", "weixin", "qq", "qqnt", "tim", "telegram", "discord", "slack",
        "dingtalk", "feishu", "lark", "whatsapp", "line",
    ];
    const EDITOR: &[&str] = &[
        "code", "code-insiders", "cursor", "devenv", "idea64", "pycharm64", "webstorm64",
        "clion64", "goland64", "rider64", "sublime_text", "notepad", "notepad++", "vim",
        "nvim", "emacs", "windowsterminal", "powershell", "pwsh", "cmd",
    ];
    const GAME: &[&str] = &[
        "steam", "steamwebhelper", "epicgameslauncher", "wegame", "battle.net",
        "leagueclient", "dota2", "cs2", "valorant", "genshinimpact",
    ];
    let table = if OFFICE.contains(&name.as_str()) {
        AppCategory::Office
    } else if BROWSER.contains(&name.as_str()) {
        AppCategory::Browser
    } else if CHAT.contains(&name.as_str()) {
        AppCategory::Chat
    } else if EDITOR.contains(&name.as_str()) {
        AppCategory::Editor
    } else if GAME.contains(&name.as_str()) {
        AppCategory::Game
    } else {
        AppCategory::Other
    };
    table
}

/// One persisted word. Times are epoch seconds supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearningEntry {
    pub word: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub count: u32,
    pub last_source: SourceType,
    pub last_app: AppCategory,
    pub favorite: bool,
    pub mastered: bool,
}

impl LearningEntry {
    /// Stable, escaped TSV row used by the export command.
    pub fn export_row(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            escape_tsv_field(&self.word),
            format_utc(self.first_seen),
            format_utc(self.last_seen),
            self.count,
            yes_no(self.favorite),
            yes_no(self.mastered),
            self.last_source.as_str()
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LearningData {
    words: BTreeMap<String, LearningEntry>,
}

impl LearningData {
    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn get(&self, word: &str) -> Option<&LearningEntry> {
        self.words.get(word)
    }

    pub fn entries(&self) -> impl Iterator<Item = &LearningEntry> + '_ {
        self.words.values()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LearningStats {
    pub words: usize,
    pub exposures: u64,
    pub favorites: usize,
    pub mastered: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Recent,
    Count,
    Word,
}

impl SortOrder {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "recent" => Some(SortOrder::Recent),
            "count" => Some(SortOrder::Count),
            "word" => Some(SortOrder::Word),
            _ => None,
        }
    }
}

/// Input for one record attempt. `enabled = false` is the default-facing,
/// privacy-preserving path: nothing is read or written.
#[derive(Clone, Copy, Debug)]
pub struct RecordRequest<'a> {
    pub word: &'a str,
    pub source: SourceType,
    pub app: AppCategory,
    pub now: i64,
    pub enabled: bool,
    pub password: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    Disabled,
    SkippedPassword,
    SkippedExcluded,
    Recorded {
        word: String,
        count: u32,
        new: bool,
    },
}

#[derive(Debug)]
pub enum LearningError {
    LimitReached {
        max: usize,
    },
    InvalidWord(String),
    NotFound(String),
    Corrupt {
        path: PathBuf,
        detail: String,
    },
    Io(io::Error),
}

impl fmt::Display for LearningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LearningError::LimitReached { max } => {
                write!(f, "learning word limit reached ({max} words)")
            }
            LearningError::InvalidWord(detail) => write!(f, "invalid word: {detail}"),
            LearningError::NotFound(word) => write!(f, "no learning record for {word:?}"),
            LearningError::Corrupt { path, detail } => {
                write!(f, "corrupt learning state at {}: {detail}", path.display())
            }
            LearningError::Io(error) => write!(f, "I/O error: {error}"),
        }
    }
}

impl std::error::Error for LearningError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LearningError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for LearningError {
    fn from(error: io::Error) -> Self {
        LearningError::Io(error)
    }
}

/// Path-injected local learning store.
#[derive(Clone, Debug)]
pub struct LearningStore {
    path: PathBuf,
}

impl LearningStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn backup_path(&self) -> PathBuf {
        sibling(&self.path, ".bak")
    }

    /// Load the main state. A missing main file is an empty store (a lingering
    /// `.bak` is never resurrected, so an interrupted clear cannot undo itself).
    /// A corrupt main file is repaired from a valid `.bak`; otherwise an
    /// explicit error is returned and no file is modified.
    pub fn load_or_recover(&self) -> Result<LearningData, LearningError> {
        let main = match read_optional(&self.path)? {
            Some(bytes) => bytes,
            None => return Ok(LearningData::default()),
        };
        match decode(&main) {
            Ok(data) => Ok(data),
            Err(main_error) => {
                let backup_path = self.backup_path();
                let backup = match read_optional(&backup_path)? {
                    Some(bytes) => bytes,
                    None => {
                        return Err(LearningError::Corrupt {
                            path: self.path.clone(),
                            detail: format!(
                                "main file is invalid ({main_error}); no backup exists at {}",
                                backup_path.display()
                            ),
                        })
                    }
                };
                match decode(&backup) {
                    Ok(data) => {
                        atomic_write(&self.path, &backup)?;
                        Ok(data)
                    }
                    Err(backup_error) => Err(LearningError::Corrupt {
                        path: self.path.clone(),
                        detail: format!(
                            "main file is invalid ({main_error}); backup is also invalid ({backup_error})"
                        ),
                    }),
                }
            }
        }
    }

    /// Record one exposure. Disabled, password and excluded contexts are
    /// skipped without touching the store. A new word at [`MAX_WORDS`] returns
    /// [`LearningError::LimitReached`] without writing.
    pub fn record(&self, request: RecordRequest<'_>) -> Result<RecordOutcome, LearningError> {
        if !request.enabled {
            return Ok(RecordOutcome::Disabled);
        }
        if request.password {
            return Ok(RecordOutcome::SkippedPassword);
        }
        if request.app == AppCategory::Excluded {
            return Ok(RecordOutcome::SkippedExcluded);
        }
        let word = normalize_word(request.word)?;
        let mut data = self.load_or_recover()?;
        if let Some(entry) = data.words.get_mut(&word) {
            entry.count = entry.count.saturating_add(1);
            entry.last_seen = request.now;
            entry.last_source = request.source;
            entry.last_app = request.app;
            let count = entry.count;
            self.save(&data)?;
            return Ok(RecordOutcome::Recorded {
                word,
                count,
                new: false,
            });
        }
        if data.words.len() >= MAX_WORDS {
            return Err(LearningError::LimitReached { max: MAX_WORDS });
        }
        data.words.insert(
            word.clone(),
            LearningEntry {
                word: word.clone(),
                first_seen: request.now,
                last_seen: request.now,
                count: 1,
                last_source: request.source,
                last_app: request.app,
                favorite: false,
                mastered: false,
            },
        );
        self.save(&data)?;
        Ok(RecordOutcome::Recorded {
            word,
            count: 1,
            new: true,
        })
    }

    /// Set or toggle favorite. This is never inferred from exposure count.
    pub fn set_favorite(
        &self,
        word: &str,
        value: Option<bool>,
    ) -> Result<LearningEntry, LearningError> {
        let word = normalize_word(word)?;
        let mut data = self.load_or_recover()?;
        let entry = data
            .words
            .get_mut(&word)
            .ok_or_else(|| LearningError::NotFound(word.clone()))?;
        entry.favorite = value.unwrap_or(!entry.favorite);
        let result = entry.clone();
        self.save(&data)?;
        Ok(result)
    }

    /// Set or toggle explicit mastery. Exposure count is never consulted.
    pub fn set_mastered(
        &self,
        word: &str,
        value: Option<bool>,
    ) -> Result<LearningEntry, LearningError> {
        let word = normalize_word(word)?;
        let mut data = self.load_or_recover()?;
        let entry = data
            .words
            .get_mut(&word)
            .ok_or_else(|| LearningError::NotFound(word.clone()))?;
        entry.mastered = value.unwrap_or(!entry.mastered);
        let result = entry.clone();
        self.save(&data)?;
        Ok(result)
    }

    /// Search by substring (case-insensitive, empty = all) and sort.
    pub fn list(
        &self,
        query: &str,
        sort: SortOrder,
    ) -> Result<Vec<LearningEntry>, LearningError> {
        let data = self.load_or_recover()?;
        let needle = query.trim().to_lowercase();
        let mut entries: Vec<LearningEntry> = data
            .words
            .into_values()
            .filter(|entry| needle.is_empty() || entry.word.to_lowercase().contains(&needle))
            .collect();
        sort_entries(&mut entries, sort);
        Ok(entries)
    }

    /// Delete one word. Returns `false` when it was not present.
    pub fn delete(&self, word: &str) -> Result<bool, LearningError> {
        let word = normalize_word(word)?;
        let mut data = self.load_or_recover()?;
        if data.words.remove(&word).is_none() {
            return Ok(false);
        }
        self.save(&data)?;
        Ok(true)
    }

    /// Remove records whose last exposure is strictly before `cutoff`.
    pub fn clear_before(&self, cutoff: i64) -> Result<usize, LearningError> {
        let mut data = self.load_or_recover()?;
        let before = data.words.len();
        data.words.retain(|_, entry| entry.last_seen >= cutoff);
        let removed = before - data.words.len();
        if removed > 0 {
            self.save(&data)?;
        }
        Ok(removed)
    }

    /// Remove both the main state and its backup. Nothing is recreated.
    pub fn clear_all(&self) -> Result<(), LearningError> {
        remove_if_exists(&self.path)?;
        remove_if_exists(&self.backup_path())?;
        Ok(())
    }

    pub fn stats(&self) -> Result<LearningStats, LearningError> {
        let data = self.load_or_recover()?;
        let mut stats = LearningStats {
            words: data.words.len(),
            exposures: 0,
            favorites: 0,
            mastered: 0,
        };
        for entry in data.words.values() {
            stats.exposures += u64::from(entry.count);
            if entry.favorite {
                stats.favorites += 1;
            }
            if entry.mastered {
                stats.mastered += 1;
            }
        }
        Ok(stats)
    }

    /// Readable TSV: word, first/last UTC time, exposures, favorite, mastered,
    /// source. Application categories and any surrounding context are omitted.
    pub fn export_tsv(&self) -> Result<String, LearningError> {
        let data = self.load_or_recover()?;
        let mut out = String::from(EXPORT_HEADER);
        out.push('\n');
        for entry in data.words.values() {
            out.push_str(&entry.export_row());
            out.push('\n');
        }
        Ok(out)
    }

    fn save(&self, data: &LearningData) -> Result<(), LearningError> {
        let bytes = encode(data);
        // Preserve the previous valid revision. A corrupt main file is never
        // copied over a possibly valid backup.
        if let Some(current) = read_optional(&self.path)? {
            if decode(&current).is_ok() {
                atomic_write(&self.backup_path(), &current)?;
            }
        }
        atomic_write(&self.path, &bytes)?;
        Ok(())
    }
}

/// Clean a user-supplied word: strip control characters, trim edges, reject an
/// empty result and enforce [`MAX_WORD_CHARS`]. Backslashes and quotes are kept
/// and escaped by the JSON/TSV writers.
pub fn normalize_word(raw: &str) -> Result<String, LearningError> {
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err(LearningError::InvalidWord(
            "word is empty after removing control characters".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_WORD_CHARS {
        return Err(LearningError::InvalidWord(format!(
            "word exceeds {MAX_WORD_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Escape one TSV field so tabs, newlines, backslashes and Unicode line
/// separators cannot inject extra columns or lines.
pub fn escape_tsv_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            ch if ch.is_control() => {
                use fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out
}

/// Format epoch seconds as `YYYY-MM-DD HH:MM:SS UTC` without external crates.
pub fn format_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's days-from-civil inverse, valid for the full i64 range
    // used by the CLI.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { (mp + 3) as u32 } else { (mp - 9) as u32 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn sort_entries(entries: &mut [LearningEntry], sort: SortOrder) {
    entries.sort_by(|a, b| match sort {
        SortOrder::Recent => b
            .last_seen
            .cmp(&a.last_seen)
            .then_with(|| a.word.cmp(&b.word)),
        SortOrder::Count => b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)),
        SortOrder::Word => a.word.cmp(&b.word),
    });
}

fn encode(data: &LearningData) -> Vec<u8> {
    let mut out = String::new();
    out.push_str("{\n  \"version\": 1,\n  \"words\": [");
    if data.words.is_empty() {
        out.push_str("]\n}\n");
        return out.into_bytes();
    }
    out.push('\n');
    for (index, entry) in data.words.values().enumerate() {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str("    {\"word\":");
        out.push_str(&json_string(&entry.word));
        out.push_str(",\"first\":");
        out.push_str(&entry.first_seen.to_string());
        out.push_str(",\"last\":");
        out.push_str(&entry.last_seen.to_string());
        out.push_str(",\"count\":");
        out.push_str(&entry.count.to_string());
        out.push_str(",\"source\":");
        out.push_str(&json_string(entry.last_source.as_str()));
        out.push_str(",\"app\":");
        out.push_str(&json_string(entry.last_app.as_str()));
        out.push_str(",\"favorite\":");
        out.push_str(if entry.favorite { "true" } else { "false" });
        out.push_str(",\"mastered\":");
        out.push_str(if entry.mastered { "true" } else { "false" });
        out.push('}');
    }
    out.push_str("\n  ]\n}\n");
    out.into_bytes()
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if ch.is_control() => {
                use fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn decode(bytes: &[u8]) -> Result<LearningData, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "learning state is not valid UTF-8".to_string())?;
    let mut parser = JsonParser::new(text);
    parser.skip_ws();
    parser.expect(b'{')?;
    let mut version: Option<i64> = None;
    let mut entries: Option<Vec<LearningEntry>> = None;
    parser.skip_ws();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
    } else {
        loop {
            parser.skip_ws();
            let key = parser.parse_string()?;
            parser.skip_ws();
            parser.expect(b':')?;
            parser.skip_ws();
            match key.as_str() {
                "version" => {
                    if version.is_some() {
                        return Err("duplicate version field".to_string());
                    }
                    version = Some(parser.parse_i64()?);
                }
                "words" => {
                    if entries.is_some() {
                        return Err("duplicate words field".to_string());
                    }
                    entries = Some(parse_entries(&mut parser)?);
                }
                other => return Err(format!("unknown top-level field {other:?}")),
            }
            parser.skip_ws();
            match parser.next_byte() {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
    parser.skip_ws();
    if parser.pos != parser.text.len() {
        return Err("trailing data after learning state".to_string());
    }
    let version = version.ok_or_else(|| "missing version field".to_string())?;
    if version != 1 {
        return Err(format!("unsupported learning state version {version}"));
    }
    let entries = entries.ok_or_else(|| "missing words field".to_string())?;
    if entries.len() > MAX_WORDS {
        return Err(format!("more than {MAX_WORDS} words"));
    }
    let mut data = LearningData::default();
    for entry in entries {
        if data.words.insert(entry.word.clone(), entry).is_some() {
            return Err("duplicate word in learning state".to_string());
        }
    }
    Ok(data)
}

fn parse_entries(parser: &mut JsonParser<'_>) -> Result<Vec<LearningEntry>, String> {
    parser.expect(b'[')?;
    parser.skip_ws();
    let mut entries = Vec::new();
    if parser.peek() == Some(b']') {
        parser.pos += 1;
        return Ok(entries);
    }
    loop {
        parser.skip_ws();
        entries.push(parse_entry(parser)?);
        if entries.len() > MAX_WORDS {
            return Err(format!("more than {MAX_WORDS} words"));
        }
        parser.skip_ws();
        match parser.next_byte() {
            Some(b',') => continue,
            Some(b']') => break,
            _ => return Err("expected ',' or ']'".to_string()),
        }
    }
    Ok(entries)
}

fn parse_entry(parser: &mut JsonParser<'_>) -> Result<LearningEntry, String> {
    parser.expect(b'{')?;
    let mut word: Option<String> = None;
    let mut first: Option<i64> = None;
    let mut last: Option<i64> = None;
    let mut count: Option<i64> = None;
    let mut source: Option<SourceType> = None;
    let mut app: Option<AppCategory> = None;
    let mut favorite: Option<bool> = None;
    let mut mastered: Option<bool> = None;
    parser.skip_ws();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
    } else {
        loop {
            parser.skip_ws();
            let key = parser.parse_string()?;
            parser.skip_ws();
            parser.expect(b':')?;
            parser.skip_ws();
            match key.as_str() {
                "word" => {
                    if word.is_some() {
                        return Err("duplicate word field".to_string());
                    }
                    word = Some(parser.parse_string()?);
                }
                "first" => {
                    if first.is_some() {
                        return Err("duplicate first field".to_string());
                    }
                    first = Some(parser.parse_i64()?);
                }
                "last" => {
                    if last.is_some() {
                        return Err("duplicate last field".to_string());
                    }
                    last = Some(parser.parse_i64()?);
                }
                "count" => {
                    if count.is_some() {
                        return Err("duplicate count field".to_string());
                    }
                    count = Some(parser.parse_i64()?);
                }
                "source" => {
                    if source.is_some() {
                        return Err("duplicate source field".to_string());
                    }
                    let value = parser.parse_string()?;
                    source = Some(
                        SourceType::parse(&value)
                            .ok_or_else(|| format!("unknown source type {value:?}"))?,
                    );
                }
                "app" => {
                    if app.is_some() {
                        return Err("duplicate app field".to_string());
                    }
                    let value = parser.parse_string()?;
                    app = Some(
                        AppCategory::parse(&value)
                            .ok_or_else(|| format!("unknown application category {value:?}"))?,
                    );
                }
                "favorite" => {
                    if favorite.is_some() {
                        return Err("duplicate favorite field".to_string());
                    }
                    favorite = Some(parser.parse_bool()?);
                }
                "mastered" => {
                    if mastered.is_some() {
                        return Err("duplicate mastered field".to_string());
                    }
                    mastered = Some(parser.parse_bool()?);
                }
                other => return Err(format!("unknown entry field {other:?}")),
            }
            parser.skip_ws();
            match parser.next_byte() {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
    let word = word.ok_or_else(|| "entry missing word".to_string())?;
    let normalized = normalize_word(&word).map_err(|error| format!("entry word invalid: {error}"))?;
    if normalized != word {
        return Err(format!("entry word is not normalized: {word:?}"));
    }
    let first_seen = first.ok_or_else(|| "entry missing first".to_string())?;
    let last_seen = last.ok_or_else(|| "entry missing last".to_string())?;
    let count = count.ok_or_else(|| "entry missing count".to_string())?;
    if !(1..=i64::from(u32::MAX)).contains(&count) {
        return Err("entry count out of range".to_string());
    }
    let last_source = source.ok_or_else(|| "entry missing source".to_string())?;
    let last_app = app.ok_or_else(|| "entry missing app".to_string())?;
    if last_app == AppCategory::Excluded {
        return Err("stored entry has an excluded application category".to_string());
    }
    Ok(LearningEntry {
        word,
        first_seen,
        last_seen,
        count: count as u32,
        last_source,
        last_app,
        favorite: favorite.ok_or_else(|| "entry missing favorite".to_string())?,
        mastered: mastered.ok_or_else(|| "entry missing mastered".to_string())?,
    })
}

struct JsonParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.next_byte() == Some(byte) {
            Ok(())
        } else {
            Err(format!("expected '{}'", byte as char))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "unterminated string".to_string())?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    out.push(self.parse_escape()?);
                }
                0x00..=0x1f => {
                    return Err("unescaped control character in string".to_string())
                }
                0x20..=0x7f => {
                    out.push(byte as char);
                    self.pos += 1;
                }
                _ => {
                    let ch = self.text[self.pos..]
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8 in string".to_string())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        let byte = self
            .next_byte()
            .ok_or_else(|| "unterminated escape".to_string())?;
        match byte {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{08}'),
            b'f' => Ok('\u{0c}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => {
                let high = self.parse_hex4()?;
                let code = if (0xd800..=0xdbff).contains(&high) {
                    if self.bytes.get(self.pos) != Some(&b'\\')
                        || self.bytes.get(self.pos + 1) != Some(&b'u')
                    {
                        return Err("unpaired high surrogate".to_string());
                    }
                    self.pos += 2;
                    let low = self.parse_hex4()?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return Err("invalid low surrogate".to_string());
                    }
                    0x10000 + ((high - 0xd800) as u32) * 0x400 + (low - 0xdc00) as u32
                } else if (0xdc00..=0xdfff).contains(&high) {
                    return Err("unpaired low surrogate".to_string());
                } else {
                    high as u32
                };
                char::from_u32(code).ok_or_else(|| "invalid unicode escape".to_string())
            }
            _ => Err("invalid escape sequence".to_string()),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self
                .next_byte()
                .ok_or_else(|| "truncated unicode escape".to_string())?;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err("invalid unicode escape".to_string()),
            };
            value = value * 16 + u16::from(digit);
        }
        Ok(value)
    }

    fn parse_i64(&mut self) -> Result<i64, String> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits {
            return Err("expected integer".to_string());
        }
        self.text[start..self.pos]
            .parse::<i64>()
            .map_err(|_| "integer out of range".to_string())
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        if self.text[self.pos..].starts_with("true") {
            self.pos += 4;
            Ok(true)
        } else if self.text[self.pos..].starts_with("false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err("expected boolean".to_string())
        }
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().into();
    name.push(suffix);
    PathBuf::from(name)
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    for _ in 0..32 {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = sibling(
            path,
            &format!(".tmp.{}.{}", std::process::id(), serial),
        );
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = result {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
        if let Err(error) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
        return Ok(());
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "cannot create a unique temporary learning-state file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/learning-unit-tests");
            fs::create_dir_all(&root).expect("create test root");
            loop {
                let path = root.join(format!(
                    "{}-{}",
                    std::process::id(),
                    NEXT_DIR.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("{error}"),
                }
            }
        }

        fn store(&self) -> LearningStore {
            LearningStore::new(self.0.join("learning.json"))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn request(word: &str, now: i64) -> RecordRequest<'_> {
        RecordRequest {
            word,
            source: SourceType::Lookup,
            app: AppCategory::Other,
            now,
            enabled: true,
            password: false,
        }
    }

    fn count(store: &LearningStore, word: &str) -> u32 {
        store
            .list("", SortOrder::Word)
            .expect("list")
            .into_iter()
            .find(|entry| entry.word == word)
            .expect("word present")
            .count
    }

    #[test]
    fn utc_format_matches_known_epochs() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_utc(-1), "1969-12-31 23:59:59 UTC");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00 UTC");
    }

    #[test]
    fn disabled_password_and_excluded_attempts_do_not_write_or_count() {
        let temp = Temp::new();
        let store = temp.store();
        assert_eq!(
            store
                .record(RecordRequest {
                    enabled: false,
                    ..request("中国", 100)
                })
                .unwrap(),
            RecordOutcome::Disabled
        );
        assert!(!store.path().exists());
        assert!(!store.backup_path().exists());
        assert_eq!(
            store
                .record(RecordRequest {
                    password: true,
                    ..request("中国", 100)
                })
                .unwrap(),
            RecordOutcome::SkippedPassword
        );
        assert!(!store.path().exists());
        assert_eq!(
            store
                .record(RecordRequest {
                    app: AppCategory::Excluded,
                    ..request("中国", 100)
                })
                .unwrap(),
            RecordOutcome::SkippedExcluded
        );
        assert!(!store.path().exists());

        store.record(request("中国", 100)).unwrap();
        store
            .record(RecordRequest {
                password: true,
                ..request("中国", 200)
            })
            .unwrap();
        store
            .record(RecordRequest {
                app: AppCategory::Excluded,
                ..request("中国", 300)
            })
            .unwrap();
        assert_eq!(count(&store, "中国"), 1);
        assert_eq!(store.stats().unwrap().exposures, 1);
    }

    #[test]
    fn control_characters_are_cleaned_and_words_are_bounded() {
        assert_eq!(normalize_word(" 中\t国\n ").unwrap(), "中国");
        assert_eq!(normalize_word("a\\b\"c").unwrap(), "a\\b\"c");
        assert!(matches!(
            normalize_word("\u{7f}\n"),
            Err(LearningError::InvalidWord(_))
        ));
        let long: String = "字".repeat(MAX_WORD_CHARS + 1);
        assert!(matches!(
            normalize_word(&long),
            Err(LearningError::InvalidWord(_))
        ));
        assert_eq!(
            normalize_word(&"字".repeat(MAX_WORD_CHARS)).unwrap().chars().count(),
            MAX_WORD_CHARS
        );
        assert_eq!(escape_tsv_field("a\tb\nc\\d"), "a\\tb\\nc\\\\d");
    }

    #[test]
    fn favorite_and_mastery_are_explicit_and_independent_of_exposures() {
        let temp = Temp::new();
        let store = temp.store();
        for now in [100, 200, 300] {
            store.record(request("中国", now)).unwrap();
        }
        let entry = store.list("", SortOrder::Word).unwrap().remove(0);
        assert_eq!(entry.count, 3);
        assert!(!entry.favorite);
        assert!(!entry.mastered, "exposures must never imply mastery");

        assert!(store.set_favorite("中国", None).unwrap().favorite);
        assert!(!store.set_favorite("中国", None).unwrap().favorite);
        assert!(store.set_favorite("中国", Some(true)).unwrap().favorite);
        let entry = store.set_mastered("中国", None).unwrap();
        assert!(entry.mastered);
        assert_eq!(entry.count, 3);
        assert_eq!(entry.last_seen, 300);

        assert_eq!(count(&store, "中国"), 3);
        store.record(request("中国", 400)).unwrap();
        let entry = store.list("", SortOrder::Word).unwrap().remove(0);
        assert_eq!(entry.count, 4);
        assert!(entry.mastered, "mastery stays explicit across exposures");
        assert!(!store.set_mastered("中国", Some(false)).unwrap().mastered);
        assert!(matches!(
            store.set_favorite("缺失", None),
            Err(LearningError::NotFound(_))
        ));
    }

    #[test]
    fn search_sort_stats_delete_and_time_range_clear() {
        let temp = Temp::new();
        let store = temp.store();
        store.record(request("中国", 100)).unwrap();
        store.record(request("中国人", 300)).unwrap();
        store.record(request("人民", 200)).unwrap();
        store.record(request("中国", 400)).unwrap();

        let recent = store.list("", SortOrder::Recent).unwrap();
        assert_eq!(
            recent.iter().map(|entry| entry.word.as_str()).collect::<Vec<_>>(),
            ["中国", "中国人", "人民"]
        );
        let by_count = store.list("", SortOrder::Count).unwrap();
        assert_eq!(
            by_count
                .iter()
                .map(|entry| (entry.word.as_str(), entry.count))
                .collect::<Vec<_>>(),
            [("中国", 2), ("中国人", 1), ("人民", 1)]
        );
        let by_word = store.list("", SortOrder::Word).unwrap();
        assert_eq!(
            by_word.iter().map(|entry| entry.word.as_str()).collect::<Vec<_>>(),
            ["中国", "中国人", "人民"]
        );
        let searched = store.list("中国", SortOrder::Word).unwrap();
        assert_eq!(
            searched.iter().map(|entry| entry.word.as_str()).collect::<Vec<_>>(),
            ["中国", "中国人"]
        );

        let stats = store.stats().unwrap();
        assert_eq!(stats.words, 3);
        assert_eq!(stats.exposures, 4);
        assert_eq!(stats.favorites, 0);
        assert_eq!(stats.mastered, 0);

        assert_eq!(store.clear_before(300).unwrap(), 1); // 人民 (200)
        assert_eq!(store.stats().unwrap().words, 2);
        assert_eq!(store.clear_before(301).unwrap(), 1); // 中国人 (300)
        assert_eq!(store.stats().unwrap().words, 1);
        assert!(store.delete("中国").unwrap());
        assert!(!store.delete("中国").unwrap());
        assert_eq!(store.stats().unwrap().words, 0);

        store.record(request("甲", 10)).unwrap();
        store.record(request("甲", 20)).unwrap();
        assert!(store.backup_path().exists());
        store.clear_all().unwrap();
        assert!(!store.path().exists());
        assert!(!store.backup_path().exists());
        // A lingering backup alone never resurrects cleared records.
        fs::write(store.backup_path(), encode(&LearningData::default())).unwrap();
        assert!(store.load_or_recover().unwrap().is_empty());
    }

    #[test]
    fn export_is_readable_and_keeps_only_authorized_fields() {
        let temp = Temp::new();
        let store = temp.store();
        store
            .record(RecordRequest {
                source: SourceType::Gloss,
                app: AppCategory::Editor,
                ..request("中国", 0)
            })
            .unwrap();
        store.set_favorite("中国", Some(true)).unwrap();
        store.set_mastered("中国", Some(true)).unwrap();
        let text = store.export_tsv().unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(EXPORT_HEADER));
        let row = lines.next().unwrap();
        assert_eq!(
            row,
            "中国\t1970-01-01 00:00:00 UTC\t1970-01-01 00:00:00 UTC\t1\tyes\tyes\tgloss"
        );
        assert!(!text.contains("editor"));
    }

    #[test]
    fn json_round_trip_escapes_quotes_backslashes_and_controls() {
        let temp = Temp::new();
        let store = temp.store();
        let word = "a\\b\"c";
        store.record(request(word, 5)).unwrap();
        let data = store.load_or_recover().unwrap();
        assert!(data.get(word).is_some());
        let bytes = fs::read(store.path()).unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains("a\\\\b\\\"c"));

        for broken in [
            "{\"version\":1,\"words\":[{\"word\":\"a\\tb\",\"first\":0,\"last\":0,\"count\":1,\"source\":\"lookup\",\"app\":\"other\",\"favorite\":false,\"mastered\":false}]}",
            "{\"version\":2,\"words\":[]}",
            "{\"version\":1,\"words\":[{\"word\":\"x\",\"first\":0,\"last\":0,\"count\":1,\"source\":\"lookup\",\"app\":\"excluded\",\"favorite\":false,\"mastered\":false}]}",
            "not json",
        ] {
            assert!(decode(broken.as_bytes()).is_err(), "{broken}");
        }
    }

    #[test]
    fn word_limit_is_static_and_existing_words_still_update_at_the_limit() {
        let temp = Temp::new();
        let store = temp.store();
        let mut data = LearningData::default();
        for index in 0..MAX_WORDS {
            let word = format!("w{index}");
            data.words.insert(
                word.clone(),
                LearningEntry {
                    word,
                    first_seen: 0,
                    last_seen: 0,
                    count: 1,
                    last_source: SourceType::Lookup,
                    last_app: AppCategory::Unknown,
                    favorite: false,
                    mastered: false,
                },
            );
        }
        store.save(&data).unwrap();
        assert!(matches!(
            store.record(request("overflow", 10)),
            Err(LearningError::LimitReached { max }) if max == MAX_WORDS
        ));
        let outcome = store.record(request("w0", 10)).unwrap();
        assert_eq!(
            outcome,
            RecordOutcome::Recorded {
                word: "w0".to_string(),
                count: 2,
                new: false
            }
        );
        assert_eq!(store.stats().unwrap().words, MAX_WORDS);
    }

    #[test]
    fn corrupt_main_recovers_from_valid_backup_or_fails_without_overwriting() {
        let temp = Temp::new();
        let store = temp.store();
        store.record(request("中国", 100)).unwrap();
        store.record(request("中国", 200)).unwrap();
        assert!(store.backup_path().exists());
        let backup_bytes = fs::read(store.backup_path()).unwrap();
        fs::write(store.path(), b"broken main").unwrap();
        let recovered = store.load_or_recover().unwrap();
        assert_eq!(recovered.get("中国").unwrap().count, 1);
        assert_eq!(fs::read(store.path()).unwrap(), backup_bytes);
        assert_eq!(store.stats().unwrap().words, 1);

        let other = Temp::new();
        let store = other.store();
        fs::write(store.path(), b"broken main").unwrap();
        let before = fs::read(store.path()).unwrap();
        assert!(matches!(
            store.load_or_recover(),
            Err(LearningError::Corrupt { .. })
        ));
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert!(!store.backup_path().exists());

        fs::write(store.backup_path(), b"broken backup").unwrap();
        assert!(matches!(
            store.load_or_recover(),
            Err(LearningError::Corrupt { .. })
        ));
        assert_eq!(fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn timestamps_of_extra_records_are_explicit_not_clock_reads() {
        // Guards the test-facing contract: the module itself reads no clock.
        let temp = Temp::new();
        let store = temp.store();
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        store.record(request("词", 1_234)).unwrap();
        let entry = store.list("", SortOrder::Word).unwrap().remove(0);
        assert_eq!(entry.first_seen, 1_234);
        assert_eq!(entry.last_seen, 1_234);
        assert!(entry.first_seen < before);
    }

    #[test]
    fn application_names_are_normalized_and_exclusions_are_privacy_safe() {
        assert_eq!(normalize_app_name(r"C:\Program Files\Mozilla Firefox\FIREFOX.EXE"), Some("firefox".into()));
        assert_eq!(normalize_app_name("  WeChat.exe "), Some("wechat".into()));
        assert_eq!(normalize_app_name("bad name"), Some("badname".into()));
        assert_eq!(normalize_app_name(" .exe "), None);
        assert_eq!(
            normalize_excluded_apps("WeChat.exe, chrome; wechat\nnotepad"),
            "wechat,chrome,notepad"
        );
        assert!(is_excluded_app(r"C:\Apps\WeChat.exe", "wechat"));
        assert!(!is_excluded_app("wechat", "chrome,notepad"));
        assert_eq!(classify_app("WINWORD.EXE"), AppCategory::Office);
        assert_eq!(classify_app("msedge"), AppCategory::Browser);
        assert_eq!(classify_app("weixin.exe"), AppCategory::Chat);
        assert_eq!(classify_app("code"), AppCategory::Editor);
        assert_eq!(classify_app("dota2.exe"), AppCategory::Game);
        assert_eq!(classify_app("somecustomapp.exe"), AppCategory::Other);
        assert_eq!(classify_app(""), AppCategory::Unknown);
    }

}
