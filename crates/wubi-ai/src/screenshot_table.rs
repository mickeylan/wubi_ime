//! Pure, bounded conversion of PaddleOCR HTML tables to literal Excel TSV.
//!
//! No window, clipboard, filesystem or model access. Accept only a small HTML
//! table subset; malformed/unsupported model output must never be copied as-is.
//! Merged cells keep text in the top-left cell and expand to empty cells.
//! Every nonempty exported cell is prefixed with an apostrophe: Excel receives
//! literal text, including numbers, rather than formulas or inferred data types.

const MAX_INPUT_BYTES: usize = 256 * 1024;
const MAX_ROWS: usize = 512;
const MAX_COLUMNS: usize = 64;
const MAX_CELL_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableError {
    TooLarge,
    Malformed,
    Unsupported,
}

/// Contents deliberately do not implement Debug, to avoid accidental OCR logs.
pub struct Table {
    rows: Vec<Vec<String>>,
}

/// Future copy UI must disclose that cells are literal text, and whether cell
/// whitespace was flattened. Constructing this value never writes a clipboard.
pub struct ExcelTsv {
    pub text: String,
    pub literal_cells: usize,
    pub flattened_cells: usize,
}

struct Cell {
    header: bool,
    columns: usize,
    rows: usize,
    text: String,
}

impl Table {
    /// Parses Paddle's compact table token stream:
    /// `<fcel>text` is a nonempty cell, `<ecel>` is an empty cell, and `<nl>`
    /// terminates every row. No surrounding prose or unknown tokens are accepted.
    pub fn from_paddle(input: &str) -> Result<Self, TableError> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(TableError::TooLarge);
        }
        if input.is_empty() {
            return Err(TableError::Malformed);
        }

        let mut rest = input;
        let mut rows = Vec::new();
        let mut row = Vec::new();
        while !rest.is_empty() {
            if rest.starts_with("<nl>") {
                if row.is_empty() {
                    return Err(TableError::Malformed);
                }
                if rows.len() >= MAX_ROWS {
                    return Err(TableError::TooLarge);
                }
                rows.push(std::mem::take(&mut row));
                rest = &rest[4..];
                continue;
            }
            if rest.starts_with("<ecel>") {
                if row.len() >= MAX_COLUMNS {
                    return Err(TableError::TooLarge);
                }
                row.push(String::new());
                rest = &rest[6..];
                continue;
            }
            if let Some(text) = rest.strip_prefix("<fcel>") {
                let end = text.find('<').unwrap_or(text.len());
                if end == 0 {
                    return Err(TableError::Malformed);
                }
                let value = &text[..end];
                if value.len() > MAX_CELL_BYTES {
                    return Err(TableError::TooLarge);
                }
                if value.chars().any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n')) {
                    return Err(TableError::Malformed);
                }
                if row.len() >= MAX_COLUMNS {
                    return Err(TableError::TooLarge);
                }
                row.push(value.to_owned());
                rest = &text[end..];
                continue;
            }
            // This includes plain text, misspelled/unsupported tags, and partial
            // tokens. A row must therefore also end with a complete `<nl>`.
            return Err(if rest.starts_with('<') && rest.contains('>') {
                TableError::Unsupported
            } else {
                TableError::Malformed
            });
        }
        if !row.is_empty() || rows.is_empty() {
            return Err(TableError::Malformed);
        }
        let columns = rows[0].len();
        if rows.iter().any(|current| current.len() != columns) {
            return Err(TableError::Malformed);
        }
        Ok(Self { rows })
    }

    pub fn from_paddle_html(input: &str) -> Result<Self, TableError> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(TableError::TooLarge);
        }
        let mut rest = input.trim();
        // Accept only a complete fenced response, never surrounding prose.
        if let Some(fenced) = rest.strip_prefix("```html\n").or_else(|| rest.strip_prefix("```\n")) {
            rest = fenced.strip_suffix("```").ok_or(TableError::Malformed)?.trim();
        }
        let mut grid: Vec<Vec<Option<String>>> = Vec::new();
        let mut started = false;
        let mut finished = false;
        let mut section: Option<&str> = None;
        let mut in_row = false;
        let mut row_count = 0;
        let mut column = 0;
        let mut cell: Option<Cell> = None;
        while !rest.is_empty() {
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                let text = &rest[..end];
                rest = &rest[end..];
                if let Some(cell) = cell.as_mut() {
                    decode_text(text, &mut cell.text)?;
                } else if !text.chars().all(char::is_whitespace) {
                    return Err(TableError::Malformed);
                }
                continue;
            }
            let end = rest.find('>').ok_or(TableError::Malformed)?;
            if end > 128 {
                return Err(TableError::Unsupported);
            }
            let raw = rest[1..end].trim();
            rest = &rest[end + 1..];
            let closing = raw.starts_with('/');
            let raw = raw.strip_prefix('/').unwrap_or(raw);
            let self_closing = raw.ends_with('/');
            let raw = raw.strip_suffix('/').unwrap_or(raw).trim();
            let split = raw.find(char::is_whitespace).unwrap_or(raw.len());
            let name = raw[..split].to_ascii_lowercase();
            let attrs = raw[split..].trim();
            if (closing && (!attrs.is_empty() || self_closing))
                || (self_closing && name != "br")
            {
                return Err(TableError::Malformed);
            }
            if !attrs.is_empty() && name != "td" && name != "th" {
                return Err(TableError::Unsupported);
            }
            match (name.as_str(), closing) {
                ("table", false) if !started => started = true,
                ("table", true) if started && !finished && !in_row && section.is_none() => {
                    finished = true;
                }
                ("thead" | "tbody" | "tfoot", false)
                    if started && !finished && !in_row && section.is_none() =>
                {
                    // Use the input slice rather than the temporary lowercase name.
                    section = Some(match name.as_str() {
                        "thead" => "thead",
                        "tbody" => "tbody",
                        _ => "tfoot",
                    });
                }
                ("thead" | "tbody" | "tfoot", true)
                    if !in_row && section == Some(name.as_str()) => section = None,
                ("tr", false) if started && !finished && !in_row => {
                    if row_count >= MAX_ROWS {
                        return Err(TableError::TooLarge);
                    }
                    in_row = true;
                    column = 0;
                    if grid.len() == row_count {
                        grid.push(Vec::new());
                    }
                }
                ("tr", true) if in_row && cell.is_none() => {
                    in_row = false;
                    row_count += 1;
                }
                ("td" | "th", false) if in_row && cell.is_none() => {
                    let (columns, rows) = parse_spans(attrs)?;
                    cell = Some(Cell { header: name == "th", columns, rows, text: String::new() });
                }
                ("td" | "th", true) if cell.is_some() => {
                    let current = cell.take().ok_or(TableError::Malformed)?;
                    if current.header != (name == "th") {
                        return Err(TableError::Malformed);
                    }
                    place_cell(&mut grid, row_count, &mut column, current)?;
                }
                ("br", false) if cell.is_some() => {
                    let text = &mut cell.as_mut().ok_or(TableError::Malformed)?.text;
                    if text.len() >= MAX_CELL_BYTES {
                        return Err(TableError::TooLarge);
                    }
                    text.push('\n');
                }
                ("table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "br", _) => {
                    return Err(TableError::Malformed);
                }
                _ => return Err(TableError::Unsupported),
            }
        }
        if !finished || row_count == 0 || grid.len() != row_count {
            return Err(TableError::Malformed);
        }
        let columns = grid.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 || grid.iter().any(|row| row.len() != columns || row.iter().any(Option::is_none)) {
            return Err(TableError::Malformed);
        }
        let rows = grid.into_iter().map(|row| {
            row.into_iter().map(|cell| cell.ok_or(TableError::Malformed)).collect()
        }).collect::<Result<Vec<Vec<String>>, _>>()?;
        Ok(Self { rows })
    }

    pub fn to_excel_tsv(&self) -> Result<ExcelTsv, TableError> {
        let mut result = ExcelTsv { text: String::new(), literal_cells: 0, flattened_cells: 0 };
        for (r, row) in self.rows.iter().enumerate() {
            if r != 0 {
                result.text.push_str("\r\n");
            }
            for (c, cell) in row.iter().enumerate() {
                if c != 0 {
                    result.text.push('\t');
                }
                if !cell.is_empty() {
                    result.text.push('\'');
                    result.literal_cells += 1;
                }
                let mut flattened = false;
                for ch in cell.chars() {
                    // No TSV quoting: quotes are ordinary literal cell data.
                    // Replace delimiters *after* decoding HTML entities.
                    if matches!(ch, '\t' | '\r' | '\n') {
                        result.text.push(' ');
                        flattened = true;
                    } else {
                        result.text.push(ch);
                    }
                }
                result.flattened_cells += usize::from(flattened);
                if result.text.len() > MAX_OUTPUT_BYTES {
                    return Err(TableError::TooLarge);
                }
            }
        }
        Ok(result)
    }
}

fn parse_spans(mut attrs: &str) -> Result<(usize, usize), TableError> {
    let mut columns = None;
    let mut rows = None;
    while !attrs.is_empty() {
        let end = attrs.find(|ch: char| !ch.is_ascii_alphabetic()).unwrap_or(attrs.len());
        if end == 0 {
            return Err(TableError::Malformed);
        }
        let name = attrs[..end].to_ascii_lowercase();
        attrs = attrs[end..].trim_start();
        attrs = attrs.strip_prefix('=').ok_or(TableError::Malformed)?.trim_start();
        let quote = attrs.chars().next().filter(|ch| matches!(ch, '\'' | '"'));
        let value;
        if let Some(quote) = quote {
            attrs = &attrs[1..];
            let end = attrs.find(quote).ok_or(TableError::Malformed)?;
            value = &attrs[..end];
            attrs = &attrs[end + 1..];
        } else {
            let end = attrs.find(char::is_whitespace).unwrap_or(attrs.len());
            value = &attrs[..end];
            attrs = &attrs[end..];
        }
        if !attrs.is_empty() && !attrs.starts_with(char::is_whitespace) {
            return Err(TableError::Malformed);
        }
        attrs = attrs.trim_start();
        if value.is_empty() || !value.bytes().all(|ch| ch.is_ascii_digit()) {
            return Err(TableError::Malformed);
        }
        let span = value.parse::<usize>().map_err(|_| TableError::TooLarge)?;
        let (slot, limit) = match name.as_str() {
            "colspan" => (&mut columns, MAX_COLUMNS),
            "rowspan" => (&mut rows, MAX_ROWS),
            _ => return Err(TableError::Unsupported),
        };
        if span == 0 || slot.is_some() {
            return Err(TableError::Malformed);
        }
        if span > limit {
            return Err(TableError::TooLarge);
        }
        *slot = Some(span);
    }
    Ok((columns.unwrap_or(1), rows.unwrap_or(1)))
}

fn place_cell(
    grid: &mut Vec<Vec<Option<String>>>,
    row: usize,
    column: &mut usize,
    cell: Cell,
) -> Result<(), TableError> {
    while grid[row].get(*column).is_some_and(Option::is_some) {
        *column += 1;
    }
    let end_column = *column + cell.columns;
    let end_row = row + cell.rows;
    if end_column > MAX_COLUMNS || end_row > MAX_ROWS {
        return Err(TableError::TooLarge);
    }
    grid.resize_with(grid.len().max(end_row), Vec::new);
    for line in &mut grid[row..end_row] {
        line.resize_with(line.len().max(end_column), || None);
        for entry in &mut line[*column..end_column] {
            if entry.is_some() {
                return Err(TableError::Malformed);
            }
            *entry = Some(String::new());
        }
    }
    grid[row][*column] = Some(cell.text);
    *column = end_column;
    Ok(())
}

fn decode_text(mut input: &str, output: &mut String) -> Result<(), TableError> {
    while !input.is_empty() {
        let ch;
        if let Some(entity) = input.strip_prefix('&') {
            let end = entity.find(';').ok_or(TableError::Malformed)?;
            let name = &entity[..end];
            ch = match name {
                "amp" => '&', "lt" => '<', "gt" => '>',
                "quot" => '"', "apos" => '\'', "nbsp" => '\u{a0}',
                _ => {
                    let number = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        if hex.is_empty() || !hex.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                            return Err(TableError::Malformed);
                        }
                        u32::from_str_radix(hex, 16)
                    } else if let Some(decimal) = name.strip_prefix('#') {
                        if decimal.is_empty() || !decimal.bytes().all(|ch| ch.is_ascii_digit()) {
                            return Err(TableError::Malformed);
                        }
                        decimal.parse::<u32>()
                    } else {
                        return Err(TableError::Unsupported);
                    };
                    char::from_u32(number.map_err(|_| TableError::Malformed)?)
                        .ok_or(TableError::Malformed)?
                }
            };
            input = &entity[end + 1..];
        } else {
            ch = input.chars().next().ok_or(TableError::Malformed)?;
            input = &input[ch.len_utf8()..];
        }
        if ch.is_control() && !matches!(ch, '\t' | '\r' | '\n') {
            return Err(TableError::Malformed);
        }
        if output.len() + ch.len_utf8() > MAX_CELL_BYTES {
            return Err(TableError::TooLarge);
        }
        output.push(ch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tsv(html: &str) -> ExcelTsv {
        Table::from_paddle_html(html).unwrap().to_excel_tsv().unwrap()
    }

    fn paddle_tsv(input: &str) -> ExcelTsv {
        Table::from_paddle(input).unwrap().to_excel_tsv().unwrap()
    }

    #[test]
    fn parses_compact_paddle_cells_and_preserves_excel_escaping() {
        let result = paddle_tsv("<fcel>商品<fcel>数量<nl><fcel>苹果<fcel>10<nl>");
        assert_eq!(result.text, "'商品\t'数量\r\n'苹果\t'10");
        assert_eq!(result.literal_cells, 4);
        assert_eq!(result.flattened_cells, 0);

        let result = paddle_tsv("<fcel>=1+1<ecel><nl><fcel>A\tB<ecel><nl>");
        assert_eq!(result.text, "'=1+1\t\r\n'A B\t");
        assert_eq!(result.literal_cells, 2);
        assert_eq!(result.flattened_cells, 1);
    }

    #[test]
    fn compact_paddle_rejects_unsupported_malformed_and_truncated_input() {
        for input in [
            "", "<nl>", "<ecel>", "<fcel>A", "<fcel><nl>",
            "<fcel>A<ecel>", "<ecel><nl><ecel><ecel><nl>",
            "<fcel>A<foo><nl>", "<fcel>A</fcel><nl>",
            "prefix<fcel>A<nl>", "<FCEL>A<nl>", "<fcel>A<nl>suffix",
            "<fcel>A\0B<nl>",
        ] {
            assert!(Table::from_paddle(input).is_err(), "accepted {input:?}");
        }

        let complete = "<fcel>商品<fcel>数量<nl><fcel>苹果<fcel>10<nl>";
        for (end, _) in complete.char_indices().skip(1) {
            let prefix = &complete[..end];
            // A prefix ending exactly at a row boundary is itself a complete,
            // indistinguishable one-row table; all partial-token/row cuts fail.
            if !prefix.ends_with("<nl>") {
                assert!(Table::from_paddle(prefix).is_err(), "accepted truncation at {end}");
            }
        }
    }

    #[test]
    fn compact_paddle_enforces_input_cell_and_grid_bounds() {
        assert!(matches!(Table::from_paddle(&"x".repeat(MAX_INPUT_BYTES + 1)), Err(TableError::TooLarge)));
        let oversized_cell = format!("<fcel>{}<nl>", "a".repeat(MAX_CELL_BYTES + 1));
        assert!(matches!(Table::from_paddle(&oversized_cell), Err(TableError::TooLarge)));
        let wide = format!("{}<nl>", "<ecel>".repeat(MAX_COLUMNS + 1));
        assert!(matches!(Table::from_paddle(&wide), Err(TableError::TooLarge)));
        let tall = "<ecel><nl>".repeat(MAX_ROWS + 1);
        assert!(matches!(Table::from_paddle(&tall), Err(TableError::TooLarge)));
    }

    #[test]
    fn synthetic_chinese_table_preserves_shape_and_literal_numbers() {
        let result = tsv("<table><tr><th>商品</th><th>数量</th></tr><tr><td>苹果</td><td>0010</td></tr></table>");
        assert_eq!(result.text, "'商品\t'数量\r\n'苹果\t'0010");
        assert_eq!(result.literal_cells, 4);
        assert_eq!(result.flattened_cells, 0);
    }

    #[test]
    fn formulas_quotes_and_leading_whitespace_are_always_literal() {
        for payload in ["=1+1", "+cmd|' /C fake'!A0", "-1", "@SUM(A1)", "  =1", "\u{feff}=1", "\"=1\"", "'text"] {
            let result = tsv(&format!("<table><tr><td>{payload}</td></tr></table>"));
            assert_eq!(result.text, format!("'{payload}"));
            assert_eq!(result.literal_cells, 1);
        }
    }

    #[test]
    fn decoded_delimiters_cannot_create_extra_cells_or_rows() {
        let result = tsv("<table><tr><td>A&#9;=1&#13;&#10;@x<br/>B</td><td>&amp;&lt;&gt;&quot;&apos;&#x4e2d;&nbsp;</td></tr></table>");
        assert_eq!(result.text, "'A =1  @x B\t'&<>\"'中\u{a0}");
        assert_eq!(result.text.matches('\t').count(), 1);
        assert!(!result.text.contains('\n'));
        assert_eq!(result.flattened_cells, 1);
    }

    #[test]
    fn expands_merged_cells_without_duplicating_text() {
        let result = tsv("<table><tbody><tr><td rowspan='2'>A</td><td colspan=2>B</td></tr><tr><td>C</td><td></td></tr></tbody></table>");
        assert_eq!(result.text, "'A\t'B\t\r\n\t'C\t");
        assert_eq!(result.literal_cells, 3);
    }

    #[test]
    fn supports_case_whitespace_sections_and_complete_markdown_fence() {
        let result = tsv("```html\n<TABLE>\n<THEAD><TR><TH COLSPAN = \"2\">标题</TH></TR></THEAD><tbody><tr><td>A</td><td>B</td></tr></tbody></TABLE>\n```");
        assert_eq!(result.text, "'标题\t\r\n'A\t'B");
    }

    #[test]
    fn rejects_malformed_unsupported_or_truncated_output() {
        for input in [
            "", "<table></table>", "<table><tr></tr></table>",
            "<table><tr><td>A</td></tr>",
            "<table><tr><td>A</th></tr></table>",
            "<table><tr><td>A</td></tr><tr><td>B</td><td>C</td></tr></table>",
            "<table><tr><td rowspan='2'>A</td></tr></table>",
            "<table><tr><td colspan='0'>A</td></tr></table>",
            "<table><tr><td colspan='1' colspan='2'>A</td></tr></table>",
            "<table><tr><td><script>fake</script></td></tr></table>",
            "<table><tr><td onclick='fake'>A</td></tr></table>",
            "<table><tr><td>&unknown;</td></tr></table>",
            "<table><tr><td>&#0;</td></tr></table>",
            "<table><tr><td>&#xD800;</td></tr></table>",
            "<table><tr><td>&#x+41;</td></tr></table>",
            "<table><tr><td>A\0B</td></tr></table>",
            "<table><tr><td>A</td></tr></table>explanation",
            "<table><tr><td>A</td></tr></table><table></table>",
            "```html\n<table><tr><td>A</td></tr></table>",
            // A colspan cannot overlap a previous row's rowspan.
            "<table><tr><td>A</td><td rowspan='2'>B</td></tr><tr><td colspan='2'>C</td></tr></table>",
        ] {
            assert!(Table::from_paddle_html(input).is_err(), "accepted malformed synthetic fixture");
        }
    }

    #[test]
    fn enforces_input_cell_and_span_limits() {
        assert!(matches!(Table::from_paddle_html(&" ".repeat(MAX_INPUT_BYTES + 1)), Err(TableError::TooLarge)));
        for (attrs, text) in [
            ("colspan='65'", String::new()),
            ("rowspan='513'", String::new()),
            ("colspan='99999999999999999999999999'", String::new()),
            ("", "a".repeat(MAX_CELL_BYTES + 1)),
        ] {
            let input = format!("<table><tr><td {attrs}>{text}</td></tr></table>");
            assert!(matches!(Table::from_paddle_html(&input), Err(TableError::TooLarge)));
        }
    }

    #[test]
    fn enforces_actual_row_and_column_limits() {
        let row = format!("<tr>{}</tr>", "<td></td>".repeat(MAX_COLUMNS));
        let input = format!("<table>{}</table>", row.repeat(MAX_ROWS));
        // This particular large fixture exceeds the input budget first.
        assert!(matches!(Table::from_paddle_html(&input), Err(TableError::TooLarge)));
        let input = format!("<table>{}</table>", "<tr><td></td></tr>".repeat(MAX_ROWS + 1));
        assert!(matches!(Table::from_paddle_html(&input), Err(TableError::TooLarge)));
        let input = format!("<table><tr>{}</tr></table>", "<td></td>".repeat(MAX_COLUMNS + 1));
        assert!(matches!(Table::from_paddle_html(&input), Err(TableError::TooLarge)));
    }

    #[test]
    fn empty_and_maximum_width_cells_are_not_lost() {
        let input = format!("<table><tr><td colspan='{MAX_COLUMNS}'></td></tr></table>");
        let result = tsv(&input);
        assert_eq!(result.text, "\t".repeat(MAX_COLUMNS - 1));
        assert_eq!(result.literal_cells, 0);
    }

    #[test]
    fn accepts_bounded_maximum_grid_expansion() {
        let input = format!(
            "<table><tr><td rowspan='{MAX_ROWS}' colspan='{MAX_COLUMNS}'>A</td></tr>{}</table>",
            "<tr></tr>".repeat(MAX_ROWS - 1),
        );
        let result = tsv(&input);
        let rows: Vec<_> = result.text.split("\r\n").collect();
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(rows.iter().all(|row| row.split('\t').count() == MAX_COLUMNS));
        assert_eq!(result.literal_cells, 1);
        assert!(result.text.len() < MAX_OUTPUT_BYTES);
    }

    #[test]
    fn export_budget_is_checked_even_for_internal_tables() {
        // Exercise the independent export guard without the smaller HTML input budget.
        let table = Table { rows: vec![vec!["a".repeat(MAX_CELL_BYTES)]; 65] };
        assert!(matches!(table.to_excel_tsv(), Err(TableError::TooLarge)));
    }

    #[test]
    fn all_truncations_fail_closed_without_panicking() {
        let input = "<table><tr><td rowspan='2'>中&amp;</td><td>A</td></tr><tr><td>B</td></tr></table>";
        for (end, _) in input.char_indices().skip(1) {
            assert!(Table::from_paddle_html(&input[..end]).is_err());
        }
    }
}
