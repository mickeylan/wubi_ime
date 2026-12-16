//! Shared, platform-independent instruction definitions. No file I/O, model
//! loading, selected-text storage, or document editing happens here.
//!
//! The initial six commands are ordinary editable entries with stable IDs;
//! IDs confer no privilege and never select a model. Translation stays outside
//! this catalog. All entries here are for the general instruction model.
//!
//! Export format: UTF-8 `WUBI-AI-COMMANDS\t1` header, then one record per line:
//! `id\tenabled(0|1)\tname\ttemplate`. Backslash, tab, CR and LF in fields are
//! escaped as `\\`, `\t`, `\r`, `\n`. Import accepts BOM/CRLF, but rejects
//! unknown versions, escapes, duplicate IDs and invalid disabled entries too.
//! Import builds a complete replacement snapshot; callers must not overwrite
//! their current catalog until it succeeds. An empty imported catalog stays
//! empty, rather than silently restoring defaults.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const CATALOG_DIR: &str = "WubiIME";
const CATALOG_FILE: &str = "ai_commands.txt";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Load the per-user command catalog. A missing file yields the built-in defaults;
/// malformed or unreadable files are reported without replacing their contents.
pub fn load_catalog() -> Result<CommandCatalog, String> {
    load_catalog_from(&catalog_path()?)
}

/// Atomically replace the per-user command catalog with a validated snapshot.
pub fn save_catalog(catalog: &CommandCatalog) -> Result<(), String> {
    save_catalog_to(&catalog_path()?, catalog)
}

fn catalog_path() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA").ok_or_else(|| "APPDATA is not set".to_string())?;
    if appdata.is_empty() {
        return Err("APPDATA is empty".into());
    }
    Ok(PathBuf::from(appdata).join(CATALOG_DIR).join(CATALOG_FILE))
}

fn load_catalog_from(path: &Path) -> Result<CommandCatalog, String> {
    match fs::read(path) {
        Ok(bytes) => {
            CommandCatalog::import(&bytes).map_err(|e| format!("invalid command catalog: {e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CommandCatalog::default()),
        Err(e) => Err(format!("failed to read command catalog: {e}")),
    }
}

fn save_catalog_to(path: &Path, catalog: &CommandCatalog) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "command catalog path has no parent".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create command catalog directory: {e}"))?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{CATALOG_FILE}.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("failed to create temporary command catalog: {e}"))?;
        file.write_all(catalog.export().as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("failed to write temporary command catalog: {e}"))?;
        drop(file);
        replace_file(&temp, path).map_err(|e| format!("failed to replace command catalog: {e}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| std::io::Error::last_os_error())
}

pub const TEXT_PLACEHOLDER: &str = "{{text}}";
pub const MAX_COMMANDS: usize = 128;
pub const MAX_ID_BYTES: usize = 64;
pub const MAX_NAME_BYTES: usize = 128;
pub const MAX_TEMPLATE_BYTES: usize = 8 * 1024;
/// Kept compatible with the pipe protocol's source-text limit.
pub const MAX_SOURCE_BYTES: usize = 32 * 1024;
pub const MAX_PROMPT_BYTES: usize = MAX_SOURCE_BYTES + MAX_TEMPLATE_BYTES;
const HEADER: &str = "WUBI-AI-COMMANDS\t1";
/// Large enough for every valid catalog, including worst-case escaping.
pub const MAX_DOCUMENT_BYTES: usize = HEADER.len()
    + 1
    + MAX_COMMANDS * (MAX_ID_BYTES + 2 * MAX_NAME_BYTES + 2 * MAX_TEMPLATE_BYTES + 5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandError {
    InvalidId,
    InvalidName,
    InvalidTemplate,
    InvalidText,
    TooLong,
    Disabled,
    DuplicateId,
    NotFound,
    TooManyCommands,
    InvalidDocument,
    UnsupportedVersion,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Do not include a template or source text in an error message.
        f.write_str(match self {
            Self::InvalidId => "invalid command ID",
            Self::InvalidName => "invalid command name",
            Self::InvalidTemplate => {
                "template must contain exactly one {{text}} and no other double-brace markers"
            }
            Self::InvalidText => "source text is blank or contains NUL",
            Self::TooLong => "command data exceeds its byte limit",
            Self::Disabled => "command is disabled",
            Self::DuplicateId => "duplicate command ID",
            Self::NotFound => "command not found",
            Self::TooManyCommands => "too many commands",
            Self::InvalidDocument => "invalid command document",
            Self::UnsupportedVersion => "unsupported command document version",
        })
    }
}

impl std::error::Error for CommandError {}

/// Validated fields are private so an edited/imported entry cannot bypass checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    id: String,
    name: String,
    template: String,
    enabled: bool,
}

impl Command {
    /// IDs are stable ASCII keys, not display names: start with a lowercase
    /// letter and continue with lowercase letters, digits, '.', '_' or '-'.
    pub fn new(id: &str, name: &str, template: &str, enabled: bool) -> Result<Self, CommandError> {
        if id.len() > MAX_ID_BYTES
            || name.len() > MAX_NAME_BYTES
            || template.len() > MAX_TEMPLATE_BYTES
        {
            return Err(CommandError::TooLong);
        }
        if !id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(CommandError::InvalidId);
        }
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return Err(CommandError::InvalidName);
        }
        validate_template(template)?;
        Ok(Self {
            id: id.into(),
            name: name.into(),
            template: template.into(),
            enabled,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn template(&self) -> &str {
        &self.template
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Expand once, only when explicitly called. Placeholder-looking source
    /// text is copied literally, never recursively expanded or retained here.
    /// The result is untrusted prompt data, not permission to edit a document.
    pub fn render(&self, text: &str) -> Result<String, CommandError> {
        if !self.enabled {
            return Err(CommandError::Disabled);
        }
        if text.len() > MAX_SOURCE_BYTES {
            return Err(CommandError::TooLong);
        }
        if text.trim().is_empty() || text.contains('\0') {
            return Err(CommandError::InvalidText);
        }
        let (before, after) = self
            .template
            .split_once(TEXT_PLACEHOLDER)
            .expect("validated template");
        let size = before.len() + text.len() + after.len();
        if size > MAX_PROMPT_BYTES {
            return Err(CommandError::TooLong);
        }
        let mut prompt = String::with_capacity(size);
        prompt.push_str(before);
        prompt.push_str(text);
        prompt.push_str(after);
        Ok(prompt)
    }
}

pub fn validate_template(template: &str) -> Result<(), CommandError> {
    if template.len() > MAX_TEMPLATE_BYTES {
        return Err(CommandError::TooLong);
    }
    let (before, after) = template
        .split_once(TEXT_PLACEHOLDER)
        .ok_or(CommandError::InvalidTemplate)?;
    if [before, after]
        .iter()
        .any(|s| s.contains("{{") || s.contains("}}"))
        || template
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(CommandError::InvalidTemplate);
    }
    Ok(())
}

/// Ordered catalog shared by the settings editor and instruction picker.
/// Failed edits never partially mutate it. Names may repeat; IDs may not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCatalog {
    commands: Vec<Command>,
}

impl Default for CommandCatalog {
    fn default() -> Self {
        let mut catalog = Self::empty();
        for (id, name, template) in [
            ("builtin.correct", "纠错", "请纠正以下文本的错别字、语法和标点，保留原意，仅输出纠正后的文本：\n\n{{text}}"),
            ("builtin.polish", "润色", "请润色以下文本，使表达自然清晰，保留原意和语言，仅输出润色后的文本：\n\n{{text}}"),
            ("builtin.summary", "摘要", "请用原文的语言简明概括以下文本的要点，不添加原文没有的信息：\n\n{{text}}"),
            ("builtin.reply", "回复", "请为以下消息起草一段礼貌、简洁的回复，不编造事实或承诺，仅输出回复草稿：\n\n{{text}}"),
            ("builtin.explain", "解释", "请用通俗的中文解释以下文本，对不确定的内容明确说明：\n\n{{text}}"),
            ("builtin.continue", "续写", "请沿用以下文本的语言、语气和风格续写一小段，仅输出新增内容，不重复原文：\n\n{{text}}"),
        ] {
            catalog.insert(Command::new(id, name, template, true).expect("valid built-in command"))
                .expect("unique built-in command");
        }
        catalog
    }
}

impl CommandCatalog {
    pub fn empty() -> Self {
        Self {
            commands: Vec::new(),
        }
    }
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
    pub fn get(&self, id: &str) -> Option<&Command> {
        self.commands.iter().find(|c| c.id == id)
    }

    pub fn insert(&mut self, command: Command) -> Result<(), CommandError> {
        if self.get(&command.id).is_some() {
            return Err(CommandError::DuplicateId);
        }
        if self.commands.len() >= MAX_COMMANDS {
            return Err(CommandError::TooManyCommands);
        }
        self.commands.push(command);
        Ok(())
    }

    /// Replace an entry with the same stable ID, preserving its list position.
    pub fn update(&mut self, command: Command) -> Result<(), CommandError> {
        let old = self
            .commands
            .iter_mut()
            .find(|c| c.id == command.id)
            .ok_or(CommandError::NotFound)?;
        *old = command;
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> Result<Command, CommandError> {
        let index = self
            .commands
            .iter()
            .position(|c| c.id == id)
            .ok_or(CommandError::NotFound)?;
        Ok(self.commands.remove(index))
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), CommandError> {
        let command = self
            .commands
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or(CommandError::NotFound)?;
        command.enabled = enabled;
        Ok(())
    }

    /// Exports definitions and enable state only, never source text or results.
    pub fn export(&self) -> String {
        let mut output = String::from(HEADER);
        output.push('\n');
        for command in &self.commands {
            output.push_str(&command.id);
            output.push('\t');
            output.push(if command.enabled { '1' } else { '0' });
            output.push('\t');
            escape(&command.name, &mut output);
            output.push('\t');
            escape(&command.template, &mut output);
            output.push('\n');
        }
        output
    }

    /// Parse in memory before the caller replaces any live state or file.
    pub fn import(bytes: &[u8]) -> Result<Self, CommandError> {
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err(CommandError::TooLong);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| CommandError::InvalidDocument)?;
        let mut lines = text.strip_prefix('\u{feff}').unwrap_or(text).lines();
        let header = lines.next().ok_or(CommandError::InvalidDocument)?;
        if header != HEADER {
            return Err(if header.starts_with("WUBI-AI-COMMANDS\t") {
                CommandError::UnsupportedVersion
            } else {
                CommandError::InvalidDocument
            });
        }
        let mut catalog = Self::empty();
        for line in lines {
            if catalog.commands.len() >= MAX_COMMANDS {
                return Err(CommandError::TooManyCommands);
            }
            let mut fields = line.split('\t');
            let mut field = || fields.next().ok_or(CommandError::InvalidDocument);
            let id = field()?;
            let enabled = match field()? {
                "0" => false,
                "1" => true,
                _ => return Err(CommandError::InvalidDocument),
            };
            let name = unescape(field()?, MAX_NAME_BYTES)?;
            let template = unescape(field()?, MAX_TEMPLATE_BYTES)?;
            if fields.next().is_some() {
                return Err(CommandError::InvalidDocument);
            }
            catalog.insert(Command::new(id, &name, &template, enabled)?)?;
        }
        Ok(catalog)
    }
}

fn escape(text: &str, output: &mut String) {
    for ch in text.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '\t' => output.push_str("\\t"),
            '\r' => output.push_str("\\r"),
            '\n' => output.push_str("\\n"),
            _ => output.push(ch),
        }
    }
}

fn unescape(text: &str, max_bytes: usize) -> Result<String, CommandError> {
    // No valid encoding can need more than two bytes per decoded byte.
    if text.len() > 2 * max_bytes {
        return Err(CommandError::TooLong);
    }
    let mut output = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        output.push(if ch == '\\' {
            match chars.next() {
                Some('\\') => '\\',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('n') => '\n',
                _ => return Err(CommandError::InvalidDocument),
            }
        } else {
            ch
        });
        if output.len() > max_bytes {
            return Err(CommandError::TooLong);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(id: &str) -> Command {
        Command::new(id, "自定义", "处理：{{text}}", true).unwrap()
    }

    fn temp_catalog_path(test: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!(
                "wubi-ai-proto-{test}-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ))
            .join(CATALOG_FILE)
    }

    #[test]
    fn catalog_file_missing_defaults_and_save_atomically_replaces() {
        let path = temp_catalog_path("save");
        let parent = path.parent().unwrap().to_path_buf();
        assert_eq!(load_catalog_from(&path).unwrap(), CommandCatalog::default());

        let mut catalog = CommandCatalog::empty();
        catalog.insert(custom("custom.one")).unwrap();
        save_catalog_to(&path, &catalog).unwrap();
        assert_eq!(load_catalog_from(&path).unwrap(), catalog);

        let replacement = CommandCatalog::empty();
        save_catalog_to(&path, &replacement).unwrap();
        assert_eq!(load_catalog_from(&path).unwrap(), replacement);
        assert_eq!(
            fs::read_dir(&parent).unwrap().count(),
            1,
            "temporary file must not remain"
        );
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn malformed_catalog_file_is_reported_and_unchanged() {
        let path = temp_catalog_path("malformed");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bad = b"not a catalog";
        fs::write(&path, bad).unwrap();
        assert!(load_catalog_from(&path)
            .unwrap_err()
            .contains("invalid command catalog"));
        assert_eq!(fs::read(&path).unwrap(), bad);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn six_builtins_have_stable_unique_ids_and_render() {
        let catalog = CommandCatalog::default();
        assert_eq!(
            catalog
                .commands()
                .iter()
                .map(Command::id)
                .collect::<Vec<_>>(),
            [
                "builtin.correct",
                "builtin.polish",
                "builtin.summary",
                "builtin.reply",
                "builtin.explain",
                "builtin.continue",
            ]
        );
        for command in catalog.commands() {
            assert!(command.enabled());
            assert!(command.render("示例🌏").unwrap().ends_with("示例🌏"));
        }
    }

    #[test]
    fn edit_delete_and_toggle_preserve_identity_and_order() {
        let mut catalog = CommandCatalog::default();
        catalog.insert(custom("custom.one")).unwrap();
        catalog.insert(custom("custom.two")).unwrap();
        catalog
            .update(Command::new("custom.one", "新版", "{{text}}\n完成", false).unwrap())
            .unwrap();
        assert_eq!(catalog.commands()[6].name(), "新版");
        assert_eq!(
            catalog.get("custom.one").unwrap().render("文字"),
            Err(CommandError::Disabled)
        );
        catalog.set_enabled("custom.one", true).unwrap();
        assert_eq!(
            catalog.get("custom.one").unwrap().render("文字").unwrap(),
            "文字\n完成"
        );
        catalog.remove("custom.one").unwrap();
        assert_eq!(catalog.commands()[6].id(), "custom.two");
    }

    #[test]
    fn failed_edits_leave_catalog_unchanged() {
        let mut catalog = CommandCatalog::default();
        let before = catalog.clone();
        assert_eq!(
            catalog.insert(custom("builtin.correct")),
            Err(CommandError::DuplicateId)
        );
        assert_eq!(
            catalog.update(custom("missing")),
            Err(CommandError::NotFound)
        );
        assert_eq!(catalog.remove("missing"), Err(CommandError::NotFound));
        assert_eq!(
            catalog.set_enabled("missing", false),
            Err(CommandError::NotFound)
        );
        assert_eq!(catalog, before);
    }

    #[test]
    fn template_expansion_is_literal_and_non_recursive() {
        let command = Command::new("test", "名称", "前{\"x\":1}\n{{text}}\n后", true).unwrap();
        let text = "保留 {{text}}、{{other}}、\\n 和 🌏\r\n";
        assert_eq!(
            command.render(text).unwrap(),
            format!("前{{\"x\":1}}\n{text}\n后")
        );
        assert_eq!(command.template(), "前{\"x\":1}\n{{text}}\n后");
    }

    #[test]
    fn invalid_names_ids_and_templates_are_refused() {
        for id in ["", "123", "Bad", "a b", "a\n", "中文"] {
            assert_eq!(
                Command::new(id, "名称", "{{text}}", true),
                Err(CommandError::InvalidId)
            );
        }
        for name in ["", " \t", "含\n换行", "NUL\0"] {
            assert_eq!(
                Command::new("test", name, "{{text}}", true),
                Err(CommandError::InvalidName)
            );
        }
        for template in [
            "",
            "没有占位符",
            "{{Text}}",
            "{{text}} {{text}}",
            "{{other}} {{text}}",
            "{{text}",
            "{{text}} }}",
            "{{text}}\0",
        ] {
            assert_eq!(
                Command::new("test", "名称", template, false),
                Err(CommandError::InvalidTemplate)
            );
        }
    }

    #[test]
    fn source_text_limits_are_bytes_and_blank_text_is_rejected() {
        let command = custom("test");
        for text in ["", " \r\n\t", "a\0b"] {
            assert_eq!(command.render(text), Err(CommandError::InvalidText));
        }
        assert!(command.render(&"x".repeat(MAX_SOURCE_BYTES)).is_ok());
        assert!(command.render(&"字".repeat(MAX_SOURCE_BYTES / 3)).is_ok());
        assert_eq!(
            command.render(&"字".repeat(MAX_SOURCE_BYTES / 3 + 1)),
            Err(CommandError::TooLong)
        );
    }

    #[test]
    fn field_limits_are_enforced_at_construction() {
        assert!(Command::new(
            &"a".repeat(MAX_ID_BYTES),
            &"n".repeat(MAX_NAME_BYTES),
            "{{text}}",
            true
        )
        .is_ok());
        assert_eq!(
            Command::new(&"a".repeat(MAX_ID_BYTES + 1), "n", "{{text}}", true),
            Err(CommandError::TooLong)
        );
        assert_eq!(
            Command::new("a", &"n".repeat(MAX_NAME_BYTES + 1), "{{text}}", true),
            Err(CommandError::TooLong)
        );
        let template = format!(
            "{}{{{{text}}}}",
            "x".repeat(MAX_TEMPLATE_BYTES - TEXT_PLACEHOLDER.len())
        );
        let command = Command::new("a", "n", &template, true).unwrap();
        assert_eq!(
            command.render(&"x".repeat(MAX_SOURCE_BYTES)).unwrap().len(),
            MAX_PROMPT_BYTES - TEXT_PLACEHOLDER.len()
        );
        assert_eq!(
            validate_template(&(template + "x")),
            Err(CommandError::TooLong)
        );
    }

    #[test]
    fn export_import_preserves_edits_unicode_escapes_and_enable_state() {
        let mut catalog = CommandCatalog::default();
        catalog
            .insert(
                Command::new(
                    "custom.one",
                    "路径\\🌏",
                    "行一\r\n行二\t\\n：{{text}}",
                    false,
                )
                .unwrap(),
            )
            .unwrap();
        catalog.set_enabled("builtin.correct", false).unwrap();
        catalog.remove("builtin.reply").unwrap();
        let exported = catalog.export();
        assert_eq!(
            CommandCatalog::import(exported.as_bytes()).unwrap(),
            catalog
        );
        let windows = format!("\u{feff}{}", exported.replace('\n', "\r\n"));
        assert_eq!(CommandCatalog::import(windows.as_bytes()).unwrap(), catalog);
        let rendered = catalog
            .get("builtin.explain")
            .unwrap()
            .render("唯一临时选区🌏")
            .unwrap();
        assert!(rendered.contains("唯一临时选区🌏"));
        assert!(!catalog.export().contains("唯一临时选区🌏"));
    }

    #[test]
    fn empty_catalog_round_trips_without_reintroducing_builtins() {
        let catalog = CommandCatalog::empty();
        assert_eq!(
            CommandCatalog::import(catalog.export().as_bytes()).unwrap(),
            catalog
        );
        assert_eq!(CommandCatalog::import(HEADER.as_bytes()).unwrap(), catalog);
    }

    #[test]
    fn imports_fail_closed_including_disabled_invalid_commands() {
        for record in [
            "a\t1\tname",
            "a\t1\tname\t{{text}}\textra",
            "a\ttrue\tname\t{{text}}",
            "a\t0\tname\tmissing",
            "a\t1\tname\t{{text}}\\q",
            "a\t1\tname\t{{text}}\\",
            "a\t1\tname\\n\t{{text}}",
            "a\t1\tname\t{{text}}\na\t1\tname\t{{text}}",
            "",
        ] {
            let document = format!("{HEADER}\n{record}\n");
            assert!(
                CommandCatalog::import(document.as_bytes()).is_err(),
                "record must fail validation"
            );
        }
        assert_eq!(
            CommandCatalog::import(b"WUBI-AI-COMMANDS\t2\n"),
            Err(CommandError::UnsupportedVersion)
        );
        assert_eq!(
            CommandCatalog::import(b"not a command catalog"),
            Err(CommandError::InvalidDocument)
        );
        assert_eq!(
            CommandCatalog::import(b"\xff"),
            Err(CommandError::InvalidDocument)
        );
    }

    #[test]
    fn failed_import_does_not_mutate_live_catalog() {
        let mut live = CommandCatalog::default();
        let original = live.clone();
        let bad =
            format!("{HEADER}\ncustom.ok\t1\t有效\t{{{{text}}}}\ncustom.bad\t0\t无效\tmissing\n");
        if let Ok(imported) = CommandCatalog::import(bad.as_bytes()) {
            live = imported;
        }
        assert_eq!(live, original);
    }

    #[test]
    fn count_and_document_limits_reject_excess_without_mutation() {
        let mut catalog = CommandCatalog::empty();
        for index in 0..MAX_COMMANDS {
            catalog.insert(custom(&format!("custom.{index}"))).unwrap();
        }
        let full = catalog.clone();
        assert_eq!(
            catalog.insert(custom("extra")),
            Err(CommandError::TooManyCommands)
        );
        assert_eq!(catalog, full);
        assert_eq!(
            CommandCatalog::import(catalog.export().as_bytes()).unwrap(),
            catalog
        );
        let extra = format!("{}extra\t1\tname\t{{{{text}}}}\n", catalog.export());
        assert_eq!(
            CommandCatalog::import(extra.as_bytes()),
            Err(CommandError::TooManyCommands)
        );
        assert_eq!(
            CommandCatalog::import(&vec![b'x'; MAX_DOCUMENT_BYTES + 1]),
            Err(CommandError::TooLong)
        );
    }

    #[test]
    fn maximum_escaped_catalog_fits_the_document_limit() {
        let mut catalog = CommandCatalog::empty();
        let name = "\\".repeat(MAX_NAME_BYTES);
        let template = format!(
            "{}{{{{text}}}}",
            "\\".repeat(MAX_TEMPLATE_BYTES - TEXT_PLACEHOLDER.len())
        );
        for index in 0..MAX_COMMANDS {
            let id = format!("a{index:0width$}", width = MAX_ID_BYTES - 1);
            catalog
                .insert(Command::new(&id, &name, &template, true).unwrap())
                .unwrap();
        }
        let document = catalog.export();
        assert!(document.len() <= MAX_DOCUMENT_BYTES);
        assert_eq!(
            CommandCatalog::import(document.as_bytes()).unwrap(),
            catalog
        );
    }
}
