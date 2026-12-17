//! Pure Markdown presentation for AI screenshot results.
//!
//! Nothing here touches the filesystem, network or clipboard. The same parsed
//! block structure feeds three views: a monospace display layout, plain text,
//! and structured Markdown for copy/export. Table cells escape `|` and turn
//! embedded newlines into `<br>`; image syntax is neutralised because this
//! process never saves or uploads images on its own.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Display,
    Plain,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

/// Formatted, monospace-friendly layout for the result window.
pub fn render(source: &str) -> String {
    document(source, Mode::Display)
}

/// Plain text without Markdown decoration or table borders.
pub fn plain(source: &str) -> String {
    document(source, Mode::Plain)
}

/// Structured Markdown for clipboard/export: headings, lists and fenced code
/// survive unchanged, while tables are rebuilt with escaped pipes.
pub fn structured(source: &str) -> String {
    let text = normalize_newlines(source);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(table) = parse_table(&lines, i) {
            out.extend(table.markdown());
            i = table.end;
            continue;
        }
        let line = lines[i];
        if fence_language(line).is_some() {
            // Code is literal: no pipe escaping or image rewriting inside.
            let fence = fence_marker(line);
            out.push(line.to_string());
            i += 1;
            while i < lines.len() {
                let current = lines[i];
                out.push(current.to_string());
                i += 1;
                if current.trim_start().starts_with(fence) {
                    break;
                }
            }
            continue;
        }
        out.push(neutralize_images(line).to_string());
        i += 1;
    }
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    if out.is_empty() {
        String::new()
    } else {
        let mut text = out.join("\n");
        text.push('\n');
        text
    }
}

fn normalize_newlines(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

fn document(source: &str, mode: Mode) -> String {
    let text = normalize_newlines(source);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(language) = fence_language(line) {
            let fence = fence_marker(line);
            i += 1;
            let mut code: Vec<&str> = Vec::new();
            while i < lines.len() {
                let current = lines[i];
                i += 1;
                if current.trim_start().starts_with(fence) {
                    break;
                }
                code.push(current);
            }
            match mode {
                Mode::Display => {
                    out.push(format!("┌─ {}", if language.is_empty() { "代码" } else { &language }));
                    for row in code {
                        out.push(format!("│ {row}"));
                    }
                    out.push("└──────────────".into());
                }
                Mode::Plain => {
                    for row in code {
                        out.push(format!("    {row}"));
                    }
                }
            }
            out.push(String::new());
            continue;
        }
        if let Some(table) = parse_table(&lines, i) {
            match mode {
                Mode::Display => out.extend(table.display()),
                Mode::Plain => out.extend(table.plain()),
            }
            out.push(String::new());
            i = table.end;
            continue;
        }
        if let Some((level, title)) = heading(line) {
            let title = inline(&title, mode);
            match mode {
                Mode::Display => {
                    let marker = match level {
                        1 => "■",
                        2 => "▌",
                        _ => "▸",
                    };
                    out.push(format!("{marker} {title}"));
                    if level <= 2 {
                        let rule = if level == 1 { '━' } else { '─' };
                        out.push(rule.to_string().repeat(display_width(&title).min(60).max(1)));
                    }
                }
                Mode::Plain => out.push(title),
            }
            out.push(String::new());
            i += 1;
            continue;
        }
        if is_rule(line) {
            out.push(if mode == Mode::Display { "──────────────".into() } else { "----------".into() });
            out.push(String::new());
            i += 1;
            continue;
        }
        if let Some(item) = list_item(line) {
            let text = inline(item.text, mode);
            let indent = " ".repeat(item.indent.min(40));
            let checkbox = match item.checked {
                Some(true) => "☑ ",
                Some(false) => "☐ ",
                None => "",
            };
            let marker = match item.ordered {
                Some(number) if mode == Mode::Display => format!("{number}. "),
                Some(number) => format!("{number}. "),
                None if mode == Mode::Display => "• ".into(),
                None => "- ".into(),
            };
            out.push(format!("{indent}{marker}{checkbox}{text}"));
            i += 1;
            continue;
        }
        if let Some(quote) = line.trim_start().strip_prefix('>') {
            let quote = quote.strip_prefix(' ').unwrap_or(quote);
            let text = inline(quote, mode);
            out.push(match mode {
                Mode::Display => format!("│ {text}"),
                Mode::Plain => format!("  {text}"),
            });
            i += 1;
            continue;
        }
        if line.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(inline(line, mode));
        }
        i += 1;
    }
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

struct Table {
    header: Vec<String>,
    aligns: Vec<Align>,
    rows: Vec<Vec<String>>,
    end: usize,
}

impl Table {
    fn columns(&self) -> usize {
        self.header.len().max(self.rows.iter().map(Vec::len).max().unwrap_or(0))
    }

    fn cell<'a>(row: &'a [String], column: usize) -> &'a str {
        row.get(column).map(String::as_str).unwrap_or("")
    }

    fn display(&self) -> Vec<String> {
        let columns = self.columns();
        let mut widths = vec![3usize; columns];
        for (column, width) in widths.iter_mut().enumerate() {
            *width = (*width)
                .max(display_width(&cell_inline(Table::cell(&self.header, column), Mode::Display)));
            for row in &self.rows {
                *width = (*width).max(display_width(&cell_inline(Table::cell(row, column), Mode::Display)));
            }
        }
        let mut out = Vec::new();
        out.push(border('┌', '┬', '┐', &widths));
        out.push(self.display_row(&self.header, &widths, false));
        out.push(border('├', '┼', '┤', &widths));
        for row in &self.rows {
            out.push(self.display_row(row, &widths, false));
        }
        out.push(border('└', '┴', '┘', &widths));
        out
    }

    fn display_row(&self, row: &[String], widths: &[usize], _header: bool) -> String {
        let mut text = String::from("│");
        for (column, width) in widths.iter().enumerate() {
            let cell = cell_inline(Table::cell(row, column), Mode::Display);
            let pad = width.saturating_sub(display_width(&cell));
            let (left, right) = match self.aligns.get(column).copied().unwrap_or(Align::Left) {
                Align::Left => (0, pad),
                Align::Right => (pad, 0),
                Align::Center => (pad / 2, pad - pad / 2),
            };
            text.push(' ');
            text.push_str(&" ".repeat(left));
            text.push_str(&cell);
            text.push_str(&" ".repeat(right));
            text.push_str(" │");
        }
        text
    }

    fn plain(&self) -> Vec<String> {
        let columns = self.columns();
        let mut out = Vec::new();
        out.push(plain_row(&self.header, columns));
        for row in &self.rows {
            out.push(plain_row(row, columns));
        }
        out
    }

    fn markdown(&self) -> Vec<String> {
        let columns = self.columns();
        let mut out = Vec::new();
        out.push(markdown_row(&self.header, columns));
        let mut delimiter = String::from("|");
        for column in 0..columns {
            let dashes = match self.aligns.get(column).copied().unwrap_or(Align::Left) {
                Align::Left => "---",
                Align::Center => ":---:",
                Align::Right => "---:",
            };
            delimiter.push(' ');
            delimiter.push_str(dashes);
            delimiter.push_str(" |");
        }
        out.push(delimiter);
        for row in &self.rows {
            out.push(markdown_row(row, columns));
        }
        out
    }
}

fn border(left: char, middle: char, right: char, widths: &[usize]) -> String {
    let mut text = String::new();
    text.push(left);
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            text.push(middle);
        }
        text.push_str(&"─".repeat(width + 2));
    }
    text.push(right);
    text
}

fn cell_inline(cell: &str, mode: Mode) -> String {
    let spaced = cell
        .replace("<br />", " / ")
        .replace("<br/>", " / ")
        .replace("<br>", " / ");
    inline(&spaced, mode)
}

fn plain_row(row: &[String], columns: usize) -> String {
    let mut cells = Vec::with_capacity(columns);
    for column in 0..columns {
        cells.push(cell_inline(Table::cell(row, column), Mode::Plain));
    }
    cells.join("\t")
}

fn markdown_row(row: &[String], columns: usize) -> String {
    let mut text = String::from("|");
    for column in 0..columns {
        let cell = neutralize_images(Table::cell(row, column))
            .replace("|", "\\|")
            .replace('\n', "<br>");
        text.push(' ');
        text.push_str(&cell);
        text.push_str(" |");
    }
    text
}

fn parse_table(lines: &[&str], start: usize) -> Option<Table> {
    if start + 1 >= lines.len() || !lines[start].contains('|') {
        return None;
    }
    let header = split_cells(lines[start]);
    let delimiter = split_cells(lines[start + 1]);
    if header.is_empty() || delimiter.is_empty() || header.len() != delimiter.len() {
        return None;
    }
    let mut aligns = Vec::with_capacity(delimiter.len());
    for cell in &delimiter {
        aligns.push(table_align(cell)?);
    }
    let mut rows = Vec::new();
    let mut end = start + 2;
    while end < lines.len() {
        let line = lines[end];
        if line.trim().is_empty() || fence_language(line).is_some() || !line.contains('|') {
            break;
        }
        rows.push(split_cells(line));
        end += 1;
    }
    Some(Table { header, aligns, rows, end })
}

fn table_align(cell: &str) -> Option<Align> {
    let value = cell.trim();
    let left = value.starts_with(':');
    let right = value.ends_with(':');
    let dashes = value.trim_start_matches(':').trim_end_matches(':');
    if dashes.len() < 3 || !dashes.chars().all(|c| c == '-') {
        return None;
    }
    Some(if left && right {
        Align::Center
    } else if right {
        Align::Right
    } else {
        Align::Left
    })
}

/// Split a pipe-table row. `\|` is a literal cell character and never splits.
fn split_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = line.trim().chars().peekable();
    if chars.peek() == Some(&'|') {
        chars.next();
    }
    let mut trailing_pipe = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                    current.push('|');
                } else {
                    current.push('\\');
                }
                trailing_pipe = false;
            }
            '|' => {
                cells.push(current.trim().to_string());
                current.clear();
                trailing_pipe = true;
            }
            _ => {
                current.push(ch);
                trailing_pipe = false;
            }
        }
    }
    if !(trailing_pipe && current.trim().is_empty()) {
        cells.push(current.trim().to_string());
    }
    cells
}

fn heading(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().take_while(|c| *c == '#').count();
    if marker == 0 || marker > 6 {
        return None;
    }
    let rest = &trimmed[marker..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim().to_string();
    Some((marker, title))
}

fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let compact: String = trimmed.chars().filter(|c| *c != ' ').collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

fn fence_marker(line: &str) -> &'static str {
    if line.trim_start().starts_with("~~~") {
        "~~~"
    } else {
        "```"
    }
}

fn fence_language(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let rest = if let Some(rest) = trimmed.strip_prefix("```") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("~~~") {
        rest
    } else {
        return None;
    };
    Some(rest.trim().trim_matches('`').trim_matches('~').to_string())
}

struct ListItem<'a> {
    indent: usize,
    ordered: Option<u64>,
    checked: Option<bool>,
    text: &'a str,
}

fn list_item(line: &str) -> Option<ListItem<'_>> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    let (ordered, rest) = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        (None, rest)
    } else {
        let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let after = &trimmed[digits..];
        let rest = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))?;
        (Some(trimmed[..digits].parse().ok()?), rest)
    };
    let (checked, text) = if let Some(rest) = rest.strip_prefix("[ ] ") {
        (Some(false), rest)
    } else if let Some(rest) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        (Some(true), rest)
    } else {
        (None, rest)
    };
    Some(ListItem {
        indent,
        ordered,
        checked,
        text,
    })
}

/// Inline layout. Images are reported as unsaved local content and never
/// turned into links; external URLs are shown only as literal text.
fn inline(text: &str, mode: Mode) -> String {
    let neutral = neutralize_images(text);
    let mut out = String::new();
    let chars: Vec<char> = neutral.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '`' => {
                let run = run_length(&chars, i, '`');
                if let Some(end) = find_run(&chars, i + run, '`', run) {
                    for ch in &chars[i + run..end] {
                        out.push(*ch);
                    }
                    i = end + run;
                } else {
                    i += run;
                }
            }
            '!' if chars.get(i + 1) == Some(&'[') => {
                // An image that survived neutralization is malformed; keep it
                // as plain visible text rather than emitting a reference.
                i += 2;
            }
            '[' => {
                if let Some((label, url, next)) = link(&chars, i) {
                    out.push_str(&inline(&label, mode));
                    if mode == Mode::Plain && !url.is_empty() {
                        out.push_str(" (");
                        out.push_str(&url);
                        out.push(')');
                    }
                    i = next;
                } else {
                    out.push('[');
                    i += 1;
                }
            }
            '*' | '_' | '~' => {
                let run = run_length(&chars, i, chars[i]);
                let inside_word = chars[i] == '_'
                    && i > 0
                    && chars[i - 1].is_alphanumeric()
                    && chars.get(i + run).is_some_and(|c| c.is_alphanumeric());
                let spaced = i == 0
                    || chars[i - 1].is_whitespace()
                    || chars.get(i + run).is_none_or(|c| c.is_whitespace());
                if inside_word || (run == 1 && spaced) {
                    for ch in &chars[i..i + run] {
                        out.push(*ch);
                    }
                }
                i += run;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

fn run_length(chars: &[char], start: usize, target: char) -> usize {
    chars[start..].iter().take_while(|c| **c == target).count()
}

fn find_run(chars: &[char], from: usize, target: char, length: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == target {
            let run = run_length(chars, i, target);
            if run == length {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let close = find_char(chars, start + 1, ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = find_char(chars, close + 2, ')')?;
    let label: String = chars[start + 1..close].iter().collect();
    let url: String = chars[close + 2..end].iter().collect();
    Some((label, url.trim().to_string(), end + 1))
}

fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|index| chars[*index] == target)
}

/// Replace `![alt](target)` with a visible note. The target is intentionally
/// discarded: this process does not resolve paths or fetch external images.
fn neutralize_images(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '!' && chars.get(i + 1) == Some(&'[') {
            if let Some(close) = find_char(&chars, i + 2, ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = find_char(&chars, close + 2, ')') {
                        let alt: String = chars[i + 2..close].iter().collect();
                        let alt = if alt.trim().is_empty() {
                            "未命名图片"
                        } else {
                            alt.trim()
                        };
                        out.push_str(&format!("图片：{alt}（未保存）"));
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if code == 0 {
        return 0;
    }
    if ch.is_control() {
        return 0;
    }
    // Common CJK, Hangul, fullwidth and emoji ranges: approximately two cells.
    if (0x1100..=0x115f).contains(&code)
        || (0x2e80..=0xa4cf).contains(&code)
        || (0xac00..=0xd7a3).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
        || (0xfe30..=0xfe4f).contains(&code)
        || (0xff00..=0xff60).contains(&code)
        || (0xffe0..=0xffe6).contains(&code)
        || (0x1f300..=0x1faff).contains(&code)
    {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_has_headings_lists_fences_and_aligned_tables() {
        let source = "\
# 分析结果

- 第一项
- 第二项

| 名称 | 数量 |
| :--- | ---: |
| 苹果 | 12 |
| 梨 | 3 |

```rust
let x = 1;
```
";
        let text = render(source);
        assert!(text.contains("■ 分析结果"));
        assert!(text.contains("• 第一项"));
        assert!(text.contains("┌"));
        assert!(text.contains("│ 名称"));
        assert!(text.contains("│ 苹果"));
        assert!(text.contains("└"));
        assert!(text.contains("┌─ rust"));
        assert!(text.contains("│ let x = 1;"));
        assert!(!text.contains("| :--- |"));
    }

    #[test]
    fn structured_tables_escape_pipes_and_keep_newline_markers() {
        let source = "| A\\|B | C |\r\n| --- | --- |\r\n| x | y<br>z |\r\n";
        let text = structured(source);
        assert!(text.contains("| A\\|B | C |"), "{text}");
        assert!(text.contains("| x | y<br>z |"), "{text}");
        assert!(!text.contains("\r"));
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn code_blocks_are_not_rewritten_by_table_or_image_rules() {
        let source = "```\n| a | b |\n![x](https://example.invalid/a.png)\n```\n";
        assert_eq!(structured(source), source);
        assert!(render(source).contains("│ ![x](https://example.invalid/a.png)"));
    }

    #[test]
    fn images_are_never_exported_as_paths_or_links() {
        for source in [
            "![截图](C:\\Users\\someone\\secret.png)",
            "![截图](https://example.invalid/upload.png)",
            "![截图](file:///C:/secret.png)",
        ] {
            let text = structured(source);
            assert!(text.contains("图片：截图（未保存）"), "{text}");
            assert!(!text.contains("!["), "{text}");
            assert!(!text.contains("secret.png"), "{text}");
            assert!(!text.contains("example.invalid"), "{text}");
        }
    }

    #[test]
    fn plain_view_removes_decorations_and_uses_tabs_for_tables() {
        let source = "# 标题\n\n1. 一步\n2. 二步\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let text = plain(source);
        assert!(text.contains("标题"));
        assert!(text.contains("1. 一步"));
        assert!(text.contains("A\tB"));
        assert!(text.contains("1\t2"));
        assert!(!text.contains('|'));
        assert!(!text.contains('#'));
    }

    #[test]
    fn table_images_are_neutralised_before_escaping() {
        let source = "| 图 | 说明 |\n| --- | --- |\n| ![a](https://example.invalid/x.png) | ok |\n";
        let text = structured(source);
        assert!(text.contains("图片：a（未保存）"), "{text}");
        assert!(!text.contains("example.invalid"), "{text}");
        assert!(!text.contains("!["), "{text}");
    }

    #[test]
    fn structured_keeps_headings_lists_and_code_fences() {
        let source = "## 标题\n\n- 项目\n\n```\ncode\n```\n";
        assert_eq!(structured(source), source);
    }

    #[test]
    fn escaped_pipe_is_a_cell_character_not_a_split() {
        let cells = split_cells("| A\\|B | C |");
        assert_eq!(cells, vec!["A|B".to_string(), "C".to_string()]);
        let table = parse_table(&["| A\\|B | C |", "| --- | --- |"], 0).unwrap();
        assert_eq!(table.header, vec!["A|B".to_string(), "C".to_string()]);
        assert!(table.markdown()[0].contains("A\\|B"));
    }

    #[test]
    fn display_width_counts_cjk_as_two_cells() {
        assert_eq!(display_width("ab"), 2);
        assert_eq!(display_width("中文"), 4);
    }
}
